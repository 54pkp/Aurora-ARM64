//! Native host of the fixed, explicit, read-only discussion visit.
//! No page is copied out of GroupBoardVisit, no poll submits a board read.
use super::{EntryScope, Visit, reader::{self, Access, FrameInput, Intent, Position, Problem}};
use super::super::{DrawerRows, Gap12};
use crate::bigpicture::system::power::{self, DiscussionLocalSession};
use client::{Client, State, hub::big_picture_topics::{Language, TopicId, ROOT_URL},
    session::{group_board::{BoardFailure, BoardStatus, GroupBoardVisit, LocalAccess, LocalGate},
        group_read_scope::GroupReadStatus}};
use std::time::{Duration, Instant, SystemTime};

const OBSERVATION_TTL: Duration = Duration::from_secs(3);
const OBSERVATION_INTERVAL: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture::quick_access) struct Identity {
    pub visit: Visit,
    pub connection: u64,
    pub wake: u64,
    pub game: Option<u32>,
    pub playing_revision: u64,
    pub game_instance: u64,
    pub pin_revision: u64,
    pub language: Language,
}
impl Identity {
    fn entry(self)->EntryScope {
        EntryScope{visit:self.visit,connection:self.connection,wake:self.wake,game:self.game,
            playing_revision:self.playing_revision,game_instance:self.game_instance,language:self.language}
    }
    fn same_origin(self, other:Self)->bool {
        // Online/offline is a truthful state change of the same origin if all
        // other generations match. A new game/connection/pin still exits.
        Self{visit:Visit{online:other.visit.online,..self.visit},..self}==other
    }
}
/// The ROOT native navigation slot may carry this inert hint, but cannot
/// hand over a view, transport receipt, authorization, or an input edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::bigpicture::quick_access) struct Resume {
    origin: Identity,
    history: reader::History,
}

impl Resume {
    fn matches(self, current: Identity) -> bool {
        let expected = self.origin;
        expected.visit.online && current.visit.online && expected.visit.owner.is_some()
            && Identity { visit: Visit { drawer: current.visit.drawer, visit: current.visit.visit,
                page: current.visit.page, ..expected.visit }, ..expected } == current
    }
}

#[derive(Clone, Copy)]
struct Clock { mono: Instant, wall: SystemTime }
impl Clock {
    fn now() -> Self { Self { mono: Instant::now(), wall: SystemTime::now() } }
    fn elapsed(self, then: Self) -> Option<Duration> {
        Some(self.mono.checked_duration_since(then.mono)?.max(self.wall.duration_since(then.wall).ok()?))
    }
}
struct Observation { since: Clock, value: DiscussionLocalSession }
struct Flight {
    started: Clock,
    abort: tokio::task::AbortHandle,
    reply: tokio::sync::oneshot::Receiver<Option<DiscussionLocalSession>>,
}
impl Drop for Flight { fn drop(&mut self) { self.abort.abort(); } }

