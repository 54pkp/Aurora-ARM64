//! Scoped Steam Store discovery settings. No WebAPI/anonymous fallback.
use crate::discovery::QueueReadLane;
use model::SteamId;
use net::{Connection, Packet, emsg};
use prost::{Message, encoding};
use std::{future::Future, sync::Weak, time::Duration};
use tokio::sync::oneshot;

pub(super) type Flags = [Option<bool>; 6];
type Reply = oneshot::Sender<Result<Flags, String>>;
const FIELDS: [u32; 6] = [9, 11, 12, 13, 14, 15];
const MAX_SETTINGS_REPLY: usize = 64 * 1024;
const READ: &str = "Store.GetDiscoveryQueueSettings#1";
const CHANGE: &str = "Store.GetDiscoveryQueue#1";
pub(super) const EXPIRED: &str = "Discovery preferences session changed. Open the settings again.";

#[derive(Clone, Copy)]
struct Query {
    kind: i32,
    change: Option<(u8, bool)>,
}

impl Query {
    fn new(kind: u8, change: Option<(u8, bool)>) -> Result<Self, String> {
        // The pinned Steam Store enum's New and EveryNewRelease.
        if !matches!(kind, 0 | 3) || change.is_some_and(|(index, _)| usize::from(index) >= FIELDS.len()) {
            return Err("Unknown discovery queue or preference.".into());
        }
        Ok(Self { kind: i32::from(kind), change })
    }
}

// Fields 2 and 5 of the official read response and queue request are embedded
// settings messages (both length-delimited). Keep the original bytes rather
// than re-encoding the prost struct, which would discard unknown fields.
#[derive(Clone, PartialEq, Message)]
struct SettingsReply {
    // Preserve multiplicity: a duplicate country must not pick a region via
    // protobuf's last-value-wins rule and authorize a scoped write.
    #[prost(string, repeated, tag = "1")]
    country: Vec<String>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    settings: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ChangeRequest {
    #[prost(int32, optional, tag = "1")]
    queue_type: Option<i32>,
    #[prost(string, optional, tag = "2")]
    country_code: Option<String>,
    #[prost(bool, optional, tag = "4")]
    settings_changed: Option<bool>,
    #[prost(bytes = "vec", optional, tag = "5")]
    settings: Option<Vec<u8>>,
    #[prost(bool, optional, tag = "6")]
    rebuild_queue_if_stale: Option<bool>,
}

struct Snapshot {
    country: Option<String>,
    wire: Vec<u8>,
    flags: Flags,
}

impl Snapshot {
    fn from_wire(body: &[u8]) -> Result<Self, String> {
        const INVALID: &str = "Steam did not return valid discovery preferences.";
        if body.len() > MAX_SETTINGS_REPLY {
            return Err(INVALID.into());
        }
        let SettingsReply { country, mut settings } =
            SettingsReply::decode(body).map_err(|_| INVALID.to_owned())?;
        let country = match country.as_slice() {
            [] => None,
            [code] if code.is_empty() => None,
            [code] if code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()) => Some(code.clone()),
            _ => return Err(INVALID.into()),
        };
        // Don't silently overwrite fragments of a duplicate settings message.
        if settings.len() != 1 {
            return Err(INVALID.into());
        }
        let wire = settings.pop().ok_or(INVALID)?;
        let decoded = proto::CStoreDiscoveryQueueSettings::decode(wire.as_slice())
            .map_err(|_| INVALID.to_owned())?;
        let mut flags = [
            decoded.include_coming_soon,
            decoded.exclude_early_access,
            decoded.exclude_videos,
            decoded.exclude_software,
            decoded.exclude_dlc,
            decoded.exclude_soundtracks,
        ];
        // A typed protobuf decode is last-value-wins. A duplicated known
        // preference is ambiguous evidence for this UI, including the
        // apparently unchanged/no-op case. Preserve the original bytes,
        // expose None for that field, and let change_request reject it.
        let mut seen = [false; 6];
        let mut rest = wire.as_slice();
        while !rest.is_empty() {
            let (tag, ty) = encoding::decode_key(&mut rest).map_err(|_| INVALID.to_owned())?;
            encoding::skip_field(ty, tag, &mut rest, encoding::DecodeContext::default())
                .map_err(|_| INVALID.to_owned())?;
            if let Some(index) = FIELDS.iter().position(|&field| field == tag) {
                if seen[index] { flags[index] = None; }
                seen[index] = true;
            }
        }
        Ok(Self { country, wire, flags })
    }

