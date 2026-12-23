//! Native results rail for the existing Page::Search. The parent owns the
//! input/OSK, while the native page stack owns Back and scroll/focus restoration.

#[path = "library_search_projection.rs"]
mod projection;
use projection::{AppId, Owner, Projection, Scope, Source, Visit, store_projection};

use super::{
    BigPicture, Frame, Page, capsule, global_library_hits, heading,
    search_input_id, shelf_hit, shelf_with_input, store_tile, with_library, with_store,
};
use crate::bigpicture::focus::Place;
use crate::bigpicture::paint::{self, Kind};
use crate::bigpicture::system::family_pin::RestrictedSurface;
use crate::builtin::store::Store;
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

type LibraryHits = std::sync::Arc<Vec<(AppId, String, bool)>>;

fn key() -> Id {
    Id::unique("bp-native-search-sources")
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
        y = tab_end;
        if self.visit.scope == Scope::Friends {
            heading(ui, f, &mut y, t!("Friends"));
            notice(ui, f, &mut y, t!("Unavailable"), false);
        } else if !query.is_empty() {
            if self.visit.scope.shows(Source::Library) {
                heading(ui, f, &mut y, t!("Library"));
                let same_owner = with_library(f.app, f.actions, |lib, cx| {
                    self.owner.demo || lib.managed_hidden(self.owner.account, cx.state.steam_id).is_some()
                }) == Some(true);
                let rows: Projection<LibraryHits> = if !same_owner
                    || (!self.owner.demo && self.owner.account == 0)
                {
                    Projection::Unavailable
                } else if self.owner.online && !self.owner.demo && f.app.state.apps.is_none() {
                    Projection::Loading
                } else {
                    let hits = global_library_hits(bp, ui, f, &query);
                    if !hits.is_empty() {
                        Projection::Ready(hits)
                    } else if !self.owner.demo && f.app.state.apps.is_none() {
                        Projection::Unavailable
                    } else {
                        Projection::Empty
                    }
                };
                match rows {
                    Projection::Ready(local) => {
                        let tiles = shelf_with_input(bp, ui, f, &mut y, "global-library-hits", local.len(),
                            vec2(140.0 * s, 210.0 * s), browse,
                            |i| Id::unique(("bp-search-row", self.visit.key(Source::Library, local[i].0))));
                        for (i, r, hit) in tiles {
                            let (id, title, _) = &local[i];
                            let identity = self.visit.key(Source::Library, *id);
                            capsule(bp, ui, f, r, &hit, i.min(10), *id, title, "", false);
                            if activate && hit.activated && self.allowed(bp, f, identity, epoch) {
                                bp.open(Page::Game(*id), f.now);
                                // Do not poll Store or route a second result after navigation.
                                ui.ctx().data_mut(|d| d.insert_temp(key(), self.visit));
                                return y - top + 64.0 * s;
                            }
                        }
                        y += 64.0 * s;
                    }
                    status => status_notice(ui, f, &mut y, status, false),
                }
            }
            if self.visit.scope.shows(Source::Store) {
                heading(ui, f, &mut y, t!("Store"));
                let rows = if !self.owner.can_read_store() {
                    Projection::Unavailable
                } else if bp.submitted != query {
                    Projection::Loading
                } else {
                    let fresh = self.visit.fresh_store_slot();
                    match with_store(f.app, f.actions, |st, cx| {
                        // search_for snapshots the response under its existing
                        // mutex and releases it before visibility/readback.
                        let result = search_store(st, cx, &query, fresh);
                        store_projection(result, |item| item.app_id, |id| st.shown(id))
                    }) {
                        None => Projection::Unavailable,
                        Some(result) => {
                            self.visit.store_polled();
                            result
                        }
                    }
                };
                match rows {
                    Projection::Ready(items) => {
                        let tiles = shelf_with_input(bp, ui, f, &mut y, "global-store-hits", items.len(),
                            vec2(420.0 * s, 196.0 * s), browse,
                            |i| Id::unique(("bp-search-row", self.visit.key(Source::Store, items[i].app_id))));
                        for (i, r, mut hit) in tiles {
                            let item = &items[i];
                            let identity = self.visit.key(Source::Store, item.app_id);
                            hit.activated &= activate && self.allowed(bp, f, identity, epoch);
                            let open = hit.activated;
                            store_tile(bp, ui, f, r, &hit, i, item, Some(true), false);
                            if open { break; }
                        }
                        y += 90.0 * s;
                    }
                    status => status_notice(ui, f, &mut y, status, true),
                }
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

fn notice(ui: &Ui, f: &Frame, y: &mut f32, text: &str, error: bool) {
    ui.painter().text(
        pos2(f.view.left() + f.pad, *y), Align2::LEFT_TOP, text, w::font(22.0 * f.s),
        if error { f.t.danger } else { f.t.text_dim },
    );
    *y += 50.0 * f.s;
}

fn status_notice<T>(ui: &Ui, f: &Frame, y: &mut f32, status: Projection<T>, store: bool) {
    match status {
        Projection::Unavailable => notice(ui, f, y,
            if store { t!("Store unavailable") } else { t!("Unavailable") }, false),
        Projection::Loading => notice(ui, f, y, t!("Loading…"), false),
        Projection::Error(error) => notice(ui, f, y, &i18n::tr_dyn(&error), true),
        Projection::Empty => notice(ui, f, y,
            if store { t!("No games found") } else { t!("No matching games") }, false),
        Projection::Ready(_) => {}
    }
}
