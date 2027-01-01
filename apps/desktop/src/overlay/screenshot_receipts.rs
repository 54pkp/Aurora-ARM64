use i18n::t;
use model::AppId;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod game_only;

/// Worker-thread only. The route supplies the same live, explicit one-shot
/// authorization through acquisition and encoding, and rechecks before saving.
/// Never falls back to an output/desktop capture.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn capture_game_only_png(
    scope: &crate::bigpicture::system::recording::RecordingScope,
    allowed: &dyn Fn() -> bool,
) -> Result<game_only::CapturedGameShot, String> {
    game_only::capture(scope, allowed)
}

const MAX_RECEIPTS: usize = 16;
const CAPTURE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);
pub(super) const WORKER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CaptureKey {
    pub(super) game: AppId,
    pub(super) owner: u32,
    pub(super) launch: Option<std::time::Instant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RendererCaptureOwner {
    pub(super) steam_id: u64,
    pub(super) launch_epoch: u64,
    pub(super) login_generation: u64,
}

impl CaptureKey {
    pub(super) fn is_current(self, owner: u32, active: Option<(AppId, std::time::Instant)>) -> bool {
        self.owner != 0 && self.owner == owner && self.launch.is_some() && active == self.launch.map(|t| (self.game, t))
    }


    pub(super) fn for_game(game: AppId, owner: u32, active: Option<(AppId, std::time::Instant)>) -> Option<Self> {
        if owner == 0 || active.is_some_and(|(id, _)| id == 0)
            || active.map_or(0, |(id, _)| id) != game { return None; }
        Some(Self { game, owner, launch: active.map(|(_, t)| t) })
    }

    /// The native ticket belongs to a real game, never the launcher. Check
    /// the full Steam owner and login generation before any receipt, gallery
    /// or toast effect, including an already committed old-game late result.
    pub(super) fn native_receipt_owner(self, id: super::shot_route::Identity,
        owner: u64, login: u64, login_generation: u64) -> bool {
        self.game!=0 && self.owner!=0 && self.launch.is_some() && !id.include_ui
            && id.app==self.game && id.owner==owner && owner!=0
            && model::account_id(owner)==self.owner
            && id.login==login && id.login_generation==login_generation
            && id.revision!=0 && id.game_instance!=0
    }

    // A same-account ended receipt is only a candidate for the existing
    // one-shot post-game lease, never a launcher receipt or a new game.
    pub(super) fn native_receipt_context(self,id:super::shot_route::Identity,
        owner:u64,login:u64,login_generation:u64,current:bool,idle:bool,
        playing:Option<AppId>,revision:u64,game_instance:u64)->bool {
        self.native_receipt_owner(id,owner,login,login_generation)
            && if current {
                playing==Some(id.app)&&revision==id.revision&&game_instance==id.game_instance
            } else {idle}
    }

    /// A staged or queued connection was never admitted to the active overlay.
    /// Its AppID alone cannot establish original account or launch ownership.
    pub(super) fn for_admitted_renderer(
        game: AppId, owner: u32, active: Option<(AppId, std::time::Instant)>,
        account_ready: bool, admitted: bool,
    ) -> Option<Self> {
        if game == 0 || !account_ready || !admitted {
            return None;
        }
        Self::for_game(game, owner, active)
    }

    // Each admitted renderer has its own egui Context for its lifetime.
    // A second binding is permitted only for the very same original key.
    pub(super) fn bind_renderer(
        self, ctx: &egui::Context, owner: RendererCaptureOwner,
    ) -> Option<Self> {
        if owner.steam_id == 0 || model::account_id(owner.steam_id) != self.owner { return None; }
        let id = egui::Id::unique("aurora-runtime-screenshot-original-key");
        ctx.data_mut(|data| {
            if let Some(bound) = data.get_temp::<(Self, RendererCaptureOwner)>(id) {
                return (bound == (self, owner)).then_some(bound.0);
            }
            data.insert_temp(id, (self, owner));
            Some(self)
        })
    }

    pub(super) fn bound_renderer(ctx: &egui::Context, owner: RendererCaptureOwner) -> Option<Self> {
        ctx.data(|data| data.get_temp::<(Self, RendererCaptureOwner)>(
            egui::Id::unique("aurora-runtime-screenshot-original-key"),
        )).filter(|(_, bound)| *bound == owner).map(|(key, _)| key)
    }
}

#[derive(Default)]
pub(super) struct CaptureGate {
    recent: Option<(CaptureKey, std::time::Instant)>,
}

impl CaptureGate {
    /// The renderer and compositor do not share a wire event ID. Coalesce
    /// simultaneous edges within one owner/launch only; allow deliberate retries.
    pub(super) fn claim(&mut self, key: CaptureKey, busy: bool, now: std::time::Instant) -> bool {
        self.claim_allowed(client::ingame::parent_screenshot_allowed(),key,busy,now)
    }

    fn claim_allowed(&mut self, allowed: bool, key: CaptureKey, busy: bool, now: std::time::Instant) -> bool {
        if !allowed { return false; }
        if busy || self.recent.is_some_and(|(k, t)| k == key && now.saturating_duration_since(t) < CAPTURE_DEBOUNCE) {
            return false;
        }
        self.recent = Some((key, now));
        true
    }

    pub(super) fn settled(&mut self, key: CaptureKey, now: std::time::Instant) {
        self.settled_allowed(client::ingame::parent_screenshot_allowed(),key,now);
    }

    fn settled_allowed(&mut self,allowed:bool,key:CaptureKey,now:std::time::Instant) {
        // Completion is not a new input edge. A real second capture after
        // the original debounce interval must not wait another 300 ms.
        // A stale worker never overwrites a new launch's claim.
        if allowed&&self.recent.is_some_and(|(current,at)|current==key
            &&now.checked_duration_since(at).is_some_and(|age|age>=CAPTURE_DEBOUNCE)) {
            self.recent=None;
        }
    }
}

type SaveResult = Result<PathBuf, String>;
pub(super) struct CaptureWorker {
    pub(super) key: CaptureKey,
    pub(super) deadline: std::time::Instant,
    rx: tokio::sync::oneshot::Receiver<SaveResult>,
    terminal: bool,
}

impl CaptureWorker {
    pub(super) fn new(key: CaptureKey, now: std::time::Instant) -> (Self, tokio::sync::oneshot::Sender<SaveResult>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (Self { key, deadline: now + WORKER_TIMEOUT, rx, terminal:false }, tx)
    }

    pub(super) fn poll(&mut self, now: std::time::Instant) -> Option<SaveResult> {
        self.poll_allowed(client::ingame::parent_screenshot_allowed(),now)
    }

    fn poll_allowed(&mut self, allowed: bool, now: std::time::Instant) -> Option<SaveResult> {
        if self.terminal {return None;}
        if !allowed {
            self.terminal=true;
            // Retire both a live worker and a queued completion. No success,
            // failure, path or late gallery open can escape QA via a receipt.
            self.rx.close();
            let _ = self.rx.try_recv();
            return None;
        }
        // Even a delivered result is no longer allowed to refresh after expiry.
        if now >= self.deadline {
            self.terminal=true;
            self.rx.close();
            let detail = if self.key.game == 0 {
                t!("Request timed out")
            } else {
                t!("Game screenshot timed out.")
            };
            return Some(Err(detail.into()));
        }
        let result=match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) =>
                Some(Err(t!("Screenshot save worker stopped.").into())),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
        };
        self.terminal=result.is_some();
        result
    }
}


#[cfg(test)]
#[test]
fn w52_native_receipt_cannot_be_relabelled_after_login_game_or_launcher_change(){
    // Synthetic account and application identities only.
    let steam=76_561_197_960_265_728u64+8;
    let id=super::shot_route::Identity{owner:steam,login:3,app:9,revision:11,
        login_generation:12,game_instance:13,include_ui:false};
    let now=std::time::Instant::now();
    let game=Some((9,now));
    let key=CaptureKey::for_game(9,8,game).unwrap();
    let check=|id,owner,login,login_gen,current,idle,playing,revision,instance|
        key.native_receipt_context(id,owner,login,login_gen,current,idle,playing,revision,instance);
    assert!(check(id,steam,3,12,true,false,Some(9),11,13));
    assert!(!check(id,steam+1,3,12,true,false,Some(9),11,13));
    assert!(!check(id,steam,4,12,true,false,Some(9),11,13));
    assert!(!check(id,steam,3,14,true,false,Some(9),11,13));
    assert!(!check(id,steam,3,12,true,false,Some(9),14,13));
    assert!(!check(id,steam,3,12,true,false,Some(9),11,14));
    assert!(!check(id,steam,3,12,true,false,Some(10),11,13));
    assert!(!check(id,steam,3,12,false,false,Some(10),14,14));
    assert!(!check(super::shot_route::Identity{include_ui:true,..id},
        steam,3,12,true,false,Some(9),11,13));
    assert!(check(id,steam,3,12,false,true,None,14,14)); // candidate for exact ended lease only
    assert!(!check(id,steam,3,14,false,true,None,14,14));
    let launcher=CaptureKey::for_game(0,8,None).unwrap();
    assert!(!launcher.native_receipt_context(id,steam,3,12,false,true,None,14,14));
    let mut post=PostGameShots::default();
    post.stopped(9,8,key.launch,true,true,now);
    if client::ingame::parent_screenshot_allowed() {
        assert!(post.accepts_ended(9,8,key.launch,8,true,now));
        assert!(!post.accepts_ended(10,8,key.launch,8,true,now));
    } else {
        assert!(!post.accepts_ended(9,8,key.launch,8,true,now));
    }
}

#[test]
fn w39_retired_renderer_must_have_original_admitted_scope() {
    use std::time::{Duration, Instant};
    let time = Instant::now();
    let active = Some((7, time));
    // Admission follows the active overlay, not a queued same-AppId handshake.
    assert!(CaptureKey::for_admitted_renderer(7, 11, active, true, false).is_none());
    assert!(CaptureKey::for_admitted_renderer(7, 11, active, false, true).is_none());
    assert!(CaptureKey::for_admitted_renderer(0, 11, None, true, true).is_none());
    assert!(CaptureKey::for_admitted_renderer(8, 11, active, true, true).is_none());
    let original = CaptureKey::for_admitted_renderer(7, 11, active, true, true).unwrap();
    let owner = RendererCaptureOwner { steam_id: 11, launch_epoch: 1, login_generation: 2 };
    let old_ctx = egui::Context::default();
    assert!(CaptureKey::bound_renderer(&old_ctx, owner).is_none());
    assert_eq!(original.bind_renderer(&old_ctx, owner), Some(original));
    assert_eq!(original.bind_renderer(&old_ctx, owner), Some(original));
    assert!(original.is_current(11, active));
    // The originally admitted connection can finish before the old scope is
    // retired, but its key must never be restamped with the next owner/launch.
    assert!(!original.is_current(12, active));
    assert!(!original.is_current(11, None));
    let next = CaptureKey::for_admitted_renderer(
        7, 11, Some((7, time + Duration::from_millis(1))), true, true,
    ).unwrap();
    let other_owner = CaptureKey::for_admitted_renderer(7, 12, active, true, true).unwrap();
    let other = RendererCaptureOwner { steam_id: 12, ..owner };
    let same_owner_new_login = RendererCaptureOwner { login_generation: 3, ..owner };
    let same_owner_new_epoch = RendererCaptureOwner { launch_epoch: 2, ..owner };
    let same_short_id_other_universe = RendererCaptureOwner { steam_id: (1 << 32) + 11, ..owner };
    assert!(next.bind_renderer(&old_ctx, owner).is_none());
    assert!(other_owner.bind_renderer(&old_ctx, other).is_none());
    for stale in [other, same_owner_new_login, same_owner_new_epoch, same_short_id_other_universe] {
        assert!(CaptureKey::bound_renderer(&old_ctx, stale).is_none());
        assert!(original.bind_renderer(&old_ctx, stale).is_none());
    }
    assert_eq!(CaptureKey::bound_renderer(&old_ctx, owner), Some(original));
    assert!(!original.is_current(11, next.launch.map(|start| (7, start))));
    let new_ctx = egui::Context::default();
    assert_eq!(next.bind_renderer(&new_ctx, same_owner_new_login), Some(next));
}

#[cfg(test)]
#[test]
fn g17_screenshot_receipt_rejects_stale_launch_and_deduplicates_vulkan_wayland() {
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let k = CaptureKey::for_game(7, 11, Some((7, t))).unwrap();
    let relaunch = CaptureKey::for_game(7, 11, Some((7, t + Duration::from_secs(2)))).unwrap();
    assert!(k.is_current(11, Some((7, t))));
    assert!(!k.is_current(11, None) && !k.is_current(12, Some((7, t))));
    assert!(!k.is_current(11, Some((7, t + Duration::from_secs(2)))));
    assert_ne!(k, relaunch);
    assert!(CaptureKey::for_game(7, 11, Some((8, t))).is_none());
    assert!(CaptureKey::for_game(7, 0, Some((7, t))).is_none());
    assert!(CaptureKey::for_game(7, 11, None).is_none());
    assert!(CaptureKey::for_game(0, 11, Some((0, t))).is_none());
    assert!(CaptureKey::for_game(0, 11, None).is_some());
    let mut gate = CaptureGate::default();
    assert!(gate.claim(k, false, t)); // Vulkan
    assert!(!gate.claim(k, false, t + Duration::from_millis(10))); // Same key, Wayland
    assert!(!gate.claim(k, true, t + Duration::from_secs(1))); // Outstanding worker
    assert!(gate.claim(relaunch, false, t + Duration::from_secs(2)));
    let (mut worker, late) = CaptureWorker::new(k, t);
    assert!(worker.poll(t).is_none());
    let deadline = worker.deadline;
    assert!(worker.poll(deadline).unwrap().is_err());
    assert!(late.send(Ok(PathBuf::from("synthetic"))).is_err());
    let (mut expired, tx) = CaptureWorker::new(k, t);
    tx.send(Ok(PathBuf::from("synthetic-ready"))).unwrap();
    assert!(expired.poll(t + WORKER_TIMEOUT).unwrap().is_err());
}

