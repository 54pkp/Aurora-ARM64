//! Exact authenticated Get/SetCommunityPreferences scoped CM requests.
//! Decode just two user-facing fields. Keep other nested wire fields opaque
//! for one explicit edit; never implicitly load words, log or persist payloads.
use crate::chat_policy::{Admission, ChatFilterSetting, ChatPolicyEdit, ChatPolicyField, ChatPolicyFailure,
    ChatPolicyRequest, ChatPolicyStatus, ChatPolicyValues, Clock, ConfirmedEdit, Lane};
use model::SteamId;
use net::{Connection, Packet, emsg, eresult};
use prost::encoding::{self, WireType, DecodeContext};
use std::time::Duration;
use sha1::{Sha1,Digest};

const READ: &str = "Player.GetCommunityPreferences#1";
const WRITE: &str = "Player.SetCommunityPreferences#1";

// Proto2 CPlayer_SetCommunityPreferences_Request tag1 is precisely this
// length-delimited CPlayer_CommunityPreferences message. Preserve the fresh
// nested bytes instead of reconstructing known defaults / losing unknowns.
#[derive(Clone, PartialEq, prost::Message)]
struct SetPreferencesWire {
    #[prost(bytes="vec", tag="1")]
    preferences: Vec<u8>,
}
const MAX_BODY: usize = 64 * 1024;

fn invalid() -> ChatPolicyStatus { ChatPolicyStatus::Failed(ChatPolicyFailure::InvalidReply) }

fn take_message<'a>(rest: &mut &'a [u8], ty: WireType) -> Result<&'a [u8], ChatPolicyStatus> {
    if ty != WireType::LengthDelimited { return Err(invalid()); }
    let size = encoding::decode_varint(rest).map_err(|_| invalid())?;
    let len = usize::try_from(size).map_err(|_| invalid())?;
    if len > rest.len() { return Err(invalid()); }
    let input = *rest;
    let (body, tail) = input.split_at(len);
    *rest = tail;
    Ok(body)
}

fn preferences_body(mut body: &[u8]) -> Result<Option<&[u8]>, ChatPolicyStatus> {
    if body.len() > MAX_BODY { return Err(invalid()); }
    // Response tag1 preferences, tag2 descriptors intentionally skipped.
    let mut preferences = None;
    while !body.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut body).map_err(|_| invalid())?;
        if tag == 1 {
            if preferences.is_some() { return Err(invalid()); }
            preferences = Some(take_message(&mut body, ty)?);
        } else {
            encoding::skip_field(ty, tag, &mut body, DecodeContext::default()).map_err(|_| invalid())?;
        }
    }
    Ok(preferences)
}

fn decode_preferences(body: &[u8]) -> Result<ChatPolicyStatus, ChatPolicyStatus> {
    let Some(body) = preferences_body(body)? else { return Ok(ChatPolicyStatus::MissingPreferences); };
    decode_fields(body).map(ChatPolicyStatus::Reported)
}

fn decode_fields(mut body: &[u8]) -> Result<ChatPolicyValues, ChatPolicyStatus> {
    let mut mode = ChatPolicyField::Missing;
    let mut ignore = ChatPolicyField::Missing;
    let mut seen_mode = false;
    let mut seen_ignore = false;
    // proto2 optional setting tag5, ignore_friends tag6. Missing is never
    // the proto default (opted-out/true), duplicates never last-value-wins.
    while !body.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut body).map_err(|_| invalid())?;
        if matches!(tag, 5 | 6) {
            if ty != WireType::Varint { return Err(invalid()); }
            let value = encoding::decode_varint(&mut body).map_err(|_| invalid())?;
            if tag == 5 {
                mode = if seen_mode { ChatPolicyField::Unrecognized } else { match value {
                    0 => ChatPolicyField::Value(ChatFilterSetting::SteamLabOptedOut),
                    1 => ChatPolicyField::Value(ChatFilterSetting::Enabled),
                    2 => ChatPolicyField::Value(ChatFilterSetting::EnabledAllowProfanity),
                    3 => ChatPolicyField::Value(ChatFilterSetting::Disabled),
                    _ => ChatPolicyField::Unrecognized,
                }};
                seen_mode = true;
            } else {
                ignore = if seen_ignore { ChatPolicyField::Unrecognized } else { match value {
                    0 => ChatPolicyField::Value(false),
                    1 => ChatPolicyField::Value(true),
                    _ => ChatPolicyField::Unrecognized,
                }};
                seen_ignore = true;
            }
        } else {
            // The incoming unknown fields remain opaque and are not retained.
            encoding::skip_field(ty, tag, &mut body, DecodeContext::default()).map_err(|_| invalid())?;
        }
    }
    Ok(ChatPolicyValues { text_filter_setting: mode, ignore_friends: ignore })
}

fn changed() -> ChatPolicyStatus { ChatPolicyStatus::Failed(ChatPolicyFailure::Changed) }
fn unconfirmed() -> ChatPolicyStatus { ChatPolicyStatus::Failed(ChatPolicyFailure::Unconfirmed) }

fn edit_tag(edit: ChatPolicyEdit) -> (u32,u8) {
    match edit {
        ChatPolicyEdit::Mode(mode) => (5,match mode {
            ChatFilterSetting::SteamLabOptedOut => 0, ChatFilterSetting::Enabled => 1,
            ChatFilterSetting::EnabledAllowProfanity => 2, ChatFilterSetting::Disabled => 3,
        }),
        ChatPolicyEdit::ExcludeFriends(value) => (6,u8::from(value)),
    }
}

