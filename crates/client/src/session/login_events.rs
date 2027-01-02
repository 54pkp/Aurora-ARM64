//! One login generation. A transport reconnect stays inside the same online() call.
//! There is no process-global counter or lookup by account id. Every worker clone
//! captures its own source generation, even for a later login to the same account.
use crate::{Event, Sink};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

type RoomHistoryKey = (model::GroupChatId, model::ChatRoomId, Option<(u32, u32)>);
type HistoryVisit = (model::GroupChatId, model::ChatRoomId, u64, u64);
type MessageOrder = (u64, u32);
type HistorySpan = (MessageOrder, MessageOrder);

#[derive(Default)]
struct CursorTurns {
    first: u64,
    latest: u64,
    delivered: u64,
    coverage: Vec<HistorySpan>,
}

#[derive(Default)]
struct HistoryTurns {
    owner_epoch: Option<(model::SteamId, u64)>,
    visit: Option<HistoryVisit>,
    cursors: HashMap<RoomHistoryKey, CursorTurns>,
}

impl HistoryTurns {
    fn issue(&mut self, scope: (model::SteamId, u64), key: RoomHistoryKey, order: u64) -> bool {
        if scope.0 == 0 || scope.1 == 0 || key.0 == 0 || key.1 == 0 || order == 0
            || self.owner_epoch.is_some_and(|old| old != scope)
        {
            return false;
        }
        self.owner_epoch = Some(scope);
        if !self.cursors.contains_key(&key) && self.cursors.len() >= 128 {
            if let Some(oldest) = self.cursors.iter().min_by_key(|(_, turns)| turns.latest).map(|(k, _)| *k) {
                self.cursors.remove(&oldest);
            }
        }
        let turns = self.cursors.entry(key).or_default();
        if order <= turns.latest {
            return false;
        }
        if turns.first == 0 {
            turns.first = order;
        }
        turns.latest = order;
        true
    }

    fn deliver(
        &mut self, scope: (model::SteamId, u64), key: RoomHistoryKey, order: u64,
        page: Option<HistorySpan>,
    ) -> bool {
        if self.owner_epoch != Some(scope) {
            return false;
        }
        let Some(turns) = self.cursors.get_mut(&key) else { return false };
        // A retired cursor slot can be reused; its old callbacks cannot
        // acquire the newly installed turn's lower sequence bound.
        if order < turns.first || order > turns.latest || order == turns.delivered {
            return false;
        }
        if order < turns.delivered
            && !page.is_some_and(|(first, last)| !turns.coverage.is_empty()
                && turns.coverage.iter().all(|&(lo, hi)| last < lo || hi < first))
        {
            return false;
        }
        turns.delivered = turns.delivered.max(order);
        if let Some((mut first, mut last)) = page {
            turns.coverage.retain(|&(lo, hi)| {
                if last < lo || hi < first { return true; }
                first = first.min(lo);
                last = last.max(hi);
                false
            });
            turns.coverage.push((first, last));
            turns.coverage.sort_unstable();
            if turns.coverage.len() > 8 {
                // Stop distinguishing gaps under unusually fragmented repeated
                // requests; fail closed for old metadata, not for new replies.
                let lo = turns.coverage[0].0;
                let hi = turns.coverage[turns.coverage.len() - 1].1;
                turns.coverage.clear();
                turns.coverage.push((lo, hi));
            }
        }
        true
    }
}

pub(super) struct LoginEvents {
    live: Arc<RwLock<bool>>,
    history: Arc<Mutex<HistoryTurns>>,
    legacy_comments: Arc<Mutex<crate::social::LegacyCommentOrder>>,
    pub(super) events: Sink,
    pub(super) chat: Sink,
}

impl LoginEvents {
    pub(super) fn new(output: &Sink) -> Self {
        let live = Arc::new(RwLock::new(true));
        let permission = live.clone();
        let enqueue = output.clone();
        let chat: Sink = Arc::new(move |event| {
            // The desktop Sink enqueues synchronously. Hold the read guard through
            // enqueue so a paused worker cannot cross the logout boundary after
            // checking the flag. Never hold the guard across I/O or an await.
            let Ok(open) = permission.read() else { return };
            if *open {
                enqueue(event);
            }
        });
        let scoped = chat.clone();
        let forward = output.clone();
        let events: Sink = Arc::new(move |event| {
            if account_event(&event) {
                scoped(event);
            } else {
                // Storage, unrelated errors and other work retain
                // their existing lifetime. Chat jobs also scope generic errors
                // by receiving the dedicated chat sink above.
                forward(event);
            }
        });
        Self { live, history: Default::default(), legacy_comments: Default::default(), events, chat }
    }

    /// Keep the legacy event shape. Hold the ordering guard through the
    /// exact transport's gated enqueue, never across request I/O.
    pub(super) fn legacy_comments(
        &self, subject: model::SteamId, order: u64, explicit: bool,
    ) -> Option<Sink> {
        {
            let mut seen = self.legacy_comments.lock().ok()?;
            if explicit {
                if !seen.start(subject, order) { return None; }
            } else {
                seen.admit_mutation(subject, order);
            }
        }
        let seen = self.legacy_comments.clone();
        let enqueue = self.chat.clone();
        Some(Arc::new(move |event| {
            let Event::Comments { steam_id, .. } = &event else { return };
            if *steam_id != subject { return; }
            let Ok(mut seen) = seen.lock() else { return };
            if seen.publish(subject, order, explicit) { enqueue(event); }
        }))
    }

    pub(super) fn download_completion_notice(
        &self,
        consumed: Arc<std::sync::atomic::AtomicBool>,
    ) -> crate::DownloadCompletionNotice {
        crate::DownloadCompletionNotice::new(consumed, Arc::downgrade(&self.live))
    }

    #[cfg(test)]
    fn group_history(
        &self, owner: model::SteamId, epoch: u64, group: model::GroupChatId,
        room: model::ChatRoomId, before: Option<(u32, u32)>, order: u64,
    ) -> Option<Sink> {
        let page = self.group_history_turn(owner, epoch, group, room, before, order, None)?;
        Some(Arc::new(move |event| {
            let Event::GroupHistory { group_id, chat_id, prepend, more, messages } = event else { return };
            if (group_id, chat_id, prepend) == (group, room, before.is_some()) {
                page(crate::GroupHistoryOutcome::Page { more, messages });
            }
        }))
    }

    pub(super) fn scoped_group_history(
        &self, owner: model::SteamId, epoch: u64, group: model::GroupChatId,
        room: model::ChatRoomId, before: Option<(u32, u32)>, order: u64, visit: HistoryVisit,
    ) -> Option<crate::chat_groups::HistorySink> {
        self.group_history_turn(owner, epoch, group, room, before, order, Some(visit))
    }

