//! Native results rail for the existing Page::Search. The parent owns the
//! input/OSK, while the native page stack owns Back and scroll/focus restoration.

#[path = "library_search_projection.rs"]
mod projection;
pub(super) use projection::LibraryVisibility;
use projection::{AppId, FocusAnchor, Owner, PartialStatus, Projection, Scope, Source, Visit,
    library_projection, store_projection, store_source};

use super::{
    BigPicture, Frame, Page, global_library_hits_verified, shelf_hit,
    steam_views_scale, store_tile_discount, store_tile_price, with_library, with_store,
};
use crate::bigpicture::focus::Place;
use crate::bigpicture::input::Press;
use crate::bigpicture::paint;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_skin_store_extra;
use crate::bigpicture::steam_skin_views as ssv;
use crate::bigpicture::steam_ui::chrome::top_search_id;
use crate::bigpicture::steam_ui::glyphs::{self, GlyphStyle, SteamGlyph};
use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button, sp_section_header};
use crate::bigpicture::system::family_pin::RestrictedSurface;
use crate::builtin::store::Store;
use egui::{Align2, CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::{icons, widgets as w};

type LibraryHits = std::sync::Arc<Vec<(AppId, String, bool)>>;

fn key() -> Id {
    Id::unique("bp-native-search-sources")
}

fn focus_id(anchor: FocusAnchor) -> Id {
    match anchor {
        FocusAnchor::Row(key) => Id::unique(("bp-search-row", key)),
        FocusAnchor::Retry(key) => Id::unique(("bp-search-store-retry", key)),
    }
}

fn owner(bp: &BigPicture, f: &Frame) -> Owner {
    let state = &f.app.state;
    Owner {
        account: state.steam_id,
        language: i18n::language().steam_name(),
        country: model::store_country(state.wallet.map(|w| w.1), state.country.trim()),
        online: state.online(),
        demo: f.app.demo,
        store_allowed: !bp.is_surface_pin_restricted(RestrictedSurface::Store),
    }
}

pub(in crate::bigpicture::screens) struct Entry {
    owner: Owner,
    visit: Visit,
    transitioned: bool,
}

impl Entry {
    /// Called before the existing field: returning from a native result should
    /// not reopen the editor and replace the stack-restored result focus.
    pub(in crate::bigpicture::screens) fn prepare(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> Self {
        let owner = owner(bp, f);
        let mut visit = ui.ctx().data(|d| d.get_temp::<Visit>(key())).unwrap_or_default();
        let (changed, return_from_result) = visit.sync(
            owner.clone(), bp.query.trim(), bp.query_changed.to_bits(),
            bp.page_since.to_bits(), bp.slide < 0.0,
        );
        if changed {
            *bp.scroller("global-library-hits") = Default::default();
            *bp.scroller("global-store-hits") = Default::default();
            *bp.scroller("page") = Default::default();
            bp.focus.current = Some(if bp.search_osk_open {
                top_search_id()
            } else {
                Id::unique(("bp-search-source", visit.scope))
            });
            bp.focus.moved = true;
        } else if return_from_result && bp.focus.current.is_some() {
            bp.search_osk_open = false;
            // Focus::begin_frame runs after arrive and clears moved. Reveal
            // the surviving semantic row in its *current* shelf ordering.
            if visit.focus_anchor().is_some_and(|anchor| bp.focus.current == Some(focus_id(anchor))) {
                bp.focus.moved = true;
            }
        }
        Self { owner, visit, transitioned: changed || return_from_result }
    }

    /// A query/Back transition cannot consume stale A, X or click inputs.
    pub(in crate::bigpicture::screens) fn accepts_inputs(&self) -> bool {
        !self.transitioned
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::bigpicture::screens) fn draw(
        mut self, bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
        top: f32, mut y: f32, browse: bool,
        search_store: impl FnOnce(&mut Store, &extensions::Ctx, &str, bool)
            -> Option<Result<Vec<store::Item>, String>>,
    ) -> f32 {
        let s = steam_views_scale(bp, ui, f);
        let pad = (ssv::SEARCH_GRID_PAD_X_CSS * s).min(f.view.width() * 0.12);
        let left = f.view.left() + pad;
        let content = (f.view.width() - 2.0 * pad).max(1.0);
        let query = bp.query.trim().to_owned();
        let epoch = bp.query_changed.to_bits();
        let labels = [t!("All"), t!("Library"), t!("Store"), t!("Friends")];
        let pill_font = w::font_bold(12.5 * s);
        let p = ui.painter().clone();
        let pill_widths: [f32; 4] = std::array::from_fn(|i| {
            let label_w = paint::text_width(&p, labels[i], pill_font.clone());
            let count_w = self.visit.pill_count(Scope::ALL[i]).map_or(0.0, |n| {
                6.0 * s + paint::text_width(&p, &n.to_string(), pill_font.clone())
            });
            (label_w + count_w + 28.0 * s).max(64.0 * s)
        });
        let pill_bounds = Rect::from_min_size(pos2(left, y), vec2(content, ssv::SEARCH_PILL_HEIGHT_CSS * s));
        let pills_layout = ssv::layout_centered_search_pills(pill_bounds, &pill_widths, s);
        if !bp.search_osk_open {
            bp.preferred = Some(Id::unique(("bp-search-source", self.visit.scope)));
        }

        let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
        let family = bp.active_glyph_family(pad_mode);
        if let Some(lb_rect) = pills_layout.lb_rect {
            glyphs::paint_glyph(
                &p,
                lb_rect,
                SteamGlyph::from_press(Press::Lb, family),
                family,
                GlyphStyle::TabFlank,
                s,
            );
        }
        if let Some(rb_rect) = pills_layout.rb_rect {
            glyphs::paint_glyph(
                &p,
                rb_rect,
                SteamGlyph::from_press(Press::Rb, family),
                family,
                GlyphStyle::TabFlank,
                s,
            );
        }

        let mut next_scope = if browse && self.accepts_inputs() {
            self.visit.scope.shoulder(f.lb, f.rb).unwrap_or(self.visit.scope)
        } else {
            self.visit.scope
        };
        // Paint-only under the OSK. Do not register a background focus item
        // (even a disabled egui widget still reaches Focus::item).
        for (i, (scope, label)) in Scope::ALL.into_iter().zip(labels).enumerate() {
            let tab = pills_layout.pills[i];
            let hit = shelf_hit(browse, || bp.focus.item(ui, Id::unique(("bp-search-source", scope)),
                tab, ui.clip_rect(), Place::Page));
            if hit.focused {
                bp.focus.hide_ring();
            }
            ssv::paint_search_category_pill(
                &p,
                tab,
                label,
                self.visit.pill_count(scope),
                scope == self.visit.scope,
                hit.focused,
                s,
            );
            if browse && self.accepts_inputs() && hit.activated {
                next_scope = scope;
            }
        }
        let switched = next_scope != self.visit.scope;
        if switched {
            self.visit.scope = next_scope;
            ui.ctx().request_repaint();
        }
        // Keep the real new view height; a retired short frame could clamp
        // the page scroll. New rows are paint-only during the source switch.
        let browse = browse && !switched;
        let activate = browse && self.accepts_inputs();
        let previous_anchor = self.visit.focus_anchor();
        // Only up to one current candidate per source, never a copied catalog.
        let mut focus_candidates: [Option<FocusAnchor>; 2] = [None, None];
        let mut counts_changed = false;
        y = pills_layout.bottom + 18.0 * s;
        if self.visit.scope == Scope::Friends {
            section_heading(ui, left, content, s, &mut y, t!("Friends"));
            notice(ui, f, left, s, &mut y, t!("Unavailable"), false);
        } else if query.is_empty() {
            // An idle query has no provider result, not an empty result set.
            notice(ui, f, left, s, &mut y, t!("Type a game's name"), false);
        } else {
            if self.visit.scope.shows(Source::Library) {
                section_heading(ui, left, content, s, &mut y, t!("Library"));
                // Read owner, revision and exact hidden set together. Do
                // not authorize against one provider image then consult a
                // different cached/borrowed image during result matching.
                let visibility = with_library(f.app, f.actions, |lib, cx| {
                    if self.owner.account != cx.state.steam_id {
                        return None;
                    }
                    let hidden = if self.owner.demo {
                        lib.hidden_set()
                    } else {
                        lib.managed_hidden(self.owner.account, cx.state.steam_id)?.clone()
                    };
                    Some(LibraryVisibility::new(cx.state.steam_id, lib.collections_rev(), hidden))
                }).flatten();
                let visibility_ready = visibility.is_some();
                let catalog_complete = f.app.state.apps.is_some();
                let rows: Projection<LibraryHits> = library_projection(
                    visibility_ready, catalog_complete, self.owner.online,
                    || visibility.and_then(|proof| global_library_hits_verified(bp, ui, f, &query, proof)),
                    |hits| hits.is_empty());
                let partial = rows.partial_status();
                match rows {
                    Projection::Ready(local) | Projection::Partial(local, _) => {
                        counts_changed |= self.visit.set_source_count(Source::Library, Some(local.len()));
                        let grid = ssv::layout_search_results_grid(left, y, content, local.len(), s);
                        let clip = ui.clip_rect();
                        for ((id, title, _), card) in local.iter().zip(grid.cards.iter()) {
                            let identity = self.visit.key(Source::Library, *id);
                            let anchor = FocusAnchor::Row(identity);
                            let hit = shelf_hit(browse, || {
                                bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[0] = Some(anchor);
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                                bp.bg_want = Some(*id);
                            }
                            if card.container.intersects(clip) {
                                p.rect_filled(card.art_rect, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                                if !w::paint_cover(ui, card.art_rect, &model::art::header(*id), CornerRadius::ZERO) {
                                    paint::skeleton(ui, &f.t, card.art_rect, CornerRadius::ZERO);
                                }
                                ssv::paint_search_landscape_card(
                                    &p,
                                    card,
                                    title,
                                    Some(icons::BOOKS),
                                    t!("In library"),
                                    hit.focused,
                                    s,
                                );
                            }
                            if activate && hit.activated && self.allowed(bp, f, identity, epoch) {
                                self.visit.remember_focus(anchor);
                                bp.open(Page::Game(*id), f.now);
                                // Do not poll Store or route a second result after navigation.
                                ui.ctx().data_mut(|d| d.insert_temp(key(), self.visit));
                                return grid.bottom - top + 24.0 * s;
                            }
                        }
                        y = grid.bottom + 24.0 * s;
                        if let Some(status) = partial {
                            partial_notice(ui, f, left, s, &mut y, status, false);
                        }
                    }
                    Projection::Empty => {
                        counts_changed |= self.visit.set_source_count(Source::Library, Some(0));
                        status_notice(ui, f, left, s, &mut y, Projection::<LibraryHits>::Empty, false);
                    }
                    status => {
                        counts_changed |= self.visit.set_source_count(Source::Library, None);
                        status_notice(ui, f, left, s, &mut y, status, false);
                    }
                }
            }
            if self.visit.scope.shows(Source::Store) {
                section_heading(ui, left, content, s, &mut y, t!("Store"));
                let fresh = self.visit.fresh_store_slot();
                let submitted = bp.submitted == query;
                let (polled, rows) = store_source(self.owner.can_read_store(), || {
                    with_store(f.app, f.actions, |st, cx| {
                        if !submitted {
                            return (false, Projection::Loading);
                        }
                        // search_for snapshots the response under its existing
                        // mutex and releases it before visibility/readback.
                        let result = search_store(st, cx, &query, fresh);
                        (true, store_projection(result, |item| item.app_id, |id| st.shown(id)))
                    })
                });
                self.visit.observe_store(polled, &rows);
                let partial = rows.partial_status();
                match rows {
                    Projection::Ready(items) | Projection::Partial(items, _) => {
                        counts_changed |= self.visit.set_source_count(Source::Store, Some(items.len()));
                        let grid = ssv::layout_search_results_grid(left, y, content, items.len(), s);
                        let clip = ui.clip_rect();
                        for (item, card) in items.iter().zip(grid.cards.iter()) {
                            let identity = self.visit.key(Source::Store, item.app_id);
                            let anchor = FocusAnchor::Row(identity);
                            let mut hit = shelf_hit(browse, || {
                                bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                                bp.bg_want = Some(item.app_id);
                            }
                            if card.container.intersects(clip) {
                                let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&item.app_id));
                                let price = store_tile_price(owned, &item.price);
                                p.rect_filled(card.art_rect, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                                if !w::paint_cover(ui, card.art_rect, item.header.as_str(), CornerRadius::ZERO) {
                                    paint::skeleton(ui, &f.t, card.art_rect, CornerRadius::ZERO);
                                }
                                if let Some(discount) = store_tile_discount(owned, &item.price) {
                                    let badge = Rect::from_min_size(
                                        card.art_rect.right_bottom() - vec2(52.0 * s, 22.0 * s),
                                        vec2(48.0 * s, 18.0 * s),
                                    );
                                    p.rect_filled(badge, paint::radius(2.0 * s), steam_skin_store_extra::STEAM_STORE_PALETTE.discount_bg);
                                    p.text(badge.center(), Align2::CENTER_CENTER, discount, w::font_bold(11.0 * s), steam_skin_store_extra::DISCOUNT_BADGE_TEXT);
                                }
                                ssv::paint_search_landscape_card(
                                    &p,
                                    card,
                                    &item.name,
                                    owned.then_some(icons::BOOKS).or(Some(icons::STORE)),
                                    if owned { t!("In library") } else { price.as_str() },
                                    hit.focused,
                                    s,
                                );
                            }
                            hit.activated &= activate && self.allowed(bp, f, identity, epoch);
                            if hit.activated {
                                self.visit.remember_focus(anchor);
                                bp.open(Page::StoreApp(item.app_id), f.now);
                                break;
                            }
                        }
                        y = grid.bottom + 24.0 * s;
                        if let Some(status) = partial {
                            partial_notice(ui, f, left, s, &mut y, status, true);
                        }
                    }
                    Projection::Error(_) => {
                        counts_changed |= self.visit.set_source_count(Source::Store, None);
                        notice(ui, f, left, s, &mut y, t!("The store didn't load"), true);
                        // Retry is an explicit native action on the current
                        // response slot, never an automatic request loop.
                        if let Some(retry_key) = self.visit.store_retry_key() {
                            let label = t!("Try again");
                            let retry_h = (44.0 * s).max(ssv::MIN_INTERACTIVE_HEIGHT);
                            let retry_w = (paint::text_width(&p, label, w::font_bold(16.0 * s)) + 36.0 * s)
                                .max(140.0 * s)
                                .min(content);
                            let rect = Rect::from_min_size(pos2(left, y), vec2(retry_w, retry_h));
                            let anchor = FocusAnchor::Retry(retry_key);
                            let hit = shelf_hit(browse, || {
                                sp_button(
                                    ui,
                                    &mut bp.focus,
                                    focus_id(anchor),
                                    rect,
                                    ui.clip_rect(),
                                    Some(icons::REFRESH),
                                    label,
                                    SpButtonKind::Neutral,
                                    None,
                                    s,
                                )
                            });
                            if !browse {
                                let r = paint::radius(2.0 * s);
                                p.rect_filled(rect, r, SpPalette::GREYNEUTRAL_7);
                                paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font_bold(16.0 * s), SpPalette::HIGH_EMPHASIS, (rect.width() - 16.0 * s).max(1.0));
                            }
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                            }
                            if activate && hit.activated && bp.page() == Page::Search
                                && !bp.search_osk_open
                                && self.visit.retry_store(retry_key, &owner(bp, f),
                                    bp.query.trim(), bp.query_changed.to_bits(),
                                    bp.submitted == bp.query.trim())
                            {
                                // Scope/query and Library scroll stay intact;
                                // the next Store poll retires only its slot.
                                *bp.scroller("global-store-hits") = Default::default();
                                bp.focus.current = Some(Id::unique(("bp-search-source", self.visit.scope)));
                                bp.focus.moved = true;
                                ui.ctx().request_repaint();
                            }
                            y = rect.bottom() + 14.0 * s;
                        }
                    }
                    Projection::Empty => {
                        counts_changed |= self.visit.set_source_count(Source::Store, Some(0));
                        status_notice(ui, f, left, s, &mut y, Projection::<Vec<store::Item>>::Empty, true);
                    }
                    status => {
                        counts_changed |= self.visit.set_source_count(Source::Store, None);
                        status_notice(ui, f, left, s, &mut y, status, true);
                    }
                }
            }
        }
        if counts_changed {
            ui.ctx().request_repaint();
        }
        if browse && bp.page() == Page::Search {
            let focused = bp.focus.current;
            let actual = focus_candidates.into_iter().flatten()
                .find(|anchor| focused == Some(focus_id(*anchor)));
            let old_still_focused = previous_anchor
                .is_some_and(|anchor| focused == Some(focus_id(anchor)));
            if let Some(scope) = self.visit.reconcile_focus(actual, old_still_focused) {
                // The disappeared row cannot fall through to Focus::end's
                // geometric neighbour. Retire A before relocating to the
                // already registered, non-result category control.
                let _ = bp.focus.take_press();
                let fallback = Id::unique(("bp-search-source", scope));
                bp.focus.redirect_direction(fallback);
                bp.preferred = Some(fallback);
                ui.ctx().request_repaint();
            }
        }
        ui.ctx().data_mut(|d| d.insert_temp(key(), self.visit));
        y - top + 20.0 * s
    }

    fn allowed(&self, bp: &BigPicture, f: &Frame, key: projection::RowKey, epoch: u64) -> bool {
        bp.page() == Page::Search && !bp.search_osk_open && bp.query_changed.to_bits() == epoch
            && self.visit.current(key, &owner(bp, f), bp.query.trim(), epoch)
    }
}

fn section_heading(ui: &Ui, left: f32, content: f32, s: f32, y: &mut f32, title: &str) {
    let rect = Rect::from_min_size(pos2(left, *y + 2.0 * s), vec2(content.max(1.0), 26.0 * s));
    sp_section_header(ui.painter(), rect, title, s);
    *y += 38.0 * s;
}

fn notice(ui: &Ui, _f: &Frame, left: f32, s: f32, y: &mut f32, text: &str, error: bool) {
    ui.painter().text(
        pos2(left, *y), Align2::LEFT_TOP, text, w::font(16.0 * s),
        if error { SpPalette::DANGER } else { SpPalette::GREYNEUTRAL_11 },
    );
    *y += 34.0 * s;
}

fn partial_notice(ui: &Ui, f: &Frame, left: f32, s: f32, y: &mut f32, status: PartialStatus, store: bool) {
    let label = match status {
        PartialStatus::Loading if !store => t!("Loading your library…"),
        PartialStatus::Loading => t!("Loading…"),
        PartialStatus::Offline => t!("Offline"),
    };
    notice(ui, f, left, s, y, label, false);
}

fn status_notice<T>(ui: &Ui, f: &Frame, left: f32, s: f32, y: &mut f32, status: Projection<T>, store: bool) {
    match status {
        Projection::Unavailable => notice(ui, f, left, s, y,
            if store { t!("Store unavailable") } else { t!("Unavailable") }, false),
        Projection::Loading => notice(ui, f, left, s, y, t!("Loading…"), false),
        // The real Err selects the error state; avoid echoing raw network
        // diagnostics, which may contain query/URL details, into the UI.
        Projection::Error(_) => notice(ui, f, left, s, y,
            if store { t!("The store didn't load") } else { t!("Could not load library") }, true),
        Projection::Empty => notice(ui, f, left, s, y,
            if store { t!("No games found") } else { t!("No matching games") }, false),
        Projection::Ready(_) | Projection::Partial(_, _) => {}
    }
}