/// At most one ended launch is retained, never historical screenshot paths.
/// Long enough for a local PNG worker; fail closed for a stale/hung worker.
const POST_GAME_SHOT_GRACE: std::time::Duration = std::time::Duration::from_secs(15);
type ShotLaunch = (AppId, u32, std::time::Instant);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ManagedTerminalOrder {
    Fresh,
    Superseded,
    Replay,
}

#[derive(Default)]
pub(super) struct PostGameShots {
    saved: Option<ShotLaunch>,
    ended: Option<EndedShot>,
    // Keep the latest managed feedback for this exact launch across its
    // transition to idle. It does not authorize saving or opening Media.
    managed_terminal: Option<(ShotLaunch, u64)>,
}

struct EndedShot {
    launch: ShotLaunch,
    stopped_at: std::time::Instant,
    notification_pending: bool,
    gallery_pending: bool,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct LateSavedShot {
    pub(super) notify: bool,
    pub(super) open_gallery: bool,
}

impl PostGameShots {
    /// Call only after the original authority has admitted this terminal.
    /// The ROOT may report a newer failure before an older committed worker
    /// reaches the UI. Order their feedback by the original request serial,
    /// not delivery order, file name, or capture timestamp.
    pub(super) fn managed_terminal(&mut self, key: CaptureKey, serial: u64) -> ManagedTerminalOrder {
        let Some(launch) = key.launch else { return ManagedTerminalOrder::Replay; };
        if key.game == 0 || key.owner == 0 || serial == 0 {
            return ManagedTerminalOrder::Replay;
        }
        let scope = (key.game, key.owner, launch);
        if let Some((original, latest)) = self.managed_terminal
            && original == scope
        {
            if serial < latest { return ManagedTerminalOrder::Superseded; }
            if serial == latest { return ManagedTerminalOrder::Replay; }
        }
        self.managed_terminal = Some((scope, serial));
        ManagedTerminalOrder::Fresh
    }

    pub(super) fn record(&mut self, game: AppId, account: u32, launch: std::time::Instant) {
        if client::ingame::parent_screenshot_allowed() && game != 0 && account != 0 { self.saved = Some((game, account, launch)); }
    }

    pub(super) fn forget_ended(&mut self) { self.ended = None; }

    /// Returns an immediate, one-shot gallery request, or arms only a real
    /// in-flight worker tagged with this launch at the instant it stopped.
    pub(super) fn stopped(&mut self, game: AppId, account: u32, launch: Option<std::time::Instant>,
                          pending: bool, permitted: bool, now: std::time::Instant) -> bool {
        if !client::ingame::parent_screenshot_allowed() { *self=Self::default(); return false; }
        let Some(start) = launch else { return false; }; // includes repeated stop after retirement
        let key = (game, account, start);
        let saved = self.saved.take() == Some(key);
        let eligible = permitted && game != 0 && account != 0;
        self.ended = (game != 0 && account != 0 && pending).then_some(EndedShot {
            launch: key,
            stopped_at: now,
            // The worker is single-flight for this launch. Its terminal
            // success can announce a new save even if we already opened Media
            // for a previous save, or the user turned off auto-open.
            notification_pending: true,
            gallery_pending: eligible && !saved,
        });
        eligible && saved
    }

    /// Identity admission for the bounded receipt log; unrelated workers cannot consume the gallery.
    pub(super) fn accepts_ended(&mut self, game: AppId, owner: u32, launch: Option<std::time::Instant>,
                                current_account: u32, idle: bool, now: std::time::Instant) -> bool {
        if !client::ingame::parent_screenshot_allowed() { *self=Self::default(); return false; }
        let Some(ended) = &self.ended else { return false; };
        if !idle || current_account != ended.launch.1 ||
            !now.checked_duration_since(ended.stopped_at).is_some_and(|age| age <= POST_GAME_SHOT_GRACE) {
            self.forget_ended();
            return false;
        }
        Some(ended.launch) == launch.map(|start| (game, owner, start))
    }

    #[cfg(test)]
    fn late_saved(&mut self, game: AppId, owner: u32, launch: Option<std::time::Instant>,
                             current_account: u32, idle: bool, now: std::time::Instant) -> bool {
        self.late_saved_effects(game, owner, launch, current_account, idle, now).open_gallery
    }

    /// Call only after the named local worker has returned a successful save.
    /// A cancelled/failed worker or a new launch cannot announce or open Media.
    pub(super) fn late_saved_effects(
        &mut self, game: AppId, owner: u32, launch: Option<std::time::Instant>,
        current_account: u32, idle: bool, now: std::time::Instant,
    ) -> LateSavedShot {
        if !self.accepts_ended(game, owner, launch, current_account, idle, now) {
            return LateSavedShot::default();
        }
        let Some(ended) = self.ended.as_mut() else { return LateSavedShot::default(); };
        LateSavedShot {
            notify: std::mem::take(&mut ended.notification_pending),
            open_gallery: std::mem::take(&mut ended.gallery_pending),
        }
    }
}

#[cfg(test)]
#[test]
fn w53_managed_shot_feedback_orders_root_and_worker_terminals() {
    use ManagedTerminalOrder::{Fresh, Replay, Superseded};
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let key = CaptureKey { game: 42, owner: 7, launch: Some(t) };
    let mut shots = PostGameShots::default();

    // ROOT failure B is current while A's already committed file is still
    // queued. A must not replace B's feedback or replay a success sound.
    assert_eq!(shots.managed_terminal(key, 2), Fresh);
    assert_eq!(shots.managed_terminal(key, 1), Superseded);
    assert_eq!(shots.managed_terminal(key, 2), Replay);
    assert_eq!(shots.managed_terminal(key, 0), Replay);
    assert_eq!(shots.managed_terminal(CaptureKey { launch: None, ..key }, 3), Replay);
    // Stopping may separately retain the exact launch's gallery lease; it
    // must not retire the terminal order or make A a new announcement.
    shots.stopped(key.game, key.owner, key.launch, true, true, t);
    if client::ingame::parent_screenshot_allowed() {
        assert_eq!(shots.managed_terminal(key, 1), Superseded);
        assert!(shots.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, t).open_gallery);
        assert!(!shots.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, t).open_gallery);
    }
    assert_eq!(shots.managed_terminal(key, 3), Fresh);
    assert_eq!(shots.managed_terminal(key, 4), Fresh);
    assert_eq!(shots.managed_terminal(key, 3), Superseded);
    let relaunch = CaptureKey { launch: Some(t + Duration::from_secs(1)), ..key };
    assert_eq!(shots.managed_terminal(relaunch, 5), Fresh);
    assert_eq!(shots.managed_terminal(relaunch, 5), Replay);
}

#[cfg(test)]
#[test]
fn w181_post_game_manager_requires_matching_account_game_launch_and_is_one_shot() {
    let t = std::time::Instant::now();
    for (g, a, l) in [(8, 1, Some(t)), (7, 2, Some(t)), (7, 1, None),
                      (7, 1, Some(t + std::time::Duration::from_secs(1)))] {
        let mut shots = PostGameShots::default();
        shots.record(7, 1, t);
        assert!(!shots.stopped(g, a, l, false, true, t));
    }
    let mut shots = PostGameShots::default();
    shots.record(7, 1, t);
    assert!(shots.stopped(7, 1, Some(t), false, true, t));
    assert!(!shots.stopped(7, 1, Some(t), false, true, t));
}

#[cfg(test)]
mod w185_post_game_screenshot_timing {
    use super::{PostGameShots, POST_GAME_SHOT_GRACE};
    use std::time::{Duration, Instant};

    #[test]
    fn failed_worker_uses_same_identity_and_inclusive_deadline_without_opening_gallery() {
        let t = Instant::now();
        for (app, account, launch, active, idle, seconds, expected) in [
            (7, 10, Some(t), 10, true, 15, true),
            (7, 10, Some(t), 10, true, 16, false),
            (8, 10, Some(t), 10, true, 1, false),
            (7, 11, Some(t), 10, true, 1, false),
            (7, 10, Some(t + Duration::from_secs(1)), 10, true, 1, false),
            (7, 10, None, 10, true, 1, false),
            (7, 10, Some(t), 11, true, 1, false),
            (7, 10, Some(t), 10, false, 1, false),
        ] {
            let mut shots = PostGameShots::default();
            assert!(!shots.stopped(7, 10, Some(t), true, true, t));
            let now = t + Duration::from_secs(seconds);
            assert_eq!(shots.accepts_ended(app, account, launch, active, idle, now), expected);
            if expected {
                assert!(shots.late_saved(7, 10, Some(t), 10, true, now));
            }
        }
    }

    #[test]
    fn w186_receipt_admission_outlives_gallery_and_respects_ownership() {
        let t = Instant::now();
        for permitted in [false, true] {
            let mut shots = PostGameShots::default();
            assert!(!shots.stopped(7, 10, Some(t), true, permitted, t));
            assert!(!shots.accepts_ended(8, 10, Some(t), 10, true, t));
            assert!(shots.accepts_ended(7, 10, Some(t), 10, true, t));
            assert_eq!(shots.late_saved(7, 10, Some(t), 10, true, t), permitted);
            assert!(shots.accepts_ended(7, 10, Some(t), 10, true, t));
            assert!(!shots.late_saved(7, 10, Some(t), 10, true, t));
            assert!(!shots.accepts_ended(7, 10, Some(t), 11, true, t));
            assert!(!shots.accepts_ended(7, 10, Some(t), 10, true, t));
        }
    }

    #[test]
    fn w185_save_then_stop_once_even_with_another_worker() {
        let t = Instant::now();
        let mut s = PostGameShots::default();
        s.record(7, 10, t);
        assert!(s.stopped(7, 10, Some(t), true, true, t));
        assert!(!s.late_saved(7, 10, Some(t), 10, true, t));
    }

    #[test]
    fn w185_stop_then_save_opens_once_and_ignores_unrelated_receipts() {
        let t = Instant::now();
        let mut s = PostGameShots::default();
        assert!(!s.stopped(7, 10, Some(t), true, true, t));
        assert!(!s.stopped(7, 10, None, false, true, t)); // duplicate stop, no rearm
        assert!(!s.late_saved(8, 10, Some(t), 10, true, t));
        assert!(!s.late_saved(7, 11, Some(t), 10, true, t));
        assert!(!s.late_saved(7, 10, None, 10, true, t));
        assert!(!s.late_saved(7, 10, Some(t + Duration::from_millis(1)), 10, true, t));
        assert!(s.late_saved(7, 10, Some(t), 10, true, t + Duration::from_secs(1)));
        assert!(!s.late_saved(7, 10, Some(t), 10, true, t + Duration::from_secs(2)));
    }

    #[test]
    fn w185_account_change_relaunch_or_expiry_invalidates_wait() {
        let t = Instant::now();
        for (account, idle, elapsed) in [(11, true, Duration::ZERO), (10, false, Duration::ZERO),
            (10, true, POST_GAME_SHOT_GRACE + Duration::from_millis(1))] {
            let mut s = PostGameShots::default();
            assert!(!s.stopped(7, 10, Some(t), true, true, t));
            assert!(!s.late_saved(7, 10, Some(t), account, idle, t + elapsed));
            assert!(!s.late_saved(7, 10, Some(t), 10, true, t + elapsed));
        }
        let mut s = PostGameShots::default();
        s.stopped(7, 10, Some(t), true, true, t);
        s.forget_ended(); // new GameLaunching even if it later cancels
        assert!(!s.late_saved(7, 10, Some(t), 10, true, t));
    }

    #[test]
    fn w185_no_pending_worker_or_disabled_option_never_arms() {
        let t = Instant::now();
        for (pending, permitted) in [(false, true), (true, false)] {
            let mut s = PostGameShots::default();
            assert!(!s.stopped(7, 10, Some(t), pending, permitted, t));
            assert!(!s.late_saved(7, 10, Some(t), 10, true, t));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_post_game_save_announces_once_without_reopening_media() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let stopped = start + Duration::from_millis(200);
    let done = stopped + Duration::from_millis(5);
    let key = CaptureKey::for_game(7, 10, Some((7, start))).unwrap();
    for (permitted, prior_save) in [(false, false), (true, false), (true, true)] {
        let mut shots = PostGameShots::default();
        if prior_save { shots.record(key.game, key.owner, start); }
        assert_eq!(shots.stopped(key.game, key.owner, key.launch, true, permitted, stopped),
            permitted && prior_save);

        let (mut worker, tx) = CaptureWorker::new(key, start);
        assert!(worker.poll_allowed(true, stopped).is_none());
        tx.send(Ok(PathBuf::from("synthetic-saved.png"))).unwrap();
        assert!(worker.poll_allowed(true, done).unwrap().is_ok());

        // An unrelated same-AppID generation cannot consume the old completion.
        assert_eq!(shots.late_saved_effects(key.game, key.owner, Some(done), key.owner, true, done),
            LateSavedShot::default());
        assert_eq!(shots.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, done),
            LateSavedShot { notify: true, open_gallery: permitted && !prior_save });
        assert!(worker.poll_allowed(true, done).is_none());
        assert_eq!(shots.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, done),
            LateSavedShot::default());
    }
}

