//! Steam QAM Notifications/Friends: render the host's redacted snapshots and
//! emit only typed user intents. The existing account-scoped host owns routing,
//! notification read state, persisted flags, chat, and B/Guide navigation.

use std::collections::HashSet;

use egui::{Align2, Color32, CornerRadius, Id, Rangef, Rect, Stroke, Ui, pos2, vec2};
use i18n::t;
use model::SteamId;
use ui::{icons, widgets as w};

use super::super::super::focus::{Focus, Place};
use super::super::super::paint;
use super::super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::primitives;

// The host uses this same bound for its real snapshot projection and the
// exact (id, index) receiver. Fifteen was a hard truncation, not a viewport.
// Keep a bounded drawer timeline and the existing full Notifications page;
// only complete visible rows paint/resolve media, every valid slot navigates.
pub(crate) const MAX_NOTIFICATIONS: usize = 512;

/// Select the newest service slots, not the first slots of an arbitrary
/// snapshot. Equal timestamps retain source order; slots are never renumbered.
pub(crate) fn notice_window_indices<T>(
    items: &[T], limit: usize, time_of: impl Fn(&T) -> u64,
) -> Vec<usize> {
    #[cfg(test)]
    NOTICE_FRAME_WORK.with(|work| work.borrow_mut().sorts += 1);
    let mut indices: Vec<_> = (0..items.len()).collect();
    indices.sort_unstable_by(|&a, &b| time_of(&items[b]).cmp(&time_of(&items[a]))
        .then_with(|| a.cmp(&b)));
    indices.truncate(limit);
    indices
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct NoticeFrameWork {
    pub sorts: usize,
    pub days: usize,
    pub pictures: Vec<(u64, usize, Rect, Rect)>,
}

#[cfg(test)]
std::thread_local! {
    static NOTICE_FRAME_WORK: std::cell::RefCell<NoticeFrameWork> = const {
        std::cell::RefCell::new(NoticeFrameWork { sorts: 0, days: 0, pictures: Vec::new() })
    };
}

#[cfg(test)]
pub(crate) fn take_notice_frame_work() -> NoticeFrameWork {
    NOTICE_FRAME_WORK.with(|work| std::mem::take(&mut *work.borrow_mut()))
}

#[cfg(test)]
pub(crate) fn note_notice_frame_picture(id: u64, index: usize, rect: Rect, clip: Rect) {
    NOTICE_FRAME_WORK.with(|work| work.borrow_mut().pictures.push((id, index, rect, clip)));
}

/// An immutable projection for one paint pass, never an authorization to
/// open/mark an item. It borrows the very snapshot it indexed. Duplicate and
/// unread proofs always see the entire source, even beyond the paint cap.
pub(crate) struct NoticeWindow<'a> {
    items: &'a [model::Notification],
    ordered: Vec<usize>,
    source_ids: HashSet<u64>,
    selectable: HashSet<usize>,
    complete_unread: bool,
}

impl<'a> NoticeWindow<'a> {
    pub(crate) fn new(inbox: Option<&'a model::Notifications>) -> Self {
        let Some(inbox) = inbox else {
            return Self { items: &[], ordered: Vec::new(), source_ids: HashSet::new(),
                selectable: HashSet::new(), complete_unread: false };
        };
        let items = inbox.items.as_slice();
        let mut seen = HashSet::new();
        let mut duplicate = HashSet::new();
        let mut has_zero = false;
        let mut unread = 0_usize;
        for notice in items {
            has_zero |= notice.id == 0;
            if !seen.insert(notice.id) { duplicate.insert(notice.id); }
            if !notice.read { unread += 1; }
        }
        let ordered = notice_window_indices(items, MAX_NOTIFICATIONS, |n| n.time);
        let mut visible_unread = 0_usize;
        let mut selectable = HashSet::with_capacity(ordered.len());
        for &index in &ordered {
            let notice = &items[index];
            if !notice.read { visible_unread += 1; }
            if notice.id != 0 && !duplicate.contains(&notice.id) { selectable.insert(index); }
        }
        let complete_unread = !has_zero && duplicate.is_empty() && inbox.unread > 0
            && u32::try_from(unread).ok() == Some(inbox.unread) && visible_unread == unread;
        Self { items, ordered, source_ids: seen, selectable, complete_unread }
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = (usize, &'a model::Notification)> + '_ {
        let items = self.items;
        self.ordered.iter().map(move |&index| (index, &items[index]))
    }

    pub(crate) fn complete_unread(&self) -> bool { self.complete_unread }

    pub(crate) fn matching_picture(
        &self, actor_matches: bool, id: u64, index: usize,
    ) -> Option<&'a model::Notification> {
        if !actor_matches || !self.selectable.contains(&index) { return None; }
        self.items.get(index).filter(|item| item.id == id)
    }
}

/// Navigation must refer to the same bounded timeline as paint, checked
/// independently against the fresh receiver snapshot and globally unique ID.
pub(crate) fn matching_visible_notice(
    actor_matches: bool, current: &[model::Notification], id: u64, index: usize,
) -> Option<&model::Notification> {
    let row = matching_notice(actor_matches, current, id, index, |n| n.id)?;
    notice_window_indices(current, MAX_NOTIFICATIONS, |n| n.time)
        .contains(&index).then_some(row)
}

/// Mark-all is a complete inbox operation, not a subset acknowledgement.
/// Require every unread ID to be in the rendered window as well as the
/// receiver's separate authenticated, frozen unread-cohort proof.
pub(crate) fn unread_cohort_in_notice_window(data: &model::Notifications) -> bool {
    let mut seen = std::collections::HashSet::new();
    if data.unread == 0 || data.items.iter().any(|n| n.id == 0 || !seen.insert(n.id)) {
        return false;
    }
    let actual = data.items.iter().filter(|n| !n.read).count();
    let visible = notice_window_indices(&data.items, MAX_NOTIFICATIONS, |n| n.time)
        .into_iter().filter(|&i| !data.items[i].read).count();
    u32::try_from(actual).ok() == Some(data.unread) && visible == actual
}

/// Accept only the exact original slot and ID from the current account snapshot.
/// A refresh/reorder invalidates the old selection; do not search by ID.
pub(crate) fn matching_notice<T>(
    actor_matches: bool,
    current: &[T],
    id: u64,
    index: usize,
    id_of: impl Fn(&T) -> u64,
) -> Option<&T> {
    if !actor_matches || id == 0 {
        return None;
    }
    let item = current.get(index).filter(|item| id_of(item) == id)?;
    // Steam IDs are expected to identify one notice. An ambiguous cache
    // cannot grant either a navigation or a read request.
    (current.iter().filter(|row| id_of(row) == id).take(2).count() == 1).then_some(item)
}

#[test]
fn m27u_notice_window_matches_paint_order_and_rejects_hidden_or_ambiguous_ids() {
    let mut data = model::Notifications {
        unread: 1,
        items: (0..MAX_NOTIFICATIONS + 3).map(|i| model::Notification {
            id: i as u64 + 1, time: 2000 - i as u64, read: true, ..Default::default()
        }).collect(), ..Default::default()
    };
    let late = data.items.len()-1;
    data.items[late].time = 3000;
    data.items[late].read = false;
    let id = data.items[late].id;
    let rows: Vec<_> = data.items.iter().enumerate().map(|(index,n)| NotificationRowItem {
        id:n.id, index, time:n.time, read:n.read, is_chat:false, invite_identity:None,
        preview_text:String::new(), age_label:String::new(),
    }).collect();
    let actual = notice_window_indices(&data.items, MAX_NOTIFICATIONS, |n| n.time);
    let painted: Vec<_> = order_notice_rows(&rows, |_| None).iter().map(|(_,r)| r.index).collect();
    assert_eq!(actual, painted);
    assert_eq!(actual[0], late);
    assert!(matching_visible_notice(true, &data.items, id, late).is_some());
    assert!(matching_visible_notice(false, &data.items, id, late).is_none());
    assert!(matching_visible_notice(true, &data.items, data.items[late-1].id, late-1).is_none());
    assert!(unread_cohort_in_notice_window(&data));
    data.items[late-1].read = false;
    data.unread = 2;
    assert!(!unread_cohort_in_notice_window(&data));
    data.items[late-1].read = true;
    data.unread = 1;
    data.items[late-1].id = id;
    assert!(matching_visible_notice(true, &data.items, id, late).is_none());
    assert!(!unread_cohort_in_notice_window(&data));
}

#[test]
fn w53_notice_frame_window_keeps_all_source_id_and_unread_proof() {
    let cap = MAX_NOTIFICATIONS;
    let mut inbox = model::Notifications {
        items: (0..cap + 4).map(|index| model::Notification {
            id: 20 + index as u64,
            time: if index < 2 { 1_767_225_599 } else { 1_767_225_599 - index as u64 },
            read: true,
            ..Default::default()
        }).collect(),
        unread: 1,
        ..Default::default()
    };
    let late = cap + 2;
    inbox.items[late].time = 1_767_225_600;
    inbox.items[late].read = false;
    let id = inbox.items[late].id;
    let hidden_id = inbox.items[cap + 3].id;
    let verify = |inbox: &model::Notifications, exact: bool, ambiguous: bool| {
        let window = NoticeWindow::new(Some(inbox));
        let slots: Vec<_> = window.rows().map(|(index, _)| index).collect();
        assert_eq!(slots.len(), cap);
        assert_eq!(&slots[..3], &[late, 0, 1], "equal seconds retain the original service ordinal");
        assert_eq!(window.complete_unread(), exact);
        assert_eq!(window.complete_unread(), unread_cohort_in_notice_window(inbox));
        assert_eq!(window.matching_picture(true, id, late).is_none(), ambiguous);
        assert!(window.matching_picture(true, id, 0).is_none());
        assert!(window.matching_picture(false, id, late).is_none());
        assert!(window.matching_picture(true, hidden_id, cap + 3).is_none());
    };
    verify(&inbox, true, false);
    inbox.items[cap + 3].read = false;
    inbox.unread += 1;
    verify(&inbox, false, false);
    inbox.items[cap + 3].read = true;
    inbox.unread -= 1;
    inbox.items[cap + 3].id = id;
    verify(&inbox, false, true);
    inbox.items[cap + 3].id = 0;
    verify(&inbox, false, false);
    let absent = NoticeWindow::new(None);
    assert!(!absent.complete_unread() && absent.rows().next().is_none());
}

/// Same account-specific permission as the legacy Mark-all receiver; use it
/// both for affordance construction and immediately before consuming intent.
pub(crate) const fn mark_all_allowed(
    actor_matches: bool,
    live: bool,
    demo: bool,
    unread: u32,
) -> bool {
    actor_matches && live && !demo && unread > 0
}

/// Opening an available row or receiving its real dispatch acceptance is
/// required in addition to the existing explicit unread readback authority.
pub(crate) const fn read_after_open(accepted: bool, mark_one: bool, same_refresh: bool) -> bool {
    accepted && mark_one && same_refresh
}

#[derive(Clone, Debug)]
pub(crate) struct NotificationRowItem {
    pub id: u64,
    pub index: usize,
    /// Actual service event timestamp; zero is unknown, not a date label.
    pub time: u64,
    /// Output of the existing privacy-aware host preview projector, never raw data.
    pub preview_text: String,
    /// Host-provided chat classification, identical to the existing shell projector.
    pub is_chat: bool,
    /// Opaque typed history witness supplied by the host, never derived from preview text.
    pub invite_identity: Option<Id>,
    pub age_label: String,
    pub read: bool,
}

/// Only the ordinary friend-request's effective native destination; never
/// preview text, a relative age, a typed chat invitation or an authority grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FriendRequestRouteWitness {
    Unavailable,
    Invites,
    Profile(SteamId),
}

#[derive(Clone, Debug)]
pub(crate) struct NotificationsModel {
    /// Receiving scope from current host, never reconstructed from preview data.
    pub owner_epoch: Option<(SteamId, u64)>,
    pub refresh: u64,
    pub unread: u32,
    pub can_mark_all: bool,
    pub do_not_disturb: bool,
    pub toast_messages: bool,
    pub hide_chat_previews: bool,
    pub pending_gifts: u32,
    pub pending_friends: u32,
    pub confirmations: u32,
    pub items: Vec<NotificationRowItem>,
    /// Kind-5 destinations of the same current service slots. Separate from
    /// typed-invite identity/aliasing; used only for input continuity.
    pub friend_request_routes: std::collections::HashMap<usize, FriendRequestRouteWitness>,
    /// Service slots with both a live open route and an exact typed invite witness.
    /// Presentation only; original service identities and counts stay intact.
    pub invite_alias_slots: std::collections::HashSet<usize>,
    /// Cache presence, not a substitute for the host's live authorization.
    pub service_available: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FriendRowItem {
    pub steam_id: SteamId,
    pub display_name: String,
    pub status_text: String,
    pub status_color: Color32,
    pub unread: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct FriendsModel {
    pub owner_epoch: (SteamId, u64),
    pub compact: bool,
    pub friends: Vec<FriendRowItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationSummaryKind {
    Gifts,
    FriendRequests,
    MobileConfirmations,
}

impl NotificationSummaryKind {
    /// Matches the legacy shell receiver's notification kinds.
    pub(crate) const fn steam_kind(self) -> u32 {
        match self {
            Self::Gifts => 2,
            Self::FriendRequests => 5,
            Self::MobileConfirmations => 26,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivityAction {
    ToggleNotificationPreferences,
    MarkAllRead,
    ToggleDoNotDisturb,
    ToggleChatToasts,
    ToggleHideChatPreviews,
    OpenNotificationsPage,
    OpenSummary(NotificationSummaryKind),
    /// The receiver must revalidate current account/snapshot and (index, id).
    /// A row selection does not itself authorize a new URL or mark anything.
    OpenNotification {
        id: u64,
        index: usize,
    },
    OpenFriendsPage,
    OpenChat(SteamId),
}

fn qa_id(key: &str) -> Id {
    Id::unique(("bp-qa", key))
}

fn notice_id(id: u64, index: usize) -> Id {
    Id::unique(("bp-qa-notification", id, index))
}

fn friend_id(id: SteamId) -> Id {
    Id::unique(("bp-qa-friend", id))
}


// Date groups use the actual timestamp and the OS's rule *for that event*
// (including DST), not the current offset or a translated relative-age label.
// The packed day is only a date-formatting key, not a replacement event time.
fn notice_local_day(unix: u64) -> Option<u64> {
    if unix == 0 { return None; }
    #[cfg(target_os = "linux")]
    {
        let Ok(clock) = libc::time_t::try_from(unix) else { return None; };
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: localtime_r writes only the provided caller-owned buffer.
        let offset = unsafe {
            if libc::localtime_r(&clock, tm.as_mut_ptr()).is_null() { return None; }
            tm.assume_init().tm_gmtoff as i64
        };
        return unix.checked_add_signed(offset).map(|time| time / 86400 * 86400);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SystemTimeToTzSpecificLocalTimeEx(zone: *const std::ffi::c_void,
                utc: *const SYSTEMTIME, local: *mut SYSTEMTIME) -> i32;
        }
        let (year, month, day) = ui::calendar_date(unix);
        let year = u16::try_from(year).ok()?;
        let wall = unix % 86400;
        let utc = SYSTEMTIME { wYear: year, wMonth: month as u16, wDay: day as u16,
            wDayOfWeek: 0, wHour: (wall / 3600) as u16, wMinute: (wall / 60 % 60) as u16,
            wSecond: (wall % 60) as u16, wMilliseconds: 0 };
        let mut local = std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
        // SAFETY: initialized UTC input; success initializes caller-owned local result.
        let local = unsafe {
            if SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, local.as_mut_ptr()) == 0 {
                return None;
            }
            local.assume_init()
        };
        return [-1_i64, 0, 1].into_iter()
            .filter_map(|delta| (unix / 86400 * 86400).checked_add_signed(delta * 86400))
            .find(|&candidate| ui::calendar_date(candidate)
                == (i64::from(local.wYear), u32::from(local.wMonth), u32::from(local.wDay)));
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    { None }
}

#[cfg(test)]
fn order_notice_rows(
    items: &[NotificationRowItem],
    day_of: impl Fn(u64) -> Option<u64>,
) -> Vec<(Option<u64>, &NotificationRowItem)> {
    let mut rows: Vec<_> = items.iter()
        .map(|row| (day_of(row.time), row)).collect();
    rows.sort_by(|a, b| b.1.time.cmp(&a.1.time)
        .then_with(|| b.0.cmp(&a.0))
        .then_with(|| a.1.index.cmp(&b.1.index)));
    rows.truncate(MAX_NOTIFICATIONS);
    rows
}

// The service slot is the receiver's original position before the local
// date ordering. Validate all model IDs once, including duplicates outside
// the visible viewport; never register an unknown/repeated slot as an action.
#[cfg(test)]
fn selectable_notice_slots(items: &[NotificationRowItem]) -> HashSet<usize> {
    let mut seen = std::collections::HashSet::new();
    let mut duplicates = std::collections::HashSet::new();
    for item in items {
        if !seen.insert(item.id) { duplicates.insert(item.id); }
    }
    items.iter().enumerate()
        .filter(|(slot, item)| item.index == *slot && item.id != 0 && !duplicates.contains(&item.id))
        .map(|(slot, _)| slot).collect()
}

#[cfg(test)]
fn notice_slot_selectable(model: &NotificationsModel, slots: &HashSet<usize>, item: &NotificationRowItem) -> bool {
    model.owner_epoch.is_some() && slots.contains(&item.index)
        && model.items.get(item.index).is_some_and(|actual| actual.id == item.id && actual.index == item.index)
}

fn notice_alias_identity(
    model: &NotificationsModel, selectable: bool, item: &NotificationRowItem,
) -> Option<Id> {
    use crate::bigpicture::screens::chat_invites::QamInviteNotice;
    let identity = item.invite_identity?;
    (model.service_available && item.is_chat && item.time != 0
        && model.invite_alias_slots.contains(&item.index)
        && selectable
        && Some(identity) != QamInviteNotice::Uncertain.identity()).then_some(identity)
}

#[cfg(test)]
fn order_display_notice_rows<'a>(
    model: &'a NotificationsModel, selectable: &HashSet<usize>,
    day_of: impl Fn(u64) -> Option<u64>,
) -> Vec<(Option<u64>, &'a NotificationRowItem)> {
    let mut representatives = std::collections::HashSet::new();
    let mut rows = order_notice_rows(&model.items, day_of);
    // Keep the service window exactly as before. An invalid row is not a
    // representative: it cannot consume the first legal route for this event.
    rows.retain(|(_, row)| notice_alias_identity(model, notice_slot_selectable(model, selectable, row), row)
        .is_none_or(|identity| representatives.insert(identity)));
    rows
}

struct PresentedNotice<'a> {
    day: Option<u64>,
    item: &'a NotificationRowItem,
    selectable: bool,
    alias_identity: Option<Id>,
}

impl<'a> PresentedNotice<'a> {
    fn new(model: &NotificationsModel, item: &'a NotificationRowItem, day: Option<u64>, selectable: bool) -> Self {
        use crate::bigpicture::screens::chat_invites::QamInviteNotice;
        // An exact inbox slot proves identity, not a live destination. Keep the
        // service row/read flag visible, but don't register an unrouteable invite.
        let selectable = selectable && item.invite_identity != QamInviteNotice::Uncertain.identity();
        Self { day, item, selectable, alias_identity: notice_alias_identity(model, selectable, item) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NoticeRowStamp {
    id: u64,
    index: usize,
    time: u64,
    day: Option<u64>,
    read: bool,
    is_chat: bool,
    invite_identity: Option<Id>,
    alias_identity: Option<Id>,
    friend_request_route: Option<FriendRequestRouteWitness>,
    selectable: bool,
}

// The view remembers only the opaque row IDs/slots and public read flags.
// Never retain, hash or infer identity from a private preview or relative-age
// translation. The current (ID,index) is still the only host action contract.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NoticeRoster {
    items: Vec<NoticeRowStamp>,
    owner_epoch: Option<(SteamId, u64)>,
    refresh: u64,
    unread: u32,
    can_mark_all: bool,
    service_available: bool,
    summary_counts: (u32, u32, u32),
    privacy: bool,
}

impl NoticeRoster {
    #[cfg(test)]
    fn from_model(model: &NotificationsModel, ordered: &[(Option<u64>, &NotificationRowItem)]) -> Self {
        let slots = selectable_notice_slots(&model.items);
        let presented: Vec<_> = ordered.iter().map(|&(day, item)|
            PresentedNotice::new(model, item, day, notice_slot_selectable(model, &slots, item)))
            .collect();
        Self::from_window(model, &presented)
    }

    fn from_window(model: &NotificationsModel, presented: &[PresentedNotice<'_>]) -> Self {
        Self {
            items: presented.iter().map(|row| {
                let n = row.item;
                NoticeRowStamp {
                    id: n.id, index: n.index, time: n.time, day: row.day, read: n.read, is_chat: n.is_chat,
                    invite_identity: n.invite_identity, alias_identity: row.alias_identity,
                    friend_request_route: model.friend_request_routes.get(&n.index).copied(),
                    selectable: row.selectable,
                }
            }).collect(),
            owner_epoch: model.owner_epoch,
            refresh: model.refresh,
            unread: model.unread,
            can_mark_all: model.can_mark_all,
            service_available: model.service_available,
            summary_counts: (model.pending_friends, model.pending_gifts, model.confirmations),
            privacy: model.hide_chat_previews,
        }
    }

    fn mark_all_present(&self) -> bool {
        self.service_available && self.can_mark_all && self.unread > 0
    }

    fn unique_row(&self, id: u64) -> Option<&NoticeRowStamp> {
        if id == 0 { return None; }
        let mut matches = self.items.iter().filter(|row| row.id == id);
        let first = matches.next()?;
        (first.selectable && matches.next().is_none()).then_some(first)
    }

    fn same_event(&self, old: &NoticeRowStamp) -> Option<&NoticeRowStamp> {
        self.unique_row(old.id).filter(|row| row.time == old.time && row.is_chat == old.is_chat
            && row.invite_identity == old.invite_identity)
    }

    #[cfg(test)]
    fn resolve_focus(&self, previous: &Self, current: Id) -> Option<Id> {
        self.resolve_focus_with_source(previous, current, |id| self.items.iter().any(|row| row.id == id))
    }

    fn resolve_focus_with_source(&self, previous: &Self, current: Id,
        source_contains: impl Fn(u64) -> bool,
    ) -> Option<Id> {
        // Count/readback may retire a real toolbar action without replacing
        // the roster. Prefer the still-existing preferences entry, never an
        // arbitrary first message or an invisible Mark-all target.
        if current == qa_id("mark-all") && previous.mark_all_present() && !self.mark_all_present() {
            return Some(qa_id("notification-preferences"));
        }
        for (key, old, new) in [
            ("friends", previous.summary_counts.0, self.summary_counts.0),
            ("gifts", previous.summary_counts.1, self.summary_counts.1),
            ("confirmations", previous.summary_counts.2, self.summary_counts.2),
        ] {
            if current == qa_id(key) && previous.service_available && old > 0 {
                // A surviving summary can move between the lead toolbar and
                // the timeline when another count retires. Reveal its real ID.
                let same_owner = self.owner_epoch.is_some() && self.owner_epoch == previous.owner_epoch;
                return Some(if same_owner && self.service_available && new > 0 { current }
                    else { qa_id("notification-preferences") });
            }
        }
        let old_slot = previous.items.iter().position(|row| notice_id(row.id, row.index) == current)?;
        let old = &previous.items[old_slot];
        let settings = qa_id("notification-preferences");
        // Readback must not transfer the previous card's focus to a new
        // notification that happens to use the same service ID.
        if !self.service_available || self.owner_epoch.is_none()
            || self.owner_epoch != previous.owner_epoch || previous.unique_row(old.id).is_none()
        {
            return Some(settings);
        }
        let same = if let Some(identity) = old.alias_identity {
            // Same typed event, a new legal service ID or slot. The roster's
            // retirement barrier still consumes the preceding A/touch release.
            self.items.iter().find(|row| row.alias_identity == Some(identity))
        } else {
            self.same_event(old)
        };
        if let Some(row) = same {
            return Some(notice_id(row.id, row.index));
        }
        // A typed invitation can expire or be revoked while Steam keeps its
        // notice (and unread flag). Only a surviving, previously adjacent
        // event may inherit focus; not that same slot's unavailable or
        // replacement card. Treat an uncorrelated invite as display-only here.
        let unavailable = crate::bigpicture::screens::chat_invites::QamInviteNotice::Uncertain.identity();
        if old.is_chat && old.invite_identity.is_some() && old.invite_identity != unavailable {
            let neighbor = previous.items.iter().enumerate()
                .filter(|&(slot, row)| slot != old_slot && row.time != 0
                    && row.invite_identity != unavailable && previous.unique_row(row.id).is_some())
                .filter_map(|(slot, row)| self.same_event(row).map(|current| (slot, current)))
                .min_by_key(|(slot, _)| (slot.abs_diff(old_slot), *slot < old_slot));
            return Some(neighbor.map_or(settings, |(_, row)| notice_id(row.id, row.index)));
        }
        // Use full-source absence, never just the bounded painted roster.
        // A fresh snapshot for this login can remove an unread row outright
        // (for example, a bulk clear with no intermediate read frame). Only
        // restore a surviving old neighbour, not the new card at its index.
        let fresh_removal = previous.service_available && previous.refresh != 0
            && self.refresh > previous.refresh && old.time != 0;
        if (old.read || fresh_removal) && !source_contains(old.id) {
            let next = previous.items[old_slot + 1..].iter()
                .chain(previous.items[..old_slot].iter().rev())
                .filter(|row| row.time != 0 && previous.unique_row(row.id).is_some())
                .find_map(|row| self.same_event(row));
            if let Some(row) = next {
                return Some(notice_id(row.id, row.index));
            }
        }
        Some(settings)
    }
}

#[derive(Clone)]
struct VisibleNoticeRoster {
    roster: NoticeRoster,
    preferences_open: bool,
    retired_frame: Option<u64>,
}

/// Distinguish authority continuity from layout/focus continuity. This is the
/// same exact comparison used immediately before retiring an actual gesture.
fn notice_roster_transition(previous: Option<&VisibleNoticeRoster>, roster: &NoticeRoster,
    preferences_open: bool, frame: u64) -> (bool, bool) {
    let changed = previous.is_some_and(|p| p.roster != *roster
        || p.preferences_open != preferences_open);
    let retired = changed || previous.is_some_and(|p| p.retired_frame == Some(frame));
    // A new server refresh or a changed ordinary friend-request route
    // invalidates gestures even with identical geometry. A route-only
    // change must not retarget or scroll the focused row.
    let layout_key = |n: &NoticeRowStamp| (
        n.id, n.index, n.time, n.day, n.is_chat, n.selectable, n.invite_identity, n.alias_identity,
    );
    let reflow = previous.is_some_and(|p|
        p.roster.items.iter().map(layout_key).ne(roster.items.iter().map(layout_key))
            || p.roster.owner_epoch != roster.owner_epoch || p.roster.summary_counts != roster.summary_counts
            || p.roster.service_available != roster.service_available
            || p.roster.mark_all_present() != roster.mark_all_present()
            || p.preferences_open != preferences_open);
    (retired, reflow)
}

fn notification_preference_child(id: Id) -> bool {
    ["mark-all", "notification-toasts", "chat-toasts", "hide-chat-previews", "notifications-page"]
        .into_iter().any(|key| qa_id(key) == id)
}

#[cfg(test)]
fn observe_notice_roster(ui: &Ui, focus: &mut Focus, active: bool, model: &NotificationsModel,
    ordered: &[(Option<u64>, &NotificationRowItem)], preferences_open: bool) {
    if !active || !ui.is_visible() || !ui.is_enabled() { return; }
    observe_presented_notice_roster(ui, focus, NoticeRoster::from_model(model, ordered), preferences_open,
        |id| model.items.iter().any(|row| row.id == id));
}

fn observe_presented_notice_roster(ui: &Ui, focus: &mut Focus, roster: NoticeRoster, preferences_open: bool,
    source_contains: impl Fn(u64) -> bool,
) {
    let ctx = ui.ctx();
    let viewport = ctx.viewport_id();
    let frame = ctx.cumulative_frame_nr();
    let key = ui.id().with(("w48-qam-notice-roster", viewport));
    let press_key = activity_press_key(ui, ActivityPressDomain::Notice);
    let current = focus.current;
    let (retired, destination) = ctx.data_mut(|data| {
        let previous = data.get_temp::<VisibleNoticeRoster>(key);
        let (retired, reflow) = notice_roster_transition(previous.as_ref(), &roster, preferences_open, frame);
        let destination = if reflow {
            previous.as_ref().and_then(|p| current.and_then(|current| {
                if p.preferences_open && !preferences_open && notification_preference_child(current) {
                    Some(qa_id("notification-preferences"))
                } else {
                    roster.resolve_focus_with_source(&p.roster, current, &source_contains)
                }
            }))
        } else { None };
        if retired { data.remove::<NoticePress>(press_key); }
        data.insert_temp(key, VisibleNoticeRoster { roster, preferences_open, retired_frame: retired.then_some(frame) });
        (retired, destination)
    });
    if retired {
        // A controller edge prepared on the previous roster and any old
        // pointer release are not permission for the newly painted list.
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
        if let Some(destination) = destination {
            focus.redirect_direction(destination);
        }
    }
}

// Friend cards expose stable opaque IDs. Retire the visual gesture on a
// reorder, removal or density change without retaining any names or text.
#[derive(Clone, PartialEq, Eq)]
struct FriendRoster {
    owner_epoch: (SteamId, u64),
    compact: bool,
    ids: Vec<SteamId>,
}

impl FriendRoster {
    fn from_model(model: &FriendsModel) -> Self {
        Self { owner_epoch: model.owner_epoch, compact: model.compact, ids: model.friends.iter().map(|f| f.steam_id).collect() }
    }

    fn resolve_focus(&self, previous: &Self, current: Id) -> Option<Id> {
        let id = *previous.ids.iter().find(|&&id| friend_id(id) == current)?;
        let unique = |ids: &[SteamId]| ids.iter().filter(|&&i| i == id).take(2).count() == 1;
        Some(if self.owner_epoch == previous.owner_epoch && id != 0 && unique(&previous.ids) && unique(&self.ids) {
            friend_id(id)
        } else {
            qa_id("friends-page")
        })
    }
}

#[derive(Clone)]
struct VisibleFriendRoster {
    roster: FriendRoster,
    retired_frame: Option<u64>,
}

fn observe_friend_roster(ui: &Ui, focus: &mut Focus, active: bool, model: &FriendsModel) {
    if !active || !ui.is_visible() || !ui.is_enabled() { return; }
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let key = ui.id().with(("w51-qam-friend-roster", ctx.viewport_id()));
    let press_key = activity_press_key(ui, ActivityPressDomain::Friend);
    let roster = FriendRoster::from_model(model);
    let current = focus.current;
    let (retired, destination) = ctx.data_mut(|data| {
        let previous = data.get_temp::<VisibleFriendRoster>(key);
        let changed = previous.as_ref().is_some_and(|p| p.roster != roster);
        let retired = changed || previous.as_ref().is_some_and(|p| p.retired_frame == Some(frame));
        let destination = if changed {
            previous.as_ref().and_then(|p| current.and_then(|id| roster.resolve_focus(&p.roster, id)))
        } else { None };
        if retired { data.remove::<NoticePress>(press_key); }
        data.insert_temp(key, VisibleFriendRoster { roster, retired_frame: retired.then_some(frame) });
        (retired, destination)
    });
    if retired {
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
        if let Some(id) = destination { focus.redirect_direction(id); }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SoundtrackAction {
    Previous,
    Pause,
    Resume,
    Next,
}

pub(crate) fn soundtrack_controls(
    paused: bool,
    can_previous: bool,
    can_next: bool,
) -> [(SoundtrackAction, bool); 3] {
    [
        (SoundtrackAction::Previous, can_previous),
        (if paused { SoundtrackAction::Resume } else { SoundtrackAction::Pause }, true),
        (SoundtrackAction::Next, can_next),
    ]
}

impl SoundtrackAction {
    fn caption(self) -> &'static str {
        match self {
            Self::Previous => t!("Previous"),
            Self::Pause => t!("Pause"),
            Self::Resume => t!("Resume"),
            Self::Next => t!("Next"),
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Previous => icons::CARET_LEFT,
            Self::Pause => "\u{E39E}", // existing pause glyph in the bundled icon font
            Self::Resume => icons::PLAY,
            Self::Next => icons::CARET_RIGHT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SoundtrackCardIntent {
    Details,
    Transport(SoundtrackAction),
}

/// One current AppID only; Library owns the existing managed album resolver.
pub(crate) fn soundtrack_cover(
    ui: &Ui, app: &crate::app::SteamApp, current: model::AppId, rect: Rect,
) -> Option<egui::load::SizedTexture> {
    super::super::library::qam_managed_album_cover_texture(ui, app, current, rect)
}

#[derive(Clone, Copy)]
struct SoundtrackTitleFocus { signature:Id, started:f64, last:f64, frame:u64 }
const SOUNDTRACK_TITLE_TICK:std::time::Duration = std::time::Duration::from_millis(50);

fn soundtrack_title_elapsed(ui:&Ui, signature:Id, focused:bool)->Option<f64> {
    let ctx=ui.ctx();
    let frame=ctx.cumulative_frame_nr();
    let key=ui.id().with(("qam-soundtrack-title-reveal",ctx.viewport_id()));
    let now=ui.input(|i|i.time);
    ctx.data_mut(|data| {
        if !focused || !now.is_finite() {
            data.remove::<SoundtrackTitleFocus>(key);
            return None;
        }
        // Reentering this tab, replacing metadata/cover or changing geometry
        // starts at the readable beginning, never the old track's offset.
        let started=data.get_temp::<SoundtrackTitleFocus>(key).filter(|old|
            old.signature==signature && frame>=old.frame && frame-old.frame<=1
            && now>=old.last && now-old.last<=1.0).map_or(now,|old|old.started);
        data.insert_temp(key,SoundtrackTitleFocus{signature,started,last:now,frame});
        Some(now-started)
    })
}

/// Register the card's real controls once. Clipped or unarmed items can be
/// revealed using focus, but no pointer or confirm may dispatch from them.
pub(crate) fn soundtrack_card(
    rows: &mut super::super::super::menu::DrawerRows<'_>,
    card: Rect,
    layout: super::panel_paint::SoundtrackCardLayout,
    title: &str,
    album: Option<&str>,
    cover: Option<egui::load::SizedTexture>,
    identity: Id,
    detail_id: Option<Id>,
    controls: [(SoundtrackAction, bool); 3],
    detail_armed: bool,
    transport_armed: bool,
) -> (Option<SoundtrackCardIntent>, bool) {
    let viewport = rows.clip.intersect(rows.ui.clip_rect());
    let mut intent = None;
    let mut pressed = false;
    let mut summary_focused = false;
    if let (Some(id), Some(album)) = (detail_id, album) {
        let rect = layout.title;
        let complete = super::rail::complete_activity_row(rect, viewport).is_some();
        let live = detail_armed && complete && rows.active;
        let hit = rows.focus.item(
            rows.ui, id, rect, if live { rect } else { Rect::NOTHING }, rows.place,
        );
        let pointer_ok = activity_pointer_allows(
            rows.ui, ActivityPressDomain::Soundtrack, id, rect, live, hit.response.as_ref(),
        );
        if let Some(response) = hit.response {
            let label = format!("{title}\n{album}");
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
            let _ = response.on_hover_text(label);
        }
        summary_focused = hit.focused && complete;
        if hit.focused {
            rows.focus.hide_ring();
        }
        pressed |= hit.activated;
        if live && hit.activated && pointer_ok {
            intent = Some(SoundtrackCardIntent::Details);
        }
    }
    let visual = std::array::from_fn(|i| {
        let (action, available) = controls[i];
        let rect = layout.controls[i];
        let complete = super::rail::complete_activity_row(rect, viewport).is_some();
        let mut focused = false;
        if available {
            let live = transport_armed && complete && rows.active;
            let id = identity.with(action);
            let hit = rows.focus.item(
                rows.ui,
                id,
                rect,
                if live { rect } else { Rect::NOTHING },
                rows.place,
            );
            // Prior-pass egui pointer bounds are insufficient after a relayout
            // or stale playback: require the start and release under this ID.
            let pointer_ok = activity_pointer_allows(
                rows.ui, ActivityPressDomain::Soundtrack, id, rect, live, hit.response.as_ref(),
            );
            if let Some(response) = hit.response {
                let label = action.caption();
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
                let _ = response.on_hover_text(label);
            }
            focused = hit.focused && complete;
            if hit.focused {
                rows.focus.hide_ring();
            }
            pressed |= hit.activated;
            if live && hit.activated && pointer_ok && intent.is_none() {
                intent = Some(SoundtrackCardIntent::Transport(action));
            }
        }
        super::panel_paint::SoundtrackControlVisual { glyph: action.glyph(), available, focused }
    });
    let painter = rows.ui.painter().with_clip_rect(viewport);
    let signature=Id::new((identity,detail_id,title,album,cover.as_ref().map(|texture|texture.id),
        layout.title.min.x.to_bits(),layout.title.min.y.to_bits(),layout.title.max.x.to_bits(),
        layout.title.max.y.to_bits(),rows.s.to_bits(),rows.ui.ctx().pixels_per_point().to_bits()));
    let elapsed=soundtrack_title_elapsed(rows.ui,signature,summary_focused && rows.active);
    if super::panel_paint::paint_soundtrack_card(
        &painter, card, layout, title, album, cover, summary_focused, visual, rows.s, elapsed,
    ) && !rows.ui.ctx().will_discard() {
        // Only a truly focused, visible, overflowing lane may wake the drawer.
        let ctx=rows.ui.ctx();
        ctx.request_repaint_after_for(SOUNDTRACK_TITLE_TICK,ctx.viewport_id());
    }
    (intent, pressed)
}

#[test]
fn w52_soundtrack_summary_registers_exact_a_and_touch_at_narrow_150_percent() {
    use egui::{Event, Modifiers, PointerButton, Pos2};
    use super::super::super::menu::DrawerRows;

    for (scale, width, with_cover) in [
        (1.0, 268.0, false), (1.0, 268.0, true),
        (1.5, 157.0, false), (1.5, 157.0, true),
        (1.5, 268.0, false), (1.5, 268.0, true),
    ] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let art = ctx.load_texture("synthetic album block",
            egui::ColorImage::filled([8, 8], Color32::RED), egui::TextureOptions::NEAREST);
        let cover = with_cover.then(|| egui::load::SizedTexture::from_handle(&art));
        let theme = ui::Theme::daylight();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(550.0, 500.0));
        let card = Rect::from_min_size(pos2(40.0, 50.0), vec2(width, 138.0 * scale));
        let layout = super::panel_paint::SoundtrackCardLayout::new(card, scale, true).unwrap();
        assert!(layout.title.is_positive() && card.contains_rect(layout.title));
        assert!(layout.controls.iter().all(|button| {
            button.is_positive() && card.contains_rect(*button) && button.top() > layout.title.bottom()
        }));
        let sliced = Rect::from_min_max(screen.min, pos2(layout.title.right() - 2.0, screen.bottom()));
        let old = Id::new("fake-detail/9");
        let replacement = Id::new("fake-detail/10");
        let transport = Id::new("fake-controls");
        // Both the cover art and the original text-only row must retain
        // exactly the same detail intent/press fencing and transport priority.
        let pos = if with_cover { layout.cover_rect(scale).unwrap().center() } else { layout.title.center() };
        let button = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut focus = Focus::default();
        let mut frame = |clip, id, selected, armed, a, events| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                if a {
                    focus.current = Some(selected);
                    focus.by_pointer = false;
                }
                focus.begin(ui, None, a);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip, span: Rangef::new(card.left(), card.right()),
                    y: card.top(), s: scale, active: true, place: Place::Page, open_style: true,
                };
                (intent, _) = soundtrack_card(
                    &mut rows, card, layout, "曲目 длинное название για δοκιμή", Some("Álbum de prueba очень длинное"),
                    cover, transport, Some(id), soundtrack_controls(false, true, true), armed, true,
                );
                assert!(rows.focus.exists(id)); // even clipped: retained for focus reveal
            });
            textures.finish(&mut out);
            intent
        };
        assert_eq!(frame(sliced, old, old, true, true, vec![]), None);
        assert_eq!(frame(screen, old, old, false, true, vec![]), None);
        assert_eq!(frame(screen, old, old, true, true, vec![]), Some(SoundtrackCardIntent::Details));
        assert_eq!(frame(screen, old, transport.with(SoundtrackAction::Pause), true, true, vec![]),
            Some(SoundtrackCardIntent::Transport(SoundtrackAction::Pause)));
        assert_eq!(frame(screen, old, old, true, false, vec![Event::PointerMoved(pos)]), None);
        assert_eq!(frame(screen, old, old, true, false, vec![button(true)]), None);
        assert_eq!(frame(sliced, old, old, true, false, vec![button(false)]), None);
        assert_eq!(frame(screen, old, old, true, false, vec![]), None);
        assert_eq!(frame(screen, old, old, true, false, vec![button(true)]), None);
        assert_eq!(frame(screen, replacement, replacement, true, false, vec![button(false)]), None);
        assert_eq!(frame(screen, replacement, replacement, true, false, vec![]), None);
        assert_eq!(frame(screen, replacement, replacement, true, false, vec![button(true)]), None);
        assert_eq!(frame(screen, replacement, replacement, true, false, vec![button(false)]),
            Some(SoundtrackCardIntent::Details));
    }
}

#[test]
fn w53_soundtrack_title_repaint_tracks_only_real_focused_overflow_and_resets() {
    use super::super::super::menu::DrawerRows;
    use std::time::Duration;
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx,true);
    let mut textures=crate::test_textures::FrameTextures::default();
    let theme=ui::Theme::daylight();
    let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(720.0,500.0));
    let card=Rect::from_min_size(pos2(40.0,50.0),vec2(157.0,207.0));
    let layout=super::panel_paint::SoundtrackCardLayout::new(card,1.5,true).unwrap();
    let detail=Id::new("synthetic-detail");let transport=Id::new("synthetic-transport");
    let mut focus=Focus::default();
    let mut now=0.0;
    let long_album="Synthetic album caption with additional invented words and symbols".repeat(3);
    let long_title="Synthetic track caption with additional invented words and symbols".repeat(3);
    let mut frame=|selected:Id,active:bool,clip:Rect,album:&str,title:&str| {
        now+=0.2;
        let mut outcome=None;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(now),focused:true,..Default::default()},|ui| {
            focus.current=Some(selected);focus.by_pointer=false;focus.begin(ui,None,false);
            let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip,span:Rangef::new(card.left(),card.right()),
                y:card.top(),s:1.5,active,place:Place::Page,open_style:true};
            (outcome,_)=soundtrack_card(&mut rows,card,layout,title,Some(album),None,transport,Some(detail),
                soundtrack_controls(false,true,true),true,true);
        });
        textures.finish(&mut out);
        assert!(outcome.is_none(),"metadata observation is not a transport action");
        let delay=out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        let first_x=out.shapes.iter().find_map(|shape|match &shape.shape{
            egui::Shape::Text(text) if text.galley.text()==album=>Some(text.pos.x),_=>None});
        (delay,first_x)
    };
    // Settle unrelated egui startup/focus redraws, then inspect actual output.
    let transport_focus=transport.with(SoundtrackAction::Pause);
    let mut idle=Duration::ZERO;
    for _ in 0..8{idle=frame(transport_focus,true,screen,&long_album,&long_title).0;}
    assert_eq!(idle,Duration::MAX,"unfocused metadata adds no idle wake");
    let start=frame(detail,true,screen,&long_album,&long_title).1.unwrap();
    let mut focused=(Duration::MAX,None);
    for _ in 0..8{focused=frame(detail,true,screen,&long_album,&long_title);}
    assert!(focused.0>Duration::ZERO && focused.0<=SOUNDTRACK_TITLE_TICK);
    assert!(focused.1.unwrap()<start-1.0);
    for _ in 0..8{idle=frame(transport_focus,true,screen,&long_album,&long_title).0;}
    assert_eq!(idle,Duration::MAX,"loss of focus stops title wakeups");
    let reset=frame(detail,true,screen,&long_album,&long_title).1.unwrap();
    assert_eq!(reset,start,"reentry starts at the readable text beginning");
    for _ in 0..8{focused=frame(detail,true,screen,&long_album,&long_title);}
    assert!(focused.1.unwrap()<start-1.0);
    let new_title=format!("{long_title} new synthetic identity");
    assert_eq!(frame(detail,true,screen,&long_album,&new_title).1.unwrap(),start,
        "metadata replacement while focused must restart the reveal");
    for _ in 0..8{idle=frame(detail,true,screen,"A","B").0;}
    assert_eq!(idle,Duration::MAX,"focused but fitting title has no wakeup");
    let clipped=Rect::from_min_max(screen.min,pos2(layout.title.right()-2.0,screen.bottom()));
    for _ in 0..8{idle=frame(detail,true,clipped,&long_album,&long_title).0;}
    assert_eq!(idle,Duration::MAX,"partially visible summary cannot animate");
    for _ in 0..8{idle=frame(detail,false,screen,&long_album,&long_title).0;}
    assert_eq!(idle,Duration::MAX,"inactive drawer cannot animate");
}

