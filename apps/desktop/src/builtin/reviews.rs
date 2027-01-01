//! A game's reviews in a window, shared by the library and the store: what
//! players say (Steam's review feed with polarity, sort, time-window and
//! language filters), and your own review, which you can write, edit or delete.
//! Filter controls adapted from upstream work by `madonchik123` (PR #74 `be8d333`).

use client::Command;
use std::{collections::HashSet, sync::{Arc, Weak}};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ReviewVisit {
    app: AppId,
    owner: model::SteamId,
    login: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FeedVisit {
    review: ReviewVisit,
    language: String,
    filter: ReviewFilter,
}

#[derive(Default)]
struct ReviewHistory {
    visit: Option<FeedVisit>,
    // Only this view owns the strong token. Other feeds and retired requests
    // cannot contribute to this history, even after returning to the same filter.
    in_flight: Option<(Option<String>, Arc<()>)>,
    current: Option<model::AppReviews>,
    error: Option<String>,
    ids: HashSet<String>,
    consumed_cursors: HashSet<String>,
}

impl ReviewHistory {
    fn select(&mut self, visit: FeedVisit) -> bool {
        if self.visit.as_ref() == Some(&visit) {
            return false;
        }
        *self = Self { visit: Some(visit), ..Self::default() };
        true
    }

    fn next_cursor(&self) -> Option<&str> {
        let page = self.current.as_ref()?;
        page.cursor.as_deref().filter(|cursor| {
            !self.consumed_cursors.contains(*cursor)
                && (page.total == 0 || page.items.len() < page.total as usize)
        })
    }

    fn request(&mut self, cursor: Option<String>) -> Option<Command> {
        let visit = self.visit.as_ref()?;
        if self.in_flight.is_some()
            || match cursor.as_deref() {
                Some(next) => self.next_cursor() != Some(next),
                None => self.current.is_some(),
            }
        {
            return None;
        }
        let request = Arc::new(());
        let receipt = Arc::downgrade(&request);
        self.in_flight = Some((cursor.clone(), request));
        self.error = None;
        Some(Command::LoadAppReviewsScoped {
            app_id: visit.review.app,
            language: visit.language.clone(),
            cursor,
            filter: visit.filter,
            request: receipt,
        })
    }

    fn receive(
        &mut self,
        now: &FeedVisit,
        receipt: &Weak<()>,
        result: &Result<model::AppReviews, String>,
    ) {
        if self.visit.as_ref() != Some(now)
            || !self.in_flight.as_ref().is_some_and(|(_, request)| receipt.ptr_eq(&Arc::downgrade(request)))
        {
            return;
        }
        let (requested, _) = self.in_flight.take().expect("checked in-flight review read");
        let page = match result {
            Ok(page) => page,
            Err(reason) => {
                self.error = Some(reason.clone());
                return;
            }
        };
        if let Some(cursor) = requested {
            if self.next_cursor() != Some(cursor.as_str()) {
                return;
            }
            self.consumed_cursors.insert(cursor);
            if let Some(current) = &mut self.current {
                let ids = &mut self.ids;
                current.items.extend(page.items.iter()
                    .filter(|row| !row.id.is_empty() && ids.insert(row.id.clone())).cloned());
                current.cursor = page.cursor.clone();
            }
        } else {
            let mut current = page.clone();
            self.ids.clear();
            current.items.retain(|row| !row.id.is_empty() && self.ids.insert(row.id.clone()));
            self.consumed_cursors.clear();
            self.current = Some(current);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PendingReviewScroll {
    /// Pull a collapsed long card's top edge back to the scrollport top.
    Anchor(f32),
    /// Reset scroll position and inertia after disconnect.
    Top,
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct ReviewScrollGeometry {
    layer: egui::LayerId,
    visible_rect: egui::Rect,
    content_height: f32,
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
    visit: Option<ReviewVisit>,
    view_id: u64,
    editor_id: u64,
    list_id: u64,
    seed: bool,
    waiting: bool,
    own_read: Option<Result<Option<model::UserReview>, String>>,
    history: ReviewHistory,
    ticket: Option<Arc<()>>,
    pending: Option<(Arc<()>, bool)>,
    confirm_delete: bool,
    /// Long reviews unfolded.
    expanded: std::collections::BTreeSet<String>,
    scroll_offset: f32,
    pending_scroll: Option<PendingReviewScroll>,
    #[cfg(test)]
    scroll_geometry: Option<ReviewScrollGeometry>,
    loaded: bool,
    // The local text belongs to the same app and owner, not to an old ticket.
    reconnecting: bool,
    draft_needs_resume: bool,
    ime_composing: bool,
    focus_editor: bool,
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
            visit: None,
            view_id: next_editor(),
            editor_id: next_editor(),
            list_id: next_editor(),
            seed: write && owned,
            waiting: false,
            own_read: None,
            history: ReviewHistory::default(),
            ticket: None,
            pending: None,
            confirm_delete: false,
            expanded: Default::default(),
            scroll_offset: 0.0,
            pending_scroll: None,
            #[cfg(test)]
            scroll_geometry: None,
            loaded: false,
            reconnecting: false,
            draft_needs_resume: false,
            ime_composing: false,
            focus_editor: write,
        }
    }

    fn language(&self) -> String {
        i18n::language().steam_name().to_string()
    }

    fn scope(&self, ctx: &Ctx) -> ReviewVisit {
        ReviewVisit { app: self.app, owner: ctx.state.steam_id, login: ctx.state.launch_epoch }
    }

    fn bind(&mut self, visit: ReviewVisit) -> bool {
        if visit.app == 0 || visit.app != self.app {
            return false;
        }
        match self.visit {
            Some(original) if original.app != visit.app || original.owner != visit.owner => false,
            Some(original) if original.login == visit.login => true,
            // LoggedIn may precede its fresh LaunchEpoch. Keep the draft in
            // memory, but do not admit a read or write until the new epoch.
            Some(_) if self.reconnecting && visit.login == 0 => true,
            Some(original) if original.owner != 0 && visit.login > original.login
                && (self.reconnecting || original.login == 0) =>
            {
                self.visit = Some(visit);
                self.reconnecting = false;
                true
            }
            Some(_) => false,
            None => {
                self.owner = visit.owner;
                self.visit = Some(visit);
                true
            }
        }
    }

    fn feed_visit(&self, ctx: &Ctx) -> FeedVisit {
        FeedVisit { review: self.scope(ctx), language: self.language(), filter: self.filter }
    }

    fn load(&mut self, ctx: &mut Ctx) {
        self.loaded = !self.owned || ctx.state.account == "demo";
        if !self.loaded && self.can_read_own(self.scope(ctx), ctx.state.online()) {
            self.waiting = true;
            self.own_read = None;
            self.ticket = None;
            ctx.send(Command::LoadMyReview { app_id: self.app });
            self.loaded = true;
        }
    }

    fn can_read_own(&self, visit: ReviewVisit, online: bool) -> bool {
        online && !self.reconnecting && visit.owner != 0 && visit.login != 0
            && self.visit == Some(visit)
    }

    /// Real visits render only the list they accepted. The shared reducer is
    /// kept for demo fixtures and the independently owned native Store page.
    fn visible_reviews(&self, ctx: &Ctx) -> Option<Result<model::AppReviews, String>> {
        if ctx.state.account != "demo" {
            if !ctx.state.online() || self.history.visit.as_ref() != Some(&self.feed_visit(ctx)) {
                return None;
            }
            return self.history.current.as_ref().map(|p| Ok(p.clone()))
                .or_else(|| self.history.error.as_ref().map(|e| Err(e.clone())));
        }
        let base = ctx.state.app_reviews.get(&(self.app, self.filter));
        let seed = ctx.state.app_reviews.get(&(self.app, ReviewFilter::default()));
        Some(base.or(seed)?.clone().map(|mut r| {
            if base.is_none() {
                r.items = filter_demo_reviews(&r.items, self.filter);
            }
            let mut ids = HashSet::new();
            r.items.retain(|row| !row.id.is_empty() && ids.insert(row.id.clone()));
            r
        }))
    }

    fn request_page(&mut self, ctx: &Ctx, cursor: Option<String>) {
        if ctx.state.account != "demo" && ctx.state.online()
            && self.history.visit.as_ref() == Some(&self.feed_visit(ctx))
            && let Some(cmd) = self.history.request(cursor)
        {
            ctx.send(cmd);
        }
    }

    fn discard(&mut self) {
        self.editing = false;
        self.text.clear();
        self.recommended = None;
        self.public = None;
        self.allow_comments = None;
        self.confirm_delete = false;
        self.draft_needs_resume = false;
        self.ime_composing = false;
        self.focus_editor = false;
        self.pending_scroll = None;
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
        if !delete && (!self.editing || self.draft_needs_resume || self.posting_options().is_none()
            || self.text.trim().is_empty() || self.text.chars().count() > MAX_LEN) {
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

    fn interrupt_connection(&mut self) {
        self.disconnect();
        self.reconnecting = self.visit.is_some_and(|visit| visit.owner != 0);
    }

    fn resume_draft(&mut self) {
        if self.draft_needs_resume && self.own_read.as_ref().is_some_and(Result::is_ok)
            && self.ticket.is_some() && !self.reconnecting
        {
            self.draft_needs_resume = false;
            self.focus_editor = true;
            self.pending_scroll = None;
        }
    }

    fn disconnect(&mut self) {
        self.draft_needs_resume |= self.editing && !self.text.trim().is_empty();
        self.ime_composing = false;
        self.editor_id = next_editor();
        self.list_id = next_editor();
        self.public = None;
        self.allow_comments = None;
        self.loaded = false;
        self.waiting = false;
        self.own_read = None;
        self.history = ReviewHistory::default();
        self.expanded.clear();
        self.pending_scroll = Some(PendingReviewScroll::Top);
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
            Event::LoggedIn { .. } => self.interrupt_connection(),
            Event::Link(link) if *link != client::Link::Online => {
                if self.pending.is_some() {
                    ctx.toast(t!("Review change not confirmed. Check again after reconnecting."));
                }
                self.interrupt_connection();
            }
            Event::AppReviewsScoped { request, result }
                if self.visit == Some(self.scope(ctx)) && ctx.state.account != "demo" && ctx.state.online() =>
            {
                let now = self.feed_visit(ctx);
                self.history.receive(&now, request, result);
            }
            Event::MyReview { app_id, ticket, result } if *app_id == self.app
                && self.can_read_own(self.scope(ctx), ctx.state.online()) && self.owned
                && self.waiting && self.pending.is_none() => {
                self.waiting = false;
                self.confirm_delete = false;
                self.public = None;
                self.allow_comments = None;
                let result = owner_review(self.app, result);
                self.ticket = result.is_ok().then(|| ticket.clone());
                if self.seed && let Ok(review) = &result {
                    if let Some(r) = review {
                        self.text = r.text.clone();
                        self.recommended = Some(r.recommended);
                    }
                    self.seed = false;
                }
                self.own_read = Some(result);
            }
            Event::ReviewSaved { app_id, request, deleted, result } if *app_id == self.app
                && self.visit == Some(self.scope(ctx)) => {
                if !self.matches_request(request, *deleted) {
                    // A second view can share a read, never a completion.
                    if self.pending.is_none() && result.is_ok() {
                        // The actor publishes the write terminal before releasing its
                        // coalesced own-review read. A reopened view may already have
                        // sent that read in this exact visit. Keep only its wait, not
                        // any prior authorization or cached public review list.
                        let keep_waiting = self.loaded && self.waiting && self.owned
                            && self.can_read_own(self.scope(ctx), ctx.state.online());
                        self.disconnect();
                        if keep_waiting {
                            self.loaded = true;
                            self.waiting = true;
                        }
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
        #[cfg(test)]
        {
            self.scroll_geometry = None;
        }
        if !self.bind(self.scope(ctx)) {
            self.disconnect();
            self.discard();
            return false;
        }
        if !self.loaded {
            self.load(ctx);
        }
        let mut open = true;
        let editor = egui::Id::unique(("review-editor", self.editor_id));
        let composing = if self.editing && !self.draft_needs_resume
            && ui.memory(|m| m.has_focus(editor))
        {
            ui.input(|i| review_ime_frame(&mut self.ime_composing, &i.events))
        } else {
            self.ime_composing = false;
            false
        };
        let screen = ui.ctx().content_rect();
        let (width, height) = review_window_metrics(screen.width(), screen.height());
        let popup_was_open = egui::Popup::is_any_open(ui.ctx());
        let modal_width = review_modal_width(screen.width(), width);
        show_review_modal(
            ui.ctx(),
            egui::Id::unique(("reviews", self.view_id)),
            screen,
            modal_width,
            height + 46.0,
            |ui| {
                // A centered horizontal scope otherwise takes the modal's full
                // remaining height, leaving the scrollport below the visible clip.
                let header = vec2(ui.available_width(), 32.0);
                ui.allocate_ui_with_layout(header, Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                        open = false;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = t!("Reviews: {name}", name = self.name.clone());
                        ui.add(egui::Label::new(w::text_bold(title.clone(), 18.0, t.text)).truncate())
                            .on_hover_text(title);
                    });
                });
                if !open { return; }
                ui.add_space(6.0);
                self.show_review_scroll(ui, Some(height), None, |window, ui| {
                    window.summary(ui, t, ctx);
                    ui.add_space(10.0);
                    window.mine(ui, t, ctx, composing);
                    ui.add_space(14.0);
                    window.list(ui, t, ctx);
                });
            },
        );
        if review_close_on_escape(ui, popup_was_open, self.confirm_delete, composing) {
            open = false;
        }
        if open { self.delete_dialog(ui, t, ctx); }
        open
    }

    fn scroll_salt(&self) -> (&'static str, u64) {
        ("review-list", self.view_id)
    }

    fn show_review_scroll<R>(
        &mut self,
        ui: &mut Ui,
        height: Option<f32>,
        explicit_offset: Option<f32>,
        body: impl FnOnce(&mut Self, &mut Ui) -> R,
    ) -> egui::scroll_area::ScrollAreaOutput<R> {
        let salt = self.scroll_salt();
        let scroll_id = ui.make_persistent_id(egui::IdSalt::new(salt));
        let mut area = egui::ScrollArea::vertical()
            .id_salt(salt)
            .animated(false);
        if let Some(height) = height {
            area = area
                .min_scrolled_height(height)
                .max_height(height)
                .auto_shrink([false, false]);
        }
        let pending = self.pending_scroll.take();
        let applied_offset = explicit_offset.or(match pending {
            Some(PendingReviewScroll::Anchor(offset)) => Some(offset),
            Some(PendingReviewScroll::Top) => Some(0.0),
            None => None,
        });
        if let Some(offset) = applied_offset {
            // Match ScrollArea's persistent ID and clear stale kinetic velocity
            // or animation targets before begin() builds content_ui so the
            // offset takes effect on this very paint.
            egui::scroll_area::State::default().store(ui.ctx(), scroll_id);
            area = area.vertical_scroll_offset(offset);
        }
        let painted = area.show_viewport(ui, |ui, viewport| {
            self.scroll_offset = viewport.top();
            body(self, ui)
        });
        #[cfg(test)]
        {
            self.scroll_geometry = Some(ReviewScrollGeometry {
                layer: ui.layer_id(),
                visible_rect: painted.inner_rect.intersect(ui.clip_rect()),
                content_height: painted.content_size.y,
            });
        }
        if let Some(target) = applied_offset
            && (painted.state.clamped_offset().y - target).abs() > 0.5
        {
            ui.ctx().request_repaint();
        }
        painted
    }

    fn anchor_collapsed_review_top(&mut self, ui: &Ui, card: egui::Rect) {
        // A long card cannot fit; pull its top edge back to the viewport top
        // on the very next paint before ScrollArea::begin lays out content_ui.
        let delta = ui.clip_rect().top() - card.top();
        if delta.is_finite() && delta > 0.5 {
            self.pending_scroll = Some(PendingReviewScroll::Anchor(
                (self.scroll_offset - delta).max(0.0),
            ));
            ui.ctx().request_repaint();
        }
    }

    fn summary(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let before = self.filter;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            w::segmented(ui, t, &mut self.filter.kind, &[(ReviewKind::All, t!("All reviews")), (ReviewKind::Positive, t!("Positive|review")), (ReviewKind::Negative, t!("Negative|review"))]);
            w::segmented(ui, t, &mut self.filter.all_languages, &[(false, t!("Your language")), (true, t!("All languages"))]);
            let _ = review_filter_combos(ui, self.view_id, &mut self.filter);
        });
        if before != self.filter {
            self.expanded.clear();
            self.pending_scroll = None;
        }
        if ctx.state.account != "demo" && ctx.state.online() {
            let visit = self.feed_visit(ctx);
            if self.history.select(visit) {
                self.expanded.clear();
                self.pending_scroll = None;
                self.request_page(ctx, None);
            }
        }
        if let Some(r) = self.visible_reviews(ctx).and_then(Result::ok).filter(|r| r.total > 0) {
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
    fn mine(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, composing: bool) {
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
        if self.reconnecting || self.scope(ctx).login == 0 {
            w::loading(ui, t, t!("Looking for your review…"));
            return;
        }
        if let Some((_, delete)) = &self.pending {
            w::loading(ui, t, if *delete { t!("Deleting…") } else { t!("Posting…") });
            return;
        }
        let mine = if self.waiting { None } else { self.own_read.as_ref() };
        let existing = match mine {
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
        if self.draft_needs_resume {
            ui.add(egui::Label::new(w::text(t!("Your draft was kept. Check your current review before editing again."), 13.0, t.text_dim)).wrap());
            ui.horizontal_wrapped(|ui| {
                if w::button(ui, t, None, t!("Continue editing draft"), w::Kind::Primary, w::Size::Sm).clicked() {
                    self.resume_draft();
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    self.discard();
                }
            });
            if let Some(current) = &existing {
                ui.add(egui::Label::new(w::text(&current.text, 13.5, t.text)).wrap());
            } else {
                ui.label(w::text(t!("You haven't reviewed this game yet."), 13.0, t.text_dim));
            }
            return;
        }
        if let (Some(r), false) = (&existing, self.editing) {
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.own_review_controls(ui, t, r);
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(&r.text, 13.5, t.text)).wrap());
            });
            return;
        }
        if existing.is_none() && !self.editing {
            self.empty_review_controls(ui, t);
            return;
        }
        self.editor(ui, t, ctx, existing.is_some(), composing);
    }

    fn own_review_controls(&mut self, ui: &mut Ui, t: &Theme, r: &model::UserReview) -> egui::Response {
        ui.horizontal_wrapped(|ui| {
            let (icon, label, color) = if r.recommended { (icons::THUMBS_UP, t!("Recommends it"), t.play) } else { (icons::THUMBS_DOWN, t!("Doesn't recommend it"), t.danger) };
            ui.add(egui::Label::new(w::text(format!("{icon}  {label}"), 14.0, color)).wrap());
            ui.add(egui::Label::new(w::text(&r.posted, 12.0, t.text_faint)).wrap());
            if review_button(ui, t, Some(icons::NOTE), t!("Edit review"), w::Kind::Secondary, w::Size::Sm).clicked() {
                self.editing = true;
                self.focus_editor = true;
                self.pending_scroll = None;
                self.text = r.text.clone();
                self.recommended = Some(r.recommended);
            }
            if review_button(ui, t, Some(icons::TRASH), t!("Delete review"), w::Kind::Ghost, w::Size::Sm).clicked() {
                self.confirm_delete = true;
            }
        }).response
    }

    fn empty_review_controls(&mut self, ui: &mut Ui, t: &Theme) -> egui::Response {
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::Label::new(w::text(t!("You haven't reviewed this game yet."), 13.0, t.text_dim)).wrap());
            if review_button(ui, t, Some(icons::NOTE), t!("Write a review"), w::Kind::Primary, w::Size::Sm).clicked() {
                self.editing = true;
                self.focus_editor = true;
                self.pending_scroll = None;
            }
        }).response
    }

    fn editor(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, editing_existing: bool, composing: bool) {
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
            let editor = ui.add(
                egui::TextEdit::multiline(&mut self.text)
                    .id(egui::Id::unique(("review-editor", self.editor_id)))
                    .hint_text(t!("What did you like or dislike? What should other players know?"))
                    .desired_rows(7)
                    .desired_width(f32::INFINITY)
                    .char_limit(MAX_LEN)
                    .margin(vec2(10.0, 8.0)),
            );
            if std::mem::take(&mut self.focus_editor) {
                editor.request_focus();
                editor.scroll_to_me(Some(egui::Align::Min));
            }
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
                let ready = !composing && !ui.input(|i| i.key_pressed(egui::Key::Escape)) && self.posting_options().is_some() && !self.text.trim().is_empty() && self.ticket.is_some() && self.text.chars().count() <= MAX_LEN;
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
        let demo = ctx.state.account == "demo";
        if !demo && !ctx.state.online() {
            ui.label(w::text(t!("Offline"), 13.0, t.text_faint));
            return;
        }
        let Some(result) = self.visible_reviews(ctx) else {
            w::loading(ui, t, t!("Loading reviews…"));
            return;
        };
        let reviews = match result {
            Ok(r) => r,
            Err(e) => {
                ui.label(w::text(i18n::tr_dyn(&e), 13.0, t.danger));
                if !demo && w::button(ui, t, None, t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.request_page(ctx, None);
                }
                return;
            }
        };
        let next = (!demo).then(|| self.history.next_cursor()).flatten().map(str::to_owned);
        if reviews.items.is_empty() && next.is_none() {
            let msg = if self.filter == ReviewFilter::default() { t!("No reviews in this language yet.") } else { t!("No reviews match these filters.") };
            ui.label(w::text(msg, 13.0, t.text_faint));
            return;
        }
        for r in &reviews.items {
            let _ = self.public_review_card(ui, t, r);
            ui.add_space(6.0);
        }
        if let Some(reason) = &self.history.error {
            ui.label(w::text(i18n::tr_dyn(reason), 13.0, t.danger));
        }
        if let Some(cursor) = next {
            ui.vertical_centered(|ui| {
                if self.history.in_flight.is_some() {
                    w::loading(ui, t, t!("Loading reviews…"));
                } else {
                    let label = if self.history.error.is_some() { t!("Retry") } else { t!("More reviews") };
                    if w::button(ui, t, Some(icons::CARET_DOWN), label, w::Kind::Secondary, w::Size::Md).clicked() {
                        self.request_page(ctx, Some(cursor));
                    }
                }
            });
        }
    }

    fn public_review_card(
        &mut self, ui: &mut Ui, t: &Theme, r: &model::AppReview,
    ) -> egui::InnerResponse<Option<egui::Response>> {
        let open = self.expanded.contains(&r.id);
        let preview = review_preview(&r.text);
        let long = preview.is_some();
        let text = if open { &r.text } else { preview.as_ref().unwrap_or(&r.text) };
        let card = ui.push_id(("review", self.list_id, &r.id), |ui| {
            w::card(t).inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let (icon, label, color) = if r.recommended { (icons::THUMBS_UP, t!("Recommends it"), t.play) } else { (icons::THUMBS_DOWN, t!("Doesn't recommend it"), t.danger) };
                    ui.add(egui::Label::new(w::text(format!("{icon}  {label}"), 13.5, color)).wrap());
                    let hours = format!("{:.1}", r.minutes_played as f64 / 60.0);
                    ui.add(egui::Label::new(w::text(t!("{hours} hrs on record", hours = hours), 12.0, t.text_dim)).wrap());
                    if r.early_access {
                        ui.add(egui::Label::new(w::text(t!("Early Access review"), 11.5, t.away)).wrap());
                    }
                    if r.free {
                        ui.add(egui::Label::new(w::text(t!("Got it free"), 11.5, t.text_faint)).wrap());
                    }
                    let age = ui::ago(r.created);
                    let fits = ui.painter().layout_no_wrap(age.clone(), w::font(11.5), t.text_faint).size().x
                        <= ui.available_width();
                    let label = egui::Label::new(w::text(age, 11.5, t.text_faint)).wrap();
                    if ui.max_rect().width() >= 560.0 && fits {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(label));
                    } else {
                        ui.add(label);
                    }
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(text, 14.5, t.text)).wrap());
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    let toggle = long.then(|| {
                        ui.push_id("toggle", |ui| {
                            review_button(ui, t, None, if open { t!("Show less") } else { t!("Read more") }, w::Kind::Ghost, w::Size::Sm)
                        }).inner
                    });
                    if r.helpful > 0 {
                        ui.add(egui::Label::new(w::text(t!("{n} people found this helpful", n = r.helpful), 11.5, t.text_faint)).wrap());
                    }
                    toggle
                }).inner
            })
        }).inner;
        if card.inner.as_ref().is_some_and(egui::Response::clicked) {
            if open {
                self.expanded.remove(&r.id);
                self.anchor_collapsed_review_top(ui, card.response.rect);
            } else {
                self.expanded.insert(r.id.clone());
            }
        }
        card
    }

    fn delete_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if !self.confirm_delete {
            return;
        }
        let escape = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let prompt = review_delete_prompt(ui, t, self.view_id);
        let (delete, cancel) = prompt.inner;
        if delete && !cancel && !escape {
            if let Some((ticket, request)) = self.begin(true) {
                ctx.send(Command::DeleteReview { app_id: self.app, ticket, request });
            }
        }
        if delete || cancel || escape {
            self.confirm_delete = false;
        }
    }
}

