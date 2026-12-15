//! A game's reviews in a window, shared by the library and the store: what
//! players say (Steam's review feed with polarity, sort, time-window and
//! language filters), and your own review, which you can write, edit or delete.
//! Filter controls adapted from upstream work by `madonchik123` (PR #74 `be8d333`).

use client::Command;
use std::sync::Arc;
use egui::{Align, Layout, Margin, Ui, vec2};
use extensions::Ctx;
use i18n::t;
use model::{AppId, ReviewFilter, ReviewKind, ReviewOrder, ReviewWindow as TimeWindow};
use ui::{Theme, icons, widgets as w};

/// Steam's limits for a review's text.
const MAX_LEN: usize = 8000;

// Do not let egui undo history follow another draft or login.
fn next_editor() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub struct ReviewWindow {
    pub app: AppId,
    name: String,
    /// The game is on the account (Steam only takes reviews of owned games).
    owned: bool,
    filter: ReviewFilter,
    /// The editor is open (always, when you haven't written one yet).
    editing: bool,
    text: String,
    recommended: Option<bool>,
    public: Option<bool>,
    allow_comments: Option<bool>,
    owner: model::SteamId,
    editor_id: u64,
    seed: bool,
    waiting: bool,
    ticket: Option<Arc<()>>,
    pending: Option<(Arc<()>, bool)>,
    confirm_delete: bool,
    /// Long reviews unfolded.
    expanded: std::collections::BTreeSet<String>,
    loaded: bool,
}

impl ReviewWindow {
    /// `write`: open with the editor ready (the store's "Write a review").
    pub fn new(app: AppId, name: &str, owned: bool, write: bool) -> Self {
        Self::with_filter(app, name, owned, write, ReviewFilter::default())
    }

    /// Open with a specific review filter selected (used by Store game page chips).
    pub fn with_filter(app: AppId, name: &str, owned: bool, write: bool, filter: ReviewFilter) -> Self {
        Self {
            app,
            name: name.to_string(),
            owned,
            filter,
            editing: write,
            text: String::new(),
            recommended: None,
            public: None,
            allow_comments: None,
            owner: 0,
            editor_id: next_editor(),
            seed: write && owned,
            waiting: false,
            ticket: None,
            pending: None,
            confirm_delete: false,
            expanded: Default::default(),
            loaded: false,
        }
    }

    fn language(&self) -> String {
        i18n::language().steam_name().to_string()
    }

    fn load(&mut self, ctx: &mut Ctx) {
        if ctx.state.account != "demo" {
            ctx.send(Command::LoadAppReviews { app_id: self.app, language: self.language(), cursor: None, filter: self.filter });
        }
        if self.owned && ctx.state.online() && self.owner != 0 && ctx.state.account != "demo" {
            self.waiting = true;
            self.ticket = None;
            ctx.send(Command::LoadMyReview { app_id: self.app });
        }
        self.loaded = true;
    }

    /// Look up cached reviews for `self.filter`; in `--demo` mode, filter and sort
    /// the seeded baseline reviews locally so every filter stays responsive offline.
    fn visible_reviews(&self, ctx: &Ctx) -> Option<Result<model::AppReviews, String>> {
        if let Some(res) = ctx.state.app_reviews.get(&(self.app, self.filter)) {
            return Some(res.clone());
        }
        if ctx.state.account != "demo" {
            return None;
        }
        let base = ctx.state.app_reviews.get(&(self.app, ReviewFilter::default()))?;
        Some(base.clone().map(|mut r| {
            r.items = filter_demo_reviews(&r.items, self.filter);
            r
        }))
    }

    fn discard(&mut self) {
        self.editing = false;
        self.text.clear();
        self.recommended = None;
        self.public = None;
        self.allow_comments = None;
        self.confirm_delete = false;
        self.editor_id = next_editor();
    }

    // UserReview has neither setting. Even an apparently new post can
    // replace an existing review, so never infer either value from the feed.
    fn posting_options(&self) -> Option<(bool, bool, bool)> {
        Some((self.recommended?, self.public?, self.allow_comments?))
    }

