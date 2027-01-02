//! Exact notification-ID evidence for scoped mark-all. The visible model can
//! deduplicate and fall back to a local count; neither grants authority over
//! unknown notifications. Confirmation uses the raw readback, before dedup.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, Default)]
pub(crate) struct NotificationReadEvidence {
    // Duplicate IDs are ambiguous even when both rows have the same flag.
    rows: BTreeMap<u64, Option<bool>>,
    complete: bool,
    unread: u32,
}

impl NotificationReadEvidence {
    pub(crate) fn from_data(data: &model::Notifications) -> Self {
        let mut rows = BTreeMap::new();
        let mut complete = true;
        for item in &data.items {
            if item.id == 0 {
                complete = false;
                continue;
            }
            match rows.entry(item.id) {
                std::collections::btree_map::Entry::Vacant(entry) => { entry.insert(Some(item.read)); }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    entry.insert(None);
                    complete = false;
                }
            }
        }
        Self { rows, complete, unread: data.unread }
    }

    pub(crate) fn read(&self, id: u64) -> Option<bool> {
        self.rows.get(&id).copied().flatten()
    }

    /// This equality alone cannot prove the provider supplied its total:
    /// the caller must also attest the actual explicit wire unread_count.
    pub(crate) fn exact_unread_ids(&self) -> Option<Vec<u64>> {
        if !self.complete { return None; }
        let ids: Vec<_> = self.rows.iter().filter_map(|(&id, &read)| (read == Some(false)).then_some(id)).collect();
        (usize::try_from(self.unread).ok() == Some(ids.len())).then_some(ids)
    }

    pub(crate) fn confirms(&self, ids: &[u64]) -> bool {
        !ids.is_empty() && ids.iter().all(|id| self.read(*id) == Some(true))
    }

    pub(crate) fn any_unread(&self, ids: &[u64]) -> bool {
        ids.iter().any(|id| self.read(*id) == Some(false))
    }
}

/// The provider's declared count is separate from the legacy badge fallback.
/// No new wire request or permission is introduced by this wrapper.
#[derive(Clone, Debug)]
pub(crate) struct NotificationFetch {
    pub(crate) data: model::Notifications,
    pub(crate) declared_unread: Option<u32>,
}

impl NotificationFetch {
    pub(crate) fn frozen_ids(&self) -> Option<Vec<u64>> {
        if self.declared_unread != Some(self.data.unread) { return None; }
        NotificationReadEvidence::from_data(&self.data).exact_unread_ids()
    }
}

/// Recent exact readbacks of our own read requests, not speculative intent.
/// There is no mark-unread operation. Within this inbox a stale provider page
/// cannot undo an already witnessed mark; new IDs retain their own raw flags.
#[derive(Default)]
pub(crate) struct ConfirmedNotificationReads {
    scope: Option<(u64, u64)>,
    ids: BTreeSet<u64>,
    order: VecDeque<u64>,
}

impl ConfirmedNotificationReads {
    pub(crate) fn merge(
        &mut self,
        scope: (u64, u64),
        fetch: &mut NotificationFetch,
        pending_ids: impl Iterator<Item = u64>,
    ) {
        const MAX_RECENT_READS: usize = 4096;
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.ids.clear();
            self.order.clear();
        }

        let mut pending_ids = pending_ids.peekable();
        if pending_ids.peek().is_some() {
            let raw = NotificationReadEvidence::from_data(&fetch.data);
            for id in pending_ids {
                // A duplicated or absent row cannot witness even one ID
                // in a partly successful batch.
                if raw.read(id) == Some(true) && self.ids.insert(id) {
                    self.order.push_back(id);
                }
            }
            while self.order.len() > MAX_RECENT_READS {
                if let Some(id) = self.order.pop_front() {
                    self.ids.remove(&id);
                }
            }
        }

        if self.ids.is_empty()
            || !fetch.data.items.iter().any(|item| !item.read && self.ids.contains(&item.id))
        {
            return;
        }

