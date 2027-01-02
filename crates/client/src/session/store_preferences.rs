//! Read-only global Store account preferences, independent of queue settings.
//! Exact Store.GetStorePreferences contract; no mutating method or fallback.
// Independent per-app RPCs; the global reader below remains read-only.
#[path = "compat_feedback.rs"]
pub mod compat_feedback;

use super::discovery_preferences::{AuthenticatedStore, EXPIRED};
use crate::{StoreAccountExcludedTags, StoreAccountPreferences, discovery::QueueReadLane};
use model::SteamId;
use net::{Connection, Packet, emsg, eresult};
use prost::{Message, encoding};
use std::{future::Future, sync::{Arc, Weak, atomic::{AtomicU64, Ordering}}, time::Duration};
use tokio::sync::oneshot;

const INVALID: &str = "Steam did not return valid Store account preferences.";
const MAX_REPLY: usize = 64 * 1024;
type Reply = oneshot::Sender<Result<StoreAccountPreferences, String>>;

// Documented steammessages_store.steamclient.proto 291, 295, 312, 322, 455.
// Use embedded bytes for duplicate-message detection, and project only
// fields needed for this page. Do not decode or retain personal tag names,
// content descriptors, language, country, or unrelated account data.
#[derive(Clone, PartialEq, Message)]
struct Envelope {
    #[prost(bytes = "vec", repeated, tag = "1")]
    preferences: Vec<Vec<u8>>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    tags: Vec<Vec<u8>>,
}
#[derive(Clone, PartialEq, Message)]
struct Flags {
    #[prost(bool, optional, tag = "3")]
    platform_windows: Option<bool>,
    #[prost(bool, optional, tag = "4")]
    platform_mac: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    platform_linux: Option<bool>,
    #[prost(bool, optional, tag = "9")]
    hide_store_broadcast: Option<bool>,
    #[prost(bool, optional, tag = "15")]
    disable_microtrailers: Option<bool>,
}
#[derive(Clone, PartialEq, Message)]
struct ExcludedTags {
    #[prost(bytes = "vec", repeated, tag = "1")]
    entries: Vec<Vec<u8>>,
}
#[derive(Clone, PartialEq, Message)]
struct TagIdentity {
    #[prost(uint32, optional, tag = "1")]
    id: Option<u32>,
}

// A known optional scalar repeated on wire is ambiguous, not last-value-wins.
fn counts<const N: usize>(mut bytes: &[u8], fields: [u32; N]) -> Result<[u8; N], String> {
    let mut count = [0_u8; N];
    while !bytes.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut bytes).map_err(|_| INVALID.to_owned())?;
        encoding::skip_field(ty, tag, &mut bytes, encoding::DecodeContext::default())
            .map_err(|_| INVALID.to_owned())?;
        if let Some(index) = fields.iter().position(|field| *field == tag) {
            count[index] = count[index].saturating_add(1);
        }
    }
    Ok(count)
}

fn decode_preferences(body: &[u8]) -> Result<StoreAccountPreferences, String> {
    if body.len() > MAX_REPLY { return Err(INVALID.into()); }
    let mut wire = Envelope::decode(body).map_err(|_| INVALID.to_owned())?;
    if wire.preferences.len() > 1 || wire.tags.len() > 1 { return Err(INVALID.into()); }
    let mut result = StoreAccountPreferences::default();
    if let Some(bytes) = wire.preferences.pop() {
        let flags = Flags::decode(bytes.as_slice()).map_err(|_| INVALID.to_owned())?;
        let seen = counts(&bytes, [3, 4, 5, 9, 15])?;
        let one = |index: usize, flag: Option<bool>| {
            if seen[index] == 1 { flag } else { None }
        };
        result.platform_windows = one(0, flags.platform_windows);
        result.platform_mac = one(1, flags.platform_mac);
        result.platform_linux = one(2, flags.platform_linux);
        result.hide_store_broadcast = one(3, flags.hide_store_broadcast);
        result.disable_microtrailers = one(4, flags.disable_microtrailers);
    }
    if let Some(bytes) = wire.tags.pop() {
        let tags = ExcludedTags::decode(bytes.as_slice()).map_err(|_| INVALID.to_owned())?;
        let mut ids = std::collections::HashSet::new();
        let mut valid = true;
        for entry in &tags.entries {
            let tag = TagIdentity::decode(entry.as_slice()).map_err(|_| INVALID.to_owned())?;
            let once = counts(entry, [1])?[0] == 1;
            if !once || !tag.id.is_some_and(|id| id != 0 && ids.insert(id)) {
                valid = false;
            }
        }
        // Missing panel is unknown; present valid empty list is known zero.
        if valid {
            result.excluded_tag_count = Some(ids.len());
            let mut sorted = ids.into_iter().collect::<Vec<_>>();
            sorted.sort_unstable();
            result.excluded_tag_ids = StoreAccountExcludedTags::from_sorted(&sorted);
        }
    }
    Ok(result)
}

