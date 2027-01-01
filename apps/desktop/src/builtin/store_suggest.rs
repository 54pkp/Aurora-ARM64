//! Store: search-as-you-type game suggestions for the Store search box,
//! adapted from upstream work by `madonchik123` (PR #116 `918e2b2`).

use super::{Load, Shared, Store, View, platform_filter::{PopupSearchPage, PopupWindow}};
use egui::{CornerRadius, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use store::Item;
use ui::{Theme, icons, widgets as w};

/// How long typing has to pause before asking Steam.
const PAUSE: f64 = 0.3;
/// How many games to show.
const SHOWN: usize = 8;

#[derive(Default)]
pub(crate) struct Suggest {
    pub open: bool,
    pub sel: Option<usize>,
    field: Option<egui::Id>,
    // TextEdit can put uncommitted IME text directly in its String.
    preedit: Option<String>,
    typed: String,
    since: f64,
    slot: Option<Shared<PopupSearchPage>>,
    shown: Vec<u32>,
    pressed: Option<usize>,
    rated: Vec<u32>,
}

impl Suggest {
    pub(super) fn close(&mut self, text: &mut String) {
        if let Some(original) = self.preedit.take() {
            *text = original;
        }
        self.open = false;
        self.sel = None;
        self.field = None;
        self.pressed = None;
    }

    // Each request owns a separate slot. Dropping it also rejects a late
    // answer after A -> B -> A, even when B was shorter than the debounce.
    fn prepare(&mut self, query: &str, now: f64, online: bool) -> bool {
        let q = if online && query.chars().nth(1).is_some() { query } else { "" };
        if self.typed != q {
            self.typed = q.to_owned();
            self.since = now;
            self.slot = None;
            self.sel = None;
            self.shown.clear();
            self.pressed = None;
            self.rated.clear();
        }
        !q.is_empty() && self.slot.is_none() && now - self.since >= PAUSE
    }

    // A commit is a query edge even though this frame cannot activate
    // suggestions. Otherwise A -> B -> A across consecutive IME frames
    // could keep the original A result alive. Do not issue a fetch here.
    fn record_ime_commit(&mut self, events: &[egui::Event], query: &str, now: f64, online: bool) {
        if self.preedit.is_none() && events.iter().any(|event|
            matches!(event, egui::Event::Ime(egui::ImeEvent::Commit(_))))
        {
            self.prepare(query.trim(), now, online);
        }
    }

    fn rows_changed(&mut self, ids: impl Iterator<Item = u32> + Clone) -> bool {
        if self.shown.iter().copied().eq(ids.clone()) {
            return false;
        }
        self.shown.clear();
        self.shown.extend(ids);
        self.sel = None;
        self.pressed = None;
        true
    }

    fn pointer_pick(&mut self, clicked: Option<usize>, pressed: Option<usize>, same_frame: bool, stable: bool) -> Option<usize> {
        let valid = stable && (self.pressed == clicked || same_frame);
        self.pressed = if stable { pressed } else { None };
        if valid { clicked } else { None }
    }

    fn ime(&mut self, events: &[egui::Event], before: &str) -> bool {
        let mut block = self.preedit.is_some();
        // Clearing and restarting preedit in one input batch must not save
        // the intermediate syllable as committed search text.
        let mut cancelled = None;
        for event in events {
            match event {
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                    if !text.is_empty() {
                        self.preedit.get_or_insert_with(|| cancelled.take().unwrap_or_else(|| before.to_owned()));
                    } else if self.preedit.is_some() {
                        cancelled = self.preedit.take();
                    }
                    block = true;
                }
                egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                    cancelled = None;
                    self.preedit = None;
                    block = true;
                }
                egui::Event::Ime(egui::ImeEvent::DeleteSurrounding { .. }) => block = true,
                _ => {}
            }
        }
        if block {
            self.sel = None;
            self.pressed = None;
        }
        block
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PopupStatus {
    Pending,
    TransportFailed,
    Window(PopupWindow),
    ContentFiltered,
    ContentUnknown,
}

impl PopupStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => t!("Searching…"),
            Self::TransportFailed => t!("Search failed"),
            Self::Window(PopupWindow::ExactZero) => t!("No games match."),
            Self::Window(PopupWindow::EmptyWindow) => t!("No results on this page."),
            Self::Window(PopupWindow::PlatformUnknown) | Self::ContentUnknown =>
                t!("Some search results are unavailable"),
            Self::ContentFiltered => t!("Matching games are hidden by your content preferences."),
        }
    }
}

