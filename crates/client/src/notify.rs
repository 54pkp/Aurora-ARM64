//! Steam notifications (the bell). Each one carries a small JSON blob whose
//! fields depend on its type, so details are picked out by common names.

use serde_json::Value;
use std::collections::{HashSet, VecDeque};

// Retain recent preview receipts across reconnects and account switches without
// changing the inbox snapshot, unread counter, or authority to read any item.
const PREVIEW_HISTORY: usize = 1024;

#[derive(Default)]
pub(crate) struct PreviewHistory {
    // One bounded budget for the actor, but a receipt only deduplicates its
    // authenticated owner. No payload is retained for any account.
    order: VecDeque<(model::SteamId, u64)>,
    seen: HashSet<(model::SteamId, u64)>,
}

impl PreviewHistory {
    pub(crate) fn popup_previews(
        &mut self,
        owner: model::SteamId,
        rows: &[proto::webui::SteamNotificationData],
        current_targets: impl FnMut(i32) -> Option<u32>,
    ) -> Vec<model::Notification> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .ok().map(|duration| duration.as_secs());
        self.popup_previews_at(owner, rows, current_targets, now)
    }

    fn popup_previews_at(
        &mut self,
        owner: model::SteamId,
        rows: &[proto::webui::SteamNotificationData],
        mut current_targets: impl FnMut(i32) -> Option<u32>,
        now: Option<u64>,
    ) -> Vec<model::Notification> {
        if owner == 0 {
            return Vec::new();
        }
        let not_presentable = |row: &proto::webui::SteamNotificationData| {
            row.read() || row.hidden()
                // Missing and zero mean no advertised deadline. A nonzero
                // wire deadline must have a current time to establish liveness.
                || row.expiry.filter(|&expiry| expiry != 0)
                    .is_some_and(|expiry| now.is_none_or(|now| now >= u64::from(expiry)))
        };
        // Explicit suppression of a stable ID wins over an older eligible
        // duplicate in this push, regardless of wire order. This is *popup*
        // evidence only, never a command to mark any Feed item read.
        let suppressed: HashSet<_> = rows.iter()
            .filter(|row| not_presentable(row))
            .map(|row| row.notification_id())
            .filter(|&id| id != 0)
            .collect();

        let mut receipts = Vec::new();
        let mut in_push = HashSet::new();
        let mut previews = Vec::new();
        for row in rows {
            let id = row.notification_id();
            if id != 0 {
                let receipt = (owner, id);
                // Keep the pre-push history intact during projection. A burst
                // exceeding its bounded budget cannot evict and replay an
                // earlier receipt or a duplicate in this same wire push.
                if self.seen.contains(&receipt) || !in_push.insert(id) {
                    continue;
                }
                receipts.push(receipt);
                if suppressed.contains(&id) {
                    continue;
                }
            } else if not_presentable(row) {
                // Unknown ID supplies no cross-row or cross-push identity.
                continue;
            }

            // A scoped explicit zero is authoritative; missing is not an opt-in.
            let targets = row.notification_type.filter(|kind| *kind > 0)
                .and_then(|kind| current_targets(kind).or(row.notification_targets));
            if targets.is_some_and(|mask| crate::NotificationDelivery::Popup.enabled(mask)) {
                previews.push(convert(row));
            }
        }
        // Archive eligible, disabled, read, hidden and expired receipts alike.
        // Replaying an old payload after a preference change cannot present it.
        for receipt in receipts {
            self.seen.insert(receipt);
            self.order.push_back(receipt);
            if self.order.len() > PREVIEW_HISTORY
                && let Some(oldest) = self.order.pop_front()
            {
                self.seen.remove(&oldest);
            }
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
        app_id: find_num(&v, &["appid", "app_id"]),
        from: find_num(&v, &["steamid", "steam_id", "requestor_id", "sender", "steamid_sender", "owner_steam_id", "accountid", "account_id"]).map(to_steamid),
        text: find_str(&v, &["title", "text", "item_name", "name", "game_name", "subject"]),
        context_id: find_num(&v, &["context_id", "contextid"]),
        asset_id: find_num(&v, &["asset_id", "assetid"]),
        source_app: find_num(&v, &["source_appid"]),
        ticket: find_str(&v, &["ticket"]),
        data,
    }
}

