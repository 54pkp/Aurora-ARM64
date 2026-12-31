//! A profile's badges, reviews, groups and card collections, each as its own
//! list (like the games list), from the profile's pages on steamcommunity.com.

use super::{BadgeReturnPhase, Profile, ProfileBadgeReturn, Section, badge_icon, card_set_of, level_badge, open_badge, panel, profile_badge_read};
use std::collections::HashMap;
use client::Command;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::SteamId;
use ui::{Theme, icons, widgets as w};

/// Reviews per page on Steam.
const REVIEWS_PER_PAGE: u32 = 10;
/// Inner width below which a 184×69 capsule header stacks above its metadata
/// so titles, verdicts, and controls stay visible and reachable.
const COMPACT_HEADER_WIDTH: f32 = 520.0;
/// Row width below which a badge row compacts "Card collection" to a chevron
/// so long CJK or unspaced badge titles stay readable.
const COMPACT_BADGE_ROW_WIDTH: f32 = 460.0;
const CAPSULE_WIDTH: f32 = 184.0;
const CAPSULE_HEIGHT: f32 = 69.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct CapsuleHeaderLayout {
    stacked: bool,
    capsule: egui::Vec2,
    meta_width: f32,
}

fn capsule_header_layout(inner_width: f32, item_spacing_x: f32) -> CapsuleHeaderLayout {
    let inner_width = inner_width.max(1.0);
    let stacked = inner_width < COMPACT_HEADER_WIDTH;
    let capsule_w = CAPSULE_WIDTH.min(inner_width);
    let capsule_h = (capsule_w * (CAPSULE_HEIGHT / CAPSULE_WIDTH)).max(1.0);
    let meta_width = if stacked {
        inner_width
    } else {
        (inner_width - capsule_w - 8.0 - 2.0 * item_spacing_x.max(0.0)).max(1.0)
    };
    CapsuleHeaderLayout {
        stacked,
        capsule: vec2(capsule_w, capsule_h),
        meta_width,
    }
}

fn badge_row_shows_cards_label(row_width: f32, has_cards: bool) -> bool {
    has_cards && row_width >= COMPACT_BADGE_ROW_WIDTH
}

fn row_text_rect(row: Rect, left_inset: f32, right_limit: f32, top_pad: f32, bottom_pad: f32) -> Rect {
    let left = (row.left() + left_inset).min(row.right());
    let right = right_limit.min(row.right()).max(left);
    let top = (row.top() + top_pad).min(row.bottom());
    let bottom = (row.bottom() - bottom_pad).max(top);
    Rect::from_min_max(pos2(left, top), pos2(right, bottom))
}

