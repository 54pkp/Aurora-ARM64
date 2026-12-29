//! Exact notification-ID evidence for scoped mark-all. The visible model can
//! deduplicate and fall back to a local count; neither grants authority over
//! unknown notifications. Confirmation uses the raw readback, before dedup.
use std::collections::BTreeMap;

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
}