#[test]
fn w44_soundtrack_actions_follow_only_the_displayed_readback() {
    use SoundtrackAction::*;
    assert_eq!(soundtrack_controls(false, false, true), [(Previous, false), (Pause, true), (Next, true)]);
    assert_eq!(soundtrack_controls(true, true, false), [(Previous, true), (Resume, true), (Next, false)]);
}


fn record(slot: &mut Option<ActivityAction>, activated: bool, intent: ActivityAction) {
    if activated && slot.is_none() {
        *slot = Some(intent);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewKind {
    Notice,
    Friend { compact: bool },
}

#[derive(Clone, Copy, Debug, Hash)]
enum ActivityPressDomain {
    Notice,
    Friend,
    Lobby,
    Soundtrack,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    AudioOutput,
}

#[derive(Clone, Copy)]
struct NoticePress {
    id: Id,
    rect: Rect,
    frame: u64,
    touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
}

// Inspect the receipt already created by the real drawer. Never register a widget,
// synthesize a press or acquire the Context again inside its data lock.
#[cfg(test)]
pub(in crate::bigpicture) fn existing_notice_press(ui: &Ui)
    -> Option<(Id, Rect, u64, Option<(egui::TouchDeviceId, egui::TouchId)>)>
{
    let key = activity_press_key(ui, ActivityPressDomain::Notice);
    ui.ctx().data(|data| data.get_temp::<NoticePress>(key))
        .map(|held| (held.id, held.rect, held.frame, held.touch))
}

#[derive(Default)]
struct NoticeContact {
    press: Option<egui::Pos2>,
    release: Option<egui::Pos2>,
    touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
    touch_start: bool,
    touch_end: bool,
    invalid: bool,
}

impl NoticeContact {
    fn from_events(events: &[egui::Event], rect: Rect) -> Self {
        use egui::{Event, PointerButton, TouchPhase};
        let mut input = Self::default();
        for event in events {
            match *event {
                Event::WindowFocused(false) => input.invalid = true,
                // Touch-up emits a primary release before PointerGone.
                // Loss before that edge cancels the contact even when a
                // delayed release is delivered in this same frame.
                Event::PointerGone => input.invalid |= input.release.is_none(),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                    input.invalid |= pressed && input.release.is_some();
                    let point = if pressed { &mut input.press } else { &mut input.release };
                    input.invalid |= point.replace(pos).is_some();
                }
                Event::Touch { device_id, id, phase, pos, .. } => {
                    let id = (device_id, id);
                    input.invalid |= input.touch.replace(id).is_some_and(|old| old != id);
                    match phase {
                        TouchPhase::Start => {
                            input.invalid |= input.touch_start || input.touch_end || !rect.contains(pos);
                            input.touch_start = true;
                        }
                        TouchPhase::End => {
                            input.invalid |= input.touch_end || !rect.contains(pos);
                            input.touch_end = true;
                        }
                        TouchPhase::Cancel => input.invalid = true,
                        TouchPhase::Move => {}
                    }
                }
                _ => {}
            }
        }
        input
    }
}

fn activity_press_key(ui: &Ui, domain: ActivityPressDomain) -> Id {
    ui.id().with(("qam-activity-press", domain, ui.ctx().viewport_id()))
}

// An offscreen notice has no pointer response or fresh contact to inspect.
// Retire only its own held token, avoiding an input-event scan for every
// clipped row in a long drawer while preserving the existing gesture rule.
fn retire_offscreen_notice_contact(ui: &Ui, id: Id) {
    let key = activity_press_key(ui, ActivityPressDomain::Notice);
    ui.ctx().data_mut(|data| {
        if data.get_temp::<NoticePress>(key).is_some_and(|held| held.id == id) {
            data.remove::<NoticePress>(key);
        }
    });
}

/// Egui may attribute a release using the previous pass's widget bounds.
/// The host still validates (index, id) for routing; this visual receipt
/// additionally prevents an older press following the row through a relayout.
fn activity_pointer_allows(
    ui: &Ui,
    domain: ActivityPressDomain,
    id: Id,
    rect: Rect,
    active: bool,
    response: Option<&egui::Response>,
) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let key = activity_press_key(ui, domain);
    #[cfg(test)]
    if matches!(domain, ActivityPressDomain::Notice) {
        crate::bigpicture::quick_access::m41n_notice::row_hit(ctx, id, rect, response.is_some());
    }
    let (input, down) =
        ui.input(|i| (NoticeContact::from_events(&i.events, rect), i.pointer.primary_down()));
    let clicked = response.is_some_and(|r| r.clicked());
    let pointer_click = clicked
        && (input.release.is_some() || response.is_some_and(|r| r.interact_pointer_pos().is_some()));
    let eligible = active && ui.is_visible() && ui.is_enabled()
        && rect.is_positive() && rect.is_finite() && !ctx.will_discard();
    ctx.data_mut(|data| {
        let previous = data.get_temp::<NoticePress>(key);
        let same = previous.filter(|old| {
            old.id == id && old.rect == rect && eligible && !input.invalid
                && (old.frame == frame || old.frame.checked_add(1) == Some(frame))
                && input.touch.is_none_or(|touch| old.touch == Some(touch))
        });
        let fresh = eligible && !input.invalid
            && input.press.is_some_and(|pos| rect.contains(pos))
            && (input.touch.is_none() || input.touch_start)
            && response.is_some_and(|r| r.is_pointer_button_down_on() || r.clicked());
        if previous.is_some_and(|old| old.id == id) {
            data.remove::<NoticePress>(key);
        }
        if eligible && down && input.release.is_none() {
            if fresh {
                data.insert_temp(key, NoticePress { id, rect, frame, touch: input.touch });
            } else if let Some(old) = same {
                data.insert_temp(key, NoticePress { frame, ..old });
            }
        }
        if !pointer_click {
            return true;
        }
        if !eligible || input.invalid || !input.release.is_some_and(|pos| rect.contains(pos)) {
            return false;
        }
        let contact = if fresh {
            input.touch
        } else if let Some(old) = same.filter(|_| input.press.is_none()) {
            old.touch
        } else {
            return false;
        };
        match contact {
            Some(touch) => input.touch == Some(touch) && input.touch_end,
            None => input.touch.is_none(),
        }
    })
}

// A level/seek rail commits once, on a release that began on the same
// presented rail and stayed in its horizontal touch band. A vertical scroll,
// lost contact, offscreen frame, changed geometry or replacement ID cancels.
#[derive(Clone, Copy)]
struct SoundtrackRailHold {
    row: Rect, band: Rect, frame: u64, touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
}
impl SoundtrackRailHold {
    fn same(self, row:Rect, band:Rect, frame:u64, touch:Option<(egui::TouchDeviceId,egui::TouchId)>) -> bool {
        self.row == row && self.band == band && (self.frame == frame || self.frame.checked_add(1) == Some(frame))
            && touch.is_none_or(|id| self.touch == Some(id))
    }
}
fn soundtrack_rail_fraction(band:Rect, track:Rect, at:egui::Pos2) -> Option<f64> {
    (band.is_finite() && band.is_positive() && band.contains(at) && track.is_finite() && track.width() > 0.0)
        .then(|| f64::from(((at.x - track.left()) / track.width()).clamp(0.0, 1.0)))
}
#[test]
fn qam_soundtrack_scrub_needs_same_visible_geometry_and_consecutive_contact() {
    for scale in [1.0,1.25,1.42,1.5] {
        for width in [157.0,268.0,300.0] {
            let row=Rect::from_min_size(pos2(10.0,20.0),vec2(width,64.0*scale));
            let track=Rect::from_min_max(pos2(row.left()+12.0*scale,row.bottom()-21.0*scale),
                pos2(row.right()-12.0*scale,row.bottom()-18.0*scale));
            let band=track.expand(5.0*scale);
            let held=SoundtrackRailHold{row,band,frame:10,touch:None};
            assert!(held.same(row,band,11,None)); assert!(!held.same(row,band,12,None));
            assert!(!held.same(row.translate(vec2(1.0,0.0)),band,11,None));
            assert!(!held.same(row,band.shrink(1.0),11,None));
            for (p,v) in [(track.left_center(),0.0),(track.center(),0.5),(track.right_center(),1.0)] {
                assert!((soundtrack_rail_fraction(band,track,p).unwrap()-v).abs()<0.00001);
            }
            assert!(soundtrack_rail_fraction(band,track,row.min).is_none());
            assert!(soundtrack_rail_fraction(band,Rect::NOTHING,track.center()).is_none());
        }
    }
}

// Inspect the trajectory, not just the begin/end coordinates. Other activity
// rows deliberately keep their existing click policy.
fn soundtrack_rail_excursion(events: &[egui::Event], band: Rect, mut tracking: bool) -> bool {
    use egui::{Event, PointerButton, TouchPhase};
    for event in events {
        match *event {
            Event::PointerButton { button: PointerButton::Primary, pressed, .. } => {
                tracking = pressed;
            }
            Event::Touch { phase: TouchPhase::Start, .. } => tracking = true,
            Event::PointerMoved(pos) | Event::Touch { phase: TouchPhase::Move, pos, .. }
                if tracking && !band.contains(pos) => return true,
            _ => {}
        }
    }
    false
}

pub(crate) fn soundtrack_rail_release(
    ui: &Ui, id: Id, row: Rect, track: Rect, scale: f32, live: bool, response: Option<&egui::Response>,
) -> Option<f64> {
    let band = Rect::from_min_max(pos2(row.left(), track.center().y - 14.0 * scale),
        pos2(row.right(), track.center().y + 14.0 * scale)).intersect(row);
    let key = ui.id().with(("qam-soundtrack-rail", ui.ctx().viewport_id(), id));
    let frame = ui.ctx().cumulative_frame_nr();
    // Take the input snapshot before the context data write lock.
    let (input, down, point, excursions) = ui.input(|i| (
        NoticeContact::from_events(&i.events, band),
        i.pointer.primary_down(),
        i.pointer.interact_pos(),
        [soundtrack_rail_excursion(&i.events, band, false),
         soundtrack_rail_excursion(&i.events, band, true)],
    ));
    let eligible = live && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard()
        && track.is_finite() && track.width() > 0.0 && !input.invalid;
    ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<SoundtrackRailHold>(key);
        data.remove::<SoundtrackRailHold>(key);
        if !eligible { return None; }
        let same = previous.filter(|old| old.same(row, band, frame, input.touch));
        if excursions[usize::from(same.is_some())] {
            return None;
        }
        let start = input.press.is_some_and(|p| band.contains(p)) && (input.touch.is_none() || input.touch_start)
            && response.is_some_and(|r| r.is_pointer_button_down_on() || r.clicked());
        let contact = if start { Some(input.touch) } else if input.press.is_none() { same.map(|h| h.touch) } else { None }?;
        if let Some(end) = input.release {
            if !band.contains(end) || contact != input.touch || (contact.is_some() && !input.touch_end) { return None; }
            return soundtrack_rail_fraction(band,track,end);
        }
        if down && point.is_some_and(|p| band.contains(p)) {
            data.insert_temp(key, SoundtrackRailHold { row, band, frame, touch: contact });
        }
        None
    })
}