/// Validate scalar presence/ambiguity and keep exact wire spans. Unknown
/// fields stay opaque; do not reconstruct defaults or copy descriptor tag2
/// from the enclosing Get response. Known nonedited metadata is never edited.
fn spans(mut body: &[u8]) -> Result<Vec<(u32,&[u8])>, ChatPolicyStatus> {
    let mut out = Vec::new();
    let mut known = [false;5];
    while !body.is_empty() {
        let prior = body;
        let (tag, ty) = encoding::decode_key(&mut body).map_err(|_| invalid())?;
        if (3..=7).contains(&tag) {
            let seen = &mut known[(tag-3) as usize];
            if *seen || ty != WireType::Varint { return Err(invalid()); }
            *seen = true;
            let n = encoding::decode_varint(&mut body).map_err(|_| invalid())?;
            if n > u64::from(u32::MAX) || (matches!(tag,4|6) && n>1) { return Err(invalid()); }
        } else {
            encoding::skip_field(ty,tag,&mut body,DecodeContext::default()).map_err(|_| invalid())?;
        }
        // Only bounded fresh response bytes; no raw data retained in actor/UI.
        out.push((tag,&prior[..prior.len()-body.len()]));
    }
    Ok(out)
}

// Private ephemeral equality witness, not an authentication credential.
// Raw preference wire bytes are not retained beyond the actor GET/SET/GET.
fn wire_witness(body:&[u8])->Option<[u8;20]> {
    spans(body).ok()?;
    let values=decode_fields(body).ok()?;
    if !matches!(values.text_filter_setting,ChatPolicyField::Value(_))
        || !matches!(values.ignore_friends,ChatPolicyField::Value(_)){return None;}
    Some(Sha1::digest(body).into())
}
fn edit_message(body:&[u8], prior:ChatPolicyValues, edit:ChatPolicyEdit)
    -> Result<Vec<u8>,ChatPolicyStatus> {
    if decode_fields(body)? != prior || edit.desired(prior).is_none() { return Err(changed()); }
    let (selected,value)=edit_tag(edit);
    let mut result=Vec::with_capacity(body.len());
    let mut found=false;
    for (tag,raw) in spans(body)? {
        if tag==selected {
            if found { return Err(invalid()); }
            found=true;
            result.extend([(tag as u8)<<3,value]);
        } else { result.extend_from_slice(raw); }
    }
    if !found { return Err(changed()); }
    Ok(result)
}

/// A true post-Set GET must confirm the intended value and retain every
/// untouched field. Server-managed timestamp_updated (tag3) may advance;
/// a concurrent changeset, unfamiliar reserialization or other ambiguity
/// requires explicit refresh, not a second Set.
fn matches_readback(before:&[u8], after:&[u8], prior:ChatPolicyValues, edit:ChatPolicyEdit)
    -> bool {
    let Some(expected)=edit.desired(prior) else { return false; };
    let (selected,_)=edit_tag(edit);
    if decode_fields(after)!=Ok(expected) {return false;}
    let (Ok(mut a),Ok(mut b))=(spans(before),spans(after)) else{return false;};
    a.retain(|(tag,_)|*tag!=selected && *tag!=3);
    b.retain(|(tag,_)|*tag!=selected && *tag!=3);
    a.sort_unstable();b.sort_unstable();
    a==b
}