    fn begin(&mut self, delete: bool) -> Option<(Arc<()>, Arc<()>)> {
        if self.pending.is_some() || !self.owned || self.owner == 0 || self.confirm_delete != delete {
            return None;
        }
        if !delete && (!self.editing || self.posting_options().is_none() || self.text.trim().is_empty()
            || self.text.chars().count() > MAX_LEN) {
            return None;
        }
        let ticket = self.ticket.take()?;
        let request = Arc::new(());
        self.pending = Some((request.clone(), delete));
        Some((ticket, request))
    }

    fn matches_request(&self, request: &Arc<()>, delete: bool) -> bool {
        self.pending.as_ref().is_some_and(|(id, kind)| *kind == delete && Arc::ptr_eq(id, request))
    }

    fn disconnect(&mut self) {
        self.public = None;
        self.allow_comments = None;
        self.loaded = false;
        self.waiting = false;
        self.ticket = None;
        self.confirm_delete = false;
        self.pending = None;
    }

    pub fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        use client::Event;
        match event {
            Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::ConnectionError { .. } => {
                *self = Self::new(0, "", false, false);
            }
            Event::LoggedIn { steam_id, .. } if self.owner != *steam_id => {
                *self = Self::new(0, "", false, false);
            }
            Event::LoggedIn { .. } => self.disconnect(),
            Event::Link(link) if *link != client::Link::Online => {
                if self.pending.is_some() {
                    ctx.toast(t!("Review change not confirmed. Check again after reconnecting."));
                }
                self.disconnect();
            }
            Event::MyReview { app_id, ticket, result } if *app_id == self.app
                && self.owner == ctx.state.steam_id && self.owned && self.pending.is_none() => {
                self.waiting = false;
                self.confirm_delete = false;
                self.public = None;
                self.allow_comments = None;
                self.ticket = result.is_ok().then(|| ticket.clone());
                if self.seed {
                    if let Ok(review) = result {
                        if let Some(r) = review {
                            self.text = r.text.clone();
                            self.recommended = Some(r.recommended);
                        }
                        self.seed = false;
                    }
                }
            }
            Event::ReviewSaved { app_id, request, deleted, result } if *app_id == self.app
                && self.owner == ctx.state.steam_id => {
                if !self.matches_request(request, *deleted) {
                    // A second view can share a read, never a completion.
                    if self.pending.is_none() && (result.is_ok() || self.waiting) {
                        self.disconnect();
                    }
                    return;
                }
                self.disconnect();
                match result {
                    Ok(()) => {
                        self.discard();
                        ctx.toast(if *deleted { t!("Review deletion requested. Check your review again.") } else { t!("Review posted") });
                    }
                    Err(e) if *deleted => ctx.toast(t!("Couldn't delete the review: {error}", error = i18n::tr_dyn(e))),
                    Err(e) => ctx.toast(t!("Couldn't save the review: {error}", error = i18n::tr_dyn(e))),
                }
            }
            _ => {}
        }
    }

    /// Draw the window; returns false once it's closed.
    pub fn show(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) -> bool {
        if self.app == 0 || (self.owner != 0 && self.owner != ctx.state.steam_id) { return false; }
        self.owner = ctx.state.steam_id;
        if !self.loaded {
            self.load(ctx);
        }
        let mut open = true;
        // A modal like the app's other dialogs, sized to the window every frame.
        let screen = ui.ctx().content_rect();
        // Big: most of the window, so long reviews are easy to read.
        let width = (screen.width() - 120.0).clamp(360.0, 920.0);
        let height = (screen.height() - 240.0).max(280.0);
        w::modal(ui.ctx(), egui::Id::unique(("reviews", self.app))).show(ui.ctx(), |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Reviews: {name}", name = self.name.clone()), 18.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                        open = false;
                    }
                });
            });
            if !open { return; }
            ui.add_space(6.0);
            self.summary(ui, t, ctx);
            ui.add_space(10.0);
            egui::ScrollArea::vertical().min_scrolled_height(height).max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                self.mine(ui, t, ctx);
                ui.add_space(14.0);
                self.list(ui, t, ctx);
            });
        });
        if !self.confirm_delete && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        if open { self.delete_dialog(ui, t, ctx); }
        open
    }

    fn summary(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let reviews = self.visible_reviews(ctx).and_then(|r| r.ok());
        let before = self.filter;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            w::segmented(ui, t, &mut self.filter.kind, &[(ReviewKind::All, t!("All reviews")), (ReviewKind::Positive, t!("Positive|review")), (ReviewKind::Negative, t!("Negative|review"))]);
            w::segmented(ui, t, &mut self.filter.all_languages, &[(false, t!("Your language")), (true, t!("All languages"))]);
            egui::ComboBox::from_id_salt(("reviews-order", self.app))
                .selected_text(order_label(self.filter.order))
                .show_ui(ui, |ui| {
                    for o in [ReviewOrder::Helpful, ReviewOrder::Recent, ReviewOrder::Funny] {
                        ui.selectable_value(&mut self.filter.order, o, order_label(o));
                    }
                });
            if self.filter.order == ReviewOrder::Helpful {
                egui::ComboBox::from_id_salt(("reviews-window", self.app))
                    .selected_text(window_label(self.filter.window))
                    .show_ui(ui, |ui| {
                        for win in [
                            TimeWindow::AllTime,
                            TimeWindow::Day,
                            TimeWindow::Week,
                            TimeWindow::Month,
                            TimeWindow::ThreeMonths,
                            TimeWindow::SixMonths,
                            TimeWindow::Year,
                        ] {
                            ui.selectable_value(&mut self.filter.window, win, window_label(win));
                        }
                    });
            }
        });
        if before != self.filter && ctx.state.account != "demo" {
            ctx.send(Command::LoadAppReviews { app_id: self.app, language: self.language(), cursor: None, filter: self.filter });
        }
        if let Some(r) = reviews.filter(|r| r.total > 0) {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let pct = u64::from(r.positive) * 100 / (u64::from(r.positive) + u64::from(r.negative)).max(1);
                let color = if pct >= 70 { t.play } else if pct >= 40 { t.away } else { t.danger };
                ui.label(w::text_semibold(capitalized(&i18n::tr_dyn(&r.label)), 15.0, color));
                ui.label(w::text(t!("{pct}% of {n} reviews are positive", pct = pct, n = r.total), 13.0, t.text_dim));
            });
        }
    }

    /// Your review, or the editor.
    fn mine(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        ui.label(w::caption_text(t, t!("YOUR REVIEW")));
        ui.add_space(4.0);
        if !self.owned {
            ui.label(w::text(t!("You can review games that are in your library."), 13.0, t.text_faint));
            return;
        }
        if !ctx.state.online() || self.owner == 0 || ctx.state.account == "demo" {
            ui.label(w::text(t!("Offline"), 13.0, t.text_faint));
            return;
        }
        if let Some((_, delete)) = &self.pending {
            w::loading(ui, t, if *delete { t!("Deleting…") } else { t!("Posting…") });
            return;
        }
        let mine = if self.waiting { None } else { ctx.state.my_reviews.get(&self.app).cloned() };
        let existing = match &mine {
            None => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0).color(t.accent));
                    ui.label(w::text(t!("Looking for your review…"), 12.5, t.text_faint));
                });
                return;
            }
            Some(Err(e)) => {
                ui.label(w::text(t!("Couldn't check for your review: {error}", error = i18n::tr_dyn(e)), 12.5, t.danger));
                if w::button(ui, t, None, t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.loaded = false;
                }
                return;
            }
            Some(Ok(r)) => r.clone(),
        };
        if let (Some(r), false) = (&existing, self.editing) {
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (icon, label, color) = if r.recommended { (icons::THUMBS_UP, t!("Recommends it"), t.play) } else { (icons::THUMBS_DOWN, t!("Doesn't recommend it"), t.danger) };
                    ui.label(w::text(format!("{icon}  {label}"), 14.0, color));
                    ui.label(w::text(&r.posted, 12.0, t.text_faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::TRASH), t!("Delete review"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            self.confirm_delete = true;
                        }
                        if w::button(ui, t, Some(icons::NOTE), t!("Edit review"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            self.editing = true;
                            self.text = r.text.clone();
                            self.recommended = Some(r.recommended);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(&r.text, 13.5, t.text)).wrap());
            });
            return;
        }
        if existing.is_none() && !self.editing {
            ui.horizontal(|ui| {
                ui.label(w::text(t!("You haven't reviewed this game yet."), 13.0, t.text_dim));
                if w::button(ui, t, Some(icons::NOTE), t!("Write a review"), w::Kind::Primary, w::Size::Sm).clicked() {
                    self.editing = true;
                }
            });
            return;
        }
        self.editor(ui, t, ctx, existing.is_some());
    }

    fn editor(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, editing_existing: bool) {
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::text_semibold(t!("Do you recommend {name}?", name = self.name.clone()), 14.0, t.text));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for (value, icon, label) in [(true, icons::THUMBS_UP, t!("Yes")), (false, icons::THUMBS_DOWN, t!("No"))] {
                    let on = self.recommended == Some(value);
                    let kind = if on { w::Kind::Primary } else { w::Kind::Secondary };
                    if w::button(ui, t, Some(icon), label, kind, w::Size::Md).clicked() {
                        self.recommended = Some(value);
                    }
                }
            });
            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::multiline(&mut self.text)
                    .id(egui::Id::unique(("review-editor", self.editor_id)))
                    .hint_text(t!("What did you like or dislike? What should other players know?"))
                    .desired_rows(7)
                    .desired_width(f32::INFINITY)
                    .char_limit(MAX_LEN)
                    .margin(vec2(10.0, 8.0)),
            );
            if editing_existing {
                ui.add(egui::Label::new(w::text(t!("Previous settings are unavailable. Choose whether to make this review public and allow comments."), 13.0, t.text_dim)).wrap());
            }
            let choices = [(Some(true), t!("Yes")), (Some(false), t!("No"))];
            ui.horizontal_wrapped(|ui| {
                ui.label(w::text(t!("Public"), 13.0, t.text));
                w::segmented(ui, t, &mut self.public, &choices);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(w::text(t!("Allow comments"), 13.0, t.text));
                w::segmented(ui, t, &mut self.allow_comments, &choices);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(w::text(format!("{} / {MAX_LEN}", self.text.chars().count()), 11.5, t.text_faint));
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ready = !ui.input(|i| i.key_pressed(egui::Key::Escape)) && self.posting_options().is_some() && !self.text.trim().is_empty() && self.ticket.is_some() && self.text.chars().count() <= MAX_LEN;
                let label = if editing_existing { t!("Update review") } else { t!("Post review") };
                let post = ui.add_enabled_ui(ready, |ui| w::button(ui, t, Some(icons::SEND), label, w::Kind::Primary, w::Size::Md)).inner.clicked();
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked() {
                    self.discard();
                } else if ready && post {
                    let Some((recommended, public, allow_comments)) = self.posting_options() else { return };
                    let Some((ticket, request)) = self.begin(false) else { return };
                    ctx.send(Command::PostReview {
                        ticket, request,
                        app_id: self.app,
                        text: self.text.trim().to_string(),
                        recommended, public, allow_comments,
                        language: i18n::language().steam_name().to_string(),
                    });
                }
            });
        });
    }

    /// What players say, filtered and sorted according to `self.filter`.
    fn list(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        ui.label(w::caption_text(t, t!("WHAT PLAYERS SAY")));
        ui.add_space(4.0);
        let Some(result) = self.visible_reviews(ctx) else {
            w::loading(ui, t, t!("Loading reviews…"));
            return;
        };
        let reviews = match result {
            Ok(r) => r,
            Err(e) => {
                ui.label(w::text(i18n::tr_dyn(&e), 13.0, t.danger));
                return;
            }
        };
        if reviews.items.is_empty() {
            let msg = if self.filter == ReviewFilter::default() { t!("No reviews in this language yet.") } else { t!("No reviews match these filters.") };
            ui.label(w::text(msg, 13.0, t.text_faint));
            return;
        }
        for r in &reviews.items {
            w::card(t).inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (icon, label, color) = if r.recommended { (icons::THUMBS_UP, t!("Recommends it"), t.play) } else { (icons::THUMBS_DOWN, t!("Doesn't recommend it"), t.danger) };
                    ui.label(w::text(format!("{icon}  {label}"), 13.5, color));
                    let hours = format!("{:.1}", r.minutes_played as f64 / 60.0);
                    ui.label(w::text(t!("{hours} hrs on record", hours = hours), 12.0, t.text_dim));
                    if r.early_access {
                        ui.label(w::text(t!("Early Access review"), 11.5, t.away));
                    }
                    if r.free {
                        ui.label(w::text(t!("Got it free"), 11.5, t.text_faint));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(w::text(ui::ago(r.created), 11.5, t.text_faint));
                    });
                });
                let long = r.text.chars().count() > 600;
                let open = self.expanded.contains(&r.id);
                let text = if long && !open { format!("{}…", r.text.chars().take(600).collect::<String>()) } else { r.text.clone() };
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(text, 14.5, t.text)).wrap());
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if long && w::button(ui, t, None, if open { t!("Show less") } else { t!("Read more") }, w::Kind::Ghost, w::Size::Sm).clicked() {
                        if open {
                            self.expanded.remove(&r.id);
                        } else {
                            self.expanded.insert(r.id.clone());
                        }
                    }
                    if r.helpful > 0 {
                        ui.label(w::text(t!("{n} people found this helpful", n = r.helpful), 11.5, t.text_faint));
                    }
                });
            });
            ui.add_space(6.0);
        }
        if let Some(cursor) = reviews.cursor.clone().filter(|_| reviews.items.len() < reviews.total as usize) {
            ui.vertical_centered(|ui| {
                if w::button(ui, t, Some(icons::CARET_DOWN), t!("More reviews"), w::Kind::Secondary, w::Size::Md).clicked() {
                    ctx.send(Command::LoadAppReviews { app_id: self.app, language: self.language(), cursor: Some(cursor), filter: self.filter });
                }
            });
        }
    }

    fn delete_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if !self.confirm_delete {
            return;
        }
        let mut close = false;
        w::modal(ui.ctx(), egui::Id::unique(("review-delete", self.app))).show(ui.ctx(), |ui| {
            ui.set_width(400.0);
            ui.label(w::text(icons::TRASH, 28.0, t.danger));
            ui.label(w::text_bold(t!("Delete your review?"), 18.0, t.text));
            ui.add(egui::Label::new(w::text(t!("Its votes and comments are deleted with it."), 13.0, t.text_dim)).wrap());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let delete = w::button(ui, t, Some(icons::TRASH), t!("Delete review"), w::Kind::Danger, w::Size::Md).clicked();
                let cancel = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked();
                if delete && !cancel && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    if let Some((ticket, request)) = self.begin(true) {
                        ctx.send(Command::DeleteReview { app_id: self.app, ticket, request });
                    }
                }
                close = delete || cancel;
            });
        });
        if close || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.confirm_delete = false;
        }
    }
}

