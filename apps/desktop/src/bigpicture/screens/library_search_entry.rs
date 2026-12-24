//! Native results rail for the existing Page::Search. The parent owns the
//! input/OSK, while the native page stack owns Back and scroll/focus restoration.

#[path = "library_search_projection.rs"]
mod projection;
pub(super) use projection::LibraryVisibility;
use projection::{AppId, FocusAnchor, Owner, PartialStatus, Projection, Scope, Source, Visit,
    library_projection, store_projection, store_source};

use super::{
    BigPicture, Frame, Page, capsule, global_library_hits_verified,
    search_input_id, shelf_hit, shelf_with_input, store_tile, with_library, with_store,
};
use crate::bigpicture::focus::Place;
use crate::bigpicture::paint::{self, Kind};
use crate::bigpicture::steam_ui::primitives::sp_section_header;
use crate::bigpicture::system::family_pin::RestrictedSurface;
use crate::builtin::store::Store;
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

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
            bp.focus.current = Some(search_input_id());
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
        let s = f.s;
        let left = f.view.left() + f.pad;
        let query = bp.query.trim().to_owned();
        let epoch = bp.query_changed.to_bits();
        let labels = [t!("All"), t!("Library"), t!("Store"), t!("Friends")];
        let content = (f.view.width() - 2.0 * f.pad).max(1.0);
        let gap = 12.0 * s;
        let widths = labels.map(|l| paint::pill_width(ui, false, l, s));
        let widest = widths.iter().copied().fold(0.0_f32, f32::max);
        let columns: usize = if widths.iter().sum::<f32>() + 3.0 * gap <= content {
            4
        } else if 2.0 * widest + gap <= content {
            2
        } else {
            1
        };
        let width = ((content - (columns - 1) as f32 * gap) / columns as f32).max(1.0);
        let tab_height = 72.0 * s;
        let tab_end = y + (labels.len() / columns) as f32 * (tab_height + gap);
        let mut x = left;
        let mut row_y = y;
        let mut next_scope = self.visit.scope;
        // Paint-only under the OSK. Do not register a background focus item
        // (even a disabled egui widget still reaches Focus::item).
        for (i, (scope, label)) in Scope::ALL.into_iter().zip(labels).enumerate() {
            if i > 0 && i % columns == 0 {
                x = left;
                row_y += tab_height + gap;
            }
            let tab = Rect::from_min_size(pos2(x, row_y),
                vec2(if columns == 4 { widths[i] } else { width }, tab_height));
            let hit = shelf_hit(browse, || bp.focus.item(ui, Id::unique(("bp-search-source", scope)),
                tab, ui.clip_rect(), Place::Page));
            paint::pill(ui, &f.t, tab, None, label,
                if scope == self.visit.scope { Kind::Primary } else { Kind::Secondary },
                &hit, s, None);
            if browse && self.accepts_inputs() && hit.activated {
                next_scope = scope;
            }
            x = tab.right() + gap;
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
        y = tab_end;
        if self.visit.scope == Scope::Friends {
            section_heading(ui, f, &mut y, t!("Friends"));
            notice(ui, f, &mut y, t!("Unavailable"), false);
        } else if query.is_empty() {
            // An idle query has no provider result, not an empty result set.
            notice(ui, f, &mut y, t!("Type a game's name"), false);
        } else {
            if self.visit.scope.shows(Source::Library) {
                section_heading(ui, f, &mut y, t!("Library"));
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
                        let tiles = shelf_with_input(bp, ui, f, &mut y, "global-library-hits", local.len(),
                            vec2(140.0 * s, 210.0 * s), browse,
                            |i| focus_id(FocusAnchor::Row(self.visit.key(Source::Library, local[i].0))));
                        if browse {
                            // shelf_with_input registers all rows, even those
                            // outside its paint subset; do not mistake clipping
                            // for disappearance from the provider.
                            focus_candidates[0] = local.iter().find_map(|(id, _, _)| {
                                let anchor = FocusAnchor::Row(self.visit.key(Source::Library, *id));
                                (bp.focus.current == Some(focus_id(anchor))).then_some(anchor)
                            });
                        }
                        for (i, r, hit) in tiles {
                            let (id, title, _) = &local[i];
                            let identity = self.visit.key(Source::Library, *id);
                            capsule(bp, ui, f, r, &hit, i.min(10), *id, title, "", false);
                            if activate && hit.activated && self.allowed(bp, f, identity, epoch) {
                                self.visit.remember_focus(FocusAnchor::Row(identity));
                                bp.open(Page::Game(*id), f.now);
                                // Do not poll Store or route a second result after navigation.
                                ui.ctx().data_mut(|d| d.insert_temp(key(), self.visit));
                                return y - top + 64.0 * s;
                            }
                        }
                        y += 64.0 * s;
                        if let Some(status) = partial {
                            partial_notice(ui, f, &mut y, status, false);
                        }
                    }
                    status => status_notice(ui, f, &mut y, status, false),
                }
            }
            if self.visit.scope.shows(Source::Store) {
                section_heading(ui, f, &mut y, t!("Store"));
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
                        let tiles = shelf_with_input(bp, ui, f, &mut y, "global-store-hits", items.len(),
                            vec2(420.0 * s, 196.0 * s), browse,
                            |i| focus_id(FocusAnchor::Row(self.visit.key(Source::Store, items[i].app_id))));
                        if browse {
                            focus_candidates[1] = items.iter().find_map(|item| {
                                let anchor = FocusAnchor::Row(self.visit.key(Source::Store, item.app_id));
                                (bp.focus.current == Some(focus_id(anchor))).then_some(anchor)
                            });
                        }
                        for (i, r, mut hit) in tiles {
                            let item = &items[i];
                            let identity = self.visit.key(Source::Store, item.app_id);
                            hit.activated &= activate && self.allowed(bp, f, identity, epoch);
                            let open = hit.activated;
                            if open {
                                self.visit.remember_focus(FocusAnchor::Row(identity));
                            }
                            store_tile(bp, ui, f, r, &hit, i, item, Some(true), false);
                            if open { break; }
                        }
                        y += 90.0 * s;
                        if let Some(status) = partial {
                            partial_notice(ui, f, &mut y, status, true);
                        }
                    }
                    Projection::Error(_) => {
                        notice(ui, f, &mut y, t!("The store didn't load"), true);
                        // Retry is an explicit native action on the current
                        // response slot, never an automatic request loop.
                        if let Some(retry_key) = self.visit.store_retry_key() {
                            let label = t!("Try again");
                            let rect = Rect::from_min_size(pos2(left, y),
                                vec2(paint::pill_width(ui, false, label, s).min(content), 72.0 * s));
                            let anchor = FocusAnchor::Retry(retry_key);
                            let hit = shelf_hit(browse, || bp.focus.item(ui,
                                focus_id(anchor), rect, ui.clip_rect(), Place::Page));
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                            }
                            paint::pill(ui, &f.t, rect, None, label, Kind::Secondary, &hit, s, None);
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
                            y += 84.0 * s;
                        }
                    }
                    status => status_notice(ui, f, &mut y, status, true),
                }
            }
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

