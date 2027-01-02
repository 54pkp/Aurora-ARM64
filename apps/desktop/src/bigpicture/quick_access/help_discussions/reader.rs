//! Native, read-only QAM group reader. This surface owns only ephemeral
//! presentation and typed intents. It never calls a client, opens a URL,
//! uses a clipboard, captures content, posts, or persists an author/body.
use super::Visit;
use super::super::{DrawerRows, SectionState, Gap12, qam, qam_full_text_layout, paint};
use client::hub::big_picture_topics::{Language, TopicId, Read, Page, Failure};
use egui::{Color32, Id, Rect, pos2, vec2};
use i18n::t;
use ui::widgets as w;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::bigpicture::quick_access) struct Scope {
    pub visit: Visit,
    pub language: Language,
    /// Current independently-authorized read generation; never invent from
    /// the view. Ready is a presentation status, not a transport capability.
    pub authorization_epoch: u64,
}
impl Scope {
    fn visible(self) -> bool {
        self.visit.drawer != 0 && self.visit.visit != 0 && self.visit.page != 0
    }
    fn eligible(self) -> bool {
        self.visible() && self.visit.online && self.visit.transport != 0 && self.authorization_epoch != 0
            && self.visit.owner.is_some_and(|(owner, login)| owner != 0 && login != 0)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::bigpicture::quick_access) enum Access { Ready, Checking, Offline, SignIn, Restricted, Unavailable }

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::bigpicture::quick_access) struct Ticket {
    scope: Scope,
    attempt: u64,
    read: Read,
}
impl Ticket {
    pub fn scope(self) -> Scope { self.scope }
    pub fn attempt(self) -> u64 { self.attempt }
    pub fn read(self) -> Read { self.read }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::bigpicture::quick_access) enum Problem { Parsed(Failure), Denied, Offline, Rejected, TimedOut }