fn paint_truncated_lines(ui: &mut Ui, rect: Rect, spacing_y: f32, lines: &[(&str, egui::FontId, Color32)]) {
    if rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }
    let mut text_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    text_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    text_ui.spacing_mut().item_spacing.y = spacing_y;
    for (text, font, color) in lines {
        if !text.is_empty() {
            text_ui.add(
                egui::Label::new(egui::RichText::new(*text).font(font.clone()).color(*color))
                    .truncate()
                    .selectable(false),
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReviewPagination {
    page: u32,
    pages: u32,
    show_bar: bool,
    can_prev: bool,
    can_next: bool,
    prev_page: u32,
    next_page: u32,
}

fn review_pagination(page: u32, total: u32) -> ReviewPagination {
    let page = page.max(1);
    let pages = total.div_ceil(REVIEWS_PER_PAGE).max(1);
    let can_prev = page > 1;
    let can_next = page < pages;
    let prev_page = if page > pages { pages } else { page.saturating_sub(1).max(1) };
    let next_page = page.saturating_add(1).min(pages);
    ReviewPagination {
        page,
        pages,
        show_bar: pages > 1 || page > 1,
        can_prev,
        can_next,
        prev_page,
        next_page,
    }
}

/// Propagate a private/failed profile page into common-groups state rather
/// than collapsing `Err(...)` into `None` (which would spin on skeletons).
fn resolve_common_groups<T, E: ToString>(
    page: Option<Result<Option<Result<T, String>>, E>>,
) -> Option<Result<T, String>> {
    match page {
        None => None,
        Some(Err(e)) => Some(Err(e.to_string())),
        Some(Ok(common_groups)) => common_groups,
    }
}

/// Index card-route identity once per current list. A duplicate route isn't a
/// safe opener, even if its two rows have different display text or URLs.
fn badge_card_counts(badges: &[model::Badge]) -> HashMap<(model::AppId, bool), usize> {
    let mut counts = HashMap::new();
    for badge in badges {
        if let Some(cards) = card_set_of(&badge.url).filter(|(app, _)| *app != 0) {
            *counts.entry(cards).or_insert(0) += 1;
        }
    }
    counts
}

impl Profile {
    /// Badges, reviews or groups, with a way back to the profile.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn list_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, name: &str, mine: bool, section: Section) {
        let back = ui.horizontal(|ui| {
            // A card collection is reached from the badges.
            let (label, to) = if section == Section::Cards { (t!("Back to badges"), format!("{id}/{}", Section::Badges.slug())) } else { (t!("Back to profile"), id.to_string()) };
            let back = w::button(ui, t, Some(icons::ARROW_LEFT), label, w::Kind::Ghost, w::Size::Sm);
            if back.clicked() {
                if section == Section::Badges {
                    self.badge_return = None;
                    self.badge_return_fallback = false;
                }
                ctx.navigate("profile", Some(to));
            }
            back
        }).inner;
        ui.add_space(8.0);
        panel(ui, t, |ui| {
            ui.push_id((id, section.slug()), |ui| match section {
                Section::Badges => self.badges_list(ui, t, ctx, id, name, mine),
                Section::Reviews => self.reviews_list(ui, t, ctx, id, name, mine),
                Section::Groups | Section::CommonGroups => {
                    self.groups_list(ui, t, ctx, id, name, mine, section == Section::CommonGroups)
                }
                Section::Cards => self.card_set(ui, t, ctx, id),
                Section::Profile | Section::Games | Section::Edit => {}
            });
        });
        if section == Section::Badges && ctx.state.badges.get(&id).is_some()
            && std::mem::take(&mut self.badge_return_fallback)
            && back.enabled()
        {
            back.request_focus();
            ui.scroll_to_rect_animation(back.rect, Some(Align::Min), egui::style::ScrollAnimation::none());
        }
    }

    fn badges_list(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, name: &str, mine: bool) {
        self.request_social(ctx, id);
        let title = if mine { t!("Your badges").to_string() } else { t!("{name}'s badges", name = name) };
        ui.add(egui::Label::new(w::text_bold(title, 24.0, t.text)).wrap());
        let scope = profile_badge_read(ctx.state, id);
        if self.badge_return.as_ref().is_some_and(|saved|
            Some(saved.scope) != scope || saved.generation != self.surface_generation)
        {
            self.retire_badge_return();
        }
        let b = match ctx.state.badges.get(&id).cloned() {
            None => return skeleton_rows(ui, t, 70.0),
            Some(Err(e)) => {
                self.retire_badge_return();
                let key = scope;
                if failed_collection_read(ui, t, &e, t!("These badges are hidden"),
                    t!("Couldn't load badges"), key.map(|key| self.badges_requested.contains(&key)))
                {
                    self.request_badges(ctx, id, true);
                }
                return;
            }
            Some(Ok(b)) => b,
        };
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            level_badge(ui, t, b.level);
            ui.vertical(|ui| {
                ui.set_width(ui.available_width().max(1.0));
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(egui::Label::new(w::text_bold(t!("Level {n}", n = b.level), 16.0, t.text)).wrap());
                let sub = [b.xp.as_str(), b.next.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                ui.add(egui::Label::new(w::text(sub, 12.5, t.text_dim)).wrap());
            });
        });
        if !b.next.is_empty() {
            ui.add_space(4.0);
            let width = ui.available_width().min(420.0);
            w::progress(ui, t, b.progress, width);
        }
        ui.add_space(12.0);
        ui.label(w::text(t!("{n} badges", n = b.items.len()), 13.5, t.text_dim));
        ui.add_space(6.0);
        if b.items.is_empty() {
            ui.label(w::text(t!("No badges yet."), 13.5, t.text_faint));
        }
        let counts = badge_card_counts(&b.items);
        let mut return_row = None;
        for badge in &b.items {
            let collection = card_set_of(&badge.url);
            let unique = collection.filter(|cards| counts.get(cards) == Some(&1));
            let (auto_id, r) = ui.allocate_space(vec2(ui.available_width(), 72.0));
            let row_id = unique.map(|cards| ui.make_persistent_id(("profile-card-badge", cards, &badge.url)))
                .unwrap_or(auto_id);
            let resp = ui.interact(r, row_id, Sense::click());
            if self.badge_return.as_ref().is_some_and(|saved|
                matches!(saved.phase, BadgeReturnPhase::Returning { .. })
                    && unique == Some(saved.cards) && badge.url == saved.url)
            {
                return_row = Some(resp.clone());
            }
            let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
            ui.painter().rect_filled(r, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface_hover, hover));
            let mut icon_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(r.min + vec2(6.0, 6.0), vec2(60.0, 60.0))));
            let icon_clicked = badge_icon(&mut icon_ui, t, badge, 60.0);
            let cards = collection.is_some();
            let trailing_left = if cards {
                let trailing = if badge_row_shows_cards_label(r.width(), cards) {
                    format!("{}  {}", t!("Card collection"), icons::CARET_RIGHT)
                } else {
                    icons::CARET_RIGHT.to_string()
                };
                let tag_rect = ui.painter().with_clip_rect(r).text(
                    pos2(r.right() - 12.0, r.center().y),
                    Align2::RIGHT_CENTER,
                    trailing,
                    w::font_medium(12.5),
                    t.text_dim,
                );
                tag_rect.left() - 10.0
            } else {
                r.right() - 12.0
            };
            let text_rect = row_text_rect(r, 80.0, trailing_left, 10.0, 6.0);
            paint_truncated_lines(
                ui,
                text_rect,
                2.0,
                &[
                    (&badge.title, w::font_semibold(14.0), t.text),
                    (&badge.detail, w::font(12.5), t.accent),
                    (&badge.unlocked, w::font(11.5), t.text_faint),
                ],
            );
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let resp = if cards || badge.url.is_empty() { resp } else { resp.on_hover_text(t!("Opens in your browser")) };
            if resp.clicked() || icon_clicked {
                self.open_badge_from_list(ctx, id, badge, unique);
            }
        }
        self.restore_badge_row(ui, return_row);
    }

    fn open_badge_from_list(
        &mut self, ctx: &mut Ctx, subject: SteamId, badge: &model::Badge,
        unique: Option<(model::AppId, bool)>,
    ) {
        self.badge_return = profile_badge_read(ctx.state, subject).zip(unique)
            .map(|(scope, cards)| ProfileBadgeReturn {
                generation: self.surface_generation, scope, cards, url: badge.url.clone(),
                phase: BadgeReturnPhase::Opening,
            });
        self.badge_return_fallback = false;
        open_badge(ctx, subject, badge);
    }

    fn restore_badge_row(&mut self, ui: &Ui, return_row: Option<egui::Response>) {
        if let Some(saved) = self.badge_return.as_mut()
            && let BadgeReturnPhase::Returning { scroll_frames } = &mut saved.phase
        {
            match return_row.filter(|row| row.enabled() && row.rect.is_positive()
                && ui.is_visible() && ui.ctx().memory(|memory| memory.allows_interaction(row.layer_id)))
            {
                Some(row) if row.interact_rect.is_positive() => {
                    row.request_focus();
                    self.badge_return = None;
                }
                Some(row) if *scroll_frames == 0 => {
                    // A retained row may be below the fold after reordering.
                    // Scroll first; only a rendered, reachable row can own focus.
                    *scroll_frames = 1;
                    ui.scroll_to_rect_animation(row.rect, Some(Align::Center), egui::style::ScrollAnimation::none());
                    ui.ctx().request_repaint();
                }
                Some(_) if *scroll_frames == 1 => {
                    // ScrollArea can apply the target after laying out its
                    // next child. Allow one settling frame, not a new scroll.
                    *scroll_frames = 2;
                    ui.ctx().request_repaint();
                }
                _ => self.retire_badge_return(),
            }
        }
    }

    /// A game's trading cards on this profile, like Steam's badge page:
    /// the badge so far, then every card, the missing ones dimmed.
    fn card_set(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId) {
        let (app, foil) = self.cards;
        let Some(key) = super::profile_card_read(ctx.state, id, app, foil) else {
            ui.label(w::text(t!("This page needs a connection to Steam."), 13.5, t.text_dim));
            return;
        };
        self.request_card_collection(ctx, key, false);
        let set = match ctx.state.card_sets.get(&(id, app, foil)).cloned() {
            None => {
                ui.add(egui::Label::new(w::text_bold(t!("Card collection"), 24.0, t.text)).wrap());
                return skeleton_rows(ui, t, 80.0);
            }
            Some(Err(e)) => {
                if e == "private" { self.retire_badge_return(); }
                if failed_collection_read(ui, t, &e, t!("This card collection is hidden"),
                    t!("Couldn't load this card collection"), Some(self.cards_requested.contains(&key)))
                {
                    self.request_card_collection(ctx, key, true);
                }
                return;
            }
            Some(Ok(s)) => s,
        };
        ui.push_id((app, foil), |ui| {
            let header_layout = capsule_header_layout(ui.available_width(), ui.spacing().item_spacing.x);
            if header_layout.stacked {
                card_set_capsule(ui, t, ctx, app, header_layout.capsule);
                ui.add_space(6.0);
                card_set_meta(ui, t, ctx, id, app, foil, &set.title, &set.playtime, &set.drops, header_layout.meta_width);
            } else {
                ui.horizontal_top(|ui| {
                    card_set_capsule(ui, t, ctx, app, header_layout.capsule);
                    ui.add_space(8.0);
                    card_set_meta(ui, t, ctx, id, app, foil, &set.title, &set.playtime, &set.drops, header_layout.meta_width);
                });
            }
            ui.add_space(12.0);
            if let Some(b) = &set.badge {
                ui.horizontal_top(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                    match &b.icon {
                        Some(u) => {
                            if !w::paint_contain(ui, r, u, Align2::CENTER_CENTER) {
                                w::skeleton(ui, t, r, CornerRadius::same(6));
                            }
                        }
                        None => w::placeholder(ui, t, r, "", CornerRadius::same(6)),
                    }
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width().max(1.0));
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(egui::Label::new(w::text_bold(&b.name, 15.0, t.text)).wrap());
                        ui.add(egui::Label::new(w::text(&b.level, 13.0, t.accent)).wrap());
                        ui.add(egui::Label::new(w::text(&b.unlocked, 12.0, t.text_faint)).wrap());
                    });
                });
            } else {
                ui.label(w::text(t!("No badge crafted yet."), 13.5, t.text_faint));
            }
            let have = set.cards.iter().filter(|c| c.count > 0).count();
            let total = set.cards.len();
            ui.add_space(12.0);
            ui.add(egui::Label::new(w::text_bold(t!("Collected {n} of {total} cards", n = have, total = total), 15.0, t.text)).wrap());
            ui.add_space(4.0);
            let width = ui.available_width().min(420.0);
            w::progress(ui, t, have as f32 / total.max(1) as f32, width);
            if have == total && total > 0 {
                ui.add(egui::Label::new(w::text(t!("Every card is collected: the next badge level can be crafted on Steam."), 12.5, t.online)).wrap());
            }
            ui.add_space(14.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
                for c in &set.cards {
                    card_tile(ui, t, c);
                }
            });
        });
    }

    fn reviews_list(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, name: &str, mine: bool) {
        self.review_retry_painted = true;
        // Profile::on_navigate resets the page when opening a different profile.
        let page = self.review_page.max(1);
        let title = if mine { t!("Your reviews").to_string() } else { t!("{name}'s reviews", name = name) };
        ui.add(egui::Label::new(w::text_bold(title, 24.0, t.text)).wrap());
        if !super::profile_session_live(ctx.state) {
            if self.review_retry.is_some_and(|retry| !retry.interrupted) { self.interrupt_review_retry(); }
            ui.add_space(10.0);
            ui.add(egui::Label::new(w::text(t!("This page needs a connection to Steam."), 13.5, t.text_dim)).wrap());
            return;
        }
        let scope = (ctx.state.steam_id, ctx.state.launch_epoch, id, page);
        let key = (id, Section::Reviews, page);
        if self.review_retry_for(scope).is_some_and(|retry| !retry.interrupted)
            && self.review_retry_ticket.as_ref().is_none_or(|(_, request)| !ctx.state.profile_review_request_current(request))
        {
            // Even a missed link notification cannot revive a retired token.
            self.interrupt_review_retry();
        }
        let retry = self.review_retry_for(scope);
        let retry_id = ("profile-review-retry", scope, self.review_retry_input_epoch);
        let result = if let Some(retry) = retry {
            if retry.interrupted {
                // The old result/cache cannot revive an interrupted explicit retry.
                ui.add_space(10.0);
                ui.add(egui::Label::new(w::text(t!("Unavailable"), 13.5, t.text_dim)).wrap());
                if ui.push_id(retry_id, |ui| {
                    w::button(ui, t, None, t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked()
                }).inner {
                    self.start_review_retry(ctx, scope);
                }
                return;
            }
            // Keep the scoped ticket for both pending and terminal display.
            // Legacy sidebar or old same-page results cannot satisfy it.
            let Some(result) = self.review_retry_ticket.as_ref().and_then(|(_, request)|
                ctx.state.scoped_profile_review_for(request)).cloned() else {
                return skeleton_rows(ui, t, 120.0);
            };
            self.lists_requested.remove(&key);
            Some(result)
        } else {
            if !ctx.state.reviews.contains_key(&(id, page)) && self.lists_requested.insert(key) {
                ctx.send(Command::LoadReviews { steam_id: id, page });
            }
            ctx.state.reviews.get(&(id, page)).cloned()
        };
        let reviews = match result {
            None => return skeleton_rows(ui, t, 120.0),
            Some(Err(e)) => {
                hidden(ui, t, &e, t!("These reviews are hidden"));
                if !self.lists_requested.contains(&key)
                    && ui.push_id(retry_id, |ui| {
                        w::button(ui, t, None, t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked()
                    }).inner
                {
                    self.start_review_retry(ctx, scope);
                }
                return;
            }
            Some(Ok(r)) => r,
        };
        ui.label(w::text(t!("{n} reviews", n = reviews.total), 13.5, t.text_dim));
        ui.add_space(10.0);
        let pager = review_pagination(page, reviews.total);
        if reviews.items.is_empty() {
            w::empty(ui, t, icons::THUMBS_UP, t!("No reviews yet"), "");
        } else {
            ui.push_id((id, page), |ui| {
                for r in &reviews.items {
                    review_card(ui, t, ctx, r);
                    ui.add_space(8.0);
                }
            });
        }
        if pager.show_bar {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled_ui(pager.can_prev, |ui| w::button(ui, t, Some(icons::CARET_LEFT), t!("Previous"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() {
                    self.retire_review_retry();
                    self.review_page = pager.prev_page;
                }
                ui.label(w::text(t!("Page {n} of {total}", n = pager.page, total = pager.pages), 13.0, t.text_dim));
                if ui.add_enabled_ui(pager.can_next, |ui| w::button(ui, t, Some(icons::CARET_RIGHT), t!("Next"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() {
                    self.retire_review_retry();
                    self.review_page = pager.next_page;
                }
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn groups_list(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, name: &str, mine: bool, common: bool) {
        if super::profile_session_live(ctx.state) && self.lists_requested.insert((id, Section::Groups, 0)) {
            ctx.send(Command::LoadGroups { steam_id: id });
        }
        let title = if common { t!("Groups in Common").to_string() } else if mine { t!("Your groups").to_string() } else { t!("{name}'s groups", name = name) };
        ui.add(egui::Label::new(w::text_bold(title, 24.0, t.text)).wrap());
        let data = if common {
            match self.page_data(ctx, id) {
                super::sidebar::ProfilePageReadout::Ready(page) if page.common_groups.is_some() =>
                    resolve_common_groups::<_, String>(Some(Ok(page.common_groups))),
                super::sidebar::ProfilePageReadout::Failed(error) if error == "private" => Some(Err(error)),
                super::sidebar::ProfilePageReadout::Ready(_) => {
                    ui.label(w::text(t!("Could not load groups in common"), 14.0, t.text));
                    self.page_read_notice(ui, t, ctx, id, &super::sidebar::ProfilePageReadout::Unconfirmed);
                    return;
                }
                readout => {
                    self.page_read_notice(ui, t, ctx, id, &readout);
                    return;
                }
            }
        } else {
            ctx.state.groups.get(&id).cloned()
        };
        let groups = match data {
            None => return skeleton_rows(ui, t, 64.0),
            Some(Err(e)) if common && e != "private" => {
                ui.add(egui::Label::new(w::text(t!("Could not load groups in common"), 14.0, t.text)).wrap());
                ui.add(egui::Label::new(w::text(&e, 12.5, t.text_dim)).wrap());
                return;
            }
            Some(Err(e)) => return hidden(ui, t, &e, t!("These groups are hidden")),
            Some(Ok(g)) => g,
        };
        ui.label(w::text(t!("{n} groups", n = groups.len()), 13.5, t.text_dim));
        ui.add_space(10.0);
        if groups.is_empty() {
            w::empty(ui, t, icons::USERS_THREE, t!("Not in any groups"), "");
            return;
        }
        for g in &groups {
            let has_url = !g.url.is_empty();
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), if has_url { Sense::click() } else { Sense::hover() });
            let hover = if has_url { ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1) } else { 0.0 };
            ui.painter().rect_filled(r, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface_hover, hover));
            let img = Rect::from_min_size(r.min + vec2(6.0, 6.0), vec2(52.0, 52.0));
            match &g.avatar {
                Some(u) => w::image_or_skeleton(ui, t, img, u, CornerRadius::same(4)),
                None => w::placeholder(ui, t, img, "", CornerRadius::same(4)),
            }
            let sub = [g.members.as_str(), g.online.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let trailing_left = if has_url {
                let icon_rect = ui.painter().with_clip_rect(r).text(
                    pos2(r.right() - 12.0, r.center().y),
                    Align2::RIGHT_CENTER,
                    icons::EXTERNAL,
                    w::font(12.0),
                    t.text_faint,
                );
                icon_rect.left() - 10.0
            } else {
                r.right() - 12.0
            };
            let text_rect = row_text_rect(r, 70.0, trailing_left, 13.0, 8.0);
            paint_truncated_lines(
                ui,
                text_rect,
                2.0,
                &[
                    (&g.name, w::font_semibold(14.5), t.text),
                    (&sub, w::font(12.5), t.text_dim),
                ],
            );
            if has_url && resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("Opens in your browser")).clicked() {
                crate::links::open_http(&g.url);
            }
        }
    }
}

fn card_set_capsule(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: u32, size: egui::Vec2) {
    let (img, resp) = ui.allocate_exact_size(size, Sense::click());
    w::image_or_skeleton(ui, t, img, &model::art::header(app), t.corner_small());
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        let owned = ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&app));
        ctx.navigate(if owned { "library" } else { "store" }, Some(if owned { app.to_string() } else { format!("app:{app}") }));
    }
}

#[allow(clippy::too_many_arguments)]
fn card_set_meta(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, app: u32, foil: bool, title: &str, playtime: &str, drops: &str, width: f32) {
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.add(egui::Label::new(w::text_bold(title, 20.0, t.text)).wrap());
        let sub = [playtime, drops].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        if !sub.is_empty() {
            ui.add(egui::Label::new(w::text(sub, 13.0, t.text_dim)).wrap());
        }
        let mut kind = foil;
        w::segmented(ui, t, &mut kind, &[(false, &t!("Normal")), (true, &t!("Foil"))]);
        if kind != foil {
            ctx.navigate("profile", Some(format!("{id}/cards/{app}{}", if kind { "/foil" } else { "" })));
        }
    });
}

