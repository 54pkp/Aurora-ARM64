//! The manager/Library-root read-only Hidden Games surface. This module has
//! no Frame, client/action sink, mutable library handle, or Settings routes.
use super::{
    AccountHiddenRow, PreviewInput, PreviewVisit, preview_return_active,
    super::{
        RecordingContactDown, focus::{Focus, Hit, Place}, paint, recording_contact_edges,
        steam_skin::{SpMetrics, SpPalette},
        steam_ui::primitives::{SpCapsuleStyle, sp_capsule_card, sp_row_action, sp_row_info},
    },
};
use egui::{Align2, Color32, Id, Rect, Stroke, Ui, pos2, vec2};
use i18n::t;
use ::ui::widgets as widgets;
use model::{AppId, art};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum History {
    #[default]
    Unknown,
    Never,
    Played(u64),
}

impl History {
    pub(super) fn from_record(last: Option<u64>, playtime_minutes: u64) -> Self {
        match last {
            // An omitted record/field is not proof that this user never played.
            Some(0) if playtime_minutes == 0 => Self::Never,
            Some(ts @ 1..=253_402_300_799) => Self::Played(ts),
            _ => Self::Unknown,
        }
    }

    fn date(self) -> Option<(i64, u32, u32)> {
        match self {
            Self::Played(ts) => Some(super::super::steam_ui::library::historical_local_date(ts)),
            _ => None,
        }
    }

    fn label(self) -> String { self.label_with_date(self.date()) }