    fn group_history_turn(
        &self, owner: model::SteamId, epoch: u64, group: model::GroupChatId,
        room: model::ChatRoomId, before: Option<(u32, u32)>, order: u64, visit: Option<HistoryVisit>,
    ) -> Option<crate::chat_groups::HistorySink> {
        use crate::GroupHistoryOutcome as Outcome;
        let scope = (owner, epoch);
        let key = (group, room, before);
        let ticket = visit.map(|(_, _, membership, view)| crate::GroupHistoryReadTicket {
            owner, epoch, group, room, before, membership, visit: view, order,
        });
        {
            let mut turns = self.history.lock().ok()?;
            if turns.owner_epoch.is_some_and(|old| old != scope)
                || visit.is_some_and(|(g, r, member, view)| (g, r) != (group, room) || member == 0 || view == 0) {
                return None;
            }
            if turns.visit != visit {
                // Old intervals/frontiers belong to that visit too. Do not let
                // them suppress a valid disjoint/overlapping new-member page.
                turns.cursors.clear();
                turns.visit = visit;
            }
            // A live typed request already has a bounded RPC deadline. Keep
            // one request per exact cursor until it settles or the visit retires.
            if visit.is_some() && turns.cursors.get(&key).is_some_and(|t| t.latest > t.delivered) {
                return None;
            }
            if !turns.issue(scope, key, order) { return None; }
        }
        let history = self.history.clone();
        let sink = self.chat.clone();
        let consumed = std::sync::atomic::AtomicBool::new(false);
        let started = std::sync::atomic::AtomicBool::new(false);
        Some(Arc::new(move |outcome| {
            let Ok(mut turns) = history.lock() else { return };
            if turns.visit != visit || turns.owner_epoch != Some(scope) { return; }
            let latest = turns.cursors.get(&key).is_some_and(|t| t.latest == order);
            if matches!(&outcome, Outcome::Loading) {
                if let Some(ticket) = ticket && latest
                    && !consumed.load(std::sync::atomic::Ordering::Relaxed)
                    && !started.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    sink(Event::GroupHistoryReadback { ticket, outcome });
                }
                return;
            }
            let span = match &outcome {
                Outcome::Page { messages, .. } => {
                    if messages.iter().any(|m| (m.group_id, m.chat_id) != (group, room)) { return; }
                    messages.first().zip(messages.last())
                        .map(|(first, last)| ((first.time, first.ordinal), (last.time, last.ordinal)))
                }
                Outcome::Failed if latest => None,
                _ => return, // failure from a superseded request cannot retire a retry
            };
            if consumed.swap(true, std::sync::atomic::Ordering::Relaxed) { return; }
            // Preserve the original cursor overlap/disjoint-page gate.
            if turns.deliver(scope, key, order, span) {
                if let Some(ticket) = ticket {
                    sink(Event::GroupHistoryReadback { ticket, outcome });
                } else if let Outcome::Page { more, messages } = outcome {
                    sink(Event::GroupHistory { group_id: group, chat_id: room,
                        prepend: before.is_some(), more, messages });
                }
            }
        }))
    }

    /// Admit synchronously; the async provider gets one typed terminal callback.
    /// The existing login lane still gates both events at synchronous enqueue.
    pub(super) fn support_terminal(&self, read: crate::support::ReadRequest)
        -> impl FnOnce(crate::support::ReadResult) + Send + 'static
    {
        (self.events)(Event::SupportReadStarted { read: read.clone() });
        let sink = self.events.clone();
        move |result| {
            if read.live() && read.takes(&result) {
                sink(Event::SupportReadFinished { read, result });
            }
        }
    }

    /// The phase and exact actor ticket are checked before one terminal is
    /// forwarded. The dedicated LoginEvents lease owns synchronous enqueue,
    /// so replacing the lane cannot be raced by an old worker.
    pub(super) fn recent_players_terminal(&self, ticket: crate::RecentPlayersReadTicket) -> Sink {
        let sink = self.chat.clone();
        let consumed = std::sync::atomic::AtomicBool::new(false);
        Arc::new(move |event| {
            if !matches!(&event, Event::RecentPlayers { ticket: t, .. } if *t == ticket)
                || consumed.swap(true, std::sync::atomic::Ordering::AcqRel)
            {
                return;
            }
            sink(event);
        })
    }

    /// One terminal per original startup-movie read; replacing or dropping
    /// this LoginEvents revokes it before the next request reaches the UI.
    pub(super) fn startup_movie_terminal(&self, ticket: model::StartupMovieTicket) -> Sink {
        let sink = self.chat.clone();
        let consumed = std::sync::atomic::AtomicBool::new(false);
        Arc::new(move |event| {
            if !matches!(&event, Event::StartupMoviesFinished { ticket: t, .. } if *t == ticket)
                || consumed.swap(true, std::sync::atomic::Ordering::AcqRel)
            {
                return;
            }
            sink(event);
        })
    }

    // A submitted preference can queue behind a family refresh. Recheck
    // its original connection after acquiring the async gate. Only the
    // Tokio guard survives this check, never the synchronous read lock.
    pub(super) fn family_turn(
        &self, gate: Arc<tokio::sync::Mutex<()>>,
    ) -> impl std::future::Future<Output = Option<tokio::sync::OwnedMutexGuard<()>>> + use<> {
        let live = self.live.clone();
        async move {
            let guard = gate.lock_owned().await;
            let current = live.read().is_ok_and(|open| *open);
            current.then_some(guard)
        }
    }
}

impl Drop for LoginEvents {
    fn drop(&mut self) {
        // Returns, errors, or cancellation of online() all revoke the source
        // before the outer loop emits the terminal event or starts another login.
        *self
            .live
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = false;
    }
}

pub(super) fn same_login(owner: u64, reconnected: u64) -> bool {
    owner != 0 && owner == reconnected
}

