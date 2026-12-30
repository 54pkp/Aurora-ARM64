//! A profile's showcases as Steam shows them: favorite game and group,
//! custom text, artwork, screenshots, workshop items and guides, items,
//! badges, achievements, games and reviews, in the order their owner chose.

use super::{Profile, panel};
use client::Command;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::{AppId, Showcase, ShowcaseAchievement, ShowcaseGame, SteamId, art, showcase as kind};
use ui::{Theme, icons, widgets as w};

/// Open a link from Steam text: Steam pages in Aurora, the rest in the browser.
pub(super) fn follow(ctx: &mut Ctx, url: Option<String>) {
    if let Some(a) = url.as_deref().and_then(crate::links::web_action) {
        ctx.act(a);
    }
}

const COMPACT_STACK_W: f32 = 440.0;
const PROGRESS_STACK_W: f32 = 520.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct GridLayout {
    cols: usize,
    cell_w: f32,
}

fn responsive_grid(avail: f32, max_cols: usize, min_cell_w: f32, gap: f32) -> GridLayout {
    let avail = avail.max(0.0);
    let mut cols = max_cols.max(1);
    while cols > 1 {
        let cell = (avail - gap * (cols - 1) as f32) / cols as f32;
        if cell >= min_cell_w {
            return GridLayout { cols, cell_w: cell.floor().max(1.0) };
        }
        cols -= 1;
    }
    GridLayout { cols: 1, cell_w: avail.floor().max(1.0) }
}

fn stat_spacing(avail: f32, desktop_gap: f32) -> egui::Vec2 {
    let x = if avail < COMPACT_STACK_W {
        desktop_gap.min(20.0)
    } else {
        desktop_gap
    };
    vec2(x, 10.0)
}

fn header_size_for_width(avail: f32, max_w: f32) -> egui::Vec2 {
    let w = avail.clamp(1.0, max_w);
    vec2(w, (w * 69.0 / 184.0).round().max(1.0))
}

// Called after the trophy has taken its actual width. When icons share
// the row reserve six cells, the five inner gaps and the gap after the bar.
fn progress_bar_width(remaining: f32, stacked: bool) -> f32 {
    let reserve = if stacked { 0.0 } else { 6.0 * 36.0 + 5.0 * 6.0 + 20.0 };
    (remaining - reserve).clamp(1.0, 340.0)
}

fn title_of(s: &Showcase) -> String {
    match s.kind {
        kind::RARE_ACHIEVEMENTS => t!("Rarest Achievement Showcase").to_string(),
        kind::GAME_COLLECTOR => t!("Game Collector").to_string(),
        kind::ITEMS => t!("Item Showcase").to_string(),
        kind::TRADE => t!("Items Up For Trade").to_string(),
        kind::BADGES => t!("Badge Collector").to_string(),
        kind::FAVORITE_GAME => t!("Favorite Game").to_string(),
        kind::SCREENSHOTS => t!("Screenshot Showcase").to_string(),
        kind::CUSTOM_TEXT => s.slots.first().map(|x| x.title.trim().to_string()).filter(|x| !x.is_empty()).unwrap_or_else(|| t!("Custom Info Box").to_string()),
        kind::FAVORITE_GROUP => t!("Favorite Group").to_string(),
        kind::REVIEW => t!("Review Showcase").to_string(),
        // Steam titles both "Workshop Showcase".
        kind::WORKSHOP | kind::MY_WORKSHOP => t!("Workshop Showcase").to_string(),
        kind::ARTWORK | kind::SINGLE_ARTWORK => t!("Artwork Showcase").to_string(),
        kind::VIDEO => t!("Video Showcase").to_string(),
        kind::GUIDES => t!("Favorite Guide").to_string(),
        kind::MY_GUIDES => t!("My Guides Showcase").to_string(),
        kind::ACHIEVEMENTS => t!("Achievement Showcase").to_string(),
        kind::GREENLIGHT | kind::MY_GREENLIGHT => t!("Greenlight Showcase").to_string(),
        kind::SALIEN => t!("Saliens Showcase").to_string(),
        kind::REACTIONS => t!("Awards Showcase").to_string(),
        kind::COMPLETIONIST => t!("Completionist Showcase").to_string(),
        kind::REPLAY => t!("Steam Replay").to_string(),
        _ => t!("Showcase").to_string(),
    }
}

enum ShowcaseReadout<'a> {
    Hidden,
    Pending,
    Failed { can_retry: bool },
    Ready(&'a [Showcase]),
}

fn can_retry_showcases(error: &str) -> bool {
    // These are denial/auth outcomes, not transient read failures. Never
    // display the raw backend detail (it may contain private information).
    error != "private"
        && !error.starts_with("Access denied")
        && !error.starts_with("The Steam session expired.")
}

fn showcase_readout(
    result: Option<&Result<Vec<Showcase>, String>>,
    pending: bool,
    live: bool,
) -> ShowcaseReadout<'_> {
    match result {
        Some(Ok(list)) => ShowcaseReadout::Ready(list),
        _ if pending && live => ShowcaseReadout::Pending,
        Some(Err(error)) => ShowcaseReadout::Failed {
            can_retry: live && can_retry_showcases(error),
        },
        None => ShowcaseReadout::Hidden,
    }
}

fn achievement_location(viewer: Option<SteamId>, subject: SteamId, app: AppId) -> Option<String> {
    let viewer = viewer?;
    if subject == 0 || app == 0 {
        return None;
    }
    Some(if subject == viewer { app.to_string() } else { format!("{app}/{subject}") })
}

impl Profile {
    /// Navigation belongs to the currently painted, readable profile visit.
    fn showcase_viewer(&self, state: &client::State, subject: SteamId) -> Option<SteamId> {
        let viewer = crate::offline_ui::session_owner(state)?;
        let surface = self.surface?;
        (state.online()
            && state.launch_epoch != 0
            && surface.viewer == Some(viewer)
            && surface.epoch == state.launch_epoch
            && surface.subject == subject
            && self.viewing.unwrap_or(viewer) == subject
            && self.vanity.is_none()
            && self.section == super::Section::Profile
            && surface.access == super::ProfileContentAccess::Open
            && surface.remote_ready)
            .then_some(viewer)
    }