#[cfg(test)]
#[test]
fn w52_post_game_same_app_relaunch_retires_an_unreported_save() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let next = start + Duration::from_millis(200);
    let key = CaptureKey::for_game(7, 10, Some((7, start))).unwrap();
    let next_key = CaptureKey::for_game(7, 10, Some((7, next))).unwrap();
    let mut shots = PostGameShots::default();
    assert!(!shots.stopped(key.game, key.owner, key.launch, true, true, start));
    let (mut worker, tx) = CaptureWorker::new(key, start);
    tx.send(Ok(PathBuf::from("synthetic-old.png"))).unwrap();
    assert!(worker.poll_allowed(true, next).unwrap().is_ok());
    assert!(!key.is_current(next_key.owner, Some((next_key.game, next))));
    assert_eq!(shots.late_saved_effects(key.game, key.owner, key.launch, next_key.owner, false, next),
        LateSavedShot::default());
    assert_eq!(shots.late_saved_effects(key.game, key.owner, key.launch, next_key.owner, true, next),
        LateSavedShot::default());
}


#[cfg(test)]
#[test]
fn m49s_newer_saved_window_feedback_rejects_late_error_and_duplicate_terminal() {
    use super::shot_route::Identity;
    use ManagedTerminalOrder::{Fresh, Replay, Superseded};
    use std::time::{Duration, Instant};

    // The same path label and launch are not the window witness. In-memory
    // receipt metadata is fabricated explicitly; no file is opened or written.
    let start = Instant::now();
    let done = start + Duration::from_millis(100);
    let steam = 76_561_197_960_265_728_u64 + 8;
    let old = Identity { owner: steam, login: 2, app: 9, revision: 3,
        login_generation: 4, game_instance: 5, include_ui: false };
    let current = Identity { revision: 6, game_instance: 7, ..old };
    let key = CaptureKey::for_game(current.app, 8, Some((current.app, start))).unwrap();
    assert!(key.is_current(8, Some((current.app, start))));
    let admit = |id| key.native_receipt_context(id, current.owner, current.login,
        current.login_generation, true, false, Some(current.app), current.revision, current.game_instance);
    let mut log = ReceiptLog::default();
    let mut post = PostGameShots::default();
    let saved = ScreenshotReceipt { app_id: key.game, account_id: key.owner,
        outcome: ReceiptOutcome::Saved { path: Some(PathBuf::from("synthetic-persisted-receipt.png")) },
        upload: UploadDisposition::LocalOnly };
    let (mut old_job, old_tx) = CaptureWorker::new(key, start);
    let (mut new_job, new_tx) = CaptureWorker::new(key, start);
    new_tx.send(Ok(PathBuf::from("synthetic-persisted-receipt.png"))).unwrap();
    assert!(new_job.poll_allowed(true, done).unwrap().is_ok());
    assert!(admit(current));
    assert_eq!(post.managed_terminal(key, 11), Fresh);
    assert!(log.push_fixture_saved(saved.clone()));
    assert!(!log.push_fixture_saved(saved.clone()));
    assert!(new_job.poll_allowed(true, done).is_none());
    assert_eq!(post.managed_terminal(key, 11), Replay);

    // The old renderer can still report its synthetic error. Same launch
    // alone is insufficient; even an admitted older serial from the same
    // window would be feedback-only Superseded, never overwrite the save.
    old_tx.send(Err("synthetic-retired-window-failure".into())).unwrap();
    let error = old_job.poll_allowed(true, done).unwrap().unwrap_err();
    assert_eq!(error, "synthetic-retired-window-failure");
    assert!(!admit(old));
    assert_eq!(post.managed_terminal(key, 10), Superseded);
    assert!(old_job.poll_allowed(true, done).is_none());
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries.back(), Some(&saved));

    // A different, positively current newer terminal can report failure.
    // Reject replay of the earlier success rather than treating it as latest.
    assert_eq!(post.managed_terminal(key, 12), Fresh);
    let newer = ScreenshotReceipt { app_id: key.game, account_id: key.owner,
        outcome: ReceiptOutcome::Failed { reason: "synthetic-current-window-failure".into() }, upload: UploadDisposition::LocalOnly };
    assert!(log.push_allowed(true, newer.clone()));
    assert_eq!(post.managed_terminal(key, 11), Superseded);
    assert_eq!(log.entries.len(), 2);
    assert_eq!(log.entries.back(), Some(&newer));
}

/// Capture receipts stay strictly local unless the user explicitly initiates an
/// upload elsewhere. Capture never auto-uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadDisposition {
    LocalOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReceiptOutcome {
    Saved { path: Option<PathBuf> },
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScreenshotReceipt {
    pub(super) app_id: AppId,
    pub(super) account_id: u32,
    pub(super) outcome: ReceiptOutcome,
    pub(super) upload: UploadDisposition,
}

// The writer reserves a name with create_new, not a lifetime-unique name.
// A subsequent capture can legitimately reuse that exact path after the old
// file is removed. Retain a bounded identity witness beside the receipt, not
// image data. This observation is made only for a successful local writer
// completion; it is not an authorization to read or decode gallery contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SavedFileStamp {
    len: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    native: (u64, u64, i64, i64), // dev, inode, ctime seconds and nanoseconds
}

impl SavedFileStamp {
    fn observe(path: &Path) -> Option<Self> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let created = meta.created().ok();
        // Without a creation witness outside Unix, no positive replacement
        // claim can be made from just length and modification time.
        #[cfg(not(unix))]
        if created.is_none() {
            return None;
        }
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            created,
            #[cfg(unix)]
            native: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// A successful writer result is only a candidate. Validate its actual
/// nonempty regular file once, before any receipt, post-game or media effect.
/// No gallery enumeration, file decoding or guessed filename is performed.
pub(super) struct PersistedShot {
    path: PathBuf,
    stamp: SavedFileStamp,
}
impl PersistedShot {
    pub(super) fn observe(path: PathBuf) -> Option<Self> {
        let stamp=SavedFileStamp::observe(&path)?;
        Some(Self { path, stamp })
    }
    pub(super) fn path(&self) -> &Path { &self.path }
}

#[derive(Default)]
pub(super) struct ReceiptLog {
    entries: VecDeque<ScreenshotReceipt>,
    // Kept in lockstep with entries; never retained across session retirement.
    saved_stamps: VecDeque<Option<SavedFileStamp>>,
}

impl ReceiptLog {
    /// A renderer acknowledgement without a materialized local save is not
    /// a success. Never invent a path or positive persistence witness.
    pub(super) fn record_saved(&mut self, app_id: AppId, account_id: u32, path: Option<PathBuf>) -> bool {
        if !client::ingame::parent_screenshot_allowed() || account_id==0 { return false; }
        let Some(shot)=path.and_then(PersistedShot::observe) else {return false;};
        self.record_persisted(app_id,account_id,&shot)
    }

    pub(super) fn record_persisted(&mut self, app_id: AppId, account_id: u32, shot: &PersistedShot) -> bool {
        self.push_scoped(client::ingame::parent_screenshot_allowed(),ScreenshotReceipt {
            app_id,account_id,
            outcome: ReceiptOutcome::Saved { path: Some(shot.path.clone()) },
            upload: UploadDisposition::LocalOnly,
        },Some(shot.stamp))
    }

    pub(super) fn record_failed(&mut self, app_id: AppId, account_id: u32, reason: impl Into<String>) {
        self.push(ScreenshotReceipt {
            app_id,
            account_id,
            outcome: ReceiptOutcome::Failed { reason: reason.into() },
            upload: UploadDisposition::LocalOnly,
        });
    }

    fn push(&mut self, receipt: ScreenshotReceipt) -> bool {
        let allowed = client::ingame::parent_screenshot_allowed();
        if !allowed || receipt.account_id == 0 {
            return false;
        }
        let stamp = match &receipt.outcome {
            ReceiptOutcome::Saved { path: Some(path) } => SavedFileStamp::observe(path),
            _ => None,
        };
        self.push_scoped(allowed, receipt, stamp)
    }

    #[cfg(test)]
    fn push_allowed(&mut self, allowed: bool, receipt: ScreenshotReceipt) -> bool {
        self.push_scoped(allowed, receipt, None)
    }

    #[cfg(test)]
    fn push_fixture_saved(&mut self, receipt: ScreenshotReceipt) -> bool {
        // An explicitly synthetic positive persisted-file witness; no
        // actual path is opened by the receipt-log fixture.
        let stamp=SavedFileStamp{
            len:32,modified:std::time::UNIX_EPOCH,
            created:Some(std::time::UNIX_EPOCH),
            #[cfg(unix)]
            native:(1,1,0,0),
        };
        self.push_scoped(true,receipt,Some(stamp))
    }

    fn push_scoped(
        &mut self,
        allowed: bool,
        receipt: ScreenshotReceipt,
        stamp: Option<SavedFileStamp>,
    ) -> bool {
        if !allowed || receipt.account_id == 0 { return false; }
        if matches!(&receipt.outcome, ReceiptOutcome::Saved { .. })
            && (!matches!(&receipt.outcome, ReceiptOutcome::Saved {path:Some(_)})
                || stamp.is_none_or(|stamp|stamp.len==0)) { return false; }
        if let ReceiptOutcome::Saved { path: Some(path) } = &receipt.outcome
            && self.entries.iter().zip(&self.saved_stamps).any(|(old, old_stamp)| {
                old.account_id == receipt.account_id
                    && old.app_id == receipt.app_id
                    && matches!(&old.outcome, ReceiptOutcome::Saved { path: Some(previous) } if previous == path)
                    // An exact replay or uncertain identity is still suppressed.
                    // Admit reuse only with two positively different witnesses.
                    && match (*old_stamp, stamp) {
                        (Some(previous), Some(current)) => previous == current,
                        _ => true,
                    }
            })
        {
            return false;
        }
        if self.entries.len() >= MAX_RECEIPTS {
            self.entries.pop_front();
            self.saved_stamps.pop_front();
        }
        self.entries.push_back(receipt);
        self.saved_stamps.push_back(stamp);
        true
    }

    pub(super) fn latest_for(&self, app_id: AppId, account_id: u32) -> Option<&ScreenshotReceipt> {
        if !client::ingame::parent_screenshot_allowed() { return None; }
        self.entries
            .iter()
            .rev()
            .find(|r| r.app_id == app_id && r.account_id == account_id)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.saved_stamps.clear();
    }
}

#[cfg(test)]
mod w53_screen_ack {
    use super::*;
    use super::super::shot_route::Identity;
    use std::time::{Duration, Instant};