    fn change_request(&self, kind: i32, index: u8, value: bool) -> Result<ChangeRequest, String> {
        let field = FIELDS[usize::from(index)]; // Query validated the index.
        let mut rest = self.wire.as_slice();
        let mut bytes = Vec::with_capacity(rest.len());
        let mut found = false;
        while !rest.is_empty() {
            let start = rest;
            let (tag, ty) = encoding::decode_key(&mut rest)
                .map_err(|_| "Invalid discovery preference encoding.")?;
            encoding::skip_field(ty, tag, &mut rest, encoding::DecodeContext::default())
                .map_err(|_| "Invalid discovery preference encoding.")?;
            if tag == field {
                // The typed decode already checks the bool wire type.
                if found {
                    return Err("Steam returned an ambiguous discovery preference.".into());
                }
                found = true;
                encoding::encode_key(tag, encoding::WireType::Varint, &mut bytes);
                encoding::encode_varint(u64::from(value), &mut bytes);
            } else {
                bytes.extend_from_slice(&start[..start.len() - rest.len()]);
            }
        }
        if !found {
            return Err("Steam did not report this discovery preference. Reload before editing.".into());
        }
        Ok(ChangeRequest {
            queue_type: Some(kind),
            country_code: self.country.clone(),
            settings_changed: Some(true),
            settings: Some(bytes),
            // Do not explicitly rebuild or skip any items from this settings surface.
            rebuild_queue_if_stale: Some(false),
        })
    }
}

trait StoreWire {
    fn read(&self, kind: i32) -> impl Future<Output = Result<Snapshot, String>> + Send;
    fn change(&self, req: &ChangeRequest) -> impl Future<Output = Result<(), String>> + Send;
}

pub(super) struct AuthenticatedStore {
    conn: Connection,
    owner: SteamId,
}

impl AuthenticatedStore {
    pub(super) fn new(conn: Connection, owner: SteamId) -> Self { Self { conn, owner } }

    pub(super) fn is_live(&self) -> bool {
        self.owner != 0 && self.conn.steam_id() == self.owner
            && self.conn.is_logged_on() && !self.conn.is_closed()
    }

    /// The sibling global Store preference reader has only this dedicated
    /// read-only capability; the general authenticated request stays private.
    pub(super) async fn read_account_preferences(&self) -> Result<Packet, String> {
        self.request("Store.GetStorePreferences#1", &proto::CStoreGetStorePreferencesRequest::default()).await
    }

    async fn request(&self, method: &str, req: &impl Message) -> Result<Packet, String> {
        if !self.is_live() {
            return Err(EXPIRED.into());
        }
        let header = proto::CMsgProtoBufHeader {
            target_job_name: Some(method.to_owned()),
            steamid: Some(self.owner),
            ..Default::default()
        };
        // Unlike Connection::call, this cannot fall back to a non-authenticated
        // opcode. request_with correlates the exact response job on this CM.
        let packet = self.conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, req).await
            .map_err(|_| "Steam did not answer the discovery preferences request.")?;
        if !self.is_live() || packet.header.steamid.is_some_and(|id| id != 0 && id != self.owner) {
            return Err(EXPIRED.into());
        }
        if packet.emsg != emsg::SERVICE_METHOD_RESPONSE || packet.check().is_err() {
            return Err("Steam rejected the discovery preferences request.".into());
        }
        Ok(packet)
    }
}