fn review_filter_combos(ui: &mut Ui, view_id: u64, filter: &mut ReviewFilter) -> (egui::Response, Option<egui::Response>) {
    let order = egui::ComboBox::from_id_salt(("reviews-order", view_id))
        .selected_text(order_label(filter.order))
        .show_ui(ui, |ui| {
            for o in [ReviewOrder::Helpful, ReviewOrder::Recent, ReviewOrder::Funny] {
                ui.selectable_value(&mut filter.order, o, order_label(o));
            }
        }).response;
    let window = (filter.order == ReviewOrder::Helpful).then(|| {
        egui::ComboBox::from_id_salt(("reviews-window", view_id))
            .selected_text(window_label(filter.window))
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
                    ui.selectable_value(&mut filter.window, win, window_label(win));
                }
            }).response
    });
    (order, window)
}

fn review_close_on_escape(ui: &Ui, popup_was_open: bool, confirm_delete: bool, composing: bool) -> bool {
    // The combo may already have closed its popup during this same Escape frame.
    !popup_was_open && !egui::Popup::is_any_open(ui.ctx()) && !confirm_delete && !composing
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

fn review_preview(text: &str) -> Option<String> {
    let (limit, _) = text.char_indices().nth(600)?;
    let prefix = &text[..limit];
    // Prefer a nearby word break without starving CJK or unbroken text of a preview.
    let end = prefix.rfind(char::is_whitespace)
        .filter(|&at| prefix[..at].chars().count() >= 480)
        .unwrap_or(limit);
    Some(format!("{}…", text[..end].trim_end()))
}

fn review_modal_width(viewport: f32, preferred: f32) -> f32 {
    // w::modal applies 28 points of inner padding on each side.
    preferred.min((viewport - 72.0).max(1.0))
}

fn review_button(
    ui: &mut Ui, t: &Theme, icon: Option<&str>, label: &str, kind: w::Kind, size: w::Size,
) -> egui::Response {
    let text = icon.map_or_else(|| label.to_owned(), |i| format!("{i}  {label}"));
    let (font, default_pad) = match size {
        w::Size::Sm => (13.0, 12.0),
        w::Size::Md => (13.5, 16.0),
        w::Size::Lg => (15.0, 22.0),
    };
    let pad = t.native_metrics.map_or(default_pad, |m| m.padding[1].max(m.padding[3]));
    let width = ui.painter().layout_no_wrap(text.clone(), w::font_medium(font), t.text).size().x;
    if width + 2.0 * pad <= ui.max_rect().width() {
        w::button(ui, t, icon, label, kind, size)
    } else {
        // Shared buttons paint one unbroken line. Only fall back when a single
        // translated label is wider than an entire row, not just its remainder.
        let danger = matches!(kind, w::Kind::Danger);
        let color = if danger { t.danger } else { t.text };
        let mut button = egui::Button::new(w::text(text, font, color))
            .wrap_mode(egui::TextWrapMode::Wrap);
        if danger {
            button = button.fill(t.danger.gamma_multiply(0.16))
                .stroke(egui::Stroke::new(1.0, t.danger));
        }
        ui.add(button)
    }
}

fn show_review_modal<R>(
    ctx: &egui::Context,
    id: egui::Id,
    screen: egui::Rect,
    inner_width: f32,
    max_inner_height: f32,
    body: impl FnOnce(&mut Ui) -> R,
) -> egui::ModalResponse<R> {
    // w::modal wraps its body in Margin::same(28) plus popup stroke on each side.
    // Position from this frame's bounded dimensions so a viewport shrink or zoom
    // change cannot push the modal off-screen using a wider prior AreaState.
    let frame_pad = 2.0 * (28.0 + ctx.global_style().visuals.widgets.noninteractive.bg_stroke.width);
    let outer_w = (inner_width + frame_pad).min(screen.width());
    let max_outer_h = (max_inner_height + frame_pad).min(screen.height());
    let prev_size = egui::AreaState::load(ctx, id).and_then(|state| state.size);
    let outer_h = prev_size
        .filter(|last| (last.x - outer_w).abs() <= 2.0)
        .map_or(max_outer_h, |last| last.y.min(max_outer_h));
    let pos = egui::pos2(
        screen.left() + 0.5 * (screen.width() - outer_w).max(0.0),
        screen.top() + 0.5 * (screen.height() - outer_h).max(0.0),
    );
    let modal = w::modal(ctx, id)
        .area(
            egui::Area::new(id)
                .fixed_pos(pos)
                .default_size(vec2(outer_w, max_outer_h))
                .order(egui::Order::Middle)
                .constrain(false)
                .movable(false),
        )
        .show(ctx, |ui| {
            ui.set_width(inner_width);
            body(ui)
        });
    let expected = vec2(outer_w, outer_h);
    if prev_size.map_or(
        (modal.response.rect.size() - expected).abs().max_elem() > 0.5,
        |prev| (modal.response.rect.size() - prev).abs().max_elem() > 0.5,
    ) {
        ctx.request_repaint();
    }
    modal
}

fn review_delete_prompt(ui: &Ui, t: &Theme, view_id: u64) -> egui::ModalResponse<(bool, bool)> {
    let screen = ui.ctx().content_rect();
    let modal_width = review_modal_width(screen.width(), 400.0);
    let max_height = (screen.height() - 72.0).max(1.0);
    show_review_modal(
        ui.ctx(),
        egui::Id::unique(("review-delete", view_id)),
        screen,
        modal_width,
        max_height,
        |ui| {
            egui::ScrollArea::vertical().id_salt(("review-delete-scroll", view_id))
                .auto_shrink([false, true]).max_height(max_height).show(ui, |ui| {
                    ui.label(w::text(icons::TRASH, 28.0, t.danger));
                    ui.add(egui::Label::new(w::text_bold(t!("Delete your review?"), 18.0, t.text)).wrap());
                    ui.add(egui::Label::new(w::text(t!("Its votes and comments are deleted with it."), 13.0, t.text_dim)).wrap());
                    ui.add_space(12.0);
                    ui.horizontal_wrapped(|ui| {
                        let delete = review_button(ui, t, Some(icons::TRASH), t!("Delete review"), w::Kind::Danger, w::Size::Md).clicked();
                        let cancel = review_button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked();
                        (delete, cancel)
                    }).inner
                }).inner
        },
    )
}
// Retain the top-level close/back control on compact screens and give all
// inner controls one scroll owner, including wrapped filters and long drafts.
fn review_window_metrics(width: f32, height: f32) -> (f32, f32) {
    (
        (width - 120.0).clamp(360.0, 920.0).min((width - 32.0).max(1.0)),
        (height - 240.0).max(280.0).min((height - 108.0).max(1.0)),
    )
}

// Escape during preedit belongs to the IME, not to the outer review window.
// The commit frame is still an IME frame; do not send the draft from it.
fn review_ime_frame(composing: &mut bool, events: &[egui::Event]) -> bool {
    let mut claimed = *composing;
    for event in events {
        match event {
            egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                *composing = !text.is_empty();
                claimed |= *composing;
            }
            egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                *composing = false;
                claimed = true;
            }
            egui::Event::Ime(egui::ImeEvent::Disabled) => *composing = false,
            _ => {}
        }
    }
    claimed
}

