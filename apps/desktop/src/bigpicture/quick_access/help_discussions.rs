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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Surface { Entry, DraftReview }

#[derive(Default)]
pub(super) struct LinkCopy {
    visit: Option<Visit>,
    surface: Option<Surface>,
    visible_frame: Option<u64>,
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
        if self.visit.is_some() && self.issued_frame == Some(frame) { self.requested = true; }
    }
    pub(super) fn reset_action(&mut self) {
        *self = Self { visit: self.visit, ..Self::default() };
    }

    pub(super) fn present(
        &mut self, surface: Surface, frame: u64, visible: bool,
        activated: bool, neutral: bool,
    ) -> Option<&'static str> {
        if self.visit.is_none() { return None; }
        if self.surface != Some(surface) {
            self.reset_action();
            self.surface = Some(surface);
        }
        if !visible || self.visible_frame.is_some_and(|last|
            last != frame && last.checked_add(1) != Some(frame))
        {
            self.visible_frame = None;
            self.neutral_frame = None;
        }
        if !visible { return None; }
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
}