fn live(conn: &Connection, owner: SteamId) -> bool {
    owner != 0 && conn.steam_id() == owner && conn.is_logged_on() && !conn.is_closed()
}
fn classify_code(code: i32) -> ChatPolicyStatus {
    match code {
        eresult::ACCESS_DENIED | eresult::ACCOUNT_LOGON_DENIED => ChatPolicyStatus::Restricted,
        eresult::EXPIRED | eresult::LOGGED_IN_ELSEWHERE | eresult::LOGON_SESSION_REPLACED => ChatPolicyStatus::SessionChanged,
        eresult::RATE_LIMIT_EXCEEDED | eresult::LOGIN_THROTTLED => ChatPolicyStatus::Failed(ChatPolicyFailure::RateLimited),
        _ => ChatPolicyStatus::Failed(ChatPolicyFailure::ServerRejected),
    }
}
fn classify_transport(error: net::Error) -> ChatPolicyStatus {
    match error {
        net::Error::Timeout => ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout),
        net::Error::Disconnected => ChatPolicyStatus::Offline,
        net::Error::EResult(code, _) => classify_code(code),
        _ => ChatPolicyStatus::Failed(ChatPolicyFailure::Transport),
    }
}
fn reply_status(packet: &Packet, owner: SteamId) -> ChatPolicyStatus {
    if packet.header.steamid.is_some_and(|id| id != 0 && id != owner) {
        return ChatPolicyStatus::SessionChanged;
    }
    if packet.emsg != emsg::SERVICE_METHOD_RESPONSE { return invalid(); }
    let Some(code) = packet.header.eresult else { return invalid(); };
    if code != eresult::OK { return classify_code(code); }
    decode_preferences(&packet.body).unwrap_or_else(|status| status)
}
fn set_reply(packet:&Packet,owner:SteamId)->Result<(),ChatPolicyStatus>{
    if packet.header.steamid.is_some_and(|id|id!=0&&id!=owner) { return Err(ChatPolicyStatus::SessionChanged); }
    if packet.emsg!=emsg::SERVICE_METHOD_RESPONSE {return Err(unconfirmed());}
    match packet.header.eresult {
        Some(code) if code==eresult::OK && packet.body.is_empty()=>Ok(()),
        Some(code) if code!=eresult::OK=>Err(classify_code(code)),
        _=>Err(unconfirmed()),
    }
}
async fn get_packet(conn:&Connection,owner:SteamId)->Result<Packet,ChatPolicyStatus>{
    let header=proto::CMsgProtoBufHeader{target_job_name:Some(READ.into()),steamid:Some(owner),..Default::default()};
    conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,&proto::CPlayerGetCommunityPreferencesRequest::default())
        .await.map_err(classify_transport)
}
async fn perform_edit(conn:&Connection,owner:SteamId,request:&ChatPolicyRequest,
    admission:&Admission,reply:&crate::chat_policy::Tx,confirmed:&ConfirmedEdit,started:&mut bool)
    -> Result<(ChatPolicyStatus,[u8;20]),ChatPolicyStatus> {
    let authority=||current(request,admission,conn)&&!reply.is_closed();
    if !authority() || !Clock::now().fresh(confirmed.observed,crate::chat_policy::READBACK_TTL) {
        return Err(changed());
    }
    let before=get_packet(conn,owner).await?;
    let ChatPolicyStatus::Reported(actual)=reply_status(&before,owner) else {
        return Err(reply_status(&before,owner));
    };
    if actual!=confirmed.prior || !authority() ||
        !Clock::now().fresh(confirmed.observed,crate::chat_policy::READBACK_TTL) {return Err(changed());}
    let nested=preferences_body(&before.body)?.ok_or_else(changed)?;
    let Some(observed_wire)=wire_witness(nested) else{return Err(changed());};
    if !confirmed.admission.same_wire(observed_wire){return Err(changed());}
    let payload=edit_message(nested,confirmed.prior,confirmed.edit)?;
    // No CAS contract exists on the remote service. This fresh compare and
    // original actor authority fence narrows the external-write window;
    // never retry, never imply an atomic cross-device update.
    if !authority() {return Err(changed());}
    let header=proto::CMsgProtoBufHeader{target_job_name:Some(WRITE.into()),steamid:Some(owner),..Default::default()};
    *started=true;
    let result=conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,&SetPreferencesWire{preferences:payload})
        .await.map_err(|e|match e {net::Error::EResult(code,_)=>classify_code(code),_=>unconfirmed()})?;
    set_reply(&result,owner)?;
    if !authority() {return Err(unconfirmed());}
    let after=get_packet(conn,owner).await.map_err(|_|unconfirmed())?;
    if !authority(){return Err(unconfirmed());}
    let status=reply_status(&after,owner);
    let Some(new)=preferences_body(&after.body).ok().flatten() else{return Err(unconfirmed());};
    if !matches!(status,ChatPolicyStatus::Reported(_)) ||
        !matches_readback(nested,new,confirmed.prior,confirmed.edit){return Err(unconfirmed());}
    Ok((status,wire_witness(new).ok_or_else(unconfirmed)?))
}
fn current(request: &ChatPolicyRequest, admission: &Admission, conn: &Connection) -> bool {
    request.current(Clock::now()) && admission.current() && live(conn, request.ticket.scope.owner)
}

pub(super) fn submit(conn: Connection, lane: &Lane, request: ChatPolicyRequest,
    owner: SteamId, epoch: u64, online: bool, allowed: bool) {
    let Some(reply) = request.claim() else { return; };
    let scope = request.ticket.scope;
    let rejection = if !scope.valid() || scope.owner != owner || scope.login_epoch != epoch {
        Some(ChatPolicyStatus::SessionChanged)
    } else if !allowed { Some(ChatPolicyStatus::Restricted) }
    else if !online || !live(&conn, owner) { Some(ChatPolicyStatus::Offline) }
    else if !request.current(Clock::now()) || reply.is_closed() { Some(ChatPolicyStatus::Expired) }
    else { None };
    if let Some(status) = rejection { request.finish(reply, status, None); return; }
    let permit = if let Some(confirmed)=request.edit.as_ref() {
        if !Clock::now().fresh(confirmed.observed,crate::chat_policy::READBACK_TTL) {
            request.finish(reply,changed(),None); return;
        }
        lane.admit_edit(&confirmed.admission,&request.wake)
    } else {lane.admit(&request.wake)};
    let Some(permit) = permit else {
        request.finish(reply, if request.edit.is_some(){changed()}else{ChatPolicyStatus::Busy}, None);
        return;
    };
    tokio::spawn(async move {
        let mut admission = permit.admission.clone();
        let mut wire=None;
        let remaining = Clock::now().remaining(request.started, crate::chat_policy::REQUEST_TTL);
        let status = if !current(&request, &admission, &conn) || reply.is_closed() || remaining.is_none() {
            ChatPolicyStatus::Expired
        } else {
            // Include time queued before the worker starts in the finite request lifetime.
            let budget = remaining.unwrap().min(Duration::from_secs(12));
            if let Some(confirmed)=request.edit.as_ref() {
                let mut started=false;
                let result=tokio::time::timeout(budget,perform_edit(&conn,owner,&request,&admission,&reply,confirmed,&mut started)).await;
                match result {
                    Ok(Ok((status,fresh_wire)))=>{wire=Some(fresh_wire);status},
                    Ok(Err(status))=>status,
                    Err(_) if started=>unconfirmed(),
                    Err(_)=>ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout),
                }
            }else{
                let result=tokio::time::timeout(budget,get_packet(&conn,owner)).await;
                if !current(&request,&admission,&conn)||reply.is_closed(){ChatPolicyStatus::Expired}
                else{match result {
                    Ok(Ok(packet))=>{
                        let status=reply_status(&packet,owner);
                        if matches!(status,ChatPolicyStatus::Reported(_)){
                            wire=preferences_body(&packet.body).ok().flatten().and_then(wire_witness);
                        }
                        status
                    },
                    Ok(Err(status))=>status,
                    Err(_)=>ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout),
                }}
            }
        };
        // Even an invalidated result may never be adopted by the view;
        // the admission travels with it until the exact visit drops it.
        // Release flight ownership before waking the view. If another
        // observation or notification wins now, its generation fences this result.
        admission.set_readback(request.connection,wire);
        drop(permit);
        request.finish(reply, status, Some(admission));
    });
}

