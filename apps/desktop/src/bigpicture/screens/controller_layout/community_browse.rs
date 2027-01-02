//! Live Community metadata only: the existing Settings controller owns the
//! typed request allocator, event matching and service cursor. Never import,
//! write, download or turn public metadata into a verified binding document.
use super::{BigPicture, Frame, Visit, Preview, layout_action_row};
use crate::builtin::settings::{NativeCommunityScope, NativeCommunityPage, NativeCommunityStatus as Status, Settings};
use client::BindingChoice;
use egui::{Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::icons;
use std::sync::Arc;

pub(super) fn catalog_tab(choice: &BindingChoice) -> usize {
    match choice {
        BindingChoice::Template(_) | BindingChoice::Auto => 0,
        BindingChoice::Community(_) => 3,
        _ => 1,
    }
}
pub(super) fn choice_key(choice: &BindingChoice) -> String {
    // Typed identity, not the title/ordinal. This is only hashed into a local UI Id.
    serde_json::to_string(choice).unwrap_or_else(|_| format!("{choice:?}"))
}
// The return ticket and actual painted card use one presentation/filter.
pub(super) fn catalog_row_presentation(rows: &[super::Item], index: usize, tab: usize,
    evidence: &super::ChooserEvidence) -> (String, String, bool, bool) {
    let item = &rows[index];
    let selectable = super::exact_catalog_index(rows, item) == Some(index);
    let selected = selectable && evidence.selected_item(item);
    let (label, mut value) = super::browse_entry_text(index, item, false);
    let mut append = |badge: &str| {
        if !value.is_empty() { value.push_str(" · "); }
        value.push_str(badge);
    };
    if tab == 3 { append(t!("Cached community layout (read-only)")); }
    if selected { append(t!("Selected, not yet verified")); }
    if !selectable { append(t!("Source layout unavailable")); }
    (label, value, selected, selectable)
}

pub(super) fn catalog_visible_row(rows: &[super::Item], item: &super::Item, tab: usize,
    query: &str, evidence: &super::ChooserEvidence) -> Option<usize> {
    let index = super::exact_catalog_index(rows, item)?;
    if catalog_tab(&item.choice) != tab { return None; }
    let (label, value, _, _) = catalog_row_presentation(rows,index,tab,evidence);
    super::catalog_matches(query,&[&label,&value]).then_some(index)
}

/// The Current card is a descriptor of the exact readback, not a
/// first-title hit in a catalogue that may have changed during the read.
pub(super) fn current_catalog_index(rows: &[super::Item], saved: &BindingChoice,
    evidence: &super::ChooserEvidence) -> Option<usize> {
    let mut matches = rows.iter().enumerate().filter(|(_, item)| &item.choice == saved);
    let (index, item) = matches.next()?;
    (matches.next().is_none() && evidence.selected_item(item)).then_some(index)
}

pub(super) fn template_matches(query: &str, tpl: super::ControllerTemplateId) -> bool {
    super::catalog_matches(query, &[i18n::tr(tpl.name_en()), i18n::tr(tpl.template().description_en),
        tpl.name_en(), tpl.template().description_en])
}

pub(super) fn personal_entry_matches(query: &str) -> bool {
    // The cumulative newer face is Saved Layouts / Local Layouts. Both
    // visible rows and returning preview openers use its actual predicate.
    super::personal_catalog_matches(query)
}

pub(super) fn catalog_empty_query_notice(query: &str, matched_rows: usize) -> bool {
    query.split_whitespace().next().is_some() && matched_rows == 0
}

// An empty page for submitted search terms does not attest that this game
// has no layouts. Only a terminal, unfiltered remote result can say that.
pub(super) fn community_catalog_empty(page: Option<&NativeCommunityPage>, query: &str) -> bool {
    query.split_whitespace().next().is_none()
        && page.is_some_and(|page| page.status == Status::Ready && !page.more && page.rows.is_empty())
}

pub(super) fn community_empty_notice(
    page: Option<&NativeCommunityPage>, failed_request: Option<bool>, query: &str,
    matched_rows: usize, show_all: bool,
) -> bool {
    use crate::builtin::settings::NativeCommunityStatus as Status;
    // Only a completed read establishes a result set. An unsearched, truly
    // empty catalog already has its own message; only report a filtered-out
    // subset if a nonempty remote page was actually hidden.
    let Some(page) = page.filter(|p| p.status == Status::Ready && !p.more) else { return false; };
    failed_request.is_none() && (catalog_empty_query_notice(query, matched_rows)
        || (matched_rows == 0 && !show_all && !page.rows.is_empty()))
}

pub(super) fn declared_author_line(doc: &client::LayoutDocument) -> Option<String> {
    // These are claims in the verified document, not account identity. Never
    // project the remote catalog's numerical creator field into this line.
    ["author_name", "author", "creator_name"].into_iter()
        .filter_map(|key| doc.mappings().str(key))
        .find_map(|raw| {
            const MAX_AUTHOR_CHARS: usize = 256;
            let mut chars = raw.chars();
            let bounded: String = chars.by_ref().take(MAX_AUTHOR_CHARS).collect();
            let cleaned = super::summary_caption(&bounded);
            let author = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
            if author.is_empty() || author.starts_with('#')
                || author.chars().filter(|c| !c.is_whitespace()).all(char::is_numeric) {
                return None;
            }
            let tail = if chars.next().is_some() { "…" } else { "" };
            Some(format!("{} · {author}{tail}", t!("Author")))
        })
}

impl super::CatalogOpener {
    pub(super) fn return_position_filtered(&self, rows: &[super::Item], query: &str,
        evidence: &super::ChooserEvidence) -> (Option<usize>, f32) {
        let index = catalog_visible_row(rows,&self.item,self.tab,query,evidence);
        (index, if index.is_some() { self.scroll } else { 0.0 })
    }

    pub(super) fn return_position(&self, rows: &[super::Item]) -> (Option<usize>, f32) {
        let index = super::exact_catalog_index(rows, &self.item);
        (index, if index.is_some() { self.scroll } else { 0.0 })
    }
}

/// If a restored card moved outside the visible clip (e.g. after a catalog
/// re-sort, refresh, or viewport reflow), compute the content-space interval
/// needed to reveal that exact card without losing focus or jumping to row 0.
pub(super) fn restored_card_reveal_span(scroll_pos: f32, rect: Rect, clip: Rect) -> Option<(f32, f32)> {
    if !scroll_pos.is_finite() || !rect.is_positive() || !clip.is_positive() || clip.contains_rect(rect) {
        return None;
    }
    let start = rect.top() - clip.top() + scroll_pos;
    let end = start + rect.height();
    (start.is_finite() && end.is_finite()).then_some((start, end))
}

/// Combine broker snapshot status with any immediate local dispatch failure so
/// a failed "Load more" is never masked by a previously Ready page and Retry
/// always replays the exact failed direction (`first = true` vs `false`).
pub(super) fn live_query_state(
    remote_page: Option<&NativeCommunityPage>,
    failed_request: Option<bool>,
) -> (crate::builtin::settings::NativeCommunityStatus, bool) {
    use crate::builtin::settings::NativeCommunityStatus as Status;
    if let Some(retry_first) = failed_request {
        return (Status::Failed, retry_first);
    }
    match remote_page {
        Some(page) => (page.status, page.status != Status::Failed || page.retry_first),
        None => (Status::Idle, true),
    }
}

pub(super) fn community_head_action_label(status: Status, first: bool) -> &'static str {
    if status == Status::Failed && first { t!("Retry") } else { t!("Refresh") }
}

#[cfg(test)]
#[test]
fn w53_m35k_community_tail_uses_the_real_page_direction_and_boundary() {
    fn classify(status: Status, more: bool, retry_first: bool, local_failure: Option<bool>) -> Option<CommunityTail> {
        let page = NativeCommunityPage { rows: Arc::new(Vec::new()), status, more, retry_first };
        let (effective, first) = live_query_state(Some(&page), local_failure);
        CommunityTail::from_page(&page, effective, first)
    }

    use CommunityTail::{Complete, More, Partial, Retry, Waiting};
    assert_eq!(classify(Status::Ready, true, true, None), Some(More));
    assert_eq!(classify(Status::Loading, true, false, None), Some(Waiting));
    assert_eq!(classify(Status::Failed, true, false, None), Some(Retry));
    assert_eq!(classify(Status::Ready, true, true, Some(false)), Some(Retry));
    assert_eq!(classify(Status::Loading, true, true, None), None, "first query cannot claim the old cursor");
    assert_eq!(classify(Status::Failed, true, true, None), None, "first failure remains a header action");
    assert_eq!(classify(Status::Ready, true, true, Some(true)), None, "local first failure is not continuation");
    assert_eq!(classify(Status::Ready, false, false, None), Some(Complete));
    assert_eq!(classify(Status::Ready, false, true, None), None, "first result without a cursor has no continuation");
    assert_eq!(classify(Status::Partial, false, true, None), Some(Partial));
    assert!(More.actionable() && Retry.actionable());
    assert!([Waiting, Complete, Partial].into_iter().all(|state| !state.actionable()));
}

/// Index zero is the document's real legacy mapping projection. Higher
/// indexes identify only parsed sets/layers, never a neighboring document.
pub(super) fn next_review_set(selected: usize, set_count: usize, lb: bool, rb: bool, clicked: bool) -> Option<usize> {
    let count = set_count + 1;
    if count <= 1 || (lb && rb) { return None; }
    let selected = selected.min(count - 1);
    if rb || (!lb && clicked) { Some((selected + 1) % count) }
    else if lb { Some((selected + count - 1) % count) }
    else { None }
}