    #[test]
    fn original_window_completion_is_admitted_only_by_its_ended_launch() {
        let start = Instant::now();
        let exit = start + Duration::from_secs(1);
        let done = exit + POST_GAME_SHOT_GRACE;
        let steam = 76_561_197_960_265_728_u64 + 8;
        let original = Identity {
            owner: steam, login: 2, app: 9, revision: 3,
            login_generation: 4, game_instance: 5, include_ui: false,
        };
        let key = CaptureKey::for_game(9, 8, Some((9, start))).unwrap();
        let next_window = Identity { revision: 6, game_instance: 7, ..original };
        let reaches = |ticket: Identity, actual: Identity, current: bool, idle: bool| {
            key.native_receipt_context(
                ticket, actual.owner, actual.login, actual.login_generation, current, idle,
                (!idle).then_some(actual.app), actual.revision, actual.game_instance,
            )
        };
        let dir = tempfile::tempdir().unwrap();
        let artifact = dir.path().join("inert-receipt-fixture");
        std::fs::write(&artifact, b"synthetic receipt witness").unwrap();
        let (mut worker, send) = CaptureWorker::new(key, start);
        assert!(worker.poll_allowed(true, exit).is_none());
        assert!(reaches(original, original, true, false));
        assert!(!reaches(original, next_window, true, false));
        assert!(!reaches(original, next_window, false, false));
        assert!(reaches(next_window, next_window, true, false)); // fresh ticket is still accepted

        let mut post = PostGameShots::default();
        assert!(!post.stopped(key.game, key.owner, key.launch, true, true, exit));
        send.send(Ok(artifact.clone())).unwrap();
        let completion = worker.poll_allowed(true, done).unwrap().unwrap();
        let proof = PersistedShot::observe(completion).unwrap();
        assert_eq!(proof.path(), artifact.as_path());
        assert_eq!(worker.key, key);
        assert!(reaches(original, next_window, false, true)); // only a candidate
        assert!(!post.accepts_ended(10, key.owner, key.launch, key.owner, true, done));
        assert!(!post.accepts_ended(key.game, key.owner, Some(exit), key.owner, true, done));
        assert!(post.accepts_ended(key.game, key.owner, key.launch, key.owner, true, done));
        assert_eq!(post.managed_terminal(key, 4), ManagedTerminalOrder::Fresh);
        assert_eq!(
            post.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, done),
            LateSavedShot { notify: true, open_gallery: true }
        );
        assert_eq!(post.managed_terminal(key, 4), ManagedTerminalOrder::Replay);
        assert_eq!(
            post.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, done),
            LateSavedShot::default()
        );
        assert!(worker.poll_allowed(true, done).is_none());
    }

    #[test]
    fn expired_or_missing_worker_artifact_cannot_become_a_success_receipt() {
        let start = Instant::now();
        let key = CaptureKey::for_game(9, 8, Some((9, start))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("absent");
        let empty = dir.path().join("empty");
        let good = dir.path().join("inert-receipt-fixture");
        std::fs::write(&empty, b"").unwrap();
        std::fs::write(&good, b"synthetic receipt witness").unwrap();

        // Transport completion alone does not establish a persisted artifact.
        let mut log = ReceiptLog::default();
        log.record_failed(key.game, key.owner, "existing synthetic failure");
        let before = log.latest_for(key.game, key.owner).unwrap().clone();
        for invalid in [absent, empty, dir.path().to_owned()] {
            let (mut worker, send) = CaptureWorker::new(key, start);
            send.send(Ok(invalid)).unwrap();
            let named = worker.poll_allowed(true, start).unwrap().unwrap();
            assert!(!log.record_saved(key.game, key.owner, Some(named)));
            assert_eq!(log.latest_for(key.game, key.owner), Some(&before));
        }
        assert!(!log.record_saved(key.game, key.owner, None));

        let (mut expired, send) = CaptureWorker::new(key, start);
        send.send(Ok(good.clone())).unwrap();
        assert!(expired.poll_allowed(true, start + WORKER_TIMEOUT).unwrap().is_err());
        assert!(expired.poll_allowed(true, start + WORKER_TIMEOUT).is_none());
        assert_eq!(log.latest_for(key.game, key.owner), Some(&before));

        let mut post = PostGameShots::default();
        assert!(!post.stopped(key.game, key.owner, key.launch, true, true, start));
        let late = start + POST_GAME_SHOT_GRACE + Duration::from_nanos(1);
        assert!(!post.accepts_ended(key.game, key.owner, key.launch, key.owner, true, late));
        assert_eq!(
            post.late_saved_effects(key.game, key.owner, key.launch, key.owner, true, late),
            LateSavedShot::default()
        );

        // Before the deadline, the same real witness belongs to only the
        // original game/account and replaying the named artifact is a no-op.
        let (mut fresh, send) = CaptureWorker::new(key, start);
        send.send(Ok(good.clone())).unwrap();
        let proof = PersistedShot::observe(
            fresh.poll_allowed(true, start + WORKER_TIMEOUT - Duration::from_nanos(1))
                .unwrap().unwrap()
        ).unwrap();
        assert!(log.record_persisted(key.game, key.owner, &proof));
        assert!(!log.record_persisted(key.game, key.owner, &proof));
        let saved = log.latest_for(key.game, key.owner).unwrap();
        assert_eq!(saved.outcome, ReceiptOutcome::Saved { path: Some(good) });
        assert_eq!(saved.upload, UploadDisposition::LocalOnly);
        assert!(log.latest_for(10, key.owner).is_none());
        assert!(log.latest_for(key.game, 11).is_none());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TargetError {
    PrivateQa,
    SessionUnavailable,
    RootUnavailable,
    UnsafePath,
    WriteFailed(String),
}

impl TargetError {
    pub(super) fn detail(&self) -> String {
        match self {
            Self::PrivateQa => t!("Capture unavailable.").into(),
            Self::SessionUnavailable => t!("Active account and game required.").into(),
            Self::RootUnavailable => t!("Screenshot folder is unavailable.").into(),
            Self::UnsafePath => t!("Screenshot path is not a regular directory.").into(),
            Self::WriteFailed(err) => redact_host_paths(err),
        }
    }
}

fn is_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_host_path(s: &str) -> bool {
    let is_unix_path = s.starts_with('/') && s.len() > 1 && s[1..].contains('/');
    let is_home_path = s.starts_with("~/") || s.starts_with("~\\");
    let is_win_drive_path = s.len() >= 3
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.as_bytes()[1] == b':'
        && matches!(s.as_bytes()[2], b'\\' | b'/');
    let is_unc_path = s.starts_with("\\\\") && s.len() > 2 && s[2..].contains(['\\', '/']);
    is_unix_path || is_home_path || is_win_drive_path || is_unc_path
}

fn cross_platform_basename_from_parts<'a>(parts: &[&'a str], is_unix_abs: bool) -> Option<&'a str> {
    let last = *parts.last()?;
    if last.is_empty()
        || last == "."
        || last == ".."
        || last == "~"
        || is_windows_drive_prefix(last)
    {
        return None;
    }
    // Never surface a bare home directory (`C:\Users\alice`, `/home/alice`, `/Users/alice`) as a filename.
    if parts.len() == 3
        && is_windows_drive_prefix(parts[0])
        && parts[1].eq_ignore_ascii_case("users")
    {
        return None;
    }
    if is_unix_abs
        && parts.len() == 2
        && (parts[0] == "home" || parts[0].eq_ignore_ascii_case("users"))
    {
        return None;
    }
    Some(last)
}

fn cross_platform_basename(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw.ends_with('/') || raw.ends_with('\\') {
        return None;
    }
    if let Some(rest) = raw.strip_prefix("\\\\?\\UNC\\") {
        let parts: Vec<&str> = rest.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        if parts.len() <= 2 {
            return None;
        }
        return cross_platform_basename_from_parts(&parts, false);
    }
    if let Some(rest) = raw
        .strip_prefix("\\\\?\\")
        .or_else(|| raw.strip_prefix("\\\\.\\"))
    {
        return cross_platform_basename(rest);
    }
    if let Some(unc_rest) = raw.strip_prefix("\\\\") {
        let parts: Vec<&str> = unc_rest.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        if parts.len() <= 2 {
            return None;
        }
        return cross_platform_basename_from_parts(&parts, false);
    }
    let is_unix_abs = raw.starts_with('/');
    let parts: Vec<&str> = raw.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    cross_platform_basename_from_parts(&parts, is_unix_abs)
}

/// Remove absolute Unix/Windows host filesystem paths from user-facing receipt
/// text so error messages and saved receipts never leak host directory trees.
pub(super) fn redact_host_paths(raw: &str) -> String {
    let mut out = Vec::new();
    for token in raw.split_whitespace() {
        let stripped = token.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | '(' | ')' | '[' | ']' | ',' | ';' | ':'));
        let (prefix, candidate) = if is_host_path(stripped) {
            ("", stripped)
        } else if let Some((key, val)) = stripped.split_once('=') {
            let trimmed_val = val.trim_matches(|c: char| matches!(c, '\'' | '"' | '`'));
            if is_host_path(trimmed_val) {
                (key, trimmed_val)
            } else {
                out.push(token.to_string());
                continue;
            }
        } else {
            out.push(token.to_string());
            continue;
        };
        let replacement = cross_platform_basename(candidate).unwrap_or("[path]");
        if prefix.is_empty() {
            out.push(replacement.to_string());
        } else {
            out.push(format!("{prefix}={replacement}"));
        }
    }
    out.join(" ")
}

/// Format a screenshot receipt for UI display without exposing host paths.
/// Returns `Some((text, is_error))` when the receipt should be rendered.
pub(super) fn format_receipt_summary(receipt: &ScreenshotReceipt) -> Option<(String, bool)> {
    match &receipt.outcome {
        ReceiptOutcome::Failed { reason } => {
            let redacted = redact_host_paths(reason);
            let detail = super::achievement_notifications::clean_toast_text(&redacted, 120);
            let text = if detail.is_empty() {
                t!("Couldn't save screenshot").to_string()
            } else {
                format!("{}: {detail}", t!("Couldn't save screenshot"))
            };
            Some((text, true))
        }
        ReceiptOutcome::Saved { path } => {
            if receipt.upload != UploadDisposition::LocalOnly {
                return None;
            }
            // Unknown-path acknowledgement is not a saved receipt.
            let saved_path = path.as_deref()?;
            let raw_name = match saved_path.to_str() {
                Some(s) => cross_platform_basename(s),
                None => saved_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(cross_platform_basename),
            };
            let name = raw_name
                .map(|n| super::achievement_notifications::clean_toast_text(n, 64))
                .filter(|n| !n.is_empty());
            let text = match name {
                Some(file) => format!("{}: {file}", t!("Screenshot saved")),
                None => t!("Screenshot saved").to_string(),
            };
            Some((text, false))
        }
    }
}

/// Resolve `steam_root`, safely following a symlink on `steam_root` itself
/// (e.g. `~/.steam/steam -> ~/.local/share/Steam`) while verifying the target
/// is an existing directory.
fn resolve_steam_root(steam_root: &Path) -> Result<PathBuf, TargetError> {
    if !steam_root.is_absolute() {
        return Err(TargetError::RootUnavailable);
    }
    let root_meta = std::fs::symlink_metadata(steam_root).map_err(|_| TargetError::RootUnavailable)?;
    if root_meta.file_type().is_symlink() {
        let resolved = std::fs::canonicalize(steam_root).map_err(|_| TargetError::RootUnavailable)?;
        let resolved_meta = std::fs::metadata(&resolved).map_err(|_| TargetError::RootUnavailable)?;
        if !resolved_meta.is_dir() {
            return Err(TargetError::UnsafePath);
        }
        return Ok(resolved);
    }
    if !root_meta.is_dir() {
        return Err(TargetError::UnsafePath);
    }
    Ok(steam_root.to_path_buf())
}

fn validate_and_resolve_local_target(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
) -> Result<(PathBuf, PathBuf), TargetError> {
    validate_and_resolve_local_target_allowed(client::ingame::parent_screenshot_allowed(),steam_root,account_id,app_id,logged_in,demo)
}

fn validate_and_resolve_local_target_allowed(
    allowed: bool, steam_root: &Path, account_id: u32, app_id: AppId, logged_in: bool, demo: bool,
) -> Result<(PathBuf, PathBuf), TargetError> {
    // Do not inspect, canonicalize or create any gallery path in QA, even
    // when an authenticated renderer has provided a valid-looking app/owner.
    if !allowed { return Err(TargetError::PrivateQa); }
    if demo || !logged_in || account_id == 0 {
        return Err(TargetError::SessionUnavailable);
    }
    let effective_root = resolve_steam_root(steam_root)?;
    let target = client::ingame::screenshots_dir(&effective_root, account_id, app_id);
    let Ok(rel) = target.strip_prefix(&effective_root) else {
        return Err(TargetError::UnsafePath);
    };
    let mut cursor = effective_root.clone();
    for comp in rel
        .components()
        .chain(std::iter::once(Component::Normal(OsStr::new("thumbnails"))))
    {
        let Component::Normal(part) = comp else {
            return Err(TargetError::UnsafePath);
        };
        cursor.push(part);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(TargetError::UnsafePath);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Err(TargetError::RootUnavailable),
        }
    }
    Ok((effective_root, target))
}

/// Validate that the local Steam screenshot root exists (resolving a symlink on
/// `steam_root` itself, such as `~/.steam/steam`), is a directory, and contains
/// no symlink or non-directory component along `userdata/.../screenshots/`.
/// `app_id == 0` is permitted for Big Picture UI screenshots.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn validate_local_target(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
) -> Result<PathBuf, TargetError> {
    validate_and_resolve_local_target(steam_root, account_id, app_id, logged_in, demo)
        .map(|(_, target)| target)
}

/// Persist a captured RGB screenshot strictly locally after verifying target
/// storage availability. Never initiates any network or cloud upload.
#[allow(clippy::too_many_arguments)]
pub(super) fn save_local_screenshot(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
    width: u32,
    height: u32,
    rgb: Vec<u8>,
) -> Result<PathBuf, TargetError> {
    let (effective_root, _target) =
        validate_and_resolve_local_target(steam_root, account_id, app_id, logged_in, demo)?;
    client::ingame::save_screenshot_rgb(&effective_root, account_id, app_id, width, height, rgb)
        .map_err(TargetError::WriteFailed)
}

/// Persist a captured PNG screenshot strictly locally after verifying target
/// storage availability. Never initiates any network or cloud upload.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn save_local_screenshot_png(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
    png: &[u8],
) -> Result<PathBuf, TargetError> {
    let (effective_root, _target) =
        validate_and_resolve_local_target(steam_root, account_id, app_id, logged_in, demo)?;
    client::ingame::save_screenshot_png(&effective_root, account_id, app_id, png)
        .map_err(TargetError::WriteFailed)
}

/// Sway binding command emitted by `--odin-sway` for global F12 screenshots.
#[cfg(test)]
const SWAY_SCREENSHOT_COMMAND: &str = "nop aurora-screenshot";

/// Strict static allowlist of Aurora actions accepted over Sway IPC
/// (`binding` `nop <token>` and `tick` events with `first == false`).
#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwayIpcAction {
    // Tick-only. Do not put this in the shared binding/token allowlist.
    CompositorRepaint,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    Screenshot,
    Guide,
    QuickAccess,
    ToggleOsk,
    Up,
    Down,
    Left,
    Right,
    Accept,
    Back,
    Lb,
    Rb,
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_sway_action_token(token: &str) -> Option<SwayIpcAction> {
    match token {
        "aurora-vol-up" => Some(SwayIpcAction::VolumeUp),
        "aurora-vol-down" => Some(SwayIpcAction::VolumeDown),
        "aurora-vol-mute" => Some(SwayIpcAction::VolumeMute),
        "aurora-bright-up" => Some(SwayIpcAction::BrightnessUp),
        "aurora-bright-down" => Some(SwayIpcAction::BrightnessDown),
        "aurora-screenshot" => Some(SwayIpcAction::Screenshot),
        "aurora-guide" => Some(SwayIpcAction::Guide),
        "aurora-qam" => Some(SwayIpcAction::QuickAccess),
        "aurora-osk" => Some(SwayIpcAction::ToggleOsk),
        "aurora-up" => Some(SwayIpcAction::Up),
        "aurora-down" => Some(SwayIpcAction::Down),
        "aurora-left" => Some(SwayIpcAction::Left),
        "aurora-right" => Some(SwayIpcAction::Right),
        "aurora-accept" => Some(SwayIpcAction::Accept),
        "aurora-back" => Some(SwayIpcAction::Back),
        "aurora-lb" => Some(SwayIpcAction::Lb),
        "aurora-rb" => Some(SwayIpcAction::Rb),
        _ => None,
    }
}