impl Problem {
    fn retryable(self) -> bool {
        !matches!(self, Self::Denied | Self::Offline | Self::Parsed(Failure::LoginRequired | Failure::Blocked | Failure::WrongDestination | Failure::Redirected))
    }
    fn revoke(self) -> bool { !self.retryable() }
    fn label(self) -> &'static str {
        match self {
            Self::Denied | Self::Parsed(Failure::Blocked) => t!("Discussion access restricted"),
            Self::Offline => t!("You're offline"),
            Self::Parsed(Failure::LoginRequired) => t!("Sign in"),
            Self::Parsed(Failure::LimitExceeded) => t!("Discussion page exceeds the supported limit"),
            Self::Parsed(Failure::WrongBoard | Failure::WrongTopic | Failure::WrongPage | Failure::WrongDestination | Failure::Redirected | Failure::InvalidMarkup) =>
                t!("Could not verify the discussion page"),
            Self::Parsed(Failure::Unavailable) | Self::Rejected => t!("Discussion unavailable"),
            Self::TimedOut => t!("Discussion request timed out"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::bigpicture::quick_access) struct Position {
    pub focus: Id,
    pub scroll: f32,
    /// Keep the exact returned scroll position until a new focus move.
    pub manual: bool,
}
impl Position {
    fn new(focus: Id, scroll: f32, manual: bool) -> Self {
        Self { focus, scroll: if scroll.is_finite() { scroll.max(0.0) } else { 0.0 }, manual }
    }
    /// Call after the old pass's focus.end, never from inside the renderer.
    /// Preserve the retired pointer drain instead of replacing its state.
    pub fn apply(self, state: &mut SectionState) {
        state.scroll.cancel_drawer_gesture();
        state.scroll.pos = self.scroll;
        state.scroll.target = self.scroll;
        state.focus.current = Some(self.focus);
        state.focus.by_pointer = false;
        state.focus.take_press();
        state.focus.retire_drawer_pointer_for_repaint();
        state.steam_manual_row = self.manual.then_some(self.focus);
    }
}

pub(in crate::bigpicture::quick_access) enum Intent {
    /// A candidate, not a read grant; owner must explicitly validate and submit.
    Read { ticket: Ticket, landing: Position },
    /// Pure local navigation, e.g. B from thread to the remembered list.
    Restore(Position),
    /// Reveal a freshly validated current row without dropping the page.
    Reveal(Position),
    /// B from list returns to the original Help/Report entry, no network.
    Exit(Position),
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture::quick_access) struct FrameInput {
    pub scope: Scope,
    pub access: Access,
    pub foreground: bool,
    /// Real host input neutral: no held confirm/back or competing owner input.
    /// Combined with actual current pointer and native full geometry below.
    pub neutral: bool,
    /// Host's current, scoped B edge; priority over all pointer/A actions.
    pub back: bool,
    pub scroll: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum Action { Load, Retry, RecoverFirstPage, Topic(TopicId), Page(Read), Fold(usize), Back, ThreadEndBack }
impl Action {
    fn is_back(self) -> bool {
        matches!(self, Self::Back | Self::ThreadEndBack)
    }
}
#[derive(Clone, Copy, PartialEq)]
struct Painted { action: Action, rect: Rect }

#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout { width: f32, height: f32, scale: f32, pixels: f32 }
impl Layout {
    fn current(rows: &DrawerRows<'_>) -> Option<Self> {
        let clip = rows.clip.intersect(rows.ui.clip_rect());
        let sample = Self { width: rows.span.span(), height: clip.height(),
            scale: rows.s, pixels: rows.ui.ctx().pixels_per_point() };
        [sample.width, sample.height, sample.scale, sample.pixels]
            .into_iter().all(|x| x.is_finite() && x > 0.0).then_some(sample)
    }
}

#[derive(Default)]
struct Presented {
    last: Option<u64>,
    revision: u64,
    focus: Option<Action>,
    armed: Vec<Painted>,
}
impl Presented {
    fn retire(&mut self) { *self = Self::default(); }
    fn accept(&mut self, frame: u64, revision: u64, visible: bool, neutral: bool,
        current: &[Painted], activated: Option<Action>, focus: Option<Action>, pointer:bool) -> Option<Action> {
        if !visible {
            self.retire();
            return None;
        }
        if self.revision == revision && self.last == Some(frame) { return None; }
        if self.revision != revision || self.last.and_then(|last| last.checked_add(1)) != Some(frame) {
            self.armed.clear();
        }
        self.revision = revision;
        self.last = Some(frame);
        let stable_focus=self.focus==focus;
        self.focus=focus;
        // Scroll/reflow/clip changes invalidate the exact old presented row.
        self.armed.retain(|old| current.contains(old));
        if neutral {
            self.armed = if activated.is_none(){current.to_vec()}else{Vec::new()};
            return None;
        }
        if !pointer&&!stable_focus {self.armed.clear();}
        let hit=activated.filter(|key|self.armed.iter().any(|old|old.action==*key)
            && (pointer||(stable_focus&&focus==Some(*key))));
        // Even a wrong/stale hit must not leave the preceding neutral proof
        // for a subsequently focused different row.
        if activated.is_some() {self.armed.clear();}
        hit
    }
}

enum Status { Idle, Waiting(Ticket), Ready(Read), Failed(Problem) }
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bookmark {
    read: Read,
    topic: TopicId,
    ordinal: usize,
    scroll: f32,
    layout: Option<Layout>,
}

// A same-thread navigation hint, bounded by Read's page ceiling. No
// borrowed post, fold ordinal, input witness, or permission is carried.
#[derive(Clone, Copy)]
struct ThreadBookmark {
    read: Read,
    next: Read,
    scroll: f32,
    layout: Option<Layout>,
}

/// One in-memory navigation hint only. No borrowed page, title/body,
/// gesture, focus ID, or transport authorization crosses a drawer close.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct History {
    read: Read,
    bookmark: Option<Bookmark>,
}
pub(in crate::bigpicture::quick_access) struct View {
    scope: Option<Scope>,
    access: Access,
    opener: Option<Position>,
    read: Option<Read>,
    status: Status,
    bookmark: Option<Bookmark>,
    thread_departures: Vec<ThreadBookmark>,
    thread_return: bool,
    returning: Option<Bookmark>,
    // A verified list page can have no row bookmark (Back or a removed topic).
    // Keep its inert reload hint only until this return is settled or refuted.
    pending_list_history: Option<Read>,
    // Monotonic across visits for ABA retirement. No persisted state.
    attempt: u64,
    revision: u64,
    // Monotonic source for unique revisions even after a prior list is restored.
    ordinal: u64,
    gate: Presented,
    layout: Option<Layout>,
    // A returning receipt can arrive in a resized pass before the host
    // applies its new focus. Reveal that exact ID on the following paint.
    restored: Option<(Id, Layout)>,
    // One exact, validated later-page receipt awaiting real row geometry.
    reply_landing: Option<Read>,
    // One bit per measured post (OP + at most 15 replies), relative to
    // the receipt's defaults. Never retain body text or reuse an ordinal
    // across a read/retry/accepted content generation or authorization.
    fold_overrides: u16,
    history: Option<History>,
}
impl Default for View {
    fn default() -> Self {
        Self { scope: None, access: Access::Unavailable, opener: None, read: None,
            status: Status::Idle, bookmark: None, thread_departures: Vec::new(), thread_return: false,
            returning: None, pending_list_history: None, attempt: 0, revision: 0, ordinal: 0,
            gate: Presented::default(), layout: None, restored: None, reply_landing: None,
            fold_overrides: 0, history: None }
    }
}

impl View {
    fn bump(&mut self) -> bool {
        self.gate.retire();
        self.restored = None;
        self.reply_landing = None;
        self.fold_overrides = 0;
        self.history = None;
        let Some(value) = self.ordinal.checked_add(1) else { self.close(); return false; };
        self.ordinal = value;
        self.revision = value;
        true
    }
    pub fn close(&mut self) {
        self.scope = None; self.opener = None; self.read = None;
        self.status = Status::Idle; self.bookmark = None; self.returning = None; self.access = Access::Unavailable;
        self.clear_thread_history();
        self.pending_list_history = None;
        self.gate.retire();
        self.layout = None;
        self.restored = None;
        self.reply_landing = None;
        self.fold_overrides = 0;
        self.history = None;
    }

    /// Observe current route and access generation before rendering, even
    /// when owner closes or switches. Never queues a read by opening.
    #[cfg(test)]
    pub fn observe(&mut self, scope: Option<Scope>, access: Access, opener: Position) -> Option<Position> {
        self.observe_from(scope, access, opener, None)
    }

    pub(super) fn observe_from(&mut self, scope: Option<Scope>, access: Access, opener: Position,
        topic: Option<TopicId>) -> Option<Position> {
        let Some(scope) = scope.filter(|s| s.visible()) else { self.close(); return None; };
        let access = if access == Access::Ready && !scope.eligible() { Access::Unavailable } else { access };
        if self.scope == Some(scope) && self.access == access { return None; }
        let old_opener = if self.scope == Some(scope) { self.opener } else { None };
        self.close();
        self.scope = Some(scope); self.access = access; self.opener = Some(old_opener.unwrap_or(opener));
        self.read = if let Some(topic) = topic {
            Read::thread(topic, 1, scope.language)
        } else {
            Some(Read::root(scope.language))
        };
        if !self.bump() { return None; }
        Some(self.home_position())
    }

    pub(super) fn history(&self) -> Option<History> {
        self.history
    }

    fn history_for_pending_read(&self) -> Option<History> {
        if let Some(bookmark) = self.bookmark {
            Some(History { read: bookmark.read, bookmark: Some(bookmark) })
        } else {
            let read = self.pending_list_history?;
            Some(History { read, bookmark: self.returning.filter(|bookmark| bookmark.read == read) })
        }
    }

    /// Reopening stages only the exact list page. The new visit still
    /// needs its own ready gate and a fresh, explicit Load action.
    pub(super) fn restore_history(&mut self, history: History) -> Option<Position> {
        let scope = self.scope?;
        if self.access != Access::Ready || !scope.eligible()
            || !matches!(self.status, Status::Idle) || self.read != Some(Read::root(scope.language))
            || history.read.topic().is_some() || history.read.language() != scope.language
        {
            return None;
        }
        self.read = Some(history.read);
        self.pending_list_history = Some(history.read);
        self.returning = history.bookmark.filter(|b| b.read == history.read);
        self.bump().then(|| Position::new(self.action_id(Action::Load), 0.0, false))
    }

    fn clear_thread_history(&mut self) {
        self.thread_departures.clear();
        self.thread_return = false;
    }

    fn action_id(&self, key: Action) -> Id {
        let visit = self.scope.map(|s| (s.visit.drawer,s.visit.visit,s.visit.page,s.visit.viewport,s.authorization_epoch));
        Id::unique(("qam-group-reader-action", visit, self.revision, key))
    }
    fn post_id(&self, ordinal: usize) -> Id {
        let visit = self.scope.map(|s| (s.visit.drawer,s.visit.visit,s.visit.page,s.visit.viewport,s.authorization_epoch));
        Id::unique(("qam-group-reader-post", visit, self.revision, ordinal))
    }
    fn post_collapsed(&self, read: Read, ordinal: usize) -> bool {
        let default = ordinal == 0 && read.page() > 1;
        default ^ (post_bit(ordinal).is_some_and(|bit| self.fold_overrides & bit != 0))
    }
    fn home_position(&self) -> Position { Position::new(self.action_id(Action::Back), 0.0, false) }
    fn failure_position(&self, problem: Problem) -> Position {
        if problem.retryable() {
            Position::new(self.action_id(Action::Retry), 0.0, false)
        } else {
            self.home_position()
        }
    }
    // An explicit escape from a stale later page, never a chained request.
    fn recovery_target(&self) -> Option<Read> {
        let read = self.read?;
        if !matches!(self.status, Status::Failed(problem) if problem.retryable()) || read.page() <= 1 {
            return None;
        }
        match read.topic() {
            Some(topic) => Read::thread(topic, 1, read.language()),
            None => Some(Read::root(read.language())),
        }
    }
    pub(super) fn focus(&self) -> Id { self.home_position().focus }
    pub(super) fn discard_page(&mut self, problem: Problem) -> Option<Position> {
        if !matches!(self.status, Status::Ready(_)) { return None; }
        // A transient failure invalidates all borrowed content, not the
        // same-authority typed navigation anchor. A revoked authorization
        // must still retire both anchors immediately.
        if problem.revoke() {
            self.clear_thread_history();
            self.bookmark = None;
            self.returning = None;
            self.pending_list_history = None;
        }
        self.status = Status::Failed(problem);
        self.bump().then(|| self.failure_position(problem))
    }

    fn begin(&mut self, read: Read) -> Option<Intent> {
        let scope = self.scope?;
        if self.access != Access::Ready || !scope.eligible() || scope.language != read.language() { return None; }
        self.attempt = self.attempt.checked_add(1)?;
        if !self.bump() { return None; }
        let ticket = Ticket { scope, attempt: self.attempt, read };
        self.read = Some(read);
        self.status = Status::Waiting(ticket);
        Some(Intent::Read { ticket, landing: self.home_position() })
    }

    /// Host observes current scope/access before delivering any receipt.
    /// Receipt is consumed only for this exact outstanding read, attempt,
    /// visit, owner/login, transport, language and authority generation.
    /// Returns a local landing for the host after focus.end; no chained read.
    pub fn complete(&mut self, ticket: Ticket, result: Result<&Page, Problem>) -> Option<Position> {
        if self.scope != Some(ticket.scope) || self.access != Access::Ready
            || !ticket.scope.eligible() || !matches!(&self.status, Status::Waiting(expected) if *expected == ticket) {
            return None;
        }
        let result = result.and_then(|p| if valid_page(ticket.read, p) { Ok(p) } else { Err(Problem::Parsed(Failure::WrongPage)) });
        if ticket.read.topic().is_none()
            && (result.is_ok() || matches!(result, Err(Problem::Parsed(Failure::WrongPage))))
        {
            // Same-page Retry is still explicit and can restore the exact
            // topic if fresh evidence validates it. Reopen cannot offer a
            // page the current response already rejected as history.
            self.pending_list_history = None;
        }
        self.status = match result {
            Ok(_) => Status::Ready(ticket.read),
            Err(e) => {
                if e.revoke() {
                    self.clear_thread_history();
                    self.bookmark = None;
                    self.returning = None;
                    self.pending_list_history = None;
                }
                Status::Failed(e)
            }
        };
        if !self.bump() { return None; }
        if let Ok(Page::Topics(page)) = result && let Some(bookmark) = self.returning.take()
            && bookmark.read == page.read {
            // A refreshed page may move the same topic, but an old ordinal
            // is never identity. Removal/empty return to Back without
            // focusing another topic under a stale activation edge.
            if let Some(index) = page.rows.iter().position(|row| row.id == bookmark.topic) {
                let manual = index == bookmark.ordinal && bookmark.layout == self.layout;
                let focus = self.action_id(Action::Topic(bookmark.topic));
                self.restored = bookmark.layout.filter(|_| manual).map(|layout| (focus, layout));
                return Some(Position::new(focus, bookmark.scroll, manual));
            }
        }
        if let Ok(Page::Thread(page)) = result {
            if std::mem::take(&mut self.thread_return) {
                // Only the freshly verified page can establish that the
                // exact Next action still exists. Never target a removed row.
                let bookmark = self.thread_departures.iter().copied()
                    .find(|bookmark| bookmark.read == page.read && Some(bookmark.next) == page.next);
                self.thread_departures.retain(|bookmark| bookmark.read.page() < page.read.page());
                if let Some(bookmark) = bookmark {
                    let manual = bookmark.layout == self.layout;
                    let focus = self.action_id(Action::Page(bookmark.next));
                    self.restored = bookmark.layout.filter(|_| manual).map(|layout| (focus, layout));
                    return Some(Position::new(focus, bookmark.scroll, manual));
                }
            }
            if page.read.page() > 1 && !page.replies.is_empty() {
                self.reply_landing = Some(page.read);
            }
        }
        Some(match self.status {
            Status::Failed(problem) => self.failure_position(problem),
            _ => self.home_position(),
        })
    }

    pub(super) fn back(&mut self) -> Option<Intent> {
        self.clear_thread_history();
        if self.read.is_some_and(|r| r.topic().is_some()) && let Some(bookmark) = self.bookmark.take() {
            self.read = Some(bookmark.read);
            self.status = Status::Idle;
            self.returning = Some(bookmark);
            self.pending_list_history = Some(bookmark.read);
            if !self.bump() { return None; }
            self.history = self.history_for_pending_read();
            // Lane.admit invalidates every earlier read. B does not submit
            // another one: the explicit Open discussions row is required.
            return Some(Intent::Restore(Position::new(self.action_id(Action::Load), 0.0, false)));
        }
        let origin = self.opener?;
        self.close();
        Some(Intent::Exit(origin))
    }

    fn accept(&mut self, key: Action, scroll: f32, page: Option<&Page>) -> Option<Intent> {
        if key.is_back() { return self.back(); }
        if self.access != Access::Ready || !self.scope.is_some_and(Scope::eligible) { return None; }
        let current = self.read?;
        match key {
            Action::Load if matches!(&self.status, Status::Idle) => self.begin(current),
            Action::Retry if matches!(&self.status, Status::Failed(p) if p.retryable())
                || (matches!(self.status, Status::Ready(read) if read == current)
                    && verified_empty_list(current, page)) =>
            {
                // A verified empty first list is not a failed or automatic
                // search. The user may explicitly reload that same fixed
                // read-only destination without exiting/reopening Help.
                self.begin(current)
            }
            Action::RecoverFirstPage => {
                let target = self.recovery_target()?;
                let intent = self.begin(target)?;
                self.clear_thread_history();
                // A stale list-page bookmark cannot land on page one. A
                // thread recovery, however, keeps its independent list origin.
                if target.topic().is_none() {
                    self.returning = None;
                    self.pending_list_history = None;
                }
                Some(intent)
            }
            Action::Topic(id) => {
                if !matches!(self.status, Status::Ready(read) if read == current) { return None; }
                let Some(Page::Topics(page)) = page.filter(|p| valid_page(current, p)) else { return None; };
                let ordinal = page.rows.iter().position(|row| row.id == id)?;
                let next = Read::thread(id, 1, current.language())?;
                let bookmark = Bookmark { read: page.read, topic: id, ordinal,
                    scroll: if scroll.is_finite() { scroll.max(0.0) } else { 0.0 }, layout: self.layout };
                let intent = self.begin(next)?;
                self.clear_thread_history();
                self.bookmark = Some(bookmark);
                // Preserve the same admitted list hint if the drawer closes
                // immediately after this genuine topic activation.
                self.history = Some(History { read: bookmark.read, bookmark: Some(bookmark) });
                Some(intent)
            }
            Action::Fold(ordinal) => {
                if !matches!(self.status, Status::Ready(read) if read == current) { return None; }
                let Some(Page::Thread(thread)) = page.filter(|p| valid_page(current, p)) else { return None; };
                if ordinal > thread.replies.len() { return None; }
                // Draw only admits Fold for a current, measured and fully
                // painted action. Keep its ID and offset; the control is
                // placed before the body, so hiding body anchors cannot move it.
                self.fold_overrides ^= post_bit(ordinal)?;
                Some(Intent::Reveal(Position::new(self.action_id(key), scroll, true)))
            }
            Action::Page(target) => {
                if !matches!(self.status, Status::Ready(read) if read == current) { return None; }
                let (next, prev) = match page.filter(|p| valid_page(current, p)) {
                    Some(Page::Topics(page)) => (page.next, previous(page.read)),
                    Some(Page::Thread(page)) => (page.next, previous(page.read)),
                    _ => return None,
                };
                if Some(target) != next && Some(target) != prev { return None; }
                let intent = self.begin(target)?;
                if current.topic().is_some() {
                    self.thread_return = Some(target) == prev;
                    if Some(target) == next {
                        self.thread_departures.retain(|bookmark| bookmark.read.page() < current.page());
                        self.thread_departures.push(ThreadBookmark {
                            read: current, next: target, layout: self.layout,
                            scroll: if scroll.is_finite() { scroll.max(0.0) } else { 0.0 },
                        });
                    }
                }
                Some(intent)
            }
            _ => None,
        }
    }

    /// Host uses its existing transparent DrawerRows scroll body and passes
    /// the actual current scope/neutral/B witness. No navigation on paint.
    pub fn draw(&mut self, rows: &mut DrawerRows<'_>, style: Option<Gap12>, input: FrameInput, page: Option<&Page>) -> Option<Intent> {
        self.history = None;
        let access = if input.access == Access::Ready && !input.scope.eligible() { Access::Unavailable } else { input.access };
        if self.scope != Some(input.scope) || self.access != access {
            // Never even paint the previous visit on a different surface.
            self.close();
            return None;
        }
        let ctx = rows.ui.ctx();
        let active = rows.active && input.foreground && ctx.viewport_id() == input.scope.visit.viewport
            && rows.ui.is_enabled() && rows.ui.is_visible() && !rows.ui.is_sizing_pass()
            && !ctx.will_discard() && ctx.current_pass_index() == 0
            && rows.ui.input(|i| i.raw.focused && i.viewport().focused != Some(false)
                && i.viewport().minimized != Some(true));
        if !input.foreground || ctx.viewport_id() != input.scope.visit.viewport {
            self.gate.retire();
            return None;
        }
        if active && input.back { self.gate.retire(); return self.back(); }
        let frame = ctx.cumulative_frame_nr();
        let neutral = input.neutral && rows.ui.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released());
        let layout = Layout::current(rows);
        let reflow = active && self.layout.is_some() && self.layout != layout;
        let reflow_focus = rows.focus.current;
        if active {
            self.layout = layout;
        }
        let return_reflow = active && self.restored.is_some_and(|(focus, before)|
            reflow_focus == Some(focus) && layout != Some(before));
        if reflow || return_reflow {
            self.gate.retire();
            rows.focus.take_press();
            rows.focus.retire_drawer_pointer_for_repaint();
        }
        let before = rows.active;
        rows.active = active && !reflow && !return_reflow;
        // Full page validation happened at its exact receipt; each paint
        // merely checks the live borrowed target, with no per-frame cloning.
        let page = page.filter(|p| match p {
            Page::Topics(page) => self.read == Some(page.read),
            Page::Thread(page) => self.read == Some(page.read),
        });
        let (painted, activated, first_reply) = draw_body(self, rows, style, page);
        rows.active = before;
        if active
            && let Some((read, id, rect)) = first_reply
            && self.reply_landing == Some(read)
            && rows.focus.exists(id)
        {
            // Works from the real layout even if the long OP currently puts
            // this row outside the viewport. The host applies after focus.end.
            let clip = rows.clip.intersect(rows.ui.clip_rect());
            if clip.is_finite() && clip.is_positive() && rect.height() <= clip.height() {
                self.reply_landing = None;
                let margin = (12.0 * rows.s).min(clip.height() - rect.height());
                let scroll = if clip.contains_rect(rect) {
                    input.scroll
                } else {
                    input.scroll + rect.top() - clip.top() - margin
                };
                return Some(Intent::Reveal(Position::new(id, scroll, false)));
            }
        }
        if active && self.restored.is_some_and(|(focus, _)| reflow_focus == Some(focus)) {
            self.restored = None;
            if let Some(id) = reflow_focus
                && !painted.iter().any(|row| self.action_id(row.action) == id)
            {
                // Even at the same ordinal and scale, reflow of earlier
                // titles can move the exact row away from its old offset.
                self.gate.retire();
                rows.focus.take_press();
                rows.focus.retire_drawer_pointer_for_repaint();
                return Some(Intent::Reveal(if rows.focus.exists(id) {
                    Position::new(id, input.scroll, false)
                } else {
                    self.home_position()
                }));
            }
        }
        if reflow || return_reflow {
            // Only restore geometry for the same still registered item.
            // An input edge from the old layout never opens the new list row.
            if let Some(id) = reflow_focus && rows.focus.exists(id) {
                rows.focus.redirect_direction(id);
            }
            return None;
        }
        let focus=painted.iter().find(|row|rows.focus.current==Some(self.action_id(row.action)))
            .map(|row|row.action);
        if active && self.access == Access::Ready && !reflow && !return_reflow {
            self.history = match (&self.status, page) {
                (Status::Ready(_), Some(Page::Topics(page))) => {
                    let bookmark = if let Some(Action::Topic(topic)) = focus {
                        page.rows.iter().position(|row| row.id == topic).map(|ordinal| Bookmark {
                            read: page.read, topic, ordinal,
                            scroll: if input.scroll.is_finite() { input.scroll.max(0.0) } else { 0.0 },
                            layout: self.layout,
                        })
                    } else { None };
                    Some(History { read: page.read, bookmark })
                }
                _ => self.history_for_pending_read(),
            };
        }
        let (pointer,released)=rows.ui.input(|i|(i.pointer.any_down()||i.pointer.any_pressed()
            ||i.pointer.any_released(),i.pointer.any_released()));
        let admit=active&&rows.focus.last_dir.is_none()&&!(released&&activated.is_none());
        let key = self.gate.accept(frame,self.revision,admit,neutral,&painted,activated,focus,pointer)?;
        self.accept(key,input.scroll,page)
    }
}

fn post_bit(ordinal: usize) -> Option<u16> {
    1_u16.checked_shl(u32::try_from(ordinal).ok()?)
}

fn previous(read: Read) -> Option<Read> {
    let p = read.page().checked_sub(1)?;
    match read.topic() {
        Some(id) => Read::thread(id,p,read.language()),
        None => Read::list(p,read.language()),
    }
}
fn next_read(read: Read) -> Option<Read> {
    let p = read.page().checked_add(1)?;
    match read.topic() {
        Some(id) => Read::thread(id,p,read.language()),
        None => Read::list(p,read.language()),
    }
}
fn verified_empty_list(read: Read, page: Option<&Page>) -> bool {
    matches!(page, Some(p @ Page::Topics(list)) if read.topic().is_none()
        && list.total == 0 && list.rows.is_empty() && valid_page(read, p))
}

fn valid_page(read: Read, page: &Page) -> bool {
    let (actual,total,len,next,more) = match page {
        Page::Topics(p) if read.topic().is_none() => {
            let unique = p.rows.iter().map(|r|r.id).collect::<std::collections::HashSet<_>>();
            if unique.len()!=p.rows.len() { return false; }
            (p.read,p.total,p.rows.len(),p.next,p.has_more)
        }
        Page::Thread(p) if read.topic().is_some() => (p.read,p.total_replies,p.replies.len(),p.next,p.has_more),
        _ => return false,
    };
    if actual != read || total > 1_000_000 { return false; }
    let offset=(read.page()-1)*15;
    if total == 0 { return offset==0 && len==0 && !more && next.is_none(); }
    if offset>=total { return false; }
    let expected=(total-offset).min(15);
    let has_more=offset+expected<total;
    len==expected as usize && more==has_more && next==(if has_more {next_read(read)} else {None})
}

// Native measured rows, using the same focused card and pointer witness as
// the rest of QAM Help. User-written content is inert galley text, never
// passed into hyperlink/preview/QA-control metadata or a click label.
fn reveal_budget(rows: &DrawerRows<'_>) -> f32 {
    rows.clip.intersect(rows.ui.clip_rect()).height() * 0.7
}

fn reading_anchor(rows: &mut DrawerRows<'_>, id: Id, rect: Rect) -> bool {
    // Confirm on this static row must not be treated as a clipped action
    // (which would ask Focus to reveal it again after a manual scroll).
    if rows.focus.current == Some(id) {
        rows.focus.take_press();
    }
    rows.focus.item(rows.ui, id, rect, Rect::NOTHING, rows.place).focused
}

fn reveal_text(rows: &mut DrawerRows<'_>, id: Id, galley: &egui::Galley, origin_y: f32) {
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    for (start, top, bottom) in qam::help::text_reveal_pages(galley, reveal_budget(rows)) {
        let rect = Rect::from_min_max(
            pos2(rows.span.min, origin_y + top),
            pos2(rows.span.max, origin_y + bottom),
        );
        if reading_anchor(rows, id.with(start), rect) && clip.intersects(rect) {
            rows.focus.ring_around_clipped(rect, 2.0 * rows.s, clip);
        }
    }
}

fn paragraph(rows: &mut DrawerRows<'_>, text: &str, title: bool) {
    reading_paragraph(rows, text, title, None);
}

fn reading_paragraph(rows: &mut DrawerRows<'_>, text: &str, title: bool, anchor: Option<Id>) {
    let width = rows.span.span();
    if !width.is_finite() || width <= 0.0 || !rows.s.is_finite() || rows.s <= 0.0 { return; }
    let pad = (8.0*rows.s).min(width*0.15);
    let font = if title { w::font_semibold(19.0*rows.s) } else { w::font(16.0*rows.s) };
    let color = if title { rows.theme.text } else { rows.theme.text_dim };
    let p = rows.ui.painter().clone();
    let galley = qam_full_text_layout(&p,text,font,color,(width-2.0*pad).max(1.0));
    paint_paragraph(rows, pad, galley, color, anchor);
}

fn paint_paragraph(rows: &mut DrawerRows<'_>, pad: f32, galley: std::sync::Arc<egui::Galley>,
    color: Color32, anchor: Option<Id>,
) {
    let rect = Rect::from_min_size(pos2(rows.span.min,rows.y),vec2(rows.span.span(),galley.size().y+2.0*pad));
    let origin = rect.min + vec2(pad,pad) - galley.rect.min.to_vec2();
    if let Some(id) = anchor && galley.size().y > reveal_budget(rows) {
        reveal_text(rows, id, &galley, origin.y);
    }
    let clipped=rows.clip.intersect(rows.ui.clip_rect()).intersect(rect);
    if clipped.is_positive() {
        rows.ui.painter().with_clip_rect(clipped).galley(origin,galley,color);
    }
    rows.y=rect.bottom()+4.0*rows.s;
}

fn post_body(view: &View, rows: &mut DrawerRows<'_>, read: Read, ordinal: usize, text: &str,
    button: &mut impl FnMut(&mut DrawerRows<'_>, Action, &str, bool),
) {
    const PREVIEW_ROWS: usize = 3;
    let width = rows.span.span();
    if !width.is_finite() || width <= 0.0 || !rows.s.is_finite() || rows.s <= 0.0 { return; }
    let pad = (8.0 * rows.s).min(width * 0.15);
    let room = (width - 2.0 * pad).max(1.0);
    let font = w::font(16.0 * rows.s);
    let color = rows.theme.text_dim;
    let p = rows.ui.painter().clone();
    let full = qam_full_text_layout(&p, text, font.clone(), color, room);
    let budget = reveal_budget(rows);
    let foldable = post_bit(ordinal).is_some() && budget.is_finite() && budget > 0.0
        && full.size().y > budget && full.rows.len() > PREVIEW_ROWS;
    let anchor = view.post_id(ordinal).with("body");
    let collapsed = foldable && view.post_collapsed(read, ordinal);
    if foldable {
        let label = if collapsed { t!("Show more") } else { t!("Show less") };
        button(rows, Action::Fold(ordinal), label, true);
    }
    if collapsed {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, room);
        job.wrap.break_anywhere = true;
        job.wrap.max_rows = PREVIEW_ROWS;
        job.wrap.overflow_character = Some('\u{2026}');
        paint_paragraph(rows, pad, p.layout_job(job), color, None);
    } else {
        paint_paragraph(rows, pad, full, color, Some(anchor));
    }
}

fn topic_card(rows: &mut DrawerRows<'_>, id: Id, topic: &client::hub::big_picture_topics::TopicRow) {
    let width=rows.span.span();
    if !width.is_finite() || width<=0.0 || !rows.s.is_finite() || rows.s<=0.0 { return; }
    let pad=(10.0*rows.s).min(width*0.15);
    let p=rows.ui.painter().clone();
    let size=(width-2.0*pad).max(1.0);
    let title=qam_full_text_layout(&p,topic.title.as_str(),w::font_semibold(18.0*rows.s),rows.theme.text,size);
    let mut meta=format!("{} · {} {}",topic.author.as_str(),t!("Replies"),topic.replies);
    if topic.pinned { meta.push_str(" · ");meta.push_str(t!("Pinned")); }
    if topic.locked { meta.push_str(" · ");meta.push_str(t!("Discussion locked")); }
    let secondary=qam_full_text_layout(&p,&meta,w::font(15.0*rows.s),rows.theme.text_faint,size);
    let gap=5.0*rows.s;
    let rect=Rect::from_min_size(pos2(rows.span.min,rows.y),vec2(width,title.size().y+secondary.size().y+2.0*pad+gap));
    let at=rect.min+vec2(pad,pad);
    let secondary_at=at+vec2(0.0,title.size().y+gap);
    let clip=rows.clip.intersect(rows.ui.clip_rect()).intersect(rect);
    if clip.is_positive() {
        p.with_clip_rect(clip).rect_filled(rect,paint::radius(8.0*rows.s),Color32::from_white_alpha(9));
    }
    let title_origin = at - title.rect.min.to_vec2();
    let meta_origin = secondary_at - secondary.rect.min.to_vec2();
    if rect.height() > reveal_budget(rows) {
        reveal_text(rows, id.with("title"), &title, title_origin.y);
        reveal_text(rows, id.with("details"), &secondary, meta_origin.y);
    }
    if clip.is_positive() {
        let p=p.with_clip_rect(clip);
        p.galley(title_origin,title,rows.theme.text);
        p.galley(meta_origin,secondary,rows.theme.text_faint);
    }
    rows.y=rect.bottom()+3.0*rows.s;
}

/// Controller-only reading anchor. No pointer widget or footer Select.
fn post_anchor(rows: &mut DrawerRows<'_>, id: Id, label: &str) -> Option<Rect> {
    let width=rows.span.span();
    if !width.is_finite() || width<=0.0 || !rows.s.is_finite() || rows.s<=0.0 { return None; }
    let pad=(7.0*rows.s).min(width*0.2);
    let p=rows.ui.painter().clone();
    let galley=qam_full_text_layout(&p,label,w::font_semibold(16.0*rows.s),rows.theme.text,(width-2.0*pad).max(1.0));
    let height=(galley.size().y+2.0*pad).max(paint::MIN_HIT_TARGET_PX);
    let rect=Rect::from_min_size(pos2(rows.span.min,rows.y),vec2(width,height));
    let clip=rows.clip.intersect(rows.ui.clip_rect());
    let visible=rect.intersect(clip);
    let focused = reading_anchor(rows, id, rect);
    if visible.is_positive() {
        let p=p.with_clip_rect(visible);
        p.rect_filled(rect,paint::radius(7.0*rows.s),Color32::from_white_alpha(9));
        p.galley(rect.min+vec2(pad,pad)-galley.rect.min.to_vec2(),galley,rows.theme.text);
        if focused { rows.focus.ring_around_clipped(rect,7.0*rows.s,clip); }
    }
    rows.y=rect.bottom()+4.0*rows.s;
    (rect.is_finite() && rect.is_positive()).then_some(rect)
}
fn action(rows: &mut DrawerRows<'_>, style: Option<Gap12>, id: Id, key: Action, label: &str, enabled: bool) -> (Option<Painted>, bool) {
    if !rows.s.is_finite() || rows.s<=0.0 || !rows.span.span().is_finite() || rows.span.span()<=0.0 { return (None,false); }
    let (height,gap,font,pad_x,pad_y)=if let Some(style)=style {
        (style.px(60.0).max(paint::MIN_HIT_TARGET_PX),style.px(18.0),style.px(24.0),style.px(10.0),style.px(7.0))
    } else { (paint::row_height(40.0,rows.s),12.0*rows.s,16.0*rows.s,10.0*rows.s,5.0*rows.s) };
    let y=rows.y;
    let (accepted,full)=qam::help::draw_action(rows,id,label,enabled,qam::help::ActionStyle{
        min_height:height,gap,font,pad_x,pad_y,radius:2.0*rows.s,emphasize_focus:false,
    });
    // The production helper lays out the real row then appends this exact gap.
    let rect=Rect::from_min_max(pos2(rows.span.min,y),pos2(rows.span.max,rows.y-gap));
    let witness=(rows.active && enabled && full && rect.is_finite() && rect.is_positive()
        && rows.clip.intersect(rows.ui.clip_rect()).contains_rect(rect)).then_some(Painted{action:key,rect});
    (witness,accepted && witness.is_some())
}

// Show the exact outstanding typed page, not a fabricated page receipt.
fn pending_page_label(view: &View, rows: &mut DrawerRows<'_>) {
    if let Some(read) = view.read.filter(|r| r.page() > 1) {
        paragraph(rows, &format!("{} {}", t!("Page"), read.page()), false);
    }
}

fn draw_body(view:&View, rows:&mut DrawerRows<'_>, style:Option<Gap12>, page:Option<&Page>)
    -> (Vec<Painted>, Option<Action>, Option<(Read, Id, Rect)>)
{
    let mut first_reply = None;
    let mut painted=Vec::new();
    let mut hits=Vec::new();
    let mut button=|rows:&mut DrawerRows<'_>,key:Action,label:&str,enabled:bool|{
        let (p,hit)=action(rows,style,view.action_id(key),key,label,enabled);
        if let Some(p)=p {painted.push(p);}
        if hit {hits.push(key);}
    };
    let start_y = rows.y;
    paragraph(rows,t!("Big Picture discussions"),true);
    paragraph(rows,t!("Read-only"),false);
    button(rows,Action::Back,t!("Back"),true);
    if view.access!=Access::Ready {
        paragraph(rows,match view.access {
            Access::Ready=>unreachable!(),
            Access::Checking=>t!("Checking discussion access"),
            Access::Offline=>t!("You're offline"),
            Access::SignIn=>t!("Sign in"),
            Access::Restricted=>t!("Discussion access restricted"),
            Access::Unavailable=>t!("Discussion unavailable"),
        },false);
    } else {
        match (&view.status, page) {
            (Status::Idle,_)=>{
                if view.returning.is_some() { paragraph(rows,t!("Open discussions to reload the list."),false); }
                pending_page_label(view, rows);
                let label = if view.read.is_some_and(|read| read.topic().is_some()) {
                    t!("Open discussion")
                } else {
                    t!("Open discussions")
                };
                button(rows,Action::Load,label,true);
            },
            (Status::Waiting(_),_)=>{
                pending_page_label(view, rows);
                paragraph(rows,t!("Waiting for discussion response"),false);
            },
            (Status::Failed(problem),_)=>{
                pending_page_label(view, rows);
                paragraph(rows,problem.label(),false);
                if problem.retryable() {button(rows,Action::Retry,t!("Try again"),true);}
                if view.recovery_target().is_some() {
                    button(rows,Action::RecoverFirstPage,&t!("Page {page}",page=1),true);
                }
            }
            (Status::Ready(_),Some(Page::Topics(page)))=>{
                paragraph(rows,&format!("{} {}",t!("Page"),page.read.page()),false);
                if page.rows.is_empty() {
                    paragraph(rows,t!("No discussions"),false);
                    // The complete empty receipt can offer only a fresh,
                    // explicitly gated read of the identical board page.
                    if page.total == 0 && page.read.topic().is_none() && page.read.page() == 1
                        && page.next.is_none() && !page.has_more {
                        button(rows,Action::Retry,t!("Try again"),true);
                    }
                }
                for row in &page.rows {
                    topic_card(rows,view.action_id(Action::Topic(row.id)).with("topic-card"),row);
                    // Separate real action with a bounded label; title remains
                    // complete, even if a multilingual title needs scrolling.
                    button(rows,Action::Topic(row.id),t!("Open discussion"),true);
                }
                if let Some(prev)=previous(page.read) {button(rows,Action::Page(prev),t!("Previous"),true);}
                if let Some(next)=page.next {button(rows,Action::Page(next),t!("Next"),true);}
                else if page.has_more {paragraph(rows,t!("Discussion page limit reached"),false);}
            }
            (Status::Ready(_),Some(Page::Thread(page)))=>{
                reading_paragraph(rows,page.title.as_str(),true,Some(view.post_id(0).with("thread-title")));
                paragraph(rows,&format!("{} {}",t!("Page"),page.read.page()),false);
                let _ = post_anchor(rows,view.post_id(0),t!("Original post"));
                paragraph(rows,page.original.author.as_str(),true);
                post_body(view, rows, page.read, 0, page.original.text.as_str(), &mut button);
                if page.replies.is_empty() {paragraph(rows,t!("No replies"),false);}
                for (i,post) in page.replies.iter().enumerate() {
                    let number=(page.read.page()-1)*15+i as u32+1;
                    let id = view.post_id(i + 1);
                    let rect = post_anchor(rows, id, &format!("{} {number}", t!("Reply")));
                    if i == 0 {
                        first_reply = rect.map(|rect| (page.read, id, rect));
                    }
                    paragraph(rows,post.author.as_str(),true);
                    post_body(view, rows, page.read, i + 1, post.text.as_str(), &mut button);
                }
                if let Some(prev)=previous(page.read) {button(rows,Action::Page(prev),t!("Previous"),true);}
                if let Some(next)=page.next {button(rows,Action::Page(next),t!("Next"),true);}
                else if page.has_more {paragraph(rows,t!("Discussion page limit reached"),false);}
                // Long threads scroll the heading's Back out of view. Give
                // the last reply an equally scoped, independently witnessed
                // return target, without changing the physical Back edge.
                let viewport = rows.clip.intersect(rows.ui.clip_rect());
                if viewport.is_positive() && rows.y - start_y > viewport.height() {
                    button(rows,Action::ThreadEndBack,t!("Back"),true);
                }
            }
            (Status::Ready(_),None)=>paragraph(rows,t!("Discussion unavailable"),false),
        }
    }
    let hit=hits.iter().copied().find(|key| key.is_back())
        .or_else(|| if hits.len()==1 { hits.first().copied() } else { None });
    (painted, hit, first_reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::{Focus, Place, clipped_child};
    use client::hub::big_picture_topics::{ROOT_URL, ResponseEvidence, parse_response};
    use egui::{Context, Event, Modifiers, PointerButton, Rangef, RawInput};
    use ui::Theme;

    fn scope(generation:u64) -> Scope {
        Scope{visit:Visit{owner:Some((1,2)),transport:3,drawer:4,visit:5,page:6,viewport:egui::ViewportId::ROOT,online:true},
            language:Language::from_steam("english").unwrap(),authorization_epoch:generation}
    }
    fn origin()->Position { Position::new(Id::unique("test-qam-report-opener"),67.0,true) }
    fn load(view:&mut View)->Ticket {
        let Some(Intent::Read{ticket,..})=view.accept(Action::Load,0.0,None) else {panic!("explicit load");};
        ticket
    }
    fn page(read:Read,title:&str)->Page {
        let html=format!(r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
            <div class="forum_paging_summary"><span id="p_pagestart">1</span><span id="p_pageend">1</span><span id="p_pagetotal">1</span></div>
            <div class="forum_topics"><div class="forum_topic" data-gidforumtopic="42"><a class="forum_topic_overlay" href="{ROOT_URL}42/"></a>
            <div class="forum_topic_name">{title}</div><div class="forum_topic_op">Anonymous sample</div>
            <div class="forum_topic_reply_count">0</div></div></div>"#);
        parse_response(read,ResponseEvidence{status:200,final_url:&read.url(),redirected:false},&html).unwrap()
    }
    fn thread(read:Read)->Page {
        let html=format!(r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
            <div class="forum_op" id="forum_op_42"><a class="forum_op_author">Sample author</a>
            <div class="topic" id="forum_op_topic_42">Synthetic thread</div><div class="content" id="forum_op_content_42">Synthetic multiline body.</div></div>
            <div class="commentthread_paging"><span id="p_pagestart">1</span><span id="p_pageend">1</span><span id="p_pagetotal">1</span></div>
            <div class="commentthread_comments" id="sample_posts"><div class="commentthread_comment" id="comment_51">
            <a class="commentthread_author_link">Second sample</a><div class="commentthread_comment_text" id="comment_content_51">Reply text</div></div></div>"#);
        parse_response(read,ResponseEvidence{status:200,final_url:&read.url(),redirected:false},&html).unwrap()
    }

    #[test]
    fn w52_qam_group_view_neutral_geometry_and_single_activation_scope_gate() {
        let mut gate=Presented::default();
        let rect=Rect::from_min_size(pos2(10.0,20.0),vec2(200.0,45.0));
        let witness=Painted{action:Action::Load,rect};
        assert!(gate.accept(1,1,true,false,&[witness],Some(Action::Load),Some(Action::Load),false).is_none());
        assert!(gate.accept(2,1,true,true,&[witness],None,Some(Action::Load),false).is_none());
        assert!(gate.accept(2,1,true,false,&[witness],Some(Action::Load),Some(Action::Load),false).is_none());
        assert_eq!(gate.accept(3,1,true,false,&[witness],Some(Action::Load),Some(Action::Load),false),Some(Action::Load));
        assert!(gate.accept(4,1,true,false,&[witness],Some(Action::Load),Some(Action::Load),false).is_none());
        gate.accept(5,1,true,true,&[witness],None,Some(Action::Load),false);
        let moved=Painted{rect:rect.translate(vec2(0.0,7.0)),..witness};
        assert!(gate.accept(6,1,true,false,&[moved],Some(Action::Load),Some(Action::Load),false).is_none());
        gate.accept(7,1,true,true,&[moved],None,Some(Action::Load),false);
        assert!(gate.accept(8,2,true,false,&[moved],Some(Action::Load),Some(Action::Load),false).is_none());
        gate.accept(9,2,true,true,&[moved],None,Some(Action::Load),false);
        assert!(gate.accept(10,2,false,false,&[moved],Some(Action::Load),Some(Action::Load),false).is_none());
        assert!(gate.accept(11,2,true,false,&[moved],Some(Action::Load),Some(Action::Load),false).is_none());
    }

    #[test]
    fn w52_qam_group_view_held_controller_focus_change_and_pointer_retry_need_new_neutral() {
        let mut gate=Presented::default();
        let rect=Rect::from_min_size(pos2(0.,0.),vec2(200.,45.));
        let a=Action::Load;let b=Action::Back;
        let both=[Painted{action:a,rect},Painted{action:b,rect:rect.translate(vec2(0.,50.))}];
        assert!(gate.accept(1,1,true,true,&both,None,Some(a),false).is_none());
        assert!(gate.accept(2,1,true,false,&both,Some(b),Some(b),false).is_none());
        assert!(gate.accept(3,1,true,false,&both,Some(b),Some(b),false).is_none());
        assert!(gate.accept(4,1,true,true,&both,None,Some(b),false).is_none());
        assert_eq!(gate.accept(5,1,true,false,&both,Some(b),Some(b),false),Some(b));
        assert!(gate.accept(6,1,true,true,&both,None,Some(a),false).is_none());
        assert_eq!(gate.accept(7,1,true,false,&both,Some(b),Some(b),true),Some(b));
        assert!(gate.accept(8,1,true,false,&both,Some(a),Some(a),true).is_none());
    }

    #[test]
    fn w52_qam_group_view_ticket_replacement_and_failure_never_load_automatically() {
        let mut v=View::default();
        let one=scope(1);
        assert!(v.observe(Some(one),Access::Ready,origin()).is_some());
        assert!(matches!(v.status,Status::Idle));
        assert!(v.observe(Some(one),Access::Ready,origin()).is_none());
        let first=load(&mut v);
        assert!(v.accept(Action::Load,0.0,None).is_none());
        assert!(v.complete(first,Err(Problem::TimedOut)).is_some());
        assert!(matches!(v.status,Status::Failed(Problem::TimedOut)));
        let Some(Intent::Read{ticket:second,..})=v.accept(Action::Retry,0.0,None) else {panic!("retry");};
        assert!(first.attempt()!=second.attempt() && first.read()==second.read());
        assert!(v.complete(first,Ok(&page(first.read(),"Late"))).is_none());
        assert!(v.observe(Some(scope(2)),Access::Ready,origin()).is_some());
        assert!(v.complete(second,Ok(&page(second.read(),"Old generation"))).is_none());
        assert!(matches!(v.status,Status::Idle));
        let third=load(&mut v);
        assert!(v.complete(third,Err(Problem::Denied)).is_some());
        assert!(v.accept(Action::Retry,0.0,None).is_none());
        v.observe(None,Access::Unavailable,origin());
        assert!(v.scope.is_none() && v.read.is_none() && v.bookmark.is_none() && matches!(v.status,Status::Idle));
    }

    #[test]
    fn m24k_notification_preview_needs_explicit_exact_topic_load_and_returns_to_source() {
        let mut view = View::default();
        let scope = scope(1);
        let topic = TopicId::new(42).unwrap();
        let opener = origin();
        assert!(view.observe_from(Some(scope), Access::Checking, opener, Some(topic)).is_some());
        assert!(view.accept(Action::Load, 0.0, None).is_none());
        assert!(view.observe_from(Some(scope), Access::Ready, opener, Some(topic)).is_some());
        assert!(matches!(view.status, Status::Idle));
        assert!(view.accept(Action::Topic(TopicId::new(77).unwrap()), 0.0, None).is_none());
        let ticket = load(&mut view);
        assert_eq!(ticket.read(), Read::thread(topic, 1, scope.language).unwrap());
        assert!(matches!(view.back(), Some(Intent::Exit(pos)) if pos == opener));
        assert!(view.complete(ticket, Ok(&paged_thread(ticket.read(), 1))).is_none());
    }

    #[test]
    fn w52_qam_group_view_thread_back_restores_exact_list_id_scroll_and_opener() {
        let mut v=View::default();
        v.observe(Some(scope(1)),Access::Ready,origin());
        let r=load(&mut v);
        let list=page(r.read(),"Same title");
        v.complete(r,Ok(&list));
        assert!(v.accept(Action::Topic(TopicId::new(77).unwrap()),9.0,Some(&list)).is_none());
        let key=Action::Topic(TopicId::new(42).unwrap());
        let id=v.action_id(key);
        let Some(Intent::Read{ticket:topic,..})=v.accept(key,138.5,Some(&list)) else {panic!("thread read");};
        assert_eq!(topic.read().topic().unwrap().get(),42);
        assert!(v.complete(topic,Ok(&thread(topic.read()))).is_some());
        assert!(matches!(v.status,Status::Ready(read) if read==topic.read()));
        let Some(Intent::Restore(pos))=v.back() else {panic!("restore list");};
        assert_eq!(pos.focus,v.action_id(Action::Load));
        assert!(matches!(v.status,Status::Idle));
        let bookmark=v.returning.as_ref().expect("typed return bookmark, no page");
        assert_eq!(bookmark.scroll, 138.5);
        assert_eq!(bookmark.read,r.read());
        assert_eq!(bookmark.topic,TopicId::new(42).unwrap());
        let reread=load(&mut v);
        assert_eq!(reread.read(),r.read());
        let pos=v.complete(reread,Ok(&list)).expect("fresh list receipt");
        assert!(pos.focus==v.action_id(key) && pos.scroll==138.5 && pos.manual,
            "same ordinal return must suppress automatic focus reveal");
        assert!(matches!(v.status,Status::Ready(read) if read==r.read()));
        let Some(Intent::Exit(pos))=v.back() else {panic!("exit");};
        assert!(pos==origin());
        assert!(v.scope.is_none() && v.bookmark.is_none());
        assert!(v.complete(topic,Ok(&thread(topic.read()))).is_none());
    }

    fn paged_list(read: Read, total: u32, ids: &[u64]) -> Page {
        let start = (read.page() - 1) * 15 + 1;
        let end = start + ids.len() as u32 - 1;
        let rows: String = ids.iter().map(|id| format!(r#"<div class="forum_topic" data-gidforumtopic="{id}">
            <a class="forum_topic_overlay" href="{ROOT_URL}{id}/"></a>
            <div class="forum_topic_name">Same synthetic long topic</div>
            <div class="forum_topic_op">Anonymous sample</div><div class="forum_topic_reply_count">0</div></div>"#)).collect();
        let html = format!(r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
            <div class="forum_paging_summary"><span id="p_pagestart">{start}</span><span id="p_pageend">{end}</span><span id="p_pagetotal">{total}</span></div>
            <div class="forum_topics">{rows}</div>"#);
        parse_response(read, ResponseEvidence{status:200,final_url:&read.url(),redirected:false},&html).unwrap()
    }

    fn paged_thread(read: Read, total: u32) -> Page {
        let long_body = "Synthetic long read-only reply. ".repeat(80);
        paged_thread_with(read, total, "Synthetic thread", &long_body, |_| long_body.clone())
    }

    fn paged_thread_with(read: Read, total: u32, title: &str, body: &str, reply_body: impl Fn(u32) -> String) -> Page {
        let id = read.topic().unwrap().get();
        let start = (read.page() - 1) * 15 + 1;
        let end = (start + 14).min(total);
        let replies: String = (start..=end).map(|i| {
            let reply = 1000 + i;
            let long_body = reply_body(i);
            format!(r#"<div class="commentthread_comment" id="comment_{reply}">
                <a class="commentthread_author_link">Sample author</a>
                <div class="commentthread_comment_text" id="comment_content_{reply}">{long_body}</div></div>"#)
        }).collect();
        let html = format!(r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
            <div class="forum_op" id="forum_op_{id}"><a class="forum_op_author">Sample author</a>
            <div class="topic" id="forum_op_topic_{id}">{title}</div>
            <div class="content" id="forum_op_content_{id}">{body}</div></div>
            <div class="commentthread_paging"><span id="p_pagestart">{start}</span><span id="p_pageend">{end}</span><span id="p_pagetotal">{total}</span></div>
            <div class="commentthread_comments" id="sample_posts">{replies}</div>"#);
        parse_response(read, ResponseEvidence{status:200,final_url:&read.url(),redirected:false},&html).unwrap()
    }

    fn read_intent(intent: Option<Intent>) -> Ticket {
        let Some(Intent::Read{ticket,..})=intent else {panic!("explicit typed read");};
        ticket
    }

    #[test]
    fn w52_qam_discussion_page_anchor_nonfirst_long_thread_retry_and_back() {
        let mut v=View::default();
        let s=scope(1);
        v.observe(Some(s),Access::Ready,origin());
        let first=load(&mut v);
        let first_ids: Vec<_>=(1..=15).collect();
        let first_page=paged_list(first.read(),30,&first_ids);
        v.complete(first,Ok(&first_page));
        let list2=Read::list(2,s.language).unwrap();
        let second=read_intent(v.accept(Action::Page(list2),150.0,Some(&first_page)));
        let second_ids: Vec<_>=(16..=30).collect();
        let second_page=paged_list(second.read(),30,&second_ids);
        assert!(v.complete(second,Ok(&second_page)).is_some());
        // The validated last page may not invent a third page.
        assert!(v.accept(Action::Page(Read::list(3,s.language).unwrap()),0.0,Some(&second_page)).is_none());
        let id=TopicId::new(29).unwrap();
        let action=Action::Topic(id);
        let old_focus=v.action_id(action);
        let opening=read_intent(v.accept(action,1234.5,Some(&second_page)));
        let thread1=paged_thread(opening.read(),17);
        assert!(v.complete(opening,Ok(&thread1)).is_some());
        let thread2=Read::thread(id,2,s.language).unwrap();
        let loading=read_intent(v.accept(Action::Page(thread2),2310.0,Some(&thread1)));
        assert_eq!(v.complete(loading,Err(Problem::TimedOut)).unwrap().focus,v.action_id(Action::Retry));
        let retry=read_intent(v.accept(Action::Retry,0.0,None));
        assert_eq!(retry.read(),thread2);
        assert_ne!(retry.attempt(),loading.attempt());
        assert!(v.complete(loading,Ok(&paged_thread(thread2,17))).is_none());
        assert!(v.complete(retry,Ok(&paged_thread(thread2,17))).is_some());
        // A transient loss after delivery still preserves only the anchor.
        assert!(v.discard_page(Problem::TimedOut).is_some());
        let Some(Intent::Restore(pos))=v.back() else {panic!("local Back from interrupted topic");};
        assert_eq!(pos.focus,v.action_id(Action::Load));
        assert!(matches!(v.status,Status::Idle));
        assert_eq!(v.read,Some(list2));
        let returned=load(&mut v);
        assert_eq!(returned.read(),list2);
        assert!(v.complete(retry,Ok(&paged_thread(thread2,17))).is_none());
        assert!(v.complete(returned,Err(Problem::TimedOut)).is_some());
        let final_retry=read_intent(v.accept(Action::Retry,0.0,None));
        assert_eq!(final_retry.read(),list2);
        let pos=v.complete(final_retry,Ok(&second_page)).unwrap();
        assert_eq!(pos.focus,v.action_id(action));
        assert_ne!(pos.focus,old_focus,"fresh action identity");
        assert_eq!(pos.scroll,1234.5);
        assert!(pos.manual);
        let mut section=SectionState::default();
        pos.apply(&mut section);
        assert_eq!(section.steam_manual_row,Some(pos.focus));
        assert_eq!(section.scroll.pos,1234.5);
        assert_eq!(section.scroll.target,1234.5);
    }

    #[test]
    fn w52_qam_discussion_page_anchor_reordered_or_removed_reveals_actual_row() {
        let mut v=View::default();
        v.observe(Some(scope(1)),Access::Ready,origin());
        let first=load(&mut v);
        let list=paged_list(first.read(),3,&[40,42,43]);
        v.complete(first,Ok(&list));
        let key=Action::Topic(TopicId::new(42).unwrap());
        let _=read_intent(v.accept(key,444.0,Some(&list)));
        assert!(matches!(v.back(),Some(Intent::Restore(_)))); // B while loading
        let reread=load(&mut v);
        let reordered=paged_list(reread.read(),3,&[42,40,43]);
        let pos=v.complete(reread,Ok(&reordered)).unwrap();
        assert_eq!(pos.focus,v.action_id(key));
        assert!(!pos.manual,"moved row must reveal its actual new geometry");
        let _=read_intent(v.accept(key,444.0,Some(&reordered)));
        assert!(matches!(v.back(),Some(Intent::Restore(_))));
        let reread=load(&mut v);
        let removed=paged_list(reread.read(),2,&[55,56]);
        let pos=v.complete(reread,Ok(&removed)).unwrap();
        assert_eq!(pos.focus,v.action_id(Action::Back));
        assert_eq!(pos.scroll,0.0);
        assert!(!pos.manual);
        let Some(Intent::Exit(exit))=v.back() else {panic!("removed topic returns locally");};
        assert!(exit==origin());
        assert!(v.complete(reread,Ok(&removed)).is_none());
    }

    #[test]
    fn m24k_discussion_return_after_scale_change_reveals_exact_topic() {
        let mut v = View::default();
        v.observe(Some(scope(1)), Access::Ready, origin());
        let original = Layout { width: 480.0, height: 720.0, scale: 1.0, pixels: 1.42 };
        v.layout = Some(original);
        let initial = load(&mut v);
        let list = paged_list(initial.read(), 3, &[40, 42, 43]);
        v.complete(initial, Ok(&list));
        let key = Action::Topic(TopicId::new(42).unwrap());
        read_intent(v.accept(key, 440.0, Some(&list)));
        assert!(matches!(v.back(), Some(Intent::Restore(_))));
        v.layout = Some(Layout { scale: 1.5, ..original });
        let read = load(&mut v);
        let pos = v.complete(read, Ok(&list)).unwrap();
        assert_eq!(pos.focus, v.action_id(key));
        assert!(!pos.manual, "the old pixel offset must not suppress same-topic reveal");
    }

    #[test]
    fn m25h_fresh_drawer_restores_only_after_explicit_load_and_exact_page() {
        let old = scope(1);
        let mut current = View::default();
        current.observe(Some(old), Access::Ready, origin());
        let first = load(&mut current);
        let late = Read::list(2, old.language).unwrap();
        let first_rows: Vec<_> = (1..=15).collect();
        let page1 = paged_list(first.read(), 18, &first_rows);
        current.complete(first, Ok(&page1)).unwrap();
        let wanted = read_intent(current.accept(Action::Page(late), 0.0, Some(&page1)));
        let last = paged_list(late, 18, &[16, 17, 18]);
        current.complete(wanted, Ok(&last)).unwrap();
        let topic = TopicId::new(17).unwrap();
        let old_focus = current.action_id(Action::Topic(topic));
        let interrupted = read_intent(current.accept(Action::Topic(topic), 439.0, Some(&last)));
        let bookmark = current.bookmark.unwrap();
        let hint = History { read: late, bookmark: Some(bookmark) };

        let fresh = scope(4);
        let mut open = View::default();
        open.observe(Some(fresh), Access::Checking, origin());
        assert!(open.restore_history(hint).is_none());
        open.observe(Some(fresh), Access::Ready, origin());
        let prompt = open.restore_history(hint).unwrap();
        assert_eq!(prompt.focus, open.action_id(Action::Load));
        assert!(matches!(open.status, Status::Idle));
        assert!(open.complete(interrupted, Ok(&paged_thread(interrupted.read(), 17))).is_none());
        let read = load(&mut open);
        assert_eq!(read.read(), late);
        let retitled = paged_list(late, 18, &[17, 16, 18]);
        let pos = open.complete(read, Ok(&retitled)).unwrap();
        assert_eq!(pos.focus, open.action_id(Action::Topic(topic)));
        assert_ne!(pos.focus, old_focus);
        assert!(!pos.manual);
        let mut removed = View::default();
        removed.observe(Some(fresh), Access::Ready, origin());
        removed.restore_history(hint).unwrap();
        let read = load(&mut removed);
        let pos = removed.complete(read, Ok(&paged_list(late, 17, &[16, 88]))).unwrap();
        assert_eq!(pos.focus, removed.action_id(Action::Back));
        assert_eq!(pos.scroll, 0.0);
    }

    #[test]
    fn w52_qam_discussion_page_anchor_source_cap_and_revoke() {
        let s=scope(1);
        let last=Read::list(client::hub::big_picture_topics::MAX_PAGE,s.language).unwrap();
        let ids: Vec<_>=(1486..=1500).collect();
        let cap=paged_list(last,1501,&ids);
        assert!(valid_page(last,&cap));
        assert!(next_read(last).is_none());
        let Page::Topics(cap)=cap else {panic!("bounded list");};
        assert!(cap.has_more && cap.next.is_none());
        let mut v=View::default();
        v.observe(Some(s),Access::Ready,origin());
        let first=load(&mut v);
        let list=page(first.read(),"Synthetic");
        v.complete(first,Ok(&list));
        let key=Action::Topic(TopicId::new(42).unwrap());
        let opening=read_intent(v.accept(key,500.0,Some(&list)));
        v.complete(opening,Ok(&thread(opening.read())));
        assert!(v.discard_page(Problem::Denied).is_some());
        assert!(v.bookmark.is_none() && v.returning.is_none());
        assert!(v.accept(Action::Retry,0.0,None).is_none());
        assert!(matches!(v.back(),Some(Intent::Exit(_))));
    }

    #[test]
    fn w52_qam_group_view_access_loss_clears_content_and_no_wrong_page_receipt() {
        let mut v=View::default();
        let s=scope(1);
        v.observe(Some(s),Access::Ready,origin());
        let r=load(&mut v);
        let wrong=Read::thread(TopicId::new(42).unwrap(),1,s.language).unwrap();
        assert!(v.complete(r,Ok(&thread(wrong))).is_some());
        assert!(matches!(v.status,Status::Failed(Problem::Parsed(Failure::WrongPage))));
        let Some(Intent::Read{ticket,..})=v.accept(Action::Retry,0.0,None) else {panic!("retry");};
        assert!(v.complete(ticket,Ok(&page(ticket.read(),"Current"))).is_some());
        let mut offline=s;
        offline.visit.online=false;
        v.observe(Some(offline),Access::Offline,origin());
        assert!(matches!(v.status,Status::Idle) && v.bookmark.is_none());
        assert!(v.accept(Action::Load,0.0,None).is_none());
        assert!(v.complete(ticket,Ok(&page(ticket.read(),"Old"))).is_none());
        let bad=Scope{authorization_epoch:0,..s};
        v.observe(Some(bad),Access::Ready,origin());
        assert!(v.access==Access::Unavailable && v.accept(Action::Load,0.0,None).is_none());
    }

    // Production renderer + actual Focus / egui input; no test-only shortcut
    // to the action gate. Scope/neutral are the host's synthetic witnesses.
    #[test]
    fn w52_qam_group_view_real_native_pad_touch_and_back_at_scales() {
        for scale in [1.0,1.25,1.42,1.5] {
            let ctx=Context::default();ui::install_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let full=Rect::from_min_size(pos2(0.0,0.0),vec2(540.0,800.0));
            let mut v=View::default();let s=scope(1);v.observe(Some(s),Access::Ready,origin());
            let mut focus=Focus::default();let theme=Theme::daylight();
            let mut frame=|v:&mut View, s:Scope, preferred:Option<Id>, press:bool, back:bool, events:Vec<Event>| {
                if preferred.is_some(){focus.current=preferred;}
                let mut nav=None;let mut focused=None;
                let mut out=ctx.run_ui(RawInput{events,focused:true,screen_rect:Some(full),..Default::default()},|ui|{
                    let body=clipped_child(ui,full,full);
                    focus.begin(&body,None,press);
                    let mut rows=DrawerRows{ui:&body,theme:&theme,focus:&mut focus,clip:full,
                        span:Rangef::new(35.0,505.0),y:20.0,s:scale,active:true,place:Place::Page,open_style:true};
                    nav=v.draw(&mut rows,None,FrameInput{scope:s,access:Access::Ready,foreground:true,neutral:!press&&!back,back,scroll:0.0},None);
                    focused=rows.focus.focused().map(|(r,_)|r);
                });
                textures.finish(&mut out);
                assert!(!out.platform_output.commands.iter().any(|c| matches!(c,egui::OutputCommand::CopyText(_))));
                (nav,focused)
            };
            let id=v.action_id(Action::Load);
            assert!(frame(&mut v,s,Some(id),true,false,vec![]).0.is_none());
            let (_,rect)=frame(&mut v,s,Some(id),false,false,vec![]);
            let rect=rect.expect("real native load focus");
            assert!(full.contains_rect(rect));
            assert!(matches!(frame(&mut v,s,Some(id),true,false,vec![]).0,Some(Intent::Read{..})));
            assert!(frame(&mut v,s,None,true,false,vec![]).0.is_none());
            assert!(matches!(frame(&mut v,s,None,true,true,vec![]).0,Some(Intent::Exit(_))));
            let s2=scope(2);v.observe(Some(s2),Access::Ready,origin());
            let id2=v.action_id(Action::Load);
            let _=frame(&mut v,s2,Some(id2),false,false,vec![]);
            let (_,rect)=frame(&mut v,s2,Some(id2),false,false,vec![]);
            let at=rect.expect("visible fresh touch row").center();
            let pointer=|pressed| Event::PointerButton{pos:at,pressed,button:PointerButton::Primary,modifiers:Modifiers::NONE};
            assert!(frame(&mut v,s2,None,false,false,vec![Event::PointerMoved(at),pointer(true)]).0.is_none());
            assert!(matches!(frame(&mut v,s2,None,false,false,vec![pointer(false)]).0,Some(Intent::Read{..})));
        }
    }

    #[test]
    fn w53_qam_discussion_reconnect_drops_late_same_topic_and_empty_list_returns_to_opener() {
        use client::hub::big_picture_topics::TopicPage;

        let mut view = View::default();
        let original = scope(1);
        let opener = origin();
        let topic = TopicId::new(42).unwrap();
        view.observe(Some(original), Access::Ready, opener);
        let first = load(&mut view);
        let root_page = page(first.read(), "First visit");
        assert!(view.complete(first, Ok(&root_page)).is_some());
        let stale = read_intent(view.accept(Action::Topic(topic), 33.0, Some(&root_page)));
        let stale_page = thread(stale.read());

        let offline = Scope { visit: Visit { online: false, ..original.visit }, authorization_epoch: 2, ..original };
        view.observe(Some(offline), Access::Offline, opener);
        assert!(view.complete(stale, Ok(&stale_page)).is_none());
        assert!(view.bookmark.is_none() && view.accept(Action::Load, 0.0, None).is_none());

        let online = Scope { visit: Visit { transport: 4, ..original.visit }, authorization_epoch: 3, ..original };
        view.observe(Some(online), Access::Ready, opener);
        let fresh = load(&mut view);
        assert!(view.complete(fresh, Ok(&root_page)).is_some());
        let current = read_intent(view.accept(Action::Topic(topic), 19.0, Some(&root_page)));
        assert_eq!(current.read(), stale.read());
        assert_ne!(current.attempt(), stale.attempt());
        assert!(view.complete(stale, Ok(&stale_page)).is_none());
        assert!(matches!(view.status, Status::Waiting(ticket) if ticket == current));
        assert!(view.complete(current, Ok(&thread(current.read()))).is_some());

        assert!(matches!(view.back(), Some(Intent::Restore(_))));
        let reopened = load(&mut view);
        let empty = Page::Topics(TopicPage { read: reopened.read(), total: 0, rows: vec![], next: None, has_more: false });
        let landing = view.complete(reopened, Ok(&empty)).expect("empty current list is a valid receipt");
        assert!(landing == view.home_position());
        assert!(matches!(view.accept(Action::Back, 0.0, Some(&empty)), Some(Intent::Exit(pos)) if pos == opener));
    }

    #[test]
    fn w53_qam_discussion_long_reply_keeps_native_back_available_at_scroll_end() {
        use super::super::super::STEAM_QAM_BOTTOM_SPACE;
        for (scale, pointer) in [(1.0, false), (1.42, true), (1.5, false), (1.5, true)] {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 440.0));
            let style = Gap12::for_surface(clip, clip, 1.0, scale, true).unwrap();
            let theme = Theme::daylight();
            let mut focus = Focus::default();
            let mut view = View::default();
            let s = scope(1);
            let topic = TopicId::new(42).unwrap();
            view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
            let ticket = load(&mut view);
            let content = paged_thread(ticket.read(), 1);
            view.complete(ticket, Ok(&content)).expect("current long discussion");
            let tail = view.action_id(Action::ThreadEndBack);
            let header = view.action_id(Action::Back);
            assert_ne!(tail, header);
            let mut frame = |view: &mut View, scroll: f32, prefer_tail: bool, press: bool, events: Vec<Event>| {
                if prefer_tail { focus.current = Some(tail); }
                let mut result = None;
                let mut end_y = 0.0;
                let mut focused = None;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(clip), focused: true, events, ..Default::default() }, |ui| {
                    let body = clipped_child(ui, clip, clip);
                    focus.begin(&body, None, press);
                    let mut rows = DrawerRows { ui: &body, theme: &theme, focus: &mut focus,
                        clip, span: style.span(clip), y: 12.0 - scroll, s: scale,
                        active: true, place: Place::Page, open_style: true };
                    result = view.draw(&mut rows, Some(style), FrameInput { scope: s, access: Access::Ready,
                        foreground: true, neutral: !press, back: false, scroll }, Some(&content));
                    end_y = rows.y;
                    focused = rows.focus.focused().map(|(rect, _)| rect);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (result, end_y, focused)
            };
            let (first, extent, _) = frame(&mut view, 0.0, false, false, vec![]);
            assert!(first.is_none() && extent > clip.bottom());
            let scroll = extent + STEAM_QAM_BOTTOM_SPACE * scale - clip.bottom();
            let (cold, _, _) = frame(&mut view, scroll, true, true, vec![]);
            assert!(cold.is_none(), "old geometry must not accept confirm");
            let (neutral, _, rect) = frame(&mut view, scroll, true, false, vec![]);
            assert!(neutral.is_none());
            let rect = rect.expect("tail Back receives actual native focus");
            assert!(clip.contains_rect(rect));
            let intent = if pointer {
                let at = rect.center();
                let event = |pressed| Event::PointerButton {
                    pos: at, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                };
                assert!(frame(&mut view, scroll, false, false, vec![Event::PointerMoved(at), event(true)]).0.is_none());
                frame(&mut view, scroll, false, false, vec![event(false)]).0
            } else {
                frame(&mut view, scroll, true, true, vec![]).0
            };
            assert!(matches!(intent, Some(Intent::Exit(pos)) if pos == origin()));
        }
    }

    #[test]
    fn w52_qam_group_view_long_plain_multilingual_title_wraps_without_fake_action() {
        let title="多语言 Norsk déjà vu información русский ".repeat(12);
        for scale in [1.0,1.25,1.42,1.5] {
            let ctx=Context::default();ui::install_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(250.0,620.0));let theme=Theme::daylight();
            let mut v=View::default();let s=scope(1);v.observe(Some(s),Access::Ready,origin());
            let ticket=load(&mut v);let current=page(ticket.read(),title.trim());v.complete(ticket,Ok(&current));
            let mut focus=Focus::default();let mut extent=0.0;
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                let body=clipped_child(ui,screen,screen);
                focus.begin(&body,None,false);
                let mut rows=DrawerRows{ui:&body,theme:&theme,focus:&mut focus,clip:screen,span:Rangef::new(12.0,238.0),
                    y:12.0,s:scale,active:true,place:Place::Page,open_style:true};
                assert!(v.draw(&mut rows,None,FrameInput{scope:s,access:Access::Ready,foreground:true,neutral:true,back:false,scroll:0.0},Some(&current)).is_none());
                extent=rows.y;
            });
            textures.finish(&mut out);
            assert!(extent>100.0);
            assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)
                if text.galley.job.text==title.trim() && !text.galley.elided)));
            assert!(!out.platform_output.commands.iter().any(|c|matches!(c,egui::OutputCommand::CopyText(_))));
        }
    }