fn review_capsule(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, r: &model::UserReview, size: egui::Vec2) {
    let (img, resp) = ui.allocate_exact_size(size, Sense::click());
    match &r.capsule {
        Some(u) => w::image_or_skeleton(ui, t, img, u, t.corner_small()),
        None => w::image_or_skeleton(ui, t, img, &model::art::header(r.app_id), t.corner_small()),
    }
    let owned = ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&r.app_id));
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        if owned {
            ctx.navigate("library", Some(r.app_id.to_string()));
        } else {
            ctx.navigate("store", Some(format!("app:{}", r.app_id)));
        }
    }
}

fn review_meta(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, r: &model::UserReview, width: f32) {
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 3.0;
        let (icon, verdict, color) = if r.recommended { (icons::THUMBS_UP, t!("Recommended|review"), t.online) } else { (icons::THUMBS_DOWN, t!("Not Recommended"), t.danger) };
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if !r.url.is_empty() && w::icon_button(ui, t, icons::EXTERNAL, t!("Open on Steam"), false, 0).clicked() {
                crate::links::open_http(&r.url);
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(w::text(icon, 18.0, color));
                ui.add(egui::Label::new(w::text_bold(verdict, 16.0, t.text)).wrap());
                if let Some(name) = ctx.state.app_name(r.app_id) {
                    ui.add(egui::Label::new(w::text(format!("·  {name}"), 13.5, t.text_dim)).wrap());
                }
            });
        });
        if !r.hours.is_empty() {
            ui.add(egui::Label::new(w::text(&r.hours, 12.5, t.text_dim)).wrap());
        }
        if !r.posted.is_empty() {
            ui.add(egui::Label::new(w::text(&r.posted, 12.0, t.text_faint)).wrap());
        }
    });
}