    fn showcase_widget_scope(&self, subject: SteamId, index: usize, kind: i32)
        -> (&'static str, SteamId, u64, u64, usize, i32)
    {
        // Alias consent already supplies a route generation, including Back
        // to the same subject; the surface generation also follows session/access.
        ("profile-showcase", subject, self.surface_generation, self.alias_menu_epoch, index, kind)
    }

    fn request_showcases(&mut self, ctx: &Ctx, id: SteamId, retry: bool) {
        if !super::profile_session_live(ctx.state) {
            return;
        }
        let permitted = match ctx.state.showcases.get(&id) {
            None => !retry,
            Some(Err(error)) => retry && can_retry_showcases(error),
            Some(Ok(_)) => false,
        };
        if permitted && self.showcase_requested.insert(id) {
            ctx.send(Command::LoadShowcases { steam_id: id, language: i18n::language().steam_name().into() });
        }
    }

    /// Every showcase on the profile, each in its own panel.
    pub(super) fn showcases(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId) {
        self.request_showcases(ctx, id, false);
        let list = match showcase_readout(
            ctx.state.showcases.get(&id),
            self.showcase_requested.contains(&id),
            super::profile_session_live(ctx.state),
        ) {
            ShowcaseReadout::Ready(list) => list.to_vec(),
            ShowcaseReadout::Hidden => return,
            ShowcaseReadout::Failed { can_retry } => {
                let mut retry = false;
                panel(ui, t, |ui| {
                    super::section_title(ui, t, t!("Showcase"));
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(w::text(t!("Unavailable"), 13.5, t.text_dim)).wrap());
                    if can_retry {
                        ui.add_space(6.0);
                        retry = w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked();
                    }
                });
                ui.add_space(4.0);
                if retry {
                    self.request_showcases(ctx, id, true);
                }
                return;
            }
            ShowcaseReadout::Pending => {
                panel(ui, t, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 120.0), Sense::hover());
                    w::skeleton(ui, t, r, t.corner_small());
                });
                ui.add_space(4.0);
                return;
            }
        };
        // Completionist and Workshop showcases as Steam's page draws them
        // (game headers, workshop pictures and stats only it has), matched
        // to the showcases by their order on the page.
        let page = match self.cached_profile_page(ctx.state, id) {
            Some(Ok(p)) => Some(p.clone()),
            _ => None,
        };
        let (mut nth_completionist, mut nth_workshop, mut nth_awards, mut nth_collector) = (0, 0, 0, 0);
        for (list_idx, s) in list.iter().enumerate() {
            let from_page = match s.kind {
                kind::COMPLETIONIST => {
                    nth_completionist += 1;
                    page.as_ref().and_then(|p| p.completionist.get(nth_completionist - 1)).filter(|c| !c.games.is_empty()).map(PageShowcase::Completionist)
                }
                kind::MY_WORKSHOP => {
                    nth_workshop += 1;
                    page.as_ref().and_then(|p| p.workshop.get(nth_workshop - 1)).map(PageShowcase::Workshop)
                }
                kind::GAME_COLLECTOR => {
                    nth_collector += 1;
                    page.as_ref().and_then(|p| p.collectors.get(nth_collector - 1)).map(PageShowcase::Collector)
                }
                kind::REACTIONS => {
                    nth_awards += 1;
                    page.as_ref().and_then(|p| p.awards.get(nth_awards - 1)).map(PageShowcase::Awards)
                }
                _ => None,
            };
            if from_page.is_none() && !self.has_content(ctx, id, s) {
                continue;
            }
            ui.push_id(self.showcase_widget_scope(id, list_idx, s.kind), |ui| {
                panel(ui, t, |ui| {
                    // Steam shows artwork on its own, without a title bar.
                    if !matches!(s.kind, kind::ARTWORK | kind::SINGLE_ARTWORK) {
                        super::showcase_section_title(ui, t, &title_of(s));
                        ui.add_space(8.0);
                    }
                    match from_page {
                        Some(PageShowcase::Completionist(c)) => completionist(ui, t, ctx, c),
                        Some(PageShowcase::Workshop(w)) => my_workshop(ui, t, ctx, w),
                        Some(PageShowcase::Awards(a)) => awards(ui, t, ctx, a),
                        Some(PageShowcase::Collector(c)) => collector(ui, t, ctx, c),
                        None if s.kind == kind::GUIDES => {
                            let guides = page.as_ref().map_or(&[][..], |p| p.guides.as_slice());
                            guide_cards(ui, t, ctx, s, guides);
                        }
                        None => self.showcase_body(ui, t, ctx, id, s),
                    }
                });
            });
            ui.add_space(4.0);
        }
    }

    /// Whether there's anything to draw (empty showcases are skipped, like Steam).
    fn has_content(&self, ctx: &Ctx, id: SteamId, s: &Showcase) -> bool {
        match s.kind {
            kind::GUIDES => guide_files(s).next().is_some(),
            kind::FAVORITE_GROUP => s.group.is_some(),
            kind::CUSTOM_TEXT => s.slots.iter().any(|x| !x.notes.trim().is_empty() || !x.title.trim().is_empty()),
            kind::BADGES => matches!(ctx.state.badges.get(&id), Some(Ok(b)) if !b.items.is_empty()),
            kind::GAME_COLLECTOR => true,
            kind::MY_WORKSHOP | kind::MY_GUIDES | kind::VIDEO | kind::GREENLIGHT | kind::MY_GREENLIGHT | kind::SALIEN | kind::REACTIONS | kind::REPLAY => true,
            kind::RARE_ACHIEVEMENTS | kind::ACHIEVEMENTS => s.slots.iter().any(|x| x.achievement.is_some()),
            kind::COMPLETIONIST | kind::FAVORITE_GAME => s.slots.iter().any(|x| x.app_id != 0),
            _ => s.slots.iter().any(|x| x.app_id != 0 || x.file.is_some() || x.asset_id != 0),
        }
    }

    fn showcase_body(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, s: &Showcase) {
        let viewer = self.showcase_viewer(ctx.state, id);
        match s.kind {
            kind::FAVORITE_GAME => {
                if let Some(app) = s.slots.iter().map(|x| x.app_id).find(|a| *a != 0) {
                    favorite_game(ui, t, ctx, viewer, id, app, s.games.iter().find(|g| g.app_id == app));
                }
            }
            kind::FAVORITE_GROUP => {
                if let Some(g) = &s.group {
                    favorite_group(ui, t, g);
                }
            }
            kind::CUSTOM_TEXT => {
                if let Some(body) = s.slots.iter().map(|x| x.notes.trim()).find(|n| !n.is_empty()) {
                    let url = ui::steam_text::show(ui, t, body, ui::steam_text::Mode::Markup, 14.0, t.text);
                    follow(ctx, url);
                }
            }
            kind::SCREENSHOTS | kind::ARTWORK | kind::SINGLE_ARTWORK | kind::WORKSHOP => files(ui, t, ctx, s),
            kind::ITEMS | kind::TRADE => self.items(ui, t, ctx, id, s),
            kind::BADGES => badge_collector(ui, t, ctx, id, s),
            kind::GAME_COLLECTOR => game_collector(ui, t, ctx, id, s),
            kind::RARE_ACHIEVEMENTS | kind::ACHIEVEMENTS => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for (index, slot) in s.slots.iter().enumerate() {
                        if let Some(a) = &slot.achievement {
                            ui.push_id((index, slot.app_id, &slot.title), |ui| {
                                let target = achievement_location(viewer, id, slot.app_id);
                                if achievement_icon(ui, t, a, 64.0, target.is_some()) {
                                    ctx.navigate("achievements", target);
                                }
                            });
                        }
                    }
                });
            }
            kind::COMPLETIONIST => {
                for g in &s.games {
                    game_progress_row(ui, t, ctx, g, achievement_location(viewer, id, g.app_id));
                    ui.add_space(6.0);
                }
            }
            kind::REVIEW => review(ui, t, ctx, id, s),
            _ => {
                // Showcases Aurora doesn't draw yet: open them on Steam.
                let url = match s.kind {
                    kind::MY_WORKSHOP => format!("https://steamcommunity.com/profiles/{id}/myworkshopfiles/"),
                    kind::MY_GUIDES => format!("https://steamcommunity.com/profiles/{id}/myworkshopfiles/?section=guides"),
                    kind::VIDEO => format!("https://steamcommunity.com/profiles/{id}/videos/"),
                    _ => format!("https://steamcommunity.com/profiles/{id}/"),
                };
                if w::button(ui, t, Some(icons::EXTERNAL), t!("View on Steam"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    crate::links::open_http(&url);
                }
            }
        }
    }

    /// Item and trade showcases: the chosen inventory items.
    fn items(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, s: &Showcase) {
        let size = 84.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for (index, slot) in s.slots.iter().enumerate().filter(|(_, x)| x.asset_id != 0) {
                let (app, context) = (if slot.app_id == 0 { 753 } else { slot.app_id }, if slot.context_id == 0 { 6 } else { slot.context_id });
                let key = (id, app, context);
                let retry = ctx
                    .state
                    .inventories
                    .get(&key)
                    .is_none_or(|inv| inv.error.is_some());
                let now = std::time::Instant::now();
                if retry
                    && self
                        .showcase_inventories
                        .get(&key)
                        .is_none_or(|last| now.duration_since(*last) >= std::time::Duration::from_secs(5))
                {
                    self.showcase_inventories.insert(key, now);
                    ctx.send(Command::LoadInventory { steam_id: id, app_id: app, context_id: context, language: i18n::language().steam_name().into() });
                }
                let item = ctx.state.inventories.get(&key)
                    .filter(|inv| inv.error.is_none() && (inv.steam_id, inv.app_id, inv.context_id) == key)
                    .and_then(|inv| inv.items.iter().find(|i| i.asset_id == slot.asset_id && i.context_id == context))
                    .cloned();
                // Defaults above are useful for art lookup, not evidence of a
                // deep link. A partial receipt may only prove an exact row it contains.
                let target = (self.showcase_viewer(ctx.state, id).is_some()
                    && slot.app_id != 0 && slot.context_id != 0 && item.is_some())
                    .then(|| format!("{id}/{app}/@{context}/{}", slot.asset_id));
                let page_item = self.cached_profile_page(ctx.state, id).and_then(|p| p.as_ref().ok())
                    .and_then(|p| p.showcase_items.iter().find(|(asset, _)| *asset == slot.asset_id))
                    .map(|(_, url)| url.as_str());
                ui.push_id((index, key, slot.asset_id, target.is_some()), |ui| {
                    let sense = if target.is_some() { Sense::click() } else { Sense::hover() };
                    let (r, resp) = ui.allocate_exact_size(vec2(size, size), sense);
                    ui.painter().rect_filled(r, t.corner_small(), t.raised);
                    match &item {
                        Some(item) => {
                            if !w::paint_contain(ui, r.shrink(6.0), &art::econ(&item.icon, 192), Align2::CENTER_CENTER) {
                                w::skeleton(ui, t, r.shrink(6.0), CornerRadius::same(4));
                            }
                            if let Some(c) = crate::builtin::inventory::rarity_color(item) {
                                let bar = Rect::from_min_max(pos2(r.left() + 8.0, r.bottom() - 5.0), pos2(r.right() - 8.0, r.bottom() - 2.5));
                                ui.painter().rect_filled(bar, CornerRadius::same(2), c);
                            }
                            let resp = resp.on_hover_text(format!("{}\n{}", item.name, item.kind));
                            if let Some(target) = target {
                                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    ctx.navigate("inventory", Some(target));
                                }
                            }
                        }
                        None if page_item.is_some() => {
                            if let Some(url) = page_item {
                                w::image_or_skeleton(ui, t, r.shrink(6.0), url, CornerRadius::same(4));
                            }
                        }
                        None if ctx.state.inventories.contains_key(&key) => {
                            w::placeholder(ui, t, r.shrink(6.0), "", CornerRadius::same(4));
                        }
                        None => w::skeleton(ui, t, r.shrink(6.0), CornerRadius::same(4)),
                    }
                });
            }
        });
        if s.kind == kind::TRADE {
            if let Some(notes) = s.slots.iter().map(|x| x.notes.trim()).find(|n| !n.is_empty()) {
                ui.add_space(8.0);
                let url = ui::steam_text::show(ui, t, notes, ui::steam_text::Mode::Markup, 13.5, t.text_dim);
                follow(ctx, url);
            }
        }
    }
}