    struct ReaderFrame {
        intent: Option<Intent>,
        end: f32,
        focus: Option<(Id, Rect)>,
        has_response: bool,
        moved: bool,
        footer_select: bool,
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    struct NativeReaderFrames {
        ctx: Context,
        drawer: super::super::super::QuickAccess,
        textures: crate::test_textures::FrameTextures,
        theme: Theme,
        clip: Rect,
        scale: f32,
        scroll: f32,
    }

    impl NativeReaderFrames {
        fn new(scale: f32, height: f32) -> Self {
            use super::super::super::{QuickAccess, Section};
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            let mut drawer = QuickAccess::new(1.0, Section::System);
            drawer.steam_mode = true;
            drawer.help_active = true;
            // The reader is a real discussion subpage, not the Help root.
            // Exercise the production footer's current-pass widget path.
            drawer.group_visit.open(origin());
            Self { ctx, drawer, textures: Default::default(), theme: Theme::daylight(),
                clip: Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, height)), scale, scroll: 0.0 }
        }

        fn focus(&mut self, id: Id) {
            self.drawer.active_focus_mut().current = Some(id);
        }

        fn apply(&mut self, position: Position) {
            position.apply(&mut self.drawer.help_state);
            self.scroll = self.drawer.help_state.scroll.pos;
        }