fn popup_rows(page: &PopupSearchPage, mut allowed: impl FnMut(u32) -> Option<bool>) -> (Vec<Item>, PopupStatus) {
    let mut shown = Vec::new();
    let mut checked = 0;
    let mut filtered = false;
    let mut unresolved = false;
    for item in &page.items {
        let id = item.app_id;
        if id == 0 {
            continue;
        }
        match allowed(id) {
            Some(false) => {
                filtered = true;
                continue;
            }
            Some(true) if !shown.iter().any(|row: &Item| row.app_id == id) => shown.push(item.clone()),
            Some(true) => {}
            None => unresolved = true,
        }
        checked += 1;
        if checked == SHOWN {
            break;
        }
    }
    let status = if unresolved {
        PopupStatus::ContentUnknown
    } else if page.empty == PopupWindow::PlatformUnknown {
        PopupStatus::Window(page.empty)
    } else if filtered {
        PopupStatus::ContentFiltered
    } else {
        PopupStatus::Window(page.empty)
    };
    (shown, status)
}

impl Store {
    // Failed reads remain terminal in this unshared query/platform slot.
    fn suggestions_for(&mut self, q: &str, now: f64) -> (Vec<Item>, PopupStatus) {
        if self.suggest.prepare(q, now, true) {
            let (api, qq) = (self.api.clone(), q.to_owned());
            self.suggest.slot = Some(self.fetch(async move { api.popup_search(&qq).await }));
        }
        let Some(slot) = self.suggest.slot.clone() else {
            let delay = (PAUSE - (now - self.suggest.since)).clamp(0.0, PAUSE);
            self.egui.request_repaint_after(std::time::Duration::from_secs_f64(delay + 0.02));
            return (Vec::new(), PopupStatus::Pending);
        };
        let result = slot.lock().unwrap();
        let page = match &*result {
            Load::Loading => return (Vec::new(), PopupStatus::Pending),
            Load::Failed(_) => return (Vec::new(), PopupStatus::TransportFailed),
            Load::Ready(page) => page,
        };
        let (rows, status) = popup_rows(page, |id| {
            // Keep the existing descriptor budget. Never expose unknown art
            // under a filter or requeue the same missing rating every frame.
            let descriptor = if self.hidden.is_empty() {
                Some(true)
            } else if self.suggest.rated.contains(&id) && !self.ratings.lock().unwrap().contains_key(&id) {
                None
            } else {
                let allowed = self.safe(id);
                if allowed.is_none() {
                    self.suggest.rated.push(id);
                }
                allowed
            };
            match (descriptor, self.recommendation_tag_visible(id)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }
        });
        // Store::page flushes pending ratings once after drawing.
        if rows.is_empty() && status == PopupStatus::ContentUnknown
            && (!self.ratings_pending.is_empty() || *self.ratings_busy.lock().unwrap())
        {
            return (rows, PopupStatus::Pending);
        }
        (rows, status)
    }

    pub(super) fn search_box(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, width: f32) {
        let now = ui.input(|i| i.time);
        let focused = ui.input(|i| i.focused) && self.suggest.field.is_some_and(|id| ui.memory(|m| m.has_focus(id)));
        let online = ctx.state.online();
        let before = self.bar_query.clone();
        let ime = focused && ui.input(|i| self.suggest.ime(&i.events, &before));
        let key = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        if ime {
            key(egui::Key::Enter);
        }
        let arrows = focused && self.suggest.open && online && !ime && before.trim().chars().nth(1).is_some();
        let down = arrows && key(egui::Key::ArrowDown);
        let up = arrows && key(egui::Key::ArrowUp);
        let r = w::search(ui, t, &mut self.bar_query, t!("Search the store"), width);
        let ime = ime || (!focused && (r.has_focus() || r.lost_focus()) && ui.input(|i| self.suggest.ime(&i.events, &before)));
        self.suggest.field = Some(r.id);
        let changed = self.bar_query != before;
        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape) || !i.focused);
        if escape || (!r.has_focus() && !r.lost_focus() && self.suggest.pressed.is_none()) {
            self.suggest.close(&mut self.bar_query);
            return;
        }
        if changed || r.gained_focus() {
            self.suggest.sel = None;
            self.suggest.open = true;
        }
        if ime || self.suggest.preedit.is_some() {
            if !r.has_focus() {
                self.suggest.close(&mut self.bar_query);
            } else if self.suggest.preedit.is_none() {
                ui.input(|i| self.suggest.record_ime_commit(&i.events, &self.bar_query, now, online));
                ui.ctx().request_repaint();
            }
            return;
        }
        if !self.suggest.open {
            return;
        }
        let q = self.bar_query.trim().to_owned();
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if !online || q.chars().nth(1).is_none() {
            self.suggest.prepare("", now, false);
            if !online && !q.is_empty() {
                if r.has_focus() {
                    egui::Area::new(egui::Id::unique("offline-store-search"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(r.rect.left_bottom())
                        .show(ui.ctx(), |ui| {
                            egui::Frame::popup(ui.style()).show(ui, |ui| {
                                ui.set_max_width(width);
                                ui.label(w::text(t!("Offline. Connect to search the store."), 13.0, t.text));
                            });
                        });
                }
                if enter {
                    ctx.toast(t!("Offline. Connect to search the store."));
                }
            } else if enter && !q.is_empty() {
                self.start_search(q);
            }
            return;
        }
        let prior = self.suggest.sel;
        if enter && (changed || prior.is_none()) {
            self.start_search(q);
            return;
        }
        self.prepare_recommendation_view(ctx);
        let (items, status) = self.suggestions_for(&q, now);
        let drift = self.suggest.rows_changed(items.iter().map(|item| item.app_id));
        if !changed && !drift {
            if down {
                self.suggest.sel = Some(next_row(self.suggest.sel, items.len() + 1));
            }
            if up {
                self.suggest.sel = prev_row(self.suggest.sel);
            }
        }
        if enter && (drift || prior.is_some_and(|n| n > items.len())) {
            r.request_focus();
            return;
        }
        let pick = if enter {
            Some(self.suggest.sel.unwrap_or(items.len()))
        } else {
            let (clicked, pressed) = suggestion_popup(ui.ctx(), t, r.rect, &q, &items, status.label(), &mut self.suggest.sel,
                down || up || drift);
            self.suggest
                .pointer_pick(clicked, pressed, ui.input(|i| i.pointer.primary_pressed()), !drift && !changed)
        };
        if let Some(index) = pick {
            if let Some(item) = items.get(index) {
                self.prepare_recommendation_view(ctx);
                if self.recommendation_visibility(item.app_id) != Some(true) {
                    r.request_focus();
                    return;
                }
                self.bar_query.clear();
                self.open(View::App(item.app_id));
            } else if index == items.len() {
                self.start_search(q);
            }
        } else if !r.has_focus() && self.suggest.pressed.is_none() {
            self.suggest.close(&mut self.bar_query);
        }
    }
}