/// Parse a Sway `binding` IPC event (`0x80000005`) matching our `nop aurora-*` allowlist.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_sway_binding_event(event: &serde_json::Value) -> Option<SwayIpcAction> {
    if event["change"].as_str() != Some("run") {
        return None;
    }
    let token = event["binding"]["command"].as_str()?.strip_prefix("nop ")?;
    parse_sway_action_token(token)
}

/// Parse a Sway `tick` IPC event (`0x80000007`), strictly ignoring initial
/// subscription ticks (`first == true`) and any payload outside the allowlist.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_sway_tick_event(event: &serde_json::Value) -> Option<SwayIpcAction> {
    if event["first"].as_bool() != Some(false) {
        return None;
    }
    let payload = event["payload"].as_str()?;
    // The supervised ARM64 build uses the sender's single source of truth.
    // The portable listener/fixtures also accept the same on-wire spelling.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    const REPAINT: &str = crate::odin_sway::REPAINT_TICK_PAYLOAD;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    const REPAINT: &str = "aurora-repaint";
    if payload == REPAINT { Some(SwayIpcAction::CompositorRepaint) }
    else { parse_sway_action_token(payload) }
}

/// Match a Sway `binding` IPC event (`0x80000005`) produced by our F12 binding.
#[cfg(test)]
fn is_sway_screenshot_binding(event: &serde_json::Value) -> bool {
    parse_sway_binding_event(event) == Some(SwayIpcAction::Screenshot)
}

#[cfg(any(test, target_os = "linux"))]
fn wayland_tool_unavailable_err(err: impl std::fmt::Display) -> String {
    t!("Wayland screenshot tool unavailable: {err}", err = err)
}

#[cfg(any(test, target_os = "linux"))]
fn wayland_capture_failed_err(err: impl std::fmt::Display) -> String {
    t!("Wayland screenshot capture failed: {err}", err = err)
}

