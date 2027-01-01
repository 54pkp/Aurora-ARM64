//! The verified public Report a Bug destination for an unenumerated device.
//! The fixed link copy stays local; the independent native reader/host may
//! submit an explicit authenticated read only. No browser launch or report send.

pub(super) const URL: &str = "https://steamcommunity.com/groups/bigpicture/discussions/4/";

// Independent native read-only view and checked host. Copy never grants read authority.
pub(super) mod reader;
pub(super) mod host;

/// Native scope is not serialized, nor is any of it appended to the URL.
/// A signed-out/offline visit can copy a public link, but changes in owner,
/// connection, visibility or visit retire the previous activation proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Visit {
    pub(super) owner: Option<(u64, u64)>,
    pub(super) transport: u64,
    pub(super) drawer: u64,
    pub(super) visit: u64,
    pub(super) page: u64,
    pub(super) viewport: egui::ViewportId,
    pub(super) online: bool,
}

/// Exact original public discussion entry. This is a local navigation stamp,
/// not a board read authorization. The Host separately checks every real gate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct EntryScope {
    pub visit: Visit,
    pub connection: u64,
    pub wake: u64,
    pub game: Option<u32>,
    pub playing_revision: u64,
    pub game_instance: u64,
    pub language: client::hub::big_picture_topics::Language,
}

impl EntryScope {
    fn has_login(self) -> bool {
        self.visit.owner.is_some_and(|(owner, login)| owner != 0 && login != 0)
    }
}

/// Paint availability and transient gesture eligibility are independent.
/// A controller move or scroll can reveal an available entry without
/// authorizing it. A missing login generation cannot paint a live action.
/// Offline remains a legitimate local-reader destination; the Host still
/// owns all board/read/permission checks.
#[derive(Clone, Copy)]
pub(super) struct EntryPresentation {
    scope: EntryScope,
    gesture: bool,
    neutral: bool,
}
impl EntryPresentation {
    pub(super) fn new(scope: EntryScope, gesture: bool, neutral: bool) -> Option<Self> {
        scope.has_login().then_some(Self { scope, gesture, neutral })
    }
    pub(super) fn scope_for_gesture(self) -> Option<EntryScope> {
        self.gesture.then_some(self.scope)
    }
    pub(super) fn is_neutral(self) -> bool { self.gesture && self.neutral }
    pub(super) fn online(self) -> bool { self.scope.visit.online }
}

#[derive(Clone, Copy, Default)]
struct EntryGate {
    scope: Option<EntryScope>, frame: Option<u64>, rect: Option<egui::Rect>,
    focused: bool, armed: bool,
}

impl EntryGate {
    fn present(&mut self, scope: Option<EntryScope>, frame: u64,
        rect: Option<egui::Rect>, focused: bool, pointer: bool, neutral: bool, hit: bool) -> bool
    {
        let scope=scope.filter(|scope|scope.has_login());
        let rect=rect.filter(|r|r.is_finite()&&r.is_positive());
        if scope.is_none()||rect.is_none() {
            *self=Self{frame:Some(frame),..Self::default()};
            return false;
        }
        if self.frame==Some(frame) {
            if self.scope!=scope || self.rect!=rect {self.armed=false;}
            return false;
        }
        let same=self.scope==scope && self.frame.and_then(|f|f.checked_add(1))==Some(frame)
            && self.rect==rect;
        let stable_focus=self.focused==focused;
        let accepted=same&&self.armed&&hit&&!neutral&&(pointer||(stable_focus&&focused));
        self.armed=!hit&&(neutral||(same&&self.armed&&(pointer||stable_focus)));
        self.scope=scope;self.frame=Some(frame);self.rect=rect;self.focused=focused;
        accepted
    }
}

