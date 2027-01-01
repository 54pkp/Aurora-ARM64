//! Scoped Steam Store discovery settings. No WebAPI/anonymous fallback.
use crate::{DiscoveryPreferenceEdit, DiscoveryQueueRegion, DiscoveryPreferencesReadback, DiscoveryPreferencesVerification as Verification};
use crate::discovery::QueueReadLane;
use model::SteamId;
use net::{Connection, Packet, emsg};
use prost::{Message, encoding};
use std::{future::Future, sync::Weak, time::Duration};
use tokio::sync::oneshot;

pub(super) type Flags = [Option<bool>; 6];
type Reply = oneshot::Sender<Result<DiscoveryPreferencesReadback, String>>;
const FIELDS: [u32; 6] = [9, 11, 12, 13, 14, 15];
const MAX_SETTINGS_REPLY: usize = 64 * 1024;
const READ: &str = "Store.GetDiscoveryQueueSettings#1";
const CHANGE: &str = "Store.GetDiscoveryQueue#1";
pub(super) const EXPIRED: &str = "Discovery preferences session changed. Open the settings again.";

#[derive(Clone, Copy)]
struct Query {
    kind: i32,
    change: Option<DiscoveryPreferenceEdit>,
}

impl Query {
    fn new(kind: u8, change: Option<DiscoveryPreferenceEdit>) -> Result<Self, String> {
        // The pinned Steam Store enum's New and EveryNewRelease.
        if !matches!(kind, 0 | 3) || change.is_some_and(|edit| edit.kind != kind || usize::from(edit.index) >= FIELDS.len()) {
            return Err("Unknown discovery queue or preference.".into());
        }
        Ok(Self { kind: i32::from(kind), change })
    }