        // Only a complete, explicitly counted raw cohort permits reducing a
        // declared total. A partial/duplicate page may have counted a marked
        // ID already, so retain its aggregate without granting Mark all.
        let complete = fetch.frozen_ids().is_some();
        let fallback = fetch.declared_unread.is_none();
        let mut restored = 0u32;
        for item in &mut fetch.data.items {
            if !item.read && self.ids.contains(&item.id) {
                item.read = true;
                restored = restored.saturating_add(1);
            }
        }
        if complete || fallback {
            fetch.data.unread = fetch.data.unread.saturating_sub(restored);
        }
        fetch.declared_unread = complete.then_some(fetch.data.unread);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(unread: u32, rows: &[(u64,bool)]) -> model::Notifications {
        model::Notifications { unread, items: rows.iter().map(|&(id,read)|
            model::Notification { id, read, ..Default::default() }).collect(), ..Default::default() }
    }

    #[test]
    fn frozen_notification_set_requires_declared_complete_unique_visible_ids() {
        let valid = fixture(2, &[(42,false),(41,false),(9,true)]);
        let fetch = |data, declared_unread| NotificationFetch { data, declared_unread };
        assert_eq!(fetch(valid.clone(), Some(2)).frozen_ids(), Some(vec![41,42]));
        assert_eq!(fetch(valid.clone(), None).frozen_ids(), None);
        assert_eq!(fetch(valid, Some(3)).frozen_ids(), None);
        assert_eq!(fetch(fixture(3, &[(41,false),(42,false)]), Some(3)).frozen_ids(), None);
        assert_eq!(fetch(fixture(2, &[(41,false),(41,false)]), Some(2)).frozen_ids(), None);
        assert_eq!(fetch(fixture(1, &[(41,false),(0,true)]), Some(1)).frozen_ids(), None);
    }

    #[test]
    fn frozen_notification_readback_is_about_original_ids_not_new_arrival_or_disappearance() {
        let cohort = [41,42];
        let success = NotificationReadEvidence::from_data(&fixture(1, &[(43,false),(42,true),(41,true)]));
        assert!(success.confirms(&cohort));
        assert!(!success.confirms(&[43]));
        assert!(!NotificationReadEvidence::from_data(&fixture(0, &[(41,true)])).confirms(&cohort));
        assert!(!NotificationReadEvidence::from_data(&fixture(1, &[(41,true),(42,true),(42,false)])).confirms(&cohort));
        assert!(!NotificationReadEvidence::from_data(&fixture(0, &[(41,true),(41,true),(42,true)])).confirms(&cohort));
        assert!(!success.confirms(&[]));
    }
    #[test]
    fn confirmed_batch_members_survive_a_later_stale_page_without_marking_new_items() {
        let mut reads = ConfirmedNotificationReads::default();
        let fetch = |unread, rows| NotificationFetch {
            data: fixture(unread, rows),
            declared_unread: Some(unread),
        };
        let scope = (7, 2);
        let mut partially_read = fetch(2, &[(41,true),(42,false),(43,false)]);
        reads.merge(scope, &mut partially_read, [41,42].into_iter());
        assert_eq!(partially_read.frozen_ids(), Some(vec![42,43]));
        assert!(!NotificationReadEvidence::from_data(&partially_read.data).confirms(&[41,42]));

        let mut omitted = fetch(1, &[(44,false)]);
        reads.merge(scope, &mut omitted, std::iter::empty());
        assert_eq!(omitted.frozen_ids(), Some(vec![44]));
        let mut stale = fetch(3, &[(41,false),(42,false),(45,false)]);
        reads.merge(scope, &mut stale, std::iter::empty());
        assert_eq!(stale.data.unread, 2);
        assert_eq!(stale.frozen_ids(), Some(vec![42,45]));
        assert_eq!(NotificationReadEvidence::from_data(&stale.data).read(41), Some(true));

        for next in [(7,3),(8,2),scope] {
            let mut fresh = fetch(1, &[(41,false)]);
            reads.merge(next, &mut fresh, std::iter::empty());
            assert_eq!(fresh.frozen_ids(), Some(vec![41]));
        }
    }

