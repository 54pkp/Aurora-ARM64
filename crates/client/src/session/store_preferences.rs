//! Read-only global Store account preferences, independent of queue settings.
//! Exact Store.GetStorePreferences contract; no mutating method or fallback.
// Independent per-app RPCs; the global reader below remains read-only.
#[path = "compat_feedback.rs"]
pub mod compat_feedback;

use super::discovery_preferences::{AuthenticatedStore, EXPIRED};
use crate::{StoreAccountExcludedTags, StoreAccountPreferences, discovery::QueueReadLane};
use model::SteamId;
use net::Connection;
use prost::{Message, encoding};
use std::{future::Future, sync::Weak, time::Duration};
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

async fn read_current<F: Future<Output = Result<StoreAccountPreferences, String>>>(
    read: impl FnOnce() -> F, current: &impl Fn() -> bool,
) -> Result<StoreAccountPreferences, String> {
    if !current() { return Err(EXPIRED.into()); }
    let value = read().await?;
    if current() { Ok(value) } else { Err(EXPIRED.into()) }
}

pub(super) fn submit(
    conn: Connection, lane: QueueReadLane, owner: SteamId, request: Weak<()>, reply: Reply,
) {
    let store = AuthenticatedStore::new(conn, owner);
    tokio::spawn(async move {
        let current = || lane.is_live() && request.strong_count() != 0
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
}