    fn readback(self, snapshot: &Snapshot, verification: Verification) -> DiscoveryPreferencesReadback {
        DiscoveryPreferencesReadback { kind: self.kind as u8, region: snapshot.region,
            change: self.change.map(DiscoveryPreferenceEdit::intent), values: snapshot.flags, verification }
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
    region: DiscoveryQueueRegion,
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
        let region = match country.as_slice() {
            [] => DiscoveryQueueRegion::LEGACY_DEFAULT,
            [code] if code.is_empty() => DiscoveryQueueRegion::LEGACY_DEFAULT,
            [code] => DiscoveryQueueRegion::explicit(code).ok_or(INVALID)?,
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
        Ok(Self { region, wire, flags })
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
            country_code: self.region.wire_code(),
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

// Connection::request_with correlates the actual target job on the bound
// transport. An optional method name, if supplied, must still match.
fn queue_packet_matches(packet: &Packet, method: &str) -> bool {
    packet.emsg == emsg::SERVICE_METHOD_RESPONSE
        && packet.header.jobid_target.is_some_and(|id| id != 0 && id != proto::NO_JOB)
        && packet.header.target_job_name.as_deref().is_none_or(|name| name == method)
}

fn validate_change_ack(packet: &Packet, owner: SteamId) -> Result<(), String> {
    const INVALID: &str = "Steam returned an invalid discovery queue answer.";
    // A missing EResult can have a protobuf default. Only explicit OK is
    // an ACK for this write; inline settings and queue contents prove nothing.
    if owner == 0 || packet.header.steamid.is_some_and(|id| id != 0 && id != owner)
        || !queue_packet_matches(packet, CHANGE) || packet.header.eresult != Some(net::eresult::OK)
        || packet.body.len() > MAX_SETTINGS_REPLY
    { return Err(INVALID.into()); }
    let _: proto::CStoreGetDiscoveryQueueResponse = packet.body().map_err(|_| INVALID)?;
    Ok(())
}

impl StoreWire for AuthenticatedStore {
    async fn read(&self, kind: i32) -> Result<Snapshot, String> {
        let req = proto::CStoreGetDiscoveryQueueSettingsRequest {
            queue_type: Some(kind),
            ..Default::default()
        };
        let packet = self.request(READ, &req).await?;
        if !queue_packet_matches(&packet, READ) {
            return Err("Steam returned an unrelated discovery preferences answer.".into());
        }
        Snapshot::from_wire(&packet.body)
    }

    async fn change(&self, req: &ChangeRequest) -> Result<(), String> {
        let packet = self.request(CHANGE, req).await?;
        validate_change_ack(&packet, self.owner)
    }
}

fn ensure_current(current: &impl Fn() -> bool) -> Result<(), String> {
    if current() { Ok(()) } else { Err(EXPIRED.into()) }
}

async fn exchange(wire: &impl StoreWire, query: Query, current: &impl Fn() -> bool)
    -> Result<DiscoveryPreferencesReadback, String>
{
    ensure_current(current)?;
    let before = wire.read(query.kind).await?;
    ensure_current(current)?;
    let Some(edit) = query.change else {
        return Ok(query.readback(&before, Verification::Read));
    };
    let (index, value) = edit.intent();
    // Do not migrate a user's click to another region or convert a changed
    // field into a successful no-op. An error clears the owning panel; only
    // a fresh passive read followed by new user input may attempt a write.
    if before.region != edit.region || before.flags[usize::from(index)] != Some(edit.before) {
        return Err("The displayed discovery preference changed. Reload before editing.".into());
    }
    if before.flags[usize::from(index)] == Some(value) {
        // No mutation/rebuild for an already observed exact value. A no-op
        // cannot be reported as an ACK or as a saved write.
        return Ok(query.readback(&before, Verification::AlreadyCurrent));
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
    if before.region != DiscoveryQueueRegion::LEGACY_DEFAULT && before.region != after.region {
        return Err("Steam did not confirm the discovery preference region. Reload and try again.".into());
    }
    let verification = match after.flags[usize::from(index)] {
        Some(actual) if actual == value => Verification::Matched,
        Some(_) => Verification::Mismatch,
        None => Verification::Unverified,
    };
    // Preserve the existing legacy default-region exact-match confirmation.
    // It supplies no independently witnessed country for a new conflict or
    // unknown-state publication. Those outcomes require an explicit region
    // in the preflight and its equal region in the independent GET above.
    if request.country_code.is_none() && verification != Verification::Matched {
        return Err("Steam did not confirm the discovery preference region. Reload and try again.".into());
    }
    Ok(query.readback(&after, verification))
}

pub(super) fn submit(
    conn: Connection,
    lane: QueueReadLane,
    owner: SteamId,
    kind: u8,
    change: Option<DiscoveryPreferenceEdit>,
    request: Weak<()>,
    reply: Reply,
) {
    let query = match Query::new(kind, change) {
        Ok(query) => query,
        Err(error) => { let _ = reply.send(Err(error)); return; }
    };
    let store = AuthenticatedStore { conn, owner };
    tokio::spawn(async move {
        exchange_with_reply(&store, &lane, query, request, reply, || store.is_live()).await;
    });
}

async fn exchange_with_reply(
    wire: &impl StoreWire,
    lane: &QueueReadLane,
    query: Query,
    request: Weak<()>,
    reply: Reply,
    session_current: impl Fn() -> bool,
) {
    let current = || lane.is_live() && request.strong_count() != 0 && !reply.is_closed() && session_current();
    let result = if !current() {
        Err(EXPIRED.into())
    } else {
        match tokio::time::timeout(Duration::from_secs(12), lane.serial()).await {
            // Serialize with this transport's existing rebuilds and reads.
            // Hold through the reply to a submitted change: a UI cancellation
            // can't undo its effects or let another local read overtake it.
            Ok(_guard) => exchange(wire, query, &current).await,
            Err(_) => Err("The discovery queue is busy. Try again.".into()),
        }
    };
    let result = if current() { result } else { Err(EXPIRED.into()) };
    let _ = reply.send(result);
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

    fn displayed(kind: u8, region: DiscoveryQueueRegion, index: u8, before: bool, wanted: bool)
        -> DiscoveryPreferenceEdit
    {
        DiscoveryPreferenceEdit { kind, region, index, before, wanted }
    }

    fn jp() -> DiscoveryQueueRegion { DiscoveryQueueRegion::explicit("JP").unwrap() }

    #[test]
    fn changes_one_documented_flag_and_keeps_other_wire_bytes() {
        assert!(Query::new(1, None).is_err());
        assert!(Query::new(3, Some(displayed(3, jp(), 6, false, true))).is_err());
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
            let read = exchange(&wire, Query::new(0, change.map(|(i, v)| displayed(0, jp(), i, true, v))).unwrap(), &|| true).await.unwrap();
            assert_eq!(read.values[0],Some(true));
            assert!(read.matches_request(0,change));
            assert_eq!(read.verification, if change.is_some() { Verification::AlreadyCurrent } else { Verification::Read });
            assert_eq!(wire.calls.into_inner().unwrap(), ["read"]);
        }
    }

    #[tokio::test]
    async fn write_ack_is_not_success_without_current_exact_reread() {
        let query = Query::new(0, Some(displayed(0, jp(), 0, false, true))).unwrap();
        for (observed, verification) in [(Some(true), Verification::Matched),
            (Some(false), Verification::Mismatch), (None, Verification::Unverified)]
        {
            let wire = Fixture::new([Some(false), observed]);
            let read = exchange(&wire, query, &|| true).await.unwrap();
            assert_eq!(read.values[0], observed);
            assert_eq!(read.verification, verification);
            assert!(read.matches_request(0,Some((0,true))));
            assert_eq!(read.verification == Verification::Matched, observed == Some(true));
            assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change", "read"]);
        }
        let mut wire = Fixture::new([Some(false)]);
        wire.refuse_change = true;
        assert!(exchange(&wire, query, &|| true).await.is_err());
        assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change"]);
    }

    #[tokio::test]
    async fn w53_m28z_write_readback_must_witness_the_selected_region() {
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
            let region = before.map_or(DiscoveryQueueRegion::LEGACY_DEFAULT, |s| DiscoveryQueueRegion::explicit(s).unwrap());
            let query = Query::new(0, Some(displayed(0, region, 0, false, true))).unwrap();
            assert_eq!(exchange(&wire, query, &|| true).await.is_ok(), confirmed, "{before:?} -> {after:?}");
            assert_eq!(wire.calls.into_inner().unwrap(), ["read", "change", "read"]);
        }

        // A new, passive read can recover the currently reported region;
        // neither an earlier region nor a failed write request is reused.
        let mut wire = Fixture::new([Some(true)]);
        wire.countries = Mutex::new(VecDeque::from([Some("US")]));
        let passive = Query::new(0, None).unwrap();
        assert_eq!(exchange(&wire, passive, &|| true).await.unwrap().values[0], Some(true));
        assert_eq!(wire.calls.into_inner().unwrap(), ["read"]);
    }

    #[test]
    fn w53_m28z_ambiguous_region_is_not_a_preference_snapshot() {
        for countries in [&["JP", "US"][..], &["JP", "JP"][..], &["???"][..]] {
            assert!(Snapshot::from_wire(&settings_bytes(&[0x48, 1], countries)).is_err());
        }
        let legacy = Snapshot::from_wire(&settings_bytes(&[0x48, 1], &[])).unwrap();
        assert_eq!(legacy.region, DiscoveryQueueRegion::LEGACY_DEFAULT);
        assert_eq!(legacy.flags[0], Some(true));
    }

    fn ack(owner: SteamId) -> Packet {
        Packet { emsg:emsg::SERVICE_METHOD_RESPONSE,
            header:proto::CMsgProtoBufHeader { steamid:Some(owner),jobid_target:Some(41),
                target_job_name:Some(CHANGE.into()),eresult:Some(net::eresult::OK),..Default::default() },
            body:proto::CStoreGetDiscoveryQueueResponse::default().encode_to_vec() }
    }

    #[test]
    fn w53_discovery_ack_requires_explicit_related_success() {
        assert!(validate_change_ack(&ack(7),7).is_ok());
        let mut packet=ack(7);
        packet.header.eresult=None;
        assert!(validate_change_ack(&packet,7).is_err());
        packet.header.eresult=Some(2);
        assert!(validate_change_ack(&packet,7).is_err());
        let mut packet=ack(8);
        assert!(validate_change_ack(&packet,7).is_err());
        packet.header.steamid=Some(7);
        packet.header.target_job_name=Some(READ.into());
        assert!(validate_change_ack(&packet,7).is_err());
        packet.header.target_job_name=Some(CHANGE.into());
        packet.header.jobid_target=None;
        assert!(validate_change_ack(&packet,7).is_err());
        packet.header.jobid_target=Some(41);
        packet.body=vec![0x12,0xff];
        assert!(validate_change_ack(&packet,7).is_err());
    }

    struct ConflictWire {
        kind:i32, reads:Mutex<VecDeque<Snapshot>>, ack:Packet,
        calls:Mutex<Vec<&'static str>>, live:AtomicBool,
        expire_after_write:bool, expire_after_get:bool,
    }

    impl ConflictWire {
        fn new(kind:i32,before:Snapshot,after:Snapshot)->Self {
            Self {kind,reads:Mutex::new(VecDeque::from([before,after])),ack:ack(7),
                calls:Mutex::new(Vec::new()),live:AtomicBool::new(true),
                expire_after_write:false,expire_after_get:false}
        }
    }

    impl StoreWire for ConflictWire {
        async fn read(&self,kind:i32)->Result<Snapshot,String>{
            assert_eq!(kind,self.kind);
            self.calls.lock().unwrap().push("read");
            let mut snapshots=self.reads.lock().unwrap();
            let snapshot=snapshots.pop_front().expect("unexpected extra GET");
            if snapshots.is_empty() && self.expire_after_get {self.live.store(false,Ordering::Relaxed);}
            Ok(snapshot)
        }
        async fn change(&self,req:&ChangeRequest)->Result<(),String>{
            self.calls.lock().unwrap().push("change");
            // Exact DLC field is changed; the other explicit flag and
            // unknown wire field are not synthesized, removed or rewritten.
            assert_eq!(req.queue_type,Some(self.kind));
            assert_eq!(req.settings.as_deref(),Some(&[0x70,1,0x68,0,0xa2,1,2,0xf0,0x09][..]));
            assert_eq!(req.settings_changed,Some(true));
            assert_eq!(req.rebuild_queue_if_stale,Some(false));
            if self.expire_after_write {self.live.store(false,Ordering::Relaxed);}
            validate_change_ack(&self.ack,7)
        }
    }

    // This is the same StoreWire exchange and the real cloned-command/single
    // reply capability used by the actor, without starting any transport.
    async fn receive_conflict(wire:&ConflictWire,kind:u8,change:Option<(u8,bool)>,region:DiscoveryQueueRegion)
        ->Result<DiscoveryPreferencesReadback,String>
    {
        let (sender,receiver)=oneshot::channel();
        let lease=std::sync::Arc::new(());
        let change=change.map(|(i,v)|displayed(kind,region,i,!v,v));
        let command=crate::Command::DiscoveryPreferences{owner:7,launch_epoch:9,kind,change,
            request:std::sync::Arc::downgrade(&lease),reply:crate::DiscoveryPreferencesReply::new(sender)};
        let clone=command.clone();
        let crate::Command::DiscoveryPreferences{reply,request,..}=command else {unreachable!()};
        let sender=reply.take().unwrap();
        let crate::Command::DiscoveryPreferences{reply,..}=clone else {unreachable!()};
        assert!(reply.take().is_none(),"clones can't duplicate the RPC or receipt");
        let current=||wire.live.load(Ordering::Relaxed)&&request.strong_count()!=0&&!sender.is_closed();
        let result=exchange(wire,Query::new(kind,change).unwrap(),&current).await;
        sender.send(result).unwrap();
        receiver.await.unwrap()
    }

    #[tokio::test]
    async fn w53_queue_preference_compound_wire_conflict_readback_is_independent() {
        let before=|country:&[&str]|Snapshot::from_wire(&settings_bytes(
            &[0x70,0,0x68,0,0xa2,1,2,0xf0,0x09],country)).unwrap();
        let after=|field:&[u8],country:&[&str]| {
            let mut raw=field.to_vec();
            raw.extend([0x68,1,0xa2,1,2,0xf0,0x09]);
            Snapshot::from_wire(&settings_bytes(&raw,country)).unwrap()
        };
        for kind in [0u8,3] {
            for (target,value,verification) in [
                (&[0x70,0][..],Some(false),Verification::Mismatch),
                (&[0x70,1][..],Some(true),Verification::Matched),
                (&[][..],None,Verification::Unverified),
                (&[0x70,1,0x70,0][..],None,Verification::Unverified),
                (&[0x70,0,0x70,0][..],None,Verification::Unverified),
            ] {
                let wire=ConflictWire::new(i32::from(kind),before(&["JP"]),after(target,&["jp"]));
                let read=receive_conflict(&wire,kind,Some((4,true)),jp()).await.unwrap();
                assert_eq!((read.verification,read.values[4],read.values[3]),(verification,value,Some(true)));
                assert!(read.matches_request(kind,Some((4,true))));
                assert!(!read.matches_request(3-kind,Some((4,true))));
                assert_eq!(&*wire.calls.lock().unwrap(),&["read","change","read"]);
                assert!(wire.reads.lock().unwrap().is_empty());

                // Retry is a new read, never another change or rebuild.
                let retry=ConflictWire::new(i32::from(kind),after(target,&["JP"]),before(&["JP"]));
                let read=receive_conflict(&retry,kind,None,jp()).await.unwrap();
                assert_eq!((read.verification,read.values[4]),(Verification::Read,value));
                assert_eq!(&*retry.calls.lock().unwrap(),&["read"]);
            }
            for (origin,next) in [(&["JP"][..],&["US"][..]),(&["JP"][..],&[][..]),
                (&[][..],&["JP"][..]),(&[][..],&[][..])] {
                let starting=before(origin);
                let region=starting.region;
                let wire=ConflictWire::new(i32::from(kind),starting,after(&[0x70,0],next));
                assert!(receive_conflict(&wire,kind,Some((4,true)),region).await.is_err());
                assert_eq!(&*wire.calls.lock().unwrap(),&["read","change","read"]);
            }
            for result in [None,Some(2)] {
                let mut wire=ConflictWire::new(i32::from(kind),before(&["JP"]),after(&[0x70,0],&["JP"]));
                wire.ack.header.eresult=result;
                assert!(receive_conflict(&wire,kind,Some((4,true)),jp()).await.is_err());
                assert_eq!(&*wire.calls.lock().unwrap(),&["read","change"]);
            }
            for after_write in [true,false] {
                let mut wire=ConflictWire::new(i32::from(kind),before(&["JP"]),after(&[0x70,0],&["JP"]));
                wire.expire_after_write=after_write;wire.expire_after_get=!after_write;
                assert!(receive_conflict(&wire,kind,Some((4,true)),jp()).await.is_err());
                let expected=if after_write{&["read","change"][..]}else{&["read","change","read"][..]};
                assert_eq!(wire.calls.lock().unwrap().as_slice(),expected);
            }
        }
    }

    #[tokio::test]
    async fn w53_discovery_write_rejects_region_drift_between_render_and_preflight() {
        fn snapshot(country: Option<&str>, field: &[u8]) -> Snapshot {
            let mut raw = field.to_vec();
            raw.extend([0x68, 0, 0xa2, 1, 2, 0xf0, 0x09]);
            Snapshot::from_wire(&settings_bytes(&raw, country.as_slice())).unwrap()
        }
        for kind in [0u8, 3] {
            let read = Query::new(kind, None).unwrap();
            for (origin, fresh, raw) in [
                (Some("US"), Some("JP"), &[0x70, 0][..]), // would write the wrong region
                (Some("US"), Some("JP"), &[0x70, 1][..]), // would falsely complete as a no-op
                (Some("US"), None, &[0x70, 0][..]),
                (None, Some("US"), &[0x70, 0][..]),
                (Some("US"), Some("us"), &[0x70, 1][..]), // already equal is nevertheless drift
                (Some("US"), Some("us"), &[][..]),
                (Some("US"), Some("us"), &[0x70, 0, 0x70, 0][..]),
                (None, None, &[0x70, 1][..]),
            ] {
                let wire=ConflictWire::new(i32::from(kind),snapshot(origin,&[0x70,0]),snapshot(fresh,raw));
                let shown=exchange(&wire,read,&|| true).await.unwrap();
                assert_eq!((shown.kind,shown.values[4],shown.verification),(kind,Some(false),Verification::Read));
                assert!(shown.bind_edit(3-kind,4,true).is_none());
                let edit=shown.bind_edit(kind,4,true).unwrap();
                assert!(Query::new(3-kind,Some(edit)).is_err());
                assert!(exchange(&wire,Query::new(kind,Some(edit)).unwrap(),&|| true).await.is_err(),
                    "stale preflight returned a completion: {kind} {origin:?} -> {fresh:?} {raw:?}");
                assert_eq!(&*wire.calls.lock().unwrap(),&["read","read"]); // no WRITE or implicit retry
                assert!(wire.reads.lock().unwrap().is_empty());
            }

            for (origin, fresh) in [(Some("jp"),Some("JP")), (None,None), (Some(""),None)] {
                let wire=ConflictWire::new(i32::from(kind),snapshot(origin,&[0x70,0]),snapshot(fresh,&[0x70,0]));
                wire.reads.lock().unwrap().push_back(snapshot(fresh,&[0x70,1]));
                let shown=exchange(&wire,read,&|| true).await.unwrap();
                let edit=shown.bind_edit(kind,4,true).unwrap();
                let verified=exchange(&wire,Query::new(kind,Some(edit)).unwrap(),&|| true).await.unwrap();
                assert_eq!((verified.region,verified.values[4],verified.verification),
                    (shown.region,Some(true),Verification::Matched));
                assert_eq!(&*wire.calls.lock().unwrap(),&["read","read","change","read"]);
            }
        }
    }

    struct PausedExchange {
        wire: ConflictWire,
        pause_on_ack: bool,
        gate: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    }

    impl PausedExchange {
        async fn pause(&self) {
            let (entered, resume) = self.gate.lock().unwrap().take().unwrap();
            entered.send(()).unwrap();
            resume.await.unwrap();
        }
    }

    impl StoreWire for PausedExchange {
        async fn read(&self, kind: i32) -> Result<Snapshot, String> {
            let result = self.wire.read(kind).await;
            let final_read = self.wire.reads.lock().unwrap().is_empty();
            if !self.pause_on_ack && final_read {
                self.pause().await;
            }
            result
        }

        async fn change(&self, req: &ChangeRequest) -> Result<(), String> {
            let result = self.wire.change(req).await;
            if self.pause_on_ack {
                self.pause().await;
            }
            result
        }
    }

    async fn poll_pending_once<F: Future>(mut future: std::pin::Pin<&mut F>) {
        std::future::poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        }).await;
    }