#[test]
fn m29j_soundtrack_rail_cancels_same_frame_vertical_excursion() {
    use egui::{Event, Modifiers, PointerButton, Sense, TouchDeviceId, TouchId, TouchPhase};
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 350.0));
    let row = Rect::from_min_max(pos2(30.0, 30.0), pos2(300.0, 100.0));
    let track = Rect::from_min_max(pos2(40.0, 60.0), pos2(290.0, 64.0));
    let inside = track.center();
    let outside = pos2(inside.x, 88.0);
    let end = pos2(inside.x + 2.0, inside.y);
    let id = Id::new("m29j-real-rail");
    let touch = |phase, id, pos| Event::Touch {
        device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
    };
    let button = |pressed, pos| Event::PointerButton {
        pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
    };
    let start = || vec![Event::PointerMoved(inside), button(true, inside), touch(TouchPhase::Start, 1, inside)];
    let release = |id| vec![button(false, end), touch(TouchPhase::End, id, end), Event::PointerGone];
    let draw = |events, id| {
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            let response = ui.interact(row, id, Sense::click());
            result = soundtrack_rail_release(ui, id, row, track, 1.0, true, Some(&response));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        result
    };
    assert_eq!(draw(vec![], id), None);
    for travel in [
        vec![touch(TouchPhase::Move, 1, outside), touch(TouchPhase::Move, 1, end)],
        vec![Event::PointerMoved(outside), Event::PointerMoved(end)],
    ] {
        let mut batched = start();
        batched.extend(travel.clone());
        batched.extend(release(1));
        assert_eq!(draw(batched, id), None);
        assert_eq!(draw(start(), id), None);
        let mut returning = travel;
        returning.extend(release(1));
        assert_eq!(draw(returning, id), None);
    }
    assert_eq!(draw(start(), id), None);
    let mut horizontal = vec![Event::PointerMoved(end), touch(TouchPhase::Move, 1, end)];
    horizontal.extend(release(1));
    assert!(draw(horizontal, id).is_some(), "only an independent in-band release commits");
    assert_eq!(draw(vec![], id), None);
    assert_eq!(draw(start(), id), None);
    assert_eq!(draw(release(2), id), None);
    assert_eq!(draw(start(), id), None);
    assert_eq!(draw(release(1), id.with("replacement")), None);
    assert_eq!(draw(vec![], id), None);
    assert_eq!(draw(start(), id), None);
    let mut lost = vec![Event::WindowFocused(false)];
    lost.extend(release(1));
    assert_eq!(draw(lost, id), None);
}

pub(crate) fn soundtrack_toggle_allows(ui: &Ui, id: Id, row: Rect, live: bool,
    response: Option<&egui::Response>) -> bool {
    activity_pointer_allows(ui, ActivityPressDomain::Soundtrack, id, row, live, response)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn audio_output_pointer_allows(
    ui: &Ui, id: Id, rect: Rect, active: bool, response: Option<&egui::Response>,
) -> bool {
    activity_pointer_allows(ui, ActivityPressDomain::AudioOutput, id, rect, active, response)
}

struct Preview<'a> {
    title: &'a str,
    meta: &'a str,
    status_color: Color32,
    unread_dot: bool,
    unread_count: usize,
}

// Independent paint clips keep glyph overhang out of thumbnails, unread badges and metadata.
fn preview_text_bands(visible: Rect, left: f32, right: f32, split: f32) -> (Rect, Rect) {
    let column = Rect::from_min_max(pos2(left, visible.top()), pos2(right, visible.bottom()))
        .intersect(visible);
    (Rect::from_min_max(column.min, pos2(column.right(), split.min(column.bottom()))),
     Rect::from_min_max(pos2(column.left(), split.max(column.top())), column.max))
}

struct Rows<'a> {
    ui: &'a Ui,
    focus: &'a mut Focus,
    clip: Rect,
    viewport: Rect,
    span: Rangef,
    y: f32,
    scale: f32,
    active: bool,
    place: Place,
    gap12: Option<super::Gap12>,
    press_domain: ActivityPressDomain,
}

fn wide_notice_timeline(span: Rangef, scale: f32) -> bool {
    span.span() >= (320.0 * scale).max(320.0)
}

// A zero-leading timeline image begins at the exact stored row edge, not
// a reconstituted center minus half-width. The latter can be one ULP *outside*
// the row at a fractional scale and accidentally suppress the entire image.
// Do not loosen the complete-card or image containment guards.
fn activity_thumbnail(row: Rect, size: f32, leading: f32) -> Rect {
    let left = row.left() + leading;
    let top = row.top() + (row.height() - size) * 0.5;
    Rect::from_min_max(pos2(left, top), pos2(left + size, top + size))
}

/// Fit the same wrapped title the row actually paints. On a short or narrow
/// high-scale card don't let a clip bisect the last glyph/line: choose a
/// measured line count and font that has room, preserving the normal pitch.
fn notice_title_fit(p: &egui::Painter, title: &str, font: egui::FontId, width: f32, height: f32) -> (egui::FontId, usize) {
    use egui::text::LayoutJob;
    let measure = |font: egui::FontId, rows| {
        let mut job = LayoutJob::simple(title.to_owned(), font, SpPalette::HIGH_EMPHASIS, width.max(1.0));
        job.wrap.max_rows = rows;
        job.wrap.overflow_character = Some('\u{2026}');
        p.layout_job(job).size().y
    };
    for rows in [2, 1] {
        if measure(font.clone(), rows) <= height {
            return (font, rows);
        }
    }
    let mut fitted = font;
    fitted.size = fitted.size.min((height * 0.72).max(1.0));
    for _ in 0..3 {
        let measured = measure(fitted.clone(), 1);
        if measured <= height || !measured.is_finite() || measured <= 0.0 { break; }
        fitted.size = (fitted.size * (height / measured * 0.95)).max(1.0);
    }
    (fitted, 1)
}

impl Rows<'_> {
    fn next(&mut self, height: f32) -> Rect {
        let nominal = paint::row_height(height, self.scale);
        // A genuinely short notification aperture must also be able to
        // settle its Settings/summary/page action, not only a compact notice.
        let height = if matches!(self.press_domain, ActivityPressDomain::Notice) {
            super::rail::adaptive_activity_height(nominal, self.viewport.height())
        } else { nominal };
        let bottom = self.y + height;
        let rect = Rect::from_min_max(pos2(self.span.min, self.y), pos2(self.span.max, bottom));
        self.y = bottom;
        rect
    }

    fn page_button(&mut self, key: &str, title: &str) -> bool {
        self.page_button_sized(key, title, SpMetrics::FIELD_ROW_HEIGHT)
    }

    fn page_button_sized(&mut self, key: &str, title: &str, height: f32) -> bool {
        let rect = self.next(height);
        self.button_at(key, title, None, None, rect)
    }

    /// Let an offscreen controller press initiate the existing reveal by
    /// registering its row; never forward it to an activity receiver.
    fn register_for_reveal(&mut self, id: Id, rect: Rect) {
        let hit = self.focus.item(self.ui, id, rect, Rect::NOTHING, self.place);
        if hit.focused {
            self.focus.hide_ring();
        }
    }

    fn button_at(&mut self, key: &str, title: &str, subtitle: Option<&str>, value: Option<&str>, rect: Rect) -> bool {
        let id = qa_id(key);
        let Some(visible) = super::rail::complete_activity_row(rect, self.viewport) else {
            activity_pointer_allows(self.ui, self.press_domain, id, Rect::NOTHING, false, None);
            self.register_for_reveal(id, rect);
            return false;
        };
        let hit_rect = visible.intersect(self.clip);
        let hit = primitives::sp_row_action(
            self.ui, self.focus, id, rect, hit_rect, title, subtitle, value, false, self.scale,
        );
        // Toolbar actions share the same stale-contact protection as their
        // actual cards, including the Friends page entry during transitions.
        let pointer_ok = activity_pointer_allows(
            self.ui, self.press_domain, id, hit_rect, self.active, hit.response.as_ref(),
        );
        self.active && hit.activated && pointer_ok
    }

    fn toggle(&mut self, key: &str, title: &str, value: bool) -> bool {
        let rect = self.next(SpMetrics::FIELD_ROW_HEIGHT);
        let id = qa_id(key);
        let Some(visible) = super::rail::complete_activity_row(rect, self.viewport) else {
            activity_pointer_allows(self.ui, self.press_domain, id, Rect::NOTHING, false, None);
            self.register_for_reveal(id, rect);
            return false;
        };
        let hit_rect=visible.intersect(self.clip);
        let hit=primitives::sp_row_toggle(
            self.ui,self.focus,id,rect,hit_rect,title,None,value,self.scale,
        );
        let pointer_ok=activity_pointer_allows(self.ui,self.press_domain,id,hit_rect,self.active,hit.response.as_ref());
        hit.activated && self.active && pointer_ok
    }

    fn day_header(&mut self, day: u64) {
        // Noninteractive date bands use their measured text height, not a
        // fictitious focus target. The same actual rows follow in reading order.
        let label = ui::date(day);
        let height = 26.0 * self.scale;
        let rect = Rect::from_min_max(pos2(self.span.min, self.y), pos2(self.span.max, self.y + height));
        self.y = rect.bottom();
        if let Some(clip) = super::rail::visible_row(rect, self.viewport, self.ui.clip_rect()) {
            primitives::sp_section_header(&self.ui.painter().with_clip_rect(clip), rect, &label, self.scale);
        }
    }

    fn note(&mut self, text: &str) {
        let rect = self.next(SpMetrics::FIELD_ROW_HEIGHT);
        if let Some(clip) = super::rail::visible_row(rect, self.viewport, self.ui.clip_rect()) {
            primitives::sp_row_info(&self.ui.painter().with_clip_rect(clip), rect, text, "", self.scale);
        }
    }

    /// Registration is independent of clipping so D-pad scrolling still lands
    /// on every real row. The caller owns trusted media lookup and painting.
    fn preview(
        &mut self,
        id: Id,
        kind: PreviewKind,
        text: Option<Preview<'_>>,
        paint_image: impl FnOnce(&Ui, Rect),
    ) -> bool {
        self.preview_with_selection(id, kind, text, true, paint_image)
    }

    fn preview_with_selection(
        &mut self,
        id: Id,
        kind: PreviewKind,
        text: Option<Preview<'_>>,
        selectable: bool,
        paint_image: impl FnOnce(&Ui, Rect),
    ) -> bool {
        let s = self.scale;
        let friend = matches!(kind, PreviewKind::Friend { .. });
        let compact_friend = matches!(kind, PreviewKind::Friend { compact: true });
        let domain = if friend { ActivityPressDomain::Friend } else { ActivityPressDomain::Notice };
        let timeline = !friend && wide_notice_timeline(self.span, s);
        // Preserve calibrated default pitch; the compact preference changes the
        // actual row registered for both focus and hit testing, not just paint.
        let profile = self.gap12.filter(|_| friend);
        let preferred = if let Some(g) = profile {
            g.px(if compact_friend { 68.0 } else { 83.0 }) / s
        } else if friend {
            if compact_friend { 46.0 } else { 56.0 }
        } else if timeline { 89.0 } else { 72.0 };
        let viewport = self.viewport;
        let nominal = paint::row_height(preferred, s);
        // An activity row taller than the entire viewport can never settle
        // into its complete hit rect. Compact only this notice (not a mere
        // horizontally/vertically sliced normal row), retaining the 44pt floor.
        let compact_notice = !friend && viewport.height().is_finite()
            && viewport.height() >= paint::MIN_HIT_TARGET_PX && viewport.height() < nominal;
        let height = if friend || compact_notice {
            super::rail::adaptive_activity_height(nominal, viewport.height())
        } else { nominal };
        let fitted_friend = friend && (compact_friend || height < nominal);
        let mut rect = Rect::from_min_max(pos2(self.span.min, self.y), pos2(self.span.max, self.y + height));
        self.y = rect.bottom();
        if timeline {
            // The native timeline starts 20px after the rail, closer than
            // Friends and ordinary fields. Never extend it into the rail.
            let bleed = 7.0 * s;
            rect.min.x = (rect.left() - bleed).max(viewport.left()).min(rect.left());
            rect.max.x = (rect.right() + bleed).min(viewport.right()).max(rect.right());
        }
        // Keep every row in the navigation sequence so the host can scroll
        // it into view. A slice at any edge must not flash a half-card,
        // fetch an avatar, or become an invisible pointer/controller action.
        let Some(visible) = super::rail::complete_activity_row(rect, viewport) else {
            if friend {
                activity_pointer_allows(self.ui, domain, id, Rect::NOTHING, false, None);
            } else {
                retire_offscreen_notice_contact(self.ui, id);
            }
            if selectable { self.register_for_reveal(id, rect); }
            return false;
        };
        let hit_rect = visible.intersect(self.clip);
        let (focused, activated, pointer_ok) = if selectable {
            let hit = self.focus.item(self.ui, id, rect, hit_rect, self.place);
            let pointer_ok = activity_pointer_allows(
                self.ui, domain, id, hit_rect, self.active, hit.response.as_ref(),
            );
            (hit.focused, hit.activated, pointer_ok)
        } else {
            // Paint only the already-redacted cached row, but never give a
            // zero, duplicate or mismatched service slot an invisible action.
            activity_pointer_allows(self.ui, domain, id, Rect::NOTHING, false, None);
            (false, false, false)
        };
        {
            let p = self.ui.painter().with_clip_rect(visible);
            if focused {
                self.focus.hide_ring();
                p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
            }
            if !friend {
                let ppp = self.ui.ctx().pixels_per_point().max(1.0);
                let sep_y = ((rect.bottom() * ppp - 0.55).floor() + 0.5) / ppp;
                p.line_segment(
                    [pos2(rect.left(), sep_y), pos2(rect.right(), sep_y)],
                    Stroke::new(1.0 / ppp, SpPalette::FIELD_SEPARATOR),
                );
            }
            if let Some(text) = text {
                // o-68 at 1920x1080 has a 59px square avatar and roughly
                // 84px row pitch. Match the density without changing the
                // account-scoped model (native Favorites is a different list).
                let (size, leading) = if let Some(g) = profile {
                    (g.px(if compact_friend { 48.0 } else { 59.0 })
                        .min(rect.height() - 8.0 * s).min(rect.width() * 0.28).max(1.0), g.px(2.0))
                } else if friend {
                    ((if compact_friend { 32.0 * s } else { 39.0 * s })
                        .min(rect.height() - 8.0 * s).min(rect.width() * 0.28).max(1.0),
                     (2.0 * s).min(rect.width() * 0.04))
                } else if timeline {
                    ((55.5 * s).min(rect.height() - 10.0 * s).min(rect.width() * 0.24).max(1.0), 0.0)
                } else {
                    ((46.0 * s).min(rect.height() - 10.0 * s).min(rect.width() * 0.28).max(0.0),
                     (11.0 * s).min(rect.width() * 0.10))
                };
                let thumb = activity_thumbnail(rect, size, leading);
                if thumb.is_positive() && visible.contains_rect(thumb) {
                    paint_image(self.ui, thumb);
                }
                let left = if friend {
                    let strip = Rect::from_min_size(
                        thumb.right_top() + vec2(profile.map_or(3.0 * s, |g| g.px(2.0)), 0.0),
                        vec2(profile.map_or(3.0 * s, |g| g.px(3.0)).min(rect.width() * 0.07), thumb.height()),
                    );
                    p.rect_filled(strip, 0.0, text.status_color);
                    strip.right() + profile.map_or(7.5 * s, |g| g.px(9.0))
                } else {
                    thumb.right() + if timeline { 19.5 * s } else { 10.0 * s }
                };
                let right = rect.right() - ((if timeline { 3.0 } else { 11.0 }) * s)
                    .min(rect.width() * 0.12);
                let label_right = if text.unread_count > 0 {
                    let count = if text.unread_count > 99 {
                        "99+".to_owned()
                    } else {
                        text.unread_count.to_string()
                    };
                    let badge_text = p.layout_no_wrap(count.clone(), w::font_bold(15.0 * s), SpPalette::HIGH_EMPHASIS);
                    let nominal_width = (badge_text.size().x + 18.0 * s).max(28.0 * s);
                    let shrink = (rect.width() * 0.44 / nominal_width)
                        .min(rect.height() * 0.75 / (28.0 * s))
                        .min(1.0);
                    let badge = paint::badge(
                        &p,
                        pos2(right, rect.center().y),
                        Align2::RIGHT_CENTER,
                        &count,
                        s * shrink,
                        SpPalette::BLUE_8,
                        SpPalette::HIGH_EMPHASIS,
                    );
                    badge.left() - 8.0 * s
                } else {
                    right - 9.0 * s
                };
                let split = if friend { rect.center().y } else if compact_notice {
                    rect.bottom() - ((SpTypography::ACTIVITY_META + 3.0) * s).min(rect.height() * 0.45)
                } else {
                    rect.bottom() - (7.0 + SpTypography::ACTIVITY_META + 4.0) * s
                };
                let (title_clip, meta_clip) = preview_text_bands(visible, left, label_right, split);
                if title_clip.is_positive() && meta_clip.is_positive() {
                    let title_p = p.with_clip_rect(title_clip);
                    let meta_p = p.with_clip_rect(meta_clip);
                    let title_w = (label_right - left).max(1.0);
                    if friend {
                        let title_font = profile.map_or(SpTypography::FIELD_LABEL * s, |g| g.px(24.0));
                        let meta_font = profile.map_or(SpTypography::ACTIVITY_META * s, |g| g.px(22.0));
                        // At a compact pitch or genuinely short viewport each
                        // one-line band owns its own measured height and clip.
                        let (title_y, meta_y, title_font, meta_font) = if fitted_friend {
                            (title_clip.center().y, meta_clip.center().y,
                             title_font.min(title_clip.height() * 0.78),
                             meta_font.min(meta_clip.height() * 0.78))
                        } else {
                            (rect.center().y - 11.0 * s, rect.center().y + 10.0 * s, title_font, meta_font)
                        };
                        paint::line(
                            &title_p, pos2(left, title_y), Align2::LEFT_CENTER,
                            text.title, w::font_medium(title_font), SpPalette::HIGH_EMPHASIS, title_w,
                        );
                        paint::line(
                            &meta_p, pos2(left, meta_y), Align2::LEFT_CENTER,
                            text.meta, w::font(meta_font), text.status_color, title_w,
                        );
                    } else if compact_notice {
                        // A second wrapped title line would cover the metadata
                        // in this actual smaller row. Preserve independent bands.
                        let title_font = (SpTypography::FIELD_LABEL * s).min(title_clip.height().max(1.0) * 0.8);
                        let meta_font = (SpTypography::ACTIVITY_META * s).min(meta_clip.height().max(1.0) * 0.8);
                        paint::line(&title_p, pos2(left, title_clip.center().y), Align2::LEFT_CENTER,
                            text.title, w::font_medium(title_font), SpPalette::HIGH_EMPHASIS, title_w);
                        paint::line(&meta_p, pos2(left, meta_clip.center().y), Align2::LEFT_CENTER,
                            text.meta, w::font(meta_font), text.status_color, title_w);
                    } else {
                        let top = rect.top() + if timeline { 13.0 * s } else { 7.0 * s };
                        let title_height = (title_clip.bottom() - top).max(0.0);
                        if title_height >= 1.0 {
                            let (font, lines) = notice_title_fit(&title_p, text.title,
                                w::font_medium(SpTypography::FIELD_LABEL * s), title_w, title_height);
                            paint::wrapped(&title_p, pos2(left, top), text.title, font,
                                SpPalette::HIGH_EMPHASIS, title_w, lines);
                        }
                        let age_y = rect.bottom() - 7.0 * s;
                        paint::line(
                            &meta_p,
                            pos2(left, age_y),
                            Align2::LEFT_BOTTOM,
                            text.meta,
                            w::font(SpTypography::ACTIVITY_META * s),
                            text.status_color,
                            title_w,
                        );
                    }
                }
                if text.unread_dot {
                    let r = (3.0 * s).min(rect.width() * 0.10).min(rect.height() * 0.25);
                    p.circle_filled(pos2(right, rect.center().y), r, SpPalette::BLUE_8);
                }
            }
        }
        self.active && activated && pointer_ok
    }
}

/// The live inbox count is a localized caption, not an uppercase section title.
fn paint_notice_unread(p: &egui::Painter, rect: Rect, text: &str, scale: f32) {
    use egui::text::{LayoutJob, TextFormat};

    if !primitives::rect_is_finite(rect) || text.is_empty() {
        return;
    }
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::FIELD_DESC * scale),
            extra_letter_spacing: 0.5 * scale,
            color: SpPalette::LABEL_SUBTEXT,
            ..Default::default()
        },
    );
    job.wrap.max_width = rect.width().max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = p.layout_job(job);
    let pos = Align2::LEFT_CENTER
        .anchor_size(pos2(rect.left(), rect.center().y), galley.size())
        .min;
    p.galley(pos, galley, SpPalette::LABEL_SUBTEXT);
}

/// The native host constructed these rows from this exact service window in
/// order. Paint derives only the selected date groups and uses the same slot
/// proof for navigation, aliases and the focus roster.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_notifications_in_window(
    ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, start_y: f32, scale: f32,
    active: bool, place: Place, model: &NotificationsModel, window: &NoticeWindow<'_>,
    preferences_open: bool, paint_picture: impl FnMut(&Ui, u64, usize, Rect),
) -> (f32, Option<ActivityAction>) {
    let mut representatives = HashSet::new();
    let presented: Vec<_> = window.rows().zip(&model.items).filter_map(|((index, source), item)| {
        if (index, source.id, source.time, source.read) != (item.index, item.id, item.time, item.read) {
            return None;
        }
        let selectable = model.owner_epoch.is_some() && window.selectable.contains(&index);
        let mut row = PresentedNotice::new(model, item, None, selectable);
        if row.alias_identity.is_some_and(|id| !representatives.insert(id)) { return None; }
        #[cfg(test)]
        NOTICE_FRAME_WORK.with(|work| work.borrow_mut().days += 1);
        row.day = notice_local_day(item.time);
        Some(row)
    }).collect();
    draw_presented_notifications(ui, focus, clip, span, start_y, scale, active, place, model,
        &presented, preferences_open, |id| window.source_ids.contains(&id), paint_picture)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_notifications(
    ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, start_y: f32, scale: f32,
    active: bool, place: Place, model: &NotificationsModel, preferences_open: bool,
    paint_picture: impl FnMut(&Ui, u64, usize, Rect),
) -> (f32, Option<ActivityAction>) {
    // Older synthetic fixtures start with unordered model rows. Exercise the
    // same renderer and retirement behavior with their independent fixture proof.
    let slots = selectable_notice_slots(&model.items);
    let presented: Vec<_> = order_display_notice_rows(model, &slots, notice_local_day).into_iter()
        .map(|(day, item)| PresentedNotice::new(model, item, day, notice_slot_selectable(model, &slots, item)))
        .collect();
    draw_presented_notifications(ui, focus, clip, span, start_y, scale, active, place, model,
        &presented, preferences_open, |id| model.items.iter().any(|row| row.id == id), paint_picture)
}

#[allow(clippy::too_many_arguments)]
fn draw_presented_notifications(
    ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, start_y: f32, scale: f32,
    active: bool, place: Place, model: &NotificationsModel, presented: &[PresentedNotice<'_>],
    preferences_open: bool, source_contains: impl Fn(u64) -> bool,
    mut paint_picture: impl FnMut(&Ui, u64, usize, Rect),
) -> (f32, Option<ActivityAction>) {
    use ActivityAction as A;
    use NotificationSummaryKind as K;

    if active && ui.is_visible() && ui.is_enabled() {
        observe_presented_notice_roster(ui, focus, NoticeRoster::from_window(model, presented), preferences_open,
            source_contains);
    }
    let mut rows = Rows {
        ui,
        focus,
        clip: if active {
            clip.intersect(ui.clip_rect())
        } else {
            Rect::NOTHING
        },
        viewport: clip.intersect(ui.clip_rect()),
        span,
        y: start_y,
        scale: primitives::sanitize_scale(scale),
        active,
        place,
        gap12: None,
        press_domain: ActivityPressDomain::Notice,
    };
    let unread = if model.service_available { t!("{n} unread", n = model.unread) }
        else { t!("Notifications").to_owned() };
    let mut summaries = [
        ("friends", model.pending_friends, t!("{n} friend requests", n = model.pending_friends), K::FriendRequests),
        ("gifts", model.pending_gifts, t!("{n} gifts waiting for you", n = model.pending_gifts), K::Gifts),
        ("confirmations", model.confirmations,
            t!("{n} confirmations waiting in the Steam Mobile app", n = model.confirmations), K::MobileConfirmations),
    ].into_iter().filter(|(_, count, _, _)| model.service_available && *count > 0);

    // Let the real activity surface lead. The auxiliary commands remain
    // available from one clearly labeled control instead of claiming the
    // first visible screen of a live inbox.
    let first_summary = summaries.next();
    // The count-only toolbar can follow the native ~45px entry without
    // undersizing the real Settings target. Two-line summaries keep their room.
    let head = rows.next(if first_summary.is_none() && wide_notice_timeline(span, rows.scale) { 30.0 } else { 36.0 });
    let s = rows.scale;
    let (lead, settings) = if head.width() >= (250.0 * s).max(108.0) {
        let width = (116.0 * s).min(head.width() * 0.46).max(44.0);
        let split = head.right() - width;
        (Rect::from_min_max(head.min, pos2(split - 6.0 * s, head.bottom())),
         Rect::from_min_max(pos2(split, head.top()), head.max))
    } else {
        (head, rows.next(36.0))
    };
    let mut action = None;
    if let Some((key, _, label, kind)) = first_summary {
        record(&mut action, rows.button_at(key, &label, Some(&unread), None, lead), A::OpenSummary(kind));
    } else if let Some(clip) = super::rail::visible_row(lead, rows.viewport, ui.clip_rect()) {
        let p = ui.painter().with_clip_rect(clip);
        if model.service_available {
            paint_notice_unread(&p, lead, &unread, s);
        } else {
            primitives::sp_section_header(&p, lead, &unread, s);
        }
    }
    record(
        &mut action,
        rows.button_at("notification-preferences", t!("Settings"), None, Some(if preferences_open { "−" } else { "+" }), settings),
        A::ToggleNotificationPreferences,
    );
    if preferences_open {
        if model.service_available && model.can_mark_all && model.unread > 0 {
            record(&mut action, rows.page_button("mark-all", t!("Mark all as read")), A::MarkAllRead);
        }
        for (key, text, on, intent) in [
            ("notification-toasts", t!("Do Not Disturb"), model.do_not_disturb, A::ToggleDoNotDisturb),
            ("chat-toasts", t!("New chat messages"), model.toast_messages, A::ToggleChatToasts),
            ("hide-chat-previews", t!("Hide chat previews"), model.hide_chat_previews, A::ToggleHideChatPreviews),
        ] {
            record(&mut action, rows.toggle(key, text, on), intent);
        }
        record(&mut action, rows.page_button("notifications-page", t!("Notifications")), A::OpenNotificationsPage);
    }

    if !model.service_available {
        rows.note(t!("Notifications unavailable"));
        return (rows.y, action);
    }
    for (key, _, label, kind) in summaries {
        record(&mut action, rows.page_button(key, &label), A::OpenSummary(kind));
    }

    if model.items.is_empty() {
        // The service count remains authoritative even when this bounded
        // snapshot has no cards yet. Do not contradict the real unread badge.
        rows.note(if model.unread == 0 { t!("You're all caught up.") }
            else { t!("Readback unavailable") });
    }
    // Turning privacy on takes effect with the next host projection. Do not
    // paint previously unredacted previews in the intervening frame.
    let can_paint_previews = model.hide_chat_previews || action != Some(A::ToggleHideChatPreviews);
    let image_scale = rows.scale;
    let mut previous_day = None;
    for row in presented {
        let (day, item) = (row.day, row.item);
        if day != previous_day {
            if let Some(day) = day { rows.day_header(day); }
            previous_day = day;
        }
        let masked = model.hide_chat_previews && item.is_chat;
        let selectable = row.selectable;
        let hit = rows.preview_with_selection(
            notice_id(item.id, item.index),
            PreviewKind::Notice,
            can_paint_previews.then_some(Preview {
                title: if masked {
                    t!("New chat messages")
                } else {
                    &item.preview_text
                },
                meta: &item.age_label,
                status_color: SpPalette::LABEL_SUBTEXT,
                unread_dot: !item.read,
                unread_count: 0,
            }),
            selectable,
            |ui, rect| {
                if masked {
                    // Do not hand private chat items to the image receiver:
                    // legacy private=true suppresses the avatar but can still
                    // fall back to app art if the record carries an app ID.
                    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                    p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_7);
                    p.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        icons::CHATS,
                        w::font(20.0 * image_scale),
                        SpPalette::HIGH_EMPHASIS,
                    );
                } else if selectable {
                    paint_picture(ui, item.id, item.index, rect);
                }
            },
        );
        record(
            &mut action,
            hit && selectable,
            A::OpenNotification {
                id: item.id,
                index: item.index,
            },
        );
    }
    (rows.y, action)
}