        fn frame(&mut self, view: &mut View, page: Option<&Page>,
            dir: Option<crate::bigpicture::focus::Dir>, press: bool, events: Vec<Event>,
        ) -> ReaderFrame {
            self.frame_with_back(view, page, dir, press, false, events)
        }

        fn frame_with_back(&mut self, view: &mut View, page: Option<&Page>,
            dir: Option<crate::bigpicture::focus::Dir>, press: bool, back: bool, events: Vec<Event>,
        ) -> ReaderFrame {
            self.frame_on_surface(view, page, dir, press, back, true, events)
        }

        fn frame_on_surface(&mut self, view: &mut View, page: Option<&Page>,
            dir: Option<crate::bigpicture::focus::Dir>, press: bool, back: bool, foreground: bool,
            events: Vec<Event>,
        ) -> ReaderFrame {
            let scope = view.scope.unwrap();
            let ctx = self.ctx.clone();
            let clip = self.clip;
            let mut result = ReaderFrame { intent: None, end: 0.0, focus: None,
                has_response: false, moved: false, footer_select: false, shapes: Vec::new() };
            let mut output = ctx.run_ui(RawInput {
                events, focused: true, screen_rect: Some(clip), ..Default::default()
            }, |ui| {
                let body = clipped_child(ui, clip, clip);
                let focus = self.drawer.active_focus_mut();
                focus.begin_drawer(&body, dir, press, |_| false, false);
                let mut rows = DrawerRows { ui: &body, theme: &self.theme, focus, clip,
                    span: clip.x_range(), y: clip.top() + 8.0 - self.scroll, s: self.scale,
                    place: Place::Page, active: true, open_style: true };
                result.intent = view.draw(&mut rows, None, FrameInput { scope, access: Access::Ready,
                    foreground, neutral: !press && !back, back, scroll: self.scroll }, page);
                result.end = rows.y;
                let back = view.action_id(Action::Back);
                rows.focus.end(&[back], back);
                result.focus = rows.focus.current.zip(rows.focus.focused().map(|(rect, _)| rect));
                result.has_response = result.focus.is_some_and(|(id, _)| {
                    ctx.viewport(|viewport| viewport.this_pass.widgets.get(id).is_some())
                });
                result.moved = rows.focus.moved;
                self.drawer.record_footer_focus(&body, clip, clip, foreground);
                result.footer_select = self.drawer.footer_witness.is_some();
            });
            self.textures.finish(&mut output);
            assert!(!output.platform_output.commands.iter().any(|c| matches!(c,
                egui::OutputCommand::CopyText(_) | egui::OutputCommand::OpenUrl(_))));
            result.shapes = output.shapes;
            result
        }