    #[tokio::test]
    async fn w53_discovery_late_write_receipt_cannot_cross_reopen_or_reconnect() {
        use std::{pin::pin, sync::Arc};
        let fresh_read = Query::new(0, None).unwrap();
        let write = Query::new(0, Some(displayed(0, jp(), 4, false, true))).unwrap();
        for reconnect in [false, true] {
            for old_ack_failed in [false, true] {
                let mut lane = QueueReadLane::default();
                let old_lane = lane.clone();
                let old_visit = Arc::new(());
                let (old_tx, old_rx) = oneshot::channel();
                let claim = crate::DiscoveryPreferencesReply::new(old_tx);
                let duplicate = claim.clone();
                let claimed = claim.take().unwrap();
                assert!(duplicate.take().is_none(), "a replay cannot start another write");

                let (entered, mut paused) = oneshot::channel();
                let (resume, wait) = oneshot::channel();
                let mut wire = ConflictWire::new(0,
                    settings(&[0x70, 0, 0x68, 0, 0xa2, 1, 2, 0xf0, 0x09]),
                    settings(&[0x70, 1, 0x68, 0]));
                if old_ack_failed {
                    wire.ack.header.eresult = Some(2);
                }
                let old_wire = PausedExchange {
                    wire, pause_on_ack: old_ack_failed, gate: Mutex::new(Some((entered, wait))),
                };
                let mut old_exchange = pin!(exchange_with_reply(
                    &old_wire, &old_lane, write, Arc::downgrade(&old_visit), claimed, || true,
                ));
                poll_pending_once(old_exchange.as_mut()).await;
                paused.try_recv().expect("old ACK or independent GET must be in flight");

                if reconnect {
                    lane.retire();
                    assert!(!old_lane.is_live());
                } else {
                    drop(old_visit);
                }
                // Keep the old receiver observable in this test; neither an
                // exact old match nor an old server error may be published.
                let new_visit = Arc::new(());
                let (new_tx, new_rx) = oneshot::channel();
                let new_wire = ConflictWire::new(0, settings(&[0x70, 0, 0x68, 1]), settings(&[]));
                let mut new_exchange = pin!(exchange_with_reply(
                    &new_wire, &lane, fresh_read, Arc::downgrade(&new_visit), new_tx, || true,
                ));
                if reconnect {
                    // A new transport has its own lane even before the old RPC returns.
                    new_exchange.as_mut().await;
                    assert_eq!(&*new_wire.calls.lock().unwrap(), &["read"]);
                } else {
                    // A same-transport reopen must not overtake an in-flight write.
                    poll_pending_once(new_exchange.as_mut()).await;
                    assert!(new_wire.calls.lock().unwrap().is_empty());
                }

                resume.send(()).unwrap();
                old_exchange.await;
                assert_eq!(old_rx.await.unwrap().unwrap_err(), EXPIRED);
                let expected = if old_ack_failed { &["read", "change"][..] } else { &["read", "change", "read"][..] };
                assert_eq!(old_wire.wire.calls.lock().unwrap().as_slice(), expected);
                if !reconnect {
                    new_exchange.await;
                }
                let receipt = new_rx.await.unwrap().unwrap();
                assert!(receipt.matches_request(0, None));
                assert_eq!((receipt.verification, receipt.values[4], receipt.values[3]),
                    (Verification::Read, Some(false), Some(true)));
                assert_eq!(&*new_wire.calls.lock().unwrap(), &["read"]);
            }
        }
    }

