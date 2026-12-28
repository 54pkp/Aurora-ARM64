//! Big Picture's pages. Each lays itself out in screen coordinates from the
//! top of its scrolled content and returns how tall it is.

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod broadcasts;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod community_news;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod hub_reader;
pub(super) mod library_search;
mod library_search_entry;
mod friends_voice;
mod group_voice;

/// The physical B host and touch cancellation share the same scoped pending
/// confirmation consumer. Never manufacture a receipt or issue a voice command.
pub(super) fn cancel_pending_voice(bp: &mut BigPicture, ctx: &egui::Context,
    owner: model::voice::VoiceSessionScope, visit: u64) -> bool {
    friends_voice::cancel_pending(bp, ctx, owner, visit)
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod controller_layout;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod controller_view;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod controller_templates_preview;
#[cfg(target_os = "linux")]
pub(super) mod media;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod workshop;

use super::focus::{Hit, Place, since};
use super::paint::{self, Kind};
use super::{BigPicture, ChatTarget, Frame, MarketTab, Page, StoreHandoff, Tab};
use crate::app::SteamApp;
use crate::builtin::{is_soundtrack_app, music_copy};
#[cfg(test)]
use crate::builtin::is_soundtrack_entry;
use crate::builtin::library::{Library, MainAction};
use crate::builtin::store::{Store, StoreShot, StoreShotFeed, StoreShotKey, StoreShotScope};
use crate::builtin::inventory::{Inventory, InventoryTab, StripSale, StripSaleKind, inventory_tabs};
use client::Command;
use egui::{Align2, Color32, Id, Rect, Ui, Vec2, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, PersonaState, art};
use ui::{icons, widgets as w};

/// Run `f` with the Library extension (its play/install logic and data).
pub fn with_library<R>(app: &mut SteamApp, actions: &mut Vec<Action>, f: impl FnOnce(&mut Library, &mut extensions::Ctx) -> R) -> Option<R> {
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme, zoom: app.prefs.zoom, client: &app.client, actions };
    app.registry.with_ext::<Library, R>("library", env, f)
}

/// Run `f` with the Store extension (its data and caches).
pub fn with_store<R>(app: &mut SteamApp, actions: &mut Vec<Action>, f: impl FnOnce(&mut Store, &mut extensions::Ctx) -> R) -> Option<R> {
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme, zoom: app.prefs.zoom, client: &app.client, actions };
    app.registry.with_ext::<Store, R>("store", env, f)
}

pub fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, pos: f32) -> f32 {
    let top = f.view.top() - pos;
    if !matches!(bp.page(), Page::Game(..)) {
        clear_game_notes(ui.ctx());
    }
    if !matches!(bp.page(), Page::ControllerCalibration(..)) {
        clear_controller_calibration(ui.ctx());
    }
    // Leaving a trailer stops it.
    if bp.video_on && !matches!(bp.page(), Page::Video(..)) {
        bp.video_on = false;
        with_store(f.app, f.actions, |st, _| st.stop_trailer());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(height) = super::slot::gate(bp, ui, f, top) {
        clear_game_notes(ui.ctx());
        clear_controller_calibration(ui.ctx());
        return height;
    }
    match bp.page() {
        Page::Tab(Tab::Home) => home(bp, ui, f, top),
        Page::Tab(Tab::Library) => library_tab(bp, ui, f, top),
        Page::Tab(Tab::Store) => store_tab(bp, ui, f, top),
        Page::Tab(Tab::Downloads) => downloads(bp, ui, f, top),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::CancelDownload(review) => download_queue::confirm(bp, ui, f, top, review),
        Page::Tab(Tab::Friends) => friends(bp, ui, f, top),
        Page::Game(id) => game(bp, ui, f, top, id),
        Page::GameManage(id) => super::manage::page(bp, ui, f, top, id),
        Page::GameLanguage(id) => super::game_language::page(bp, ui, f, top, id),
        Page::HiddenGames(owner) => hidden_games_page(bp, ui, f, top, owner),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::Workshop(owner, app, selected) => workshop::page(bp, ui, f, top, owner, app, selected),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::LocalCollections(owner, id) => super::collections::page(bp, ui, f, top, owner, id),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::DeviceCollections(owner, group) => super::collections::device_page(bp, ui, f, top, owner, group),
        Page::LanguageUpdate(update) => super::game_language::confirm(bp, ui, f, top, update),
        Page::Controller(id) => controller_page(bp, ui, f, top, id),
        Page::ControllerCalibration(owner, id) => controller_calibration_readback(bp, ui, f, top, owner, id),
        Page::Notifications => notifications(bp, ui, f, top),
        #[cfg(target_os = "linux")]
        Page::Compatibility(id) => compatibility_page(bp, ui, f, top, id),
        Page::StoreApp(id) => store_app(bp, ui, f, top, id),
        Page::DiscoveryQueue(pos) => discovery_queue_page(bp, ui, f, top, pos),
        Page::Cart => cart_page(bp, ui, f, top),
        Page::Wishlist => wishlist_page(bp, ui, f, top),
        Page::Market(tab) => market_page(bp, ui, f, top, tab),
        Page::Review(id, review) => review_page(ui, f, top, id, &review),
        Page::News(id, index) => news_page(bp, ui, f, top, id, index),
        Page::Search => search(bp, ui, f, top),
        Page::Shots(id, i) => shots(bp, ui, f, id, i),
        #[cfg(target_os = "linux")]
        Page::Media(id) => media::page(bp, ui, f, id),
        Page::Settings => super::settings::page(bp, ui, f),
        Page::Friend(id) => friend_page(bp, ui, f, top, id),
        Page::Profile(id) => super::profile::profile_page(bp, ui, f, top, id),
        Page::ProfileGames(id) => super::profile::games_page(bp, ui, f, top, id),
        Page::ProfileBadges(id) => super::profile::badges_page(bp, ui, f, top, id),
        Page::ProfileCards(id, app, foil) => super::profile::cards_page(bp, ui, f, top, id, app, foil),
        Page::ProfileReviews(id) => super::profile::reviews_page(bp, ui, f, top, id),
        Page::ProfileGroups(id) => super::profile::groups_page(bp, ui, f, top, id),
        Page::ProfileEdit => super::profile::edit_page(bp, ui, f),
        Page::Support(owner, app) => support::page(bp, ui, f, top, owner, app),
        Page::Group(id) => group_page(bp, ui, f, top, id),
        Page::Chat(id) => chat_page(bp, ui, f, top, id),
        Page::Voice(scope, route) => {
            if super::steam_ui::voice_session(&f.app.state) != Some(scope) || f.app.demo {
                return chat_history::unavailable(bp, ui, f, top);
            }
            let mut content_top = top;
            if let Some((other, label)) = super::steam_ui::voice_companion_route(&f.app.state, route) {
                let rect = Rect::from_min_size(pos2(f.view.left()+f.pad,top),
                    vec2((f.view.width()-2.0*f.pad).max(1.0), (52.0*f.s).max(paint::MIN_HIT_TARGET_PX)));
                if voice_entry(bp, ui, f, Id::unique("bp-voice-other"), rect, other,
                    Some(label), None, ui.is_enabled(), f.s)
                { return rect.bottom()-top; }
                content_top = rect.bottom()+6.0*f.s;
            }
            let height = match route {
                super::steam_ui::VoiceRoute::Friends(peer) => friends_voice::show(bp, ui, f, content_top, peer),
                super::steam_ui::VoiceRoute::Group(group) => group_voice::show(bp, ui, f, content_top, group),
            };
            height + content_top-top
        },
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::Broadcasts(owner, watch) => broadcasts::page(bp, ui, f, top, owner, watch),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::CommunityNews(owner, view) => community_news::page(bp, ui, f, top, owner, view),
        Page::Embedded(page, arg) if page == super::shortcuts::DETAIL_ROUTE => super::shortcuts::shortcut_detail_page(bp, ui, f, top, arg.as_deref()),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::Embedded(page, arg) if page == hub_reader::ROUTE => hub_reader::draw(bp, ui, f, arg.as_deref()),
        Page::Embedded(page, arg) => embedded(bp, ui, f, &page, arg.as_deref()),
        Page::Video(id, i) => video_page(bp, ui, f, id, i),
        Page::Install(id) => install_page(bp, ui, f, top, id),
    }
}

// One binding contract for both the Steam media footer and its overlay
// dispatch. Start/F9 (or a context click) retains priority over face buttons.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteamMediaOverlay {
    SelectGame,
    Filter,
    Options,
}

#[cfg(any(test, target_os = "linux"))]
impl SteamMediaOverlay {
    fn from_footer_buttons(x: bool, y: bool, options: bool) -> Option<Self> {
        if options { Some(Self::Options) }
        else if x { Some(Self::SelectGame) }
        else if y { Some(Self::Filter) }
        else { None }
    }

    fn footer_label(self) -> String {
        // Prefer the installed Steam catalog. Exact offline fallbacks for
        // these tokens (RE extractor) cover all five supported locales.
        use i18n::Lang::*;
        let lang = i18n::language();
        match self {
            Self::SelectGame => i18n::steam_loc_or("#MediaManager_AppFilter_Footer", match lang {
                English => "Select Game", SimplifiedChinese => "选择游戏", Russian => "Выбрать игру",
                French => "Sélectionner le jeu", Spanish => "Seleccionar juego",
            }),
            Self::Filter => i18n::steam_loc_or("#MediaManager_FilterModal_Footer", match lang {
                English => "Filter", SimplifiedChinese => "筛选", Russian => "Фильтровать",
                French => "Filtrer", Spanish => "Filtrar",
            }),
            Self::Options => i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options")),
        }
    }
}

#[cfg(test)]
mod re5_media_footer_tests {
    use super::SteamMediaOverlay as Overlay;

    #[test]
    fn re5_media_footer_tokens_match_single_dispatch_and_priorities() {
        for (x, y, options, expected) in [
            (false, false, false, None),
            (true, false, false, Some(Overlay::SelectGame)),
            (false, true, false, Some(Overlay::Filter)),
            (true, true, false, Some(Overlay::SelectGame)),
            (false, false, true, Some(Overlay::Options)),
            (true, false, true, Some(Overlay::Options)),
            (false, true, true, Some(Overlay::Options)),
            (true, true, true, Some(Overlay::Options)),
        ] {
            assert_eq!(Overlay::from_footer_buttons(x, y, options), expected);
        }
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(Overlay::from_footer_buttons(true, false, false).unwrap().footer_label(), "选择游戏");
            assert_eq!(Overlay::from_footer_buttons(false, true, false).unwrap().footer_label(), "筛选");
            assert_eq!(Overlay::Options.footer_label(), "选项");
        });
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(Overlay::SelectGame.footer_label(), "Select Game");
            assert_eq!(Overlay::Filter.footer_label(), "Filter");
        });
    }
}

/// What X does on this page, for the hints.
pub fn x_hint(bp: &BigPicture) -> Option<String> {
    let steam_skin = matches!(
        bp.skin.active_skin(),
        super::steam_skin_switch::ActiveSkin::SteamGameMode
    );
    match bp.page() {
        Page::Tab(Tab::Library) => {
            if steam_skin {
                Some(t!("Filter & Sort").into())
            } else {
                Some(t!("Search games").into())
            }
        }
        #[cfg(target_os = "linux")]
        Page::Media(app_id) if steam_skin && !bp.media.overlay_open() => Some(if app_id != 0 {
            i18n::steam_loc_or("#MediaManager_AppFilterChange_Footer", "Change Game")
        } else {
            SteamMediaOverlay::SelectGame.footer_label()
        }),
        Page::Tab(Tab::Downloads) if steam_skin && !bp.in_game() => None,
        Page::Tab(Tab::Downloads) if steam_skin => Some(t!("Options").into()),
        Page::HiddenGames(_) if steam_skin => Some(t!("Options").into()),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::LocalCollections(..) if steam_skin && !bp.library_search_open => {
            Some(t!("Options").into())
        }
        Page::Tab(Tab::Friends) if steam_skin => Some(
            if bp.friends_collapsed.len() >= 3 {
                t!("Expand all")
            } else {
                t!("Collapse all")
            }
            .into(),
        ),
        Page::Game(_) => Some(t!("Favorite").into()),
        Page::Install(_) => Some(t!("Desktop shortcut").into()),
        Page::Search if steam_skin && !bp.search_osk_open => Some(SearchX::for_query(&bp.query).hint()),
        Page::Search | Page::Chat(_) => Some(t!("Keyboard").into()),
        _ => None,
    }
}

/// What Y does on this page, for the hints.
pub fn y_hint(bp: &BigPicture) -> Option<String> {
    let steam_skin = matches!(
        bp.skin.active_skin(),
        super::steam_skin_switch::ActiveSkin::SteamGameMode
    );
    match bp.page() {
        Page::Tab(Tab::Library) if bp.shortcut_picker.is_some() => Some(t!("Import").into()),
        Page::Tab(Tab::Library) if bp.library_filter == Some(super::LibraryFilter::NonSteam) => Some(t!("Import from Steam").into()),
        Page::Tab(Tab::Library) => Some(t!("Sort").into()),
        Page::Tab(Tab::Home) if bp.home_manage.is_some_and(|(_, key, _)| bp.focus.current == Some(key)) => Some(t!("Manage").into()),
        #[cfg(target_os = "linux")]
        Page::Media(_) if steam_skin && !bp.media.overlay_open() => Some(SteamMediaOverlay::Filter.footer_label()),
        Page::Tab(Tab::Downloads) if steam_skin && !bp.in_game() => Some(i18n::steam_loc_or("#Downloads_ChangeDevice", t!("Manage Downloads"))),
        Page::Tab(Tab::Downloads) if steam_skin => None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::LocalCollections(..) if steam_skin && !bp.library_search_open => {
            Some(t!("New collection").into())
        }
        Page::Game(_) => Some(t!("Manage").into()),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::Install(_) => Some(t!("Recheck storage").into()),
        Page::ProfileGames(_) => Some(t!("Sort").into()),
        Page::Chat(_) => Some(t!("Insert emoticon").into()),
        _ => None,
    }
}

// ---------- shared pieces ----------

/// Fade and rise in, one after another, when a page opens.
/// Respects reduced motion (`bigpicture_instant_menus`) by snapping immediately.
fn appear_motion(ui: &Ui, bp: &BigPicture, order: usize, reduced_motion: bool) -> (f32, f32) {
    if reduced_motion {
        return (1.0, 0.0);
    }
    let k = since(ui, bp.page_since + 0.045 * order.min(10) as f64, 0.4);
    (k, (1.0 - k) * 26.0)
}

fn paint_steam_viewport_bg(ui: &Ui, f: &Frame, top: f32) -> bool {
    if is_steam_skin(ui.ctx()) {
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * f.s)),
        );
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, super::steam_skin::SpPalette::GREYNEUTRAL_3);
        true
    } else {
        false
    }
}

/// Shared Library centered `GamepadTabbedPage` pill bar (`y = 52 CSS`, `h = 34 CSS`, `r = 64px`,
/// `Collections` active, flanked by `[LB]` / `[RB]` at `38 CSS` margins) matching
/// `tb1d1.library.tab.collections.layout.json` and `tb1d1.library.collection.hidden.layout.json`.
pub(super) fn draw_steam_library_collections_tab_bar(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    top: f32,
    active: bool,
    vs: f32,
) -> f32 {
    use super::input::Press;
    use super::steam_skin_views as ssv;
    use super::steam_ui::glyphs::{self, GlyphStyle, SteamGlyph};
    use super::steam_ui::library::LibraryTab;

    const TABS: [LibraryTab; 7] = [
        LibraryTab::GreatOnDeck,
        LibraryTab::AllGames,
        LibraryTab::Installed,
        LibraryTab::Favorites,
        LibraryTab::Collections,
        LibraryTab::NonSteam,
        LibraryTab::Soundtracks,
    ];
    let pad_x = (38.0 * vs).min(f.view.width() * 0.08);
    let left = f.view.left() + pad_x;
    let content_w = (f.view.width() - 2.0 * pad_x).max(1.0);
    let bar_y = top + 12.0 * vs;
    let pill_h = (ssv::SEARCH_PILL_HEIGHT_CSS * vs).max(paint::MIN_HIT_TARGET_PX);
    let flank_side = 32.0 * vs;
    let p = ui.painter().clone();
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let family = bp.active_glyph_family(pad_mode);
    let lb_rect = Rect::from_min_size(
        pos2(left, bar_y + (pill_h - flank_side) * 0.5),
        vec2(flank_side, flank_side),
    );
    let rb_rect = Rect::from_min_size(
        pos2((left + content_w - flank_side).max(lb_rect.right()), bar_y + (pill_h - flank_side) * 0.5),
        vec2(flank_side, flank_side),
    );
    glyphs::paint_glyph(&p, lb_rect, SteamGlyph::from_press(Press::Lb, family), family, GlyphStyle::TabFlank, vs);
    glyphs::paint_glyph(&p, rb_rect, SteamGlyph::from_press(Press::Rb, family), family, GlyphStyle::TabFlank, vs);

    let font = w::font_bold(12.0 * vs);
    let gap = 8.0 * vs;
    let widths: [f32; 7] = std::array::from_fn(|i| {
        let lbl = TABS[i].label();
        (paint::text_width(&p, &lbl, font.clone()) + 28.0 * vs).max(54.0 * vs)
    });
    let total_w: f32 = widths.iter().sum::<f32>() + gap * (TABS.len() - 1) as f32;
    let avail_left = lb_rect.right() + 12.0 * vs;
    let avail_right = (rb_rect.left() - 12.0 * vs).max(avail_left);
    let avail_w = (avail_right - avail_left).max(1.0);
    let scale_x = if total_w > avail_w { avail_w / total_w } else { 1.0 };
    let fitted_total = total_w * scale_x;
    let mut x = avail_left + ((avail_w - fitted_total) * 0.5).max(0.0);

    let mut picked_tab: Option<LibraryTab> = None;
    if active {
        if f.lb {
            picked_tab = Some(LibraryTab::Collections.step_visible(&TABS, -1));
        } else if f.rb {
            picked_tab = Some(LibraryTab::Collections.step_visible(&TABS, 1));
        }
    }
    let clip = ui.clip_rect();
    for (tab, raw_w) in TABS.into_iter().zip(widths) {
        let w = (raw_w * scale_x).max(24.0);
        let rect = Rect::from_min_size(pos2(x, bar_y), vec2(w, pill_h));
        x = rect.right() + gap * scale_x;
        let is_active = tab == LibraryTab::Collections;
        let hit = shelf_hit(active, || bp.focus.item(ui, tab.id(), rect, clip, Place::Page));
        if hit.focused {
            bp.focus.hide_ring();
        }
        let tab_label = tab.label();
        ssv::paint_search_category_pill(&p, rect, &tab_label, None, is_active, hit.focused, vs);
        if active && hit.activated && !is_active {
            picked_tab = Some(tab);
        }
    }
    if let Some(target_tab) = picked_tab {
        bp.steam_library_tab = target_tab;
        bp.switch_tab(Tab::Library, f.now, true);
        ui.ctx().request_repaint();
    }
    bar_y + pill_h
}

fn hidden_year_and_date_from_unix(ts: u64) -> Option<(i64, String)> {
    if ts == 0 {
        return None;
    }
    let days = (ts / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    Some((year, format!("{year:04}-{m:02}-{d:02}")))
}

fn hidden_games_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: model::SteamId) -> f32 {
    use super::steam_skin::{SpMetrics, SpPalette, SpTypography};
    use super::steam_ui::modals::zoo;
    use super::steam_ui::primitives::{SpCapsuleStyle, sp_capsule_card, sp_row_action, sp_row_info};
    let steam_skin = is_steam_skin(ui.ctx());
    if steam_skin {
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * f.s)),
        );
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    }
    let reference = super::settings::gap7_unit(bp, ui.ctx(), f);
    let mut y = top;
    let rows = if !f.app.demo && owner != 0 && owner == f.app.state.steam_id {
        with_library(f.app, f.actions, |lib, cx| {
            let hidden = lib.managed_hidden(owner, cx.state.steam_id)?;
            let names: std::collections::BTreeMap<_, _> = crate::builtin::entries(cx.state, cx.local)
                .into_iter().filter(|e| hidden.contains(&e.app_id)).map(|e| (e.app_id, e.name)).collect();
            let mut rows: Vec<_> = hidden.iter().map(|&id| {
                let name = names.get(&id).filter(|name| !name.trim().is_empty())
                    .map(|name| name.to_string()).unwrap_or_else(|| format!("App #{id}"));
                (name, id)
            }).collect();
            rows.sort_unstable();
            Some(rows)
        }).flatten()
    } else { None };
    let clip = ui.clip_rect();
    let mut restore = None;
    if steam_skin {
        // Align with `tb1d1.library.collection.hidden`: `#0E141B` canvas, centered Library
        // `GamepadTabbedPage` pill bar (`y=52, h=34`), bold title at `y=114`, crisp year-group
        // separator headers, pure 6-col `172×258` vertical covers (zero welded 46px Unhide block),
        // and `D01` Options context menu triggered by `A` / `Start` / `X` / right-click.
        let vs = steam_views_scale(bp, ui, f);
        let menu_key = Id::unique(("bp-hidden-d01-menu", owner));
        let mut menu_target = ui
            .ctx()
            .data(|d| d.get_temp::<Option<(AppId, String)>>(menu_key))
            .flatten();
        if let Some((tid, _)) = &menu_target
            && !rows.as_ref().is_some_and(|list| list.iter().any(|(_, id)| id == tid))
        {
            menu_target = None;
        }
        let browse = ui.is_enabled() && menu_target.is_none();

        let tab_bottom = draw_steam_library_collections_tab_bar(bp, ui, f, top, browse, vs);
        let pad_x = (38.0 * vs).min(f.view.width() * 0.08);
        let left = f.view.left() + pad_x;
        let width = (f.view.width() - 2.0 * pad_x).max(1.0);
        y = tab_bottom + 28.0 * vs;
        paint::line(
            ui.painter(),
            pos2(left, y),
            Align2::LEFT_TOP,
            t!("Hidden Games"),
            w::font_bold(SpTypography::PAGE_TITLE * vs),
            SpPalette::HIGH_EMPHASIS,
            width,
        );
        y += 32.0 * vs;

        if rows.as_ref().is_none_or(Vec::is_empty) {
            let status = if rows.is_none() { t!("Unavailable") } else { t!("No hidden games") };
            let row_h = (52.0 * vs).max(paint::MIN_HIT_TARGET_PX);
            sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                t!("Hidden Games"),
                status,
                vs,
            );
            y += row_h;
        } else {
            let rows = rows.unwrap_or_default();
            let played_map: std::collections::HashMap<AppId, u64> = f
                .app
                .state
                .player_games
                .get(&owner)
                .and_then(|res| res.as_ref().ok())
                .into_iter()
                .flatten()
                .filter_map(|g| g.last_played.map(|ts| (g.app_id, ts)))
                .collect();

            // Partition into descending year groups + trailing `Never` group.
            let mut by_year: std::collections::BTreeMap<i64, Vec<(String, AppId, String)>> =
                std::collections::BTreeMap::new();
            let mut never_played: Vec<(String, AppId, String)> = Vec::new();
            for (name, id) in rows {
                let ts = played_map.get(&id).copied().unwrap_or(0);
                if let Some((year, date_label)) = hidden_year_and_date_from_unix(ts) {
                    by_year.entry(year).or_default().push((name, id, date_label));
                } else {
                    never_played.push((name, id, String::new()));
                }
            }
            let mut groups: Vec<(String, Vec<(String, AppId, String)>)> = by_year
                .into_iter()
                .rev()
                .map(|(year, items)| (year.to_string(), items))
                .collect();
            if !never_played.is_empty() {
                groups.push((t!("Never").to_owned(), never_played));
            }

            let grid_pad = (46.0 * vs).min(f.view.width() * 0.08);
            let grid_left = f.view.left() + grid_pad;
            let grid_width = (f.view.width() - 2.0 * grid_pad).max(1.0);
            let gap_x = (46.0 * vs).min(grid_width * 0.05);
            let gap_y = 26.0 * vs;
            let cols = (((grid_width + gap_x) / (172.0 * vs + gap_x)).floor() as usize).clamp(2, 6);
            let card_w = ((grid_width - gap_x * (cols - 1) as f32) / cols as f32).max(1.0);
            let art_h = card_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT;
            let date_bar_h = 24.0 * vs;
            let mut first_set = false;
            let open_opts_key = browse
                && (f.start || f.x || ui.input(|i| i.key_pressed(egui::Key::F9)))
                && !bp.focus.moved;

            for (group_label, items) in groups {
                // Crisp year-group separator header (`12px rgba(255,255,255,0.6)` + `1px` hairline).
                let hdr_font = w::font(12.0 * vs);
                let lbl_w = paint::text_width(ui.painter(), &group_label, hdr_font.clone());
                let hdr_y = y + 6.0 * vs;
                paint::line(
                    ui.painter(),
                    pos2(left, hdr_y),
                    Align2::LEFT_TOP,
                    &group_label,
                    hdr_font,
                    Color32::from_white_alpha(153),
                    width,
                );
                if width > lbl_w + 16.0 * vs {
                    ui.painter().line_segment(
                        [
                            pos2(left + lbl_w + 12.0 * vs, hdr_y + 7.5 * vs),
                            pos2(left + width, hdr_y + 7.5 * vs),
                        ],
                        egui::Stroke::new((1.0 * vs).max(1.0), SpPalette::FILTER_LINE),
                    );
                }
                y = hdr_y + 26.0 * vs;

                let has_dates = items.iter().any(|(_, _, d)| !d.is_empty());
                let row_card_h = art_h + if has_dates { date_bar_h } else { 0.0 };
                let count = items.len();
                for (i, (name, id, date_label)) in items.into_iter().enumerate() {
                    let focus_id = Id::unique(("bp-restore-hidden", owner, id));
                    if browse && !first_set {
                        bp.preferred = Some(focus_id);
                        first_set = true;
                    }
                    let (row_idx, col_idx) = (i / cols, i % cols);
                    let cx = grid_left + col_idx as f32 * (card_w + gap_x);
                    let cy = y + row_idx as f32 * (row_card_h + gap_y);
                    let art = Rect::from_min_size(pos2(cx, cy), vec2(card_w, art_h));
                    let card = Rect::from_min_size(pos2(cx, cy), vec2(card_w, row_card_h));
                    let hit = shelf_hit(browse, || bp.focus.item(ui, focus_id, card, clip, Place::Page));
                    if hit.focused {
                        bp.focus.hide_ring();
                        bp.bg_want = Some(id);
                    }
                    let right_clicked = browse
                        && hit
                            .response
                            .as_ref()
                            .is_some_and(egui::Response::secondary_clicked);
                    if browse && (hit.activated || right_clicked || (hit.focused && open_opts_key)) {
                        menu_target = Some((id, name.clone()));
                        bp.focus.current = Some(Id::unique(("bp-hidden-d01-opt", owner, id, 0usize)));
                        bp.focus.by_pointer = false;
                        ui.ctx().request_repaint();
                    }
                    if card.intersects(clip) {
                        let urls = [art::capsule(id), art::header(id)];
                        let _ = sp_capsule_card(
                            ui,
                            art,
                            &[&urls[0], &urls[1]],
                            &hit,
                            SpCapsuleStyle { glow_alpha: 0.0, sheen_e: 1.0, ring_sample: None },
                            vs,
                        );
                        if has_dates {
                            let strip = Rect::from_min_size(pos2(cx, art.bottom()), vec2(card_w, date_bar_h));
                            ui.painter().rect_filled(
                                strip,
                                egui::CornerRadius::ZERO,
                                if hit.focused { SpPalette::FOCUS_BG } else { SpPalette::SURFACE_TRANSLUCENT_15 },
                            );
                            if !date_label.is_empty() {
                                paint::line(
                                    ui.painter(),
                                    strip.center(),
                                    Align2::CENTER_CENTER,
                                    &date_label,
                                    w::font(11.5 * vs),
                                    if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL },
                                    (card_w - 10.0 * vs).max(1.0),
                                );
                            }
                        }
                        if hit.focused {
                            ui.painter().rect_stroke(
                                card,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new((2.0 * vs).max(1.5), SpPalette::FOCUS_BG),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                }
                y += count.div_ceil(cols) as f32 * (row_card_h + gap_y);
            }
        }

        // Centered D01 context menu overlay for Unhide / View page / Cancel.
        if let Some((target_id, ref target_name)) = menu_target.clone() {
            let screen = ui.max_rect();
            let row_h = (SpMetrics::FIELD_ROW_HEIGHT * vs).max(paint::MIN_HIT_TARGET_PX);
            let div_h = (2.0 * vs).max(1.0);
            let header_h = 40.0 * vs;
            let menu_w = (300.0 * vs).min((screen.width() - 32.0 * vs).max(200.0));
            let card_h = header_h + row_h * 3.0 + div_h * 2.0;
            let card = Rect::from_center_size(screen.center(), vec2(menu_w, card_h));
            let chrome = zoo::paint_d01_modal_shell(ui, screen, card, 1.0, vs, ui.is_enabled());
            let mp = ui.painter().with_clip_rect(card.intersect(screen));
            let head_r = Rect::from_min_size(card.min, vec2(card.width(), header_h));
            mp.rect_filled(head_r, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_4);
            paint::line(
                &mp,
                pos2(head_r.left() + zoo::CONTEXT_MENU_PAD_CSS * vs, head_r.center().y),
                Align2::LEFT_CENTER,
                target_name,
                w::font_semibold(14.5 * vs),
                SpPalette::FIELD_LABEL,
                (head_r.width() - zoo::CONTEXT_MENU_PAD_CSS * 2.0 * vs).max(1.0),
            );
            mp.rect_filled(
                Rect::from_min_size(pos2(card.left(), head_r.bottom()), vec2(card.width(), div_h)),
                egui::CornerRadius::ZERO,
                Color32::BLACK,
            );

            let high_contrast = is_high_contrast(bp);
            let opts = [
                (0usize, t!("Unhide"), false),
                (1usize, t!("View page"), true),
                (2usize, t!("Cancel"), false),
            ];
            let mut my = head_r.bottom() + div_h;
            let mut close_menu = chrome.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape));
            for (idx, label, div_after) in opts {
                let rid = Id::unique(("bp-hidden-d01-opt", owner, target_id, idx));
                if idx == 0 {
                    bp.preferred = Some(rid);
                }
                let r = Rect::from_min_size(pos2(card.left(), my), vec2(card.width(), row_h));
                let hit = bp.focus.item(ui, rid, r, card.intersect(screen), Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                }
                zoo::paint_context_menu_row(&mp, r, label, hit.focused, true, high_contrast, vs);
                if hit.activated && !bp.focus.moved {
                    match idx {
                        0 => {
                            restore = Some(target_id);
                            close_menu = true;
                        }
                        1 => {
                            menu_target = None;
                            ui.ctx().data_mut(|d| d.insert_temp(menu_key, menu_target));
                            bp.open(Page::Game(target_id), f.now);
                            return (y - top + 24.0 * vs).max(f.view.height());
                        }
                        _ => {
                            close_menu = true;
                        }
                    }
                }
                my = r.bottom();
                if div_after {
                    mp.rect_filled(
                        Rect::from_min_size(pos2(card.left(), my), vec2(card.width(), div_h)),
                        egui::CornerRadius::ZERO,
                        Color32::BLACK,
                    );
                    my += div_h;
                }
            }
            if close_menu {
                menu_target = None;
                bp.focus.current = Some(Id::unique(("bp-restore-hidden", owner, target_id)));
                bp.focus.by_pointer = false;
                ui.ctx().request_repaint();
            }
        }
        ui.ctx().data_mut(|d| d.insert_temp(menu_key, menu_target));

        if let Some(id) = restore {
            if !f.app.demo && with_library(f.app, f.actions, |lib, cx| lib.restore_managed_hidden(cx, owner, id)) == Some(true) {
                bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
            }
        }
        return (y - top + 24.0 * vs).max(f.view.height());
    }

    heading(ui, f, &mut y, t!("Hidden Games"));
    let h = 58.0 * f.s;
    let rect = |y| Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, h));
    if rows.as_ref().is_none_or(Vec::is_empty) {
        let status = if rows.is_none() { t!("Unavailable") } else {
            t!("No hidden games")
        };
        sp_row_info(ui.painter(), rect(y), t!("Hidden Games"), status, f.s);
        y += h;
    }
    let rows = rows.unwrap_or_default();
    if let Some(u) = reference.filter(|_| !rows.is_empty()) {
        // Live account data only: never fill empty slots with captured titles, counts, or art.
        let inset = 66.0*u;
        let grid = super::settings::gap7::CardGrid::hidden(f.view.width()-2.0*inset, u);
        let count = rows.len();
        let action = t!("Unhide");
        let start_top = y + 33.0*u;
        for (i, (name, id)) in rows.into_iter().enumerate() {
            let focus_id = Id::unique(("bp-restore-hidden", owner, id));
            if i == 0 { bp.preferred = Some(focus_id); }
            let (dx, dy) = grid.at(i);
            let art = Rect::from_min_size(pos2(f.view.left()+inset+dx, start_top+dy), vec2(grid.width, grid.art_h));
            let card = Rect::from_min_size(art.min, vec2(grid.width, grid.art_h+67.0*u));
            let hit = bp.focus.item(ui, focus_id, card, clip, Place::Page);
            if hit.activated { restore = Some(id); }
            if card.intersects(clip) {
                let urls = [art::capsule(id), art::header(id)];
                paint::art_tile(ui, &f.t, art, &[&urls[0], &urls[1]], &name, &hit, f.s, 1.0);
                if hit.focused { bp.focus.ring_around_clipped(card, 3.0*u, clip); }
                paint::line(ui.painter(),pos2(card.left(),art.bottom()+4.0*u), Align2::LEFT_TOP,
                    &name, w::font_medium(24.0*u),Color32::WHITE,grid.width);
                paint::line(ui.painter(),pos2(card.left(),art.bottom()+35.0*u), Align2::LEFT_TOP,
                    action, w::font(20.0*u),Color32::from_rgb(184,188,191),grid.width);
            }
        }
        y = start_top + count.div_ceil(grid.columns) as f32*grid.row_pitch;
    } else {
        for (i, (name, id)) in rows.into_iter().enumerate() {
            let focus_id = Id::unique(("bp-restore-hidden", owner, id));
            if i == 0 { bp.preferred = Some(focus_id); }
            if sp_row_action(ui, &mut bp.focus, focus_id, rect(y), clip, &name, None,
                Some(t!("Unhide")), false, f.s).activated {
                restore = Some(id);
            }
            y += h;
        }
    }
    if let Some(id) = restore {
        if !f.app.demo && with_library(f.app, f.actions, |lib, cx| lib.restore_managed_hidden(cx, owner, id)) == Some(true) {
            bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
        }
    }
    y - top + 24.0 * f.s
}

fn heading_text_top(y: &mut f32, s: f32) -> f32 {
    let text_top = *y + 4.0 * s;
    *y += 58.0 * s;
    text_top
}

pub(super) fn heading(ui: &Ui, f: &Frame, y: &mut f32, title: &str) -> Rect {
    if is_steam_skin(ui.ctx()) {
        use super::steam_skin::{SpPalette, SpTypography};
        let s = f.s;
        let left = f.view.left() + f.pad;
        let width = (f.view.width() - 2.0 * f.pad).max(1.0);
        let text_top = *y + 4.0 * s;
        let rect = paint::line(
            ui.painter(),
            pos2(left, text_top),
            Align2::LEFT_TOP,
            title,
            w::font_bold(SpTypography::PAGE_TITLE * s),
            SpPalette::HIGH_EMPHASIS,
            width,
        );
        let rule_y = text_top + (SpTypography::PAGE_TITLE + 10.0) * s;
        ui.painter().line_segment(
            [pos2(left, rule_y), pos2(left + width, rule_y)],
            egui::Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
        *y += 44.0 * s;
        return rect;
    }
    ui.painter().text(pos2(f.view.left() + f.pad, heading_text_top(y, f.s)),
        Align2::LEFT_TOP, title, w::font_bold(30.0 * f.s), f.t.text)
}

/// A shelf of `n` tiles that scrolls sideways to follow the focus. Returns
/// the tiles near the screen: (index, rect, hit).
fn shelf(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, y: &mut f32, key: &str, n: usize, tile: Vec2, id: impl Fn(usize) -> Id) -> Vec<(usize, Rect, Hit)> {
    shelf_with_input(bp, ui, f, y, key, n, tile, true, id)
}

fn shelf_hit(interactive: bool, register: impl FnOnce() -> Hit) -> Hit {
    if interactive { register() }
    else { Hit { activated: false, focused: false, glow: 0.0, response: None } }
}

// Paint live results underneath the keyboard without registering actionable
// page targets. This also covers the very frame X opens the OSK.
#[allow(clippy::too_many_arguments)]
fn shelf_with_input(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, y: &mut f32, key: &str,
    n: usize, tile: Vec2, interactive: bool, id: impl Fn(usize) -> Id) -> Vec<(usize, Rect, Hit)> {
    let gap = 26.0 * f.s;
    let width = f.view.width() - 2.0 * f.pad;
    let pos = bp.scroller(key).pos;
    let clip = ui.clip_rect();
    let mut out = Vec::new();
    for i in 0..n {
        let at = i as f32 * (tile.x + gap);
        let r = Rect::from_min_size(pos2(f.view.left() + f.pad + at - pos, *y), tile);
        let hit = shelf_hit(interactive, || bp.focus.item(ui, id(i), r, clip, Place::Page));
        if hit.focused && bp.focus.moved {
            bp.scroller(key).reveal(at, at + tile.x, width, tile.x * 0.6 + gap);
        }
        if r.right() > clip.left() - tile.x && r.left() < clip.right() + tile.x {
            out.push((i, r, hit));
        }
    }
    let sc = bp.scroller(key);
    // A sideways wheel or Shift+wheel over the row scrolls it (the focus
    // only follows the D-pad and keys).
    let row = Rect::from_min_max(pos2(f.view.left(), *y), pos2(f.view.right(), *y + tile.y));
    if interactive && ui.rect_contains_pointer(row) {
        let dx = ui.input(|i| i.smooth_scroll_delta.x);
        if dx != 0.0 {
            sc.target -= dx;
        }
    }
    sc.clamp(n as f32 * (tile.x + gap) - gap, width);
    sc.step(ui);
    *y += tile.y;
    out
}

/// A game's portrait art tile (with a caption under it) and what A does.
fn capsule(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, r: Rect, hit: &Hit, order: usize, id: AppId, name: &str, caption: &str, dim: bool) {
    let steam_skin = is_steam_skin(ui.ctx());
    let (k, dy) = appear_motion(ui, bp, order, f.app.prefs.bigpicture_instant_menus);
    let r = r.translate(vec2(0.0, dy * f.s));
    let mut c = paint::faded(ui, r.expand(40.0 * f.s), k);
    let sheen = (f.now - bp.focus.changed_at) as f32 / 0.7;
    let shown = if steam_skin {
        use super::steam_skin::SpPalette;
        use super::steam_ui::primitives::{SpCapsuleStyle, sp_capsule_card};
        let shown = sp_capsule_card(
            &c,
            r,
            &[&art::capsule(id), &art::header(id)],
            hit,
            SpCapsuleStyle { glow_alpha: 0.0, sheen_e: sheen, ring_sample: None },
            f.s,
        );
        if dim {
            c.painter().rect_filled(shown, paint::radius(2.0 * f.s), Color32::from_black_alpha((110.0 * (1.0 - hit.glow)) as u8));
        }
        if hit.focused {
            bp.focus.hide_ring();
            c.painter().rect_stroke(
                shown,
                paint::radius(2.0 * f.s),
                egui::Stroke::new((2.0 * f.s).max(1.5), SpPalette::FOCUS_BG),
                egui::StrokeKind::Inside,
            );
            bp.bg_want = Some(id);
        }
        shown
    } else {
        let shown = paint::art_tile(&mut c, &f.t, r, &[&art::capsule(id), &art::header(id)], name, hit, f.s, sheen);
        if dim {
            c.painter().rect_filled(shown, paint::radius(10.0 * f.s), Color32::from_black_alpha((110.0 * (1.0 - hit.glow)) as u8));
        }
        if hit.focused {
            bp.focus.ring_around(shown, 10.0 * f.s);
            bp.bg_want = Some(id);
        }
        shown
    };
    let _ = shown;
    let text_y = r.bottom() + 12.0 * f.s + 6.0 * f.s * hit.glow;
    let color = if steam_skin {
        if hit.focused { super::steam_skin::SpPalette::HIGH_EMPHASIS } else { super::steam_skin::SpPalette::GREYNEUTRAL_12 }
    } else {
        w::mix(f.t.text_dim, f.t.text, hit.glow)
    };
    paint::line(c.painter(), pos2(r.left(), text_y), Align2::LEFT_TOP, name, w::font_semibold(19.0 * f.s), color, r.width());
    if !caption.is_empty() {
        let caption_size = if f.view.width() <= 1400.0 { 18.0 } else { 16.0 };
        let cap_col = if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_11 } else { f.t.text_faint };
        paint::line(c.painter(), pos2(r.left(), text_y + 26.0 * f.s), Align2::LEFT_TOP, caption, w::font(caption_size * f.s), cap_col, r.width());
    }
}

/// A wide picture tile (store capsules, news) with up to two lines under it.
#[allow(clippy::too_many_arguments)]
fn wide(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, r: Rect, hit: &Hit, order: usize, urls: &[&str], title: &str, sub: &str, sub_color: Color32) -> Rect {
    let steam_skin = is_steam_skin(ui.ctx());
    let (k, dy) = appear_motion(ui, bp, order, f.app.prefs.bigpicture_instant_menus);
    let r = r.translate(vec2(0.0, dy * f.s));
    let mut c = paint::faded(ui, r.expand(40.0 * f.s), k);
    let sheen = (f.now - bp.focus.changed_at) as f32 / 0.7;
    let shown = if steam_skin {
        use super::steam_skin::SpPalette;
        use super::steam_ui::primitives::{SpCapsuleStyle, sp_capsule_card};
        let shown = sp_capsule_card(
            &c,
            r,
            urls,
            hit,
            SpCapsuleStyle { glow_alpha: 0.0, sheen_e: sheen, ring_sample: None },
            f.s,
        );
        if hit.focused {
            bp.focus.hide_ring();
            c.painter().rect_stroke(
                shown,
                paint::radius(2.0 * f.s),
                egui::Stroke::new((2.0 * f.s).max(1.5), SpPalette::FOCUS_BG),
                egui::StrokeKind::Inside,
            );
        }
        shown
    } else {
        let shown = paint::art_tile(&mut c, &f.t, r, urls, title, hit, f.s, sheen);
        if hit.focused {
            bp.focus.ring_around(shown, 10.0 * f.s);
        }
        shown
    };
    let text_y = r.bottom() + 12.0 * f.s + 6.0 * f.s * hit.glow;
    let color = if steam_skin {
        if hit.focused { super::steam_skin::SpPalette::HIGH_EMPHASIS } else { super::steam_skin::SpPalette::GREYNEUTRAL_12 }
    } else {
        w::mix(f.t.text_dim, f.t.text, hit.glow)
    };
    paint::line(c.painter(), pos2(r.left(), text_y), Align2::LEFT_TOP, title, w::font_semibold(19.0 * f.s), color, r.width());
    if !sub.is_empty() {
        paint::line(c.painter(), pos2(r.left(), text_y + 26.0 * f.s), Align2::LEFT_TOP, sub, w::font_medium(17.0 * f.s), sub_color, r.width());
    }
    shown
}

/// A pill button (AuroraDefault) or 1:1 SteamOS flat straight-edge `sp_button` (SteamGameMode).
#[allow(clippy::too_many_arguments)]
pub(super) fn button(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, at: egui::Pos2, min_w: f32, icon: Option<&str>, label: &str, kind: Kind, progress: Option<f32>) -> (Rect, Hit) {
    button_with_theme(bp, ui, &f.t, f.s, id, at, min_w, icon, label, kind, progress)
}

#[allow(clippy::too_many_arguments)]
fn button_with_theme(bp: &mut BigPicture, ui: &Ui, t: &ui::Theme, s: f32, id: Id, at: egui::Pos2, min_w: f32, icon: Option<&str>, label: &str, kind: Kind, progress: Option<f32>) -> (Rect, Hit) {
    if is_steam_skin(ui.ctx()) {
        use super::steam_skin::{SpMetrics, SpPalette, SpTypography};
        use super::steam_ui::primitives::{SpButtonKind, sp_button};
        let slot_h = 72.0 * s;
        let h = (50.0 * s).max(paint::MIN_HIT_TARGET_PX).min(slot_h);
        let wdt = paint::pill_width(ui, icon.is_some(), label, s).max(min_w);
        let r = Rect::from_min_size(pos2(at.x, at.y + (slot_h - h) * 0.5), vec2(wdt, h));
        if kind == Kind::Muted && progress.is_none() {
            let hit = bp.focus.item(ui, id, r, ui.clip_rect(), Place::Page);
            if hit.focused {
                bp.focus.hide_ring();
            }
            let p = ui.painter();
            let cr = paint::radius(SpMetrics::RADIUS_SM * s);
            let (bg, fg) = if hit.focused {
                (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
            } else {
                (SpPalette::GREYNEUTRAL_5, SpPalette::GREYNEUTRAL_10)
            };
            p.rect_filled(r, cr, bg);
            if !hit.focused {
                p.rect_stroke(r, cr, egui::Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
            }
            let txt = match (icon, label.is_empty()) {
                (Some(ic), false) => format!("{ic}  {label}"),
                (Some(ic), true) => ic.to_owned(),
                (None, _) => label.to_owned(),
            };
            paint::line(p, r.center(), Align2::CENTER_CENTER, &txt, w::font_bold(SpTypography::FIELD_LABEL * s), fg, (r.width() - 20.0 * s).max(1.0));
            return (Rect::from_min_size(at, vec2(wdt, slot_h)), hit);
        }
        let sp_kind = match kind {
            Kind::Play => SpButtonKind::PlayGreen,
            Kind::Primary => SpButtonKind::InstallBlue,
            Kind::Danger => SpButtonKind::Danger,
            Kind::Secondary | Kind::Muted => SpButtonKind::Neutral,
        };
        let hit = sp_button(ui, &mut bp.focus, id, r, ui.clip_rect(), icon, label, sp_kind, progress, s);
        return (Rect::from_min_size(at, vec2(wdt, slot_h)), hit);
    }
    let h = 72.0 * s;
    let wdt = paint::pill_width(ui, icon.is_some(), label, s).max(min_w);
    let r = Rect::from_min_size(at, vec2(wdt, h));
    let hit = bp.focus.item(ui, id, r, ui.clip_rect(), Place::Page);
    let shown = paint::pill(ui, t, r, icon, label, kind, &hit, s, progress);
    if hit.focused {
        bp.focus.ring_around(shown, shown.height() / 2.0);
    }
    (r, hit)
}

mod support;

/// Compact settings row with a clipped label and a separate status column.
pub(super) fn compact_row(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect, icon: &str, label: &str, value: &str) -> Hit {
    compact_row_with_theme(bp, ui, &f.t, f.s, id, rect, icon, label, value)
}

#[allow(clippy::too_many_arguments)]
fn compact_row_with_theme(bp: &mut BigPicture, ui: &Ui, t: &ui::Theme, s: f32, id: Id, rect: Rect, icon: &str, label: &str, value: &str) -> Hit {
    let steam_skin = is_steam_skin(ui.ctx());
    let rect = if steam_skin && rect.height() < 44.0 {
        Rect::from_min_size(rect.min, vec2(rect.width(), 44.0))
    } else {
        rect
    };
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
    let p = ui.painter();
    let text_x = rect.left() + 49.0 * s;
    let value_width = if value.is_empty() { 0.0 } else { rect.width() * 0.30 };
    if steam_skin {
        use super::steam_skin::{SpMetrics, SpPalette};
        if hit.focused {
            bp.focus.hide_ring();
        }
        let rad = paint::radius(SpMetrics::RADIUS_SM * s);
        let (fill, icon_col, label_col, val_col) = if hit.focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::FOCUS_INK, SpPalette::FOCUS_INK)
        } else {
            (SpPalette::GREYNEUTRAL_6, SpPalette::BLUE_8, SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_11)
        };
        p.rect_filled(rect, rad, fill);
        if !hit.focused {
            p.line_segment(
                [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
                egui::Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
            );
        }
        p.text(pos2(rect.left() + 23.0 * s, rect.center().y), Align2::CENTER_CENTER, icon, w::font(21.0 * s), icon_col);
        paint::line(p, pos2(text_x, rect.center().y), Align2::LEFT_CENTER, label, w::font_semibold(21.0 * s),
            label_col, rect.right() - text_x - value_width - 16.0 * s);
        if !value.is_empty() {
            paint::line(p, pos2(rect.right() - 16.0 * s, rect.center().y), Align2::RIGHT_CENTER, value, w::font_medium(18.0 * s),
                val_col, value_width);
        }
    } else {
        p.rect_filled(rect, paint::radius(10.0 * s), w::mix(t.surface, t.surface_hover, hit.glow));
        p.text(pos2(rect.left() + 23.0 * s, rect.center().y), Align2::CENTER_CENTER, icon, w::font(21.0 * s), t.accent);
        paint::line(p, pos2(text_x, rect.center().y), Align2::LEFT_CENTER, label, w::font_semibold(21.0 * s),
            t.text, rect.right() - text_x - value_width - 16.0 * s);
        if !value.is_empty() {
            paint::line(p, pos2(rect.right() - 16.0 * s, rect.center().y), Align2::RIGHT_CENTER, value, w::font_medium(18.0 * s),
                t.text_dim, value_width);
        }
        if hit.focused {
            bp.focus.ring_around(rect, 10.0 * s);
        }
    }
    hit
}

/// A big empty-state message with one way forward.
pub(super) fn empty(bp: &mut BigPicture, ui: &Ui, f: &Frame, y: f32, icon: &str, title: &str, body: &str, action: Option<(&str, &str)>) -> Option<bool> {
    let steam_skin = is_steam_skin(ui.ctx());
    let c = pos2(f.view.center().x, y + 150.0 * f.s);
    let p = ui.painter();
    let (icon_col, title_col, body_col) = if steam_skin {
        use super::steam_skin::SpPalette;
        (SpPalette::GREYNEUTRAL_10, SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_11)
    } else {
        (f.t.text_faint, f.t.text, f.t.text_dim)
    };
    p.text(c, Align2::CENTER_CENTER, icon, w::font((if steam_skin { 64.0 } else { 96.0 }) * f.s), icon_col);
    p.text(c + vec2(0.0, 90.0 * f.s), Align2::CENTER_CENTER, title, w::font_bold((if steam_skin { 26.0 } else { 34.0 }) * f.s), title_col);
    p.text(c + vec2(0.0, 136.0 * f.s), Align2::CENTER_CENTER, body, w::font((if steam_skin { 18.0 } else { 21.0 }) * f.s), body_col);
    let (icon2, label) = action?;
    let wdt = paint::pill_width(ui, true, label, f.s);
    let (_, hit) = button(bp, ui, f, Id::unique(("bp-empty", title)), c + vec2(-wdt / 2.0, 186.0 * f.s), wdt, Some(icon2), label, if steam_skin { Kind::Secondary } else { Kind::Primary }, None);
    Some(hit.activated)
}

fn open_game(bp: &mut BigPicture, f: &Frame, id: AppId) {
    let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&id)) || f.app.local.games.iter().any(|g| g.app_id == id);
    bp.open(if owned { Page::Game(id) } else { Page::StoreApp(id) }, f.now);
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GameButton {
    Normal,
    Resume,
    CurrentGameMenu,
}

fn game_button(in_game: bool, playing: Option<AppId>, id: AppId, action: MainAction) -> GameButton {
    if !in_game {
        return GameButton::Normal;
    }
    if playing == Some(id) || action == MainAction::Running {
        GameButton::Resume
    } else if action == MainAction::Play {
        GameButton::CurrentGameMenu
    } else {
        GameButton::Normal
    }
}

#[test]
fn overlay_primary_button_does_not_stop_or_replace_the_current_game() {
    assert_eq!(game_button(true, Some(42), 42, MainAction::Running), GameButton::Resume);
    assert_eq!(game_button(true, Some(42), 42, MainAction::Play), GameButton::Resume);
    assert_eq!(game_button(true, Some(42), 7, MainAction::Play), GameButton::CurrentGameMenu);
    assert_eq!(game_button(true, None, 7, MainAction::Play), GameButton::CurrentGameMenu);
    assert_eq!(game_button(true, Some(42), 7, MainAction::Install), GameButton::Normal);
    assert_eq!(game_button(false, Some(42), 42, MainAction::Running), GameButton::Normal);
}

// The same spot changes from Cancel to Play (or Stop) as an observer
// finishes. A tap or controller press aimed at the old action must not
// activate its replacement. Focus::end selects the new preferred item.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn launch_action_id(
    base: Id, action: MainAction, target: GameButton, cancel: Option<client::LaunchScope>,
) -> Id {
    if let Some(scope) = cancel {
        base.with(("cancel-launch", scope.turn_key()))
    } else if target == GameButton::Normal && action == MainAction::Preparing {
        base.with("waiting-launch")
    } else if target == GameButton::Normal && action == MainAction::Play {
        base.with("play")
    } else {
        base
    }
}

#[test]
fn cancel_press_cannot_retry_or_stop_a_game_on_the_exit_frame() {
    let base = Id::unique(("bp-game-main", 7u32));
    use client::{LaunchPhase as P, LaunchScope};
    let a = LaunchScope { owner: 7, login_epoch: 11, app_id: 7, turn: 3, phase: P::Prepare };
    let key = |scope| launch_action_id(base, MainAction::Preparing, GameButton::Normal, Some(scope));
    let cancel = key(a);
    let play = launch_action_id(base, MainAction::Play, GameButton::Normal, None);
    let waiting = launch_action_id(base, MainAction::Preparing, GameButton::Normal, None);
    assert_ne!(waiting, launch_action_id(base, MainAction::Running, GameButton::Normal, None));
    assert_ne!(cancel, play);
    for action in [MainAction::Running, MainAction::Install, MainAction::Update, MainAction::Preparing] {
        let other = launch_action_id(base, action, GameButton::Normal, None);
        assert_ne!(other, cancel);
        assert_ne!(other, play);
    }
    assert_eq!(play, launch_action_id(base, MainAction::Play, GameButton::Normal, None));
    assert_eq!(cancel, key(LaunchScope { phase: P::Spawn, ..a }));
    assert_ne!(cancel, key(LaunchScope { turn: 4, ..a }));
    assert_ne!(cancel, key(LaunchScope { login_epoch: 12, ..a }));
    assert_ne!(cancel, key(LaunchScope { owner: 8, ..a }));
}

/// Keep game stop behind the menu's existing confirmation.
fn main_button(a: MainAction, target: GameButton, waiting_for_steam: bool) -> (String, &'static str, Kind, Option<f32>) {
    match target {
        GameButton::Resume => return (t!("Return to game").into(), icons::PLAY, Kind::Play, None),
        GameButton::CurrentGameMenu => return (t!("Current game menu").into(), icons::LIST, Kind::Secondary, None),
        GameButton::Normal => (),
    }
    match a {
        MainAction::Play => (t!("Play").into(), icons::PLAY, Kind::Play, None),
        MainAction::Running => (t!("Stop").into(), icons::STOP, Kind::Danger, None),
        MainAction::Update => (t!("Update").into(), icons::DOWNLOAD, Kind::Primary, None),
        MainAction::Install => (t!("Install").into(), icons::DOWNLOAD, Kind::Primary, None),
        MainAction::Moving(progress) => (t!("Moving… {pct}%", pct = (progress * 100.0).round() as u32), icons::CLOCK, Kind::Muted, Some(progress)),
        MainAction::BackingUp(progress) => (t!("Backing up… {pct}%", pct = (progress * 100.0).round() as u32), icons::CLOCK, Kind::Muted, Some(progress)),
        MainAction::Preparing if waiting_for_steam => (t!("Waiting for Steam…").into(), icons::CLOCK, Kind::Muted, None),
        MainAction::Preparing => (t!("Preparing to launch…").into(), icons::CLOCK, Kind::Muted, None),
        MainAction::Syncing => (t!("Syncing Steam Cloud…").into(), icons::CLOUD_CHECK, Kind::Muted, None),
        MainAction::Queued => (t!("Queued").into(), icons::CLOCK, Kind::Muted, None),
        MainAction::Uninstalling => (t!("Uninstalling…").into(), icons::TRASH, Kind::Muted, None),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        MainAction::Finishing => (t!("Finishing…").into(), icons::CLOCK, Kind::Muted, None),
        MainAction::Busy { fraction, verifying, paused } => {
            let pct = (fraction * 100.0) as u32;
            // Says what A does: resume or pause (verifying can only be cancelled).
            let label = if paused {
                t!("Resume · {pct}%", pct = pct)
            } else if verifying {
                t!("Verifying… {pct}%", pct = pct)
            } else {
                t!("Pause · {pct}%", pct = pct)
            };
            (label, if paused { icons::PLAY } else { icons::DOWNLOAD }, Kind::Secondary, Some(fraction))
        }
        MainAction::DownloadIssue { paused, failed } => {
            let label = if paused && failed {
                t!("Download failed (paused)")
            } else if failed {
                t!("Download failed")
            } else {
                t!("Paused")
            };
            (label.into(), icons::DOWNLOAD, Kind::Secondary, None)
        }
        MainAction::StorePage => (t!("Store page").into(), icons::STORE, Kind::Primary, None),
    }
}

/// Decide whether to display the read-only Dynamic Collections discovery chip/row
/// in Big Picture Library (`L03.09`).
fn dynamic_collection_chip_copy(demo: bool, dynamic_count: usize) -> Option<(String, &'static str)> {
    if demo || dynamic_count == 0 {
        return None;
    }
    Some((
        t!("Dynamic collections ({n})", n = dynamic_count),
        t!("Dynamic collection rules are read-only in Aurora"),
    ))
}

fn is_cancelled_download_msg(error: Option<&str>) -> bool {
    error.map(str::trim).is_some_and(|s| {
        s.eq_ignore_ascii_case("cancelled")
            || s.eq_ignore_ascii_case("canceled")
            || s.eq_ignore_ascii_case("download canceled.")
            || s.eq_ignore_ascii_case("download cancelled.")
    })
}

/// Ensure Game Detail primary button NEVER reverts to a misleading `"Install"`
/// CTA while a failed, paused, or held download job sits in `state` (`L08.06`).
fn reconcile_detail_download_action(
    action: MainAction,
    state: &client::State,
    id: AppId,
) -> MainAction {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let held_action = state
        .held
        .rows
        .iter()
        .find(|row| row.request.app_id == id)
        .map(|row| match &row.reason {
            client::download::held::Reason::Saved => MainAction::Queued,
            client::download::held::Reason::Paused => MainAction::DownloadIssue {
                paused: true,
                failed: false,
            },
            client::download::held::Reason::PausedFailure(_) => MainAction::DownloadIssue {
                paused: true,
                failed: true,
            },
            _ => MainAction::DownloadIssue {
                paused: false,
                failed: true,
            },
        })
        .or_else(|| {
            state
                .held
                .paused
                .as_ref()
                .filter(|(app, _)| *app == id)
                .map(|_| MainAction::DownloadIssue {
                    paused: true,
                    failed: true,
                })
        });
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let held_action: Option<MainAction> = None;

    match action {
        MainAction::DownloadIssue { paused, failed } => {
            if let Some(MainAction::DownloadIssue {
                paused: h_paused,
                failed: h_failed,
            }) = held_action
            {
                MainAction::DownloadIssue {
                    paused: paused || h_paused,
                    failed: failed || h_failed,
                }
            } else {
                MainAction::DownloadIssue { paused, failed }
            }
        }
        MainAction::Install | MainAction::Update | MainAction::StorePage => {
            if let Some(resolved) = held_action {
                return resolved;
            }
            if state.download_queue.contains(&id) {
                return MainAction::Queued;
            }
            if let Some(d) = state.downloads.get(&id)
                && d.phase == model::DownloadPhase::Failed
                && !is_cancelled_download_msg(d.error.as_deref())
            {
                return MainAction::DownloadIssue {
                    paused: d.paused,
                    failed: true,
                };
            }
            action
        }
        other => other,
    }
}

/// Localized subtitle for Game Detail mirroring the Downloads queue status
/// whenever a download is paused after an error or failed (`L08.06`).
fn detail_download_issue_subtitle(
    action: MainAction,
    state: &client::State,
    id: AppId,
) -> Option<&'static str> {
    let resolved = reconcile_detail_download_action(action, state, id);
    match resolved {
        MainAction::DownloadIssue { failed: true, .. } => {
            Some(t!("Download paused after an error. Resume or review in Downloads."))
        }
        MainAction::DownloadIssue {
            paused: true,
            failed: false,
        } => Some(t!("Paused")),
        _ => None,
    }
}

/// Extract a sanitized missing saved compatibility tool name from a cached
/// launch-mode preview error (`G02a.06`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn detect_missing_compat_tool(mode: Option<&client::LaunchMode>) -> Option<String> {
    let client::LaunchMode::NoSteam { reason } = mode? else {
        return None;
    };
    let raw = client::missing_compat_tool_name(reason)?;
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

// Both detail surfaces use the same stable, pin-first store order.
pub(super) fn game_notes_ordered_rows(doc: &local::notes::GameNotes) -> Vec<&local::notes::NoteEntry> {
    doc.sorted_notes()
}

pub(super) fn game_note_summary(raw: &str) -> String {
    let mut chars = raw.trim().chars()
        .filter(|ch| !ch.is_control() || ch.is_whitespace())
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch });
    let mut summary: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        summary.push('…');
    }
    summary
}

#[test]
fn detail_main_button_reflects_failed_and_paused_download_issue() {
    let (install_label, _, _, _) = main_button(MainAction::Install, GameButton::Normal, false);
    let (paused_failed, _, kind_pf, _) = main_button(
        MainAction::DownloadIssue { paused: true, failed: true },
        GameButton::Normal,
        false,
    );
    let (failed, _, kind_f, _) = main_button(
        MainAction::DownloadIssue { paused: false, failed: true },
        GameButton::Normal,
        false,
    );
    let (paused, _, kind_p, _) = main_button(
        MainAction::DownloadIssue { paused: true, failed: false },
        GameButton::Normal,
        false,
    );
    assert_ne!(paused_failed, install_label);
    assert_ne!(failed, install_label);
    assert_ne!(paused, install_label);
    assert!(matches!(kind_pf, Kind::Secondary));
    assert!(matches!(kind_f, Kind::Secondary));
    assert!(matches!(kind_p, Kind::Secondary));
}

use crate::bigpicture::steam_skin_switch::is_steam_skin_ctx as is_steam_skin;

/// True interface accessibility high-contrast setting, decoupled from the
/// FPS-counter ink preference (`fps_high_contrast`).
fn is_high_contrast(bp: &mut BigPicture) -> bool {
    bp.settings.ensure_accessibility_loaded().high_contrast
}

fn steam_views_scale_for(bp: &mut BigPicture, ui: &Ui, base_scale: f32) -> f32 {
    let acc = bp.settings.ensure_accessibility_loaded();
    let standard_text_scale = acc.ui_text_scale_pct == 100;
    let high_contrast = acc.high_contrast;
    super::steam_skin_views::steam_views_css_scale(
        ui.ctx().content_rect(),
        base_scale,
        ui.ctx().pixels_per_point(),
        standard_text_scale,
        high_contrast,
    )
}

/// Single-`1.42×` SteamOS CSS scale for Downloads / Media / Search views under
/// standard 100% text scale and non-high-contrast mode.
pub(super) fn steam_views_scale(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> f32 {
    steam_views_scale_for(bp, ui, f.s)
}

/// In this view both Playable and Verified qualify; preserve the distinct badge.
/// Explicit PICS SteamOS compatibility is not inferred from a Deck badge.
fn is_steamos_compatible_app(app: &model::OwnedApp) -> bool {
    library_search::SteamOsFilter::Compatible.includes(Some(app.steamos_compat))
}

/// PICS supplies lowercase kinds. Keep local-only installations with unknown type
/// accessible offline, but never count known tools, videos or applications as games.
fn game_kind(kind: Option<&str>) -> bool {
    matches!(kind, None | Some("" | "game" | "demo"))
}

fn steam_genre_name(id: u32) -> Option<&'static str> {
    match id {
        1 => Some("Action"),
        2 => Some("Strategy"),
        3 => Some("RPG"),
        4 => Some("Casual"),
        9 => Some("Racing"),
        18 => Some("Sports"),
        23 => Some("Indie"),
        25 => Some("Adventure"),
        28 => Some("Simulation"),
        29 => Some("Massively Multiplayer"),
        37 => Some("Free to Play"),
        51 => Some("Animation & Modeling"),
        56 => Some("Utilities"),
        57 => Some("Video Production"),
        59 => Some("Game Development"),
        70 => Some("Early Access"),
        _ => None,
    }
}

fn matches_steam_library_filter(
    filter: &library_search::LibraryFilterState,
    great_on_deck: bool,
    app: Option<&model::OwnedApp>,
    installed_local: bool,
    installed_remote: bool,
) -> bool {
    if !filter.extra.catalog_matches(app.map_or(&[][..], |o| o.categories.as_slice()),
        app.map_or(&[][..], |o| o.supported_languages.as_slice())) { return false; }
    if great_on_deck && !app.is_some_and(is_steamos_compatible_app) {
        return false;
    }
    let mut tags: Vec<&str> = Vec::new();
    if let Some(o) = app {
        for &gid in &o.genres {
            if let Some(label) = steam_genre_name(gid) {
                tags.push(label);
            }
        }
    }
    let entry = library_search::LibraryFacetEntry {
        deck_compat: app.map(|o| o.deck.min(3)),
        steamos_compat: app.map(|o| o.steamos_compat),
        controller_full: app.is_some_and(|o| o.categories.contains(&28)),
        installed_local,
        installed_remote,
        genres_and_tags: &tags,
    };
    filter.matches(&entry)
}

#[derive(Clone)]
struct RecentGamesCache {
    fingerprint: u64,
    entries: std::sync::Arc<Vec<(AppId, String, u64)>>,
}

fn recent_games_fingerprint(app: &SteamApp, hidden: &std::collections::BTreeSet<AppId>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::offline_ui::session_owner(&app.state).hash(&mut h);
    // Replacements of an equally long catalog/history can change displayed names.
    (app.local_rev, app.apps_rev, app.player_games_rev).hash(&mut h);
    crate::offline_ui::owns_local_history(&app.state, &app.local.accounts).hash(&mut h);
    for row in &app.state.offline_playtime {
        row.hash(&mut h);
    }
    if let Some(Ok(list)) = app.state.player_games.get(&app.state.steam_id) {
        list.len().hash(&mut h);
        for g in list {
            g.app_id.hash(&mut h);
            g.last_played.hash(&mut h);
        }
    }
    app.local.games.len().hash(&mut h);
    for g in &app.local.games {
        g.app_id.hash(&mut h);
        g.last_played.hash(&mut h);
    }
    hidden.hash(&mut h);
    h.finish()
}

/// Cached wrapper around [`recent_games`] keyed by a zero-allocation fingerprint.
fn cached_recent_games(
    ui: &Ui,
    app: &SteamApp,
    hidden: &std::collections::BTreeSet<AppId>,
) -> std::sync::Arc<Vec<(AppId, String, u64)>> {
    let fp = recent_games_fingerprint(app, hidden);
    let key = Id::unique("bp-recent-games-cache");
    if let Some(cached) = ui.ctx().data(|d| d.get_temp::<RecentGamesCache>(key))
        && cached.fingerprint == fp
    {
        return cached.entries;
    }
    let entries = std::sync::Arc::new(recent_games(&app.state, &app.local, hidden));
    ui.ctx().data_mut(|d| {
        d.insert_temp(key, RecentGamesCache { fingerprint: fp, entries: entries.clone() });
    });
    entries
}

// egui records the Debug source of root IDs in debug builds. Retain the
// original hash and all scope discriminators without formatting private data.
struct PrivateUiIdSource<T>(T);

impl<T: std::hash::Hash> std::hash::Hash for PrivateUiIdSource<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<T> std::fmt::Debug for PrivateUiIdSource<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<private UI identity>")
    }
}

pub(super) fn private_ui_id(source: impl std::hash::Hash) -> Id {
    Id::unique(PrivateUiIdSource(source))
}

#[test]
fn private_ui_id_preserves_hash_without_exposing_source() {
    #[derive(Hash)]
    struct SyntheticPrivate(u64);
    let source = ("synthetic-opaque-ui-id", SyntheticPrivate(42));
    assert_eq!(format!("{:?}", PrivateUiIdSource(&source)), "<private UI identity>");
    assert_eq!(private_ui_id(source), Id::unique(("synthetic-opaque-ui-id", 42_u64)));
    assert_ne!(
        private_ui_id(("synthetic-opaque-ui-id", SyntheticPrivate(43))),
        Id::unique(("synthetic-opaque-ui-id", 42_u64)),
    );
}

// Exactly one live projection per viewport. Each disk read has a fresh
// request ticket and a receiver owned by that projection, not by the worker.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GameNotesScope {
    pub owner: u64,
    pub app_id: AppId,
    pub view: Id,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GameNotesTicket {
    scope: GameNotesScope,
    request: u64,
}

#[derive(Clone)]
pub(super) enum GameNotesRead {
    Loading,
    Empty,
    Ready(std::sync::Arc<local::notes::GameNotes>),
    Failed,
}

#[derive(Clone)]
pub(super) struct GameNotesSnapshot {
    pub ticket: GameNotesTicket,
    pub read: GameNotesRead,
    pub open_note: Option<u64>,
}

type GameNotesReceiver = std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<GameNotesSnapshot>>>;

#[derive(Clone)]
struct GameNotesAttempt {
    snapshot: GameNotesSnapshot,
    reply: Option<GameNotesReceiver>,
    last_frame: u64,
}

fn game_notes_loaded(result: local::notes::Result<local::notes::GameNotes>) -> GameNotesRead {
    match result {
        Ok(doc) if doc.notes.is_empty() => GameNotesRead::Empty,
        Ok(doc) => GameNotesRead::Ready(std::sync::Arc::new(doc)),
        // NotesError may contain a private file path. It is deliberately
        // dropped here rather than retained, formatted, published or logged.
        Err(_) => GameNotesRead::Failed,
    }
}

impl GameNotesAttempt {
    fn start(ctx: &egui::Context, scope: GameNotesScope) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let ticket = GameNotesTicket { scope, request: NEXT.fetch_add(1, Ordering::Relaxed) };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let viewport = ctx.viewport_id();
        let wake = ctx.clone();
        let started = std::thread::Builder::new().name("game-notes-read".into()).spawn(move || {
            let read = game_notes_loaded(local::notes::NotesStore::default_store()
                .and_then(|store| store.load(scope.owner, scope.app_id)));
            if tx.try_send(GameNotesSnapshot { ticket, read, open_note: None }).is_ok() {
                wake.request_repaint_of(viewport);
            }
        }).is_ok();
        Self {
            snapshot: GameNotesSnapshot { ticket, read: if started { GameNotesRead::Loading } else { GameNotesRead::Failed }, open_note: None },
            reply: started.then(|| std::sync::Arc::new(std::sync::Mutex::new(rx))),
            last_frame: ctx.cumulative_frame_nr(),
        }
    }

    fn accept(&mut self, reply: GameNotesSnapshot) {
        if self.snapshot.ticket == reply.ticket && matches!(&self.snapshot.read, GameNotesRead::Loading) {
            self.snapshot = reply;
            self.reply = None;
        }
    }

    fn select_note(&mut self, ticket: GameNotesTicket, id: Option<u64>) -> bool {
        if self.snapshot.ticket != ticket || self.snapshot.open_note == id {
            return false;
        }
        let GameNotesRead::Ready(doc) = &self.snapshot.read else { return false };
        if id.is_some_and(|id| !doc.notes.iter().any(|note| note.id == id)) {
            return false;
        }
        self.snapshot.open_note = id;
        true
    }

    fn poll(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(reply) = self.reply.as_ref() else { return };
        let next = reply.lock().map(|rx| rx.try_recv()).unwrap_or(Err(TryRecvError::Disconnected));
        match next {
            Ok(reply) => self.accept(reply),
            Err(TryRecvError::Disconnected) => {
                self.accept(GameNotesSnapshot { ticket: self.snapshot.ticket, read: GameNotesRead::Failed, open_note: None });
            }
            Err(TryRecvError::Empty) => {}
        }
    }
}

fn game_notes_slot(ctx: &egui::Context) -> Id {
    Id::unique(("bp-active-game-notes-v2", ctx.viewport_id()))
}

#[derive(Clone, Copy)]
struct GameNoteBackPaint {
    ticket: GameNotesTicket,
    note: u64,
    row: Id,
    close: Id,
    frame: u64,
    viewport_rect: egui::Rect,
}

#[derive(Clone, Copy, Default)]
struct GameNoteBackEdges {
    painted: Option<GameNoteBackPaint>,
    consumed: Option<(GameNotesTicket, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GameNoteBack {
    Collapsed(Id),
    Duplicate,
}

fn game_note_back_slot(ctx: &egui::Context) -> Id {
    Id::unique(("bp-game-note-back-edges", ctx.viewport_id()))
}

/// Paint is evidence, never a second source of selection. A covered or
/// unpainted pass cannot renew it; keep only this frame's duplicate fence.
pub(super) fn begin_game_note_back_paint(ctx: &egui::Context) {
    let key = game_note_back_slot(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        if let Some(mut edges) = data.get_temp::<GameNoteBackEdges>(key) {
            edges.painted = None;
            edges.consumed = edges.consumed.filter(|(_, consumed)| *consumed == frame);
            if edges.consumed.is_some() {
                data.insert_temp(key, edges);
            } else {
                data.remove_temp::<GameNoteBackEdges>(key);
            }
        }
    });
}

pub(super) fn record_game_note_back_paint(
    ctx: &egui::Context, ticket: GameNotesTicket, note: u64, row: Id, close: Id,
) {
    if ctx.will_discard() {
        return;
    }
    let key = game_note_back_slot(ctx);
    let note_slot = game_notes_slot(ctx);
    let proof = GameNoteBackPaint {
        ticket, note, row, close, frame: ctx.cumulative_frame_nr(),
        viewport_rect: ctx.content_rect(),
    };
    ctx.data_mut(|data| {
        if !data.get_temp::<GameNotesAttempt>(note_slot).is_some_and(|attempt| {
            attempt.snapshot.ticket == ticket && attempt.snapshot.open_note == Some(note)
        }) {
            return;
        }
        let mut edges = data.get_temp::<GameNoteBackEdges>(key).unwrap_or_default();
        edges.painted = Some(proof);
        data.insert_temp(key, edges);
    });
}

pub(super) fn consume_game_note_back(
    ctx: &egui::Context, scope: GameNotesScope, focus: Option<Id>,
) -> Option<GameNoteBack> {
    let slot = game_notes_slot(ctx);
    let key = game_note_back_slot(ctx);
    let frame = ctx.cumulative_frame_nr();
    let viewport_rect = ctx.content_rect();
    ctx.data_mut(|data| {
        let mut attempt = data.get_temp::<GameNotesAttempt>(slot)?;
        let ticket = attempt.snapshot.ticket;
        if ticket.scope != scope {
            return None;
        }
        let mut edges = data.get_temp::<GameNoteBackEdges>(key)?;
        if edges.consumed == Some((ticket, frame)) {
            return Some(GameNoteBack::Duplicate);
        }
        let paint = edges.painted?;
        if paint.ticket != ticket || paint.frame.wrapping_add(1) != frame
            || paint.viewport_rect != viewport_rect || attempt.snapshot.open_note != Some(paint.note)
            || !focus.is_some_and(|id| id == paint.row || id == paint.close)
        {
            return None;
        }
        let GameNotesRead::Ready(doc) = &attempt.snapshot.read else { return None };
        if !doc.notes.iter().any(|note| note.id == paint.note)
            || !attempt.select_note(ticket, None)
        {
            return None;
        }
        data.insert_temp(slot, attempt);
        edges.painted = None;
        edges.consumed = Some((ticket, frame));
        data.insert_temp(key, edges);
        Some(GameNoteBack::Collapsed(paint.row))
    })
}

pub(super) fn clear_game_notes(ctx: &egui::Context) {
    let slot = game_notes_slot(ctx);
    let back_slot = game_note_back_slot(ctx);
    ctx.data_mut(|data| {
        data.remove::<GameNotesAttempt>(slot);
        data.remove::<GameNoteBackEdges>(back_slot);
    });
}

pub(super) fn observe_game_notes(ui: &Ui, scope: Option<GameNotesScope>) -> Option<GameNotesSnapshot> {
    let ctx = ui.ctx();
    let Some(scope) = scope else {
        clear_game_notes(ctx);
        return None;
    };
    let slot = game_notes_slot(ctx);
    let frame = ctx.cumulative_frame_nr();
    let old = ctx.data(|data| data.get_temp::<GameNotesAttempt>(slot));
    let mut attempt = match old {
        Some(attempt) if attempt.snapshot.ticket.scope == scope
            && (attempt.last_frame == frame || attempt.last_frame.wrapping_add(1) == frame) => attempt,
        _ => {
            // Drop the old receiver before reading a different owner/visit.
            clear_game_notes(ctx);
            GameNotesAttempt::start(ctx, scope)
        }
    };
    attempt.last_frame = frame;
    attempt.poll();
    let snapshot = attempt.snapshot.clone();
    ctx.data_mut(|data| data.insert_temp(slot, attempt));
    Some(snapshot)
}

pub(super) fn retry_game_notes(ui: &Ui, ticket: GameNotesTicket) {
    let ctx = ui.ctx();
    let slot = game_notes_slot(ctx);
    if ctx.data(|data| data.get_temp::<GameNotesAttempt>(slot))
        .is_some_and(|a| a.snapshot.ticket == ticket && matches!(a.snapshot.read, GameNotesRead::Failed))
    {
        let next = GameNotesAttempt::start(ctx, ticket.scope);
        ctx.data_mut(|data| data.insert_temp(slot, next));
        ctx.request_repaint();
    }
}

pub(super) fn select_game_note(ui: &Ui, ticket: GameNotesTicket, id: Option<u64>) {
    let ctx = ui.ctx();
    let slot = game_notes_slot(ctx);
    let changed = ctx.data_mut(|data| {
        let Some(mut attempt) = data.get_temp::<GameNotesAttempt>(slot) else { return false };
        if !attempt.select_note(ticket, id) {
            return false;
        }
        data.insert_temp(slot, attempt);
        true
    });
    if changed {
        ctx.request_repaint();
    }
}

#[derive(Clone)]
struct CachedSoundtrackAlbum {
    app_id: AppId,
    dir: std::path::PathBuf,
    album: std::sync::Arc<Option<local::soundtrack::SoundtrackAlbum>>,
}

fn cached_soundtrack_album(
    ui: &Ui,
    app_id: AppId,
    dir: &std::path::Path,
) -> std::sync::Arc<Option<local::soundtrack::SoundtrackAlbum>> {
    let key = Id::unique(("bp-soundtrack-album", app_id));
    if let Some(cached) = ui.ctx().data(|d| d.get_temp::<CachedSoundtrackAlbum>(key))
        && cached.app_id == app_id
        && cached.dir == dir
    {
        return cached.album;
    }
    let loaded = local::soundtrack::enumerate_soundtrack_tracks(dir).ok();
    let album = std::sync::Arc::new(loaded);
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            key,
            CachedSoundtrackAlbum {
                app_id,
                dir: dir.to_path_buf(),
                album: album.clone(),
            },
        );
    });
    album
}

pub(super) fn game_notes_scope(
    bp: &BigPicture, app: &SteamApp, app_id: AppId, steam: bool,
) -> Option<GameNotesScope> {
    if app.demo || app.exiting || app_id == 0 || bp.in_game() || bp.page() != Page::Game(app_id) {
        return None;
    }
    let owner = crate::offline_ui::session_owner(&app.state)?;
    let login = app.qam_identity_epochs().0;
    Some(GameNotesScope {
        owner,
        app_id,
        view: Id::unique(("bp-notes-visit", login, bp.page_focus_epoch, bp.page_since.to_bits(), steam)),
    })
}

fn toggle_favorite_with_feedback(bp: &mut BigPicture, f: &mut Frame, id: AppId, _was_fav: bool) {
    // The supplied writer has not returned an owner/request-scoped receipt
    // here. Refresh the projection, but no success toast, sound or Undo.
    with_library(f.app, f.actions, |lib, cx| lib.toggle_favorite(cx, id));
    bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
}

/// Recently played games merged across account history and local installs, newest first.
fn recent_games(
    state: &client::State,
    local: &local::LocalState,
    hidden: &std::collections::BTreeSet<AppId>,
) -> Vec<(AppId, String, u64)> {
    let Some(owner) = crate::offline_ui::session_owner(state) else {
        return Vec::new();
    };
    let account = state
        .player_games
        .get(&owner)
        .and_then(|r| r.as_ref().ok())
        .into_iter()
        .flatten()
        .filter_map(|g| Some((g.app_id, g.name.clone(), g.last_played?)));
    let local = crate::offline_ui::personal_games(state, local)
        .iter()
        .filter_map(|g| Some((g.app_id, g.name.clone(), g.last_played?)));
    crate::builtin::library::sort::select_recently_played(account, local, Some(hidden))
}

#[test]
fn recent_home_history_requires_the_active_owner_and_respects_hidden_apps() {
    let mut state = client::State::default();
    let mut local = local::LocalState::default();
    let mut hidden = std::collections::BTreeSet::new();
    let login = |owner| client::Event::LoggedIn { steam_id: owner, account: "fixture".into() };
    let snapshot = |owner| client::Event::PlayerGames {
        steam_id: owner,
        result: Ok(vec![model::PlayerGame {
            app_id: 12, name: "cached game".into(), last_played: Some(25),
            ..Default::default()
        }]),
    };
    state.apply(&login(7));
    state.apply(&snapshot(7));
    assert_eq!(recent_games(&state, &local, &hidden), vec![(12, "cached game".into(), 25)]);
    hidden.insert(12);
    assert!(recent_games(&state, &local, &hidden).is_empty());
    hidden.clear();
    state.phase = client::state::Phase::Connecting;
    assert!(recent_games(&state, &local, &hidden).is_empty());
    state.apply(&login(8));
    state.apply(&snapshot(7));
    assert!(recent_games(&state, &local, &hidden).is_empty());
    let local_account = |steam_id| model::LocalAccount {
        steam_id, most_recent: true, account_name: String::new(),
        persona_name: String::new(), last_login: None,
    };
    local.games.push(model::InstalledGame {
        app_id: 14, name: "same-account local fallback".into(), install_dir: Default::default(),
        library: Default::default(), size_on_disk: 0, last_updated: None, last_update_bytes: None,
        last_played: Some(30), playtime_minutes: Some(2), state: model::InstallState::Installed,
    });
    local.accounts = vec![local_account(7)];
    assert!(recent_games(&state, &local, &hidden).is_empty());
    local.accounts = vec![local_account(8)];
    assert_eq!(recent_games(&state, &local, &hidden),
        vec![(14, "same-account local fallback".into(), 30)]);
}

// ---------- Home ----------

// Y belongs to the game that actually displayed the hint. Reordering the
// shelf or changing account between frames must not redirect it.
fn home_manage(
    bp: &mut BigPicture, state: &client::State, target: Option<(Id, AppId)>,
    installed: Option<&InstalledRows>, pressed: bool, now: f64,
) {
    let previous = bp.home_manage.take();
    let Some((key, id)) = target else { return };
    if !client::STANDALONE_ARM || bp.in_game() || bp.launch_dialog || bp.page() != Page::Tab(Tab::Home)
        || bp.focus.current != Some(key) || id == 0 || state.steam_id == 0
        || state.phase != client::state::Phase::LoggedIn || state.account == "demo"
    {
        return;
    }
    // Recent history can contain store-only entries. Keep A on those cards.
    let owned = state.apps.as_ref().and_then(|apps| apps.get(&id));
    // Soundtracks are never a Manage target (they are read-only audio content).
    if owned.is_some_and(|game| local::is_music_kind(&game.kind)) {
        return;
    }
    if !owned.map_or_else(|| installed.is_some_and(|rows| rows.contains_key(&id)), |game| !game.is_dlc()) {
        return;
    }
    bp.home_manage = Some((state.steam_id, key, id));
    if pressed && previous == bp.home_manage {
        bp.open(Page::GameManage(id), now);
    }
}

/// Pick the home hero row, skipping soundtracks entirely (including offline
/// local-only audio) so they neither become a hero nor a Manage target.
fn home_row(
    rows: &InstalledRows,
    recent: &[(AppId, String, u64)],
    hidden: &std::collections::BTreeSet<AppId>,
    state: &client::State,
    local: &local::LocalState,
) -> Option<(AppId, usize)> {
    if let Some(entry) = recent.iter().find(|entry| {
        rows.contains_key(&entry.0) && !is_soundtrack_app(state, local, entry.0)
    }) {
        return rows.get(&entry.0).map(|row| (entry.0, *row));
    }
    rows.iter()
        .find(|entry| !hidden.contains(entry.0) && !is_soundtrack_app(state, local, *entry.0))
        .map(|(id, row)| (*id, *row))
}

// Store one immutable projection per screen and context. Cloning the cache handle
// retains the allocation; unlike get_temp::<Model> it never clones a model.
struct SteamModelCache<M> {
    fingerprint: u64,
    model: std::sync::Arc<M>,
}

impl<M> Clone for SteamModelCache<M> {
    fn clone(&self) -> Self {
        Self { fingerprint: self.fingerprint, model: std::sync::Arc::clone(&self.model) }
    }
}

impl<M> SteamModelCache<M> {
    fn matching(self, fingerprint: u64) -> Option<std::sync::Arc<M>> {
        (self.fingerprint == fingerprint).then_some(self.model)
    }
}

type HomeModelCache = SteamModelCache<super::steam_ui::home::HomeModel>;
type LibraryModelCache = SteamModelCache<super::steam_ui::library::LibraryModel>;

#[cfg(test)]
#[test]
fn steam_model_cache_reuses_only_a_matching_snapshot() {
    use std::sync::Arc;
    // The model does not implement Clone, so a hit cannot deep-copy it.
    struct Probe;
    let model = Arc::new(Probe);
    let cache = SteamModelCache { fingerprint: 7, model: Arc::clone(&model) };
    assert!(Arc::ptr_eq(&model, &cache.clone().matching(7).unwrap()));
    assert!(cache.matching(8).is_none());
}

// News has an asynchronous loading-to-ready transition and no public revision.
// Observe exactly the source that the model will consume, including equal-length
// replacement posts. Never freeze an empty loading frame behind the model cache.
struct HomeNewsInputs {
    enabled: bool,
    loading: bool,
    posts: Vec<(AppId, usize, store::events::GameEvent)>,
}

fn home_news_inputs(
    f: &mut Frame, installed: Option<&InstalledRows>, recent: &[(AppId, String, u64)],
    hidden: &std::collections::BTreeSet<AppId>,
) -> HomeNewsInputs {
    let enabled = f.app.shared_flags().lock().unwrap_or_else(|e| e.into_inner()).show_whats_new;
    if !enabled { return HomeNewsInputs { enabled, loading: false, posts: Vec::new() }; }
    let first = f.app.state.playing
        .filter(|&id| !is_soundtrack_app(&f.app.state, &f.app.local, id))
        .or_else(|| {
            let (_, i) = home_row(installed?, recent, hidden, &f.app.state, &f.app.local)?;
            Some(folder_rows(f.app).get(i)?.app_id)
        });
    let ids: Vec<_> = first.into_iter().chain(recent.iter().map(|g| g.0).filter(|id| Some(*id) != first)).collect();
    let (posts, loading) = with_library(f.app, f.actions, |lib, _| lib.home_whats_new_posts(&ids)).unwrap_or_default();
    HomeNewsInputs { enabled, loading, posts }
}

// Catalog/local/player revisions are produced when snapshots are replaced. Mutable
// unversioned inputs (presence, history and progress) must not be keyed by len alone.
fn steam_source_fingerprint(app: &SteamApp, folders: &FolderCheck) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let state = &app.state;
    (state.steam_id, state.account.as_str(), app.demo, std::mem::discriminant(&state.phase),
        state.online(), state.playing, state.playing_revision, i18n::language().steam_name()).hash(&mut h);
    (app.local_rev, app.apps_rev, app.player_games_rev, state.apps.as_ref().map(|r| r.len()),
        app.local.games.len(), app.local.steam_root.as_path()).hash(&mut h);
    folders.fingerprint.hash(&mut h);
    folders.ready.get().hash(&mut h);
    for g in folder_rows(app) {
        (g.app_id, &g.name, g.last_updated, g.last_update_bytes, g.last_played, g.playtime_minutes,
            g.size_on_disk, std::mem::discriminant(&g.state)).hash(&mut h);
    }
    crate::offline_ui::owns_local_history(state, &app.local.accounts).hash(&mut h);
    for row in &state.offline_playtime { row.hash(&mut h); }
    let history = state.player_games.get(&state.steam_id).and_then(|r| r.as_ref().ok());
    history.map(Vec::len).hash(&mut h);
    if let Some(history) = history {
        for g in history { (g.app_id, &g.name, g.playtime_minutes, g.playtime_2weeks, g.last_played).hash(&mut h); }
    }
    for (id, rel) in &state.friends {
        if *rel != model::Relationship::Friend { continue; }
        id.hash(&mut h);
        state.personas.get(id).map(|p| (p.steam_id, &p.name, std::mem::discriminant(&p.state),
            p.game_app_id, &p.game_name, &p.avatar_hash, &p.rich_status, p.last_logoff)).hash(&mut h);
    }
    state.download_queue.hash(&mut h);
    for (app, d) in &state.downloads {
        let (done, total) = d.shown();
        let percent = (u128::from(done) * 100).checked_div(u128::from(total));
        (app, std::mem::discriminant(&d.phase), d.paused, &d.error, percent).hash(&mut h);
    }
    h.finish()
}

fn hash_home_news(news: &HomeNewsInputs, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    (news.enabled, news.loading, news.posts.len()).hash(h);
    for (id, ix, e) in &news.posts {
        (id, ix, &e.gid, e.time, std::mem::discriminant(&e.kind), &e.title,
            &e.summary, &e.capsule, &e.header).hash(h);
    }
}

fn home_model_fingerprint(
    bp: &BigPicture, app: &SteamApp, folders: &FolderCheck, recent: &[(AppId, String, u64)],
    hidden: &std::collections::BTreeSet<AppId>, news: &HomeNewsInputs, minute: u64,
    pinned: &[model::SteamId], activity: &super::steam_ui::home::HomeFriendActivity,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (steam_source_fingerprint(app, folders), bp.steam_home_tab, bp.in_game(),
        app.prefs.bp_home_updates_only, app.prefs.bp_home_store_recommendations, minute).hash(&mut h);
    recent.hash(&mut h);
    hidden.hash(&mut h);
    app.state.store_recs.as_ref().map(|r| (&r.queues, &r.friends)).hash(&mut h);
    hash_home_news(news, &mut h);
    pinned.hash(&mut h);
    activity.hash(&mut h);
    h.finish()
}

/// Steam's rolling two-week value is account-scoped; local totals and
/// last-played timestamps cannot reconstruct that window.
fn home_recent_activity(state: &client::State) -> std::collections::HashMap<AppId, u64> {
    crate::offline_ui::session_owner(state)
        .and_then(|owner| state.player_games.get(&owner))
        .and_then(|games| games.as_ref().ok())
        .into_iter()
        .flatten()
        .filter(|g| g.app_id != 0 && g.playtime_2weeks > 0)
        .map(|g| (g.app_id, g.playtime_2weeks))
        .collect()
}

#[cfg(test)]
#[test]
fn steam_home_recent_activity_uses_only_the_active_owner_and_rolling_window() {
    let game = |app_id, playtime_2weeks| model::PlayerGame {
        app_id, name: String::new(), playtime_minutes: 600, playtime_2weeks,
        last_played: Some(1), icon: None,
    };
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 41;
    state.account = "first".into();
    state.player_games.insert(41, Ok(vec![game(7, 60), game(8, 0), game(0, 99)]));
    state.player_games.insert(42, Ok(vec![game(7, 25)]));
    assert_eq!(home_recent_activity(&state).get(&7), Some(&60));
    assert_eq!(home_recent_activity(&state).len(), 1);
    state.steam_id = 42;
    state.account = "second".into();
    assert_eq!(home_recent_activity(&state).get(&7), Some(&25));
    state.player_games.remove(&42);
    assert!(home_recent_activity(&state).is_empty());
    state.steam_id = 41;
    state.account = "demo".into();
    assert!(home_recent_activity(&state).is_empty());
    state.account = "first".into();
    state.phase = client::State::default().phase;
    assert!(home_recent_activity(&state).is_empty());
}

fn home_friend_owner(app: &SteamApp) -> Option<model::SteamId> {
    (!app.demo).then(|| crate::offline_ui::session_owner(&app.state)).flatten()
}

/// Accepted friends with a real persona. Never promote the legacy global
/// favorites slice or last session's presence to this account.
fn home_friend_roster<'a>(
    state: &'a client::State, owner: Option<model::SteamId>, pinned: &[model::SteamId],
) -> Vec<(&'a model::Persona, bool, bool)> {
    if !crate::offline_ui::matches_session(state, owner) {
        return Vec::new();
    }
    let mut roster = Vec::new();
    for (&id, &relationship) in &state.friends {
        if relationship != model::Relationship::Friend || id == 0 || Some(id) == owner {
            continue;
        }
        let Some(persona) = state.personas.get(&id).filter(|p| {
            p.steam_id == id && p.state != PersonaState::Invisible && !p.name.trim().is_empty()
        }) else { continue };
        let online = state.online() && visible_friend(persona);
        let favorite = pinned.contains(&id);
        if online || favorite {
            roster.push((persona, online, favorite));
        }
    }
    roster.sort_by(|(a, _, _), (b, _, _)| {
        model::cmp_ignore_case(&a.name, &b.name).then_with(|| a.steam_id.cmp(&b.steam_id))
    });
    roster
}

fn home_friends_activity(
    state: &client::State, owner: Option<model::SteamId>, language: &str,
) -> super::steam_ui::home::HomeFriendActivity {
    use super::steam_ui::home::{HomeFriendActivity, HomeFriendActivityRow};
    let Some(owner) = owner.filter(|&id| state.online() && crate::offline_ui::matches_session(state, Some(id)))
    else { return HomeFriendActivity::Offline };
    let feed = match state.hub.home_activity(owner, language) {
        None => return HomeFriendActivity::Loading,
        Some(Err(_)) => return HomeFriendActivity::Unavailable,
        Some(Ok(feed)) => feed,
    };
    let mut seen = std::collections::HashSet::<Id>::new();
    let rows = feed.posts.iter().filter_map(|post| {
        if post.author == 0 || post.author == owner
            || state.friends.get(&post.author) != Some(&model::Relationship::Friend)
        {
            return None;
        }
        // Prefer Steam's localized date. A real Unix timestamp is the only
        // fallback; neither current presence nor today's date is an event.
        let date = match (post.when.trim(), post.time) {
            ("", 0) => return None,
            ("", time) => ui::date(time),
            (when, _) => when.to_owned(),
        };
        let text = [&post.action, &post.title, &post.text]
            .into_iter().map(|s| s.trim()).find(|s| !s.is_empty())?;
        let name = state.personas.get(&post.author).map(|p| p.name.trim())
            .filter(|s| !s.is_empty()).unwrap_or_else(|| post.author_name.trim());
        // A shared file or game URL identifies a source, not an occurrence.
        // Include the actual event day/timestamp and author/app. With no
        // explicit event gid, indistinguishable duplicate rows share an ID;
        // never assign order-derived identities that move after deletion.
        let focus_id = Id::unique((
            ("bp-home-activity-event", owner, language, post.author, post.app_id,
                post.file_id, post.time, &date),
            (std::mem::discriminant(&post.kind), &post.url, &post.action,
                &post.title, &post.text, &post.images),
        ));
        if !seen.insert(focus_id) { return None; }
        Some(HomeFriendActivityRow {
            focus_id, author: post.author, date, name: name.to_owned(), text: text.to_owned(),
        })
    }).collect();
    HomeFriendActivity::Ready(rows)
}

fn maybe_request_home_friends_activity(
    ctx: &egui::Context, app: &mut SteamApp, owner: Option<model::SteamId>, language: &'static str, now: f64,
) {
    let key = Id::unique("bp-home-friend-activity-request");
    let Some(owner) = owner.filter(|_| app.state.online()) else {
        ctx.data_mut(|d| { d.remove::<(model::SteamId, &'static str, f64)>(key); });
        return;
    };
    let retry_after = match app.state.hub.home_activity(owner, language) {
        Some(Ok(_)) => {
            ctx.data_mut(|d| { d.remove::<(model::SteamId, &'static str, f64)>(key); });
            return;
        }
        Some(Err(_)) => 45.0,
        None => 15.0,
    };
    let last = ctx.data(|d| d.get_temp::<(model::SteamId, &'static str, f64)>(key));
    if !last.is_some_and(|(a, l, t)| a == owner && l == language && (0.0..retry_after).contains(&(now-t))) {
        ctx.data_mut(|d| d.insert_temp(key, (owner, language, now)));
        app.client.send(Command::Hub(client::hub::Request::HomeActivity { owner, language: language.into() }));
    }
    ctx.request_repaint_after(std::time::Duration::from_secs_f64(retry_after));
}

#[cfg(test)]
#[test]
fn steam_home_friends_roster_keeps_offline_favorites_but_never_uses_stale_presence() {
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 41, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    for id in 100..125 {
        state.friends.insert(id, model::Relationship::Friend);
        state.personas.insert(id, model::Persona {
            steam_id: id, name: format!("Fixture {id}"), state: PersonaState::Online,
            game_app_id: Some(12), ..Default::default()
        });
    }
    state.personas.get_mut(&101).unwrap().state = PersonaState::Offline;
    state.personas.get_mut(&102).unwrap().state = PersonaState::Invisible;
    state.friends.remove(&103);
    let picked = [101, 102, 103, 999];
    let roster = home_friend_roster(&state, Some(41), &picked);
    assert_eq!(roster.iter().filter(|(_, online, _)| *online).count(), 22);
    assert_eq!(roster.iter().filter(|(_, _, pinned)| *pinned).map(|(p, _, _)| p.steam_id).collect::<Vec<_>>(), vec![101]);
    assert!(home_friend_roster(&state, Some(42), &picked).is_empty());
    state.apply(&client::Event::Link(client::Link::Offline));
    assert!(home_friend_roster(&state, Some(41), &picked).iter().all(|(_, online, _)| !online));
}

#[cfg(test)]
#[test]
fn steam_home_friends_activity_uses_real_dates_and_exact_owner_locale() {
    use super::steam_ui::home::HomeFriendActivity;
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 41, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    state.friends.insert(100, model::Relationship::Friend);
    let post = |author, when: &str, time| client::feed::Post {
        author, when: when.to_owned(), time, action: "Fixture action".into(),
        app_id: 42, file_id: 123, url: "https://example.invalid/shared/123".into(), ..Default::default()
    };
    state.hub.apply(&client::hub::Response::HomeActivity {
        owner: 41, language: "english".into(), result: Ok(client::feed::Feed {
            posts: vec![post(100, "18 Nov", 0), post(100, "", 1_700_000_000), post(100, "", 0),
                post(101, "18 Nov", 0), post(41, "18 Nov", 0)], next: 0,
        }),
    });
    let HomeFriendActivity::Ready(rows) = home_friends_activity(&state, Some(41), "english")
    else { panic!("matching owner's real feed must be ready") };
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].date, "18 Nov");
    assert_eq!(rows[1].date, ui::date(1_700_000_000));
    assert_ne!(rows[0].focus_id, rows[1].focus_id);
    let retained = rows[1].focus_id;
    state.hub.apply(&client::hub::Response::HomeActivity {
        owner: 41, language: "english".into(), result: Ok(client::feed::Feed {
            posts: vec![post(100, "", 1_700_000_000), post(100, "", 1_700_000_000)], next: 0,
        }),
    });
    let HomeFriendActivity::Ready(rows) = home_friends_activity(&state, Some(41), "english")
    else { panic!("retained friend event") };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].focus_id, retained);
    assert!(matches!(home_friends_activity(&state, Some(41), "schinese"), HomeFriendActivity::Loading));
    assert!(matches!(home_friends_activity(&state, Some(42), "english"), HomeFriendActivity::Offline));
    state.apply(&client::Event::Link(client::Link::Offline));
    assert!(matches!(home_friends_activity(&state, Some(41), "english"), HomeFriendActivity::Offline));
}

fn build_home_model(
    bp: &BigPicture,
    f: &mut Frame,
    updates_only: bool,
    news_inputs: HomeNewsInputs,
    installed: Option<&InstalledRows>,
    recent: &[(AppId, String, u64)],
    hidden: &std::collections::BTreeSet<AppId>,
    friend_owner: Option<model::SteamId>,
    pinned: &[model::SteamId],
    friend_activity: super::steam_ui::home::HomeFriendActivity,
) -> super::steam_ui::home::HomeModel {
    use super::steam_ui::home::{
        HomeCarouselCard, HomeFriendCard, HomeFriendFavorite, HomeModel, HomeNewsCard, HomeRecommendedCard,
    };

    let playing = f.app.state.playing;
    let roster = home_friend_roster(&f.app.state, friend_owner, pinned);

    // Count friends currently playing each AppId for the focused-card metadata band.
    let mut friends_playing_by_app: std::collections::HashMap<AppId, usize> =
        std::collections::HashMap::new();
    for (p, _, _) in roster.iter().filter(|(_, online, _)| *online) {
        if let Some(gid) = p.game_app_id.filter(|&id| id != 0) {
            *friends_playing_by_app.entry(gid).or_insert(0) += 1;
        }
    }

    // Build unified Recent Games carousel: running/hero game first, then recent history.
    let mut raw_carousel: Vec<(AppId, String, u64, bool)> = Vec::new();
    let hero_first: Option<(AppId, String, u64, bool)> = playing
        .and_then(|pid| {
            if is_soundtrack_app(&f.app.state, &f.app.local, pid) {
                return None;
            }
            let inst = f.app.local.games.iter().find(|g| g.app_id == pid);
            let history =
                crate::offline_ui::play_history(&f.app.state, &f.app.local.accounts, pid, inst);
            let name = f
                .app
                .state
                .app_name(pid)
                .map(String::from)
                .or_else(|| inst.map(|g| g.name.clone()))
                .unwrap_or_default();
            Some((pid, name, history.last.unwrap_or(0), true))
        })
        .or_else(|| {
            let rows = installed?;
            let (_id, row) = home_row(rows, recent, hidden, &f.app.state, &f.app.local)?;
            let g = folder_rows(f.app).get(row)?;
            let history =
                crate::offline_ui::play_history(&f.app.state, &f.app.local.accounts, g.app_id, Some(g));
            Some((g.app_id, g.name.clone(), history.last.unwrap_or(0), false))
        });

    if let Some(entry) = hero_first {
        raw_carousel.push(entry);
    }
    for (id, name, last_played) in recent.iter().take(20) {
        if raw_carousel.iter().any(|c| c.0 == *id) {
            continue;
        }
        raw_carousel.push((*id, name.clone(), *last_played, false));
    }

    let recent_activity = home_recent_activity(&f.app.state);
    let carousel: Vec<HomeCarouselCard> = raw_carousel
        .into_iter()
        .enumerate()
        .map(|(i, (app_id, title, last_played, running))| {
            let is_inst = installed.is_some_and(|rows| rows.contains_key(&app_id));
            let owned_game = f.app.state.apps.as_ref().and_then(|apps| apps.get(&app_id))
                .map_or(is_inst, |app| !app.is_dlc());
            let focus_id = if i == 0 {
                Id::unique(("bp-home-main", app_id))
            } else {
                Id::unique(("bp-recent", app_id))
            };
            let status_label = if running {
                t!("NOW PLAYING").to_string()
            } else if last_played > 0 {
                ui::ago(last_played)
            } else if is_inst {
                t!("Installed").to_string()
            } else {
                String::new()
            };
            HomeCarouselCard {
                app_id,
                focus_id,
                title,
                status_label,
                recent_minutes: recent_activity.get(&app_id).copied(),
                installed: is_inst,
                running,
                soundtrack: is_soundtrack_app(&f.app.state, &f.app.local, app_id),
                options_available: owned_game && !f.app.demo,
                friends_playing: friends_playing_by_app.get(&app_id).copied().unwrap_or(0),
            }
        })
        .collect();

    // Tab 1: What's New posts via existing library aggregator.
    let HomeNewsInputs { enabled: show_whats_new, loading, posts } = news_inputs;
    let (news_loading, news) = if show_whats_new {
        let now_ts = now_unix();
        let cards = super::settings::gap7::visible_news(posts, updates_only, |(_, _, e)| e.kind.is_update())
            .take(12)
            .map(|(app_id, post_index, e)| {
                let game = f.app.state.app_name(app_id).unwrap_or_default().to_string();
                let age = now_ts.saturating_sub(e.time) / 86_400;
                let when = match age {
                    0 => t!("Today").to_string(),
                    1 => t!("Yesterday").to_string(),
                    _ => ui::date(e.time),
                };
                let source_meta = if game.is_empty() {
                    when
                } else {
                    format!("{game} · {when}")
                };
                let mut image_urls = Vec::with_capacity(3);
                if let Some(u) = e.capsule {
                    image_urls.push(u);
                }
                if let Some(u) = e.header {
                    image_urls.push(u);
                }
                image_urls.push(art::header(app_id));
                HomeNewsCard {
                    app_id,
                    post_index,
                    gid: e.gid,
                    title: e.title,
                    summary: e.summary,
                    source_meta,
                    image_urls,
                }
            })
            .collect();
        (loading, cards)
    } else {
        (false, Vec::new())
    };

    // Tab 2: real favorites, live friends and the current account's dated feed.
    // Counts use the whole roster; layout groups valid live AppIDs without dropping people.
    let mut friends = Vec::new();
    let mut friend_favorites = Vec::new();
    for (p, online, favorite) in roster {
        let game_app_id = p.game_app_id.filter(|&id| online && id != 0);
        let owns_game = game_app_id.is_some_and(|gid| {
            f.app.state.apps.as_ref().is_some_and(|apps| apps.contains_key(&gid))
        });
        let in_game = online && (game_app_id.is_some() || p.game_name.as_deref().is_some_and(|n| !n.trim().is_empty()));
        let status_text = if !f.app.state.online() {
            t!("Unknown").to_string()
        } else if !online {
            t!("Offline").to_string()
        } else if let Some(gid) = game_app_id {
            p.game_name.as_ref().filter(|n| !n.trim().is_empty()).cloned()
                .or_else(|| f.app.state.app_name(gid).map(String::from))
                .unwrap_or_else(|| crate::shell::status_text(&f.app.state, p))
        } else {
            crate::shell::status_text(&f.app.state, p)
        };
        let card = HomeFriendCard {
            steam_id: p.steam_id,
            name: p.name.clone(),
            status_text,
            game_app_id,
            owns_game,
            avatar_hash: p.avatar_hash.as_deref()
                .filter(|hash| super::steam_ui::detail::valid_avatar_hash(hash))
                .map(str::to_owned),
            in_game,
        };
        if favorite {
            friend_favorites.push(HomeFriendFavorite { card: card.clone(), online });
        }
        if online { friends.push(card); }
    }
    let online_friends_count = friends.len();

    // Tab 3: Play Next (owned unplayed/installed) + Steam Store recommendations.
    let owned_for_play_next: Vec<(AppId, Option<u32>, Option<bool>)> = f
        .app
        .state
        .apps
        .as_ref()
        .map(|apps| {
            let history_map: std::collections::HashMap<AppId, u32> =
                match f.app.state.player_games.get(&f.app.state.steam_id) {
                    Some(Ok(list)) => list
                        .iter()
                        .map(|g| (g.app_id, g.playtime_minutes.min(u32::MAX as u64) as u32))
                        .collect(),
                    _ => Default::default(),
                };
            apps.values()
                .filter(|a| {
                    !a.is_dlc()
                        && !local::is_music_kind(&a.kind)
                        && !hidden.contains(&a.app_id)
                        && playing != Some(a.app_id)
                })
                .map(|a| {
                    let mins = history_map.get(&a.app_id).copied();
                    let is_inst = installed.map(|rows| rows.contains_key(&a.app_id));
                    (a.app_id, mins, is_inst)
                })
                .collect()
        })
        .unwrap_or_default();
    let play_next = client::store_recs::build_play_next_candidates_scoped(&owned_for_play_next, 8);
    let mut recommended: Vec<HomeRecommendedCard> = Vec::with_capacity(16);
    for cand in play_next {
        let aid = cand.app_id;
        let title = f
            .app
            .state
            .app_name(aid)
            .map(String::from)
            .unwrap_or_else(|| format!("App {aid}"));
        let subtitle = match installed.map(|rows| rows.contains_key(&aid)) {
            Some(true) => t!("Installed").to_owned(),
            Some(false) => t!("Not installed").to_owned(),
            None => String::new(),
        };
        recommended.push(HomeRecommendedCard {
            app_id: aid,
            title,
            subtitle,
            update_size: None,
            owned_play_next: true,
        });
    }
    if let Some(recs) = f.app.state.store_recs.as_ref().filter(|_| f.app.prefs.bp_home_store_recommendations) {
        let mut store_ids: Vec<AppId> = Vec::new();
        if let Some((_, ml_ids)) = recs.queues.iter().find(|(k, _)| k == "ml") {
            for &aid in ml_ids {
                if aid != 0 && !store_ids.contains(&aid) {
                    store_ids.push(aid);
                }
            }
        }
        for &(aid, _) in &recs.friends {
            if aid != 0 && !store_ids.contains(&aid) {
                store_ids.push(aid);
            }
        }
        for aid in store_ids.into_iter().take(12) {
            if recommended.iter().any(|r| r.app_id == aid) {
                continue;
            }
            let title = f
                .app
                .state
                .app_name(aid)
                .map(String::from)
                .unwrap_or_else(|| format!("App {aid}"));
            recommended.push(HomeRecommendedCard {
                app_id: aid,
                title,
                subtitle: t!("Store page").to_string(),
                update_size: None,
                owned_play_next: false,
            });
        }
    }

    // These are two distinct live sources. Play Next/ML or online presence cannot
    // stand in for either an installed update or a Steam friends recommendation.
    let mut updates = Vec::new();
    let mut popular = Vec::new();
    if bp.steam_home_tab == super::steam_ui::home::HomeTab::WhatsNew {
        let rows = folder_rows(f.app);
        let mut latest: Vec<_> = installed.into_iter().flat_map(|m| m.iter())
            .filter_map(|(id, i)| {
                let game = rows.get(*i)?;
                let date = game.last_updated.filter(|d| *d > 0)?;
                (game.app_id == *id && *id != 0 && !hidden.contains(id)).then_some((date, game))
            }).collect();
        let sort_key = |(date, game): &(u64, &model::InstalledGame)| {
            (std::cmp::Reverse(*date), game.app_id)
        };
        if latest.len() > 12 {
            latest.select_nth_unstable_by_key(12, sort_key);
            latest.truncate(12);
        }
        latest.sort_unstable_by_key(sort_key);
        updates.extend(latest.into_iter().map(|(date, game)| {
            HomeRecommendedCard {
                app_id: game.app_id,
                title: game.name.clone(),
                subtitle: ui::date(date),
                update_size: game.last_update_bytes.filter(|bytes| *bytes > 0).map(ui::bytes),
                owned_play_next: true,
            }
        }));
        if f.app.prefs.bp_home_store_recommendations
            && let Some(recs) = &f.app.state.store_recs
        {
            for &(id, _) in &recs.friends {
                if id == 0 || hidden.contains(&id)
                    || popular.iter().any(|c: &HomeRecommendedCard| c.app_id == id)
                { continue; }
                let owned = installed.is_some_and(|m| m.contains_key(&id))
                    || f.app.state.apps.as_ref().is_some_and(|apps| apps.contains_key(&id));
                let title = f.app.state.app_name(id).map(String::from)
                    .unwrap_or_else(|| format!("App {id}"));
                popular.push(HomeRecommendedCard {
                    app_id: id, title, subtitle: String::new(), update_size: None, owned_play_next: owned,
                });
                if popular.len() == 12 { break; }
            }
        }
    }

    HomeModel {
        updates,
        popular,
        installed_ready: installed.is_some(),
        carousel,
        active_tab: bp.steam_home_tab,
        show_whats_new,
        news_loading,
        news,
        online_friends_count,
        friends,
        friend_owner,
        friend_favorites,
        friend_activity,
        recommended,
    }
}

fn apply_home_action(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    action: super::steam_ui::home::HomeAction,
) {
    use super::steam_ui::home::HomeAction;
    match action {
        HomeAction::OpenGame(id) => open_game(bp, f, id),
        HomeAction::OpenOptions(id) => bp.open_game_gear_menu(id, f.now),
        HomeAction::OpenLibrary => bp.switch_tab(Tab::Library, f.now, true),
        HomeAction::OpenStore => bp.switch_tab(Tab::Store, f.now, true),
        HomeAction::SelectTab(tab) => {
            if bp.steam_home_tab != tab {
                bp.steam_home_tab = tab;
                let policy = super::nav_sound::PlaybackPolicy {
                    ui_nav_sounds: f.app.prefs.ui_nav_sounds,
                    do_not_disturb: f.app.prefs.do_not_disturb,
                    system_muted: bp.sys_status.volume_muted,
                    volume_percent: bp.sys_status.volume_percent,
                };
                super::nav_sound::play_with_policy(super::nav_sound::Cue::TabSwitch, policy);
            }
        }
        HomeAction::OpenNews(id, idx) => open_news_from_intent(bp, ui, f, id, idx, news_intent_id()),
        HomeAction::OpenFriend(sid) => bp.open(Page::Friend(sid), f.now),
        HomeAction::OpenStoreApp(id) => bp.open(Page::StoreApp(id), f.now),
        HomeAction::OpenDiscoveryQueue => open_home_discovery_queue(bp, f.now),
        HomeAction::RefreshFriendActivity(owner, language) => {
            if f.app.demo || !f.app.state.online() || super::identity::viewer(&f.app.state)!=Some(owner)
                || i18n::language().steam_name()!=language || f.app.exiting { return; }
            let key = Id::unique("bp-home-explicit-activity-refresh");
            let last = ui.ctx().data(|d|d.get_temp::<(model::SteamId,&'static str,f64)>(key));
            if last.is_some_and(|(a,l,t)|a==owner && l==language && (0.0..5.0).contains(&(f.now-t))) { return; }
            ui.ctx().data_mut(|d|d.insert_temp(key,(owner,language,f.now)));
            f.app.client.send(Command::Hub(client::hub::Request::HomeActivity{owner,language:language.into()}));
        }
    }
}

fn open_home_discovery_queue(bp: &mut BigPicture, now: f64) {
    // The normal route stack remembers the originating page's focus and
    // scroll. The route itself performs the same request as Store's entry.
    bp.focus.current = Some(super::steam_ui::home::discovery_queue_entry_id());
    bp.open(Page::DiscoveryQueue(0), now);
}

fn maybe_request_home_store_recs(ctx: &egui::Context, app: &mut SteamApp) {
    if app.demo || !app.prefs.bp_home_store_recommendations || !app.state.online() || app.state.store_recs.is_some() {
        return;
    }
    let owner = app.state.steam_id;
    if owner == 0 {
        return;
    }
    let language = i18n::language().steam_name();
    let key = Id::unique("bp-home-store-recs-requested");
    let already = ctx.data(|d| d.get_temp::<(u64, &'static str)>(key)) == Some((owner, language));
    if !already {
        ctx.data_mut(|d| d.insert_temp(key, (owner, language)));
        app.client.send(Command::LoadStoreRecommendations { language: language.into() });
    }
}

fn home(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let mut manage = None;
    let s = f.s;
    let mut y = top + 16.0 * s;
    let hidden = with_library(f.app, f.actions, |lib, _| lib.hidden_set()).unwrap_or_default();
    let folders = check_folders(ui, f.app);
    let installed = folders.ready.get();
    let recent = cached_recent_games(ui, f.app, &hidden);
    if bp.is_steam_skin() {
        maybe_request_home_store_recs(ui.ctx(), f.app);
        // Steam Home uses the Options menu, not the Aurora shelf's Y shortcut.
        bp.home_manage = None;
        let updates_only = f.app.prefs.bp_home_updates_only && !bp.in_game();
        let news = home_news_inputs(f, installed, &recent, &hidden);
        use super::steam_ui::home::{HomeFriendActivity, HomeTab};
        let owner = home_friend_owner(f.app);
        let language = i18n::language().steam_name();
        let now = f.now;
        let activity = if bp.steam_home_tab == HomeTab::Friends {
            maybe_request_home_friends_activity(ui.ctx(), f.app, owner, language, now);
            home_friends_activity(&f.app.state, owner, language)
        } else {
            HomeFriendActivity::Inactive
        };
        let pinned = owner.and_then(|id| f.app.prefs.favorite_friends_by_account.get(&id)).cloned().unwrap_or_default();
        let fp = home_model_fingerprint(bp, f.app, &folders, &recent, &hidden, &news, now_unix() / 60, &pinned, &activity);
        let key = Id::unique(("steam-home-model", bp.in_game()));
        let previous = ui.ctx().data(|d| d.get_temp::<HomeModelCache>(key));
        let model = previous.clone().and_then(|c| c.matching(fp))
            .unwrap_or_else(|| {
                let model = std::sync::Arc::new(build_home_model(bp, f, updates_only, news, installed,
                    &recent, &hidden, owner, &pinned, activity));
                ui.ctx().data_mut(|d| d.insert_temp(key, HomeModelCache { fingerprint: fp, model: model.clone() }));
                model
            });
        if let Some(previous) = previous {
            let owner_changed = previous.model.friend_owner != model.friend_owner;
            if owner_changed {
                for key in ["steam-home-friends-favorites", "steam-home-friends-online", "steam-home-friends"] {
                    *bp.scroller(key) = Default::default();
                }
            }
            if bp.steam_home_tab == HomeTab::Friends && bp.focus.current.is_some_and(|id| {
                previous.model.friends_panel_focus(id) && (owner_changed || !model.friends_panel_focus(id))
            }) {
                bp.focus.current = Some(HomeTab::Friends.id());
                bp.focus.moved = true;
            }
        }
        let (height, action) = super::steam_ui::home::draw(bp, ui, f, top, model.as_ref());
        if let Some(act) = action {
            apply_home_action(bp, ui, f, act);
        }
        return height;
    }
    // Prioritize a currently running game as hero, then most recently played installed game.
    let playing = f.app.state.playing;
    let hero = playing
        .and_then(|pid| {
            if is_soundtrack_app(&f.app.state, &f.app.local, pid) {
                return None;
            }
            let inst = f.app.local.games.iter().find(|g| g.app_id == pid);
            let name = f
                .app
                .state
                .app_name(pid)
                .map(String::from)
                .or_else(|| inst.map(|g| g.name.clone()))
                .unwrap_or_default();
            Some((pid, name, inst, true))
        })
        .or_else(|| {
            let rows = installed?;
            let (_id, row) = home_row(rows, &recent, &hidden, &f.app.state, &f.app.local)?;
            let g = folder_rows(f.app).get(row)?;
            Some((g.app_id, g.name.clone(), Some(g), false))
        });
    let first = hero.as_ref().map(|h| h.0);
    match hero {
        Some((id, name, installed, is_running)) => {
            let history = crate::offline_ui::play_history(&f.app.state, &f.app.local.accounts, id, installed);
            bp.bg_want = Some(id);
            let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, 430.0 * s));
            let (k, dy) = appear_motion(ui, bp, 0, f.app.prefs.bigpicture_instant_menus);
            let rect = rect.translate(vec2(0.0, dy * s));
            let c = paint::faded(ui, rect.expand(60.0 * s), k);
            let r = 18.0 * s;
            let radius = paint::radius(r);
            paint::shadow(c.painter(), rect, r, s, 0.8, Color32::from_black_alpha(220));
            if !w::paint_cover_first(&c, rect, &[&art::hero(id), &art::header(id)], radius) {
                paint::skeleton(&c, &f.t, rect, radius);
            }
            w::fade_right_rounded(&c, rect, Color32::from_black_alpha(220), 0.7, radius);
            w::fade_down_rounded(&c, rect, Color32::from_black_alpha(170), 0.45, radius);
            let inner = rect.shrink(40.0 * s);
            let p = c.painter().clone();
            let kicker = if is_running { t!("NOW PLAYING") } else if history.last.is_some() { t!("CONTINUE PLAYING") } else { t!("Installed") };
            let kicker_col = if is_running { f.t.play } else { f.t.accent };
            p.text(inner.left_top(), Align2::LEFT_TOP, kicker, w::font_bold(18.0 * s), kicker_col);
            let logo = Rect::from_min_max(inner.left_top() + vec2(0.0, 40.0 * s), pos2(inner.left() + 560.0 * s, inner.bottom() - 150.0 * s));
            if !w::paint_contain(&c, logo, &art::logo(id), Align2::LEFT_BOTTOM) {
                paint::wrapped(&p, pos2(logo.left(), logo.bottom() - 120.0 * s), &name, w::font_bold(50.0 * s), Color32::WHITE, 740.0 * s, 2);
            }
            let mut facts = Vec::new();
            if let Some(m) = history.minutes.filter(|m| *m > 0) {
                facts.push(t!("{time} played", time = ui::playtime(m)));
            }
            if let Some(l) = history.last {
                facts.push(t!("Last played {when}", when = ui::ago(l)));
            }
            paint::line(
                &p,
                pos2(inner.left(), inner.bottom() - 102.0 * s),
                Align2::LEFT_BOTTOM,
                &facts.join("   ·   "),
                w::font_medium(20.0 * s),
                Color32::from_white_alpha(225),
                inner.width(),
            );
            let action = with_library(f.app, f.actions, |lib, cx| lib.main_action(cx, id)).unwrap_or(MainAction::Play);
            let target = game_button(bp.in_game(), playing, id, action);
            let steam = f.app.launch_progress.for_app(id) == crate::launch_popup::Preparation::Steam;
            let waiting = steam && action == MainAction::Preparing && target == GameButton::Normal;
            let (label, icon, kind, progress) = main_button(action, target, waiting);
            let main_id = Id::unique(("bp-home-main", id));
            let main_id = if waiting { main_id.with("waiting-launch") } else { main_id };
            let (b, main) = button(bp, &c, f, main_id, pos2(inner.left(), inner.bottom() - 72.0 * s), 250.0 * s, Some(icon), &label, kind, progress);
            let (_, details) = button(bp, &c, f, Id::unique(("bp-home-details", id)), pos2(b.right() + 18.0 * s, b.top()), 0.0, Some(icons::INFO), t!("Game details"), Kind::Secondary, None);
            bp.preferred = Some(main_id);
            if !main.activated && !details.activated {
                if main.focused && main.response.is_some() {
                    manage = Some((main_id, id));
                } else if details.focused && details.response.is_some() {
                    manage = Some((Id::unique(("bp-home-details", id)), id));
                }
            }
            if main.activated && !waiting {
                if target == GameButton::Resume {
                    bp.leave(ui.ctx());
                } else if target == GameButton::CurrentGameMenu {
                    bp.open_menu(f.now);
                } else if matches!(action, MainAction::DownloadIssue { .. }) {
                    bp.switch_tab(Tab::Downloads, f.now, true);
                    return y - top + 482.0 * s;
                } else if action == MainAction::StorePage {
                    bp.open(Page::StoreApp(id), f.now);
                } else {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if matches!(action, MainAction::Play | MainAction::Update) && super::slot::needs_picker(ui.ctx(), f.app, id) {
                        bp.open(Page::Game(id), f.now);
                        return y - top + 482.0 * s;
                    }
                    with_library(f.app, f.actions, |lib, cx| lib.run_main_action(cx, id));
                }
            }
            if details.activated {
                bp.open(Page::Game(id), f.now);
            }
            y += 430.0 * s + 52.0 * s;
        }
        None if installed.is_none() => {
            empty(bp, ui, f, y, icons::BOOKS, t!("Checking install folders…"), "", None);
            y += 480.0 * s;
        }
        None => {
            if let Some(go) = empty(bp, ui, f, y, icons::BOOKS, t!("Nothing installed yet"), t!("Install a game from your library to see it here."), Some((icons::BOOKS, t!("Go to your library")))) {
                if go {
                    bp.switch_tab(Tab::Library, f.now, true);
                }
            }
            y += 480.0 * s;
        }
    }

    // Recently played (semantic AppId-based focus IDs).
    let shelf_games: Vec<(AppId, String, u64)> = recent.iter().filter(|g| Some(g.0) != first).take(20).cloned().collect();
    if !shelf_games.is_empty() {
        heading(ui, f, &mut y, t!("Recently played"));
        let tile = if f.view.width() <= 1400.0 { vec2(220.0, 330.0) } else { vec2(200.0, 300.0) } * s;
        let tiles = shelf(bp, ui, f, &mut y, "recent", shelf_games.len(), tile, |i| Id::unique(("bp-recent", shelf_games[i].0)));
        for (i, r, hit) in tiles {
            let (id, name, when) = &shelf_games[i];
            let dim = installed.is_none_or(|rows| !rows.contains_key(id));
            capsule(bp, ui, f, r, &hit, i + 1, *id, name, &ui::ago(*when), dim);
            if hit.focused && !hit.activated && hit.response.is_some() && !is_soundtrack_app(&f.app.state, &f.app.local, *id) {
                manage = Some((Id::unique(("bp-recent", *id)), *id));
            }
            if hit.activated {
                open_game(bp, f, *id);
            }
        }
        y += 90.0 * s;
    }

    if f.app.shared_flags().lock().unwrap().show_whats_new {
        whats_new(bp, ui, f, &mut y, first, &recent);
    }
    let target = manage.filter(|_| ui.is_enabled() && !f.app.demo && bp.menu.is_none() && bp.quick_access.is_none());
    home_manage(bp, &f.app.state, target, installed, f.y, f.now);
    y - top + 40.0 * s
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod home_manage_tests {
    use super::*;

    fn state(owner: u64) -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&client::Event::Link(client::Link::Offline));
        state
    }

    #[test]
    fn home_manage_returns_to_the_same_control_after_a_nested_page() {
        let state = state(7);
        let installed = InstalledRows::from([(42, 0)]);
        for tag in ["bp-home-main", "bp-home-details", "bp-recent"] {
            let key = Id::unique((tag, 42_u32));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(key);
            home_manage(&mut bp, &state, Some((key, 42)), Some(&installed), false, 1.0);
            assert!(y_hint(&bp).is_some());
            home_manage(&mut bp, &state, Some((key, 42)), Some(&installed), true, 2.0);
            assert_eq!(bp.page(), Page::GameManage(42));
            assert!(bp.direct_home_manage(42));
            assert!(y_hint(&bp).is_none());
            let field = Id::unique(("bp-manage-language", 42_u32));
            bp.focus.current = Some(field);
            bp.open(Page::GameLanguage(42), 3.0);
            bp.back(4.0);
            assert_eq!(bp.focus.current, Some(field));
            assert!(bp.direct_home_manage(42));
            bp.back(5.0);
            assert_eq!(bp.page(), Page::Tab(Tab::Home));
            assert_eq!(bp.focus.current, Some(key));
            assert!(!bp.direct_home_manage(42));
        }
    }

    #[test]
    fn home_manage_refuses_a_soundtrack_hero() {
        let mut state = state(7);
        state.apps = Some([(42, model::OwnedApp { app_id: 42, kind: "music".into(), ..Default::default() })]
            .into_iter().collect());
        let installed = InstalledRows::from([(42, 0)]);
        let key = Id::unique(("bp-home-main", 42_u32));
        let mut bp = BigPicture::default();
        bp.focus.current = Some(key);
        home_manage(&mut bp, &state, Some((key, 42)), Some(&installed), true, 1.0);
        assert_ne!(bp.page(), Page::GameManage(42));
    }

    #[test]
    fn home_manage_does_not_redirect_a_stale_or_hidden_hint() {
        let mut bp = BigPicture::default();
        let mut a = state(7);
        let b = state(8);
        let recent = Id::unique(("bp-recent", 42_u32));
        let hero = Id::unique(("bp-home-main", 12_u32));
        let rows = InstalledRows::from([(12, 0)]);
        bp.focus.current = Some(recent);
        home_manage(&mut bp, &a, Some((recent, 42)), Some(&rows), false, 1.0);
        assert!(y_hint(&bp).is_none());
        a.apply(&client::Event::Apps(vec![model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() }]));
        home_manage(&mut bp, &a, Some((recent, 42)), Some(&rows), false, 1.1);
        assert!(y_hint(&bp).is_some());
        bp.focus.current = Some(hero);
        home_manage(&mut bp, &a, Some((hero, 12)), Some(&rows), true, 1.2);
        home_manage(&mut bp, &b, Some((hero, 12)), Some(&rows), true, 1.3);
        home_manage(&mut bp, &b, None, Some(&rows), true, 1.4);
        assert!(y_hint(&bp).is_none());
        assert_eq!(bp.page(), Page::Tab(Tab::Home));
        bp.open(Page::Game(12), 2.0);
        bp.open(Page::GameManage(12), 3.0);
        assert!(!bp.direct_home_manage(12));
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Game(12));
    }
}

/// What's new in the games you play (cards open the inline article reader).
fn whats_new(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, y: &mut f32, first: Option<AppId>, recent: &[(AppId, String, u64)]) {
    let s = f.s;
    let mut ids: Vec<AppId> = first.into_iter().collect();
    ids.extend(recent.iter().map(|g| g.0).filter(|id| Some(*id) != first));
    let (posts, loading) = with_library(f.app, f.actions, |lib, _| lib.home_whats_new_posts(&ids)).unwrap_or_default();
    if posts.is_empty() && (!loading || ids.is_empty()) {
        return;
    }
    heading(ui, f, y, t!("What's new"));
    let tile = vec2(440.0 * s, 206.0 * s);
    if posts.is_empty() {
        for i in 0..4 {
            let r = Rect::from_min_size(pos2(f.view.left() + f.pad + i as f32 * (tile.x + 26.0 * s), *y), tile);
            paint::skeleton(ui, &f.t, r, paint::radius(10.0 * s));
        }
        *y += tile.y;
    } else {
        let posts: Vec<_> = posts.into_iter().take(12).collect();
        let tiles = shelf(bp, ui, f, y, "news", posts.len(), tile, |i| Id::unique(("bp-news", posts[i].0, posts[i].1)));
        for (i, r, hit) in tiles {
            let (id, idx, e) = &posts[i];
            let game = f.app.state.app_name(*id).unwrap_or_default().to_string();
            let header = art::header(*id);
            let urls: Vec<&str> = e.capsule.as_deref().into_iter().chain(e.header.as_deref()).chain(std::iter::once(header.as_str())).collect();
            let age = now_unix().saturating_sub(e.time) / 86_400;
            let when = match age {
                0 => t!("Today").to_string(),
                1 => t!("Yesterday").to_string(),
                _ => ui::date(e.time),
            };
            wide(bp, ui, f, r, &hit, i + 2, &urls, &e.title, &format!("{game} · {when}"), f.t.text_faint);
            if hit.focused {
                bp.bg_want = Some(*id);
            }
            if hit.activated {
                open_news_bound(bp, ui, f, *id, *idx, &e.gid);
            }
        }
    }
    *y += 90.0 * s;
}


#[derive(Clone, PartialEq, Eq)]
pub(super) struct NewsScope {
    owner: u64,
    login_epoch: u64,
    country: String,
    language: &'static str,
    online: bool,
    session: Option<u64>,
}

pub(super) fn news_scope(app: &SteamApp) -> Option<NewsScope> {
    if app.demo { return None; }
    let state = &app.state;
    Some(NewsScope {
        owner: super::identity::viewer(state)?,
        login_epoch: app.qam_identity_epochs().0,
        country: state.country.clone(),
        language: i18n::language().steam_name(),
        online: state.online(),
        session: crate::offline_ui::session_owner(state),
    })
}

pub(super) struct NewsVisit {
    scope: NewsScope,
    app: AppId,
    // Source ordinal identifies the route only, never the article to paint.
    index: usize,
    gid: String,
    // The card projection is capped, but a still-observed GID can move
    // outside it while a child page is open. Keep only this visit's body.
    published: Option<std::sync::Arc<store::events::GameEvent>>,
}

impl NewsVisit {
    pub(super) fn page(&self) -> Page {
        Page::News(self.app, self.index)
    }

    pub(super) fn in_scope(&self, scope: &NewsScope) -> bool {
        &self.scope == scope
    }
}

#[derive(Clone)]
struct NewsIntent {
    frame: u64,
    app: AppId,
    entries: Vec<(usize, String)>,
}

fn news_intent_id() -> Id { Id::unique("bp-news-card-intent") }
fn detail_news_intent_id() -> Id { Id::unique("bp-detail-news-intent") }

fn record_news_intent(ctx: &egui::Context, source: Id, app: AppId, entries: Vec<(usize, String)>) {
    // egui Context data_mut holds its write lock: collect all Context metadata first.
    let intent = NewsIntent { frame: ctx.cumulative_frame_nr(), app, entries };
    ctx.data_mut(|d| d.insert_temp(source, intent));
}

pub(super) fn record_home_news_intent(ctx: &egui::Context, app: AppId, index: usize, gid: &str) {
    record_news_intent(ctx, news_intent_id(), app, vec![(index, gid.to_owned())]);
}

#[cfg(test)]
fn record_detail_news_intent(ctx: &egui::Context, app: AppId, posts: &[(AppId, usize, store::events::GameEvent)]) {
    let entries = posts.iter().take(8).filter(|(id, _, _)| *id == app)
        .map(|(_, index, event)| (*index, event.gid.clone())).collect();
    record_news_intent(ctx, detail_news_intent_id(), app, entries);
}

fn unique_news_gid(entries: &[(usize, String)], index: usize) -> Option<&str> {
    let mut matches = entries.iter().filter(|(i, gid)| *i == index && !gid.trim().is_empty());
    let (_, gid) = matches.next()?;
    matches.next().is_none().then_some(gid.as_str())
}

fn open_news_bound(bp: &mut BigPicture, ui: &Ui, f: &Frame, app: AppId, index: usize, gid: &str) {
    let Some(scope) = news_scope(f.app) else { return };
    if !ui.is_enabled() || !ui.is_visible() || gid.trim().is_empty() || app == 0 { return; }
    // Both the Home and Detail presses must still own their painted origin.
    let valid_origin = match bp.page() {
        Page::Tab(Tab::Home) => true,
        Page::Game(id) => id == app,
        _ => false,
    };
    if !valid_origin { return; }
    bp.open_news_visit(NewsVisit { scope, app, index, gid: gid.to_owned(), published: None }, f.now);
}

fn open_news_from_intent(bp: &mut BigPicture, ui: &Ui, f: &Frame, app: AppId, index: usize, source: Id) {
    let intent = ui.ctx().data_mut(|d| {
        let value = d.get_temp::<NewsIntent>(source);
        d.remove::<NewsIntent>(source);
        value
    });
    let origin_matches = (source == news_intent_id() && bp.page() == Page::Tab(Tab::Home))
        || (source == detail_news_intent_id() && bp.page() == Page::Game(app));
    if origin_matches
        && let Some(intent) = intent.filter(|i| i.app == app && i.frame == ui.ctx().cumulative_frame_nr())
        && let Some(gid) = unique_news_gid(&intent.entries, index)
    {
        open_news_bound(bp, ui, f, app, index, gid);
    }
}

fn select_news_event(
    posts: Vec<(AppId, usize, store::events::GameEvent)>,
    scope_valid: bool,
    observed: &[(AppId, usize, String)],
    visit: &NewsVisit,
) -> Option<std::sync::Arc<store::events::GameEvent>> {
    let (app, gid) = (visit.app, visit.gid.as_str());
    // The display list already deduplicates; only the same-scope raw
    // observation can establish that its article actually has a unique GID.
    if !scope_valid || gid.trim().is_empty()
        || observed.iter().filter(|(id, _, candidate)| *id == app && candidate.as_str() == gid).count() != 1
    {
        return None;
    }
    let mut matches = posts.into_iter().filter(|(id, _, e)| *id == app && e.gid == gid);
    if let Some((_, _, event)) = matches.next() {
        return matches.next().is_none().then(|| std::sync::Arc::new(event));
    }
    // This is not an ordinal fallback: the current scoped raw feed just
    // revalidated the exact GID. A removed or duplicate GID cannot get here.
    visit.published.as_ref().filter(|event| event.gid == gid).cloned()
}

fn news_image(ui: &Ui, f: &Frame, left: f32, y: f32, width: f32, url: &str, steam_skin: bool) -> f32 {
    let s = f.s;
    let img_r = Rect::from_min_size(pos2(left, y), vec2(width, (width * 0.42).min(360.0 * s)));
    let radius = paint::radius(if steam_skin { 4.0 * s } else { 14.0 * s });
    if !w::paint_cover(ui, img_r, url, radius) {
        paint::skeleton(ui, &f.t, img_r, radius);
    }
    if steam_skin {
        ui.painter().rect_stroke(img_r, radius, egui::Stroke::new(1.0, super::steam_skin_views::STEAM_BORDER_SUBTLE), egui::StrokeKind::Inside);
    }
    img_r.bottom() + 26.0 * s
}

#[test]
fn news_intent_never_accepts_empty_or_ambiguous_ordinal() {
    let entries = vec![(4, "gid-b".into()), (2, "gid-a".into())];
    assert_eq!(unique_news_gid(&entries, 2), Some("gid-a"));
    assert_eq!(unique_news_gid(&entries, 0), None);
    assert_eq!(unique_news_gid(&[(0, "".into())], 0), None);
    assert_eq!(unique_news_gid(&[(0, "x".into()), (0, "y".into())], 0), None);
}
#[test]
fn w14_home_detail_news_intent_context_lock_regression() {
    let ctx = egui::Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let event = |gid: &str| store::events::GameEvent {
        gid: gid.into(), title: String::new(), kind: store::events::EventKind::News, time: 1,
        capsule: None, header: None, body: vec![], summary: String::new(), votes_up: 0, comments: 0,
    };
    let posts = vec![(11, 5, event("other")), (42, 7, event("detail")), (42, 8, event("second"))];
    let mut previous = None;
    for first in [true, false] {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let frame = ctx.cumulative_frame_nr();
            if first {
                record_home_news_intent(ctx, 11, 5, "home");
                record_detail_news_intent(ctx, 42, &posts);
            } else {
                assert_ne!(previous, Some(frame));
                record_detail_news_intent(ctx, 42, &[]);
            }
            let home = ctx.data(|d| d.get_temp::<NewsIntent>(news_intent_id())).unwrap();
            let detail = ctx.data(|d| d.get_temp::<NewsIntent>(detail_news_intent_id())).unwrap();
            assert_eq!(home.app, 11);
            assert_eq!(unique_news_gid(&home.entries, 5), Some("home"));
            assert_eq!(detail.app, 42);
            assert_eq!(detail.frame, frame);
            if first {
                assert_eq!(home.frame, frame);
                assert_eq!(unique_news_gid(&detail.entries, 7), Some("detail"));
                assert_eq!(unique_news_gid(&detail.entries, 8), Some("second"));
                assert_eq!(unique_news_gid(&detail.entries, 5), None);
                previous = Some(frame);
            } else {
                assert_eq!(Some(home.frame), previous);
                assert_ne!(home.frame, frame);
                assert!(detail.entries.is_empty());
            }
        }).textures_delta.clear();
    }
}

#[cfg(test)]
mod w20_news_visits {
    use super::*;

    fn scope() -> NewsScope {
        NewsScope { owner: 7, login_epoch: 23, country: "US".into(), language: "english",
            online: true, session: Some(7) }
    }

    fn ticket(gid: &str) -> NewsVisit {
        NewsVisit { scope: scope(), app: 11, index: 2, gid: gid.into(), published: None }
    }

    fn article(gid: &str, title: &str) -> store::events::GameEvent {
        store::events::GameEvent {
            gid: gid.into(), title: title.into(), kind: store::events::EventKind::Update, time: 1,
            capsule: None, header: None, body: Vec::new(), summary: String::new(),
            votes_up: 0, comments: 0,
        }
    }

    #[test]
    fn w20_news_home_detail_nested_back_restores_independent_equal_routes() {
        let mut bp = BigPicture::default();
        let home = Id::unique("fixture-home-news-a");
        let header = Id::unique("fixture-reader-header");
        let detail = Id::unique("fixture-detail-news-b");
        bp.focus.current = Some(home);
        bp.open_news_visit(ticket("post-a"), 1.0);
        let parent = bp.page_state_key();
        bp.scroller("page").pos = 340.0;
        bp.scroller("page").target = 340.0;
        bp.focus.current = Some(header);
        bp.open(Page::Game(11), 2.0);
        bp.focus.current = Some(detail);
        bp.open_news_visit(ticket("post-b"), 3.0);
        let child = bp.page_state_key();
        assert_eq!(bp.page(), Page::News(11, 2));
        assert_eq!(bp.news_visit().map(|v| v.gid.as_str()), Some("post-b"));
        assert_ne!(child, parent);
        assert_eq!(bp.scroller("page").pos, 0.0);
        bp.scroller("page").pos = 25.0;

        bp.back(4.0);
        assert_eq!(bp.page(), Page::Game(11));
        assert_eq!(bp.focus.current, Some(detail));
        assert!(!bp.scroll.contains_key(&format!("{child}/page")));
        bp.back(5.0);
        assert_eq!(bp.page_state_key(), parent);
        assert_eq!(bp.news_visit().map(|v| v.gid.as_str()), Some("post-a"));
        assert_eq!(bp.focus.current, Some(header));
        assert!(!bp.focus.moved);
        assert_eq!(bp.scroller("page").pos, 340.0);
        assert_eq!(bp.scroller("page").target, 340.0);
        bp.back(6.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));
        assert_eq!(bp.focus.current, Some(home));
        assert!(bp.news_entries.is_empty());
        assert!(!bp.scroll.contains_key(&format!("{parent}/page")));
    }

    #[test]
    fn w20_news_same_gid_reopen_and_replace_truncate_clear_retire_exact_entries() {
        let mut bp = BigPicture::default();
        bp.open_news_visit(ticket("same-gid"), 1.0);
        let first = bp.page_state_key();
        bp.scroller("page").pos = 100.0;
        bp.open_news_visit(ticket("same-gid"), 2.0);
        let second = bp.page_state_key();
        assert_ne!(first, second);
        bp.scroller("page").pos = 23.0;
        bp.replace_top(Page::News(11, 2), 3.0);
        assert!(bp.news_visit().is_none());
        assert!(!bp.scroll.contains_key(&format!("{second}/page")));
        bp.open_news_visit(ticket("same-gid"), 4.0);
        let third = bp.page_state_key();
        assert_ne!(first, third);
        assert_ne!(second, third);
        bp.scroller("page").pos = 55.0;
        bp.truncate_pages(1);
        assert_eq!(bp.page_state_key(), first);
        assert_eq!(bp.scroller("page").pos, 100.0);
        assert!(!bp.scroll.contains_key(&format!("{third}/page")));
        bp.switch_tab(Tab::Library, 5.0, true);
        assert!(bp.news_entries.is_empty() && bp.news_visit().is_none());
        assert!(!bp.scroll.contains_key(&format!("{first}/page")));
    }

    #[test]
    fn w20_news_hidden_ticket_cannot_survive_owner_session_or_locale_change() {
        let changes = [
            NewsScope { owner: 8, ..scope() },
            NewsScope { login_epoch: 24, ..scope() },
            NewsScope { country: "DE".into(), ..scope() },
            NewsScope { language: "german", ..scope() },
            NewsScope { online: false, ..scope() },
            NewsScope { session: None, ..scope() },
        ];
        for changed in changes {
            let mut bp = BigPicture::default();
            bp.open_news_visit(ticket("post-a"), 1.0);
            let first = bp.page_state_key();
            bp.scroller("page").pos = 100.0;
            bp.open(Page::Game(11), 2.0);
            bp.sync_news_scope(Some(&changed));
            bp.sync_news_scope(Some(&scope()));
            bp.back(3.0);
            assert_eq!(bp.page(), Page::News(11, 2));
            assert!(bp.news_entries.is_empty() && bp.news_visit().is_none());
            assert!(!bp.scroll.contains_key(&format!("{first}/page")));
        }
    }

    #[test]
    fn w20_news_current_gid_is_required_even_with_old_body_and_same_ordinal() {
        let mut saved = ticket("post-a");
        saved.published = Some(std::sync::Arc::new(article("post-a", "original")));
        let projected = vec![(11, 2, article("post-b", "wrong ordinal")),
                             (11, 9, article("post-a", "current"))];
        let unique = vec![(11, 9, "post-a".into()), (10, 3, "post-a".into())];
        assert_eq!(select_news_event(projected.clone(), true, &unique, &saved).unwrap().title, "current");
        assert_eq!(select_news_event(vec![projected[0].clone()], true, &unique, &saved).unwrap().title, "original");
        assert!(select_news_event(projected.clone(), false, &unique, &saved).is_none());
        assert!(select_news_event(projected.clone(), true, &[(10, 9, "post-a".into())], &saved).is_none());
        assert!(select_news_event(projected.clone(), true, &[(11, 2, "post-b".into())], &saved).is_none());
        let mut duplicates = unique.clone();
        duplicates.push((11, 5, "post-a".into()));
        assert!(select_news_event(projected.clone(), true, &duplicates, &saved).is_none());
        let mut duplicated_projection = projected;
        duplicated_projection.push((11, 8, article("post-a", "duplicate")));
        assert!(select_news_event(duplicated_projection, true, &unique, &saved).is_none());
    }
}

/// Inline What's New article reader (scrolls with up/down or right stick).
fn news_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId, index: usize) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1100.0 * s);
    let mut y = top + 20.0 * s;
    let steam_skin = paint_steam_viewport_bg(ui, f, top);
    let scope = news_scope(f.app);
    let Some(visit) = bp.news_visit().filter(|visit|
        visit.app == id && visit.index == index && scope.as_ref().is_some_and(|scope| visit.in_scope(scope)))
    else {
        bp.news_body_unavailable = true;
        empty(bp, ui, f, f.view.top() + 20.0 * s, icons::NOTE, t!("Article unavailable"), "", None);
        return 420.0 * s;
    };
    let (event, loading) = with_library(f.app, f.actions, |lib, ctx| {
        let (posts, loading) = lib.detail_news_posts(id);
        let (scope_valid, pending, _, _, observed) = lib.home_news_observation(ctx.state);
        (select_news_event(posts, scope_valid, &observed, visit), loading || pending)
    }).unwrap_or_default();
    let Some(event) = event else {
        if !loading && let Some(visit) = bp.news_visit_mut() {
            visit.published = None;
        }
        bp.news_body_unavailable = true;
        empty(bp, ui, f, f.view.top() + 20.0 * s, icons::NOTE,
            if loading { t!("Loading…") } else { t!("Article unavailable") }, "", None);
        return 420.0 * s;
    };
    if let Some(visit) = bp.news_visit_mut() {
        visit.published = Some(std::sync::Arc::clone(&event));
    }
    bp.bg_want = Some(id);

    let game_name = f.app.state.app_name(id).unwrap_or_default().to_string();
    let (r, open_hit) = button(bp, ui, f, Id::unique(("bp-news-open-game", id)), pos2(left, y), 0.0, Some(icons::CONTROLLER), &game_name, Kind::Secondary, None);
    bp.preferred = Some(Id::unique(("bp-news-open-game", id)));
    if open_hit.activated {
        open_game(bp, f, id);
    }
    let _ = r;
    y += 92.0 * s;

    let p = ui.painter().clone();
    let title_r = paint::wrapped(&p, pos2(left, y), &event.title, w::font_bold(38.0 * s), f.t.text, width, 3);
    y = title_r.bottom() + 10.0 * s;
    p.text(pos2(left, y), Align2::LEFT_TOP, ui::date(event.time), w::font_medium(19.0 * s), f.t.text_dim);
    y += 38.0 * s;

    if let Some(url) = event.header.as_deref().and_then(store::html::valid_http_url)
        .or_else(|| event.capsule.as_deref().and_then(store::html::valid_http_url)) {
        y = news_image(ui, f, left, y, width, &url, steam_skin);
    }

    if event.body.is_empty() && !event.summary.is_empty() {
        let r = paint::wrapped(&p, pos2(left, y), &event.summary, w::font(22.0 * s), f.t.text, width, usize::MAX);
        y = r.bottom() + 20.0 * s;
    } else {
        for block in &event.body {
            match block {
                store::html::Block::Heading(h) => {
                    y += 10.0 * s;
                    let r = paint::wrapped(&p, pos2(left, y), h, w::font_bold(27.0 * s), f.t.text, width, 4);
                    y = r.bottom() + 14.0 * s;
                }
                store::html::Block::Paragraph(runs) => {
                    let text: String = runs.iter().map(|(t, _)| t.as_str()).collect();
                    if !text.trim().is_empty() {
                        let r = paint::wrapped(&p, pos2(left, y), text.trim(), w::font(21.0 * s), f.t.text_dim, width, usize::MAX);
                        y = r.bottom() + 16.0 * s;
                    }
                }
                store::html::Block::Bullet(runs) => {
                    let text: String = runs.iter().map(|(t, _)| t.as_str()).collect();
                    if !text.trim().is_empty() {
                        let r = paint::wrapped(&p, pos2(left + 20.0 * s, y), &format!("•  {}", text.trim()), w::font(20.0 * s), f.t.text_dim, width - 20.0 * s, usize::MAX);
                        y = r.bottom() + 10.0 * s;
                    }
                }
                store::html::Block::Image(url) => {
                    if let Some(url) = store::html::valid_http_url(url) {
                        y = news_image(ui, f, left, y, width, &url, steam_skin);
                    }
                }
                store::html::Block::Video(_) => {}
            }
        }
    }
    y - top + 40.0 * s
}

// ---------- Library ----------

fn runs_here(app: &model::OwnedApp) -> bool {
    let mut launch = app.launch.iter().filter(|option| !option.executable.is_empty()).peekable();
    if launch.peek().is_some() {
        return launch.any(|option| option.runs_on_this_os() || cfg!(target_os = "linux") && option.os_list.split(',').any(|os| os.trim() == "windows"));
    }
    app.depots.iter().filter(|depot| depot.dlc_app.is_none() && !depot.manifests.is_empty()).any(|depot| {
        depot.os.is_empty()
            || depot.os.split(',').any(|os| {
                let os = os.trim();
                os == std::env::consts::OS || cfg!(target_os = "linux") && os == "windows"
            })
    })
}

// Only a completed manifest and a reachable install directory count. A slow
// or removed card must never stall the UI. No timer, watcher or per-frame I/O.
type InstalledRows = std::collections::BTreeMap<AppId, usize>;

#[derive(Clone)]
struct FolderCheck {
    fingerprint: u64,
    ready: std::sync::Arc<std::sync::OnceLock<InstalledRows>>,
    all_ready: std::sync::Arc<std::sync::OnceLock<std::collections::BTreeSet<usize>>>,
}

fn complete_manifest(state: model::InstallState) -> bool {
    matches!(state, model::InstallState::Installed | model::InstallState::UpdateRequired)
}

/// Only a reachable folder counts toward the installed game count.
fn installed_game(valid: bool, soundtrack: bool) -> bool {
    valid && !soundtrack
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn forget_folder_check(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<FolderCheck>(Id::unique("bp-lib-folders")));
}

// Use the same index space for the probe, home hero and library grid.
// A missing first installation must not hide another reachable copy.
fn folder_rows(app: &SteamApp) -> &[model::InstalledGame] {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !app.demo && !app.local.installations.is_empty() {
        return &app.local.installations;
    }
    &app.local.games
}

fn reachable_rows(
    paths: Vec<(AppId, usize, std::path::PathBuf)>,
    exists: impl Fn(&std::path::Path) -> bool,
) -> InstalledRows {
    let mut rows = InstalledRows::new();
    for (app, index, path) in paths {
        if !rows.contains_key(&app) && path.is_absolute() && exists(&path) {
            rows.insert(app, index);
        }
    }
    rows
}

#[cfg(test)]
#[test]
fn reachable_rows_keep_first_live_copy_and_skip_missing_primary() {
    let root = std::path::Path::new(if cfg!(windows) { r"C:\synthetic" } else { "/synthetic" });
    let paths = vec![(42, 0, root.join("a")), (42, 1, root.join("b")), (17, 2, "relative".into())];
    assert_eq!(reachable_rows(paths.clone(), |_| true), InstalledRows::from([(42, 0)]));
    assert_eq!(reachable_rows(paths.clone(), |p| p.ends_with("b")), InstalledRows::from([(42, 1)]));
    assert!(reachable_rows(paths, |_| false).is_empty());
}

/// Directory to probe when verifying whether an installed row's content exists
/// on disk. For a PICS-owned music app whose manifest fell back to `common`,
/// probe the sibling `steamapps/music/<folder>` path instead so a same-named
/// game folder never falsely marks an un-downloaded soundtrack ready.
fn folder_probe_path(state: &client::State, game: &model::InstalledGame) -> std::path::PathBuf {
    let owned_music = state
        .apps
        .as_ref()
        .and_then(|apps| apps.get(&game.app_id))
        .is_some_and(|app| local::is_music_kind(&app.kind));
    if owned_music && !local::is_soundtrack(game) {
        if let Some(folder) = game.install_dir.file_name() {
            return game.library.join("steamapps").join(local::MUSIC_KIND).join(folder);
        }
    }
    game.install_dir.clone()
}

fn check_folders(ui: &Ui, app: &SteamApp) -> FolderCheck {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    app.state.steam_id.hash(&mut h);
    (app.local_rev,app.state.launch_epoch).hash(&mut h);
    app.demo.hash(&mut h);
    for game in folder_rows(app) {
        game.app_id.hash(&mut h);
        (game.state as u8).hash(&mut h);
        folder_probe_path(&app.state, game).hash(&mut h);
        game.last_updated.hash(&mut h);
    }
    let fingerprint = h.finish();
    let key = Id::unique("bp-lib-folders");
    if let Some(check) = ui.ctx().data(|data| data.get_temp::<FolderCheck>(key))
        && check.fingerprint == fingerprint
    {
        return check;
    }
    let check = FolderCheck { fingerprint, ready: Default::default(), all_ready: Default::default() };
    let paths: Vec<_> = folder_rows(app)
        .iter()
        .enumerate()
        .filter(|(_, g)| complete_manifest(g.state))
        .map(|(index, g)| (g.app_id, index, folder_probe_path(&app.state, g)))
        .collect();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scanned_volumes:std::collections::HashMap<_,_>=folder_rows(app).iter().enumerate()
        .filter_map(|(i,g)|local::odin_storage::scanned_library(&g.library).ok().map(|v|(i,(v,g.install_dir.clone())))).collect();
    if paths.is_empty() || app.demo {
        let _ = check.all_ready.set(paths.iter().map(|(_,i,_)|*i).collect());
        let _ = check.ready.set(paths.into_iter().map(|(id, i, _)| (id, i)).collect());
    } else {
        let ready = check.ready.clone();
        let all_ready=check.all_ready.clone();
        let ctx = ui.ctx().clone();
        let job = std::thread::Builder::new().name("library-folders".into()).spawn(move || {
            // One probe per exact row; retain every reachable copy for Ready
            // while preserving first-live per-AppID Installed behavior.
            let valid:Vec<_>=paths.into_iter().filter(|(_,_,path)|path.is_absolute()&&path.is_dir()).collect();
            let _=all_ready.set(valid.iter().filter(|(_,i,_)|{
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { scanned_volumes.get(i).is_some_and(|(volume,dir)|volume.check_launch(dir).is_ok()) }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                { let _=i;true }
            }).map(|(_,i,_)|*i).collect());
            let rows = reachable_rows(valid, |_| true);
            // A new account or recheck uses a different cell. A late result
            // cannot overwrite it, even if the same app IDs are present.
            let _ = ready.set(rows);
            ctx.request_repaint();
        });
        if job.is_err() {
            let _ = check.ready.set(InstalledRows::new());
        }
    }
    ui.ctx().data_mut(|data| data.insert_temp(key, check.clone()));
    check
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct LibraryFilters {
    kind: Option<&'static str>,
    deck: Option<u8>,
    controller: bool,
    played: Option<bool>,
    large: bool,
    hidden: bool,
}

fn played_status(minutes: Option<u64>, last_played: u64) -> Option<bool> {
    if last_played > 0 { Some(true) } else { minutes.map(|m| m > 0) }
}

impl LibraryFilters {
    #[cfg(test)]
    fn matches(self, app: Option<&model::OwnedApp>, played: Option<bool>, size: u64, hidden: bool) -> bool {
        let soundtrack = app.is_some_and(|o| local::is_music_kind(&o.kind));
        self.matches_entry(app, soundtrack, played, size, hidden)
    }

    fn matches_entry(
        self,
        app: Option<&model::OwnedApp>,
        soundtrack: bool,
        played: Option<bool>,
        size: u64,
        hidden: bool,
    ) -> bool {
        let kind_matches = self.kind.is_none_or(|kind| {
            if local::is_music_kind(kind) {
                soundtrack
            } else {
                !soundtrack && app.is_some_and(|o| o.kind.eq_ignore_ascii_case(kind))
            }
        });
        self.hidden == hidden
            && (self.played.is_none() || self.played == played)
            && (!self.large || size >= 10 * 1024 * 1024 * 1024)
            && kind_matches
            && self.deck.is_none_or(|rating| app.map_or(0, |o| o.deck) == rating)
            && (!self.controller || app.is_some_and(|o| o.categories.contains(&28)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LibrarySearchSortScope {
    visit: super::steam_ui::library::FilterScope,
    login: u64,
}

#[derive(Clone)]
struct LibrarySearchSort {
    scope: LibrarySearchSortScope,
    query: String,
    mode: library_search::LibrarySortMode,
}

#[derive(Clone, Default)]
struct LibraryView {
    owner: u64,
    expanded: bool,
    collection_page: usize,
    filters: LibraryFilters,
    steam_filter: library_search::LibraryFilterState,
    shortcut_view: super::steam_ui::library::ShortcutView,
    shortcut_login: u64,
    explicit_search_sort: Option<LibrarySearchSort>,
    // Restore the pre-search tile when the query is cleared in the same source.
    before_search: Option<(super::LibraryFilter, Id)>,
    editing: bool,
    waiting: Option<Id>,
    grid: Option<std::sync::Arc<LibraryGrid>>,
}

impl LibraryView {
    fn retain_search_sort(
        &mut self,
        scope: Option<LibrarySearchSortScope>,
        query: &str,
    ) -> Option<library_search::LibrarySortMode> {
        match self.explicit_search_sort.as_ref() {
            Some(sort) if Some(sort.scope) == scope && sort.query == query => Some(sort.mode),
            _ => {
                self.explicit_search_sort = None;
                None
            }
        }
    }

    // Selecting the same mode is still an explicit choice for this query.
    fn set_sort(
        &mut self,
        mode: library_search::LibrarySortMode,
        scope: LibrarySearchSortScope,
        query: &str,
    ) -> bool {
        if !super::steam_ui::library::set_supported_sort(&mut self.steam_filter.sort_mode, mode) {
            return false;
        }
        self.explicit_search_sort = (!query.trim().is_empty()).then(|| LibrarySearchSort {
            scope,
            query: query.to_owned(),
            mode,
        });
        true
    }
}

fn library_fingerprint(
    bp: &BigPicture,
    f: &Frame,
    filters: LibraryFilters,
    folders: &FolderCheck,
    collections_rev: u64,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bp.library_cache_rev.hash(&mut h);
    (bp.library_sort as u8).hash(&mut h);
    bp.library_query.trim().hash(&mut h);
    filters.hash(&mut h);
    (i18n::language() == i18n::Lang::SimplifiedChinese).hash(&mut h);
    folders.fingerprint.hash(&mut h);
    (std::sync::Arc::as_ptr(&folders.ready) as usize).hash(&mut h);
    folders.ready.get().is_some().hash(&mut h);
    f.app.demo.hash(&mut h);
    f.app.state.steam_id.hash(&mut h);
    f.app.local_rev.hash(&mut h);
    f.app.apps_rev.hash(&mut h);
    f.app.player_games_rev.hash(&mut h);
    collections_rev.hash(&mut h);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo {
        client::collections::local::revision().hash(&mut h);
        bp.local_groups.revision().hash(&mut h);
        f.app.local.installations.len().hash(&mut h);
    }
    f.app.state.apps.as_ref().map_or(0usize, |a| a.len()).hash(&mut h);
    f.app.local.games.len().hash(&mut h);
    f.app
        .state
        .player_games
        .get(&f.app.state.steam_id)
        .and_then(|r| r.as_ref().ok())
        .map_or(0usize, Vec::len)
        .hash(&mut h);
    client::family::state_fingerprint(&f.app.state).hash(&mut h);
    crate::offline_ui::owns_local_history(&f.app.state, &f.app.local.accounts).hash(&mut h);
    for row in &f.app.state.offline_playtime {
        row.hash(&mut h);
    }
    h.finish()
}

// The three sources can have different languages. Prefer a title that
// explains a match, then the existing Han-script title in the Chinese UI.
// Never translate or synthesize a game name from a dictionary.
fn library_title<'a>(names: &[&'a str], query: &library_search::Query, prefer_han: bool) -> Option<&'a str> {
    let titles = names.iter().copied().filter(|n| !n.trim().is_empty());
    let preferred =
        titles.clone().min_by_key(|n| (n.eq_ignore_ascii_case("unknown"), prefer_han && !n.chars().any(|c| matches!(c, '\u{3400}'..='\u{9fff}'))))?;
    if query.is_empty() || query.matches(preferred) {
        return Some(preferred);
    }
    Some(titles.filter(|&n| n != preferred).find(|n| query.matches(n)).unwrap_or(preferred))
}

fn ensure_library_cache(
    bp: &mut BigPicture,
    f: &mut Frame,
    filters: LibraryFilters,
    folders: &FolderCheck,
) {
    let collections_rev =
        with_library(f.app, f.actions, |lib, _| lib.collections_rev()).unwrap_or(0);
    let fingerprint = library_fingerprint(bp, f, filters, folders, collections_rev);
    if bp.library_cache.as_ref().is_some_and(|c| c.fingerprint == fingerprint) {
        return;
    }
    let (favorites, hidden, mut collections) =
        with_library(f.app, f.actions, |lib, _| (lib.favorites_set(), lib.hidden_set(), lib.collections_summary())).unwrap_or_default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo { bp.local_groups.append(f.app.state.steam_id, &mut collections); }
    let fingerprint = library_fingerprint(bp, f, filters, folders, collections_rev);
    let query = library_search::Query::new(&bp.library_query);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let aliases = (!query.is_empty() && !f.app.demo).then(|| {
        library_search::copy_titles(f.app.local.installations.iter().map(|g| (g.app_id, g.name.as_str())))
    });
    let prefer_han = i18n::language() == i18n::Lang::SimplifiedChinese;
    let entries = crate::builtin::entries(&f.app.state, &f.app.local);
    let history: std::collections::HashMap<_, _> = match f.app.state.player_games.get(&f.app.state.steam_id) {
        Some(Ok(list)) => list.iter().map(|g| (g.app_id, g)).collect(),
        _ => Default::default(),
    };
    let installed = folders.ready.get();
    let owns_history = crate::offline_ui::owns_local_history(&f.app.state, &f.app.local.accounts);
    let mut all_games: Vec<super::LibraryEntry> = entries
        .iter()
        .filter_map(|e| {
            let account = history.get(&e.app_id);
            let valid = installed.and_then(|rows| rows.get(&e.app_id)).and_then(|&i| folder_rows(f.app).get(i));
            let local = valid.or(e.installed);
            // Soundtracks are music apps: keep them out of the installed game
            // count and Installed view, but show their real folder state when
            // the Soundtracks type is selected.
            let soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, e.app_id);
            let game_installed = installed_game(valid.is_some(), soundtrack);
            let played = crate::offline_ui::indexed_play_history(
                &f.app.state, e.app_id, local.filter(|_| owns_history), account.copied(),
            );
            let minutes = played.minutes;
            let last_played = played.last.unwrap_or(0);
            let size = valid.map_or(0, |g| g.size_on_disk);
            if !filters.matches_entry(e.owned, soundtrack, played_status(minutes, last_played), size, hidden.contains(&e.app_id)) {
                return None;
            }
            let local_name = local.map_or("", |g| g.name.as_str());
            let history_name = account.map_or("", |g| g.name.as_str());
            let names = [e.name, local_name, history_name];
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let names = library_search::expand_titles(&names, aliases.as_ref().and_then(|a| a.get(&e.app_id)).map(Vec::as_slice));
            if !query.is_empty() && !query.matches_any(&names) {
                return None;
            }
            let name = library_title(&names, &query, prefer_han).map(str::to_owned).unwrap_or_else(|| e.app_id.to_string());
            let family = (!f.app.demo).then(|| client::family::inspect(&f.app.state, e.app_id));
            let borrowed = family.as_ref().is_some_and(client::family::AppFamilyStatus::is_borrowed);
            let family_busy = borrowed && family.as_ref().is_some_and(client::family::AppFamilyStatus::is_busy);
            Some(super::LibraryEntry {
                id: e.app_id,
                name,
                installed: game_installed,
                runs: e.owned.is_some_and(runs_here),
                favorite: favorites.contains(&e.app_id),
                borrowed,
                family_busy,
                last_played,
                playtime_minutes: minutes.unwrap_or(0),
                size_on_disk: size,
            })
        })
        .collect();

    // Navigation is based on AppId. Even equal names keep a stable order.
    let sort_mode = match bp.library_sort {
        super::LibrarySort::Title => crate::builtin::library::sort::SortMode::Alphabetical,
        super::LibrarySort::Recent => crate::builtin::library::sort::SortMode::RecentlyPlayed,
        super::LibrarySort::Playtime => crate::builtin::library::sort::SortMode::Playtime,
        super::LibrarySort::Size => crate::builtin::library::sort::SortMode::DiskSize,
    };
    crate::builtin::library::sort::sort_slice(&mut all_games, sort_mode, |g| {
        crate::builtin::library::sort::SortKey {
            app_id: g.id,
            name: &g.name,
            last_played: (g.last_played > 0).then_some(g.last_played),
            playtime_minutes: (g.playtime_minutes > 0).then_some(g.playtime_minutes),
            installed_size_bytes: (g.installed || g.size_on_disk > 0).then_some(g.size_on_disk),
        }
    });
    if !query.is_empty() {
        library_search::rank_filtered_entries(&bp.library_query, &mut all_games, |g| {
            (g.id, g.name.as_str(), g.installed, g.last_played)
        });
    }
    if !collections.is_empty() {
        let visible: std::collections::HashSet<_> = all_games.iter().map(|g| g.id).collect();
        for (_, members) in &mut collections {
            members.retain(|id| visible.contains(id));
        }
    }

    let n_installed = all_games.iter().filter(|g| g.installed).count();
    let n_favorites = all_games.iter().filter(|g| g.favorite).count();
    let n_runs = all_games.iter().filter(|g| g.runs).count();
    bp.library_cache = Some(super::LibraryCache { fingerprint, all_games, collections, n_installed, n_favorites, n_runs });
}

pub(super) fn library_search_box(bp: &mut BigPicture, ui: &Ui, f: &Frame, mut y: f32) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let right = f.view.right() - f.pad;
    // Inline local library filter box (typing uses the bottom overlay OSK).
    if bp.library_search_open || !bp.library_query.is_empty() {
        let can_clear = !bp.library_search_open && !bp.library_query.is_empty();
        let clear_space = if can_clear { paint::pill_width(ui, true, t!("Clear"), s) + 16.0 * s } else { 0.0 };
        let field_w = (right - left - clear_space).clamp(1.0, 960.0 * s);
        let field = Rect::from_min_size(pos2(left, y), vec2(field_w, 72.0 * s));
        if bp.library_search_open {
            bp.osk.field_rect = Some(field);
        }
        let hit = bp.focus.item(ui, Id::unique("bp-lib-filter-box"), field, ui.clip_rect(), Place::Page);
        let steam_skin = is_steam_skin(ui.ctx());
        let p = ui.painter().clone();
        let active_steam = steam_skin && (bp.library_search_open || hit.focused);
        let field_r = if steam_skin { 2.0 * s } else { 36.0 * s };
        let field_bg = if active_steam {
            super::steam_skin::SpPalette::FOCUS_BG
        } else if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_6
        } else {
            Color32::from_black_alpha(125)
        };
        let field_border = if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_8
        } else {
            f.t.accent.gamma_multiply(if bp.library_search_open { 0.85 } else { 0.45 })
        };
        p.rect_filled(field, paint::radius(field_r), field_bg);
        if !active_steam {
            p.rect_stroke(
                field,
                paint::radius(field_r),
                egui::Stroke::new(if steam_skin { 1.0 } else { 2.0 * s }, field_border),
                egui::StrokeKind::Inside,
            );
        }
        let icon_col = if active_steam {
            super::steam_skin::SpPalette::FOCUS_INK
        } else if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_11
        } else {
            f.t.text_dim
        };
        p.text(pos2(field.left() + 30.0 * s, field.center().y), Align2::LEFT_CENTER, icons::SEARCH, w::font(26.0 * s), icon_col);
        let inner = Rect::from_min_max(pos2(field.left() + 72.0 * s, field.top() + 10.0 * s), pos2(field.right() - 28.0 * s, field.bottom() - 10.0 * s));
        let field_theme = if active_steam {
            let mut t = f.t.clone();
            t.text = super::steam_skin::SpPalette::FOCUS_INK;
            t.text_faint = super::steam_skin::SpPalette::GREYNEUTRAL_10;
            t.accent = super::steam_skin::SpPalette::BLUE_8;
            Some(t)
        } else if steam_skin {
            let mut t = f.t.clone();
            t.text = super::steam_skin::SpPalette::HIGH_EMPHASIS;
            t.text_faint = super::steam_skin::SpPalette::GREYNEUTRAL_11;
            t.accent = super::steam_skin::SpPalette::BLUE_8;
            Some(t)
        } else {
            None
        };
        super::osk::paint_single_line_field(
            &p,
            inner,
            &bp.library_query,
            t!("Filter your library…"),
            w::font_semibold(26.0 * s),
            field_theme.as_ref().unwrap_or(&f.t),
            f.now,
            bp.library_search_open,
            if bp.library_search_open { bp.osk.caret } else { bp.library_query.chars().count() },
            bp.library_search_open && bp.osk.selected_all,
        );
        if hit.focused {
            if steam_skin {
                bp.focus.hide_ring();
            } else {
                bp.focus.ring_around(field, field_r);
            }
        }
        if hit.activated {
            bp.library_search_open = true;
            bp.osk.reset_focus();
            ui.ctx().request_repaint();
        }
        if can_clear
            && button(bp, ui, f, Id::unique("bp-lib-clear"), pos2(field.right() + 16.0 * s, y), 0.0, Some(icons::X), t!("Clear"), Kind::Secondary, None)
                .1
                .activated
        {
            bp.library_query.clear();
            bp.osk.reset_focus();
            ui.ctx().request_repaint();
        }

        y += 88.0 * s;
    }

    y
}

// A trigger pages the selection, keeping its column when possible.
// The normal focus reveal then scrolls to the selected item.
fn page_index(index: Option<usize>, count: usize, cols: usize, rows: usize, forward: bool) -> Option<usize> {
    if count == 0 || cols == 0 {
        return None;
    }
    let Some(index) = index else { return forward.then_some(0) };
    let row = index / cols;
    let next = if forward { row.saturating_add(rows).min((count - 1) / cols) } else { row.saturating_sub(rows) };
    Some((next * cols + index % cols).min(count - 1))
}

pub(super) fn page_target(bp: &BigPicture, f: &Frame, cols: usize, stride: f32, mut ids: impl ExactSizeIterator<Item = Id> + Clone) -> Option<Id> {
    if bp.library_search_open || f.lt == f.rt {
        return None;
    }
    let rows = ((f.view.height() / stride).floor() as usize).max(1);
    let index = ids.clone().position(|id| Some(id) == bp.focus.current);
    let next = page_index(index, ids.len(), cols, rows, f.rt)?;
    ids.nth(next)
}

pub(super) fn apply_page_target(bp: &mut BigPicture, target: Option<Id>) {
    // Change focus after processing A so a simultaneous press cannot launch
    // a shortcut or select a candidate that the user hasn't seen.
    if let Some(id) = target
        && bp.page() == Page::Tab(Tab::Library)
        && bp.focus.exists(id)
    {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
    }
}

struct LibraryGrid {
    fingerprint: u64,
    source: super::LibraryFilter,
    tiles: Vec<(usize, Id)>,
}

impl LibraryGrid {
    fn new(cache: &super::LibraryCache, source: super::LibraryFilter) -> Self {
        use super::LibraryFilter;
        let members = match &source {
            LibraryFilter::Collection(name) => cache.collections.iter().find(|(n, _)| n == name).map(|(_, s)| s),
            _ => None,
        };
        let tiles = cache
            .all_games
            .iter()
            .enumerate()
            .filter_map(|(i, g)| {
                let include = match &source {
                    LibraryFilter::Installed => g.installed,
                    LibraryFilter::Favorites => g.favorite,
                    LibraryFilter::RunsHere => g.runs,
                    LibraryFilter::All => true,
                    LibraryFilter::NonSteam => false,
                    LibraryFilter::Collection(_) => members.is_some_and(|s| s.contains(&g.id)),
                };
                include.then(|| (i, Id::unique(("bp-lib", g.id))))
            })
            .collect();
        Self { fingerprint: cache.fingerprint, source, tiles }
    }
}

fn steam_capsule_deck_badge(deck: u8) -> super::steam_ui::library::CapsuleDeckBadge {
    use super::steam_ui::library::CapsuleDeckBadge;
    match deck {
        3 => CapsuleDeckBadge::Verified,
        2 => CapsuleDeckBadge::Playable,
        1 => CapsuleDeckBadge::Unsupported,
        _ => CapsuleDeckBadge::None,
    }
}

fn steam_detail_compat_badge(app: Option<&model::OwnedApp>) -> super::steam_ui::detail::DetailCompatBadge {
    use super::steam_ui::detail::DetailCompatBadge;
    match app.map(|a| a.deck) {
        Some(3) => DetailCompatBadge::Verified,
        Some(2) => DetailCompatBadge::Playable,
        Some(1) => DetailCompatBadge::Unsupported,
        // The library launch filter also accepts Proton and OS-neutral depots.
        // Neither those nor a Linux executable establish a Steam Deck rating.
        _ => DetailCompatBadge::Unknown,
    }
}

fn load_library_view(bp: &mut BigPicture, ui: &Ui, owner: model::SteamId) -> (Id, LibraryView) {
    let key = Id::unique(("bp-library-view", bp.in_game()));
    let mut view = ui
        .ctx()
        .data(|d| d.get_temp::<LibraryView>(key))
        .unwrap_or(LibraryView { owner, ..Default::default() });
    if view.owner != owner {
        view = LibraryView { owner, ..Default::default() };
        bp.library_query.clear();
        bp.library_search_open = false;
        bp.library_filter = None;
        bp.steam_library_collection = None;
        super::steam_ui::library::forget_grid_focus(ui, bp.in_game());
    }
    (key, view)
}

fn sync_bp_sort_from_steam(bp: &mut BigPicture, mode: library_search::LibrarySortMode) {
    use library_search::LibrarySortMode;
    match mode {
        LibrarySortMode::Title => bp.library_sort = super::LibrarySort::Title,
        LibrarySortMode::Recent => bp.library_sort = super::LibrarySort::Recent,
        LibrarySortMode::Playtime => bp.library_sort = super::LibrarySort::Playtime,
        LibrarySortMode::Size => bp.library_sort = super::LibrarySort::Size,
        LibrarySortMode::ReleaseDate | LibrarySortMode::ReviewScore | LibrarySortMode::Metacritic
        | LibrarySortMode::FriendsPlaying | LibrarySortMode::AchievementCompletion | LibrarySortMode::AddedDate => {}
    }
}

struct LibrarySortRow {
    meta: model::LibrarySortMetadata,
    friends: Option<u32>,
    achievements: Option<(u32,u32)>,
    item: super::steam_ui::library::LibraryCapsuleItem,
    playtime_mins: u32,
    size_bytes: u64,
}

impl LibrarySortRow {
    fn sort_key(&self) -> library_search::LibrarySortKey<'_> {
        library_search::LibrarySortKey {
            app_id: self.item.app_id,
            title: &self.item.title,
            last_played: self.item.last_played_unix.unwrap_or(0),
            playtime_mins: self.playtime_mins,
            size_bytes: self.size_bytes,
            release_date: self.meta.release.unwrap_or(0),
            review_score: self.meta.review_percent,
            metacritic: self.meta.metacritic,
            acquired: self.meta.acquired,
            friends: self.friends,
            achievements: self.achievements,
        }
    }
}

fn steam_library_query_title(
    app_id: AppId,
    base: &[&str],
    aliases: Option<&[&str]>,
    query: &library_search::Query,
    prefer_han: bool,
) -> Option<String> {
    let names = library_search::expand_titles(base, aliases);
    (query.is_empty() || query.matches_any(&names)).then(|| {
        library_title(&names, query, prefer_han).map_or_else(|| app_id.to_string(), str::to_owned)
    })
}

fn order_steam_library_rows(
    rows: &mut Vec<LibrarySortRow>,
    query: &str,
    mode: library_search::LibrarySortMode,
    explicit: Option<library_search::LibrarySortMode>,
    aliases: Option<&std::collections::HashMap<AppId, Vec<&str>>>,
) {
    // The projection orders every matched card once. For relevance, keep the
    // field sort as fallback when a query has no ranked match for a row.
    let effective = super::steam_ui::library::effective_sort(explicit.unwrap_or(mode));
    rows.sort_by(|a, b| effective.cmp_entries(&a.sort_key(), &b.sort_key()));
    if explicit.is_none() {
        super::search_rank::rank_filtered_entries_with_aliases(
            query,
            rows,
            |row| {
                let item = &row.item;
                (item.app_id, item.title.as_str(), item.installed, item.last_played_unix.unwrap_or(0))
            },
            |id| aliases.and_then(|a| a.get(&id)).map(Vec::as_slice).unwrap_or_default(),
        );
    }
}

#[cfg(test)]
mod w22_library_search_sort {
    use super::library_search::{GridAnchor, LibrarySortMode as Sort, Query};
    use super::super::steam_ui::library::{CapsuleDeckBadge, FilterScope, LibraryCapsuleItem};
    use super::*;
    use std::collections::{HashMap, hash_map::DefaultHasher};
    use std::hash::Hasher;

    fn scope() -> LibrarySearchSortScope {
        LibrarySearchSortScope { visit: FilterScope { owner: 81, visit: 3, epoch: 2 }, login: 9 }
    }

    fn row(
        app_id: AppId, title: String, installed: bool, recent: u64,
        release: Option<u64>, review: Option<u8>,
    ) -> LibrarySortRow {
        LibrarySortRow {
            item: LibraryCapsuleItem {
                app_id, focus_id: Id::unique(("bp-lib", app_id)), title, installed,
                update_pending: false, running: false, soundtrack: false,
                last_played_unix: (recent != 0).then_some(recent), never_played: recent == 0,
                full_controller: false, deck_badge: CapsuleDeckBadge::None,
            },
            meta: model::LibrarySortMetadata { release, review_percent: review, ..Default::default() },
            friends: None, achievements: None, playtime_mins: 0, size_bytes: 0,
        }
    }

    #[test]
    fn explicit_default_choice_is_scoped_and_never_revives_after_change() {
        let current = scope();
        let mut view = LibraryView::default();
        assert_eq!(view.steam_filter.sort_mode, Sort::Recent);
        assert_eq!(view.retain_search_sort(Some(current), "test"), None);
        // Same as the displayed default; not the absence of an explicit choice.
        assert!(view.set_sort(Sort::Recent, current, "test"));
        for _ in 0..2 {
            // Opening the sort menu and canceling dispatches no change.
            assert_eq!(view.retain_search_sort(Some(current), "test"), Some(Sort::Recent));
        }
        for (other, query) in [
            (Some(current), "test!"),
            (Some(current), ""),
            (None, "test"),
            (Some(LibrarySearchSortScope { login: 10, ..current }), "test"),
            (Some(LibrarySearchSortScope { visit: FilterScope { owner: 82, ..current.visit }, ..current }), "test"),
            (Some(LibrarySearchSortScope { visit: FilterScope { visit: 4, ..current.visit }, ..current }), "test"),
            (Some(LibrarySearchSortScope { visit: FilterScope { epoch: 3, ..current.visit }, ..current }), "test"),
        ] {
            assert!(view.set_sort(Sort::ReleaseDate, current, "test"));
            assert_eq!(view.retain_search_sort(other, query), None);
            assert_eq!(view.retain_search_sort(Some(current), "test"), None, "no stale A→B→A");
        }
        assert!(view.set_sort(Sort::Title, current, ""));
        assert_eq!(view.retain_search_sort(Some(current), "test"), None);
    }

    #[test]
    fn same_mode_explicit_and_login_do_not_reuse_warm_projection() {
        let key = |mode, login| {
            let mut h = DefaultHasher::new();
            hash_library_search_sort(mode, login, &mut h);
            h.finish()
        };
        assert_ne!(key(None, 9), key(Some(Sort::Recent), 9));
        assert_ne!(key(Some(Sort::Recent), 9), key(Some(Sort::ReviewScore), 9));
        assert_ne!(key(Some(Sort::ReviewScore), 9), key(Some(Sort::ReviewScore), 10));
        assert_eq!(key(Some(Sort::Recent), 9), key(Some(Sort::Recent), 9));
    }

    #[test]
    fn submitted_alias_query_uses_one_order_and_keeps_selected_card_identity() {
        let query = Query::new("test");
        let aliases = HashMap::from([(5, vec!["Other Test"])]);
        let make_rows = || {
            [
                (1, "Test Zeta", false, 0, Some(300), Some(70)),
                (2, "Test Beta", true, 40, Some(100), Some(80)),
                (3, "Alpha Test", false, 0, None, None),
                (5, "Other copy", false, 500, Some(200), Some(99)),
                (9, "Unrelated", true, 900, Some(600), Some(100)),
            ].into_iter().filter_map(|(id, name, installed, at, release, review)| {
                steam_library_query_title(id, &[name], aliases.get(&id).map(Vec::as_slice), &query, false)
                    .map(|title| row(id, title, installed, at, release, review))
            }).collect::<Vec<_>>()
        };
        // The retained query text is identical after physical Enter and OSK
        // Submit. Test the production projection downstream of either closure.
        let ids = |rows: &[LibrarySortRow]| rows.iter().map(|r| r.item.app_id).collect::<Vec<_>>();
        let focus_id = |r: &LibrarySortRow| r.item.focus_id;
        let mut reference = make_rows();
        order_steam_library_rows(&mut reference, "test", Sort::Recent, None, Some(&aliases));
        assert_eq!(ids(&reference), [2, 1, 5, 3]);
        let selected = reference[0].item.focus_id;
        let anchor = GridAnchor::at(0, reference.len(), |i| focus_id(&reference[i])).unwrap();
        for (sort, expected) in [
            (Sort::ReleaseDate, [1, 5, 2, 3]),
            (Sort::ReviewScore, [5, 2, 1, 3]),
            (Sort::Title, [3, 5, 2, 1]),
            (Sort::Recent, [5, 2, 3, 1]),
        ] {
            let mut next = make_rows();
            order_steam_library_rows(&mut next, "test", Sort::Recent, Some(sort), Some(&aliases));
            assert_eq!(ids(&next), expected);
            assert_eq!(anchor.replacement(Some(selected), next.len(), |i| focus_id(&next[i])), None);
            assert_eq!(next.iter().find(|r| focus_id(r) == selected).map(|r| r.item.app_id), Some(2));
            assert_eq!(next.last().unwrap().item.app_id, expected[3]);
        }
    }

    #[test]
    fn pinyin_alias_and_missing_values_are_not_a_second_sort() {
        let query = Query::new("hadisi");
        let title = steam_library_query_title(4, &["Hades"], Some(&["哈迪斯"]), &query, true);
        assert_eq!(title.as_deref(), Some("哈迪斯"));
        assert_eq!(steam_library_query_title(4, &["Hades"], None, &query, true), None);
        let mut rows = vec![
            row(90, "Same title".into(), true, 0, None, None),
            row(4, "Same title".into(), false, 500, Some(100), Some(89)),
            row(3, "Same title".into(), true, 0, Some(100), Some(89)),
        ];
        order_steam_library_rows(&mut rows, "same", Sort::Recent, Some(Sort::ReviewScore), None);
        assert_eq!(rows.into_iter().map(|r| r.item.app_id).collect::<Vec<_>>(), [3, 4, 90]);
    }
}

const LIBRARY_SHORTCUT_DISCOVERY: &str = "steam-library-discovered-shortcuts";

// Keep mutable source probes outside the cached projection. In particular a
// same-sized replacement shortcut or collection must not keep an old owner's
// title, cover, provenance or membership visible.
struct SteamLibrarySources {
    favorites: std::collections::BTreeSet<AppId>,
    hidden: std::collections::BTreeSet<AppId>,
    collections: Vec<(String, String, std::collections::BTreeSet<AppId>, bool)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    dynamic: Vec<(bool, crate::builtin::library::archive::DynamicCollection)>,
    collection_rev: u64,
    imported: Option<usize>,
    discovered: std::sync::Arc<Vec<super::shortcuts::DiscoveredImport>>,
    shortcut_rows: Vec<crate::builtin::library::ShortcutRow>,
    shortcut_stops: Vec<(Id, super::steam_ui::library::ShortcutStop)>,
}

type ShortcutDiscovery = (
    model::SteamId,
    u64,
    std::path::PathBuf,
    usize,
    std::time::Instant,
    std::sync::Arc<Vec<super::shortcuts::DiscoveredImport>>,
);

fn invalidate_import_discovery(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<ShortcutDiscovery>(Id::unique(LIBRARY_SHORTCUT_DISCOVERY)));
}

fn steam_library_sources(bp: &BigPicture, ui: &Ui, f: &mut Frame) -> SteamLibrarySources {
    let owner = f.app.state.steam_id;
    let visible = !f.app.demo && super::identity::viewer(&f.app.state).is_some();
    let (favorites, hidden, collections, collection_rev, imported) =
        with_library(f.app, f.actions, |lib, ctx| (lib.favorites_set(), lib.hidden_set(),
            if visible { lib.bp_account_collection_rows(ctx.state) } else { Vec::new() },
            lib.collections_rev(),
            if visible { lib.bp_shortcut_count_for(owner) } else { None })).unwrap_or_default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let dynamic = if !f.app.demo && owner != 0 {
        with_library(f.app, f.actions, |lib, ctx| lib.bp_dynamic_collection_sources(ctx.state)).unwrap_or_default()
    } else { Vec::new() };

    // Keep the ten-second display TTL, but never share a cached source across
    // login generations. The actual picker open rechecks a fresh source list.
    let login = f.app.state.launch_epoch;
    let cache_id = Id::unique(LIBRARY_SHORTCUT_DISCOVERY);
    let discovered = if let Some(count) = imported {
        let cached = ui.ctx().data(|d| d.get_temp::<ShortcutDiscovery>(cache_id))
            .filter(|(who, observed_login, path, n, when, _)| *who == owner && *observed_login == login
                && path == &f.app.local.steam_root && *n == count
                && when.elapsed() < std::time::Duration::from_secs(10));
        if let Some((_, _, _, _, _, rows)) = cached { rows } else {
            let rows = std::sync::Arc::new(with_library(f.app, f.actions, |lib, ctx| {
                super::shortcuts::discover_library_imports(lib.steam_shortcuts(ctx))
            }).unwrap_or_default());
            ui.ctx().data_mut(|d| d.insert_temp(cache_id, (owner, login, f.app.local.steam_root.clone(),
                count, std::time::Instant::now(), rows.clone())));
            rows
        }
    } else {
        invalidate_import_discovery(ui.ctx());
        // No VDF probe for an unavailable account.
        static EMPTY: std::sync::OnceLock<std::sync::Arc<Vec<super::shortcuts::DiscoveredImport>>>
            = std::sync::OnceLock::new();
        EMPTY.get_or_init(Default::default).clone()
    };
    let shortcut_rows = if imported.is_some() && bp.steam_library_tab == super::steam_ui::library::LibraryTab::NonSteam {
        super::shortcuts::matching_rows(bp, f).0
    } else { Vec::new() };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shortcut_stops = if !bp.in_game() && shortcut_rows.iter().any(|row| row.running) {
        use super::steam_ui::library::ShortcutStop;
        with_library(f.app, f.actions, |lib, _| {
            shortcut_rows.iter().filter(|row| row.running).filter_map(|row| {
                let stop = if lib.lepton_stop_pending(row.key, owner) {
                    ShortcutStop::Pending
                } else {
                    let launch_id = lib.lepton_stop_target(row.key, owner)?;
                    ShortcutStop::Ready { owner, launch_id }
                };
                Some((row.key, stop))
            }).collect::<Vec<_>>()
        }).unwrap_or_default()
    } else { Vec::new() };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let shortcut_stops = Vec::new();
    SteamLibrarySources { favorites, hidden, collections, collection_rev, imported, discovered, shortcut_rows, shortcut_stops,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] dynamic }
}

fn hash_steam_filter(filter: &library_search::LibraryFilterState, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    // Exhaustive destructuring makes new facets a compile error, not a stale hit.
    let library_search::LibraryFilterState { extra, deck_verified_only, deck_playable_or_verified,
        steamos, controller_full, ready_only, install_scope, genre_tag, sort_mode } = filter;
    let library_search::Gap16Facets { categories, language, played } = extra;
    (categories, language, played, deck_verified_only, deck_playable_or_verified, steamos, controller_full, ready_only,
        std::mem::discriminant(install_scope), genre_tag, std::mem::discriminant(sort_mode)).hash(h);
}

#[cfg(test)]
#[test]
fn p0_03_steamos_filter_projects_real_catalog_status_and_resets() {
    use library_search::{LibraryFilterState, LibrarySortMode, SteamOsFilter};
    use std::hash::Hasher;

    let rows = [
        Some(model::OwnedApp { steamos_compat: 2, deck: 1, ..Default::default() }),
        Some(model::OwnedApp { steamos_compat: 0, deck: 3, ..Default::default() }),
        Some(model::OwnedApp { steamos_compat: 1, deck: 3, ..Default::default() }),
        None,
    ];
    let key = |filter: &LibraryFilterState| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        hash_steam_filter(filter, &mut h);
        h.finish()
    };
    let mut filter = LibraryFilterState { sort_mode: LibrarySortMode::Playtime, ..Default::default() };
    let mut keys = std::collections::HashSet::new();
    for (mode, expected) in [
        (SteamOsFilter::Compatible, [true, false, false, false]),
        (SteamOsFilter::CompatibleOrUntested, [true, true, false, true]),
        (SteamOsFilter::All, [true, true, true, true]),
    ] {
        filter.steamos = mode;
        let actual: Vec<_> = rows.iter().map(|row| {
            matches_steam_library_filter(&filter, false, row.as_ref(), false, false)
        }).collect();
        assert_eq!(actual.as_slice(), &expected);
        assert!(keys.insert(key(&filter)), "mode must change the projection key");
        assert_eq!(filter.active_filter_count(), usize::from(mode != SteamOsFilter::All));
    }
    filter.steamos = SteamOsFilter::Compatible;
    filter.deck_verified_only = true;
    assert_eq!(filter.active_filter_count(), 2);
    // Conflicting explicit ratings: both facets are applied independently.
    assert!(!rows.iter().any(|row| {
        matches_steam_library_filter(&filter, false, row.as_ref(), false, false)
    }));
    filter.clear_filters();
    assert_eq!(filter.steamos, SteamOsFilter::All);
    assert!(!filter.deck_verified_only);
    assert_eq!(filter.active_filter_count(), 0);
    assert_eq!(filter.sort_mode, LibrarySortMode::Playtime);
    assert!(rows.iter().all(|row| {
        matches_steam_library_filter(&filter, false, row.as_ref(), false, false)
    }));
    assert!(matches_steam_library_filter(&filter, true, rows[0].as_ref(), false, false));
    assert!(!matches_steam_library_filter(&filter, true, rows[1].as_ref(), false, false));
}

#[cfg(test)]
#[test]
fn steam_projection_rejects_equal_size_news_and_filter_changes() {
    use std::hash::Hasher;
    fn news_key(inputs: &HomeNewsInputs) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        hash_home_news(inputs, &mut h);
        h.finish()
    }
    fn filter_key(filter: &library_search::LibraryFilterState) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        hash_steam_filter(filter, &mut h);
        h.finish()
    }
    let mut news = HomeNewsInputs { enabled: true, loading: true, posts: vec![] };
    let pending = news_key(&news);
    news.loading = false;
    assert_ne!(pending, news_key(&news));
    news.posts.push((1, 0, store::events::GameEvent {
        gid: "1".into(), title: "A".into(), kind: store::events::EventKind::News, time: 1,
        capsule: None, header: None, body: vec![], summary: String::new(), votes_up: 0, comments: 0,
    }));
    let before = news_key(&news);
    news.posts[0].2.title = "B".into();
    assert_ne!(before, news_key(&news));

    let mut filter = library_search::LibraryFilterState::default();
    let base = filter_key(&filter);
    filter.extra.language = Some("en".into());
    let english = filter_key(&filter);
    assert_ne!(base, english);
    filter.extra.language = Some("zh".into());
    assert_ne!(english, filter_key(&filter));
    let chinese = filter_key(&filter);
    filter.sort_mode = library_search::LibrarySortMode::Playtime;
    assert_ne!(chinese, filter_key(&filter));
}

struct SteamLibraryInputs {
    folders: FolderCheck,
    sources: SteamLibrarySources,
    draw_deck_badges: bool,
    steam_filter: library_search::LibraryFilterState,
    explicit_search_sort: Option<library_search::LibrarySortMode>,
    ready_apps: std::collections::BTreeSet<AppId>,
    shortcut_view: super::steam_ui::library::ShortcutView,
    shortcut_revision: u64,
}

fn steam_library_inputs(bp: &mut BigPicture, ui: &Ui, f: &mut Frame) -> SteamLibraryInputs {
    let view_owner=super::identity::viewer(&f.app.state).unwrap_or(0);
    let (view_key, mut view) = load_library_view(bp, ui, view_owner);
    if view.shortcut_login != f.app.state.launch_epoch {
        view.shortcut_login=f.app.state.launch_epoch;view.shortcut_view=Default::default();
    }
    let steam_filter = view.steam_filter.clone();
    let explicit_search_sort = view.retain_search_sort(library_search_sort_scope(bp, f), &bp.library_query);
    let shortcut_view=view.shortcut_view;
    ui.ctx().data_mut(|d| d.insert_temp(view_key, view));
    let draw_deck_badges = f.app.prefs.bp_library_deck_badges || super::settings::gap7_unit(bp, ui.ctx(), f).is_none();
    let folders=check_folders(ui,f.app);
    let sources=steam_library_sources(bp,ui,f);
    let shortcut_revision=shortcut_revision(f,&sources);
    let ready_apps=if steam_filter.ready_only && super::steam_ui::library::uses_steam_facets(bp.steam_library_tab) {
        actual_ready_apps(bp,f,&folders)
    }else{Default::default()};
    SteamLibraryInputs { folders,sources,draw_deck_badges,steam_filter,explicit_search_sort,ready_apps,shortcut_view,shortcut_revision }
}

fn shortcut_revision(f:&Frame,sources:&SteamLibrarySources)->u64 {
    use std::hash::{Hash,Hasher};
    let mut h=std::collections::hash_map::DefaultHasher::new();
    (super::identity::viewer(&f.app.state),f.app.state.launch_epoch,
        sources.imported,sources.discovered.as_ref()).hash(&mut h);
    for row in &sources.shortcut_rows { (row.key,&row.name,&row.custom_cover,row.running).hash(&mut h); }
    sources.shortcut_stops.hash(&mut h);
    h.finish()
}

fn actual_ready_apps(bp:&BigPicture,f:&mut Frame,folders:&FolderCheck)->std::collections::BTreeSet<AppId>{
    use client::family::Availability;
    if !f.app.state.online() || f.app.state.launch_epoch==0 || f.app.demo || f.app.exiting || bp.in_game()
        || f.app.state.playing.is_some() || f.app.state.launching.is_some() {return Default::default();}
    let Some(ready)=folders.all_ready.get() else{return Default::default();};
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.local.incomplete_scans.is_empty(){return Default::default();}
    let rows=folder_rows(f.app);
    let mut row_counts=std::collections::HashMap::new();
    for row in rows{*row_counts.entry((row.app_id,row.library.as_path(),row.install_dir.as_path())).or_insert(0usize)+=1;}
    let mut candidates=Vec::new();
    let mut seen=std::collections::BTreeSet::new();
    for (idx,row) in rows.iter().enumerate() {
        if !ready.contains(&idx) || row.state!=model::InstallState::Installed
            || !detail_catalog_license(&f.app.state,row.app_id)
            || is_soundtrack_app(&f.app.state,&f.app.local,row.app_id) {continue;}
        let Some(selected)=bp.installation(f.app,row.app_id) else{continue;};
        // Unknown/stale selection and duplicate rows are never resolved to a
        // different default volume. Installed remains independent of Ready.
        if selected.library!=row.library || selected.install_dir!=row.install_dir
            || selected.state!=model::InstallState::Installed
            || row_counts.get(&(row.app_id,row.library.as_path(),row.install_dir.as_path()))!=Some(&1) {continue;}
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if bp.slot.volume_for_action(f.app,row.app_id,MainAction::Play).is_err(){continue;}
        let authority=client::family::inspect(&f.app.state,row.app_id);
        let permitted=matches!(&authority.availability,Availability::Available{free_copies,..} if *free_copies>0)
            || matches!(&authority.availability,Availability::NoFamily)
            || (authority.is_owned_by_viewer()&&matches!(&authority.availability,Availability::Excluded));
        if permitted && seen.insert(row.app_id){candidates.push(row.clone());}
    }
    // Re-evaluate actual worker/license/copy readiness before Arc lookup,
    // so changing a worker or family scope cannot reuse a stale Ready grid.
    with_library(f.app,f.actions,|lib,cx|{
        candidates.iter().filter_map(|copy|{
            let action=lib.action_for_copy(cx,copy.app_id,Some(copy));
            (reconcile_detail_download_action(action,cx.state,copy.app_id)==MainAction::Play).then_some(copy.app_id)
        }).collect()
    }).unwrap_or_default()
}

fn hash_library_search_sort(
    mode: Option<library_search::LibrarySortMode>,
    login: u64,
    h: &mut impl std::hash::Hasher,
) {
    use std::hash::Hash;
    (login, mode.as_ref().map(std::mem::discriminant)).hash(h);
}

fn steam_library_fingerprint(bp: &BigPicture, f: &Frame, inputs: &SteamLibraryInputs, collect_languages: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (steam_source_fingerprint(f.app, &inputs.folders), bp.library_cache_rev, bp.in_game(),
        bp.steam_library_tab, &bp.steam_library_collection, bp.library_search_open, &bp.library_query,
        inputs.draw_deck_badges, collect_languages).hash(&mut h);
    hash_steam_filter(&inputs.steam_filter, &mut h);
    hash_library_search_sort(inputs.explicit_search_sort, f.app.state.launch_epoch, &mut h);
    (&inputs.ready_apps,inputs.shortcut_view,inputs.shortcut_revision).hash(&mut h);
    let sources = &inputs.sources;
    (sources.collection_rev, &sources.favorites, &sources.hidden, &sources.collections,
        sources.imported, sources.discovered.as_ref()).hash(&mut h);
    for row in &sources.shortcut_rows { (row.key, &row.name, &row.custom_cover).hash(&mut h); }
    sources.shortcut_stops.hash(&mut h);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] {
        (client::collections::local::revision(), bp.local_groups.revision(),
            f.app.local.installations.len()).hash(&mut h);
        for (account, dc) in &sources.dynamic { (account, &dc.id, &dc.name, &dc.games).hash(&mut h); }
    }
    for row in &f.app.state.achievements { row.hash(&mut h); }
    client::family::state_fingerprint(&f.app.state).hash(&mut h);
    super::identity::viewer(&f.app.state).hash(&mut h);
    // The projected FilterScope carries these two generations; never
    // reuse an Arc from a retired visit. Drawer repaint alone changes neither.
    bp.page_since.to_bits().hash(&mut h);
    bp.page_focus_epoch.hash(&mut h);
    f.app.exiting.hash(&mut h);
    h.finish()
}

pub(crate) fn cached_library_model(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, collect_languages: bool)
    -> std::sync::Arc<super::steam_ui::library::LibraryModel> {
    let inputs = steam_library_inputs(bp, ui, f);
    let fp = steam_library_fingerprint(bp, f, &inputs, collect_languages);
    let key = Id::unique(("steam-library-model", bp.in_game(), collect_languages));
    if let Some(model) = ui.ctx().data(|d| d.get_temp::<LibraryModelCache>(key)).and_then(|c| c.matching(fp)) {
        return model;
    }
    let model = std::sync::Arc::new(build_steam_library_projection(bp, ui, f, collect_languages, inputs));
    ui.ctx().data_mut(|d| d.insert_temp(key, LibraryModelCache { fingerprint: fp, model: model.clone() }));
    model
}

// The Filter/Sort overlay owns its return type; do not deep-clone a cached grid
// to satisfy that API. The normal (per-frame) Steam draw uses the Arc above.
pub(crate) fn build_library_model_impl(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, collect_languages: bool)
    -> super::steam_ui::library::LibraryModel {
    let inputs = steam_library_inputs(bp, ui, f);
    build_steam_library_projection(bp, ui, f, collect_languages, inputs)
}

fn project_collection_cards(
    cards:&mut Vec<super::steam_ui::library::LibraryCollectionCard>,
    memberships:&std::collections::HashMap<super::steam_ui::library::CollectionKey,std::collections::BTreeSet<AppId>>,
    eligible:&std::collections::BTreeSet<AppId>,
) {
    cards.retain_mut(|card| {
        let Some(members)=memberships.get(&card.key) else { return false; };
        let matching:Vec<_>=members.intersection(eligible).copied().collect();
        card.count=matching.len();
        card.collage_apps=matching.into_iter().take(4).collect();
        card.count>0
    });
}

#[cfg(test)]
#[test]
fn w12_collection_root_filters_count_collage_and_membership() {
    use super::steam_ui::library::{CollectionIndex,CollectionKey};
    let mut idx=CollectionIndex::default();
    let a=CollectionKey::LocalGroup{owner:41,id:1};
    let b=CollectionKey::LocalGroup{owner:41,id:2};
    idx.insert(a.clone(),"A".into(),[1,2,3,4,5].into_iter().collect(),true);
    idx.insert(b,"B".into(),[100].into_iter().collect(),true);
    project_collection_cards(&mut idx.cards,&idx.members,&[2,3,5,999].into_iter().collect());
    assert_eq!(idx.cards.len(),1);
    assert_eq!(idx.cards[0].count,3);
    assert_eq!(idx.cards[0].collage_apps,vec![2,3,5]);
    assert_eq!(idx.members[&a].len(),5);
}

fn library_filter_scope(bp:&BigPicture,f:&Frame)->Option<super::steam_ui::library::FilterScope> {
    if bp.page()!=Page::Tab(Tab::Library) || f.app.exiting { return None; }
    let owner=super::identity::viewer(&f.app.state)?;
    Some(super::steam_ui::library::FilterScope{owner,visit:bp.page_since.to_bits(),epoch:bp.page_focus_epoch})
}

fn library_search_sort_scope(bp: &BigPicture, f: &Frame) -> Option<LibrarySearchSortScope> {
    Some(LibrarySearchSortScope {
        visit: library_filter_scope(bp, f)?,
        login: f.app.state.launch_epoch,
    })
}

pub(super) fn library_import_scope(bp: &BigPicture, ui: &Ui, f: &Frame)
    -> Option<super::shortcuts::LibraryImportScope>
{
    use super::steam_ui::library::LibraryTab;
    let login = f.app.state.launch_epoch;
    if f.app.demo || bp.in_game() || !bp.is_steam_skin() || login == 0
        || bp.steam_library_tab != LibraryTab::NonSteam || bp.steam_library_collection.is_some()
    {
        return None;
    }
    Some(super::shortcuts::LibraryImportScope {
        parent: library_filter_scope(bp, f)?,
        login,
        viewport: ui.ctx().viewport_id(),
    })
}

// The provider admits only the active account's authorized static rows.
// Empty membership is valid: the owner's source key, not a member, owns the drill-in.
fn insert_authorized_static_collections(
    index: &mut super::steam_ui::library::CollectionIndex,
    owner: model::SteamId,
    rows: Vec<(String, String, std::collections::BTreeSet<AppId>, bool)>,
    hidden: &std::collections::BTreeSet<AppId>,
) {
    use super::steam_ui::library::CollectionKey;
    if owner == 0 { return; }
    for (id, name, mut members, confirmed) in rows {
        if id.trim().is_empty() { continue; }
        members.retain(|app| !hidden.contains(app));
        let key = if confirmed {
            CollectionKey::AccountStatic { owner, id }
        } else {
            CollectionKey::LocalStaticSnapshot { owner, id }
        };
        index.insert(key, name, members, false);
    }
}

#[test]
fn authorized_static_empty_cards_keep_exact_source_and_obey_filter() {
    use super::steam_ui::library::{CollectionIndex, CollectionKey};
    let key = CollectionKey::AccountStatic { owner: 41, id: "uc-1".into() };
    let local = CollectionKey::LocalStaticSnapshot { owner: 41, id: "1".into() };
    let selected = Some((key.clone(), "Before removal".into()));
    let mut current = CollectionIndex::default();
    insert_authorized_static_collections(
        &mut current,
        41,
        vec![
            ("uc-1".into(), "Same name".into(), Default::default(), true),
            ("1".into(), "Same name".into(), [42].into_iter().collect(), false),
        ],
        &[42].into_iter().collect(),
    );
    assert_eq!(current.cards.len(), 2);
    assert!(current.members[&key].is_empty());
    assert!(current.members[&local].is_empty());
    assert_eq!(current.resolve(selected.as_ref(), 41), Some((key, "Same name".into())));
    assert!(current.resolve(selected.as_ref(), 42).is_none());
    project_collection_cards(&mut current.cards, &current.members, &[42].into_iter().collect());
    assert!(current.cards.is_empty());
    let removed = CollectionIndex::default();
    assert!(removed.resolve(selected.as_ref(), 41).is_none());
}

fn build_steam_library_projection(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, collect_languages: bool, inputs: SteamLibraryInputs)
    -> super::steam_ui::library::LibraryModel {
    use super::steam_ui::library::{
        CollectionIndex, CollectionKey, DeckFilter, LibraryCapsuleItem, LibraryModel,
        LibraryShortcutItem, LibraryTab, LibraryTabCounts,
    };
    use std::collections::{BTreeSet, HashMap};

    let owner = f.app.state.steam_id;
    let SteamLibraryInputs { folders, draw_deck_badges, steam_filter, explicit_search_sort, sources,ready_apps,shortcut_view,shortcut_revision } = inputs;
    let installed_map = folders.ready.get();
    let SteamLibrarySources { favorites, hidden, collections: steam_collections, imported,
        discovered, shortcut_rows, shortcut_stops, #[cfg(all(target_os = "linux", target_arch = "aarch64"))] dynamic,
        collection_rev: _ } = sources;
    let mut collection_index = CollectionIndex::default();
    insert_authorized_static_collections(&mut collection_index, owner, steam_collections, &hidden);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && owner != 0 {
        let mut local_sets: Vec<(String, BTreeSet<AppId>)> = Vec::new();
        bp.local_groups.append(owner, &mut local_sets);
        let mut sets_by_id: HashMap<u64, BTreeSet<AppId>> = HashMap::new();
        for (raw_key, set) in local_sets {
            if let Some(id_str) = raw_key.rsplit('/').next()
                && let Ok(gid) = id_str.parse::<u64>()
            { sets_by_id.insert(gid, set); }
        }
        for (id, name, _, _) in bp.local_groups.local_collection_entries(owner, 0) {
            let set = sets_by_id.remove(&id).unwrap_or_default().into_iter().filter(|app| !hidden.contains(app)).collect();
            collection_index.insert(CollectionKey::LocalGroup { owner, id }, name, set, true);
        }

        for (account, dc) in dynamic {
            // ID-less legacy records still appear as inert gear memberships and in the archive;
            // never route two such records to a single detail by display name.
            if dc.id.trim().is_empty() { continue; }
            let members = dc.games.into_iter().filter(|id| !hidden.contains(id)).collect();
            let key = if account { CollectionKey::AccountDynamic { owner, id: dc.id } }
                      else { CollectionKey::DeviceDynamic { owner, id: dc.id } };
            collection_index.insert(key, dc.name, members, false);
        }
    }
    let drilled = collection_index.resolve(bp.steam_library_collection.as_ref(), owner);
    bp.steam_library_collection = drilled.clone(); // clear removed rows/account switches; refresh renamed titles
    let CollectionIndex { cards: mut collections, members: collection_members } = collection_index;

    // Shortcuts & non-Steam count (run before borrowing `f.app.state` for `entries`).
    let remote_apps = super::remote_play::remote_play_active_apps();
    let active_tab = if bp.steam_library_tab == LibraryTab::RemotePlay && remote_apps.is_empty() {
        bp.steam_library_tab = LibraryTab::AllGames;
        LibraryTab::AllGames
    } else {
        bp.steam_library_tab
    };
    let mut shortcuts = Vec::new();
    let non_steam_count = imported.unwrap_or(0) + discovered.len();
    if imported.is_some() && active_tab == LibraryTab::NonSteam {
        let rows = shortcut_rows;
        shortcuts = rows.into_iter().enumerate().map(|(index,row)| LibraryShortcutItem {
            index, owner: super::identity::viewer(&f.app.state).unwrap_or(0), needs_import: false,
            import_source: None, focus_id: row.key, name: row.name,
            stop: shortcut_stops.iter().find_map(|&(key, stop)| (key == row.key).then_some(stop)),
            has_custom_cover: row.custom_cover.is_some(), cover_path: row.custom_cover,
        }).collect();
        let query = library_search::Query::new(&bp.library_query);
        let owner = super::identity::viewer(&f.app.state).unwrap_or(0);
        shortcuts.extend(discovered.iter().enumerate()
            .filter(|(_, row)| query.matches(&row.name))
            .map(|(index, row)| LibraryShortcutItem {
                index, owner, needs_import: true, import_source: Some(row.key),
                focus_id: super::shortcuts::ImportOrigin::Card(row.key).opener(owner),
                name: row.name.clone(), has_custom_cover: false, cover_path: None, stop: None,
            }));
    }

    if active_tab==LibraryTab::NonSteam{shortcut_view.project(&mut shortcuts);}

    // Only use the music directory as an offline type hint. An unrelated
    // leftover copy cannot reclassify an app whose current PICS type is known.
    let mut local_music: std::collections::HashSet<_> = f.app.local.games.iter()
        .filter(|g| local::is_soundtrack(g)).map(|g| g.app_id).collect();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    local_music.extend(f.app.local.installations.iter().filter(|g| local::is_soundtrack(g)).map(|g| g.app_id));
    let entries = crate::builtin::entries(&f.app.state, &f.app.local);
    let history: HashMap<_, _> = match f.app.state.player_games.get(&owner) {
        Some(Ok(list)) => list.iter().map(|g| (g.app_id, g)).collect(),
        _ => HashMap::new(),
    };
    let owns_history = crate::offline_ui::owns_local_history(&f.app.state, &f.app.local.accounts);
    let prefer_han = i18n::language() == i18n::Lang::SimplifiedChinese;
    let query = library_search::Query::new(&bp.library_query);
    // The same eligible title/alias snapshot feeds membership and relevance.
    let aliases = (!query.is_empty() && !f.app.demo)
        .then(|| super::search_rank::library_copy_aliases(&f.app.state, &f.app.local));

    // Counts, top genre tags, and active tab items.
    let mut counts = LibraryTabCounts {
        collections: collections.len(),
        non_steam: non_steam_count,
        ..Default::default()
    };
    let mut genre_counts: HashMap<String, usize> = HashMap::new();

    // Aggregate current friend presence once per view, not once per library row.
    let mut friends_by_app = HashMap::<AppId,u32>::new();
    let online = f.app.state.phase == client::state::Phase::LoggedIn;
    if online {
        for (id, relation) in &f.app.state.friends {
            if *relation == model::Relationship::Friend
                && let Some(app) = f.app.state.personas.get(id).and_then(|p| p.game_app_id) {
                *friends_by_app.entry(app).or_default() += 1;
            }
        }
    }
    let mut languages = BTreeSet::new();
    let mut raw_games = Vec::new();
    let collection_root = active_tab==LibraryTab::Collections && drilled.is_none();
    let filtered_collection_root=collection_root && (steam_filter.active_filter_count()>0 || !query.is_empty());
    let mut eligible_collection_members=BTreeSet::new();

    for e in &entries {
        if hidden.contains(&e.app_id) {
            continue;
        }
        let kind = e.owned.map(|o| o.kind.as_str()).filter(|k| !k.is_empty());
        let soundtrack = kind.map_or_else(|| local_music.contains(&e.app_id), local::is_music_kind);
        let game = !soundtrack && game_kind(kind);
        let valid = installed_map
            .and_then(|rows| rows.get(&e.app_id))
            .and_then(|&i| folder_rows(f.app).get(i));
        let local_copy = valid.or(e.installed);
        let game_installed = installed_game(valid.is_some(), soundtrack);
        let soundtrack_installed = soundtrack && valid.is_some();
        let installed_local = game_installed || soundtrack_installed;

        if soundtrack {
            counts.soundtracks += 1;
        } else if game {
            counts.all_games += 1;
            if game_installed {
                counts.installed += 1;
            }
            if favorites.contains(&e.app_id) {
                counts.favorites += 1;
            }
            if e.owned.is_some_and(is_steamos_compatible_app) {
                counts.great_on_deck += 1;
            }
            if remote_apps.contains(&e.app_id) {
                counts.remote_play += 1;
            }
            if let Some(o) = e.owned {
                if collect_languages && active_tab.has_gap16_filter_sheet() {
                    languages.extend(o.supported_languages.iter().map(String::as_str).filter(|s| !s.trim().is_empty()));
                }
                for &gid in &o.genres {
                    if let Some(label) = steam_genre_name(gid) {
                        *genre_counts.entry(label.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }

        // Determine tab membership.
        let in_tab = match active_tab {
            LibraryTab::GreatOnDeck => {
                game && e.owned.is_some_and(is_steamos_compatible_app)
            }
            LibraryTab::AllGames => game,
            LibraryTab::Installed => game && game_installed,
            LibraryTab::Favorites => game && favorites.contains(&e.app_id),
            LibraryTab::RemotePlay => game && remote_apps.contains(&e.app_id),
            LibraryTab::Collections => drilled.as_ref().and_then(|(key, _)| collection_members.get(key))
                .is_some_and(|members| members.contains(&e.app_id)),
            LibraryTab::NonSteam => false,
            LibraryTab::Soundtracks => soundtrack,
        };
        if !in_tab && !filtered_collection_root { continue; }
        if !steam_filter.allows_ready(ready_apps.contains(&e.app_id)) {continue;}

        if !matches_steam_library_filter(
            &steam_filter,
            active_tab == LibraryTab::GreatOnDeck,
            e.owned,
            installed_local,
            false,
        ) {
            continue;
        }

        let account = history.get(&e.app_id);
        let local_name = local_copy.map_or("", |g| g.name.as_str());
        let history_name = account.map_or("", |g| g.name.as_str());
        let Some(title) = steam_library_query_title(
            e.app_id,
            &[e.name, local_name, history_name],
            aliases.as_ref().and_then(|a| a.get(&e.app_id)).map(Vec::as_slice),
            &query,
            prefer_han,
        ) else { continue; };
        let played = crate::offline_ui::indexed_play_history(
            &f.app.state,
            e.app_id,
            local_copy.filter(|_| owns_history),
            account.copied(),
        );
        if !steam_filter.extra.history_matches(played.minutes, played.last, played.never) { continue; }
        if filtered_collection_root && game { eligible_collection_members.insert(e.app_id); }
        if !in_tab { continue; }
        let minutes = played.minutes.unwrap_or(0).min(u64::from(u32::MAX)) as u32;
        let size_bytes = valid.map_or(0, |g| g.size_on_disk);
        let deck = e.owned.map_or(0, |o| o.deck);
        let update_pending = matches!(
            local_copy.map(|g| g.state),
            Some(model::InstallState::UpdateRequired)
        );
        raw_games.push(LibrarySortRow {
            meta: e.owned.map(|o| o.library_sort).unwrap_or_default(),
            friends: online.then(|| friends_by_app.get(&e.app_id).copied().unwrap_or(0)),
            achievements: f.app.state.achievements.get(&e.app_id).copied(),
            item: LibraryCapsuleItem {
                app_id: e.app_id,
                focus_id: Id::unique(("bp-lib", e.app_id)),
                title,
                installed: installed_local,
                update_pending,
                running: f.app.state.playing == Some(e.app_id),
                soundtrack,
                last_played_unix: played.last,
                never_played: played.never,
                full_controller: game && e.owned.is_some_and(|o| o.categories.contains(&28)),
                deck_badge: if soundtrack || !draw_deck_badges {
                    super::steam_ui::library::CapsuleDeckBadge::None
                } else {
                    steam_capsule_deck_badge(deck)
                },
            },
            playtime_mins: minutes,
            size_bytes,
        });
    }

    if filtered_collection_root {
        project_collection_cards(&mut collections,&collection_members,&eligible_collection_members);
        counts.collections=collections.len();
    }
    let sort_mode = super::steam_ui::library::effective_sort(steam_filter.sort_mode);
    let raw_query: &str = if query.is_empty() { "" } else { &bp.library_query };
    order_steam_library_rows(&mut raw_games, raw_query, sort_mode, explicit_search_sort, aliases.as_ref());
    let games: Vec<LibraryCapsuleItem> = raw_games.into_iter().map(|r| r.item).collect();

    let mut tag_list: Vec<(String, usize)> = genre_counts.into_iter().collect();
    tag_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut available_tags: Vec<String> = tag_list.into_iter().take(16).map(|(g, _)| g).collect();
    let mut available_languages: Vec<String> = languages.into_iter().map(str::to_owned).collect();
    super::steam_ui::library::retain_selected_facet(&mut available_tags, steam_filter.genre_tag.as_deref());
    super::steam_ui::library::retain_selected_facet(&mut available_languages, steam_filter.extra.language.as_deref());

    let deck_filter = if steam_filter.deck_verified_only {
        DeckFilter::Verified
    } else if steam_filter.deck_playable_or_verified {
        DeckFilter::PlayableOrVerified
    } else {
        DeckFilter::Any
    };

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let can_manage_local_collections = !f.app.demo && owner != 0;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let can_manage_local_collections = false;

    LibraryModel {
        filter_scope:library_filter_scope(bp,f),
        ready_only:steam_filter.ready_only,shortcut_view,shortcut_revision,
        import_scope: library_import_scope(bp, ui, f),
        active_tab,
        counts,
        sort_mode,
        explicit_search_sort,
        active_filter_count: if active_tab==LibraryTab::NonSteam{shortcut_view.active_count()}else{steam_filter.active_filter_count()},
        search_open: bp.library_search_open,
        search_query: bp.library_query.clone(),
        deck_filter,
        steamos_filter: steam_filter.steamos,
        controller_full_only: steam_filter.controller_full,
        install_scope: steam_filter.install_scope,
        selected_tag: steam_filter.genre_tag,
        gap16_facets: steam_filter.extra,
        gap16_languages: available_languages,
        available_tags,
        drilled_collection: drilled,
        games,
        collections,
        shortcuts,
        can_manage_local_collections,
        remote_play_notice: (active_tab == LibraryTab::RemotePlay)
            .then(super::remote_play::filter_notice_text),
        offline_library_empty: !f.app.state.online() && f.app.state.apps.is_none()
            && active_tab != LibraryTab::Installed && active_tab != LibraryTab::NonSteam,
        loading_library: f.app.state.online() && f.app.state.apps.is_none()
            && active_tab != LibraryTab::Installed
            && active_tab != LibraryTab::NonSteam,
    }
}

#[derive(Clone)]
struct CollectionReturn {
    visit: u64,
    key: super::steam_ui::library::CollectionKey,
    opener: Id,
    scroll: super::focus::Scroller,
}

fn collection_return_slot(bp: &BigPicture) -> Id {
    Id::unique(("bp-library-collection-return", bp.in_game()))
}

fn remember_collection_return(bp: &mut BigPicture, ctx: &egui::Context, key: &super::steam_ui::library::CollectionKey) {
    let slot = collection_return_slot(bp);
    let saved = bp.focus.current.map(|opener| CollectionReturn {
        visit: bp.page_focus_epoch, key: key.clone(), opener, scroll: *bp.scroller("page"),
    });
    ctx.data_mut(|data| {
        data.remove::<CollectionReturn>(slot);
        if let Some(saved) = saved { data.insert_temp(slot, saved); }
    });
}

// Both B (which removes the shared page scroller) and the breadcrumb reach this
// parent paint. The opener is the actual registered input ID, not a name/index.
fn restore_collection_return(
    bp: &mut BigPicture, ctx: &egui::Context, owner: model::SteamId,
    parent_interactive: bool, cards: &[super::steam_ui::library::LibraryCollectionCard],
) -> Option<Option<Id>> {
    if !parent_interactive { return None; }
    let slot = collection_return_slot(bp);
    let saved = ctx.data_mut(|d| {
        let saved = d.get_temp::<CollectionReturn>(slot)?;
        d.remove::<CollectionReturn>(slot);
        Some(saved)
    })?;
    if saved.visit != bp.page_focus_epoch { return None; }
    let valid = saved.key.owner() == owner && cards.iter().any(|card| card.key == saved.key);
    *bp.scroller("page") = if valid { saved.scroll } else { Default::default() };
    bp.focus.current = valid.then_some(saved.opener);
    bp.focus.by_pointer = false;
    bp.focus.moved = false;
    Some(bp.focus.current)
}

fn reveal_returned_collection(
    scroll: &mut super::focus::Scroller,
    rect: Rect,
    viewport: Rect,
) {
    if viewport.is_positive() && rect.is_positive() && !rect.intersect(viewport).is_positive() {
        let top = rect.top() - viewport.top() + scroll.pos;
        scroll.reveal(top, top + rect.height(), viewport.height(), 0.0);
    }
}

#[test]
fn collection_return_reveals_moved_card_without_changing_visible_scroll() {
    let viewport = Rect::from_min_max(pos2(0.0, 100.0), pos2(700.0, 500.0));
    let mut scroll = super::focus::Scroller::default();
    scroll.pos = 412.0;
    scroll.target = 435.0;

    let unchanged = Rect::from_min_max(pos2(20.0, 285.0), pos2(160.0, 390.0));
    reveal_returned_collection(&mut scroll, unchanged, viewport);
    assert_eq!((scroll.pos, scroll.target), (412.0, 435.0));

    let reordered = Rect::from_min_max(pos2(20.0, 570.0), pos2(160.0, 670.0));
    reveal_returned_collection(&mut scroll, reordered, viewport);
    assert_eq!((scroll.pos, scroll.target), (412.0, 582.0));
}

#[test]
fn collection_return_restores_exact_card_and_scroll_once() {
    use super::steam_ui::library::{CollectionKey, LibraryCollectionCard};
    let ctx = egui::Context::default();
    let mut bp = BigPicture::default();
    let key = |owner, id: &str| CollectionKey::AccountStatic { owner, id: id.into() };
    let card = |key| LibraryCollectionCard { key, name: "renamed".into(), count: 0,
        read_only_steam: true, collage_apps: vec![] };
    let first = key(7, "first");
    let source = key(7, "second");
    let other = key(8, "second");
    let opener = Id::new("actual non-first widget");
    for (owner, present, expect_restore) in [(7, true, true), (7, false, false), (8, true, false)] {
        let cards = vec![card(first.clone()), card(if present { source.clone() } else { other.clone() })];
        bp.focus.current = Some(opener);
        bp.scroller("page").pos = 412.0;
        bp.scroller("page").target = 435.0;
        remember_collection_return(&mut bp, &ctx, &source);
        bp.focus.current = None;
        *bp.scroller("page") = Default::default();
        assert_eq!(restore_collection_return(&mut bp, &ctx, owner, false, &cards), None);
        assert_eq!(restore_collection_return(&mut bp, &ctx, owner, true, &cards), Some(expect_restore.then_some(opener)));
        assert_eq!(bp.focus.current, expect_restore.then_some(opener));
        let s = bp.scroller("page");
        assert_eq!((s.pos, s.target), if expect_restore { (412.0, 435.0) } else { (0.0, 0.0) });
        assert_eq!(restore_collection_return(&mut bp, &ctx, owner, true, &cards), None);
    }
    bp.focus.current = Some(opener);
    remember_collection_return(&mut bp, &ctx, &source);
    bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
    bp.focus.current = None;
    assert_eq!(restore_collection_return(&mut bp, &ctx, 7, true, &[card(source)]), None);
    assert_eq!(bp.focus.current, None);
}

pub(crate) fn apply_library_action(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    action: super::steam_ui::library::LibraryAction,
) {
    use super::steam_ui::library::{DeckFilter, LibraryAction};
    let nonsteam=bp.steam_library_tab==super::steam_ui::library::LibraryTab::NonSteam;
    let action=match action {
        LibraryAction::ScopedFilter{scope,change}=>{
            if library_filter_scope(bp,f)!=Some(scope){return;}
            *change
        }
        // Whole drafts must carry their actual opener's scope, not merely
        // be sent while some other account/visit happens to have a Library.
        LibraryAction::ApplyFilters(_) | LibraryAction::SetShortcutView{..} => return,
        other=>other,
    };
    if nonsteam && matches!(&action,LibraryAction::SetSort(_)|LibraryAction::SetSteamOsFilter(_)
        |LibraryAction::ToggleDeckFilter(_)|LibraryAction::ToggleCategory(_)|LibraryAction::SetFacetLanguage(_)
        |LibraryAction::SetPlayed(_)|LibraryAction::ToggleControllerFull|LibraryAction::ToggleReady|LibraryAction::SetInstallScope(_)
        |LibraryAction::ToggleTag(_)|LibraryAction::ClearFilters|LibraryAction::ApplyFilters(_)){return;}
    if !nonsteam && matches!(&action,LibraryAction::SetShortcutView{..}){return;}
    if matches!(&action,LibraryAction::SetSort(_)|LibraryAction::SetSteamOsFilter(_)
        |LibraryAction::ToggleDeckFilter(_)|LibraryAction::ToggleCategory(_)|LibraryAction::SetFacetLanguage(_)
        |LibraryAction::SetPlayed(_)|LibraryAction::ToggleControllerFull|LibraryAction::ToggleReady|LibraryAction::SetInstallScope(_)
        |LibraryAction::ToggleTag(_)|LibraryAction::ClearFilters|LibraryAction::ApplyFilters(_)|LibraryAction::SetShortcutView{..})
        && library_filter_scope(bp,f).is_none(){return;}
    let owner = super::identity::viewer(&f.app.state).unwrap_or(0);
    let (view_key, mut view) = load_library_view(bp, ui, owner);
    if view.shortcut_login!=f.app.state.launch_epoch{view.shortcut_login=f.app.state.launch_epoch;view.shortcut_view=Default::default();}
    let mut dirty_view = false;

    match action {
        LibraryAction::SelectTab(tab) => {
            if bp.steam_library_tab != tab || bp.steam_library_collection.is_some() {
                let slot = collection_return_slot(bp);
                ui.ctx().data_mut(|d| d.remove::<CollectionReturn>(slot));
                bp.steam_library_tab = tab;
                bp.steam_library_collection = None;
                let sc = bp.scroller("page");
                sc.pos = 0.0;
                sc.target = 0.0;
                bp.focus.current = Some(tab.id());
                super::nav_sound::play_with_policy(
                    super::nav_sound::Cue::TabSwitch,
                    bp.nav_sound_policy(f.app),
                );
            }
        }
        LibraryAction::GameOptions(id) => bp.open_game_gear_menu(id, f.now),
        LibraryAction::OpenGame(id) => {
            bp.steam_detail_tab = super::steam_ui::detail::DetailTab::Activity;
            bp.open(Page::Game(id), f.now);
        }
        LibraryAction::OpenCollection(key, name) => {
            if key.owner() != owner || super::identity::viewer(&f.app.state) != Some(owner) {
                return;
            }
            remember_collection_return(bp, ui.ctx(), &key);
            bp.steam_library_collection = Some((key, name));
            let sc = bp.scroller("page");
            sc.pos = 0.0;
            sc.target = 0.0;
            bp.focus.current = None;
        }
        LibraryAction::ExitCollection => {
            bp.steam_library_collection = None;
            let sc = bp.scroller("page");
            sc.pos = 0.0;
            sc.target = 0.0;
            bp.focus.current = None;
        }
        LibraryAction::OpenLocalCollectionsManager => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !f.app.demo && owner != 0 {
                bp.open(Page::DeviceCollections(owner, None), f.now);
            }
        }
        LibraryAction::OpenShortcut { owner, key } => {
            super::shortcuts::open_shortcut_detail(bp, ui, f, owner, key);
        }
        LibraryAction::StopShortcut { key, owner, launch_id } => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            super::shortcuts::stop_lepton(bp, ui, f, key, owner, launch_id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let _ = (key, owner, launch_id);
        }
        LibraryAction::SetShortcutCover { owner, key } => {
            if let Some(row) = super::shortcuts::scoped_shortcut_row(f, owner, key) {
                super::shortcuts::open_cover_browser(bp, ui, f, &row);
            }
        }
        LibraryAction::ClearShortcutCover { owner, key } => {
            if super::shortcuts::scoped_shortcut_row(f, owner, key).is_some() {
                super::shortcuts::clear_shortcut_cover(bp, ui, f, key);
            }
        }
        LibraryAction::OpenImportShortcuts(ticket) => {
            if library_import_scope(bp, ui, f) != Some(ticket.scope) || bp.shortcut_picker.is_some() {
                return;
            }
            let current = cached_library_model(bp, ui, f, false);
            if !ticket.is_current(current.import_scope, current.shortcut_revision, &current.shortcuts) {
                return;
            }
            if !super::shortcuts::open_library_picker(bp, ui, f, ticket) {
                // Same-count replacement can predate the display TTL. Let the
                // next paint observe the current list instead of retargeting.
                invalidate_import_discovery(ui.ctx());
            }
            ui.ctx().request_repaint();
        }
        LibraryAction::ToggleFilterDrawer => {
            let Some(scope)=library_filter_scope(bp,f) else{return;};
            bp.toggle_library_filter_drawer(f.now);
            if let Some(drawer)=bp.library_filter_drawer.as_mut(){drawer.bind_scope(scope);}
        }
        LibraryAction::OpenSort | LibraryAction::LibraryOptions => {
            if bp.page() == Page::Tab(Tab::Library) && bp.should_route_start_to_page(&bp.page()) && !bp.library_search_open {
                use super::steam_ui::library::LibraryFilterDrawerState;
                let Some(scope)=library_filter_scope(bp,f) else{return;};
                let mut drawer=if matches!(action, LibraryAction::OpenSort) {
                    LibraryFilterDrawerState::sort_menu(f.now)
                } else { LibraryFilterDrawerState::options_menu(f.now) };
                drawer.bind_scope(scope);
                bp.library_filter_drawer=Some(drawer);
                bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenModal);
            }
        }
        LibraryAction::OpenSearch => {
            bp.focus.pause_frame();
            bp.library_search_open = true;
            bp.osk.reset_focus();
        }
        LibraryAction::CloseSearch => {
            bp.library_search_open = false;
            bp.library_query.clear();
            view.explicit_search_sort = None;
            dirty_view = true;
            bp.osk.reset_focus();
            bp.focus.current = None;
        }
        LibraryAction::UpdateSearchQuery(q) => {
            if bp.library_query != q {
                view.explicit_search_sort = None;
                dirty_view = true;
                bp.library_query = q;
            }
        }
        LibraryAction::SetShortcutView{expected,revision,next}=>{
            if !nonsteam || view.shortcut_view!=expected {return;}
            let current=cached_library_model(bp,ui,f,false);
            if current.shortcut_revision!=revision || current.shortcut_view!=expected {return;}
            view.shortcut_view=next;dirty_view=true;
        }
        LibraryAction::ToggleReady=>{view.steam_filter.ready_only=!view.steam_filter.ready_only;dirty_view=true;}
        LibraryAction::SetSort(mode) => {
            let Some(scope) = library_search_sort_scope(bp, f) else { return; };
            if !bp.library_search_open && view.set_sort(mode, scope, &bp.library_query) {
                sync_bp_sort_from_steam(bp, mode);
                dirty_view = true;
            }
        }
        LibraryAction::SetSteamOsFilter(mode) => {
            if view.steam_filter.steamos != mode {
                view.steam_filter.steamos = mode;
                dirty_view = true;
            }
        }
        LibraryAction::ToggleDeckFilter(df) => {
            match df {
                DeckFilter::Any => {
                    view.steam_filter.deck_verified_only = false;
                    view.steam_filter.deck_playable_or_verified = false;
                }
                DeckFilter::Verified => {
                    let next = !view.steam_filter.deck_verified_only;
                    view.steam_filter.deck_verified_only = next;
                    if next {
                        view.steam_filter.deck_playable_or_verified = false;
                    }
                }
                DeckFilter::PlayableOrVerified => {
                    let next = !view.steam_filter.deck_playable_or_verified;
                    view.steam_filter.deck_playable_or_verified = next;
                    if next {
                        view.steam_filter.deck_verified_only = false;
                    }
                }
            }
            dirty_view = true;
        }
        LibraryAction::ToggleCategory(id) => {
            view.steam_filter.extra.toggle_category(id); dirty_view = true;
        }
        LibraryAction::SetFacetLanguage(value) => {
            view.steam_filter.extra.language = value; dirty_view = true;
        }
        LibraryAction::SetPlayed(value) => {
            view.steam_filter.extra.played = value; dirty_view = true;
        }
        LibraryAction::ToggleControllerFull => {
            view.steam_filter.controller_full = !view.steam_filter.controller_full;
            dirty_view = true;
        }
        LibraryAction::SetInstallScope(scope) => {
            view.steam_filter.install_scope = scope;
            dirty_view = true;
        }
        LibraryAction::ToggleTag(tag) => {
            view.steam_filter.genre_tag = tag;
            dirty_view = true;
        }
        LibraryAction::ApplyFilters(draft) => {
            // The W16 drawer commits one exact scoped snapshot. No per-field
            // intermediate projection, duplicate dispatch, or partial save.
            view.steam_filter.deck_verified_only = draft.deck_filter == DeckFilter::Verified;
            view.steam_filter.deck_playable_or_verified = draft.deck_filter == DeckFilter::PlayableOrVerified;
            view.steam_filter.steamos = draft.steamos_filter;
            view.steam_filter.controller_full = draft.controller_full_only;
            view.steam_filter.ready_only=draft.ready_only;
            view.steam_filter.install_scope = draft.install_scope;
            view.steam_filter.genre_tag = draft.selected_tag;
            view.steam_filter.extra = draft.gap16_facets;
            dirty_view = true;
        }
        LibraryAction::ClearFilters => {
            view.steam_filter.clear_filters();
            dirty_view = true;
        }
        LibraryAction::ScopedFilter{..}=>return,
    }

    if dirty_view {
        ui.ctx().data_mut(|d| d.insert_temp(view_key, view));
    }
    ui.ctx().request_repaint();
}

fn library_tab(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    if bp.shortcut_picker.is_some() {
        return super::shortcuts::picker(bp, ui, f, top);
    }
    if bp.is_steam_skin() {
        let parent_interactive = ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
            && ui.is_rect_visible(f.view) && !bp.osk_open() && bp.library_filter_drawer.is_none();
        let import_return = super::shortcuts::take_library_import_return(bp, ui, f, parent_interactive);
        if let Some(saved) = &import_return {
            bp.library_query.clone_from(&saved.query);
            bp.library_search_open = false;
            *bp.scroller("page") = saved.scroll;
            invalidate_import_discovery(ui.ctx());
        }
        let model = cached_library_model(bp, ui, f, false);
        let import_transition = super::shortcuts::library_import_transition(ui.ctx());
        if import_transition {
            bp.focus.pause_frame();
        }
        if let Some(saved) = &import_return {
            bp.focus.current = Some(saved.opener(&model.shortcuts));
        }
        let collection_interactive = parent_interactive
            && model.active_tab == super::steam_ui::library::LibraryTab::Collections
            && model.drilled_collection.is_none();
        let restored = restore_collection_return(bp, ui.ctx(), f.app.state.steam_id, collection_interactive, &model.collections);
        // The host sampled the (possibly deleted) child offset before this call.
        let top = if restored.is_some() || import_return.is_some() {
            f.view.top() - bp.scroller("page").pos
        } else { top };
        let (height, action) = super::steam_ui::library::draw(bp, ui, f, top, model.as_ref());
        if let Some(saved) = import_return {
            let opener = saved.opener(&model.shortcuts);
            let fallback = super::shortcuts::steam_import_id();
            bp.focus.current = if bp.focus.exists(opener) { Some(opener) }
                else { bp.focus.exists(fallback).then_some(fallback) };
            bp.focus.by_pointer = false;
            bp.focus.moved = false;
            if let Some((rect, super::focus::Place::Page)) = bp.focus.focused() {
                reveal_returned_collection(bp.scroller("page"), rect, f.view.intersect(ui.clip_rect()));
            }
            ui.ctx().request_repaint();
        } else if let Some(opener) = restored {
            // Consume stale A/touch release from the retired surface, never reopen it.
            bp.focus.current = opener;
            bp.focus.by_pointer = false;
            bp.focus.moved = false;
            if let Some((rect, super::focus::Place::Page)) = bp.focus.focused() {
                // The same key may have moved after a reorder or layout change.
                // Preserve the ordinary position; only reveal a now-hidden opener.
                let viewport = f.view.intersect(ui.clip_rect());
                reveal_returned_collection(bp.scroller("page"), rect, viewport);
            } else {
                // Do not install an ID that the current parent paint did not register.
                bp.focus.current = None;
                *bp.scroller("page") = Default::default();
            }
            ui.ctx().request_repaint();
        } else if !import_transition && let Some(act) = action {
            apply_library_action(bp, ui, f, act);
        }
        return height;
    }
    let key = Id::unique(("bp-library-view", bp.in_game()));
    let owner = f.app.state.steam_id;
    let mut view = ui.ctx().data(|d| d.get_temp::<LibraryView>(key)).unwrap_or(LibraryView { owner, ..Default::default() });
    if view.owner != owner {
        view = LibraryView { owner, ..Default::default() };
        bp.library_query.clear();
        bp.library_search_open = false;
        bp.library_filter = None;
    }
    let previous = bp.focus.current;
    let had_query = !bp.library_query.trim().is_empty();
    if f.x && !bp.library_search_open {
        // The opening press belongs to the keyboard, even if A is down too.
        bp.focus.pause_frame();
        bp.library_search_open = true;
        bp.osk.reset_focus();
        ui.ctx().request_repaint();
    }
    let height = library_contents(bp, ui, f, top, &mut view);
    if bp.shortcut_picker.is_none() {
        if bp.library_search_open {
            if !view.editing && !had_query {
                view.before_search = bp.library_filter.clone().zip(previous);
            }
            // Focus::end will reveal the preferred result after the OSK closes.
            bp.focus.current = None;
        } else if view.editing || (had_query && bp.library_query.trim().is_empty()) {
            if bp.library_query.trim().is_empty() {
                bp.library_query.clear();
                if let Some((source, id)) = view.before_search.take()
                    && Some(source) == bp.library_filter
                    && bp.focus.exists(id)
                {
                    bp.preferred = Some(id);
                }
            }
            bp.focus.current = None;
            ui.ctx().request_repaint();
        }
        view.editing = bp.library_search_open;
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, view));
    height
}

fn library_contents(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, view: &mut LibraryView) -> f32 {
    use super::LibraryFilter;

    let s = f.s;
    let left = f.view.left() + f.pad;
    let right = f.view.right() - f.pad;
    let mut y = top + 16.0 * s;

    // Reset filter from preference when Settings → Library changed it.
    if bp.installed_only.is_none() || bp.library_filter.is_none() {
        let pref = f.app.prefs.bigpicture_library;
        bp.installed_only = Some(pref == 0);
        bp.this_os_only = pref == 1;
        bp.library_filter = Some(match pref {
            0 => LibraryFilter::Installed,
            1 => LibraryFilter::RunsHere,
            _ => LibraryFilter::All,
        });
    }

    let current = bp.library_filter.clone().unwrap_or(LibraryFilter::Installed);
    if !bp.library_search_open && f.y && current != LibraryFilter::NonSteam {
        bp.library_sort = bp.library_sort.next();
        ui.ctx().request_repaint();
    }
    let folders = check_folders(ui, f.app);
    ensure_library_cache(bp, f, view.filters, &folders);
    let cache = bp.library_cache.as_ref().unwrap();
    let mut chips: Vec<(LibraryFilter, Option<&'static str>, String)> = vec![(LibraryFilter::Installed, None, t!("Installed ({n})", n = cache.n_installed))];
    if cache.n_favorites > 0 || current == LibraryFilter::Favorites {
        chips.push((LibraryFilter::Favorites, Some(icons::STAR), t!("Favorites ({n})", n = cache.n_favorites)));
    }
    let os_icon = if cfg!(target_os = "macos") {
        icons::APPLE
    } else if cfg!(windows) {
        icons::WINDOWS
    } else {
        icons::LINUX
    };
    chips.push((LibraryFilter::RunsHere, Some(os_icon), t!("OS match ({n})", n = cache.n_runs)));
    chips.push((LibraryFilter::All, None, t!("All ({n})", n = cache.all_games.len())));
    let mut shortcuts = None;
    let non_steam_label = if current == LibraryFilter::NonSteam {
        let rows = super::shortcuts::matching_rows(bp, f);
        let label = t!("Non-Steam ({n})", n = rows.0.len());
        shortcuts = Some(rows);
        label
    } else if bp.library_query.trim().is_empty() {
        let n = with_library(f.app, f.actions, |lib, _| lib.shortcut_count()).unwrap_or_default();
        t!("Non-Steam ({n})", n = n)
    } else {
        // Avoid loading shortcut metadata just to paint an inactive chip.
        t!("Non-Steam").to_string()
    };
    chips.push((LibraryFilter::NonSteam, Some(icons::CONTROLLER), non_steam_label));
    const PAGE: usize = 5;
    let pages = cache.collections.len().div_ceil(PAGE);
    view.collection_page = view.collection_page.min(pages.saturating_sub(1));
    for (i, (name, set)) in cache.collections.iter().enumerate() {
        // Keep an active collection visible when paging through other groups.
        if i / PAGE != view.collection_page && !matches!(&current, LibraryFilter::Collection(active) if active == name) {
            continue;
        }
        let short: String = name.chars().take(24).collect();
        let suffix = if short.len() != name.len() { "…" } else { "" };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (short, suffix) = bp.local_groups.label(name).map_or((short, suffix), |label| (label, ""));
        chips.push((LibraryFilter::Collection(name.clone()), Some(icons::TAG), format!("{short}{suffix} ({})", set.len())));
    }
    let current = if chips.iter().any(|c| c.0 == current) {
        current
    } else {
        bp.library_filter = Some(LibraryFilter::All);
        LibraryFilter::All
    };

    // Wrap buttons on small screens. Keep the query itself in the clipped field.
    let mut x = left;
    let chip_gap = 14.0 * s;
    let place_chip = |bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, icon: Option<&str>, label: &str, kind: Kind, x: &mut f32, y: &mut f32| -> bool {
        let wdt = paint::pill_width(ui, icon.is_some(), label, s);
        if *x > left && *x + wdt > right {
            *x = left;
            *y += 82.0 * s;
        }
        let (r, hit) = button(bp, ui, f, id, pos2(*x, *y), 0.0, icon, label, kind, None);
        *x = r.right() + chip_gap;
        hit.activated
    };

    let old = view.filters;
    let dynamic_count = if f.app.demo {
        0
    } else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            with_library(f.app, f.actions, |lib, ctx| lib.visible_dynamic_collections_for(ctx.state).len()).unwrap_or(0)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            0
        }
    };
    let dynamic_chip = dynamic_collection_chip_copy(f.app.demo, dynamic_count);
    for (value, icon, label) in &chips {
        let on = current == *value;
        let chip_id = match value {
            LibraryFilter::Installed => Id::unique("bp-lib-filter-installed"),
            LibraryFilter::Favorites => Id::unique("bp-lib-filter-favorites"),
            LibraryFilter::RunsHere => Id::unique("bp-lib-filter-runs"),
            LibraryFilter::All => Id::unique("bp-lib-filter-all"),
            LibraryFilter::NonSteam => Id::unique("bp-lib-filter-shortcuts"),
            LibraryFilter::Collection(name) => Id::unique(("bp-lib-filter-col", name)),
        };
        if place_chip(bp, ui, f, chip_id, *icon, label, if on { Kind::Primary } else { Kind::Secondary }, &mut x, &mut y) {
            bp.library_filter = Some(value.clone());
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && with_library(f.app, f.actions, |lib, ctx| lib.device_groups(ctx.state).is_some()).unwrap_or(false)
        && place_chip(bp, ui, f, Id::unique("bp-device-collections"), Some(icons::TAG), t!("Collections on this device"), Kind::Secondary, &mut x, &mut y) {
        bp.open(Page::DeviceCollections(f.app.state.steam_id, None), f.now);
        return y - top + 100.0 * s;
    }
    if let Some((ref dyn_title, dyn_sub)) = dynamic_chip
        && place_chip(
            bp,
            ui,
            f,
            Id::unique("bp-lib-dynamic-collections"),
            Some(icons::TAG),
            dyn_title,
            Kind::Secondary,
            &mut x,
            &mut y,
        )
    {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let _ = dyn_sub;
            bp.open(Page::DeviceCollections(f.app.state.steam_id, None), f.now);
            return y - top + 100.0 * s;
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            f.actions.push(Action::Toast(dyn_sub.to_owned()));
        }
    }
    if pages > 1 {
        let label = format!("{} · {}/{}", t!("Collections"), view.collection_page + 1, pages);
        if place_chip(bp, ui, f, Id::unique("bp-lib-collections-next"), Some(icons::CARET_RIGHT), &label, Kind::Secondary, &mut x, &mut y) {
            view.collection_page = (view.collection_page + 1) % pages;
            ui.ctx().request_repaint();
        }
    }
    let previous_sort = bp.library_sort;
    let sort_label = bp.library_sort.label();
    if current == LibraryFilter::NonSteam {
        let hit = place_chip(bp, ui, f, super::shortcuts::import_id(), Some(icons::DOWNLOAD), t!("Import from Steam"), Kind::Primary, &mut x, &mut y);
        if hit || (f.y && !bp.library_search_open) {
            super::shortcuts::open_picker(bp, f);
            ui.ctx().request_repaint();
            return y - top + 100.0 * s;
        }
    } else if place_chip(bp, ui, f, Id::unique("bp-lib-sort"), Some(icons::SORT), sort_label, Kind::Secondary, &mut x, &mut y) {
        bp.library_sort = bp.library_sort.next();
        ui.ctx().request_repaint();
    }
    if place_chip(
        bp,
        ui,
        f,
        Id::unique("bp-lib-search-btn"),
        Some(icons::SEARCH),
        t!("Search games"),
        if bp.library_search_open || !bp.library_query.is_empty() { Kind::Primary } else { Kind::Secondary },
        &mut x,
        &mut y,
    ) {
        bp.library_search_open = true;
        bp.osk.reset_focus();
        ui.ctx().request_repaint();
    }
    if current != LibraryFilter::NonSteam {
        let active = old != LibraryFilters::default();
        let label = if old.hidden { t!("Hidden Games") } else { t!("Filters") };
        if place_chip(
            bp,
            ui,
            f,
            Id::unique("bp-lib-filters"),
            Some(icons::FUNNEL),
            label,
            if active || view.expanded { Kind::Primary } else { Kind::Secondary },
            &mut x,
            &mut y,
        ) {
            view.expanded = !view.expanded;
            ui.ctx().request_repaint();
        }
        if active && place_chip(bp, ui, f, Id::unique("bp-lib-reset"), Some(icons::X), t!("Clear filters"), Kind::Secondary, &mut x, &mut y) {
            view.filters = LibraryFilters::default();
        }
        if view.expanded {
            x = left;
            y += 82.0 * s;
            let filters = &mut view.filters;
            let mut control = |id: &str, label: &str, on: bool| {
                place_chip(bp, ui, f, Id::unique(("bp-lib-option", id)), None, label, if on { Kind::Primary } else { Kind::Secondary }, &mut x, &mut y)
            };
            let (kind, next) = match filters.kind {
                None => (t!("Type"), Some("game")),
                Some("game") => (t!("Games"), Some("demo")),
                Some("demo") => (t!("Demos"), Some("application")),
                Some("application") => (t!("Software"), Some("tool")),
                Some("tool") => (t!("Tools"), Some("music")),
                _ => (t!("Soundtracks"), None),
            };
            if control("type", kind, filters.kind.is_some()) {
                filters.kind = next;
            }
            let next = match filters.deck {
                None => Some(3),
                Some(3) => Some(2),
                Some(2) => Some(1),
                Some(1) => Some(0),
                _ => None,
            };
            if control(
                "deck",
                &crate::builtin::library::compat_label::steam_deck_filter_chip(filters.deck),
                filters.deck.is_some(),
            ) {
                filters.deck = next;
            }
            if control("controller", t!("Full controller support"), filters.controller) {
                filters.controller = !filters.controller;
            }
            let (played, next) = match filters.played {
                None => (t!("Hours played"), Some(true)),
                Some(true) => (t!("Played"), Some(false)),
                Some(false) => (t!("Never played"), None),
            };
            if control("played", played, filters.played.is_some()) {
                filters.played = next;
            }
            if control("size", &format!("{} ≥ 10 GiB", t!("Size on disk")), filters.large) {
                filters.large = !filters.large;
            }
            if control("hidden", t!("Hidden Games"), filters.hidden) {
                filters.hidden = !filters.hidden;
            }
            if control("refresh", t!("Recheck install folders"), false) && folders.ready.get().is_some() {
                ui.ctx().data_mut(|d| d.remove::<FolderCheck>(Id::unique("bp-lib-folders")));
                f.actions.push(Action::Toast(t!("Scanning…").into()));
                ui.ctx().request_repaint();
            }
        }
    }
    y += 96.0 * s;
    if let Some((_, dyn_sub)) = dynamic_chip {
        y = paint::wrapped(
            ui.painter(),
            pos2(left, y),
            dyn_sub,
            w::font(18.0 * s),
            f.t.text_dim,
            (right - left).max(120.0),
            2,
        )
        .bottom()
            + 12.0 * s;
    }
    let had_query = !bp.library_query.trim().is_empty();
    y = library_search_box(bp, ui, f, y);
    let searching = !bp.library_query.trim().is_empty();
    let active_filter = bp.library_filter.clone().unwrap_or(LibraryFilter::Installed);
    let changed = old != view.filters
        || had_query != searching
        || active_filter != current
        || previous_sort != bp.library_sort;
    if active_filter != current || old != view.filters {
        // s45-w9 QoL: reset vertical scroll cleanly when switching Library filter tabs.
        let sc = bp.scroller("page");
        sc.pos = 0.0;
        sc.target = 0.0;
    }
    if changed {
        ui.ctx().request_repaint();
    }
    if active_filter == LibraryFilter::NonSteam {
        let (rows, no_games) = shortcuts.filter(|_| !changed).unwrap_or_else(|| super::shortcuts::matching_rows(bp, f));
        return super::shortcuts::games(bp, ui, f, top, y, rows, no_games);
    }
    if changed {
        ensure_library_cache(bp, f, view.filters, &folders);
    }
    if active_filter == LibraryFilter::RunsHere || view.filters.deck.is_some() {
        paint::line(
            ui.painter(),
            pos2(left, y),
            Align2::LEFT_TOP,
            crate::builtin::library::compat_label::odin3_compatibility_disclaimer(),
            w::font_medium(19.0 * s),
            f.t.text_dim,
            right - left,
        );
        y += 40.0 * s;
    }
    let cache = bp.library_cache.as_ref().unwrap();
    let rebuilt = view.grid.as_ref().is_none_or(|grid| grid.fingerprint != cache.fingerprint || grid.source != active_filter);
    if rebuilt {
        let next = LibraryGrid::new(cache, active_filter.clone());
        if ui.is_enabled() && !bp.library_search_open && !bp.focus.by_pointer
            && let Some(old) = view.grid.as_ref().filter(|old| old.source == active_filter)
            && let Some(i) = old.tiles.iter().position(|t| Some(t.1) == bp.focus.current)
            && let Some(anchor) = library_search::GridAnchor::at(i, old.tiles.len(), |j| old.tiles[j].1)
            && let Some(id) = anchor.replacement(bp.focus.current, next.tiles.len(), |j| next.tiles[j].1)
        {
            // An A press aimed at the removed card must not launch its replacement.
            bp.focus.take_press();
            bp.focus.redirect_direction(id);
        }
        view.grid = Some(std::sync::Arc::new(next));
    }
    let filtered = &view.grid.as_ref().unwrap().tiles;
    let waiting = view.waiting.take();
    if filtered.is_empty() {
        let checking = active_filter == LibraryFilter::Installed && folders.ready.get().is_none();
        let (title, body) = if checking {
            (t!("Checking install folders…"), "")
        } else if searching {
            (t!("No matching games"), t!("Try clearing the search filter."))
        } else if view.filters != LibraryFilters::default() {
            (t!("No matching games"), t!("Clear filters"))
        } else if f.app.state.apps.is_none() && active_filter != LibraryFilter::Installed {
            (t!("Loading your library…"), "")
        } else {
            (t!("No games here"), t!("Switch to All games to see everything you own."))
        };
        bp.preferred = Some(Id::unique(if searching { "bp-lib-clear" } else { "bp-lib-search-btn" }));
        if checking && (bp.focus.current.is_none() || bp.focus.current == waiting) {
            view.waiting = bp.preferred;
        }
        empty(bp, ui, f, y - 40.0 * s, icons::BOOKS, title, body, None);
        return y - top + 380.0 * s;
    }

    if active_filter == LibraryFilter::Installed
        && waiting.is_some()
        && waiting == bp.focus.current
        && !bp.library_search_open
        && !bp.focus.by_pointer
        && !bp.focus.moved
    {
        bp.focus.current = None;
    }
    let width = right - left;
    let tile = vec2(190.0 * s, 285.0 * s);
    let gap = 26.0 * s;
    let row_h = tile.y + 76.0 * s;
    let cols = (((width + gap) / (tile.x + gap)).floor() as usize).max(1);
    let clip = ui.clip_rect();
    let jump = page_target(bp, f, cols, row_h, filtered.iter().map(|&(_, id)| id));
    let focused_row = filtered.iter().position(|&(_, id)| Some(id) == bp.focus.current).map(|k| k / cols);
    let restore = view.before_search.as_ref().map(|&(_, id)| id);
    bp.preferred = Some(filtered[0].1);

    // Register the viewport and one neighboring row for D-pad navigation.
    // Keep jump, return and focus targets alive while the scroll catches up.
    for (k, &(index, focus_id)) in filtered.iter().enumerate() {
        let (row, col) = (k / cols, k % cols);
        let top = y + row as f32 * row_h;
        let near = top + tile.y + row_h > clip.top() && top - row_h < clip.bottom();
        if !near && row != 0 && Some(focus_id) != jump && Some(focus_id) != restore && focused_row.is_none_or(|focused| row.abs_diff(focused) > 1) {
            continue;
        }
        let r = Rect::from_min_size(pos2(left + col as f32 * (tile.x + gap), top), tile);
        let game = &bp.library_cache.as_ref().unwrap().all_games[index];
        let id = game.id;
        let hit = bp.focus.item(ui, focus_id, r, clip, Place::Page);
        if hit.focused && is_steam_skin(ui.ctx()) {
            bp.focus.hide_ring();
        }
        if rebuilt && hit.focused && !bp.focus.by_pointer {
            bp.focus.moved = true;
        }
        if near {
            let game_installed = game.installed;
            let favorite = game.favorite;
            let ready_row = folders
                .ready
                .get()
                .and_then(|rows| rows.get(&id))
                .and_then(|&i| folder_rows(f.app).get(i));
            let local = ready_row.or_else(|| f.app.local.games.iter().find(|g| g.app_id == id));
            // Music is excluded from the Installed count/filter above. When a
            // soundtrack is listed through All or the Soundtracks type, reuse
            // the background folder check (which probes `steamapps/music`) so
            // downloaded audio shows as Installed without per-frame disk I/O.
            let soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, id);
            let installed = game_installed || (soundtrack && ready_row.is_some());
            let caption = match local.map(|g| g.state) {
                Some(model::InstallState::Downloading) => t!("Downloading").to_string(),
                Some(model::InstallState::Unknown) => t!("Unknown install state").to_string(),
                Some(_) if soundtrack && folders.ready.get().is_none() => t!("Checking install folders…").to_string(),
                Some(_) if soundtrack => {
                    if installed { t!("Installed").to_string() } else { t!("Not downloaded").to_string() }
                }
                Some(_) if !installed && folders.ready.get().is_none() => t!("Checking install folders…").to_string(),
                Some(_) if !installed => t!("Install folder unavailable").to_string(),
                Some(model::InstallState::UpdateRequired) => t!("Update required").to_string(),
                _ if bp.library_sort == super::LibrarySort::Playtime && game.playtime_minutes > 0 => ui::playtime(game.playtime_minutes),
                _ if bp.library_sort == super::LibrarySort::Size && game.size_on_disk > 0 => ui::bytes(game.size_on_disk),
                _ if installed => t!("Installed").to_string(),
                _ => t!("Not installed").to_string(),
            };
            let name = game.name.clone();
            let borrowed = game.borrowed;
            let family_busy = game.family_busy;
            capsule(bp, ui, f, r, &hit, k.min(10), id, &name, &caption, !installed);
            if borrowed {
                let (badge_text, fg) = if family_busy {
                    (format!("{} {}", icons::WARNING, t!("In use")), f.t.away)
                } else {
                    (format!("{} {}", icons::USERS, t!("Borrowed")), f.t.accent)
                };
                paint::badge(
                    ui.painter(),
                    pos2(r.left() + 8.0 * s, r.top() + 8.0 * s),
                    Align2::LEFT_TOP,
                    &badge_text,
                    s * 0.85,
                    Color32::from_black_alpha(195),
                    fg,
                );
            }
            if favorite {
                let star_c = pos2(r.right() - 18.0 * s, r.top() + 18.0 * s);
                ui.painter().circle_filled(star_c, 14.0 * s, Color32::from_black_alpha(165));
                ui.painter().text(star_c, Align2::CENTER_CENTER, icons::STAR, w::font(16.0 * s), f.t.away);
            }
        }
        if hit.activated {
            bp.open(Page::Game(id), f.now);
        }
    }
    apply_page_target(bp, jump);
    let rows = filtered.len().div_ceil(cols);
    y += rows as f32 * row_h;
    y - top + 30.0 * s
}

#[cfg(test)]
mod library_tests {
    use super::super::{LibraryCache, LibraryEntry, LibraryFilter};
    use super::*;

    #[test]
    fn search_can_explain_a_hit_with_a_different_existing_title() {
        use library_search::Query;
        let names = ["Sky Train", "星河列车", "Train Sample"];
        assert_eq!(library_title(&names, &Query::new(""), true), Some("星河列车"));
        assert_eq!(library_title(&names, &Query::new(""), false), Some("Sky Train"));
        assert_eq!(library_title(&names, &Query::new("xhlc"), false), Some("星河列车"));
        assert_eq!(library_title(&names, &Query::new("Sample"), true), Some("Train Sample"));
        assert_eq!(library_title(&["Unknown", "Local"], &Query::new(""), false), Some("Local"));
        assert_eq!(library_title(&["", " "], &Query::new(""), true), None);
    }

    #[test]
    fn detail_badge_requires_an_official_rating_not_a_runnable_executable() {
        use super::super::steam_ui::detail::DetailCompatBadge as Badge;
        assert_eq!(steam_detail_compat_badge(None), Badge::Unknown);
        for os in ["windows", "linux", ""] {
            for (deck, expected) in [(0, Badge::Unknown), (1, Badge::Unsupported),
                (2, Badge::Playable), (3, Badge::Verified), (7, Badge::Unknown)] {
                let game = model::OwnedApp {
                    deck,
                    launch: vec![model::LaunchOption {
                        executable: "Game".into(), os_list: os.into(), ..Default::default()
                    }],
                    ..Default::default()
                };
                assert_eq!(steam_detail_compat_badge(Some(&game)), expected);
            }
        }
    }

    #[test]
    fn a_manifest_alone_is_not_install_evidence() {
        use model::InstallState::*;
        assert!(complete_manifest(Installed) && complete_manifest(UpdateRequired));
        assert!(!complete_manifest(Downloading) && !complete_manifest(Unknown));
        assert!(!runs_here(&model::OwnedApp::default()));
    }

    #[test]
    fn w25_soundtracks_use_verified_install_and_compose_with_library_facets() {
        use library_search::{LibraryFilterState, LibraryInstallScope};
        let album = model::OwnedApp { kind: "music".into(), categories: vec![2], ..Default::default() };
        let game = model::OwnedApp { kind: "game".into(), categories: vec![29], ..Default::default() };
        let fixtures = [
            (&album, true, Some(2)),  // Valid local soundtrack.
            (&album, false, Some(2)), // Retained manifest with no valid path.
            (&album, false, None),    // Only owned.
            (&game, true, Some(5)),   // Ordinary installed game.
        ];
        let project = |filter: &LibraryFilterState| fixtures.map(|(app, valid, minutes)| {
            let soundtrack = local::is_music_kind(&app.kind);
            let installed = installed_game(valid, soundtrack) || (soundtrack && valid);
            matches_steam_library_filter(filter, false, Some(app), installed, false)
                && filter.extra.history_matches(minutes, None, false)
        });
        let mut filter = LibraryFilterState::default();
        assert_eq!(project(&filter), [true; 4]);
        filter.install_scope = LibraryInstallScope::InstalledLocal;
        assert_eq!(project(&filter), [true, false, false, true]);
        assert_eq!(filter.active_filter_count(), 1);
        filter.extra.toggle_category(2);
        filter.extra.played = Some(true);
        assert_eq!(project(&filter), [true, false, false, false]);
        assert_eq!(filter.active_filter_count(), 3);
        filter.extra.played = Some(false);
        assert_eq!(project(&filter), [false; 4], "missing history is not certified unplayed");
        filter.clear_filters();
        assert_eq!(filter.active_filter_count(), 0);
        assert_eq!(project(&filter), [true; 4]);
    }

    #[test]
    fn soundtracks_are_not_counted_as_installed_games() {
        let music = model::OwnedApp { app_id: 2, kind: "music".into(), ..Default::default() };
        let game = model::OwnedApp { app_id: 1, kind: "game".into(), ..Default::default() };
        assert!(is_soundtrack_entry(Some(&music), None));
        assert!(!is_soundtrack_entry(Some(&game), None));
        assert!(!is_soundtrack_entry(None, None));
        let local_music = model::InstalledGame {
            app_id: 2, name: "Track".into(),
            install_dir: "/fixture/steamapps/music/Track".into(), library: "/fixture".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        assert!(is_soundtrack_entry(None, Some(&local_music)));
        let local_game = model::InstalledGame {
            app_id: 1, name: "Game".into(),
            install_dir: "/fixture/steamapps/common/Game".into(), library: "/fixture".into(),
            size_on_disk: 4096, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        assert!(!is_soundtrack_entry(None, Some(&local_game)));
        assert!(installed_game(true, false));
        assert!(!installed_game(true, true));
        assert!(!installed_game(false, false));
    }

    #[test]
    fn home_hero_skips_soundtracks_including_recent_and_offline() {
        let mut state = client::State::default();
        state.apps = Some([
            (10, model::OwnedApp { app_id: 10, kind: "music".into(), ..Default::default() }),
            (11, model::OwnedApp { app_id: 11, kind: "game".into(), ..Default::default() }),
        ].into_iter().collect());
        let music = model::InstalledGame {
            app_id: 10, name: "Track".into(),
            install_dir: "/fixture/steamapps/common/Same".into(), library: "/fixture".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let game = model::InstalledGame {
            app_id: 11, name: "Game".into(),
            install_dir: "/fixture/steamapps/common/Game".into(), library: "/fixture".into(),
            size_on_disk: 4096, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let local = local::LocalState { games: vec![music.clone(), game.clone()], ..Default::default() };
        let rows = InstalledRows::from([(10, 0), (11, 1)]);
        let hidden = std::collections::BTreeSet::new();
        // Music is both first in the grid and the most recent entry: still skipped.
        let recent = vec![(10, "Track".into(), 10)];
        assert_eq!(home_row(&rows, &recent, &hidden, &state, &local), Some((11, 1)));

        // All installed rows are audio: no hero, no Manage target.
        let music_rows = InstalledRows::from([(10, 0)]);
        assert_eq!(home_row(&music_rows, &recent, &hidden, &state, &local), None);

        // Offline, no PICS, local music path still skipped.
        let offline = client::State::default();
        let mut offline_local = local::LocalState { games: vec![music], ..Default::default() };
        offline_local.games[0].install_dir = "/fixture/steamapps/music/Track".into();
        assert_eq!(home_row(&music_rows, &recent, &hidden, &offline, &offline_local), None);

        // A normal game remains selectable.
        let game_rows = InstalledRows::from([(11, 0)]);
        let game_recent = vec![(11, "Game".into(), 10)];
        assert_eq!(home_row(&game_rows, &game_recent, &hidden, &state, &local), Some((11, 0)));
    }

    #[test]
    fn missing_history_does_not_mean_never_played() {
        assert_eq!(played_status(None, 0), None);
        assert_eq!(played_status(None, 42), Some(true));
        assert_eq!(played_status(Some(0), 42), Some(true));
        assert_eq!(played_status(Some(0), 0), Some(false));
        assert_eq!(played_status(Some(1), 0), Some(true));
        let filter = LibraryFilters { played: Some(false), ..Default::default() };
        assert!(!filter.matches(None, None, 0, false));
        assert!(filter.matches(None, Some(false), 0, false));
    }

    #[test]
    fn filters_require_explicit_metadata_and_keep_hidden_separate() {
        let mut app = model::OwnedApp { kind: "game".into(), deck: 3, categories: vec![28], ..Default::default() };
        let filter = LibraryFilters { kind: Some("game"), deck: Some(3), controller: true, played: Some(true), large: true, hidden: false };
        let min = 10 * 1024 * 1024 * 1024;
        assert!(filter.matches(Some(&app), Some(true), min, false));
        assert!(!filter.matches(None, Some(true), min, false));
        assert!(!filter.matches(Some(&app), Some(false), min, false));
        assert!(!filter.matches(Some(&app), Some(true), min - 1, false));
        assert!(!filter.matches(Some(&app), Some(true), min, true));
        assert!(LibraryFilters { hidden: true, ..filter }.matches(Some(&app), Some(true), min, true));
        app.deck = 2;
        assert!(!filter.matches(Some(&app), Some(true), min, false));
        app.deck = 3;
        app.categories.clear();
        assert!(!filter.matches(Some(&app), Some(true), min, false));
        assert!(LibraryFilters { deck: Some(0), ..Default::default() }.matches(None, None, 0, false));
    }

    #[test]
    fn source_membership_keeps_stable_ids_even_with_duplicate_titles() {
        let game = |id, installed| LibraryEntry {
            id,
            name: "Sample".into(),
            installed,
            runs: false,
            favorite: !installed,
            borrowed: false,
            family_busy: false,
            last_played: 0,
            playtime_minutes: 0,
            size_on_disk: 0,
        };
        let cache = LibraryCache {
            all_games: vec![game(7, false), game(8, true)],
            collections: vec![("Test".into(), [8].into_iter().collect())],
            ..Default::default()
        };
        let ids = |source| LibraryGrid::new(&cache, source).tiles.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
        let one = Id::unique(("bp-lib", 7u32));
        let two = Id::unique(("bp-lib", 8u32));
        assert_eq!(ids(LibraryFilter::All), [one, two]);
        assert_eq!(ids(LibraryFilter::Installed), [two]);
        assert_eq!(ids(LibraryFilter::Favorites), [one]);
        assert_eq!(ids(LibraryFilter::Collection("Test".into())), [two]);
        assert!(ids(LibraryFilter::NonSteam).is_empty());
        assert!(ids(LibraryFilter::RunsHere).is_empty());
    }

    #[test]
    fn trigger_paging_clamps_to_real_items() {
        assert_eq!(page_index(None, 0, 5, 2, true), None);
        assert_eq!(page_index(None, 12, 5, 2, true), Some(0));
        assert_eq!(page_index(None, 12, 5, 2, false), None);
        assert_eq!(page_index(Some(3), 12, 5, 2, true), Some(11));
        assert_eq!(page_index(Some(11), 12, 5, 2, false), Some(1));
        assert_eq!(page_index(Some(3), 12, 5, 2, false), Some(3));
        assert_eq!(page_index(Some(3), 12, 1, 5, true), Some(8));
    }

    #[test]
    fn folder_probe_path_resolves_music_dir_for_pics_soundtracks() {
        let mut state = client::State::default();
        state.apps = Some([
            (10, model::OwnedApp { app_id: 10, kind: "music".into(), ..Default::default() }),
            (11, model::OwnedApp { app_id: 11, kind: "game".into(), ..Default::default() }),
        ].into_iter().collect());
        let lib = std::path::PathBuf::from("/fixture");
        let colliding_ost = model::InstalledGame {
            app_id: 10,
            name: "Shared OST".into(),
            install_dir: lib.join("steamapps").join("common").join("Shared"),
            library: lib.clone(),
            size_on_disk: 1024,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let game = model::InstalledGame {
            app_id: 11,
            name: "Shared Game".into(),
            install_dir: lib.join("steamapps").join("common").join("Shared"),
            library: lib.clone(),
            size_on_disk: 4096,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        assert_eq!(
            folder_probe_path(&state, &colliding_ost),
            lib.join("steamapps").join("music").join("Shared")
        );
        assert_eq!(
            folder_probe_path(&state, &game),
            lib.join("steamapps").join("common").join("Shared")
        );
    }

    #[test]
    fn soundtrack_type_filter_matches_offline_music_and_excludes_from_games() {
        let music_filter = LibraryFilters { kind: Some("music"), ..Default::default() };
        let game_filter = LibraryFilters { kind: Some("game"), ..Default::default() };
        // Offline soundtrack detected via steamapps/music (no PICS OwnedApp).
        assert!(music_filter.matches_entry(None, true, None, 1024, false));
        assert!(!game_filter.matches_entry(None, true, None, 1024, false));
        // Online game is never matched by Soundtracks.
        let game = model::OwnedApp { app_id: 1, kind: "game".into(), ..Default::default() };
        assert!(!music_filter.matches_entry(Some(&game), false, None, 4096, false));
        assert!(game_filter.matches_entry(Some(&game), false, None, 4096, false));
    }

    #[test]
    fn soundtrack_detail_primary_action_never_launches_or_installs() {
        assert_eq!(soundtrack_primary_action(true), SoundtrackAction::BrowseFiles);
        assert_eq!(soundtrack_primary_action(false), SoundtrackAction::StorePage);
    }
}

// ---------- Game page ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundtrackAction {
    BrowseFiles,
    StorePage,
}

/// Primary button for a Steam soundtrack detail page: browse its real audio
/// folder when downloaded under `steamapps/music`, otherwise open its store
/// page. Never offer Play, Install, or Update for audio-only content.
fn soundtrack_primary_action(has_music_dir: bool) -> SoundtrackAction {
    if has_music_dir {
        SoundtrackAction::BrowseFiles
    } else {
        SoundtrackAction::StorePage
    }
}

fn live_social_snapshot(state: &client::State) -> bool {
    state.online() && crate::offline_ui::session_owner(state).is_some()
}

fn visible_friend(persona: &model::Persona) -> bool {
    persona.steam_id != 0 && !matches!(persona.state, PersonaState::Offline | PersonaState::Invisible)
}

#[test]
fn social_presence_does_not_use_hidden_or_reconnecting_personas() {
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 1, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    assert!(live_social_snapshot(&state));
    state.apply(&client::Event::Link(client::Link::Offline));
    assert!(!live_social_snapshot(&state));
    let mut p = model::Persona { steam_id: 2, state: PersonaState::Invisible,
        game_app_id: Some(12), ..Default::default() };
    assert!(!visible_friend(&p));
    p.state = PersonaState::Online;
    assert!(visible_friend(&p));
    p.steam_id = 0;
    assert!(!visible_friend(&p));
}

fn format_developer_publisher(details: &store::Details) -> String {
    let devs: Vec<&str> = details.developers.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    let pubs: Vec<&str> = details.publishers.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    match (devs.is_empty(), pubs.is_empty()) {
        (true, true) => String::new(),
        (false, true) => devs.join(", "),
        (true, false) => pubs.join(", "),
        (false, false) => {
            let dev_s = devs.join(", ");
            let pub_s = pubs.join(", ");
            if dev_s.eq_ignore_ascii_case(&pub_s) {
                dev_s
            } else {
                format!("{dev_s} · {pub_s}")
            }
        }
    }
}

pub(crate) fn build_game_detail_model(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    id: AppId,
) -> super::steam_ui::detail::GameDetailModel {
    use super::steam_ui::detail::{
        DetailAchievementItem, DetailActivityItem, DetailFriendPlaying, GameDetailModel,
        PrimaryCtaKind, detail_category_badges, detail_cloud_needs_attention,
    };

    let soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, id);
    let soundtrack_copy = soundtrack.then(|| music_copy(&f.app.state, &f.app.local, id)).flatten();
    let installed = if soundtrack {
        soundtrack_copy.clone()
    } else {
        bp.installation(f.app, id).cloned()
    };
    let name = f
        .app
        .state
        .app_name(id)
        .map(String::from)
        .or_else(|| installed.as_ref().map(|g| g.name.clone()))
        .or_else(|| f.app.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.clone()))
        .unwrap_or_else(|| format!("App {id}"));
    let (favorite, collections, news_posts) = with_library(f.app, f.actions, |lib, _| {
        let fav = lib.is_favorite(id);
        let cols: Vec<String> = lib
            .collections_summary()
            .into_iter()
            .filter(|(k, set)| !k.starts_with('\0') && set.contains(&id))
            .map(|(k, _)| k)
            .collect();
        let (posts, _) = lib.detail_news_posts(id);
        (fav, cols, posts)
    })
    .unwrap_or_default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut collections = collections;

    let primary_cta = if soundtrack {
        PrimaryCtaKind::SoundtrackBrowse {
            downloaded: soundtrack_copy.is_some(),
        }
    } else {
        let action = with_library(f.app, f.actions, |lib, cx| {
            lib.action_for_copy(cx, id, installed.as_ref())
        })
        .unwrap_or(MainAction::StorePage);
        let action = reconcile_detail_download_action(action, &f.app.state, id);
        let target = game_button(bp.in_game(), f.app.state.playing, id, action);
        let preparation = f.app.launch_progress.for_app(id);
        let preparing = client::STANDALONE_ARM
            && action == MainAction::Preparing
            && target == GameButton::Normal;
        let cancel_launch = detail_cancel_scope(&f.app.state, installed.as_ref(),
            preparing && preparation == crate::launch_popup::Preparation::Local && !f.app.demo)
            .is_some();
        let (label, icon, _, progress) = if cancel_launch {
            (t!("Cancel launch").to_owned(), icons::X, Kind::Secondary, None)
        } else {
            main_button(
                action,
                target,
                preparation == crate::launch_popup::Preparation::Steam,
            )
        };
        if target == GameButton::Resume || target == GameButton::CurrentGameMenu {
            PrimaryCtaKind::Running {
                can_resume: target == GameButton::Resume,
            }
        } else if f.app.state.playing == Some(id) {
            PrimaryCtaKind::Running {
                can_resume: bp.in_game(),
            }
        } else {
            match action {
                MainAction::Play | MainAction::Install | MainAction::Update
                    if !detail_catalog_license(&f.app.state,id) =>
                        PrimaryCtaKind::Status{label:t!("License unavailable").into(),icon:icons::LOCK},
                MainAction::Play => PrimaryCtaKind::Play,
                MainAction::Update => PrimaryCtaKind::Update,
                MainAction::Install => PrimaryCtaKind::Install,
                MainAction::StorePage => PrimaryCtaKind::Status{label,icon},
                MainAction::Queued => PrimaryCtaKind::Queued,
                MainAction::Preparing => PrimaryCtaKind::Launching { label, cancelable: cancel_launch },
                _ => match progress {
                    Some(progress) => PrimaryCtaKind::Downloading { progress, label },
                    None => PrimaryCtaKind::Status { label, icon },
                },
            }
        }
    };

    let online = f.app.state.online();
    let cloud_syncing = !soundtrack && online && f.app.state.cloud_syncing.contains(&id);
    let cloud_report = f.app.state.cloud.get(&id).filter(|r| r.app_id == id);
    let cloud_conflict = cloud_report.is_some_and(|r| !r.conflicts.is_empty());
    let cloud_failed = cloud_report.is_some_and(|r| !r.errors.is_empty());
    // CloudSyncing carries only AppID, not current operation direction. Never
    // substitute the previous report's uploaded/downloaded counters for a
    // live transfer. Only completed report evidence earns Synchronized.
    let cloud_status = if soundtrack {
        "—".to_string()
    } else if cloud_syncing {
        t!("Syncing…").to_string()
    } else if cloud_conflict {
        i18n::steam_loc_or("#AppDetails_CloudStatus_Conflict", t!("Cloud conflict"))
    } else if !online {
        t!("Offline").to_string()
    } else if cloud_failed {
        i18n::steam_loc_or("#AppDetails_CloudStatus_SyncFailed", t!("Unable to sync"))
    } else if cloud_report.is_some_and(|r| r.finished > 0
        && (r.up_to_date > 0 || r.downloaded > 0 || r.uploaded > 0)) {
        i18n::steam_loc_or("#AppDetails_CloudStatus_Synchronized", t!("Up to date"))
    } else if installed.is_none() {
        t!("Not installed").to_string()
    } else {
        "—".to_string()
    };

    let history = crate::offline_ui::play_history(
        &f.app.state,
        &f.app.local.accounts,
        id,
        installed.as_ref(),
    );
    let play_time = if history.never {
        t!("None yet").into()
    } else {
        history.minutes.map(ui::playtime).unwrap_or_else(|| "—".into())
    };
    let last_played = history.last_label();

    let owned_app = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id));
    let full_game = owned_app.and_then(|app| super::steam_ui::gap14::demo_parent(&app.kind, id, app.parent))
        .and_then(|p| f.app.state.app_name(p).filter(|s| !s.trim().is_empty()).map(|n| (p, n.to_owned())));
    let compat_badge = steam_detail_compat_badge(owned_app);
    let compat_summary = if soundtrack {
        t!("Soundtracks are downloaded in Steam. Aurora only browses their files.").to_string()
    } else {
        crate::builtin::library::compat_label::odin3_compatibility_disclaimer().to_string()
    };

    // Achievement rows and progress are personal even when the same app is
    // shown on another login. The account cache is cleared by State on switch.
    let personal = !f.app.demo && !soundtrack && id != 0
        && crate::offline_ui::session_owner(&f.app.state).is_some();
    let cached_ach = personal.then(|| f.app.state.achievement_list.get(&id)).flatten();
    let can_load_ach = personal && online;
    if cached_ach.is_none() && can_load_ach && bp.asked.insert(id) {
        f.app.client.send(Command::LoadAchievements {
            app_id: id,
            language: i18n::language().steam_name().into(),
        });
    }
    let ach_failed = matches!(cached_ach, Some(Err(_)))
        || (cached_ach.is_some() && f.app.state.achievement_refresh_failed.contains(&id));
    let mut ach_entries: Vec<crate::builtin::achievement_summary::AchievementEntry> = Vec::new();
    let mut ach_list: Vec<DetailAchievementItem> = match cached_ach {
        Some(Ok(rows)) => {
            ach_entries = rows
                .iter()
                .enumerate()
                .map(|(idx, a)| {
                    crate::builtin::achievement_summary::AchievementEntry::from_model(
                        format!("{id}-{idx}"),
                        a,
                    )
                })
                .collect();
            let mut sorted: Vec<_> = rows.iter().collect();
            sorted.sort_by(|a, b| {
                b.unlocked
                    .cmp(&a.unlocked)
                    .then(b.unlock_time.cmp(&a.unlock_time))
                    .then(b.global_percent.total_cmp(&a.global_percent))
            });
            sorted
                .into_iter()
                .take(12)
                .map(|a| DetailAchievementItem::from_cached(id, a, online))
                .collect()
        }
        _ => Vec::new(),
    };
    let ach_freshness = if f.app.state.online() && !ach_failed {
        crate::builtin::achievement_summary::SyncFreshness::LiveSynced
    } else {
        crate::builtin::achievement_summary::SyncFreshness::CachedOffline
    };
    let ach_summary =
        crate::builtin::achievement_summary::summarize_achievements(&ach_entries, ach_freshness);
    let (achievements_unlocked, achievements_total) = if ach_summary.total_count > 0 {
        (ach_summary.unlocked_count, ach_summary.total_count)
    } else {
        personal.then(|| f.app.state.achievements.get(&id)).flatten()
            .map(|&(g, tot)| (g as usize, tot as usize))
            .unwrap_or((0, 0))
    };
    let mut ach_activity_highlights: Vec<DetailActivityItem> = Vec::new();
    if !soundtrack && ach_summary.total_count > 0 {
        if let Some(badge) = ach_summary.perfect_game_badge() {
            ach_activity_highlights.push(DetailActivityItem {
                title: badge.to_string(),
                subtitle: ach_summary.sync_badge().to_string(),
                open_news_index: None,
                news_focus: None,
                event_time: None,
                image: None,
            });
        } else if let Some(rarest) = &ach_summary.rarest_unlocked {
            ach_activity_highlights.push(DetailActivityItem {
                title: format!("{} ({:.1}%)", rarest.name, rarest.global_percent),
                subtitle: ach_summary.sync_badge().to_string(),
                open_news_index: None,
                news_focus: None,
                event_time: None,
                image: None,
            });
        }
    }
    if soundtrack {
        ach_list.clear();
    }

    let dlc_count = f
        .app
        .state
        .apps
        .as_ref()
        .map_or(0, |apps| apps.values().filter(|o| o.is_dlc() && o.parent == Some(id)).count());

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && f.app.state.steam_id != 0 {
        for (_, cname, _, is_member) in
            bp.local_groups.local_collection_entries(f.app.state.steam_id, id)
        {
            if is_member && !collections.contains(&cname) {
                collections.push(cname);
            }
        }
    }

    let friends_playing: Vec<DetailFriendPlaying> = if personal && live_social_snapshot(&f.app.state) {
        f.app.state.friends_playing(id).into_iter()
            .filter(|p| visible_friend(p))
            .take(12)
            .map(DetailFriendPlaying::from_cached)
            .collect()
    } else {
        Vec::new()
    };
    let category_badges = if personal {
        detail_category_badges(owned_app.map(|app| app.categories.as_slice()).unwrap_or_default())
    } else {
        Vec::new()
    };

    let mut news_entries = Vec::new();
    let mut activities: Vec<DetailActivityItem> = ach_activity_highlights;
    if let Some(source) = news_scope(f.app) {
        let login_epoch = source.login_epoch;
        let mut seen = std::collections::HashSet::new();
        activities.extend(news_posts.into_iter().filter_map(|(app, post_idx, e)| {
            if app != id || e.gid.trim().is_empty() || !seen.insert(e.gid.clone()) { return None; }
            news_entries.push((post_idx, e.gid.clone()));
            let news_focus = Id::unique(("bp-detail-publisher-news", source.owner, login_epoch, source.language,
                source.country.as_str(), source.session, id, bp.page_focus_epoch, e.gid.as_str()));
            Some(DetailActivityItem {
                title: e.title,
                subtitle: ui::date(e.time),
                open_news_index: Some(post_idx),
                news_focus: Some(news_focus),
                event_time: Some(e.time),
                image: e.capsule.or(e.header),
            })
        }).take(8));
    }
    record_news_intent(ui.ctx(), detail_news_intent_id(), id, news_entries);

    #[cfg(target_os = "linux")]
    let has_media_page = !soundtrack && !f.app.demo && id != 0 && f.app.state.steam_id as u32 != 0;
    #[cfg(not(target_os = "linux"))]
    let has_media_page = false;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let has_workshop_page = !soundtrack
        && !f.app.demo
        && f.app.state.steam_id != 0
        && (bp.workshop.has(id) || owned_app.is_some_and(|a| a.categories.contains(&30)));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let has_workshop_page = false;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let has_community_news_page =
        !soundtrack && !f.app.demo && id != 0 && super::identity::viewer(&f.app.state).is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let has_community_news_page = false;

    let controller_summary = if soundtrack {
        "—".to_string()
    } else if owned_app.is_some_and(|a| a.categories.contains(&28)) {
        t!("Full controller support").to_string()
    } else {
        match client::app_controller(id) {
            1 => t!("Enable Steam Input").to_string(),
            2 => t!("Disable Steam Input").to_string(),
            _ => t!("Use the default settings").to_string(),
        }
    };
    let store_online = f.app.state.online();
    let store_details = if !f.app.demo && (store_online || bp.steam_detail_tab == super::steam_ui::detail::DetailTab::GameInfo) {
        with_store(f.app, f.actions, |store, _| {
            if store_online {
                store.details_result(id).and_then(Result::ok)
            } else {
                store.cached_details(id)
            }
        })
        .flatten()
    } else {
        None
    };
    let developer_publisher = store_details
        .as_deref()
        .map(format_developer_publisher)
        .unwrap_or_default();

    GameDetailModel {
        app_id: id,
        name,
        full_game,
        is_soundtrack: soundtrack,
        favorite,
        active_tab: bp.steam_detail_tab,
        primary_cta,
        cloud_status,
        cloud_syncing,
        cloud_requires_attention: !soundtrack
            && detail_cloud_needs_attention(cloud_syncing, cloud_conflict || cloud_failed, online),
        last_played,
        last_played_unix: history.last,
        play_time,
        compat_badge,
        compat_summary,
        achievements_unlocked,
        achievements_total,
        achievements: ach_list,
        dlc_count,
        collections,
        category_badges,
        friends_playing,
        activities,
        has_media_page,
        has_workshop_page,
        has_community_news_page,
        controller_summary,
        developer_publisher,
    }
}

fn detail_catalog_license(state:&client::State,id:AppId)->bool {
    super::identity::viewer(state).is_some() && state.apps.as_ref().is_some_and(|apps|apps.contains_key(&id))
}

/// Main CTA binding shared by the renderer and its live dispatch. Progress
/// fractions and labels never make a new owner; semantic work generations do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DetailPrimaryScope {
    pub(super) key: Id,
    pub(super) actionable: bool,
    cancel_scope: Option<client::LaunchScope>,
}

fn detail_cancel_scope(
    _state: &client::State, _copy: Option<&model::InstalledGame>, _available: bool,
) -> Option<client::LaunchScope> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if _available {
        return _copy.and_then(|game| _state.pending_launch_cancel_for_copy(game));
    }
    None
}

pub(super) fn detail_primary_scope(bp: &mut BigPicture, f: &mut Frame, id: AppId) -> DetailPrimaryScope {
    let soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, id);
    let copy = if soundtrack {
        music_copy(&f.app.state, &f.app.local, id)
    } else {
        bp.installation(f.app, id).cloned()
    };
    let action = if soundtrack {
        MainAction::StorePage
    } else {
        with_library(f.app, f.actions, |lib, cx| lib.action_for_copy(cx, id, copy.as_ref()))
            .unwrap_or(MainAction::StorePage)
    };
    let action = reconcile_detail_download_action(action, &f.app.state, id);
    let login_epoch = f.app.qam_identity_epochs().0;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_job = with_downloads(f.app, f.actions, |dl, cx| dl.native_queue_frame(cx.state)).flatten()
        .and_then(|lease| {
            let worker = lease.worker;
            lease.current.as_ref().filter(|j| j.app == id && worker == Some((j.app, j.job)))
                .map(|job| (job.owner, job.login_epoch, job.app, job.job))
        });
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let native_job: Option<()> = None;
    let state = &f.app.state;
    let target = game_button(bp.in_game(), state.playing, id, action);
    let preparing = client::STANDALONE_ARM && action == MainAction::Preparing && target == GameButton::Normal;
    let cancel_scope = detail_cancel_scope(state, copy.as_ref(),
        preparing && f.app.launch_progress.for_app(id) == crate::launch_popup::Preparation::Local && !f.app.demo);
    let cancel = cancel_scope.is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shared_job = bp.slot.active(id) && matches!(action, MainAction::Busy { .. } | MainAction::Finishing);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let shared_job = false;
    let action_flags = match action {
        MainAction::Busy { verifying, paused, .. } => (verifying, paused),
        MainAction::DownloadIssue { paused, failed } => (paused, failed),
        _ => (false, false),
    };
    let licensed = detail_catalog_license(state, id);
    let owner = super::identity::viewer(state);
    let allowed = soundtrack || shared_job || cancel || target != GameButton::Normal
        || (!preparing && match action {
            MainAction::Play | MainAction::Install | MainAction::Update => licensed,
            MainAction::StorePage | MainAction::Queued | MainAction::Busy { .. }
            | MainAction::DownloadIssue { .. } => true,
            _ => false,
        });
    let download = state.downloads.get(&id).map(|d|
        (std::mem::discriminant(&d.phase), d.paused, d.verifying(), &d.install_dir, &d.error));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let worker = state.held.worker().filter(|(app, _)| *app == id);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let worker: Option<(AppId, u64)> = None;
    let key = Id::unique((
        ("bp-detail-primary", id, owner, state.steam_id, state.account.as_str(),
            std::mem::discriminant(&state.phase), state.online(), f.app.demo, login_epoch),
        (bp.page_since.to_bits(), bp.page_focus_epoch, bp.in_game(), state.playing,
            state.playing_revision, state.launching, f.app.local_rev, f.app.apps_rev),
        (copy.as_ref().map(|g| (&g.install_dir, &g.library, g.last_updated,
            std::mem::discriminant(&g.state))), client::family::state_fingerprint(state),
            licensed, soundtrack, std::mem::discriminant(&action), action_flags,
            std::mem::discriminant(&target), cancel, shared_job),
        (download, worker, native_job, state.download_queue.contains(&id),
            cancel_scope.map(client::LaunchScope::turn_key)),
    ));
    DetailPrimaryScope { key, actionable: allowed, cancel_scope }
}

pub(crate) fn apply_game_detail_action(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    id: AppId,
    action: super::steam_ui::detail::GameDetailAction,
) {
    use super::steam_ui::detail::GameDetailAction;
    let original_cancel = if matches!(action, GameDetailAction::PrimaryCta | GameDetailAction::OpenStorePage) {
        let receipt = super::steam_ui::detail::take_primary_release(ui);
        let current = detail_primary_scope(bp, f, id);
        if receipt != Some(current.key) || (action == GameDetailAction::PrimaryCta && !current.actionable) {
            return;
        }
        current.cancel_scope
    } else { None };
    dispatch_game_detail_action(bp, ui, f, id, action, original_cancel);
}

fn dispatch_game_detail_action(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    id: AppId,
    action: super::steam_ui::detail::GameDetailAction,
    _original_cancel: Option<client::LaunchScope>,
) {
    use super::steam_ui::detail::GameDetailAction;

    let soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, id);
    let soundtrack_copy = soundtrack.then(|| music_copy(&f.app.state, &f.app.local, id)).flatten();
    let installed = if soundtrack {
        soundtrack_copy.clone()
    } else {
        bp.installation(f.app, id).cloned()
    };

    match action {
        GameDetailAction::PrimaryCta => {
            if soundtrack {
                match soundtrack_primary_action(soundtrack_copy.is_some()) {
                    SoundtrackAction::BrowseFiles => {
                        if let Some(copy) = &soundtrack_copy {
                            local::open_folder(&copy.install_dir);
                        }
                    }
                    SoundtrackAction::StorePage => bp.open(Page::StoreApp(id), f.now),
                }
                return;
            }
            let main_act = with_library(f.app, f.actions, |lib, cx| {
                lib.action_for_copy(cx, id, installed.as_ref())
            })
            .unwrap_or(MainAction::StorePage);
            let main_act = reconcile_detail_download_action(main_act, &f.app.state, id);
            let target = game_button(bp.in_game(), f.app.state.playing, id, main_act);
            if target==GameButton::Normal && matches!(main_act,MainAction::Play|MainAction::Install|MainAction::Update)
                && !detail_catalog_license(&f.app.state,id){
                f.actions.push(Action::Toast(t!("License unavailable").into()));return;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let shared_job = bp.slot.active(id)
                && matches!(main_act, MainAction::Busy { .. } | MainAction::Finishing);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let shared_job = false;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let preparation = f.app.launch_progress.for_app(id);
            let preparing = client::STANDALONE_ARM
                && main_act == MainAction::Preparing
                && target == GameButton::Normal;
            if shared_job {
                bp.open(Page::Tab(Tab::Downloads), f.now);
            } else if preparing {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !f.app.demo && preparation == crate::launch_popup::Preparation::Local
                    && let (Some(original), Some(copy)) = (_original_cancel, installed.as_ref())
                    && f.app.state.accepts_pending_launch_cancel_for_copy(&original, copy)
                {
                    f.app.client.send(Command::cancel_launch(original));
                }
            } else if target == GameButton::Resume {
                bp.leave(ui.ctx());
            } else if target == GameButton::CurrentGameMenu {
                bp.open_menu(f.now);
            } else if matches!(
                main_act,
                MainAction::DownloadIssue { .. } | MainAction::Busy { .. } | MainAction::Queued
            ) {
                bp.open(Page::Tab(Tab::Downloads), f.now);
            } else if main_act == MainAction::StorePage {
                bp.open(Page::StoreApp(id), f.now);
            } else if main_act == MainAction::Install {
                bp.install = None;
                bp.open(Page::Install(id), f.now);
            } else {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let Ok(volume) = bp.slot.volume_for_action(f.app, id, main_act) else {
                    bp.slot.retire();
                    f.actions.push(extensions::Action::Toast(
                        t!("Storage changed. Select the library again.").into(),
                    ));
                    ui.ctx().request_repaint();
                    return;
                };
                with_library(f.app, f.actions, |lib, cx| {
                    lib.run_copy_action_on(
                        cx,
                        id,
                        installed.clone(),
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        volume,
                    )
                });
            }
        }
        GameDetailAction::StopRunning => {
            if !soundtrack && !super::menu::open_detail_stop(bp, ui, f, id) {
                f.actions.push(Action::Toast(t!("Unavailable").into()));
            }
        }
        GameDetailAction::OpenController => {
            if !soundtrack && !f.app.demo {
                bp.open(Page::Controller(id), f.now);
            }
        }
        GameDetailAction::OpenGearMenu => {
            bp.open_game_gear_menu(id, f.now);
        }
        GameDetailAction::ToggleFavorite => {
            let is_fav = with_library(f.app, f.actions, |lib, _| lib.is_favorite(id)).unwrap_or(false);
            toggle_favorite_with_feedback(bp, f, id, is_fav);
        }
        GameDetailAction::SelectTab(tab) => {
            if bp.steam_detail_tab != tab {
                bp.steam_detail_tab = tab;
                super::nav_sound::play_with_policy(
                    super::nav_sound::Cue::TabSwitch,
                    bp.nav_sound_policy(f.app),
                );
            }
        }
        GameDetailAction::OpenProperties => {
            if !soundtrack {
                bp.manage.property_tab = super::steam_ui::game_menus::GamePropertiesTab::General;
                bp.open(Page::GameManage(id), f.now);
            }
        }
        GameDetailAction::OpenCompatibilityDetails => {
            if !soundtrack && !f.app.demo {
                #[cfg(target_os = "linux")]
                if installed.is_some() {
                    bp.open(Page::Compatibility(id), f.now);
                    return;
                }
                bp.manage.property_tab =
                    super::steam_ui::game_menus::GamePropertiesTab::Compatibility;
                bp.open(Page::GameManage(id), f.now);
            }
        }
        GameDetailAction::OpenFullGameStore => {
            if !f.app.demo && let Some(parent) = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id))
                .and_then(|app| super::steam_ui::gap14::demo_parent(&app.kind, id, app.parent)) {
                bp.open(Page::StoreApp(parent), f.now);
            }
        }
        GameDetailAction::OpenStorePage => {
            bp.open(Page::StoreApp(id), f.now);
        }
        GameDetailAction::OpenSupport => {
            if !f.app.demo && id != 0 && f.app.state.steam_id != 0 {
                bp.open(Page::Support(f.app.state.steam_id, Some(id)), f.now);
            }
        }
        GameDetailAction::OpenStoreShot(shot) => {
            if !soundtrack {
                open_store_shot(bp, f, id, shot);
            }
        }
        GameDetailAction::OpenMedia => {
            #[cfg(target_os = "linux")]
            if !soundtrack && !f.app.demo && id != 0 && f.app.state.steam_id as u32 != 0 {
                bp.open(Page::Media(id), f.now);
            }
        }
        GameDetailAction::OpenWorkshop => {
            if !soundtrack && id != 0 {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !f.app.demo && f.app.state.steam_id != 0 {
                    bp.open(Page::Workshop(f.app.state.steam_id, id, None), f.now);
                    return;
                }
                f.actions.push(Action::Toast(t!("Unavailable").into()));
            }
        }
        GameDetailAction::OpenCommunityNews => {
            if !soundtrack && id != 0 {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !f.app.demo
                    && let Some(owner) = super::identity::viewer(&f.app.state)
                {
                    bp.open(
                        Page::CommunityNews(owner, community_news::View::Headlines(id)),
                        f.now,
                    );
                    return;
                }
                f.actions.push(Action::Toast(t!("Unavailable").into()));
            }
        }
        GameDetailAction::OpenNewsPost(idx) => {
            open_news_from_intent(bp, ui, f, id, idx, detail_news_intent_id());
        }
        GameDetailAction::OpenCommunityHub => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !soundtrack && id != 0 { hub_reader::open(bp, f, id, hub_reader::Target::Hub); }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if id != 0 { f.actions.push(Action::Toast(t!("Unavailable").into())); }
        }
        GameDetailAction::OpenGuides => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !soundtrack && id != 0 { hub_reader::open(bp, f, id, hub_reader::Target::Guides); }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if id != 0 { f.actions.push(Action::Toast(t!("Unavailable").into())); }
        }
        GameDetailAction::OpenDiscussions => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !soundtrack && id != 0 { hub_reader::open(bp, f, id, hub_reader::Target::Discussions); }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if id != 0 { f.actions.push(Action::Toast(t!("Unavailable").into())); }
        }
    }
    ui.ctx().request_repaint();
}

pub(crate) fn build_gear_menu_model(
    bp: &mut BigPicture,
    f: &mut Frame,
    id: AppId,
) -> super::steam_ui::game_menus::GameGearMenuModel {
    use super::steam_ui::game_menus::{GameGearMenuModel, GearLocalCollectionRow};

    let is_soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, id);
    let installed = if is_soundtrack {
        music_copy(&f.app.state, &f.app.local, id).is_some()
    } else {
        bp.installation(f.app, id).is_some()
    };
    let title = f
        .app
        .state
        .app_name(id)
        .map(String::from)
        .or_else(|| bp.installation(f.app, id).map(|g| g.name.clone()))
        .unwrap_or_else(|| format!("App {id}"));
    let (favorite, hidden, private, steam_read_only_collections, steam_static_rows) = with_library(f.app, f.actions, |lib, ctx| {
        let fav = lib.is_favorite(id);
        let hid = lib.hidden_set().contains(&id);
        let static_rows = lib.bp_steam_static_rows(ctx.state, id);
        let mut readonly: Vec<_> = lib.bp_account_collection_rows(ctx.state).into_iter()
            .filter(|(_, _, members, confirmed)| !*confirmed && members.contains(&id))
            .map(|(_, name, _, _)| format!("{} · {}", name, t!("Local"))).collect();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        readonly.extend(lib.bp_dynamic_collection_sources(ctx.state).into_iter()
            .filter(|(_, row)| row.games.contains(&id)).map(|(_, row)| row.name));
        (fav, hid, Some(lib.game_is_private(id)), readonly, static_rows)
    })
    .unwrap_or_default();

    let can_move_install = !is_soundtrack && installed && f.app.local.libraries.len() > 1;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let has_multiple_copies = !is_soundtrack && bp.slot.active(id);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let has_multiple_copies = false;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (can_manage_local_collections, local_collections) = if !f.app.demo && f.app.state.steam_id != 0 {
        let rows = bp
            .local_groups
            .local_collection_entries(f.app.state.steam_id, id)
            .into_iter()
            .map(|(group_key, name, count, is_member)| GearLocalCollectionRow {
                group_key,
                name,
                count,
                is_member,
            })
            .collect();
        (true, rows)
    } else {
        (false, Vec::new())
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (can_manage_local_collections, local_collections): (bool, Vec<GearLocalCollectionRow>) =
        (false, Vec::new());

    // Preview is valid with the default mapping; reset is only meaningful for an override.
    let can_manage_controller_defaults = cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && !is_soundtrack && !f.app.demo && id != 0
        && !f.app.exiting && f.app.state.account != "demo" && model::account_id(f.app.state.steam_id) != 0
        && f.app.state.phase == client::state::Phase::LoggedIn;
    GameGearMenuModel {
        detail_gear: bp.is_steam_skin() && !bp.in_game() && !is_soundtrack
            && matches!(bp.page(), Page::Game(app) if app == id)
            && !bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints),
        gap6_keyboard_play: None,
        app_id: id,
        title,
        is_soundtrack,
        installed,
        favorite,
        hidden,
        private: private.filter(|_| !f.app.demo && id != 0),
        can_open_controller: !is_soundtrack && !f.app.demo && id != 0,
        can_manage_controller_defaults,
        can_reset_controller_defaults: can_manage_controller_defaults && client::app_binding(id) != client::BindingChoice::Auto,
        can_move_install,
        has_multiple_copies,
        can_manage_local_collections,
        local_collections,
        steam_account: f.app.state.steam_id,
        steam_static_rows,
        steam_read_only_collections,
    }
}

/// A menu entry labelled Play must never fall through to Install, Update, Stop
/// or Cancel. Resolve with the same live-copy policy used on the detail page.
pub(crate) fn gap6_can_play(bp: &mut BigPicture, f: &mut Frame, id: AppId) -> bool {
    if !detail_catalog_license(&f.app.state,id) || id == 0 || bp.in_game() || f.app.demo || f.app.exiting || f.app.state.playing.is_some()
        || f.app.state.launching.is_some() || is_soundtrack_app(&f.app.state, &f.app.local, id) {
        return false;
    }
    let Some(copy) = bp.installation(f.app, id).cloned() else { return false; };
    with_library(f.app, f.actions, |lib,cx| lib.action_for_copy(cx,id,Some(&copy)))
        .is_some_and(|action| reconcile_detail_download_action(action, &f.app.state, id) == MainAction::Play)
}

pub(crate) fn apply_gear_menu_action(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    action: super::steam_ui::game_menus::GameGearAction,
) {
    use super::steam_ui::game_menus::{GameGearAction, GamePropertiesTab};

    match action {
        GameGearAction::PlayReadyCopy(id) => {
            if gap6_can_play(bp, f, id) {
                dispatch_game_detail_action(bp, ui, f, id, super::steam_ui::detail::GameDetailAction::PrimaryCta, None);
            }
        }
        GameGearAction::ToggleFavorite(id) => {
            let is_fav = with_library(f.app, f.actions, |lib, _| lib.is_favorite(id)).unwrap_or(false);
            toggle_favorite_with_feedback(bp, f, id, is_fav);
        }
        GameGearAction::ToggleLocalCollection { app_id, group_key, member } => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let owner = f.app.state.steam_id;
                match bp.local_groups.toggle_local_membership(owner, group_key, app_id, member) {
                    Ok(()) => {
                        bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
                    }
                    Err(msg) => {
                        f.actions.push(Action::Toast(msg.to_owned()));
                    }
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let _ = (app_id, group_key, member);
        }
        GameGearAction::OpenLocalCollectionsManager(id) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !f.app.demo && f.app.state.steam_id != 0 {
                bp.open(Page::LocalCollections(f.app.state.steam_id, id), f.now);
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let _ = id;
        }
        GameGearAction::BrowseLocalFiles(id) => {
            let dir = if is_soundtrack_app(&f.app.state, &f.app.local, id) {
                music_copy(&f.app.state, &f.app.local, id).map(|g| g.install_dir)
            } else {
                bp.installation(f.app, id).map(|g| g.install_dir.clone())
            };
            if let Some(path) = dir {
                local::open_folder(&path);
            }
        }
        GameGearAction::OpenMoveInstall(id) => {
            if !is_soundtrack_app(&f.app.state, &f.app.local, id) {
                bp.manage.property_tab = GamePropertiesTab::InstalledFiles;
                bp.open(Page::GameManage(id), f.now);
            }
        }
        GameGearAction::OpenChooseInstalledCopy(id) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if bp.slot.active(id) {
                bp.slot.retire();
                bp.focus.pause_frame();
                bp.focus.current = None;
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let _ = id;
        }
        GameGearAction::ToggleHidden(id) => {
            with_library(f.app, f.actions, |lib, cx| lib.toggle_hidden(cx, id));
            bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
        }
        GameGearAction::TogglePrivate(id) => {
            if !is_soundtrack_app(&f.app.state, &f.app.local, id) {
                with_library(f.app, f.actions, |lib, _| lib.toggle_game_private(id));
                bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
            }
        }
        GameGearAction::OpenControllerLayout(id) => {
            if !f.app.demo && id != 0 && !is_soundtrack_app(&f.app.state, &f.app.local, id) {
                bp.open(Page::Controller(id), f.now);
            }
        }
        GameGearAction::OpenUninstallConfirm(id) => {
            if !is_soundtrack_app(&f.app.state, &f.app.local, id) {
                if let Some(game) = bp.installation(f.app, id).filter(|game| game.app_id == id) {
                    let request = super::manage::GearUninstallRequest::for_copy(f.app.state.steam_id, game);
                    bp.open_gear_uninstall_review(request, f.now);
                } else {
                    // The copy vanished before the menu action was consumed.
                    bp.open(Page::GameManage(id), f.now);
                }
                ui.ctx().request_repaint();
            }
        }
        GameGearAction::OpenProperties(id, tab) => {
            if !is_soundtrack_app(&f.app.state, &f.app.local, id) {
                bp.manage.property_tab = tab;
                bp.open(Page::GameManage(id), f.now);
            }
        }
        GameGearAction::OpenStorePage(id) => {
            bp.open(Page::StoreApp(id), f.now);
        }
        GameGearAction::OpenSupport(id) => {
            if !f.app.demo && id != 0 && f.app.state.steam_id != 0 {
                bp.open(Page::Support(f.app.state.steam_id, Some(id)), f.now);
            }
        }
    }
    ui.ctx().request_repaint();
}

fn game(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    if bp.is_steam_skin() {
        let model = build_game_detail_model(bp, ui, f, id);
        let (height, action) = super::steam_ui::detail::draw(bp, ui, f, top, &model);
        if let Some(act) = action {
            apply_game_detail_action(bp, ui, f, id, act);
            if bp.page() != Page::Game(id) || bp.steam_detail_tab != super::steam_ui::detail::DetailTab::YourStuff {
                clear_game_notes(ui.ctx());
            }
        }
        return height;
    }
    let s = f.s;
    bp.bg_want = Some(id);
    let soundtrack = is_soundtrack_app(&f.app.state, &f.app.local, id);
    let notes = observe_game_notes(ui, (!soundtrack).then(|| game_notes_scope(bp, f.app, id, false)).flatten());
    let soundtrack_copy = soundtrack.then(|| music_copy(&f.app.state, &f.app.local, id)).flatten();
    let installed = if soundtrack {
        soundtrack_copy.clone()
    } else {
        bp.installation(f.app, id).cloned()
    };
    let name = f
        .app
        .state
        .app_name(id)
        .map(String::from)
        .or_else(|| installed.as_ref().map(|g| g.name.clone()))
        .or_else(|| f.app.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.clone()))
        .unwrap_or_default();

    let left = f.view.left() + f.pad;
    let right = f.view.right() - f.pad;
    let mut y = {
        let (k, dy) = appear_motion(ui, bp, 0, f.app.prefs.bigpicture_instant_menus);
        let logo = Rect::from_min_size(pos2(left, top + 70.0 * s + dy * s), vec2(620.0 * s, 230.0 * s));
        let c = paint::faded(ui, logo.expand(20.0 * s), k);
        if !w::paint_contain(&c, logo, &art::logo(id), Align2::LEFT_BOTTOM) {
            paint::wrapped(c.painter(), pos2(logo.left(), logo.bottom() - 130.0 * s), &name, w::font_bold(58.0 * s), Color32::WHITE, 900.0 * s, 2);
        }
        top + 350.0 * s
    };

    // Buttons (wrap cleanly on 1280×800 handheld widths).
    let is_fav = with_library(f.app, f.actions, |lib, _| lib.is_favorite(id)).unwrap_or(false);
    if f.x {
        toggle_favorite_with_feedback(bp, f, id, is_fav);
    }
    let place_btn = |bp: &mut BigPicture, ui: &Ui, f: &Frame, btn_id: Id, ic: &str, lbl: &str, k: Kind, x: &mut f32, y: &mut f32| -> bool {
        let wdt = paint::pill_width(ui, true, lbl, s);
        if *x > left && *x + wdt > right {
            *x = left;
            *y += 84.0 * s;
        }
        let (r, hit) = button(bp, ui, f, btn_id, pos2(*x, *y), 0.0, Some(ic), lbl, k, None);
        *x = r.right() + 18.0 * s;
        hit.activated
    };

    if soundtrack {
        // Soundtracks are audio content, not launchable games. Never invoke
        // Play, Install, Launch preview, Compatibility, Controller, or Manage.
        let primary = soundtrack_primary_action(soundtrack_copy.is_some());
        let (label, icon) = match primary {
            SoundtrackAction::BrowseFiles => (t!("Browse files"), icons::FOLDER),
            SoundtrackAction::StorePage => (t!("Store page"), icons::STORE),
        };
        let main_id = Id::unique(("bp-game-main", id));
        bp.preferred = Some(main_id);
        let (b, main) = button(bp, ui, f, main_id, pos2(left, y), 260.0 * s, Some(icon), label, Kind::Primary, None);
        if main.activated {
            match primary {
                SoundtrackAction::BrowseFiles => {
                    if let Some(copy) = &soundtrack_copy {
                        local::open_folder(&copy.install_dir);
                    }
                }
                SoundtrackAction::StorePage => bp.open(Page::StoreApp(id), f.now),
            }
        }
        let mut x = b.right() + 18.0 * s;
        if place_btn(
            bp,
            ui,
            f,
            Id::unique(("bp-game-fav", id)),
            icons::STAR,
            if is_fav { t!("Favorited") } else { t!("Favorite") },
            if is_fav { Kind::Primary } else { Kind::Secondary },
            &mut x,
            &mut y,
        ) {
            toggle_favorite_with_feedback(bp, f, id, is_fav);
        }
        if primary != SoundtrackAction::StorePage
            && place_btn(bp, ui, f, Id::unique(("bp-game-store", id)), icons::STORE, t!("Store page"), Kind::Secondary, &mut x, &mut y)
        {
            bp.open(Page::StoreApp(id), f.now);
        }
        if !f.app.demo && id != 0 && f.app.state.steam_id != 0
            && place_btn(bp, ui, f, Id::unique(("bp-game-support", id)), icons::INFO, t!("Support"), Kind::Secondary, &mut x, &mut y)
        {
            bp.open(Page::Support(f.app.state.steam_id, Some(id)), f.now);
        }
        y += 72.0 * s + 36.0 * s;
        if let Some(copy) = &soundtrack_copy {
            y = paint::wrapped(
                ui.painter(),
                pos2(left, y),
                &copy.install_dir.display().to_string(),
                w::font(19.0 * s),
                f.t.text_dim,
                right - left,
                usize::MAX,
            )
            .bottom()
                + 14.0 * s;
        }
        y = paint::wrapped(
            ui.painter(),
            pos2(left, y),
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            w::font(19.0 * s),
            f.t.text_dim,
            right - left,
            usize::MAX,
        )
        .bottom()
            + 24.0 * s;
        let mut facts: Vec<(String, String)> = vec![(t!("Type").into(), t!("Soundtracks").into())];
        if let Some(copy) = &soundtrack_copy {
            facts.push((t!("Size").into(), ui::bytes(copy.size_on_disk)));
        }
        let p = ui.painter().clone();
        let mut fx = left;
        for (label, value) in &facts {
            p.text(pos2(fx, y), Align2::LEFT_TOP, label.to_uppercase(), w::font_bold(15.0 * s), f.t.text_faint);
            let r = p.text(pos2(fx, y + 26.0 * s), Align2::LEFT_TOP, value, w::font_semibold(28.0 * s), f.t.text);
            fx = r.right().max(fx + 180.0 * s) + 60.0 * s;
        }
        y += 90.0 * s;
        if let Some(copy) = &soundtrack_copy {
            let album = cached_soundtrack_album(ui, id, &copy.install_dir);
            if let Some(album) = album.as_ref()
                && !album.is_empty()
            {
                let track_w = (right - left).min(960.0 * s);
                for (idx, track) in album.tracks.iter().take(24).enumerate() {
                    let row_h = (48.0 * s).max(44.0);
                    let row = Rect::from_min_size(pos2(left, y), vec2(track_w, row_h));
                    let rad = paint::radius(8.0 * s);
                    p.rect_filled(row, rad, f.t.surface);
                    let num = track.track_number.unwrap_or((idx + 1) as u32);
                    let left_label = format!("{num:02}.  {}", track.title);
                    let meta = format!("{}  ·  {}", track.format.extension().to_uppercase(), ui::bytes(track.size_bytes));
                    paint::line(
                        &p,
                        pos2(row.left() + 16.0 * s, row.center().y),
                        Align2::LEFT_CENTER,
                        &left_label,
                        w::font_semibold(18.0 * s),
                        f.t.text,
                        (track_w - 180.0 * s).max(100.0),
                    );
                    paint::line(
                        &p,
                        pos2(row.right() - 16.0 * s, row.center().y),
                        Align2::RIGHT_CENTER,
                        &meta,
                        w::font(16.0 * s),
                        f.t.text_dim,
                        150.0 * s,
                    );
                    y = row.bottom() + 8.0 * s;
                }
            }
        }
        return y - top + 40.0 * s;
    }

    let action = with_library(f.app, f.actions, |lib, cx| lib.action_for_copy(cx, id, installed.as_ref())).unwrap_or(MainAction::StorePage);
    let action = reconcile_detail_download_action(action, &f.app.state, id);
    if f.y {
        bp.open(Page::GameManage(id), f.now);
    }
    let target = game_button(bp.in_game(), f.app.state.playing, id, action);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shared_job = bp.slot.active(id) && matches!(action, MainAction::Busy { .. } | MainAction::Finishing);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let shared_job = false;
    let preparation = f.app.launch_progress.for_app(id);
    let preparing = client::STANDALONE_ARM && action == MainAction::Preparing && target == GameButton::Normal;
    let cancel_scope = detail_cancel_scope(&f.app.state, installed.as_ref(),
        preparing && preparation == crate::launch_popup::Preparation::Local && !f.app.demo);
    let cancel_launch = cancel_scope.is_some();
    let (label, icon, kind, progress) = if cancel_launch {
        (t!("Cancel launch").to_owned(), icons::X, Kind::Secondary, None)
    } else if shared_job {
        (t!("Downloads").to_owned(), icons::DOWNLOAD, Kind::Secondary, None)
    } else { main_button(action, target, preparation == crate::launch_popup::Preparation::Steam) };
    let main_id = Id::unique(("bp-game-main", id));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let main_id = launch_action_id(main_id, action, target, cancel_scope);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let main_id = if cancel_launch {
        main_id.with(installed.as_ref().map(|g| (&g.install_dir, &g.library)))
    } else { main_id };
    bp.preferred = Some(main_id);
    let (b, main) = button(bp, ui, f, main_id, pos2(left, y), 260.0 * s, Some(icon), &label, kind, progress);
    if main.activated && (!preparing || cancel_launch) {
        if shared_job {
            bp.open(Page::Tab(Tab::Downloads), f.now);
            return y - top + 100.0 * s;
        }
        if cancel_launch {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let (Some(original), Some(copy)) = (cancel_scope, installed.as_ref())
                && f.app.state.accepts_pending_launch_cancel_for_copy(&original, copy)
            {
                f.app.client.send(Command::cancel_launch(original));
            }
        } else if target == GameButton::Resume {
            bp.leave(ui.ctx());
        } else if target == GameButton::CurrentGameMenu {
            bp.open_menu(f.now);
        } else if matches!(action, MainAction::DownloadIssue { .. }) {
            bp.open(Page::Tab(Tab::Downloads), f.now);
            return y - top + 100.0 * s;
        } else if action == MainAction::StorePage {
            bp.open(Page::StoreApp(id), f.now);
        } else if action == MainAction::Install {
            // Like Steam: size, where, and a shortcut, before anything starts.
            bp.install = None;
            bp.open(Page::Install(id), f.now);
        } else {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let Ok(volume) = bp.slot.volume_for_action(f.app, id, action) else {
                bp.slot.retire();
                f.actions.push(extensions::Action::Toast(t!("Storage changed. Select the library again.").into()));
                ui.ctx().request_repaint();
                return y - top + 100.0 * s;
            };
            with_library(f.app, f.actions, |lib, cx| {
                lib.run_copy_action_on(
                    cx, id, installed.clone(),
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    volume,
                )
            });
        }
    }
    let mut x = b.right() + 18.0 * s;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.slot.active(id) && place_btn(bp, ui, f, Id::unique(("bp-change-copy", id)), icons::DRIVES,
        t!("Choose an installed copy"), Kind::Secondary, &mut x, &mut y)
    {
        bp.slot.retire();
        bp.focus.pause_frame();
        bp.focus.current = None;
        ui.ctx().request_repaint();
        return y - top + 100.0 * s;
    }
    if let MainAction::Busy { verifying, .. } = action
        && !shared_job && place_btn(bp, ui, f, Id::unique(("bp-game-cancel", id, verifying)), icons::X, t!("Cancel"), Kind::Secondary, &mut x, &mut y)
    {
        cancel_transfer(bp, ui, f, id, verifying);
    }
    if place_btn(bp, ui, f, Id::unique(("bp-game-manage", id)), icons::SLIDERS, t!("Manage"), Kind::Secondary, &mut x, &mut y) {
        bp.open(Page::GameManage(id), f.now);
    }
    if place_btn(
        bp,
        ui,
        f,
        Id::unique(("bp-game-fav", id)),
        icons::STAR,
        if is_fav { t!("Favorited") } else { t!("Favorite") },
        if is_fav { Kind::Primary } else { Kind::Secondary },
        &mut x,
        &mut y,
    ) {
        toggle_favorite_with_feedback(bp, f, id, is_fav);
    }
    if action != MainAction::StorePage
        && place_btn(bp, ui, f, Id::unique(("bp-game-store", id)), icons::STORE, t!("Store page"), Kind::Secondary, &mut x, &mut y)
    {
        bp.open(Page::StoreApp(id), f.now);
    }
    #[cfg(target_os = "linux")]
    let transferring = matches!(action, MainAction::Busy { .. });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let transferring = transferring || action == MainAction::Finishing;
    #[cfg(target_os = "linux")]
    if installed.is_some()
        && !f.app.demo
        && !transferring
        && place_btn(bp, ui, f, Id::unique(("bp-game-compatibility", id)), icons::GEAR, t!("Compatibility"), Kind::Secondary, &mut x, &mut y)
    {
        bp.open(Page::Compatibility(id), f.now);
    }
    if installed.is_some()
        && !f.app.demo
        && place_btn(bp, ui, f, Id::unique(("bp-game-controller", id)), icons::CONTROLLER, t!("Controller"), Kind::Secondary, &mut x, &mut y)
    {
        bp.open(Page::Controller(id), f.now);
    }
    if !f.app.demo && id != 0 && f.app.state.steam_id != 0
        && place_btn(bp, ui, f, Id::unique(("bp-game-support", id)), icons::INFO, t!("Support"), Kind::Secondary, &mut x, &mut y)
    {
        bp.open(Page::Support(f.app.state.steam_id, Some(id)), f.now);
    }
    #[cfg(target_os = "linux")]
    if !f.app.demo && id != 0 && f.app.state.steam_id as u32 != 0
        && place_btn(bp, ui, f, Id::unique(("bp-game-media", id)), icons::CAMERA, t!("Screenshots"), Kind::Secondary, &mut x, &mut y)
    {
        bp.open(Page::Media(id), f.now);
    }
    // Per-game news (Steam Deck's game page "News" entry) reuses the
    // community news headline reader so offline/cache/error states match.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo
        && id != 0
        && let Some(owner) = super::identity::viewer(&f.app.state)
        && place_btn(bp, ui, f, Id::unique(("bp-game-news", id)), icons::NOTE, t!("News"), Kind::Secondary, &mut x, &mut y)
    {
        bp.open(Page::CommunityNews(owner, community_news::View::Headlines(id)), f.now);
    }
    y += 72.0 * s + 44.0 * s;

    if let Some(issue_sub) = detail_download_issue_subtitle(action, &f.app.state, id) {
        let accent = if matches!(action, MainAction::DownloadIssue { failed: true, .. }) {
            f.t.away
        } else {
            f.t.text_dim
        };
        y = paint::wrapped(
            ui.painter(),
            pos2(left, y),
            issue_sub,
            w::font_medium(20.0 * s),
            accent,
            (right - left).max(120.0),
            3,
        )
        .bottom()
            + 16.0 * s;
    }

    if !f.app.demo {
        if let Some(badge) = super::identity::borrowed_badge(&f.app.state, id) {
            let pill_text = format!("{} {}", icons::USERS, badge.pill);
            let pill_fg = if badge.busy { f.t.away } else { f.t.accent };
            let pill_r = paint::badge(
                ui.painter(),
                pos2(left, y),
                Align2::LEFT_TOP,
                &pill_text,
                s,
                Color32::from_black_alpha(180),
                pill_fg,
            );
            let detail_x = pill_r.right() + 14.0 * s;
            let detail_r = paint::wrapped(
                ui.painter(),
                pos2(detail_x, y + 3.0 * s),
                &badge.detail,
                w::font_medium(20.0 * s),
                f.t.text_dim,
                (right - detail_x).max(120.0 * s),
                2,
            );
            y = pill_r.bottom().max(detail_r.bottom()) + 14.0 * s;
        }
        if let Some(conflict) = super::identity::conflict_notice(&f.app.state, id) {
            let accent = if conflict.blocked { f.t.danger } else { f.t.away };
            let notice_w = (right - left).min(960.0 * s);
            let pad_x = 18.0 * s;
            let pad_y = 14.0 * s;
            let inner_w = (notice_w - pad_x * 2.0).max(160.0 * s);
            let header = format!("{}  {}", icons::WARNING, conflict.title);
            let title_galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                header,
                w::font_bold(20.0 * s),
                accent,
                inner_w,
            ));
            let body_galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                conflict.detail,
                w::font(19.0 * s),
                f.t.text,
                inner_w,
            ));
            let title_h = title_galley.size().y;
            let card_h = pad_y * 2.0 + title_h + 6.0 * s + body_galley.size().y;
            let card = Rect::from_min_size(pos2(left, y), vec2(notice_w, card_h));
            ui.painter().rect_filled(card, paint::radius(12.0 * s), accent.gamma_multiply(0.16));
            ui.painter().rect_stroke(
                card,
                paint::radius(12.0 * s),
                egui::Stroke::new(1.5 * s, accent.gamma_multiply(0.65)),
                egui::StrokeKind::Inside,
            );
            ui.painter().galley(pos2(card.left() + pad_x, card.top() + pad_y), title_galley, accent);
            ui.painter().galley(
                pos2(card.left() + pad_x, card.top() + pad_y + title_h + 6.0 * s),
                body_galley,
                f.t.text,
            );
            y = card.bottom() + 18.0 * s;
        }
    }

    if client::STANDALONE_ARM && !f.app.demo
        && let Some(game) = &installed
        && let Some(app) = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id)).filter(|app| !app.is_dlc())
    {
        // The same installation as Library::run_main_action. Never wait for a filesystem scan here.
        let mode = client::launch_mode_peek(app, &game.install_dir);
        let hint = crate::builtin::library::launch_hint::preview(mode.as_ref());
        let text = format!("{} · {}", t!("Launch preview"), hint);
        let note = paint::wrapped(ui.painter(), pos2(left, y), &text, w::font(20.0 * s), f.t.text_dim, right - left, usize::MAX);
        y = note.bottom() + 18.0 * s;
        #[cfg(target_os = "linux")]
        if let Some(missing_tool) = detect_missing_compat_tool(mode.as_ref())
            && !bp.in_game()
            && f.app.state.launching.is_none()
            && f.app.state.playing.is_none()
        {
            let reset_key = Id::unique(("bp-game-reset-compat", f.app.state.steam_id, id));
            let reset_rect = Rect::from_min_size(
                pos2(left, y),
                vec2((right - left).min(950.0 * s), (56.0 * s).max(44.0)),
            );
            let reset_hit = compact_row(
                bp,
                ui,
                f,
                reset_key,
                reset_rect,
                icons::REFRESH,
                t!("Reset compatibility preference"),
                &missing_tool,
            );
            y = reset_rect.bottom() + 16.0 * s;
            if reset_hit.activated
                && ui.is_enabled()
                && !bp.launch_dialog
                && bp.menu.is_none()
                && bp.quick_access.is_none()
                && super::handoff::focused(ui.ctx())
            {
                match client::runtime_config::set_compat_tool(id, None) {
                    Ok(_) => {
                        bp.compat_cache = None;
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            client::odin_display::forget_launch_preview(id, &game.install_dir);
                            bp.odin_display_cache = None;
                        }
                        let _ = client::launch_mode_peek(app, &game.install_dir);
                        f.actions.push(Action::Toast(t!("Reset compatibility preference").into()));
                        ui.ctx().request_repaint();
                    }
                    Err(err) => {
                        f.actions.push(Action::Toast(compat_tool_save_error(&err)));
                    }
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if action == MainAction::Play && !bp.in_game() && f.app.state.launching.is_none() && f.app.state.playing.is_none() {
            // An external library or a missing tool can return while the cached
            // preview still reports the previous failure. Never retry Play here.
            let key = Id::unique(("bp-check-launch", f.app.state.steam_id, id, &game.install_dir));
            let rect = Rect::from_min_size(pos2(left, y), vec2((right - left).min(950.0 * s), 56.0 * s));
            let hit = compact_row(bp, ui, f, key, rect, icons::REFRESH, t!("Refresh launch preview without starting"), "");
            y = rect.bottom() + 16.0 * s;
            if hit.activated && ui.is_enabled() && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
                && super::handoff::focused(ui.ctx())
            {
                client::odin_display::forget_launch_preview(id, &game.install_dir);
                bp.compat_cache = None;
                bp.odin_display_cache = None;
                // Start the same bounded preview read now. One deferred paint
                // lets idle pages pick up the result without a polling loop.
                let _ = client::launch_mode_peek(app, &game.install_dir);
                f.actions.push(Action::Toast(t!("Launch preview refreshed").into()));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
            if hit.focused {
                let advice = t!("If the launcher closed early, check the library drive and Compatibility. For x86 Linux games, also check FEX and guest libraries. Press Play to retry.");
                y = paint::wrapped(ui.painter(), pos2(left, y), advice, w::font(19.0 * s), f.t.text_dim, right - left, usize::MAX).bottom() + 18.0 * s;
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.slot.active(id) && let Some(game) = &installed {
        y = paint::wrapped(ui.painter(), pos2(left, y), &game.install_dir.display().to_string(),
            w::font(19.0 * s), f.t.text_dim, right - left, usize::MAX).bottom() + 12.0 * s;
    }
    // Facts.
    let history = crate::offline_ui::play_history(&f.app.state, &f.app.local.accounts, id, installed.as_ref());
    let mut facts: Vec<(String, String)> = Vec::new();
    let played: String = if history.never { t!("None yet").into() } else {
        history.minutes.map(ui::playtime).unwrap_or_else(|| "—".into())
    };
    facts.push((t!("Play time").into(), played.clone()));
    facts.push((t!("Last played").into(), history.last_label()));
    if let Some(g) = &installed {
        facts.push((t!("Size").into(), ui::bytes(g.size_on_disk)));
    }
    let achievements = f.app.state.achievements.get(&id).copied().or_else(|| match f.app.state.achievement_list.get(&id) {
        Some(Ok(list)) if !list.is_empty() => Some((list.iter().filter(|a| a.unlocked).count() as u32, list.len() as u32)),
        _ => None,
    });
    if let Some((got, total)) = achievements.filter(|a| a.1 > 0) {
        facts.push((t!("Achievements").into(), format!("{got} / {total}")));
    }
    let p = ui.painter().clone();
    {
        let mut x = f.view.left() + f.pad;
        for (label, value) in &facts {
            p.text(pos2(x, y), Align2::LEFT_TOP, label.to_uppercase(), w::font_bold(15.0 * s), f.t.text_faint);
            let r = p.text(pos2(x, y + 26.0 * s), Align2::LEFT_TOP, value, w::font_semibold(28.0 * s), f.t.text);
            x = r.right().max(x + 180.0 * s) + 60.0 * s;
        }
        if let Some((got, total)) = achievements.filter(|a| a.1 > 0) {
            let r = Rect::from_min_size(pos2(x - 40.0 * s, y + 38.0 * s), vec2(220.0 * s, 8.0 * s));
            paint::bar(ui, &f.t, r, got as f32 / total as f32, false);
        }
        y += 100.0 * s;
    }

    let cached = f.app.state.achievement_list.get(&id);
    let list = match cached {
        Some(Ok(list)) => list.clone(),
        _ => Vec::new(),
    };
    let can_load = id != 0 && f.app.state.steam_id != 0 && !f.app.demo && f.app.state.online();
    let failed = matches!(cached, Some(Err(_))) || (cached.is_some() && f.app.state.achievement_refresh_failed.contains(&id));
    if cached.is_none() && can_load && bp.asked.insert(id) {
        f.app.client.send(Command::LoadAchievements { app_id: id, language: i18n::language().steam_name().into() });
    }
    let message = match cached {
        _ if can_load && bp.asked.contains(&id) => Some(t!("Loading achievements…")),
        Some(Err(_)) => Some(t!("Couldn't load your achievements.")),
        Some(Ok(_)) if failed => Some(t!("Couldn't refresh achievements. Showing previous results.")),
        Some(Ok(rows)) if rows.is_empty() => Some(t!("This game has no achievements.")),
        _ => None,
    };
    if let Some(message) = message {
        paint::line(&p, pos2(left, y), Align2::LEFT_TOP, message, w::font(20.0 * s), f.t.text_dim, right - left);
        y += 36.0 * s;
        if failed && can_load && !bp.asked.contains(&id) {
            let (_, hit) = button(bp, ui, f, Id::unique(("bp-ach-retry", id)), pos2(left, y), 0.0, Some(icons::REFRESH), t!("Try again"), Kind::Secondary, None);
            if hit.activated && bp.asked.insert(id) {
                f.app.client.send(Command::LoadAchievements { app_id: id, language: i18n::language().steam_name().into() });
            }
            y += 90.0 * s;
        }
    }
    if let Some(GameNotesSnapshot { read: GameNotesRead::Ready(doc), .. }) = notes
        && bp.page() == Page::Game(id)
        && game_notes_scope(bp, f.app, id, false).is_some()
    {
        let note_rows = game_notes_ordered_rows(&doc);
        if let Some(first) = note_rows.first() {
            let label = if first.title.trim().is_empty() { &first.body } else { &first.title };
            let summary = game_note_summary(label);
            if !summary.is_empty() {
                let header = format!("{}  {} ({})", icons::NOTE, t!("Game notes"), note_rows.len());
                paint::line(
                    &p,
                    pos2(left, y),
                    Align2::LEFT_TOP,
                    &header,
                    w::font_semibold(19.0 * s),
                    f.t.text,
                    (right - left).max(120.0),
                );
                y += 28.0 * s;
                y = paint::wrapped(
                    &p,
                    pos2(left, y),
                    &summary,
                    w::font(18.0 * s),
                    f.t.text_dim,
                    (right - left).max(120.0),
                    2,
                )
                .bottom()
                    + 18.0 * s;
            }
        }
    }
    if !list.is_empty() {
        y += 10.0 * s;
        heading(ui, f, &mut y, t!("Achievements"));
        let mut list = list;
        // Unlocked first, newest first; then the rest, most common first.
        list.sort_by(|a, b| b.unlocked.cmp(&a.unlocked).then(b.unlock_time.cmp(&a.unlock_time)).then(b.global_percent.total_cmp(&a.global_percent)));
        let tile = vec2(120.0 * s, 120.0 * s);
        let tiles = shelf(bp, ui, f, &mut y, "achievements", list.len(), tile, |i| Id::unique(("bp-ach", i)));
        let mut focused = None;
        let reduced_motion = f.app.prefs.bigpicture_instant_menus;
        let steam_skin = is_steam_skin(ui.ctx());
        let tile_r = if steam_skin { 2.0 * s } else { 12.0 * s };
        for (i, r, hit) in tiles {
            let a = &list[i];
            let shown = if reduced_motion { r } else { paint::grow(r, 1.0 + (if steam_skin { 0.04 } else { 0.08 }) * hit.glow) };
            if !steam_skin {
                paint::shadow(ui.painter(), shown, tile_r, s, 0.4 + 0.6 * hit.glow, Color32::from_black_alpha(200));
            }
            let url = if a.unlocked { &a.icon } else { &a.icon_gray };
            if !w::paint_cover(ui, shown, url, paint::radius(tile_r)) {
                if url.is_empty() || w::image_state(ui, url) == w::ImageState::Missing {
                    ui.painter().rect_filled(shown, paint::radius(tile_r), if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_6 } else { f.t.raised });
                    ui.painter().text(shown.center(), Align2::CENTER_CENTER, icons::TROPHY, w::font(48.0 * s), if a.unlocked { f.t.away } else { f.t.text_faint });
                } else {
                    paint::skeleton(ui, &f.t, shown, paint::radius(tile_r));
                }
            }
            if !a.unlocked {
                ui.painter().rect_filled(shown, paint::radius(tile_r), Color32::from_black_alpha(90));
            }
            if hit.focused {
                if steam_skin {
                    bp.focus.hide_ring();
                    ui.painter().rect_stroke(
                        shown,
                        paint::radius(tile_r),
                        egui::Stroke::new((2.0 * s).max(1.5), super::steam_skin::SpPalette::FOCUS_BG),
                        egui::StrokeKind::Inside,
                    );
                } else {
                    bp.focus.ring_around(shown, 12.0 * s);
                }
                focused = Some(a.clone());
            }
        }
        y += 22.0 * s;
        if let Some(a) = focused {
            let hidden = a.hidden && !a.unlocked;
            let desc = if hidden { t!("Hidden until you unlock it").to_string() } else { a.description.clone() };
            let rarity = t!("{pct}% of players have this", pct = format!("{:.1}", a.global_percent));
            let when = if a.unlocked && a.unlock_time > 0 { format!("{}   ·   {rarity}", t!("Unlocked {date}", date = ui::date(a.unlock_time))) } else { rarity };
            let title = if hidden { t!("Hidden achievement") } else { a.name.as_str() };
            p.text(pos2(f.view.left() + f.pad, y), Align2::LEFT_TOP, title, w::font_bold(24.0 * s), f.t.text);
            paint::line(&p, pos2(f.view.left() + f.pad, y + 34.0 * s), Align2::LEFT_TOP, &format!("{when}   ·   {desc}"), w::font(19.0 * s), f.t.text_dim, f.view.width() - 2.0 * f.pad);
        } else {
            let unlocked = list.iter().filter(|a| a.unlocked).count();
            p.text(pos2(f.view.left() + f.pad, y), Align2::LEFT_TOP, t!("{n} of {total} unlocked", n = unlocked, total = list.len()), w::font(19.0 * s), f.t.text_dim);
        }
        y += 80.0 * s;
    }
    y - top + 40.0 * s
}

#[cfg(target_os = "linux")]
fn compatibility_choices<'a>(native: Option<(bool, bool)>, default: Option<&str>, builds: &'a [(String, String)]) -> Vec<(Option<&'a str>, String)> {
    let mut choices = vec![(None, t!("Automatic").to_string())];
    if let Some((_, windows)) = native {
        choices.push((Some(client::NATIVE), t!("Native (Linux)").to_string()));
        if !windows {
            return choices;
        }
        if let Some(tool) = default {
            choices.push((Some(client::DEFAULT_PROTON), t!("Default Proton ({tool})", tool = tool)));
        }
    }
    choices.extend(builds.iter().map(|(name, label)| (Some(name.as_str()), label.clone())));
    choices
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod runtime_choice;

#[cfg(any(test, target_os = "linux"))]
fn compat_tool_save_error(err: &impl std::fmt::Display) -> String {
    t!("Compatibility tool could not be saved: {err}", err = err.to_string())
}

#[cfg(target_os = "linux")]
fn compatibility_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    use super::steam_skin::SpPalette;
    use super::steam_ui::primitives::{sp_section_header, sp_warning_callout};
    let s = f.s;
    let left = f.view.left() + f.pad;
    let mut y = top + 24.0 * s;
    let steam_skin = is_steam_skin(ui.ctx());
    if steam_skin {
        // Align with `tb1d2.properties.compatibility`: `#1A1C21` PagedSettingsDialog right-pane surface.
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * s)),
        );
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
    }
    heading(ui, f, &mut y, t!("Compatibility"));
    if is_soundtrack_app(&f.app.state, &f.app.local, id) {
        empty(
            bp,
            ui,
            f,
            y,
            icons::FOLDER,
            t!("Soundtracks"),
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            None,
        );
        return y - top + 320.0 * s;
    }
    let Some(installed) = bp.installation(f.app, id) else {
        if bp.is_steam_skin() && !bp.in_game() && !f.app.demo && !f.app.exiting && id != 0
            && f.app.state.phase == client::state::Phase::LoggedIn
            && f.app.state.steam_id != 0 && f.app.state.account != "demo"
            && let Some(owned) = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id))
                .filter(|a| a.app_id == id && !a.is_dlc()).cloned()
        {
            let width = f.view.width() - 2.0*f.pad;
            let busy = f.app.state.playing == Some(id) || f.app.state.launching == Some(id)
                || f.app.state.download_held(id);
            super::manage::runtime_ui_show(bp, ui, f, id, None, Some(&owned), busy, &mut y, left, width, true);
            return y - top + 24.0*s;
        }
        empty(bp, ui, f, y, icons::WARNING, t!("Game is not installed"), "", None);
        return y - top + 320.0 * s;
    };
    bp.bg_want = Some(id);
    let name = f.app.state.app_name(id).unwrap_or(&installed.name);
    let width = f.view.width() - 2.0 * f.pad;
    let title_col = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
    let note_col = if steam_skin { SpPalette::GREYNEUTRAL_11 } else { f.t.text_dim };
    paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, name, w::font_bold((if steam_skin { 20.0 } else { 26.0 }) * s), title_col, width);
    y += (if steam_skin { 32.0 } else { 42.0 }) * s;
    let note = t!("Choose how Aurora runs this game. Games handed off to Steam use Steam’s own settings.");
    let note_rect = paint::wrapped(ui.painter(), pos2(left, y), note, w::font((if steam_skin { 16.0 } else { 20.0 }) * s), note_col, width, usize::MAX);
    y = note_rect.bottom() + 20.0 * s;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo {
        if runtime_choice::show(bp, ui, f, id, &installed.install_dir, &mut y) {
            display_preference(bp, ui, f, id, &mut y);
        }
        return y - top + 24.0 * s;
    }

    // Cache native_build / default_proton / proton_builds per page visit (no per-frame disk I/O).
    let (native, default, builds) = match &bp.compat_cache {
        Some((cached_id, native, default, builds)) if *cached_id == id => {
            (*native, default.clone(), builds.clone())
        }
        _ => {
            let native = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id)).and_then(|app| client::native_build(app, &installed.install_dir));
            let default = client::default_proton(id);
            let builds = client::proton_builds();
            bp.compat_cache = Some((id, native, default.clone(), builds.clone()));
            (native, default, builds)
        }
    };
    let current = client::app_proton(id);
    let choices = compatibility_choices(native, default.as_deref(), &builds);
    let is_selected = |choice: Option<&str>| match (current.as_deref(), choice) {
        (None, None) => true,
        (Some(saved), Some(name)) => saved.eq_ignore_ascii_case(name),
        _ => false,
    };
    let row_w = width.min(950.0 * s);
    if !choices.iter().any(|(choice, _)| is_selected(*choice)) {
        let text = t!("The saved compatibility choice is unavailable for this installation.");
        if steam_skin {
            let warn_r = Rect::from_min_size(pos2(left, y), vec2(row_w, 56.0 * s));
            sp_warning_callout(ui.painter(), warn_r, text, false, s);
            y = warn_r.bottom() + 14.0 * s;
        } else {
            let warning = paint::wrapped(ui.painter(), pos2(left, y), text, w::font(20.0 * s), f.t.text_dim, width, usize::MAX);
            y = warning.bottom() + 16.0 * s;
        }
        if let Some(saved) = current.as_deref() {
            let reset_rect = Rect::from_min_size(pos2(left, y), vec2(row_w, (52.0 * s).max(44.0)));
            let reset_hit = compact_row(
                bp,
                ui,
                f,
                Id::unique(("bp-compatibility-reset", id)),
                reset_rect,
                icons::REFRESH,
                t!("Reset compatibility preference"),
                saved,
            );
            y = reset_rect.bottom() + 14.0 * s;
            if reset_hit.activated {
                match client::runtime_config::set_compat_tool(id, None) {
                    Ok(_) => {
                        bp.compat_cache = None;
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            bp.odin_display_cache = None;
                        }
                        f.actions.push(Action::Toast(t!("Reset compatibility preference").into()));
                        ui.ctx().request_repaint();
                    }
                    Err(err) => {
                        f.actions.push(Action::Toast(compat_tool_save_error(&err)));
                    }
                }
            }
        }
    } else if builds.is_empty() && !matches!(native, Some((_, false))) {
        let text = t!("No installed Proton versions found.");
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, text, w::font((if steam_skin { 16.0 } else { 20.0 }) * s), note_col, width);
        y += 34.0 * s;
    }

    if steam_skin {
        sp_section_header(ui.painter(), Rect::from_min_size(pos2(left, y), vec2(row_w, 26.0 * s)), t!("Launch preference"), s);
        y += 32.0 * s;
    } else {
        heading(ui, f, &mut y, t!("Launch preference"));
    }
    let mut installed_group = false;
    for (choice, label) in choices {
        if !installed_group && choice.is_some_and(|tool| !matches!(tool, client::NATIVE | client::DEFAULT_PROTON)) {
            y += 12.0 * s;
            if steam_skin {
                sp_section_header(ui.painter(), Rect::from_min_size(pos2(left, y), vec2(row_w, 26.0 * s)), t!("Installed Proton versions"), s);
                y += 32.0 * s;
            } else {
                heading(ui, f, &mut y, t!("Installed Proton versions"));
            }
            installed_group = true;
        }
        let row = Id::unique(("bp-compatibility-choice", id, choice));
        let selected = is_selected(choice);
        if choice.is_none() || selected {
            bp.preferred = Some(row);
        }
        let rect = Rect::from_min_size(pos2(left, y), vec2(row_w, (52.0 * s).max(44.0)));
        let icon = if selected { icons::CHECK } else { icons::GEAR };
        let status = if selected { t!("Selected") } else { "" };
        let hit = compact_row(bp, ui, f, row, rect, icon, &label, status);
        if hit.activated && !selected {
            if let Err(err) = client::runtime_config::set_compat_tool(id, choice.map(String::from)) {
                f.actions.push(Action::Toast(compat_tool_save_error(&err)));
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                bp.odin_display_cache = None;
            }
        }
        y += if steam_skin { rect.height() + 4.0 * s } else { 60.0 * s };
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    display_preference(bp, ui, f, id, &mut y);
    y - top + 24.0 * s
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn display_preference(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, y: &mut f32) {
    use client::odin_display::{self as display, Choice, Support, XwaylandAvailability};
    let Some(game) = bp.installation(f.app, id) else { return };
    let Some(app) = f.app.state.apps.as_ref().and_then(|games| games.get(&id)) else { return };
    let supported = match bp.odin_display_cache {
        Some((key, support)) if key == id => support,
        _ => {
            let support = display::support(app, &game.install_dir);
            bp.odin_display_cache = Some((id, support));
            support
        }
    };
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(950.0 * s);
    let steam_skin = is_steam_skin(ui.ctx());
    *y += 16.0 * s;
    if steam_skin {
        super::steam_ui::primitives::sp_section_header(
            ui.painter(),
            Rect::from_min_size(pos2(left, *y), vec2(width, 26.0 * s)),
            t!("Game display"),
            s,
        );
        *y += 32.0 * s;
    } else {
        heading(ui, f, y, t!("Game display"));
    }
    let choice = display::choice(id);
    // Do not promise next-launch application for a stored Xwayland choice:
    // this status describes only the session, not the effective game driver.
    if choice != Choice::Xwayland || !matches!(supported, Support::ProtonWayland | Support::TranslatedSdl) {
        let note = match supported {
            Support::ProtonWayland => t!("This Proton build has a Wayland driver. Display changes apply on the next launch."),
            Support::ProtonLegacy => t!("No compatible Wayland driver was found for this Proton build. The current tool stays selected."),
            Support::InputRequested => t!("This Proton build may disable Steam Input on Wayland. Your controller settings take priority."),
            Support::TranslatedSdl => t!("This SDL game can request Wayland through FEX. Only this launch uses the graphics profile."),
            Support::Custom => t!("Your custom FEX profile takes priority. Aurora will leave it unchanged."),
            Support::Other => t!("No verified display override for this game. Its launch settings stay unchanged."),
        };
        let text = paint::wrapped(ui.painter(), pos2(left, *y), note, w::font(20.0 * s), f.t.text_dim, width, usize::MAX);
        *y = text.bottom() + 18.0 * s;
    }
    if choice == Choice::Xwayland {
        let (status, detail) = match display::xwayland_availability() {
            XwaylandAvailability::NoDisplay => (
                t!("Unavailable"),
                t!("This session did not supply an X11 display. Aurora will not request a switch to Xwayland."),
            ),
            XwaylandAvailability::LocalAddress => (
                t!("Not verified"),
                t!("A local X11 address was supplied. Xwayland operation and the game's display driver are not verified."),
            ),
            XwaylandAvailability::Unverified => (
                t!("Not verified"),
                t!("No local X11 address from the managed session could be confirmed. A switch to Xwayland is not guaranteed."),
            ),
        };
        let note = format!("{} · {}\n{}: {}\n{}", t!("Saved"), t!("Use Xwayland (X11)"),
            t!("Current session"), status, detail);
        let text = paint::wrapped(ui.painter(), pos2(left, *y), &note, w::font(20.0 * s), f.t.text_dim, width, usize::MAX);
        *y = text.bottom() + 18.0 * s;
    }
    if !matches!(supported, Support::ProtonWayland | Support::TranslatedSdl) && choice == Choice::default() {
        return;
    }
    for (mode, label) in [
        (Choice::PreferWayland, t!("Prefer native Wayland")),
        (Choice::Xwayland, t!("Use Xwayland (X11)")),
        (Choice::Unchanged, t!("Keep the game's display settings")),
    ] {
        if !matches!(supported, Support::ProtonWayland | Support::TranslatedSdl) && mode != Choice::default() {
            continue;
        }
        let selected = mode == choice;
        let row = Id::unique(("odin-game-display", id, mode));
        let rect = Rect::from_min_size(pos2(left, *y), vec2(width, 52.0 * s));
        let icon = if selected { icons::CHECK } else { icons::GEAR };
        let hit = compact_row(bp, ui, f, row, rect, icon, label, if selected { t!("Selected") } else { "" });
        if hit.activated && !selected {
            display::set(id, mode);
        }
        *y += 60.0 * s;
    }
    let tip = t!("Manual launch variables take priority. Choosing Wayland does not guarantee direct scanout.");
    *y = paint::wrapped(ui.painter(), pos2(left, *y), tip, w::font(18.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 8.0 * s;
}

#[cfg(test)]
fn controller_overview_from_snapshot(
    ui: &Ui,
    focus: &mut super::focus::Focus,
    view: Rect,
    y: f32,
    scale: f32,
    id: AppId,
    name: &str,
    override_mode: u8,
    virtual_target_label: Option<&str>,
    observed: Option<&client::DetectionSnapshot>,
) -> (f32, Option<super::steam_ui::controller::ControllerOverviewAction>) {
    use super::steam_ui::controller::{ControllerInputPreference, ControllerOverviewModel, draw_controller_overview};
    draw_controller_overview(ui, focus, view, y, scale, &ControllerOverviewModel {
        app_id: id, game_title: name,
        steam_input_preference: ControllerInputPreference::from_override(override_mode),
        virtual_target_label, virtual_face_label: None, virtual_target_hint: None, device_preset_label: None, observed, layout_name: t!("Unavailable"),
        can_edit: false, can_view: false, can_open_input: false, can_open_calibration: false,
        rumble_enabled: false, quick: None,
    })
}

fn controller_settings_navigation(bp: &mut BigPicture, now: f64) {
    bp.open_settings_at(super::settings::CONTROLLER, now);
}

fn controller_calibration_owner(bp: &BigPicture, app: &SteamApp, id: AppId) -> Option<model::SteamId> {
    let owner = app.state.steam_id;
    (bp.is_steam_skin() && !bp.in_game() && bp.playback == super::Playback::Idle
        && app.state.playing.is_none() && app.state.launching.is_none()
        && !app.demo && !app.exiting && app.state.account != "demo"
        && app.state.phase == client::state::Phase::LoggedIn
        && owner != 0 && model::account_id(owner) != 0 && id != 0).then_some(owner)
}


const CONTROLLER_CALIBRATION_VISIT_ID: &str = "controller-calibration-readonly-visit";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ControllerCalibrationVisit {
    owner: model::SteamId,
    app: AppId,
    opened: u64,
    login: u64,
    actor_login: u64,
    playing_revision: Option<u64>,
    wake: Option<crate::odin_resume::InputStamp>,
}

fn clear_controller_calibration(ui: &egui::Context) {
    ui.data_mut(|data| data.remove::<ControllerCalibrationVisit>(Id::unique(CONTROLLER_CALIBRATION_VISIT_ID)));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    controller_layout::clear_read_only_sticks(ui);
}

fn running_calibration_revision(
    playback: super::Playback, playing: Option<AppId>, revision: u64, id: AppId,
) -> Option<u64> {
    (id != 0 && playback == super::Playback::Steam(id) && playing == Some(id) && revision != 0)
        .then_some(revision)
}

fn controller_calibration_context(
    bp: &BigPicture, ui: &Ui, app: &SteamApp, id: AppId,
) -> Option<ControllerCalibrationVisit> {
    let owner = app.state.steam_id;
    if !bp.is_steam_skin() || app.demo || app.exiting || app.state.account == "demo"
        || app.state.phase != client::state::Phase::LoggedIn || app.state.launching.is_some()
        || app.login.cancelling || app.login.signing_in.is_some()
        || model::account_id(owner) == 0 || owner == 0 || id == 0
    {
        return None;
    }
    let playing_revision = if controller_calibration_owner(bp, app, id) == Some(owner) {
        None
    } else {
        Some(running_calibration_revision(bp.playback, app.state.playing, app.state.playing_revision, id)?)
    };
    let source = ui.ctx().data(|data| data.get_temp::<crate::odin_resume::Input>(Id::NULL));
    let wake = source.as_ref().map(crate::odin_resume::Input::stamp);
    if source.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp)) {
        return None;
    }
    let login = app.qam_identity_epochs().0;
    let opened = bp.page_since.to_bits();
    if login == 0 || opened == 0 {
        return None;
    }
    Some(ControllerCalibrationVisit { owner, app: id, opened, login,
        actor_login: if app.state.online() { app.state.launch_epoch } else { 0 },
        playing_revision, wake })
}

fn controller_calibration_uncovered(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && super::handoff::focused(ui.ctx())
        && !bp.pin_modal_open() && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.launch_dialog && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
}

fn controller_calibration_visible(bp: &BigPicture, ui: &Ui) -> bool {
    use super::system::family_pin::RestrictedSurface;
    controller_calibration_uncovered(bp, ui)
        && !bp.is_surface_pin_restricted(RestrictedSurface::Settings)
}

fn controller_calibration_values(
    bp: &BigPicture, owner: model::SteamId, id: AppId, current_owner: Option<model::SteamId>,
    read: impl FnOnce() -> client::PadCalibration,
) -> Option<client::PadCalibration> {
    use super::system::family_pin::RestrictedSurface;
    (current_owner == Some(owner)
        && bp.page() == Page::ControllerCalibration(owner, id)
        && bp.stack.iter().rev().nth(1) == Some(&Page::Controller(id))
        && !bp.is_surface_pin_restricted(RestrictedSurface::Settings))
        .then(read)
}

fn controller_calibration_readback(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, owner: model::SteamId, id: AppId,
) -> f32 {
    use super::steam_ui::controller;
    if is_steam_skin(ui.ctx()) {
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * f.s)),
        );
        ui.painter().rect_filled(
            vp_fill,
            egui::CornerRadius::ZERO,
            super::steam_skin::SpPalette::PROPERTIES_CONTENT_BG,
        );
    }
    let authorized_visit = ui.ctx().data(|data|
        data.get_temp::<ControllerCalibrationVisit>(Id::unique(CONTROLLER_CALIBRATION_VISIT_ID)));
    let current = controller_calibration_context(bp, ui, f.app, id).filter(|visit| {
        Some(*visit) == authorized_visit && visit.owner == owner
            && bp.page() == Page::ControllerCalibration(owner, id)
            && bp.stack.iter().rev().nth(1) == Some(&Page::Controller(id))
    });
    if current.is_none() {
        clear_controller_calibration(ui.ctx());
    }
    // Retain the original Idle preference read. The running route requires its
    // own explicit visit and is never the mutable calibration/test wizard.
    let idle_owner = controller_calibration_owner(bp, f.app, id);
    let visible = controller_calibration_visible(bp, ui);
    let current_owner = idle_owner.or_else(|| current.filter(|_| visible).map(|v| v.owner));
    let values = controller_calibration_values(bp, owner, id, current_owner,
        || client::controller_settings().calibration);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let axes = if let Some(v) = current.filter(|_| visible) {
        controller_layout::read_only_sticks(ui.ctx()).map(|sample| controller::ControllerAxesReadback {
            owner, app: id, visit: v.opened, instance: sample.instance, observation: sample.observation,
            left: sample.left, right: sample.right,
        })
    } else {
        controller_layout::clear_read_only_sticks(ui.ctx());
        None
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let axes = None;
    bp.preferred = Some(controller::calibration_back_id(id));
    let (height, back) = controller::draw_calibration_with_axes(
        ui, &mut bp.focus, f.view, top, f.s, id, values, axes,
    );
    if back && super::handoff::focused(ui.ctx()) {
        clear_controller_calibration(ui.ctx());
        bp.back(f.now);
    }
    height
}

fn steam_controller_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    use super::steam_ui::controller::{
        self, ControllerInputPreference, ControllerOverviewAction as Intent, ControllerOverviewModel,
    };
    use super::steam_ui::game_menus::{GamePropertiesTab, open_controller_properties};
    let owner = f.app.state.steam_id;
    bp.bg_want = Some(id);

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (can_edit, can_view, target, quick) = {
        let can_view = controller_view::live_origin(bp, ui, f, id).is_some();
        let can_edit = controller_layout::overview_available(bp, ui, f, id);
        if can_edit {
            controller_layout::prepare_overview_return(bp, ui, id);
        }
        if can_view {
            controller_view::apply_return(bp, id);
        }
        (
            can_edit,
            can_view,
            can_edit.then(|| {
                use super::settings::game_input;
                let target = game_input::virtual_target(id);
                let face = game_input::effective_game_face_label(id);
                (game_input::virtual_target_row_value(id), face, game_input::target_capability_hint(target))
            }),
            can_edit.then(|| controller_layout::overview_summary_scoped(bp, ui, f, id)),
        )
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (can_edit, can_view, target, quick) = (false, false, None::<(String, &str, &str)>, None);
    bp.preferred = bp.preferred.or(Some(controller::overview_entry_focus(id, can_edit, can_view)));
    let can_open_input = !f.app.demo && id != 0 && owner != 0;
    let calibration_owner = controller_calibration_owner(bp, f.app, id).or_else(|| {
        controller_calibration_context(bp, ui, f.app, id)
            .filter(|visit| visit.playing_revision.is_some()).map(|visit| visit.owner)
    });

    let layout_name = if can_edit || can_view {
        match client::app_binding(id) {
            client::BindingChoice::Auto => t!("Automatic (default)"),
            client::BindingChoice::LocalFile(_) => t!("Local controller file"),
            client::BindingChoice::Workshop(_) => t!("Workshop layout"),
            client::BindingChoice::Community(_) => t!("Community layout"),
            client::BindingChoice::Custom(_) => t!("Custom layout"),
            client::BindingChoice::Template(client::TemplateChoice::BuiltIn(builtin)) => match builtin {
                client::BuiltInTemplate::Gamepad => t!("Gamepad"),
                client::BuiltInTemplate::Camera => t!("Gamepad with Camera Controls"),
                client::BuiltInTemplate::Keyboard => t!("Keyboard and Mouse"),
                client::BuiltInTemplate::Precision => t!("Gamepad with High Precision Aim"),
            },
            client::BindingChoice::Template(client::TemplateChoice::Installed(_)) => t!("Installed layout template"),
        }
    } else {
        t!("Unavailable")
    };

    let observed = if f.app.demo {
        None
    } else {
        let (seen, stable) = bp.settings.observe_controllers(bp.pads, ui.ctx());
        stable.then_some(seen)
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let device_preset_label = can_edit.then(|| runtime_choice::device_preset_label(
        client::device_emulation::effective_policy(id).preset));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let device_preset_label = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let gyro_available = controller::overview_has_gyro(observed);
    let model = ControllerOverviewModel {
        app_id: id,
        game_title: f.app.state.app_name(id).unwrap_or(t!("Controller")),
        steam_input_preference: ControllerInputPreference::from_override(client::app_controller(id)),
        virtual_target_label: target.as_ref().map(|t| t.0.as_str()),
        virtual_face_label: target.as_ref().map(|t| t.1),
        virtual_target_hint: target.as_ref().map(|t| t.2), device_preset_label,
        observed, layout_name, can_edit, can_view, can_open_input,
        can_open_calibration: calibration_owner.is_some(),
        rumble_enabled: client::controller_settings().calibration.rumble_enabled, quick,
    };
    let (height, action) = controller::draw_controller_overview(ui, &mut bp.focus, f.view, top, f.s, &model);
    match action {
        Some(Intent::OpenControllerSettings) => controller_settings_navigation(bp, f.now),
        Some(Intent::OpenCalibrationReadback)
            if !bp.focus.moved && controller_calibration_uncovered(bp, ui) =>
        {
            if let Some(owner) = calibration_owner {
                clear_controller_calibration(ui.ctx());
                bp.open(Page::ControllerCalibration(owner, id), f.now);
                if bp.page() == Page::ControllerCalibration(owner, id)
                    && bp.stack.iter().rev().nth(1) == Some(&Page::Controller(id))
                    && let Some(visit) = controller_calibration_context(bp, ui, f.app, id)
                {
                    ui.ctx().data_mut(|data| data.insert_temp(Id::unique(CONTROLLER_CALIBRATION_VISIT_ID), visit));
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(Intent::CycleVirtualTarget | Intent::CycleFaceLayout) if can_edit && !bp.focus.moved
            && controller_layout::overview_interactive(bp, ui, f, id) => {
            use super::settings::game_input;
            if f.app.state.playing == Some(id) || f.app.state.launching == Some(id) || f.app.state.download_held(id) {
                f.actions.push(extensions::Action::Toast(t!("Game is busy").into()));
                return height;
            }
            if action == Some(Intent::CycleFaceLayout) && client::device_emulation::effective_policy(id).face_layout.is_some() {
                super::steam_ui::game_menus::open_device_preferences(bp,ui,owner,id,super::steam_ui::game_menus::DeviceTarget::Face,f.now);
                return height;
            }
            let saved = if action == Some(Intent::CycleVirtualTarget) {
                let before = game_input::per_game_virtual_target_override(id);
                game_input::cycle_virtual_target_with_global(id, 1) != before
            } else {
                let before = game_input::virtual_face_layout(id);
                controller_layout::toggle_face_layout(id) != before
            };
            if !saved {
                f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
            }
            ui.ctx().request_repaint();
        }
        Some(Intent::OpenDevicePreferences) if can_edit => {
            super::steam_ui::game_menus::open_device_preferences(bp,ui,owner,id,super::steam_ui::game_menus::DeviceTarget::Preset,f.now);
        }
        Some(Intent::OpenSteamInput) if can_open_input => {
            open_controller_properties(bp, ui, owner, id, GamePropertiesTab::Controller, f.now);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(Intent::ChooseLayout) => {
            controller_layout::open_from_overview(bp, ui, f, id, controller::choose_layout_id(id), None, true);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(Intent::EditLayout) => {
            use super::steam_skin_controller::ControllerBindingSection;
            controller_layout::open_from_overview(bp, ui, f, id, controller::edit_layout_id(id),
                Some(ControllerBindingSection::Buttons), false);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(Intent::OpenOverviewGyro) if can_edit && gyro_available => {
            controller_layout::overview_control(bp, ui, f, id, Intent::OpenOverviewGyro);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(intent @ (Intent::OpenOverviewHelp | Intent::SelectActionSet(_) | Intent::ToggleExtendedButtons(_) | Intent::OpenPaddle(..))) if can_edit => {
            controller_layout::overview_control(bp, ui, f, id, intent);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(Intent::ViewLayout) => {
            let rect = controller::view_layout_hit_rect(f.view, top, f.s);
            controller_view::open_overview_view(bp, ui, f, id, rect);
        }
        _ => {}
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if action.is_none() && can_edit {
        let rect = Rect::from_min_size(
            pos2(f.view.left() + f.pad, top + height),
            vec2((f.view.width() - 2.0 * f.pad).min(800.0 * f.s), 52.0 * f.s),
        );
        controller_templates_preview::entry(bp, ui, f, id, rect);
        return height + 64.0 * f.s;
    }
    height
}

fn controller_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(height) = controller_view::page(bp, ui, f, top, id) {
        return height;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(height) = controller_layout::page(bp, ui, f, top, id) {
        return height;
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(height) = controller_templates_preview::page(bp, ui, f, top, id) {
        return height;
    }
    if bp.is_steam_skin() {
        return steam_controller_page(bp, ui, f, top, id);
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let mut y = top + 12.0 * s;
    heading(ui, f, &mut y, t!("Steam Input"));
    bp.bg_want = Some(id);
    let current = client::app_controller(id);
    let width = f.view.width() - 2.0 * f.pad;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let summary = super::settings::game_input::description(id, current);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let note = summary.as_str();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let note = t!("Override controller handling for this game.");
    let line = paint::wrapped(ui.painter(), pos2(left, y), note, w::font(17.5 * s), f.t.text_dim, width, usize::MAX);
    y = line.bottom() + 12.0 * s;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let row_divisor = 6.0;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let row_divisor = 4.0;
    let step = ((f.view.height() - (y - top)) / row_divisor).clamp(40.0 * s, 60.0 * s);
    let size = vec2(width.min(950.0 * s), step - 6.0 * s);
    for (choice, label) in [(0, t!("Use the default settings")), (1, t!("Enable Steam Input")), (2, t!("Disable Steam Input"))] {
        let row = Id::unique(("bp-game-steam-input", id, choice));
        if choice == current {
            bp.preferred = Some(row);
        }
        let selected = choice == current;
        let icon = if selected { icons::CHECK } else { icons::CONTROLLER };
        let hit = compact_row(bp, ui, f, row, Rect::from_min_size(pos2(left, y), size), icon, label, "");
        if hit.activated && !selected {
            with_library(f.app, f.actions, |lib, _| lib.set_game_controller(id, choice));
        }
        y += step;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let target_value = super::settings::game_input::virtual_target_row_value(id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let target_hit = compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-game-virtual-target", id)),
            Rect::from_min_size(pos2(left, y), size),
            icons::CONTROLLER,
            t!("Virtual controller target"),
            &target_value,
        );
        if target_hit.activated {
            let _ = super::settings::game_input::cycle_virtual_target_with_global(id, 1);
            ui.ctx().request_repaint();
        }
        y += step;
    }
    let hit = compact_row(bp, ui, f, super::steam_ui::controller::settings_id(id),
        Rect::from_min_size(pos2(left, y), size), icons::GEAR, t!("Controller settings"), "");
    if hit.activated {
        controller_settings_navigation(bp, f.now);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        y += step;
        controller_layout::entry(bp, ui, f, id, Rect::from_min_size(pos2(left, y), size));
    }
    y - top + 96.0 * s
}


#[test]
fn w22_running_calibration_requires_exact_playback_and_explicit_visit() {
    use super::Playback;
    let a = 42;
    let b = 77;
    assert_eq!(running_calibration_revision(Playback::Steam(a), Some(a), 9, a), Some(9));
    assert_eq!(running_calibration_revision(Playback::Steam(a), Some(b), 9, a), None);
    assert_eq!(running_calibration_revision(Playback::Steam(b), Some(b), 10, a), None);
    assert_eq!(running_calibration_revision(Playback::Steam(a), Some(a), 0, a), None);
    assert_eq!(running_calibration_revision(Playback::Multiple, Some(a), 9, a), None);
    assert_eq!(running_calibration_revision(Playback::Idle, Some(a), 9, a), None);
    let original = ControllerCalibrationVisit { owner: 76561197960265729, app: a,
        opened: 44, login: 5, actor_login: 6, playing_revision: Some(9), wake: None };
    let reopened = ControllerCalibrationVisit { opened: 45, ..original };
    let relaunched = ControllerCalibrationVisit { playing_revision: Some(10), ..original };
    let relogged = ControllerCalibrationVisit { login: 6, ..original };
    assert_ne!(reopened, original);
    assert_ne!(relaunched, original);
    assert_ne!(relogged, original);
}

#[test]
fn calibration_readback_uses_the_native_back_stack_and_existing_pin_gate() {
    use super::steam_ui::controller::{calibration_back_id, calibration_entry_id};
    use super::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};

    let mut bp = BigPicture::default();
    let game = 42;
    let owner = 76561198000000000;
    let page = Page::ControllerCalibration(owner, game);
    bp.stack.push(Page::Controller(game));
    bp.focus.current = Some(calibration_entry_id(game));
    bp.open(page.clone(), 1.0);
    assert_eq!(bp.page(), page);
    bp.focus.current = Some(calibration_back_id(game));
    bp.back(2.0);
    assert_eq!(bp.page(), Page::Controller(game));
    assert_eq!(bp.focus.current, Some(calibration_entry_id(game)));

    let code = PinCode::from_digits("1234").expect("fixture PIN");
    let rec = PinLockRecord::with_salt(&code, "abcdef0123456789", LockScreenPolicy::default());
    bp.pin_controller = Some(PinLockController::from_record(rec));
    bp.open(page, 3.0);
    assert_eq!(bp.page(), Page::Controller(game));
    assert!(bp.pin_modal_open());
}

#[test]
fn calibration_readback_checks_current_route_owner_and_pin_before_reading_settings() {
    use super::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};

    let owner = 76561198000000000;
    let game = 42;
    let route = Page::ControllerCalibration(owner, game);
    let mut bp = BigPicture::default();
    bp.stack.push(Page::Controller(game));
    bp.stack.push(route.clone());

    let fixture = client::PadCalibration { gyro_sensitivity: 1.25, ..Default::default() };
    assert_eq!(controller_calibration_values(&bp, owner, game, Some(owner), || fixture), Some(fixture));
    fn unexpected_read() -> client::PadCalibration {
        panic!("an invalid calibration view must not read controller settings")
    }
    for current in [None, Some(owner + 1)] {
        assert!(controller_calibration_values(&bp, owner, game, current, unexpected_read).is_none());
    }
    assert!(controller_calibration_values(&bp, owner, game + 1, Some(owner), unexpected_read).is_none());
    bp.stack.push(Page::Controller(game));
    bp.stack.push(Page::ControllerCalibration(owner + 1, game));
    assert!(controller_calibration_values(&bp, owner, game, Some(owner), unexpected_read).is_none());
    bp.stack.pop();
    bp.stack.pop();
    bp.stack.push(Page::Controller(game + 1));
    bp.stack.push(route);
    assert!(controller_calibration_values(&bp, owner, game, Some(owner), unexpected_read).is_none());
    bp.stack.pop();
    bp.stack.pop();
    let pin = PinCode::from_digits("1234").expect("fixture PIN");
    let record = PinLockRecord::with_salt(&pin, "abcdef0123456789", LockScreenPolicy::default());
    bp.pin_controller = Some(PinLockController::from_record(record));
    assert!(controller_calibration_values(&bp, owner, game, Some(owner), unexpected_read).is_none());
}

#[test]
fn m5_controller_host_only_navigates_to_the_original_controller_section_when_visible() {
    use super::steam_ui::controller::{ControllerOverviewAction, settings_id};
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
    let mut bp = BigPicture::default();
    let id = 42;
    bp.stack.push(Page::Controller(id));
    let unknown_and_then_empty = client::DetectionSnapshot { backend: "SDL3", ..Default::default() };
    for (y, confirm, sample, expected) in [
        (540.0, true, None, false),
        (0.0, false, Some(&unknown_and_then_empty), false),
        (0.0, true, Some(&unknown_and_then_empty), true),
    ] {
        let mut action = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.current = Some(settings_id(id));
            bp.focus.begin(ui, None, confirm);
            let (_, intent) = controller_overview_from_snapshot(ui, &mut bp.focus, screen, y, 1.0,
                id, "Inert game", 0, Some("Virtual preference only"), sample);
            action = intent;
        });
        out.textures_delta.clear();
        assert!(bp.focus.exists(settings_id(id)), "offscreen CTA must register for target reveal");
        assert_eq!(action, expected.then_some(ControllerOverviewAction::OpenControllerSettings));
        if expected {
            controller_settings_navigation(&mut bp, 1.0);
            assert_eq!(bp.page(), Page::Settings);
            assert_eq!(bp.settings.opened_section_for_test(), super::settings::CONTROLLER);
            bp.back(2.0);
        }
        assert_eq!(bp.page(), Page::Controller(id));
    }
}


fn notifications(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let mut mark_read: Option<Option<u64>> = None;
    let data = f.app.state.notifications.as_ref();

    if steam_skin {
        use super::steam_skin::{SpMetrics, SpPalette, SpTypography};
        use super::steam_ui::primitives::{SpButtonKind, SpTabItem, sp_button, sp_tab_bar};
        let vs = steam_views_scale(bp, ui, f);
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * vs)),
        );
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
        let pad_x = (38.0 * vs).min(f.view.width() * 0.08);
        let left = f.view.left() + pad_x;
        let width = (f.view.width() - 2.0 * pad_x).min(SpMetrics::CONTENT_MAX_WIDTH * vs).max(1.0);
        let mut y = top + 12.0 * vs;
        let clip = ui.clip_rect();

        // GamepadTabbedPage tab strip (`All` / `Unread`, flanked by [LB]/[RB]).
        let tab_key = Id::unique("bp-notifications-steam-tab");
        let mut active_tab = ui.ctx().data(|d| d.get_temp::<usize>(tab_key)).unwrap_or(0).min(1);
        if ui.is_enabled() {
            if f.lb {
                active_tab = if active_tab == 0 { 1 } else { 0 };
            } else if f.rb {
                active_tab = (active_tab + 1) % 2;
            }
        }
        let all_count = data.map_or(0, |d| d.items.len());
        let unread_count = data.map_or(0, |d| d.unread as usize);
        let tab_items = [
            SpTabItem { id: Id::unique("bp-notif-tab-all"), label: t!("All"), count: Some(all_count), unread_dot: false },
            SpTabItem { id: Id::unique("bp-notif-tab-unread"), label: t!("Unread"), count: Some(unread_count), unread_dot: unread_count > 0 },
        ];
        let tab_rect = Rect::from_min_size(pos2(f.view.left(), y), vec2(f.view.width(), (46.0 * vs).max(paint::MIN_HIT_TARGET_PX)));
        let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
        let family = bp.active_glyph_family(pad_mode);
        if let Some(picked) = sp_tab_bar(ui, &mut bp.focus, tab_rect, clip, &tab_items, active_tab, family, vs) {
            active_tab = picked;
        }
        ui.ctx().data_mut(|d| d.insert_temp(tab_key, active_tab));
        y = tab_rect.bottom() + 14.0 * vs;

        // Compact header action bar: `Settings` & optional `Mark all as read`.
        let btn_h = (42.0 * vs).max(paint::MIN_HIT_TARGET_PX);
        let settings_id = Id::unique("bp-notification-settings");
        bp.preferred = Some(settings_id);
        let set_w = (paint::text_width(ui.painter(), t!("Settings"), w::font_bold(SpTypography::FIELD_LABEL * vs)) + 52.0 * vs).max(120.0 * vs);
        let set_rect = Rect::from_min_size(pos2(left, y), vec2(set_w.min(width), btn_h));
        if sp_button(ui, &mut bp.focus, settings_id, set_rect, clip, Some(icons::GEAR), t!("Settings"), SpButtonKind::Neutral, None, vs).activated {
            bp.settings.open_at(super::settings::NOTIFICATIONS);
            bp.open(Page::Settings, f.now);
        }
        if data.is_some_and(|d| d.unread > 0) && !f.app.demo && f.app.state.notification_live() {
            let mark_label = t!("Mark all as read");
            let mark_w = (paint::text_width(ui.painter(), mark_label, w::font_bold(SpTypography::FIELD_LABEL * vs)) + 52.0 * vs)
                .max(150.0 * vs)
                .min((width - set_rect.width() - 12.0 * vs).max(80.0 * vs));
            let mark_rect = Rect::from_min_size(pos2(set_rect.right() + 12.0 * vs, y), vec2(mark_w, btn_h));
            if sp_button(ui, &mut bp.focus, Id::unique("bp-notifications-mark-all"), mark_rect, clip, Some(icons::CHECK), mark_label, SpButtonKind::Neutral, None, vs).activated {
                mark_read = Some(None);
            }
        }
        y = set_rect.bottom() + 16.0 * vs;

        let rad = paint::radius(SpMetrics::RADIUS_SM * vs);
        if let Some(d) = data {
            let mut summary = Vec::new();
            if d.pending_gifts > 0 {
                summary.push(("gifts", icons::GIFT, t!("{n} gifts waiting for you", n = d.pending_gifts), 2));
            }
            if d.pending_friends > 0 {
                summary.push(("friends", icons::USER_PLUS, t!("{n} friend requests", n = d.pending_friends), 5));
            }
            if d.confirmations > 0 {
                summary.push(("confirmations", icons::SHIELD, t!("{n} confirmations waiting in the Steam Mobile app", n = d.confirmations), 26));
            }
            for (key, icon, text, kind) in summary {
                let id = Id::unique(("bp-notification-summary", key));
                let row_h = (52.0 * vs).max(paint::MIN_HIT_TARGET_PX);
                let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                }
                let painter = ui.painter();
                let (fill, fg, ic_col) = if hit.focused {
                    (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::FOCUS_INK)
                } else {
                    (SpPalette::GREYNEUTRAL_6, SpPalette::HIGH_EMPHASIS, SpPalette::BLUE_8)
                };
                painter.rect_filled(rect, rad, fill);
                if !hit.focused {
                    painter.line_segment(
                        [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
                        egui::Stroke::new((1.0 * vs).max(1.0), SpPalette::FIELD_SEPARATOR),
                    );
                }
                painter.text(pos2(left + 18.0 * vs, rect.center().y), Align2::LEFT_CENTER, icon, w::font(19.0 * vs), ic_col);
                paint::line(painter, pos2(left + 50.0 * vs, rect.center().y), Align2::LEFT_CENTER, &text, w::font_semibold(16.0 * vs), fg, (width - 88.0 * vs).max(1.0));
                painter.text(pos2(rect.right() - 16.0 * vs, rect.center().y), Align2::RIGHT_CENTER, icons::CARET_RIGHT, w::font(15.0 * vs), fg);
                if hit.activated {
                    let row = model::Notification { kind, ..Default::default() };
                    crate::shell::open_notification(ui.ctx(), &f.app.state, &row, f.actions);
                }
                y = rect.bottom() + 4.0 * vs;
            }
        }
        let filtered: Vec<_> = data
            .map(|d| {
                d.items
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| active_tab == 0 || !n.read)
                    .take(40)
                    .collect()
            })
            .unwrap_or_default();
        if !filtered.is_empty() {
            let private = f.app.prefs.hide_chat_previews;
            for (idx, n) in filtered {
                let id = Id::unique(("bp-notification", n.id, idx));
                let row_h = (72.0 * vs).max(paint::MIN_HIT_TARGET_PX);
                let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                }
                let (icon, label) = crate::shell::notification_preview_text(&f.app.state, n, private);
                if rect.intersects(clip) {
                    let (fill, row_fg, time_fg) = if hit.focused {
                        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::GREYNEUTRAL_6)
                    } else {
                        (
                            SpPalette::GREYNEUTRAL_6,
                            if n.read { SpPalette::GREYNEUTRAL_12 } else { SpPalette::HIGH_EMPHASIS },
                            SpPalette::GREYNEUTRAL_11,
                        )
                    };
                    ui.painter().rect_filled(rect, rad, fill);
                    if !hit.focused {
                        ui.painter().line_segment(
                            [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
                            egui::Stroke::new((1.0 * vs).max(1.0), SpPalette::FIELD_SEPARATOR),
                        );
                    }
                    let pic = Rect::from_center_size(pos2(left + 36.0 * vs, rect.center().y), vec2(44.0 * vs, 44.0 * vs));
                    crate::shell::notification_picture_scaled(ui, &f.t, &f.app.state, n, icon, pic, vs, private);
                    let painter = ui.painter();
                    let x = pic.right() + 14.0 * vs;
                    let text_w = (rect.right() - x - 28.0 * vs).max(40.0);
                    paint::wrapped(painter, pos2(x, rect.top() + 10.0 * vs), &label, w::font_medium(15.5 * vs), row_fg, text_w, 2);
                    paint::line(painter, pos2(x, rect.bottom() - 10.0 * vs), Align2::LEFT_BOTTOM, &ui::ago(n.time), w::font(12.5 * vs), time_fg, text_w);
                    if !n.read {
                        painter.circle_filled(rect.right_center() - vec2(14.0 * vs, 0.0), 4.0 * vs, SpPalette::BLUE_8);
                    }
                }
                if hit.activated {
                    if !n.read && !f.app.demo {
                        mark_read = Some(Some(n.id));
                    }
                    crate::shell::open_notification(ui.ctx(), &f.app.state, n, f.actions);
                }
                y = rect.bottom() + 4.0 * vs;
            }
        } else {
            let label = if data.is_some() { t!("You're all caught up.") } else { t!("Notifications unavailable") };
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, label, w::font(16.0 * vs), SpPalette::GREYNEUTRAL_11, width);
            y += 30.0 * vs;
        }
        if let Some(target) = mark_read {
            if let Some(cmd) = f.app.state.mark_notification_read(target) {
                f.app.client.send(cmd);
            }
        }
        return y - top + 24.0 * vs;
    }

    let left = f.view.left() + f.pad;
    let mut y = top + 24.0 * s;
    heading(ui, f, &mut y, t!("Notifications"));
    let settings_id = Id::unique("bp-notification-settings");
    let (r, settings) = button(bp, ui, f, settings_id, pos2(left, y), 0.0, Some(icons::GEAR), t!("Settings"), Kind::Secondary, None);
    if settings.activated {
        bp.settings.open_at(super::settings::NOTIFICATIONS);
        bp.open(Page::Settings, f.now);
    }
    if data.is_some_and(|data| data.unread > 0) && !f.app.demo && f.app.state.notification_live() {
        let (_, read) = button(bp, ui, f, Id::unique("bp-notifications-mark-all"), pos2(r.right() + 20.0 * s, y), 0.0,
            Some(icons::CHECK), t!("Mark all as read"), Kind::Secondary, None);
        if read.activated {
            mark_read = Some(None);
        }
    }
    y += 96.0 * s;
    let width = (f.view.width() - 2.0 * f.pad).min(1100.0 * s);
    if let Some(d) = data {
        let mut summary = Vec::new();
        if d.pending_gifts > 0 {
            summary.push(("gifts", icons::GIFT, t!("{n} gifts waiting for you", n = d.pending_gifts), 2));
        }
        if d.pending_friends > 0 {
            summary.push(("friends", icons::USER_PLUS, t!("{n} friend requests", n = d.pending_friends), 5));
        }
        if d.confirmations > 0 {
            summary.push(("confirmations", icons::SHIELD, t!("{n} confirmations waiting in the Steam Mobile app", n = d.confirmations), 26));
        }
        for (key, icon, text, kind) in summary {
            let id = Id::unique(("bp-notification-summary", key));
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, 64.0 * s));
            let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
            let painter = ui.painter();
            painter.rect_filled(rect, paint::radius(12.0 * s), w::mix(f.t.accent.gamma_multiply(0.14), f.t.accent.gamma_multiply(0.28), hit.glow));
            painter.text(pos2(left + 22.0 * s, rect.center().y), Align2::LEFT_CENTER, icon, w::font(24.0 * s), f.t.accent);
            paint::line(painter, pos2(left + 62.0 * s, rect.center().y), Align2::LEFT_CENTER, &text, w::font_semibold(20.0 * s), f.t.text, width - 108.0 * s);
            painter.text(pos2(rect.right() - 20.0 * s, rect.center().y), Align2::RIGHT_CENTER, icons::CARET_RIGHT, w::font(18.0 * s), f.t.text_dim);
            if hit.focused {
                bp.focus.ring_around(rect, 12.0 * s);
            }
            if hit.activated {
                let row = model::Notification { kind, ..Default::default() };
                crate::shell::open_notification(ui.ctx(), &f.app.state, &row, f.actions);
            }
            y += 74.0 * s;
        }
    }
    if let Some(data) = data.filter(|data| !data.items.is_empty()) {
        let private = f.app.prefs.hide_chat_previews;
        for (idx, n) in data.items.iter().take(40).enumerate() {
            let id = Id::unique(("bp-notification", n.id, idx));
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, 84.0 * s));
            let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
            let (icon, label) = crate::shell::notification_preview_text(&f.app.state, n, private);
            let color = if n.read { f.t.text_dim } else { f.t.text };
            if rect.intersects(ui.clip_rect()) {
                ui.painter().rect_filled(rect, paint::radius(12.0 * s), w::mix(f.t.surface, f.t.raised, hit.glow));
                let pic = Rect::from_center_size(pos2(left + 44.0 * s, rect.center().y), vec2(54.0 * s, 54.0 * s));
                crate::shell::notification_picture_scaled(ui, &f.t, &f.app.state, n, icon, pic, s, private);
                let painter = ui.painter();
                let x = pic.right() + 18.0 * s;
                let text_w = (rect.right() - x - 34.0 * s).max(40.0);
                paint::wrapped(painter, pos2(x, rect.top() + 14.0 * s), &label, w::font_medium(20.0 * s), color, text_w, 2);
                paint::line(painter, pos2(x, rect.bottom() - 12.0 * s), Align2::LEFT_BOTTOM, &ui::ago(n.time), w::font(15.5 * s), f.t.text_faint, text_w);
                if !n.read {
                    painter.circle_filled(rect.right_center() - vec2(18.0 * s, 0.0), 5.0 * s, f.t.accent);
                }
            }
            if hit.focused {
                bp.focus.ring_around(rect, 12.0 * s);
            }
            if hit.activated {
                if !n.read && !f.app.demo {
                    mark_read = Some(Some(n.id));
                }
                crate::shell::open_notification(ui.ctx(), &f.app.state, n, f.actions);
            }
            y += 96.0 * s;
        }
    } else {
        let label = if data.is_some() { t!("You're all caught up.") } else { t!("Notifications unavailable") };
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, label, w::font(20.0 * s), f.t.text_dim, width);
        y += 34.0 * s;
    }
    if let Some(target) = mark_read {
        if let Some(cmd) = f.app.state.mark_notification_read(target) {
            f.app.client.send(cmd);
        }
    }
    y - top + 24.0 * s
}

// ---------- Store ----------

#[derive(Debug, PartialEq, Eq)]
enum DiscoveryQueueView {
    Unavailable,
    Loading,
    Error(String),
    Empty,
    Completed,
    Item { id: AppId, total: usize },
}

fn discovery_queue_view(
    state: Option<Option<Result<Vec<AppId>, String>>>,
    pos: usize,
) -> DiscoveryQueueView {
    match state {
        None => DiscoveryQueueView::Unavailable,
        Some(None) => DiscoveryQueueView::Loading,
        Some(Some(Err(error))) => DiscoveryQueueView::Error(error),
        Some(Some(Ok(ids))) if ids.is_empty() => DiscoveryQueueView::Empty,
        Some(Some(Ok(ids))) => ids.get(pos).map_or(DiscoveryQueueView::Completed, |&id| {
            DiscoveryQueueView::Item { id, total: ids.len() }
        }),
    }
}

fn discovery_queue_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, pos: usize) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 16.0 * s;
    let steam_skin = paint_steam_viewport_bg(ui, f, top);

    if let Some(next_pos) = with_store(f.app, f.actions, |st, cx| st.bp_discovery_poll_advance(cx, pos)).flatten() {
        bp.replace_top(Page::DiscoveryQueue(next_pos), f.now);
        return y - top + 90.0 * s;
    }

    let state = with_store(f.app, f.actions, |st, cx| st.bp_discovery_state(cx));
    let (id, total) = match discovery_queue_view(state, pos) {
        DiscoveryQueueView::Item { id, total } => (id, total),
        DiscoveryQueueView::Error(err) => {
            heading(ui, f, &mut y, t!("Your discovery queue"));
            y = paint::wrapped(ui.painter(), pos2(left, y), &i18n::tr_dyn(&err), w::font(20.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            let retry_id = Id::unique("bp-dq-retry");
            bp.preferred = Some(retry_id);
            let (retry_r, retry_hit) = button(bp, ui, f, retry_id, pos2(left, y), 0.0, Some(icons::REFRESH), t!("Try again"), Kind::Primary, None);
            if retry_hit.activated {
                with_store(f.app, f.actions, |st, cx| st.bp_discovery_ask(cx, false));
            }
            let (_, back_hit) = button(bp, ui, f, Id::unique("bp-dq-err-back"), pos2(retry_r.right() + 20.0 * s, y), 0.0, Some(icons::ARROW_LEFT), t!("Back"), Kind::Secondary, None);
            if back_hit.activated {
                with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
                bp.back(f.now);
            }
            return y - top + 120.0 * s;
        }
        view @ (DiscoveryQueueView::Loading | DiscoveryQueueView::Unavailable) => {
            heading(ui, f, &mut y, t!("Your discovery queue"));
            let message = if view == DiscoveryQueueView::Loading {
                t!("Loading your discovery queue…")
            } else {
                t!("Store extension unavailable")
            };
            y = paint::wrapped(ui.painter(), pos2(left, y), message, w::font(20.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            let back_id = Id::unique("bp-dq-loading-back");
            bp.preferred = Some(back_id);
            let (_, hit) = button(bp, ui, f, back_id, pos2(left, y), 0.0, Some(icons::ARROW_LEFT), t!("Back"), Kind::Secondary, None);
            if hit.activated {
                with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
                bp.back(f.now);
            }
            return y - top + 120.0 * s;
        }
        view @ (DiscoveryQueueView::Empty | DiscoveryQueueView::Completed) => {
            let title = if view == DiscoveryQueueView::Empty {
                t!("Your discovery queue is empty")
            } else {
                t!("You've been through your queue")
            };
            heading(ui, f, &mut y, title);
            y = paint::wrapped(
                ui.painter(),
                pos2(left, y),
                t!("Steam picks a new set of games for you each time."),
                w::font(20.0 * s),
                f.t.text_dim,
                width,
                usize::MAX,
            ).bottom() + 28.0 * s;
            let restart_id = Id::unique("bp-dq-restart");
            bp.preferred = Some(restart_id);
            let (r, hit) = button(bp, ui, f, restart_id, pos2(left, y), 0.0, Some(icons::REFRESH), t!("Start another queue"), Kind::Primary, None);
            if hit.activated {
                with_store(f.app, f.actions, |st, cx| st.bp_discovery_ask(cx, true));
                bp.replace_top(Page::DiscoveryQueue(0), f.now);
                return y - top + 120.0 * s;
            }
            let (_, back_hit) = button(bp, ui, f, Id::unique("bp-dq-done-back"), pos2(r.right() + 20.0 * s, y), 0.0, Some(icons::ARROW_LEFT), t!("Back"), Kind::Secondary, None);
            if back_hit.activated {
                with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
                bp.back(f.now);
            }
            return y - top + 120.0 * s;
        }
    };

    let progress = t!("{n} of {total}", n = pos + 1, total = total);
    heading(ui, f, &mut y, &format!("{}  ·  {progress}", t!("Your discovery queue")));

    let advancing = with_store(f.app, f.actions, |st, _| st.bp_discovery_advancing()).unwrap_or(false);
    let next_label = if advancing {
        t!("Saving…")
    } else {
        Store::discovery_next_label(pos, total)
    };

    let access = with_store(f.app, f.actions, |st, cx| st.big_picture_access(cx, id)).flatten();
    if matches!(access, Some(Ok(false))) {
        y = paint::wrapped(
            ui.painter(),
            pos2(left, y),
            t!("This game contains content you chose to hide in your store preferences."),
            w::font(21.0 * s),
            f.t.text_dim,
            width,
            usize::MAX,
        ).bottom() + 24.0 * s;
        let next_id = Id::unique(("bp-dq-next", pos));
        bp.preferred = Some(next_id);
        let (r_next, hit_next) = button(bp, ui, f, next_id, pos2(left, y), 0.0, Some(icons::ARROW_RIGHT), next_label, Kind::Primary, None);
        if hit_next.activated && !advancing {
            if let Some(next_pos) = with_store(f.app, f.actions, |st, cx| st.bp_discovery_advance(cx, pos, id)).flatten() {
                bp.replace_top(Page::DiscoveryQueue(next_pos), f.now);
                return y - top + 120.0 * s;
            }
        }
        let (r_allow, hit_allow) = button(bp, ui, f, Id::unique(("bp-dq-allow", pos)), pos2(r_next.right() + 20.0 * s, y), 0.0, Some(icons::STORE), t!("View page"), Kind::Secondary, None);
        if hit_allow.activated {
            with_store(f.app, f.actions, |st, _| st.allow_big_picture_page(id));
        }
        let (_, hit_back) = button(bp, ui, f, Id::unique(("bp-dq-mature-back", pos)), pos2(r_allow.right() + 20.0 * s, y), 0.0, Some(icons::ARROW_LEFT), t!("Back"), Kind::Secondary, None);
        if hit_back.activated {
            with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
            bp.back(f.now);
        }
        return y - top + 120.0 * s;
    }

    bp.bg_want = Some(id);
    let details = with_store(f.app, f.actions, |st, cx| st.details_for(cx, id)).flatten();
    let header_url = details.as_ref().map(|d| d.header.clone()).unwrap_or_else(|| art::header(id));
    let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&id)) || f.app.local.games.iter().any(|g| g.app_id == id);

    if steam_skin {
        use super::steam_skin_store_extra as ssse;
        let vp = Rect::from_min_size(pos2(f.view.left(), y), vec2(f.view.width(), (f.view.height() - (y - top)).max(460.0 * s)));
        let layout = ssse::compute_discovery_layout(vp, s);
        let title = details
            .as_ref()
            .map(|d| d.name.clone())
            .or_else(|| f.app.state.app_name(id).map(str::to_owned))
            .unwrap_or_else(|| format!("App {id}"));
        let tag_strings: Vec<String> = details
            .as_ref()
            .map(|d| d.genres.iter().take(4).cloned().collect())
            .unwrap_or_default();
        let tag_refs: Vec<&str> = tag_strings.iter().map(String::as_str).collect();
        let price_label = if owned {
            t!("In your library").to_string()
        } else if details.as_ref().is_some_and(|d| d.is_free) {
            t!("Free").to_string()
        } else {
            details
                .as_deref()
                .and_then(crate::builtin::localized_details_price)
                .unwrap_or_default()
        };
        let compat = match details.as_ref().map(|d| d.steam_deck) {
            Some(store::SteamDeckCompat::Verified) => ssse::CompatTier::DeckVerified,
            Some(store::SteamDeckCompat::Playable) => ssse::CompatTier::Playable,
            Some(store::SteamDeckCompat::Unsupported) => ssse::CompatTier::Unsupported,
            _ => ssse::CompatTier::Unknown,
        };
        let demo = f.app.demo;
        let wished = if !owned {
            with_store(f.app, f.actions, |st, cx| {
                (st.wishlist_editable(cx) && (!demo || cx.state.account == "demo")).then(|| st.is_wishlisted(cx, id))
            })
            .flatten()
        } else {
            None
        };

        let next_id = Id::unique(("bp-dq-next", pos));
        let det_id = Id::unique(("bp-dq-details", pos));
        let wish_id = Id::unique(("bp-dq-wish", pos));
        let ignore_id = Id::unique(("bp-dq-ignore", pos));
        bp.preferred = Some(next_id);
        let action_ids = [
            (ssse::DiscoveryAction::Next, next_id),
            (ssse::DiscoveryAction::ViewStorePage, det_id),
            (ssse::DiscoveryAction::AddToWishlist, wish_id),
            (ssse::DiscoveryAction::Ignore, ignore_id),
        ];
        let clip = ui.clip_rect();
        let mut focused_action = None;
        let mut activated_action = None;
        for ((act, aid), rect) in action_ids.into_iter().zip(layout.action_rects.iter()) {
            let hit = bp.focus.item(ui, aid, *rect, clip, Place::Page);
            if hit.focused {
                focused_action = Some(act);
                bp.focus.hide_ring();
            }
            if hit.activated {
                activated_action = Some(act);
            }
        }
        let (original_price_owned, discount_percent) = if !owned {
            details
                .as_ref()
                .and_then(|d| d.price.as_ref())
                .filter(|p| p.discount > 0)
                .map(|p| {
                    let orig = p
                        .initial
                        .filter(|&init| Some(init) != p.final_)
                        .map(|init| store::Price::format(init, &p.currency));
                    (orig, Some(p.discount))
                })
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        let spec = ssse::DiscoveryQueueCardSpec {
            queue_index: pos + 1,
            queue_total: total,
            title: &title,
            tags: &tag_refs,
            price_label: &price_label,
            original_price_label: original_price_owned.as_deref(),
            discount_percent,
            compat,
            focused_action,
            wishlisted: wished.unwrap_or(false),
        };
        ssse::paint_discovery_card(ui.painter(), &layout, &spec, s);
        let _ = w::paint_cover(ui, layout.hero_art, &header_url, paint::radius(6.0 * s));

        let mut extra_y = layout.card.bottom() + 16.0 * s;
        let mut extra_x = layout.card.left();
        let followed = with_store(f.app, f.actions, |st, cx| st.bp_discovery_is_followed(cx, id)).unwrap_or(false);
        let follow_icon = if followed { icons::CHECK } else { icons::BELL };
        let follow_label = if followed { t!("Following") } else { t!("Follow") };
        let (r_follow, hit_follow) = button(
            bp,
            ui,
            f,
            Id::unique(("bp-dq-follow", pos)),
            pos2(extra_x, extra_y),
            0.0,
            Some(follow_icon),
            follow_label,
            Kind::Secondary,
            None,
        );
        if hit_follow.activated {
            with_store(f.app, f.actions, |st, cx| st.bp_discovery_toggle_follow(cx, id));
        }
        extra_x = r_follow.right() + 14.0 * s;
        if pos > 0 {
            let (r_prev, hit_prev) = button(
                bp,
                ui,
                f,
                Id::unique(("bp-dq-prev", pos)),
                pos2(extra_x, extra_y),
                0.0,
                Some(icons::ARROW_LEFT),
                t!("Previous"),
                Kind::Secondary,
                None,
            );
            if hit_prev.activated {
                with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
                bp.replace_top(Page::DiscoveryQueue(pos - 1), f.now);
                return extra_y - top + 96.0 * s;
            }
            extra_x = r_prev.right() + 14.0 * s;
        }
        let (_, hit_back) = button(
            bp,
            ui,
            f,
            Id::unique(("bp-dq-back", pos)),
            pos2(extra_x, extra_y),
            0.0,
            Some(icons::ARROW_LEFT),
            t!("Back"),
            Kind::Secondary,
            None,
        );
        if hit_back.activated {
            with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
            bp.back(f.now);
            return extra_y - top + 96.0 * s;
        }
        extra_y += 76.0 * s;

        if let Some(act) = activated_action {
            match act {
                ssse::DiscoveryAction::Next if !advancing => {
                    if let Some(next_pos) = with_store(f.app, f.actions, |st, cx| st.bp_discovery_advance(cx, pos, id)).flatten() {
                        bp.replace_top(Page::DiscoveryQueue(next_pos), f.now);
                        return extra_y - top + 24.0 * s;
                    }
                }
                ssse::DiscoveryAction::ViewStorePage => {
                    bp.open(Page::StoreApp(id), f.now);
                    return extra_y - top + 24.0 * s;
                }
                ssse::DiscoveryAction::AddToWishlist => {
                    if let Some(is_wished) = wished {
                        with_store(f.app, f.actions, |st, cx| st.toggle_wishlist(cx, id, is_wished));
                    }
                }
                ssse::DiscoveryAction::Ignore if !advancing => {
                    if let Some(next_pos) = with_store(f.app, f.actions, |st, cx| st.bp_discovery_ignore_and_advance(cx, pos, id)).flatten() {
                        bp.replace_top(Page::DiscoveryQueue(next_pos), f.now);
                        return extra_y - top + 24.0 * s;
                    }
                }
                ssse::DiscoveryAction::Next | ssse::DiscoveryAction::Ignore => {}
            }
        }
        return extra_y - top + 24.0 * s;
    }

    let header = Rect::from_min_size(pos2(left, y), vec2(560.0 * s, 262.0 * s));
    let (k, dy) = appear_motion(ui, bp, 0, f.app.prefs.bigpicture_instant_menus);
    let c = paint::faded(ui, header.expand(40.0 * s), k);
    paint::shadow(c.painter(), header, 14.0 * s, s, 0.8, Color32::from_black_alpha(220));
    if !w::paint_cover(&c, header.translate(vec2(0.0, dy * s)), &header_url, paint::radius(14.0 * s)) {
        paint::skeleton(&c, &f.t, header, paint::radius(14.0 * s));
    }

    let tx = header.right() + 40.0 * s;
    let tw = (f.view.right() - f.pad - tx).max(200.0 * s);
    let p = ui.painter().clone();
    match &details {
        Some(d) => {
            let r = paint::wrapped(&p, pos2(tx, y), &d.name, w::font_bold(38.0 * s), f.t.text, tw, 2);
            let mut ty = r.bottom() + 14.0 * s;
            let meta: Vec<String> = [
                d.genres.iter().take(3).cloned().collect::<Vec<_>>().join(", "),
                d.release_date.clone(),
                d.developers.first().cloned().unwrap_or_default(),
            ]
            .into_iter()
            .filter(|x| !x.is_empty())
            .collect();
            if !meta.is_empty() {
                paint::line(&p, pos2(tx, ty), Align2::LEFT_TOP, &meta.join("   ·   "), w::font_medium(18.0 * s), f.t.text_faint, tw);
                ty += 32.0 * s;
            }
            let status_text = if owned {
                t!("In your library").to_string()
            } else if d.is_free {
                t!("Free").to_string()
            } else {
                crate::builtin::localized_details_price(d).unwrap_or_default()
            };
            if !status_text.is_empty() {
                let status_color = if owned { f.t.online } else { f.t.accent };
                paint::line(&p, pos2(tx, ty), Align2::LEFT_TOP, &status_text, w::font_semibold(21.0 * s), status_color, tw);
                ty += 34.0 * s;
            }
            paint::wrapped(&p, pos2(tx, ty), &d.short_description, w::font(20.0 * s), f.t.text_dim, tw, 4);
        }
        None => {
            let name = f.app.state.app_name(id).map(str::to_owned).unwrap_or_else(|| format!("App {id}"));
            p.text(pos2(tx, y), Align2::LEFT_TOP, name, w::font_bold(38.0 * s), f.t.text);
            paint::skeleton(ui, &f.t, Rect::from_min_size(pos2(tx, y + 68.0 * s), vec2(tw.min(620.0 * s), 110.0 * s)), paint::radius(8.0 * s));
        }
    }

    y = header.bottom() + 36.0 * s;
    let next_id = Id::unique(("bp-dq-next", pos));
    bp.preferred = Some(next_id);
    let mut x = left;
    let (r_next, hit_next) = button(bp, ui, f, next_id, pos2(x, y), 0.0, Some(icons::ARROW_RIGHT), next_label, Kind::Primary, None);
    if hit_next.activated && !advancing {
        if let Some(next_pos) = with_store(f.app, f.actions, |st, cx| st.bp_discovery_advance(cx, pos, id)).flatten() {
            bp.replace_top(Page::DiscoveryQueue(next_pos), f.now);
            return y - top + 120.0 * s;
        }
    }
    x = r_next.right() + 18.0 * s;
    let details_label = t!("Game details");
    if x + paint::pill_width(ui, true, details_label, s) > f.view.right() - f.pad {
        x = left;
        y += 88.0 * s;
    }
    let (r_det, hit_det) = button(bp, ui, f, Id::unique(("bp-dq-details", pos)), pos2(x, y), 0.0, Some(icons::STORE), details_label, Kind::Secondary, None);
    if hit_det.activated {
        bp.open(Page::StoreApp(id), f.now);
        return y - top + 120.0 * s;
    }
    x = r_det.right() + 18.0 * s;
    if pos > 0 {
        let prev_label = t!("Previous");
        if x + paint::pill_width(ui, true, prev_label, s) > f.view.right() - f.pad {
            x = left;
            y += 88.0 * s;
        }
        let (r_prev, hit_prev) = button(bp, ui, f, Id::unique(("bp-dq-prev", pos)), pos2(x, y), 0.0, Some(icons::ARROW_LEFT), prev_label, Kind::Secondary, None);
        if hit_prev.activated {
            with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
            bp.replace_top(Page::DiscoveryQueue(pos - 1), f.now);
            return y - top + 120.0 * s;
        }
        x = r_prev.right() + 18.0 * s;
    }
    let demo = f.app.demo;
    if !owned
        && let Some(wished) = with_store(f.app, f.actions, |st, cx| {
            (st.wishlist_editable(cx) && (!demo || cx.state.account == "demo")).then(|| st.is_wishlisted(cx, id))
        }).flatten()
    {
        let w_label = if wished { t!("On your wishlist") } else { t!("Add to wishlist") };
        if x + paint::pill_width(ui, true, w_label, s) > f.view.right() - f.pad {
            x = left;
            y += 88.0 * s;
        }
        let (r_wish, hit_wish) = button(bp, ui, f, Id::unique(("bp-dq-wish", pos)), pos2(x, y), 0.0, Some(icons::HEART), w_label, Kind::Secondary, None);
        if hit_wish.activated {
            with_store(f.app, f.actions, |st, cx| st.toggle_wishlist(cx, id, wished));
        }
        x = r_wish.right() + 18.0 * s;
    }
    let followed = with_store(f.app, f.actions, |st, cx| st.bp_discovery_is_followed(cx, id)).unwrap_or(false);
    let follow_icon = if followed { icons::CHECK } else { icons::BELL };
    let follow_label = if followed { t!("Following") } else { t!("Follow") };
    if x + paint::pill_width(ui, true, follow_label, s) > f.view.right() - f.pad {
        x = left;
        y += 88.0 * s;
    }
    let (r_follow, hit_follow) = button(bp, ui, f, Id::unique(("bp-dq-follow", pos)), pos2(x, y), 0.0, Some(follow_icon), follow_label, Kind::Secondary, None);
    if hit_follow.activated {
        with_store(f.app, f.actions, |st, cx| st.bp_discovery_toggle_follow(cx, id));
    }
    x = r_follow.right() + 18.0 * s;
    let ignored = with_store(f.app, f.actions, |st, cx| st.bp_discovery_is_ignored(cx, id)).unwrap_or(false);
    let ignore_icon = if ignored { icons::EYE } else { icons::EYE_SLASH };
    let ignore_label = if ignored { t!("Interested again") } else { t!("Not interested") };
    if x + paint::pill_width(ui, true, ignore_label, s) > f.view.right() - f.pad {
        x = left;
        y += 88.0 * s;
    }
    let (r_ign, hit_ign) = button(bp, ui, f, Id::unique(("bp-dq-ignore", pos)), pos2(x, y), 0.0, Some(ignore_icon), ignore_label, Kind::Secondary, None);
    if hit_ign.activated && !advancing {
        if let Some(next_pos) = with_store(f.app, f.actions, |st, cx| st.bp_discovery_ignore_and_advance(cx, pos, id)).flatten() {
            bp.replace_top(Page::DiscoveryQueue(next_pos), f.now);
            return y - top + 120.0 * s;
        }
    }
    x = r_ign.right() + 18.0 * s;
    let back_label = t!("Back");
    if x + paint::pill_width(ui, true, back_label, s) > f.view.right() - f.pad {
        x = left;
        y += 88.0 * s;
    }
    let (_, hit_back) = button(bp, ui, f, Id::unique(("bp-dq-back", pos)), pos2(x, y), 0.0, Some(icons::ARROW_LEFT), back_label, Kind::Secondary, None);
    if hit_back.activated {
        with_store(f.app, f.actions, |st, _| st.bp_discovery_cancel());
        bp.back(f.now);
    }
    y - top + 120.0 * s
}

fn store_handoff_meta(handoff: StoreHandoff) -> (&'static str, String) {
    match handoff {
        StoreHandoff::CartCheckout => (t!("Continue to checkout"), "https://store.steampowered.com/cart".into()),
        StoreHandoff::RedeemCode => (t!("Redeem a Steam Wallet code…"), "https://store.steampowered.com/account/redeemwalletcode".into()),
        StoreHandoff::StoreAppGift(id) => (t!("Buy as a gift…"), format!("https://store.steampowered.com/app/{id}/")),
        StoreHandoff::StoreAppPurchase(id) => (t!("Buy in the store window"), format!("https://store.steampowered.com/app/{id}/")),
    }
}

// Capture at the source click, not on the next paint: the account or cart
// can already have changed by the time the confirmation is first displayed.
#[derive(Clone)]
struct StoreReview {
    owner: model::SteamId,
    country: String,
    currency: Option<i32>,
    ticket: std::sync::Arc<()>,
}
impl StoreReview {
    fn capture(state: &client::State, handoff: StoreHandoff) -> Option<Self> {
        // A previously unloaded cart does not block a live wallet or store
        // page. Never accept a cached cart or a failed/updating ticket.
        let ticket = match (&state.cart_status, handoff) {
            (client::CartStatus::Initial(ticket), StoreHandoff::RedeemCode | StoreHandoff::StoreAppPurchase(_) | StoreHandoff::StoreAppGift(_))
                if state.online() && state.phase == client::state::Phase::LoggedIn
                    && state.steam_id != 0 && state.account != "demo" && state.cart.is_none() => ticket.clone(),
            _ => state.cart_ticket()?,
        };
        Some(Self { owner: state.steam_id, country: state.country.clone(),
            currency: state.wallet.map(|w| w.1), ticket })
    }
    fn current(&self, live: Option<&Self>) -> bool {
        live.is_some_and(|v| v.owner == self.owner && v.country == self.country
            && v.currency == self.currency && std::sync::Arc::ptr_eq(&v.ticket, &self.ticket))
    }
}
fn start_store_review(bp: &mut BigPicture, ui: &Ui, state: &client::State, handoff: StoreHandoff) {
    if let Some(scope) = StoreReview::capture(state, handoff) {
        let first = ui.ctx().cumulative_frame_nr();
        ui.ctx().data_mut(|d| d.insert_temp(Id::unique("bp-store-review"), (handoff, first, scope)));
        bp.store_handoff = Some((handoff, first));
        bp.focus.current = Some(store_cancel_focus(handoff));
        bp.focus.by_pointer = false;
    }
}
fn store_cancel_focus(handoff: StoreHandoff) -> Id { Id::unique(("bp-store-handoff-cancel", handoff)) }

#[derive(Debug, PartialEq, Eq)]
enum StoreReviewChoice { Cancel, Open }

fn store_review_choice(cancel: bool, open: bool, settled: bool, frame: u64, first: u64) -> Option<StoreReviewChoice> {
    if !settled { return None; }
    if cancel { return Some(StoreReviewChoice::Cancel); }
    (open && frame > first).then_some(StoreReviewChoice::Open)
}

fn store_handoff_confirm(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    top: f32,
    handoff: StoreHandoff,
    first: u64,
    return_focus: Id,
) -> f32 {
    let frame = ui.ctx().cumulative_frame_nr();
    let page_active = !f.app.exiting
        && bp.active
        && ui.is_enabled()
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::handoff::focused(ui.ctx());
    let current = ui.ctx().data(|d| d.get_temp::<(StoreHandoff, u64, StoreReview)>(Id::unique("bp-store-review")))
        .is_some_and(|(action, opened, scope)| action == handoff && opened == first
            && scope.current(StoreReview::capture(&f.app.state, handoff).as_ref()));
    if !page_active || bp.in_game() || frame < first || !current {
        bp.store_handoff = None;
        bp.focus.current = Some(return_focus);
        bp.focus.by_pointer = false;
        ui.ctx().request_repaint();
        return 0.0;
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 18.0 * s;
    let _steam_skin = paint_steam_viewport_bg(ui, f, top);
    let (title, url) = store_handoff_meta(handoff);
    let notice = Store::external_purchase_notice(&f.app.state.country, f.app.state.wallet.map(|w| w.1));
    heading(ui, f, &mut y, title);
    let mut line = |text: &str, color: Color32| {
        let r = paint::wrapped(ui.painter(), pos2(left, y), text, w::font(20.0 * s), color, width, usize::MAX);
        y = r.bottom() + 14.0 * s;
    };
    line(&notice.region_currency, f.t.text);
    line(notice.regional_restriction, f.t.text_dim);
    line(notice.fee_and_browser_boundary, f.t.away);
    line(&url, f.t.text_faint);
    y += 10.0 * s;

    let cancel_id = store_cancel_focus(handoff);
    let open_id = Id::unique(("bp-store-handoff-open", handoff));
    // Cancel is always the default focus to prevent accidental external handoffs or purchases.
    bp.preferred = Some(cancel_id);
    let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, 64.0 * s));
    let cancel = compact_row(bp, ui, f, cancel_id, row(y), icons::CARET_LEFT, t!("Cancel"), t!("Aurora")).activated;
    y += 76.0 * s;
    let open_label = match handoff {
        StoreHandoff::StoreAppPurchase(_) | StoreHandoff::StoreAppGift(_) => t!("Buy in the store window"),
        _ => t!("Open in browser"),
    };
    let destination = if handoff.product_source().is_some() { t!("Aurora") } else { t!("Opens in your browser") };
    let open = compact_row(bp, ui, f, open_id, row(y), icons::EXTERNAL, open_label, destination).activated;
    let settled = !bp.focus.moved && ui.ctx().current_pass_index() == 0;
    if let Some(choice) = store_review_choice(cancel, open, settled, frame, first) {
        bp.store_handoff = None;
        bp.focus.current = Some(return_focus);
        bp.focus.by_pointer = false;
        if choice == StoreReviewChoice::Open {
            match handoff {
                StoreHandoff::StoreAppPurchase(id) | StoreHandoff::StoreAppGift(id) => {
                    bp.leave(ui.ctx());
                    f.actions.push(Action::Navigate { page: "store".into(), arg: Some(format!("app:{id}")) });
                }
                _ => crate::links::open_page(ui.ctx(), &url),
            }
        }
        ui.ctx().request_repaint();
    }
    y - top + 90.0 * s
}

// Read-only in game mode. No package lookup, browser or cart edits here.
fn cart_page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32) -> f32 {
    if let Some((handoff, first)) = bp.store_handoff
        && matches!(handoff, StoreHandoff::CartCheckout | StoreHandoff::RedeemCode)
    {
        let return_focus = match handoff {
            StoreHandoff::CartCheckout => Id::unique("bp-cart-checkout"),
            StoreHandoff::RedeemCode => Id::unique("bp-cart-redeem"),
            StoreHandoff::StoreAppPurchase(_) | StoreHandoff::StoreAppGift(_) => Id::unique("bp-cart-back"),
        };
        return store_handoff_confirm(bp, ui, f, top, handoff, first, return_focus);
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 16.0 * s;
    let _steam_skin = paint_steam_viewport_bg(ui, f, top);
    if !f.app.demo && let Some(auto_load) = f.app.state.cart_load(false) {
        f.app.client.send(auto_load);
    }
    heading(ui, f, &mut y, t!("Your cart"));
    let note = Store::cart_note(&f.app.state);
    y = paint::wrapped(ui.painter(), pos2(left, y), note, w::font(20.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 12.0 * s;
    let notice = Store::external_purchase_notice(&f.app.state.country, f.app.state.wallet.map(|w| w.1));
    y = paint::wrapped(ui.painter(), pos2(left, y), &notice.region_currency, w::font(18.0 * s), f.t.text, width, usize::MAX).bottom() + 8.0 * s;
    y = paint::wrapped(ui.painter(), pos2(left, y), notice.regional_restriction, w::font(17.5 * s), f.t.text_dim, width, usize::MAX).bottom() + 8.0 * s;
    y = paint::wrapped(ui.painter(), pos2(left, y), notice.fee_and_browser_boundary, w::font(17.5 * s), f.t.away, width, usize::MAX).bottom() + 20.0 * s;
    let mut x = left;
    let (back, hit) = button(bp, ui, f, Id::unique("bp-cart-back"), pos2(x, y), 0.0,
        None, t!("Back"), Kind::Secondary, None);
    if hit.activated {
        bp.back(f.now);
        return y - top + 90.0 * s;
    }
    x = back.right() + 18.0 * s;
    if !f.app.demo && let Some(read) = f.app.state.cart_load(true) {
        let label = if f.app.state.cart.is_some() { t!("Reload cart") } else { t!("Load cart") };
        if x + paint::pill_width(ui, true, label, s) > f.view.right() - f.pad {
            x = left;
            y += 88.0 * s;
        }
        let (r, hit) = button(bp, ui, f, Id::unique("bp-cart-read"), pos2(x, y), 0.0,
            Some(icons::REFRESH), label, Kind::Primary, None);
        if hit.activated {
            f.app.client.send(read);
        }
        x = r.right() + 18.0 * s;
    }
    if !bp.in_game() {
        let checkout_label = t!("Continue to checkout");
        if x + paint::pill_width(ui, true, checkout_label, s) > f.view.right() - f.pad {
            x = left;
            y += 88.0 * s;
        }
        let (r_chk, hit_chk) = button(bp, ui, f, Id::unique("bp-cart-checkout"), pos2(x, y), 0.0,
            Some(icons::EXTERNAL), checkout_label, Kind::Secondary, None);
        if hit_chk.activated {
            start_store_review(bp, ui, &f.app.state, StoreHandoff::CartCheckout);
            ui.ctx().request_repaint();
            return y - top + 90.0 * s;
        }
        x = r_chk.right() + 18.0 * s;
        let redeem_label = t!("Redeem a Steam Wallet code…");
        if x + paint::pill_width(ui, true, redeem_label, s) > f.view.right() - f.pad {
            x = left;
            y += 88.0 * s;
        }
        let (r_redeem, hit_redeem) = button(bp, ui, f, Id::unique("bp-cart-redeem"), pos2(x, y), 0.0,
            Some(icons::EXTERNAL), redeem_label, Kind::Secondary, None);
        if hit_redeem.activated {
            start_store_review(bp, ui, &f.app.state, StoreHandoff::RedeemCode);
            ui.ctx().request_repaint();
            return y - top + 90.0 * s;
        }
        x = r_redeem.right() + 18.0 * s;
        let activate_label = t!("Activate a product…");
        if x + paint::pill_width(ui, true, activate_label, s) > f.view.right() - f.pad {
            x = left;
            y += 88.0 * s;
        }
        let (_, hit_activate) = button(bp, ui, f, Id::unique("bp-cart-activate"), pos2(x, y), 0.0,
            Some(icons::KEY), activate_label, Kind::Secondary, None);
        if hit_activate.activated {
            bp.open_activate_product(f.app.state.steam_id, ui.ctx().cumulative_frame_nr());
            ui.ctx().request_repaint();
            return y - top + 90.0 * s;
        }
    }
    y += 104.0 * s;
    let titles = with_store(f.app, f.actions, |store, _| store.cart_titles()).unwrap_or_default();
    if let Some(lines) = f.app.state.cart.clone() {
        if lines.is_empty() && (f.app.demo || f.app.state.cart_ticket().is_some()) {
            heading(ui, f, &mut y, t!("Your cart is empty"));
        }
        let ticket = (!f.app.demo && !bp.in_game()).then(|| f.app.state.cart_ticket()).flatten();
        for (i, line) in lines.iter().enumerate() {
            let label = Store::cart_label(&line, &titles);
            let price = crate::builtin::localized_price_label(line.price.trim());
            let rm_w = if ticket.is_some() { paint::pill_width(ui, true, t!("Remove"), s) + 14.0 * s } else { 0.0 };
            let rect = Rect::from_min_size(pos2(left, y), vec2((width - rm_w).max(160.0 * s), 70.0 * s));
            compact_row(bp, ui, f, Id::unique(("bp-cart-row", i)), rect, icons::CART, &label, &price);
            if let Some(ticket) = ticket.as_ref() {
                let (_, rm_hit) = button(
                    bp, ui, f, Id::unique(("bp-cart-rm", line.line_item_id, i)),
                    pos2(rect.right() + 14.0 * s, y), 0.0, Some(icons::X), t!("Remove"), Kind::Secondary, None,
                );
                if rm_hit.activated {
                    f.app.client.send(Command::CartRemove { line_item_id: line.line_item_id, ticket: ticket.clone() });
                }
            }
            y += 82.0 * s;
        }
    }
    y - top + 24.0 * s
}

fn market_money(cents: u64, currency: i32) -> String {
    if cents == 0 || model::currency(currency).0.is_empty() {
        t!("Unknown").to_string()
    } else {
        model::format_money(cents.min(i64::MAX as u64) as i64, currency)
    }
}

fn market_buy_order_summary(order: &model::BuyOrder) -> (String, String) {
    let base = if order.name.trim().is_empty() {
        order.market_hash_name.trim()
    } else {
        order.name.trim()
    };
    let title = if order.quantity > 0 {
        format!("{base} · {}/{}", order.remaining, order.quantity)
    } else {
        base.to_string()
    };
    (title, market_money(order.price, order.currency))
}

fn market_history_kind_label(kind: model::MarketHistoryKind) -> &'static str {
    match kind {
        model::MarketHistoryKind::Sold => t!("Sold"),
        model::MarketHistoryKind::Purchased => t!("Purchased"),
        model::MarketHistoryKind::Listed => t!("Listed"),
        model::MarketHistoryKind::Cancelled => t!("Cancelled"),
        model::MarketHistoryKind::Other(_) => t!("Unknown"),
    }
}

fn market_history_summary(entry: &model::MarketHistoryEntry) -> (String, String) {
    let kind = market_history_kind_label(entry.kind);
    let base = if entry.name.trim().is_empty() {
        entry.market_hash_name.trim()
    } else {
        entry.name.trim()
    };
    let title = if entry.time > 0 {
        format!("{base} · {kind} · {}", ui::ago(entry.time))
    } else {
        format!("{base} · {kind}")
    };
    let price = if entry.price == 0 {
        t!("Unknown").to_string()
    } else if entry.amount > 1 {
        format!("{} × {}", entry.amount, market_money(entry.price, entry.currency))
    } else {
        market_money(entry.price, entry.currency)
    };
    (title, price)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WishlistRow {
    app_id: AppId,
    rank: usize,
    added: u64,
    name: String,
    discount: u8,
    price_label: String,
}

fn filter_and_sort_wishlist_rows(
    rows: &[WishlistRow],
    filter: client::wishlist::WishlistFilter,
    sort: client::wishlist::WishlistSort,
) -> Vec<WishlistRow> {
    use client::wishlist::{WishlistFilter, WishlistSort};
    let mut out: Vec<WishlistRow> = rows
        .iter()
        .filter(|r| match filter {
            WishlistFilter::All => true,
            WishlistFilter::OnSale => r.discount > 0,
        })
        .cloned()
        .collect();
    match sort {
        WishlistSort::Rank => out.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.app_id.cmp(&b.app_id))),
        WishlistSort::Discount => out.sort_by(|a, b| b.discount.cmp(&a.discount).then_with(|| a.rank.cmp(&b.rank))),
        WishlistSort::Name => out.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.app_id.cmp(&b.app_id))
        }),
        WishlistSort::Added => out.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.rank.cmp(&b.rank))),
    }
    out
}

const BP_WISHLIST_PAGE_SIZE: usize = 30;

/// Compute `(clamped_page, total_pages, start_idx, end_idx)` for bounded Big Picture wishlist pagination.
fn wishlist_page_window(total: usize, page: usize, page_size: usize) -> (usize, usize, usize, usize) {
    let size = page_size.max(1);
    if total == 0 {
        return (0, 1, 0, 0);
    }
    let total_pages = total.div_ceil(size);
    let clamped_page = page.min(total_pages - 1);
    let start = clamped_page * size;
    let end = (start + size).min(total);
    (clamped_page, total_pages, start, end)
}

fn wishlist_focus_view(visit: u64, page: usize, filter: client::wishlist::WishlistFilter,
    sort: client::wishlist::WishlistSort) -> Id {
    Id::unique(("bp-wish-destination", visit, page, filter as u8, sort as u8))
}

fn take_wishlist_focus(pending: &mut Option<super::steam_skin_store_extra::WishlistPageFocus>,
    owner: model::SteamId, view: Id, frame: u64, manual: bool, registered: &[AppId]) -> Option<Id> {
    let ticket = (*pending)?;
    // egui may render the newly selected page again during the issuing frame.
    // Never consume the ticket on that pass, but immediately revoke a new scope or input.
    if !manual && ticket.owner == owner && ticket.view == view && ticket.issued_frame == frame { return None; }
    pending.take()?.destination(owner, view, frame, manual, registered)
}

pub(super) fn wishlist_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    use client::wishlist::{WishlistFilter, WishlistSort};

    let s = f.s;
    let left = f.view.left() + f.pad;
    let right = f.view.right() - f.pad;
    let width = (right - left).max(200.0);
    let mut y = top + 24.0 * s;
    let steam_skin = paint_steam_viewport_bg(ui, f, top);

    if !f.app.demo
        && let Some(load) = f.app.state.wishlist_load(false)
    {
        f.app.client.send(load);
    }

    let owner = f.app.state.steam_id;
    let frame = ui.ctx().cumulative_frame_nr();
    let visit = bp.page_since.to_bits();
    // One per viewport, not per owner: a switch must discard the old ticket.
    let focus_key = Id::unique(("bp-wish-page-focus", ui.ctx().viewport_id()));
    let mut pending_focus = ui.ctx().data(|d| d.get_temp::<super::steam_skin_store_extra::WishlistPageFocus>(focus_key));
    let state_key = Id::unique(("bp-wishlist-view-state", owner));
    let (mut filter, mut sort, mut page) = ui
        .ctx()
        .data(|d| d.get_temp::<(WishlistFilter, WishlistSort, usize)>(state_key))
        .unwrap_or((WishlistFilter::All, WishlistSort::Rank, 0));
    let prev_filter = filter;
    let prev_sort = sort;

    heading(ui, f, &mut y, t!("Your wishlist"));

    let raw_entries: Vec<(AppId, u64)> = f.app.state.wishlist.clone().unwrap_or_default();
    let app_ids: Vec<AppId> = raw_entries.iter().map(|(id, _)| *id).collect();
    let batch = if app_ids.is_empty() {
        Some(crate::builtin::store::WishlistItemsBatch {
            items: std::sync::Arc::from(Vec::new()),
            total_requested: 0,
            done: true,
            error: None,
        })
    } else {
        with_store(f.app, f.actions, |st, cx| st.bp_wishlist_items(cx, &app_ids)).flatten()
    };
    let batch_map: std::collections::HashMap<AppId, &store::query::QueryItem> = match &batch {
        Some(b) => b.items.iter().map(|it| (it.app_id, it)).collect(),
        None => std::collections::HashMap::new(),
    };
    let mut all_rows: Vec<WishlistRow> = Vec::with_capacity(raw_entries.len());
    for (rank, (app_id, added)) in raw_entries.into_iter().enumerate() {
        let item = batch_map.get(&app_id).copied();
        let name = item
            .map(|it| it.name.clone())
            .filter(|n| !n.trim().is_empty())
            .or_else(|| f.app.state.app_name(app_id).map(String::from))
            .unwrap_or_else(|| format!("App {app_id}"));
        let discount = item.map_or(0, |it| it.price.discount);
        let price_label = item
            .map(|it| {
                if it.is_free {
                    t!("Free").to_string()
                } else if let Some(formatted) = &it.formatted_price {
                    formatted.clone()
                } else if let Some(cents) = it.price.final_ {
                    store::Price::format(cents, &it.price.currency)
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        all_rows.push(WishlistRow {
            app_id,
            rank,
            added,
            name,
            discount,
            price_label,
        });
    }

    let on_sale_count = all_rows.iter().filter(|r| r.discount > 0).count();
    let batch_done = batch.as_ref().is_some_and(|b| b.done);
    let batch_failed = batch.as_ref().is_some_and(|b| b.done && b.items.is_empty() && b.error.is_some());
    let batch_loading = !all_rows.is_empty() && !batch_done;
    let hydrated_count = batch.as_ref().map_or(0, |b| b.items.len());
    let total_requested = batch.as_ref().map_or(all_rows.len(), |b| b.total_requested.max(all_rows.len()));
    let batch_missing = if batch_done && !batch_failed {
        all_rows.len().saturating_sub(hydrated_count)
    } else {
        0
    };
    if !all_rows.is_empty() {
        let mut summary = t!("{n} games · {sale} on sale now", n = all_rows.len(), sale = on_sale_count);
        if batch_loading {
            if hydrated_count > 0 {
                summary = format!("{summary}  ·  {} ({hydrated_count} / {total_requested})", t!("Loading…"));
            } else {
                summary = format!("{summary}  ·  {}", t!("Loading…"));
            }
        } else if batch_failed {
            summary = format!("{summary}  ·  {}", t!("Couldn't load the games on your wishlist."));
        } else if batch_missing > 0 {
            summary = format!(
                "{summary}  ·  {}",
                t!("Store details unavailable for {n} wishlist entries.", n = batch_missing)
            );
        }
        paint::line(
            ui.painter(),
            pos2(left, y),
            Align2::LEFT_TOP,
            &summary,
            w::font_medium(19.0 * s),
            if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim },
            width,
        );
        y += 34.0 * s;
    }

    // Filter & sort chips + safe browser handoff (>= 44px controls).
    let mut x = left;
    let chip_gap = 12.0 * s;
    let place_chip = |bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, icon: Option<&str>, label: &str, active: bool, x: &mut f32, y: &mut f32| -> bool {
        let wdt = paint::pill_width(ui, icon.is_some(), label, s);
        if *x > left && *x + wdt > right {
            *x = left;
            *y += 76.0 * s;
        }
        let (r, hit) = button(bp, ui, f, id, pos2(*x, *y), 0.0, icon, label, if active { Kind::Primary } else { Kind::Secondary }, None);
        *x = r.right() + chip_gap;
        hit.activated
    };

    if place_chip(bp, ui, f, Id::unique("bp-wish-filter-all"), None, t!("All"), filter == WishlistFilter::All, &mut x, &mut y) {
        filter = WishlistFilter::All;
    }
    if place_chip(bp, ui, f, Id::unique("bp-wish-filter-sale"), Some(icons::TAG), t!("On sale"), filter == WishlistFilter::OnSale, &mut x, &mut y) {
        filter = WishlistFilter::OnSale;
    }
    if place_chip(bp, ui, f, Id::unique("bp-wish-sort-rank"), Some(icons::SORT), t!("Default"), sort == WishlistSort::Rank, &mut x, &mut y) {
        sort = WishlistSort::Rank;
    }
    if place_chip(bp, ui, f, Id::unique("bp-wish-sort-discount"), Some(icons::SORT), t!("Specials"), sort == WishlistSort::Discount, &mut x, &mut y) {
        sort = WishlistSort::Discount;
    }
    if place_chip(bp, ui, f, Id::unique("bp-wish-sort-name"), Some(icons::SORT), t!("Name"), sort == WishlistSort::Name, &mut x, &mut y) {
        sort = WishlistSort::Name;
    }
    if !bp.in_game()
        && place_chip(bp, ui, f, Id::unique("bp-wish-open-browser"), Some(icons::EXTERNAL), t!("Open in browser"), false, &mut x, &mut y)
    {
        crate::links::open_page(ui.ctx(), "https://store.steampowered.com/wishlist/");
    }
    if !f.app.demo
        && let Some(retry) = f.app.state.wishlist_load(true)
        && place_chip(bp, ui, f, Id::unique("bp-wish-reload"), Some(icons::REFRESH), t!("Reload wishlist"), false, &mut x, &mut y)
    {
        with_store(f.app, f.actions, |st, _| st.bp_retry_wishlist_items());
        f.app.client.send(retry);
    } else if batch_done
        && (batch_failed || batch_missing > 0)
        && place_chip(bp, ui, f, Id::unique("bp-wish-retry-items"), Some(icons::REFRESH), t!("Try again"), false, &mut x, &mut y)
    {
        with_store(f.app, f.actions, |st, _| st.bp_retry_wishlist_items());
        ui.ctx().request_repaint();
    }

    if filter != prev_filter || sort != prev_sort {
        page = 0;
        pending_focus = None;
    }
    y += 86.0 * s;

    let visible = filter_and_sort_wishlist_rows(&all_rows, filter, sort);
    if visible.is_empty() {
        ui.ctx().data_mut(|d| {
            d.insert_temp(state_key, (filter, sort, 0usize));
            d.remove::<super::steam_skin_store_extra::WishlistPageFocus>(focus_key);
        });
        let (title, body) = if all_rows.is_empty() {
            (
                t!("Your wishlist is empty"),
                t!("Add games from their store pages and you'll be told when they go on sale."),
            )
        } else {
            (t!("No matching games"), t!("Clear filters"))
        };
        if empty(bp, ui, f, y, icons::HEART, title, body, Some((icons::STORE, t!("Store")))) == Some(true) {
            bp.switch_tab(Tab::Store, f.now, true);
        }
        return y - top + 380.0 * s;
    }

    let (clamped_page, total_pages, start, end) =
        wishlist_page_window(visible.len(), page, BP_WISHLIST_PAGE_SIZE);
    page = clamped_page;
    let page_rows = &visible[start..end];

    let is_demo = f.app.demo;
    let editable = !bp.in_game()
        && with_store(f.app, f.actions, |st, cx| {
            st.wishlist_editable(cx) && (!is_demo || cx.state.account == "demo")
        })
        .unwrap_or(false);
    let row_h = (60.0 * s).max(44.0);
    let remove_w = if editable {
        paint::pill_width(ui, true, t!("Remove from wishlist"), s * 0.9).min(width * 0.36)
    } else {
        0.0
    };
    let main_w = if editable { (width - remove_w - 14.0 * s).max(160.0) } else { width };
    for (idx, row) in page_rows.iter().enumerate() {
        let value = if row.discount > 0 && !row.price_label.is_empty() {
            format!("-{}%  ·  {}", row.discount, row.price_label)
        } else if row.discount > 0 {
            format!("-{}%", row.discount)
        } else {
            row.price_label.clone()
        };
        let row_id = Id::unique(("bp-wish-row", row.app_id));
        if idx == 0 {
            bp.preferred = Some(row_id);
        }
        let rect = Rect::from_min_size(pos2(left, y), vec2(main_w, row_h));
        let hit = compact_row(bp, ui, f, row_id, rect, icons::HEART, &row.name, &value);
        if hit.activated {
            bp.open(Page::StoreApp(row.app_id), f.now);
        }
        if editable {
            let rem_rect = Rect::from_min_size(pos2(rect.right() + 14.0 * s, y), vec2(remove_w, row_h));
            let rem_hit = compact_row(
                bp,
                ui,
                f,
                Id::unique(("bp-wish-remove", row.app_id)),
                rem_rect,
                icons::X,
                t!("Remove from wishlist"),
                "",
            );
            if rem_hit.activated {
                with_store(f.app, f.actions, |st, cx| st.toggle_wishlist(cx, row.app_id, true));
                ui.ctx().request_repaint();
            }
        }
        y = rect.bottom() + 10.0 * s;
    }

    // All (at most 30) new row IDs have now registered. A manual direction,
    // pointer choice or Tab takes priority; no focus is ever put on a filter by this handoff.
    if pending_focus.is_some() {
        let ids: Vec<AppId> = page_rows.iter().map(|row| row.app_id).collect();
        let manual = bp.focus.last_dir.is_some() || ui.input(|i| i.key_pressed(egui::Key::Tab)
            || i.pointer.any_pressed() || (bp.focus.by_pointer && i.pointer.delta() != egui::Vec2::ZERO));
        if let Some(id) = take_wishlist_focus(&mut pending_focus, owner, wishlist_focus_view(visit, page, filter, sort), frame, manual, &ids) {
            bp.focus.current = Some(id);
            bp.focus.by_pointer = false;
            bp.focus.moved = true;
            bp.preferred = Some(id);
            ui.ctx().request_repaint();
        }
    }
    if total_pages > 1 {
        y += 8.0 * s;
        let mut px = left;
        let mut page_changed = false;
        if page > 0 {
            let (r_prev, hit_prev) = button(
                bp,
                ui,
                f,
                Id::unique("bp-wish-page-prev"),
                pos2(px, y),
                0.0,
                Some(icons::ARROW_LEFT),
                t!("Previous"),
                Kind::Secondary,
                None,
            );
            if hit_prev.activated {
                page = page.saturating_sub(1);
                page_changed = true;
            }
            px = r_prev.right() + 14.0 * s;
        }
        if page + 1 < total_pages {
            let (r_next, hit_next) = button(
                bp,
                ui,
                f,
                Id::unique("bp-wish-page-next"),
                pos2(px, y),
                0.0,
                Some(icons::ARROW_RIGHT),
                t!("Next"),
                Kind::Secondary,
                None,
            );
            if hit_next.activated {
                page = (page + 1).min(total_pages - 1);
                page_changed = true;
            }
            px = r_next.right() + 16.0 * s;
        }
        if page_changed {
            let (_, _, next_start, next_end) = wishlist_page_window(visible.len(), page, BP_WISHLIST_PAGE_SIZE);
            // Keep this frame's real pager focused until next frame registers the
            // destination. Clearing it now makes Focus::end fall back to the All chip.
            pending_focus = visible[next_start..next_end].iter().find(|row| row.app_id != 0).map(|row|
                super::steam_skin_store_extra::WishlistPageFocus { owner, issued_frame: frame,
                    view: wishlist_focus_view(visit, page, filter, sort), first_app: row.app_id });
            let sc = bp.scroller("page");
            sc.pos = 0.0;
            sc.target = 0.0;
            ui.ctx().request_repaint();
        }
        let page_summary = format!("{} / {}  ·  {}", page + 1, total_pages, visible.len());
        paint::line(
            ui.painter(),
            pos2(px, y + 30.0 * s),
            Align2::LEFT_CENTER,
            &page_summary,
            w::font_medium(16.0 * s),
            if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim },
            (right - px).max(80.0),
        );
        y += 76.0 * s;
    }

    ui.ctx().data_mut(|d| {
        d.insert_temp(state_key, (filter, sort, page));
        if let Some(ticket) = pending_focus { d.insert_temp(focus_key, ticket); }
        else { d.remove::<super::steam_skin_store_extra::WishlistPageFocus>(focus_key); }
    });
    y - top + 60.0 * s
}

// A selection carries only a buyer-facing price and the identity needed for a read.
#[derive(Clone, Copy)]
struct MarketPreviewRow<'a> { buyer: u64, currency: i32, app: AppId, hash: &'a str }

impl MarketPreviewRow<'_> {
    fn retry_id(self, owner: model::SteamId, row_id: Id) -> Id {
        Id::unique(("bp-market-fee-retry", owner, row_id, self.app, self.hash, self.currency))
    }
}

fn market_history_buyer(entry: &model::MarketHistoryEntry) -> u64 {
    // Sold history records the seller's receipt, not the historical buyer gross.
    match entry.kind {
        model::MarketHistoryKind::Listed | model::MarketHistoryKind::Cancelled
        | model::MarketHistoryKind::Purchased => entry.price,
        _ => 0,
    }
}

fn market_preview_index(rows: impl Iterator<Item = (usize, bool, bool)>) -> Option<usize> {
    let mut first_visible = None;
    for (i, has_focus, visible) in rows {
        if has_focus { return Some(i); }
        if visible && first_visible.is_none() { first_visible = Some(i); }
    }
    first_visible
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarketReadKey { owner: model::SteamId, app: AppId, hash: String, currency: i32 }

#[derive(Clone, Default)]
struct MarketQuoteReads {
    recent: std::collections::VecDeque<(MarketReadKey, f64)>,
}

#[derive(Debug, PartialEq)]
enum MarketRead { Send, Wait(f64), Hold }

impl MarketQuoteReads {
    // Remember attempted reads, including missing/error replies. A repaint, skin
    // switch or focus bounce cannot resubmit them. A deliberate retry is rate-limited.
    fn claim(&mut self, key: MarketReadKey, now: f64, retry: bool) -> MarketRead {
        const ITEM_RETRY: f64 = 5.0;
        const GLOBAL_GAP: f64 = 1.0;
        if !now.is_finite() { return MarketRead::Hold; }
        let old = self.recent.iter().position(|(k, _)| *k == key);
        if let Some(i) = old {
            if !retry || now - self.recent[i].1 < ITEM_RETRY { return MarketRead::Hold; }
        }
        if let Some((_, last)) = self.recent.back() {
            let elapsed = now - last;
            if elapsed < 0.0 { return MarketRead::Hold; }
            if elapsed < GLOBAL_GAP { return MarketRead::Wait(GLOBAL_GAP - elapsed); }
        }
        if let Some(i) = old { self.recent.remove(i); }
        if self.recent.len() >= 64 { self.recent.pop_front(); }
        self.recent.push_back((key, now));
        MarketRead::Send
    }
}

fn market_fee_card(bp: &mut BigPicture, ui: &Ui, f: &Frame, row_id: Id,
    row: MarketPreviewRow<'_>, left: f32, width: f32, y: f32, steam: bool) -> f32 {
    use super::steam_skin::SpPalette;
    use super::steam_skin_store_extra::MarketFeeGate as Gate;
    let state = &f.app.state;
    let owner = state.steam_id;
    let gate = if f.app.demo || state.account == "demo" {
        Gate::Missing { retry: false }
    } else {
        crate::builtin::inventory::Inventory::listing_preview_gate(state, row.app, row.hash, row.currency)
    };
    let fee = (gate == Gate::ReviewOnly).then(|| {
        let rules = state.market_fee_rules(row.app, row.hash)?;
        client::market::checked_seller_fee_preview(row.buyer, state.market_currency(), None, Some(&rules))
            .ok().filter(|quote| quote.buyer_pays == row.buyer)
    }).flatten();
    let line = if let Some(q) = fee {
        // A verified zero component is zero, not an unavailable price.
        let money = |n: u64| format!("{} {}.{:02}", model::currency(row.currency).0, n / 100, n % 100);
        format!("{}: {}   |   {}: {}   |   {}: {}   |   {}: {}",
            t!("Buyer pays"), money(q.buyer_pays), t!("You receive"), money(q.you_receive),
            t!("Steam fee"), money(q.steam_fee), t!("Game fee"), money(q.game_fee))
    } else if gate != Gate::Restricted && state.market_currency() != Some(row.currency) {
        Gate::wallet_unavailable_reason().to_owned()
    } else { gate.reason().unwrap_or_else(|| t!("Market fees unavailable. Selling is disabled.")).to_owned() };
    let s = f.s;
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, 56.0 * s));
    if steam {
        let rr = paint::radius(6.0 * s);
        ui.painter().rect_filled(rect, rr, SpPalette::GREYNEUTRAL_6);
        ui.painter().rect_stroke(rect, rr, egui::Stroke::new(s, SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
    }
    paint::line(ui.painter(), pos2(left + 16.0 * s, rect.center().y), Align2::LEFT_CENTER,
        &line, w::font_medium(15.5 * s), if steam { SpPalette::GREYNEUTRAL_12 } else { f.t.text },
        (width - 32.0 * s).max(1.0));
    let mut bottom = rect.bottom() + 10.0 * s;
    if gate == (Gate::Missing { retry: true }) {
        let (r, hit) = button(bp, ui, f, row.retry_id(owner, row_id), pos2(left, bottom), 0.0,
            Some(icons::REFRESH), t!("Retry"), Kind::Secondary, None);
        bottom = r.bottom() + 10.0 * s;
        // Validate the live item and wallet again. This sole command factory
        // emits a full read with the live country and has no transaction path.
        if state.market_currency() == Some(row.currency)
            && let Some(read) = Gate::retry_quote(state, owner, row.app, row.hash, None, false, false) {
            let key = MarketReadKey { owner, app: row.app, hash: row.hash.to_owned(), currency: row.currency };
            let decision = ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<MarketQuoteReads>(
                Id::unique("bp-market-fee-reads")).claim(key, f.now, hit.activated));
            match decision {
                MarketRead::Send => { f.app.client.send(read); ui.ctx().request_repaint(); }
                MarketRead::Wait(seconds) => ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(seconds)),
                MarketRead::Hold => {}
            }
        }
    }
    bottom
}

// Choose before layout so AuroraDefault can put the card immediately below
// the selected row, rather than below the entire market list. Retry retains its row.
fn default_market_rows<'a, T>(bp: &mut BigPicture, ui: &Ui, f: &Frame, entries: &'a [T],
    top: f32, left: f32, width: f32, icon: &str,
    identify: impl Fn(usize, &'a T) -> (Id, MarketPreviewRow<'a>),
    describe: impl Fn(&T) -> (String, String)) -> f32 {
    let s = f.s;
    let row_rect = |y| Rect::from_min_size(pos2(left, y), vec2(width, 70.0 * s));
    let clip = ui.clip_rect().intersect(f.view);
    let owner = f.app.state.steam_id;
    let selected = market_preview_index(entries.iter().enumerate().map(|(i, entry)| {
        let (id, row) = identify(i, entry);
        let current = bp.focus.current;
        (i, current == Some(id) || current == Some(row.retry_id(owner, id)),
            row_rect(top + i as f32 * 82.0 * s).intersect(clip).is_positive())
    }));
    let mut y = top;
    for (i, entry) in entries.iter().enumerate() {
        let (id, row) = identify(i, entry);
        let (label, price) = describe(entry);
        compact_row(bp, ui, f, id, row_rect(y), icon, &label, &price);
        y += 82.0 * s;
        if selected == Some(i) { y = market_fee_card(bp, ui, f, id, row, left, width, y, false); }
    }
    y
}

// Read-only Community Market view in Big Picture: Buy Orders, Transaction History, and Active Listings.
// Zero automatic trade, sell, or cancel mutations.
fn market_page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, tab: MarketTab) -> f32 {
    if !f.app.demo && f.app.state.online() && f.app.state.steam_id != 0 && bp.market_requested != Some(f.app.state.steam_id) {
        bp.market_requested = Some(f.app.state.steam_id);
        if f.app.state.my_listings.is_none() {
            f.app.client.send(Command::LoadMyListings);
        }
        if f.app.state.market_history.is_none() {
            f.app.client.send(Command::LoadMarketHistory);
        }
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 16.0 * s;
    let steam_skin = paint_steam_viewport_bg(ui, f, top);
    if steam_skin {
        use super::steam_skin::SpPalette;
        use super::steam_skin_store_extra as ssse;
        enum SteamMarketStatus<'a> {
            Ready,
            Loading(&'a str),
            Error(&'a str, &'a str),
            Empty(&'a str),
        }
        // Build read-only price-history sparkline points & listing rows for the active tab.
        let mut price_points: Vec<ssse::MarketPricePoint> = Vec::new();
        let mut currency_symbol = "$".to_string();
        if let Some(Ok(history)) = &f.app.state.market_history {
            for entry in history.entries.iter().rev().take(24) {
                if entry.price > 0 {
                    let sym = model::currency(entry.currency).0;
                    if !sym.is_empty() {
                        currency_symbol = sym.to_string();
                    }
                    price_points.push(ssse::MarketPricePoint {
                        price: entry.price as f32 / 100.0,
                    });
                }
            }
        }
        const STEAM_MARKET_PAGE_SIZE: usize = 8;
        let page_key = Id::unique(("bp-market-page", tab));
        let mut page = ui.ctx().data(|d| d.get_temp::<usize>(page_key)).unwrap_or(0);
        let mut row_owned: Vec<(String, String, String, bool)> = Vec::new();
        let mut row_prices = Vec::new();
        let mut total_items: usize = 0;
        let status = match tab {
            MarketTab::BuyOrders => match &f.app.state.my_listings {
                None => SteamMarketStatus::Loading(t!("Loading your listings…")),
                Some(Err(err)) => SteamMarketStatus::Error(t!("Couldn't load your listings"), err.as_str()),
                Some(Ok(data)) => {
                    total_items = data.buy_orders.len();
                    let total_pages = total_items.div_ceil(STEAM_MARKET_PAGE_SIZE).max(1);
                    page = page.min(total_pages - 1);
                    let start = page * STEAM_MARKET_PAGE_SIZE;
                    for order in data.buy_orders.iter().skip(start).take(STEAM_MARKET_PAGE_SIZE) {
                        let (title, price) = market_buy_order_summary(order);
                        row_owned.push((title, price, t!("Buy orders").to_string(), true));
                        row_prices.push((order.price, order.currency, order.app_id, order.market_hash_name.clone()));
                    }
                    if row_owned.is_empty() {
                        SteamMarketStatus::Empty(t!("No buy orders right now"))
                    } else {
                        SteamMarketStatus::Ready
                    }
                }
            },
            MarketTab::History => match &f.app.state.market_history {
                None => SteamMarketStatus::Loading(t!("Loading…")),
                Some(Err(err)) => SteamMarketStatus::Error(t!("Couldn't load your market history"), err.as_str()),
                Some(Ok(history)) => {
                    total_items = history.entries.len();
                    let total_pages = total_items.div_ceil(STEAM_MARKET_PAGE_SIZE).max(1);
                    page = page.min(total_pages - 1);
                    let start = page * STEAM_MARKET_PAGE_SIZE;
                    for entry in history.entries.iter().skip(start).take(STEAM_MARKET_PAGE_SIZE) {
                        let (title, price) = market_history_summary(entry);
                        row_owned.push((title, price, market_history_kind_label(entry.kind).to_string(), false));
                        row_prices.push((market_history_buyer(entry), entry.currency, entry.app_id, entry.market_hash_name.clone()));
                    }
                    if row_owned.is_empty() {
                        SteamMarketStatus::Empty(t!("No market history yet"))
                    } else {
                        SteamMarketStatus::Ready
                    }
                }
            },
            MarketTab::Listings => match &f.app.state.my_listings {
                None => SteamMarketStatus::Loading(t!("Loading your listings…")),
                Some(Err(err)) => SteamMarketStatus::Error(t!("Couldn't load your listings"), err.as_str()),
                Some(Ok(data)) => {
                    total_items = data.listings.len();
                    let total_pages = total_items.div_ceil(STEAM_MARKET_PAGE_SIZE).max(1);
                    page = page.min(total_pages - 1);
                    let start = page * STEAM_MARKET_PAGE_SIZE;
                    for l in data.listings.iter().skip(start).take(STEAM_MARKET_PAGE_SIZE) {
                        let price = if l.amount > 1 && l.buyer_pays > 0 {
                            format!("{} × {}", l.amount, market_money(l.buyer_pays, l.currency))
                        } else {
                            market_money(l.buyer_pays, l.currency)
                        };
                        row_owned.push((l.name.clone(), price, t!("On sale").to_string(), true));
                        row_prices.push((l.buyer_pays, l.currency, l.app_id, l.market_hash_name.clone()));
                    }
                    if row_owned.is_empty() {
                        SteamMarketStatus::Empty(t!("Nothing on the market"))
                    } else {
                        SteamMarketStatus::Ready
                    }
                }
            },
        };
        let total_pages = total_items.div_ceil(STEAM_MARKET_PAGE_SIZE).max(1);
        page = page.min(total_pages - 1);
        let vp = Rect::from_min_size(pos2(f.view.left(), y), vec2(f.view.width(), f.view.height().max(540.0 * s)));
        let layout = ssse::compute_market_layout(vp, s, row_owned.len());
        let active_ssse_tab = match tab {
            MarketTab::BuyOrders => ssse::MarketTab::BuyOrders,
            MarketTab::History => ssse::MarketTab::History,
            MarketTab::Listings => ssse::MarketTab::Listings,
        };
        let clip = ui.clip_rect();
        let tab0_id = Id::unique("bp-market-tab-orders");
        let tab1_id = Id::unique("bp-market-tab-history");
        let tab2_id = Id::unique("bp-market-tab-listings");
        bp.preferred = Some(match active_ssse_tab {
            ssse::MarketTab::BuyOrders => tab0_id,
            ssse::MarketTab::History => tab1_id,
            ssse::MarketTab::Listings => tab2_id,
        });
        let hit_t0 = bp.focus.item(ui, tab0_id, layout.tab_rects[0], clip, Place::Page);
        let hit_t1 = bp.focus.item(ui, tab1_id, layout.tab_rects[1], clip, Place::Page);
        let hit_t2 = bp.focus.item(ui, tab2_id, layout.tab_rects[2], clip, Place::Page);
        let focused_tab = if hit_t0.focused {
            Some(ssse::MarketTab::BuyOrders)
        } else if hit_t1.focused {
            Some(ssse::MarketTab::History)
        } else if hit_t2.focused {
            Some(ssse::MarketTab::Listings)
        } else {
            None
        };
        if focused_tab.is_some() {
            bp.focus.hide_ring();
        }
        if hit_t0.activated && tab != MarketTab::BuyOrders {
            bp.replace_top(Page::Market(MarketTab::BuyOrders), f.now);
            return layout.panel.bottom() - top + 24.0 * s;
        }
        if hit_t1.activated && tab != MarketTab::History {
            bp.replace_top(Page::Market(MarketTab::History), f.now);
            return layout.panel.bottom() - top + 24.0 * s;
        }
        if hit_t2.activated && tab != MarketTab::Listings {
            bp.replace_top(Page::Market(MarketTab::Listings), f.now);
            return layout.panel.bottom() - top + 24.0 * s;
        }
        let displayed_page = page;
        let mut row_specs: Vec<ssse::MarketListingRowSpec<'_>> = Vec::with_capacity(row_owned.len());
        for (i, (item_name, listing_price, status, highlight)) in row_owned.iter().enumerate() {
            let focused = layout
                .row_rects
                .get(i)
                .is_some_and(|r| bp.focus.item(ui, Id::unique(("bp-market-steam-row", tab, page, i)), *r, clip, Place::Page).focused);
            if focused {
                bp.focus.hide_ring();
            }
            row_specs.push(ssse::MarketListingRowSpec {
                item_name,
                listing_price,
                status,
                highlight_status: *highlight,
                focused,
            });
        }
        let view_spec = ssse::MarketViewSpec {
            title: t!("Community Market"),
            active_tab: active_ssse_tab,
            focused_tab,
            currency_symbol: &currency_symbol,
            price_history: &price_points,
            rows: &row_specs,
        };
        let _ = ssse::paint_market_view(ui.painter(), &layout, &view_spec, s);

        // Right-aligned Refresh trigger in the Steam Market tab strip.
        if !f.app.demo && f.app.state.online() {
            let refresh_label = format!("{}  {}", icons::REFRESH, t!("Refresh"));
            let refresh_font = w::font_semibold(14.5 * s);
            let avail_w = (layout.tab_strip_rect.right() - layout.tab_rects[2].right() - 12.0 * s).max(0.0);
            let desired_w = (paint::text_width(ui.painter(), &refresh_label, refresh_font.clone()) + 28.0 * s).min(avail_w);
            if desired_w >= 80.0 * s && layout.tab_strip_rect.height() > 1.0 {
                use super::steam_ui::primitives::{SpButtonKind, sp_button};
                let refresh_rect = Rect::from_min_max(
                    pos2(layout.tab_strip_rect.right() - desired_w, layout.tab_strip_rect.top()),
                    layout.tab_strip_rect.max,
                );
                let hit_ref = sp_button(
                    ui,
                    &mut bp.focus,
                    Id::unique("bp-market-refresh"),
                    refresh_rect,
                    clip,
                    Some(icons::REFRESH),
                    t!("Refresh"),
                    SpButtonKind::Neutral,
                    None,
                    s,
                );
                if hit_ref.activated {
                    f.app.client.send(Command::LoadMyListings);
                    f.app.client.send(Command::LoadMarketHistory);
                }
            }
        }

        // Surface loading, error, or empty feedback inside the rows container.
        if layout.rows_container_rect.is_positive() {
            let box_rect = layout.rows_container_rect;
            let text_left = box_rect.left() + 12.0 * s;
            let text_w = (box_rect.width() - 24.0 * s).max(40.0);
            let text_top = box_rect.top() + 14.0 * s;
            match status {
                SteamMarketStatus::Ready => {}
                SteamMarketStatus::Loading(msg) | SteamMarketStatus::Empty(msg) => {
                    let _ = paint::wrapped(
                        ui.painter(),
                        pos2(text_left, text_top),
                        msg,
                        w::font(17.0 * s),
                        SpPalette::GREYNEUTRAL_12,
                        text_w,
                        3,
                    );
                }
                SteamMarketStatus::Error(heading_text, err) => {
                    let err_head = paint::wrapped(
                        ui.painter(),
                        pos2(text_left, text_top),
                        heading_text,
                        w::font_semibold(18.0 * s),
                        SpPalette::HIGH_EMPHASIS,
                        text_w,
                        2,
                    );
                    let detail = i18n::tr_dyn(err);
                    if !detail.is_empty() {
                        let _ = paint::wrapped(
                            ui.painter(),
                            pos2(text_left, err_head.bottom() + 8.0 * s),
                            &detail,
                            w::font(15.0 * s),
                            SpPalette::GREYNEUTRAL_11,
                            text_w,
                            4,
                        );
                    }
                }
            }
        }

        let mut footer_y = layout.panel.bottom() + 14.0 * s;
        if total_pages > 1 {
            let mut px = layout.panel.left();
            if page > 0 {
                let (r_prev, hit_prev) = button(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-market-page-prev", tab)),
                    pos2(px, footer_y),
                    0.0,
                    Some(icons::ARROW_LEFT),
                    t!("Previous"),
                    Kind::Secondary,
                    None,
                );
                if hit_prev.activated {
                    page = page.saturating_sub(1);
                    ui.ctx().request_repaint();
                }
                px = r_prev.right() + 14.0 * s;
            }
            if page + 1 < total_pages {
                let (r_next, hit_next) = button(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-market-page-next", tab)),
                    pos2(px, footer_y),
                    0.0,
                    Some(icons::ARROW_RIGHT),
                    t!("Next"),
                    Kind::Secondary,
                    None,
                );
                if hit_next.activated {
                    page = (page + 1).min(total_pages - 1);
                    ui.ctx().request_repaint();
                }
                px = r_next.right() + 16.0 * s;
            }
            let page_summary = format!("{} / {}  ·  {}", page + 1, total_pages, total_items);
            paint::line(
                ui.painter(),
                pos2(px, footer_y + 30.0 * s),
                Align2::LEFT_CENTER,
                &page_summary,
                w::font_medium(16.0 * s),
                SpPalette::GREYNEUTRAL_12,
                (layout.panel.right() - px).max(80.0),
            );
            footer_y += 76.0 * s;
        }
        ui.ctx().data_mut(|d| d.insert_temp(page_key, page));

        let owner = f.app.state.steam_id;
        let quote_row = |i: usize| {
            let (buyer, currency, app, hash) = &row_prices[i];
            (Id::unique(("bp-market-steam-row", tab, displayed_page, i)),
             MarketPreviewRow { buyer: *buyer, currency: *currency, app: *app, hash: hash.as_str() })
        };
        let current = bp.focus.current;
        let preview_idx = market_preview_index(layout.row_rects.iter().take(row_prices.len()).enumerate().map(|(i, rect)| {
            let (id, row) = quote_row(i);
            (i, current == Some(id) || current == Some(row.retry_id(owner, id)), rect.intersect(clip.intersect(f.view)).is_positive())
        }));
        // Paging changes at the footer; do not request an old row for the new page.
        if page == displayed_page && let Some(i) = preview_idx {
            let (id, row) = quote_row(i);
            footer_y = market_fee_card(bp, ui, f, id, row, layout.panel.left(), layout.panel.width(), footer_y, true);
        }

        return footer_y - top + 24.0 * s;
    }
    heading(ui, f, &mut y, t!("Community Market"));
    y = paint::wrapped(
        ui.painter(),
        pos2(left, y),
        t!("Read-only market view in Big Picture. Active buy orders and transaction history are displayed here without automatic trades or cancellations."),
        w::font(19.0 * s),
        f.t.text_dim,
        width,
        usize::MAX,
    ).bottom() + 20.0 * s;

    let mut x = left;
    let (back, hit_back) = button(bp, ui, f, Id::unique("bp-market-back"), pos2(x, y), 0.0,
        Some(icons::ARROW_LEFT), t!("Back"), Kind::Secondary, None);
    if hit_back.activated {
        bp.back(f.now);
        return y - top + 90.0 * s;
    }
    x = back.right() + 16.0 * s;

    let tabs = [
        (MarketTab::BuyOrders, "bp-market-tab-orders", icons::TAG, t!("Buy orders")),
        (MarketTab::History, "bp-market-tab-history", icons::CLOCK, t!("Market history")),
        (MarketTab::Listings, "bp-market-tab-listings", icons::STOREFRONT, t!("On sale")),
    ];
    for (target, id_key, icon, label) in tabs {
        if x + paint::pill_width(ui, true, label, s) > f.view.right() - f.pad {
            x = left;
            y += 84.0 * s;
        }
        let kind = if tab == target { Kind::Primary } else { Kind::Secondary };
        let id = Id::unique(id_key);
        if tab == target && bp.preferred.is_none() {
            bp.preferred = Some(id);
        }
        let (r, hit) = button(bp, ui, f, id, pos2(x, y), 0.0, Some(icon), label, kind, None);
        if hit.activated && tab != target {
            bp.replace_top(Page::Market(target), f.now);
            return y - top + 90.0 * s;
        }
        x = r.right() + 16.0 * s;
    }

    if !f.app.demo && f.app.state.online() {
        let refresh_label = t!("Refresh");
        if x + paint::pill_width(ui, true, refresh_label, s) > f.view.right() - f.pad {
            x = left;
            y += 84.0 * s;
        }
        let (_, hit_ref) = button(bp, ui, f, Id::unique("bp-market-refresh"), pos2(x, y), 0.0,
            Some(icons::REFRESH), refresh_label, Kind::Secondary, None);
        if hit_ref.activated {
            f.app.client.send(Command::LoadMyListings);
            f.app.client.send(Command::LoadMarketHistory);
        }
    }
    y += 100.0 * s;

    match tab {
        MarketTab::BuyOrders => match &f.app.state.my_listings {
            None => {
                y = paint::wrapped(ui.painter(), pos2(left, y), t!("Loading…"), w::font(20.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            }
            Some(Err(err)) => {
                heading(ui, f, &mut y, t!("Couldn't load your listings"));
                y = paint::wrapped(ui.painter(), pos2(left, y), &i18n::tr_dyn(err), w::font(19.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            }
            Some(Ok(data)) => {
                if data.buy_orders.is_empty() {
                    heading(ui, f, &mut y, t!("No buy orders right now"));
                } else {
                    y = default_market_rows(bp, ui, f, &data.buy_orders, y, left, width, icons::TAG,
                        |i, o| (Id::unique(("bp-market-order", i, o.order_id)),
                            MarketPreviewRow { buyer: o.price, currency: o.currency, app: o.app_id, hash: &o.market_hash_name }),
                        market_buy_order_summary);
                }
            }
        },
        MarketTab::History => match &f.app.state.market_history {
            None => {
                y = paint::wrapped(ui.painter(), pos2(left, y), t!("Loading…"), w::font(20.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            }
            Some(Err(err)) => {
                heading(ui, f, &mut y, t!("Couldn't load your market history"));
                y = paint::wrapped(ui.painter(), pos2(left, y), &i18n::tr_dyn(err), w::font(19.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            }
            Some(Ok(history)) => {
                if history.entries.is_empty() {
                    heading(ui, f, &mut y, t!("No market history yet"));
                } else {
                    y = default_market_rows(bp, ui, f, &history.entries, y, left, width, icons::CLOCK,
                        |i, e| (Id::unique(("bp-market-hist", i, &e.event_id)),
                            MarketPreviewRow { buyer: market_history_buyer(e), currency: e.currency, app: e.app_id, hash: &e.market_hash_name }),
                        market_history_summary);
                }
            }
        },
        MarketTab::Listings => match &f.app.state.my_listings {
            None => {
                y = paint::wrapped(ui.painter(), pos2(left, y), t!("Loading…"), w::font(20.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            }
            Some(Err(err)) => {
                heading(ui, f, &mut y, t!("Couldn't load your listings"));
                y = paint::wrapped(ui.painter(), pos2(left, y), &i18n::tr_dyn(err), w::font(19.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 24.0 * s;
            }
            Some(Ok(data)) => {
                if data.listings.is_empty() {
                    heading(ui, f, &mut y, t!("Nothing on the market"));
                } else {
                    y = default_market_rows(bp, ui, f, &data.listings, y, left, width, icons::STOREFRONT,
                        |i, l| (Id::unique(("bp-market-list", i, l.listing_id)),
                            MarketPreviewRow { buyer: l.buyer_pays, currency: l.currency, app: l.app_id, hash: &l.market_hash_name }),
                        |l| {
                            let price = if l.amount > 1 && l.buyer_pays > 0 {
                                format!("{} \u{00d7} {}", l.amount, market_money(l.buyer_pays, l.currency))
                            } else { market_money(l.buyer_pays, l.currency) };
                            (l.name.clone(), price)
                        });
                }
            }
        },
    }

    y - top + 24.0 * s
}

fn store_tab(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let s = f.s;
    let mut y = top + 16.0 * s;
    let _steam_skin = paint_steam_viewport_bg(ui, f, top);
    let search_id = Id::unique("bp-store-search");
    let (search, hit) = button(bp, ui, f, search_id, pos2(f.view.left() + f.pad, y), 520.0 * s, Some(icons::SEARCH), t!("Search the store"), Kind::Secondary, None);
    if hit.activated {
        bp.open(Page::Search, f.now);
    }
    let label = Store::cart_count_label(&f.app.state);
    let mut x = search.right() + 20.0 * s;
    if x + paint::pill_width(ui, true, &label, s) > f.view.right() - f.pad {
        x = f.view.left() + f.pad;
        y += 88.0 * s;
    }
    let (cart, hit) = button(bp, ui, f, Id::unique("bp-store-cart"), pos2(x, y), 0.0,
        Some(icons::CART), &label, Kind::Secondary, None);
    if hit.activated {
        bp.open(Page::Cart, f.now);
    }
    let dq_label = t!("Discovery queue");
    let mut x = cart.right() + 20.0 * s;
    if x + paint::pill_width(ui, true, dq_label, s) > f.view.right() - f.pad {
        x = f.view.left() + f.pad;
        y += 88.0 * s;
    }
    let (dq, hit) = button(bp, ui, f, Id::unique("bp-store-discovery"), pos2(x, y), 0.0,
        Some(icons::STACK), dq_label, Kind::Secondary, None);
    if hit.activated {
        bp.open(Page::DiscoveryQueue(0), f.now);
    }
    let market_label = t!("Community Market");
    let mut x = dq.right() + 20.0 * s;
    if x + paint::pill_width(ui, true, market_label, s) > f.view.right() - f.pad {
        x = f.view.left() + f.pad;
        y += 88.0 * s;
    }
    let (market, hit) = button(bp, ui, f, Id::unique("bp-store-market"), pos2(x, y), 0.0,
        Some(icons::STOREFRONT), market_label, Kind::Secondary, None);
    if hit.activated {
        bp.open(Page::Market(MarketTab::BuyOrders), f.now);
    }
    let wishlist_label = t!("Wishlist");
    let mut x = market.right() + 20.0 * s;
    if x + paint::pill_width(ui, true, wishlist_label, s) > f.view.right() - f.pad {
        x = f.view.left() + f.pad;
        y += 88.0 * s;
    }
    let (wishlist, hit) = button(bp, ui, f, Id::unique("bp-store-wishlist"), pos2(x, y), 0.0,
        Some(icons::HEART), wishlist_label, Kind::Secondary, None);
    if hit.activated {
        bp.open(Page::Wishlist, f.now);
    }
    if !f.app.demo {
        if let Some(load) = f.app.state.wishlist_load(false) {
            f.app.client.send(load);
        } else if let Some(retry) = f.app.state.wishlist_load(true) {
            let mut x = wishlist.right() + 20.0 * s;
            if x + paint::pill_width(ui, true, t!("Reload wishlist"), s) > f.view.right() - f.pad {
                x = f.view.left() + f.pad;
                y += 88.0 * s;
            }
            let (_, hit) = button(bp, ui, f, Id::unique("bp-store-reload-wishlist"), pos2(x, y), 0.0,
                Some(icons::REFRESH), t!("Reload wishlist"), Kind::Secondary, None);
            if hit.activated {
                f.app.client.send(retry);
            }
        }
    }
    y += 72.0 * s + 44.0 * s;
    let front = with_store(f.app, f.actions, |st, cx| st.front_for(cx)).flatten();
    match front {
        None => {
            heading(ui, f, &mut y, t!("Featured"));
            for i in 0..3 {
                let r = Rect::from_min_size(pos2(f.view.left() + f.pad + i as f32 * 586.0 * s, y), vec2(560.0 * s, 320.0 * s));
                paint::skeleton(ui, &f.t, r, paint::radius(10.0 * s));
            }
            y += 400.0 * s;
        }
        Some(Err(e)) => {
            empty(bp, ui, f, y, icons::WARNING, t!("The store couldn't load"), &i18n::tr_dyn(&e), None);
            y += 400.0 * s;
        }
        Some(Ok(front)) => {
            let (featured, sections) = &*front;
            let ids: Vec<AppId> = featured.iter().chain(sections.iter().flat_map(|s| s.items.iter())).map(|i| i.app_id).collect();
            let shown: std::collections::HashMap<AppId, Option<bool>> = with_store(f.app, f.actions, |st, _| ids.iter().map(|id| (*id, st.shown(*id))).collect()).unwrap_or_default();
            let ok = |id: &AppId| shown.get(id).copied().flatten() != Some(false);
            let featured: Vec<&store::Item> = featured.iter().filter(|i| ok(&i.app_id)).collect();
            let mut order = 0;
            if !featured.is_empty() {
                heading(ui, f, &mut y, t!("Featured"));
                let tiles = shelf(bp, ui, f, &mut y, "featured", featured.len(), vec2(560.0 * s, 320.0 * s), |i| Id::unique(("bp-feat", i)));
                for (i, r, hit) in tiles {
                    store_tile(bp, ui, f, r, &hit, order + i, featured[i], shown.get(&featured[i].app_id).copied().flatten(), true);
                }
                order += 2;
                y += 90.0 * s;
            }
            for sec in sections.iter().filter(|s| !s.items.is_empty()).take(6) {
                let items: Vec<&store::Item> = sec.items.iter().filter(|i| ok(&i.app_id)).collect();
                if items.is_empty() {
                    continue;
                }
                heading(ui, f, &mut y, &sec.title);
                let key = format!("sec-{}", sec.id);
                let tiles = shelf(bp, ui, f, &mut y, &key, items.len(), vec2(420.0 * s, 196.0 * s), |i| Id::unique(("bp-sec", &sec.id, i)));
                for (i, r, hit) in tiles {
                    store_tile(bp, ui, f, r, &hit, order + i, items[i], shown.get(&items[i].app_id).copied().flatten(), false);
                }
                order += 1;
                y += 90.0 * s;
            }
        }
    }
    y - top + 20.0 * s
}

fn store_tile_price(owned: bool, price: &store::Price) -> String {
    if owned {
        t!("In your library").to_string()
    } else {
        crate::builtin::localized_price_label(&price.label())
    }
}

fn store_tile_discount(owned: bool, price: &store::Price) -> Option<String> {
    (price.discount > 0 && !owned).then(|| format!("-{}%", price.discount))
}

fn store_app_buy_label(details: Option<&store::Details>) -> String {
    let price = details.and_then(crate::builtin::localized_details_price).unwrap_or_default();
    if price.is_empty() {
        t!("Buy in the store window").to_string()
    } else {
        t!("Buy for {price}", price = price)
    }
}

#[allow(clippy::too_many_arguments)]
fn store_tile(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, r: Rect, hit: &Hit, order: usize, item: &store::Item, shown: Option<bool>, large: bool) {
    let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&item.app_id));
    let price = store_tile_price(owned, &item.price);
    let color = if owned { f.t.online } else { f.t.text_dim };
    // Not checked against the content filter yet: a placeholder.
    let urls: Vec<&str> = if shown.is_none() { vec![] } else if large { item.large.as_deref().into_iter().chain(std::iter::once(item.header.as_str())).collect() } else { vec![item.header.as_str()] };
    let drawn = wide(bp, ui, f, r, hit, order, &urls, &item.name, &price, color);
    if let Some(discount) = store_tile_discount(owned, &item.price) {
        let steam_skin = is_steam_skin(ui.ctx());
        let badge = Rect::from_min_size(drawn.right_bottom() - vec2(84.0 * f.s, 40.0 * f.s), vec2(76.0 * f.s, 32.0 * f.s));
        let (bg, fg, rad) = if steam_skin {
            (
                super::steam_skin_store_extra::STEAM_STORE_PALETTE.discount_bg,
                super::steam_skin_store_extra::DISCOUNT_BADGE_TEXT,
                paint::radius(4.0 * f.s),
            )
        } else {
            (f.t.discount, Color32::from_rgb(0xBE, 0xEE, 0x11), paint::radius(8.0 * f.s))
        };
        ui.painter().rect_filled(badge, rad, bg);
        ui.painter().text(badge.center(), Align2::CENTER_CENTER, discount, w::font_bold(19.0 * f.s), fg);
    }
    if hit.focused && shown == Some(true) {
        bp.bg_want = Some(item.app_id);
    }
    if hit.activated {
        bp.open(Page::StoreApp(item.app_id), f.now);
    }
}

fn store_details_error(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, y: f32, id: AppId, error: &str) -> f32 {
    if empty(bp, ui, f, y, icons::WARNING, t!("The store didn't load"), &i18n::tr_dyn(error), Some((icons::REFRESH, t!("Try again")))) == Some(true) {
        with_store(f.app, f.actions, |store, _| store.retry_details(id));
    }
    500.0 * f.s
}

fn store_app(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    if let Some((handoff, first)) = bp.store_handoff
        && let Some((target, source)) = handoff.product_source()
        && target == id
    {
        return store_handoff_confirm(bp, ui, f, top, handoff, first, source);
    }
    let s = f.s;
    let steam_skin = paint_steam_viewport_bg(ui, f, top);
    match with_store(f.app, f.actions, |store, cx| store.big_picture_access(cx, id)).flatten() {
        Some(Ok(true)) => {}
        Some(Ok(false)) => {
            if empty(bp, ui, f, top, icons::WARNING, t!("Mature content"), t!("This game contains content you chose to hide in your store preferences."), Some((icons::STORE, t!("View page")))) == Some(true) {
                with_store(f.app, f.actions, |store, _| store.allow_big_picture_page(id));
            }
            return 500.0 * s;
        }
        Some(Err(error)) => return store_details_error(bp, ui, f, top, id, &error),
        None => {
            empty(bp, ui, f, top, icons::STORE, t!("Loading…"), "", None);
            return 500.0 * s;
        }
    }
    bp.bg_want = Some(id);
    let details = match with_store(f.app, f.actions, |st, _| st.details_result(id)).flatten() {
        Some(Ok(details)) => Some(details),
        Some(Err(error)) => return store_details_error(bp, ui, f, top, id, &error),
        None => None,
    };
    let mut y = top + 20.0 * s;
    let left = f.view.left() + f.pad;
    let header = Rect::from_min_size(pos2(left, y), vec2(640.0 * s, 300.0 * s));
    let (k, dy) = appear_motion(ui, bp, 0, f.app.prefs.bigpicture_instant_menus);
    let c = paint::faded(ui, header.expand(40.0 * s), k);
    let header_url = details.as_ref().map(|d| d.header.clone()).unwrap_or_else(|| art::header(id));
    let header_r = if steam_skin { 4.0 * s } else { 14.0 * s };
    paint::shadow(c.painter(), header, header_r, s, 0.8, Color32::from_black_alpha(220));
    if !w::paint_cover(&c, header.translate(vec2(0.0, dy * s)), &header_url, paint::radius(header_r)) {
        paint::skeleton(&c, &f.t, header, paint::radius(header_r));
    }
    let tx = header.right() + 48.0 * s;
    let tw = f.view.right() - f.pad - tx;
    let p = ui.painter().clone();
    let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&id)) || f.app.local.games.iter().any(|g| g.app_id == id);
    match &details {
        Some(d) => {
            let r = paint::wrapped(&p, pos2(tx, y), &d.name, w::font_bold(44.0 * s), f.t.text, tw, 2);
            let mut ty = r.bottom() + 16.0 * s;
            let meta: Vec<String> = [d.genres.iter().take(3).cloned().collect::<Vec<_>>().join(", "), d.release_date.clone(), d.developers.first().cloned().unwrap_or_default()].into_iter().filter(|x| !x.is_empty()).collect();
            paint::line(&p, pos2(tx, ty), Align2::LEFT_TOP, &meta.join("   ·   "), w::font_medium(19.0 * s), f.t.text_faint, tw);
            ty += 38.0 * s;
            paint::wrapped(&p, pos2(tx, ty), &d.short_description, w::font(22.0 * s), f.t.text_dim, tw, 5);
        }
        None => {
            let name = f.app.state.app_name(id).unwrap_or_default().to_string();
            p.text(pos2(tx, y), Align2::LEFT_TOP, name, w::font_bold(44.0 * s), f.t.text);
            paint::skeleton(ui, &f.t, Rect::from_min_size(pos2(tx, y + 80.0 * s), vec2(tw.min(700.0 * s), 120.0 * s)), paint::radius(8.0 * s));
        }
    }
    y = header.bottom() + 44.0 * s;

    // Buttons: open it, get it, or remember it.
    let x = left;
    let main_id = Id::unique(("bp-sa-main", id));
    bp.preferred = Some(main_id);
    let free = details.as_ref().is_some_and(|d| d.is_free);
    if owned {
        let (_, hit) = button(bp, ui, f, main_id, pos2(x, y), 280.0 * s, Some(icons::BOOKS), t!("Open in library"), Kind::Primary, None);
        if hit.activated {
            bp.open(Page::Game(id), f.now);
        }
    } else if free {
        let (_, hit) = button(bp, ui, f, main_id, pos2(x, y), 280.0 * s, Some(icons::PLUS), t!("Add to library"), Kind::Play, None);
        if hit.activated {
            f.app.client.send(Command::RequestFreeLicense { app_id: id });
        }
    } else {
        if !f.app.demo && let Some(load) = f.app.state.cart_load(false) {
            f.app.client.send(load);
        }
        let pkg_id = details.as_deref().and_then(|d| d.package_id).filter(|&p| p != 0);
        let in_cart = pkg_id.is_some_and(|pkg| {
            f.app.state.cart.as_ref().is_some_and(|c| c.iter().any(|l| l.package_id == pkg))
        });
        let cart_ticket = (!f.app.demo && !bp.in_game()).then(|| f.app.state.cart_ticket()).flatten();
        let label = if in_cart {
            t!("In cart").to_string()
        } else {
            store_app_buy_label(details.as_deref())
        };
        let (r, hit) = button(bp, ui, f, main_id, pos2(x, y), 280.0 * s, Some(icons::CART), &label, Kind::Primary, None);
        if hit.activated {
            if in_cart {
                bp.open(Page::Cart, f.now);
            } else if let (Some(package_id), Some(ticket)) = (pkg_id, cart_ticket) {
                f.app.client.send(Command::CartAdd { package_id, gift: false, gift_to: None, ticket });
                bp.open(Page::Cart, f.now);
            } else {
                // Show regional, currency/fee, and no-automatic-purchase pre-confirmation before leaving Big Picture.
                start_store_review(bp, ui, &f.app.state, StoreHandoff::StoreAppPurchase(id));
            }
            ui.ctx().request_repaint();
        }
        let x = r.right() + 20.0 * s;
        // Search and deep links can open a game without visiting the store tab.
        let demo = f.app.demo;
        if !demo && let Some(load) = f.app.state.wishlist_load(false) {
            f.app.client.send(load);
        }
        if let Some(retry) = f.app.state.wishlist_load(true).filter(|_| !demo) {
            let (_, hit) = button(bp, ui, f, Id::unique(("bp-sa-wish-reload", id)), pos2(x, y), 0.0,
                Some(icons::REFRESH), t!("Reload wishlist"), Kind::Secondary, None);
            if hit.activated {
                f.app.client.send(retry);
            }
        } else if let Some(wished) = with_store(f.app, f.actions, |st, cx| {
            (st.wishlist_editable(cx) && (!demo || cx.state.account == "demo")).then(|| st.is_wishlisted(cx, id))
        }).flatten() {
            let label = if wished { t!("On your wishlist") } else { t!("Add to wishlist") };
            let (_, hit) = button(bp, ui, f, Id::unique(("bp-sa-wish", id)), pos2(x, y), 0.0, Some(icons::HEART), label, Kind::Secondary, None);
            if hit.activated {
                with_store(f.app, f.actions, |st, cx| st.toggle_wishlist(cx, id, wished));
            }
        } else {
            let label = if !f.app.state.online() { t!("You're offline") }
                else if matches!(f.app.state.wishlist_status, client::WishlistStatus::Saving) { t!("Saving…") }
                else { t!("Loading…") };
            paint::line(&p, pos2(x, y + 36.0 * s), Align2::LEFT_CENTER, label, w::font(20.0 * s), f.t.text_dim, (f.view.right() - f.pad - x).max(0.0));
        }
    }
    y += 72.0 * s + 30.0 * s;
    // Gift is a review-only handoff, including for owned paid games. Do not
    // offer it while product data is missing, or on free-to-play pages.
    if details.as_ref().is_some_and(|d| !d.is_free) {
        let gift = StoreHandoff::StoreAppGift(id);
        let (_, hit) = button(bp, ui, f, Id::unique(("bp-sa-gift", id)), pos2(left, y), 280.0 * s,
            Some(icons::GIFT), t!("Buy as a gift…"), Kind::Secondary, None);
        if hit.activated {
            start_store_review(bp, ui, &f.app.state, gift);
            ui.ctx().request_repaint();
        }
        y += 72.0 * s + 30.0 * s;
    }
    if let Some(d) = &details {
        let pics_deck = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id)).map(|a| a.deck);
        paint_store_compat_badges(ui, f, left, &mut y, d, pics_deck);
        y += 28.0 * s;
    } else {
        y += 26.0 * s;
    }

    // Trailers: play over the page (A pauses, left/right seek, B closes).
    let trailers = with_store(f.app, f.actions, |st, _| st.trailers_for(id)).unwrap_or_default();
    if !trailers.is_empty() {
        heading(ui, f, &mut y, t!("Trailers"));
        let tiles = shelf(bp, ui, f, &mut y, "trailers", trailers.len(), vec2(480.0 * s, 270.0 * s), |i| Id::unique(("bp-trailer", i)));
        for (i, r, hit) in tiles {
            let (k, dy) = appear_motion(ui, bp, i + 1, f.app.prefs.bigpicture_instant_menus);
            let mut c = paint::faded(ui, r.expand(40.0 * s), k);
            let sheen = (f.now - bp.focus.changed_at) as f32 / 0.7;
            let shown = paint::art_tile(&mut c, &f.t, r.translate(vec2(0.0, dy * s)), &[&trailers[i].thumbnail], "", &hit, s, sheen);
            c.painter().circle_filled(shown.center(), 38.0 * s, Color32::from_black_alpha(160));
            c.painter().text(shown.center(), Align2::CENTER_CENTER, icons::PLAY, w::font(34.0 * s), Color32::WHITE);
            paint::line(c.painter(), shown.left_bottom() + vec2(16.0 * s, -16.0 * s), Align2::LEFT_BOTTOM, &trailers[i].name, w::font_semibold(19.0 * s), Color32::WHITE, shown.width() - 32.0 * s);
            if hit.focused {
                if is_steam_skin(ui.ctx()) {
                    bp.focus.hide_ring();
                    c.painter().rect_stroke(
                        shown,
                        paint::radius(2.0 * s),
                        egui::Stroke::new((2.0 * s).max(1.5), super::steam_skin::SpPalette::FOCUS_BG),
                        egui::StrokeKind::Inside,
                    );
                } else {
                    bp.focus.ring_around(shown, 10.0 * s);
                }
            }
            if hit.activated {
                bp.open(Page::Video(id, i), f.now);
            }
        }
        y += 60.0 * s;
    }

    // Screenshots.
    if let StoreShotFeed::Ready(shots) = store_shot_feed(bp, f, id) {
        heading(ui, f, &mut y, t!("Screenshots"));
        let tiles = shelf(bp, ui, f, &mut y, "shots", shots.len(), vec2(480.0 * s, 270.0 * s),
            |i| Id::unique(("bp-shot", id, &shots[i].key)));
        for (i, r, hit) in tiles {
            let (k, dy) = appear_motion(ui, bp, i + 1, f.app.prefs.bigpicture_instant_menus);
            let mut c = paint::faded(ui, r.expand(40.0 * s), k);
            let sheen = (f.now - bp.focus.changed_at) as f32 / 0.7;
            let shown = paint::art_tile(&mut c, &f.t, r.translate(vec2(0.0, dy * s)), &[&shots[i].key.thumb], "", &hit, s, sheen);
            if hit.focused {
                if is_steam_skin(ui.ctx()) {
                    bp.focus.hide_ring();
                    c.painter().rect_stroke(
                        shown,
                        paint::radius(2.0 * s),
                        egui::Stroke::new((2.0 * s).max(1.5), super::steam_skin::SpPalette::FOCUS_BG),
                        egui::StrokeKind::Inside,
                    );
                } else {
                    bp.focus.ring_around(shown, 10.0 * s);
                }
            }
            if hit.activated {
                open_store_shot(bp, f, id, shots[i].clone());
                break;
            }
        }
        y += 60.0 * s;
    }

    store_reviews(bp, ui, f, id, &mut y);
    y - top + 20.0 * s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompatBadgeKind {
    Positive,
    Neutral,
    Warning,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompatBadge {
    icon: &'static str,
    label: String,
    kind: CompatBadgeKind,
}

fn store_app_compat_badges(details: &store::Details, pics_deck: Option<u8>) -> Vec<CompatBadge> {
    let mut badges = Vec::new();
    let deck = if details.steam_deck != store::SteamDeckCompat::Unknown {
        details.steam_deck
    } else {
        pics_deck.map(store::SteamDeckCompat::from_category).unwrap_or(store::SteamDeckCompat::Unknown)
    };
    let (deck_icon, deck_status, deck_kind) = match deck {
        store::SteamDeckCompat::Verified => (icons::CHECK, t!("Verified"), CompatBadgeKind::Positive),
        store::SteamDeckCompat::Playable => (icons::INFO, t!("Playable"), CompatBadgeKind::Warning),
        store::SteamDeckCompat::Unsupported => (icons::X, t!("Unsupported"), CompatBadgeKind::Muted),
        store::SteamDeckCompat::Unknown => (icons::QUESTION, t!("Unknown"), CompatBadgeKind::Muted),
    };
    badges.push(CompatBadge {
        icon: deck_icon,
        label: format!("{}: {deck_status}", t!("Steam Deck")),
        kind: deck_kind,
    });
    let (windows, mac, linux) = details.platforms;
    if linux {
        badges.push(CompatBadge { icon: icons::LINUX, label: "Linux".into(), kind: CompatBadgeKind::Positive });
    }
    if windows {
        badges.push(CompatBadge { icon: icons::WINDOWS, label: "Windows".into(), kind: CompatBadgeKind::Neutral });
    }
    if mac {
        badges.push(CompatBadge { icon: icons::APPLE, label: "macOS".into(), kind: CompatBadgeKind::Neutral });
    }
    match details.controller_support {
        store::ControllerSupport::Full => badges.push(CompatBadge {
            icon: icons::CONTROLLER,
            label: t!("Full controller support").into(),
            kind: CompatBadgeKind::Positive,
        }),
        store::ControllerSupport::Partial => badges.push(CompatBadge {
            icon: icons::CONTROLLER,
            label: t!("Partial controller support").into(),
            kind: CompatBadgeKind::Neutral,
        }),
        store::ControllerSupport::None => {}
    }
    badges
}

fn paint_store_compat_badges(
    ui: &Ui,
    f: &Frame,
    left: f32,
    y: &mut f32,
    details: &store::Details,
    pics_deck: Option<u8>,
) {
    let s = f.s;
    let max_right = f.view.right() - f.pad;
    let p = ui.painter();
    let badges = store_app_compat_badges(details, pics_deck);
    let badge_h = 38.0 * s;
    let gap_x = 12.0 * s;
    let gap_y = 10.0 * s;
    let pad_x = 14.0 * s;
    let mut x = left;
    let mut row_y = *y;
    for badge in &badges {
        let text = format!("{}  {}", badge.icon, badge.label);
        let galley = p.layout_no_wrap(text.clone(), w::font_semibold(17.0 * s), f.t.text);
        let width = (galley.size().x + pad_x * 2.0).min((max_right - left).max(80.0 * s));
        if x > left && x + width > max_right {
            x = left;
            row_y += badge_h + gap_y;
        }
        let rect = Rect::from_min_size(pos2(x, row_y), vec2(width, badge_h));
        let steam_skin = is_steam_skin(ui.ctx());
        let (fill, fg) = if steam_skin {
            match badge.kind {
                CompatBadgeKind::Positive => (super::steam_skin_views::STEAM_SURFACE_ELEVATED, super::steam_skin_views::STEAM_DOWNLOAD_DISK_GREEN),
                CompatBadgeKind::Warning => (super::steam_skin_views::STEAM_SURFACE_ELEVATED, Color32::from_rgb(0xff, 0xc5, 0x3d)),
                CompatBadgeKind::Neutral => (super::steam_skin_views::STEAM_SURFACE_ELEVATED, super::steam_skin_views::STEAM_TEXT_PRIMARY),
                CompatBadgeKind::Muted => (super::steam_skin_views::STEAM_SURFACE_ELEVATED, super::steam_skin_views::STEAM_TEXT_MUTED),
            }
        } else {
            match badge.kind {
                CompatBadgeKind::Positive => (f.t.play.gamma_multiply(0.18), f.t.play),
                CompatBadgeKind::Warning => (f.t.away.gamma_multiply(0.18), f.t.away),
                CompatBadgeKind::Neutral => (f.t.surface, f.t.text),
                CompatBadgeKind::Muted => (f.t.surface, f.t.text_dim),
            }
        };
        let rad = paint::radius(if steam_skin { 4.0 * s } else { 10.0 * s });
        p.rect_filled(rect, rad, fill);
        if steam_skin {
            p.rect_stroke(rect, rad, egui::Stroke::new(1.0, super::steam_skin_views::STEAM_BORDER_SUBTLE), egui::StrokeKind::Inside);
        }
        paint::line(p, rect.center(), Align2::CENTER_CENTER, &text, w::font_semibold(17.0 * s), fg, width - pad_x);
        x += width + gap_x;
    }
    *y = row_y + badge_h + 10.0 * s;
    paint::line(
        p,
        pos2(left, *y),
        Align2::LEFT_TOP,
        t!("Official Steam Deck rating (separate from Odin 3 runtime)."),
        w::font(15.5 * s),
        f.t.text_faint,
        (max_right - left).max(80.0 * s),
    );
    *y += 24.0 * s;
}

fn review_filter() -> model::ReviewFilter {
    model::ReviewFilter { order: model::ReviewOrder::Recent, all_languages: true, ..Default::default() }
}

fn reviews<'a>(f: &'a Frame<'_>, id: AppId) -> Option<&'a Result<model::AppReviews, String>> {
    let filter = if f.app.demo { model::ReviewFilter::default() } else { review_filter() };
    f.app.state.app_reviews.get(&(id, filter))
}

fn store_reviews(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, y: &mut f32) {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let language = i18n::language();
    let load = |f: &Frame, cursor| f.app.client.send(Command::LoadAppReviews {
        app_id: id, language: language.steam_name().into(), cursor, filter: review_filter(),
    });
    if bp.reviews_requested != Some((id, language)) && !f.app.demo && f.app.state.online() {
        bp.reviews_requested = Some((id, language));
        bp.review_cursor = None;
        load(f, None);
    }
    let rating = with_store(f.app, f.actions, |store, _| store.ratings_for(id)).flatten();
    let result = reviews(f, id);
    let all = rating.or_else(|| {
        let summary = result?.as_ref().ok()?;
        let (positive, total) = (u64::from(summary.positive), u64::from(summary.total));
        (total > 0).then(|| ((positive * 100 / total).min(100) as u32, total))
    });
    if all.is_none() && result.is_none() {
        return;
    }
    heading(ui, f, y, t!("Reviews"));
    show_review_rating(ui, f, y, all);
    let summary = match result {
        None => return,
        Some(Ok(summary)) => summary,
        Some(Err(error)) => {
            paint::line(ui.painter(), pos2(left, *y), Align2::LEFT_TOP, &i18n::tr_dyn(error.as_str()), w::font(20.0 * s), f.t.text_dim, f.view.width() - 2.0 * f.pad);
            *y += 36.0 * s;
            let (_, hit) = button(bp, ui, f, Id::unique("bp-reviews-retry"), pos2(left, *y), 0.0, Some(icons::REFRESH), t!("Try again"), Kind::Secondary, None);
            if hit.activated {
                bp.review_cursor = None;
                load(f, None);
            }
            *y += 90.0 * s;
            return;
        }
    };
    if !summary.items.is_empty() {
        let steam_skin = is_steam_skin(ui.ctx());
        let reduced_motion = f.app.prefs.bigpicture_instant_menus;
        let tiles = shelf(bp, ui, f, y, "reviews", summary.items.len(), vec2(560.0 * s, 230.0 * s), |i| Id::unique(("bp-review", &summary.items[i].id)));
        for (i, r, hit) in tiles {
            let review = &summary.items[i];
            let shown = if reduced_motion { r } else { paint::grow(r, 1.0 + 0.03 * hit.glow) };
            let card_r = if steam_skin { 2.0 * s } else { 12.0 * s };
            if !steam_skin {
                paint::shadow(ui.painter(), shown, card_r, s, 0.4 + 0.6 * hit.glow, Color32::from_black_alpha(200));
            }
            ui.painter().rect_filled(
                shown,
                paint::radius(card_r),
                if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_6 } else { f.t.surface },
            );
            if steam_skin {
                ui.painter().rect_stroke(
                    shown,
                    paint::radius(card_r),
                    egui::Stroke::new(
                        if hit.focused { (2.0 * s).max(1.5) } else { 1.0 },
                        if hit.focused { super::steam_skin::SpPalette::FOCUS_BG } else { super::steam_skin::SpPalette::GREYNEUTRAL_8 },
                    ),
                    egui::StrokeKind::Inside,
                );
            }
            let origin = shown.left_top() + vec2(20.0 * s, 20.0 * s);
            review_heading(ui, f, origin, review);
            paint::wrapped(ui.painter(), origin + vec2(0.0, 66.0 * s), &review.text.replace('\n', " "), w::font(18.0 * s), if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim }, shown.width() - 40.0 * s, 5);
            if hit.focused {
                if steam_skin {
                    bp.focus.hide_ring();
                } else {
                    bp.focus.ring_around(shown, card_r);
                }
            }
            if hit.activated {
                bp.open(Page::Review(id, review.id.clone()), f.now);
            }
        }
        *y += 22.0 * s;
    }
    if let Some(cursor) = summary.cursor.as_ref().filter(|_| !f.app.demo && f.app.state.online() && summary.items.len() < summary.total as usize) {
        // Retain a stable focus target while this page is loading.
        let pending = bp.review_cursor.as_ref() == Some(cursor);
        let label = if pending { t!("Loading…") } else { t!("More reviews") };
        let (_, hit) = button(bp, ui, f, Id::unique("bp-more-reviews"), pos2(left, *y), 0.0, Some(icons::CARET_DOWN), label, Kind::Secondary, None);
        if hit.activated && !pending {
            bp.review_cursor = Some(cursor.clone());
            load(f, Some(cursor.clone()));
        }
        *y += 92.0 * s;
    }
}

fn show_review_rating(ui: &Ui, f: &Frame, y: &mut f32, rating: Option<(u32, u64)>) {
    let Some((pct, count)) = rating else { return };
    let s = f.s;
    let x = f.view.left() + f.pad;
    let p = ui.painter();
    p.text(pos2(x, *y), Align2::LEFT_TOP, t!("ALL TIME"), w::font_bold(15.0 * s), f.t.text_faint);
    let color = if pct >= 70 { Color32::from_rgb(0x66, 0xC0, 0xF4) } else if pct >= 40 { f.t.away } else { f.t.danger };
    p.text(pos2(x, *y + 24.0 * s), Align2::LEFT_TOP, t!("{pct}% positive", pct = pct), w::font_semibold(28.0 * s), color);
    let bar = Rect::from_min_size(pos2(x, *y + 66.0 * s), vec2(300.0 * s, 8.0 * s));
    paint::bar(ui, &f.t, bar, pct as f32 / 100.0, false);
    p.text(pos2(x, *y + 82.0 * s), Align2::LEFT_TOP, t!("{count} reviews", count = crate::builtin::store::thousands(count)), w::font(17.0 * s), f.t.text_dim);
    *y += 130.0 * s;
}

fn review_heading(ui: &Ui, f: &Frame, origin: egui::Pos2, review: &model::AppReview) {
    let (icon, color, verdict) = if review.recommended {
        (icons::THUMBS_UP, Color32::from_rgb(0x66, 0xC0, 0xF4), t!("Recommended|review"))
    } else {
        (icons::THUMBS_DOWN, f.t.danger, t!("Not recommended|review"))
    };
    ui.painter().text(origin, Align2::LEFT_TOP, format!("{icon}  {verdict}"), w::font_bold(20.0 * f.s), color);
    ui.painter().text(origin + vec2(0.0, 32.0 * f.s), Align2::LEFT_TOP, t!("{h} hrs played", h = format!("{:.1}", review.minutes_played as f32 / 60.0)), w::font(16.0 * f.s), f.t.text_faint);
}

fn review_page(ui: &mut Ui, f: &mut Frame, top: f32, id: AppId, review_id: &str) -> f32 {
    let Some(review) = reviews(f, id).and_then(|result| result.as_ref().ok()).and_then(|summary| summary.items.iter().find(|review| review.id == review_id)) else {
        return 0.0;
    };
    let origin = pos2(f.view.left() + f.pad, top + 26.0 * f.s);
    review_heading(ui, f, origin, review);
    let rect = paint::wrapped(ui.painter(), origin + vec2(0.0, 70.0 * f.s), &review.text, w::font(22.0 * f.s), f.t.text, f.view.width() - 2.0 * f.pad, usize::MAX);
    rect.bottom() - top + 30.0 * f.s
}

/// A trailer over the whole page.
fn video_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, i: usize) -> f32 {
    let s = f.s;
    if is_steam_skin(ui.ctx()) {
        ui.painter().rect_filled(f.view, egui::CornerRadius::ZERO, super::steam_skin_views::STEAM_BG_DEEP);
    }
    bp.bg_want = Some(id);
    bp.video_on = true;
    let area = f.view.shrink2(vec2(f.pad, 10.0 * s));
    let _ = bp.focus.item(ui, Id::unique("bp-video"), area, ui.clip_rect(), Place::Page);
    bp.focus.hide_ring();
    // 16:9 inside the area.
    let w_ = area.width().min(area.height() * 16.0 / 9.0);
    let rect = Rect::from_center_size(area.center(), vec2(w_, w_ * 9.0 / 16.0));
    let t = f.t.clone();
    let ended = with_store(f.app, f.actions, |st, cx| st.play_trailer(cx, ui, &t, rect, id, i)).unwrap_or(true);
    if ended {
        bp.back(f.now);
    }
    f.view.height()
}

/// Before an install: the size, where it goes (with free space) and a
/// desktop shortcut, like Steam's install dialog.
fn install_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    let s = f.s;
    if is_soundtrack_app(&f.app.state, &f.app.local, id) {
        // Audio never enters the common game-install pipeline.
        *bp.stack.last_mut().expect("install page is stacked") = Page::StoreApp(id);
        f.actions.push(extensions::Action::Toast(
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files.").into(),
        ));
        return 0.0;
    }
    if f.app.local.games.iter().any(|game| game.app_id == id) {
        *bp.stack.last_mut().expect("install page is stacked") = Page::Game(id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        bp.check_decky_detail();
        return 0.0;
    }
    let Some(apps) = &f.app.state.apps else {
        empty(bp, ui, f, top, icons::DOWNLOAD, t!("Loading…"), "", None);
        return 500.0 * s;
    };
    if apps.get(&id).is_none_or(|app| app.is_dlc() || local::is_music_kind(&app.kind)) {
        *bp.stack.last_mut().expect("install page is stacked") = Page::StoreApp(id);
        return 0.0;
    }
    bp.bg_want = Some(id);
    let default_platform = apps.get(&id).map(client::download::default_platform).unwrap_or("windows");
    let platform = bp.install.as_ref().filter(|(game, _, _, _)| *game == id).map(|choice| choice.3).unwrap_or(default_platform);
    let plan = match &bp.install_plan_cache {
        Some((cid, cplat, p)) if *cid == id && *cplat == platform => p.clone(),
        _ => {
            let Some(p) = with_library(f.app, f.actions, |lib, cx| lib.install_plan(cx, id, platform)) else { return 0.0 };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let p = {
                let mut next = p;
                if let Some((previous, _, old)) = &bp.install_plan_cache {
                    if *previous == id {
                        next.picker = old.picker.clone();
                    }
                }
                next
            };
            bp.install_plan_cache = Some((id, platform, p.clone()));
            p
        }
    };
    if bp.install.as_ref().is_none_or(|(g, _, _, _)| *g != id) {
        bp.install = Some((id, plan.default.clone(), true, platform));
    }
    if f.x {
        if let Some(choice) = bp.install.as_mut() {
            choice.2 = !choice.2;
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut plan = {
        let mut next = plan;
        if let Some(choice) = bp.install.as_mut() {
            next.picker.refresh(ui, f.app.state.steam_id, &f.app.local.steam_root, &f.app.local.libraries, &mut choice.1, f.y);
        }
        next
    };
    let (_, chosen, shortcut, platform) = bp.install.clone().expect("just set");
    let name = f.app.state.app_name(id).unwrap_or_default().to_string();
    let steam_skin = is_steam_skin(ui.ctx());

    if steam_skin {
        // Official SteamOS `D01` centered modal card (`680-760 CSS` wide, `#0E141B` surface, `2px #23262E` border).
        use super::steam_skin::{SpPalette, SpTypography};
        use super::steam_ui::primitives::{
            SpButtonKind, sp_button, sp_modal_dialog_shell, sp_row_action, sp_row_toggle,
            sp_section_header, sp_warning_callout,
        };
        let vs = steam_views_scale(bp, ui, f);
        let screen = f.view;
        let max_w = (screen.width() - 32.0 * vs).max(1.0);
        let max_h = (screen.height() - 28.0 * vs).max(1.0);
        let card_w = (720.0 * vs).min(max_w);
        let card_h = (560.0 * vs).min(max_h);
        let card_rect = Rect::from_center_size(screen.center(), vec2(card_w, card_h));
        ui.painter().rect_filled(screen, egui::CornerRadius::ZERO, Color32::from_rgba_unmultiplied(0, 0, 0, 115));
        let chrome = sp_modal_dialog_shell(ui, screen, card_rect, 1.0, vs);
        let card = chrome.content_rect;
        let clip = card.intersect(ui.clip_rect());
        let pad = (24.0 * vs).min(card.width() * 0.10);
        let left = card.left() + pad;
        let width = (card.width() - 2.0 * pad).max(1.0);
        let mut y = card.top() + pad;
        let p = ui.painter().with_clip_rect(clip);

        // Modal title + game header art + size/free-space facts.
        let art_w = (210.0 * vs).min(width * 0.34);
        let art_h = (art_w * (215.0 / 460.0)).max(64.0 * vs);
        let header = Rect::from_min_size(pos2(left, y), vec2(art_w, art_h));
        if !w::paint_cover(ui, header, &art::header(id), egui::CornerRadius::ZERO) {
            paint::skeleton(ui, &f.t, header, egui::CornerRadius::ZERO);
        }
        let tx = header.right() + 18.0 * vs;
        let tw = (left + width - tx).max(1.0);
        paint::wrapped(&p, pos2(tx, y), &t!("Install {game}", game = name), w::font_bold(SpTypography::PAGE_TITLE * vs), SpPalette::HIGH_EMPHASIS, tw, 2);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (enough, issue, facts) = {
            let check = plan.picker.checked(&chosen);
            (check.is_ok(), check.err(), [
                (t!("Estimated size"), if plan.size > 0 { ui::bytes(plan.size) } else { t!("Unknown").to_string() }),
                (t!("FREE SPACE THERE"), check.map(|(_, space)| ui::bytes(space.available)).unwrap_or_else(|_| "—".into())),
            ])
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let free = plan.libraries.iter().find(|(l, _)| *l == chosen).map(|(_, f)| *f).unwrap_or(0);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let enough = plan.size == 0 || free == 0 || free >= plan.size;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let facts = [
            (t!("SIZE ON DISK"), if plan.size > 0 { ui::bytes(plan.size) } else { t!("Unknown").to_string() }),
            (t!("FREE SPACE THERE"), if free > 0 { ui::bytes(free) } else { "—".to_string() }),
        ];
        let mut fx = tx;
        let fact_y = (y + 52.0 * vs).min(header.bottom() - 36.0 * vs);
        for (label, value) in facts {
            p.text(pos2(fx, fact_y), Align2::LEFT_TOP, label, w::font_bold(11.5 * vs), SpPalette::GREYNEUTRAL_11);
            let r = p.text(pos2(fx, fact_y + 16.0 * vs), Align2::LEFT_TOP, value, w::font_semibold(17.0 * vs), SpPalette::HIGH_EMPHASIS);
            fx = r.right().max(fx + 130.0 * vs) + 28.0 * vs;
        }
        y = header.bottom() + 14.0 * vs;
        p.line_segment(
            [pos2(left, y), pos2(left + width, y)],
            egui::Stroke::new((1.0 * vs).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
        y += 12.0 * vs;

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(reason) = issue {
            let warn_r = Rect::from_min_size(pos2(left, y), vec2(width, 48.0 * vs));
            sp_warning_callout(&p, warn_r, reason, !chosen.as_os_str().is_empty(), vs);
            y = warn_r.bottom() + 10.0 * vs;
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if !enough {
            let warn_r = Rect::from_min_size(pos2(left, y), vec2(width, 48.0 * vs));
            sp_warning_callout(&p, warn_r, t!("There isn't enough free space on this drive."), true, vs);
            y = warn_r.bottom() + 10.0 * vs;
        }

        let row_h = (46.0 * vs).max(paint::MIN_HIT_TARGET_PX);
        if plan.choose_platform {
            let version = if platform == "linux" { t!("Linux (native)") } else { t!("Windows (runs with Proton)") };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            if sp_row_action(ui, &mut bp.focus, Id::unique("bp-install-platform"), r, clip, t!("Platform"), None, Some(version), false, vs).activated {
                if let Some(choice) = bp.install.as_mut() {
                    choice.3 = if platform == "linux" { "windows" } else { "linux" };
                }
            }
            y = r.bottom() + 8.0 * vs;
        }

        sp_section_header(&p, Rect::from_min_size(pos2(left, y), vec2(width, 22.0 * vs)), t!("Install location"), vs);
        y += 26.0 * vs;

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (enough, go_id) = {
            use super::manage::install::{locations, Location};
            let saved_view = f.view;
            let saved_pad = f.pad;
            f.view = Rect::from_min_max(pos2(left, card.top()), pos2(left + width, card.bottom()));
            f.pad = 0.0;
            let result = locations(bp, ui, f, id, &mut y, &mut plan.picker, &chosen);
            f.view = saved_view;
            f.pad = saved_pad;
            if matches!(result, Location::Settings) {
                return f.view.height();
            }
            bp.install_plan_cache = Some((id, platform, plan.clone()));
            match result {
                Location::Stable(go) if enough => (true, go),
                _ => (false, Id::unique(("bp-install-muted", id))),
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        for (k, (lib, free)) in plan.libraries.iter().enumerate() {
            let on = *lib == chosen;
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            let val = if on {
                format!("{}  ·  {}", t!("{free} free", free = ui::bytes(*free)), icons::CHECK)
            } else {
                t!("{free} free", free = ui::bytes(*free))
            };
            if sp_row_action(ui, &mut bp.focus, Id::unique(("bp-install-lib", k)), r, clip, &lib.display().to_string(), None, Some(&val), false, vs).activated {
                if let Some(choice) = bp.install.as_mut() {
                    choice.1 = lib.clone();
                }
            }
            y = r.bottom() + 4.0 * vs;
        }

        y += 8.0 * vs;
        let sc_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        if sp_row_toggle(ui, &mut bp.focus, Id::unique("bp-install-shortcut"), sc_rect, clip, t!("Desktop shortcut"), None, shortcut, vs).activated {
            if let Some(choice) = bp.install.as_mut() {
                choice.2 = !choice.2;
            }
        }
        y = sc_rect.bottom() + 18.0 * vs;

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let go_id = Id::unique(("bp-install-go", id));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if enough {
            bp.preferred = Some(go_id);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { bp.preferred = Some(go_id); }

        let btn_h = (46.0 * vs).max(paint::MIN_HIT_TARGET_PX);
        let btn_gap = 12.0 * vs;
        let btn_w = ((width - btn_gap) * 0.5).max(1.0);
        let btn_y = y.max(card.bottom() - pad - btn_h).min(card.bottom() - btn_h - 8.0 * vs);
        let go_rect = Rect::from_min_size(pos2(left, btn_y), vec2(btn_w, btn_h));
        let cancel_rect = Rect::from_min_size(pos2(go_rect.right() + btn_gap, btn_y), vec2(btn_w, btn_h));
        let go = sp_button(
            ui,
            &mut bp.focus,
            go_id,
            go_rect,
            clip,
            Some(icons::DOWNLOAD),
            t!("Install"),
            if enough { SpButtonKind::InstallBlue } else { SpButtonKind::Neutral },
            None,
            vs,
        );
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if go.activated && enough && !f.x && !f.y && !bp.focus.moved
            && bp.install.as_ref().is_some_and(|(app, path, link, os)| {
                *app == id && *path == chosen && *link == shortcut && *os == platform
            })
        {
            if with_library(f.app, f.actions, |lib, cx| lib.install_selected(cx, id, chosen, shortcut, platform, &plan.picker)) == Some(true) {
                bp.install = None;
                bp.install_plan_cache = None;
                bp.back(f.now);
            } else if let Some(choice) = bp.install.as_mut() {
                bp.focus.current = Some(Id::unique(("bp-install-refresh", id)));
                bp.focus.by_pointer = false;
                bp.focus.moved = true;
                ui.ctx().request_repaint();
                plan.picker.refresh(ui, f.app.state.steam_id, &f.app.local.steam_root, &f.app.local.libraries, &mut choice.1, true);
                bp.install_plan_cache = Some((id, platform, plan));
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if go.activated && enough {
            let fresh_free = local::manage::available_space(&chosen).unwrap_or(free);
            if plan.size == 0 || fresh_free == 0 || fresh_free >= plan.size {
                with_library(f.app, f.actions, |lib, cx| lib.install_to(cx, id, chosen.clone(), shortcut, platform));
                bp.install = None;
                bp.install_plan_cache = None;
                bp.back(f.now);
            } else {
                bp.install_plan_cache = None;
                f.actions.push(Action::Toast(t!("There isn't enough free space on this drive.").into()));
            }
        }
        let cancel = sp_button(
            ui,
            &mut bp.focus,
            Id::unique(("bp-install-cancel", id)),
            cancel_rect,
            clip,
            Some(icons::X),
            t!("Cancel"),
            SpButtonKind::Neutral,
            None,
            vs,
        );
        if cancel.activated || chrome.dismissed_outside {
            bp.install = None;
            bp.back(f.now);
        }
        return f.view.height();
    }

    let left = f.view.left() + f.pad;
    let mut y = top + 20.0 * s;
    let header = Rect::from_min_size(pos2(left, y), vec2(560.0 * s, 262.0 * s));
    let header_r = 14.0 * s;
    paint::shadow(ui.painter(), header, 14.0 * s, s, 0.8, Color32::from_black_alpha(220));
    if !w::paint_cover(ui, header, &art::header(id), paint::radius(header_r)) {
        paint::skeleton(ui, &f.t, header, paint::radius(header_r));
    }
    let p = ui.painter().clone();
    let tx = header.right() + 48.0 * s;
    let tw = f.view.right() - f.pad - tx;
    paint::wrapped(&p, pos2(tx, y), &t!("Install {game}", game = name), w::font_bold(40.0 * s), f.t.text, tw, 2);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (enough, issue, facts) = {
        let check = plan.picker.checked(&chosen);
        (check.is_ok(), check.err(), [
            (t!("Estimated size"), if plan.size > 0 { ui::bytes(plan.size) } else { t!("Unknown").to_string() }),
            (t!("FREE SPACE THERE"), check.map(|(_, space)| ui::bytes(space.available)).unwrap_or_else(|_| "—".into())),
        ])
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let free = plan.libraries.iter().find(|(l, _)| *l == chosen).map(|(_, f)| *f).unwrap_or(0);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let enough = plan.size == 0 || free == 0 || free >= plan.size;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let facts = [
        (t!("SIZE ON DISK"), if plan.size > 0 { ui::bytes(plan.size) } else { t!("Unknown").to_string() }),
        (t!("FREE SPACE THERE"), if free > 0 { ui::bytes(free) } else { "—".to_string() }),
    ];
    let mut fx = tx;
    for (label, value) in facts {
        p.text(pos2(fx, y + 120.0 * s), Align2::LEFT_TOP, label, w::font_bold(15.0 * s), f.t.text_faint);
        let r = p.text(pos2(fx, y + 146.0 * s), Align2::LEFT_TOP, value, w::font_semibold(28.0 * s), f.t.text);
        fx = r.right().max(fx + 200.0 * s) + 60.0 * s;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(reason) = issue {
        paint::wrapped(&p, pos2(tx, y + 200.0 * s), reason, w::font_semibold(19.0 * s), if chosen.as_os_str().is_empty() { f.t.text_dim } else { f.t.danger }, tw, 2);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if !enough {
        p.text(pos2(tx, y + 200.0 * s), Align2::LEFT_TOP, t!("There isn't enough free space on this drive."), w::font_semibold(19.0 * s), f.t.danger);
    }
    y = header.bottom() + 50.0 * s;

    if plan.choose_platform {
        let version = if platform == "linux" { t!("Linux (native)") } else { t!("Windows (runs with Proton)") };
        let (_, hit) = button(bp, ui, f, Id::unique("bp-install-platform"), pos2(left, y), 0.0, Some(icons::CONTROLLER), version, Kind::Secondary, None);
        if hit.activated {
            if let Some(choice) = bp.install.as_mut() {
                choice.3 = if platform == "linux" { "windows" } else { "linux" };
            }
        }
        y += 86.0 * s;
    }
    heading(ui, f, &mut y, t!("Install location"));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (enough, go_id) = {
        use super::manage::install::{locations, Location};
        let result = locations(bp, ui, f, id, &mut y, &mut plan.picker, &chosen);
        if matches!(result, Location::Settings) {
            return y - top;
        }
        bp.install_plan_cache = Some((id, platform, plan.clone()));
        match result {
            Location::Stable(go) if enough => (true, go),
            _ => (false, Id::unique(("bp-install-muted", id))),
        }
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    for (k, (lib, free)) in plan.libraries.iter().enumerate() {
        let label = format!("{}   ·   {}", lib.display(), t!("{free} free", free = ui::bytes(*free)));
        let on = *lib == chosen;
        let (_, hit) = button(bp, ui, f, Id::unique(("bp-install-lib", k)), pos2(left, y), 900.0 * s, Some(if on { icons::CHECK } else { icons::DRIVES }), &label, if on { Kind::Primary } else { Kind::Secondary }, None);
        if hit.activated {
            if let Some(choice) = bp.install.as_mut() {
                choice.1 = lib.clone();
            }
        }
        y += 72.0 * s + 14.0 * s;
    }
    y += 20.0 * s;
    let label = if shortcut { t!("Desktop shortcut: on") } else { t!("Desktop shortcut: off") };
    let (_, hit) = button(bp, ui, f, Id::unique("bp-install-shortcut"), pos2(left, y), 0.0, Some(icons::DESKTOP), label, Kind::Secondary, None);
    if hit.activated {
        if let Some(choice) = bp.install.as_mut() {
            choice.2 = !choice.2;
        }
    }
    y += 72.0 * s + 40.0 * s;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let go_id = Id::unique(("bp-install-go", id));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if enough {
        bp.preferred = Some(go_id);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { bp.preferred = Some(go_id); }
    let (r, go) = button(bp, ui, f, go_id, pos2(left, y), 280.0 * s, Some(icons::DOWNLOAD), t!("Install"), if enough { Kind::Play } else { Kind::Muted }, None);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if go.activated && enough && !f.x && !f.y && !bp.focus.moved
        && bp.install.as_ref().is_some_and(|(app, path, link, os)| {
            *app == id && *path == chosen && *link == shortcut && *os == platform
        })
    {
        if with_library(f.app, f.actions, |lib, cx| lib.install_selected(cx, id, chosen, shortcut, platform, &plan.picker)) == Some(true) {
            bp.install = None;
            bp.install_plan_cache = None;
            bp.back(f.now);
        } else if let Some(choice) = bp.install.as_mut() {
            bp.focus.current = Some(Id::unique(("bp-install-refresh", id)));
            bp.focus.by_pointer = false;
            bp.focus.moved = true;
            ui.ctx().request_repaint();
            plan.picker.refresh(ui, f.app.state.steam_id, &f.app.local.steam_root, &f.app.local.libraries, &mut choice.1, true);
            bp.install_plan_cache = Some((id, platform, plan));
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if go.activated && enough {
        // Revalidate free space on the chosen library right before starting the install.
        let fresh_free = local::manage::available_space(&chosen).unwrap_or(free);
        if plan.size == 0 || fresh_free == 0 || fresh_free >= plan.size {
            with_library(f.app, f.actions, |lib, cx| lib.install_to(cx, id, chosen.clone(), shortcut, platform));
            bp.install = None;
            bp.install_plan_cache = None;
            bp.back(f.now);
        } else {
            bp.install_plan_cache = None;
            f.actions.push(Action::Toast(t!("There isn't enough free space on this drive.").into()));
        }
    }
    let (_, cancel) = button(bp, ui, f, Id::unique(("bp-install-cancel", id)), pos2(r.right() + 20.0 * s, y), 0.0, Some(icons::X), t!("Cancel"), Kind::Secondary, None);
    if cancel.activated {
        bp.install = None;
        bp.back(f.now);
    }
    y += 72.0 * s;
    y - top + 40.0 * s
}

#[derive(Debug)]
pub(super) struct StoreShotView {
    visit: u64,
    app: AppId,
    account: Option<(model::SteamId, u64)>,
    retired: bool,
    initial_first: bool,
    key: Option<StoreShotKey>,
    request: Option<StoreShotScope>,
    input_frame: Option<u64>,
}

impl StoreShotView {
    fn bind(&mut self, visit: u64, app: AppId, account: Option<(model::SteamId, u64)>) -> bool {
        if self.visit != visit || self.app != app || (self.account.is_some() && self.account != account) {
            self.retired = true;
            self.key = None;
            self.request = None;
        }
        if self.retired { return false; }
        self.account = account;
        true
    }
}

fn store_shot_account(f: &Frame) -> Option<(model::SteamId, u64)> {
    if f.app.demo || f.app.exiting { return None; }
    Some((super::identity::viewer(&f.app.state)?, f.app.qam_identity_epochs().0))
}

pub(super) fn store_shot_feed(bp: &BigPicture, f: &mut Frame, id: AppId) -> StoreShotFeed {
    if bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Store) {
        return StoreShotFeed::Unavailable;
    }
    let Some(account) = store_shot_account(f) else { return StoreShotFeed::Unavailable; };
    with_store(f.app, f.actions, |st, cx| st.big_picture_screenshots(cx, id, account))
        .unwrap_or(StoreShotFeed::Unavailable)
}

fn open_store_shot(bp: &mut BigPicture, f: &mut Frame, id: AppId, chosen: StoreShot) {
    let StoreShotFeed::Ready(shots) = store_shot_feed(bp, f, id) else { return; };
    if !shots.iter().any(|s| s.scope == chosen.scope && s.key == chosen.key) {
        return;
    }
    let source = bp.page_focus_epoch;
    bp.open(Page::Shots(id, 0), f.now);
    if bp.page_focus_epoch != source && bp.page() == Page::Shots(id, 0) {
        bp.store_shot_view = Some(StoreShotView {
            visit: bp.page_focus_epoch, app: id, account: Some(chosen.scope.account),
            retired: false, initial_first: false, key: Some(chosen.key),
            request: Some(chosen.scope), input_frame: None,
        });
    }
}

fn store_shot_index(shots: &[StoreShot], key: &StoreShotKey) -> Option<usize> {
    shots.iter().position(|s| &s.key == key)
}

fn store_shot_step(
    frame_seen: &mut Option<u64>, frame: u64, inputs: [Option<i32>; 4],
) -> Option<i32> {
    if *frame_seen == Some(frame) { return None; }
    *frame_seen = Some(frame);
    inputs.into_iter().flatten().next()
}

fn store_shot_message(ui: &Ui, f: &Frame, area: Rect, message: &str) {
    ui.painter().text(area.center(), Align2::CENTER_CENTER, message,
        w::font_semibold(20.0 * f.s), f.t.text_dim);
}

/// One screenshot over the whole page; left/right flip through them.
fn shots(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, deep_link: usize) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let reduced_motion = super::is_reduced_motion_ctx(ui.ctx());
    if steam_skin {
        ui.painter().rect_filled(f.view, egui::CornerRadius::ZERO, super::steam_skin_views::STEAM_BG_DEEP);
    }
    let area = f.view.shrink2(vec2(f.pad, 20.0 * s));
    let account = store_shot_account(f);
    let visit = bp.page_focus_epoch;
    let frame = ui.ctx().cumulative_frame_nr();
    let direction = bp.shot_step.take();
    let input_open = bp.shot_input_open && ui.is_enabled();
    let view = bp.store_shot_view.get_or_insert(StoreShotView {
        visit, app: id, account, retired: false,
        // The explicit unselected Deep Link is allowed to choose the first
        // valid shot. An old numbered action is never reinterpreted.
        initial_first: deep_link == 0, key: None, request: None, input_frame: None,
    });
    if !view.bind(visit, id, account) {
        bp.shot_wheel = 0.0;
        store_shot_message(ui, f, area, t!("Unavailable"));
        return f.view.height();
    }
    let list = match store_shot_feed(bp, f, id) {
        StoreShotFeed::Ready(list) => list,
        other => {
            bp.shot_wheel = 0.0;
            let view = bp.store_shot_view.as_mut().unwrap();
            let first_in_frame = view.input_frame.replace(frame) != Some(frame);
            view.request = None;
            match other {
                StoreShotFeed::Waiting => {
                    paint::skeleton(ui, &f.t, area, paint::radius(12.0 * s));
                }
                StoreShotFeed::Empty => store_shot_message(ui, f, area, t!("No screenshots")),
                StoreShotFeed::Failed => {
                    store_shot_message(ui, f, area, t!("Unavailable"));
                    let r = Rect::from_center_size(area.center() + vec2(0.0, 58.0 * s), vec2(170.0 * s, 46.0 * s));
                    let hit = bp.focus.item(ui, Id::unique(("bp-shot-retry", id, visit)), r, ui.clip_rect(), Place::Page);
                    ui.painter().rect_filled(r, paint::radius(4.0 * s), if hit.focused { super::steam_skin::SpPalette::FOCUS_BG }
                        else { super::steam_skin_views::STEAM_SURFACE_ELEVATED });
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, t!("Retry"), w::font_semibold(18.0 * s), f.t.text);
                    if input_open && first_in_frame && hit.activated && let Some(account) = account
                    {
                        with_store(f.app, f.actions, |st, cx| st.retry_big_picture_screenshots(cx, id, account));
                    }
                }
                _ => store_shot_message(ui, f, area, t!("Unavailable")),
            }
            return f.view.height();
        }
    };
    let view = bp.store_shot_view.as_mut().unwrap();
    if view.initial_first {
        view.key = Some(list[0].key.clone());
        view.initial_first = false;
    }
    let Some(mut i) = view.key.as_ref().and_then(|key| store_shot_index(&list, key)) else {
        bp.shot_wheel = 0.0;
        store_shot_message(ui, f, area, t!("Unavailable"));
        return f.view.height();
    };
    if view.request.as_ref() != Some(&list[i].scope) {
        view.request = Some(list[i].scope.clone());
        bp.shot_wheel = 0.0;
        bp.shot_since = (f.now, 0.0);
    }
    bp.bg_want = Some(id);
    let hit = bp.focus.item(ui, Id::unique(("bp-shot-view", id)), area, ui.clip_rect(), Place::Page);
    bp.focus.hide_ring();

    let n = list.len();
    let mut arrow = None;
    let mut controls = Vec::new();
    if n > 1 {
        for (way, icon) in [(-1i32, icons::CARET_LEFT), (1, icons::CARET_RIGHT)] {
            let c = pos2(area.center().x + way as f32 * (area.width() / 2.0 - 30.0 * s), area.center().y);
            let r = Rect::from_center_size(c, vec2(60.0 * s, 60.0 * s));
            let resp = ui.interact(r, Id::unique(("bp-shot-arrow", id, way)), egui::Sense::click());
            let hover = if reduced_motion { if resp.hovered() { 1.0 } else { 0.0 } }
                else { ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12) };
            controls.push((c, icon, hover));
            if resp.clicked() { arrow = Some(way); }
        }
    }
    let view = bp.store_shot_view.as_mut().unwrap();
    if input_open && n > 1 && view.input_frame != Some(frame) {
        if f.now - bp.shot_since.0 < 0.3 {
            bp.shot_wheel = 0.0;
        } else if ui.rect_contains_pointer(area) {
            let d = ui.input(|i| i.smooth_scroll_delta);
            bp.shot_wheel += d.y + d.x;
        }
        let wheel = if bp.shot_wheel.abs() > 30.0 {
            Some(if bp.shot_wheel < 0.0 { 1 } else { -1 })
        } else { None };
        if let Some(step) = store_shot_step(
            &mut view.input_frame, frame, [direction, arrow, hit.activated.then_some(1), wheel],
        ) {
            i = if step < 0 { i.checked_sub(1).unwrap_or(n - 1) } else { (i + 1) % n };
            view.key = Some(list[i].key.clone());
            bp.shot_since = (f.now, step as f32);
            bp.shot_wheel = 0.0;
        }
    } else if !input_open || n < 2 {
        bp.shot_wheel = 0.0;
    }

    let shot = &list[i].key;
    let (at, way) = bp.shot_since;
    let k = if reduced_motion || way == 0.0 { 1.0 } else { since(ui, at, 0.3) };
    let r = area.translate(vec2((1.0 - k) * 120.0 * s * way, 0.0));
    let c = paint::faded(ui, area.expand(200.0 * s), k);
    let fit = |c: &Ui, url: &str| w::paint_contain(c, r, url, Align2::CENTER_CENTER);
    if !fit(&c, &shot.full) && !fit(&c, &shot.thumb) {
        let is_pending = |uri: &str| matches!(
            egui::Image::new(uri).load_for_size(c.ctx(), r.size()),
            Ok(egui::load::TexturePoll::Pending { .. })
        );
        if is_pending(&shot.full) || is_pending(&shot.thumb) {
            paint::skeleton(ui, &f.t, area, paint::radius(if steam_skin { 4.0 * s } else { 12.0 * s }));
        } else {
            store_shot_message(ui, f, area, t!("Unavailable"));
        }
    }
    for (c, icon, hover) in controls {
        ui.painter().circle_filled(c, 30.0 * s * (1.0 + 0.12 * hover),
            Color32::from_black_alpha((140.0 + 80.0 * hover) as u8));
        ui.painter().text(c, Align2::CENTER_CENTER, icon, w::font(30.0 * s), f.t.text);
    }
    let label = format!("{} / {}", i + 1, list.len());
    let pill = Rect::from_center_size(pos2(area.center().x, area.bottom() - 24.0 * s), vec2(130.0 * s, 44.0 * s));
    if steam_skin {
        ui.painter().rect_filled(pill, paint::radius(4.0 * s), super::steam_skin_views::STEAM_SURFACE_ELEVATED);
        ui.painter().rect_stroke(pill, paint::radius(4.0 * s), egui::Stroke::new(1.0, super::steam_skin_views::STEAM_BORDER_SUBTLE), egui::StrokeKind::Inside);
    } else {
        ui.painter().rect_filled(pill, paint::radius(22.0 * s), Color32::from_black_alpha(170));
    }
    ui.painter().text(pill.center(), Align2::CENTER_CENTER, label, w::font_semibold(20.0 * s), f.t.text);
    f.view.height()
}

#[test]
fn store_gallery_relocates_exact_pair_and_consumes_one_flip_per_frame() {
    let shots = [("a", "a-small"), ("b", "b-small")].map(|(full, thumb)| StoreShot::fixture(
        7, 0, StoreShotKey { full: full.into(), thumb: thumb.into() },
    ));
    assert_eq!(store_shot_index(&shots, &shots[1].key), Some(1));
    let reordered = [shots[1].clone(), shots[0].clone()];
    assert_eq!(store_shot_index(&reordered, &shots[1].key), Some(0));
    let changed = StoreShotKey { thumb: "b-new-thumb".into(), ..shots[1].key.clone() };
    assert_eq!(store_shot_index(&reordered, &changed), None);
    assert_eq!(store_shot_index(&shots[..1], &shots[1].key), None);

    let mut frame = None;
    assert_eq!(store_shot_step(&mut frame, 10, [Some(-1), Some(1), Some(1), Some(1)]), Some(-1));
    assert_eq!(store_shot_step(&mut frame, 10, [None, Some(1), None, None]), None);
    assert_eq!(store_shot_step(&mut frame, 11, [None, Some(1), None, None]), Some(1));
}

#[test]
fn store_gallery_never_revives_a_previous_account_login_or_visit() {
    fn visit() -> StoreShotView {
        StoreShotView {
            visit: 3, app: 7, account: Some((41, 12)),
            retired: false, initial_first: false,
            key: Some(StoreShotKey { full: "a".into(), thumb: "a-small".into() }),
            request: None, input_frame: None,
        }
    }
    let mut w = visit();
    assert!(w.bind(3, 7, Some((41, 12))));
    assert!(!w.bind(3, 7, None));
    assert!(!w.bind(3, 7, Some((41, 12))));
    assert!(w.key.is_none());
    assert!(!visit().bind(3, 7, Some((41, 13))));
    assert!(!visit().bind(3, 7, Some((42, 12))));
    assert!(!visit().bind(4, 7, Some((41, 12))));
    assert!(!visit().bind(3, 8, Some((41, 12))));
}

// ---------- Search with the shared on-screen keyboard ----------

/// Keep the debounce timer and the visible results on the same rule.
/// A single ideograph can be a complete title. Explicit submission still
/// allows any short query, including a one-letter Latin title.
pub(super) fn store_auto_query(q: &str) -> bool {
    let mut chars = q.chars();
    let Some(first) = chars.next() else { return false };
    chars.next().is_some() || matches!(first as u32,
        0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2fa1f | 0x30000..=0x323af)
}

const STORE_DEBOUNCE_SECS: f64 = 0.6;

fn debounce_store_query(submitted: &mut String, query: &str, elapsed: f64) -> Option<std::time::Duration> {
    if submitted.as_str() == query {
        return None;
    }
    // Never present the old title's tiles as choices for different text.
    submitted.clear();
    if !store_auto_query(query) {
        return None;
    }
    let elapsed = if elapsed.is_finite() { elapsed.max(0.0) } else { 0.0 };
    if elapsed >= STORE_DEBOUNCE_SECS {
        submitted.push_str(query);
        None
    } else {
        Some(std::time::Duration::from_secs_f64((STORE_DEBOUNCE_SECS - elapsed).max(0.01)))
    }
}

/// The search field and library use the same token and multi-language name matching.
fn global_search_title<'a>(query: &library_search::Query, names: &[&'a str], hidden: bool, prefer_han: bool) -> Option<&'a str> {
    if hidden || query.is_empty() || !query.matches_any(names) {
        return None;
    }
    library_title(names, query, prefer_han)
}

/// Match the Store's existing visibility policy before deciding whether to show its empty state.
fn visible_search_rows<T>(rows: &[T], shown: impl Fn(&T) -> Option<bool>) -> Vec<&T> {
    rows.iter().filter(|row| shown(row) != Some(false)).collect()
}

type GlobalSearchHits = std::sync::Arc<Vec<(AppId, String, bool)>>;

/// Retain only the last search, including empty results. Typing must not depend
/// on Store connectivity, and idle frames must not rescan a large library.
fn global_library_hits(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, raw: &str) -> GlobalSearchHits {
    // AuroraDefault retains its existing fallback and cache.
    global_library_hits_impl(bp, ui, f, raw, None).unwrap_or_default()
}

fn global_library_hits_verified(bp: &mut BigPicture, ui: &Ui, f: &mut Frame,
    raw: &str, visibility: library_search_entry::LibraryVisibility,
) -> Option<GlobalSearchHits> {
    if visibility.owner != f.app.state.steam_id {
        return None;
    }
    global_library_hits_impl(bp, ui, f, raw, Some(visibility))
}

fn global_library_hits_impl(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, raw: &str,
    visibility: Option<library_search_entry::LibraryVisibility>,
) -> Option<GlobalSearchHits> {
    type NativeProof = (String, library_search_entry::LibraryVisibility);
    let collections_rev = if let Some(proof) = &visibility {
        proof.revision
    } else {
        with_library(f.app, f.actions, |lib, _| lib.collections_rev())?
    };
    let prefer_han = i18n::language() == i18n::Lang::SimplifiedChinese;
    let signature = Id::unique((raw, f.app.state.steam_id, f.app.apps_rev, f.app.local_rev,
        f.app.player_games_rev, collections_rev, prefer_han, f.app.demo));
    // A replaced provider can repeat its revision. Only an exact owner,
    // query and hidden snapshot comparison may validate a native cache hit.
    let proof = visibility.as_ref().map(|v| (raw.to_owned(), v.clone()));
    let key = Id::unique(if visibility.is_some() {
        "bp-native-global-library-hits"
    } else {
        "bp-global-library-hits"
    });
    if let Some((old, old_proof, hits)) =
        ui.ctx().data(|d| d.get_temp::<(Id, Option<NativeProof>, GlobalSearchHits)>(key))
        && old == signature && old_proof == proof
    {
        return Some(hits);
    }
    // The native visit owns scroll restoration. A visibility refresh in
    // one source must not reset the other source's same-query return anchor.
    if visibility.is_none() {
        *bp.scroller("global-library-hits") = Default::default();
        *bp.scroller("global-store-hits") = Default::default();
    }
    let hidden = if let Some(proof) = &visibility {
        proof.hidden.clone()
    } else {
        std::sync::Arc::new(with_library(f.app, f.actions, |lib, _| lib.hidden_set())?)
    };
    let query = library_search::Query::new(raw);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let aliases = (!query.is_empty() && !f.app.demo).then(|| {
        library_search::copy_titles(f.app.local.installations.iter().map(|g| (g.app_id, g.name.as_str())))
    });
    let history: std::collections::HashMap<_, _> = f.app.state.player_games.get(&f.app.state.steam_id)
        .and_then(|r| r.as_ref().ok()).into_iter().flatten().map(|g| (g.app_id, g.name.as_str())).collect();
    let mut rows: Vec<_> = crate::builtin::entries(&f.app.state, &f.app.local).iter().filter_map(|e| {
        let names = [e.name, e.installed.map_or("", |g| g.name.as_str()), history.get(&e.app_id).copied().unwrap_or("")];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let names = library_search::expand_titles(&names, aliases.as_ref()
            .and_then(|all| all.get(&e.app_id)).map(Vec::as_slice));
        let title = global_search_title(&query, &names, hidden.contains(&e.app_id), prefer_han)?;
        Some((e.app_id, title.to_owned(), e.installed.is_some()))
    }).collect();
    library_search::rank_filtered_entries(raw, &mut rows, |(id, title, installed)| (*id, title.as_str(), *installed, 0));
    let hits = std::sync::Arc::new(rows);
    ui.ctx().data_mut(|d| d.insert_temp(key, (signature, proof, hits.clone())));
    Some(hits)
}

#[cfg(test)]
mod store_search_tests {
    use super::{debounce_store_query, global_search_title, library_search, visible_search_rows};

    #[test]
    fn live_library_results_do_not_wait_for_store_and_hide_filtered_rows() {
        let mut submitted = String::from("Portal");
        debounce_store_query(&mut submitted, "h", 0.0);
        assert!(submitted.is_empty());
        let q = library_search::Query::new("h");
        assert_eq!(global_search_title(&q, &["Portal", "Half-Life"], false, false), Some("Half-Life"));
        assert!(global_search_title(&q, &["Half-Life"], true, false).is_none());
        assert!(global_search_title(&q, &["Portal"], false, false).is_none());
        assert!(global_search_title(&library_search::Query::new(" "), &["Portal"], false, false).is_none());
    }

    #[test]
    fn wave21_live_osk_preview_cannot_register_focus_or_consume_a_on_edits() {
        // The candidate picker and the committed field can change independently.
        // Updating either while editing cannot call the background Focus::item.
        for _edit in ["p", "po", "p", "", "上屏"] {
            let hit = super::shelf_hit(false, || panic!("background received an input target"));
            assert!(!hit.focused && !hit.activated && hit.response.is_none());
        }
        let hit = super::shelf_hit(true, || super::Hit {
            activated: true, focused: true, glow: 1.0, response: None,
        });
        assert!(hit.focused && hit.activated);
    }

    #[test]
    fn wave21_typing_deletion_and_hidden_results_keep_appid_identity() {
        let rows = [(11u32, "Portal", false), (22, "Portal", false), (33, "Porter", true)];
        for (raw, expected) in [("p", vec![11, 22]), ("port", vec![11, 22]),
            ("porter", vec![]), ("port", vec![11, 22]), ("", vec![])] {
            let q = library_search::Query::new(raw);
            let hits: Vec<_> = rows.iter().filter_map(|&(id, s, hide)|
                global_search_title(&q, &[s], hide, false).map(|_| id)).collect();
            assert_eq!(hits, expected);
        }
        assert_ne!(super::global_hit_id(false, 11), super::global_hit_id(false, 22));
        assert_ne!(super::global_hit_id(false, 11), super::global_hit_id(true, 11));
    }

    #[test]
    fn filtered_out_store_responses_have_an_empty_visible_result_list() {
        assert!(visible_search_rows(&[1, 2], |_| Some(false)).is_empty());
        assert!(visible_search_rows(&[] as &[u32], |_| Some(true)).is_empty());
        assert_eq!(visible_search_rows(&[1, 2], |id| Some(*id == 2)), [&2]);
    }

    #[test]
    fn editing_hides_the_previous_title_until_the_new_query_is_ready() {
        let mut last = "英雄".to_owned();
        debounce_store_query(&mut last, "英", 0.1);
        assert!(last.is_empty());
        debounce_store_query(&mut last, "英", 0.6);
        assert_eq!(last, "英");
        debounce_store_query(&mut last, "𠮷", 0.7);
        assert_eq!(last, "𠮷");
        debounce_store_query(&mut last, "v", 2.0);
        assert!(last.is_empty());
        last.push('v');
        debounce_store_query(&mut last, "v", 2.5);
        assert_eq!(last, "v");
        debounce_store_query(&mut last, "", 0.0);
        assert!(last.is_empty());
        debounce_store_query(&mut last, "vv", 0.9);
        assert_eq!(last, "vv");
    }

    #[test]
    fn debounce_schedules_repaint_wake_until_elapsed_and_clears_after_dispatch() {
        let mut submitted = String::from("Portal");
        // Pending auto-query must clear stale results and request a wake for the remaining window.
        let wait = debounce_store_query(&mut submitted, "tunic", 0.1)
            .expect("pending store_auto_query must schedule a repaint wake");
        assert!(submitted.is_empty());
        assert!((wait.as_secs_f64() - 0.5).abs() < 1e-6);

        // Passing the returned wake to egui must schedule a bounded viewport repaint.
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.ctx().request_repaint_after(wait);
        });
        out.textures_delta.clear();
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(delay <= std::time::Duration::from_millis(600), "expected <=600ms wake, got {delay:?}");

        // Near-boundary elapsed clamps to >= 10ms, and negative/NaN elapsed safely wait 600ms.
        let near = debounce_store_query(&mut submitted, "tunic", 0.599).expect("near boundary wake");
        assert_eq!(near, std::time::Duration::from_millis(10));
        let neg = debounce_store_query(&mut submitted, "tunic", -0.25).expect("negative elapsed wake");
        assert_eq!(neg, std::time::Duration::from_millis(600));
        let nan = debounce_store_query(&mut submitted, "tunic", f64::NAN).expect("NaN elapsed wake");
        assert_eq!(nan, std::time::Duration::from_millis(600));

        // Once 0.6s has elapsed, dispatch submits the query and needs no further debounce wake.
        assert_eq!(debounce_store_query(&mut submitted, "tunic", 0.6), None);
        assert_eq!(submitted, "tunic");
        assert_eq!(debounce_store_query(&mut submitted, "tunic", 0.65), None);

        // Non-auto queries (empty / single Latin letter) clear stale state without spurious wakes.
        assert_eq!(debounce_store_query(&mut submitted, "t", 0.1), None);
        assert!(submitted.is_empty());
        assert_eq!(debounce_store_query(&mut submitted, "", 0.0), None);
    }
}

fn global_hit_id(store: bool, id: AppId) -> Id {
    Id::unique((if store { "bp-result" } else { "bp-global-library-hit" }, id))
}

pub(super) fn search_input_id() -> Id {
    Id::unique("bp-search-box")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SearchX { Keyboard, Clear }

impl SearchX {
    fn for_query(query: &str) -> Self {
        if query.trim().is_empty() { Self::Keyboard } else { Self::Clear }
    }
    fn hint(self) -> String {
        match self {
            Self::Keyboard => t!("Keyboard").into(),
            Self::Clear => i18n::steam_loc_or("#Clear", t!("Clear")),
        }
    }
    fn apply(self, bp: &mut BigPicture, now: f64) {
        match self {
            Self::Keyboard => { bp.search_osk_open = true; bp.osk.reset_focus(); }
            Self::Clear => {
                bp.query.clear();
                bp.submitted.clear();
                bp.query_changed = now;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SearchFriendY {
    pass: u64,
    visit: u64,
    query_epoch: u64,
    focus: Id,
}

impl SearchFriendY {
    fn current(bp: &BigPicture, ui: &Ui) -> Option<Self> {
        if bp.page() != Page::Search || bp.search_osk_open || !ui.is_enabled() {
            return None;
        }
        Some(Self {
            pass: ui.ctx().cumulative_pass_nr(),
            visit: bp.page_focus_epoch,
            query_epoch: bp.query_changed.to_bits(),
            focus: bp.focus.current?,
        })
    }
}

fn search_friend_y_key() -> Id {
    Id::unique("bp-search-friend-y")
}

// Only the active, current friend row can publish. Its ready flag is the
// same owner/query/relationship/visibility gate used to open private chat.
pub(self) fn publish_search_friend_y(bp: &BigPicture, ui: &Ui, fid: Id, chat_ready: bool) {
    if chat_ready && let Some(current) = SearchFriendY::current(bp, ui) && current.focus == fid {
        ui.data_mut(|d| d.insert_temp(search_friend_y_key(), current));
    }
}

pub(super) fn search_y_hint(bp: &BigPicture, ui: &Ui) -> Option<String> {
    let current = SearchFriendY::current(bp, ui)?;
    (ui.data(|d| d.get_temp::<SearchFriendY>(search_friend_y_key())) == Some(current))
        .then(|| t!("Send a message").to_owned())
}

// Three stops sampled on the unobstructed Search margin, anchored to the
// viewport rather than the scrolling results so the material stays put.
fn search_background_mesh(rect: Rect) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    for (y, color) in [
        (rect.top(), Color32::from_rgb(6, 10, 14)),
        (rect.center().y, Color32::from_rgb(9, 14, 20)),
        (rect.bottom(), Color32::from_rgb(13, 19, 26)),
    ] {
        mesh.colored_vertex(pos2(rect.left(), y), color);
        mesh.colored_vertex(pos2(rect.right(), y), color);
    }
    for start in [0, 2] {
        mesh.add_triangle(start, start + 1, start + 2);
        mesh.add_triangle(start + 2, start + 1, start + 3);
    }
    mesh
}

#[cfg(test)]
mod w108_search_tests {
    use super::*;
    #[test]
    fn search_background_three_anchored_stops() {
        let m = search_background_mesh(Rect::from_min_max(pos2(4., 12.), pos2(100., 92.)));
        assert_eq!(m.indices.len(), 12);
        assert_eq!(m.vertices.len(), 6);
        for (pair, (y, rgb)) in m.vertices.chunks_exact(2).zip([
            (12., [6, 10, 14]), (52., [9, 14, 20]), (92., [13, 19, 26])
        ]) {
            assert_eq!(pair[0].pos, pos2(4., y)); assert_eq!(pair[1].pos, pos2(100., y));
            assert!(pair.iter().all(|v| v.color == Color32::from_rgb(rgb[0], rgb[1], rgb[2])));
        }
    }
    #[test]
    fn w25_search_friend_y_requires_live_focused_action_on_this_pass() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open(Page::Search, 1.0);
        bp.search_osk_open = false;
        let first = Id::unique("w25-search-visible-friend-fixture");
        let other = Id::unique("w25-search-other-row-fixture");
        bp.focus.current = Some(first);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            publish_search_friend_y(&bp, ui, first, false);
            assert!(search_y_hint(&bp, ui).is_none());
            publish_search_friend_y(&bp, ui, other, true);
            assert!(search_y_hint(&bp, ui).is_none());
            publish_search_friend_y(&bp, ui, first, true);
            publish_search_friend_y(&bp, ui, other, false);
            assert_eq!(search_y_hint(&bp, ui).as_deref(), Some(t!("Send a message")));
            bp.focus.current = Some(other);
            assert!(search_y_hint(&bp, ui).is_none());
            bp.focus.current = Some(first);
            bp.search_osk_open = true;
            assert!(search_y_hint(&bp, ui).is_none());
            bp.search_osk_open = false;
            bp.query_changed += 2.0;
            assert!(search_y_hint(&bp, ui).is_none());
            publish_search_friend_y(&bp, ui, first, true);
            assert!(search_y_hint(&bp, ui).is_some());
        });
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(search_y_hint(&bp, ui).is_none(), "a previous egui pass cannot advertise Y");
        });
    }

    #[test]
    fn search_x_uses_same_query_for_footer_and_action() {
        let mut bp = BigPicture::default();
        bp.query = " tunic ".into(); bp.submitted = "tunic".into();
        let action = SearchX::for_query(&bp.query);
        assert_eq!(action, SearchX::Clear);
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || assert_eq!(action.hint(), "清除"));
        action.apply(&mut bp, 9.25);
        assert!(bp.query.is_empty() && bp.submitted.is_empty() && !bp.search_osk_open);
        assert_eq!(bp.query_changed, 9.25);
        let action = SearchX::for_query("   ");
        assert_eq!(action, SearchX::Keyboard);
        assert_eq!(action.hint(), t!("Keyboard"));
        action.apply(&mut bp, 10.0);
        assert!(bp.search_osk_open);
    }
}

fn search(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    ui.data_mut(|d| d.remove::<SearchFriendY>(search_friend_y_key()));
    let s = f.s;
    let mut y = top + 16.0 * s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let steam_skin = is_steam_skin(ui.ctx());
    // Search a moment after typing stops; schedule an on-demand repaint wake so
    // Wayland/egui wakes up at t = 0.6s to dispatch Store suggestions cleanly.
    if let Some(wait) = debounce_store_query(&mut bp.submitted, bp.query.trim(), f.now - bp.query_changed) {
        ui.ctx().request_repaint_after(wait);
    }

    if steam_skin {
        // Align with `tb1d1.search.all`: reuse the persistent `<Header>` expanded search input
        // (zero duplicate in-page search box, zero Aurora `heading()`, zero `paint_focus_glow_ring`),
        // opening straight into the centered `All / Library / Store / Friends` `GamepadTabbedPage` strip.
        let vs = steam_views_scale(bp, ui, f);
        ui.painter().add(search_background_mesh(f.view));
        let mut entry = library_search_entry::Entry::prepare(bp, ui, f);
        if !bp.search_osk_open && ui.is_enabled() && f.x && entry.accepts_inputs() {
            let action = SearchX::for_query(&bp.query);
            action.apply(bp, f.now);
            if action == SearchX::Clear {
                // Invalidate this visit's issued flag/counts before painting the idle frame.
                entry = library_search_entry::Entry::prepare(bp, ui, f);
            }
            ui.ctx().request_repaint();
        }
        let browse_hits = ui.is_enabled() && !bp.search_osk_open;
        if bp.search_osk_open {
            bp.focus.current = Some(super::steam_ui::chrome::top_search_id());
            bp.preferred = Some(super::steam_ui::chrome::top_search_id());
        }
        let tab_top = top + 10.0 * vs;
        return entry.draw(bp, ui, f, top, tab_top, browse_hits, Store::search_for_view);
    }

    // AuroraDefault search box & shelves (100% preserved).
    let box_id = search_input_id();
    let p = ui.painter().clone();
    let field = Rect::from_min_size(pos2(left, y), vec2(width.min(1100.0 * s), 80.0 * s));
    let hit = bp.focus.item(ui, box_id, field, ui.clip_rect(), Place::Page);
    let field_r = 40.0 * s;
    let field_bg = Color32::from_black_alpha(120);
    let field_stroke = f.t.accent.gamma_multiply(if bp.search_osk_open || hit.focused { 0.85 } else { 0.5 });
    p.rect_filled(field, paint::radius(field_r), field_bg);
    p.rect_stroke(field, paint::radius(field_r), egui::Stroke::new(2.0 * s, field_stroke), egui::StrokeKind::Inside);
    p.text(pos2(field.left() + 34.0 * s, field.center().y), Align2::LEFT_CENTER, icons::SEARCH, w::font(28.0 * s), f.t.text_dim);
    let inner = Rect::from_min_max(pos2(field.left() + 80.0 * s, field.top() + 12.0 * s), pos2(field.right() - 32.0 * s, field.bottom() - 12.0 * s));
    super::osk::paint_single_line_field(
        &p,
        inner,
        &bp.query,
        t!("Type a game's name"),
        w::font_semibold(30.0 * s),
        &f.t,
        f.now,
        bp.search_osk_open || hit.focused,
        bp.osk.caret,
        (bp.search_osk_open || hit.focused) && bp.osk.selected_all,
    );
    if hit.focused {
        bp.focus.ring_around(field, field_r);
    }
    y += 80.0 * s + 32.0 * s;
    if !bp.search_osk_open && ui.is_enabled() && (hit.activated || f.x) {
        bp.search_osk_open = true;
        bp.osk.reset_focus();
    }
    bp.preferred = Some(box_id);
    let browse_hits = ui.is_enabled() && !bp.search_osk_open;
    if bp.search_osk_open {
        bp.focus.current = Some(box_id);
    }
    let query = bp.query.trim().to_owned();
    if query.is_empty() {
        return y - top;
    }
    heading(ui, f, &mut y, t!("Library"));
    let local = global_library_hits(bp, ui, f, &query);
    if local.is_empty() {
        p.text(pos2(left, y), Align2::LEFT_TOP, t!("No matching games"), w::font(22.0 * s), f.t.text_dim);
        y += 50.0 * s;
    } else {
        let tiles = shelf_with_input(bp, ui, f, &mut y, "global-library-hits", local.len(),
            vec2(140.0 * s, 210.0 * s), browse_hits, |i| global_hit_id(false, local[i].0));
        for (i, r, hit) in tiles {
            let (id, title, _) = &local[i];
            capsule(bp, ui, f, r, &hit, i.min(10), *id, title, "", false);
            if hit.activated {
                bp.open(Page::Game(*id), f.now);
            }
        }
        y += 64.0 * s;
    }

    // A local hit is immediately actionable. Only an exact current submission
    // may consult the Store's query-keyed response slot.
    if bp.submitted != query {
        return y - top;
    }
    heading(ui, f, &mut y, t!("Store"));
    let Some(remote) = with_store(f.app, f.actions, |st, cx| st.search_for(cx, &query)) else {
        p.text(pos2(left, y), Align2::LEFT_TOP, t!("Store unavailable"), w::font(22.0 * s), f.t.text_dim);
        return y - top + 60.0 * s;
    };
    match remote {
        None => {
            for i in 0..4 {
                let r = Rect::from_min_size(pos2(left + i as f32 * 446.0 * s, y), vec2(420.0 * s, 196.0 * s));
                paint::skeleton(ui, &f.t, r, paint::radius(10.0 * s));
            }
            y += 196.0 * s;
        }
        Some(Err(e)) => {
            p.text(pos2(left, y), Align2::LEFT_TOP, i18n::tr_dyn(&e), w::font(22.0 * s), f.t.danger);
            y += 40.0 * s;
        }
        Some(Ok(items)) => {
            let ids: Vec<AppId> = items.iter().map(|i| i.app_id).collect();
            let shown: std::collections::HashMap<AppId, Option<bool>> = with_store(f.app, f.actions, |st, _| ids.iter().map(|id| (*id, st.shown(*id))).collect()).unwrap_or_default();
            let items = visible_search_rows(&items, |i| shown.get(&i.app_id).copied().flatten());
            // This includes a nonempty remote response with no visible titles.
            if items.is_empty() {
                p.text(pos2(left, y), Align2::LEFT_TOP, t!("No games found"), w::font(22.0 * s), f.t.text_dim);
                return y - top + 60.0 * s;
            }
            let tiles = shelf_with_input(bp, ui, f, &mut y, "global-store-hits", items.len(),
                vec2(420.0 * s, 196.0 * s), browse_hits, |i| global_hit_id(true, items[i].app_id));
            for (i, r, hit) in tiles {
                store_tile(bp, ui, f, r, &hit, i, items[i], shown.get(&items[i].app_id).copied().flatten(), false);
            }
            y += 90.0 * s;
        }
    }
    y - top + 20.0 * s
}

// ---------- Downloads ----------

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod download_queue;

fn cancel_transfer(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, verifying: bool) {
    if verifying {
        f.app.client.send(Command::CancelVerify { app_id: id });
        return;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    download_queue::review(bp, ui, f, id, false);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (bp, ui);
        f.app.client.send(Command::CancelDownload { app_id: id });
    }
}

fn with_downloads<R>(app: &mut SteamApp, actions: &mut Vec<Action>, f: impl FnOnce(&mut crate::builtin::downloads::Downloads, &mut extensions::Ctx) -> R) -> Option<R> {
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme, zoom: app.prefs.zoom, client: &app.client, actions };
    app.registry.with_ext::<crate::builtin::downloads::Downloads, R>("downloads", env, f)
}

/// Choose the default focus target for a queued download row.
/// Always selects a non-destructive action (Move Up / Move Down / Game details),
/// NEVER the destructive Remove button.
fn downloads_queue_default_focus(queue_len: usize, index: usize, id: AppId) -> Id {
    if index > 0 {
        Id::unique(("bp-q-up", id))
    } else if index + 1 < queue_len {
        Id::unique(("bp-q-down", id))
    } else {
        Id::unique(("bp-q-open", id))
    }
}

fn bp_download_totals(rows: &[model::DownloadStatus], online: bool) -> (u64, u64) {
    rows.iter().map(|d| crate::builtin::downloads::live_rates(d, online))
        .fold((0u64, 0u64), |(net, disk), (n, w)| (net.saturating_add(n), disk.saturating_add(w)))
}

fn download_minutes_left(d: &model::DownloadStatus, wire_bps: u64) -> Option<u64> {
    let left = d.download_total.saturating_sub(d.downloaded);
    (wire_bps > 0 && left > 0).then(|| left.div_ceil(wire_bps).div_ceil(60))
}

// The graph, both activity cards and the Hero use the same wire/disk policy.
// Only wire throughput gives a download ETA; local verification is not a transfer.
fn active_rate_text(app: &mut SteamApp, actions: &mut Vec<Action>, d: &model::DownloadStatus, online: bool) -> String {
    let (net, disk) = crate::builtin::downloads::live_rates(d, online);
    let rate = with_downloads(app, actions, |dl, _| dl.tv_rate(net))
        .unwrap_or_else(|| format!("{}/s", ui::bytes(net)));
    let disk = t!("disk {rate}", rate = format!("{}/s", ui::bytes(disk)));
    let mut text = format!("{} {rate}  ·  {disk}", t!("Network"));
    if let Some(minutes) = download_minutes_left(d, net) {
        text.push_str("  ·  ");
        text.push_str(&t!("{time} left", time = ui::playtime(minutes)));
    }
    text
}

// Determinate progress is a 200 ms linear width transition. Never tween a
// new job from zero, or replay a previous visit after a gap in visible frames.
#[derive(Clone, Copy)]
struct Re5Width {
    from: f32,
    to: f32,
    since: f64,
    frame: u64,
}

impl Re5Width {
    fn at(self, now: f64) -> f32 {
        let t = ((now - self.since) / 0.200).clamp(0.0, 1.0) as f32;
        if t >= 1.0 { self.to } else { self.from + (self.to - self.from) * t }
    }

    fn sample(previous: Option<Self>, target: f32, now: f64, frame: u64, motion: bool) -> (Self, f32) {
        let target = if target.is_finite() { target.clamp(0.0, 1.0) } else { 0.0 };
        let Some(mut cur) = previous.filter(|p| motion && now.is_finite() && now >= p.since
            && frame >= p.frame && frame - p.frame <= 1 && target >= p.to)
        else {
            return (Self { from: target, to: target, since: now, frame }, target);
        };
        let shown = cur.at(now);
        if target != cur.to { cur.from = shown; cur.to = target; cur.since = now; }
        cur.frame = frame;
        (cur, shown)
    }
}

fn re5_shown_width(ctx: &egui::Context, id: Id, target: f32, now: f64, frame: u64, motion: bool) -> f32 {
    if !motion {
        ctx.data_mut(|data| data.remove::<Re5Width>(id));
        return target;
    }
    let (next, shown) = ctx.data_mut(|data| {
        let sample = Re5Width::sample(data.get_temp::<Re5Width>(id), target, now, frame, motion);
        data.insert_temp(id, sample.0);
        sample
    });
    if motion && shown != next.to { ctx.request_repaint(); }
    shown
}

#[derive(Clone, Default)]
struct DownloadThroughputHistory {
    last_sample: f64,
    net_bps: Vec<f64>,
    disk_bps: Vec<f64>,
    peak_net_bps: f64,
    total_bytes: u64,
}

impl DownloadThroughputHistory {
    fn record(&mut self, now: f64, net_bps: f64, disk_bps: f64, total_bytes: u64) {
        self.total_bytes = self.total_bytes.max(total_bytes);
        if net_bps.is_finite() && net_bps > self.peak_net_bps {
            self.peak_net_bps = net_bps;
        }
        let clean = |v: f64| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        let (net, disk) = (clean(net_bps), clean(disk_bps));
        if self.net_bps.is_empty() || (now - self.last_sample) >= 0.5 {
            self.last_sample = now;
            let max_samples = super::steam_skin_views::DOWNLOADS_GRAPH_SAMPLES;
            if self.net_bps.len() >= max_samples {
                self.net_bps.remove(0);
            }
            if self.disk_bps.len() >= max_samples {
                self.disk_bps.remove(0);
            }
            self.net_bps.push(net);
            self.disk_bps.push(disk);
        } else {
            // Keep older buckets; the right-hand endpoint is always instantaneous.
            if let Some(last) = self.net_bps.last_mut() { *last = net; }
            if let Some(last) = self.disk_bps.last_mut() { *last = disk; }
        }
    }
}

const DOWNLOADS_INSET: f32 = 24.0;

// Keep the section heading and its first control together. If they cannot both
// fit, leave the ordinary page reveal in charge of keeping the button usable.
fn update_section_target(target: f32, heading_top: f32, button_bottom: f32, height: f32, s: f32) -> f32 {
    let inset = (4.0 * s).max(4.0);
    let min = (button_bottom + inset - height).max(0.0);
    let max = (heading_top - inset).max(0.0);
    if min <= max { target.clamp(min, max) } else { target }
}

fn reveal_first_update(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, page_top: f32, heading: Rect, button: Rect, id: Id,
) {
    let frame = ui.ctx().cumulative_frame_nr();
    let manual = bp.focus.by_pointer || f.stick_scroll != 0.0
        || (ui.input(|i| i.smooth_scroll_delta.y != 0.0) && ui.rect_contains_pointer(f.view));
    let enabled = ui.is_enabled();
    let key = ui.scope_id().with("downloads-heading-follow");
    let follow = ui.ctx().data_mut(|d| {
        let previous = d.get_temp::<(u64, Id, bool)>(key);
        let follow = enabled && !manual && (bp.focus.moved || previous.is_none_or(|(last, old, tracking)| {
            old != id || frame.saturating_sub(last) > 1 || tracking
        }));
        d.insert_temp(key, (frame, id, follow));
        follow
    });
    if follow {
        let sc = bp.scroller("page");
        sc.target = update_section_target(sc.target, heading.top() - page_top,
            button.bottom() - page_top, f.view.height(), f.s);
    }
}


const RE5_DOWNLOADS_GROUPS: [(&str, &str); 4] = [
    ("#Downloads_Section_Current", "Up Next"),
    ("#Downloads_Section_Scheduled", "Scheduled"),
    ("#Downloads_Section_NotQueued", "Unscheduled"),
    ("#Downloads_Section_Completed", "Completed"),
];

// The first four sections contain transfers. The final, unnumbered section is
// local automatic-update policy; it stays reachable even with no jobs.
fn re5_download_heading(index: usize, rows: &[Re5DownloadRow]) -> (String, Option<usize>) {
    let Some(&(token, fallback)) = RE5_DOWNLOADS_GROUPS.get(index) else {
        debug_assert_eq!(index, RE5_DOWNLOADS_GROUPS.len());
        return (t!("Automatic updates").to_owned(), None);
    };
    let count = if index == 2 { rows.iter().filter(|r| r.app.is_some()).count() } else { rows.len() };
    if index == 2 && count == 0 && !rows.is_empty() {
        // A persistence warning must not create a phantom unscheduled transfer.
        return (t!("Downloads on hold").to_owned(), None);
    }
    (i18n::steam_loc_or(token, fallback), Some(count))
}

fn re5_pending_row_icon(has_primary: bool) -> super::steam_skin_views::DownloadActionIcon {
    use super::steam_skin_views::DownloadActionIcon as Icon;
    // Another active transfer does not grant this pending row a primary action.
    if has_primary { Icon::DownloadTray } else { Icon::Inspect }
}

fn re5_download_is_active(d: &model::DownloadStatus) -> bool {
    use model::DownloadPhase::{Checking, Downloading, Finishing, Preparing};
    !d.paused && matches!(d.phase, Preparing | Checking | Downloading | Finishing)
}

fn re5_paused_transfer(d: &model::DownloadStatus) -> bool {
    use model::DownloadPhase::{Preparing, Checking, Downloading};
    d.paused && d.error.is_none() && matches!(d.phase, Preparing | Checking | Downloading)
}

// Project only the signed typed sample. Unknown totals stay absent (0 is the
// legacy display adapter's sentinel, never a measured zero-denominator).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn project_native_transfer(id: AppId, m: client::download::TransferReadback) -> Option<model::DownloadStatus> {
    use client::download::TransferActivity as Activity;
    use model::DownloadPhase as Phase;
    let phase = match m.phase {
        Activity::Preparing | Activity::Waiting | Activity::Offline => Phase::Preparing,
        Activity::Checking => Phase::Checking,
        Activity::Downloading | Activity::DiskWrite | Activity::DiskReuse | Activity::Paused(_) => Phase::Downloading,
        Activity::Finishing => Phase::Finishing,
        Activity::LocalVerify => Phase::Verifying,
        Activity::Failed | Activity::Queued => return None,
    };
    Some(model::DownloadStatus { app_id:id, phase,
        paused: matches!(m.phase, Activity::Paused(_)),
        downloaded: m.network.done, download_total: m.network.total.unwrap_or(0),
        disk_done: m.disk.done, disk_total: m.disk.total.unwrap_or(0),
        speed:m.network_bps, disk_speed:m.disk_bps, reused:m.reused_bytes, ..Default::default() })
}

#[derive(Clone, Copy, Debug)]
enum Re5DownloadWorker {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    Reported(Option<AppId>),
    #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    Untracked,
}

#[derive(Clone, Copy, Debug)]
enum Re5DownloadTop<'a> {
    Empty,
    Transfer(&'a model::DownloadStatus),
    Pending(AppId),
    Transition,
}

impl<'a> Re5DownloadTop<'a> {
    fn transfer(self) -> Option<&'a model::DownloadStatus> {
        if let Self::Transfer(d) = self { Some(d) } else { None }
    }

    fn app_id(self) -> Option<AppId> {
        match self {
            Self::Transfer(d) => Some(d.app_id),
            Self::Pending(id) => Some(id),
            _ => None,
        }
    }

    fn can_observe(self) -> bool {
        // The current anonymous schema has no queued-top field. Omitting it is
        // safer than emitting active=true or a false all-zero idle report.
        matches!(self, Self::Empty | Self::Transfer(_))
    }
}

// The session publishes pending IDs *after* popping its single worker.
// A reported worker wins; on surfaces without a lease, never choose one
// candidate merely because its AppID sorts first. A pure pending head can
// occupy the top without becoming a transfer or acquiring worker controls.
fn re5_download_top<'a>(
    transfers: &'a [model::DownloadStatus], pending: &[AppId], worker: Re5DownloadWorker,
    can_control: impl Fn(&model::DownloadStatus) -> bool,
) -> Re5DownloadTop<'a> {
    let queued_top = pending.first().copied().map_or(Re5DownloadTop::Empty, Re5DownloadTop::Pending);
    let candidate = |d: &model::DownloadStatus| {
        d.error.is_none() && (re5_download_is_active(d) || (re5_paused_transfer(d) && can_control(d)))
    };
    let unique = |wanted: &dyn Fn(&model::DownloadStatus) -> bool| {
        let mut selected = transfers.iter().filter(|d| candidate(d) && wanted(d));
        let first = selected.next()?;
        Some(if selected.next().is_none() {
            Re5DownloadTop::Transfer(first)
        } else {
            Re5DownloadTop::Transition
        })
    };
    match worker {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Re5DownloadWorker::Reported(Some(id)) => unique(&|d| d.app_id == id)
            .unwrap_or(Re5DownloadTop::Transition),
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Re5DownloadWorker::Reported(None) => {
            if transfers.iter().any(|d| !pending.contains(&d.app_id)
                && (re5_download_is_active(d) || re5_paused_transfer(d)))
            {
                Re5DownloadTop::Transition
            } else {
                queued_top
            }
        }
        #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
        Re5DownloadWorker::Untracked => unique(&|d| !pending.contains(&d.app_id))
            .or_else(|| pending.first().and_then(|head| unique(&|d| d.app_id == *head)))
            .unwrap_or(queued_top),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Re5DownloadAction {
    Details(AppId),
    Manage(AppId),
    Pause(AppId),
    Resume(AppId),
    Move(usize, usize),
    Stop(AppId, bool, bool), // App, queued, verification.
    Update(usize),
    UpdateAll,
    ClearCompleted,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Held(u64, client::download::held::Action),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    RetrySave,
}

#[derive(Clone, Debug, PartialEq)]
enum Re5DownloadRightStatus {
    None,
    Text { text: String, error: bool },
    PausedBar { label: String, percent: u8 },
}

struct Re5DownloadRow {
    key: Id,
    app: Option<AppId>,
    title: String,
    meta: String,
    right_status: Re5DownloadRightStatus,
    icon: super::steam_skin_views::DownloadActionIcon,
    primary: Option<(Re5DownloadAction, String)>,
    options: Vec<(Re5DownloadAction, String)>,
    steam_os_compatible: bool,
    // Storage review metadata is never painted into the queue row.
    detail: Option<String>,
}

// The QA snapshot represents the exact full rendered model, not what happens
// to fit within the scroller or own focus. It holds no app or error identity.
#[derive(Debug, Default, PartialEq, Eq)]
struct Re5DownloadsObservation {
    active: bool,
    upcoming: usize,
    scheduled: usize,
    unscheduled: usize,
    completed: usize,
    skip_policies: usize,
    has_warning: bool,
    paused: bool,
}

fn re5_downloads_observable(browse: bool, options_open: bool, command_queued: bool) -> bool {
    // A newly opened menu, a just-dismissed menu or an in-flight UI action
    // must not attest a clean Downloads frame.
    browse && !options_open && !command_queued
}

fn re5_downloads_observation(
    hero: Option<&model::DownloadStatus>, groups: &[Vec<Re5DownloadRow>; 5],
) -> Re5DownloadsObservation {
    Re5DownloadsObservation {
        // The same selected top transfer drives the active/idle painter.
        // A resumable paused top transfer is active AND paused, never idle.
        active: hero.is_some(),
        upcoming: groups[0].len(),
        scheduled: groups[1].len(),
        // Match the numbered heading: a persistence warning is not a job.
        unscheduled: groups[2].iter().filter(|row| row.app.is_some()).count(),
        completed: groups[3].len(),
        skip_policies: groups[4].len(),
        has_warning: groups[2].iter().any(|row| row.app.is_none()),
        paused: hero.is_some_and(|d| d.paused),
    }
}

impl Re5DownloadRow {
    fn new(key: Id, app: Option<AppId>, title: String, meta: String) -> Self {
        Self {
            key,
            app,
            title,
            meta,
            right_status: Re5DownloadRightStatus::None,
            icon: super::steam_skin_views::DownloadActionIcon::DownloadTray,
            primary: None,
            options: Vec::new(),
            steam_os_compatible: false,
            detail: None,
        }
    }

    fn option(&mut self, action: Re5DownloadAction, label: &str) {
        self.options.push((action, label.to_owned()));
    }
}

#[derive(Clone, Copy)]
struct Re5DownloadMenu {
    target: Id,
    opened: u64,
    last_seen: u64,
}

/// The renderer publishes only this frame's real row/control, scoped to its owner.
#[derive(Clone, Default)]
pub(super) struct DownloadFooter {
    pub(super) primary: Option<String>,
    pub(super) options: bool,
    pub(super) menu: bool,
    pub(super) remote_clients: Option<usize>,
}

pub(super) fn download_footer(ui: &Ui, owner: model::SteamId, focus: Option<Id>) -> DownloadFooter {
    let key = Id::unique(("bp-download-footer", owner));
    ui.data(|d| d.get_temp::<(u64, Option<Id>, DownloadFooter)>(key))
        .filter(|(frame, id, _)| *frame == ui.ctx().cumulative_frame_nr() && *id == focus)
        .map(|(_, _, footer)| footer).unwrap_or_default()
}

pub(super) fn close_download_options_on_back(bp: &mut BigPicture, ctx: &egui::Context, owner: model::SteamId) -> bool {
    if !bp.is_steam_skin() || bp.in_game() || bp.page() != Page::Tab(Tab::Downloads) { return false; }
    let key = Id::unique(("bp-re5-download-options", owner, false));
    let frame = ctx.cumulative_frame_nr();
    let Some(menu) = ctx.data_mut(|d| {
        let open = d.get_temp::<Re5DownloadMenu>(key);
        d.remove::<Re5DownloadMenu>(key);
        d.remove::<Re5DownloadReview>(re5_download_review_key(false));
        open
    }).filter(|menu| frame.saturating_sub(menu.last_seen) <= 1) else { return false };
    bp.focus.current = Some(menu.target);
    bp.focus.by_pointer = false;
    true
}

#[derive(Clone, Copy)]
struct Re5DownloadRowLayout {
    row: Rect,
    art: Rect,
    text: Rect,
    date: Rect,
    action: Rect,
}

/// Reference DOM: row x=12, art x=24, title x=184, date x=1052.5,
/// action right=1329.5 on the 1353.5 CSS canvas. Clip columns rather
/// than overlapping when the viewport shrinks or accessibility scales up.
fn re5_download_row_layout(left: f32, width: f32, y: f32, s: f32) -> Re5DownloadRowLayout {
    let x_pad = (12.0 * s).min(width * 0.08);
    let row = Rect::from_min_size(pos2(left + x_pad, y), vec2((width - 2.0 * x_pad).max(0.0), 83.0 * s));
    let art_w = (136.0 * s).min(row.width() * 0.28);
    let art_h = art_w * (63.5 / 136.0);
    let art = Rect::from_center_size(pos2(row.left() + x_pad + 0.5 * art_w, row.center().y - 0.25 * s), vec2(art_w, art_h));
    let button = (36.0 * s).min(row.width() * 0.20);
    let action = Rect::from_center_size(pos2(row.right() - x_pad - button * 0.5, row.center().y), vec2(button, button));
    let text_left = art.right() + (24.0 * s).min((action.left() - art.right()).max(0.0) * 0.22);
    let date_right = (action.left() - 24.0 * s).max(text_left);
    let date_w = (217.0 * s).min((date_right - text_left) * 0.35);
    let date = Rect::from_min_size(pos2(date_right - date_w, row.top()), vec2(date_w, row.height()));
    let text = Rect::from_min_max(pos2(text_left, row.top()), pos2((date.left() - 16.0 * s).max(text_left), row.bottom()));
    Re5DownloadRowLayout { row, art, text, date, action }
}

fn re5_download_title(f: &Frame, id: AppId) -> String {
    f.app.state.app_name(id)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| f.app.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.as_str()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| t!("Unknown game"))
        .to_owned()
}

fn re5_download_completion_time(games: &[model::InstalledGame], d: &model::DownloadStatus) -> Option<u64> {
    // The client event doesn't timestamp completion. Only an exact installed
    // copy with download bytes and a successful response can show its real
    // manifest's LastUpdated; never make up a schedule or rate-derived date.
    if d.phase != model::DownloadPhase::Done || d.error.is_some() || d.downloaded == 0 {
        return None;
    }
    let dir = d.install_dir.as_ref()?;
    let mut matching = games.iter().filter(|g| g.app_id == d.app_id && &g.install_dir == dir
        && g.state == model::InstallState::Installed && g.last_update_bytes == Some(d.downloaded));
    let first = matching.next()?;
    if matching.next().is_some() { return None; }
    first.last_updated.filter(|t| *t > 0)
}

fn re5_download_commands_ready(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    ui.is_enabled() && ui.ctx().current_pass_index() == 0 && !bp.focus.moved
        && !f.app.demo && !f.app.exiting && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
        && super::handoff::focused(ui.ctx())
}

// State has no remote-download target list or validated target-switch action.
// Unsupported is not a network observation of zero devices.
const DOWNLOADS_REMOTE_TARGETS: Option<usize> = None;

pub(super) fn re5_download_remote_management(remote_clients: Option<usize>) -> bool {
    remote_clients.is_some_and(super::steam_skin_views::show_remote_client_management)
}

#[cfg(test)]
fn re5_download_pill_rect(origin: egui::Pos2, pill_width: f32, s: f32) -> Rect {
    use super::steam_skin_views as ssv;
    Rect::from_min_size(
        origin + vec2(ssv::DOWNLOADS_MANAGE_PILL_X_CSS * s, ssv::DOWNLOADS_MANAGE_PILL_Y_CSS * s),
        vec2(pill_width, ssv::DOWNLOADS_MANAGE_PILL_H_CSS * s),
    )
}

fn re5_download_first_section_y(origin_y: f32, s: f32) -> f32 {
    use super::steam_skin_views as ssv;
    origin_y + (ssv::DOWNLOADS_BANNER_HEIGHT_CSS + ssv::DOWNLOADS_SECTION_GAP_CSS) * s
}

fn downloads_focus_item(
    focus: &mut super::focus::Focus, ui: &Ui, id: Id, rect: Rect, clip: Rect, label: &str,
) -> Hit {
    super::qa_state::record_focus_label(id, rect, label);
    focus.item(ui, id, rect, clip, Place::Page)
}

// Reading-order vertical navigation across visible Downloads items (`TopSection` active item,
// optional remote-client pill when `remote_clients > 0`, optional `#Downloads_RemoveAll`, and queue rows).
fn downloads_vertical_target(
    order: &[Id], source: Option<Id>, dir: Option<super::focus::Dir>,
) -> Option<Id> {
    use super::focus::Dir;
    let source = source?;
    let i = order.iter().position(|id| *id == source)?;
    match dir? {
        Dir::Down => order.get(i + 1).copied(),
        Dir::Up => i.checked_sub(1).and_then(|i| order.get(i)).copied(),
        _ => None,
    }
}

fn re5_download_row_opens_options(row: &Re5DownloadRow, activate: bool, options: bool) -> bool {
    !row.options.is_empty() && (options || (activate && row.primary.is_none()))
}

/// Paint centered clipped fallback title ONLY when `state == ImageState::Missing`.
/// Use Steam's current artwork locale and high-density, same-slot candidate
/// URL (including the modern/classic header fallback and decoder shape check).
/// Never substitute the portrait or an unvalidated legacy header URL.
fn re5_download_header_url(id: AppId) -> String {
    let lang = client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name());
    art::header_for_locale(id, lang, true)
}

/// Never paint duplicate white title text while artwork is loading or ready.
fn paint_re5_download_art_with_state(
    ui: &Ui,
    rect: Rect,
    title: &str,
    s: f32,
    paint_cover: impl FnOnce() -> w::ImageState,
) {
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, egui::CornerRadius::ZERO, Color32::from_rgb(14, 20, 27));
    // Only the exact draw's status can authorize the missing-title fallback.
    // The per-URL global history may have been updated by another viewport or size.
    let result = paint_cover();
    let title = title.trim();
    if result == w::ImageState::Missing && rect.is_positive() && !title.is_empty() {
        let ink = Color32::WHITE;
        let inset = (8.0 * s).min(rect.width() * 0.15);
        let v_inset = (4.0 * s).min(rect.height() * 0.15);
        let inner = rect.shrink2(vec2(inset, v_inset));
        if !inner.is_positive() {
            return;
        }
        let mut job = egui::text::LayoutJob::simple(
            title.to_owned(), w::font_semibold(13.0 * s), ink,
            inner.width().max(1.0),
        );
        job.halign = egui::Align::Center;
        job.wrap.max_rows = 2;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        let galley = p.layout_job(job);
        paint::line_galley(&p, inner.center(), Align2::CENTER_CENTER, title, galley, ink);
    }
}

/// Download row's compact header uses a single sized texture request and
/// distinguishes an asynchronous candidate chain from terminal absence.
fn paint_re5_download_header(ui: &Ui, rect: Rect, title: &str, s: f32, id: AppId) {
    let url = re5_download_header_url(id);
    paint_re5_download_art_with_state(ui, rect, title, s, || {
        w::paint_cover_state(ui, rect, &url, egui::CornerRadius::ZERO)
    });
}

/// Pure byte size / byte progress left-column subtitle (`NameSection.Left`).
/// Zero invented prefixes (`"有可用更新。 · "`, `"待处理的下载"`, `"缓存版本与已安装版本不同"`).
fn re5_download_pure_bytes_subtitle(done: u64, total: u64) -> String {
    if total > 0 && done > 0 {
        let clamped = done.min(total);
        i18n::steam_loc_args(
            "#Downloads_DownloadedBytesInProgress",
            "%1$s / %2$s downloaded",
            &[&ui::bytes(clamped), &ui::bytes(total)],
        )
    } else if total > 0 {
        ui::bytes(total)
    } else if done > 0 {
        ui::bytes(done)
    } else {
        String::new()
    }
}

fn re5_download_update_bytes_subtitle(size: u64) -> String {
    if size > 0 { ui::bytes(size) } else { String::new() }
}

/// Map `DownloadStatus` onto official `sp.js:14031000` `ActiveItemProgressBar` Network + Disk bars.
fn re5_download_preallocating(d: &model::DownloadStatus) -> bool {
    d.phase == model::DownloadPhase::Preparing && !d.paused && d.error.is_none()
}

fn re5_paused_head_percent(d: &model::DownloadStatus) -> Option<u8> {
    (re5_paused_transfer(d) && d.shown().1 != 0)
        .then(|| (d.fraction() * 100.0).round().clamp(0.0, 100.0) as u8)
}

fn re5_download_active_bars(
    d: &model::DownloadStatus,
) -> (
    Option<super::steam_skin_views::ActiveNetBarData>,
    Option<super::steam_skin_views::ActiveDiskBarData>,
    Option<String>,
) {
    use model::DownloadPhase::*;
    use super::steam_skin_views::{ActiveDiskBarData, ActiveNetBarData};

    if re5_paused_transfer(d) {
        return (None, None, Some(i18n::steam_loc_or("#Downloads_State_Paused", "Paused")));
    }
    let net_bar = if d.download_total > 0 && matches!(d.phase, Preparing | Checking | Downloading | Finishing) {
        let clamped = d.downloaded.min(d.download_total);
        let complete = clamped >= d.download_total;
        let label = if d.paused {
            i18n::steam_loc_or("#Downloads_State_Paused", "Paused")
        } else if complete {
            i18n::steam_loc_or("#Downloads_DetailedState_Downloading_Complete", "Downloading complete")
        } else if d.phase == Preparing {
            i18n::steam_loc_or("#Downloads_DetailedState_Starting", "Starting Download")
        } else {
            i18n::steam_loc_or("#Downloads_DetailedState_Downloading", "Downloading data")
        };
        let bytes_text = i18n::steam_loc_args(
            "#Downloads_DownloadedBytesInProgress_Short",
            "%1$s / %2$s",
            &[&ui::bytes(clamped), &ui::bytes(d.download_total)],
        );
        let fraction = (clamped as f32 / d.download_total as f32).clamp(0.0, 1.0);
        Some(ActiveNetBarData { label, bytes_text, fraction })
    } else {
        None
    };

    let preallocating = re5_download_preallocating(d);
    let disk_active = preallocating || (d.disk_total > 0
        && (matches!(d.phase, Checking | Verifying | Finishing)
            || (d.phase == Downloading && (d.disk_done > 0 || d.disk_speed > 0))));
    let disk_bar = if disk_active {
        let clamped = d.disk_done.min(d.disk_total);
        let fraction = if d.disk_total > 0 { (clamped as f32 / d.disk_total as f32).clamp(0.0, 1.0) } else { 0.0 };
        let percent = (fraction * 100.0).round().clamp(0.0, 100.0) as u8;
        let label = match d.phase {
            _ if d.paused => i18n::steam_loc_or("#Downloads_State_Paused", "Paused"),
            Checking => i18n::steam_loc_or("#Downloads_DetailedState_Validating", "Validating files"),
            Verifying => i18n::steam_loc_or("#Downloads_DetailedState_Verifying", "Verifying files"),
            Finishing => i18n::steam_loc_or("#Downloads_DetailedState_Finalizing", "Finalizing"),
            Preparing => i18n::steam_loc_or("#Downloads_DetailedState_Preallocating", "Reserving Space"),
            _ => i18n::steam_loc_or("#Downloads_DetailedState_Installing", "Installing files"),
        };
        Some(ActiveDiskBarData { label, percent, fraction, indeterminate: preallocating })
    } else {
        None
    };

    let fallback_status = if net_bar.is_none() && disk_bar.is_none() {
        Some(match d.phase {
            _ if d.paused => i18n::steam_loc_or("#Downloads_State_Paused", "Paused"),
            Preparing => i18n::steam_loc_or("#Downloads_DetailedState_Starting", "Starting Download"),
            Checking => i18n::steam_loc_or("#Downloads_DetailedState_Validating", "Validating files"),
            Verifying => i18n::steam_loc_or("#Downloads_DetailedState_Verifying", "Verifying files"),
            Finishing => i18n::steam_loc_or("#Downloads_DetailedState_Finalizing", "Finalizing"),
            _ => i18n::steam_loc_or("#Downloads_DetailedState_Downloading", "Downloading data"),
        })
    } else {
        None
    };

    (net_bar, disk_bar, fallback_status)
}

/// Compute `scale(zoom)` cover-cropped UVs centered in `[0, 1]^2` (`sp.css` `.BasicUI .HeaderImage { transform: scale(1.8) }`).
fn scaled_cover_uv(rect: Rect, tex_size: Vec2, zoom: f32) -> Option<Rect> {
    if !rect.is_positive() || tex_size.x <= 0.0 || tex_size.y <= 0.0 || !zoom.is_finite() || zoom <= 0.0 {
        return None;
    }
    let ta = tex_size.x / tex_size.y;
    let ra = rect.width() / rect.height();
    let (base_w, base_h) = if ta > ra { (ra / ta, 1.0) } else { (1.0, ta / ra) };
    let z = zoom.max(1.0);
    let half_w = (base_w / z) * 0.5;
    let half_h = (base_h / z) * 0.5;
    let uv = Rect::from_min_max(
        pos2((0.5 - half_w).clamp(0.0, 1.0), (0.5 - half_h).clamp(0.0, 1.0)),
        pos2((0.5 + half_w).clamp(0.0, 1.0), (0.5 + half_h).clamp(0.0, 1.0)),
    );
    uv.is_positive().then_some(uv)
}

/// Paint active app `HeroAndLogo` inside the left `55%` of `TopSection` (`sp.js` `v` in `mod 29558`).
fn paint_re5_active_hero_and_logo(
    ui: &mut Ui,
    f: &Frame,
    layout: &super::steam_skin_views::ActiveTopSectionLayout,
    id: AppId,
    title: &str,
    has_remote_pill: bool,
    s: f32,
) {
    use super::steam_skin_views as ssv;
    let left_rect = layout.left_rect;
    if !left_rect.is_positive() {
        return;
    }
    let clip = left_rect.intersect(ui.clip_rect());
    let left_ui = super::menu::clipped_child(ui, left_rect, clip);
    let p = left_ui.painter().clone();
    p.rect_filled(left_rect, egui::CornerRadius::ZERO, ssv::STEAM_BG_DEEP);

    // 1. Active app `library_hero` (`scale(1.8)` cover crop + `#0056d6` gradient + right-fade mask).
    //    Fallback when hero unavailable: `header.jpg` (`330 CSS` + right-fade `198..330 CSS`).
    let hero_url = crate::builtin::library::game_art_hero(id);
    let (hero_status, hero_texture) = w::cover_texture_first_for_size(&left_ui, left_rect.size(), &[hero_url.as_str()]);
    if let Some(tex) = hero_texture {
        if let Some(uv) = scaled_cover_uv(left_rect, tex.size, 1.8) {
            egui::Image::from_texture(tex).uv(uv).paint_at(&left_ui, left_rect);
        }
        ssv::paint_downloads_hero_overlay_and_fade(&p, left_rect, 0.40, 1.0);
    } else if hero_status == w::CoverStatus::Missing {
        let header_url = re5_download_header_url(id);
        let hdr_w = (330.0 * s).min(left_rect.width());
        let hdr_rect = Rect::from_min_size(left_rect.min, vec2(hdr_w, left_rect.height()));
        if w::paint_cover(&left_ui, hdr_rect, &header_url, egui::CornerRadius::ZERO) {
            ssv::paint_downloads_hero_overlay_and_fade(&p, hdr_rect, 198.0 / 330.0, 1.0);
        }
    }

    // 2. Transparent `library_logo` (`left: 20 CSS, max-w: 530 CSS`, dark shadow);
    //    fallback bottom-left `NameContainer` (`20×20` icon with `1px #000` border + title).
    let logo_url = crate::builtin::library::game_art_logo(id);
    let logo_slot = layout.logo_rect;
    let painted_logo = if let Some(logo) = w::load_contained_texture(&left_ui, &logo_url, logo_slot.size()) {
        if logo.size.x > 0.0 && logo.size.y > 0.0 && logo_slot.is_positive() {
            let fit = (logo_slot.width() / logo.size.x).min(logo_slot.height() / logo.size.y);
            let draw_sz = logo.size * fit;
            let draw_rect = Rect::from_min_size(
                pos2(logo_slot.left(), logo_slot.center().y - draw_sz.y * 0.5),
                draw_sz,
            );
            // Dark `LogoShadow` (`blur(4px)` approximation with soft black offset taps).
            let shadow_tint = Color32::from_rgba_unmultiplied(0, 0, 0, 72);
            for (dx, dy) in [(-2.0, 3.0), (2.0, 3.0), (0.0, 5.0), (0.0, 2.0)] {
                let sr = draw_rect.translate(vec2(dx * s, dy * s));
                egui::Image::from_texture(logo).tint(shadow_tint).paint_at(&left_ui, sr);
            }
            egui::Image::from_texture(logo).paint_at(&left_ui, draw_rect);
            true
        } else {
            false
        }
    } else {
        false
    };

    if !painted_logo && w::image_state(&left_ui, &logo_url) == w::ImageState::Missing && !title.is_empty() {
        let bottom_pad = if has_remote_pill { 44.0 * s } else { 20.0 * s };
        let icon_sz = 20.0 * s;
        let name_x = left_rect.left() + 20.0 * s;
        let icon_rect = Rect::from_min_size(
            pos2(name_x, (left_rect.bottom() - bottom_pad - icon_sz).max(left_rect.top() + 44.0 * s)),
            vec2(icon_sz, icon_sz),
        );
        p.rect_filled(icon_rect, egui::CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
        if let Some(icon_hash) = f.app.state.apps.as_ref()
            .and_then(|apps| apps.get(&id))
            .and_then(|app| app.icon.as_deref())
            .filter(|h| !h.is_empty())
        {
            let _ = w::paint_cover(&left_ui, icon_rect, &art::icon(id, icon_hash), egui::CornerRadius::ZERO);
        }
        p.rect_stroke(icon_rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.0, Color32::BLACK), egui::StrokeKind::Inside);
        let text_x = icon_rect.right() + 8.0 * s;
        let text_w = (left_rect.right() - text_x - 16.0 * s).max(1.0);
        paint::line(&p, pos2(text_x + 1.0 * s, icon_rect.center().y + 1.0 * s), Align2::LEFT_CENTER,
            title, w::font_bold(18.0 * s), Color32::from_black_alpha(180), text_w);
        paint::line(&p, pos2(text_x, icon_rect.center().y), Align2::LEFT_CENTER,
            title, w::font_bold(18.0 * s), Color32::WHITE, text_w);
    }
}

fn re5_download_row(
    bp: &mut BigPicture, ui: &Ui, layout: Re5DownloadRowLayout,
    row: &Re5DownloadRow, s: f32, browse: bool, request_options: bool,
) -> (bool, bool) {
    use super::steam_skin_views as ssv;
    let hit = browse.then(|| downloads_focus_item(&mut bp.focus, ui, row.key, layout.row, ui.clip_rect(), &row.title));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    let activated = hit.as_ref().is_some_and(|h| h.activated) && !bp.focus.moved;
    let right_clicked = hit.as_ref().and_then(|h| h.response.as_ref()).is_some_and(egui::Response::secondary_clicked);
    let opts_pressed = browse && request_options;
    if let Some(tooltip) = row.primary.as_ref().map(|(_, label)| label.as_str()) {
        if let Some(response) = hit.and_then(|h| h.response) { response.on_hover_text(tooltip); }
    }
    let p = ui.painter();
    if layout.row.intersects(ui.clip_rect()) {
        if focused {
            bp.focus.hide_ring();
            // Official `sp.css:1831173` solid `#3D4450` (`r = 2px`) focused row fill.
            p.rect_filled(layout.row, paint::radius(2.0 * s), ssv::DOWNLOADS_FOCUS_ROW_BG);
        }
        if let Some(id) = row.app {
            paint_re5_download_header(ui, layout.art, &row.title, s, id);
        }
        if row.steam_os_compatible {
            ssv::paint_downloads_compatible_badge(p, layout.art, s);
        }
        let muted = Color32::from_rgb(139, 146, 154);
        paint::line(p, pos2(layout.text.left(), layout.row.top() + 30.0 * s), Align2::LEFT_CENTER,
            &row.title, w::font(18.0 * s), Color32::WHITE, layout.text.width());
        if !row.meta.is_empty() {
            paint::line(p, pos2(layout.text.left(), layout.row.top() + 52.0 * s), Align2::LEFT_CENTER,
                &row.meta, w::font_bold(11.0 * s), muted, layout.text.width());
        }
        match &row.right_status {
            Re5DownloadRightStatus::None => {}
            Re5DownloadRightStatus::Text { text, error } if !text.is_empty() => {
                let ink = if *error { Color32::from_rgb(0xe9, 0x6b, 0x6b) } else { muted };
                paint::line(p, pos2(layout.date.right(), layout.date.center().y), Align2::RIGHT_CENTER,
                    text, w::font_bold(12.0 * s), ink, layout.date.width());
            }
            Re5DownloadRightStatus::Text { .. } => {}
            Re5DownloadRightStatus::PausedBar { label, percent } => {
                ssv::paint_downloads_paused_mini_bar(p, layout.date, label, *percent, focused, s);
            }
        }
        if layout.action.is_positive() {
            let (fill, ink) = if focused { (Color32::WHITE, Color32::from_rgb(14, 20, 27)) }
                else { (ssv::DOWNLOADS_FOCUS_ROW_BG, Color32::WHITE) };
            p.rect_filled(layout.action, paint::radius(2.0 * s), fill);
            let icon_inset = (layout.action.width() * (8.0 / 36.0)).max(2.0);
            ssv::paint_download_action_icon(p, layout.action.shrink(icon_inset), row.icon, ink);
        }
    }
    (activated, browse && !bp.focus.moved && (right_clicked || (focused && opts_pressed)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Re5DownloadMenuOutcome {
    Open,
    Advance,
    Close,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn re5_held_row_key(owner: model::SteamId, visit_id: u64, row_id: u64) -> Id {
    Id::unique(("bp-re5-dl-held", owner, visit_id, row_id))
}

fn re5_download_menu_is_back_action(action: Option<Re5DownloadAction>) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        matches!(action, Some(Re5DownloadAction::Held(_, client::download::held::Action::Back)))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = action;
        false
    }
}

fn re5_download_menu_has_explicit_back(row: &Re5DownloadRow) -> bool {
    row.options.iter().any(|(act, _)| re5_download_menu_is_back_action(Some(*act)))
}

fn re5_download_menu_stays_open(action: Option<Re5DownloadAction>) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use client::download::held::Action;
        matches!(
            action,
            Some(Re5DownloadAction::Held(_, Action::Review | Action::AskRemove | Action::AskEnable))
        )
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = action;
        false
    }
}

// One review is retained per rendered Downloads surface. Stable held row keys
// include owner/visit; a reopen, ticket/action change, text change or reflow
// starts at page 1 instead of inheriting a previous confirmation.
#[derive(Clone)]
struct Re5DownloadReview {
    target: Id,
    opened: u64,
    text: String,
    actions: Vec<Re5DownloadAction>,
    layout: (f32, f32, f32, u64),
    page: usize,
    shown_frame: Option<u64>,
    swipe: f32,
}

fn re5_download_review_key(in_game: bool) -> Id {
    Id::unique(("bp-re5-download-review", in_game))
}

impl Re5DownloadReview {
    fn current(
        prior: Option<Self>, menu: Re5DownloadMenu, text: &str, row: &Re5DownloadRow,
        layout: (f32, f32, f32, u64),
    ) -> Self {
        prior.filter(|p| {
            p.target == menu.target && p.opened == menu.opened && p.text == text
                && p.layout == layout
                && p.actions.iter().copied().eq(row.options.iter().map(|(action, _)| *action))
        }).unwrap_or_else(|| Self {
            target: menu.target,
            opened: menu.opened,
            text: text.to_owned(),
            actions: row.options.iter().map(|(action, _)| *action).collect(),
            layout,
            page: 0,
            shown_frame: None,
            swipe: 0.0,
        })
    }

    fn change_page(&mut self, direction: isize, pages: usize) {
        let next = self.page.saturating_add_signed(direction).min(pages.saturating_sub(1));
        if next != self.page {
            self.page = next;
            self.shown_frame = None;
        }
    }

    fn ready(&self, pages: usize, frame: u64) -> bool {
        self.page + 1 == pages && self.shown_frame.is_some_and(|shown| shown < frame)
    }
}

// Page offsets advance only at wrapped line boundaries. An impossibly small
// viewport may still be dismissed, but cannot attest that a full line was read.
fn re5_review_page_offsets(lines: impl IntoIterator<Item = (f32, f32)>, height: f32) -> Vec<f32> {
    let mut pages = vec![0.0];
    for (top, bottom) in lines {
        if !height.is_finite() || bottom - top > height + 0.01 {
            return Vec::new();
        }
        if bottom - pages[pages.len() - 1] > height + 0.01 {
            pages.push(top);
        }
    }
    pages
}

fn re5_download_menu_entries<'a>(
    row: &'a Re5DownloadRow,
    has_explicit_back: bool,
) -> Vec<(Option<Re5DownloadAction>, &'a str)> {
    let mut items = Vec::with_capacity(row.options.len() + usize::from(!has_explicit_back));
    if !has_explicit_back {
        items.push((None, t!("Back")));
    }
    items.extend(row.options.iter().map(|(act, label)| (Some(*act), label.as_str())));
    items
}

fn re5_download_menu_transition(
    row_key: Id,
    mut open: Re5DownloadMenu,
    frame: u64,
    outcome: Re5DownloadMenuOutcome,
    action: Option<Re5DownloadAction>,
) -> (Option<Re5DownloadMenu>, Option<Id>, Option<Re5DownloadAction>) {
    match outcome {
        Re5DownloadMenuOutcome::Close => (None, Some(row_key), action),
        Re5DownloadMenuOutcome::Advance => {
            open.opened = frame;
            open.last_seen = frame;
            (Some(open), Some(row_key.with(("options", 0usize, frame))), action)
        }
        Re5DownloadMenuOutcome::Open => {
            open.last_seen = frame;
            (Some(open), None, None)
        }
    }
}

// A visible modal owns the vertical delta on this pass, but only this
// frame's unconsumed wheel movement can turn a page. Do not re-use egui's
// smooth tail as a fresh gesture or consume its horizontal component.
fn take_re5_download_review_wheel_y(input: &mut egui::InputState, options: egui::InputOptions) -> f32 {
    input.smooth_scroll_delta.y = 0.0;
    let viewport_height = input.viewport_rect().height();
    let mut total = 0.0;
    input.events.retain_mut(|event| {
        let egui::Event::MouseWheel {
            unit, delta, phase: egui::TouchPhase::Move, source, modifiers,
        } = event else {
            return true;
        };
        if *source == egui::MouseWheelSource::Momentum || modifiers.matches_any(options.zoom_modifier) {
            return true;
        }
        let horizontal = modifiers.matches_any(options.horizontal_scroll_modifier);
        let vertical = modifiers.matches_any(options.vertical_scroll_modifier);
        if horizontal && !vertical {
            return true;
        }
        let y = if vertical && !horizontal {
            let d = std::mem::take(delta);
            d.x + d.y
        } else {
            std::mem::take(&mut delta.y)
        };
        let points = y * match *unit {
            egui::MouseWheelUnit::Point => 1.0,
            egui::MouseWheelUnit::Line => options.line_scroll_speed,
            egui::MouseWheelUnit::Page => viewport_height,
        };
        if points.is_finite() {
            total += points;
        }
        *delta != egui::Vec2::ZERO || y == 0.0
    });
    if total.is_finite() { total } else { 0.0 }
}

#[allow(clippy::too_many_arguments)]
fn re5_download_menu_ui(
    bp: &mut BigPicture,
    ui: &Ui,
    menu_key: bool,
    s: f32,
    row: &Re5DownloadRow,
    menu: Re5DownloadMenu,
    has_explicit_back: bool,
    is_back_action: impl Fn(Option<Re5DownloadAction>) -> bool,
    stays_open: impl Fn(Option<Re5DownloadAction>) -> bool,
) -> (Re5DownloadMenuOutcome, Option<Re5DownloadAction>) {
    use super::steam_ui::modals::zoo;
    let items = re5_download_menu_entries(row, has_explicit_back);
    let screen = ui.max_rect().intersect(ui.clip_rect());
    let header_h = 40.0 * s;
    let h = (46.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let room = (screen.height() - 20.0 * s - header_h - h * items.len() as f32).max(0.0);
    let width = (660.0 * s).min(screen.width() * 0.90);
    let detail_ink = Color32::from_rgb(220, 222, 223);
    let detail = row.detail.as_ref().map(|text| ui.painter().layout(
        text.clone(), w::font(13.0 * s), detail_ink, (width - 28.0 * s).max(1.0),
    ));
    let detail_needed = detail.as_ref().map_or(0.0, |g| g.size().y + 8.0 * s);
    let nav_h = if detail_needed > room && room > h { h } else { 0.0 };
    let detail_h = detail_needed.min((room - nav_h).max(0.0));
    let text_height = (detail_h - 8.0 * s).max(0.0);
    let pages = detail.as_ref().filter(|g| !g.elided && text_height > 0.0).map_or_else(
        Vec::new,
        |g| re5_review_page_offsets(g.rows.iter().map(|line| (line.rect().top(), line.rect().bottom())), text_height),
    );
    let layout_stamp = detail.as_ref().map_or(0, |g| {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        for line in &g.rows {
            (line.rect().top().to_bits(), line.rect().bottom().to_bits(),
                line.row.glyphs.len()).hash(&mut hash);
        }
        hash.finish()
    });
    let card = Rect::from_center_size(screen.center(),
        vec2(width, header_h + detail_h + nav_h + h * items.len() as f32));
    let shell = zoo::paint_d01_modal_shell(ui, screen, card, 1.0, s, ui.is_enabled());
    let clip = card.intersect(screen);
    let p = ui.painter().with_clip_rect(clip);
    paint::line(&p, pos2(card.left() + 14.0 * s, card.top() + header_h * 0.5), Align2::LEFT_CENTER,
        &row.title, w::font_bold(16.0 * s), Color32::WHITE, (card.width() - 28.0 * s).max(0.0));

    let frame = ui.ctx().cumulative_frame_nr();
    let input_pass = ui.ctx().current_pass_index() == 0;
    let fresh = menu.opened == frame;
    let mut outcome = if !ui.is_enabled()
        || (!fresh && (menu_key || shell.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape))))
    {
        Re5DownloadMenuOutcome::Close
    } else {
        Re5DownloadMenuOutcome::Open
    };
    let review_key = re5_download_review_key(bp.in_game());
    let mut review = row.detail.as_deref().map(|text| Re5DownloadReview::current(
        ui.data(|d| d.get_temp::<Re5DownloadReview>(review_key)), menu, text, row,
        (width, text_height, s, layout_stamp),
    ));
    let mut page_step = 0;
    let mut review_gesture = false;
    let mut ready = review.is_none();
    let high_contrast = is_high_contrast(bp);
    let controls_y = card.top() + header_h + detail_h;
    if let (Some(review), Some(detail)) = (&mut review, detail) {
        let origin = pos2(card.left() + 14.0 * s, card.top() + header_h + 4.0 * s);
        let text_rect = Rect::from_min_size(origin, vec2((width - 28.0 * s).max(0.0), text_height));
        let text_visible = text_rect.is_positive() && clip.contains_rect(text_rect)
            && ui.is_visible() && ui.is_enabled();
        if let Some(&top) = pages.get(review.page) {
            // Do not display a partially clipped next line at the page break.
            let visible_h = pages.get(review.page + 1).map_or(text_height, |next| (next - top).min(text_height));
            let paint_rect = Rect::from_min_size(origin, vec2(text_rect.width(), visible_h));
            p.with_clip_rect(paint_rect.intersect(clip)).galley(origin - vec2(0.0, top), detail, detail_ink);
            ready = text_visible && review.ready(pages.len(), frame);
            if text_visible && review.shown_frame.is_none() {
                review.shown_frame = Some(frame);
                if review.page + 1 == pages.len() { ui.ctx().request_repaint(); }
            }
        }
        if pages.len() > 1 && text_visible && nav_h > 0.0 {
            let body = Rect::from_min_max(pos2(card.left(), card.top() + header_h), pos2(card.right(), controls_y));
            let drag = ui.interact(body.intersect(clip), row.key.with(("review-swipe", menu.opened)), egui::Sense::drag());
            if drag.drag_started() { review.swipe = 0.0; }
            if drag.dragged() || drag.drag_stopped() {
                review.swipe += ui.input(|i| i.pointer.delta().y);
                review_gesture = true;
            }
            if drag.drag_stopped() {
                if review.swipe.abs() >= 16.0 * s {
                    page_step = if review.swipe < 0.0 { 1 } else { -1 };
                }
                review.swipe = 0.0;
            }
            let wheel = if input_pass && ui.rect_contains_pointer(body) {
                let options = ui.ctx().options(|o| o.input_options);
                ui.input_mut(|i| take_re5_download_review_wheel_y(i, options))
            } else { 0.0 };
            if page_step == 0 && wheel != 0.0 {
                page_step = if wheel < 0.0 { 1 } else { -1 };
            }
            review_gesture |= drag.is_pointer_button_down_on() || wheel != 0.0;

            let side = 0.40 * width;
            let progress = format!("{} / {}", review.page + 1, pages.len());
            paint::line(&p, pos2(card.center().x, controls_y + nav_h * 0.5), Align2::CENTER_CENTER,
                &progress, w::font(13.0 * s), detail_ink, 0.20 * width);
            for (i, label, available) in [
                (0usize, t!("Previous page"), review.page > 0),
                (1usize, t!("Next page"), review.page + 1 < pages.len()),
            ] {
                let x = if i == 0 { card.left() } else { card.right() - side };
                let r = Rect::from_min_size(pos2(x, controls_y), vec2(side, nav_h));
                let id = row.key.with(("review-page", i, menu.opened));
                let hit = downloads_focus_item(&mut bp.focus, ui, id, r, clip, label);
                if hit.focused { bp.focus.hide_ring(); }
                zoo::paint_context_menu_row(&p, r, label, hit.focused, available, high_contrast, s);
                if available && page_step == 0 && hit.activated && !bp.focus.moved && !review_gesture {
                    page_step = if i == 0 { -1 } else { 1 };
                }
            }
        }
    }

    let mut choice = None;
    for (i, (action, label)) in items.iter().copied().enumerate() {
        let id = row.key.with(("options", i, menu.opened));
        let r = Rect::from_min_size(pos2(card.left(), controls_y + nav_h + i as f32 * h), vec2(card.width(), h));
        let hit = downloads_focus_item(&mut bp.focus, ui, id, r, clip, label);
        if i == 0 { bp.preferred = Some(id); }
        if hit.focused { bp.focus.hide_ring(); }
        let back = action.is_none() || is_back_action(action);
        let enabled = back || (ready && clip.contains_rect(r));
        zoo::paint_context_menu_row(&p, r, label, hit.focused, enabled, high_contrast, s);
        if enabled && !fresh && outcome == Re5DownloadMenuOutcome::Open && hit.activated && !bp.focus.moved
            && (back || review.is_none() || (input_pass && !review_gesture && page_step == 0))
        {
            choice = action;
            outcome = if stays_open(action) {
                Re5DownloadMenuOutcome::Advance
            } else {
                Re5DownloadMenuOutcome::Close
            };
        }
    }
    if outcome == Re5DownloadMenuOutcome::Open && let Some(mut review) = review {
        if input_pass && !fresh && page_step != 0 {
            review.change_page(page_step, pages.len());
            ui.ctx().request_repaint();
        }
        ui.data_mut(|d| d.insert_temp(review_key, review));
    } else {
        ui.data_mut(|d| d.remove::<Re5DownloadReview>(review_key));
    }
    (outcome, choice)
}

fn re5_download_menu(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, s: f32, row: &Re5DownloadRow, menu: Re5DownloadMenu,
) -> (Re5DownloadMenuOutcome, Option<Re5DownloadAction>) {
    let menu_key = if bp.in_game() { f.x } else { f.start };
    re5_download_menu_ui(
        bp,
        ui,
        menu_key,
        s,
        row,
        menu,
        re5_download_menu_has_explicit_back(row),
        re5_download_menu_is_back_action,
        re5_download_menu_stays_open,
    )
}

// These are local civil hours, exactly as applied by the scheduler. A
// cross-midnight interval is not reordered; equal/invalid endpoints close it.
fn re5_schedule_header(enabled: bool, window: Option<(u8, u8)>) -> String {
    if !enabled {
        let fallback = i18n::steam_loc_or("#Downloads_State_UpdatesDiabled", "Auto-updates disabled");
        return i18n::steam_loc_or("#Downloads_AutoUpdates_Disabled", &fallback);
    }
    match window {
        None => i18n::steam_loc_or("#Downloads_AutoUpdates_Enabled", "Auto-updates enabled"),
        Some((from, to)) if from < 24 && to < 24 && from != to => {
            let title = i18n::steam_loc_or("#Downloads_ScheduleUpdatesFor", t!("Only auto-update games between"));
            let times = i18n::steam_loc_args("#Downloads_ScheduledUpdateTimes", "%1$s–%2$s",
                &[&format!("{from:02}:00"), &format!("{to:02}:00")]);
            format!("{title} {times}")
        }
        Some((from, to)) if from == to && from < 24 => t!("Equal hours block all new automatic updates.").to_owned(),
        Some(_) => format!("{}: {}", t!("Download schedule"), t!("Unavailable")),
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn re5_held_download_row_icon(
    retry_review: bool, actions: impl IntoIterator<Item = client::download::held::Action>,
) -> super::steam_skin_views::DownloadActionIcon {
    use client::download::held::Action;
    use super::steam_skin_views::DownloadActionIcon as Icon;
    let mut icon = Icon::Inspect;
    for action in actions {
        match action {
            Action::Review if retry_review => return Icon::Reload,
            Action::Review | Action::Confirm => icon = Icon::DownloadTray,
            _ => {}
        }
    }
    icon
}

// Short summaries for the narrow status column; the menu retains the full translated detail.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn re5_held_summaries(lang: i18n::Lang) -> (&'static str, &'static str) {
    use i18n::Lang::*;
    match lang {
        English => ("Version changed; review needed", "Skipped automatic updates"),
        SimplifiedChinese => ("版本变更，待复核", "已跳过的自动更新"),
        French => ("Version modifiée : à vérifier", "Mises à jour automatiques ignorées"),
        Spanish => ("Versión cambiada: revisar", "Actualizaciones automáticas omitidas"),
        Russian => ("Версия изменилась: нужна проверка", "Пропущенные автообновления"),
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn re5_push_held_card(
    jobs: &mut Vec<Re5DownloadRow>, policies: &mut Vec<Re5DownloadRow>, mut row: Re5DownloadRow,
    job_status: Option<(String, bool)>, retry_review: bool, ticket: u64,
    buttons: impl IntoIterator<Item = (client::download::held::Action, &'static str)>,
) {
    use super::steam_skin_views::DownloadActionIcon as Icon;
    for (action, label) in buttons {
        row.option(Re5DownloadAction::Held(ticket, action), label);
    }
    if let Some((text, error)) = job_status {
        row.right_status = Re5DownloadRightStatus::Text { text, error };
        row.icon = re5_held_download_row_icon(retry_review, row.options.iter().filter_map(|(action, _)| {
            if let Re5DownloadAction::Held(_, a) = action { Some(*a) } else { None }
        }));
        jobs.push(row);
    } else {
        row.right_status = Re5DownloadRightStatus::Text {
            text: re5_held_summaries(i18n::language()).1.to_owned(), error: false,
        };
        row.icon = Icon::Inspect;
        policies.push(row);
    }
}

// Do not substitute a fresh ticket (or another card for the same app) for a selection.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn re5_held_menu_command(
    row: Option<&Re5DownloadRow>, ticket: u64, action: client::download::held::Action,
    visit: u64, current_visit: u64,
) -> Option<client::Command> {
    (visit == current_visit && row?.options.iter().any(|(available, _)| {
        *available == Re5DownloadAction::Held(ticket, action)
    })).then_some(client::Command::HeldDownload { ticket, visit, action })
}

type Re5DownloadUpdate = (AppId, String, u64, std::path::PathBuf, bool);

// History has no retained original request. Only offer the separate, existing
// update action when BOTH the installed directory and its live update row identify
// the same unique copy. A failed verify/initial install is not a retry ticket.
fn re5_failed_copy_update(
    d: &model::DownloadStatus, games: &[model::InstalledGame], updates: &[Re5DownloadUpdate],
) -> Option<usize> {
    if d.phase != model::DownloadPhase::Failed
        || d.error.as_deref().is_some_and(crate::builtin::downloads::cancelled_result)
    { return None; }
    let dir = d.install_dir.as_deref().filter(|dir| !dir.as_os_str().is_empty())?;
    let mut games = games.iter().filter(|g| g.app_id == d.app_id && g.install_dir.as_path() == dir);
    let game = games.next()?;
    if games.next().is_some() { return None; }
    let mut rows = updates.iter().enumerate().filter(|(_, row)| row.0 == d.app_id && row.3 == game.library);
    let (index, _) = rows.next()?;
    rows.next().is_none().then_some(index)
}


fn re5_download_pending_row(f: &Frame, id: AppId, n: usize, queue_len: usize, next: bool) -> Re5DownloadRow {
    let status_opt = f.app.state.downloads.get(&id);
    let (done, total) = status_opt.map(model::DownloadStatus::shown).unwrap_or((0, 0));
    let owner = f.app.state.steam_id;
    let mut row = Re5DownloadRow::new(Id::unique(("bp-re5-dl-queue", owner, id)), Some(id),
        re5_download_title(f, id), re5_download_pure_bytes_subtitle(done, total));
    if let Some(d) = status_opt.filter(|d| re5_paused_transfer(d) && d.download_total > 0) {
        row.right_status = Re5DownloadRightStatus::PausedBar {
            label: i18n::steam_loc_or("#Downloads_State_Paused", "Paused"),
            percent: (d.fraction() * 100.0).round().clamp(0.0, 100.0) as u8,
        };
    } else if next {
        row.right_status = Re5DownloadRightStatus::Text {
            text: i18n::steam_loc_or("#Downloads_State_UpNext", "Next"),
            error: false,
        };
    }
    if n > 0 {
        row.primary = Some((Re5DownloadAction::Move(n, 0), i18n::steam_loc_or("#Downloads_MoveToTop_Tooltip", "Download now")));
        row.option(Re5DownloadAction::Move(n, n - 1), t!("Move up"));
    }
    row.icon = re5_pending_row_icon(row.primary.is_some());
    if n + 1 < queue_len { row.option(Re5DownloadAction::Move(n, n + 1), t!("Move down")); }
    row.option(Re5DownloadAction::Details(id), &i18n::steam_loc_or("#Generic_ViewInLibrary", t!("Game details")));
    row.option(Re5DownloadAction::Stop(id, true, false), &i18n::steam_loc_or("#Downloads_RemoveFromQueue_Tooltip", t!("Remove")));
    row
}

fn re5_download_top_input(
    bp: &mut BigPicture, ui: &Ui, rect: Rect, row: &Re5DownloadRow,
    browse: bool, request_options: bool, frame: u64,
    menu: &mut Option<Re5DownloadMenu>, chosen: &mut Option<Re5DownloadAction>,
) -> bool {
    if !browse || !rect.is_positive() { return false; }
    let hit = downloads_focus_item(&mut bp.focus, ui, row.key, rect, ui.clip_rect(), &row.title);
    bp.preferred = Some(row.key);
    let right_clicked = hit.response.as_ref().is_some_and(egui::Response::secondary_clicked);
    let activate = hit.activated && !bp.focus.moved;
    let opts = !bp.focus.moved && (right_clicked || (hit.focused && request_options));
    if hit.focused { bp.focus.hide_ring(); }
    if re5_download_row_opens_options(row, activate, opts) {
        *menu = Some(Re5DownloadMenu { target: row.key, opened: frame, last_seen: frame });
        bp.focus.current = Some(row.key.with(("options", 0usize, frame)));
        bp.focus.by_pointer = false;
        ui.ctx().request_repaint();
    } else if activate {
        *chosen = row.primary.as_ref().map(|(act, _)| *act);
    }
    hit.focused
}

/// Only these tops have an app whose hero/input may be registered.
/// Empty and Transition paint here and return no app capability.
#[derive(Clone, Copy, Debug)]
enum Re5DownloadHero<'a> {
    Transfer(&'a model::DownloadStatus),
    Pending(AppId),
}

fn re5_download_transition_label(lang: i18n::Lang) -> &'static str {
    use i18n::Lang::*;
    match lang {
        English => "Getting download status…",
        SimplifiedChinese => "正在获取下载状态…",
        Russian => "Получение статуса загрузок…",
        French => "Récupération de l’état des téléchargements…",
        Spanish => "Obteniendo el estado de las descargas…",
    }
}

fn paint_re5_download_top_base<'a>(
    p: &egui::Painter, top_rect: Rect, top: Re5DownloadTop<'a>, s: f32, lang: i18n::Lang,
) -> Option<Re5DownloadHero<'a>> {
    use super::steam_skin_views as ssv;
    match top {
        Re5DownloadTop::Transfer(d) => Some(Re5DownloadHero::Transfer(d)),
        Re5DownloadTop::Pending(id) => Some(Re5DownloadHero::Pending(id)),
        Re5DownloadTop::Empty => {
            // An actual empty model keeps the existing royal-blue HeroAndLogo.Empty.
            ssv::paint_downloads_idle_top_section(p, top_rect, s);
            None
        }
        Re5DownloadTop::Transition => {
            // Receipts disagree or have not all arrived. Keep the 240 CSS px
            // stage without claiming any app, rate, ETA, pause, or progress.
            // No animation or new repaint timer.
            let clip = top_rect.intersect(p.clip_rect());
            if top_rect.is_positive() && s.is_finite() && s > 0.0
                && [top_rect.left(), top_rect.right(), top_rect.top(), top_rect.bottom()]
                    .into_iter().all(f32::is_finite)
            {
                if clip.is_positive() {
                    let stage = p.with_clip_rect(clip);
                    stage.rect_filled(top_rect, egui::CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                    let inset = (24.0 * s).min(top_rect.width() * 0.12);
                    let label = top_rect.shrink2(vec2(inset, 0.0)).intersect(clip);
                    if label.is_positive() {
                        paint::line(&stage, pos2(label.left(), top_rect.center().y), Align2::LEFT_CENTER,
                            re5_download_transition_label(lang), w::font(16.0 * s),
                            Color32::from_white_alpha(160), label.width());
                    }
                }
                // Shadow can still be visible just below a scrolled-out top.
                ssv::paint_downloads_top_section_shadow(p, top_rect, s);
            }
            None
        }
    }
}

/// Preserve the existing empty-section geometry. An uncertain top must not
/// also advertise an empty queue as if the entire model were settled.
fn paint_re5_download_empty_upcoming(
    p: &egui::Painter, top: Re5DownloadTop<'_>, page_x: f32, y: f32, page_w: f32, s: f32,
) {
    if !matches!(top, Re5DownloadTop::Transition) {
        let empty = i18n::steam_loc_or("#Downloads_NoTransfers", "There are no downloads in the queue");
        paint::line(p, pos2(page_x + 4.0 * s, y + 8.0 * s), Align2::LEFT_TOP,
            &empty, w::font(16.0 * s), Color32::from_white_alpha(128), page_w);
    }
}

fn re5_downloads_frame_observable(
    top: Re5DownloadTop<'_>, browse: bool, options_open: bool, command_queued: bool,
) -> bool {
    top.can_observe() && re5_downloads_observable(browse, options_open, command_queued)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn re5_downloads_sample(owner: model::SteamId, worker: Option<(AppId, u64)>, top: Re5DownloadTop<'_>,
    queue: &[AppId], rows: &[model::DownloadStatus], remote: Option<usize>,
    rates: Option<(u64, u64)>, paint: super::qa_download::Paint) -> super::qa_download::Sample {
    super::qa_download::Sample::new(owner, worker, top.app_id(), queue.len(), rows.len(),
        rows.iter().filter(|d| re5_download_is_active(d)).count(), remote, top.transfer(), rates, paint)
}

fn steam_downloads(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, active: &[model::DownloadStatus],
    queue: &[AppId], updates: &[Re5DownloadUpdate], completed: &[model::DownloadStatus],
) -> f32 {
    use super::steam_skin_views as ssv;
    let s = steam_views_scale(bp, ui, f);
    let scroll_pos = (f.view.top() - top).max(0.0);
    let bounds = Rect::from_min_size(pos2(f.view.left(), ui.max_rect().top() - scroll_pos),
        vec2(f.view.width(), (f.view.bottom() - ui.max_rect().top() + scroll_pos).max(540.0 * s)));
    let p = ui.painter().clone();
    let left = bounds.left();
    let width = bounds.width();
    let inset = (24.0 * s).min(width * 0.12);
    let page_x = left + inset;
    let page_w = (width - 2.0 * inset).max(1.0);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native = with_downloads(f.app, f.actions, |dl, cx| dl.native_queue_frame(cx.state)).flatten();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let reported_worker = native.as_ref().and_then(|lease| lease.worker);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let queue = native.as_ref().map_or(&[][..], |lease| lease.upcoming.as_slice());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_current = native.as_ref().and_then(|lease| lease.current.as_ref()).filter(|job| {
        reported_worker == Some((job.app, job.job)) && job.owner == f.app.state.steam_id
    });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_status = native_current.and_then(|job| project_native_transfer(job.app, job.metrics));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let active = native_status.as_slice();
    let can_control = |d: &model::DownloadStatus| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { native_current.is_some_and(|job| job.app == d.app_id
            && if d.paused { job.resumable } else { job.pausable }) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { !matches!(d.phase, model::DownloadPhase::Queued | model::DownloadPhase::Finishing) }
    };
    // The typed frame owns worker placement; current=None must not borrow
    // an older raw AppId-keyed worker or manufacture an idle report.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let top_item = match native.as_ref() {
        Some(lease) if lease.worker.is_none() && lease.catalog_ready && lease.queue_published =>
            queue.first().copied().map_or(Re5DownloadTop::Empty, Re5DownloadTop::Pending),
        Some(_) => native_status.as_ref().map_or(Re5DownloadTop::Transition, Re5DownloadTop::Transfer),
        None => Re5DownloadTop::Transition,
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let top_item = re5_download_top(active, queue, Re5DownloadWorker::Untracked, can_control);
    let active_download = top_item.transfer();
    let remote_clients = DOWNLOADS_REMOTE_TARGETS;
    let show_remote_pill = re5_download_remote_management(remote_clients);
    bp.header_bg_opacity = if scroll_pos > 4.0 * s { 0.5 } else { 0.0 };
    // Full-bleed `#0E141B` stage covering behind the transparent `40 CSS px` Header.
    p.rect_filled(Rect::from_min_max(bounds.min, pos2(bounds.right(), f.view.bottom())),
        egui::CornerRadius::ZERO, ssv::STEAM_BG_DEEP);

    let owner = f.app.state.steam_id;
    let frame = ui.ctx().cumulative_frame_nr();
    let menu_key = Id::unique(("bp-re5-download-options", owner, bp.in_game()));
    let mut menu = ui.ctx().data(|d| d.get_temp::<Re5DownloadMenu>(menu_key))
        .filter(|m| ui.is_enabled() && frame.saturating_sub(m.last_seen) <= 1);
    let browse = ui.is_enabled() && menu.is_none();
    let page_options = if bp.in_game() { f.x } else { f.start };
    let request_options = page_options || ui.input(|i| i.key_pressed(egui::Key::F9));
    let top_rect = Rect::from_min_size(bounds.min, vec2(width, ssv::DOWNLOADS_BANNER_HEIGHT_CSS * s));
    let remove_all_key = Id::unique(("bp-re5-dl-remove-all", owner));
    let mut hero_row: Option<Re5DownloadRow> = None;
    let mut hero_key_opt: Option<Id> = None;
    let mut hero_primary_label: Option<String> = None;
    let mut chosen: Option<Re5DownloadAction> = None;

    // Unified 240 CSS px TopSection; only app-backed tops grant a hero
    // focus/action row. Explicit Empty and neutral Transition paint separately.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut extra = super::qa_state::downloads_pass_marked(ui.ctx()).then(super::qa_download::Paint::default);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut drawn_rates = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let idle_start = extra.as_ref().filter(|_| matches!(top_item, Re5DownloadTop::Empty))
        .map(|_| super::qa_download::Cursor::at(&p));
    let hero_top = paint_re5_download_top_base(&p, top_rect, top_item, s, i18n::language());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let (Some(probe), Some(start)) = (&mut extra, idle_start) { probe.base(start, &p, top_rect, false); }
    if let Some(Re5DownloadHero::Transfer(d)) = hero_top {
        let id = d.app_id;
        let online = f.app.state.online();
        let (net, disk) = bp_download_totals(std::slice::from_ref(d), online);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let hist_key = Id::unique(("bp-dl-throughput-hist", bp.in_game(), owner, id,
            native_current.map(|job| (job.login_epoch,job.job))));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let hist_key = Id::unique(("bp-dl-throughput-hist", bp.in_game(), owner, id));
        let mut hist = ui.ctx().data(|data| data.get_temp::<DownloadThroughputHistory>(hist_key)).unwrap_or_default();
        hist.record(f.now, net as f64, disk as f64, d.downloaded);
        let peak_u64 = hist.peak_net_bps.round().max(0.0) as u64;
        let (net_rate_text, peak_rate_text, disk_rate_text, limit_kbps) = with_downloads(f.app, f.actions, |dl, _| {
            (dl.tv_rate(net), dl.tv_rate(peak_u64), dl.tv_rate(disk), dl.tv_settings().limit_kbps)
        }).unwrap_or_else(|| (
            ssv::format_throughput_bps(net as f64),
            ssv::format_throughput_bps(hist.peak_net_bps),
            ssv::format_throughput_bps(disk as f64),
            0,
        ));
        let throttle_text = (limit_kbps > 0).then(|| {
            let lim = ssv::format_throughput_bps(limit_kbps as f64 * 1024.0);
            format!("{} {lim}", i18n::steam_loc_or("#Downloads_Throttle", "Downloads limited to:"))
        });
        let (net_bar, disk_bar, fallback_status) = re5_download_active_bars(d);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let eta = native_current.and_then(|job| job.metrics.eta_seconds)
            .map(|seconds| seconds.saturating_add(59)/60);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let eta = download_minutes_left(d, net);
        let eta_text = eta.map(|mins| {
            i18n::steam_loc_args("#Downloads_Time_Remaining", "Estimated %1$s remaining", &[&ui::playtime(mins)])
        });
        let controls = can_control(d);
        let layout = ssv::layout_downloads_active_top_section(
            top_rect, net_bar.is_some(), disk_bar.is_some(), throttle_text.is_some(), controls, s,
        );
        let title = re5_download_title(f, id);
        let mut data = ssv::ActiveTopSectionData {
            net_rate_text,
            peak_rate_text,
            disk_rate_text,
            throttle_text,
            net_bar,
            disk_bar,
            fallback_status,
            eta_text,
            paused: d.paused,
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let hero_key = Id::unique(("bp-re5-dl-hero", owner, id, native_current.map(|j|(j.login_epoch,j.job))));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let hero_key = Id::unique(("bp-re5-dl-hero", owner, id));
        let mut row = Re5DownloadRow::new(hero_key, Some(id), title.clone(), String::new());
        row.option(Re5DownloadAction::Details(id), &i18n::steam_loc_or("#Generic_ViewInLibrary", t!("Game details")));
        if controls {
            let toggle_act = if d.paused { Re5DownloadAction::Resume(id) } else { Re5DownloadAction::Pause(id) };
            let toggle_lbl = if d.paused {
                i18n::steam_loc_or("#Downloads_Resume_Tooltip", "Resume download")
            } else {
                i18n::steam_loc_or("#Downloads_Pause_Tooltip", "Pause download")
            };
            hero_primary_label = Some(toggle_lbl.clone());
            row.primary = Some((toggle_act, toggle_lbl));
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let cancellable = native_current.is_some_and(|job| job.app == id && job.cancellable);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let cancellable = controls;
        if cancellable {
            row.option(Re5DownloadAction::Stop(id, false, false),
                &i18n::steam_loc_or("#Downloads_RemoveFromQueue_Tooltip", t!("Cancel download")));
        }

        let hero_focused = re5_download_top_input(
            bp, ui, top_rect, &row, browse, request_options, frame, &mut menu, &mut chosen,
        );

        // Paint left 55% HeroAndLogo + frameless 120-bar graph + green disk line, then right 45% stats/bars/button.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let hero_start = extra.as_ref().map(|_| super::qa_download::Cursor::at(&p));
        paint_re5_active_hero_and_logo(ui, f, &layout, id, &title, show_remote_pill, s);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let (Some(probe), Some(start)) = (&mut extra, hero_start) { probe.base(start, &p, layout.left_rect, true); }
        let left_p = p.with_clip_rect(layout.left_rect.intersect(ui.clip_rect()));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let graph_start = extra.as_ref().map(|_| super::qa_download::Cursor::at(&left_p));
        ssv::paint_downloads_active_graph(&left_p, &layout, &hist.net_bps, &hist.disk_bps, s);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let (Some(probe), Some(start)) = (&mut extra, graph_start) { probe.graph(start, &left_p, layout.graph_rect); }
        let visible_transfer = browse && menu.is_none() && chosen.is_none()
            && !bp.in_game() && ui.is_enabled() && ui.opacity() >= 0.999
            && top_rect.intersect(ui.clip_rect()).is_positive()
            && super::handoff::focused(ui.ctx())
            && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.pin_modal_open() && !bp.osk_open() && bp.shortcut_picker.is_none()
            && !bp.launch_dialog;
        let preparing_motion = (visible_transfer && re5_download_preallocating(d)
            && !f.app.prefs.bigpicture_instant_menus && !paint::is_reduced_motion_ctx(ui.ctx()))
            .then_some(f.now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let action_start = extra.as_ref().map(|_| super::qa_download::Cursor::at(&p));
        // Width only: percent/byte labels and the underlying worker remain exact.
        let motion = visible_transfer && re5_download_is_active(d)
            && !f.app.prefs.bigpicture_instant_menus && !paint::is_reduced_motion_ctx(ui.ctx());
        if let Some(bar) = &mut data.net_bar {
            bar.fraction = re5_shown_width(ui.ctx(), hero_key.with(("net-fill", d.download_total)), bar.fraction, f.now, frame, motion);
        }
        if let Some(bar) = &mut data.disk_bar && !bar.indeterminate {
            bar.fraction = re5_shown_width(ui.ctx(), hero_key.with(("disk-fill", d.disk_total)), bar.fraction, f.now, frame, motion);
        }
        ssv::paint_downloads_top_progress(&p, &layout, &data, hero_focused, s, preparing_motion, re5_paused_head_percent(d));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let (Some(probe), Some(start)) = (&mut extra, action_start) {
            probe.action(start, &p, layout.action_btn);
            drawn_rates = Some((net, disk));
        }
        ssv::paint_downloads_top_section_shadow(&p, top_rect, s);

        ui.ctx().data_mut(|store| store.insert_temp(hist_key, hist));
        // Throughput sampling is separate from animation, only while visible.
        if visible_transfer && re5_download_is_active(d) && d.error.is_none() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
        hero_key_opt = Some(hero_key);
        hero_row = Some(row);
        bp.bg_want = bp.bg_want.or(Some(id));
    } else if let Some(Re5DownloadHero::Pending(id)) = hero_top {
        let row = re5_download_pending_row(f, id, 0, queue.len(), true);
        re5_download_top_input(bp, ui, top_rect, &row, browse, request_options, frame, &mut menu, &mut chosen);
        let layout = ssv::layout_downloads_active_top_section(top_rect, false, false, false, false, s);
        paint_re5_active_hero_and_logo(ui, f, &layout, id, &row.title, show_remote_pill, s);
        // A waiting queue head has no sampled rates, ETA or Pause/Play authority.
        let status = i18n::steam_loc_or("#Downloads_State_UpNext", "Next");
        let status_rect = layout.fallback_status_rect.intersect(ui.clip_rect());
        if status_rect.is_positive() {
            paint::line(&p, status_rect.left_center(), Align2::LEFT_CENTER, &status,
                w::font(13.0 * s), Color32::WHITE, status_rect.width());
        }
        ssv::paint_downloads_top_section_shadow(&p, top_rect, s);
        hero_key_opt = Some(row.key);
        hero_row = Some(row);
    }


    let mut y = re5_download_first_section_y(bounds.top(), s);

    let [mut upcoming, scheduled, mut unscheduled, mut history]: [Vec<Re5DownloadRow>; 4] = Default::default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut skip_policies = Vec::new();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let skip_policies = Vec::new();
    // Scheduled remains empty without an authoritative per-app due time. The
    // local policy window/scan timer below must not be turned into a transfer.
    let top_id = top_item.app_id();
    for (n, &id) in queue.iter().enumerate() {
        // Filter the rendered app, not the original queue index used by commands.
        if top_id == Some(id) { continue; }
        let next = upcoming.is_empty() && active_download.is_some();
        upcoming.push(re5_download_pending_row(f, id, n, queue.len(), next));
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    for d in active.iter().filter(|d| active_download.is_none_or(|job| job.app_id != d.app_id) && !queue.contains(&d.app_id)) {
        let id = d.app_id;
        let (done, total) = d.shown();
        let meta = re5_download_pure_bytes_subtitle(done, total);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let worker_key = Id::unique(("bp-re5-dl-worker", owner, id, f.app.state.held.worker().filter(|(app, _)| *app == id), d.paused, d.verifying()));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let worker_key = Id::unique(("bp-re5-dl-worker", owner, id, d.paused, d.verifying()));
        let mut row = Re5DownloadRow::new(worker_key, Some(id), re5_download_title(f, id), meta);
        let pct = (d.fraction() * 100.0).round().clamp(0.0, 100.0) as u8;
        if re5_paused_transfer(d) {
            // This row did not match the active worker. Paused metadata alone
            // cannot grant a Resume action or imply a global queue pause.
            row.icon = ssv::DownloadActionIcon::Inspect;
            row.right_status = Re5DownloadRightStatus::PausedBar {
                label: i18n::steam_loc_or("#Downloads_State_Paused", "Paused"),
                percent: pct,
            };
        } else if d.verifying() {
            row.icon = ssv::DownloadActionIcon::DownloadTray;
            row.right_status = Re5DownloadRightStatus::PausedBar {
                label: i18n::steam_loc_or("#Downloads_DetailedState_Verifying", "Verifying files"),
                percent: pct,
            };
        } else {
            row.icon = ssv::DownloadActionIcon::DownloadTray;
            row.right_status = Re5DownloadRightStatus::Text {
                text: i18n::steam_loc_or("#Downloads_State_UpNext", "Next"),
                error: false,
            };
        }
        row.option(Re5DownloadAction::Details(id), &i18n::steam_loc_or("#Generic_ViewInLibrary", t!("Game details")));
        // Verification has its own cancellation channel. Only the selected
        // worker above can receive transfer pause/resume/cancel.
        if d.verifying() && can_control(d) {
            row.option(Re5DownloadAction::Stop(id, false, true),
                &i18n::steam_loc_or("#Downloads_RemoveFromQueue_Tooltip", t!("Cancel")));
        }
        upcoming.push(row);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let visit = crate::builtin::downloads::held_ui::enter(ui.ctx(), &f.app.state, true);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::builtin::downloads::held_ui;
        let held = &f.app.state.held;
        for card in held_ui::cards(&f.app.state, visit.id) {
            let (id, entry) = match card.source {
                held_ui::CardSource::Transfer(r) => (r.request.app_id, Some(r)),
                held_ui::CardSource::SkipPolicy(id) => (id, None),
            };
            let mut row = Re5DownloadRow::new(re5_held_row_key(owner, visit.id, card.row_id),
                Some(id), re5_download_title(f, id), String::new());
            use client::download::held::{Action as HeldAction, Reason};
            let failure = entry.is_some_and(|r| matches!(&r.reason,
                Reason::Transfer(_) | Reason::Storage(_) | Reason::PausedFailure(_)));
            let canceled = entry.is_some_and(|r| match &r.reason {
                Reason::Transfer(raw) | Reason::Storage(raw) | Reason::PausedFailure(Some(raw)) =>
                    crate::builtin::downloads::cancelled_result(raw),
                _ => false,
            });
            let job_status = entry.map(|r| {
                let text = match &r.reason {
                    Reason::Paused => i18n::steam_loc_or("#Downloads_State_Paused", "Paused"),
                    Reason::ReleaseChanged => re5_held_summaries(i18n::language()).0.to_owned(),
                    reason => held_ui::hold_reason(reason),
                };
                (text, failure && !canceled)
            });
            // Only advertise an existing, current human Review capability.
            // The next selection still opens the ordinary menu; Confirm is
            // never a row primary. The session retains all F14/volume checks.
            let retry_review = failure && !canceled && owner != 0
                && f.app.state.online() && !f.app.demo && !held.unreadable && !held.damaged && !held.unsaved
                && entry.is_some_and(|r| {
                    let id = r.request.app_id;
                    r.ticket == card.ticket && r.request.target.is_some()
                        && !queue.contains(&id) && held.worker().is_none_or(|(worker, _)| worker != id)
                        && f.app.state.playing != Some(id) && f.app.state.launching != Some(id)
                        && !f.app.state.moving.contains_key(&id) && !f.app.state.backing_up.contains_key(&id)
                        && f.app.state.restoring.as_ref().is_none_or(|job| job.app_id != id)
                        && f.app.state.downloads.get(&id).is_none_or(|d| !d.verifying())
                        && if held.catalog_ready {
                            f.app.state.apps.as_ref().is_some_and(|apps| apps.contains_key(&id))
                        } else {
                            !held.has_skip(id)
                        }
                });
            // Unavailable/deletion-only rows do not offer a phantom retry.
            let buttons = card.buttons.into_iter().filter(|(action, _)| {
                !failure || retry_review || !matches!(action, HeldAction::Review | HeldAction::Confirm)
            });
            row.detail = Some(format!("{}\n{}", card.detail, card.location));
            re5_push_held_card(&mut unscheduled, &mut skip_policies, row, job_status,
                retry_review, card.ticket, buttons);
        }
        if let Some(message) = held_ui::warning(held) {
            let mut row = Re5DownloadRow::new(Id::unique(("bp-re5-dl-queue-warning", owner)), None,
                t!("Downloads on hold").to_owned(), String::new());
            row.right_status = Re5DownloadRightStatus::Text { text: message.to_owned(), error: true };
            row.icon = ssv::DownloadActionIcon::Inspect;
            if held.unsaved && !held.unreadable {
                // Retrying persistence is not retrying an app transfer.
                row.option(Re5DownloadAction::RetrySave, t!("Retry saving"));
            }
            unscheduled.insert(0, row);
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (update_view, update_armed) = if updates.is_empty() { (Id::NULL, false) } else {
        crate::builtin::library::Library::update_controls(ui.ctx(), &f.app.state,
            ui.is_enabled() && !f.app.demo && !f.app.exiting && !bp.launch_dialog
                && bp.menu.is_none() && bp.quick_access.is_none() && super::handoff::focused(ui.ctx()), updates)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (update_view, update_armed) = (Id::unique(("bp-re5-dl-update", owner)), true);
    // Only a qualified installed update is an action. Its per-game policy is
    // useful even when no backend provides a due time for that copy.
    let flags = f.app.shared_flags();
    let policy = flags.lock().ok().map(|flags| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let window = flags.auto_window; // sanitized schedule_from/to, published by Downloads
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let window = None; // these engines do not gate automatic admission by local hour
        (flags.auto_updates, window)
    });
    let update_modes = if updates.is_empty() { Vec::new() } else {
        with_library(f.app, f.actions, |lib, cx| {
            updates.iter().map(|(id, ..)| lib.download_update_mode(cx.state.steam_id, *id)).collect()
        }).unwrap_or_default()
    };
    let failed_copy_updates: std::collections::HashMap<_, _> = completed.iter()
        .filter_map(|d| re5_failed_copy_update(d, &f.app.local.games, updates).map(|idx| (d.app_id, idx)))
        .collect();
    for (i, (id, name, size, path, _required)) in updates.iter().enumerate() {
        if failed_copy_updates.get(id) == Some(&i) { continue; }
        let name = if name.trim().is_empty() { re5_download_title(f, *id) } else { name.clone() };
        let mut row = Re5DownloadRow::new(update_view.with((*id, path)), Some(*id), name,
            re5_download_update_bytes_subtitle(*size));
        row.icon = ssv::DownloadActionIcon::DownloadTray;
        // A fresh/reconnected view or an offline account cannot queue this update yet.
        // Keep A as Select (review options) instead of advertising a gated download.
        if update_armed {
            row.primary = Some((Re5DownloadAction::Update(i), i18n::steam_loc_or("#Downloads_MoveToTop_Tooltip", t!("Update"))));
        }
        row.option(Re5DownloadAction::Details(*id), &i18n::steam_loc_or("#Generic_ViewInLibrary", t!("Game details")));
        if update_armed && updates.len() > 1 { row.option(Re5DownloadAction::UpdateAll, t!("Update all")); }
        if let Some(&Some(mode)) = update_modes.get(i)
            && (mode == 1 || (mode == 2 && matches!(policy, Some((true, _)))))
        {
            row.right_status = Re5DownloadRightStatus::Text {
                text: super::manage::auto_update_label(mode).to_owned(), error: false,
            };
        }
        // The installed-copy snapshot has no due timestamp. Neither a
        // preferred priority, the local window nor the next scan is a booking.
        unscheduled.push(row);
    }
    for d in completed {
        let id = d.app_id;
        let failed = d.phase == model::DownloadPhase::Failed || d.error.is_some();
        let canceled = failed && d.error.as_deref().is_some_and(crate::builtin::downloads::cancelled_result);
        let meta = if d.downloaded > 0 { ui::bytes(d.downloaded) } else { String::new() };
        let update = failed_copy_updates.get(&id).copied();
        let key = Id::unique(("bp-re5-dl-result", owner, id, update.map(|idx| (update_view, idx, update_armed))));
        let mut row = Re5DownloadRow::new(key, Some(id), re5_download_title(f, id), meta);
        row.right_status = if failed {
            let err_text = if canceled {
                t!("Download canceled.").to_owned()
            } else if let Some(message) = d.error.as_deref().filter(|m| !m.trim().is_empty()) {
                crate::builtin::downloads::format_download_error(message)
            } else {
                i18n::steam_loc_or("#DisplayStatus_DownloadFailed", t!("Failed"))
            };
            Re5DownloadRightStatus::Text { text: err_text, error: true }
        } else if let Some(when) = re5_download_completion_time(&f.app.local.games, d) {
            Re5DownloadRightStatus::Text {
                text: i18n::steam_loc_args("#Downloads_DownloadFinished", "Completed: %1$s", &[&ui::date_time(when)]),
                error: false,
            }
        } else {
            Re5DownloadRightStatus::None
        };
        row.icon = if failed { ssv::DownloadActionIcon::Inspect } else { ssv::DownloadActionIcon::Play };
        let manage = failed && !canceled && f.app.state.apps.as_ref().and_then(|apps| apps.get(&id)).is_some_and(|a| !a.is_dlc())
            && !is_soundtrack_app(&f.app.state, &f.app.local, id);
        if manage { row.option(Re5DownloadAction::Manage(id), &i18n::steam_loc_or("#GameAction_Manage", t!("Manage"))); }
        row.option(Re5DownloadAction::Details(id), &i18n::steam_loc_or("#Generic_ViewInLibrary", t!("Game details")));
        row.primary = Some(if manage { (Re5DownloadAction::Manage(id), i18n::steam_loc_or("#GameAction_Manage", t!("Manage"))) }
            else { (Re5DownloadAction::Details(id), i18n::steam_loc_or("#Downloads_GoToGame_Tooltip", t!("Game details"))) });
        if let Some(i) = update {
            // Never reconstruct the failed request from history. Expose only the
            // identified live update, through the same account/volume/view gate.
            row.primary = None;
            if update_armed && f.app.state.online() {
                let label = t!("Update").to_owned();
                row.icon = ssv::DownloadActionIcon::DownloadTray;
                row.primary = Some((Re5DownloadAction::Update(i), label.clone()));
                row.options.insert(0, (Re5DownloadAction::Update(i), label));
            }
        }
        // Failed/canceled jobs are not completed downloads. Their recovery
        // actions remain accessible, but never count as successful transfers.
        if failed { unscheduled.push(row); } else { history.push(row); }
    }

    // The contextual primary also remains available inside the explicit options menu.
    // Cancel/remove are secondary only; A on a row without a primary opens its menu.
    for row in &mut upcoming {
        if row.options.iter().any(|(action, _)| matches!(action, Re5DownloadAction::Stop(..)))
            && let Some((action, label)) = row.primary.clone()
            && !row.options.iter().any(|(existing, _)| *existing == action)
        {
            row.options.insert(0, (action, label));
        }
    }
    let mut groups = [upcoming, scheduled, unscheduled, history, skip_policies];
    for row in groups[..RE5_DOWNLOADS_GROUPS.len()].iter_mut().flatten() {
        // Only the same app's explicit PICS SteamOS category may set this badge:
        // Deck Verified, controller support, OS depots and missing data are not proof.
        row.steam_os_compatible = row.app.and_then(|id| f.app.state.apps.as_ref()?.get(&id))
            .is_some_and(|app| app.steamos_compat == 2);
    }
    let has_remove_all = !groups[3].is_empty();
    if browse && menu.is_none() {
        let mut order: Vec<Id> = Vec::new();
        if let Some(hk) = hero_key_opt { order.push(hk); }
        for (idx, rows) in groups.iter().enumerate() {
            if !ssv::download_section_visible(idx, rows.len()) {
                continue;
            }
            if idx == 3 && !rows.is_empty() {
                order.push(remove_all_key);
            }
            order.extend(rows.iter().map(|row| row.key));
        }
        if let Some(target) = downloads_vertical_target(&order, bp.focus.direction_source_id(), bp.focus.last_dir)
            && bp.focus.current != Some(target)
        {
            bp.focus.redirect_direction(target);
            ui.ctx().request_repaint();
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scan_wait = policy.and_then(|(enabled, window)| {
        let range = window?;
        if !enabled || range.0 >= 24 || range.1 >= 24 || range.0 == range.1 { return None; }
        let (hm, seconds) = super::system::local_clock_hm();
        // A clock conversion failure, DST transition into an open window, or
        // missing/old owner deadline is not evidence of a pending scan.
        if crate::builtin::downloads::admits_update(Some(range), &hm)
            || crate::builtin::downloads::next_update_check(range, &hm, seconds).is_none() { return None; }
        with_library(f.app, f.actions, |lib, cx| lib.download_scan_wait(cx.state, std::time::SystemTime::now())).flatten()
    });
    let mut menu_row = hero_row.as_ref().filter(|row| menu.is_some_and(|m| m.target == row.key));
    let mut preferred = false;
    for (i, rows) in groups.iter().enumerate() {
        // Official `sp.js:14058550`: HIDE `已安排`, `未安排`, and `已完成` completely when empty!
        if !ssv::download_section_visible(i, rows.len()) {
            continue;
        }
        let (label, count) = re5_download_heading(i, rows);
        let right_label = if i == 0 { policy.map(|(enabled, window)| re5_schedule_header(enabled, window)) } else { None };
        let hdr = Rect::from_min_size(pos2(page_x, y), vec2(page_w, 25.0 * s));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if i == 0 && let Some((true, Some(_))) = policy {
            let mut note = t!("Local time. Existing downloads continue. No scheduled wake.").to_owned();
            if let Some(wait) = scan_wait {
                // This is the time until the owner's existing scan timer, not
                // an app start time. The scheduler rechecks OS local time then.
                note.push_str(&format!("\n{}: {}", t!("Check for updates"), ui::playtime(wait.as_secs().div_ceil(60).max(1))));
            }
            ui.interact(hdr, Id::unique(("bp-dl-scan-info", owner)), egui::Sense::hover()).on_hover_text(note);
        }
        if i == 3 && !rows.is_empty() {
            // Render `#Downloads_RemoveAll` (`清除全部`) button on non-empty `已完成` header right.
            let clear_lbl = i18n::steam_loc_or("#Downloads_RemoveAll", "Clear All");
            let btn_font = w::font_semibold(12.0 * s);
            let btn_w = (paint::text_width(&p, &clear_lbl, btn_font.clone()) + 28.0 * s)
                .max(96.0 * s)
                .min(page_w * 0.35);
            let btn_h = (28.0 * s).max(hdr.height());
            let btn_rect = Rect::from_min_size(
                pos2(hdr.right() - btn_w, hdr.center().y - btn_h * 0.5),
                vec2(btn_w, btn_h),
            );
            ssv::paint_download_section_header_reserved(&p, hdr, &label, count, None, btn_w, s);
            let btn_browse = browse && chosen.is_none() && menu.is_none();
            let hit = btn_browse.then(|| downloads_focus_item(&mut bp.focus, ui, remove_all_key, btn_rect, ui.clip_rect(), &clear_lbl));
            let btn_focused = hit.as_ref().is_some_and(|h| h.focused);
            if btn_focused { bp.focus.hide_ring(); }
            let (fill, ink) = if btn_focused { (Color32::WHITE, ssv::STEAM_BG_DEEP) } else { (ssv::DOWNLOADS_FOCUS_ROW_BG, Color32::WHITE) };
            p.rect_filled(btn_rect, paint::radius(2.0 * s), fill);
            paint::line(&p, btn_rect.center(), Align2::CENTER_CENTER, &clear_lbl, btn_font, ink, (btn_rect.width() - 10.0 * s).max(1.0));
            if hit.is_some_and(|h| h.activated) && !bp.focus.moved {
                chosen = Some(Re5DownloadAction::ClearCompleted);
            }
        } else {
            ssv::paint_download_section_header_reserved(&p, hdr, &label, count, right_label.as_deref(), 0.0, s);
        }
        y = hdr.bottom() + 10.0 * s;
        if i == 0 && rows.is_empty() {
            paint_re5_download_empty_upcoming(&p, top_item, page_x, y, page_w, s);
            y += 40.0 * s;
        }
        for row in rows {
            let layout = re5_download_row_layout(left, width, y, s);
            let row_browse = browse && chosen.is_none() && menu.is_none();
            let (activate, options) = re5_download_row(bp, ui, layout, row, s, row_browse, request_options);
            if row_browse && !preferred && bp.preferred.is_none() {
                bp.preferred = Some(row.key);
                preferred = true;
            }
            if row_browse && bp.focus.current == Some(row.key) && (i == 1 || i == 2) && matches!(row.primary, Some((Re5DownloadAction::Update(0), _))) {
                reveal_first_update(bp, ui, f, top, hdr, layout.row, row.key);
            }
            if re5_download_row_opens_options(row, activate, options) {
                let new = Re5DownloadMenu { target: row.key, opened: frame, last_seen: frame };
                bp.focus.current = Some(row.key.with(("options", 0usize, frame)));
                bp.focus.by_pointer = false;
                menu = Some(new);
                ui.ctx().request_repaint();
            } else if activate {
                chosen = row.primary.as_ref().map(|(action, _)| *action);
            }
            if menu.is_some_and(|m| m.target == row.key) { menu_row = Some(row); }
            y = layout.row.bottom();
        }
        y += (if i == 0 && rows.is_empty() { 9.0 } else { 17.0 }) * s;
    }
    if let (Some(row), Some(open)) = (menu_row, menu) {
        let (outcome, action) = re5_download_menu(bp, ui, f, s, row, open);
        let (next_menu, next_focus, next_action) =
            re5_download_menu_transition(row.key, open, frame, outcome, action);
        if let Some(focus_id) = next_focus {
            bp.focus.current = Some(focus_id);
            bp.focus.by_pointer = false;
            ui.ctx().request_repaint();
        }
        menu = next_menu;
        if let Some(act) = next_action {
            chosen = Some(act);
        }
    } else {
        if menu.is_some() {
            // The queue/worker identity can vanish on reconnect or promotion.
            // Recover on the next frame instead of retaining an orphaned option.
            bp.focus.current = None;
            bp.focus.by_pointer = false;
            ui.ctx().request_repaint();
        }
        menu = None;
    }
    // At this point the page's own options menu has settled. Report from
    // the still-intact full groups, regardless of which rows were clipped.
    // Missing observation means unknown, not an empty model.
    if re5_downloads_frame_observable(top_item, browse, menu.is_some(), chosen.is_some())
        && super::qa_state::qa_state_target().is_some()
    {
        let observation = re5_downloads_observation(active_download, &groups);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(paint) = extra {
            // queue is the pending queue AFTER the worker is popped. Compare the effective
            // painted top, never queue[0], with the current native worker.
            let sample = re5_downloads_sample(owner, reported_worker, top_item, queue, active,
                remote_clients, drawn_rates, paint);
            super::qa_state::stage_downloads_sample(ui.ctx().cumulative_pass_nr(), owner,
                sample.bound_to_native_frame(native.as_ref()));
        }
        super::qa_downloads_observed(
            observation.active, observation.upcoming, observation.scheduled,
            observation.unscheduled, observation.completed, observation.skip_policies,
            observation.has_warning, observation.paused,
        );
    }
    ui.ctx().data_mut(|data| {
        if let Some(menu) = menu { data.insert_temp(menu_key, menu); }
        else {
            data.remove::<Re5DownloadMenu>(menu_key);
            data.remove::<Re5DownloadReview>(re5_download_review_key(bp.in_game()));
        }
    });
    if !bp.in_game() {
        let ready = re5_download_commands_ready(bp, ui, f);
        let mut footer = DownloadFooter { menu: menu.is_some(), remote_clients, ..Default::default() };
        if menu.is_none() && let Some(id) = bp.focus.current {
            if let Some(row) = groups.iter().flatten().find(|row| row.key == id) {
                footer.options = !row.options.is_empty();
                if let Some((act, label)) = &row.primary
                    && ready && (!matches!(act, Re5DownloadAction::Update(_)) || update_armed)
                {
                    footer.primary = Some(label.clone());
                }

            } else if has_remove_all && id == remove_all_key {
                footer.primary = Some(i18n::steam_loc_or("#Downloads_RemoveAll", "Clear All"));
            } else if hero_key_opt == Some(id) {
                footer.options = true;
                if ready {
                    footer.primary = hero_primary_label;
                }
            }
        }
        ui.data_mut(|d| d.insert_temp(Id::unique(("bp-download-footer", owner)), (frame, bp.focus.current, footer)));
    }
    if let Some(action) = chosen.filter(|_| re5_download_commands_ready(bp, ui, f)) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(action, Re5DownloadAction::Pause(_) | Re5DownloadAction::Resume(_)
            | Re5DownloadAction::Move(..) | Re5DownloadAction::Stop(..)) {
            let live = with_downloads(f.app, f.actions, |dl, cx| dl.native_queue_frame(cx.state)).flatten();
            let queue_current = native.as_ref().zip(live.as_ref()).is_some_and(|(old,new)|
                old.worker == new.worker && old.upcoming == new.upcoming && old.queue_published && new.queue_published && new.catalog_ready);
            let worker_current = native_current.zip(live.as_ref().and_then(|q| q.current.as_ref()))
                .is_some_and(|(old,new)| (old.owner,old.login_epoch,old.app,old.job)
                    == (new.owner,new.login_epoch,new.app,new.job));
            let current_live = live.as_ref().and_then(|q| q.current.as_ref());
            let permitted = match action {
                Re5DownloadAction::Move(..) => queue_current,
                Re5DownloadAction::Stop(id, true, _) => queue_current && queue.contains(&id),
                Re5DownloadAction::Pause(id) =>
                    worker_current && current_live.is_some_and(|job| job.app == id && job.pausable),
                Re5DownloadAction::Resume(id) =>
                    worker_current && current_live.is_some_and(|job| job.app == id && job.resumable),
                Re5DownloadAction::Stop(id, false, _) =>
                    worker_current && current_live.is_some_and(|job| job.app == id && job.cancellable),
                _ => false,
            };
            if !permitted {
                f.actions.push(Action::Toast(t!("Unavailable").into()));
                return (y-top+30.0*s).max(f.view.height());
            }
        }
        match action {
            Re5DownloadAction::Details(id) => open_game(bp, f, id),
            Re5DownloadAction::Manage(id) => bp.open(Page::GameManage(id), f.now),
            Re5DownloadAction::Pause(id) => f.app.client.send(Command::PauseDownload { app_id: id }),
            Re5DownloadAction::Resume(id) => f.app.client.send(Command::ResumeDownload { app_id: id }),
            Re5DownloadAction::Move(from, to) if from < queue.len() && to < queue.len() && from != to => {
                let mut next = queue.to_vec();
                let id = next.remove(from);
                next.insert(to, id);
                f.app.client.send(Command::ReorderDownloads(next));
            }
            Re5DownloadAction::Stop(id, false, verifying) => cancel_transfer(bp, ui, f, id, verifying),
            Re5DownloadAction::Stop(id, true, _) => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                download_queue::review(bp, ui, f, id, true);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                f.app.client.send(Command::CancelDownload { app_id: id });
            }
            Re5DownloadAction::Update(i) if update_armed => {
                if let Some((id, _, _, path, _)) = updates.get(i) {
                    with_library(f.app, f.actions, |lib, cx| lib.queue_update_game(cx, *id, path.clone()));
                }
            }
            Re5DownloadAction::UpdateAll if update_armed => {
                for (id, _, _, path, _) in updates {
                    with_library(f.app, f.actions, |lib, cx| lib.queue_update_game(cx, *id, path.clone()));
                }
            }
            Re5DownloadAction::ClearCompleted => {
                f.app.state.downloads.retain(|_, d| !(d.phase == model::DownloadPhase::Done && d.error.is_none()));
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Re5DownloadAction::Held(ticket, action) => {
                if let Some(cmd) = re5_held_menu_command(menu_row, ticket, action, visit.id, f.app.state.held.visit()) {
                    visit.send(cmd, |cmd| f.app.client.send(cmd));
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Re5DownloadAction::RetrySave => f.app.client.send(Command::RetryQueueSave),
            _ => {}
        }
    }
    (y - top + 30.0 * s).max(f.view.height())
}

#[cfg(test)]
mod re5_download_tests {
    use super::*;

    #[test]
    fn w122_downloads_producer_uses_popped_worker_not_first_pending_id() {
        use super::super::qa_download::{Continuity, Paint};
        let mut seq = Continuity::default();
        let d = model::DownloadStatus { app_id: 17, phase: model::DownloadPhase::Downloading,
            downloaded: 29, speed: 71, disk_speed: 81, ..Default::default() };
        let pending = [42, 43]; // Session already popped 17.
        let rows = [d.clone()];
        let worker = Some((17, 91));
        let top = re5_download_top(&rows, &pending, Re5DownloadWorker::Reported(Some(17)), |_| true);
        let a = re5_downloads_sample(3,worker,top,&pending,&rows,DOWNLOADS_REMOTE_TARGETS,
            Some(bp_download_totals(&rows,true)),Paint::default());
        let json = serde_json::to_value(seq.retained((1,0),1,a)).unwrap();
        assert_eq!(json["queue_len"],2); assert_eq!(json["active_count"],1);
        assert_eq!(json["head_matches_worker"],true); assert_eq!(json["worker_seq"],1);
        assert_eq!(json["transfer"]["drawn_net_bps"],71);
        assert_eq!(json.get("remote_clients"),Some(&serde_json::Value::Null));
        let rows = [model::DownloadStatus { paused: true, ..d }];
        let top = re5_download_top(&rows, &pending, Re5DownloadWorker::Reported(Some(17)), |_| true);
        let b = re5_downloads_sample(3,worker,top,&pending,&rows,None,
            Some(bp_download_totals(&rows,true)),Paint::default());
        let json = serde_json::to_value(seq.retained((1,0),2,b)).unwrap();
        assert_eq!(json["worker_seq"],1); assert_eq!(json["active_count"],0);
        assert_eq!(json["transfer"]["paused"],true); assert_eq!(json["transfer"]["worker_net_bps"],71);
        assert_eq!(json["transfer"]["drawn_net_bps"],0);
        let missing = re5_download_top(&rows, &pending, Re5DownloadWorker::Reported(Some(42)), |_| true);
        let queued = re5_download_top(&[], &pending, Re5DownloadWorker::Reported(None), |_| true);
        for absent in [missing, queued] {
            assert!(!re5_downloads_frame_observable(absent,true,false,false));
        }
    }

    #[test]
    fn w114_downloads_observation_refuses_options_and_action_transition_frames() {
        assert!(re5_downloads_observable(true, false, false));
        assert!(!re5_downloads_observable(true, true, false)); // menu opened during paint
        assert!(!re5_downloads_observable(false, false, false)); // menu just dismissed/disabled
        assert!(!re5_downloads_observable(false, true, false));
        assert!(!re5_downloads_observable(true, false, true)); // action transitioning the model
    }

    #[test]
    fn w114_downloads_observation_distinguishes_empty_active_and_paused_hero() {
        use model::DownloadPhase::{Downloading, Queued};
        let groups: [Vec<Re5DownloadRow>; 5] = Default::default();
        assert_eq!(re5_downloads_observation(None, &groups), Re5DownloadsObservation::default());

        let running = model::DownloadStatus { app_id: 21, phase: Downloading, ..Default::default() };
        let hero = re5_download_top(
            std::slice::from_ref(&running), &[], Re5DownloadWorker::Untracked, |_| true,
        ).transfer();
        assert_eq!(re5_downloads_observation(hero, &groups), Re5DownloadsObservation {
            active: true, ..Default::default()
        });

        let paused = model::DownloadStatus { paused: true, ..running };
        let hero = re5_download_top(
            std::slice::from_ref(&paused), &[], Re5DownloadWorker::Untracked, |_| true,
        ).transfer();
        assert_eq!(re5_downloads_observation(hero, &groups), Re5DownloadsObservation {
            active: true, paused: true, ..Default::default()
        });
        // The exact hero selection also handles a popped worker/queue overlap.
        let hero = re5_download_top(
            std::slice::from_ref(&paused), &[21], Re5DownloadWorker::Untracked, |_| true,
        ).transfer();
        assert_eq!(re5_downloads_observation(hero, &groups), Re5DownloadsObservation {
            active: true, paused: true, ..Default::default()
        });
        // A paused queued row can be Top, but it is neither a worker nor an
        // observed all-zero idle queue under the existing eight-field schema.
        let queued = model::DownloadStatus { phase: Queued, ..paused };
        let top = re5_download_top(
            std::slice::from_ref(&queued), &[21], Re5DownloadWorker::Untracked, |_| true,
        );
        assert!(matches!(top, Re5DownloadTop::Pending(21)));
        assert!(top.transfer().is_none());
        assert!(!top.can_observe());
    }

    #[test]
    fn w114_downloads_observation_keeps_warning_policy_and_nonvisible_rows_independent() {
        let mut groups: [Vec<Re5DownloadRow>; 5] = Default::default();
        let row = |key, app| Re5DownloadRow::new(Id::new(key), app, String::new(), String::new());
        groups[4].push(row(100, Some(42)));
        assert_eq!(re5_downloads_observation(None, &groups), Re5DownloadsObservation {
            skip_policies: 1, ..Default::default()
        });
        let policy_only = groups[4].pop().unwrap();
        groups[2].push(row(101, None)); // persistence warning only
        assert_eq!(re5_downloads_observation(None, &groups), Re5DownloadsObservation {
            has_warning: true, ..Default::default()
        });
        groups[4].push(policy_only);
        assert_eq!(re5_downloads_observation(None, &groups), Re5DownloadsObservation {
            skip_policies: 1, has_warning: true, ..Default::default()
        });

        // Count the full source groups, including entries beyond any fixed
        // viewport/visible-row limit and held rows sharing a skip's app.
        for i in 1..=15 {
            groups[0].push(row(i, Some(i)));
        }
        groups[1].push(row(200, Some(51)));
        groups[2].push(row(201, Some(42)));
        groups[2].push(row(202, Some(52)));
        for i in 1..=12 {
            groups[3].push(row(i + 300, Some(i + 300)));
        }
        assert_eq!(re5_downloads_observation(None, &groups), Re5DownloadsObservation {
            active: false, upcoming: 15, scheduled: 1, unscheduled: 2,
            completed: 12, skip_policies: 1, has_warning: true, paused: false,
        });
    }

    #[test]
    fn w108_downloads_footer_rejects_stale_focus_frame_or_other_owner_and_back_stays_in_page() {
        let ctx = egui::Context::default();
        let row = Id::unique(("queue", 7));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.tab = Tab::Downloads;
        bp.stack.clear();
        for first in [true, false] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                if first {
                    let key = Id::unique(("bp-download-footer", 7_u64));
                    ui.data_mut(|d| d.insert_temp(key, (frame, Some(row), DownloadFooter {
                        primary: Some("now".into()), options: true, menu: false, remote_clients: Some(0),
                    })));
                    assert_eq!(download_footer(ui, 7, Some(row)).primary.as_deref(), Some("now"));
                    assert!(download_footer(ui, 8, Some(row)).primary.is_none());
                    assert!(download_footer(ui, 7, Some(Id::NULL)).primary.is_none());
                    ui.data_mut(|d| d.insert_temp(Id::unique(("bp-re5-download-options", 7_u64, false)),
                        Re5DownloadMenu { target: row, opened: frame, last_seen: frame }));
                    assert!(!close_download_options_on_back(&mut bp, ui.ctx(), 8));
                } else {
                    assert!(download_footer(ui, 7, Some(row)).primary.is_none());
                    assert!(close_download_options_on_back(&mut bp, ui.ctx(), 7));
                    assert_eq!(bp.page(), Page::Tab(Tab::Downloads));
                    assert_eq!(bp.focus.current, Some(row));
                    assert!(!close_download_options_on_back(&mut bp, ui.ctx(), 7));
                }
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn re5_downloads_row_action_tokens_resolve_without_raw_hash_tokens() {
        for lang in i18n::Lang::ALL {
            for (token, fallback) in [
                ("#Generic_ViewInLibrary", "Game details"),
                ("#Downloads_RemoveFromQueue_Tooltip", "Remove"),
                ("#Downloads_Resume_Tooltip", "Resume"),
                ("#Button_Cancel", "Cancel"),
                ("#Button_Update", "Update"),
                ("#DisplayStatus_DownloadFailed", "Failed"),
                ("#Downloads_Section_Completed", "Completed"),
                ("#GameAction_Manage", "Manage"),
            ] {
                let label = i18n::steam_loc_for_lang(lang, token, fallback);
                assert!(!label.is_empty() && !label.starts_with('#'));
            }
        }
    }

    #[test]
    fn downloads_l0811_order_and_focus_labels_reach_cancel_options() {
        use super::super::focus::{Dir, Focus};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 760.0));
        let hero = Id::unique(("bp-re5-dl-hero", 1_u64, 212680_u32));
        let queue = Id::unique(("bp-re5-dl-queue", 1_u64, 212681_u32));
        let scheduled = Id::unique("downloads-test-scheduled");
        let order = [hero, queue, scheduled];
        let fields = [
            (hero, Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 240.0)), "FTL"),
            (queue, re5_download_row_layout(0.0, screen.width(), 292.0, 1.0).row, "Queued game"),
            (scheduled, re5_download_row_layout(0.0, screen.width(), 412.0, 1.0).row, "Scheduled game"),
        ];
        let mut focus = Focus::default();
        focus.current = Some(hero);
        for (dir, expected) in [
            (None, hero), (Some(Dir::Down), queue), (Some(Dir::Down), scheduled),
            (Some(Dir::Up), queue), (Some(Dir::Up), hero),
        ] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                super::super::qa_state::begin_explicit_labels(true);
                focus.begin(ui, dir, false);
                if let Some(target) = downloads_vertical_target(&order, focus.direction_source_id(), dir) {
                    focus.redirect_direction(target);
                }
                for (key, rect, label) in fields {
                    downloads_focus_item(&mut focus, ui, key, rect, screen, label);
                    assert_eq!(super::super::qa_state::lookup_explicit_label(Some(key), rect).as_deref(), Some(label));
                }
                assert_eq!(focus.current, Some(expected));
                assert!(focus.focused().is_some());
                super::super::qa_state::begin_explicit_labels(false);
            });
            output.textures_delta.clear();
        }

        let mut row = Re5DownloadRow::new(queue, Some(212681), "Queued game".into(), String::new());
        row.option(Re5DownloadAction::Details(212681), "Game details");
        row.option(Re5DownloadAction::Stop(212681, true, false), "Remove");
        row.primary = Some((Re5DownloadAction::Move(1, 0), "Download now".into()));
        assert!(!re5_download_row_opens_options(&row, true, false), "A must use the available non-destructive primary");
        assert!(re5_download_row_opens_options(&row, true, true), "explicit Options wins over a simultaneous A");
        row.primary = None;
        assert!(re5_download_row_opens_options(&row, true, false), "no primary: select the menu, never cancel implicitly");
        assert!(re5_download_row_opens_options(&row, false, true));
        assert!(!re5_download_row_opens_options(&row, false, false));

        // Active cancellation menu registration is reached via Options on the unified TopSection.
        let mut row = Re5DownloadRow::new(hero, Some(212680), "FTL".into(), String::new());
        row.option(Re5DownloadAction::Details(212680), "Game details");
        row.option(Re5DownloadAction::Stop(212680, false, false), "Cancel download");
        let opened = 1_u64;
        let back = hero.with(("options", 0usize, opened));
        let cancel_option = hero.with(("options", 2usize, opened));
        focus = Focus::default();
        focus.current = Some(back);
        for dir in [None, Some(Dir::Down), Some(Dir::Down)] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                super::super::qa_state::begin_explicit_labels(true);
                focus.begin(ui, dir, false);
                for (i, label) in std::iter::once("Back").chain(row.options.iter().map(|(_, label)| label.as_str())).enumerate() {
                    let id = hero.with(("options", i, opened));
                    let rect = Rect::from_min_size(pos2(100.0, 120.0 + i as f32 * 46.0), vec2(600.0, 46.0));
                    downloads_focus_item(&mut focus, ui, id, rect, screen, label);
                }
                if focus.current == Some(cancel_option) {
                    let (rect, _) = focus.focused().unwrap();
                    assert_eq!(super::super::qa_state::lookup_explicit_label(focus.current, rect).as_deref(), Some("Cancel download"));
                }
                super::super::qa_state::begin_explicit_labels(false);
            });
            output.textures_delta.clear();
        }
        assert_eq!(focus.current, Some(cancel_option));
    }

    #[test]
    fn re5_download_row_matches_reference_columns_and_stride() {
        let r = re5_download_row_layout(0.0, 1353.5, 376.0, 1.0);
        assert_eq!(r.row.left_top(), pos2(12.0, 376.0));
        assert_eq!((r.art.min, r.art.size()), (pos2(24.0, 385.5), vec2(136.0, 63.5)));
        assert_eq!((r.text.left(), r.date.left()), (184.0, 1052.5));
        assert_eq!((r.action.left(), r.action.size()), (1293.5, vec2(36.0, 36.0)));
        assert_eq!(r.row.height(), 83.0);
        let small = re5_download_row_layout(0.0, 800.0, 0.0, 1.3);
        assert!(small.art.right() <= small.text.left() && small.text.right() <= small.date.left());
        assert!(small.date.right() <= small.action.left());
    }

    #[test]
    fn re5_download_standard_dpr_caps_only_ordinary_steam_geometry() {
        for dpr in [1.0, 1.42] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0) / dpr);
            let raw_scale = 1.766 / dpr;
            let s = super::super::steam_skin_views::steam_views_css_scale(
                screen, raw_scale, dpr, true, false,
            );
            let close = |a: f32, b: f32| assert!((a - b).abs() < 0.15, "{a} != {b}");
            close(s * dpr, 1.42);
            let pill = re5_download_pill_rect(screen.min, 140.0 * s, s);
            close(pill.top() * dpr, 206.5 * 1.42);
            close(pill.height() * dpr, 30.5 * 1.42);
            let y = re5_download_first_section_y(screen.top(), s);
            close((y + 12.5 * s) * dpr, 269.5 * 1.42);
            let row = re5_download_row_layout(screen.left(), screen.width(), y, s);
            close(row.art.width() * dpr, 193.12);
            close(row.art.height() * dpr, 90.17);
            close(row.action.width() * dpr, 51.12);
            close(row.action.height() * dpr, 51.12);

            // Respect explicit text scaling and high contrast; no raw scale
            // replacement in the ordinary AuroraDefault download branch.
            for (standard_text, high_contrast) in [(false, false), (true, true)] {
                close(super::super::steam_skin_views::steam_views_css_scale(
                    screen, raw_scale, dpr, standard_text, high_contrast,
                ), raw_scale);
            }
        }
    }

    #[test]
    fn w118_downloads_header_uses_locale_density_and_single_draw_state() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoader, TextureLoadResult, TexturePoll};
        use std::sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}};
        let app_id = 994_118;
        let lang = client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name());
        let catalog = [
            ("normal/header.jpg", "", false),
            ("dense/header.jpg", "", true),
            ("localized/header.jpg", lang, false),
            ("localized-dense/header.jpg", lang, true),
        ].map(|(path, language, double_density)| art::CatalogPath {
            language: language.into(), path: path.into(), double_density, store_asset_mtime: None,
        });
        art::replace_catalog(std::iter::once((app_id, catalog.as_slice())), || "english");
        let url = re5_download_header_url(app_id);
        let (slot, candidates) = art::candidate_urls_with_slot(&url).expect("validated same-slot chain");
        assert_eq!(slot, "header.jpg");
        assert!(candidates[0].ends_with("/localized-dense/header.jpg"), "{candidates:?}");
        assert!(candidates.iter().all(|uri| uri.contains(&format!("/{app_id}/"))
            && uri.ends_with("/header.jpg") && !uri.contains("library_capsule")), "{candidates:?}");

        struct Fixture {
            uri: String,
            phase: AtomicU8,
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for Fixture {
            fn id(&self) -> &str { "w118-downloads-sized-header" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                if uri != self.uri {
                    // A different decode bucket is not evidence about this cover.
                    return Err(LoadError::Loading("HTTP 404 fixture wrong size".into()));
                }
                match self.phase.load(Ordering::Relaxed) {
                    0 => Ok(TexturePoll::Pending { size: None }),
                    1 => Ok(TexturePoll::Ready { texture: SizedTexture::new(
                        egui::TextureId::User(118_994), vec2(460.0, 215.0)) }),
                    _ => Err(LoadError::Loading("HTTP 404 fixture candidates exhausted".into())),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = re5_download_row_layout(0.0, screen.width(), 376.0, 1.42).art;
        let requested = w::sized_url(&url, rect.size(), true);
        assert_ne!(requested, url);
        let loader = Arc::new(Fixture { uri: requested.clone(), phase: AtomicU8::new(0), calls: Mutex::new(vec![]) });
        let ctx = egui::Context::default();
        ctx.add_texture_loader(loader.clone());
        let title = "Fixture download";
        for (phase, title_visible, textured) in [(0, false, false), (1, false, true), (0, false, false), (2, true, false)] {
            loader.phase.store(phase, Ordering::Relaxed);
            loader.calls.lock().unwrap().clear();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                // Same production row art path, no account or network I/O.
                paint_re5_download_header(ui, rect, title, 1.42, app_id);
            });
            out.textures_delta.clear();
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.as_slice(), [requested.as_str()], "one same-size lookup per draw");
            assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == title)), title_visible);
            assert_eq!(out.shapes.iter().any(|s| match &s.shape {
                egui::Shape::Mesh(m) => m.texture_id == egui::TextureId::User(118_994),
                egui::Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == egui::TextureId::User(118_994)),
                _ => false,
            }), textured);
        }
        let unknown = re5_download_header_url(app_id + 1);
        let (slot, urls) = art::candidate_urls_with_slot(&unknown).expect("unknown catalog still shape-checked");
        assert_eq!(slot, "header.jpg");
        assert!(urls.len() >= 2 && urls.iter().all(|u| u.ends_with(&format!("/{}/header.jpg", app_id+1))));
    }

    #[test]
    fn re5_download_art_title_only_when_cover_unavailable_and_clipped() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let cases = [
            (1.0_f32, Rect::from_min_size(pos2(40.0, 200.0), vec2(193.0, 90.0))),
            (1.42_f32, re5_download_row_layout(0.0, screen.width(), 500.0, 1.42).art),
        ];
        let titles = [
            "SAMPLE TITLE",
            "A long local game title that wraps or elides inside the header",
            "本地测试游戏标题：多行自动换行居中显示验证示例",
            "测试标题／SAMPLELIGHT",
        ];
        for (s, rect) in cases {
            let inset = (8.0 * s).min(rect.width() * 0.15);
            let v_inset = (4.0 * s).min(rect.height() * 0.15);
            let inner = rect.shrink2(vec2(inset, v_inset));
            for title in titles {
                for state in [w::ImageState::Ready, w::ImageState::Loading, w::ImageState::Missing] {
                    let ctx = egui::Context::default();
                    let mut calls = 0;
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        paint_re5_download_art_with_state(ui, rect, title, s, || { calls += 1; state });
                    });
                    output.textures_delta.clear();
                    assert_eq!(calls, 1);
                    let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == title => {
                            let logical = text.galley.rect.translate(text.pos.to_vec2());
                            let visual = text.visual_bounding_rect();
                            Some((shape.clip_rect, logical, visual, text.galley.rows.len()))
                        }
                        _ => None,
                    }).collect();
                    if state != w::ImageState::Missing {
                        assert!(texts.is_empty(), "Ready or Loading cover must NEVER acquire white title overlay ({state:?})");
                    } else {
                        assert_eq!(texts.len(), 1);
                        let (clip, logical, visual, rows) = texts[0];
                        assert_eq!(clip, rect);
                        assert!(rows > 0 && rows <= 2, "rows={rows} for {title:?}");
                        // Logical galley box must stay strictly centered and inside the inset bounds
                        // (regression guard against halign=Center + Align2::CENTER_CENTER double-shift).
                        assert!(
                            logical.left() >= inner.left() - 0.5 && logical.right() <= inner.right() + 0.5,
                            "logical x out of inner bounds for {title:?} (s={s}): logical={logical:?}, inner={inner:?}"
                        );
                        assert!(
                            logical.top() >= inner.top() - 0.5 && logical.bottom() <= inner.bottom() + 0.5,
                            "logical y out of inner bounds for {title:?} (s={s}): logical={logical:?}, inner={inner:?}"
                        );
                        assert!(
                            (logical.center().x - rect.center().x).abs() <= 0.5
                                && (logical.center().y - rect.center().y).abs() <= 0.5,
                            "logical center drifted for {title:?} (s={s}): logical={logical:?}, rect={rect:?}"
                        );
                        // Rendered glyph ink bounds must never clip against rect.
                        if visual.is_positive() {
                            assert!(
                                visual.left() >= rect.left() && visual.right() <= rect.right()
                                    && visual.top() >= rect.top() && visual.bottom() <= rect.bottom(),
                                "visual bounds clipped rect for {title:?} (s={s}): visual={visual:?}, rect={rect:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn re5_download_idle_does_not_mount_for_queue_pause_verification_or_results() {
        use model::DownloadPhase::*;
        for phase in [Queued, Verifying, Done, Failed] {
            assert!(!re5_download_is_active(&model::DownloadStatus { phase, ..Default::default() }));
        }
        for phase in [Preparing, Checking, Downloading, Finishing] {
            let d = model::DownloadStatus { phase, ..Default::default() };
            assert!(re5_download_is_active(&d));
            assert!(!re5_download_is_active(&model::DownloadStatus { paused: true, ..d }));
        }
    }

    #[test]
    fn w127_pause_selects_one_mini_progress_not_two_active_bars() {
        use model::{DownloadPhase::*, DownloadStatus};
        for phase in [Preparing, Checking, Downloading] {
            let paused = DownloadStatus { phase, paused: true, downloaded: 21, download_total: 100,
                disk_done: 2, disk_total: 100, ..Default::default() };
            let (net, disk, status) = re5_download_active_bars(&paused);
            assert!(net.is_none() && disk.is_none() && status.is_some());
            assert_eq!(re5_paused_head_percent(&paused), Some(21));
            assert_eq!(re5_paused_head_percent(&DownloadStatus { download_total: 0, ..paused.clone() }), Some(2));
            assert_eq!(re5_paused_head_percent(&DownloadStatus { download_total: 0, disk_total: 0, ..paused.clone() }), None);
            for ineligible in [DownloadStatus { paused: false, ..paused.clone() },
                DownloadStatus { phase: Verifying, ..paused.clone() }, DownloadStatus { phase: Queued, ..paused.clone() },
                DownloadStatus { error: Some("failed".into()), ..paused }] {
                assert_eq!(re5_paused_head_percent(&ineligible), None);
            }
        }
    }

    #[test]
    fn w127_width_is_linear_for_200ms_and_resets_across_discontinuities() {
        let (start, first) = Re5Width::sample(None, 0.25, 0.0, 1, true);
        assert_eq!(first, 0.25);
        let (moving, first) = Re5Width::sample(Some(start), 0.75, 0.0, 2, true);
        assert_eq!(first, 0.25);
        assert!((moving.at(0.050) - 0.375).abs() < 0.00001);
        assert!((moving.at(0.100) - 0.5).abs() < 0.00001);
        assert_eq!(moving.at(0.200), 0.75);
        let (retarget, shown) = Re5Width::sample(Some(moving), 1.0, 0.100, 3, true);
        assert_eq!(shown, 0.5);
        assert!((retarget.at(0.200) - 0.75).abs() < 0.00001);
        assert_eq!(Re5Width::sample(Some(retarget), 1.0, 0.12, 4, false).1, 1.0);
        assert_eq!(Re5Width::sample(Some(retarget), 1.0, 0.12, 6, true).1, 1.0);
        assert_eq!(Re5Width::sample(Some(retarget), 0.1, 0.12, 4, true).1, 0.1);
    }

    #[test]
    fn re9_preparing_indeterminate_requires_a_live_unpaused_phase() {
        use model::DownloadPhase::*;
        let preparing = model::DownloadStatus { phase: Preparing, ..Default::default() };
        let (net, disk, fallback) = re5_download_active_bars(&preparing);
        assert!(net.is_none() && fallback.is_none());
        assert!(disk.expect("real preparing disk bar").indeterminate);
        for d in [
            model::DownloadStatus { paused:true, ..preparing.clone() },
            model::DownloadStatus { error:Some("fixture".into()), ..preparing.clone() },
            model::DownloadStatus { phase:Queued, ..preparing.clone() },
            model::DownloadStatus { phase:Done, ..preparing.clone() },
            model::DownloadStatus { phase:Failed, ..preparing },
        ] {
            assert!(!re5_download_preallocating(&d));
            assert!(!re5_download_active_bars(&d).1.is_some_and(|b| b.indeterminate));
        }
    }

    #[test]
    fn w112_top_prefers_active_then_only_the_resumable_head() {
        use model::DownloadPhase::*;
        let job = |app_id, phase, paused| model::DownloadStatus { app_id, phase, paused, ..Default::default() };
        let paused = job(9, Downloading, true);
        let next = job(12, Queued, false);
        let running = job(7, Downloading, false);
        let selected = |rows: &[model::DownloadStatus], q: &[AppId]| {
            re5_download_top(rows, q, Re5DownloadWorker::Untracked, |_| true)
                .transfer().map(|d| d.app_id)
        };
        assert_eq!(selected(&[paused.clone(), running], &[9]), Some(7));
        assert_eq!(selected(&[next.clone(), paused.clone()], &[12]), Some(9)); // the popped worker
        assert_eq!(selected(&[next.clone(), paused.clone()], &[9, 12]), Some(9)); // queue/worker overlap
        assert_eq!(selected(&[next.clone(), paused.clone()], &[12, 9]), None);
        assert_eq!(selected(&[next, job(4, Queued, true)], &[4, 12]), None);
        assert!(!re5_paused_transfer(&job(4, Queued, true)));
        assert!(!re5_paused_transfer(&job(9, Finishing, true)));
        assert_eq!(selected(&[job(1, Verifying, true), job(2, Finishing, true)], &[]), None);
        assert_eq!(selected(&[paused.clone(), job(10, Downloading, true)], &[]), None);
        assert!(re5_download_top(
            std::slice::from_ref(&paused), &[], Re5DownloadWorker::Untracked, |_| false,
        ).transfer().is_none());
        let (_, _, status) = re5_download_active_bars(&paused);
        assert_eq!(status, Some(i18n::steam_loc_or("#Downloads_State_Paused", "Paused")));
    }

    #[test]
    fn w115_downloads_top_handles_pending_worker_and_transition_without_false_idle() {
        use model::DownloadPhase::Downloading;
        let job = |id, paused| model::DownloadStatus {
            app_id: id, phase: Downloading, paused, ..Default::default()
        };
        let pending = [53, 12];
        let queued = re5_download_top(&[], &pending, Re5DownloadWorker::Untracked, |_| true);
        assert!(matches!(queued, Re5DownloadTop::Pending(53)));
        assert!(!queued.can_observe());
        let stale = [job(12, false), job(1, false), job(2, false)];
        let ambiguous = re5_download_top(&stale, &pending, Re5DownloadWorker::Untracked, |_| true);
        assert!(matches!(ambiguous, Re5DownloadTop::Transition));
        assert!(!ambiguous.can_observe());
        let later = re5_download_top(&stale[..1], &pending, Re5DownloadWorker::Untracked, |_| true);
        assert!(matches!(later, Re5DownloadTop::Pending(53)));
        let known = re5_download_top(&stale, &pending, Re5DownloadWorker::Reported(Some(2)), |_| true);
        assert_eq!(known.transfer().map(|d| d.app_id), Some(2));
        assert!(known.can_observe());
        let starting = re5_download_top(&[], &pending, Re5DownloadWorker::Reported(Some(2)), |_| true);
        assert!(matches!(starting, Re5DownloadTop::Transition));
        assert!(!starting.can_observe());
        let ended = re5_download_top(&stale[1..], &pending, Re5DownloadWorker::Reported(None), |_| false);
        assert!(matches!(ended, Re5DownloadTop::Transition));
        assert!(re5_download_top(&[], &[], Re5DownloadWorker::Reported(None), |_| false).can_observe());
    }

    #[test]
    fn w116_downloads_transition_paints_neutral_and_preserves_exact_empty_golden() {
        use super::super::steam_skin_views as ssv;
        use egui::Shape;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 520.0));
        let top_rect = Rect::from_min_size(screen.min, vec2(screen.width(), ssv::DOWNLOADS_BANNER_HEIGHT_CSS));
        let ctx = egui::Context::default();
        let paint_top = |top: Re5DownloadTop<'_>, golden: bool| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                if golden {
                    ssv::paint_downloads_idle_top_section(ui.painter(), top_rect, 1.0);
                } else {
                    result = paint_re5_download_top_base(ui.painter(), top_rect, top, 1.0, i18n::Lang::English);
                }
            });
            out.textures_delta.clear();
            assert!(result.is_none(), "unowned top must never grant input or an app hero");
            out.shapes
        };
        let empty = re5_download_top(&[], &[], Re5DownloadWorker::Reported(None), |_| false);
        let transition = re5_download_top(&[], &[], Re5DownloadWorker::Reported(Some(42)), |_| false);
        assert_eq!(paint_top(empty, false), paint_top(empty, true), "the existing Empty artwork is unchanged");
        let shapes = paint_top(transition, false);
        assert!(shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
            if r.rect == top_rect && r.fill == ssv::STEAM_BG_DEEP)));
        assert!(shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m) if m.vertices.len() == 6)));
        assert!(!shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m) if m.vertices.len() > 6)),
            "no idle radial glow or transfer graph");
        let texts: Vec<_> = shapes.iter().filter_map(|s| match &s.shape {
            Shape::Text(t) => Some(t.galley.job.text.as_str()), _ => None,
        }).collect();
        assert_eq!(texts, ["Getting download status…"]);
        assert_eq!(re5_download_transition_label(i18n::Lang::SimplifiedChinese), "正在获取下载状态…");
        for lang in i18n::Lang::ALL {
            assert!(!re5_download_transition_label(lang).is_empty());
        }
        let render_upcoming = |top| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                paint_re5_download_empty_upcoming(ui.painter(), top, 24.0, 300.0, 852.0, 1.0);
            });
            out.textures_delta.clear();
            out.shapes
        };
        let label = i18n::steam_loc_or("#Downloads_NoTransfers", "There are no downloads in the queue");
        assert!(render_upcoming(empty).iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text == label)));
        assert!(!render_upcoming(transition).iter().any(|s| matches!(&s.shape, Shape::Text(_))),
            "uncertain top must not also claim a settled empty queue");
        assert!(re5_downloads_frame_observable(empty, true, false, false));
        assert!(!re5_downloads_frame_observable(transition, true, false, false));
    }

    #[test]
    fn w116_downloads_transition_reacquires_hero_only_from_current_worker_and_real_receipt() {
        use model::DownloadPhase::Downloading;
        use egui::Shape;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 480.0));
        let rect = Rect::from_min_size(screen.min, vec2(screen.width(), 240.0));
        let job = |app_id, paused| model::DownloadStatus {
            app_id, phase: Downloading, paused, downloaded: 24, download_total: 128, ..Default::default()
        };
        let late_old = job(42, false);
        let current = job(77, false);
        let paused = job(77, true);
        let ambiguous = [late_old.clone(), current.clone()];
        let paint_frame = |top: Re5DownloadTop<'_>, covered: bool, expected_hero: Option<AppId>| {
            let mut observed = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                if covered { ui.disable(); }
                observed = paint_re5_download_top_base(ui.painter(), rect, top, 1.0, i18n::Lang::English)
                    .map(|hero| match hero {
                        Re5DownloadHero::Transfer(d) => d.app_id,
                        Re5DownloadHero::Pending(id) => id,
                    });
                if covered {
                    assert!(!re5_downloads_frame_observable(top, ui.is_enabled(), false, false));
                }
            });
            out.textures_delta.clear();
            let is_transition = matches!(top, Re5DownloadTop::Transition);
            assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == "Getting download status…")), is_transition);
            assert_eq!(observed, expected_hero);
            if is_transition {
                assert!(!re5_downloads_frame_observable(top, true, false, false));
                assert!(top.app_id().is_none());
                assert!(top.transfer().is_none());
            }
        };
        paint_frame(re5_download_top(&[], &[], Re5DownloadWorker::Reported(Some(42)), |_| false), false, None);
        paint_frame(re5_download_top(std::slice::from_ref(&late_old), &[], Re5DownloadWorker::Reported(Some(42)), |_| true), false, Some(42));
        // Worker changes before the late progress for the prior app disappears.
        paint_frame(re5_download_top(std::slice::from_ref(&late_old), &[], Re5DownloadWorker::Reported(Some(77)), |_| false), false, None);
        paint_frame(re5_download_top(&ambiguous, &[], Re5DownloadWorker::Untracked, |_| true), false, None);
        paint_frame(re5_download_top(std::slice::from_ref(&late_old), &[], Re5DownloadWorker::Reported(None), |_| false), true, None);
        paint_frame(re5_download_top(std::slice::from_ref(&current), &[], Re5DownloadWorker::Reported(Some(77)), |_| true), true, Some(77));
        let fresh = re5_download_top(std::slice::from_ref(&current), &[], Re5DownloadWorker::Reported(Some(77)), |_| true);
        paint_frame(fresh, false, Some(77));
        assert!(re5_downloads_frame_observable(fresh, true, false, false));
        paint_frame(re5_download_top(std::slice::from_ref(&paused), &[], Re5DownloadWorker::Reported(Some(77)), |_| false), false, None);
        paint_frame(re5_download_top(std::slice::from_ref(&paused), &[], Re5DownloadWorker::Reported(Some(77)), |_| true), false, Some(77));
        let pending = re5_download_top(&[], &[91, 92], Re5DownloadWorker::Reported(None), |_| false);
        paint_frame(pending, false, Some(91));
        assert!(pending.transfer().is_none());
        assert!(!re5_downloads_frame_observable(pending, true, false, false));
    }

    #[test]
    fn w115_downloads_remote_unknown_is_not_a_measured_empty_list() {
        assert_eq!(DOWNLOADS_REMOTE_TARGETS, None);
        assert_eq!(DownloadFooter::default().remote_clients, None);
        assert!(!re5_download_remote_management(None));
        assert!(!re5_download_remote_management(Some(0)));
        assert!(re5_download_remote_management(Some(1)));
    }

    #[test]
    fn w112_failed_update_requires_unique_live_copy_not_just_app_or_retry_icon() {
        use std::path::PathBuf;
        let game = model::InstalledGame {
            app_id: 5, name: "App".into(), install_dir: "one/steamapps/common/App".into(), library: "one".into(),
            size_on_disk: 0, last_update_bytes: None, last_updated: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::UpdateRequired,
        };
        let mut failed = model::DownloadStatus { phase: model::DownloadPhase::Failed, app_id: 5,
            install_dir: Some(game.install_dir.clone()), error: Some("network".into()), ..Default::default() };
        let update = |id, lib: &str| (id, String::new(), 0, PathBuf::from(lib), true);
        let games = std::slice::from_ref(&game);
        assert_eq!(re5_failed_copy_update(&failed, games, &[update(5, "two"), update(5, "one")]), Some(1));
        assert_eq!(re5_failed_copy_update(&failed, games, &[update(6, "one"), update(5, "two")]), None);
        assert_eq!(re5_failed_copy_update(&failed, games, &[update(5, "one"), update(5, "one")]), None);
        assert_eq!(re5_failed_copy_update(&failed, &[game.clone(), game.clone()], &[update(5, "one")]), None);
        failed.error = Some("Download cancelled.".into());
        assert_eq!(re5_failed_copy_update(&failed, games, &[update(5, "one")]), None);
        failed.error = None;
        failed.install_dir = None;
        assert_eq!(re5_failed_copy_update(&failed, games, &[update(5, "one")]), None);
    }

    #[test]
    fn re5_download_completion_does_not_borrow_a_date_from_another_copy_or_app() {
        let dir = std::path::PathBuf::from("one/common/game");
        let g = model::InstalledGame {
            app_id: 44, name: "Game".into(), install_dir: dir.clone(), library: "one".into(),
            size_on_disk: 200, last_update_bytes: Some(200), last_updated: Some(1000),
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let d = model::DownloadStatus { phase: model::DownloadPhase::Done, app_id: 44, downloaded: 200,
            install_dir: Some(dir), ..Default::default() };
        assert_eq!(re5_download_completion_time(std::slice::from_ref(&g), &d), Some(1000));
        let stale = model::InstalledGame { install_dir: "two/common/game".into(), ..g.clone() };
        let other = model::InstalledGame { app_id: 45, ..g.clone() };
        assert_eq!(re5_download_completion_time(&[stale, other], &d), None);
        assert_eq!(re5_download_completion_time(&[g.clone(), g], &d), None);
    }

    #[test]
    fn steam_views_scale_ignores_fps_high_contrast_and_respects_accessibility_high_contrast() {
        use super::super::system::accessibility::AccessibilityConfig;

        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let mut prefs = crate::app::Prefs::default();
        prefs.fps_high_contrast = true;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let raw_scale = 1.767_f32;
        let expected_css = 1.42_f32;

        let mut bp = BigPicture::default();
        bp.settings.set_accessibility_for_test(AccessibilityConfig {
            high_contrast: false,
            ui_text_scale_pct: 100,
            ..Default::default()
        });
        assert!(prefs.fps_high_contrast);
        assert!(!is_high_contrast(&mut bp));

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let clamped = steam_views_scale_for(&mut bp, ui, raw_scale);
            assert!(
                (clamped - expected_css).abs() < 1e-3,
                "fps_high_contrast=true must not bypass 1.42x clamp: got {clamped} vs {expected_css}"
            );

            bp.settings.set_accessibility_for_test(AccessibilityConfig {
                high_contrast: true,
                ui_text_scale_pct: 100,
                ..Default::default()
            });
            assert!(is_high_contrast(&mut bp));
            let explicit_hc = steam_views_scale_for(&mut bp, ui, raw_scale);
            assert!(
                (explicit_hc - raw_scale).abs() < 1e-3,
                "accessibility.high_contrast=true must respect explicit scale: got {explicit_hc}"
            );

            bp.settings.set_accessibility_for_test(AccessibilityConfig {
                high_contrast: false,
                ui_text_scale_pct: 125,
                ..Default::default()
            });
            let explicit_text = steam_views_scale_for(&mut bp, ui, raw_scale);
            assert!(
                (explicit_text - raw_scale).abs() < 1e-3,
                "non-100% text scale must respect explicit scale: got {explicit_text}"
            );
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w112_schedule_reports_civil_hours_not_job_times() {
        for (range, from, to) in [((22, 6), "22:00", "06:00"), ((3, 7), "03:00", "07:00")] {
            let header = re5_schedule_header(true, Some(range));
            assert!(header.find(from).zip(header.find(to)).is_some_and(|(a, b)| a < b));
            assert!(!re5_schedule_header(false, Some(range)).contains(from));
        }
        assert_eq!(re5_schedule_header(true, Some((0, 0))), t!("Equal hours block all new automatic updates."));
        assert!(!re5_schedule_header(true, Some((25, 1))).contains("25:00"));
        assert!(!re5_schedule_header(true, None).contains(":00"));
    }

    #[test]
    fn w112_idle_queue_head_does_not_offer_a_second_start() {
        use super::super::steam_skin_views::DownloadActionIcon as Icon;
        assert_eq!(re5_pending_row_icon(false), Icon::Inspect);
        assert_eq!(re5_pending_row_icon(true), Icon::DownloadTray);
        assert_eq!(re5_held_summaries(i18n::Lang::SimplifiedChinese), ("版本变更，待复核", "已跳过的自动更新"));
    }

    #[test]
    fn w113_queue_head_without_primary_inspects_even_while_another_game_downloads() {
        use super::super::steam_skin_views::DownloadActionIcon as Icon;
        // X may be active; Y is pending[0], with no move-to-top action.
        for active in [false, true] {
            let mut row = Re5DownloadRow::new(Id::unique(("w113-pending", active)), Some(42), "Y".into(), String::new());
            if active {
                row.right_status = Re5DownloadRightStatus::Text {
                    text: "Next".into(), error: false,
                };
            }
            row.option(Re5DownloadAction::Details(42), "Details");
            row.icon = re5_pending_row_icon(row.primary.is_some());
            assert_eq!(row.icon, Icon::Inspect);
            assert!(row.primary.is_none());
            assert!(re5_download_row_opens_options(&row, true, false));
            assert!(!re5_download_row_opens_options(&row, false, false));

            // A later pending row has a real move-to-top action. A activates it.
            row.primary = Some((Re5DownloadAction::Move(1, 0), "Download now".into()));
            row.icon = re5_pending_row_icon(row.primary.is_some());
            assert_eq!(row.icon, Icon::DownloadTray);
            assert!(!re5_download_row_opens_options(&row, true, false));
            assert_eq!(row.primary.as_ref().map(|(action, _)| *action), Some(Re5DownloadAction::Move(1, 0)));
        }
        assert_eq!(re5_held_summaries(i18n::Lang::SimplifiedChinese), ("版本变更，待复核", "已跳过的自动更新"));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w112_held_jobs_and_skip_keep_independent_rows_counts_and_tickets() {
        use client::download::held::Action;
        use super::super::steam_skin_views::{download_section_visible, DownloadActionIcon as Icon};
        let visit = 17;
        let app = 340580;
        let row = |id| Re5DownloadRow::new(re5_held_row_key(7, visit, id), Some(app), "Game".into(), String::new());
        let (mut jobs, mut policies) = (Vec::new(), Vec::new());

        // A policy alone is visible without creating an Unscheduled section or a transfer count.
        re5_push_held_card(&mut jobs, &mut policies, row(90), None, false, 900,
            [(Action::AskEnable, "Resume automatic updates")]);
        assert!(!download_section_visible(2, jobs.len()));
        assert!(download_section_visible(4, policies.len()));
        assert_eq!(re5_download_heading(4, &policies).1, None);
        assert_eq!(policies[0].icon, Icon::Inspect);
        assert!(policies[0].primary.is_none());
        assert!(matches!(&policies[0].right_status, Re5DownloadRightStatus::Text { text, error: false }
            if text == re5_held_summaries(i18n::language()).1));

        let version = re5_held_summaries(i18n::language()).0;
        re5_push_held_card(&mut jobs, &mut policies, row(41), Some((version.into(), false)), false,
            410, [(Action::Review, "Review location")]);
        assert_eq!(re5_download_heading(2, &jobs).1, Some(1)); // QA074: version + skip_auto
        assert_eq!(policies.len(), 1);
        assert!(matches!(&jobs[0].right_status, Re5DownloadRightStatus::Text { text, error: false } if text == version));
        re5_push_held_card(&mut jobs, &mut policies, row(42), Some(("Paused".into(), false)), false,
            420, [(Action::Review, "Review location")]);
        assert_eq!(re5_download_heading(2, &jobs).1, Some(2));
        assert_eq!(jobs[0].app, jobs[1].app);
        assert_eq!(jobs[0].app, policies[0].app);
        assert_ne!(jobs[0].key, jobs[1].key);
        assert_ne!(jobs[0].key, policies[0].key);
        assert!(re5_held_menu_command(Some(&jobs[0]), 410, Action::Review, visit, visit).is_some());
        assert!(re5_held_menu_command(Some(&jobs[1]), 420, Action::Review, visit, visit).is_some());
        assert!(re5_held_menu_command(Some(&jobs[1]), 410, Action::Review, visit, visit).is_none());
        assert!(re5_held_menu_command(Some(&policies[0]), 410, Action::Review, visit, visit).is_none());
        assert!(re5_held_menu_command(Some(&policies[0]), 900, Action::Enable, visit, visit).is_none());

        // The same stable focus row after AskEnable carries a fresh ticket, not a job command.
        let mut confirming = Vec::new();
        re5_push_held_card(&mut jobs, &mut confirming, row(90), None, false, 901,
            [(Action::Back, "Back"), (Action::Enable, "Resume automatic updates")]);
        let current = Some(&confirming[0]);
        assert_eq!(confirming[0].key, policies[0].key);
        assert!(re5_held_menu_command(current, 900, Action::Enable, visit, visit).is_none());
        assert!(re5_held_menu_command(current, 901, Action::Enable, visit, visit + 1).is_none());
        assert!(re5_held_menu_command(current, 901, Action::Confirm, visit, visit).is_none());
        assert!(matches!(re5_held_menu_command(current, 901, Action::Enable, visit, visit),
            Some(client::Command::HeldDownload { ticket: 901, visit: 17, action: Action::Enable })));
        assert_eq!(jobs.len(), 2);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn re5_held_download_row_icon_matches_the_actual_human_capability() {
        use client::download::held::Action;
        use super::super::steam_skin_views::DownloadActionIcon as Icon;
        assert_eq!(re5_held_download_row_icon(true, [Action::Review, Action::AskRemove]), Icon::Reload);
        assert_eq!(re5_held_download_row_icon(false, [Action::Review]), Icon::DownloadTray);
        assert_eq!(re5_held_download_row_icon(true, [Action::Back, Action::Confirm]), Icon::DownloadTray);
        assert_eq!(re5_held_download_row_icon(true, [Action::Reconnect { generation: 1 }]), Icon::Inspect);
        assert_eq!(re5_held_download_row_icon(false, [Action::AskEnable]), Icon::Inspect);
        assert_eq!(re5_held_download_row_icon(false, [Action::Back, Action::Enable]), Icon::Inspect);
        assert_eq!(re5_held_download_row_icon(true, [Action::AskRemove]), Icon::Inspect);
        assert_eq!(re5_held_download_row_icon(true, [Action::Back, Action::Remove]), Icon::Inspect);
        assert_eq!(re5_held_download_row_icon(true, []), Icon::Inspect);
    }

    #[test]
    fn re8_downloads_pure_byte_subtitles_active_bars_focused_3d4450_and_paused_right_col() {
        use super::super::steam_skin_views as ssv;

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            // Pure byte subtitles ONLY — zero invented prefixes.
            assert_eq!(re5_download_update_bytes_subtitle(0), "");
            let upd = re5_download_update_bytes_subtitle(2_900_000_000);
            assert!(!upd.contains("有可用更新") && !upd.contains("待处理的下载") && !upd.contains("缓存版本"), "unexpected prefix: {upd}");
            let prog = re5_download_pure_bytes_subtitle(1_500_000, 91_000_000);
            assert!(prog.starts_with("已下载 ") && prog.contains('/'), "expected #Downloads_DownloadedBytesInProgress: {prog}");

            // Active dual Network + Disk bars mapping.
            let active = model::DownloadStatus {
                app_id: 48000,
                phase: model::DownloadPhase::Downloading,
                downloaded: 25_000_000,
                download_total: 100_000_000,
                disk_done: 20_000_000,
                disk_total: 100_000_000,
                speed: 12_000_000,
                disk_speed: 24_000_000,
                ..Default::default()
            };
            let (net_bar, disk_bar, fallback) = re5_download_active_bars(&active);
            assert!(fallback.is_none());
            let nb = net_bar.expect("network bar");
            assert_eq!(nb.label, "正在下载数据");
            assert!(nb.bytes_text.contains('/'));
            let db = disk_bar.expect("disk bar");
            assert_eq!(db.label, "正在安装文件");
            assert_eq!(db.percent, 20);

            // Focused queue row uses solid #3D4450 (r=2px) + #FFFFFF 36x36 button + right-col paused mini-bar + vector SVG.
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1353.5, 761.5));
            let row_key = Id::unique("re8-paused-row-test");
            let mut row = Re5DownloadRow::new(row_key, None, "LIMBO".into(), prog.clone());
            row.icon = ssv::DownloadActionIcon::Play;
            row.right_status = Re5DownloadRightStatus::PausedBar {
                label: i18n::steam_loc_or("#Downloads_State_Paused", "Paused"),
                percent: 28,
            };
            let mut bp = BigPicture::default();
            bp.focus.current = Some(row_key);
            let layout = re5_download_row_layout(0.0, screen.width(), 376.0, 1.0);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let _ = re5_download_row(&mut bp, ui, layout, &row, 1.0, true, false);
            });
            out.textures_delta.clear();
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape,
                egui::Shape::Rect(r) if r.rect == layout.row && r.fill == ssv::DOWNLOADS_FOCUS_ROW_BG)));
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape,
                egui::Shape::Rect(r) if r.rect == layout.action && r.fill == Color32::WHITE)));
            let texts: Vec<&str> = out.shapes.iter().filter_map(|sh| match &sh.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            assert!(texts.contains(&"LIMBO"));
            assert!(texts.contains(&prog.as_str()));
            assert!(texts.contains(&"已暂停"));
            assert!(texts.contains(&"28%"));
            assert!(!texts.iter().any(|t| t.contains('⬇') || t.contains('ⓘ') || t.contains('▶')));
        });
    }

    #[test]
    fn w25_download_review_paginates_whole_lines_and_resets_exact_review() {
        let pages = re5_review_page_offsets((0..6).map(|line| (line as f32 * 19.0, line as f32 * 19.0 + 18.0)), 39.0);
        assert_eq!(pages, [0.0, 38.0, 76.0]);
        assert!(re5_review_page_offsets([(0.0, 18.0)], 17.0).is_empty());
        let row_key = re5_held_row_key(12, 7, 1);
        let mut row = Re5DownloadRow::new(row_key, Some(17), "Fixture".into(), String::new());
        row.option(Re5DownloadAction::Manage(17), "Confirm and queue");
        let menu = Re5DownloadMenu { target: row_key, opened: 100, last_seen: 100 };
        let text = "Versions 1 to 2\n/fixture/library/long/subdirectory/";
        let layout = (400.0, 39.0, 1.5, 0);
        let mut review = Re5DownloadReview::current(None, menu, text, &row, layout);
        for page in 1..pages.len() {
            review.shown_frame = Some(104);
            review.change_page(1, pages.len());
            assert_eq!(review.page, page);
            assert!(!review.ready(pages.len(), 104));
        }
        review.shown_frame = Some(105);
        assert!(!review.ready(pages.len(), 105));
        assert!(review.ready(pages.len(), 106));
        assert!(Re5DownloadReview::current(Some(review.clone()), menu, text, &row, layout)
            .ready(pages.len(), 106));

        for reset in [
            Re5DownloadReview::current(Some(review.clone()), menu, "new revision of the same ticket", &row, layout),
            Re5DownloadReview::current(Some(review.clone()), Re5DownloadMenu { opened: 106, ..menu }, text, &row, layout),
            Re5DownloadReview::current(Some(review.clone()), Re5DownloadMenu {
                target: re5_held_row_key(12, 8, 1), ..menu
            }, text, &row, layout),
            Re5DownloadReview::current(Some(review.clone()), menu, text, &row, (375.0, 39.0, 1.5, 1)),
        ] {
            assert_eq!(reset.page, 0);
            assert_eq!(reset.shown_frame, None);
            assert!(!reset.ready(pages.len(), 106));
        }
        // A different available action (or native ticket) must not inherit the review.
        row.options.clear();
        row.option(Re5DownloadAction::Manage(18), "Confirm and queue");
        let reset = Re5DownloadReview::current(Some(review), menu, text, &row, layout);
        assert_eq!((reset.page, reset.shown_frame), (0, None));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w25_download_review_rejects_new_ticket_on_the_same_held_row() {
        use client::download::held::Action;
        let key = re5_held_row_key(12, 7, 1);
        let mut row = Re5DownloadRow::new(key, Some(17), "Fixture".into(), String::new());
        row.option(Re5DownloadAction::Held(30, Action::Confirm), "Confirm and queue");
        let menu = Re5DownloadMenu { target: key, opened: 100, last_seen: 100 };
        let layout = (400.0, 39.0, 1.5, 0);
        let mut review = Re5DownloadReview::current(None, menu, "unchanged", &row, layout);
        review.shown_frame = Some(101);
        assert!(review.ready(1, 102));
        row.options[0].0 = Re5DownloadAction::Held(31, Action::Confirm);
        let updated = Re5DownloadReview::current(Some(review), menu, "unchanged", &row, layout);
        assert!(!updated.ready(1, 102));
        assert!(re5_held_menu_command(Some(&row), 30, Action::Confirm, 7, 7).is_none());
        assert!(re5_held_menu_command(Some(&row), 31, Action::Confirm, 7, 8).is_none());
        assert!(re5_held_menu_command(Some(&row), 31, Action::Confirm, 7, 7).is_some());
    }

    #[test]
    fn w25_download_review_wheel_consumes_once_without_using_inertial_tail() {
        use egui::{Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase};
        let wheel = |unit, delta, phase, source, modifiers| egui::Event::MouseWheel {
            unit, delta, phase, source, modifiers,
        };
        let mut input = egui::InputState::default();
        let options = egui::InputOptions::default();
        input.smooth_scroll_delta = vec2(12.0, -6.0);
        input.events = vec![
            wheel(MouseWheelUnit::Line, vec2(2.0, -1.0), TouchPhase::Move, MouseWheelSource::Wheel, Modifiers::NONE),
            wheel(MouseWheelUnit::Point, vec2(0.0, 3.0), TouchPhase::Move, MouseWheelSource::Unknown, Modifiers::NONE),
            wheel(MouseWheelUnit::Point, vec2(0.0, 90.0), TouchPhase::Move, MouseWheelSource::Wheel, Modifiers::SHIFT),
            wheel(MouseWheelUnit::Point, vec2(0.0, 90.0), TouchPhase::Move, MouseWheelSource::Wheel, Modifiers::CTRL),
            wheel(MouseWheelUnit::Point, vec2(0.0, 90.0), TouchPhase::Move, MouseWheelSource::Momentum, Modifiers::NONE),
            wheel(MouseWheelUnit::Point, vec2(0.0, 90.0), TouchPhase::End, MouseWheelSource::Trackpad, Modifiers::NONE),
        ];
        assert_eq!(take_re5_download_review_wheel_y(&mut input, options), 3.0 - options.line_scroll_speed);
        assert_eq!(input.smooth_scroll_delta, vec2(12.0, 0.0));
        assert_eq!(input.events.len(), 5);
        assert!(matches!(input.events.first(), Some(egui::Event::MouseWheel { delta, .. }) if *delta == vec2(2.0, 0.0)));
        assert_eq!(take_re5_download_review_wheel_y(&mut input, options), 0.0);
        input.events.clear();
        input.smooth_scroll_delta.y = -4.0;
        assert_eq!(take_re5_download_review_wheel_y(&mut input, options), 0.0);
        assert_eq!(input.smooth_scroll_delta, vec2(12.0, 0.0));
        input.events.push(wheel(MouseWheelUnit::Point, vec2(7.0, 0.0), TouchPhase::Move, MouseWheelSource::Unknown, Modifiers::ALT));
        assert_eq!(take_re5_download_review_wheel_y(&mut input, options), 7.0);
        assert!(input.events.is_empty());
    }

    #[test]
    fn w25_long_download_review_uses_fixed_actions_and_requires_new_a_after_last_page() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(660.0, 420.0));
        let key = re5_held_row_key(12, 7, 1);
        let mut row = Re5DownloadRow::new(key, Some(17), "Synthetic review".into(), String::new());
        row.detail = Some((1..=12).map(|version| format!(
            "Version {version}\n/fixture/library/{}", "long-folder-name/".repeat(13),
        )).collect::<Vec<_>>().join("\n"));
        let confirm = Re5DownloadAction::Manage(17);
        row.option(confirm, "Confirm and queue");
        let mut bp = BigPicture::default();
        let mut opened = None;
        let mut render = |control: (&'static str, usize), press| {
            let mut result = None;
            let _ = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let at = *opened.get_or_insert(frame);
                bp.focus.current = Some(key.with((control.0, control.1, at)));
                bp.focus.begin(ui, None, press);
                let menu = Re5DownloadMenu { target: key, opened: at, last_seen: frame };
                let action = re5_download_menu_ui(&mut bp, ui, false, 1.5, &row, menu, false, |_| false, |_| false);
                let state = ui.data(|d| d.get_temp::<Re5DownloadReview>(re5_download_review_key(false)));
                result = Some((action, state.map(|r| r.page)));
            });
            result.unwrap()
        };
        let no_action = (Re5DownloadMenuOutcome::Open, None);
        let next = ("review-page", 1);
        let action = ("options", 1);
        assert_eq!(render(action, true), (no_action, Some(0)));
        let mut page = 0;
        for _ in 0..64 {
            let (actual, next_page) = render(next, true);
            assert_eq!(actual, no_action, "a page turn cannot dispatch");
            let next_page = next_page.unwrap();
            if next_page == page { break; }
            assert_eq!(next_page, page + 1);
            assert_eq!(render(action, true), (no_action, Some(next_page)),
                "an A in the first painted frame of any page cannot dispatch");
            page = next_page;
        }
        assert!(page >= 2, "the long multi-version fixture must span several pages at 150%");
        assert_eq!(render(action, true), ((Re5DownloadMenuOutcome::Close, Some(confirm)), None));
    }

    #[test]
    fn w110_downloads_held_menu_steps_keep_stable_key_no_duplicate_back_and_guard_same_frame_a() {
        use super::super::focus::Dir;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let owner = 76561198286290698_u64;
        let visit_id = 11_u64;
        let row_id = 42_u64;
        // Row key is anchored on stable `row_id`, never rotating tickets.
        let key_step1 = re5_held_row_key(owner, visit_id, row_id);
        let key_step2 = re5_held_row_key(owner, visit_id, row_id);
        assert_eq!(key_step1, key_step2);
        assert_ne!(key_step1, re5_held_row_key(owner, visit_id, row_id + 1));

        // Simulate Review -> Confirm and AskRemove -> Remove using Re5DownloadMenu UI + transition.
        let mut bp = BigPicture::default();
        bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);

        // Step 1 (Idle): [Review location, Remove task] -> 1 prepended Back at i=0.
        let mut idle_row = Re5DownloadRow::new(key_step1, Some(391540), "Undertale".into(), "Downloads on hold".into());
        idle_row.detail = Some("Saved task\n/home/armada/.local/share/Steam".into());
        idle_row.option(Re5DownloadAction::Resume(391540), "Review location");
        idle_row.option(Re5DownloadAction::Stop(391540, true, false), "Remove task");
        let idle_entries = re5_download_menu_entries(&idle_row, false);
        assert_eq!(idle_entries.len(), 3);
        assert_eq!(idle_entries.iter().filter(|(_, label)| *label == t!("Back")).count(), 1);

        // Step 2a (Review): explicit Back already in row.options -> ZERO duplicate Back.
        let mut review_row = Re5DownloadRow::new(key_step2, Some(391540), "Undertale".into(), "Downloads on hold".into());
        review_row.detail = Some("Check the drive and folder.\n/home/armada/.local/share/Steam/steamapps/common/Undertale".into());
        review_row.option(Re5DownloadAction::Details(391540), t!("Back"));
        review_row.option(Re5DownloadAction::Manage(391540), "Confirm and queue");
        let review_entries = re5_download_menu_entries(&review_row, true);
        assert_eq!(review_entries.len(), 2);
        assert_eq!(review_entries.iter().filter(|(_, label)| *label == t!("Back")).count(), 1);

        // Step 2b (Removing): explicit Back already in row.options -> ZERO duplicate Back.
        let mut remove_row = Re5DownloadRow::new(key_step2, Some(391540), "Undertale".into(), "Downloads on hold".into());
        remove_row.detail = Some("Remove the task and keep its files?\n/home/armada/.local/share/Steam".into());
        remove_row.option(Re5DownloadAction::Details(391540), t!("Back"));
        remove_row.option(Re5DownloadAction::Stop(391540, false, false), "Remove task");
        let remove_entries = re5_download_menu_entries(&remove_row, true);
        assert_eq!(remove_entries.len(), 2);
        assert_eq!(remove_entries.iter().filter(|(_, label)| *label == t!("Back")).count(), 1);

        let stays_open = |a| matches!(a, Some(Re5DownloadAction::Resume(_) | Re5DownloadAction::Stop(_, true, _)));
        let is_back = |a| matches!(a, Some(Re5DownloadAction::Details(_)));

        // Run egui frames covering BOTH Review -> Confirm AND AskRemove -> Remove progressions.
        let mut menu: Option<Re5DownloadMenu> = None;
        let mut confirmed_action: Option<Re5DownloadAction> = None;
        let mut removed_action: Option<Re5DownloadAction> = None;
        let mut advanced_frame = 0_u64;
        for step in 0..13 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                match step {
                    // --- Flow 1: Review -> Confirm ---
                    0 => {
                        menu = Some(Re5DownloadMenu { target: key_step1, opened: frame, last_seen: frame });
                        bp.focus.current = Some(key_step1.with(("options", 0usize, frame)));
                        bp.focus.begin(ui, None, true); // Same-frame A must not activate.
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                    }
                    1 => {
                        bp.focus.begin(ui, Some(Dir::Down), false);
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                    }
                    2 => {
                        bp.focus.begin(ui, None, true); // Activate Review location.
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!(outcome, Re5DownloadMenuOutcome::Advance);
                        assert_eq!(action, Some(Re5DownloadAction::Resume(391540)));
                        let (next_menu, next_focus, next_action) =
                            re5_download_menu_transition(key_step1, menu.unwrap(), frame, outcome, action);
                        let kept = next_menu.expect("menu stays open in-place after Review");
                        assert_eq!(kept.target, key_step2);
                        assert_eq!(kept.opened, frame);
                        advanced_frame = frame;
                        assert_eq!(next_focus, Some(key_step2.with(("options", 0usize, frame))));
                        assert_eq!(next_action, Some(Re5DownloadAction::Resume(391540)));
                        menu = next_menu;
                        bp.focus.current = next_focus;
                        // Same-frame guard on an isolated Focus: opened == frame blocks A bleed-through.
                        let mut guard_bp = BigPicture::default();
                        guard_bp.focus.current = Some(key_step2.with(("options", 1usize, frame)));
                        guard_bp.focus.begin(ui, None, true);
                        let (same_frame_outcome, same_frame_action) = re5_download_menu_ui(
                            &mut guard_bp, ui, false, 1.0, &review_row, kept, true, is_back, |_| false,
                        );
                        assert_eq!((same_frame_outcome, same_frame_action), (Re5DownloadMenuOutcome::Open, None));
                    }
                    3 => {
                        // Repaint frame renders Step::Review with refreshed opened; focus settles on Back (i=0).
                        assert_eq!(menu.unwrap().opened, advanced_frame);
                        bp.focus.begin(ui, None, false);
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &review_row, menu.unwrap(), true, is_back, |_| false,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                        assert_eq!(bp.focus.current, Some(key_step2.with(("options", 0usize, advanced_frame))));
                    }
                    4 => {
                        // Move Down to Confirm and queue (i=1).
                        bp.focus.begin(ui, Some(Dir::Down), false);
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &review_row, menu.unwrap(), true, is_back, |_| false,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                        assert_eq!(bp.focus.current, Some(key_step2.with(("options", 1usize, advanced_frame))));
                    }
                    5 => {
                        // Activate Confirm and queue -> menu closes and focus returns to stable row key.
                        bp.focus.begin(ui, None, true);
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &review_row, menu.unwrap(), true, is_back, |_| false,
                        );
                        assert_eq!(outcome, Re5DownloadMenuOutcome::Close);
                        assert_eq!(action, Some(Re5DownloadAction::Manage(391540)));
                        let (next_menu, next_focus, next_action) =
                            re5_download_menu_transition(key_step2, menu.unwrap(), frame, outcome, action);
                        assert!(next_menu.is_none());
                        assert_eq!(next_focus, Some(key_step2));
                        menu = next_menu;
                        bp.focus.current = next_focus;
                        confirmed_action = next_action;
                    }
                    // --- Flow 2: AskRemove -> Remove ---
                    6 => {
                        menu = Some(Re5DownloadMenu { target: key_step1, opened: frame, last_seen: frame });
                        bp.focus.current = Some(key_step1.with(("options", 0usize, frame)));
                        bp.focus.begin(ui, None, false);
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                    }
                    7 => {
                        bp.focus.begin(ui, Some(Dir::Down), false); // -> Review location (i=1)
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                    }
                    8 => {
                        bp.focus.begin(ui, Some(Dir::Down), false); // -> Remove task / AskRemove (i=2)
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                    }
                    9 => {
                        bp.focus.begin(ui, None, true); // Activate AskRemove -> stays open in-place.
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &idle_row, menu.unwrap(), false,
                            |_| false, stays_open,
                        );
                        assert_eq!(outcome, Re5DownloadMenuOutcome::Advance);
                        assert_eq!(action, Some(Re5DownloadAction::Stop(391540, true, false)));
                        let (next_menu, next_focus, next_action) =
                            re5_download_menu_transition(key_step1, menu.unwrap(), frame, outcome, action);
                        let kept = next_menu.expect("menu stays open in-place after AskRemove");
                        assert_eq!(kept.target, key_step2);
                        assert_eq!(kept.opened, frame);
                        advanced_frame = frame;
                        assert_eq!(next_focus, Some(key_step2.with(("options", 0usize, frame))));
                        assert_eq!(next_action, Some(Re5DownloadAction::Stop(391540, true, false)));
                        menu = next_menu;
                        bp.focus.current = next_focus;
                    }
                    10 => {
                        bp.focus.begin(ui, None, false); // Repaint Step::Removing -> focus on Back (i=0)
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &remove_row, menu.unwrap(), true, is_back, |_| false,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                        assert_eq!(bp.focus.current, Some(key_step2.with(("options", 0usize, advanced_frame))));
                    }
                    11 => {
                        bp.focus.begin(ui, Some(Dir::Down), false); // -> Remove task confirm (i=1)
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &remove_row, menu.unwrap(), true, is_back, |_| false,
                        );
                        assert_eq!((outcome, action), (Re5DownloadMenuOutcome::Open, None));
                        assert_eq!(bp.focus.current, Some(key_step2.with(("options", 1usize, advanced_frame))));
                    }
                    12 => {
                        bp.focus.begin(ui, None, true); // Confirm Remove -> menu closes, focus on row.key.
                        let (outcome, action) = re5_download_menu_ui(
                            &mut bp, ui, false, 1.0, &remove_row, menu.unwrap(), true, is_back, |_| false,
                        );
                        assert_eq!(outcome, Re5DownloadMenuOutcome::Close);
                        assert_eq!(action, Some(Re5DownloadAction::Stop(391540, false, false)));
                        let (next_menu, next_focus, next_action) =
                            re5_download_menu_transition(key_step2, menu.unwrap(), frame, outcome, action);
                        assert!(next_menu.is_none());
                        assert_eq!(next_focus, Some(key_step2));
                        menu = next_menu;
                        bp.focus.current = next_focus;
                        removed_action = next_action;
                    }
                    _ => {}
                }
            });
            out.textures_delta.clear();
        }
        assert!(menu.is_none());
        assert_eq!(confirmed_action, Some(Re5DownloadAction::Manage(391540)));
        assert_eq!(removed_action, Some(Re5DownloadAction::Stop(391540, false, false)));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w110_re5_held_actions_classify_explicit_back_and_in_place_steps() {
        use client::download::held::Action;
        let key = re5_held_row_key(7, 3, 99);
        let mut review_row = Re5DownloadRow::new(key, Some(3029110), "Lepton 11".into(), "Downloads on hold".into());
        review_row.option(Re5DownloadAction::Held(101, Action::Back), t!("Back"));
        review_row.option(Re5DownloadAction::Held(101, Action::Confirm), t!("Confirm and queue"));
        assert!(re5_download_menu_has_explicit_back(&review_row));
        assert_eq!(re5_download_menu_entries(&review_row, re5_download_menu_has_explicit_back(&review_row)).len(), 2);

        let mut remove_row = Re5DownloadRow::new(key, Some(3029110), "Lepton 11".into(), "Downloads on hold".into());
        remove_row.option(Re5DownloadAction::Held(102, Action::Back), t!("Back"));
        remove_row.option(Re5DownloadAction::Held(102, Action::Remove), t!("Remove task"));
        assert!(re5_download_menu_has_explicit_back(&remove_row));
        assert_eq!(re5_download_menu_entries(&remove_row, re5_download_menu_has_explicit_back(&remove_row)).len(), 2);

        for stay in [Action::Review, Action::AskRemove, Action::AskEnable] {
            assert!(re5_download_menu_stays_open(Some(Re5DownloadAction::Held(103, stay))));
        }
        for close in [Action::Confirm, Action::Remove, Action::Enable, Action::Back] {
            assert!(!re5_download_menu_stays_open(Some(Re5DownloadAction::Held(103, close))));
        }
    }
}



#[allow(clippy::too_many_arguments)]
fn downloads_button(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, at: egui::Pos2, min_w: f32,
    icon: Option<&str>, label: &str, kind: Kind, progress: Option<f32>,
) -> (Rect, Hit) {
    let (rect, hit) = button(bp, ui, f, id, at, min_w, icon, label, kind, progress);
    let qa_label = if label.is_empty() {
        if icon == Some(icons::CARET_UP) { t!("Move up") }
        else if icon == Some(icons::CARET_DOWN) { t!("Move down") }
        else { t!("Options") }
    } else { label };
    super::qa_state::record_focus_label(id, rect, qa_label);
    (rect, hit)
}

fn downloads(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let s = f.s;
    let mut y = top + DOWNLOADS_INSET * s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let steam_skin = is_steam_skin(ui.ctx());
    let reduced_motion = f.app.prefs.bigpicture_instant_menus || paint::is_reduced_motion_ctx(ui.ctx());
    let online = f.app.state.online();
    let mut active: Vec<model::DownloadStatus> = f.app.state.downloads.values().filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)).cloned().collect();
    active.sort_by_key(|d| d.app_id);
    // Only eight rows are rendered. Keep references until the visible IDs
    // are known so hidden paths, errors and transfer notes are never cloned.
    let mut history: Vec<_> = f.app.state.downloads.values()
        .filter(|d| matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)
            && !f.app.state.download_held(d.app_id))
        .collect();

    if steam_skin {
        history.sort_unstable_by_key(|d| d.app_id);
    } else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        download_queue::select_results(&mut history);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            if history.len() > 8 {
                history.select_nth_unstable_by_key(8, |d| d.app_id);
                history.truncate(8);
            }
            history.sort_unstable_by_key(|d| d.app_id);
        }
    }
    let completed: Vec<_> = history.into_iter().cloned().collect();
    let queue = f.app.state.download_queue.clone();
    let updates = with_library(f.app, f.actions, |lib, cx| lib.games_needing_update(cx)).unwrap_or_default();
    // Soundtracks are content, not games to update through the game pipeline.
    let updates: Vec<_> = updates
        .into_iter()
        .filter(|(id, ..)| !is_soundtrack_app(&f.app.state, &f.app.local, *id))
        .collect();

    if steam_skin {
        return steam_downloads(bp, ui, f, top, &active, &queue, &updates, &completed);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let clear = f.app.state.held.is_empty() && crate::builtin::downloads::held_ui::warning(&f.app.state.held).is_none();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let clear = true;
    if clear && active.is_empty() && queue.is_empty() && updates.is_empty() && completed.is_empty() {
        if empty(bp, ui, f, y, icons::DOWNLOAD, t!("Nothing is downloading"), t!("Games you install or update show up here."), Some((icons::BOOKS, t!("Go to your library")))) == Some(true) {
            bp.switch_tab(Tab::Library, f.now, true);
        }
        return 500.0 * s;
    }

    let p = ui.painter().clone();

    for (n, d) in active.iter().enumerate() {
        let id = d.app_id;
        let card = Rect::from_min_size(pos2(left, y), vec2(width, 210.0 * s));
        let (k, dy) = appear_motion(ui, bp, n, reduced_motion);
        let card = card.translate(vec2(0.0, dy * s));
        let c = paint::faded(ui, card.expand(30.0 * s), k);
        c.painter().rect_filled(card, paint::radius(18.0 * s), Color32::from_black_alpha(110));
        let art_w = (360.0 * s).min(width * 0.28);
        let art_r = Rect::from_min_size(card.min + vec2(18.0 * s, 18.0 * s), vec2(art_w, 174.0 * s));
        let art_rad = paint::radius(12.0 * s);
        if !w::paint_cover(&c, art_r, &art::header(id), art_rad) {
            paint::skeleton(&c, &f.t, art_r, art_rad);
        }
        let (title_fg, active_fg, paused_fg, meta_fg) = (f.t.text, f.t.accent, f.t.away, f.t.text_dim);
        let tx = art_r.right() + 28.0 * s;
        let cancel_label = t!("Cancel");
        let cancel_w = paint::pill_width(ui, true, cancel_label, s);
        let (pause_label, pause_icon) = if d.paused { (t!("Resume"), icons::PLAY) } else { (t!("Pause"), icons::STOP) };
        let pause_w = if d.verifying() { 0.0 } else { paint::pill_width(ui, true, pause_label, s).max(170.0 * s) + 14.0 * s };
        let right_reserve = (cancel_w + pause_w + 54.0 * s).max(240.0 * s);
        let text_w = (card.right() - tx - right_reserve).max(160.0 * s);
        let name = f.app.state.app_name(id).unwrap_or_default().to_string();
        paint::line(c.painter(), pos2(tx, art_r.top() + 4.0 * s), Align2::LEFT_TOP, &name, w::font_bold(28.0 * s), title_fg, text_w);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let status = i18n::tr_dyn(crate::builtin::downloads::held_ui::activity(d));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let status = if d.paused { t!("Paused").to_string() } else { i18n::tr_dyn(d.activity()) };
        c.painter().text(pos2(tx, art_r.top() + 48.0 * s), Align2::LEFT_TOP, status, w::font_medium(20.0 * s), if d.paused { paused_fg } else { active_fg });
        let (done, total) = d.shown();
        let bar = Rect::from_min_size(pos2(tx, art_r.top() + 94.0 * s), vec2(text_w, 12.0 * s));
        paint::bar(&c, &f.t, bar, d.fraction(), !d.paused);
        let rates = active_rate_text(f.app, f.actions, d, online);
        let line = format!("{} / {}  ·  {rates}", ui::bytes(done), ui::bytes(total));
        paint::line(c.painter(), pos2(tx, bar.bottom() + 14.0 * s), Align2::LEFT_TOP, &line, w::font(18.0 * s), meta_fg, text_w);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !crate::builtin::downloads::held_ui::active_controls(d, f.app.state.held.worker()) {
            bp.bg_want = bp.bg_want.or(Some(id));
            y += 210.0 * s + 22.0 * s;
            continue;
        }
        // Buttons on the right: register non-destructive Pause/Resume BEFORE Cancel so
        // default focus never lands on destructive Cancel.
        let cancel_x = card.right() - 26.0 * s - cancel_w;
        if !d.verifying() {
            let pause_btn_w = paint::pill_width(ui, true, pause_label, s).max(170.0 * s);
            let pause_id = Id::unique(("bp-dl-pause", id));
            let at = pos2(cancel_x - 14.0 * s - pause_btn_w, card.center().y - 36.0 * s);
            let (_, hit) = downloads_button(bp, &c, f, pause_id, at, pause_btn_w, Some(pause_icon), pause_label, Kind::Primary, None);
            if n == 0 {
                bp.preferred = Some(pause_id);
            }
            if hit.activated {
                f.app.client.send(if d.paused { Command::ResumeDownload { app_id: id } } else { Command::PauseDownload { app_id: id } });
            }
        }
        let (_, cancel) = downloads_button(bp, &c, f, Id::unique(("bp-dl-cancel", id, d.verifying())), pos2(cancel_x, card.center().y - 36.0 * s), cancel_w, Some(icons::X), cancel_label, Kind::Secondary, None);
        if cancel.activated {
            cancel_transfer(bp, ui, f, id, d.verifying());
        }
        bp.bg_want = bp.bg_want.or(Some(id));
        y += 210.0 * s + 22.0 * s;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if d.paused {
            if let Some(reason) = crate::builtin::downloads::held_ui::pause_error(&f.app.state.held, id) {
                y = paint::wrapped(&p, pos2(left, y), &reason, w::font(21.0 * s), f.t.away, width, 4).bottom() + 14.0 * s;
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::builtin::downloads::held_ui;
        let held = &f.app.state.held;
        if let Some(message) = held_ui::warning(held) {
            y = paint::wrapped(&p, pos2(left, y), message, w::font(22.0 * s), f.t.away, width, 4).bottom() + 14.0 * s;
            if held.unsaved && !held.unreadable {
                let (r, hit) = downloads_button(bp, ui, f, Id::unique("bp-save-downloads"), pos2(left, y), 170.0 * s,
                    Some(icons::REFRESH), t!("Retry saving"), Kind::Secondary, None);
                if hit.activated { f.app.client.send(Command::RetryQueueSave); }
                y = r.bottom() + 14.0 * s;
            }
        }
        if !held.is_empty() {
            heading(ui, f, &mut y, t!("Downloads on hold"));
        }
        let visit = held_ui::enter(ui.ctx(), &f.app.state, true);
        for (n, card) in held_ui::cards(&f.app.state, visit.id).enumerate() {
            paint::line(&p, pos2(left, y), Align2::LEFT_TOP, &card.title, w::font_bold(25.0 * s), f.t.text, width);
            y += 36.0 * s;
            y = paint::wrapped(&p, pos2(left, y), &card.detail, w::font(21.0 * s), f.t.away, width, 4).bottom() + 6.0 * s;
            y = paint::wrapped(&p, pos2(left, y), &card.location, w::font(19.0 * s), f.t.text_dim, width, 256).bottom() + 12.0 * s;
            // Keep the first button under the controller when the row
            // changes. Its next step is Back, never destructive confirmation.
            let first = Id::unique(("bp-held-first", card.row_id));
            let mut x = left;
            let mut bottom = y;
            for (i, (action, label)) in card.buttons.iter().enumerate() {
                let key = if i == 0 { first } else { Id::unique(("bp-held", card.ticket, i)) };
                if i == 0 && n == 0 && active.is_empty() { bp.preferred = Some(key); }
                let (rect, hit) = {
                    let wdt = paint::pill_width(ui, false, label, s).max(170.0 * s);
                    if x > left && x + wdt > left + width { x = left; y = bottom + 10.0 * s; }
                    button(bp, ui, f, key, pos2(x, y), wdt, None, label, Kind::Secondary, None)
                };
                if hit.activated {
                    if !bp.focus.by_pointer { bp.focus.current = Some(first); }
                    let command = Command::HeldDownload { ticket: card.ticket, visit: visit.id, action: *action };
                    visit.send(command, |cmd| f.app.client.send(cmd));
                }
                x = rect.right() + 12.0 * s;
                bottom = bottom.max(rect.bottom());
            }
            y = bottom + 22.0 * s;
        }
    }

    // Queued downloads with controller-friendly Move Up / Move Down / Remove!
    if !queue.is_empty() {
        y += 14.0 * s;
        heading(ui, f, &mut y, t!("Up next"));
        for (n, id) in queue.iter().enumerate() {
            let row = Rect::from_min_size(pos2(left, y), vec2(width, 116.0 * s));
            p.rect_filled(row, paint::radius(14.0 * s), Color32::from_black_alpha(80));
            let art_r = Rect::from_min_size(row.min + vec2(14.0 * s, 12.0 * s), vec2(198.0 * s, 92.0 * s));
            if !w::paint_cover(ui, art_r, &art::header(*id), paint::radius(10.0 * s)) {
                paint::skeleton(ui, &f.t, art_r, paint::radius(10.0 * s));
            }
            let name = f.app.state.app_name(*id).unwrap_or_default().to_string();
            paint::line(&p, pos2(art_r.right() + 24.0 * s, row.center().y - 4.0 * s), Align2::LEFT_BOTTOM, &name, w::font_semibold(24.0 * s), f.t.text, (width - 660.0 * s).max(160.0 * s));
            p.text(pos2(art_r.right() + 24.0 * s, row.center().y + 4.0 * s), Align2::LEFT_TOP, t!("Queued · position {n}", n = n + 1), w::font(18.0 * s), f.t.text_dim);

            let rm_label = t!("Remove");
            let rm_w = paint::pill_width(ui, true, rm_label, s);
            let rm_x = row.right() - 20.0 * s - rm_w;
            let mut left_x = rm_x;
            let dn_x = if n + 1 < queue.len() {
                let dn_w = paint::pill_width(ui, true, "", s).max(84.0 * s);
                left_x -= dn_w + 10.0 * s;
                Some((left_x, dn_w))
            } else {
                None
            };
            let up_x = if n > 0 {
                let up_w = paint::pill_width(ui, true, "", s).max(84.0 * s);
                left_x -= up_w + 10.0 * s;
                Some((left_x, up_w))
            } else {
                None
            };
            let open_x = if up_x.is_none() && dn_x.is_none() {
                let open_label = t!("Game details");
                let open_w = paint::pill_width(ui, true, open_label, s);
                left_x -= open_w + 10.0 * s;
                Some((left_x, open_w, open_label))
            } else {
                None
            };

            // Register non-destructive actions BEFORE Remove so default focus NEVER
            // lands on Remove (s45-w9 safe focus).
            if n == 0 && bp.preferred.is_none() {
                bp.preferred = Some(downloads_queue_default_focus(queue.len(), n, *id));
            }
            if let Some((x, w)) = up_x {
                let (_, up_hit) = downloads_button(bp, ui, f, Id::unique(("bp-q-up", *id)), pos2(x, row.center().y - 36.0 * s), w, Some(icons::CARET_UP), "", Kind::Secondary, None);
                if up_hit.activated {
                    let mut next = queue.clone();
                    next.swap(n - 1, n);
                    f.app.client.send(Command::ReorderDownloads(next));
                }
            }
            if let Some((x, w)) = dn_x {
                let (_, dn_hit) = downloads_button(bp, ui, f, Id::unique(("bp-q-down", *id)), pos2(x, row.center().y - 36.0 * s), w, Some(icons::CARET_DOWN), "", Kind::Secondary, None);
                if dn_hit.activated {
                    let mut next = queue.clone();
                    next.swap(n, n + 1);
                    f.app.client.send(Command::ReorderDownloads(next));
                }
            }
            if let Some((x, w, open_label)) = open_x {
                let (_, open_hit) = downloads_button(bp, ui, f, Id::unique(("bp-q-open", *id)), pos2(x, row.center().y - 36.0 * s), w, Some(icons::INFO), open_label, Kind::Primary, None);
                if open_hit.activated {
                    open_game(bp, f, *id);
                }
            }
            let (_, rm_hit) = downloads_button(bp, ui, f, Id::unique(("bp-q-remove", *id)), pos2(rm_x, row.center().y - 36.0 * s), rm_w, Some(icons::TRASH), rm_label, Kind::Secondary, None);
            if rm_hit.activated {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                download_queue::review(bp, ui, f, *id, true);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                f.app.client.send(Command::CancelDownload { app_id: *id });
            }
            y += 116.0 * s + 14.0 * s;
        }
    }

    // Available game updates (matching desktop Downloads).
    if !updates.is_empty() {
        y += DOWNLOADS_INSET * s;
        let update_heading = heading(ui, f, &mut y, &t!("Updates available ({n})", n = updates.len()));
        let updates_first = active.is_empty() && queue.is_empty();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (view, armed) = crate::builtin::library::Library::update_controls(
            ui.ctx(), &f.app.state,
            ui.is_enabled() && !f.app.demo && !f.app.exiting && !bp.launch_dialog
                && bp.menu.is_none() && bp.quick_access.is_none() && super::handoff::focused(ui.ctx()),
            &updates,
        );
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut may_send = armed && !bp.focus.moved;
        if updates.len() > 1 {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let all_id = view.with("all");
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let all_id = Id::unique("bp-dl-update-all");
            let (all_rect, all_hit) = downloads_button(bp, ui, f, all_id, pos2(left, y), 0.0, Some(icons::DOWNLOAD), t!("Update all"), Kind::Primary, None);
            if updates_first && all_hit.focused {
                reveal_first_update(bp, ui, f, top, update_heading, all_rect, all_id);
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let may_send = true;
            if all_hit.activated && may_send {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { may_send = false; }
                for (uid, _, _, lib_path, _) in &updates {
                    let lib_path = lib_path.clone();
                    with_library(f.app, f.actions, |lib, cx| lib.queue_update_game(cx, *uid, lib_path));
                }
            }
            y = all_rect.bottom() + 16.0 * s;
        }
        for (n, (uid, name, size, lib_path, required)) in updates.iter().enumerate() {
            let status = if *required {
                t!("Update required · {size}", size = ui::bytes(*size))
            } else if f.app.state.online() {
                t!("An update is available.").to_string()
            } else {
                t!("Cached version differs").to_string()
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let row_id = view.with((*uid, lib_path));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let (row_id, may_send) = (Id::unique(("bp-upd-go", *uid, lib_path)), true);
            let row = Rect::from_min_size(pos2(left, y), vec2(width, 108.0 * s));
            p.rect_filled(row, paint::radius(14.0 * s), Color32::from_black_alpha(75));
            let art_r = Rect::from_min_size(row.min + vec2(14.0 * s, 10.0 * s), vec2(188.0 * s, 88.0 * s));
            if !w::paint_cover(ui, art_r, &art::header(*uid), paint::radius(10.0 * s)) {
                paint::skeleton(ui, &f.t, art_r, paint::radius(10.0 * s));
            }
            paint::line(&p, pos2(art_r.right() + 24.0 * s, row.center().y - 4.0 * s), Align2::LEFT_BOTTOM, name, w::font_semibold(23.0 * s), f.t.text, (width - 520.0 * s).max(160.0 * s));
            p.text(pos2(art_r.right() + 24.0 * s, row.center().y + 4.0 * s), Align2::LEFT_TOP, status, w::font(18.0 * s), f.t.away);
            let upd_label = t!("Update");
            let upd_w = paint::pill_width(ui, true, upd_label, s);
            let (button_rect, hit) = downloads_button(bp, ui, f, row_id, pos2(row.right() - 22.0 * s - upd_w, row.center().y - 36.0 * s), upd_w, Some(icons::DOWNLOAD), upd_label, Kind::Primary, None);
            if updates_first && n == 0 && hit.focused {
                reveal_first_update(bp, ui, f, top, update_heading, button_rect, row_id);
            }
            if hit.activated && may_send {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { may_send = false; }
                let lib_path = lib_path.clone();
                with_library(f.app, f.actions, |lib, cx| lib.queue_update_game(cx, *uid, lib_path));
            }
            y += 108.0 * s + 12.0 * s;
        }
    }

    // Completed / failed transfers this session.
    if !completed.is_empty() {
        y += 18.0 * s;
        heading(ui, f, &mut y, t!("Download results"));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        for d in &completed {
            download_queue::result_row(bp, ui, f, d, &mut y);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        for d in &completed {
            let name = f.app.state.app_name(d.app_id).unwrap_or_default().to_string();
            let failed = d.phase == model::DownloadPhase::Failed || d.error.is_some();
            let status = if failed {
                t!("Failed")
            } else {
                t!("Completed")
            };
            let icon = if failed {
                icons::WARNING
            } else {
                icons::CHECK
            };
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, 62.0 * s));
            let key = Id::unique(("bp-dl-done", d.app_id));
            super::qa_state::record_focus_label(key, rect, &name);
            if compact_row(bp, ui, f, key, rect, icon, &name, status).activated {
                open_game(bp, f, d.app_id);
            }
            y += 70.0 * s;
        }
    }
    y - top + 30.0 * s
}

// ---------- Friends ----------

/// Steam Game Mode friend sections on `Tab::Friends`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
enum FriendGroup {
    InGame = 0,
    Online = 1,
    Offline = 2,
}

impl FriendGroup {
    const ALL: [Self; 3] = [Self::InGame, Self::Online, Self::Offline];

    fn key(self) -> u8 {
        self as u8
    }

    fn header_id(self) -> Id {
        Id::unique(("bp-friends-group", self.key()))
    }

    fn label(self) -> &'static str {
        match self {
            Self::InGame => t!("In-Game"),
            Self::Online => t!("Online"),
            Self::Offline => t!("Offline"),
        }
    }

    fn classify(p: &model::Persona) -> Self {
        if p.in_game() {
            Self::InGame
        } else if matches!(p.state, PersonaState::Offline | PersonaState::Invisible) {
            Self::Offline
        } else {
            Self::Online
        }
    }
}

struct FriendSection<'a> {
    group: FriendGroup,
    members: Vec<&'a model::Persona>,
}

fn friend_subrank(p: &model::Persona) -> u8 {
    if p.in_game() {
        0
    } else {
        match p.state {
            PersonaState::Offline | PersonaState::Invisible => 3,
            PersonaState::Away | PersonaState::Snooze | PersonaState::Busy => 2,
            _ => 1,
        }
    }
}

/// Group friends into non-empty Steam Game Mode sections (`In-Game`, `Online`,
/// `Offline`), preserving stable ordering within each section.
fn group_friends<'a>(friends: &'a [model::Persona]) -> Vec<FriendSection<'a>> {
    let mut buckets: [Vec<&'a model::Persona>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for fr in friends {
        buckets[FriendGroup::classify(fr).key() as usize].push(fr);
    }
    let mut sections = Vec::new();
    for (group, mut members) in FriendGroup::ALL.into_iter().zip(buckets) {
        if members.is_empty() {
            continue;
        }
        members.sort_by_cached_key(|p| (friend_subrank(p), p.display_name().to_lowercase()));
        sections.push(FriendSection { group, members });
    }
    sections
}

/// IDs, not persona snapshots: avatar/status lookups for painted rows stay live.
struct FriendSectionOrder {
    group: FriendGroup,
    members: Vec<model::SteamId>,
    row_by_focus: std::collections::HashMap<Id, usize>,
}

struct FriendRoster {
    stamp: u64,
    sections: Vec<FriendSectionOrder>,
    online: usize,
    total: usize,
    first: Option<Id>,
}

fn friend_row_id(sid: model::SteamId) -> Id {
    Id::unique(("bp-friend", sid))
}

fn friend_roster(
    ctx: &egui::Context, state: &client::State, drafts: &super::chat_drafts::Drafts,
    collapsed: &std::collections::BTreeSet<u8>,
) -> std::sync::Arc<FriendRoster> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    state.steam_id.hash(&mut h);
    state.friends.len().hash(&mut h);
    i18n::language().code().hash(&mut h);
    collapsed.hash(&mut h);
    let mut total = 0usize;
    for (&id, rel) in &state.friends {
        if *rel != model::Relationship::Friend { continue; }
        total += 1;
        id.hash(&mut h);
        state.personas.get(&id).map(|p| (
            &p.name, &p.nickname, p.state.as_u32(), p.game_app_id, &p.game_name, &p.rich_status,
        )).hash(&mut h);
        state.unread.get(&id).hash(&mut h);
        drafts.has(ChatTarget::Friend(id)).hash(&mut h);
    }
    total.hash(&mut h);
    let stamp = h.finish();
    let key = Id::unique("bp-friends-roster-order");
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<FriendRoster>>(key))
        && hit.stamp == stamp { return hit; }
    // friend_list clones and sorts; never call it on a cache hit.
    let list = state.friend_list();
    let first = chat_history::default_friend_focus_target(&list, collapsed).map(friend_row_id);
    let mut online = 0;
    let sections = group_friends(&list).into_iter().map(|section| {
        let members: Vec<_> = section.members.iter().map(|p| p.steam_id).collect();
        if section.group != FriendGroup::Offline { online += members.len(); }
        let row_by_focus = members.iter().enumerate().map(|(i, &id)| (friend_row_id(id), i)).collect();
        FriendSectionOrder { group: section.group, members, row_by_focus }
    }).collect();
    let roster = std::sync::Arc::new(FriendRoster { stamp, sections, online, total, first });
    ctx.data_mut(|d| d.insert_temp(key, roster.clone()));
    roster
}

struct FriendChatOrder {
    stamp: u64,
    ids: Vec<model::GroupChatId>,
    row_by_focus: std::collections::HashMap<Id, usize>,
}

// group_list also sorts and formats names. Cache only the order, never an
// account's mutable channel state or text. For unnamed groups the sort key can
// change when a member receives a new display name.
fn friend_chat_order(ctx: &egui::Context, state: &client::State) -> std::sync::Arc<FriendChatOrder> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    state.steam_id.hash(&mut h);
    state.chat_groups.len().hash(&mut h);
    i18n::language().code().hash(&mut h);
    for (&id, g) in &state.chat_groups {
        (id, &g.name, g.is_saved(), g.unread_count() == 0,
            g.rooms.iter().map(|r| r.time_last_message).max()).hash(&mut h);
        if g.name.trim().is_empty() {
            g.active_member_count.hash(&mut h);
            for id in g.top_members.iter().copied().chain(g.members.iter().map(|m| m.steam_id)) {
                (id, state.personas.get(&id).map(|p| (&p.name, &p.nickname))).hash(&mut h);
            }
        }
    }
    let stamp = h.finish();
    let key = Id::unique("bp-friends-chat-order");
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<FriendChatOrder>>(key))
        && hit.stamp == stamp { return hit; }
    let ids: Vec<_> = state.group_list().into_iter().map(|g| g.id).collect();
    let row_by_focus = ids.iter().enumerate().map(|(i, &id)| (Id::unique(("bp-group", id)), i)).collect();
    let order = std::sync::Arc::new(FriendChatOrder { stamp, ids, row_by_focus });
    ctx.data_mut(|d| d.insert_temp(key, order.clone()));
    order
}

/// Indices in reading order. Visible rows plus a one-row halo anchor geometric
/// navigation. Keep the current row and its immediate neighbors even when a
/// held D-pad outruns scroll interpolation. Endpoints bridge adjacent sections.
fn friend_window(n: usize, top: f32, height: f32, pitch: f32, clip: Rect,
                 active: bool, focused: Option<usize>) -> Vec<usize> {
    if n == 0 || height <= 0.0 || pitch <= 0.0 { return Vec::new(); }
    let start = (((clip.top() - top - height) / pitch).floor() + 1.0).max(0.0) as usize;
    let end = ((clip.bottom() - top) / pitch).ceil().max(0.0) as usize;
    let mut out = Vec::new();
    if clip.is_positive() && start.min(n) < end.min(n) {
        out.extend(start.saturating_sub(usize::from(active))..end.saturating_add(usize::from(active)).min(n));
    }
    if active {
        out.extend([0, n - 1]);
        if let Some(i) = focused.filter(|i| *i < n) {
            out.extend(i.saturating_sub(1)..=(i + 1).min(n - 1));
        }
        out.sort_unstable();
        out.dedup();
    }
    out
}

/// Toggle a friend section's collapsed state while keeping gamepad focus
/// anchored on that section's header so focus is never lost.
fn toggle_friend_group(bp: &mut BigPicture, group: FriendGroup) -> bool {
    let key = group.key();
    let now_collapsed = if bp.friends_collapsed.contains(&key) {
        bp.friends_collapsed.remove(&key);
        false
    } else {
        bp.friends_collapsed.insert(key);
        true
    };
    bp.focus.current = Some(group.header_id());
    now_collapsed
}


/// A voice entry is a normal controller/touch navigation row. The inactive
/// reason is visible and no action is registered while offline or covered by
/// a modal. Actual call/accept/join/mic authorization remains in the V8 page.
fn voice_entry(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect,
    route: super::steam_ui::VoiceRoute, label_override: Option<&str>, subtitle: Option<&str>, interactive: bool,
    scale: f32) -> bool
{
    let ready = !f.app.demo && super::steam_ui::voice_route_available(&f.app.state, route);
    let label = label_override.unwrap_or_else(|| match route {
        super::steam_ui::VoiceRoute::Friends(_) => t!("Voice chat"),
        super::steam_ui::VoiceRoute::Group(_) => t!("Voice channels"),
    });
    if ready && interactive && ui.is_enabled() {
        let hit = if is_steam_skin(ui.ctx()) {
            super::steam_ui::primitives::sp_row_action(ui, &mut bp.focus, id, rect,
                ui.clip_rect(), label, subtitle, Some(icons::CARET_RIGHT), false, scale)
        } else {
            compact_row(bp, ui, f, id, rect, icons::USERS, label, subtitle.unwrap_or(""))
        };
        if let Some(response) = &hit.response {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        }
        return hit.activated && bp.open_voice(&f.app.state, route, f.now, false);
    }
    // Do not register a hidden/disabled focus item: Focus::item can honor
    // controller A independent of egui's disabled pointer response.
    let description = if ready { label.to_owned() } else {
        let reason = if !f.app.state.online() { t!("Offline") }
            else if super::steam_ui::voice_session(&f.app.state).is_none() { t!("Voice session unavailable") }
            else { t!("Voice chat unavailable") };
        format!("{label} · {reason}")
    };
    let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
    if is_steam_skin(ui.ctx()) {
        // Preserve the real disabled row shape, no focus/hit registration.
        use super::steam_skin::SpPalette;
        p.rect_filled(rect, paint::radius(2.0 * scale), SpPalette::GREYNEUTRAL_6);
        p.line_segment([rect.left_bottom(), rect.right_bottom()],
            egui::Stroke::new(scale.max(1.0), SpPalette::FIELD_SEPARATOR));
    }
    paint::line(&p, pos2(rect.left()+14.0*f.s, rect.center().y),
        Align2::LEFT_CENTER, &description, w::font_medium(18.0*f.s),
        if ready { f.t.text } else { f.t.text_dim }, (rect.width()-28.0*f.s).max(1.0));
    false
}

fn friends(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let s = f.s;
    let mut y = top + 16.0 * s;
    let left = f.view.left() + f.pad;
    let steam_skin = is_steam_skin(ui.ctx());
    let reduced_motion = f.app.prefs.bigpicture_instant_menus;
    let roster = friend_roster(ui.ctx(), &f.app.state, &bp.drafts, &bp.friends_collapsed);
    // mod.rs pairs focus.pause_frame() with content.disable() for QAM, menus and OSK.
    let active = ui.is_enabled();
    let clip = ui.clip_rect();

    if steam_skin {
        // 1:1 SteamOS `GamepadTabbedPage` (`Friends` / `Group chats`) + flat straight-edge `#FFFFFF`/`#0E141B` focus.
        use super::steam_skin::{SpMetrics, SpPalette};
        use super::steam_skin_views as ssv;
        use super::steam_ui::primitives::{SpTabItem, sp_row_action, sp_tab_bar};
        let vs = steam_views_scale(bp, ui, f);
        let vp_fill = Rect::from_min_size(pos2(f.view.left(), top), vec2(f.view.width(), f.view.height().max(720.0 * vs)));
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

        let pad_x = (38.0 * vs).min(f.view.width() * 0.08);
        let f_left = f.view.left() + pad_x;
        let f_width = (f.view.width() - 2.0 * pad_x).min(SpMetrics::CONTENT_MAX_WIDTH * vs).max(1.0);
        let mut sy = top + 12.0 * vs;

        let tab_key = Id::unique("bp-friends-steam-tab");
        let mut active_tab = ui.ctx().data(|d| d.get_temp::<usize>(tab_key)).unwrap_or(0).min(1);
        if active {
            if f.lb {
                active_tab = if active_tab == 0 { 1 } else { 0 };
            } else if f.rb {
                active_tab = (active_tab + 1) % 2;
            }
        }
        let tab_items = [
            SpTabItem { id: Id::unique("bp-friends-tab-friends"), label: t!("Friends"), count: Some(roster.online), unread_dot: false },
            SpTabItem { id: Id::unique("bp-friends-tab-groups"), label: t!("Group chats"), count: Some(f.app.state.chat_groups.len()), unread_dot: false },
        ];
        let tab_rect = Rect::from_min_size(pos2(f.view.left(), sy), vec2(f.view.width(), (46.0 * vs).max(paint::MIN_HIT_TARGET_PX)));
        let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
        let family = bp.active_glyph_family(pad_mode);
        if active {
            if let Some(picked) = sp_tab_bar(ui, &mut bp.focus, tab_rect, clip, &tab_items, active_tab, family, vs) {
                active_tab = picked;
            }
        } else {
            let p = ui.painter();
            let mut tx = f_left;
            for (idx, item) in tab_items.iter().enumerate() {
                let is_sel = idx == active_tab;
                let tw = paint::text_width(p, item.label, w::font_semibold(15.0 * vs)) + 24.0 * vs;
                let tr = Rect::from_min_size(pos2(tx, tab_rect.top()), vec2(tw, tab_rect.height()));
                paint::line(
                    p,
                    tr.center(),
                    Align2::CENTER_CENTER,
                    item.label,
                    w::font_semibold(15.0 * vs),
                    if is_sel { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_11 },
                    (tw - 10.0 * vs).max(1.0),
                );
                if is_sel {
                    p.rect_filled(
                        Rect::from_min_max(pos2(tr.left() + 8.0 * vs, tr.bottom() - (2.5 * vs).max(2.0)), pos2(tr.right() - 8.0 * vs, tr.bottom())),
                        egui::CornerRadius::ZERO,
                        SpPalette::BLUE_8,
                    );
                }
                tx = tr.right() + 12.0 * vs;
            }
            p.line_segment(
                [pos2(tab_rect.left(), tab_rect.bottom()), pos2(tab_rect.right(), tab_rect.bottom())],
                egui::Stroke::new((1.0 * vs).max(1.0), SpPalette::FIELD_SEPARATOR),
            );
        }
        ui.ctx().data_mut(|d| d.insert_temp(tab_key, active_tab));
        sy = tab_rect.bottom() + 14.0 * vs;

        if active_tab == 1 {
            if f.app.state.chat_groups.is_empty() {
                empty(bp, ui, f, sy, icons::USERS, t!("Group chats"), t!("No messages yet"), None);
                return (sy - top + 300.0 * vs).max(f.view.height());
            }
            let groups = friend_chat_order(ui.ctx(), &f.app.state);
            let row_h = (52.0 * vs).max(paint::MIN_HIT_TARGET_PX);
            let pitch = row_h + 4.0 * vs;
            let focus_idx = bp.focus.current.and_then(|id| groups.row_by_focus.get(&id).copied());
            if let Some(&first_gid) = groups.ids.first() {
                bp.preferred = Some(Id::unique(("bp-group", first_gid)));
            }
            for i in friend_window(groups.ids.len(), sy, row_h, pitch, clip, active, focus_idx) {
                let id = groups.ids[i];
                let key = Id::unique(("bp-group", id));
                let rect = Rect::from_min_size(pos2(f_left, sy + i as f32 * pitch), vec2(f_width, row_h));
                if !rect.intersect(clip).is_positive() {
                    if active {
                        let hit = bp.focus.item(ui, key, rect, clip, Place::Page);
                        if hit.focused {
                            bp.focus.hide_ring();
                        }
                        if hit.activated {
                            bp.open(Page::Group(id), f.now);
                        }
                    }
                    continue;
                }
                let Some(group) = f.app.state.chat_groups.get(&id) else { continue; };
                let label = f.app.state.group_display_name(group);
                if active {
                    if sp_row_action(ui, &mut bp.focus, key, rect, clip, &label, None, Some(icons::CARET_RIGHT), false, vs).activated {
                        bp.open(Page::Group(id), f.now);
                    }
                } else {
                    ui.painter().rect_filled(rect, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
                    paint::line(ui.painter(), pos2(rect.left() + 14.0 * vs, rect.center().y), Align2::LEFT_CENTER, &label, w::font_medium(16.0 * vs), SpPalette::FIELD_LABEL, (rect.width() - 28.0 * vs).max(1.0));
                }
            }
            sy += groups.ids.len() as f32 * pitch;
            return sy - top + 20.0 * vs;
        }

        let voice_row = Rect::from_min_size(pos2(f_left, sy),
            vec2(f_width, (52.0*vs).max(paint::MIN_HIT_TARGET_PX)));
        if voice_entry(bp, ui, f, Id::unique("bp-friends-voice"), voice_row,
            super::steam_ui::VoiceRoute::Friends(None), None, None, active, vs)
        { return voice_row.bottom()-top; }
        sy = voice_row.bottom() + 4.0*vs;
        if roster.total == 0 {
            empty(bp, ui, f, sy, icons::USERS, t!("No friends yet"), t!("Friends you add on Steam show up here."), None);
            return (sy - top + 300.0 * vs).max(f.view.height());
        }

        // `X` toggles the focused collapsible friend group (or collapses/expands all groups).
        if active && f.x && !bp.focus.moved {
            let focused_group = bp.focus.current.and_then(|cur| {
                roster.sections.iter().find_map(|sec| {
                    (sec.group.header_id() == cur || sec.row_by_focus.contains_key(&cur))
                        .then_some(sec.group)
                })
            });
            if let Some(group) = focused_group {
                toggle_friend_group(bp, group);
            } else {
                let all_collapsed = roster
                    .sections
                    .iter()
                    .all(|sec| bp.friends_collapsed.contains(&sec.group.key()));
                if all_collapsed {
                    bp.friends_collapsed.clear();
                } else {
                    for sec in &roster.sections {
                        bp.friends_collapsed.insert(sec.group.key());
                    }
                }
            }
            ui.ctx().request_repaint();
        }

        let mut first_focus = roster.first;
        for section in &roster.sections {
            let header_id = section.group.header_id();
            if first_focus.is_none() {
                first_focus = Some(header_id);
            }
            let collapsed = bp.friends_collapsed.contains(&section.group.key());
            let status_kind = match section.group {
                FriendGroup::InGame => ssv::FriendStatus::InGame,
                FriendGroup::Online => ssv::FriendStatus::Online,
                FriendGroup::Offline => ssv::FriendStatus::Offline,
            };
            let header_h = (44.0 * vs).max(paint::MIN_HIT_TARGET_PX);
            let header_rect = Rect::from_min_size(pos2(f_left, sy), vec2(f_width, header_h));
            let header_hit = if active {
                bp.focus.item(ui, header_id, header_rect, clip, Place::Page)
            } else {
                Hit { focused: bp.focus.current == Some(header_id), activated: false, glow: 0.0, response: None }
            };
            if header_hit.focused {
                bp.focus.hide_ring();
            }
            if header_hit.activated {
                toggle_friend_group(bp, section.group);
                ui.ctx().request_repaint();
            }
            if header_rect.bottom() >= clip.top() && header_rect.top() <= clip.bottom() {
                ssv::paint_collapsable_friend_group_row(
                    ui.painter(),
                    header_rect,
                    status_kind,
                    section.members.len(),
                    collapsed,
                    header_hit.focused,
                    vs,
                );
            }
            sy += header_h + 4.0 * vs;

            let row_h = (60.0 * vs).max(48.0);
            let row_gap = 2.0 * vs;
            let mut row_layouts = Vec::new();
            let mut entries = Vec::new();
            let mut avatar_ids = Vec::new();
            let mut focused_row = None;
            let private = f.app.prefs.hide_chat_previews;

            if !collapsed {
                let focus_idx = bp.focus.current.and_then(|id| section.row_by_focus.get(&id).copied());
                for k in friend_window(section.members.len(), sy, row_h, row_h + row_gap, clip, active, focus_idx) {
                    let sid = section.members[k];
                    let ry = sy + k as f32 * (row_h + row_gap);
                    let container = Rect::from_min_size(pos2(f_left, ry), vec2(f_width, row_h));
                    let card_id = friend_row_id(sid);
                    let on_screen = container.intersect(clip).is_positive();
                    let focused = if active {
                        let hit = bp.focus.item(ui, card_id, container, clip, Place::Page);
                        if hit.activated { bp.open(Page::Friend(sid), f.now); }
                        if hit.focused {
                            bp.focus.hide_ring();
                            if let Some(g) = f.app.state.personas.get(&sid).and_then(|fr| fr.game_app_id) {
                                bp.bg_want = Some(g);
                            }
                        }
                        hit.focused
                    } else { bp.focus.current == Some(card_id) };
                    if !on_screen { continue; }
                    if focused { focused_row = Some(entries.len()); }
                    let fallback;
                    let fr = match f.app.state.personas.get(&sid) {
                        Some(fr) => fr,
                        None => { fallback = model::Persona { steam_id: sid, ..Default::default() }; &fallback }
                    };
                    avatar_ids.push(sid);
                    let ip = 8.0 * vs;
                    let av_size = (row_h - 2.0 * ip).max(32.0);
                    let avatar_rect = Rect::from_min_size(pos2(container.left() + ip, container.center().y - av_size * 0.5), vec2(av_size, av_size));
                    let unread_n = f.app.state.unread.get(&fr.steam_id).copied().unwrap_or(0);
                    let badge_size = (24.0 * vs).min(row_h - 2.0 * ip);
                    let badge_rect = Some(Rect::from_min_size(
                        pos2(container.right() - ip - badge_size, container.center().y - badge_size * 0.5),
                        vec2(badge_size, badge_size),
                    ));
                    let text_left = avatar_rect.right() + 14.0 * vs;
                    let text_right = container.right() - ip - badge_size - 12.0 * vs;
                    let text_rect = Rect::from_min_size(
                        pos2(text_left, container.top() + ip),
                        vec2((text_right - text_left).max(40.0), (row_h - 2.0 * ip).max(20.0)),
                    );
                    row_layouts.push(ssv::FriendRowLayout {
                        container,
                        avatar_rect,
                        text_rect,
                        badge_rect,
                    });
                    let mut activity = crate::shell::status_text(&f.app.state, fr);
                    if bp.drafts.has(ChatTarget::Friend(fr.steam_id)) {
                        activity = format!("{} · {activity}", t!("Draft"));
                    }
                    entries.push(ssv::FriendEntryView {
                        name: fr.display_name(),
                        status: status_kind,
                        activity,
                        last_preview: None,
                        unread_count: u32::try_from(unread_n).unwrap_or(u32::MAX),
                    });
                }
            }

            let sec_layout = ssv::FriendSectionLayout {
                status: status_kind,
                collapsed,
                header_rect: Rect::NOTHING,
                rows: row_layouts,
            };
            if section.members.len() == entries.len() {
                ssv::paint_friend_section(ui.painter(), &sec_layout, &entries, private, focused_row, vs);
            } else {
                ssv::paint_friend_section_window(ui.painter(), &sec_layout, &entries, section.members.len(), private, focused_row, vs);
            }
            if !collapsed {
                for (row, sid) in sec_layout.rows.iter().zip(avatar_ids) {
                    let fr = f.app.state.personas.get(&sid);
                    let url = art::avatar_full(fr.and_then(|p| p.avatar_hash.as_deref()));
                    let inset = (2.5 * vs).max(1.5);
                    let _ = w::paint_cover(ui, row.avatar_rect.shrink(inset), &url, egui::CornerRadius::ZERO);
                }
                sy += section.members.len() as f32 * (row_h + row_gap) + 12.0 * vs;
            } else {
                sy += 6.0 * vs;
            }
        }
        if first_focus.is_some() {
            bp.preferred = first_focus;
        }
        return sy - top + 20.0 * vs;
    }

    let p = ui.painter().clone();
    p.text(
        pos2(left, y),
        Align2::LEFT_TOP,
        t!("{n} of {total} online", n = roster.online, total = roster.total),
        w::font_medium(22.0 * s),
        f.t.text_dim,
    );
    y += 56.0 * s;
    let voice_row = Rect::from_min_size(pos2(left,y), vec2((f.view.width()-2.0*f.pad).max(1.0), (52.0*s).max(paint::MIN_HIT_TARGET_PX)));
    if voice_entry(bp, ui, f, Id::unique("bp-friends-voice"), voice_row, super::steam_ui::VoiceRoute::Friends(None), None, None, ui.is_enabled(), s) { return voice_row.bottom()-top; }
    y = voice_row.bottom()+6.0*s;
    if roster.total == 0 {
        empty(bp, ui, f, y, icons::USERS, t!("No friends yet"), t!("Friends you add on Steam show up here."), None);
        y += 300.0 * s;
    }
    let width = f.view.width() - 2.0 * f.pad;
    let gap = 24.0 * s;
    let cols = ((width + gap) / (520.0 * s + gap)).floor().max(1.0) as usize;
    let card_w = (width - gap * (cols - 1) as f32) / cols as f32;
    let card_h = 132.0 * s;
    let mut anim_idx = 0usize;
    let mut first_focus = roster.first;
    for section in &roster.sections {
        let header_id = section.group.header_id();
        if first_focus.is_none() {
            first_focus = Some(header_id);
        }
        let collapsed = bp.friends_collapsed.contains(&section.group.key());
        let header_label = format!("{} ({})", section.group.label(), section.members.len());
        let header_rect = Rect::from_min_size(pos2(left, y), vec2(width, 52.0 * s));
        let header_hit = bp.focus.item(ui, header_id, header_rect, clip, Place::Page);
        if header_hit.activated {
            toggle_friend_group(bp, section.group);
            ui.ctx().request_repaint();
        }
        if header_rect.bottom() >= clip.top() && header_rect.top() <= clip.bottom() {
            let accent = match section.group {
                FriendGroup::InGame => f.t.in_game,
                FriendGroup::Online => f.t.online,
                FriendGroup::Offline => f.t.text_dim,
            };
            let bg = w::mix(Color32::from_black_alpha(64), Color32::from_white_alpha(22), header_hit.glow);
            ui.painter().rect_filled(header_rect, paint::radius(10.0 * s), bg);
            let chevron_size = 11.0 * s;
            let chevron_center = pos2(header_rect.left() + 18.0 * s + chevron_size * 0.5, header_rect.center().y);
            paint::chevron_triangle(ui.painter(), chevron_center, chevron_size, !collapsed, accent);
            let text_left = header_rect.left() + 18.0 * s + chevron_size + 10.0 * s;
            paint::line(
                ui.painter(),
                pos2(text_left, header_rect.center().y),
                Align2::LEFT_CENTER,
                &header_label,
                w::font_semibold(21.0 * s),
                accent,
                (header_rect.right() - text_left - 18.0 * s).max(1.0),
            );
            if header_hit.focused {
                bp.focus.ring_around(header_rect, 10.0 * s);
            }
        }
        y += 64.0 * s;

        if collapsed {
            y += 8.0 * s;
            continue;
        }

        for (k, &sid) in section.members.iter().enumerate() {
            let (row, col) = (k / cols, k % cols);
            let r = Rect::from_min_size(pos2(left + col as f32 * (card_w + gap), y + row as f32 * (card_h + gap)), vec2(card_w, card_h));
            let card_id = friend_row_id(sid);
            let hit = bp.focus.item(ui, card_id, r, clip, Place::Page);
            if hit.activated {
                bp.open(Page::Friend(sid), f.now);
            }
            let cur_idx = anim_idx;
            anim_idx = anim_idx.saturating_add(1);
            if r.bottom() < clip.top() || r.top() > clip.bottom() {
                continue;
            }
            let fr = &f.app.state.persona(sid);
            let (a, dy) = appear_motion(ui, bp, cur_idx.min(10), reduced_motion);
            let r = r.translate(vec2(0.0, dy * s));
            let c = paint::faded(ui, r.expand(30.0 * s), a);
            let shown = if reduced_motion { r } else { paint::grow(r, 1.0 + 0.03 * hit.glow) };
            let fill = w::mix(Color32::from_black_alpha(100), Color32::from_white_alpha(26), hit.glow);
            c.painter().rect_filled(shown, paint::radius(16.0 * s), fill);
            let color = chat_history::presence_accent_color(fr, &f.t, false);
            let av = Rect::from_center_size(pos2(shown.left() + 70.0 * s, shown.center().y), vec2(84.0 * s, 84.0 * s));
            if !w::paint_cover(&c, av, &art::avatar_full(fr.avatar_hash.as_deref()), paint::radius(42.0 * s)) {
                c.painter().circle_filled(av.center(), 42.0 * s, f.t.raised);
            }
            c.painter().circle_stroke(av.center(), 45.0 * s, egui::Stroke::new(3.0 * s, color));
            let unread_n = f.app.state.unread.get(&fr.steam_id).copied().unwrap_or(0);
            let tx = av.right() + 26.0 * s;
            let tw = shown.right() - tx - if unread_n > 0 { 68.0 * s } else { 20.0 * s };
            paint::line(c.painter(), pos2(tx, shown.center().y - 4.0 * s), Align2::LEFT_BOTTOM, &fr.display_name(), w::font_semibold(26.0 * s), if section.group == FriendGroup::Offline { f.t.text_dim } else { f.t.text }, tw);
            let mut status = crate::shell::status_text(&f.app.state, fr);
            if bp.drafts.has(ChatTarget::Friend(fr.steam_id)) {
                status = format!("{} · {status}", t!("Draft"));
            }
            paint::line(c.painter(), pos2(tx, shown.center().y + 4.0 * s), Align2::LEFT_TOP, &status, w::font(19.0 * s), color, tw);
            if unread_n > 0 {
                paint::badge(c.painter(), pos2(shown.right() - 18.0 * s, shown.center().y), Align2::RIGHT_CENTER, &unread_n.min(99).to_string(), s, f.t.accent, f.t.on_accent);
            }
            if hit.focused {
                bp.focus.ring_around(shown, 16.0 * s);
                if let Some(g) = fr.game_app_id {
                    bp.bg_want = Some(g);
                }
            }
        }
        let rows = section.members.len().div_ceil(cols);
        y += rows as f32 * (card_h + gap) + 12.0 * s;
    }
    if first_focus.is_some() {
        bp.preferred = first_focus;
    }
    if !f.app.state.chat_groups.is_empty() {
        let groups = friend_chat_order(ui.ctx(), &f.app.state);
        y += 16.0 * s;
        if Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s)).intersect(clip).is_positive() {
            heading(ui, f, &mut y, t!("Group chats"));
        } else {
            heading_text_top(&mut y, s);
        }
        let pitch = 86.0 * s;
        let height = 72.0 * s;
        let focus_idx = bp.focus.current.and_then(|id| groups.row_by_focus.get(&id).copied());
        for i in friend_window(groups.ids.len(), y, height, pitch, clip, active, focus_idx) {
            let id = groups.ids[i];
            let key = Id::unique(("bp-group", id));
            let at = pos2(left, y + i as f32 * pitch);
            let rect = Rect::from_min_size(at, vec2(560.0 * s, height));
            if !rect.intersect(clip).is_positive() {
                // Keep the neighbor reachable without painting an invisible pill.
                if active && bp.focus.item(ui, key, rect, clip, Place::Page).activated {
                    bp.open(Page::Group(id), f.now);
                }
                continue;
            }
            let Some(group) = f.app.state.chat_groups.get(&id) else { continue; };
            let label = f.app.state.group_display_name(group);
            if active {
                if button(bp, ui, f, key, at, rect.width(), Some(icons::USERS), &label, Kind::Secondary, None).1.activated {
                    bp.open(Page::Group(id), f.now);
                }
            } else {
                let hit = Hit { focused: bp.focus.current == Some(key), activated: false, glow: 0.0, response: None };
                let w = paint::pill_width(ui, true, &label, s).max(rect.width());
                paint::pill(ui, &f.t, Rect::from_min_size(at, vec2(w, height)), Some(icons::USERS), &label, Kind::Secondary, &hit, s, None);
            }
        }
        y += groups.ids.len() as f32 * pitch;
    }
    y - top + 20.0 * s
}

fn group_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: model::GroupChatId) -> f32 {
    let Some(group) = f.app.state.chat_groups.get(&id) else {
        return chat_history::unavailable(bp, ui, f, top);
    };
    let name = f.app.state.group_display_name(group);
    let has_voice = group.voice_channels().next().is_some();
    let voice_members = super::steam_ui::voice_room_member_count(group);
    let voice_subtitle = (voice_members > 0 && super::steam_ui::voice_session(&f.app.state).is_some())
        .then(|| t!("{n} in voice channels", n = voice_members));
    let channels: Vec<_> = group.text_channels().map(|c| {
        let mut label = c.name.clone();
        if bp.drafts.has(ChatTarget::Group(id, c.id)) {
            label = format!("{label} · {}", t!("Draft"));
        }
        let unread = c.unread_badge();
        if unread > 0 {
            label = format!("{label} · {}", t!("{n} unread", n = unread));
        }
        (c.id, label)
    }).collect();
    let s = f.s;
    let left = f.view.left() + f.pad;
    let mut y = top + 16.0 * s;
    if is_steam_skin(ui.ctx()) {
        use super::steam_skin::SpPalette;
        use super::steam_ui::primitives::sp_row_action;
        let vp_fill = Rect::from_min_size(pos2(f.view.left(), top), vec2(f.view.width(), f.view.height().max(720.0 * s)));
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
        if channels.is_empty() && !has_voice {
            return chat_history::unavailable(bp, ui, f, top);
        }
        heading(ui, f, &mut y, &name);
        let width = (f.view.width() - 2.0 * f.pad).min(880.0 * s).max(1.0);
        let row_h = (52.0 * s).max(paint::MIN_HIT_TARGET_PX);
        let clip = ui.clip_rect();
        if has_voice {
            let rect = Rect::from_min_size(pos2(left,y), vec2(width,row_h));
            if voice_entry(bp, ui, f, Id::unique("bp-group-voice"), rect,
                super::steam_ui::VoiceRoute::Group(id), None, voice_subtitle.as_deref(), ui.is_enabled(), s)
            { return rect.bottom()-top; }
            y = rect.bottom()+4.0*s;
        }
        for (room, label) in channels {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            if sp_row_action(ui, &mut bp.focus, Id::unique(("bp-group-room", id, room)), r, clip, &label, None, Some(icons::CARET_RIGHT), false, s).activated {
                open_chat_reviewed(bp,f,ChatTarget::Group(id,room));
            }
            y = r.bottom() + 4.0 * s;
        }
        return y - top + 20.0 * s;
    }
    if channels.is_empty() && !has_voice {
        return chat_history::unavailable(bp, ui, f, top);
    }
    heading(ui, f, &mut y, &name);
    if has_voice {
        let rect = Rect::from_min_size(pos2(left,y), vec2((f.view.width()-2.0*f.pad).max(1.0), (52.0*s).max(paint::MIN_HIT_TARGET_PX)));
        if voice_entry(bp, ui, f, Id::unique("bp-group-voice"), rect,
            super::steam_ui::VoiceRoute::Group(id), None, voice_subtitle.as_deref(), ui.is_enabled(), s)
        { return rect.bottom()-top; }
        y = rect.bottom()+6.0*s;
    }
    for (room, label) in channels {
        let (_, hit) = button(bp, ui, f, Id::unique(("bp-group-room", id, room)), pos2(left, y), 560.0 * s, Some(icons::CHAT), &label, Kind::Secondary, None);
        if hit.activated {
            open_chat_reviewed(bp,f,ChatTarget::Group(id,room));
        }
        y += 86.0 * s;
    }
    y - top
}

fn open_chat_reviewed(bp:&mut BigPicture,f:&mut Frame,target:ChatTarget) {
    if super::identity::viewer(&f.app.state).is_none(){return;}
    if bp.drafts.try_select(Some(target)){
        bp.open(Page::Chat(target),f.now);
    }else{
        f.actions.push(Action::Toast(t!("Could not save draft").into()));
    }
}

pub(super) fn friend_chat_id() -> Id {
    Id::unique(("bp-friend-act", "chat"))
}

/// Only static control IDs may leave private Friend/Chat pages. The invite
/// producer has at most two options (lobby and connect, or Play fallback).
/// Never consult dynamically generated button labels or the chat draft.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn qa_social_page_action_label(page: &Page, id: Id) -> Option<String> {
    match page {
        Page::Friend(_) if id == friend_chat_id() => Some(t!("Send a message").to_owned()),
        Page::Friend(_) if id == Id::unique("bp-friend-voice") => Some("voice_chat".into()),
        Page::Group(_) if id == Id::unique("bp-group-voice") => Some("voice_channels".into()),
        Page::Chat(_) if id == Id::unique("bp-chat-voice") => Some("voice_chat".into()),
        Page::Friend(_) if id == Id::unique(("bp-friend-act", "invite0"))
            || id == Id::unique(("bp-friend-act", "invite1")) => Some("invite_action".into()),
        Page::Friend(_) if id == Id::unique(("bp-friend-act", "join")) => Some("join_game".into()),
        Page::Friend(_) if id == Id::unique(("bp-friend-act", "game")) => Some("game_details".into()),
        Page::Friend(_) if id == Id::unique(("bp-friend-act", "profile")) => Some("view_profile".into()),
        Page::Chat(_) if id == chat_input_id() => Some("chat_input".into()),
        Page::Chat(_) if id == chat_emoticons::button_id() => Some("emoticons".into()),
        Page::Chat(target) if id == chat_send_id(*target) => Some("send".into()),
        _ => None,
    }
}

/// A friend: who they are, what they play, and what you can do together.
fn friend_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: model::SteamId) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let mut y = top + 24.0 * s;
    let steam_skin = is_steam_skin(ui.ctx());
    if steam_skin {
        let (_, bg) = chat_history::pane_surfaces(true);
        let vp_fill = Rect::from_min_size(pos2(f.view.left(), top), vec2(f.view.width(), f.view.height().max(720.0 * s)));
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, bg);
    }
    let fr = f.app.state.persona(id);
    let color = chat_history::presence_accent_color(&fr, &f.t, steam_skin);
    let p = ui.painter().clone();
    if steam_skin {
        let card = Rect::from_min_size(pos2(left - 12.0 * s, y - 12.0 * s), vec2(f.view.width() - 2.0 * f.pad + 24.0 * s, 208.0 * s));
        p.rect_filled(card, paint::radius(2.0 * s), super::steam_skin::SpPalette::GREYNEUTRAL_6);
        p.rect_stroke(card, paint::radius(2.0 * s), egui::Stroke::new(1.0, super::steam_skin::SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
    }
    let av = Rect::from_min_size(pos2(left, y), vec2(184.0 * s, 184.0 * s));
    let av_r = if steam_skin { paint::radius(2.0 * s) } else { paint::radius(92.0 * s) };
    if !w::paint_cover(ui, av, &art::avatar_full(fr.avatar_hash.as_deref()), av_r) {
        if steam_skin {
            p.rect_filled(av, av_r, super::steam_skin_views::STEAM_BG_DEEP);
        } else {
            p.circle_filled(av.center(), 92.0 * s, f.t.raised);
        }
    }
    if steam_skin {
        p.rect_stroke(av, av_r, egui::Stroke::new(4.0 * s, color), egui::StrokeKind::Inside);
    } else {
        p.circle_stroke(av.center(), 96.0 * s, egui::Stroke::new(4.0 * s, color));
    }
    let tx = av.right() + 44.0 * s;
    let tw = f.view.right() - f.pad - tx;
    paint::line(&p, pos2(tx, av.center().y - 10.0 * s), Align2::LEFT_BOTTOM, &fr.display_name(), w::font_bold(52.0 * s), f.t.text, tw);
    paint::line(&p, pos2(tx, av.center().y + 6.0 * s), Align2::LEFT_TOP, &crate::shell::status_text(&f.app.state, &fr), w::font_medium(26.0 * s), color, tw);
    if let Some(g) = fr.game_app_id.filter(|_| fr.in_game()) {
        bp.bg_want = Some(g);
    }
    y = av.bottom() + 56.0 * s;

    // Default to the safe message composer, not the nearest invite/join
    // from the previous page. Explicit navigation and Back memory remain valid.
    bp.preferred = Some(friend_chat_id());
    let right = f.view.right() - f.pad;
    let available = (right - left).max(1.0);
    let mut x = left;
    let mut next = |bp: &mut BigPicture, ui: &mut Ui, f: &Frame, key: &str, icon: &str, label: &str, kind: Kind| {
        let id = if key == "chat" { friend_chat_id() } else { Id::unique(("bp-friend-act", key)) };
        let width = paint::pill_width(ui, true, label, s).max(240.0 * s);
        if x > left && x + width > right {
            x = left;
            y += 92.0 * s;
        }
        let at = pos2(x, y);
        x += width.min(available) + 20.0 * s;
        if width > available {
            // An invite may contain an arbitrary game title. Elide it in a bounded row.
            let rect = Rect::from_min_size(at, vec2(available, 72.0 * s));
            compact_row(bp, ui, f, id, rect, icon, label, "").activated
        } else {
            button(bp, ui, f, id, at, width, Some(icon), label, kind, None).1.activated
        }
    };
    let game = fr.game_app_id.filter(|_| fr.in_game());
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let game_name = game.map(|g| f.app.state.app_name(g).map(String::from).unwrap_or_else(|| t!("the game").to_string()));
    if let (Some(g), Some(args)) = (game, fr.join_args()) {
        if next(bp, ui, f, "join", icons::PLAY, t!("Join game"), Kind::Play) {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            crate::shell::join_friend(f.app, &fr, g, args, f.actions);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let name = game_name.clone().unwrap_or_default();
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            match f.app.local.games.iter().find(|x| x.app_id == g) {
                Some(installed) => {
                    f.actions.push(Action::JoinGame { app_id: installed.app_id, connect: args });
                    f.actions.push(Action::Toast(t!("Joining {name} in {game}…", name = fr.display_name(), game = name)));
                }
                None => f.actions.push(Action::Toast(t!("Install {game} to join {name}.", game = name, name = fr.display_name()))),
            }
        }
    }
    if next(bp, ui, f, "chat", icons::CHAT, t!("Send a message"), if game.is_some() { Kind::Secondary } else { Kind::Primary }) {
        open_chat_reviewed(bp,f,ChatTarget::Friend(id));
        return y + 112.0 * s - top;
    }
    for (i, (invite, label)) in crate::shell::invite_options(&f.app.state).into_iter().enumerate() {
        if next(bp, ui, f, &format!("invite{i}"), icons::USER_PLUS, &label, Kind::Secondary) {
            crate::shell::send_invite(f.app, &fr, invite, f.actions);
        }
    }
    if let Some(g) = game {
        if next(bp, ui, f, "game", icons::CONTROLLER, t!("Game details"), Kind::Secondary) {
            open_game(bp, f, g);
        }
    }
    if next(bp, ui, f, "profile", icons::USER_CIRCLE, t!("View profile"), Kind::Secondary) {
        bp.open(Page::Profile(id), f.now);
    }
    let mut bottom = y + 112.0 * s;
    if f.app.state.friends.get(&id) == Some(&model::Relationship::Friend)
        || super::steam_ui::voice_route_available(&f.app.state, super::steam_ui::VoiceRoute::Friends(Some(id)))
    {
        let rect = Rect::from_min_size(pos2(left,bottom), vec2(available,(52.0*s).max(paint::MIN_HIT_TARGET_PX)));
        if bp.page() == Page::Friend(id) && voice_entry(bp, ui, f, Id::unique("bp-friend-voice"), rect,
            super::steam_ui::VoiceRoute::Friends(Some(id)), None, None, ui.is_enabled(),s)
        { return rect.bottom()-top; }
        bottom = rect.bottom()+6.0*s;
    }
    let playing_cats = f
        .app
        .state
        .playing
        .and_then(|app_id| f.app.state.apps.as_ref()?.get(&app_id))
        .map(|a| a.categories.as_slice());
    if let Some(notice) = super::remote_play::friend_invite_notice(playing_cats) {
        bottom = paint::wrapped(
            ui.painter(),
            pos2(left, bottom),
            notice,
            w::font(18.0 * s),
            f.t.text_dim,
            available,
            usize::MAX,
        )
        .bottom()
            + 20.0 * s;
    }
    bottom - top
}

mod chat_emoticons;
mod chat_history;
mod chat_invites;

/// The chat's message history (scrolls with up/down while focused).
pub fn chat_history_id() -> Id {
    Id::unique("bp-chat-history")
}

/// The chat's message box (selecting it brings up the keyboard).
pub(super) fn chat_input_id() -> Id {
    Id::unique("bp-chat-input")
}

pub(super) fn chat_send_id(target: ChatTarget) -> Id {
    Id::unique(("bp-chat-send", target))
}

/// Wall-clock offset used by the existing transcript date/grouping helpers.
/// The offset participates in the layout key; changing timezones invalidates it.
fn chat_wall_offset(now: u64) -> i64 {
    #[cfg(target_os = "linux")]
    {
        let Ok(clock) = libc::time_t::try_from(now) else { return 0 };
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: clock is initialized and localtime_r writes to our private tm.
        return unsafe {
            if libc::localtime_r(&clock, tm.as_mut_ptr()).is_null() { 0 } else { tm.assume_init().tm_gmtoff as i64 }
        };
    }
    #[cfg(windows)]
    {
        // Compare dates, not just hours: UTC+14 and UTC-10 have the same clock.
        let mut local = std::mem::MaybeUninit::<windows_sys::Win32::Foundation::SYSTEMTIME>::uninit();
        // SAFETY: GetLocalTime initializes the complete SYSTEMTIME supplied by the caller.
        let local = unsafe {
            windows_sys::Win32::System::SystemInformation::GetLocalTime(local.as_mut_ptr());
            local.assume_init()
        };
        let utc_day = (now / 86_400) as i64;
        for delta in [-1_i64, 0, 1] {
            if chat_history::civil_from_days(utc_day + delta) ==
                (i64::from(local.wYear), local.wMonth as u8, local.wDay as u8)
            {
                let wall = i64::from(local.wHour) * 3600 + i64::from(local.wMinute) * 60 + i64::from(local.wSecond);
                let offset = delta * 86_400 + wall - (now % 86_400) as i64;
                // The two clock reads may straddle a second.
                return ((offset as f64 / 60.0).round() as i64 * 60).clamp(-86_400, 86_400);
            }
        }
        0
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    { let _ = now; 0 }
}

// Keep calendar and geometry inputs explicit even on a frame with identical messages.
fn chat_layout_stamp(now: u64, tz: i64, lang: i18n::Lang, scale: f32, wrap: f32, pixels: f32)
    -> (Option<i64>, i64, &'static str, u32, u32, u32)
{
    (chat_history::unix_day_number(now, tz), tz, lang.code(), scale.to_bits(), wrap.to_bits(), pixels.to_bits())
}

fn chat_row_gaps(is_group: bool, meta: chat_history::BubbleGroupMeta, has_day: bool, scale: f32) -> (f32, f32, f32) {
    let day = if has_day { 34.0 } else { 0.0 };
    let sender = if is_group && meta.show_sender { 22.0 } else { 0.0 };
    let footer = if meta.show_timestamp { 30.0 } else { 4.0 };
    (day * scale, sender * scale, footer * scale)
}

/// A conversation over the whole page: the friend at the top, the history
/// filling the middle (it scrolls), the message box at the bottom. The
/// on-screen keyboard slides up while the message box is selected, like
/// Steam's; a real keyboard types any time (Enter sends from the focused input).
/// Widths for one-row or stacked, in-bounds chat composer. Never overflow the
/// available viewport to satisfy minimum field width or localized button text.
fn chat_composer_widths(avail: f32, min_field: f32, emo: f32, send: f32, gap: f32) -> (f32, f32, f32, f32, bool) {
    let avail = avail.max(1.0);
    let gap = gap.min(avail / 4.0).max(0.0);
    let stacked = min_field + emo + send + 2.0 * gap > avail;
    if !stacked { return (avail - emo - send - 2.0 * gap, emo, send, gap, false); }
    let row = avail - gap;
    let sum = (emo + send).max(1.0);
    let (emo, send) = if sum <= row { (emo, send) } else {
        let emo = row * emo / sum;
        (emo, row - emo)
    };
    (avail, emo, send, gap, true)
}

#[test]
fn narrow_chat_composer_keeps_send_inside_viewport() {
    for width in [170.0, 240.0, 350.0, 387.0, 388.0, 600.0] {
        let (field, emo, send, gap, stack) = chat_composer_widths(width, 160.0, 112.0, 96.0, 10.0);
        assert!(field <= width && send > 0.0);
        assert!(emo + gap + send + if stack { 0.0 } else { field + gap } <= width + 0.01);
        assert_eq!(stack, width < 388.0);
    }
}

fn chat_composer_input_bottom(
    ctx: &egui::Context,
    screen: Rect,
    view_bottom: f32,
    s: f32,
    keyboard: Option<&super::osk::OskState>,
) -> f32 {
    keyboard.map_or(view_bottom, |osk| {
        // Keep the chat reservation in the same units as the painted keyboard,
        // including the live Steam theme, DPI and high-contrast setting.
        screen.bottom() - super::osk::overlay_height_for_ctx(ctx, screen, s, osk)
    })
}

#[cfg(test)]
mod w22_chat_osk_tests {
    use super::*;
    use super::super::{
        osk,
        osk_prefs::{OskInputLanguage, OskPositionMode, OskPreferences, OskThemePreset},
        pinyin::Pinyin,
        steam_skin_switch::ActiveSkin,
    };

    fn steam_context(high_contrast: bool) -> egui::Context {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast);
        });
        ctx
    }

    fn keyboard(position: OskPositionMode, scale_pct: u8) -> osk::OskState {
        let mut state = osk::OskState::default();
        state.instant_menus = true;
        state.nav_sounds = false;
        state.apply_preferences(OskPreferences {
            position,
            scale_pct,
            theme: OskThemePreset::SteamDeckDefault,
            key_hover_haptics: false,
            ..Default::default()
        });
        state
    }

    fn close_to(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 0.05, "{actual} vs {expected}");
    }

    fn overlay_frame(
        ctx: &egui::Context,
        state: &mut osk::OskState,
        screen: Rect,
        s: f32,
        ppp: f32,
        now: f64,
        input: osk::OskInput,
    ) -> (f32, Option<Rect>, Vec<osk::OverlayAction>) {
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(now),
            focused: true,
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let mut frame = None;
        let mut out = ctx.run_ui(raw, |ui| {
            let bottom = chat_composer_input_bottom(ui.ctx(), screen, screen.bottom(), s, Some(state));
            let actions = osk::draw_overlay(state, ui, &ui::Theme::default(), s, screen, now, "Send", input);
            frame = Some((bottom, osk::painted_keyboard_rect(ui.ctx()), actions));
        });
        out.textures_delta.clear();
        frame.expect("the overlay frame ran")
    }

    #[test]
    fn w22_chat_high_contrast_composer_matches_real_1080p_keyboard() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = 1.794;
        let ctx = steam_context(true);
        let mut state = keyboard(OskPositionMode::DockBottom, 100);
        let (bottom, painted, _) =
            overlay_frame(&ctx, &mut state, screen, s, 1.0, 1.0, osk::OskInput::default());
        let painted = painted.expect("visible high-contrast keyboard");
        close_to(painted.height(), 428.766);
        close_to(painted.top(), 651.234);
        close_to(bottom, painted.top());
        close_to(bottom - 12.0 * s, 629.706);
        assert_eq!(chat_composer_input_bottom(&ctx, screen, 1000.0, s, None), 1000.0);

        let plain = steam_context(false);
        let mut state = keyboard(OskPositionMode::DockBottom, 100);
        let (plain_bottom, plain_painted, _) =
            overlay_frame(&plain, &mut state, screen, s, 1.0, 1.0, osk::OskInput::default());
        let plain_painted = plain_painted.expect("visible default keyboard");
        close_to(plain_bottom, plain_painted.top());
        assert!(plain_painted.height() < painted.height());
    }

    #[test]
    fn w22_chat_keyboard_inset_preserves_dock_scale_and_narrow_composer_space() {
        use OskPositionMode::{AutoAvoidFocus, DockBottom, DockTop};
        for (width, s, ppp, scale, position, high_contrast, top) in [
            (1920.0, 1.794, 1.0, 130, DockBottom, true, false),
            (1280.0, 1.0, 1.5, 130, DockTop, false, true),
            (560.0, 1.5, 1.0, 150, DockBottom, true, false),
            (1280.0, 1.0, 1.5, 100, AutoAvoidFocus, true, true),
        ] {
            let ctx = steam_context(high_contrast);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 1080.0));
            let mut state = keyboard(position, scale);
            if position == AutoAvoidFocus {
                state.field_rect = Some(Rect::from_min_size(
                    pos2(32.0, screen.bottom() - 100.0),
                    vec2(180.0, 48.0),
                ));
            }
            let (bottom, painted, _) =
                overlay_frame(&ctx, &mut state, screen, s, ppp, 1.0, osk::OskInput::default());
            let painted = painted.expect("visible keyboard for scale and dock case");
            close_to(bottom, screen.bottom() - painted.height());
            if top {
                close_to(painted.top(), screen.top());
            } else {
                close_to(painted.bottom(), screen.bottom());
                let hit_bounds = state.rendered_key_bounds().expect("real key hit bounds");
                assert!(hit_bounds.top() + 0.05 >= painted.top());
                assert!(hit_bounds.bottom() <= painted.bottom() + 0.05);
                let available = screen.width() - 48.0 * s;
                let (field, emo, send, gap, stacked) =
                    chat_composer_widths(available, 160.0 * s, 112.0 * s, 96.0 * s, 10.0 * s);
                assert_eq!(stacked, width < 600.0);
                let used = if stacked { emo + gap + send } else { field + emo + send + 2.0 * gap };
                assert!(send > 0.0 && used <= available + 0.05);
                let button_h = (42.0 * s).max(paint::MIN_HIT_TARGET_PX);
                let send_bottom = bottom - 12.0 * s;
                let field_bottom = send_bottom - if stacked { button_h + gap } else { 0.0 };
                for lines in [1.0, 4.0] {
                    let input_h = (lines * 18.0 * s + 18.0 * s).max(button_h);
                    assert!(field_bottom - input_h > screen.top());
                    assert!(send_bottom < hit_bounds.top());
                }
            }
        }
    }

    #[test]
    fn w22_chat_inset_follows_painted_preedit_and_emoji_shells() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = 1.794;
        let ctx = steam_context(true);
        let mut state = keyboard(OskPositionMode::DockBottom, 100);
        state.allow_pinyin(true);
        state.apply_preferences(OskPreferences {
            position: OskPositionMode::DockBottom,
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin],
            key_hover_haptics: false,
            ..Default::default()
        });
        state.sync_target(Id::unique("w22-chat-test-pinyin"), "");
        let (idle_bottom, _, _) =
            overlay_frame(&ctx, &mut state, screen, s, 1.0, 1.0, osk::OskInput::default());
        let mut prior = Pinyin::default();
        prior.push('n');
        state.retry_rejected_word(prior.spelling(), &[osk::OverlayAction::Char('i')]);
        assert!(state.composing());
        let (preedit_bottom, preedit_painted, _) =
            overlay_frame(&ctx, &mut state, screen, s, 1.0, 1.1, osk::OskInput::default());
        close_to(preedit_bottom, preedit_painted.expect("painted Pinyin panel").top());
        assert!(preedit_bottom < idle_bottom);

        let ctx = steam_context(true);
        let mut state = keyboard(OskPositionMode::DockBottom, 100);
        state.sync_target(Id::unique("w22-chat-test-emoji"), "");
        let (idle_bottom, _, _) =
            overlay_frame(&ctx, &mut state, screen, s, 1.0, 1.0, osk::OskInput::default());
        let emoji_entry = Id::unique("bp-osk-emoji-tab");
        assert!(state.focus.exists(emoji_entry));
        state.focus.current = Some(emoji_entry);
        let _ = overlay_frame(
            &ctx, &mut state, screen, s, 1.0, 1.1,
            osk::OskInput { confirm: true, ..Default::default() },
        );
        let (emoji_bottom, emoji_painted, _) =
            overlay_frame(&ctx, &mut state, screen, s, 1.0, 1.2, osk::OskInput::default());
        close_to(emoji_bottom, emoji_painted.expect("painted emoji panel").top());
        assert!((emoji_bottom - idle_bottom).abs() > 0.5);
    }

    #[test]
    fn w22_chat_b_closes_only_keyboard_and_releases_reservation() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let ctx = steam_context(true);
        let mut bp = BigPicture::default();
        bp.active = true;
        let page = Page::Chat(ChatTarget::Friend(42));
        bp.open(page.clone(), 2.0);
        assert!(bp.toggle_osk());
        bp.osk = keyboard(OskPositionMode::DockBottom, 100);
        let _ = overlay_frame(&ctx, &mut bp.osk, screen, 1.794, 1.0, 2.0, osk::OskInput::default());
        let (_, _, actions) = overlay_frame(
            &ctx, &mut bp.osk, screen, 1.794, 1.0, 2.1,
            osk::OskInput { back: true, ..Default::default() },
        );
        assert_eq!(actions, vec![osk::OverlayAction::Hide]);
        // Exercise the existing local overlay close; never dispatch a message.
        assert!(bp.close_osk());
        assert!(bp.page() == page && !bp.chat_keys);
        assert_eq!(chat_composer_input_bottom(&ctx, screen, 1030.0, 1.794, None), 1030.0);
    }
}

fn chat_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, target: ChatTarget) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let right = f.view.right() - f.pad;
    let steam_skin = is_steam_skin(ui.ctx());
    let (_, transcript_bg) = chat_history::pane_surfaces(steam_skin);
    if steam_skin {
        let vp_fill = Rect::from_min_size(pos2(f.view.left(), f.view.top()), vec2(f.view.width(), f.view.height()));
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, transcript_bg);
    }
    let opened = bp.chat_for != Some(target);
    let (name, status, avatar, color, peer_status_kind) = match target {
        ChatTarget::Friend(id) => {
            let friend = f.app.state.persona(id);
            let status = if f.app.state.is_typing(id) { t!("typing…").into() } else { crate::shell::status_text(&f.app.state, &friend) };
            let kind = match FriendGroup::classify(&friend) {
                FriendGroup::InGame => super::steam_skin_views::FriendStatus::InGame,
                FriendGroup::Online => super::steam_skin_views::FriendStatus::Online,
                FriendGroup::Offline => super::steam_skin_views::FriendStatus::Offline,
            };
            (
                friend.display_name(),
                status,
                art::avatar_full(friend.avatar_hash.as_deref()),
                chat_history::presence_accent_color(&friend, &f.t, steam_skin),
                kind,
            )
        }
        ChatTarget::Group(group_id, chat_id) => {
            let Some(group) = f.app.state.chat_groups.get(&group_id) else {
                return chat_history::unavailable(bp, ui, f, top);
            };
            let Some(channel) = group.channel(chat_id).filter(|c| !c.voice_allowed) else {
                return chat_history::unavailable(bp, ui, f, top);
            };
            (
                channel.name.clone(),
                f.app.state.group_display_name(group),
                group.avatar_url.clone().unwrap_or_default(),
                if steam_skin { chat_history::STEAM_ACCENT_BLUE } else { f.t.accent },
                super::steam_skin_views::FriendStatus::Online,
            )
        }
    };
    // A missing group or channel must not consume its one-time history request.
    if opened {
        bp.chat_for = Some(target);
        bp.chat_follow = true;
    }
    let connected = f.app.state.online();
    bp.drafts.render_connected(target, connected);
    let p = ui.painter().clone();

    // Who you're talking to.
    let head_y = f.view.top() + 6.0 * s;
    let av_side = if steam_skin { 52.0 * s } else { 64.0 * s };
    let av = Rect::from_min_size(pos2(left, head_y), vec2(av_side, av_side));
    let mut head_bottom = av.bottom() + if steam_skin { 12.0 * s } else { 18.0 * s };
    if steam_skin {
        let top_bar = Rect::from_min_max(pos2(f.view.left(), f.view.top()), pos2(f.view.right(), head_bottom));
        p.rect_filled(top_bar, egui::CornerRadius::ZERO, super::steam_skin::SpPalette::GREYNEUTRAL_4);
        p.line_segment(
            [pos2(top_bar.left(), top_bar.bottom()), pos2(top_bar.right(), top_bar.bottom())],
            egui::Stroke::new((1.0 * s).max(1.0), super::steam_skin::SpPalette::FIELD_SEPARATOR),
        );
        let av_r = paint::radius(2.0 * s);
        if !w::paint_cover(ui, av, &avatar, av_r) {
            p.rect_filled(av, av_r, super::steam_skin::SpPalette::GREYNEUTRAL_6);
        }
        p.rect_stroke(av, av_r, egui::Stroke::new((2.5 * s).max(1.5), color), egui::StrokeKind::Inside);
    } else {
        if !w::paint_cover(ui, av, &avatar, paint::radius(32.0 * s)) {
            p.circle_filled(av.center(), 32.0 * s, f.t.raised);
        }
        p.circle_stroke(av.center(), 34.0 * s, egui::Stroke::new(3.0 * s, color));
    }
    let tx = av.right() + if steam_skin { 16.0 * s } else { 22.0 * s };
    let (header_right, empty_history) = if f.app.demo {
        (right, t!("No messages yet"))
    } else {
        chat_history::header(bp, ui, f, target, opened, pos2(tx, av.center().y))
    };
    let name_col = if steam_skin {
        super::steam_skin::SpPalette::HIGH_EMPHASIS
    } else {
        f.t.text
    };
    paint::line(
        &p,
        pos2(tx, av.center().y - 2.0 * s),
        Align2::LEFT_BOTTOM,
        &name,
        w::font_bold(if steam_skin { 22.0 * s } else { 32.0 * s }),
        name_col,
        header_right - tx,
    );
    paint::line(
        &p,
        pos2(tx, av.center().y + 4.0 * s),
        Align2::LEFT_TOP,
        &status,
        w::font_medium(if steam_skin { 15.0 * s } else { 20.0 * s }),
        color,
        header_right - tx,
    );

    let pending_url_key = Id::unique(("bp-chat-pending-url", target));
    let mut pending_url = ui
        .ctx()
        .data(|d| d.get_temp::<Option<String>>(pending_url_key))
        .flatten();
    let url_modal_open = steam_skin && pending_url.is_some();
    let chat_interactive = ui.is_enabled() && !url_modal_open;

    // Group text remains guarded by !voice_allowed above. This row simply
    // enters the group's separate voice page; it cannot join a channel.
    let voice_route = match target {
        ChatTarget::Friend(id) if f.app.state.friends.get(&id) == Some(&model::Relationship::Friend)
            || super::steam_ui::voice_route_available(&f.app.state, super::steam_ui::VoiceRoute::Friends(Some(id))) =>
            Some(super::steam_ui::VoiceRoute::Friends(Some(id))),
        ChatTarget::Group(group, _) if f.app.state.chat_groups.get(&group)
            .is_some_and(|g| g.voice_channels().next().is_some()) =>
            Some(super::steam_ui::VoiceRoute::Group(group)),
        _ => None,
    };
    if let Some(route) = voice_route {
        let rect = Rect::from_min_size(pos2(left,head_bottom), vec2((right-left).max(1.0), (48.0*s).max(paint::MIN_HIT_TARGET_PX)));
        if steam_skin { p.rect_filled(rect, egui::CornerRadius::ZERO, super::steam_skin::SpPalette::GREYNEUTRAL_4); }
        if bp.page() == Page::Chat(target) && voice_entry(bp, ui, f, Id::unique("bp-chat-voice"), rect, route, None, None,
            chat_interactive && !bp.chat_keys && !bp.chat_emoticon_picker, s)
        { return f.view.height(); }
        head_bottom = rect.bottom()+4.0*s;
    }

    let input_id = chat_input_id();
    let screen = ui.max_rect();
    let input_bottom = chat_composer_input_bottom(
        ui.ctx(), screen, f.view.bottom(), s, bp.chat_keys.then_some(&bp.osk),
    );

    // The message box grows to four lines and keeps the caret visible.
    let emo_label = t!("Emoticons");
    let send_label = t!("Send");
    let steam_btn_h = (42.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let emo_w = if steam_skin {
        (paint::text_width(&p, emo_label, w::font_bold(14.5 * s)) + 48.0 * s).max(112.0 * s)
    } else {
        paint::pill_width(ui, true, emo_label, s)
    };
    let send_w = if steam_skin {
        (paint::text_width(&p, send_label, w::font_bold(14.5 * s)) + 48.0 * s).max(96.0 * s)
    } else {
        paint::pill_width(ui, true, send_label, s)
    };
    let btn_gap = if steam_skin { 10.0 * s } else { 14.0 * s };
    let (field_w, emo_w, send_w, btn_gap, stacked_buttons) =
        chat_composer_widths(right - left, 160.0 * s, emo_w, send_w, btn_gap);
    let font = w::font_semibold(if steam_skin { 18.0 * s } else { 26.0 * s });
    let text_pad_x = if steam_skin { 16.0 * s } else { 32.0 * s };
    let text_w = (field_w - 2.0 * text_pad_x).max(60.0 * s);
    let input_active_steam = steam_skin && (bp.focus.current == Some(input_id) || bp.chat_keys);
    let input_fg = if input_active_steam {
        super::steam_skin::SpPalette::FOCUS_INK
    } else if steam_skin {
        super::steam_skin::SpPalette::HIGH_EMPHASIS
    } else {
        f.t.text
    };
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(egui::text::LayoutJob::simple(bp.drafts.text.clone(), font.clone(), input_fg, text_w)));
    let line_h = ui.fonts_mut(|fonts| fonts.row_height(&font));
    let lines = (galley.size().y / line_h).round().clamp(1.0, 4.0);
    let field_h = if steam_skin {
        (lines * line_h + 18.0 * s).max(steam_btn_h)
    } else {
        (lines * line_h + 34.0 * s).max(72.0 * s)
    };
    let bottom = input_bottom - if steam_skin { 12.0 * s } else { 20.0 * s };
    let button_h = if steam_skin { steam_btn_h } else { 72.0 * s };
    let field_bottom = if stacked_buttons { bottom - button_h - btn_gap } else { bottom };
    let field_h = field_h.min((field_bottom - head_bottom).max(1.0));
    let field = Rect::from_min_max(pos2(left, field_bottom - field_h), pos2(left + field_w, field_bottom));
    let button_left = if stacked_buttons { left } else { field.right() + btn_gap };
    let send_bounds = Rect::from_min_size(pos2(button_left + emo_w + btn_gap, bottom - button_h), vec2(send_w, button_h));
    let send_clip = ui.clip_rect().intersect(f.view);
    let mut send_visible = send_bounds.is_positive() && send_bounds.intersect(send_clip) == send_bounds;
    if steam_skin {
        let composer_bar = Rect::from_min_max(
            pos2(f.view.left(), field.top() - 10.0 * s),
            pos2(f.view.right(), input_bottom),
        );
        p.rect_filled(composer_bar, egui::CornerRadius::ZERO, super::steam_skin::SpPalette::GREYNEUTRAL_4);
        p.line_segment(
            [pos2(composer_bar.left(), composer_bar.top()), pos2(composer_bar.right(), composer_bar.top())],
            egui::Stroke::new((1.0 * s).max(1.0), super::steam_skin::SpPalette::FIELD_SEPARATOR),
        );
    }
    let hit = shelf_hit(chat_interactive, || {
        bp.focus.item(ui, input_id, field, ui.clip_rect(), Place::Page)
    });
    let steam_foc_field = steam_skin && (hit.focused || bp.chat_keys);
    let r = if steam_skin { 2.0 * s } else { (36.0 * s).min(field.height() / 2.0) };
    p.rect_filled(
        field,
        paint::radius(r),
        if steam_foc_field {
            super::steam_skin::SpPalette::FOCUS_BG
        } else if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_6
        } else {
            Color32::from_black_alpha(130)
        },
    );
    if !steam_foc_field {
        let stroke = if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_8
        } else {
            w::mix(f.t.accent.gamma_multiply(0.45), f.t.accent, hit.glow)
        };
        p.rect_stroke(field, paint::radius(r), egui::Stroke::new(if steam_skin { 1.0 } else { (2.0 + hit.glow) * s }, stroke), egui::StrokeKind::Inside);
    }
    if hit.focused {
        if steam_skin {
            bp.focus.hide_ring();
        } else {
            bp.focus.ring_around(field, r);
        }
    }
    let inner = field.shrink2(vec2(text_pad_x, if steam_skin { 9.0 * s } else { 17.0 * s }));
    let placeholder_col = if steam_foc_field {
        super::steam_skin::SpPalette::GREYNEUTRAL_10
    } else if steam_skin {
        super::steam_skin::SpPalette::GREYNEUTRAL_11
    } else {
        f.t.text_faint
    };
    let caret = if bp.drafts.text.is_empty() {
        p.text(
            pos2(inner.left(), inner.center().y),
            Align2::LEFT_CENTER,
            t!("Message {name}", name = name),
            w::font(if steam_skin { 17.0 * s } else { 26.0 * s }),
            placeholder_col,
        );
        Rect::from_min_size(pos2(inner.left(), inner.center().y - line_h * 0.5), vec2(0.0, line_h))
    } else {
        let cursor = galley.pos_from_cursor(egui::text::CCursor::new(bp.osk.caret));
        let scroll = (cursor.bottom() - inner.height())
            .max(0.0)
            .min(cursor.top());
        let at = pos2(inner.left(), inner.top() - scroll);
        let painter = p.with_clip_rect(inner);
        if bp.osk.selected_all {
            let sel_col = if steam_skin {
                super::steam_skin::SpPalette::BLUE_8.gamma_multiply(0.30)
            } else {
                f.t.accent.gamma_multiply(0.30)
            };
            painter.rect_filled(inner, 3.0, sel_col);
        }
        painter.galley(at, galley, input_fg);
        cursor.translate(at.to_vec2())
    };
    let blink = chat_history::caret_alpha(f.now, hit.focused || bp.chat_keys, f.app.prefs.bigpicture_instant_menus);
    if blink > 0.01 {
        let caret_col = if steam_skin { chat_history::STEAM_ACCENT_BLUE } else { f.t.accent };
        p.vline(caret.right() + 3.0 * s, (caret.top() + 3.0 * s)..=(caret.bottom() - 3.0 * s), egui::Stroke::new(3.0 * s, caret_col.gamma_multiply(blink)));
    }
    if chat_interactive && (hit.activated || (!bp.chat_keys && f.x)) {
        bp.chat_emoticon_picker = false;
        bp.chat_keys = true;
        bp.osk.reset_focus();
        bp.focus.current = Some(input_id);
    }
    let empty_box = !connected || bp.drafts.text.trim().is_empty();
    let (emo_hit, send_hit) = if steam_skin {
        use super::steam_ui::primitives::{SpButtonKind, sp_button};
        let emo_rect = Rect::from_min_size(
            pos2(button_left, bottom - steam_btn_h),
            vec2(emo_w, steam_btn_h),
        );
        let send_rect = Rect::from_min_size(
            pos2(emo_rect.right() + btn_gap, bottom - steam_btn_h),
            vec2(send_w, steam_btn_h),
        );
        let emo_kind = if bp.chat_emoticon_picker {
            SpButtonKind::InstallBlue
        } else {
            SpButtonKind::Neutral
        };
        let send_kind = if empty_box {
            SpButtonKind::Neutral
        } else {
            SpButtonKind::InstallBlue
        };
        let eh = shelf_hit(chat_interactive, || {
            sp_button(
                ui,
                &mut bp.focus,
                chat_emoticons::button_id(),
                emo_rect,
                ui.clip_rect(),
                Some(icons::SPARKLE),
                emo_label,
                emo_kind,
                None,
                s,
            )
        });
        let sh = shelf_hit(chat_interactive && send_visible, || {
            sp_button(
                ui,
                &mut bp.focus,
                chat_send_id(target),
                send_rect,
                ui.clip_rect(),
                Some(icons::SEND),
                send_label,
                send_kind,
                None,
                s,
            )
        });
        if !chat_interactive {
            let r = paint::radius(2.0 * s);
            p.rect_filled(emo_rect, r, super::steam_skin::SpPalette::GREYNEUTRAL_7);
            paint::line(&p, emo_rect.center(), Align2::CENTER_CENTER, emo_label, w::font_bold(14.5 * s), super::steam_skin::SpPalette::HIGH_EMPHASIS, (emo_rect.width() - 12.0 * s).max(1.0));
            p.rect_filled(send_rect, r, if empty_box { super::steam_skin::SpPalette::GREYNEUTRAL_7 } else { super::steam_skin::SpPalette::BLUE_8 });
            paint::line(&p, send_rect.center(), Align2::CENTER_CENTER, send_label, w::font_bold(14.5 * s), super::steam_skin::SpPalette::HIGH_EMPHASIS, (send_rect.width() - 12.0 * s).max(1.0));
        }
        (eh, sh)
    } else {
        let (emo_rect, eh) = button(
            bp,
            ui,
            f,
            chat_emoticons::button_id(),
            pos2(button_left, bottom - 72.0 * s),
            emo_w,
            Some(icons::SPARKLE),
            emo_label,
            if bp.chat_emoticon_picker { Kind::Primary } else { Kind::Secondary },
            None,
        );
        let (actual_send, sh) = button(
            bp,
            ui,
            f,
            chat_send_id(target),
            pos2(emo_rect.right() + btn_gap, bottom - 72.0 * s),
            send_w,
            Some(icons::SEND),
            send_label,
            if empty_box { Kind::Secondary } else { Kind::Primary },
            None,
        );
        send_visible = actual_send.is_positive() && actual_send.intersect(send_clip) == actual_send;
        (eh, sh)
    };
    if chat_interactive && (emo_hit.activated || (!bp.chat_keys && f.y)) {
        bp.chat_emoticon_picker = !bp.chat_emoticon_picker;
        if bp.chat_emoticon_picker {
            bp.chat_keys = false;
            bp.focus.current = Some(chat_emoticons::first_item_id());
        } else {
            bp.focus.current = Some(input_id);
        }
        ui.ctx().request_repaint();
    }
    if chat_interactive && !empty_box && send_visible && send_hit.activated && !bp.osk.composing() {
        bp.drafts.request(target);
    }
    if chat_interactive {
        bp.preferred = Some(input_id);
    }

    // Inline draft preview strip + optional 6-column emoticon picker tray above the composer.
    // (In Steam mode, external URL confirmation renders as a centered D01 modal shell below.)
    let mut stack_bottom = field.top() - 12.0 * s;
    if !steam_skin
        && let Some(confirm_url) = pending_url.clone()
    {
        let bar_h = 92.0 * s;
        let bar = Rect::from_min_max(pos2(left, stack_bottom - bar_h), pos2(right, stack_bottom));
        let rad = paint::radius(14.0 * s);
        p.rect_filled(bar, rad, f.t.surface);
        p.rect_stroke(bar, rad, egui::Stroke::new(1.0 * s, f.t.border), egui::StrokeKind::Inside);

        let cancel_label = t!("Cancel");
        let open_label = t!("Open in browser");
        let cancel_w = paint::pill_width(ui, false, cancel_label, s);
        let open_w = paint::pill_width(ui, true, open_label, s);
        let btn_y = bar.center().y - 36.0 * s;
        let open_x = bar.right() - 14.0 * s - open_w;
        let cancel_x = open_x - 12.0 * s - cancel_w;
        let text_w = (cancel_x - bar.left() - 28.0 * s).max(120.0 * s);
        paint::line(
            &p,
            pos2(bar.left() + 16.0 * s, bar.top() + 16.0 * s),
            Align2::LEFT_TOP,
            t!("Open in browser"),
            w::font_semibold(18.0 * s),
            f.t.text,
            text_w,
        );
        paint::line(
            &p,
            pos2(bar.left() + 16.0 * s, bar.top() + 46.0 * s),
            Align2::LEFT_TOP,
            &confirm_url,
            w::font(16.0 * s),
            f.t.text_dim,
            text_w,
        );
        let cancel_id = Id::unique(("bp-chat-url-cancel", target));
        bp.preferred = Some(cancel_id);
        let (_, cancel_hit) = button(bp, ui, f, cancel_id, pos2(cancel_x, btn_y), cancel_w, None, cancel_label, Kind::Primary, None);
        let (_, open_hit) = button(bp, ui, f, Id::unique(("bp-chat-url-open", target)), pos2(open_x, btn_y), open_w, Some(icons::EXTERNAL), open_label, Kind::Secondary, None);
        if cancel_hit.activated {
            pending_url = None;
            ui.ctx().request_repaint();
        } else if open_hit.activated {
            if let Some(safe_url) = ui::steam_text::validate_chat_url(&confirm_url) {
                crate::links::open_http(&safe_url);
            }
            pending_url = None;
            ui.ctx().request_repaint();
        }
        stack_bottom -= bar_h + 10.0 * s;
    }
    stack_bottom -= chat_emoticons::draw_draft_preview(ui, f, left, right, stack_bottom, &bp.drafts.text, steam_skin);
    if bp.chat_emoticon_picker {
        let (tray_h, picked) = chat_emoticons::draw_tray(bp, ui, f, left, right, stack_bottom, head_bottom, steam_skin);
        stack_bottom -= tray_h;
        if let Some(token) = picked {
            if chat_emoticons::insert_token(&mut bp.osk, &mut bp.drafts.text, &token) {
                ui.ctx().request_repaint();
            }
            bp.chat_emoticon_picker = false;
            bp.focus.current = Some(input_id);
        }
    }

    // The history fills the rest and scrolls; newest at the bottom.
    let mut area = Rect::from_min_max(pos2(left, head_bottom), pos2(right, stack_bottom - 6.0 * s));
    if chat_invites::shortcut(bp, ui, f, target, &mut area) {
        return f.view.height();
    }
    if area.height() < 40.0 * s {
        return f.view.height();
    }
    let me = f.app.state.steam_id;
    let messages: Vec<_> = match target {
        ChatTarget::Friend(id) => f.app.state.chats.get(&id).into_iter().flatten()
            .map(|m| (m.from, m.time, chat_invites::body(&f.app.state, &m.text, m.invite.as_ref()), m.invite.is_some())).collect(),
        ChatTarget::Group(group, room) => f.app.state.group_messages.get(&(group, room)).into_iter().flatten()
            .filter(|m| chat_invites::visible(m))
            .map(|m| {
                let text = chat_invites::body(&f.app.state, &m.text, m.invite.as_ref());
                (m.from, m.time, text, m.invite.is_some())
            }).collect(),
    };
    let hist = shelf_hit(chat_interactive, || {
        bp.focus.item(ui, chat_history_id(), area, ui.clip_rect(), Place::Page)
    });
    if steam_skin {
        use super::steam_skin_views as ssv;
        let frame_layout = ssv::FriendsChatLayout {
            #[cfg(test)]
            bounds: area,
            #[cfg(test)]
            roster_rect: Rect::NOTHING,
            chat_rect: area,
            chat_header_rect: Rect::NOTHING,
            chat_messages_rect: area.shrink(2.0),
            chat_input_rect: Rect::NOTHING,
            #[cfg(test)]
            sections: Vec::new(),
            bubbles: Vec::new(),
        };
        ssv::paint_chat_bubbles(&p, &frame_layout, &[], &name, peer_status_kind, f.app.prefs.hide_chat_previews, s);
    } else {
        p.rect_filled(area, paint::radius(18.0 * s), transcript_bg);
    }
    if hist.focused {
        if steam_skin {
            bp.focus.hide_ring();
            p.rect_stroke(
                area,
                paint::radius(2.0 * s),
                egui::Stroke::new((2.0 * s).max(1.5), super::steam_skin::SpPalette::FOCUS_BG),
                egui::StrokeKind::Inside,
            );
        } else {
            bp.focus.ring_around(area, 18.0 * s);
        }
    }
    let pad = 22.0 * s;
    let wrap = (area.width() * 0.68).max(200.0 * s);
    let wrap_tenths = (wrap * 10.0).round() as i32;
    let font_tenths = (22.0 * s * 10.0).round() as i32;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |clock| clock.as_secs());
    let tz = chat_wall_offset(now);
    let lang = i18n::language();
    let is_group = matches!(target, ChatTarget::Group(_, _));
    let bubble_fg = if steam_skin { super::steam_skin_views::STEAM_TEXT_PRIMARY } else { f.t.text };
    let msg_fingerprint = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (me, steam_skin, bubble_fg.to_array(), chat_layout_stamp(now, tz, lang, s, wrap, ui.ctx().pixels_per_point())).hash(&mut h);
        messages.len().hash(&mut h);
        for (from, time, text, _) in &messages {
            from.hash(&mut h);
            time.hash(&mut h);
            text.hash(&mut h);
        }
        h.finish()
    };
    // Retain only the current plan, not an ever-growing map of histories. The
    // typed layout cache lives in mod.rs; keep its existing shape unchanged.
    type Plan = std::sync::Arc<Vec<(chat_history::BubbleGroupMeta, Option<String>)>>;
    let plan_id = Id::unique(("bp-chat-row-plan", bp.in_game()));
    let rows = ui.ctx().data(|d| d.get_temp::<(u64, Plan)>(plan_id))
        .filter(|(key, _)| *key == msg_fingerprint).map(|(_, plan)| plan).unwrap_or_else(|| {
            let clocks: Vec<_> = messages.iter().map(|m| (m.0, m.1)).collect();
            let plan = std::sync::Arc::new(chat_history::transcript_rows(&clocks, now, tz, lang));
            ui.ctx().data_mut(|d| d.insert_temp(plan_id, (msg_fingerprint, plan.clone())));
            plan
        });
    let cache_valid = bp.chat_layout_cache.as_ref().is_some_and(|c| {
        c.target == target
            && c.fingerprint == msg_fingerprint
            && c.wrap_tenths == wrap_tenths
            && c.font_tenths == font_tenths
    });
    if !cache_valid {
        let body = w::font(22.0 * s);
        let mut laid = Vec::with_capacity(messages.len());
        let mut total = pad;
        for ((from, time, text, _), (meta, separator)) in messages.iter().zip(rows.iter()) {
            let (day_h, sender_h, footer_h) = chat_row_gaps(is_group, *meta, separator.is_some(), s);
            total += day_h + sender_h;
            let job = chat_history::transcript_layout_job(text, body.clone(), bubble_fg, wrap);
            let g = ui.fonts_mut(|fonts| fonts.layout_job(job));
            let pieces = ui::steam_text::parse(text, ui::steam_text::Mode::Chat);
            let mut size = g.size() + vec2(36.0 * s, 24.0 * s);
            if chat_emoticons::has_preview_media(&pieces) {
                let min_size = chat_emoticons::media_bubble_min_size(&pieces, 22.0 * s, s, wrap);
                size.x = size.x.max(min_size.x);
                size.y = size.y.max(min_size.y);
            }
            laid.push((total, size, *from == me, g, *time));
            total += size.y + footer_h;
        }
        total += pad - 8.0 * s;
        bp.chat_layout_cache = Some(super::ChatLayoutCache {
            target,
            fingerprint: msg_fingerprint,
            wrap_tenths,
            font_tenths,
            laid,
            total,
        });
    }
    let total = bp.chat_layout_cache.as_ref().unwrap().total;
    let view_h = area.height();
    let max = (total - view_h).max(0.0);
    let key = format!("chat-{target:?}");
    // The mouse wheel; up/down while the history is focused (see mod.rs).
    let wheel = if ui.rect_contains_pointer(area) { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
    let nudge = std::mem::take(&mut bp.chat_nudge);
    let mut follow = bp.chat_follow;
    let sc = bp.scroller(&key);
    if wheel != 0.0 {
        sc.target -= wheel;
        follow = false;
    }
    if nudge != 0.0 {
        sc.target += nudge * 180.0 * s;
        follow = false;
    }
    if follow {
        sc.target = max;
    }
    sc.clamp(total, view_h);
    // Back at the bottom: new messages keep it there again.
    if sc.target >= max - 1.0 {
        follow = true;
    }
    sc.step(ui);
    let pos = sc.pos;
    let edges = (sc.target <= 0.5, sc.target >= max - 0.5);
    bp.chat_follow = follow;
    bp.chat_edges = edges;
    // The scroll target may reach the bottom before the animated viewport does.
    let visible = connected && !f.app.demo && ui.opacity() >= 0.99 && edges.1 && bp.chat_visible(target, ui.ctx())
        && f.app.state.phase == client::state::Phase::LoggedIn;
    let tail = messages.last().map(|(_, time, _, _)| *time);
    match target {
        ChatTarget::Friend(id) => {
            if f.app.state.unread.get(&id).is_some_and(|n| *n > 0)
                && super::chat_drafts::caught_up(visible, max - pos, tail, 0)
            {
                f.actions.push(Action::MarkRead(id));
            }
        }
        ChatTarget::Group(group_id, chat_id) => {
            if let Some(channel) = f.app.state.chat_groups.get(&group_id).and_then(|g| g.channel(chat_id))
                && channel.has_unread()
                && let Some(last) = f.app.state.group_messages.get(&(group_id, chat_id)).and_then(|v| v.last())
                && (last.group_id, last.chat_id) == (group_id, chat_id)
                && chat_invites::visible(last)
                && chat_history::group_history_current(
                    Some((last.time, last.from)), channel.time_last_message, channel.accountid_last_message,
                )
                && super::chat_drafts::caught_up(visible, max - pos, tail, last.time.max(u64::from(channel.time_last_message)))
            {
                f.actions.push(Action::MarkGroupRead { group_id, chat_id });
            }
        }
    }
    let clip = p.with_clip_rect(area.shrink(2.0));
    let chat_dim_col = if steam_skin {
        super::steam_skin::SpPalette::GREYNEUTRAL_11
    } else {
        f.t.text_dim
    };
    let chat_faint_col = if steam_skin {
        super::steam_skin::SpPalette::GREYNEUTRAL_11
    } else {
        f.t.text_faint
    };
    let chat_sender_col = if steam_skin {
        super::steam_skin::SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    let mut rich_theme = f.t.clone();
    if steam_skin {
        rich_theme.text = super::steam_skin::SpPalette::HIGH_EMPHASIS;
        rich_theme.text_dim = super::steam_skin::SpPalette::GREYNEUTRAL_11;
        rich_theme.text_faint = super::steam_skin::SpPalette::GREYNEUTRAL_11;
        rich_theme.accent = super::steam_skin::SpPalette::BLUE_8;
        rich_theme.surface = super::steam_skin::SpPalette::GREYNEUTRAL_6;
        rich_theme.border = super::steam_skin::SpPalette::GREYNEUTRAL_8;
    }
    if messages.is_empty() {
        paint::line(&p, area.center(), Align2::CENTER_CENTER, empty_history, w::font(22.0 * s), chat_faint_col, area.width() - 24.0 * s);
    }
    // Borrow cache temporarily without cloning the entire layout vector.
    let cache = bp.chat_layout_cache.take();
    if let Some(cache) = cache {
        for (((at, size, mine, g, time), (from, _, text, invited)), (meta, separator)) in
            cache.laid.iter().zip(&messages).zip(rows.iter())
        {
            let (at, size, mine, time) = (*at, *size, *mine, *time);
            let y = area.top() + at - pos;
            let (day_h, sender_h, _) = chat_row_gaps(is_group, *meta, separator.is_some(), s);
            if y - sender_h - day_h > area.bottom() || y + size.y + 30.0 * s < area.top() {
                continue;
            }
            let bx = if mine { area.right() - pad - size.x } else { area.left() + pad };
            let bubble = Rect::from_min_size(pos2(bx, y), size);
            if let Some(label) = separator {
                paint::line(&clip, pos2(area.center().x, y - sender_h - day_h * 0.5),
                    Align2::CENTER_CENTER, label, w::font(17.0 * s), chat_dim_col, area.width() - 2.0 * pad);
            }
            if sender_h > 0.0 {
                let label = chat_history::sanitize_display_text(&f.app.state.persona(*from).display_name());
                let (x, align) = if mine { (bubble.right(), Align2::RIGHT_BOTTOM) } else { (bx, Align2::LEFT_BOTTOM) };
                paint::line(&clip, pos2(x, y - 2.0 * s), align, &label, w::font(16.0 * s), chat_sender_col, wrap);
            }
            let link = if *invited { None } else { text.split_whitespace().find_map(|word| {
                crate::builtin::hub::route(word.trim_matches(|ch| matches!(ch, '(' | ')' | '<' | '>' | ',' | '.')))
            }) };
            let pieces = ui::steam_text::parse(text, ui::steam_text::Mode::Chat);
            let external_url = if *invited {
                None
            } else {
                pieces.iter().find_map(|piece| match piece {
                    ui::steam_text::Piece::Text(_, st) | ui::steam_text::Piece::Emoticon(_, st) => {
                        st.link.as_deref().and_then(ui::steam_text::validate_chat_url)
                    }
                    _ => None,
                })
            };
            let message_id = Id::unique(("bp-message", target, time, at.to_bits()));
            let mut steam_bubble_focused = false;
            let response = if let Some(link) = link {
                let hit = shelf_hit(chat_interactive, || {
                    bp.focus.item(ui, message_id, bubble.intersect(area), area, Place::Page)
                });
                if hit.focused {
                    if steam_skin {
                        bp.focus.hide_ring();
                        steam_bubble_focused = true;
                    } else {
                        bp.focus.ring_around(bubble.intersect(area), 16.0 * s);
                    }
                }
                if chat_interactive && hit.activated {
                    let (page, arg) = link.to_page();
                    f.actions.push(Action::Navigate { page, arg });
                }
                hit.response
            } else if let Some(ext_url) = external_url {
                let hit = shelf_hit(chat_interactive, || {
                    bp.focus.item(ui, message_id, bubble.intersect(area), area, Place::Page)
                });
                if hit.focused {
                    if steam_skin {
                        bp.focus.hide_ring();
                        steam_bubble_focused = true;
                    } else {
                        bp.focus.ring_around(bubble.intersect(area), 16.0 * s);
                    }
                }
                if chat_interactive && hit.activated {
                    // A7: opening any external URL from Big Picture requires explicit confirmation.
                    pending_url = Some(ext_url);
                    ui.ctx().request_repaint();
                }
                hit.response
            } else {
                let visible = bubble.intersect(area);
                (chat_interactive && visible.is_positive())
                    .then(|| ui.interact(visible, message_id, egui::Sense::click()))
            };
            if let Some(response) = response {
                response.context_menu(|ui| {
                    if ui.button(t!("Copy")).clicked() {
                        ui.ctx().copy_text(text.clone());
                        ui.close();
                    }
                });
            }
            clip.rect_filled(
                bubble,
                chat_history::bubble_corner_radius(meta.position, mine, if steam_skin { 6.0 * s } else { 16.0 * s }),
                chat_history::bubble_fill(mine, &f.t, steam_skin),
            );
            if steam_bubble_focused {
                clip.rect_stroke(
                    bubble.intersect(area),
                    paint::radius(2.0 * s),
                    egui::Stroke::new((2.0 * s).max(1.5), super::steam_skin::SpPalette::FOCUS_BG),
                    egui::StrokeKind::Inside,
                );
            }
            if ui::steam_text::has_rich_content(&pieces) {
                let inner = bubble.shrink2(vec2(18.0 * s, 12.0 * s));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
                child.set_clip_rect(child.clip_rect().intersect(area.shrink(2.0)));
                if !chat_interactive {
                    child.disable();
                }
                if let Some(clicked_url) = ui::steam_text::show_pieces(&mut child, &rich_theme, &pieces, 22.0 * s, bubble_fg) {
                    if let Some(hub_link) = crate::builtin::hub::route(&clicked_url) {
                        let (page, arg) = hub_link.to_page();
                        f.actions.push(Action::Navigate { page, arg });
                    } else if let Some(safe_url) = ui::steam_text::validate_chat_url(&clicked_url) {
                        pending_url = Some(safe_url);
                        ui.ctx().request_repaint();
                    }
                }
            } else {
                clip.galley(bubble.min + vec2(18.0 * s, 12.0 * s), g.clone(), bubble_fg);
            }
            let (anchor, align) = if mine { (bubble.right_bottom() + vec2(-4.0 * s, 4.0 * s), Align2::RIGHT_TOP) } else { (bubble.left_bottom() + vec2(4.0 * s, 4.0 * s), Align2::LEFT_TOP) };
            if meta.show_timestamp && time != 0 {
                clip.text(anchor, align, chat_history::format_message_timestamp(time, tz), w::font(15.0 * s), chat_faint_col);
            }
        }
        bp.chat_layout_cache = Some(cache);
    }

    // Centered SteamOS `D01` external-URL confirmation modal (Cancel strictly first & default-focused).
    if steam_skin
        && let Some(confirm_url) = pending_url.clone()
    {
        use super::steam_skin::SpPalette;
        use super::steam_ui::modals::{confirm_card_width, zoo};
        let modal_screen = ui.max_rect();
        let card_w = confirm_card_width(modal_screen, s);
        let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
        let card_h = (220.0 * s).min((modal_screen.height() - 32.0 * s).max(160.0));
        let card = Rect::from_center_size(modal_screen.center(), vec2(card_w, card_h));
        let chrome = zoo::paint_d01_modal_shell(ui, modal_screen, card, 1.0, s, ui.is_enabled());
        let pad_x = 28.0 * s;
        let inner_w = (card_w - 2.0 * pad_x).max(120.0 * s);
        let mut cy = card.top() + 24.0 * s;
        zoo::paint_zoo_section_heading(
            ui.painter(),
            card.left() + pad_x,
            &mut cy,
            inner_w,
            t!("Open in browser"),
            true,
            s,
        );
        paint::wrapped(
            ui.painter(),
            pos2(card.left() + pad_x, cy),
            &confirm_url,
            w::font(15.5 * s),
            SpPalette::FIELD_LABEL,
            inner_w,
            3,
        );
        let btn_gap = zoo::MODAL_BUTTON_ROW_GAP_CSS * s;
        let btn_w = ((inner_w - btn_gap) * 0.5).max(80.0 * s);
        let by = card.bottom() - 24.0 * s - btn_h;
        let cancel_r = Rect::from_min_size(pos2(card.left() + pad_x, by), vec2(btn_w, btn_h));
        let open_r = Rect::from_min_size(pos2(cancel_r.right() + btn_gap, by), vec2(btn_w, btn_h));
        let modal_clip = card.intersect(modal_screen);
        let cancel_id = Id::unique(("bp-chat-url-cancel", target));
        let open_id = Id::unique(("bp-chat-url-open", target));
        bp.preferred = Some(cancel_id);
        let cancel_hit = zoo::zoo_focus_button(
            ui,
            &mut bp.focus,
            cancel_id,
            cancel_r,
            modal_clip,
            Some(icons::X),
            t!("Cancel"),
            zoo::ZooButtonState::Idle,
            false,
            true,
            s,
        );
        let open_hit = zoo::zoo_focus_button(
            ui,
            &mut bp.focus,
            open_id,
            open_r,
            modal_clip,
            Some(icons::EXTERNAL),
            t!("Open in browser"),
            zoo::ZooButtonState::PrimaryBlue,
            false,
            true,
            s,
        );
        if cancel_hit.activated || chrome.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            pending_url = None;
            bp.focus.current = Some(chat_history_id());
            bp.focus.by_pointer = false;
            ui.ctx().request_repaint();
        } else if open_hit.activated {
            if let Some(safe_url) = ui::steam_text::validate_chat_url(&confirm_url) {
                crate::links::open_http(&safe_url);
            }
            pending_url = None;
            bp.focus.current = Some(chat_history_id());
            bp.focus.by_pointer = false;
            ui.ctx().request_repaint();
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(pending_url_key, pending_url));
    // Where you are in a long conversation.
    if max > 0.0 {
        let track = Rect::from_min_max(pos2(area.right() - 10.0 * s, area.top() + 14.0 * s), pos2(area.right() - 5.0 * s, area.bottom() - 14.0 * s));
        let h = (track.height() * view_h / total).max(30.0 * s);
        let y = track.top() + (track.height() - h) * (pos / max).clamp(0.0, 1.0);
        p.rect_filled(Rect::from_min_size(pos2(track.left(), y), vec2(track.width(), h)), paint::radius(3.0 * s), Color32::from_white_alpha(70));
    }
    f.view.height()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InventoryTarget {
    owner: model::SteamId,
    app_id: Option<AppId>,
    listings: bool,
}

fn parse_inventory_arg(arg: Option<&str>, self_id: model::SteamId) -> InventoryTarget {
    if arg == Some("listings") {
        return InventoryTarget { owner: self_id, app_id: None, listings: true };
    }
    let mut parts = arg.unwrap_or_default().split('/');
    let owner = parts
        .next()
        .and_then(|s| s.parse::<model::SteamId>().ok())
        .filter(|id| *id != 0)
        .unwrap_or(self_id);
    let app_id = parts.next().and_then(|s| s.parse::<AppId>().ok()).filter(|a| *a != 0);
    InventoryTarget { owner, app_id, listings: false }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InventoryControlAction {
    TradeOffers(String),
    CommunityMarket,
    ToggleListings,
    SelectApp { app_id: AppId, context: u64 },
    SelectItem { app_id: AppId, context: u64, asset_id: u64 },
    Sale(StripSale),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InventoryControl {
    id: Id,
    icon: Option<&'static str>,
    label: String,
    active: bool,
    action: InventoryControlAction,
}

/// Allocate natural item widths. When one line cannot hold all the chips, share the
/// available width in two balanced rows (more at very narrow sizes). Short names
/// keep their natural width; longer names share the rest and paint::line ellipsizes.
fn inventory_item_chip_layout(widths: &[f32], width: f32, gap: f32, min_chip: f32) -> Vec<(usize, f32, f32)> {
    if widths.is_empty() || width <= 0.0 { return Vec::new(); }
    let n = widths.len();
    let gap = gap.max(0.0);
    let capacity = ((width + gap) / (min_chip.max(1.0) + gap)).floor().max(1.0) as usize;
    let per_row = if widths.iter().sum::<f32>() + (n - 1) as f32 * gap <= width {
        n
    } else {
        n.div_ceil(2).min(capacity).max(1)
    };
    let mut result = Vec::with_capacity(n);
    for (row, natural) in widths.chunks(per_row).enumerate() {
        let mut room = (width - (natural.len() - 1) as f32 * gap).max(0.0);
        let mut sorted = natural.to_vec();
        sorted.sort_by(f32::total_cmp);
        let mut cap = width;
        for (idx, &w) in sorted.iter().enumerate() {
            cap = room / (sorted.len() - idx) as f32;
            if w >= cap { break; }
            room -= w;
        }
        let mut x = 0.0;
        for &w in natural {
            let shown = w.min(cap).min((width - x).max(0.0));
            result.push((row, x, shown));
            x += shown + gap;
        }
    }
    result
}

fn build_inventory_controls(
    target: &InventoryTarget,
    self_id: model::SteamId,
    is_friend: bool,
    apps: &[InventoryTab],
    active: Option<(AppId, u64)>,
    selected_asset: Option<u64>,
    items: &[(&model::InventoryItem, u64)],
    sale: Option<StripSale>,
) -> (Vec<InventoryControl>, Vec<InventoryControl>) {
    let mine = target.owner != 0 && target.owner == self_id;
    let mut primary = Vec::new();
    if mine {
        primary.push(InventoryControl {
            id: Id::unique("bp-inv-trade-offers"),
            icon: Some(icons::SWAP),
            label: t!("Trade offers").into(),
            active: false,
            action: InventoryControlAction::TradeOffers(format!(
                "https://steamcommunity.com/profiles/{}/tradeoffers/",
                target.owner
            )),
        });
    } else if target.owner != 0 && is_friend {
        let account = target.owner & 0xFFFF_FFFF;
        primary.push(InventoryControl {
            id: Id::unique("bp-inv-offer-trade"),
            icon: Some(icons::SWAP),
            label: t!("Offer a trade").into(),
            active: false,
            action: InventoryControlAction::TradeOffers(format!(
                "https://steamcommunity.com/tradeoffer/new/?partner={account}"
            )),
        });
    }
    primary.push(InventoryControl {
        id: Id::unique("bp-inv-market"),
        icon: Some(icons::STOREFRONT),
        label: t!("Community Market").into(),
        active: false,
        action: InventoryControlAction::CommunityMarket,
    });
    if mine {
        primary.push(InventoryControl {
            id: Id::unique("bp-inv-listings"),
            icon: Some(icons::BACKPACK),
            label: t!("My listings").into(),
            active: target.listings,
            action: InventoryControlAction::ToggleListings,
        });
    }
    // Each arrow selects the first real entry on the adjacent page; focus
    // follows its stable ID. No offsets survive an owner/filter/context change.
    let game_start = apps.iter().position(|t| Some((t.0, t.1)) == active).unwrap_or(0) / 4 * 4;
    let tab_chip = |tab: &InventoryTab, arrow: Option<bool>| InventoryControl {
        id: Id::unique(("bp-inv-app", target.owner, tab.0, tab.1, arrow)),
        icon: None,
        label: match arrow { Some(false) => t!("Previous").into(), Some(true) => t!("Next").into(), None => tab.2.clone() },
        active: arrow.is_none() && !target.listings && active == Some((tab.0, tab.1)),
        action: InventoryControlAction::SelectApp { app_id: tab.0, context: tab.1 },
    };
    if game_start > 0 { primary.push(tab_chip(&apps[game_start - 4], Some(false))); }
    primary.extend(apps.iter().skip(game_start).take(4).map(|tab| tab_chip(tab, None)));
    if let Some(tab) = apps.get(game_start + 4) { primary.push(tab_chip(tab, Some(true))); }

    let mut item_controls = Vec::new();
    if !target.listings && let Some((app_id, context)) = active {
        let start = items.iter().position(|(i, _)| Some(i.asset_id) == selected_asset).unwrap_or(0) / 6 * 6;
        let item_chip = |i: &model::InventoryItem, arrow: Option<bool>| InventoryControl {
            id: Id::unique(("bp-inv-item", target.owner, app_id, context, i.asset_id, arrow)),
            icon: None,
            label: match arrow { Some(false) => t!("Previous").into(), Some(true) => t!("Next").into(), None => i.name.clone() },
            active: arrow.is_none() && selected_asset == Some(i.asset_id),
            action: InventoryControlAction::SelectItem { app_id, context, asset_id: i.asset_id },
        };
        if start > 0 { item_controls.push(item_chip(items[start - 6].0, Some(false))); }
        item_controls.extend(items.iter().skip(start).take(6).map(|(item, _)| item_chip(item, None)));
        if let Some((i, _)) = items.get(start + 6) { item_controls.push(item_chip(i, Some(true))); }
        if let Some(sale) = sale.filter(|r| mine && r.owner == target.owner && r.app == app_id &&
            r.context == context && selected_asset == Some(r.asset) && items.iter().any(|(i, _)| i.asset_id == r.asset)) {
            item_controls.push(InventoryControl {
                id: Id::unique(("bp-inv-sale", sale)), icon: None, active: false,
                label: match sale.kind { StripSaleKind::Retry => t!("Retry"), StripSaleKind::Preview => t!("Put up for sale") }.into(),
                action: InventoryControlAction::Sale(sale),
            });
        }
    }
    (primary, item_controls)
}

fn draw_inventory_focus_strip(
    focus: &mut super::focus::Focus,
    ui: &Ui,
    t: &ui::Theme,
    s: f32,
    area: Rect,
    primary: &[InventoryControl],
    items: &[InventoryControl],
) -> (f32, Option<InventoryControlAction>) {
    let pad_x = 18.0 * s;
    let pad_y = 12.0 * s;
    let gap_x = 10.0 * s;
    let gap_y = 8.0 * s;
    let steam_skin = is_steam_skin(ui.ctx());
    let row_h = if steam_skin { (44.0 * s).max(44.0) } else { 44.0 * s };
    let item_h = if steam_skin { (40.0 * s).max(44.0) } else { 36.0 * s };
    let clip = area.intersect(ui.clip_rect());
    let mut activated: Option<InventoryControlAction> = None;

    let draw_chip = |focus: &mut super::focus::Focus,
                     ctrl: &InventoryControl,
                     rect: Rect,
                     font_size: f32|
     -> bool {
        let hit = focus.item(ui, ctrl.id, rect, clip, Place::Page);
        if steam_skin && ui.is_enabled()
            && matches!(ctrl.action, InventoryControlAction::SelectItem { .. })
            && let Some(response) = &hit.response
        {
            super::qa_state::record_focus_label(ctrl.id, response.rect, &ctrl.label);
        }
        let clipped = ui.painter().with_clip_rect(clip.intersect(rect));
        let p = &clipped;
        let r = if steam_skin { 4.0 * s } else { rect.height() / 2.0 };
        let (fill, fg) = if steam_skin {
            if hit.focused {
                (Color32::WHITE, super::steam_skin_views::STEAM_TEXT_ON_FOCUS)
            } else if ctrl.active {
                (super::steam_skin_views::STEAM_DOWNLOAD_NET_BLUE, Color32::WHITE)
            } else {
                (super::steam_skin_views::STEAM_SURFACE_ELEVATED, super::steam_skin_views::STEAM_TEXT_PRIMARY)
            }
        } else {
            let base_bg = if ctrl.active { t.accent } else { w::mix(t.raised, Color32::WHITE, 0.06) };
            let fill = w::mix(base_bg, Color32::WHITE, 0.14 * hit.glow);
            let fg = if ctrl.active { t.on_accent } else { t.text };
            (fill, fg)
        };
        p.rect_filled(rect, paint::radius(r), fill);
        if steam_skin && !hit.focused && !ctrl.active {
            p.rect_stroke(rect, paint::radius(r), egui::Stroke::new(1.0, super::steam_skin_views::STEAM_BORDER_SUBTLE), egui::StrokeKind::Inside);
        }
        let mut text_x = rect.left() + 16.0 * s;
        if let Some(icon) = ctrl.icon {
            p.text(pos2(text_x, rect.center().y), Align2::LEFT_CENTER, icon, w::font(font_size), fg);
            text_x += font_size + 6.0 * s;
        }
        let max_w = (rect.right() - text_x - 14.0 * s).max(16.0 * s);
        paint::line(p, pos2(text_x, rect.center().y), Align2::LEFT_CENTER, &ctrl.label, w::font_semibold(font_size), fg, max_w);
        if hit.focused {
            if steam_skin {
                focus.hide_ring();
            } else {
                focus.ring_around(rect, r);
            }
        }
        hit.activated
    };

    let first_game = primary.iter().position(|c| matches!(c.action, InventoryControlAction::SelectApp { .. })).unwrap_or(primary.len());
    let (top, games) = primary.split_at(first_game);
    let sale_start = items.iter().position(|c| matches!(c.action, InventoryControlAction::Sale(_))).unwrap_or(items.len());
    let (items, sale) = items.split_at(sale_start);
    let prefer = |row: &[InventoryControl]| row.iter().find(|c| c.active).or(row.first()).map(|c| c.id);
    // Do not skip the games row when a narrow chip above aligns with an item
    // below but not a game. Horizontal navigation still uses actual geometry.
    if let Some(from) = focus.direction_source_id() {
        use super::focus::Dir;
        let in_row = |r: &[InventoryControl]| r.iter().any(|c| c.id == from);
        let next = match focus.last_dir {
            Some(Dir::Down) if focus.direction_source().is_some_and(|(_, p)| p == Place::Bar) =>
                prefer(top).or_else(|| prefer(games)).or_else(|| prefer(items)),
            Some(Dir::Down) if in_row(top) => prefer(games),
            Some(Dir::Down) if in_row(games) => prefer(items),
            Some(Dir::Down) if in_row(items) && !items.iter().any(|c| Some(c.id) == focus.current) => prefer(sale),
            Some(Dir::Up) if in_row(sale) => prefer(items),
            Some(Dir::Up) if in_row(games) => prefer(top),
            Some(Dir::Up) if in_row(items) && !items.iter().any(|c| Some(c.id) == focus.current) => prefer(games),
            _ => None,
        };
        if let Some(id) = next { focus.redirect_direction(id); }
    }
    let mut x = area.left() + pad_x;
    let mut y = area.top() + pad_y;
    let max_x = area.right() - pad_x;
    let font_primary = 18.0 * s;
    for (index, ctrl) in primary.iter().enumerate() {
        if index == first_game && index > 0 {
            x = area.left() + pad_x;
            y += row_h + gap_y;
        }
        let icon_w = if ctrl.icon.is_some() { font_primary + 6.0 * s } else { 0.0 };
        let text_w = paint::text_width(ui.painter(), &ctrl.label, w::font_semibold(font_primary));
        let chip_w = (text_w + icon_w + 32.0 * s).min((max_x - area.left() - pad_x).max(80.0 * s));
        if x > area.left() + pad_x && x + chip_w > max_x {
            x = area.left() + pad_x;
            y += row_h + gap_y;
        }
        let rect = Rect::from_min_size(pos2(x, y), vec2(chip_w, row_h));
        if draw_chip(focus, ctrl, rect, font_primary) && activated.is_none() {
            activated = Some(ctrl.action.clone());
        }
        x += chip_w + gap_x;
    }
    let mut used = (y + row_h - area.top()) + gap_y;

    if !items.is_empty() {
        let font_item = 15.0 * s;
        let widths: Vec<_> = items.iter().map(|item| {
            paint::text_width(ui.painter(), &item.label, w::font_semibold(font_item)) + 32.0 * s
        }).collect();
        let layout = inventory_item_chip_layout(&widths, (area.width() - 2.0 * pad_x).max(0.0), gap_x, 140.0 * s);
        let row_count = layout.last().map_or(0, |(row, _, _)| row + 1);
        for (item, (row, dx, chip_w)) in items.iter().zip(layout) {
            let rect = Rect::from_min_size(
                pos2(area.left() + pad_x + dx, area.top() + used + row as f32 * (item_h + gap_y)),
                vec2(chip_w, item_h),
            );
            if draw_chip(focus, item, rect, font_item) && activated.is_none() {
                activated = Some(item.action.clone());
            }
        }
        used += row_count as f32 * (item_h + gap_y);
    }

    for ctrl in sale {
        let w = (paint::text_width(ui.painter(), &ctrl.label, w::font_semibold(font_primary)) + 32.0 * s)
            .min((area.width() - 2.0 * pad_x).max(0.0));
        let rect = Rect::from_min_size(pos2(area.left() + pad_x, area.top() + used), vec2(w, row_h));
        if draw_chip(focus, ctrl, rect, font_primary) && activated.is_none() { activated = Some(ctrl.action.clone()); }
        used += row_h + gap_y;
    }
    (used, activated)
}

fn embedded_inventory_controls(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, area: Rect, arg: Option<&str>) -> f32 {
    let mut target = parse_inventory_arg(arg, f.app.state.steam_id);
    let app = &mut *f.app;
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &f.t, zoom: app.prefs.zoom, client: &app.client, actions: f.actions };
    let Some((primary, item_controls)) = app.registry.with_ext::<Inventory, _>("inventory", env, |inv, ctx| {
        let me = ctx.state.steam_id;
        if let Some(listings) = inv.strip_listings(me, target.owner) { target.listings = listings; }
        let live = inv.strip_selection(me, target.owner);
        let tabs = inventory_tabs(ctx.state, target.owner);
        let active = live.map(|(loc, _)| loc).or_else(|| {
            target.app_id.and_then(|a| tabs.iter().find(|g| g.0 == a))
                .or(tabs.first()).map(|g| (g.0, g.1))
        });
        let items = active.map(|(a, c)| inv.strip_tiles(ctx.state, target.owner, a, c)).unwrap_or_default();
        build_inventory_controls(&target, me, ctx.state.friends.get(&target.owner) == Some(&model::Relationship::Friend),
            &tabs, active, live.and_then(|(_, asset)| asset), &items, inv.strip_sale(ctx.state, target.owner))
    }) else { return 0.0; };
    bp.preferred = primary.first().map(|c| c.id);
    let (used_h, activated) = draw_inventory_focus_strip(
        &mut bp.focus,
        ui,
        &f.t,
        f.s,
        area,
        &primary,
        &item_controls,
    );
    if let Some(action) = activated {
        let env = extensions::Env { state: &app.state, local: &app.local, theme: &f.t, zoom: app.prefs.zoom, client: &app.client, actions: f.actions };
        match action {
            InventoryControlAction::Sale(sale) => {
                app.registry.with_ext::<Inventory, _>("inventory", env, |inv, ctx| {
                    if let Some(read) = inv.activate_strip_sale(ctx.state, sale) { ctx.send(read); }
                });
            }
            nav => {
                if let InventoryControlAction::SelectApp { app_id, context } = &nav {
                    app.registry.with_ext::<Inventory, _>("inventory", env, |inv, ctx| {
                        inv.strip_select_tab(ctx.state, target.owner, *app_id, *context);
                    });
                }
                activate_inventory_control(bp, f.now, &target, nav, |arg| app.registry.navigate("inventory", arg));
            }
        }
    }
    used_h
}

/// The controller strip can navigate but cannot create a toast, authorize a
/// sale, or change any market draft. Selection and embedded history move together.
fn activate_inventory_control(bp: &mut BigPicture, now: f64, target: &InventoryTarget,
    action: InventoryControlAction, mut navigate: impl FnMut(Option<&str>)) {
    let next_arg = match action {
        InventoryControlAction::TradeOffers(url) => { crate::links::open_http(&url); return; }
        InventoryControlAction::CommunityMarket => { bp.open(Page::Market(MarketTab::BuyOrders), now); return; }
        InventoryControlAction::ToggleListings => if target.listings {
            (target.owner != 0).then(|| target.owner.to_string())
        } else { Some("listings".to_owned()) },
        InventoryControlAction::Sale(_) => return, // handled only by the guarded Inventory extension
        InventoryControlAction::SelectApp { app_id, context } => {
            bp.focus.redirect_direction(Id::unique(("bp-inv-app", target.owner, app_id, context, None::<bool>)));
            Some(format!("{}/{}", target.owner, app_id))
        }
        InventoryControlAction::SelectItem { app_id, context, asset_id } => {
            if target.owner == 0 || app_id == 0 || context == 0 || asset_id == 0 { return; }
            bp.focus.redirect_direction(Id::unique(("bp-inv-item", target.owner, app_id, context, asset_id, None::<bool>)));
            Some(format!("{}/{}/{}", target.owner, app_id, asset_id))
        }
    };
    if let Some(Page::Embedded(_, cur_arg)) = bp.stack.last_mut() { *cur_arg = next_arg.clone(); }
    navigate(next_arg.as_deref());
    bp.embedded = Some(("inventory".to_owned(), next_arg));
}

fn embedded(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, page: &str, arg: Option<&str>) -> f32 {
    // Native hub_reader routes are dispatched before this common embedded handler.
    let want = (page.to_owned(), arg.map(str::to_owned));
    if bp.embedded.as_ref() != Some(&want) {
        f.app.registry.navigate(page, arg);
        bp.embedded = Some(want);
    }
    let steam_skin = is_steam_skin(ui.ctx());
    let area = f.view.shrink2(vec2(f.pad * 0.5, 6.0 * f.s));
    if steam_skin {
        let vp_fill = Rect::from_min_size(pos2(f.view.left(), f.view.top()), vec2(f.view.width(), f.view.height()));
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, super::steam_skin::SpPalette::GREYNEUTRAL_3);
        let rad = paint::radius(6.0 * f.s);
        ui.painter().rect_filled(area, rad, super::steam_skin_views::STEAM_BG_DEEP);
        ui.painter().rect_stroke(
            area,
            rad,
            egui::Stroke::new(1.0 * f.s, super::steam_skin_views::STEAM_BORDER_SUBTLE),
            egui::StrokeKind::Inside,
        );
    } else {
        ui.painter().rect_filled(area, paint::radius(14.0 * f.s), f.t.bg);
    }
    let family_shell = if page == "bp-family-management" {
        let eligible = steam_skin && !bp.in_game() && !bp.pin_modal_open() && ui.is_enabled();
        super::settings::gap8_shell_unit(bp, ui, f.view, f.s, eligible)
            .and_then(|u| super::gap8::family_header(u, f.view.width(), f.view.height()))
    } else { None };
    let content_area = if let Some(h) = family_shell {
        Rect::from_min_max(pos2((f.view.left() + h.inset).max(area.left()), f.view.top()),
            pos2((f.view.right() - h.inset).min(area.right()), area.bottom()))
    } else if page == "inventory" {
        let strip_h = embedded_inventory_controls(bp, ui, f, area, arg);
        Rect::from_min_max(
            pos2(area.left(), (area.top() + strip_h).min(area.bottom())),
            area.max,
        )
    } else {
        area
    };
    let mut builder = egui::UiBuilder::new().max_rect(content_area).layout(egui::Layout::top_down(egui::Align::Min));
    if let Some(h) = family_shell {
        builder = builder.ui_stack_info(egui::UiStackInfo::default().with_tag_value(super::gap8::FAMILY_HEADER_TAG, h));
    }
    let mut child = ui.new_child(builder);
    child.set_clip_rect(content_area.intersect(ui.clip_rect()));
    let app = &mut *f.app;
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &f.t, zoom: app.prefs.zoom, client: &app.client, actions: f.actions };
    if !app.registry.show_page(page, &mut child, env) {
        let msg_fg = if steam_skin { super::steam_skin_views::STEAM_TEXT_SECONDARY } else { f.t.text_dim };
        ui.painter().text(content_area.center(), Align2::CENTER_CENTER, t!("This page isn't available"), w::font(24.0 * f.s), msg_fg);
    }
    f.view.height()
}

#[cfg(test)]
mod store_price_tests {
    use super::{store_app_buy_label, store_tile_discount, store_tile_price};
    use i18n::t;

    #[test]
    fn big_picture_store_prices_localize_free_items_while_preserving_owned_paid_and_discounts() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let zero_cent = store::Price {
                initial: Some(0),
                final_: Some(0),
                discount: 0,
                currency: "CNY".into(),
            };
            let missing_price = store::Price::default();
            let giveaway = store::Price {
                initial: Some(6800),
                final_: Some(0),
                discount: 100,
                currency: "CNY".into(),
            };
            let paid = store::Price {
                initial: Some(6800),
                final_: Some(6800),
                discount: 0,
                currency: "CNY".into(),
            };
            let discounted = store::Price {
                initial: Some(6800),
                final_: Some(3400),
                discount: 50,
                currency: "CNY".into(),
            };

            // Owned items always show "已在库中" and suppress the discount badge.
            assert_eq!(store_tile_price(true, &zero_cent), "已在库中");
            assert_eq!(store_tile_discount(true, &zero_cent), None);
            assert_eq!(store_tile_price(true, &discounted), "已在库中");
            assert_eq!(store_tile_discount(true, &discounted), None);

            // Unowned free / 0-cent items localize to "免费".
            assert_eq!(store_tile_price(false, &zero_cent), "免费");
            assert_eq!(store_tile_discount(false, &zero_cent), None);
            // Absence of a wire quote is unknown, not a confirmed zero-price offer.
            assert_eq!(store_tile_price(false, &missing_price), "");
            assert_ne!(store_tile_price(false, &missing_price), t!("Free"));
            assert_eq!(store_tile_discount(false, &missing_price), None);

            // 100%-off 0-cent giveaway localizes to "免费" while keeping "-100%" badge.
            assert_eq!(store_tile_price(false, &giveaway), "免费");
            assert_eq!(store_tile_discount(false, &giveaway).as_deref(), Some("-100%"));

            // Paid amounts and discount badges stay intact.
            assert_eq!(store_tile_price(false, &paid), "¥ 68.00");
            assert_eq!(store_tile_discount(false, &paid), None);
            assert_eq!(store_tile_price(false, &discounted), "¥ 34.00");
            assert_eq!(store_tile_discount(false, &discounted).as_deref(), Some("-50%"));

            // Store app buy button localizes raw price_text and 0-cent details.
            let mut details = store::Details::default();
            assert_eq!(store_app_buy_label(None), t!("Buy in the store window"));
            assert_eq!(store_app_buy_label(Some(&details)), t!("Buy in the store window"));

            details.price_text = Some("Free to Play".into());
            assert_eq!(store_app_buy_label(Some(&details)), t!("Buy for {price}", price = "免费"));
            details.price_text = Some("Free".into());
            assert_eq!(store_app_buy_label(Some(&details)), t!("Buy for {price}", price = "免费"));
            details.price_text = Some("$19.99".into());
            assert_eq!(store_app_buy_label(Some(&details)), t!("Buy for {price}", price = "$19.99"));
            details.price = Some(zero_cent);
            assert_eq!(store_app_buy_label(Some(&details)), t!("Buy for {price}", price = "免费"));
            details.price = Some(discounted);
            assert_eq!(store_app_buy_label(Some(&details)), t!("Buy for {price}", price = "¥ 34.00"));
        });
    }

    #[test]
    fn store_app_compat_badges_surface_platforms_deck_and_controller_in_zh_and_en() {
        let mut details = store::Details {
            platforms: (true, true, true),
            steam_deck: store::SteamDeckCompat::Verified,
            controller_support: store::ControllerSupport::Full,
            ..Default::default()
        };

        crate::builtin::with_language(i18n::Lang::English, || {
            let badges = super::store_app_compat_badges(&details, None);
            let labels: Vec<&str> = badges.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels, vec!["Steam Deck: Verified", "Linux", "Windows", "macOS", "Full controller support"]);
        });

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let badges = super::store_app_compat_badges(&details, None);
            let labels: Vec<&str> = badges.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels, vec!["Steam Deck: 已通过验证", "Linux", "Windows", "macOS", "完全支持控制器"]);
        });

        // Falls back to PICS deck rating when store report is Unknown, and handles Partial controller support.
        details.steam_deck = store::SteamDeckCompat::Unknown;
        details.platforms = (true, false, false);
        details.controller_support = store::ControllerSupport::Partial;
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let badges = super::store_app_compat_badges(&details, Some(2));
            let labels: Vec<&str> = badges.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels[0], "Steam Deck: 可玩");
            assert_eq!(labels[1], "Windows");
            assert_eq!(labels.len(), 3);
        });

        // Unsupported and no controller support.
        details.controller_support = store::ControllerSupport::None;
        crate::builtin::with_language(i18n::Lang::English, || {
            let badges = super::store_app_compat_badges(&details, Some(1));
            let labels: Vec<&str> = badges.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels, vec!["Steam Deck: Unsupported", "Windows"]);
        });
    }

    #[test]
    fn w36_friends_viewport_reaches_all_294_rows_even_when_scroll_lags_and_pauses() {
        use super::friend_window;
        use egui::{Rect, pos2, vec2};
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        // Fixed viewport while held Down outruns eased scrolling.
        for i in 0..294 {
            let ids = friend_window(294, -3500.0, 64.0, 72.0, clip, true, Some(i));
            assert!(ids.len() <= 18 && ids.contains(&i));
            if i > 0 { assert!(ids.contains(&(i - 1))); }
            if i + 1 < 294 { assert!(ids.contains(&(i + 1))); }
        }
        let paused = friend_window(294, -3500.0, 64.0, 72.0, clip, false, Some(293));
        let expected = (0..294).filter(|i| {
            let y = -3500.0 + *i as f32 * 72.0;
            y < 720.0 && y + 64.0 > 0.0
        }).collect::<Vec<_>>();
        assert_eq!(paused, expected, "no offscreen registrations underneath a drawer");
        assert!(friend_window(0, 0.0, 64.0, 72.0, clip, true, None).is_empty());
        assert!(friend_window(294, 721.0, 64.0, 72.0, clip, false, Some(0)).is_empty());
        let edge = Rect::from_min_max(pos2(0.0, 64.0), pos2(1280.0, 72.0));
        assert!(friend_window(294, 0.0, 64.0, 72.0, edge, false, None).is_empty());
    }

    #[test]
    fn w36_friends_roster_caches_order_not_persona_snapshots() {
        use super::{BigPicture, FriendGroup, friend_roster, friend_row_id};
        let ctx = egui::Context::default();
        let mut state = client::State::default();
        let mut bp = BigPicture::default();
        let roster = |state: &client::State, bp: &BigPicture|
            friend_roster(&ctx, state, &bp.drafts, &bp.friends_collapsed);
        state.steam_id = 7001;
        for id in [1, 2, 3] { state.friends.insert(id, model::Relationship::Friend); }
        state.personas.insert(1, model::Persona { steam_id: 1, name: "Zed".into(),
            state: model::PersonaState::Online, ..Default::default() });
        let one = roster(&state, &bp);
        assert_eq!((one.total, one.online, one.first), (3, 1, Some(friend_row_id(1))));
        assert!(std::sync::Arc::ptr_eq(&one, &roster(&state, &bp)));
        state.personas.get_mut(&1).unwrap().avatar_hash = Some("changed".into());
        assert!(std::sync::Arc::ptr_eq(&one, &roster(&state, &bp)), "avatar is read live");
        state.unread.insert(1, 7);
        let unread = roster(&state, &bp);
        assert!(!std::sync::Arc::ptr_eq(&one, &unread));
        state.personas.get_mut(&1).unwrap().game_name = Some("Demo".into());
        let game = roster(&state, &bp);
        assert_eq!(game.sections[0].group, FriendGroup::InGame);
        state.personas.get_mut(&1).unwrap().nickname = Some("Alice".into());
        assert!(!std::sync::Arc::ptr_eq(&game, &roster(&state, &bp)));
        bp.friends_collapsed.insert(FriendGroup::InGame.key());
        let collapsed = roster(&state, &bp);
        assert_ne!(collapsed.first, Some(friend_row_id(1)));
        state.steam_id = 7002;
        assert!(!std::sync::Arc::ptr_eq(&collapsed, &roster(&state, &bp)));
    }

    #[test]
    fn n03_09_friends_grouping_counts_sorting_and_collapse_focus() {
        use super::{BigPicture, FriendGroup, PersonaState, group_friends, toggle_friend_group};
        let make = |id: u64, name: &str, state: PersonaState, game: Option<u32>| model::Persona {
            steam_id: id,
            name: name.into(),
            state,
            game_app_id: game,
            ..Default::default()
        };
        let all = [
            make(5, "Dave", PersonaState::Offline, None),
            make(4, "Charlie", PersonaState::Away, None),
            make(1, "Zed", PersonaState::Online, Some(553420)),
            make(3, "Bob", PersonaState::Online, None),
            make(6, "Eve", PersonaState::Invisible, None),
            make(2, "Alice", PersonaState::Online, Some(70300)),
        ];
        let sections = group_friends(&all);
        assert_eq!(sections.len(), 3);

        assert_eq!(sections[0].group, FriendGroup::InGame);
        assert_eq!(sections[0].members.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Alice", "Zed"]);

        assert_eq!(sections[1].group, FriendGroup::Online);
        // Active online appears before Away/Snooze/Busy within the Online group.
        assert_eq!(sections[1].members.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Bob", "Charlie"]);

        assert_eq!(sections[2].group, FriendGroup::Offline);
        assert_eq!(sections[2].members.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Dave", "Eve"]);

        // Empty sections are omitted.
        let one = group_friends(&all[3..4]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].group, FriendGroup::Online);

        // Collapsing and expanding preserves gamepad focus on the toggled section header.
        let mut bp = BigPicture::default();
        assert!(toggle_friend_group(&mut bp, FriendGroup::Offline));
        assert!(bp.friends_collapsed.contains(&FriendGroup::Offline.key()));
        assert_eq!(bp.focus.current, Some(FriendGroup::Offline.header_id()));
        assert!(!toggle_friend_group(&mut bp, FriendGroup::Offline));
        assert!(!bp.friends_collapsed.contains(&FriendGroup::Offline.key()));
        assert_eq!(bp.focus.current, Some(FriendGroup::Offline.header_id()));
    }
}

#[cfg(test)]
mod store_and_market_bp_tests {
    use super::{
        BigPicture, MarketTab, Page, StoreHandoff, Tab, market_buy_order_summary,
        market_history_kind_label, market_history_summary, store_handoff_meta,
    };
    use egui::Id;

    #[test]
    fn gift_review_requires_later_deliberate_confirmation() {
        use super::{StoreReviewChoice::{Cancel, Open}, store_review_choice};
        assert_eq!(store_review_choice(false, true, true, 10, 10), None);
        assert_eq!(store_review_choice(false, true, false, 11, 10), None);
        assert_eq!(store_review_choice(true, true, true, 11, 10), Some(Cancel));
        assert_eq!(store_review_choice(false, true, true, 11, 10), Some(Open));
    }

    fn gift_state() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 77, account: "fixture".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::CartStatus(client::CartStatus::Initial(std::sync::Arc::new(()))));
        state.country = "US".into();
        state.wallet = Some((100, 1));
        state
    }

    #[test]
    fn gift_scope_rejects_owner_region_currency_and_offline_changes() {
        use super::StoreReview;
        let mut state = gift_state();
        let gift = StoreHandoff::StoreAppGift(440);
        let initial = StoreReview::capture(&state, gift).expect("live initial cart");
        assert!(initial.current(StoreReview::capture(&state, gift).as_ref()));
        state.steam_id += 1;
        assert!(!initial.current(StoreReview::capture(&state, gift).as_ref()));
        state.steam_id -= 1;
        state.country = "CA".into();
        assert!(!initial.current(StoreReview::capture(&state, gift).as_ref()));
        state.country = "US".into();
        state.wallet = Some((100, 20));
        assert!(!initial.current(StoreReview::capture(&state, gift).as_ref()));
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(StoreReview::capture(&state, gift).is_none());
    }

    #[test]
    fn gift_back_defaults_cancel_restores_source_and_never_leaves_product() {
        let state = gift_state();
        let gift = StoreHandoff::StoreAppGift(440);
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open(Page::StoreApp(440), 1.0);
        let output = ctx.run_ui(Default::default(), |ui| {
            super::start_store_review(&mut bp, ui, &state, gift);
            assert_eq!(bp.focus.current, Some(super::store_cancel_focus(gift)));
            assert!(bp.store_handoff.is_some());
            bp.back(2.0); // shared B / Escape path
            assert_eq!(bp.page(), Page::StoreApp(440));
            assert_eq!(bp.focus.current, Some(Id::unique(("bp-sa-gift", 440u32))));
            assert!(bp.store_handoff.is_none() && bp.active);
            assert!(state.cart.is_none());
        });
        output.drop_without_applying_deltas();
        let (title, url) = store_handoff_meta(gift);
        assert_eq!(title, i18n::t!("Buy as a gift…"));
        assert_eq!(url, "https://store.steampowered.com/app/440/");
    }

    #[test]
    fn recommended_discovery_route_restores_home_pill_scroll_and_invoking_item() {
        use super::super::steam_ui::home::{HomeTab, discovery_queue_entry_id};

        let mut bp = BigPicture::default();
        bp.active = true;
        bp.switch_tab(Tab::Home, 1.0, true);
        bp.steam_home_tab = HomeTab::Recommended;
        bp.scroller("page").pos = 550.0;
        bp.scroller("page").target = 550.0;
        // Even if the caller has not moved pad focus, a touch must
        // return to the native entry, not to the old carousel item.
        bp.focus.current = Some(HomeTab::Recommended.id());
        super::open_home_discovery_queue(&mut bp, 2.0);
        assert_eq!(bp.page(), Page::DiscoveryQueue(0));
        bp.replace_top(Page::DiscoveryQueue(2), 3.0);
        bp.open(Page::StoreApp(1145360), 4.0);
        bp.back(5.0);
        assert_eq!(bp.page(), Page::DiscoveryQueue(2));
        bp.back(6.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));
        assert_eq!(bp.steam_home_tab, HomeTab::Recommended);
        assert_eq!(bp.focus.current, Some(discovery_queue_entry_id()));
        assert_eq!(bp.scroller("page").pos, 550.0);
    }

    #[test]
    fn discovery_queue_states_distinguish_loading_offline_expiry_and_endpoints() {
        use super::{DiscoveryQueueView, discovery_queue_view};

        assert_eq!(discovery_queue_view(None, 0), DiscoveryQueueView::Unavailable);
        assert_eq!(discovery_queue_view(Some(None), 0), DiscoveryQueueView::Loading);
        for error in [
            i18n::t!("Offline. Connect to load your discovery queue."),
            i18n::t!("Steam didn't send a queue. Try again in a moment."),
        ] {
            assert_eq!(
                discovery_queue_view(Some(Some(Err(error.into()))), 0),
                DiscoveryQueueView::Error(error.into()),
            );
        }
        assert_eq!(discovery_queue_view(Some(Some(Ok(vec![]))), 0), DiscoveryQueueView::Empty);
        assert_eq!(discovery_queue_view(Some(Some(Ok(vec![42]))), 0), DiscoveryQueueView::Item { id: 42, total: 1 });
        assert_eq!(discovery_queue_view(Some(Some(Ok(vec![42]))), 1), DiscoveryQueueView::Completed);
    }

    #[test]
    fn discovery_queue_steps_forward_opens_details_and_restores_focus_on_back() {
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.switch_tab(Tab::Store, 1.0, true);
        let dq_entry = Id::unique("bp-store-discovery");
        bp.focus.current = Some(dq_entry);

        // Open Discovery Queue from Store tab.
        bp.open(Page::DiscoveryQueue(0), 2.0);
        assert_eq!(bp.page(), Page::DiscoveryQueue(0));

        // Step forward item-by-item in place.
        bp.replace_top(Page::DiscoveryQueue(1), 3.0);
        assert_eq!(bp.page(), Page::DiscoveryQueue(1));
        bp.replace_top(Page::DiscoveryQueue(2), 4.0);
        assert_eq!(bp.page(), Page::DiscoveryQueue(2));

        // Open details for current queue item, then B/Esc returns to the same queue slot.
        bp.open(Page::StoreApp(1145360), 5.0);
        assert_eq!(bp.page(), Page::StoreApp(1145360));
        bp.back(6.0);
        assert_eq!(bp.page(), Page::DiscoveryQueue(2));

        // B/Esc from Discovery Queue returns cleanly to Store tab with focus restored.
        bp.back(7.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Store));
        assert_eq!(bp.focus.current, Some(dq_entry));
    }

    #[test]
    fn n02_store_handoff_confirm_defaults_cancel_and_invalidates_on_currency_or_offline() {
        use super::{StoreReview, store_cancel_focus};
        let before = StoreReview { owner: 1, country: "US".into(), currency: Some(1), ticket: std::sync::Arc::new(()) };
        assert_eq!(store_cancel_focus(StoreHandoff::CartCheckout), egui::Id::unique(("bp-store-handoff-cancel", StoreHandoff::CartCheckout)));
        assert!(before.current(Some(&before.clone())));
        assert!(!before.current(None));
        assert!(!before.current(Some(&StoreReview { currency: Some(3), ..before.clone() })));
        assert!(!before.current(Some(&StoreReview { owner: 2, ..before.clone() })));
        assert!(!before.current(Some(&StoreReview { ticket: std::sync::Arc::new(()), ..before.clone() })));
    }

    #[test]
    fn store_handoff_back_cancels_preconfirmation_without_leaving_page() {
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.switch_tab(Tab::Store, 1.0, true);
        bp.open(Page::Cart, 2.0);
        bp.store_handoff = Some((StoreHandoff::CartCheckout, 10));

        // Pressing B/Esc cancels the external checkout handoff notice and keeps the user on Cart.
        bp.back(3.0);
        assert!(bp.store_handoff.is_none());
        assert_eq!(bp.page(), Page::Cart);

        // A second B/Esc returns cleanly to Store.
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Store));

        // Verify checkout, redeem, wallet, and store app handoff metadata.
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let (chk_title, chk_url) = store_handoff_meta(StoreHandoff::CartCheckout);
            assert!(chk_title.contains("结算"));
            assert_eq!(chk_url, "https://store.steampowered.com/cart");

            let (red_title, red_url) = store_handoff_meta(StoreHandoff::RedeemCode);
            assert!(red_title.contains("兑换"));
            assert_eq!(red_url, "https://store.steampowered.com/account/redeemwalletcode");
        });
    }

    #[test]
    fn market_buy_orders_and_history_format_readonly_and_return_cleanly() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let order = model::BuyOrder {
                order_id: 777,
                app_id: 730,
                name: "AK-47 | Redline".into(),
                icon: String::new(),
                price: 3450,
                currency: 23,
                quantity: 3,
                remaining: 2,
                market_hash_name: "AK-47 | Redline".into(),
            };
            let (title, price) = market_buy_order_summary(&order);
            assert_eq!(title, "AK-47 | Redline · 2/3");
            assert!(price.contains("34.50"), "got: {price}");

            let sold = model::MarketHistoryEntry {
                event_id: "3:1_2".into(),
                kind: model::MarketHistoryKind::Sold,
                app_id: 730,
                name: "Kilowatt Case".into(),
                icon: String::new(),
                price: 500,
                currency: 23,
                amount: 2,
                time: 0,
                market_hash_name: "Kilowatt Case".into(),
            };
            let (h_title, h_price) = market_history_summary(&sold);
            assert!(h_title.contains("Kilowatt Case"));
            assert!(h_title.contains("已售出"), "got: {h_title}");
            assert!(h_price.contains("2 ×"), "got: {h_price}");
            assert_eq!(market_history_kind_label(model::MarketHistoryKind::Purchased), "已购入");
            assert_eq!(market_history_kind_label(model::MarketHistoryKind::Listed), "已上架");
            assert_eq!(market_history_kind_label(model::MarketHistoryKind::Cancelled), "已取消");
        });

        let mut bp = BigPicture::default();
        bp.active = true;
        bp.switch_tab(Tab::Store, 1.0, true);
        let market_entry = Id::unique("bp-store-market");
        bp.focus.current = Some(market_entry);

        bp.open(Page::Market(MarketTab::BuyOrders), 2.0);
        assert_eq!(bp.page(), Page::Market(MarketTab::BuyOrders));
        bp.replace_top(Page::Market(MarketTab::History), 3.0);
        assert_eq!(bp.page(), Page::Market(MarketTab::History));

        // B/Esc returns cleanly to Store with focus restored on the Market button.
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Store));
        assert_eq!(bp.focus.current, Some(market_entry));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod compatibility_tests {
    use super::compatibility_choices;

    #[test]
    fn a_native_only_install_cannot_select_a_windows_tool() {
        let builds = vec![("proton_10".into(), "Proton 10".into())];
        let choices = compatibility_choices(Some((true, false)), Some("Proton 10"), &builds);
        assert_eq!(choices.iter().map(|row| row.0).collect::<Vec<_>>(), [None, Some(client::NATIVE)]);
    }

    #[test]
    fn a_dual_install_can_reset_or_select_either_build() {
        let builds = vec![("proton_10".into(), "Proton 10".into())];
        let choices = compatibility_choices(Some((true, true)), Some("Proton 10"), &builds);
        assert_eq!(choices.iter().map(|row| row.0).collect::<Vec<_>>(), [
            None, Some(client::NATIVE), Some(client::DEFAULT_PROTON), Some("proton_10"),
        ]);
    }
}

#[cfg(test)]
mod inventory_focus_tests {
    use super::{
        InventoryControlAction, InventoryTarget, MarketTab, activate_inventory_control, build_inventory_controls,
        draw_inventory_focus_strip, inventory_item_chip_layout, is_steam_skin, parse_inventory_arg,
    };
    use super::super::focus::{Dir, Focus, Place};
    use super::super::{BigPicture, Page};
    use egui::{Id, Rect, pos2, vec2};

    #[test]
    fn parse_inventory_arg_handles_owner_app_and_listings() {
        let self_id = 76561198000000001;
        assert_eq!(
            parse_inventory_arg(None, self_id),
            InventoryTarget { owner: self_id, app_id: None, listings: false }
        );
        assert_eq!(
            parse_inventory_arg(Some("listings"), self_id),
            InventoryTarget { owner: self_id, app_id: None, listings: true }
        );
        assert_eq!(
            parse_inventory_arg(Some("76561198000000002/753"), self_id),
            InventoryTarget { owner: 76561198000000002, app_id: Some(753), listings: false }
        );
    }

    #[test]
    fn w41a_embedded_inventory_enters_from_all_three_bar_icons() {
        use crate::bigpicture::steam_ui::chrome::{top_avatar_id, top_bell_id, top_search_id};
        // Construct the real application only in an isolated demo process, as in
        // the Properties frame harness. Never load a personal profile or connect.
        const CHILD: &str = "AURORA_W41A_INVENTORY_FRAMES_CHILD";
        const DONE: &str = "W41A_INVENTORY_FRAMES_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w41a_embedded_inventory_enters_from_all_three_bar_icons");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{out:?}");
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        assert!(app.demo);
        let owner = 90u64;
        app.state = client::State::default();
        app.state.steam_id = owner;
        app.registry = extensions::Registry::default();
        app.registry.register(crate::builtin::inventory::Inventory::default());
        app.state.inventories.insert((owner, 440, 2), model::Inventory {
            steam_id: owner, app_id: 440, context_id: 2,
            items: vec![model::InventoryItem { asset_id: 17, context_id: 2, amount: 1,
                name: "Fixture item".into(), ..Default::default() }], ..Default::default()
        });
        let mut bp = BigPicture::default();
        bp.open(Page::Embedded("inventory".into(), Some("90/440".into())), 0.0);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let area = Rect::from_min_max(pos2(24.0, 98.0), pos2(1256.0, 680.0));
        let bars = [top_search_id(), top_bell_id(), top_avatar_id()];
        let top = Id::unique("bp-inv-trade-offers");
        let game = Id::unique(("bp-inv-app", owner, 440u32, 2u64, None::<bool>));
        let item = Id::unique(("bp-inv-item", owner, 440u32, 2u64, 17u64, None::<bool>));
        let mut frame = |bp: &mut BigPicture, dir: Option<Dir>| {
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                bp.focus.begin(ui, dir, false);
                for (id, x) in bars.into_iter().zip([24.0, 1080.0, 1210.0]) {
                    bp.focus.item(ui, id, Rect::from_min_size(pos2(x, 10.0), vec2(44.0, 44.0)), screen, Place::Bar);
                }
                let mut actions = Vec::new();
                let mut f = super::Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: area, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                    lt: false, rt: false, start: false, stick_scroll: 0.0 };
                assert!(super::embedded_inventory_controls(bp, ui, &mut f, area, Some("90/440")) > 0.0);
                assert_eq!(bp.preferred, Some(top));
                bp.focus.end(&[top], top_search_id());
                assert_eq!(bp.focus.current_place(), Some(Place::Page));
                assert!(actions.is_empty());
            }).textures_delta.clear();
            bp.focus.current
        };
        assert_eq!(frame(&mut bp, None), Some(top));
        for bar in bars {
            bp.focus.current = Some(bar);
            assert_eq!(frame(&mut bp, Some(Dir::Down)), Some(top));
            assert_eq!(frame(&mut bp, Some(Dir::Down)), Some(game));
            assert_eq!(frame(&mut bp, Some(Dir::Down)), Some(item));
        }
        println!("{DONE}");
    }

    #[test]
    fn dpad_down_from_top_bar_enters_inventory_controls_and_items() {
        let owner = 76561198000000001;
        let target = InventoryTarget { owner, app_id: Some(753), listings: false };
        let apps = vec![(753, 6, "Steam".to_owned(), Some(2))];
        let items = vec![
            model::InventoryItem { asset_id: 101, name: "Trading Card A".into(), ..Default::default() },
            model::InventoryItem { asset_id: 102, name: "Trading Card B".into(), ..Default::default() },
        ];
        let (primary, item_controls) = build_inventory_controls(&target, owner, false, &apps, Some((753, 6)), None, &items.iter().map(|i| (i, 1)).collect::<Vec<_>>(), None);
        assert!(matches!(primary[0].action, InventoryControlAction::TradeOffers(_)));
        assert_eq!(primary[1].action, InventoryControlAction::CommunityMarket);
        assert_eq!(item_controls.len(), 2);

        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let bar_id = Id::unique("bp-test-top-bar");
        let bar_rect = Rect::from_min_size(pos2(40.0, 16.0), vec2(180.0, 48.0));
        let area = Rect::from_min_max(pos2(24.0, 98.0), pos2(1256.0, 680.0));
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        focus.current = Some(bar_id);

        let mut step = |dir: Option<Dir>, time: f64| {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
                |ui| {
                    focus.begin(ui, dir, false);
                    focus.item(ui, bar_id, bar_rect, screen, Place::Bar);
                    let (used_h, _) = draw_inventory_focus_strip(
                        &mut focus,
                        ui,
                        &theme,
                        1.0,
                        area,
                        &primary,
                        &item_controls,
                    );
                    assert!(used_h > 0.0);
                },
            );
            out.textures_delta.clear();
            focus.current
        };

        // Frame 1: seed focus tree while top bar is focused.
        assert_eq!(step(None, 1.0), Some(bar_id));
        // Frame 2: D-pad Down from top bar immediately enters Inventory primary controls (Trade offers).
        assert_eq!(step(Some(Dir::Down), 1.2), Some(primary[0].id));
        // Frame 3: D-pad Right moves to Community Market.
        assert_eq!(step(Some(Dir::Right), 1.4), Some(primary[1].id));
        // Game tabs always occupy a separate logical row, including a single tab.
        assert_eq!(step(Some(Dir::Down), 1.6), Some(primary[3].id));
        let on_item = step(Some(Dir::Down), 1.8);
        assert!(item_controls.iter().any(|c| Some(c.id) == on_item));
        assert_eq!(step(Some(Dir::Up), 2.0), Some(primary[3].id));
        assert_eq!(step(Some(Dir::Up), 2.2), Some(primary[0].id));
        assert_eq!(step(Some(Dir::Up), 2.4), Some(bar_id));
    }

    #[test]
    fn w98_steam_embedded_inventory_records_visible_card_at_real_focus_id() {
        use crate::bigpicture::{qa_state, steam_skin_switch::ActiveSkin};

        let owner = 90;
        let target = parse_inventory_arg(Some("90/440"), owner);
        let items = [(17, "Visible fixture A"), (19, "Visible fixture B")].map(|(asset_id, name)| {
            model::InventoryItem { asset_id, name: name.into(), ..Default::default() }
        });
        let tiles = items.iter().map(|item| (item, 1)).collect::<Vec<_>>();
        let (primary, cards) = build_inventory_controls(&target, owner, false, &[], Some((440, 2)), None, &tiles, None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let area = Rect::from_min_max(pos2(24.0, 98.0), pos2(1256.0, 680.0));
        let theme = ui::Theme::default();
        for (skin, qa_on, visible, expected) in [
            (Some(ActiveSkin::SteamGameMode), true, true, Some(cards[1].label.as_str())),
            (Some(ActiveSkin::SteamGameMode), true, false, None),
            (Some(ActiveSkin::SteamGameMode), false, true, None),
            (Some(ActiveSkin::AuroraDefault), true, true, None),
            // An unpublished layer must already follow the Steam visibility/QA gates.
            (None, true, true, Some(cards[1].label.as_str())),
            (None, true, false, None),
            (None, false, true, None),
        ] {
            let ctx = egui::Context::default();
            if let Some(skin) = skin {
                super::super::steam_skin_switch::publish_active_skin(&ctx, skin);
            }
            assert_eq!(is_steam_skin(&ctx), skin != Some(ActiveSkin::AuroraDefault));
            let card_id = cards[1].id;
            let mut focus = Focus::default();
            focus.current = Some(card_id);
            qa_state::begin_explicit_labels(qa_on);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if !visible {
                    ui.set_clip_rect(Rect::from_min_size(screen.min, vec2(64.0, 64.0)));
                }
                focus.begin(ui, None, false);
                let (_, activated) = draw_inventory_focus_strip(&mut focus, ui, &theme, 1.0, area, &primary, &cards);
                assert!(activated.is_none());
            });
            out.textures_delta.clear();
            let (rect, place) = focus.focused().expect("registered item under D-pad focus");
            let label = qa_state::lookup_explicit_label(focus.current, rect);
            qa_state::begin_explicit_labels(false);
            assert_eq!(place, Place::Page);
            assert_eq!(focus.current, Some(card_id));
            assert_eq!(label.as_deref(), expected);
        }
    }

    #[test]
    fn w40a_failed_or_pending_app_list_prioritizes_only_this_owners_loaded_tf2() {
        use crate::builtin::inventory::{Inventory, inventory_tabs};
        let mut state = client::State::default();
        state.steam_id = 90;
        let make = |owner, app, n| model::Inventory { steam_id: owner, app_id: app, context_id: 2,
            items: (1..=n).map(|asset_id| model::InventoryItem { asset_id, context_id: 2,
                name: format!("item {asset_id}"), ..Default::default() }).collect(), ..Default::default() };
        state.inventories.insert((90, 440, 2), make(90, 440, 15));
        state.inventories.insert((91, 999, 2), make(91, 999, 40));
        state.inventories.insert((90, 777, 2), make(91, 777, 30)); // malformed owner payload
        for failed in [false, true] {
            if failed { state.inventory_apps.insert(90, Err("unavailable".into())); }
            let tabs = inventory_tabs(&state, 90);
            assert_eq!((tabs[0].0, tabs[0].1), (440, 2));
            assert!(!tabs.iter().any(|t| matches!(t.0, 777 | 999)));
            for known in [(440,2), (570,2), (730,2), (753,6)] {
                assert!(tabs.iter().any(|t| (t.0, t.1) == known));
            }
            let items = Inventory::default().strip_tiles(&state, 90, 440, 2);
            let target = parse_inventory_arg(Some("90/440"), 90);
            let mut selected = Some(1);
            let mut visited = Vec::new();
            loop {
                let (primary, row) = build_inventory_controls(&target, 90, false, &tabs, Some((440, 2)), selected, &items, None);
                assert!(primary.iter().any(|c| c.active && matches!(c.action, InventoryControlAction::SelectApp { app_id: 440, context: 2 })));
                let mut next = None;
                for c in row {
                    let InventoryControlAction::SelectItem { app_id: 440, context: 2, asset_id } = c.action else { panic!("wrong section"); };
                    if c.id == Id::unique(("bp-inv-item", 90u64, 440u32, 2u64, asset_id, Some(true))) { next = Some(asset_id); }
                    if c.id == Id::unique(("bp-inv-item", 90u64, 440u32, 2u64, asset_id, None::<bool>)) { visited.push(asset_id); }
                }
                if next.is_none() { break; }
                assert!(next > selected);
                selected = next;
            }
            assert_eq!(visited, (1..=15).collect::<Vec<_>>());
        }
    }

    #[test]
    fn w40a_only_exact_selected_asset_gets_focusable_retry_or_manual_preview() {
        use crate::builtin::inventory::{StripSale, StripSaleKind};
        let target = parse_inventory_arg(Some("90/440"), 90);
        let item = model::InventoryItem { asset_id: 7, context_id: 2, marketable: true, amount: 1, ..Default::default() };
        let items = [(&item, 1)];
        for kind in [StripSaleKind::Retry, StripSaleKind::Preview] {
            let sale = StripSale { owner: 90, app: 440, context: 2, asset: 7, kind };
            let (_, row) = build_inventory_controls(&target, 90, false, &[], Some((440, 2)), Some(7), &items, Some(sale));
            assert_eq!(row.last().unwrap().action, InventoryControlAction::Sale(sale));
            // The navigation dispatcher never sends a write or routes to a checkout.
            activate_inventory_control(&mut BigPicture::default(), 1.0, &target, InventoryControlAction::Sale(sale),
                |_| panic!("no automatic navigation or listing"));
            for sel in [None, Some(8)] {
                let (_, row) = build_inventory_controls(&target, 90, false, &[], Some((440, 2)), sel, &items, Some(sale));
                assert!(!row.iter().any(|c| matches!(c.action, InventoryControlAction::Sale(_))));
            }
        }
    }

    #[test]
    fn inventory_strip_native_market_and_same_name_assets() {
        let target = parse_inventory_arg(Some("90/753"), 90);
        let items = [501, 502].map(|asset_id| model::InventoryItem {
            asset_id, name: "Same label".into(), ..Default::default()
        });
        let (_, chips) = build_inventory_controls(&target, 90, false, &[], Some((753, 6)), Some(502), &items.iter().map(|i| (i, 1)).collect::<Vec<_>>(), None);
        assert_ne!(chips[0].id, chips[1].id);
        assert!(!chips[0].active && chips[1].active);
        let mut bp = BigPicture::default();
        bp.open(Page::Embedded("inventory".into(), Some("90/753".into())), 1.0);
        let mut sent = Vec::new();
        activate_inventory_control(&mut bp, 2.0, &target, chips[1].action.clone(),
            |arg| sent.push(arg.unwrap().to_owned()));
        assert_eq!(sent, ["90/753/502"]);
        assert_eq!(bp.page(), Page::Embedded("inventory".into(), Some("90/753/502".into())));
        activate_inventory_control(&mut bp, 3.0, &target, InventoryControlAction::CommunityMarket,
            |_| panic!("market is not an external or embedded handoff"));
        assert_eq!(bp.page(), Page::Market(MarketTab::BuyOrders));
    }

    #[test]
    fn inventory_long_chips_use_spare_width_and_all_six_wrap() {
        let a = inventory_item_chip_layout(&[460.0, 80.0], 700.0, 10.0, 140.0);
        assert_eq!(a, vec![(0, 0.0, 460.0), (0, 470.0, 80.0)]);
        let a = inventory_item_chip_layout(&[1300.0, 80.0, 160.0, 900.0, 180.0, 90.0], 950.0, 10.0, 140.0);
        assert_eq!(a.len(), 6);
        assert_eq!(a[0], (0, 0.0, 690.0));
        assert_eq!(a[3].0, 1);
        assert!(a.iter().all(|&(_, x, w)| w > 0.0 && x + w <= 950.0));
        let narrow = inventory_item_chip_layout(&[900.0; 6], 100.0, 10.0, 140.0);
        assert_eq!(narrow.len(), 6);
        assert_eq!(narrow[5], (5, 0.0, 100.0));
    }

    #[test]
    fn back_from_inventory_returns_cleanly_to_profile() {
        let owner = 76561198000000001;
        let mut bp = BigPicture::default();
        bp.open(Page::Profile(owner), 1.0);
        bp.open(Page::Embedded("inventory".into(), Some(owner.to_string())), 2.0);
        assert_eq!(bp.page(), Page::Embedded("inventory".into(), Some(owner.to_string())));

        bp.back(3.0);
        assert_eq!(bp.page(), Page::Profile(owner));
    }

    #[test]
    fn inventory_chips_suppress_outer_ring_only_in_steam_skin_when_focused() {
        use super::super::steam_skin_switch::ActiveSkin;

        let owner = 76561198000000001;
        let target = InventoryTarget { owner, app_id: Some(753), listings: false };
        let apps = vec![(753, 6, "Steam".to_owned(), Some(2))];
        let items = vec![
            model::InventoryItem { asset_id: 101, name: "Trading Card A".into(), ..Default::default() },
        ];
        let (primary, item_controls) = build_inventory_controls(&target, owner, false, &apps, Some((753, 6)), None, &items.iter().map(|i| (i, 1)).collect::<Vec<_>>(), None);
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let bar_id = Id::unique("bp-inv-ring-top-bar");
        let bar_rect = Rect::from_min_size(pos2(40.0, 16.0), vec2(180.0, 48.0));
        let area = Rect::from_min_max(pos2(24.0, 98.0), pos2(1256.0, 680.0));
        let theme = ui::Theme::default();

        let run_stroke_count = |skin: Option<ActiveSkin>, focused: Id, with_ring: bool| -> usize {
            let ctx = egui::Context::default();
            if let Some(skin) = skin {
                super::super::steam_skin_switch::publish_active_skin(&ctx, skin);
            }
            assert_eq!(is_steam_skin(&ctx), skin != Some(ActiveSkin::AuroraDefault));
            let mut focus = Focus::default();
            focus.current = Some(focused);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    focus.item(ui, bar_id, bar_rect, screen, Place::Bar);
                    let _ = draw_inventory_focus_strip(
                        &mut focus,
                        ui,
                        &theme,
                        1.0,
                        area,
                        &primary,
                        &item_controls,
                    );
                    if with_ring {
                        focus.paint_ring(ui, &theme, 1.0, 8.0, screen);
                    }
                },
            );
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };
        let ring_delta = |skin: Option<ActiveSkin>, focused: Id| -> usize {
            run_stroke_count(skin, focused, true)
                .checked_sub(run_stroke_count(skin, focused, false))
                .expect("outer-ring pass must not remove existing control strokes")
        };

        for skin in [Some(ActiveSkin::SteamGameMode), None] {
            assert_eq!(ring_delta(skin, primary[0].id), 0);
            assert_eq!(ring_delta(skin, item_controls[0].id), 0);
            assert!(ring_delta(skin, bar_id) > 0);
        }
        assert!(ring_delta(Some(ActiveSkin::AuroraDefault), primary[0].id) > 0);
        assert!(ring_delta(Some(ActiveSkin::AuroraDefault), item_controls[0].id) > 0);
    }
}

#[cfg(test)]
mod steam_skin_screens_tests {
    use super::*;
    use super::super::steam_skin::SpMetrics;
    use super::super::steam_skin_switch::ActiveSkin;
    use super::super::steam_ui::{detail as steam_detail, library as steam_library};

    #[test]
    fn active_skin_detection_follows_explicit_steam_and_legacy_contexts() {
        let ctx = egui::Context::default();

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        assert!(is_steam_skin(&ctx));

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
        assert!(!is_steam_skin(&ctx));
    }

    #[test]
    fn steam_library_grid_geometry_is_5_to_6_cols_at_1280p_and_exact_2_3_ratio() {
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let metrics = steam_library::compute_library_grid_metrics(vp, 1.0);
        assert!((5..=6).contains(&metrics.cols), "expected 5..=6 cols at 1280px, got {}", metrics.cols);
        let ratio = metrics.card_w / metrics.card_h;
        assert!((ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4);
    }

    #[test]
    fn steam_home_carousel_and_detail_hero_geometry_invariants() {
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let carousel = super::super::steam_ui::home::compute_home_carousel_layout(vp, 40.0, 5, 0.0, 1.0);
        // 5 recent games + tail GoToLibrary tile.
        assert_eq!(carousel.cards.len(), 6);
        assert!(carousel.cards[0].is_featured_wide);
        assert!(!carousel.cards[0].is_go_to_library);
        let featured_ratio = carousel.cards[0].rect.width() / carousel.cards[0].rect.height();
        assert!((featured_ratio - SpMetrics::HOME_FEATURED_ASPECT).abs() < 1e-4);
        assert!(carousel.featured_separator.is_some());
        assert!(carousel.cards[0].rect.width() > carousel.cards[1].rect.width());
        for neighbor in &carousel.cards[1..5] {
            assert!(!neighbor.is_featured_wide);
            assert!(!neighbor.is_go_to_library);
            let ratio = neighbor.rect.width() / neighbor.rect.height();
            assert!((ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4);
        }
        let tail = &carousel.cards[5];
        assert!(tail.is_go_to_library);
        let tail_ratio = tail.rect.width() / tail.rect.height();
        assert!((tail_ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4);

        let detail = steam_detail::compute_detail_hero_layout(vp, 40.0, 40.0, false, false, 1.0);
        assert!((detail.hero_rect.top() - 0.0).abs() < 1e-3);
        assert!(detail.hero_rect.height() <= SpMetrics::DETAIL_HERO_HEIGHT + 1e-3);
        assert!((detail.top_gradient_rect.height() - SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT).abs() < 1e-3);
        assert!(detail.action_row_rect.top() >= detail.hero_rect.bottom() - 1e-3);
        assert_eq!(detail.icon_btn_rects.iter().flatten().count(), 2);
        assert!(detail.icon_btn_rects[2].is_none());
    }

    #[test]
    fn downloads_queue_default_focus_never_lands_on_remove() {
        let id: AppId = 570;
        let remove_id = Id::unique(("bp-q-remove", id));

        // Single queued item -> non-destructive open/details focus, never Remove.
        let single = downloads_queue_default_focus(1, 0, id);
        assert_ne!(single, remove_id);
        assert_eq!(single, Id::unique(("bp-q-open", id)));

        // First of multiple queued items -> Move Down, never Remove.
        let first = downloads_queue_default_focus(3, 0, id);
        assert_ne!(first, remove_id);
        assert_eq!(first, Id::unique(("bp-q-down", id)));

        // Non-first queued item -> Move Up, never Remove.
        let mid = downloads_queue_default_focus(3, 1, id);
        assert_ne!(mid, remove_id);
        assert_eq!(mid, Id::unique(("bp-q-up", id)));
    }

    #[test]
    fn library_sort_unknown_release_and_reviews_ignore_app_id_and_deck() {
        use library_search::LibrarySortMode::{ReleaseDate, ReviewScore};

        let row = |app_id, title: &str, deck| LibrarySortRow {
            meta: Default::default(), friends: None, achievements: None,
            item: steam_library::LibraryCapsuleItem {
                app_id,
                title: title.to_owned(),
                focus_id: Id::unique(("bp-lib", app_id)),
                installed: false,
                update_pending: false,
                running: false,
                soundtrack: false,
                last_played_unix: None,
                never_played: false,
                deck_badge: steam_capsule_deck_badge(deck),
                full_controller: false,
            },
            playtime_mins: 0,
            size_bytes: 0,
        };

        for mode in [ReleaseDate, ReviewScore] {
            // Highest ID and best Deck rating would both put Zulu first.
            let mut rows = [row(90, "Zulu", 3), row(10, "Alpha", 1)];
            for entry in &rows {
                assert_eq!(entry.sort_key().release_date, 0);
                assert_eq!(entry.sort_key().review_score, None);
            }
            rows.sort_by(|a, b| mode.cmp_entries(&a.sort_key(), &b.sort_key()));
            assert_eq!(rows[0].item.title, "Alpha");
            assert_eq!(rows[0].item.deck_badge, steam_library::CapsuleDeckBadge::Unsupported);
            assert_eq!(rows[1].item.deck_badge, steam_library::CapsuleDeckBadge::Verified);
        }
    }

    #[test]
    fn compat_rating_mapping_covers_all_tiers() {
        assert_eq!(steam_capsule_deck_badge(3), steam_library::CapsuleDeckBadge::Verified);
        assert_eq!(steam_capsule_deck_badge(2), steam_library::CapsuleDeckBadge::Playable);
        assert_eq!(steam_capsule_deck_badge(1), steam_library::CapsuleDeckBadge::Unsupported);
        assert_eq!(steam_capsule_deck_badge(0), steam_library::CapsuleDeckBadge::None);

        let verified = model::OwnedApp { deck: 3, ..Default::default() };
        let playable = model::OwnedApp { deck: 2, ..Default::default() };
        let unsupported = model::OwnedApp { deck: 1, ..Default::default() };
        assert_eq!(steam_detail_compat_badge(Some(&verified)), steam_detail::DetailCompatBadge::Verified);
        assert_eq!(steam_detail_compat_badge(Some(&playable)), steam_detail::DetailCompatBadge::Playable);
        assert_eq!(steam_detail_compat_badge(Some(&unsupported)), steam_detail::DetailCompatBadge::Unsupported);
    }

    #[test]
    fn wave26_transcript_layout_key_and_group_spacing_follow_the_view() {
        let now = 20_000 * 86_400;
        let en = i18n::Lang::English;
        let stamp = chat_layout_stamp(now, 0, en, 1.0, 320.0, 1.0);
        assert_eq!(stamp, chat_layout_stamp(now + 1, 0, en, 1.0, 320.0, 1.0));
        for changed in [
            chat_layout_stamp(now - 1, 0, en, 1.0, 320.0, 1.0),
            chat_layout_stamp(now, 3600, en, 1.0, 320.0, 1.0),
            chat_layout_stamp(now, 0, i18n::Lang::French, 1.0, 320.0, 1.0),
            chat_layout_stamp(now, 0, en, 1.5, 320.0, 1.0),
            chat_layout_stamp(now, 0, en, 1.0, 280.0, 1.0),
            chat_layout_stamp(now, 0, en, 1.0, 320.0, 2.0),
        ] { assert_ne!(stamp, changed); }
        let rows = chat_history::transcript_rows(&[(7, now), (7, now + 1)], now, 0, en);
        assert_eq!(chat_row_gaps(true, rows[0].0, rows[0].1.is_some(), 1.0), (34.0, 22.0, 4.0));
        assert_eq!(chat_row_gaps(false, rows[0].0, rows[0].1.is_some(), 1.0), (34.0, 0.0, 4.0));
        assert_eq!(chat_row_gaps(true, rows[1].0, false, 1.0), (0.0, 0.0, 30.0));
    }

    #[test]
    fn wave26_download_rows_hero_and_graph_drop_stale_net_without_losing_local_disk() {
        use model::{DownloadPhase as P, DownloadStatus as D};
        let wire = D { phase: P::Downloading, speed: 8, disk_speed: 3, download_total: 960, ..Default::default() };
        let local = D { phase: P::Verifying, speed: 900, disk_speed: 5, ..Default::default() };
        let paused = D { paused: true, ..wire.clone() };
        let error = D { error: Some("fixture".into()), ..wire.clone() };
        let rows = [wire.clone(), local, paused, error];
        assert_eq!(bp_download_totals(&rows, true), (8, 8));
        assert_eq!(bp_download_totals(&rows, false), (0, 8));
        assert_eq!(download_minutes_left(&wire, 8), Some(2));
        assert_eq!(download_minutes_left(&wire, 0), None);
        let mut history = DownloadThroughputHistory::default();
        history.record(0.0, 20.0, 10.0, 0);
        history.record(1.0, 8.0, 8.0, 1);
        history.record(1.1, 0.0, 5.0, 1);
        assert_eq!(history.net_bps, [20.0, 0.0]);
        assert_eq!(history.disk_bps, [10.0, 5.0]);
        assert_eq!(history.peak_net_bps, 20.0);
    }

    #[test]
    fn downloads_throughput_history_normalizes_zero_and_burst_safely() {
        let mut hist = DownloadThroughputHistory::default();
        hist.record(0.0, 0.0, 0.0, 0);
        let zero = super::super::steam_skin_views::normalize_throughput(&hist.net_bps, &hist.disk_bps);
        assert_eq!(zero.scale_max_bps, 0.0);
        assert_eq!(zero.net_norm, vec![0.0_f32]);

        hist.record(0.6, 50_000_000.0, 25_000_000.0, 1024);
        hist.record(1.2, f64::NAN, -10.0, 2048);
        let burst = super::super::steam_skin_views::normalize_throughput(&hist.net_bps, &hist.disk_bps);
        assert_eq!(burst.sample_count, 3);
        assert!(burst.scale_max_bps > 50_000_000.0);
        assert!(burst.net_norm.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        assert!(burst.disk_norm.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    }

    #[test]
    fn chat_history_steam_colors_and_presence_accents_match_spec() {
        let theme = ui::Theme::default();
        let (roster_bg, transcript_bg) = chat_history::pane_surfaces(true);
        assert_eq!(roster_bg, chat_history::STEAM_ROSTER_BG);
        assert_eq!(transcript_bg, chat_history::STEAM_TRANSCRIPT_BG);
        assert_eq!(chat_history::bubble_fill(true, &theme, true), chat_history::STEAM_BUBBLE_OUTGOING);
        assert_eq!(chat_history::bubble_fill(false, &theme, true), chat_history::STEAM_BUBBLE_INCOMING);

        let mut p = model::Persona {
            steam_id: 1,
            state: PersonaState::Online,
            game_app_id: Some(570),
            ..Default::default()
        };
        assert_eq!(chat_history::presence_accent_color(&p, &theme, true), chat_history::STEAM_FRIEND_IN_GAME);
        p.game_app_id = None;
        assert_eq!(chat_history::presence_accent_color(&p, &theme, true), chat_history::STEAM_FRIEND_ONLINE);
        p.state = PersonaState::Offline;
        assert_eq!(chat_history::presence_accent_color(&p, &theme, true), chat_history::STEAM_FRIEND_OFFLINE);
    }

    #[test]
    fn detail_tab_bar_height_meets_touch_target_floor_and_compat_error_surfaces() {
        assert!(SpMetrics::LIBRARY_TAB_BAR_HEIGHT >= 44.0_f32);
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "read-only fs");
        let msg = compat_tool_save_error(&err);
        assert!(msg.contains("read-only fs"), "unexpected message: {msg}");
    }

    #[test]
    fn dynamic_collection_chip_visibility_and_copy() {
        assert_eq!(dynamic_collection_chip_copy(false, 0), None);
        assert_eq!(dynamic_collection_chip_copy(true, 3), None);
        let (title, subtitle) = dynamic_collection_chip_copy(false, 3).expect("visible when count > 0");
        assert!(title.contains('3'), "expected count in title: {title}");
        assert!(!subtitle.is_empty());
    }

    #[test]
    fn detail_download_parity_never_reverts_to_install_on_failed_paused_or_held() {
        let id = 420u32;
        let mut state = client::State::default();

        // Failed (non-cancelled) download must never revert to Install.
        state.downloads.insert(
            id,
            model::DownloadStatus {
                app_id: id,
                phase: model::DownloadPhase::Failed,
                paused: true,
                error: Some("HTTP 403".into()),
                ..Default::default()
            },
        );
        let resolved = reconcile_detail_download_action(MainAction::Install, &state, id);
        assert_eq!(resolved, MainAction::DownloadIssue { paused: true, failed: true });
        let (btn_label, _, _, _) = main_button(resolved, GameButton::Normal, false);
        let (install_label, _, _, _) = main_button(MainAction::Install, GameButton::Normal, false);
        assert_ne!(btn_label, install_label);
        assert!(detail_download_issue_subtitle(MainAction::Install, &state, id).is_some());

        // Failed unpaused download also stays DownloadIssue.
        state.downloads.get_mut(&id).unwrap().paused = false;
        assert_eq!(
            reconcile_detail_download_action(MainAction::Install, &state, id),
            MainAction::DownloadIssue { paused: false, failed: true }
        );
        assert!(detail_download_issue_subtitle(MainAction::Install, &state, id).is_some());

        // Explicit user cancellation does not trigger a failure issue.
        state.downloads.get_mut(&id).unwrap().error = Some("cancelled".into());
        assert_eq!(
            reconcile_detail_download_action(MainAction::Install, &state, id),
            MainAction::Install
        );
        assert_eq!(detail_download_issue_subtitle(MainAction::Install, &state, id), None);

        // Queued job never reverts to Install.
        state.downloads.clear();
        state.download_queue.push(id);
        assert_eq!(
            reconcile_detail_download_action(MainAction::Install, &state, id),
            MainAction::Queued
        );

        // Paused without failure shows paused subtitle.
        state.download_queue.clear();
        let paused_only = MainAction::DownloadIssue { paused: true, failed: false };
        assert!(detail_download_issue_subtitle(paused_only, &state, id).is_some());

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            state.held.paused = Some((id, local::odin_storage::StorageError::Unavailable));
            assert_eq!(
                reconcile_detail_download_action(MainAction::Install, &state, id),
                MainAction::DownloadIssue { paused: true, failed: true }
            );
            assert!(detail_download_issue_subtitle(MainAction::Install, &state, id).is_some());
        }
    }

    #[test]
    fn detect_missing_compat_tool_sanitizes_and_ignores_unrelated_errors() {
        let padded = client::LaunchMode::NoSteam {
            reason: client::format_missing_compat_tool("  Proton 9.0  "),
        };
        assert_eq!(detect_missing_compat_tool(Some(&padded)).as_deref(), Some("Proton 9.0"));

        let with_ctrl = client::LaunchMode::NoSteam {
            reason: client::format_missing_compat_tool("Proton 9.0\n\x07"),
        };
        assert_eq!(detect_missing_compat_tool(Some(&with_ctrl)), None);

        let unrelated = client::LaunchMode::NoSteam { reason: "generic io error".into() };
        assert_eq!(detect_missing_compat_tool(Some(&unrelated)), None);
        assert_eq!(detect_missing_compat_tool(Some(&client::LaunchMode::Aurora)), None);
        assert_eq!(detect_missing_compat_tool(None), None);
    }

    #[test]
    fn game_notes_preview_rows_orders_pinned_first() {
        let mut doc = local::notes::GameNotes::empty(76561198000000001, 570);
        doc.notes.push(local::notes::NoteEntry {
            id: 1,
            title: "Regular".into(),
            body: "body 1".into(),
            pinned: false,
            created_at: 10,
            updated_at: 20,
        });
        doc.notes.push(local::notes::NoteEntry {
            id: 2,
            title: "Pinned".into(),
            body: "body 2".into(),
            pinned: true,
            created_at: 5,
            updated_at: 10,
        });
        doc.notes.push(local::notes::NoteEntry {
            id: 3, title: "Later pinned row".into(), body: "body 3".into(),
            pinned: true, created_at: 25, updated_at: 30,
        });
        let rows = game_notes_ordered_rows(&doc);
        assert_eq!(rows.iter().map(|note| note.id).collect::<Vec<_>>(), vec![2, 3, 1]);
        assert_eq!(rows[0].body, "body 2");
        assert_eq!(rows[2].title, "Regular");
        assert_eq!(game_note_summary(&"长".repeat(400)).chars().count(), 161);
        assert_eq!(game_note_summary("line\n\tline"), "line  line");
    }

    #[test]
    fn game_notes_projection_read_distinguishes_empty_corrupt_and_identity() {
        let directory = tempfile::tempdir().unwrap();
        let owner = 76561198000000001;
        let app_id = 570;
        let store = local::notes::NotesStore::new(directory.path());
        let file = store.game_path(owner, app_id);
        let read = || game_notes_loaded(store.load(owner, app_id));

        assert!(matches!(read(), GameNotesRead::Empty));
        assert!(!file.exists());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let empty = local::notes::GameNotes::empty(owner, app_id);
        std::fs::write(&file, serde_json::to_vec(&empty).unwrap()).unwrap();
        assert!(matches!(read(), GameNotesRead::Empty));

        let mut doc = empty;
        doc.notes.push(local::notes::NoteEntry {
            id: 7, title: "Pinned draft".into(), body: "长段落\n".repeat(500),
            pinned: true, created_at: 5, updated_at: 9,
        });
        let original = serde_json::to_vec(&doc).unwrap();
        std::fs::write(&file, &original).unwrap();
        let GameNotesRead::Ready(loaded) = read() else { panic!("valid synthetic notes not loaded") };
        let rows = loaded.sorted_notes();
        assert_eq!(rows[0].id, 7);
        assert_eq!(rows[0].body, doc.notes[0].body);

        std::fs::write(&file, b"{broken").unwrap();
        assert!(matches!(read(), GameNotesRead::Failed));
        assert_eq!(std::fs::read(&file).unwrap().as_slice(), b"{broken");

        let wrong = local::notes::GameNotes::empty(owner + 1, app_id);
        let bytes = serde_json::to_vec(&wrong).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        assert!(matches!(read(), GameNotesRead::Failed));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        doc.notes[0].title = "Revised".into();
        let revised = serde_json::to_vec(&doc).unwrap();
        std::fs::write(&file, &revised).unwrap();
        let GameNotesRead::Ready(loaded) = read() else { panic!("fixed synthetic notes did not reload") };
        assert_eq!(loaded.notes[0].title, "Revised");
        assert_eq!(std::fs::read(&file).unwrap(), revised);
    }

    #[test]
    fn game_notes_projection_discards_old_login_app_visit_and_request() {
        let scope = GameNotesScope { owner: 76561198000000001, app_id: 570, view: Id::unique(("synthetic-notes", 2_u64, 3_u64)) };
        let current = GameNotesTicket { scope, request: 5 };
        let mut attempt = GameNotesAttempt {
            snapshot: GameNotesSnapshot { ticket: current, read: GameNotesRead::Loading, open_note: None },
            reply: None,
            last_frame: 1,
        };
        for ticket in [
            GameNotesTicket { scope: GameNotesScope { owner: scope.owner + 1, ..scope }, ..current },
            GameNotesTicket { scope: GameNotesScope { app_id: 730, ..scope }, ..current },
            GameNotesTicket { scope: GameNotesScope { view: Id::unique(("synthetic-notes", 1_u64, 3_u64)), ..scope }, ..current },
            GameNotesTicket { scope: GameNotesScope { view: Id::unique(("synthetic-notes", 2_u64, 2_u64)), ..scope }, ..current },
            GameNotesTicket { request: 4, ..current },
        ] {
            attempt.accept(GameNotesSnapshot { ticket, read: GameNotesRead::Empty, open_note: None });
            assert!(matches!(attempt.snapshot.read, GameNotesRead::Loading));
        }
        attempt.accept(GameNotesSnapshot { ticket: current, read: GameNotesRead::Failed, open_note: None });
        assert!(matches!(attempt.snapshot.read, GameNotesRead::Failed));
        attempt.accept(GameNotesSnapshot { ticket: current, read: GameNotesRead::Empty, open_note: None });
        assert!(matches!(attempt.snapshot.read, GameNotesRead::Failed));
    }


    #[test]
    fn game_notes_projection_expands_only_an_owned_note_and_clear_retires_it() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(Default::default(), |ui| {
            let scope = GameNotesScope { owner: 76561198000000001, app_id: 570, view: Id::unique("notes-synthetic-visit") };
            let ticket = GameNotesTicket { scope, request: 2 };
            let mut doc = local::notes::GameNotes::empty(scope.owner, scope.app_id);
            doc.notes.push(local::notes::NoteEntry {
                id: 7, title: "Synthetic".into(), body: "fixture".into(), pinned: false,
                created_at: 5, updated_at: 9,
            });
            let slot = game_notes_slot(ui.ctx());
            let last_frame = ui.ctx().cumulative_frame_nr();
            ui.ctx().data_mut(|data| data.insert_temp(slot, GameNotesAttempt {
                snapshot: GameNotesSnapshot { ticket, read: GameNotesRead::Ready(std::sync::Arc::new(doc)), open_note: None },
                reply: None,
                last_frame,
            }));
            let open = || ui.ctx().data(|data| data.get_temp::<GameNotesAttempt>(slot).and_then(|a| a.snapshot.open_note));
            select_game_note(ui, GameNotesTicket { request: 1, ..ticket }, Some(7));
            select_game_note(ui, ticket, Some(8));
            assert_eq!(open(), None);
            select_game_note(ui, ticket, Some(7));
            assert_eq!(open(), Some(7));
            select_game_note(ui, ticket, None);
            assert_eq!(open(), None);
            clear_game_notes(ui.ctx());
            assert!(ui.ctx().data(|data| data.get_temp::<GameNotesAttempt>(slot)).is_none());
        });
    }

    #[test]
    fn game_note_physical_back_requires_prior_live_scope_and_consumes_only_one_frame() {
        let ctx = egui::Context::default();
        let scope = GameNotesScope {
            owner: 76561198000000001, app_id: 570,
            view: Id::unique(("synthetic-note-back-visit", 1_u64, 1_u64)),
        };
        let ticket = GameNotesTicket { scope, request: 9 };
        let row = private_ui_id(("bp-detail-read-note", ticket, 7_u64));
        let close = private_ui_id(("bp-detail-note-close", ticket, 7_u64));
        let frame_input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(240.0, 80.0))),
            ..Default::default()
        };
        let _ = ctx.run_ui(frame_input(), |ui| {
            let ctx = ui.ctx();
            let mut doc = local::notes::GameNotes::empty(scope.owner, scope.app_id);
            doc.notes.push(local::notes::NoteEntry {
                id: 7, title: "Synthetic".into(), body: "Line for the short view.\n".repeat(90),
                pinned: false, created_at: 0, updated_at: 0,
            });
            let attempt = GameNotesAttempt {
                snapshot: GameNotesSnapshot {
                    ticket, read: GameNotesRead::Ready(std::sync::Arc::new(doc)), open_note: Some(7),
                },
                reply: None,
                last_frame: ctx.cumulative_frame_nr(),
            };
            let slot = game_notes_slot(ctx);
            ctx.data_mut(|data| data.insert_temp(slot, attempt));
            record_game_note_back_paint(ctx, ticket, 7, row, close);
            assert_eq!(consume_game_note_back(ctx, scope, Some(row)), None);
        });
        let _ = ctx.run_ui(frame_input(), |ui| {
            let ctx = ui.ctx();
            for other in [
                GameNotesScope { owner: scope.owner + 1, ..scope },
                GameNotesScope { app_id: scope.app_id + 1, ..scope },
                GameNotesScope { view: Id::unique(("synthetic-note-back-visit", 2_u64, 1_u64)), ..scope },
                GameNotesScope { view: Id::unique(("synthetic-note-back-visit", 1_u64, 2_u64)), ..scope },
            ] {
                assert_eq!(consume_game_note_back(ctx, other, Some(row)), None);
            }
            assert_eq!(consume_game_note_back(ctx, scope, Some(Id::unique("another-row"))), None);
            assert_eq!(consume_game_note_back(ctx, scope, None), None);
            let slot = game_notes_slot(ctx);
            let original = ctx.data(|data| data.get_temp::<GameNotesAttempt>(slot)).unwrap();
            let mut new_request = original.clone();
            new_request.snapshot.ticket.request += 1;
            ctx.data_mut(|data| data.insert_temp(slot, new_request));
            assert_eq!(consume_game_note_back(ctx, scope, Some(close)), None);
            let mut other_note = original.clone();
            other_note.snapshot.open_note = Some(8);
            ctx.data_mut(|data| data.insert_temp(slot, other_note));
            assert_eq!(consume_game_note_back(ctx, scope, Some(close)), None);
            ctx.data_mut(|data| data.insert_temp(slot, original));

            assert_eq!(consume_game_note_back(ctx, scope, Some(close)), Some(GameNoteBack::Collapsed(row)));
            assert!(ctx.data(|data| data.get_temp::<GameNotesAttempt>(slot).unwrap().snapshot.open_note.is_none()));
            begin_game_note_back_paint(ctx);
            assert_eq!(consume_game_note_back(ctx, scope, Some(row)), Some(GameNoteBack::Duplicate));
        });
        let _ = ctx.run_ui(frame_input(), |ui| {
            assert_eq!(consume_game_note_back(ui.ctx(), scope, Some(row)), None);
        });
    }


    #[test]
    fn w177_known_game_kinds_and_fallback() {
        assert!(game_kind(None) && game_kind(Some("demo")) && game_kind(Some("game")));
        for k in ["music","application","tool","video","dlc"] { assert!(!game_kind(Some(k))); }
    }

    #[test]
    fn great_on_deck_and_steam_library_filter_matching() {
        use library_search::{LibraryFilterState, LibraryInstallScope};

        let make_app = |app_id: AppId, name: &str, deck: u8, categories: Vec<u32>| model::OwnedApp {
            app_id,
            name: name.into(),
            kind: "game".into(),
            launch: Vec::new(),
            icon: None,
            parent: None,
            install_dir: String::new(),
            depots: Vec::new(),
            supported_languages: Vec::new(),
            branches: Vec::new(),
            cloud: None,
            store_assets: false,
            art: Vec::new(),
            artwork: Vec::new(),
            categories,
            genres: Vec::new(),
            deck,
            steamos_compat: 0,
            install_script: None,
            logo_anchor: None,
            library_sort: Default::default(),
        };

        let verified = make_app(10, "Hades", 3, vec![28]);
        let playable = make_app(20, "Factorio", 2, vec![]);
        let unsupported = make_app(30, "VR Only", 1, vec![]);

        assert!(is_steamos_compatible_app(&model::OwnedApp { deck: 0, steamos_compat: 2, ..Default::default() }));
        assert!(!is_steamos_compatible_app(&model::OwnedApp { deck: 3, steamos_compat: 1, ..Default::default() }));
        assert!(!is_steamos_compatible_app(&verified));
        assert!(!is_steamos_compatible_app(&unsupported));
        let mut details = store::Details::default();
        assert_eq!(format_developer_publisher(&details), "");
        details.developers = vec!["Valve".into()];
        details.publishers = vec!["Valve".into()];
        assert_eq!(format_developer_publisher(&details), "Valve");
        details.publishers = vec!["Publisher Co".into()];
        assert_eq!(format_developer_publisher(&details), "Valve · Publisher Co");

        let default_filter = LibraryFilterState::default();
        assert!(!matches_steam_library_filter(&default_filter, true, Some(&verified), true, false));
        assert!(!matches_steam_library_filter(&default_filter, true, Some(&playable), true, false));
        assert!(!matches_steam_library_filter(&default_filter, true, Some(&unsupported), true, false));

        let multi = LibraryFilterState {
            extra: Default::default(),
            deck_verified_only: false,
            deck_playable_or_verified: true,
            steamos: Default::default(),
            controller_full: true,
            ready_only:false,
            install_scope: LibraryInstallScope::InstalledLocal,
            genre_tag: None,
            sort_mode: library_search::LibrarySortMode::ReleaseDate,
        };
        assert!(matches_steam_library_filter(&multi, false, Some(&verified), true, false));
        assert!(!matches_steam_library_filter(&multi, false, Some(&verified), false, false));
        assert!(!matches_steam_library_filter(&multi, false, Some(&playable), true, false));
    }

    #[test]
    fn detail_tab_lb_rb_dispatch_wraps_cleanly() {
        use steam_detail::DetailTab as Tab;

        let mut tab = Tab::Activity;
        tab = tab.step(1);
        assert_eq!(tab, Tab::YourStuff);
        tab = tab.step(-1);
        assert_eq!(tab, Tab::Activity);
        // Wrapping backward from Activity lands on GameInfo.
        tab = tab.step(-1);
        assert_eq!(tab, Tab::GameInfo);
        // Wrapping forward from GameInfo lands back on Activity.
        tab = tab.step(1);
        assert_eq!(tab, Tab::Activity);
    }

    #[test]
    fn detail_header_opacity_curve_clamps_and_handles_non_finite() {
        assert!((steam_detail::detail_header_bg_opacity(0.0, 1.0) - 0.0).abs() < 1e-6);
        assert!((steam_detail::detail_header_bg_opacity(-40.0, 1.0) - 0.0).abs() < 1e-6);
        assert!((steam_detail::detail_header_bg_opacity(70.0, 1.0) - 0.45).abs() < 1e-6);
        assert!((steam_detail::detail_header_bg_opacity(140.0, 1.0) - 0.90).abs() < 1e-6);
        assert!((steam_detail::detail_header_bg_opacity(500.0, 1.0) - 0.90).abs() < 1e-6);
        assert!((steam_detail::detail_header_bg_opacity(f32::NAN, 1.0) - 0.0).abs() < 1e-6);
        assert!(
            (steam_detail::detail_header_bg_opacity(f32::INFINITY, 1.0)
                - super::super::DEFAULT_HEADER_BG_OPACITY)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn wishlist_page_filter_sort_and_empty_state_logic() {
        use client::wishlist::{WishlistFilter, WishlistSort};

        let rows = vec![
            WishlistRow {
                app_id: 100,
                rank: 0,
                added: 1000,
                name: "Zelda-like".into(),
                discount: 0,
                price_label: "$19.99".into(),
            },
            WishlistRow {
                app_id: 200,
                rank: 1,
                added: 3000,
                name: "Alpha".into(),
                discount: 50,
                price_label: "$9.99".into(),
            },
            WishlistRow {
                app_id: 300,
                rank: 2,
                added: 2000,
                name: "Beta".into(),
                discount: 25,
                price_label: "$14.99".into(),
            },
        ];

        let on_sale = filter_and_sort_wishlist_rows(&rows, WishlistFilter::OnSale, WishlistSort::Discount);
        assert_eq!(on_sale.iter().map(|r| r.app_id).collect::<Vec<_>>(), vec![200, 300]);

        let by_name = filter_and_sort_wishlist_rows(&rows, WishlistFilter::All, WishlistSort::Name);
        assert_eq!(by_name.iter().map(|r| r.app_id).collect::<Vec<_>>(), vec![200, 300, 100]);

        let by_rank = filter_and_sort_wishlist_rows(&rows, WishlistFilter::All, WishlistSort::Rank);
        assert_eq!(by_rank.iter().map(|r| r.app_id).collect::<Vec<_>>(), vec![100, 200, 300]);

        let empty_rows: Vec<WishlistRow> = Vec::new();
        assert!(filter_and_sort_wishlist_rows(&empty_rows, WishlistFilter::All, WishlistSort::Rank).is_empty());

        let no_sale = vec![rows[0].clone()];
        assert!(filter_and_sort_wishlist_rows(&no_sale, WishlistFilter::OnSale, WishlistSort::Rank).is_empty());
    }

    #[test]
    fn wishlist_page_consumes_registered_destination_once_and_yields_to_manual_navigation() {
        use client::wishlist::{WishlistFilter::*, WishlistSort::*};
        let view = wishlist_focus_view(9, 1, All, Rank);
        let ticket = super::super::steam_skin_store_extra::WishlistPageFocus { owner: 7, issued_frame: 20, view, first_app: 31 };
        let mut pending = Some(ticket);
        assert_eq!(take_wishlist_focus(&mut pending, 7, view, 20, false, &[1, 2]), None);
        assert!(pending.is_some());
        let row = Id::unique(("bp-wish-row", 31u32));
        assert_eq!(take_wishlist_focus(&mut pending, 7, view, 21, false, &[32, 31]), Some(row));
        assert_eq!(take_wishlist_focus(&mut pending, 7, view, 21, false, &[32, 31]), None);
        for (owner, dest, manual) in [(8, view, false), (7, view, true),
            (7, wishlist_focus_view(9, 1, OnSale, Rank), false), (7, wishlist_focus_view(9, 1, All, Name), false),
            (7, wishlist_focus_view(10, 1, All, Rank), false), (7, wishlist_focus_view(9, 0, All, Rank), false)] {
            let mut pending = Some(ticket);
            assert_eq!(take_wishlist_focus(&mut pending, owner, dest, 21, manual, &[31]), None);
            assert!(pending.is_none());
        }
        assert_eq!(take_wishlist_focus(&mut Some(ticket), 7, view, 21, false, &[32]),
            Some(Id::unique(("bp-wish-row", 32u32))));
    }

    #[test]
    fn w35_preview_tracks_focused_row_or_first_visible_and_retains_retry() {
        assert_eq!(market_preview_index([(0,false,false),(1,false,true),(2,true,false)].into_iter()), Some(2));
        assert_eq!(market_preview_index([(0,false,false),(1,false,true),(2,false,true)].into_iter()), Some(1));
        assert_eq!(market_preview_index([(0,false,false)].into_iter()), None);
        let row = MarketPreviewRow { buyer: 115, app: 7, hash: "fixture", currency: 23 };
        let id = Id::unique(("listing", 1));
        assert_ne!(row.retry_id(9, id), row.retry_id(10, id));
        assert_ne!(row.retry_id(9, id), row.retry_id(9, Id::unique(("listing", 2))));
        assert_ne!(row.retry_id(9, id), MarketPreviewRow { currency: 1, ..row }.retry_id(9, id));
    }

    #[test]
    fn w35_read_claims_deduplicate_repaints_throttle_and_isolate_quote_identity() {
        let key = MarketReadKey { owner: 9, app: 7, hash: "fixture".to_owned(), currency: 23 };
        let mut q = MarketQuoteReads::default();
        assert_eq!(q.claim(key.clone(), 0.0, false), MarketRead::Send);
        assert_eq!(q.claim(key.clone(), 0.1, false), MarketRead::Hold);
        assert_eq!(q.claim(key.clone(), 1.1, true), MarketRead::Hold);
        let other = MarketReadKey { owner: 10, ..key.clone() };
        assert_eq!(q.claim(other.clone(), 0.5, false), MarketRead::Wait(0.5));
        assert_eq!(q.claim(other, 1.0, false), MarketRead::Send);
        assert_eq!(q.claim(MarketReadKey { app: 8, ..key.clone() }, 2.0, false), MarketRead::Send);
        assert_eq!(q.claim(MarketReadKey { hash: "another".into(), ..key.clone() }, 3.0, false), MarketRead::Send);
        assert_eq!(q.claim(MarketReadKey { currency: 1, ..key.clone() }, 4.0, false), MarketRead::Send);
        assert_eq!(q.claim(key.clone(), 5.0, true), MarketRead::Send);
        assert_eq!(q.claim(key.clone(), 55.0, false), MarketRead::Hold);
        assert_eq!(q.claim(key.clone(), f64::NAN, true), MarketRead::Hold);
        for i in 0..100 {
            assert_eq!(q.claim(MarketReadKey { app: 100+i, ..key.clone() }, 100.0+i as f64, false), MarketRead::Send);
        }
        assert_eq!(q.recent.len(), 64);
    }

    #[test]
    fn w35_sold_receipt_is_not_a_buyer_quote() {
        let entry = model::MarketHistoryEntry { price: 100, kind: model::MarketHistoryKind::Sold, ..Default::default() };
        assert_eq!(market_history_buyer(&entry), 0);
        assert_eq!(market_history_buyer(&model::MarketHistoryEntry { kind: model::MarketHistoryKind::Purchased, ..entry }), 100);
    }

    #[test]
    fn wishlist_page_window_bounds_rows_and_clamps_out_of_range_pages() {
        // Empty list always resolves to page 0 of 1 with empty slice.
        assert_eq!(wishlist_page_window(0, 0, BP_WISHLIST_PAGE_SIZE), (0, 1, 0, 0));
        assert_eq!(wishlist_page_window(0, 5, BP_WISHLIST_PAGE_SIZE), (0, 1, 0, 0));

        // Exact single page.
        assert_eq!(wishlist_page_window(30, 0, BP_WISHLIST_PAGE_SIZE), (0, 1, 0, 30));
        assert_eq!(wishlist_page_window(30, 3, BP_WISHLIST_PAGE_SIZE), (0, 1, 0, 30));

        // 6,548-item real wishlist: bounded to <= 30 rows per frame across 219 pages.
        let (p0, total_pages, s0, e0) = wishlist_page_window(6_548, 0, BP_WISHLIST_PAGE_SIZE);
        assert_eq!((p0, total_pages, s0, e0), (0, 219, 0, 30));
        assert!(e0 - s0 <= BP_WISHLIST_PAGE_SIZE);

        let (p_last, tp2, sl, el) = wishlist_page_window(6_548, 999, BP_WISHLIST_PAGE_SIZE);
        assert_eq!((p_last, tp2, sl, el), (218, 219, 6_540, 6_548));
        assert!(el - sl <= BP_WISHLIST_PAGE_SIZE);

        // Zero page size guards against division by zero.
        assert_eq!(wishlist_page_window(5, 2, 0), (2, 5, 2, 3));
    }

    #[test]
    fn sh5_steam_skin_controls_suppress_cyan_ring_and_preserve_aurora_default() {
        use super::super::steam_skin::SpPalette;
        use super::super::steam_skin_switch::ActiveSkin;

        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let theme = ui::Theme::default();
        let btn_id = Id::unique("sh5-test-btn");
        let row_id = Id::unique("sh5-test-row");
        let dl_id = Id::unique("sh5-test-dl-btn");

        let measure = |skin: Option<ActiveSkin>, target: Id, kind: Kind, paint_ring: bool| -> (usize, bool) {
            let ctx = egui::Context::default();
            if let Some(skin) = skin {
                super::super::steam_skin_switch::publish_active_skin(&ctx, skin);
            }
            assert_eq!(is_steam_skin(&ctx), skin != Some(ActiveSkin::AuroraDefault));
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin.unwrap_or(ActiveSkin::SteamGameMode));
            bp.focus.current = Some(target);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    if target == btn_id {
                        let _ = button_with_theme(&mut bp, ui, &theme, 1.0, btn_id, pos2(40.0, 40.0), 180.0, Some(icons::PLAY), "Play", kind, None);
                    } else if target == row_id {
                        let _ = compact_row_with_theme(&mut bp, ui, &theme, 1.0, row_id, Rect::from_min_size(pos2(40.0, 140.0), vec2(520.0, 52.0)), icons::GEAR, "Settings", "Enabled");
                    } else {
                        let row = Re5DownloadRow::new(dl_id, None, "Test title".into(), "Paused".into());
                        let layout = re5_download_row_layout(0.0, screen.width(), 220.0, 1.0);
                        let _ = re5_download_row(&mut bp, ui, layout, &row, 1.0, true, false);
                    }
                    if paint_ring {
                        bp.focus.paint_ring(ui, &theme, 1.0, 4.0, screen);
                    }
                },
            );
            out.textures_delta.clear();
            let strokes = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0)).count();
            let has_white_fill = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG));
            (strokes, has_white_fill)
        };

        for skin in [Some(ActiveSkin::SteamGameMode), None] {
            // SteamGameMode: zero outer focus-ring shapes emitted for EVERY button kind, compact_row, and download action btn.
            for (name, kind, expect_white_bg) in [
                ("Play", Kind::Play, false),
                ("Primary", Kind::Primary, false),
                ("Secondary", Kind::Secondary, true),
                ("Danger", Kind::Danger, false),
                ("Muted", Kind::Muted, true),
            ] {
                let (without_ring, has_white) = measure(skin, btn_id, kind, false);
                let (with_ring, _) = measure(skin, btn_id, kind, true);
                assert_eq!(with_ring - without_ring, 0, "SteamGameMode button({name}) must suppress focus.paint_ring");
                if expect_white_bg {
                    assert!(has_white, "SteamGameMode focused button({name}) must paint #FFFFFF FOCUS_BG");
                }
            }
            let (row_wo, row_white) = measure(skin, row_id, Kind::Secondary, false);
            let (row_w, _) = measure(skin, row_id, Kind::Secondary, true);
            assert_eq!(row_w - row_wo, 0, "SteamGameMode compact_row must suppress focus.paint_ring");
            assert!(row_white, "SteamGameMode focused compact_row must paint #FFFFFF FOCUS_BG");

            let (dl_wo, dl_white) = measure(skin, dl_id, Kind::Secondary, false);
            let (dl_w, _) = measure(skin, dl_id, Kind::Secondary, true);
            assert_eq!(dl_w - dl_wo, 0, "SteamGameMode re5_download_row must suppress focus.paint_ring");
            assert!(dl_white, "SteamGameMode focused re5_download_row must paint #FFFFFF FOCUS_BG");
        }

        // AuroraDefault: zero regression — outer focus ring is still emitted for button & compact_row.
        for (name, kind) in [("Play", Kind::Play), ("Primary", Kind::Primary), ("Secondary", Kind::Secondary), ("Danger", Kind::Danger)] {
            let (without_ring, _) = measure(Some(ActiveSkin::AuroraDefault), btn_id, kind, false);
            let (with_ring, _) = measure(Some(ActiveSkin::AuroraDefault), btn_id, kind, true);
            assert!(with_ring > without_ring, "AuroraDefault button({name}) must preserve focus.ring_around");
        }
        let (arow_wo, _) = measure(Some(ActiveSkin::AuroraDefault), row_id, Kind::Secondary, false);
        let (arow_w, _) = measure(Some(ActiveSkin::AuroraDefault), row_id, Kind::Secondary, true);
        assert!(arow_w > arow_wo, "AuroraDefault compact_row must preserve focus.ring_around");
    }
}


#[cfg(test)]
#[test]
fn unknown_denominator_native_transfer_never_borrows_app_history() {
    use client::download::{TransferActivity,TransferAmount,TransferReadback};
    let d = project_native_transfer(17,TransferReadback{
        phase:TransferActivity::DiskWrite,network:TransferAmount{done:9,total:None},
        disk:TransferAmount{done:3,total:Some(5)},network_bps:0,disk_bps:2,reused_bytes:1,eta_seconds:None,
    }).unwrap();
    assert_eq!((d.app_id,d.downloaded,d.download_total,d.disk_done,d.disk_total),(17,9,0,3,5));
    let (network,disk,_) = re5_download_active_bars(&d);
    assert!(network.is_none());
    assert!(disk.is_some());
}