/// One review: the game's capsule (opens it), the verdict, playtime, text.
fn review_card(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, r: &model::UserReview) {
    egui::Frame::new().fill(t.surface.gamma_multiply(0.7)).corner_radius(t.corner_small()).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
        let inner_w = ui.available_width().max(1.0);
        ui.set_width(inner_w);
        let layout = capsule_header_layout(inner_w, ui.spacing().item_spacing.x);
        if layout.stacked {
            review_capsule(ui, t, ctx, r, layout.capsule);
            ui.add_space(6.0);
            review_meta(ui, t, ctx, r, layout.meta_width);
        } else {
            ui.horizontal_top(|ui| {
                review_capsule(ui, t, ctx, r, layout.capsule);
                ui.add_space(8.0);
                review_meta(ui, t, ctx, r, layout.meta_width);
            });
        }
        if !r.text.is_empty() {
            ui.add_space(8.0);
            ui.add(egui::Label::new(w::text(&r.text, 13.5, t.text)).wrap());
        }
        if !r.helpful.is_empty() {
            ui.add_space(6.0);
            ui.add(egui::Label::new(w::text(&r.helpful, 12.0, t.text_faint)).wrap());
        }
    });
}

fn skeleton_rows(ui: &mut Ui, t: &Theme, height: f32) {
    ui.add_space(10.0);
    for _ in 0..5 {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
    }
}