impl StoreWire for AuthenticatedStore {
    async fn read(&self, kind: i32) -> Result<Snapshot, String> {
        let req = proto::CStoreGetDiscoveryQueueSettingsRequest {
            queue_type: Some(kind),
            ..Default::default()
        };
        let packet = self.request(READ, &req).await?;
        Snapshot::from_wire(&packet.body)
    }

    async fn change(&self, req: &ChangeRequest) -> Result<(), String> {
        let packet = self.request(CHANGE, req).await?;
        // An ACK is not confirmation. Still require a well-formed queue reply
        // before the independent settings read, and don't use its inline settings.
        if packet.body.len() > MAX_SETTINGS_REPLY {
            return Err("Steam returned an invalid discovery queue answer.".into());
        }
        let _: proto::CStoreGetDiscoveryQueueResponse = packet.body()
            .map_err(|_| "Steam returned an invalid discovery queue answer.")?;
        Ok(())
    }
}

fn ensure_current(current: &impl Fn() -> bool) -> Result<(), String> {
    if current() { Ok(()) } else { Err(EXPIRED.into()) }
}

async fn exchange(wire: &impl StoreWire, query: Query, current: &impl Fn() -> bool) -> Result<Flags, String> {
    ensure_current(current)?;
    let before = wire.read(query.kind).await?;
    ensure_current(current)?;
    let Some((index, value)) = query.change else {
        return Ok(before.flags);
    };
    if before.flags[usize::from(index)] == Some(value) {
        // No mutation/rebuild for an already observed exact value.
        return Ok(before.flags);
    }
    let request = before.change_request(query.kind, index, value)?;
    ensure_current(current)?;
    wire.change(&request).await?;
    ensure_current(current)?;
    let after = wire.read(query.kind).await?;
    ensure_current(current)?;
    // The independent read has no country argument. If the write specified
    // one, its value must be witnessed by a readback for that same region,
    // not by the same boolean in another (or uncertified) regional snapshot.
    if request.country_code.as_deref().is_some_and(|expected|
        !after.country.as_deref().is_some_and(|observed| observed.eq_ignore_ascii_case(expected))) {
        return Err("Steam did not confirm the discovery preference region. Reload and try again.".into());
    }
    if after.flags[usize::from(index)] != Some(value) {
        return Err("Steam did not confirm the discovery preference change. Reload and try again.".into());
    }
    Ok(after.flags)
}