/// The renderer supplies the real fully visible button rect, alongside the
/// existing native press-path-release witness. No read or clipboard action.
pub(super) fn present_entry(ctx:&egui::Context,scope:Option<EntryScope>,rect:Option<egui::Rect>,
    focused:bool,pointer:bool,neutral:bool,hit:bool)->bool
{
    if ctx.will_discard()||ctx.current_pass_index()!=0{return false;}
    let key=egui::Id::unique(("qam-discussion-entry-proof",ctx.viewport_id()));
    let frame=ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        let gate=d.get_temp_mut_or_default::<EntryGate>(key);
        gate.present(scope,frame,rect,focused,pointer,neutral,hit)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Surface { Entry, DraftReview }

#[derive(Default)]
pub(super) struct LinkCopy {
    visit: Option<Visit>,
    surface: Option<Surface>,
    visible_frame: Option<u64>,
    observed_frame: Option<u64>,
    neutral_frame: Option<u64>,
    issued_frame: Option<u64>,
    requested: bool,
}

impl LinkCopy {
    pub(super) fn observe(&mut self, visit: Option<Visit>) {
        if self.visit != visit {
            *self = Self { visit, ..Self::default() };
        }
    }
    pub(super) fn available(&self) -> bool { self.visit.is_some() }
    // This is an egui clipboard command request, never an OS receipt or a
    // successful network/page/submission result.
    pub(super) fn requested(&self) -> bool { self.visit.is_some() && self.requested }
    pub(super) fn record_queued_copy(&mut self, frame: u64) {
        if self.visit.is_some() && self.issued_frame == Some(frame) && self.visible_frame == Some(frame) {
            self.requested = true;
        }
    }
    pub(super) fn reset_action(&mut self) {
        *self = Self { visit: self.visit, ..Self::default() };
    }

    pub(super) fn present(
        &mut self, surface: Surface, frame: u64, visible: bool,
        activated: bool, neutral: bool,
    ) -> Option<&'static str> {
        if self.visit.is_none() { return None; }
        // The reader can cover Report without changing Visit. A missed
        // presentation retires both the old gesture and its copy prompt;
        // an ordinary clipped row is still observed each frame.
        let uninterrupted = self.observed_frame.is_none_or(|last|
            last == frame || last.checked_add(1) == Some(frame));
        if self.surface != Some(surface) || !uninterrupted {
            self.reset_action();
            self.surface = Some(surface);
        }
        let duplicate=self.observed_frame==Some(frame);
        self.observed_frame=Some(frame);
        if !visible {
            self.visible_frame = None;
            self.neutral_frame = None;
        }
        // A hidden/reflowed later pass cannot rearm an earlier same-frame
        // release. Only the next actual neutral presentation can restore it.
        if !visible || duplicate { return None; }
        self.visible_frame = Some(frame);
        if self.issued_frame == Some(frame) { return None; }
        if activated {
            // A clipped/skipped/first pass or a repeated activation cannot
            // obtain authority from a retired surface or same-frame release.
            let armed = self.neutral_frame.take().is_some_and(|prior| prior < frame);
            if armed {
                self.issued_frame = Some(frame);
                return Some(URL);
            }
        } else if neutral {
            self.neutral_frame = Some(frame);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn visit() -> Visit {
        Visit { owner: Some((1,2)), transport: 3, drawer: 4, visit: 5, page: 6,
            viewport: egui::ViewportId::ROOT, online: true }
    }

    #[test]
    fn w52_qam_discussion_entry_same_room_and_focused_row_after_neutral() {
        use egui::{pos2,vec2,Rect};
        let original=EntryScope{visit:visit(),connection:2,wake:3,game:Some(42),
            playing_revision:4,game_instance:5,
            language:client::hub::big_picture_topics::Language::from_steam("english").unwrap()};
        let rect=Rect::from_min_size(pos2(0.,0.),vec2(300.,60.));
        let mut gate=EntryGate::default();
        assert!(!gate.present(Some(original),1,Some(rect),true,false,true,false));
        assert!(!gate.present(Some(original),2,Some(rect),false,false,false,true));
        assert!(!gate.present(Some(original),3,Some(rect),true,false,false,true));
        assert!(!gate.present(Some(original),4,Some(rect),true,false,true,false));
        let new=EntryScope{game_instance:6,..original};
        assert!(!gate.present(Some(new),5,Some(rect),true,false,false,true));
        assert!(!gate.present(Some(new),6,Some(rect),true,false,true,false));
        assert!(!gate.present(Some(new),7,None,true,false,false,true));
        assert!(!gate.present(Some(new),7,Some(rect),true,false,true,false));
        assert!(!gate.present(Some(new),8,Some(rect),true,false,false,true));
        assert!(!gate.present(Some(new),9,Some(rect),true,false,true,false));
        assert!(gate.present(Some(new),10,Some(rect),true,false,false,true));
        assert!(!gate.present(Some(new),10,Some(rect),true,false,false,true));
        assert!(!gate.present(Some(new),11,Some(rect),true,false,false,true));
    }

    #[test]
    fn m26a_entry_login_availability_and_neutral_gesture_share_exact_scope() {
        use egui::{pos2,vec2,Rect};
        let original=EntryScope{visit:visit(),connection:2,wake:3,game:Some(42),
            playing_revision:4,game_instance:5,
            language:client::hub::big_picture_topics::Language::from_steam("english").unwrap()};
        let rect=Rect::from_min_size(pos2(0.,0.),vec2(300.,60.));
        let mut gate=EntryGate::default();
        for owner in [None,Some((0,2)),Some((1,0))] {
            let absent=EntryScope{visit:Visit{owner,..original.visit},..original};
            assert!(EntryPresentation::new(absent,true,true).is_none());
            assert!(!gate.present(Some(absent),1,Some(rect),true,false,true,false));
            assert!(!gate.present(Some(absent),2,Some(rect),true,false,false,true));
        }
        let offline=EntryScope{visit:Visit{online:false,..original.visit},..original};
        let reveal=EntryPresentation::new(offline,false,true).unwrap();
        assert!(!reveal.online() && !reveal.is_neutral() && reveal.scope_for_gesture().is_none());
        assert!(!gate.present(reveal.scope_for_gesture(),3,Some(rect),true,false,false,true));
        let idle=EntryPresentation::new(offline,true,true).unwrap();
        assert!(idle.scope_for_gesture()==Some(offline) && idle.is_neutral());
        assert!(!gate.present(idle.scope_for_gesture(),4,Some(rect),true,false,true,false));
        let edge=EntryPresentation::new(offline,true,false).unwrap();
        assert!(gate.present(edge.scope_for_gesture(),5,Some(rect),true,false,false,true));
        // A new authenticated generation must repaint the same row at
        // neutral before a new gesture. Offline still does not grant Load.
        let relog=EntryScope{visit:Visit{owner:Some((1,3)),online:true,..offline.visit},..offline};
        let fresh=EntryPresentation::new(relog,true,false).unwrap();
        assert!(!gate.present(fresh.scope_for_gesture(),6,Some(rect),true,false,false,true));
        assert!(!gate.present(fresh.scope_for_gesture(),7,Some(rect),true,false,true,false));
        assert!(gate.present(fresh.scope_for_gesture(),8,Some(rect),true,false,false,true));
        assert!(!gate.present(fresh.scope_for_gesture(),8,Some(rect),true,false,false,true));
    }

    #[test]
    fn w52_qam_discussion_fixed_copy_requires_current_full_then_fresh_action() {
        let mut link = LinkCopy::default();
        let v = visit();
        link.observe(Some(v));
        assert_eq!(link.present(Surface::Entry,1,true,true,false), None);
        assert_eq!(link.present(Surface::Entry,2,true,false,true), None);
        assert_eq!(link.present(Surface::Entry,3,false,true,false), None);
        assert_eq!(link.present(Surface::Entry,4,true,true,false), None);
        assert_eq!(link.present(Surface::Entry,5,true,false,true), None);
        assert_eq!(link.present(Surface::Entry,6,true,true,false), Some(URL));
        assert!(!link.requested(), "reservation is not a clipboard command");
        link.record_queued_copy(6);
        assert!(link.requested());
        assert_eq!(link.present(Surface::Entry,6,true,true,false), None);
        assert_eq!(link.present(Surface::Entry,7,true,true,false), None);
        link.observe(Some(Visit { online:false, ..v }));
        assert!(!link.requested());
        assert_eq!(link.present(Surface::Entry,8,true,true,false), None);
        assert_eq!(link.present(Surface::Entry,9,true,false,true), None);
        assert_eq!(link.present(Surface::DraftReview,10,true,true,false), None);
        assert_eq!(link.present(Surface::DraftReview,11,true,false,true), None);
        link.observe(Some(Visit { owner:Some((9,8)), online:false,..v }));
        assert_eq!(link.present(Surface::DraftReview,12,true,true,false), None);
        link.observe(None);
        assert!(!link.available() && !link.requested());
        link.observe(Some(v));
        assert_eq!(link.present(Surface::Entry,13,true,false,true),None);
        assert_eq!(link.present(Surface::Entry,14,false,false,false),None);
        assert_eq!(link.present(Surface::Entry,14,true,false,true),None);
        assert_eq!(link.present(Surface::Entry,15,true,true,false),None);
    }

    #[test]
    fn w52_qam_discussion_offline_guest_copy_is_only_the_public_fixed_url() {
        let mut link=LinkCopy::default();
        link.observe(Some(Visit { owner:None, online:false, transport:0, ..visit() }));
        assert_eq!(link.present(Surface::Entry,1,true,false,true), None);
        assert_eq!(link.present(Surface::Entry,2,true,true,false), Some(
            "https://steamcommunity.com/groups/bigpicture/discussions/4/"));
        assert!(!link.requested());
        link.record_queued_copy(1);
        assert!(!link.requested());
        link.record_queued_copy(2);
        assert!(link.requested());
        link.reset_action();
        assert!(!link.requested());
        assert_eq!(link.present(Surface::Entry,3,true,true,false), None);
    }

    #[test]
    fn m45e_discussion_entry_logout_switch_network_and_back_require_fresh_neutral() {
        let ctx = egui::Context::default();
        let original = EntryScope {
            visit: visit(), connection: 7, wake: 8, game: None,
            playing_revision: 0, game_instance: 0,
            language: client::hub::big_picture_topics::Language::from_steam("english").unwrap(),
        };
        let rect = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(300., 60.));
        let paint = |scope: Option<EntryScope>, neutral, pointer, hit| {
            let entry = scope.and_then(|scope| EntryPresentation::new(scope, true, neutral));
            let mut accepted = false;
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
                accepted = present_entry(
                    &ctx, entry.and_then(EntryPresentation::scope_for_gesture),
                    entry.map(|_| rect), true, pointer,
                    entry.is_some_and(EntryPresentation::is_neutral), hit,
                );
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (entry.is_some(), accepted)
        };

        assert_eq!(paint(Some(original), true, false, false), (true, false));
        let signed_out = EntryScope { visit: Visit { owner: None, ..original.visit }, ..original };
        assert_eq!(paint(Some(signed_out), false, true, true), (false, false));
        let switched = EntryScope {
            visit: Visit { owner: Some((9, 10)), ..original.visit }, ..original
        };
        assert_eq!(paint(Some(switched), false, false, true), (true, false));
        assert_eq!(paint(Some(switched), true, false, false), (true, false));
        let offline = EntryScope { visit: Visit { online: false, ..switched.visit }, ..switched };
        assert_eq!(paint(Some(offline), false, true, true), (true, false));
        assert_eq!(paint(Some(offline), true, false, false), (true, false));
        assert_eq!(paint(Some(offline), false, true, true), (true, true));
        assert_eq!(paint(None, false, false, false), (false, false)); // Back/hidden
        assert_eq!(paint(Some(offline), false, true, true), (true, false));
        assert_eq!(paint(Some(offline), true, false, false), (true, false));
        // Even without an offline paint, a new live connection cannot inherit proof.
        let reconnected = EntryScope { connection: 11, ..switched };
        assert_eq!(paint(Some(switched), false, false, true), (true, false));
        assert_eq!(paint(Some(switched), true, false, false), (true, false));
        assert_eq!(paint(Some(reconnected), false, false, true), (true, false));
        assert_eq!(paint(Some(reconnected), true, false, false), (true, false));
        assert_eq!(paint(Some(reconnected), false, false, true), (true, true));
    }

    #[test]
    fn m45e_link_copy_reader_round_trip_retires_old_prompt_and_gesture() {
        let mut link = LinkCopy::default();
        let v = visit();
        link.observe(Some(v));
        assert_eq!(link.present(Surface::Entry, 1, true, false, true), None);
        assert_eq!(link.present(Surface::Entry, 2, true, true, false), Some(URL));
        link.record_queued_copy(2);
        assert!(link.requested());

        // The host still observes the same Report visit while drawing its
        // local discussion reader instead of the underlying copy row.
        link.observe(Some(v));
        assert_eq!(link.present(Surface::Entry, 3, true, false, true), None);
        assert!(link.requested(), "consecutive presentations keep the current prompt");
        link.observe(Some(v)); // frame 4: reader, no Report row
        link.observe(Some(v)); // frame 5: Back to the original Report row
        assert!(link.available());
        assert_eq!(link.present(Surface::Entry, 5, true, true, false), None);
        assert!(!link.requested(), "the prior Report presentation must not supply the prompt");
        link.record_queued_copy(2);
        assert!(!link.requested());
        assert_eq!(link.present(Surface::Entry, 6, true, false, true), None);
        assert_eq!(link.present(Surface::Entry, 7, true, true, false), Some(URL));
        link.record_queued_copy(7);
        assert!(link.requested());

        // A clipped row that is still presented has not left Report.
        assert_eq!(link.present(Surface::Entry, 8, false, false, false), None);
        assert!(link.requested());
        assert_eq!(link.present(Surface::Entry, 9, true, true, false), None);
    }

    #[test]
    fn m45e_link_copy_late_queue_cannot_publish_after_retirement() {
        let mut link = LinkCopy::default();
        let v = visit();
        let signed_out = Visit { owner: None, ..v };
        let switched = Visit { owner: Some((9, 10)), ..v };
        let offline = Visit { online: false, ..switched };
        for (from, to) in [(v, signed_out), (signed_out, switched), (switched, offline)] {
            link.observe(None);
            link.observe(Some(from));
            assert_eq!(link.present(Surface::Entry, 1, true, false, true), None);
            assert_eq!(link.present(Surface::Entry, 2, true, true, false), Some(URL));
            link.record_queued_copy(2);
            assert!(link.requested());
            assert_eq!(link.present(Surface::Entry, 3, true, false, true), None);
            link.observe(Some(to));
            assert!(link.available() && !link.requested());
            link.record_queued_copy(2);
            assert!(!link.requested());
            assert_eq!(link.present(Surface::Entry, 4, true, true, false), None);
            assert_eq!(link.present(Surface::Entry, 5, true, false, true), None);
            assert_eq!(link.present(Surface::Entry, 6, true, true, false), Some(URL));
            assert_eq!(link.present(Surface::Entry, 7, true, false, true), None);
            link.record_queued_copy(6);
            assert!(!link.requested(), "only the frame that reserved the copy may report it queued");
            assert_eq!(link.present(Surface::Entry, 8, true, true, false), Some(URL));
            link.record_queued_copy(8);
            assert!(link.requested());
        }
    }
}
