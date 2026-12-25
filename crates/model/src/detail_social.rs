//! Account-scoped, typed Steam Detail social results, not inferred presence.
use crate::{AppId, SteamId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendGameplay {
    pub steam_id: SteamId,
    pub minutes_played: u32,
    pub minutes_played_forever: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FriendsGameplayInfo {
    pub in_game: Vec<FriendGameplay>,
    pub played_recently: Vec<FriendGameplay>,
    pub played_ever: Vec<FriendGameplay>,
    pub owns: Vec<FriendGameplay>,
    pub in_wishlist: Vec<FriendGameplay>,
}

/// EUserNewsEventType values from SteamUI's official event enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppUserNewsKind {
    AchievementUnlocked(Vec<String>),
    ReceivedNewGame,
    AddedGameToWishlist,
    RecommendedGame,
    PostedScreenshot,
    PostedVideo,
    PostedAnnouncement,
    UserStatus(String),
    PlayedGameFirstTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUserNewsEvent {
    pub app_id: AppId,
    pub actor: SteamId,
    pub time: u64,
    pub kind: AppUserNewsKind,
}