    #[tokio::test]
    async fn w53_queued_older_edit_cannot_replace_confirmed_filter() {
        use std::{pin::pin, sync::Arc};
        for kind in [0u8, 3] {
            for (stale_preflight, retire) in [(&[][..], false), (&[0x70, 1][..], false),
                (&[0x70, 0][..], true)]
            {
                let lane = QueueReadLane::default();
                let write = Query::new(kind, Some(displayed(kind, jp(), 4, false, true))).unwrap();
                let current_visit = Arc::new(());
                let (current_tx, current_rx) = oneshot::channel();
                let (entered, mut paused) = oneshot::channel();
                let (resume, wait) = oneshot::channel();
                let current_wire = PausedExchange {
                    wire: ConflictWire::new(i32::from(kind),
                        settings(&[0x70, 0, 0x68, 0, 0xa2, 1, 2, 0xf0, 0x09]),
                        settings(&[0x70, 1, 0x68, 0])),
                    pause_on_ack: true, gate: Mutex::new(Some((entered, wait))),
                };
                let mut current = pin!(exchange_with_reply(
                    &current_wire, &lane, write, Arc::downgrade(&current_visit), current_tx, || true,
                ));
                poll_pending_once(current.as_mut()).await;
                paused.try_recv().expect("the current write is holding the queue lane");

                // Another edit bound to the previously displayed value cannot
                // overtake the current save, even with the same queue and intent.
                let old_visit = Arc::new(());
                let (old_tx, old_rx) = oneshot::channel();
                let old_wire = ConflictWire::new(i32::from(kind),
                    settings(stale_preflight), settings(&[]));
                let mut old = pin!(exchange_with_reply(
                    &old_wire, &lane, write, Arc::downgrade(&old_visit), old_tx, || true,
                ));
                poll_pending_once(old.as_mut()).await;
                assert!(old_wire.calls.lock().unwrap().is_empty());
                let _keep_old_visit = if retire { drop(old_visit); None } else { Some(old_visit) };

                resume.send(()).unwrap();
                current.await;
                let saved = current_rx.await.unwrap().unwrap();
                assert!(saved.matches_request(kind, Some((4, true))));
                assert_eq!((saved.verification, saved.values[4]), (Verification::Matched, Some(true)));
                assert_eq!(&*current_wire.wire.calls.lock().unwrap(), &["read", "change", "read"]);

                old.await;
                let error = old_rx.await.unwrap().unwrap_err();
                if retire {
                    assert_eq!(error, EXPIRED);
                    assert!(old_wire.calls.lock().unwrap().is_empty());
                } else {
                    // Empty or now-equal preflight cannot replace the confirmed
                    // value with Unknown or report a successful replay/no-op.
                    assert_eq!(&*old_wire.calls.lock().unwrap(), &["read"]);
                }
            }
        }
    }