// A notification is a hint only; its optional/opaque body is never used as
// preferences. Accept the same authenticated CM sender convention as the
// other Store/account notifications, without granting a new operation.
pub(super) fn changed_hint(packet: &Packet, owner: SteamId) -> bool {
    owner != 0 && packet.emsg == emsg::SERVICE_METHOD
        && matches!(packet.header.target_job_name(),
            "StoreClient.NotifyStorePreferencesChanged#1" | "StoreClient.NotifyStorePreferencesChanged")
        && packet.header.steamid.is_none_or(|sender| sender == 0 || sender == owner)
        && packet.header.eresult.is_none_or(|result| result == eresult::OK)
}

// Separate from the discovery queue lane: a global preference hint must
// never retire queue writes or an unrelated confirmed read.
#[derive(Clone, Default)]
pub(super) struct ChangeFence(Arc<AtomicU64>);

impl ChangeFence {
    pub(super) fn changed(&self) -> u64 {
        self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |old| old.checked_add(1)).map_or(u64::MAX, |old| old + 1)
    }
    fn revision(&self) -> u64 { self.0.load(Ordering::Acquire) }
    fn current(&self, revision: u64) -> bool {
        revision != u64::MAX && self.revision() == revision
    }
}

async fn read_current<F: Future<Output = Result<StoreAccountPreferences, String>>>(
    read: impl FnOnce() -> F, current: &impl Fn() -> bool,
) -> Result<StoreAccountPreferences, String> {
    if !current() { return Err(EXPIRED.into()); }
    let value = read().await?;
    if current() { Ok(value) } else { Err(EXPIRED.into()) }
}