/// A transient read failure is not evidence that the owner hid the list.
fn failed_collection_read(
    ui: &mut Ui, t: &Theme, error: &str, private_title: &str, failed_title: &str, pending: Option<bool>,
) -> bool {
    if error == "private" {
        hidden(ui, t, error, private_title);
        return false;
    }
    ui.add_space(10.0);
    w::empty(ui, t, icons::REFRESH, failed_title, error);
    match pending {
        Some(true) => {
            ui.add(egui::Spinner::new().size(18.0).color(t.accent));
            false
        }
        Some(false) => w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked(),
        None => false,
    }
}

/// Steam hides the list (private profile), or it couldn't load.
fn hidden(ui: &mut Ui, t: &Theme, error: &str, title: &str) {
    let body = if error == "private" { t!("Its owner has chosen to keep it private.").to_string() } else { error.to_string() };
    ui.add_space(10.0);
    w::empty(ui, t, icons::LOCK_SIMPLE, title, &body);
}

/// One trading card; missing ones dimmed, extra copies counted.
fn card_tile(ui: &mut Ui, t: &Theme, c: &model::Card) {
    let (r, resp) = ui.allocate_exact_size(vec2(124.0, 196.0), Sense::hover());
    let img = Rect::from_min_size(r.min, vec2(124.0, 145.0));
    w::image_or_skeleton(ui, t, img, &c.image, CornerRadius::same(6));
    let p = ui.painter().with_clip_rect(r);
    if c.count == 0 {
        p.rect_filled(img, CornerRadius::same(6), t.bg.gamma_multiply(0.65));
    }
    if c.count > 1 {
        let tag = Rect::from_min_size(pos2(img.right() - 34.0, img.top() + 6.0), vec2(28.0, 20.0));
        p.rect_filled(tag, CornerRadius::same(10), t.accent);
        p.text(tag.center(), Align2::CENTER_CENTER, format!("×{}", c.count), w::font_bold(12.0), t.on_accent);
    }
    let color = if c.count > 0 { t.text } else { t.text_faint };
    let text_rect = row_text_rect(r, 0.0, r.right(), 150.0, 4.0);
    paint_truncated_lines(
        ui,
        text_rect,
        2.0,
        &[
            (&c.name, w::font_semibold(12.5), color),
            (&c.series, w::font(11.0), t.text_faint),
        ],
    );
    let tip = if c.count == 0 { format!("{}\n{}", c.name, t!("Not collected yet")) } else { c.name.clone() };
    resp.on_hover_text(tip);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_card_set_return_restores_exact_visible_badge_once() {
        use super::super::{ProfileContentAccess, ProfileSurface};
        use extensions::{Action, Extension};
        const VIEWER: SteamId = 76561198000000001;
        const SUBJECT: SteamId = 76561198000000002;
        let badges_arg = format!("{SUBJECT}/badges");
        let normal = model::Badge { title: "Same badge".into(), url: "/gamecards/42".into(), ..Default::default() };
        let foil = model::Badge { title: normal.title.clone(), url: "/gamecards/42?border=1".into(), ..Default::default() };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let theme = Theme::default();
        let local = local::LocalState::default();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: VIEWER, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: VIEWER, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        let scope = ProfileSurface { viewer: Some(VIEWER), epoch: 1, subject: SUBJECT,
            access: ProfileContentAccess::Open, remote_ready: true, steam_layout: true };

        for zoom in [1.0, 1.5] {
            let egui = egui::Context::default();
            egui.set_zoom_factor(zoom);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut profile = Profile::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            profile.bind_surface(scope);

            fn draw(
                egui: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
                profile: &mut Profile, ctx: &mut Ctx, theme: &Theme,
            ) -> Option<egui::Id> {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(430.0, 700.0))),
                    ..Default::default()
                };
                let mut output = egui.run_ui(input, |ui| {
                    egui::ScrollArea::vertical().id_salt(("fixture-profile", profile.section))
                        .max_height(320.0).show(ui, |ui| {
                            profile.list_page(ui, theme, ctx, SUBJECT, "fixture", false, profile.section);
                        });
                });
                textures.finish(&mut output);
                egui.memory(|mem| mem.focused())
            }

            let mut expected = [None; 2];
            for (i, target) in [&normal, &foil].into_iter().enumerate() {
                profile.on_navigate("profile", Some(&badges_arg));
                state.badges.remove(&SUBJECT);
                let mut ctx = Ctx::new(&state, &local, &theme, zoom, &client, &mut registry, &mut actions);
                let items = [normal.clone(), foil.clone()];
                let route = card_set_of(&target.url).filter(|cards| badge_card_counts(&items).get(cards) == Some(&1));
                profile.open_badge_from_list(&mut ctx, SUBJECT, target, route);
                let Some(Action::Navigate { page, arg: Some(cards_arg) }) = actions.pop() else { panic!("badge didn't open card set"); };
                assert_eq!(page, "profile");
                assert_eq!(cards_arg.ends_with("/foil"), i == 1);
                profile.on_navigate("profile", Some(&cards_arg));
                let mut ctx = Ctx::new(&state, &local, &theme, zoom, &client, &mut registry, &mut actions);
                draw(&egui, &mut textures, &mut profile, &mut ctx, &theme);
                profile.on_navigate("profile", Some(&badges_arg));
                if let Some(old) = egui.memory(|m| m.focused()) { egui.memory_mut(|m| m.surrender_focus(old)); }
                assert!(draw(&egui, &mut textures, &mut profile, &mut ctx, &theme).is_none(),
                    "pending badges must not move focus");
                assert!(profile.badge_return.is_some());

                let mut items = vec![model::Badge::default(); 10];
                // Opposite ordinal and out of view; the rendered row identity wins.
                items.extend(if i == 0 { [foil.clone(), normal.clone()] } else { [normal.clone(), foil.clone()] });
                state.badges.insert(SUBJECT, Ok(model::Badges { items, ..Default::default() }));
                let mut ctx = Ctx::new(&state, &local, &theme, zoom, &client, &mut registry, &mut actions);
                for _ in 0..5 {
                    expected[i] = draw(&egui, &mut textures, &mut profile, &mut ctx, &theme);
                    if profile.badge_return.is_none() { break; }
                }
                let restored = expected[i].expect("restored reachable badge");
                assert!(profile.badge_return.is_none());
                egui.memory_mut(|m| m.surrender_focus(restored));
                assert_ne!(draw(&egui, &mut textures, &mut profile, &mut ctx, &theme), Some(restored),
                    "the ticket was consumed and must not steal focus again");
            }
            assert_ne!(expected[0], expected[1], "same-name regular and foil are different rows");

            for (items, revoke) in [(vec![normal.clone()], false),
                (vec![foil.clone(), foil.clone()], false), (vec![foil.clone()], true)]
            {
                profile.bind_surface(scope);
                profile.on_navigate("profile", Some(&badges_arg));
                let mut ctx = Ctx::new(&state, &local, &theme, zoom, &client, &mut registry, &mut actions);
                profile.open_badge_from_list(&mut ctx, SUBJECT, &foil, Some((42, true)));
                profile.on_navigate("profile", Some(&format!("{SUBJECT}/cards/42/foil")));
                profile.on_navigate("profile", Some(&badges_arg));
                if revoke {
                    profile.bind_surface(ProfileSurface { access: ProfileContentAccess::Private, ..scope });
                    assert!(profile.badge_return.is_none(), "access change must revoke the row identity");
                    profile.bind_surface(scope);
                }
                state.badges.insert(SUBJECT, Ok(model::Badges { items, ..Default::default() }));
                let mut ctx = Ctx::new(&state, &local, &theme, zoom, &client, &mut registry, &mut actions);
                let back = draw(&egui, &mut textures, &mut profile, &mut ctx, &theme);
                assert!(back.is_some());
                assert!(!expected.contains(&back), "missing/ambiguous/retired row uses the Back control");
                assert!(profile.badge_return.is_none());
            }
        }
    }

    #[test]
    fn capsule_header_layout_stacks_and_scales_capsule_when_constrained() {
        let wide = capsule_header_layout(760.0, 8.0);
        assert!(!wide.stacked);
        assert_eq!(wide.capsule, vec2(184.0, 69.0));
        assert!(wide.meta_width > 500.0);

        let compact = capsule_header_layout(420.0, 8.0);
        assert!(compact.stacked);
        assert_eq!(compact.capsule, vec2(184.0, 69.0));
        assert_eq!(compact.meta_width, 420.0);

        let narrow = capsule_header_layout(160.0, 8.0);
        assert!(narrow.stacked);
        assert_eq!(narrow.capsule, vec2(160.0, 60.0));
        assert_eq!(narrow.meta_width, 160.0);

        let zero = capsule_header_layout(0.0, 8.0);
        assert!(zero.stacked);
        assert!(zero.capsule.x >= 1.0 && zero.capsule.y >= 1.0);
        assert!(zero.meta_width >= 1.0);
    }

    #[test]
    fn row_text_bounds_prevent_overlap_on_narrow_and_desktop_widths() {
        assert!(badge_row_shows_cards_label(760.0, true));
        assert!(!badge_row_shows_cards_label(400.0, true));
        assert!(!badge_row_shows_cards_label(760.0, false));

        // Badge row on desktop leaves trailing "Card collection" room untouched.
        let desktop_row = Rect::from_min_size(pos2(20.0, 10.0), vec2(760.0, 72.0));
        let desktop_text = row_text_rect(desktop_row, 80.0, desktop_row.right() - 160.0, 10.0, 6.0);
        assert_eq!(desktop_text.left(), 100.0);
        assert_eq!(desktop_text.right(), 620.0);
        assert!(desktop_text.right() <= desktop_row.right() - 160.0);

        // Narrow handheld group/badge row stays strictly inside [row.left()..trailing_left].
        let narrow_row = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 64.0));
        let group_text = row_text_rect(narrow_row, 70.0, 290.0, 13.0, 8.0);
        assert_eq!(group_text.left(), 70.0);
        assert_eq!(group_text.right(), 290.0);
        assert_eq!(group_text.height(), 43.0);

        // Degenerate row narrower than left inset never inverts or exceeds row bounds.
        let tiny_row = Rect::from_min_size(pos2(10.0, 5.0), vec2(40.0, 64.0));
        let tiny_text = row_text_rect(tiny_row, 80.0, 30.0, 10.0, 6.0);
        assert!(tiny_text.left() >= tiny_row.left() && tiny_text.left() <= tiny_row.right());
        assert!(tiny_text.right() >= tiny_text.left() && tiny_text.right() <= tiny_row.right());
    }

    #[test]
    fn review_pagination_keeps_previous_reachable_from_stale_empty_pages() {
        let single_empty = review_pagination(1, 0);
        assert!(!single_empty.show_bar);
        assert!(!single_empty.can_prev);
        assert!(!single_empty.can_next);

        let mid = review_pagination(2, 25);
        assert!(mid.show_bar);
        assert_eq!(mid.pages, 3);
        assert!(mid.can_prev && mid.can_next);
        assert_eq!(mid.prev_page, 1);
        assert_eq!(mid.next_page, 3);

        // Switching to a shorter profile while review_page > pages must still allow returning.
        let stale = review_pagination(4, 15);
        assert!(stale.show_bar);
        assert_eq!(stale.pages, 2);
        assert!(stale.can_prev);
        assert!(!stale.can_next);
        assert_eq!(stale.prev_page, 2);

        let stale_empty = review_pagination(3, 0);
        assert!(stale_empty.show_bar);
        assert!(stale_empty.can_prev);
        assert_eq!(stale_empty.prev_page, 1);
    }

    #[test]
    fn w53_m31p_reviews_list_offline_gates_load_and_recovers_retry() {
        use client::{Command, Event, Link};
        use extensions::Extension;

        const VIEWER: SteamId = 76561198000000011;
        const SUBJECT: SteamId = 76561198000000022;
        let offline_notice = t!("This page needs a connection to Steam.");
        let retry_label = t!("Retry");

        for zoom in [1.0_f32, 1.42] {
            let egui = egui::Context::default();
            egui.set_zoom_factor(zoom);
            let mut textures = crate::test_textures::FrameTextures::default();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let theme = Theme::default();
            let local = local::LocalState::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let mut state = client::State::default();
            let mut profile = Profile::default();

            let apply = |profile: &mut Profile, state: &mut client::State,
                registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>, event: Event|
            {
                state.apply(&event);
                let mut ctx = Ctx::new(state, &local, &theme, zoom, &client, registry, actions);
                profile.on_event(&event, &mut ctx);
            };

            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::LoggedIn { steam_id: VIEWER, account: "fixture".into() });
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::LaunchEpoch { owner: VIEWER, epoch: 1 });
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::Link(Link::Offline));

            profile.review_page = 2;
            state.reviews.insert((SUBJECT, 2), Ok(model::UserReviews {
                items: vec![model::UserReview { text: "stale synthetic review".into(), ..Default::default() }],
                total: 12,
            }));

            let draw = |egui: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
                profile: &mut Profile, state: &client::State, registry: &mut extensions::Registry,
                actions: &mut Vec<extensions::Action>, events: Vec<egui::Event>| -> (Vec<String>, Option<egui::Pos2>)
            {
                let mut ctx = Ctx::new(state, &local, &theme, zoom, &client, registry, actions);
                let mut output = egui.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(760.0, 600.0))),
                    events,
                    ..Default::default()
                }, |ui| {
                    profile.reviews_list(ui, &theme, &mut ctx, SUBJECT, "fixture", false);
                });
                textures.finish(&mut output);
                let mut labels = Vec::new();
                let mut retry_pos = None;
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        let s = text.galley.text().to_owned();
                        if s == retry_label {
                            retry_pos = Some(text.pos + text.galley.rect.center().to_vec2());
                        }
                        if !s.is_empty() {
                            labels.push(s);
                        }
                    }
                }
                (labels, retry_pos)
            };

            // Offline: no LoadReviews, explicit offline notice, stale cache withheld.
            let (labels, retry_pos) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(rx.try_recv().is_err(), "offline must not send LoadReviews");
            assert!(!profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            assert!(labels.iter().any(|s| s == offline_notice), "offline notice must be shown");
            assert!(!labels.iter().any(|s| s.contains("stale synthetic review")), "stale cache must not render offline");
            assert!(retry_pos.is_none());

            // Online with empty cache: requests page 2 once, then Reconnecting clears request slot.
            state.reviews.clear();
            apply(&mut profile, &mut state, &mut registry, &mut actions, Event::Link(Link::Online));
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(matches!(rx.try_recv(), Ok(Command::LoadReviews { steam_id: SUBJECT, page: 2 })));
            assert!(rx.try_recv().is_err());
            assert!(profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));

            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
            assert!(!profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            let (labels, _) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(rx.try_recv().is_err(), "reconnecting must not send LoadReviews");
            assert!(labels.iter().any(|s| s == offline_notice));

            // Back online: automatically re-fetches page 2.
            apply(&mut profile, &mut state, &mut registry, &mut actions, Event::Link(Link::Online));
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(matches!(rx.try_recv(), Ok(Command::LoadReviews { steam_id: SUBJECT, page: 2 })));
            assert!(rx.try_recv().is_err());

            // A bare retired result cannot free this new ordinary slot or
            // expose its error. The actual accepted synthetic current
            // admission/terminal traverses the same State and UI handlers.
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::Reviews { steam_id: SUBJECT, page: 2, result: Err("old unscoped error".into()) });
            assert!(profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            assert!(!state.reviews.contains_key(&(SUBJECT,2)));
            let (fixture_connection,started,terminal)=client.test_profile_review_receipts(&state,SUBJECT,2,
                Err("synthetic timeout".into())).expect("isolated Custom Profile receipt fixture");
            apply(&mut profile,&mut state,&mut registry,&mut actions,started);
            assert!(profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            apply(&mut profile,&mut state,&mut registry,&mut actions,terminal);
            assert!(!profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            drop(fixture_connection);
            let (_, retry_pos) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            let hit = retry_pos.expect("Retry button must be visible after error");
            let pointer = |pressed| egui::Event::PointerButton {
                pos: hit, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![egui::Event::PointerMoved(hit)]);
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![pointer(true)]);
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![pointer(false)]);
            let Ok(Command::LoadProfileReviewsScoped { request: old_request }) = rx.try_recv() else {
                panic!("explicit Retry requires its own receipt identity");
            };
            assert_eq!(old_request.scope(), (VIEWER, 1, SUBJECT, 2));
            assert!(rx.try_recv().is_err());
            assert!(profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));

            // Interrupted retry recovers Retry button after Offline -> Online.
            let (_, during_retry) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(during_retry.is_none());
            apply(&mut profile, &mut state, &mut registry, &mut actions, Event::Link(Link::Offline));
            assert!(!profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            apply(&mut profile, &mut state, &mut registry, &mut actions, Event::Link(Link::Online));
            let (_, recovered_retry) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(recovered_retry.is_some(), "Retry must recover after offline interruption");
            assert!(rx.try_recv().is_err(), "an interrupted explicit retry must not re-send on reconnect");
            assert!(!profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));

            // A receipt that predates the new user action cannot open the old result over Retry.
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::ProfileReviewsScoped { request: old_request.clone(), result: Err("old scoped receipt".into()) });
            assert!(state.scoped_profile_review_for(&old_request).is_none());
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::Reviews { steam_id: SUBJECT, page: 2, result: Err("old interrupted receipt".into()) });
            let (labels, recovered_retry) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(!labels.iter().any(|s| s.contains("old interrupted receipt")));
            assert!(rx.try_recv().is_err());

            let hit = recovered_retry.expect("the recovered Retry remains on the same profile and page");
            let recovered_pointer = |pressed| egui::Event::PointerButton {
                pos: hit, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            // A press from the previous connection cannot activate the newly visible button.
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions,
                vec![egui::Event::PointerMoved(hit), recovered_pointer(true)]);
            assert!(rx.try_recv().is_err(), "old press alone must not retry");
            apply(&mut profile, &mut state, &mut registry, &mut actions, Event::Link(Link::Offline));
            apply(&mut profile, &mut state, &mut registry, &mut actions, Event::Link(Link::Online));
            let (_, retry_after_release) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions,
                vec![recovered_pointer(false)]);
            assert_eq!(retry_after_release, Some(hit), "stale release must leave the visible Retry available");
            assert!(rx.try_recv().is_err(), "release without a new connection's press must not retry");

            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions,
                vec![recovered_pointer(true)]);
            assert!(rx.try_recv().is_err(), "press alone must not retry");
            let _ = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions,
                vec![recovered_pointer(false)]);
            let Ok(Command::LoadProfileReviewsScoped { request: current }) = rx.try_recv() else {
                panic!("fresh explicit Retry needs a new request identity");
            };
            assert_eq!(current.scope(), old_request.scope());
            assert!(!current.same_request(&old_request));
            let (_, pending_retry) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(pending_retry.is_none(), "the fresh retry must retire its own button while pending");
            assert!(rx.try_recv().is_err(), "a repaint must not duplicate the fresh retry");

            // The formerly interrupted worker returns *after* the new
            // same-viewer/login/subject/page request is started. Neither it
            // nor the legacy sidebar event may complete the current slot.
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::ProfileReviewsScoped { request: old_request.clone(), result: Ok(model::UserReviews {
                    items: vec![model::UserReview { text: "late old synthetic review".into(), capsule: Some("bytes://m35c-offline-fixture.png".into()), ..Default::default() }], total: 12,
                }) });
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::Reviews { steam_id: SUBJECT, page: 2, result: Err("late legacy receipt".into()) });
            assert!(profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            assert!(state.scoped_profile_review_for(&current).is_none());
            let (labels, retry) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(retry.is_none() && !labels.iter().any(|s| s.contains("late old synthetic review") || s.contains("late legacy receipt")));
            assert!(rx.try_recv().is_err());

            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::ProfileReviewsScoped { request: current.clone(), result: Ok(model::UserReviews {
                    items: vec![model::UserReview { text: "fresh scoped synthetic review".into(), capsule: Some("bytes://m35c-offline-fixture.png".into()), ..Default::default() }], total: 12,
                }) });
            assert!(!profile.lists_requested.contains(&(SUBJECT, Section::Reviews, 2)));
            let (labels, retry) = draw(&egui, &mut textures, &mut profile, &state, &mut registry, &mut actions, vec![]);
            assert!(retry.is_none() && labels.iter().any(|s| s.contains("fresh scoped synthetic review")));
            assert!(!labels.iter().any(|s| s.contains("late old synthetic review") || s.contains("late legacy receipt")));
            assert!(rx.try_recv().is_err());
            {
                let mut ctx = Ctx::new(&state, &local, &theme, zoom, &client, &mut registry, &mut actions);
                profile.tick(&mut ctx); // final visible paint
                assert!(state.scoped_profile_review_for(&current).is_some());
                profile.tick(&mut ctx); // list no longer painted / route left
            }
            assert!(profile.review_retry_for((VIEWER, 1, SUBJECT, 2)).is_some_and(|retry| retry.interrupted));
            profile.retire_review_retry();
            assert!(state.scoped_profile_review_for(&current).is_none());
            apply(&mut profile, &mut state, &mut registry, &mut actions,
                Event::ProfileReviewsScoped { request: current, result: Err("late cancelled".into()) });
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn interrupted_review_retry_is_exact_to_viewer_login_subject_and_page() {
        let scope = (11, 7, 22, 2);
        for other in [(12, 7, 22, 2), (11, 8, 22, 2), (11, 7, 23, 2), (11, 7, 22, 3)] {
            let mut profile = Profile::default();
            profile.review_retry = Some(super::super::ProfileReviewRetry { scope, interrupted: false });
            let input_epoch = profile.review_retry_input_epoch;
            profile.interrupt_review_retry();
            assert_ne!(input_epoch, profile.review_retry_input_epoch);
            assert!(profile.review_retry_for(scope).is_some_and(|retry| retry.interrupted));
            assert!(profile.review_retry_for(other).is_none(), "a different scope must retire the old retry");
            assert!(profile.review_retry_for(scope).is_none(), "returning must not resurrect a retired retry");
        }
    }

    #[test]
    fn common_groups_preserve_profile_privacy_and_loading_state() {
        // Common groups propagates private/error profile responses instead of spinning forever.
        let loading: Option<Result<Option<Result<Vec<&str>, String>>, String>> = None;
        assert!(resolve_common_groups(loading).is_none());

        let private_profile: Option<Result<Option<Result<Vec<&str>, String>>, &str>> =
            Some(Err("private"));
        assert_eq!(resolve_common_groups(private_profile), Some(Err("private".to_string())));

        let empty_public: Option<Result<Option<Result<Vec<&str>, String>>, String>> =
            Some(Ok(Some(Ok(Vec::new()))));
        assert_eq!(resolve_common_groups(empty_public), Some(Ok(Vec::new())));

        let pending_common: Option<Result<Option<Result<Vec<&str>, String>>, String>> =
            Some(Ok(None));
        assert!(resolve_common_groups(pending_common).is_none());
    }
}