// The read carries its own app identity as well as the event's routing key.
fn owner_review(
    app: AppId,
    result: &Result<Option<model::UserReview>, String>,
) -> Result<Option<model::UserReview>, String> {
    match result {
        Ok(Some(row)) if row.app_id != app => Err("Couldn't verify all your reviews.".into()),
        observed => observed.clone(),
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

    fn feed_visit(app: AppId, owner: model::SteamId, login: u64, language: &str) -> FeedVisit {
        FeedVisit {
            review: ReviewVisit { app, owner, login },
            language: language.to_owned(),
            filter: ReviewFilter::default(),
        }
    }

    fn page(ids: &[&str], total: u32, cursor: Option<&str>) -> Result<model::AppReviews, String> {
        Ok(model::AppReviews {
            total,
            cursor: cursor.map(str::to_owned),
            items: ids.iter().map(|id| model::AppReview { id: (*id).to_owned(), ..Default::default() }).collect(),
            ..Default::default()
        })
    }

    fn scoped_request(cards: &mut ReviewHistory, cursor: Option<&str>) -> Weak<()> {
        match cards.request(cursor.map(str::to_owned)) {
            Some(Command::LoadAppReviewsScoped { request, .. }) => request,
            _ => panic!("expected an exact public review request"),
        }
    }

    #[test]
    fn public_reviews_preserve_first_page_and_merge_stable_rows_on_retry() {
        let visit = feed_visit(17, 1, 3, "english");
        let mut cards = ReviewHistory::default();
        assert!(cards.select(visit.clone()));
        let first = scoped_request(&mut cards, None);
        assert!(cards.request(None).is_none());
        let alien = Arc::new(());
        cards.receive(&visit, &Arc::downgrade(&alien), &page(&["stale"], 0, None));
        assert!(cards.current.is_none());
        cards.receive(&visit, &first, &page(&["a","a","b"], 10, Some("next")));
        assert_eq!(cards.current.as_ref().unwrap().items.len(), 2);
        assert!(cards.request(Some("wrong".into())).is_none());
        let append = scoped_request(&mut cards, Some("next"));
        assert!(cards.request(Some("next".into())).is_none());
        cards.receive(&visit, &first, &page(&["stale"], 0, None));
        cards.receive(&visit, &append, &Err("retry fixture".into()));
        assert_eq!(cards.current.as_ref().unwrap().total, 10);
        assert_eq!(cards.error.as_deref(), Some("retry fixture"));
        let retry = scoped_request(&mut cards, Some("next"));
        cards.receive(&visit, &append, &page(&["old append"], 0, None));
        assert!(cards.in_flight.is_some());
        cards.receive(&visit, &retry, &page(&["b","c","c"], 0, Some("next")));
        let items = &cards.current.as_ref().unwrap().items;
        assert_eq!(items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["a","b","c"]);
        assert_eq!(cards.current.as_ref().unwrap().total, 10);
        assert!(cards.next_cursor().is_none());
    }

    #[test]
    fn public_reviews_do_not_adopt_wrong_visit_or_late_append_into_empty() {
        let old = feed_visit(17, 1, 3, "english");
        let current = feed_visit(18, 1, 3, "french");
        let other_login = feed_visit(18, 1, 4, "french");
        let mut cards = ReviewHistory::default();
        assert!(cards.select(old.clone()));
        let previous = scoped_request(&mut cards, None);
        assert!(cards.select(current.clone()));
        let exact = scoped_request(&mut cards, None);
        assert!(!cards.select(current.clone()));
        let mut other_filter = current.clone();
        other_filter.filter.all_languages = true;
        let rows = page(&["stale"], 20, Some("next"));
        for wrong_visit in [&old, &other_login, &other_filter] {
            cards.receive(wrong_visit, &exact, &rows);
        }
        cards.receive(&current, &previous, &rows);
        assert!(cards.current.is_none());
        cards.receive(&current, &exact, &page(&[], 0, None));
        cards.receive(&current, &exact, &rows);
        assert!(cards.current.as_ref().unwrap().items.is_empty());
    }

    #[test]
    fn w53_m28v_public_reviews_require_exact_receipt_after_aba_and_reopen() {
        let a = feed_visit(17, 1, 3, "english");
        let mut b = feed_visit(17, 1, 3, "french");
        b.filter.kind = ReviewKind::Positive;
        let mut cards = ReviewHistory::default();
        cards.select(a.clone());
        let old_a = scoped_request(&mut cards, None);
        cards.select(b);
        let old_b = scoped_request(&mut cards, None);
        cards.select(a.clone());
        let new_a = scoped_request(&mut cards, None);
        assert!(old_a.upgrade().is_none() && old_b.upgrade().is_none());
        let mut reopened = ReviewHistory::default();
        reopened.select(a.clone());
        let own = scoped_request(&mut reopened, None);
        // Both independent windows request the very same app, filter and language.
        let old = page(&["stale"], 1, None);
        cards.receive(&a, &old_a, &old);
        cards.receive(&a, &old_b, &old);
        cards.receive(&a, &own, &old);
        reopened.receive(&a, &new_a, &old);
        assert!(cards.current.is_none() && reopened.current.is_none());
        cards.receive(&a, &new_a, &page(&["a"], 1, None));
        reopened.receive(&a, &own, &page(&["reopened"], 1, None));
        assert_eq!(cards.current.as_ref().unwrap().items[0].id, "a");
        assert_eq!(reopened.current.as_ref().unwrap().items[0].id, "reopened");
    }

    #[test]
    fn w53_m47r_review_filter_pagination_offline_and_cross_app_return() {
        let egui = egui::Context::default();
        ui::install_fonts(&egui);
        let theme = Theme::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 520.0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let me = 76561198000000017;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: me, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let show = |window: &mut ReviewWindow, ctx: &mut Ctx, events| {
            let mut open = false;
            review_frame(&egui, screen, events, |ui| open = window.show(ui, &theme, ctx));
            open
        };
        let take = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>, app, filter, cursor: Option<&str>| {
            let Command::LoadAppReviewsScoped { app_id, filter: sent, cursor: sent_cursor, language, request } =
                rx.try_recv().expect("one scoped review read")
            else {
                panic!("unexpected review command; only a scoped read is allowed");
            };
            assert_eq!((app_id, sent, sent_cursor.as_deref()), (app, filter, cursor));
            assert_eq!(language, i18n::language().steam_name());
            assert!(rx.try_recv().is_err());
            request
        };
        let deliver = |window: &mut ReviewWindow, ctx: &mut Ctx, request, result| {
            window.on_event(&client::Event::AppReviewsScoped { request, result }, ctx);
        };
        let ids = |window: &ReviewWindow, ctx: &Ctx| {
            window.visible_reviews(ctx).unwrap().unwrap().items.into_iter().map(|item| item.id).collect::<Vec<_>>()
        };

        let mut window = ReviewWindow::new(17, "First game", false, false);
        let previous_app_request;
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(show(&mut window, &mut ctx, vec![]));
            let first = take(&mut rx, 17, window.filter, None);
            deliver(&mut window, &mut ctx, first, page(&["first"], 8, Some("old-next")));
            assert_eq!(ids(&window, &ctx), ["first"]);
            window.request_page(&ctx, Some("old-next".into()));
            window.request_page(&ctx, Some("old-next".into()));
            let old_page = take(&mut rx, 17, window.filter, Some("old-next"));
            let _still_in_worker = old_page.upgrade().unwrap();

            // Set the values that the modal's sort and language controls commit.
            window.filter.order = ReviewOrder::Recent;
            window.filter.all_languages = true;
            assert!(show(&mut window, &mut ctx, vec![]));
            let fresh = take(&mut rx, 17, window.filter, None);
            deliver(&mut window, &mut ctx, old_page, page(&["old-filter"], 8, Some("old-tail")));
            assert!(window.visible_reviews(&ctx).is_none(), "a late page must not seed a new filter");
            deliver(&mut window, &mut ctx, fresh, page(&["recent"], 4, Some("filtered-next")));
            assert_eq!(ids(&window, &ctx), ["recent"]);

            window.request_page(&ctx, Some("filtered-next".into()));
            let append = take(&mut rx, 17, window.filter, Some("filtered-next"));
            deliver(&mut window, &mut ctx, append, page(&["recent", "newer"], 4, Some("last-page")));
            assert_eq!(ids(&window, &ctx), ["recent", "newer"]);
            assert!(show(&mut window, &mut ctx, vec![]));
            window.request_page(&ctx, Some("last-page".into()));
            previous_app_request = take(&mut rx, 17, window.filter, Some("last-page"));
        }

        let old_lifetime = previous_app_request.upgrade().unwrap();
        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            window.on_event(&offline, &mut ctx);
            deliver(&mut window, &mut ctx, previous_app_request.clone(), page(&["offline-stale"], 1, None));
            assert!(show(&mut window, &mut ctx, vec![]));
            assert!(window.visible_reviews(&ctx).is_none());
            window.request_page(&ctx, None);
            assert!(rx.try_recv().is_err(), "offline UI must not request review pages");
            assert!(!show(&mut window, &mut ctx, vec![review_key(egui::Key::Escape, true)]));
        }

        state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 2 });
        state.apply(&client::Event::Link(client::Link::Online));
        let mut next = ReviewWindow::new(18, "Second game", false, false);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(show(&mut next, &mut ctx, vec![review_key(egui::Key::Escape, false)]));
            assert_eq!(next.filter, ReviewFilter::default());
            let own = take(&mut rx, 18, next.filter, None);
            deliver(&mut next, &mut ctx, previous_app_request, page(&["first-game-late"], 1, None));
            assert!(next.visible_reviews(&ctx).is_none(), "a live receipt for the other app cannot populate this window");
            deliver(&mut next, &mut ctx, own, page(&["second-game"], 1, None));
            assert_eq!(ids(&next, &ctx), ["second-game"]);
        }
        drop(old_lifetime);
    }

    #[test]
    fn editor_stays_with_the_original_app_and_login() {
        let first = feed_visit(17, 1, 3, "english").review;
        let mut window = ReviewWindow::new(17, "Fixture", true, true);
        assert!(window.bind(first));
        window.text = "local draft".into();
        assert!(window.bind(first));
        for other in [
            ReviewVisit { app: 18, ..first },
            ReviewVisit { owner: 2, ..first },
            ReviewVisit { login: 4, ..first },
        ] {
            assert!(!window.bind(other));
            assert_eq!(window.visit, Some(first));
        }
        assert_eq!(window.text, "local draft");
        let wrong_app = Ok(Some(model::UserReview { app_id: 18, ..Default::default() }));
        assert!(owner_review(17, &wrong_app).is_err());
        let right_app = Ok(Some(model::UserReview { app_id: 17, ..Default::default() }));
        assert!(owner_review(17, &right_app).is_ok());
        window.disconnect();
        window.discard();
        assert!(window.text.is_empty() && window.own_read.is_none());
        assert!(window.begin(false).is_none());
    }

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
    fn same_owner_reconnect_keeps_only_the_draft_until_fresh_review() {
        let visit = feed_visit(17, 7, 3, "english").review;
        let mut w = ReviewWindow::new(17, "Fixture", true, true);
        assert!(w.bind(visit));
        w.text = "local draft".into();
        w.recommended = Some(false);
        w.public = Some(false);
        w.allow_comments = Some(false);
        let initial_editor = w.editor_id;
        w.ticket = Some(Arc::new(()));
        let (_, retired) = w.begin(false).unwrap();
        w.interrupt_connection();
        assert_eq!(w.text, "local draft");
        assert_ne!(w.editor_id, initial_editor);
        assert!(!w.matches_request(&retired, false));
        assert!(w.posting_options().is_none());
        assert!(w.draft_needs_resume);
        assert!(!w.bind(ReviewVisit { owner: 8, login: 4, ..visit }));
        assert!(!w.bind(ReviewVisit { app: 18, login: 4, ..visit }));
        let interim = ReviewVisit { login: 0, ..visit };
        assert!(w.bind(interim));
        assert!(!w.can_read_own(interim, true));
        assert!(!w.can_read_own(visit, true));
        let current = ReviewVisit { login: 4, ..visit };
        assert!(w.bind(current));
        assert!(w.can_read_own(current, true));
        assert!(!w.can_read_own(visit, true));
        w.resume_draft();
        assert!(w.draft_needs_resume);
        w.own_read = Some(Ok(None));
        w.ticket = Some(Arc::new(()));
        w.public = Some(false);
        w.allow_comments = Some(false);
        assert!(w.begin(false).is_none());
        w.resume_draft();
        assert!(w.focus_editor);
        assert!(w.begin(false).is_some());
    }

    #[test]
    fn review_ime_claims_preedit_and_commit_but_not_the_next_escape() {
        let mut composing = false;
        assert!(!review_ime_frame(&mut composing, &[]));
        let start = egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "draft".into(), active_range_chars: None,
        });
        assert!(review_ime_frame(&mut composing, &[start]));
        assert!(review_ime_frame(&mut composing, &[]));
        let commit = egui::Event::Ime(egui::ImeEvent::Commit("draft".into()));
        assert!(review_ime_frame(&mut composing, &[commit]));
        assert!(!review_ime_frame(&mut composing, &[]));
    }

    #[test]
    fn review_scrollport_fits_short_and_scaled_screens() {
        assert_eq!(review_window_metrics(320.0, 240.0), (288.0, 132.0));
        assert_eq!(review_window_metrics(400.0, 320.0), (360.0, 212.0));
        assert_eq!(review_window_metrics(1280.0, 800.0), (920.0, 560.0));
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
        w.own_read = Some(Ok(None));
        w.resume_draft();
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

    fn review_frame(
        ctx: &egui::Context, screen: egui::Rect, events: Vec<egui::Event>,
        mut paint: impl FnMut(&mut Ui),
    ) {
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| paint(ui));
        crate::test_textures::finish_frame(ctx, &mut output);
    }

    fn review_key(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    fn review_click(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn w53_review_filter_escape_closes_combo_before_window_and_reopen_has_own_ids() {
        for time_window in [false, true] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 420.0));
            let old = ReviewWindow::new(17, "Same app", false, false);
            let new = ReviewWindow::new(17, "Same app", false, false);
            let mut filter = ReviewFilter { order: ReviewOrder::Helpful, ..ReviewFilter::default() };
            let mut paint = |events, view_id| {
                let mut control = None;
                let mut closed = false;
                review_frame(&ctx, screen, events, |ui| {
                    let popup_was_open = egui::Popup::is_any_open(ui.ctx());
                    let (order, window) = ui.horizontal_wrapped(|ui| review_filter_combos(ui, view_id, &mut filter)).inner;
                    control = Some(if time_window { window.expect("helpful time window") } else { order });
                    closed = review_close_on_escape(ui, popup_was_open, false, false);
                });
                (control.unwrap(), closed)
            };
            let (first, _) = paint(vec![], old.view_id);
            let (other, _) = paint(vec![], new.view_id);
            assert_ne!(first.id, other.id);
            assert!(!egui::ComboBox::is_open(&ctx, other.id));
            let (control, _) = paint(vec![], old.view_id);
            let p = control.rect.center();
            paint(review_click(p, true), old.view_id);
            let (control, closed) = paint(review_click(p, false), old.view_id);
            assert!(!closed && egui::ComboBox::is_open(&ctx, control.id));
            let (same, closed) = paint(vec![review_key(egui::Key::Escape, true)], old.view_id);
            assert!(!closed, "Escape belongs to the previously open combo");
            assert!(!egui::ComboBox::is_open(&ctx, same.id));
            paint(vec![review_key(egui::Key::Escape, false)], old.view_id);
            let (_, closed) = paint(vec![review_key(egui::Key::Escape, true)], old.view_id);
            assert!(closed, "the next Escape belongs to the window");
        }
    }

    #[test]
    fn w53_review_long_card_collapse_restores_its_top_and_disconnect_retires_expansion() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(500.0, 260.0));
        let mut window = ReviewWindow::new(17, "Fixture", false, false);
        let row = model::AppReview { id: "the-long-review".into(), text: "Wind keeps moving through the tall grass. ".repeat(180), ..Default::default() };
        window.expanded.insert(row.id.clone());
        let paint = |window: &mut ReviewWindow, events, explicit_offset: Option<f32>| {
            let mut result = None;
            review_frame(&ctx, screen, events, |ui| {
                let expected_id = ui.make_persistent_id(egui::IdSalt::new(window.scroll_salt()));
                let painted = window.show_review_scroll(ui, None, explicit_offset, |window, ui| {
                    ui.add_space(320.0);
                    let card = window.public_review_card(ui, &theme, &row);
                    ui.add_space(600.0);
                    (card.response.rect, card.inner.map(|toggle| toggle.rect))
                });
                result = Some((painted.id, expected_id, painted.inner_rect, painted.inner.0, painted.inner.1));
            });
            let (scroll_id, expected_id, view, card, toggle) = result.unwrap();
            assert_eq!(scroll_id, expected_id);
            (view, card, toggle.unwrap())
        };
        let (view, card, toggle) = paint(&mut window, vec![], None);
        assert!(card.height() > view.height());
        let (view, _, toggle) = paint(&mut window, vec![], Some(toggle.center().y - view.center().y));
        let p = toggle.center();
        assert!(view.contains(p), "the user reached the long review footer");
        paint(&mut window, review_click(p, true), None);
        paint(&mut window, review_click(p, false), None);
        assert!(matches!(window.pending_scroll, Some(PendingReviewScroll::Anchor(_))));
        let (view, card, _) = paint(&mut window, vec![], None);
        assert!((card.top() - view.top()).abs() < 16.0, "{card:?} not anchored in {view:?}");
        assert!(window.pending_scroll.is_none());
        let (view, settled, _) = paint(&mut window, vec![], None);
        assert!((settled.top() - view.top()).abs() < 16.0, "{settled:?} drifted out of {view:?}");
        assert!(!window.expanded.contains(&row.id));
        window.expanded.insert(row.id.clone());
        let visit = feed_visit(17, 1, 3, "english");
        window.history.select(visit.clone());
        let first = scoped_request(&mut window.history, None);
        window.history.receive(&visit, &first, &page(&[row.id.as_str()], 2, Some("next")));
        let append = scoped_request(&mut window.history, Some("next"));
        window.history.receive(&visit, &append, &page(&["another"], 2, None));
        assert!(window.expanded.contains(&row.id));
        window.disconnect();
        assert!(window.expanded.is_empty());
        assert_eq!(window.pending_scroll, Some(PendingReviewScroll::Top));
    }

    #[test]
    fn w53_review_collapse_keyboard_focus_disconnect_and_counterexamples() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(500.0, 260.0));
        let mut window = ReviewWindow::new(17, "Fixture", false, false);
        let row = model::AppReview {
            id: "the-long-review".into(),
            text: "Wind keeps moving through the tall grass. ".repeat(180),
            ..Default::default()
        };
        window.expanded.insert(row.id.clone());
        let paint_card = |window: &mut ReviewWindow, events, explicit_offset: Option<f32>| {
            let mut result = None;
            review_frame(&ctx, screen, events, |ui| {
                let expected_id = ui.make_persistent_id(egui::IdSalt::new(window.scroll_salt()));
                let painted = window.show_review_scroll(ui, None, explicit_offset, |window, ui| {
                    ui.add_space(320.0);
                    let card = window.public_review_card(ui, &theme, &row);
                    ui.add_space(600.0);
                    (card.response.rect, card.inner.map(|toggle| (toggle.id, toggle.rect)))
                });
                result = Some((painted.id, expected_id, painted.inner_rect, painted.inner.0, painted.inner.1));
            });
            let (scroll_id, expected_id, view, card, toggle) = result.unwrap();
            assert_eq!(scroll_id, expected_id);
            let (toggle_id, toggle_rect) = toggle.unwrap();
            (scroll_id, view, card, toggle_id, toggle_rect)
        };

        // Keyboard Enter collapse anchors the card on the first paint and keeps
        // focus on the card's stable toggle ID without stealing editor focus.
        let (first_scroll_id, view, _, _, toggle_rect) = paint_card(&mut window, vec![], None);
        let (_, view, _, toggle_id, toggle_rect) =
            paint_card(&mut window, vec![], Some(toggle_rect.center().y - view.center().y));
        assert!(view.contains(toggle_rect.center()));
        ctx.memory_mut(|m| m.request_focus(toggle_id));
        paint_card(&mut window, vec![], None);
        assert!(ctx.memory(|m| m.has_focus(toggle_id)));
        paint_card(&mut window, vec![review_key(egui::Key::Enter, true)], None);
        assert!(!window.expanded.contains(&row.id));
        assert!(matches!(window.pending_scroll, Some(PendingReviewScroll::Anchor(_))));
        let (_, view, card, collapsed_toggle_id, _) =
            paint_card(&mut window, vec![review_key(egui::Key::Enter, false)], None);
        assert!((card.top() - view.top()).abs() < 16.0, "{card:?} not anchored in {view:?}");
        assert_eq!(collapsed_toggle_id, toggle_id);
        assert!(ctx.memory(|m| m.has_focus(collapsed_toggle_id)));
        assert!(!window.focus_editor);
        let (_, view, settled, _, _) = paint_card(&mut window, vec![], None);
        assert!((settled.top() - view.top()).abs() < 16.0, "{settled:?} drifted out of {view:?}");

        // Disconnect before the queued anchor paints must retire both the
        // pre-disconnect anchor and the old card focus, resetting scroll to top.
        window.expanded.insert(row.id.clone());
        let (_, view, _, _, toggle_rect) = paint_card(&mut window, vec![], None);
        let target_offset = window.scroll_offset + toggle_rect.center().y - view.center().y;
        let (_, view, _, old_toggle_id, toggle_rect) =
            paint_card(&mut window, vec![], Some(target_offset));
        assert!(view.contains(toggle_rect.center()));
        ctx.memory_mut(|m| m.request_focus(old_toggle_id));
        paint_card(&mut window, vec![], None);
        paint_card(&mut window, vec![review_key(egui::Key::Space, true)], None);
        assert!(matches!(window.pending_scroll, Some(PendingReviewScroll::Anchor(_))));
        window.disconnect();
        assert!(window.expanded.is_empty());
        assert_eq!(window.pending_scroll, Some(PendingReviewScroll::Top));
        let (_, _, _, new_toggle_id, _) =
            paint_card(&mut window, vec![review_key(egui::Key::Space, false)], None);
        assert_eq!(window.scroll_offset, 0.0);
        assert_ne!(new_toggle_id, old_toggle_id);
        assert!(ctx.memory(|m| m.focused()).is_none());

        // Independent counterexample 1: a reopened ReviewWindow for the same app
        // owns a distinct ScrollArea ID and starts cleanly at offset 0.
        let mut reopened = ReviewWindow::new(17, "Fixture", false, false);
        assert_ne!(reopened.scroll_salt(), window.scroll_salt());
        let (reopened_scroll_id, _, _, _, _) = paint_card(&mut reopened, vec![], None);
        assert_ne!(reopened_scroll_id, first_scroll_id);
        assert_eq!(reopened.scroll_offset, 0.0);

        // Independent counterexample 2: collapsing a card whose top is already
        // inside the viewport must not jump or overwrite the user's scroll offset.
        let visible_ctx = egui::Context::default();
        ui::install_fonts(&visible_ctx);
        let tall = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(500.0, 560.0));
        let mut visible_window = ReviewWindow::new(17, "Fixture", false, false);
        let moderate = model::AppReview {
            id: "visible-top-review".into(),
            text: "Short review line. ".repeat(34),
            ..Default::default()
        };
        visible_window.expanded.insert(moderate.id.clone());
        let paint_visible = |window: &mut ReviewWindow, events, explicit_offset: Option<f32>| {
            let mut result = None;
            review_frame(&visible_ctx, tall, events, |ui| {
                let painted = window.show_review_scroll(ui, None, explicit_offset, |window, ui| {
                    ui.add_space(120.0);
                    let card = window.public_review_card(ui, &theme, &moderate);
                    ui.add_space(600.0);
                    (card.response.rect, card.inner.map(|toggle| toggle.rect))
                });
                result = Some((painted.inner_rect, painted.inner.0, painted.inner.1));
            });
            let (view, card, toggle) = result.unwrap();
            (view, card, toggle.unwrap())
        };
        let (view, card, toggle) = paint_visible(&mut visible_window, vec![], Some(40.0));
        assert!(card.top() > view.top() + 16.0, "card top should stay inside viewport: {card:?}");
        assert!(view.contains(toggle.center()), "toggle should be clickable without scrolling past top");
        let p = toggle.center();
        paint_visible(&mut visible_window, review_click(p, true), None);
        paint_visible(&mut visible_window, review_click(p, false), None);
        assert!(!visible_window.expanded.contains(&moderate.id));
        assert!(visible_window.pending_scroll.is_none());
        let (_, collapsed, _) = paint_visible(&mut visible_window, vec![], None);
        assert!((visible_window.scroll_offset - 40.0).abs() < 1.0);
        assert!((collapsed.top() - card.top()).abs() < 1.0);

        // Independent counterexample 3: resuming a draft clears any stale
        // collapse anchor so editor focus owns scrolling.
        let mut draft = ReviewWindow::new(17, "Fixture", true, true);
        draft.draft_needs_resume = true;
        draft.own_read = Some(Ok(None));
        draft.ticket = Some(Arc::new(()));
        draft.pending_scroll = Some(PendingReviewScroll::Anchor(320.0));
        draft.resume_draft();
        assert!(draft.focus_editor);
        assert!(draft.pending_scroll.is_none());
    }

    #[test]
    fn w53_review_show_scroll_and_disconnect_path() {
        let egui = egui::Context::default();
        ui::install_fonts(&egui);
        let theme = Theme::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 520.0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let me = 76561198000000017;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: me, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut window = ReviewWindow::new(17, "Fixture", false, false);
        let long_row = model::AppReview {
            id: "the-long-review".into(),
            text: "Wind keeps moving through the tall grass. ".repeat(180),
            ..Default::default()
        };

        let show_once = |window: &mut ReviewWindow, state: &client::State, events: Vec<egui::Event>,
                         registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
            let mut open = false;
            review_frame(&egui, screen, events, |ui| {
                let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, registry, actions);
                open = window.show(ui, &theme, &mut ctx);
            });
            open
        };

        assert!(show_once(&mut window, &state, vec![], &mut registry, &mut actions));
        let mut request = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::LoadAppReviewsScoped { request: receipt, .. } = cmd {
                request = Some(receipt);
            }
        }
        let request = request.expect("real ReviewWindow::show should request scoped reviews");
        {
            let event = client::Event::AppReviewsScoped {
                request,
                result: Ok(model::AppReviews {
                    total: 2,
                    items: vec![
                        model::AppReview { id: "above".into(), text: "Short review.".into(), ..Default::default() },
                        long_row.clone(),
                    ],
                    ..Default::default()
                }),
            };
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            window.on_event(&event, &mut ctx);
        }
        assert!(window.history.current.as_ref().is_some_and(|page| {
            page.items.iter().any(|row| row.id == long_row.id)
        }), "scoped review was not admitted by the real show/event path");
        assert!(show_once(&mut window, &state, vec![], &mut registry, &mut actions));
        let collapsed = window.scroll_geometry.expect("collapsed review scrollport");
        window.expanded.insert(long_row.id.clone());
        for _ in 0..2 {
            assert!(show_once(&mut window, &state, vec![], &mut registry, &mut actions));
        }
        let expanded = window.scroll_geometry.expect("expanded review scrollport");
        let viewport = expanded.visible_rect;
        let (_, expected_height) = review_window_metrics(screen.width(), screen.height());
        assert!(viewport.is_positive() && screen.contains_rect(viewport), "{viewport:?}");
        assert!(
            (viewport.height() - expected_height).abs() < 2.0,
            "modal header must leave the full scrollport visible: expected {expected_height}, got {viewport:?}",
        );
        assert_eq!(expanded.layer, collapsed.layer);
        assert!(
            expanded.content_height - collapsed.content_height >= 400.0
                && expanded.content_height - viewport.height() >= 400.0,
            "expanded content must overflow: collapsed={}, expanded={}, viewport={viewport:?}",
            collapsed.content_height, expanded.content_height,
        );

        let wheel = |phase, dy| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, dy),
            phase,
            source: egui::MouseWheelSource::Trackpad,
            modifiers: egui::Modifiers::NONE,
        };
        let gesture = |window: &mut ReviewWindow, registry: &mut extensions::Registry,
                       actions: &mut Vec<extensions::Action>, pointer: egui::Pos2, over_scrollport: bool| {
            assert!(show_once(window, &state, vec![egui::Event::PointerMoved(pointer)], registry, actions));
            if over_scrollport {
                let geometry = window.scroll_geometry.expect("hovered review scrollport");
                assert!(geometry.visible_rect.contains(pointer));
                assert_eq!(egui.layer_id_at(pointer), Some(geometry.layer), "scrollport must own wheel input");
                assert!(egui.input(|i| i.focused && i.pointer.interact_pos() == Some(pointer)));
            }
            assert!(show_once(window, &state, vec![wheel(egui::TouchPhase::Start, 0.0)], registry, actions));
            for _ in 0..4 {
                assert!(show_once(window, &state, vec![wheel(egui::TouchPhase::Move, -100.0)], registry, actions));
            }
            assert!(show_once(window, &state, vec![wheel(egui::TouchPhase::End, 0.0)], registry, actions));
            // The ScrollArea applies wheel input after laying out the current
            // contents; sample the viewport offset after the gesture has painted.
            assert!(show_once(window, &state, vec![], registry, actions));
        };

        // A wheel over the area outside the scrollport must not move it.
        let outside = egui::pos2(viewport.center().x, screen.top() + 1.0);
        assert!(!viewport.contains(outside));
        gesture(&mut window, &mut registry, &mut actions, outside, false);
        assert_eq!(window.scroll_offset, 0.0, "wheel outside the scrollport moved reviews");

        // Route the same real wheel input into the visibly expanded modal.
        gesture(&mut window, &mut registry, &mut actions, viewport.center(), true);
        assert!(window.scroll_offset >= 200.0, "expected scrolled modal offset, got {}", window.scroll_offset);

        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            window.on_event(&offline, &mut ctx);
        }
        assert!(window.expanded.is_empty());
        assert_eq!(window.pending_scroll, Some(PendingReviewScroll::Top));
        assert!(show_once(&mut window, &state, vec![], &mut registry, &mut actions));
        assert_eq!(window.scroll_offset, 0.0);
        assert!(window.pending_scroll.is_none());

        // Gamepad Back (B) reaches the modal as an unmodified Escape press.
        assert!(!show_once(
            &mut window, &state, vec![review_key(egui::Key::Escape, true)], &mut registry, &mut actions,
        ), "Back must still close the review modal after disconnect");
    }

    // The client is an isolated sender: no Steam session or network is created.
    // Count real show-path commands, and fail if any write is ever replayed.
    fn reopen_review_commands(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
        expected_app: AppId,
    ) -> (usize, Vec<Weak<()>>) {
        let mut own = 0;
        let mut public = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::LoadMyReview { app_id } => {
                    assert_eq!(app_id, expected_app);
                    own += 1;
                }
                Command::LoadAppReviewsScoped { app_id, request, cursor, .. } => {
                    assert_eq!(app_id, expected_app);
                    assert!(cursor.is_none());
                    public.push(request);
                }
                Command::PostReview { .. } | Command::DeleteReview { .. } => {
                    panic!("a reopen/read frame must not replay a write");
                }
                _ => panic!("unexpected review fixture command"),
            }
        }
        (own, public)
    }

    #[test]
    fn w53_m36z_review_reopen_accepts_deferred_read_without_second_load_or_write() {
        for (deleted, write_on_reopen) in [(false, false), (false, true), (true, false), (true, true)] {
            let egui = egui::Context::default();
            ui::install_fonts(&egui);
            let theme = Theme::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 520.0));
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let me = 76561198000000017;
            let mut state = client::State::default();
            state.apply(&client::Event::LoggedIn { steam_id: me, account: "fixture".into() });
            state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 1 });
            state.apply(&client::Event::Link(client::Link::Online));
            let local = local::LocalState::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let show = |window: &mut ReviewWindow, state: &client::State, events: Vec<egui::Event>,
                        registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
                let mut open = false;
                review_frame(&egui, screen, events, |ui| {
                    let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, registry, actions);
                    open = window.show(ui, &theme, &mut ctx);
                });
                open
            };
            let deliver = |window: &mut ReviewWindow, state: &mut client::State, event: &client::Event,
                           registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
                state.apply(event);
                let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, registry, actions);
                window.on_event(event, &mut ctx);
            };

            let mut old = ReviewWindow::new(17, "Fixture", true, false);
            assert!(show(&mut old, &state, vec![], &mut registry, &mut actions));
            let (loads, public) = reopen_review_commands(&mut rx, 17);
            assert_eq!((loads, public.len()), (1, 1));
            let retired_ticket = Arc::new(());
            deliver(&mut old, &mut state, &client::Event::MyReview {
                app_id: 17, ticket: retired_ticket.clone(),
                result: Ok(Some(model::UserReview {
                    app_id: 17, text: "old confirmed fixture".into(), ..Default::default()
                })),
            }, &mut registry, &mut actions);
            old.editing = !deleted;
            old.text = "old submitted draft".into();
            old.recommended = Some(true);
            old.public = Some(false);
            old.allow_comments = Some(false);
            old.confirm_delete = deleted;
            let (consumed_ticket, old_request) = old.begin(deleted).expect("synthetic old write admission");
            assert!(Arc::ptr_eq(&consumed_ticket, &retired_ticket));
            assert!(old.matches_request(&old_request, deleted));
            // A matching delete admission would close its confirmation dialog
            // immediately in the production path; the write remains pending.
            old.confirm_delete = false;
            assert!(show(&mut old, &state, vec![], &mut registry, &mut actions));
            assert!(!show(&mut old, &state, vec![review_key(egui::Key::Escape, true)], &mut registry, &mut actions));
            let old_view = old.view_id;
            drop(old);
            assert_eq!(reopen_review_commands(&mut rx, 17).0, 0);

            let mut reopened = ReviewWindow::new(17, "Fixture", true, write_on_reopen);
            assert!(show(&mut reopened, &state, vec![review_key(egui::Key::Escape, false)], &mut registry, &mut actions));
            assert_ne!(reopened.view_id, old_view);
            let (loads, mut public) = reopen_review_commands(&mut rx, 17);
            assert_eq!((loads, public.len()), (1, 1), "reopen really sends one own read");
            let old_public = public.pop().unwrap();
            assert!(old_public.upgrade().is_some());
            assert!(reopened.loaded && reopened.waiting && reopened.ticket.is_none());
            assert!(reopened.pending.is_none() && !reopened.confirm_delete);

            // Original actor FIFO: old successful write, then the deferred
            // read in the same event drain, before another call to show.
            let fresh = Arc::new(());
            deliver(&mut reopened, &mut state, &client::Event::ReviewSaved {
                app_id: 17, request: old_request.clone(), deleted, result: Ok(()),
            }, &mut registry, &mut actions);
            assert!(reopened.loaded && reopened.waiting, "the accepted current read must survive");
            assert!(reopened.own_read.is_none() && reopened.ticket.is_none());
            assert!(reopened.pending.is_none() && !reopened.confirm_delete);
            assert!(reopened.posting_options().is_none() && reopened.text.is_empty());
            assert!(old_public.upgrade().is_none(), "independent public list refresh must survive too");
            deliver(&mut reopened, &mut state, &client::Event::MyReview {
                app_id: 17, ticket: fresh.clone(),
                result: Ok((!deleted).then(|| model::UserReview {
                    app_id: 17, text: "fresh deferred result".into(), ..Default::default()
                })),
            }, &mut registry, &mut actions);
            assert!(reopened.loaded && !reopened.waiting);
            assert!(reopened.ticket.as_ref().is_some_and(|t| Arc::ptr_eq(t, &fresh)));
            assert!(!reopened.ticket.as_ref().is_some_and(|t| Arc::ptr_eq(t, &retired_ticket)));
            let observed = reopened.own_read.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(observed.as_ref().map(|r| r.text.as_str()),
                (!deleted).then_some("fresh deferred result"));
            assert_eq!(reopened.text, if write_on_reopen && !deleted { "fresh deferred result" } else { "" });
            assert!(reopened.public.is_none() && reopened.allow_comments.is_none());
            deliver(&mut reopened, &mut state, &client::Event::AppReviewsScoped {
                request: old_public, result: page(&["stale-public"], 1, None),
            }, &mut registry, &mut actions);
            assert!(reopened.history.current.is_none());

            assert!(show(&mut reopened, &state, vec![], &mut registry, &mut actions));
            let (loads, mut public) = reopen_review_commands(&mut rx, 17);
            assert_eq!((loads, public.len()), (0, 1), "no second own load, but public feed refreshes");
            deliver(&mut reopened, &mut state, &client::Event::AppReviewsScoped {
                request: public.pop().unwrap(), result: page(&["current-public"], 1, None),
            }, &mut registry, &mut actions);
            assert_eq!(reopened.history.current.as_ref().unwrap().items[0].id, "current-public");
            assert!(show(&mut reopened, &state, vec![], &mut registry, &mut actions));
            let (loads, public) = reopen_review_commands(&mut rx, 17);
            assert_eq!((loads, public.len()), (0, 0));
            assert!(reopened.ticket.as_ref().is_some_and(|t| Arc::ptr_eq(t, &fresh)));
            assert!(reopened.pending.is_none() && !reopened.confirm_delete);
            assert!(!reopened.matches_request(&old_request, deleted));
        }
    }

    #[test]
    fn w53_m36z_review_reopen_invalidates_idle_read_but_not_other_scope_or_pending_write() {
        let egui = egui::Context::default();
        ui::install_fonts(&egui);
        let theme = Theme::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 520.0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let me = 76561198000000017;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: me, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let show = |window: &mut ReviewWindow, state: &client::State,
                    registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
            let mut open = false;
            review_frame(&egui, screen, vec![], |ui| {
                let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, registry, actions);
                open = window.show(ui, &theme, &mut ctx);
            });
            open
        };
        let deliver = |window: &mut ReviewWindow, state: &mut client::State, event: &client::Event,
                       registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
            state.apply(event);
            let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, registry, actions);
            window.on_event(event, &mut ctx);
        };
        let mut window = ReviewWindow::new(17, "Fixture", true, false);
        assert!(show(&mut window, &state, &mut registry, &mut actions));
        let (loads, mut public) = reopen_review_commands(&mut rx, 17);
        assert_eq!((loads, public.len()), (1, 1));
        let original_public = public.pop().unwrap();
        let unrelated = Arc::new(());
        let unrelated_success = client::Event::ReviewSaved {
            app_id: 17, request: unrelated.clone(), deleted: false, result: Ok(()),
        };
        // Different App and another request's failure must not clear an actual wait.
        for event in [
            client::Event::ReviewSaved { app_id: 18, request: unrelated.clone(), deleted: false, result: Ok(()) },
            client::Event::ReviewSaved { app_id: 17, request: unrelated.clone(), deleted: false, result: Err("other write failed".into()) },
        ] {
            deliver(&mut window, &mut state, &event, &mut registry, &mut actions);
            assert!(window.loaded && window.waiting && original_public.upgrade().is_some());
        }
        let initial_ticket = Arc::new(());
        deliver(&mut window, &mut state, &client::Event::MyReview {
            app_id: 17, ticket: initial_ticket.clone(), result: Ok(None),
        }, &mut registry, &mut actions);
        assert!(window.loaded && !window.waiting && window.own_read.is_some());
        // No read was pending: retain existing invalidation/reload semantics.
        deliver(&mut window, &mut state, &unrelated_success, &mut registry, &mut actions);
        assert!(!window.loaded && !window.waiting && window.ticket.is_none() && window.own_read.is_none());
        assert!(original_public.upgrade().is_none());
        assert!(show(&mut window, &state, &mut registry, &mut actions));
        let (loads, public) = reopen_review_commands(&mut rx, 17);
        assert_eq!((loads, public.len()), (1, 1));

        let fresh_ticket = Arc::new(());
        deliver(&mut window, &mut state, &client::Event::MyReview {
            app_id: 17, ticket: fresh_ticket.clone(), result: Ok(None),
        }, &mut registry, &mut actions);
        window.editing = true;
        window.text = "retryable fixture draft".into();
        window.recommended = Some(true);
        window.public = Some(false);
        window.allow_comments = Some(true);
        let (_, current_request) = window.begin(false).unwrap();
        deliver(&mut window, &mut state, &unrelated_success, &mut registry, &mut actions);
        assert!(window.matches_request(&current_request, false));
        assert!(window.loaded && !window.waiting);
        deliver(&mut window, &mut state, &client::Event::ReviewSaved {
            app_id: 17, request: current_request, deleted: false, result: Err("current write failed".into()),
        }, &mut registry, &mut actions);
        assert!(window.pending.is_none() && window.ticket.is_none());
        assert!(!window.loaded && !window.waiting && window.own_read.is_none());
        assert_eq!(window.text, "retryable fixture draft");
        assert!(window.draft_needs_resume && window.posting_options().is_none());
        assert!(show(&mut window, &state, &mut registry, &mut actions));
        let (loads, mut public) = reopen_review_commands(&mut rx, 17);
        assert_eq!((loads, public.len()), (1, 1));

        // A write event has no separate login in its UI payload. Exercise the
        // real bound-visit guard with a different current login before a new
        // view is bound; transport's old-login fencing remains unchanged.
        let old_scope = window.visit;
        state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 2 });
        assert_ne!(state.launch_epoch, old_scope.unwrap().login);
        let pre_login_public = public.pop().unwrap();
        let editor_id = window.editor_id;
        deliver(&mut window, &mut state, &unrelated_success, &mut registry, &mut actions);
        assert_eq!(window.visit, old_scope);
        assert_eq!(window.editor_id, editor_id);
        assert!(window.loaded && window.waiting && pre_login_public.upgrade().is_some());
        assert!(window.ticket.is_none() && window.pending.is_none());
        let (loads, public) = reopen_review_commands(&mut rx, 17);
        assert_eq!((loads, public.len()), (0, 0));
    }

    #[test]
    fn w53_m49s_review_cross_game_cancel_reopen_retires_old_draft() {
        for deleted in [false, true] {
            let egui = egui::Context::default();
            ui::install_fonts(&egui);
            let theme = Theme::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1440.0, 1000.0));
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let me = 76561198000000017;
            let mut state = client::State::default();
            state.apply(&client::Event::LoggedIn { steam_id: me, account: "fixture".into() });
            state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 1 });
            state.apply(&client::Event::Link(client::Link::Online));
            let local = local::LocalState::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let mut frames = crate::test_textures::FrameTextures::default();
            let mut show = |window: &mut ReviewWindow, events: Vec<egui::Event>,
                        registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
                let mut open = false;
                let cancel_label = t!("Cancel").to_string();
                let mut output = egui.run_ui(
                    egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        let mut ctx = extensions::Ctx::new(
                            &state, &local, &theme, 1.0, &client, registry, actions,
                        );
                        open = window.show(ui, &theme, &mut ctx);
                    },
                );
                frames.with_frame(&mut output, |_, output| {
                    let cancel = output.shapes.iter().find_map(|clip| match &clip.shape {
                        egui::Shape::Text(text) if text.galley.job.text == cancel_label => {
                            let pos = text.pos + text.galley.rect.center().to_vec2();
                            clip.clip_rect.contains(pos).then_some(pos)
                        }
                        _ => None,
                    });
                    (open, cancel)
                })
            };
            let deliver = |window: &mut ReviewWindow, event: client::Event,
                           registry: &mut extensions::Registry, actions: &mut Vec<extensions::Action>| {
                let mut ctx = extensions::Ctx::new(
                    &state, &local, &theme, 1.0, &client, registry, actions,
                );
                window.on_event(&event, &mut ctx);
            };
            let own = |app_id, ticket: Arc<()>, text: &str| client::Event::MyReview {
                app_id,
                ticket,
                result: Ok(Some(model::UserReview { app_id, text: text.into(), ..Default::default() })),
            };

            let mut old = ReviewWindow::new(17, "Old", true, true);
            assert!(show(&mut old, vec![], &mut registry, &mut actions).0);
            assert_eq!(reopen_review_commands(&mut rx, 17).0, 1);
            let old_ticket = Arc::new(());
            deliver(&mut old, own(17, old_ticket.clone(), "old confirmed review"),
                &mut registry, &mut actions);
            old.text = "old submitted draft".into();
            old.recommended = Some(true);
            old.public = Some(true);
            old.allow_comments = Some(false);
            old.confirm_delete = deleted;
            // Do not send a write. Only allocate the real editor's synthetic request identity.
            let (used_ticket, old_request) = old.begin(deleted).unwrap();
            assert!(Arc::ptr_eq(&used_ticket, &old_ticket));
            old.confirm_delete = false;
            drop(old);

            let mut other = ReviewWindow::new(18, "Other", true, true);
            assert!(show(&mut other, vec![], &mut registry, &mut actions).0);
            assert_eq!(reopen_review_commands(&mut rx, 18).0, 1);
            let other_ticket = Arc::new(());
            deliver(&mut other, own(18, other_ticket.clone(), "other saved review"),
                &mut registry, &mut actions);
            other.text = "other unsaved edit".into();
            other.recommended = Some(false);
            other.public = Some(false);
            other.allow_comments = Some(true);
            assert!(show(&mut other, vec![], &mut registry, &mut actions).0);
            let other_editor = other.editor_id;
            let old_success = || client::Event::ReviewSaved {
                app_id: 17, request: old_request.clone(), deleted, result: Ok(()),
            };
            deliver(&mut other, old_success(), &mut registry, &mut actions);
            deliver(&mut other, own(17, Arc::new(()), "stale different-game result"),
                &mut registry, &mut actions);
            assert_eq!(other.text, "other unsaved edit");
            assert_eq!(other.editor_id, other_editor, "old game must not retire the current editor");
            assert_eq!(other.posting_options(), Some((false, false, true)));
            assert!(other.ticket.as_ref().is_some_and(|ticket| Arc::ptr_eq(ticket, &other_ticket)));
            assert!(!other.draft_needs_resume && !other.waiting);

            // Click the actual painted Cancel button, with its visible position
            // derived from the same output the texture guard consumed.
            let (open, cancel) = show(&mut other, vec![], &mut registry, &mut actions);
            assert!(open);
            let cancel = cancel.expect("current draft must have a visible Cancel button");
            assert!(show(&mut other, review_click(cancel, true), &mut registry, &mut actions).0);
            assert!(show(&mut other, review_click(cancel, false), &mut registry, &mut actions).0);
            assert!(!other.editing && other.text.is_empty() && other.posting_options().is_none());
            assert!(matches!(other.own_read.as_ref(), Some(Ok(Some(r))) if r.text == "other saved review"));
            assert_ne!(other.editor_id, other_editor);
            assert_eq!(reopen_review_commands(&mut rx, 18).0, 0);
            drop(other);

            let mut reopened = ReviewWindow::new(17, "Old", true, true);
            assert!(show(&mut reopened, vec![], &mut registry, &mut actions).0);
            assert_eq!(reopen_review_commands(&mut rx, 17).0, 1);
            // The previous terminal can precede the deferred read in this visit.
            deliver(&mut reopened, old_success(), &mut registry, &mut actions);
            assert!(reopened.waiting && reopened.ticket.is_none() && reopened.text.is_empty());
            let fresh_ticket = Arc::new(());
            deliver(&mut reopened, own(17, fresh_ticket.clone(), "fresh old-game review"),
                &mut registry, &mut actions);
            assert_eq!(reopened.text, "fresh old-game review");
            assert!(reopened.ticket.as_ref().is_some_and(|ticket| Arc::ptr_eq(ticket, &fresh_ticket)));
            let retained_editor = reopened.editor_id;
            reopened.text = "fresh unsaved edit after reopen".into();
            deliver(&mut reopened, own(18, Arc::new(()), "stale cancelled-game result"),
                &mut registry, &mut actions);
            deliver(&mut reopened, client::Event::ReviewSaved {
                app_id: 17, request: old_request, deleted, result: Err("retired request failure".into()),
            }, &mut registry, &mut actions);
            assert!(show(&mut reopened, vec![], &mut registry, &mut actions).0);
            assert_eq!(reopened.editor_id, retained_editor);
            assert_eq!(reopened.text, "fresh unsaved edit after reopen");
            assert_eq!(reopen_review_commands(&mut rx, 17).0, 0);
        }
    }
    #[test]
    fn w53_review_narrow_rows_and_delete_stay_inside_content_at_scaled_widths() {
        let theme = Theme::default();
        let row = model::AppReview {
            id: "long".into(), minutes_played: u64::MAX, helpful: u32::MAX,
            early_access: true, free: true, text: "A long public review. ".repeat(80),
            ..Default::default()
        };
        let mine = model::UserReview {
            posted: "Publicado el miércoles, veintisiete de septiembre de dos mil veintiséis".into(),
            ..Default::default()
        };
        let within_x = |outer: egui::Rect, inner: egui::Rect| {
            assert!(inner.left() >= outer.left() - 1.0 && inner.right() <= outer.right() + 1.0,
                "horizontal overflow: {inner:?} outside {outer:?}");
        };
        for (width, height) in [(320.0, 240.0), (400.0, 320.0), (1280.0, 800.0)] {
            for zoom in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width / zoom, height / zoom));
                let mut window = ReviewWindow::new(17, "Fixture", true, false);
                for pass in 0..2 {
                    review_frame(&ctx, screen, vec![], |ui| {
                        let content = ui.ctx().content_rect();
                        let width = review_modal_width(content.width(), review_window_metrics(content.width(), content.height()).0);
                        let rows = ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(width);
                            let available = ui.max_rect();
                            let card = window.public_review_card(ui, &theme, &row);
                            let own = window.own_review_controls(ui, &theme, &mine);
                            let empty = window.empty_review_controls(ui, &theme);
                            (available, card.response.rect, card.inner.unwrap().rect, own.rect, empty.rect)
                        });
                        if pass == 1 {
                            let (available, card, footer, own, empty) = rows.inner;
                            for rect in [card, footer, own, empty] {
                                within_x(available, rect);
                            }
                        }
                        let dialog = review_delete_prompt(ui, &theme, window.view_id);
                        if pass == 1 {
                            within_x(content, dialog.response.rect);
                            assert!(dialog.response.rect.top() >= content.top() - 1.0);
                            assert!(dialog.response.rect.bottom() <= content.bottom() + 1.0);
                            assert_eq!(dialog.inner, (false, false));
                        }
                    });
                }
            }
        }

        // Shrinking an open delete modal from wide 1x directly to narrow 1.42x
        // must keep the modal inside content on the very first narrowed frame.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let window = ReviewWindow::new(17, "Fixture", true, false);
        let wide = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
        for _ in 0..2 {
            review_frame(&ctx, wide, vec![], |ui| {
                let _ = review_delete_prompt(ui, &theme, window.view_id);
            });
        }
        ctx.set_zoom_factor(1.42);
        let narrow = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0 / 1.42, 240.0 / 1.42));
        for _ in 0..2 {
            review_frame(&ctx, narrow, vec![], |ui| {
                let content = ui.ctx().content_rect();
                let dialog = review_delete_prompt(ui, &theme, window.view_id);
                within_x(content, dialog.response.rect);
                assert!(dialog.response.rect.top() >= content.top() - 1.0);
                assert!(dialog.response.rect.bottom() <= content.bottom() + 1.0);
                assert_eq!(dialog.inner, (false, false));
            });
        }
    }

    #[test]
    fn w53_review_preview_keeps_utf8_and_nearby_word_boundaries() {
        assert_eq!(review_preview(&"短".repeat(600)), None);
        let prose = format!("{} complete {}", "read ".repeat(118), "oversized".repeat(90));
        let snippet = review_preview(&prose).unwrap();
        assert!(snippet.ends_with(" complete…"));
        let cjk = review_preview(&"评".repeat(601)).unwrap();
        assert_eq!(cjk.chars().count(), 601);
        assert!(cjk.ends_with('…'));
    }
}