/// Shared read-only selector for cached community and actual personal
/// documents. A set change draws the old projection for this frame and
/// retires all co-occurring action input before the next paint.
pub(super) fn review_set_control(bp: &mut BigPicture, ui: &Ui, f: &Frame, preview: &Preview,
    y: &mut f32, selector: Id, current: usize, ready: bool) -> (usize, Option<usize>) {
    let len = preview.action_sets.len();
    let selected = current.min(len);
    if len == 0 { return (0, None); }
    let row = Rect::from_min_size(pos2(f.view.left()+f.pad,*y),
        vec2((f.view.width()-2.0*f.pad).max(1.0),(53.0*f.s).max(super::paint::MIN_HIT_TARGET_PX)));
    let label = format!("{} {}/{}", t!("Action Sets"), selected + 1, len + 1);
    let hit = layout_action_row(bp,ui,f,selector,row,icons::CONTROLLER,&label,"");
    *y = row.bottom() + 5.0*f.s;
    let armed = ready && ui.is_enabled() && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard();
    let click = hit.activated && !bp.focus.moved && f.view.contains_rect(row) && ui.clip_rect().contains_rect(row);
    let change = armed.then(||next_review_set(selected,len,f.lb,f.rb,click)).flatten();
    if armed && (change.is_some() || f.lb || f.rb) {
        let _ = bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    (selected, change)
}

pub(super) fn review_contact_fence(retired: bool, down: bool, pressed: bool, released: bool) -> (bool,bool) {
    let blocked=retired && (!pressed || released);
    (blocked,blocked && (!released || down))
}

pub(super) fn settle_review_set(bp: &mut BigPicture, ui: &Ui, picker: &mut super::Picker,
    selector: Id, next: usize) {
    picker.review_contact_retired |= ui.input(|i|i.pointer.primary_down());
    picker.summary_set = next;
    picker.displayed = None;
    *bp.scroller("page") = Default::default();
    super::restore_template_focus(bp,selector);
    ui.ctx().request_repaint();
}

/// Published item/header is not enough for a replaced body. Compare the
/// document actually reviewed with the managed source re-read for that item.
pub(super) fn reviewed_document_current<T: PartialEq>(expected: Option<&T>, actual: Option<&T>) -> bool {
    expected.is_some_and(|old| actual == Some(old))
}

/// No catalog row order, title or cached metadata can replace the exact
/// managed community choice and document already reviewed by the user.
pub(super) fn personal_copy_review_matches(choice: &BindingChoice, expected: &super::LayoutDocument,
    actual_choice: &BindingChoice, actual: Option<&super::LayoutDocument>) -> bool {
    matches!((choice, actual_choice), (BindingChoice::Community(id), BindingChoice::Community(actual_id))
        if *id != 0 && id == actual_id)
        && reviewed_document_current(Some(expected), actual)
}

impl super::Picker {
    /// The local cache reread must not discard the live read-only page/cursor
    /// when returning from an exact Community card. All other loading paths
    /// still drop the old token; the broker's weak reference fences late replies.
    pub(super) fn reload_return_catalog(&mut self, load: impl FnOnce(&mut Self)) {
        let live = if self.view == super::View::Templates && self.choose_tab == 3
            && self.return_catalog.as_ref().is_some_and(|opener| opener.tab == 3) {
            self.live_community.take()
        } else { None };
        load(self);
        if self.view == super::View::Loading {
            self.live_community = live;
        }
    }

    /// A preview is opened for the controller roster on which the card was
    /// chosen. A replacement endpoint must not inherit its receiver, visible
    /// action set, confirm target or return-focus ticket, even at equal count.
    pub(super) fn retire_catalog_device_preview(&mut self) {
        use super::View;
        // A same-count controller replacement must retire the broker's
        // pending page even if there was no selected cache card or preview.
        let was_official = self.official_review.is_some();
        self.live_community = None;
        self.official_browse = None;
        self.official_review = None;
        self.return_official = None;
        self.remote_review = None;
        self.return_remote = None;
        self.return_catalog = None;
        self.return_template = None;
        self.return_template_opener = None;
        self.return_personal_catalog = None;
        if let Some(opener) = self.catalog_opener.take() {
            if !matches!(self.view, View::Loading | View::Preview | View::Confirm
                | View::Verified | View::CachedCommunity | View::Failed) { return; }
            self.choose_tab = opener.tab;
            self.document = None;
            self.selection.preview = None;
            self.return_choice = None;
            self.notice = None;
            self.summary_set = 0;
            self.catalog_refresh_pending = true;
            self.switch(View::Templates); // drops the old request receiver before poll
            return;
        }
        if self.view == View::CachedCommunity {
            self.choose_tab = if was_official { 4 } else { 3 };
            self.document = None;
            self.selection.preview = None;
            self.return_choice = None;
            self.notice = None;
            self.summary_set = 0;
            self.catalog_refresh_pending = true;
            self.switch(View::Templates);
            return;
        }
        // When a real controller roster changed while previewing or confirming
        // a Browse-opened layout, retire the old template so the replacement
        // controller cannot confirm it. Keep the pads=1->0 touch fallback intact
        // when no roster was tracked (`input_roster` is None).
        if self.input_roster.is_some()
            && (matches!(self.view, View::Preview | View::Confirm | View::Verified)
                || (self.view == View::Loading && (self.verifying || self.selection.preview.is_some())))
        {
            self.document = None;
            self.selection.preview = None;
            self.return_choice = None;
            self.notice = None;
            self.summary_set = 0;
            self.switch(View::Browse);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommunityTail {
    More,
    Waiting,
    Retry,
    Partial,
    Complete,
}
impl CommunityTail {
    pub(super) fn from_page(page: &NativeCommunityPage, status: Status, first: bool) -> Option<Self> {
        match status {
            Status::Loading if page.more && !page.retry_first => Some(Self::Waiting),
            Status::Failed if page.more && !first => Some(Self::Retry),
            Status::Ready if page.more => Some(Self::More),
            Status::Ready if !page.retry_first => Some(Self::Complete),
            Status::Partial => Some(Self::Partial),
            _ => None,
        }
    }

    pub(super) fn actionable(self) -> bool {
        matches!(self, Self::More | Self::Retry)
    }

    pub(super) fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::More => (t!("Load more"), t!("Community Layouts")),
            Self::Waiting => (t!("Loading…"), t!("Load more")),
            Self::Retry => (t!("Retry"), t!("Load more")),
            Self::Partial => (t!("Community Layouts"), t!("Partial results: 2048 loaded. Refine search or refresh.")),
            Self::Complete => (t!("No more layouts"), t!("Community Layouts")),
        }
    }
}

#[derive(Clone, Copy)]
struct TailPaint {
    frame: u64,
    viewport: egui::ViewportId,
    pixels_per_point: f32,
    id: Id,
    rect: Rect,
    action: CommunityTail,
    contact: bool,
}

pub(super) struct LiveBrowse {
    scope: NativeCommunityScope,
    token: Arc<()>,
    pub(super) query: client::CommunityQuery,
    pub(super) failed_request: Option<bool>,
    tail_paint: Option<TailPaint>,
    tail_seen: Option<(Id, CommunityTail)>,
}
impl LiveBrowse {
    fn current_scope(f: &Frame, visit: Visit) -> NativeCommunityScope {
        NativeCommunityScope { owner: visit.owner, app: visit.game, login: f.app.state.launch_epoch,
            ui_login: f.app.qam_identity_epochs().0, visit: visit.opened }
    }
    pub(super) fn current(&self, f: &Frame, visit: Visit) -> bool {
        self.scope == Self::current_scope(f, visit) && f.app.state.online()
            && f.app.state.phase == client::state::Phase::LoggedIn
    }
    pub(super) fn new(f: &Frame, visit: Visit, query: client::CommunityQuery) -> Self {
        Self {
            scope: Self::current_scope(f, visit), token: Arc::new(()), query, failed_request: None,
            tail_paint: None, tail_seen: None,
        }
    }
    fn via<R>(&self, f: &mut Frame, visit: Visit,
        op: impl FnOnce(&mut Settings, &mut extensions::Ctx<'_>) -> R) -> Option<R> {
        if !self.current(f, visit) { return None; }
        let app = &mut *f.app;
        let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme,
            zoom: app.prefs.zoom, client: &app.client, actions: f.actions };
        app.registry.with_ext::<Settings, _>("settings", env, |settings, ctx| {
            (ctx.state.steam_id == self.scope.owner && ctx.state.online())
                .then(|| op(settings, ctx))
        }).flatten()
    }

    pub(super) fn filter_return(&self, row: client::CommunityLayout,
        device: super::CommunityDevice, show_all: bool) -> FilterRow {
        FilterRow::Remote(RemoteOpener {
            row, query: self.query.clone(), scope: self.scope,
            live_visit: Arc::downgrade(&self.token), device, show_all, scroll: 0.0,
        })
    }

    pub(super) fn snapshot(&self, f: &mut Frame, visit: Visit) -> Option<NativeCommunityPage> {
        self.via(f, visit, |settings, ctx| settings.native_community_snapshot(ctx.state, self.scope, &self.token)).flatten()
    }
    pub(super) fn tail_changed(&mut self, ui: &Ui, id: Id, action: CommunityTail) -> bool {
        if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() { return false; }
        self.tail_seen.replace((id, action)).is_some_and(|(old_id, old)| old_id == id && old != action)
    }

    /// Only a fresh edge on the exact preceding visible action can reach
    /// the broker. A touch held across waiting, reflow, or an occluder does
    /// not become a retry just because the logical focus ID still matches.
    pub(super) fn tail_activation(&mut self, ui: &Ui, f: &Frame, id: Id,
        rect: Rect, action: CommunityTail, available: bool, can_activate: bool, hit: &super::Hit) -> bool
    {
        if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() { return false; }
        if !available || !ui.is_enabled() || !ui.is_visible() {
            self.tail_paint = None;
            return false;
        }
        let frame = ui.ctx().cumulative_frame_nr() as u64;
        let viewport = ui.ctx().viewport_id();
        let pixels_per_point = ui.ctx().pixels_per_point();
        let prior = self.tail_paint.filter(|p| p.frame.wrapping_add(1) == frame
            && p.viewport == viewport && p.pixels_per_point == pixels_per_point
            && p.id == id && p.rect == rect && p.action == action);
        let (pressed_here, down, released) = ui.input(|i| (
            i.pointer.primary_pressed() && i.pointer.press_origin().is_some_and(|pos| rect.contains(pos)),
            i.pointer.primary_down(), i.pointer.primary_released(),
        ));
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let engaged = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on()) || clicked;
        let contact = can_activate && (prior.is_some_and(|p| p.contact)
            || (prior.is_some() && pressed_here && engaged));
        self.tail_paint = Some(TailPaint { frame, viewport, pixels_per_point,
            id, rect, action, contact: contact && down && !released });
        prior.is_some()
            && super::personal_action_ready(ui, f, can_activate, hit, rect)
            && (!(clicked || released) || (clicked && contact))
    }

    pub(super) fn request(&mut self, f: &mut Frame, visit: Visit, first: bool) -> bool {
        self.tail_paint = None;
        let accepted = self.via(f, visit, |settings, ctx| settings.native_community_request(ctx, self.scope, &self.token, first, self.query.clone()))
            .unwrap_or(false);
        self.failed_request = (!accepted).then_some(first);
        accepted
    }
}

// Exact physical/producer identity; names and row ordering do not declare
// hardware. Only the repository's established USB emulation IDs map a type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LayoutCompatibility { Match, Mismatch, Unknown }
pub(super) fn compatibility(device: Option<&super::CommunityDevice>, kind: &str) -> LayoutCompatibility {
    use LayoutCompatibility::*;
    let Some(device) = device.filter(|d| d.5.is_some_and(|g| g != 0)) else { return Unknown; };
    let expected = match (device.2, device.3) {
        (0x28de, 0x1205) => "controller_neptune",
        (0x045e, 0x0b12) => "controller_xboxone",
        (0x045e, 0x028e) => "controller_xbox360",
        (0x054c, 0x0ce6) => "controller_ps5",
        _ => return Unknown,
    };
    match kind.trim().to_ascii_lowercase().as_str() {
        other if other == expected => Match,
        "controller_neptune" | "controller_xboxone" | "controller_xbox360" | "controller_ps5"
            | "controller_ps4" | "controller_switch_pro" => Mismatch,
        _ => Unknown,
    }
}
pub(super) fn compatible_visible(show_all: bool, device: Option<&super::CommunityDevice>, kind: &str) -> bool {
    show_all || compatibility(device, kind) != LayoutCompatibility::Mismatch
}
pub(super) fn compatibility_caption(device: Option<&super::CommunityDevice>, kind: &str) -> &'static str {
    match compatibility(device, kind) {
        LayoutCompatibility::Match => t!("Matching controller type"),
        LayoutCompatibility::Mismatch => t!("Different controller type"),
        LayoutCompatibility::Unknown => t!("Controller type compatibility unknown"),
    }
}
pub(super) fn current_device(picker: &super::Picker) -> Option<super::CommunityDevice> {
    super::dpad_device_scope(picker.native_endpoint.as_ref()).filter(|d| d.5.is_some_and(|g| g != 0))
}
fn exact_row(rows: &[client::CommunityLayout], row: &client::CommunityLayout) -> bool {
    let mut matches = rows.iter().filter(|r| r.id == row.id);
    row.id != 0 && matches.next() == Some(row) && matches.next().is_none()
}
pub(super) fn reviewable(row: &client::CommunityLayout) -> bool {
    row.id != 0 && row.download_version().is_some_and(|(_, _, time)| time.is_some_and(|v| v != 0))
}

