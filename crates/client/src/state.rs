//! A snapshot of the session built purely from [`Event`]s.

use crate::{Event, Guard};
use model::{
    AppId, ChatGroup, ChatMessage, ChatRoomId, GroupBanInfo, GroupChatId, GroupInviteInfo, GroupInviteLink, GroupMessage, OwnedApp, Persona,
    PersonaState, ProfileInfo, Relationship, SteamId, steam_id_to_account,
};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    LoggedOut,
    Connecting,
    /// Waiting for a QR code scan.
    Qr(String),
    Guard(Vec<Guard>),
    LoggedIn,
}

/// UI readout identity. The actor already rejects stale connection generation
/// and checks current cloud_active/choice; this pairs the surviving event with
/// the same login epoch and observed start. It never authorizes I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudReadoutStamp {
    pub owner: SteamId,
    pub epoch: u64,
    pub app_id: AppId,
    pub turn: u64,
    pub finished: bool,
    pub issue: Option<crate::cloud::CloudIssue>,
    pub quota_read: u64,
    pub quota_finished: bool,
    pub quota_limit: Option<u64>,
}

/// Read-only Steam Cloud presentation for a currently authenticated app read.
/// This does not authorize a transfer, resolve a conflict or continue a launch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurrentCloudPresentation {
    Syncing,
    Conflict,
    Failed,
    Synchronized,
}

#[derive(Debug, Clone)]
struct PropertiesQuotaObservation {
    visit: (u64, u64),
    live: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ticket: crate::cloud::PropertiesQuotaTicket,
    status: crate::cloud::PropertiesQuotaReadStatus,
}

/// A successful, exact Detail UserNews receipt. The worker can only observe
/// its weak lease; refresh, eviction or transport retirement revokes it.
#[derive(Debug, Clone)]
pub struct DetailNewsSnapshot {
    pub(crate) read: crate::DetailNewsRead,
    pub(crate) serial: u64,
    pub(crate) live: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl DetailNewsSnapshot {
    fn retire(&self) {
        self.live.store(false, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn is_live(&self) -> bool {
        self.live.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// One explicit game field observation from the current CM persona packet.
/// Missing is a delta, not evidence of zero; a conflicting source clears it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LibraryFriendGameDelta {
    #[default]
    Unchanged,
    Unknown,
    Known(Option<AppId>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryFriendPresenceDelta {
    pub peer: SteamId,
    /// Outer None: omitted field; inner None: invalid/unknown status.
    pub status: Option<Option<PersonaState>>,
    pub game: LibraryFriendGameDelta,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LibraryFriendPresence {
    status: Option<PersonaState>,
    game: Option<Option<AppId>>,
}

impl LibraryFriendPresence {
    // Outer None: unknown; Some(None): known not playing. Visible status
    // variants have the same Library projection, unlike the Friends UI.
    fn projected_game(self) -> Option<Option<AppId>> {
        match self.status? {
            PersonaState::Offline | PersonaState::Invisible => Some(None),
            _ => self.game,
        }
    }
}

/// Counts of observed visible players. A missing app is known zero only
/// when the current roster's public presence observations are complete.
pub struct LibraryFriendPlayingCounts {
    by_app: HashMap<AppId, u32>,
    complete: bool,
}
impl LibraryFriendPlayingCounts {
    pub fn count(&self, app: AppId) -> Option<u32> {
        if app == 0 { return None; }
        self.by_app.get(&app).copied().or_else(|| self.complete.then_some(0))
    }
}

enum LibraryFriendFact<'a> {
    Unknown,
    NotPlaying,
    Playing(AppId, &'a Persona),
}

/// A burst invalidates each old observation immediately, but automatic
/// readback has one earliest deadline and at most one read start per second.
/// This gate does not hold any preference values or issue network requests.
#[derive(Debug, Clone, Default)]
pub struct StorePreferencesRefresh {
    revision: u64,
    due: Option<std::time::Instant>,
    next_allowed: Option<std::time::Instant>,
}
impl StorePreferencesRefresh {
    pub fn with_revision(revision: u64) -> Self { Self { revision, ..Self::default() } }

    pub fn observe(&mut self, revision: u64, now: std::time::Instant) -> bool {
        if self.revision == revision { return false; }
        self.revision = revision;
        if self.due.is_none() {
            let batch = now + std::time::Duration::from_millis(350);
            self.due = Some(self.next_allowed.map_or(batch, |next| next.max(batch)));
        }
        true
    }

    pub fn deadline(&self) -> Option<std::time::Instant> { self.due }
    pub fn sent(&mut self, now: std::time::Instant) {
        self.due = None;
        self.next_allowed = Some(now + std::time::Duration::from_secs(1));
    }
}

#[cfg(test)]
mod store_preferences_refresh_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn m24_store_preference_refresh_coalesces_without_delaying_first_deadline() {
        let now = Instant::now();
        let mut gate = StorePreferencesRefresh::with_revision(4);
        gate.sent(now);
        assert!(gate.observe(5, now + Duration::from_millis(1)));
        assert!(!gate.observe(5, now + Duration::from_millis(2)));
        assert!(gate.observe(6, now + Duration::from_millis(800)));
        assert_eq!(gate.deadline(), Some(now + Duration::from_secs(1)));
        gate.sent(now + Duration::from_secs(1));
        assert!(gate.observe(7, now + Duration::from_millis(1001)));
        assert_eq!(gate.deadline(), Some(now + Duration::from_secs(2)));
    }

    #[test]
    fn m24_store_preferences_receive_only_on_current_accepted_epoch() {
        use crate::Link;
        let mut state = State::default();
        let owner = 76561197960265735;
        let changed = |owner, launch_epoch, revision| Event::StoreAccountPreferencesChanged {
            owner, launch_epoch, revision,
        };
        state.apply(&Event::ConnectingScoped { attempt: 7 });
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch: 8 });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(state.store_preferences_connection(), Some(7));
        state.apply(&changed(owner + 1, 8, 100));
        state.apply(&changed(owner, 7, 100));
        assert_eq!(state.store_preferences_revision, 0);
        state.apply(&changed(owner, 8, 2));
        state.apply(&changed(owner, 8, 1));
        assert_eq!(state.store_preferences_revision, 2);
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::Link(Link::Online));
        state.apply(&changed(owner, 8, 3));
        assert_eq!(state.store_preferences_revision, 0);
        assert_eq!(state.store_preferences_connection(), None);
        state.apply(&Event::LaunchEpoch { owner, epoch: 9 });
        state.apply(&changed(owner, 8, 100));
        state.apply(&changed(owner, 9, 4));
        assert_eq!(state.store_preferences_revision, 4);
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&changed(owner, 9, 5));
        assert_eq!(state.store_preferences_revision, 0);
    }
}

type StoreOsCatalogRows = BTreeMap<AppId, (String, u8)>;

/// Immutable read-only catalogue evidence. The actor publishes only accepted
/// complete PICS rows and the actual scoped StoreOS presentation updates.
/// Do not include account or catalogue details in Debug/event logs.
#[derive(Clone, PartialEq, Eq)]
pub struct StoreOsCatalogWitness {
    owner: SteamId,
    epoch: u64,
    generation: u64,
    turn: u64,
    initial: bool,
    rows: Option<std::sync::Arc<StoreOsCatalogRows>>,
    preview_withdrawn: Option<std::sync::Arc<HashSet<AppId>>>,
}

impl std::fmt::Debug for StoreOsCatalogWitness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreOsCatalogWitness")
            .field("epoch", &self.epoch).field("generation", &self.generation)
            .field("turn", &self.turn).field("initial", &self.initial)
            .field("valid", &self.rows.is_some())
            .field("preview_withdrawn_count", &self.preview_withdrawn.as_ref().map_or(0, |ids| ids.len())).finish()
    }
}

fn store_os_catalog_rows(apps: &[OwnedApp]) -> Option<StoreOsCatalogRows> {
    let mut rows = BTreeMap::new();
    for app in apps {
        if app.app_id == 0 || rows.insert(app.app_id, (app.kind.clone(), app.steamos_compat)).is_some() {
            // A duplicate (even visually identical) or absent AppID is not a
            // complete canonical catalogue receipt. Never collapse it by map key.
            return None;
        }
    }
    Some(rows)
}

impl StoreOsCatalogWitness {
    #[doc(hidden)]
    pub fn from_rows(owner: SteamId, epoch: u64, generation: u64, turn: u64,
        initial: bool, apps: &[OwnedApp]) -> Self {
        Self { owner, epoch, generation, turn, initial,
            rows: store_os_catalog_rows(apps).map(std::sync::Arc::new), preview_withdrawn: None }
    }

    // A conflicting same-turn license list invalidates only the display proof.
    // No AppID withdrawal is known until a scoped resolver receipt supplies it.
    pub(crate) fn display_invalidated(owner: SteamId, epoch: u64, generation: u64, turn: u64) -> Self {
        Self { owner, epoch, generation, turn, initial: false, rows: None, preview_withdrawn: None }
    }

    pub(crate) fn withdrawn(
        owner: SteamId, epoch: u64, generation: u64, turn: u64, ids: HashSet<AppId>,
    ) -> Self {
        Self { owner, epoch, generation, turn, initial: false, rows: None,
            preview_withdrawn: Some(std::sync::Arc::new(ids)) }
    }

    fn same_scope(&self, other: &Self) -> bool {
        (self.owner, self.epoch, self.generation, self.turn) ==
            (other.owner, other.epoch, other.generation, other.turn)
    }

    fn same_members(old: &StoreOsCatalogRows, new: &StoreOsCatalogRows) -> bool {
        old.len() == new.len() && old.iter().all(|(id, (kind, _))|
            new.get(id).is_some_and(|(new_kind, _)| new_kind == kind))
    }

    fn valid_backfill(&self, new: &Self) -> bool {
        self.same_scope(new) && match (&self.rows, &new.rows) {
            (Some(old), Some(new)) if Self::same_members(old, new) =>
                old.iter().all(|(id, (kind, prior))| {
                    let now = new[id].1;
                    now == *prior || (kind == "game" && !matches!(*prior, 1 | 2) && matches!(now, 1 | 2))
                }),
            _ => false,
        }
    }

    fn matches_catalog(&self, apps: Option<&BTreeMap<AppId, OwnedApp>>) -> bool {
        self.rows.as_ref().zip(apps).is_some_and(|(rows, apps)|
            rows.len() == apps.len() && rows.iter().all(|(id, (kind, rating))|
                apps.get(id).is_some_and(|app| app.app_id == *id &&
                    app.kind == *kind && app.steamos_compat == *rating)))
    }
}

#[derive(Debug, Clone, Default)]
pub struct State {
    #[doc(hidden)]
    pub osk_inventory: crate::OskInventory,
    pub phase: Phase,
    #[doc(hidden)]
    pub connection_attempt: Option<u64>,
    #[doc(hidden)]
    pub connection_attempt_floor: u64,
    /// Last authorized Store preference invalidation on the accepted login epoch.
    #[doc(hidden)] pub store_preferences_revision: u64,
    /// Voice chat snapshot; never restored from an old authenticated transport.
    pub voice: model::voice::VoiceState,
    pub voice_settings: model::voice::VoiceSettings,
    /// Current voice session's highest observed duplex stream/tombstone.
    #[doc(hidden)]
    pub voice_duplex_floor: u64,
    pub voice_devices: Option<(Vec<model::voice::AudioDevice>, Vec<model::voice::AudioDevice>)>,
    /// The exact current call published by the actor, not an inferred target or epoch.
    pub voice_call_scope: Option<model::voice::VoiceCallScope>,
    pub voice_session_scope: Option<model::voice::VoiceSessionScope>,
    pub voice_ended: Option<model::voice::CallEnd>,
    pub voice_problem: Option<String>,
    pub steam_id: SteamId,
    pub account: String,
    pub persona_name: String,
    pub country: String,
    pub level: Option<u32>,
    /// Wallet balance (cents) and currency code.
    pub wallet: Option<(i64, i32)>,
    /// Wallet money not released yet (recent Market sales, refunds), in cents.
    pub wallet_pending: i64,
    /// Confirmed on this connection. A retained balance is not a fresh quote.
    pub quote_currency: Option<i32>,
    pub profiles: crate::read_cache::ReadCache<SteamId, ProfileInfo, 64>,
    // Profile pages keep their original cache across transport reconnects.
    // Animation is allowed only for metadata witnessed from this transport.
    avatar_motion_identity: Option<(SteamId, u64)>,
    avatar_motion_epoch_floor: u64,
    avatar_motion_profiles: crate::read_cache::ReadCache<SteamId, (Option<String>, Option<String>), 64>,
    /// Loaded inventories by (account, app, context).
    pub inventories: crate::read_cache::ReadCache<(SteamId, AppId, u64), model::Inventory, 32>,
    inventory_reads: HashSet<(SteamId, AppId, u64)>,
    /// Market prices by (app, market hash name).
    pub market_prices: crate::read_cache::ReadCache<(AppId, String), Result<model::MarketPrice, String>, 128>,
    pub my_listings: Option<Result<model::MyListings, String>>,
    pub market_history: Option<Result<model::MarketHistory, String>>,
    /// One explicit save batch across the two editors sharing this session.
    pub profile_write: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub profile_edit: Option<Result<model::ProfileEdit, String>>,
    // A repeated LoggedIn revokes authority until a newer LaunchEpoch
    // is received. This floor survives full State resets on logout.
    startup_movies_identity: Option<(SteamId, u64)>,
    startup_movies_epoch_floor: u64,
    startup_movies_receipt: Option<model::StartupMovieReceipt>,
    /// Location lists by (country, state).
    pub locations: HashMap<(Option<String>, Option<String>), Vec<(String, String)>>,
    /// Names of games not in your library.
    pub app_names: HashMap<AppId, String>,
    pub email: Option<(String, bool)>,
    /// Last Steam Cloud result per game, and games syncing right now.
    pub cloud: HashMap<AppId, model::CloudReport>,
    pub cloud_syncing: std::collections::HashSet<AppId>,
    pub cloud_readout_turn: u64,
    pub cloud_readouts: HashMap<AppId, CloudReadoutStamp>,
    // Display-only fence, keyed to the accepted per-app begin. Do not retire
    // the underlying report, conflict choice, or queue/transfer authority.
    cloud_remote_overlap_turns: HashMap<AppId, u64>,
    cloud_source_reads: HashMap<AppId, (crate::CloudReportSource, u64, Option<u64>, model::CloudReport)>,
    cloud_source_rejected: HashMap<AppId, (crate::CloudReportSource, u64, bool)>,
    // A held Check has a distinct read-only terminal, never a generic
    // CloudReport or a choice/launch receipt. One latest exact result/app.
    held_cloud_check: HashMap<AppId, (crate::CloudReportSource, crate::LaunchScope,
        std::sync::Arc<()>, u64, crate::HeldCloudCheckOutcome)>,
    properties_quota: Option<PropertiesQuotaObservation>,
    properties_quota_epoch: Option<(SteamId, u64)>,
    /// Games whose shaders are compiling before launch: (done, total).
    pub shader_compiling: HashMap<AppId, (u32, u32)>,
    launch_preparation: Option<crate::LaunchPreparationReceipt>,
    /// Games whose install script is running before they start: the step.
    pub install_script: HashMap<AppId, String>,
    pub comments: crate::read_cache::ReadCache<SteamId, Result<model::Comments, String>, 64>,
    comment_pages: crate::social::CommentPages,
    comment_page_login: Option<(SteamId, u64)>,
    /// Profile showcases, in the owner's order.
    pub showcases: crate::read_cache::ReadCache<SteamId, Result<Vec<model::Showcase>, String>, 64>,
    /// Steam's profile page data (right column, top friends, recent activity).
    pub profile_pages: crate::read_cache::ReadCache<SteamId, Result<model::ProfilePage, String>, 64>,
    // A completed entry keeps the exact receipt until cache eviction or retirement.
    profile_page_reads: crate::read_cache::ReadCache<SteamId, (model::ProfilePageRead, bool), 64>,
    profile_page_highwater: u64,
    profile_page_retired_sequence: u64,
    /// Previous names per profile.
    pub aliases: crate::read_cache::ReadCache<SteamId, Result<Vec<model::Alias>, String>, 64>,
    /// Custom profile URLs (lowercase) resolved to SteamIDs.
    pub vanity_ids: crate::read_cache::ReadCache<String, Result<SteamId, String>, 64>,
    pub badges: crate::read_cache::ReadCache<SteamId, Result<model::Badges, String>, 64>,
    /// Profile reviews by (profile, page).
    pub reviews: crate::read_cache::ReadCache<(SteamId, u32), Result<model::UserReviews, String>, 64>,
    // Only the exact actor-owned current admission may publish into the
    // ordinary Profile cache. Completed entries retain identity, not content.
    ordinary_profile_reads: crate::read_cache::ReadCache<(SteamId,u32),(crate::ProfileReviewRead,bool),64>,
    // Retired is false for a new State/connection; clones share revocation.
    profile_review_connection: std::sync::Arc<std::sync::atomic::AtomicBool>,
    // A fresh authentication requires its own admitted numeric epoch.
    profile_review_login: Option<(SteamId, u64)>,
    scoped_profile_reviews: crate::read_cache::ReadCache<usize,
        (crate::ProfileReviewRequest, Result<model::UserReviews, String>), 16>,
    /// Reviews of games by filter (summary and pages loaded so far).
    pub app_reviews: crate::read_cache::ReadCache<(AppId, model::ReviewFilter), Result<model::AppReviews, String>, 64>,
    /// Claimable scoped receipts; intentionally not part of the unscoped review cache.
    #[doc(hidden)]
    pub scoped_app_reviews: crate::read_cache::ReadCache<usize,
        (std::sync::Weak<()>, Result<model::AppReviews, String>), 16>,
    /// Games you marked "Not interested" in the store.
    pub ignored_apps: std::collections::HashSet<AppId>,
    /// Your Steam Points Shop balance, when loaded.
    pub points_balance: Option<u64>,
    /// Games you follow in the store.
    pub followed_apps: std::collections::HashSet<AppId>,
    /// Your own review of each game looked up (`None`: none written).
    pub my_reviews: HashMap<AppId, Result<Option<model::UserReview>, String>>,
    /// The store's personal picks for this account (after sign-in).
    pub store_recs: Option<model::StoreRecommendations>,
    pub store_recs_identity: Option<(SteamId, u64)>,
    pub store_recs_ticket: Option<crate::store_recs::StoreRecsTicket>,
    // None after a real Started means pending. Some(0) is genuine success,
    // Some(0x3f) is all sources failed, and partial failures retain good data.
    pub store_recs_failed_bits: Option<u8>,
    pub groups: HashMap<SteamId, Result<Vec<model::UserGroup>, String>>,
    /// Card collections by (profile, game, foil), for the current viewer.
    pub card_sets: HashMap<(SteamId, AppId, bool), Result<model::CardSet, String>>,
    /// Active card read authority, zero during a login or transport transition.
    /// Separate from launch_epoch because LoggedIn precedes the new epoch.
    #[doc(hidden)]
    pub card_set_epoch: u64,
    pub notifications: Option<model::Notifications>,
    pub notification_access: Option<std::sync::Weak<()>>,
    #[doc(hidden)] pub notification_refresh: u64,
    #[doc(hidden)] pub notification_pending: Vec<crate::NotificationReadRequest>,
    #[doc(hidden)] pub notification_failed: Vec<crate::NotificationReadRequest>,
    // Raw read evidence is kept apart from the display's deduplicated model.
    notification_read_evidence: Option<crate::notification_receipt::NotificationReadEvidence>,
    notification_read_cohort: Option<Vec<u64>>,
    notification_read_high_water: u64,
    notification_read_epoch: Option<(SteamId, u64)>,
    notification_read_epoch_floor: u64,
    pub support_tickets: Option<Result<Vec<model::SupportTicket>, String>>,
    support_read_identity: Option<(SteamId, u64)>,
    support_read_epoch_floor: u64,
    support_reads: crate::support::ReadSlots,
    pub account_security: Option<Result<model::AccountSecurity, String>>,
    /// Purchase history loaded so far (pages appended).
    pub purchases: Option<Result<model::PurchasePage, String>>,
    pub licenses: Option<Result<Vec<model::License>, String>>,
    pub family: Option<Result<model::FamilyStatus, String>>,
    /// Live running apps in the current Steam Family (connection-scoped).
    pub family_running: Option<crate::family::RunningSnapshot>,
    pub family_copy_index: Option<crate::family::TrustedCopyIndex>,
    #[doc(hidden)] pub family_initial_reads: crate::family::InitialRunningReads,
    /// Negative-only missing-row provenance surviving an invalid family reply.
    #[doc(hidden)] pub family_missing_row_fence: Option<crate::family::FamilyGuardScope>,
    /// Sequence number and outcome of the most recent family management action.
    pub family_action: Option<(u64, Result<model::FamilyActionDone, String>)>,
    pub support_messages: HashMap<String, Result<Vec<model::SupportMessage>, String>>,
    /// Legacy wallet rules. For a listing use market_fee_rules(app_id, hash_name).
    pub fee_rules: model::fees::Rules,
    /// Games with inventories, by account.
    pub inventory_apps: HashMap<SteamId, Result<Vec<model::InventoryApp>, String>>,
    inventory_app_reads: HashSet<SteamId>,
    /// Games on profiles (yours and friends'), or why they're hidden.
    pub player_games: crate::read_cache::ReadCache<SteamId, Result<Vec<model::PlayerGame>, String>, 32>,
    /// Your achievements per game: (unlocked, total).
    pub achievements: HashMap<AppId, (u32, u32)>,
    /// Game server details asked for with "View server info".
    pub servers: HashMap<String, Result<crate::a2s::ServerInfo, String>>,
    /// Steam Community "Recently Played With" coplay list.
    pub recent_players: Option<Result<Vec<model::RecentPlayer>, String>>,
    recent_players_scope: Option<(SteamId, u64)>,
    recent_players_epoch_floor: u64,
    // The latest admitted turn and whether its one terminal is still pending.
    recent_players_turn: Option<(crate::RecentPlayersReadTicket, bool)>,
    /// Players seen in-session via `ISteamFriends::SetPlayedWith`.
    pub session_coplay: Vec<(SteamId, AppId, u64)>,
    /// A game's achievement list, once loaded.
    pub achievement_list: crate::read_cache::ReadCache<AppId, Result<Vec<model::Achievement>, String>, 64>,
    /// A failed refresh must not replace a valid personal snapshot with all locked rows.
    pub achievement_refresh_failed: std::collections::HashSet<AppId>,
    pub downloads: HashMap<AppId, model::DownloadStatus>,
    pub download_queue: Vec<AppId>,
    /// Actor event generation of destructive confirmation scope; not a byte/ETA counter.
    #[doc(hidden)] pub download_consent_generation: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub held: crate::download::held::Queue,
    pub wishlist: Option<Vec<(AppId, u64)>>,
    pub wishlist_status: crate::WishlistStatus,
    pub cart: Option<Vec<model::CartLine>>,
    pub cart_status: crate::CartStatus,
    pub inventory_access: Option<std::sync::Arc<()>>,
    pub license_count: usize,
    /// Actor-attested current catalogue turn, not the saved display list.
    #[doc(hidden)] pub catalog_license_epoch: u64,
    #[doc(hidden)] pub catalog_license_retired_turn: u64,
    #[doc(hidden)] pub current_catalog_license: Option<crate::CurrentCatalogLicense>,
    /// `None` until PICS has answered.
    pub apps: Option<BTreeMap<AppId, OwnedApp>>,
    // Ephemeral coverage of the exact admitted catalogue; cached Apps never grant it.
    store_os_coverage: Option<crate::StoreOsCoveragePublication>,
    store_os_catalog_witness: Option<StoreOsCatalogWitness>,
    store_os_catalog_projected: bool,
    store_os_catalog_revision: u64,
    store_os_resume_retired:Option<crate::StoreOsResumeOffer>,
    pub friends: HashMap<SteamId, Relationship>,
    friend_groups: crate::friend_groups::ReadState,
    // Cached/raw Friends cannot authorize scoped decisions.
    friend_request_epoch: Option<(SteamId, u64)>,
    friend_request_epoch_floor: u64,
    friend_request_roster_revision: u64,
    friend_request_roster: Option<crate::FriendRequestRoster>,
    // Only the current authenticated CM persona-state packet can populate
    // this projection; chat-search/nickname/raw cached Personas cannot.
    library_friend_presence: HashMap<SteamId, LibraryFriendPresence>,
    // Candidate IDs only, never an authority or a persistent friend cache.
    library_friend_apps: HashMap<AppId, std::collections::HashSet<SteamId>>,
    library_friend_presence_revision: u64,
    pub personas: HashMap<SteamId, Persona>,
    /// Conversations by friend, oldest message first.
    pub chats: crate::read_cache::ReadCache<SteamId, Vec<ChatMessage>, 128>,
    direct_history: crate::friend_history_cursor::Window,
    direct_history_rows: crate::read_cache::ReadCache<SteamId,DirectServerRows,128>,
    /// Unread message counts by friend.
    pub unread: HashMap<SteamId, usize>,
    /// Local monotonic receipt time, never server time or wall clock.
    pub typing: HashMap<SteamId, std::time::Instant>,
    /// Joined Steam group chats keyed by `chat_group_id`.
    pub chat_groups: BTreeMap<GroupChatId, ChatGroup>,
    /// Raw authoritative room inventory, distinct from merged display metadata.
    #[doc(hidden)]
    pub group_text_roster: BTreeMap<GroupChatId, std::collections::BTreeSet<ChatRoomId>>,
    /// Group chat channel histories by `(chat_group_id, chat_id)`.
    pub group_messages: crate::read_cache::ReadCache<(GroupChatId, ChatRoomId), Vec<GroupMessage>, 128>,
    /// Whether older history pages exist for `(chat_group_id, chat_id)`.
    pub group_more_history: HashMap<(GroupChatId, ChatRoomId), bool>,
    /// Oldest server-page boundary, distinct from the oldest live row.
    #[doc(hidden)]
    pub group_history_frontiers: HashMap<(GroupChatId, ChatRoomId), (u64, u32)>,
    #[doc(hidden)]
    pub group_history_reads: HashMap<(GroupChatId, ChatRoomId, Option<(u32, u32)>),
        (crate::GroupHistoryReadTicket, crate::GroupHistoryStatus)>,
    /// Resolved group invite previews keyed by `GroupInviteRef::key()`.
    pub group_invite_previews: HashMap<String, Result<GroupInviteInfo, String>>,
    /// Active invite links per group.
    pub group_invite_links: HashMap<GroupChatId, Result<Vec<GroupInviteLink>, String>>,
    /// Ban lists per group.
    pub group_bans: HashMap<GroupChatId, Result<Vec<GroupBanInfo>, String>>,
    /// Member search results for large/virtualized groups.
    pub group_member_search: HashMap<GroupChatId, Vec<Persona>>,
    pub launching: Option<AppId>,
    pub launch_epoch: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub launch_copy_receipt: Option<crate::LaunchCopyReceipt>,
    pub cloud_review_origins: HashMap<AppId, (std::sync::Arc<()>, Option<crate::LaunchScope>)>,
    pub cloud_choice_receipts: BTreeMap<u64, (crate::CloudChoiceTicket, crate::CloudChoiceStatus)>,
    // Exact actor admission and real Cloud Begun evidence are independent events.
    // Keep bounded same-login facts even if the watch observes a later status.
    pub cloud_choice_acceptances: BTreeMap<u64, (crate::CloudChoiceTicket, Option<crate::LaunchScope>)>,
    pub cloud_choice_begun: BTreeMap<u64, crate::LaunchScope>,
    pub cloud_terminal_inbox: Vec<(crate::CloudChoiceTicket, crate::CloudChoiceStatus)>,
    pub cloud_terminal_seen: std::collections::BTreeSet<u64>,
    pub dlc_plan_receipts: BTreeMap<(AppId, u64), bool>,
    pub cloud_hold_cancel_rejected: Option<crate::LaunchScope>,
    pub other_device_playing: Option<(bool, Option<AppId>, std::time::Instant)>,
    pub steam_collection_rules: Option<Result<model::CollectionRules, String>>,
    pub launch_scope: Option<crate::LaunchScope>,
    pub launch_outcome: Option<crate::LaunchOutcome>,
    pub playing: Option<AppId>,
    /// In-memory game/session generation, even when start/stop events arrive between frames.
    pub playing_revision: u64,
    /// Paired actor receipt and the state revision it followed. Ticket fields
    /// are opaque even though State is publicly constructible for fixtures.
    pub stop_review_binding: Option<(crate::StopReviewTicket, u64)>,
    pub stop_review_floor: u64,
    pub stop_review_outcome: Option<(crate::StopReviewTicket, u64, crate::GameExitStatus)>,
    pub force_exit_review_binding: Option<(crate::ForceExitReviewTicket, u64)>,
    pub force_exit_review_floor: u64,
    /// Ordinary receipt floor retired by sleep, identity or occupancy changes.
    /// A delayed secondary offer cannot reopen an already retired review.
    pub force_exit_ordinary_floor: u64,
    /// The running game's lobby, if it's in one ("Invite to lobby").
    pub game_lobby: Option<u64>,
    /// The running game's join string, rich presence `connect` ("Invite to game").
    pub game_connect: Option<String>,
    /// How each game was last started (Aurora / official Steam / no Steam).
    pub launch_modes: HashMap<AppId, crate::LaunchMode>,
    pub last_error: Option<String>,
    pub guard_error: Option<String>,
    /// Community pages loaded so far (Workshop items, guides, discussions).
    pub hub: crate::hub::Cache,
    /// Connection-scoped bounded Detail results; None marks a pending read.
    pub friends_gameplay: crate::read_cache::ReadCache<AppId, Option<Result<model::detail_social::FriendsGameplayInfo,String>>,32>,
    pub app_user_news: crate::read_cache::ReadCache<(AppId,String), Option<Result<Vec<model::detail_social::AppUserNewsEvent>,String>>,32>,
    /// Armed only by this viewer's actual actor LaunchEpoch publication.
    #[doc(hidden)]
    pub detail_news_identity: Option<(SteamId, u64)>,
    /// Exactly the current pending reads for the bounded cache; never persisted.
    #[doc(hidden)]
    pub detail_news_pending: HashMap<(AppId, String), crate::DetailNewsRead>,
    #[doc(hidden)]
    pub detail_news_snapshots: HashMap<(AppId, String), DetailNewsSnapshot>,
    /// Online, offline mode, or reconnecting.
    pub link: crate::Link,
    /// Play time recorded while not connected: game -> (seconds in all,
    /// seconds not on Steam yet).
    pub offline_playtime: HashMap<AppId, (u64, u64)>,
    /// Starts proven by the current owner's persisted play ledger (display only).
    pub offline_last_played: std::collections::BTreeMap<AppId, u64>,
    /// Games whose Steam Cloud upload waits for a connection.
    pub cloud_pending: std::collections::HashSet<AppId>,
    /// For display only. Ownership of the record does not verify current files.
    pub cloud_pending_owned: std::collections::BTreeSet<AppId>,
    // Epoch must be explicitly observed after identity/transport change.
    #[doc(hidden)] pub cloud_pending_epoch: u64,
    #[doc(hidden)] pub cloud_pending_key: Option<crate::cloud::CloudPendingKey>,
    #[doc(hidden)] pub cloud_pending_paired: Option<crate::cloud::CloudPendingReadout>,
    /// Independent integrity checks; terminal readbacks stay keyed to their
    /// exact ticket until superseded in this authenticated generation.
    pub integrity_verifies: HashMap<AppId, crate::IntegrityVerifySnapshot>,
    #[doc(hidden)] pub integrity_verify_epoch: Option<(SteamId, u64)>,
    #[doc(hidden)] pub integrity_verify_rejections: HashMap<AppId, (crate::IntegrityVerifyRequest, String)>,
    /// Games currently being moved between library folders.
    pub moving: HashMap<AppId, TransferProgress>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[doc(hidden)] pub move_snapshots: HashMap<AppId, crate::odin_storage::MoveSnapshot>,
    /// Hold the serial after retirement: an older admission of either kind cannot reclaim this app.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[doc(hidden)] pub archive_jobs: HashMap<AppId, (u64, Option<std::sync::Arc<crate::ArchiveTicket>>)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[doc(hidden)] pub archive_restore_serial: u64,
    /// Games currently being backed up.
    pub backing_up: HashMap<AppId, TransferProgress>,
    /// Backup currently being restored into a library folder.
    pub restoring: Option<RestoreProgress>,
}

#[derive(PartialEq, Eq)]
struct DownloadConsentScope {
    owner: SteamId,
    epoch: u64,
    signed_in: bool,
    online: bool,
    rows: Vec<(AppId, bool, bool, bool, bool, Option<std::path::PathBuf>)>,
    integrity_active: Vec<(AppId, u64)>,
    queue: Vec<AppId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    worker: Option<(AppId, u64, bool, bool)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    queued_target: Option<crate::download::held::CancelTarget>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    held: Vec<(AppId, u64, u64, u8, bool)>,
}

/// Progress of an in-flight move or backup operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
}

impl TransferProgress {
    pub fn fraction(&self) -> f32 {
        (self.done_bytes as f32 / self.total_bytes.max(1) as f32).clamp(0.0, 1.0)
    }
}

/// Progress of an in-flight backup restore operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreProgress {
    pub app_id: AppId,
    pub name: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

impl RestoreProgress {
    pub fn fraction(&self) -> f32 {
        (self.done_bytes as f32 / self.total_bytes.max(1) as f32).clamp(0.0, 1.0)
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl State {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn archive_ticket(&self, app: AppId, restoring: bool) -> Option<&crate::ArchiveTicket> {
        self.archive_jobs.get(&app)?.1.as_deref().filter(|t| t.source.is_none() == restoring)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn apply_archive_readback(&mut self, ticket: &std::sync::Arc<crate::ArchiveTicket>, update: crate::ArchiveUpdate) {
        use crate::ArchiveUpdate::*;
        let app = ticket.app;
        let restore = ticket.source.is_none();
        let (done_bytes, total_bytes) = match update {
            Accepted(total) => {
                if ticket.serial <= self.archive_jobs.get(&app).map_or(0, |s| s.0)
                    || (restore && ticket.serial <= self.archive_restore_serial) { return; }
                if restore {
                    self.archive_restore_serial = ticket.serial;
                    if let Some(prior) = &self.restoring && prior.app_id != app
                        && let Some((_, active)) = self.archive_jobs.get_mut(&prior.app_id)
                        && active.as_ref().is_some_and(|t| t.source.is_none()) { *active = None; }
                    self.backing_up.remove(&app);
                } else if self.restoring.as_ref().is_some_and(|r| r.app_id == app) { self.restoring = None; }
                self.archive_jobs.insert(app, (ticket.serial, Some(ticket.clone())));
                (0, total)
            }
            update => {
                let Some((_, Some(active))) = self.archive_jobs.get(&app) else { return; };
                if !std::sync::Arc::ptr_eq(active, ticket) { return; }
                match update {
                    Bytes(done, total) => (done, total),
                    Finished => {
                        self.archive_jobs.insert(app, (ticket.serial, None));
                        if restore { self.restoring = None; } else { self.backing_up.remove(&app); }
                        return;
                    }
                    Accepted(_) => unreachable!(),
                }
            }
        };
        if restore { self.restoring = Some(RestoreProgress { app_id: app, name: ticket.name.clone(), done_bytes, total_bytes }); }
        else { self.backing_up.insert(app, TransferProgress { done_bytes, total_bytes }); }
    }

    fn retain_room_pages(&mut self, keep: impl Fn(&(GroupChatId, ChatRoomId)) -> bool) {
        self.group_messages.retain(|key, _| keep(key));
        self.group_more_history.retain(|key, _| keep(key));
        self.group_history_frontiers.retain(|key, _| keep(key));
        self.group_history_reads.retain(|(group, room, _), _| keep(&(*group, *room)));
    }

    fn same_management_authority(old: &model::ChatGroup, new: &model::ChatGroup) -> bool {
        old.owner_id == new.owner_id && old.my_rank == new.my_rank
            && old.default_role_id == new.default_role_id && old.my_role_ids == new.my_role_ids
            && old.role_actions == new.role_actions
    }

    fn retire_group_management(&mut self, group: GroupChatId) {
        self.group_invite_links.remove(&group);
        self.group_bans.remove(&group);
        self.group_member_search.remove(&group);
    }

    fn retire_chat_group(&mut self, group: GroupChatId) {
        self.chat_groups.remove(&group);
        self.group_text_roster.remove(&group);
        self.retire_group_management(group);
        self.retain_room_pages(|(id, _)| *id != group);
    }

    fn group_history_allowed(&self, group: GroupChatId, room: ChatRoomId) -> bool {
        self.group_text_roster.get(&group).is_some_and(|raw| raw.contains(&room))
            && self.chat_groups.get(&group).is_some_and(|g| crate::chat_groups::confirmed_room_history(g, room))
    }

    pub fn group_history_status(&self, group: GroupChatId, room: ChatRoomId, before: Option<(u32, u32)>)
        -> Option<(u64, crate::GroupHistoryStatus)>
    {
        if !self.online() || self.phase != Phase::LoggedIn || !self.group_history_allowed(group, room) { return None; }
        let &(ticket, status) = self.group_history_reads.get(&(group, room, before))?;
        (ticket.owner == self.steam_id && ticket.epoch == self.launch_epoch && ticket.current())
            .then_some((ticket.order, status))
    }

    pub fn group_history_cursor(&self, group: GroupChatId, room: ChatRoomId) -> Option<(u32, u32)> {
        let key = (group, room);
        let &(time, ordinal) = self.group_history_frontiers.get(&key)?;
        if time == 0 { return None; }
        let cursor = (u32::try_from(time).ok()?, ordinal);
        (self.group_messages.get(&key)?.iter().filter(|m|
            (m.group_id, m.chat_id, m.time, m.ordinal) == (group, room, time, ordinal)).count() == 1)
            .then_some(cursor)
    }

    pub fn older_group_history(&self, group: GroupChatId, room: ChatRoomId, before: (u32, u32)) -> Option<crate::Command> {
        use crate::GroupHistoryStatus::Loading;
        if !self.online() || self.phase != Phase::LoggedIn || self.steam_id == 0 || self.launch_epoch == 0
            || !self.group_history_allowed(group, room) || self.group_history_cursor(group, room) != Some(before)
            || self.group_more_history.get(&(group, room)) != Some(&true)
            || [None, Some(before)].into_iter().any(|cursor|
                self.group_history_status(group, room, cursor).is_some_and(|(_, status)| status == Loading))
        { return None; }
        Some(crate::Command::LoadGroupHistory { group_id: group, chat_id: room, before: Some(before) })
    }

    fn prune_group_pages(&mut self, group: GroupChatId) {
        // The presentation merge may retain cosmetic metadata; it is not a
        // grant to recreate a removed room or history after permission loss.
        let allowed: std::collections::BTreeSet<_> = self.chat_groups.get(&group).into_iter()
            .flat_map(crate::chat_groups::readable_text_rooms)
            .filter(|room| self.group_text_roster.get(&group).is_some_and(|raw| raw.contains(room))).collect();
        self.retain_room_pages(|(g, room)| *g != group || allowed.contains(room));
    }

    /// The current login's confirmed inventory (emoticons, stickers), as bare names.
    /// No reply, a failed read or a retired login is unknown, not an empty inventory.
    pub fn owned_osk_assets(&self) -> Option<(&[String], &[String])> {
        if self.phase != Phase::LoggedIn || !self.online() || self.account == "demo"
            || self.steam_id == 0 || self.launch_epoch == 0
            || self.osk_inventory.scope != Some((self.steam_id, self.launch_epoch))
        {
            return None;
        }
        let assets = self.osk_inventory.ready.as_ref()?;
        Some((&assets.emoticons, &assets.stickers))
    }

    /// Capture only when opening a review. Re-reading it on confirm would
    /// target a different same-AppId launch after a delayed UI update.
    pub fn stop_review_ticket(&self, app_id: AppId) -> Option<crate::StopReviewTicket> {
        let (ticket, revision) = self.stop_review_binding?;
        (self.phase == Phase::LoggedIn && self.account != "demo" && self.playing == Some(app_id)
            && self.playing_revision == revision && ticket.matches(self.steam_id, self.launch_epoch, app_id))
            .then_some(ticket)
    }
    /// Current instance's ordinary exit readback. Absence of proof never
    /// means that a legacy fallback is allowed.
    pub fn game_exit_status(&self, app_id: AppId) -> crate::GameExitStatus {
        use crate::GameExitStatus::*;
        if self.stop_review_ticket(app_id).is_some() { return Available; }
        self.stop_review_outcome.filter(|(ticket, revision, _)|
            self.phase == Phase::LoggedIn && self.account != "demo"
            && self.playing == Some(app_id) && self.playing_revision == *revision
            && ticket.matches(self.steam_id, self.launch_epoch, app_id))
            .map(|(_, _, status)| status).unwrap_or(Unavailable)
    }
    /// Invalidate only secondary authority; never modify the ordinary Closing
    /// receipt or manufacture a terminal game lifecycle event.
    pub fn retire_force_exit_review(&mut self) -> Option<crate::ForceExitReviewTicket> {
        let active = self.force_exit_review_binding.take().map(|(ticket, _)| ticket);
        for ordinary in [active.map(|ticket| ticket.ordinary),
            self.stop_review_binding.map(|(ticket, _)| ticket),
            self.stop_review_outcome.map(|(ticket, _, _)| ticket)].into_iter().flatten() {
            self.force_exit_ordinary_floor = self.force_exit_ordinary_floor.max(ordinary.route_nonce);
        }
        if let Some(ticket) = active {
            self.force_exit_review_floor = self.force_exit_review_floor.max(ticket.nonce);
        }
        active
    }

    fn force_exit_origin_current(&self, ordinary: crate::StopReviewTicket) -> bool {
        ordinary.route_nonce > self.force_exit_ordinary_floor && self.online()
            && !self.fresh_other_device_playing().is_some_and(|(blocked, app)|
                blocked && app.is_none_or(|app| app == ordinary.app_id))
            && !crate::family::copy_occupancy(self, ordinary.app_id)
                .is_some_and(|report| report.in_use_by_others() != 0)
    }

    /// A pending ordinary Closing receipt is necessary but never sufficient.
    pub fn force_exit_review_ticket(&self, app_id: AppId) -> Option<crate::ForceExitReviewTicket> {
        let (ticket, revision) = self.force_exit_review_binding?;
        (self.game_exit_status(app_id) == crate::GameExitStatus::Closing
            && self.force_exit_origin_current(ticket.ordinary)
            && self.playing_revision == revision
            && ticket.matches(self.steam_id, self.launch_epoch, app_id)
            && self.stop_review_outcome == Some((ticket.ordinary, revision, crate::GameExitStatus::Closing)))
            .then_some(ticket)
    }

    fn retire_voice(&mut self) {
        self.voice = Default::default();
        self.voice_settings = Default::default();
        self.voice_duplex_floor = 0;
        self.voice_devices = None;
        self.voice_call_scope = None;
        self.voice_session_scope = None;
        self.voice_ended = None;
        self.voice_problem = None;
    }

    pub fn download_held(&self, id: AppId) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.held.has(id) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = id; false }
    }

    // Download history is keyed by app, not by request. Retire the previous
    // result as soon as the next request is accepted, even before its first tick.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn retire_download_result(&mut self, id: AppId) {
        if self.downloads.get(&id).is_some_and(|d| matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)) {
            self.downloads.remove(&id);
        }
    }

    // Viewer-specific caches are not authoritative offline, even when their
    // keys name a friend, room, or profile rather than the current viewer.
    fn retire_detail_news(&mut self) {
        self.detail_news_identity = None;
        self.detail_news_pending.clear();
        for snapshot in self.detail_news_snapshots.values() { snapshot.retire(); }
        self.detail_news_snapshots.clear();
        self.app_user_news.clear();
    }

    fn retire_detail_social(&mut self) {
        self.friends_gameplay.clear();
        self.retire_detail_news();
    }

    /// Once per cached app and language; reconnect or account change invalidates pending reads.
    pub fn request_detail_social(&mut self, app_id:AppId, lang:&str) -> Vec<crate::Command> {
        if app_id==0 || self.phase!=Phase::LoggedIn || self.steam_id==0 || self.account=="demo" || !self.online() {return Vec::new();}
        let lang=crate::detail_social::language(lang);
        let mut commands=Vec::new();
        if !self.friends_gameplay.contains_key(&app_id) {
            self.friends_gameplay.insert(app_id,None);
            commands.push(crate::Command::LoadFriendsGameplayInfo{app_id});
        }
        let key=(app_id,lang.clone());
        if !self.app_user_news.contains_key(&key) {
            commands.extend(self.refresh_app_user_news(app_id, &lang));
        }
        commands
    }

    /// Initial read, exact confirmed-post readback, and explicit failed-feed
    /// retry all use one generation source. A replacement is pending before
    /// dispatch and an older success OR error cannot overwrite it.
    pub fn refresh_app_user_news(&mut self, app_id: AppId, lang: &str) -> Option<crate::Command> {
        if !self.accepts_detail(self.steam_id, app_id)
            || self.detail_news_identity != Some((self.steam_id, self.launch_epoch))
        { return None; }
        let language = crate::detail_social::language(lang);
        let read = crate::DetailNewsRead::issue(self.steam_id, self.launch_epoch, app_id, language.clone())?;
        let key = (app_id, language.clone());
        if let Some(old) = self.detail_news_snapshots.remove(&key) { old.retire(); }
        self.app_user_news.insert(key.clone(), None);
        // The presentation cache's true eviction order is authoritative.
        // Pending metadata must not resurrect an evicted cache entry, nor
        // independently evict a pending key that is still being displayed.
        let cache = &self.app_user_news;
        self.detail_news_pending.retain(|k, _| cache.contains_key(k));
        self.detail_news_snapshots.retain(|k, snapshot| {
            let retain = cache.contains_key(k);
            if !retain { snapshot.retire(); }
            retain
        });
        self.detail_news_pending.insert(key, read.clone());
        Some(crate::Command::LoadAppUserNews { app_id, language, read })
    }

    pub(crate) fn detail_news_snapshot(&self, app: AppId, language: &str) -> Option<&DetailNewsSnapshot> {
        if !self.accepts_detail(self.steam_id, app)
            || self.detail_news_identity != Some((self.steam_id, self.launch_epoch))
        { return None; }
        let key = (app, language.to_owned());
        if !matches!(self.app_user_news.get(&key), Some(Some(Ok(_)))) { return None; }
        let snapshot = self.detail_news_snapshots.get(&key)?;
        (snapshot.is_live() && snapshot.read.matches(self.steam_id, self.launch_epoch, app, language))
            .then_some(snapshot)
    }

    fn accepts_detail(&self, owner:SteamId, app_id:AppId)->bool {
        self.online() && self.phase==Phase::LoggedIn && owner!=0 && self.steam_id==owner && self.account!="demo" && app_id!=0
    }

    fn may_show_direct_history(&self, owner:SteamId, epoch:u64, friend:SteamId)->bool {
        owner!=0 && epoch!=0 && friend!=0 && friend!=owner && self.steam_id==owner
            && self.launch_epoch==epoch && self.online() && self.phase==Phase::LoggedIn
            && self.account!="demo" && self.friends.get(&friend)==Some(&Relationship::Friend)
    }
    /// Only a successful server response for this still-authorized current
    /// peer may expose a cursor, even when another conversation is cached.
    pub fn friend_history_page(&self,friend:SteamId)->(Option<(u32,u32)>,bool,Option<u64>) {
        if self.may_show_direct_history(self.steam_id,self.launch_epoch,friend)
            && self.direct_history.identity()==Some((self.steam_id,self.launch_epoch,friend))
        {
            let (cursor,more,failure)=self.direct_history.view();
            if self.chats.contains_key(&friend) {(cursor,more,failure)} else {(None,false,failure)}
        } else { (None,false,None) }
    }
    /// In-memory anchor ordinals, in the exact projected row order. Confirmed
    /// same-second twins stay distinct. Unknown/local rows get no invented ID.
    pub fn friend_history_anchor_ordinals(&self, friend:SteamId)->Option<Vec<Option<u32>>> {
        if !self.may_show_direct_history(self.steam_id,self.launch_epoch,friend) {return None}
        let known=self.direct_history_rows.get(&friend)?;
        let messages=self.chats.get(&friend)?;
        let mut by_row:BTreeMap<(u64,SteamId),Vec<(u32,&ChatMessage)>>=BTreeMap::new();
        for (&((t,ord),from),m) in known {
            by_row.entry((t.into(),from)).or_default().push((ord,m));
        }
        Some(messages.iter().map(|m| {
            let candidates=by_row.get_mut(&(m.time,m.from))?;
            let i=candidates.iter().position(|(_,r)|same_direct_payload(r,m))?;
            Some(candidates.remove(i).0)
        }).collect())
    }
    pub fn friend_history_revision(&self,friend:SteamId)->Option<u64>{
        let (cursor,more,_)=self.friend_history_page(friend);
        if !more || cursor.is_none() {return None} self.direct_history.revision()
    }
    pub fn older_friend_history(&self,friend:SteamId,key:(u32,u32))->Option<crate::Command>{
        let (current,more,_)=self.friend_history_page(friend);
        if !more || current!=Some(key) {return None}
        Some(crate::Command::ReadOlderDirectHistory(self.direct_history.at(key)?))
    }

    fn retire_private_social(&mut self) {
        self.retire_detail_social();
        self.family = None;
        self.family_running = None;
        self.family_copy_index = None;
        self.family_missing_row_fence = None;
        self.family_action = None;
        self.session_coplay.clear();
        self.recent_players = None;
        self.retire_recent_players_reads();
        self.groups.clear();
        // These keys identify the subject or cursor, not the viewer.
        // Revoke shared in-flight Home receipts before replacing the cache.
        self.hub.retire_home_activity();
        self.hub = Default::default();
        self.profiles.clear();
        self.retire_profile_page_reads();
        self.comments.clear();
        self.showcases.clear();
        self.aliases.clear();
        self.vanity_ids.clear();
        self.badges.clear();
        self.reviews.clear();
        self.card_sets.clear();
        self.direct_history=Default::default();
        self.direct_history_rows.clear();
        self.chats.clear();
        self.unread.clear();
        self.typing.clear();
        self.chat_groups.clear();
        self.group_text_roster.clear();
        self.group_messages.clear();
        self.group_more_history.clear();
        self.group_history_frontiers.clear();
        self.group_history_reads.clear();
        self.group_invite_previews.clear();
        self.group_invite_links.clear();
        self.group_bans.clear();
        self.group_member_search.clear();
    }

    pub fn fresh_other_device_playing(&self) -> Option<(bool, Option<AppId>)> {
        self.online().then_some(())?;
        self.other_device_playing.filter(|(_, _, at)| at.elapsed() <= std::time::Duration::from_secs(60))
            .map(|(blocked, app_id, _)| (blocked, app_id))
    }
    pub fn matches_launch_receipt(&self, scope: &crate::LaunchScope) -> bool {
        self.steam_id != 0 && self.steam_id == scope.owner && self.launch_epoch == scope.login_epoch
            && self.launch_scope.is_some_and(|current| current.same_turn(scope) && scope.phase >= current.phase)
    }

    /// Render/arm with the actor-issued scope, never with just the visible AppId.
    pub fn pending_launch_cancel_scope(&self, app_id: AppId) -> Option<crate::LaunchScope> {
        let scope = self.launch_scope?;
        (self.phase == Phase::LoggedIn
            && self.steam_id != 0 && self.steam_id == scope.owner
            && self.launch_epoch != 0 && self.launch_epoch == scope.login_epoch
            && app_id != 0 && app_id == scope.app_id && scope.turn != 0
            && self.launching == Some(app_id) && self.playing != Some(app_id)
            && matches!(self.launch_outcome, Some(crate::LaunchOutcome::Begun | crate::LaunchOutcome::Advanced)))
            .then_some(scope)
    }

    pub fn accepts_pending_launch_cancel(&self, original: &crate::LaunchScope) -> bool {
        self.pending_launch_cancel_scope(original.app_id)
            .is_some_and(|current| current.same_turn(original))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn pending_cancel_copy_ticket(&self, scope: &crate::LaunchScope) -> Option<&crate::LaunchCopyTicket> {
        if !self.accepts_pending_launch_cancel(scope) { return None; }
        let receipt = self.launch_copy_receipt.as_ref()?;
        matches!(receipt.status, crate::LaunchCopyStatus::Accepted(accepted) if scope.same_turn(&accepted))
            .then_some(&receipt.ticket)
    }

    /// Installed-copy views cannot cancel another volume's currently preparing title.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn pending_launch_cancel_for_copy(&self, game: &model::InstalledGame) -> Option<crate::LaunchScope> {
        let scope = self.pending_launch_cancel_scope(game.app_id)?;
        self.pending_cancel_copy_ticket(&scope)?.matches_row(game).then_some(scope)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn accepts_pending_launch_cancel_for_copy(&self, scope: &crate::LaunchScope, game: &model::InstalledGame) -> bool {
        self.pending_cancel_copy_ticket(scope)
            .is_some_and(|ticket| ticket.matches_row(game) && ticket.current_copy())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn accepts_pending_launch_cancel_from_ticket(&self, scope: &crate::LaunchScope, original: &crate::LaunchCopyTicket) -> bool {
        self.pending_cancel_copy_ticket(scope)
            .is_some_and(|ticket| ticket.same_attempt(original) && ticket.current_copy())
    }

    pub fn clear_cloud_hold_cancel_rejected(&mut self, scope: &crate::LaunchScope) {
        if self.cloud_hold_cancel_rejected.as_ref() == Some(scope) { self.cloud_hold_cancel_rejected = None; }
    }

    fn retire_cloud_choice_views(&mut self) {
        self.cloud_syncing.clear();
        self.cloud.clear();
        self.cloud_readouts.clear();
        self.cloud_remote_overlap_turns.clear();
        self.cloud_source_reads.clear();
        self.cloud_source_rejected.clear();
        self.held_cloud_check.clear();
        self.cloud_review_origins.clear();
        self.cloud_choice_receipts.clear();
        self.cloud_choice_acceptances.clear();
        self.cloud_choice_begun.clear();
        self.cloud_terminal_inbox.clear();
        self.cloud_terminal_seen.clear();
        self.dlc_plan_receipts.clear();
        self.cloud_hold_cancel_rejected = None;
    }

    fn receive_cloud_choice(&mut self, ticket: &crate::CloudChoiceTicket, status: &crate::CloudChoiceStatus) {
        use crate::CloudChoiceStatus::*;
        if !self.online() || self.steam_id == 0 || self.steam_id != ticket.owner()
            || self.launch_epoch != ticket.epoch() || ticket.request_id() == 0 { return; }
        let id = ticket.request_id();
        if self.cloud_terminal_seen.contains(&id) { return; }
        if let Accepted { scope } = status {
            if ticket.origin().is_some() != scope.is_some()
                || scope.is_some_and(|s| s.owner != ticket.owner() || s.login_epoch != ticket.epoch()
                    || s.app_id != ticket.app_id() || s.phase != crate::LaunchPhase::Cloud)
            { return; }
        }
        if let Some((old, prior)) = self.cloud_choice_receipts.get(&id) {
            if old != ticket || matches!(prior, Cancelled | Rejected(_) | Failed(_) | Completed { .. }) { return; }
            if matches!(prior, Irrevocable) && matches!(status, Accepted { .. } | CancelRejected(_) | Cancelled) { return; }
        }
        if let Accepted { scope } = status {
            if scope.is_some_and(|s| s.turn == 0 || ticket.origin().is_some_and(|old| s.turn < old.turn)) {
                return;
            }
            if self.cloud_choice_acceptances.get(&id).is_some_and(|(old, expected)| old != ticket || expected != scope) {
                return;
            }
            self.cloud_choice_acceptances.insert(id, (ticket.clone(), *scope));
        }
        self.cloud_choice_receipts.insert(id, (ticket.clone(), status.clone()));
        if matches!(status, Cancelled | Rejected(_) | Failed(_) | Completed { .. }) {
            self.cloud_terminal_seen.insert(id);
            self.cloud_terminal_inbox.push((ticket.clone(), status.clone()));
        }
        // Bounded session readout, not durable history. Receipts do not outlive the account.
        while self.cloud_choice_receipts.len() > 64 {
            let Some(oldest) = self.cloud_choice_receipts.keys().next().copied() else { break };
            self.cloud_choice_receipts.remove(&oldest);
            self.cloud_choice_acceptances.remove(&oldest);
        }
    }

    /// Accept only the actor's exact ticket and its actual admitted scope.
    /// Ordinary held synchronization allocates a new Cloud Begun, whereas
    /// bypass accepts the original holder before continuing and manual
    /// synchronization has no launch scope. Neither order of events guesses
    /// a successor from the origin's numeric turn.
    pub fn cloud_choice_accepted(&self, ticket: &crate::CloudChoiceTicket, scope: Option<crate::LaunchScope>, bypass: bool) -> bool {
        if !self.online() || self.phase != Phase::LoggedIn || self.steam_id == 0
            || self.steam_id != ticket.owner() || self.launch_epoch != ticket.epoch()
            || !self.cloud_choice_acceptances.get(&ticket.request_id()).is_some_and(|(t, s)| t == ticket && *s == scope) {
            return false;
        }
        match (ticket.origin(), scope, bypass) {
            (None, None, false) => true,
            (Some(origin), Some(accepted), true) => origin == accepted,
            (Some(origin), Some(accepted), false) => {
                accepted.turn > origin.turn
                    && accepted.owner == origin.owner && accepted.login_epoch == origin.login_epoch
                    && accepted.app_id == origin.app_id && accepted.phase == crate::LaunchPhase::Cloud
                    && self.cloud_choice_begun.get(&accepted.turn) == Some(&accepted)
                    && self.launch_scope.is_some_and(|live| live.same_turn(&accepted))
            }
            _ => false,
        }
    }

    /// Current-login terminal notifications are consumed exactly once, even if
    /// the reviewed modal has closed or the game-mode surface changed.
    /// Keep the receipt itself for any still-visible watcher.
    pub fn take_cloud_choice_terminal_receipts(&mut self) -> Vec<(crate::CloudChoiceTicket, crate::CloudChoiceStatus)> {
        let mut pending = std::mem::take(&mut self.cloud_terminal_inbox);
        pending.retain(|(ticket, _)| self.online() && self.steam_id != 0
            && self.steam_id == ticket.owner() && self.launch_epoch == ticket.epoch());
        pending
    }

    fn retire_avatar_motion(&mut self) {
        self.avatar_motion_identity = None;
        self.avatar_motion_profiles.clear();
    }

    fn avatar_motion_current(&self) -> bool {
        self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
            && self.steam_id != 0 && self.launch_epoch != 0
            && self.avatar_motion_identity == Some((self.steam_id, self.launch_epoch))
    }

    /// Only the existing, exact subject's animation metadata, received on
    /// this authenticated transport. No lookup or request is initiated.
    pub fn current_profile_avatar_motion(&self, subject: SteamId) -> Option<(Option<&str>, Option<&str>)> {
        if subject == 0 || !self.avatar_motion_current() {
            return None;
        }
        let proof = self.avatar_motion_profiles.get(&subject)?;
        let profile = self.profiles.get(&subject)?;
        if profile.steam_id != subject
            || profile.animated_avatar != proof.0 || profile.avatar_frame != proof.1 {
            return None;
        }
        Some((proof.0.as_deref(), proof.1.as_deref()))
    }

    fn retire_recent_players_reads(&mut self) {
        self.recent_players_scope = None;
        self.recent_players_turn = None;
        // Do not clear the displayed same-owner cache or the independently
        // accumulated coplay. Existing identity/offline retirement owns those.
    }

    fn recent_players_ticket_current(&self, ticket: crate::RecentPlayersReadTicket) -> bool {
        self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
            && ticket.owner != 0 && ticket.epoch != 0 && ticket.ordinal != 0
            && (self.steam_id, self.launch_epoch) == (ticket.owner, ticket.epoch)
            && self.recent_players_scope == Some((ticket.owner, ticket.epoch))
    }

    fn start_recent_players_read(&mut self, ticket: crate::RecentPlayersReadTicket) {
        if !self.recent_players_ticket_current(ticket)
            || self.recent_players_turn.is_some_and(|(old, _)| old.ordinal >= ticket.ordinal)
        {
            return;
        }
        // An explicit refresh does not erase the already displayed rows.
        self.recent_players_turn = Some((ticket, true));
    }

    fn finish_recent_players_read(&mut self, ticket: crate::RecentPlayersReadTicket,
        result: &Result<Vec<model::RecentPlayer>, String>)
    {
        if !self.recent_players_ticket_current(ticket) || self.recent_players_turn != Some((ticket, true)) {
            return;
        }
        self.recent_players_turn = Some((ticket, false));
        // The latest actual failure and explicit empty response still have
        // their original meanings. Neither updates local session_coplay.
        self.recent_players = Some(result.clone());
    }

    fn retire_startup_movies(&mut self) {
        self.startup_movies_identity = None;
        self.startup_movies_receipt = None;
        if let Some(Ok(edit)) = self.profile_edit.as_mut() {
            edit.startup_movies.clear();
            edit.startup_movies_owner = 0;
            edit.startup_movies_epoch = 0;
        }
    }

    fn startup_movies_current(&self, epoch: u64) -> bool {
        self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
            && self.steam_id != 0 && epoch != 0 && self.launch_epoch == epoch
            && self.startup_movies_identity == Some((self.steam_id, epoch))
    }

    fn startup_movie_ticket_current(&self, ticket: model::StartupMovieTicket) -> bool {
        ticket.owner == self.steam_id && ticket.generation != 0
            && self.startup_movies_current(ticket.epoch)
    }

    fn start_startup_movie_read(&mut self, ticket: model::StartupMovieTicket) {
        if !self.startup_movie_ticket_current(ticket)
            || self.startup_movies_receipt.as_ref().is_some_and(|old| old.ticket.generation >= ticket.generation)
        {
            return;
        }
        self.startup_movies_receipt = Some(model::StartupMovieReceipt {
            ticket, status: model::StartupMovieStatus::Pending,
        });
    }

    fn finish_startup_movie_read(
        &mut self, ticket: model::StartupMovieTicket,
        result: &Result<model::StartupMovieInventory, model::StartupMovieFailure>,
    ) {
        if !self.startup_movie_ticket_current(ticket) { return; }
        let Some(receipt) = self.startup_movies_receipt.as_mut() else { return; };
        if receipt.ticket != ticket || !matches!(receipt.status, model::StartupMovieStatus::Pending) { return; }
        receipt.status = match result {
            Ok(inventory) => model::StartupMovieStatus::Ready(inventory.clone()),
            Err(error) => model::StartupMovieStatus::Failed(*error),
        };
    }

    /// None means no authenticated current request. Pending, failed and a
    /// successful empty CM category are different states; none grants old authority.
    pub fn startup_movies_receipt(&self) -> Option<&model::StartupMovieReceipt> {
        self.startup_movies_receipt.as_ref().filter(|receipt| self.startup_movie_ticket_current(receipt.ticket))
    }

    /// Current independent CM inventory (including owned entries whose media
    /// is unavailable). Consumers must require a validated URL before decode.
    pub fn owned_startup_movies(&self) -> Option<&[model::ProfileItemChoice]> {
        match &self.startup_movies_receipt()?.status {
            model::StartupMovieStatus::Ready(inventory) => Some(inventory.choices()),
            _ => None,
        }
    }

    /// The legacy profile editor's own authenticated readback remains the
    /// authority for its Point Reward inventory. A movie-only read cannot
    /// authorize an unrelated profile/points response.
    pub fn profile_owned_items_current(&self) -> bool {
        self.profile_edit.as_ref().and_then(|edit| edit.as_ref().ok()).is_some_and(|edit|
            self.startup_movies_current(edit.startup_movies_epoch)
                && edit.owned_startup_movies(self.steam_id).is_some())
    }

    fn apply_profile_edit(&mut self, r: &Result<model::ProfileEdit, String>) {
        let Ok(edit) = r else {
            // Existing actor latest-read gate applies to legacy errors.
            self.profile_edit = Some(r.clone());
            return;
        };
        if edit.startup_movies_epoch != 0
            && (!self.startup_movies_current(edit.startup_movies_epoch)
                || (edit.startup_movies_owner != 0 && edit.startup_movies_owner != self.steam_id))
        {
            return; // Never let an explicitly stale reply replace current profile data.
        }
        let mut edit = edit.clone();
        if !self.startup_movies_current(edit.startup_movies_epoch)
            || edit.startup_movies_owner != self.steam_id
            || edit.startup_movies_owner == 0
        {
            edit.startup_movies.clear();
            edit.startup_movies_owner = 0;
            edit.startup_movies_epoch = 0;
        }
        self.profile_edit = Some(Ok(edit));
    }

    fn retire_store_recs(&mut self) {
        self.store_recs = None;
        self.store_recs_identity = None;
        self.store_recs_ticket = None;
        self.store_recs_failed_bits = None;
    }

    fn store_recs_current(&self, ticket: &crate::store_recs::StoreRecsTicket) -> bool {
        self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
            && self.steam_id != 0 && self.steam_id == ticket.owner
            && self.launch_epoch != 0 && self.launch_epoch == ticket.launch_epoch
            && self.store_recs_identity == Some((ticket.owner, ticket.launch_epoch))
            && ticket.attempt != 0 && !ticket.language.trim().is_empty()
    }

    fn store_recs_view(&self, language: &str) -> bool {
        self.store_recs_ticket.as_ref().is_some_and(|t| t.language == language && self.store_recs_current(t))
    }

    /// Current-language data from the exact latest actor attempt; an empty
    /// successful response is Some(empty), never an all-failed substitute.
    pub fn store_recs_for(&self, language: &str) -> Option<&model::StoreRecommendations> {
        if !self.store_recs_view(language) || self.store_recs_failed_bits.is_none_or(|b| b == 0x3f) { return None; }
        self.store_recs.as_ref()
    }

    pub fn store_recs_pending(&self, language: &str) -> bool {
        self.store_recs_view(language) && self.store_recs_failed_bits.is_none()
    }

    pub fn store_recs_failed(&self, language: &str) -> u8 {
        if self.store_recs_view(language) { self.store_recs_failed_bits.unwrap_or(0) } else { 0 }
    }

    pub fn matches_applied_launch_outcome(&self, scope: &crate::LaunchScope, outcome: &crate::LaunchOutcome) -> bool {
        self.matches_launch_receipt(scope) && self.launch_scope == Some(*scope)
            && self.launch_outcome.as_ref() == Some(outcome)
    }

    /// Issue the weak receipt identity for an explicit live profile retry.
    /// Construction is local and performs no request.
    pub fn begin_profile_review_retry(&self, subject: SteamId, page: u32)
        -> Option<(std::sync::Arc<()>, crate::ProfileReviewRequest)>
    {
        let owner = std::sync::Arc::new(());
        let request = crate::ProfileReviewRequest { viewer: self.steam_id, login: self.launch_epoch,
            subject, page, connection: std::sync::Arc::downgrade(&self.profile_review_connection),
            request: std::sync::Arc::downgrade(&owner) };
        self.profile_review_request_current(&request).then_some((owner, request))
    }

    pub fn profile_review_request_current(&self, request: &crate::ProfileReviewRequest) -> bool {
        self.phase == Phase::LoggedIn && self.account != "demo"
            && self.profile_review_login == Some((self.steam_id, self.launch_epoch))
            && request.current(self.steam_id, self.launch_epoch, self.online())
            && request.connection.ptr_eq(&std::sync::Arc::downgrade(&self.profile_review_connection))
    }

    pub fn scoped_profile_review_for(&self, request: &crate::ProfileReviewRequest)
        -> Option<&Result<model::UserReviews, String>>
    {
        if !self.profile_review_request_current(request) { return None; }
        let (receipt, result) = self.scoped_profile_reviews.get(&(request.request.as_ptr() as usize))?;
        receipt.same_request(request).then_some(result)
    }

    pub fn comment_page_scope(&self) -> Option<(SteamId, u64)> {
        let identity = (self.steam_id, self.launch_epoch);
        (self.phase == Phase::LoggedIn && self.account != "demo" && self.online()
            && self.comment_page_login == Some(identity)).then_some(identity)
    }

    pub fn comment_page(&self, read: crate::social::CommentPageRead) -> Option<&Result<model::Comments, String>> {
        self.comment_pages.result(self.comment_page_scope(), read)
    }

    pub fn comment_page_needs_refresh(&self, read: crate::social::CommentPageRead) -> bool {
        self.comment_pages.needs_refresh(self.comment_page_scope(), read)
    }

    fn retire_profile_page_reads(&mut self) {
        // Only retire a generation at an actual scope boundary. Independent
        // profiles may start in either order during a live connection.
        self.profile_page_retired_sequence = self.profile_page_retired_sequence.max(self.profile_page_highwater);
        self.profile_page_reads.clear();
        self.profile_pages.clear();
    }

    fn profile_page_read_current(&self, read: model::ProfilePageRead) -> bool {
        self.phase == Phase::LoggedIn && self.account != "demo" && self.online()
            && read.current(self.steam_id, self.launch_epoch)
    }

    fn start_profile_page_read(&mut self, read: model::ProfilePageRead) {
        if !self.profile_page_read_current(read)
            || read.sequence <= self.profile_page_retired_sequence
            || self.profile_page_reads.get(&read.subject).is_some_and(|(old, _)| old.sequence >= read.sequence)
        { return; }
        self.profile_page_highwater = self.profile_page_highwater.max(read.sequence);
        self.profile_page_reads.insert(read.subject, (read, false));
        self.profile_pages.remove(&read.subject);
    }

    fn finish_profile_page_read(&mut self, read: model::ProfilePageRead, result: &Result<model::ProfilePage, String>) {
        if !self.profile_page_read_current(read) { return; }
        let Some((current, settled)) = self.profile_page_reads.get_mut(&read.subject) else { return; };
        if *current != read || *settled { return; }
        *settled = true;
        self.profile_pages.insert(read.subject, result.clone());
    }

    /// Only an actually admitted and settled request can acknowledge a page.
    pub fn profile_page_receipt(&self, read: model::ProfilePageRead) -> Option<&Result<model::ProfilePage, String>> {
        if !self.profile_page_read_current(read) { return None; }
        self.profile_page_reads.get(&read.subject)
            .filter(|(current, settled)| *current == read && *settled)?;
        self.profile_pages.get(&read.subject)
    }

    fn current_review_owner(&self)->bool{
        self.phase==Phase::LoggedIn && self.account!="demo" && self.online()
            && self.profile_review_login==Some((self.steam_id,self.launch_epoch))
            && self.steam_id!=0 && self.launch_epoch!=0
    }

    pub fn ordinary_profile_review_applied(&self,read:&crate::ProfileReviewRead)->bool{
        self.current_review_owner() && read.terminal_scope_for(self.steam_id).is_some()
            && read.current(self.steam_id,self.launch_epoch,true)
            && self.ordinary_profile_reads.get(&(read.subject,read.page))
                .is_some_and(|(admitted,settled)|*settled&&admitted.same_read(read))
    }

    fn apply_ordinary_profile_read(&mut self,read:&crate::ProfileReviewRead){
        // A duplicate or currently rejected application cannot carry an old
        // accepted terminal marker into the subsequent UI event handler.
        read.accepted.store(false,std::sync::atomic::Ordering::Release);
        if !self.current_review_owner() || !read.current(self.steam_id,self.launch_epoch,true){return;}
        let key=(read.subject,read.page);
        if let Some(result)=&read.result{
            let Some((admitted,settled))=self.ordinary_profile_reads.get_mut(&key) else{return;};
            if *settled || !admitted.same_read(read){return;}
            *settled=true;
            self.reviews.insert(key,result.clone());
            read.accepted.store(true,std::sync::atomic::Ordering::Release);
        }else{
            if let Some((previous,_))=self.ordinary_profile_reads.get(&key){
                // Reject any overlap/duplicate on this still-living source.
                // A new actor connection has a distinct weak token; an old
                // one cannot rearm after the actor Scope has been retired.
                if previous.connection.ptr_eq(&read.connection) && previous.order>=read.order{return;}
                if !previous.connection.ptr_eq(&read.connection)
                    && previous.current(self.steam_id,self.launch_epoch,true){return;}
                previous.accepted.store(false,std::sync::atomic::Ordering::Release);
            }
            self.ordinary_profile_reads.insert(key,(read.clone(),false));
            self.reviews.remove(&key);
        }
    }

    fn retire_profile_review_receipts(&mut self) {
        self.profile_review_connection.store(true, std::sync::atomic::Ordering::Release);
        self.profile_review_connection = Default::default();
        self.scoped_profile_reviews.clear();
        for (_, (read,_)) in self.ordinary_profile_reads.iter(){
            read.accepted.store(false,std::sync::atomic::Ordering::Release);
        }
        self.ordinary_profile_reads.clear();
        self.scoped_app_reviews.clear();
        if self.account!="demo"{self.reviews.clear();}
    }

    /// Respond only to the owner of an exact live request, not another
    /// cursor, language, filter, page visit, or signed-in viewer.
    pub fn scoped_app_reviews_for(&self, request: &std::sync::Arc<()>)
        -> Option<&Result<model::AppReviews, String>>
    {
        let key = std::sync::Arc::as_ptr(request) as usize;
        let (receipt, result) = self.scoped_app_reviews.get(&key)?;
        receipt.ptr_eq(&std::sync::Arc::downgrade(request)).then_some(result)
    }

    /// New rows cannot reuse a receipt rendered for another installed copy.
    /// The actor provides the selected and canonical paths; this read does no I/O.
    pub fn launch_preparation_for(&self, app_id: AppId, install_dir: &std::path::Path)
        -> Option<&crate::LaunchPreparationReceipt>
    {
        self.launch_preparation.as_ref().filter(|r| {
            r.ticket.scope.app_id == app_id && self.matches_launch_receipt(&r.ticket.scope)
                && (r.selected_dir == install_dir || r.ticket.canonical_copy == install_dir)
        })
    }

    fn apply_preparation(&mut self, r: &crate::LaunchPreparationReceipt) {
        use crate::LaunchPreparationStage::*;
        let exact_late_reap = r.stage == ShaderReaped && self.launch_preparation.as_ref()
            .is_some_and(|old| old.stage == ShaderReapFailed && old.ticket == r.ticket);
        if !self.matches_launch_receipt(&r.ticket.scope) || r.ticket.worker == 0
            || r.sequence == 0 || r.ticket.canonical_copy.as_os_str().is_empty()
            || (self.launch_outcome.as_ref().is_some_and(crate::LaunchOutcome::terminal) && !exact_late_reap)
            || (r.stage == ShaderReaped && !exact_late_reap)
        {
            return;
        }
        if let Some(old) = &self.launch_preparation {
            if old.ticket.worker > r.ticket.worker
                || (old.ticket.worker == r.ticket.worker && (old.ticket != r.ticket || old.sequence >= r.sequence))
            {
                return;
            }
        }
        let mut receipt = r.clone();
        if !matches!(r.stage, ShaderCompiling { .. }) || r.skip.as_ref() != Some(&r.ticket) {
            receipt.skip = None;
        }
        self.launch_preparation = Some(receipt);
    }

    fn clear_legacy_launch_preparation(&mut self, app_id: AppId) {
        self.install_script.remove(&app_id);
        self.shader_compiling.remove(&app_id);
    }

    fn apply_launch_receipt(&mut self, scope: crate::LaunchScope, outcome: &crate::LaunchOutcome) {
        use crate::LaunchOutcome::*;
        if self.phase != Phase::LoggedIn || self.steam_id == 0 || self.steam_id != scope.owner
            || self.launch_epoch != scope.login_epoch || scope.app_id == 0 || scope.turn == 0 { return; }
        if matches!(outcome, Begun) {
            if self.launch_scope.is_some_and(|old| old.turn >= scope.turn) { return; }
            self.cloud_hold_cancel_rejected = None;
            self.launch_preparation = None;
            self.launch_scope = Some(scope);
            self.launch_outcome = Some(Begun);
            self.launching = Some(scope.app_id);
            if scope.phase == crate::LaunchPhase::Cloud {
                self.cloud_choice_begun.insert(scope.turn, scope);
                while self.cloud_choice_begun.len() > 64 {
                    let Some(oldest) = self.cloud_choice_begun.keys().next().copied() else { break };
                    self.cloud_choice_begun.remove(&oldest);
                }
            }
        } else if self.matches_launch_receipt(&scope) &&
            (!self.launch_outcome.as_ref().is_some_and(crate::LaunchOutcome::terminal)
                || (self.launch_scope == Some(scope) && self.launch_outcome == Some(HeldCloudReview) && matches!(outcome, Cancelled))) {
            self.cloud_hold_cancel_rejected = None;
            self.launch_scope = Some(scope);
            self.launch_outcome = Some(outcome.clone());
            if let Some(r) = &mut self.launch_preparation {
                if outcome.terminal() { r.skip = None; }
            }
            if matches!(outcome, Cancelled | Started) { self.launch_preparation = None; }
            if matches!(outcome, Cancelled | Started | Failed(_)) {
                // Leave an exact ShaderReapFailed receipt available for its
                // later ShaderReaped proof; only the legacy rows go away.
                self.clear_legacy_launch_preparation(scope.app_id);
            }
            // Negative evidence only for the presentation exception after an
            // actually accepted scoped rejection. The launch itself is not changed.
            if matches!(outcome, Failed(_) | CloudFailed(_))
                && crate::family::owned_app_missing_running_row(self, scope.app_id)
            {
                crate::family::fence_missing_row(self, scope.app_id);
            }
            if outcome.terminal() && self.launching == Some(scope.app_id) { self.launching = None; }
            if matches!(outcome, Cancelled) { self.cloud_review_origins.remove(&scope.app_id); }
        }
    }

    pub fn cloud_pending_readout(&self) -> &crate::cloud::CloudPendingReadout {
        self.cloud_pending_paired.as_ref().unwrap_or(&crate::cloud::CloudPendingReadout::Unauthenticated)
    }

    /// Exact failed queue-read identity, not access to an empty or stale queue.
    pub fn failed_cloud_pending_key(&self) -> Option<crate::cloud::CloudPendingKey> {
        let key = self.cloud_pending_key?;
        (self.online() && self.phase == Phase::LoggedIn && self.account != "demo"
            && key.owner != 0 && key.owner == self.steam_id && key.login_epoch != 0
            && key.login_epoch == self.launch_epoch && key.login_epoch == self.cloud_pending_epoch
            && key.connection != 0 && key.read != 0
            && matches!(self.cloud_pending_readout(), crate::cloud::CloudPendingReadout::Failed)).then_some(key)
    }

    /// Pure projection for the before-apply hook; the same reducer is used by apply.
    pub fn cloud_pending_readout_after(&self, event: &Event) -> crate::cloud::CloudPendingReadout {
        use crate::cloud::{CloudPendingPublicationState as P, CloudPendingReadout as R};
        match event {
            Event::Connecting | Event::LoginCancelled | Event::LoginFailed(_) | Event::LoggedOut { .. } => R::Unauthenticated,
            Event::LoggedIn { .. } => if self.online() { R::Loading } else { R::Stale },
            Event::LaunchEpoch { owner, epoch } if self.phase == Phase::LoggedIn
                && self.steam_id == *owner && *epoch > self.launch_epoch => if self.online() { R::Loading } else { R::Stale },
            Event::Link(link) if *link != crate::Link::Online => {
                if self.phase == Phase::LoggedIn { R::Stale } else { R::Unauthenticated }
            }
            Event::CloudPendingPaired(publication) => {
                let key = publication.key;
                if !self.online() || self.phase != Phase::LoggedIn || self.account == "demo"
                    || key.owner == 0 || key.owner != self.steam_id || key.login_epoch == 0
                    || key.login_epoch != self.launch_epoch || key.login_epoch != self.cloud_pending_epoch
                    || key.connection == 0 || key.read == 0
                { return self.cloud_pending_readout().clone(); }
                match &publication.state {
                    P::Loading if self.cloud_pending_key.is_none_or(|old|
                        old.connection == key.connection && old.read < key.read) => R::Loading,
                    P::Failed if self.cloud_pending_key == Some(key)
                        && matches!(self.cloud_pending_readout(), R::Loading) => R::Failed,
                    P::Ready { pending, owned } if self.cloud_pending_key == Some(key)
                        && matches!(self.cloud_pending_readout(), R::Loading) => {
                        // Unknown/unproven legacy records are not a confirmed zero.
                        if pending != owned || pending.contains(&0) { R::Failed }
                        else { R::Ready { key, apps: owned.clone() } }
                    }
                    _ => self.cloud_pending_readout().clone(),
                }
            }
            _ => self.cloud_pending_readout().clone(),
        }
    }

    fn apply_cloud_pending_readout(&mut self, e: &Event) {
        if !matches!(e, Event::Connecting | Event::LoginCancelled | Event::LoginFailed(_) | Event::LoggedOut { .. }
            | Event::LoggedIn { .. } | Event::LaunchEpoch { .. } | Event::Link(_) | Event::CloudPendingPaired(_)) { return; }
        use crate::cloud::CloudPendingPublicationState as P;
        let next = self.cloud_pending_readout_after(e);
        match e {
            Event::Connecting | Event::LoginCancelled | Event::LoginFailed(_) | Event::LoggedOut { .. }
            | Event::LoggedIn { .. } => {
                self.cloud_pending_epoch = 0;
                self.cloud_pending_key = None;
                self.cloud_pending_owned.clear();
            }
            Event::LaunchEpoch { owner, epoch } if self.phase == Phase::LoggedIn && self.steam_id == *owner && *epoch > self.launch_epoch => {
                self.cloud_pending_epoch = *epoch;
                self.cloud_pending_key = None;
                self.cloud_pending_owned.clear();
            }
            Event::Link(link) if *link != crate::Link::Online => {
                self.cloud_pending_epoch = 0;
                self.cloud_pending_key = None;
                self.cloud_pending_owned.clear();
            }
            Event::CloudPendingPaired(p) if matches!(&p.state, P::Loading)
                && self.online() && self.phase == Phase::LoggedIn && self.account != "demo"
                && p.key.owner != 0 && p.key.owner == self.steam_id
                && p.key.login_epoch != 0 && p.key.login_epoch == self.launch_epoch
                && p.key.login_epoch == self.cloud_pending_epoch && p.key.connection != 0 && p.key.read != 0
                && self.cloud_pending_key.is_none_or(|old| old.connection == p.key.connection && old.read < p.key.read) =>
            { self.cloud_pending_key = Some(p.key); }
            _ => {}
        }
        self.cloud_pending_paired = Some(next);
    }

    pub fn download_consent_revision(&self) -> u64 { self.download_consent_generation }

    /// Same meaningful transfer identity and liveness used by destructive
    /// confirmations, plus ordered queue and held worker/row tickets. No bytes,
    /// elapsed time, rate, ETA or error text in the projection.
    fn download_consent_scope(&self) -> DownloadConsentScope {
        use model::DownloadPhase::{Done, Failed, Queued, Downloading};
        let mut rows: Vec<_> = self.downloads.values()
            .filter(|d| !matches!(d.phase, Done | Failed))
            .map(|d| (d.app_id, d.paused, d.phase == Queued, d.phase == Downloading, d.verifying(), d.install_dir.clone()))
            .collect();
        rows.sort_unstable();
        let mut integrity_active: Vec<_> = self.integrity_verifies.iter()
            .filter(|(_, s)| s.phase.active())
            .map(|(&id, s)| (id, s.ticket.worker())).collect();
        integrity_active.sort_unstable();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (worker, queued_target, held) = {
            use crate::download::held::Reason;
            let worker = self.held.worker().map(|(id, job)|
                (id, job, self.held.manually_paused(id), self.held.paused_for_game(id)));
            let held = self.held.rows.iter().map(|r| {
                let reason = match &r.reason {
                    Reason::Saved => 0, Reason::Paused => 1, Reason::PausedFailure(_) => 2,
                    Reason::Legacy => 3, Reason::Storage(_) => 4, Reason::Transfer(_) => 5,
                    Reason::NotReady => 6, Reason::ReleaseChanged => 7,
                };
                (r.request.app_id, r.row_id, r.ticket, reason, r.commit_failed)
            }).collect();
            (worker, (!self.download_queue.is_empty()).then(|| self.held.queued_target()).flatten(), held)
        };
        DownloadConsentScope {
            owner: self.steam_id, epoch: self.launch_epoch, signed_in: self.phase == Phase::LoggedIn,
            online: self.online(), rows, integrity_active, queue: self.download_queue.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            worker,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            queued_target,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            held,
        }
    }

    pub(crate) fn legacy_link_origin(&self) -> Option<crate::LegacyLinkOrigin> {
        (self.phase == Phase::LoggedIn && self.steam_id != 0 && self.launch_epoch != 0)
            .then_some(crate::LegacyLinkOrigin {
                owner: self.steam_id, transport: self.launch_epoch,
                kind: crate::LegacyLinkKind::of(self.link),
            })
    }

    /// Validate before *any* observer or reducer can retire authenticated
    /// state. Scoped actor events project to the established login UI syntax.
    pub fn project_login_event<'a>(&self, event: &'a Event) -> Option<std::borrow::Cow<'a, Event>> {
        use std::borrow::Cow;
        let pre_auth = matches!(self.phase, Phase::Connecting | Phase::Qr(_) | Phase::Guard(_));
        match event {
            Event::ConnectingScoped { attempt } =>
                (*attempt > self.connection_attempt_floor).then_some(Cow::Owned(Event::Connecting)),
            Event::ConnectionErrorScoped { attempt, account, message, offline_ready } =>
                (pre_auth && *attempt != 0 && self.connection_attempt == Some(*attempt)).then(|| Cow::Owned(
                    Event::ConnectionError { account: account.clone(), message: message.clone(), offline_ready: *offline_ready })),
            Event::ConnectionError { .. } =>
                (pre_auth && self.connection_attempt.is_none()).then_some(Cow::Borrowed(event)),
            Event::Connecting if self.connection_attempt.is_some() => None,
            _ => Some(Cow::Borrowed(event)),
        }
    }

    pub fn apply(&mut self, e: &Event) {
        let Some(projected) = self.project_login_event(e) else { return; };
        if matches!(projected.as_ref(), Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
            || matches!(projected.as_ref(), Event::Link(link) if *link != crate::Link::Online)
        {
            self.retire_force_exit_review();
        }
        let page_read_floor = if matches!(projected.as_ref(), Event::Connecting | Event::LoggedIn { .. }
            | Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
            || matches!(projected.as_ref(), Event::Link(link) if *link != crate::Link::Online)
            || matches!(projected.as_ref(), Event::LaunchEpoch { owner, epoch } if *owner == self.steam_id && *epoch > self.launch_epoch)
        {
            self.profile_page_retired_sequence.max(self.profile_page_highwater)
        } else { self.profile_page_retired_sequence };
        let page_read_highwater = self.profile_page_highwater;
        let force_exit_floor = self.force_exit_ordinary_floor;
        let floor = self.connection_attempt_floor;
        let startup_floor = self.startup_movies_epoch_floor;
        let recent_players_floor = self.recent_players_epoch_floor;
        let friend_groups_floor = self.friend_groups.epoch_floor();
        let avatar_motion_floor = self.avatar_motion_epoch_floor;
        let friend_request_floor = self.friend_request_epoch_floor;
        let notification_floor = self.notification_read_epoch_floor;
        let support_floor = self.support_read_epoch_floor;
        let prior = self.connection_attempt;
        self.apply_projected(&projected);
        self.profile_page_retired_sequence = self.profile_page_retired_sequence.max(page_read_floor);
        self.profile_page_highwater = self.profile_page_highwater.max(page_read_highwater);
        self.force_exit_ordinary_floor = self.force_exit_ordinary_floor.max(force_exit_floor);
        self.startup_movies_epoch_floor = self.startup_movies_epoch_floor.max(startup_floor);
        self.recent_players_epoch_floor = self.recent_players_epoch_floor.max(recent_players_floor);
        self.friend_groups.preserve_floor(friend_groups_floor);
        self.avatar_motion_epoch_floor = self.avatar_motion_epoch_floor.max(avatar_motion_floor);
        self.friend_request_epoch_floor = self.friend_request_epoch_floor.max(friend_request_floor);
        self.notification_read_epoch_floor = self.notification_read_epoch_floor.max(notification_floor);
        self.support_read_epoch_floor = self.support_read_epoch_floor.max(support_floor);
        // Reducer resets use State::default(); never reset the attempt floor.
        self.connection_attempt_floor = self.connection_attempt_floor.max(floor);
        self.connection_attempt = match e {
            Event::ConnectingScoped { attempt } => {
                self.connection_attempt_floor = *attempt;
                Some(*attempt)
            }
            Event::Connecting | Event::ConnectionError { .. } | Event::ConnectionErrorScoped { .. }
            | Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_) => None,
            _ => prior,
        };
    }

    fn apply_projected(&mut self, e: &Event) {
        if matches!(e, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
        {
            self.profile_review_login = None;
        }
        if matches!(e, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
            || matches!(e, Event::Link(link) if *link != crate::Link::Online)
            || matches!(e, Event::LaunchEpoch { owner, epoch } if *owner == self.steam_id && *epoch > self.launch_epoch)
        {
            self.retire_profile_review_receipts();
            self.retire_profile_page_reads();
            self.comment_page_login = None;
            self.comment_pages.retire();
        } else if !self.scoped_profile_reviews.is_empty() {
            // A cancelled view cannot read its weak receipt even before
            // the next event; that event also drops its bounded cache data.
            self.scoped_profile_reviews.retain(|_, (ticket, _)| ticket.live());
        }
        // A same-account authentication invalidates its old reads immediately,
        // even before the actor publishes the new numeric LaunchEpoch. A
        // transport coming back Online alone does not re-arm the old epoch.
        if matches!(e, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
            || matches!(e, Event::Link(link) if *link != crate::Link::Online)
        {
            self.retire_properties_quota();
            self.properties_quota_epoch = None;
            self.support_read_identity = None;
            self.support_reads = Default::default();
            self.osk_inventory = Default::default();
            self.card_set_epoch = 0;
            self.card_sets.clear();
            self.retire_store_recs();
            self.retire_startup_movies();
            self.retire_recent_players_reads();
            self.friend_groups.retire();
            self.direct_history=Default::default();
            self.direct_history_rows.clear();
            self.group_history_reads.clear();
            self.retire_avatar_motion();
            // Same-account login and loss of transport revoke the old Home
            // authority immediately. Online alone cannot rearm an old epoch.
            self.hub.retire_home_activity();
        }
        if matches!(e, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_))
            || matches!(e, Event::Link(link) if *link != crate::Link::Online)
            || matches!(e, Event::LaunchEpoch { owner, epoch } if *owner == self.steam_id && *epoch > self.launch_epoch)
        {
            self.launch_preparation = None;
            self.install_script.clear();
            self.shader_compiling.clear();
            self.retire_notification_reads();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.launch_copy_receipt = None;
                // A local move may continue while the same authenticated
                // session is offline. Retire only when its owner/login changes.
                if !matches!(e, Event::Link(_)) {
                    for app in self.move_snapshots.keys() { self.moving.remove(app); }
                    self.move_snapshots.clear();
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(e, Event::ConnectionError { .. }) { self.launch_copy_receipt = None; }
        let mut relevant = matches!(e,
            Event::Download(_) | Event::DownloadQueue(_) | Event::DownloadFinished { .. } | Event::VerifyFinished { .. }
            | Event::IntegrityVerify(_) | Event::Connecting | Event::LoggedIn { .. } | Event::LaunchEpoch { .. } | Event::Link(_)
            | Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { relevant |= matches!(e, Event::HeldDownloads { owner, .. } if *owner != 0 && *owner == self.steam_id && self.phase == Phase::LoggedIn); }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = &mut relevant;
        let before = relevant.then(|| self.download_consent_scope());
        let revision = self.download_consent_generation;
        // A same-account LoggedIn event starts a new authority before its
        // numeric LaunchEpoch arrives; reset must never reuse the old revision.
        let identity_boundary = matches!(e, Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. });
        if identity_boundary || matches!(e, Event::Connecting)
            || matches!(e, Event::Link(link) if *link != crate::Link::Online)
            || matches!(e, Event::LaunchEpoch { owner, epoch } if self.steam_id == *owner && *epoch > self.launch_epoch) {
            self.family_initial_reads.retire();
        }
        self.apply_event(e);
        self.download_consent_generation = if identity_boundary ||
            before.is_some_and(|prior| prior != self.download_consent_scope()) {
            revision.wrapping_add(1).max(1)
        } else { revision };
    }

    fn apply_event(&mut self, e: &Event) {
        self.apply_cloud_pending_readout(e);
        self.apply_store_preferences_hint(e);
        self.apply_current_catalog_license(e);
        self.apply_store_os_coverage(e);
        self.apply_store_os_catalog_witness(e);
        self.apply_friend_request_roster(e);
        if matches!(e, Event::ConnectionError { .. }) { self.retire_notification_reads(); }
        if matches!(e, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
        {
            self.integrity_verify_epoch = None;
            self.integrity_verifies.clear();
            self.integrity_verify_rejections.clear();
        }
        match e {
            Event::ConnectingScoped { .. } | Event::ConnectionErrorScoped { .. } => {
                // The public entry normalizes these only after admission.
            }
            Event::Connecting => {
                self.stop_review_binding = None;
                self.stop_review_outcome = None;
                self.force_exit_review_binding = None;
                self.retire_voice();
                self.phase = Phase::Connecting;
                self.last_error = None;
            }
            Event::QrChallenge { url } => self.phase = Phase::Qr(url.clone()),
            Event::GuardRequired { guards } => {
                self.phase = Phase::Guard(guards.clone());
                self.guard_error = None;
            }
            Event::GuardCodeRejected(msg) => self.guard_error = Some(msg.clone()),
            Event::LoginCancelled => {
                *self = State {
                    playing_revision: self.playing_revision.wrapping_add(1),
                    ..Default::default()
                };
            }
            Event::LoginFailed(msg) => {
                *self = State {
                    last_error: Some(msg.clone()),
                    playing_revision: self.playing_revision.wrapping_add(1),
                    ..Default::default()
                };
            }
            Event::LoggedIn { steam_id, account } => {
                self.stop_review_binding = None;
                self.stop_review_outcome = None;
                self.force_exit_review_binding = None;
                self.retire_cloud_choice_views();
                self.other_device_playing = None;
                self.steam_collection_rules = None;
                self.launch_scope = None;
                self.launch_outcome = None;
                self.launching = None;
                // Even the same account can represent a new authenticated CM transport.
                self.family = None;
                self.family_running = None;
                self.family_copy_index = None;
                self.family_missing_row_fence = None;
                self.family_action = None;
                self.retire_voice();
                self.retire_detail_social();
                self.notification_access = None;
                self.cloud_pending_owned.clear();
                self.inventory_access = None;
                self.inventory_reads.clear();
                self.inventory_app_reads.clear();
                self.retire_quotes();
                self.my_reviews.clear();
                self.wishlist_status = Default::default();
                self.retire_cart();
                if (self.account == "demo") != (account == "demo") {
                    self.notifications = None;
                    self.cart = None;
                }
                if self.steam_id != *steam_id || (self.account == "demo") != (account == "demo") {
                    self.playing_revision = self.playing_revision.wrapping_add(1);
                    // A direct identity replacement need not include LoggedOut.
                    // Keep transport/link and unrelated background jobs intact.
                    self.friends.clear();
                    self.personas.clear();
                    self.persona_name.clear();
                    self.retire_private_social();
                    self.notifications = None;
                    self.reset_account_catalog();
                    self.offline_playtime.clear();
                    self.offline_last_played.clear();
                    self.cloud.clear();
                    self.cloud_syncing.clear();
                    self.cloud_pending.clear();
                    // These are the previous owner's UI projections, not the
                    // transfer workers. A shared AppID is not a session key.
                    self.downloads.clear();
                    self.download_queue.clear();
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        self.held = Default::default();
                    }
                }
                self.phase = Phase::LoggedIn;
                self.steam_id = *steam_id;
                self.account = account.clone();
            }
            Event::AccountInfo { persona_name, country } => {
                self.persona_name = persona_name.clone();
                self.country = country.clone();
            }
            Event::Level(l) => self.level = Some(*l),
            Event::Wallet { balance, currency, pending } => {
                if self.phase != Phase::LoggedIn || self.steam_id == 0 || !self.online() {
                    return;
                }
                if *currency <= 0 || self.wallet.map(|(_, c)| c) != Some(*currency) {
                    self.retire_wallet();
                }
                if *currency > 0 {
                    self.wallet = Some((*balance, *currency));
                    self.wallet_pending = *pending;
                    self.quote_currency = Some(*currency);
                }
            }
            Event::Profile(p) => {
                // The sole production emitter is load_profile's captured
                // transport LoginEvents::chat sink. Its read guard covers FIFO
                // enqueue; replacing/dropping the transport closes that sink
                // before the next LoggedIn/LaunchEpoch can be enqueued.
                if self.avatar_motion_current() && p.steam_id != 0 {
                    self.avatar_motion_profiles.insert(p.steam_id,
                        (p.animated_avatar.clone(), p.avatar_frame.clone()));
                }
                self.profiles.insert(p.steam_id, p.clone());
            }
            Event::InventoryReadStarted { steam_id, app_id, context_id } => {
                if self.phase == Phase::LoggedIn && self.online() {
                    self.inventory_reads.insert((*steam_id, *app_id, *context_id));
                }
            }
            Event::Inventory(inv) => {
                let key = (inv.steam_id, inv.app_id, inv.context_id);
                self.inventory_reads.remove(&key);
                self.inventories.insert(key, inv.clone());
            }
            Event::MarketPrice { app_id, hash_name, full, result } => {
                let Some(currency) = self.market_currency() else { return };
                let key = (*app_id, hash_name.clone());
                let mut result = result.clone();
                if let Ok(price) = &mut result {
                    if price.currency != currency {
                        return;
                    }
                    // A late overview has no order book or fee data. Preserve
                    // details only from this exact quote. A new full response,
                    // even one lacking a field, replaces all prior details.
                    if !*full {
                        let summary = (price.lowest.take(), price.median.take(), price.volume);
                        *price = match self.market_prices.get(&key) {
                            Some(Ok(old)) if old.currency == currency => old.clone(),
                            _ => model::MarketPrice { currency, ..Default::default() },
                        };
                        (price.lowest, price.median, price.volume) = summary;
                    }
                } else if !*full && matches!(self.market_prices.get(&key), Some(Ok(old)) if old.currency == currency) {
                    return;
                }
                self.market_prices.insert(key, result);
            }
            Event::MyListings(r) => self.my_listings = Some(r.clone()),
            Event::MarketHistory(r) => self.market_history = Some(r.clone()),
            Event::ProfileEdit(r) => self.apply_profile_edit(r),
            Event::StartupMoviesStarted { ticket } => self.start_startup_movie_read(*ticket),
            Event::StartupMoviesFinished { ticket, result } => self.finish_startup_movie_read(*ticket, result),
            Event::Locations { country, state, result: Ok(l) } => {
                self.locations.insert((country.clone(), state.clone()), l.clone());
            }
            // Both editors consume these correlated receipts. A General-only
            // read must not replace the shared ownership/privacy projection.
            Event::GeneralProfileSaved { .. } | Event::GeneralProfileRead { .. } => {}
            Event::Locations { .. } | Event::ProfileSaved { .. } => {}
            Event::Comments { steam_id, result } => {
                self.comments.insert(*steam_id, result.clone());
            }
            Event::CommentPageStarted { read } => {
                let scope = self.comment_page_scope();
                self.comment_pages.start(scope, *read);
            }
            Event::CommentPageFinished { read, result } => {
                let scope = self.comment_page_scope();
                self.comment_pages.finish(scope, *read, result);
            }
            Event::ProfileCommentsChanged { owner, epoch, subject, order } => {
                let scope = self.comment_page_scope();
                self.comment_pages.changed(scope, *owner, *epoch, *subject, *order);
            }
            Event::Showcases { steam_id, result } => {
                self.showcases.insert(*steam_id, result.clone());
            }
            Event::ProfilePage { .. } => {} // Without an exact request, no cache authority.
            Event::ProfilePageReadStarted { read } => self.start_profile_page_read(*read),
            Event::ProfilePageReadFinished { read, result } => self.finish_profile_page_read(*read, result),
            Event::Aliases { steam_id, result } => {
                self.aliases.insert(*steam_id, result.clone());
            }
            Event::ProfileUrlResolved { vanity, result } => {
                self.vanity_ids.insert(vanity.clone(), result.clone());
            }
            Event::AliasesCleared(Ok(())) => {
                let me = self.steam_id;
                self.aliases.insert(me, Ok(Vec::new()));
            }
            Event::AliasesCleared(Err(_)) => {}
            Event::Badges { steam_id, result } => {
                self.badges.insert(*steam_id, result.clone());
            }
            Event::Reviews { steam_id, page, result } => {
                // Legacy demo content remains available. Live ordinary actor
                // reads must carry their exact current admission/receipt.
                if self.account=="demo"{self.reviews.insert((*steam_id,*page),result.clone());}
            }
            Event::ProfileReviewsCurrent(read)=>self.apply_ordinary_profile_read(read),
            Event::ProfileReviewsScoped { request, result } => {
                if self.profile_review_request_current(request) {
                    let key = request.request.as_ptr() as usize;
                    // A single request has one terminal receipt; duplicates
                    // cannot replace it, and never populate reviews.
                    if !self.scoped_profile_reviews.contains_key(&key) {
                        self.scoped_profile_reviews.insert(key, (request.clone(), result.clone()));
                    }
                }
            }
            // Scoped pages belong only to their request, never to the shared
            // snapshot. A weak key must not keep a cancelled request alive.
            Event::AppReviewsScoped { request, result } => {
                self.scoped_app_reviews.retain(|_, (ticket, _)| ticket.strong_count() > 0);
                if request.strong_count() > 0 {
                    self.scoped_app_reviews.insert(request.as_ptr() as usize, (request.clone(), result.clone()));
                }
            }
            Event::AppReviews { app_id, filter, more, result } => match (result, self.app_reviews.get_mut(&(*app_id, *filter))) {
                (Ok(page), Some(Ok(have))) if *more => {
                    have.items.extend(page.items.iter().cloned());
                    have.cursor = page.cursor.clone();
                }
                _ => {
                    self.app_reviews.insert((*app_id, *filter), result.clone());
                }
            },
            Event::MyReview { app_id, result, .. } => {
                self.my_reviews.insert(*app_id, result.clone());
            }
            Event::ReviewSaved { app_id, result: Ok(()), .. } => {
                self.my_reviews.remove(app_id);
                self.app_reviews.retain(|(id, _), _| id != app_id);
            }
            Event::ReviewSaved { .. } => {}
            Event::DiscoveryQueue(_) | Event::DiscoveryQueueScoped { .. } | Event::DiscoverySkipped { .. } => {}
            Event::DiscoveryQueueFollowedScoped {owner,launch_epoch,request,ids} => {
                if crate::discovery::scoped_queue_current(*owner,*launch_epoch,self.steam_id,self.launch_epoch,
                    self.online() && self.phase==Phase::LoggedIn,request) {
                    self.followed_apps=ids.iter().copied().collect();
                }
            }
            Event::PointsBalance(Ok(pts)) => {
                self.points_balance = Some(*pts);
            }
            Event::PointsBalance(Err(_)) => {}
            Event::AppIgnored { app_id, ignored, result } => {
                if result.is_ok() && *ignored {
                    self.ignored_apps.insert(*app_id);
                } else if result.is_ok() {
                    self.ignored_apps.remove(app_id);
                }
            }
            Event::FollowedApps(ids) => {
                self.followed_apps = ids.iter().copied().collect();
            }
            Event::AppFollowed { app_id, result: Ok(followed) } => {
                if *followed {
                    self.followed_apps.insert(*app_id);
                } else {
                    self.followed_apps.remove(app_id);
                }
            }
            Event::AppFollowed { .. } | Event::WishlistChanging { .. } => {}
            Event::StoreRecsStarted(ticket) => {
                if self.store_recs_current(ticket)
                    && self.store_recs_ticket.as_ref().is_none_or(|old| old.attempt < ticket.attempt) {
                    self.store_recs_ticket = Some(ticket.clone());
                    self.store_recs = None;
                    self.store_recs_failed_bits = None;
                }
            }
            Event::StoreRecommendations { ticket, result } => {
                if self.store_recs_current(ticket) && self.store_recs_ticket.as_ref() == Some(ticket)
                    && self.store_recs_failed_bits.is_none() {
                    let failed = result.failed & 0x3f;
                    self.store_recs_failed_bits = Some(failed);
                    self.store_recs = (failed != 0x3f).then(|| result.data.clone());
                }
            }
            Event::TradeOfferSent { .. } => {}
            Event::Groups { steam_id, result } => {
                self.groups.insert(*steam_id, result.clone());
            }
            Event::CardSet { steam_id, app_id, foil, result } => {
                // The unstamped path is a local demo fixture, never an
                // authenticated network read or a fallback for a stale reply.
                if self.phase == Phase::LoggedIn && self.account == "demo"
                    && self.steam_id != 0 && *steam_id != 0 && *app_id != 0 {
                    self.card_sets.insert((*steam_id, *app_id, *foil), result.clone());
                }
            }
            Event::CardSetSnapshot { viewer, login_epoch, steam_id, app_id, foil, result } => {
                if self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
                    && *viewer != 0 && *viewer == self.steam_id
                    && *login_epoch != 0 && *login_epoch == self.launch_epoch
                    && *login_epoch == self.card_set_epoch && *steam_id != 0 && *app_id != 0 {
                    self.card_sets.insert((*steam_id, *app_id, *foil), result.clone());
                }
            }
            Event::CommentPosted { .. } => {}
            Event::ServerInfo { addr, result } => {
                self.servers.insert(addr.clone(), result.clone());
            }
            Event::Blocked { steam_id, result: Ok(true) } => {
                let removed_friend = self.friends.remove(steam_id) == Some(Relationship::Friend);
                // The block receipt retires this membership before a CM roster
                // arrives. Re-adding the peer must not revive the old category.
                self.friend_groups.prune(&self.friends);
                if self.forget_library_friend(*steam_id) || removed_friend {
                    self.bump_library_friend_presence();
                }
                self.hub.invalidate_home_activity();
            }
            Event::Blocked { .. } => {}
            Event::WorkshopTags { .. } => {}
            Event::RelaunchForSteamDrm { .. } => {}
            Event::AppNames(list) => self.app_names.extend(list.iter().cloned()),
            Event::Email { address, validated } => self.email = Some((address.clone(), *validated)),
            Event::Regions(_) => {}
            Event::SteamCollections(_) | Event::SteamCollectionsSaved { .. } => {}
            Event::SteamCollectionRules { owner, epoch, result } => {
                if self.online() && self.steam_id != 0 && self.steam_id == *owner && self.launch_epoch == *epoch {
                    self.steam_collection_rules = Some(result.clone());
                }
            }
            Event::DownloadSettingsApplied { .. } => {} // View tracks its own request and worker receipt.
            Event::LaunchPreparation(receipt) => self.apply_preparation(receipt),
            Event::ShaderCompile { app_id, done, total } => {
                self.shader_compiling.insert(*app_id, (*done, *total));
            }
            Event::ShaderCompileDone { app_id } => {
                self.shader_compiling.remove(app_id);
            }
            Event::InstallScript { app_id, step } => match step {
                Some(s) => {
                    self.install_script.insert(*app_id, s.clone());
                }
                None => {
                    self.install_script.remove(app_id);
                }
            },
            Event::CloudSyncing { app_id } => {
                if *app_id == 0 || self.steam_id == 0 || (!self.online() && self.account != "demo") || self.phase != Phase::LoggedIn { return; }
                self.cloud_review_origins.remove(app_id);
                self.cloud.remove(app_id);
                self.cloud_source_reads.remove(app_id);
                self.held_cloud_check.remove(app_id);
                self.cloud_syncing.insert(*app_id);
                self.cloud_readout_turn = self.cloud_readout_turn.wrapping_add(1).max(1);
                self.cloud_readouts.insert(*app_id, CloudReadoutStamp { owner: self.steam_id,
                    epoch: self.launch_epoch, app_id: *app_id, turn: self.cloud_readout_turn,
                    finished: false, issue: None, quota_read: 0, quota_finished: false, quota_limit: None });
                self.cloud_remote_overlap_turns.remove(app_id);
                if self.fresh_other_device_playing() == Some((true, Some(*app_id))) {
                    self.cloud_remote_overlap_turns.insert(*app_id, self.cloud_readout_turn);
                }
            }
            Event::CloudExitUploadRetired { owner, epoch, app_id, read } => {
                if self.pending_cloud_read_matches(*owner, *epoch, *app_id, *read) {
                    self.cloud_syncing.remove(app_id);
                    self.cloud_readouts.remove(app_id);
                    self.cloud_remote_overlap_turns.remove(app_id);
                }
            }
            Event::CloudQuotaReadStarted { owner, epoch, app_id, read } => {
                if *owner != 0 && self.online() && self.phase == Phase::LoggedIn && self.steam_id == *owner
                    && *epoch == self.launch_epoch && *read != 0
                    && let Some(stamp) = self.cloud_readouts.get_mut(app_id)
                    && stamp.owner == *owner && stamp.epoch == *epoch && !stamp.finished && stamp.quota_read == 0
                { stamp.quota_read = *read; }
            }
            Event::CloudQuotaReadFinished { owner, epoch, app_id, read, limit } => {
                if *owner != 0 && self.online() && self.phase == Phase::LoggedIn && self.steam_id == *owner
                    && *epoch == self.launch_epoch && *read != 0
                    && let Some(stamp) = self.cloud_readouts.get_mut(app_id)
                    && stamp.owner == *owner && stamp.epoch == *epoch && stamp.finished
                    && stamp.quota_read == *read && !stamp.quota_finished
                {
                    stamp.quota_finished = true;
                    stamp.quota_limit = *limit;
                }
            }
            Event::CloudSourceRead { source, read, request, report } => {
                let app = source.app_id();
                if app == report.app_id && *read != 0
                    && source.is_owner(self.steam_id, self.launch_epoch)
                    && self.cloud_readout_stamp(app).is_some_and(|stamp| stamp.quota_read == *read)
                    && !self.cloud_syncing.contains(&app)
                    && !self.cloud_source_reads.contains_key(&app)
                {
                    self.cloud_source_reads.insert(app, (source.clone(), *read, *request, report.clone()));
                }
            }
            Event::PropertiesQuotaResult { ticket, result } => {
                self.finish_properties_quota(ticket, *result);
            }
            Event::PropertiesQuotaTypedResult { ticket, outcome } => {
                self.finish_properties_quota_readout(ticket, *outcome);
            }
            Event::PropertiesFilesResult(_) => {
                // The desktop Properties browser receives the same event after
                // projection and admits it against its active BrowseVisit, even
                // for a failed read. It is not a shared quota or comparison result.
            }
            Event::CloudSourceReadRejected { source, request, busy } => {
                if *request != 0 && source.is_owner(self.steam_id, self.launch_epoch)
                    && self.online() && self.phase == Phase::LoggedIn
                {
                    if self.cloud_source_rejected.get(&source.app_id()).is_none_or(|(_, old, _)| *old < *request) {
                        self.cloud_source_rejected.insert(source.app_id(), (source.clone(), *request, *busy));
                    }
                }
            }
            Event::HeldCloudCheckReceipt { source, scope, review, request, outcome } => {
                if *request != 0 && self.held_cloud_check_current(source, *scope, review) {
                    let app = source.app_id();
                    if self.held_cloud_check.get(&app).is_none_or(|(_, _, _, old, _)| *old < *request) {
                        self.held_cloud_check.insert(app, (source.clone(), *scope, review.clone(), *request, *outcome));
                    }
                }
            }
            Event::CloudReport { report, held_launch } => {
                let id = report.app_id;
                if id == 0 || self.steam_id == 0 || (!self.online() && self.account != "demo") || self.phase != Phase::LoggedIn { return; }
                if self.account != "demo" && held_launch.is_some() && self.current_cloud_launch_review_scope(report).is_none() {
                    // A held terminal from another login or launch turn must not
                    // complete a newer sync for the same AppID.
                    return;
                }
                let origin = self.cloud_review_origins.get(&id).is_some_and(|(key, _)|
                    report.review.as_ref().is_some_and(|r| std::sync::Arc::ptr_eq(key, r)));
                let paired = self.cloud_readouts.get(&id).is_some_and(|s| self.cloud_stamp_current(s) && !s.finished)
                    && self.cloud_syncing.contains(&id);
                if self.account != "demo" && !paired && !origin {
                    // No matching begin or exact ReviewOrigin: this can be a duplicate or a
                    // pre-dispatch cancellation. Do not replace the current readout/choice.
                    // The actor's launch receipt remains independent.
                    return;
                }
                if !origin { self.cloud_review_origins.remove(&id); }
                self.cloud_syncing.remove(&id);
                if let Some(stamp) = self.cloud_readouts.get_mut(&id) {
                    stamp.finished = true;
                    stamp.issue = crate::cloud::CloudIssue::from_report(report);
                }
                // The matching LaunchScoped::HeldCloudReview retires a live
                // launch; a report alone must not expose Play between events.
                if self.account == "demo" && held_launch.is_some() && self.launching == Some(id) {
                    self.launching = None;
                }
                self.cloud.insert(id, report.clone());
            }
            Event::NotificationAccess { owner, ticket } => {
                if self.launch_epoch == 0 && self.steam_id == *owner && self.signed_in_for_notifications() && ticket.strong_count() != 0 {
                    self.notification_access = Some(ticket.clone());
                }
            }
            Event::Notifications(n) => {
                // Legacy/cache/demo fixture views cannot replace a bound
                // authenticated inbox (the production actor sends a stamped snapshot).
                if self.launch_epoch == 0 || self.account == "demo" {
                    self.retire_notification_reads();
                    let mut notifications = n.clone();
                    dedup_notifications(&mut notifications);
                    self.notifications = Some(notifications);
                }
            }
            Event::NotificationSnapshot { owner, login_epoch, refresh, ticket, data } => {
                if self.online() && self.phase == Phase::LoggedIn && self.account != "demo"
                    && *owner != 0 && *owner == self.steam_id && *login_epoch != 0
                    && *login_epoch == self.launch_epoch && *refresh > self.notification_refresh
                    && self.notification_read_epoch == Some((*owner, *login_epoch))
                    && ticket.strong_count() != 0 {
                    let evidence = crate::notification_receipt::NotificationReadEvidence::from_data(data);
                    self.notification_read_cohort = None;
                    self.notification_failed.retain(|request| !evidence.confirms(&request.ids));
                    self.notification_read_evidence = Some(evidence);
                    let mut data = data.clone();
                    dedup_notifications(&mut data);
                    self.notification_refresh = *refresh;
                    self.notification_access = Some(ticket.clone());
                    self.notifications = Some(data);
                }
            }
            Event::NotificationReadCohort { owner, login_epoch, refresh, ticket, ids } => {
                if self.notification_live() && *owner == self.steam_id && *login_epoch == self.launch_epoch
                    && self.notification_read_epoch == Some((*owner, *login_epoch))
                    && *refresh == self.notification_refresh && *refresh != 0
                    && self.notification_access.as_ref().is_some_and(|current| std::sync::Weak::ptr_eq(current, ticket))
                    && self.notification_read_evidence.as_ref().and_then(|e| e.exact_unread_ids()).as_ref() == Some(ids)
                {
                    self.notification_read_cohort = Some(ids.clone());
                }
            }
            Event::NotificationReadPending(request) => self.note_notification_queued(request.clone()),
            Event::NotificationReadReceipt { request, confirmed } =>
                self.note_notification_receipt(request.clone(), *confirmed),
            Event::NotificationsArrived(_) | Event::NotificationPopupOffer { .. } | Event::NotificationPopupRetired => {}
            Event::SupportReadStarted { read } => {
                if self.current_support_read(read) { self.support_reads.start(read); }
            }
            Event::SupportReadFinished { read, result } => self.finish_support_read(read, result),
            Event::SupportTickets(_) | Event::SupportTicket { .. } => {} // Diagnostic, not state authority.
            Event::DemoSupportTickets(rows) => {
                if self.phase == Phase::LoggedIn && self.account == "demo" {
                    self.support_tickets = Some(Ok(rows.clone()));
                }
            }
            Event::AccountSecurity(r) => self.account_security = Some(r.clone()),
            Event::Purchases { more, result } => match (more, &mut self.purchases, result) {
                (true, Some(Ok(page)), Ok(next)) => {
                    page.rows.extend(next.rows.iter().cloned());
                    page.more = next.more.clone();
                }
                _ => self.purchases = Some(result.clone()),
            },
            Event::LicenseList(r) => self.licenses = Some(r.clone()),
            Event::SettingsFamilyReadback { .. } => {} // Settings receipt only; passive Family owns the shared roster.
            Event::Family { steam_id, result } => {
                if self.phase == Phase::LoggedIn && self.online() && self.steam_id != 0 && self.steam_id == *steam_id {
                    let next_id = result
                        .as_ref()
                        .ok()
                        .and_then(|status| status.family.as_ref())
                        .map(|group| group.id)
                        .filter(|id| *id != 0);
                    if result.is_err() || self.family_running.as_ref().is_some_and(|running| Some(running.family_id) != next_id) {
                        crate::family::fence_missing_rows(self);
                    }
                    if self.family_running.as_ref().is_some_and(|running| Some(running.family_id) != next_id) {
                        self.family_running = None;
                        self.family_copy_index = None;
                    }
                    self.family = Some(result.clone());
                    crate::family::refresh_trusted_copies(self);
                }
            }
            Event::FamilyRunningApps { steam_id, family_id, apps } => {
                let app = self.playing.filter(|_| self.stop_review_binding.is_some()
                    || self.stop_review_outcome.is_some() || self.force_exit_review_binding.is_some());
                let before = app.and_then(|id| crate::family::copy_occupancy(self, id));
                crate::family::apply_running_report(self, *steam_id, *family_id, apps);
                if before != app.and_then(|id| crate::family::copy_occupancy(self, id)) {
                    self.retire_force_exit_review();
                }
            }
            Event::PreferredCopyChanged { steam_id, family_id, app_id, lender, result, .. } => {
                if self.phase == Phase::LoggedIn && self.online() && self.steam_id != 0
                    && self.steam_id == *steam_id && self.account != "demo" && result.is_err()
                    && self.family.as_ref().and_then(|status| status.as_ref().ok())
                        .and_then(|status| status.family.as_ref()).is_some_and(|family| family.id == *family_id)
                {
                    crate::family::fence_missing_row(self, *app_id);
                }
                if self.phase == Phase::LoggedIn
                    && self.steam_id == *steam_id
                    && self.online() && self.steam_id != 0 && self.account != "demo"
                    && result.is_ok()
                    && let Some(Ok(status)) = self.family.as_mut()
                    && let Some(family) = status.family.as_mut()
                    && family.id == *family_id
                {
                    family.set_preferred_copy(*app_id, *lender);
                    crate::family::refresh_trusted_copies(self);
                }
            }
            Event::FamilyAction(r) => {
                if self.phase != Phase::LoggedIn || self.steam_id == 0 || !self.online() {
                    return;
                }
                let seq = self.family_action.as_ref().map_or(1, |(s, _)| s.saturating_add(1));
                self.family_action = Some((seq, r.clone()));
                if r.is_err() { crate::family::fence_missing_rows(self); }
                if r.is_ok() {
                    // Membership-changing commands don't prove a new roster.
                    // Invalidate the old catalogue at the actor receipt, then
                    // wait for a new verified Family response.
                    if matches!(r, Ok(model::FamilyActionDone::Left | model::FamilyActionDone::Deleted
                        | model::FamilyActionDone::Created | model::FamilyActionDone::Joined { .. }
                        | model::FamilyActionDone::Removed)) {
                        self.family = None;
                    }
                    crate::family::refresh_trusted_copies(self);
                }
            }
            Event::DemoSupportTicket { id, messages } => {
                if self.phase == Phase::LoggedIn && self.account == "demo" {
                    self.support_messages.insert(id.clone(), Ok(messages.clone()));
                }
            }
            Event::FeeRules(r) => {
                if self.market_currency().is_some() {
                    self.fee_rules = *r;
                }
            }
            Event::ListingCancelled { listing_id, result: Ok(()) } => {
                if let Some(Ok(l)) = &mut self.my_listings {
                    l.listings.retain(|x| x.listing_id != *listing_id);
                }
            }
            Event::BuyOrderCancelled { order_id, result: Ok(()) } => {
                if let Some(Ok(l)) = &mut self.my_listings {
                    l.buy_orders.retain(|x| x.order_id != *order_id);
                }
            }
            // A listing can be awaiting confirmation or already reflected in
            // a newer inventory read. The UI requests a fresh snapshot once.
            Event::ItemListed { .. } | Event::ListingCancelled { .. } | Event::BuyOrderCancelled { .. } => {}
            Event::InventoryAppsReadStarted { steam_id } => {
                if self.phase == Phase::LoggedIn && self.online() {
                    self.inventory_app_reads.insert(*steam_id);
                }
            }
            Event::InventoryApps { steam_id, result } => {
                self.inventory_app_reads.remove(steam_id);
                self.inventory_apps.insert(*steam_id, result.clone());
            }
            Event::PlayerGames { steam_id, result } => {
                self.player_games.insert(*steam_id, result.clone());
            }
            Event::Achievements { app_id, result, .. } => {
                if result.is_err() && matches!(self.achievement_list.get(app_id), Some(Ok(_))) {
                    self.achievement_refresh_failed.insert(*app_id);
                    return;
                }
                self.achievement_refresh_failed.remove(app_id);
                if let Ok(list) = result {
                    let unlocked = list.iter().filter(|a| a.unlocked).count() as u32;
                    self.achievements.insert(*app_id, (unlocked, list.len() as u32));
                }
                self.achievement_list.insert(*app_id, result.clone());
            }
            Event::AchievementUnlocks { .. } | Event::GameAchievementsUnlocked { .. } => {}
            Event::AchievementProgress(list) => {
                for (app, unlocked, total) in list {
                    if unlocked <= total && !matches!(self.achievement_list.get(app), Some(Ok(_))) {
                        self.achievements.insert(*app, (*unlocked, *total));
                    }
                }
            }
            Event::Licenses { count } => self.license_count = *count,
            Event::CurrentCatalogLicense(_) | Event::StoreOsCoverage(_) | Event::StoreOsCatalogWitness(_) => {} // scoped reducers above
            Event::Apps(apps) => {
                model::art::replace_catalog(
                    apps.iter().map(|a| (a.app_id, a.artwork.as_slice())),
                    crate::pics::artwork_language,
                );
                self.apps = Some(apps.iter().map(|a| (a.app_id, a.clone())).collect());
                // A withdrawn app/capability retires the exact visit ticket now,
                // even if the catalog recovers before Properties paints again.
                if self.properties_quota.as_ref().is_some_and(|obs| !self.properties_quota_allowed(obs.ticket.app)) {
                    self.retire_properties_quota();
                }
            }
            Event::FriendRequestRoster(_) => {} // scoped witness applied above
            Event::FriendGroupsRead(receipt) => {
                let live=self.online() && self.phase==Phase::LoggedIn && self.account!="demo";
                self.friend_groups.receive(receipt,self.steam_id,self.launch_epoch,live,&self.friends);
            }
            Event::Friends(list) => {
                let next: HashMap<_,_> = list.iter().copied().collect();
                if self.direct_history.identity().is_some_and(|(_,_,f)| next.get(&f)!=Some(&Relationship::Friend)) {self.direct_history=Default::default();}
                let chats=&mut self.chats;
                self.direct_history_rows.retain(|id,_| {let permitted=next.get(id)==Some(&Relationship::Friend);if !permitted {chats.remove(id);} permitted});
                let first = self.friend_request_roster_revision == 0;
                let before = self.library_friend_presence.len();
                // Before the first full roster, CM presence can precede the
                // list. Afterwards a relationship ABA cannot reuse old facts.
                let prior = &self.friends;
                self.library_friend_presence.retain(|id, _|
                    next.get(id) == Some(&Relationship::Friend)
                    && (first || prior.get(id) == Some(&Relationship::Friend)));
                if before != self.library_friend_presence.len() {
                    let kept = &self.library_friend_presence;
                    self.library_friend_apps.retain(|_, peers| {
                        peers.retain(|id| kept.contains_key(id));
                        !peers.is_empty()
                    });
                }
                if self.friends!=next {
                    for (&id, &relationship) in &self.friends {
                        if relationship == Relationship::Friend && next.get(&id) != Some(&Relationship::Friend) {
                            if let Some(p) = self.personas.get_mut(&id) { p.rich_status = None; }
                        }
                    }
                    // Even an unobserved new friend changes known zero to unknown.
                    self.bump_library_friend_presence();
                    // A feed fetched under the old friend relationship may
                    // not outlive withdrawal/block/removal of that roster.
                    self.hub.invalidate_home_activity();
                }
                self.friends=next;
                self.friend_groups.prune(&self.friends);
            }
            Event::LibraryFriendPresence { owner, epoch, deltas } => {
                self.observe_library_friend_presence(*owner, *epoch, deltas);
            }
            Event::Personas(list) => {
                for p in list {
                    // An explicit raw hide/offline can conservatively retire
                    // a positive; an unscoped raw visible row never grants it.
                    if matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
                        && self.library_friend_presence.get(&p.steam_id).is_some_and(|old|
                            old.status.is_some_and(|status| !matches!(status, PersonaState::Offline | PersonaState::Invisible)))
                    {
                        self.forget_library_friend(p.steam_id);
                        self.bump_library_friend_presence();
                    } else if self.library_friend_presence.get(&p.steam_id)
                        .and_then(|row| row.projected_game().flatten()).is_some()
                    {
                        let was_named = self.personas.get(&p.steam_id)
                            .is_some_and(|old| old.steam_id == p.steam_id && !old.name.trim().is_empty());
                        if was_named != !p.name.trim().is_empty() {
                            self.bump_library_friend_presence();
                        }
                    }
                    let mut p = p.clone();
                    if p.steam_id == self.steam_id {
                        if p.state == model::PersonaState::Invisible {
                            // Invisible: friends don't see our game, so we
                            // don't show it on our own status either.
                            hide_game(&mut p);
                        } else if !p.in_game() {
                            // Steam's echoes of our own persona often leave
                            // the game out; keep the game we know is running
                            // so our status stays "In game" (green) instead
                            // of falling back to Online.
                            p.game_app_id = self.playing;
                        }
                    }
                    self.personas.insert(p.steam_id, p);
                }
            }
            Event::Message(m) => {
                let chat = self.chats.get_or_default(m.friend);
                // Keep the existing short echo heuristic. Late replays outside that
                // window must match the full payload at the exact same second.
                let echo = chat.iter().rev().take(5).any(|c| {
                    c.time.abs_diff(m.time) < 5 && same_direct_payload(c, m)
                });
                let at = chat.partition_point(|c| c.time <= m.time);
                if !echo && !chat[..at].iter().rev().take_while(|c| c.time == m.time).any(|c| same_direct_payload(c, m)) {
                    chat.insert(at, m.clone());
                    if m.from != self.steam_id {
                        *self.unread.entry(m.friend).or_default() += 1;
                        self.typing.remove(&m.friend);
                    }
                }
            }
            Event::Typing { from } => {
                self.typing.insert(*from, std::time::Instant::now());
            }
            Event::DirectHistoryStarted(read) => {
                if self.may_show_direct_history(read.owner,read.epoch,read.friend) {
                    self.direct_history.observe(*read);
                }
            }
            Event::DirectHistoryPage {read, rows, more} => {
                if !self.may_show_direct_history(read.owner,read.epoch,read.friend) {return}
                let oldest = rows.as_ref().and_then(|v|v.iter().map(|(k,_)|*k).min());
                let valid=rows.as_ref().is_some_and(|v|v.iter().all(|(key,m)|
                    key.0!=0 && u64::from(key.0)==m.time && m.friend==read.friend
                    && (m.from==read.owner || m.from==read.friend) && read.before.is_none_or(|b|*key<b)));
                if self.direct_history.finish(*read,oldest,*more,valid)!=Some(true) {return}
                if let Some(rows)=rows {
                    if !self.chats.contains_key(&read.friend) {self.direct_history_rows.remove(&read.friend);}
                    let chat=self.chats.get_or_default(read.friend);
                    let server=self.direct_history_rows.get_or_default(read.friend);
                    merge_direct_page(chat,server,rows,read.before,*more,read.owner);
                }
            }
            Event::History { friend, messages } => {
                if self.direct_history.identity().is_some_and(|(_,_,f)|f==*friend) {return} // never mix a late legacy result into this ticketed reader
                self.direct_history_rows.remove(friend);
                let chat = self.chats.get_or_default(*friend);
                let mut merged = messages.clone();
                merged.sort_by_key(|m| m.time);
                if let Some(newest) = merged.last().map(|m| m.time) {
                    // Direct messages have no ordinal. Match one occurrence at a
                    // time so a partial final second cannot swallow a live arrival.
                    let mut boundary: Vec<_> = messages.iter().filter(|m| m.time == newest).collect();
                    let tail = chat.partition_point(|m| m.time < newest);
                    for live in &chat[tail..] {
                        if live.time == newest
                            && let Some(i) = boundary.iter().position(|m| same_direct_payload(m, live))
                        {
                            boundary.swap_remove(i);
                            continue;
                        }
                        merged.push(live.clone());
                    }
                    *chat = merged;
                }
            }
            Event::ChatGroups(list) => {
                // A complete authoritative list can remove a room or rotate a
                // membership without a separate ChatGroupRemoved event.
                // Evaluate the source rows, not merge_group's cosmetic fallback.
                self.group_text_roster.clear();
                let mut seen = std::collections::BTreeSet::new();
                for g in list {
                    if !seen.insert(g.id) { self.group_text_roster.remove(&g.id); continue; }
                    self.group_text_roster.insert(g.id, crate::chat_groups::unique_text_rooms(&g.rooms));
                }
                let candidates: std::collections::BTreeSet<_> = list.iter().filter(|g|
                    self.group_text_roster.contains_key(&g.id) &&
                    self.chat_groups.get(&g.id).is_some_and(|old| old.time_joined == g.time_joined))
                    .flat_map(|g| crate::chat_groups::readable_text_rooms(g).into_iter().map(move |room| (g.id, room))).collect();
                self.retain_room_pages(|key| candidates.contains(key));
                let mut next = BTreeMap::new();
                for g in list {
                    let mut merged = g.clone();
                    if let Some(prev) = self.chat_groups.get(&g.id) {
                        merge_group(&mut merged, prev, true);
                    }
                    next.insert(merged.id, merged);
                }
                // Management and search rows belong to the membership that supplied
                // them, not merely the same group ID, even on a reconnect snapshot.
                let old = &self.chat_groups;
                let roster = &self.group_text_roster;
                let joined: BTreeMap<_, _> = list.iter()
                    .filter(|g| roster.contains_key(&g.id) && g.time_joined != 0)
                    .map(|g| (g.id, g)).collect();
                let same_membership = |id: &GroupChatId| {
                    joined.get(id).zip(old.get(id)).is_some_and(|(new, old)| new.time_joined == old.time_joined)
                };
                let same_authority = |id: &GroupChatId| {
                    same_membership(id) && joined.get(id).zip(old.get(id))
                        .is_some_and(|(new, old)| Self::same_management_authority(old, new))
                };
                self.group_member_search.retain(|id, _| same_membership(id));
                self.group_invite_links.retain(|id, _| same_authority(id));
                self.group_bans.retain(|id, _| same_authority(id));
                self.chat_groups = next;
            }
            Event::ChatGroupUpdated(g) => {
                let mut merged = g.clone();
                if let Some(prev) = self.chat_groups.get(&g.id) {
                    merge_group(&mut merged, prev, false);
                }
                if self.chat_groups.get(&g.id).is_some_and(|old| group_membership_changed(g, old)) {
                    self.retain_room_pages(|(gid, _)| *gid != g.id);
                    self.group_text_roster.remove(&g.id); // wait for authenticated GetMy, not a preview
                    self.retire_group_management(g.id);
                } else if g.full_loaded && let Some(rooms) = self.group_text_roster.get_mut(&g.id) {
                    *rooms = crate::chat_groups::unique_text_rooms(&g.rooms);
                }
                if self.chat_groups.get(&g.id).is_some_and(|old| !Self::same_management_authority(old, &merged)) {
                    self.retire_group_management(g.id);
                }
                self.chat_groups.insert(g.id, merged);
                self.prune_group_pages(g.id);
            }
            Event::GroupHeaderUpdated(g) => {
                let Some(entry) = self.chat_groups.get_mut(&g.id) else { return };
                entry.name = g.name.clone();
                entry.tagline = g.tagline.clone();
                entry.avatar_url = g.avatar_url.clone();
                if g.owner_id != 0 {
                    entry.owner_id = g.owner_id;
                }
                entry.clan_id = g.clan_id;
                entry.app_id = g.app_id;
                if g.default_role_id != 0 {
                    entry.default_role_id = g.default_role_id;
                }
                if !g.roles.is_empty() {
                    entry.roles = g.roles.clone();
                }
                if !g.role_actions.is_empty() {
                    entry.role_actions = g.role_actions.clone();
                }
                // A header packet invalidates actor-side reads immediately.
                // Existing links/bans must not be shown after a policy change.
                self.retire_group_management(g.id);
                self.prune_group_pages(g.id);
            }
            Event::GroupMembersUpdated { group_id, members, total, virtualized } => {
                let Some(entry) = self.chat_groups.get_mut(group_id) else { return };
                if *virtualized {
                    // Virtualized view updates can arrive as incremental deltas; merge by account_id
                    // instead of replacing the whole list with a 1-member delta.
                    for m in members {
                        if let Some(existing) = entry.members.iter_mut().find(|e| e.account_id == m.account_id) {
                            existing.state = m.state;
                        } else {
                            entry.members.push(m.clone());
                        }
                    }
                    if entry.members.len() > 200 {
                        entry.members.truncate(200);
                    }
                } else {
                    entry.members = members.clone();
                }
                entry.virtualized_members = *virtualized;
                if let Some(n) = total {
                    entry.active_member_count = *n;
                }
            }
            Event::ChatGroupRemoved(id) => self.retire_chat_group(*id),
            Event::GroupJoined(_) => {}
            Event::GroupHistoryReadback { ticket, outcome } => {
                use crate::{GroupHistoryOutcome as Outcome, GroupHistoryStatus as Status};
                if self.phase != Phase::LoggedIn || !self.online() || self.steam_id == 0
                    || ticket.owner != self.steam_id || ticket.epoch == 0 || ticket.epoch != self.launch_epoch
                    || !ticket.current() || !self.group_history_allowed(ticket.group, ticket.room) { return; }
                let key = (ticket.group, ticket.room, ticket.before);
                if matches!(outcome, Outcome::Loading) {
                    // Retire old view/role readbacks, while keeping transcript
                    // rows and each independent cursor of the current visit.
                    self.group_history_reads.retain(|_, (old, _)| old.current());
                    if self.group_history_reads.get(&key).is_some_and(|(old, _)| old.order >= ticket.order) { return; }
                    if !self.group_history_reads.contains_key(&key) && self.group_history_reads.len() >= 128 {
                        if let Some(oldest) = self.group_history_reads.iter().min_by_key(|(_, (t, _))| t.order).map(|(k, _)| *k) {
                            self.group_history_reads.remove(&oldest);
                        }
                    }
                    self.group_history_reads.insert(key, (*ticket, Status::Loading));
                } else {
                    // The real transport allows only one terminal per read.
                    // A different ticket (or duplicate terminal) is not evidence.
                    if self.group_history_reads.get(&key) != Some(&(*ticket, Status::Loading)) { return; }
                    match outcome {
                        Outcome::Failed => { self.group_history_reads.insert(key, (*ticket, Status::Failed)); }
                        Outcome::Page { more, messages } => {
                            if messages.iter().any(|m| (m.group_id, m.chat_id) != (ticket.group, ticket.room)) { return; }
                            self.apply_projected(&Event::GroupHistory { group_id: ticket.group, chat_id: ticket.room,
                                prepend: ticket.before.is_some(), more: *more, messages: messages.clone() });
                            self.group_history_reads.insert(key, (*ticket, Status::Ready));
                        }
                        Outcome::Loading => unreachable!(),
                    }
                }
            }
            Event::GroupHistory { group_id, chat_id, prepend, more, messages } => {
                let room = (*group_id, *chat_id);
                if !self.group_text_roster.get(group_id).is_some_and(|raw| raw.contains(chat_id))
                    || !self.chat_groups.get(group_id).is_some_and(|g| crate::chat_groups::confirmed_room_history(g, *chat_id))
                    || messages.iter().any(|m| (m.group_id, m.chat_id) != room) {
                    return;
                }
                if !self.group_messages.contains_key(&room) {
                    self.group_more_history.remove(&room);
                    self.group_history_frontiers.remove(&room);
                }
                let oldest = messages.iter().map(|m| (m.time, m.ordinal)).min();
                match (oldest, self.group_history_frontiers.get(&room).copied()) {
                    (Some(page), prior) if prior.is_none_or(|prior| page < prior) => {
                        self.group_history_frontiers.insert(room, page);
                        self.group_more_history.insert(room, *more);
                    }
                    (Some(page), Some(prior)) if page == prior && !more => {
                        self.group_more_history.insert(room, false);
                    }
                    (None, _) if *prepend && !more => {
                        // The server answered the older-page request at end of history.
                        self.group_more_history.insert(room, false);
                    }
                    (None, None) => {
                        self.group_more_history.entry(room).or_insert(*more);
                    }
                    _ => {} // A recent (or empty) refresh cannot move an older frontier forward.
                }
                let chat = self.group_messages.get_or_default(room);
                merge_room_history(chat, messages, self.steam_id, *prepend);
                // Mirror the bounded room cache when it evicts a room.
                if self.group_more_history.len() > 128 {
                    let cached: std::collections::HashSet<_> =
                        self.group_messages.iter().map(|(room, _)| *room).collect();
                    self.group_more_history.retain(|room, _| cached.contains(room));
                    self.group_history_frontiers.retain(|room, _| cached.contains(room));
                }
            }
            Event::GroupMessage(m) => {
                // Live delivery does not require history-read permission (a
                // chat-only role can post). Never recreate a departed room or
                // import a pre-rejoin live notification from its old identity.
                if !self.group_text_roster.get(&m.group_id).is_some_and(|raw| raw.contains(&m.chat_id))
                    || !self.chat_groups.get(&m.group_id).is_some_and(|g| m.chat_id != 0
                    && g.rooms.iter().filter(|r| r.id == m.chat_id).count() == 1
                    && g.channel(m.chat_id).is_some_and(|r| !r.voice_allowed)
                    && (g.time_joined == 0 || m.time >= u64::from(g.time_joined))) { return; }
                let chat = self.group_messages.get_or_default((m.group_id, m.chat_id));
                // Both history merges and live inserts keep the room in server order.
                let key = (m.time, m.ordinal);
                let end = chat.partition_point(|x| (x.time, x.ordinal) <= key);
                let radius = if m.from == self.steam_id { 4 } else { 0 };
                let start = chat.partition_point(|x| x.time < m.time.saturating_sub(radius));
                let duplicate = chat[start..].iter()
                    .take_while(|x| x.time <= m.time.saturating_add(radius))
                    .any(|x| same_group_msg(x, m, self.steam_id));
                if !duplicate {
                    let at_tail = end == chat.len();
                    chat.insert(end, m.clone());
                    if let Some(g) = self.chat_groups.get_mut(&m.group_id) {
                        let group_muted = g.unread_muted;
                        if let Some(ch) = g.channel_mut(m.chat_id) {
                            let time = m.time as u32;
                            let latest = at_tail && time >= ch.time_last_message;
                            if latest {
                                ch.time_last_message = time;
                                ch.accountid_last_message = steam_id_to_account(m.from);
                                if !m.text.is_empty() {
                                    ch.last_message.clone_from(&m.text);
                                }
                            }
                            if m.from == self.steam_id {
                                if latest {
                                    ch.time_last_ack = ch.time_last_ack.max(time);
                                    ch.unread = 0;
                                }
                            } else if (time > ch.time_last_ack || (time == ch.time_last_ack && latest))
                                && m.server_msg.is_none() && !group_muted && !ch.unread_muted
                            {
                                // A peer may have sent a later ordinal in the same second.
                                ch.unread += 1;
                            }
                        }
                    }
                }
            }
            Event::GroupMessageDeleted { group_id, chat_id, messages } => {
                if let Some(list) = self.group_messages.get_mut(&(*group_id, *chat_id)) {
                    for msg in list {
                        if messages.iter().any(|&(t, o)| msg.time as u32 == t && msg.ordinal == o) {
                            msg.deleted = true;
                        }
                    }
                }
            }
            Event::GroupMessageReaction { group_id, chat_id, timestamp, ordinal, reaction_type, reaction, reactor, is_add } => {
                if let Some(list) = self.group_messages.get_mut(&(*group_id, *chat_id)) {
                    if let Some(msg) = list.iter_mut().find(|m| m.time as u32 == *timestamp && m.ordinal == *ordinal) {
                        let mine = *reactor == self.steam_id;
                        if let Some(r) = msg.reactions.iter_mut().find(|r| r.reaction_type == *reaction_type && r.reaction == *reaction) {
                            if *is_add {
                                if !mine || !r.reacted {
                                    r.count = r.count.saturating_add(1);
                                }
                                if mine {
                                    r.reacted = true;
                                }
                            } else {
                                if !mine || r.reacted {
                                    r.count = r.count.saturating_sub(1);
                                }
                                if mine {
                                    r.reacted = false;
                                }
                            }
                            msg.reactions.retain(|r| r.count > 0);
                        } else if *is_add {
                            msg.reactions.push(model::MessageReaction {
                                reaction_type: *reaction_type,
                                reaction: reaction.clone(),
                                count: 1,
                                reacted: mine,
                            });
                        }
                    }
                }
            }
            Event::GroupAck { group_id, chat_id, timestamp } => {
                if let Some(ch) = self.chat_groups.get_mut(group_id).and_then(|g| g.channel_mut(*chat_id)) {
                    advance_group_ack(ch, *timestamp);
                }
            }
            Event::UnreadFriendMessages(rows) => {
                for &(friend, count) in rows {
                    if friend != 0 && count > 0 {
                        let entry = self.unread.entry(friend).or_default();
                        *entry = (*entry).max(count);
                    }
                }
            }
            Event::FriendMessagesAcked { friend, .. } => {
                self.unread.remove(friend);
            }
            Event::FriendRichPresence { owner, epoch, steam_id, app_id, rich_status } => {
                if self.online() && self.phase == Phase::LoggedIn && self.account != "demo"
                    && *owner != 0 && *owner == self.steam_id && *epoch != 0 && *epoch == self.launch_epoch
                    && let Some(p) = self.personas.get_mut(steam_id)
                    && visible_rich_presence_app(p) == Some(*app_id)
                {
                    p.rich_status = Some(rich_status.clone());
                }
            }
            Event::GroupMemberChanged { group_id, member, change } => {
                // A self removal never leaves room or management data behind,
                // regardless of which explicit removal projection reached State.
                if self.steam_id != 0 && member.steam_id == self.steam_id && matches!(change, 2 | 3 | 10) {
                    self.retire_chat_group(*group_id);
                    return;
                }
                if let Some(g) = self.chat_groups.get_mut(group_id) {
                    // 2 = Parted, 3 = Kicked, 10 = Banned
                    if matches!(change, 2 | 3 | 10) {
                        let before = g.members.len();
                        g.members.retain(|m| m.steam_id != member.steam_id);
                        if g.members.len() < before {
                            g.active_member_count = g.active_member_count.saturating_sub(1);
                        }
                    } else if *change == 1 {
                        // Joined. An invite (4), dismissal (8) or mute (9) is not a join.
                        if let Some(existing) = g.members.iter_mut().find(|m| m.steam_id == member.steam_id) {
                            *existing = member.clone();
                        } else {
                            g.members.push(member.clone());
                            g.active_member_count = g.active_member_count.max(g.members.len() as u32);
                        }
                        if member.steam_id == self.steam_id {
                            g.my_rank = member.rank;
                            g.my_role_ids = member.role_ids.clone();
                        }
                    } else if matches!(change, 7 | 12) {
                        // A partial rank/role update must not revive a departed member.
                        if let Some(existing) = g.members.iter_mut().find(|m| m.steam_id == member.steam_id) {
                            if *change == 7 {
                                existing.rank = member.rank;
                            } else {
                                existing.role_ids = member.role_ids.clone();
                            }
                        }
                        if member.steam_id == self.steam_id {
                            if *change == 7 {
                                g.my_rank = member.rank;
                            } else {
                                g.my_role_ids = member.role_ids.clone();
                            }
                        }
                    }
                }
                if member.steam_id == self.steam_id {
                    if matches!(change, 1 | 7 | 9 | 12) { self.retire_group_management(*group_id); }
                    self.prune_group_pages(*group_id);
                }
            }
            Event::GroupRoomsChanged { group_id, default_chat_id, rooms } => {
                self.group_invite_links.remove(group_id);
                if let Some(raw) = self.group_text_roster.get_mut(group_id) {
                    *raw = crate::chat_groups::unique_text_rooms(rooms);
                }
                if let Some(g) = self.chat_groups.get_mut(group_id) {
                    let old = std::mem::take(&mut g.rooms);
                    g.rooms = rooms
                        .iter()
                        .map(|r| {
                            let mut ch = r.clone();
                            if let Some(prev) = old.iter().find(|p| p.id == ch.id) {
                                merge_room_activity(&mut ch, prev);
                                ch.time_first_unread = prev.time_first_unread;
                                ch.time_last_mention = prev.time_last_mention;
                                ch.unread_muted = prev.unread_muted;
                            }
                            ch
                        })
                        .collect();
                    g.sort_rooms();
                    if *default_chat_id != 0 {
                        g.default_chat_id = *default_chat_id;
                    }
                    g.active_voice_member_count = g.rooms.iter().map(|r| r.members_in_voice.len() as u32).sum();
                }
                self.prune_group_pages(*group_id);
            }
            Event::GroupInviteResolved { key, result } => {
                self.group_invite_previews.insert(key.clone(), result.clone());
            }
            Event::GroupManagement(receipt) => {
                if self.online() && self.phase == Phase::LoggedIn {
                    receipt.apply(self.steam_id, self.launch_epoch, |event| self.apply(event));
                }
            }
            Event::GroupInviteLinks { group_id, result } => {
                if self.group_text_roster.contains_key(group_id)
                    && self.chat_groups.get(group_id).is_some_and(|g| g.time_joined != 0)
                {
                    self.group_invite_links.insert(*group_id, result.clone());
                }
            }
            Event::GroupBanList { group_id, result } => {
                if self.group_text_roster.contains_key(group_id)
                    && self.chat_groups.get(group_id).is_some_and(|g| g.time_joined != 0)
                {
                    self.group_bans.insert(*group_id, result.clone());
                }
            }
            Event::GroupMemberSearch { group_id, results } => {
                // Do not re-seed a departed group's cache while absent.
                if self.chat_groups.get(group_id).is_some_and(|g| g.time_joined != 0) {
                    self.group_member_search.insert(*group_id, results.clone());
                }
            }
            // A developer attaching a game by hand: nothing to show.
            Event::GameAttached { .. }
            | Event::GameOverlay { .. }
            | Event::GameTextInputOpen { .. }
            | Event::GameTextInputDismiss { .. } => {}
            Event::LaunchEpoch { owner, epoch } => {
                if self.phase == Phase::LoggedIn && self.steam_id == *owner && *epoch > self.launch_epoch {
                    self.retire_properties_quota();
                    self.properties_quota_epoch = (*owner != 0 && self.account != "demo").then_some((*owner, *epoch));
                    self.profile_review_login = (*owner != 0 && self.account != "demo").then_some((*owner, *epoch));
                    self.comment_page_login = (*owner != 0 && self.account != "demo").then_some((*owner, *epoch));
                    self.launch_epoch = *epoch;
                    self.support_reads = Default::default();
                    self.support_read_identity = None;
                    if *owner != 0 && self.account != "demo" && *epoch > self.support_read_epoch_floor {
                        self.support_read_epoch_floor = *epoch;
                        self.support_read_identity = Some((*owner, *epoch));
                    }
                    self.retire_recent_players_reads();
                    if *owner != 0 && self.account != "demo" && *epoch > self.recent_players_epoch_floor {
                        self.recent_players_epoch_floor = *epoch;
                        self.recent_players_scope = Some((*owner,*epoch));
                    }
                    self.group_history_reads.clear();
                    self.friend_groups.retire();
                    self.retire_avatar_motion();
                    if *owner != 0 && self.account != "demo" && *epoch > self.avatar_motion_epoch_floor {
                        self.avatar_motion_epoch_floor = *epoch;
                        self.avatar_motion_identity = Some((*owner, *epoch));
                    }
                    // A new actor transport invalidates only this read cache,
                    // even if the owner and app/language are unchanged.
                    self.retire_detail_news();
                    self.detail_news_identity = (*owner != 0 && self.account != "demo").then_some((*owner, *epoch));
                    if *owner != 0 && self.account != "demo" && *epoch > self.notification_read_epoch_floor {
                        self.notification_read_epoch_floor = *epoch;
                        self.notification_read_epoch = Some((*owner, *epoch));
                    }
                    self.retire_startup_movies();
                    if *owner != 0 && self.account != "demo" && *epoch > self.startup_movies_epoch_floor {
                        self.startup_movies_epoch_floor = *epoch;
                        self.startup_movies_identity = Some((*owner, *epoch));
                    }
                    self.osk_inventory = crate::OskInventory {
                        scope: (*owner != 0 && self.account != "demo").then_some((*owner, *epoch)),
                        ready: None,
                    };
                    self.stop_review_binding = None;
                    self.stop_review_outcome = None;
                    self.force_exit_review_binding = None;
                    self.retire_store_recs();
                    if *owner != 0 && self.account != "demo" {
                        self.store_recs_identity = Some((*owner, *epoch));
                    }
                    // The actor publishes LaunchEpoch before Link::Online on
                    // reconnect. Arm the new identity here, not on Online;
                    // the actual request/response paths also require Online.
                    if *owner!=0 && self.account!="demo" {
                        let online=self.online();
                        self.hub.activate_home_activity(*owner,*epoch,online);
                    } else {
                        self.hub.retire_home_activity();
                    }
                    self.integrity_verifies.clear();
                    self.integrity_verify_rejections.clear();
                    self.integrity_verify_epoch = (*owner != 0 && self.account != "demo").then_some((*owner, *epoch));
                    self.card_sets.clear();
                    self.card_set_epoch = if *owner != 0 && self.online() && self.account != "demo" {
                        *epoch
                    } else { 0 };
                    self.retire_cloud_choice_views();
                    self.family = None;
                    self.family_running = None;
                    self.family_copy_index = None;
                    self.family_missing_row_fence = None;
                    self.family_action = None;
                    self.other_device_playing = None;
                    self.steam_collection_rules = None;
                    self.launch_scope = None;
                    self.launch_outcome = None;
                    self.launching = None;
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::LaunchCopyReceipt(receipt) => {
                if !self.online() || self.phase != Phase::LoggedIn
                    || !receipt.ticket.matches_context(self.steam_id, self.launch_epoch)
                    || self.launch_copy_receipt.as_ref().is_some_and(|old| old.ticket.attempt() >= receipt.ticket.attempt())
                { return; }
                if let crate::LaunchCopyStatus::Accepted(scope) = receipt.status {
                    if !receipt.ticket.matches_context(scope.owner, scope.login_epoch)
                        || scope.app_id != receipt.ticket.app_id() || scope.turn == 0
                        || self.launch_scope.is_some_and(|old| old.same_turn(&scope) || old.turn >= scope.turn)
                    { return; }
                }
                self.launch_copy_receipt = Some(receipt.clone());
            }
            Event::LaunchScoped { scope, outcome } => self.apply_launch_receipt(*scope, outcome),
            Event::CloudReviewOrigin { owner, epoch, app_id, report, origin } => {
                if self.online() && self.steam_id == *owner && *owner != 0 && self.launch_epoch == *epoch
                    && *app_id != 0 && origin.is_none_or(|s| s.owner == *owner && s.login_epoch == *epoch && s.app_id == *app_id
                        && s.phase == crate::LaunchPhase::Cloud && self.matches_launch_receipt(&s)) {
                    self.cloud_review_origins.insert(*app_id, (report.clone(), *origin));
                }
            }
            Event::DlcPlanReceipt { owner, login_epoch, app_id, ticket, accepted } => {
                if self.online() && self.phase == Phase::LoggedIn && *owner != 0
                    && self.steam_id == *owner && self.launch_epoch == *login_epoch
                    && *app_id != 0 && *ticket != 0 {
                    self.dlc_plan_receipts.entry((*app_id, *ticket)).or_insert(*accepted);
                }
            }
            Event::CloudChoiceReceipt { ticket, status } => self.receive_cloud_choice(ticket, status),
            Event::CloudHoldCancelRejected { scope, .. } => {
                if self.launch_scope == Some(*scope) && self.matches_launch_receipt(scope)
                    && self.launch_outcome == Some(crate::LaunchOutcome::HeldCloudReview) {
                    self.cloud_hold_cancel_rejected = Some(*scope);
                }
            }
            Event::OtherDevicePlaying { owner, epoch, blocked, app_id } => {
                if self.online() && self.steam_id != 0 && self.steam_id == *owner && self.launch_epoch == *epoch {
                    if *blocked == Some(true) && self.playing.is_some()
                        && app_id.is_none_or(|id| self.playing == Some(id)) {
                        self.retire_force_exit_review();
                    }
                    self.other_device_playing = blocked.map(|value| (value, *app_id, std::time::Instant::now()));
                    if *blocked == Some(true) && self.cloud_presentation_epoch_current()
                        && let Some(app) = *app_id && app != 0
                        && let Some(stamp) = self.cloud_readouts.get(&app)
                            .filter(|stamp| stamp.app_id == app && self.cloud_stamp_current(stamp))
                    {
                        self.cloud_remote_overlap_turns.insert(app, stamp.turn);
                    }
                }
            }
            Event::GameLaunching { app_id } => {
                self.launching = Some(*app_id);
            }
            // These receipts are not game lifecycle events.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::LaunchAbortReady(_) | Event::LaunchAbortStatus { .. } => {}
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::LaunchCancelled { app_id } => {
                self.clear_legacy_launch_preparation(*app_id);
                if self.launching == Some(*app_id) {
                    self.launching = None;
                }
            }
            Event::GameStarted { app_id } => {
                self.stop_review_binding = None;
                self.stop_review_outcome = None;
                self.force_exit_review_binding = None;
                if self.launching == Some(*app_id) {
                    self.launching = None;
                }
                self.playing = Some(*app_id);
                self.playing_revision = self.playing_revision.wrapping_add(1);
                self.game_lobby = None;
                self.game_connect = None;
                // Show it on our own status right away, like Steam (unless
                // we're invisible).
                let me = self.steam_id;
                let p = self.personas.entry(me).or_insert_with(|| Persona { steam_id: me, ..Default::default() });
                if p.state != model::PersonaState::Invisible {
                    p.game_app_id = Some(*app_id);
                }
            }
            Event::StopReviewReady { ticket } => {
                if self.phase == Phase::LoggedIn && self.account != "demo"
                    && self.playing == Some(ticket.app_id)
                    && ticket.matches(self.steam_id, self.launch_epoch, ticket.app_id)
                    && ticket.route_nonce > self.stop_review_floor {
                    self.stop_review_floor = ticket.route_nonce;
                    self.stop_review_outcome = None;
                    self.force_exit_review_binding = None;
                    self.stop_review_binding = Some((*ticket, self.playing_revision));
                }
            }
            Event::StopReviewRevoked { ticket } => {
                if self.stop_review_binding.is_some_and(|(current, _)| current == *ticket) {
                    self.stop_review_binding = None;
                }
            }
            Event::StopReviewOutcome { ticket, status } => {
                use crate::GameExitStatus::*;
                let current = self.phase == Phase::LoggedIn && self.account != "demo"
                    && self.playing == Some(ticket.app_id)
                    && ticket.matches(self.steam_id, self.launch_epoch, ticket.app_id);
                let revision = self.playing_revision;
                let admitted = self.stop_review_binding == Some((*ticket, revision));
                let closing = self.stop_review_outcome == Some((*ticket, revision, Closing));
                if current && ((admitted && matches!(status, Closing | Rejected))
                    || (closing && *status == Failed)) {
                    self.stop_review_binding = None;
                    self.stop_review_outcome = Some((*ticket, revision, *status));
                }
            }
            Event::ForceExitReviewReady { ticket } => {
                if ticket.nonce > self.force_exit_review_floor
                    && self.force_exit_origin_current(ticket.ordinary)
                    && self.game_exit_status(ticket.ordinary.app_id) == crate::GameExitStatus::Closing
                    && ticket.matches(self.steam_id, self.launch_epoch, ticket.ordinary.app_id)
                    && self.stop_review_outcome == Some((ticket.ordinary, self.playing_revision, crate::GameExitStatus::Closing))
                {
                    self.force_exit_review_floor = ticket.nonce;
                    self.force_exit_review_binding = Some((*ticket, self.playing_revision));
                }
            }
            Event::ForceExitReviewRevoked { ticket } => {
                if ticket.matches(self.steam_id, self.launch_epoch, ticket.ordinary.app_id) {
                    self.force_exit_review_floor = self.force_exit_review_floor.max(ticket.nonce);
                }
                if self.force_exit_review_binding.is_some_and(|(current, _)| current == *ticket) {
                    self.force_exit_review_binding = None;
                }
            }
            // The terminal marker carries evidence only. The immediately
            // following ordinary stop still owns all lifecycle/Cloud cleanup.
            Event::NativeLauncherExit { .. } | Event::RequestedGameExit { .. } | Event::CloudInitialConflictCheck { .. } => {}
            Event::GameStopped { app_id } => {
                if self.stop_review_outcome.is_some_and(|(ticket, _, _)| ticket.app_id == *app_id) {
                    self.stop_review_outcome = None;
                    self.force_exit_review_binding = None;
                }
                if self.stop_review_binding.is_some_and(|(ticket, _)| ticket.app_id == *app_id) {
                    self.stop_review_binding = None;
                }
                if self.launching == Some(*app_id) {
                    self.launching = None;
                }
                if self.playing == Some(*app_id) {
                    self.playing = None;
                    self.playing_revision = self.playing_revision.wrapping_add(1);
                    self.game_lobby = None;
                    self.game_connect = None;
                    if let Some(p) = self.personas.get_mut(&self.steam_id) {
                        p.game_app_id = None;
                        p.game_name = None;
                    }
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::SteamExitRequested { .. } => {}
            Event::AntiCheatWarning { app_id, .. } | Event::SteamHandoffRequested { app_id, .. } => {
                if self.launching == Some(*app_id) {
                    self.launching = None;
                }
            }
            Event::GameLobby { app_id, lobby } if self.playing == Some(*app_id) => self.game_lobby = *lobby,
            Event::GameConnect { app_id, connect } if self.playing == Some(*app_id) => self.game_connect = connect.clone(),
            Event::GameLobby { .. } | Event::GameConnect { .. } => {}
            Event::LoggedOut { reason } => {
                self.inventory_access = None;
                *self = State {
                    last_error: Some(reason.clone()),
                    playing_revision: self.playing_revision.wrapping_add(1),
                    ..Default::default()
                };
            }
            Event::ChatAttachmentFailed(_) | Event::ChatTextUnconfirmed => {}
            Event::Error(msg) => { self.last_error = Some(msg.clone()); }
            Event::StoreAccountPreferencesChanged { .. } => {} // reduced only by the scoped hint helper
            Event::StoreError(_) => {} // A store operation does not own a launch turn.
            Event::KeyActivated(_) | Event::WorkshopUnsubscribed { .. } | Event::WorkshopMutationResult { .. } => {}
            Event::WorkshopResults { .. } | Event::WorkshopSubscribed { .. } | Event::WorkshopSync { .. }
            | Event::WorkshopSyncStarted { .. } | Event::WorkshopSyncScoped { .. } | Event::FreeLicense { .. } => {}
            // The requesting catalog owns its pending/displayed state. Do not
            // change unrelated launch state or a global error on a query failure.
            Event::WorkshopQueryFailed { .. } => {}
            Event::Download(d) => {
                self.downloads.insert(d.app_id, d.clone());
            }
            Event::DownloadQueue(q) => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                for &id in q {
                    self.retire_download_result(id);
                }
                self.download_queue = q.clone();
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::HeldReconnectResult { .. } => {} // exact in-process sweep receipt; never a queue state
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::HeldDownloads { owner, state } => {
                if *owner != 0 && *owner == self.steam_id && self.phase == Phase::LoggedIn {
                    if let Some((id, _)) = state.worker().filter(|job| Some(*job) != self.held.worker()) {
                        self.retire_download_result(id);
                    }
                    for row in &state.rows {
                        let id = row.request.app_id;
                        if self.downloads.get(&id).is_some_and(|d| !d.verifying()) {
                            self.downloads.remove(&id);
                        }
                    }
                    self.held = state.clone();
                }
            }
            Event::VerifyFinished { app_id, .. } => {
                if self.downloads.get(app_id).is_some_and(|d| d.verifying()) {
                    self.downloads.remove(app_id);
                }
            }
            Event::IntegrityVerify(event) => self.apply_integrity_verify(event),
            Event::MoveProgress { app_id, done_bytes, total_bytes } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.move_snapshots.contains_key(app_id) { return; }
                self.moving.insert(*app_id, TransferProgress { done_bytes: *done_bytes, total_bytes: *total_bytes });
            }
            Event::MoveFinished { app_id, .. } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.move_snapshots.contains_key(app_id) { return; }
                self.moving.remove(app_id);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::MoveAccepted(snapshot) => self.apply_move_snapshot(snapshot, true, false),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::MoveProgressScoped(snapshot) => self.apply_move_snapshot(snapshot, false, false),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::MoveTerminal { snapshot, .. } => self.apply_move_snapshot(snapshot, false, true),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::ArchiveReadback(t, u) => self.apply_archive_readback(t, *u),
            Event::BackupProgress { app_id, done_bytes, total_bytes } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.archive_ticket(*app_id, false).is_some() || self.archive_ticket(*app_id, true).is_some() { return; }
                self.backing_up.insert(*app_id, TransferProgress { done_bytes: *done_bytes, total_bytes: *total_bytes });
            }
            Event::BackupFinished { app_id, .. } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.archive_ticket(*app_id, false).is_some() { return; }
                self.backing_up.remove(app_id);
            }
            Event::RestoreProgress { app_id, name, done_bytes, total_bytes } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.restoring.as_ref().is_some_and(|r| self.archive_ticket(r.app_id, true).is_some()) || self.archive_ticket(*app_id, false).is_some() { return; }
                self.restoring = Some(RestoreProgress {
                    app_id: *app_id,
                    name: name.clone(),
                    done_bytes: *done_bytes,
                    total_bytes: *total_bytes,
                });
            }
            Event::RestoreFinished { .. } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.restoring.as_ref().is_some_and(|r| self.archive_ticket(r.app_id, true).is_some()) { return; }
                self.restoring = None;
            }
            Event::DownloadFinished { app_id, result, .. } => match result {
                Err(crate::DownloadFinishError::Cancelled) => {
                    // Retire only this download; a verify has its own terminal receipt.
                    if !self.downloads.get(app_id).is_some_and(model::DownloadStatus::verifying) {
                        self.downloads.remove(app_id);
                    }
                }
                Err(crate::DownloadFinishError::Failed(message)) => {
                    if let Some(d) = self.downloads.get_mut(app_id) {
                        d.phase = model::DownloadPhase::Failed;
                        d.error = Some(message.clone());
                    }
                }
                Ok(_) => {
                    if let Some(d) = self.downloads.get_mut(app_id) {
                        d.phase = model::DownloadPhase::Done;
                    }
                }
            },
            Event::Wishlist(w) => {
                self.wishlist = Some(w.clone());
                self.wishlist_status = Default::default();
            }
            Event::WishlistStatus(status) => self.wishlist_status = status.clone(),
            Event::Cart(c) => {
                if self.phase == Phase::LoggedIn && self.steam_id != 0 && self.online() {
                    self.cart = Some(c.clone());
                    self.cart_status = Default::default();
                }
            }
            Event::OwnedOskAssets { owner, epoch, assets } => {
                if self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
                    && *owner != 0 && *owner == self.steam_id && *epoch != 0 && *epoch == self.launch_epoch
                    && self.osk_inventory.scope == Some((*owner, *epoch)) && self.osk_inventory.ready.is_none()
                {
                    self.osk_inventory.ready = Some(assets.clone());
                }
            }
            Event::InventoryAccess { owner, key } => {
                if self.phase == Phase::LoggedIn && self.online() && *owner == self.steam_id && *owner != 0 && self.account != "demo" {
                    if self.inventory_access.as_ref().is_some_and(|old| !std::sync::Arc::ptr_eq(old, key))
                        && self.family_copy_index.is_some()
                    {
                        // Credential rotation within the same launch epoch
                        // must not make earlier family evidence look omitted.
                        crate::family::fence_missing_rows(self);
                    }
                    self.inventory_access = Some(key.clone());
                    crate::family::refresh_trusted_copies(self);
                }
            }
            Event::CartStatus(status) => {
                if self.phase == Phase::LoggedIn && self.steam_id != 0 && self.online() {
                    self.cart_status = status.clone();
                }
            }
            Event::Voice(event) => {
                use model::voice::VoiceEvent;
                if self.phase != Phase::LoggedIn || self.steam_id == 0 || self.account == "demo" {
                    return;
                }
                match event {
                    VoiceEvent::State(state) if self.online() && self.voice_session_scope.is_some() => {
                        if self.voice.call.as_ref().map(|c| c.target) != state.call.as_ref().map(|c| c.target) || state.call.is_none() {
                            self.voice_call_scope = None;
                        }
                        if state.call.is_some() || !state.incoming.is_empty() {
                            self.voice_ended = None;
                        }
                        self.voice = state.clone();
                        if self.voice.call.as_ref().is_none_or(|c| c.muted || c.phase != model::voice::CallPhase::InCall)
                            || self.voice_settings.readback.duplex.is_some_and(|d| Some(d.scope.call) != self.voice_call_scope)
                        {
                            self.voice_settings.readback.duplex = None;
                        }
                        let session = self.voice_session_scope.unwrap();
                        self.voice.incoming_tickets.retain(|ticket|
                            ticket.identifies(session) && self.friends.get(&ticket.peer) == Some(&Relationship::Friend));
                        self.voice_problem = None;
                    }
                    VoiceEvent::State(_) => {}
                    VoiceEvent::Settings(settings) if self.online() && self.voice_session_scope.is_some() => {
                        let prior = self.voice_settings.readback.duplex;
                        let prior_persistence = self.voice_settings.readback.persistence;
                        self.voice_settings = settings.clone();
                        let rb = &mut self.voice_settings.readback;
                        // Preserve independently the latest current actor's
                        // storage feedback. Never overwrite legacy preference,
                        // permission or device projections with this receipt.
                        if let Some(session) = self.voice_session_scope {
                            let incoming = if rb.session == Some(session) { rb.persistence } else { Default::default() };
                            rb.persistence = incoming.merge_current(prior_persistence, session);
                        }
                        // Only the independent duplex projection gets this
                        // stream floor; older Settings fields retain their
                        // existing behavior. None at a stream is a tombstone.
                        if rb.session != self.voice_session_scope {
                            rb.duplex = None;
                            rb.duplex_stream = self.voice_duplex_floor;
                        } else if rb.duplex_stream < self.voice_duplex_floor {
                            rb.duplex = prior;
                            rb.duplex_stream = self.voice_duplex_floor;
                        } else if rb.duplex_stream == self.voice_duplex_floor {
                            if let Some(incoming) = rb.duplex {
                                rb.duplex = prior.filter(|p| p.scope == incoming.scope)
                                    .map(|p| if p.sampled_at >= incoming.sampled_at { p } else { incoming });
                            }
                        } else {
                            self.voice_duplex_floor = rb.duplex_stream;
                        }
                        if rb.duplex.is_some_and(|d| d.scope.stream == 0 || d.scope.stream != rb.duplex_stream
                            || Some(d.scope.call) != self.voice_call_scope
                            || rb.capture != Some((d.scope.call, d.scope.capture))
                            || self.voice.call.as_ref().is_none_or(|c| c.muted || c.phase != model::voice::CallPhase::InCall))
                        {
                            rb.duplex = None;
                        }
                        self.voice_problem = None;
                    }
                    VoiceEvent::Settings(_) => {}
                    VoiceEvent::Devices { inputs, outputs } => self.voice_devices = Some((inputs.clone(), outputs.clone())),
                    // Feedback is separate from generic download/launch errors.
                    VoiceEvent::Ended(reason) if self.online() && self.voice_session_scope.is_some() => {
                        self.voice_call_scope = None;
                        self.voice_settings.readback.duplex = None;
                        self.voice_ended = Some(reason.clone());
                    }
                    VoiceEvent::Ended(_) => {}
                }
            }
            Event::VoiceRejected(reason) => {
                if self.phase == Phase::LoggedIn && self.steam_id != 0 && self.account != "demo" {
                    self.voice_problem = Some(reason.clone());
                }
            }
            Event::VoiceSessionScope(scope) => {
                let next = (*scope).filter(|s| self.phase == Phase::LoggedIn && self.online()
                    && self.account != "demo" && self.steam_id != 0 && s.account == self.steam_id && s.epoch != 0);
                // Invalid foreign/stale scope cannot replace a valid scope.
                if scope.is_some() && next.is_none() { return; }
                if self.voice_session_scope != next {
                    self.retire_voice();
                }
                self.voice_session_scope = next;
            }
            Event::VoiceScope(scope) => {
                let next = (*scope).filter(|s| {
                    self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
                        && self.steam_id != 0 && s.session.account == self.steam_id
                        && self.voice_session_scope == Some(s.session) && s.generation != 0
                        && self.voice.call.as_ref().is_some_and(|c| c.target == s.target)
                });
                if scope.is_none() || next.is_some() {
                    self.voice_call_scope = next;
                    if self.voice_settings.readback.duplex.is_some_and(|d| Some(d.scope.call) != next) {
                        self.voice_settings.readback.duplex = None;
                    }
                }
            }
            Event::Unhandled { .. } => {}
            Event::LaunchMode { app_id, mode } => {
                self.launch_modes.insert(*app_id, mode.clone());
            }
            Event::Hub(crate::hub::Response::ScopedHomeActivity { ticket, result }) => {
                if self.phase==Phase::LoggedIn && self.online() && self.account!="demo"
                    && self.steam_id!=0 && ticket.owner()==self.steam_id
                    && self.launch_epoch!=0 && ticket.login()==self.launch_epoch {
                    let mut result=result.clone();
                    if let Ok(feed)=&mut result {
                        // The authorized current relationship is authoritative
                        // even if the server snapshot still mentions a removed
                        // or blocked friend. Retain response order.
                        feed.posts.retain(|post|post.author!=0 && post.author!=self.steam_id
                            && self.friends.get(&post.author)==Some(&model::Relationship::Friend));
                    }
                    self.hub.apply(&crate::hub::Response::ScopedHomeActivity{ticket:ticket.clone(),result});
                }
            }
            // Only explicitly synthetic/demo constructors may populate the
            // compatibility feed, never unscoped live network events.
            Event::Hub(r @ crate::hub::Response::HomeActivity { .. }) if self.account=="demo" => self.hub.apply(r),
            Event::Hub(crate::hub::Response::HomeActivity { .. }) => {},
            Event::Hub(r) => self.hub.apply(r),
            Event::DetailFriendsGameplay { owner,app_id,result } => {
                if self.accepts_detail(*owner,*app_id) { self.friends_gameplay.insert(*app_id,Some(result.clone())); }
            }
            Event::DetailUserNews { read, result } => {
                let key = (read.app_id, read.language.clone());
                if self.accepts_detail(read.owner, read.app_id)
                    && self.detail_news_identity == Some((read.owner, read.epoch))
                    && read.matches(self.steam_id, self.launch_epoch, key.0, &key.1)
                    && self.detail_news_pending.get(&key) == Some(read)
                    && matches!(self.app_user_news.get(&key), Some(None))
                {
                    self.detail_news_pending.remove(&key);
                    if let Some(old) = self.detail_news_snapshots.remove(&key) { old.retire(); }
                    if result.is_ok() {
                        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
                        static NEXT: AtomicU64 = AtomicU64::new(1);
                        if let Ok(serial) = NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)) {
                            self.detail_news_snapshots.insert(key.clone(), DetailNewsSnapshot {
                                read: read.clone(), serial,
                                live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                            });
                        }
                    }
                    self.app_user_news.insert(key, Some(result.clone()));
                }
            }
            Event::ConnectionError { message, .. } => {
                *self = State {
                    last_error: Some(message.clone()),
                    playing_revision: self.playing_revision.wrapping_add(1),
                    ..Default::default()
                };
            }
            Event::Link(l) => {
                if self.online() && *l != crate::Link::Online {
                    self.retire_detail_social();
                    retire_presence(self.steam_id, self.personas.values_mut());
                    self.typing.clear();
                    self.group_member_search.clear();
                }
                self.link = *l;
                if *l==crate::Link::Online && self.phase==Phase::LoggedIn && self.account!="demo" {
                    self.hub.home_activity_online(self.steam_id,self.launch_epoch);
                }
                if *l == crate::Link::Offline {
                    self.retire_private_social();
                }
                if !self.online() {
                    self.retire_cloud_choice_views();
                    self.family = None;
                    self.family_running = None;
                    self.family_copy_index = None;
                    self.family_missing_row_fence = None;
                    self.family_action = None;
                    self.other_device_playing = None;
                    self.steam_collection_rules = None;
                    self.launch_scope = None;
                    self.launch_outcome = None;
                    self.launching = None;
                    self.retire_voice();
                    self.notification_access = None;
                    self.inventory_access = None;
                    self.inventory_reads.clear();
                    self.inventory_app_reads.clear();
                    self.retire_quotes();
                    self.my_reviews.clear();
                    self.wishlist_status = Default::default();
                    self.retire_cart();
                }
            }
            Event::OfflinePlaytime(list) => {
                self.offline_playtime = list.iter().map(|&(a, total, pending)| (a, (total, pending))).collect();
                self.offline_last_played.clear(); // Duration-only legacy snapshot.
            }
            Event::OfflinePlayHistory { owner, rows } => {
                if self.phase == Phase::LoggedIn && *owner != 0 && *owner == self.steam_id && self.account != "demo" {
                    self.offline_playtime = rows.iter().map(|&(a, total, pending, _)| (a, (total, pending))).collect();
                    self.offline_last_played = rows.iter().filter_map(|&(a, _, _, last)| Some((a, last?))).collect();
                }
            }
            Event::CloudPending(list) => {
                self.cloud_pending_owned.clear();
                self.cloud_pending = list.iter().copied().collect();
            }
            Event::CloudPendingPaired(_) => {} // applied by the shared reducer above
            Event::CloudPendingOwned { owner, apps } => {
                if self.online() && self.phase == Phase::LoggedIn && *owner != 0 && *owner == self.steam_id && self.account != "demo" {
                    self.cloud_pending_owned = apps.iter().copied().filter(|a| *a != 0 && self.cloud_pending.contains(a)).collect();
                }
            }
            Event::CloudSkipped { .. } => {}
            Event::InputConfigInspected { .. }
            | Event::ControllerLayouts { .. }
            | Event::ControllerLayoutDownloaded { .. }
            | Event::ControllerLayoutRoute { .. }
            | Event::ControllerLayoutApplied { .. } => {}
            // The browser consumes these against its own request/visit identity.
            Event::GameServerList { .. } | Event::LanServerList { .. } | Event::BrowserServerPart { .. } => {}
            Event::RecentPlayersStarted { ticket } => self.start_recent_players_read(*ticket),
            Event::RecentPlayers { ticket, result } => self.finish_recent_players_read(*ticket, result),
            Event::CoplayRecorded { steam_id, app_id, time } => {
                self.session_coplay.retain(|(id, _, _)| *id != *steam_id);
                self.session_coplay.insert(0, (*steam_id, *app_id, *time));
                self.session_coplay.truncate(200);
            }
        }
    }

    fn cloud_stamp_current(&self, s: &CloudReadoutStamp) -> bool {
        self.online() && self.phase == Phase::LoggedIn
            && self.steam_id != 0 && self.steam_id == s.owner
            && self.launch_epoch == s.epoch
    }

    /// Exact admission receipt in the current login, not a completion or progress signal.
    pub fn frozen_dlc_receipt(&self, owner: SteamId, login_epoch: u64, app: AppId, ticket: u64) -> Option<bool> {
        if owner == 0 || login_epoch == 0 || app == 0 || ticket == 0 || !self.online()
            || self.phase != Phase::LoggedIn || self.steam_id != owner || self.launch_epoch != login_epoch { return None; }
        self.dlc_plan_receipts.get(&(app,ticket)).copied()
    }

    /// Pending paired begin for the current browser visit. Unlike the finished
    /// stamp this cannot authorize a file list or display a successful read.
    pub fn cloud_pending_readout_stamp(&self, app: AppId) -> Option<CloudReadoutStamp> {
        self.cloud_readouts.get(&app)
            .filter(|s| self.cloud_stamp_current(s) && !s.finished && self.cloud_syncing.contains(&app)).copied()
    }

    pub(crate) fn pending_cloud_read_matches(&self, owner: SteamId, epoch: u64, app: AppId, read: u64) -> bool {
        owner != 0 && epoch != 0 && app != 0 && read != 0
            && self.cloud_pending_readout_stamp(app).is_some_and(|s|
                s.owner == owner && s.epoch == epoch && s.app_id == app && s.quota_read == read)
    }

    /// Exact current display readout. No cache or a disconnected generation is not zero.
    pub fn cloud_readout_stamp(&self, app: AppId) -> Option<CloudReadoutStamp> {
        self.cloud_readouts.get(&app).filter(|s| self.cloud_stamp_current(s) && s.finished).copied()
    }

    /// The existing authenticated epoch latch is set by accepted LaunchEpoch,
    /// not by a cache/report or Link::Online. It retires on reauthentication
    /// and link loss; no quota value or independent quota read is required.
    fn cloud_presentation_epoch_current(&self) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.steam_id != 0
            && self.launch_epoch != 0
            && self.properties_quota_epoch == Some((self.steam_id, self.launch_epoch))
    }

    /// Match a launch-bound review to the actor-issued token and current turn,
    /// not just the app or the ongoing sync. This doesn't authorize a choice.
    pub fn current_cloud_launch_review_scope(&self, report: &model::CloudReport) -> Option<crate::LaunchScope> {
        use crate::LaunchOutcome::{Advanced, Begun, HeldCloudReview};
        if !self.cloud_presentation_epoch_current() || report.app_id == 0 {
            return None;
        }
        let (token, scope) = self.cloud_review_origins.get(&report.app_id)?;
        let scope = (*scope)?;
        (scope.app_id == report.app_id
            && scope.phase == crate::LaunchPhase::Cloud
            && self.launch_scope == Some(scope)
            && self.matches_launch_receipt(&scope)
            && matches!(self.launch_outcome, Some(Begun | Advanced | HeldCloudReview))
            && std::sync::Arc::ptr_eq(token, report.review.as_ref()?))
            .then_some(scope)
    }

    fn cloud_success_turn_unretired(&self, stamp: &CloudReadoutStamp) -> bool {
        self.cloud_remote_overlap_turns.get(&stamp.app_id).copied() != Some(stamp.turn)
    }

    /// Readout-only eligibility; the consumer still needs a real successful
    /// result. No path, choice or I/O authority derives from this projection.
    pub fn cloud_success_display_current(&self, stamp: &CloudReadoutStamp) -> bool {
        self.cloud_presentation_epoch_current() && stamp.turn != 0
            && self.cloud_readout_stamp(stamp.app_id).as_ref() == Some(stamp)
            && self.cloud_success_turn_unretired(stamp)
    }

    fn cloud_presentation_for_stamp(
        &self, app: AppId, stamp: &CloudReadoutStamp,
    ) -> Option<CurrentCloudPresentation> {
        use crate::cloud::CloudIssue;
        use CurrentCloudPresentation::*;

        if app == 0 || stamp.app_id != app || stamp.turn == 0 || !self.cloud_stamp_current(stamp) {
            return None;
        }
        // A fresh begin replaces the previous outcome for this app, even if
        // an unrelated consumer still has an older cached report.
        if !stamp.finished {
            return self.cloud_syncing.contains(&app).then_some(Syncing);
        }
        if self.cloud_syncing.contains(&app) {
            return None; // inconsistent, not a paired terminal observation
        }
        let report = self.cloud.get(&app).filter(|report| report.app_id == app)?;
        // Cancellation/retired authority is not an actionable conflict.
        // Other currently observed issues are failures, even if a subset
        // of files synced or a conflict was also present in that report.
        match stamp.issue {
            Some(CloudIssue::Cancelled | CloudIssue::PermissionChanged | CloudIssue::SessionChanged) => return None,
            Some(_) => return Some(Failed),
            None => {}
        }
        if !report.errors.is_empty() || report.review_changed {
            return Some(Failed);
        }
        if report.finished == 0 {
            return None;
        }
        if !report.conflicts.is_empty() {
            Some(Conflict)
        } else if report.up_to_date > 0 || report.downloaded > 0 || report.uploaded > 0 {
            self.cloud_success_turn_unretired(stamp).then_some(Synchronized)
        } else {
            None // a completed but empty/unknown read is not proof of sync
        }
    }

    /// Same-app current paired presentation, never a bare cached report.
    pub fn current_cloud_presentation(&self, app: AppId) -> Option<CurrentCloudPresentation> {
        if !self.cloud_presentation_epoch_current() {
            return None;
        }
        self.cloud_presentation_for_stamp(app, self.cloud_readouts.get(&app)?)
    }

    /// Header alerts use the same current paired evidence, without scanning
    /// the library, allocating, taking locks or touching disk. A Conflict is
    /// the highest-priority actionable outcome; Failed supersedes Syncing.
    /// Successful and unknown observations do not occupy the header.
    pub fn header_cloud_presentation(&self) -> Option<CurrentCloudPresentation> {
        use CurrentCloudPresentation::*;
        if !self.cloud_presentation_epoch_current() {
            return None;
        }
        let mut best = None;
        for (&app, stamp) in &self.cloud_readouts {
            match self.cloud_presentation_for_stamp(app, stamp) {
                Some(Conflict) => return Some(Conflict),
                Some(Failed) => best = Some(Failed),
                Some(Syncing) if best.is_none() => best = Some(Syncing),
                _ => {}
            }
        }
        best
    }

    /// The exact actor read for the requesting view, independent of account
    /// quota and launch state. A later start retires only that app's receipt.
    pub fn cloud_read_for_request(&self, source: &crate::CloudReportSource, request: u64) -> Option<u64> {
        let (issued, read, asked, _) = self.cloud_source_reads.get(&source.app_id())?;
        (issued == source && *asked == Some(request) && self.cloud_report_for(source, *read).is_some()).then_some(*read)
    }

    pub fn cloud_report_for(&self, source: &crate::CloudReportSource, read: u64) -> Option<&model::CloudReport> {
        let (issued, current, _, report) = self.cloud_source_reads.get(&source.app_id())?;
        (read != 0 && *current == read && issued == source
            && source.is_owner(self.steam_id, self.launch_epoch)
            && !self.cloud_syncing.contains(&source.app_id())
            && self.cloud_readout_stamp(source.app_id()).is_some_and(|stamp| stamp.quota_read == read))
            .then_some(report)
    }

    pub fn cloud_last_source_read(&self, source: &crate::CloudReportSource) -> Option<u64> {
        let (_, read, _, _) = self.cloud_source_reads.get(&source.app_id())?;
        self.cloud_report_for(source, *read).map(|_| *read)
    }

    pub fn cloud_unrequested_read_after(&self, source: &crate::CloudReportSource, after: u64) -> Option<u64> {
        let (_, read, request, _) = self.cloud_source_reads.get(&source.app_id())?;
        (request.is_none() && *read > after && self.cloud_report_for(source, *read).is_some()).then_some(*read)
    }

    fn held_cloud_check_current(&self, source: &crate::CloudReportSource,
        scope: crate::LaunchScope, review: &std::sync::Arc<()>) -> bool {
        let app = source.app_id();
        source.is_owner(self.steam_id, self.launch_epoch) && app == scope.app_id && scope.turn != 0
            && scope.phase == crate::LaunchPhase::Cloud
            && self.online() && self.phase == Phase::LoggedIn
            && self.launch_scope == Some(scope)
            && self.matches_applied_launch_outcome(&scope, &crate::LaunchOutcome::HeldCloudReview)
            && self.cloud.get(&app).is_some_and(|report|
                self.current_cloud_launch_review_scope(report) == Some(scope)
                && report.review.as_ref().is_some_and(|old| std::sync::Arc::ptr_eq(old, review))
                && self.cloud_source_for_manual_review(app, source.install_dir(), report)
                    .is_some_and(|(issued, _)| issued == *source))
    }

    /// Exact held read outcome for presentation only. No caller obtains a
    /// CloudReport, choice token or launch args from this lookup.
    pub fn held_cloud_check_outcome(&self, source: &crate::CloudReportSource, scope: crate::LaunchScope,
        review: &std::sync::Arc<()>, request: u64) -> Option<crate::HeldCloudCheckOutcome> {
        let (issued, holder, old, seq, outcome) = self.held_cloud_check.get(&source.app_id())?;
        (request != 0 && request == *seq && source == issued && scope == *holder
            && std::sync::Arc::ptr_eq(old, review) && self.held_cloud_check_current(source, scope, review))
            .then_some(*outcome)
    }

    pub fn cloud_check_rejected(&self, source: &crate::CloudReportSource, request: u64) -> bool {
        source.is_owner(self.steam_id, self.launch_epoch)
            && self.cloud_source_rejected.get(&source.app_id()).is_some_and(|(issued, seq, _)| issued == source && *seq == request)
    }

    pub fn cloud_check_busy(&self, source: &crate::CloudReportSource, request: u64) -> bool {
        source.is_owner(self.steam_id, self.launch_epoch)
            && self.cloud_source_rejected.get(&source.app_id()).is_some_and(|(issued, seq, busy)| issued == source && *seq == request && *busy)
    }

    pub fn cloud_source_for_manual_review(
        &self, app: AppId, dir: &std::path::Path, report: &model::CloudReport,
    ) -> Option<(crate::CloudReportSource, u64)> {
        let (source, read, _, _) = self.cloud_source_reads.get(&app)?;
        let issued = self.cloud_report_for(source, *read)?;
        (source.install_dir() == dir && report.app_id == app
            && issued.review.as_ref().zip(report.review.as_ref()).is_some_and(|(a, b)| std::sync::Arc::ptr_eq(a, b)))
            .then(|| (source.clone(), *read))
    }

    pub fn retire_properties_quota(&mut self) {
        if let Some(old) = self.properties_quota.take() {
            old.live.store(false, std::sync::atomic::Ordering::Release);
        }
    }

    fn properties_quota_allowed(&self, app: AppId) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.steam_id != 0 && self.launch_epoch != 0
            && self.account != "demo" && self.properties_quota_epoch == Some((self.steam_id, self.launch_epoch))
            && app != 0 && crate::cloud::ownership::supports_cloud(
                self.apps.as_ref().and_then(|apps| apps.get(&app)).and_then(|a| a.cloud.as_ref()))
    }

    pub fn properties_quota_status(&self, app: AppId, visit: (u64, u64))
        -> Option<crate::cloud::PropertiesQuotaStatus>
    {
        self.properties_quota_read_status(app, visit).map(crate::cloud::PropertiesQuotaReadStatus::legacy)
    }

    pub fn properties_quota_read_status(&self, app: AppId, visit: (u64, u64))
        -> Option<crate::cloud::PropertiesQuotaReadStatus>
    {
        let obs = self.properties_quota.as_ref()?;
        (self.properties_quota_allowed(app) && obs.visit == visit && obs.ticket.app == app
            && obs.ticket.current(self.steam_id, self.launch_epoch)).then_some(obs.status)
    }

    /// One initial request per view. Only a deliberate retry on an eligible
    /// current readout replaces the ticket; never retry denied or retired scope.
    pub fn begin_properties_quota(&mut self, app: AppId, visit: (u64, u64), retry: bool)
        -> Option<crate::cloud::PropertiesQuotaTicket>
    {
        use crate::cloud::PropertiesQuotaReadStatus::*;
        if !self.properties_quota_allowed(app) { self.retire_properties_quota(); return None; }
        let current = self.properties_quota_read_status(app, visit);
        let admissible = if retry { current.is_some_and(|status| status.can_retry()) } else { current.is_none() };
        if !admissible { return None; }
        self.retire_properties_quota();
        let live = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let ticket = crate::cloud::PropertiesQuotaTicket { owner: self.steam_id, epoch: self.launch_epoch,
            app, lease: std::sync::Arc::downgrade(&live) };
        self.properties_quota = Some(PropertiesQuotaObservation { ticket: ticket.clone(), live, visit, status: Pending });
        Some(ticket)
    }

    /// The queue did not accept this attempt; never manufacture capacity.
    pub fn properties_quota_send_failed(&mut self, ticket: &crate::cloud::PropertiesQuotaTicket) {
        self.finish_properties_quota_readout(ticket, crate::cloud::PropertiesQuotaOutcome::TransportUnavailable);
    }

    fn finish_properties_quota(&mut self, ticket: &crate::cloud::PropertiesQuotaTicket,
        result: Option<crate::cloud::PropertiesQuota>)
    {
        self.finish_properties_quota_readout(ticket, crate::cloud::PropertiesQuotaOutcome::from_legacy(result));
    }

    fn finish_properties_quota_readout(&mut self, ticket: &crate::cloud::PropertiesQuotaTicket,
        outcome: crate::cloud::PropertiesQuotaOutcome)
    {
        use crate::cloud::PropertiesQuotaReadStatus::*;
        if !self.properties_quota_allowed(ticket.app) || !ticket.current(self.steam_id, self.launch_epoch) { return; }
        if let Some(obs) = &mut self.properties_quota && obs.ticket.same(ticket) && obs.status == Pending {
            obs.status = Finished(outcome);
        }
    }

    pub fn cloud_capacity(&self, app: AppId) -> crate::cloud::CloudCapacity {
        let cfg = self.apps.as_ref().and_then(|a| a.get(&app)).and_then(|a| a.cloud.as_ref());
        let report = (self.cloud_readout_stamp(app).is_some() && !self.cloud_syncing.contains(&app)
            && crate::cloud::ownership::supports_cloud(cfg))
            .then(|| self.cloud.get(&app)).flatten();
        let quota = self.cloud_readout_stamp(app)
            .filter(|stamp| stamp.quota_finished && stamp.quota_read != 0)
            .and_then(|stamp| stamp.quota_limit);
        crate::cloud::CloudCapacity::from_fresh_report_with_quota(cfg, report, quota)
    }

    /// The existing actor handles Check as read-only. No keep-local/remote
    /// selection, no upload/download, no launch continuation and no fallback Sync.
    pub fn cloud_recheck_command(&self, app: AppId, install_dir: std::path::PathBuf) -> Option<crate::Command> {
        if app == 0 || self.steam_id == 0 || self.phase != Phase::LoggedIn || (!self.online() && self.account != "demo")
            || self.cloud_syncing.contains(&app) || install_dir.as_os_str().is_empty() { return None; }
        if let Some((_, Some(scope))) = self.cloud_review_origins.get(&app) {
            // A held launch is not a manual AppID check, even in desktop mode.
            let report = self.cloud.get(&app)?;
            let (source, _) = self.cloud_source_for_manual_review(app, &install_dir, report)?;
            if self.launch_scope != Some(*scope)
                || !self.matches_applied_launch_outcome(scope, &crate::LaunchOutcome::HeldCloudReview)
                || !source.still_current() { return None; }
            return crate::held_cloud_copy_command(source, *scope, report).map(|(cmd, _)| cmd);
        }
        Some(crate::Command::CloudSync { app_id: app, install_dir, mode: crate::cloud::Mode::Check,
            keep_local: Vec::new(), keep_cloud: Vec::new(), then_launch: None })
    }

    // A raw population event never restores a retired decision witness.
    fn apply_friend_request_roster(&mut self, event: &Event) {
        match event {
            Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
                | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. } => {
                    self.retire_library_friend_presence();
                    self.friend_request_epoch = None;
                    self.friend_request_roster = None;
                    self.friend_request_roster_revision = 0;
                }
            Event::Link(link) if *link != crate::Link::Online => {
                self.retire_library_friend_presence();
                self.friend_request_epoch = None;
                self.friend_request_roster = None;
                self.friend_request_roster_revision = 0;
            }
            Event::LaunchEpoch { owner, epoch } if self.phase == Phase::LoggedIn
                && *owner != 0 && *owner == self.steam_id && self.account != "demo"
                && *epoch > self.launch_epoch && *epoch > self.friend_request_epoch_floor => {
                    self.retire_library_friend_presence();
                    self.friend_request_epoch_floor = *epoch;
                    self.friend_request_epoch = Some((*owner, *epoch));
                    self.friend_request_roster = None;
                    self.friend_request_roster_revision = 0;
                }
            Event::Friends(_) => self.friend_request_roster = None,
            Event::FriendRequestRoster(roster) if self.online() && self.phase == Phase::LoggedIn
                && self.account != "demo" && self.friend_request_epoch == Some((roster.scope.owner, roster.scope.login))
                && self.steam_id == roster.scope.owner && self.launch_epoch == roster.scope.login
                && roster.revision > self.friend_request_roster_revision => {
                    self.friend_request_roster_revision = roster.revision;
                    self.friend_request_roster = Some(roster.clone());
                }
            _ => {}
        }
    }

    pub fn friend_request_login_current(&self, witness: crate::FriendRequestWitness) -> bool {
        self.phase == Phase::LoggedIn && self.online() && self.account != "demo"
            && self.friend_request_epoch == Some((self.steam_id, self.launch_epoch))
            && witness.matches_login(self.steam_id, self.launch_epoch)
    }

    /// Only current provider-attested rows can authorize a new decision.
    pub fn friend_request_witness(&self, target: SteamId) -> Option<crate::FriendRequestWitness> {
        let witness = self.friend_request_roster.as_ref()?.witness(target)?;
        (self.friend_request_login_current(witness)
            && witness.matches_relation(self.friends.get(&target).copied())).then_some(witness)
    }

    pub fn friend_request_roster_ready(&self) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.account != "demo"
            && self.friend_request_epoch == Some((self.steam_id, self.launch_epoch))
            && self.friend_request_roster.is_some()
    }

    // Current authenticated catalogue readout, separate from the display list.
    fn apply_current_catalog_license(&mut self, event: &Event) {
        match event {
            Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. } => {
                self.catalog_license_epoch = 0;
                self.catalog_license_retired_turn = 0;
                self.current_catalog_license = None;
            }
            Event::LaunchEpoch { owner, epoch } if self.phase == Phase::LoggedIn
                && *owner != 0 && self.steam_id == *owner && *epoch > self.launch_epoch =>
            {
                self.catalog_license_epoch = *epoch;
                self.catalog_license_retired_turn = 0;
                self.current_catalog_license = None;
            }
            Event::Link(link) if *link != crate::Link::Online => {
                self.catalog_license_epoch = 0;
                self.catalog_license_retired_turn = 0;
                self.current_catalog_license = None;
            }
            Event::CurrentCatalogLicense(publication) if self.online()
                && crate::family::viewer(self) == Some(publication.owner)
                && publication.epoch != 0 && publication.epoch == self.launch_epoch
                && publication.epoch == self.catalog_license_epoch && publication.turn != 0 =>
            {
                match (&self.current_catalog_license, &publication.apps) {
                    (previous, None) if previous.as_ref().is_none_or(|p| p.turn < publication.turn) => {
                        self.catalog_license_retired_turn = 0;
                        self.current_catalog_license = Some(publication.clone());
                    }
                    (Some(previous), None) if previous.turn == publication.turn => {
                        // Same-turn None is a revocation, not a new request.
                        // A later worker completion for this turn cannot grant.
                        self.catalog_license_retired_turn = publication.turn;
                        self.current_catalog_license = Some(publication.clone());
                    }
                    (Some(previous), Some(apps)) if previous.turn == publication.turn
                        && previous.apps.is_none() && self.catalog_license_retired_turn != publication.turn
                        && !apps.contains(&0) =>
                    {
                        self.current_catalog_license = Some(publication.clone());
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A pre-auth attempt is not an authenticated connection. Its accepted
    /// floor identifies the current transport, including the native unscoped
    /// zero path once a fresh owner epoch has been accepted.
    pub fn store_preferences_connection(&self) -> Option<u64> {
        (self.online() && self.phase == Phase::LoggedIn && self.steam_id != 0
            && !self.account.is_empty() && self.account != "demo"
            && self.connection_attempt.is_none() && self.launch_epoch != 0
            && self.catalog_license_epoch == self.launch_epoch)
            .then_some(self.connection_attempt_floor)
    }

    fn apply_store_preferences_hint(&mut self, event: &Event) {
        match event {
            Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. } =>
                self.store_preferences_revision = 0,
            Event::LaunchEpoch { owner, epoch } if *owner == self.steam_id && *epoch > self.launch_epoch =>
                self.store_preferences_revision = 0,
            Event::Link(link) if *link != crate::Link::Online => self.store_preferences_revision = 0,
            Event::StoreAccountPreferencesChanged { owner, launch_epoch, revision }
                if self.store_preferences_connection().is_some()
                    && *owner == self.steam_id && *launch_epoch == self.launch_epoch
                    && *revision > self.store_preferences_revision =>
                self.store_preferences_revision = *revision,
            _ => {}
        }
    }

    fn apply_store_os_coverage(&mut self,event:&Event) {
        use crate::StoreOsCoverage as Coverage;
        match event {
            Event::Connecting | Event::LoggedIn{..} | Event::LoggedOut{..}
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError{..} =>
                self.store_os_coverage=None,
            Event::LaunchEpoch{owner,epoch} if *owner==self.steam_id && *epoch>self.launch_epoch =>
                self.store_os_coverage=None,
            Event::Link(link) if *link!=crate::Link::Online=>self.store_os_coverage=None,
            Event::CurrentCatalogLicense(_) => {
                if self.store_os_coverage.is_some_and(|old|!self.store_os_scope_current(old)){
                    self.store_os_coverage=None;
                }
            }
            Event::StoreOsCoverage(p) if self.store_os_scope_current(*p) => {
                if !matches!(p.status,Coverage::Loading|Coverage::Incomplete|Coverage::Complete){return;}
                if self.store_os_coverage.is_some_and(|old|old.turn==p.turn && old.epoch==p.epoch
                    && (old.generation!=p.generation || (old.status==Coverage::Complete && p.status!=Coverage::Complete))){
                    return;
                }
                if p.resume.is_some_and(|offer|Some(offer)==self.store_os_resume_retired){return;}
                let mut current=*p;
                current.resume=current.resume.filter(|offer|p.status==Coverage::Incomplete
                    && offer.matches_scope(p.owner,p.epoch,p.generation,p.turn)
                    && offer.valid_at(std::time::Instant::now()));
                self.store_os_coverage=Some(current);
            }
            _=>{}
        }
    }
    fn store_os_scope_current(&self,p:crate::StoreOsCoveragePublication)->bool{
        self.online() && self.phase==Phase::LoggedIn && self.account!="demo"
            && self.steam_id!=0 && p.owner==self.steam_id && p.epoch!=0
            && p.epoch==self.launch_epoch && p.epoch==self.catalog_license_epoch
            && p.turn!=0 && p.turn!=self.catalog_license_retired_turn
            && self.current_catalog_license.as_ref().is_some_and(|c|c.owner==p.owner && c.epoch==p.epoch && c.turn==p.turn)
    }
    fn store_os_catalog_scope_current(&self, witness: &StoreOsCatalogWitness) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.account != "demo"
            && witness.owner != 0 && witness.owner == self.steam_id
            && witness.epoch != 0 && witness.epoch == self.launch_epoch
            && witness.epoch == self.catalog_license_epoch && witness.turn != 0
            && witness.turn != self.catalog_license_retired_turn
            && self.current_catalog_license.as_ref().is_some_and(|c|
                c.owner == witness.owner && c.epoch == witness.epoch && c.turn == witness.turn)
            && self.store_os_coverage.is_none_or(|p|
                (p.owner, p.epoch, p.generation, p.turn) ==
                    (witness.owner, witness.epoch, witness.generation, witness.turn))
    }

    fn bump_store_os_catalog_revision(&mut self) {
        self.store_os_catalog_revision = self.store_os_catalog_revision.wrapping_add(1).max(1);
    }

    fn retire_store_os_catalog_projection(&mut self) {
        let changed = self.store_os_catalog_witness.take().is_some() || self.store_os_catalog_projected;
        self.store_os_catalog_projected = false;
        if changed { self.bump_store_os_catalog_revision(); }
    }

    fn reject_store_os_catalog_turn(&mut self) {
        // Hold the retired exact scope, so a late duplicate initial or update
        // for this turn cannot revive it. A new admitted catalogue starts over.
        if let Some(witness) = &mut self.store_os_catalog_witness { witness.rows = None; }
        self.store_os_catalog_projected = false;
        self.bump_store_os_catalog_revision();
    }

    fn apply_catalog_preview_withdrawal(&mut self, ids: &HashSet<AppId>) {
        let removed = remove_withdrawn_catalog_preview(&mut self.apps, ids);
        // Invalidate the actual Library cache as well as an existing scoped
        // rating projection. A duplicate cannot advance the preview again.
        if self.store_os_catalog_projected
            || self.store_os_catalog_witness.as_ref().is_some_and(|w| w.rows.is_some())
        {
            self.reject_store_os_catalog_turn();
        } else if removed {
            self.bump_store_os_catalog_revision();
        }
        if removed && self.properties_quota.as_ref()
            .is_some_and(|obs| !self.properties_quota_allowed(obs.ticket.app))
        {
            self.retire_properties_quota();
        }
    }

    fn apply_store_os_catalog_witness(&mut self, event: &Event) {
        match event {
            Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. } =>
                self.retire_store_os_catalog_projection(),
            Event::LaunchEpoch { owner, epoch } if *owner == self.steam_id && *epoch > self.launch_epoch =>
                self.retire_store_os_catalog_projection(),
            Event::Link(link) if *link != crate::Link::Online => self.retire_store_os_catalog_projection(),
            Event::CurrentCatalogLicense(_) => {
                if self.store_os_catalog_witness.as_ref().is_some_and(|w| !self.store_os_catalog_scope_current(w)) {
                    self.retire_store_os_catalog_projection();
                }
            }
            Event::StoreOsCoverage(_) => {
                if self.store_os_catalog_witness.as_ref().is_some_and(|w| !self.store_os_catalog_scope_current(w)) {
                    self.reject_store_os_catalog_turn();
                }
            }
            Event::Apps(apps) => {
                let Some(old) = self.store_os_catalog_witness.as_ref().and_then(|w| w.rows.as_ref()) else { return; };
                let next = store_os_catalog_rows(apps);
                if !next.as_ref().is_some_and(|rows| StoreOsCatalogWitness::same_members(old, rows)) {
                    // Removal, replacement, unknown or ambiguous rows retire this
                    // turn. Ordinary Apps can never create/regrant a witness.
                    self.reject_store_os_catalog_turn();
                } else if next.as_ref() != Some(old.as_ref()) && self.store_os_catalog_projected {
                    // A real scoped backfill can confirm the new ratings after
                    // Apps; an unrelated or late Apps publication cannot.
                    self.store_os_catalog_projected = false;
                    self.bump_store_os_catalog_revision();
                }
            }
            Event::StoreOsCatalogWitness(incoming) if self.store_os_catalog_scope_current(incoming) => {
                if let Some(ids) = incoming.preview_withdrawn.as_deref() {
                    if !self.store_os_coverage.is_some_and(|p| p.status == crate::StoreOsCoverage::Complete) {
                        self.apply_catalog_preview_withdrawal(ids);
                    }
                    return;
                }
                if let Some(old) = self.store_os_catalog_witness.as_ref() {
                    if !old.same_scope(incoming) || old.rows.is_none() { return; }
                    if incoming.initial {
                        if old.rows != incoming.rows { self.reject_store_os_catalog_turn(); }
                        return;
                    }
                    if !old.valid_backfill(incoming) || !incoming.matches_catalog(self.apps.as_ref()) {
                        self.reject_store_os_catalog_turn();
                        return;
                    }
                    // Duplicates cannot restore presentation after lost evidence.
                    if old.rows == incoming.rows { return; }
                } else if !incoming.initial {
                    return; // a backfill alone is never an accepted catalogue
                }
                let mut accepted = incoming.clone();
                self.store_os_catalog_projected = accepted.matches_catalog(self.apps.as_ref());
                if !self.store_os_catalog_projected { accepted.rows = None; }
                self.store_os_catalog_witness = Some(accepted);
                self.bump_store_os_catalog_revision();
            }
            _ => {}
        }
    }

    /// Cheap stamp for the Library model cache, independent of raw Apps revision.
    pub fn store_os_display_catalog_revision(&self) -> u64 { self.store_os_catalog_revision }

    /// Only a complete, actually projected catalogue with the exact rating
    /// coverage owner/epoch/generation/turn can certify even a zero display count.
    /// Never used by personal-license or StoreBrowse action gates.
    pub fn store_os_display_catalog_current(&self) -> bool {
        self.store_os_catalog_projected && self.store_os_coverage.is_some_and(|p|
            p.status == crate::StoreOsCoverage::Complete && self.store_os_scope_current(p))
            && self.store_os_catalog_witness.as_ref().is_some_and(|w|
                self.store_os_catalog_scope_current(w) && w.matches_catalog(self.apps.as_ref()))
    }

    /// Exact row evidence for the visible SteamOS count only, including kind and
    /// StoreOS verdict. Deck categories and raw cached rows are not substitutes.
    pub fn has_current_store_os_catalog_row(&self, id: AppId, app: &OwnedApp) -> bool {
        id != 0 && app.app_id == id && self.store_os_catalog_projected
            && self.store_os_coverage.is_some_and(|p|
                p.status == crate::StoreOsCoverage::Complete && self.store_os_scope_current(p))
            && self.store_os_catalog_witness.as_ref().is_some_and(|w|
                self.store_os_catalog_scope_current(w)
                && w.rows.as_ref().and_then(|rows| rows.get(&id)).is_some_and(|(kind, rating)|
                    *kind == app.kind && *rating == app.steamos_compat))
            && self.apps.as_ref().and_then(|apps| apps.get(&id)).is_some_and(|current|
                current.app_id == id && current.kind == app.kind && current.steamos_compat == app.steamos_compat)
    }

    /// Truthful coverage, independent of the number/length of visible Apps.
    /// Stale cached rows may remain visible; they cannot certify an empty tab.
    pub fn store_os_coverage(&self)->crate::StoreOsCoverage{
        use crate::StoreOsCoverage as Coverage;
        if !self.online(){return Coverage::Stale;}
        if let Some(p)=self.store_os_coverage.filter(|p|self.store_os_scope_current(*p)){return p.status;}
        if let Some(c)=self.current_catalog_license.as_ref().filter(|c|c.owner==self.steam_id && c.epoch==self.launch_epoch){
            if c.turn==self.catalog_license_retired_turn{Coverage::Stale}else{Coverage::Loading}
        }else{Coverage::Unknown}
    }

    /// Only a fresh actor-issued offer belonging to this exact current
    /// incomplete scope is visible. Local consumption cannot create success.
    pub fn store_os_resume_offer(&self)->Option<crate::StoreOsResumeOffer>{
        let p=self.store_os_coverage.filter(|p|self.store_os_scope_current(*p)
            &&p.status==crate::StoreOsCoverage::Incomplete
            &&self.current_catalog_license.as_ref().is_some_and(|license|license.apps.is_some()))?;
        p.resume.filter(|offer|Some(*offer)!=self.store_os_resume_retired
            &&offer.matches_scope(p.owner,p.epoch,p.generation,p.turn)
            &&offer.valid_at(std::time::Instant::now()))
    }
    pub fn consume_store_os_resume_offer(&mut self,offer:crate::StoreOsResumeOffer)->bool{
        if self.store_os_resume_offer()!=Some(offer){return false;}
        self.store_os_resume_retired=Some(offer);
        if let Some(p)=self.store_os_coverage.as_mut(){p.resume=None;}
        true
    }

    /// Membership for this exact owner, authenticated epoch, and accepted
    /// catalogue turn. Never consult the offline cache or held queue as proof.
    pub fn has_current_catalog_license(&self, app: AppId) -> bool {
        app != 0 && self.online() && self.catalog_license_epoch != 0
            && self.catalog_license_epoch == self.launch_epoch
            && self.current_catalog_license.as_ref().is_some_and(|p|
                crate::family::viewer(self) == Some(p.owner) && p.epoch == self.launch_epoch
                && self.catalog_license_retired_turn != p.turn
                && p.apps.as_ref().is_some_and(|apps| apps.contains(&app)))
            && self.apps.as_ref().and_then(|apps| apps.get(&app)).is_some_and(|row| row.app_id == app)
    }

    pub(crate) fn private_app_selection(&self, app: AppId) -> Option<crate::profile_edit::private_apps::PrivateAppSelection> {
        let p = self.current_catalog_license.as_ref()?;
        if !self.online() || self.catalog_license_epoch == 0
            || self.catalog_license_epoch != self.launch_epoch || p.epoch != self.launch_epoch
            || p.turn == 0 || self.catalog_license_retired_turn == p.turn
            || crate::family::viewer(self) != Some(p.owner) { return None; }
        let catalog = self.apps.as_ref()?;
        crate::profile_edit::private_apps::PrivateAppSelection::from_catalog(
            p.owner, p.epoch, p.turn, app, p.apps.as_deref()?, |id| catalog.get(&id),
        )
    }

    /// A detached readback is not current merely because its numeric app ID
    /// matches. Recheck the live personal owner, login and exact DLC selection.
    pub fn private_app_readback_current(&self, readback: &crate::PrivateAppReadback) -> bool {
        self.private_app_selection(readback.app_id()).is_some_and(|selection| readback.matches_selection(&selection))
    }

    /// Confirmed received category table for this authenticated transport,
    /// intersected with current accepted friends. None means unknown; callers
    /// must keep the ordinary friend list visible, not substitute empty.
    pub fn friend_groups_snapshot(&self)->Option<&crate::FriendGroupsSnapshot> {
        self.friend_groups.current(self.steam_id,self.launch_epoch,
            self.online() && self.phase==Phase::LoggedIn && self.account!="demo")
            .filter(|snapshot|snapshot.classified_members().iter().all(|id|
                self.friends.get(id)==Some(&Relationship::Friend)))
    }

    /// Support reads require a fresh actor binding, not merely Online after
    /// losing the old login transport. Already displayed offline cache is separate.
    pub fn support_read_scope(&self) -> Option<(SteamId, u64)> {
        (self.phase == Phase::LoggedIn && self.account != "demo" && self.online())
            .then_some(self.support_read_identity)
            .flatten()
            .filter(|&(owner, epoch)| (owner, epoch) == (self.steam_id, self.launch_epoch))
    }

    fn current_support_read(&self, read: &crate::support::ReadRequest) -> bool {
        self.support_read_scope().is_some_and(|(owner, epoch)| read.current(owner, epoch))
    }

    fn finish_support_read(&mut self, read: &crate::support::ReadRequest, result: &crate::support::ReadResult) {
        use crate::support::{ReadResult, ReadTarget};
        if !self.current_support_read(read) || !self.support_reads.finish(read, result) { return; }
        match (read.target(), result) {
            (ReadTarget::List, ReadResult::List(rows)) => self.support_tickets = Some(rows.clone()),
            (ReadTarget::Ticket(id), ReadResult::Ticket(messages)) => {
                self.support_messages.insert(id.clone(), messages.clone());
            }
            _ => unreachable!("the read slot only accepts the matching result kind"),
        }
    }

    /// A view clears its pending affordance only after the exact terminal has
    /// been admitted by State. The event name or matching ticket ID is not enough.
    pub fn support_read_finished(&self, read: &crate::support::ReadRequest) -> bool {
        self.current_support_read(read) && self.support_reads.finished(read)
    }

    /// Connected to Steam (not offline mode, not reconnecting).
    pub fn online(&self) -> bool {
        self.link == crate::Link::Online
    }

    /// True while the admitted read has not returned; an older cache entry
    /// (including an empty one) is not the outcome of this request.
    pub fn inventory_refreshing(&self, steam_id: SteamId, app_id: AppId, context_id: u64) -> bool {
        self.inventory_reads.contains(&(steam_id, app_id, context_id))
    }

    pub fn inventory_apps_refreshing(&self, steam_id: SteamId) -> bool {
        self.inventory_app_reads.contains(&steam_id)
    }

    fn preparing_launch(&self, app_id: AppId) -> bool {
        self.cloud_syncing.contains(&app_id)
            || self.shader_compiling.contains_key(&app_id)
            || self.install_script.contains_key(&app_id)
    }

    fn retire_wallet(&mut self) {
        self.wallet = None;
        self.wallet_pending = 0;
        self.retire_quotes();
    }

    fn retire_quotes(&mut self) {
        self.quote_currency = None;
        self.fee_rules = Default::default();
        self.market_prices.clear();
    }

    /// Never let the price formatter substitute USD for an unknown currency.
    pub fn market_currency(&self) -> Option<i32> {
        if self.phase != Phase::LoggedIn || self.steam_id == 0 || !self.online() {
            return None;
        }
        self.quote_currency.filter(|c| crate::market::known_currency(*c) && self.wallet.map(|w| w.1) == Some(*c))
    }

    /// Rates are evidence for this item's quote only. A different page or
    /// legacy default cannot fill in a missing rate for a listing.
    pub fn market_fee_rules(&self, app_id: AppId, hash_name: &str) -> Option<model::fees::Rules> {
        let currency = self.market_currency()?;
        let quote = self.market_prices.get(&(app_id, hash_name.to_owned()))?.as_ref().ok()?;
        if quote.currency != currency { return None; }
        quote.fee_rules
    }

    fn live_wishlist(&self) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.steam_id != 0 && self.account != "demo"
    }

    /// Only an untouched connection loads automatically. A retry always reads.
    pub fn wishlist_load(&self, retry: bool) -> Option<crate::Command> {
        use crate::WishlistStatus::*;
        if !self.live_wishlist() {
            return None;
        }
        match (&self.wishlist_status, retry) {
            (Initial(ticket), false) | (Failed(ticket) | Unconfirmed(ticket), true) => {
                Some(crate::Command::LoadWishlist { ticket: ticket.clone() })
            }
            _ => None,
        }
    }

    pub fn wishlist_ticket(&self) -> Option<std::sync::Arc<()>> {
        match &self.wishlist_status {
            crate::WishlistStatus::Ready(ticket) if self.live_wishlist() && self.wishlist.is_some() => Some(ticket.clone()),
            _ => None,
        }
    }

    fn signed_in_for_notifications(&self) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.steam_id != 0 && self.account != "demo" && self.notifications.is_some()
    }

    /// A cached inbox can still be displayed. Only its live connection can authorize actions.
    pub fn notification_live(&self) -> bool {
        self.signed_in_for_notifications() && self.notification_access.as_ref().is_some_and(|ticket| ticket.strong_count() != 0)
    }

    /// True when the current inbox already contains a notification with `id`.
    pub fn has_notification(&self, id: u64) -> bool {
        id != 0 && self.notifications.as_ref().is_some_and(|d| d.items.iter().any(|n| n.id == id))
    }

    fn retire_notification_reads(&mut self) {
        self.notification_access = None;
        self.notification_refresh = 0;
        self.notification_pending.clear();
        self.notification_failed.clear();
        self.notification_read_evidence = None;
        self.notification_read_cohort = None;
        self.notification_read_high_water = 0;
        self.notification_read_epoch = None;
    }

    pub fn notification_read_status(&self, id: Option<u64>) -> crate::NotificationReadStatus {
        use crate::NotificationReadStatus as R;
        if !self.notification_live() || self.launch_epoch == 0 || self.notification_refresh == 0
            || self.notification_read_epoch != Some((self.steam_id, self.launch_epoch)) {
            return R::Unknown;
        }
        let Some(evidence) = &self.notification_read_evidence else { return R::Unknown; };
        if let Some(id) = id {
            let Some(read) = evidence.read(id) else { return R::Unknown; };
            if read { return R::Read; }
            if self.notification_pending.iter().any(|r| r.covers(Some(id))) { return R::Pending; }
            if self.notification_failed.iter().any(|r| r.covers(Some(id))) { return R::Failed; }
            return R::Unread;
        }
        if !self.notification_pending.is_empty() { return R::Pending; }
        let Some(cohort) = &self.notification_read_cohort else { return R::Unknown; };
        if cohort.is_empty() {
            // A disappeared old cohort is not evidence it was marked read.
            if self.notification_failed.iter().any(|r| r.frozen_all && !evidence.confirms(&r.ids)) {
                return R::Failed;
            }
            return R::Read;
        }
        // A failure of an old cohort cannot mark a newly arrived ID failed.
        if self.notification_failed.iter().any(|r| evidence.any_unread(&r.ids)) { return R::Failed; }
        R::Unread
    }

    /// Explicit Mark all freezes a complete, currently attested cohort.
    pub fn notification_read(&self, id: Option<u64>) -> Option<crate::Command> {
        use crate::NotificationReadStatus as R;
        if !matches!(self.notification_read_status(id), R::Unread | R::Failed) { return None; }
        static NEXT_READ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        use std::sync::atomic::Ordering;
        let request = NEXT_READ.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1)).ok()? + 1;
        let ticket = self.notification_access.clone()?;
        let frozen_all = id.is_none();
        let ids = match id {
            Some(id) => vec![id],
            None => self.notification_read_cohort.clone()?,
        };
        if ids.is_empty() { return None; }
        let read = crate::NotificationReadRequest {
            owner: self.steam_id, login_epoch: self.launch_epoch, request,
            refresh: self.notification_refresh, frozen_all, ids: ids.clone(),
        };
        Some(crate::Command::MarkNotificationsRead { ticket, ids, read })
    }

    /// Legacy callers only construct the nonoptimistic command. The Client
    /// admission helper records pending after a successful engine enqueue.
    pub fn mark_notification_read(&mut self, id: Option<u64>) -> Option<crate::Command> {
        self.notification_read(id)
    }

    fn notification_request_current(&self, request: &crate::NotificationReadRequest) -> bool {
        self.signed_in_for_notifications() && request.identifies(self.steam_id, self.launch_epoch)
            && self.notification_read_epoch == Some((self.steam_id, self.launch_epoch))
            && request.refresh == self.notification_refresh
            && (!request.frozen_all || self.notification_read_cohort.as_ref() == Some(&request.ids))
            && self.notification_read_evidence.as_ref().is_some_and(|e|
                request.ids.iter().all(|id| e.read(*id) == Some(false)))
    }

    pub(crate) fn note_notification_queued(&mut self, request: crate::NotificationReadRequest) {
        if !self.notification_request_current(&request) || request.request <= self.notification_read_high_water
            || self.notification_pending.iter().any(|old| old.overlaps(&request)) { return; }
        self.notification_read_high_water = request.request;
        self.notification_pending.push(request);
    }

    pub(crate) fn note_notification_queue_failed(&mut self, request: crate::NotificationReadRequest) {
        if !self.notification_request_current(&request) || request.request <= self.notification_read_high_water
            || self.notification_pending.iter().any(|old| old.overlaps(&request)) { return; }
        self.notification_read_high_water = request.request;
        self.record_notification_failure(request);
    }

    fn record_notification_failure(&mut self, request: crate::NotificationReadRequest) {
        // Keep failures of other IDs, but never let the same cohort accumulate
        // duplicates. Bound retained history without mutating the badge.
        self.notification_failed.retain(|old|
            !old.ids.iter().all(|id| request.ids.contains(id)));
        if self.notification_failed.len() >= 128 { self.notification_failed.remove(0); }
        self.notification_failed.push(request);
    }

    pub(crate) fn note_notification_receipt(&mut self, request: crate::NotificationReadRequest, confirmed: bool) {
        if !self.online() || !request.identifies(self.steam_id, self.launch_epoch)
            || self.notification_read_epoch != Some((self.steam_id, self.launch_epoch)) { return; }
        // Exact pending receipt only: a duplicate/late response cannot
        // recreate a terminal request, fail new IDs or retire another one.
        let Some(i) = self.notification_pending.iter().position(|old| *old == request) else { return; };
        self.notification_pending.remove(i);
        if confirmed {
            // Confirmation came from actor's fresh exact raw-ID readback.
            // It does not mutate the current inbox or badge.
            self.notification_failed.retain(|old| !old.ids.iter().all(|id| request.ids.contains(id)));
        } else if !self.notification_read_evidence.as_ref().is_some_and(|e|
            self.notification_refresh > request.refresh && e.confirms(&request.ids)) {
            self.record_notification_failure(request);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn move_status(&self, app_id: AppId) -> Option<&crate::odin_storage::MoveSnapshot> {
        self.move_snapshots.get(&app_id).filter(|snapshot|
            snapshot.ticket.owner() == self.steam_id && snapshot.ticket.login_epoch() == self.launch_epoch)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn apply_move_snapshot(&mut self, snapshot: &crate::odin_storage::MoveSnapshot, accepted: bool, terminal: bool) {
        let ticket = &snapshot.ticket;
        if self.phase != Phase::LoggedIn || self.steam_id == 0 || self.launch_epoch == 0
            || ticket.owner() != self.steam_id || ticket.login_epoch() != self.launch_epoch || ticket.job() == 0 { return; }
        let app = ticket.app();
        if accepted {
            if self.move_snapshots.get(&app).is_some_and(|old| old.ticket.job() >= ticket.job()) { return; }
        } else if self.move_snapshots.get(&app).is_none_or(|old| old.ticket != *ticket)
            || !self.moving.contains_key(&app) { return; }
        if terminal { self.moving.remove(&app); }
        else { self.moving.insert(app, TransferProgress { done_bytes: snapshot.done_bytes, total_bytes: snapshot.total_bytes }); }
        self.move_snapshots.insert(app, snapshot.clone());
    }

    /// Freeze one explicit UI request from the current login and already
    /// scanned visible installation. Does not enumerate or hash any files.
    pub fn integrity_verify_request(&self, game: &model::InstalledGame, steam_root: std::path::PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: local::odin_storage::LibraryId,
    ) -> Option<crate::IntegrityVerifyRequest> {
        if self.phase != Phase::LoggedIn || self.account == "demo"
            || self.integrity_verify_epoch != Some((self.steam_id, self.launch_epoch)) { return None; }
        crate::IntegrityVerifyRequest::issue(self.steam_id, self.launch_epoch, game, steam_root,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume)
    }

    pub fn integrity_verify_for(&self, game: &model::InstalledGame,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: &local::odin_storage::LibraryId,
    ) -> Option<&crate::IntegrityVerifySnapshot> {
        self.integrity_verifies.get(&game.app_id).filter(|snapshot|
            self.integrity_verify_epoch == Some((self.steam_id, self.launch_epoch))
                && snapshot.ticket.matches_context(self.steam_id, self.launch_epoch)
                && snapshot.ticket.request().matches_game(game)
                && {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { snapshot.ticket.request().matches_volume(volume) }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    { true }
                })
    }

    pub fn integrity_verify_rejection(&self, request: &crate::IntegrityVerifyRequest) -> Option<&str> {
        if self.integrity_verify_epoch != Some((self.steam_id, self.launch_epoch))
            || !request.matches_context(self.steam_id, self.launch_epoch) { return None; }
        self.integrity_verify_rejections.get(&request.app_id())
            .filter(|(old, _)| old == request).map(|(_, reason)| reason.as_str())
    }

    fn apply_integrity_verify(&mut self, event: &crate::IntegrityVerifyEvent) {
        use crate::{IntegrityVerifyEvent as E, IntegrityVerifyPhase as P};
        if self.phase != Phase::LoggedIn || self.account == "demo"
            || self.integrity_verify_epoch != Some((self.steam_id, self.launch_epoch)) { return; }
        if let E::Rejected { request, reason } = event {
            let app = request.app_id();
            if app == 0 || request.attempt() == 0
                || !request.matches_context(self.steam_id, self.launch_epoch)
                || self.integrity_verifies.get(&app).is_some_and(|old|
                    old.ticket.request().attempt() >= request.attempt())
                || self.integrity_verify_rejections.get(&app).is_some_and(|(old, _)|
                    old.attempt() >= request.attempt()) { return; }
            self.integrity_verify_rejections.insert(app, (request.clone(), reason.clone()));
            return;
        }
        let (snapshot, accepted, terminal) = match event {
            E::Accepted(s) => (s, true, false),
            E::Progress(s) => (s, false, false),
            E::Terminal(s) => (s, false, true),
            E::Rejected { .. } => unreachable!(),
        };
        let ticket = &snapshot.ticket;
        let app = ticket.app_id();
        if app == 0 || !ticket.matches_context(self.steam_id, self.launch_epoch)
            || snapshot.progress.total_bytes.is_some_and(|n| n < snapshot.progress.done_bytes) { return; }
        if terminal {
            use crate::IntegrityVerifyOutcome as O;
            use local::odin_verify::{classify, Outcome};
            let complete = snapshot.progress.total_bytes == Some(snapshot.progress.done_bytes);
            if match &snapshot.phase {
                P::Terminal(O::Passed { report }) => !complete || classify(report) != Outcome::Passed,
                P::Terminal(O::NeedsReview { report }) => !complete || !matches!(classify(report), Outcome::NeedsReview(_)),
                _ => false,
            } { return; }
        }
        if accepted {
            if !matches!(snapshot.phase, P::Running)
                || self.integrity_verifies.get(&app).is_some_and(|old| old.phase.active()
                    || old.ticket.worker() >= ticket.worker()
                    || old.ticket.request().attempt() >= ticket.request().attempt()) { return; }
            self.integrity_verify_rejections.remove(&app);
        } else {
            let Some(old) = self.integrity_verifies.get(&app) else { return; };
            if old.ticket != *ticket || !old.phase.active()
                || terminal != !snapshot.phase.active()
                || (matches!(old.phase, P::CancelRequested)
                    && !matches!(snapshot.phase, P::CancelRequested | P::Terminal(crate::IntegrityVerifyOutcome::Cancelled)))
                || old.progress.done_bytes > snapshot.progress.done_bytes
                || old.progress.total_bytes.is_some_and(|total| snapshot.progress.total_bytes != Some(total))
            { return; }
        }
        self.integrity_verifies.insert(app, snapshot.clone());
    }

    // A disconnected view may still display this account's package and price.
    // Drop server row handles, recipients and any live mutation capability.
    fn retire_cart(&mut self) {
        self.cart_status = Default::default();
        if let Some(lines) = &mut self.cart {
            for line in lines {
                line.line_item_id = 0;
                line.gift_to = None;
            }
        }
    }

    fn live_cart(&self) -> bool {
        self.online() && self.phase == Phase::LoggedIn && self.steam_id != 0 && self.account != "demo"
    }

    pub fn cart_load(&self, manual: bool) -> Option<crate::Command> {
        use crate::CartStatus::*;
        if !self.live_cart() {
            return None;
        }
        let ticket = match &self.cart_status {
            Initial(key) => key,
            Ready(key) | Failed(key) | Unconfirmed(key) if manual => key,
            _ => return None,
        };
        Some(crate::Command::LoadCart { ticket: ticket.clone() })
    }

    pub fn cart_ticket(&self) -> Option<std::sync::Arc<()>> {
        match &self.cart_status {
            crate::CartStatus::Ready(key) if self.live_cart() && self.cart.is_some() => Some(key.clone()),
            _ => None,
        }
    }

    // A replacement login may arrive without a separate logout. Mark
    // unknown data as absent until the new account publishes its own.
    fn reset_account_catalog(&mut self) {
        self.country.clear();
        self.level = None;
        self.email = None;
        self.retire_wallet();
        self.my_listings = None;
        self.market_history = None;
        self.profile_edit = None;
        self.inventories.clear();
        self.inventory_apps.clear();
        self.my_reviews.clear();
        self.followed_apps.clear();
        self.ignored_apps.clear();
        self.wishlist = None;
        self.cart = None;
        self.retire_store_recs();
        self.points_balance = None;
        self.purchases = None;
        self.licenses = None;
        self.license_count = 0;
        self.apps = None;
        self.achievements.clear();
        self.achievement_list.clear();
        self.achievement_refresh_failed.clear();
        self.player_games.clear();
        self.account_security = None;
        self.support_tickets = None;
        self.support_messages.clear();
    }

    pub fn me(&self) -> Option<&Persona> {
        self.personas.get(&self.steam_id)
    }

    pub fn persona(&self, id: SteamId) -> Persona {
        self.personas.get(&id).cloned().unwrap_or_else(|| Persona { steam_id: id, ..Default::default() })
    }

    /// Accepted friends with their persona (if known yet).
    pub fn friend_list(&self) -> Vec<Persona> {
        let mut out: Vec<Persona> = self
            .friends
            .iter()
            .filter(|(_, r)| **r == Relationship::Friend)
            .map(|(id, _)| self.persona(*id))
            .collect();
        out.sort_by(|a, b| model::cmp_ignore_case(&a.name, &b.name));
        out
    }

    /// Accepted friends in display order, including IDs whose persona has not arrived.
    pub fn friend_refs(&self) -> Vec<(SteamId, Option<&Persona>)> {
        let mut friends: Vec<_> = self.friends.iter()
            .filter(|(_, relationship)| **relationship == Relationship::Friend)
            .map(|(&id, _)| (id, self.personas.get(&id)))
            .collect();
        friends.sort_by(|(_, a), (_, b)| {
            model::cmp_ignore_case(a.map_or("", |p| p.name.as_str()), b.map_or("", |p| p.name.as_str()))
        });
        friends
    }

    pub fn friend_count(&self) -> usize {
        self.friends.values().filter(|r| **r == Relationship::Friend).count()
    }

    pub fn online_friend_count(&self) -> usize {
        self.friends
            .iter()
            .filter(|(id, relationship)| {
                **relationship == Relationship::Friend
                    && self.personas.get(*id).is_some_and(|p| !matches!(p.state, PersonaState::Offline | PersonaState::Invisible))
            })
            .count()
    }

    fn bump_library_friend_presence(&mut self) {
        self.library_friend_presence_revision = self.library_friend_presence_revision.wrapping_add(1);
    }

    fn move_library_friend(&mut self, peer: SteamId, old: Option<AppId>, new: Option<AppId>) {
        if old == new { return; }
        if let Some(app) = old {
            if let Some(peers) = self.library_friend_apps.get_mut(&app) {
                peers.remove(&peer);
                if peers.is_empty() { self.library_friend_apps.remove(&app); }
            }
        }
        if let Some(app) = new { self.library_friend_apps.entry(app).or_default().insert(peer); }
    }

    fn forget_library_friend(&mut self, peer: SteamId) -> bool {
        let Some(old) = self.library_friend_presence.remove(&peer) else { return false; };
        self.move_library_friend(peer, old.projected_game().flatten(), None);
        true
    }

    fn retire_library_friend_presence(&mut self) {
        if !self.library_friend_presence.is_empty() {
            self.library_friend_presence.clear();
            self.library_friend_apps.clear();
            self.bump_library_friend_presence();
        }
    }

    fn observe_library_friend_presence(&mut self, owner: SteamId, epoch: u64,
        deltas: &[LibraryFriendPresenceDelta]) {
        if !self.online() || self.phase != Phase::LoggedIn || self.account == "demo"
            || owner == 0 || owner != self.steam_id || epoch == 0 || epoch != self.launch_epoch
            || self.friend_request_epoch != Some((owner, epoch)) {
            return;
        }
        let mut changed = false;
        for delta in deltas {
            if delta.peer == 0 || delta.peer == owner
                || (self.friend_request_roster_revision != 0
                    && self.friends.get(&delta.peer) != Some(&Relationship::Friend)) {
                continue;
            }
            let observation = self.library_friend_presence.entry(delta.peer).or_default();
            let before = *observation;
            if let Some(status) = delta.status {
                observation.status = status;
                // Hidden/offline is negative evidence, never a cached game.
                // A subsequent visible packet must carry a fresh game fact.
                if status.is_none() || before.status.is_some_and(|old|
                    matches!(old, PersonaState::Offline | PersonaState::Invisible)) {
                    observation.game = None;
                }
            }
            if observation.status.is_some_and(|status|
                matches!(status, PersonaState::Offline | PersonaState::Invisible)) {
                observation.game = Some(None);
            } else {
                match delta.game {
                    LibraryFriendGameDelta::Unchanged => {}
                    LibraryFriendGameDelta::Unknown => observation.game = None,
                    LibraryFriendGameDelta::Known(app) =>
                        observation.game = Some(app.filter(|id| *id != 0)),
                }
            }
            let old = before.projected_game();
            let new = observation.projected_game();
            if old != new {
                self.move_library_friend(delta.peer, old.flatten(), new.flatten());
                changed = true;
            }
        }
        if changed { self.bump_library_friend_presence(); }
    }

    /// Cache identity changes even if a new CM-only field leaves the legacy
    /// merged Persona row byte-identical.
    pub fn library_friend_playing_stamp(&self) -> (u64, bool) {
        (self.library_friend_presence_revision, self.friend_request_roster_ready())
    }

    fn library_friend_fact(&self, peer: SteamId) -> LibraryFriendFact<'_> {
        use LibraryFriendFact::*;
        if peer == 0 || peer == self.steam_id || self.friends.get(&peer) != Some(&Relationship::Friend) {
            return Unknown;
        }
        let Some(observation) = self.library_friend_presence.get(&peer) else { return Unknown; };
        match observation.projected_game() {
            None => Unknown,
            Some(None) => NotPlaying,
            Some(Some(app)) => {
                // The state/app is from the scoped actor receipt, not this
                // shared display metadata. A raw hide retires old proof on
                // receipt; only a later actual CM observation can restore it.
                self.personas.get(&peer).filter(|p| p.steam_id == peer && !p.name.trim().is_empty())
                    .map_or(Unknown, |p| Playing(app, p))
            }
        }
    }

    /// One per-library-view aggregation, not a scan per app. Before the
    /// current full relationship roster is confirmed, even zero is unknown.
    pub fn library_friend_playing_counts(&self) -> Option<LibraryFriendPlayingCounts> {
        if !self.friend_request_roster_ready() { return None; }
        let mut out = LibraryFriendPlayingCounts { by_app: HashMap::new(), complete: true };
        for (&peer, relation) in &self.friends {
            if *relation != Relationship::Friend || peer == 0 || peer == self.steam_id { continue; }
            match self.library_friend_fact(peer) {
                LibraryFriendFact::Playing(app, _) => {
                    let n = out.by_app.entry(app).or_default();
                    *n = n.saturating_add(1);
                }
                LibraryFriendFact::Unknown => out.complete = false,
                LibraryFriendFact::NotPlaying => {}
            }
        }
        Some(out)
    }

    /// Same actor-attested public playing facts as the Library sort.
    pub fn friends_playing(&self, app_id: AppId) -> Vec<&Persona> {
        if app_id == 0 || !self.friend_request_roster_ready() { return Vec::new(); }
        let Some(peers) = self.library_friend_apps.get(&app_id) else { return Vec::new(); };
        // Validate membership, display metadata and typed CM proof at read time.
        let mut out: Vec<_> = peers.iter().filter_map(|&peer| match self.library_friend_fact(peer) {
            LibraryFriendFact::Playing(app, p) if app == app_id => Some(p),
            _ => None,
        }).collect();
        out.sort_by(|a, b| model::cmp_ignore_case(&a.name, &b.name).then_with(|| a.steam_id.cmp(&b.steam_id)));
        out
    }

    pub fn pending_requests(&self) -> usize {
        self.friends.values().filter(|r| **r == Relationship::RequestRecipient).count()
    }

    /// The top-bar bell opens Notifications, not direct messages or group chats.
    pub fn notification_badge(&self) -> usize {
        self.notifications.as_ref().map_or(0, |n| n.unread as usize)
    }

    pub fn total_unread(&self) -> usize {
        self.unread.values().sum::<usize>() + self.chat_groups.values().map(ChatGroup::unread_count).sum::<usize>()
    }

    pub fn group_display_name(&self, g: &ChatGroup) -> String {
        g.display_name(|id| self.personas.get(&id).map(|p| p.display_name()), self.steam_id)
    }

    /// Joined group chats, unread first, then saved groups, then most recently active.
    pub fn group_list(&self) -> Vec<&ChatGroup> {
        let mut out: Vec<&ChatGroup> = self.chat_groups.values().collect();
        out.sort_by_cached_key(|g| {
            let latest = g.rooms.iter().map(|r| r.time_last_message).max().unwrap_or(0);
            (g.unread_count() == 0, !g.is_saved(), std::cmp::Reverse(latest), self.group_display_name(g).to_lowercase())
        });
        out
    }

    /// Clear unread state for a channel and return the timestamp to ack on Steam.
    pub fn mark_group_read(&mut self, group_id: GroupChatId, chat_id: ChatRoomId) -> Option<u32> {
        let msg_ts = self.group_messages.get(&(group_id, chat_id)).and_then(|v| v.last()).map(|m| m.time as u32).unwrap_or(0);
        let ch = self.chat_groups.get_mut(&group_id)?.channel_mut(chat_id)?;
        let ts = ch.time_last_message.max(msg_ts);
        let had_unread = ch.unread > 0 || (ts > ch.time_last_ack && ts > 0);
        ch.unread = 0;
        if ts > ch.time_last_ack {
            ch.time_last_ack = ts;
        }
        (had_unread && ts > 0).then_some(ts)
    }

    /// True if the friend sent a typing notice in the last 8 seconds.
    pub fn is_typing(&self, id: SteamId) -> bool {
        self.is_typing_at(id, std::time::Instant::now())
    }

    fn is_typing_at(&self, id: SteamId, at: std::time::Instant) -> bool {
        self.typing.get(&id).and_then(|t| at.checked_duration_since(*t))
            .is_some_and(|age| age < std::time::Duration::from_secs(8))
    }

    pub fn app_name(&self, id: AppId) -> Option<&str> {
        self.apps.as_ref().and_then(|a| a.get(&id)).map(|a| a.name.as_str()).or_else(|| self.app_names.get(&id).map(|s| s.as_str()))
    }
}


#[cfg(test)]
mod m46v_session_causal_regression {
    use super::*;

    fn live() -> State {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 8 });
        state.apply(&Event::Link(crate::Link::Online));
        state
    }

    #[test]
    fn ambiguous_same_turn_retires_display_without_removing_preview_or_personal_license() {
        let mut state = live();
        let apps = [42, 43].map(|app_id| OwnedApp {
            app_id, kind: "game".into(), steamos_compat: 2, ..Default::default()
        });
        state.apply(&Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
            owner: 7, epoch: 8, turn: 10, apps: None,
        }));
        state.apply(&Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
            owner: 7, epoch: 8, turn: 10, apps: Some(std::sync::Arc::new([42].into_iter().collect())),
        }));
        state.apply(&Event::Apps(apps.to_vec()));
        let initial = Event::StoreOsCatalogWitness(StoreOsCatalogWitness::from_rows(7, 8, 0, 10, true, &apps));
        state.apply(&initial);
        state.apply(&Event::StoreOsCoverage(crate::StoreOsCoveragePublication {
            owner: 7, epoch: 8, generation: 0, turn: 10, status: crate::StoreOsCoverage::Complete, resume: None,
        }));
        let invalidate = |owner, epoch, generation, turn| Event::StoreOsCatalogWitness(
            StoreOsCatalogWitness::display_invalidated(owner, epoch, generation, turn)
        );
        assert!(state.store_os_display_catalog_current());
        for stale in [invalidate(6, 8, 0, 10), invalidate(7, 7, 0, 10),
            invalidate(7, 8, 1, 10), invalidate(7, 8, 0, 9)] {
            state.apply(&stale);
            assert!(state.store_os_display_catalog_current());
        }
        state.apply(&invalidate(7, 8, 0, 10));
        assert!(!state.store_os_display_catalog_current());
        assert_eq!(state.apps.as_ref().unwrap().keys().copied().collect::<Vec<_>>(), [42, 43]);
        assert!(state.has_current_catalog_license(42));
        assert!(!state.has_current_catalog_license(43));
        state.apply(&initial);
        assert!(!state.store_os_display_catalog_current(), "late duplicate must not re-grant display proof");
    }

    #[test]
    fn withdrawal_is_not_an_empty_catalogue_or_a_foreign_turn() {
        let mut state = live();
        let withdrawal = |owner, epoch, generation, turn, id| Event::StoreOsCatalogWitness(
            StoreOsCatalogWitness::withdrawn(owner, epoch, generation, turn, HashSet::from([id]))
        );
        state.apply(&Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
            owner: 7, epoch: 8, turn: 10, apps: None,
        }));
        state.apply(&Event::StoreOsCoverage(crate::StoreOsCoveragePublication {
            owner: 7, epoch: 8, generation: 0, turn: 10,
            status: crate::StoreOsCoverage::Loading, resume: None,
        }));
        state.apply(&withdrawal(7, 8, 0, 10, 42));
        assert!(state.apps.is_none(), "a loss-only receipt must not initialize a library");
        state.apply(&Event::Apps([42, 43].into_iter().map(|app_id| OwnedApp {
            app_id, ..Default::default()
        }).collect()));
        for event in [withdrawal(6, 8, 0, 10, 42), withdrawal(7, 7, 0, 10, 42),
            withdrawal(7, 8, 1, 10, 42), withdrawal(7, 8, 0, 9, 42)]
        {
            state.apply(&event);
            assert_eq!(state.apps.as_ref().unwrap().len(), 2);
        }
        let rev = state.store_os_display_catalog_revision();
        state.apply(&withdrawal(7, 8, 0, 10, 42));
        assert_eq!(state.apps.as_ref().unwrap().keys().copied().collect::<Vec<_>>(), [43]);
        assert_ne!(state.store_os_display_catalog_revision(), rev);
        state.apply(&withdrawal(7, 8, 0, 10, 43));
        assert!(state.apps.as_ref().unwrap().is_empty());
        assert!(!state.store_os_display_catalog_current());
        assert_eq!(state.store_os_coverage(), crate::StoreOsCoverage::Loading);
        state.apply(&Event::Apps(vec![])); // separate completed authority receipt
        state.apply(&Event::StoreOsCatalogWitness(
            StoreOsCatalogWitness::from_rows(7, 8, 0, 10, true, &[])));
        state.apply(&Event::StoreOsCoverage(crate::StoreOsCoveragePublication {
            owner: 7, epoch: 8, generation: 0, turn: 10,
            status: crate::StoreOsCoverage::Complete, resume: None,
        }));
        assert!(state.store_os_display_catalog_current());
    }

    #[test]
    fn exact_typing_lease_expires_and_a_new_notice_rearms() {
        use std::time::Duration;
        let mut state = live();
        state.apply(&Event::Typing { from: 9 });
        let notice = state.typing[&9];
        assert!(!state.is_typing_at(10, notice));
        assert!(state.is_typing_at(9, notice + Duration::from_millis(7999)));
        assert!(!state.is_typing_at(9, notice + Duration::from_secs(8)));
        assert!(!state.is_typing_at(9, notice + Duration::from_secs(9)));
        state.apply(&Event::Typing { from: 9 });
        assert!(state.is_typing_at(9, state.typing[&9]));
        state.apply(&Event::Link(crate::Link::Offline));
        assert!(!state.is_typing_at(9, notice));
    }
}

/// Negative evidence only: None stays None and removing the last preview
/// row supplies no completion/empty-catalogue receipt.
fn remove_withdrawn_catalog_preview(
    apps: &mut Option<BTreeMap<AppId, OwnedApp>>, ids: &HashSet<AppId>,
) -> bool {
    let Some(apps) = apps.as_mut() else { return false; };
    let before = apps.len();
    for id in ids { apps.remove(id); }
    apps.len() != before
}

pub(crate) fn visible_rich_presence_app(p: &Persona) -> Option<AppId> {
    if matches!(p.state, PersonaState::Offline | PersonaState::Invisible) { None }
    else { p.game_app_id.filter(|&id| id != 0) }
}

/// Invalidate remote presence while keeping names and conversation history.
pub(crate) fn retire_presence<'a>(owner: SteamId, people: impl Iterator<Item = &'a mut Persona>) {
    for p in people.filter(|p| p.steam_id != owner) {
        p.state = model::PersonaState::Offline;
        p.broadcasting = false;
        hide_game(p);
    }
}

/// Steam sends delta packets. A missing state is not a logoff.
pub(crate) fn clear_explicit_hidden_game(p: &mut Persona, advertised: Option<u32>) {
    if matches!(advertised.map(PersonaState::from_u32),
        Some(PersonaState::Offline | PersonaState::Invisible)) {
        hide_game(p);
        p.broadcasting = false;
    }
}

/// Drop everything that says what a persona is playing.
fn hide_game(p: &mut Persona) {
    p.game_app_id = None;
    p.game_name = None;
    p.rich_status = None;
    p.server = None;
    p.lobby = None;
    p.connect = None;
}

fn merge_room_history(chat: &mut Vec<GroupMessage>, messages: &[GroupMessage], owner: SteamId, prepend: bool) {
    // A recent reply is a bounded page, not a complete room snapshot. Match
    // each incoming row at most once, then keep all non-overlapping cache rows.
    let mut page = Vec::<GroupMessage>::with_capacity(messages.len());
    for message in messages {
        if let Some(same) = page.iter_mut().find(|m| message.ordinal != 0 && (m.time, m.ordinal) == (message.time, message.ordinal)) {
            same.deleted |= message.deleted;
        } else {
            page.push(message.clone());
        }
    }
    let mut matched = vec![false; page.len()];
    let mut unmatched = Vec::with_capacity(chat.len());
    // Reserve canonical server identities before considering ordinal-less
    // local echoes; a fuzzy match cannot steal a later row's exact match.
    for existing in chat.drain(..) {
        let exact = page.iter().enumerate().position(|(i, m)|
            !matched[i] && m.ordinal != 0 && (m.time, m.ordinal) == (existing.time, existing.ordinal));
        if let Some(i) = exact {
            matched[i] = true;
            reconcile_room_history_row(&mut page[i], existing, prepend);
        } else {
            unmatched.push(existing);
        }
    }
    for existing in unmatched {
        let echo = page.iter().enumerate()
            .filter(|(i, m)| !matched[*i] && (existing.ordinal == 0 || m.ordinal == 0)
                && same_group_msg(m, &existing, owner))
            .min_by_key(|(_, m)| existing.time.abs_diff(m.time))
            .map(|(i, _)| i);
        if let Some(i) = echo {
            matched[i] = true;
            reconcile_room_history_row(&mut page[i], existing, prepend);
        } else {
            chat.push(existing);
        }
    }
    chat.append(&mut page);
    chat.sort_by_key(|m| (m.time, m.ordinal));
}

fn reconcile_room_history_row(received: &mut GroupMessage, mut existing: GroupMessage, prepend: bool) {
    // Keep a confirmed server ordinal and a deletion already seen locally.
    // A historical prepend does not roll back live metadata.
    let deleted = received.deleted || existing.deleted;
    if (prepend && (existing.ordinal != 0 || received.ordinal == 0))
        || (existing.ordinal != 0 && received.ordinal == 0)
    {
        existing.deleted = deleted;
        *received = existing;
    } else {
        received.deleted = deleted;
    }
}

fn same_group_msg(a: &GroupMessage, b: &GroupMessage, me: SteamId) -> bool {
    if a.ordinal != 0 && b.ordinal != 0 {
        return a.time == b.time && a.ordinal == b.ordinal;
    }
    // Our send response and its notification may disagree on a missing ordinal.
    // A peer repeating the same text a second later is a separate message.
    let same_echo = me != 0 && a.from == me && a.time.abs_diff(b.time) < 5;
    (same_echo || (a.time == b.time && a.ordinal == b.ordinal))
        && a.from == b.from && a.text == b.text && a.invite == b.invite
        && a.group_invite == b.group_invite && a.media == b.media && a.server_msg == b.server_msg
}

fn advance_group_ack(ch: &mut model::ChatRoomChannel, timestamp: u32) {
    if timestamp > ch.time_last_ack {
        ch.time_last_ack = timestamp;
        // The local count has no per-message read markers. A partial ack cannot clear it.
        if timestamp >= ch.time_last_message {
            ch.unread = 0;
        }
    }
}

fn merge_room_activity(ch: &mut model::ChatRoomChannel, old: &model::ChatRoomChannel) {
    if ch.time_last_message < old.time_last_message {
        ch.time_last_message = old.time_last_message;
        ch.accountid_last_message = old.accountid_last_message;
        ch.last_message.clone_from(&old.last_message);
    }
    let ack = ch.time_last_ack;
    ch.time_last_ack = old.time_last_ack;
    ch.unread = old.unread;
    advance_group_ack(ch, ack);
}

fn group_membership_changed(incoming: &ChatGroup, cached: &ChatGroup) -> bool {
    // A zero join time means an unstamped partial update, not a new turn.
    incoming.time_joined != 0 && incoming.time_joined != cached.time_joined
}

fn merge_group(dst: &mut ChatGroup, prev: &ChatGroup, summary_only: bool) {
    // A confirmed new membership starts with its own rows and permissions.
    // Even an empty authoritative row may not borrow an old member view.
    if group_membership_changed(dst, prev) {
        return;
    }
    if dst.name.is_empty() && summary_only {
        dst.name = prev.name.clone();
    }
    if dst.tagline.is_empty() && !prev.tagline.is_empty() && summary_only {
        dst.tagline = prev.tagline.clone();
    }
    if dst.avatar_url.is_none() {
        dst.avatar_url = prev.avatar_url.clone();
    }
    if dst.owner_id == 0 {
        dst.owner_id = prev.owner_id;
    }
    if dst.clan_id == 0 {
        dst.clan_id = prev.clan_id;
    }
    if dst.app_id == 0 {
        dst.app_id = prev.app_id;
    }
    if dst.default_chat_id == 0 {
        dst.default_chat_id = prev.default_chat_id;
    }
    if dst.top_members.is_empty() {
        dst.top_members = prev.top_members.clone();
    }
    if dst.members.is_empty() {
        dst.members = prev.members.clone();
    }
    if dst.roles.is_empty() {
        dst.roles = prev.roles.clone();
    }
    if dst.role_actions.is_empty() {
        dst.role_actions = prev.role_actions.clone();
    }
    if dst.default_role_id == 0 {
        dst.default_role_id = prev.default_role_id;
    }
    if dst.my_rank == 0 {
        dst.my_rank = prev.my_rank;
    }
    if dst.my_role_ids.is_empty() {
        dst.my_role_ids = prev.my_role_ids.clone();
    }
    if dst.time_joined == 0 {
        dst.time_joined = prev.time_joined;
    }
    if dst.time_last_group_ack == 0 {
        dst.time_last_group_ack = prev.time_last_group_ack;
    }
    if !summary_only && prev.unread_muted {
        dst.unread_muted = prev.unread_muted;
    }
    if !summary_only && dst.desktop_notification_level == 0 {
        dst.desktop_notification_level = prev.desktop_notification_level;
    }
    if dst.active_member_count == 0 {
        dst.active_member_count = prev.active_member_count;
    }
    dst.full_loaded |= prev.full_loaded;
    dst.virtualized_members |= prev.virtualized_members;
    if dst.rooms.is_empty() {
        dst.rooms = prev.rooms.clone();
    } else {
        for ch in &mut dst.rooms {
            if let Some(old) = prev.rooms.iter().find(|r| r.id == ch.id) {
                if (ch.name.trim().is_empty() || ch.name == "General") && !old.name.trim().is_empty() {
                    ch.name = old.name.clone();
                }
                merge_room_activity(ch, old);
                if ch.time_first_unread == 0 {
                    ch.time_first_unread = old.time_first_unread;
                }
                if ch.time_last_mention == 0 {
                    ch.time_last_mention = old.time_last_mention;
                }
                if !summary_only {
                    ch.unread_muted = old.unread_muted;
                }
            }
        }
    }
}

type DirectServerRows = BTreeMap<((u32,u32), SteamId), ChatMessage>;

// Project confirmed server ordinals and concurrent, unnumbered live messages
// separately. Never infer a server cursor from UI order, a local echo or text.
fn merge_direct_page(chat: &mut Vec<ChatMessage>, server: &mut DirectServerRows,
    rows: &[((u32,u32), ChatMessage)], before: Option<(u32,u32)>, more:bool, owner:SteamId) {
    // Remove exactly one copy of each previous authoritative row from the UI;
    // the rest are live arrivals (including local sends awaiting an echo).
    let mut old: BTreeMap<(u64, SteamId),Vec<&ChatMessage>> = BTreeMap::new();
    for m in server.values() {old.entry((m.time,m.from)).or_default().push(m);}
    let mut live = Vec::new();
    for m in std::mem::take(chat) {
        if let Some(list)=old.get_mut(&(m.time,m.from)) && let Some(i)=list.iter().position(|r| same_direct_payload(r,&m)) {
            list.swap_remove(i);
        } else {live.push(m);}
    }
    drop(old);
    let lo = rows.iter().map(|(key,_)| *key).min();
    // The returned interval is authoritative; a row no longer present here
    // must not reappear from the previous projection. Unread flags are not touched.
    server.retain(|(key,_),_| !(before.is_none_or(|upper| *key < upper)
        && (!more || lo.is_some_and(|lower| *key >= lower))));
    for (key,m) in rows {server.insert((*key,m.from),m.clone());}
    let mut echoes:BTreeMap<(u64,SteamId),Vec<&ChatMessage>>=BTreeMap::new();
    for m in server.values() {
        chat.push(m.clone());
        echoes.entry((m.time,m.from)).or_default().push(m);
    }
    for m in live {
        if let Some(list)=echoes.get_mut(&(m.time,m.from)) && let Some(i)=list.iter().position(|r| same_direct_payload(r,&m)) {
            list.swap_remove(i);
            continue;
        }
        if m.from==owner {
            // A local send can precede its server timestamp. Reconcile a
            // unique bounded candidate; never guess between repeated sends.
            let mut matched=None;
            let mut count=0;
            for t in m.time.saturating_sub(4)..=m.time.saturating_add(4) {
                if let Some(list)=echoes.get(&(t,m.from)) {
                    for (i,r) in list.iter().enumerate().filter(|(_,r)|same_direct_payload(r,&m)) {
                        let _=r;matched=Some((t,i));count+=1;
                    }
                }
            }
            if let Some((t,i))=matched.filter(|_|count==1)
                && let Some(list)=echoes.get_mut(&(t,m.from)) {list.swap_remove(i);continue}
        }
        chat.push(m);
    }
    chat.sort_by_key(|m|m.time); // stable: same-second server ordinal order survives
}

/// Each caller enforces its own time window before comparing the payload.
pub(crate) fn same_direct_payload(a: &ChatMessage, b: &ChatMessage) -> bool {
    a.from == b.from && a.friend == b.friend && a.text == b.text
        && a.invite == b.invite && a.group_invite == b.group_invite && a.media == b.media
}

#[cfg(test)]
#[test]
fn w127_typed_cancel_retires_only_its_transfer_and_failure_stays_failed() {
    use crate::DownloadFinishError::{Cancelled, Failed};
    use model::{DownloadPhase, DownloadStatus};
    let mut state = State::default();
    let tick = |app_id, phase| Event::Download(DownloadStatus { app_id, phase, ..Default::default() });
    state.apply(&tick(1, DownloadPhase::Downloading));
    state.apply(&tick(2, DownloadPhase::Verifying));
    state.apply(&Event::DownloadFinished { app_id: 1, notice: None, result: Err(Cancelled) });
    assert!(!state.downloads.contains_key(&1));
    state.apply(&Event::DownloadFinished { app_id: 2, notice: None, result: Err(Cancelled) });
    assert!(state.downloads[&2].verifying());
    state.apply(&tick(1, DownloadPhase::Downloading));
    state.apply(&Event::DownloadFinished { app_id: 1, notice: None, result: Err(Failed("cancelled".into())) });
    assert_eq!(state.downloads[&1].phase, DownloadPhase::Failed);
    assert_eq!(state.downloads[&1].error.as_deref(), Some("cancelled"));
}

#[cfg(test)]
#[test]
fn w24_native_launcher_exit_marker_is_not_a_state_transition() {
    let mut s = State::default();
    s.phase = Phase::LoggedIn;
    s.steam_id = 8;
    s.launch_epoch = 3;
    s.playing = Some(42);
    s.playing_revision = 7;
    s.game_lobby = Some(9);
    s.game_connect = Some("fixture".into());
    s.last_error = Some("fixture error".into());
    let download_revision = s.download_consent_generation;
    for marker in [
        Event::NativeLauncherExit { owner: 8, epoch: 3, app_id: 42, reason: crate::NativeLauncherReason::Code(137) },
        Event::NativeLauncherExit { owner: 8, epoch: 3, app_id: 42, reason: crate::NativeLauncherReason::Signal(15) },
        Event::RequestedGameExit { owner: 8, app_id: 42 },
        Event::RequestedGameExit { owner: 9, app_id: 42 },
    ] {
        s.apply(&marker);
        assert_eq!(s.phase, Phase::LoggedIn);
        assert_eq!(s.steam_id, 8);
        assert_eq!(s.launch_epoch, 3);
        assert_eq!(s.playing, Some(42));
        assert_eq!(s.playing_revision, 7);
        assert_eq!(s.game_lobby, Some(9));
        assert_eq!(s.game_connect.as_deref(), Some("fixture"));
        assert_eq!(s.last_error.as_deref(), Some("fixture error"));
        assert_eq!(s.download_consent_generation, download_revision);
    }
    s.apply(&Event::GameStopped { app_id: 42 });
    assert_eq!(s.playing, None);
    assert_eq!(s.playing_revision, 8);
    assert!(s.game_lobby.is_none() && s.game_connect.is_none());
}

#[cfg(test)]
mod direct_arrival_tests {
    use super::*;

    fn message(from: u64, time: u64, text: &str) -> ChatMessage {
        ChatMessage { friend: 12, from, time, text: text.into(), invite: None, group_invite: None, media: vec![] }
    }

    #[test]
    fn repeated_delivery_does_not_reopen_a_read_chat() {
        let mut s = State::default();
        s.steam_id = 11;
        let incoming = Event::Message(message(12, 10, "甲"));
        s.apply(&incoming);
        s.apply(&incoming);
        assert_eq!(s.unread.get(&12), Some(&1));
        s.unread.remove(&12);
        for time in 11..=16 {
            s.apply(&Event::Message(message(11, time, &time.to_string())));
        }
        s.apply(&incoming);
        assert_eq!(s.chats.get(&12).unwrap().len(), 7);
        assert!(!s.unread.contains_key(&12));
    }

    #[test]
    fn history_keeps_the_partial_second_and_sorted_live_tail() {
        let mut s = State::default();
        s.steam_id = 11;
        for (time, text) in [(42, "末"), (40, "甲"), (40, "乙"), (41, "中")] {
            s.apply(&Event::Message(message(12, time, text)));
        }
        let history = Event::History { friend: 12, messages: vec![message(12, 40, "甲"), message(11, 39, "前")] };
        s.apply(&history);
        s.apply(&history);
        s.apply(&Event::History { friend: 12, messages: vec![] });
        let texts: Vec<_> = s.chats.get(&12).unwrap().iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["前", "甲", "乙", "中", "末"]);
        assert_eq!(s.unread.get(&12), Some(&4));
    }

    #[test]
    fn sorted_history_preserves_an_unseen_message_in_the_last_second() {
        let mut s = State::default();
        s.steam_id = 11;
        s.apply(&Event::Message(message(12, 20, "live")));
        let history = Event::History { friend: 12, messages: vec![message(11, 19, "before"), message(11, 20, "own")] };
        s.apply(&history);
        s.apply(&history);
        let chat = s.chats.get(&12).unwrap();
        assert_eq!(chat.len(), 3);
        assert_eq!(chat[2].text, "live");
        assert_eq!(s.unread.get(&12), Some(&1));
    }

    #[test]
    fn history_matches_each_boundary_occurrence_only_once() {
        let mut s = State::default();
        let one = message(12, 0, "a");
        let mut other = one.clone();
        other.group_invite = Some(model::GroupInviteRef::Link { code: "sample".into() });
        s.apply(&Event::History { friend: 12, messages: vec![one.clone(), one.clone(), other] });
        s.apply(&Event::History { friend: 12, messages: vec![one] });
        assert_eq!(s.chats.get(&12).unwrap().len(), 3);
        assert!(s.unread.is_empty());
    }

    #[test]
    fn recent_echo_compares_group_invites_even_without_text() {
        let mut s = State::default();
        let mut first = message(12, 10, "");
        first.group_invite = Some(model::GroupInviteRef::Link { code: "one".into() });
        let mut second = first.clone();
        second.group_invite = Some(model::GroupInviteRef::Link { code: "two".into() });
        let mut echo = second.clone();
        echo.time += 4;
        for m in [first, second.clone(), echo] {
            s.apply(&Event::Message(m));
        }
        let chat = s.chats.get(&12).unwrap();
        assert_eq!(chat.len(), 2);
        assert_eq!(chat[1].group_invite, second.group_invite);
        assert_eq!(s.unread.get(&12), Some(&2));
    }

    #[test]
    fn recent_echo_compares_media_even_without_text() {
        let mut s = State::default();
        let mut first = message(12, 10, "");
        first.media.push(model::ChatMedia {
            kind: model::ChatMediaKind::Image, url: "sample-a".into(), label: None, trusted: false,
        });
        let mut second = first.clone();
        second.time += 1;
        second.media[0].url = "sample-b".into();
        let mut echo = second.clone();
        echo.time += 1;
        for m in [first, second.clone(), echo] {
            s.apply(&Event::Message(m));
        }
        let chat = s.chats.get(&12).unwrap();
        assert_eq!(chat.len(), 2);
        assert_eq!(chat[1].media, second.media);
        assert_eq!(s.unread.get(&12), Some(&2));
    }

    #[test]
    fn recent_echo_still_uses_the_original_five_second_cutoff() {
        let mut s = State::default();
        for time in [10, 14, 15] {
            s.apply(&Event::Message(message(12, time, "same")));
        }
        assert_eq!(s.chats.get(&12).unwrap().len(), 2);
        assert_eq!(s.unread.get(&12), Some(&2));
    }
}

#[cfg(test)]
mod w26_card_set_scope_tests {
    use super::*;

    fn login(state: &mut State, viewer: SteamId, epoch: u64) {
        state.apply(&Event::LoggedIn { steam_id: viewer, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: viewer, epoch });
        assert_eq!(state.card_set_epoch, epoch);
    }

    fn cards(title: &str) -> model::CardSet {
        model::CardSet {
            title: title.into(), drops: "synthetic drop detail".into(),
            badge: Some(model::CardBadge { name: "fixture badge".into(), ..Default::default() }),
            cards: vec![model::Card { name: "fixture card".into(), count: 2, ..Default::default() }],
            ..Default::default()
        }
    }

    fn snapshot(viewer: SteamId, epoch: u64, subject: SteamId, app: AppId, foil: bool,
                result: Result<model::CardSet, String>) -> Event {
        Event::CardSetSnapshot { viewer, login_epoch: epoch, steam_id: subject,
            app_id: app, foil, result }
    }

    #[test]
    fn w26_cardset_same_account_relogin_retires_results_even_before_epoch_arrives() {
        let mut state = State::default();
        login(&mut state, 7, 11);
        state.apply(&snapshot(7, 11, 7, 42, false, Ok(cards("self"))));
        state.apply(&snapshot(7, 11, 8, 42, false, Ok(cards("other"))));
        state.apply(&snapshot(7, 11, 8, 42, true, Ok(cards("foil"))));
        state.apply(&snapshot(7, 11, 8, 43, false, Ok(cards("different app"))));
        assert_eq!(state.card_sets.len(), 4);
        // A duplicate/foreign lifecycle receipt is not a new login.
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 12 });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        assert_eq!(state.card_set_epoch, 11);
        assert_eq!(state.card_sets.get(&(8, 42, true)), Some(&Ok(cards("foil"))));
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert_eq!(state.launch_epoch, 11);
        assert_eq!(state.card_set_epoch, 0);
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(7, 11, 8, 42, true, Ok(cards("late gap"))));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&snapshot(7, 11, 7, 42, false, Err("stale denial".into())));
        assert!(state.card_sets.is_empty());
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 12 });
        state.apply(&snapshot(7, 11, 7, 42, false, Ok(cards("predecessor"))));
        state.apply(&snapshot(8, 12, 7, 42, false, Ok(cards("foreign viewer"))));
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(7, 12, 7, 42, false, Ok(cards("current retry"))));
        state.apply(&snapshot(7, 11, 7, 42, false, Err("late old error".into())));
        assert_eq!(state.card_sets.get(&(7, 42, false)), Some(&Ok(cards("current retry"))));
    }

    #[test]
    fn w26_cardset_viewer_switch_and_current_denial_retry_keep_subject_partitions() {
        let mut state = State::default();
        login(&mut state, 7, 21);
        state.apply(&snapshot(7, 21, 8, 42, false, Ok(cards("old viewer"))));
        state.apply(&Event::LoggedIn { steam_id: 8, account: "fixture2".into() });
        state.apply(&snapshot(7, 21, 8, 42, false, Ok(cards("late self-to-other"))));
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 22 });
        state.apply(&snapshot(7, 21, 8, 42, false, Err("old error".into())));
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(8, 22, 8, 42, false, Err("private".into())));
        assert_eq!(state.card_sets.get(&(8, 42, false)), Some(&Err("private".into())));
        state.apply(&snapshot(8, 22, 8, 42, false, Ok(cards("current own"))));
        state.apply(&snapshot(8, 22, 7, 42, false, Ok(cards("current other"))));
        state.apply(&snapshot(8, 22, 8, 42, true, Ok(cards("current foil"))));
        state.apply(&snapshot(8, 22, 8, 43, false, Err("another app".into())));
        for (viewer, epoch, subject, app) in [(0,22,8,42),(8,0,8,42),(8,22,0,42),(8,22,8,0)] {
            state.apply(&snapshot(viewer, epoch, subject, app, false, Err("invalid".into())));
        }
        assert_eq!(state.card_sets.len(), 4);
        assert_eq!(state.card_sets.get(&(8, 42, false)), Some(&Ok(cards("current own"))));
        assert_eq!(state.card_sets.get(&(7, 42, false)), Some(&Ok(cards("current other"))));
        assert_eq!(state.card_sets.get(&(8, 42, true)), Some(&Ok(cards("current foil"))));
        assert_eq!(state.card_sets.get(&(8, 43, false)), Some(&Err("another app".into())));
    }

    #[test]
    fn w26_cardset_transport_loss_and_login_epoch_only_restore_current_authority() {
        let mut state = State::default();
        login(&mut state, 7, 31);
        state.apply(&snapshot(7, 31, 7, 42, false, Ok(cards("online"))));
        state.apply(&Event::Link(crate::Link::Reconnecting { attempt: 1, retry_in: 0 }));
        assert_eq!(state.card_set_epoch, 0);
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(7, 31, 7, 42, false, Ok(cards("late while offline"))));
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&snapshot(7, 31, 7, 42, false, Ok(cards("late before relogin"))));
        assert!(state.card_sets.is_empty());
        login(&mut state, 7, 32);
        state.apply(&snapshot(7, 32, 7, 42, false, Ok(cards("fresh"))));
        assert!(state.card_sets.contains_key(&(7, 42, false)));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 33 });
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(7, 32, 7, 42, false, Err("old receipt".into())));
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(7, 33, 7, 42, false, Ok(cards("new epoch"))));
        state.apply(&Event::Connecting);
        assert_eq!(state.card_set_epoch, 0);
        assert!(state.card_sets.is_empty());
        state.apply(&snapshot(7, 33, 7, 42, false, Ok(cards("late connecting"))));
        assert!(state.card_sets.is_empty());
        state.apply(&Event::LoggedOut { reason: "fixture logout".into() });
        state.apply(&snapshot(7, 33, 7, 42, false, Ok(cards("late logout"))));
        assert!(state.card_sets.is_empty());
    }

    #[test]
    fn w26_cardset_legacy_fixture_only_demo_and_offline_start_does_not_arm() {
        let mut state = State::default();
        let fixture = Event::CardSet { steam_id: 7, app_id: 42, foil: false, result: Ok(cards("demo")) };
        state.apply(&fixture);
        assert!(state.card_sets.is_empty());
        login(&mut state, 7, 41);
        state.apply(&fixture);
        assert!(state.card_sets.is_empty());
        state.apply(&Event::LoggedIn { steam_id: 7, account: "demo".into() });
        state.apply(&fixture);
        state.apply(&snapshot(7, 41, 7, 42, false, Ok(cards("not demo"))));
        assert_eq!(state.card_sets.get(&(7, 42, false)), Some(&Ok(cards("demo"))));
        state.apply(&Event::Link(crate::Link::Offline));
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 42 });
        assert!(state.card_sets.is_empty());
        assert_eq!(state.card_set_epoch, 0);
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&snapshot(7, 42, 7, 42, false, Ok(cards("offline generation"))));
        assert!(state.card_sets.is_empty());
        login(&mut state, 7, 43);
        state.apply(&snapshot(7, 43, 7, 42, false, Ok(cards("fresh online"))));
        assert_eq!(state.card_sets.get(&(7, 42, false)), Some(&Ok(cards("fresh online"))));
    }
}

#[cfg(test)]
mod inventory_write_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn cached_balance_cannot_authorize_market_after_reconnect() {
        let mut s = State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        s.apply(&login);
        s.apply(&Event::InventoryAccess { owner: 8, key: Arc::new(()) });
        assert!(s.inventory_access.is_none());
        s.apply(&Event::InventoryAccess { owner: 7, key: Arc::new(()) });
        assert!(s.inventory_access.is_some());
        s.apply(&Event::Wallet { balance: 12, currency: 23, pending: 1 });
        s.apply(&Event::Link(crate::Link::Offline));
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&login);
        assert_eq!(s.wallet, Some((12, 23)));
        assert_eq!(s.wallet_pending, 1);
        assert!(s.inventory_access.is_none());
        assert!(s.market_currency().is_none());
        s.apply(&Event::Wallet { balance: 12, currency: 23, pending: 1 });
        assert_eq!(s.market_currency(), Some(23));
        s.apply(&Event::LoggedIn { steam_id: 8, account: "demo".into() });
        s.apply(&Event::InventoryAccess { owner: 8, key: Arc::new(()) });
        assert!(s.wallet.is_none() && s.inventory_access.is_none());
    }

    #[test]
    fn a_listing_receipt_never_decrements_a_newer_snapshot() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        let targets = [(7, 2, 3), (8, 2, 3), (7, 4, 3), (7, 2, 6)];
        for (steam_id, app_id, context_id) in targets {
            s.apply(&Event::Inventory(model::Inventory {
                steam_id, app_id, context_id, total: 1,
                items: vec![model::InventoryItem { asset_id: 5, context_id, amount: 8, ..Default::default() }],
                ..Default::default()
            }));
        }
        for result in [Ok(true), Ok(false), Ok(false), Err("fixture".into())] {
            s.apply(&Event::ItemListed { app_id: 2, context_id: 3, asset_id: 5, result });
        }
        for key in targets {
            assert_eq!(s.inventories.get(&key).unwrap().items[0].amount, 8);
        }
    }
}

#[cfg(test)]
mod market_quote_tests {
    use super::*;

    fn login(id: u64) -> Event {
        Event::LoggedIn { steam_id: id, account: "fixture".into() }
    }

    fn wallet(currency: i32) -> Event {
        Event::Wallet { currency, balance: 0, pending: 0 }
    }

    fn price(currency: i32, full: bool, book: Option<u64>) -> Event {
        Event::MarketPrice {
            app_id: 1, hash_name: "a".into(), full,
            result: Ok(model::MarketPrice {
                currency, lowest_sell: book, highest_buy: book, buy_count: book, sell_count: book,
                fee_rules: book.map(|minimum| model::fees::Rules { minimum, ..Default::default() }),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn unknown_currency_switch_and_late_quote_never_relabel_a_book() {
        let mut s = State::default();
        s.apply(&login(7));
        let key = (1, String::from("a"));
        for c in [0, -1, 999] {
            s.apply(&wallet(c));
            s.apply(&price(c, true, Some(11)));
            assert_eq!(s.market_currency(), None);
            assert!(s.market_prices.get(&key).is_none());
        }
        s.apply(&wallet(1));
        s.apply(&price(1, true, Some(101)));
        s.apply(&wallet(23));
        s.apply(&price(23, false, None));
        s.apply(&price(1, true, Some(102)));
        let p = s.market_prices.get(&key).unwrap().as_ref().unwrap();
        assert_eq!((p.currency, p.lowest_sell, p.highest_buy, p.sell_count, p.buy_count), (23, None, None, None, None));
        assert!(s.market_fee_rules(1, "a").is_none());
    }

    #[test]
    fn rates_require_exact_item_and_active_wallet() {
        let mut s = State::default();
        s.apply(&login(7));
        s.apply(&wallet(23));
        s.apply(&price(23, true, Some(11)));
        s.apply(&price(23, false, None));
        s.apply(&wallet(23));
        assert_eq!(s.market_fee_rules(1, "a").unwrap().minimum, 11);
        assert!(s.market_fee_rules(2, "a").is_none());
        assert!(s.market_fee_rules(1, "b").is_none());
        s.apply(&price(23, true, None));
        assert!(s.market_fee_rules(1, "a").is_none());
        for boundary in [login(7), login(8), Event::Link(crate::Link::Offline)] {
            s.apply(&wallet(23));
            s.apply(&price(23, true, Some(15)));
            s.apply(&boundary);
            assert!(s.market_currency().is_none());
            assert!(s.market_fee_rules(1, "a").is_none());
        }
    }
}

/// Sort notifications newest-first and remove duplicate rows by stable ID
/// (or content key when `id == 0`) so reconnects never duplicate entries or
/// inflate the unread count.
fn dedup_notifications(notifications: &mut model::Notifications) {
    notifications.items.sort_by_key(|n| std::cmp::Reverse(n.time));
    let mut seen_ids: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    let mut seen_zero: std::collections::HashMap<
        (i32, u64, Option<model::AppId>, Option<model::SteamId>, Option<String>, String),
        usize,
    > = std::collections::HashMap::new();
    let mut deduped: Vec<model::Notification> = Vec::with_capacity(notifications.items.len());
    let mut dropped_unread = 0u32;

    for item in notifications.items.drain(..) {
        if item.id != 0 {
            if let Some(&idx) = seen_ids.get(&item.id) {
                let kept = &mut deduped[idx];
                if !kept.read && item.read {
                    kept.read = true;
                    dropped_unread = dropped_unread.saturating_add(1);
                } else if !item.read {
                    dropped_unread = dropped_unread.saturating_add(1);
                }
            } else {
                let idx = deduped.len();
                seen_ids.insert(item.id, idx);
                deduped.push(item);
            }
        } else {
            let key = (
                item.kind,
                item.time,
                item.app_id,
                item.from,
                item.text.clone(),
                item.data.clone(),
            );
            match seen_zero.entry(key) {
                std::collections::hash_map::Entry::Occupied(e) => {
                    let kept = &mut deduped[*e.get()];
                    if !kept.read && item.read {
                        kept.read = true;
                        dropped_unread = dropped_unread.saturating_add(1);
                    } else if !item.read {
                        dropped_unread = dropped_unread.saturating_add(1);
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    let idx = deduped.len();
                    e.insert(idx);
                    deduped.push(item);
                }
            }
        }
    }

    // The reported aggregate can already count unique notifications, while
    // legacy snapshots can count raw duplicate rows. Never deduct duplicates
    // below the surviving distinct unread rows (nor invent a count above the
    // original aggregate when those two sources disagree).
    let observed_unread = u32::try_from(deduped.iter().filter(|n| !n.read).count())
        .unwrap_or(u32::MAX);
    notifications.items = deduped;
    notifications.unread = notifications.unread.saturating_sub(dropped_unread)
        .max(observed_unread.min(notifications.unread));
}

#[cfg(test)]
mod family_tests {
    use super::*;
    use model::{Family, FamilyStatus, SharedApp};

    fn snapshot(steam_id: SteamId) -> Event {
        let family = Family {
            id: 5,
            shared: vec![SharedApp { app_id: 10, name: "Game".into(), owners: vec![20, 30], excluded: false }],
            shared_available: true,
            ..Default::default()
        };
        Event::Family { steam_id, result: Ok(FamilyStatus { family: Some(family), ..Default::default() }) }
    }

    #[test]
    fn retired_viewer_drops_family_actions_and_private_social_caches() {
        let login = |steam_id| Event::LoggedIn { steam_id, account: String::from("fixture") };
        // A valid current account, complete member catalogue and actual per-App
        // observation must exist before testing retirement of private caches.
        // A globally empty running-apps response cannot prove copy availability.
        let roster = Event::Family { steam_id: 20, result: Ok(FamilyStatus {
            role: model::FamilyRole::Adult,
            family: Some(Family {
                id: 5,
                shared_available: true,
                members: vec![20, 30].into_iter().map(|steam_id| model::FamilyMember {
                    steam_id, role: model::FamilyRole::Adult, ..Default::default()
                }).collect(),
                shared: vec![SharedApp { app_id: 10, name: "Game".into(), owners: vec![20, 30], excluded: false }],
                ..Default::default()
            }),
            ..Default::default()
        }) };
        let running = Event::FamilyRunningApps { steam_id: 20, family_id: 5, apps: vec![
            model::FamilyRunningApp { app_id: 10, playing_members: vec![
                model::FamilyPlayingMember { member: 30, owner: 30 }] }
        ] };
        for boundary in [
            Event::LoginCancelled, Event::LoginFailed("fixture".into()),
            Event::LoggedOut { reason: "fixture".into() }, Event::Link(crate::Link::Offline), login(30),
        ] {
            let mut state = State::default();
            state.apply(&login(20));
            state.apply(&Event::Link(crate::Link::Online));
            state.apply(&roster);
            state.apply(&running);
            assert!(state.family_running.is_none());
            state.apply(&Event::InventoryAccess { owner: 30, key: std::sync::Arc::new(()) });
            state.apply(&running);
            assert!(state.family_running.is_none());
            state.apply(&Event::InventoryAccess { owner: 20, key: std::sync::Arc::new(()) });
            state.apply(&Event::FamilyAction(Err("fixture".into())));
            state.apply(&running);
            assert_eq!(state.family_running.as_ref().map(|r| r.family_id), Some(5));
            state.chats.insert(8, vec![]);
            state.chat_groups.insert(4, ChatGroup { id: 4, ..Default::default() });
            state.aliases.insert(8, Ok(vec![]));
            state.session_coplay.push((8, 10, 123));
            assert!(state.family.is_some() && state.family_running.is_some() && state.family_action.is_some());
            state.apply(&boundary);
            state.apply(&roster);
            state.apply(&running);
            assert!(state.family.is_none() && state.family_running.is_none() && state.family_action.is_none());
            assert!(!state.chats.contains_key(&8) && state.chat_groups.is_empty());
            assert!(!state.aliases.contains_key(&8) && state.session_coplay.is_empty());
            if state.steam_id != 30 {
                state.apply(&Event::FamilyAction(Err("late".into())));
                assert!(state.family_action.is_none());
            }
        }
    }

    #[test]
    fn account_switch_discards_late_family_snapshots() {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 20, account: "first".into() });
        state.apply(&snapshot(20));
        assert!(state.family.is_some());

        state.apply(&Event::LoggedIn { steam_id: 30, account: "second".into() });
        state.apply(&snapshot(20));
        assert!(state.family.is_none());
        state.apply(&snapshot(30));
        assert!(state.family.is_some());
    }

    #[test]
    fn preferred_copy_changes_only_when_steam_accepts_for_this_family() {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 20, account: "me".into() });
        state.apply(&snapshot(20));
        let reply = |steam_id, family_id, result| Event::PreferredCopyChanged {
            request_id: 1, steam_id, family_id, app_id: 10, lender: 30, result,
        };
        let preferred = |state: &State| state.family.as_ref().unwrap().as_ref().unwrap().family.as_ref().unwrap().preferred_copy(10);

        for event in [reply(20, 5, Err("rejected".into())), reply(30, 5, Ok(())), reply(20, 6, Ok(()))] {
            state.apply(&event);
            assert_eq!(preferred(&state), None);
        }
        state.apply(&reply(20, 5, Ok(())));
        assert_eq!(preferred(&state), Some(30));
    }
}

#[cfg(test)]
mod startup_movie_receipt_tests {
    use super::*;

    fn login(state: &mut State, owner: u64, epoch: u64) {
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(crate::Link::Online));
    }

    fn profile(owner: u64, epoch: u64, id: u64, name: &str) -> Event {
        Event::ProfileEdit(Ok(model::ProfileEdit {
            persona_name: name.into(),
            startup_movies: vec![model::ProfileItemChoice { id, ..Default::default() }],
            startup_movies_owner: owner,
            startup_movies_epoch: epoch,
            ..Default::default()
        }))
    }

    fn ticket(owner: u64, epoch: u64, generation: u64) -> model::StartupMovieTicket {
        model::StartupMovieTicket { owner, epoch, generation }
    }

    fn inventory(id: u64) -> model::StartupMovieInventory {
        let entry = model::StartupMovieEntry::from_owned(model::ProfileItemChoice {
            id, app_id: 42, ..Default::default()
        }, "", "").unwrap();
        model::StartupMovieInventory::from_entries(vec![entry], 1).unwrap()
    }

    fn begin(s: &mut State, ticket: model::StartupMovieTicket) {
        s.apply(&Event::StartupMoviesStarted { ticket });
    }

    fn finish(s: &mut State, ticket: model::StartupMovieTicket, id: u64) {
        s.apply(&Event::StartupMoviesFinished { ticket, result: Ok(inventory(id)) });
    }

    fn publish(s: &mut State, owner: u64, epoch: u64, generation: u64, id: u64, name: &str) {
        let t = ticket(owner, epoch, generation);
        s.apply(&profile(owner, epoch, id, name));
        begin(s, t);
        finish(s, t, id);
    }

    #[test]
    fn w49_startup_movie_scope_revokes_same_owner_relogin_and_late_replies() {
        let mut s = State::default();
        login(&mut s, 7, 31);
        publish(&mut s, 7, 31, 1, 93, "current profile");
        assert_eq!(s.owned_startup_movies().unwrap()[0].id, 93);
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert!(s.owned_startup_movies().is_none());
        let current = s.profile_edit.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(current.persona_name, "current profile");
        assert!(current.startup_movies.is_empty());
        assert_eq!(current.startup_movies_owner, 0);
        publish(&mut s, 7, 31, 2, 94, "late profile");
        assert!(s.owned_startup_movies().is_none());
        assert_eq!(s.profile_edit.as_ref().unwrap().as_ref().unwrap().persona_name, "current profile");
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 32 });
        publish(&mut s, 7, 32, 3, 95, "fresh profile");
        assert_eq!(s.owned_startup_movies().unwrap()[0].id, 95);
        publish(&mut s, 7, 31, 4, 94, "old epoch");
        publish(&mut s, 8, 32, 5, 97, "wrong owner");
        assert_eq!(s.owned_startup_movies().unwrap()[0].id, 95);
        assert_eq!(s.profile_edit.as_ref().unwrap().as_ref().unwrap().persona_name, "fresh profile");
    }

    #[test]
    fn w49_startup_movie_reconnect_online_alone_cannot_rearm_old_receipt() {
        let mut s = State::default();
        login(&mut s, 7, 31);
        publish(&mut s, 7, 31, 1, 93, "known");
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.owned_startup_movies().is_none());
        publish(&mut s, 7, 31, 2, 94, "late offline");
        s.apply(&Event::Link(crate::Link::Online));
        publish(&mut s, 7, 31, 3, 94, "late online");
        assert!(s.owned_startup_movies().is_none());
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 32 });
        publish(&mut s, 7, 32, 4, 95, "fresh");
        assert_eq!(s.owned_startup_movies().unwrap()[0].id, 95);
        s.apply(&Event::LoggedOut { reason: "fixture".into() });
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 32 });
        s.apply(&Event::Link(crate::Link::Online));
        publish(&mut s, 7, 32, 5, 95, "replayed epoch");
        assert!(s.owned_startup_movies().is_none());
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 33 });
        publish(&mut s, 7, 33, 6, 96, "new connection");
        assert_eq!(s.owned_startup_movies().unwrap()[0].id, 96);
        login(&mut s, 8, 34);
        publish(&mut s, 7, 33, 7, 96, "old account");
        assert!(s.owned_startup_movies().is_none());
        publish(&mut s, 8, 34, 8, 97, "new account");
        assert_eq!(s.owned_startup_movies().unwrap()[0].id, 97);
    }

    #[test]
    fn w49_startup_movie_unknown_or_empty_does_not_invent_ownership() {
        let mut s = State::default();
        login(&mut s, 7, 31);
        publish(&mut s, 7, 31, 1, 93, "valid");
        let t = ticket(7, 31, 2);
        begin(&mut s, t);
        assert!(s.owned_startup_movies().is_none());
        s.apply(&Event::StartupMoviesFinished {
            ticket: t, result: Ok(model::StartupMovieInventory::from_entries(vec![], 0).unwrap()),
        });
        assert_eq!(s.owned_startup_movies(), Some(&[][..]));
        // A generic profile-only result must not override the independent
        // authenticated empty result. Its own rewards proof is retired.
        s.apply(&Event::ProfileEdit(Ok(model::ProfileEdit {
            persona_name: "profile only".into(), startup_movies_epoch: 31, ..Default::default()
        })));
        assert_eq!(s.owned_startup_movies(), Some(&[][..]));
        assert!(!s.profile_owned_items_current());
        assert_eq!(s.profile_edit.as_ref().unwrap().as_ref().unwrap().persona_name, "profile only");
        let t = ticket(7, 31, 3);
        begin(&mut s, t);
        s.apply(&Event::StartupMoviesFinished { ticket: t, result: Err(model::StartupMovieFailure::Timeout) });
        assert!(s.owned_startup_movies().is_none());
        assert!(matches!(s.startup_movies_receipt().unwrap().status,
            model::StartupMovieStatus::Failed(model::StartupMovieFailure::Timeout)));
        s.apply(&profile(7, 0, 94, "legacy payload"));
        assert!(s.owned_startup_movies().is_none());
        assert!(s.profile_edit.as_ref().unwrap().as_ref().unwrap().startup_movies.is_empty());
    }

    #[test]
    fn m29yd_independent_latest_ticket_and_reward_receipts_cannot_cross() {
        use model::{StartupMovieFailure, StartupMovieStatus};
        let mut s = State::default();
        login(&mut s, 7, 31);
        let (a,b,c) = (ticket(7,31,1),ticket(7,31,2),ticket(7,31,3));
        begin(&mut s,a);
        finish(&mut s,a,90);
        assert_eq!(s.owned_startup_movies().unwrap()[0].id,90);
        assert!(!s.profile_owned_items_current()); // movie-only never authorizes rewards
        s.apply(&profile(7,31,90,"reward profile"));
        assert!(s.profile_owned_items_current());
        begin(&mut s,b);
        assert!(s.owned_startup_movies().is_none());
        assert!(s.profile_owned_items_current()); // movie loading does not revoke rewards
        begin(&mut s,c);
        finish(&mut s,b,91);
        s.apply(&Event::StartupMoviesFinished {ticket:a,result:Err(StartupMovieFailure::RequestFailed)});
        assert!(matches!(s.startup_movies_receipt().unwrap().status,StartupMovieStatus::Pending));
        finish(&mut s,c,92);
        finish(&mut s,c,93);
        begin(&mut s,c);
        assert_eq!(s.owned_startup_movies().unwrap()[0].id,92);
        s.apply(&Event::ProfileEdit(Err("synthetic web parse error".into())));
        assert_eq!(s.owned_startup_movies().unwrap()[0].id,92);
        assert!(!s.profile_owned_items_current());
        login(&mut s,8,32);
        finish(&mut s,c,92);
        assert!(s.owned_startup_movies().is_none());
        let b_owner=ticket(8,32,1);
        begin(&mut s,b_owner);
        finish(&mut s,b_owner,95);
        login(&mut s,7,33);
        finish(&mut s,c,92);
        finish(&mut s,b_owner,95);
        assert!(s.startup_movies_receipt().is_none());
        let fresh=ticket(7,33,1);
        begin(&mut s,fresh);
        finish(&mut s,fresh,96);
        assert_eq!(s.owned_startup_movies().unwrap()[0].id,96);
    }

}

#[cfg(test)]
mod notification_tests {
    use super::*;
    use model::{Notification, Notifications};
    use std::sync::Arc;

    #[test]
    fn stores_notifications_newest_first_with_stable_ties() {
        let mut state = State::default();
        let items = [(1, 10), (2, 20), (3, 20), (4, 5)]
            .map(|(id, time)| Notification { id, time, ..Default::default() })
            .to_vec();

        state.apply(&Event::Notifications(Notifications { items, ..Default::default() }));

        let ids: Vec<_> = state.notifications.unwrap().items.iter().map(|n| n.id).collect();
        assert_eq!(ids, [2, 3, 1, 4]);
    }

    #[test]
    fn deduplicates_notifications_by_stable_id_and_fallback_key() {
        let mut state = State::default();
        let items = vec![
            Notification { id: 10, kind: 5, time: 100, read: false, ..Default::default() },
            Notification { id: 10, kind: 5, time: 90, read: true, ..Default::default() },
            Notification { id: 11, kind: 13, time: 120, read: false, ..Default::default() },
            Notification { id: 11, kind: 13, time: 120, read: false, ..Default::default() },
            Notification { id: 0, kind: 6, time: 50, read: false, text: Some("Sale".into()), ..Default::default() },
            Notification { id: 0, kind: 6, time: 50, read: false, text: Some("Sale".into()), ..Default::default() },
        ];

        state.apply(&Event::Notifications(Notifications {
            unread: 5,
            items,
            ..Default::default()
        }));

        let data = state.notifications.as_ref().unwrap();
        let ids: Vec<_> = data.items.iter().map(|n| n.id).collect();
        assert_eq!(ids, [11, 10, 0]);
        // id=10 merged read=true from its duplicate; id=11 and id=0 remain unread.
        assert!(!data.items[0].read);
        assert!(data.items[1].read);
        assert!(!data.items[2].read);
        // 5 initial unread minus 1 (id=10 flipped to read) minus 1 (dup id=11) minus 1 (dup id=0) = 2.
        assert_eq!(data.unread, 2);
        assert!(state.has_notification(10));
        assert!(state.has_notification(11));
        assert!(!state.has_notification(0));
        assert!(!state.has_notification(99));
    }

    #[test]
    fn reconnect_snapshot_does_not_duplicate_unread_notifications() {
        let mut state = State::default();
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::LoggedIn { steam_id: 42, account: "alice".into() });
        let snap = Notifications {
            unread: 2,
            items: vec![
                Notification { id: 1, kind: 5, time: 10, read: false, ..Default::default() },
                Notification { id: 2, kind: 13, time: 20, read: false, ..Default::default() },
            ],
            ..Default::default()
        };
        state.apply(&Event::Notifications(snap.clone()));
        // Simulate disconnect + same-account reconnect + overlapping snapshot with duplicates.
        state.apply(&Event::Link(crate::Link::Offline));
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::LoggedIn { steam_id: 42, account: "alice".into() });
        state.apply(&Event::Notifications(Notifications {
            unread: 3,
            items: vec![
                Notification { id: 2, kind: 13, time: 20, read: false, ..Default::default() },
                Notification { id: 2, kind: 13, time: 20, read: false, ..Default::default() },
                Notification { id: 1, kind: 5, time: 10, read: false, ..Default::default() },
            ],
            ..Default::default()
        }));

        let data = state.notifications.as_ref().unwrap();
        assert_eq!(data.items.len(), 2);
        assert_eq!(data.unread, 2);
    }

    #[test]
    fn w52_current_notification_badge_preserves_distinct_rows_across_history_refresh() {
        use crate::hub::{HomeActivityTicket, Request, Response};
        let mut state = State::default();
        let owner = 42;
        let login = Event::LoggedIn { steam_id: owner, account: "fixture".into() };
        let ticket = Arc::new(());
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&login);
        state.apply(&Event::LaunchEpoch { owner, epoch: 8 });
        state.apply(&Event::Friends(vec![(8, Relationship::Friend)]));
        let row = |id| Notification { id, time: 120, read: false, ..Default::default() };
        let snapshot = |epoch, refresh, unread, items| Event::NotificationSnapshot {
            owner, login_epoch: epoch, refresh, ticket: Arc::downgrade(&ticket),
            data: Notifications { unread, items, ..Default::default() },
        };
        // A server aggregate already counting two unique same-second rows
        // must not drop to one just because an overlapping row was repeated.
        state.apply(&snapshot(8, 1, 2, vec![row(1), row(1), row(2)]));
        assert_eq!(state.notification_badge(), 2);
        assert_eq!(state.notifications.as_ref().unwrap().items.iter()
            .map(|n| n.id).collect::<Vec<_>>(), vec![1, 2]);

        let begin = |s: &mut State| {
            let Request::ScopedHomeActivity(t) = s.hub.begin_home_activity(
                owner, s.launch_epoch, "english", false).unwrap()
            else { panic!("scoped Home activity") };
            t
        };
        let answer = |t: &HomeActivityTicket| Event::Hub(Response::ScopedHomeActivity {
            ticket: t.clone(), result: Ok(crate::feed::Feed {
                posts: [101, 102].into_iter().map(|id| crate::feed::Post {
                    kind: crate::feed::PostKind::Status, author: 8,
                    url: format!("https://steamcommunity.com/profiles/8/status/{id}"),
                    when: "12 Sep".into(), time: 120, ..Default::default()
                }).collect(), next: 0,
            }),
        });
        let old = begin(&mut state);
        state.apply(&Event::Hub(Response::Activity {
            start: 0, result: Ok(crate::feed::Feed { posts: vec![], next: 100 }),
        }));
        state.apply(&Event::Hub(Response::Activity { start: 100, result: Ok(Default::default()) }));
        state.apply(&Event::Hub(Response::Activity {
            start: 0, result: Ok(crate::feed::Feed { posts: vec![], next: 80 }),
        }));
        state.apply(&Event::Hub(Response::Activity { start: 100, result: Ok(Default::default()) }));
        assert!(!state.hub.activity.contains_key(&100));
        assert_eq!(state.notification_badge(), 2);
        state.apply(&login);
        state.apply(&Event::LaunchEpoch { owner, epoch: 9 });
        state.apply(&Event::Friends(vec![(8, Relationship::Friend)]));
        let current = begin(&mut state);
        state.apply(&answer(&old));
        assert!(state.hub.home_activity(owner, "english").is_none());
        state.apply(&snapshot(8, 99, 0, vec![]));
        state.apply(&snapshot(9, 1, 2, vec![row(1), row(1), row(2)]));
        state.apply(&answer(&current));
        let feed = state.hub.home_activity(owner, "english").unwrap().as_ref().unwrap();
        assert_eq!(feed.posts.len(), 2);
        assert_ne!(feed.posts[0].activity_record_identity(), feed.posts[1].activity_record_identity());
        assert_eq!(state.notification_badge(), 2);
        // Do not inflate a contradictory zero aggregate from duplicate rows.
        state.apply(&snapshot(9, 2, 0, vec![row(1), row(1)]));
        assert_eq!(state.notification_badge(), 0);
    }

    #[test]
    fn ui_w18_notification_reads_wait_for_same_owner_refresh_and_can_retry() {
        use crate::NotificationReadStatus as R;
        let mut state = State::default();
        let owner = 42;
        let ticket = Arc::new(());
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch: 8 });
        let snap = |state: &mut State, epoch, refresh, unread, read_ids: &[u64]| {
            state.apply(&Event::NotificationSnapshot {
                owner, login_epoch: epoch, refresh, ticket: Arc::downgrade(&ticket),
                data: Notifications { unread, items: (1..=3).map(|id| Notification {
                    id, read: read_ids.contains(&id), ..Default::default()
                }).collect(), ..Default::default() },
            });
            state.apply(&Event::NotificationReadCohort { owner, login_epoch: epoch, refresh,
                ticket: Arc::downgrade(&ticket), ids: (1..=3).filter(|id| !read_ids.contains(id)).collect() });
        };
        snap(&mut state, 8, 1, 3, &[]);
        let Some(crate::Command::MarkNotificationsRead { read: first, .. }) = state.mark_notification_read(Some(2)) else { panic!() };
        state.note_notification_queued(first.clone());
        assert_eq!(state.notification_read_status(Some(2)), R::Pending);
        assert!(state.notification_read(Some(2)).is_none());
        assert_eq!(state.notifications.as_ref().unwrap().unread, 3);
        let Some(crate::Command::MarkNotificationsRead { read: second, .. }) = state.notification_read(Some(1)) else { panic!() };
        state.note_notification_queued(second.clone());
        assert!(state.notification_read(None).is_none());
        snap(&mut state, 8, 2, 2, &[2]);
        state.apply(&Event::NotificationReadReceipt { request: first, confirmed: true });
        state.apply(&Event::NotificationReadReceipt { request: second, confirmed: false });
        assert_eq!(state.notification_read_status(Some(2)), R::Read);
        assert_eq!(state.notification_read_status(Some(1)), R::Failed);
        assert_eq!(state.notifications.as_ref().unwrap().unread, 2);
        let Some(crate::Command::MarkNotificationsRead { read: all, ids, .. }) = state.notification_read(None) else { panic!() };
        assert!(all.frozen_all);
        assert_eq!(ids, vec![1,3]);
        state.note_notification_queued(all.clone());
        snap(&mut state, 7, 99, 0, &[1,2,3]);
        snap(&mut state, 8, 1, 0, &[1,2,3]);
        assert_eq!(state.notifications.as_ref().unwrap().unread, 2);
        snap(&mut state, 8, 3, 0, &[1,2,3]);
        state.apply(&Event::NotificationReadReceipt { request: all.clone(), confirmed: true });
        assert_eq!(state.notification_read_status(None), R::Read);
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        // The old capability can be alive in a reducer fixture; the new
        // login must still reject stale snapshot/proof before its epoch.
        snap(&mut state, 8, 4, 3, &[]);
        assert_eq!(state.notification_read_status(None), R::Unknown);
        state.apply(&Event::LaunchEpoch { owner, epoch: 9 });
        snap(&mut state, 8, 4, 3, &[]);
        state.apply(&Event::NotificationReadReceipt { request: all, confirmed: false });
        assert_eq!(state.notification_read_status(Some(1)), R::Unknown);
        assert!(state.notification_pending.is_empty());
        snap(&mut state, 9, 1, 1, &[2,3]);
        assert_eq!(state.notification_read_status(Some(1)), R::Unread);
        state.apply(&Event::Link(crate::Link::Offline));
        assert_eq!(state.notifications.as_ref().unwrap().unread, 1);
        assert_eq!(state.notification_read_status(Some(1)), R::Unknown);
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    use model::{ChatGroup, ChatRoomChannel, GroupMessage};

    #[test]
    fn wishlist_retries_read_only_and_disconnect_revokes_authority() {
        use crate::{Command, Link, WishlistStatus as Status};
        use std::sync::Arc;
        let mut state = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        state.apply(&login(7));
        state.apply(&Event::WishlistStatus(Status::Initial(Arc::new(()))));
        assert!(state.wishlist_load(false).is_some());
        assert!(state.wishlist_ticket().is_none());
        state.apply(&Event::WishlistStatus(Status::Loading));
        assert!(state.wishlist_load(false).is_none() && state.wishlist_load(true).is_none());
        state.apply(&Event::WishlistStatus(Status::Failed(Arc::new(()))));
        assert!(state.wishlist_load(false).is_none() && state.wishlist_ticket().is_none());
        assert!(matches!(state.wishlist_load(true), Some(Command::LoadWishlist { .. })));
        state.apply(&Event::Wishlist(vec![]));
        state.apply(&Event::WishlistStatus(Status::Ready(Arc::new(()))));
        assert!(state.wishlist_ticket().is_some());
        state.apply(&Event::WishlistStatus(Status::Saving));
        assert!(state.wishlist_ticket().is_none() && state.wishlist_load(true).is_none());
        state.apply(&Event::WishlistStatus(Status::Unconfirmed(Arc::new(()))));
        assert!(state.wishlist_load(false).is_none() && state.wishlist_ticket().is_none());
        assert!(matches!(state.wishlist_load(true), Some(Command::LoadWishlist { .. })));
        state.apply(&Event::WishlistStatus(Status::Ready(Arc::new(()))));
        state.apply(&Event::Link(Link::Offline));
        assert!(state.wishlist_ticket().is_none() && state.wishlist_load(true).is_none());
        state.apply(&Event::Link(Link::Online));
        assert!(state.wishlist_ticket().is_none() && state.wishlist.is_some());
        state.apply(&Event::WishlistStatus(Status::Ready(Arc::new(()))));
        state.apply(&login(8));
        assert!(state.wishlist_ticket().is_none() && state.wishlist.is_none());
        state.apply(&Event::LoggedIn { steam_id: 9, account: "demo".into() });
        state.apply(&Event::Wishlist(vec![(19, 0)]));
        state.apply(&Event::WishlistStatus(Status::Ready(Arc::new(()))));
        assert!(state.wishlist_ticket().is_none() && state.wishlist_load(false).is_none());
    }

    #[test]
    fn offline_totals_survive_reconnection_but_not_an_identity_change() {
        let mut state = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        state.apply(&login(8));
        state.apply(&Event::OfflinePlaytime(vec![(17, 42, 15)]));
        state.apply(&login(8));
        assert_eq!(state.offline_playtime.get(&17), Some(&(42, 15)));
        state.apply(&login(9));
        assert!(state.offline_playtime.is_empty());
    }

    #[test]
    fn achievement_snapshots_survive_read_errors_but_not_identity_changes() {
        let mut state = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        state.apply(&login(1));
        let row = model::Achievement { unlocked: true, global_percent: 12.5, ..Default::default() };
        state.apply(&Event::Achievements { app_id: 7, language: "english".into(), result: Ok(vec![row]) });
        state.apply(&Event::AchievementProgress(vec![(7, 0, 1), (8, 1, 3), (9, 4, 2)]));
        state.apply(&Event::Achievements { app_id: 7, language: "english".into(), result: Err("fixture".into()) });
        assert!(state.achievement_refresh_failed.contains(&7));
        assert_eq!(state.achievements[&7], (1, 1));
        assert_eq!(state.achievements[&8], (1, 3));
        assert!(!state.achievements.contains_key(&9));
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows[0].global_percent == 12.5));
        state.apply(&Event::Achievements { app_id: 7, language: "english".into(), result: Ok(Vec::new()) });
        assert_eq!(state.achievements[&7], (0, 0));
        assert!(state.achievement_refresh_failed.is_empty());
        state.apply(&Event::Achievements { app_id: 7, language: "english".into(), result: Err("fixture".into()) });
        state.apply(&login(2));
        assert!(state.achievement_refresh_failed.is_empty());
        assert!(!state.achievement_list.contains_key(&7));
        assert!(state.achievements.is_empty());
    }

    #[test]
    fn private_app_public_selection_needs_same_personal_catalogue_generation() {
        let mut s = State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        let row = |app_id, kind: &str, parent| model::OwnedApp {
            app_id, kind: kind.into(), parent, ..Default::default()
        };
        s.apply(&login);
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 1 });
        s.apply(&Event::Apps(vec![row(42, "game", None), row(100, "dlc", Some(42)),
            row(101, "dlc", Some(42)), row(90, "game", None)]));
        let receipt = |owner, epoch, turn, apps: Option<&[AppId]>| Event::CurrentCatalogLicense(
            crate::CurrentCatalogLicense { owner, epoch, turn,
                apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())) });
        assert!(s.private_app_selection(42).is_none());
        s.apply(&receipt(7, 1, 1, None));
        s.apply(&receipt(8, 1, 1, Some(&[42, 100])));
        assert!(s.private_app_selection(42).is_none());
        s.apply(&receipt(7, 1, 1, Some(&[42, 100])));
        let old = s.private_app_selection(42).unwrap();
        let scope = old.scope(1).unwrap();
        assert_eq!(scope.app_ids(), &[42, 100]);
        assert!(s.private_app_selection(90).is_none()); // borrowed/catalog-only
        s.apply(&receipt(7, 1, 2, None));
        assert!(s.private_app_selection(42).is_none());
        s.apply(&receipt(7, 1, 1, Some(&[42, 101])));
        assert!(s.private_app_selection(42).is_none());
        s.apply(&receipt(7, 1, 2, Some(&[42, 101])));
        let fresh = s.private_app_selection(42).unwrap();
        assert_eq!(fresh.scope(1).unwrap().app_ids(), &[42, 101]);
        assert!(!fresh.matches(&scope));
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.private_app_selection(42).is_none());
        s.apply(&login);
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 2 });
        assert!(s.private_app_selection(42).is_none());
    }

    #[test]
    fn w52_steamos_coverage_exact_turn_offline_late_and_same_length_rows() {
        use crate::StoreOsCoverage as C;
        let mut s=State::default();
        s.apply(&Event::LoggedIn{steam_id:7,account:"fixture".into()});
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch{owner:7,epoch:1});
        let app=|id,category| model::OwnedApp{app_id:id,kind:"game".into(),steamos_compat:category,..Default::default()};
        s.apply(&Event::Apps(vec![app(1,0),app(2,0)]));
        assert_eq!(s.store_os_coverage(),C::Unknown);
        let begin=|owner,epoch,turn|Event::CurrentCatalogLicense(crate::CurrentCatalogLicense{owner,epoch,turn,apps:None});
        let report=|owner,epoch,generation,turn,status|Event::StoreOsCoverage(crate::StoreOsCoveragePublication{owner,epoch,generation,turn,status,resume:None});
        s.apply(&report(7,1,0,1,C::Complete));assert_eq!(s.store_os_coverage(),C::Unknown);
        s.apply(&begin(7,1,1));assert_eq!(s.store_os_coverage(),C::Loading);
        s.apply(&report(7,1,0,1,C::Incomplete));assert_eq!(s.store_os_coverage(),C::Incomplete);
        s.apply(&report(7,1,1,1,C::Complete));assert_eq!(s.store_os_coverage(),C::Incomplete);
        s.apply(&report(7,1,0,1,C::Loading));assert_eq!(s.store_os_coverage(),C::Loading);
        s.apply(&Event::Apps(vec![app(1,2),app(2,2)]));
        assert_eq!(s.apps.as_ref().unwrap().len(),2);assert_eq!(s.store_os_coverage(),C::Loading);
        s.apply(&report(7,1,0,1,C::Complete));assert_eq!(s.store_os_coverage(),C::Complete);
        s.apply(&report(7,1,0,1,C::Loading));assert_eq!(s.store_os_coverage(),C::Complete);
        s.apply(&begin(7,1,2));assert_eq!(s.store_os_coverage(),C::Loading);
        s.apply(&report(7,1,0,1,C::Complete));assert_eq!(s.store_os_coverage(),C::Loading);
        s.apply(&report(8,1,0,2,C::Complete));assert_eq!(s.store_os_coverage(),C::Loading);
        s.apply(&begin(7,1,2)); // same-turn malformed read retires the admitted turn
        assert_eq!(s.store_os_coverage(),C::Stale);
        s.apply(&report(7,1,0,2,C::Complete));assert_eq!(s.store_os_coverage(),C::Stale);
        s.apply(&Event::Link(crate::Link::Offline));
        s.apply(&report(7,1,0,2,C::Complete));assert_eq!(s.store_os_coverage(),C::Stale);
        s.apply(&Event::LoggedIn{steam_id:8,account:"fixture-two".into()});
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch{owner:8,epoch:2});
        s.apply(&report(7,1,0,2,C::Complete));assert_eq!(s.store_os_coverage(),C::Unknown);
    }

    #[test]
    fn m36v_store_os_catalog_witness_requires_current_scope_and_exact_projected_rows() {
        use crate::StoreOsCoverage as C;
        let login=|steam_id| Event::LoggedIn{steam_id,account:"fixture".into()};
        let app=|id,kind:&str,rating,deck| model::OwnedApp{app_id:id,kind:kind.into(),
            steamos_compat:rating,deck,..Default::default()};
        let begin=|owner,epoch,turn| Event::CurrentCatalogLicense(crate::CurrentCatalogLicense{owner,epoch,turn,apps:None});
        let personal=|owner,epoch,turn| Event::CurrentCatalogLicense(crate::CurrentCatalogLicense{owner,epoch,turn,
            apps:Some(std::sync::Arc::new([11].into_iter().collect()))});
        let report=|owner,epoch,generation,turn,status| Event::StoreOsCoverage(crate::StoreOsCoveragePublication{
            owner,epoch,generation,turn,status,resume:None});
        let witness=|owner,epoch,generation,turn,initial,rows:&[model::OwnedApp]|
            Event::StoreOsCatalogWitness(StoreOsCatalogWitness::from_rows(owner,epoch,generation,turn,initial,rows));
        let ready=vec![app(11,"game",2,0),app(22,"game",2,3)];
        let stale=vec![app(11,"game",2,0),app(22,"game",0,3)];
        let mut s=State::default();
        s.apply(&login(7)); s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch{owner:7,epoch:1});
        s.apply(&Event::Apps(ready.clone())); // cached, even with good ratings
        s.apply(&witness(7,1,9,1,true,&ready));
        assert!(!s.store_os_display_catalog_current());
        s.apply(&begin(7,1,1));
        s.apply(&personal(7,1,1));
        s.apply(&report(7,1,9,1,C::Loading));
        s.apply(&Event::Apps(stale.clone()));
        for (owner,epoch,generation,turn) in [(8,1,9,1),(7,2,9,1),(7,1,8,1),(7,1,9,2)] {
            let before=s.store_os_display_catalog_revision();
            s.apply(&witness(owner,epoch,generation,turn,true,&stale));
            assert_eq!(s.store_os_display_catalog_revision(),before);
        }
        s.apply(&witness(7,1,9,1,true,&stale));
        assert!(!s.store_os_display_catalog_current());
        assert!(s.has_current_catalog_license(11));
        assert!(!s.has_current_catalog_license(22));
        assert!(s.private_app_selection(22).is_none());
        s.apply(&Event::Apps(ready.clone()));
        assert!(!s.store_os_display_catalog_current()); // unscoped Apps not sufficient
        s.apply(&witness(7,1,9,1,false,&ready));
        s.apply(&report(7,1,9,1,C::Complete));
        assert!(s.store_os_display_catalog_current());
        assert!(s.has_current_store_os_catalog_row(22,&ready[1]));
        assert!(!s.has_current_catalog_license(22));
        assert!(!s.has_current_store_os_catalog_row(11,&ready[1]));
        assert!(!s.has_current_store_os_catalog_row(22,&stale[1])); // Deck Verified cannot stand in
        assert!(s.private_app_selection(22).is_none());

        // A same-scope conflicting verdict retires, and neither a cached nor
        // late accepted duplicate restores that exact turn.
        let conflicting=vec![ready[0].clone(),app(22,"game",1,3)];
        s.apply(&Event::Apps(conflicting.clone()));
        s.apply(&witness(7,1,9,1,false,&conflicting));
        s.apply(&Event::Apps(ready.clone()));
        s.apply(&witness(7,1,9,1,false,&ready));
        assert!(!s.store_os_display_catalog_current());

        // Fresh turn may independently complete; withdrawal and equal-length
        // replacement are never repaired by an old display publication.
        s.apply(&begin(7,1,2));s.apply(&personal(7,1,2));
        s.apply(&Event::Apps(ready.clone()));s.apply(&witness(7,1,9,2,true,&ready));
        s.apply(&report(7,1,9,2,C::Complete));
        assert!(s.store_os_display_catalog_current());
        s.apply(&Event::Apps(vec![ready[0].clone(),app(33,"game",2,3)]));
        assert!(!s.store_os_display_catalog_current());
        s.apply(&Event::Apps(ready.clone()));s.apply(&witness(7,1,9,2,true,&ready));
        assert!(!s.store_os_display_catalog_current());

        // Duplicate rows cannot be reduced to an apparently complete BTreeMap.
        s.apply(&begin(7,1,3));s.apply(&personal(7,1,3));
        let duplicate=vec![ready[0].clone(),ready[1].clone(),app(22,"game",1,3)];
        s.apply(&Event::Apps(duplicate.clone()));s.apply(&witness(7,1,9,3,true,&duplicate));
        s.apply(&report(7,1,9,3,C::Complete));
        assert!(!s.store_os_display_catalog_current());
        s.apply(&Event::Apps(ready.clone()));s.apply(&witness(7,1,9,3,true,&ready));
        assert!(!s.store_os_display_catalog_current());

        // An unaccepted/backfill-only directory cannot attest even an empty
        // display. Explicit same-turn revocation and offline/login retire.
        s.apply(&begin(7,1,4));s.apply(&Event::Apps(vec![]));
        s.apply(&witness(7,1,9,4,false,&[]));s.apply(&report(7,1,9,4,C::Complete));
        assert!(!s.store_os_display_catalog_current());
        s.apply(&witness(7,1,9,4,true,&[]));assert!(s.store_os_display_catalog_current());
        s.apply(&begin(7,1,4));s.apply(&witness(7,1,9,4,true,&[]));
        assert!(!s.store_os_display_catalog_current());

        // StoreBrowse can never upgrade a demo. An explicit fresh PICS
        // verdict on a later turn is the only lawful way to confirm it.
        let demo_unknown=vec![app(11,"demo",0,3)];
        let demo_rated=vec![app(11,"demo",2,3)];
        s.apply(&begin(7,1,5));s.apply(&Event::Apps(demo_unknown.clone()));
        s.apply(&witness(7,1,9,5,true,&demo_unknown));s.apply(&report(7,1,9,5,C::Loading));
        s.apply(&Event::Apps(demo_rated.clone()));s.apply(&witness(7,1,9,5,false,&demo_rated));
        s.apply(&report(7,1,9,5,C::Complete));assert!(!s.store_os_display_catalog_current());
        s.apply(&begin(7,1,6));s.apply(&Event::Apps(demo_rated.clone()));
        s.apply(&witness(7,1,9,6,true,&demo_rated));s.apply(&report(7,1,9,6,C::Complete));
        assert!(s.store_os_display_catalog_current());
        s.apply(&Event::Link(crate::Link::Offline));s.apply(&witness(7,1,9,6,true,&demo_rated));
        assert!(!s.store_os_display_catalog_current());
        s.apply(&login(8));s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch{owner:8,epoch:2});
        s.apply(&witness(7,1,9,4,true,&[]));assert!(!s.store_os_display_catalog_current());
    }

    #[test]
    fn w52_store_os_resume_offer_is_current_and_consumed_once(){
        use crate::{StoreOsCoverage as C,StoreOsResumeOffer};
        let mut s=State::default();
        s.apply(&Event::LoggedIn{steam_id:7,account:"fixture".into()});
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch{owner:7,epoch:1});
        s.apply(&Event::Apps(vec![model::OwnedApp{app_id:1,kind:"game".into(),..Default::default()}]));
        let begin=|turn|Event::CurrentCatalogLicense(crate::CurrentCatalogLicense{owner:7,epoch:1,turn,apps:None});
        let licensed=|turn|Event::CurrentCatalogLicense(crate::CurrentCatalogLicense{owner:7,epoch:1,turn,
            apps:Some(std::sync::Arc::new([1].into_iter().collect()))});
        s.apply(&begin(1));s.apply(&licensed(1));
        let offer=StoreOsResumeOffer{owner:7,epoch:1,generation:0,turn:1,serial:1,
            expires:std::time::Instant::now()+std::time::Duration::from_secs(30)};
        let report=|o:StoreOsResumeOffer,status|Event::StoreOsCoverage(crate::StoreOsCoveragePublication{
            owner:7,epoch:1,generation:0,turn:o.turn,status,resume:Some(o)});
        s.apply(&report(StoreOsResumeOffer{epoch:2,..offer},C::Incomplete));
        assert!(s.store_os_resume_offer().is_none());
        s.apply(&report(offer,C::Incomplete));
        assert_eq!(s.store_os_resume_offer(),Some(offer));
        assert!(!s.consume_store_os_resume_offer(StoreOsResumeOffer{serial:2,..offer}));
        assert!(s.consume_store_os_resume_offer(offer));
        assert!(!s.consume_store_os_resume_offer(offer));
        s.apply(&report(offer,C::Incomplete));
        assert!(s.store_os_resume_offer().is_none());
        s.apply(&begin(2));
        let fresh=StoreOsResumeOffer{turn:2,serial:2,..offer};
        s.apply(&report(fresh,C::Incomplete));
        assert!(s.store_os_resume_offer().is_none()); // no complete current catalog witness
        s.apply(&licensed(2));
        s.apply(&report(StoreOsResumeOffer{expires:std::time::Instant::now(),..fresh},C::Incomplete));
        assert!(s.store_os_resume_offer().is_none());
        s.apply(&report(fresh,C::Incomplete));
        assert_eq!(s.store_os_resume_offer(),Some(fresh));
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.store_os_resume_offer().is_none());
        assert!(!s.consume_store_os_resume_offer(fresh));
    }

    #[test]
    fn w15b_current_catalog_license_requires_matched_epoch_and_turn() {
        let mut s = State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        s.apply(&login);
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 1 });
        s.apply(&Event::Apps(vec![model::OwnedApp { app_id: 10, ..Default::default() }]));
        let receipt = |owner, epoch, turn, apps: Option<&[AppId]>| Event::CurrentCatalogLicense(
            crate::CurrentCatalogLicense { owner, epoch, turn,
                apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())) });
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 1, Some(&[10]))); // no observed begin
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 1, None));
        s.apply(&receipt(8, 1, 1, Some(&[10])));
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 1, Some(&[10])));
        assert!(s.has_current_catalog_license(10));
        assert!(!s.has_current_catalog_license(11));
        s.apply(&receipt(7, 1, 2, None));
        s.apply(&receipt(7, 1, 1, Some(&[10])));
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 2, Some(&[])));
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 2, Some(&[10]))); // consumed turn
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 3, None));
        s.apply(&receipt(7, 1, 3, Some(&[10])));
        assert!(s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 3, None)); // malformed wire message retires this turn
        s.apply(&receipt(7, 1, 3, Some(&[10]))); // delayed former worker cannot resurrect
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 4, None));
        s.apply(&receipt(7, 1, 4, Some(&[10])));
        assert!(s.has_current_catalog_license(10));
        s.apply(&login);
        assert!(!s.has_current_catalog_license(10));
        s.apply(&receipt(7, 1, 4, None));
        s.apply(&receipt(7, 1, 4, Some(&[10])));
        assert!(!s.has_current_catalog_license(10));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 2 });
        s.apply(&receipt(7, 2, 1, None));
        s.apply(&receipt(7, 2, 1, Some(&[10])));
        assert!(s.has_current_catalog_license(10));
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(!s.has_current_catalog_license(10));
    }

    #[test]
    fn reconnect_preserves_catalog_but_an_identity_replacement_clears_account_data() {
        let mut state = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        state.apply(&login(8));
        state.apply(&Event::Wishlist(vec![(42, 123)]));
        state.apply(&Event::Cart(vec![]));
        state.apply(&Event::Wallet { balance: 123, currency: 5, pending: 9 });
        state.apply(&Event::PointsBalance(Ok(70)));
        state.apply(&Event::Apps(vec![]));
        state.country = "test".into();
        state.followed_apps.insert(42);
        state.ignored_apps.insert(18);
        state.achievements.insert(17, (3, 4));
        state.apply(&login(8));
        assert_eq!(state.wallet, Some((123, 5)));
        assert_eq!(state.wishlist.as_deref(), Some(&[(42, 123)][..]));
        assert!(state.apps.is_some() && state.cart.is_some());
        state.apply(&login(9));
        assert!(state.wallet.is_none() && state.points_balance.is_none());
        assert_eq!(state.wallet_pending, 0);
        assert!(state.country.is_empty() && state.wishlist.is_none());
        assert!(state.cart.is_none() && state.apps.is_none());
        assert!(state.achievements.is_empty() && state.ignored_apps.is_empty() && state.followed_apps.is_empty());
    }

    #[test]
    fn w30_home_activity_state_retires_roster_and_transport_and_same_login_tickets(){
        use crate::hub::{HomeActivityTicket,Request,Response};
        let mut state=State::default();
        let login=Event::LoggedIn{steam_id:7,account:"fixture".into()};
        state.apply(&Event::Link(crate::Link::Reconnecting{attempt:1,retry_in:0}));
        state.apply(&login);
        // Production reconnect publishes LaunchEpoch before Link::Online.
        state.apply(&Event::LaunchEpoch{owner:7,epoch:11});
        assert!(state.hub.begin_home_activity(7,11,"english",false).is_none());
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::Friends(vec![(8,Relationship::Friend)]));
        let begin=|s:&mut State|{
            let Request::ScopedHomeActivity(ticket)=s.hub.begin_home_activity(7,s.launch_epoch,"english",false).unwrap()
                else{panic!("scoped Home activity")};
            ticket
        };
        let answer=|ticket:&HomeActivityTicket|Event::Hub(Response::ScopedHomeActivity{
            ticket:ticket.clone(),result:Ok(crate::feed::Feed{posts:vec![
                crate::feed::Post{author:8,text:"fixture friend".into(),..Default::default()},
                crate::feed::Post{author:9,text:"fixture not friend".into(),..Default::default()},
            ],next:0})});
        state.apply(&Event::Hub(Response::HomeActivity{owner:7,language:"english".into(),result:Ok(Default::default())}));
        assert!(state.hub.home_activity(7,"english").is_none(),"unscoped live event");
        let first=begin(&mut state);
        state.apply(&answer(&first));
        let feed=state.hub.home_activity(7,"english").unwrap().as_ref().unwrap();
        assert_eq!(feed.posts.iter().map(|p|p.author).collect::<Vec<_>>(),vec![8]);
        state.apply(&Event::Friends(vec![(8,Relationship::Friend),(10,Relationship::Friend)]));
        assert!(state.hub.home_activity(7,"english").is_none());
        let old_roster=begin(&mut state);
        state.apply(&Event::Blocked{steam_id:8,result:Ok(true)});
        state.apply(&answer(&old_roster));
        assert!(state.hub.home_activity(7,"english").is_none());
        let pending=begin(&mut state);
        state.apply(&answer(&pending));
        assert!(state.hub.home_activity(7,"english").unwrap().as_ref().unwrap().posts.is_empty());
        state.apply(&Event::Friends(vec![(8,Relationship::Friend)]));
        let before_disconnect=begin(&mut state);
        state.apply(&Event::Link(crate::Link::Reconnecting{attempt:1,retry_in:0}));
        state.apply(&answer(&before_disconnect));
        assert!(state.hub.home_activity(7,"english").is_none());
        state.apply(&Event::Link(crate::Link::Online));
        assert!(state.hub.begin_home_activity(7,11,"english",false).is_none());
        state.apply(&login);
        assert!(state.hub.begin_home_activity(7,11,"english",false).is_none());
        state.apply(&Event::LaunchEpoch{owner:7,epoch:12});
        let new_login=begin(&mut state);
        state.apply(&answer(&before_disconnect));
        assert!(state.hub.home_activity(7,"english").is_none());
        state.apply(&answer(&new_login));
        assert_eq!(state.hub.home_activity(7,"english").unwrap().as_ref().unwrap().posts.len(),1);
        state.apply(&Event::Link(crate::Link::Offline));
        assert!(state.hub.home_activity(7,"english").is_none());
    }

    #[test]
    fn m55r_comments_current_page_retry_visit_and_mutation_require_exact_source() {
        use crate::{Link, social::{CommentPageRead, next_comment_start}};

        fn session(state: &mut State, owner: SteamId, epoch: u64) {
            state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner, epoch });
            state.apply(&Event::Link(Link::Online));
        }
        fn start(state: &mut State, read: CommentPageRead) {
            state.apply(&Event::CommentPageStarted { read });
        }
        fn ok(state: &mut State, read: CommentPageRead, total: u32) {
            state.apply(&Event::CommentPageFinished { read, result: Ok(model::Comments { total, items: vec![] }) });
        }
        fn total(state: &State, read: CommentPageRead) -> Option<u32> {
            Some(state.comment_page(read)?.as_ref().ok()?.total)
        }
        let mut state = State::default();
        session(&mut state, 7, 10);
        let first = CommentPageRead::next(None, (7, 10), 42, 0);
        let old_write = crate::session::community_order();
        let older = CommentPageRead::next(Some(first), (7, 10), 42, 6);
        let retry = CommentPageRead::next(Some(older), (7, 10), 42, 6);
        let other = CommentPageRead::next(None, (7, 10), 43, 0);
        for read in [first, older, retry, other] { start(&mut state, read); }
        ok(&mut state, retry, 22);
        ok(&mut state, first, 99);
        state.apply(&Event::CommentPageFinished { read: older, result: Err("old error".into()) });
        state.apply(&Event::ProfileCommentsChanged { owner: 7, epoch: 10, subject: 42, order: old_write });
        ok(&mut state, other, 17);
        assert_eq!(total(&state, retry), Some(22));
        assert_eq!(total(&state, other), Some(17));
        assert!(state.comment_page(first).is_none() && state.comment_page(older).is_none());
        assert!(!state.comment_page_needs_refresh(retry));

        let actual_write = crate::session::community_order();
        state.apply(&Event::ProfileCommentsChanged { owner: 7, epoch: 10, subject: 42, order: actual_write });
        assert_eq!(next_comment_start(&state, retry), Some(6));
        assert_eq!(total(&state, other), Some(17));
        assert!(state.comment_page(retry).is_none());

        let fresh = CommentPageRead::next(Some(retry), (7, 10), 42, 6);
        let return_visit = CommentPageRead::next(None, (7, 10), 42, 0);
        start(&mut state, fresh);
        start(&mut state, return_visit);
        ok(&mut state, fresh, 3);
        assert_eq!(next_comment_start(&state, fresh), Some(0));
        assert!(state.comment_page(return_visit).is_none(), "do not borrow a previous visit's terminal");
        ok(&mut state, return_visit, 3);
        assert_eq!(total(&state, return_visit), Some(3));

        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
        assert!(state.comment_page(return_visit).is_none());
        session(&mut state, 7, 11);
        start(&mut state, return_visit);
        ok(&mut state, return_visit, 100);
        assert!(state.comment_page(return_visit).is_none());
        let current = CommentPageRead::next(None, (7, 11), 42, 0);
        start(&mut state, current);
        ok(&mut state, current, 6);
        assert_eq!(total(&state, current), Some(6));
        session(&mut state, 8, 12);
        assert!(state.comment_page(current).is_none());
    }

    #[test]
    fn community_state_survives_reconnect_but_not_viewer_change() {
        let mut state = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        state.apply(&login(1));
        state.apply(&Event::Hub(crate::hub::Response::Activity { start: 0, result: Ok(Default::default()) }));
        state.apply(&Event::Hub(crate::hub::Response::Guide { file_id: 4, language: "english".into(), result: Err("private".into()) }));
        state.apply(&Event::Comments { steam_id: 7, result: Err("private".into()) });
        state.apply(&login(1));
        assert!(state.hub.activity.contains_key(&0) && state.hub.guides.contains_key(&4));
        assert!(state.comments.contains_key(&7));
        state.apply(&login(2));
        assert!(!state.hub.activity.contains_key(&0) && !state.hub.guides.contains_key(&4));
        assert!(!state.comments.contains_key(&7));
    }

    #[test]
    fn invitations_and_partial_updates_do_not_create_members() {
        let mut s = State::default();
        s.chat_groups.insert(9, ChatGroup { id: 9, ..Default::default() });
        let change = |change| Event::GroupMemberChanged {
            group_id: 9,
            member: model::ChatGroupMember { steam_id: 8, account_id: 8, rank: 20, state: 2, ..Default::default() },
            change,
        };
        for kind in [0, 4, 8, 9, 7, 12] {
            s.apply(&change(kind));
        }
        assert!(s.chat_groups[&9].members.is_empty());
        s.apply(&change(1));
        s.apply(&change(1));
        assert_eq!(s.chat_groups[&9].members.len(), 1);
        s.apply(&change(2));
        s.apply(&change(7));
        assert!(s.chat_groups[&9].members.is_empty());
        assert_eq!(s.chat_groups[&9].active_member_count, 0);
    }


    mod m49w_member_search_turn_tests {
        use super::*;

        fn group(id: GroupChatId, time_joined: u32) -> ChatGroup {
            ChatGroup { id, time_joined, my_rank: 50,
                rooms: vec![ChatRoomChannel { id: 71, ..Default::default() }],
                ..Default::default()
            }
        }

        fn search(s: &mut State, group_id: GroupChatId, steam_id: u64) {
            s.apply(&Event::GroupMemberSearch { group_id, results: vec![
                Persona { steam_id, ..Default::default() }
            ] });
        }

        #[test]
        fn m49w_authoritative_roster_omission_does_not_reuse_visible_search() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![group(7, 100), group(8, 100)]));
            search(&mut s, 7, 11);
            search(&mut s, 8, 81);
            s.apply(&Event::ChatGroups(vec![group(8, 100)]));
            s.apply(&Event::ChatGroups(vec![group(7, 200), group(8, 100)]));
            assert!(!s.group_member_search.contains_key(&7));
            assert_eq!(s.group_member_search[&8][0].steam_id, 81);
        }

        #[test]
        fn m49w_roster_rotated_membership_does_not_borrow_old_search() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![group(7, 100)]));
            search(&mut s, 7, 11);
            s.apply(&Event::ChatGroups(vec![group(7, 200)]));
            assert!(!s.group_member_search.contains_key(&7));
            search(&mut s, 7, 21);
            assert_eq!(s.group_member_search[&7][0].steam_id, 21);
        }

        #[test]
        fn m49w_detail_rotation_clears_only_the_changed_membership() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![group(7, 100), group(8, 100)]));
            search(&mut s, 7, 11);
            search(&mut s, 8, 81);
            s.apply(&Event::ChatGroupUpdated(group(7, 0)));
            assert_eq!(s.group_member_search[&7][0].steam_id, 11);
            s.apply(&Event::ChatGroupUpdated(group(7, 200)));
            assert!(!s.group_member_search.contains_key(&7));
            assert_eq!(s.group_member_search[&8][0].steam_id, 81);
        }

        #[test]
        fn m49w_late_search_after_leave_cannot_reappear_on_rejoin() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![group(7, 100)]));
            search(&mut s, 7, 11);
            s.apply(&Event::ChatGroupRemoved(7));
            assert!(!s.group_member_search.contains_key(&7));
            search(&mut s, 7, 11);
            s.apply(&Event::ChatGroups(vec![group(7, 200)]));
            assert!(!s.group_member_search.contains_key(&7));
        }

        #[test]
        fn m49w_same_membership_retains_current_search_across_get_my() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![group(7, 100)]));
            search(&mut s, 7, 11);
            s.apply(&Event::ChatGroups(vec![group(7, 100)]));
            assert_eq!(s.group_member_search[&7][0].steam_id, 11);
        }
    }

    mod m48k_join_change_tests {
        use super::*;

        fn summary(id: GroupChatId, joined: u32) -> ChatGroup {
            ChatGroup { id, time_joined: joined, ..Default::default() }
        }

        fn loaded(id: GroupChatId, joined: u32, account: u32) -> ChatGroup {
            ChatGroup {
                members: vec![model::ChatGroupMember {
                    steam_id: model::account_to_steam_id(account),
                    account_id: account,
                    rank: 20,
                    state: 2,
                    ..Default::default()
                }],
                top_members: vec![model::account_to_steam_id(account)],
                active_member_count: 501,
                full_loaded: true,
                virtualized_members: true,
                my_rank: 50,
                my_role_ids: vec![17],
                default_role_id: 17,
                role_actions: vec![model::ChatRoleActions {
                    role_id: 17, can_view_history: true, ..Default::default()
                }],
                default_chat_id: 71,
                rooms: vec![ChatRoomChannel { id: 71, ..Default::default() }],
                ..summary(id, joined)
            }
        }

        fn assert_empty_turn(group: &ChatGroup, joined: u32) {
            assert_eq!(group.time_joined, joined);
            assert!(group.members.is_empty());
            assert!(group.top_members.is_empty());
            assert_eq!(group.active_member_count, 0);
            assert!(!group.full_loaded && !group.virtualized_members);
            assert!(group.my_role_ids.is_empty() && group.role_actions.is_empty());
            assert_eq!((group.my_rank, group.default_role_id), (0, 0));
            assert!(group.rooms.is_empty());
            assert_eq!(group.default_chat_id, 0);
        }

        #[test]
        fn m48k_snapshot_rotates_only_the_changed_membership() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![loaded(7, 100, 11), loaded(8, 900, 81)]));
            s.apply(&Event::ChatGroups(vec![summary(7, 100), summary(8, 900)]));
            assert_eq!(s.chat_groups[&7].members[0].account_id, 11);
            assert!(s.chat_groups[&7].full_loaded && s.chat_groups[&7].virtualized_members);
            s.apply(&Event::ChatGroups(vec![summary(7, 200), summary(8, 900)]));
            assert_empty_turn(&s.chat_groups[&7], 200);
            assert_eq!(s.chat_groups[&8].members[0].account_id, 81);
            assert_eq!(s.chat_groups[&8].active_member_count, 501);
        }

        #[test]
        fn m48k_incremental_omission_preserves_the_turn_but_verified_rejoin_does_not() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![loaded(7, 100, 11)]));
            for joined in [0, 100] {
                s.apply(&Event::ChatGroupUpdated(summary(7, joined)));
                assert_eq!(s.chat_groups[&7].time_joined, 100);
                assert_eq!(s.chat_groups[&7].members[0].account_id, 11);
                assert_eq!(s.chat_groups[&7].top_members, vec![model::account_to_steam_id(11)]);
            }
            // Permissions/roster from the old presentation may not be used
            // to fill a verified row from a different membership.
            s.apply(&Event::ChatGroupUpdated(summary(7, 200)));
            assert_empty_turn(&s.chat_groups[&7], 200);
            s.apply(&Event::ChatGroupUpdated(loaded(7, 200, 21)));
            assert_eq!(s.chat_groups[&7].members[0].account_id, 21);
            s.apply(&Event::ChatGroups(vec![summary(7, 200)]));
            assert_eq!(s.chat_groups[&7].members[0].account_id, 21);
        }

        #[test]
        fn m48k_confirming_preview_uses_only_fresh_rows() {
            let mut s = State::default();
            s.apply(&Event::ChatGroupUpdated(loaded(7, 0, 11)));
            let row = model::ChatGroupMember {
                steam_id: model::account_to_steam_id(21), account_id: 21, ..Default::default()
            };
            s.apply(&Event::ChatGroupUpdated(ChatGroup {
                members: vec![row], full_loaded: true, ..summary(7, 201)
            }));
            let g = &s.chat_groups[&7];
            assert_eq!((g.time_joined, g.members.len(), g.members[0].account_id), (201, 1, 21));
            assert!(g.top_members.is_empty());
            assert!(g.full_loaded && !g.virtualized_members);
            assert_eq!((g.active_member_count, g.my_rank), (0, 0));
        }

        #[test]
        fn m48k_empty_authoritative_roster_has_no_fallback_on_reappearance() {
            let mut s = State::default();
            s.apply(&Event::ChatGroups(vec![loaded(7, 100, 11)]));
            s.apply(&Event::GroupMembersUpdated {
                group_id: 7, members: vec![], total: Some(0), virtualized: false
            });
            assert!(s.chat_groups[&7].members.is_empty());
            assert_eq!(s.chat_groups[&7].active_member_count, 0);
            s.apply(&Event::ChatGroups(vec![]));
            assert!(s.chat_groups.is_empty());
            s.apply(&Event::ChatGroups(vec![summary(7, 100)]));
            assert_empty_turn(&s.chat_groups[&7], 100);
        }
    }

    fn joined_history_room(id: GroupChatId, room: ChatRoomId, joined: u32) -> ChatGroup {
        ChatGroup { id, my_rank: 20, time_joined: joined, default_role_id: 7,
            role_actions: vec![model::ChatRoleActions { role_id: 7, can_view_history: true, ..Default::default() }],
            rooms: vec![ChatRoomChannel { id: room, ..Default::default() }], ..Default::default() }
    }

    #[test]
    fn w52_deleted_room_or_permission_loss_never_recreates_cached_pages() {
        let mut s = State { steam_id: 11, ..Default::default() };
        let row = |time| GroupMessage { group_id: 8, chat_id: 9, from: 12, time, ordinal: 1,
            text: "synthetic".into(), invite: None, group_invite: None, deleted: false,
            server_msg: None, reactions: vec![], mentioned_me: false, media: vec![] };
        let page = |time| Event::GroupHistory { group_id: 8, chat_id: 9, prepend: false,
            more: true, messages: vec![row(time)] };
        let empty = |s: &State| s.group_messages.get(&(8, 9)).is_none()
            && !s.group_history_frontiers.contains_key(&(8, 9)) && !s.group_more_history.contains_key(&(8, 9));
        let g = joined_history_room(8, 9, 10);
        s.apply(&Event::ChatGroups(vec![g.clone()]));
        s.apply(&page(9)); // real history may legitimately predate this join
        assert_eq!(s.group_messages.get(&(8, 9)).unwrap().len(), 1);
        s.apply(&Event::GroupRoomsChanged { group_id: 8, default_chat_id: 0, rooms: vec![] });
        s.apply(&page(11));
        s.apply(&Event::GroupMessage(row(11)));
        assert!(empty(&s));
        // An empty authoritative snapshot cannot get the old room back from
        // the presentation merge's fallback to previous display metadata.
        s.apply(&Event::ChatGroups(vec![g.clone()]));
        let mut gone = g.clone();
        gone.rooms.clear();
        s.apply(&Event::ChatGroups(vec![gone]));
        s.apply(&page(11));
        assert!(empty(&s));
        s.apply(&Event::ChatGroupRemoved(8));
        s.apply(&Event::GroupHeaderUpdated(g.clone()));
        s.apply(&page(12));
        assert!(!s.chat_groups.contains_key(&8) && empty(&s));
        let next = joined_history_room(8, 9, 20);
        s.apply(&Event::ChatGroups(vec![next.clone()]));
        s.apply(&Event::GroupMessage(row(12))); // old live message after rejoin
        assert!(empty(&s));
        s.apply(&Event::GroupMessage(row(21)));
        s.apply(&page(22));
        assert_eq!(s.group_messages.get(&(8, 9)).unwrap().len(), 2);
        let mut denied = next;
        denied.role_actions[0].can_chat = true;
        denied.role_actions[0].can_view_history = false;
        s.apply(&Event::GroupHeaderUpdated(denied));
        s.apply(&page(23));
        assert!(empty(&s));
    }

    #[test]
    fn reconnect_preserves_chat_but_changed_identity_evicts_it() {
        let mut s = State::default();
        let login = |id| Event::LoggedIn { steam_id: id, account: String::new() };
        s.apply(&Event::Link(crate::Link::Offline));
        s.apply(&login(11));
        s.apply(&Event::ChatGroups(vec![joined_history_room(8, 9, 1)]));
        assert_eq!(s.link, crate::Link::Offline);
        s.apply(&Event::Message(model::ChatMessage {
            friend: 12, from: 12, time: 1, text: "sample".into(),
            invite: None, group_invite: None, media: vec![],
        }));
        s.apply(&Event::Message(model::ChatMessage {
            friend: 12, from: 11, time: 2, text: "own".into(),
            invite: None, group_invite: None, media: vec![],
        }));
        s.apply(&Event::GroupHistory { group_id: 8, chat_id: 9, prepend: false, more: true, messages: vec![GroupMessage {
            group_id: 8, chat_id: 9, from: 12, text: "room".into(), time: 1, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        }] });
        s.notifications = Some(Default::default());
        s.cloud_pending.insert(3);
        s.apply(&Event::Link(crate::Link::Reconnecting { attempt: 1, retry_in: 0 }));
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&login(11));
        // Empty history replies arriving after reconnect must preserve the live tail.
        s.apply(&Event::History { friend: 12, messages: vec![] });
        s.apply(&Event::GroupHistory { group_id: 8, chat_id: 9, prepend: false, more: true, messages: vec![] });
        assert_eq!(s.chats.get(&12).unwrap()[0].text, "sample");
        assert_eq!(s.chats.get(&12).unwrap()[1].text, "own");
        assert_eq!(s.group_messages.get(&(8, 9)).unwrap()[0].text, "room");
        assert_eq!(s.unread.get(&12), Some(&1));
        assert!(s.notifications.is_some() && s.cloud_pending.contains(&3));
        s.apply(&login(22));
        assert!(s.chats.get(&12).is_none() && s.unread.is_empty());
        assert!(s.group_messages.get(&(8, 9)).is_none() && s.group_more_history.is_empty());
        assert!(s.notifications.is_none() && s.cloud_pending.is_empty());
    }

    #[test]
    fn w40_recent_room_pages_do_not_replace_older_pages_or_local_deliveries() {
        let mut s = State { steam_id: 11, ..Default::default() };
        s.apply(&Event::ChatGroups(vec![joined_history_room(8, 9, 1)]));
        let message = |time, ordinal, from, text: &str| GroupMessage {
            group_id: 8, chat_id: 9, from, time, ordinal, text: text.into(),
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        let page = |prepend, more, messages| Event::GroupHistory {
            group_id: 8, chat_id: 9, prepend, more, messages,
        };
        let room = (8, 9);
        // A locally accepted send precedes the newest item in the recent page,
        // but isn't in that server reply. Its older timestamp is not a deletion.
        s.apply(&Event::GroupMessage(message(35, 0, 11, "local")));
        s.apply(&page(true, false, vec![message(10, 1, 12, "older"), message(20, 1, 12, "before")]));
        s.apply(&Event::GroupMessageDeleted { group_id: 8, chat_id: 9, messages: vec![(20, 1)] });
        s.apply(&page(false, true, vec![message(20, 1, 12, "before"), message(40, 1, 12, "recent")]));
        assert_eq!(s.group_more_history.get(&room), Some(&false));
        let rows = s.group_messages.get(&room).unwrap();
        assert_eq!(rows.iter().map(|m| m.time).collect::<Vec<_>>(), vec![10, 20, 35, 40]);
        assert!(rows[1].deleted);
        s.apply(&page(false, true, vec![message(35, 3, 11, "local"), message(60, 1, 12, "new login")]));
        s.apply(&page(false, true, vec![]));
        let rows = s.group_messages.get(&room).unwrap();
        assert_eq!(rows.iter().map(|m| (m.time, m.ordinal)).collect::<Vec<_>>(),
            vec![(10, 1), (20, 1), (35, 3), (40, 1), (60, 1)]);
        assert_eq!(s.group_more_history.get(&room), Some(&false));
        s.apply(&Event::ChatGroupRemoved(8));
        assert!(s.group_history_frontiers.is_empty() && s.group_more_history.is_empty());
    }

    #[test]
    fn group_unread_ack_reactions_and_deletes() {
        let mut s = State::default();
        let me = 76561197960265729;
        let friend = 76561197960265730;
        s.apply(&Event::LoggedIn { steam_id: me, account: "me".into() });
        s.apply(&Event::ChatGroups(vec![ChatGroup {
            id: 100,
            name: "Squad".into(),
            default_chat_id: 1,
            rooms: vec![ChatRoomChannel { id: 1, name: "general".into(), time_last_ack: 10, ..Default::default() }],
            ..Default::default()
        }]));

        let msg = GroupMessage {
            group_id: 100,
            chat_id: 1,
            from: friend,
            text: "hi squad".into(),
            time: 50,
            ordinal: 1,
            invite: None,
            group_invite: None,
            deleted: false,
            server_msg: None,
            reactions: Vec::new(),
            mentioned_me: false,
            media: Vec::new(),
        };
        s.apply(&Event::GroupMessage(msg.clone()));
        // Duplicate delivery is ignored.
        s.apply(&Event::GroupMessage(msg));
        assert_eq!(s.group_messages.get(&(100, 1)).unwrap().len(), 1);
        assert_eq!(s.total_unread(), 1);

        // Reaction add / remove toggles count & reacted state.
        s.apply(&Event::GroupMessageReaction {
            group_id: 100,
            chat_id: 1,
            timestamp: 50,
            ordinal: 1,
            reaction_type: 1,
            reaction: ":thumbsup:".into(),
            reactor: me,
            is_add: true,
        });
        let r = &s.group_messages.get(&(100, 1)).unwrap()[0].reactions[0];
        assert_eq!((r.count, r.reacted), (1, true));

        // Ack clears unread.
        assert_eq!(s.mark_group_read(100, 1), Some(50));
        assert_eq!(s.total_unread(), 0);

        // Delete marks message deleted.
        s.apply(&Event::GroupMessageDeleted { group_id: 100, chat_id: 1, messages: vec![(50, 1)] });
        assert!(s.group_messages.get(&(100, 1)).unwrap()[0].deleted);
    }

    #[test]
    fn group_replays_and_late_receipts_do_not_displace_newer_activity() {
        let mut s = State::default();
        s.steam_id = 1;
        let group = joined_history_room(100, 1, 1);
        s.apply(&Event::ChatGroups(vec![group.clone()]));
        let message = |from, time, ordinal, text: &str| Event::GroupMessage(GroupMessage {
            group_id: 100, chat_id: 1, from, time, ordinal, text: text.into(), invite: None,
            group_invite: None, deleted: false, server_msg: None, reactions: Vec::new(),
            mentioned_me: false, media: Vec::new(),
        });
        let ack = |timestamp| Event::GroupAck { group_id: 100, chat_id: 1, timestamp };
        for time in 20..=31 {
            s.apply(&message(2, time, 1, "new"));
        }
        s.apply(&message(2, 20, 1, "new"));
        s.apply(&message(1, 19, 1, "late"));
        s.apply(&message(1, 31, 0, "same second"));
        s.apply(&ack(18));
        s.apply(&ack(17));
        s.apply(&message(3, 16, 1, "already read"));
        s.apply(&Event::ChatGroups(vec![group]));
        let ch = s.chat_groups[&100].channel(1).unwrap();
        assert_eq!((ch.time_last_message, ch.last_message.as_str()), (31, "new"));
        assert_eq!(ch.accountid_last_message, steam_id_to_account(2));
        assert_eq!((ch.time_last_ack, ch.unread), (18, 12));
        let rows = s.group_messages.get(&(100, 1)).unwrap();
        assert_eq!(rows.len(), 15);
        assert!(rows.windows(2).all(|w| (w[0].time, w[0].ordinal) < (w[1].time, w[1].ordinal)));
        s.apply(&ack(31));
        assert_eq!(s.total_unread(), 0);
        s.apply(&message(2, 31, 2, "next"));
        s.apply(&ack(31));
        assert_eq!(s.total_unread(), 1);
        s.apply(&message(1, 31, 3, "reply"));
        assert_eq!(s.total_unread(), 0);
    }

    #[test]
    fn zero_ordinal_repeats_keep_distinct_seconds_and_payloads() {
        let mut s = State::default();
        s.apply(&Event::ChatGroups(vec![joined_history_room(100, 1, 1)]));
        for (time, ordinal, text) in [(20, 0, "a"), (20, 0, "a"), (21, 0, "a"), (21, 0, "b"), (21, 1, "b")] {
            s.apply(&Event::GroupMessage(GroupMessage {
                group_id: 100, chat_id: 1, from: 2, time, ordinal, text: text.into(), invite: None,
                group_invite: None, deleted: false, server_msg: None, reactions: Vec::new(),
                mentioned_me: false, media: Vec::new(),
            }));
        }
        assert_eq!(s.group_messages.get(&(100, 1)).unwrap().len(), 4);
    }

    #[test]
    fn own_zero_ordinal_echo_can_arrive_in_either_order() {
        for order in [[(10, 0), (14, 3)], [(14, 3), (10, 0)]] {
            let mut s = State::default();
            s.steam_id = 1;
            s.apply(&Event::ChatGroups(vec![joined_history_room(100, 1, 1)]));
            for (time, ordinal) in order.into_iter().chain([(19, 0)]) {
                s.apply(&Event::GroupMessage(GroupMessage {
                    group_id: 100, chat_id: 1, from: 1, time, ordinal, text: "echo".into(),
                    invite: None, group_invite: None, deleted: false, server_msg: None,
                    reactions: Vec::new(), mentioned_me: false, media: Vec::new(),
                }));
            }
            assert_eq!(s.group_messages.get(&(100, 1)).unwrap().len(), 2);
        }
    }

    #[test]
    fn tracks_storage_move_backup_and_restore_progress() {
        let mut s = State::default();
        s.apply(&Event::MoveProgress { app_id: 620, done_bytes: 50, total_bytes: 100 });
        assert_eq!(s.moving.get(&620).unwrap().fraction(), 0.5);
        s.apply(&Event::MoveFinished { app_id: 620, result: Err("cancelled".into()) });
        assert!(s.moving.is_empty());

        s.apply(&Event::BackupProgress { app_id: 440, done_bytes: 25, total_bytes: 100 });
        assert_eq!(s.backing_up.get(&440).unwrap().fraction(), 0.25);
        s.apply(&Event::BackupFinished { app_id: 440, result: Err("cancelled".into()) });
        assert!(s.backing_up.is_empty());

        s.apply(&Event::RestoreProgress { app_id: 730, name: "CS2".into(), done_bytes: 80, total_bytes: 100 });
        let r = s.restoring.as_ref().unwrap();
        assert_eq!(r.app_id, 730);
        assert_eq!(r.name, "CS2");
        assert_eq!(r.fraction(), 0.8);
        s.apply(&Event::RestoreFinished { result: Err("cancelled".into()) });
        assert!(s.restoring.is_none());
    }

    #[test]
    fn own_persona_stays_in_game_while_playing() {
        let mut s = State { steam_id: 7, ..Default::default() };
        s.apply(&Event::GameStarted { app_id: 730 });
        // Steam echoes our persona without the game.
        s.apply(&Event::Personas(vec![Persona { steam_id: 7, state: model::PersonaState::Online, ..Default::default() }]));
        assert_eq!(s.me().unwrap().game_app_id, Some(730));
        // Friends are taken as Steam sends them.
        s.apply(&Event::Personas(vec![Persona { steam_id: 8, ..Default::default() }]));
        assert!(!s.persona(8).in_game());
        // Once the game closes, a later echo shows plain Online again.
        s.apply(&Event::GameStopped { app_id: 730 });
        s.apply(&Event::Personas(vec![Persona { steam_id: 7, ..Default::default() }]));
        assert!(!s.me().unwrap().in_game());
    }

    #[test]
    fn w177_explicit_logoff_clears_playing_card_without_erasing_partial_updates() {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 1, epoch: 10 });
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::Friends(vec![(2, Relationship::Friend)]));
        state.apply(&Event::FriendRequestRoster(crate::session::fixture_library_friend_roster(
            1, 10, 1, &state.friends)));
        state.apply(&Event::LibraryFriendPresence { owner: 1, epoch: 10,
            deltas: vec![LibraryFriendPresenceDelta { peer: 2,
                status: Some(Some(PersonaState::Online)), game: LibraryFriendGameDelta::Known(Some(9)) }] });
        for (advertised, new_state, expected) in [
            (None, PersonaState::Online, true),
            (Some(1), PersonaState::Online, true),
            (Some(0), PersonaState::Offline, false),
            (Some(7), PersonaState::Invisible, false),
        ] {
            let mut p = Persona { steam_id: 2, name: "Fixture friend".into(), state: new_state, game_app_id: Some(9),
                game_name: Some("fixture".into()), broadcasting: true, ..Default::default() };
            clear_explicit_hidden_game(&mut p, advertised);
            state.apply(&Event::Personas(vec![p]));
            state.apply(&Event::LibraryFriendPresence { owner: 1, epoch: 10,
                deltas: vec![LibraryFriendPresenceDelta { peer: 2,
                    status: advertised.map(|raw| Some(PersonaState::from_u32(raw))),
                    game: LibraryFriendGameDelta::Known(Some(9)) }] });
            assert_eq!(state.friend_list()[0].in_game(), expected);
            assert_eq!(state.friends_playing(9).len(), usize::from(expected));
            assert_eq!(state.online_friend_count(), usize::from(expected));
        }
    }

    #[test]
    fn w52_library_presence_frame_batch_retires_old_app_without_leaking_members() {
        use LibraryFriendGameDelta as G;
        use PersonaState::{Online, Away, Invisible};
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 1, epoch: 10 });
        s.apply(&Event::Link(crate::Link::Online));
        let roster: Vec<_> = (2..=513).map(|id| (id, Relationship::Friend)).collect();
        s.apply(&Event::Friends(roster));
        s.apply(&Event::FriendRequestRoster(crate::session::fixture_library_friend_roster(1,10,1,&s.friends)));
        let names = |id, name: &str| Persona { steam_id: id, name: name.into(), state: Online, ..Default::default() };
        s.apply(&Event::Personas((2..=513).map(|id| names(id, "Fixture")).collect()));
        let packet = |deltas| Event::LibraryFriendPresence { owner: 1, epoch: 10, deltas };
        let row = |peer, status, game| LibraryFriendPresenceDelta { peer, status: Some(Some(status)), game };
        let batch = packet((2..=513).map(|peer| row(peer, Online,
            G::Known((peer <= 4).then_some(9)))).collect());
        s.apply(&batch);
        let stamp = s.library_friend_playing_stamp();
        s.apply(&batch);
        s.apply(&packet(vec![row(2, Away, G::Unchanged)]));
        assert_eq!(stamp, s.library_friend_playing_stamp());
        assert_eq!(s.library_friend_apps[&9].len(), 3); // 3 candidates, not 512 peers per detail query.
        assert_eq!(s.friends_playing(9).len(), 3);
        let tally = s.library_friend_playing_counts().unwrap();
        for app in 1..=8192 { assert_eq!(tally.count(app), Some(if app == 9 { 3 } else { 0 })); }
        // Same FIFO frame: A -> B -> C for one peer, hide another, keep the third.
        s.apply(&packet(vec![row(2, Online, G::Known(Some(10))), row(3, Invisible, G::Known(Some(9))),
            row(2, Online, G::Known(Some(11)))]));
        assert_eq!(s.friends_playing(9)[0].steam_id, 4);
        assert!(!s.library_friend_apps.contains_key(&10));
        assert_eq!(s.friends_playing(11)[0].steam_id, 2);
        assert_eq!(s.library_friend_playing_counts().unwrap().count(9), Some(1));
        // Name validity gates counts, while a nonblank rename is display data only.
        let before_name = s.library_friend_playing_stamp();
        s.apply(&Event::Personas(vec![names(2, "Renamed")]));
        assert_eq!(before_name, s.library_friend_playing_stamp());
        assert_eq!(s.friends_playing(11)[0].name, "Renamed");
        s.apply(&Event::Personas(vec![names(2, "")]));
        assert_ne!(before_name, s.library_friend_playing_stamp());
        assert!(s.friends_playing(11).is_empty());
        assert_eq!(s.library_friend_playing_counts().unwrap().count(11), None);
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.library_friend_apps.is_empty());
        assert!(s.friends_playing(9).is_empty());
        assert!(s.library_friend_playing_counts().is_none());
    }

    #[test]
    fn w52_library_friends_playing_requires_current_cm_and_roster_for_sort_and_detail() {
        use LibraryFriendGameDelta as G;
        use PersonaState::*;
        let mut s = State::default();
        let login = |owner| Event::LoggedIn { steam_id: owner, account: "fixture".into() };
        let actor = |owner, epoch, peer, status, game| Event::LibraryFriendPresence {
            owner, epoch, deltas: vec![LibraryFriendPresenceDelta { peer, status, game }],
        };
        let raw = |peer, status, app| Event::Personas(vec![Persona {
            steam_id: peer, name: "Same name".into(), state: status, game_app_id: app, ..Default::default()
        }]);
        s.apply(&login(1));
        s.apply(&Event::LaunchEpoch { owner: 1, epoch: 10 });
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::Friends(vec![(2, Relationship::Friend), (3, Relationship::Friend),
            (4, Relationship::Blocked), (1, Relationship::Friend)]));
        s.apply(&raw(2, Online, Some(9)));
        s.apply(&raw(3, Online, Some(9)));
        assert!(s.library_friend_playing_counts().is_none());
        assert!(s.friends_playing(9).is_empty());
        let roster = crate::session::fixture_library_friend_roster(1, 10, 1, &s.friends);
        s.apply(&Event::FriendRequestRoster(roster));
        assert_eq!(s.library_friend_playing_counts().unwrap().count(9), None);
        let stamp = s.library_friend_playing_stamp();
        s.apply(&actor(2, 10, 2, Some(Some(Online)), G::Known(Some(9))));
        s.apply(&actor(1, 9, 2, Some(Some(Online)), G::Known(Some(9))));
        assert_eq!(s.library_friend_playing_stamp(), stamp);
        s.apply(&actor(1, 10, 2, Some(Some(Online)), G::Known(Some(9))));
        s.apply(&actor(1, 10, 4, Some(Some(Online)), G::Known(Some(9))));
        assert_ne!(s.library_friend_playing_stamp(), stamp);
        assert_eq!(s.library_friend_playing_counts().unwrap().count(9), Some(1));
        assert_eq!(s.library_friend_playing_counts().unwrap().count(7), None);
        assert_eq!(s.friends_playing(9).iter().map(|p| p.steam_id).collect::<Vec<_>>(), [2]);
        s.apply(&actor(1, 10, 3, Some(Some(Online)), G::Known(Some(9))));
        assert_eq!(s.friends_playing(9).iter().map(|p| p.steam_id).collect::<Vec<_>>(), [2,3]);
        assert_eq!(s.library_friend_playing_counts().unwrap().count(9), Some(2));
        assert_eq!(s.library_friend_playing_counts().unwrap().count(7), Some(0));
        // A privacy hide wins even if a malformed packet still claims a game.
        s.apply(&actor(1, 10, 2, Some(Some(Invisible)), G::Known(Some(9))));
        assert_eq!(s.library_friend_playing_counts().unwrap().count(9), Some(1));
        s.apply(&actor(1, 10, 2, Some(Some(Online)), G::Unchanged));
        assert_eq!(s.library_friend_playing_counts().unwrap().count(7), None);
        // Actual visible non-Steam/zero game is not inferred from its name.
        s.apply(&actor(1, 10, 2, None, G::Known(None)));
        assert_eq!(s.library_friend_playing_counts().unwrap().count(7), Some(0));
        // A mis-keyed display persona cannot acquire a real playing card.
        s.personas.get_mut(&3).unwrap().steam_id = 30;
        assert!(s.friends_playing(9).is_empty());
        assert_eq!(s.library_friend_playing_counts().unwrap().count(9), None);
        s.apply(&raw(3, Online, Some(9)));
        // A withdrawn accepted relation cannot reuse old observed playing on ABA.
        s.apply(&Event::Friends(vec![(2, Relationship::Friend), (3, Relationship::Blocked)]));
        assert!(s.library_friend_playing_counts().is_none());
        s.apply(&Event::Friends(vec![(2, Relationship::Friend), (3, Relationship::Friend)]));
        s.apply(&Event::FriendRequestRoster(crate::session::fixture_library_friend_roster(1,10,2,&s.friends)));
        assert!(s.friends_playing(9).is_empty());
        s.apply(&actor(1,10,3,Some(Some(Away)),G::Known(Some(9))));
        assert_eq!(s.friends_playing(9).len(), 1);
        // Offline/hidden legacy rows may revoke but never rearm typed authority.
        s.apply(&raw(3, Offline, Some(9)));
        s.apply(&raw(3, Online, Some(9)));
        assert!(s.friends_playing(9).is_empty());
        s.apply(&actor(1,10,3,Some(Some(Online)),G::Known(Some(9))));
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.library_friend_playing_counts().is_none());
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&actor(1,10,3,Some(Some(Online)),G::Known(Some(9))));
        assert!(s.library_friend_playing_counts().is_none());
        s.apply(&login(1));
        s.apply(&Event::LaunchEpoch { owner: 1, epoch: 11 });
        s.apply(&Event::Friends(vec![(3,Relationship::Friend)]));
        s.apply(&Event::FriendRequestRoster(crate::session::fixture_library_friend_roster(1,11,1,&s.friends)));
        s.apply(&raw(3, Online, Some(9)));
        s.apply(&actor(1,10,3,Some(Some(Online)),G::Known(Some(9))));
        assert!(s.friends_playing(9).is_empty());
        s.apply(&actor(1,11,3,Some(Some(Online)),G::Known(Some(9))));
        assert_eq!(s.friends_playing(9).len(), 1);
        s.apply(&login(5));
        assert!(s.library_friend_playing_counts().is_none());
        assert!(s.friends_playing(9).is_empty());
    }

    #[test]
    fn w177_notifications_bell_does_not_count_chat_or_mark_anything_read() {
        let mut state = State::default();
        state.unread.insert(2, 7);
        assert_eq!(state.notification_badge(), 0);
        state.notifications = Some(model::Notifications { unread: 2, ..Default::default() });
        assert_eq!(state.notification_badge(), 2);
        assert_eq!(state.total_unread(), 7);
        assert_eq!(state.notifications.as_ref().unwrap().unread, 2);
    }

    #[test]
    fn own_persona_hides_game_while_invisible() {
        use model::PersonaState::{Invisible, Online};
        let mut s = State { steam_id: 7, ..Default::default() };
        s.apply(&Event::Personas(vec![Persona { steam_id: 7, state: Invisible, ..Default::default() }]));
        // Starting a game while invisible doesn't show it.
        s.apply(&Event::GameStarted { app_id: 730 });
        assert!(!s.me().unwrap().in_game());
        // Nor does an echo that carries the game.
        s.apply(&Event::Personas(vec![Persona {
            steam_id: 7,
            state: Invisible,
            game_app_id: Some(730),
            rich_status: Some("In a match".into()),
            ..Default::default()
        }]));
        let me = s.me().unwrap();
        assert!(!me.in_game());
        assert!(me.rich_status.is_none());
        // Going online again while still playing shows the game.
        s.apply(&Event::Personas(vec![Persona { steam_id: 7, state: Online, ..Default::default() }]));
        assert_eq!(s.me().unwrap().game_app_id, Some(730));
        // Going invisible mid-game hides it again.
        s.apply(&Event::Personas(vec![Persona { steam_id: 7, state: Invisible, game_app_id: Some(730), ..Default::default() }]));
        assert!(!s.me().unwrap().in_game());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_cancellation_never_stops_another_game_or_clears_a_new_title() {
        let mut state = State::default();
        state.apply(&Event::GameStarted { app_id: 1 });
        state.apply(&Event::GameLaunching { app_id: 2 });
        state.apply(&Event::LaunchCancelled { app_id: 2 });
        assert_eq!(state.playing, Some(1));
        assert_eq!(state.launching, None);
        state.apply(&Event::GameLaunching { app_id: 3 });
        state.apply(&Event::LaunchCancelled { app_id: 2 });
        assert_eq!(state.launching, Some(3));
        let scope = crate::LaunchScope {
            owner: 7, login_epoch: 1, app_id: 2, turn: 1, phase: crate::LaunchPhase::Prepare,
        };
        assert!(matches!(crate::Command::cancel_launch(scope), crate::Command::CancelLaunch { scope: armed } if armed == scope));
    }

    #[test]
    fn w20_cancel_scope_rejects_retries_relogin_and_terminal_launches() {
        use crate::{LaunchOutcome as O, LaunchPhase as P, LaunchScope};
        let a = LaunchScope { owner: 7, login_epoch: 4, app_id: 42, turn: 8, phase: P::Prepare };
        let b = LaunchScope { turn: 9, ..a };
        let mut s = State { phase: Phase::LoggedIn, steam_id: 7, launch_epoch: 4, ..State::default() };
        let event = |scope, outcome| Event::LaunchScoped { scope, outcome };
        s.apply(&event(a, O::Begun));
        s.apply(&event(LaunchScope { phase: P::Cloud, ..a }, O::Advanced));
        assert!(s.accepts_pending_launch_cancel(&a));
        s.apply(&event(b, O::Begun));
        assert!(!s.accepts_pending_launch_cancel(&a));
        s.apply(&event(LaunchScope { phase: P::Spawn, ..a }, O::Cancelled));
        assert_eq!(s.pending_launch_cancel_scope(42), Some(b));
        for other in [
            LaunchScope { owner: 9, ..b },
            LaunchScope { login_epoch: 3, ..b },
            LaunchScope { app_id: 43, ..b },
            LaunchScope { turn: 0, ..b },
        ] {
            assert!(!s.accepts_pending_launch_cancel(&other));
        }
        s.playing = Some(b.app_id);
        assert!(!s.accepts_pending_launch_cancel(&b));
        s.playing = None;
        s.apply(&event(LaunchScope { phase: P::Spawn, ..b }, O::Cancelled));
        assert!(!s.accepts_pending_launch_cancel(&b));
        assert_eq!(s.launch_outcome, Some(O::Cancelled));
        s.apply(&event(LaunchScope { phase: P::Spawn, ..b }, O::Started));
        assert_eq!(s.launch_outcome, Some(O::Cancelled));
    }

    #[test]
    fn tracks_game_launching_and_playing_transitions() {
        let mut s = State::default();
        s.apply(&Event::GameLaunching { app_id: 730 });
        assert_eq!(s.launching, Some(730));
        assert_eq!(s.playing, None);

        s.apply(&Event::GameStarted { app_id: 730 });
        assert_eq!(s.launching, None);
        assert_eq!(s.playing, Some(730));

        // Unrelated GameStopped does not clear active playing app.
        s.apply(&Event::GameStopped { app_id: 440 });
        assert_eq!(s.playing, Some(730));

        s.apply(&Event::GameStopped { app_id: 730 });
        assert_eq!(s.playing, None);

        // Generic Error does not own a launch.
        s.apply(&Event::GameLaunching { app_id: 570 });
        s.apply(&Event::Error("failed".into()));
        assert_eq!(s.launching, Some(570));

        // Anti-cheat warning pauses launch and clears launching state.
        s.apply(&Event::GameLaunching { app_id: 570 });
        s.apply(&Event::AntiCheatWarning {
            app_id: 570,
            install_dir: std::path::PathBuf::new(),
            args: crate::LaunchArgs::default(),
            skip_cloud: false,
        });
        assert_eq!(s.launching, None);
    }

    #[test]
    fn workshop_query_failure_leaves_global_launch_and_error_untouched() {
        let mut s = State::default();
        s.last_error = Some("previous global error".into());
        s.apply(&Event::GameLaunching { app_id: 730 });

        // Empty results remain valid success, not a failure marker.
        s.apply(&Event::WorkshopResults { request_id: 101, total: 0, items: Vec::new() });
        s.apply(&Event::WorkshopQueryFailed { request_id: 102, error: "timeout".into() });
        assert_eq!(s.launching, Some(730));
        assert_eq!(s.last_error.as_deref(), Some("previous global error"));

        s.apply(&Event::StoreError("unrelated operation failed".into()));
        assert_eq!(s.launching, Some(730));
    }

    #[test]
    fn w11_other_device_notification_is_not_family_or_local_playing() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::OtherDevicePlaying { owner: 8, epoch: 3, blocked: Some(true), app_id: Some(33) });
        assert_eq!(s.fresh_other_device_playing(), None);
        s.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: Some(true), app_id: Some(33) });
        assert_eq!(s.fresh_other_device_playing(), Some((true, Some(33))));
        assert!(s.playing.is_none() && s.family.is_none());
        s.apply(&Event::Link(crate::Link::Offline));
        assert_eq!(s.fresh_other_device_playing(), None);
    }

    #[test]
    fn w12_held_review_cancel_exactly_once_and_reconnect_retires_review() {
        use crate::{LaunchScope, LaunchPhase, LaunchOutcome, CloudChoiceTicket, CloudChoiceStatus};
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        s.apply(&Event::Link(crate::Link::Online));
        let hold = LaunchScope { owner: 7, login_epoch: 3, app_id: 42, turn: 1, phase: LaunchPhase::Cloud };
        let report = model::CloudReport { app_id: 42, review: Some(std::sync::Arc::new(())),
            conflicts: vec![model::CloudConflict { name: "synthetic".into(), local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 }], ..Default::default() };
        s.apply(&Event::LaunchScoped { scope: hold, outcome: LaunchOutcome::Begun });
        s.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 3, app_id: 42, report: report.review.clone().unwrap(), origin: Some(hold) });
        s.apply(&Event::LaunchScoped { scope: hold, outcome: LaunchOutcome::HeldCloudReview });
        let ticket = CloudChoiceTicket::prepare(7, 3, Some(hold), &report).unwrap();
        s.apply(&Event::CloudChoiceReceipt { ticket: ticket.clone(), status: CloudChoiceStatus::Accepted { scope: Some(hold) } });
        s.apply(&Event::CloudHoldCancelRejected { scope: hold, reason: "busy".into() });
        assert_eq!(s.cloud_hold_cancel_rejected, Some(hold));
        s.clear_cloud_hold_cancel_rejected(&hold);
        let old = LaunchScope { turn: 0, ..hold };
        s.apply(&Event::LaunchScoped { scope: old, outcome: LaunchOutcome::Cancelled });
        assert_eq!(s.launch_outcome, Some(LaunchOutcome::HeldCloudReview));
        s.apply(&Event::LaunchScoped { scope: hold, outcome: LaunchOutcome::Cancelled });
        assert_eq!(s.launch_outcome, Some(LaunchOutcome::Cancelled));
        assert!(!s.cloud_review_origins.contains_key(&42));
        s.apply(&Event::CloudChoiceReceipt { ticket: ticket.clone(), status: CloudChoiceStatus::Cancelled });
        s.apply(&Event::CloudChoiceReceipt { ticket: ticket.clone(), status: CloudChoiceStatus::Completed { continued_launch: true } });
        assert_eq!(s.cloud_choice_receipts.get(&ticket.request_id()).map(|(_, status)| status), Some(&CloudChoiceStatus::Cancelled));
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
        s.apply(&Event::CloudChoiceReceipt { ticket, status: CloudChoiceStatus::Completed { continued_launch: true } });
        assert!(s.cloud_choice_receipts.is_empty() && s.cloud_review_origins.is_empty());
    }

    #[test]
    fn w11_launch_receipts_isolate_turn_account_phase_and_cloud_review() {
        use crate::{LaunchPhase::*, LaunchOutcome::*, LaunchScope};
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        let a = LaunchScope { owner: 7, login_epoch: 11, app_id: 42, turn: 1, phase: Prepare };
        let b = LaunchScope { turn: 2, ..a };
        let report = |scope, outcome| Event::LaunchScoped { scope, outcome };
        s.apply(&report(a, Begun));
        s.apply(&report(b, Begun));
        s.apply(&report(a, Failed("late".into())));
        s.apply(&Event::Error("unrelated".into()));
        s.apply(&Event::StoreError("unrelated store".into()));
        assert_eq!(s.launching, Some(42));
        let cloud = LaunchScope { phase: Cloud, ..b };
        s.apply(&report(cloud, Advanced));
        s.apply(&report(b, Failed("old phase".into())));
        assert_eq!(s.launching, Some(42));
        s.apply(&report(cloud, HeldCloudReview));
        assert_eq!(s.launch_outcome, Some(HeldCloudReview));
        s.apply(&report(cloud, CloudFailed("duplicate".into())));
        assert_eq!(s.launch_outcome, Some(HeldCloudReview));
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 12 });
        s.apply(&report(cloud, Begun));
        assert!(s.launch_scope.is_none());
        let fresh = LaunchScope { login_epoch: 12, turn: 3, phase: Cloud, ..a };
        s.apply(&report(fresh, Begun));
        s.apply(&report(fresh, CloudFailed("ordinary cloud failure".into())));
        assert_eq!(s.launching, None);
        assert_eq!(s.launch_outcome, Some(CloudFailed("ordinary cloud failure".into())));
    }

    #[test]
    fn family_running_apps_retires_on_reconnect_offline_logout_and_family_error() {
        let mut s = State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "alice".into() };
        let roster = Event::Family { steam_id: 7, result: Ok(model::FamilyStatus {
            role: model::FamilyRole::Adult,
            family: Some(model::Family {
                id: 11, shared_available: true,
                members: vec![7,8].into_iter().map(|steam_id| model::FamilyMember {
                    steam_id, role: model::FamilyRole::Adult, ..Default::default()
                }).collect(),
                shared: vec![model::SharedApp { app_id: 620, owners: vec![8], ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        }) };
        let running = Event::FamilyRunningApps { steam_id: 7, family_id: 11, apps: vec![
            model::FamilyRunningApp { app_id: 620, playing_members: vec![
                model::FamilyPlayingMember { member: 8, owner: 8 }] }
        ] };
        s.apply(&login);
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&running); // No signed family catalogue, not a valid observation.
        assert!(s.family_running.is_none());
        s.apply(&roster);
        s.apply(&running); // Catalogue alone is not a connection credential.
        assert!(s.family_running.is_none());
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        s.apply(&running);
        assert_eq!(s.family_running.as_ref().map(|r| r.family_id), Some(11));
        s.apply(&login);
        s.apply(&running);
        assert!(s.family_running.is_none());
        s.apply(&roster);
        s.apply(&running);
        assert!(s.family_running.is_none()); // Same login still needs a fresh credential.
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        s.apply(&running);
        assert!(s.family_running.is_some());
        s.apply(&Event::Link(crate::Link::Offline));
        s.apply(&running);
        assert!(s.family_running.is_none());
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&running);
        assert!(s.family_running.is_none());
        s.apply(&roster);
        s.apply(&running);
        assert!(s.family_running.is_none());
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        s.apply(&running);
        assert!(s.family_running.is_some());
        s.apply(&Event::Family { steam_id: 7, result: Err("timeout".into()) });
        assert!(s.family_running.is_none());
        s.apply(&roster);
        s.apply(&running);
        assert!(s.family_running.is_some());
        s.apply(&Event::LoggedOut { reason: "user".into() });
        assert!(s.family_running.is_none());
    }

    #[test]
    fn frozen_dlc_rejected_receipt_is_current_and_cannot_be_replaced() {
        let mut state = State { steam_id: 7, launch_epoch: 3, phase: Phase::LoggedIn,
            account: "fixture".into(), ..Default::default() };
        let receipt = |owner, login_epoch, accepted| Event::DlcPlanReceipt {
            owner, login_epoch, app_id: 42, ticket: 8, accepted,
        };
        state.apply(&receipt(8, 3, true));
        state.apply(&receipt(7, 2, true));
        assert!(state.dlc_plan_receipts.is_empty());
        state.apply(&receipt(7, 3, false));
        state.apply(&receipt(7, 3, true));
        assert_eq!(state.dlc_plan_receipts.get(&(42, 8)), Some(&false));
        assert_eq!(state.frozen_dlc_receipt(7,3,42,8),Some(false));
        assert_eq!(state.frozen_dlc_receipt(7,2,42,8),None);
        assert_eq!(state.frozen_dlc_receipt(8,3,42,8),None);
        state.apply(&Event::Link(crate::Link::Offline));
        assert!(state.dlc_plan_receipts.is_empty());
    }

    #[test]
    fn cloud_terminal_inbox_is_once_and_does_not_remove_watcher_receipt() {
        use crate::{CloudChoiceStatus as S, CloudChoiceTicket, LaunchScope, LaunchPhase};
        let mut s = State { steam_id: 7, account: "fixture".into(), launch_epoch: 9,
            phase: Phase::LoggedIn, link: crate::Link::Online, ..Default::default() };
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 43, turn: 10, phase: LaunchPhase::Cloud };
        let report = model::CloudReport { app_id: 43, review: Some(std::sync::Arc::new(())),
            conflicts: vec![model::CloudConflict { name:"fixture".into(), ..Default::default() }], ..Default::default() };
        let ticket = CloudChoiceTicket::prepare(7,9,Some(scope),&report).unwrap();
        let event = |status| Event::CloudChoiceReceipt { ticket: ticket.clone(), status };
        s.apply(&event(S::Accepted { scope:Some(scope) }));
        s.apply(&event(S::Irrevocable));
        assert!(s.take_cloud_choice_terminal_receipts().is_empty());
        s.apply(&event(S::Completed { continued_launch:true }));
        s.apply(&event(S::Completed { continued_launch:true }));
        assert_eq!(s.take_cloud_choice_terminal_receipts().len(), 1);
        assert!(s.cloud_choice_receipts.contains_key(&ticket.request_id()));
        s.cloud_choice_receipts.clear(); // Even an evicted ticket cannot republish its terminal.
        s.apply(&event(S::Completed { continued_launch:true }));
        assert!(s.take_cloud_choice_terminal_receipts().is_empty());
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.take_cloud_choice_terminal_receipts().is_empty());
    }
}


#[cfg(test)]
mod ui_w08_j1_voice_state_tests {
    use super::*;
    use model::voice::{Call, CallEnd, CallPhase, CallTarget, VoiceCallScope, VoiceEvent, VoiceSessionScope, VoiceState};

    fn login(account: SteamId) -> Event {
        Event::LoggedIn { steam_id: account, account: "fixture".into() }
    }
    fn fixture_call(target: CallTarget) -> VoiceState {
        VoiceState { call: Some(Call { target, phase: CallPhase::InCall, people: vec![], muted: true,
            deaf: false, mic_problem: None, speaker_problem: None }), incoming: vec![], incoming_tickets: vec![] }
    }

    #[test]
    fn w52_duplex_projection_rejects_retired_stream_and_late_same_stream_samples() {
        use model::voice::{VoiceDuplexReadback, VoiceDuplexScope, VoiceSettings};
        use std::time::{Duration, Instant, SystemTime};
        let mut st = State::default();
        let session = VoiceSessionScope { account: 7, epoch: 19 };
        let call = VoiceCallScope { session, generation: 5, target: CallTarget::Friend(8) };
        let mut vs = fixture_call(call.target);
        vs.call.as_mut().unwrap().muted = false;
        st.apply(&login(7));
        st.apply(&Event::VoiceSessionScope(Some(session)));
        st.apply(&Event::Voice(VoiceEvent::State(vs.clone())));
        st.apply(&Event::VoiceScope(Some(call)));
        let now = Instant::now();
        let wall = SystemTime::now();
        let snapshot = |stream, stamp, applied| VoiceDuplexReadback {
            scope: VoiceDuplexScope { call, capture: 11, stream },
            noise_selected: true, echo_selected: true, noise_applied: true, echo_applied: applied,
            sampled_at: now + Duration::from_millis(stamp), sampled_wall: wall + Duration::from_millis(stamp),
        };
        let settings = |stream, sample| {
            let mut s = VoiceSettings::default();
            s.readback.session = Some(session);
            s.readback.capture = Some((call, 11));
            s.readback.duplex_stream = stream;
            s.readback.duplex = sample;
            Event::Voice(VoiceEvent::Settings(s))
        };
        let old = settings(1, Some(snapshot(1, 0, true)));
        let new = snapshot(2, 3, false);
        st.apply(&old);
        st.apply(&settings(2, Some(new)));
        st.apply(&old);
        st.apply(&settings(2, Some(snapshot(2, 1, true))));
        assert_eq!(st.voice_settings.readback.duplex, Some(new));
        st.apply(&settings(2, None));
        st.apply(&settings(2, Some(new)));
        st.apply(&old);
        assert!(st.voice_settings.readback.duplex.is_none());
        let current = snapshot(3, 4, false);
        st.apply(&settings(3, Some(current)));
        assert_eq!(st.voice_settings.readback.duplex, Some(current));
        vs.call.as_mut().unwrap().muted = true;
        st.apply(&Event::Voice(VoiceEvent::State(vs)));
        st.apply(&settings(3, Some(current)));
        assert!(st.voice_settings.readback.duplex.is_none());
        st.apply(&Event::VoiceScope(None));
        st.apply(&Event::VoiceSessionScope(None));
        assert_eq!(st.voice_duplex_floor, 0);
    }


    #[test]
    fn w52_voice_persistence_state_merges_only_current_actor_projection() {
        use model::voice::VoicePersistField::*;
        let mut st = State::default();
        let scope = VoiceSessionScope { account: 7, epoch: 19 };
        let next = VoiceSessionScope { account: 7, epoch: 20 };
        st.apply(&login(7));
        st.apply(&Event::Link(crate::Link::Online));
        st.apply(&Event::VoiceSessionScope(Some(scope)));
        let mut settings = model::voice::VoiceSettings::default();
        settings.readback.session = Some(scope);
        settings.readback.revision = 1;
        settings.readback.persistence.stage(scope, InputGain, 1, 1);
        let pending = settings.clone();
        settings.readback.persistence.settle(scope, 1, 1, false);
        let failed = settings.clone();
        st.apply(&Event::Voice(VoiceEvent::Settings(failed.clone())));
        assert!(st.voice_settings.readback.persistence.failed(scope, 1, InputGain));
        st.apply(&Event::Voice(VoiceEvent::Settings(pending.clone())));
        assert!(st.voice_settings.readback.persistence.failed(scope, 1, InputGain));
        settings.readback.persistence.settle(scope, 1, 1, true);
        st.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
        st.apply(&Event::Voice(VoiceEvent::Settings(failed.clone())));
        assert!(!st.voice_settings.readback.persistence.failed(scope, 1, InputGain));
        // Old settings behavior is unchanged; no persistence result confers a route.
        assert!(st.voice_settings.readback.input_device.verified_route.is_none());

        st.apply(&Event::VoiceSessionScope(None));
        st.apply(&Event::VoiceSessionScope(Some(next)));
        let mut fresh = model::voice::VoiceSettings::default();
        fresh.readback.session = Some(next);
        fresh.readback.revision = 1;
        fresh.readback.persistence.stage(next, Output, 1, 1);
        fresh.readback.persistence.settle(next, 1, 1, false);
        st.apply(&Event::Voice(VoiceEvent::Settings(fresh.clone())));
        st.apply(&Event::Voice(VoiceEvent::Settings(failed)));
        assert!(!st.voice_settings.readback.persistence.failed(scope, 1, InputGain));
        assert!(st.voice_settings.readback.persistence.failed(next, 1, Output));
        st.apply(&Event::Voice(VoiceEvent::Settings(fresh)));
        assert_eq!(st.voice_session_scope, Some(next));
        assert!(st.voice_settings.readback.persistence.failed(next, 1, Output));
        st.apply(&Event::VoiceSessionScope(None));
        assert_eq!(st.voice_settings.readback.persistence, Default::default());
    }

    #[test]
    fn ui_w08_j1_voice_state_requires_real_scope_and_retires_every_login_boundary() {
        let mut st = State::default();
        let session = VoiceSessionScope { account: 7, epoch: 19 };
        let call = VoiceCallScope { session, generation: 5, target: CallTarget::Friend(8) };
        let vs = fixture_call(call.target);
        st.apply(&login(7));
        st.apply(&Event::Link(crate::Link::Online));
        st.apply(&Event::Voice(VoiceEvent::State(vs.clone())));
        assert!(st.voice.call.is_none()); // Unbound actor never creates a call.
        st.apply(&Event::VoiceSessionScope(Some(session)));
        st.apply(&Event::Voice(VoiceEvent::State(vs.clone())));
        st.apply(&Event::VoiceScope(Some(call)));
        assert_eq!(st.voice_call_scope, Some(call));
        st.apply(&Event::VoiceRejected("test rejection".into()));
        assert_eq!(st.voice_call_scope, Some(call));
        assert_eq!(st.voice_problem.as_deref(), Some("test rejection"));
        st.apply(&Event::Voice(VoiceEvent::Ended(CallEnd::Declined)));
        assert!(st.voice_call_scope.is_none());
        assert_eq!(st.voice_ended, Some(CallEnd::Declined));
        st.apply(&Event::Voice(VoiceEvent::Settings(model::voice::VoiceSettings { input_volume: 0.5, ..Default::default() })));
        assert_eq!(st.voice_settings.input_volume, 0.5);
        st.apply(&Event::Voice(VoiceEvent::Devices { inputs: vec![], outputs: vec![] }));
        assert!(st.voice_devices.is_some());
        st.apply(&Event::Link(crate::Link::Reconnecting { attempt: 1, retry_in: 0 }));
        assert!(st.voice.call.is_none() && st.voice_call_scope.is_none() && st.voice_session_scope.is_none() && st.voice_devices.is_none());
        assert_eq!(st.voice_settings.input_volume, 1.0);
        st.apply(&Event::Link(crate::Link::Online));
        st.apply(&login(7)); // Same account newly authenticated.
        let next = VoiceSessionScope { account: 7, epoch: 20 };
        st.apply(&Event::VoiceSessionScope(Some(next)));
        st.apply(&Event::Voice(VoiceEvent::State(vs)));
        st.apply(&Event::VoiceScope(Some(call))); // Old epoch.
        assert!(st.voice_call_scope.is_none());
        st.apply(&login(9));
        assert!(st.voice.call.is_none());
        assert!(st.voice_session_scope.is_none());
        st.apply(&Event::VoiceSessionScope(Some(session))); // Other account.
        assert!(st.voice_session_scope.is_none());
        st.apply(&Event::LoggedOut { reason: "fixture".into() });
        assert!(st.voice.call.is_none() && st.voice_ended.is_none());
    }

    #[test]
    fn ui_w08_j1_voice_call_target_is_not_rebound_and_end_is_separate_feedback() {
        let mut st = State::default();
        let session = VoiceSessionScope { account: 70, epoch: 1 };
        let target = CallTarget::Room { group: 2, room: 3 };
        let call = VoiceCallScope { session, generation: 1, target };
        st.apply(&login(70));
        st.apply(&Event::VoiceSessionScope(Some(session)));
        st.last_error = Some("unrelated fixture".into());
        st.apply(&Event::Voice(VoiceEvent::State(fixture_call(target))));
        st.apply(&Event::VoiceScope(Some(call)));
        assert_eq!(st.voice_call_scope, Some(call));
        st.apply(&Event::Voice(VoiceEvent::State(fixture_call(CallTarget::Friend(80)))));
        assert!(st.voice_call_scope.is_none());
        st.apply(&Event::VoiceScope(Some(call)));
        assert!(st.voice_call_scope.is_none());
        st.apply(&Event::Voice(VoiceEvent::Ended(CallEnd::Finished)));
        assert_eq!(st.last_error.as_deref(), Some("unrelated fixture"));
    }
}


#[cfg(test)]
mod w13_cloud_readout_tests {
    use super::*;
    use crate::{cloud::{CloudCapacitySource, CloudIssue, Mode}, Command};

    #[test]
    fn capacity_uses_only_current_paired_readout_and_drops_old_epoch() {
        let app = 42;
        let mut state = State { phase: Phase::LoggedIn, steam_id: 7, account: "fixture".into(),
            link: crate::Link::Online, launch_epoch: 2, ..Default::default() };
        state.apps = Some(BTreeMap::from([(app, OwnedApp { app_id: app, cloud: Some(model::CloudConfig {
            quota: 1000, max_files: 5, save_files: vec![], root_overrides: vec![],
        }), ..Default::default() })]));
        let event = Event::CloudReport { report: model::CloudReport {
            app_id: app, finished: 11, cloud_bytes: 0, quota_bytes: 800, ..Default::default()
        }, held_launch: None };
        assert_eq!(state.cloud_capacity(app).used, None);
        assert_eq!(state.cloud_capacity(app).limit_source, CloudCapacitySource::Configured);
        state.apply(&event); // unpaired old result
        assert!(state.cloud_readout_stamp(app).is_none());
        state.apply(&Event::CloudSyncing { app_id: app });
        state.apply(&event);
        let stamp = state.cloud_readout_stamp(app).unwrap();
        assert_eq!(state.cloud_capacity(app).used, Some(0));
        assert_eq!(state.cloud_capacity(app).limit, Some(800));
        assert_eq!(state.cloud_capacity(app).limit_source, CloudCapacitySource::Measured);
        state.apply(&event);
        assert_eq!(state.cloud_readout_stamp(app), Some(stamp)); // duplicate has no new notification turn
        state.apply(&Event::Link(crate::Link::Offline));
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        state.apply(&event);
        assert_eq!(state.cloud_capacity(app).used, None);
        assert!(state.cloud_readout_stamp(app).is_none());
        state.apply(&Event::CloudSyncing { app_id: app });
        state.apply(&Event::CloudReport { report: model::CloudReport {
            app_id: app, finished: 12, errors: vec![(String::new(), "Steam Cloud sync was interrupted.".into())],
            ..Default::default()
        }, held_launch: None });
        let stamp2 = state.cloud_readout_stamp(app).unwrap();
        assert_ne!(stamp, stamp2);
        assert_eq!(stamp2.issue, Some(CloudIssue::Interrupted));
        assert_eq!(state.cloud_capacity(app).used, None);
        assert!(state.cloud[&app].conflicts.is_empty());
    }

    #[test]
    fn recheck_never_selects_sides_and_cannot_continue_launch() {
        let mut s = State { phase: Phase::LoggedIn, steam_id: 7, link: crate::Link::Online,
            ..Default::default() };
        let dir = std::path::PathBuf::from("fixture");
        assert!(matches!(s.cloud_recheck_command(42, dir.clone()), Some(Command::CloudSync {
            app_id: 42, mode: Mode::Check, keep_local, keep_cloud, then_launch: None, ..
        }) if keep_local.is_empty() && keep_cloud.is_empty()));
        s.cloud_syncing.insert(42);
        assert!(s.cloud_recheck_command(42, dir.clone()).is_none());
        s.cloud_syncing.clear();
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.cloud_recheck_command(42, dir).is_none());
    }
}

#[cfg(test)]
#[test]
fn paired_pending_requires_current_begin_and_never_counts_unknown_as_empty() {
    use crate::cloud::{CloudPendingKey, CloudPendingPublication, CloudPendingPublicationState as P, CloudPendingReadout as R};
    let mut s = State::default();
    let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
    s.apply(&login);
    s.apply(&Event::Link(crate::Link::Online));
    s.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
    let first = CloudPendingKey { owner: 7, login_epoch: 9, connection: 1, read: 1 };
    let event = |key, state| Event::CloudPendingPaired(CloudPendingPublication { key, state });
    let empty = || P::Ready { pending: Default::default(), owned: Default::default() };
    s.apply(&event(first, empty()));
    assert!(matches!(s.cloud_pending_readout(), R::Loading));
    s.apply(&event(first, P::Loading));
    let ready = event(first, empty());
    assert!(matches!(s.cloud_pending_readout_after(&ready), R::Ready { apps, .. } if apps.is_empty()));
    s.apply(&ready);
    s.apply(&event(first, P::Failed));
    assert!(matches!(s.cloud_pending_readout(), R::Ready { apps, .. } if apps.is_empty()));
    let newer = CloudPendingKey { read: 2, ..first };
    s.apply(&event(newer, P::Loading));
    s.apply(&event(first, empty()));
    assert!(matches!(s.cloud_pending_readout(), R::Loading));
    s.apply(&event(newer, P::Ready { pending: [42].into_iter().collect(), owned: Default::default() }));
    assert!(matches!(s.cloud_pending_readout(), R::Failed));
    s.apply(&Event::Link(crate::Link::Offline));
    s.apply(&Event::Link(crate::Link::Online));
    s.apply(&event(newer, P::Loading));
    s.apply(&event(newer, empty()));
    assert!(matches!(s.cloud_pending_readout(), R::Stale));
    s.apply(&login);
    s.apply(&event(newer, P::Loading));
    assert!(matches!(s.cloud_pending_readout(), R::Loading));
    s.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
    let current = CloudPendingKey { login_epoch: 10, connection: 3, read: 3, ..first };
    s.apply(&event(current, P::Loading));
    s.apply(&event(current, empty()));
    assert!(matches!(s.cloud_pending_readout(), R::Ready { key, .. } if *key == current));
}

#[cfg(test)]
#[test]
fn m29i_cloud_queue_failed_retry_needs_exact_failed_read() {
    use crate::cloud::{CloudPendingKey, CloudPendingPublication, CloudPendingPublicationState as P, CloudPendingReadout as R};
    let mut state = State::default();
    state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&Event::Link(crate::Link::Online));
    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
    let a = CloudPendingKey { owner: 7, login_epoch: 9, connection: 3, read: 1 };
    let b = CloudPendingKey { read: 2, ..a };
    let event = |key, state| Event::CloudPendingPaired(CloudPendingPublication { key, state });
    state.apply(&event(a, P::Loading));
    state.apply(&event(a, P::Failed));
    assert_eq!(state.failed_cloud_pending_key(), Some(a));
    state.apply(&event(b, P::Loading));
    assert_eq!(state.failed_cloud_pending_key(), None);
    state.apply(&event(a, P::Failed));
    assert!(matches!(state.cloud_pending_readout(), R::Loading));
    state.apply(&event(b, P::Ready { pending: [42].into_iter().collect(), owned: [42].into_iter().collect() }));
    assert_eq!(state.failed_cloud_pending_key(), None);
    assert!(matches!(state.cloud_pending_readout(), R::Ready { key, .. } if *key == b));
    state.apply(&event(CloudPendingKey { read: 3, ..b }, P::Loading));
    state.apply(&event(CloudPendingKey { read: 3, ..b }, P::Failed));
    state.apply(&Event::Link(crate::Link::Offline));
    assert!(state.failed_cloud_pending_key().is_none());
    state.apply(&Event::LoggedIn { steam_id: 8, account: "fixture-b".into() });
    state.apply(&Event::Link(crate::Link::Online));
    state.apply(&Event::LaunchEpoch { owner: 8, epoch: 10 });
    state.apply(&event(b, P::Failed));
    assert!(state.failed_cloud_pending_key().is_none());
}

#[cfg(test)]
#[test]
fn quota_zero_requires_the_same_finished_cloud_read() {
    let mut s = State { steam_id: 7, account: "fixture".into(), launch_epoch: 9,
        phase: Phase::LoggedIn, link: crate::Link::Online, ..Default::default() };
    let app_id = 42;
    let begin = |read| Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id, read };
    let finish = |read, limit| Event::CloudQuotaReadFinished { owner: 7, epoch: 9, app_id, read, limit };
    let report = Event::CloudReport { report: model::CloudReport { app_id, finished: 1, ..Default::default() }, held_launch: None };
    let syncing = Event::CloudSyncing { app_id };
    s.apply(&syncing); s.apply(&begin(1));
    s.apply(&finish(1, Some(0)));
    assert!(!s.cloud_readouts[&app_id].quota_finished);
    s.apply(&report); s.apply(&finish(1, Some(0)));
    assert_eq!(s.cloud_readout_stamp(app_id).unwrap().quota_limit, Some(0));
    s.apply(&finish(1, Some(9)));
    assert_eq!(s.cloud_readout_stamp(app_id).unwrap().quota_limit, Some(0));
    s.apply(&syncing); s.apply(&begin(2)); s.apply(&report);
    s.apply(&finish(1, Some(0)));
    assert!(!s.cloud_readout_stamp(app_id).unwrap().quota_finished);
    s.apply(&finish(2, None));
    assert_eq!(s.cloud_readout_stamp(app_id).unwrap().quota_limit, None);
    s.apply(&Event::Link(crate::Link::Offline));
    assert!(s.cloud_readout_stamp(app_id).is_none());
}

#[cfg(test)]
mod w28_integrity_state_tests {
    use super::*;
    use crate::{IntegrityVerifyEvent as I, IntegrityVerifyOutcome as O,
        IntegrityVerifyPhase as P, IntegrityVerifyProgress, IntegrityVerifySnapshot, IntegrityVerifyTicket};

    fn signed_in() -> State {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        state
    }
    fn sample(ticket: &IntegrityVerifyTicket, done: u64, total: Option<u64>, phase: P) -> IntegrityVerifySnapshot {
        IntegrityVerifySnapshot { ticket: ticket.clone(), progress: IntegrityVerifyProgress { done_bytes: done, total_bytes: total }, phase }
    }
    fn apply(state: &mut State, event: I) { state.apply(&Event::IntegrityVerify(event)); }
    fn complete_report() -> local::manage::VerifyReport {
        let mut report = local::manage::VerifyReport::default();
        report.files = 1;
        report.ok = 1;
        report
    }

    #[test]
    fn w28_verify_reducer_rejects_old_generation_duplicate_and_wrong_copy_worker() {
        let mut s = signed_in();
        let ticket = crate::w28_integrity_fixture(7, 10, 42, 1, 1);
        let next = crate::w28_integrity_fixture(7, 10, 42, 2, 2);
        let wrong = crate::w28_integrity_fixture(8, 10, 42, 1, 1);
        let stale = crate::w28_integrity_fixture(7, 9, 42, 1, 1);
        for t in [&wrong, &stale] {
            apply(&mut s, I::Accepted(sample(t, 0, None, P::Running)));
        }
        assert!(s.integrity_verifies.is_empty());
        let rev_before = s.download_consent_revision();
        apply(&mut s, I::Accepted(sample(&ticket, 0, None, P::Running)));
        let rev_active = s.download_consent_revision();
        assert_ne!(rev_active, rev_before);
        apply(&mut s, I::Accepted(sample(&next, 0, None, P::Running)));
        assert_eq!(s.integrity_verifies[&42].ticket, ticket);
        apply(&mut s, I::Progress(sample(&ticket, 10, Some(100), P::Running)));
        assert_eq!(s.download_consent_revision(), rev_active);
        apply(&mut s, I::Progress(sample(&ticket, 5, Some(100), P::Running)));
        apply(&mut s, I::Progress(sample(&ticket, 20, None, P::Running)));
        apply(&mut s, I::Progress(sample(&next, 99, Some(100), P::Running)));
        assert_eq!(s.integrity_verifies[&42].progress.done_bytes, 10);
        apply(&mut s, I::Progress(sample(&ticket, 10, Some(100), P::CancelRequested)));
        apply(&mut s, I::Progress(sample(&ticket, 20, Some(100), P::Running)));
        apply(&mut s, I::Terminal(sample(&ticket, 100, Some(100), P::Terminal(O::Passed { report: complete_report() }))));
        assert!(matches!(s.integrity_verifies[&42].phase, P::CancelRequested));
        apply(&mut s, I::Terminal(sample(&ticket, 10, Some(100), P::Terminal(O::Cancelled))));
        assert_ne!(s.download_consent_revision(), rev_active);
        apply(&mut s, I::Progress(sample(&ticket, 20, Some(100), P::Running)));
        assert!(matches!(s.integrity_verifies[&42].phase, P::Terminal(O::Cancelled)));
        apply(&mut s, I::Accepted(sample(&next, 0, None, P::Running)));
        apply(&mut s, I::Terminal(sample(&ticket, 10, Some(100), P::Terminal(O::Cancelled))));
        assert_eq!(s.integrity_verifies[&42].ticket, next);
        assert!(matches!(s.integrity_verifies[&42].phase, P::Running));
        apply(&mut s, I::Rejected { request: ticket.request().clone(), reason: "stale".into() });
        assert!(s.integrity_verify_rejections.is_empty());
        let future = crate::w28_integrity_fixture(7, 10, 42, 3, 3);
        apply(&mut s, I::Rejected { request: future.request().clone(), reason: "busy".into() });
        assert_eq!(s.integrity_verify_rejection(future.request()), Some("busy"));
        assert_eq!(s.integrity_verifies[&42].ticket, next);
    }

    #[test]
    fn w28_verify_reducer_retires_same_account_generation_and_preserves_download_row() {
        let mut s = signed_in();
        let ticket = crate::w28_integrity_fixture(7, 10, 42, 1, 1);
        s.apply(&Event::Download(model::DownloadStatus { app_id: 42,
            phase: model::DownloadPhase::Verifying, downloaded: 17, ..Default::default() }));
        apply(&mut s, I::Accepted(sample(&ticket, 0, None, P::Running)));
        apply(&mut s, I::Terminal(sample(&ticket, 0, None, P::Terminal(O::Failed { reason: "fixture".into() }))));
        assert!(matches!(s.integrity_verifies[&42].phase, P::Terminal(O::Failed { .. })));
        assert_eq!(s.downloads[&42].downloaded, 17);
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        apply(&mut s, I::Accepted(sample(&ticket, 0, None, P::Running)));
        assert!(s.integrity_verifies.is_empty());
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        apply(&mut s, I::Accepted(sample(&ticket, 0, None, P::Running)));
        assert!(s.integrity_verifies.is_empty());
        let fresh = crate::w28_integrity_fixture(7, 11, 42, 2, 2);
        apply(&mut s, I::Accepted(sample(&fresh, 0, None, P::Running)));
        apply(&mut s, I::Terminal(sample(&ticket, 0, None, P::Terminal(O::Failed { reason: "late".into() }))));
        assert_eq!(s.integrity_verifies[&42].ticket, fresh);
        apply(&mut s, I::Terminal(sample(&fresh, 100, Some(100), P::Terminal(O::Passed { report: Default::default() }))));
        assert!(matches!(s.integrity_verifies[&42].phase, P::Running)); // inconsistent success cannot settle it
        apply(&mut s, I::Terminal(sample(&fresh, 100, Some(100), P::Terminal(O::Passed { report: complete_report() }))));
        assert!(matches!(s.integrity_verifies[&42].phase, P::Terminal(O::Passed { .. })));
    }
}

#[cfg(test)]
#[test]
fn download_consent_revision_observes_intermediate_pause_and_not_progress_noise() {
    use model::{DownloadPhase, DownloadStatus};
    let mut s = State::default();
    let event = |paused, bytes, speed| Event::Download(DownloadStatus { app_id: 42, paused,
        phase: DownloadPhase::Downloading, downloaded: bytes, speed, ..Default::default() });
    s.apply(&event(false, 1, 10));
    let first = s.download_consent_revision();
    s.apply(&event(false, 2, 20));
    assert_eq!(s.download_consent_revision(), first);
    s.apply(&event(true, 2, 0));
    let paused = s.download_consent_revision();
    assert_ne!(paused, first);
    s.apply(&event(false, 2, 20));
    assert_ne!(s.download_consent_revision(), first);
    assert_ne!(s.download_consent_revision(), paused);
    let resumed = s.download_consent_revision();
    s.apply(&Event::DownloadQueue(vec![42, 7]));
    assert_ne!(s.download_consent_revision(), resumed);
    let queued = s.download_consent_revision();
    s.apply(&Event::DownloadQueue(vec![42, 7]));
    assert_eq!(s.download_consent_revision(), queued);
    s.apply(&Event::DownloadQueue(vec![7, 42]));
    assert_ne!(s.download_consent_revision(), queued);
    let reordered = s.download_consent_revision();
    s.apply(&Event::DownloadFinished { app_id: 42, notice: None, result: Err(crate::DownloadFinishError::Cancelled) });
    assert_ne!(s.download_consent_revision(), reordered);
    let terminal = s.download_consent_revision();
    s.apply(&Event::LoggedOut { reason: "fixture".into() });
    assert_ne!(s.download_consent_revision(), terminal);
}

#[cfg(test)]
mod w16_scoped_launch_preparation {
    use super::*;
    use crate::{LaunchOutcome, LaunchPhase, LaunchPreparationReceipt, LaunchPreparationStage,
        LaunchScope, ShaderPreparationTicket};
    use std::path::PathBuf;

    fn new_fixture() -> (State, LaunchScope) {
        let scope = LaunchScope { owner: 23, login_epoch: 7, app_id: 42, turn: 6, phase: LaunchPhase::Spawn };
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: scope.owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: scope.owner, epoch: scope.login_epoch });
        state.apply(&Event::Link(crate::Link::Online));
        (state, scope)
    }

    fn seed_legacy_rows(state: &mut State, app: AppId) {
        state.apply(&Event::InstallScript { app_id: app, step: Some("fixture setup".into()) });
        state.apply(&Event::ShaderCompile { app_id: app, done: 1, total: 3 });
        assert!(state.preparing_launch(app));
        assert!(state.install_script.contains_key(&app));
        assert!(state.shader_compiling.contains_key(&app));
    }

    fn no_legacy_rows(state: &State, app: AppId) {
        assert!(!state.install_script.contains_key(&app));
        assert!(!state.shader_compiling.contains_key(&app));
        assert!(!state.preparing_launch(app));
    }

    #[test]
    fn m29yn_accepted_launch_terminal_clears_only_matching_legacy_rows() {
        for outcome in [LaunchOutcome::Cancelled, LaunchOutcome::Started, LaunchOutcome::Failed("fixture".into())] {
            let (mut state, scope) = new_fixture();
            let app = scope.app_id;
            let other = app + 1;
            state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
            seed_legacy_rows(&mut state, app);
            seed_legacy_rows(&mut state, other);
            let stale = LaunchScope { turn: scope.turn - 1, ..scope };
            let wrong_owner = LaunchScope { owner: scope.owner + 1, ..scope };
            for wrong in [stale, wrong_owner] {
                state.apply(&Event::LaunchScoped { scope: wrong, outcome: outcome.clone() });
            }
            state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Advanced });
            assert!(state.install_script.contains_key(&app) && state.shader_compiling.contains_key(&app));
            state.apply(&Event::LaunchScoped { scope, outcome: outcome.clone() });
            no_legacy_rows(&state, app);
            assert_eq!(state.launching, None);
            assert!(state.install_script.contains_key(&other) && state.shader_compiling.contains_key(&other));

            let next = LaunchScope { turn: scope.turn + 1, ..scope };
            state.apply(&Event::LaunchScoped { scope: next, outcome: LaunchOutcome::Begun });
            seed_legacy_rows(&mut state, app);
            state.apply(&Event::LaunchScoped { scope, outcome });
            assert!(state.install_script.contains_key(&app) && state.shader_compiling.contains_key(&app));
        }
    }

    #[test]
    fn m29yn_legacy_launch_rows_retire_on_epoch_offline_and_same_owner_login() {
        let (_, scope) = new_fixture();
        for boundary in [
            Event::LaunchEpoch { owner: scope.owner, epoch: scope.login_epoch + 1 },
            Event::Link(crate::Link::Offline),
            Event::LoggedIn { steam_id: scope.owner, account: "fixture".into() },
        ] {
            let (mut state, scope) = new_fixture();
            let app = scope.app_id;
            state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
            seed_legacy_rows(&mut state, app);
            seed_legacy_rows(&mut state, app + 1);
            state.apply(&Event::LaunchEpoch { owner: scope.owner + 1, epoch: scope.login_epoch + 1 });
            state.apply(&Event::LaunchEpoch { owner: scope.owner, epoch: scope.login_epoch });
            assert!(state.install_script.contains_key(&app) && state.shader_compiling.contains_key(&app));
            state.apply(&boundary);
            no_legacy_rows(&state, app);
            no_legacy_rows(&state, app + 1);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m29yn_legacy_cancel_clears_only_named_app() {
        let (mut state, scope) = new_fixture();
        let app = scope.app_id;
        seed_legacy_rows(&mut state, app);
        seed_legacy_rows(&mut state, app + 1);
        state.apply(&Event::LaunchCancelled { app_id: app });
        no_legacy_rows(&state, app);
        assert!(state.install_script.contains_key(&(app + 1)) && state.shader_compiling.contains_key(&(app + 1)));
    }

    #[test]
    fn w53_launch_preparation_stages_are_bound_to_selected_app_copy_and_turn() {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 23, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 23, epoch: 7 });
        state.apply(&Event::Link(crate::Link::Online));
        let scope = LaunchScope { owner: 23, login_epoch: 7, app_id: 42, turn: 6, phase: LaunchPhase::Prepare };
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
        let a = PathBuf::from("/fixture/a");
        let b = PathBuf::from("/fixture/b");
        let ticket = ShaderPreparationTicket { scope, worker: 1, connection: 4, canonical_copy: a.clone() };
        for (sequence, stage) in [
            (1, LaunchPreparationStage::RuntimePreparing),
            (2, LaunchPreparationStage::InstallPreparing),
            (3, LaunchPreparationStage::ShaderCompiling { done: 1, total: 4 }),
        ] {
            state.apply(&Event::LaunchPreparation(LaunchPreparationReceipt {
                stage, skip: None, ticket: ticket.clone(), selected_dir: a.clone(), sequence,
            }));
            assert_eq!(state.launch_preparation_for(42, &a).map(|view| view.stage), Some(stage));
            assert!(state.launch_preparation_for(42, &b).is_none());
            assert!(state.launch_preparation_for(43, &a).is_none());
        }
        state.apply(&Event::LaunchEpoch { owner: 23, epoch: 8 });
        assert!(state.launch_preparation_for(42, &a).is_none());
    }

    #[test]
    fn exact_copy_and_original_worker_are_required_for_skip_and_late_reap() {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 23, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 23, epoch: 7 });
        state.apply(&Event::Link(crate::Link::Online));
        let scope = LaunchScope { owner: 23, login_epoch: 7, app_id: 42, turn: 6, phase: LaunchPhase::Spawn };
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
        let a = PathBuf::from("/fixture/a");
        let b = PathBuf::from("/fixture/b");
        let ticket = ShaderPreparationTicket { scope, worker: 1, connection: 4, canonical_copy: a.clone() };
        let compile = LaunchPreparationReceipt {
            stage: LaunchPreparationStage::ShaderCompiling { done: 2, total: 3 },
            skip: Some(ticket.clone()), ticket: ticket.clone(), selected_dir: a.clone(), sequence: 2,
        };
        state.apply(&Event::LaunchPreparation(compile.clone()));
        assert_eq!(state.launch_preparation_for(42, &a).unwrap().skip.as_ref(), Some(&ticket));
        assert!(state.launch_preparation_for(42, &b).is_none());
        assert!(state.launch_preparation_for(43, &a).is_none());
        let failed = LaunchPreparationReceipt {
            stage: LaunchPreparationStage::ShaderReapFailed, skip: None, sequence: 3, ..compile.clone()
        };
        state.apply(&Event::LaunchPreparation(failed.clone()));
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Failed("fixture".into()) });
        let impostor = ShaderPreparationTicket { connection: 5, ..ticket };
        state.apply(&Event::LaunchPreparation(LaunchPreparationReceipt {
            stage: LaunchPreparationStage::ShaderReaped, ticket: impostor, sequence: 4, ..failed.clone()
        }));
        state.apply(&Event::LaunchPreparation(compile));
        assert_eq!(state.launch_preparation_for(42, &a).unwrap().stage, LaunchPreparationStage::ShaderReapFailed);
        state.apply(&Event::LaunchPreparation(LaunchPreparationReceipt {
            stage: LaunchPreparationStage::ShaderReaped, sequence: 4, ..failed.clone()
        }));
        assert_eq!(state.launch_preparation_for(42, &a).unwrap().stage, LaunchPreparationStage::ShaderReaped);
        assert!(state.launch_preparation_for(42, &a).unwrap().skip.is_none());
        state.apply(&Event::LaunchEpoch { owner: 23, epoch: 8 });
        state.apply(&Event::LaunchPreparation(failed));
        assert!(state.launch_preparation_for(42, &a).is_none());
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn ui_w18_move_snapshots_ignore_old_tick_terminal_and_login_after_successor() {
    use crate::odin_storage::MoveSnapshot;
    use local::manage::{MovePhase, Progress};
    let a = crate::session::ui_w18_move_fixture(9, 3);
    let b = crate::session::ui_w18_move_fixture(10, 3);
    let next = crate::session::ui_w18_move_fixture(11, 4);
    let make = |ticket, phase, done_bytes| {
        let mut snapshot = MoveSnapshot::read(ticket, &Progress::default());
        snapshot.phase = phase;
        snapshot.done_bytes = done_bytes;
        snapshot.total_bytes = 32;
        snapshot
    };
    let mut state = State { steam_id: 10, launch_epoch: 3, phase: Phase::LoggedIn,
        link: crate::Link::Online, account: "fixture".into(), ..Default::default() };
    state.apply(&Event::MoveAccepted(make(a.clone(), MovePhase::Preparing, 0)));
    state.apply(&Event::MoveProgressScoped(make(a.clone(), MovePhase::Copying, 10)));
    assert_eq!(state.move_status(42).unwrap().done_bytes, 10);
    state.apply(&Event::MoveTerminal { snapshot: make(a.clone(), MovePhase::Cancelled, 10), result: Err("fixture stop".into()) });
    assert!(!state.moving.contains_key(&42));
    state.apply(&Event::MoveAccepted(make(b.clone(), MovePhase::Preparing, 0)));
    state.apply(&Event::MoveProgressScoped(make(a.clone(), MovePhase::Copying, 18)));
    state.apply(&Event::MoveTerminal { snapshot: make(a, MovePhase::Failed, 18), result: Err("fixture old".into()) });
    assert_eq!(state.move_status(42).unwrap().ticket, b);
    assert_eq!(state.move_status(42).unwrap().done_bytes, 0);
    state.apply(&Event::Link(crate::Link::Offline));
    assert!(state.move_status(42).is_some()); // same local authenticated session
    state.apply(&Event::LoggedIn { steam_id: 10, account: "fixture".into() });
    state.apply(&Event::LaunchEpoch { owner: 10, epoch: 4 });
    state.apply(&Event::MoveAccepted(make(b, MovePhase::Preparing, 0)));
    assert!(state.move_status(42).is_none());
    state.apply(&Event::MoveAccepted(make(next.clone(), MovePhase::Preparing, 0)));
    assert_eq!(state.move_status(42).unwrap().ticket, next);
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
mod w20_cloud_source_tests {
    use super::*;
    use crate::CloudReportSource;

    fn fixture(dir: &str, file_id: u64, epoch: u64) -> CloudReportSource {
        let dir = std::path::Path::new(if cfg!(windows) { "X:/fixture" } else { "/fixture" }).join(dir);
        CloudReportSource {
            owner: 7, login_epoch: epoch, app_id: 42, dir: dir.clone(),
            #[cfg(unix)]
            directory: (3, file_id),
            #[cfg(not(unix))]
            directory: (dir, std::time::UNIX_EPOCH + std::time::Duration::from_secs(file_id)),
        }
    }

    fn state(epoch: u64) -> State {
        State { phase: Phase::LoggedIn, steam_id: 7, launch_epoch: epoch, link: crate::Link::Online, ..Default::default() }
    }
    fn begin(s: &mut State, epoch: u64, read: u64) {
        s.apply(&Event::CloudSyncing { app_id: 42 });
        s.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch, app_id: 42, read });
    }
    fn result(source: &CloudReportSource, read: u64, request: u64, conflict: bool) -> Event {
        let report = model::CloudReport {
            app_id: 42, finished: 17,
            conflicts: if conflict { vec![model::CloudConflict { name: "synthetic".into(),
                local_size: 4, local_time: 1, cloud_time: 2, cloud_size: 8 }] } else { Vec::new() },
            ..Default::default()
        };
        Event::CloudSourceRead { source: source.clone(), read, request: Some(request), report }
    }
    fn finish(s: &mut State, e: &Event) {
        let Event::CloudSourceRead { report, .. } = e else { unreachable!() };
        s.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        s.apply(e);
    }

    #[test]
    fn w52_held_check_terminal_never_supplies_choice_or_generic_report() {
        use crate::{HeldCloudCheckOutcome as O, LaunchOutcome, LaunchPhase, LaunchScope};
        let a=fixture("A",10,3);
        let b=fixture("B",11,3);
        let scope=LaunchScope{owner:7,login_epoch:3,app_id:42,turn:5,phase:LaunchPhase::Cloud};
        let token=std::sync::Arc::new(());
        let report=model::CloudReport{app_id:42,review:Some(token.clone()),
            conflicts:vec![model::CloudConflict{name:"synthetic".into(),..Default::default()}],..Default::default()};
        let mut s=State::default();
        s.apply(&Event::LoggedIn{steam_id:7,account:"fixture".into()});
        s.apply(&Event::LaunchEpoch{owner:7,epoch:3});
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchScoped{scope,outcome:LaunchOutcome::Begun});
        s.apply(&Event::CloudSyncing{app_id:42});
        s.apply(&Event::CloudQuotaReadStarted{owner:7,epoch:3,app_id:42,read:1});
        s.apply(&Event::CloudReviewOrigin{owner:7,epoch:3,app_id:42,report:token.clone(),origin:Some(scope)});
        s.apply(&Event::CloudReport{report:report.clone(),held_launch:Some(crate::LaunchArgs::user(String::new()))});
        s.apply(&Event::CloudQuotaReadFinished{owner:7,epoch:3,app_id:42,read:1,limit:None});
        s.apply(&Event::CloudSourceRead{source:a.clone(),read:1,request:None,report:report.clone()});
        s.apply(&Event::LaunchScoped{scope,outcome:LaunchOutcome::HeldCloudReview});
        let receipt = |source:CloudReportSource,scope,review:std::sync::Arc<()>,request,outcome|
            Event::HeldCloudCheckReceipt{source,scope,review,request,outcome};
        assert!(s.held_cloud_check_current(&a,scope,&token));
        s.apply(&receipt(b.clone(),scope,token.clone(),101,O::NoConflict));
        s.apply(&receipt(a.clone(),LaunchScope{turn:6,..scope},token.clone(),101,O::NoConflict));
        s.apply(&receipt(a.clone(),scope,std::sync::Arc::new(()),101,O::NoConflict));
        assert!(s.held_cloud_check_outcome(&a,scope,&token,101).is_none());
        s.apply(&receipt(a.clone(),scope,token.clone(),102,O::NoConflict));
        assert_eq!(s.held_cloud_check_outcome(&a,scope,&token,102),Some(O::NoConflict));
        s.apply(&receipt(a.clone(),scope,token.clone(),101,O::ReadFailed));
        s.apply(&receipt(a.clone(),scope,token.clone(),102,O::ReadFailed));
        assert_eq!(s.held_cloud_check_outcome(&a,scope,&token,102),Some(O::NoConflict));
        assert!(s.held_cloud_check_outcome(&a,scope,&token,101).is_none());
        assert!(s.held_cloud_check_outcome(&b,scope,&token,102).is_none());
        assert_eq!(s.launch_outcome,Some(LaunchOutcome::HeldCloudReview));
        assert_eq!(s.cloud.get(&42).unwrap().conflicts.len(),1);
        assert!(s.cloud_choice_receipts.is_empty());
        assert!(s.cloud_read_for_request(&a,102).is_none());
        s.apply(&receipt(a.clone(),scope,token.clone(),103,O::ReadFailed));
        assert_eq!(s.held_cloud_check_outcome(&a,scope,&token,103),Some(O::ReadFailed));
        s.apply(&Event::Link(crate::Link::Offline));
        assert!(s.held_cloud_check_outcome(&a,scope,&token,103).is_none());
    }

    #[test]
    fn w45_held_refresh_request_binds_scope_token_and_copy_without_launch_args() {
        let a = fixture("A", 10, 3);
        let b = fixture("B", 11, 3);
        let scope = crate::LaunchScope { owner: 7, login_epoch: 3, app_id: 42,
            turn: 5, phase: crate::LaunchPhase::Cloud };
        let token = std::sync::Arc::new(());
        let report = model::CloudReport { app_id: 42, review: Some(token.clone()), ..Default::default() };
        let (cmd, request) = crate::held_cloud_copy_command(a.clone(), scope, &report).unwrap();
        assert!(matches!(cmd, crate::Command::CheckHeldCloudCopy {
            source, scope: exact, review, request: id
        } if source == a && exact == scope && std::sync::Arc::ptr_eq(&review, &token) && id == request && id != 0));
        let (_, other) = crate::held_cloud_copy_command(a.clone(), scope, &report).unwrap();
        assert_ne!(request, other);
        assert!(crate::held_cloud_copy_command(a.clone(), crate::LaunchScope { owner: 8, ..scope }, &report).is_none());
        assert!(crate::held_cloud_copy_command(a.clone(), crate::LaunchScope { login_epoch: 4, ..scope }, &report).is_none());
        assert!(crate::held_cloud_copy_command(a.clone(), crate::LaunchScope { turn: 0, ..scope }, &report).is_none());
        let mut s = state(3);
        s.apply(&Event::CloudSourceReadRejected { source: b.clone(), request, busy: true });
        assert!(!s.cloud_check_rejected(&a, request));
        assert!(s.cloud_check_busy(&b, request));
    }

    #[test]
    fn old_copy_and_old_selection_turn_never_supply_an_empty_or_conflicting_read() {
        let a = fixture("A", 10, 3);
        let b = fixture("B", 11, 3);
        let replaced_a = fixture("A", 12, 3);
        let mut s = state(3);
        begin(&mut s, 3, 1);
        let conflict_a = result(&a, 1, 101, true);
        s.apply(&conflict_a);
        assert!(s.cloud_report_for(&a, 1).is_none(), "not finished");
        finish(&mut s, &conflict_a);
        assert_eq!(s.cloud_report_for(&a, 1).unwrap().conflicts.len(), 1);
        assert!(s.cloud_report_for(&b, 1).is_none(), "B is not read yet");
        assert!(s.cloud_report_for(&replaced_a, 1).is_none(), "same path, different identity");
        assert_eq!(s.cloud_read_for_request(&a, 103), None, "A→B→A has its own request");

        begin(&mut s, 3, 2);
        s.apply(&conflict_a);
        assert!(s.cloud_report_for(&b, 2).is_none());
        finish(&mut s, &result(&b, 2, 102, false));
        s.apply(&conflict_a);
        assert!(s.cloud_report_for(&a, 1).is_none());
        let empty = s.cloud_report_for(&b, s.cloud_read_for_request(&b, 102).unwrap()).unwrap();
        assert!(empty.conflicts.is_empty() && empty.errors.is_empty() && empty.cloud_files == 0);
    }

    #[test]
    fn logout_and_rejected_request_cannot_be_recast_as_a_new_read() {
        let a = fixture("A", 10, 3);
        let mut s = state(3);
        s.apply(&Event::CloudSourceReadRejected { source: a.clone(), request: 101, busy: true });
        assert!(s.cloud_check_rejected(&a, 101) && s.cloud_check_busy(&a, 101));
        s.apply(&Event::CloudSourceReadRejected { source: a.clone(), request: 99, busy: false });
        assert!(s.cloud_check_busy(&a, 101));
        assert!(s.cloud_read_for_request(&a, 101).is_none());
        begin(&mut s, 3, 2);
        let good = result(&a, 2, 102, false);
        finish(&mut s, &good);
        assert_eq!(s.cloud_read_for_request(&a, 102), Some(2));
        s.apply(&Event::Link(crate::Link::Offline));
        s.apply(&Event::Link(crate::Link::Online));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
        begin(&mut s, 4, 3);
        s.apply(&good);
        assert!(s.cloud_report_for(&a, 2).is_none());
        assert!(!s.cloud_check_rejected(&a, 101));
    }
}

#[cfg(test)]
mod w32_stop_review_state_tests {
    use super::*;
    fn ticket(owner: SteamId, epoch: u64, app: AppId, nonce: u64) -> crate::StopReviewTicket {
        crate::StopReviewTicket { owner, launch_epoch: epoch, app_id: app, route_nonce: nonce, worker_nonce: nonce + 1 }
    }
    #[test]
    fn w50_exit_readback_is_not_lifecycle_and_rejects_late_or_duplicate_outcomes() {
        use crate::GameExitStatus::*;
        let mut s = State { steam_id: 7, launch_epoch: 9, phase: Phase::LoggedIn,
            account: "fixture".into(), ..Default::default() };
        let a = ticket(7, 9, 42, 10);
        let b = ticket(7, 9, 42, 20);
        let outcome = |ticket, status| Event::StopReviewOutcome { ticket, status };
        s.apply(&Event::GameStarted { app_id: 42 });
        assert_eq!(s.game_exit_status(42), Unavailable);
        s.apply(&outcome(a, Closing));
        assert_eq!(s.game_exit_status(42), Unavailable);
        s.apply(&Event::StopReviewReady { ticket: a });
        assert_eq!(s.game_exit_status(42), Available);
        s.apply(&outcome(a, Failed));
        assert_eq!(s.game_exit_status(42), Available);
        s.apply(&outcome(a, Closing));
        s.apply(&Event::StopReviewRevoked { ticket: a });
        assert_eq!(s.game_exit_status(42), Closing);
        assert_eq!(s.playing, Some(42));
        s.apply(&outcome(a, Rejected));
        assert_eq!(s.game_exit_status(42), Closing);
        s.apply(&outcome(a, Failed));
        assert_eq!(s.game_exit_status(42), Failed);
        s.apply(&outcome(a, Closing));
        assert_eq!(s.game_exit_status(42), Failed);
        assert_eq!(s.playing, Some(42));
        s.apply(&Event::GameStopped { app_id: 42 });
        assert_eq!(s.playing, None);
        assert_eq!(s.game_exit_status(42), Unavailable);
        s.apply(&Event::GameStarted { app_id: 42 });
        s.apply(&Event::StopReviewReady { ticket: b });
        s.apply(&outcome(a, Closing));
        assert_eq!(s.game_exit_status(42), Available);
        s.apply(&outcome(b, Rejected));
        assert_eq!(s.game_exit_status(42), Rejected);
        assert_eq!(s.playing, Some(42));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        assert_eq!(s.game_exit_status(42), Unavailable);
        s.apply(&outcome(b, Closing));
        assert_eq!(s.game_exit_status(42), Unavailable);
    }

    #[test]
    fn m24h_wake_or_remote_occupation_retires_even_a_late_secondary_offer_only() {
        use crate::GameExitStatus::Closing;
        for already_presented in [false, true] {
            for remote in [false, true] {
                let mut s = State { steam_id: 7, launch_epoch: 9, phase: Phase::LoggedIn,
                    account: "fixture".into(), ..Default::default() };
                let ordinary = ticket(7, 9, 42, 10);
                let force = crate::ForceExitReviewTicket { ordinary, nonce: 30 };
                let ready = Event::ForceExitReviewReady { ticket: force };
                s.apply(&Event::GameStarted { app_id: 42 });
                s.apply(&Event::StopReviewReady { ticket: ordinary });
                s.apply(&Event::StopReviewOutcome { ticket: ordinary, status: Closing });
                s.apply(&Event::StopReviewRevoked { ticket: ordinary });
                if already_presented {
                    s.apply(&ready);
                    assert_eq!(s.force_exit_review_ticket(42), Some(force));
                }
                if remote {
                    s.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 9, blocked: Some(true), app_id: Some(42) });
                    s.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 9, blocked: Some(false), app_id: Some(42) });
                } else {
                    assert_eq!(s.retire_force_exit_review(), already_presented.then_some(force));
                }
                s.apply(&ready);
                s.apply(&Event::ForceExitReviewReady { ticket: crate::ForceExitReviewTicket { ordinary, nonce: 31 } });
                assert_eq!(s.force_exit_review_ticket(42), None);
                assert_eq!(s.game_exit_status(42), Closing);
                assert_eq!(s.playing, Some(42));
            }
        }
    }

    #[test]
    fn controlled_exit_ticket_requires_closing_and_rejects_replay_across_revocation_or_relaunch() {
        use crate::GameExitStatus::*;
        let mut s = State { steam_id: 7, launch_epoch: 9, phase: Phase::LoggedIn,
            account: "fixture".into(), ..Default::default() };
        let ordinary = ticket(7, 9, 42, 10);
        let force = crate::ForceExitReviewTicket { ordinary, nonce: 30 };
        let ready = Event::ForceExitReviewReady { ticket: force };
        s.apply(&Event::GameStarted { app_id: 42 });
        s.apply(&Event::StopReviewReady { ticket: ordinary });
        s.apply(&ready);
        assert_eq!(s.force_exit_review_ticket(42), None);
        s.apply(&Event::StopReviewOutcome { ticket: ordinary, status: Closing });
        s.apply(&Event::StopReviewRevoked { ticket: ordinary });
        s.apply(&ready);
        assert_eq!(s.force_exit_review_ticket(42), Some(force));
        assert!(s.stop_review_ticket(42).is_none());
        assert_eq!(s.force_exit_review_ticket(43), None);
        s.apply(&Event::ForceExitReviewRevoked { ticket: force });
        s.apply(&ready);
        assert_eq!(s.force_exit_review_ticket(42), None);
        assert_eq!(s.game_exit_status(42), Closing);
        s.apply(&Event::GameStopped { app_id: 42 });
        s.apply(&Event::GameStarted { app_id: 42 });
        s.apply(&ready);
        assert_eq!(s.force_exit_review_ticket(42), None);
        let new = ticket(7,9,42,40);
        let force2 = crate::ForceExitReviewTicket { ordinary: new, nonce: 50 };
        s.apply(&Event::StopReviewReady { ticket: new });
        s.apply(&Event::StopReviewOutcome { ticket: new, status: Closing });
        s.apply(&Event::StopReviewRevoked { ticket: new });
        s.apply(&Event::ForceExitReviewReady { ticket: force2 });
        assert_eq!(s.force_exit_review_ticket(42), Some(force2));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        assert_eq!(s.force_exit_review_ticket(42), None);
    }

    #[test]
    fn w32_review_state_never_adopts_old_same_title_or_other_login() {
        let mut s = State { steam_id: 7, launch_epoch: 9, phase: Phase::LoggedIn,
            account: "fixture".into(), ..Default::default() };
        let a = ticket(7, 9, 42, 10);
        let b = ticket(7, 9, 42, 20);
        s.apply(&Event::GameStarted { app_id: 42 });
        assert!(s.stop_review_ticket(42).is_none());
        s.apply(&Event::StopReviewReady { ticket: a });
        assert_eq!(s.stop_review_ticket(42), Some(a));
        s.apply(&Event::GameStopped { app_id: 42 });
        assert!(s.stop_review_ticket(42).is_none());
        s.apply(&Event::GameStarted { app_id: 42 });
        s.apply(&Event::StopReviewReady { ticket: a });
        assert!(s.stop_review_ticket(42).is_none());
        s.apply(&Event::StopReviewReady { ticket: b });
        assert_eq!(s.stop_review_ticket(42), Some(b));
        s.apply(&Event::StopReviewRevoked { ticket: a });
        assert_eq!(s.stop_review_ticket(42), Some(b));
        assert!(s.stop_review_ticket(43).is_none());
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        assert!(s.stop_review_ticket(42).is_none());
        s.apply(&Event::StopReviewReady { ticket: b });
        assert!(s.stop_review_ticket(42).is_none());
        let c = ticket(7, 11, 42, 30);
        s.apply(&Event::StopReviewReady { ticket: c });
        assert_eq!(s.stop_review_ticket(42), Some(c));
        s.apply(&Event::StopReviewRevoked { ticket: c });
        assert!(s.stop_review_ticket(42).is_none());
        s.apply(&Event::StopReviewReady { ticket: c });
        assert!(s.stop_review_ticket(42).is_none());
    }
}

#[cfg(test)]
#[test]
fn w33_cloud_acceptance_is_exact_actual_begun_and_not_a_guessed_turn() {
    use crate::{CloudChoiceStatus as S, CloudChoiceTicket, LaunchScope, LaunchPhase, LaunchOutcome as O};
    let origin = LaunchScope { owner: 7, login_epoch: 10, app_id: 42, turn: 11, phase: LaunchPhase::Cloud };
    let successor = LaunchScope { turn: 18, ..origin };
    let report = model::CloudReport { app_id: 42, review: Some(std::sync::Arc::new(())),
        conflicts: vec![model::CloudConflict { name: "fixture".into(), local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 }], ..Default::default() };
    let ready = || {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::LaunchScoped { scope: origin, outcome: O::Begun });
        state.apply(&Event::LaunchScoped { scope: origin, outcome: O::HeldCloudReview });
        state
    };
    for accepted_first in [false, true] {
        let mut state = ready();
        let ticket = CloudChoiceTicket::prepare(7, 10, Some(origin), &report).unwrap();
        let wrong = CloudChoiceTicket::prepare(7, 10, Some(origin), &report).unwrap();
        let accepted = Event::CloudChoiceReceipt { ticket: ticket.clone(), status: S::Accepted { scope: Some(successor) } };
        let begun = Event::LaunchScoped { scope: successor, outcome: O::Begun };
        if accepted_first {
            state.apply(&accepted);
            assert!(!state.cloud_choice_accepted(&ticket, Some(successor), false));
            state.apply(&begun);
        } else {
            state.apply(&begun);
            assert!(!state.cloud_choice_accepted(&ticket, Some(successor), false));
            state.apply(&accepted);
        }
        assert!(state.cloud_choice_accepted(&ticket, Some(successor), false));
        assert!(!state.cloud_choice_accepted(&wrong, Some(successor), false));
        assert!(!state.cloud_choice_accepted(&ticket, Some(LaunchScope { turn: 12, ..origin }), false));
        assert!(!state.cloud_choice_accepted(&ticket, Some(successor), true));
        state.apply(&Event::LaunchScoped { scope: LaunchScope { phase: LaunchPhase::Spawn, ..successor }, outcome: O::Advanced });
        assert!(state.cloud_choice_accepted(&ticket, Some(successor), false));
        state.apply(&Event::LaunchScoped { scope: LaunchScope { turn: 19, app_id: 90, ..successor }, outcome: O::Begun });
        assert!(!state.cloud_choice_accepted(&ticket, Some(successor), false));
        state.apply(&Event::Link(crate::Link::Offline));
        assert!(!state.cloud_choice_accepted(&ticket, Some(successor), false));
    }
    let mut state = ready();
    let manual = CloudChoiceTicket::prepare(7, 10, None, &report).unwrap();
    let bypass = CloudChoiceTicket::prepare(7, 10, Some(origin), &report).unwrap();
    state.apply(&Event::CloudChoiceReceipt { ticket: manual.clone(), status: S::Accepted { scope: None } });
    state.apply(&Event::CloudChoiceReceipt { ticket: bypass.clone(), status: S::Accepted { scope: Some(origin) } });
    assert!(state.cloud_choice_accepted(&manual, None, false));
    assert!(!state.cloud_choice_accepted(&manual, None, true));
    assert!(state.cloud_choice_accepted(&bypass, Some(origin), true));
    assert!(!state.cloud_choice_accepted(&bypass, Some(origin), false));
    state.apply(&Event::CloudChoiceReceipt { ticket: bypass.clone(), status: S::Accepted { scope: Some(successor) } });
    assert!(!state.cloud_choice_accepted(&bypass, Some(successor), false)); // cannot replace accepted origin
    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
    assert!(!state.cloud_choice_accepted(&manual, None, false));
    assert!(!state.cloud_choice_accepted(&bypass, Some(origin), true));
}

#[cfg(test)]
#[test]
fn w33_store_recs_exact_attempt_language_and_current_epoch() {
    use crate::store_recs::{StoreRecsTicket as T, StoreRecsResult as R};
    let mut state = State::default();
    state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
    state.apply(&Event::Link(crate::Link::Online));
    let first = T { owner: 7, launch_epoch: 3, language: "english".into(), attempt: 91 };
    let second = T { language: "schinese".into(), attempt: 92, ..first.clone() };
    let result = |ticket: &T, failed| Event::StoreRecommendations {
        ticket: ticket.clone(), result: R { data: model::StoreRecommendations::default(), failed } };
    state.apply(&result(&first, 0)); // no actual actor Started
    assert!(state.store_recs_for("english").is_none());
    state.apply(&Event::StoreRecsStarted(first.clone()));
    assert!(state.store_recs_pending("english"));
    state.apply(&Event::StoreRecsStarted(second.clone()));
    assert!(state.store_recs_pending("schinese") && !state.store_recs_pending("english"));
    state.apply(&result(&first, 0));
    state.apply(&Event::StoreRecsStarted(first.clone())); // delayed older attempt
    state.apply(&result(&T { owner: 8, ..second.clone() }, 0));
    assert!(state.store_recs_pending("schinese"));
    state.apply(&result(&second, 0x3f));
    assert_eq!(state.store_recs_failed("schinese"), 0x3f);
    assert!(!state.store_recs_pending("schinese") && state.store_recs_for("schinese").is_none());
    state.apply(&Event::StoreRecsStarted(second.clone())); // duplicate does not reopen
    state.apply(&result(&second, 0)); // duplicate result cannot overwrite terminal
    assert_eq!(state.store_recs_failed("schinese"), 0x3f);
    let third = T { attempt: 93, ..second.clone() };
    state.apply(&Event::StoreRecsStarted(third.clone()));
    state.apply(&result(&third, 0b001001));
    assert_eq!(state.store_recs_failed("schinese"), 9);
    assert!(state.store_recs_for("schinese").is_some());
    let fourth = T { attempt: 94, ..second.clone() };
    state.apply(&Event::StoreRecsStarted(fourth.clone()));
    state.apply(&result(&fourth, 0));
    assert!(state.store_recs_for("schinese").is_some()); // truly empty success
    state.apply(&Event::Link(crate::Link::Offline));
    assert!(state.store_recs_for("schinese").is_none());
    state.apply(&Event::Link(crate::Link::Online));
    state.apply(&Event::StoreRecsStarted(T { attempt: 95, ..fourth.clone() }));
    assert!(!state.store_recs_pending("schinese")); // Online alone cannot re-arm
    state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
    state.apply(&Event::StoreRecsStarted(T { attempt: 96, ..fourth.clone() }));
    assert!(!state.store_recs_pending("schinese")); // same-owner re-login old epoch
    let fresh = T { attempt: 97, launch_epoch: 4, ..fourth };
    state.apply(&Event::StoreRecsStarted(fresh.clone()));
    assert!(state.store_recs_pending("schinese"));
    state.apply(&result(&fresh, 0));
    assert!(state.store_recs_for("schinese").is_some());
    state.apply(&Event::LoggedIn { steam_id: 8, account: "other".into() });
    assert!(state.store_recs_for("schinese").is_none());
}

#[test]
fn w39_connection_error_attempt_rejects_same_name_replacement_before_all_resets() {
    let mut state = State::default();
    let error = |attempt| Event::ConnectionErrorScoped { attempt, account: "same".into(),
        message: "synthetic network failure".into(), offline_ready: true };
    state.apply(&Event::ConnectingScoped { attempt: 11 });
    state.apply(&error(11));
    assert_eq!(state.last_error.as_deref(), Some("synthetic network failure"));
    assert_eq!(state.connection_attempt_floor, 11);
    state.apply(&Event::ConnectingScoped { attempt: 12 });
    assert!(state.project_login_event(&error(11)).is_none());
    state.apply(&error(11)); // same account name, wrong attempt
    assert_eq!(state.phase, Phase::Connecting);
    assert_eq!(state.connection_attempt, Some(12));
    assert!(state.last_error.is_none());
    state.apply(&Event::LoggedIn { steam_id: 42, account: "same".into() });
    state.apply(&Event::LaunchEpoch { owner: 42, epoch: 91 });
    let revision = state.playing_revision;
    let consent = state.download_consent_generation;
    state.apply(&error(12)); // late even if origin was once current
    let bare = Event::ConnectionError { account: "same".into(), message: "late bare".into(), offline_ready: false };
    assert!(state.project_login_event(&bare).is_none());
    state.apply(&bare);
    assert_eq!(state.phase, Phase::LoggedIn);
    assert_eq!(state.steam_id, 42);
    assert_eq!(state.launch_epoch, 91);
    assert_eq!(state.playing_revision, revision);
    assert_eq!(state.download_consent_generation, consent);
    state.apply(&Event::LoginCancelled);
    state.apply(&Event::ConnectingScoped { attempt: 11 });
    assert_eq!(state.phase, Phase::LoggedOut);
    state.apply(&Event::ConnectingScoped { attempt: 13 });
    state.apply(&error(13)); // a real current new failure still enters recovery
    assert_eq!(state.last_error.as_deref(), Some("synthetic network failure"));
}

#[test]
fn w39_legacy_connection_error_remains_available_only_for_unscoped_preauth() {
    let mut state = State::default();
    let error = Event::ConnectionError { account: "saved".into(), message: "real legacy failure".into(), offline_ready: true };
    state.apply(&Event::Connecting);
    assert!(state.project_login_event(&error).is_some());
    state.apply(&error);
    assert_eq!(state.last_error.as_deref(), Some("real legacy failure"));
    state.apply(&Event::ConnectingScoped { attempt: 1 });
    assert!(state.project_login_event(&error).is_none());
    state.apply(&error);
    assert_eq!(state.phase, Phase::Connecting);
    assert!(state.last_error.is_none());
}

#[cfg(test)]
mod w44_properties_quota_tests {
    use super::*;
    use crate::{cloud::{PropertiesQuota as Q, PropertiesQuotaStatus::*}, Event};
    fn fixture() -> State {
        let mut s = State { phase: Phase::LoggedIn, account: "fixture".into(),
            steam_id: 7, link: crate::Link::Online, ..Default::default() };
        s.apps = Some([10, 11].map(|app_id| (app_id, model::OwnedApp { app_id,
            cloud: Some(model::CloudConfig { quota: 999, ..Default::default() }), ..Default::default() })).into_iter().collect());
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 20 });
        s
    }
    #[test]
    fn w53_properties_files_receipts_stay_with_the_browse_visit() {
        use crate::cloud::{BrowseReceipt, BrowseVisit};

        let mut s = fixture();
        let app = 10;
        let quota_visit = (1, 5);
        s.begin_properties_quota(app, quota_visit, false).unwrap();
        s.apply(&Event::CloudSyncing { app_id: app });
        let comparison = s.cloud_pending_readout_stamp(app).unwrap();

        let old = BrowseVisit::new(7, 20, app).unwrap();
        let active = BrowseVisit::new(7, 20, app).unwrap();
        let row = model::CloudFile { raw: "synthetic.sav".into(), ..Default::default() };
        let late = BrowseReceipt::new(old.ticket(), Some(vec![row.clone()]));
        old.retire();
        let failed = BrowseReceipt::new(active.ticket(), None);
        let success = BrowseReceipt::new(active.ticket(), Some(vec![row]));

        for receipt in [&late, &failed, &success] {
            let event = Event::PropertiesFilesResult(receipt.clone());
            assert!(matches!(s.project_login_event(&event),
                Some(std::borrow::Cow::Borrowed(received)) if std::ptr::eq(received, &event)));
            s.apply(&event);
            assert_eq!(s.cloud_pending_readout_stamp(app), Some(comparison));
            assert!(!s.cloud.contains_key(&app));
            assert_eq!(s.properties_quota_status(app, quota_visit), Some(Pending));
        }
        assert!(active.read(&late, s.steam_id, s.launch_epoch, app).is_none());
        assert!(active.read(&failed, s.steam_id, s.launch_epoch, app).unwrap().1.is_none());
        assert_eq!(active.read(&success, s.steam_id, s.launch_epoch, app).unwrap().1.unwrap()[0].raw,
            "synthetic.sav");

        s.apply(&Event::LoggedIn { steam_id: 8, account: "other fixture".into() });
        s.apply(&Event::LaunchEpoch { owner: 8, epoch: 21 });
        s.apply(&Event::PropertiesFilesResult(success.clone()));
        assert!(active.read(&success, s.steam_id, s.launch_epoch, app).is_none());
        assert!(!s.cloud.contains_key(&app));
        assert!(s.cloud_pending_readout_stamp(app).is_none());
        assert!(s.properties_quota_status(app, quota_visit).is_none());
    }

    #[test]
    fn w44_properties_quota_same_visit_exact_reply_and_explicit_zero() {
        let mut s = fixture(); let v = (1, 5);
        let t = s.begin_properties_quota(10, v, false).unwrap();
        assert_eq!(s.properties_quota_status(10, v), Some(Pending));
        assert!(s.begin_properties_quota(10, v, false).is_none());
        assert!(s.begin_properties_quota(10, v, true).is_none());
        let used_only = Q { used: Some(0), limit: None };
        s.apply(&Event::PropertiesQuotaResult { ticket: t.clone(), result: Some(used_only) });
        assert_eq!(s.properties_quota_status(10, v), Some(Ready(used_only)));
        assert_eq!(used_only.available(), None);
        let retry = s.begin_properties_quota(10, v, true).unwrap();
        let zero = Q { used: Some(0), limit: Some(0) };
        s.finish_properties_quota(&t, Some(zero));
        assert_eq!(s.properties_quota_status(10, v), Some(Pending));
        s.finish_properties_quota(&retry, Some(zero)); s.finish_properties_quota(&retry, None);
        assert_eq!(s.properties_quota_status(10, v), Some(Ready(zero)));
        assert_eq!(zero.available(), Some(0));
        assert!(s.begin_properties_quota(10, v, true).is_none());
    }

    #[test]
    fn w52_properties_quota_catalog_withdrawal_cannot_revive_a_visit() {
        let mut s = fixture();
        let visit = (1, 2);
        let old = s.begin_properties_quota(10, visit, false).unwrap();
        let catalog: Vec<_> = s.apps.as_ref().unwrap().values().cloned().collect();
        // Neither event needs an intervening painter call to retire the ticket.
        s.apply(&Event::Apps(Vec::new()));
        s.apply(&Event::Apps(catalog));
        assert!(!old.current(7, 20));
        let new = s.begin_properties_quota(10, visit, false).unwrap();
        let result = Some(Q { used: Some(3), limit: Some(8) });
        s.apply(&Event::PropertiesQuotaResult { ticket: old, result });
        assert_eq!(s.properties_quota_status(10, visit), Some(Pending));
        s.apply(&Event::PropertiesQuotaResult { ticket: new, result });
        assert_eq!(s.properties_quota_status(10, visit), Some(Ready(result.unwrap())));
    }

    #[test]
    fn w52_properties_quota_typed_states_are_per_ticket_with_explicit_retry_only() {
        use crate::cloud::{PropertiesQuotaOutcome as R, PropertiesQuotaReadout as Readout,
            PropertiesQuotaReadStatus as Status};
        let mut s = fixture();
        let bytes = |used, limit| Readout { bytes: Q { used, limit },
            existing_files: None, max_files: None };
        let zero = R::Complete(bytes(Some(0), Some(0)));
        let cases = [
            (zero, false),
            (R::Partial(bytes(Some(0), None)), true),
            (R::Empty, true),
            (R::Conflict(bytes(Some(17), Some(3))), true),
            (R::TimedOut, true),
            (R::ServerUnavailable, true),
            (R::TransportUnavailable, true),
            (R::ScopeUnavailable, true),
            (R::PermissionDenied, false),
            (R::IdentityLost, false),
            (R::InvalidReply, true),
            (R::RequestFailed, true),
        ];
        for (idx, (outcome, can_retry)) in cases.into_iter().enumerate() {
            let visit = (1, idx as u64 + 1);
            let first = s.begin_properties_quota(10, visit, false).unwrap();
            assert_eq!(s.properties_quota_read_status(10, visit), Some(Status::Pending));
            s.apply(&Event::PropertiesQuotaTypedResult { ticket: first.clone(), outcome });
            assert_eq!(s.properties_quota_read_status(10, visit), Some(Status::Finished(outcome)));
            assert!(s.begin_properties_quota(10, visit, false).is_none(), "no automatic second request");
            assert_eq!(s.begin_properties_quota(10, visit, true).is_some(), can_retry);
            s.apply(&Event::PropertiesQuotaTypedResult { ticket: first, outcome: zero });
            assert_eq!(s.properties_quota_read_status(10, visit),
                Some(if can_retry { Status::Pending } else { Status::Finished(outcome) }));
        }
        let visit = (2, 1);
        let first = s.begin_properties_quota(10, visit, false).unwrap();
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 21 });
        s.apply(&Event::PropertiesQuotaTypedResult { ticket: first, outcome: zero });
        assert!(s.properties_quota_read_status(10, visit).is_none(), "retired identity publishes no quota");
    }

    #[test]
    fn w44_properties_quota_stale_game_visit_login_and_offline_never_revive() {
        let mut s = fixture(); let old = s.begin_properties_quota(10, (1, 2), false).unwrap();
        let new = s.begin_properties_quota(11, (1, 2), false).unwrap();
        s.finish_properties_quota(&old, None); assert!(!old.current(7,20));
        assert_eq!(s.properties_quota_status(11, (1, 2)), Some(Pending));
        assert_eq!(s.properties_quota_status(10, (1, 2)), None);
        let revisited = s.begin_properties_quota(11, (1, 3), false).unwrap();
        s.finish_properties_quota(&new, None);
        assert_eq!(s.properties_quota_status(11, (1, 3)), Some(Pending));
        s.finish_properties_quota(&revisited, None);
        assert_eq!(s.properties_quota_status(11, (1, 3)), Some(Failed));
        let retry = s.begin_properties_quota(11, (1, 3), true).unwrap();
        s.apply(&Event::Link(crate::Link::Offline));
        s.apply(&Event::Link(crate::Link::Online));
        s.finish_properties_quota(&retry, Some(Q { used: Some(1), limit: Some(5) }));
        assert!(s.properties_quota_status(11, (1, 3)).is_none());
        assert!(s.begin_properties_quota(11, (1, 3), false).is_none());
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 21 });
        let next = s.begin_properties_quota(11, (1, 3), false).unwrap(); assert!(!retry.same(&next));
        s.steam_id = 8; s.finish_properties_quota(&next, None);
        assert!(s.properties_quota_status(11, (1, 3)).is_none());
    }
}


#[cfg(test)]
mod w50_current_cloud_presentation_tests {
    use super::*;
    use CurrentCloudPresentation::*;

    fn login(state: &mut State, owner: SteamId, epoch: u64) {
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(crate::Link::Online));
    }
    fn begin(state: &mut State, app_id: AppId) {
        state.apply(&Event::CloudSyncing { app_id });
    }
    fn finish(state: &mut State, report: model::CloudReport) {
        state.apply(&Event::CloudReport { report, held_launch: None });
    }
    fn success(app_id: AppId) -> model::CloudReport {
        model::CloudReport { app_id, finished: 10, up_to_date: 1, ..Default::default() }
    }
    fn conflict(app_id: AppId) -> model::CloudReport {
        model::CloudReport { app_id, finished: 11,
            conflicts: vec![model::CloudConflict { name: "fixture".into(), local_size: 4,
                local_time: 1, cloud_time: 2, cloud_size: 8 }], ..Default::default() }
    }

    #[test]
    fn w50_cloud_presentation_requires_actual_current_begin_and_terminal() {
        let mut s = State::default();
        login(&mut s, 7, 9);
        s.cloud.insert(42, success(42)); // legacy display cache, no stamp
        s.cloud_syncing.insert(43); // no paired begin
        finish(&mut s, conflict(44)); // unpaired report, rejected by apply
        assert_eq!(s.current_cloud_presentation(42), None);
        assert_eq!(s.current_cloud_presentation(43), None);
        assert_eq!(s.current_cloud_presentation(44), None);
        assert_eq!(s.header_cloud_presentation(), None);

        begin(&mut s, 42);
        assert_eq!(s.current_cloud_presentation(42), Some(Syncing));
        assert_eq!(s.header_cloud_presentation(), Some(Syncing));
        finish(&mut s, success(42));
        assert_eq!(s.current_cloud_presentation(42), Some(Synchronized));
        assert_eq!(s.header_cloud_presentation(), None);
        finish(&mut s, conflict(42)); // duplicate terminal does not replace
        assert_eq!(s.current_cloud_presentation(42), Some(Synchronized));

        begin(&mut s, 42);
        s.cloud.insert(42, success(42)); // even a retained old result cannot win
        assert_eq!(s.current_cloud_presentation(42), Some(Syncing));
        finish(&mut s, model::CloudReport { app_id: 42, finished: 12, ..Default::default() });
        assert_eq!(s.current_cloud_presentation(42), None);
        begin(&mut s, 42);
        finish(&mut s, model::CloudReport { finished: 0, ..success(42) });
        assert_eq!(s.current_cloud_presentation(42), None);
        begin(&mut s, 42);
        finish(&mut s, success(42));
        s.cloud.insert(42, success(43)); // exact app match, not a foreign cached row
        assert_eq!(s.current_cloud_presentation(42), None);
    }

    #[test]
    fn w52_remote_play_retires_only_the_proven_app_success_without_changing_cloud_reports() {
        use CurrentCloudPresentation::*;
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        state.apply(&Event::Link(crate::Link::Online));
        let begin = |app_id| Event::CloudSyncing { app_id };
        let finish = |app_id| Event::CloudReport { report: model::CloudReport {
            app_id, finished: 100, up_to_date: 1, ..Default::default()
        }, held_launch: None };
        let remote = |owner, epoch, blocked, app_id| Event::OtherDevicePlaying {
            owner, epoch, blocked: Some(blocked), app_id,
        };
        for app in [42, 73] {
            state.apply(&begin(app));
            state.apply(&finish(app));
        }
        let first = state.cloud_readout_stamp(42).unwrap();
        for event in [remote(8, 3, true, Some(42)), remote(7, 2, true, Some(42)),
            remote(7, 3, true, None), remote(7, 3, true, Some(0))]
        {
            state.apply(&event);
            assert_eq!(state.current_cloud_presentation(42), Some(Synchronized));
        }

        state.apply(&remote(7, 3, true, Some(42)));
        assert_eq!(state.current_cloud_presentation(42), None);
        assert_eq!(state.cloud_readout_stamp(42), Some(first));
        assert!(!state.cloud_success_display_current(&first));
        assert_eq!(state.cloud.get(&42).unwrap().up_to_date, 1);
        assert_eq!(state.current_cloud_presentation(73), Some(Synchronized));

        state.apply(&begin(42));
        assert_eq!(state.current_cloud_presentation(42), Some(Syncing));
        state.apply(&remote(7, 3, false, Some(42)));
        state.apply(&finish(42));
        assert_eq!(state.current_cloud_presentation(42), None);
        state.apply(&begin(42));
        state.apply(&finish(42));
        assert_eq!(state.current_cloud_presentation(42), Some(Synchronized));
        assert!(state.cloud_success_display_current(&state.cloud_readout_stamp(42).unwrap()));

        state.apply(&begin(42));
        state.apply(&remote(7, 3, true, Some(42)));
        state.apply(&Event::CloudReport { report: model::CloudReport {
            app_id: 42, finished: 101,
            conflicts: vec![model::CloudConflict { name: "fixture".into(), ..Default::default() }],
            ..Default::default()
        }, held_launch: None });
        assert_eq!(state.current_cloud_presentation(42), Some(Conflict));
        assert_eq!(state.header_cloud_presentation(), Some(Conflict));
        state.apply(&Event::Link(crate::Link::Offline));
        state.apply(&Event::Link(crate::Link::Online));
        assert_eq!(state.current_cloud_presentation(42), None);
    }

    #[test]
    fn w50_cloud_presentation_errors_and_cancel_never_look_synchronized_or_conflicted() {
        let mut s = State::default();
        login(&mut s, 7, 9);
        begin(&mut s, 42);
        finish(&mut s, conflict(42));
        assert_eq!(s.current_cloud_presentation(42), Some(Conflict));
        assert_eq!(s.header_cloud_presentation(), Some(Conflict));
        for (reason, expected) in [
            ("Cloud read failed.", Some(Failed)),
            ("Cloud read timed out.", Some(Failed)),
            ("Steam Cloud sync was interrupted.", Some(Failed)),
            ("Cloud operation was cancelled before I/O", None),
            ("Cloud permission or target changed; operation interrupted.", None),
            ("Connection changed; cloud operation interrupted.", None),
        ] {
            begin(&mut s, 42);
            let mut report = conflict(42);
            report.up_to_date = 1; // partial counters do not prove success
            report.errors.push((String::new(), reason.into()));
            finish(&mut s, report);
            assert_eq!(s.current_cloud_presentation(42), expected, "{reason}");
            assert_eq!(s.header_cloud_presentation(), expected, "{reason}");
        }
        begin(&mut s, 42);
        finish(&mut s, model::CloudReport { review_changed: true, ..success(42) });
        assert_eq!(s.current_cloud_presentation(42), Some(Failed));
        begin(&mut s, 42);
        finish(&mut s, success(42));
        assert_eq!(s.current_cloud_presentation(42), Some(Synchronized));
        assert_eq!(s.header_cloud_presentation(), None);
    }

    #[test]
    fn w52_held_cloud_terminal_requires_current_review_and_launch_turn() {
        use crate::{LaunchArgs, LaunchOutcome, LaunchPhase, LaunchScope};

        let mut s = State::default();
        let old = LaunchScope { owner: 7, login_epoch: 9, app_id: 42, turn: 1, phase: LaunchPhase::Cloud };
        let start = |scope| Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun };
        let make_report = || model::CloudReport { review: Some(std::sync::Arc::new(())), ..conflict(42) };
        let origin = |scope: LaunchScope, report: &model::CloudReport, held| Event::CloudReviewOrigin {
            owner: scope.owner, epoch: scope.login_epoch, app_id: scope.app_id,
            report: report.review.as_ref().unwrap().clone(), origin: held,
        };
        let held = |report: &model::CloudReport| Event::CloudReport {
            report: report.clone(), held_launch: Some(LaunchArgs::user(String::new())),
        };
        let obsolete = make_report();
        login(&mut s, 7, 9);
        s.apply(&start(old));
        begin(&mut s, 42);
        s.apply(&origin(old, &obsolete, Some(old)));
        assert_eq!(s.current_cloud_launch_review_scope(&obsolete), Some(old));

        // The earlier token may still be cached when a new same-app launch
        // begins in the same authenticated epoch.
        let successor = LaunchScope { turn: 2, ..old };
        s.apply(&start(successor));
        s.apply(&held(&obsolete));
        assert_eq!(s.current_cloud_presentation(42), Some(Syncing));
        assert_eq!(s.launching, Some(42));
        assert!(s.cloud.get(&42).is_none());

        login(&mut s, 7, 10);
        let current = LaunchScope { login_epoch: 10, ..old };
        s.apply(&start(current));
        begin(&mut s, 42);
        s.apply(&origin(old, &obsolete, Some(old)));
        s.apply(&held(&obsolete));
        assert_eq!(s.current_cloud_presentation(42), Some(Syncing));
        assert_eq!(s.launching, Some(42));

        let fresh = make_report();
        s.apply(&origin(current, &fresh, None)); // a manual review is not a launch origin
        s.apply(&held(&fresh));
        assert_eq!(s.current_cloud_presentation(42), Some(Syncing));
        s.apply(&origin(current, &fresh, Some(current)));
        s.apply(&held(&fresh));
        assert_eq!(s.current_cloud_presentation(42), Some(Conflict));
        assert_eq!(s.launching, Some(42)); // report alone is not a launch transition
        s.apply(&Event::LaunchScoped { scope: current, outcome: LaunchOutcome::HeldCloudReview });
        assert_eq!(s.launching, None);
        assert_eq!(s.current_cloud_launch_review_scope(&fresh), Some(current));

        // A read-only refresh can replace the live held review in the same
        // scope. Exactly that new token, not a delayed prior report, wins.
        begin(&mut s, 42);
        let refreshed = make_report();
        s.apply(&origin(current, &refreshed, Some(current)));
        s.apply(&held(&fresh));
        assert_eq!(s.current_cloud_presentation(42), Some(Syncing));
        s.apply(&held(&refreshed));
        assert_eq!(s.current_cloud_presentation(42), Some(Conflict));
    }

    #[test]
    fn w50_cloud_presentation_header_priority_and_login_epoch_are_exact() {
        let mut s = State::default();
        login(&mut s, 7, 9);
        begin(&mut s, 42);
        begin(&mut s, 43);
        let mut failed = success(43);
        failed.errors.push((String::new(), "Cloud read failed.".into()));
        finish(&mut s, failed);
        assert_eq!(s.header_cloud_presentation(), Some(Failed));
        begin(&mut s, 44);
        finish(&mut s, conflict(44));
        assert_eq!(s.header_cloud_presentation(), Some(Conflict));
        begin(&mut s, 44);
        assert_eq!(s.current_cloud_presentation(44), Some(Syncing));
        assert_eq!(s.header_cloud_presentation(), Some(Failed));
        begin(&mut s, 43);
        assert_eq!(s.header_cloud_presentation(), Some(Syncing));
        finish(&mut s, success(42));
        finish(&mut s, success(43));
        finish(&mut s, success(44));
        assert_eq!(s.current_cloud_presentation(42), Some(Synchronized));
        assert_eq!(s.header_cloud_presentation(), None);

        s.apply(&Event::Link(crate::Link::Offline));
        assert_eq!(s.current_cloud_presentation(42), None);
        s.apply(&Event::Link(crate::Link::Online));
        begin(&mut s, 42); // Online alone is not a new authenticated epoch
        finish(&mut s, conflict(42));
        assert_eq!(s.current_cloud_presentation(42), None);
        assert_eq!(s.header_cloud_presentation(), None);
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        finish(&mut s, conflict(42)); // old terminal after generation change
        assert_eq!(s.header_cloud_presentation(), None);
        begin(&mut s, 42);
        finish(&mut s, conflict(42));
        assert_eq!(s.current_cloud_presentation(42), Some(Conflict));

        login(&mut s, 8, 11);
        begin(&mut s, 43);
        finish(&mut s, success(43));
        assert_eq!(s.current_cloud_presentation(42), None);
        assert_eq!(s.current_cloud_presentation(43), Some(Synchronized));
        login(&mut s, 7, 12); // A -> B -> A, neither prior owner's app receipt revives
        finish(&mut s, conflict(42));
        assert_eq!(s.current_cloud_presentation(42), None);
        assert_eq!(s.current_cloud_presentation(43), None);
        assert_eq!(s.header_cloud_presentation(), None);
        begin(&mut s, 42);
        assert_eq!(s.header_cloud_presentation(), Some(Syncing));
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert_eq!(s.header_cloud_presentation(), None);
    }
}

#[cfg(test)]
#[test]
fn w52_profile_avatar_motion_witness_retires_on_same_account_and_transport_loss() {
    let mut state=State::default();
    let profile=Event::Profile(ProfileInfo {
        steam_id: 22, animated_avatar: Some("fixture-avatar".into()), avatar_frame: Some("fixture-frame".into()),
        ..Default::default()
    });
    state.apply(&Event::LoggedIn{steam_id: 11,account:"fixture".into()});
    state.apply(&Event::LaunchEpoch{owner:11,epoch:7});
    state.apply(&Event::Link(crate::Link::Online));
    state.apply(&profile);
    assert!(state.profiles.get(&22).is_some());
    assert_eq!(state.current_profile_avatar_motion(22),Some((Some("fixture-avatar"),Some("fixture-frame"))));
    assert!(state.current_profile_avatar_motion(23).is_none());
    state.apply(&Event::Link(crate::Link::Offline));
    assert!(state.profiles.get(&22).is_none()); // retire_private_social clears the ordinary cache
    assert!(state.avatar_motion_identity.is_none());
    assert!(state.avatar_motion_profiles.is_empty());
    assert!(state.current_profile_avatar_motion(22).is_none());

    // A retired production transport cannot enqueue its old Profile event
    // after Offline (the LoginEvents sink is closed before that Link event).
    // With no new read, Online alone revives neither ordinary cache nor motion.
    state.apply(&Event::Link(crate::Link::Online));
    assert!(state.profiles.get(&22).is_none());
    assert!(state.current_profile_avatar_motion(22).is_none());
    state.apply(&Event::Link(crate::Link::Offline));

    // Deliberately bypass that actor gate with a raw reducer event. The
    // legacy cache accepts it; its metadata must never become a motion proof.
    state.apply(&profile);
    assert!(state.profiles.get(&22).is_some());
    assert!(state.avatar_motion_profiles.is_empty());
    assert!(state.current_profile_avatar_motion(22).is_none());
    state.apply(&Event::Link(crate::Link::Online));
    assert!(state.current_profile_avatar_motion(22).is_none());
    state.apply(&Event::LaunchEpoch{owner:11,epoch:7}); // retired/duplicate epoch
    assert!(state.avatar_motion_identity.is_none());
    assert!(state.current_profile_avatar_motion(22).is_none());
    state.apply(&Event::LoggedIn{steam_id:11,account:"fixture".into()});
    state.apply(&profile); // no fresh epoch, even the same account
    assert!(state.avatar_motion_profiles.is_empty());
    assert!(state.current_profile_avatar_motion(22).is_none());
    state.apply(&Event::LaunchEpoch{owner:11,epoch:8});
    assert_eq!(state.avatar_motion_identity,Some((11,8)));
    assert!(state.avatar_motion_profiles.is_empty());
    assert!(state.current_profile_avatar_motion(22).is_none());
    let fresh_profile=Event::Profile(ProfileInfo {
        steam_id: 22, animated_avatar: Some("fresh-avatar".into()), avatar_frame: Some("fresh-frame".into()),
        ..Default::default()
    });
    state.apply(&fresh_profile);
    assert_eq!(state.current_profile_avatar_motion(22),Some((Some("fresh-avatar"),Some("fresh-frame"))));
    assert!(state.current_profile_avatar_motion(23).is_none());
    state.apply(&Event::LoggedIn{steam_id:33,account:"other".into()});
    assert!(state.profiles.get(&22).is_none());
    assert!(state.avatar_motion_identity.is_none());
    assert!(state.avatar_motion_profiles.is_empty());
    assert!(state.current_profile_avatar_motion(22).is_none());
}

#[cfg(test)]
mod m27b_direct_history_tests {
    use super::*;
    use crate::{friend_history_cursor::Window, Command, Event, Link};
    fn state() -> State {
        let mut s=State::default();
        s.phase=Phase::LoggedIn; s.account="fixture".into(); s.steam_id=11;
        s.launch_epoch=4; s.link=Link::Online; s.friends.insert(12,Relationship::Friend); s
    }
    fn msg(from:SteamId,t:u32,text:&str)->ChatMessage {
        ChatMessage{friend:12,from,time:t.into(),text:text.into(),invite:None,group_invite:None,media:vec![]}
    }
    fn event(r:crate::friend_history_cursor::Read, input:&[(u32,u32,SteamId,&str)],more:bool)->Event {
        Event::DirectHistoryPage{read:r,more,rows:Some(input.iter().map(|&(t,o,f,s)|((t,o),msg(f,t,s))).collect())}
    }
    #[test]
    fn m27b_real_reducer_to_older_command_and_same_second_prepend() {
        let mut ui=state();let mut actor=Window::default();let first=actor.recent(11,4,12,1).unwrap();
        ui.apply(&Event::DirectHistoryStarted(first));
        ui.apply(&Event::Message(msg(11,22,"out")));
        ui.apply(&event(first,&[(20,2,12,"two"),(24,0,11,"out")],true));
        assert_eq!(actor.finish(first,Some((20,2)),true,true),Some(true));
        assert!(ui.older_friend_history(13,(20,2)).is_none());
        assert!(ui.older_friend_history(12,(20,1)).is_none());
        let Some(Command::ReadOlderDirectHistory(front))=ui.older_friend_history(12,(20,2)) else {panic!("missing real entry")};
        let next=actor.older(front,2).unwrap();
        ui.apply(&Event::DirectHistoryStarted(next));
        ui.apply(&event(next,&[(18,0,12,"old"),(20,0,12,"same"),(20,1,12,"same")],false));
        assert_eq!(ui.friend_history_page(12),(Some((18,0)),false,None));
        assert_eq!(ui.chats.get(&12).unwrap().iter().map(|m|m.text.as_str()).collect::<Vec<_>>(),["old","same","same","two","out"]);
        assert_eq!(ui.unread.get(&12),None);
        ui.apply(&event(first,&[(18,0,12,"obsolete")],false)); // late recent cannot resurrect/replace
        assert_eq!(ui.chats.get(&12).unwrap().len(),5);
        let refresh=actor.recent(11,4,12,3).unwrap();
        ui.apply(&Event::DirectHistoryStarted(refresh));
        ui.apply(&event(refresh,&[(20,0,12,"same"),(24,0,11,"out")],false));
        assert_eq!(ui.chats.get(&12).unwrap().iter().map(|m|m.text.as_str()).collect::<Vec<_>>(),["same","out"]);
    }
    #[test]
    fn m27b_failed_page_retry_then_revoke_blocks_old_response_after_readd() {
        let mut ui=state();let mut actor=Window::default();let first=actor.recent(11,4,12,1).unwrap();
        ui.apply(&Event::DirectHistoryStarted(first));ui.apply(&event(first,&[(17,1,12,"recent")],true));
        assert_eq!(actor.finish(first,Some((17,1)),true,true),Some(true));
        let Some(Command::ReadOlderDirectHistory(f))=ui.older_friend_history(12,(17,1)) else {panic!("no page")};
        let next=actor.older(f,2).unwrap();ui.apply(&Event::DirectHistoryStarted(next));
        ui.apply(&Event::DirectHistoryPage{read:next,rows:None,more:false});
        assert_eq!(ui.friend_history_page(12),(Some((17,1)),true,Some(2)));
        let Some(Command::ReadOlderDirectHistory(retry))=ui.older_friend_history(12,(17,1)) else {panic!("no retry")};
        let next=actor.older(retry,3).unwrap();ui.apply(&Event::DirectHistoryStarted(next));
        ui.apply(&Event::Friends(vec![(12,Relationship::Blocked)]));
        ui.apply(&Event::Friends(vec![(12,Relationship::Friend)]));
        ui.apply(&event(next,&[(1,0,12,"stale")],false));
        assert!(ui.older_friend_history(12,(17,1)).is_none());
        assert!(ui.chats.get(&12).is_none());assert_eq!(ui.unread.get(&12),None);
    }
}

#[cfg(test)]
mod m35c_profile_review_retry_tests {
    use crate::{Event, Link, State};

    fn total(state: &State, request: &crate::ProfileReviewRequest) -> Option<u32> {
        state.scoped_profile_review_for(request).and_then(|result| result.as_ref().ok()).map(|r| r.total)
    }

    #[test]
    fn m36p_ordinary_profile_receipts_match_current_admission_connection_and_order(){
        use std::sync::Arc;
        let mut state=State::default();
        let (viewer,subject,login,page)=(7,9,8,2);
        state.apply(&Event::LoggedIn{steam_id:viewer,account:"fixture".into()});
        state.apply(&Event::LaunchEpoch{owner:viewer,epoch:login});
        state.apply(&Event::Link(Link::Online));
        let connection=Arc::new(());
        let start=|connection:&Arc<()>,login,order|crate::ProfileReviewRead{
            viewer,login,subject,page,order,connection:Arc::downgrade(connection),
            accepted:Default::default(),result:None};
        let finish=|mut read:crate::ProfileReviewRead,result|{
            read.result=Some(result);Event::ProfileReviewsCurrent(read)
        };
        let success=|total|Ok(model::UserReviews{total,items:vec![]});
        let a=start(&connection,login,1);
        let b=start(&connection,login,2);
        state.apply(&Event::ProfileReviewsCurrent(a.clone()));
        state.apply(&Event::ProfileReviewsCurrent(b.clone()));
        state.apply(&finish(a.clone(),success(1)));
        assert!(state.reviews.get(&(subject,page)).is_none());
        state.apply(&finish(b.clone(),Err("synthetic current error".into())));
        assert!(matches!(state.reviews.get(&(subject,page)),Some(Err(e)) if e=="synthetic current error"));
        state.apply(&finish(a.clone(),success(2)));
        state.apply(&finish(b.clone(),success(3)));
        assert!(matches!(state.reviews.get(&(subject,page)),Some(Err(e)) if e=="synthetic current error"));
        let c=start(&connection,login,3);
        state.apply(&Event::ProfileReviewsCurrent(c.clone()));
        let terminal=finish(c.clone(),success(4));
        state.apply(&terminal);
        let Event::ProfileReviewsCurrent(done)=&terminal else{panic!("current ordinary terminal")};
        assert!(state.ordinary_profile_review_applied(done));
        assert_eq!(done.terminal_scope_for(viewer),Some((viewer,login,subject,page)));
        // A duplicate terminal cannot re-release a marker or replace data,
        // even with the same shared receipt identity and different payload.
        state.apply(&finish(c.clone(),Err("duplicate current".into())));
        assert!(!state.ordinary_profile_review_applied(done));
        assert!(done.terminal_scope_for(viewer).is_none());
        state.apply(&Event::Reviews{steam_id:subject,page,result:Err("unscoped late".into())});
        assert_eq!(state.reviews.get(&(subject,page)).unwrap().as_ref().unwrap().total,4);
        state.apply(&Event::Link(Link::Reconnecting{attempt:1,retry_in:1}));
        assert!(state.reviews.get(&(subject,page)).is_none());
        assert!(!state.ordinary_profile_review_applied(&c));
        state.apply(&finish(c.clone(),success(5)));
        assert!(state.reviews.get(&(subject,page)).is_none());
        drop(connection); // actor's sole strong current-connection token
        state.apply(&Event::Link(Link::Online));
        let new=Arc::new(());
        let fresh=start(&new,login,1);
        state.apply(&Event::ProfileReviewsCurrent(c.clone()));
        state.apply(&finish(c.clone(),Err("late disconnected".into())));
        state.apply(&Event::ProfileReviewsCurrent(fresh.clone()));
        state.apply(&finish(fresh.clone(),success(6)));
        assert_eq!(state.reviews.get(&(subject,page)).unwrap().as_ref().unwrap().total,6);
        state.apply(&Event::LoggedIn{steam_id:viewer,account:"fixture".into()});
        state.apply(&Event::LaunchEpoch{owner:viewer,epoch:login+1});
        state.apply(&finish(fresh.clone(),Err("old login".into())));
        assert!(state.reviews.get(&(subject,page)).is_none());
        let last=Arc::new(());
        let verified=start(&last,login+1,1);
        state.apply(&Event::ProfileReviewsCurrent(verified.clone()));
        state.apply(&finish(verified.clone(),success(7)));
        assert_eq!(state.reviews.get(&(subject,page)).unwrap().as_ref().unwrap().total,7);
        let mut demo=State::default();
        demo.apply(&Event::LoggedIn{steam_id:7,account:"demo".into()});
        demo.apply(&Event::Reviews{steam_id:subject,page,result:success(8)});
        assert_eq!(demo.reviews.get(&(subject,page)).unwrap().as_ref().unwrap().total,8);
    }

    #[test]
    fn explicit_profile_review_receipts_are_exact_one_shot_and_retire() {
        let mut state = State::default();
        let viewer = 7;
        let subject = 9;
        let login = 8;
        let page = 2;
        state.apply(&Event::LoggedIn { steam_id: viewer, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        assert!(state.begin_profile_review_retry(subject, page).is_none());
        state.apply(&Event::LaunchEpoch { owner: viewer, epoch: login });
        let success = |request: &crate::ProfileReviewRequest, total| Event::ProfileReviewsScoped {
            request: request.clone(), result: Ok(model::UserReviews { total, items: vec![] }),
        };
        // Ordinary sidebar remains independent from the explicit retry.
        let connection=std::sync::Arc::new(());
        let mut ordinary=crate::ProfileReviewRead{viewer,login,subject,page,order:1,
            connection:std::sync::Arc::downgrade(&connection),accepted:Default::default(),result:None};
        state.apply(&Event::ProfileReviewsCurrent(ordinary.clone()));
        ordinary.result=Some(Ok(model::UserReviews{total:10,items:vec![]}));
        state.apply(&Event::ProfileReviewsCurrent(ordinary));
        let (old_owner, old) = state.begin_profile_review_retry(subject, page).unwrap();
        let (_new_owner, new) = state.begin_profile_review_retry(subject, page).unwrap();
        assert_eq!(old.scope(), new.scope());
        assert!(!old.same_request(&new));
        drop(old_owner);
        state.apply(&success(&old, 11));
        assert!(state.scoped_profile_review_for(&old).is_none());
        assert!(state.scoped_profile_review_for(&new).is_none());
        state.apply(&success(&new, 12));
        state.apply(&success(&old, 13));
        state.apply(&success(&new, 14)); // duplicate terminal cannot replace 12
        assert_eq!(total(&state, &new), Some(12));
        assert_eq!(state.reviews.get(&(subject, page)).unwrap().as_ref().unwrap().total, 10);
        let (_other_owner, other) = state.begin_profile_review_retry(subject + 1, page + 1).unwrap();
        state.apply(&success(&other, 15));
        assert_eq!(total(&state, &new), Some(12));
        assert_eq!(total(&state, &other), Some(15));

        // Even if the view keeps both strong handles or a State clone
        // alive during transport loss, their connection is revoked.
        let _old_state = state.clone();
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
        assert!(state.scoped_profile_reviews.is_empty());
        assert!(!new.live());
        assert!(state.begin_profile_review_retry(subject, page).is_none());
        state.apply(&success(&new, 16));
        state.apply(&Event::Link(Link::Online));
        let (fresh_owner, fresh) = state.begin_profile_review_retry(subject, page).unwrap();
        assert_eq!(fresh.scope(), new.scope());
        state.apply(&success(&new, 17));
        assert!(state.scoped_profile_review_for(&fresh).is_none());
        state.apply(&success(&fresh, 18));
        assert_eq!(total(&state, &fresh), Some(18));
        drop(fresh_owner);
        state.apply(&success(&fresh, 19));
        assert!(state.scoped_profile_review_for(&fresh).is_none());
        assert!(state.scoped_profile_reviews.is_empty());

        let (_pending_owner, pending) = state.begin_profile_review_retry(subject, page).unwrap();
        state.apply(&Event::LoggedIn { steam_id: viewer, account: "fixture".into() });
        assert!(!pending.live());
        assert!(state.begin_profile_review_retry(subject, page).is_none(), "old numeric login not rearmed");
        state.apply(&Event::LaunchEpoch { owner: viewer, epoch: login + 1 });
        let (_new_login_owner, new_login) = state.begin_profile_review_retry(subject, page).unwrap();
        state.apply(&success(&pending, 20));
        assert!(state.scoped_profile_review_for(&new_login).is_none());
        state.apply(&Event::LoggedIn { steam_id: viewer + 1, account: "other fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: viewer + 1, epoch: login + 2 });
        state.apply(&success(&new_login, 21));
        assert!(state.scoped_profile_reviews.is_empty());
    }
}

#[cfg(test)]
mod m29b_review_cache_tests {
    use crate::{Event, State};
    use std::collections::HashMap;
    use std::sync::Arc;

    fn review_cache_entries(
        state: &State,
    ) -> HashMap<(model::AppId, model::ReviewFilter), Result<model::AppReviews, String>> {
        state.app_reviews.iter().map(|(&key, value)| (key, value.clone())).collect()
    }

    #[test]
    fn scoped_review_receipts_do_not_publish_or_replace_store_pages() {
        let mut state = State::default();
        let owner = Arc::new(());
        let request = Arc::downgrade(&owner);
        let scoped_page = model::AppReviews {
            label: "window".into(),
            cursor: Some("window-next".into()),
            ..Default::default()
        };
        state.apply(&Event::AppReviewsScoped {
            request: request.clone(),
            result: Ok(scoped_page.clone()),
        });
        assert!(state.app_reviews.is_empty());
        assert_eq!(state.scoped_app_reviews_for(&owner), Some(&Ok(scoped_page.clone())));
        assert!(state.scoped_app_reviews_for(&Arc::new(())).is_none());

        let filter = model::ReviewFilter::default();
        let store_page = model::AppReviews { label: "store".into(), ..Default::default() };
        let expected_store: Result<model::AppReviews, String> = Ok(store_page.clone());
        state.apply(&Event::AppReviews {
            app_id: 41,
            filter,
            more: false,
            result: Ok(store_page),
        });
        let before = review_cache_entries(&state);
        assert_eq!(state.app_reviews.len(), 1);
        assert_eq!(state.app_reviews.get(&(41, filter)), Some(&expected_store));
        assert_eq!(before.get(&(41, filter)), Some(&expected_store));

        state.apply(&Event::AppReviewsScoped {
            request: request.clone(),
            result: Ok(scoped_page.clone()),
        });
        assert_eq!(state.app_reviews.len(), 1);
        assert_eq!(state.app_reviews.get(&(41, filter)), Some(&expected_store));
        assert_eq!(review_cache_entries(&state), before);

        drop(owner);
        state.apply(&Event::AppReviewsScoped {
            request: request.clone(),
            result: Err("late window".into()),
        });
        assert!(state.scoped_app_reviews.is_empty());
        assert_eq!(state.app_reviews.len(), 1);
        assert_eq!(state.app_reviews.get(&(41, filter)), Some(&expected_store));
        assert_eq!(review_cache_entries(&state), before);

        let positive_filter = model::ReviewFilter {
            kind: model::ReviewKind::Positive,
            ..filter
        };
        let positive_page = model::AppReviews { label: "positive".into(), ..Default::default() };
        let expected_positive: Result<model::AppReviews, String> = Ok(positive_page.clone());
        state.apply(&Event::AppReviews {
            app_id: 41,
            filter: positive_filter,
            more: false,
            result: Ok(positive_page),
        });
        let after_switch = review_cache_entries(&state);
        assert_eq!(state.app_reviews.len(), 2);
        assert_eq!(state.app_reviews.get(&(41, filter)), Some(&expected_store));
        assert_eq!(state.app_reviews.get(&(41, positive_filter)), Some(&expected_positive));
        assert_ne!(after_switch, before);

        state.apply(&Event::AppReviewsScoped { request, result: Ok(scoped_page) });
        assert_eq!(state.app_reviews.len(), 2);
        assert_eq!(review_cache_entries(&state), after_switch);
    }
}

#[cfg(test)]
#[test]
fn w53_recent_players_projection_keeps_latest_admitted_rows_and_local_coplay() {
    use crate::RecentPlayersReadTicket as T;
    let mut s = State::default();
    s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    s.apply(&Event::LaunchEpoch { owner: 7, epoch: 8 });
    s.apply(&Event::Link(crate::Link::Online));
    s.apply(&Event::CoplayRecorded { steam_id: 19, app_id: 10, time: 50 });
    let r1 = T { owner: 7, epoch: 8, ordinal: 1 };
    let r2 = T { ordinal: 2, ..r1 };
    let r3 = T { ordinal: 3, ..r1 };
    let r4 = T { ordinal: 4, ..r1 };
    let players = vec![model::RecentPlayer { steam_id: 21, name: "fixture-latest".into(), ..Default::default() }];
    let seeded = vec![model::RecentPlayer { steam_id: 22, name: "fixture-prior".into(), ..Default::default() }];
    let started = |ticket| Event::RecentPlayersStarted { ticket };
    let finished = |ticket, result| Event::RecentPlayers { ticket, result };
    // Never-admitted/zero/wrong owner or wrong login cannot install a result.
    s.apply(&finished(r2, Ok(players.clone())));
    assert!(s.recent_players.is_none());
    for invalid in [T{owner:8,..r1},T{epoch:9,..r1},T{ordinal:0,..r1}] {
        s.apply(&started(invalid));
        s.apply(&finished(invalid, Ok(players.clone())));
        assert!(s.recent_players.is_none());
    }
    s.apply(&started(r1));
    s.apply(&finished(r1, Ok(seeded.clone())));
    assert_eq!(s.recent_players, Some(Ok(seeded.clone())));
    s.apply(&started(r2));
    s.apply(&started(r3));
    // Even before the current terminal, an older successful/failed/empty read
    // is no longer authoritative and cannot flicker the displayed cache.
    s.apply(&finished(r2, Ok(Vec::new())));
    assert_eq!(s.recent_players, Some(Ok(seeded)));
    s.apply(&finished(r3, Ok(players.clone())));
    for result in [Err("late failure".into()), Ok(Vec::new())] {
        s.apply(&finished(r2, result));
        assert_eq!(s.recent_players, Some(Ok(players.clone())));
    }
    s.apply(&started(r2)); // replayed begin cannot reset the frontier
    s.apply(&finished(r3, Err("duplicate".into())));
    assert_eq!(s.recent_players, Some(Ok(players)));
    s.apply(&started(r4));
    s.apply(&finished(r4, Err("current failure".into())));
    assert_eq!(s.recent_players, Some(Err("current failure".into())));
    let r5 = T { ordinal: 5, ..r1 };
    s.apply(&started(r5));
    s.apply(&finished(r5, Ok(Vec::new())));
    assert_eq!(s.recent_players, Some(Ok(Vec::new())));
    assert_eq!(s.session_coplay, vec![(19,10,50)]);
}

#[cfg(test)]
#[test]
fn w53_recent_players_login_boundary_rejects_late_begin_and_finish() {
    use crate::RecentPlayersReadTicket as T;
    let mut s = State::default();
    let login = |owner| Event::LoggedIn { steam_id: owner, account: "fixture".into() };
    s.apply(&login(7));
    s.apply(&Event::LaunchEpoch { owner: 7, epoch: 8 });
    s.apply(&Event::Link(crate::Link::Online));
    let old = T{owner:7,epoch:8,ordinal:9};
    let start = |ticket|Event::RecentPlayersStarted{ticket};
    let end = |ticket|Event::RecentPlayers{ticket,result:Ok(vec![model::RecentPlayer {
        steam_id:21,name:"fixture".into(),..Default::default()
    }])};
    s.apply(&start(old));
    s.apply(&login(7)); // same owner, before numeric epoch
    s.apply(&start(old));
    s.apply(&end(old));
    assert!(s.recent_players.is_none());
    s.apply(&Event::LaunchEpoch {owner:7,epoch:9});
    let current=T{epoch:9,ordinal:1,..old};
    s.apply(&start(current));
    s.apply(&end(old));
    assert!(s.recent_players.is_none());
    s.apply(&end(current));
    assert!(matches!(&s.recent_players,Some(Ok(rows)) if rows.len()==1));
    s.apply(&Event::CoplayRecorded{steam_id:19,app_id:10,time:50});
    s.apply(&Event::Link(crate::Link::Reconnecting{attempt:1,retry_in:0}));
    s.apply(&Event::Link(crate::Link::Online)); // no new LaunchEpoch yet
    let stale=T{ordinal:2,..current};
    s.apply(&start(stale));
    s.apply(&Event::RecentPlayers{ticket:stale,result:Err("late".into())});
    assert!(matches!(&s.recent_players,Some(Ok(rows)) if rows.len()==1));
    assert_eq!(s.session_coplay,vec![(19,10,50)]);
    s.apply(&Event::LoggedOut{reason:"fixture".into()});
    s.apply(&login(7));
    s.apply(&Event::LaunchEpoch{owner:7,epoch:9}); // retained epoch floor rejects replay
    s.apply(&Event::Link(crate::Link::Online));
    s.apply(&start(stale));
    s.apply(&end(stale));
    assert!(s.recent_players.is_none());
    assert!(s.session_coplay.is_empty());
    s.apply(&login(8));
    s.apply(&Event::LaunchEpoch{owner:8,epoch:10});
    let fresh=T{owner:8,epoch:10,ordinal:1};
    s.apply(&start(fresh));
    s.apply(&end(current));
    assert!(s.recent_players.is_none());
    s.apply(&end(fresh));
    assert!(matches!(&s.recent_players,Some(Ok(rows)) if rows.len()==1));
}


#[cfg(test)]
mod support_read_order_tests {
    use super::*;
    use crate::{Link, support::{ReadHandle, ReadRequest, ReadResult, ReadTarget}};

    fn authenticate(state: &mut State, owner: SteamId, epoch: u64) {
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(Link::Online));
    }

    fn start(state: &mut State, read: &ReadRequest) {
        state.apply(&Event::SupportReadStarted { read: read.clone() });
    }

    fn finish(state: &mut State, read: &ReadRequest, result: ReadResult) {
        state.apply(&Event::SupportReadFinished { read: read.clone(), result });
    }

    #[test]
    fn w53_support_state_rejects_inverted_same_id_late_starts_and_duplicate_terminals() {
        let mut st = State::default();
        authenticate(&mut st, 42, 1);
        let l1 = ReadHandle::new(42, 1, ReadTarget::List).unwrap();
        let l2 = ReadHandle::new(42, 1, ReadTarget::List).unwrap();
        let d1 = ReadHandle::new(42, 1, ReadTarget::Ticket("HT-SAME".into())).unwrap();
        let d2 = ReadHandle::new(42, 1, ReadTarget::Ticket("HT-SAME".into())).unwrap();
        for read in [&l1, &d1, &l2, &d2, &l1, &d1] { start(&mut st, read.request()); }
        // Hold *both* guards intentionally: latest exact admission must suffice,
        // not merely the ordinary UI dropping the previous lease.
        finish(&mut st, l1.request(), ReadResult::List(Err("old list".into())));
        finish(&mut st, d1.request(), ReadResult::Ticket(Err("old detail".into())));
        finish(&mut st, d2.request(), ReadResult::List(Err("cross lane".into())));
        assert!(st.support_tickets.is_none());
        assert!(st.support_messages.is_empty());
        assert!(!st.support_read_finished(d2.request()));
        finish(&mut st, d2.request(), ReadResult::Ticket(Ok(Vec::new())));
        assert!(st.support_read_finished(d2.request()));
        assert!(!st.support_read_finished(l2.request()));
        start(&mut st, d2.request());
        finish(&mut st, d2.request(), ReadResult::Ticket(Err("duplicate".into())));
        finish(&mut st, l2.request(), ReadResult::List(Ok(Vec::new())));
        finish(&mut st, l1.request(), ReadResult::List(Err("late duplicate".into())));
        assert!(matches!(&st.support_messages["HT-SAME"], Ok(rows) if rows.is_empty()));
        assert!(matches!(&st.support_tickets, Some(Ok(rows)) if rows.is_empty()));
        assert!(st.support_read_finished(l2.request()));
    }

    #[test]
    fn w53_support_state_requires_new_epoch_on_reconnect_same_owner_login_and_switch() {
        let mut st = State::default();
        authenticate(&mut st, 42, 1);
        let view = ReadHandle::new(42, 1, ReadTarget::List).unwrap();
        start(&mut st, view.request());
        st.apply(&Event::Link(Link::Offline));
        st.apply(&Event::Link(Link::Online));
        st.apply(&Event::LaunchEpoch { owner: 42, epoch: 1 });
        assert_eq!(st.support_read_scope(), None);
        start(&mut st, view.request());
        finish(&mut st, view.request(), ReadResult::List(Err("old transport".into())));
        assert!(st.support_tickets.is_none());

        st.apply(&Event::LaunchEpoch { owner: 42, epoch: 2 });
        let fresh = ReadHandle::new(42, 2, ReadTarget::List).unwrap();
        start(&mut st, fresh.request());
        st.apply(&Event::LoggedIn { steam_id: 42, account: "fixture".into() });
        assert_eq!(st.support_read_scope(), None);
        finish(&mut st, fresh.request(), ReadResult::List(Err("old login".into())));
        assert!(st.support_tickets.is_none());
        st.apply(&Event::LoginCancelled);
        authenticate(&mut st, 43, 2);
        assert_eq!(st.support_read_scope(), None, "retired epoch cannot rebind after full reset");
        authenticate(&mut st, 43, 3);
        let current = ReadHandle::new(43, 3, ReadTarget::List).unwrap();
        start(&mut st, current.request());
        finish(&mut st, view.request(), ReadResult::List(Err("old owner".into())));
        st.apply(&Event::SupportTickets(Err("unscoped diagnostic".into())));
        st.apply(&Event::DemoSupportTickets(Vec::new()));
        assert!(st.support_tickets.is_none());
        finish(&mut st, current.request(), ReadResult::List(Ok(Vec::new())));
        assert!(matches!(&st.support_tickets, Some(Ok(rows)) if rows.is_empty()));
    }
}

#[cfg(test)]
mod m54j_room_ticket_tests {
    use super::*;
    use crate::{
        GroupHistoryOutcome as Outcome, GroupHistoryReadTicket as Ticket, GroupHistoryStatus as Status,
        chat_groups::{ActiveGroups, observe_history_navigation, install_synthetic_history_roster},
        session::community_order,
    };

    #[test]
    fn m54j_revisited_room_rejects_old_pages_without_marking_rooms_read() {
        let owner = 101;
        let epoch = community_order();
        let (group, sibling, a, b) = (41, 88, 9, 10);
        let channel = |id| model::ChatRoomChannel { id, time_last_ack: 20, ..Default::default() };
        let joined = |id, time_joined, rooms| ChatGroup {
            id, time_joined, my_rank: 20, default_role_id: 7, rooms,
            role_actions: vec![model::ChatRoleActions {
                role_id: 7, can_view_history: true, ..Default::default()
            }],
            ..Default::default()
        };
        let original = joined(group, 10, vec![channel(a), channel(b)]);
        let other = joined(sibling, 11, vec![channel(a)]);
        let active = ActiveGroups::default();
        active.bind_history_view(owner, epoch);
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(crate::Link::Online));
        let roster = |state: &mut State, groups: Vec<ChatGroup>| {
            assert!(install_synthetic_history_roster(&active, &groups));
            state.apply(&Event::ChatGroups(groups));
        };
        roster(&mut state, vec![original.clone(), other.clone()]);
        let row = |group_id, chat_id, from, time, ordinal| GroupMessage {
            group_id, chat_id, from, time, ordinal, text: format!("row {time}/{ordinal}"),
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: Vec::new(), mentioned_me: false, media: Vec::new(),
        };
        for message in [row(group, a, 202, 50, 2), row(group, b, 303, 45, 1),
            row(sibling, a, 404, 70, 1)] {
            state.apply(&Event::GroupMessage(message));
        }
        assert_eq!(state.total_unread(), 3);
        let request = |state: &mut State, room, before| {
            let order = community_order();
            let read = active.history_request(group, room, order).unwrap();
            let (group, room, membership, visit) = read.turn();
            let ticket = Ticket { owner, epoch, group, room, before, order, membership, visit };
            state.apply(&Event::GroupHistoryReadback { ticket, outcome: Outcome::Loading });
            ticket
        };
        let page = |state: &mut State, ticket, more, messages| {
            state.apply(&Event::GroupHistoryReadback { ticket, outcome: Outcome::Page { more, messages } });
        };

        let old_a = request(&mut state, a, None);
        observe_history_navigation(owner, epoch, Some((group, b)), false);
        // The old Loading entry still exists; navigation alone must revoke it.
        page(&mut state, old_a, false, vec![row(group, a, 202, 30, 1)]);
        assert_eq!(state.group_messages.get(&(group, a)).unwrap().len(), 1, "retired room page");
        let current_b = request(&mut state, b, None);
        page(&mut state, current_b, false, vec![row(group, a, 303, 32, 1)]);
        assert_eq!(state.group_history_status(group, b, None), Some((current_b.order, Status::Loading)));
        page(&mut state, current_b, false, vec![row(group, b, 303, 40, 1)]);
        assert_eq!(state.total_unread(), 3, "history alone must not acknowledge");

        let current_a = request(&mut state, a, None);
        assert_ne!(old_a.visit, current_a.visit);
        page(&mut state, current_a, true, vec![row(group, a, 202, 50, 1), row(group, a, 202, 25, 1)]);
        let before = state.group_history_cursor(group, a).unwrap();
        assert_eq!(before, (25, 1));
        let older = request(&mut state, a, Some(before));
        page(&mut state, older, false, vec![row(group, a, 202, 25, 1), row(group, a, 202, 23, 1)]);
        page(&mut state, old_a, true, vec![row(group, a, 202, 22, 1)]);
        let rows = state.group_messages.get(&(group, a)).unwrap();
        assert_eq!(rows.iter().map(|r| (r.time, r.ordinal)).collect::<Vec<_>>(),
            [(23, 1), (25, 1), (50, 1), (50, 2)]);
        assert_eq!(state.group_history_cursor(group, a), Some((23, 1)));
        assert_eq!(state.group_more_history.get(&(group, a)), Some(&false));
        assert_eq!(state.total_unread(), 3);

        // Only the explicit read acknowledges A, not a history response or another room.
        assert_eq!(state.mark_group_read(group, a), Some(50));
        assert_eq!(state.mark_group_read(group, a), None);
        state.apply(&Event::GroupAck { group_id: group, chat_id: a, timestamp: 45 });
        assert_eq!(state.chat_groups[&group].channel(a).unwrap().time_last_ack, 50);
        assert_eq!(state.chat_groups[&group].channel(b).unwrap().unread, 1);
        assert_eq!(state.chat_groups[&sibling].channel(a).unwrap().unread, 1);

        let retired = request(&mut state, a, None);
        roster(&mut state, vec![other.clone()]);
        state.apply(&Event::ChatGroupRemoved(group));
        roster(&mut state, vec![joined(group, 60, original.rooms), other]);
        page(&mut state, retired, false, vec![row(group, a, 202, 49, 1)]);
        assert!(state.group_messages.get(&(group, a)).is_none());
        let reopened = request(&mut state, a, None);
        assert_ne!(retired.membership, reopened.membership);
        page(&mut state, reopened, false, vec![row(group, a, 202, 49, 1)]);
        assert_eq!(state.group_history_cursor(group, a), Some((49, 1)));
        assert_eq!(state.chat_groups[&group].channel(a).unwrap().time_last_ack, 20);
        assert_eq!(state.chat_groups[&group].channel(a).unwrap().unread, 0);
        assert_eq!(state.total_unread(), 1);
    }
}

#[cfg(test)]
mod m55b_room_state_regressions {
    use super::*;
    fn joined(id: GroupChatId, since: u32) -> ChatGroup {
        ChatGroup { id, name: "same synthetic name".into(), time_joined: since, my_rank: 50,
            rooms: vec![model::ChatRoomChannel { id: 2, ..Default::default() },
                model::ChatRoomChannel { id: 3, ..Default::default() }], ..Default::default() }
    }
    fn management(s: &mut State, id: GroupChatId) {
        s.apply(&Event::GroupInviteLinks { group_id: id, result: Ok(Vec::new()) });
        s.apply(&Event::GroupBanList { group_id: id, result: Ok(Vec::new()) });
    }
    fn cached(s: &State, id: GroupChatId) -> (bool, bool) {
        (s.group_invite_links.contains_key(&id), s.group_bans.contains_key(&id))
    }
    #[test]
    fn m55b_authoritative_reconnect_never_keeps_removed_or_rotated_management() {
        let mut s = State::default();
        s.apply(&Event::ChatGroups(vec![joined(4, 10), joined(9, 10), joined(12, 10)]));
        for id in [4, 9, 12] {
            management(&mut s, id);
            assert_eq!(cached(&s, id), (true, true));
        }
        s.apply(&Event::ChatGroups(vec![joined(9, 10), joined(12, 20)]));
        assert_eq!(cached(&s, 4), (false, false));
        assert_eq!(cached(&s, 12), (false, false));
        assert_eq!(cached(&s, 9), (true, true));
        management(&mut s, 4);
        assert_eq!(cached(&s, 4), (false, false));
        management(&mut s, 12);
        assert_eq!(cached(&s, 12), (true, true));
        s.apply(&Event::ChatGroups(vec![joined(9, 10), joined(12, 0)]));
        assert_eq!(cached(&s, 12), (false, false)); // presentation fallback is not current evidence
    }
    #[test]
    fn m55b_self_removal_and_room_reopen_do_not_import_another_groups_cache() {
        let mut s = State::default();
        s.steam_id = 25;
        s.apply(&Event::ChatGroups(vec![joined(4, 10), joined(9, 10)]));
        management(&mut s, 4);
        management(&mut s, 9);
        for key in [(4, 2), (4, 3), (9, 2)] {
            s.group_messages.get_or_default(key);
            s.group_more_history.insert(key, true);
            s.group_history_frontiers.insert(key, (123, 1));
        }
        s.apply(&Event::GroupMemberChanged { group_id: 4,
            member: model::ChatGroupMember { steam_id: 26, ..Default::default() }, change: 3 });
        assert_eq!(cached(&s, 4), (true, true));
        s.apply(&Event::GroupMemberChanged { group_id: 4,
            member: model::ChatGroupMember { steam_id: 25, ..Default::default() }, change: 3 });
        assert!(!s.chat_groups.contains_key(&4));
        assert!(!s.group_text_roster.contains_key(&4));
        assert!(s.group_messages.get(&(4, 2)).is_none());
        assert!(!s.group_more_history.contains_key(&(4, 3)));
        assert!(!s.group_history_frontiers.contains_key(&(4, 2)));
        assert_eq!(cached(&s, 4), (false, false));
        assert_eq!(cached(&s, 9), (true, true));
        assert!(s.group_messages.get(&(9, 2)).is_some());
        management(&mut s, 4);
        assert_eq!(cached(&s, 4), (false, false));
        s.apply(&Event::ChatGroups(vec![joined(4, 10), joined(9, 10)]));
        assert!(s.group_messages.get(&(4, 2)).is_none());
        assert_eq!(cached(&s, 4), (false, false));
        management(&mut s, 4);
        assert_eq!(cached(&s, 4), (true, true));
    }
}