        fn reveal(&mut self, frame: &ReaderFrame) {
            use crate::bigpicture::focus::Scroller;
            let (_, rect) = frame.focus.expect("reading order supplies focused geometry");
            let mut scroll = Scroller::default();
            scroll.target = self.scroll;
            scroll.reveal(rect.top() - self.clip.top() + self.scroll,
                rect.bottom() - self.clip.top() + self.scroll, self.clip.height(), 42.0);
            scroll.clamp(frame.end - self.clip.top() + self.scroll + 16.0, self.clip.height());
            self.scroll = scroll.target;
        }
    }

    fn sampled_ink(frame: &ReaderFrame, wanted: &str, seen: &mut Vec<bool>) -> f32 {
        let mut height = 0.0_f32;
        for shape in &frame.shapes {
            let egui::Shape::Text(text) = &shape.shape else { continue };
            if text.galley.job.text != wanted { continue; }
            assert!(!text.galley.elided);
            height = height.max(text.galley.size().y);
            if seen.is_empty() { seen.resize(text.galley.rows.len(), false); }
            assert_eq!(seen.len(), text.galley.rows.len());
            for (covered, row) in seen.iter_mut().zip(&text.galley.rows) {
                let rect = row.rect().translate(text.pos.to_vec2());
                *covered |= rect.top() >= shape.clip_rect.top() - 0.1
                    && rect.bottom() <= shape.clip_rect.bottom() + 0.1;
            }
        }
        height
    }

    fn empty_receipt(read: Read, title: &str, body: &str) -> Result<Page, Failure> {
        let (paging, contents) = if let Some(id) = read.topic() {
            let id = id.get();
            ("commentthread_paging", format!(r#"<div class="forum_op" id="forum_op_{id}">
                <a class="forum_op_author">Synthetic author</a>
                <div class="topic" id="forum_op_topic_{id}">{title}</div>
                <div class="content" id="forum_op_content_{id}">{body}</div></div>
                <div class="commentthread_comments" id="sample_posts"></div>"#))
        } else { ("forum_paging_summary", "<div class=\"forum_topics\"></div>".to_owned()) };
        let html = format!(r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
            <div class="{paging}"><span id="p_pagestart">0</span><span id="p_pageend">0</span>
            <span id="p_pagetotal">0</span></div>{contents}"#);
        parse_response(read, ResponseEvidence { status: 200, final_url: &read.url(), redirected: false }, &html)
    }

    #[test]
    fn w53_qam_discussion_long_post_reveals_by_dpad_and_post_anchor_never_publishes_select() {
        use crate::bigpicture::focus::Dir;
        let title = "MMMMMMMMMMMMMM \u{591a}\u{8bed}\u{8a00} Caf\u{e9} WWWWWW ".repeat(17);
        let title = title.trim();
        let topic = TopicId::new(42).unwrap();
        for language in ["english", "schinese"] {
            let s = Scope { language: Language::from_steam(language).unwrap(), ..scope(1) };
            let word = if language == "schinese" { "\u{8bed}\u{8a00}\u{5bfc}\u{822a}" } else { "reader navigation" };
            let body = (0..120).map(|i| format!("{i:03} {word} keep every visible line in sequence "))
                .collect::<String>();
            let body = body.trim();
            for scale in [1.0, 1.42, 1.5] {
                for in_thread in [false, true] {
                    let mut view = View::default();
                    view.observe_from(Some(s), Access::Ready, origin(), in_thread.then_some(topic));
                    let ticket = load(&mut view);
                    let page = if in_thread { empty_receipt(ticket.read(), title, body).unwrap() }
                        else { page(ticket.read(), title) };
                    assert!(view.complete(ticket, Ok(&page)).is_some());
                    let mut frames = NativeReaderFrames::new(scale, 300.0);
                    let back = view.action_id(Action::Back);
                    let post = view.post_id(0);
                    let tail = view.action_id(if in_thread { Action::ThreadEndBack } else { Action::Topic(topic) });
                    frames.focus(back);
                    let first = frames.frame(&mut view, Some(&page), None, false, vec![]);
                    assert!(first.has_response && first.footer_select, "visible Back is the positive Select control");
                    let mut titles = Vec::new();
                    let mut lines = Vec::new();
                    let mut post_height = 0.0_f32;
                    let mut visited = std::collections::HashSet::new();
                    let mut checked_post = false;
                    let mut reached_tail = false;
                    for _ in 0..128 {
                        let step = frames.frame(&mut view, Some(&page), Some(Dir::Down), false, vec![]);
                        assert!(step.intent.is_none());
                        frames.reveal(&step);
                        let painted = frames.frame(&mut view, Some(&page), None, false, vec![]);
                        let (id, rect) = painted.focus.expect("real D-pad focus");
                        assert_ne!(id, back);
                        assert!(visited.insert(id), "D-pad repeated or skipped the usable reading route");
                        assert!(frames.clip.expand(0.1).contains_rect(rect));
                        if id == tail {
                            assert!(painted.has_response && painted.footer_select);
                            reached_tail = true;
                            break;
                        }
                        if in_thread && id == view.action_id(Action::Fold(0)) {
                            assert!(painted.has_response && painted.footer_select, "only the new fold control is actionable");
                        } else {
                            assert!(!painted.has_response && !painted.footer_select);
                        }
                        sampled_ink(&painted, title, &mut titles);
                        post_height = post_height.max(sampled_ink(&painted, body, &mut lines));
                        if in_thread && id == post {
                            checked_post = true;
                            let pressed = frames.frame(&mut view, Some(&page), None, true, vec![]);
                            assert!(pressed.intent.is_none() && !pressed.footer_select && !pressed.moved);
                            let at = rect.center();
                            let pointer = |pressed| Event::PointerButton { pos: at, pressed,
                                button: PointerButton::Primary, modifiers: Modifiers::NONE };
                            let down = frames.frame(&mut view, Some(&page), None, false,
                                vec![Event::PointerMoved(at), pointer(true)]);
                            let up = frames.frame(&mut view, Some(&page), None, false, vec![pointer(false)]);
                            assert!(down.intent.is_none() && up.intent.is_none());
                            assert_eq!(up.focus.map(|(id,_)| id), Some(post));
                            assert!(!up.has_response && !up.footer_select);
                        }
                    }
                    assert!(reached_tail);
                    assert!(!titles.is_empty() && titles.iter().all(|seen| *seen), "every title line was revealed");
                    if in_thread {
                        assert!(checked_post && post_height > 1500.0);
                        assert!(!lines.is_empty() && lines.iter().all(|seen| *seen), "every post line was revealed");
                    }
                }
            }
        }
    }

    #[test]
    fn w53_qam_discussion_inert_link_keeps_cjk_surrounding_text() {
        let topic = TopicId::new(42).unwrap();
        let title = "说明【HTTP://example.invalid/topic】继续核对设备离线模式和启动说明";
        let op = "先设为离线&#65288;https://example.invalid/guide&#xFF09;再重试。 Please restart the offline reader.";
        let reply = "次に「www.example.invalid/guide」を閉じて再確認してください。";
        let want = [
            "说明【[link]】继续核对设备离线模式和启动说明",
            "先设为离线（[link]）再重试。 Please restart the offline reader.",
            "次に「[link]」を閉じて再確認してください。",
        ];
        for scale in [1.42, 1.5] {
            let mut view = View::default();
            view.observe_from(Some(scope(1)), Access::Ready, origin(), Some(topic));
            let ticket = load(&mut view);
            let page = paged_thread_with(ticket.read(), 1, title, op, |_| reply.to_owned());
            let mut frames = NativeReaderFrames::new(scale, 220.0);
            frames.clip.max.x = 175.0;
            frames.apply(view.complete(ticket, Ok(&page)).unwrap());
            let top = frames.frame(&mut view, Some(&page), None, false, vec![]);
            let (id, back_rect) = top.focus.expect("Back remains in the narrow reading order");
            assert_eq!(id, view.action_id(Action::Back));
            let top_scroll = frames.scroll;
            // The wrapped header can leave Back outside the short clip. Reveal
            // it through the same scroller before demanding a positive witness.
            if !frames.clip.contains_rect(back_rect) {
                assert!(!top.footer_select);
                frames.reveal(&top);
            }
            let first = frames.frame(&mut view, Some(&page), None, false, vec![]);
            let (id, back_rect) = first.focus.expect("current Back geometry after reveal");
            assert_eq!(id, view.action_id(Action::Back));
            assert!(frames.clip.contains_rect(back_rect) && first.has_response);
            assert!(first.footer_select);

            // Still sample the entire title and body, starting at scroll zero.
            frames.scroll = top_scroll;
            let post = view.post_id(1);
            frames.focus(post);
            let mut ink = [Vec::new(), Vec::new(), Vec::new()];
            let mut read_only_checked = false;
            while frames.scroll <= top.end {
                let step = frames.frame(&mut view, Some(&page), None, false, vec![]);
                assert!(step.intent.is_none());
                assert!(step.shapes.iter().all(|shape| !matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text.contains("example.invalid"))));
                for (wanted, covered) in want.iter().zip(&mut ink) {
                    sampled_ink(&step, wanted, covered);
                }
                if !read_only_checked && let Some((id, rect)) = step.focus
                    && id == post && frames.clip.contains_rect(rect)
                {
                    let at = rect.center();
                    let pointer = |pressed| Event::PointerButton { pos: at, pressed,
                        button: PointerButton::Primary, modifiers: Modifiers::NONE };
                    let confirm = frames.frame(&mut view, Some(&page), None, true, vec![]);
                    let down = frames.frame(&mut view, Some(&page), None, false,
                        vec![Event::PointerMoved(at), pointer(true)]);
                    let up = frames.frame(&mut view, Some(&page), None, false, vec![pointer(false)]);
                    for step in [step, confirm, down, up] {
                        assert!(step.intent.is_none() && !step.has_response && !step.footer_select);
                    }
                    read_only_checked = true;
                }
                frames.scroll += 80.0;
            }
            assert!(read_only_checked);
            assert!(ink.iter().all(|rows| rows.len() > 1 && rows.iter().all(|row| *row)));
        }
    }

    #[test]
    fn w53_qam_discussion_later_reply_receipt_reveals_first_unread_page_row() {
        let topic = TopicId::new(42).unwrap();
        let s = Scope { language: Language::from_steam("schinese").unwrap(), ..scope(1) };
        let op = "先保持离线。 This mixed-language original post remains accessible. ".repeat(85);
        let reply = |n| format!("第{n}条回复 starts here.");
        let title = "Offline paging fixture";
        let read2 = Read::thread(topic, 2, s.language).unwrap();
        let read3 = Read::thread(topic, 3, s.language).unwrap();
        let page2 = paged_thread_with(read2, 31, title, &op, reply);
        let page3 = paged_thread_with(read3, 31, title, &op, reply);
        for scale in [1.0, 1.42, 1.5] {
            let mut view = View::default();
            view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
            let first = load(&mut view);
            let page1 = paged_thread_with(first.read(), 31, title, &op, reply);
            let initial = view.complete(first, Ok(&page1)).unwrap();
            assert!(initial == view.home_position());
            let mut frames = NativeReaderFrames::new(scale, 260.0);
            frames.apply(initial);
            let top = frames.frame(&mut view, Some(&page1), None, false, vec![]);
            assert!(top.intent.is_none() && top.footer_select && top.end > frames.clip.bottom());
            assert!(top.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == title)));

            // Arm and activate the real native Next control at the end of page one.
            frames.scroll = top.end - frames.clip.bottom() + 12.0;
            frames.focus(view.action_id(Action::Page(read2)));
            let next = frames.frame(&mut view, Some(&page1), None, false, vec![]);
            assert!(next.footer_select && next.intent.is_none());
            let Some(Intent::Read { ticket: waiting, landing }) =
                frames.frame(&mut view, Some(&page1), None, true, vec![]).intent
            else { panic!("native Next requests only the adjacent page") };
            assert_eq!(waiting.read(), read2);
            frames.apply(landing);
            assert!(frames.frame(&mut view, None, None, false, vec![]).intent.is_none());
            assert!(view.reply_landing.is_none());

            let wrong = view.complete(waiting, Ok(&page3)).unwrap();
            assert_eq!(wrong.focus, view.action_id(Action::Retry));
            frames.apply(wrong);
            let failed = frames.frame(&mut view, None, None, false, vec![]);
            assert!(failed.intent.is_none() && view.reply_landing.is_none());
            frames.scroll = (failed.end - frames.clip.bottom() + 12.0).max(0.0);
            frames.focus(wrong.focus);
            assert!(frames.frame(&mut view, None, None, false, vec![]).footer_select);
            let Some(Intent::Read { ticket: retry, landing }) =
                frames.frame(&mut view, None, None, true, vec![]).intent
            else { panic!("native Retry requests the exact outstanding page") };
            assert_eq!(retry.read(), read2);
            frames.apply(landing);
            assert!(view.complete(waiting, Ok(&page2)).is_none());

            for (target, page, number, requested) in [
                (read2, &page2, 16, Some(retry)), (read3, &page3, 31, None),
            ] {
                let ticket = if let Some(ticket) = requested { ticket } else {
                    let previous = frames.frame(&mut view, Some(&page2), None, false, vec![]);
                    frames.scroll += previous.end - frames.clip.bottom() + 12.0;
                    frames.focus(view.action_id(Action::Page(target)));
                    assert!(frames.frame(&mut view, Some(&page2), None, false, vec![]).footer_select);
                    let Some(Intent::Read { ticket: next, landing }) =
                        frames.frame(&mut view, Some(&page2), None, true, vec![]).intent
                    else { panic!("native Next from page two") };
                    assert_eq!(next.read(), read3);
                    frames.apply(landing);
                    next
                };
                assert!(view.complete(ticket, Ok(page)).is_some());
                let receipt = frames.frame(&mut view, Some(page), None, false, vec![]);
                let Some(Intent::Reveal(position)) = receipt.intent else { panic!("exact receipt reveals its first row") };
                assert_eq!(position.focus, view.post_id(1));
                assert!(view.post_collapsed(target, 0), "the repeated long original defaults to folded");
                frames.apply(position);
                let landed = frames.frame(&mut view, Some(page), None, false, vec![]);
                assert!(landed.intent.is_none() && !landed.has_response && !landed.footer_select);
                let (id, rect) = landed.focus.unwrap();
                assert_eq!(id, view.post_id(1));
                assert!(frames.clip.expand(0.1).contains_rect(rect));
                let label = format!("{} {number}", t!("Reply"));
                assert!(landed.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == label && shape.clip_rect.intersects(rect))));
                assert!(view.complete(ticket, Ok(page)).is_none());
            }

            // A previously revealed visit cannot receive another identity's late result.
            let pending = read_intent(view.accept(Action::Page(read2), frames.scroll, Some(&page3)));
            view.observe_from(Some(Scope { authorization_epoch: 2, ..s }), Access::Ready, origin(), Some(topic));
            assert!(view.complete(pending, Ok(&page2)).is_none());
            assert!(view.reply_landing.is_none());

            // Both orders are safe: host processes B ahead of poll, and the
            // reader also prioritizes B over an already staged landing.
            for delivered in [false, true] {
                let mut back_view = View::default();
                back_view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
                let start = load(&mut back_view);
                assert!(back_view.complete(start, Ok(&page1)).is_some());
                let waiting = read_intent(back_view.accept(Action::Page(read2), 0.0, Some(&page1)));
                if delivered { assert!(back_view.complete(waiting, Ok(&page2)).is_some()); }
                frames.apply(back_view.home_position());
                let ended = frames.frame_with_back(&mut back_view, delivered.then_some(&page2),
                    None, false, true, vec![]);
                assert!(matches!(ended.intent, Some(Intent::Exit(pos)) if pos == origin()));
                assert!(back_view.complete(waiting, Ok(&page2)).is_none());
                assert!(back_view.reply_landing.is_none());
            }
        }
    }


    fn fold_row(frames: &mut NativeReaderFrames, view: &mut View, page: &Page, id: Id) -> Rect {
        frames.focus(id);
        let layout = frames.frame(view, Some(page), None, false, vec![]);
        let (focused, rect) = layout.focus.expect("fold control registers actual geometry");
        assert_eq!(focused, id);
        frames.scroll = (frames.scroll + rect.top() - frames.clip.top() - 18.0).max(0.0);
        let neutral = frames.frame(view, Some(page), None, false, vec![]);
        let (focused, rect) = neutral.focus.expect("fresh fully painted control");
        assert_eq!(focused, id);
        assert!(neutral.intent.is_none() && neutral.has_response && neutral.footer_select);
        assert!(frames.clip.contains_rect(rect));
        rect
    }

    #[test]
    fn m30a_group_board_long_post_fold_preserves_current_anchor() {
        for language in ["english", "schinese"] {
            let s = Scope { language: Language::from_steam(language).unwrap(), ..scope(1) };
            let word = if language == "schinese" { "\u{9605}\u{8bfb}\u{6b63}\u{6587}" } else { "Read the synthetic post" };
            let body = (0..90).map(|i| format!("{word} {i:03} ")).collect::<String>();
            let topic = TopicId::new(42).unwrap();
            for scale in [1.0, 1.42, 1.5] {
                let mut view = View::default();
                view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
                let ticket = load(&mut view);
                let page = paged_thread_with(ticket.read(), 2, "Fold fixture", body.trim(), |_| "Short reply.".to_owned());
                let mut frames = NativeReaderFrames::new(scale, 260.0);
                frames.apply(view.complete(ticket, Ok(&page)).unwrap());
                let id = view.action_id(Action::Fold(0));
                let body_anchor = view.post_id(0).with("body").with(0usize);
                let rect = fold_row(&mut frames, &mut view, &page, id);
                let expanded = frames.frame(&mut view, Some(&page), None, false, vec![]);
                assert!(frames.drawer.active_focus_mut().exists(body_anchor));
                assert!(!frames.drawer.active_focus_mut().exists(view.action_id(Action::Fold(1))),
                    "short reply never exposes a fold control");
                assert!(expanded.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == body.trim() && !text.galley.elided)));

                // Clipping the row rejects Confirm even though it remains in focus order.
                let scroll = frames.scroll;
                frames.scroll += rect.center().y - frames.clip.top();
                let clipped = frames.frame(&mut view, Some(&page), None, false, vec![]);
                let (focused, clipped_rect) = clipped.focus.expect("clipped Fold stays in reading order");
                assert_eq!(focused, id);
                assert!(frames.clip.intersects(clipped_rect) && !frames.clip.contains_rect(clipped_rect));
                assert!(!clipped.has_response);
                assert!(!clipped.footer_select);
                assert!(frames.frame(&mut view, Some(&page), None, true, vec![]).intent.is_none());
                frames.scroll = scroll;
                assert!(frames.frame(&mut view, Some(&page), None, true, vec![]).intent.is_none());
                let rect = fold_row(&mut frames, &mut view, &page, id);

                // Actual pointer down + release on the fully painted native action.
                let at = rect.center();
                let pointer = |pressed| Event::PointerButton { pos: at, pressed, button: PointerButton::Primary,
                    modifiers: Modifiers::NONE };
                assert!(frames.frame(&mut view, Some(&page), None, false,
                    vec![Event::PointerMoved(at), pointer(true)]).intent.is_none());
                let Some(Intent::Reveal(pos)) = frames.frame(&mut view, Some(&page), None, false,
                    vec![pointer(false)]).intent
                else { panic!("fold is local navigation, never Read") };
                assert_eq!(pos.focus, id);
                assert_eq!(pos.scroll, frames.scroll);
                frames.apply(pos);
                let folded = frames.frame(&mut view, Some(&page), None, false, vec![]);
                assert_eq!(folded.focus.map(|(id, _)| id), Some(id));
                assert!(folded.footer_select && folded.end < expanded.end);
                assert!(!frames.drawer.active_focus_mut().exists(body_anchor));
                assert!(folded.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == body.trim()
                    && text.galley.elided && text.galley.rows.len() <= 3)));

                let Some(Intent::Reveal(pos)) = frames.frame(&mut view, Some(&page), None, true, vec![]).intent
                else { panic!("fresh native Confirm expands in place") };
                frames.apply(pos);
                let full = frames.frame(&mut view, Some(&page), None, true, vec![]);
                assert!(full.intent.is_none() && frames.drawer.active_focus_mut().exists(body_anchor));
                assert_eq!(full.focus.map(|(id, _)| id), Some(id));
                assert!(matches!(view.status, Status::Ready(read) if read == ticket.read()));
                assert_eq!(view.attempt, ticket.attempt());
            }
        }
    }

    #[test]
    fn m30a_group_board_fold_cannot_cross_page_or_access_epoch() {
        for language in ["english", "schinese"] {
            let s = Scope { language: Language::from_steam(language).unwrap(), ..scope(1) };
            let (title, first_line, next_line) = if language == "schinese" {
                ("\u{516c}\u{544a}\u{677f}", "\u{9996}\u{9875}\u{56de}\u{590d} ", "\u{540e}\u{9875}\u{56de}\u{590d} ")
            } else { ("Notice board", "First-page reply ", "Later-page reply ") };
            let op = "Long original; always readable on demand. ".repeat(65);
            let topic = TopicId::new(42).unwrap();
            for scale in [1.0, 1.42, 1.5] {
                let mut view = View::default();
                view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
                let old = load(&mut view);
                let page1 = paged_thread_with(old.read(), 17, title, op.trim(), |n|
                    if n == 1 { first_line.repeat(95) } else { "Short reply.".to_owned() });
                let mut frames = NativeReaderFrames::new(scale, 260.0);
                frames.apply(view.complete(old, Ok(&page1)).unwrap());
                let id1 = view.action_id(Action::Fold(1));
                fold_row(&mut frames, &mut view, &page1, id1);
                let Some(Intent::Reveal(folded)) = frames.frame(&mut view, Some(&page1), None, true, vec![]).intent
                else { panic!("long first reply folds locally"); };
                frames.apply(folded);
                assert!(view.post_collapsed(old.read(), 1));

                let end = frames.frame(&mut view, Some(&page1), None, false, vec![]).end;
                let read2 = Read::thread(topic, 2, s.language).unwrap();
                frames.scroll = (frames.scroll + end - frames.clip.bottom() + 12.0).max(0.0);
                frames.focus(view.action_id(Action::Page(read2)));
                assert!(frames.frame(&mut view, Some(&page1), None, false, vec![]).footer_select);
                let Some(Intent::Read { ticket, landing }) =
                    frames.frame(&mut view, Some(&page1), None, true, vec![]).intent
                else { panic!("explicit Next starts only page two"); };
                frames.apply(landing);
                assert_eq!(ticket.read(), read2);
                assert!(view.complete(old, Ok(&page1)).is_none());
                let page2 = paged_thread_with(read2, 17, title, op.trim(), |n|
                    if n == 16 { next_line.repeat(95) } else { "Short second reply.".to_owned() });
                frames.apply(view.complete(ticket, Ok(&page2)).unwrap());
                let Some(Intent::Reveal(first_reply)) =
                    frames.frame(&mut view, Some(&page2), None, false, vec![]).intent
                else { panic!("M29ZW exact first reply landing remains"); };
                assert_eq!(first_reply.focus, view.post_id(1));
                frames.apply(first_reply);
                let id2 = view.action_id(Action::Fold(1));
                assert_ne!(id1, id2);
                assert!(view.post_collapsed(read2, 0) && !view.post_collapsed(read2, 1));
                let original2 = view.action_id(Action::Fold(0));
                fold_row(&mut frames, &mut view, &page2, original2);
                let preview = frames.frame(&mut view, Some(&page2), None, false, vec![]);
                assert!(preview.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == op.trim()
                    && text.galley.elided && text.galley.rows.len() <= 3)));
                let Some(Intent::Reveal(unfolded)) =
                    frames.frame(&mut view, Some(&page2), None, true, vec![]).intent
                else { panic!("later-page original can still be read in full"); };
                assert_eq!(unfolded.focus, original2);
                assert!(!view.post_collapsed(read2, 0));
                frames.apply(unfolded);
                assert_eq!(view.attempt, ticket.attempt());

                let at = fold_row(&mut frames, &mut view, &page2, id2).center();
                let pointer = |pressed| Event::PointerButton { pos: at, pressed, button: PointerButton::Primary,
                    modifiers: Modifiers::NONE };
                assert!(frames.frame(&mut view, Some(&page2), None, false,
                    vec![Event::PointerMoved(at), pointer(true)]).intent.is_none());
                assert!(frames.frame_on_surface(&mut view, Some(&page2), None, false, false, false, vec![]).intent.is_none());
                assert!(frames.frame(&mut view, Some(&page2), None, false, vec![pointer(false)]).intent.is_none());
                assert!(frames.frame(&mut view, Some(&page2), None, true, vec![]).intent.is_none());
                assert!(!view.post_collapsed(read2, 1));
                fold_row(&mut frames, &mut view, &page2, id2);

                // Authority advances with a held Confirm; old receipts and rows cannot revive.
                let next_scope = Scope { authorization_epoch: 2, ..s };
                frames.apply(view.observe_from(Some(next_scope), Access::Ready, origin(), Some(topic)).unwrap());
                frames.focus(id2);
                assert!(frames.frame(&mut view, Some(&page2), None, true, vec![]).intent.is_none());
                assert!(!frames.drawer.active_focus_mut().exists(id2));
                assert!(view.complete(ticket, Ok(&page2)).is_none());
                let fresh = load(&mut view);
                let page1 = paged_thread_with(fresh.read(), 17, title, op.trim(), |_| "Short reply.".to_owned());
                frames.apply(view.complete(fresh, Ok(&page1)).unwrap());
                let id = view.action_id(Action::Fold(0));
                fold_row(&mut frames, &mut view, &page1, id);
                assert!(matches!(frames.frame_with_back(&mut view, Some(&page1), None, true, true, vec![]).intent,
                    Some(Intent::Exit(pos)) if pos == origin()));
                assert!(view.scope.is_none() && view.fold_overrides == 0);
            }
        }
    }

    #[test]
    fn w53_qam_discussion_failed_paged_read_recovers_to_page_one_and_empty_list() {
        let s = scope(1);
        let topic = TopicId::new(42).unwrap();
        let list2 = Read::list(2, s.language).unwrap();
        let thread2 = Read::thread(topic, 2, s.language).unwrap();
        for read in [list2, thread2] {
            let mut view = View::default();
            view.observe(Some(s), Access::Ready, origin());
            let hint = Bookmark { read: list2, topic, ordinal: 0, scroll: 26.0, layout: None };
            if read.topic().is_none() {
                let restored = view.restore_history(History { read, bookmark: Some(hint) });
                assert!(restored.is_some() && matches!(view.status, Status::Idle));
            } else {
                view.bookmark = Some(hint);
            }
            let failed = if read.topic().is_none() { load(&mut view) }
                else { read_intent(view.begin(read)) };
            let parsed = empty_receipt(read, "Synthetic topic", "Synthetic post");
            assert!(matches!(parsed, Err(Failure::WrongPage)));
            assert!(view.complete(failed, parsed.as_ref().map_err(|e| Problem::Parsed(*e))).is_some());
            let recover = view.action_id(Action::RecoverFirstPage);
            let mut frames = NativeReaderFrames::new(1.42, 520.0);
            frames.focus(recover);
            let cold = frames.frame(&mut view, None, None, true, vec![]);
            assert!(cold.intent.is_none(), "held Confirm cannot start a recovery read");
            frames.reveal(&cold);
            let neutral = frames.frame(&mut view, None, None, false, vec![]);
            assert!(neutral.intent.is_none() && neutral.footer_select);
            let recovered = read_intent(frames.frame(&mut view, None, None, true, vec![]).intent);
            assert_eq!(recovered.read().page(), 1);
            assert_eq!(recovered.read().topic(), read.topic());
            assert!(recovered.scope() == s);
            assert!(view.returning.is_none());
            assert_eq!(view.bookmark, read.topic().map(|_| hint));
            let empty = empty_receipt(recovered.read(), "Synthetic topic", "Synthetic post").unwrap();
            assert!(view.complete(failed, Ok(&empty)).is_none(), "late page two cannot land");
            let landing = view.complete(recovered, Ok(&empty)).unwrap();
            frames.focus(landing.focus);
            frames.scroll = landing.scroll;
            let ready = frames.frame(&mut view, Some(&empty), None, false, vec![]);
            assert!(ready.intent.is_none() && ready.footer_select);
            if read.topic().is_none() {
                assert!(ready.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.job.text == t!("No discussions"))));
                assert!(matches!(view.back(), Some(Intent::Exit(pos)) if pos == origin()));
            } else {
                assert!(matches!(view.back(), Some(Intent::Restore(_))));
                assert_eq!(view.returning, Some(hint));
            }
        }

        for failure in [Failure::LoginRequired, Failure::Blocked] {
            let mut view = View::default();
            view.observe(Some(s), Access::Ready, origin());
            let bookmark = Bookmark { read: list2, topic, ordinal: 0, scroll: 1.0, layout: None };
            view.bookmark = Some(bookmark);
            view.returning = Some(bookmark);
            let ticket = read_intent(view.begin(thread2));
            assert!(view.complete(ticket, Err(Problem::Parsed(failure))).is_some());
            assert!(view.bookmark.is_none() && view.returning.is_none());
            assert!(view.accept(Action::RecoverFirstPage, 0.0, None).is_none());
            let mut frames = NativeReaderFrames::new(1.0, 520.0);
            let recover = view.action_id(Action::RecoverFirstPage);
            frames.focus(recover);
            let painted = frames.frame(&mut view, None, None, false, vec![]);
            assert_ne!(painted.focus.map(|(id,_)| id), Some(recover));
        }
    }

    #[test]
    fn m43r_discussion_return_history_requires_current_valid_page_and_survives_reopen_without_row() {
        let scope1 = scope(1);
        let mut view = View::default();
        view.observe(Some(scope1), Access::Ready, origin());
        let first = load(&mut view);
        let page1 = paged_list(first.read(), 18, &(1..=15).collect::<Vec<_>>());
        view.complete(first, Ok(&page1)).unwrap();
        let list2 = Read::list(2, scope1.language).unwrap();
        let second = read_intent(view.accept(Action::Page(list2), 0.0, Some(&page1)));
        let page2 = paged_list(list2, 18, &[16, 17, 18]);
        view.complete(second, Ok(&page2)).unwrap();

        let original = Action::Topic(TopicId::new(17).unwrap());
        let article = read_intent(view.accept(original, 300.0, Some(&page2)));
        assert_eq!(view.history_for_pending_read().unwrap().read, list2);
        assert!(matches!(view.back(), Some(Intent::Restore(_))));
        let returning = load(&mut view);
        assert!(view.complete(article, Ok(&paged_thread(article.read(), 17))).is_none());
        let unavailable = empty_receipt(list2, "Synthetic topic", "Synthetic post");
        assert!(matches!(unavailable, Err(Failure::WrongPage)));
        let failed = view.complete(returning, unavailable.as_ref().map_err(|e| Problem::Parsed(*e))).unwrap();
        assert_eq!(failed.focus, view.action_id(Action::Retry));
        assert!(view.history_for_pending_read().is_none(), "a refuted page is not an inert reopen hint");
        let retry = read_intent(view.accept(Action::Retry, 0.0, None));
        assert_eq!(retry.read(), list2);
        assert!(view.history_for_pending_read().is_none(), "Retry is not new verification");
        let removed = paged_list(list2, 17, &[16, 18]);
        let position = view.complete(retry, Ok(&removed)).unwrap();
        assert_eq!(position.focus, view.action_id(Action::Back));
        assert!(!position.manual);
        assert!(view.accept(original, 0.0, Some(&removed)).is_none());

        // The settled list's Back row carries a valid page, with no topic
        // bookmark. Reopening again before loading must keep exactly that.
        let hint = History { read: list2, bookmark: None };
        let mut reopened = View::default();
        reopened.observe(Some(scope(2)), Access::Ready, origin());
        reopened.restore_history(hint).unwrap();
        assert!(matches!(reopened.status, Status::Idle));
        assert_eq!(reopened.history_for_pending_read(), Some(hint));
        let reload = load(&mut reopened);
        assert_eq!(reload.read(), list2);
        reopened.complete(reload, Err(Problem::TimedOut)).unwrap();
        assert_eq!(reopened.history_for_pending_read(), Some(hint));
        let retry = read_intent(reopened.accept(Action::Retry, 0.0, None));
        assert!(reopened.complete(reload, Ok(&removed)).is_none());
        assert_eq!(reopened.history_for_pending_read(), Some(hint));
        reopened.complete(retry, Err(Problem::Denied)).unwrap();
        assert!(reopened.history_for_pending_read().is_none(), "revocation retires hints");
        assert!(reopened.accept(Action::Retry, 0.0, None).is_none());
    }

    #[test]
    fn m46a_discussion_previous_restores_exact_admitted_next_and_retry_is_scoped() {
        let s = scope(1);
        let topic = TopicId::new(42).unwrap();
        let read1 = Read::thread(topic, 1, s.language).unwrap();
        let read2 = Read::thread(topic, 2, s.language).unwrap();
        let read3 = Read::thread(topic, 3, s.language).unwrap();
        let page1 = paged_thread(read1, 31);
        let page2 = paged_thread(read2, 31);
        let page3 = paged_thread(read3, 31);
        let mut view = View::default();
        view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
        let initial = load(&mut view);
        view.complete(initial, Ok(&page1)).unwrap();
        let layout = Layout { width: 330.0, height: 260.0, scale: 1.42, pixels: 1.0 };
        view.layout = Some(layout);
        let old_next = view.action_id(Action::Page(read2));
        let next2 = read_intent(view.accept(Action::Page(read2), 620.0, Some(&page1)));
        view.complete(next2, Ok(&page2)).unwrap();
        let next3 = read_intent(view.accept(Action::Page(read3), 470.0, Some(&page2)));
        view.complete(next3, Ok(&page3)).unwrap();

        let previous2 = read_intent(view.accept(Action::Page(read2), 910.0, Some(&page3)));
        assert!(view.complete(next2, Ok(&page2)).is_none());
        view.complete(previous2, Err(Problem::TimedOut)).unwrap();
        let retry = read_intent(view.accept(Action::Retry, 0.0, None));
        assert!(view.complete(previous2, Ok(&page2)).is_none());
        let restored2 = view.complete(retry, Ok(&page2)).unwrap();
        assert!(restored2 == Position::new(view.action_id(Action::Page(read3)), 470.0, true));
        assert!(view.reply_landing.is_none());

        view.layout = Some(Layout { width: 270.0, ..layout });
        let previous1 = read_intent(view.accept(Action::Page(read1), 230.0, Some(&page2)));
        let restored1 = view.complete(previous1, Ok(&page1)).unwrap();
        assert_eq!(restored1.focus, view.action_id(Action::Page(read2)));
        assert_ne!(restored1.focus, old_next);
        assert!(!restored1.manual, "reflow must reveal, not keep old pixel position");

        let next2 = read_intent(view.accept(Action::Page(read2), 250.0, Some(&page1)));
        view.complete(next2, Ok(&page2)).unwrap();
        let previous1 = read_intent(view.accept(Action::Page(read1), 0.0, Some(&page2)));
        let shortened = paged_thread(read1, 14);
        let missing = view.complete(previous1, Ok(&shortened)).unwrap();
        assert!(missing == view.home_position(), "do not land on a now-removed Next");

        let fresh = Scope { authorization_epoch: 2, ..s };
        view.observe_from(Some(fresh), Access::Ready, origin(), Some(topic));
        assert!(view.complete(previous1, Ok(&page1)).is_none());
        let fresh_start = load(&mut view);
        assert!(view.complete(fresh_start, Ok(&page1)).unwrap() == view.home_position());
    }

    #[test]
    fn m46a_discussion_native_previous_returns_to_fresh_next_after_long_read() {
        let s = scope(1);
        let topic = TopicId::new(42).unwrap();
        let read1 = Read::thread(topic, 1, s.language).unwrap();
        let read2 = Read::thread(topic, 2, s.language).unwrap();
        let mut body = String::from("Long inert URL: https://example.invalid/reader/");
        body.push_str(&"paired-segment-".repeat(28));
        body.push_str(&" continued reading paragraph".repeat(30));
        let page1 = paged_thread_with(read1, 16, "Synthetic long reader", &body, |n| format!("Reply {n}"));
        let page2 = paged_thread(read2, 16);
        for scale in [1.0, 1.42, 1.5] {
            let mut view = View::default();
            view.observe_from(Some(s), Access::Ready, origin(), Some(topic));
            let mut frames = NativeReaderFrames::new(scale, 260.0);
            frames.clip.max.x = 220.0;
            let initial = load(&mut view);
            frames.apply(view.complete(initial, Ok(&page1)).unwrap());
            let old_next = view.action_id(Action::Page(read2));
            let _ = fold_row(&mut frames, &mut view, &page1, old_next);
            let origin_scroll = frames.scroll;
            let Some(Intent::Read { ticket: next, landing }) =
                frames.frame(&mut view, Some(&page1), None, true, vec![]).intent
            else { panic!("fresh visible Next request") };
            frames.apply(landing);
            frames.apply(view.complete(next, Ok(&page2)).unwrap());
            let Some(Intent::Reveal(first_reply)) =
                frames.frame(&mut view, Some(&page2), None, false, vec![]).intent
            else { panic!("new forward page still reveals its first reply") };
            frames.apply(first_reply);
            let previous = view.action_id(Action::Page(read1));
            let _ = fold_row(&mut frames, &mut view, &page2, previous);
            let Some(Intent::Read { ticket: back, landing }) =
                frames.frame(&mut view, Some(&page2), None, true, vec![]).intent
            else { panic!("fresh visible Previous request") };
            frames.apply(landing);
            assert!(view.complete(next, Ok(&page2)).is_none());
            let restored = view.complete(back, Ok(&page1)).unwrap();
            assert_eq!(restored.scroll, origin_scroll);
            assert_eq!(restored.focus, view.action_id(Action::Page(read2)));
            assert_ne!(restored.focus, old_next);
            frames.apply(restored);
            let held = frames.frame(&mut view, Some(&page1), None, true, vec![]);
            assert!(held.intent.is_none(), "retired confirm must not page forward again");
            assert!(held.footer_select && held.has_response);
            assert!(held.focus.is_some_and(|(id, rect)|
                id == restored.focus && frames.clip.contains_rect(rect)));
        }
    }


    #[test]
    fn m54g_empty_board_can_only_explicitly_reload_current_root_and_retire_old_topics() {
        let s = scope(1);
        let mut view = View::default();
        assert!(view.observe(Some(s), Access::Ready, origin()).is_some());
        let first = load(&mut view);
        let empty = empty_receipt(first.read(), "Synthetic", "Offline").unwrap();
        assert!(view.complete(first, Ok(&empty)).is_some());
        let attempt = view.attempt;
        assert!(view.accept(Action::Retry, 0.0, None).is_none());
        assert!(view.accept(Action::Load, 0.0, Some(&empty)).is_none());
        let foreign = empty_receipt(Read::root(Language::from_steam("schinese").unwrap()), "Synthetic", "Offline").unwrap();
        assert!(view.accept(Action::Retry, 0.0, Some(&foreign)).is_none());
        assert_eq!(view.attempt, attempt);
        let reload = read_intent(view.accept(Action::Retry, 14.0, Some(&empty)));
        assert_eq!(reload.read(), first.read());
        assert_ne!(reload.attempt(), first.attempt());
        assert!(view.accept(Action::Retry, 0.0, Some(&empty)).is_none()); // waiting, no double send
        assert!(view.complete(first, Ok(&empty)).is_none());
        let filled = paged_list(reload.read(), 2, &[42, 43]);
        assert!(view.complete(reload, Ok(&filled)).is_some());
        assert!(view.accept(Action::Retry, 0.0, Some(&filled)).is_none());
        let topic42 = TopicId::new(42).unwrap();
        let topic43 = TopicId::new(43).unwrap();
        let opened = read_intent(view.accept(Action::Topic(topic42), 44.0, Some(&filled)));
        let first_thread = paged_thread_with(opened.read(), 16, "主题 forty-two", "https://example.invalid/long/", |i| format!("Synthetic {i}"));
        assert!(view.complete(opened, Ok(&first_thread)).is_some());
        // Later reply page then deletion: only the current receipt may
        // determine its first unread landing. Back always retains topic 42.
        let next = read_intent(view.accept(Action::Page(Read::thread(topic42,2,s.language).unwrap()), 123.0, Some(&first_thread)));
        let Err(deleted_tail) = empty_receipt(next.read(), "Synthetic", "Offline") else { panic!("deleted tail is not valid"); };
        assert!(view.complete(next, Err(Problem::Parsed(deleted_tail))).is_some());
        assert!(view.accept(Action::Retry, 0.0, Some(&empty)).is_some()); // real failed-page retry, not empty-root restart
        assert!(matches!(view.back(),Some(Intent::Restore(_))));
        let returned = load(&mut view);
        let moved = paged_list(returned.read(), 2, &[43, 42]);
        assert!(view.complete(next,Ok(&first_thread)).is_none());
        let position = view.complete(returned,Ok(&moved)).unwrap();
        assert_eq!(position.focus,view.action_id(Action::Topic(topic42)));
        assert!(!position.manual,"reordered row uses its live reveal rather than old scroll ordinal");
        let new_topic=read_intent(view.accept(Action::Topic(topic43),37.0,Some(&moved)));
        assert!(view.complete(opened,Ok(&first_thread)).is_none());
        let new_thread=paged_thread(new_topic.read(),1);
        assert!(view.complete(new_topic,Ok(&new_thread)).is_some());
        assert!(matches!(view.back(),Some(Intent::Restore(_))));
        let returned=load(&mut view);
        let empty_again=empty_receipt(returned.read(),"Synthetic","Offline").unwrap();
        let landing=view.complete(returned,Ok(&empty_again)).unwrap();
        assert!(landing==view.home_position(),"removed topic cannot inherit another row");
        assert!(view.returning.is_none()&&view.bookmark.is_none());
        let reload2=read_intent(view.accept(Action::Retry,0.0,Some(&empty_again)));
        assert!(view.complete(returned,Ok(&empty_again)).is_none());
        view.observe(Some(Scope{authorization_epoch:2,..s}),Access::Ready,origin());
        assert!(view.complete(reload2,Ok(&empty_again)).is_none());
        assert!(view.accept(Action::Retry,0.0,Some(&empty_again)).is_none());
    }

    #[test]
    fn m54g_empty_board_native_reload_needs_current_full_neutral_after_reflow() {
        for scale in [1.0, 1.42, 1.5] {
            let s=scope(1);
            let mut view=View::default();
            view.observe(Some(s),Access::Ready,origin());
            let initial=load(&mut view);
            let empty=empty_receipt(initial.read(),"Synthetic","Offline").unwrap();
            let pos=view.complete(initial,Ok(&empty)).unwrap();
            let mut frames=NativeReaderFrames::new(scale,260.0);
            frames.apply(pos);
            let first=frames.frame(&mut view,Some(&empty),None,false,vec![]);
            assert!(first.intent.is_none());
            let id=view.action_id(Action::Retry);
            frames.focus(id);
            let reveal=frames.frame(&mut view,Some(&empty),None,true,vec![]);
            assert!(reveal.intent.is_none(),"held confirm cannot activate newly focused retry");
            frames.reveal(&reveal);
            // Reflow while A is still held must retire the old rectangle.
            frames.scale = scale * 1.03;
            let reflow = frames.frame(&mut view,Some(&empty),None,true,vec![]);
            assert!(reflow.intent.is_none());
            frames.reveal(&reflow);
            let neutral=frames.frame(&mut view,Some(&empty),None,false,vec![]);
            assert!(neutral.intent.is_none()&&neutral.footer_select);
            let read=read_intent(frames.frame(&mut view,Some(&empty),None,true,vec![]).intent);
            assert_eq!(read.read(),initial.read());
            assert_ne!(read.attempt(),initial.attempt());
            assert!(view.complete(initial,Ok(&empty)).is_none());
            let latest=paged_list(read.read(),1,&[42]);
            let pos=view.complete(read,Ok(&latest)).unwrap();
            assert_ne!(view.action_id(Action::Retry),id);
            frames.apply(pos);
            let fresh=frames.frame(&mut view,Some(&latest),None,false,vec![]);
            assert!(fresh.intent.is_none());
            assert!(!fresh.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t)
                if t.galley.job.text==t!("Try again"))),"nonempty list does not expose empty-list reload");
            let exit=frames.frame_with_back(&mut view,Some(&latest),None,false,true,vec![]);
            assert!(matches!(exit.intent,Some(Intent::Exit(p)) if p==origin()));
        }
    }
    #[test]
    fn m56n_touch_reflow_returns_to_exact_topic_without_opening_inert_link() {
        let topic = TopicId::new(42).unwrap();
        let body = format!("https://example.invalid/never-open {}",
            "Synthetic article text that must stay in the reader viewport. ".repeat(34));
        for restore_old_scale in [false, true] {
            let mut view = View::default();
            view.observe(Some(scope(1)), Access::Ready, origin());
            let mut frames = NativeReaderFrames::new(1.0, 245.0);
            frames.clip.max.x = 220.0;
            let initial = load(&mut view);
            let list = paged_list(initial.read(), 8, &[35, 36, 37, 39, 42, 43, 44, 45]);
            frames.apply(view.complete(initial, Ok(&list)).unwrap());
            let topic_row = view.action_id(Action::Topic(topic));
            let _ = fold_row(&mut frames, &mut view, &list, topic_row);
            let list_scroll = frames.scroll;
            assert!(list_scroll > 0.0);
            let Some(Intent::Read { ticket, landing }) =
                frames.frame(&mut view, Some(&list), None, true, vec![]).intent
            else { panic!("controller A opens the exact visible topic") };
            assert_eq!(ticket.read().topic(), Some(topic));
            let article = empty_receipt(ticket.read(), "Synthetic zoom and touch article", &body).unwrap();
            frames.apply(landing);
            frames.apply(view.complete(ticket, Ok(&article)).unwrap());

            let tap = |pos, pressed| Event::PointerButton {
                pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
            };
            let link_text = |frames: &mut NativeReaderFrames, view: &mut View| {
                frames.scroll = 0.0;
                for _ in 0..20 {
                    let painted = frames.frame(view, Some(&article), None, false, vec![]);
                    assert!(painted.intent.is_none());
                    for shape in &painted.shapes {
                        let egui::Shape::Text(text) = &shape.shape else { continue };
                        assert!(!text.galley.job.text.contains("example.invalid"));
                        if !text.galley.job.text.starts_with("[link]") { continue; }
                        assert!(shape.clip_rect.bottom() <= frames.clip.bottom());
                        assert!(shape.clip_rect.top() >= frames.clip.top());
                        assert!(!text.galley.elided);
                        let row = text.galley.rows[0].rect().translate(text.pos.to_vec2());
                        let at = pos2(row.left() + (row.width() * 0.5).min(12.0), row.center().y);
                        if shape.clip_rect.contains(at) { return (at, text.galley.rows.len()); }
                    }
                    frames.scroll += 40.0;
                }
                panic!("actually painted inert link text in the reader body");
            };
            let (at, old_lines) = link_text(&mut frames, &mut view);
            assert!(frames.frame(&mut view, Some(&article), None, false,
                vec![Event::PointerMoved(at), tap(at, true)]).intent.is_none());
            frames.scale = 1.5;
            assert!(frames.frame(&mut view, Some(&article), None, false,
                vec![tap(at, false)]).intent.is_none(), "retire release from old layout");
            let (zoomed_at, zoomed_lines) = link_text(&mut frames, &mut view);
            assert!(zoomed_lines > old_lines, "real text reflow, not a scale flag alone");
            assert!(frames.frame(&mut view, Some(&article), None, false,
                vec![Event::PointerMoved(zoomed_at), tap(zoomed_at, true)]).intent.is_none());
            assert!(frames.frame(&mut view, Some(&article), None, false,
                vec![tap(zoomed_at, false)]).intent.is_none(), "a fresh touch stays read-only");

            if restore_old_scale {
                frames.scale = 1.0;
                assert!(frames.frame(&mut view, Some(&article), None, false, vec![]).intent.is_none());
            }
            let Some(Intent::Restore(reload)) =
                frames.frame_with_back(&mut view, Some(&article), None, false, true, vec![]).intent
            else { panic!("B returns locally to the remembered list") };
            frames.apply(reload);
            let load_row = view.action_id(Action::Load);
            let _ = fold_row(&mut frames, &mut view, &list, load_row);
            let Some(Intent::Read { ticket: list_retry, landing }) =
                frames.frame(&mut view, Some(&list), None, true, vec![]).intent
            else { panic!("only explicit current Load obtains the list ticket") };
            assert_eq!(list_retry.read(), initial.read());
            frames.apply(landing);
            let restored = view.complete(list_retry, Ok(&list)).unwrap();
            assert_eq!(restored.focus, view.action_id(Action::Topic(topic)));
            assert_ne!(restored.focus, topic_row, "the old row gesture cannot be reused");
            assert_eq!(restored.scroll, list_scroll);
            assert_eq!(restored.manual, restore_old_scale,
                "only an unchanged layout can keep the saved pixel offset");
            frames.apply(restored);
            let held = frames.frame(&mut view, Some(&list), None, true, vec![]);
            assert!(held.intent.is_none(), "old held A cannot reopen the row");
            if !restore_old_scale {
                frames.reveal(&held);
            }
            let visible = frames.frame(&mut view, Some(&list), None, false, vec![]);
            assert!(visible.focus.is_some_and(|(id, rect)| id == restored.focus && frames.clip.contains_rect(rect)));
            assert!(visible.has_response && visible.footer_select);
        }
    }


}