pub(super) fn submit(
    conn: Connection,
    lane: QueueReadLane,
    owner: SteamId,
    kind: u8,
    change: Option<(u8, bool)>,
    request: Weak<()>,
    reply: Reply,
) {
    let query = match Query::new(kind, change) {
        Ok(query) => query,
        Err(error) => { let _ = reply.send(Err(error)); return; }
    };
    let store = AuthenticatedStore { conn, owner };
    tokio::spawn(async move {
        let current = || lane.is_live() && request.strong_count() != 0 && !reply.is_closed() && store.is_live();
        let result = if !current() {
            Err(EXPIRED.into())
        } else {
            match tokio::time::timeout(Duration::from_secs(12), lane.serial()).await {
                // Serialize with this transport's existing rebuilds and reads.
                // Hold through the reply to a submitted change: a UI cancellation
                // can't undo its effects or let another local read overtake it.
                Ok(_guard) => exchange(&store, query, &current).await,
                Err(_) => Err("The discovery queue is busy. Try again.".into()),
            }
        };
        let result = if current() { result } else { Err(EXPIRED.into()) };
        let _ = reply.send(result);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::{Mutex, atomic::{AtomicBool, Ordering}}};

    fn settings_bytes(wire: &[u8], countries: &[&str]) -> Vec<u8> {
        SettingsReply {
            country: countries.iter().map(|country| (*country).to_owned()).collect(),
            settings: vec![wire.to_vec()],
        }.encode_to_vec()
    }

    fn settings(wire: &[u8]) -> Snapshot {
        Snapshot::from_wire(&settings_bytes(wire, &["JP"])).unwrap()
    }

    #[test]
    fn changes_one_documented_flag_and_keeps_other_wire_bytes() {
        assert!(Query::new(1, None).is_err());
        assert!(Query::new(3, Some((6, true))).is_err());
        for (index, tag) in FIELDS.into_iter().enumerate() {
            // Unrelated explicit OS true, repeated tags, and future field 20.
            let extra = [0x20, 1, 0x50, 42, 0x50, 7, 0xa2, 1, 2, 0xf0, 0x09];
            let mut original = extra.to_vec();
            original.extend_from_slice(&[(tag * 8) as u8, 0]);
            let original = settings(&original);
            let mut expected = [None; 6];
            expected[index] = Some(false);
            assert_eq!(original.flags, expected);
            let request = original.change_request(3, index as u8, true).unwrap();
            let bytes = request.settings.as_deref().unwrap();
            assert_eq!(&bytes[..extra.len()], extra);
            assert_eq!(&bytes[extra.len()..], &[(tag * 8) as u8, 1]);
            let official = proto::CStoreGetDiscoveryQueueRequest::decode(request.encode_to_vec().as_slice()).unwrap();
            assert_eq!(official.queue_type, Some(3));
            assert_eq!(official.settings_changed, Some(true));
            assert_eq!(official.rebuild_queue, None);
            assert_eq!(official.rebuild_queue_if_stale, Some(false));
            assert_eq!(official.country_code.as_deref(), Some("JP"));
            assert_eq!(official.settings.unwrap().excluded_tagids, [42, 7]);
        }
    }

    #[test]
    fn missing_or_ambiguous_preferences_are_never_filled_in() {
        assert_eq!(settings(&[]).flags, [None; 6]);
        assert!(settings(&[]).change_request(0, 0, true).is_err());
        let duplicate = settings(&[0x48, 0, 0x48, 1]);
        assert_eq!(duplicate.flags[0], None);
        assert!(duplicate.change_request(0, 0, false).is_err());
        assert!(duplicate.change_request(0, 0, true).is_err()); // no-op cannot bypass ambiguity
        assert!(Snapshot::from_wire(&[0x12, 2, 0x48]).is_err());
        assert!(Snapshot::from_wire(&[0x12, 0, 0x12, 0]).is_err());
        assert!(Snapshot::from_wire(&vec![0; MAX_SETTINGS_REPLY + 1]).is_err());
    }

    struct Fixture {
        answers: Mutex<VecDeque<Option<bool>>>,
        countries: Mutex<VecDeque<Option<&'static str>>>,
        calls: Mutex<Vec<&'static str>>,
        live: AtomicBool,
        revoke_after_read: bool,
        revoke_after_change: bool,
        refuse_change: bool,
    }

    impl Fixture {
        fn new(answers: impl IntoIterator<Item = Option<bool>>) -> Self {
            Self {
                answers: Mutex::new(answers.into_iter().collect()),
                countries: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
                live: AtomicBool::new(true),
                revoke_after_read: false,
                revoke_after_change: false,
                refuse_change: false,
            }
        }
    }

    impl StoreWire for Fixture {
        async fn read(&self, kind: i32) -> Result<Snapshot, String> {
            assert_eq!(kind, 0);
            self.calls.lock().unwrap().push("read");
            let value = self.answers.lock().unwrap().pop_front().expect("unexpected read");
            if self.revoke_after_read {
                self.live.store(false, Ordering::Relaxed);
            }
            let country = self.countries.lock().unwrap().pop_front().unwrap_or(Some("JP"));
            let flag = value.map(|value| [0x48, u8::from(value)]);
            Snapshot::from_wire(&settings_bytes(
                flag.as_ref().map_or(&[][..], |flag| flag.as_slice()),
                country.as_slice(),
            ))
        }
        async fn change(&self, req: &ChangeRequest) -> Result<(), String> {
            assert_eq!(req.queue_type, Some(0));
            assert_eq!(req.settings.as_deref(), Some(&[0x48, 1][..]));
            self.calls.lock().unwrap().push("change");
            if self.revoke_after_change { self.live.store(false, Ordering::Relaxed); }
            if self.refuse_change { Err("rejected".into()) } else { Ok(()) }
        }
    }

    #[tokio::test]
    async fn read_only_and_verified_no_op_do_not_mutate() {
        for change in [None, Some((0, true))] {
            let wire = Fixture::new([Some(true)]);
            assert_eq!(exchange(&wire, Query::new(0, change).unwrap(), &|| true).await.unwrap()[0], Some(true));
            assert_eq!(wire.calls.into_inner().unwrap(), ["read"]);
        }
    }

    #[tokio::test]
    async fn write_ack_is_not_success_without_current_exact_reread() {
        let query = Query::new(0, Some((0, true))).unwrap();
        for (observed, confirmed) in [(Some(true), true), (Some(false), false), (None, false)] {
            let wire = Fixture::new([Some(false), observed]);
            assert_eq!(exchange(&wire, query, &|| true).await.is_ok(), confirmed);
            assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change", "read"]);
        }
        let mut wire = Fixture::new([Some(false)]);
        wire.refuse_change = true;
        assert!(exchange(&wire, query, &|| true).await.is_err());
        assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change"]);
    }

    #[tokio::test]
    async fn w53_m28z_write_readback_must_witness_the_selected_region() {
        let query = Query::new(0, Some((0, true))).unwrap();
        for (before, after, confirmed) in [
            (Some("JP"), Some("jp"), true),
            (Some("JP"), Some("US"), false),
            (Some("JP"), None, false),
            (Some("JP"), Some(""), false),
            (None, None, true), // legacy default-region write and read
            (None, Some("JP"), true),
        ] {
            let mut wire = Fixture::new([Some(false), Some(true)]);
            wire.countries = Mutex::new(VecDeque::from([before, after]));
            assert_eq!(exchange(&wire, query, &|| true).await.is_ok(), confirmed, "{before:?} -> {after:?}");
            assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change", "read"]);
        }

        // A new, passive read can recover the currently reported region;
        // neither an earlier region nor a failed write request is reused.
        let mut wire = Fixture::new([Some(true)]);
        wire.countries = Mutex::new(VecDeque::from([Some("US")]));
        let passive = Query::new(0, None).unwrap();
        assert_eq!(exchange(&wire, passive, &|| true).await.unwrap()[0], Some(true));
        assert_eq!(wire.calls.into_inner().unwrap(), ["read"]);
    }

    #[test]
    fn w53_m28z_ambiguous_region_is_not_a_preference_snapshot() {
        for countries in [&["JP", "US"][..], &["JP", "JP"][..], &["???"][..]] {
            assert!(Snapshot::from_wire(&settings_bytes(&[0x48, 1], countries)).is_err());
        }
        let legacy = Snapshot::from_wire(&settings_bytes(&[0x48, 1], &[])).unwrap();
        assert_eq!(legacy.country, None);
        assert_eq!(legacy.flags[0], Some(true));
    }

    #[tokio::test]
    async fn expired_preflight_cannot_send_or_publish() {
        let query = Query::new(0, Some((0, true))).unwrap();
        let mut wire = Fixture::new([Some(false)]);
        wire.revoke_after_read = true;
        assert!(exchange(&wire, query, &|| wire.live.load(Ordering::Relaxed)).await.is_err());
        assert_eq!(wire.calls.into_inner().unwrap(), ["read"]);
        let mut wire = Fixture::new([Some(false)]);
        wire.revoke_after_change = true;
        assert!(exchange(&wire, query, &|| wire.live.load(Ordering::Relaxed)).await.is_err());
        assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change"]);
        let wire = Fixture::new([]);
        assert!(exchange(&wire, query, &|| false).await.is_err());
        assert!(wire.calls.into_inner().unwrap().is_empty());
    }
}