/// Steam's score labels come in the reader's language, sometimes lower
/// case ("très positives"): start them with a capital.
fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn order_label(order: ReviewOrder) -> &'static str {
    match order {
        ReviewOrder::Helpful => t!("Most helpful"),
        ReviewOrder::Recent => t!("Most recent"),
        ReviewOrder::Funny => t!("Funniest"),
    }
}

fn window_label(window: TimeWindow) -> &'static str {
    match window {
        TimeWindow::AllTime => t!("All time"),
        TimeWindow::Day => t!("Today"),
        TimeWindow::Week => t!("This week"),
        TimeWindow::Month => t!("This month"),
        TimeWindow::ThreeMonths => t!("Past 3 months"),
        TimeWindow::SixMonths => t!("Past 6 months"),
        TimeWindow::Year => t!("This year"),
    }
}

fn filter_demo_reviews(items: &[model::AppReview], filter: ReviewFilter) -> Vec<model::AppReview> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let cutoff = match (filter.order, filter.window) {
        (ReviewOrder::Helpful, TimeWindow::Day) => now.saturating_sub(86_400),
        (ReviewOrder::Helpful, TimeWindow::Week) => now.saturating_sub(86_400 * 7),
        (ReviewOrder::Helpful, TimeWindow::Month) => now.saturating_sub(86_400 * 30),
        (ReviewOrder::Helpful, TimeWindow::ThreeMonths) => now.saturating_sub(86_400 * 90),
        (ReviewOrder::Helpful, TimeWindow::SixMonths) => now.saturating_sub(86_400 * 180),
        (ReviewOrder::Helpful, TimeWindow::Year) => now.saturating_sub(86_400 * 365),
        _ => 0,
    };
    let mut out: Vec<model::AppReview> = items
        .iter()
        .filter(|r| match filter.kind {
            ReviewKind::All => true,
            ReviewKind::Positive => r.recommended,
            ReviewKind::Negative => !r.recommended,
        })
        .filter(|r| r.created >= cutoff)
        .cloned()
        .collect();
    match filter.order {
        ReviewOrder::Helpful => out.sort_by_key(|r| std::cmp::Reverse(r.helpful)),
        ReviewOrder::Recent => out.sort_by_key(|r| std::cmp::Reverse(r.created)),
        ReviewOrder::Funny => out.sort_by_key(|r| std::cmp::Reverse(r.funny)),
    }
    out
}