/// A showcase read from Steam's profile page.
#[derive(Clone, Copy)]
enum PageShowcase<'a> {
    Completionist(&'a model::PageCompletionist),
    Workshop(&'a model::PageWorkshop),
    Awards(&'a model::PageAwards),
    Collector(&'a model::PageCollector),
}

fn enriched_guide(ui: &mut Ui, t: &Theme, g: &model::PageGuide) -> egui::Response {
    ui.horizontal_top(|ui| {
        if !g.image.is_empty() {
            let sized = format!("{}#sir-fit=contain,256x256", g.image);
            w::picture_fit_width(ui, t, &sized, 160.0, 160.0, 240.0);
        } else {
            let (rect, _) = ui.allocate_exact_size(vec2(160.0, 160.0), Sense::hover());
            w::placeholder(ui, t, rect, "", CornerRadius::ZERO);
        }
        ui.vertical(|ui| {
            ui.label(w::text_semibold(&g.title, 16.0, t.text));
            if !g.creator.is_empty() { ui.label(w::text(&g.creator, 13.0, t.text_dim)); }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if !g.app_icon.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                    w::image_or_skeleton(ui, t, r, &g.app_icon, CornerRadius::ZERO);
                }
                ui.label(w::text(&g.app, 13.0, t.text));
                if !g.rating_icon.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(80.0, 16.0), Sense::hover());
                    w::image_or_skeleton(ui, t, r, &g.rating_icon, CornerRadius::ZERO);
                }
                ui.label(w::text(&g.ratings, 12.0, t.text_dim));
            });
            if !g.description.is_empty() { ui.label(w::text(&g.description, 13.0, t.text_dim)); }
        });
    }).response.interact(Sense::click())
}

fn collector(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, collector: &model::PageCollector) {
    page_stats(ui, t, ctx, &collector.stats);
    ui.add_space(12.0);
    ui.label(w::text(t!("Featured Games"), 13.0, t.text_dim));
    ui.add_space(4.0);
    let grid = responsive_grid(ui.available_width(), 4, 110.0, 6.0);
    let card_size = vec2(grid.cell_w, (grid.cell_w * 69.0 / 184.0).round().max(1.0));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for app in &collector.games { game_header(ui, t, ctx, *app, card_size); }
    });
}

fn awards(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, awards: &model::PageAwards) {
    ui.horizontal_wrapped(|ui| {
        for (name, image, count) in &awards.items {
            ui.vertical(|ui| {
                let (rect, resp) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                w::image_or_skeleton(ui, t, rect, image, CornerRadius::ZERO);
                resp.on_hover_text(name);
                ui.add(egui::Label::new(w::text(count, 13.0, t.text_dim)));
            });
        }
    });
    ui.add_space(12.0);
    page_stats(ui, t, ctx, &awards.stats);
}

/// The blue rosette Steam puts by a completed achievement set.
const RIBBON: Color32 = Color32::from_rgb(76, 160, 240);

/// Steam's Completionist Showcase: the games' headers two to a row, each
/// with its ribbon, achievement count and rare count under it, then the
/// stats row (completed games, completed sets, average completion).
fn completionist(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, c: &model::PageCompletionist) {
    const GAP: f32 = 8.0;
    const BAR_H: f32 = 44.0;
    let grid = responsive_grid(ui.available_width(), 2, 220.0, GAP);
    let each = grid.cell_w;
    // Steam's header pictures are 460×215.
    let pic_h = (each * 215.0 / 460.0).round();
    let mut open = None;
    for row in c.games.chunks(grid.cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for g in row {
                let (r, resp) = ui.allocate_exact_size(vec2(each, pic_h + BAR_H), Sense::click());
                let pic = Rect::from_min_size(r.min, vec2(each, pic_h));
                let image = if g.image.is_empty() { art::header(g.app_id) } else { g.image.clone() };
                w::image_or_skeleton(ui, t, pic, &image, CornerRadius::ZERO);
                let bar = Rect::from_min_max(pos2(r.left(), pic.bottom()), r.max);
                let p = ui.painter();
                p.text(pos2(bar.left() + 18.0, bar.center().y), Align2::CENTER_CENTER, icons::MEDAL, w::font(24.0), RIBBON);
                let right = bar.right() - 8.0;
                let label = Rect::from_min_max(pos2((bar.left() + 34.0).min(right), bar.top()), pos2(right, bar.bottom()));
                let p = p.with_clip_rect(label);
                let clipped = if g.rare.is_empty() {
                    p.text(pos2(right, bar.center().y), Align2::RIGHT_CENTER, &g.achievements, w::font_bold(14.0), Color32::WHITE).width() > label.width()
                } else {
                    let main = p.text(pos2(right, bar.center().y + 1.0), Align2::RIGHT_BOTTOM, &g.achievements, w::font_bold(14.0), Color32::WHITE);
                    let rare = p.text(pos2(right, bar.center().y + 2.0), Align2::RIGHT_TOP, &g.rare, w::font_bold(10.5), t.text_dim);
                    main.width().max(rare.width()) > label.width()
                };
                let resp = if clipped {
                    resp.on_hover_text(format!("{}\n{}", g.achievements, g.rare).trim_end())
                } else { resp };
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    open = Some(g.url.clone());
                }
            }
        });
        ui.add_space(4.0);
    }
    if !c.stats.is_empty() {
        ui.add_space(14.0);
        page_stats(ui, t, ctx, &c.stats);
    }
    if open.is_some() {
        follow(ctx, open);
    }
}