/// The existing PlayerClient protocol notification is only an invalidation
/// hint on the authenticated current transport. Never read its preferences
/// or the separate custom words, and never automatically requery.
pub(super) fn changed_hint(packet: &Packet, owner: SteamId) -> bool {
    owner != 0 && packet.emsg == emsg::SERVICE_METHOD
        && matches!(packet.header.target_job_name(),
            "PlayerClient.NotifyCommunityPreferencesChanged#1" | "PlayerClient.NotifyCommunityPreferencesChanged")
        && packet.header.steamid.is_none_or(|id| id == 0 || id == owner)
}


const READ_WORDS: &str = "Player.GetTextFilterWords#1";
const MAX_WORD_COUNT: usize = 4096;

/// The GET response and notification both wrap CPlayer_TextFilterWords in
/// optional tag 1. Validate UTF-8, field presence, bounds and the single
/// revision, without copying private strings on a notification.
fn decode_word_envelope(body: &[u8], keep: bool) -> crate::chat_policy::WordsResult {
    let Some(mut nested) = preferences_body(body)? else { return Ok(None); };
    let mut out = crate::chat_policy::TextFilterWords { banned: Vec::new(), clean: Vec::new(), revision: None };
    let mut count = 0;
    while !nested.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut nested).map_err(|_| invalid())?;
        match tag {
            1 | 2 => {
                let entry = std::str::from_utf8(take_message(&mut nested, ty)?).map_err(|_| invalid())?;
                count += 1;
                if count > MAX_WORD_COUNT { return Err(invalid()); }
                if keep { (if tag == 1 { &mut out.banned } else { &mut out.clean }).push(entry.to_owned()); }
            }
            3 => {
                if ty != WireType::Varint || out.revision.is_some() { return Err(invalid()); }
                out.revision = Some(u32::try_from(encoding::decode_varint(&mut nested).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?);
            }
            _ => encoding::skip_field(ty, tag, &mut nested, DecodeContext::default()).map_err(|_| invalid())?,
        }
    }
    Ok(Some(out))
}

fn words_reply(packet: &Packet, owner: SteamId, expected: Option<u32>) -> crate::chat_policy::WordsResult {
    if owner == 0 || packet.header.steamid.is_some_and(|id| id != 0 && id != owner) {
        return Err(ChatPolicyStatus::SessionChanged);
    }
    if packet.emsg != emsg::SERVICE_METHOD_RESPONSE || !matches!(packet.header.target_job_name(), "" | READ_WORDS) { return Err(invalid()); }
    let code = packet.header.eresult.ok_or_else(invalid)?;
    if code != eresult::OK { return Err(classify_code(code)); }
    let result = decode_word_envelope(&packet.body, true)?;
    if expected.is_some() && result.as_ref().and_then(|w| w.revision) != expected { return Err(changed()); }
    Ok(result)
}

/// Identity comes from the authenticated actor, never from the words or
/// revision in a packet. Replacement connections cannot inherit old hints.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct WordsSource {
    pub owner: SteamId,
    pub login_epoch: u64,
    pub generation: u64,
}
impl WordsSource {
    fn valid(self) -> bool { self.owner != 0 && self.login_epoch != 0 }
    fn matches(self, request: &crate::chat_policy::TextFilterWordsRequest) -> bool {
        self.valid() && request.ticket.scope.owner == self.owner &&
        request.ticket.scope.login_epoch == self.login_epoch
    }
}

/// Words never enter the separate, editable community-preferences lane.
#[derive(Default)]
pub(super) struct WordsLane {
    reads: Lane,
    source: Option<WordsSource>,
    next_expected_revision: Option<u32>,
}
impl WordsLane {
    pub(super) fn retire(&mut self) {
        self.reads.retire(); self.source = None; self.next_expected_revision = None;
    }
    /// Called only with a currently authenticated, permitted source.
    pub(super) fn notice(&mut self, packet: &Packet, source: WordsSource) -> bool {
        if !source.valid() || self.source.is_some_and(|bound| bound != source)
            || packet.emsg != emsg::SERVICE_METHOD
            || packet.header.steamid.is_some_and(|id| id != 0 && id != source.owner)
            || !matches!(packet.header.target_job_name(), "PlayerClient.NotifyTextFilterWordsChanged#1"
                | "PlayerClient.NotifyTextFilterWordsChanged") { return false; }
        self.source = Some(source);
        // A hint only invalidates; never copy its strings or requery.
        // Malformed authenticated hints also retire old words.
        self.next_expected_revision = decode_word_envelope(&packet.body, false)
            .ok().flatten().and_then(|w| w.revision);
        self.reads.changed();
        true
    }
    /// Single-use sink for an explicit read. Does not open any transport.
    pub(super) fn open_receipt(&mut self, request: crate::chat_policy::TextFilterWordsRequest,
        source: WordsSource, online: bool, allowed: bool) -> Option<WordsReceipt> {
        let tx = request.claim()?;
        let reason = if !source.matches(&request) { Some(ChatPolicyStatus::SessionChanged) }
        else if !allowed { Some(ChatPolicyStatus::Restricted) }
        else if !online { Some(ChatPolicyStatus::Offline) }
        else if !request.current(Clock::now()) || tx.is_closed() { Some(ChatPolicyStatus::Expired) }
        else { None };
        if let Some(s) = reason { request.finish(tx, Err(s), None); return None; }
        if self.source.is_some_and(|old| old != source) { self.retire(); }
        self.source = Some(source);
        let Some(permit) = self.reads.admit(&request.wake) else {
            request.finish(tx, Err(ChatPolicyStatus::Busy), None); return None;
        };
        Some(WordsReceipt { request, tx, permit, source, expected: self.next_expected_revision })
    }
}
/// The caller must supply the packet returned by this read's own waiter.
pub(super) struct WordsReceipt {
    request: crate::chat_policy::TextFilterWordsRequest,
    tx: crate::chat_policy::WordsTx,
    permit: crate::chat_policy::Permit,
    source: WordsSource,
    expected: Option<u32>,
}
impl WordsReceipt {
    pub(super) fn not_dispatched(self) {
        let Self { request, tx, permit, .. } = self;
        drop(permit);
        request.not_dispatched(tx);
    }
    pub(super) fn complete(self, packet: &Packet, source: WordsSource, online: bool, allowed: bool) {
        let Self { request, tx, permit, source: opened, expected } = self;
        let result = if source != opened || !source.matches(&request) { Err(ChatPolicyStatus::SessionChanged) }
        else if !allowed { Err(ChatPolicyStatus::Restricted) }
        else if !online { Err(ChatPolicyStatus::Offline) }
        else if !request.current(Clock::now()) || !permit.admission.current() || tx.is_closed() {
            Err(ChatPolicyStatus::Expired)
        } else { words_reply(packet, source.owner, expected) };
        let admission = permit.admission.clone();
        drop(permit);
        request.finish(tx, result, Some(admission));
    }
}

