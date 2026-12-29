//! Steam notifications (the bell). Each one carries a small JSON blob whose
//! fields depend on its type, so details are picked out by common names.

use serde_json::Value;
use std::collections::{HashSet, VecDeque};

// Retain recent preview receipts through a transport reconnect without changing
// the inbox snapshot, unread counter, or the authority to read any item.
const PREVIEW_HISTORY: usize = 1024;

#[derive(Default)]
pub(crate) struct PreviewHistory {
    owner: model::SteamId,
    order: VecDeque<u64>,
    seen: HashSet<u64>,
}

impl PreviewHistory {
    pub(crate) fn previews(
        &mut self, owner: model::SteamId, rows: &[proto::webui::SteamNotificationData],
    ) -> Vec<model::Notification> {
        if owner == 0 {
            return Vec::new();
        }
        if self.owner != owner {
            *self = Self { owner, ..Self::default() };
        }
        let mut previews = Vec::new();
        for row in rows.iter().filter(|row| !row.read()) {
            let id = row.notification_id();
            // No stable service ID means no replay key. Preserve the existing
            // preview behavior rather than deriving one from private message data.
            if id != 0 {
                if !self.seen.insert(id) {
                    continue;
                }
                self.order.push_back(id);
                if self.order.len() > PREVIEW_HISTORY
                    && let Some(oldest) = self.order.pop_front()
                {
                    self.seen.remove(&oldest);
                }
            }
            previews.push(convert(row));
        }
        previews
    }
}

pub fn convert(n: &proto::webui::SteamNotificationData) -> model::Notification {
    let data = n.body_data().to_string();
    let v: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    model::Notification {
        id: n.notification_id(),
        kind: n.notification_type(),
        time: n.timestamp() as u64,
        read: n.read(),
        app_id: find_num(&v, &["appid", "app_id"]).map(|a| a as model::AppId),
        from: find_num(&v, &["steamid", "steam_id", "requestor_id", "sender", "steamid_sender", "owner_steam_id", "accountid", "account_id"]).map(to_steamid),
        text: find_str(&v, &["title", "text", "item_name", "name", "game_name", "subject"]),
        context_id: find_num(&v, &["context_id", "contextid"]),
        asset_id: find_num(&v, &["asset_id", "assetid"]),
        source_app: find_num(&v, &["source_appid"]).map(|a| a as model::AppId),
        ticket: find_str(&v, &["ticket"]),
        data,
    }
}

/// Account ids (32-bit) become full SteamIDs.
fn to_steamid(id: u64) -> u64 {
    if id < (1 << 32) { id + 76561197960265728 } else { id }
}

fn find_num(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        let x = v.get(*k)?;
        x.as_u64().or_else(|| x.as_str()?.parse().ok())
    })
    .filter(|n| *n != 0)
}

fn find_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| v.get(*k)?.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    fn row(id: u64, read: bool) -> proto::webui::SteamNotificationData {
        proto::webui::SteamNotificationData {
            notification_id: Some(id),
            read: Some(read),
            ..Default::default()
        }
    }

    #[test]
    fn w52_notification_preview_receipts_survive_same_owner_rejoin() {
        let mut history = PreviewHistory::default();
        let original = row(7, false);
        assert!(history.previews(0, &[original.clone()]).is_empty());
        assert_eq!(history.previews(1, &[original.clone(), original.clone()]).len(), 1);
        assert!(history.previews(1, &[original.clone()]).is_empty());
        let fresh = row(8, false);
        assert_eq!(history.previews(1, &[original.clone(), fresh])[0].id, 8);
        assert!(!convert(&original).read, "preview dedupe cannot mark an inbox row read");
        assert_eq!(history.previews(2, &[original])[0].id, 7, "scope is owner-specific");
    }

    #[test]
    fn w52_notification_preview_receipts_are_bounded_and_do_not_guess_an_id() {
        let mut history = PreviewHistory::default();
        assert!(history.previews(3, &[row(9, true)]).is_empty());
        assert_eq!(history.previews(3, &[row(9, false)]).len(), 1);
        assert_eq!(history.previews(3, &[row(0, false)])[0].id, 0);
        for id in 10..10 + PREVIEW_HISTORY as u64 {
            assert_eq!(history.previews(3, &[row(id, false)]).len(), 1);
        }
        assert_eq!(history.order.len(), PREVIEW_HISTORY);
        assert_eq!(history.seen.len(), PREVIEW_HISTORY);
    }
}