/// Steam's Workshop Showcase: the owner's avatar and workshop name, their
/// items side by side at their own shape, then submissions and followers.
fn my_workshop(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, ws: &model::PageWorkshop) {
    let mut open_url = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let (r, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
        ui.painter().rect_filled(r, CornerRadius::ZERO, t.text_faint);
        match &ws.avatar {
            Some(u) => w::image_or_skeleton(ui, t, r.shrink(1.0), u, CornerRadius::ZERO),
            None => w::skeleton(ui, t, r.shrink(1.0), CornerRadius::ZERO),
        }
        let name = ui.add(egui::Label::new(w::text(&ws.title, 22.0, t.text)).sense(Sense::click()));
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || name.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            open_url = Some(ws.url.clone());
        }
    });
    if !ws.items.is_empty() {
        ui.add_space(24.0);
        const GAP: f32 = 4.0;
        let n = ws.items.len() as f32;
        let each = ((ui.available_width() - GAP * (n - 1.0)) / n).floor();
        let mut open = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for item in &ws.items {
                // Each picture at its own shape, like Steam: tall artwork
                // split across the items lines up as one picture.
                // Steam may return strips over 30,000 pixels tall. Decode
                // them to a bounded texture before uploading to the GPU.
                let sized = format!("{}#sir-fit=contain,256x512", item.image);
                if w::picture_fit_width(ui, t, &sized, each, 420.0, 240.0).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    open = Some(item.id);
                }
            }
        });
        if let Some(id) = open {
            ctx.navigate("workshop_item", Some(id.to_string()));
        }
    }
    if !ws.stats.is_empty() {
        ui.add_space(14.0);
        page_stats(ui, t, ctx, &ws.stats);
    }
    if open_url.as_deref().is_some_and(|u| !u.is_empty()) {
        follow(ctx, open_url);
    }
}

/// A stats row from Steam's page; stats with a link open it.
fn page_stats(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, list: &[model::PageStat]) {
    let mut open = None;
    let avail = ui.available_width();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = stat_spacing(avail, 48.0);
        for (i, s) in list.iter().enumerate() {
            let r = ui.scope(|ui| stat(ui, t, &s.value, &s.label, t.text)).response;
            let mut resp = ui.interact(
                r.rect,
                ui.scope_id().with(("page_stat", i, &s.label)),
                if s.url.is_empty() { Sense::hover() } else { Sense::click() },
            );
            if !s.tooltip.is_empty() {
                resp = resp.on_hover_text(&s.tooltip);
            }
            if !s.url.is_empty() && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                open = Some(s.url.clone());
            }
        }
    });
    if open.is_some() {
        follow(ctx, open);
    }
}

/// Big number with its label underneath, like Steam's showcase stats.
fn stat(ui: &mut Ui, t: &Theme, value: &str, label: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(w::text(value, 26.0, color));
        ui.label(w::text(label, 13.5, t.text_dim));
    });
}

fn game_name(ctx: &Ctx, id: SteamId, app: AppId) -> String {
    ctx.state
        .player_games
        .get(&id)
        .and_then(|g| g.as_ref().ok())
        .and_then(|g| g.iter().find(|x| x.app_id == app))
        .map(|g| g.name.clone())
        .or_else(|| ctx.state.app_name(app).map(String::from))
        .unwrap_or_else(|| t!("App {id}", id = app).to_string())
}

fn game_header(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, size: egui::Vec2) {
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    w::image_or_skeleton(ui, t, r, &art::header(app), t.corner_small());
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        ctx.act(crate::shell::game_page(ctx.state, app));
    }
}

fn favorite_game(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, viewer: Option<SteamId>, id: SteamId, app: AppId, game: Option<&ShowcaseGame>) {
    let avail = ui.available_width();
    let title = game_name(ctx, id, app);
    if avail < COMPACT_STACK_W {
        game_header(ui, t, ctx, app, header_size_for_width(avail, 184.0));
        ui.add_space(6.0);
        ui.add(egui::Label::new(w::text(title, 20.0, t.text)).wrap());
    } else {
        ui.horizontal(|ui| {
            game_header(ui, t, ctx, app, vec2(184.0, 69.0));
            ui.add_space(8.0);
            ui.add(egui::Label::new(w::text(title, 22.0, t.text)).wrap());
        });
    }
    ui.add_space(10.0);
    let minutes = ctx.state.player_games.get(&id).and_then(|g| g.as_ref().ok()).and_then(|g| g.iter().find(|x| x.app_id == app)).map(|g| g.playtime_minutes);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = stat_spacing(avail, 40.0);
        if let Some(m) = minutes {
            stat(ui, t, &format!("{:.1}", m as f64 / 60.0), t!("Hours played"), t.text);
        }
        if let Some(g) = game.filter(|g| g.total > 0) {
            stat(ui, t, &g.unlocked.to_string(), t!("Achievements"), t.text);
        }
    });
    if let Some(g) = game.filter(|g| g.total > 0) {
        ui.add_space(10.0);
        game_progress_row(ui, t, ctx, g, achievement_location(viewer, id, app));
    }
}

/// "12 / 20 Achievements", rare count, progress bar and the rarest icons.
fn game_progress_row(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, g: &ShowcaseGame, target: Option<String>) {
    let avail = ui.available_width();
    let stacked = avail < PROGRESS_STACK_W;
    let paint_bar = |ui: &mut Ui| {
        let bar_w = progress_bar_width(ui.available_width(), stacked);
        ui.vertical(|ui| {
            ui.set_width(bar_w);
            ui.spacing_mut().item_spacing.y = 4.0;
            if stacked || bar_w < 260.0 {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10.0, 2.0);
                    ui.label(w::text(t!("{n} / {total} Achievements", n = g.unlocked, total = g.total), 13.0, t.text));
                    if g.rare > 0 {
                        ui.label(w::text(t!("{n} Rare", n = g.rare), 12.5, t.away));
                    }
                });
            } else {
                ui.allocate_ui_with_layout(vec2(bar_w, 18.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.label(w::text(t!("{n} / {total} Achievements", n = g.unlocked, total = g.total), 13.0, t.text));
                    if g.rare > 0 {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(w::text(t!("{n} Rare", n = g.rare), 12.5, t.away));
                        });
                    }
                });
            }
            w::progress(ui, t, g.unlocked as f32 / g.total.max(1) as f32, bar_w);
        });
    };
    let mut paint_icons = |ui: &mut Ui| {
        for (index, a) in g.recent.iter().take(5).enumerate() {
            ui.push_id((index, g.app_id, &a.name, target.is_some()), |ui| {
                if achievement_icon(ui, t, a, 36.0, target.is_some()) {
                    ctx.navigate("achievements", target.clone());
                }
            });
        }
        let more = g.unlocked.saturating_sub(g.recent.len().min(5) as u32);
        if more > 0 {
            let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
            ui.painter().rect_filled(r, t.corner_small(), t.raised);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, format!("+{more}"), w::font_semibold(12.5), t.text);
        }
    };
    if stacked {
        ui.horizontal_top(|ui| {
            ui.label(w::text(icons::TROPHY, 22.0, t.accent));
            paint_bar(ui);
        });
        if !g.recent.is_empty() || g.unlocked > 0 {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                paint_icons(ui);
            });
        }
    } else {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(w::text(icons::TROPHY, 22.0, t.accent));
            paint_bar(ui);
            ui.add_space(8.0);
            paint_icons(ui);
        });
    }
}