#[cfg(test)]
mod text_words_wire_tests {
    use super::*;
    use proto::Message;
    fn packet(words: Option<proto::CPlayerTextFilterWords>) -> Packet {
        Packet { emsg: emsg::SERVICE_METHOD_RESPONSE, header: proto::CMsgProtoBufHeader {
            steamid: Some(7), eresult: Some(eresult::OK), ..Default::default()
        }, body: proto::CPlayerGetTextFilterWordsResponse { words }.encode_to_vec() }
    }
    #[test]
    fn m42i_words_real_wire_filters_have_separate_lists_and_opaque_revision() {
        let words = proto::CPlayerTextFilterWords {
            text_filter_custom_banned_words: vec!["one".into(), "二".into()],
            text_filter_custom_clean_words: vec!["two".into()],
            text_filter_words_revision: Some(0),
        };
        let p = packet(Some(words));
        let read = words_reply(&p, 7, Some(0)).unwrap().unwrap();
        assert_eq!(read.banned(), ["one", "二"]); assert_eq!(read.clean(), ["two"]);
        assert_eq!(read.revision(), Some(0)); assert_eq!(format!("{read:?}"), "TextFilterWords(<private>)");
        assert!(matches!(words_reply(&p, 8, None), Err(ChatPolicyStatus::SessionChanged)));
        assert!(matches!(words_reply(&p, 7, Some(3)), Err(ChatPolicyStatus::Failed(ChatPolicyFailure::Changed))));
        assert!(words_reply(&packet(None), 7, None).unwrap().is_none());
        let empty = words_reply(&packet(Some(Default::default())), 7, None).unwrap().unwrap();
        assert!(empty.banned().is_empty() && empty.clean().is_empty() && empty.revision().is_none());
        for bad in [&[10, 3, 10, 1, 255][..], &[10,4,24,1,24,2], &[10,0,10,0], &[10,2,8,1]] {
            assert!(decode_word_envelope(bad, true).is_err());
        }
        let mut oversized = vec![]; oversized.resize(MAX_BODY + 1, 0);
        assert!(decode_word_envelope(&oversized, true).is_err());
    }
    #[test]
    fn m42i_words_notice_retires_only_its_own_authenticated_lane() {
        let mut lane = WordsLane::default();
        let pref_lane = Lane::default();
        let src = WordsSource { owner: 7, login_epoch: 9, generation: 31 };
        let wake: std::sync::Arc<crate::chat_policy::Wake> = std::sync::Arc::new(|| {});
        let permit = lane.reads.admit(&wake).unwrap();
        let pref = pref_lane.admit(&wake).unwrap();
        let msg = proto::CPlayerTextFilterWordsChangedNotification { words: Some(proto::CPlayerTextFilterWords {
            text_filter_custom_banned_words: vec!["example".into()], text_filter_words_revision: Some(4),
            ..Default::default() }) };
        let mut p = Packet { emsg: emsg::SERVICE_METHOD, header: proto::CMsgProtoBufHeader {
            steamid: Some(7), target_job_name: Some("PlayerClient.NotifyTextFilterWordsChanged#1".into()),
            ..Default::default() }, body: msg.encode_to_vec() };
        assert!(!lane.notice(&p, WordsSource { owner: 8, ..src })); assert!(permit.admission.current());
        assert!(lane.notice(&p, src)); assert!(!permit.admission.current());
        assert_eq!(lane.next_expected_revision, Some(4));
        assert!(pref.admission.current());
        let words = decode_word_envelope(&p.body, false).unwrap().unwrap();
        assert!(words.banned().is_empty() && words.clean().is_empty());
        drop(permit);
        p.body = vec![255];
        let next = lane.reads.admit(&wake).unwrap();
        assert!(lane.notice(&p, src)); assert!(!next.admission.current());
        assert_eq!(lane.next_expected_revision, None);
        lane.retire(); assert!(pref.admission.current());
    }
    #[test]
    fn m42i_words_explicit_read_rejects_late_receipts_and_account_or_connection_switch() {
        use crate::chat_policy::{ChatPolicyScope, TextFilterWordsStatus as W, TextFilterWordsVisit};
        let scope = ChatPolicyScope::new(7, 9, 11).unwrap();
        let mut s = crate::State::default();
        let login = |s: &mut crate::State, owner, epoch| {
            s.apply(&crate::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            s.apply(&crate::Event::LaunchEpoch { owner, epoch });
            s.apply(&crate::Event::Link(crate::Link::Online));
        };
        s.apply(&crate::Event::ConnectingScoped { attempt: 13 });
        login(&mut s, 7, 9);
        assert_eq!(s.connection_attempt, None);
        assert_eq!(s.store_preferences_connection(), Some(13));
        let mut visit = TextFilterWordsVisit::new(scope).unwrap();
        let mut lane = WordsLane::default();
        let src = WordsSource { owner:7, login_epoch:9, generation:31 };
        let wake: std::sync::Arc<crate::chat_policy::Wake> = std::sync::Arc::new(|| {});
        let p = packet(Some(proto::CPlayerTextFilterWords {
            text_filter_custom_clean_words: vec!["safe fixture".into()], text_filter_words_revision: Some(7),
            ..Default::default() }));
        assert_eq!(visit.status(&s), W::NotRequested);
        let req = visit.begin(&s, wake.clone()).unwrap(); let duplicate = req.clone();
        let rx = lane.open_receipt(req, src, true, true).unwrap();
        assert!(lane.open_receipt(duplicate, src, true, true).is_none());
        assert!(visit.begin(&s, wake.clone()).is_none());
        rx.complete(&p, src, true, true);
        assert_eq!(visit.words(&s).unwrap().revision(), Some(7));
        let mut notice = Packet { emsg: emsg::SERVICE_METHOD, header: proto::CMsgProtoBufHeader {
            steamid: Some(7), target_job_name: Some("PlayerClient.NotifyTextFilterWordsChanged#1".into()),
            ..Default::default() }, body: p.body.clone() };
        assert!(!lane.notice(&notice, WordsSource { generation:99, ..src }));
        assert_eq!(visit.status(&s), W::Reported);
        assert!(lane.notice(&notice, src));
        assert!(visit.words(&s).is_none());
        let req = visit.begin(&s, wake.clone()).unwrap();
        let rx = lane.open_receipt(req, src, true, true).unwrap();
        notice.body = vec![10, 2, 24, 8];
        assert!(lane.notice(&notice, src)); rx.complete(&p, src, true, true);
        assert_eq!(visit.status(&s), W::Unavailable(ChatPolicyStatus::Expired));
        let req = visit.begin(&s, wake.clone()).unwrap();
        lane.open_receipt(req, src, true, true).unwrap().complete(&p, src, true, true);
        assert_eq!(visit.status(&s), W::Unavailable(changed()));
        let req = visit.begin(&s, wake.clone()).unwrap();
        let rx = lane.open_receipt(req, src, true, true).unwrap();
        s.apply(&crate::Event::ConnectingScoped { attempt: 14 }); assert!(visit.words(&s).is_none());
        rx.complete(&p, src, true, true); assert!(visit.words(&s).is_none());
        login(&mut s, 7, 10);
        assert!(visit.begin(&s, wake.clone()).is_none());
        let mut visit = TextFilterWordsVisit::new(ChatPolicyScope::new(7, 10, 12).unwrap()).unwrap();
        let new_src = WordsSource { login_epoch:10, generation:32, ..src };
        let req = visit.begin(&s, wake.clone()).unwrap();
        let rx = lane.open_receipt(req, new_src, true, true).unwrap();
        login(&mut s, 8, 11);
        rx.complete(&p, new_src, true, true);
        assert_eq!(visit.status(&s), W::Unavailable(ChatPolicyStatus::SessionChanged));
        login(&mut s, 7, 12);
        assert!(visit.begin(&s, wake.clone()).is_none());
        let mut reopened = TextFilterWordsVisit::new(ChatPolicyScope::new(7, 12, 13).unwrap()).unwrap();
        let new_src = WordsSource { login_epoch:12, generation:34, ..new_src };
        let req = reopened.begin(&s, wake.clone()).unwrap();
        assert!(lane.open_receipt(req, new_src, true, false).is_none());
        assert_eq!(reopened.status(&s), W::Unavailable(ChatPolicyStatus::Restricted));
        let req = reopened.begin(&s, wake.clone()).unwrap();
        lane.open_receipt(req, new_src, true, true).unwrap().not_dispatched();
        assert_eq!(reopened.status(&s), W::NotDispatched);
        let req = reopened.begin(&s, wake).unwrap();
        let rx = lane.open_receipt(req, new_src, true, true).unwrap(); reopened.revoke();
        rx.complete(&p, new_src, true, true);
        assert!(reopened.words(&s).is_none());
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use ChatPolicyField::*;
    fn field(mode: ChatPolicyField<ChatFilterSetting>, friends: ChatPolicyField<bool>) -> ChatPolicyStatus {
        ChatPolicyStatus::Reported(ChatPolicyValues { text_filter_setting: mode, ignore_friends: friends })
    }
    #[test]
    fn w52_chat_policy_wire_presence_unknown_duplicates_and_no_defaults() {
        assert_eq!(decode_preferences(&[]), Ok(ChatPolicyStatus::MissingPreferences));
        assert_eq!(decode_preferences(&[0x0a, 0]), Ok(field(Missing, Missing)));
        for (wire, mode) in [
            (0, ChatFilterSetting::SteamLabOptedOut), (1, ChatFilterSetting::Enabled),
            (2, ChatFilterSetting::EnabledAllowProfanity), (3, ChatFilterSetting::Disabled),
        ] {
            assert_eq!(decode_preferences(&[0x0a, 4, 0x28, wire, 0x30, 0]), Ok(field(Value(mode), Value(false))));
            assert_eq!(decode_preferences(&[0x0a, 4, 0x28, wire, 0x30, 1]), Ok(field(Value(mode), Value(true))));
        }
        assert_eq!(decode_preferences(&[0x0a, 2, 0x28, 0]), Ok(field(Value(ChatFilterSetting::SteamLabOptedOut), Missing)));
        assert_eq!(decode_preferences(&[0x0a, 2, 0x30, 1]), Ok(field(Missing, Value(true))));
        assert_eq!(decode_preferences(&[0x0a, 4, 0x28, 99, 0x30, 0]), Ok(field(Unrecognized, Value(false))));
        assert_eq!(decode_preferences(&[0x0a, 4, 0x28, 1, 0x30, 2]), Ok(field(Value(ChatFilterSetting::Enabled), Unrecognized)));
        assert_eq!(decode_preferences(&[0x0a, 6, 0x28, 1, 0x28, 1, 0x30, 1]), Ok(field(Unrecognized, Value(true))));
        assert_eq!(decode_preferences(&[0x0a, 4, 0x30, 0, 0x30, 1]), Ok(field(Missing, Unrecognized)));
        // Descriptor and unrelated revision payload are opaque.
        assert_eq!(decode_preferences(&[0x0a, 6, 0x28, 2, 0x30, 1, 0x38, 42, 0x12, 2, 0xff, 0xff]),
            Ok(field(Value(ChatFilterSetting::EnabledAllowProfanity), Value(true))));
        for invalid_wire in [&[0x0a, 0, 0x0a, 0][..], &[0x0a, 5, 0x28], &[0x0a, 2, 0x2a, 0], &[0x08, 1]] {
            assert_eq!(decode_preferences(invalid_wire), Err(invalid()));
        }
        assert_eq!(decode_preferences(&vec![0; MAX_BODY+1]), Err(invalid()));
    }

    #[test]
    fn w52_chat_policy_typed_result_and_authenticated_hint_without_using_payload() {
        let mut p = Packet { emsg: emsg::SERVICE_METHOD_RESPONSE, header: proto::CMsgProtoBufHeader {
            steamid: Some(7), eresult: Some(eresult::OK), ..Default::default()
        }, body: vec![0x0a, 4, 0x28, 1, 0x30, 1] };
        assert_eq!(reply_status(&p, 7), field(Value(ChatFilterSetting::Enabled), Value(true)));
        p.header.steamid = Some(8);
        assert_eq!(reply_status(&p, 7), ChatPolicyStatus::SessionChanged);
        p.header.steamid = Some(7);
        p.header.eresult = Some(eresult::ACCESS_DENIED);
        assert_eq!(reply_status(&p, 7), ChatPolicyStatus::Restricted);
        p.header.eresult = Some(eresult::RATE_LIMIT_EXCEEDED);
        assert_eq!(reply_status(&p, 7), ChatPolicyStatus::Failed(ChatPolicyFailure::RateLimited));
        p.header.eresult = None;
        assert_eq!(reply_status(&p, 7), invalid());
        assert_eq!(classify_transport(net::Error::Disconnected), ChatPolicyStatus::Offline);
        assert_eq!(classify_transport(net::Error::Timeout), ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout));

        p.emsg = emsg::SERVICE_METHOD;
        p.header.target_job_name = Some("PlayerClient.NotifyCommunityPreferencesChanged#1".into());
        p.body = vec![0xff]; // invalid raw body: the hint does not decode it
        assert!(changed_hint(&p, 7));
        assert!(!changed_hint(&p, 8));
        p.header.target_job_name = Some("PlayerClient.NotifyTextFilterWordsChanged#1".into());
        assert!(!changed_hint(&p, 7));
        p.header.target_job_name = Some("PlayerClient.NotifyCommunityPreferencesChanged#2".into());
        assert!(!changed_hint(&p, 7));
    }
    #[test]
    fn w52_chat_policy_edit_preserves_every_unselected_wire_field_and_requires_fresh_readback(){
        use prost::Message;
        // timestamp=7, nicknames=true, mode=1, friends=false, revision=12,
        // unknown bounded length-delimited field8. Synthetic only.
        let before=[0x18,7,0x20,1,0x28,1,0x30,0,0x38,12,0x42,2,0xab,0xcd];
        let prior=decode_fields(&before).unwrap();
        let edit=ChatPolicyEdit::Mode(ChatFilterSetting::EnabledAllowProfanity);
        let changed=edit_message(&before,prior,edit).unwrap();
        let mut expected=before;expected[5]=2;
        assert_eq!(changed,expected);
        let encoded=SetPreferencesWire{preferences:changed.clone()}.encode_to_vec();
        assert_eq!(&encoded[..2],&[0x0a,expected.len() as u8]);
        assert_eq!(&encoded[2..],&expected);
        assert!(matches_readback(&before,&changed,prior,edit));
        expected[1]=9;assert!(matches_readback(&before,&expected,prior,edit),"server timestamp can advance");
        expected[3]=0;assert!(!matches_readback(&before,&expected,prior,edit),"other client preference changed");
        expected[3]=1;expected[9]=13;assert!(!matches_readback(&before,&expected,prior,edit),"revision changed");
        expected[9]=12;expected[13]=0;assert!(!matches_readback(&before,&expected,prior,edit),"unknown wire changed");
        expected[13]=0xcd;expected[5]=1;assert!(!matches_readback(&before,&expected,prior,edit),"old selected readback");
        let exclude=edit_message(&before,prior,ChatPolicyEdit::ExcludeFriends(true)).unwrap();
        let mut exact=before;exact[7]=1;assert_eq!(exclude,exact);
        assert!(matches_readback(&before,&exclude,prior,ChatPolicyEdit::ExcludeFriends(true)));
        assert_ne!(wire_witness(&before),wire_witness(&expected));
        assert!(wire_witness(&[0x28,1,0x30,0,0x20,0,0x20,1]).is_none());
        assert!(edit_message(&[0x28,1],prior,edit).is_err());
        assert!(edit_message(&[0x28,1,0x30,1],prior,edit).is_err());
        assert!(edit_message(&[0x28,1,0x30,0,0x38,1,0x38,2],prior,edit).is_err());
        assert!(edit_message(&[0x28,1,0x30,0,0x42,5,0xab],prior,edit).is_err());
        assert!(edit_message(&before,prior,ChatPolicyEdit::Mode(ChatFilterSetting::SteamLabOptedOut)).is_err());
    }

    #[test]
    fn w52_chat_policy_set_ack_never_claims_new_values_or_fakes_success(){
        let mut p=Packet{emsg:emsg::SERVICE_METHOD_RESPONSE,header:proto::CMsgProtoBufHeader{
            steamid:Some(7),eresult:Some(eresult::OK),..Default::default()},body:vec![]};
        assert_eq!(set_reply(&p,7),Ok(()));
        p.body=vec![0x28,1];assert_eq!(set_reply(&p,7),Err(unconfirmed()));
        p.body.clear();p.header.eresult=None;assert_eq!(set_reply(&p,7),Err(unconfirmed()));
        p.header.eresult=Some(eresult::ACCESS_DENIED);assert_eq!(set_reply(&p,7),Err(ChatPolicyStatus::Restricted));
        p.header.eresult=Some(eresult::OK);p.header.steamid=Some(8);
        assert_eq!(set_reply(&p,7),Err(ChatPolicyStatus::SessionChanged));
        p.header.steamid=Some(7);p.emsg=emsg::SERVICE_METHOD;
        assert_eq!(set_reply(&p,7),Err(unconfirmed()));
    }

    #[test]
    fn m54w_authenticated_pref_ack_cannot_reauthorize_retired_review() {
        // Offline synthetic account settings, not group membership or a mutating RPC.
        let wake: std::sync::Arc<crate::chat_policy::Wake> = std::sync::Arc::new(|| {});
        let mut lane = Lane::default();
        let mut words_lane = WordsLane::default();
        let src = WordsSource { owner: 7, login_epoch: 9, generation: 31 };
        let other_src = WordsSource { generation: 32, ..src };
        let words = words_lane.reads.admit(&wake).unwrap();
        let mut hint = Packet { emsg: emsg::SERVICE_METHOD,
            header: proto::CMsgProtoBufHeader { steamid: Some(7),
                target_job_name: Some("PlayerClient.NotifyTextFilterWordsChanged#1".into()),
                ..Default::default() },
            body: vec![10, 2, 24, 5] };
        assert!(words_lane.notice(&hint, src));
        assert!(!words.admission.current());
        drop(words);
        let fresh_words = words_lane.reads.admit(&wake).unwrap();
        // A same-owner notification with another transport generation can't retire the live words observation.
        assert!(!words_lane.notice(&hint, other_src));
        assert!(fresh_words.admission.current());

        let before = [0x18, 7, 0x20, 1, 0x28, 1, 0x30, 0, 0x38, 5, 0x42, 2, 0xaa, 0xbb];
        let prior = decode_fields(&before).unwrap();
        let edit = ChatPolicyEdit::ExcludeFriends(true);
        let expected = edit_message(&before, prior, edit).unwrap();
        let mut read = lane.admit(&wake).unwrap();
        read.admission.set_readback(Some(13), wire_witness(&before));
        let old_review = read.admission.clone();
        assert!(old_review.same_wire(wire_witness(&before).unwrap()));
        drop(read);
        let pending = lane.admit_edit(&old_review, &wake).unwrap();
        assert!(!old_review.current());
        assert!(fresh_words.admission.current(), "separate words lane must not be invalidated by a preference edit");

        let mut ack = Packet { emsg: emsg::SERVICE_METHOD_RESPONSE,
            header: proto::CMsgProtoBufHeader { steamid: Some(8), eresult: Some(eresult::OK),
                ..Default::default() }, body: vec![] };
        assert_eq!(set_reply(&ack, 7), Err(ChatPolicyStatus::SessionChanged));
        ack.header.steamid = Some(7);
        assert_eq!(set_reply(&ack, 7), Ok(()));
        // The ACK is only transport success. A concurrent authenticated policy-change hint
        // retires this admission before its delayed readback; another account cannot do so.
        hint.header.target_job_name = Some("PlayerClient.NotifyCommunityPreferencesChanged#1".into());
        hint.header.steamid = Some(8);
        hint.body = vec![255];
        assert!(!changed_hint(&hint, 7));
        assert!(pending.admission.current());
        hint.header.steamid = Some(7);
        assert!(changed_hint(&hint, 7));
        lane.changed();
        assert!(!pending.admission.current());
        assert!(fresh_words.admission.current());
        // A valid readback from the old edit is not sufficient to restore that retired authority.
        assert!(matches_readback(&before, &expected, prior, edit));
        let mut stale = expected.clone();
        stale[9] = 6; // independently changed word revision, selected setting unchanged
        assert!(!matches_readback(&before, &stale, prior, edit));
        drop(pending);
        assert!(lane.admit_edit(&old_review, &wake).is_none());

        // Same visible settings after a reconnect are not the same admission.
        let mut last = lane.admit(&wake).unwrap();
        last.admission.set_readback(Some(13), wire_witness(&before));
        let last_review = last.admission.clone();
        drop(last);
        lane.retire();
        words_lane.retire();
        assert!(!fresh_words.admission.current());
        let mut reopened = lane.admit(&wake).unwrap();
        reopened.admission.set_readback(Some(14), wire_witness(&before));
        let reopened_review = reopened.admission.clone();
        drop(reopened);
        assert!(!last_review.current());
        assert!(lane.admit_edit(&last_review, &wake).is_none());
        assert!(lane.admit_edit(&reopened_review, &wake).is_some());
    }

}