    fn label_with_date(self, date: Option<(i64, u32, u32)>) -> String {
        match self {
            Self::Never => t!("Never").into(),
            Self::Unknown => t!("Play history unavailable").into(),
            Self::Played(_) => date.map(super::super::steam_ui::library::historical_date_label)
                .unwrap_or_else(|| t!("Play history unavailable").into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default] All,
    Played,
    Never,
}

impl Filter {
    fn next(self) -> Self {
        match self { Self::All => Self::Played, Self::Played => Self::Never, Self::Never => Self::All }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => t!("All hidden games"),
            Self::Played => t!("Played"),
            Self::Never => t!("Never"),
        }
    }

    fn accepts(self, history: History) -> bool {
        match self {
            Self::All => true,
            Self::Played => matches!(history, History::Played(_)),
            Self::Never => history == History::Never,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default] Recent,
    Title,
}

impl Sort {
    fn next(self) -> Self {
        match self { Self::Recent => Self::Title, Self::Title => Self::Recent }
    }

    fn label(self) -> &'static str {
        match self { Self::Recent => t!("Last Played"), Self::Title => t!("Alphabetical") }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Band {
    Year(i64),
    Never,
    Unknown,
    Title,
}

impl Band {
    fn for_row(sort: Sort, row: &AccountHiddenRow, date: Option<(i64, u32, u32)>) -> Self {
        if sort == Sort::Title { return Self::Title; }
        match row.history {
            History::Played(_) => date.map_or(Self::Unknown, |d| Self::Year(d.0)),
            History::Never => Self::Never,
            History::Unknown => Self::Unknown,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Year(y) => super::super::steam_ui::library::historical_year_label(y),
            Self::Never => t!("Never").into(),
            Self::Unknown => t!("Play history unavailable").into(),
            Self::Title => t!("Alphabetical").into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    visit: PreviewVisit,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Node {
    Back,
    Filter,
    Sort,
    Card(AppId),
    Close(AppId),
}

impl Scope {
    pub(super) fn new(visit: PreviewVisit, epoch: u64) -> Self {
        Self { visit, epoch }
    }

    fn id(self, node: Node) -> Id {
        Id::unique(("bp-hidden-read-only", self.visit.owner, self.visit.login.launch,
            self.visit.login.ui, self.epoch, matches!(self.visit.parent, super::PreviewParent::LibraryRoot), node))
    }
}

struct Seen {
    name: Option<String>,
    rect: Rect,
    clip: Rect,
    focused: bool,
    down: Option<RecordingContactDown>,
}

#[derive(Debug, PartialEq, Eq)]
struct Detail {
    app: AppId,
    name: String,
}

impl Detail {
    fn row<'a>(&self, rows: Option<&'a [AccountHiddenRow]>) -> Option<&'a AccountHiddenRow> {
        rows?.iter().find(|row| row.id == self.app && row.name == self.name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reveal {
    app: Option<AppId>,
    fallback: Node,
}

impl Reveal {
    fn retain_member(&mut self, rows: Option<&[AccountHiddenRow]>) {
        // A later refill cannot revive a card whose membership was lost.
        self.app = self.app.filter(|app| rows.is_some_and(|rows| rows.iter().any(|row| row.id == *app)));
        if rows.is_none_or(|rows| rows.is_empty()) {
            self.fallback = Node::Back;
        }
    }

    fn target(self, projection: &[&AccountHiddenRow], has_controls: bool) -> Node {
        if let Some(app) = self.app.filter(|app| projection.iter().any(|row| row.id == *app)) {
            Node::Card(app)
        } else if has_controls {
            self.fallback
        } else {
            Node::Back
        }
    }
}

#[derive(Clone, Copy)]
struct BrowseCard {
    app: AppId,
    membership_lost: bool,
}

#[derive(Default)]
pub(super) struct View {
    scope: Option<Scope>,
    filter: Filter,
    sort: Sort,
    detail: Option<Detail>,
    reveal: Option<Reveal>,
    // Only a focus observed in this visit. Never retain a title or reuse
    // this as an activation ticket when its row is absent.
    browse_card: Option<BrowseCard>,
    last_frame: Option<u64>,
    input: PreviewInput,
    previous: BTreeMap<Node, Seen>,
    visible: BTreeMap<Node, Seen>,
}

impl View {
    pub(super) fn bind(&mut self, scope: Scope) {
        if self.scope != Some(scope) {
            *self = Self { scope: Some(scope), ..Default::default() };
        }
    }

    pub(super) fn detail_open(&self) -> bool { self.detail.is_some() }

    #[cfg(test)]
    pub(super) fn open_fixture(&mut self, scope: Scope, app: AppId) {
        self.bind(scope);
        self.detail = Some(Detail { app, name: String::new() });
    }

    pub(super) fn close_detail(&mut self, scope: Scope) -> bool {
        if self.scope != Some(scope) { return false; }
        let Some(detail) = self.detail.take() else { return false; };
        self.reveal = Some(Reveal { app: Some(detail.app), fallback: Node::Back });
        self.rearm();
        true
    }

    fn rearm(&mut self) {
        self.input = PreviewInput::default();
        self.previous.clear();
        self.visible.clear();
    }

    fn begin(&mut self, frame: u64, live: bool, down: bool) -> (bool, bool) {
        if !live {
            // An obscured/discarded pass wins even if egui paints again.
            self.input.suspend(frame);
            self.previous.clear();
            self.visible.clear();
            self.last_frame = Some(frame);
            return (false, false);
        }
        if self.last_frame == Some(frame) { return (false, false); }
        if self.last_frame.and_then(|f| f.checked_add(1)) == Some(frame) {
            self.previous = std::mem::take(&mut self.visible);
        } else {
            self.rearm();
        }
        self.last_frame = Some(frame);
        (true, self.input.begin(frame, down))
    }

    #[allow(clippy::too_many_arguments)]
    fn accepts(&mut self, ui: &Ui, node: Node, name: Option<&str>, rect: Rect, clip: Rect,
        hit: &Hit, first: bool, ready: bool) -> bool {
        if !first || !super::super::recording_full_rect(rect, clip) { return false; }
        let old = self.previous.get(&node)
            .filter(|p| p.rect == rect && p.clip == clip && p.name.as_deref() == name);
        let (down, released) = if ready {
            ui.input(|i| recording_contact_edges(&i.events, rect, old.and_then(|p| p.down), old.is_some()))
        } else { (None, false) };
        self.visible.insert(node, Seen { name: name.map(str::to_owned), rect, clip, focused: hit.focused, down });
        let pointer = hit.response.as_ref().is_some_and(|r| r.clicked());
        hit.activated && ready && if pointer { released }
            else { hit.focused && old.is_some_and(|p| p.focused) }
    }
}

fn lost_browse_focus(
    scope: Scope, current: Option<Id>, previous_card: Option<BrowseCard>,
    projection: &[&AccountHiddenRow], has_controls: bool,
) -> bool {
    let Some(current) = current else { return false; };
    if !has_controls && [Node::Filter, Node::Sort].into_iter().any(|node| scope.id(node) == current) {
        return true;
    }
    previous_card.is_some_and(|card| scope.id(Node::Card(card.app)) == current
        && (card.membership_lost || !projection.iter().any(|row| row.id == card.app)))
}

pub(super) fn browse_id(scope: Scope) -> Id { scope.id(Node::Back) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome { Stay, Back }

fn rows_in_order<'a>(rows: &'a [AccountHiddenRow], filter: Filter, sort: Sort) -> Vec<&'a AccountHiddenRow> {
    let mut result: Vec<_> = rows.iter().filter(|row| filter.accepts(row.history)).collect();
    result.sort_by(|a, b| {
        let history = if sort == Sort::Recent { b.history.cmp(&a.history) } else { std::cmp::Ordering::Equal };
        history.then_with(|| a.name.cmp(&b.name)).then_with(|| a.id.cmp(&b.id))
    });
    result
}

#[derive(Clone, Copy)]
struct Grid {
    width: f32,
    height: f32,
    gap: f32,
    cols: usize,
}

impl Grid {
    fn fit(width: f32, height: f32, s: f32) -> Self {
        let gap = (46.0 * s).min(width * 0.05);
        let max_width = ((height * 0.64 - 44.0 * s) * SpMetrics::CAPSULE_PORTRAIT_ASPECT).max(44.0);
        let base = (172.0 * s).min(max_width);
        let cols = (((width + gap) / (base + gap)).floor() as usize).clamp(1, 6);
        let card_w = ((width - gap * (cols - 1) as f32) / cols as f32).min(base * 1.08).max(1.0);
        Self { width: card_w, height: card_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT, gap, cols }
    }

    fn rect(self, left: f32, y: f32, i: usize, strip: f32, row_gap: f32) -> Rect {
        Rect::from_min_size(
            pos2(left + (i % self.cols) as f32 * (self.width + self.gap),
                y + (i / self.cols) as f32 * (self.height + strip + row_gap)),
            vec2(self.width, self.height + strip))
    }
}

fn status(rows: Option<&[AccountHiddenRow]>) -> Option<&'static str> {
    match rows {
        None => Some(t!("Unavailable")),
        Some([]) => Some(t!("No hidden games")),
        _ => None,
    }
}

fn paint_capsule(ui: &Ui, card: Rect, row: &AccountHiddenRow, date: Option<(i64, u32, u32)>, hit: &Hit, strip: f32, s: f32) {
    let art_rect = Rect::from_min_max(card.min, pos2(card.right(), card.bottom() - strip));
    // Even a cache miss for a hidden AppID must never disclose it to HTTP.
    let cached = format!("{}{}", crate::image_cache::CACHED_ART_PREFIX, art::capsule(row.id));
    let cache_header = format!("{}{}", crate::image_cache::CACHED_ART_PREFIX, art::header(row.id));
    let _ = sp_capsule_card(ui, art_rect, &[&cached, &cache_header], hit,
        SpCapsuleStyle { sheen_e: 1.0, ..Default::default() }, s);
    let label_rect = Rect::from_min_max(pos2(card.left(), art_rect.bottom()), card.max);
    let p = ui.painter().with_clip_rect(label_rect.intersect(ui.clip_rect()));
    p.rect_filled(label_rect, 0.0, SpPalette::GREYNEUTRAL_4);
    let ink = Color32::from_white_alpha(216);
    paint::line(&p, pos2(label_rect.left() + 6.0 * s, label_rect.top() + 10.0 * s),
        Align2::LEFT_CENTER, &row.name, widgets::font_semibold(14.0 * s), Color32::WHITE,
        (label_rect.width() - 12.0 * s).max(1.0));
    paint::line(&p, pos2(label_rect.left() + 6.0 * s, label_rect.bottom() - 10.0 * s),
        Align2::LEFT_CENTER, &row.history.label_with_date(date), widgets::font(12.0 * s), ink,
        (label_rect.width() - 12.0 * s).max(1.0));
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    ui: &Ui, focus: &mut Focus, preferred: &mut Option<Id>, state: &mut View,
    scope: Scope, rows: Option<&[AccountHiddenRow]>, view: Rect, top: f32, s: f32,
    filter_edge: bool, sort_edge: bool, foreground: bool,
) -> (f32, Outcome) {
    state.bind(scope);
    let clip = view.intersect(ui.clip_rect());
    let live = foreground && preview_return_active(ui) && ui.opacity() >= 0.99 && clip.is_positive();
    let frame = ui.ctx().cumulative_frame_nr();
    let (first, ready) = state.begin(frame, live, ui.input(|i| i.pointer.any_down()));
    let detail_row = state.detail.as_ref().and_then(|detail| detail.row(rows));
    let retired = detail_row.is_none() && state.close_detail(scope);
    if let Some(reveal) = state.reveal.as_mut() {
        // Provider/permission loss must retire the pending target even when
        // the preview is disabled or clipped and cannot restore focus yet.
        reveal.retain_member(rows);
    }
    // Observe loss from the active filter as well as from the provider,
    // even on a covered pass. A later refill is not new focus evidence.
    if let Some(card) = state.browse_card.as_mut() {
        card.membership_lost |= rows.is_none_or(|rows| {
            !rows.iter().any(|row| row.id == card.app && state.filter.accepts(row.history))
        });
    }
    if !clip.is_positive() || !s.is_finite() || s <= 0.0 { return (top, Outcome::Stay); }
    if retired {
        // No existing modal response can act on the revealed browse view.
        if live { focus.pause_frame(); }
        ui.ctx().request_repaint();
    }
    let repeat_confirm = ui.input(|i| i.raw.events.iter().any(|e| matches!(e,
        egui::Event::Key { key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, .. }
    )));
    let can_act = ready && !retired && !repeat_confirm;
    let browse = live && detail_row.is_none();
    let left = view.left() + (38.0 * s).min(view.width() * 0.06);
    let width = (view.width() - 2.0 * (left - view.left())).max(1.0);
    let h = (42.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let gap = 8.0 * s;
    let mut y = top;
    let mut action = None;
    let has_controls = rows.is_some_and(|r| !r.is_empty());
    // No stale click or A can accompany an X/Y edge either.
    let other_edge = filter_edge || sort_edge;

    let back = browse_id(scope);
    if browse { *preferred = Some(back); }
    let projection = rows.map(|rs| rows_in_order(rs, state.filter, state.sort)).unwrap_or_default();
    let mut recovered = false;
    if browse && first && !retired {
        if let Some(reveal) = state.reveal.take() {
            let target = scope.id(reveal.target(&projection, has_controls));
            focus.redirect_direction(target);
            *preferred = Some(target);
            recovered = true;
        } else if lost_browse_focus(scope, focus.current, state.browse_card, &projection, has_controls) {
            // Do not let geometric fallback choose another hidden title (or
            // reuse a press from the removed card/control) after a refresh.
            focus.redirect_direction(back);
            recovered = true;
        }
        if recovered {
            // Retire the complete old input edge, including the global
            // Filter/Sort shortcuts, before choosing any action below.
            let _ = focus.take_press();
            focus.retire_drawer_pointer_for_repaint();
        }
    }
    let can_act = can_act && !recovered;
    let chosen = browse && can_act && !focus.moved && other_edge && has_controls;
    if chosen && filter_edge != sort_edge {
        action = Some(if filter_edge { Node::Filter } else { Node::Sort });
    }

    let mut focused_card = None;
    let all_controls = [
        (Node::Filter, t!("Filter"), Some(state.filter.label())),
        (Node::Sort, t!("Sort"), Some(state.sort.label())),
        (Node::Back, t!("Back"), Some(t!("Collections"))),
    ];
    let controls = if has_controls { &all_controls[..] } else { &all_controls[2..] };
    // Three real, independently focusable controls. Stack them instead of
    // clipping labels/hit targets at high scale or narrow viewports.
    let across = width >= (controls.len() as f32) * 220.0 * s;
    let cw = if across { ((width - gap * (controls.len() - 1) as f32) / controls.len() as f32).max(1.0) } else { width };
    for (n, &(node, title, sub)) in controls.iter().enumerate() {
        let (x, yy) = if across { (left + n as f32 * (cw + gap), y) } else { (left, y + n as f32 * (h + gap)) };
        let rect = Rect::from_min_size(pos2(x, yy), vec2(cw, h));
        if browse {
            let hit = sp_row_action(ui, focus, scope.id(node), rect, clip, title, None, sub, false, s);
            if state.accepts(ui, node, None, rect, clip, &hit, first, can_act && !other_edge)
                && !focus.moved && action.is_none() { action = Some(node); }
        } else if rect.intersects(clip) {
            sp_row_info(ui.painter(), rect, title, sub.unwrap_or_default(), s);
        }
    }
    y += (if across { 1 } else { controls.len() }) as f32 * (h + gap);

    if let Some(why) = status(rows).or_else(|| projection.is_empty().then(|| {
        if rows.is_some_and(|rs| rs.iter().any(|r| r.history == History::Unknown)) {
            t!("Play history unavailable")
        } else { t!("No matching hidden games") }
    })) {
        sp_row_info(ui.painter(), Rect::from_min_size(pos2(left, y), vec2(width, h)),
            t!("Hidden Games"), why, s);
        y += h;
    } else {
        let grid = Grid::fit(width, view.height(), s);
        let strip = (44.0 * s).max(34.0);
        let row_gap = 25.0 * s;
        // Once per row in this projection: the exact civil date used by
        // the year header is also used for the strip, even across a TZ change.
        let dates: Vec<_> = projection.iter().map(|row| row.history.date()).collect();
        let mut start = 0;
        while start < projection.len() {
            let band = Band::for_row(state.sort, projection[start], dates[start]);
            let len = projection[start..].iter().zip(&dates[start..])
                .take_while(|(row,date)| Band::for_row(state.sort, row, **date) == band).count();
            let band_pos = pos2(left, y + 12.0 * s);
            if band_pos.y >= clip.top() && band_pos.y <= clip.bottom() {
                let p = ui.painter().with_clip_rect(clip);
                let label = band.label();
                let font = widgets::font(13.0 * s);
                let label_width = paint::text_width(&p, &label, font.clone()).min(width);
                paint::line(&p, band_pos, Align2::LEFT_CENTER, &label, font,
                    Color32::from_white_alpha(156), width);
                if label_width + 16.0 * s < width {
                    p.line_segment([band_pos + vec2(label_width + 12.0 * s, 0.0), pos2(left + width, band_pos.y)],
                        Stroke::new(1.0, SpPalette::FILTER_LINE));
                }
            }
            y += 29.0 * s;
            for (i, row) in projection[start..start + len].iter().enumerate() {
                let card = grid.rect(left, y, i, strip, row_gap);
                let node = Node::Card(row.id);
                if browse && start == 0 && i == 0 && focus.current.is_none() && state.reveal.is_none() {
                    *preferred = Some(scope.id(node));
                }
                let hit = if browse { focus.item(ui, scope.id(node), card, clip, Place::Page) }
                    else { Hit { focused: false, activated: false, glow: 0.0, response: None } };
                if hit.focused { focused_card = Some(row.id); }
                if let Some(response) = &hit.response {
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &row.name));
                }
                if browse && hit.activated && !super::super::recording_full_rect(card, clip)
                    && hit.focused && hit.response.as_ref().is_none_or(|r| !r.clicked()) {
                    focus.moved = true;
                }
                if browse && state.accepts(ui, node, Some(&row.name), card, clip, &hit, first, can_act && !other_edge)
                    && !focus.moved && action.is_none() { action = Some(node); }
                if card.intersects(clip) {
                    paint_capsule(ui, card, row, dates[start+i], &hit, strip, s);
                }
            }
            y += len.div_ceil(grid.cols) as f32 * (grid.height + strip + row_gap);
            start += len;
        }
    }

    if let Some(row) = detail_row {
        // Same view, entirely local disclosure. Keep the child page and
        // its scroll; while showing it only Close has focusable geometry.
        let p = ui.painter().with_clip_rect(clip);
        p.rect_filled(clip, 0.0, Color32::from_black_alpha(210));
        let panel_w = (460.0 * s).min((clip.width() - 16.0).max(1.0));
        let panel_h = (h + 124.0 * s).min((clip.height() - 12.0).max(1.0));
        let panel = Rect::from_center_size(clip.center(), vec2(panel_w, panel_h));
        p.rect_filled(panel, 4.0, SpPalette::GREYNEUTRAL_4);
        let pad = (14.0 * s).min(panel_w * 0.08);
        let close = Rect::from_min_max(pos2(panel.left() + pad, (panel.bottom() - h - pad).max(panel.top())),
            pos2(panel.right() - pad, panel.bottom() - pad));
        let title_clip = Rect::from_min_max(panel.min, pos2(panel.right(), close.top())).intersect(clip);
        let tp = p.with_clip_rect(title_clip);
        let ink_w = (panel_w - 2.0 * pad).max(1.0);
        let origin = panel.min + vec2(pad, pad);
        let read_only = paint::line(&tp, origin, Align2::LEFT_TOP, t!("Read-only"),
            widgets::font_semibold(13.0 * s), Color32::from_white_alpha(194), ink_w);
        let title_pos = pos2(origin.x, read_only.bottom() + 5.0 * s);
        let mut job = egui::text::LayoutJob::simple(row.name.clone(), widgets::font_semibold(19.0 * s),
            Color32::WHITE, ink_w);
        job.wrap.max_rows = 2;
        let title = tp.layout_job(job);
        let meta_y = title_pos.y + title.size().y + 4.0 * s;
        tp.galley(title_pos, title, Color32::WHITE);
        paint::line(&tp, pos2(origin.x, meta_y), Align2::LEFT_TOP, &format!("#{} · {}", row.id, row.history.label()),
            widgets::font(13.0 * s), Color32::from_white_alpha(216), ink_w);
        if live {
            let node = Node::Close(row.id);
            *preferred = Some(scope.id(node));
            let hit = sp_row_action(ui, focus, scope.id(node), close, clip, t!("Back"), None, None, false, s);
            if state.accepts(ui, node, Some(&row.name), close, clip, &hit, first, can_act && !other_edge) && !focus.moved {
                action = Some(node);
            }
        } else if close.is_positive() {
            sp_row_info(ui.painter(), close, t!("Back"), "", s);
        }
    }

    if browse && first {
        state.browse_card = focused_card.filter(|&app| focus.current == Some(scope.id(Node::Card(app))))
            .map(|app| BrowseCard { app, membership_lost: false });
    }
    match action {
        Some(Node::Back) => return (y, Outcome::Back),
        Some(Node::Filter) | Some(Node::Sort) => {
            // Restore only a still eligible row after the new geometry is
            // actually registered; otherwise go to the named live control.
            let control = action.expect("known filter/sort control");
            state.reveal = projection.iter().find(|r| focus.current == Some(scope.id(Node::Card(r.id))))
                .map(|r| Reveal { app: Some(r.id), fallback: control });
            if action == Some(Node::Filter) { state.filter = state.filter.next(); }
            else { state.sort = state.sort.next(); }
            if state.reveal.is_none() { focus.redirect_direction(scope.id(control)); }
            state.rearm();
            ui.ctx().request_repaint();
        }
        Some(Node::Card(app)) => {
            // Selection never calls a library command or opens an actionable
            // game or the Settings recovery page.
            let Some(row) = projection.iter().find(|row| row.id == app) else { return (y, Outcome::Stay); };
            state.detail = Some(Detail { app, name: row.name.clone() });
            state.rearm();
            let _ = focus.take_press();
            focus.suppress_drawer_pointer();
            focus.redirect_direction(scope.id(Node::Close(app)));
            ui.ctx().request_repaint();
        }
        Some(Node::Close(_)) => {
            state.close_detail(scope);
            focus.pause_frame();
            ui.ctx().request_repaint();
        }
        None => {}
    }
    (y, Outcome::Stay)
}
#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{ACCOUNT_HIDDEN_DETAIL, PreviewLogin, PreviewParent};

    fn scope(owner: u64, launch: u64, ui: u64, epoch: u64, parent: PreviewParent) -> Scope {
        Scope::new(PreviewVisit::new(owner, ACCOUNT_HIDDEN_DETAIL, parent, PreviewLogin { launch, ui }).unwrap(), epoch)
    }

    fn fixture(id: AppId, name: &str, history: History) -> AccountHiddenRow {
        AccountHiddenRow { id, name: name.into(), history }
    }

    #[test]
    fn w52_hidden_readonly_provider_zero_filter_and_order_are_distinct() {
        assert_eq!(status(None), Some(t!("Unavailable")));
        assert_eq!(status(Some(&[])), Some(t!("No hidden games")));
        assert_eq!(History::from_record(None, 0), History::Unknown);
        assert_eq!(History::from_record(Some(0), 1), History::Unknown);
        assert_eq!(History::from_record(Some(0), 0), History::Never);
        assert_eq!(History::from_record(Some(u64::MAX), 0), History::Unknown);
        assert_eq!(::ui::calendar_date(1_735_689_600), (2025, 1, 1));
        let rows = [
            fixture(1, "Alpha", History::Unknown),
            fixture(2, "Beta", History::Played(1_735_689_600)),
            fixture(3, "Omega", History::Never),
            fixture(4, "Gamma", History::Played(1_756_080_000)),
        ];
        assert_eq!(status(Some(&rows)), None);
        let ids = |fl, so| rows_in_order(&rows, fl, so).into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(Filter::All, Sort::Recent), vec![4, 2, 3, 1]);
        assert_eq!(ids(Filter::Played, Sort::Title), vec![2, 4]);
        assert_eq!(ids(Filter::Never, Sort::Recent), vec![3]);
        assert_eq!(rows.len(), 4); // projection only; filtering never writes back
    }

    #[test]
    fn m29p_hidden_local_year_and_day_share_one_clock() {
        let row = fixture(1, "Fixture", History::Played(1_735_677_000));
        let plus = (2025, 1, 1);
        let minus = (2024, 12, 31);
        assert_eq!(Band::for_row(Sort::Recent, &row, Some(plus)), Band::Year(2025));
        assert_eq!(Band::for_row(Sort::Recent, &row, Some(minus)), Band::Year(2024));
        use i18n::Lang::*;
        for language in [English, SimplifiedChinese, Russian, French, Spanish] {
            crate::builtin::with_language(language, || {
                assert_eq!(row.history.label_with_date(Some(plus)),
                    crate::bigpicture::steam_ui::library::historical_date_label(plus));
                assert!(row.history.label_with_date(Some(plus)).contains("2025"));
                assert!(row.history.label_with_date(Some(minus)).contains("2024"));
                assert!(Band::Year(2025).label().contains("2025"));
            });
        }
        assert_eq!(Band::for_row(Sort::Recent,&fixture(2,"Never",History::Never),None),Band::Never);
        assert_eq!(Band::for_row(Sort::Recent,&fixture(3,"Unknown",History::Unknown),None),Band::Unknown);
        assert_eq!(History::from_record(Some(0),0),History::Never);
        assert_eq!(Band::for_row(Sort::Title,&row,Some(plus)),Band::Title);
    }

    #[test]
    fn w52_hidden_readonly_six_plus_one_stable_geometry() {
        let grid = Grid::fit(1812.0, 900.0, 1.42);
        assert_eq!(grid.cols, 6);
        let rect = |i| grid.rect(54.0, 250.0, i, 62.0, 35.0);
        assert!(rect(0).is_positive() && rect(5).right() <= 1866.0);
        assert_eq!(rect(5).top(), rect(0).top());
        assert_eq!(rect(6).left(), rect(0).left());
        assert!(rect(6).top() > rect(0).bottom());
        let narrow = Grid::fit(260.0, 360.0, 1.5);
        assert!(narrow.cols >= 1 && narrow.cols < 6);
        assert!(narrow.rect(0.0, 0.0, 0, 66.0, 37.5).bottom() < 360.0);
    }

    #[test]
    fn w52_hidden_readonly_close_is_one_shot_and_visit_scoped() {
        let a = scope(41, 2, 3, 10, PreviewParent::Manager);
        let b = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let same_account_reopen = scope(41, 3, 4, 15, PreviewParent::Manager);
        let other_account = scope(42, 4, 5, 16, PreviewParent::Manager);
        let mut v = View::default();
        v.bind(a);
        v.open_fixture(a, 7);
        v.filter = Filter::Never;
        assert_ne!(a.id(Node::Card(7)), b.id(Node::Card(7)));
        assert!(!v.close_detail(b));
        assert!(v.close_detail(a));
        assert_eq!(v.reveal.take(), Some(Reveal { app: Some(7), fallback: Node::Back }));
        assert!(!v.close_detail(a)); // second Back goes to the real parent
        v.open_fixture(a, 7);
        v.bind(other_account);
        v.bind(same_account_reopen);
        assert_eq!(v.filter, Filter::All);
        assert!(!v.detail_open());
        assert_eq!(v.reveal, None);
        assert_ne!(a.id(Node::Card(7)), same_account_reopen.id(Node::Card(7)));
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        ctx: &egui::Context, focus: &mut Focus, state: &mut View, scope: Scope,
        tick: u32, rows: Option<&[AccountHiddenRow]>, press: bool, events: Vec<egui::Event>,
        foreground: bool, filter: bool,
    ) -> (Outcome, Vec<String>) {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
        let mut action = Outcome::Stay;
        let mut preferred = None;
        use crate::bigpicture::test_ui::TestUi;
        let out = ctx.run_unrendered(egui::RawInput {
            screen_rect: Some(rect), time: Some(tick as f64 / 10.0),
            events, focused: true, ..Default::default()
        }, |ui| {
            focus.begin(ui, None, press);
            let (_, outcome) = draw(ui, focus, &mut preferred, state, scope, rows, rect, 16.0, 1.0, filter, false, foreground);
            action = outcome;
        });
        let labels = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.to_owned()),
            _ => None,
        }).collect();
        (action, labels)
    }

    #[test]
    fn w52_hidden_readonly_real_draw_no_provider_and_live_disclosure() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::Manager);
        assert_ne!(status(None), status(Some(&[])));
        let gap = frame(&ctx, &mut focus, &mut v, a, 1, None, false, vec![], true, false).1;
        let empty = frame(&ctx, &mut focus, &mut v, a, 2, Some(&[]), false, vec![], true, false).1;
        assert!(gap.iter().any(|text| text.contains(t!("Unavailable"))));
        assert!(empty.iter().any(|text| text.contains(t!("No hidden games"))));

        let name = "Long fixture title · ".repeat(64);
        let rows = [fixture(7, &name, History::Unknown)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), true, vec![], true, false);
        assert!(!v.detail_open(), "a card absent in the preceding frame cannot receive carried A");
        frame(&ctx, &mut focus, &mut v, a, 4, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 5, Some(&rows), true, vec![], true, false);
        assert_eq!(v.detail.as_ref().map(|d| d.app), Some(7));
        let detail = frame(&ctx, &mut focus, &mut v, a, 6, Some(&rows), false, vec![], true, false).1;
        assert!(detail.iter().any(|text| text.contains(t!("Read-only"))));
        assert!(detail.iter().any(|text| text.contains("#7")));
        assert!(!detail.iter().any(|text| text.contains(t!("Unhide"))));
        frame(&ctx, &mut focus, &mut v, a, 7, None, true, vec![], true, false);
        assert!(!v.detail_open(), "provider loss retires retained title and input");
    }


    #[test]
    fn w52_hidden_renamed_card_requires_fresh_confirmation_and_retires_old_detail() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::Manager);
        let original = [fixture(7, "Original fixture", History::Unknown)];
        let renamed = [fixture(7, "Renamed fixture", History::Unknown)];
        let replaced = [fixture(7, "Replacement fixture", History::Unknown)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&original), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&original), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&renamed), true, vec![], true, false);
        assert!(!v.detail_open());
        frame(&ctx, &mut focus, &mut v, a, 4, Some(&renamed), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 5, Some(&renamed), true, vec![], true, false);
        assert_eq!(v.detail.as_ref().map(|d| d.name.as_str()), Some("Renamed fixture"));
        let (_, labels) = frame(&ctx, &mut focus, &mut v, a, 6, Some(&replaced), true, vec![], true, false);
        assert!(!v.detail_open());
        assert!(!labels.iter().any(|text| text.contains(t!("Read-only"))));
        assert!(!labels.iter().any(|text| text.contains("Renamed fixture")));
        frame(&ctx, &mut focus, &mut v, a, 7, Some(&replaced), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Card(7))));
        frame(&ctx, &mut focus, &mut v, a, 8, Some(&replaced), true, vec![], true, false);
        assert!(v.detail_open());
        let remaining = [fixture(8, "Different fixture", History::Unknown)];
        frame(&ctx, &mut focus, &mut v, a, 9, Some(&remaining), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 10, Some(&remaining), false, vec![], true, false);
        assert!(!v.detail_open());
        assert_eq!(focus.current, Some(a.id(Node::Back)));
    }

    #[test]
    fn w52_hidden_empty_filter_returns_to_real_filter_not_an_unrelated_card() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Fixture never played", History::Never)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), true, vec![], true, true);
        let (_, labels) = frame(&ctx, &mut focus, &mut v, a, 4, Some(&rows), false, vec![], true, false);
        assert_eq!(v.filter, Filter::Played);
        assert!(!v.detail_open());
        assert_eq!(focus.current, Some(a.id(Node::Filter)));
        assert!(labels.iter().any(|s| s.contains(t!("No matching hidden games"))));
    }

    #[test]
    fn w52_hidden_refresh_retires_selected_identity_before_same_title_can_take_focus() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Same fixture", History::Never), fixture(8, "Same fixture", History::Unknown)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Card(7))));
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows[1..]), true, vec![], true, false);
        assert_eq!(outcome, Outcome::Stay);
        assert_eq!(focus.current, Some(a.id(Node::Back)));
        assert!(!v.detail_open());
        frame(&ctx, &mut focus, &mut v, a, 4, Some(&rows), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Back)), "refill must not steal the fallback focus");
    }

    #[test]
    fn m27y_hidden_refresh_does_not_apply_filter_edge_from_retired_card() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Same fixture", History::Never),
            fixture(8, "Same fixture", History::Played(1_735_689_600))];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Card(7))));
        // The remaining card has the same title, but this A+X edge belongs
        // to the previous projection and must not change the filter or open it.
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows[1..]), true, vec![], true, true);
        assert_eq!(outcome, Outcome::Stay);
        assert_eq!(focus.current, Some(a.id(Node::Back)));
        assert_eq!(v.filter, Filter::All);
        assert!(!v.detail_open());
        frame(&ctx, &mut focus, &mut v, a, 4, Some(&rows[1..]), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 5, Some(&rows[1..]), false, vec![], true, true);
        assert_eq!(v.filter, Filter::Played, "a new independent edge still works");
        assert!(!v.detail_open());
    }

    #[test]
    fn w52_hidden_empty_snapshot_retires_filter_but_not_a_tab_or_new_visit() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::Manager);
        let b = scope(41, 4, 5, 12, PreviewParent::Manager);
        let rows = [fixture(7, "Fixture", History::Never)];
        focus.current = Some(a.id(Node::Filter));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, None, true, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Back)));
        assert_eq!(v.filter, Filter::All);
        let tab = Id::new("fixture-tab");
        focus.current = Some(tab);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&[]), false, vec![], true, false);
        assert_eq!(focus.current, Some(tab));
        focus.current = Some(a.id(Node::Sort));
        frame(&ctx, &mut focus, &mut v, b, 4, Some(&[]), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Sort)), "only the current visit may redirect its controls");
    }

    #[test]
    fn m42i_hidden_permission_gap_cannot_restore_old_card() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Synthetic private title", History::Never)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), true, vec![], true, false);
        let (_, labels) = frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), false, vec![], true, false);
        assert!(v.detail_open());
        assert!(labels.iter().any(|text| text.contains("#7")));

        // The real parent passes no rows and disables input while restricted.
        let (outcome, labels) = frame(&ctx, &mut focus, &mut v, a, 4, None, true, vec![], false, true);
        assert_eq!(outcome, Outcome::Stay);
        assert!(!v.detail_open());
        assert!(labels.iter().any(|text| text.contains(t!("Unavailable"))));
        assert!(!labels.iter().any(|text| text.contains("Synthetic private title") || text.contains("#7")));
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 5, Some(&rows), true, vec![], true, true);
        assert_eq!(outcome, Outcome::Stay);
        assert_eq!(focus.current, Some(a.id(Node::Back)), "a restored provider must not revive the old focus target");
        assert_eq!(v.filter, Filter::All);
        assert!(!v.detail_open());

        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 6, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 7, Some(&rows), true, vec![], true, false);
        assert!(v.detail_open(), "a new focused confirmation still opens the now-allowed card");
    }

    #[test]
    fn m42i_hidden_last_removal_retires_return_but_normal_back_restores() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Synthetic last title", History::Never)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), true, vec![], true, false);
        assert!(v.close_detail(a), "the first native Back only closes the disclosure");
        focus.pause_frame();
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), false, vec![], true, false);
        assert_eq!(outcome, Outcome::Stay);
        assert_eq!(focus.current, Some(a.id(Node::Card(7))), "ordinary Back still returns to a present card");
        frame(&ctx, &mut focus, &mut v, a, 4, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 5, Some(&rows), true, vec![], true, false);
        assert!(v.detail_open());

        let (outcome, labels) = frame(&ctx, &mut focus, &mut v, a, 6, Some(&[]), true, vec![], true, false);
        assert_eq!(outcome, Outcome::Stay);
        assert!(!v.detail_open());
        assert!(labels.iter().any(|text| text.contains(t!("No hidden games"))));
        assert!(!labels.iter().any(|text| text.contains("Synthetic last title") || text.contains("#7")));
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 7, Some(&rows), true, vec![], true, false);
        assert_eq!(outcome, Outcome::Stay, "the old confirm must not send the user out of the preview");
        assert_eq!(focus.current, Some(a.id(Node::Back)), "a refill cannot resurrect a retired last-row target");
        assert!(!v.detail_open());
    }

    #[test]
    fn w52_hidden_readonly_touch_rejects_discard_and_reflow() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Fixture Seven", History::Played(1_735_689_600)),
            fixture(8, "Fixture Eight", History::Never)];
        let at = pos2(120.0, 160.0);
        let pointer = |pressed| vec![Event::PointerMoved(at),
            Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::default() }];
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), false, pointer(true), true, false);
        frame(&ctx, &mut focus, &mut v, a, 4, Some(&rows), false, pointer(false), false, false);
        assert!(!v.detail_open());
        frame(&ctx, &mut focus, &mut v, a, 5, Some(&rows), false, vec![], true, true);
        assert_eq!(v.filter, Filter::All, "opening/retiring filter edge is not replayed");
        frame(&ctx, &mut focus, &mut v, a, 6, Some(&rows), false, vec![], true, true);
        assert_eq!(v.filter, Filter::Played);
        frame(&ctx, &mut focus, &mut v, a, 7, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 8, Some(&rows), false, pointer(true), true, false);
        frame(&ctx, &mut focus, &mut v, a, 9, Some(&rows), false, pointer(false), true, false);
        assert_eq!(v.detail.as_ref().map(|d| d.app), Some(7), "new contact on same fully painted card only opens local detail");
    }

    #[test]
    fn m46u_hidden_browse_does_not_restore_card_after_covered_membership_loss() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let rows = [fixture(7, "Synthetic hidden card", History::Never),
            fixture(8, "Independent fixture", History::Never)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows), false, vec![], false, false);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Card(7))), "a covered but unchanged card keeps focus");

        // An intervening covered provider loss must still invalidate the
        // current card. Readmission is not a new focus/selection gesture.
        let (_, labels) = frame(&ctx, &mut focus, &mut v, a, 4, None, true, vec![], false, false);
        assert!(labels.iter().any(|text| text.contains(t!("Unavailable"))));
        assert!(!labels.iter().any(|text| text.contains("Synthetic hidden card")));
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 5, Some(&rows), true, vec![], true, true);
        assert_eq!(outcome, Outcome::Stay);
        assert_eq!(focus.current, Some(a.id(Node::Back)), "provider refill resurrected the retired browse card");
        assert_eq!(v.filter, Filter::All);
        assert!(!v.detail_open());
        frame(&ctx, &mut focus, &mut v, a, 6, Some(&rows), false, vec![], true, false);
        let (outcome, _) = frame(&ctx, &mut focus, &mut v, a, 7, Some(&rows), true, vec![], true, false);
        assert_eq!(outcome, Outcome::Back, "fresh Back remains usable");
        assert!(!v.detail_open());
    }

    #[test]
    fn m56k_hidden_browse_cannot_restore_card_after_covered_filter_loss() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::LibraryRoot);
        let before = [fixture(7, "Same fixture", History::Played(1_735_689_600)),
            fixture(8, "Same fixture", History::Never)];
        let filtered = [fixture(7, "Same fixture", History::Never), fixture(8, "Same fixture", History::Never)];
        v.bind(a);
        v.filter = Filter::Played;
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&before), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 2, Some(&before), false, vec![], false, false);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&before), false, vec![], true, false);
        assert_eq!(focus.current, Some(a.id(Node::Card(7))), "ordinary covered return preserves the current card");

        let (_, labels) = frame(&ctx, &mut focus, &mut v, a, 4, Some(&filtered), false, vec![], false, false);
        assert!(labels.iter().any(|s| s.contains(t!("No matching hidden games"))));
        assert!(!labels.iter().any(|s| s.contains(t!("No hidden games")) || s == "Same fixture"));
        let (outcome, labels) = frame(&ctx, &mut focus, &mut v, a, 5, Some(&before), true, vec![], true, true);
        assert_eq!(outcome, Outcome::Stay);
        assert!(labels.iter().any(|s| s == "Same fixture"), "eligible title can be painted again");
        assert_eq!(focus.current, Some(a.id(Node::Back)), "the covered empty projection retired the old focus");
        assert_eq!(v.filter, Filter::Played);
        assert!(!v.detail_open());

        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 6, Some(&before), false, vec![], true, false);
        frame(&ctx, &mut focus, &mut v, a, 7, Some(&before), true, vec![], true, false);
        assert_eq!(v.detail.as_ref().map(|d| d.app), Some(7), "a fresh selection can open the right ID");
    }

    #[test]
    fn m46u_hidden_browse_retirement_does_not_steal_external_focus() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut v = View::default();
        let a = scope(41, 2, 3, 10, PreviewParent::Manager);
        let rows = [fixture(7, "Removed fixture", History::Never),
            fixture(8, "Remaining fixture", History::Never)];
        focus.current = Some(a.id(Node::Card(7)));
        frame(&ctx, &mut focus, &mut v, a, 1, Some(&rows), false, vec![], true, false);
        let (_, labels) = frame(&ctx, &mut focus, &mut v, a, 2, Some(&rows[1..]), false, vec![], false, false);
        assert!(!labels.iter().any(|text| text.contains("Removed fixture")));
        let tab = Id::unique("fixture-library-tab");
        focus.current = Some(tab);
        frame(&ctx, &mut focus, &mut v, a, 3, Some(&rows), false, vec![], true, false);
        assert_eq!(focus.current, Some(tab), "retirement belongs only to the old card");
        assert!(!v.detail_open());
    }
}
