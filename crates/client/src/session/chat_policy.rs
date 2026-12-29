//! Exact Player.GetCommunityPreferences#1 read-only CM request.
//! Decode just two explicit protobuf fields. No words or content descriptors,
//! no generic dynamic method, no writes, no retained raw body/error.
use crate::chat_policy::{Admission, ChatFilterSetting, ChatPolicyField, ChatPolicyFailure,
    ChatPolicyRequest, ChatPolicyStatus, ChatPolicyValues, Clock, Lane};
use model::SteamId;
use net::{Connection, Packet, emsg, eresult};
use prost::encoding::{self, WireType, DecodeContext};
use std::time::Duration;

const READ: &str = "Player.GetCommunityPreferences#1";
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

fn decode_preferences(mut body: &[u8]) -> Result<ChatPolicyStatus, ChatPolicyStatus> {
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
    let Some(mut body) = preferences else { return Ok(ChatPolicyStatus::MissingPreferences); };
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
    Ok(ChatPolicyStatus::Reported(ChatPolicyValues { text_filter_setting: mode, ignore_friends: ignore }))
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
    let Some(permit) = lane.admit(&request.wake) else {
        request.finish(reply, ChatPolicyStatus::Busy, None);
        return;
    };
    tokio::spawn(async move {
        let admission = permit.admission.clone();
        let remaining = Clock::now().remaining(request.started, crate::chat_policy::REQUEST_TTL);
        let status = if !current(&request, &admission, &conn) || reply.is_closed() || remaining.is_none() {
            ChatPolicyStatus::Expired
        } else {
            // Include time queued before the worker starts in the finite request lifetime.
            let budget = remaining.unwrap().min(Duration::from_secs(12));
            let result = tokio::time::timeout(budget, async {
                // Authenticated CM only; no Connection::call fallback,
                // never requests GetTextFilterWords or a mutation.
                let header = proto::CMsgProtoBufHeader {
                    target_job_name: Some(READ.into()), steamid: Some(owner), ..Default::default()
                };
                conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header,
                    &proto::CPlayerGetCommunityPreferencesRequest::default()).await
            }).await;
            if !current(&request, &admission, &conn) || reply.is_closed() { ChatPolicyStatus::Expired }
            else { match result {
                Ok(Ok(packet)) => reply_status(&packet, owner),
                Ok(Err(error)) => classify_transport(error),
                Err(_) => ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout),
            }}
        };
        // Even an invalidated result may never be adopted by the view;
        // the admission travels with it until the exact visit drops it.
        // Release flight ownership before waking the view. If another
        // observation or notification wins now, its generation fences this result.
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
}