    #[test]
    fn ambiguous_pages_neither_witness_a_mark_nor_grant_an_exact_bulk_cohort() {
        let mut reads = ConfirmedNotificationReads::default();
        let scope = (7, 2);
        let mut first = NotificationFetch {
            data: fixture(1, &[(41,true),(42,true),(42,true),(44,false)]),
            declared_unread: Some(1),
        };
        reads.merge(scope, &mut first, [41,42].into_iter());
        let mut partial = NotificationFetch {
            data: fixture(7, &[(41,false),(41,false),(42,false),(45,false)]),
            declared_unread: Some(7),
        };
        reads.merge(scope, &mut partial, std::iter::empty());
        assert_eq!(partial.data.unread, 7);
        assert_eq!(partial.frozen_ids(), None);
        assert_eq!(partial.data.items.iter().map(|i| i.read).collect::<Vec<_>>(), [true,true,false,false]);

        let mut fallback = NotificationFetch {
            data: fixture(2, &[(41,false),(45,false)]),
            declared_unread: None,
        };
        reads.merge(scope, &mut fallback, std::iter::empty());
        assert_eq!(fallback.data.unread, 1);
        assert_eq!(fallback.frozen_ids(), None);
    }

    /// Non-authoritative pages must not turn either a duplicate or a newly
    /// arrived item into a read witness, even when source and timestamp look
    /// identical. The badge fallback counts raw rows until presentation dedup.
    #[test]
    fn m44d_duplicate_missing_total_and_reordered_sources_keep_frozen_read_ids() {
        let scope = (7, 12);
        let mut reads = ConfirmedNotificationReads::default();
        let row = |id, read, kind, time, from| model::Notification {
            id, read, kind, time, from: Some(from), text: Some("same caption".into()),
            ..Default::default()
        };
        let page = |declared_unread: Option<u32>, items: Vec<model::Notification>| {
            let unread = declared_unread.unwrap_or_else(|| items.iter().filter(|n| !n.read).count() as u32);
            NotificationFetch { declared_unread, data: model::Notifications { items, unread, ..Default::default() } }
        };
        let initial = page(Some(2), vec![row(42,false,5,20,8), row(41,false,5,10,8)]);
        let frozen = initial.frozen_ids().unwrap();
        assert_eq!(frozen, vec![41,42]);

        // Duplicate 41 has conflicting flags, 42 is uniquely witnessed, and
        // the later 43 shares 42's visible caption/source but not its ID.
        let mut receipt = page(None, vec![
            row(41,true,5,40,8), row(43,false,5,20,8),
            row(42,true,5,20,8), row(41,false,5,10,8),
        ]);
        let raw = NotificationReadEvidence::from_data(&receipt.data);
        assert_eq!(raw.read(41), None);
        assert_eq!(raw.read(42), Some(true));
        assert!(!raw.confirms(&frozen));
        reads.merge(scope, &mut receipt, frozen.iter().copied());
        assert!(receipt.frozen_ids().is_none());
        assert_eq!(receipt.data.unread, 2);

        // A later missing-total result includes duplicate old 42 and new
        // unread 43; count each raw stale row once before UI dedup, but keep
        // all novel IDs intact. No duplicate can produce a new read witness.
        let mut stale = page(None, vec![
            row(43,false,5,90,8), row(42,false,5,20,8),
            row(44,false,3,90,9), row(41,false,5,10,8),
            row(42,false,5,5,8), row(43,false,5,1,8),
        ]);
        reads.merge(scope, &mut stale, std::iter::empty());
        assert_eq!(stale.data.unread, 4);
        assert_eq!(stale.data.items.iter().map(|n| n.read).collect::<Vec<_>>(),
            [false,true,false,false,true,false]);
        assert!(stale.frozen_ids().is_none());
        assert_eq!(NotificationReadEvidence::from_data(&stale.data).read(43), None);

        // Only a new complete explicit snapshot can restore authority over
        // the surviving unique unread IDs; 42 remains read. 41 never had
        // unequivocal post-click read evidence and must remain unread.
        let mut exact = page(Some(4), vec![
            row(44,false,3,90,9), row(43,false,5,20,8),
            row(42,false,5,20,8), row(41,false,5,10,8),
        ]);
        reads.merge(scope, &mut exact, std::iter::empty());
        assert_eq!(exact.data.unread, 3);
        assert_eq!(exact.frozen_ids(), Some(vec![41,43,44]));
        assert_eq!(NotificationReadEvidence::from_data(&exact.data).read(42), Some(true));

        // New login scope, even with the same owner/source/ID, retires old proof.
        let mut rejoin = page(Some(1), vec![row(42,false,5,20,8)]);
        reads.merge((7,13), &mut rejoin, std::iter::empty());
        assert_eq!(rejoin.frozen_ids(), Some(vec![42]));
    }


