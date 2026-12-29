//! Only the selected native Home status may own this reader and its page attempts.
use super::{BigPicture, Frame, Page, Tab, community_news::View, current_home_shared_post};
use super::super::steam_ui::home::{self, HomeActivityObject, HomeActivityTarget, HomeTab, status_thread};
use client::{HomeFriendThreadAccess, HomeFriendThreadPending, HomeFriendThreadReply, HomeFriendThreadVisit};
use client::feed::{FriendStatusThread, FriendThreadComment, FriendThreadCursor, FriendThreadReadError, FriendThreadView, Post, PostKind};
use egui::{Context, Id, Ui};
use std::{collections::HashSet, sync::{Arc, Mutex}, time::Duration};

use status_thread::{Action, Stage};

const MAX_COMMENTS: usize = 240;

pub(super) fn status_object(
    mut objects: Vec<HomeActivityObject>, state: &client::State, post: &Post,
    language: &str, event: Id, unique_event: bool,
) -> Vec<HomeActivityObject> {
    if unique_event && post.kind == PostKind::Status
        && HomeFriendThreadVisit::verified_home_family(state).is_some()
        && FriendStatusThread::from_current_home_activity(FriendThreadView {
            viewer: state.steam_id, login_generation: state.launch_epoch, link_generation: state.launch_epoch,
            access_generation: 1, reader_visit: 1, language: language.into(),
        }, state, post).is_some()
    {
        // These are display checks, not a read lease. The actual open
        // independently mints the visit from the selected current row.
        objects.push(HomeActivityObject {
            focus_id: home::status_thread_object(event),
            label: i18n::tr_dyn("Comments"),
            target: HomeActivityTarget::StatusThread,
        });
    }
    objects
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin {
    owner: model::SteamId,
    event: Id,
    object: Id,
    launch: u64,
    login: u64,
    language: &'static str,
    reader_epoch: u64,
}

impl Origin {
    fn of_page(bp: &BigPicture) -> Option<Self> {
        let Page::CommunityNews(owner, View::Feed { event, origin, launch, login, language }) = bp.page()
            else { return None; };
        if origin != home::status_thread_object(event) { return None; }
        Some(Self { owner, event, object: origin, launch, login, language, reader_epoch: bp.page_focus_epoch })
    }

    fn source<'a>(self, bp: &BigPicture, f: &'a Frame<'_>) -> Option<&'a Post> {
        if !route_available(bp, f) || self.login != f.app.qam_identity_epochs().0
            || self.language != i18n::language().steam_name()
        { return None; }
        current_home_shared_post(&f.app.state, self.owner, self.launch, self.language, self.event)
    }

    fn back_witness(self, ctx: &Context, valid: bool) {
        home::observe_friend_reader(ctx, self.owner, self.launch, self.login, self.language,
            self.event, self.object, self.reader_epoch, valid);
    }
}

struct Reader {
    origin: Origin,
    visit: HomeFriendThreadVisit,
    stage: Stage,
    rows: Vec<FriendThreadComment>,
    cursor: Option<FriendThreadCursor>,
    pending: Option<HomeFriendThreadPending>,
    access: Option<HomeFriendThreadAccess>,
    revision: u64,
}

type Stored = Arc<Mutex<Reader>>;

// Context::viewport_id takes the context lock; never call it from data/data_mut.
fn key(viewport: egui::ViewportId) -> Id { Id::new(("native-home-status-reader", viewport)) }

pub(super) fn retire_elsewhere(bp: &BigPicture, ctx: &Context) {
    if ctx.current_pass_index() == 0 && !ctx.will_discard() && Origin::of_page(bp).is_none() {
        let key = key(ctx.viewport_id());
        ctx.data_mut(|data| data.remove::<Stored>(key));
    }
}

fn route_available(bp: &BigPicture, f: &Frame) -> bool {
    bp.active && bp.is_steam_skin() && bp.steam_home_tab == HomeTab::Friends
        && !f.app.demo && !f.app.exiting && !bp.in_game() && f.app.state.playing.is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
}

pub(super) fn open(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, owner: model::SteamId, event: Id, object: Id,
) {
    let login = f.app.qam_identity_epochs().0;
    let launch = f.app.state.launch_epoch;
    let language = i18n::language().steam_name();
    if login == 0 || bp.page() != Page::Tab(Tab::Home) || !route_available(bp, f)
        || object != home::status_thread_object(event) || !ui.is_enabled() || !ui.is_visible()
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
    { return; }
    let Some(post) = current_home_shared_post(&f.app.state, owner, launch, language, event) else { return; };
    let Some(visit) = HomeFriendThreadVisit::open(&f.app.state, post, language) else { return; };
    bp.focus.current = Some(object);
    bp.open(Page::CommunityNews(owner, View::feed(event, object, launch, login, language)), f.now);
    let Some(origin) = Origin::of_page(bp).filter(|p| p.owner == owner && p.event == event
        && p.object == object && p.launch == launch && p.login == login && p.language == language)
    else { return; };
    let key = key(ui.ctx().viewport_id());
    ui.ctx().data_mut(|d| d.insert_temp(key, Arc::new(Mutex::new(Reader {
        origin, visit, stage: Stage::Initial, rows: Vec::new(), cursor: None, pending: None,
        access: None, revision: 0,
    }))));
}

fn can_append(rows: &[FriendThreadComment], next: &[FriendThreadComment]) -> bool {
    let mut seen: HashSet<_> = rows.iter().map(|r| r.id).collect();
    rows.len() == seen.len() && next.iter().all(|r| r.id != 0 && seen.insert(r.id))
}

impl Reader {
    fn set_failed(&mut self, stage: Stage) {
        self.rows.clear();
        self.cursor = None;
        self.pending = None;
        self.access = None;
        self.stage = stage;
    }

    fn begin(&mut self, f: &Frame, ctx: &Context, older: bool) {
        if self.pending.is_some() { return; }
        let cursor = if older {
            let Some(cursor) = self.cursor.clone() else { return; };
            Some(cursor)
        } else { None };
        let wake = ctx.clone();
        self.pending = f.app.client.try_read_home_friend_thread(&self.visit, cursor, move || wake.request_repaint());
        if self.pending.is_none() {
            self.set_failed(Stage::Unknown);
        } else {
            self.stage = if older { Stage::LoadingOlder } else { Stage::LoadingFirst };
        }
        ctx.request_repaint();
    }

    fn poll(&mut self) {
        let Some(reply) = self.pending.as_mut().and_then(HomeFriendThreadPending::poll) else { return; };
        let Some(ticket) = self.pending.take() else { return; };
        let older = self.stage == Stage::LoadingOlder;
        self.revision = self.revision.saturating_add(1);
        match reply {
            HomeFriendThreadReply::Receipt(receipt, access) if access.is_current() => {
                match receipt.into_current(Some((self.visit.target(), ticket.attempt()))) {
                    Some(Ok(page)) if (!page.confirmed_empty || (!older && page.comments.is_empty() && page.next.is_none()))
                        && can_append(&self.rows, &page.comments) =>
                    {
                        self.access = Some(access);
                        let filtered = page.comments.is_empty() && !page.confirmed_empty;
                        let remaining = MAX_COMMENTS.saturating_sub(self.rows.len());
                        let terminal_limit = page.comments.len() > remaining
                            || (page.comments.len() == remaining && page.next.is_some());
                        self.rows.extend(page.comments.into_iter().take(remaining));
                        self.cursor = if terminal_limit { None } else { page.next };
                        self.stage = if page.confirmed_empty { Stage::Empty }
                            else if terminal_limit { Stage::Limit }
                            else if filtered { Stage::Filtered }
                            else { Stage::Ready };
                    }
                    Some(Ok(_)) | Some(Err(FriendThreadReadError::PageChanged)) => self.set_failed(Stage::Changed),
                    Some(Err(FriendThreadReadError::Unavailable)) => self.set_failed(Stage::Unavailable),
                    Some(Err(FriendThreadReadError::Unverified)) => self.set_failed(Stage::Error),
                    None | Some(Err(FriendThreadReadError::Retired)) => self.set_failed(Stage::Unknown),
                }
            }
            _ => self.set_failed(Stage::Unknown),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn page(
    bp: &mut BigPicture, ui: &mut Ui, f: &Frame, top: f32, owner: model::SteamId,
    event: Id, object: Id, launch: u64, login: u64, language: &'static str,
) -> f32 {
    let origin = Origin { owner, event, object, launch, login, language, reader_epoch: bp.page_focus_epoch };
    let real_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let active = route_available(bp, f) && ui.is_enabled() && ui.is_visible()
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog
        && !super::super::reader_frame_marked(ui.ctx(), "covered")
        && super::super::handoff::focused(ui.ctx());
    let viewport = ui.ctx().viewport_id();
    let key = key(viewport);
    let saved = ui.ctx().data(|d| d.get_temp::<Stored>(key));
    let screen = Id::new(("native-status-thread", event, origin.reader_epoch, viewport));
    let Some(saved) = saved else {
        return status_thread::draw(bp, ui, f, top, screen, 0, Stage::Unavailable, &[], false, false).0;
    };
    let Ok(mut reader) = saved.lock() else {
        return status_thread::draw(bp, ui, f, top, screen, 0, Stage::Unknown, &[], false, false).0;
    };
    let valid = reader.origin == origin && active && origin.source(bp, f).is_some_and(|post| {
        if real_pass { reader.visit.keep_visible(&f.app.state, post, language) }
        else { reader.visit.is_current(&f.app.state, post, language) }
    });
    if !valid {
        if real_pass {
            origin.back_witness(ui.ctx(), false);
            bp.focus.take_press();
            ui.ctx().data_mut(|d| d.remove::<Stored>(key));
        }
        return status_thread::draw(bp, ui, f, top, screen, 0, Stage::Unavailable, &[], false, false).0;
    }
    if real_pass {
        origin.back_witness(ui.ctx(), true);
        if reader.access.as_ref().is_some_and(|access| !access.is_current()) {
            reader.set_failed(Stage::Unknown);
            reader.revision = reader.revision.saturating_add(1);
        }
        reader.poll();
        if reader.stage == Stage::Initial {
            reader.begin(f, ui.ctx(), false);
        }
        if reader.pending.is_some() || reader.access.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }
    let display = reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current);
    let rows = if display { &reader.rows[..] } else { &[] };
    let stage = if !display && reader.stage.has_verified_content() { Stage::Unknown } else { reader.stage };
    let (height, action) = status_thread::draw(bp, ui, f, top, screen, reader.revision,
        stage, rows, display && reader.cursor.is_some(), real_pass);
    if real_pass {
        match action {
            Some(Action::Older) if display && matches!(stage, Stage::Ready | Stage::Filtered) =>
                reader.begin(f, ui.ctx(), true),
            Some(Action::Retry) if stage.retryable() => reader.begin(f, ui.ctx(), false),
            _ => {}
        }
    }
    height
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(id: u64) -> FriendThreadComment {
        FriendThreadComment { id, author: 1, timestamp: 1, text: "fixture".into() }
    }

    #[test]
    fn w52_home_status_empty_root_retire_completes_first_and_continuous_frames() {
        // This is the actual pre-Home retirement path. Bound the harness wait
        // so a regression to recursively locking Context cannot hang the suite.
        let (done, completed) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let ctx = Context::default();
            let bp = BigPicture::default();
            assert!(Origin::of_page(&bp).is_none());
            let mut frames = 0;
            for _ in 0..4 {
                ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    assert_eq!(ctx.viewport_id(), egui::ViewportId::ROOT);
                    if ctx.current_pass_index() == 0 {
                        assert!(!ctx.will_discard());
                        assert!(ctx.data(|data| data.get_temp::<Stored>(
                            key(egui::ViewportId::ROOT))).is_none());
                        retire_elsewhere(&bp, ctx);
                        assert!(ctx.data(|data| data.get_temp::<Stored>(
                            key(egui::ViewportId::ROOT))).is_none());
                        frames += 1;
                    }
                }).textures_delta.clear();
            }
            done.send(frames).unwrap();
        });
        assert_eq!(completed.recv_timeout(Duration::from_secs(15))
            .expect("empty ROOT retirement must finish without recursively locking Context"), 4);
        worker.join().unwrap();
    }

    #[test]
    fn w52_home_status_reader_key_isolates_actual_viewports() {
        let ctx = Context::default();
        let root = egui::ViewportId::ROOT;
        let secondary = egui::ViewportId::from_hash_of("w52-home-status-reader-secondary");
        let root_key = key(root);
        let secondary_key = key(secondary);
        assert_eq!(root_key, Id::new(("native-home-status-reader", root)));
        assert_ne!(root_key, secondary_key);
        // Test the storage namespace with anonymous markers, not a fabricated
        // authorized Reader. Each actual viewport resolves its own key.
        for (viewport, marker) in [(root, 1u32), (secondary, 2u32)] {
            let mut raw = egui::RawInput { viewport_id: viewport, ..Default::default() };
            if viewport != root {
                raw.viewports.insert(viewport, egui::ViewportInfo {
                    parent: Some(root), ..Default::default()
                });
            }
            ctx.run_ui(raw, |ui| {
                let actual = ui.ctx().viewport_id();
                assert_eq!(actual, viewport);
                let key = key(actual);
                ui.ctx().data_mut(|data| data.insert_temp(key, marker));
                assert_eq!(ui.ctx().data(|data| data.get_temp::<u32>(key)), Some(marker));
            }).textures_delta.clear();
        }
        assert_eq!(ctx.data(|data| data.get_temp::<u32>(root_key)), Some(1));
        assert_eq!(ctx.data(|data| data.get_temp::<u32>(secondary_key)), Some(2));
    }

    #[test]
    fn w52_home_status_back_restores_the_exact_origin_and_scroll() {
        let event = Id::new("synthetic-status");
        let object = home::status_thread_object(event);
        let mut bp = BigPicture::default();
        let home_page = bp.page();
        bp.steam_home_tab = HomeTab::Friends;
        bp.focus.current = Some(object);
        bp.scroller("page").pos = 176.0;
        bp.open(Page::CommunityNews(7, View::feed(event, object, 2, 3, "english")), 1.0);
        let origin = Origin::of_page(&bp).expect("native comments route");
        assert_eq!((origin.event, origin.object), (event, object));
        bp.back(2.0);
        assert_eq!(bp.page(), home_page);
        assert_eq!(bp.focus.current, Some(object));
        assert_eq!(bp.scroller("page").pos, 176.0);
        assert!(Origin::of_page(&bp).is_none());
        bp.open(Page::CommunityNews(7, View::feed(event, Id::new("generic-post"), 2, 3, "english")), 3.0);
        assert!(Origin::of_page(&bp).is_none());
    }

    #[test]
    fn w52_home_status_does_not_append_duplicates_across_pages() {
        assert!(can_append(&[comment(1), comment(2)], &[comment(3), comment(4)]));
        assert!(!can_append(&[comment(1), comment(2)], &[comment(1), comment(4)]));
        assert!(!can_append(&[comment(1)], &[comment(4), comment(4)]));
        assert!(!can_append(&[comment(1)], &[comment(0)]));
    }
}