/// Account ids (32-bit) become full SteamIDs.
fn to_steamid(id: u64) -> u64 {
    if id < (1 << 32) { id + 76561197960265728 } else { id }
}

fn find_num<T: TryFrom<u64>>(v: &Value, keys: &[&str]) -> Option<T> {
    keys.iter().find_map(|k| {
        let candidate = v.get(*k)?;
        let n = candidate
            .as_u64()
            .or_else(|| candidate.as_str()?.parse::<u64>().ok())?;
        if n == 0 {
            return None;
        }
        // Validate the destination width before selection so an invalid alias
        // cannot hide a later valid one. Assets still infer the full u64.
        T::try_from(n).ok()
    })
}

fn find_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        let s = v.get(*k)?.as_str()?.trim();
        (!s.is_empty()).then(|| s.to_owned())
    })
}

#[cfg(test)]
mod parser_tests {
    use super::convert;

    fn notification(body: &str) -> model::Notification {
        convert(&proto::webui::SteamNotificationData {
            body_data: Some(body.to_owned()),
            ..Default::default()
        })
    }

    #[test]
    fn w52_notification_skips_invalid_app_id_candidates() {
        for invalid in [
            "0",
            r#""0""#,
            "4294967338",
            r#""4294967338""#,
            "-1",
            "2.5",
            "null",
            r#""invalid""#,
            r#""18446744073709551616""#,
        ] {
            let with_fallback =
                notification(&format!(r#"{{"appid":{invalid},"app_id":"42"}}"#));
            assert_eq!(with_fallback.app_id, Some(42), "{invalid}");

            let without_fallback = notification(&format!(
                r#"{{"appid":{invalid},"source_appid":{invalid}}}"#
            ));
            assert_eq!(without_fallback.app_id, None, "{invalid}");
            assert_eq!(without_fallback.source_app, None, "{invalid}");
        }
        assert_eq!(
            notification(r#"{"appid":0,"app_id":42}"#).app_id,
            Some(42)
        );
    }

    #[test]
    fn w52_notification_keeps_alias_order_and_full_width_asset_ids() {
        let body = r#"{"appid":"4294967295","app_id":42,"source_appid":17,"context_id":"0","contextid":4294967338,"asset_id":0,"assetid":"18446744073709551615","steamid":0,"account_id":"10"}"#;
        let parsed = notification(body);
        assert_eq!(parsed.app_id, Some(u32::MAX));
        assert_eq!(parsed.source_app, Some(17));
        assert_eq!(parsed.context_id, Some(4_294_967_338));
        assert_eq!(parsed.asset_id, Some(u64::MAX));
        assert_eq!(parsed.from, Some(76_561_197_960_265_738));
        assert_eq!(parsed.data, body);
        assert_eq!(
            notification(r#"{"source_appid":"4294967295","asset_id":4294967338}"#).source_app,
            Some(u32::MAX)
        );
        assert_eq!(
            notification(r#"{"asset_id":4294967338}"#).asset_id,
            Some(4_294_967_338)
        );
    }

    #[test]
    fn w52_notification_skips_blank_text_candidates() {
        for blank in [r#""""#, r#"" \u2003\t ""#, "null", "0"] {
            let parsed =
                notification(&format!(r#"{{"title":{blank},"text":"  Fallback text  "}}"#));
            assert_eq!(parsed.text.as_deref(), Some("Fallback text"), "{blank}");
        }
        let parsed = notification(r#"{"title":"  Original  ","text":"Other","ticket":" 123 "}"#);
        assert_eq!(parsed.text.as_deref(), Some("Original"));
        assert_eq!(parsed.ticket.as_deref(), Some("123"));
        let parsed = notification(r#"{"title":" ","text":"\t","ticket":" "}"#);
        assert_eq!(parsed.text, None);
        assert_eq!(parsed.ticket, None);
        assert_eq!(notification("not JSON").text, None);
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    fn row(id: u64, read: bool) -> proto::webui::SteamNotificationData {
        proto::webui::SteamNotificationData {
            notification_id: Some(id),
            notification_type: Some(6),
            notification_targets: Some(0x08),
            read: Some(read),
            ..Default::default()
        }
    }

    fn wire_previews(
        history: &mut PreviewHistory,
        owner: model::SteamId,
        rows: &[proto::webui::SteamNotificationData],
    ) -> Vec<model::Notification> {
        history.popup_previews(owner, rows, |_| None)
    }

    #[test]
    fn w52_account_popup_wire_and_scoped_preference_matrix() {
        for (wire, no_readback) in [
            (None, false),
            (Some(0x00), false),
            (Some(0x01), false),
            (Some(0x02), false),
            (Some(0x03), false),
            (Some(0x08), true),
            (Some(0x09), true),
            (Some(0x8000_0001), false),
            (Some(0x8000_0008), true),
        ] {
            for (preference, expected) in [
                (None, no_readback),
                (Some(0x00), false),
                (Some(0x01), false),
                (Some(0x03), false),
                (Some(0x09), true),
            ] {
                let mut history = PreviewHistory::default();
                let mut push = row(7, false);
                push.notification_targets = wire;
                let preview = history.popup_previews(1, std::slice::from_ref(&push), |kind| {
                    assert_eq!(kind, 6);
                    preference
                });
                assert_eq!(!preview.is_empty(), expected, "wire={wire:?}, preference={preference:?}");
                assert!(!convert(&push).read);
            }
        }
        for kind in [None, Some(0), Some(-1)] {
            let mut history = PreviewHistory::default();
            let mut push = row(7, false);
            push.notification_type = kind;
            assert!(history.popup_previews(1, &[push], |_| {
                panic!("a missing or invalid type is not a preference lookup")
            }).is_empty());
        }
    }

    #[test]
    fn w52_notification_preview_receipts_survive_same_owner_rejoin() {
        let mut history = PreviewHistory::default();
        let original = row(7, false);
        assert!(wire_previews(&mut history, 0, &[original.clone()]).is_empty());
        assert_eq!(wire_previews(&mut history, 1, &[original.clone(), original.clone()]).len(), 1);
        assert!(wire_previews(&mut history, 1, &[original.clone()]).is_empty());
        let fresh = row(8, false);
        assert_eq!(wire_previews(&mut history, 1, &[original.clone(), fresh])[0].id, 8);
        assert!(!convert(&original).read, "preview dedupe cannot mark an inbox row read");
        assert_eq!(wire_previews(&mut history, 2, &[original])[0].id, 7, "scope is owner-specific");
    }

    #[test]
    fn w52_notification_preview_reentry_does_not_replay_suppressed_owner_receipt() {
        let mut history = PreviewHistory::default();
        let old = row(7, false);
        assert!(history.popup_previews(1, std::slice::from_ref(&old), |_| Some(0)).is_empty());
        assert_eq!(wire_previews(&mut history, 2, std::slice::from_ref(&old))[0].id, 7);
        assert!(history.popup_previews(1, std::slice::from_ref(&old), |_| Some(0x08)).is_empty());
        let inbox_rows = [old, row(8, false)];
        let visible = wire_previews(&mut history, 1, &inbox_rows);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, 8);
        assert!(!inbox_rows[0].read(), "delivery does not change inbox read state");
    }

    #[test]
    fn w52_m28o_mixed_read_push_cannot_resurrect_a_duplicate_popup() {
        let stale = row(7, false);
        let read = row(7, true);
        let fresh = row(8, false);
        let idless = row(0, false);
        for mixed in [
            [stale.clone(), fresh.clone(), read.clone()],
            [read.clone(), fresh.clone(), stale.clone()],
        ] {
            let mut history = PreviewHistory::default();
            let ids = |previews: Vec<model::Notification>| {
                previews.into_iter().map(|row| row.id).collect::<Vec<_>>()
            };
            assert_eq!(ids(wire_previews(&mut history, 1, &mixed)), [8]);
            assert!(
                mixed.iter().any(|row| row.notification_id() == 7 && !row.read()),
                "suppressing a popup cannot mark Feed read"
            );
            assert_eq!(
                ids(wire_previews(&mut history, 2, std::slice::from_ref(&stale))),
                [7],
                "another owner may have the same service ID"
            );
            assert!(
                wire_previews(&mut history, 1, std::slice::from_ref(&stale)).is_empty(),
                "a later replay cannot turn the retired popup back on"
            );
            assert_eq!(
                ids(wire_previews(&mut history, 1, &[row(0, true), idless.clone()])),
                [0],
                "unknown IDs do not establish identity"
            );
        }
    }

    #[test]
    fn w52_notification_preview_receipts_are_bounded_and_do_not_guess_an_id() {
        let mut history = PreviewHistory::default();
        assert!(wire_previews(&mut history, 3, &[row(9, true)]).is_empty());
        assert!(wire_previews(&mut history, 3, &[row(9, false)]).is_empty());
        assert_eq!(wire_previews(&mut history, 3, &[row(0, false)])[0].id, 0);
        for id in 10..10 + PREVIEW_HISTORY as u64 {
            assert_eq!(wire_previews(&mut history, 3 + id % 2, &[row(id, false)]).len(), 1);
        }
        assert_eq!(history.order.len(), PREVIEW_HISTORY);
        assert_eq!(history.seen.len(), PREVIEW_HISTORY);
    }
    #[test]
    fn m29e_one_push_cannot_evict_and_replay_its_own_or_a_previous_receipt() {
        let mut history = PreviewHistory::default();
        assert_eq!(wire_previews(&mut history, 3, &[row(1, false)])[0].id, 1);
        let last = PREVIEW_HISTORY as u64 + 3;
        let mut push: Vec<_> = (2..=last).map(|id| row(id, false)).collect();
        push.extend([row(2, false), row(1, false)]);
        let ids: Vec<_> = wire_previews(&mut history, 3, &push).iter().map(|n| n.id).collect();
        assert_eq!(ids, (2..=last).collect::<Vec<_>>());
        assert_eq!(history.order.len(), PREVIEW_HISTORY);
        assert_eq!(history.seen.len(), PREVIEW_HISTORY);
        assert_eq!(wire_previews(&mut history, 4, &[row(last, false)])[0].id, last);
    }

    #[test]
    fn m29e_popup_expiry_and_hidden_are_terminal_without_marking_feed_read() {
        let now = Some(100);
        let mut expired = row(10, false);
        expired.expiry = Some(100);
        let mut hidden = row(11, false);
        hidden.hidden = Some(true);
        let mut live = row(12, false);
        live.expiry = Some(101);
        let mut zero = row(13, false);
        zero.expiry = Some(0);
        let mut anonymous_expired = row(0, false);
        anonymous_expired.expiry = Some(99);
        let rows = [row(10, false), row(11, false), live, expired, hidden, zero,
            anonymous_expired, row(0, false)];
        let ids = |rows: Vec<model::Notification>| rows.into_iter().map(|n| n.id).collect::<Vec<_>>();
        let mut history = PreviewHistory::default();
        assert_eq!(ids(history.popup_previews_at(3, &rows, |_| None, now)), [12, 13, 0]);
        assert!(rows.iter().all(|n| !n.read()));
        // Different owner is not deduplicated, and loss of a local clock does
        // not turn a positive advertised deadline into an unbounded one.
        assert_eq!(ids(history.popup_previews_at(4, &rows, |_| None, None)), [13, 0]);
        assert!(history.popup_previews_at(3, &[row(10, false), row(11, false)], |_| None, Some(99)).is_empty());
    }

}