fn account_event(event: &Event) -> bool {
    use Event::*;
    if matches!(event, WorkshopSyncStarted { .. } | WorkshopSyncScoped { .. }) { return true; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(event, SteamExitRequested { .. } | HeldDownloads { .. } | WorkshopSync { .. }
        | WorkshopSubscribed { .. } | WorkshopUnsubscribed { .. }) {
        return true;
    }
    matches!(
        event,
        LoggedIn { .. }
            | LoggedOut { .. }
            | LoginFailed(_)
            | Connecting
            | ConnectingScoped { .. }
            | LoginCancelled
            | ConnectionError { .. }
            | ConnectionErrorScoped { .. }
            | Link(_)
            | OfflinePlaytime(_)
        | OfflinePlayHistory { .. }
            | AccountInfo { .. }
            | Wallet { .. }
            | Apps(_)
            | Licenses { .. }
            | CurrentCatalogLicense(_)
            | Level(_)
            | Email { .. }
            | Wishlist(_)
            | WishlistStatus(_)
            | WishlistChanging { .. }
            | StoreError(_)
            | Cart(_)
            | CartStatus(_)
            | SteamCollections(_)
            | SteamCollectionRules { .. }
            | SteamCollectionsSaved { .. }
            | StoreRecsStarted(_)
            | StoreRecommendations { .. }
            | InputConfigInspected { .. }
            | ControllerLayouts { .. }
            | ControllerLayoutDownloaded { .. }
            | DiscoveryQueue(_)
            | DiscoveryQueueScoped { .. }
            | DiscoveryQueueFollowedScoped { .. }
            | DiscoverySkipped { .. }
            | FollowedApps(_)
            | AppFollowed { .. }
            | AppIgnored { .. }
            | FreeLicense { .. }
            | KeyActivated(_)
            | PointsBalance(_)
            | MyReview { .. }
            | ReviewSaved { .. }
            | Purchases { .. }
            | LicenseList(_)
            | AccountSecurity(_)
            | Family { .. }
            | FamilyRunningApps { .. }
            | FamilyAction(_)
            | PreferredCopyChanged { .. }
            | DlcPlanReceipt { .. }
            // Visibility, votes, feeds and mutation receipts belong to this viewer.
            | Hub(_)
            | Profile(_)
            | Comments { .. }
            | CommentPageStarted { .. } | CommentPageFinished { .. } | ProfileCommentsChanged { .. }
            | CommentPosted { .. }
            | Showcases { .. }
            | ProfilePage { .. }
            | Aliases { .. }
            | AliasesCleared(_)
            | ProfileUrlResolved { .. }
            | Badges { .. }
            | Reviews { .. }
            | CardSet { .. }
            | ProfileEdit(_)
            | StartupMoviesStarted { .. }
            | StartupMoviesFinished { .. }
            | ProfileSaved { .. }
            | SupportTickets(_)
            | SupportTicket { .. }
            | SupportReadStarted { .. }
            | SupportReadFinished { .. }
            | TradeOfferSent { .. }
            | ItemListed { .. }
            | ListingCancelled { .. }
            | BuyOrderCancelled { .. }
            | InventoryAccess { .. }
            | Inventory(_)
            | InventoryApps { .. }
            | MyListings(_)
            | MarketHistory(_)
            | MarketPrice { .. }
            | FeeRules(_)
            | PlayerGames { .. }
            | Achievements { .. }
            | AchievementProgress(_)
            | Download(_)
            | DownloadQueue(_)
            | DownloadFinished { .. }
            | Friends(_)
            | Personas(_)
            | RecentPlayersStarted { .. }
            | RecentPlayers { .. }
            | CoplayRecorded { .. }
            | Blocked { .. }
            | Message(_)
            | Typing { .. }
            | History { .. }
            | DirectHistoryStarted(_) | DirectHistoryPage { .. }
            | ChatAttachmentFailed(_)
            | ChatTextUnconfirmed
            | ChatGroups(_)
            | ChatGroupUpdated(_)
            | ChatGroupRemoved(_)
            | Groups { .. }
            | GroupHeaderUpdated(_)
            | GroupMembersUpdated { .. }
            | GroupJoined(_)
            | GroupHistory { .. } | GroupHistoryReadback { .. }
            | GroupMessage(_)
            | GroupMessageDeleted { .. }
            | GroupMessageReaction { .. }
            | GroupAck { .. }
            | GroupMemberChanged { .. }
            | GroupRoomsChanged { .. }
            | GroupInviteResolved { .. }
            | GroupInviteLinks { .. }
            | GroupBanList { .. }
            | GroupMemberSearch { .. }
            | Notifications(_)
            | NotificationAccess { .. }
            | NotificationsArrived(_)
            | NotificationPopupOffer { .. }
            | NotificationPopupRetired
            | AchievementUnlocks { .. }
            | GameAchievementsUnlocked { .. }
            | CloudPending(_)
            | CloudPendingPaired(_)
            | CloudPendingOwned { .. }
            | CloudSkipped { .. }
            | CloudSyncing { .. }
            | CloudExitUploadRetired { .. }
            | CloudReport { .. }
            | HeldCloudCheckReceipt { .. }
            | CloudQuotaReadStarted { .. }
            | CloudQuotaReadFinished { .. }
            | PropertiesQuotaResult { .. }
            | PropertiesQuotaTypedResult { .. }
    )
}

#[cfg(test)]
#[test]
fn m29yd_movie_terminal_replacement_is_independent_and_once() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |event| { tx.send(event).unwrap(); });
    let profile = LoginEvents::new(&output);
    let t = model::StartupMovieTicket { owner: 7, epoch: 11, generation: 1 };
    let t2 = model::StartupMovieTicket { generation: 2, ..t };
    let old = LoginEvents::new(&output);
    let old_terminal = old.startup_movie_terminal(t);
    drop(old);
    let fresh = LoginEvents::new(&output);
    let terminal = fresh.startup_movie_terminal(t2);
    let event = |ticket| Event::StartupMoviesFinished {
        ticket, result: Err(model::StartupMovieFailure::RequestFailed)
    };
    old_terminal(event(t));
    terminal(event(t)); // mismatched terminal does not consume the fresh ticket
    assert!(rx.try_recv().is_err());
    (profile.events)(Event::ProfileEdit(Err("synthetic web failure".into())));
    assert!(matches!(rx.try_recv(), Ok(Event::ProfileEdit(Err(_)))));
    terminal(event(t2));
    terminal(event(t2));
    assert!(matches!(rx.try_recv(),Ok(Event::StartupMoviesFinished { ticket,.. }) if ticket == t2));
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
#[test]
fn w52_retired_login_sink_cannot_restore_startup_failure_or_link() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |event| { tx.send(event).unwrap(); });
    let old = LoginEvents::new(&output).events.clone();
    let live = LoginEvents::new(&output);
    let events = || [
        Event::Connecting, Event::ConnectingScoped { attempt: 8 },
        Event::ConnectionError { account: "fixture".into(), message: "io: fixture".into(), offline_ready: false },
        Event::ConnectionErrorScoped { attempt: 8, account: "fixture".into(),
            message: "io: fixture".into(), offline_ready: false },
        Event::LoginFailed(crate::offline::OfflineUnavailable::NoCachedAccount.reason().into()),
        Event::Link(crate::Link::Online), Event::LoginCancelled,
    ];
    for event in events() { old(event); }
    assert!(rx.try_recv().is_err());
    for event in events() { (live.events)(event); }
    assert!(matches!(rx.try_recv(), Ok(Event::Connecting)));
    assert!(matches!(rx.try_recv(), Ok(Event::ConnectingScoped { attempt: 8 })));
    assert!(matches!(rx.try_recv(), Ok(Event::ConnectionError { offline_ready: false, .. })));
    assert!(matches!(rx.try_recv(), Ok(Event::ConnectionErrorScoped { attempt: 8, .. })));
    assert!(matches!(rx.try_recv(), Ok(Event::LoginFailed(_))));
    assert!(matches!(rx.try_recv(), Ok(Event::Link(crate::Link::Online))));
    assert!(matches!(rx.try_recv(), Ok(Event::LoginCancelled)));
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
#[test]
fn a_retired_activation_result_cannot_complete_a_new_dialog() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |event| { tx.send(event).unwrap(); });
    let old = LoginEvents::new(&output).events.clone();
    let live = LoginEvents::new(&output);
    old(Event::KeyActivated(Ok(Vec::new())));
    old(Event::KeyActivated(Err("old".into())));
    assert!(rx.try_recv().is_err());
    (live.events)(Event::KeyActivated(Ok(Vec::new())));
    assert!(matches!(rx.try_recv(), Ok(Event::KeyActivated(Ok(_)))));
}