pub(crate) fn next_row(sel: Option<usize>, rows: usize) -> usize {
    sel.map_or(0, |i| (i + 1).min(rows.saturating_sub(1)))
}

pub(crate) fn prev_row(sel: Option<usize>) -> Option<usize> {
    sel.and_then(|i| i.checked_sub(1))
}

// Reserve the frame, screen inset and gap. On a scaled handheld display the
// eight results plus the final search row may be taller than the viewport.
fn suggestion_room(above: f32, below: f32) -> (bool, f32) {
    let up = below < 160.0 && above > below;
    let room = if up { above } else { below };
    (up, (room - 28.0).max(1.0))
}

/// The dropdown by the Store search box (`anchor`): one row per game, then
/// "See all results for …". Kept inside the window. Returns a clicked row and
/// the pressed row so a release cannot activate a replacement suggestion.
fn suggestion_popup(ctx: &egui::Context, t: &Theme, anchor: Rect, query: &str, items: &[Item], status: &str, sel: &mut Option<usize>, reveal: bool) -> (Option<usize>, Option<usize>) {
    let screen = ctx.content_rect();
    let (above, height) = suggestion_room(anchor.top() - screen.top(), screen.bottom() - anchor.bottom());
    let width = anchor.width().max(380.0).min((screen.width() - 30.0).max(160.0));
    let x = anchor.left().min(screen.right() - width - 22.0).max(screen.left() + 8.0);
    let target = reveal.then_some(sel.unwrap_or(0));
    let mut clicked = None;
    let mut pressed = None;
    egui::Area::new(egui::Id::unique("store-suggestions"))
        .order(egui::Order::Foreground)
        .pivot(if above { egui::Align2::LEFT_BOTTOM } else { egui::Align2::LEFT_TOP })
        .fixed_pos(pos2(x, if above { anchor.top() - 6.0 } else { anchor.bottom() + 6.0 }))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(t.surface)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(t.corner())
                .inner_margin(Margin::same(6))
                .shadow(egui::Shadow { offset: [0, 6], blur: 16, spread: 0, color: egui::Color32::from_black_alpha(90) })
                .show(ui, |ui| {
                    ui.set_width(width);
                    egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height.min(48.0)).auto_shrink([false, true]).show(ui, |ui| {
                        w::menu_spacing(ui);
                        if items.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(12.0);
                                ui.label(w::text(status, 12.5, t.text_faint));
                            });
                            ui.add_space(4.0);
                        }
                        for (i, item) in items.iter().enumerate() {
                            let r = suggestion_row(ui, t, item, *sel == Some(i));
                            if target == Some(i) { r.scroll_to_me(None); }
                            if r.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                                *sel = Some(i);
                            }
                            if r.is_pointer_button_down_on() { pressed = Some(i); }
                            if r.clicked() {
                                clicked = Some(i);
                            }
                        }
                        let all = items.len();
                        let label = t!("See all results for “{q}”", q = query);
                        let fits = ui.painter().layout_no_wrap(label.clone(), w::font_medium(13.5), t.text).size().x + 52.0 <= ui.available_width();
                        let r = w::menu_row(ui, t, icons::SEARCH, if fits { &label } else { t!("See all results") }, *sel == Some(all));
                        if target == Some(all) { r.scroll_to_me(None); }
                        if r.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                            *sel = Some(all);
                        }
                        if r.is_pointer_button_down_on() { pressed = Some(all); }
                        if r.clicked() {
                            clicked = Some(all);
                        }
                    });
                });
        });
    (clicked, pressed)
}

