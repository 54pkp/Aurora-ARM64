//! Generated Steam protobuf types. The upstream files declare no package, so
//! everything lands in one flat module; web UI services live in [`webui`].

#![allow(clippy::all, non_camel_case_types, non_snake_case)]

include!(concat!(env!("OUT_DIR"), "/_.rs"));

/// Steam web UI services, including the VoiceChat and WebRTC message types.
///
/// The two voice schemas are from the MIT-licensed SteamInRust revision
/// 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8 (not a live service binding).
/// ChatRoom voice join, leave, and rejoin notices remain in the CM types at
/// the crate root.
pub mod webui {
    #![allow(clippy::all, non_camel_case_types, non_snake_case, dead_code)]
    include!(concat!(env!("OUT_DIR"), "/webui/_.rs"));
}

pub mod user_news;

pub use prost::Message;

/// Steam's "no job" sentinel used in `jobid_source` / `jobid_target`.
pub const NO_JOB: u64 = u64::MAX;

#[cfg(test)]
mod voice_webui_wire_tests {
    use super::{Message, webui};

    #[test]
    fn voicechat_preserves_fixed64_and_explicit_rejection() {
        // Proto2 false is not the same as an omitted answer. Synthetic IDs only.
        const WIRE: &[u8] = &[
            0x09, 8, 7, 6, 5, 4, 3, 2, 1, // fixed64 voice_chatid (field 1)
            0x11, 24, 23, 22, 21, 20, 19, 18, 17, // fixed64 steamid_partner (field 2)
            0x18, 0, // explicit rejection (field 3)
        ];
        let answer = webui::CVoiceChatAnswerOneOnOneChatRequest::decode(WIRE).unwrap();
        assert_eq!(answer.voice_chatid, Some(0x0102_0304_0506_0708));
        assert_eq!(answer.steamid_partner, Some(0x1112_1314_1516_1718));
        assert_eq!(answer.accepted_request, Some(false));
        assert_eq!(answer.encode_to_vec().as_slice(), WIRE);
        let omitted = webui::CVoiceChatAnswerOneOnOneChatRequest::decode(&WIRE[..18]).unwrap();
        assert_eq!(omitted.accepted_request, None);

        // The Client notification spells the same wire field voicechat_id.
        let notice =
            webui::CVoiceChatOneOnOneChatRequestResponseNotification::decode(WIRE).unwrap();
        assert_eq!(notice.voicechat_id, answer.voice_chatid);
        assert_eq!(notice.steamid_partner, answer.steamid_partner);
        assert_eq!(notice.accepted_request, Some(false));
        assert_eq!(notice.encode_to_vec().as_slice(), WIRE);
    }

    #[test]
    fn webrtc_initiation_preserves_upstream_request_and_response_fields() {
        const OFFER: &[u8] = b"\x0a\x05v=0\r\n\x12\x04test";
        const ANSWER: &[u8] = b"\x0a\x06answer";
        let offer = webui::CWebRtcClientInitiateWebRtcConnectionRequest::decode(OFFER).unwrap();
        assert_eq!(offer.sdp.as_deref(), Some("v=0\r\n"));
        assert_eq!(offer.browser_name.as_deref(), Some("test"));
        assert_eq!(offer.browser_version, None);
        assert_eq!(offer.encode_to_vec().as_slice(), OFFER);

        let answer =
            webui::CWebRtcClientInitiateWebRtcConnectionResponse::decode(ANSWER).unwrap();
        assert_eq!(answer.remote_description.as_deref(), Some("answer"));
        assert_eq!(answer.encode_to_vec().as_slice(), ANSWER);
    }

    #[test]
    fn webrtc_notification_preserves_version_and_ssrc_mapping() {
        // Field 2 holds a version above u32::MAX; field 3 is a repeated message.
        const WIRE: &[u8] = b"\x0a\x01s\x10\x80\x80\x80\x80\x10\x1a\x04\x08\x07\x10\x09";
        let notice =
            webui::CWebRtcWebRtcUpdateRemoteDescriptionNotification::decode(WIRE).unwrap();
        assert_eq!(notice.remote_description.as_deref(), Some("s"));
        assert_eq!(notice.remote_description_version, Some(1u64 << 32));
        assert_eq!(notice.ssrcs_to_accountids.len(), 1);
        assert_eq!(notice.ssrcs_to_accountids[0].ssrc, Some(7));
        assert_eq!(notice.ssrcs_to_accountids[0].accountid, Some(9));
        assert_eq!(notice.encode_to_vec().as_slice(), WIRE);
    }
}