#[cfg(test)]
mod review_editor_tests {
    use super::*;

    #[test]
    fn review_needs_both_explicit_choices_before_using_the_ticket() {
        for public in [None, Some(false), Some(true)] {
            for comments in [None, Some(false), Some(true)] {
                let mut w = ReviewWindow::new(17, "Fixture", true, true);
                w.owner = 1;
                w.ticket = Some(Arc::new(()));
                w.text = "fixture".into();
                w.recommended = Some(false);
                assert_eq!((w.public, w.allow_comments), (None, None));
                w.public = public;
                w.allow_comments = comments;
                let expected = public.zip(comments).map(|(p, c)| (false, p, c));
                assert_eq!(w.posting_options(), expected);
                assert_eq!(w.begin(false).is_some(), expected.is_some());
                assert_eq!(w.ticket.is_some(), expected.is_none());
                w.discard();
                assert_eq!((w.public, w.allow_comments), (None, None));
            }
        }
    }

    #[test]
    fn review_cancel_reconnect_and_late_replies() {
        let mut w = ReviewWindow::new(17, "Fixture", true, true);
        w.owner = 1;
        w.text = "draft".into();
        w.recommended = Some(false);
        assert!(w.begin(false).is_none());
        w.ticket = Some(Arc::new(()));
        assert!(w.begin(true).is_none());
        w.public = Some(false);
        w.allow_comments = Some(true);
        let (_, old) = w.begin(false).unwrap();
        assert!(w.begin(false).is_none());
        assert!(!w.matches_request(&old, true));
        w.disconnect();
        assert_eq!(w.text, "draft");
        assert!(w.begin(false).is_none());
        w.ticket = Some(Arc::new(()));
        assert!(w.begin(false).is_none());
        w.public = Some(true);
        w.allow_comments = Some(false);
        let (_, new) = w.begin(false).unwrap();
        assert!(!w.matches_request(&old, false));
        assert!(w.matches_request(&new, false));
        w.disconnect();
        let id = w.editor_id;
        w.discard();
        assert_ne!(id, w.editor_id);
        assert!(!w.editing && w.text.is_empty() && w.recommended.is_none());
        w.ticket = Some(Arc::new(()));
        assert!(w.begin(true).is_none());
        w.confirm_delete = true;
        assert!(w.begin(true).is_some());
        assert!(w.begin(true).is_none());
    }
}