/// Counters rank a public layout; they neither identify the body nor authorize
/// a new read. Compare every other field of the attested version. Destructure
/// explicitly so any future metadata field requires a deliberate decision.
fn same_review_version(expected: &client::CommunityLayout, row: &client::CommunityLayout) -> bool {
    let client::CommunityLayout { id, author, title, description, controller_type,
        votes_up: _, votes_down: _, sessions: _, content_handle, updated_at } = expected;
    reviewable(expected) && *id == row.id && *author == row.author
        && title == &row.title && description == &row.description
        && controller_type == &row.controller_type
        && *content_handle == row.content_handle && *updated_at == row.updated_at
}

/// Metadata-only button/caption eligibility for this page. The actual
/// review request still needs the fresh full-row predicate in begin().
/// Count every occurrence, including an unreviewable duplicate of an otherwise
/// valid ID, in one pass rather than re-scanning the entire page per card.
pub(super) fn reviewable_row_ids(page: &NativeCommunityPage) -> std::collections::HashSet<u64> {
    let mut eligible = std::collections::HashSet::new();
    if !matches!(page.status, Status::Ready | Status::Partial) { return eligible; }
    let mut seen = std::collections::HashSet::new();
    for row in page.rows.iter() {
        if !seen.insert(row.id) { eligible.remove(&row.id); }
        else if reviewable(row) { eligible.insert(row.id); }
    }
    eligible
}

type ReplyWriter<T> = Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<Result<T, String>>>>>;
pub(super) struct ScopedRead<T> {
    scope: NativeCommunityScope,
    device: super::CommunityDevice,
    token: Arc<()>,
    receiver: Option<std::sync::mpsc::Receiver<Result<T, String>>>,
    started: std::time::Instant,
    accepts: fn(model::AppId, &T) -> bool,
    pub(super) result: Option<Result<T, String>>,
}
impl<T> ScopedRead<T> {
    fn new(f: &Frame, visit: Visit, device: super::CommunityDevice,
        accepts: fn(model::AppId, &T) -> bool) -> (Self, ReplyWriter<T>) {
        Self::new_scoped(LiveBrowse::current_scope(f, visit), device, std::time::Instant::now(), accepts)
    }

    fn new_scoped(scope: NativeCommunityScope, device: super::CommunityDevice,
        started: std::time::Instant, accepts: fn(model::AppId, &T) -> bool) -> (Self, ReplyWriter<T>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        (Self { scope, device, token: Arc::new(()), receiver: Some(rx), started, accepts, result: None },
            Arc::new(std::sync::Mutex::new(Some(tx))))
    }
    pub(super) fn current(&self, f: &Frame, visit: Visit, device: Option<&super::CommunityDevice>) -> bool {
        self.scope == LiveBrowse::current_scope(f, visit) && device == Some(&self.device)
            && self.scope.owner == f.app.state.steam_id && self.scope.login != 0
            && f.app.state.account != "demo" && f.app.state.online()
            && f.app.state.phase == client::state::Phase::LoggedIn
    }
    pub(super) fn poll(&mut self) -> bool {
        self.poll_at(std::time::Instant::now())
    }

    fn poll_at(&mut self, now: std::time::Instant) -> bool {
        let Some(rx) = self.receiver.as_ref() else { return false; };
        match rx.try_recv() {
            Ok(Ok(report)) if !(self.accepts)(self.scope.app, &report) => {
                self.result = Some(Err("Read unavailable".into()));
            }
            Ok(value) => self.result = Some(value),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.result = Some(Err("Read unavailable".into())),
            Err(std::sync::mpsc::TryRecvError::Empty)
                if now.saturating_duration_since(self.started) < std::time::Duration::from_secs(45) => return false,
            Err(_) => self.result = Some(Err("Read timed out".into())),
        }
        self.receiver = None;
        // Retire transport authority on all terminal reads.
        self.token = Arc::new(());
        true
    }
}

/// A compatibility toggle is a paint-only handoff, not a preview lease.
/// Match the entire current projection before reusing a row or scroll offset.
#[derive(PartialEq)]
pub(super) struct FilterProjection {
    pub(super) visit: Visit,
    pub(super) login: (u64, u64),
    pub(super) device: Option<super::CommunityDevice>,
    pub(super) query: client::CommunityQuery,
    pub(super) tab: usize,
    pub(super) epoch: u64,
    pub(super) revision: u64,
    pub(super) show_all: bool,
    pub(super) viewport: egui::ViewportId,
    pub(super) frame: u64,
}

pub(super) enum FilterRow {
    Cached(super::Item),
    Remote(RemoteOpener),
    Official(client::BindingOption),
}

pub(super) struct FilterReturn {
    pub(super) projection: FilterProjection,
    pub(super) row: Option<FilterRow>,
    pub(super) scroll: f32,
}

impl FilterReturn {
    pub(super) fn current(&self, projection: &FilterProjection, surface: bool) -> bool {
        surface && &self.projection == projection
    }

    pub(super) fn position(&self, exact: bool) -> f32 {
        if exact && self.row.is_some() && self.scroll.is_finite() {
            self.scroll.max(0.0)
        } else {
            0.0
        }
    }
}

pub(super) struct RemoteOpener {
    pub(super) row: client::CommunityLayout,
    query: client::CommunityQuery,
    scope: NativeCommunityScope,
    live_visit: std::sync::Weak<()>,
    device: super::CommunityDevice,
    show_all: bool,
    pub(super) scroll: f32,
}
impl RemoteOpener {
    pub(super) fn current(&self, f: &Frame, visit: Visit, query: &client::CommunityQuery,
        device: Option<&super::CommunityDevice>, show_all: bool) -> bool {
        self.scope == LiveBrowse::current_scope(f, visit) && &self.query == query
            && device == Some(&self.device) && self.show_all == show_all
            && compatible_visible(show_all, device, &self.row.controller_type)
    }
    fn current_row<'a>(&self, page: Option<&'a NativeCommunityPage>) -> Option<&'a client::CommunityLayout> {
        // A first-page refresh retains the old rows for a read-only paint.
        // Those rows cannot vouch for a reviewed body or a Back destination
        // until the new head succeeds. A continuation only appends to the
        // established prefix, so its wait or failure does not revoke it.
        if self.live_visit.strong_count() == 0 { return None; }
        let page = page?;
        let current_prefix = match page.status {
            Status::Ready | Status::Partial => true,
            Status::Loading | Status::Failed => !page.retry_first && page.more,
            Status::Idle => false,
        };
        if !current_prefix { return None; }
        let mut rows = page.rows.iter().filter(|row| row.id == self.row.id);
        let row = rows.next()?;
        (rows.next().is_none() && same_review_version(&self.row, row)).then_some(row)
    }

    pub(super) fn exact(&self, page: Option<&NativeCommunityPage>) -> bool {
        self.current_row(page).is_some()
    }

    /// Only the actual unique row of the *painted* page may restore focus
    /// and scroll. The earlier return snapshot can no longer attest a changed
    /// or ambiguous second snapshot; a counter-only accepted head can.
    pub(super) fn matches_painted_row(&self, page: &NativeCommunityPage,
        row: &client::CommunityLayout) -> bool {
        row.id == self.row.id && self.current_row(Some(page))
            .is_some_and(|current| std::ptr::eq(current, row))
    }
}
pub(super) struct RemoteReview {
    pub(super) opener: RemoteOpener,
    pub(super) read: ScopedRead<client::LayoutDocument>,
    pub(super) preview: Option<Preview>,
}
impl RemoteReview {
    pub(super) fn begin(f: &mut Frame, visit: Visit, live: &LiveBrowse, row: client::CommunityLayout,
        device: super::CommunityDevice, show_all: bool, scroll: f32) -> Option<Self> {
        if !reviewable(&row) || !live.current(f, visit) || !compatible_visible(show_all, Some(&device), &row.controller_type)
            || !f.app.state.online() || f.app.state.account == "demo"
            || !live.snapshot(f, visit).is_some_and(|page| matches!(page.status,
                crate::builtin::settings::NativeCommunityStatus::Ready | crate::builtin::settings::NativeCommunityStatus::Partial)
                    && exact_row(&page.rows, &row)) { return None; }
        let generation = device.5.filter(|g| *g != 0)?;
        let (read, reply) = ScopedRead::new(f, visit, device.clone(), |_, _| true);
        f.app.client.send(client::Command::ReviewCommunityLayout { owner: visit.owner, epoch: read.scope.login,
            app_id: visit.game, device: (device.0.clone(), generation), visit: Arc::downgrade(&read.token),
            row: row.clone(), reply });
        Some(Self { opener: RemoteOpener { row, query: live.query.clone(), scope: read.scope,
            live_visit: Arc::downgrade(&live.token), device, show_all, scroll }, read, preview: None })
    }
    pub(super) fn poll(&mut self) -> bool {
        if !self.read.poll() { return false; }
        if let Some(Ok(document)) = self.read.result.as_ref() {
            self.preview = Some(Preview::new(document.clone()));
        }
        true
    }
}
impl ScopedRead<client::InputConfigReport> {
    fn new_official(scope: NativeCommunityScope, device: super::CommunityDevice, started: std::time::Instant)
        -> (Self, ReplyWriter<client::InputConfigReport>) {
        // A foreign report is a failed read, not a successful empty catalog.
        // Keep genuine empty reports from this app successful.
        Self::new_scoped(scope, device, started, |app, report| app != 0 && report.app_id == app)
    }
}

