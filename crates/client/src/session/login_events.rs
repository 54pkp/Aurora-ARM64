//! One login generation. A transport reconnect stays inside the same online() call.
//! There is no process-global counter or lookup by account id. Every worker clone
//! captures its own source generation, even for a later login to the same account.
use crate::{Event, Sink};
use std::sync::{Arc, RwLock};

pub(super) struct LoginEvents {
    live: Arc<RwLock<bool>>,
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
        Self { live, events, chat }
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
            | ConnectionError { .. }
            | Link(_)
            | OfflinePlaytime(_)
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
            | SteamCollectionsSaved { .. }
            | StoreRecsStarted(_)
            | StoreRecommendations { .. }
            | InputConfigInspected { .. }
            | ControllerLayouts { .. }
            | ControllerLayoutDownloaded { .. }
            | DiscoveryQueue(_)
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
            | ProfileSaved { .. }
            | SupportTickets(_)
            | SupportTicket { .. }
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
            | RecentPlayers(_)
            | CoplayRecorded { .. }
            | Blocked { .. }
            | Message(_)
            | Typing { .. }
            | History { .. }
            | ChatAttachmentFailed(_)
            | ChatTextUnconfirmed
            | ChatGroups(_)
            | ChatGroupUpdated(_)
            | ChatGroupRemoved(_)
            | Groups { .. }
            | GroupHeaderUpdated(_)
            | GroupMembersUpdated { .. }
            | GroupJoined(_)
            | GroupHistory { .. }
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
            | AchievementUnlocks { .. }
            | GameAchievementsUnlocked { .. }
            | CloudPending(_)
            | CloudPendingPaired(_)
            | CloudPendingOwned { .. }
            | CloudSkipped { .. }
            | CloudSyncing { .. }
            | CloudReport { .. }
            | CloudQuotaReadStarted { .. }
            | CloudQuotaReadFinished { .. }
    )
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

#[cfg(test)]
mod tests {
    use super::*;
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
        old(Event::DownloadFinished { app_id: 17, result: Ok(String::new()) });
        (next.events)(Event::DownloadQueue(vec![18]));
        assert!(matches!(rx.try_recv(), Ok(Event::DownloadQueue(q)) if q == vec![18]));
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