fn section_heading(ui: &Ui, f: &Frame, y: &mut f32, title: &str) {
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y + 4.0 * f.s),
        vec2((f.view.width() - 2.0 * f.pad).max(1.0), 34.0 * f.s));
    sp_section_header(ui.painter(), rect, title, f.s);
    *y += 58.0 * f.s;
}

fn notice(ui: &Ui, f: &Frame, y: &mut f32, text: &str, error: bool) {
    ui.painter().text(
        pos2(f.view.left() + f.pad, *y), Align2::LEFT_TOP, text, w::font(22.0 * f.s),
        if error { f.t.danger } else { f.t.text_dim },
    );
    *y += 50.0 * f.s;
}

fn partial_notice(ui: &Ui, f: &Frame, y: &mut f32, status: PartialStatus, store: bool) {
    let label = match status {
        PartialStatus::Loading if !store => t!("Loading your library…"),
        PartialStatus::Loading => t!("Loading…"),
        PartialStatus::Offline => t!("Offline"),
    };
    notice(ui, f, y, label, false);
}

fn status_notice<T>(ui: &Ui, f: &Frame, y: &mut f32, status: Projection<T>, store: bool) {
    match status {
        Projection::Unavailable => notice(ui, f, y,
            if store { t!("Store unavailable") } else { t!("Unavailable") }, false),
        Projection::Loading => notice(ui, f, y, t!("Loading…"), false),
        // The real Err selects the error state; avoid echoing raw network
        // diagnostics, which may contain query/URL details, into the UI.
        Projection::Error(_) => notice(ui, f, y,
            if store { t!("The store didn't load") } else { t!("Could not load library") }, true),
        Projection::Empty => notice(ui, f, y,
            if store { t!("No games found") } else { t!("No matching games") }, false),
        Projection::Ready(_) | Projection::Partial(_, _) => {}
    }
}