pub(super) fn begin_official(f: &mut Frame, visit: Visit, device: super::CommunityDevice)
    -> Option<ScopedRead<client::InputConfigReport>> {
    let generation = device.5.filter(|g| *g != 0)?;
    if !f.app.state.online() || f.app.state.account == "demo" || f.app.state.launch_epoch == 0 { return None; }
    let (read, reply) = ScopedRead::new_official(LiveBrowse::current_scope(f, visit), device.clone(), std::time::Instant::now());
    f.app.client.send(client::Command::ReadOfficialControllerSources { owner: visit.owner, epoch: read.scope.login,
        app_id: visit.game, device: (device.0, generation), visit: Arc::downgrade(&read.token), reply });
    Some(read)
}
pub(super) fn official_label(row: &client::BindingOption) -> String {
    t!("Official Workshop #{id}", id = row.workshop_id.unwrap_or(0))
}

pub(super) struct OfficialOpener {
    pub(super) row: client::BindingOption,
    pub(super) scroll: f32,
}
impl OfficialOpener {
    pub(super) fn exact(&self, report: Option<&client::InputConfigReport>, app: model::AppId) -> bool {
        report.is_some_and(|r| official_rows(r,app).into_iter().any(|row| row == &self.row))
    }
}

pub(super) fn official_rows(report: &client::InputConfigReport, app: model::AppId) -> Vec<&client::BindingOption> {
    if app == 0 || report.app_id != app { return Vec::new(); }
    report.available.iter().filter(|row| {
        let client::BindingOrigin::Official(id) = &row.origin else { return false; };
        *id != 0 && row.choice == BindingChoice::Workshop(*id) && row.workshop_id == Some(*id)
            && report.available.iter().filter(|other|
                other.origin == client::BindingOrigin::Official(*id)).count() == 1
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m29p_chooser_all_layouts_switch_tracks_attested_device() {
        let device = |vendor, product, generation| ("fixture".into(), "SDL3", vendor, product, Some(0), generation);
        let deck = device(0x28de, 0x1205, Some(1));
        let xbox = device(0x045e, 0x0b12, Some(2));
        let unproven = device(0x28de, 0x1205, None);
        let rows = ["controller_neptune", "controller_xboxone", "unverified"];
        let visible = |all, dev| rows.iter().map(|kind| compatible_visible(all, dev, kind)).collect::<Vec<_>>();
        assert_eq!(visible(false, Some(&deck)), vec![true,false,true]);
        assert_eq!(visible(true, Some(&deck)), vec![true,true,true]);
        assert_eq!(visible(false, Some(&xbox)), vec![false,true,true]);
        assert_eq!(visible(false, Some(&unproven)), vec![true,true,true]);
        assert_eq!(visible(false, None), vec![true,true,true]);
    }

    #[test]
    fn m34e_community_empty_notice_requires_complete_filtered_results() {
        use crate::builtin::settings::NativeCommunityStatus as Status;
        let page = NativeCommunityPage {
            rows: Arc::new(vec![client::CommunityLayout {
                id: 1, author: 2, title: "Different type".into(), description: String::new(),
                controller_type: "controller_ps5".into(), votes_up: 0, votes_down: 0, sessions: 0,
                content_handle: Some(3), updated_at: Some(4),
            }]), status: Status::Ready, more: false, retry_first: true,
        };
        for terms in ["", " \u{3000} "] {
            assert!(community_empty_notice(Some(&page), None, terms, 0, false));
            assert!(!community_empty_notice(Some(&page), None, terms, 1, false));
            assert!(!community_empty_notice(Some(&page), None, terms, 0, true));
            assert!(!community_empty_notice(None, None, terms, 0, false));
            assert!(!community_empty_notice(Some(&page), Some(false), terms, 0, false));
            assert!(!community_empty_notice(Some(&NativeCommunityPage { more: true, ..page.clone() }),
                None, terms, 0, false));
            for status in [Status::Idle, Status::Loading, Status::Failed, Status::Partial] {
                assert!(!community_empty_notice(Some(&NativeCommunityPage { status, ..page.clone() }),
                    None, terms, 0, false));
            }
        }
        let empty = NativeCommunityPage { rows: Arc::new(Vec::new()), ..page };
        assert!(!community_empty_notice(Some(&empty), None, "", 0, false));
        assert!(community_empty_notice(Some(&empty), None, "search terms", 0, true));
        assert!(community_catalog_empty(Some(&empty), ""));
        assert!(community_catalog_empty(Some(&empty), " \u{3000} "));
        assert!(!community_catalog_empty(Some(&empty), "search terms"));
        assert!(!community_catalog_empty(None, ""));
        assert!(!community_catalog_empty(Some(&NativeCommunityPage { more: true, ..empty.clone() }), ""));
        for status in [Status::Idle, Status::Loading, Status::Failed, Status::Partial] {
            assert!(!community_catalog_empty(Some(&NativeCommunityPage { status, ..empty.clone() }), ""));
        }
    }

    #[test]
    fn m34e_community_author_uses_only_drawable_document_declarations() {
        let declared = |fields: &str| {
            let doc = client::LayoutDocument::parse(&format!(r#""controller_mappings" {{ {fields} }}"#)).unwrap();
            declared_author_line(&doc)
        };
        for absent in [r#""title" "Twin""#, r#""author" "76561198000000000""#,
            r#""author_name" "１２３ ４""#, r##""creator_name" "#1234""##, r#""author_name" "   ""#] {
            assert_eq!(declared(absent), None);
        }
        let exact = format!("{} · 作者 Example", t!("Author"));
        assert_eq!(declared(r#""author_name" "作者 Example" "author" "123""#), Some(exact.clone()));
        assert_eq!(declared(&format!("\"author\" \"123\" \"creator_name\" \"\u{202e}作者  Example\u{2069}\"")), Some(exact));
    }

    #[test]
    fn m29p_live_community_preview_is_read_only_and_returns_exact_card() {
        let row = client::CommunityLayout { id: 42, author: 10, title: "Twin".into(), description: "fixture".into(),
            controller_type: "controller_neptune".into(), votes_up: 0, votes_down: 0, sessions: 0,
            content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, author: 11, ..row.clone() };
        let next_version = client::CommunityLayout { updated_at: Some(71), ..row.clone() };
        assert!(reviewable(&row));
        assert!(!reviewable(&client::CommunityLayout { updated_at: None, ..row.clone() }));
        assert!(exact_row(&[twin.clone(),row.clone()], &row));
        assert!(!exact_row(&[twin.clone(),next_version], &row));
        assert!(!exact_row(&[client::CommunityLayout { author: twin.author, ..row.clone() }], &row));
        assert!(!exact_row(&[row.clone(),row.clone()], &row));
        assert!(!exact_row(&[twin], &row));
    }


    #[test]
    fn m54j_cached_reorder_and_live_preview_never_share_authority() {
        use super::super::{CatalogOpener, Item};
        use std::time::Instant;
        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let visit = Visit { owner: scope.owner, game: scope.app, opened: scope.visit };
        let device: super::super::CommunityDevice = ("fixture".into(), "SDL3",
            0x045e, 0x0b12, Some(0), Some(7));
        let choice = BindingChoice::Community(42);
        let cached = Item { choice: choice.clone(), title: "Twin".into(), kind: "controller_xboxone".into() };
        let twin_cache = Item { choice: BindingChoice::Community(43), ..cached.clone() };
        let cached_opener = CatalogOpener { item: cached.clone(), visit,
            login: (scope.login, scope.ui_login), tab: 3, scroll: 117.0 };
        assert_eq!(cached_opener.return_position(&[twin_cache.clone(), cached.clone()]), (Some(1),117.0));
        assert_eq!(cached_opener.return_position(&[twin_cache]), (None,0.0));
        assert_eq!(cached_opener.return_position(&[cached.clone(),cached]), (None,0.0));

        let row = client::CommunityLayout { id: 42, author: 20, title: "Twin".into(),
            description: "fixture".into(), controller_type: "controller_xboxone".into(),
            votes_up: 1, votes_down: 2, sessions: 3, content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, author: 21, content_handle: Some(56), ..row.clone() };
        let query = client::CommunityQuery::new("Twin", client::CommunitySort::Recent);
        let old_visit = Arc::new(());
        let opener = |token: &Arc<()>| RemoteOpener { row: row.clone(), scope, query: query.clone(),
            live_visit: Arc::downgrade(token), device: device.clone(), show_all: false, scroll: 117.0 };
        let old = opener(&old_visit);
        let mut page = NativeCommunityPage { rows: Arc::new(vec![twin.clone(),row.clone()]),
            status: Status::Ready, more: true, retry_first: false };
        assert!(old.exact(Some(&page)));
        // Cached metadata (including the same title/ID) is not a live page.
        assert!(!old.exact(None));
        let now = Instant::now();
        let (retired, retired_writer) = ScopedRead::new_scoped(scope, device.clone(), now,
            |app, receipt: &(u32,u64)| app == receipt.0 && receipt.1 == 42);
        let old_read = Arc::downgrade(&retired.token);
        drop(retired);
        drop(old_visit);
        assert!(old_read.upgrade().is_none());
        assert!(retired_writer.lock().unwrap().take().unwrap().send(Ok((scope.app,row.id))).is_err());
        let current_visit = Arc::new(());
        let current = opener(&current_visit);
        assert!(!old.exact(Some(&page)), "same-name and same-ID cache cannot revive the old live visit");
        assert!(current.exact(Some(&page)));
        let (mut wrong, bad_writer) = ScopedRead::new_scoped(scope, device.clone(), now,
            |app, receipt: &(u32,u64)| app == receipt.0 && receipt.1 == 42);
        bad_writer.lock().unwrap().take().unwrap().send(Ok((scope.app,twin.id))).unwrap();
        assert!(wrong.poll_at(now));
        assert!(matches!(wrong.result.as_ref(),Some(Err(_))), "same name is not the reviewed identity");
        let (mut fresh, writer) = ScopedRead::new_scoped(scope, device, now,
            |app, receipt: &(u32,u64)| app == receipt.0 && receipt.1 == 42);
        assert!(!fresh.poll_at(now));
        writer.lock().unwrap().take().unwrap().send(Ok((scope.app,row.id))).unwrap();
        assert!(fresh.poll_at(now));
        assert!(matches!(fresh.result.as_ref(),Some(Ok((9,42)))));
        assert!(current.exact(Some(&page)));
        // A completed read is not enough if the source version is withdrawn.
        for lost in [
            client::CommunityLayout { content_handle: None, ..row.clone() },
            client::CommunityLayout { updated_at: None, ..row.clone() },
            client::CommunityLayout { author: 0, ..row.clone() },
        ] {
            assert!(!reviewable(&lost));
            page.rows = Arc::new(vec![twin.clone(), lost]);
            assert!(!current.exact(Some(&page)));
        }
        page.rows = Arc::new(vec![twin]);
        assert!(!current.exact(Some(&page)));
    }

    #[test]
    fn m54j_reordered_exact_return_needs_unique_live_row_and_reveals_its_own_span() {
        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let token = Arc::new(());
        let row = client::CommunityLayout { id: 42, author: 20, title: "Twin".into(),
            description: "fixture".into(), controller_type: "controller_xboxone".into(),
            votes_up: 1, votes_down: 2, sessions: 3, content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, author: 21, ..row.clone() };
        let opener = RemoteOpener { row: row.clone(), scope, live_visit: Arc::downgrade(&token),
            query: client::CommunityQuery::new("",client::CommunitySort::Votes),
            device: ("fixture".into(),"SDL3",0x045e,0x0b12,Some(0),Some(7)),
            show_all: false, scroll: 117.0 };
        let mut page = NativeCommunityPage { rows: Arc::new(vec![row.clone(),twin.clone()]),
            status: Status::Ready,more: true,retry_first: false };
        assert!(opener.exact(Some(&page)));
        page.rows = Arc::new(vec![twin.clone(),row.clone()]);
        assert!(opener.exact(Some(&page)));
        assert_eq!(opener.scroll,117.0);
        // No ordinal or title substitution. Reveal uses the moved card's actual
        // post-reflow rect, not the original position or the neighbor's rect.
        for s in [1.0,1.25,1.5] {
            let clip = Rect::from_min_size(pos2(10.0*s,100.0*s),vec2(220.0*s,180.0*s));
            let offscreen = Rect::from_min_size(pos2(10.0*s,310.0*s),vec2(220.0*s,60.0*s));
            let span = restored_card_reveal_span(117.0*s,offscreen,clip).unwrap();
            assert!((span.0-327.0*s).abs()<0.01 && (span.1-387.0*s).abs()<0.01);
            assert!(restored_card_reveal_span(117.0*s,offscreen.translate(vec2(0.0,-120.0*s)),clip).is_none());
        }
        page.status = Status::Loading;
        page.retry_first = true;
        assert!(!opener.exact(Some(&page)), "old head pixels cannot attest return");
        page.retry_first = false;
        assert!(opener.exact(Some(&page)), "accepted prefix survives continuation wait");
        page.status = Status::Ready;
        page.rows = Arc::new(vec![row.clone(),row.clone(),twin.clone()]);
        assert!(!opener.exact(Some(&page)));
        page.rows = Arc::new(vec![twin,client::CommunityLayout { content_handle: Some(77), ..row }]);
        assert!(!opener.exact(Some(&page)), "same ID with a new body is a different review");
        drop(token);
        assert!(!opener.exact(Some(&page)));
    }


    #[test]
    fn m54p_counter_only_head_restores_the_unique_current_painted_version() {
        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let token = Arc::new(());
        let row = client::CommunityLayout { id: 42, author: 20, title: "Twin".into(),
            description: "fixture".into(), controller_type: "controller_xboxone".into(),
            votes_up: 1, votes_down: 2, sessions: 3, content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, author: 21, ..row.clone() };
        let opener = || RemoteOpener { row: row.clone(), scope, live_visit: Arc::downgrade(&token),
            query: client::CommunityQuery::new("",client::CommunitySort::Votes),
            device: ("fixture".into(),"SDL3",0x045e,0x0b12,Some(0),Some(7)),
            show_all: false, scroll: 117.0 };
        let returned = opener();
        let filter = FilterRow::Remote(opener());
        let render = |exact, page: &NativeCommunityPage, index| {
            super::super::community_restore_painted_row(exact, Some(&returned), None,
                page, &page.rows[index])
        };
        let filter_render = |page: &NativeCommunityPage, index| {
            super::super::community_restore_painted_row(false, None, Some(&filter),
                page, &page.rows[index])
        };
        let counted = client::CommunityLayout { votes_up: 42, votes_down: 7, sessions: 300, ..row.clone() };
        let mut page = NativeCommunityPage { rows: Arc::new(vec![twin.clone(), counted.clone()]),
            status: Status::Ready, more: true, retry_first: true };
        assert_ne!(counted, row);
        assert_eq!(counted.download_version(), row.download_version());
        assert!(returned.exact(Some(&page)), "fresh accepted counters-only head is still this version");
        assert!(!render(true,&page,0) && render(true,&page,1));
        assert!(!filter_render(&page,0) && filter_render(&page,1));
        assert!(!render(false,&page,1), "a paint match is not a return-scope admission");
        assert!(!exact_row(&page.rows,&row), "old metadata is not the new read request");
        assert!(exact_row(&page.rows,&counted), "new read sends the actual current row");
        for changed in [
            client::CommunityLayout { author: 21, ..counted.clone() },
            client::CommunityLayout { content_handle: Some(56), ..counted.clone() },
            client::CommunityLayout { updated_at: Some(71), ..counted.clone() },
            client::CommunityLayout { updated_at: None, ..counted.clone() },
            client::CommunityLayout { controller_type: "controller_ps5".into(), ..counted.clone() },
            client::CommunityLayout { title: "Changed title".into(), ..counted.clone() },
            client::CommunityLayout { description: "Changed body metadata".into(), ..counted.clone() },
        ] {
            page.rows = Arc::new(vec![twin.clone(), changed]);
            assert!(!returned.exact(Some(&page)));
            assert!(!render(true,&page,1) && !filter_render(&page,1),
                "even an admitted prior snapshot cannot reveal a replaced row");
        }
        page.rows = Arc::new(vec![counted.clone(), row.clone()]);
        assert!(!returned.exact(Some(&page)) && !render(true,&page,0) && !filter_render(&page,1));
        page.rows = Arc::new(vec![twin, counted]);
        for status in [Status::Loading, Status::Failed] {
            page.status = status;
            page.retry_first = true;
            assert!(!returned.exact(Some(&page)) && !render(true,&page,1));
            page.retry_first = false;
            assert!(returned.exact(Some(&page)) && render(true,&page,1), "continuation still owns the prefix");
        }
        page.status = Status::Idle;
        assert!(!returned.exact(Some(&page)) && !render(true,&page,1));
        page.status = Status::Partial;
        assert!(returned.exact(Some(&page)) && render(true,&page,1));
        let copy = page.rows[1].clone();
        assert!(!super::super::community_restore_painted_row(true,Some(&returned),None,&page,&copy),
            "only a row of the actual painted snapshot supplies the return geometry");
        drop(token);
        assert!(!returned.exact(Some(&page)) && !render(true,&page,1) && !filter_render(&page,1));
    }

    #[test]
    fn m54p_current_buttons_do_not_borrow_authority_from_duplicate_or_pending_rows() {
        let row = client::CommunityLayout { id: 42, author: 20, title: "Twin".into(),
            description: "fixture".into(), controller_type: "controller_xboxone".into(),
            votes_up: 1, votes_down: 2, sessions: 3, content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, ..row.clone() };
        let counted = client::CommunityLayout { votes_up: 42, votes_down: 7, sessions: 300, ..row.clone() };
        let invalid = client::CommunityLayout { updated_at: None, ..row.clone() };
        let mut page = NativeCommunityPage { rows: Arc::new(vec![twin.clone(), counted.clone()]),
            status: Status::Ready, more: true, retry_first: false };
        assert_eq!(reviewable_row_ids(&page), [42,43].into_iter().collect());
        for rows in [vec![invalid.clone(), counted.clone(), twin.clone()],
            vec![counted.clone(), row.clone(), invalid, twin.clone()]] {
            page.rows = Arc::new(rows);
            assert_eq!(reviewable_row_ids(&page), [43].into_iter().collect(), "every duplicate is ineligible");
        }
        page.rows = Arc::new(vec![twin, counted]);
        for status in [Status::Loading, Status::Failed, Status::Idle] {
            page.status = status;
            assert!(reviewable_row_ids(&page).is_empty(), "prefix can be painted but is not a new read grant");
        }
        page.status = Status::Partial;
        assert_eq!(reviewable_row_ids(&page), [42,43].into_iter().collect());
    }

    #[test]
    fn m42d_cancel_retires_pending_review_without_losing_community_opener() {
        use super::super::{Picker, View};
        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let device = ("fixture".into(), "SDL3", 0x045e, 0x0b12, Some(0), Some(7));
        let query = client::CommunityQuery::new("Twin", client::CommunitySort::Recent);
        let catalog = Arc::new(());
        let catalog_ticket = Arc::downgrade(&catalog);
        let selected = client::CommunityLayout { id: 42, author: 20, title: "Twin".into(),
            description: "fixture".into(), controller_type: "controller_xboxone".into(),
            votes_up: 0, votes_down: 0, sessions: 0, content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, author: 21, ..selected.clone() };
        let (review_tx, review_rx) = std::sync::mpsc::sync_channel(1);
        let review_token = Arc::new(());
        let retired_review = Arc::downgrade(&review_token);
        let mut picker = Picker {
            view: View::CachedCommunity,
            choose_tab: 3,
            live_community: Some(LiveBrowse {
                scope, token: catalog, query: query.clone(), failed_request: None,
                tail_paint: None, tail_seen: None,
            }),
            remote_review: Some(RemoteReview {
                opener: RemoteOpener {
                    row: selected.clone(), query, scope, live_visit: catalog_ticket.clone(),
                    device: device.clone(), show_all: false, scroll: 117.0,
                },
                read: ScopedRead {
                    scope, device: device.clone(), token: review_token, receiver: Some(review_rx),
                    started: std::time::Instant::now(), accepts: |_, _| true, result: None,
                },
                preview: None,
            }),
            ..Default::default()
        };
        assert!(picker.back());
        assert!(picker.view == View::Templates && picker.choose_tab == 3);
        assert!(retired_review.upgrade().is_none());
        assert!(review_tx.send(Err("late".into())).is_err());
        assert!(picker.remote_review.is_none() && picker.document.is_none());
        assert!(catalog_ticket.ptr_eq(&Arc::downgrade(&picker.live_community.as_ref().unwrap().token)));

        let mut page = NativeCommunityPage { rows: Arc::new(vec![twin.clone(), selected.clone()]),
            status: Status::Ready, more: true, retry_first: false };
        let returned = picker.return_remote.as_ref().expect("same chooser retained");
        assert_eq!((returned.row.id, returned.row.author, returned.scroll), (42, 20, 117.0));
        assert!(returned.exact(Some(&page)), "another author with the same title is not the opener");
        page.more = false; // accepted empty continuation retains the earlier rows
        assert!(returned.exact(Some(&page)));
        assert_eq!(CommunityTail::from_page(&page, Status::Ready, true), Some(CommunityTail::Complete));
        page.rows = Arc::new(vec![twin, selected.clone(), selected.clone()]);
        assert!(!returned.exact(Some(&page)), "ambiguous repeated ID does not restore any card");
        page.rows = Arc::new(vec![]);
        assert!(!returned.exact(Some(&page)), "a removed card does not restore via title or index");

        picker.switch(View::Browse);
        assert!(catalog_ticket.upgrade().is_none() && picker.return_remote.is_none());
    }

    #[test]
    fn m43c_community_return_requires_a_current_head_and_live_visit() {
        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let catalog = Arc::new(());
        let row = client::CommunityLayout { id: 42, author: 20, title: "Twin".into(),
            description: "fixture".into(), controller_type: "controller_xboxone".into(),
            votes_up: 0, votes_down: 0, sessions: 0, content_handle: Some(55), updated_at: Some(70) };
        let twin = client::CommunityLayout { id: 43, author: 21, ..row.clone() };
        let ticket = RemoteOpener {
            row: row.clone(), scope, live_visit: Arc::downgrade(&catalog),
            query: client::CommunityQuery::new("Twin", client::CommunitySort::Recent),
            device: ("fixture".into(), "SDL3", 0x045e, 0x0b12, Some(0), Some(7)),
            show_all: false, scroll: 117.0,
        };
        let mut page = NativeCommunityPage { rows: Arc::new(vec![twin.clone(), row.clone()]),
            status: Status::Ready, more: true, retry_first: false };
        assert!(ticket.exact(Some(&page)));
        for status in [Status::Loading, Status::Failed] {
            page.status = status;
            page.retry_first = false;
            assert!(ticket.exact(Some(&page)), "continuation still attests the exact prefix");
            page.retry_first = true;
            assert!(!ticket.exact(Some(&page)), "head replacement retains pixels, not return authority");
        }
        page.status = Status::Ready;
        page.more = false;
        page.rows = Arc::new(vec![twin.clone()]);
        assert!(!ticket.exact(Some(&page)), "same title is not the same layout");
        page.rows = Arc::new(vec![twin.clone(), client::CommunityLayout { updated_at: Some(71), ..row.clone() }]);
        assert!(!ticket.exact(Some(&page)), "new source version requires a newly opened card");
        page.rows = Arc::new(vec![twin, row]);
        assert!(ticket.exact(Some(&page)), "successful head in this visit reattests the exact row");
        drop(catalog);
        let _replacement = Arc::new(());
        assert!(!ticket.exact(Some(&page)), "even identical rows cannot rearm a dropped query visit");
    }

    #[test]
    fn m42d_official_foreign_reply_is_unavailable_empty_reply_is_not_and_retry_is_fresh() {
        use std::time::{Duration, Instant};

        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let device = ("fixture".into(), "SDL3", 0x045e, 0x0b12, Some(0), Some(7));
        let now = Instant::now();
        let make = || ScopedRead::new_official(scope, device.clone(), now);
        let report = |app_id| client::InputConfigReport { app_id, ..Default::default() };

        let (mut foreign, foreign_writer) = make();
        let foreign_token = Arc::downgrade(&foreign.token);
        foreign_writer.lock().unwrap().take().unwrap().send(Ok(report(scope.app + 1))).unwrap();
        assert!(foreign.poll_at(now));
        assert!(matches!(foreign.result.as_ref(), Some(Err(_))), "foreign report must expose Retry, not an empty result");
        assert!(!foreign.poll_at(now) && foreign_token.upgrade().is_none());

        let (mut timeout, timeout_writer) = make();
        let expired = Arc::downgrade(&timeout.token);
        assert!(!timeout.poll_at(now + Duration::from_secs(44)));
        assert!(timeout.result.is_none());
        assert!(timeout.poll_at(now + Duration::from_secs(45)));
        assert_eq!(timeout.result.as_ref().and_then(|result| result.as_ref().err()).map(String::as_str),
            Some("Read timed out"));
        assert!(expired.upgrade().is_none());
        let (mut retry, writer) = make();
        assert!(!expired.ptr_eq(&Arc::downgrade(&retry.token)));
        assert!(timeout_writer.lock().unwrap().take().unwrap().send(Ok(report(scope.app))).is_err());
        assert!(!retry.poll_at(now));
        writer.lock().unwrap().take().unwrap().send(Ok(report(scope.app))).unwrap();
        assert!(retry.poll_at(now));
        let Some(Ok(current)) = retry.result.as_ref() else { panic!("genuine empty result is successful"); };
        assert!(official_rows(current, scope.app).is_empty());
    }

    #[test]
    fn m29p_official_chooser_uses_scoped_report_not_local_or_community_names() {
        let row = |id, kind: &str| client::BindingOption { choice: BindingChoice::Workshop(id),
            origin: client::BindingOrigin::Official(id), controller_type: kind.into(), label: "Twin".into(),
            path: None, workshop_id: Some(id) };
        let a = row(42,"controller_neptune");
        let b = row(43,"controller_xboxone");
        let community = client::BindingOption { choice: BindingChoice::Community(42),
            origin: client::BindingOrigin::Community(42), ..a.clone() };
        let mut report = client::InputConfigReport { app_id: 7, available: vec![a.clone(),b,community], ..Default::default() };
        assert_eq!(official_rows(&report, 7).iter().map(|r| r.workshop_id.unwrap()).collect::<Vec<_>>(), vec![42,43]);
        assert!(official_rows(&report, 8).is_empty());
        let opener = OfficialOpener { row: a.clone(), scroll: 44.0 };
        assert!(opener.exact(Some(&report),7));
        assert!(!opener.exact(Some(&report),8));
        report.available.push(a);
        assert_eq!(official_rows(&report, 7).len(), 1);
        assert!(!opener.exact(Some(&report),7));
        assert!(report.document.is_none());
    }

    #[test]
    fn w52_personal_copy_does_not_follow_a_twin_or_a_replaced_managed_body() {
        let choice = BindingChoice::Community(42);
        let reviewed = client::LayoutDocument::automatic();
        let mut replacement = reviewed.clone();
        replacement.set_binding(client::Control::A, &client::Output::Pad(client::Control::B));
        assert!(personal_copy_review_matches(&choice, &reviewed, &choice, Some(&reviewed)));
        assert!(!personal_copy_review_matches(&choice, &reviewed, &BindingChoice::Community(43), Some(&reviewed)));
        assert!(!personal_copy_review_matches(&choice, &reviewed, &choice, Some(&replacement)));
        assert!(!personal_copy_review_matches(&choice, &reviewed, &choice, None));
        assert!(personal_copy_review_matches(&choice, &reviewed, &choice, Some(&reviewed)));
        assert!(!personal_copy_review_matches(&BindingChoice::Community(0), &reviewed,
            &BindingChoice::Community(0), Some(&reviewed)));
    }

    #[test]
    fn w52_template_review_actions_are_scoped_and_exclude_stale_documents() {
        assert_eq!(next_review_set(0,0,false,true,true),None);
        assert_eq!(next_review_set(2,2,false,true,false),Some(0));
        assert_eq!(next_review_set(0,2,true,false,true),Some(2));
        assert_eq!(next_review_set(1,2,true,true,true),None);
        assert_eq!(next_review_set(1,2,false,false,true),Some(2));
        assert_eq!(next_review_set(9,1,false,true,false),Some(0));
        assert_eq!(review_contact_fence(true,true,false,false),(true,true));
        assert_eq!(review_contact_fence(true,false,false,true),(true,false));
        assert_eq!(review_contact_fence(true,true,true,false),(false,false));
        assert_eq!(review_contact_fence(true,true,true,true),(true,true));
        let old=super::super::LayoutDocument::automatic();
        let mut changed=old.clone();
        changed.set_binding(client::Control::A,&client::Output::Key(0x20));
        assert!(reviewed_document_current(Some(&old),Some(&old)));
        assert!(!reviewed_document_current(Some(&old),Some(&changed)));
        assert!(!reviewed_document_current(Some(&old),None));
        assert!(!reviewed_document_current::<super::super::LayoutDocument>(None,None));
    }

    #[test]
    fn w52_catalog_return_restores_only_the_exact_current_item() {
        use super::super::{CatalogOpener, Item};
        let item = Item { choice: BindingChoice::Community(42), title: "Twin".into(), kind: "pad".into() };
        let other = Item { choice: BindingChoice::Community(43), ..item.clone() };
        let replaced = Item { kind: "changed".into(), ..item.clone() };
        let opener = CatalogOpener { item: item.clone(), visit: Visit { owner: 1, game: 9, opened: 2 },
            login: (3, 4), tab: 3, scroll: 120.0 };
        assert_eq!(opener.return_position(&[other.clone(), item.clone()]), (Some(1), 120.0));
        assert_eq!(opener.return_position(&[other]), (None, 0.0));
        assert_eq!(opener.return_position(&[replaced]), (None, 0.0));
        assert_eq!(opener.return_position(&[item.clone(), item]), (None, 0.0));
    }

    #[test]
    fn w52_catalog_filtered_return_and_badges_follow_exact_current_card() {
        use super::super::{CatalogOpener, ChooserEvidence, Item};
        let item = Item { choice: BindingChoice::Community(42), title: "Twin layout".into(), kind: "pad".into() };
        let other = Item { choice: BindingChoice::Community(43), ..item.clone() };
        let rows = vec![other.clone(),item.clone()];
        let evidence = ChooserEvidence { selected: Some(item.choice.clone()),
            title: Some(item.title.clone()),kind:Some(item.kind.clone()),..Default::default() };
        let opener = CatalogOpener { item: item.clone(), visit: Visit { owner:1,game:9,opened:2 },
            login:(3,4),tab:3,scroll:120.0 };
        assert_eq!(opener.return_position_filtered(&rows,"Twin layout",&evidence),(Some(1),120.0));
        assert_eq!(opener.return_position_filtered(&rows,"missing",&evidence),(None,0.0));
        assert_eq!(opener.return_position_filtered(&[other],"Twin",&evidence),(None,0.0));
        assert_eq!(catalog_visible_row(&rows,&item,1,"",&evidence),None);
        let ambiguous=vec![item.clone(),item.clone()];
        assert_eq!(opener.return_position_filtered(&ambiguous,"",&evidence),(None,0.0));
        let (_,_,selected,selectable)=catalog_row_presentation(&ambiguous,0,3,&evidence);
        assert!(!selected && !selectable);
        let (_,community,_,selectable)=catalog_row_presentation(&rows,1,3,&evidence);
        assert!(selectable && community.contains(t!("Cached community layout (read-only)")));
        let local=vec![Item{choice:BindingChoice::Auto,..item}];
        let (_,origin,_,selectable)=catalog_row_presentation(&local,0,0,&evidence);
        assert!(selectable && !origin.contains(t!("Cached community layout (read-only)")));
        assert!(catalog_empty_query_notice("missing",0));
        assert!(!catalog_empty_query_notice("missing",1));
        assert!(!catalog_empty_query_notice("  ",0));
    }

    #[test]
    fn w52_queued_template_doc_and_action_set_cannot_follow_replacement_device() {
        use super::super::{CalDevice, CatalogOpener, Item, LayoutDocument, Picker, Preview, Reply, View};
        let device = CalDevice { id: "fixture".into(), name: "Offline".into(), backend: "SDL3",
            vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown, key: "fixture".into() };
        let old = vec![(device.clone(), Some(7))];
        let replacement = vec![(device, Some(8))];
        let item = Item { choice: BindingChoice::Community(21), title: "First".into(), kind: "pad".into() };
        let visit = Visit { owner: 1, game: 9, opened: 2 };
        for view in [View::Loading, View::Preview, View::CachedCommunity, View::Confirm, View::Verified] {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut picker = Picker { view, pads: Some(1), input_roster: Some(Some(old.clone())),
                catalog_opener: Some(CatalogOpener { item: item.clone(), visit, login: (3, 4), tab: 3, scroll: 90.0 }),
                pending: Some(rx), summary_set: 2, ..Default::default() };
            picker.selection.bind(visit, &BindingChoice::Auto);
            picker.selection.items = vec![item.clone()];
            assert!(picker.selection.select(0));
            if view != View::Loading { picker.document = Some(Preview::new(LayoutDocument::automatic())); }
            assert!(!picker.sync_device_roster(1, Some(old.clone())));
            assert_eq!(picker.summary_set, 2);
            assert!(picker.view == view && picker.pending.is_some() && picker.catalog_opener.is_some());
            assert!(tx.send(Reply::Document(Some(Preview::new(LayoutDocument::automatic())))).is_ok());
            assert!(picker.sync_device_roster(1, Some(replacement.clone())));
            picker.poll();
            assert!(picker.view == View::Templates && picker.catalog_refresh_pending);
            assert_eq!((picker.choose_tab, picker.summary_set), (3, 0));
            assert!(picker.pending.is_none() && picker.document.is_none() && picker.selection.preview.is_none());
            assert!(picker.preview_origin.is_none() && picker.verified_preview_document.is_none());
            assert!(picker.catalog_opener.is_none() && picker.return_catalog.is_none());
            assert!(tx.send(Reply::Checked(true)).is_err());
            assert!(!picker.selection.commit(visit, &BindingChoice::Auto, |_| panic!("no implicit Apply")));
        }
    }

    #[test]
    fn m26e_community_back_keeps_exact_page_ticket_until_roster_replacement() {
        use super::super::{CatalogOpener, CalDevice, Item, Picker, Reply, View, game_input};
        let visit = Visit { owner: 1, game: 9, opened: 2 };
        let scope = NativeCommunityScope { owner: visit.owner, app: visit.game, login: 3,
            ui_login: 4, visit: visit.opened };
        let token = Arc::new(());
        let retired = Arc::downgrade(&token);
        const SEARCH: &str = "Twin";
        let sort = client::CommunitySort::Recent;
        let query = client::CommunityQuery::new(SEARCH, sort);
        let item = Item { choice: BindingChoice::Community(21), title: "Twin".into(), kind: "pad".into() };
        let device = CalDevice { id: "fixture".into(), name: "Synthetic".into(), backend: "SDL3",
            vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown, key: "fixture".into() };
        let mut picker = Picker { view: View::CachedCommunity, choose_tab: 3,
            pads: Some(1), input_roster: Some(Some(vec![(device.clone(), Some(7))])),
            live_community: Some(LiveBrowse {
                scope, token, query: query.clone(), failed_request: None,
                tail_paint: None, tail_seen: None,
            }),
            catalog_search: super::super::CatalogSearch { query: SEARCH.into(), community_sort: sort, ..Default::default() },
            catalog_opener: Some(CatalogOpener { item: item.clone(), visit, login: (3, 4), tab: 3, scroll: 120.0 }),
            ..Default::default() };
        assert!(picker.back() && picker.catalog_refresh_pending);
        assert_eq!(picker.return_catalog.as_ref().unwrap().scroll, 120.0);
        assert!(picker.back() && picker.view == View::Templates, "duplicate Back before restore cannot leave the chooser");
        let (tx, rx) = std::sync::mpsc::channel();
        picker.after_catalog_tab = Some(3);
        picker.reload_return_catalog(|p| { p.switch(View::Loading); p.pending = Some(rx); });
        assert!(retired.upgrade().is_some(), "same visit retains accumulated broker pages");
        let restored = picker.live_community.as_ref().expect("live page survives the reload");
        assert_eq!(restored.query, query, "the retained page keeps its non-default search and sort");
        assert!(retired.ptr_eq(&Arc::downgrade(&restored.token)), "same broker ticket");
        tx.send(Reply::Items(vec![item.clone()], game_input::CommunityCache::Present)).unwrap_or_else(|_| panic!("local reload"));
        picker.poll();
        assert!(picker.view == View::Templates);
        assert_eq!(picker.return_catalog.as_ref().unwrap().return_position(&picker.selection.items), (Some(0), 120.0));
        assert!(retired.upgrade().is_some());
        assert_eq!(picker.live_community.as_ref().map(|live| &live.query), Some(&query));
        assert!(picker.sync_device_roster(1, Some(vec![(device, Some(8))])));
        assert!(retired.upgrade().is_none(), "late page from old controller has no live ticket");
        assert!(picker.return_catalog.is_none() && picker.live_community.is_none());
    }

    #[test]
    fn m26e_current_card_requires_exact_unique_readback_not_same_title() {
        use super::super::{ChooserEvidence, Item};
        let choice = BindingChoice::Community(21);
        let row = Item { choice: choice.clone(), title: "Twin".into(), kind: "pad".into() };
        let twin = Item { choice: BindingChoice::Community(22), ..row.clone() };
        let changed = Item { kind: "other".into(), ..row.clone() };
        let evidence = ChooserEvidence { selected: Some(choice.clone()), title: Some(row.title.clone()),
            kind: Some(row.kind.clone()), ..Default::default() };
        assert_eq!(current_catalog_index(&[twin.clone(), row.clone()], &choice, &evidence), Some(1));
        assert_eq!(current_catalog_index(&[twin], &choice, &evidence), None);
        assert_eq!(current_catalog_index(&[changed], &choice, &evidence), None);
        assert_eq!(current_catalog_index(&[row.clone(), row.clone()], &choice, &evidence), None);
        assert_eq!(current_catalog_index(&[row], &choice, &ChooserEvidence::default()), None);
    }

    #[test]
    fn w52_catalog_real_templates_and_custom_are_not_descriptive_snapshots() {
        for template in client::BuiltInTemplate::ALL {
            let choice = BindingChoice::Template(client::TemplateChoice::BuiltIn(template));
            assert_eq!(catalog_tab(&choice), 0);
            assert_ne!(choice_key(&choice), choice_key(&BindingChoice::Auto));
        }
        let installed = BindingChoice::Template(client::TemplateChoice::Installed(
            client::TemplateFileName::try_from("same-title.vdf".to_owned()).unwrap()));
        assert_eq!(catalog_tab(&installed), 0);
        assert_ne!(choice_key(&installed), choice_key(&BindingChoice::Template(
            client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Gamepad))));
        let custom = BindingChoice::Custom(client::LayoutId::try_from("a".repeat(32)).unwrap());
        assert_eq!(catalog_tab(&custom), 1);
        assert_ne!(choice_key(&custom), choice_key(&installed));
        assert_eq!(catalog_tab(&BindingChoice::Community(40)), 3);
        assert_ne!(choice_key(&BindingChoice::Community(40)), choice_key(&BindingChoice::Community(41)));
    }

    #[test]
    fn m27z_live_query_retry_preserves_failed_page_direction_over_ready_snapshot() {
        use crate::builtin::settings::{NativeCommunityPage, NativeCommunityStatus as Status};
        let ready_more = NativeCommunityPage {
            rows: Arc::new(Vec::new()),
            status: Status::Ready,
            more: true,
            retry_first: true,
        };
        let broker_failed_next = NativeCommunityPage {
            rows: Arc::new(Vec::new()),
            status: Status::Failed,
            more: true,
            retry_first: false,
        };
        assert_eq!(live_query_state(None, None), (Status::Idle, true));
        assert_eq!(live_query_state(None, Some(true)), (Status::Failed, true));
        assert_eq!(live_query_state(Some(&ready_more), Some(false)), (Status::Failed, false));
        assert_eq!(live_query_state(Some(&ready_more), Some(true)), (Status::Failed, true));
        assert_eq!(live_query_state(Some(&broker_failed_next), None), (Status::Failed, false));
        assert_eq!(live_query_state(Some(&ready_more), None), (Status::Ready, true));
    }

    #[test]
    fn m27z_restored_card_reveal_span_tracks_resorted_offscreen_card_only() {
        let clip = Rect::from_min_max(pos2(0.0, 100.0), pos2(800.0, 600.0));
        let visible = Rect::from_min_size(pos2(20.0, 220.0), vec2(600.0, 64.0));
        assert_eq!(restored_card_reveal_span(300.0, visible, clip), None);
        let moved_above = Rect::from_min_size(pos2(20.0, -40.0), vec2(600.0, 64.0));
        assert_eq!(restored_card_reveal_span(300.0, moved_above, clip), Some((160.0, 224.0)));
        let moved_below = Rect::from_min_size(pos2(20.0, 650.0), vec2(600.0, 64.0));
        assert_eq!(restored_card_reveal_span(300.0, moved_below, clip), Some((850.0, 914.0)));
        assert_eq!(restored_card_reveal_span(f32::NAN, moved_above, clip), None);
        assert_eq!(restored_card_reveal_span(300.0, Rect::NOTHING, clip), None);
    }

    #[test]
    fn m27z_browse_preview_and_cached_community_retire_on_controller_swap_without_catalog_opener() {
        use super::super::{CalDevice, Item, LayoutDocument, Picker, Preview, Reply, View};
        let device = CalDevice { id: "fixture".into(), name: "Offline".into(), backend: "SDL3",
            vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown, key: "fixture".into() };
        let old = vec![(device.clone(), Some(10))];
        let replacement = vec![(device, Some(11))];
        let item = Item { choice: BindingChoice::Template(client::TemplateChoice::BuiltIn(
            client::BuiltInTemplate::Gamepad)), title: "Gamepad".into(), kind: "pad".into() };
        let visit = Visit { owner: 1, game: 9, opened: 2 };
        for view in [View::Loading, View::Preview, View::Confirm, View::Verified] {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut picker = Picker { view, pads: Some(1), input_roster: Some(Some(old.clone())),
                pending: Some(rx), summary_set: 1, ..Default::default() };
            picker.selection.bind(visit, &BindingChoice::Auto);
            picker.selection.items = vec![item.clone()];
            assert!(picker.selection.select(0));
            if view != View::Loading { picker.document = Some(Preview::new(LayoutDocument::automatic())); }
            assert!(tx.send(Reply::Document(Some(Preview::new(LayoutDocument::automatic())))).is_ok());
            assert!(picker.sync_device_roster(1, Some(replacement.clone())));
            picker.poll();
            assert!(picker.view == View::Browse);
            assert!(picker.document.is_none() && picker.selection.preview.is_none() && picker.pending.is_none());
            assert_eq!(picker.summary_set, 0);
            assert!(tx.send(Reply::Checked(true)).is_err());
        }
        let mut cached = Picker { view: View::CachedCommunity, pads: Some(1),
            input_roster: Some(Some(old)), document: Some(Preview::new(LayoutDocument::automatic())),
            summary_set: 2, ..Default::default() };
        assert!(cached.sync_device_roster(1, Some(replacement)));
        assert!(cached.view == View::Templates && cached.choose_tab == 3 && cached.catalog_refresh_pending);
        assert!(cached.document.is_none() && cached.summary_set == 0);
    }

    #[test]
    fn m56t_filter_return_accepts_only_the_next_paint_of_the_same_projection() {
        let device: super::super::CommunityDevice =
            ("fixture".into(), "SDL3", 0x045e, 0x0b12, Some(0), Some(7));
        let make = || FilterProjection {
            visit: Visit { owner: 1, game: 9, opened: 2 },
            login: (3, 4),
            device: Some(device.clone()),
            query: client::CommunityQuery::new("Twin", client::CommunitySort::Recent),
            tab: 3,
            epoch: 10,
            revision: 11,
            show_all: true,
            viewport: egui::ViewportId::ROOT,
            frame: 101,
        };
        let ticket = FilterReturn { projection: make(), row: None, scroll: 96.0 };
        assert!(ticket.current(&make(), true));
        assert!(!ticket.current(&make(), false));
        let other = [
            FilterProjection { query: client::CommunityQuery::new("Twin", client::CommunitySort::Votes), ..make() },
            FilterProjection { query: client::CommunityQuery::new("Other", client::CommunitySort::Recent), ..make() },
            FilterProjection { revision: 13, frame: 103, ..make() }, // filter goes away and back
            FilterProjection { revision: 13, ..make() },
            FilterProjection { show_all: false, ..make() },
            FilterProjection { tab: 0, ..make() },
            FilterProjection { tab: 1, ..make() },
            FilterProjection { epoch: 12, ..make() },
            FilterProjection { login: (3, 5), ..make() },
            FilterProjection { visit: Visit { opened: 3, ..make().visit }, ..make() },
            FilterProjection { viewport: egui::ViewportId(egui::Id::unique("other")), ..make() },
            FilterProjection { frame: 100, ..make() },
            FilterProjection { frame: 102, ..make() },
            FilterProjection { device: None, ..make() },
        ];
        for (case, projection) in other.into_iter().enumerate() {
            assert!(!ticket.current(&projection, true), "stale chooser projection {case}");
        }
        assert_eq!(ticket.position(true), 0.0, "matching frame alone cannot restore an empty row");
    }

    #[test]
    fn m56t_filter_return_reveals_the_reordered_twin_only_if_it_is_still_visible() {
        let scope = NativeCommunityScope { owner: 1, app: 9, login: 3, ui_login: 4, visit: 2 };
        let query = client::CommunityQuery::new("Twin", client::CommunitySort::Recent);
        let device: super::super::CommunityDevice =
            ("fixture".into(), "SDL3", 0x045e, 0x0b12, Some(0), Some(7));
        let token = Arc::new(());
        let row = client::CommunityLayout {
            id: 42, author: 20, title: "Twin".into(), description: "local fixture".into(),
            controller_type: "controller_xboxone".into(), votes_up: 1, votes_down: 2, sessions: 3,
            content_handle: Some(55), updated_at: Some(70),
        };
        let neighbor = client::CommunityLayout {
            id: 43, author: 21, content_handle: Some(56), ..row.clone()
        };
        let opener = RemoteOpener {
            row: row.clone(), scope, query: query.clone(), device: device.clone(),
            live_visit: Arc::downgrade(&token), show_all: false, scroll: 0.0,
        };
        let projection = FilterProjection {
            visit: Visit { owner: scope.owner, game: scope.app, opened: scope.visit },
            login: (scope.login, scope.ui_login), device: Some(device.clone()), query, tab: 3,
            epoch: 10, revision: 11, show_all: false, viewport: egui::ViewportId::ROOT, frame: 101,
        };
        let ticket = FilterReturn { projection, row: Some(FilterRow::Remote(opener)), scroll: 117.0 };
        let reveal = |page: &NativeCommunityPage| {
            let Some(FilterRow::Remote(saved)) = ticket.row.as_ref() else { panic!("remote ticket") };
            // Same checks as the chooser's FilterRow::Remote return, but feed an
            // offline page and an independently constructed current projection.
            let current_projection = FilterProjection {
                device: Some(device.clone()), query: client::CommunityQuery::new("Twin", client::CommunitySort::Recent),
                ..ticket.projection
            };
            let allowed = ticket.current(&current_projection, true)
                && compatible_visible(current_projection.show_all, Some(&device), &saved.row.controller_type)
                && saved.exact(Some(page));
            let retained = allowed.then_some(ticket.row.as_ref().unwrap());
            let found = page.rows.iter().position(|candidate|
                super::super::community_restore_painted_row(false, None, retained, page, candidate));
            (found, ticket.position(allowed))
        };
        let page = |rows, status, retry_first| NativeCommunityPage { rows: Arc::new(rows), status, more: false, retry_first };
        assert_eq!(reveal(&page(vec![row.clone(), neighbor.clone()], Status::Ready, true)), (Some(0), 117.0));
        let moved = client::CommunityLayout { votes_up: 9, ..row.clone() };
        assert_eq!(reveal(&page(vec![neighbor.clone(), moved.clone()], Status::Ready, true)), (Some(1), 117.0));
        assert_eq!(reveal(&page(vec![neighbor.clone(), moved.clone()], Status::Loading, true)), (None, 0.0));
        assert_eq!(reveal(&page(vec![neighbor.clone(), moved.clone()], Status::Failed, true)), (None, 0.0));
        assert_eq!(reveal(&page(vec![neighbor.clone(), moved, row.clone()], Status::Ready, true)), (None, 0.0));
        assert_eq!(reveal(&page(vec![neighbor.clone()], Status::Ready, true)), (None, 0.0));
        assert_eq!(reveal(&page(vec![neighbor, client::CommunityLayout {
            controller_type: "controller_ps5".into(), ..row
        }], Status::Ready, true)), (None, 0.0));
        assert_eq!(reveal(&page(vec![], Status::Ready, true)), (None, 0.0));
    }
}