/// Price display for a search suggestion row: `(label, original, discount)`.
/// Returns `None` when Steam omitted a price (e.g. an unpriced/unreleased app).
fn suggestion_price(price: &store::Price) -> Option<(String, Option<String>, u8)> {
    let amount = price.final_?;
    let label = price.label();
    if label.trim().is_empty() || amount > i64::MAX as u64 {
        return None;
    }
    let original = price.initial.filter(|&n| n > amount && n <= i64::MAX as u64)
        .and_then(|_| price.original_label());
    let discount = if price.currency.trim().is_empty() || price.initial.is_some_and(|n| n > i64::MAX as u64) {
        0
    } else {
        price.discount
    };
    Some((crate::builtin::localized_price_label(&label), original, discount))
}

/// One suggested game: small header capsule, truncated title, and price on the right.
pub(crate) fn suggestion_row(ui: &mut Ui, t: &Theme, item: &Item, selected: bool) -> egui::Response {
    let h = 48.0;
    let width = if ui.is_sizing_pass() { 340.0 } else { ui.available_width().max(160.0) };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || selected, 0.08);
        if hover > 0.0 {
            let fill = if selected { w::active_fill(t) } else { t.surface_hover };
            ui.painter().rect_filled(rect, CornerRadius::same(t.radius.saturating_sub(2).max(4)), fill.gamma_multiply(hover));
        }
        let pic_h = h - 12.0;
        let pic = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - pic_h / 2.0), vec2((pic_h * 460.0 / 215.0).round(), pic_h));
        w::image_or_skeleton(ui, t, pic, &item.header, t.corner_small());
        let text_c = if selected { t.text } else { w::mix(t.text_dim, t.text, 0.65 + 0.35 * hover) };
        let mut right = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(pos2((rect.right() - 150.0).max(pic.right() + 24.0), rect.top()), pos2(rect.right() - 10.0, rect.bottom())))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let price_left = match suggestion_price(&item.price) {
            Some((label, None, 0)) if item.price.final_ == Some(0) => {
                right.label(w::text_medium(label, 13.0, text_c)).rect.left()
            }
            Some((label, original, discount)) => {
                w::price_tag(&mut right, t, &label, original.as_deref(), discount);
                right.min_rect().left()
            }
            None => rect.right() - 10.0,
        };
        let x = pic.right() + 10.0;
        let max_w = (price_left - 10.0 - x).max(16.0);
        let mut job = egui::text::LayoutJob::single_section(item.name.clone(), egui::TextFormat::simple(w::font_medium(13.5), text_c));
        job.wrap = egui::text::TextWrapping { max_width: max_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, text_c);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::{next_row, prev_row, suggestion_price};

    #[test]
    fn keyboard_selection_moves_safely_within_bounds() {
        assert_eq!(next_row(None, 4), 0);
        assert_eq!(next_row(Some(0), 4), 1);
        assert_eq!(next_row(Some(3), 4), 3);
        assert_eq!(prev_row(None), None);
        assert_eq!(prev_row(Some(0)), None);
        assert_eq!(prev_row(Some(2)), Some(1));
    }

    #[test]
    fn suggestion_price_localizes_zero_cent_items_and_keeps_paid_and_discounts_intact() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let unpriced = store::Price::default();
            assert_eq!(suggestion_price(&unpriced), None);

            let free = store::Price {
                initial: Some(0),
                final_: Some(0),
                discount: 0,
                currency: "CNY".into(),
            };
            assert_eq!(suggestion_price(&free), Some(("免费".into(), None, 0)));

            let giveaway = store::Price {
                initial: Some(6800),
                final_: Some(0),
                discount: 100,
                currency: "CNY".into(),
            };
            assert_eq!(
                suggestion_price(&giveaway),
                Some(("免费".into(), Some("¥ 68.00".into()), 100))
            );

            let discounted = store::Price {
                initial: Some(6800),
                final_: Some(3400),
                discount: 50,
                currency: "CNY".into(),
            };
            assert_eq!(
                suggestion_price(&discounted),
                Some(("¥ 34.00".into(), Some("¥ 68.00".into()), 50))
            );
        });
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;
    use super::super::{platform_filter::{popup_source_zero, project_search_window}, platforms::PlatformSelection};
    use std::{collections::HashMap, sync::{Arc, Mutex}};
    use store::query::{PlatformEvidence, SearchPage};

    fn fixture(app_id: u32, price: store::Price) -> Item {
        Item { app_id, name: format!("Fixture {app_id}"), header: String::new(),
            large: None, price, windows: true }
    }

    #[derive(Debug)]
    struct RenderedLabel {
        text: String,
        visible: bool,
    }

    fn frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, dpr: f32,
        time: &mut f64, mut draw: impl FnMut(&mut Ui),
    ) -> Vec<RenderedLabel> {
        let mut labels = Vec::new();
        fn collect(shape: &egui::Shape, clip: Rect, labels: &mut Vec<RenderedLabel>) {
            match shape {
                egui::Shape::Text(t) => {
                    let text = t.galley.text();
                    // A missing capsule can produce a zero-ink, empty TextShape.
                    // It is not a label. Keep all nonempty strings, even clipped
                    // ones, so unexpected quote text still fails the test.
                    if text.is_empty() && t.galley.num_vertices == 0 && t.galley.num_indices == 0 {
                        return;
                    }
                    labels.push(RenderedLabel {
                        text: text.to_owned(),
                        visible: t.galley.num_indices != 0 && clip.intersects(t.visual_bounding_rect()),
                    });
                }
                egui::Shape::Vec(children) => for child in children { collect(child, clip, labels); },
                _ => {}
            }
        }
        // The first frame includes an Area sizing pass. Consume its texture
        // deltas too, then inspect the actual visible frame.
        for _ in 0..2 {
            *time += 0.1;
            let mut raw = egui::RawInput {
                time: Some(*time),
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(345.0, 280.0))),
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| draw(ui));
            textures.finish(&mut out);
            labels.clear();
            for shape in &out.shapes {
                collect(&shape.shape, shape.clip_rect, &mut labels);
            }
        }
        labels
    }

    #[test]
    fn w53_store_suggestion_quote_checks_renderable_amount() {
        for (lang, dpr, iso) in [
            (i18n::Lang::SimplifiedChinese, 1.42, "CNY"),
            (i18n::Lang::English, 1.5, "EUR"),
        ] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut time = 0.0;
                let market = |initial, final_, discount| store::Price {
                    initial, final_, discount, currency: iso.into(),
                };
                let quotes = [
                    (store::Price::default(), None, None, None),
                    (market(Some(1000), None, 0), None, None, None),
                    (store::Price { initial: Some(1000), final_: Some(500), discount: 50,
                        currency: String::new() }, None, None, None),
                    (market(None, Some(500), 0), Some(store::Price::format(500, iso)), None, None),
                    (market(None, Some(0), 0), Some(t!("Free").into()), None, None),
                    (market(Some(1000), Some(500), 50), Some(store::Price::format(500, iso)),
                        Some(store::Price::format(1000, iso)), Some("-50%")),
                    (market(Some(1000), Some(0), 100), Some(t!("Free").into()),
                        Some(store::Price::format(1000, iso)), Some("-100%")),
                    // Replace the market quote in the same renderer and row.
                    (store::Price { initial: None, final_: Some(800), discount: 0,
                        currency: "GBP".into() }, Some("£8.00".into()), None, None),
                    // A visible paid/discounted row cannot lend its quote to a
                    // newer missing or out-of-range amount at the same position.
                    (market(Some(1000), Some(u64::MAX), 50), None, None, None),
                    (store::Price { initial: Some(1000), final_: Some(500), discount: 50,
                        currency: " ".into() }, None, None, None),
                    (market(Some(1000), Some(500), 50), Some(store::Price::format(500, iso)),
                        Some(store::Price::format(1000, iso)), Some("-50%")),
                ];
                for (price, label, original, percent) in quotes {
                    let item = fixture(17, price);
                    let rendered = frame(&ctx, &mut textures, dpr, &mut time, |ui| {
                        let _ = suggestion_row(ui, &Theme::default(), &item, false);
                    });
                    let expected: Vec<_> = label.iter().chain(original.iter()).map(String::as_str)
                        .chain(percent).collect();
                    assert_eq!(rendered.iter().filter(|line| line.visible && line.text == "Fixture 17").count(), 1);
                    for text in &expected {
                        assert_eq!(rendered.iter().filter(|line| line.visible && line.text.as_str() == *text).count(), 1,
                            "{text:?}: {rendered:?}");
                    }
                    assert!(rendered.iter().all(|line| line.text == "Fixture 17" || expected.contains(&line.text.as_str())),
                        "unexpected price label: {rendered:?}");
                }
            });
        }
    }

    fn popup_fixture(total: Option<u64>, ids: &[u32], flags: HashMap<u32, PlatformEvidence>,
        platform: PlatformSelection) -> PopupSearchPage {
        let raw = SearchPage { store_total: total,
            items: ids.iter().map(|&id| fixture(id, store::Price::default())).collect(),
            ..Default::default() };
        let source_zero = popup_source_zero(&raw);
        let (page, unknown) = project_search_window(raw, platform, &flags);
        PopupSearchPage::from_projection(page, source_zero, unknown)
    }

    #[test]
    fn w53_store_popup_keeps_platform_withheld_window_distinct_from_exact_zero() {
        for (lang, dpr) in [(i18n::Lang::SimplifiedChinese, 1.42), (i18n::Lang::English, 1.5)] {
            crate::builtin::with_language(lang, || {
                use PopupStatus::{ContentFiltered, TransportFailed, Window};
                use PopupWindow::{EmptyWindow, ExactZero, PlatformUnknown};
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut time = 0.0;
                let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
                let mut store = Store::new(rt.handle().clone(), ctx.clone());
                store.hidden.clear();
                let win = PlatformEvidence { windows: Some(true), linux: Some(false), ..Default::default() };
                let linux = PlatformEvidence { linux: Some(true), ..Default::default() };
                let os = PlatformSelection::from_mask(4);
                store.set_platform_selection(os);
                let windows: Vec<u32> = (101..151).collect();
                let win_only = popup_fixture(Some(81), &windows, windows.iter().map(|id| (*id, win)).collect(), os);
                let unknown = popup_fixture(Some(1), &[51], HashMap::new(), os);
                let zero = popup_fixture(Some(0), &[], HashMap::new(), os);
                let partial = popup_fixture(Some(4), &[51, 52, 53],
                    HashMap::from([(52, linux), (53, win)]), os);
                let hidden = popup_fixture(Some(1), &[57], HashMap::from([(57, linux)]), os);
                let cases = [
                    (Load::Ready(win_only), Window(EmptyWindow), vec![]),
                    (Load::Ready(unknown), Window(PlatformUnknown), vec![]),
                    (Load::Ready(zero), Window(ExactZero), vec![]),
                    (Load::Failed("offline fixture".into()), TransportFailed, vec![]),
                    (Load::Ready(partial), Window(PlatformUnknown), vec![52]),
                    (Load::Ready(hidden), ContentFiltered, vec![]),
                ];
                // Both the platform selection and the committed query retire
                // the slot. Drive the actual short-popup consumer, no workers.
                store.suggest.prepare("ab", 1.0, true);
                let old = Arc::new(Mutex::new(Load::Loading));
                let weak = Arc::downgrade(&old);
                store.suggest.slot = Some(old.clone());
                store.set_platform_selection(PlatformSelection::from_mask(1));
                store.set_platform_selection(os);
                drop(old);
                assert!(weak.upgrade().is_none());
                assert!(store.suggest.slot.is_none());
                store.suggest.prepare("ab", 2.0, true);
                let old = Arc::new(Mutex::new(Load::Loading));
                store.suggest.slot = Some(old.clone());
                store.suggest.prepare("abc", 2.1, true);
                store.suggest.prepare("ab", 2.2, true);
                *old.lock().unwrap() = Load::Ready(popup_fixture(Some(0), &[], HashMap::new(), os));
                assert!(store.suggest.slot.is_none());
                assert_eq!(store.suggestions_for("ab", 2.25).1, PopupStatus::Pending);

                for (reply, expected, ids) in cases {
                    if expected == ContentFiltered {
                        store.hidden.insert(3);
                        store.ratings.lock().unwrap().insert(57, vec![3]);
                    }
                    store.suggest.slot = Some(Arc::new(Mutex::new(reply)));
                    let (rows, status) = store.suggestions_for("ab", 3.0);
                    assert_eq!(status, expected);
                    assert_eq!(rows.iter().map(|row| row.app_id).collect::<Vec<_>>(), ids);
                    let mut sel = None;
                    let rendered = frame(&ctx, &mut textures, dpr, &mut time, |ui| {
                        let anchor = Rect::from_min_size(pos2(8.0, 6.0), vec2(240.0, 24.0));
                        let _ = suggestion_popup(ui.ctx(), &Theme::default(), anchor, "ab", &rows,
                            status.label(), &mut sel, false);
                    }).into_iter().map(|label| label.text).collect::<Vec<_>>();
                    if rows.is_empty() {
                        assert!(rendered.iter().any(|text| text == expected.label()), "{rendered:?}");
                    } else {
                        assert!(rendered.iter().any(|text| text == "Fixture 52"));
                    }
                    assert!(rendered.iter().all(|text| !text.contains("Fixture 51") && !text.contains("Fixture 53")));
                    let all = t!("See all results");
                    let scoped = t!("See all results for “{q}”", q = "ab");
                    assert!(rendered.iter().any(|text| text == all || text == &scoped), "{rendered:?}");
                }
            });
        }
    }
    #[test]
    fn small_window_keeps_the_suggestion_list_scrollable() {
        let (above, h) = suggestion_room(32.0, 280.0);
        assert!(!above && h + 28.0 <= 280.0 && h < 8.0 * 48.0);
        let (above, h) = suggestion_room(256.0, 64.0);
        assert!(above && h + 28.0 <= 256.0 && h >= 48.0);
    }

    #[test]
    fn old_slot_does_not_revive_after_refining_or_returning() {
        let mut s = Suggest::default();
        assert!(!s.prepare("海风", 0.0, true));
        assert!(!s.prepare("海风", 0.29, true));
        assert!(s.prepare("海风", 0.31, true));
        let old: Shared<PopupSearchPage> = std::sync::Arc::new(std::sync::Mutex::new(Load::Loading));
        s.slot = Some(old.clone());
        assert!(!s.prepare("海风", 1.0, true));
        assert!(!s.prepare("海风岛", 1.1, true));
        assert!(!s.prepare("海风", 1.2, true));
        *old.lock().unwrap() = Load::Ready(PopupSearchPage { items: vec![], empty: PopupWindow::ExactZero });
        assert!(s.slot.is_none());
        assert!(s.prepare("海风", 1.51, true));
        assert!(!s.prepare("海", 1.52, true));
        assert!(!s.prepare("海风", 2.0, false));
        assert!(!s.prepare("海风", 8.0, false));
        assert!(!s.prepare("海风", 8.1, true));
    }

    #[test]
    fn ime_holds_across_idle_frames_and_commit() {
        let mut s = Suggest {
            open: true,
            sel: Some(1),
            ..Suggest::default()
        };
        let pre = egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "hai".into(),
            active_range_chars: None,
        });
        assert!(s.ime(&[pre.clone()], "蓝"));
        assert!(s.ime(&[], "蓝hai"));
        assert!(s.sel.is_none());
        let mut text = String::from("蓝hai");
        s.close(&mut text);
        assert_eq!(text, "蓝");
        assert!(s.ime(&[pre], "蓝"));
        assert!(s.ime(&[egui::Event::Ime(egui::ImeEvent::Commit("海".into()))], "蓝hai"));
        assert!(!s.ime(&[], "蓝海"));
        let mut text = String::from("蓝海");
        s.close(&mut text);
        assert_eq!(text, "蓝海");
    }

    #[test]
    fn replacing_preedit_in_one_batch_does_not_keep_the_cancelled_syllable() {
        let mut s = Suggest::default();
        let pre = |text: &str| egui::Event::Ime(egui::ImeEvent::Preedit {
            text: text.into(), active_range_chars: None,
        });
        assert!(s.ime(&[pre("hai")], "\u{84dd}"));
        assert!(s.ime(&[pre(""), pre("fen")], "\u{84dd}hai"));
        assert!(s.ime(&[], "\u{84dd}fen"));
        let mut text = String::from("\u{84dd}fen");
        s.close(&mut text);
        assert_eq!(text, "\u{84dd}");
    }

    #[test]
    fn w53_consecutive_ime_commits_retire_old_same_text_suggestion_slot() {
        use std::sync::{Arc, Mutex};

        let mut s = Suggest::default();
        let a = "蓝海";
        let b = "远山";
        let pre = |text: &str| egui::Event::Ime(egui::ImeEvent::Preedit {
            text: text.into(), active_range_chars: None,
        });
        let commit = |text: &str| egui::Event::Ime(egui::ImeEvent::Commit(text.into()));
        assert!(!s.prepare(a, 0.0, true));
        let old = Arc::new(Mutex::new(Load::Loading));
        s.slot = Some(old.clone());
        s.shown.push(17);
        s.sel = Some(0);
        s.pressed = Some(0);

        let ime = [pre("shan")];
        assert!(s.ime(&ime, a));
        s.record_ime_commit(&ime, "shan", 0.41, true);
        assert_eq!(s.typed, a);
        assert!(s.slot.as_ref().is_some_and(|slot| Arc::ptr_eq(slot, &old)));
        assert!(s.sel.is_none() && s.pressed.is_none());

        let ime = [commit(b)];
        assert!(s.ime(&ime, "shan"));
        s.record_ime_commit(&ime, b, 0.42, true);
        assert_eq!(s.typed, b);
        assert!(s.slot.is_none() && s.shown.is_empty());

        let ime = [pre("hai")];
        assert!(s.ime(&ime, b));
        s.record_ime_commit(&ime, "hai", 0.43, true);
        let ime = [commit(a)];
        assert!(s.ime(&ime, "hai"));
        s.record_ime_commit(&ime, a, 0.44, true);
        *old.lock().unwrap() = Load::Ready(PopupSearchPage { items: vec![], empty: PopupWindow::ExactZero });
        assert_eq!(s.typed, a);
        assert!(s.slot.is_none());
        assert!(!s.prepare(a, 0.73, true));
        assert!(s.prepare(a, 0.75, true));
    }

    #[test]
    fn changing_ids_disarms_the_same_row_even_with_equal_titles() {
        let mut s = Suggest::default();
        assert!(s.rows_changed([7, 9].into_iter()));
        s.sel = Some(0);
        s.pressed = Some(0);
        assert!(!s.rows_changed([7, 9].into_iter()));
        assert_eq!(s.sel, Some(0));
        assert!(s.rows_changed([9, 7].into_iter()));
        assert!(s.sel.is_none() && s.pressed.is_none());
        s.sel = Some(2);
        assert!(s.rows_changed([].into_iter()));
        assert!(s.sel.is_none());
    }
    #[test]
    fn press_release_requires_the_same_unchanged_row() {
        let mut s = Suggest::default();
        assert_eq!(s.pointer_pick(None, Some(2), true, true), None);
        assert_eq!(s.pointer_pick(Some(2), None, false, true), Some(2));
        assert_eq!(s.pointer_pick(None, Some(2), true, true), None);
        assert_eq!(s.pointer_pick(Some(0), None, false, true), None);
        assert_eq!(s.pointer_pick(Some(1), None, true, false), None);
        assert_eq!(s.pointer_pick(Some(1), None, true, true), Some(1));
    }

    fn assert_preference_reprojection(mut store: Store) {
        use super::super::RecommendationPreference;

        let a = 51;
        let b = 52;
        let denied = 53;
        let unknown = 54;
        store.hidden.insert(3);
        {
            let mut ratings = store.ratings.lock().unwrap();
            ratings.insert(a, vec![]);
            ratings.insert(b, vec![]);
            ratings.insert(denied, vec![3]);
        }
        {
            let mut tags = store.recommendation_item_tags.lock().unwrap();
            tags.insert(a, vec![17]);
            for id in [b, denied, unknown] {
                tags.insert(id, vec![23]);
            }
        }
        assert!(!store.suggest.prepare("ab", 0.0, true));
        store.suggest.rated.push(unknown); // A returned/omitted descriptor is still unknown.
        let original = Arc::new(Mutex::new(Load::Ready(PopupSearchPage {
            empty: PopupWindow::EmptyWindow,
            items: [a, b, denied, unknown].into_iter().map(|id| {
                let mut item = fixture(id, store::Price::default());
                item.name = "same visible title".into();
                item
            }).collect(),
        })));
        store.suggest.slot = Some(original.clone());

        // No preference proof: do not promote an unconfirmed tag or rating.
        store.recommendation_preference = RecommendationPreference::Awaiting;
        let (rows, status) = store.suggestions_for("ab", 1.0);
        assert!(rows.is_empty());
        assert_eq!(status, PopupStatus::ContentUnknown);

        store.recommendation_preference = RecommendationPreference::Known(Arc::from([23]));
        let (rows, _) = store.suggestions_for("ab", 1.01);
        assert_eq!(rows.iter().map(|row| row.app_id).collect::<Vec<_>>(), [a]);
        assert!(store.suggest.rows_changed(rows.iter().map(|row| row.app_id)));
        store.suggest.sel = Some(0);
        assert_eq!(store.suggest.pointer_pick(None, Some(0), false, true), None);

        // Same query and same title at the same row: reproject the existing
        // ranked data, but do not transfer contact/focus to the replacement.
        store.recommendation_preference = RecommendationPreference::Known(Arc::from([17]));
        let (rows, status) = store.suggestions_for("ab", 1.02);
        assert_eq!(status, PopupStatus::ContentUnknown);
        assert_eq!(rows.iter().map(|row| row.app_id).collect::<Vec<_>>(), [b]);
        assert!(Arc::ptr_eq(store.suggest.slot.as_ref().unwrap(), &original));
        let drift = store.suggest.rows_changed(rows.iter().map(|row| row.app_id));
        assert!(drift && store.suggest.sel.is_none());
        assert_eq!(store.suggest.pointer_pick(Some(0), None, false, !drift), None);
        assert_eq!(store.suggest.pointer_pick(None, Some(0), false, true), None);
        assert_eq!(store.suggest.pointer_pick(Some(0), None, false, true), Some(0));

        // Even a fast round trip before the debounce cannot recover the
        // previously ranked slot with the current preference or the old press.
        assert!(!store.suggest.prepare("abc", 1.1, true));
        assert!(!store.suggest.prepare("ab", 1.2, true));
        let (rows, status) = store.suggestions_for("ab", 1.25);
        assert!(rows.is_empty() && store.suggest.slot.is_none());
        assert_eq!(status, PopupStatus::Pending);
    }

    #[test]
    fn w53_popup_same_query_reprojects_preferences_without_inheriting_old_contact() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert_preference_reprojection(Store::new(rt.handle().clone(), egui::Context::default()));
    }
}