    #[test]
    fn overlapping_single_and_bulk_keep_only_raw_proof_for_their_own_ids() {
        use crate::NotificationReadRequest;

        let scope = (7, 12);
        let mut reads = ConfirmedNotificationReads::default();
        let fetch = |unread, rows: &[(u64, bool)]| NotificationFetch {
            data: fixture(unread, rows),
            declared_unread: Some(unread),
        };
        let request = |request, refresh, frozen_all, ids| NotificationReadRequest {
            owner: scope.0,
            login_epoch: scope.1,
            request,
            refresh,
            frozen_all,
            ids,
        };
        let original = fetch(2, &[(42, false), (41, false)]);
        let single = request(1, 1, false, vec![41]);
        let pre_confirmation_bulk = request(2, 1, true, original.frozen_ids().unwrap());
        assert!(single.overlaps(&pre_confirmation_bulk));
        assert_eq!(pre_confirmation_bulk.ids, [41, 42]);

        // Only the admitted single owns this receipt. A disjoint already-read
        // row (44) is not durable proof of any request of ours.
        let mut single_receipt = fetch(1, &[(44, true), (42, false), (41, true)]);
        assert!(single.confirmed_by(&single_receipt.data));
        assert!(!pre_confirmation_bulk.confirmed_by(&single_receipt.data));
        reads.merge(scope, &mut single_receipt, single.ids.iter().copied());

        let mut older_view = fetch(4, &[(43, false), (44, false), (41, false), (42, false)]);
        reads.merge(scope, &mut older_view, std::iter::empty());
        assert_eq!(older_view.data.unread, 3);
        let bulk = request(3, 2, true, older_view.frozen_ids().unwrap());
        assert!(!single.overlaps(&bulk));
        assert_eq!(bulk.ids, [42, 43, 44]);

        // Receipt order is independent of the frozen membership. 43 succeeds,
        // 42 is explicitly still unread, 44 is omitted, and 45 arrives later.
        let raw_reply = fetch(3, &[(45, false), (43, true), (41, false), (42, false), (46, true)]);
        let raw = NotificationReadEvidence::from_data(&raw_reply.data);
        assert_eq!(raw.read(44), None);
        assert!(raw.any_unread(&bulk.ids));
        assert!(!bulk.confirmed_by(&raw_reply.data));
        let mut published = raw_reply.clone();
        reads.merge(scope, &mut published, bulk.ids.iter().copied());
        assert_eq!(published.frozen_ids(), Some(vec![42, 45]));
        assert_eq!(NotificationReadEvidence::from_data(&published.data).read(41), Some(true));
        assert!(!bulk.confirmed_by(&published.data));
        assert_eq!(NotificationReadEvidence::from_data(&raw_reply.data).read(41), Some(false));

        // A subsequent stale/partial page cannot relight either confirmed ID
        // or establish a bulk cohort by guessing the unseen rows.
        let mut partial = fetch(7, &[(43, false), (46, false), (45, false), (41, false)]);
        reads.merge(scope, &mut partial, std::iter::empty());
        assert_eq!(partial.data.unread, 7);
        assert_eq!(partial.frozen_ids(), None);
        let partial = NotificationReadEvidence::from_data(&partial.data);
        assert!(partial.confirms(&[41, 43]));
        assert_eq!(partial.read(46), Some(false));

        // The omitted original ID returns without proof: it is not silently
        // read, and the next explicit click can legitimately retry it.
        let mut retry_view = fetch(6, &[
            (46, false), (44, false), (43, false), (41, false), (45, false), (42, false),
        ]);
        reads.merge(scope, &mut retry_view, std::iter::empty());
        assert_eq!(retry_view.data.unread, 4);
        assert_eq!(retry_view.frozen_ids(), Some(vec![42, 44, 45, 46]));
    }