#[derive(Default)]
struct Probe {
    sample: Option<Observation>,
    flight: Option<Flight>,
    last: Option<Clock>,
    generation: u64,
    failed: bool,
}
impl Probe {
    fn retire(&mut self) {
        self.sample = None;
        self.flight = None;
        self.last = None;
        self.failed = false;
        self.generation = self.generation.saturating_add(1);
    }
    fn fresh(&self, now: Clock) -> Option<&DiscussionLocalSession> {
        self.sample.as_ref().filter(|s| now.elapsed(s.since)
            .is_some_and(|age| age < OBSERVATION_TTL)).map(|s| &s.value)
    }
    fn observe(&mut self, value: Option<Observation>) {
        if self.sample.as_ref().map(|s| &s.value) != value.as_ref().map(|s| &s.value) {
            self.generation = self.generation.saturating_add(1);
        }
        self.failed = value.is_none();
        self.sample = value;
    }
    fn poll(&mut self, now: Clock, rt: &tokio::runtime::Runtime, ctx: &egui::Context) -> LocalGate {
        if let Some(flight) = self.flight.as_mut() {
            let started = flight.started;
            match flight.reply.try_recv() {
                Ok(value) => {
                    self.flight = None;
                    let value = value.filter(|_| now.elapsed(started)
                        .is_some_and(|age| age < OBSERVATION_TTL));
                    self.observe(value.map(|value| Observation { since: started, value }));
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    self.flight = None;
                    self.observe(None);
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if self.sample.is_some() && self.fresh(now).is_none() { self.observe(None); }
        if self.flight.is_none() && self.last.is_none_or(|last|
            now.elapsed(last).is_none_or(|age| age >= OBSERVATION_INTERVAL)) {
            let (tx, reply) = tokio::sync::oneshot::channel();
            let wake = ctx.clone();
            let task = rt.spawn(async move {
                let value = power::read_discussion_local_session().await;
                if tx.send(value).is_ok() { wake.request_repaint(); }
            });
            self.flight = Some(Flight { started: now, abort: task.abort_handle(), reply });
            self.last = Some(now);
        }
        // Only this visible visit schedules a bounded refresh. No board request.
        ctx.request_repaint_after(OBSERVATION_INTERVAL);
        match self.fresh(now) {
            Some(session) if session.is_clear() => LocalGate::Clear,
            Some(_) => LocalGate::Blocked,
            None => LocalGate::Unknown,
        }
    }
}

fn five_clear(access: LocalAccess) -> bool {
    [access.normal_visible_entry, access.family, access.pin, access.oobe, access.kiosk]
        .into_iter().all(|gate| gate == LocalGate::Clear)
}
fn access_status(state: &State, access: LocalAccess, visit: Visit, checking: bool) -> Access {
    if visit.owner.is_none() { return Access::SignIn; }
    if !visit.online || !state.online() { return Access::Offline; }
    let gates = [access.normal_visible_entry, access.family, access.pin, access.oobe, access.kiosk, access.remote_lock];
    if gates.contains(&LocalGate::Blocked) { return Access::Restricted; }
    if !five_clear(access) { return Access::Unavailable; }
    if access.remote_lock != LocalGate::Clear { return if checking { Access::Checking } else { Access::Unavailable }; }
    Access::Ready
}
fn problem(failure: BoardFailure) -> Problem {
    match failure {
        BoardFailure::Endpoint(failure) => Problem::Parsed(failure),
        BoardFailure::Admission(GroupReadStatus::Offline) => Problem::Offline,
        BoardFailure::Admission(GroupReadStatus::Expired) => Problem::TimedOut,
        BoardFailure::Admission(GroupReadStatus::Restricted | GroupReadStatus::Unknown |
            GroupReadStatus::CommunityReported | GroupReadStatus::SessionChanged) => Problem::Denied,
        _ => Problem::Rejected,
    }
}

/// One current Steam notice, not a URL or a grant to load the topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture::quick_access) struct NotificationDiscussion {
    id: u64,
    time: u64,
    topic: TopicId,
}

impl NotificationDiscussion {
    /// Only the pre-existing fixed board can be handed to this local reader.
    /// Never transport the served href or inherit its query/fragment.
    pub fn classify(notice: &model::Notification) -> Option<Option<Self>> {
        if notice.kind != 3 { return None; }
        let data = serde_json::from_str::<serde_json::Value>(&notice.data).ok()?;
        let suffix = data.get("url")?.as_str()?.trim().strip_prefix(ROOT_URL)?;
        let path = suffix.split(['?', '#']).next().unwrap_or("");
        let number = path.strip_suffix('/').unwrap_or(path);
        let topic = (!number.starts_with('0') && number.len() <= 20
            && number.bytes().all(|b| b.is_ascii_digit()))
            .then(|| number.parse::<u64>().ok().and_then(TopicId::new)).flatten();
        Some(topic.filter(|_| notice.id != 0 && notice.time != 0)
            .map(|topic| Self { id: notice.id, time: notice.time, topic }))
    }

    fn index(self, items: &[model::Notification]) -> Option<usize> {
        let mut matching = items.iter().enumerate().filter(|(_, notice)| notice.id == self.id);
        let (index, row) = matching.next()?;
        (matching.next().is_none()
            && super::super::super::steam_ui::qam::activity::matching_visible_notice(
                true, items, self.id, index).is_some()
            && Self::classify(row) == Some(Some(self))).then_some(index)
    }

    pub fn current(self, state: &State) -> Option<(u64, usize)> {
        if !state.notification_live() { return None; }
        Some((self.id, self.index(&state.notifications.as_ref()?.items)?))
    }
}

struct Active {
    ticket: reader::Ticket,
    visit: GroupBoardVisit,
    delivered: bool,
}
#[derive(Default)]
pub(in crate::bigpicture::quick_access) struct Host {
    view: reader::View,
    opener: Option<Position>,
    entry: Option<EntryScope>,
    notice: Option<NotificationDiscussion>,
    identity: Option<Identity>,
    access: Option<Access>,
    probe: Probe,
    proof_generation: u64,
    authorization_epoch: u64,
    board: Option<Active>,
    last_frame: Option<u64>,
    resume: Option<Resume>,
    view_revision: u64,
    post_anchors: Vec<egui::Id>,
}
pub(in crate::bigpicture::quick_access) enum Navigation {
    Position(Position),
    Exit(Position),
    ExitNotification { notice: Option<NotificationDiscussion>, opener: Position },
}

impl Host {
    #[cfg(test)]
    pub fn open(&mut self, opener: Position) {
        self.retire();
        self.opener = Some(opener);
    }
    pub fn open_scoped(&mut self, opener:Position, entry:EntryScope) {
        self.retire();
        self.opener=Some(opener);
        self.entry=Some(entry);
    }
    pub fn open_notification(&mut self, opener: Position, entry: EntryScope, notice: NotificationDiscussion) {
        self.open_scoped(opener, entry);
        self.notice = Some(notice);
    }
    pub fn open_with_history(&mut self, opener: Position, entry: EntryScope, resume: Option<Resume>) {
        self.open_scoped(opener, entry);
        self.resume = resume;
    }

    pub fn current_history(&self, frame: u64) -> Option<Resume> {
        let origin = self.identity?;
        if self.notice.is_some() || self.last_frame != Some(frame)
            || self.access != Some(Access::Ready) || !origin.visit.online || origin.visit.owner.is_none()
        {
            return None;
        }
        Some(Resume { origin, history: self.view.history()? })
    }

    pub fn is_notification(&self) -> bool { self.notice.is_some() }
    pub fn is_open(&self) -> bool { self.opener.is_some() }
    pub fn focus(&self) -> egui::Id { self.view.focus() }
    pub fn is_read_only_focus(&self, id: egui::Id) -> bool { self.post_anchors.contains(&id) }
    pub fn retire(&mut self) -> Option<Position> {
        let original = self.opener.take();
        self.view.close();
        self.entry = None; self.notice = None; self.identity = None; self.access = None;
        self.board = None; self.last_frame = None; self.resume = None;
        self.post_anchors.clear();
        self.probe.retire();
        original
    }
    fn post_anchor_id(scope: reader::Scope, revision: u64, ordinal: usize) -> egui::Id {
        let visit = Some((
            scope.visit.drawer,
            scope.visit.visit,
            scope.visit.page,
            scope.visit.viewport,
            scope.authorization_epoch,
        ));
        egui::Id::unique(("qam-group-reader-post", visit, revision, ordinal))
    }
    fn record_post_anchors(
        &mut self,
        scope: reader::Scope,
        thread_replies: Option<usize>,
        focus: &crate::bigpicture::focus::Focus,
    ) {
        self.post_anchors.clear();
        let Some(replies) = thread_replies else { return; };
        let start = self.view_revision.saturating_sub(4).max(1);
        let end = self.view_revision.saturating_add(16);
        let Some(revision) = (start..=end).find(|&rev| focus.exists(Self::post_anchor_id(scope, rev, 0))) else {
            return;
        };
        self.view_revision = revision;
        self.post_anchors.extend((0..=replies).map(|i| Self::post_anchor_id(scope, revision, i)));
    }
    fn exit(&mut self, position: Position, restore_notice: bool) -> Navigation {
        let notice = self.notice;
        self.retire();
        match notice {
            Some(notice) => Navigation::ExitNotification { notice: restore_notice.then_some(notice), opener: position },
            None => Navigation::Exit(position),
        }
    }
    fn navigate(&mut self, intent: Intent) -> Option<Navigation> {
        match intent {
            Intent::Restore(pos) => { self.board = None; Some(Navigation::Position(pos)) }
            Intent::Reveal(pos) => Some(Navigation::Position(pos)),
            Intent::Exit(pos) => Some(self.exit(pos, true)),
            Intent::Read { .. } => None,
        }
    }

    /// Invoked on the admitted current painted Help surface only. Known
    /// identity/permission changes retire data even before polling a reply.
    pub fn frame(&mut self, rows: &mut DrawerRows<'_>, style: Option<Gap12>,
        identity: Identity, mut access: LocalAccess, foreground: bool,
        neutral: bool, back: bool, scroll: f32, state: &State, client: &Client,
        rt: &tokio::runtime::Runtime) -> Option<Navigation> {
        let opener = self.opener?;
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let continuous = self.last_frame.is_none_or(|prior| prior == frame || prior.checked_add(1)==Some(frame));
        if !foreground || !continuous || self.notice.is_some_and(|notice| notice.current(state).is_none()) {
            return Some(self.exit(opener, false));
        }
        self.last_frame = Some(frame);
        if self.identity != Some(identity) {
            // Between the open gesture and first paint, the old entry never
            // becomes a grant for a new game, user, connection or viewport.
            let changed=self.identity.map_or_else(||self.entry.is_some_and(|entry|entry!=identity.entry()),
                |previous|!previous.same_origin(identity));
            if changed {
                return Some(self.exit(opener, false));
            }
            // Same origin losing online state displays the real offline
            // reason, with no retained board, old page, or local proof.
            self.board=None;
            self.post_anchors.clear();
            self.identity=Some(identity);
            self.probe.retire();
        }
        let transient_pass = ctx.current_pass_index() != 0 || ctx.will_discard() || rows.ui.is_sizing_pass();
        if transient_pass {
            // Transient sizing/discard/multi-pass redraws keep the open
            // discussion visit completely silent: do not exit, do not abort an
            // in-flight board, do not spawn/poll Probe, and never submit Read.
            if let Some(current) = self.access {
                let scope = reader::Scope {
                    visit: identity.visit,
                    language: identity.language,
                    authorization_epoch: self.authorization_epoch,
                };
                let clear_probe = self.probe.fresh(Clock::now()).is_some_and(DiscussionLocalSession::is_clear);
                let page = if let Some(board) = self.board.as_mut().filter(|b| b.delivered)
                    && five_clear(access) && identity.visit.online && state.online() && clear_probe
                {
                    access.remote_lock = LocalGate::Clear;
                    let ticket = board.ticket;
                    match board.visit.poll(state, ticket.attempt(), ticket.read(), access) {
                        BoardStatus::Ready(receipt) => Some(receipt),
                        _ => None,
                    }
                } else {
                    None
                };
                let _ = self.view.draw(rows, style, FrameInput {
                    scope, access: current, foreground: true, neutral: false, back: false, scroll,
                }, page);
                let thread_replies = match page {
                    Some(client::hub::big_picture_topics::Page::Thread(thread)) => Some(thread.replies.len()),
                    _ => None,
                };
                self.record_post_anchors(scope, thread_replies, rows.focus);
            }
            return None;
        }
        access.remote_lock = if five_clear(access) && identity.visit.online {
            self.probe.poll(Clock::now(), rt, &ctx)
        } else {
            if self.probe.sample.is_some() || self.probe.flight.is_some() { self.probe.retire(); }
            LocalGate::Unknown
        };
        let current = access_status(state, access, identity.visit, !self.probe.failed);
        if self.access != Some(current) || self.proof_generation != self.probe.generation {
            self.board = None;
            self.authorization_epoch = self.authorization_epoch.checked_add(1)?;
            self.proof_generation = self.probe.generation;
            self.access = Some(current);
        }
        let scope = reader::Scope { visit: identity.visit, language: identity.language,
            authorization_epoch: self.authorization_epoch };
        let mut landing = self.view.observe_from(Some(scope), current, opener, self.notice.map(|notice| notice.topic))
            .map(|pos| {
                self.view_revision = self.view_revision.saturating_add(1);
                Navigation::Position(pos)
            });
        if let Some(resume) = self.resume {
            if !resume.matches(identity) || !matches!(current, Access::Ready | Access::Checking) {
                self.resume = None;
            } else if current == Access::Ready {
                self.resume = None;
                landing = self.view.restore_history(resume.history).map(|pos| {
                    self.view_revision = self.view_revision.saturating_add(1);
                    Navigation::Position(pos)
                }).or(landing);
            }
        }
        // B is already a scoped fresh native edge. No network call; it
        // wins even when the ordinary body gate suppresses this return pass.
        if back {
            return self.view.back().and_then(|intent| {
                if matches!(intent, Intent::Restore(_)) {
                    self.view_revision = self.view_revision.saturating_add(1);
                }
                self.navigate(intent)
            }).or(landing);
        }

        let mut drop_board = false;
        let mut page = None;
        if let Some(board) = self.board.as_mut() {
            let ticket = board.ticket;
            match board.visit.poll(state, ticket.attempt(), ticket.read(), access) {
                BoardStatus::Ready(receipt) => {
                    if !board.delivered {
                        landing = self.view.complete(ticket, Ok(receipt)).map(|pos| {
                            self.view_revision = self.view_revision.saturating_add(1);
                            Navigation::Position(pos)
                        }).or(landing);
                        board.delivered = true;
                    }
                    page = Some(receipt);
                }
                BoardStatus::Pending => {}
                BoardStatus::Failed(reason) => {
                    let issue = problem(reason);
                    landing = if board.delivered { self.view.discard_page(issue) }
                        else { self.view.complete(ticket, Err(issue)) }.map(|pos| {
                            self.view_revision = self.view_revision.saturating_add(1);
                            Navigation::Position(pos)
                        }).or(landing);
                    drop_board = true;
                }
                BoardStatus::NotRequested => {
                    landing = self.view.complete(ticket, Err(Problem::Rejected)).map(|pos| {
                        self.view_revision = self.view_revision.saturating_add(1);
                        Navigation::Position(pos)
                    }).or(landing);
                    drop_board = true;
                }
            }
        }
        let intent = self.view.draw(rows, style, FrameInput {
            scope, access: current, foreground, neutral, back: false, scroll
        }, page);
        if matches!(intent, Some(Intent::Read { .. } | Intent::Restore(_))) {
            self.view_revision = self.view_revision.saturating_add(1);
        }
        let thread_replies = match page {
            Some(client::hub::big_picture_topics::Page::Thread(thread)) => Some(thread.replies.len()),
            _ => None,
        };
        self.record_post_anchors(scope, thread_replies, rows.focus);
        if drop_board { self.board = None; }
        match intent {
            Some(Intent::Read{ticket, landing: pos}) => {
                self.board = None;
                // Same current pass, exact typed ticket and local facts.
                if current == Access::Ready && ticket.scope() == scope &&
                    self.probe.fresh(Clock::now()).is_some_and(DiscussionLocalSession::is_clear) {
                    if let Some(mut visit) = GroupBoardVisit::new(state, ticket.attempt(), access) {
                        let wake = ctx.clone();
                        if client.try_read_big_picture_group(state, &mut visit, ticket.attempt(), ticket.read(),
                            access, move || wake.request_repaint()) {
                            self.board = Some(Active{ticket,visit,delivered:false});
                        }
                    }
                }
                if self.board.is_none() {
                    return self.view.complete(ticket, Err(Problem::Rejected)).map(|pos| {
                        self.view_revision = self.view_revision.saturating_add(1);
                        Navigation::Position(pos)
                    }).or(landing);
                }
                ctx.request_repaint();
                Some(Navigation::Position(pos))
            }
            Some(intent) => self.navigate(intent),
            None => landing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m24k_discussion_notice_requires_exact_current_unique_service_event() {
        let make = |id, time, url: &str| model::Notification {
            id, time, kind: 3, data: serde_json::json!({"url":url}).to_string(), ..Default::default()
        };
        let topic = make(7, 120, &format!("{ROOT_URL}42/?ctp=2#c123"));
        let neighbor = make(9, 160, &format!("{ROOT_URL}77/"));
        let key = NotificationDiscussion::classify(&topic).unwrap().unwrap();
        assert_eq!(key.topic, TopicId::new(42).unwrap());
        assert_eq!(key.index(&[topic.clone(), neighbor.clone()]), Some(0));
        assert_eq!(key.index(&[neighbor.clone(), topic.clone()]), Some(1));
        assert_eq!(key.index(&[neighbor.clone()]), None);
        assert_eq!(key.index(&[neighbor.clone(), topic.clone(), topic.clone()]), None);
        let mut long: Vec<_> = (0..514_u64).map(|i| make(1000+i, 1, &format!("{ROOT_URL}77/"))).collect();
        long.push(topic.clone());
        assert_eq!(key.index(&long), Some(514));
        for item in &mut long[..514] { item.time = 200; }
        assert_eq!(key.index(&long), None);
        long[0] = topic.clone();
        assert_eq!(key.index(&long), None);
        assert_eq!(key.index(&[make(7, 121, &format!("{ROOT_URL}42/"))]), None);
        assert_eq!(key.index(&[make(7, 120, &format!("{ROOT_URL}77/"))]), None);
        assert_eq!(NotificationDiscussion::classify(&make(7, 120, &format!("{ROOT_URL}42/extra"))), Some(None));
        assert_eq!(NotificationDiscussion::classify(&make(7, 120, "https://steamcommunity.com/app/10/discussions/0/42/")), None);
        let mut state = State::default();
        state.apply(&client::Event::Link(client::Link::Online));
        let owner = 76561197965010010;
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic-notification".into() });
        let access = std::sync::Arc::new(());
        state.apply(&client::Event::Notifications(model::Notifications { items: vec![neighbor, topic], ..Default::default() }));
        state.apply(&client::Event::NotificationAccess { owner, ticket: std::sync::Arc::downgrade(&access) });
        assert_eq!(key.current(&state), Some((7, 1)));
        drop(access);
        assert_eq!(key.current(&state), None, "premature ticket loss must invalidate the source");
    }

    #[test]
    fn w52_qam_group_host_unknown_local_source_cannot_admit() {
        let mut gates = LocalAccess { normal_visible_entry: LocalGate::Clear,
            family: LocalGate::Clear, pin: LocalGate::Clear, oobe: LocalGate::Clear,
            kiosk: LocalGate::Clear, remote_lock: LocalGate::Unknown };
        assert!(five_clear(gates));
        for gate in [LocalGate::Blocked, LocalGate::Unknown] {
            gates.family = gate;
            assert!(!five_clear(gates));
            gates.family = LocalGate::Clear;
            gates.pin = gate;
            assert!(!five_clear(gates));
            gates.pin = LocalGate::Clear;
            gates.oobe = gate;
            assert!(!five_clear(gates));
            gates.oobe = LocalGate::Clear;
            gates.kiosk = gate;
            assert!(!five_clear(gates));
            gates.kiosk = LocalGate::Clear;
        }
        let mut host=Host::default();
        let origin=Position{focus:egui::Id::new("synthetic-report"),scroll:37.0,manual:true};
        host.open(origin);
        assert!(host.is_open() && host.board.is_none());
        assert!(host.retire()==Some(origin));
        assert!(!host.is_open() && host.board.is_none() && host.probe.flight.is_none());
    }
    #[test]
    fn w52_qam_group_host_all_six_real_gates_and_offline_are_independent() {
        use client::{Event, Link};
        let mut state=State::default();
        state.apply(&Event::ConnectingScoped { attempt: 8 });
        state.apply(&Event::LoggedIn { steam_id: 76_561_198_000_074_217, account: "synthetic".into() });
        state.apply(&Event::LaunchEpoch { owner: 76_561_198_000_074_217, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        let visit = Visit { owner: Some((state.steam_id, 3)), transport: 3, drawer: 4,
            visit: 5, page: 6, viewport: egui::ViewportId::ROOT, online: true };
        let clear=LocalAccess{normal_visible_entry:LocalGate::Clear,family:LocalGate::Clear,
            pin:LocalGate::Clear,oobe:LocalGate::Clear,kiosk:LocalGate::Clear,remote_lock:LocalGate::Clear};
        assert!(access_status(&state,clear,visit,false)==Access::Ready);
        for access in [
            LocalAccess{normal_visible_entry:LocalGate::Unknown,..clear},
            LocalAccess{family:LocalGate::Unknown,..clear},
            LocalAccess{pin:LocalGate::Unknown,..clear},
            LocalAccess{oobe:LocalGate::Unknown,..clear},
            LocalAccess{kiosk:LocalGate::Unknown,..clear},
            LocalAccess{remote_lock:LocalGate::Unknown,..clear},
        ] { assert!(access_status(&state,access,visit,false)!=Access::Ready); }
        let unknown=LocalAccess{remote_lock:LocalGate::Unknown,..clear};
        assert!(access_status(&state,unknown,visit,true)==Access::Checking);
        assert!(access_status(&state,unknown,visit,false)==Access::Unavailable);
        assert!(access_status(&state,LocalAccess{remote_lock:LocalGate::Blocked,..clear},visit,false)==Access::Restricted);
        assert!(access_status(&state,clear,Visit{online:false,..visit},false)==Access::Offline);
        assert!(access_status(&state,clear,Visit{owner:None,..visit},false)==Access::SignIn);
    }
    #[test]
    fn w52_qam_group_host_entry_stamp_rejects_game_transport_and_owner_changes() {
        let visit=Visit{owner:Some((1,2)),transport:3,drawer:4,visit:5,page:6,
            viewport:egui::ViewportId::ROOT,online:true};
        let current=Identity{visit,connection:7,wake:8,game:Some(42),playing_revision:9,
            game_instance:10,pin_revision:11,language:Language::from_steam("english").unwrap()};
        let entry=current.entry();
        let offline=Identity{visit:Visit{online:false,..visit},..current};
        assert!(current.same_origin(offline));
        assert!(entry!=offline.entry());
        for changed in [Identity{game:Some(43),..current},Identity{game_instance:12,..current},
            Identity{playing_revision:12,..current},Identity{connection:12,..current},
            Identity{wake:12,..current},Identity{visit:Visit{owner:Some((1,9)),..visit},..current}]{
            assert!(!current.same_origin(changed));
            assert!(entry!=changed.entry());
        }
        assert!(!current.same_origin(Identity{pin_revision:12,..current}));
        let mut host=Host::default();
        let origin=Position{focus:egui::Id::new("synthetic-origin"),scroll:56.0,manual:true};
        host.open_scoped(origin,entry);
        assert!(host.entry==Some(entry)&&host.identity.is_none()&&host.board.is_none());
        assert!(host.retire()==Some(origin));
        assert!(host.entry.is_none()&&host.board.is_none());
    }

    #[test]
    fn w52_qam_group_host_remote_observation_clock_rollback_expires() {
        let then=Clock::now();
        let elapsed=Clock{mono:then.mono+Duration::from_secs(1),wall:then.wall+Duration::from_secs(4)};
        assert_eq!(elapsed.elapsed(then),Some(Duration::from_secs(4)));
        let rollback=Clock{mono:elapsed.mono,wall:then.wall-Duration::from_secs(1)};
        assert!(rollback.elapsed(then).is_none());
    }

    #[test]
    fn w53_qam_discussion_host_survives_egui_sizing_and_discard_pass() {
        use super::super::super::{Focus, Place, clipped_child};
        use crate::bigpicture::focus::Dir;
        use client::{Event, Link, hub::big_picture_topics::{ResponseEvidence, parse_response}};
        use egui::{Context, Rect, pos2, vec2};
        use ui::Theme;

        let mut state = State::default();
        state.apply(&Event::ConnectingScoped { attempt: 8 });
        state.apply(&Event::LoggedIn { steam_id: 76_561_198_000_074_217, account: "synthetic".into() });
        state.apply(&Event::LaunchEpoch { owner: 76_561_198_000_074_217, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(cmd_tx);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let theme = Theme::daylight();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 900.0));
        let clip = Rect::from_min_size(pos2(40.0, 40.0), vec2(360.0, 700.0));
        let visit = Visit {
            owner: Some((state.steam_id, 3)), transport: 3, drawer: 4,
            visit: 5, page: 6, viewport: egui::ViewportId::ROOT, online: true,
        };
        let identity = Identity {
            visit, connection: state.connection_attempt_floor, wake: 0, game: None,
            playing_revision: 0, game_instance: 0, pin_revision: 1,
            language: Language::from_steam("english").unwrap(),
        };
        let clear = LocalAccess {
            normal_visible_entry: LocalGate::Clear, family: LocalGate::Clear,
            pin: LocalGate::Clear, oobe: LocalGate::Clear, kiosk: LocalGate::Clear,
            remote_lock: LocalGate::Clear,
        };
        let opener = Position { focus: egui::Id::new("synthetic-opener"), scroll: 18.0, manual: true };

        // 0 = Idle, 1 = Waiting, 2 = Ready
        for phase in [0u8, 1, 2] {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut host = Host::default();
            host.open_scoped(opener, identity.entry());
            host.identity = Some(identity);
            host.access = Some(Access::Ready);
            host.authorization_epoch = 1;
            let scope = reader::Scope {
                visit: identity.visit, language: identity.language, authorization_epoch: 1,
            };
            let landing = host.view.observe(Some(scope), Access::Ready, opener).unwrap();
            host.view_revision = 1;
            focus.current = Some(landing.focus);

            if phase != 0 {
                // Walk the real Idle -> Load activation path to get a genuine Ticket.
                let mut ticket = None;
                for (step, (dir, neutral, press)) in [
                    (None, true, false),
                    (Some(Dir::Down), false, false),
                    (None, true, false),
                    (None, false, true),
                ].into_iter().enumerate() {
                    let mut out = ctx.run_ui(egui::RawInput {
                        focused: true, screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let body = clipped_child(ui, clip, clip);
                        focus.begin(&body, dir, press);
                        let mut rows = DrawerRows {
                            ui: &body, theme: &theme, focus: &mut focus, clip,
                            span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                            place: Place::Page, open_style: true,
                        };
                        if let Some(Intent::Read { ticket: issued, .. }) = host.view.draw(
                            &mut rows, None,
                            FrameInput { scope, access: Access::Ready, foreground: true, neutral, back: false, scroll: 0.0 },
                            None,
                        ) {
                            ticket = Some(issued);
                            host.view_revision = host.view_revision.saturating_add(1);
                        }
                        focus.end(&[landing.focus], landing.focus);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    if step == 1 {
                        assert_ne!(focus.current, Some(landing.focus), "Down should focus Load");
                    }
                }
                let ticket = ticket.expect("real Load gesture must emit a Ticket");
                let board_visit = GroupBoardVisit::new(&state, ticket.attempt(), clear).unwrap();
                if phase == 2 {
                    let html = format!(
                        r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
                        <div class="forum_paging_summary"><span id="p_pagestart">1</span><span id="p_pageend">1</span><span id="p_pagetotal">1</span></div>
                        <div class="forum_topics"><div class="forum_topic" data-gidforumtopic="42"><a class="forum_topic_overlay" href="{ROOT_URL}42/"></a>
                        <div class="forum_topic_name">Synthetic topic</div><div class="forum_topic_op">Author</div>
                        <div class="forum_topic_reply_count">0</div></div></div>"#
                    );
                    let page = parse_response(
                        ticket.read(),
                        ResponseEvidence { status: 200, final_url: &ticket.read().url(), redirected: false },
                        &html,
                    ).unwrap();
                    assert!(host.view.complete(ticket, Ok(&page)).is_some());
                    host.view_revision = host.view_revision.saturating_add(1);
                }
                host.board = Some(Active { ticket, visit: board_visit, delivered: phase == 2 });
            }

            // 1. Trigger ctx.request_discard -> exercises pass 0 (will_discard) and pass 1.
            let mut passes = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let pass = ui.ctx().current_pass_index();
                passes.push(pass);
                if pass == 0 {
                    ui.ctx().request_discard("synthetic dpi/font reflow");
                }
                let body = clipped_child(ui, clip, clip);
                focus.begin(&body, None, true);
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut focus, clip,
                    span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                    place: Place::Page, open_style: true,
                };
                let nav = host.frame(
                    &mut rows, None, identity, clear, true, false, true, 0.0, &state, &client, &rt,
                );
                assert!(nav.is_none(), "phase={phase} pass={pass}: discard/second pass must not exit or submit");
                assert!(host.is_open(), "phase={phase} pass={pass}: host must remain open");
                focus.end(&[host.focus()], host.focus());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(passes, vec![0, 1], "request_discard must trigger second pass");
            assert!(host.is_open());
            assert!(host.probe.flight.is_none() && host.probe.last.is_none(), "no Probe side effects");
            assert!(cmd_rx.try_recv().is_err(), "discard/second pass must never submit a read");
            assert_eq!(host.board.is_some(), phase != 0, "in-flight/ready board must remain intact");

            // 2. Explicit egui sizing pass keeps host open and silent too.
            let mut saw_sizing = false;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let sizing = ui.new_child(egui::UiBuilder::new().max_rect(clip).sizing_pass());
                assert!(sizing.is_sizing_pass());
                saw_sizing = true;
                focus.begin(&sizing, None, true);
                let mut rows = DrawerRows {
                    ui: &sizing, theme: &theme, focus: &mut focus, clip,
                    span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                    place: Place::Page, open_style: true,
                };
                let nav = host.frame(
                    &mut rows, None, identity, clear, true, false, true, 0.0, &state, &client, &rt,
                );
                assert!(nav.is_none(), "phase={phase}: sizing pass must remain silent");
                assert!(host.is_open(), "phase={phase}: host must survive sizing pass");
                focus.end(&[host.focus()], host.focus());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(saw_sizing && host.is_open());
            assert!(host.probe.flight.is_none() && host.probe.last.is_none());
            assert!(cmd_rx.try_recv().is_err());
            assert_eq!(host.board.is_some(), phase != 0);

            // 3. Genuine !foreground immediately exits and retires board.
            let mut exit_nav = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let body = clipped_child(ui, clip, clip);
                focus.begin(&body, None, false);
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut focus, clip,
                    span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                    place: Place::Page, open_style: true,
                };
                exit_nav = host.frame(
                    &mut rows, None, identity, clear, false, true, false, 0.0, &state, &client, &rt,
                );
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(matches!(exit_nav, Some(Navigation::Exit(pos)) if pos == opener));
            assert!(!host.is_open() && host.board.is_none());
        }

        // 4. Read-only thread post_anchor IDs are distinguished from actionable buttons.
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let mut host = Host::default();
        let topic = TopicId::new(42).unwrap();
        let thread_read = client::hub::big_picture_topics::Read::thread(topic, 1, identity.language).unwrap();
        let thread_html = format!(
            r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
            <div class="forum_op" id="forum_op_42"><a class="forum_op_author">Sample author</a>
            <div class="topic" id="forum_op_topic_42">Synthetic thread</div><div class="content" id="forum_op_content_42">Synthetic body.</div></div>
            <div class="commentthread_paging"><span id="p_pagestart">1</span><span id="p_pageend">1</span><span id="p_pagetotal">1</span></div>
            <div class="commentthread_comments" id="sample_posts"><div class="commentthread_comment" id="comment_51">
            <a class="commentthread_author_link">Second sample</a><div class="commentthread_comment_text" id="comment_content_51">Reply text</div></div></div>"#
        );
        let thread_page = parse_response(
            thread_read,
            ResponseEvidence { status: 200, final_url: &thread_read.url(), redirected: false },
            &thread_html,
        ).unwrap();
        host.open_scoped(opener, identity.entry());
        let scope = reader::Scope { visit: identity.visit, language: identity.language, authorization_epoch: 1 };
        let landing = host.view.observe_from(Some(scope), Access::Ready, opener, Some(topic)).unwrap();
        host.view_revision = 1;
        focus.current = Some(landing.focus);
        let mut ticket = None;
        for (dir, neutral, press) in [
            (None, true, false),
            (Some(Dir::Down), false, false),
            (None, true, false),
            (None, false, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let body = clipped_child(ui, clip, clip);
                focus.begin(&body, dir, press);
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut focus, clip,
                    span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                    place: Place::Page, open_style: true,
                };
                if let Some(Intent::Read { ticket: issued, .. }) = host.view.draw(
                    &mut rows, None,
                    FrameInput { scope, access: Access::Ready, foreground: true, neutral, back: false, scroll: 0.0 },
                    None,
                ) {
                    ticket = Some(issued);
                    host.view_revision = host.view_revision.saturating_add(1);
                }
                focus.end(&[landing.focus], landing.focus);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        let ticket = ticket.expect("thread load ticket");
        assert!(host.view.complete(ticket, Ok(&thread_page)).is_some());
        host.view_revision = host.view_revision.saturating_add(1);
        let mut out = ctx.run_ui(egui::RawInput {
            focused: true, screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            let body = clipped_child(ui, clip, clip);
            focus.begin(&body, None, false);
            let mut rows = DrawerRows {
                ui: &body, theme: &theme, focus: &mut focus, clip,
                span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                place: Place::Page, open_style: true,
            };
            let _ = host.view.draw(
                &mut rows, None,
                FrameInput { scope, access: Access::Ready, foreground: true, neutral: true, back: false, scroll: 0.0 },
                Some(&thread_page),
            );
            host.record_post_anchors(scope, Some(1), rows.focus);
            focus.end(&[host.focus()], host.focus());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let op_anchor = Host::post_anchor_id(scope, host.view_revision, 0);
        let reply_anchor = Host::post_anchor_id(scope, host.view_revision, 1);
        assert!(host.is_read_only_focus(op_anchor));
        assert!(host.is_read_only_focus(reply_anchor));
        assert!(!host.is_read_only_focus(host.focus()));
    }

    #[test]
    fn m55q_local_restore_retires_old_board_and_ignores_late_receipt() {
        use super::super::super::{Focus, Place, clipped_child};
        use crate::bigpicture::focus::Dir;
        use client::{Event, Link, hub::big_picture_topics::{ResponseEvidence, parse_response}};
        use egui::{Context, Rect, pos2, vec2};
        use ui::Theme;

        let mut state = State::default();
        state.apply(&Event::ConnectingScoped { attempt: 8 });
        state.apply(&Event::LoggedIn { steam_id: 76_561_198_000_074_217, account: "synthetic".into() });
        state.apply(&Event::LaunchEpoch { owner: state.steam_id, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        let visit = Visit { owner: Some((state.steam_id, 3)), transport: 3, drawer: 4, visit: 5,
            page: 6, viewport: egui::ViewportId::ROOT, online: true };
        let identity = Identity { visit, connection: state.connection_attempt_floor, wake: 0,
            game: None, playing_revision: 0, game_instance: 0, pin_revision: 1,
            language: Language::from_steam("english").unwrap() };
        let scope = reader::Scope { visit, language: identity.language, authorization_epoch: 1 };
        let clear = LocalAccess { normal_visible_entry: LocalGate::Clear, family: LocalGate::Clear,
            pin: LocalGate::Clear, oobe: LocalGate::Clear, kiosk: LocalGate::Clear,
            remote_lock: LocalGate::Clear };
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let theme = Theme::daylight();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 800.0));
        let opener = Position { focus: egui::Id::new("synthetic-help-return"), scroll: 18.0, manual: true };
        let mut host = Host::default();
        let mut focus = Focus::default();
        host.open_scoped(opener, identity.entry());
        host.identity = Some(identity);
        host.access = Some(Access::Ready);
        host.authorization_epoch = 1;
        let landing = host.view.observe(Some(scope), Access::Ready, opener).unwrap();
        focus.current = Some(landing.focus);
        let mut ticket = None;
        for (dir, neutral, press) in [(None, true, false), (Some(Dir::Down), false, false),
            (None, true, false), (None, false, true)] {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(clip),
                ..Default::default() }, |ui| {
                let body = clipped_child(ui, clip, clip);
                focus.begin(&body, dir, press);
                let mut rows = DrawerRows { ui: &body, theme: &theme, focus: &mut focus, clip,
                    span: clip.x_range(), y: clip.top(), s: 1.0, active: true,
                    place: Place::Page, open_style: true };
                if let Some(Intent::Read { ticket: issued, .. }) = host.view.draw(&mut rows, None,
                    FrameInput { scope, access: Access::Ready, foreground: true, neutral,
                        back: false, scroll: 0.0 }, None) {
                    ticket = Some(issued);
                }
                focus.end(&[landing.focus], landing.focus);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        let ticket = ticket.expect("real explicit load gesture");
        let board = GroupBoardVisit::new(&state, ticket.attempt(), clear).unwrap();
        host.board = Some(Active { ticket, visit: board, delivered: false });
        // A local Reveal does not change the current read; a Restore must
        // retire it instead. No new transport request is involved.
        let pos = Position { focus: landing.focus, scroll: 73.0, manual: true };
        assert!(matches!(host.navigate(Intent::Reveal(pos)), Some(Navigation::Position(p)) if p == pos));
        assert_eq!(host.board.as_ref().unwrap().ticket.attempt(), ticket.attempt());
        assert!(matches!(host.navigate(Intent::Restore(pos)), Some(Navigation::Position(p)) if p == pos));
        assert!(host.board.is_none(), "local return must drop the old board before another read");
        assert!(host.is_open());
        // The view's own genuine Back closes a root load; the original
        // ticket's subsequently arriving receipt must not create a landing.
        let intent = host.view.back().unwrap();
        assert!(matches!(host.navigate(intent), Some(Navigation::Exit(p)) if p == opener));
        let html = format!(r#"<div class="forum_breadcrumbs"><a href="{ROOT_URL}">Board</a></div>
        <div class="forum_paging_summary"><span id="p_pagestart">1</span><span id="p_pageend">1</span><span id="p_pagetotal">1</span></div>
        <div class="forum_topics"><div class="forum_topic" data-gidforumtopic="42"><a class="forum_topic_overlay" href="{ROOT_URL}42/"></a>
        <div class="forum_topic_name">Synthetic topic</div><div class="forum_topic_op">Author</div>
        <div class="forum_topic_reply_count">0</div></div></div>"#);
        let page = parse_response(ticket.read(), ResponseEvidence { status: 200,
            final_url: &ticket.read().url(), redirected: false }, &html).unwrap();
        assert!(host.view.complete(ticket, Ok(&page)).is_none());
        assert!(!host.is_open() && host.board.is_none());
    }
}