#[cfg(all(test,not(all(target_os="linux",target_arch="aarch64"))))]
#[test]
fn w52_held_check_terminal_retires_with_original_login_sink() {
    let dir=std::path::PathBuf::from(if cfg!(windows){"X:/synthetic"}else{"/synthetic"});
    let source=crate::CloudReportSource {
        owner:7,login_epoch:9,app_id:42,dir:dir.clone(),
        #[cfg(unix)] directory:(1,2),
        #[cfg(not(unix))] directory:(dir,std::time::UNIX_EPOCH),
    };
    let scope=crate::LaunchScope {owner:7,login_epoch:9,app_id:42,turn:3,phase:crate::LaunchPhase::Cloud};
    let review=Arc::new(());
    let receipt=|| Event::HeldCloudCheckReceipt {source:source.clone(),scope,review:review.clone(),
        request:12,outcome:crate::HeldCloudCheckOutcome::NoConflict};
    let (tx,rx)=std::sync::mpsc::channel();
    let output:Sink=Arc::new(move |event|{tx.send(event).unwrap();});
    let old=LoginEvents::new(&output).events.clone();
    let live=LoginEvents::new(&output);
    old(receipt());
    assert!(rx.try_recv().is_err());
    (live.events)(receipt());
    assert!(matches!(rx.try_recv(),Ok(Event::HeldCloudCheckReceipt{request:12,..})));
}