    #[tokio::test]
    async fn m48u_failed_confirmation_releases_next_edit_without_reusing_stale_settings() {
        use std::{pin::pin, sync::Arc};

        struct Wire {
            kind: i32,
            answers: Mutex<VecDeque<Result<Snapshot, String>>>,
            requests: Mutex<Vec<Vec<u8>>>,
            calls: Mutex<Vec<&'static str>>,
            after_write: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
        }

        impl StoreWire for Wire {
            async fn read(&self, kind: i32) -> Result<Snapshot, String> {
                assert_eq!(kind, self.kind);
                self.calls.lock().unwrap().push("read");
                let gate = if self.requests.lock().unwrap().is_empty() {
                    None
                } else {
                    self.after_write.lock().unwrap().take()
                };
                if let Some((entered, resume)) = gate {
                    entered.send(()).unwrap();
                    resume.await.unwrap();
                }
                self.answers.lock().unwrap().pop_front().expect("unexpected GET")
            }

            async fn change(&self, req: &ChangeRequest) -> Result<(), String> {
                self.calls.lock().unwrap().push("change");
                assert_eq!(req.queue_type, Some(self.kind));
                assert_eq!(req.country_code.as_deref(), Some("JP"));
                assert_eq!(req.settings_changed, Some(true));
                assert_eq!(req.rebuild_queue_if_stale, Some(false));
                self.requests.lock().unwrap().push(req.settings.clone().unwrap());
                validate_change_ack(&ack(7), 7)
            }
        }

        for kind in [0u8, 3] {
            let lane = QueueReadLane::default();
            let visit = Arc::new(());
            let (entered, mut paused) = oneshot::channel();
            let (resume, wait) = oneshot::channel();
            let (first_tx, first_rx) = oneshot::channel();
            let (next_tx, mut next_rx) = oneshot::channel();

            // Both clicks come from the last independently read JP snapshot.
            let first_preflight = [0x70, 0, 0x68, 0, 0x50, 42, 0xa2, 1, 1, 5];
            let first_request = [0x70, 1, 0x68, 0, 0x50, 42, 0xa2, 1, 1, 5];
            let shown = Query::new(kind, None).unwrap()
                .readback(&settings(&first_preflight), Verification::Read);
            let first = Query::new(kind, shown.bind_edit(kind, 4, true)).unwrap();
            let next = Query::new(kind, shown.bind_edit(kind, 3, true)).unwrap();
            let first_wire = Wire {
                kind: i32::from(kind),
                answers: Mutex::new(VecDeque::from([
                    Ok(settings(&first_preflight)),
                    Err("synthetic post-write GET failure".into()),
                ])),
                requests: Mutex::new(Vec::new()),
                calls: Mutex::new(Vec::new()),
                after_write: Mutex::new(Some((entered, wait))),
            };
            // The first ACK did not establish what was saved. The next
            // independent preflight reports the applied DLC value, a changed
            // server-side excluded tag, and a new opaque preference byte.
            let next_preflight = [0x70, 1, 0x68, 0, 0x50, 7, 0xa2, 1, 1, 9];
            let next_request = [0x70, 1, 0x68, 1, 0x50, 7, 0xa2, 1, 1, 9];
            let next_wire = Wire {
                kind: i32::from(kind),
                answers: Mutex::new(VecDeque::from([
                    Ok(settings(&next_preflight)), Ok(settings(&next_request)),
                ])),
                requests: Mutex::new(Vec::new()),
                calls: Mutex::new(Vec::new()),
                after_write: Mutex::new(None),
            };
            let mut first_pending = pin!(exchange_with_reply(
                &first_wire, &lane, first, Arc::downgrade(&visit), first_tx, || true,
            ));
            poll_pending_once(first_pending.as_mut()).await;
            paused.try_recv().expect("the separate confirming GET is in flight");
            let mut next_pending = pin!(exchange_with_reply(
                &next_wire, &lane, next, Arc::downgrade(&visit), next_tx, || true,
            ));
            poll_pending_once(next_pending.as_mut()).await;
            assert!(next_wire.calls.lock().unwrap().is_empty());
            assert!(matches!(next_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)));

            resume.send(()).unwrap();
            first_pending.await;
            assert_eq!(first_rx.await.unwrap().unwrap_err(), "synthetic post-write GET failure");
            next_pending.await;
            let readback = next_rx.await.unwrap().unwrap();
            assert!(readback.matches_request(kind, Some((3, true))));
            assert!(!readback.matches_request(kind, Some((4, true))));
            assert_eq!((readback.verification, readback.values[3], readback.values[4]),
                (Verification::Matched, Some(true), Some(true)));
            for (wire, req) in [(&first_wire, first_request), (&next_wire, next_request)] {
                assert_eq!(wire.calls.lock().unwrap().as_slice(), &["read", "change", "read"]);
                assert_eq!(wire.requests.lock().unwrap().as_slice(), &[req.to_vec()]);
                assert!(wire.answers.lock().unwrap().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn expired_preflight_cannot_send_or_publish() {
        let query = Query::new(0, Some(displayed(0, jp(), 0, false, true))).unwrap();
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