fn achievement_icon(ui: &mut Ui, t: &Theme, a: &ShowcaseAchievement, size: f32, linked: bool) -> bool {
    let sense = if linked { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(vec2(size, size), sense);
    if a.icon.is_empty() || !w::paint_cover(ui, r, &a.icon, CornerRadius::same(3)) {
        w::skeleton(ui, t, r, CornerRadius::same(3));
    }
    let tip = format!("{}\n{}\n{}", a.name, a.description, t!("{pct}% of players have this achievement", pct = format!("{:.1}", a.percent)));
    let resp = resp.on_hover_text(tip);
    linked && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn favorite_group(ui: &mut Ui, t: &Theme, g: &model::ShowcaseGroup) {
    ui.horizontal(|ui| {
        let (r, resp) = ui.allocate_exact_size(vec2(156.0, 156.0), Sense::click());
        match &g.avatar {
            Some(u) => w::image_or_skeleton(ui, t, r, u, t.corner_small()),
            None => w::placeholder(ui, t, r, "", t.corner_small()),
        }
        let open = resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
        ui.add_space(10.0);
        let mut open_name = false;
        ui.vertical(|ui| {
            open_name = ui.add(egui::Label::new(w::text(&g.name, 24.0, t.text)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            if !g.headline.is_empty() { ui.label(w::text(&g.headline, 13.0, t.text_dim)); }
            ui.add_space(if g.headline.is_empty() { 40.0 } else { 20.0 });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 26.0;
                stat(ui, t, &g.members.to_string(), t!("Members"), t.text);
                stat(ui, t, &g.in_game.to_string(), t!("In-Game"), t.in_game);
                stat(ui, t, &g.online.to_string(), t!("Online"), t.online);
                stat(ui, t, &g.in_chat.to_string(), t!("In Chat"), t.text);
            });
        });
        if (open || open_name) && !g.url.is_empty() {
            crate::links::open_http(&g.url);
        }
    });
}

fn guide_files(s: &Showcase) -> impl Iterator<Item = &model::ShowcaseFile> {
    s.slots.iter().filter_map(|slot| slot.file.as_ref()).filter(|f| f.id != 0)
}

fn exact_guide_enrichment(guides: &[model::PageGuide], file_id: u64) -> Option<&model::PageGuide> {
    if file_id == 0 {
        return None;
    }
    let mut matches = guides.iter().filter(|g| g.id == file_id);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// A guide is a compact card without an exact, unique HTML decoration.
fn guide_cards(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, s: &Showcase, guides: &[model::PageGuide]) {
    for f in guide_files(s) {
        let row = if let Some(g) = exact_guide_enrichment(guides, f.id) {
            enriched_guide(ui, t, g)
        } else {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(120.0, 90.0), Sense::hover());
                if let Some(url) = &f.image { w::image_or_skeleton(ui, t, rect, url, CornerRadius::ZERO); }
                ui.vertical(|ui| {
                    ui.label(w::text_semibold(&f.title, 14.0, t.text));
                    if let Some(name) = ctx.state.app_name(f.app_id) { ui.label(w::text(name, 13.0, t.text_dim)); }
                });
            }).response.interact(Sense::click())
        };
        if row.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            // Even enriched rows navigate to the selected server slot.
            ctx.navigate("workshop_item", Some(f.id.to_string()));
        }
    }
}

/// Screenshots, artwork, workshop items and guides: the first large, then a row.
fn files(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, s: &Showcase) {
    let list: Vec<&model::ShowcaseFile> = s.slots.iter().filter_map(|x| x.file.as_ref()).collect();
    let width = ui.available_width();
    let big = matches!(s.kind, kind::SCREENSHOTS | kind::ARTWORK | kind::SINGLE_ARTWORK);
    let mut open = None;
    if big {
        // Like Steam: the main picture at its own shape (animated GIFs play,
        // capped at 24 fps), the rest in a row below.
        if let Some(first) = list.first() {
            if let Some(url) = &first.image {
                // Full width at its own height, however tall, like Steam
                // (artwork comes in any shape).
                let resp = w::picture_fit_width(ui, t, url, width, 6000.0, 24.0);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    open = Some(first.id);
                }
            }
        }
        if list.len() > 1 {
            ui.add_space(6.0);
            let n = (list.len() - 1).min(4) as f32;
            let each = (width - 6.0 * (n - 1.0)) / n;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for f in list.iter().skip(1).take(4) {
                    if let Some(url) = &f.image {
                        if w::picture_fit_width(ui, t, url, each, each, 24.0).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            open = Some(f.id);
                        }
                    }
                }
            });
        }
        if let Some(file) = open {
            ctx.navigate("workshop_item", Some(file.to_string()));
        }
        return;
    }
    let mut tile = |ui: &mut Ui, f: &model::ShowcaseFile, size: egui::Vec2| {
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        match &f.image {
            Some(u) => w::image_or_skeleton(ui, t, r, u, t.corner_small()),
            None => w::placeholder(ui, t, r, &f.title, t.corner_small()),
        }
        let tip = if f.title.is_empty() { t!("Open").to_string() } else { f.title.clone() };
        if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            open = Some(f.id);
        }
    };
    let shown = &list[..list.len().min(4)];
    let grid = responsive_grid(width, shown.len(), 130.0, 8.0);
    let each = grid.cell_w;
    for (row_idx, chunk) in shown.chunks(grid.cols).enumerate() {
        let base_idx = row_idx * grid.cols;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for (col_idx, &f) in chunk.iter().enumerate() {
                ui.push_id(("showcase-file", base_idx + col_idx, f.id), |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(each);
                        tile(ui, f, vec2(each, (each * 9.0 / 16.0).round().max(1.0)));
                        ui.add(egui::Label::new(w::text(&f.title, 13.0, t.text)).truncate());
                    });
                });
            }
        });
    }
    if let Some(file) = open {
        ctx.navigate("workshop_item", Some(file.to_string()));
    }
}

fn matches_showcase_badge(slot: &model::ShowcaseSlot, url: &str) -> bool {
    (slot.app_id != 0 && super::card_set_of(url).is_some_and(|(app, _)| app == slot.app_id))
        || (slot.badge_id != 0 && super::edit::community_badge_id(url) == Some(slot.badge_id))
}

fn badge_collector(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, s: &Showcase) {
    let Some(Ok(b)) = ctx.state.badges.get(&id).cloned() else { return };
    // The badges the owner picked (by game or badge id), else the first ones.
    let picked: Vec<&model::Badge> = s
        .slots
        .iter()
        .filter_map(|x| {
            b.items.iter().find(|badge| matches_showcase_badge(x, &badge.url))
        })
        .collect();
    let shown: Vec<&model::Badge> = if picked.is_empty() { b.items.iter().take(6).collect() } else { picked };
    ui.horizontal(|ui| {
        stat(ui, t, &b.items.len().to_string(), t!("Badges Earned"), t.text);
        ui.add_space(20.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for badge in shown {
                if super::badge_icon(ui, t, badge, 64.0) {
                    super::open_badge(ctx, id, badge);
                }
            }
        });
    });
}

const COLLECTOR_GAP: f32 = 6.0;

fn collector_cards_layout(width: f32, count: usize) -> GridLayout {
    let mut grid = responsive_grid(width, count.min(4), 110.0, COLLECTOR_GAP);
    grid.cell_w = grid.cell_w.min(184.0);
    grid
}

fn draw_collector_cards(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, apps: &[AppId]) {
    let width = ui.available_width();
    if apps.is_empty() || width < 1.0 {
        return;
    }
    let grid = collector_cards_layout(width, apps.len());
    let size = header_size_for_width(grid.cell_w, 184.0);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = COLLECTOR_GAP;
        for row in apps.chunks(grid.cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = COLLECTOR_GAP;
                for &app in row {
                    game_header(ui, t, ctx, app, size);
                }
            });
        }
    });
}

fn game_collector(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, s: &Showcase) {
    let count = ctx.state.player_games.get(&id).and_then(|g| g.as_ref().ok()).map(|g| g.len());
    let apps: Vec<_> = s.slots.iter().map(|x| x.app_id).filter(|a| *a != 0).take(4).collect();
    match count {
        Some(n) if ui.available_width() >= COMPACT_STACK_W => {
            ui.horizontal_top(|ui| {
                stat(ui, t, &n.to_string(), t!("Games Owned"), t.text);
                ui.add_space(20.0);
                draw_collector_cards(ui, t, ctx, &apps);
            });
        }
        count => {
            if let Some(n) = count {
                stat(ui, t, &n.to_string(), t!("Games Owned"), t.text);
                if !apps.is_empty() {
                    ui.add_space(COLLECTOR_GAP);
                }
            }
            draw_collector_cards(ui, t, ctx, &apps);
        }
    }
}