#[cfg(test)]
#[test]
fn w52_properties_quota_typed_and_legacy_events_retire_with_the_same_login_sink() {
    use crate::cloud::{PropertiesQuotaOutcome, PropertiesQuotaTicket};
    let lease = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ticket = PropertiesQuotaTicket { owner: 7, epoch: 20, app: 10, lease: Arc::downgrade(&lease) };
    let legacy = || Event::PropertiesQuotaResult { ticket: ticket.clone(), result: None };
    let typed = || Event::PropertiesQuotaTypedResult {
        ticket: ticket.clone(), outcome: PropertiesQuotaOutcome::Empty,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |event| { tx.send(event).unwrap(); });
    let old = LoginEvents::new(&output).events.clone();
    let live = LoginEvents::new(&output);
    old(legacy());
    old(typed());
    assert!(rx.try_recv().is_err());
    (live.events)(legacy());
    (live.events)(typed());
    assert!(matches!(rx.try_recv(), Ok(Event::PropertiesQuotaResult { .. })));
    assert!(matches!(rx.try_recv(), Ok(Event::PropertiesQuotaTypedResult { .. })));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w40_room_history_cannot_reenter_an_evicted_cursor_slot() {
        let scope = (7, 11);
        let key = (8, 1, None);
        let mut turns = HistoryTurns::default();
        assert!(turns.issue(scope, key, 1));
        for room in 2..=129 {
            assert!(turns.issue(scope, (8, room, None), room));
        }
        assert_eq!(turns.cursors.len(), 128);
        assert!(turns.issue(scope, key, 130));
        assert!(!turns.deliver(scope, key, 1, None));
        assert!(turns.deliver(scope, key, 130, None));
    }

    #[test]
    fn w40_room_history_delivers_only_disjoint_older_replies_after_a_refresh() {
        let scope = (7, 11);
        let key = (8, 9, None);
        let mut turns = HistoryTurns::default();
        for order in 1..=5 {
            assert!(turns.issue(scope, key, order));
        }
        let span = |a, b| Some(((a, 1), (b, 1)));
        assert!(turns.deliver(scope, key, 5, span(30, 50)));
        assert!(!turns.deliver(scope, key, 4, span(20, 40)));
        assert!(turns.deliver(scope, key, 3, span(10, 25)));
        assert!(turns.deliver(scope, key, 2, span(26, 27)));
        assert!(!turns.deliver(scope, key, 1, None));
        assert!(!turns.deliver(scope, key, 3, span(10, 25)));
    }

    #[test]
    fn w52_old_page_sink_cannot_consume_a_same_id_new_visit() {
        let (output, rx) = recorder();
        let transport = LoginEvents::new(&output);
        let page = |more| crate::GroupHistoryOutcome::Page { more, messages: vec![] };
        let first = (8, 9, 2, 3);
        let second = (8, 9, 5, 7);
        let old = transport.scoped_group_history(11, 1, 8, 9, None, 4, first).unwrap();
        let valid = transport.scoped_group_history(11, 1, 8, 9, None, 8, second).unwrap();
        assert!(transport.scoped_group_history(12, 1, 8, 9, None, 9, first).is_none());
        assert!(transport.scoped_group_history(11, 1, 8, 10, None, 9, second).is_none());
        old(page(false));
        assert!(rx.try_recv().is_err());
        valid(page(true));
        assert!(matches!(rx.try_recv(), Ok(Event::GroupHistoryReadback {
            outcome: crate::GroupHistoryOutcome::Page { more: true, .. }, .. })));
    }

    #[test]
    fn m29l_group_history_failure_settles_one_cursor_and_allows_retry_only() {
        use crate::GroupHistoryOutcome as O;
        let (output, rx) = recorder();
        let transport = LoginEvents::new(&output);
        let visit = (8, 9, 2, 3);
        let first = transport.scoped_group_history(11, 1, 8, 9, None, 4, visit).unwrap();
        first(O::Loading);
        assert!(transport.scoped_group_history(11, 1, 8, 9, None, 5, visit).is_none());
        first(O::Failed);
        first(O::Page { more: false, messages: vec![] });
        let retry = transport.scoped_group_history(11, 1, 8, 9, None, 6, visit).unwrap();
        retry(O::Loading);
        first(O::Failed);
        retry(O::Page { more: true, messages: vec![] });
        let older = transport.scoped_group_history(11, 1, 8, 9, Some((40, 3)), 7, visit).unwrap();
        older(O::Loading);
        let next_visit = (8, 9, 4, 8);
        let current = transport.scoped_group_history(11, 1, 8, 9, None, 9, next_visit).unwrap();
        older(O::Failed);
        current(O::Loading);
        drop(transport);
        current(O::Failed);
        let seen: Vec<_> = rx.try_iter().map(|event| {
            let Event::GroupHistoryReadback { ticket, outcome } = event else { panic!("unscoped result") };
            let status = match outcome { O::Loading=>0, O::Failed=>1, O::Page { more: true,.. }=>2, _=>3 };
            (ticket.order, ticket.before, status)
        }).collect();
        assert_eq!(seen, vec![(4,None,0),(4,None,1),(6,None,0),(6,None,2),(7,Some((40,3)),0),(9,None,0)]);
    }

    #[test]
    fn w40_room_history_is_one_reply_per_live_room_cursor_turn() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |e| { tx.send(e).unwrap(); });
        let transport = LoginEvents::new(&output);
        let page = |chat_id, prepend, more| Event::GroupHistory {
            group_id: 8, chat_id, prepend, more, messages: vec![],
        };
        let never_lands = transport.group_history(7, 11, 8, 9, None, 1).unwrap();
        let recent = transport.group_history(7, 11, 8, 9, None, 2).unwrap();
        let older = transport.group_history(7, 11, 8, 9, Some((40, 3)), 3).unwrap();
        let other = transport.group_history(7, 11, 8, 10, None, 4).unwrap();
        let slow_first = transport.group_history(7, 11, 8, 11, None, 5).unwrap();
        let pending_retry = transport.group_history(7, 11, 8, 11, None, 6).unwrap();
        let retired = transport.group_history(7, 11, 8, 9, None, 7).unwrap();
        assert!(transport.group_history(8, 11, 8, 9, None, 8).is_none());
        assert!(transport.group_history(7, 12, 8, 9, None, 8).is_none());
        recent(page(10, false, true)); // mismatched envelope does not use the turn
        older(page(9, true, false));
        recent(page(9, false, true));
        never_lands(page(9, false, false));
        recent(page(9, false, false)); // duplicate
        other(page(10, false, true));
        slow_first(page(11, false, true));
        pending_retry(page(11, false, false));
        drop(transport);
        retired(page(9, false, false));
        let fresh = LoginEvents::new(&output);
        fresh.group_history(7, 12, 8, 9, None, 9).unwrap()(page(9, false, true));
        let seen: Vec<_> = rx.try_iter().filter_map(|e| match e {
            Event::GroupHistory { chat_id, prepend, more, .. } => Some((chat_id, prepend, more)),
            _ => None,
        }).collect();
        assert_eq!(seen, vec![
            (9, true, false), (9, false, true), (10, false, true),
            (11, false, true), (11, false, false), (9, false, true),
        ]);
    }
    use std::sync::mpsc;

    fn recorder() -> (Sink, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        (Arc::new(move |e| tx.send(e).unwrap()), rx)
    }

    #[test]
    fn market_history_retires_with_its_login() {
        let (out, rx) = recorder();
        let old = LoginEvents::new(&out).events.clone();
        let fresh = LoginEvents::new(&out);
        old(Event::MyListings(Ok(Default::default())));
        old(Event::MarketHistory(Ok(Default::default())));
        old(Event::MarketHistory(Err("stale".into())));
        assert!(rx.try_recv().is_err());
        (fresh.events)(Event::MarketHistory(Ok(Default::default())));
        assert!(matches!(rx.try_recv(), Ok(Event::MarketHistory(Ok(_)))));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn market_quote_epoch_drops_stale_errors_and_fees_even_if_currency_returns() {
        let (out, rx) = recorder();
        let old = LoginEvents::new(&out).events.clone();
        let fresh = LoginEvents::new(&out);
        let response = || Event::MarketPrice {
            app_id: 1, hash_name: "a".into(), full: true, result: Err("fixture".into()),
        };
        old(response());
        old(Event::FeeRules(Default::default()));
        assert!(rx.try_recv().is_err());
        (fresh.events)(response());
        assert!(matches!(rx.try_recv(), Ok(Event::MarketPrice { result: Err(_), .. })));
    }

    #[test]
    fn controller_layouts_retire_with_their_login_even_if_the_key_is_reused() {
        let (out, rx) = recorder();
        let old = LoginEvents::new(&out).events.clone();
        let current = LoginEvents::new(&out);
        let key = crate::LayoutRequest { account: 1, app_id: 7, request_id: 1 };
        old(Event::InputConfigInspected { key, report: Default::default() });
        old(Event::ControllerLayouts { key, result: Ok(Default::default()) });
        old(Event::ControllerLayoutDownloaded { key, result: Ok(crate::BindingChoice::Community(9)) });
        assert!(rx.try_recv().is_err());
        (current.events)(Event::ControllerLayoutDownloaded { key, result: Ok(crate::BindingChoice::Community(10)) });
        assert!(matches!(rx.try_recv(), Ok(Event::ControllerLayoutDownloaded {
            result: Ok(crate::BindingChoice::Community(10)), ..
        })));
    }

    #[test]
    fn account_switch_drops_old_library_even_after_the_new_library_is_visible() {
        let (out, rx) = recorder();
        let old = LoginEvents::new(&out).events.clone();
        let live = LoginEvents::new(&out);
        (live.events)(Event::Apps(vec![]));
        assert!(matches!(rx.try_recv(), Ok(Event::Apps(_))));
        old(Event::Apps(vec![]));
        old(Event::Wishlist(vec![(7, 0)]));
        old(Event::MyListings(Ok(Default::default())));
        assert!(rx.try_recv().is_err());
        (live.events)(Event::Wishlist(vec![(42, 0)]));
        assert!(matches!(rx.try_recv(), Ok(Event::Wishlist(list)) if list == [(42, 0)]));
    }

    #[test]
    fn w53_support_callbacks_retire_with_view_or_login_and_preserve_typed_start() {
        use crate::support::{ReadHandle, ReadResult, ReadTarget};
        let (out, rx) = recorder();
        let login = LoginEvents::new(&out);
        let view = ReadHandle::new(7, 1, ReadTarget::List).unwrap();
        let read = view.request().clone();
        let old = login.support_terminal(read.clone());
        assert!(matches!(rx.try_recv(), Ok(Event::SupportReadStarted { read: started }) if started.same(&read)));
        drop(view);
        old(ReadResult::List(Ok(Vec::new())));
        assert!(rx.try_recv().is_err());

        let view = ReadHandle::new(7, 1, ReadTarget::Ticket("same".into())).unwrap();
        let read = view.request().clone();
        let old_login = login.support_terminal(read.clone());
        assert!(matches!(rx.try_recv(), Ok(Event::SupportReadStarted { read: started }) if started.same(&read)));
        drop(login);
        old_login(ReadResult::Ticket(Ok(Vec::new())));
        assert!(rx.try_recv().is_err(), "live view does not grant retired login callback authority");

        let next = LoginEvents::new(&out);
        let view = ReadHandle::new(7, 2, ReadTarget::Ticket("same".into())).unwrap();
        let read = view.request().clone();
        let current = next.support_terminal(read.clone());
        assert!(matches!(rx.try_recv(), Ok(Event::SupportReadStarted { read: started }) if started.same(&read)));
        current(ReadResult::Ticket(Ok(Vec::new())));
        assert!(matches!(rx.try_recv(), Ok(Event::SupportReadFinished { read: finished, result: ReadResult::Ticket(Ok(ref rows)) }) if finished.same(&read) && rows.is_empty()));
    }

    #[test]
    fn retired_store_responses_cannot_repopulate_even_a_reopened_account() {
        let (out, rx) = recorder();
        let old = {
            let login = LoginEvents::new(&out);
            login.events.clone()
        };
        let next = LoginEvents::new(&out);
        for event in [
            Event::Apps(vec![]),
            Event::Wallet { balance: 1, currency: 1, pending: 0 },
            Event::Wishlist(vec![(17, 0)]),
            Event::WishlistStatus(crate::WishlistStatus::Ready(Arc::new(()))),
            Event::WishlistStatus(crate::WishlistStatus::Failed(Arc::new(()))),
            Event::WishlistStatus(crate::WishlistStatus::Unconfirmed(Arc::new(()))),
            Event::WishlistChanging { app_id: 17, add: true },
            Event::DiscoveryQueue(Ok(vec![17])),
            Event::DiscoveryQueueScoped {owner:7,launch_epoch:9,request:std::sync::Weak::new(),result:Ok(vec![17])},
            Event::DiscoveryQueueFollowedScoped {owner:7,launch_epoch:9,request:std::sync::Weak::new(),ids:vec![17]},
            Event::DiscoverySkipped { request: Arc::new(()), confirmed: true },
            Event::StoreError("old".into()),
            Event::Cart(vec![]),
            Event::CartStatus(crate::CartStatus::Ready(Arc::new(()))),
            Event::CartStatus(crate::CartStatus::Unconfirmed(Arc::new(()))),
            Event::PointsBalance(Ok(1)),
            Event::AccountSecurity(Err("old".into())),
        ] {
            old(event);
        }
        (next.events)(Event::Wishlist(vec![(42, 0)]));
        assert!(matches!(rx.try_recv(), Ok(Event::Wishlist(list)) if list == [(42, 0)]));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn m8_store_recommendation_admission_and_result_retire_with_the_login() {
        use crate::store_recs::{StoreRecsResult, StoreRecsTicket, STORE_RECS_ALL_FAILED};

        let (out, rx) = recorder();
        let generation = LoginEvents::new(&out);
        let old = generation.events.clone();
        // Deliberately reuse even the complete public ticket across the
        // synthetic login sources; the sink's own source lifetime must win.
        let ticket = StoreRecsTicket {
            owner: 7, launch_epoch: 9, language: "english".into(), attempt: 1,
        };
        let result = |failed| Event::StoreRecommendations {
            ticket: ticket.clone(),
            result: StoreRecsResult { data: model::StoreRecommendations::default(), failed },
        };
        old(Event::StoreRecsStarted(ticket.clone()));
        assert!(matches!(rx.try_recv(), Ok(Event::StoreRecsStarted(t)) if t == ticket));

        drop(generation);
        let current = LoginEvents::new(&out);
        old(Event::StoreRecsStarted(ticket.clone()));
        old(result(STORE_RECS_ALL_FAILED));
        assert!(rx.try_recv().is_err());
        (current.events)(Event::StoreRecsStarted(ticket.clone()));
        old(result(0));
        (current.events)(result(0));
        assert!(matches!(rx.try_recv(), Ok(Event::StoreRecsStarted(t)) if t == ticket));
        assert!(matches!(rx.try_recv(), Ok(Event::StoreRecommendations { ticket: t, result })
            if t == ticket && result.failed == 0));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn retired_history_and_notification_tasks_cannot_reach_the_next_login() {
        for owner in [11, 22] {
            let (out, rx) = recorder();
            let generation = LoginEvents::new(&out);
            let old = generation.events.clone();
            let chat = generation.chat.clone();
            drop(generation);
            out(Event::LoggedOut {
                reason: String::new(),
            });
            out(Event::LoggedIn {
                steam_id: owner,
                account: String::new(),
            });
            let current = LoginEvents::new(&out);
            old(Event::History {
                friend: 12,
                messages: vec![],
            });
            old(Event::GroupHistory {
                group_id: 2,
                chat_id: 3,
                prepend: false,
                more: false,
                messages: vec![],
            });
            old(Event::Notifications(Default::default()));
            old(Event::NotificationAccess { owner, ticket: std::sync::Weak::new() });
            old(Event::NotificationsArrived(vec![]));
            old(Event::CloudSkipped { app_id: 4 });
            old(Event::GroupAck {
                group_id: 2,
                chat_id: 3,
                timestamp: 5,
            });
            chat(Event::Error("old chat error".into()));
            (current.events)(Event::History {
                friend: 12,
                messages: vec![],
            });
            assert!(matches!(rx.try_recv(), Ok(Event::LoggedOut { .. })));
            assert!(
                matches!(rx.try_recv(), Ok(Event::LoggedIn { steam_id, .. }) if steam_id == owner)
            );
            assert!(matches!(
                rx.try_recv(),
                Ok(Event::History { friend: 12, .. })
            ));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn pending_saves_retire_even_when_the_same_account_signs_in_again() {
        let (out, rx) = recorder();
        let generation = LoginEvents::new(&out);
        let old = generation.events.clone();
        drop(generation);
        let current = LoginEvents::new(&out);
        old(Event::CloudPending(vec![7]));
        old(Event::CloudPendingOwned { owner: 1, apps: vec![7] });
        (current.events)(Event::CloudPendingOwned { owner: 1, apps: vec![8] });
        assert!(matches!(rx.try_recv(), Ok(Event::CloudPendingOwned { apps, .. }) if apps == [8]));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn offline_playtime_is_scoped_to_the_login_not_the_account_number() {
        let (out, rx) = recorder();
        let generation = LoginEvents::new(&out);
        let worker = generation.events.clone();
        // A transport reconnect keeps the same session.
        worker(Event::OfflinePlaytime(vec![(7, 90, 60)]));
        assert!(matches!(rx.try_recv(), Ok(Event::OfflinePlaytime(v)) if v == [(7, 90, 60)]));
        drop(generation);
        let current = LoginEvents::new(&out);
        worker(Event::OfflinePlaytime(vec![(7, 90, 0)]));
        let dated = || Event::OfflinePlayHistory { owner: 7, rows: vec![(7, 90, 0, Some(123))] };
        worker(dated()); // Retired source, even if the account number is reused.
        (current.events)(dated());
        assert!(matches!(rx.try_recv(), Ok(Event::OfflinePlayHistory { owner: 7, rows }) if rows == [(7, 90, 0, Some(123))]));
        (current.events)(Event::OfflinePlaytime(vec![(8, 30, 30)]));
        assert!(matches!(rx.try_recv(), Ok(Event::OfflinePlaytime(v)) if v == [(8, 30, 30)]));
        assert!(rx.try_recv().is_err());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn retired_held_snapshot_cannot_replace_a_reopened_accounts_queue() {
        let (out, rx) = recorder();
        let old = LoginEvents::new(&out).events.clone();
        let current = LoginEvents::new(&out);
        let mut stale = crate::download::held::Queue::default();
        stale.unsaved = true;
        old(Event::HeldDownloads { owner: 17, state: stale });
        (current.events)(Event::HeldDownloads { owner: 17, state: Default::default() });
        assert!(matches!(rx.try_recv(), Ok(Event::HeldDownloads { owner: 17, state }) if !state.unsaved));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn retired_download_events_do_not_repopulate_another_login() {
        let (out, rx) = recorder();
        let generation = LoginEvents::new(&out);
        let old = generation.events.clone();
        drop(generation);
        let next = LoginEvents::new(&out);
        old(Event::SteamCollections(Ok(Vec::new())));
        old(Event::SteamCollectionsSaved { save: vec![], delete: vec![], result: Ok(()) });
        old(Event::Download(Default::default()));
        old(Event::DownloadQueue(vec![17]));
        old(Event::DownloadFinished { app_id: 17, notice: None, result: Ok(String::new()) });
        (next.events)(Event::DownloadQueue(vec![18]));
        assert!(matches!(rx.try_recv(), Ok(Event::DownloadQueue(q)) if q == vec![18]));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn m51q_download_completion_notice_belongs_to_one_worker_and_original_login() {
        use super::super::{DownloadTerminalWorker, download_terminal_event};

        let (out, rx) = recorder();
        let login = LoginEvents::new(&out);
        let retired_sink = login.events.clone();
        let new_worker = || DownloadTerminalWorker::new(Arc::new(depot::Progress::default()));
        let first = new_worker();
        let replay = first.clone();
        let make = |login: &LoginEvents, worker| download_terminal_event(login, 17, Some(worker),
            Ok("identical result".into()), false);
        let claim = |event: &Event| match event {
            Event::DownloadFinished { notice: Some(notice), result: Ok(_), .. } => notice.claim(),
            _ => false,
        };
        let initial = make(&login, first);
        retired_sink(initial.clone());
        assert!(claim(&rx.try_recv().unwrap()));
        assert!(!claim(&initial), "a cloned terminal must share its worker claim");
        assert!(!claim(&make(&login, replay)), "re-emission must not mint a new claim");
        assert!(claim(&make(&login, new_worker())), "a same-app successor is a different job");

        let delayed = make(&login, new_worker());
        retired_sink(delayed.clone());
        drop(login);
        assert!(!claim(&rx.try_recv().unwrap()), "a queued, unconsumed terminal cannot cross logout");

        let next = LoginEvents::new(&out);
        retired_sink(delayed);
        (next.events)(make(&next, new_worker()));
        assert!(claim(&rx.try_recv().unwrap()), "same-account relogin may complete a new job");
        assert!(rx.try_recv().is_err(), "old producer must not enqueue into the new login");

        assert!(!claim(&download_terminal_event(&next, 17, None, Ok(String::new()), false)));
        let rejected = download_terminal_event(&next, 17, Some(new_worker()), Err("synthetic".into()), true);
        assert!(matches!(rejected, Event::DownloadFinished {
            result: Err(crate::DownloadFinishError::Cancelled), notice: None, ..
        }));
    }

    #[test]
    fn m55r_legacy_comments_keep_event_shape_but_drop_old_terminals() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let out: Sink = Arc::new(move |e| { let _ = tx.send(e); });
        let login = LoginEvents::new(&out);
        let old = login.legacy_comments(42, 10, true).unwrap();
        let write = login.legacy_comments(42, 11, false).unwrap();
        let current = login.legacy_comments(42, 12, true).unwrap();
        let err = |subject, msg: &str| Event::Comments { steam_id: subject, result: Err(msg.into()) };
        current(err(43, "wrong subject"));
        current(err(42, "current"));
        old(err(42, "old page"));
        write(err(42, "old write refresh"));
        current(err(42, "duplicate"));
        assert!(matches!(rx.try_recv(), Ok(Event::Comments { steam_id: 42, result: Err(e) }) if e == "current"));
        assert!(rx.try_recv().is_err());
        let in_flight = login.legacy_comments(42, 13, true).unwrap();
        drop(login);
        in_flight(err(42, "retired"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn community_receipts_and_private_reads_end_with_the_login() {
        let (out, rx) = recorder();
        let old = LoginEvents::new(&out).events.clone();
        let now = LoginEvents::new(&out);
        old(Event::Hub(crate::hub::Response::Activity { start: 0, result: Ok(Default::default()) }));
        old(Event::Hub(crate::hub::Response::StatusPosted { result: Ok(()) }));
        old(Event::CommentPosted { steam_id: 7, result: Ok(()) });
        old(Event::Comments { steam_id: 7, result: Err("old".into()) });
        (now.events)(Event::Comments { steam_id: 7, result: Err("current".into()) });
        assert!(matches!(rx.try_recv(), Ok(Event::Comments { result: Err(e), .. }) if e == "current"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn old_unrelated_events_are_not_globally_filtered() {
        let (out, rx) = recorder();
        let generation = LoginEvents::new(&out);
        let old = generation.events.clone();
        drop(generation);
        old(Event::BackupProgress {
            app_id: 7,
            done_bytes: 1,
            total_bytes: 2,
        });
        old(Event::Error("unrelated".into()));
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::BackupProgress { app_id: 7, .. })
        ));
        assert!(matches!(rx.try_recv(), Ok(Event::Error(_))));
    }

    #[test]
    fn same_user_reconnect_keeps_the_existing_source() {
        let (out, rx) = recorder();
        let generation = LoginEvents::new(&out);
        let before = generation.events.clone();
        assert!(same_login(11, 11));
        assert!(!same_login(11, 22));
        assert!(!same_login(0, 0));
        (generation.events)(Event::LoggedIn {
            steam_id: 11,
            account: String::new(),
        });
        before(Event::History {
            friend: 12,
            messages: vec![],
        });
        before(Event::GroupHistory {
            group_id: 2,
            chat_id: 3,
            prepend: false,
            more: false,
            messages: vec![],
        });
        assert!(matches!(rx.try_recv(), Ok(Event::LoggedIn { .. })));
        assert!(matches!(rx.try_recv(), Ok(Event::History { .. })));
        assert!(matches!(rx.try_recv(), Ok(Event::GroupHistory { .. })));
    }
}

#[cfg(test)]
#[tokio::test]
async fn family_preference_waiting_for_refresh_expires_even_on_same_account() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |e| { tx.send(e).unwrap(); });
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let refresh = gate.lock().await;
    let before = LoginEvents::new(&output);
    let worker = before.events.clone();
    let waiting = before.family_turn(gate.clone());
    tokio::pin!(waiting);
    tokio::select! {
        biased;
        _ = &mut waiting => panic!("preference ran during refresh"),
        _ = std::future::ready(()) => {}
    }
    drop(before);
    let after = LoginEvents::new(&output);
    drop(refresh);
    assert!(waiting.await.is_none());
    let _turn = after.family_turn(gate).await.expect("new explicit request");
    let receipt = |result| Event::PreferredCopyChanged {
        request_id: 1, steam_id: 20, family_id: 7, app_id: 620, lender: 30, result,
    };
    // Two requests can have exactly the same visible identifiers. The
    // old transport cannot overwrite a new result with success or error.
    worker(receipt(Ok(())));
    worker(receipt(Err("old".into())));
    (after.events)(receipt(Err("current".into())));
    assert!(matches!(rx.try_recv(), Ok(Event::PreferredCopyChanged { result: Err(e), .. }) if e == "current"));
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
#[test]
fn detached_family_workers_cannot_publish_after_reconnect() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |e| { tx.send(e).unwrap(); });
    let old = LoginEvents::new(&output);
    let worker = old.events.clone();
    drop(old);
    let live = LoginEvents::new(&output);
    worker(Event::FamilyAction(Ok(model::FamilyActionDone::Left)));
    worker(Event::Family { steam_id: 7, result: Ok(Default::default()) });
    worker(Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: Vec::new() });
    (live.events)(Event::FamilyAction(Ok(model::FamilyActionDone::Created)));
    assert!(matches!(rx.try_recv(), Ok(Event::FamilyAction(Ok(model::FamilyActionDone::Created)))));
    // The new-generation gate preserves malformed members for the reducer
    // instead of silently creating a legitimate zero-member row.
    (live.events)(Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![
        model::FamilyRunningApp { app_id: 620, playing_members: vec![
            model::FamilyPlayingMember { member: 0, owner: 8 }] }
    ] });
    assert!(matches!(rx.try_recv(), Ok(Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps })
        if apps.len() == 1 && apps[0].playing_members.len() == 1 && apps[0].playing_members[0].member == 0));
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
#[test]
fn m48o_same_account_relogin_retires_family_friends_and_avatar_publications() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
    let owner = 41;
    let friend = 73;
    let family = |cooldown| Event::Family {
        steam_id: owner,
        result: Ok(model::FamilyStatus {
            cooldown,
            ..Default::default()
        }),
    };
    let friends = |relationship| Event::Friends(vec![(friend, relationship)]);
    let avatar = |hash: &str| {
        Event::Personas(vec![model::Persona {
            steam_id: friend,
            avatar_hash: Some(hash.to_owned()),
            ..Default::default()
        }])
    };
    let avatar_saved = |result| Event::ProfileSaved {
        what: model::ProfileSave::Avatar,
        result,
    };

    let first = LoginEvents::new(&output);
    let detached = first.events.clone();
    // A same-owner transport reconnect retains this source; its callbacks
    // must not be disabled just because the connection was rebuilt.
    assert!(same_login(owner, owner));
    detached(family(11));
    detached(friends(model::Relationship::Friend));
    detached(avatar("1111111111111111111111111111111111111111"));
    assert!(matches!(rx.try_recv(), Ok(Event::Family { steam_id, result: Ok(status) })
        if steam_id == owner && status.cooldown == 11));
    assert!(matches!(rx.try_recv(), Ok(Event::Friends(rows))
        if rows == vec![(friend, model::Relationship::Friend)]));
    assert!(matches!(rx.try_recv(), Ok(Event::Personas(rows))
        if rows.len() == 1 && rows[0].steam_id == friend
            && rows[0].avatar_hash.as_deref() == Some("1111111111111111111111111111111111111111")));

    // A full return drops the old lease even if every visible ID is reused.
    drop(first);
    let current = LoginEvents::new(&output);
    (current.events)(family(22));
    (current.events)(friends(model::Relationship::Blocked));
    (current.events)(avatar("2222222222222222222222222222222222222222"));
    (current.events)(avatar_saved(Ok(())));
    assert!(matches!(rx.try_recv(), Ok(Event::Family { steam_id, result: Ok(status) })
        if steam_id == owner && status.cooldown == 22));
    assert!(matches!(rx.try_recv(), Ok(Event::Friends(rows))
        if rows == vec![(friend, model::Relationship::Blocked)]));
    assert!(matches!(rx.try_recv(), Ok(Event::Personas(rows))
        if rows.len() == 1 && rows[0].steam_id == friend
            && rows[0].avatar_hash.as_deref() == Some("2222222222222222222222222222222222222222")));
    assert!(matches!(rx.try_recv(), Ok(Event::ProfileSaved {
        what: model::ProfileSave::Avatar, result: Ok(()),
    })));

    // The old source still exists: a live late outcome would replace or
    // contradict the just-delivered result in each event's consumer.
    detached(family(11));
    assert!(rx.try_recv().is_err(), "retired family snapshot reached enqueue");
    detached(friends(model::Relationship::Friend));
    assert!(rx.try_recv().is_err(), "retired friends roster reached enqueue");
    detached(avatar("1111111111111111111111111111111111111111"));
    assert!(rx.try_recv().is_err(), "retired persona avatar reached enqueue");
    detached(avatar_saved(Err("synthetic old avatar failure".into())));
    assert!(rx.try_recv().is_err(), "retired avatar receipt reached enqueue");

    // Do not solve account isolation by closing unrelated storage work.
    detached(Event::BackupProgress {
        app_id: 7,
        done_bytes: 1,
        total_bytes: 2,
    });
    assert!(matches!(rx.try_recv(), Ok(Event::BackupProgress {
        app_id: 7, done_bytes: 1, total_bytes: 2,
    })));
    assert!(rx.try_recv().is_err());
}

#[test]
fn profile_batch_retires_old_reads_and_receipts() {
    let (tx, rx) = std::sync::mpsc::channel();
    let output: Sink = Arc::new(move |e| { tx.send(e).unwrap(); });
    let old = LoginEvents::new(&output);
    let late = old.events.clone();
    drop(old);
    let live = LoginEvents::new(&output);
    late(Event::ProfileEdit(Ok(Default::default())));
    late(Event::ProfileSaved { what: model::ProfileSave::Item, result: Ok(()) });
    (live.events)(Event::ProfileSaved { what: model::ProfileSave::Item, result: Err("fixture".into()) });
    assert!(matches!(rx.try_recv(), Ok(Event::ProfileSaved { result: Err(_), .. })));
    assert!(rx.try_recv().is_err());
}