    #[test]
    fn overlay_cannot_promote_a_contradictory_raw_count_to_bulk_authority() {
        let scope = (7, 12);
        let mut reads = ConfirmedNotificationReads::default();
        let fetch = |unread, rows: &[(u64, bool)]| NotificationFetch {
            data: fixture(unread, rows),
            declared_unread: Some(unread),
        };
        let mut confirmed = fetch(0, &[(41, true)]);
        reads.merge(scope, &mut confirmed, [41].into_iter());

        let stale_flags = [(45, false), (41, false), (42, false)];
        let mut contradictory = fetch(2, &stale_flags);
        assert_eq!(contradictory.frozen_ids(), None);
        reads.merge(scope, &mut contradictory, std::iter::empty());
        assert_eq!(contradictory.data.unread, 2);
        // The repaired visible set happens to match the raw aggregate, but
        // the actor still must not publish an admission cohort for this page.
        let repaired = NotificationReadEvidence::from_data(&contradictory.data);
        assert_eq!(repaired.exact_unread_ids(), Some(vec![42, 45]));
        assert!(repaired.confirms(&[41]));
        assert!(repaired.any_unread(&[42, 45]));
        assert_eq!(contradictory.declared_unread, None);
        assert_eq!(contradictory.frozen_ids(), None);

        // Identical rows in a newly *attested* page may grant the exact set.
        let mut attested = fetch(3, &stale_flags);
        reads.merge(scope, &mut attested, std::iter::empty());
        assert_eq!(attested.data.unread, 2);
        assert_eq!(attested.frozen_ids(), Some(vec![42, 45]));
    }

    #[test]
    fn disjoint_pending_reads_and_a_fresh_bulk_keep_the_later_same_second_item_unread() {
        use crate::NotificationReadRequest;

        let scope = (7, 12);
        let mut reads = ConfirmedNotificationReads::default();
        let page = |unread, rows: &[(u64, bool)]| {
            let mut data = fixture(unread, rows);
            for item in &mut data.items {
                item.time = 100;
                item.from = Some(8);
                item.text = Some("same caption".into());
            }
            data.pending_gifts = 2;
            data.pending_friends = 1;
            data.confirmations = 3;
            NotificationFetch {
                data,
                declared_unread: Some(unread),
            }
        };
        let request = |request, refresh, frozen_all, ids| NotificationReadRequest {
            owner: scope.0,
            login_epoch: scope.1,
            request,
            refresh,
            frozen_all,
            ids,
        };
        let first = request(1, 1, false, vec![41]);
        let second = request(2, 1, false, vec![42]);
        let old_all = request(3, 1, true, vec![41, 42]);
        assert!(!first.overlaps(&second));
        assert!(first.overlaps(&old_all) && second.overlaps(&old_all));

        let reply = page(2, &[(43, false), (42, false), (41, true)]);
        assert!(first.confirmed_by(&reply.data));
        assert!(!second.confirmed_by(&reply.data));
        let mut published = reply.clone();
        reads.merge(
            scope,
            &mut published,
            first.ids.iter().chain(&second.ids).copied(),
        );
        let retry = request(4, 2, true, published.frozen_ids().unwrap());
        assert_eq!(retry.ids, [42, 43]);

        // Only the new bulk retry can accept proof for 42 and 43. The stale
        // false flag on 41 is repaired for display but cannot alter raw proof.
        let new_reply = page(2, &[(43, true), (44, false), (41, false), (42, true)]);
        assert!(retry.confirmed_by(&new_reply.data));
        assert!(!old_all.confirmed_by(&new_reply.data));
        let mut published = new_reply.clone();
        reads.merge(scope, &mut published, retry.ids.iter().copied());
        assert_eq!(published.frozen_ids(), Some(vec![44]));
        assert_eq!(
            (
                published.data.unread,
                published.data.pending_gifts,
                published.data.pending_friends,
                published.data.confirmations
            ),
            (1, 2, 1, 3)
        );

        // An old page can repeat every confirmed ID as unread. The newest
        // notification may share its time/source/caption but not its identity.
        let mut stale = page(4, &[(44, false), (42, false), (41, false), (43, false)]);
        reads.merge(scope, &mut stale, std::iter::empty());
        assert_eq!(stale.frozen_ids(), Some(vec![44]));
        assert_eq!(stale.data.unread, 1);
    }

}