// Dedicated lobby intents never route through ordinary chat/page actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LobbyAction { Open, Online, Favorites, Choose(SteamId), Confirm(SteamId), Back }
pub(crate) fn lobby_action_id(action: LobbyAction) -> Id {
    match action {
        LobbyAction::Open => qa_id("lobby-invite-entry"),
        LobbyAction::Online => qa_id("lobby-invite-online"),
        LobbyAction::Favorites => qa_id("lobby-invite-favorites"),
        LobbyAction::Back => qa_id("lobby-invite-back"),
        LobbyAction::Choose(id) => Id::unique(("bp-qa-lobby-candidate",id)),
        LobbyAction::Confirm(id) => Id::unique(("bp-qa-lobby-confirm",id)),
    }
}
pub(crate) struct LobbyRow { action: Option<LobbyAction>, text: String }
impl LobbyRow {
    pub(crate) fn action(action:LobbyAction,text:impl Into<String>)->Self{
        Self{action:Some(action),text:text.into()}
    }
    pub(crate) fn note(text:impl Into<String>)->Self{
        Self{action:None,text:text.into()}
    }
}
pub(crate) struct LobbyPaint {
    pub end:f32,pub hit:Option<LobbyAction>,pub visible:Vec<(LobbyAction,Rect)>,
}
pub(crate) fn retire_lobby_contact(ui:&Ui){
    let key=activity_press_key(ui,ActivityPressDomain::Lobby);
    ui.ctx().data_mut(|data| data.remove::<NoticePress>(key));
}
/// Wrapped cards use measured geometry, not a substring as identity. A
/// clipped target/confirmation never activates; offscreen rows only reveal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_lobby_rows(ui:&Ui,focus:&mut Focus,clip:Rect,span:Rangef,
    start_y:f32,scale:f32,active:bool,place:Place,serial:u64,model:&[LobbyRow])->LobbyPaint {
    let mut painted=LobbyPaint{end:start_y,hit:None,visible:Vec::new()};
    let s=primitives::sanitize_scale(scale);
    let viewport=clip.intersect(ui.clip_rect());
    let pad=14.0*s;let width=span.span()-2.0*pad;
    if !width.is_finite()||width<=0.0{return painted;}
    let p=ui.painter();
    for row in model{
        let color=if row.action.is_some(){SpPalette::HIGH_EMPHASIS}else{SpPalette::FIELD_LABEL};
        let mut job=egui::text::LayoutJob::simple(row.text.clone(),
            w::font_medium(SpTypography::FIELD_LABEL*s),color,width);
        job.wrap.break_anywhere=true;
        let text=p.layout_job(job);
        let height=paint::row_height(36.0,s).max(text.size().y+16.0*s);
        let rect=Rect::from_min_size(pos2(span.min,painted.end),vec2(span.span(),height));
        painted.end=rect.bottom();
        let whole=super::rail::complete_activity_row(rect,viewport);
        let visible=rect.intersect(viewport);
        if let Some(action)=row.action{
            let id=lobby_action_id(action);
            let contact=id.with(serial);
            let eligible=whole.is_some()&&visible==rect&&ui.is_visible()&&ui.is_enabled();
            let hit=focus.item(ui,id,rect,if active&&eligible{rect}else{Rect::NOTHING},place);
            let pointer_ok=activity_pointer_allows(ui,ActivityPressDomain::Lobby,contact,
                if eligible{rect}else{Rect::NOTHING},active&&eligible,hit.response.as_ref());
            if eligible{
                painted.visible.push((action,rect));
                let pointer_busy=ui.input(|i|i.pointer.any_down()||i.pointer.any_pressed()||i.pointer.any_released());
                let fresh_click=hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
                if active&&hit.activated&&pointer_ok&&(!pointer_busy||fresh_click)&&painted.hit.is_none(){
                    painted.hit=Some(action);
                }
                if hit.focused{p.rect_filled(rect,CornerRadius::same(4),SpPalette::GREYNEUTRAL_8);}
            }else if hit.focused{focus.hide_ring();}
        }
        if visible.is_positive(){
            let p=p.with_clip_rect(visible);
            p.galley(pos2(rect.left()+pad,rect.center().y-text.size().y*0.5),text,color);
            p.line_segment([pos2(rect.left(),rect.bottom()),pos2(rect.right(),rect.bottom())],
                Stroke::new(s.max(1.0),SpPalette::FIELD_SEPARATOR));
        }
    }
    painted
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_friends(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    model: &FriendsModel,
    gap12: Option<super::Gap12>,
    mut paint_avatar: impl FnMut(&Ui, SteamId, Rect),
) -> (f32, Option<ActivityAction>) {
    observe_friend_roster(ui, focus, active, model);
    let mut rows = Rows {
        ui,
        focus,
        clip: if active {
            clip.intersect(ui.clip_rect())
        } else {
            Rect::NOTHING
        },
        viewport: clip.intersect(ui.clip_rect()),
        span,
        y: start_y,
        scale: primitives::sanitize_scale(scale),
        active,
        place,
        gap12,
        press_domain: ActivityPressDomain::Friend,
    };
    let mut action = rows
        .page_button_sized("friends-page", t!("Friends"), 36.0)
        .then_some(ActivityAction::OpenFriendsPage);
    if model.friends.is_empty() {
        // An empty projection may also mean presence has not been received.
        rows.note(t!("No friends to show"));
    }
    // Reject ambiguous fixture/cache IDs without scanning the entire roster
    // again per row. This remains the host's real, unmodified list.
    let mut seen = std::collections::HashSet::new();
    let mut duplicate = std::collections::HashSet::new();
    for f in &model.friends {
        if !seen.insert(f.steam_id) { duplicate.insert(f.steam_id); }
    }
    for friend in &model.friends {
        let hit = rows.preview(
            friend_id(friend.steam_id),
            PreviewKind::Friend { compact: model.compact },
            Some(Preview {
                title: &friend.display_name,
                meta: &friend.status_text,
                status_color: friend.status_color,
                unread_dot: false,
                unread_count: friend.unread,
            }),
            |ui, rect| paint_avatar(ui, friend.steam_id, rect),
        );
        record(&mut action, hit && friend.steam_id != 0 && !duplicate.contains(&friend.steam_id),
            ActivityAction::OpenChat(friend.steam_id));
    }
    (rows.y, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, Shape};

    #[test]
    fn m42c_notice_toggle_binds_exact_layout_paint_response_and_contact() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        use crate::test_textures::FrameTextures;
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let id = qa_id("hide-chat-previews");
        focus.current = Some(id);
        let screen = Rect::from_min_max(pos2(0., 0.), pos2(1600., 1280.));
        // Match the 1600pt native host and walk its real header, gap, toolbar and
        // two preceding preference pitches. The expected fill comes from layout,
        // not from egui's registration or the receipt that we are checking.
        use super::super::{Gap12, panel_paint};
        let scale = panel_paint::qam_calibrated_scale(screen, 1.25, 1., 100, false);
        let shell = panel_paint::compute_steam_qam_layout_for_output(screen, 0., 0., scale, 1., true, 1.);
        let gap = Gap12::for_surface(screen, screen, 1., scale, true).unwrap();
        let span = shell.content_span_x;
        let field = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, scale);
        let head = shell.viewport.top() + gap.px(20.);
        let top = ((head + paint::row_height(36., scale)) + field) + field;
        let want = Rect::from_min_max(pos2(span.min, top), pos2(span.max, top + field));
        let p = want.center();
        let bits = |r: Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
        let edge = |n, phase: TouchPhase| {
            let pressed = phase == TouchPhase::Start;
            let touch = Event::Touch { device_id: TouchDeviceId(41), id: TouchId(n), phase, pos: p, force: None };
            let button = Event::PointerButton { pos:p, button:PointerButton::Primary, pressed, modifiers:Modifiers::NONE };
            if pressed { vec![touch, Event::PointerMoved(p), button] } else { vec![touch, button, Event::PointerGone] }
        };
        struct Seen {
            response: Option<(Rect, Rect, bool)>,
            held: Option<(Id, Rect, u64, Option<(TouchDeviceId, TouchId)>)>,
            focus: Option<(Rect, Place)>,
            frame: u64,
            fired: bool,
            fills: Vec<Rect>,
        }
        let mut frame = |events, y, confirm| {
            let mut snap = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), events, focused:true, ..Default::default() }, |ui| {
                focus.begin(ui, None, confirm);
                let mut rows = Rows { ui, focus: &mut focus, clip:shell.viewport, viewport:shell.viewport,
                    span, y, scale, active:true, place:Place::Page, gap12:None,
                    press_domain:ActivityPressDomain::Notice };
                let fire = rows.toggle("hide-chat-previews", "Hide chat previews", false);
                let response = ui.ctx().read_response(id).map(|r| (r.rect, r.interact_rect, r.is_pointer_button_down_on()));
                let native = ui.ctx().viewport(|v| v.this_pass.widgets.get(id)
                    .filter(|w| w.visible && w.enabled).map(|w| (w.rect, w.interact_rect)));
                snap = Some((Seen {
                    response, held: existing_notice_press(ui), focus: rows.focus.focused(),
                    frame: ui.ctx().cumulative_frame_nr(), fired: fire, fills: Vec::new(),
                }, native));
            });
            let painted = textures.with_frame(&mut out, |_, o| o.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(shape) if shape.fill == SpPalette::GREYNEUTRAL_8 && s.clip_rect.contains_rect(shape.rect) => Some(shape.rect),
                _ => None,
            }).collect::<Vec<_>>());
            let (mut seen, native) = snap.unwrap();
            assert_eq!(native, seen.response.map(|(r, hit, _)| (r, hit)),
                "read this pass's registration, including after a one-ULP move");
            seen.fills = painted;
            seen
        };
        let armed = |d: &Seen, finger| {
            let (key, bounds, serial, contact) = d.held.expect("a new native touch owns the toggle");
            assert_eq!((key, serial, contact), (id, d.frame, Some((TouchDeviceId(41), TouchId(finger)))));
            assert!(!d.fired, "down alone must not activate");
            bounds
        };
        frame(vec![], top, false); // Register before egui resolves the next raw edge.
        let live = frame(vec![], top, false);
        let (widget, interact, _) = live.response.expect("native widget");
        let (logical, place) = live.focus.expect("focused row");
        let down = frame(edge(2, TouchPhase::Start), top, false);
        let held = armed(&down, 2);
        eprintln!("M42C widget={:08x?} interact={:08x?} focus={:08x?} layout={:08x?} held={:08x?}",
            bits(widget), bits(interact), bits(logical), bits(want), bits(held));
        assert!(live.fills.contains(&want), "the real fill covers the complete layout row");
        assert_eq!(held, widget, "the next press must exactly match the preceding native hit");
        assert_eq!((widget, interact, logical, place), (want, want, want, Place::Page));
        assert_eq!(down.response, Some((want, want, true)));
        assert!(frame(edge(2, TouchPhase::End), top, false).fired);

        for (finger, end_id, phase, end_y, reason) in [
            (3, 4, TouchPhase::End, top, "different finger"),
            (5, 5, TouchPhase::End, f32::from_bits(top.to_bits() + 1), "one-ULP move"),
            (6, 6, TouchPhase::Cancel, top, "native cancellation"),
        ] {
            frame(vec![], top, false);
            assert_eq!(armed(&frame(edge(finger, TouchPhase::Start), top, false), finger), want);
            let end = frame(edge(end_id, phase), end_y, false);
            assert!(!end.fired && end.held.is_none(), "{reason} must retire the armed receipt");
        }
        frame(vec![], top, false);
        assert!(frame(vec![], top, true).fired, "a fresh controller confirm still works");
    }

    #[test]
    fn w52_lobby_wrapped_confirmation_real_geometry_and_fresh_pointer() {
        use egui::{Event,Modifiers,PointerButton};
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1000.0,750.0));
        let pane=Rect::from_min_max(pos2(550.0,40.0),pos2(960.0,700.0));
        let span=Rangef::new(566.0,944.0);
        let action=LobbyAction::Confirm(20);
        let model=[LobbyRow::action(action,
            "Confirm invitation\nLong synthetic friend display name in a synthetic current game with a longer localized title")];
        for scale in [1.0,1.25,1.5] {
            let ctx=egui::Context::default();ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();focus.current=Some(lobby_action_id(action));
            let mut frame=|focus:&mut Focus,clip,events,serial,pressed|{
                let mut result=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                    if result.is_some(){return;}
                    focus.begin(ui,None,pressed);
                    result=Some(draw_lobby_rows(ui,focus,clip,span,80.0,scale,true,Place::Page,serial,&model));
                });
                textures.finish(&mut out);
                result.unwrap()
            };
            let first=frame(&mut focus,pane,vec![],1,false);
            assert_eq!(first.visible.len(),1);
            let rect=first.visible[0].1;
            assert_eq!(first.visible[0].0,action);
            assert!(rect.height()>paint::row_height(36.0,scale));
            assert!(pane.contains(rect.min)&&pane.contains(rect.max));
            let sliced=Rect::from_min_max(pane.min,pos2(pane.right(),rect.center().y));
            let clipped=frame(&mut focus,sliced,vec![],1,true);
            assert!(clipped.visible.is_empty());assert_eq!(clipped.hit,None);
            assert_eq!(frame(&mut focus,pane,vec![],1,false).hit,None);
            assert_eq!(frame(&mut focus,pane,vec![],1,true).hit,Some(action));
            let pos=rect.center();
            let button=|pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
            assert_eq!(frame(&mut focus,pane,vec![Event::PointerMoved(pos)],1,false).hit,None);
            assert_eq!(frame(&mut focus,pane,vec![button(true)],1,false).hit,None);
            assert_eq!(frame(&mut focus,pane,vec![button(false)],2,false).hit,None);
            assert_eq!(frame(&mut focus,pane,vec![button(true)],2,false).hit,None);
            assert_eq!(frame(&mut focus,pane,vec![button(false)],2,false).hit,Some(action));
        }
    }

    #[test]
    fn w52_qam_invite_identity_change_retires_previous_notice_even_if_service_id_same() {
        let mut model = w52_long_notice_fixture(1);
        model.items[0].is_chat = true;
        model.items[0].invite_identity = Some(Id::unique("typed invite 1"));
        let previous = NoticeRoster::from_model(&model, &order_notice_rows(&model.items, |_| None));
        model.items[0].invite_identity = Some(Id::unique("typed invite 2"));
        let current = NoticeRoster::from_model(&model, &order_notice_rows(&model.items, |_| None));
        assert_ne!(current, previous);
        assert!(current.same_event(&previous.items[0]).is_none());
        assert_eq!(current.resolve_focus(&previous, notice_id(model.items[0].id, 0)),
            Some(qa_id("notification-preferences")));
    }

    fn w52_long_notice_fixture(count: usize) -> NotificationsModel {
        let mut model = w27_live_notice_fixture();
        model.items = (0..count).map(|index| NotificationRowItem {
            id: 1000 + index as u64,
            index,
            time: 1_767_270_000 - index as u64,
            preview_text: "A long synthetic notification title with no private data — ".repeat(12),
            is_chat: false,
            invite_identity: None,
            age_label: "fixture".into(),
            read: false,
        }).collect();
        model.unread = count as u32;
        model
    }

    #[test]
    fn w52_qam_notice_middle_and_tail_reveal_then_activate_exact_current_slot() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let pane = Rect::from_min_max(pos2(620.0, 80.0), pos2(1180.0, 740.0));
        let span = Rangef::new(642.0, 1158.0);
        for (target_index, scale) in [(119, 1.0), (239, 1.5)] {
            let mut model = w52_long_notice_fixture(240);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let id = model.items[target_index].id;
            let original = notice_id(id, target_index);
            focus.current = Some(original);
            let mut frame = |focus: &mut Focus, model: &NotificationsModel, start, pressed, events, time| {
                let mut observed = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, time: Some(time), ..Default::default()
                }, |ui| {
                    if observed.is_some() { return; }
                    focus.begin(ui, None, pressed);
                    let mut pictures = Vec::new();
                    let (end, action) = draw_notifications(ui, focus, pane, span, start, scale,
                        true, Place::Page, model, false, |_, id, index, rect| pictures.push((id, index, rect)));
                    let held = ui.ctx().data(|d| d.get_temp::<NoticePress>(
                        activity_press_key(ui, ActivityPressDomain::Notice)));
                    observed = Some((action, end, focus.focused().map(|(rect, _)| rect), pictures, held));
                });
                textures.finish(&mut output);
                observed.unwrap()
            };
            let mut start = pane.top();
            let initial = frame(&mut focus, &model, start, true, vec![], 1.0);
            assert_eq!(initial.0, None, "offscreen confirm only reveals");
            let bounds = initial.2.expect("all real notification slots remain in focus order");
            assert_eq!(focus.current, Some(original));
            assert!(bounds.top() > pane.bottom());
            assert!(initial.1 >= bounds.bottom());
            assert!(!initial.3.iter().any(|(item, _, _)| *item == id), "no offscreen media lookup");
            start -= bounds.center().y - pane.center().y;
            let revealed = frame(&mut focus, &model, start, false, vec![], 1.1);
            let painted = revealed.2.expect("same actual settled card");
            assert!(pane.contains_rect(painted));
            assert!(revealed.3.iter().any(|(item, slot, _)| (*item, *slot) == (id, target_index)));
            assert!(revealed.3.iter().all(|(_, _, rect)| pane.contains_rect(*rect)));
            assert!(revealed.3.len() < 12, "only viewport cards request media");
            assert_eq!(frame(&mut focus, &model, start, true, vec![], 1.2).0,
                Some(ActivityAction::OpenNotification { id, index: target_index }));

            // Take a real synthesized touch down on the card, then insert a
            // new event before its slot. A combined late release and confirm
            // must not navigate/mark any item of the changed roster.
            let pos = painted.center();
            let touch = |pressed| vec![
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                Event::Touch { device_id: TouchDeviceId(7), id: TouchId(2),
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
            ];
            assert_eq!(frame(&mut focus, &model, start, false, vec![Event::PointerMoved(pos)], 1.3).0, None);
            let down = frame(&mut focus, &model, start, false, touch(true), 1.4);
            assert_eq!(down.0, None);
            assert_eq!(down.4.map(|p| p.id), Some(original));
            let mut arrived = model.items[0].clone();
            arrived.id = 990_000;
            arrived.time += 1;
            model.items.insert(0, arrived);
            for (index, item) in model.items.iter_mut().enumerate() { item.index = index; }
            model.unread += 1;
            model.refresh += 1;
            let new_index = target_index + 1;
            let new_id = notice_id(id, new_index);
            let changed = frame(&mut focus, &model, start, true, touch(false), 1.5);
            assert_eq!(changed.0, None);
            assert!(changed.4.is_none());
            assert_eq!(focus.current, Some(new_id));
            start -= changed.2.unwrap().center().y - pane.center().y;
            let settled = frame(&mut focus, &model, start, false, vec![], 1.6);
            assert!(pane.contains_rect(settled.2.unwrap()));
            assert_eq!(frame(&mut focus, &model, start, true, vec![], 1.7).0,
                Some(ActivityAction::OpenNotification { id, index: new_index }));

            // Readback keeps this exact identity and retires the current edge.
            model.items[new_index].read = true;
            model.refresh += 1;
            assert_eq!(frame(&mut focus, &model, start, true, vec![], 1.8).0, None);
            assert_eq!(focus.current, Some(new_id));
            let neighbor = model.items.get(new_index + 1).unwrap_or(&model.items[new_index - 1]).id;
            model.items.remove(new_index);
            for (index, item) in model.items.iter_mut().enumerate() { item.index = index; }
            model.refresh += 1;
            let removed = frame(&mut focus, &model, start, true, vec![], 1.9);
            assert_eq!(removed.0, None);
            let neighbor_index = model.items.iter().position(|row| row.id == neighbor).unwrap();
            assert_eq!(focus.current, Some(notice_id(neighbor, neighbor_index)));
            // A zero-item fresh real snapshot cannot borrow the old focus.
            model.items.clear();
            model.unread = 0;
            model.refresh += 1;
            assert_eq!(frame(&mut focus, &model, start, true, vec![], 2.0).0, None);
            assert_eq!(focus.current, Some(qa_id("notification-preferences")));
        }
    }

    #[test]
    fn w52_qam_notice_original_slot_bound_and_ambiguity_do_not_grant_actions() {
        let mut model = w52_long_notice_fixture(MAX_NOTIFICATIONS + 2);
        let original_tail = MAX_NOTIFICATIONS - 1;
        let tail_id = model.items[original_tail].id;
        assert_eq!(order_notice_rows(&model.items, |_| None).len(), MAX_NOTIFICATIONS);
        assert_eq!(matching_notice(true, &model.items, tail_id, original_tail, |n| n.id).map(|n| n.id), Some(tail_id));
        assert!(matching_notice(false, &model.items, tail_id, original_tail, |n| n.id).is_none());
        assert!(matching_notice(true, &model.items, tail_id, original_tail - 1, |n| n.id).is_none());
        assert_eq!(matching_notice(true, &model.items, model.items[MAX_NOTIFICATIONS].id,
            MAX_NOTIFICATIONS, |n| n.id).map(|n| n.id), Some(model.items[MAX_NOTIFICATIONS].id));
        assert!(matching_notice(true, &model.items, model.items[MAX_NOTIFICATIONS].id,
            model.items.len(), |n| n.id).is_none());
        model.items[MAX_NOTIFICATIONS].id = tail_id;
        model.items[42].id = 0;
        model.items[44].index = 43;
        assert!(matching_notice(true, &model.items, 0, 42, |n| n.id).is_none());
        assert!(matching_notice(true, &model.items, tail_id, original_tail, |n| n.id).is_none());
        let slots = selectable_notice_slots(&model.items);
        assert!(!slots.contains(&42) && !slots.contains(&44) && !slots.contains(&original_tail));
        assert!(slots.contains(&43), "a malformed index cannot displace the real slot");
        let ordered = order_notice_rows(&model.items, |_| None);
        let roster = NoticeRoster::from_model(&model, &ordered);
        assert!(roster.unique_row(tail_id).is_none());
    }

    #[test]
    fn w52_qam_notice_long_title_measured_fit_and_shallow_action_reveal() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let long = "很长的合成通知名WIDEUNBROKEN文字".repeat(20);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for scale in [1.0, 1.15, 1.42, 1.5] {
                for width in [88.0, 180.0, 340.0] {
                    for height in [20.0, 36.0, 52.0] {
                        let (font, lines) = notice_title_fit(ui.painter(), &long,
                            w::font_medium(SpTypography::FIELD_LABEL * scale), width, height);
                        let mut job = egui::text::LayoutJob::simple(long.clone(), font, SpPalette::HIGH_EMPHASIS, width);
                        job.wrap.max_rows = lines;
                        job.wrap.overflow_character = Some('\u{2026}');
                        let galley = ui.painter().layout_job(job);
                        assert!(galley.size().y <= height + 0.5, "no sliced last line");
                        assert!((1..=2).contains(&lines) && galley.rows.len() <= lines);
                    }
                }
            }
        });
        textures.finish(&mut output);

        // A shallow viewport at 150% can fit one whole 44px action, not
        // the nominal 54px/longer Settings or disclosure row. It remains
        // registered offscreen and becomes actionable only when fully shown.
        let pane = Rect::from_min_max(pos2(620.0, 80.0), pos2(900.0, 129.0));
        let span = Rangef::new(632.0, 888.0);
        let mut model = w52_long_notice_fixture(0);
        let mut focus = Focus::default();
        let settings = qa_id("notification-preferences");
        focus.current = Some(settings);
        let mut seen = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            if seen.is_some() { return; }
            focus.begin(ui, None, true);
            let action = draw_notifications(ui, &mut focus, pane, span, pane.top(), 1.5, true,
                Place::Page, &model, false, |_, _, _, _| panic!("empty model")).1;
            seen = Some((action, focus.focused().unwrap().0));
        });
        textures.finish(&mut out);
        let (action, rect) = seen.unwrap();
        assert_eq!(action, None);
        assert!(rect.height() >= paint::MIN_HIT_TARGET_PX && rect.height() <= pane.height());
        let start = pane.top() - (rect.top() - pane.top());
        model.unread = 0;
        let mut neutral = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            if neutral.is_some() { return; }
            focus.begin(ui, None, false);
            neutral = Some(draw_notifications(ui, &mut focus, pane, span, start, 1.5, true,
                Place::Page, &model, false, |_, _, _, _| panic!("empty model")).1);
        });
        textures.finish(&mut out);
        assert_eq!(neutral.unwrap(), None);
        let mut settled = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            if settled.is_some() { return; }
            focus.begin(ui, None, true);
            let action = draw_notifications(ui, &mut focus, pane, span, start, 1.5, true,
                Place::Page, &model, false, |_, _, _, _| panic!("empty model")).1;
            settled = Some((action, focus.focused().unwrap().0));
        });
        textures.finish(&mut out);
        assert_eq!(settled.unwrap().0, Some(ActivityAction::ToggleNotificationPreferences));
    }

    #[test]
    fn w52_activity_pointer_loss_retires_contact_before_release() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let row = Rect::from_min_size(pos2(44.0, 129.0), vec2(200.0, 46.0) * scale);
            let pos = row.center();
            let release = || Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            };
            let touch = |phase| Event::Touch {
                device_id: egui::TouchDeviceId(7),
                id: egui::TouchId(1),
                phase,
                pos,
                force: None,
            };

            let cancelled = NoticeContact::from_events(
                &[Event::PointerGone, release(), touch(TouchPhase::End)],
                row,
            );
            assert!(cancelled.invalid, "a delayed release cannot undo pointer loss");
            assert_eq!(cancelled.release, Some(pos));
            assert!(cancelled.touch_end);

            let settled = NoticeContact::from_events(
                &[release(), Event::PointerGone, touch(TouchPhase::End)],
                row,
            );
            assert!(!settled.invalid, "ordinary touch-up must remain valid");
            assert_eq!(settled.release, Some(pos));
            assert_eq!(settled.touch, Some((egui::TouchDeviceId(7), egui::TouchId(1))));
            assert!(settled.touch_end);

            let cancelled = NoticeContact::from_events(
                &[release(), Event::PointerGone, touch(TouchPhase::Cancel)],
                row,
            );
            assert!(cancelled.invalid, "an explicit touch cancellation still wins");
        }
    }

    #[test]
    fn w51_compact_timeline_keeps_the_whole_image_at_fractional_left_edge() {
        // Reproduce the old center-roundtrip error from the real compact
        // height/thumbnail formula at 1.42x. The input is entirely synthetic.
        let s = 1.42_f32;
        let viewport = Rect::from_min_max(
            pos2(1340.7725830078125, 142.21627807617188),
            pos2(1899.7943115234375, 228.16029357910156),
        );
        let height = super::super::rail::adaptive_activity_height(paint::row_height(89.0, s), viewport.height());
        let row = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top() + height));
        let size = (55.5 * s).min(row.height() - 10.0*s).min(row.width()*0.24).max(1.0);
        let old = Rect::from_center_size(row.left_center() + vec2(size*0.5, 0.0), vec2(size, size));
        assert!(old.left() < row.left());
        assert!(!row.contains_rect(old));
        let anchored = activity_thumbnail(row, size, 0.0);
        assert_eq!(anchored.left(), row.left());
        assert!(row.contains_rect(anchored));
        let sliced = Rect::from_min_max(viewport.min + vec2(0.25,0.0), viewport.max);
        assert!(super::super::rail::complete_activity_row(row,sliced).is_none());

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0,1080.0));
        let mut focus = Focus::default();
        for (clip, want) in [(viewport, true), (sliced, false)] {
            let mut avatars = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
                avatars.clear();
                focus.begin(ui,None,false);
                let mut rows = Rows {
                    ui, focus:&mut focus, clip, viewport:clip, span:Rangef::new(viewport.left(),viewport.right()),
                    y:viewport.top(), scale:s, active:true, place:Place::Page, gap12:None,
                    press_domain:ActivityPressDomain::Notice,
                };
                assert!(!rows.preview(notice_id(91,0),PreviewKind::Notice,Some(Preview {
                    title:"Synthetic", meta:"Fixture", status_color:SpPalette::LABEL_SUBTEXT,
                    unread_dot:false, unread_count:0,
                }),|_,r| avatars.push(r)));
            });
            textures.finish(&mut out);
            assert_eq!(avatars.len(),usize::from(want));
            if want { assert_eq!(avatars[0], anchored); }
        }
    }

    #[test]
    fn w51_friend_roster_keeps_exact_identity_and_retires_old_controller_press() {
        let ids = [MOCK_FRIEND, MOCK_FRIEND+1, MOCK_FRIEND+2];
        let mut model = FriendsModel { owner_epoch: (1, 1), compact:false, friends:ids.into_iter().map(|steam_id| FriendRowItem {
            steam_id, display_name:"Synthetic".into(), status_text:"Online".into(),
            status_color:SpPalette::BLUE_8, unread:0,
        }).collect() };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO,vec2(1200.0,800.0));
        let pane = Rect::from_min_max(pos2(650.0,80.0),pos2(1180.0,740.0));
        let span = Rangef::new(670.0,1160.0);
        let target=friend_id(ids[1]);
        let mut focus=Focus::default();
        focus.current=Some(target);
        let mut frame = |focus:&mut Focus, model:&FriendsModel, pressed| {
            let mut actions=Vec::new();
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui|{
                focus.begin(ui,None,pressed);
                actions.extend(draw_friends(ui,focus,pane,span,80.0,1.42,true,Place::Page,
                    model,None,|_,_,_|{}).1);
            });
            textures.finish(&mut out);
            assert!(actions.len()<=1);
            actions.first().copied()
        };
        assert_eq!(frame(&mut focus,&model,false),None);
        model.friends.swap(0,1);
        model.compact=true;
        assert_eq!(frame(&mut focus,&model,true),None);
        assert_eq!(focus.current,Some(target));
        assert_eq!(frame(&mut focus,&model,true),Some(ActivityAction::OpenChat(ids[1])));
        for owner_epoch in [(2, 1), (2, 2)] {
            model.owner_epoch = owner_epoch;
            assert_eq!(frame(&mut focus, &model, true), None);
            assert_eq!(focus.current, Some(qa_id("friends-page")));
            focus.current = Some(target);
            assert_eq!(frame(&mut focus, &model, true), Some(ActivityAction::OpenChat(ids[1])));
        }
        model.friends.retain(|f|f.steam_id!=ids[1]);
        assert_eq!(frame(&mut focus,&model,true),None);
        assert_eq!(focus.current,Some(qa_id("friends-page")));
    }

    #[test]
    fn w52_friend_touch_cannot_follow_an_identical_roster_into_a_new_login() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut model = FriendsModel {
            owner_epoch: (1, 1), compact: false,
            friends: vec![FriendRowItem {
                steam_id: MOCK_FRIEND, display_name: "Fixture".into(), status_text: "Offline".into(),
                status_color: SpPalette::BLUE_8, unread: 2,
            }],
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(650.0, 640.0));
        let span = Rangef::new(72.0, 628.0);
        let mut focus = Focus::default();
        let mut frame = |model: &FriendsModel, events, time| {
            let mut observed = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() },
                |ui| {
                    if observed.is_some() { return; }
                    focus.begin(ui, None, false);
                    let mut avatar = None;
                    let action = draw_friends(ui, &mut focus, pane, span, 80.0, 1.0, true, Place::Page,
                        model, None, |_, _, rect| avatar = Some(rect.center())).1;
                    let key = activity_press_key(ui, ActivityPressDomain::Friend);
                    let held = ui.ctx().data(|d| d.get_temp::<NoticePress>(key)).map(|p| (p.id, p.touch));
                    observed = Some((action, avatar.unwrap(), held));
                },
            );
            textures.finish(&mut output);
            observed.unwrap()
        };
        let pos = frame(&model, vec![], 1.0).1;
        let touch = |pressed| vec![
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
                phase: if pressed { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
        ];
        assert_eq!(frame(&model, vec![Event::PointerMoved(pos)], 1.1).0, None);
        let press = frame(&model, touch(true), 1.2);
        assert_eq!(press.0, None);
        assert_eq!(press.2, Some((friend_id(MOCK_FRIEND), Some((TouchDeviceId(1), TouchId(1))))));
        model.owner_epoch = (1, 2);
        let release = frame(&model, touch(false), 1.3);
        assert_eq!(release.0, None);
        assert_eq!(release.2, None);
        assert_eq!(frame(&model, vec![Event::PointerMoved(pos)], 1.9).0, None);
        assert_eq!(frame(&model, touch(true), 2.0).0, None);
        assert_eq!(frame(&model, touch(false), 2.1).0, Some(ActivityAction::OpenChat(MOCK_FRIEND)));
    }

    #[test]
    fn w51_notice_readback_retires_disappearing_mark_all_summary_and_service_row() {
        let mut model=w27_live_notice_fixture();
        model.unread=1;model.can_mark_all=true;model.pending_friends=1;model.pending_gifts=1;
        let old=NoticeRoster::from_model(&model,&order_notice_rows(&model.items,|_|None));
        let notice=notice_id(model.items[0].id,model.items[0].index);
        model.unread=0;model.can_mark_all=false;model.pending_friends=0;
        let read=NoticeRoster::from_model(&model,&order_notice_rows(&model.items,|_|None));
        let preferences=Some(qa_id("notification-preferences"));
        assert_eq!(read.resolve_focus(&old,qa_id("mark-all")),preferences);
        assert_eq!(read.resolve_focus(&old,qa_id("friends")),preferences);
        assert_eq!(read.resolve_focus(&old,qa_id("gifts")),Some(qa_id("gifts")),
            "the surviving gifts summary moved into the lead row, retaining its real identity");
        let mut other_owner=model.clone();
        other_owner.owner_epoch=Some((9,2));
        let other=NoticeRoster::from_model(&other_owner,&order_notice_rows(&other_owner.items,|_|None));
        assert_eq!(other.resolve_focus(&old,qa_id("gifts")),preferences);
        assert_eq!(read.resolve_focus(&old,notice),Some(notice));
        model.service_available=false;
        let unavailable=NoticeRoster::from_model(&model,&order_notice_rows(&model.items,|_|None));
        assert_eq!(unavailable.resolve_focus(&read,notice),preferences);
    }

    #[test]
    fn w51_friends_toolbar_requires_a_fresh_pointer_after_layout_moves() {
        use egui::{Event, Modifiers, PointerButton};
        let model=FriendsModel{owner_epoch:(1,1),compact:false,friends:Vec::new()};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1000.0,700.0));
        let pane=Rect::from_min_max(pos2(500.0,50.0),pos2(980.0,650.0));
        let span=Rangef::new(520.0,960.0);
        let mut focus=Focus::default();
        let toolbar=qa_id("friends-page");
        let mut frame=|start,events| {
            let mut actions=Vec::new();
            let mut rect=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                actions.extend(draw_friends(ui,&mut focus,pane,span,start,1.42,true,Place::Page,
                    &model,None,|_,_,_|{}).1);
                rect=ui.ctx().read_response(toolbar).map(|r|r.interact_rect);
            });
            textures.finish(&mut out);
            assert!(actions.len()<=1);
            (actions.first().copied(),rect.expect("Friends toolbar"))
        };
        let old=frame(80.0,Vec::new()).1;
        let pos=old.center();
        let tap=|pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        assert_eq!(frame(80.0,vec![Event::PointerMoved(pos)]).0,None);
        assert_eq!(frame(80.0,vec![tap(true)]).0,None);
        let moved=frame(92.0,vec![]);
        assert_ne!(moved.1,old);
        assert!(moved.1.contains(pos));
        assert_eq!(frame(92.0,vec![tap(false)]).0,None);
        assert_eq!(frame(92.0,vec![tap(true)]).0,None);
        assert_eq!(frame(92.0,vec![tap(false)]).0,Some(ActivityAction::OpenFriendsPage));
    }

    #[test]
    fn wave29_caption_and_metadata_never_cross_thumbnail_or_badge_at_150_percent() {
        let row = Rect::from_min_size(pos2(10.5, 40.0), vec2(240.0, 108.0));
        for right in [65.0, 100.0, 234.0] {
            let (title, meta) = preview_text_bands(row, 79.5, right, 110.0);
            assert!(title.bottom() <= meta.top());
            assert!(title.left() >= 79.5 && meta.right() <= right);
            assert_eq!(title.is_positive(), right > 79.5);
        }
    }

    const MOCK_FRIEND: SteamId = 76561198000000001;
    const MOCK_CHAT: &str = "private fixture text";
    const REDACTED: &str = "redacted fixture";

    fn fixture() -> NotificationsModel {
        NotificationsModel {
            friend_request_routes: Default::default(),
            invite_alias_slots: Default::default(),
            owner_epoch: Some((1, 1)), refresh: 1,
            unread: 1,
            can_mark_all: true,
            do_not_disturb: false,
            toast_messages: true,
            hide_chat_previews: true,
            pending_gifts: 1,
            pending_friends: 1,
            confirmations: 1,
            items: vec![NotificationRowItem {
                id: 42,
                index: 0,
                time: 0, // existing no-date fixtures preserve original layout
                preview_text: REDACTED.into(),
                is_chat: true,
                invite_identity: None,
                age_label: "2m".into(),
                read: false,
            }],
            service_available: true,
        }
    }

    #[test]
    fn m41z_friend_request_route_only_retires_contact_not_layout() {
        use FriendRequestRouteWitness as Route;
        let mut model = fixture();
        model.items[0].is_chat = false;
        model.items[0].read = true;
        model.items[0].time = 100;
        let index = model.items[0].index;
        model.friend_request_routes.insert(index, Route::Invites);
        let stamp = |m: &NotificationsModel| NoticeRoster::from_model(m, &[(Some(1), &m.items[0])]);
        let previous = VisibleNoticeRoster { roster: stamp(&model), preferences_open: true, retired_frame: None };
        assert_eq!(notice_roster_transition(Some(&previous), &stamp(&model), true, 3), (false, false));
        model.items[0].age_label = "another synthetic age".into();
        model.items[0].preview_text = "another synthetic label".into();
        assert_eq!(notice_roster_transition(Some(&previous), &stamp(&model), true, 3), (false, false));
        model.friend_request_routes.insert(index, Route::Profile(75));
        let replaced = stamp(&model);
        assert_eq!(notice_roster_transition(Some(&previous), &replaced, true, 3), (true, false));
        let retired = VisibleNoticeRoster { roster: replaced.clone(), preferences_open: true, retired_frame: Some(3) };
        assert_eq!(notice_roster_transition(Some(&retired), &replaced, true, 3), (true, false));
        assert_eq!(notice_roster_transition(Some(&retired), &replaced, true, 4), (false, false));
        model.friend_request_routes.insert(index, Route::Unavailable);
        assert_eq!(notice_roster_transition(Some(&retired), &stamp(&model), true, 4), (true, false));
    }


    #[test]
    fn m49r_notice_tab_return_reconciles_only_current_rows() {
        use super::super::rail::{self, RailInput};

        // Two section-local Focus owners mirror the drawer's selection storage.
        // This headless replay exercises the rail and notice painter, not native B dispatch.
        for (width, scale) in [(450.0, 1.0), (329.0, 1.5)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
            let pane = Rect::from_min_size(pos2(102.0, 48.0), vec2(width, 600.0));
            let span = Rangef::new(pane.left() + 12.0, pane.right() - 12.0);
            let settings_row = qa_id("notification-preferences");
            let notice_tab = Id::unique(("bp-qa-tab", "notice-test"));
            let system_tab = Id::unique(("bp-qa-tab", "system-test"));
            let tabs = [notice_tab, system_tab];
            let surviving = notice_id(77, 0);
            let tail = notice_id(42, 1);
            let mut focus = Focus::default();
            focus.current = Some(tail);
            let mut system_focus = Focus::default();
            system_focus.current = Some(system_tab);
            let mut model = fixture();
            model.pending_friends = 0;
            model.pending_gifts = 0;
            model.confirmations = 0;
            model.hide_chat_previews = false;
            model.items[0].index = 1;
            model.items[0].time = 1_767_225_601;
            model.items[0].is_chat = false;
            let mut head = model.items[0].clone();
            head.id = 77;
            head.index = 0;
            head.time += 1;
            model.items.insert(0, head);
            model.unread = 2;
            let mut time = 0.0;
            let mut frame = |notice: bool, model: &NotificationsModel, confirm| {
                time += 0.1;
                let (tab, focus) = if notice {
                    (notice_tab, &mut focus)
                } else {
                    (system_tab, &mut system_focus)
                };
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    time: Some(time), screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    rail::begin_focus(ui, focus, RailInput {
                        preferred_entry: &[], visible_tabs: &tabs, active_tab: tab,
                        decky_subpage: false, dir: None, pressed: confirm, active: true,
                    });
                    for (index, id) in tabs.into_iter().enumerate() {
                        let rect = Rect::from_min_size(pos2(35.0, 50.0 + index as f32 * 52.0), vec2(50.0, 50.0));
                        rail::register_rail_slot(ui, focus, id, rect, screen, screen, true);
                    }
                    let action = if notice {
                        draw_notifications(ui, focus, pane, span, 64.0, scale, true, Place::Page,
                            model, false, |_, _, _, _| {}).1
                    } else {
                        // No notice subtree is drawn/registered on a different tab.
                        None
                    };
                    let painted_anchor = focus.current;
                    focus.end(&[tab], tab);
                    result = Some((action, focus.current, focus.exists(tail), focus.exists(surviving),
                        focus.focused().is_some_and(|(row, place)| place == Place::Page && pane.contains_rect(row)), painted_anchor));
                });
                textures.with_frame(&mut out, |_, out| {
                    let empty = out.shapes.iter().any(|s| has_text(&s.shape, t!("You're all caught up.")));
                    let (action, current, tail, survivor, visible, painted_anchor) = result.unwrap();
                    ((action, current, tail, survivor, visible), empty, painted_anchor)
                })
            };

            assert_eq!(frame(true, &model, false).0, (None, Some(tail), true, true, true));
            assert_eq!(frame(false, &model, false).0, (None, Some(system_tab), false, false, false));
            assert_eq!(frame(true, &model, false).0, (None, Some(tail), true, true, true),
                "switching alone keeps the verified notification row");

            frame(false, &model, false);
            model.items.pop();
            model.unread = 1;
            model.refresh += 1;
            let (after_tail, _, anchor) = frame(true, &model, true);
            assert_eq!(after_tail, (None, Some(surviving), false, true, true),
                "the vanished tail cannot spend confirm on its surviving neighbor");
            assert_eq!(anchor, Some(surviving),
                "the notice paint reanchors the survivor before generic Focus::end");
            assert_eq!(frame(true, &model, true).0.0, Some(ActivityAction::OpenNotification { id: 77, index: 0 }),
                "a new confirm on the presented survivor still works");

            frame(false, &model, false);
            model.items.clear();
            model.unread = 0;
            model.refresh += 1;
            assert_eq!(frame(true, &model, true), ((None, Some(settings_row), false, false, true), true, Some(settings_row)),
                "after clearing while away, focus belongs to the visible settings row, not a dead card");
            assert_eq!(frame(true, &model, true).0.0, Some(ActivityAction::ToggleNotificationPreferences));
        }
    }

    fn has_text(shape: &Shape, expected: &str) -> bool {
        match shape {
            Shape::Text(text) => text.galley.job.text == expected,
            Shape::Vec(children) => children.iter().any(|child| has_text(child, expected)),
            _ => false,
        }
    }

    fn run(
        target: Id,
        active: bool,
        draw: impl Fn(&Ui, &mut Focus, Rect, Rangef, bool) -> (f32, Option<ActivityAction>),
    ) -> (Option<ActivityAction>, egui::FullOutput) {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 900.0));
        let span = Rangef::new(460.0, 880.0);
        let mut focus = Focus::default();
        let mut action = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                focus.current = Some(target);
                focus.begin(ui, None, true);
                (_, action) = draw(ui, &mut focus, screen, span, active);
            },
        );
        textures.finish(&mut output);
        (action, output)
    }

    fn notices(
        model: &NotificationsModel,
        target: Id,
        active: bool,
    ) -> (Option<ActivityAction>, egui::FullOutput, usize) {
        notices_with_preferences(model, target, active, true)
    }

    fn notices_with_preferences(
        model: &NotificationsModel,
        target: Id,
        active: bool,
        preferences_open: bool,
    ) -> (Option<ActivityAction>, egui::FullOutput, usize) {
        let pictures = std::cell::Cell::new(0);
        let (action, output) = run(target, active, |ui, focus, clip, span, active| {
            draw_notifications(
                ui,
                focus,
                clip,
                span,
                0.0,
                1.0,
                active,
                Place::Page,
                model,
                preferences_open,
                |_, id, index, rect| {
                    assert_eq!((id, index), (42, 0));
                    assert!(rect.is_positive());
                    pictures.set(pictures.get() + 1);
                },
            )
        });
        (action, output, pictures.get())
    }

    #[test]
    fn w24_qam_notice_inbox_leads_with_true_summary_and_prefs_take_one_action() {
        let mut model = fixture();
        model.hide_chat_previews = false;
        model.items[0].preview_text = "Visible notice fixture".to_owned();
        model.pending_gifts = 0;
        model.confirmations = 0;
        let item = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let pref = qa_id("notification-preferences");
        let control = qa_id("hide-chat-previews");

        let (action, out, pictures) = notices_with_preferences(&model, item, true, false);
        assert_eq!(action, Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        assert_eq!(pictures, 1);
        let notice_y = out.shapes.iter().find_map(|entry| match &entry.shape {
            Shape::Text(t) if t.galley.job.text == "Visible notice fixture" => Some(t.pos.y),
            _ => None,
        }).expect("visible real notice");
        assert!(notice_y < 68.0, "toolbar and real summary should share the first row: {notice_y}");
        assert!(out.shapes.iter().any(|entry| has_text(&entry.shape, t!("Settings"))));
        assert!(!out.shapes.iter().any(|entry| has_text(&entry.shape, t!("Hide chat previews"))));
        assert_eq!(notices_with_preferences(&model, pref, true, false).0, Some(ActivityAction::ToggleNotificationPreferences));
        assert_eq!(notices_with_preferences(&model, pref, false, false).0, None);
        assert_eq!(notices_with_preferences(&model, control, true, false).0, None);
        assert_eq!(notices_with_preferences(&model, qa_id("friends"), true, false).0,
            Some(ActivityAction::OpenSummary(NotificationSummaryKind::FriendRequests)));

        let (privacy, private, pictures) = notices_with_preferences(&model, control, true, true);
        assert_eq!(privacy, Some(ActivityAction::ToggleHideChatPreviews));
        assert_eq!(pictures, 0, "the normal privacy change still hides art this frame");
        assert!(!private.shapes.iter().any(|entry| has_text(&entry.shape, "Visible notice fixture")));

        model.service_available = false;
        let (action, unavailable, pictures) = notices_with_preferences(&model, qa_id("friends"), true, false);
        assert_eq!((action, pictures), (None, 0));
        assert!(unavailable.shapes.iter().any(|entry| has_text(&entry.shape, t!("Notifications unavailable"))));
    }

    #[test]
    fn w52_qam_empty_snapshot_does_not_erase_real_unread_count() {
        let mut model = fixture();
        model.items.clear();
        model.pending_gifts = 0;
        model.pending_friends = 0;
        model.confirmations = 0;
        model.unread = 7;
        let target = Id::new("w52-empty-timeline-fixture");
        let (_, pending, pictures) = notices_with_preferences(&model, target, true, false);
        assert_eq!(pictures, 0);
        assert!(pending.shapes.iter().any(|entry| has_text(&entry.shape, &t!("{n} unread", n = 7))));
        assert!(pending.shapes.iter().any(|entry| has_text(&entry.shape, t!("Readback unavailable"))));
        assert!(!pending.shapes.iter().any(|entry| has_text(&entry.shape, t!("You're all caught up."))));
        model.unread = 0;
        let (_, settled, _) = notices_with_preferences(&model, target, true, false);
        assert!(settled.shapes.iter().any(|entry| has_text(&entry.shape, t!("You're all caught up."))));
        assert!(!settled.shapes.iter().any(|entry| has_text(&entry.shape, t!("Readback unavailable"))));
    }

    #[test]
    fn w52_qam_count_caption_survives_cached_disconnect_and_tracks_the_new_snapshot() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(420.0, 60.0), pos2(880.0, 640.0));
        let span = Rangef::new(440.0, 860.0);
        let mut focus = Focus::default();
        let mut frame = |model: &NotificationsModel| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    ui.set_clip_rect(pane);
                    focus.begin(ui, None, false);
                    let (_, action) = draw_notifications(
                        ui, &mut focus, pane, span, 80.0, 1.0, true, Place::Page,
                        model, true, |_, _, _, _| panic!("an empty inbox has no artwork"),
                    );
                    assert_eq!(action, None);
                },
            );
            textures.finish(&mut out);
            out
        };
        let visible = |out: &egui::FullOutput, expected: &str| {
            out.shapes.iter().any(|entry| match &entry.shape {
                Shape::Text(text) if text.galley.job.text == expected && !text.galley.elided => {
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    bounds.is_positive() && entry.clip_rect.expand(0.01).contains_rect(bounds)
                }
                _ => false,
            })
        };
        let painted = |out: &egui::FullOutput, text: &str| {
            out.shapes.iter().any(|entry| has_text(&entry.shape, text))
        };
        let seven = t!("{n} unread", n = 7);
        let two = t!("{n} unread", n = 2);
        let mut model = fixture();
        model.items.clear();
        model.pending_gifts = 0;
        model.pending_friends = 0;
        model.confirmations = 0;
        model.unread = 7;
        let live = frame(&model);
        assert!(visible(&live, &seven));
        assert!(visible(&live, t!("Mark all as read")));

        // Same-account disconnect leaves the host's cache, but loses live permission.
        model.refresh = 0;
        model.can_mark_all = false;
        let cached = frame(&model);
        assert!(visible(&cached, &seven));
        assert!(visible(&cached, t!("Settings")));
        assert!(visible(&cached, t!("Readback unavailable")));
        assert!(!painted(&cached, t!("Mark all as read")));
        assert!(!painted(&cached, t!("You're all caught up.")));

        // The next accepted snapshot changes the count, even before cards arrive.
        model.refresh = 2;
        model.unread = 2;
        let refreshed = frame(&model);
        assert!(visible(&refreshed, &two));
        assert!(!painted(&refreshed, &seven));
        assert!(visible(&refreshed, t!("Readback unavailable")));

        // With no scoped snapshot, neither the old count nor a fabricated zero is shown.
        model.owner_epoch = None;
        model.refresh = 0;
        model.unread = 0;
        model.service_available = false;
        let absent = frame(&model);
        assert!(visible(&absent, t!("Settings")));
        assert!(visible(&absent, t!("Notifications unavailable")));
        assert!(!painted(&absent, &two));
        assert!(!painted(&absent, &t!("{n} unread", n = 0)));
        assert!(!painted(&absent, t!("You're all caught up.")));
    }

    #[test]
    fn w52_qam_notice_disclosure_collapse_revokes_hidden_child_and_old_press() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 1050.0));
        let pane = Rect::from_min_max(pos2(550.0, 45.0), pos2(1180.0, 1000.0));
        let span = Rangef::new(570.0, 1160.0);
        let model = fixture();
        let child = qa_id("hide-chat-previews");
        let settings = qa_id("notification-preferences");
        let mut focus = Focus::default();
        focus.current = Some(child);
        let mut draw = |focus: &mut Focus, open, confirm, seed_contact| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, confirm);
                let action = draw_notifications(ui, focus, pane, span, 70.0, 1.0, true, Place::Page,
                    &model, open, |_,_,_,_| {}).1;
                let key = activity_press_key(ui, ActivityPressDomain::Notice);
                if seed_contact {
                    let rect = ui.ctx().read_response(child).expect("painted preference child").interact_rect;
                    let frame = ui.ctx().cumulative_frame_nr();
                    ui.ctx().data_mut(|d| d.insert_temp(key, NoticePress { id: child, rect, frame, touch: None }));
                }
                let pending = ui.ctx().data(|d| d.get_temp::<NoticePress>(key)).map(|p| p.id);
                result = Some((action, focus.current, pending));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert_eq!(draw(&mut focus, true, false, true), (None, Some(child), Some(child)));
        assert_eq!(draw(&mut focus, false, true, false), (None, Some(settings), None),
            "collapse retires the child's held press and focuses the still-present disclosure");
        assert_eq!(draw(&mut focus, false, false, false), (None, Some(settings), None));
        assert_eq!(draw(&mut focus, false, true, false).0, Some(ActivityAction::ToggleNotificationPreferences),
            "a fresh visible confirm remains available");
        assert_eq!(draw(&mut focus, true, true, false).0, None, "re-expansion does not replay the prior edge");
    }

    #[test]
    fn m4_activity_notifications_preserve_typed_ui_intents_without_effects() {
        use ActivityAction as A;
        use NotificationSummaryKind as K;
        let mut m = fixture();
        for (key, intent) in [
            ("mark-all", A::MarkAllRead),
            ("notification-toasts", A::ToggleDoNotDisturb),
            ("chat-toasts", A::ToggleChatToasts),
            ("hide-chat-previews", A::ToggleHideChatPreviews),
            ("notifications-page", A::OpenNotificationsPage),
            ("gifts", A::OpenSummary(K::Gifts)),
            ("friends", A::OpenSummary(K::FriendRequests)),
            ("confirmations", A::OpenSummary(K::MobileConfirmations)),
        ] {
            assert_eq!(notices(&m, qa_id(key), true).0, Some(intent));
            assert_eq!(notices(&m, qa_id(key), false).0, None);
        }
        assert_eq!(
            [
                K::Gifts.steam_kind(),
                K::FriendRequests.steam_kind(),
                K::MobileConfirmations.steam_kind()
            ],
            [2, 5, 26]
        );
        let correct = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let wrong = Id::unique(("bp-qa-notification", 43u64, 0usize));
        assert_eq!(
            notices(&m, correct, true).0,
            Some(A::OpenNotification { id: 42, index: 0 })
        );
        assert_eq!(
            notices(&m, wrong, true).0,
            None,
            "a recycled index is not the same notice"
        );
        assert_eq!(notices(&m, correct, false).0, None);
        assert!(!m.items[0].read);
        m.can_mark_all = false;
        assert_eq!(notices(&m, qa_id("mark-all"), true).0, None);
        m.can_mark_all = true;
        m.unread = 0;
        assert_eq!(notices(&m, qa_id("mark-all"), true).0, None);
        m.service_available = false;
        assert_eq!(notices(&m, correct, true).0, None);
    }

    #[test]
    fn m4_activity_notify_refuses_reordered_missing_or_other_account_rows() {
        use ActivityAction::OpenNotification;
        let model = fixture();
        let target = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let Some(OpenNotification { id, index }) = notices(&model, target, true).0 else {
            panic!("fixture intent missing");
        };
        #[derive(Clone, Copy)]
        struct Row {
            id: u64,
            read: bool,
        }
        let selected = Row {
            id: 42,
            read: false,
        };
        let new_item = Row {
            id: 43,
            read: false,
        };
        let mut fake_effects = Vec::new();
        let mut receive = |actor_matches, items: &[Row], id, index| {
            if let Some(item) = matching_notice(actor_matches, items, id, index, |item| item.id) {
                fake_effects.push(("open", item.id));
                if !item.read {
                    fake_effects.push(("mark", item.id));
                }
            }
        };
        receive(false, &[selected], id, index);
        receive(true, &[new_item, selected], id, index);
        receive(true, &[new_item], id, index);
        receive(true, &[], id, index);
        let tail = [selected; MAX_NOTIFICATIONS + 1];
        receive(true, &tail, id, MAX_NOTIFICATIONS);
        receive(true, &[selected, new_item], id, index);
        assert_eq!(fake_effects, [("open", 42), ("mark", 42)]);
        assert!(!model.items[0].read);
    }

    #[test]
    fn m4_activity_mark_all_matrix_requires_current_actor_live_non_demo_unread() {
        for actor in [false, true] {
            for live in [false, true] {
                for demo in [false, true] {
                    for unread in [0, 2] {
                        let allowed = actor && live && !demo && unread > 0;
                        let mut model = fixture();
                        model.unread = unread;
                        model.can_mark_all = mark_all_allowed(actor, live, demo, unread);
                        assert_eq!(model.can_mark_all, allowed);
                        assert_eq!(
                            notices(&model, qa_id("mark-all"), true).0,
                            allowed.then_some(ActivityAction::MarkAllRead)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn m4_activity_privacy_blocks_private_text_and_avatar_even_with_raw_fixture() {
        let mut m = fixture();
        let target = Id::unique(("bp-qa-notification", 42u64, 0usize));
        m.items[0].preview_text = MOCK_CHAT.into();
        let (_, private, pictures) = notices(&m, target, true);
        assert_eq!(
            pictures, 0,
            "private chat must not call the identity/art receiver"
        );
        assert!(
            private
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, icons::CHATS))
        );
        assert!(
            !private
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, MOCK_CHAT))
        );

        m.hide_chat_previews = false;
        let (_, unhidden, pictures) = notices(&m, target, true);
        assert_eq!(pictures, 1);
        assert!(
            unhidden
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, MOCK_CHAT))
        );
        let (action, enabling, pictures) = notices(&m, qa_id("hide-chat-previews"), true);
        assert_eq!(action, Some(ActivityAction::ToggleHideChatPreviews));
        assert_eq!(
            pictures, 0,
            "do not paint the previous picture while turning privacy on"
        );
        assert!(
            !enabling
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, MOCK_CHAT))
        );
        assert_eq!(m.items[0].preview_text, MOCK_CHAT);

        m.hide_chat_previews = true;
        m.items[0].is_chat = false;
        m.items[0].preview_text = REDACTED.into();
        let (_, non_chat, pictures) = notices(&m, target, true);
        assert_eq!(
            pictures, 1,
            "privacy does not erase a non-chat notification picture"
        );
        assert!(
            non_chat
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, REDACTED))
        );
    }

    type W27NoticeProbe = (f32, Option<ActivityAction>, egui::FullOutput, Vec<(u64, usize, Rect)>);

    fn w27_notice_probe(
        model: &NotificationsModel,
        span: Rangef,
        target: Id,
        confirm: bool,
        preferences: bool,
    ) -> W27NoticeProbe {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let body = Rect::from_min_max(pos2(1350.4, 216.0), pos2(1920.0, 1006.0));
        let mut pictures = Vec::new();
        let mut state = (0.0, None);
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(body);
            focus.current = Some(target);
            focus.begin(ui, None, confirm);
            state = draw_notifications(
                ui, &mut focus, body, span, 224.51, 1.495, true, Place::Page, model, preferences,
                |_, id, index, rect| pictures.push((id, index, rect)),
            );
        });
        textures.finish(&mut out);
        (state.0, state.1, out, pictures)
    }

    fn w27_live_notice_fixture() -> NotificationsModel {
        let mut m = fixture();
        m.pending_friends = 0;
        m.pending_gifts = 0;
        m.confirmations = 0;
        m.hide_chat_previews = false;
        m.items[0].is_chat = true;
        m.items[0].preview_text = MOCK_CHAT.into();
        m.items[0].age_label = "17 hours ago fixture".into();
        let mut next = m.items[0].clone();
        next.id = 77;
        next.index = 1;
        next.is_chat = false;
        next.read = true;
        next.preview_text = "A deliberately longer second notice title to exercise the real two-line wrap without covering its time".into();
        next.age_label = "4 days ago fixture".into();
        m.items.push(next);
        m
    }

    #[test]
    fn w27_notice_timeline_matches_wide_media_pitch_without_faking_content() {
        let m = w27_live_notice_fixture();
        let first = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let second = Id::unique(("bp-qa-notification", 77u64, 1usize));
        let span = Rangef::new(1380.4, 1889.6);
        let (end, action, out, pictures) = w27_notice_probe(&m, span, second, true, false);
        assert_eq!(action, Some(ActivityAction::OpenNotification { id: 77, index: 1 }));
        assert_eq!(pictures.len(), 2);
        assert_eq!((pictures[0].0, pictures[0].1, pictures[1].0, pictures[1].1), (42, 0, 77, 1));
        let a = pictures[0].2;
        let b = pictures[1].2;
        assert!((82.0..=84.0).contains(&a.width()) && (82.0..=84.0).contains(&a.height()));
        assert!((132.0..=134.0).contains(&(b.top() - a.top())));
        assert!((1369.0..=1372.0).contains(&a.left()) && (292.0..=297.0).contains(&a.top()));
        assert!((534.0..=538.0).contains(&end));
        assert_eq!(w27_notice_probe(&m, span, first, true, false).1,
            Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        for item in &m.items {
            let title = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Text(t) if t.galley.text() == item.preview_text => Some(t),
                _ => None,
            }).expect("the actual item title stays visible");
            let age = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Text(t) if t.galley.text() == item.age_label => Some(t),
                _ => None,
            }).expect("the actual displayed age stays visible");
            assert!((1480.0..=1485.0).contains(&title.pos.x));
            assert!(title.pos.y + title.galley.size().y <= age.pos.y + 0.5);
        }
    }

    #[test]
    fn w27_notice_timeline_privacy_preserves_geometry_and_compact_fallback() {
        let mut m = w27_live_notice_fixture();
        let first = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let wide = Rangef::new(1380.4, 1889.6);
        let (normal_end, _, _, actual) = w27_notice_probe(&m, wide, first, false, true);
        let (private_end, change, frame, pictures) = w27_notice_probe(&m, wide, qa_id("hide-chat-previews"), true, true);
        assert_eq!(change, Some(ActivityAction::ToggleHideChatPreviews));
        assert!((private_end - normal_end).abs() < 0.02);
        assert!(pictures.is_empty(), "no stale picture callbacks while enabling privacy");
        assert!(!frame.shapes.iter().any(|item| has_text(&item.shape, MOCK_CHAT)));
        assert!((82.0..=84.0).contains(&actual[0].2.width()));

        m.hide_chat_previews = true;
        let (masked_end, _, masked, media) = w27_notice_probe(&m, wide, first, false, true);
        assert!((masked_end - normal_end).abs() < 0.02);
        assert_eq!(media, vec![actual[1]], "only the genuine non-private attachment is returned");
        assert!(!masked.shapes.iter().any(|item| has_text(&item.shape, MOCK_CHAT)));
        assert!(masked.shapes.iter().any(|item| has_text(&item.shape, icons::CHATS)));

        m.hide_chat_previews = false;
        let narrow = Rangef::new(1420.0, 1738.0);
        let (_, action, _, compact) = w27_notice_probe(&m, narrow, first, true, false);
        assert_eq!(action, Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        assert!((compact[0].2.width() - 46.0 * 1.495).abs() < 0.02);
        assert!((compact[1].2.top() - compact[0].2.top() - 72.0 * 1.495).abs() < 0.02);
        assert!((compact[0].2.left() - narrow.min - 11.0 * 1.495).abs() < 0.02);
    }

    #[test]
    fn wave25_activity_reveals_whole_rows_before_paint_and_activation() {
        for s in [1.0, 1.5] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let span = Rangef::new(80.0, 380.0);
            let model = FriendsModel { owner_epoch: (1, 1), compact: false, friends: (0..3).map(|i| FriendRowItem {
                steam_id: MOCK_FRIEND + i, display_name: format!("Friend {i}"),
                status_text: "Online".into(), status_color: SpPalette::BLUE_8, unread: 0,
            }).collect() };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let first = 80.0 + paint::row_height(36.0, s);
            let pitch = paint::row_height(56.0, s);
            // Only the middle row fits; the suggested scroll owner must still
            // know the full bounds of both hidden neighbours for reveal.
            let pane = Rect::from_min_max(pos2(60.0, first + pitch / 2.0),
                pos2(400.0, first + pitch * 2.5));
            for n in 0..3 {
                let id = MOCK_FRIEND + n;
                let mut avatars = Vec::new();
                let mut action = None;
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    avatars.clear();
                    focus.current = Some(Id::unique(("bp-qa-friend", id)));
                    focus.begin(ui, None, true);
                    (_, action) = draw_friends(ui, &mut focus, pane, span, 80.0, s, true, Place::Page,
                        &model, None, |_, id, _| avatars.push(id));
                    assert!(focus.exists(Id::unique(("bp-qa-friend", id))));
                });
                textures.finish(&mut out);
                assert_eq!(avatars, vec![MOCK_FRIEND + 1]);
                assert_eq!(action, (n == 1).then_some(ActivityAction::OpenChat(id)));
            }
        }
    }

    #[test]
    fn w36_activity_scroll_keeps_long_list_identity_until_a_whole_fresh_hit() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 720.0));
        let pane = Rect::from_min_max(pos2(60.0, 80.0), pos2(420.0, 410.0));
        let sliced = Rect::from_min_max(pane.min, pos2(310.0, pane.bottom()));
        let span = Rangef::new(80.0, 400.0);
        let model = FriendsModel { owner_epoch: (1, 1), compact: false, friends: (0..48).map(|i| FriendRowItem {
            steam_id: MOCK_FRIEND + i,
            display_name: format!("Long fixture friend {i}"),
            status_text: "Online".into(),
            status_color: SpPalette::BLUE_8,
            unread: if i == 47 { 123 } else { 0 },
        }).collect() };
        let target = Id::unique(("bp-qa-friend", MOCK_FRIEND + 47));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for s in [1.0, 1.25, 1.42, 1.5] {
            let mut focus = Focus::default();
            focus.current = Some(target);
            let mut frame = |focus: &mut Focus, visible: Rect, start: f32, press: bool| {
                let mut avatars = Vec::new();
                let mut result = (0.0, None);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    ui.set_clip_rect(visible);
                    focus.begin(ui, None, press);
                    result = draw_friends(ui, focus, pane, span, start, s, true, Place::Page, &model, None,
                        |_, id, avatar| {
                            assert!(visible.contains_rect(avatar));
                            avatars.push(id);
                        });
                    assert!(focus.exists(target));
                    assert_eq!(focus.current, Some(target));
                });
                textures.finish(&mut out);
                let badge = out.shapes.iter().any(|item| has_text(&item.shape, "99+"));
                (result.0, result.1, avatars, badge)
            };
            let (end, action, avatars, badge) = frame(&mut focus, pane, pane.top(), true);
            assert!(end > pane.bottom() && !avatars.contains(&(MOCK_FRIEND + 47)));
            assert_eq!((action, badge), (None, false));
            let scrolled = pane.top() - (end - pane.bottom()) - 1.0;
            let (_, action, avatars, badge) = frame(&mut focus, sliced, scrolled, true);
            assert_eq!((action, avatars.len(), badge), (None, 0, false));
            // A newly revealed row is not the release/replay of a previous A.
            let (_, action, avatars, badge) = frame(&mut focus, pane, scrolled, false);
            assert_eq!(action, None);
            assert!(avatars.contains(&(MOCK_FRIEND + 47)) && badge);
            assert_eq!(frame(&mut focus, pane, scrolled, true).1,
                Some(ActivityAction::OpenChat(MOCK_FRIEND + 47)));
        }
    }

    #[test]
    fn w36_activity_pointer_release_cannot_click_a_sliced_toolbar_or_notice() {
        use egui::{Event, Modifiers, PointerButton};
        let model = w27_live_notice_fixture();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(450.0, 550.0));
        // The pointer remains within the exposed strip, but the target itself
        // is incomplete. Use an actual synthetic egui press/release pair.
        let sliced = Rect::from_min_max(pane.min, pos2(260.0, pane.bottom()));
        let span = Rangef::new(72.0, 428.0);
        let pos = pos2(155.0, 136.0);
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let mut frame = |clip, events| {
            let mut action = None;
            let mut avatars = 0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                ui.set_clip_rect(clip);
                focus.begin(ui, None, false);
                (_, action) = draw_notifications(ui, &mut focus, pane, span, 80.0, 1.0, true, Place::Page,
                    &model, false, |_, _, _, _| avatars += 1);
            });
            textures.finish(&mut out);
            (action, avatars)
        };
        assert_eq!(frame(pane, vec![Event::PointerMoved(pos)]).0, None);
        assert_eq!(frame(pane, vec![button(true)]).0, None);
        assert_eq!(frame(sliced, vec![button(false)]), (None, 0));
        assert_eq!(frame(pane, vec![]).0, None);
        assert_eq!(frame(pane, vec![button(true)]).0, None);
        assert_eq!(frame(pane, vec![button(false)]).0, Some(ActivityAction::OpenNotification { id: 42, index: 0 }));

        // No hidden settings/mark-all controller intent either.
        for target in [qa_id("notification-preferences"), qa_id("mark-all")] {
            let (action, _) = run(target, true, |ui, focus, _, _, _| {
                draw_notifications(ui, focus, sliced, span, 80.0, 1.0, true, Place::Page,
                    &model, true, |_, _, _, _| panic!("sliced notice has no thumbnail receiver"))
            });
            assert_eq!(action, None);
        }
    }

    #[test]
    fn w46_notice_press_does_not_follow_relayout_or_replacement() {
        use egui::{Event, Modifiers, PointerButton};

        struct NoticeFrame {
            action: Option<ActivityAction>,
            notice: Option<egui::Response>,
            settings: Option<egui::Response>,
            thumbnail: Option<Rect>,
            press: Option<(Id, Rect)>,
        }

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(450.0, 640.0));
        let span = Rangef::new(72.0, 428.0);
        let tap = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let settings_id = qa_id("notification-preferences");
        let moved_by = vec2(0.0, 12.0);
        for scale in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut model = w27_live_notice_fixture();
            let mut frame = |model: &NotificationsModel, start, events| {
                let first = &model.items[0];
                let first_id = notice_id(first.id, first.index);
                let mut observed = None;
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        let mut thumbnail = None;
                        focus.begin(ui, None, false);
                        let (_, action) = draw_notifications(
                            ui, &mut focus, pane, span, start, scale, true, Place::Page,
                            model, false, |_, id, index, rect| {
                                if (id, index) == (first.id, first.index) {
                                    thumbnail = Some(rect);
                                }
                            },
                        );
                        actions.extend(action);
                        // Probe actual widgets after layout, *inside* the pass.
                        // egui end_pass swaps this/prev_pass; read_response
                        // prefers this_pass. After run_ui it can return the
                        // pre-relayout rectangle.
                        let key = activity_press_key(ui, ActivityPressDomain::Notice);
                        observed = Some(NoticeFrame {
                            action: None,
                            notice: ui.ctx().read_response(first_id),
                            settings: ui.ctx().read_response(settings_id),
                            thumbnail,
                            press: ui.ctx().data(|d| d.get_temp::<NoticePress>(key))
                                .map(|p| (p.id, p.rect)),
                        });
                    },
                );
                textures.finish(&mut out);
                assert!(actions.len() <= 1, "repeated paint cannot replay the input");
                let mut observed = observed.expect("actual activity pass");
                observed.action = actions.first().copied();
                observed
            };

            let initial = frame(&model, 80.0, vec![]);
            assert_eq!(initial.action, None);
            // At 150% Settings can occupy its own toolbar row. Identify the
            // actual complete first notice rather than guessing its y offset.
            let first = initial.notice.expect("actual first notice");
            let thumb = initial.thumbnail.expect("actual first notice picture");
            assert_eq!(first.id, notice_id(42, 0));
            assert!(first.interact_rect.is_positive() && first.interact_rect.contains_rect(first.rect));
            assert!(first.interact_rect.contains_rect(thumb));
            let pos = first.interact_rect.center();
            assert_eq!(frame(&model, 80.0, vec![Event::PointerMoved(pos)]).action, None);
            let down = frame(&model, 80.0, vec![tap(pos, true)]);
            assert_eq!(down.action, None);
            assert_eq!(down.press, Some((first.id, first.interact_rect)));
            // Witness real movement while the original contact is held. The
            // actual picture callback must move with the same registered row.
            let held = frame(&model, 92.0, vec![]);
            assert_eq!(held.action, None);
            assert_eq!(held.press, None);
            let shifted = held.notice.expect("actual moved notice");
            let shifted_thumb = held.thumbnail.expect("actual moved notice picture");
            assert_eq!(shifted.id, first.id);
            assert_ne!(shifted.interact_rect, first.interact_rect);
            assert_eq!(shifted.interact_rect, first.interact_rect.translate(moved_by));
            assert_eq!(shifted_thumb, thumb.translate(moved_by));
            assert!(shifted.interact_rect.contains_rect(shifted_thumb));
            assert!(first.interact_rect.contains(pos) && shifted.interact_rect.contains(pos),
                "old down is still physically within both targets");
            assert_eq!(frame(&model, 92.0, vec![tap(pos, false)]).action, None);
            let neutral = frame(&model, 92.0, vec![]);
            assert_eq!(neutral.action, None);
            assert_eq!(neutral.press, None);
            assert_eq!(neutral.notice.expect("new neutral registration").interact_rect, shifted.interact_rect);
            let down = frame(&model, 92.0, vec![tap(pos, true)]);
            assert_eq!(down.action, None);
            assert_eq!(down.press, Some((shifted.id, shifted.interact_rect)));
            assert_eq!(
                frame(&model, 92.0, vec![tap(pos, false)]).action,
                Some(ActivityAction::OpenNotification { id: 42, index: 0 }),
            );
            assert_eq!(frame(&model, 92.0, vec![]).action, None, "no replay");

            let down = frame(&model, 92.0, vec![tap(pos, true)]);
            assert_eq!(down.action, None);
            assert_eq!(down.press, Some((shifted.id, shifted.interact_rect)));
            model.items.swap(0, 1);
            for (index, item) in model.items.iter_mut().enumerate() {
                item.index = index;
            }
            let replaced_up = frame(&model, 92.0, vec![tap(pos, false)]);
            assert_eq!(replaced_up.action, None);
            assert_eq!(replaced_up.press, None);
            let neutral = frame(&model, 92.0, vec![]);
            assert_eq!(neutral.action, None);
            let replacement = neutral.notice.expect("actual replacement target");
            assert_eq!(replacement.id, notice_id(77, 0));
            assert_ne!(replacement.id, shifted.id);
            assert_eq!(replacement.interact_rect, shifted.interact_rect);
            assert!(replacement.interact_rect.contains(pos));
            assert_eq!(neutral.thumbnail, Some(shifted_thumb));
            let down = frame(&model, 92.0, vec![tap(pos, true)]);
            assert_eq!(down.action, None);
            assert_eq!(down.press, Some((replacement.id, replacement.interact_rect)));
            assert_eq!(
                frame(&model, 92.0, vec![tap(pos, false)]).action,
                Some(ActivityAction::OpenNotification { id: 77, index: 0 }),
            );
            let neutral = frame(&model, 92.0, vec![]);
            assert_eq!(neutral.action, None, "no replay of replacement");

            // Exercise the independently real Settings target too. The
            // 150% narrow toolbar row used to bypass the notice witness.
            let before = neutral.settings.expect("visible settings action");
            assert_eq!(before.id, settings_id);
            assert!(before.interact_rect.is_positive() && before.interact_rect.contains_rect(before.rect));
            let point = before.interact_rect.center();
            assert_eq!(frame(&model, 92.0, vec![Event::PointerMoved(point)]).action, None);
            let down = frame(&model, 92.0, vec![tap(point, true)]);
            assert_eq!(down.action, None);
            assert_eq!(down.press, Some((before.id, before.interact_rect)));
            let held = frame(&model, 104.0, vec![]);
            assert_eq!(held.action, None);
            assert_eq!(held.press, None);
            let after = held.settings.expect("actual moved settings action");
            assert_eq!(after.id, before.id);
            assert_ne!(after.interact_rect, before.interact_rect);
            assert_eq!(after.interact_rect, before.interact_rect.translate(moved_by));
            assert!(before.interact_rect.contains(point) && after.interact_rect.contains(point));
            assert_eq!(frame(&model, 104.0, vec![tap(point, false)]).action, None);
            let neutral = frame(&model, 104.0, vec![]);
            assert_eq!(neutral.action, None);
            assert_eq!(neutral.press, None);
            assert_eq!(neutral.settings.expect("new neutral settings registration").interact_rect, after.interact_rect);
            let down = frame(&model, 104.0, vec![tap(point, true)]);
            assert_eq!(down.action, None);
            assert_eq!(down.press, Some((after.id, after.interact_rect)));
            assert_eq!(frame(&model, 104.0, vec![tap(point, false)]).action,
                Some(ActivityAction::ToggleNotificationPreferences));
            assert_eq!(frame(&model, 104.0, vec![]).action, None, "no settings replay");
        }
    }


    #[test]
    fn w50_notice_retirement_clears_the_actual_notice_domain_only() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let rect = Rect::from_min_size(pos2(72.0, 120.0), vec2(356.0, 80.0));
        let mut focus = Focus::default();
        let mut model = w27_live_notice_fixture();
        let notice = notice_id(42, 0);
        let friend = Id::unique("w50-other-activity-domain");
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            observe_notice_roster(ui, &mut focus, true, &model,
                &order_notice_rows(&model.items, notice_local_day), false);
            let notice_key = activity_press_key(ui, ActivityPressDomain::Notice);
            let friend_key = activity_press_key(ui, ActivityPressDomain::Friend);
            let frame = ui.ctx().cumulative_frame_nr();
            ui.ctx().data_mut(|d| {
                d.insert_temp(notice_key, NoticePress { id: notice, rect, frame, touch: None });
                d.insert_temp(friend_key, NoticePress { id: friend, rect, frame, touch: None });
            });
            // A real roster refresh revokes the saved receipt even when
            // the notice's identity and geometry do not change.
            model.refresh += 1;
            observe_notice_roster(ui, &mut focus, true, &model,
                &order_notice_rows(&model.items, notice_local_day), false);
            assert!(ui.ctx().data(|d| d.get_temp::<NoticePress>(notice_key)).is_none());
            assert_eq!(ui.ctx().data(|d| d.get_temp::<NoticePress>(friend_key)).unwrap().id, friend);
            let retired = focus.item(ui, notice, rect, screen, Place::Page);
            assert!(!retired.activated && retired.response.is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w48_notice_reorder_restores_logical_row_without_replaying_controller_edge() {
        let mut model = w27_live_notice_fixture();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(650.0, 640.0));
        let span = Rangef::new(72.0, 628.0);
        let mut focus = Focus::default();
        focus.current = Some(notice_id(42, 0));
        let mut frame = |focus: &mut Focus, model: &NotificationsModel, press, time| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
                if result.is_none() {
                    focus.begin(ui, None, press);
                    result = Some(draw_notifications(ui, focus, pane, span, 80.0, 1.0, true, Place::Page,
                        model, false, |_, _, _, _| {}).1);
                }
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert_eq!(frame(&mut focus, &model, false, 1.0), None);
        model.items.swap(0, 1);
        for (index, item) in model.items.iter_mut().enumerate() { item.index = index; }
        assert_eq!(frame(&mut focus, &model, true, 1.1), None);
        assert_eq!(focus.current, Some(notice_id(42, 1)));
        assert_eq!(frame(&mut focus, &model, true, 1.2),
            Some(ActivityAction::OpenNotification { id: 42, index: 1 }));

        model.items.retain(|n| n.id != 42);
        assert_eq!(frame(&mut focus, &model, true, 1.3), None);
        assert_eq!(focus.current, Some(qa_id("notification-preferences")));
        let duplicate = [42u64, 42, 77];
        assert!(matching_notice(true, &duplicate, 42, 0, |n| *n).is_none());
        assert_eq!(matching_notice(true, &duplicate, 77, 2, |n| *n), Some(&77));
    }

    #[test]
    fn w52_read_notice_removal_refocuses_a_survivor_without_replaying_input() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(650.0, 640.0));
        let span = Rangef::new(72.0, 628.0);
        let mut model = w27_live_notice_fixture();
        let mut focus = Focus::default();
        focus.current = Some(notice_id(42, 0));
        model.items[0].time = 1_767_225_602;
        model.items[0].read = true;
        model.items[1].time = 1_767_225_601;
        model.items[1].read = false;
        model.items[0].preview_text = "same synthetic title".into();
        model.items[1].preview_text = "same synthetic title".into();

        let mut frame = |focus: &mut Focus, model: &NotificationsModel, press, events, time| {
            let mut observed = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() },
                |ui| {
                    if observed.is_some() { return; }
                    focus.begin(ui, None, press);
                    let mut old_picture = None;
                    let action = draw_notifications(ui, focus, pane, span, 80.0, 1.0, true, Place::Page,
                        model, false, |_, id, _, rect| {
                            if id == 42 { old_picture = Some(rect.center()); }
                        }).1;
                    let key = activity_press_key(ui, ActivityPressDomain::Notice);
                    let receipt = ui.ctx().data(|d| d.get_temp::<NoticePress>(key)).map(|p| (p.id, p.touch));
                    observed = Some((action, old_picture, receipt));
                },
            );
            textures.finish(&mut output);
            observed.unwrap()
        };
        let (none, old_pos, initial_contact) = frame(&mut focus, &model, false, vec![], 1.0);
        assert!(initial_contact.is_none());
        assert_eq!(none, None);
        let pos = old_pos.expect("the original read card is really drawn");
        let touch = |pressed| vec![
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
                phase: if pressed { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
        ];
        assert_eq!(frame(&mut focus, &model, false, vec![Event::PointerMoved(pos)], 1.1).0, None);
        let (action, _, held) = frame(&mut focus, &model, false, touch(true), 1.2);
        assert_eq!(action, None);
        assert_eq!(held, Some((notice_id(42, 0), Some((TouchDeviceId(1), TouchId(1))))));

        let mut newcomer = model.items[0].clone();
        newcomer.id = 99;
        newcomer.read = false;
        newcomer.is_chat = false;
        model.items[0] = newcomer; // different source occupies the very same display slot
        model.refresh += 1;
        let (action, _, retired) = frame(&mut focus, &model, true, touch(false), 1.3);
        assert_eq!(action, None);
        assert!(retired.is_none());
        assert_eq!(focus.current, Some(notice_id(77, 1)));
        assert_eq!(frame(&mut focus, &model, true, vec![], 1.4).0,
            Some(ActivityAction::OpenNotification { id: 77, index: 1 }));

        // An ID and timestamp alone are not enough if its source class changed.
        model.items[1].is_chat = true;
        model.refresh += 1;
        assert_eq!(frame(&mut focus, &model, true, vec![], 1.5).0, None);
        assert_eq!(focus.current, Some(qa_id("notification-preferences")));
    }

    #[test]
    fn m29yz_qam_duplicate_service_invite_alias_keeps_one_current_open() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(950.0, 1030.0));
        let pane = Rect::from_min_max(pos2(50.0, 40.0), pos2(650.0, 1010.0));
        let span = Rangef::new(72.0, 628.0);
        let mut model = w27_live_notice_fixture();
        let event = Id::unique("one authenticated fixture invite");
        let other = Id::unique("same second, different authenticated destination");
        let uncertain = crate::bigpicture::screens::chat_invites::QamInviteNotice::Uncertain.identity();
        let time = 1_767_225_602;
        for n in &mut model.items {
            n.time = time;
            n.is_chat = true;
            n.invite_identity = Some(event);
        }
        model.invite_alias_slots.extend([0, 1]);
        let copy = |id, index, invite_identity| NotificationRowItem {
            id, index, time, invite_identity, is_chat: true,
            read: false, age_label: String::new(), preview_text: "same title".into(),
        };
        model.items.extend([copy(88, 2, Some(other)), copy(94, 3, uncertain),
            copy(0, 4, Some(event)), copy(95, 5, Some(event)), copy(96, 6, None)]);
        model.invite_alias_slots.extend([2, 3, 4]); // typed receiver must still prove a usable slot
        let slots = selectable_notice_slots(&model.items);
        let ordered = order_display_notice_rows(&model, &slots, |_| None);
        assert_eq!(ordered.iter().map(|(_, item)| item.id).collect::<Vec<_>>(), [42, 88, 94, 0, 95, 96]);
        assert_eq!(model.items[1].id, 77, "alias is still independently addressable in the inbox");
        let unread = model.unread;

        let mut focus = Focus::default();
        focus.current = Some(notice_id(42, 0));
        let mut frame = |focus: &mut Focus, model: &NotificationsModel, press, events, t| {
            let mut captured = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(t), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, press);
                let mut pictures = Vec::new();
                let (_, action) = draw_notifications(ui, focus, pane, span, 80.0, 1.42,
                    true, Place::Page, model, false, |_, id, slot, r| {
                        pictures.push((id, slot, r.center()));
                    });
                let key = activity_press_key(ui, ActivityPressDomain::Notice);
                let contact = ui.ctx().data(|d| d.get_temp::<NoticePress>(key));
                captured = Some((action, pictures, contact));
            });
            textures.finish(&mut out);
            captured.unwrap()
        };

        let (action, pictures, _) = frame(&mut focus, &model, false, vec![], 1.0);
        assert_eq!(action, None);
        assert!(!focus.exists(notice_id(77, 1)));
        let pos = pictures.into_iter().find(|(id, _, _)| *id == 42).unwrap().2;
        let touch = |pressed| vec![
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
            Event::Touch { device_id: TouchDeviceId(3), id: TouchId(9), pos, force: None,
                phase: if pressed { TouchPhase::Start } else { TouchPhase::End } },
        ];
        frame(&mut focus, &model, false, vec![Event::PointerMoved(pos)], 1.1);
        let (action, _, contact) = frame(&mut focus, &model, false, touch(true), 1.2);
        assert_eq!(action, None);
        assert!(contact.is_some());

        // Make the other service ID the representative of the very same event.
        model.items.swap(0, 1);
        model.items[0].index = 0;
        model.items[1].index = 1;
        model.refresh += 1;
        let (action, _, contact) = frame(&mut focus, &model, true, touch(false), 1.3);
        assert_eq!(action, None, "the old press and A cannot open the new row");
        assert!(contact.is_none());
        assert_eq!(focus.current, Some(notice_id(77, 0)));
        assert_eq!(frame(&mut focus, &model, true, vec![], 1.4).0,
            Some(ActivityAction::OpenNotification { id: 77, index: 0 }));
        assert_eq!(model.unread, unread);
        assert_eq!(model.items[1].id, 42);
    }

    #[test]
    fn m56k_notice_alias_survivor_keeps_focus_when_old_id_becomes_globally_ambiguous() {
        let event = Id::unique("synthetic invite event");
        let other = Id::unique("different synthetic invite");
        let make = |id, time, read| model::Notification { id, time, read, ..Default::default() };
        let mut inbox = model::Notifications::default();
        let roster = |inbox: &model::Notifications, refresh, epoch| {
            let window = NoticeWindow::new(Some(inbox));
            let mut model = fixture();
            model.owner_epoch = Some((123, epoch));
            model.refresh = refresh;
            model.unread = inbox.unread;
            model.can_mark_all = window.complete_unread();
            model.pending_gifts = 0;
            model.pending_friends = 0;
            model.confirmations = 0;
            model.items = window.rows().map(|(index, n)| NotificationRowItem {
                id: n.id, index, time: n.time, read: n.read, is_chat: n.id != 88 && n.id < 100,
                invite_identity: match n.id { 42|77 => Some(event), 99 => Some(other), _ => None },
                preview_text: "identical synthetic label".into(), age_label: String::new(),
            }).collect();
            model.invite_alias_slots = model.items.iter().filter(|n| n.invite_identity.is_some())
                .map(|n| n.index).collect();
            let mut representatives = HashSet::new();
            let presented: Vec<_> = model.items.iter().filter_map(|item| {
                let row = PresentedNotice::new(&model, item, None, window.selectable.contains(&item.index));
                (!row.alias_identity.is_some_and(|id| !representatives.insert(id))).then_some(row)
            }).collect();
            NoticeRoster::from_window(&model, &presented)
        };
        let visible = |roster, retired_frame| VisibleNoticeRoster {
            roster, preferences_open: false, retired_frame,
        };
        let empty = visible(roster(&inbox, 1, 1), None);
        inbox.items.extend([make(42, 2000, false), make(77, 2000, false), make(88, 1999, true)]);
        // More than one window of service rows; duplicate added later is offscreen.
        inbox.items.extend((0..MAX_NOTIFICATIONS).map(|i| make(1000 + i as u64, 1500 - i as u64, true)));
        inbox.unread = 2;
        let first = roster(&inbox, 2, 1);
        assert_eq!(notice_roster_transition(Some(&empty), &first, false, 10), (true, true));
        assert_eq!(first.unique_row(42).unwrap().alias_identity, Some(event));
        assert!(first.unique_row(77).is_none(), "only the first proved alias is presented");
        let focused = notice_id(42, 0);
        assert!(matching_visible_notice(true, &inbox.items, 42, 0).is_some());
        let previous = visible(first, None);

        // Insert an unrelated event, mark the previously selected one read,
        // then receive its duplicate below the paint cap. A visible-but-
        // ambiguous old ID must not consume the legal alias representative.
        inbox.items[0].read = true;
        inbox.items.insert(0, make(99, 2001, false));
        inbox.items.push(make(42, 1, true));
        let window = NoticeWindow::new(Some(&inbox));
        assert!(window.source_ids.contains(&42));
        assert!(window.rows().all(|(index, _)| index != inbox.items.len()-1));
        assert!(window.matching_picture(true, 42, 1).is_none());
        assert!(matching_visible_notice(true, &inbox.items, 42, 0).is_none());
        assert!(matching_visible_notice(true, &inbox.items, 42, 1).is_none());
        assert!(matching_visible_notice(true, &inbox.items, 77, 2).is_some());
        assert!(!window.complete_unread());
        let changed = roster(&inbox, 3, 1);
        assert_eq!(changed.unique_row(77).unwrap().alias_identity, Some(event));
        assert_eq!(changed.unique_row(99).unwrap().alias_identity, Some(other));
        assert!(changed.unique_row(42).is_none());
        assert_eq!(notice_roster_transition(Some(&previous), &changed, false, 11), (true, true));
        let moved = changed.resolve_focus_with_source(&previous.roster, focused,
            |id| window.source_ids.contains(&id));
        assert_eq!(moved, Some(notice_id(77, 2)), "only the surviving routed alias inherits logical focus");
        let replay = visible(changed.clone(), Some(11));
        assert_eq!(notice_roster_transition(Some(&replay), &changed, false, 11), (true, false));
        assert_eq!(notice_roster_transition(Some(&replay), &changed, false, 12), (false, false));

        // Read-only refresh still retires contact but does not reposition
        // this exact surviving row or donate focus to unrelated new arrivals.
        inbox.items[2].read = true;
        inbox.unread -= 1;
        let next = roster(&inbox, 4, 1);
        assert_eq!(notice_roster_transition(Some(&replay), &next, false, 12), (true, false));
        assert_eq!(next.resolve_focus(&changed, moved.unwrap()), moved);
        let other_owner = roster(&inbox, 4, 2);
        assert_eq!(other_owner.resolve_focus(&next, moved.unwrap()), Some(qa_id("notification-preferences")));
    }

    #[test]
    fn w53_m43c_notice_insertion_read_and_tail_removal_keep_exact_focus() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(650.0, 640.0));
        let span = Rangef::new(72.0, 628.0);
        let mut focus = Focus::default();
        focus.current = Some(notice_id(77, 1));
        let notice = |id, read| model::Notification {
            id, read, time: 1_767_225_602, ..Default::default()
        };
        let mut inbox = model::Notifications {
            items: vec![notice(42, true), notice(77, false)], unread: 1, ..Default::default()
        };
        let mut frame = |focus: &mut Focus, inbox: &model::Notifications,
                         pane, start_y, refresh, confirm, events, time| {
            let window = NoticeWindow::new(Some(inbox));
            let mut model = w27_live_notice_fixture();
            model.items = window.rows().map(|(index, n)| NotificationRowItem {
                id: n.id, index, time: n.time, read: n.read, invite_identity: None, is_chat: false,
                preview_text: "same synthetic notice title".into(), age_label: String::new(),
            }).collect();
            model.unread = inbox.unread;
            model.refresh = refresh;
            let mut observed = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, confirm);
                let mut positions = Vec::new();
                let action = draw_notifications_in_window(
                    ui, focus, pane, span, start_y, 1.42, true, Place::Page,
                    &model, &window, false, |_, id, _, rect| positions.push((id, rect.center())),
                ).1;
                let key = activity_press_key(ui, ActivityPressDomain::Notice);
                observed = Some((action, positions, ui.ctx().data(|d| d.get_temp::<NoticePress>(key))));
            });
            textures.finish(&mut out);
            observed.unwrap()
        };

        let (_, positions, _) = frame(&mut focus, &inbox, pane, 80.0, 1, false, vec![], 1.0);
        let pos = positions.iter().find(|(id, _)| *id == 77).unwrap().1;
        let (old_row, _) = focus.focused().unwrap();
        let pane = Rect::from_min_max(pane.min, pos2(pane.right(), old_row.bottom() + 14.0));
        let touch = |pressed| vec![
            Event::PointerButton { pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE },
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(9), pos, force: None,
                phase: if pressed { TouchPhase::Start } else { TouchPhase::End } },
        ];
        frame(&mut focus, &inbox, pane, 80.0, 1, false, vec![Event::PointerMoved(pos)], 1.1);
        let (action, _, held) = frame(&mut focus, &inbox, pane, 80.0, 1, false, touch(true), 1.2);
        assert_eq!(action, None);
        assert_eq!(held.map(|p| p.id), Some(notice_id(77, 1)));
        inbox.items[1].read = true;
        inbox.items.insert(0, notice(99, false)); // same second; original service positions shift
        let (action, positions, held) = frame(&mut focus, &inbox, pane, 80.0, 2, true, touch(false), 1.3);
        assert_eq!(action, None);
        assert!(held.is_none());
        assert_eq!(positions.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [99, 42], "the moved card starts clipped");
        assert_eq!(positions[1].1, pos, "adjacent row took the old physical hit location");
        assert_eq!(focus.current, Some(notice_id(77, 2)));
        let mut scroll = crate::bigpicture::focus::Scroller::default();
        scroll.follow_drawer(&focus, pane, false);
        assert!(scroll.target > 0.0, "reveal follows the moved logical card");
        let settled_y = 80.0 - scroll.target;
        let (fresh, pictures, _) = frame(&mut focus, &inbox, pane, settled_y, 2, true, vec![], 1.4);
        assert!(pictures.iter().any(|(id, _)| *id == 77), "the revealed card has an actual painted hit");
        assert_eq!(fresh, Some(ActivityAction::OpenNotification { id: 77, index: 2 }));

        inbox.items.pop();
        assert_eq!(frame(&mut focus, &inbox, pane, settled_y, 3, true, vec![], 1.5).0, None);
        assert_eq!(focus.current, Some(notice_id(42, 1)), "truly removed read tail restores its old neighbour");
        assert_eq!(frame(&mut focus, &inbox, pane, 80.0, 3, true, vec![], 1.6).0,
            Some(ActivityAction::OpenNotification { id: 42, index: 1 }));
    }


    #[test]
    fn w53_m43p_notice_fresh_removal_uses_only_a_surviving_old_neighbor() {
        let stamp = |id, index, read| NoticeRowStamp {
            id, index, read, time: 10, day: None, is_chat: false,
            invite_identity: None, alias_identity: None, friend_request_route: None, selectable: true,
        };
        let before = NoticeRoster {
            items: vec![stamp(42, 0, false), stamp(77, 1, false), stamp(88, 2, true)],
            owner_epoch: Some((123, 1)), refresh: 7, unread: 2, can_mark_all: true,
            service_available: true, summary_counts: (0, 0, 0), privacy: false,
        };
        let selected = notice_id(42, 0);
        let mut after = before.clone();
        after.items = vec![stamp(99, 0, false), stamp(88, 1, true)];
        after.unread = 1;
        let fallback = Some(qa_id("notification-preferences"));
        assert_eq!(after.resolve_focus_with_source(&before, selected, |_| false), fallback,
            "same refresh does not prove removal of the unread selection");
        after.refresh += 1;
        assert_eq!(after.resolve_focus_with_source(&before, selected, |_| false), Some(notice_id(88, 1)),
            "both unread rows disappeared; only the previously visible 88 survives");
        assert_eq!(after.resolve_focus_with_source(&before, selected, |id| id == 42), fallback,
            "present in the complete source but outside the painted window is not removal");
        let mut unverified = before.clone();
        unverified.refresh = 0;
        assert_eq!(after.resolve_focus_with_source(&unverified, selected, |_| false), fallback);
        let mut other_owner = after.clone();
        other_owner.owner_epoch = Some((123, 2));
        assert_eq!(other_owner.resolve_focus_with_source(&before, selected, |_| false), fallback);
        after.items.push(stamp(88, 2, true));
        assert_eq!(after.resolve_focus_with_source(&before, selected, |_| false), fallback,
            "ambiguous surviving IDs and newly arrived rows cannot inherit focus");
    }

    #[test]
    fn w53_m43p_notice_content_refresh_and_bulk_clear_retire_the_old_contact() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(450.0, 640.0));
        let span = Rangef::new(72.0, 428.0);
        let notice = |id, read, title: &str| model::Notification {
            id, read, time: 1_767_225_602, text: Some(title.to_owned()), ..Default::default()
        };
        let mut inbox = model::Notifications {
            items: vec![notice(42, false, "Old title"), notice(77, false, "Also cleared"),
                notice(88, true, "Verified neighbor")],
            unread: 2, ..Default::default()
        };
        let mut focus = Focus::default();
        let old = notice_id(42, 0);
        focus.current = Some(old);
        let mut time = 1.0;
        let mut frame = |focus: &mut Focus, inbox: &model::Notifications, refresh, shown, confirm, events| {
            time += 0.1;
            let window = NoticeWindow::new(Some(inbox));
            let mut model = w27_live_notice_fixture();
            model.items = window.rows().map(|(index, n)| NotificationRowItem {
                id: n.id, index, time: n.time, read: n.read, invite_identity: None, is_chat: false,
                preview_text: n.text.clone().unwrap_or_default(), age_label: String::new(),
            }).collect();
            model.unread = inbox.unread;
            model.refresh = refresh;
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                if shown {
                    focus.begin(ui, None, confirm);
                    let mut pictures = Vec::new();
                    let action = draw_notifications_in_window(
                        ui, focus, pane, span, 80.0, 1.5, true, Place::Page, &model, &window,
                        false, |_, id, _, rect| pictures.push((id, rect.center())),
                    ).1;
                    result = Some((action, pictures, existing_notice_press(ui).map(|p| p.0)));
                }
            });
            textures.finish(&mut output);
            result
        };
        let (_, pictures, _) = frame(&mut focus, &inbox, 7, true, false, vec![]).unwrap();
        let pos = pictures.iter().find(|(id, _)| *id == 42).unwrap().1;
        let touch = |pressed| vec![
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(8),
                phase: if pressed { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
        ];
        frame(&mut focus, &inbox, 7, true, false, vec![Event::PointerMoved(pos)]);
        let (action, _, held) = frame(&mut focus, &inbox, 7, true, false, touch(true)).unwrap();
        assert_eq!((action, held), (None, Some(old)));
        inbox.items[0].text = Some("New title, same ID and time".into());
        let (action, pictures, held) = frame(&mut focus, &inbox, 8, true, true, touch(false)).unwrap();
        assert_eq!((action, held), (None, None), "a changed server snapshot retires touch and A");
        assert!(pictures.contains(&(42, pos)), "same geometry is not proof of contact authority");
        assert_eq!(focus.current, Some(old), "content-only refresh need not discard logical focus");

        assert_eq!(frame(&mut focus, &inbox, 8, true, false, touch(true)).unwrap().2, Some(old));
        assert_eq!(frame(&mut focus, &inbox, 8, true, false, touch(false)).unwrap().0,
            Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        assert_eq!(frame(&mut focus, &inbox, 8, true, false, touch(true)).unwrap().2, Some(old));
        assert!(frame(&mut focus, &inbox, 8, false, false, vec![]).is_none(), "drawer not painted on Back");
        inbox.items.drain(..2);
        inbox.items.insert(0, notice(99, false, "Asynchronous arrival"));
        inbox.unread = 1;
        let (action, pictures, held) = frame(&mut focus, &inbox, 9, true, true, touch(false)).unwrap();
        assert_eq!((action, held), (None, None), "the recycled rectangle cannot accept old edges");
        assert!(pictures.contains(&(99, pos)), "new card occupies the old touch rectangle");
        assert_eq!(focus.current, Some(notice_id(88, 1)), "the surviving prior neighbor is reachable after clear");
        assert_eq!(frame(&mut focus, &inbox, 9, true, false, vec![]).unwrap().0, None);
        assert_eq!(frame(&mut focus, &inbox, 9, true, true, vec![]).unwrap().0,
            Some(ActivityAction::OpenNotification { id: 88, index: 1 }));
    }

    #[test]
    fn m53h_empty_same_day_long_timeline_back_and_first_read_removal_keep_tail_target() {
        use crate::bigpicture::focus::Dir;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let pane = Rect::from_min_max(pos2(780.0, 60.0), pos2(1170.0, 740.0));
        let span = Rangef::new(800.0, 1150.0);
        let settings = qa_id("notification-preferences");
        let mut focus = Focus::default();
        focus.current = Some(settings);
        let mut inbox = model::Notifications::default();
        let title = "Very long synthetic notification title with repeated words ".repeat(8);
        let mut time = 1.0;
        let mut frame = |focus: &mut Focus, inbox: &model::Notifications,
                         start_y, refresh, shown: bool, direction, confirm, events| {
            time += 0.1;
            let window = NoticeWindow::new(Some(inbox));
            let mut m = w27_live_notice_fixture();
            m.items = window.rows().map(|(index, n)| NotificationRowItem {
                id: n.id, index, time: n.time, read: n.read, is_chat: false,
                invite_identity: None, preview_text: n.text.clone().unwrap_or_default(),
                age_label: "synthetic age".into(),
            }).collect();
            m.unread = inbox.unread;
            m.refresh = refresh;
            m.can_mark_all = window.complete_unread();
            let mut observed = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                if !shown { return; } // B: host removes the notice drawer subtree.
                focus.begin(ui, direction, confirm);
                let mut pictures = Vec::new();
                let action = draw_notifications_in_window(ui, focus, pane, span, start_y, 1.5,
                    true, Place::Page, &m, &window, false,
                    |_, id, index, rect| pictures.push((id, index, rect))).1;
                observed = Some((action, pictures, focus.focused().map(|r| r.0),
                    existing_notice_press(ui).map(|p| p.0)));
            });
            let empty = output.shapes.iter().any(|entry| has_text(&entry.shape, "You're all caught up."));
            let long_title = observed.as_ref().and_then(|row| row.2).is_some_and(|row| output.shapes.iter().any(|entry| row.contains_rect(entry.clip_rect) && has_text(&entry.shape, &title)));
            textures.finish(&mut output);
            (observed, empty, long_title)
        };
        let mut start = pane.top();
        let (initial, empty, _) = frame(&mut focus, &inbox, start, 1, true, None, false, vec![]);
        assert!(empty && initial.unwrap().1.is_empty());
        for id in 1000..1032 {
            inbox.items.push(model::Notification {
                id, time: 1_767_225_602, text: Some(title.clone()), ..Default::default()
            });
        }
        inbox.unread = 32;
        let (arrived, empty, _) = frame(&mut focus, &inbox, start, 2, true, None, true, vec![]);
        assert!(!empty);
        assert_eq!(arrived.unwrap().0, None, "arrival consumes the previous empty-page edge");
        assert_eq!(focus.current, Some(settings));
        // Real directional navigation visits every distinct row despite
        // equal timestamps and identical long titles in one date group.
        for index in 0..32 {
            let (moved, _, _) = frame(&mut focus, &inbox, start, 2, true, Some(Dir::Down), false, vec![]);
            let moved = moved.unwrap();
            assert_eq!(moved.0, None);
            assert_eq!(focus.current, Some(notice_id(1000 + index as u64, index)));
            let rect = moved.2.unwrap();
            if !pane.contains_rect(rect) {
                start -= rect.center().y - pane.center().y;
                let (settled, _, _) = frame(&mut focus, &inbox, start, 2, true, None, false, vec![]);
                assert!(pane.contains_rect(settled.unwrap().2.unwrap()));
            }
        }
        let (tail, _, drawn_title) = frame(&mut focus, &inbox, start, 2, true, None, false, vec![]);
        let tail = tail.unwrap();
        assert!(drawn_title, "long title must be painted, not only registered");
        let pos = tail.2.unwrap().center();
        assert!(tail.1.iter().any(|(id, index, rect)| (*id, *index) == (1031, 31) && pane.contains_rect(*rect)));
        let touch = |pos, pressed| vec![
            Event::PointerButton { pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE },
            Event::Touch { device_id: TouchDeviceId(9), id: TouchId(4), pos, force: None,
                phase: if pressed { TouchPhase::Start } else { TouchPhase::End } },
        ];
        frame(&mut focus, &inbox, start, 2, true, None, false, vec![Event::PointerMoved(pos)]);
        let (down, _, _) = frame(&mut focus, &inbox, start, 2, true, None, false, touch(pos, true));
        assert_eq!(down.unwrap().3, Some(notice_id(1031, 31)));
        assert!(frame(&mut focus, &inbox, start, 2, false, None, false, vec![]).0.is_none());
        // While the drawer is closed, the first event is read/removed and
        // a different same-group event appears at its old end. No event
        // may inherit the old tail's physical contact or original slot.
        inbox.items[0].read = true;
        inbox.items.remove(0);
        inbox.items.push(model::Notification {
            id: 2000, time: 1_767_225_602, text: Some(title.clone()), ..Default::default()
        });
        assert!(matching_visible_notice(true, &inbox.items, 1031, 31).is_none());
        assert_eq!(matching_visible_notice(true, &inbox.items, 1031, 30).map(|n| n.id), Some(1031));
        let (reopened, _, _) = frame(&mut focus, &inbox, start, 3, true, None, true, touch(pos, false));
        let reopened = reopened.unwrap();
        assert_eq!((reopened.0, reopened.3), (None, None));
        assert_eq!(focus.current, Some(notice_id(1031, 30)));
        start -= reopened.2.unwrap().center().y - pane.center().y;
        let (settled, _, _) = frame(&mut focus, &inbox, start, 3, true, None, false, vec![]);
        let settled = settled.unwrap();
        let pos = settled.2.unwrap().center();
        assert!(settled.1.iter().any(|(id, index, rect)| (*id, *index) == (1031, 30) && pane.contains_rect(*rect)));
        // Fresh controller confirm and a separate pointer sequence both
        // emit only the verified ID and current original service slot.
        let (confirm, _, _) = frame(&mut focus, &inbox, start, 3, true, None, true, vec![]);
        assert_eq!(confirm.unwrap().0, Some(ActivityAction::OpenNotification { id: 1031, index: 30 }));
        frame(&mut focus, &inbox, start, 3, true, None, false, vec![Event::PointerMoved(pos)]);
        assert_eq!(frame(&mut focus, &inbox, start, 3, true, None, false, touch(pos, true)).0.unwrap().3,
            Some(notice_id(1031, 30)));
        assert_eq!(frame(&mut focus, &inbox, start, 3, true, None, false, touch(pos, false)).0.unwrap().0,
            Some(ActivityAction::OpenNotification { id: 1031, index: 30 }));
    }

    #[test]
    fn m46n_qam_last_unread_cancel_recovers_empty_and_requires_fresh_confirm() {
        use crate::bigpicture::focus::Dir;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(450.0, 640.0));
        let span = Rangef::new(72.0, 428.0);
        let notice = |id| model::Notification {
            id,
            time: 1_767_225_602,
            text: Some(format!("Offline notice {id}")),
            ..Default::default()
        };
        let mut inbox = model::Notifications {
            items: vec![notice(42)],
            unread: 1,
            ..Default::default()
        };
        let settings = qa_id("notification-preferences");
        let mut focus = Focus::default();
        focus.current = Some(notice_id(42, 0));
        let mut time = 1.0;
        let mut frame = |focus: &mut Focus,
                         inbox: Option<&model::Notifications>,
                         refresh,
                         direction,
                         confirm,
                         events| {
            time += 0.1;
            let window = NoticeWindow::new(inbox);
            let mut model = w27_live_notice_fixture();
            model.items = window
                .rows()
                .map(|(index, notice)| NotificationRowItem {
                    id: notice.id,
                    index,
                    time: notice.time,
                    read: notice.read,
                    invite_identity: None,
                    is_chat: false,
                    preview_text: notice.text.clone().unwrap_or_default(),
                    age_label: String::new(),
                })
                .collect();
            model.refresh = refresh;
            model.service_available = inbox.is_some();
            model.unread = inbox.map_or(0, |inbox| inbox.unread);
            let mut result = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, direction, confirm);
                    let mut pictures = Vec::new();
                    let (_, action) = draw_notifications_in_window(
                        ui,
                        focus,
                        pane,
                        span,
                        80.0,
                        1.5,
                        true,
                        Place::Page,
                        &model,
                        &window,
                        false,
                        |_, id, _, rect| pictures.push((id, rect.center())),
                    );
                    result = Some((
                        action,
                        pictures,
                        existing_notice_press(ui).map(|press| press.0),
                    ));
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            let contains = |label| {
                output
                    .shapes
                    .iter()
                    .any(|entry| has_text(&entry.shape, label))
            };
            (
                result.unwrap(),
                contains("0 unread"),
                contains("You're all caught up."),
                contains("Notifications unavailable"),
            )
        };

        let ((_, pictures, _), _, _, _) = frame(&mut focus, Some(&inbox), 1, None, false, vec![]);
        let pos = pictures.iter().find(|(id, _)| *id == 42).unwrap().1;
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(8),
            phase,
            pos,
            force: None,
        };
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(
            &mut focus,
            Some(&inbox),
            1,
            None,
            false,
            vec![Event::PointerMoved(pos)],
        );
        let (down, _, _, _) = frame(
            &mut focus,
            Some(&inbox),
            1,
            None,
            false,
            vec![touch(TouchPhase::Start), button(true)],
        );
        assert_eq!((down.0, down.2), (None, Some(notice_id(42, 0))));

        inbox.items.clear();
        inbox.unread = 0;
        let ((action, pictures, held), zero, empty, unavailable) = frame(
            &mut focus,
            Some(&inbox),
            2,
            None,
            true,
            vec![touch(TouchPhase::Cancel), button(false), Event::PointerGone],
        );
        assert_eq!(
            (action, held),
            (None, None),
            "neither canceled touch nor simultaneous A may act"
        );
        assert!(pictures.is_empty() && zero && empty && !unavailable);
        assert_eq!(
            focus.current,
            Some(settings),
            "last removal keeps a reachable fallback"
        );

        let ((action, _, _), zero, empty, unavailable) =
            frame(&mut focus, None, 2, None, false, vec![]);
        assert_eq!(action, None);
        assert!(
            !zero && !empty && unavailable,
            "disconnect must not claim a successful clear"
        );
        let ((action, _, _), zero, empty, unavailable) =
            frame(&mut focus, Some(&inbox), 3, None, false, vec![]);
        assert_eq!(action, None);
        assert!(zero && empty && !unavailable && focus.current == Some(settings));

        inbox.items.push(notice(99));
        inbox.unread = 1;
        let ((action, pictures, held), _, _, _) =
            frame(&mut focus, Some(&inbox), 4, None, false, vec![]);
        assert_eq!((action, held), (None, None));
        assert!(pictures.iter().any(|(id, _)| *id == 99));
        assert_eq!(focus.current, Some(settings));
        let ((action, _, _), _, _, _) =
            frame(&mut focus, Some(&inbox), 4, Some(Dir::Down), false, vec![]);
        assert_eq!(action, None);
        assert_eq!(focus.current, Some(notice_id(99, 0)));
        let ((action, _, _), _, _, _) = frame(&mut focus, Some(&inbox), 4, None, true, vec![]);
        assert_eq!(
            action,
            Some(ActivityAction::OpenNotification { id: 99, index: 0 })
        );
    }

    #[test]
    fn w53_m43c_notice_window_cap_is_not_a_source_removal() {
        let mut inbox = model::Notifications {
            items: (1..=MAX_NOTIFICATIONS as u64).map(|id| model::Notification {
                id, time: 1_767_225_602, read: true, ..Default::default()
            }).collect(), ..Default::default()
        };
        let roster = |window: &NoticeWindow<'_>| {
            let mut model = w27_live_notice_fixture();
            model.items = window.rows().map(|(index, n)| NotificationRowItem {
                id: n.id, index, time: n.time, read: n.read, invite_identity: None, is_chat: false,
                preview_text: String::new(), age_label: String::new(),
            }).collect();
            let presented: Vec<_> = model.items.iter().map(|item|
                PresentedNotice::new(&model, item, Some(1), window.selectable.contains(&item.index))).collect();
            NoticeRoster::from_window(&model, &presented)
        };
        let old = roster(&NoticeWindow::new(Some(&inbox)));
        let tail = MAX_NOTIFICATIONS as u64;
        let current = notice_id(tail, MAX_NOTIFICATIONS - 1);
        inbox.items.insert(0, model::Notification {
            id: tail + 1, time: 1_767_225_602, read: true, ..Default::default()
        });
        let capped = NoticeWindow::new(Some(&inbox));
        assert!(capped.source_ids.contains(&tail));
        assert!(capped.rows().all(|(_, n)| n.id != tail));
        assert_eq!(roster(&capped).resolve_focus_with_source(&old, current, |id| capped.source_ids.contains(&id)),
            Some(qa_id("notification-preferences")), "a clipped tail cannot donate its focus to a neighbour");

        inbox.items.pop();
        let removed = NoticeWindow::new(Some(&inbox));
        assert_eq!(roster(&removed).resolve_focus_with_source(&old, current, |id| removed.source_ids.contains(&id)),
            Some(notice_id(tail - 1, MAX_NOTIFICATIONS - 1)), "actual removal may restore the verified old neighbour");
    }

    #[test]
    fn w52_read_notice_removal_does_not_borrow_unverified_neighbors() {
        let mut model = w27_live_notice_fixture();
        model.items[0].read = true;
        model.items[0].time = 20;
        model.items[1].time = 10;
        let roster = |model: &NotificationsModel|
            NoticeRoster::from_model(model, &order_notice_rows(&model.items, |_| None));
        let previous = roster(&model);
        let current = notice_id(42, 0);
        model.items.remove(0);
        model.items[0].index = 0;
        assert_eq!(roster(&model).resolve_focus(&previous, current), Some(notice_id(77, 0)));

        let settings = Some(qa_id("notification-preferences"));
        let mut other_owner = model.clone();
        other_owner.owner_epoch = Some((2, 1));
        assert_eq!(roster(&other_owner).resolve_focus(&previous, current), settings);
        let mut duplicate = model.items[0].clone();
        duplicate.index = 1;
        model.items.push(duplicate);
        assert_eq!(roster(&model).resolve_focus(&previous, current), settings);
        model.items.pop();
        model.items[0].id = 99;
        assert_eq!(roster(&model).resolve_focus(&previous, current), settings);
        model.items[0].id = 77;
        model.items[0].time = 0;
        assert_eq!(roster(&model).resolve_focus(&previous, current), settings);
    }


    #[test]
    fn m48r_expired_invite_stays_painted_but_cannot_reenter_focus_or_open() {
        use crate::bigpicture::screens::chat_invites::QamInviteNotice;
        use egui::{Event, Modifiers, PointerButton};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(40.0, 40.0), pos2(650.0, 640.0));
        let span = Rangef::new(68.0, 622.0);
        let title = "Same synthetic notice title";
        let mut focus = Focus::default();
        let retired = notice_id(42, 1);
        let next = notice_id(99, 2);
        focus.current = Some(retired);
        let notice = |id, time| model::Notification { id, time, ..Default::default() };
        let mut inbox = model::Notifications {
            items: vec![notice(77, 1_767_225_603), notice(42, 1_767_225_602), notice(99, 1_767_225_601)],
            unread: 3,
            ..Default::default()
        };
        let mut t = 0.0;
        let mut frame = |focus: &mut Focus, inbox: &model::Notifications, refresh,
                         expired, confirm, events| {
            t += 0.1;
            let window = NoticeWindow::new(Some(inbox));
            let mut projected = w27_live_notice_fixture();
            projected.pending_friends = 0;
            projected.pending_gifts = 0;
            projected.confirmations = 0;
            projected.hide_chat_previews = false;
            projected.unread = inbox.unread;
            projected.refresh = refresh;
            projected.items = window.rows().map(|(index, n)| NotificationRowItem {
                id: n.id, index, time: n.time, read: n.read, is_chat: n.id == 42,
                invite_identity: if n.id != 42 { None } else if expired {
                    QamInviteNotice::Uncertain.identity()
                } else { Some(Id::unique("m48r-fresh-invite")) },
                preview_text: title.into(), age_label: "synthetic".into(),
            }).collect();
            let mut seen = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(t), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, confirm);
                let (_, action) = draw_notifications_in_window(
                    ui, focus, pane, span, 50.0, 1.0, true, Place::Page,
                    &projected, &window, false, |_, _, _, _| {},
                );
                seen = Some((action, focus.exists(retired), focus.current, focus.focused()));
            });
            let same_titles = out.shapes.iter().filter(|shape| has_text(&shape.shape, title)).count();
            textures.finish(&mut out);
            (seen.unwrap(), same_titles)
        };

        let ((_, registered, _, target), titles) = frame(&mut focus, &inbox, 1, false, false, vec![]);
        assert!(registered);
        assert_eq!(titles, 3);
        let pos = target.unwrap().0.center();
        let mouse = |pressed| Event::PointerButton { pos, pressed, button: PointerButton::Primary,
            modifiers: Modifiers::NONE };
        frame(&mut focus, &inbox, 1, false, false, vec![Event::PointerMoved(pos)]);
        frame(&mut focus, &inbox, 1, false, false, vec![mouse(true)]);
        inbox.items[0].read = true;
        inbox.unread = 2;
        let ((action, registered, current, _), titles) =
            frame(&mut focus, &inbox, 2, true, true, vec![mouse(false)]);
        assert_eq!(action, None, "old release/Confirm must not reach a different notice");
        assert!(!registered, "an expired invite has no current focus or click target");
        assert_eq!(current, Some(next), "a surviving old neighbor owns focus despite the shared title");
        assert_eq!(titles, 3, "the exact service row still paints alongside its neighbors");

        frame(&mut focus, &inbox, 2, true, false, vec![Event::PointerMoved(pos)]);
        frame(&mut focus, &inbox, 2, true, false, vec![mouse(true)]);
        let ((action, registered, _, _), _) = frame(&mut focus, &inbox, 2, true, false, vec![mouse(false)]);
        assert_eq!(action, None, "even a fresh click of the painted expired row is display-only");
        assert!(!registered);
        focus.current = Some(next);
        assert_eq!(frame(&mut focus, &inbox, 2, true, true, vec![]).0.0,
            Some(ActivityAction::OpenNotification { id: 99, index: 2 }));
    }

    #[test]
    fn m25l_retired_invite_focus_uses_surviving_real_timeline_neighbors() {
        let unavailable = crate::bigpicture::screens::chat_invites::QamInviteNotice::Uncertain.identity();
        let mut model = w27_live_notice_fixture();
        let ordinary = |id, index, time| NotificationRowItem {
            id, index, time, is_chat: true, invite_identity: None,
            preview_text: String::new(), age_label: String::new(), read: true,
        };
        let mut invite = ordinary(42, 1, 20);
        invite.read = false;
        invite.invite_identity = Some(Id::unique("fixture-received-invite"));
        let mut hidden = ordinary(88, 2, 15);
        hidden.invite_identity = unavailable;
        model.items = vec![ordinary(77, 0, 30), invite.clone(), hidden, ordinary(99, 3, 10)];
        let roster = |model: &NotificationsModel|
            NoticeRoster::from_model(model, &order_notice_rows(&model.items, |_| None));
        let prior = roster(&model);
        let current = notice_id(42, 1);

        model.items[1].read = true;
        assert_eq!(roster(&model).resolve_focus(&prior, current), Some(current));
        model.items[1].invite_identity = unavailable;
        assert_eq!(roster(&model).resolve_focus(&prior, current), Some(notice_id(77, 0)));

        model.items.remove(0);
        for (slot, row) in model.items.iter_mut().enumerate() { row.index = slot; }
        model.items.push(ordinary(111, 3, 21));
        assert_eq!(roster(&model).resolve_focus(&prior, current), Some(notice_id(99, 2)));

        model.items[0].invite_identity = Some(Id::unique("fixture-same-sender-replacement"));
        assert_eq!(roster(&model).resolve_focus(&prior, current), Some(notice_id(99, 2)));
        model.items.remove(0);
        for (slot, row) in model.items.iter_mut().enumerate() { row.index = slot; }
        assert_eq!(roster(&model).resolve_focus(&prior, current), Some(notice_id(99, 1)));

        model.items[1].id = 111; // Same ID as a late arrival: not a unique neighbor.
        let settings = Some(qa_id("notification-preferences"));
        assert_eq!(roster(&model).resolve_focus(&prior, current), settings);

        model.items[1] = ordinary(99, 1, 10);
        model.owner_epoch = Some((2, 1));
        assert_eq!(roster(&model).resolve_focus(&prior, current), settings);
        model.owner_epoch = prior.owner_epoch;
        model.service_available = false;
        assert_eq!(roster(&model).resolve_focus(&prior, current), settings);
    }

    #[test]
    fn w48_mark_all_pointer_release_cannot_include_late_arrival() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(650.0, 640.0));
        let span = Rangef::new(72.0, 628.0);
        let mut model = w27_live_notice_fixture();
        let mut focus = Focus::default();
        let start = 80.0;
        let pos = pos2(140.0, start + paint::row_height(30.0, 1.0) + 15.0);
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let mut frame = |model: &NotificationsModel, events| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                if result.is_none() {
                    focus.begin(ui, None, false);
                    result = Some(draw_notifications(ui, &mut focus, pane, span, start, 1.0, true, Place::Page,
                        model, true, |_, _, _, _| {}).1);
                }
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert_eq!(frame(&model, vec![Event::PointerMoved(pos)]), None);
        assert_eq!(frame(&model, vec![button(true)]), None);
        let mut late = model.items[0].clone();
        late.id = 99;
        late.index = model.items.len();
        model.items.push(late);
        model.unread += 1;
        assert_eq!(frame(&model, vec![]), None); // the inbox actually changed while held
        assert_eq!(frame(&model, vec![button(false)]), None);
        assert_eq!(frame(&model, vec![button(true)]), None);
        assert_eq!(frame(&model, vec![button(false)]), Some(ActivityAction::MarkAllRead));
        // Same rows/counts, newer server refresh: a stale down still grants
        // no permission for potentially changed events beyond this viewport.
        assert_eq!(frame(&model, vec![button(true)]), None);
        model.refresh += 1;
        assert_eq!(frame(&model, vec![]), None);
        assert_eq!(frame(&model, vec![button(false)]), None);
    }

    #[test]
    fn w48_notice_dates_use_real_days_and_slots_and_scope_not_relative_age() {
        let mut model = w27_live_notice_fixture();
        // 2026-01-01 UTC midnight is a deterministic synthetic day boundary.
        let midnight = 1_767_225_600u64;
        model.items[0].time = midnight - 1;
        model.items[0].age_label = "same synthetic age".into();
        model.items[1].time = midnight + 1;
        model.items[1].age_label = model.items[0].age_label.clone();
        let mut unknown = model.items[0].clone();
        unknown.id = 99;
        unknown.index = 2;
        unknown.time = 0;
        model.items.push(unknown);
        let day = |time: u64| (time != 0).then_some(time / 86400 * 86400);
        let ordered = order_notice_rows(&model.items, day);
        assert_eq!(ordered.iter().map(|(day, n)| (*day, n.id, n.index)).collect::<Vec<_>>(),
            [(Some(midnight), 77, 1), (Some(midnight - 86400), 42, 0), (None, 99, 2)]);
        assert_eq!(matching_notice(true, &model.items, 77, 1, |n| n.id).map(|n| n.time), Some(midnight + 1));
        let old = NoticeRoster::from_model(&model, &ordered);
        // Same ID and slot now refer to a later event; its former card must
        // not become an implied acknowledgement of the new event.
        model.items[0].time = midnight + 2;
        let fresh = NoticeRoster::from_model(&model, &order_notice_rows(&model.items, day));
        assert_eq!(fresh.resolve_focus(&old, notice_id(42, 0)), Some(qa_id("notification-preferences")));
        assert_eq!(fresh.resolve_focus(&old, notice_id(77, 1)), Some(notice_id(77, 1)));
        model.owner_epoch = Some((2, 1));
        let other = NoticeRoster::from_model(&model, &order_notice_rows(&model.items, day));
        assert_eq!(other.resolve_focus(&fresh, notice_id(77, 1)), Some(qa_id("notification-preferences")));
        for accepted in [false, true] {
            for mark in [false, true] {
                for same_refresh in [false, true] {
                    assert_eq!(read_after_open(accepted, mark, same_refresh), accepted && mark && same_refresh);
                }
            }
        }
    }

    #[test]
    fn w48_low_viewport_can_settle_one_complete_compact_notice() {
        let model = w27_live_notice_fixture();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(100.0, 200.0), pos2(680.0, 260.0));
        let span = Rangef::new(115.0, 650.0);
        let scale = 1.5;
        let mut focus = Focus::default();
        focus.current = Some(notice_id(42, 0));
        let mut frame = |start, pressed, time| {
            let mut result = None;
            let mut pictures = 0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
                if result.is_none() {
                    focus.begin(ui, None, pressed);
                    result = Some(draw_notifications(ui, &mut focus, pane, span, start, scale, true, Place::Page,
                        &model, false, |_, id, index, rect| {
                            assert_eq!((id, index), (42, 0));
                            assert!(pane.contains_rect(rect));
                            pictures += 1;
                        }).1);
                }
            });
            textures.finish(&mut out);
            (result.unwrap(), pictures)
        };
        let aligned = pane.top() - paint::row_height(30.0, scale);
        assert_eq!(frame(aligned - 4.0, false, 1.0), (None, 0));
        assert_eq!(frame(aligned, false, 1.1), (None, 1));
        assert_eq!(frame(aligned, true, 1.2),
            (Some(ActivityAction::OpenNotification { id: 42, index: 0 }), 1));
    }

    #[test]
    fn w194_gap12_friends_live_id_and_avatar_pitch_survive_reference_layout() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let style = super::super::Gap12::for_surface(full, full, 1.0, 1.495, true).unwrap();
        let pane = Rect::from_min_max(pos2(1350.0, 76.0), pos2(1920.0, 1006.0));
        let model = FriendsModel { owner_epoch: (1, 1), compact: false, friends: [MOCK_FRIEND, MOCK_FRIEND + 1].into_iter()
            .map(|steam_id| FriendRowItem { steam_id, display_name: "Long synthetic name".repeat(6),
                status_text: "Online".into(), status_color: SpPalette::BLUE_8, unread: 3 }).collect() };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut avatars = Vec::new();
        let mut action = None;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            focus.current = Some(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)));
            focus.begin(ui, None, true);
            (_, action) = draw_friends(ui, &mut focus, pane, style.span(pane), 219.0, 1.495, true,
                Place::Page, &model, Some(style), |_, id, rect| avatars.push((id, rect)));
        });
        textures.finish(&mut output);
        assert_eq!(action, Some(ActivityAction::OpenChat(MOCK_FRIEND + 1)));
        assert_eq!(avatars.len(), 2);
        assert_eq!(avatars[0].0, MOCK_FRIEND);
        assert!((avatars[0].1.left() - 1384.0).abs() < 0.01);
        assert!((avatars[0].1.top() - 285.0).abs() < 1.0);
        assert!((avatars[0].1.width() - 59.0).abs() < 0.01);
        assert!((avatars[1].1.top() - avatars[0].1.top() - 83.0).abs() < 0.01);
    }

    #[test]
    fn w23_friends_compact_geometry_uses_true_presence_and_keeps_real_actions() {
        let s = 1.495;
        let start = 224.51;
        let span = Rangef::new(1380.4, 1889.6);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let playing = Color32::from_rgb(120, 188, 75);
        let away = Color32::from_rgb(28, 163, 248);
        let names = ["First real fixture", "Second real fixture"];
        let states = ["In game", "Away"];
        let model = FriendsModel { owner_epoch: (1, 1), compact: false, friends: [playing, away].into_iter().enumerate().map(|(i, status_color)| FriendRowItem {
                steam_id: MOCK_FRIEND + i as u64,
                display_name: names[i].into(),
                status_text: states[i].into(),
                status_color,
                unread: if i == 0 { 3 } else { 0 },
            }).collect(),
        };
        let mut focus = Focus::default();
        let mut avatars = Vec::new();
        let mut bars = Vec::new();
        let mut action = None;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            avatars.clear();
            focus.current = Some(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)));
            focus.begin(ui, None, true);
            (_, action) = draw_friends(ui, &mut focus, screen, span, start, s, true,
                Place::Page, &model, None, |_, id, rect| avatars.push((id, rect)));
        });
        textures.finish(&mut out);
        assert_eq!(action, Some(ActivityAction::OpenChat(MOCK_FRIEND + 1)));
        assert_eq!(avatars.len(), 2);
        assert_eq!(avatars[0].0, MOCK_FRIEND);
        assert_eq!(avatars[1].0, MOCK_FRIEND + 1);
        assert!((avatars[0].1.width() - 39.0 * s).abs() < 0.01);
        assert!((avatars[0].1.height() - 39.0 * s).abs() < 0.01);
        assert!((avatars[1].1.top() - avatars[0].1.top() - 56.0 * s).abs() < 0.01);
        assert!((avatars[0].1.left() - span.min - 2.0 * s).abs() < 0.01);
        assert!(avatars[0].1.top() < 294.0);
        for entry in &out.shapes {
            if let Shape::Rect(r) = &entry.shape
                && [playing, away].contains(&r.fill)
            {
                bars.push((r.fill, r.rect));
            }
        }
        assert_eq!(bars.len(), 2);
        for (i, (color, bar)) in bars.iter().enumerate() {
            assert_eq!(*color, model.friends[i].status_color);
            assert!((bar.height() - avatars[i].1.height()).abs() < 0.01);
            assert!((bar.left() - avatars[i].1.right() - 3.0 * s).abs() < 0.01);
        }
        for label in ["3", names[0], names[1], states[0], states[1], t!("Friends")] {
            assert!(out.shapes.iter().any(|item| has_text(&item.shape, label)), "missing {label}");
        }
    }

    #[test]
    fn w49_friend_density_keeps_exact_focus_and_requires_a_whole_fresh_card() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(880.0, 660.0));
        let span = Rangef::new(40.0, 240.0);
        let id = MOCK_FRIEND + 1;
        let target = Id::unique(("bp-qa-friend", id));
        let friends: Vec<_> = [MOCK_FRIEND, id].into_iter().map(|steam_id| FriendRowItem {
            steam_id, display_name: "A very long synthetic label".repeat(5),
            status_text: "Online".into(), status_color: SpPalette::BLUE_8, unread: 3,
        }).collect();
        let new_fixture = |compact| FriendsModel { owner_epoch: (1, 1), compact, friends: friends.clone() };
        for s in [1.0, 1.25, 1.5] {
            for (compact, css) in [(false, 56.0), (true, 46.0)] {
                let model = new_fixture(compact);
                let pitch = paint::row_height(css, s);
                let page_button = paint::row_height(36.0, s);
                let mut focus = Focus::default();
                focus.current = Some(target);
                let full = Rect::from_min_max(pos2(40.0, 80.0), pos2(240.0, 80.0 + pitch + 2.0));
                let slice = Rect::from_min_max(full.min, pos2(full.right() - 1.0, full.bottom()));
                let mut frame = |clip: Rect, start: f32, press: bool, expected_pitch: f32, action: Option<ActivityAction>| {
                    let mut avatars = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, press);
                        let (_, result) = draw_friends(ui, &mut focus, clip, span, start, s,
                            true, Place::Page, &model, None, |_, friend, avatar| avatars.push((friend, avatar)));
                        assert_eq!(result, action);
                        assert_eq!(focus.current, Some(target));
                        let (actual, _) = focus.focused().expect("logical row registered");
                        assert!((actual.height() - expected_pitch).abs() < 0.02);
                    });
                    textures.finish(&mut out);
                    avatars
                };
                let start = full.top() - page_button - pitch + 1.0;
                assert!(frame(slice, start, true, pitch, None).is_empty());
                assert!(frame(full, start - 2.0, true, pitch, None).is_empty());
                let avatar = frame(full, start, false, pitch, None);
                assert_eq!(avatar.len(), 1);
                assert_eq!(avatar[0].0, id);
                let avatar_width = (if compact { 32.0 * s } else { 39.0 * s }).min(span.span() * 0.28);
                assert!((avatar[0].1.width() - avatar_width).abs() < 0.02);
                assert_eq!(frame(full, start, true, pitch, Some(ActivityAction::OpenChat(id))).len(), 1);
                let short = Rect::from_min_max(full.min, pos2(full.right(), full.top() + 44.0));
                let pitch_fit = super::super::rail::adaptive_activity_height(pitch, 44.0);
                let avatars = frame(short, short.top() - page_button - pitch_fit, true, pitch_fit,
                    Some(ActivityAction::OpenChat(id)));
                assert_eq!(avatars.len(), 1);
                assert_eq!(avatars[0].0, id);
                assert!(short.contains_rect(avatars[0].1));
            }
        }
    }

    #[test]
    fn m4_activity_friends_open_only_the_selected_existing_fixture() {
        let model = FriendsModel { owner_epoch: (1, 1), compact: false, friends: vec![FriendRowItem {
                steam_id: MOCK_FRIEND,
                display_name: "Offline fixture".into(),
                status_text: "In game".into(),
                status_color: SpPalette::FRIEND_IN_GAME,
                unread: 2,
            }],
        };
        let avatars = std::cell::Cell::new(0);
        let draw = |ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, active| {
            draw_friends(
                ui,
                focus,
                clip,
                span,
                0.0,
                1.0,
                active,
                Place::Page,
                &model, None,
                |_, steam_id, rect| {
                    assert_eq!(steam_id, MOCK_FRIEND);
                    assert!(rect.is_positive());
                    avatars.set(avatars.get() + 1);
                },
            )
        };
        let row = Id::unique(("bp-qa-friend", MOCK_FRIEND));
        assert_eq!(
            run(qa_id("friends-page"), true, draw).0,
            Some(ActivityAction::OpenFriendsPage)
        );
        assert_eq!(
            run(row, true, draw).0,
            Some(ActivityAction::OpenChat(MOCK_FRIEND))
        );
        assert_eq!(run(row, false, draw).0, None);
        assert_eq!(
            run(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)), true, draw).0,
            None
        );
        let (_, output) = run(row, true, draw);
        assert!(output.shapes.iter().any(|item| has_text(&item.shape, "2")));
        assert!(
            output
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, "In game"))
        );
        assert_eq!(avatars.get(), 5);
        assert_eq!(model.friends[0].unread, 2);
    }

    #[test]
    fn m27l_qam_notice_timeline_sorts_before_truncating_and_preserves_identity() {
        use egui::{Event, Modifiers, PointerButton};

        let midnight = 1_767_225_600u64; // 2026-01-01 00:00:00 UTC
        let day_utc = |time: u64| (time != 0).then_some(time / 86400 * 86400);

        // 1. Over-limit multi-page snapshot: a late-arriving unread item beyond
        //    MAX_NOTIFICATIONS must sort to the top instead of being dropped.
        let mut model = w52_long_notice_fixture(MAX_NOTIFICATIONS + 4);
        for (slot, item) in model.items.iter_mut().enumerate() {
            item.index = slot;
            item.time = midnight - 10 - slot as u64;
            item.read = true;
        }
        let late_slot = MAX_NOTIFICATIONS + 2;
        let late_id = 9_900_001;
        model.items[late_slot].id = late_id;
        model.items[late_slot].time = midnight + 5;
        model.items[late_slot].read = false;
        let oldest_id = model.items[MAX_NOTIFICATIONS + 3].id;

        let ordered = order_notice_rows(&model.items, day_utc);
        assert_eq!(ordered.len(), MAX_NOTIFICATIONS);
        assert_eq!((ordered[0].0, ordered[0].1.id, ordered[0].1.index), (Some(midnight), late_id, late_slot));
        assert!(ordered.iter().all(|(_, row)| row.id != oldest_id));
        let slots = selectable_notice_slots(&model.items);
        assert!(slots.contains(&late_slot));
        assert_eq!(
            matching_notice(true, &model.items, late_id, late_slot, |n| n.id).map(|n| n.id),
            Some(late_id),
        );

        // 2. Unknown timezone (all None, or partial None on the newest item):
        //    the newest unread row still stays first and is not displaced.
        let ordered_unknown_all = order_notice_rows(&model.items, |_| None);
        assert_eq!(ordered_unknown_all.len(), MAX_NOTIFICATIONS);
        assert_eq!((ordered_unknown_all[0].0, ordered_unknown_all[0].1.id, ordered_unknown_all[0].1.index),
            (None, late_id, late_slot));
        let ordered_partial_tz = order_notice_rows(&model.items, |t| (t < midnight).then_some(t / 86400 * 86400));
        assert_eq!(ordered_partial_tz.len(), MAX_NOTIFICATIONS);
        assert_eq!((ordered_partial_tz[0].0, ordered_partial_tz[0].1.id, ordered_partial_tz[0].1.index),
            (None, late_id, late_slot));

        // 3. Same-second cross-day reorder: focus stays on the same logical
        //    notification identity across day-group and slot changes, and a
        //    held confirm/pointer edge cannot activate or mark a newcomer read.
        let mut same_sec = w52_long_notice_fixture(3);
        same_sec.items[0].id = 501;
        same_sec.items[0].time = midnight;
        same_sec.items[0].read = false;
        same_sec.items[1].id = 502;
        same_sec.items[1].time = midnight;
        same_sec.items[1].read = false;
        same_sec.items[2].id = 503;
        same_sec.items[2].time = midnight - 1;
        same_sec.items[2].read = true;
        let day_prev = |time: u64| (time != 0).then_some(midnight - 86400);
        let roster_before = NoticeRoster::from_model(&same_sec, &order_notice_rows(&same_sec.items, day_prev));
        // Same-second newcomer arrives at index 0 while day boundary flips to `midnight`.
        let mut arrived = same_sec.items[0].clone();
        arrived.id = 500;
        arrived.time = midnight;
        arrived.read = false;
        same_sec.items.insert(0, arrived);
        for (slot, item) in same_sec.items.iter_mut().enumerate() { item.index = slot; }
        same_sec.refresh += 1;
        let roster_after = NoticeRoster::from_model(&same_sec, &order_notice_rows(&same_sec.items, day_utc));
        assert_eq!(roster_after.resolve_focus(&roster_before, notice_id(501, 0)), Some(notice_id(501, 1)));
        assert_eq!(roster_after.resolve_focus(&roster_before, notice_id(502, 1)), Some(notice_id(502, 2)));

        // End-to-end draw_notifications check: late unread arrival at slot >= MAX_NOTIFICATIONS
        // must retire an in-flight press/confirm, keep focus on the tracked row by identity,
        // and never mis-mark or open the newly arrived unread notification.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let pane = Rect::from_min_max(pos2(620.0, 80.0), pos2(1180.0, 740.0));
        let span = Rangef::new(642.0, 1158.0);
        let mut live = w52_long_notice_fixture(MAX_NOTIFICATIONS + 1);
        for (slot, item) in live.items.iter_mut().enumerate() {
            item.index = slot;
            item.time = midnight - 5 - slot as u64;
            item.read = false;
        }
        let tracked_id = live.items[0].id;
        let mut focus = Focus::default();
        focus.current = Some(notice_id(tracked_id, 0));
        let mut frame = |focus: &mut Focus, model: &NotificationsModel, pressed, events, time| {
            let mut result = None;
            let mut pictures = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), events, time: Some(time), ..Default::default() },
                |ui| {
                    if result.is_some() { return; }
                    focus.begin(ui, None, pressed);
                    let action = draw_notifications(ui, focus, pane, span, pane.top(), 1.0, true,
                        Place::Page, model, false, |_, id, index, rect| pictures.push((id, index, rect))).1;
                    result = Some((action, focus.focused().map(|(rect, _)| rect)));
                },
            );
            textures.finish(&mut out);
            let (action, focused_rect) = result.unwrap();
            (action, focused_rect, pictures)
        };
        let (act0, rect0, pics0) = frame(&mut focus, &live, false, vec![], 1.0);
        assert_eq!(act0, None);
        let tracked_pos = rect0.expect("tracked top row visible").center();
        assert!(pics0.iter().any(|(id, slot, _)| (*id, *slot) == (tracked_id, 0)));
        let click = |pressed| vec![Event::PointerButton {
            pos: tracked_pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        }];
        assert_eq!(frame(&mut focus, &live, false, vec![Event::PointerMoved(tracked_pos)], 1.1).0, None);
        assert_eq!(frame(&mut focus, &live, false, click(true), 1.2).0, None);

        // Late-arriving newest unread lands past MAX_NOTIFICATIONS at tail, sorting to top.
        let mut newcomer = live.items[0].clone();
        newcomer.id = 9_900_099;
        newcomer.index = live.items.len();
        newcomer.time = midnight + 60;
        newcomer.read = false;
        let newcomer_slot = newcomer.index;
        live.items.push(newcomer);
        live.unread += 1;
        live.refresh += 1;
        let (act_reorder, _, pics_reorder) = frame(&mut focus, &live, true, click(false), 1.3);
        assert_eq!(act_reorder, None, "reorder/arrival must retire press and never open or mark newcomer read");
        assert!(!read_after_open(act_reorder.is_some(), true, false));
        assert_eq!(focus.current, Some(notice_id(tracked_id, 0)), "focus stays on tracked identity");
        assert!(pics_reorder.iter().any(|(id, slot, _)| (*id, *slot) == (9_900_099, newcomer_slot)));

        // Deliberate focus and confirm on the promoted tail item opens its exact original slot.
        focus.current = Some(notice_id(9_900_099, newcomer_slot));
        assert_eq!(frame(&mut focus, &live, false, vec![], 1.4).0, None);
        assert_eq!(
            frame(&mut focus, &live, true, vec![], 1.5).0,
            Some(ActivityAction::OpenNotification { id: 9_900_099, index: newcomer_slot }),
        );

        // 4. Duplicate ID across the MAX_NOTIFICATIONS boundary disables both slots
        //    and prevents media painting, opening, or focus retention.
        live.items[10].id = 9_900_099;
        live.refresh += 1;
        assert!(matching_notice(true, &live.items, 9_900_099, newcomer_slot, |n| n.id).is_none());
        assert!(matching_notice(true, &live.items, 9_900_099, 10, |n| n.id).is_none());
        let dup_slots = selectable_notice_slots(&live.items);
        assert!(!dup_slots.contains(&newcomer_slot) && !dup_slots.contains(&10));
        let (act_dup, _, pics_dup) = frame(&mut focus, &live, true, vec![], 1.6);
        assert_eq!(act_dup, None);
        assert_eq!(focus.current, Some(qa_id("notification-preferences")));
        assert!(!pics_dup.iter().any(|(id, _, _)| *id == 9_900_099));
    }
}