fn review(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, s: &Showcase) {
    let Some(app) = s.slots.iter().map(|x| x.app_id).find(|a| *a != 0) else { return };
    let found = ctx.state.reviews.get(&(id, 1)).and_then(|r| r.as_ref().ok()).and_then(|r| r.items.iter().find(|x| x.app_id == app).cloned());
    let meta = |ui: &mut Ui, ctx: &mut Ctx| {
        ui.add(egui::Label::new(w::text_semibold(game_name(ctx, id, app), 16.0, t.text)).wrap());
        if let Some(r) = &found {
            let (icon, label, color) = if r.recommended { (icons::THUMBS_UP, t!("Recommended|review"), t.online) } else { (icons::THUMBS_DOWN, t!("Not Recommended"), t.danger) };
            ui.add(egui::Label::new(w::text(format!("{icon}  {label}"), 14.0, color)).wrap());
            if !r.hours.is_empty() {
                ui.add(egui::Label::new(w::text(&r.hours, 12.0, t.text_faint)).wrap());
            }
        }
    };
    let header = header_size_for_width(ui.available_width(), 184.0);
    if ui.available_width() < header.x + 128.0 {
        game_header(ui, t, ctx, app, header);
        ui.add_space(6.0);
        meta(ui, ctx);
    } else {
        ui.horizontal_top(|ui| {
            game_header(ui, t, ctx, app, header);
            ui.add_space(8.0);
            ui.vertical(|ui| meta(ui, ctx));
        });
    }
    if let Some(r) = found {
        ui.add_space(8.0);
        let text: String = r.text.chars().take(600).collect();
        let url = ui::steam_text::show(ui, t, &text, ui::steam_text::Mode::Markup, 13.5, t.text);
        follow(ctx, url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWER: SteamId = 76561198000000000;
    const SUBJECT: SteamId = 76561198000000001;
    const OTHER_SUBJECT: SteamId = 76561198000000002;
    const APP: AppId = 730;

    fn showcase_session() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: VIEWER, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: VIEWER, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        state
    }

    fn open_showcase_visit(profile: &mut Profile, subject: SteamId, access: super::super::ProfileContentAccess) {
        use extensions::Extension;
        let arg = subject.to_string();
        profile.on_navigate("profile", Some(&arg));
        profile.bind_surface(super::super::ProfileSurface {
            viewer: Some(VIEWER), epoch: 1, subject, access,
            remote_ready: true, steam_layout: true,
        });
    }

    struct ShowcaseFrames {
        gui: egui::Context,
        local: local::LocalState,
        theme: Theme,
        client: client::Client,
        _commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
        registry: extensions::Registry,
    }

    impl ShowcaseFrames {
        fn new() -> Self {
            let gui = egui::Context::default();
            ui::install_fonts(&gui);
            let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
            Self {
                gui,
                local: local::LocalState::default(),
                theme: Theme::default(),
                client: client::Client::from_sender(tx),
                _commands: commands,
                registry: extensions::Registry::default(),
            }
        }

        fn frame(&mut self, profile: &mut Profile, state: &client::State, subject: SteamId,
                 events: Vec<egui::Event>, side: f32) -> (Option<egui::Pos2>, Vec<extensions::Action>) {
            let mut actions = Vec::new();
            let mut ctx = Ctx::new(state, &self.local, &self.theme, 1.0, &self.client, &mut self.registry, &mut actions);
            let mut out = self.gui.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(520.0, 520.0))),
                events,
                ..Default::default()
            }, |ui| profile.showcases(ui, &self.theme, &mut ctx, subject));
            let hit = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(tile) if tile.rect.size() == vec2(side, side) =>
                    Some(tile.rect.center()),
                _ => None,
            });
            crate::test_textures::finish_frame(&self.gui, &mut out);
            (hit, actions)
        }

        fn press(&mut self, profile: &mut Profile, state: &client::State, subject: SteamId, side: f32) -> egui::Pos2 {
            let hit = self.frame(profile, state, subject, vec![], side).0.expect("a visible showcase card");
            self.frame(profile, state, subject, vec![egui::Event::PointerMoved(hit)], side);
            assert!(self.frame(profile, state, subject, vec![showcase_pointer(hit, true)], side).1.is_empty());
            hit
        }

        fn click(&mut self, profile: &mut Profile, state: &client::State, subject: SteamId, side: f32)
            -> Vec<extensions::Action>
        {
            let hit = self.press(profile, state, subject, side);
            self.frame(profile, state, subject, vec![showcase_pointer(hit, false)], side).1
        }
    }

    fn showcase_pointer(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    fn only_navigation(actions: &[extensions::Action]) -> (&str, &str) {
        match actions {
            [extensions::Action::Navigate { page, arg: Some(arg) }] => (page, arg),
            _ => panic!("expected exactly one in-app navigation"),
        }
    }

    #[test]
    fn m30h_showcase_achievement_click_preserves_profile_subject() {
        use super::super::ProfileContentAccess::{Open, Private};
        use crate::builtin::hub::View;

        let mut profile = Profile::default();
        let mut state = showcase_session();
        let mut frames = ShowcaseFrames::new();
        let achievement = ShowcaseAchievement { name: "Synthetic achievement".into(), ..Default::default() };
        let make = |kind, app_id| Showcase {
            kind,
            slots: vec![model::ShowcaseSlot { app_id, achievement: Some(achievement.clone()), ..Default::default() }],
            games: vec![ShowcaseGame { app_id, unlocked: 1, total: 2, recent: vec![achievement.clone()], ..Default::default() }],
            ..Default::default()
        };

        for (kind, side) in [(kind::RARE_ACHIEVEMENTS, 64.0), (kind::ACHIEVEMENTS, 64.0),
                            (kind::FAVORITE_GAME, 36.0), (kind::COMPLETIONIST, 36.0)] {
            state.showcases.insert(SUBJECT, Ok(vec![make(kind, APP)]));
            open_showcase_visit(&mut profile, SUBJECT, Open);
            let actions = frames.click(&mut profile, &state, SUBJECT, side);
            let (page, arg) = only_navigation(&actions);
            assert!(matches!(View::from_page(page, Some(arg)),
                Some(View::Achievements { app: APP, friend: Some(SUBJECT) })));
        }

        state.showcases.insert(VIEWER, Ok(vec![make(kind::ACHIEVEMENTS, APP)]));
        open_showcase_visit(&mut profile, VIEWER, Open);
        let actions = frames.click(&mut profile, &state, VIEWER, 64.0);
        let (page, arg) = only_navigation(&actions);
        assert!(matches!(View::from_page(page, Some(arg)),
            Some(View::Achievements { app: APP, friend: None })));

        state.showcases.insert(SUBJECT, Ok(vec![make(kind::ACHIEVEMENTS, 0)]));
        open_showcase_visit(&mut profile, SUBJECT, Open);
        assert!(frames.click(&mut profile, &state, SUBJECT, 64.0).is_empty());
        state.showcases.insert(SUBJECT, Ok(vec![make(kind::ACHIEVEMENTS, APP)]));
        open_showcase_visit(&mut profile, SUBJECT, Private);
        assert!(frames.click(&mut profile, &state, SUBJECT, 64.0).is_empty());

        open_showcase_visit(&mut profile, SUBJECT, Open);
        let hit = frames.press(&mut profile, &state, SUBJECT, 64.0);
        state.showcases.insert(OTHER_SUBJECT, Ok(vec![make(kind::ACHIEVEMENTS, APP)]));
        open_showcase_visit(&mut profile, OTHER_SUBJECT, Open);
        frames.frame(&mut profile, &state, OTHER_SUBJECT, vec![], 64.0);
        // Deliver the existing host's Back route to the same profile.
        open_showcase_visit(&mut profile, SUBJECT, Open);
        assert!(frames.frame(&mut profile, &state, SUBJECT, vec![showcase_pointer(hit, false)], 64.0).1.is_empty());

        let actions = frames.click(&mut profile, &state, SUBJECT, 64.0);
        let (page, arg) = only_navigation(&actions);
        assert!(matches!(View::from_page(page, Some(arg)),
            Some(View::Achievements { app: APP, friend: Some(SUBJECT) })));

        profile.surface = None;
        assert!(frames.click(&mut profile, &state, SUBJECT, 64.0).is_empty());
    }

    #[test]
    fn m30h_showcase_item_click_keeps_exact_inventory_location() {
        use super::super::ProfileContentAccess::Open;
        use crate::builtin::inventory::inventory_location;

        let mut profile = Profile::default();
        let mut state = showcase_session();
        let mut frames = ShowcaseFrames::new();
        let slot = |context_id, asset_id| Showcase {
            kind: kind::ITEMS,
            slots: vec![model::ShowcaseSlot { app_id: APP, context_id, asset_id, ..Default::default() }],
            ..Default::default()
        };
        let item = |context_id, asset_id| model::InventoryItem {
            name: "Identical synthetic name".into(),
            kind: format!("Synthetic detail for context {context_id}"),
            context_id, asset_id, ..Default::default()
        };
        let inventory = |cx, items, total, error| model::Inventory {
            steam_id: SUBJECT, app_id: APP, context_id: cx, items, total, error,
        };
        state.inventories.insert((SUBJECT, APP, 2), inventory(2, vec![item(2, 11)], 1, None));
        state.inventories.insert((SUBJECT, APP, 4), inventory(4, vec![item(4, 42)], 1, None));
        state.showcases.insert(SUBJECT, Ok(vec![slot(4, 42)]));
        open_showcase_visit(&mut profile, SUBJECT, Open);
        let actions = frames.click(&mut profile, &state, SUBJECT, 84.0);
        let (page, arg) = only_navigation(&actions);
        assert_eq!(page, "inventory");
        assert_eq!(inventory_location(Some(arg)), (Some(SUBJECT), Some(APP), Some(4), Some(42)));

        // Exercise the existing destination with the emitted action, after a
        // previous location for this same app selected the other context.
        use extensions::Extension;
        let mut destination = crate::builtin::inventory::Inventory::default();
        destination.on_navigate("inventory", Some(&format!("{SUBJECT}/{APP}/@2/11")));
        destination.on_navigate(page, Some(arg));
        state.inventory_apps.insert(SUBJECT, Ok(Vec::new()));
        let mut ignored = Vec::new();
        let mut ctx = Ctx::new(&state, &frames.local, &frames.theme, 1.0, &frames.client, &mut frames.registry, &mut ignored);
        let mut out = frames.gui.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 560.0))),
            ..Default::default()
        }, |ui| destination.page(page, ui, &mut ctx));
        crate::test_textures::finish_frame(&frames.gui, &mut out);
        let details = |suffix: &str| out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(text) if text.galley.text() == suffix));
        assert!(details("Synthetic detail for context 4"));
        assert!(!details("Synthetic detail for context 2"));

        let hit = frames.press(&mut profile, &state, SUBJECT, 84.0);
        state.showcases.insert(SUBJECT, Ok(vec![slot(2, 11)]));
        assert!(frames.frame(&mut profile, &state, SUBJECT, vec![showcase_pointer(hit, false)], 84.0).1.is_empty(),
            "an inventory receipt cannot move the click to a different card");
        let actions = frames.click(&mut profile, &state, SUBJECT, 84.0);
        let (_, arg) = only_navigation(&actions);
        assert_eq!(inventory_location(Some(arg)), (Some(SUBJECT), Some(APP), Some(2), Some(11)));

        state.showcases.insert(SUBJECT, Ok(vec![slot(4, 42)]));
        // Incomplete or erroneous reads cannot infer a same-named substitute,
        // nor trust a retained asset row inside a failed receipt.
        for unread in [
            inventory(4, vec![item(4, 99), item(2, 42)], 3, None),
            inventory(4, vec![item(4, 42)], 1, Some("private".into())),
            inventory(2, vec![item(4, 42)], 1, None),
        ] {
            state.inventories.insert((SUBJECT, APP, 4), unread);
            assert!(frames.click(&mut profile, &state, SUBJECT, 84.0).is_empty());
        }
        open_showcase_visit(&mut profile, SUBJECT, Open);
        state.inventories.insert((SUBJECT, APP, 4), inventory(4, vec![item(4, 42)], 1, None));
        let actions = frames.click(&mut profile, &state, SUBJECT, 84.0);
        let (_, arg) = only_navigation(&actions);
        assert_eq!(inventory_location(Some(arg)), (Some(SUBJECT), Some(APP), Some(4), Some(42)));
    }

    #[test]
    fn showcase_pending_survives_page_result_and_retries_only_after_its_own_error() {
        use extensions::Extension;

        const VIEWER: SteamId = 76561198000000000;
        const TARGET: SteamId = 76561198000000001;
        let mut profile = Profile::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: VIEWER, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: VIEWER, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let egui = egui::Context::default();
        ui::install_fonts(&egui);

        let mut frame = |profile: &mut Profile, state: &client::State, event: Option<&client::Event>, retry: bool| {
            let mut ctx = Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            if let Some(event) = event {
                profile.on_event(event, &mut ctx);
            }
            let mut output = egui.run_ui(egui::RawInput::default(), |ui| {
                profile.showcases(ui, &theme, &mut ctx, TARGET);
            });
            crate::test_textures::finish_frame(&egui, &mut output);
            if retry {
                profile.request_showcases(&ctx, TARGET, true);
            }
        };
        let read = |profile: &Profile, state: &client::State| {
            match showcase_readout(state.showcases.get(&TARGET), profile.showcase_requested.contains(&TARGET),
                super::super::profile_session_live(state))
            {
                ShowcaseReadout::Hidden => "hidden",
                ShowcaseReadout::Pending => "pending",
                ShowcaseReadout::Failed { can_retry: true } => "retryable",
                ShowcaseReadout::Failed { can_retry: false } => "blocked",
                ShowcaseReadout::Ready(_) => "ready",
            }
        };

        frame(&mut profile, &state, None, false);
        assert!(matches!(rx.try_recv(), Ok(Command::LoadShowcases { steam_id: TARGET, .. })));
        let page = client::Event::ProfilePage { steam_id: TARGET, result: Ok(model::ProfilePage::default()) };
        state.apply(&page);
        frame(&mut profile, &state, Some(&page), false);
        assert_eq!(read(&profile, &state), "pending");
        assert!(rx.try_recv().is_err());

        let failed = client::Event::Showcases { steam_id: TARGET, result: Err("request timed out".into()) };
        state.apply(&failed);
        frame(&mut profile, &state, Some(&failed), false);
        assert_eq!(read(&profile, &state), "retryable");
        assert!(rx.try_recv().is_err(), "a render must not auto-retry");
        frame(&mut profile, &state, None, true);
        assert!(matches!(rx.try_recv(), Ok(Command::LoadShowcases { steam_id: TARGET, .. })));
        assert_eq!(read(&profile, &state), "pending");
        frame(&mut profile, &state, None, true);
        assert!(rx.try_recv().is_err(), "only one outstanding read for this profile");

        let private = client::Event::Showcases { steam_id: TARGET, result: Err("private".into()) };
        state.apply(&private);
        frame(&mut profile, &state, Some(&private), true);
        assert_eq!(read(&profile, &state), "blocked");
        assert!(rx.try_recv().is_err());
        assert!(!can_retry_showcases("Access denied (saved login may have been revoked)"));

        state.apply(&failed);
        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        frame(&mut profile, &state, Some(&offline), true);
        assert_ne!(read(&profile, &state), "pending");
        assert!(rx.try_recv().is_err());

        let ready = client::Event::Showcases { steam_id: TARGET, result: Ok(Vec::new()) };
        state.apply(&ready);
        frame(&mut profile, &state, Some(&ready), true);
        assert_eq!(read(&profile, &state), "ready");
        assert!(rx.try_recv().is_err(), "empty success is not another failure");
    }

    #[test]
    fn w53_profile_guide_html_requires_exact_current_slot_file() {
        let slot = |id, title: &str| model::ShowcaseSlot {
            file: Some(model::ShowcaseFile { id, title: title.into(), ..Default::default() }),
            ..Default::default()
        };
        let guide = |id, title: &str| model::PageGuide { id, title: title.into(), ..Default::default() };
        let showcase = Showcase {
            kind: kind::GUIDES,
            slots: vec![model::ShowcaseSlot::default(), slot(10, "Server ten")],
            ..Default::default()
        };
        let empty = Showcase { kind: kind::GUIDES, slots: vec![slot(0, "Zero file")], ..Default::default() };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let state = client::State::default();
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();

        for (s, guides, painted, target) in [
            (&showcase, vec![guide(20, "Stale twenty")], Some("Server ten"), true),
            (&showcase, vec![guide(20, "Stale twenty"), guide(10, "Exact ten")], Some("Exact ten"), true),
            (&showcase, vec![guide(10, "Exact ten"), guide(10, "Duplicate ten")], Some("Server ten"), true),
            (&empty, vec![guide(10, "Exact ten"), guide(0, "Zero HTML")], None, false),
        ] {
            let egui = egui::Context::default();
            ui::install_fonts(&egui);
            let mut draw = |events: Vec<egui::Event>| {
                let mut actions = Vec::new();
                let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                let mut hit = pos2(0.0, 0.0);
                let mut output = egui.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 320.0))),
                    events,
                    ..Default::default()
                }, |ui| {
                    hit = ui.next_widget_position() + vec2(12.0, 12.0);
                    guide_cards(ui, &theme, &mut ctx, s, &guides);
                });
                crate::test_textures::finish_frame(&egui, &mut output);
                let labels: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                }).filter(|s| !s.is_empty()).collect();
                (hit, labels, actions)
            };
            let (hit, labels, actions) = draw(vec![]);
            assert_eq!(labels.iter().map(String::as_str).collect::<Vec<_>>(), painted.into_iter().collect::<Vec<_>>());
            assert!(actions.is_empty());
            let pointer = |pressed| egui::Event::PointerButton {
                pos: hit, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            draw(vec![egui::Event::PointerMoved(hit)]);
            assert!(draw(vec![pointer(true)]).2.is_empty());
            let actions = draw(vec![pointer(false)]).2;
            if target {
                assert!(matches!(&actions[..], [extensions::Action::Navigate { page, arg: Some(file) }]
                    if page == "workshop_item" && file == "10"));
            } else {
                assert!(actions.is_empty());
            }
        }
    }

    #[test]
    fn w53_themed_showcase_title_respects_panel_width() {
        let theme = Theme::default();
        let steam_theme = super::super::themes::get("Default").expect("built-in default theme");
        let long = "标题、École-WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
        for zoom in [1.0, 1.5] {
            let egui = egui::Context::default();
            ui::install_fonts(&egui);
            egui.set_zoom_factor(zoom);
            egui.data_mut(|data| data.insert_temp(super::super::profile_style_id(),
                super::super::ProfileStyle::Steam(Some(steam_theme))));
            for width in [1.0, 72.0, 210.0] {
                let mut baseline = None;
                for title in ["A", long] {
                    let mut geometry = None;
                    let mut output = egui.run_ui(egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0))),
                        ..Default::default()
                    }, |ui| {
                        let rect = Rect::from_min_size(pos2(30.0, 28.0), vec2(width, 145.0));
                        let mut header = ui.new_child(egui::UiBuilder::new().id_salt("bounded-title").max_rect(rect)
                            .layout(Layout::top_down(Align::Min)));
                        super::super::showcase_section_title(&mut header, &theme, title);
                        let next = header.next_widget_position();
                        let mut adjacent = ui.new_child(egui::UiBuilder::new().id_salt("next-panel")
                            .max_rect(rect.translate(vec2(width + 42.0, 0.0))).layout(Layout::top_down(Align::Min)));
                        let response = adjacent.button("Adjacent");
                        geometry = Some((rect, next, response.rect, response.id));
                    });
                    crate::test_textures::finish_frame(&egui, &mut output);
                    let actual = geometry.expect("drawn");
                    if let Some(baseline) = baseline {
                        assert_eq!(actual, baseline, "title must not change body or adjacent control");
                    } else {
                        baseline = Some(actual);
                    }
                    let title_shapes: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == title => Some((shape, text)),
                        _ => None,
                    }).collect();
                    if width >= 72.0 {
                        assert_eq!(title_shapes.len(), 1, "paint title at {width}pt");
                    }
                    for (shape, text) in title_shapes {
                        assert!(shape.clip_rect.left() >= actual.0.left() && shape.clip_rect.right() <= actual.0.right());
                        if width >= 72.0 { assert_eq!(text.galley.elided, title == long); }
                        assert!(text.galley.rows.len() <= 1);
                    }
                }
            }
        }
    }

    #[test]
    fn collector_badge_requires_exact_ids_and_accepts_query_links() {
        let badge = model::ShowcaseSlot { badge_id: 24, ..Default::default() };
        assert!(matches_showcase_badge(&badge, "https://steamcommunity.com/id/fixture/badges/24/?lang=english"));
        assert!(matches_showcase_badge(&badge, "https://steamcommunity.com/id/fixture/badges/24?lang=english"));
        assert!(!matches_showcase_badge(&badge, "https://steamcommunity.com/id/fixture/badges/240/?lang=english"));
        let game = model::ShowcaseSlot { app_id: 57, ..Default::default() };
        assert!(matches_showcase_badge(&game, "https://steamcommunity.com/id/fixture/gamecards/57/?border=1"));
        assert!(!matches_showcase_badge(&game, "https://steamcommunity.com/id/fixture/gamecards/570/"));
    }

    #[test]
    fn collector_cards_fit_a_narrow_column_or_remaining_desktop_row() {
        for width in [1.0_f32, 92.0, 104.75, 164.0, 225.9, 226.0, 319.5, 464.0, 780.0] {
            let grid = collector_cards_layout(width, 4);
            let total = grid.cell_w * grid.cols as f32 + COLLECTOR_GAP * (grid.cols - 1) as f32;
            assert!(grid.cell_w >= 1.0 && grid.cell_w <= 184.0 && total <= width);
            assert_eq!(header_size_for_width(grid.cell_w, 184.0).x, grid.cell_w);
        }
        assert_eq!(collector_cards_layout(164.0, 4), GridLayout { cols: 1, cell_w: 164.0 });
        assert_eq!(collector_cards_layout(226.0, 4), GridLayout { cols: 2, cell_w: 110.0 });
        assert_eq!(collector_cards_layout(780.0, 4), GridLayout { cols: 4, cell_w: 184.0 });
    }

    #[test]
    fn compact_showcase_grids_fit_the_profile_column_and_keep_desktop_columns() {
        for (slots, min_width, gap) in [(2, 220.0, 8.0), (4, 110.0, 6.0), (4, 130.0, 8.0)] {
            for avail in [164.0_f32, 180.0, 240.0, 319.5, 360.0, 447.5, 448.0, 560.0, 680.0] {
                let grid = responsive_grid(avail, slots, min_width, gap);
                assert!((1..=slots).contains(&grid.cols));
                let total = grid.cell_w * grid.cols as f32 + gap * (grid.cols - 1) as f32;
                assert!(grid.cell_w >= 1.0 && total <= avail);
                if grid.cols > 1 {
                    assert!(grid.cell_w >= min_width);
                }
                if avail >= 560.0 {
                    assert_eq!(grid.cols, slots);
                }
            }
        }
        assert_eq!(responsive_grid(447.5, 2, 220.0, 8.0).cols, 1);
        assert_eq!(responsive_grid(448.0, 2, 220.0, 8.0).cols, 2);
        assert_eq!(responsive_grid(680.0, 2, 220.0, 8.0).cell_w, 336.0);
        assert_eq!(responsive_grid(320.0, 1, 130.0, 8.0).cell_w, 320.0);
        assert_eq!(responsive_grid(0.0, 0, 130.0, 8.0).cols, 1);
    }

    #[test]
    fn compact_achievement_bar_reserves_space_for_the_actual_icon_row() {
        for panel in [164.0_f32, 180.0, 240.0, 360.0, 519.5, 520.0, 560.0, 680.0] {
            let left = panel - 32.0;
            let stacked = panel < PROGRESS_STACK_W;
            let bar = progress_bar_width(left, stacked);
            let icons = if stacked { 0.0 } else { 6.0 * 36.0 + 5.0 * 6.0 + 20.0 };
            assert!(bar > 0.0 && bar <= 340.0 && bar + icons <= left);
            assert!(header_size_for_width(panel, 184.0).x <= panel);
        }
        assert_eq!(progress_bar_width(648.0, false), 340.0);
        assert_eq!(stat_spacing(680.0, 48.0).x, 48.0);
        assert_eq!(stat_spacing(240.0, 48.0).x, 20.0);
    }
}
