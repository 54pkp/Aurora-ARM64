//! Steam UserNews wire messages (official SteamUI sp.js CUserNews_GetUserNews_*).
use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub struct GetUserNewsRequest {
    #[prost(uint32, optional, tag="1")] pub count: Option<u32>,
    #[prost(uint32, optional, tag="2")] pub starttime: Option<u32>,
    #[prost(uint32, optional, tag="3")] pub endtime: Option<u32>,
    #[prost(string, optional, tag="4")] pub language: Option<String>,
    #[prost(uint32, optional, tag="5")] pub filterflags: Option<u32>,
    #[prost(uint32, optional, tag="6")] pub filterappid: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GetUserNewsResponse {
    #[prost(message, repeated, tag="1")] pub news: Vec<UserNewsEvent>,
    #[prost(message, repeated, tag="2")] pub achievement_display_data: Vec<AchievementDisplayData>,
}

#[derive(Clone, PartialEq, Message)]
pub struct UserNewsEvent {
    #[prost(uint32, optional, tag="1")] pub eventtype: Option<u32>,
    #[prost(uint32, optional, tag="2")] pub eventtime: Option<u32>,
    #[prost(fixed64, optional, tag="3")] pub steamid_actor: Option<u64>,
    #[prost(fixed64, optional, tag="4")] pub steamid_target: Option<u64>,
    #[prost(fixed64, optional, tag="5")] pub gameid: Option<u64>,
    #[prost(uint32, optional, tag="6")] pub packageid: Option<u32>,
    #[prost(uint32, optional, tag="7")] pub shortcutid: Option<u32>,
    #[prost(string, repeated, tag="8")] pub achievement_names: Vec<String>,
    #[prost(fixed64, optional, tag="9")] pub clan_eventid: Option<u64>,
    #[prost(fixed64, optional, tag="10")] pub clan_announcementid: Option<u64>,
    #[prost(fixed64, optional, tag="11")] pub publishedfileid: Option<u64>,
    #[prost(uint32, optional, tag="12")] pub event_last_mod_time: Option<u32>,
    #[prost(uint32, repeated, packed="false", tag="13")] pub appids: Vec<u32>,
    #[prost(uint32, optional, tag="14")] pub event_post_time: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AchievementDisplayData {
    #[prost(uint32, optional, tag="1")] pub appid: Option<u32>,
    #[prost(message, repeated, tag="2")] pub achievements: Vec<AchievementDisplayDataEntry>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AchievementDisplayDataEntry {
    #[prost(string, optional, tag="1")] pub name: Option<String>,
    #[prost(string, optional, tag="2")] pub display_name: Option<String>,
    #[prost(string, optional, tag="3")] pub display_description: Option<String>,
    #[prost(string, optional, tag="4")] pub icon: Option<String>,
    #[prost(float, optional, tag="5")] pub unlocked_pct: Option<f32>,
    #[prost(bool, optional, tag="6")] pub hidden: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w103_user_news_wire_tags_and_fixed64() {
        let req = GetUserNewsRequest { count:Some(20), starttime:Some(0), endtime:Some(0), language:Some("schinese".into()), filterflags:Some(0), filterappid:Some(1) };
        assert_eq!(req.encode_to_vec(), b"\x08\x14\x10\x00\x18\x00\x22\x08schinese\x28\x00\x30\x01");
        let event = UserNewsEvent { eventtype:Some(30), eventtime:Some(5), steamid_actor:Some(0x0102030405060708), appids:vec![1,2], ..Default::default() };
        let bytes=event.encode_to_vec();
        assert!(bytes.windows(9).any(|w| w==[0x19,8,7,6,5,4,3,2,1]));
        let response=GetUserNewsResponse { news:vec![event], achievement_display_data:vec![AchievementDisplayData { appid:Some(1), achievements:vec![AchievementDisplayDataEntry { name:Some("fixture".into()), hidden:Some(false), ..Default::default() }] }] };
        assert_eq!(GetUserNewsResponse::decode(response.encode_to_vec().as_slice()).unwrap(),response);
    }
}