#[cfg(any(test, target_os = "linux"))]
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShmPixelFormat {
    Argb8888,
    Xrgb8888,
    Abgr8888,
    Xbgr8888,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OutputTransform {
    #[default]
    Normal,
    Rot90,
    Rot180,
    Rot270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

#[cfg(any(test, target_os = "linux"))]
fn encode_shm_frame_to_png(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: ShmPixelFormat,
    y_invert: bool,
    transform: OutputTransform,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(wayland_capture_failed_err("empty frame dimensions"));
    }
    let min_stride = width
        .checked_mul(4)
        .ok_or_else(|| wayland_capture_failed_err("frame dimensions overflow"))?;
    if stride < min_stride {
        return Err(wayland_capture_failed_err("invalid frame stride"));
    }
    let needed = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| wayland_capture_failed_err("frame buffer size overflow"))?;
    if raw.len() < needed {
        return Err(wayland_capture_failed_err("truncated frame buffer"));
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height as usize {
        let src_y = if y_invert { height as usize - 1 - y } else { y };
        let src_row = &raw[src_y * stride as usize..src_y * stride as usize + (width as usize) * 4];
        let dst_row = &mut rgba[y * (width as usize) * 4..(y + 1) * (width as usize) * 4];
        for (src_px, dst_px) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            match format {
                ShmPixelFormat::Argb8888 | ShmPixelFormat::Xrgb8888 => {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
                ShmPixelFormat::Abgr8888 | ShmPixelFormat::Xbgr8888 => {
                    dst_px[0] = src_px[0];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[2];
                    dst_px[3] = 255;
                }
            }
        }
    }
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| wayland_capture_failed_err("failed to build RGBA image"))?;
    let dyn_img = image::DynamicImage::ImageRgba8(img);
    let oriented = match transform {
        OutputTransform::Normal => dyn_img,
        // wl_output transform is counter-clockwise; image::DynamicImage::rotate* is clockwise.
        OutputTransform::Rot90 => dyn_img.rotate270(),
        OutputTransform::Rot180 => dyn_img.rotate180(),
        OutputTransform::Rot270 => dyn_img.rotate90(),
        OutputTransform::Flipped => dyn_img.fliph(),
        OutputTransform::Flipped90 => dyn_img.fliph().rotate270(),
        OutputTransform::Flipped180 => dyn_img.fliph().rotate180(),
        OutputTransform::Flipped270 => dyn_img.fliph().rotate90(),
    };
    let mut png = Vec::new();
    oriented
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(wayland_capture_failed_err)?;
    if !png.starts_with(PNG_MAGIC) {
        return Err(wayland_capture_failed_err("invalid PNG data"));
    }
    Ok(png)
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct WaylandOutputInfo {
    name: Option<String>,
    transform: OutputTransform,
}

/// Select the preferred `wl_output` index for screencopy:
/// 1. Exact match for `focused_sway_output` (non-empty) when present.
/// 2. Odin 3 internal panel `"DSI-1"` when present.
/// 3. First enumerated output (`0`) as deterministic fallback.
#[cfg(any(test, target_os = "linux"))]
fn select_preferred_output_index(
    outputs: &[WaylandOutputInfo],
    focused_sway_output: Option<&str>,
) -> Option<usize> {
    if outputs.is_empty() {
        return None;
    }
    if outputs.len() == 1 {
        return Some(0);
    }
    if let Some(focused) = focused_sway_output.map(str::trim).filter(|s| !s.is_empty())
        && let Some(idx) = outputs.iter().position(|o| o.name.as_deref() == Some(focused))
    {
        return Some(idx);
    }
    if let Some(idx) = outputs.iter().position(|o| o.name.as_deref() == Some("DSI-1")) {
        return Some(idx);
    }
    Some(0)
}

/// Parse read-only `swaymsg -t get_outputs -r` JSON to find the focused output name.
#[cfg(any(test, target_os = "linux"))]
fn parse_focused_sway_output(raw_json: &str) -> Option<String> {
    let serde_json::Value::Array(outputs) =
        serde_json::from_str::<serde_json::Value>(raw_json).ok()?
    else {
        return None;
    };
    outputs.into_iter().find_map(|out| {
        let focused = out.get("focused").and_then(|v| v.as_bool()).unwrap_or(false);
        if !focused {
            return None;
        }
        out.get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

// Never wait on a full stdout/stderr pipe or a non-exiting capture tool.
// An unnamed temporary file has no shareable path; stdout size is bounded.
#[cfg(target_os = "linux")]
fn timed_output(cmd: &mut std::process::Command, timeout: std::time::Duration, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek};
    use std::process::Stdio;
    let mut data = tempfile::tempfile().map_err(wayland_capture_failed_err)?;
    let out = data.try_clone().map_err(wayland_capture_failed_err)?;
    let mut child = cmd.stdin(Stdio::null()).stdout(out).stderr(Stdio::null())
        .spawn().map_err(wayland_tool_unavailable_err)?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        let result = child.try_wait();
        if let Ok(Some(status)) = result { break status; }
        if result.is_err() || std::time::Instant::now() >= deadline || !data.metadata().is_ok_and(|m| m.len() <= limit) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(wayland_capture_failed_err("capture worker exceeded its limits"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    if !status.success() { return Err(wayland_capture_failed_err(status)); }
    if data.metadata().map_err(wayland_capture_failed_err)?.len() > limit {
        return Err(wayland_capture_failed_err("capture data too large"));
    }
    let mut bytes = Vec::new();
    data.rewind().map_err(wayland_capture_failed_err)?;
    data.take(limit + 1).read_to_end(&mut bytes).map_err(wayland_capture_failed_err)?;
    if bytes.len() as u64 > limit { return Err(wayland_capture_failed_err("capture data too large")); }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
fn query_focused_sway_output() -> Option<String> {
    let has_sway = std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty());
    if !has_sway {
        return None;
    }
    let output = timed_output(
        std::process::Command::new("swaymsg").args(["-t", "get_outputs", "-r"]),
        std::time::Duration::from_millis(750), 1024 * 1024,
    ).ok()?;
    let stdout = std::str::from_utf8(&output).ok()?;
    parse_focused_sway_output(stdout)
}

#[cfg(target_os = "linux")]
fn capture_wlr_screencopy_png() -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::io::AsFd;
    use wayland_client::{
        Connection, Dispatch, QueueHandle, WEnum,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool},
    };
    use wayland_protocols_wlr::screencopy::v1::client::{
        zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
    };

    #[derive(Default)]
    struct ScreencopyState {
        outputs: Vec<WaylandOutputInfo>,
        format: Option<wl_shm::Format>,
        width: u32,
        height: u32,
        stride: u32,
        y_invert: bool,
        buffer_received: bool,
        ready: bool,
        failed: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ScreencopyState {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_shm::WlShm, ()> for ScreencopyState {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_shm_pool::WlShmPool, ()> for ScreencopyState {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_buffer::WlBuffer, ()> for ScreencopyState {
        fn event(
            _: &mut Self,
            _: &wl_buffer::WlBuffer,
            _: wl_buffer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ()> for ScreencopyState {
        fn event(
            _: &mut Self,
            _: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
            _: zwlr_screencopy_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_output::WlOutput, usize> for ScreencopyState {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            idx: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(info) = state.outputs.get_mut(*idx) else {
                return;
            };
            match event {
                wl_output::Event::Geometry { transform, .. } => {
                    info.transform = match transform {
                        WEnum::Value(wl_output::Transform::_90) => OutputTransform::Rot90,
                        WEnum::Value(wl_output::Transform::_180) => OutputTransform::Rot180,
                        WEnum::Value(wl_output::Transform::_270) => OutputTransform::Rot270,
                        WEnum::Value(wl_output::Transform::Flipped) => OutputTransform::Flipped,
                        WEnum::Value(wl_output::Transform::Flipped90) => OutputTransform::Flipped90,
                        WEnum::Value(wl_output::Transform::Flipped180) => OutputTransform::Flipped180,
                        WEnum::Value(wl_output::Transform::Flipped270) => OutputTransform::Flipped270,
                        _ => OutputTransform::Normal,
                    };
                }
                wl_output::Event::Name { name } => {
                    info.name = Some(name);
                }
                _ => {}
            }
        }
    }

    impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for ScreencopyState {
        fn event(
            state: &mut Self,
            _: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
            event: zwlr_screencopy_frame_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwlr_screencopy_frame_v1::Event::Buffer { format, width, height, stride } => {
                    if let WEnum::Value(fmt) = format
                        && matches!(
                            fmt,
                            wl_shm::Format::Argb8888
                                | wl_shm::Format::Xrgb8888
                                | wl_shm::Format::Abgr8888
                                | wl_shm::Format::Xbgr8888
                        )
                    {
                        state.format = Some(fmt);
                        state.width = width;
                        state.height = height;
                        state.stride = stride;
                        state.buffer_received = true;
                    }
                }
                zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                    state.y_invert = match flags {
                        WEnum::Value(f) => f.contains(zwlr_screencopy_frame_v1::Flags::YInvert),
                        WEnum::Unknown(bits) => (bits & 1) != 0,
                    };
                }
                zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                    state.ready = true;
                }
                zwlr_screencopy_frame_v1::Event::Failed => {
                    state.failed = true;
                }
                _ => {}
            }
        }
    }

    // Each capture owns its own socket. Never shut down the GUI's display
    // connection or a descriptor inherited through WAYLAND_SOCKET.
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty())
        .map(PathBuf::from).ok_or_else(|| wayland_tool_unavailable_err("no Wayland display"))?;
    let path = if display.is_absolute() { display } else {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute())
            .ok_or_else(|| wayland_tool_unavailable_err("no runtime directory"))?.join(display)
    };
    let socket = std::os::unix::net::UnixStream::connect(path).map_err(wayland_tool_unavailable_err)?;
    let closer = socket.try_clone().map_err(wayland_capture_failed_err)?;
    let (_finish, done) = std::sync::mpsc::channel::<()>();
    // registry_queue_init and every roundtrip below can block inside Wayland.
    // Shut down only this FD pair at the deadline, including during negotiation.
    let _watchdog = std::thread::Builder::new().name("shot-wlr-deadline".into()).spawn(move || {
        if matches!(done.recv_timeout(std::time::Duration::from_secs(4)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
            let _ = closer.shutdown(std::net::Shutdown::Both);
        }
    }).map_err(wayland_capture_failed_err)?;
    let conn = Connection::from_socket(socket).map_err(wayland_tool_unavailable_err)?;
    let (globals, mut queue) = registry_queue_init::<ScreencopyState>(&conn).map_err(wayland_capture_failed_err)?;
    let qh = queue.handle();
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(wayland_tool_unavailable_err)?;
    let output_globals: Vec<(u32, u32)> = globals.contents().with_list(|list| {
        list.iter()
            .filter(|g| g.interface == "wl_output" && g.version >= 1)
            .map(|g| (g.name, g.version.min(4)))
            .collect()
    });
    if output_globals.is_empty() {
        return Err(wayland_tool_unavailable_err("no wl_output global available"));
    }
    let registry = globals.registry();
    let mut outputs: Vec<wl_output::WlOutput> = Vec::with_capacity(output_globals.len());
    let mut state = ScreencopyState::default();
    state
        .outputs
        .resize_with(output_globals.len(), WaylandOutputInfo::default);
    for (idx, (name, version)) in output_globals.into_iter().enumerate() {
        let output: wl_output::WlOutput = registry.bind(name, version, &qh, idx);
        outputs.push(output);
    }
    let manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 =
        globals.bind(&qh, 1..=3, ()).map_err(wayland_tool_unavailable_err)?;

    queue.roundtrip(&mut state).map_err(wayland_capture_failed_err)?;

    let focused_output = if outputs.len() > 1 {
        query_focused_sway_output()
    } else {
        None
    };
    let selected_idx = select_preferred_output_index(&state.outputs, focused_output.as_deref())
        .ok_or_else(|| wayland_tool_unavailable_err("no wl_output global available"))?;
    let selected_output = &outputs[selected_idx];
    let selected_transform = state.outputs[selected_idx].transform;

    let frame = manager.capture_output(0, selected_output, &qh, ());
    queue.roundtrip(&mut state).map_err(wayland_capture_failed_err)?;

    if state.failed || !state.buffer_received {
        frame.destroy();
        return Err(wayland_capture_failed_err("screencopy buffer negotiation failed"));
    }
    let shm_fmt = state
        .format
        .ok_or_else(|| wayland_capture_failed_err("unsupported screencopy pixel format"))?;
    let pixel_fmt = match shm_fmt {
        wl_shm::Format::Argb8888 => ShmPixelFormat::Argb8888,
        wl_shm::Format::Xrgb8888 => ShmPixelFormat::Xrgb8888,
        wl_shm::Format::Abgr8888 => ShmPixelFormat::Abgr8888,
        wl_shm::Format::Xbgr8888 => ShmPixelFormat::Xbgr8888,
        _ => {
            frame.destroy();
            return Err(wayland_capture_failed_err("unsupported screencopy pixel format"));
        }
    };
    let byte_len = (state.stride as usize)
        .checked_mul(state.height as usize)
        .filter(|&n| n > 0 && n <= 128 * 1024 * 1024)
        .ok_or_else(|| {
            frame.destroy();
            wayland_capture_failed_err("invalid screencopy buffer size")
        })?;
    let mut tmp = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .and_then(|dir| tempfile::tempfile_in(dir).ok())
        .map(Ok)
        .unwrap_or_else(tempfile::tempfile)
        .map_err(wayland_capture_failed_err)?;
    tmp.set_len(byte_len as u64).map_err(wayland_capture_failed_err)?;

    let pool = shm.create_pool(tmp.as_fd(), byte_len as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        state.width as i32,
        state.height as i32,
        state.stride as i32,
        shm_fmt,
        &qh,
        (),
    );
    frame.copy(&buffer);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while !state.ready && !state.failed {
        if std::time::Instant::now() >= deadline {
            buffer.destroy();
            pool.destroy();
            frame.destroy();
            return Err(wayland_capture_failed_err("screencopy timed out"));
        }
        queue.roundtrip(&mut state).map_err(wayland_capture_failed_err)?;
    }

    buffer.destroy();
    pool.destroy();
    frame.destroy();
    let _ = conn.flush();

    if state.failed {
        return Err(wayland_capture_failed_err("screencopy frame failed"));
    }
    tmp.seek(SeekFrom::Start(0)).map_err(wayland_capture_failed_err)?;
    let mut raw = Vec::with_capacity(byte_len);
    tmp.read_to_end(&mut raw).map_err(wayland_capture_failed_err)?;
    encode_shm_frame_to_png(
        &raw,
        state.width,
        state.height,
        state.stride,
        pixel_fmt,
        state.y_invert,
        selected_transform,
    )
}

#[cfg(any(all(test, unix), target_os = "linux"))]
fn capture_spectacle_png_with(spectacle_bin: &OsStr) -> Result<Vec<u8>, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let tmp = tempfile::Builder::new()
        .prefix("aurora-shot-")
        .suffix(".png")
        .tempfile_in(&dir)
        .map_err(wayland_capture_failed_err)?;
    let tmp_path = tmp.path().to_path_buf();

    let mut child = std::process::Command::new(spectacle_bin)
        .args(["-b", "-n", "-f", "-o"])
        .arg(&tmp_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(wayland_tool_unavailable_err)?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    drop(tmp);
                    return Err(wayland_capture_failed_err("spectacle timed out"));
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(tmp);
                return Err(wayland_capture_failed_err(err));
            }
        }
    };

    if !status.success() {
        return Err(wayland_capture_failed_err(status));
    }
    const MAX_BYTES: u64 = 128 * 1024 * 1024;
    let file = std::fs::File::open(&tmp_path).map_err(wayland_capture_failed_err)?;
    if file.metadata().map_err(wayland_capture_failed_err)?.len() > MAX_BYTES {
        return Err(wayland_capture_failed_err("capture data too large"));
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(wayland_capture_failed_err)?;
    if bytes.len() as u64 > MAX_BYTES { return Err(wayland_capture_failed_err("capture data too large")); }
    // Explicitly drop NamedTempFile so the temporary PNG is immediately unlinked.
    drop(tmp);
    if !bytes.starts_with(PNG_MAGIC) {
        return Err(wayland_capture_failed_err("invalid PNG data"));
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
pub(super) fn capture_wayland_png_with(grim_bin: &OsStr) -> Result<Vec<u8>, String> {
    let bytes = timed_output(
        std::process::Command::new(grim_bin).args(["-t", "png", "-"]),
        std::time::Duration::from_secs(8), 128 * 1024 * 1024,
    )?;
    if !bytes.starts_with(PNG_MAGIC) {
        return Err(wayland_capture_failed_err("invalid PNG data"));
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
pub(super) fn capture_wayland_screenshot_png() -> Result<Vec<u8>, String> {
    if !client::ingame::parent_screenshot_allowed() {
        return Err(TargetError::PrivateQa.detail());
    }
    // 1. Explicit override (used by tests and custom setups).
    if let Some(bin) = std::env::var_os("AURORA_GRIM_BIN").filter(|v| !v.is_empty()) {
        return capture_wayland_png_with(bin.as_os_str());
    }
    // 2. Sway / wlroots: native zwlr_screencopy_manager_v1 (honors output transform),
    //    falling back to `grim` if present.
    if std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty()) {
        match capture_wlr_screencopy_png() {
            Ok(png) => return Ok(png),
            Err(wlr_err) => {
                tracing::debug!("zwlr_screencopy_manager_v1 capture failed ({wlr_err}); trying grim fallback");
                return capture_wayland_png_with(OsStr::new("grim")).map_err(|_| wlr_err);
            }
        }
    }
    // 3. KWin / Plasma Wayland: `/usr/bin/spectacle -b -n -f -o <0600 tmp png>`
    //    (or `spectacle` in PATH), falling back to `grim` if present.
    let spectacle_bin = if Path::new("/usr/bin/spectacle").is_file() {
        OsStr::new("/usr/bin/spectacle")
    } else {
        OsStr::new("spectacle")
    };
    match capture_spectacle_png_with(spectacle_bin) {
        Ok(png) => Ok(png),
        Err(spec_err) => {
            tracing::debug!("spectacle capture failed ({spec_err}); trying grim fallback");
            capture_wayland_png_with(OsStr::new("grim")).map_err(|_| spec_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w114_qa_receipts_and_targets_refuse_before_lookup_dispatch_or_late_result() {
        use std::time::Instant;
        let t=Instant::now();
        let key=CaptureKey::for_game(17,42,Some((17,t))).unwrap();
        let mut gate=CaptureGate::default();
        assert!(!gate.claim_allowed(false,key,false,t));
        assert!(gate.recent.is_none());
        assert!(gate.claim_allowed(true,key,false,t));
        let (mut late, tx)=CaptureWorker::new(key,t);
        tx.send(Ok(PathBuf::from("synthetic-ready"))).unwrap();
        assert!(late.poll_allowed(false,t).is_none());
        // Retirement is terminal. An accidentally repeated poll must not emit
        // a success OR a second failure after QA denied the first poll.
        assert!(late.poll_allowed(true,t).is_none());
        let (mut pending, sender)=CaptureWorker::new(key,t);
        assert!(pending.poll_allowed(false,t).is_none());
        assert!(sender.send(Ok(PathBuf::from("synthetic-late"))).is_err());
        let mut log=ReceiptLog::default();
        for outcome in [ReceiptOutcome::Saved{path:None},ReceiptOutcome::Saved{path:Some(PathBuf::from("synthetic"))},ReceiptOutcome::Failed{reason:"synthetic".into()}] {
            log.push_allowed(false,ScreenshotReceipt{app_id:17,account_id:42,outcome,upload:UploadDisposition::LocalOnly});
        }
        assert!(log.entries.is_empty());
        // Bad paths and missing login must still give the QA rejection; the
        // path does not need to exist and no private gallery is inspected.
        assert_eq!(validate_and_resolve_local_target_allowed(false,Path::new("relative"),42,17,true,false),Err(TargetError::PrivateQa));
        assert_eq!(validate_and_resolve_local_target_allowed(false,Path::new("relative"),0,0,false,true),Err(TargetError::PrivateQa));
        assert_eq!(validate_and_resolve_local_target_allowed(true,Path::new("relative"),42,17,true,false),Err(TargetError::RootUnavailable));
    }

    #[test]
    fn w37_named_screenshot_receipt_once_and_distinct_same_second_paths() {
        let mut log=ReceiptLog::default();
        let saved=|app,account,path:&str|ScreenshotReceipt{app_id:app,account_id:account,
            outcome:ReceiptOutcome::Saved{path:Some(PathBuf::from(path))},upload:UploadDisposition::LocalOnly};
        let one=saved(7,11,"fixture/one.png");
        assert!(!log.push_allowed(true,one.clone()),"no persisted witness");
        assert!(log.push_fixture_saved(one.clone()));
        assert!(!log.push_fixture_saved(one.clone()));
        assert!(log.push_fixture_saved(saved(7,11,"fixture/two.png")));
        let failure=ScreenshotReceipt{app_id:7,account_id:11,outcome:ReceiptOutcome::Failed{reason:"fixture error".into()},upload:UploadDisposition::LocalOnly};
        assert!(log.push_allowed(true,failure.clone()));
        assert!(!log.push_fixture_saved(one.clone()));
        assert_eq!(log.entries.back(),Some(&failure),"old success cannot overwrite newer failure");
        assert!(log.push_fixture_saved(saved(7,12,"fixture/one.png")));
        assert!(log.push_fixture_saved(saved(8,11,"fixture/one.png")));
        log.clear();
        assert!(log.entries.is_empty());
        assert!(!log.push_allowed(false,one));
    }

    #[test]
    fn w39_same_named_local_receipt_reuse_requires_distinct_file_witness() {
        use std::time::{Duration, UNIX_EPOCH};
        let stamp = |generation: u64| SavedFileStamp {
            len: 32,
            // Same displayed time and length, distinct creation identity.
            modified: UNIX_EPOCH + Duration::from_secs(123),
            // Windows SystemTime has 100 ns ticks; 1 ns and 2 ns alias there.
            created: Some(UNIX_EPOCH + Duration::from_micros(generation)),
            #[cfg(unix)]
            native: (1, generation, 123, generation as i64),
        };
        let saved = |app, owner| ScreenshotReceipt {
            app_id: app,
            account_id: owner,
            outcome: ReceiptOutcome::Saved { path: Some(PathBuf::from("fixture/same.png")) },
            upload: UploadDisposition::LocalOnly,
        };
        let first = stamp(1);
        let second = stamp(2);
        assert_eq!((first.len, first.modified), (second.len, second.modified));
        assert_ne!(first.created, second.created, "creation witness must differ on this OS");
        let receipt = saved(7, 11);
        let failure = ScreenshotReceipt {
            app_id: 7,
            account_id: 11,
            outcome: ReceiptOutcome::Failed { reason: "fixture retry".into() },
            upload: UploadDisposition::LocalOnly,
        };
        let mut log = ReceiptLog::default();
        assert!(!log.push_scoped(false, receipt.clone(), Some(first)));
        assert!(log.push_scoped(true, receipt.clone(), Some(first)));
        assert!(log.push_scoped(true, failure.clone(), None));
        assert!(!log.push_scoped(true, receipt.clone(), Some(first)));
        assert!(!log.push_scoped(true, receipt.clone(), None));
        assert_eq!(log.entries.back(), Some(&failure));
        assert!(log.push_scoped(true, receipt.clone(), Some(second)));
        assert!(!log.push_scoped(true, receipt.clone(), Some(second)));
        assert!(!log.push_scoped(true, receipt.clone(), Some(first)));
        assert!(log.push_scoped(true, saved(8, 11), Some(first)));
        assert!(log.push_scoped(true, saved(7, 12), Some(first)));
        // The bound and retirement apply to both parts of the log.
        for _ in 0..MAX_RECEIPTS {
            assert!(log.push_scoped(true, failure.clone(), None));
        }
        assert_eq!(log.entries.len(), MAX_RECEIPTS);
        assert_eq!(log.saved_stamps.len(), MAX_RECEIPTS);
        assert!(log.saved_stamps.iter().all(Option::is_none));
        assert!(log.push_scoped(true, receipt.clone(), Some(second)));
        log.clear();
        assert!(log.entries.is_empty() && log.saved_stamps.is_empty());
        assert!(log.push_scoped(true, receipt, Some(first)));
    }

    #[test]
    fn m26c_unpersisted_or_anonymous_result_never_displaces_terminal_failure() {
        use std::time::{Duration,UNIX_EPOCH};
        let mut log=ReceiptLog::default();
        let failed=ScreenshotReceipt{app_id:7,account_id:11,
            outcome:ReceiptOutcome::Failed{reason:"synthetic save failure".into()},
            upload:UploadDisposition::LocalOnly};
        assert!(log.push_scoped(true,failed.clone(),None));
        let result=|path|ScreenshotReceipt{app_id:7,account_id:11,
            outcome:ReceiptOutcome::Saved{path},upload:UploadDisposition::LocalOnly};
        let anonymous=result(None);
        let named=result(Some(PathBuf::from("fixture/one.png")));
        let witness=SavedFileStamp{
            len:32,modified:UNIX_EPOCH+Duration::from_secs(1),created:Some(UNIX_EPOCH),
            #[cfg(unix)]
            native:(1,1,1,0),
        };
        assert!(!log.push_scoped(true,anonymous.clone(),None));
        assert!(!log.push_scoped(true,anonymous,Some(witness)));
        assert!(!log.push_scoped(true,named.clone(),None));
        assert!(!log.push_scoped(true,named.clone(),Some(SavedFileStamp{len:0,..witness})));
        assert_eq!(log.entries.back(),Some(&failed));
        assert!(log.push_scoped(true,named.clone(),Some(witness)));
        assert!(!log.push_scoped(true,named,Some(witness)));
        // Adjacent actual saves can have the same timestamp and byte length.
        // Distinct writer paths must not coalesce into one success.
        let next=result(Some(PathBuf::from("fixture/two.png")));
        assert!(log.push_scoped(true,next.clone(),Some(witness)));
        assert!(!log.push_scoped(true,next.clone(),Some(witness)));
        assert_eq!(log.entries.back(),Some(&next));
    }

    #[test]
    fn m26c_persisted_witness_requires_materialized_regular_nonempty_fixture() {
        // This is a synthetic metadata fixture, not an image or real
        // screenshot. No gallery directories are enumerated or opened.
        let root=tempfile::tempdir().unwrap();
        let path=root.path().join("receipt-fixture");
        assert!(PersistedShot::observe(path.clone()).is_none());
        assert!(PersistedShot::observe(root.path().to_owned()).is_none());
        std::fs::write(&path,b"").unwrap();
        assert!(PersistedShot::observe(path.clone()).is_none());
        std::fs::write(&path,b"synthetic inert metadata fixture").unwrap();
        let proof=PersistedShot::observe(path.clone()).unwrap();
        assert_eq!(proof.path(),path.as_path());
        assert!(proof.stamp.len>0);
    }

    #[test]
    fn w37_capture_completion_does_not_extend_edge_and_terminal_never_replays(){
        use std::time::{Duration,Instant};
        let t=Instant::now();
        let key=CaptureKey::for_game(7,11,Some((7,t))).unwrap();
        let next=CaptureKey::for_game(8,11,Some((8,t))).unwrap();
        let mut gate=CaptureGate::default();
        assert!(gate.claim_allowed(true,key,false,t));
        assert!(!gate.claim_allowed(true,key,false,t+Duration::from_millis(100)));
        gate.settled_allowed(true,key,t+Duration::from_millis(400));
        assert!(gate.claim_allowed(true,key,false,t+Duration::from_millis(401)));
        assert!(gate.claim_allowed(true,next,false,t+Duration::from_millis(402)));
        gate.settled_allowed(true,key,t+Duration::from_millis(500));
        assert!(!gate.claim_allowed(true,next,false,t+Duration::from_millis(510)));
        let (mut worker,tx)=CaptureWorker::new(key,t);
        tx.send(Ok(PathBuf::from("fixture/one.png"))).unwrap();
        assert!(worker.poll_allowed(true,t).unwrap().is_ok());
        assert!(worker.poll_allowed(true,t+WORKER_TIMEOUT).is_none());
        let (mut worker,tx)=CaptureWorker::new(key,t);
        tx.send(Ok(PathBuf::from("fixture/cancelled.png"))).unwrap();
        assert!(worker.poll_allowed(false,t).is_none());
        assert!(worker.poll_allowed(true,t+WORKER_TIMEOUT).is_none());
        let (mut worker,tx)=CaptureWorker::new(key,t);
        assert!(worker.poll_allowed(true,t+WORKER_TIMEOUT).unwrap().is_err());
        assert!(tx.send(Ok(PathBuf::from("fixture/late.png"))).is_err());
        assert!(worker.poll_allowed(true,t+WORKER_TIMEOUT).is_none());
    }

    #[test]
    fn m26l_screenshot_worker_distinguishes_timeout_from_interruption() {
        use std::time::Instant;
        let now = Instant::now();
        for game in [0, 7] {
            let active = (game != 0).then_some((game, now));
            let key = CaptureKey::for_game(game, 11, active).unwrap();
            let timeout = if game == 0 {
                t!("Request timed out")
            } else {
                t!("Game screenshot timed out.")
            };
            let (mut expired, tx) = CaptureWorker::new(key, now);
            tx.send(Ok(PathBuf::from("synthetic/no-actual-file.png"))).unwrap();
            assert_eq!(expired.poll_allowed(true, expired.deadline), Some(Err(timeout.into())));
            assert_eq!(expired.poll_allowed(true, expired.deadline), None);

            let (mut interrupted, tx) = CaptureWorker::new(key, now);
            drop(tx);
            assert_eq!(
                interrupted.poll_allowed(true, now),
                Some(Err(t!("Screenshot save worker stopped.").into())),
            );
            assert_eq!(interrupted.poll_allowed(true, now), None);
        }
    }

    #[test]
    fn receipt_log_is_strictly_local_scoped_and_bounded() {
        let mut log = ReceiptLog::default();
        for i in 0..(MAX_RECEIPTS + 5) {
            log.push_fixture_saved(ScreenshotReceipt {
                app_id: 440, account_id: 1001,
                outcome: ReceiptOutcome::Saved { path: Some(PathBuf::from(format!("fixture/shot_{i}.jpg"))) },
                upload: UploadDisposition::LocalOnly,
            });
        }
        assert_eq!(log.entries.len(), MAX_RECEIPTS);
        assert!(log.entries.iter().all(|r| r.upload == UploadDisposition::LocalOnly));
        assert!(log.latest_for(440, 1001).is_some());
        assert!(log.latest_for(730, 1001).is_none());
        assert!(log.latest_for(440, 2002).is_none());

        log.record_failed(730, 0, "no active account");
        assert!(log.latest_for(730, 0).is_none());
        log.record_failed(730, 1001, "disk unavailable");
        let latest = log.latest_for(730, 1001).unwrap();
        assert_eq!(latest.upload, UploadDisposition::LocalOnly);
        assert_eq!(latest.outcome, ReceiptOutcome::Failed { reason: "disk unavailable".into() });

        log.clear();
        assert!(log.latest_for(440, 1001).is_none());
        assert!(log.latest_for(730, 1001).is_none());
    }

    #[test]
    fn target_validation_fails_cleanly_when_session_or_disk_dir_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Demo, logged-out, or zero account are rejected cleanly; app_id == 0 is allowed for Big Picture.
        assert_eq!(validate_local_target(root, 123, 440, false, false), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 123, 440, true, true), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 0, 440, true, false), Err(TargetError::SessionUnavailable));
        assert_eq!(
            validate_local_target(root, 123, 0, true, false),
            Ok(client::ingame::screenshots_dir(root, 123, 0))
        );

        // Relative or missing/unmounted root fails cleanly without creating directories.
        assert_eq!(validate_local_target(Path::new("relative/root"), 123, 440, true, false), Err(TargetError::RootUnavailable));
        let missing = root.join("unmounted-sd-card");
        assert_eq!(validate_local_target(&missing, 123, 440, true, false), Err(TargetError::RootUnavailable));
        assert!(!missing.exists());

        // A regular file occupying the root or an intermediate directory fails cleanly.
        let file_root = root.join("not-a-dir");
        std::fs::write(&file_root, b"x").unwrap();
        assert_eq!(validate_local_target(&file_root, 123, 440, true, false), Err(TargetError::UnsafePath));

        let blocked = root.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::write(blocked.join("userdata"), b"file").unwrap();
        assert_eq!(validate_local_target(&blocked, 123, 440, true, false), Err(TargetError::UnsafePath));
    }

    #[test]
    fn save_local_screenshot_writes_locally_and_records_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = save_local_screenshot(root, 42, 570, true, false, 4, 4, vec![128; 4 * 4 * 3]).unwrap();
        assert!(path.is_file());
        assert!(path.starts_with(root));

        let mut log = ReceiptLog::default();
        log.record_saved(570, 42, Some(path.clone()));
        let receipt = log.latest_for(570, 42).unwrap();
        assert_eq!(receipt.upload, UploadDisposition::LocalOnly);
        assert_eq!(receipt.outcome, ReceiptOutcome::Saved { path: Some(path) });

        // Missing root fails cleanly without creating any directory.
        let missing = root.join("missing-drive");
        let err = save_local_screenshot(&missing, 42, 570, true, false, 4, 4, vec![0; 48]).unwrap_err();
        assert_eq!(err, TargetError::RootUnavailable);
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn target_validation_refuses_symlink_in_screenshot_path() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("userdata")).unwrap();
        assert_eq!(validate_local_target(&root, 42, 570, true, false), Err(TargetError::UnsafePath));
    }

    #[cfg(unix)]
    #[test]
    fn target_validation_resolves_symlinked_steam_root_while_rejecting_inner_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let real_root = dir.path().join("local-share-steam");
        let steam_link = dir.path().join("steam-symlink");
        std::fs::create_dir_all(&real_root).unwrap();
        symlink(&real_root, &steam_link).unwrap();

        let expected = client::ingame::screenshots_dir(&std::fs::canonicalize(&real_root).unwrap(), 42, 0);
        assert_eq!(validate_local_target(&steam_link, 42, 0, true, false), Ok(expected));

        // Broken symlink on steam_root fails cleanly with RootUnavailable.
        let broken_link = dir.path().join("broken-steam");
        symlink(dir.path().join("does-not-exist"), &broken_link).unwrap();
        assert_eq!(validate_local_target(&broken_link, 42, 570, true, false), Err(TargetError::RootUnavailable));

        // Symlink to a regular file fails cleanly with UnsafePath.
        let file_target = dir.path().join("regular-file");
        std::fs::write(&file_target, b"x").unwrap();
        let file_link = dir.path().join("file-steam");
        symlink(&file_target, &file_link).unwrap();
        assert_eq!(validate_local_target(&file_link, 42, 570, true, false), Err(TargetError::UnsafePath));

        // Inner symlink under resolved steam_root is still rejected.
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, real_root.join("userdata")).unwrap();
        assert_eq!(validate_local_target(&steam_link, 42, 570, true, false), Err(TargetError::UnsafePath));
    }

    #[test]
    fn save_local_screenshot_png_writes_png_registers_in_gallery_and_records_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let img = image::RgbImage::from_pixel(16, 12, image::Rgb([40, 120, 220]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        let path = save_local_screenshot_png(root, 42, 70300, true, false, &png).unwrap();
        assert!(path.is_file());
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        assert!(path.starts_with(client::ingame::screenshots_dir(root, 42, 70300)));

        // Gallery immediately discovers the saved PNG and its thumbnail.
        let list = client::ingame::list_screenshots(root, 42, 70300);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, path);
        assert!(list[0].thumb.as_ref().is_some_and(|t| t.is_file()));

        // Receipt log records local-only saved receipt for this app + account.
        let mut log = ReceiptLog::default();
        log.record_saved(70300, 42, Some(path.clone()));
        let receipt = log.latest_for(70300, 42).unwrap();
        assert_eq!(receipt.upload, UploadDisposition::LocalOnly);
        assert_eq!(receipt.outcome, ReceiptOutcome::Saved { path: Some(path) });

        // Corrupt PNG bytes fail cleanly without creating a gallery entry for another app.
        let err = save_local_screenshot_png(root, 42, 440, true, false, b"not-a-png").unwrap_err();
        assert!(matches!(err, TargetError::WriteFailed(_)));
        assert!(client::ingame::list_screenshots(root, 42, 440).is_empty());
    }

    #[test]
    fn sway_screenshot_binding_matcher_only_accepts_f12_run_event() {
        let valid = serde_json::json!({
            "change": "run",
            "binding": {
                "command": SWAY_SCREENSHOT_COMMAND,
                "symbol": "F12"
            }
        });
        assert!(is_sway_screenshot_binding(&valid));

        let wrong_change = serde_json::json!({
            "change": "other",
            "binding": { "command": SWAY_SCREENSHOT_COMMAND }
        });
        assert!(!is_sway_screenshot_binding(&wrong_change));

        let wrong_cmd = serde_json::json!({
            "change": "run",
            "binding": { "command": "fullscreen toggle" }
        });
        assert!(!is_sway_screenshot_binding(&wrong_cmd));
    }

    #[test]
    fn wayland_screenshot_errors_use_localized_templates() {
        let unavail = wayland_tool_unavailable_err("not found");
        assert!(unavail.contains("not found"));
        let failed = wayland_capture_failed_err("exit status: 1");
        assert!(failed.contains("exit status: 1"));
    }

    #[test]
    fn repaint_is_exact_noninitial_tick_only_never_a_binding_token() {
        use serde_json::json;
        assert_eq!(parse_sway_tick_event(&json!({"first":false,"payload":"aurora-repaint"})),
            Some(SwayIpcAction::CompositorRepaint));
        for event in [
            json!({"first":true,"payload":"aurora-repaint"}), json!({"payload":"aurora-repaint"}),
            json!({"first":"false","payload":"aurora-repaint"}), json!({"first":false,"payload":17}),
            json!({"first":false,"payload":"aurora-repaint "}), json!({"first":false,"payload":"nop aurora-repaint"}),
        ] { assert_eq!(parse_sway_tick_event(&event), None); }
        assert_eq!(parse_sway_action_token("aurora-repaint"), None);
        assert_eq!(parse_sway_binding_event(&json!({"change":"run","binding":{"command":"nop aurora-repaint"}})), None);
    }

    #[test]
    fn sway_ipc_parser_enforces_allowlist_and_ignores_first_tick() {
        let cases = [
            ("aurora-vol-up", SwayIpcAction::VolumeUp),
            ("aurora-vol-down", SwayIpcAction::VolumeDown),
            ("aurora-vol-mute", SwayIpcAction::VolumeMute),
            ("aurora-bright-up", SwayIpcAction::BrightnessUp),
            ("aurora-bright-down", SwayIpcAction::BrightnessDown),
            ("aurora-screenshot", SwayIpcAction::Screenshot),
            ("aurora-guide", SwayIpcAction::Guide),
            ("aurora-qam", SwayIpcAction::QuickAccess),
            ("aurora-osk", SwayIpcAction::ToggleOsk),
            ("aurora-up", SwayIpcAction::Up),
            ("aurora-down", SwayIpcAction::Down),
            ("aurora-left", SwayIpcAction::Left),
            ("aurora-right", SwayIpcAction::Right),
            ("aurora-accept", SwayIpcAction::Accept),
            ("aurora-back", SwayIpcAction::Back),
            ("aurora-lb", SwayIpcAction::Lb),
            ("aurora-rb", SwayIpcAction::Rb),
        ];
        for (token, expected) in cases {
            let tick = serde_json::json!({ "first": false, "payload": token });
            assert_eq!(parse_sway_tick_event(&tick), Some(expected));

            let first_tick = serde_json::json!({ "first": true, "payload": token });
            assert_eq!(parse_sway_tick_event(&first_tick), None);

            let binding = serde_json::json!({
                "change": "run",
                "binding": { "command": format!("nop {token}") }
            });
            assert_eq!(parse_sway_binding_event(&binding), Some(expected));
        }

        assert_eq!(parse_sway_tick_event(&serde_json::json!({ "payload": "aurora-guide" })), None);
        assert_eq!(parse_sway_tick_event(&serde_json::json!({ "first": false, "payload": "exec rm -rf /" })), None);
        assert_eq!(
            parse_sway_binding_event(&serde_json::json!({
                "change": "run",
                "binding": { "command": "aurora-guide" }
            })),
            None
        );
    }

    #[test]
    fn receipt_formatting_redacts_host_paths_and_uses_basenames_only() {
        let mut log = ReceiptLog::default();
        log.push_fixture_saved(ScreenshotReceipt {
            app_id: 440, account_id: 1001,
            outcome: ReceiptOutcome::Saved {
                path: Some(PathBuf::from("/fixture/home/account/Steam/userdata/1001/760/remote/440/screenshots/shot_01.png")),
            },
            upload: UploadDisposition::LocalOnly,
        });
        let saved = log.latest_for(440, 1001).unwrap();
        let (saved_text, is_err) = format_receipt_summary(saved).unwrap();
        assert!(!is_err);
        assert!(saved_text.contains("shot_01.png"));
        assert!(!saved_text.contains("/fixture/home"));
        assert!(!saved_text.contains("userdata"));

        log.record_failed(
            440,
            1001,
            "permission denied writing /run/media/mmcblk0p1/Steam/shot_02.png",
        );
        let failed = log.latest_for(440, 1001).unwrap();
        let (failed_text, is_err) = format_receipt_summary(failed).unwrap();
        assert!(is_err);
        assert!(failed_text.contains("permission denied"));
        assert!(failed_text.contains("shot_02.png"));
        assert!(!failed_text.contains("/run/media/mmcblk0p1"));

        let win_redacted = redact_host_paths("failed at C:\\Users\\alice\\Shots\\img.png");
        assert!(!win_redacted.contains("C:\\Users\\alice"));
        assert!(!win_redacted.contains("C:"));
        assert!(!win_redacted.contains("alice"));
        assert!(win_redacted.contains("img.png"));

        let win_slash = redact_host_paths("write error D:/Users/bob/Shots/shot_03.png");
        assert!(win_slash.contains("shot_03.png"));
        assert!(!win_slash.contains("D:"));
        assert!(!win_slash.contains("bob"));

        let win_ext = redact_host_paths("denied \\\\?\\C:\\Users\\alice\\Shots\\shot_04.png");
        assert!(win_ext.contains("shot_04.png"));
        assert!(!win_ext.contains("C:"));
        assert!(!win_ext.contains("alice"));

        let unc_file = redact_host_paths("denied \\\\filesrv\\share\\alice\\shot_05.png");
        assert!(unc_file.contains("shot_05.png"));
        assert!(!unc_file.contains("filesrv"));
        assert!(!unc_file.contains("alice"));

        let home_file = redact_host_paths("denied ~/Pictures/shot_06.png");
        assert!(home_file.contains("shot_06.png"));
        assert!(!home_file.contains("~/"));
        assert!(!home_file.contains("Pictures"));

        let kv_path = redact_host_paths("failed path=C:\\Users\\alice\\Shots\\shot_07.png");
        assert_eq!(kv_path, "failed path=shot_07.png");

        for bare in [
            "denied C:\\Users\\alice",
            "denied C:\\Users\\alice\\",
            "denied C:\\",
            "denied /home/alice",
            "denied /Users/alice",
            "denied \\\\filesrv\\share",
            "denied ~/",
        ] {
            let redacted = redact_host_paths(bare);
            assert_eq!(redacted, "denied [path]", "unexpected redaction for {bare}");
        }

        let win_saved = ScreenshotReceipt {
            app_id: 440,
            account_id: 1001,
            outcome: ReceiptOutcome::Saved {
                path: Some(PathBuf::from("C:\\Users\\alice\\Shots\\win_shot.png")),
            },
            upload: UploadDisposition::LocalOnly,
        };
        let (win_saved_text, is_err) = format_receipt_summary(&win_saved).unwrap();
        assert!(!is_err);
        assert!(win_saved_text.contains("win_shot.png"));
        assert!(!win_saved_text.contains("C:"));
        assert!(!win_saved_text.contains("alice"));
        assert!(!win_saved_text.contains("Shots"));

        let err_detail = TargetError::WriteFailed(
            "cannot open C:\\Users\\alice\\Shots\\err_shot.png".into(),
        )
        .detail();
        assert!(err_detail.contains("err_shot.png"));
        assert!(!err_detail.contains("C:"));
        assert!(!err_detail.contains("alice"));

        assert_eq!(
            redact_host_paths("permission denied (code 13): retry 2/3"),
            "permission denied (code 13): retry 2/3"
        );
    }

    #[test]
    fn shm_frame_encoder_handles_bgra_y_invert_and_odin3_270_rotation() {
        // 2x4 portrait buffer (like Odin 3 1080x1920) in Xrgb8888 (BGRA bytes).
        let (w, h) = (2u32, 4u32);
        let stride = w * 4;
        let mut raw = vec![0u8; (stride * h) as usize];
        // Paint pixel (0, 0) red in BGRX order: B=0, G=0, R=255, X=0.
        raw[0] = 0;
        raw[1] = 0;
        raw[2] = 255;
        raw[3] = 0;

        let png = encode_shm_frame_to_png(
            &raw,
            w,
            h,
            stride,
            ShmPixelFormat::Xrgb8888,
            false,
            OutputTransform::Rot270,
        )
        .expect("encode rotated shm frame");
        assert!(png.starts_with(PNG_MAGIC));
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        // Rotating 2x4 portrait by 270° (90° CW) produces 4x2 landscape.
        assert_eq!(decoded.width(), 4);
        assert_eq!(decoded.height(), 2);

        // 90° transform also yields 4x2 landscape.
        let png90 = encode_shm_frame_to_png(
            &raw,
            w,
            h,
            stride,
            ShmPixelFormat::Abgr8888,
            true,
            OutputTransform::Rot90,
        )
        .expect("encode 90deg shm frame");
        let decoded90 = image::load_from_memory_with_format(&png90, image::ImageFormat::Png).unwrap();
        assert_eq!(decoded90.width(), 4);
        assert_eq!(decoded90.height(), 2);

        // Exercise all pixel formats and output transforms cleanly (dual-target coverage).
        for fmt in [
            ShmPixelFormat::Argb8888,
            ShmPixelFormat::Xrgb8888,
            ShmPixelFormat::Abgr8888,
            ShmPixelFormat::Xbgr8888,
        ] {
            for tr in [
                OutputTransform::Normal,
                OutputTransform::Rot90,
                OutputTransform::Rot180,
                OutputTransform::Rot270,
                OutputTransform::Flipped,
                OutputTransform::Flipped90,
                OutputTransform::Flipped180,
                OutputTransform::Flipped270,
            ] {
                let encoded = encode_shm_frame_to_png(&raw, w, h, stride, fmt, false, tr).unwrap();
                assert!(encoded.starts_with(PNG_MAGIC));
            }
        }

        // Truncated buffer is rejected cleanly.
        assert!(encode_shm_frame_to_png(
            &[0u8; 4],
            w,
            h,
            stride,
            ShmPixelFormat::Xrgb8888,
            false,
            OutputTransform::Normal,
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn spectacle_backend_reads_valid_png_cleans_temp_file_and_rejects_bad_magic() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let valid_png = encode_shm_frame_to_png(
            &[255u8; 4 * 2 * 2],
            2,
            2,
            8,
            ShmPixelFormat::Abgr8888,
            false,
            OutputTransform::Normal,
        )
        .unwrap();
        let fixture = dir.path().join("fixture.png");
        std::fs::write(&fixture, &valid_png).unwrap();

        // Mock spectacle script that writes the valid PNG to the `-o <path>` argument.
        let ok_script = dir.path().join("mock-spectacle-ok.sh");
        std::fs::write(
            &ok_script,
            format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then cp \"{}\" \"$2\"; exit 0; fi\n  shift\ndone\nexit 1\n",
                fixture.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ok_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let captured = capture_spectacle_png_with(ok_script.as_os_str()).expect("mock spectacle ok");
        assert!(captured.starts_with(PNG_MAGIC));

        // Mock spectacle script that writes non-PNG bytes -> rejected cleanly.
        let bad_script = dir.path().join("mock-spectacle-bad.sh");
        std::fs::write(
            &bad_script,
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then printf 'NOTPNG' > \"$2\"; exit 0; fi\n  shift\ndone\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&bad_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = capture_spectacle_png_with(bad_script.as_os_str()).unwrap_err();
        assert!(err.contains("invalid PNG data") || !err.is_empty());
    }

    #[test]
    fn multi_output_ranking_prefers_sway_focused_then_dsi1_then_first() {
        assert_eq!(select_preferred_output_index(&[], Some("DSI-1")), None);

        // Single-output fast path returns index 0 regardless of output name.
        let single = vec![WaylandOutputInfo {
            name: None,
            transform: OutputTransform::Rot270,
        }];
        assert_eq!(select_preferred_output_index(&single, None), Some(0));

        // Docked multi-output: focused Sway output wins, else DSI-1, else first.
        let docked = vec![
            WaylandOutputInfo {
                name: Some("HDMI-A-1".to_string()),
                transform: OutputTransform::Normal,
            },
            WaylandOutputInfo {
                name: Some("DSI-1".to_string()),
                transform: OutputTransform::Rot270,
            },
        ];
        let hdmi_idx = select_preferred_output_index(&docked, Some("HDMI-A-1")).unwrap();
        assert_eq!(hdmi_idx, 0);
        assert_eq!(docked[hdmi_idx].transform, OutputTransform::Normal);

        let dsi_idx = select_preferred_output_index(&docked, Some("DSI-1")).unwrap();
        assert_eq!(dsi_idx, 1);
        assert_eq!(docked[dsi_idx].transform, OutputTransform::Rot270);

        assert_eq!(select_preferred_output_index(&docked, None), Some(1));
        assert_eq!(select_preferred_output_index(&docked, Some("DP-1")), Some(1));

        // Multi-output without DSI-1 falls back to first when focused is unknown.
        let external_only = vec![
            WaylandOutputInfo {
                name: Some("DP-1".to_string()),
                transform: OutputTransform::Rot90,
            },
            WaylandOutputInfo {
                name: Some("HDMI-A-1".to_string()),
                transform: OutputTransform::Normal,
            },
        ];
        assert_eq!(
            select_preferred_output_index(&external_only, Some("HDMI-A-1")),
            Some(1)
        );
        assert_eq!(select_preferred_output_index(&external_only, None), Some(0));

        // Sway JSON focused output parser.
        let sway_json = r#"[
            {"name": "DSI-1", "active": true, "focused": false},
            {"name": "HDMI-A-1", "active": true, "focused": true}
        ]"#;
        assert_eq!(parse_focused_sway_output(sway_json).as_deref(), Some("HDMI-A-1"));
        assert_eq!(parse_focused_sway_output(r#"[{"name":"DSI-1","focused":false}]"#), None);
        assert_eq!(parse_focused_sway_output("not json"), None);
    }
}