pub(super) fn submit(
    conn: Connection, lane: QueueReadLane, changes: ChangeFence, owner: SteamId,
    request: Weak<()>, reply: Reply,
) {
    let store = AuthenticatedStore::new(conn, owner);
    let revision = changes.revision(); // capture at admission, not when the queued future runs
    tokio::spawn(async move {
        let current = || lane.is_live() && changes.current(revision) && request.strong_count() != 0
            && !reply.is_closed() && store.is_live();
        let result = if !current() {
            Err(EXPIRED.into())
        } else {
            match tokio::time::timeout(Duration::from_secs(12), async {
                let _guard = lane.serial().await;
                read_current(|| async {
                    // Authenticated optional country omitted; never guess it.
                    let packet = store.read_account_preferences().await?;
                    decode_preferences(&packet.body)
                }, &current).await
            }).await {
                Ok(result) => result,
                Err(_) => Err("Steam did not answer the Store preferences request.".into()),
            }
        };
        let result = if current() { result } else { Err(EXPIRED.into()) };
        let _ = reply.send(result);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn envelope(flags: Vec<Vec<u8>>, tags: Vec<Vec<u8>>) -> Vec<u8> {
        Envelope { preferences: flags, tags }.encode_to_vec()
    }

    #[test]
    fn m24_store_preferences_hint_is_exact_authenticated_and_never_decodes_values() {
        let mut packet = Packet { emsg: emsg::SERVICE_METHOD, header: proto::CMsgProtoBufHeader {
            steamid: Some(7), target_job_name: Some("StoreClient.NotifyStorePreferencesChanged#1".into()),
            ..Default::default()
        }, body: vec![0xff] }; // incomplete/malformed body cannot grant autoplay
        assert!(changed_hint(&packet, 7));
        assert!(!changed_hint(&packet, 8));
        assert!(!changed_hint(&packet, 0));
        packet.header.steamid = None;
        packet.header.target_job_name = Some("StoreClient.NotifyStorePreferencesChanged".into());
        assert!(changed_hint(&packet, 7));
        packet.header.eresult = Some(2);
        assert!(!changed_hint(&packet, 7));
        packet.header.eresult = None;
        packet.header.target_job_name = Some("StoreClient.NotifyStorePreferencesChanged#2".into());
        assert!(!changed_hint(&packet, 7));
        packet.header.target_job_name = Some("StoreClient.NotifyStorePreferencesChanged#1".into());
        packet.emsg = emsg::SERVICE_METHOD_RESPONSE;
        assert!(!changed_hint(&packet, 7));
    }

    #[tokio::test]
    async fn m24_store_preference_read_generation_retires_before_or_during_read() {
        let fence = ChangeFence::default();
        let first = fence.revision();
        let newer = fence.changed();
        assert_eq!(newer, first + 1);
        assert!(read_current(|| async { panic!("retired read may not start") },
            &|| fence.current(first)).await.is_err());
        let result = read_current(|| async {
            fence.changed();
            Ok(StoreAccountPreferences { disable_microtrailers: Some(false), ..Default::default() })
        }, &|| fence.current(newer)).await;
        assert!(result.is_err());
        let now = fence.revision();
        assert!(fence.current(now));
        let fresh = read_current(|| async {
            Ok(StoreAccountPreferences { disable_microtrailers: Some(true), ..Default::default() })
        }, &|| fence.current(now)).await.unwrap();
        assert_eq!(fresh.disable_microtrailers, Some(true));
    }

    #[test]
    fn w52_store_account_exact_global_fields_unknown_and_tag_count() {
        // Literal documented tags: Windows=3, Mac=4, Linux=5,
        // hide broadcasts=9, disable microtrailers=15.
        let flags = vec![0x18, 0, 0x20, 1, 0x28, 1, 0x48, 1, 0x78, 0];
        let tags = ExcludedTags { entries: vec![vec![8, 7], vec![8, 11]] }.encode_to_vec();
        let data = decode_preferences(&envelope(vec![flags], vec![tags])).unwrap();
        assert_eq!((data.platform_windows,data.platform_mac,data.platform_linux),(Some(false),Some(true),Some(true)));
        assert_eq!((data.hide_store_broadcast,data.disable_microtrailers),(Some(true),Some(false)));
        assert_eq!(data.excluded_tag_count, Some(2));
        assert_eq!(data.excluded_tag_ids.as_ref().map(StoreAccountExcludedTags::as_slice), Some(&[7, 11][..]));
        let absent = decode_preferences(&[]).unwrap();
        assert_eq!(absent.platform_linux, None);
        assert_eq!(absent.excluded_tag_count, None);
        assert!(absent.excluded_tag_ids.is_none());
        let empty = decode_preferences(&envelope(vec![vec![]], vec![vec![]])).unwrap();
        assert_eq!(empty.platform_linux, None);
        assert_eq!(empty.excluded_tag_count, Some(0));
        assert_eq!(empty.excluded_tag_ids.as_ref().map(StoreAccountExcludedTags::as_slice), Some(&[][..]));
        let ambiguous = decode_preferences(&envelope(vec![vec![0x28,1,0x28,0]], vec![
            ExcludedTags { entries: vec![vec![8,7], vec![8,7]] }.encode_to_vec()
        ])).unwrap();
        assert_eq!(ambiguous.platform_linux, None);
        assert_eq!(ambiguous.excluded_tag_count, None);
        assert!(ambiguous.excluded_tag_ids.is_none());
        assert!(decode_preferences(&envelope(vec![vec![],vec![]], vec![])).is_err());
        assert!(decode_preferences(&envelope(vec![], vec![vec![],vec![]])).is_err());
        assert!(decode_preferences(&[0x0a, 0x08, 0x28]).is_err());
        assert!(decode_preferences(&vec![0;MAX_REPLY+1]).is_err());
    }

    #[test]
    fn w52_store_account_tag_sets_not_counts_and_invalid_entries_fail_closed() {
        let decode = |entries: Vec<Vec<u8>>| {
            decode_preferences(&envelope(vec![], vec![ExcludedTags { entries }.encode_to_vec()]))
                .unwrap()
        };
        let first = decode(vec![vec![8, 11], vec![8, 7]]);
        let second = decode(vec![vec![8, 11], vec![8, 9]]);
        assert_eq!(first.excluded_tag_count, second.excluded_tag_count);
        assert_eq!(first.excluded_tag_ids.as_ref().map(StoreAccountExcludedTags::as_slice), Some(&[7, 11][..]));
        assert_eq!(second.excluded_tag_ids.as_ref().map(StoreAccountExcludedTags::as_slice), Some(&[9, 11][..]));
        for bad in [vec![], vec![8, 0], vec![8, 9, 8, 9], vec![8, 7]] {
            let value = decode(vec![vec![8, 7], bad]);
            assert!(value.excluded_tag_count.is_none() && value.excluded_tag_ids.is_none());
        }
    }

    #[tokio::test]
    async fn w52_store_account_expired_before_or_after_read_is_not_published() {
        use std::cell::Cell;
        let live = Cell::new(false);
        let calls = Cell::new(0);
        let normal = || async {
            calls.set(calls.get()+1);
            Ok(StoreAccountPreferences { platform_linux: Some(true), ..Default::default() })
        };
        assert!(read_current(normal, &|| live.get()).await.is_err());
        assert_eq!(calls.get(),0);
        live.set(true);
        let good = read_current(normal, &|| live.get()).await.unwrap();
        assert_eq!(good.platform_linux,Some(true));
        let gone = read_current(|| async {
            calls.set(calls.get()+1);
            live.set(false); // identical owner but retired presentation/transport
            Ok(StoreAccountPreferences { platform_linux: Some(false), ..Default::default() })
        }, &||live.get()).await;
        assert!(gone.is_err());
        assert_eq!(calls.get(),2);
    }

    #[tokio::test]
    async fn w53_store_account_offline_reentry_drops_old_read_and_retries_once() {
        use crate::discovery::scoped_queue_current;
        use crate::StoreAccountPreferencesReply;
        use std::cell::Cell;

        let changes = ChangeFence::default();
        let mut lane = QueueReadLane::default();
        let old_lane = lane.clone();
        let owner = 7;
        let old_epoch = 11;
        let old_revision = changes.revision();
        let old_lease = Arc::new(());
        let old_request = Arc::downgrade(&old_lease);
        let (entered, has_entered) = oneshot::channel();
        let (deliver, late) = oneshot::channel();

        let old_current = || old_lane.is_live() && changes.current(old_revision)
            && old_request.strong_count() != 0;
        let (old_result, ()) = tokio::join!(
            read_current(|| async {
                entered.send(()).unwrap();
                let body: Vec<u8> = late.await.unwrap();
                decode_preferences(&body)
            }, &old_current),
            async {
                has_entered.await.unwrap();
                assert!(!scoped_queue_current(owner, old_epoch, owner, old_epoch,
                    false, &old_request));
                lane.retire();
                drop(old_lease);
                changes.changed();
                deliver.send(envelope(vec![vec![0x28, 1]], vec![])).unwrap();
            }
        );
        assert!(matches!(old_result, Err(reason) if reason == EXPIRED));
        assert!(!old_lane.is_live());

        let lease = Arc::new(());
        let request = Arc::downgrade(&lease);
        let epoch = old_epoch + 1;
        assert!(!scoped_queue_current(owner, old_epoch, owner, epoch, true, &old_request));
        assert!(scoped_queue_current(owner, epoch, owner, epoch, true, &request));
        let revision = changes.revision();
        let current = || lane.is_live() && changes.current(revision)
            && request.strong_count() != 0;
        let failed = read_current(|| async { decode_preferences(&[0x0a, 0x08, 0x28]) },
            &current).await;
        assert!(matches!(failed, Err(reason) if reason == INVALID));

        let (tx, rx) = oneshot::channel();
        let pending = StoreAccountPreferencesReply::new(tx);
        let duplicate = pending.clone();
        let claimed = pending.take().unwrap();
        assert!(duplicate.take().is_none());
        let reads = Cell::new(0);
        let fresh = read_current(|| async {
            reads.set(reads.get() + 1);
            // Linux false is confirmed; the omitted broadcast option remains unknown.
            decode_preferences(&envelope(vec![vec![0x28, 0]], vec![vec![]]))
        }, &current).await;
        assert!(claimed.send(fresh).is_ok());
        let value = rx.await.unwrap().unwrap();
        assert_eq!(reads.get(), 1);
        assert_eq!(value.platform_linux, Some(false));
        assert_eq!(value.hide_store_broadcast, None);
        assert_eq!(value.excluded_tag_count, Some(0));
    }
    #[test]
    fn m54w_account_ambiguous_one_flag_does_not_erase_other_confirmed_flag() {
        let fields = [0x18, 0x20, 0x28, 0x48, 0x78];
        let project = |v: StoreAccountPreferences| [
            v.platform_windows, v.platform_mac, v.platform_linux,
            v.hide_store_broadcast, v.disable_microtrailers,
        ];
        // Missing or duplicated fields are independently unknown,
        // even if duplicate values agree.
        for (a, first) in fields.into_iter().enumerate() {
            for (b, second) in fields.into_iter().enumerate() {
                if a == b { continue; }
                for known in [false, true] {
                    for duplicate in [None, Some(0), Some(1)] {
                        let mut body = vec![second, u8::from(known)];
                        if let Some(value) = duplicate {
                            body.splice(..0, [first, 1]);
                            body.extend([first, value]);
                        }
                        let mut expected = [None; 5];
                        expected[b] = Some(known);
                        let actual = decode_preferences(&envelope(vec![body], vec![vec![]])).unwrap();
                        assert_eq!(project(actual), expected);
                        assert_eq!(actual.excluded_tag_count, Some(0));
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn m54w_account_rejected_read_claim_does_not_consume_another_pending_read() {
        use crate::StoreAccountPreferencesReply;

        // Two independently admitted GET receipts, not two fabricated SETs.
        // Clones of the rejected command must not consume the second claim.
        let fence = ChangeFence::default();
        let revision = fence.revision();
        let (a_tx, a_rx) = oneshot::channel();
        let (b_tx, mut b_rx) = oneshot::channel();
        let a = StoreAccountPreferencesReply::new(a_tx);
        let b = StoreAccountPreferencesReply::new(b_tx);
        let a_duplicate = a.clone();
        let b_duplicate = b.clone();
        let claimed_a = a.take().unwrap();
        let denied = read_current(|| async { Err("synthetic server rejection".into()) },
            &|| fence.current(revision)).await;
        assert!(claimed_a.send(denied).is_ok());
        a.reject("duplicate local rejection");
        assert!(matches!(a_rx.await.unwrap(), Err(reason) if reason == "synthetic server rejection"));
        assert!(a_duplicate.take().is_none());
        assert!(matches!(b_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        assert!(fence.current(revision));

        let claimed = b.take().unwrap();
        assert!(b_duplicate.take().is_none());
        let fresh = read_current(|| async {
            decode_preferences(&envelope(vec![vec![0x48, 0, 0x78, 1]], vec![]))
        }, &|| fence.current(revision)).await;
        assert!(claimed.send(fresh).is_ok());
        let actual = b_rx.await.unwrap().unwrap();
        assert_eq!(actual.hide_store_broadcast, Some(false));
        assert_eq!(actual.disable_microtrailers, Some(true));
    }

    #[tokio::test]
    async fn m54w_account_newer_two_flag_readback_survives_older_delivery() {
        let fence = ChangeFence::default();
        let old_revision = fence.revision();
        let (entered, waiting) = oneshot::channel();
        let (deliver, late) = oneshot::channel();
        let old_current = || fence.current(old_revision);
        let (old, fresh) = tokio::join!(
            read_current(|| async {
                entered.send(()).unwrap();
                let bytes: Vec<u8> = late.await.unwrap();
                decode_preferences(&bytes)
            }, &old_current),
            async {
                waiting.await.unwrap();
                let new_revision = fence.changed();
                let fresh = read_current(|| async {
                    decode_preferences(&envelope(vec![vec![0x48, 1, 0x78, 0]], vec![]))
                }, &|| fence.current(new_revision)).await.unwrap();
                assert_eq!(fresh.hide_store_broadcast, Some(true));
                assert_eq!(fresh.disable_microtrailers, Some(false));

                // Fresh read completes first, old read has opposite pair.
                deliver.send(envelope(vec![vec![0x48, 0, 0x78, 1]], vec![])).unwrap();
                fresh
            }
        );
        assert!(matches!(old, Err(reason) if reason == EXPIRED));
        assert_eq!(fresh.hide_store_broadcast, Some(true));
        assert_eq!(fresh.disable_microtrailers, Some(false));
    }

}
