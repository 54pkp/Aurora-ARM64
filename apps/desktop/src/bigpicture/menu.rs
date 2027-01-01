//! Big Picture's main and power menus.

use super::focus::{Dir, Focus, Hit, Place, Scroller, ease};
use super::input::Press;
use super::steam_skin::SpMotion;
#[cfg(test)]
use super::steam_skin_switch::ActiveSkin;
use super::steam_ui;
use super::system::power::{
    ACTIONS as POWER_ACTIONS, Availability, Blocked, Failure, Outcome as PowerOutcome, PowerAction, PowerStatus,
    effective_availability, ConfirmContext, ConfirmFocus, ConfirmModal, DestructiveAction, DownloadConsent,
    managed_desktop_switch_target, PowerReview as ScopedPowerReview, PowerReviewRejection,
};
use super::{BigPicture, Frame, Page, Tab, paint, quick_access};
use crate::overlay::GameStopReview;
#[cfg(test)]
use crate::test_textures::FrameTextures;
use client::Command;
use egui::{Align2, Color32, Id, Rangef, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, DownloadPhase, DownloadStatus, Persona, PersonaState, SteamId};
use ui::{Theme, icons, widgets as w};

const OPEN_SECS: f32 = 0.28;

/// Which viewport edge a slide-over drawer anchors to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DrawerEdge {
    Left,
    Right,
}

/// Returns `true` when `ActiveSkin::SteamGameMode` is active in `egui::Context`
/// temp storage (published by `BigPicture::show`). Defaults to `true`
/// (`ActiveSkin::SteamGameMode`) when missing so fresh layer contexts never
/// fall back to `AuroraDefault` on frame 0.
pub(super) fn is_steam_skin(ctx: &egui::Context) -> bool {
    crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx)
}

/// Single-1.42x SteamOS launcher overlay geometry shared by the Left Main Menu
/// and Power/Confirmation modal overlays (`ui_text_scale_pct == 100`, non-high-contrast).
/// Returns `(overlay_screen, page_scale, picture_scale)`:
/// - Standard launcher at 1920x1080 (`ppp=1.0`): locks both `page_scale` and
///   `picture_scale` to `1.42x` (eliminating `1.77x`/`1.90x` double-inflation so
///   Power modal width is `280 * 1.42 = 397.6px`, row height `48 * 1.42 = 68.16px`,
///   padding `14 * 1.42 = 19.88px`, font `16 * 1.42 = 22.72px`, caption `18 * 1.42 = 25.56px`,
///   separator `2 * 1.42 = 2.84px`, corner radius `0px`) and aligns the bottom edge
///   above the unified `41.5 * 1.42 ≈ 59px` launcher footer (`y = 1021px`).
/// - In-game drawer, high-contrast, or custom accessibility text scale: preserves
///   caller `(screen, s, picture_scale)` unchanged.
fn steam_launcher_overlay_layout(
    full_screen: Rect,
    screen: Rect,
    s: f32,
    picture_scale: f32,
    pixels_per_point: f32,
    standard_launcher: bool,
) -> (Rect, f32, f32) {
    if !standard_launcher {
        return (screen, s, picture_scale);
    }
    let overlay_scale = steam_ui::main_menu::launcher_reference_scale(
        full_screen,
        picture_scale,
        pixels_per_point,
    );
    let overlay_screen = if full_screen.is_positive()
        && screen.min == full_screen.min
        && (screen.width() - full_screen.width()).abs() < 1.0
        && full_screen.bottom() > screen.bottom()
    {
        let footer_h =
            steam_ui::chrome::standard_launcher_footer_height(full_screen, overlay_scale);
        let desired_bottom = (full_screen.bottom() - footer_h).max(screen.top());
        Rect::from_min_max(screen.min, pos2(screen.right(), desired_bottom))
    } else {
        screen
    };
    (overlay_screen, overlay_scale, overlay_scale)
}

#[cfg(test)]
fn steam_modal_button_height(s: f32) -> f32 {
    paint::row_height(46.0, s)
}

#[cfg(test)]
fn steam_modal_card_rect(screen: Rect, s: f32, content_height: f32) -> Rect {
    let margin = 24.0 * s;
    let max_w = (screen.width() - margin * 2.0).max(240.0);
    let card_w = (460.0 * s).min(max_w);
    let max_h = (screen.height() - margin * 2.0).max(160.0);
    let min_h = (220.0 * s).min(max_h);
    let card_h = content_height.clamp(min_h, max_h);
    Rect::from_center_size(screen.center(), vec2(card_w, card_h))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Main,
    RunningGame(AppId),
    RunningShortcut(steam_ui::main_menu::ShortcutRunningIdentity),
    RunningNotes(AppId),
    RunningRecording(AppId),
    Power,
    /// Lock/sleep/restart/shut down live on their own page so the existing
    /// Power page keeps its rows and Back visible. No host action lives in
    /// the in-game drawing, which has no launcher session.
    SystemPower,
    ConfirmLeave { from_power: bool },
    ConfirmQuit,
    ConfirmClient { restart: bool },
    ConfirmDesktop,
    ConfirmStop(AppId),
    ConfirmSignOut,
    ConfirmSystem(PowerAction),
}

impl View {
    fn parent(self) -> Option<Self> {
        match self {
            Self::Main => None,
            Self::RunningNotes(id) | Self::RunningRecording(id) => Some(Self::RunningGame(id)),
            Self::RunningGame(_) | Self::RunningShortcut(_) | Self::Power | Self::ConfirmStop(_) | Self::ConfirmLeave { from_power: false } => Some(Self::Main),
            Self::ConfirmLeave { from_power: true } => Some(Self::Power),
            Self::ConfirmClient { .. } | Self::ConfirmQuit | Self::ConfirmDesktop | Self::ConfirmSignOut | Self::SystemPower => Some(Self::Power),
            Self::ConfirmSystem(_) => Some(Self::SystemPower),
        }
    }

    fn is_in_power_tree(self) -> bool {
        self == Self::Power || self.parent().is_some_and(Self::is_in_power_tree)
    }

    fn confirm_id(self) -> Option<Id> {
        Some(match self {
            Self::ConfirmLeave { from_power } => Id::unique(("bp-leave", from_power)),
            Self::ConfirmQuit => menu_id("confirm-quit"),
            Self::ConfirmClient { restart } => Id::unique(("bp-confirm-client", restart)),
            Self::ConfirmDesktop => menu_id("confirm-desktop"),
            Self::ConfirmSignOut => menu_id("confirm-signout"),
            Self::ConfirmStop(id) => Id::unique(("bp-stop", id)),
            Self::ConfirmSystem(action) => Id::unique(("bp-system", action)),
            _ => return None,
        })
    }

    fn default_item(self) -> Id {
        if let Self::RunningShortcut(identity) = self {
            return steam_ui::main_menu::main_menu_item_id("resume-shortcut").with(identity);
        }
        menu_id(match self {
            Self::Main => "home",
            Self::RunningGame(_) => "resume-game",
            Self::Power => "power-cancel",
            Self::SystemPower => "back",
            _ => "cancel",
        })
    }
}

/// Bind the visible question to the account and game that were shown.
/// A changed download warning must also be seen before it can be accepted.
/// A system action is additionally bound to the current availability, so a
/// capability/authorization change revokes an old prompt.
#[derive(Clone, PartialEq, Eq)]
struct Review {
    account: SteamId,
    playing: Option<AppId>,
    playing_revision: u64,
    download_consent: Option<DownloadConsent>,
    download_continuity: Option<client::download::ExitDownloadContinuity>,
    power: Option<PowerReview>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PowerReview {
    action: PowerAction,
    availability: Option<Availability>,
}

/// The menu is only a consumer of ROOT's revocable ticket. Never construct a
/// PowerReviewScope from the visible dialog or silently refresh a stale ticket.
#[derive(Default)]
struct OpenScopedReview(Option<ScopedPowerReview>);
impl OpenScopedReview {
    fn revoke(&mut self) { if let Some(ticket)=self.0.take(){ticket.revoke();} }
}
impl Drop for OpenScopedReview { fn drop(&mut self){self.revoke();} }

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct MenuReviewIdentity {
    account:SteamId, login:u64, instance:Option<(AppId,u64)>, playing:Option<AppId>, revision:u64,
    download_revision:u64, visit:u64, online:bool, logged_in:bool, launching:bool,
}
impl MenuReviewIdentity {
    fn current(bp:&BigPicture,f:&Frame)->Self {
        // Same actor truth used by W16-12's current_power_review_scope.
        let st=&f.app.state;
        let instance=st.playing.filter(|id|*id!=0&&st.playing_revision!=0).map(|id|(id,st.playing_revision));
        Self{account:st.steam_id,login:st.launch_epoch,instance,playing:st.playing,revision:st.playing_revision,
            download_revision:st.download_consent_revision(),visit:bp.page_focus_epoch,
            online:st.online(),logged_in:st.phase==client::state::Phase::LoggedIn,launching:st.launching.is_some()}
    }
}

type SettingsPowerSource=(u64,u64,Option<Id>,u64,u64);
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct SettingsPowerOrigin { visit:u64, owner:SteamId, focus:Option<Id>, opened_bits:u64, login_epoch:u64 }
impl SettingsPowerOrigin {
    fn admit(source:SettingsPowerSource,visit:u64,owner:SteamId,login_epoch:u64,frame:u64,opened:f64,
        settings:bool)->Option<Self>{
        let (src_visit,src_frame,focus,src_owner,opened_bits)=source;
        (settings&&src_visit==visit&&src_owner==owner&&frame>=src_frame&&frame-src_frame<=1
            && opened.is_finite()&&opened.to_bits()==opened_bits)
            .then_some(Self{visit,owner,focus,opened_bits,login_epoch})
    }
    fn current(&self,visit:u64,owner:SteamId,login_epoch:u64,opened:f64,settings:bool)->bool{
        settings&&self.visit==visit&&self.owner==owner&&self.login_epoch==login_epoch&&self.opened_bits==opened.to_bits()
    }
}

fn power_review_reason(reason:PowerReviewRejection)->&'static str{
    match reason{
        PowerReviewRejection::StaleReview|PowerReviewRejection::Revoked=>t!("Power review expired. Review the action again."),
        PowerReviewRejection::AlreadySubmitted=>t!("Request already submitted. Do not repeat it."),
        PowerReviewRejection::Unavailable=>t!("Power action unavailable."),
        PowerReviewRejection::Blocked(cause)=>blocked_reason(cause),
    }
}

// Display only: the consent decision uses transfer identity, not this label.
fn quit_download(state: &client::State) -> Option<AppId> {
    let display = active_downloads(state).map(|d| d.app_id).min().or_else(|| state.download_queue.first().copied());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let display = display.or_else(|| state.held.worker().map(|(app, _)| app));
    display
}

fn active_download_count(state: &client::State) -> usize {
    // Paused rows, queued entries, and the worker may describe the same job.
    let mut jobs: std::collections::BTreeSet<_> = active_downloads(state).map(|d| d.app_id).collect();
    jobs.extend(state.download_queue.iter().copied());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    jobs.extend(state.held.worker().map(|(app, _)| app));
    jobs.len()
}

fn affected_downloads_note(view: View, state: &client::State) -> Option<String> {
    if !binds_downloads(view) { return None; }
    let count = active_download_count(state);
    (count != 0).then(|| format!("{}: {count}", t!("Downloads")))
}

fn binds_downloads(view: View) -> bool {
    match view {
        View::ConfirmLeave { .. } | View::ConfirmClient { .. } | View::ConfirmQuit | View::ConfirmDesktop | View::ConfirmSignOut => true,
        // Lock does not interrupt downloads.
        View::ConfirmSystem(action) => action != PowerAction::Lock,
        _ => false,
    }
}

fn review_snapshot(view: View, state: &client::State, power: &PowerStatus) -> (Review, Option<AppId>) {
    let bound = binds_downloads(view);
    let download = if bound { quit_download(state) } else { None };
    let power_review = match view {
        View::ConfirmSystem(action) => {
            Some(PowerReview { action, availability: power.confirm_availability(action) })
        }
        _ => None,
    };
    let review = Review {
        account: state.steam_id,
        playing: state.playing,
        playing_revision: state.playing_revision,
        download_consent: bound.then(|| DownloadConsent::capture(state)),
        download_continuity: (bound && download.is_some()).then(|| crate::app::exit_download_continuity(state)),
        power: power_review,
    };
    (review, download)
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct WindowMenuScope { stop:StopScope, actor_epoch:u64 }
#[cfg(all(target_os="linux",target_arch="aarch64"))]
impl WindowMenuScope{
    fn current(bp:&BigPicture,f:&Frame,app:AppId)->Option<Self>{
        if !running_window_session_open(f.app.state.playing, app, f.app.state.game_exit_status(app)) {
            return None;
        }
        let stop=StopScope::current(bp,f,app)?;
        let epoch=f.app.state.launch_epoch;
        (epoch!=0).then_some(Self{stop,actor_epoch:epoch})
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn running_window_session_open(playing: Option<AppId>, app: AppId, status: client::GameExitStatus) -> bool {
    app != 0 && playing == Some(app) && status != client::GameExitStatus::Closing
}

fn running_menu_input_focused(ctx: &egui::Context) -> bool {
    super::handoff::focused(ctx)
        && !ctx.input(|i| i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
struct RunningWindowMenu {
    revision: Option<u64>,
    scope:Option<WindowMenuScope>,
    last_probe:Option<std::time::Instant>,
    plan_time:Option<std::time::Instant>,
    plan_generation:u64,
    probe: Option<(std::time::Instant, std::sync::mpsc::Receiver<Option<crate::odin_sway::text_target::GameWindowSwitch>>)>,
    plan: Option<crate::odin_sway::text_target::GameWindowSwitch>,
    switching: Option<(std::sync::Arc<std::sync::atomic::AtomicBool>, std::sync::mpsc::Receiver<bool>, std::time::Instant)>,
    recover_scope: Option<WindowMenuScope>,
    restore_focus: bool,
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod running_window_menu_contract {
    use super::*;
    use std::{sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc}, time::{Duration, Instant}};

    #[test]
    fn w12_window_switch_timeout_cancels_and_requires_fresh_proof() {
        let cancel = Arc::new(AtomicBool::new(false));
        let (_sender, rx) = mpsc::channel();
        let mut window = RunningWindowMenu::default();
        let scope=WindowMenuScope{stop:StopScope{owner:1,login:2,instance:3,app:42,playing_revision:9,visit:4,page:0},actor_epoch:7};
        window.bind_scope(scope);
        window.switching = Some((cancel.clone(), rx, Instant::now() - Duration::from_secs(2)));
        assert_eq!(window.poll(scope, &egui::Context::default()),Some(false));
        assert!(cancel.load(Ordering::Acquire));
        assert!(window.switching.is_none());
        assert_eq!(window.scope, Some(scope));
        assert_eq!(window.revision, Some(9));
        assert_eq!(window.recover_scope, Some(scope));
        assert!(window.plan.is_none() && window.plan_time.is_none() && window.probe.is_none());
        assert!(!window.fresh_plan(Instant::now()));
        assert!(!window.restore_focus);
    }

    #[test]
    fn m29v_window_menu_cancels_switch_and_probe_on_focus_loss_and_closing() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let scope = WindowMenuScope {
            stop: StopScope { owner: 1, login: 2, instance: 3, app: 42, playing_revision: 9, visit: 4, page: 0 },
            actor_epoch: 7,
        };
        for (raw_focused, minimized, raw_lost, status) in [
            (false, false, false, client::GameExitStatus::Available),
            (true, true, false, client::GameExitStatus::Available),
            (true, false, true, client::GameExitStatus::Available),
            (true, false, false, client::GameExitStatus::Closing),
        ] {
            let mut input = egui::RawInput { focused: raw_focused, ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().minimized = Some(minimized);
            if raw_lost {
                // Even if another source now says focused, a loss in this batch retires proof.
                input.events.push(egui::Event::WindowFocused(false));
            }
            let mut out = ctx.run_ui(input, |_ui| {
                let mut windows = RunningWindowMenu::default();
                windows.bind_scope(scope);
                let cancelled = Arc::new(AtomicBool::new(false));
                let (reply, rx) = mpsc::channel();
                let (probe_reply, probe) = mpsc::channel();
                windows.switching = Some((cancelled.clone(), rx, Instant::now()));
                windows.probe = Some((Instant::now(), probe));
                windows.recover_scope = Some(scope);
                windows.restore_focus = true;
                let keys = ["w16-window-plan", "w16-window-seen", "w16-window-pick"];
                ctx.data_mut(|d| {
                    for key in keys { d.insert_temp(Id::unique(key), (1_u64, 2_u64)); }
                });
                let admitted = (running_menu_input_focused(&ctx)
                    && running_window_session_open(Some(42), 42, status)).then_some(scope);
                assert!(windows.retire_unavailable(&ctx, admitted).is_none());
                assert!(cancelled.load(Ordering::Acquire));
                assert!(windows.scope.is_none() && windows.switching.is_none() && windows.probe.is_none());
                assert!(windows.recover_scope.is_none() && !windows.restore_focus);
                assert!(!windows.fresh_plan(Instant::now()));
                assert!(reply.send(true).is_err() && probe_reply.send(None).is_err());
                for key in keys {
                    assert!(ctx.data(|d| d.get_temp::<(u64, u64)>(Id::unique(key))).is_none());
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w16_window_scope_change_retires_switch_and_recovery_without_hardware() {
        let old=WindowMenuScope{stop:StopScope{owner:1,login:2,instance:3,app:42,playing_revision:9,visit:4,page:0},actor_epoch:7};
        let nexts=[
            WindowMenuScope{stop:StopScope{owner:8,..old.stop},..old},
            WindowMenuScope{stop:StopScope{login:8,..old.stop},..old},
            WindowMenuScope{stop:StopScope{instance:8,..old.stop},..old},
            WindowMenuScope{stop:StopScope{app:43,..old.stop},..old},
            WindowMenuScope{stop:StopScope{playing_revision:10,..old.stop},..old},
            WindowMenuScope{stop:StopScope{visit:8,..old.stop},..old},
            WindowMenuScope{stop:StopScope{page:8,..old.stop},..old},
            WindowMenuScope{actor_epoch:8,..old},
        ];
        for next in nexts {
            let mut window=RunningWindowMenu::default();
            window.bind_scope(old);
            let cancel=Arc::new(AtomicBool::new(false));
            let (_sender,rx)=mpsc::channel();
            window.switching=Some((cancel.clone(),rx,Instant::now()));
            window.recover_scope=Some(old);
            window.restore_focus=true;
            window.bind_scope(next);
            assert!(cancel.load(Ordering::Acquire));
            assert_eq!(window.scope,Some(next));
            assert!(window.switching.is_none()&&window.recover_scope.is_none()&&!window.restore_focus);
            assert!(!window.fresh_plan(Instant::now()));
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Drop for RunningWindowMenu {
    fn drop(&mut self) {
        if let Some((cancelled, _, _)) = &self.switching {
            cancelled.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl RunningWindowMenu {
    fn retire_unavailable(&mut self, ctx: &egui::Context, scope: Option<WindowMenuScope>) -> Option<WindowMenuScope> {
        if scope.is_none() {
            // Dropping the old worker receiver sets its cancellation flag.
            // Its reply and the previous paint can no longer restore focus.
            *self = Self::default();
            ctx.data_mut(|d| {
                for key in ["w16-window-plan", "w16-window-pick", "w16-window-seen"] {
                    d.remove::<(u64, u64)>(Id::unique(key));
                }
            });
        }
        scope
    }

    fn update_plan(&mut self,plan:Option<crate::odin_sway::text_target::GameWindowSwitch>,now:std::time::Instant){
        if self.plan!=plan{
            static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
            self.plan_generation=NEXT.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
        }
        self.plan=plan;self.plan_time=plan.map(|_|now);
    }
    fn probe_due(&self,now:std::time::Instant)->bool{
        self.probe.is_none()&&self.switching.is_none()&&self.last_probe.is_none_or(|t|
            now.saturating_duration_since(t)>=std::time::Duration::from_millis(1800))
    }
    fn fresh_plan(&self,now:std::time::Instant)->bool{
        self.plan.is_some()&&self.plan_time.is_some_and(|t|
            now.checked_duration_since(t).is_some_and(|age|age<std::time::Duration::from_millis(2500)))
    }
    fn bind_scope(&mut self, scope:WindowMenuScope) {
        if self.scope!=Some(scope){
            // Dropping the old route cancels its in-flight switch, including
            // same-AppID login / instance / page / visit / actor epoch changes.
            *self=Self::default();
            self.scope=Some(scope);self.revision=Some(scope.stop.playing_revision);
        }
    }
    fn poll(&mut self, scope:WindowMenuScope, ctx:&egui::Context)->Option<bool>{
        use std::{sync::mpsc::{self,TryRecvError},time::{Duration,Instant}};
        let now=Instant::now();
        self.bind_scope(scope);
        if self.plan.is_some()&&!self.fresh_plan(now){self.update_plan(None,now);}
        if let Some((started,probe))=&self.probe{
            // Bound the age by the worker acquisition, not UI delivery.
            let began=*started;
            match probe.try_recv(){
                Ok(plan) if now.checked_duration_since(began).is_some_and(|age|age<Duration::from_millis(1000))=>{
                    self.probe=None;self.update_plan(plan,began);
                    self.restore_focus=self.recover_scope.take()==Some(scope)&&self.plan.is_some();
                },
                Ok(_) | Err(TryRecvError::Disconnected)=>{
                    self.probe=None;self.update_plan(None,now);
                    self.recover_scope=None;self.restore_focus=false;
                },
                Err(TryRecvError::Empty) if started.elapsed()>=Duration::from_millis(1000)=>{
                    self.probe=None;self.update_plan(None,now);
                    self.recover_scope=None;self.restore_focus=false;
                },
                Err(TryRecvError::Empty)=>{}
            }
        }
        if self.probe_due(now){
            self.last_probe=Some(now);
            let (tx,rx)=mpsc::channel();let repaint=ctx.clone();
            let thread=std::thread::Builder::new().name("running-window-probe".into()).spawn(move||{
                let plan=crate::odin_sway::text_target::probe_game_window_switch(scope.stop.app);
                if tx.send(plan).is_ok(){repaint.request_repaint();}
            });
            if thread.is_ok(){self.probe=Some((now,rx));}
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        let (cancelled, reply, started) = self.switching.as_ref()?;
        let result = match reply.try_recv() {
            Ok(success) => success,
            Err(TryRecvError::Disconnected) => false,
            Err(TryRecvError::Empty) if started.elapsed() >= Duration::from_millis(1500) => {
                cancelled.store(true, std::sync::atomic::Ordering::Release);
                false
            }
            Err(TryRecvError::Empty) => return None,
        };
        self.switching = None;
        if !result {
            // Refresh read-only proof after failure; never retry the write.
            // Recover focus only under the exact original owner/visit/epoch.
            self.update_plan(None,now);
            self.probe=None;
            self.last_probe=None;
            self.restore_focus=false;
            self.recover_scope=Some(scope);
            ctx.request_repaint();
        }
        Some(result)
    }

    fn request_switch(&mut self,scope:WindowMenuScope,ctx:&egui::Context){
        use std::sync::{Arc,atomic::AtomicBool,mpsc};
        let revision=scope.stop.playing_revision;
        let frame=ctx.cumulative_frame_nr();
        let picked=ctx.data_mut(|d|{
            let key=Id::unique("w16-window-pick");
            let p=d.get_temp::<(u64,u64)>(key);d.remove::<(u64,u64)>(key);p
        });
        if self.scope!=Some(scope)||self.revision!=Some(revision)||self.switching.is_some()
            ||!self.fresh_plan(std::time::Instant::now())||picked!=Some((frame,self.plan_generation)){return;}
        let Some(plan)=self.plan else{return;};
        self.update_plan(None,std::time::Instant::now());
        // Retire pre-dispatch proof, generation, and any pending focus restoration.
        self.probe=None;
        self.last_probe=None;
        self.restore_focus=false;
        self.recover_scope=None;
        let cancelled = Arc::new(AtomicBool::new(false));
        let guard = cancelled.clone();
        let repaint = ctx.clone();
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("running-window-switch".into()).spawn(move || {
            let success = crate::odin_sway::text_target::switch_game_window(plan, &guard);
            if tx.send(success).is_ok() {
                repaint.request_repaint();
            }
        });
        if thread.is_ok() {
            self.switching = Some((cancelled, rx, std::time::Instant::now()));
            ctx.request_repaint_after(std::time::Duration::from_millis(1500));
        } else {
            self.update_plan(None,std::time::Instant::now());
            self.probe=None;
            self.last_probe=None;
            self.restore_focus=false;
            self.recover_scope=Some(scope);
            ctx.request_repaint();
        }
    }
}

// Steam Power lists host actions directly; AuroraDefault uses a System power
// entry. Keep the Steam status page's opener separate from the current row:
// the status page can temporarily offer only Back while a request is pending.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SteamPowerOrigin {
    #[default]
    None,
    InlineConfirmation,
    Status(PowerAction),
}


type DesktopTarget = (std::path::PathBuf, std::path::PathBuf);

struct DesktopSwitchReview {
    target: DesktopTarget,
    download_consent: DownloadConsent,
    game_revision: u64,
    modal: ConfirmModal,
}

impl DesktopSwitchReview {
    fn new(target: DesktopTarget, state: &client::State) -> Self {
        Self { target, download_consent: DownloadConsent::capture(state), game_revision: state.playing_revision,
            modal: ConfirmModal::open(DestructiveAction::SwitchDesktop) }
    }

    fn permits(&mut self, target: Option<&DesktopTarget>, state: &client::State) -> bool {
        target == Some(&self.target) && state.playing.is_none() && self.game_revision == state.playing_revision
            && self.download_consent.recheck_modal(state, &mut self.modal)
    }

    fn context(state: &client::State) -> ConfirmContext {
        ConfirmContext { account: state.steam_id, active_download: quit_download(state),
            playing: state.playing, power_availability: None }
    }

    fn confirm(mut self, target: Option<&DesktopTarget>, state: &client::State) -> Option<DesktopTarget> {
        if !self.permits(target, state) { return None; }
        // The skin supplies this intent only for a reviewed, deliberate
        // activation of the confirm button, never on opening/Cancel.
        self.modal.set_focus(ConfirmFocus::Confirm);
        (self.modal.try_confirm(Self::context(state)) == Some(DestructiveAction::SwitchDesktop))
            .then_some(self.target)
    }
}

/// A local drawer editor, not an injected game overlay. Never save on blur,
/// session change or close. Reload and compare before any explicit user write.
struct RunningNotesEditor {
    owner: SteamId,
    app_id: AppId,
    generation: u64,
    launch_epoch: u64,
    doc: Option<local::notes::GameNotes>,
    note_id: Option<u64>,
    title: String,
    body: String,
    message: Option<&'static str>,
    button: usize,
    discard_review: bool,
}

impl RunningNotesEditor {
    fn new(scope: RunningCardScope) -> Self {
        let RunningCardScope { owner, login: launch_epoch, app: app_id, revision: generation } = scope;
        let doc = local::notes::NotesStore::default_store().and_then(|s| s.load(owner, app_id)).ok();
        let mut result = Self { owner, app_id, generation, launch_epoch, doc, note_id: None,
            title: String::new(), body: String::new(), message: None, button: 0, discard_review: false };
        let first = result.doc.as_ref().and_then(|d| d.sorted_notes().first().map(|n| n.id));
        result.select(first);
        result
    }

    fn matches(&self, state: &client::State) -> bool {
        RunningCardScope::interactive(state, self.app_id) == Some(RunningCardScope {
            owner: self.owner, login: self.launch_epoch, app: self.app_id, revision: self.generation,
        })
    }

    fn select(&mut self, note_id: Option<u64>) {
        let entry = note_id.and_then(|id| self.doc.as_ref()?.get(id));
        self.note_id = entry.map(|n| n.id);
        self.title = entry.map_or_else(String::new, |n| n.title.clone());
        self.body = entry.map_or_else(String::new, |n| n.body.clone());
    }

    fn dirty(&self) -> bool {
        match self.note_id.and_then(|id| self.doc.as_ref()?.get(id)) {
            Some(n) => self.title != n.title || self.body != n.body,
            None => !self.title.is_empty() || !self.body.is_empty(),
        }
    }

    fn save(&mut self, state: &client::State) -> bool {
        if !self.matches(state) || !self.dirty() { return false; }
        let Some(original) = &self.doc else { return false };
        if (original.steam_id, original.app_id) != (self.owner, self.app_id) {
            return false;
        }
        let Ok(store) = local::notes::NotesStore::default_store() else { return false };
        // Commit against the reviewed document, not a separate fresh load
        // that could accept changes the user has never seen.
        let mut staged = original.clone();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let written = match self.note_id {
            Some(id) => {
                let Some(entry) = staged.notes.iter_mut().find(|n| n.id == id) else { return false };
                entry.title = self.title.clone();
                entry.body = self.body.clone();
                entry.updated_at = now;
                entry.clone()
            }
            None => {
                if staged.len() >= local::notes::MAX_NOTES_PER_GAME {
                    return false;
                }
                let id = staged.next_id;
                if id == 0 || staged.get(id).is_some() {
                    return false;
                }
                let entry = local::notes::NoteEntry {
                    id,
                    title: self.title.clone(),
                    body: self.body.clone(),
                    pinned: false,
                    created_at: now,
                    updated_at: now,
                };
                staged.next_id = id.saturating_add(1);
                staged.notes.push(entry.clone());
                staged.normalize_order();
                entry
            }
        };
        if store.save(&staged).is_err() {
            return false;
        }
        // Only an exact readback of the intended entry acknowledges the save.
        // A missing/mismatched readback retires the editable source rather than
        // rebasing an old draft onto a newer unseen entry or creating again.
        let readback = store.load(self.owner, self.app_id).ok();
        if readback.as_ref().and_then(|d| d.get(written.id)) != Some(&written) {
            self.doc = None;
            return false;
        }
        self.doc = readback;
        self.select(Some(written.id));
        true
    }

    fn draw(&mut self, ui: &Ui, screen: Rect, s: f32, state: &client::State,
        dir: Option<Dir>, press: bool, active: bool) -> bool {
        if !self.matches(state) { return true; }
        let count = if self.discard_review { 2 } else { 7 };
        match dir {
            Some(Dir::Up | Dir::Left) => self.button = (self.button + count - 1) % count,
            Some(Dir::Down | Dir::Right) => self.button = (self.button + 1) % count,
            None => {}
        }
        let mut close = false;
        let width = (460.0 * s).min(screen.width() * 0.85);
        egui::Window::new(t!("Notes")).id(Id::unique(("running-local-notes", self.owner, self.app_id, self.generation)))
            .anchor(Align2::CENTER_CENTER, egui::Vec2::ZERO).collapsible(false).resizable(false)
            .max_width(width).enabled(active).show(ui.ctx(), |ui| {
            if self.discard_review {
                ui.label(t!("Discard unsaved changes?"));
                for (i, label) in [t!("Cancel"), t!("Discard")].into_iter().enumerate() {
                    if ui.selectable_label(self.button == i, label).clicked() || (press && self.button == i) {
                        if i == 1 { close = true; }
                        self.discard_review = false; self.button = 0;
                    }
                }
                return;
            }
            let Some(doc) = &self.doc else {
                ui.label(t!("Unavailable"));
                close = ui.button(t!("Back")).clicked() || press;
                return;
            };
            let ids: Vec<_> = doc.sorted_notes().iter().map(|n| n.id).collect();
            let selected = self.note_id.and_then(|id| ids.iter().position(|x| *x == id));
            if let Some(i) = selected { ui.label(format!("{} / {}", i + 1, ids.len())); }
            let title = ui.add_sized([width * 0.9, 28.0 * s],
                egui::TextEdit::singleline(&mut self.title).hint_text(t!("Title")).char_limit(local::notes::MAX_TITLE_BYTES));
            let body = ui.add_sized([width * 0.9, (150.0 * s).min(screen.height() * 0.28)],
                egui::TextEdit::multiline(&mut self.body).hint_text(t!("No notes for this game yet")).char_limit(local::notes::MAX_BODY_BYTES));
            let dirty = self.dirty();
            ui.horizontal_wrapped(|ui| {
                for (i, (label, enabled)) in [(t!("Previous"), !dirty && !ids.is_empty()),
                    (t!("Next"), !dirty && !ids.is_empty()), (t!("New"), !dirty),
                    (t!("Title"), true), (t!("Edit"), true), (t!("Save"), dirty),
                    (t!("Back"), true)].into_iter().enumerate() {
                    let click = ui.add_enabled_ui(enabled, |ui| ui.selectable_label(self.button == i, label).clicked()).inner;
                    if !enabled || !(click || (press && self.button == i)) { continue; }
                    match i {
                        0 | 1 => {
                            let index = selected.map_or(0, |cur| if i == 0 { (cur + ids.len() - 1) % ids.len() } else { (cur + 1) % ids.len() });
                            self.select(Some(ids[index])); self.message = None;
                        }
                        2 => { self.select(None); self.message = None; }
                        3 => title.request_focus(),
                        4 => body.request_focus(),
                        5 => { let saved = self.save(state); self.message = Some(if saved { t!("Saved") } else { t!("Unable to save changes") }); }
                        _ if dirty => { self.discard_review = true; self.button = 0; }
                        _ => close = true,
                    }
                }
            });
            if let Some(message) = self.message { ui.label(message); }
        });
        close
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureChoice { Manual, Background, Stop, Replay }

impl CaptureChoice {
    fn label(self, replay_ms: Option<u64>) -> String {
        match self {
            Self::Manual => t!("Start recording").to_owned(),
            Self::Background => t!("Start background recording").to_owned(),
            Self::Stop => t!("Stop recording").to_owned(),
            Self::Replay => match replay_ms {
                Some(ms) => t!("Save last {seconds}s", seconds = format!("{}.{:03}", ms / 1000, ms % 1000)).to_owned(),
                None => t!("Save recording").to_owned(),
            },
        }
    }
}

#[derive(Default)]
struct RunningRecorder {
    identity: Option<RunningCardScope>,
    review: Option<(super::system::recording::RecordingScope, CaptureChoice, u64, f64)>,
    pending: Option<(super::system::recording::RecordingScope, u64)>,
    notice: Option<(super::system::recording::RecordingScope, String, std::time::Instant)>,
    button: usize,
}

impl RunningRecorder {
    fn prepare_frame(&mut self, current: Option<RunningCardScope>, active: bool) -> Option<RunningCardScope> {
        if current.is_none() || current != self.identity {
            *self = Self::default();
            return None;
        }
        if !active {
            // A hidden frame cannot observe the terminal receipt or carry a
            // previous visit's pending UI status back into the drawer.
            self.review = None;
            self.pending = None;
            self.notice = None;
            self.button = 0;
        }
        current
    }

    fn draw(&mut self, ui: &Ui, app: &super::SteamApp, id: AppId, dir: Option<Dir>, press: bool,
        active: bool, now: f64) -> bool {
        use super::system::recording::{self, RecordingManager, RecordingMode, RecordingState};
        if app.demo || app.exiting {
            *self = Self::default();
            return true;
        }
        let active = active && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard();
        let Some(card) = self.prepare_frame(RunningCardScope::interactive(&app.state, id), active) else {
            return true;
        };
        let identity = (card.owner, card.app, card.revision);
        let frame = ui.ctx().cumulative_frame_nr();
        let mut close = false;
        egui::Window::new(t!("Game Recording")).id(Id::unique(("running-native-recording", identity)))
            .anchor(Align2::CENTER_CENTER, egui::Vec2::ZERO).collapsible(false).resizable(false)
            .enabled(active).show(ui.ctx(), |ui| {
            let Ok(mut manager) = RecordingManager::global().try_lock() else {
                self.review = None;
                ui.label(t!("Unavailable")); close = ui.button(t!("Back")).clicked() || press;
                return;
            };
            let scope = manager.running_scope().filter(|s| super::recording_scope_identity(s) == identity);
            if !active || self.review.as_ref().is_some_and(|(shown, _, _, deadline)| {
                scope.as_ref() != Some(shown) || !now.is_finite() || now >= *deadline
            }) { self.review = None; self.button = 0; }
            if self.pending.as_ref().is_some_and(|(s, _)| Some(s) != scope.as_ref()) { self.pending = None; }
            let clock = std::time::Instant::now();
            if self.notice.as_ref().is_some_and(|(s, _, end)| Some(s) != scope.as_ref() || clock >= *end) {
                self.notice = None;
            }
            let Some(scope) = scope else {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                ui.label(crate::odin_sway::recording_scope::unavailable_reason());
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                ui.label(t!("Unavailable"));
                close = ui.button(t!("Back")).clicked() || press;
                return;
            };
            if active
                && let Some((key, job)) = self.pending.as_ref()
                && let Some(receipt) = manager.save_receipt(key, *job)
            {
                let verified = app.verified_hud_replay_ms(key, *job)
                    .filter(|ms| receipt.duration_ms == Some(*ms));
                let msg = match super::recording_terminal_outcome(&receipt.result, verified) {
                    Ok(ms) => format!("{}: {} ms", t!("Clip saved"), ms),
                    Err(reason) => reason.message().to_owned(),
                };
                self.notice = Some((scope.clone(), msg, clock + std::time::Duration::from_secs(5)));
                self.pending = None;
            }
            let hud = (app.recording_ui.matches_session(identity.0, card.login, Some(identity))
                && app.recording_ui.target(Some(identity)) == Some(&scope))
                .then(|| manager.scope_capability_readback(&scope)).flatten()
                .and_then(|read| crate::overlay::RecordingHud::from_readback(read, recording::now_unix_secs()));
            let replay_ms = match hud {
                Some(crate::overlay::RecordingHud::Replay { retained_ms }) if retained_ms > 0 => Some(retained_ms),
                _ => None,
            };
            let state = manager.state_for_scope(&scope);
            let recording = manager.active_scope().as_ref() == Some(&scope) && matches!(state, RecordingState::Recording { .. });
            let saving = self.pending.is_some() || matches!(state, RecordingState::Saving);
            let idle = !saving && matches!(state, RecordingState::Idle);
            let mode = manager.config().mode;
            let ready = manager.recording_backend_ready().is_ok();
            let allowed = |op: CaptureChoice| match op {
                CaptureChoice::Manual => idle && ready && mode == RecordingMode::Manual,
                CaptureChoice::Background => idle && ready && mode == RecordingMode::Background,
                CaptureChoice::Stop => recording && !saving,
                CaptureChoice::Replay => recording && !saving && mode == RecordingMode::Background && replay_ms.is_some(),
            };
            if self.review.as_ref().is_some_and(|(_, op, _, _)| !allowed(*op)) { self.review = None; self.button = 0; }
            if saving { ui.label(t!("Saving")); }
            else if let Some(status) = hud { ui.label(status.label()); }
            if let Some((_, msg, _)) = &self.notice { ui.label(msg.as_str()); }
            if let Some((shown, op, opened, deadline)) = self.review.clone() {
                ui.label(op.label(replay_ms));
                if dir.is_some() { self.button = 1 - self.button.min(1); }
                let cancel = ui.selectable_label(self.button == 0, t!("Cancel")).clicked() || (press && self.button == 0);
                let confirm = ui.selectable_label(self.button == 1, t!("Confirm")).clicked() || (press && self.button == 1);
                if cancel { self.review = None; self.button = 0; }
                else if confirm && active && frame > opened && now < deadline && allowed(op)
                    && manager.running_scope().as_ref() == Some(&shown)
                {
                    // Consume before the one call. No global FIFO consumption, no inferred output,
                    // no retry and no success claim before an exact job receipt.
                    self.review = None; self.button = 0;
                    let response = match op {
                        CaptureChoice::Manual => manager.start_manual_scoped(&shown, recording::now_unix_secs()).map(|_| None),
                        CaptureChoice::Background => manager.start_background_capture_scoped(&shown).map(|_| None),
                        CaptureChoice::Stop => manager.stop_and_save_scoped(&shown),
                        CaptureChoice::Replay => manager.save_recent_clip_scoped(&shown, 30).map(Some),
                    };
                    match response {
                        Ok(admission) => {
                            self.pending = admission.map(|a| (a.scope, a.job_id));
                            self.notice = Some((scope, t!("Requested").to_owned(), clock + std::time::Duration::from_secs(5)));
                        }
                        Err(reason) => self.notice = Some((scope, reason.to_owned(), clock + std::time::Duration::from_secs(5))),
                    }
                }
            } else {
                let ops = [if mode == RecordingMode::Background { CaptureChoice::Background } else { CaptureChoice::Manual },
                    CaptureChoice::Stop, CaptureChoice::Replay];
                let n = ops.len() + 1;
                if let Some(d) = dir { self.button = if matches!(d, Dir::Left | Dir::Up) { (self.button + n - 1) % n } else { (self.button + 1) % n }; }
                for (i, op) in ops.into_iter().enumerate() {
                    let click = ui.add_enabled_ui(allowed(op), |ui| ui.selectable_label(self.button == i, op.label(replay_ms)).clicked()).inner;
                    if active && allowed(op) && (click || (press && self.button == i)) {
                        self.review = Some((scope.clone(), op, frame, now + 15.0));
                        self.button = 0; break;
                    }
                }
                close = ui.selectable_label(self.button == n-1, t!("Back")).clicked() || (press && self.button == n-1);
                if !recording && !saving && !allowed(ops[0]) { ui.label(t!("Unavailable")); }
            }
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        close
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativePadHold {
    start: std::time::Instant,
    drawer: u64,
    owner: u64,
    app: u32,
    launch: u64,
    target: Id,
    stop_presentation: Option<(StopScope, u64)>,
}

/// Native Stop uses the same root login and game-instance epochs as QAM W13-17.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StopScope {
    owner: SteamId,
    login: u64,
    instance: u64,
    app: AppId,
    playing_revision: u64,
    visit: u64,
    page: u64,
}

#[derive(Clone, Copy)]
pub(super) struct ForceQuitIdentity {
    owner: SteamId,
    login: u64,
    instance: u64,
    app: AppId,
    playing_revision: u64,
}

impl ForceQuitIdentity {
    pub(super) fn current(app: &super::SteamApp) -> Option<Self> {
        let (login, instance) = app.qam_identity_epochs();
        let st = &app.state;
        let id = st.playing?;
        (!app.demo && !app.exiting && st.steam_id != 0 && id != 0
            && st.phase == client::state::Phase::LoggedIn
            && !app.login.cancelling && app.login.signing_in.is_none()
            && st.playing_revision != 0 && st.launching.is_none()
            && login != 0 && instance != 0)
            .then_some(Self { owner: st.steam_id, login, instance, app: id,
                playing_revision: st.playing_revision })
    }

    fn scope(self, bp: &BigPicture) -> StopScope {
        StopScope { owner: self.owner, login: self.login, instance: self.instance, app: self.app,
            playing_revision: self.playing_revision, visit: bp.page_focus_epoch, page: bp.page_since.to_bits() }
    }
}

impl StopScope {
    fn current_for(bp: &BigPicture, app: &super::SteamApp, id: AppId) -> Option<Self> {
        let identity = ForceQuitIdentity::current(app)?;
        (identity.app == id && Self::uncovered_except_qam(bp) && bp.quick_access.is_none())
            .then(|| identity.scope(bp))
    }

    fn uncovered_except_qam(bp: &BigPicture) -> bool {
        !bp.osk_open() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.launch_dialog && !bp.guide_chord_sheet && bp.game_gear_menu.is_none()
    }

    fn current(bp: &BigPicture, f: &Frame, id: AppId) -> Option<Self> {
        Self::current_for(bp, f.app, id)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ForceQuitAdmission {
    ticket: super::input::ForceQuitTicket,
    scope: StopScope,
    released: bool,
    opened: bool,
}

impl ForceQuitAdmission {
    pub(super) fn new(bp: &BigPicture, identity: ForceQuitIdentity, ticket: super::input::ForceQuitTicket) -> Self {
        Self { ticket, scope: identity.scope(bp), released: false, opened: false }
    }

    pub(super) fn matches(&self, ticket: super::input::ForceQuitTicket) -> bool { self.ticket == ticket }

    pub(super) fn release(&mut self, ticket: super::input::ForceQuitTicket) {
        if self.matches(ticket) { self.released = true; }
    }
}

#[derive(Clone, Copy, Debug)]
struct StopReview {
    scope: StopScope,
    route: GameStopReview,
    from_detail: bool,
    force_quit: Option<super::input::ForceQuitTicket>,
    opened: f64,
    opened_frame: u64,
    presented: Option<u64>,
}

impl StopReview {
    fn source_current(&self, bp: &BigPicture) -> bool {
        self.force_quit.is_none_or(|ticket| bp.active && !bp.chat_input_blocked
            && !bp.launch_modal_owns_input() && bp.library_filter_drawer.is_none()
            && bp.shortcut_picker.is_none()
            && bp.force_quit.as_ref().is_some_and(|a| a.opened && a.matches(ticket) && a.scope == self.scope))
    }

    fn source_neutral(&self, bp: &BigPicture) -> bool {
        self.force_quit.is_none_or(|ticket| self.source_current(bp)
            && bp.force_quit.as_ref().is_some_and(|a| a.matches(ticket) && a.released))
    }

    fn presentation(&self) -> Option<(StopScope, u64)> {
        self.presented.map(|frame| (self.scope, frame))
    }

    fn paint_scope(&self) -> Id {
        let s = self.scope;
        Id::unique(("stop-review", s.owner, s.login, s.instance, s.app, s.playing_revision,
            s.visit, s.page, self.opened_frame, self.opened.to_bits()))
    }

    fn fresh(&self, scope: Option<StopScope>, frame: u64) -> bool {
        scope == Some(self.scope) && self.presented.is_some_and(|shown| frame > shown)
    }

    // Scheduling is not admission. Park a clipped, stale, or held review
    // until an actual paint/input event can make progress. A visible review
    // needs its existing dwell deadline and at most one successor paint per
    // real review/release edge. Keep the scope and neutral gates in observe.
    #[allow(clippy::too_many_arguments)]
    fn next_presentation_wake(
        &self, scope: Option<StopScope>, frame: u64, now: f64,
        painted: bool, ready: bool, neutral: bool, follow_up: bool,
    ) -> Option<std::time::Duration> {
        use std::time::Duration;
        if !painted || scope != Some(self.scope) || self.fresh(scope, frame)
            || !now.is_finite() || !self.opened.is_finite() || now < self.opened
        {
            return None;
        }
        if self.presented == Some(frame) || follow_up {
            return Some(Duration::ZERO);
        }
        if !ready || !neutral { return None; }
        let remaining = self.opened + 0.5 - now;
        if remaining > 0.0 {
            Some(Duration::from_secs_f64(remaining.min(0.5)))
        } else if frame <= self.opened_frame {
            Some(Duration::ZERO)
        } else {
            None // observe either just recorded this paint or there is no new evidence.
        }
    }

    fn observe(&mut self, scope: Option<StopScope>, frame: u64, now: f64, full: bool, neutral: bool) {
        if scope != Some(self.scope) || !full {
            self.presented = None;
        } else if neutral && frame > self.opened_frame && now >= self.opened + 0.5
            && self.presented.is_none()
        {
            self.presented = Some(frame);
        }
    }
}

/// Detail requests the existing native Stop modal, never a command.
pub(super) fn open_detail_stop(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId) -> bool {
    if bp.page() != Page::Game(id) || bp.menu.is_some() || !ui.is_enabled()
        || !super::handoff::focused(ui.ctx()) || bp.focus.moved
        || ui.ctx().current_pass_index() != 0
    {
        return false;
    }
    let Some(scope) = StopScope::current(bp, f, id) else { return false; };
    let Some(route) = GameStopReview::capture_with_info(&f.app.state, id) else { return false; };
    let origin = bp.focus.current;
    bp.open_menu(f.now);
    if let Some(menu) = &mut bp.menu {
        menu.capture_parent_focus(origin);
        menu.stop_parent_scope = Some(scope);
        menu.set_view(View::ConfirmStop(id));
        menu.stop_review = Some(StopReview { scope, route, from_detail: true, force_quit: None, opened: f.now,
            opened_frame: ui.ctx().cumulative_frame_nr(), presented: None });
        menu.wait_pointer_up = true;
    }
    bp.focus.pause_frame();
    ui.ctx().request_repaint();
    true
}

fn force_quit_receiver_ready(bp: &BigPicture, ui: &Ui) -> bool {
    bp.active && bp.menu.is_none() && !bp.chat_input_blocked && !bp.launch_modal_owns_input()
        && bp.library_filter_drawer.is_none() && bp.shortcut_picker.is_none()
        && ui.is_enabled() && ui.is_visible() && super::handoff::focused(ui.ctx())
}

fn force_quit_review_route(app: &super::SteamApp, id: AppId) -> Option<GameStopReview> {
    GameStopReview::capture_explicit_force(&app.state, id)
        .or_else(|| GameStopReview::capture_with_info(&app.state, id))
}

/// Read-only evidence for Help: if QAM were closed, the current game and
/// page would permit a new physical chord to request a Stop review. This
/// neither grants a ticket nor makes the chord actionable through QAM.
pub(super) fn force_quit_reviewable_after_qam(bp: &BigPicture, ui: &Ui, app: &super::SteamApp) -> bool {
    force_quit_receiver_ready(bp, ui) && StopScope::uncovered_except_qam(bp)
        && ForceQuitIdentity::current(app).is_some_and(|identity|
            force_quit_review_route(app, identity.app).is_some())
}

/// A producer-verified chord enters the existing Stop review at the real
/// originating page. It cannot pretend to have come from a Game detail row.
pub(super) fn open_force_quit(bp: &mut BigPicture, ui: &Ui, app: &super::SteamApp, now: f64) -> bool {
    let Some(mut admission) = bp.force_quit.take() else { return false; };
    let id = admission.scope.app;
    if admission.opened || !force_quit_receiver_ready(bp, ui)
        || ui.ctx().current_pass_index() != 0
        || StopScope::current_for(bp, app, id) != Some(admission.scope)
    {
        return false;
    }
    let Some(route) = force_quit_review_route(app, id) else { return false; };
    let origin = bp.focus.current;
    bp.open_menu(now);
    admission.opened = true;
    bp.force_quit = Some(admission);
    if let Some(menu) = &mut bp.menu {
        menu.capture_parent_focus(origin);
        menu.stop_parent_scope = Some(admission.scope);
        menu.set_view(View::ConfirmStop(id));
        menu.stop_review = Some(StopReview { scope: admission.scope, route, from_detail: false,
            force_quit: Some(admission.ticket), opened: now,
            opened_frame: ui.ctx().cumulative_frame_nr(), presented: None });
        menu.wait_pointer_up = true;
    }
    bp.focus.pause_frame();
    ui.ctx().request_repaint();
    true
}

/// Identity of the access to the currently running Steam card, not a
/// recording or stop authorization. Includes the login even for the same app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RunningCardScope {
    owner: SteamId,
    login: u64,
    app: AppId,
    revision: u64,
}

impl RunningCardScope {
    fn current(state: &client::State, app: AppId) -> Option<Self> {
        (app != 0 && state.playing == Some(app)).then_some(Self {
            owner: state.steam_id,
            login: state.launch_epoch,
            app,
            revision: state.playing_revision,
        })
    }

    fn signed(state: &client::State, app: AppId) -> Option<Self> {
        Self::current(state, app).filter(|scope| {
            state.phase == client::state::Phase::LoggedIn
                && scope.owner != 0 && scope.login != 0 && scope.revision != 0
        })
    }

    fn interactive(state: &client::State, app: AppId) -> Option<Self> {
        Self::interactive_with_status(state, app, state.game_exit_status(app))
    }

    fn interactive_with_status(state: &client::State, app: AppId, status: client::GameExitStatus) -> Option<Self> {
        if state.launching.is_some() || status == client::GameExitStatus::Closing {
            return None;
        }
        Self::signed(state, app)
    }
}

/// Hiding the overlay is a targeted resume only when playback belongs to this
/// exact launch and there is no competing game, shortcut, or pending launch.
fn running_resume_scope(
    state: &client::State,
    playback: super::Playback,
    in_game: bool,
    app: AppId,
) -> Option<RunningCardScope> {
    if !in_game || playback != super::Playback::Steam(app)
        || state.phase != client::state::Phase::LoggedIn || state.launching.is_some()
        || state.game_exit_status(app) == client::GameExitStatus::Closing
    {
        return None;
    }
    RunningCardScope::current(state, app)
        .filter(|scope| scope.owner != 0 && scope.login != 0 && scope.revision != 0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RunningPaneScroll {
    scope:RunningCardScope,
    child:View,
    pos:f32,
    target:f32,
}

/// A row that displayed an ordinary restricted entry. Never represents a
/// navigation/confirmation ticket and cannot contain a PIN or an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuidePinRow {
    Settings,
    Store,
    Controller(RunningCardScope),
    SwitchDesktop { managed: bool },
    ExitBigPicture,
}

impl GuidePinRow {
    fn view(self) -> View {
        match self {
            Self::Settings | Self::Store => View::Main,
            Self::Controller(scope) => View::RunningGame(scope.app),
            Self::SwitchDesktop { .. } | Self::ExitBigPicture => View::Power,
        }
    }

    fn id(self) -> Id {
        match self {
            Self::Settings => steam_ui::main_menu::main_menu_item_id("settings"),
            Self::Store => steam_ui::main_menu::main_menu_item_id("store"),
            Self::Controller(_) => steam_ui::main_menu::main_menu_item_id("controller"),
            Self::SwitchDesktop { .. } => menu_id("leave"),
            Self::ExitBigPicture => menu_id("exit-big-picture"),
        }
    }

    fn live(self, bp: &BigPicture, state: &client::State) -> bool {
        match self {
            Self::Controller(scope) => RunningCardScope::current(state, scope.app) == Some(scope)
                && state.launching.is_none(),
            Self::SwitchDesktop { .. } | Self::ExitBigPicture => !bp.in_game(),
            Self::Settings | Self::Store => true,
        }
    }

    fn desktop_opener(menu: &Menu, next: View) -> Option<Self> {
        if menu.view != View::Power {
            return None;
        }
        match (next, menu.focus.current) {
            (View::ConfirmDesktop, Some(id)) if id == menu_id("leave") =>
                Some(Self::SwitchDesktop { managed: true }),
            (View::ConfirmLeave { from_power: true }, Some(id)) if id == menu_id("leave") =>
                Some(Self::SwitchDesktop { managed: false }),
            (View::ConfirmLeave { from_power: true }, Some(id)) if id == menu_id("exit-big-picture") =>
                Some(Self::ExitBigPicture),
            _ => None,
        }
    }

    fn matches_desktop_row(self, intent: Option<MenuAction>) -> bool {
        match self {
            Self::SwitchDesktop { managed: true } => matches!(intent, Some(MenuAction::View(View::ConfirmDesktop))),
            Self::SwitchDesktop { managed: false } => matches!(intent, Some(MenuAction::View(View::ConfirmLeave { from_power: true }))),
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GuidePinScope {
    owner: SteamId,
    login: u64,
    ui_epochs: (u64, u64),
    playing: Option<AppId>,
    playing_revision: u64,
    visit: u64,
    tab: Tab,
    depth: usize,
    surface: super::PictureSurface,
    viewport: egui::ViewportId,
    screen: Rect,
    scale: u32,
    dpr: u32,
    windowed: bool,
}

impl GuidePinScope {
    fn current(bp: &BigPicture, ui: &Ui, f: &Frame, foreground: super::focus_arbitrator::ForegroundLayer) -> Option<Self> {
        use super::focus_arbitrator::InputRoutingTarget;
        let ctx = ui.ctx();
        let st = &f.app.state;
        let owner = crate::offline_ui::session_owner(st)?;
        (bp.active && bp.is_steam_skin() && !f.app.exiting
            && ctx.viewport_id() == egui::ViewportId::ROOT && super::handoff::focused(ctx)
            && !bp.chat_input_blocked && !bp.osk_open() && !bp.cloud_conflict.is_open()
            && !bp.activate_product.is_open() && !bp.launch_dialog && !bp.guide_chord_sheet
            && bp.quick_access.is_none() && bp.shortcut_picker.is_none()
            && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
            && bp.focus_arbitrator.active_layer() == foreground
            && bp.focus_arbitrator.routing_target() == InputRoutingTarget::AuroraUi)
            .then(|| Self {
                owner, login: st.launch_epoch, ui_epochs: f.app.qam_identity_epochs(),
                playing: st.playing, playing_revision: st.playing_revision,
                visit: bp.page_focus_epoch, tab: bp.tab, depth: bp.stack.len(), surface: bp.surface,
                viewport: ctx.viewport_id(), screen: ctx.content_rect(), scale: f.s.to_bits(),
                dpr: ctx.pixels_per_point().to_bits(), windowed: bp.is_windowed(),
            })
    }
}

pub(super) struct GuidePinOpener {
    scope: GuidePinScope,
    row: GuidePinRow,
    parent_focus: Option<Id>,
    scroll: f32,
}

impl GuidePinOpener {
    fn capture(menu: &Menu, bp: &BigPicture, ui: &Ui, f: &Frame, active: bool, row: GuidePinRow) -> Option<Self> {
        use super::focus_arbitrator::ForegroundLayer;
        let scope = GuidePinScope::current(bp, ui, f, ForegroundLayer::LeftSteamMenu)?;
        (active && ui.is_enabled() && ui.is_visible() && ui.ctx().current_pass_index() == 0
            && !ui.ctx().will_discard() && !bp.pin_modal_open()
            && menu.view == row.view() && menu.focus.exists(row.id()) && row.live(bp, &f.app.state)
            && menu.closing.is_none() && !menu.navigated && menu.settings_power_origin.is_none()
            && menu.scroll.pos.is_finite() && menu.scroll.pos >= 0.0)
            .then_some(Self { scope, row, parent_focus: menu.parent_focus, scroll: menu.scroll.pos })
    }

    pub(super) fn still_covered(&self, bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
        use super::focus_arbitrator::ForegroundLayer;
        bp.menu.is_none() && ui.is_enabled() && ui.is_visible()
            && self.row.live(bp, &f.app.state)
            && GuidePinScope::current(bp, ui, f, ForegroundLayer::ModalDialog) == Some(self.scope)
    }

    /// Consume the bookmark to install a new, inert presentation, not the
    /// previous Menu, target action, or either layer's input/review state.
    pub(super) fn restore(self, bp: &mut BigPicture, ui: &Ui, f: &Frame) {
        if !self.still_covered(bp, ui, f) || ui.ctx().will_discard() {
            return;
        }
        let menu = self.into_fenced_menu(f.now);
        bp.menu = Some(menu);
        bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenLeftMenu);
        ui.ctx().request_repaint();
    }

    fn into_fenced_menu(self, now: f64) -> Menu {
        let mut menu = Menu::new(now);
        menu.set_view(self.row.view());
        if let GuidePinRow::Controller(scope) = self.row {
            menu.running_origin = Some(scope);
        }
        if self.row.view() == View::Power {
            menu.main_power_opener = Some(steam_ui::main_menu::main_menu_item_id("power"));
            menu.power_focus_touched = true;
        }
        menu.parent_focus = self.parent_focus;
        menu.focus.current = Some(self.row.id());
        menu.scroll.pos = self.scroll;
        menu.scroll.target = self.scroll;
        menu.wait_pointer_up = true;
        menu.guide_pin_fence = Some(GuidePinFence { opener: self, saw_pad: false, confirm_down: false });
        menu
    }
}

struct GuidePinFence {
    opener: GuidePinOpener,
    saw_pad: bool,
    confirm_down: bool,
}

impl GuidePinFence {
    fn observe_confirm(&mut self, down: bool) {
        self.saw_pad = true;
        self.confirm_down = down;
    }

    fn ready(&mut self, painted: bool, controls_neutral: bool) -> bool {
        let saw_pad = std::mem::take(&mut self.saw_pad);
        painted && controls_neutral && !saw_pad && !self.confirm_down
    }
}

fn remember_guide_pin(bp: &mut BigPicture, opener: Option<GuidePinOpener>) {
    if let (Some(modal), Some(opener)) = (bp.pin_modal.as_mut(), opener) {
        modal.remember_guide_opener(opener);
    }
}

/// The release itself is not a quiet display pass. A stale touch, wheel or
/// keyboard edge must not arm the freshly rebuilt menu, even with no keys down.
fn guide_pin_controls_neutral(i: &egui::InputState) -> bool {
    i.keys_down.is_empty() && !i.pointer.any_down() && !i.pointer.any_released()
        && !i.events.iter().any(|event| matches!(event, egui::Event::Key { .. }
            | egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. }
            | egui::Event::Touch { .. } | egui::Event::PointerGone | egui::Event::MouseWheel { .. }))
}

#[cfg(test)]
impl GuidePinOpener {
    pub(super) fn synthetic_for_test() -> Self {
        Self {
            row: GuidePinRow::Settings,
            parent_focus: Some(Id::new("synthetic-guide-parent")),
            scroll: 18.0,
            scope: GuidePinScope {
                owner: 101, login: 3, ui_epochs: (5, 7), playing: Some(42), playing_revision: 2,
                visit: 8, tab: Tab::Home, depth: 0, surface: super::PictureSurface::Launcher,
                viewport: egui::ViewportId::ROOT,
                screen: Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0)),
                scale: 1.0_f32.to_bits(), dpr: 1.0_f32.to_bits(), windowed: false,
            },
        }
    }
}

#[cfg(test)]
mod w52_guide_pin_return_tests {
    use super::*;

    #[test]
    fn rebuilt_native_rows_have_focus_but_no_old_action_or_review() {
        let scope = RunningCardScope { owner: 101, login: 3, app: 42, revision: 2 };
        for row in [GuidePinRow::Settings, GuidePinRow::Store, GuidePinRow::Controller(scope),
            GuidePinRow::SwitchDesktop { managed: true }, GuidePinRow::ExitBigPicture]
        {
            let mut opener = GuidePinOpener::synthetic_for_test();
            opener.row = row;
            let mut menu = opener.into_fenced_menu(2.0);
            assert_eq!(menu.focus.current, Some(row.id()));
            assert!(menu.view == row.view() && menu.view.confirm_id().is_none());
            assert!(menu.stop_review.is_none() && menu.desktop_switch.is_none()
                && menu.reviewed.is_none() && menu.pad_target.is_none() && menu.key_down.is_none());
            assert!(menu.input(&[(Press::A, false), (Press::B, false)], 2.1) == Outcome::None);
            assert!(menu.closing.is_none() && menu.dir.is_none() && !menu.press);
            assert!(menu.capture_pad(Press::A));
            assert!(!menu.guide_pin_fence.as_mut().unwrap().ready(true, true));
            assert!(!menu.guide_pin_fence.as_mut().unwrap().ready(true, true)); // still held
            assert!(!menu.release_pad(Some(std::time::Duration::from_millis(50))));
            assert!(!menu.guide_pin_fence.as_mut().unwrap().ready(true, true)); // the old release
            assert!(!menu.guide_pin_fence.as_mut().unwrap().ready(false, true)); // a clipped paint
            assert!(menu.guide_pin_fence.as_mut().unwrap().ready(true, true)); // independent neutral paint
        }
    }

    #[test]
    fn native_guide_requires_the_neutral_active_paint_for_visibility() {
        use steam_ui::main_menu::{MainMenuModel, MainMenuRoute, MainMenuScope};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1000.0));
        let model = MainMenuModel {
            active_route: MainMenuRoute::Home, running_game: None, settings_update_pending: false,
        };
        let scope = MainMenuScope { owner: 101, login: 3, playing_revision: 2, page: 8, account: None };
        let mut opener = GuidePinOpener::synthetic_for_test();
        opener.row = GuidePinRow::Store;
        opener.scroll = 0.0;
        let mut menu = opener.into_fenced_menu(2.0);
        for active in [false, true] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let area = ui.max_rect().shrink(20.0);
                let action = menu.draw_steam_main(
                    ui, area, 1.0, 1.0, 3.0, active, false, &model, None, None, None, scope, false,
                );
                assert!(action.is_none());
                assert_eq!(menu.focus.current, Some(GuidePinRow::Store.id()));
                assert_eq!(menu.focus.reader_visible_focus(ui.ctx()), active.then_some(GuidePinRow::Store.id()));
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn stale_touch_cannot_arm_on_its_own_release() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let click = |pressed| egui::Event::PointerButton {
            pos: pos2(28.0, 31.0), button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut menu = GuidePinOpener::synthetic_for_test().into_fenced_menu(2.0);
        for (events, expected) in [(vec![click(true)], false), (vec![], false),
            (vec![click(false)], false), (vec![], true)]
        {
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let quiet = ui.input(guide_pin_controls_neutral);
                assert_eq!(menu.guide_pin_fence.as_mut().unwrap().ready(true, quiet), expected);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn same_row_is_not_the_same_owner_visit_layout_or_target() {
        let scope = GuidePinOpener::synthetic_for_test().scope;
        for changed in [
            GuidePinScope { owner: 102, ..scope },
            GuidePinScope { login: 4, ..scope },
            GuidePinScope { ui_epochs: (5, 8), ..scope },
            GuidePinScope { visit: 9, ..scope },
            GuidePinScope { viewport: egui::ViewportId::from_hash_of("another-root"), ..scope },
            GuidePinScope { scale: 1.25_f32.to_bits(), ..scope },
            GuidePinScope { playing_revision: 3, ..scope },
        ] {
            assert_ne!(Some(scope), Some(changed));
        }
        let managed = GuidePinRow::SwitchDesktop { managed: true };
        assert!(!managed.matches_desktop_row(None));
        assert!(!managed.matches_desktop_row(Some(MenuAction::View(View::ConfirmLeave { from_power: true }))));
        assert!(managed.matches_desktop_row(Some(MenuAction::View(View::ConfirmDesktop))));
        let mut review = Menu::new(2.0);
        review.set_view(View::ConfirmDesktop);
        assert!(GuidePinRow::desktop_opener(&review, View::ConfirmDesktop).is_none());
    }
}

/// A root return anchor is only a focus bookmark, never a personal grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MenuParentScope {
    menu: steam_ui::main_menu::MainMenuScope,
    surface: super::PictureSurface,
    viewport: egui::ViewportId,
}

/// Readout-only witness for returning from a submitted native Sleep status page.
#[derive(Clone, Copy)]
struct ParentSleepReadout {
    scope: MenuParentScope,
    returned: bool,
}

/// Visual-only bookmark, never a confirmation or retained input gesture.
#[derive(Clone, PartialEq)]
struct PowerReturnScope {
    parent: MenuParentScope,
    identity: MenuReviewIdentity,
    geometry: [Rect; 3],
    scales: [f32; 3],
    text_pct: u8,
    appearance: (bool, bool, Option<f32>),
    rows: Vec<steam_ui::modals::PowerModalRowSpec>,
    notes: Vec<String>,
    client_ready: [bool; 2],
}

struct PowerReturnScroll {
    scope: PowerReturnScope,
    child: View,
    opener: Id,
    pos: f32,
    target: f32,
    // Visual continuity only. Never a host power review or permission.
    sleep_availability: Option<Availability>,
    valid: bool,
    entered: bool,
}

#[derive(Clone,Copy)]
struct RootReopenBookmark {
    scope:MenuParentScope,
    focus:Id,
    scroll:f32,
}

pub struct Menu {
    // Single semantic Select from the native footer; never a pad edge.
    native_footer_select: Option<Id>,
    native_footer_visit: u64,
    native_footer_ready: bool,
    guide_pin_fence: Option<GuidePinFence>,
    stop_pad_presentation: Option<(StopScope, u64)>,
    stop_pad_confirm: Option<(StopScope, u64)>,
    native_pad_hold: Option<NativePadHold>,
    native_pad_poisoned: bool,
    lifecycle_stamp: Option<(u64, u64, u64)>,
    running_origin: Option<RunningCardScope>,
    running_pane_scroll: Option<RunningPaneScroll>,
    power_return_scroll: Option<PowerReturnScroll>,
    running_recorder: RunningRecorder,
    running_notes: Option<RunningNotesEditor>,
    stop_review: Option<StopReview>,
    // Focus restoration outlives the destructive review, but still belongs to its exact opener.
    stop_parent_scope: Option<StopScope>,
    force_cancel_pending: Option<client::ForceExitReviewTicket>,
    desktop_switch: Option<DesktopSwitchReview>,
    pad_target: Option<Id>,
    key_down: Option<(egui::Key, f64)>,
    key_requested: bool,
    reviewed: Option<Review>,
    review_identity:Option<MenuReviewIdentity>,
    scoped_power:OpenScopedReview,
    submitted_power:Option<ScopedPowerReview>,
    parent_sleep_readout: Option<ParentSleepReadout>,
    settings_power_origin:Option<SettingsPowerOrigin>,
    wait_pointer_up: bool,
    steam_power_origin: SteamPowerOrigin,
    // Do not steal a user-selected row when the capability probe completes.
    power_focus_touched: bool,
    power_opener: Option<Id>,
    main_power_opener: Option<Id>,
    // Actual idle Steam Guide visit that opened Power; the generic row id
    // alone cannot establish that the account/page/game owner is unchanged.
    guide_power_scope: Option<steam_ui::main_menu::MainMenuScope>,
    cancelled: bool,
    running_back_wait_for_draw: bool,
    parent_focus: Option<Id>,
    parent_scope: Option<MenuParentScope>,
    parent_retired: bool,
    root_reopen:Option<RootReopenBookmark>,
    navigated: bool,
    view: View,
    stop_from_running_menu: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    game_windows: RunningWindowMenu,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    switched_window_revision: Option<u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    running_guides_origin: Option<(RunningGuidesOrigin, u64)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    running_guides_wait_up: bool,
    focus: Focus,
    scroll: Scroller,
    opened: f64,
    slide: DrawerOpen,
    closing: Option<f64>,
    dir: Option<Dir>,
    press: bool,
    press_keyboard_only: bool,
    stick: f32,
    main_menu_stick_input: bool,
    main_menu_selection: steam_ui::main_menu::MainMenuSelection,
    nav_sounds: bool,
}

#[derive(PartialEq, Eq)]
pub enum Outcome {
    None,
    LeaveBigPicture,
}

impl Menu {
    fn new_footer_visit() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn retire_stop_review(&mut self) {
        if let Some(ticket) = self.stop_review.take().and_then(|review| review.route.force_ticket()) {
            self.force_cancel_pending = Some(ticket);
        }
    }

    fn take_force_cancel_command(&mut self) -> Option<Command> {
        self.force_cancel_pending.take().map(|ticket| Command::CancelForceExitReview { ticket })
    }

    pub fn new(now: f64) -> Self {
        let mut focus = Focus::default();
        focus.current = Some(View::Main.default_item());
        Self {
            view: View::Main,
            native_footer_select: None,
            native_footer_visit: Self::new_footer_visit(),
            native_footer_ready: false,
            guide_pin_fence: None,
            stop_review: None,
            stop_parent_scope: None,
            force_cancel_pending: None,
            stop_from_running_menu: false,
            running_notes: None,
            running_recorder: RunningRecorder::default(),
            lifecycle_stamp: None,
            stop_pad_presentation: None,
            stop_pad_confirm: None,
            native_pad_hold: None,
            native_pad_poisoned: false,
            running_origin: None,
            running_pane_scroll: None,
            power_return_scroll: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            game_windows: RunningWindowMenu::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            switched_window_revision: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            running_guides_origin: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            running_guides_wait_up: false,
            pad_target: None,
            key_down: None,
            key_requested: false,
            reviewed: None,
            review_identity:None,
            scoped_power:OpenScopedReview::default(),
            submitted_power:None,
            parent_sleep_readout: None,
            settings_power_origin:None,
            wait_pointer_up: false,
            desktop_switch: None,
            steam_power_origin: SteamPowerOrigin::None,
            power_focus_touched: false,
            power_opener: None,
            main_power_opener: None,
            guide_power_scope: None,
            cancelled: false,
            running_back_wait_for_draw: false,
            parent_focus: None,
            parent_scope: None,
            parent_retired: false,
            root_reopen:None,
            navigated: false,
            focus,
            scroll: Scroller::default(),
            opened: now,
            slide: DrawerOpen::new(now),
            closing: None,
            dir: None,
            press: false,
            press_keyboard_only: false,
            stick: 0.0,
            main_menu_stick_input: false,
            main_menu_selection: steam_ui::main_menu::MainMenuSelection::default(),
            nav_sounds: true,
        }
    }

    pub(super) fn open_from(previous: Option<Self>, now: f64, steam_skin: bool) -> Self {
        let mut next = Self::new(now);
        if let Some(previous) = previous && let Some(closed_at) = previous.closing {
            next.slide = previous.slide.reverse_close(now, closed_at, Self::slide_secs(steam_skin));
            // A rapid reopen must not discard a pending, one-shot revocation.
            next.force_cancel_pending = previous.force_cancel_pending;
            // Reopen the Main view, not a dismissed review/child. The covered
            // page still owns its original restore anchor until a real close.
            if !previous.navigated && previous.settings_power_origin.is_none() {
                next.parent_focus = previous.parent_focus;
                next.stop_parent_scope = previous.stop_parent_scope;
                next.parent_scope = previous.parent_scope;
                next.parent_retired = previous.parent_retired;
                // A rapid reverse-close is still the same root menu. Keep
                // only its logical focus and sampled scroll (no old gesture,
                // momentum, row admission or child confirmation).
                if steam_skin && previous.view==View::Main && !previous.parent_retired
                    && let (Some(scope),Some(focus))=(previous.parent_scope,previous.focus.current)
                    && previous.main_menu_selection.root_focus_known(focus)
                    && previous.scroll.pos.is_finite() && previous.scroll.pos>=0.0
                {
                    next.root_reopen=Some(RootReopenBookmark{scope,focus,scroll:previous.scroll.pos});
                    next.main_menu_selection.inherit_root_owner(&previous.main_menu_selection);
                }
            }
            next.fence_after_back(true);
        }
        next
    }

    pub(super) fn wants_guide_reopen(&self, presses: &[(Press, bool)]) -> bool {
        self.closing.is_some()
            && presses.iter().any(|(p, _)| *p == Press::Guide)
            && !presses.iter().any(|(p, _)| *p == Press::ToggleOsk)
    }

    fn slide_secs(steam_skin: bool) -> f32 {
        if steam_skin { SpMotion::MAIN_MENU_SLIDE_SECS } else { OPEN_SECS }
    }

    fn position(&mut self, now: f64, steam_skin: bool, instant: bool) -> Option<(f32, bool)> {
        self.slide.present(now, self.closing, Self::slide_secs(steam_skin), instant)
    }

    fn capture_parent_focus(&mut self, current: Option<Id>) {
        if !self.parent_retired && self.parent_focus.is_none() && self.settings_power_origin.is_none() {
            self.parent_focus = current;
        }
    }

    fn observe_stop_parent_scope(&mut self, live: Option<StopScope>, current: &mut Option<Id>) {
        let Some(expected) = self.stop_parent_scope else { return; };
        if live == Some(expected) { return; }
        self.stop_parent_scope = None;
        self.parent_retired = true;
        if let Some(opener) = self.parent_focus.take() && *current == Some(opener) {
            *current = None;
        }
    }

    fn observe_parent_scope(&mut self, scope: MenuParentScope, current: &mut Option<Id>) {
        if let Some(bookmark)=self.root_reopen.take() {
            if bookmark.scope==scope && self.parent_scope==Some(scope) && !self.parent_retired
                && self.view==View::Main && !self.navigated
            {
                self.focus.current=Some(bookmark.focus);
                self.focus.by_pointer=false;
                self.scroll.pos=bookmark.scroll;
                self.scroll.target=bookmark.scroll;
            }
            // On mismatch the fresh default remains; never recapture on ABA.
        }
        let avatar = steam_ui::chrome::top_avatar_id();
        if self.parent_scope.is_none() {
            self.parent_scope = Some(scope);
            // A restored child may carry an old unscoped bookmark. A top
            // avatar is a fixed semantic ID, not a transferable identity.
            if self.parent_focus == Some(avatar) || (*current == Some(avatar) && scope.menu.account.is_none()) {
                self.parent_retired = true;
                self.parent_focus = None;
                if *current == Some(avatar) { *current = None; }
            }
            self.capture_parent_focus(*current);
            return;
        }
        if self.parent_scope == Some(scope) {
            return; // no later recapture if no genuine opening focus existed
        }

        self.parent_scope = Some(scope);
        self.parent_retired = true;
        if let Some(id)=self.parent_focus.take() {
            if *current==Some(id) { *current=None; }
        }
        // The previous account/page cannot spend a queued A, keyboard edge,
        // pointer release, or a previous frame's row receipt under the new one.
        self.cancel_native_pad();
        self.key_down=None;self.key_requested=false;self.press_keyboard_only=false;
        self.dir=None;self.stick=0.0;self.main_menu_stick_input=false;
        self.focus.take_press();
        self.scroll.cancel_drawer_gesture();
        self.main_menu_selection.clear();
        self.wait_pointer_up=true;
        self.cancelled=true;
    }

    fn restore_parent_focus(&self, target: &mut Option<Id>) {
        // Do not overwrite a fresh focus from a different owner, including
        // when the new owner independently selected the same semantic ID.
        if self.parent_retired { return; }
        if let Some(origin)=self.settings_power_origin.filter(|_|!self.navigated){
            *target=origin.focus;
            return;
        }
        if !self.navigated
            && let Some(id) = self.parent_focus
        {
            *target = Some(id);
        }
    }

    pub(super) fn focus(&self) -> &Focus { &self.focus }

    pub(super) fn gap6_main_root(&self) -> bool {
        self.view == View::Main && self.closing.is_none()
    }

    /// Visual-only chrome eligibility for the Left Steam Main Menu drawer.
    /// Power/confirmation modals and closing animations keep the covered/protected route.
    pub(super) fn ordinary_launcher_chrome(&self) -> bool {
        matches!(self.view, View::Main | View::RunningGame(_) | View::RunningShortcut(_)) && self.closing.is_none()
    }

    /// Only the Power list owns its exact footer hints; reviews stay separate.
    pub(super) fn power_footer_guide_active(&self) -> bool {
        self.view == View::Power && self.closing.is_none()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn on_home(&self) -> bool {
        self.view == View::Main && self.closing.is_none() && self.focus.current == Some(menu_id("home"))
    }

    fn set_view(&mut self, view: View) {
        self.parent_sleep_readout = None;
        self.native_footer_visit = Self::new_footer_visit();
        self.native_footer_ready = false;
        self.native_footer_select = None;
        self.root_reopen=None;
        // Retain only the exact two edges, including the quarantined return.
        if self.power_return_scroll.as_ref().is_some_and(|b| {
            !((self.view == View::Power && view == b.child)
                || (self.view == b.child && view == View::Power))
        }) {
            self.power_return_scroll = None;
        }
        if let Some(saved) = self.power_return_scroll.as_mut() {
            if self.view == View::Power && view == saved.child {
                saved.entered = true;
            }
        }
        // Internal child actions only borrow the running-pane scroll. Preserve
        // it for the same account/login/app/playing revision and exact child;
        // never use it after a new game or an unrelated parent takes ownership.
        let saved=self.running_pane_scroll.take();
        let restore=saved.filter(|bookmark|self.running_origin==Some(bookmark.scope)
            && self.view==bookmark.child && view==View::RunningGame(bookmark.scope.app));
        self.running_pane_scroll=self.running_origin.and_then(|scope|{
            if self.view==View::RunningGame(scope.app)
                && matches!(view,View::RunningNotes(id)|View::RunningRecording(id)|View::ConfirmStop(id) if id==scope.app)
                && self.scroll.pos.is_finite()&&self.scroll.target.is_finite()&&self.scroll.pos>=0.0&&self.scroll.target>=0.0
            {Some(RunningPaneScroll{scope,child:view,pos:self.scroll.pos,target:self.scroll.root_drawer_bookmark_target()})}
            else {saved.filter(|bookmark|bookmark.scope==scope&&self.view==view&&view==bookmark.child)}
        });
        self.retire_stop_review();
        let wait_pointer_up = self.wait_pointer_up | self.scroll.cancel_drawer_gesture();
        self.cancel_native_pad();
        self.lifecycle_stamp = None;
        if !matches!(view, View::RunningGame(_) | View::RunningNotes(_) | View::RunningRecording(_) | View::ConfirmStop(_)) { self.running_origin = None; }
        self.running_recorder.review = None;
        if view != self.view { self.running_notes = None; self.running_recorder = RunningRecorder::default(); }
        self.wait_pointer_up = wait_pointer_up;
        self.pad_target = None;
        self.key_down = None;
        self.key_requested = false;
        self.reviewed = None;
        self.review_identity=None;
        self.scoped_power.revoke();
        self.desktop_switch = None;
        if !view.is_in_power_tree(){self.settings_power_origin=None;}
        if !matches!(self.steam_power_origin, SteamPowerOrigin::Status(_))
            || !matches!(view, View::SystemPower | View::ConfirmSystem(_))
        {
            self.steam_power_origin = SteamPowerOrigin::None;
        }
        self.stop_from_running_menu = matches!(
            (self.view, view), (View::RunningGame(a), View::ConfirmStop(b)) if a == b
        );
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.game_windows = RunningWindowMenu::default();
            self.running_guides_origin = None;
            self.running_guides_wait_up = false;
        }
        self.view = view;
        self.power_focus_touched = false;
        self.power_opener = None;
        if !view.is_in_power_tree() {
            self.main_power_opener = None;
            self.guide_power_scope = None;
        }
        self.focus = Focus::default();
        self.focus.current = Some(view.default_item());
        self.scroll = Scroller::default();
        if let Some(bookmark)=restore {
            self.scroll.pos=bookmark.pos;
            self.scroll.target=bookmark.target;
            // Next active draw clamps to the newly measured pane and reveals
            // the restored exact opener; no prior gesture/press is retained.
        }
        self.dir = None;
        self.press = false;
        self.stick = 0.0;
        self.main_menu_stick_input = false;
        self.main_menu_selection.clear();
    }

    fn restored_running_card(now: f64, scope: RunningCardScope, row: Id, parent_focus: Option<Id>) -> Self {
        let mut menu = Self::new(now);
        menu.set_view(View::RunningGame(scope.app));
        menu.running_origin = Some(scope);
        menu.parent_focus = parent_focus;
        menu.focus.current = Some(row);
        menu.focus.by_pointer = false;
        // Consume input from the departed child; do not activate restored focus.
        menu.wait_pointer_up = true;
        menu.cancelled = true;
        menu
    }

    fn running_card_current(&self, state: &client::State, app: AppId) -> bool {
        self.running_origin.is_some_and(|scope| RunningCardScope::current(state, app) == Some(scope))
    }

    fn return_from_running_recording(
        &mut self, state: &client::State, id: AppId, status: client::GameExitStatus, route_fallback: Id,
    ) {
        let (view, row) = if RunningCardScope::interactive_with_status(state, id, status)
            .is_some_and(|scope| self.running_origin == Some(scope))
        {
            (View::RunningGame(id), menu_id("running-recording"))
        } else if self.running_card_current(state, id) && status == client::GameExitStatus::Closing
        {
            (View::RunningGame(id), menu_id("game"))
        } else {
            (View::Main, route_fallback)
        };
        self.set_view(view);
        self.focus.redirect_direction(row);
        self.fence_after_back(true);
    }

    fn running_controls_card(&self, state: &client::State, id: AppId) -> Option<RunningCardScope> {
        self.admits_running_controls(id, RunningCardScope::interactive(state, id))
    }

    fn admits_running_controls(&self, id: AppId, current: Option<RunningCardScope>) -> Option<RunningCardScope> {
        let current = current?;
        (current.app == id && self.closing.is_none() && self.view == View::RunningGame(id)
            && self.running_origin == Some(current)).then_some(current)
    }

    fn retire_stale_running_shortcut(
        &mut self, shortcut: Option<&steam_ui::main_menu::MainMenuRunningShortcut>, fallback: Id,
    ) -> bool {
        if let View::RunningShortcut(identity) = self.view
            && !shortcut.is_some_and(|running| running.identity == identity)
        {
            self.set_view(View::Main);
            self.focus.current = Some(fallback);
            self.focus.by_pointer = false;
            self.focus.moved = true;
            self.fence_after_back(true);
            true
        } else {
            false
        }
    }

    fn admits_running_resume(
        &self,
        state: &client::State,
        playback: super::Playback,
        in_game: bool,
        app: AppId,
    ) -> bool {
        self.view == View::RunningGame(app) && running_resume_scope(state, playback, in_game, app)
            .is_some_and(|current| self.running_origin == Some(current))
    }

    #[cfg(test)]
    fn retire_stale_running_card(&mut self, state: &client::State, steam_skin: bool) -> bool {
        self.retire_stale_running_card_to_route(state, steam_skin, View::Main.default_item())
    }

    fn retire_stale_running_card_to_route(
        &mut self, state: &client::State, steam_skin: bool, fallback: Id,
    ) -> bool {
        let app = match self.view {
            View::RunningGame(app) | View::RunningRecording(app) | View::RunningNotes(app) => app,
            View::ConfirmStop(app) if self.stop_from_running_menu => app,
            _ => return false,
        };
        if steam_skin && self.running_card_current(state, app) {
            return false;
        }
        self.set_view(View::Main);
        self.focus.current = Some(fallback);
        self.focus.by_pointer = false;
        self.focus.moved = true;
        self.fence_after_back(true);
        true
    }

    fn power_return_opener(child: View) -> Option<Id> {
        match child {
            View::ConfirmSignOut => Some(menu_id("signout")),
            View::ConfirmLeave { from_power: true } => Some(menu_id("exit-big-picture")),
            View::ConfirmSystem(PowerAction::Sleep) => Some(power_row_id(PowerAction::Sleep)),
            _ => None,
        }
    }

    fn capture_power_return(&mut self, scope: PowerReturnScope, child: View, opener: Id,
        sleep_availability: Option<Availability>) {
        self.power_return_scroll = None;
        let sleep = child == View::ConfirmSystem(PowerAction::Sleep);
        let exact = Self::power_return_opener(child) == Some(opener)
            && (!sleep || (sleep_availability.is_some_and(Availability::is_available)
                && scope.parent.surface == super::PictureSurface::Launcher
                && scope.parent.viewport == egui::ViewportId::ROOT));
        if self.view == View::Power && self.closing.is_none() && exact
            && self.guide_power_scope == Some(scope.parent.menu)
            && scope.identity.account != 0 && scope.identity.login != 0 && scope.identity.logged_in
            && scope.geometry.iter().all(|r| r.is_finite() && r.is_positive())
            && scope.scales.iter().all(|s| s.is_finite() && *s > 0.0)
            && scope.rows.iter().any(|r| r.id == opener && r.enabled)
            && self.scroll.pos.is_finite() && self.scroll.pos >= 0.0
            && self.scroll.target.is_finite() && self.scroll.target >= 0.0
        {
            self.power_return_scroll = Some(PowerReturnScroll {
                scope, child, opener, pos: self.scroll.pos,
                // The whole Sleep row was admitted by the real painter at pos.
                // Do not inherit a pending reveal/wheel target into the first
                // inactive return paint; the painter clamps this position.
                target: if sleep { self.scroll.pos } else { self.scroll.root_drawer_bookmark_target() },
                sleep_availability: if sleep { sleep_availability } else { None },
                valid: true,
                entered: false,
            });
        }
    }

    fn invalidate_power_return(&mut self) {
        if let Some(mut saved) = self.power_return_scroll.take() {
            self.power_opener = None;
            if self.view == View::Power {
                self.scroll = Scroller::default();
                self.focus.current = Some(menu_id("power-cancel"));
                self.power_focus_touched = true;
            } else if saved.child == View::ConfirmSystem(PowerAction::Sleep) && self.view == saved.child {
                // The child can still leave through its ordinary Cancel path.
                // Keep only an invalid return witness through that exact edge:
                // do not let leave_to_parent restore the old Sleep focus.
                saved.valid = false;
                saved.pos = 0.0;
                saved.target = 0.0;
                saved.sleep_availability = None;
                self.power_return_scroll = Some(saved);
            }
        }
    }

    fn restore_power_return(&mut self, live: &PowerReturnScope, sleep_availability: Option<Availability>) {
        let Some(saved) = self.power_return_scroll.take() else { return; };
        let sleep = saved.child == View::ConfirmSystem(PowerAction::Sleep);
        // A painter intent that never actually opened its child supplies no
        // return edge. Drop it, leaving the live parent entirely unchanged.
        if sleep && !saved.entered { return; }
        if saved.valid && (!sleep || (saved.sleep_availability == sleep_availability
                && sleep_availability.is_some_and(Availability::is_available)))
            && self.view == View::Power && self.closing.is_none()
            && self.guide_power_scope == Some(live.parent.menu)
            && saved.scope == *live && self.focus.current == Some(saved.opener)
            && live.rows.iter().any(|r| r.id == saved.opener && r.enabled)
        {
            self.scroll.pos = saved.pos;
            self.scroll.target = saved.target;
            // The actual painter clamps against freshly measured content
            // BEFORE taking its offset, even on an inactive return frame.
        } else {
            self.scroll = Scroller::default();
            self.focus.current = Some(menu_id("power-cancel"));
            self.power_focus_touched = true;
        }
    }

    fn prepare_steam_power_focus(&mut self, model: &steam_ui::modals::PowerModalModel, dir: Option<Dir>, press: bool) {
        self.power_focus_touched |= dir.is_some() || press || self.focus.by_pointer;
        if !self.power_focus_touched
            && (self.focus.current.is_none() || self.focus.current == Some(menu_id("power-cancel")))
        {
            self.focus.current = Some(model.entry_focus());
        }
    }

    fn open_action_view(&mut self, view: View, steam_skin: bool) {
        let from_main = (self.view, view) == (View::Main, View::Power);
        let from_power = steam_skin && self.view == View::Power && matches!(view, View::ConfirmSystem(_));
        let opener = if self.view == View::Power {
            match view {
                View::ConfirmDesktop => Some(menu_id(if steam_skin { "leave" } else { "managed-desktop" })),
                View::ConfirmSignOut => Some(menu_id("signout")),
                View::ConfirmQuit => Some(menu_id("quit")),
                View::ConfirmClient { restart } => Some(menu_id(if restart { "restart-steam" } else { "quit-client" })),
                View::ConfirmLeave { from_power: true } => Some(menu_id(
                    if steam_skin && self.focus.current == Some(menu_id("exit-big-picture")) {
                        "exit-big-picture"
                    } else { "leave" }
                )),
                _ => None,
            }
        } else { None };
        self.set_view(view);
        self.power_opener = opener;
        if from_main {
            self.main_power_opener = Some(menu_id("power"));
        }
        if from_power {
            self.steam_power_origin = SteamPowerOrigin::InlineConfirmation;
        }
    }

    /// A reviewed activation enters the existing status page, even if the
    /// queue refuses because the capability or request generation has expired.
    /// Refresh capability information in that case, never retry the action.
    fn submit_system_request(
        &mut self,
        action: PowerAction,
        enqueue: impl FnOnce(PowerAction) -> bool,
        refresh: impl FnOnce(),
    ) {
        let from_inline = self.steam_power_origin == SteamPowerOrigin::InlineConfirmation;
        if !enqueue(action) {
            refresh();
        }
        self.set_view(View::SystemPower);
        if from_inline {
            self.steam_power_origin = SteamPowerOrigin::Status(action);
        }
        self.focus.current = Some(power_row_id(action));
    }

    fn arm_parent_sleep_readout(&mut self, scope: MenuParentScope) {
        if self.view == View::SystemPower
            && self.steam_power_origin == SteamPowerOrigin::Status(PowerAction::Sleep)
            && scope.surface == super::PictureSurface::Launcher
            && scope.viewport == egui::ViewportId::ROOT
        {
            self.parent_sleep_readout = Some(ParentSleepReadout { scope, returned: false });
        }
    }

    fn parent_sleep_failure(
        &mut self, scope: MenuParentScope, native: bool, same_request: bool, status: &PowerStatus,
    ) -> Option<Failure> {
        let readout = self.parent_sleep_readout?;
        if !native || !same_request || self.closing.is_some() || scope != readout.scope
            || (!readout.returned && status.in_flight != Some(PowerAction::Sleep))
        {
            self.parent_sleep_readout = None;
            return None;
        }
        if !readout.returned || self.view != View::Power {
            return None;
        }
        match status.outcome {
            Some(PowerOutcome::Failed(PowerAction::Sleep, failure))
                if failure != Failure::OutcomeUnknown
                    && status.confirm_availability(PowerAction::Sleep).is_some_and(Availability::is_available) =>
            {
                Some(failure)
            }
            _ => None,
        }
    }

    fn admit_settings_power(&mut self,source:SettingsPowerSource,visit:u64,owner:SteamId,login_epoch:u64,frame:u64,settings:bool)->bool{
        if self.view!=View::Main||self.closing.is_some()||self.navigated{return false;}
        let Some(origin)=SettingsPowerOrigin::admit(source,visit,owner,login_epoch,frame,self.opened,settings)else{return false;};
        self.set_view(View::Power);
        self.parent_focus=origin.focus;
        self.settings_power_origin=Some(origin);
        // Opener A/touch release must not become a host action.
        self.wait_pointer_up=true;
        self.cancelled=true;
        true
    }

    fn retire_power_review(&mut self){
        self.scoped_power.revoke();
        if matches!(self.view,View::ConfirmSystem(_)){self.leave_to_parent();}
        self.focus.current=Some(self.view.default_item());
        self.power_focus_touched=true;
        self.pad_target=None;self.key_down=None;self.key_requested=false;
        self.press=false;self.dir=None;self.wait_pointer_up=true;self.cancelled=true;
    }

    /// Reduce the current view to its parent and the row that opened it.
    /// Running-game Exit and host Power use independent confirmation origins.
    fn leave_to_parent(&mut self) -> bool {
        if self.view==View::Power && self.settings_power_origin.is_some(){
            self.scoped_power.revoke();
            self.reviewed=None;self.review_identity=None;
            self.cancel_native_pad();
            self.pad_target=None;self.key_down=None;self.key_requested=false;self.press=false;self.dir=None;
            self.wait_pointer_up=true;
            self.closing=Some(self.opened);self.cancelled=true;
            return true;
        }
        if matches!(self.view, View::RunningRecording(_)) && self.running_recorder.review.take().is_some() {
            self.running_recorder.button = 0; return true;
        }
        if matches!(self.view, View::RunningNotes(_))
            && let Some(notes) = self.running_notes.as_mut()
            && notes.dirty()
        {
            notes.discard_review = !notes.discard_review;
            notes.button = 0;
            return true;
        }
        if self.stop_review.is_some_and(|r| r.from_detail || r.force_quit.is_some()) {
            // Detail and physical shortcut reviews return directly to their
            // actual original page/focus, never to an invented RunningGame.
            self.retire_stop_review();
            self.reviewed = None;
            self.cancel_native_pad();
            self.key_down = None;
            self.key_requested = false;
            self.dir = None;
            self.cancelled = true;
            self.closing = Some(self.opened);
            return true;
        }
        let Some(default_parent) = self.view.parent() else { return false };
        // The departing Power view (including its confirmation/status children)
        // still owns every edge until the restored parent has its own paint.
        // Capture before set_view changes the source. This also covers actual
        // Cancel buttons and focus retirement without touching host actions.
        let wait_for_parent_draw = matches!(self.view, View::ConfirmStop(_))
            || self.view.is_in_power_tree();
        let (parent, restore) = match self.view {
            View::RunningRecording(_) => (default_parent, Some(menu_id("running-recording"))),
            View::RunningNotes(_) => (default_parent, Some(menu_id("running-notes"))),
            View::RunningGame(_) => (default_parent, Some(steam_ui::main_menu::running_game_item_id())),
            View::RunningShortcut(identity) => (default_parent, Some(steam_ui::main_menu::running_shortcut_item_id(identity))),
            View::ConfirmStop(id) if self.stop_from_running_menu => {
                (View::RunningGame(id), Some(menu_id("stop")))
            }
            // The other drawer-owned Stop entry is the Main Stop row.
            // Detail and chord-owned sources already return directly above.
            View::ConfirmStop(_) if self.stop_review.is_some() => (default_parent, Some(menu_id("stop"))),
            View::ConfirmSystem(action) => {
                let parent = if self.steam_power_origin == SteamPowerOrigin::InlineConfirmation {
                    View::Power
                } else {
                    default_parent
                };
                (parent, Some(power_row_id(action)))
            }
            View::SystemPower => {
                let row = match self.steam_power_origin {
                    SteamPowerOrigin::Status(action) => power_row_id(action),
                    // The AuroraDefault parent has a System power entry.
                    _ => menu_id("system"),
                };
                (default_parent, Some(row))
            }
            // Only a Power page opened by the Main action has an opener.
            View::Power => (default_parent, self.main_power_opener),
            View::ConfirmClient { .. } | View::ConfirmDesktop | View::ConfirmSignOut | View::ConfirmQuit | View::ConfirmLeave { from_power: true } => {
                (default_parent, self.power_opener)
            }
            _ => (default_parent, None),
        };
        let parent_sleep_readout = match (self.view, self.steam_power_origin, parent) {
            (View::SystemPower, SteamPowerOrigin::Status(PowerAction::Sleep), View::Power) =>
                self.parent_sleep_readout.filter(|readout| !readout.returned),
            _ => None,
        };
        self.set_view(parent);
        self.parent_sleep_readout = parent_sleep_readout.map(|readout| ParentSleepReadout {
            returned: true, ..readout
        });
        if let Some(id) = restore {
            self.power_focus_touched = parent == View::Power;
            self.focus.current = Some(id);
        }
        if wait_for_parent_draw { self.fence_after_back(true); }
        true
    }

    // Called by the owning native drawer, not the bridge. The physical
    // ConfirmHold producer already proves the *same* controller and edge.
    // Preserve its original Instant and the drawer's generation at intake;
    // never substitute time spent waiting for a UI render.
    fn native_confirm_target(&self) -> Option<Id> {
        if self.closing.is_some() || self.cancelled || self.wait_pointer_up { return None; }
        if let Some(id) = self.confirm_control_id() {
            if self.stop_waits_for_presentation() { return None; }
            return (self.focus.current == Some(id) && self.reviewed.is_some()).then_some(id);
        }
        if matches!(self.view, View::RunningRecording(_)) && self.running_recorder.button == 1 {
            let (scope, choice, opened, _) = self.running_recorder.review.as_ref()?;
            return Some(Id::unique(("native-recording-confirm", scope.account, scope.app_id,
                scope.session, &scope.output, *choice as u8, *opened)));
        }
        None
    }

    pub(super) fn native_pad_blocks_press(&self) -> bool {
        // Even an unreviewed/redrawn confirmation row is dangerous. Its raw
        // A press must never be treated as ordinary navigation.
        self.guide_pin_fence.is_some() || self.on_confirm() || (matches!(self.view, View::RunningRecording(_))
            && self.running_recorder.review.is_some() && self.running_recorder.button == 1)
            || self.native_pad_hold.is_some() || self.native_pad_poisoned
    }

    pub(super) fn cancel_native_pad(&mut self) {
        self.native_footer_select = None;
        self.stop_pad_confirm = None;
        self.stop_pad_presentation = None;
        // Invalidation while held requires neutrality before a new down;
        // retain no target and clear any already accepted queued activation.
        self.native_pad_poisoned |= self.native_pad_hold.take().is_some();
        self.pad_target = None;
        self.press = false;
    }

    pub(super) fn native_pad_edge(
        &mut self, down: bool, producer_start: Option<std::time::Instant>, received_at: std::time::Instant,
        drawer_instance: u64, owner: u64, app_id: u32, playing_revision: u64,
    ) -> bool {
        if let Some(fence) = &mut self.guide_pin_fence {
            fence.observe_confirm(down);
            return false;
        }
        // The native drawer receives physical edges outside the paint pass.
        // A down before disclosure, or across a lost and repainted disclosure,
        // must never become a fresh confirmation on release.
        let stop_presentation = self.stop_review.and_then(|review| {
            let scope = review.scope;
            (self.view == View::ConfirmStop(scope.app)
                && (scope.owner, scope.app, scope.playing_revision) == (owner, app_id, playing_revision))
                .then_some((scope, review.presented?))
        });
        let identity = |start, target| NativePadHold {
            start, drawer: drawer_instance, owner, app: app_id, launch: playing_revision, target,
            stop_presentation,
        };
        self.stop_pad_confirm = None;
        if down {
            if self.native_pad_hold.take().is_some() || self.native_pad_poisoned {
                self.native_pad_poisoned = true;
                return false;
            }
            if let Some(target) = self.native_confirm_target() {
                if matches!(self.view, View::ConfirmStop(_)) && stop_presentation.is_none() {
                    self.native_pad_poisoned = true;
                    return false;
                }
                let Some(start) = producer_start.filter(|&s| s <= received_at) else {
                    self.native_pad_poisoned = true; return false;
                };
                if drawer_instance == 0 || owner == 0 || app_id == 0 {
                    self.native_pad_poisoned = true; return false;
                }
                self.native_pad_hold = Some(identity(start, target));
                // Never activate on down, even at 0ms. Navigation Press::A
                // is delivered separately for non-confirmation controls.
            }
            return false;
        }
        let held = self.native_pad_hold.take();
        let poisoned = std::mem::take(&mut self.native_pad_poisoned);
        if poisoned { return false; }
        let (Some(held), Some(start), Some(target)) = (held, producer_start, self.native_confirm_target()) else { return false };
        if held != identity(start, target) { return false; }
        let accepted = received_at.checked_duration_since(start)
            .is_some_and(|d| d <= std::time::Duration::from_millis(650));
        if accepted { self.stop_pad_confirm = stop_presentation; }
        accepted
    }

    fn stop_information(&self) -> bool {
        matches!(self.view, View::ConfirmStop(_))
            && self.stop_review.is_some_and(|r| r.route.information().is_some())
    }

    fn confirm_control_id(&self) -> Option<Id> {
        // A formerly destructive Stop widget and an informational Back must
        // never share a retained keyboard, pad, or pointer target.
        if self.stop_information() { Some(menu_id("stop-information-back")) }
        else { self.view.confirm_id() }
    }

    fn on_confirm(&self) -> bool {
        self.confirm_control_id().is_some_and(|id| self.focus.current == Some(id))
    }

    // The launcher receives a second, owner-checked release from ConfirmHold.
    // Never turn the initial down edge into a destructive action.
    pub(super) fn capture_pad(&mut self, press: Press) -> bool {
        if press == Press::A && let Some(fence) = &mut self.guide_pin_fence {
            fence.observe_confirm(true);
            return true;
        }
        self.pad_target = None;
        self.stop_pad_presentation = None;
        self.stop_pad_confirm = None;
        if press != Press::A || !self.on_confirm() {
            return false;
        }
        if self.reviewed.is_some() && !self.cancelled && self.closing.is_none()
            && !self.stop_waits_for_presentation() {
            self.pad_target = self.focus.current;
            self.stop_pad_presentation = self.stop_review.and_then(|review| review.presentation());
        }
        true
    }

    pub(super) fn release_pad(&mut self, elapsed: Option<std::time::Duration>) -> bool {
        if let Some(fence) = &mut self.guide_pin_fence {
            fence.observe_confirm(false);
            return false;
        }
        let held = self.stop_pad_presentation.take();
        let current = self.stop_review.and_then(|review| review.presentation());
        let accepted = self.pad_target.take().is_some_and(|id| Some(id) == self.focus.current)
            && self.on_confirm()
            && !self.stop_waits_for_presentation()
            && (self.stop_review.is_none() || (held.is_some() && held == current))
            && elapsed.is_some_and(|d| d <= std::time::Duration::from_millis(650));
        self.stop_pad_confirm = if accepted { held } else { None };
        accepted
    }

    fn is_force_quit(&self) -> bool {
        self.stop_review.is_some_and(|r| r.force_quit.is_some())
    }

    fn stop_waits_for_presentation(&self) -> bool {
        self.stop_review.is_some_and(|r| self.wait_pointer_up || r.presented.is_none())
    }

    pub(super) fn revoke_force_quit(&mut self) -> bool {
        if !self.is_force_quit() { return false; }
        // A lost device/generation is not a Back at the same old page.
        self.navigated = true;
        self.parent_focus = None;
        self.blur();
        true
    }

    fn retire_stale_stop_review(&mut self, scope_current: bool, route_current: bool) {
        if scope_current && route_current { return; }
        if self.is_force_quit() {
            self.revoke_force_quit();
        } else if !scope_current && !self.stop_review.is_some_and(|r| r.from_detail) {
            // The old running card no longer owns a Stop row. Do not
            // restore that opener onto a same-AppId replacement.
            self.set_view(View::Main);
            self.fence_after_back(true);
        } else {
            if !scope_current {
                // A vanished/replaced detail game no longer owns its old
                // Stop opener, even when the next game has the same AppId.
                self.parent_focus = None;
            }
            self.blur();
        }
    }

    fn keyboard(&mut self, now: f64, events: &[egui::Event]) {
        if self.guide_pin_fence.is_some() {
            return;
        }
        let requested = std::mem::take(&mut self.key_requested);
        if !self.on_confirm() || self.dir.is_some() || self.cancelled || self.stop_waits_for_presentation() {
            self.key_down = None;
            return;
        }
        // input::keyboard consumes mapped key presses. Match against the
        // original events so Enter cannot release a held Space or vice versa.
        let mut accept = false;
        for event in events {
            let egui::Event::Key { key, pressed, repeat, modifiers, .. } = *event else { continue };
            if !matches!(key, egui::Key::Enter | egui::Key::Space) {
                continue;
            }
            if repeat || modifiers.any() || (pressed && (self.key_down.is_some() || accept || !requested)) {
                self.key_down = None;
                return;
            }
            if pressed {
                self.key_down = Some((key, now));
            } else if let Some((original, start)) = self.key_down.take() {
                accept = key == original && (0.0..=0.65).contains(&(now - start));
            }
        }
        self.press |= accept;
    }

    fn retire_stale_guide_power_scope(&mut self, live: Option<steam_ui::main_menu::MainMenuScope>) -> bool {
        if self.guide_power_scope.is_none() || self.guide_power_scope == live {
            return false;
        }
        self.guide_power_scope = None;
        self.invalidate_power_return();
        self.main_power_opener = None;
        self.cancel_native_pad();
        let _ = self.scroll.cancel_drawer_gesture();
        self.key_down = None;
        self.key_requested = false;
        self.dir = None;
        self.stick = 0.0;
        self.wait_pointer_up = true;
        self.cancelled = true;
        true
    }

    // An admitted Cancel row is navigation, never a system/client intent.
    // Only the actual current Guide opener reduces the layer; direct and
    // in-game Power popups retain their previous dismissal behavior.
    fn explicit_steam_power_cancel(
        &mut self, live: Option<steam_ui::main_menu::MainMenuScope>, admitted: bool, now: f64,
    ) -> bool {
        if !admitted || self.view != View::Power || self.cancelled || self.closing.is_some() {
            return false;
        }
        if self.retire_stale_guide_power_scope(live) {
            return false;
        }
        if self.guide_power_scope.is_some() && self.guide_power_scope == live
            && self.settings_power_origin.is_none()
            && self.main_power_opener == Some(menu_id("power"))
        {
            self.cancel_native_pad();
            if self.leave_to_parent() {
                // Use the existing post-Back frame fence: an old touch-up,
                // A or another Back edge cannot activate the restored Guide.
                self.fence_after_back(true);
                return true;
            }
        }
        self.dismiss_outside(now)
    }

    // A Back event may have already changed the view in this draw.
    fn dismiss_outside(&mut self, now: f64) -> bool {
        if self.cancelled || self.closing.is_some() {
            return false;
        }
        self.cancelled = true;
        // Outside clicks close the drawer from the top-level pages; a
        // confirmation or the system submenu only steps back one layer.
        if matches!(self.view, View::Main | View::RunningGame(_) | View::RunningShortcut(_) | View::Power | View::SystemPower) {
            self.closing = Some(now);
        } else {
            self.leave_to_parent();
        }
        true
    }

    pub(super) fn ask_leave(&mut self) {
        self.set_view(View::ConfirmLeave { from_power: false });
    }

    pub(super) fn blur(&mut self) {
        self.invalidate_power_return();
        if self.view.confirm_id().is_some() {
            self.leave_to_parent();
        } else {
            // Safe default on focus loss outside a prompt (unchanged).
            self.set_view(self.view);
        }
        self.cancelled = true;
    }

    // One draw separates a new prompt from confirmation. No idle timer.
    fn review(&mut self, state: &Review, in_game: bool) -> bool {
        if self.closing.is_some() || self.view.confirm_id().is_none() {
            return false;
        }
        let invalid = match self.view {
            View::ConfirmStop(id) => state.playing != Some(id),
            View::ConfirmClient { .. } => in_game || state.account == 0 || state.playing.is_some(),
            View::ConfirmSystem(action) => {
                in_game
                    || state.power.is_none_or(|power| {
                        power.action != action
                            || !power.availability.is_some_and(Availability::is_available)
                    })
            }
            _ => in_game,
        };
        if invalid || self.reviewed.as_ref().is_some_and(|old|
            old.account != state.account || old.playing != state.playing || old.power != state.power
                || old.playing_revision != state.playing_revision)
        {
            self.blur();
            return false;
        }
        if let Some(old) = &self.reviewed {
            let unchanged = match (&old.download_consent, &state.download_consent) {
                (Some(before), Some(live)) => before.recheck(live, || {
                    if let Some(g) = &mut self.desktop_switch { g.modal.cancel(); }
                }),
                (None, None) => true,
                _ => false,
            };
            // A continuity change alters the warning even if the same transfer
            // is still present. Reuse the existing re-review and input fence.
            if unchanged && old.download_continuity == state.download_continuity {
                return true;
            }
            if matches!(self.view,View::ConfirmSystem(_)) && self.scoped_power.0.is_some(){
                self.retire_power_review();
                return false;
            }
            // The account, game and power capability still match. Reopen just this
            // question on Cancel; clear all old controller/keyboard activation.
            let view = self.view;
            let origin = self.steam_power_origin;
            let guard = self.desktop_switch.take();
            self.blur();
            self.set_view(view);
            self.steam_power_origin = origin;
            self.wait_pointer_up = true;
            self.desktop_switch = guard.zip(state.download_consent.as_ref()).map(|(mut g, live)| {
                // Preserve the originally reviewed target and game generation.
                g.download_consent = live.clone();
                g.modal = ConfirmModal::open(DestructiveAction::SwitchDesktop);
                g
            });
            return false;
        }
        self.reviewed = Some(state.clone());
        false
    }

    /// Called only after the shared confirmation/review gates accepted Stop.
    /// Native dispatch leaves an authority-free readback on screen until
    /// actor admission/refusal or the genuine game lifecycle ends.
    fn confirmed_stop(&mut self, id: AppId, state: &client::State, now: f64, ready: bool) -> Option<Command> {
        if !ready || self.closing.is_some() || self.view != View::ConfirmStop(id)
            || state.playing != Some(id)
            || !self.reviewed.as_ref().is_some_and(|r| r.account == state.steam_id
                && r.playing == Some(id) && r.playing_revision == state.playing_revision)
        {
            return None;
        }
        let command = self.stop_review.as_mut()?.route.consume_command(state, id)?;
        if matches!(&command, Command::StopGameReviewed { .. } | Command::ForceExitReviewed { .. }) {
            if let Some(review) = &mut self.stop_review {
                // Shared reviewed dispatch has already consumed the original
                // ticket. Only a real actor/game receipt may advance status.
                review.presented = None;
            }
            self.cancel_native_pad();
            self.focus.current = Some(menu_id("cancel"));
            self.focus.by_pointer = false;
            self.focus.take_press();
            self.scroll = Scroller::default();
            self.fence_after_back(true);
        } else {
            self.closing = Some(now);
            self.retire_stop_review();
            self.reviewed = None;
        }
        self.pad_target = None;
        self.key_down = None;
        self.key_requested = false;
        self.press = false;
        Some(command)
    }

    fn pointer_quarantined(&mut self, primary_down: bool, released: bool) -> bool {
        self.wait_pointer_up &= primary_down || released;
        self.wait_pointer_up
    }

    // Both skins converge here after rendering, immediately before dispatch.
    fn permits_dispatch(&mut self, expected: View, state: &client::State, power: &PowerStatus, in_game: bool) -> bool {
        if self.view != expected || self.reviewed.is_none() || self.cancelled || self.wait_pointer_up {
            self.blur();
            return false;
        }
        let (live, _) = review_snapshot(expected, state, power);
        self.review(&live, in_game)
    }

    fn take_frame_cancellation(&mut self) -> bool {
        self.running_back_wait_for_draw = false;
        std::mem::take(&mut self.cancelled)
    }

    fn fence_after_back(&mut self, wait_for_draw: bool) {
        self.cancelled = true;
        if wait_for_draw {
            self.running_back_wait_for_draw = true;
            self.wait_pointer_up = true;
        }
    }

    fn take_navigation(&mut self, active: bool) -> (Option<Dir>, bool) {
        self.stop_pad_confirm = None;
        let dir = self.dir.take().filter(|_| active);
        // A separate input() call can still belong to the same rendered frame.
        let press = std::mem::take(&mut self.press) && active && dir.is_none();
        (dir, press)
    }

    // A footer is a pointer source, not a synthetic pad release or keyboard key.
    // Scope also fences held contacts across a same-route reopen or replaced focus.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn native_guide_footer_scope(&self) -> Option<Id> {
        if !self.native_footer_ready || self.parent_retired || self.closing.is_some() || self.guide_pin_fence.is_some() || self.cancelled
            || self.running_back_wait_for_draw || self.wait_pointer_up { return None; }
        Some(Id::new((self.native_footer_visit, self.opened.to_bits(), std::mem::discriminant(&self.view),
            self.focus.current, self.scroll.pos.to_bits(), self.scroll.target.to_bits(), self.main_menu_selection.native_footer_epoch)))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn native_guide_footer_selectable(&self) -> bool {
        self.ordinary_launcher_chrome() && !self.native_pad_blocks_press()
            && self.native_guide_footer_scope().is_some()
            && self.focus.current.is_some_and(|id| self.main_menu_selection.native_footer_row_available(id))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn input_native_guide_footer(&mut self, scope: Id, edge: Press, now: f64,
        policy: super::nav_sound::PlaybackPolicy) -> bool {
        if self.native_guide_footer_scope() != Some(scope) { return false; }
        match edge {
            Press::A if self.native_guide_footer_selectable() && self.dir.is_none() && !self.press => {
                // Not a button on the physical device. The actual renderer still owns
                // current row visibility, settled geometry and final action admission.
                self.native_footer_select = self.focus.current;
                true
            }
            Press::B | Press::Guide => {
                self.press = false;
                self.dir = None;
                self.pad_target = None;
                self.key_down = None;
                self.key_requested = false;
                self.finish_native_menu_back(now, policy.with_local_enabled(self.nav_sounds));
                true
            }
            _ => false,
        }
    }

    fn finish_native_menu_back(&mut self, now: f64, policy: super::nav_sound::PlaybackPolicy) {
        let running = self.stop_from_running_menu || matches!(self.view, View::RunningGame(_)
            | View::RunningShortcut(_) | View::RunningNotes(_) | View::RunningRecording(_));
        self.cancel_native_pad();
        super::nav_sound::play_with_policy(super::nav_sound::Cue::Back, policy);
        if self.leave_to_parent() { self.fence_after_back(running); }
        else { self.closing = Some(now); }
    }

    pub(super) fn back_label(&self) -> &'static str {
        if self.view == View::Main { t!("Close") } else { t!("Back") }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn running_game_footer_hints(&self) -> [(Press, String); 2] {
        [(Press::A, t!("Select").into()), (Press::B, self.back_label().into())]
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn switched_window_revision(&self) -> Option<u64> {
        self.switched_window_revision
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn on_running_game_stack(&self) -> bool {
        matches!(self.view, View::RunningGame(_) | View::RunningNotes(_) | View::RunningRecording(_)) || self.stop_from_running_menu
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_steam_main(
        &mut self, ui: &mut Ui, screen: Rect, s: f32, extent: f32, now: f64,
        active: bool, is_ingame: bool, model: &steam_ui::main_menu::MainMenuModel,
        shortcut: Option<&steam_ui::main_menu::MainMenuRunningShortcut>,
        idle_grid: Option<steam_ui::main_menu::IdleLauncherGrid>,
        chrome_body: Option<Rect>,
        scope: steam_ui::main_menu::MainMenuScope,
        accessibility_high_contrast: bool,
    ) -> Option<steam_ui::main_menu::MainMenuTarget> {
        ui.input(|i| self.keyboard(now, &i.raw.events));
        let footer_row = self.native_footer_select.take().filter(|&id| is_ingame && active && extent == 1.0
            && self.focus.current == Some(id) && self.dir.is_none() && !self.press);
        let keyboard_only = std::mem::take(&mut self.press_keyboard_only);
        let (mut dir, mut press) = self.take_navigation(active);
        if press && keyboard_only {
            // The launcher adapter can map auto-repeat into Press::A. The
            // newly presented drawer must never spend a still-held Enter/Space.
            // Egui keeps normalized repeat flags in raw.events after consumption.
            press = ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
                egui::Event::Key { key: egui::Key::Enter | egui::Key::Space,
                    pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_logically(egui::Modifiers::NONE))));
        }
        let mut active = active;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let moved = dir.is_some();
        let shortcut = steam_ui::main_menu::active_running_shortcut(model.running_game.is_some(), shortcut);
        if self.view == View::Main
            && dir == Some(Dir::Right)
            && (model.running_game.is_some() && self.focus.current == Some(steam_ui::main_menu::running_game_item_id())
                || shortcut.is_some_and(|item| self.focus.current == Some(steam_ui::main_menu::running_shortcut_item_id(item.identity))))
        {
            dir = None;
            press = true;
        } else if matches!(self.view, View::RunningGame(_) | View::RunningShortcut(_)) && dir == Some(Dir::Left) {
            if self.leave_to_parent() {
                // Like Back, Left consumes the right pane's frame. In
                // particular, an old scrim release must not close the newly
                // restored root, even though both panes share the scrim ID.
                self.fence_after_back(true);
                active = false;
                ui.ctx().request_repaint();
            }
            dir = None;
        }
        self.main_menu_selection.native_footer_row = footer_row;
        self.focus.begin_drawer(ui, dir, press, |_| false, true);
        let stick = std::mem::take(&mut self.stick) * 44.0 * s;
        let stick_input = std::mem::take(&mut self.main_menu_stick_input);
        let (target, outside) = steam_ui::main_menu::draw_with_shortcut(
            &mut self.focus, &mut self.scroll, &mut self.main_menu_selection, scope,
            ui, screen, s, extent, stick, stick_input, active, is_ingame,
            matches!(self.view, View::RunningGame(_) | View::RunningShortcut(_)),
            model, shortcut, idle_grid, chrome_body, accessibility_high_contrast,
        );
        // A draw that did not visit RowAdmission must not replay this pointer edge later.
        self.main_menu_selection.native_footer_row = None;
        if active && outside && self.dismiss_outside(now) {
            ui.ctx().request_repaint();
            return None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let target = target.filter(|choice| {
            use steam_ui::main_menu::MainMenuTarget::{Guides, GuidesUnavailable};
            !moved || !matches!(choice, Guides(..) | GuidesUnavailable(..))
        });
        target
    }

    #[allow(dead_code)] // Only the not-yet-migrated Odin consumer may use the silent fallback.
    pub fn input(&mut self, presses: &[(Press, bool)], now: f64) -> Outcome {
        self.input_for_frame(presses, now, super::nav_sound::PlaybackPolicy::SILENT)
    }

    pub(super) fn input_for_frame(
        &mut self, presses: &[(Press, bool)], now: f64, policy: super::nav_sound::PlaybackPolicy,
    ) -> Outcome {
        self.input_with_guide_exit(presses, now, true, policy)
    }

    #[cfg(test)]
    fn input_steam_launcher(&mut self, presses: &[(Press, bool)], now: f64) {
        self.input_steam_launcher_for_frame(presses, now, super::nav_sound::PlaybackPolicy::SILENT);
    }

    pub(super) fn input_steam_launcher_for_frame(
        &mut self, presses: &[(Press, bool)], now: f64, policy: super::nav_sound::PlaybackPolicy,
    ) {
        // STEAM is Back on this launcher drawer. Steam+X is a different
        // event (ToggleOsk) and this menu owns no text target.
        if presses.iter().any(|(p, _)| *p == Press::ToggleOsk) {
            // Some input backends report Guide release as well as the decoded Guide+X
            // chord in one batch. A chord without a text target is not drawer Back.
            let filtered: Vec<_> = presses.iter().copied()
                .filter(|(p, _)| !matches!(p, Press::ToggleOsk | Press::Guide)).collect();
            let _ = self.input_with_guide_exit(&filtered, now, false, policy);
        } else {
            let _ = self.input_with_guide_exit(presses, now, false, policy);
        }
    }

    fn input_with_guide_exit(
        &mut self, presses: &[(Press, bool)], now: f64, guide_exit: bool,
        policy: super::nav_sound::PlaybackPolicy,
    ) -> Outcome {
        if let Some(fence) = &mut self.guide_pin_fence {
            fence.saw_pad |= !presses.is_empty();
            return Outcome::None;
        }
        let policy = policy.with_local_enabled(self.nav_sounds);
        // The native drawer can deliver Guide (mapped to Back), B and other
        // edges as separate calls before the same paint. The restored parent
        // does not own any of those edges until it has its own draw.
        if self.closing.is_some() || self.running_back_wait_for_draw {
            return Outcome::None;
        }
        let running = self.stop_from_running_menu || matches!(self.view,
            View::RunningGame(_) | View::RunningShortcut(_) | View::RunningNotes(_) | View::RunningRecording(_));
        // Cancel owns a mixed batch even if A precedes B in the producer list.
        if self.view.confirm_id().is_some()
            && presses.iter().any(|(p, _)| matches!(p, Press::B | Press::Guide | Press::Start))
        {
            self.press = false;
            self.dir = None;
            self.pad_target = None;
            self.key_down = None;
            self.key_requested = false;
            self.leave_to_parent();
            self.fence_after_back(running);
            super::nav_sound::play_with_policy(super::nav_sound::Cue::Back, policy);
            return Outcome::None;
        }
        for (p, keyboard) in presses {
            match p {
                Press::Move(d) => {
                    self.cancel_native_pad();
                    self.pad_target = None;
                    self.key_down = None;
                    self.dir = Some(*d);
                }
                Press::A if *keyboard && self.on_confirm() => {
                    self.key_requested = true;
                }
                Press::A => {
                    // A non-keyboard confirm must be a new producer-owned
                    // accepted release, not a raw Press or pre-prompt edge.
                    let accepted = self.stop_pad_confirm.take();
                    if self.stop_review.is_none() || !self.on_confirm()
                        || (accepted.is_some() && accepted == self.stop_review.and_then(|r| r.presentation())) {
                        self.press_keyboard_only = *keyboard && (!self.press || self.press_keyboard_only);
                        self.press = true;
                    }
                }
                Press::Scroll(delta) => {
                    self.stick += f32::from(*delta);
                    self.main_menu_stick_input |= *delta != 0;
                }
                Press::Guide if guide_exit && self.view == View::Main && !self.cancelled
                    && !presses.iter().any(|(key, _)| matches!(key, Press::B | Press::Start)) => {
                    super::nav_sound::play_with_policy(super::nav_sound::Cue::Back, policy);
                    return Outcome::LeaveBigPicture;
                }
                Press::B | Press::Guide | Press::Start => {
                    self.finish_native_menu_back(now, policy);
                    return Outcome::None;
                }
                _ => {}
            }
        }
        Outcome::None
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RunningGuidesIdentity {
    owner: SteamId,
    login: u64,
    generation: u64,
    app: AppId,
    playing_revision: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl RunningGuidesIdentity {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn current(state: &client::State, app: AppId) -> Option<Self> {
        Self::classify(state, app, crate::builtin::hub::native_reader_owner(state)).ok()
    }

    fn card(self) -> RunningCardScope {
        RunningCardScope { owner: self.owner, login: self.login, app: self.app, revision: self.playing_revision }
    }

    fn return_card_current(self, state: &client::State) -> bool {
        state.phase == client::state::Phase::LoggedIn && state.launching.is_none()
            && RunningCardScope::current(state, self.app) == Some(self.card())
    }

    #[cfg(test)]
    fn observed(state: &client::State, app: AppId, receipt: (SteamId, u64)) -> Option<Self> {
        Self::classify(state, app, Some(receipt)).ok()
    }

    fn classify(
        state: &client::State, app: AppId, receipt: Option<(SteamId, u64)>,
    ) -> Result<Self, steam_ui::main_menu::RunningGuidesBlock> {
        use steam_ui::main_menu::RunningGuidesBlock as Block;
        if app == 0 || state.phase != client::state::Phase::LoggedIn || state.steam_id == 0
            || state.launch_epoch == 0 || state.playing != Some(app)
            || state.playing_revision == 0 || state.launching.is_some()
        {
            return Err(Block::Session);
        }
        match state.link {
            client::Link::Offline => return Err(Block::Offline),
            client::Link::Reconnecting { .. } => return Err(Block::Reconnecting),
            client::Link::Online => {}
        }
        let (owner, generation) = receipt
            .filter(|&(owner, generation)| owner == state.steam_id && generation != 0)
            .ok_or(Block::Session)?;
        Ok(Self {
            owner, login: state.launch_epoch, generation, app, playing_revision: state.playing_revision,
        })
    }
}

/// Minted by the actually visible RunningGame menu, never from a page argument.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RunningGuidesOrigin {
    session: RunningGuidesIdentity,
    viewport: egui::ViewportId,
    surface: super::PictureSurface,
    page_epoch: u64,
    stack_depth: usize,
    menu_opened: u64,
    parent_focus: Option<Id>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl RunningGuidesOrigin {
    pub(super) fn app(self) -> AppId { self.session.app }

    pub(super) fn generation(self) -> u64 { self.session.generation }

    pub(super) fn input_visible(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
        bp.active && is_steam_skin(ui.ctx()) && !f.app.demo && !f.app.exiting
            && f.app.overlay.ingame.is_none() && !bp.chat_input_blocked
            && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.osk_open()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.launch_dialog && !bp.launch_modal_owns_input() && !bp.guide_chord_sheet
            && bp.quick_access.is_none() && bp.shortcut_picker.is_none()
            && ui.is_visible() && ui.is_enabled() && ui.clip_rect().is_positive()
            && super::handoff::focused(ui.ctx())
            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
    }

    pub(super) fn source_current(self, bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
        Self::input_visible(bp, ui, f)
            && self.session_current(ui, f)
            && bp.surface == self.surface && bp.page_focus_epoch == self.page_epoch
            && bp.stack.len() == self.stack_depth
    }

    fn session_current(self, ui: &Ui, f: &Frame) -> bool {
        ui.ctx().viewport_id() == self.viewport
            && RunningGuidesIdentity::current(&f.app.state, self.app()) == Some(self.session)
    }

    /// Return-only scope deliberately excludes reader receipt/generation but
    /// still requires the exact signed running card. It cannot authorize data.
    pub(super) fn return_current(self, bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
        let state = &f.app.state;
        if !self.session.return_card_current(state) || ui.ctx().viewport_id() != self.viewport { return false; }
        let surface = match self.surface {
            super::PictureSurface::Drawer => super::PictureSurface::Pages,
            other => other,
        };
        bp.surface == surface && bp.page_focus_epoch == self.page_epoch.wrapping_add(1)
            && bp.stack.len() == self.stack_depth + 1
    }

    pub(super) fn reader_current(self, bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
        self.session_current(ui, f) && self.return_current(bp, ui, f)
    }

    fn restored_menu(self, now: f64) -> Menu {
        Menu::restored_running_card(now, self.session.card(), menu_id("running-guides"), self.parent_focus)
    }

    pub(super) fn restore(self, bp: &mut BigPicture, ui: &Ui, f: &Frame) {
        if !self.return_current(bp, ui, f) || !Self::input_visible(bp, ui, f) || bp.menu.is_some() {
            return;
        }
        bp.back(f.now);
        if bp.stack.len() != self.stack_depth {
            return;
        }
        bp.surface = self.surface;
        bp.menu = Some(self.restored_menu(f.now));
        bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenLeftMenu);
        ui.ctx().request_repaint();
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Menu {
    fn arm_running_guides(
        &mut self, bp: &BigPicture, ui: &Ui, f: &Frame,
        active: bool, pointer_down: bool, pointer_released: bool,
    ) -> Option<RunningGuidesOrigin> {
        if ui.ctx().current_pass_index() != 0 {
            // An egui replay is not another input sample or a lost lease.
            return None;
        }
        let current = match self.view {
            View::RunningGame(app) if active && self.running_card_current(&f.app.state, app)
                && RunningGuidesOrigin::input_visible(bp, ui, f) => {
                RunningGuidesIdentity::current(&f.app.state, app).map(|session| RunningGuidesOrigin {
                    session, viewport: ui.ctx().viewport_id(), surface: bp.surface,
                    page_epoch: bp.page_focus_epoch, stack_depth: bp.stack.len(),
                    menu_opened: self.opened.to_bits(), parent_focus: self.parent_focus,
                })
            }
            _ => None,
        };
        let frame = ui.ctx().cumulative_frame_nr();
        let previous = std::mem::replace(&mut self.running_guides_origin, current.map(|o| (o, frame)));
        let stable = current.is_some() && previous.is_some_and(|(old, frame_before)| {
            Some(old) == current && frame == frame_before.wrapping_add(1)
        });
        if !stable {
            self.running_guides_wait_up = true;
        }
        if self.running_guides_wait_up {
            self.running_guides_wait_up = pointer_down || pointer_released;
            return None;
        }
        current
    }
}

#[cfg(test)]
mod running_guides_identity_tests {
    use super::*;

    #[test]
    fn w52_running_entry_offline_revokes_reader_but_not_same_card_return() {
        use steam_ui::main_menu::RunningGuidesBlock as Block;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn; state.link = client::Link::Online;
        state.steam_id = 101; state.launch_epoch = 2; state.playing = Some(42);
        state.playing_revision = 17;
        let source = RunningGuidesIdentity::classify(&state, 42, Some((101, 9))).unwrap();
        assert_eq!(running_achievement_notice(&state, 42, false), None);
        for (link, reason) in [(client::Link::Offline, Block::Offline),
            (client::Link::Reconnecting { attempt: 1, retry_in: 3 }, Block::Reconnecting)] {
            state.link = link;
            assert_eq!(RunningGuidesIdentity::classify(&state, 42, Some((101, 9))), Err(reason));
            assert_eq!(running_achievement_notice(&state, 42, false), Some(reason));
            assert!(source.return_card_current(&state));
        }
        state.link = client::Link::Online;
        assert_eq!(RunningGuidesIdentity::classify(&state, 42, None), Err(Block::Session));
        assert!(source.return_card_current(&state));
        assert_eq!(running_achievement_notice(&state, 42, true), Some(Block::Session));
        state.playing_revision += 1;
        assert!(!source.return_card_current(&state));
        state.playing_revision -= 1; state.steam_id = 202;
        assert!(!source.return_card_current(&state));
        state.steam_id = 101; state.launch_epoch += 1;
        assert!(!source.return_card_current(&state));
    }

    #[test]
    fn w20_running_guides_retires_signed_scope_when_login_or_same_game_revision_changes() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 101;
        state.launch_epoch = 2;
        state.playing = Some(42);
        state.playing_revision = 17;
        let source = RunningGuidesIdentity::observed(&state, 42, (101, 9)).unwrap();
        assert!(RunningGuidesIdentity::observed(&state, 43, (101, 9)).is_none());
        assert!(RunningGuidesIdentity::observed(&state, 42, (202, 9)).is_none());
        assert!(RunningGuidesIdentity::observed(&state, 42, (101, 0)).is_none());
        assert_ne!(RunningGuidesIdentity::observed(&state, 42, (101, 10)), Some(source));
        // Model the menu restored by the reader's B path before its next paint.
        let mut returned = Menu::restored_running_card(1.0, source.card(), menu_id("running-guides"), Some(menu_id("home")));
        assert!(!returned.retire_stale_running_card(&state, true));
        assert_eq!(returned.view, View::RunningGame(42));
        assert_eq!(returned.focus.current, Some(menu_id("running-guides")));
        assert_eq!(returned.parent_focus, Some(menu_id("home")));
        assert!(returned.wait_pointer_up && returned.cancelled);
        state.playing_revision += 1;
        assert_ne!(RunningGuidesIdentity::observed(&state, 42, (101, 9)), Some(source));
        state.playing_revision -= 1;
        state.launch_epoch += 1;
        assert_ne!(RunningGuidesIdentity::observed(&state, 42, (101, 9)), Some(source));
        state.steam_id = 0;
        assert!(RunningGuidesIdentity::observed(&state, 42, (101, 9)).is_none());
    }
}

/// An exception only for the explicitly qualified Odin motion CTA. This
/// child ticket is never a general Settings authorization.
#[derive(Clone,Copy,Debug)]
struct OdinMotionSettingsChild {
    parent_visit:u64,
    child_visit:u64,
    generation:u64,
    wake:u64,
    started:f64,
    expires:f64,
}

impl OdinMotionSettingsChild {
    fn time_current(self,now:f64)->bool {
        now.is_finite() && now>=self.started && now<self.expires
    }
}

/// One-shot bookmark minted by the native AppRunning Controller row. Nested
/// Controller/Properties Back remains independent from this outer menu return.
#[derive(Clone,Debug)]
pub(super) struct RunningControllerOrigin {
    pub(super) app: AppId,
    owner: SteamId,
    login: u64,
    revision: u64,
    ui_epochs: (u64,u64),
    viewport: egui::ViewportId,
    surface: super::PictureSurface,
    source_tab: Tab,
    source_stack: Vec<Page>,
    source_visit: u64,
    parent_focus: Option<Id>,
    row: Id,
    scroll: (f32,f32),
    odin_settings:Option<OdinMotionSettingsChild>,
}

impl RunningControllerOrigin {
    fn capture(menu:&Menu,bp:&BigPicture,state:&client::State,ui_epochs:(u64,u64),
        viewport:egui::ViewportId,app:AppId,row:Id)->Option<Self> {
        let origin=Self {
            app,owner:state.steam_id,login:state.launch_epoch,revision:state.playing_revision,
            ui_epochs,viewport,surface:bp.surface,source_tab:bp.tab,source_stack:bp.stack.clone(),
            source_visit:bp.page_focus_epoch,parent_focus:menu.parent_focus,row,
            scroll:(menu.scroll.pos,menu.scroll.target),odin_settings:None,
        };
        (bp.active && bp.is_steam_skin() && menu.view==View::RunningGame(app)
            && menu.running_card_current(state, app)
            && menu.closing.is_none() && menu.focus.current==Some(row)
            && row==steam_ui::main_menu::main_menu_item_id("controller")
            && origin.scroll.0.is_finite() && origin.scroll.1.is_finite()
            && origin.scroll.0>=0.0 && origin.scroll.1>=0.0
            && origin.identity_current(state,ui_epochs,viewport)).then_some(origin)
    }
    fn identity_current(&self,state:&client::State,ui_epochs:(u64,u64),viewport:egui::ViewportId)->bool {
        self.owner!=0 && self.login!=0 && self.app!=0 && self.revision!=0
            && state.phase==client::state::Phase::LoggedIn
            && state.steam_id==self.owner && state.launch_epoch==self.login
            && state.playing==Some(self.app) && state.playing_revision==self.revision
            && state.launching.is_none()
            && state.game_exit_status(self.app) != client::GameExitStatus::Closing
            && ui_epochs==self.ui_epochs && viewport==self.viewport
    }
    fn child_surface(&self)->super::PictureSurface {
        if self.surface==super::PictureSurface::Drawer {super::PictureSurface::Pages} else {self.surface}
    }
    pub(super) fn next_in_scope(&self,page:&Page)->bool {
        match *page {
            Page::Controller(app) | Page::GameManage(app) | Page::GameLanguage(app)=>app==self.app,
            Page::ControllerCalibration(owner,app)=>owner==self.owner && app==self.app,
            #[cfg(target_os="linux")]
            Page::Compatibility(app)=>app==self.app,
            _=>false,
        }
    }
    fn base_edge_exists(&self,bp:&BigPicture)->bool {
        let depth=self.source_stack.len();
        bp.tab==self.source_tab && bp.surface==self.child_surface()
            && bp.stack.starts_with(&self.source_stack)
            && bp.stack.get(depth)==Some(&Page::Controller(self.app))
    }
    fn root_child_stack(&self,bp:&BigPicture)->bool {
        self.base_edge_exists(bp) && bp.stack.len()==self.source_stack.len()+1
    }
    fn odin_child_stack(&self,bp:&BigPicture)->bool {
        self.odin_settings.is_some_and(|ticket|
            self.base_edge_exists(bp) && bp.stack.len()==self.source_stack.len()+2
                && bp.page()==Page::Settings && bp.settings.is_section(super::settings::CONTROLLER)
                && bp.page_focus_epoch==ticket.child_visit)
    }
    pub(super) fn has_odin_settings(&self)->bool { self.odin_settings.is_some() }
    pub(super) fn allows_odin_settings_push(&self,bp:&BigPicture,page:&Page,now:f64)->bool {
        self.odin_settings.is_some_and(|ticket|
            *page==Page::Settings && self.root_child_stack(bp)
                && bp.page_focus_epoch==ticket.parent_visit
                && bp.settings.is_section(super::settings::CONTROLLER) && ticket.time_current(now))
    }
    fn odin_child_live(&self,bp:&BigPicture,now:f64,generation:Option<u64>,wake:u64)->bool {
        self.odin_child_stack(bp) && self.odin_settings.is_some_and(|ticket|
            ticket.time_current(now) && generation==Some(ticket.generation) && wake==ticket.wake)
    }
    fn edge_exists(&self,bp:&BigPicture)->bool {
        if self.odin_settings.is_some(){return self.odin_child_stack(bp);}
        let depth=self.source_stack.len();
        self.base_edge_exists(bp)
            && bp.stack[depth+1..].iter().all(|page|self.next_in_scope(page))
    }
    pub(super) fn root_child_current(&self,bp:&BigPicture)->bool {
        self.edge_exists(bp) && bp.stack.len()==self.source_stack.len()+1
    }
    pub(super) fn parent_is_current(&self,bp:&BigPicture)->bool {
        bp.tab==self.source_tab && bp.surface==self.child_surface() && bp.stack==self.source_stack
    }
    fn make_menu(&self,now:f64)->Menu {
        let scope = RunningCardScope { owner: self.owner, login: self.login, app: self.app, revision: self.revision };
        let mut menu = Menu::restored_running_card(now, scope, self.row, self.parent_focus);
        menu.scroll.pos = self.scroll.0;
        menu.scroll.target = self.scroll.1;
        menu
    }
    fn from_row(menu:&Menu,bp:&BigPicture,ui:&Ui,f:&Frame,app:AppId,active:bool)->Option<Self> {
        if !active || !running_controller_input_live(bp,f.app,ui.ctx())
            || !ui.is_enabled() || !ui.is_visible() || ui.ctx().current_pass_index()!=0
            || ui.ctx().will_discard() { return None; }
        let model=build_main_menu_model(bp,f.app,false,false);
        let running=model.running_game.as_ref().filter(|g|g.app_id==app)?;
        let row=steam_ui::main_menu::running_controller_row(running)?;
        Self::capture(menu,bp,&f.app.state,f.app.qam_identity_epochs(),ui.ctx().viewport_id(),app,row)
    }
}
fn running_controller_input_live(bp:&BigPicture,app:&super::SteamApp,ctx:&egui::Context)->bool {
    bp.active && bp.is_steam_skin() && !app.demo && !app.exiting
        && super::handoff::focused(ctx) && !bp.chat_input_blocked
        && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.launch_modal_owns_input() && !bp.guide_chord_sheet
        && bp.quick_access.is_none() && bp.shortcut_picker.is_none()
        && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
}

fn running_controller_return_authorized(bp:&BigPicture,focused:bool)->bool {
    bp.active && bp.is_steam_skin() && focused && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings)
}

#[derive(Clone, Copy)]
enum RunningDrawerChild {
    Details,
    RecordingSettings,
    #[cfg(target_os = "linux")]
    CurrentGameMedia,
    #[cfg(target_os = "linux")]
    RecordingMedia,
}

impl RunningDrawerChild {
    fn requires_live_capture_card(self) -> bool {
        match self {
            Self::RecordingSettings => true,
            #[cfg(target_os = "linux")]
            Self::RecordingMedia => true,
            _ => false,
        }
    }

    fn page(self, app: AppId) -> Page {
        match self {
            Self::Details => Page::Game(app),
            Self::RecordingSettings => Page::Settings,
            #[cfg(target_os = "linux")]
            Self::CurrentGameMedia | Self::RecordingMedia => Page::Media(app),
        }
    }

    fn source_view(self, app: AppId) -> View {
        match self {
            #[cfg(target_os = "linux")]
            Self::CurrentGameMedia => View::Main,
            _ => View::RunningGame(app),
        }
    }

    fn row(self, _scope: RunningCardScope) -> Id {
        match self {
            Self::Details => menu_id("game"),
            Self::RecordingSettings => menu_id("running-recording"),
            #[cfg(target_os = "linux")]
            Self::CurrentGameMedia => menu_id("media"),
            #[cfg(target_os = "linux")]
            Self::RecordingMedia => {
                menu_id("running-recording-media").with((_scope.owner, _scope.app, _scope.revision))
            }
        }
    }
}

/// Independent, presentation-only bookmark for the idle native Media row.
/// Unlike RunningDrawerReturn this owns no running-game/card authority.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
struct IdleMediaReturn {
    source: MenuParentScope,
    epochs: (u64, u64),
    last_frame: u64,
    tab: Tab,
    stack: Vec<Page>,
    parent_focus: Option<Id>,
    scroll: f32,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl IdleMediaReturn {
    fn key() -> Id {
        // One context bookmark lets a competing viewport retire it, rather
        // than leave an unobserved per-viewport ticket for a later ABA.
        Id::unique("idle-media-drawer-return")
    }

    fn observed_contiguously(&self, frame: u64) -> bool {
        frame.checked_sub(self.last_frame).is_some_and(|gap| gap <= 1)
    }

    fn child_surface(&self) -> super::PictureSurface {
        if self.source.surface == super::PictureSurface::Drawer {
            super::PictureSurface::Pages
        } else { self.source.surface }
    }

    fn child_current(&self, bp: &BigPicture) -> bool {
        bp.surface == self.child_surface() && bp.tab == self.tab
            && bp.page_focus_epoch == self.source.menu.page.wrapping_add(1)
            && bp.stack.len() == self.stack.len() + 1 && bp.stack.starts_with(&self.stack)
            && bp.stack.last() == Some(&Page::Media(0))
    }

    fn returned_to_source(&self, bp: &BigPicture) -> bool {
        bp.slide < 0.0 && bp.surface == self.child_surface() && bp.tab == self.tab
            && bp.page_focus_epoch == self.source.menu.page.wrapping_add(2) && bp.stack == self.stack
    }

    fn identity_current(&self, live: steam_ui::main_menu::MainMenuScope,
        epochs: (u64, u64), viewport: egui::ViewportId) -> bool {
        self.source.menu.owner != 0 && self.source.menu.login != 0
            && self.source.menu.account.is_some() && self.epochs == epochs
            && self.source.viewport == viewport
            && self.source.menu == steam_ui::main_menu::MainMenuScope {
                page: self.source.menu.page, ..live
            }
    }

    fn make_menu(&self, now: f64, parent: MenuParentScope) -> Menu {
        let mut menu = Menu::new(now);
        menu.parent_scope = Some(parent);
        menu.parent_focus = self.parent_focus;
        menu.focus.current = Some(menu_id("media"));
        menu.focus.by_pointer = false;
        // Geometry may have changed while Media owned the surface. Reveal the
        // same stable row using a sampled offset, not an old scroll target.
        menu.focus.moved = true;
        menu.scroll.pos = self.scroll;
        menu.scroll.target = self.scroll;
        menu.fence_after_back(true);
        menu
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn idle_media_input_live(bp: &BigPicture, app: &super::SteamApp, ctx: &egui::Context) -> bool {
    running_controller_input_live(bp, app, ctx) && !bp.in_game()
        && app.state.phase == client::state::Phase::LoggedIn
        && !app.state.playing.is_some_and(|id| id != 0) && app.state.launching.is_none()
        && !app.login.cancelling && app.login.signing_in.is_none()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn open_idle_media_drawer_child(menu: &Menu, bp: &mut BigPicture, ui: &Ui, f: &Frame, active: bool) -> bool {
    let ctx = ui.ctx();
    let key = IdleMediaReturn::key();
    // A new actual menu intent cannot reuse an earlier idle Media bookmark.
    ctx.data_mut(|data| data.remove::<IdleMediaReturn>(key));
    let source = menu_parent_scope(bp, f, ctx);
    let row = menu_id("media");
    if !active || menu.view != View::Main || menu.closing.is_some() || menu.navigated
        || menu.parent_retired || menu.parent_scope != Some(source)
        || menu.focus.current != Some(row) || !menu.main_menu_selection.root_focus_known(row)
        || !menu.scroll.pos.is_finite() || menu.scroll.pos < 0.0
        || source.menu.owner == 0 || source.menu.login == 0 || source.menu.account.is_none()
        || bp.page() == Page::Media(0) || !idle_media_input_live(bp, f.app, ctx)
        || !ui.is_enabled() || !ui.is_visible() || ctx.current_pass_index() != 0 || ctx.will_discard()
    { return false; }
    let origin = IdleMediaReturn {
        source, epochs: f.app.qam_identity_epochs(), last_frame: ctx.cumulative_frame_nr(),
        tab: bp.tab, stack: bp.stack.clone(),
        parent_focus: menu.parent_focus, scroll: menu.scroll.pos,
    };
    bp.open(Page::Media(0), f.now);
    if origin.child_current(bp) {
        ctx.data_mut(|data| data.insert_temp(key, origin));
    }
    ctx.request_repaint();
    true
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn sync_idle_media_drawer_return(bp: &mut BigPicture, app: &super::SteamApp,
    ctx: &egui::Context, now: f64) -> bool {
    let key = IdleMediaReturn::key();
    let Some(mut origin) = ctx.data(|data| data.get_temp::<IdleMediaReturn>(key)) else { return false; };
    let frame = ctx.cumulative_frame_nr();
    let live = main_menu_scope_for_app(bp, app);
    let valid = bp.menu.is_none() && idle_media_input_live(bp, app, ctx)
        && origin.observed_contiguously(frame)
        && origin.identity_current(live, app.qam_identity_epochs(), ctx.viewport_id());
    if valid && origin.child_current(bp) {
        origin.last_frame = frame;
        ctx.data_mut(|data| data.insert_temp(key, origin));
        return false;
    }
    if ctx.current_pass_index() != 0 || ctx.will_discard() {
        ctx.request_repaint();
        return false;
    }
    ctx.data_mut(|data| data.remove::<IdleMediaReturn>(key));
    if !valid || !origin.returned_to_source(bp) { return false; }
    let model = build_main_menu_model(bp, app, false, false);
    if model.running_game.is_some() || !steam_ui::main_menu::build_idle_menu_rows(&model)
        .iter().any(|row| row.id == menu_id("media"))
    { return false; }
    bp.surface = origin.source.surface;
    let parent = MenuParentScope { menu: main_menu_scope_for_app(bp, app),
        surface: bp.surface, viewport: ctx.viewport_id() };
    bp.focus.current = origin.parent_focus;
    bp.focus.by_pointer = false;
    bp.queued.clear();
    bp.handoff_tap = None;
    bp.menu = Some(origin.make_menu(now, parent));
    bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenLeftMenu);
    ctx.request_repaint();
    true
}

/// Direct child of a verified right-column row. Other navigation or another
/// drawer invalidates the bookmark; it is not a cross-page focus preference.
#[derive(Clone)]
struct RunningDrawerReturn {
    scope: RunningCardScope,
    epochs: (u64, u64),
    surface: super::PictureSurface,
    tab: Tab,
    stack: Vec<Page>,
    visit: u64,
    child: RunningDrawerChild,
    row: Id,
    parent_focus: Option<Id>,
    scroll: (f32, f32),
}

impl RunningDrawerReturn {
    fn key(ctx: &egui::Context) -> Id {
        Id::new(("running-drawer-child-return", ctx.viewport_id()))
    }

    fn child_surface(&self) -> super::PictureSurface {
        if self.surface == super::PictureSurface::Drawer { super::PictureSurface::Pages } else { self.surface }
    }

    fn child_current(&self, bp: &BigPicture) -> bool {
        bp.surface == self.child_surface()
            && bp.tab == self.tab && bp.page_focus_epoch == self.visit.wrapping_add(1)
            && bp.stack.len() == self.stack.len() + 1 && bp.stack.starts_with(&self.stack)
            && bp.stack.last() == Some(&self.child.page(self.scope.app))
    }

    fn returned_to_source(&self, bp: &BigPicture) -> bool {
        // Open/replace/Tab have their own direction and cannot consume this
        // ticket. A nested page or another visit already retires this snapshot.
        bp.slide < 0.0 && bp.surface == self.child_surface() && bp.tab == self.tab
            && bp.page_focus_epoch == self.visit.wrapping_add(2) && bp.stack == self.stack
    }

    fn signed_scope_current(&self, state: &client::State) -> bool {
        // Read-only game details remain available (and return to the same
        // signed card) during Launching and Closing. Capture controls do not.
        let current = match self.child {
            RunningDrawerChild::Details => RunningCardScope::signed(state, self.scope.app),
            #[cfg(target_os = "linux")]
            RunningDrawerChild::CurrentGameMedia => RunningCardScope::signed(state, self.scope.app)
                .filter(|_| state.launching.is_none()),
            _ => RunningCardScope::interactive(state, self.scope.app),
        };
        current == Some(self.scope)
    }

    fn recording_current(&self, bp: &BigPicture, state: &client::State, owner: Option<SteamId>) -> bool {
        self.signed_scope_current(state) && owner == Some(self.scope.owner)
            && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings)
    }

    fn open_recording_settings(&self, bp: &mut BigPicture, state: &client::State,
        owner: Option<SteamId>, now: f64) -> bool {
        if bp.recording_drawer_blocked() || !self.recording_current(bp, state, owner) {
            return false;
        }
        // Navigation only. The Settings surface independently owns the real
        // review/confirm/save controls, including sealed manual tickets when
        // the covered game's running capture scope is absent.
        bp.open_settings_at(super::settings::GAME_RECORDING, now);
        self.child_current(bp)
    }

    fn live_running_row(&self, rows: &[steam_ui::main_menu::MainMenuRow]) -> Option<Id> {
        rows.iter().find(|row| row.id == self.row)
            .or_else(|| rows.iter().find(|row| row.id == menu_id("running-recording")))
            .or_else(|| rows.first()).map(|row| row.id)
    }

    fn make_menu(&self, row: Id, now: f64) -> Menu {
        let mut menu = Menu::restored_running_card(now, self.scope, row, self.parent_focus);
        if self.child.source_view(self.scope.app) == View::Main {
            // Media started at the root left row. Do not open the right pane on return.
            menu.set_view(View::Main);
            menu.focus.current = Some(row);
        }
        if row == self.row {
            (menu.scroll.pos, menu.scroll.target) = self.scroll;
        }
        menu
    }
}

// After the normal live-row checks, reconfirming the exact running page closes
// only the drawer. Keep the taken Menu for its normal parent focus handoff.
fn close_reconfirmed_running_page(
    menu: &mut Menu, current: &Page, app: AppId, child: RunningDrawerChild, now: f64,
) -> bool {
    let closes_only = match child {
        RunningDrawerChild::Details => true,
        #[cfg(target_os = "linux")]
        RunningDrawerChild::CurrentGameMedia => true,
        _ => false,
    };
    if closes_only && *current == child.page(app) {
        menu.closing = Some(now);
        return true;
    }
    false
}

// Re-read the receipt at dispatch. A painted Saved row is neither a durable
// capability nor permission to follow a replacement account, game or launch.
#[cfg(target_os = "linux")]
fn running_saved_receipt_current(
    shown: crate::app::client_lifecycle::RecordingIdentity,
    live: Option<crate::app::client_lifecycle::RecordingIdentity>,
    recent: Option<crate::app::client_lifecycle::RecentRecordingState>,
) -> bool {
    live == Some(shown)
        && matches!(recent, Some(crate::app::client_lifecycle::RecentRecordingState::Saved { .. }))
}

// True means navigation already detached the taken Menu from its surface.
fn open_running_drawer_child(
    menu: &mut Menu, bp: &mut BigPicture, ui: &Ui, f: &Frame, app: AppId, child: RunningDrawerChild,
) -> bool {
    let source_view = child.source_view(app);
    let scope = if source_view == View::Main {
        RunningCardScope::current(&f.app.state, app)
    } else {
        menu.running_origin.filter(|_| menu.running_card_current(&f.app.state, app))
    };
    let Some(scope) = scope else { return false; };
    if child.requires_live_capture_card()
        && menu.running_controls_card(&f.app.state, app) != Some(scope)
    {
        return false;
    }
    if menu.view != source_view || menu.closing.is_some()
        || !running_controller_input_live(bp, f.app, ui.ctx())
        || !ui.is_enabled() || !ui.is_visible() || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
    {
        return false;
    }
    // Saved is a list destination, not a generic Media push or a replay ticket.
    // Decide only after the displayed right-hand card and its input are live.
    #[cfg(target_os = "linux")]
    let select_clips = |bp: &mut BigPicture| bp.media.select_running_saved_clips(
        &mut bp.focus, scope.owner, app, &f.app.local.steam_root, scope.login,
        bp.page_focus_epoch, f.app.recording_ui.media_revision(scope.owner, app),
    );
    #[cfg(target_os = "linux")]
    if matches!(child, RunningDrawerChild::RecordingMedia) && bp.page() == Page::Media(app) {
        if select_clips(bp) {
            // A different filter has no right to restore a row in the previous album.
            menu.parent_focus = None;
            bp.recording_fresh_a = false;
        }
        menu.closing = Some(f.now);
        ui.ctx().request_repaint();
        return false;
    }
    if close_reconfirmed_running_page(menu, &bp.page(), app, child, f.now) {
        // Do not erase an existing return bookmark or begin a fresh visit.
        return false;
    }
    let origin = RunningDrawerReturn {
        scope, epochs: f.app.qam_identity_epochs(), surface: bp.surface, tab: bp.tab,
        stack: bp.stack.clone(), visit: bp.page_focus_epoch, child, row: child.row(scope),
        parent_focus: menu.parent_focus, scroll: (menu.scroll.pos, menu.scroll.target),
    };
    let key = RunningDrawerReturn::key(ui.ctx());
    ui.ctx().data_mut(|data| data.remove::<RunningDrawerReturn>(key));
    let opened = if matches!(child, RunningDrawerChild::RecordingSettings) {
        origin.open_recording_settings(bp, &f.app.state, super::signed_recording_owner(f.app), f.now)
    } else {
        bp.open(child.page(app), f.now);
        origin.child_current(bp)
    };
    if !opened {
        return false;
    }
    #[cfg(target_os = "linux")]
    if matches!(child, RunningDrawerChild::RecordingMedia) {
        select_clips(bp);
        bp.recording_fresh_a = false;
    }
    if origin.signed_scope_current(&f.app.state) {
        ui.ctx().data_mut(|data| data.insert_temp(key, origin));
    }
    ui.ctx().request_repaint();
    true
}

fn sync_running_drawer_child_return(bp: &mut BigPicture, app: &super::SteamApp, ctx: &egui::Context, now: f64) -> bool {
    let key = RunningDrawerReturn::key(ctx);
    let Some(origin) = ctx.data(|data| data.get_temp::<RunningDrawerReturn>(key)) else { return false; };
    let valid = bp.active && bp.is_steam_skin() && !app.demo && !app.exiting
        && super::handoff::focused(ctx) && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && origin.epochs == app.qam_identity_epochs() && origin.signed_scope_current(&app.state)
        && (!matches!(origin.child, RunningDrawerChild::RecordingSettings)
            || origin.recording_current(bp, &app.state, super::signed_recording_owner(app)));
    if valid && origin.child_current(bp) {
        return false;
    }
    if ctx.current_pass_index() != 0 || ctx.will_discard() {
        ctx.request_repaint();
        return false;
    }
    // Remove on every outcome; only the actual first direct pop can use it.
    ctx.data_mut(|data| data.remove::<RunningDrawerReturn>(key));
    if !valid || !origin.returned_to_source(bp) || !running_controller_input_live(bp, app, ctx)
        || (matches!(origin.child, RunningDrawerChild::RecordingSettings)
            && bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings))
    {
        return false;
    }
    let model = build_main_menu_model(bp, app, false, false);
    let Some(game) = model.running_game.as_ref().filter(|game| game.app_id == origin.scope.app) else {
        return false;
    };
    let source_view = origin.child.source_view(origin.scope.app);
    let row = if source_view == View::Main {
        if !steam_ui::main_menu::build_idle_menu_rows(&model).iter().any(|row| row.id == origin.row) {
            return false;
        }
        origin.row
    } else {
        let rows = steam_ui::main_menu::build_running_game_rows(game);
        let Some(row) = origin.live_running_row(&rows) else { return false; };
        row
    };
    let menu = origin.make_menu(row, now);
    bp.surface = origin.surface;
    bp.focus.current = origin.parent_focus;
    bp.focus.by_pointer = false;
    bp.queued.clear();
    bp.handoff_tap = None;
    bp.menu = Some(menu);
    bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenLeftMenu);
    ctx.request_repaint();
    true
}

/// Same managed reader/wake identity used by the original Settings flow.
pub(super) fn odin_motion_return_reader()->(Option<u64>,u64) {
    #[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
    { (client::pads::odin_gyro_generation(),crate::odin_resume::recovery::global_wake_epoch()) }
    #[cfg(not(any(test,all(target_os="linux",target_arch="aarch64"))))]
    { (None,0) }
}

pub(super) fn odin_motion_settings_origin_current(bp:&BigPicture,state:&client::State,epochs:(u64,u64),
    viewport:egui::ViewportId,app:AppId)->bool {
    app!=0 && bp.active && bp.page()==Page::Controller(app)
        && state.playing==Some(app) && state.playing_revision!=0 && bp.playback==super::Playback::Steam(app)
        && bp.running_controller_return.as_ref().is_none_or(|origin|
            origin.app==app && origin.root_child_current(bp) && origin.identity_current(state,epochs,viewport)
                && !origin.has_odin_settings())
}

pub(super) fn arm_odin_motion_settings_return(bp:&mut BigPicture,state:&client::State,epochs:(u64,u64),
    viewport:egui::ViewportId,app:AppId,generation:u64,wake:u64,now:f64)->bool {
    if generation==0 || !now.is_finite() || !(now+600.0).is_finite()
        || !odin_motion_settings_origin_current(bp,state,epochs,viewport,app) {return false;}
    if bp.running_controller_return.is_none(){return true;}
    let parent_visit=bp.page_focus_epoch;
    bp.running_controller_return.as_mut().unwrap().odin_settings=Some(OdinMotionSettingsChild{
        parent_visit,child_visit:parent_visit.wrapping_add(1),generation,wake,started:now,expires:now+600.0,
    });
    true
}

pub(super) fn finish_odin_motion_settings_navigation(bp:&mut BigPicture,now:f64) {
    let Some(origin)=bp.running_controller_return.as_ref().filter(|origin|origin.has_odin_settings())else{return;};
    if origin.odin_child_stack(bp) && origin.odin_settings.is_some_and(|ticket|ticket.time_current(now)){return;}
    // If the existing Settings PIN/navigation gate declined without
    // changing the Controller visit, preserve its original drawer return.
    if origin.root_child_stack(bp) && origin.odin_settings.is_some_and(|ticket|ticket.parent_visit==bp.page_focus_epoch){
        bp.running_controller_return.as_mut().unwrap().odin_settings=None;
    }else{bp.running_controller_return=None;}
}

pub(super) fn consume_odin_motion_settings_back(bp:&mut BigPicture,now:f64,reader:Option<u64>,wake:u64) {
    let Some(origin)=bp.running_controller_return.as_ref().filter(|origin|origin.has_odin_settings())else{return;};
    if origin.odin_child_live(bp,now,reader,wake) {
        // Exactly once, just before popping this Settings child. The
        // original parent bookmark remains for the next, independent B.
        bp.running_controller_return.as_mut().unwrap().odin_settings=None;
    }else{bp.running_controller_return=None;}
}

/// Called before page input on every frame, including while Controller has
/// nested native views. Identity, focus loss and PIN revocation are terminal.
pub(super) fn sync_running_controller_return(bp:&mut BigPicture,app:&super::SteamApp,
    ctx:&egui::Context,now:f64)->bool {
    // Internal Controller dialogs/OSK do not consume this outer bookmark.
    // Focus/account/launch loss, competing root drawers and PIN do.
    let live=!app.demo && !app.exiting && running_controller_return_authorized(bp,super::handoff::focused(ctx));
    let matches=|origin:&RunningControllerOrigin| {
        live && origin.identity_current(&app.state,app.qam_identity_epochs(),ctx.viewport_id())
    };
    if bp.running_controller_return.as_ref().is_some_and(|origin|{
        if !matches(origin)||!origin.edge_exists(bp){return true;}
        if origin.has_odin_settings(){
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            if super::quick_access::ManagedHudSession::current(app,bp.playback).is_none()
                || app.resume.as_ref().is_some_and(|monitor|monitor.has_pending()) {return true;}
            let (reader,wake)=odin_motion_return_reader();
            return !origin.odin_child_live(bp,now,reader,wake);
        }
        false
    }) {
        bp.running_controller_return=None;
    }
    if bp.running_controller_pending.as_ref().is_some_and(|(origin,visit)|
        !matches(origin)||!origin.parent_is_current(bp)||*visit!=bp.page_focus_epoch
            || !running_controller_input_live(bp,app,ctx)) {
        bp.running_controller_pending=None;
    }
    if ctx.current_pass_index()!=0 || ctx.will_discard() {
        if bp.running_controller_pending.is_some() { ctx.request_repaint(); }
        return false;
    }
    let Some((origin,_))=bp.running_controller_pending.take() else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if sync_idle_media_drawer_return(bp, app, ctx, now) { return true; }
        return sync_running_drawer_child_return(bp, app, ctx, now);
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let key = IdleMediaReturn::key();
        ctx.data_mut(|data| data.remove::<IdleMediaReturn>(key));
    }
    // Verify the original row remains in the actual current native menu model.
    let model=build_main_menu_model(bp,app,false,false);
    if !model.running_game.as_ref().filter(|game|game.app_id==origin.app)
        .is_some_and(|game|steam_ui::main_menu::running_controller_row(game)==Some(origin.row)) {
        return false;
    }
    bp.surface=origin.surface;
    bp.focus.current=origin.parent_focus;
    bp.focus.by_pointer=false;
    bp.queued.clear();
    bp.handoff_tap=None;
    bp.menu=Some(origin.make_menu(now));
    bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenLeftMenu);
    ctx.request_repaint();
    true
}

/// The currently accepted running-menu achievements row, not a page argument.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) struct RunningAchievementOrigin{
    pub(super) owner:SteamId,pub(super) login:u64,pub(super) app:AppId,pub(super) revision:u64,
    viewport:egui::ViewportId,surface:super::PictureSurface,page_epoch:u64,stack_depth:usize,
    parent_focus:Option<Id>,
}
impl RunningAchievementOrigin{
    pub(super) fn identity_current(self,state:&client::State,ctx:&egui::Context)->bool{
        self.owner!=0 && self.login!=0 && self.app!=0 && self.revision!=0 &&
            ctx.viewport_id()==self.viewport && state.phase==client::state::Phase::LoggedIn &&
            state.steam_id==self.owner && state.launch_epoch==self.login &&
            state.playing==Some(self.app) && state.playing_revision==self.revision && state.launching.is_none()
    }
    fn from_row(menu:&Menu,bp:&BigPicture,ui:&Ui,f:&Frame,app:AppId,active:bool)->Option<Self>{
        let state=&f.app.state;
        let origin=Self{owner:state.steam_id,login:state.launch_epoch,app,revision:state.playing_revision,
            viewport:ui.ctx().viewport_id(),surface:bp.surface,page_epoch:bp.page_focus_epoch,
            stack_depth:bp.stack.len(),parent_focus:menu.parent_focus};
        (active && bp.active && is_steam_skin(ui.ctx()) && !f.app.demo && !f.app.exiting
            && !bp.chat_input_blocked && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.osk_open() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.launch_dialog && !bp.launch_modal_owns_input() && !bp.guide_chord_sheet
            && bp.quick_access.is_none() && bp.shortcut_picker.is_none() && f.app.overlay.ingame.is_none()
            && menu.closing.is_none() && menu.view==View::RunningGame(app)
            && menu.running_card_current(state, app)
            && ui.is_enabled() && ui.is_visible() && super::handoff::focused(ui.ctx())
            && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
            && origin.identity_current(state,ui.ctx())).then_some(origin)
    }
    pub(super) fn page_current(self,bp:&BigPicture,ctx:&egui::Context)->bool{
        let surface=if self.surface==super::PictureSurface::Drawer{super::PictureSurface::Pages}else{self.surface};
        ctx.viewport_id()==self.viewport && bp.surface==surface
            && bp.page_focus_epoch==self.page_epoch.wrapping_add(1)
            && bp.stack.len()==self.stack_depth+1
            && bp.page()==Page::Embedded("achievements".into(),Some(self.app.to_string()))
    }
    fn open(self,bp:&mut BigPicture,ui:&Ui,f:&Frame)->bool{
        if !self.identity_current(&f.app.state,ui.ctx()) || bp.page_focus_epoch!=self.page_epoch
            || bp.stack.len()!=self.stack_depth || bp.surface!=self.surface{return false;}
        bp.open(Page::Embedded("achievements".into(),Some(self.app.to_string())),f.now);
        if !self.page_current(bp,ui.ctx()){return false;}
        super::begin_running_achievement_visit(ui.ctx(),self);
        ui.ctx().request_repaint();true
    }
    pub(super) fn restore(self,bp:&mut BigPicture,ctx:&egui::Context,state:&client::State,now:f64){
        if !self.page_current(bp,ctx) || !self.identity_current(state,ctx) || bp.menu.is_some(){return;}
        bp.back(now);
        if bp.stack.len()!=self.stack_depth{return;}
        bp.surface=self.surface;
        let scope = RunningCardScope { owner: self.owner, login: self.login, app: self.app, revision: self.revision };
        bp.menu = Some(Menu::restored_running_card(now, scope, menu_id("running-achievements"), self.parent_focus));
        bp.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenLeftMenu);
        ctx.request_repaint();
    }
}

#[cfg(test)]
#[test]
fn w52_odin_motion_settings_exact_child_then_original_running_drawer_and_revocations() {
    let ctx=egui::Context::default();
    let state = playing_state(17);
    let row=steam_ui::main_menu::main_menu_item_id("controller");
    let cta=super::steam_ui::controller::odin_game_settings_id(42);
    let epochs=(3,4);
    // Keep the default-value temporaries in their own frames. The test holds
    // only pointers across the independent success and revocation scenarios.
    #[inline(never)]
    fn playing_state(revision: u64) -> Box<client::State> {
        let mut state: Box<client::State> = Box::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 101;
        state.launch_epoch = 2;
        state.playing = Some(42);
        state.playing_revision = revision;
        state
    }

    #[inline(never)]
    fn running_drawer(
        state: &client::State, epochs: (u64, u64), viewport: egui::ViewportId, row: Id, cta: Id,
    ) -> Box<BigPicture> {
        let mut bp: Box<BigPicture> = Box::default();
        bp.active = true;
        bp.surface = super::PictureSurface::Drawer;
        bp.playback = super::Playback::Steam(42);
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        let mut menu=Menu::new(1.0);
        menu.set_view(View::RunningGame(42));
        menu.running_origin=RunningCardScope::current(state,42);
        menu.focus.current=Some(row);menu.parent_focus=Some(Id::new("exact parent focus"));
        menu.scroll.pos=48.0;menu.scroll.target=52.0;
        let origin=RunningControllerOrigin::capture(&menu,&bp,state,epochs,viewport,42,row).unwrap();
        bp.open(Page::Controller(42),2.0);
        assert!(origin.root_child_current(&bp));
        bp.running_controller_return=Some(origin);
        bp.focus.current=Some(cta);
        bp
    }

    let fixture = || running_drawer(&state, epochs, ctx.viewport_id(), row, cta);
    let mut bp=fixture();
    let outer=bp.running_controller_return.as_ref().unwrap().source_stack.clone();
    assert!(!arm_odin_motion_settings_return(&mut bp,&state,epochs,ctx.viewport_id(),99,7,8,2.5));
    assert!(!arm_odin_motion_settings_return(&mut bp,&state,(4,4),ctx.viewport_id(),42,7,8,2.5));
    assert!(!arm_odin_motion_settings_return(&mut bp,&state,epochs,ctx.viewport_id(),42,0,8,2.5));
    assert!(arm_odin_motion_settings_return(&mut bp,&state,epochs,ctx.viewport_id(),42,7,8,2.5));
    assert!(!arm_odin_motion_settings_return(&mut bp,&state,epochs,ctx.viewport_id(),42,7,8,2.5));
    // Same actual native route, not a mocked stack push.
    bp.open_settings_at(super::settings::CONTROLLER,2.5);
    finish_odin_motion_settings_navigation(&mut bp,2.5);
    assert_eq!(bp.page(),Page::Settings);
    let origin=bp.running_controller_return.as_ref().unwrap();
    assert!(origin.has_odin_settings() && origin.edge_exists(&bp));
    assert!(!origin.root_child_current(&bp) && !origin.next_in_scope(&Page::Settings));
    assert!(origin.odin_child_live(&bp,3.0,Some(7),8));
    assert!(!origin.odin_child_live(&bp,3.0,None,8));
    assert!(!origin.odin_child_live(&bp,3.0,Some(9),8));
    assert!(!origin.odin_child_live(&bp,3.0,Some(7),9));
    assert!(!origin.odin_child_live(&bp,603.0,Some(7),8));
    let replacement = playing_state(18);
    assert!(!origin.identity_current(&replacement,epochs,ctx.viewport_id()));
    bp.back_with_odin_motion_reader(3.0,|| (Some(7),8));
    assert_eq!(bp.page(),Page::Controller(42));
    assert_eq!(bp.focus.current,Some(cta)); // original painted CTA
    assert!(bp.running_controller_pending.is_none());
    assert!(!bp.running_controller_return.as_ref().unwrap().has_odin_settings());
    bp.back_with_odin_motion_reader(4.0,||panic!("consumed ticket must not read reader again"));
    assert_eq!(bp.stack,outer);
    let (origin,visit)=bp.running_controller_pending.take().expect("exact independent outer return");
    assert_eq!(visit,bp.page_focus_epoch);
    assert!(origin.parent_is_current(&bp));
    let restored=origin.make_menu(5.0);
    assert_eq!(restored.view,View::RunningGame(42));
    assert_eq!(restored.focus.current,Some(row));
    assert_eq!(restored.parent_focus,Some(Id::new("exact parent focus")));
    assert_eq!((restored.scroll.pos,restored.scroll.target),(48.0,52.0));

    drop(bp);

    // Ordinary Settings navigation must still retire its old origin.
    let mut ordinary=fixture();
    ordinary.open_settings_at(super::settings::CONTROLLER,2.5);
    assert!(ordinary.running_controller_return.is_none());
    drop(ordinary);
    for (reader,wake,now,other_section) in [(None,8,3.0,false),(Some(9),8,3.0,false),
        (Some(7),9,3.0,false),(Some(7),8,603.0,false),(Some(7),8,3.0,true)] {
        let mut revoked=fixture();
        assert!(arm_odin_motion_settings_return(&mut revoked,&state,epochs,ctx.viewport_id(),42,7,8,2.5));
        revoked.open_settings_at(super::settings::CONTROLLER,2.5);
        finish_odin_motion_settings_navigation(&mut revoked,2.5);
        assert!(revoked.running_controller_return.is_some());
        if other_section{revoked.settings.open_at(super::settings::GENERAL);}
        revoked.back_with_odin_motion_reader(now,||(reader,wake));
        assert_eq!(revoked.page(),Page::Controller(42));
        assert!(revoked.running_controller_return.is_none()&&revoked.running_controller_pending.is_none());
        revoked.back_with_odin_motion_reader(now+1.0,||panic!("no stale child after cancellation"));
        assert!(revoked.running_controller_pending.is_none());
    }
    let mut changed=fixture();
    assert!(arm_odin_motion_settings_return(&mut changed,&state,epochs,ctx.viewport_id(),42,7,8,2.5));
    changed.open_settings_at(super::settings::CONTROLLER,2.5);
    finish_odin_motion_settings_navigation(&mut changed,2.5);
    changed.open(Page::Controller(99),3.0);
    assert!(changed.running_controller_return.is_none());
}

#[cfg(test)]
#[test]
fn w34_running_controller_exact_source_pop_bookmark_and_revocations() {
    let ctx=egui::Context::default();
    let mut state=client::State::default();
    state.phase=client::state::Phase::LoggedIn;state.steam_id=101;state.launch_epoch=2;
    state.playing=Some(42);state.playing_revision=17;
    let row=steam_ui::main_menu::main_menu_item_id("controller");
    let epochs=(3,4);
    for surface in [super::PictureSurface::Launcher,super::PictureSurface::Drawer] {
        let mut bp=BigPicture{active:true,surface,..Default::default()};
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        let original=bp.page();
        let mut menu=Menu::new(1.0);
        menu.set_view(View::RunningGame(42));
        menu.running_origin=RunningCardScope::current(&state,42);menu.focus.current=Some(row);
        menu.parent_focus=Some(Id::new("source focus"));menu.scroll.pos=48.0;menu.scroll.target=52.0;
        let origin=RunningControllerOrigin::capture(&menu,&bp,&state,epochs,ctx.viewport_id(),42,row).unwrap();
        assert!(origin.identity_current(&state,epochs,ctx.viewport_id()));
        assert!(running_controller_return_authorized(&bp,true));
        assert!(!running_controller_return_authorized(&bp,false));
        assert!(!origin.identity_current(&state,(4,4),ctx.viewport_id()));
        assert!(!origin.identity_current(&state,(3,5),ctx.viewport_id()));
        let mut changed=origin.clone();changed.revision+=1;assert!(!changed.identity_current(&state,epochs,ctx.viewport_id()));
        changed=origin.clone();changed.owner+=1;assert!(!changed.identity_current(&state,epochs,ctx.viewport_id()));
        changed=origin.clone();changed.app+=1;assert!(!changed.identity_current(&state,epochs,ctx.viewport_id()));
        changed=origin.clone();changed.login+=1;assert!(!changed.identity_current(&state,epochs,ctx.viewport_id()));
        menu.focus.current=Some(menu_id("running-achievements"));
        assert!(RunningControllerOrigin::capture(&menu,&bp,&state,epochs,ctx.viewport_id(),42,row).is_none());
        bp.open(Page::Controller(42),2.0);
        assert!(origin.root_child_current(&bp));
        bp.running_controller_return=Some(origin.clone());
        bp.open(Page::ControllerCalibration(101,42),2.5);
        assert!(origin.edge_exists(&bp) && !origin.root_child_current(&bp));
        bp.back(3.0);
        assert_eq!(bp.page(),Page::Controller(42));
        assert!(bp.running_controller_pending.is_none() && bp.running_controller_return.is_some());
        bp.back(4.0);
        assert_eq!(bp.page(),original);
        let (returned,visit)=bp.running_controller_pending.take().unwrap();
        assert_eq!(visit,bp.page_focus_epoch);
        assert!(returned.parent_is_current(&bp) && bp.running_controller_return.is_none()
            && bp.controller_property_pending.is_none());
        let restored=returned.make_menu(5.0);
        assert_eq!(restored.view,View::RunningGame(42));
        assert_eq!(restored.focus.current,Some(row));assert_eq!(restored.parent_focus,Some(Id::new("source focus")));
        assert_eq!((restored.scroll.pos,restored.scroll.target),(48.0,52.0));
        assert!(restored.cancelled && restored.wait_pointer_up && !restored.press);
        bp.running_controller_pending=Some((returned,visit));
        bp.open(Page::Game(99),6.0);
        assert!(bp.running_controller_pending.is_none());
        assert!(bp.running_controller_return.is_none());
        use super::system::family_pin::{LockScreenPolicy,PinCode,PinLockController,PinLockRecord};
        let code=PinCode::from_digits("1234").unwrap();
        let record=PinLockRecord::with_salt(&code,"abcdef0123456789",LockScreenPolicy::default());
        bp.pin_controller=Some(PinLockController::from_record(record));
        assert!(!running_controller_return_authorized(&bp,true));
    }
    assert!(matches!(map_main_menu_target(steam_ui::main_menu::MainMenuTarget::ControllerSettings(42),&state),
        MenuAction::RunningController(42)));
}

#[cfg(test)]
#[test]
fn w38_running_child_return_distinguishes_the_direct_pop_from_new_navigation() {
    let mut bp = BigPicture::default();
    bp.active = true;
    bp.surface = super::PictureSurface::Drawer;
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 101;
    state.launch_epoch = 9;
    state.playing = Some(42);
    state.playing_revision = 7;
    let scope = RunningCardScope::current(&state, 42).unwrap();
    let origin = RunningDrawerReturn {
        scope, epochs: (0, 0), surface: bp.surface, tab: bp.tab,
        stack: bp.stack.clone(), visit: bp.page_focus_epoch, child: RunningDrawerChild::Details,
        row: menu_id("game"), parent_focus: Some(menu_id("home")), scroll: (2.0, 5.0),
    };
    bp.open(Page::Game(42), 1.0);
    assert!(origin.child_current(&bp) && origin.signed_scope_current(&state));
    assert!(!origin.returned_to_source(&bp));
    bp.back(2.0);
    assert!(origin.returned_to_source(&bp));
    bp.slide = 1.0; // tab switch/replacement, even at the same depth/epoch
    assert!(!origin.returned_to_source(&bp));
    bp.slide = -1.0;
    bp.page_focus_epoch += 1;
    assert!(!origin.returned_to_source(&bp));
    #[cfg(target_os = "linux")]
    {
        assert!(matches!(map_main_menu_target(steam_ui::main_menu::MainMenuTarget::Media, &state), MenuAction::CurrentGameMedia(42)));
        assert_eq!(RunningDrawerChild::CurrentGameMedia.page(42), Page::Media(42));
        assert_eq!(RunningDrawerChild::CurrentGameMedia.source_view(42), View::Main);
        state.playing = None;
        assert!(matches!(map_main_menu_target(steam_ui::main_menu::MainMenuTarget::Media, &state), MenuAction::Page(Page::Media(0))));
        state.playing = Some(42);
    }
    state.launch_epoch += 1;
    assert!(!origin.signed_scope_current(&state));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let mut idle = BigPicture::default();
        idle.active = true;
        idle.surface = super::PictureSurface::Launcher;
        let source = MenuParentScope {
            menu: steam_ui::main_menu::MainMenuScope {
                owner: 101, login: 9, playing_revision: 7, page: idle.page_focus_epoch,
                account: Some((101, 9)),
            }, surface: idle.surface, viewport: egui::ViewportId::ROOT,
        };
        let origin = IdleMediaReturn { source, epochs: (3, 4), last_frame: 9, tab: idle.tab, stack: idle.stack.clone(),
            parent_focus: Some(menu_id("home")), scroll: 17.0 };
        idle.open(Page::Media(0), 1.0);
        assert!(origin.child_current(&idle));
        assert!(!origin.returned_to_source(&idle));
        let live = steam_ui::main_menu::MainMenuScope { page: idle.page_focus_epoch, ..source.menu };
        assert!(origin.identity_current(live, (3, 4), source.viewport));
        assert!(origin.observed_contiguously(9) && origin.observed_contiguously(10));
        assert!(!origin.observed_contiguously(8) && !origin.observed_contiguously(11));
        for changed in [
            steam_ui::main_menu::MainMenuScope { owner: 102, ..live },
            steam_ui::main_menu::MainMenuScope { login: 10, ..live },
            steam_ui::main_menu::MainMenuScope { playing_revision: 8, ..live },
            steam_ui::main_menu::MainMenuScope { account: None, ..live },
        ] {
            assert!(!origin.identity_current(changed, (3, 4), source.viewport));
        }
        assert!(!origin.identity_current(live, (3, 5), source.viewport));
        assert!(!origin.identity_current(live, (3, 4), egui::ViewportId::from_hash_of("other")));
        idle.back(2.0);
        assert!(origin.returned_to_source(&idle));
        idle.slide = 1.0;
        assert!(!origin.returned_to_source(&idle));
        idle.slide = -1.0;
        idle.page_focus_epoch += 1;
        assert!(!origin.returned_to_source(&idle));
        // A child opened by Media itself cannot spend the original direct pop.
        let mut nested = BigPicture::default();
        nested.active = true;
        nested.surface = source.surface;
        let nested_origin = IdleMediaReturn {
            source: MenuParentScope { menu: steam_ui::main_menu::MainMenuScope {
                page: nested.page_focus_epoch, ..source.menu }, ..source },
            tab: nested.tab, stack: nested.stack.clone(), ..origin
        };
        nested.open(Page::Media(0), 1.0);
        nested.open(Page::Game(42), 2.0);
        assert!(!nested_origin.child_current(&nested));
        nested.back(3.0);
        assert!(!nested_origin.child_current(&nested));
        nested.back(4.0);
        assert!(!nested_origin.returned_to_source(&nested));
    }
}

#[cfg(test)]
#[test]
fn w52_guide_recording_covered_settings_route_keeps_seal_and_review_unspent() {
    use crate::app::client_lifecycle::{RecordingUiLifecycle, RecordingSurface};
    use super::system::recording::{RecordingMode, RecordingScope};
    use super::PictureSurface;
    use steam_ui::main_menu::{MainMenuRunningGame, MainMenuTarget, build_running_game_rows};

    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 101;
    state.launch_epoch = 9;
    state.playing = Some(42);
    state.playing_revision = 7;
    let scope = RunningCardScope::current(&state, 42).unwrap();
    let identity = (scope.owner, scope.app, scope.revision);
    let capture = RecordingScope { account: scope.owner, app_id: scope.app,
        session: scope.revision, output: "fixture-covered-game".into() };
    let now = std::time::Instant::now();

    for surface in [PictureSurface::Launcher, PictureSurface::Drawer, PictureSurface::Pages] {
        assert_eq!(running_recording_destination(surface, true, identity, None),
            Some(RunningRecordingDestination::Overlay), "real live overlay still wins");
        assert_eq!(running_recording_destination(surface, false, identity, Some(identity)),
            Some(RunningRecordingDestination::Settings));
        if surface != PictureSurface::Launcher {
            for missing in [None, Some((scope.owner, 43, scope.revision)),
                Some((102, scope.app, scope.revision)), Some((scope.owner, scope.app, 8))] {
                assert_eq!(running_recording_destination(surface, false, identity, missing), None);
            }
        } else {
            assert_eq!(running_recording_destination(surface, false, identity, None),
                Some(RunningRecordingDestination::Settings));
        }

        // No manager is initialized and no running capture scope exists in
        // this fixture. Only the same-game, covered UI lifecycle is observed.
        for manual_sealed in [false, true] {
            let mut lifecycle = RecordingUiLifecycle::default();
            lifecycle.bind_session(Some(scope.owner), scope.login, Some(identity));
            lifecycle.observe(&capture);
            if manual_sealed {
                lifecycle.remember_manual_seal(capture.clone(), 17, now);
            } else {
                assert!(lifecycle.review(Some(identity), RecordingMode::Manual,
                    RecordingSurface::Settings, now));
            }

            let mut bp = BigPicture { active: true, surface, ..Default::default() };
            let parent = bp.page();
            let mut game = MainMenuRunningGame {
                app_id: scope.app, name: "Fixture game".into(), icon_uri: None,
                in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: false,
                recording_available: true, recording: None, can_switch_windows: false,
            };
            game.recording_available = running_recording_destination(surface, false, identity, Some(identity)).is_some();
            let rows = build_running_game_rows(&game);
            let row = rows.iter().find(|row| row.target == MainMenuTarget::GameRecording(scope.app)).unwrap();
            assert!(matches!(map_main_menu_target(row.target, &state),
                MenuAction::RunningRecording(42)));
            let origin = RunningDrawerReturn {
                scope, epochs: (3, 4), surface, tab: bp.tab, stack: bp.stack.clone(),
                visit: bp.page_focus_epoch, child: RunningDrawerChild::RecordingSettings,
                row: row.id, parent_focus: Some(menu_id("home")), scroll: (48.0, 52.0),
            };
            assert_eq!(origin.row, menu_id("running-recording"));
            assert!(origin.open_recording_settings(&mut bp, &state, Some(scope.owner), 1.0));
            assert_eq!(bp.page(), Page::Settings);
            assert!(bp.settings.is_section(super::settings::GAME_RECORDING));
            assert!(origin.child_current(&bp) && !origin.returned_to_source(&bp));
            // The navigation itself must not grant capture, confirm an open
            // review, spend the sealed manual ticket, or promote it to replay.
            assert!(!lifecycle.awaiting_return());
            if manual_sealed {
                assert!(!lifecycle.has_review());
                assert_eq!(lifecycle.sealed_manual(Some(identity), now), Some((&capture, 17)));
                assert!(lifecycle.sealed_for_save(Some(identity), now).is_none());
            } else {
                assert!(lifecycle.is_reviewing(RecordingSurface::Settings));
            }

            bp.back(2.0);
            assert_eq!(bp.page(), parent);
            assert!(origin.returned_to_source(&bp) && origin.recording_current(&bp, &state, Some(scope.owner)));
            let restored = origin.make_menu(row.id, 2.0);
            assert_eq!(restored.view, View::RunningGame(scope.app));
            assert_eq!(restored.focus.current, Some(row.id));
            assert_eq!(restored.parent_focus, Some(menu_id("home")));
            assert_eq!((restored.scroll.pos, restored.scroll.target), (48.0, 52.0));
            assert!(restored.wait_pointer_up && restored.cancelled && !restored.press);

            for changed in 0..5 {
                let mut stale = state.clone();
                match changed {
                    0 => stale.playing = None,
                    1 => stale.playing = Some(43),
                    2 => stale.playing_revision += 1,
                    3 => stale.launch_epoch += 1,
                    _ => stale.steam_id += 1,
                }
                assert!(!origin.recording_current(&bp, &stale, Some(stale.steam_id)));
            }
            assert!(!origin.recording_current(&bp, &state, None));

            // Family PIN lock is synthetic and never verified here. An
            // apparently identical page cannot authorize a return or reopen.
            use super::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
            let fixture_code = PinCode::from_digits("1234").unwrap();
            bp.pin_controller = Some(PinLockController::from_record(PinLockRecord::with_salt(
                &fixture_code, "abcdef0123456789", LockScreenPolicy::default())));
            assert!(bp.is_lock_screen_active());
            assert!(!origin.recording_current(&bp, &state, Some(scope.owner)));
            assert!(!origin.open_recording_settings(&mut bp, &state, Some(scope.owner), 3.0));
            assert_eq!(bp.page(), parent);
        }
    }
}

#[cfg(test)]
#[test]
fn w45_running_child_back_preserves_only_exact_pane_scroll_and_opener() {
    let mut state=client::State::default();
    state.steam_id=101;state.launch_epoch=7;state.playing=Some(42);state.playing_revision=12;
    let scope=RunningCardScope::current(&state,42).unwrap();
    for (child,row) in [(View::RunningNotes(42),menu_id("running-notes")),
        (View::RunningRecording(42),menu_id("running-recording")),(View::ConfirmStop(42),menu_id("stop"))]{
        let mut m=Menu::restored_running_card(1.0,scope,row,None);
        m.cancelled=false;
        m.scroll.pos=180.0;m.scroll.target=200.0;
        m.set_view(child);
        assert_eq!((m.scroll.pos,m.scroll.target),(0.0,0.0));
        m.scroll.pos=33.0;m.scroll.target=40.0;m.press=true;
        assert!(m.leave_to_parent());
        assert_eq!(m.view,View::RunningGame(42));
        assert_eq!(m.focus.current,Some(row));
        assert_eq!((m.scroll.pos,m.scroll.target),(180.0,200.0));
        assert!(!m.press&&m.running_pane_scroll.is_none());
        m.set_view(child);
        let mut replaced=state.clone();replaced.playing_revision+=1;
        assert!(m.retire_stale_running_card(&replaced,true));
        assert_eq!(m.view,View::Main);
        assert!(m.running_pane_scroll.is_none());
        assert_eq!((m.scroll.pos,m.scroll.target),(0.0,0.0));
    }
}

#[cfg(test)]
#[test]
fn w53_running_recording_return_fences_current_closing_and_replaced_routes() {
    use client::GameExitStatus::{Available, Closing};
    let mut live = client::State::default();
    live.phase = client::state::Phase::LoggedIn;
    live.steam_id = 101;
    live.launch_epoch = 7;
    live.playing = Some(42);
    live.playing_revision = 12;
    let origin = RunningCardScope::interactive(&live, 42).unwrap();
    let fallback = menu_id("library");
    for (status, replaced, launching, view, row) in [
        (Available, false, false, View::RunningGame(42), menu_id("running-recording")),
        (Closing, false, false, View::RunningGame(42), menu_id("game")),
        (Closing, true, false, View::Main, fallback),
        (Available, false, true, View::Main, fallback),
    ] {
        let mut state = live.clone();
        if replaced { state.playing_revision += 1; }
        if launching { state.launching = Some(42); }
        let mut menu = Menu::restored_running_card(1.0, origin, menu_id("running-recording"), None);
        menu.set_view(View::RunningRecording(42));
        menu.cancelled = false;
        menu.wait_pointer_up = false;
        menu.press = true;
        menu.dir = Some(Dir::Down);
        // Only the opaque actor's status readout is synthetic. This is the
        // transition called by the production recording child draw.
        menu.return_from_running_recording(&state, 42, status, fallback);
        assert_eq!(menu.view, view);
        assert_eq!(menu.focus.current, Some(row));
        assert!(menu.cancelled && menu.wait_pointer_up && menu.running_back_wait_for_draw);
        assert!(!menu.press && menu.dir.is_none());
        assert_eq!(menu.running_origin, (view == View::RunningGame(42)).then_some(origin));
        assert_eq!(menu.take_navigation(true), (None, false));
    }
}

#[cfg(test)]
#[test]
fn w38_running_card_retires_children_on_exit_relaunch_and_same_account_relogin() {
    let mut baseline = client::State::default();
    baseline.steam_id = 101;
    baseline.launch_epoch = 2;
    baseline.playing = Some(42);
    baseline.playing_revision = 17;
    let scope = RunningCardScope::current(&baseline, 42).unwrap();
    let row = menu_id("running-recording");
    for view in [View::RunningGame(42), View::RunningRecording(42), View::RunningNotes(42), View::ConfirmStop(42)] {
        for stale in 0..5 {
            let mut state = baseline.clone();
            match stale {
                0 => state.playing = None,
                1 => state.playing = Some(43),
                2 => state.playing_revision += 1,
                3 => state.launch_epoch += 1,
                _ => state.steam_id = 102,
            }
            let mut restored = Menu::restored_running_card(1.0, scope, row, None);
            restored.set_view(view);
            assert!(!restored.retire_stale_running_card(&baseline, true));
            restored.press = true;
            restored.pad_target = Some(row);
            assert!(restored.retire_stale_running_card(&state, true));
            assert_eq!(restored.view, View::Main);
            assert!(restored.running_origin.is_none() && restored.stop_review.is_none());
            assert!(restored.wait_pointer_up && restored.cancelled);
            assert!(!restored.press && restored.pad_target.is_none());
        }
    }
    let mut direct = Menu::new(2.0);
    direct.set_view(View::ConfirmStop(42));
    assert!(!direct.retire_stale_running_card(&baseline, true));
    assert_eq!(direct.view, View::ConfirmStop(42)); // independent detail/force review, not a child
}

#[cfg(test)]
#[test]
fn m34n_store_child_active_route_uses_surviving_store_chain_and_shared_fallback() {
    use crate::builtin::store::NativeShelf;
    use steam_ui::main_menu::MainMenuRoute;
    let route = |bp: &BigPicture| {
        let page = bp.page();
        let classified = active_route_for_page(&page, verified_store_child(bp, &page));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!(active_route_for_bp(bp), classified);
        classified
    };
    let mut bp = BigPicture::default();
    bp.switch_tab(Tab::Store, 1.0, true);
    bp.open(Page::StoreShelf(NativeShelf::Specials, bp.page_focus_epoch.wrapping_add(1)), 2.0);
    assert_eq!(route(&bp), MainMenuRoute::Store);
    assert_eq!(active_route_menu_id(route(&bp)), menu_id("store"));
    assert_eq!(active_route_for_page(&bp.page(), false), MainMenuRoute::Other);
    bp.open(Page::StoreApp(49), 3.0);
    assert_eq!(route(&bp), MainMenuRoute::Store);
    // Production offline retirement removes the online-only shelf while
    // retaining the native Store product. This classifier follows that root.
    assert!(!bp.retire_store_routes(4.0, false, "offline fixture"));
    assert_eq!(bp.page(), Page::StoreApp(49));
    assert_eq!(route(&bp), MainMenuRoute::Store);
    assert_eq!(active_route_menu_id(route(&bp)), menu_id("store"));
    assert!(bp.retire_store_routes(5.0, true, "identity/PIN fixture"));
    assert_eq!(bp.page(), Page::Tab(Tab::Home));
    assert_eq!(route(&bp), MainMenuRoute::Home);

    bp.switch_tab(Tab::Library, 6.0, true);
    bp.open(Page::StoreApp(49), 7.0);
    assert_eq!(route(&bp), MainMenuRoute::Other);
    bp.switch_tab(Tab::Store, 8.0, true);
    bp.open(Page::Game(49), 9.0);
    bp.open(Page::StoreApp(49), 10.0);
    assert_eq!(route(&bp), MainMenuRoute::Other, "independent detail in stack is not Store parent proof");

    // Real native fallback when the live running card loses ownership.
    bp.switch_tab(Tab::Store, 11.0, true);
    bp.open(Page::StoreShelf(NativeShelf::Specials, bp.page_focus_epoch.wrapping_add(1)), 12.0);
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 101;
    state.launch_epoch = 2;
    state.playing = Some(42);
    state.playing_revision = 17;
    let scope = RunningCardScope::current(&state, 42).unwrap();
    let mut menu = Menu::restored_running_card(1.0, scope, menu_id("stop"), None);
    menu.nav_sounds = false;
    state.playing = None;
    assert!(menu.retire_stale_running_card_to_route(&state, true, active_route_menu_id(route(&bp))));
    assert_eq!(menu.focus.current, Some(menu_id("store")));
    assert!(menu.running_back_wait_for_draw && menu.wait_pointer_up && menu.cancelled);
    assert!(menu.input(&[(Press::A, false), (Press::Move(Dir::Down), false)], 2.0) == Outcome::None);
    assert!(!menu.press);
}

#[cfg(test)]
#[test]
fn m28c_retire_stale_running_card_restores_active_route_and_fences_pre_draw_input() {
    let mut baseline = client::State::default();
    baseline.phase = client::state::Phase::LoggedIn;
    baseline.steam_id = 101;
    baseline.launch_epoch = 2;
    baseline.playing = Some(42);
    baseline.playing_revision = 17;
    let scope = RunningCardScope::current(&baseline, 42).unwrap();

    for (page, expected_key) in [
        (Page::Tab(Tab::Home), "home"),
        (Page::Tab(Tab::Library), "library"),
        (Page::Tab(Tab::Store), "store"),
        (Page::Tab(Tab::Friends), "friends"),
        (Page::Tab(Tab::Downloads), "downloads"),
        (Page::Settings, "settings"),
    ] {
        let route_id = active_route_menu_id(active_route_for_page(&page, false));
        assert_eq!(route_id, steam_ui::main_menu::main_menu_item_id(expected_key));
        for view in [
            View::RunningGame(42),
            View::RunningNotes(42),
            View::RunningRecording(42),
            View::ConfirmStop(42),
        ] {
            for transition in [0u8, 1, 2] {
                let mut next_state = baseline.clone();
                match transition {
                    0 => next_state.playing = None,
                    1 => {
                        next_state.playing = Some(43);
                        next_state.playing_revision += 1;
                    }
                    _ => next_state.playing_revision += 1,
                }
                let mut menu = Menu::restored_running_card(1.0, scope, menu_id("stop"), None);
                menu.nav_sounds = false;
                menu.set_view(view);
                menu.take_frame_cancellation();
                assert!(menu.retire_stale_running_card_to_route(&next_state, true, route_id));
                assert_eq!(menu.view, View::Main);
                assert_eq!(menu.focus.current, Some(route_id));
                assert!(menu.focus.moved && !menu.focus.by_pointer);
                assert!(menu.running_back_wait_for_draw && menu.wait_pointer_up && menu.cancelled);
                // Stray B or A before the newly restored Main paints must be fenced.
                assert!(menu.input(&[(Press::B, false), (Press::A, false)], 1.1) == Outcome::None);
                assert!(menu.closing.is_none() && !menu.press);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w29_running_achievement_ticket_rejects_login_owner_revision_and_wrong_game(){
    let ctx=egui::Context::default();
    let mut state=client::State::default();
    state.phase=client::state::Phase::LoggedIn;state.steam_id=101;state.launch_epoch=2;
    state.playing=Some(42);state.playing_revision=17;
    let origin=RunningAchievementOrigin{owner:101,login:2,app:42,revision:17,
        viewport:ctx.viewport_id(),surface:super::PictureSurface::Launcher,page_epoch:7,stack_depth:0,parent_focus:None};
    assert!(origin.identity_current(&state,&ctx));
    state.playing_revision+=1;assert!(!origin.identity_current(&state,&ctx));state.playing_revision-=1;
    state.launch_epoch+=1;assert!(!origin.identity_current(&state,&ctx));state.launch_epoch-=1;
    state.steam_id=102;assert!(!origin.identity_current(&state,&ctx));state.steam_id=101;
    state.playing=Some(43);assert!(!origin.identity_current(&state,&ctx));state.playing=Some(42);
    state.launching=Some(42);assert!(!origin.identity_current(&state,&ctx));
    let action=map_main_menu_target(steam_ui::main_menu::MainMenuTarget::Achievements(42),&state);
    assert!(matches!(action,MenuAction::RunningAchievements(42, None)));
}
fn menu_id(key: &str) -> Id {
    Id::unique(("bp-menu", key))
}

/// Gate switching from Big Picture to Desktop Mode behind Family View PIN.
///
/// Returns `true` when `RestrictedSurface::DesktopSwitch` is locked, emitting
/// the localized prompt toast and opening the `Unlock` PIN modal instead of
/// leaving Big Picture unguarded. Never gates in-game "Return to game".
fn gate_desktop_switch(bp: &mut BigPicture, actions: &mut Vec<Action>, now_secs: u64) -> bool {
    if bp.in_game() {
        return false;
    }
    if !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::DesktopSwitch) {
        return false;
    }
    actions.push(Action::Toast(
        t!("Enter PIN to switch to Desktop").to_owned(),
    ));
    bp.open_pin_modal(super::pin_modal::PinModalPurpose::Unlock, now_secs);
    true
}

pub fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect) {
    let scale = f.s;
    show_with_picture_scale(bp, ui, f, screen, scale, None);
}

pub(super) fn show_with_picture_scale(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect, picture_scale: f32,
    chrome_body: Option<Rect>,
) {
    let Some(mut menu) = bp.menu.take() else {
        return;
    };
    if let Some(command) = menu.take_force_cancel_command() {
        f.app.client.send(command);
    }
    if let Some(fence) = &menu.guide_pin_fence {
        use super::focus_arbitrator::ForegroundLayer;
        let live = GuidePinScope::current(bp, ui, f, ForegroundLayer::LeftSteamMenu);
        if live != Some(fence.opener.scope) || !fence.opener.row.live(bp, &f.app.state)
            || bp.pin_modal_open() || menu.view != fence.opener.row.view()
        {
            // Another input owner or visit is now authoritative: no focus
            // from the prior owner, and no competing layer is popped.
            if bp.focus_arbitrator.active_layer() == ForegroundLayer::LeftSteamMenu {
                bp.apply_focus_event(super::focus_arbitrator::FocusEvent::CloseTopOverlay);
            }
            ui.ctx().request_repaint();
            return;
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if crate::odin_session::is_drm_session() {
        let id = egui::Id::new("managed-controller-entry-sampled");
        let first = ui.ctx().data_mut(|d| {
            if d.get_temp::<bool>(id) == Some(true) { false } else { d.insert_temp(id, true); true }
        });
        if first { crate::odin_session::sample_controller_handoff(&f.app._rt, "first-menu"); }
    }
    let from_settings=bp.page()==Page::Settings&&!bp.in_game()&&bp.surface==super::PictureSurface::Launcher;
    let settings_source=ui.ctx().data_mut(|d|{
        let key=Id::unique("w16-power-menu-from-settings");
        let source=d.get_temp::<SettingsPowerSource>(key);d.remove::<SettingsPowerSource>(key);source
    });
    if let Some(source)=settings_source
        && menu.admit_settings_power(source,bp.page_focus_epoch,f.app.state.steam_id,f.app.state.launch_epoch,ui.ctx().cumulative_frame_nr(),from_settings) {
        if !f.app.demo {bp.power.probe_on_open();}
    }
    if menu.settings_power_origin.is_some_and(|origin|!origin.current(bp.page_focus_epoch,f.app.state.steam_id,f.app.state.launch_epoch,menu.opened,from_settings)){
        // No refocus on a different page/account; dropping the open review revokes.
        menu.navigated=true;ui.ctx().request_repaint();return;
    }
    // B can retire the command before this draw. Recheck the separate
    // focus anchor even if this is the first paint or a reverse-close.
    let live_stop_parent = menu.stop_parent_scope.and_then(|scope| StopScope::current(bp, f, scope.app));
    menu.observe_stop_parent_scope(live_stop_parent, &mut bp.focus.current);
    let parent_scope = menu_parent_scope(bp, f, ui.ctx());
    menu.observe_parent_scope(parent_scope, &mut bp.focus.current);
    let steam_skin = is_steam_skin(ui.ctx());
    if menu.retire_stale_guide_power_scope(guide_power_scope(bp, f, steam_skin)) {
        ui.ctx().request_repaint();
    }
    let route_fallback = active_route_menu_id(active_route_for_bp(bp));
    // Expiry is checked before painting every child, including a running
    // Stop review. The independent detail/force-quit reviews keep their gates.
    if menu.retire_stale_running_card_to_route(&f.app.state, steam_skin, route_fallback) {
        ui.ctx().request_repaint();
    }
    if !steam_skin {
        menu.steam_power_origin = SteamPowerOrigin::None;
    }
    // Read the live local running identity without taking a launch/exit event.
    // The Steam card remains the existing source if a Steam game owns playback.
    let running_shortcut = current_running_shortcut(bp, f, steam_skin);
    if menu.retire_stale_running_shortcut(running_shortcut.as_ref(), route_fallback) {
        ui.ctx().request_repaint();
    }
    if let View::RunningNotes(_) = menu.view
        && (!steam_skin || f.app.demo || !menu.running_notes.as_ref().is_some_and(|n| n.matches(&f.app.state)))
    {
        // Drop all draft text and UI state, without writing, on change of account or launch.
        menu.set_view(View::Main);
        menu.focus.current = Some(route_fallback);
        menu.focus.by_pointer = false;
        menu.focus.moved = true;
        menu.fence_after_back(true);
    }
    let (t, s, now) = (f.t.clone(), f.s, f.now);
    let focused = !bp.chat_input_blocked && running_menu_input_focused(ui.ctx());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let window_scope = match menu.view {
        View::RunningGame(id) if focused && steam_skin && menu.closing.is_none()
            && bp.surface == super::PictureSurface::Drawer => WindowMenuScope::current(bp, f, id),
        _ => None,
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (can_switch_windows, switched_window, switch_failed) =
        if let Some(scope) = menu.game_windows.retire_unavailable(ui.ctx(), window_scope)
    {
        let result=menu.game_windows.poll(scope,ui.ctx());
        let switched = result == Some(true);
        let failed = result == Some(false);
        if failed {
            // A stale click/press must not activate the fallback row.
            menu.cancel_native_pad();
            menu.wait_pointer_up = true;
        }
        if std::mem::take(&mut menu.game_windows.restore_focus) && menu.dir.is_none() {
            menu.focus.current = Some(menu_id("running-windows"));
            menu.press = false;
        }
        if menu.dir.is_some() {
            menu.game_windows.recover_scope = None;
        }
        let fresh=menu.game_windows.fresh_plan(std::time::Instant::now());
        let frame=ui.ctx().cumulative_frame_nr();
        let key=Id::unique("w16-window-plan");
        ui.ctx().data_mut(|d|{
            if fresh{d.insert_temp(key,(frame,menu.game_windows.plan_generation));}else{d.remove::<(u64,u64)>(key);}
        });
        (switched||fresh||menu.game_windows.switching.is_some(),switched,failed)
    } else {
        (false,false,false)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let can_switch_windows = false;
    let immediate=menu_motion_immediate(ui.ctx(),f.app.prefs.bigpicture_instant_menus);
    let frame=ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|d|d.insert_temp(Id::unique("w16-menu-motion"),(frame,immediate)));
    let Some((e, animating)) = menu.position(now, steam_skin, immediate) else {
        // Recheck the same signed source at close, then allow the covered
        // page's normal registered-item/reveal fallback to own visible focus.
        let live_scope=menu_parent_scope(bp,f,ui.ctx());
        menu.observe_parent_scope(live_scope,&mut bp.focus.current);
        bp.focus.take_press();
        menu.restore_parent_focus(&mut bp.focus.current);
        ui.ctx().request_repaint();
        return;
    };
    if animating {
        ui.ctx().request_repaint();
    }
    let width = if steam_skin {
        steam_ui::main_menu::visible_drawer_width(screen, s, matches!(menu.view, View::RunningGame(_) | View::RunningShortcut(_)))
    } else {
        (560.0 * s).min(screen.width() * 0.92)
    };
    if bp.surface == super::PictureSurface::Drawer
        && retracted(menu.closing.is_some(), e, width, ui.ctx().pixels_per_point())
    {
        // Recheck the same signed source at close, then allow the covered
        // page's normal registered-item/reveal fallback to own visible focus.
        let live_scope=menu_parent_scope(bp,f,ui.ctx());
        menu.observe_parent_scope(live_scope,&mut bp.focus.current);
        bp.focus.take_press();
        menu.restore_parent_focus(&mut bp.focus.current);
        ui.ctx().request_repaint();
        return;
    }

    if !focused {
        if menu.is_force_quit() {
            menu.retire_stale_stop_review(false, false);
        }
        menu.blur();
        if let Some(command) = menu.take_force_cancel_command() {
            f.app.client.send(command);
        }
        if menu.view == View::Power && menu.guide_power_scope.is_some() {
            // A held pointer from the unfocused visit cannot cancel the
            // fresh presentation when the window becomes focused again.
            menu.wait_pointer_up = true;
        }
    }

    // Capability queries only run when this page is reachable; a snapshot is
    // read-only and never starts a bus operation by itself.
    let (mut power, mut same_power_request) = bp.power.snapshot_for_review(menu.submitted_power.as_ref());
    let show_host_power = menu.view == View::SystemPower
        || (steam_skin && !bp.in_game() && menu.view == View::Power);
    if show_host_power && power.supported && !power.loading && power.capabilities.is_none() {
        bp.power.probe();
        (power, same_power_request) = bp.power.snapshot_for_review(menu.submitted_power.as_ref());
    }
    let live_identity=MenuReviewIdentity::current(bp,f);
    if menu.power_return_scroll.as_ref().is_some_and(|b| {
        b.scope.identity != live_identity || !steam_skin || !focused
            || b.scope.parent != parent_scope
            || (b.child == View::ConfirmSystem(PowerAction::Sleep)
                && b.sleep_availability != power.confirm_availability(PowerAction::Sleep))
    }) {
        menu.invalidate_power_return();
    }
    let mut retired=false;
    // The generic review identity does not establish that the managed client
    // supervisor is still the one that was reviewed on the opening frame.
    if let View::ConfirmClient { restart } = menu.view
        && (!steam_skin || !client_row_ready(bp, f.app, restart) || menu.lifecycle_stamp.is_none()
            || menu.lifecycle_stamp != f.app.client_lifecycle_confirmation_stamp())
    {
        menu.leave_to_parent();
        menu.cancel_native_pad();
        menu.press=false;menu.dir=None;menu.wait_pointer_up=true;menu.cancelled=true;
        retired=true;
        ui.ctx().request_repaint();
    }
    if menu.view.confirm_id().is_some()&&!matches!(menu.view,View::ConfirmStop(_)){
        if menu.review_identity.is_some_and(|old|old!=live_identity){
            if matches!(menu.view,View::ConfirmSystem(_)){menu.retire_power_review();}else{
                menu.blur();menu.focus.current=Some(menu.view.default_item());menu.power_focus_touched=true;menu.wait_pointer_up=true;
            }
            retired=true;
        }else if menu.review_identity.is_none()&&!matches!(menu.view,View::ConfirmSystem(_)){
            // Existing external ask_leave entry captures the first review before paint.
            menu.review_identity=Some(live_identity);
        }
    }
    if matches!(menu.view,View::ConfirmSystem(_))&&
        (menu.review_identity!=Some(live_identity)||!menu.scoped_power.0.as_ref().is_some_and(|ticket|bp.power.review_is_current(ticket))){
        menu.retire_power_review();retired=true;
        f.actions.push(Action::Toast(t!("Power review expired. Review the action again.").into()));
    }
    if let Some(reason)=menu.submitted_power.as_ref().and_then(|t|t.rejection()){
        menu.submitted_power=None;
        f.actions.push(Action::Toast(power_review_reason(reason).into()));
        if menu.view==View::SystemPower{menu.focus.current=Some(menu_id("back"));menu.cancelled=true;}
    }
    let same_power_request = same_power_request && menu.submitted_power.is_some();
    let returned_sleep_failure = menu.parent_sleep_failure(
        parent_scope, steam_skin && !bp.in_game(), same_power_request, &power,
    );
    let (review_state, download) = review_snapshot(menu.view, &f.app.state, &power);
    // Probe only while the switch could be visible/reviewed. Never execute from discovery.
    let desktop_target = (matches!(menu.view, View::Power | View::ConfirmDesktop)
        && !bp.in_game() && f.app.state.playing.is_none())
        .then(managed_desktop_switch_target).flatten();
    if menu.guide_pin_fence.as_ref().is_some_and(|fence| !fence.opener.row.matches_desktop_row(
        desktop_switch_intent(managed_desktop_session(), desktop_target.is_some()),
    )) {
        bp.apply_focus_event(super::focus_arbitrator::FocusEvent::CloseTopOverlay);
        ui.ctx().request_repaint();
        return;
    }
    if let View::ConfirmStop(id) = menu.view && menu.closing.is_none() {
        let live = StopScope::current(bp, f, id);
        let scope_current = menu.stop_review.is_some_and(|r| live == Some(r.scope) && r.source_current(bp));
        let route_current = menu.stop_review.is_some_and(|r| r.route.is_current(&f.app.state, id));
        menu.retire_stale_stop_review(scope_current, route_current);
        if let Some(command) = menu.take_force_cancel_command() {
            f.app.client.send(command);
        }
    }
    let was_power_review=matches!(menu.view,View::ConfirmSystem(_));
    let had_review_snapshot = menu.reviewed.is_some();
    let mut ready=!retired&&menu.review(&review_state,bp.in_game());
    let review_snapshot_started = !had_review_snapshot && menu.reviewed.is_some();
    if was_power_review && !matches!(menu.view,View::ConfirmSystem(_)){
        menu.retire_power_review();ready=false;
    }
    if matches!(menu.view,View::ConfirmSystem(_)) && menu.scoped_power.0.is_none(){
        menu.retire_power_review();ready=false;
    }
    if menu.view == View::ConfirmDesktop {
        if let Some(guard) = menu.desktop_switch.as_mut()
            && guard.permits(desktop_target.as_ref(), &f.app.state)
        {
            let modal_ready = guard.modal.review(DesktopSwitchReview::context(&f.app.state));
            ready &= modal_ready;
        } else {
            menu.blur();
            ready = false;
        }
    }
    let cancelled = menu.take_frame_cancellation();
    let (down, released) = ui.input(|i|
        (i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary)));
    let pointer_blocked = menu.pointer_quarantined(down, released);
    if cancelled || (pointer_blocked && released) { ui.ctx().request_repaint(); }
    let guide_reentry = menu.guide_pin_fence.is_some();
    let guide_stick_neutral = menu.stick == 0.0 && !menu.main_menu_stick_input;
    let guide_quiet_paint = menu.guide_pin_fence.as_mut().is_some_and(|fence| {
        let settled = !animating && ui.is_enabled() && ui.is_visible()
            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
        fence.ready(settled, guide_stick_neutral && ui.input(guide_pin_controls_neutral))
    });
    // Native drawing registers an exact visible clip only on an active
    // paint. Offer it solely on a settled, input-free frame; the fence below
    // still prevents dispatch on that frame.
    let active = (!guide_reentry || guide_quiet_paint)
        && !cancelled && !pointer_blocked && focused && menu.closing.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let active = active && !switched_window && !switch_failed && menu.game_windows.switching.is_none();

    // Native footer authority comes from this actually visible and settled menu paint.
    menu.native_footer_ready = bp.surface == super::PictureSurface::Drawer && active && !retired && !animating
        && ui.is_enabled() && ui.is_visible() && ui.clip_rect().is_positive();
    let cue_before = menu.focus.current;
    let cue_direction = menu.dir.is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let guide_origin = menu.arm_running_guides(
        bp, ui, f, active && steam_skin && !animating, down, released,
    );
    let _owned_cues = super::nav_sound::mute_generic_focus_cues(ui.ctx());
    let action = if steam_skin {
        let is_ingame_drawer = bp.surface == super::PictureSurface::Drawer;
        // The same persisted Interface accessibility value used by QAM.
        // Read once from the actual Settings cache, not Decky/FPS style keys.
        let (accessibility_high_contrast, accessibility_text_scale) = {
            let acc = bp.settings.ensure_accessibility_loaded();
            (acc.high_contrast, acc.ui_text_scale_pct)
        };
        let standard_launcher = bp.surface == super::PictureSurface::Launcher
            && !accessibility_high_contrast && accessibility_text_scale == 100;
        let full_screen = ui.max_rect();
        let (overlay_screen, overlay_scale, overlay_picture_scale) = steam_launcher_overlay_layout(
            full_screen,
            screen,
            s,
            picture_scale,
            ui.ctx().pixels_per_point(),
            standard_launcher,
        );
        if let View::RunningRecording(id) = menu.view {
            let (dir, press) = menu.take_navigation(active);
            if menu.running_recorder.draw(ui, f.app, id, dir, press, active, f.now) {
                menu.return_from_running_recording(
                    &f.app.state, id, f.app.state.game_exit_status(id), route_fallback,
                );
                ui.ctx().request_repaint();
            }
            None
        } else if let View::RunningNotes(id) = menu.view {
            let (dir, press) = menu.take_navigation(active);
            if menu.running_notes.as_mut().is_some_and(|n| n.draw(ui, overlay_screen, overlay_scale, &f.app.state, dir, press, active)) {
                // Explicit discard/save or no draft. Restore the exact child opener only while the same launch is live.
                if menu.running_card_current(&f.app.state, id) {
                    menu.set_view(View::RunningGame(id));
                    menu.focus.current = Some(menu_id("running-notes"));
                } else {
                    menu.set_view(View::Main);
                    menu.focus.current = Some(route_fallback);
                    menu.focus.by_pointer = false;
                    menu.focus.moved = true;
                    menu.fence_after_back(true);
                }
                ui.ctx().request_repaint();
            }
            None
        } else if matches!(menu.view, View::Main | View::RunningGame(_) | View::RunningShortcut(_)) {
            let settings_update_pending = !f.app.demo && !f.app.exiting
                && cached_settings_update_available(ui.ctx());
            let model = build_main_menu_model(bp, f.app, can_switch_windows, settings_update_pending);
            let chrome_geometry = chrome_body
                .filter(|_| standard_launcher)
                .zip(steam_ui::chrome::root_launcher_geometry_scale(ui.ctx()));
            let (menu_screen, menu_scale, chrome_body) = chrome_geometry.map_or(
                (overlay_screen, overlay_scale, None),
                |(body, scale)| (screen, scale, Some(body)),
            );
            let idle_grid = if menu.view == View::Main && bp.surface == super::PictureSurface::Launcher
                && model.running_game.is_none() && running_shortcut.is_none()
            {
                match chrome_body {
                    Some(body) => steam_ui::main_menu::IdleLauncherGrid::from_chrome_body(body, menu_scale),
                    None => steam_ui::main_menu::IdleLauncherGrid::responsive(
                        full_screen, overlay_screen, overlay_picture_scale,
                    ),
                }
            } else {
                None
            };
            root_glass_motion(ui.ctx(), DrawerEdge::Left, menu.opened, now, menu.closing,
                Menu::slide_secs(steam_skin), immediate);
            // Only this draw may describe the current signed native job. No
            // action, worker target, amount or rate travels with the label.
            menu.main_menu_selection.download_phase = if active && menu.view == View::Main
                && !is_ingame_drawer && !menu.parent_retired && menu.closing.is_none()
                && !bp.pin_modal_open() && !f.app.login.cancelling && f.app.login.signing_in.is_none()
                // The avatar's generation is not the native transfer's login epoch.
                && parent_scope.menu.owner == f.app.state.steam_id
                && parent_scope.menu.login == f.app.state.launch_epoch
                && parent_scope.menu.owner != 0 && parent_scope.menu.login != 0
            {
                steam_ui::chrome::menu_download_phase(f)
            } else { None };
            menu.draw_steam_main(
                ui,
                menu_screen,
                menu_scale,
                e,
                now,
                active,
                is_ingame_drawer,
                &model,
                running_shortcut.as_ref(),
                idle_grid,
                chrome_body,
                parent_scope.menu,
                accessibility_high_contrast,
            )
                .map(|target| map_main_menu_target(target, &f.app.state))
        } else {
            show_steam_modal(
                bp,
                &mut menu,
                ui,
                f,
                overlay_screen,
                overlay_scale,
                overlay_picture_scale,
                e,
                focused,
                active,
                download,
                ready,
                review_snapshot_started,
                &power,
                returned_sleep_failure,
                desktop_target.is_some(),
            )
        }
    } else {
        let (panel, outside) = drawer_panel_on_edge(ui, &t, screen, width, s, e, "bp-menu", DrawerEdge::Left);
        if active && outside && menu.dismiss_outside(now) {
            ui.ctx().request_repaint();
        }
        let pad = (28.0 * s).min(width * 0.12);
        let header_height = (106.0 * s).min(panel.height() * 0.4);
        let header = Rect::from_min_max(panel.min, pos2(panel.right(), panel.top() + header_height));
        ui.painter().hline(header.x_range(), header.bottom(), Stroke::new(1.0, t.surface_hover));

        let footer = menu_footer(panel, s, menu.view);
        let viewport = Rect::from_min_max(pos2(panel.left(), header.bottom()), footer.right_top());
        let body_clip = viewport.intersect(screen);
        let body_ui = clipped_child(ui, viewport, body_clip);
        let top = viewport.top() - menu.scroll.pos;
        // AuroraDefault has its own real Back row, not the Steam Cancel ID.
        if menu.view == View::Power && menu.focus.current == Some(menu_id("power-cancel")) {
            menu.focus.current = Some(menu_id("back"));
        }
        ui.input(|i| menu.keyboard(now, &i.raw.events));
        let (dir, press) = menu.take_navigation(active);
        let previous = menu.focus.current;
        menu.focus.begin_drawer(ui, dir, press, |_| false, menu.view == View::Main);
        let span = Rangef::new(panel.left() + pad, panel.right() - pad);
        legacy_status_header(bp, ui, f, header.shrink2(vec2(pad, 0.0)), header.intersect(screen));
        let mut rows = DrawerRows {
            ui: &body_ui,
            theme: &t,
            focus: &mut menu.focus,
            clip: body_clip,
            span,
            y: top + 16.0 * s,
            s,
            active,
            place: Place::Page,
            open_style: false,
        };
        let mut action = match menu.view {
            View::Main => main_rows(&mut rows, &f.app.state, f.app.qam_identity_epochs()),
            View::Power => power_rows(&mut rows, bp.is_windowed(), bp.in_game(), &power, desktop_target.is_some()),
            View::SystemPower => system_power_rows(&mut rows, &power),
            view => confirm_rows(
                &mut rows,
                f,
                view,
                menu.stop_review.map(|r| r.route),
                download,
                ready && dir.is_none(),
                press.then_some(previous).flatten(),
                &power,
            ),
        };
        let height = rows.y - top + 10.0 * s;
        if let View::ConfirmStop(id) = menu.view {
            let live = StopScope::current(bp, f, id);
            let frame = ui.ctx().cumulative_frame_nr();
            let full = active && ready && e >= 0.999 && top >= body_clip.top() - 0.01
                && rows.y <= body_clip.bottom() && menu.scroll.pos.abs() < 0.01;
            let neutral = !press && dir.is_none() && menu.key_down.is_none()
                && menu.pad_target.is_none() && action.is_none()
                && ui.input(|i| !i.pointer.any_down() && !i.pointer.any_released());
            if let Some(review) = &mut menu.stop_review {
                let neutral = neutral && review.source_neutral(bp)
                    && (review.force_quit.is_none() || ui.input(|i| {
                        !i.key_down(egui::Key::Enter) && !i.key_down(egui::Key::Space)
                            && !i.key_released(egui::Key::Enter) && !i.key_released(egui::Key::Space)
                    }));
                let live = live.filter(|_| review.source_current(bp));
                review.observe(live, frame, now, full && now >= review.opened + 0.5, neutral);
                if (matches!(&action, Some(MenuAction::Stop(_)))
                    || (review.route.information().is_some() && matches!(&action, Some(MenuAction::Cancel))))
                    && !review.fresh(live, frame)
                {
                    action = None;
                }
            } else if matches!(&action, Some(MenuAction::Stop(_))) {
                action = None;
            }
        }
        if menu.view == View::Main && footer.is_positive() {
            let clip = footer.intersect(screen);
            let footer_ui = clipped_child(ui, footer, clip);
            footer_ui.painter().hline(footer.x_range(), footer.top(), Stroke::new(1.0, t.surface_hover));
            let mut footer_rows = DrawerRows {
                ui: &footer_ui, theme: &t, focus: &mut menu.focus, clip, span,
                y: footer.top() + 12.0 * s, s, active, place: Place::Bar, open_style: false,
            };
            if footer_exit(&mut footer_rows, bp.in_game()) {
                action = Some(if bp.in_game() {
                    MenuAction::Leave
                } else {
                    MenuAction::View(View::ConfirmLeave { from_power: false })
                });
            }
        }
        let default = if menu.view == View::Power { menu_id("back") }
            else if menu.stop_information() { menu_id("stop-information-back") }
            else { menu.view.default_item() };
        menu.focus.end(&[default], default);
        scroll_body(
            &body_ui,
            &menu.focus,
            &mut menu.scroll,
            viewport,
            height,
            std::mem::take(&mut menu.stick) * 44.0 * s,
            active,
        );
        menu.focus.paint_ring(ui, &t, s, 10.0 * s, body_clip);
        action
    };

    // The signed account-generation witness may be retired asynchronously
    // while a row is being painted. No result of that presentation survives.
    let live_scope=menu_parent_scope(bp,f,ui.ctx());
    if live_scope!=parent_scope {
        menu.observe_parent_scope(live_scope,&mut bp.focus.current);
        bp.menu=Some(menu);
        ui.ctx().request_repaint();
        return;
    }

    if let Some(fence) = &menu.guide_pin_fence {
        let row = fence.opener.row.id();
        if menu.focus.exists(row) {
            menu.focus.current = Some(row);
            menu.focus.by_pointer = false;
        }
        if guide_quiet_paint && active {
            // Check the real renderer's enabled and fully visible row on
            // this paint, never the selector's fallback (or a stale clip).
            if menu.focus.reader_visible_focus(ui.ctx()) != Some(row) {
                bp.apply_focus_event(super::focus_arbitrator::FocusEvent::CloseTopOverlay);
                ui.ctx().request_repaint();
                return;
            }
            menu.guide_pin_fence = None;
        }
        bp.menu = Some(menu);
        ui.ctx().request_repaint();
        return; // no dispatch, even on the neutral arming paint
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if f.app.resume.as_ref().is_some_and(|m| m.preparing() || m.has_pending()) {
        // A sleep event can arrive between frame input and dispatch.
        ui.ctx().request_repaint();
        return;
    }
    let action = action.filter(|_| active).filter(|action| {
        // Reobserve the producer after painting; a row held from a prior
        // shortcut/account/surface cannot follow a replacement, even if named alike.
        match action {
            MenuAction::ResumeRunningGame(id) =>
                return steam_skin && menu.admits_running_resume(&f.app.state, bp.playback, bp.in_game(), *id),
            MenuAction::View(View::RunningShortcut(identity)) =>
                return menu.view == View::Main
                    && current_running_shortcut(bp, f, steam_skin).is_some_and(|r| r.identity == *identity),
            MenuAction::ResumeShortcut(identity) =>
                return menu.view == View::RunningShortcut(*identity) && bp.in_game()
                    && current_running_shortcut(bp, f, steam_skin).is_some_and(|r| r.identity == *identity && r.in_game),
            MenuAction::ShortcutDetails(identity) =>
                return menu.view == View::RunningShortcut(*identity) && !bp.in_game()
                    && current_running_shortcut(bp, f, steam_skin).is_some_and(|r|
                        r.identity == *identity && !r.in_game && r.details_available),
            MenuAction::RunningController(id) | MenuAction::RunningNotes(id)
            | MenuAction::RunningRecording(id) =>
                return !f.app.demo && !f.app.exiting && menu.running_controls_card(&f.app.state, *id).is_some(),
            MenuAction::SaveRunningRecording(launch, _) =>
                return menu.running_controls_card(&f.app.state, launch.1).is_some(),
            #[cfg(target_os = "linux")]
            MenuAction::OpenRunningRecordingMedia(launch) =>
                return menu.running_controls_card(&f.app.state, launch.1).is_some(),
            _ => {}
        }
        let expected = match action {
            MenuAction::System(kind) => View::ConfirmSystem(*kind),
            MenuAction::Stop(id) => View::ConfirmStop(*id),
            MenuAction::ManagedDesktop => View::ConfirmDesktop,
            MenuAction::SignOut => View::ConfirmSignOut,
            MenuAction::Quit => View::ConfirmQuit,
            MenuAction::ClientLifecycle(restart) => View::ConfirmClient { restart: *restart },
            // An in-game Return closes only the overlay. Leaving the launcher
            // (including unmanaged desktop) must recheck the displayed queue.
            MenuAction::Leave if !bp.in_game() => match menu.view {
                v @ View::ConfirmLeave { .. } => v,
                _ => return false,
            },
            _ => return true,
        };
        let stop_ready = match expected {
            View::ConfirmStop(id) => menu.stop_review.is_some_and(|review| {
                review.source_neutral(bp)
                    && review.fresh(StopScope::current(bp, f, id).filter(|_| review.source_current(bp)), ui.ctx().cumulative_frame_nr())
            }),
            _ => true,
        };
        let identity_ready=matches!(expected,View::ConfirmStop(_))
            || menu.review_identity==Some(MenuReviewIdentity::current(bp,f));
        let power_ready=!matches!(expected,View::ConfirmSystem(_))||
            menu.scoped_power.0.as_ref().is_some_and(|ticket|bp.power.review_is_current(ticket));
        let valid=ready&&stop_ready&&identity_ready&&power_ready
            &&menu.permits_dispatch(expected,&f.app.state,&bp.power.snapshot(),bp.in_game());
        if !valid&&matches!(expected,View::ConfirmSystem(_)){
            menu.retire_power_review();
        }
        if !valid { ui.ctx().request_repaint(); }
        valid
    });
    if active {
        use super::nav_sound::{Cue, play_input_cue};
        let cue = match &action {
            Some(MenuAction::Cancel) => Some(Cue::Back),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Some(MenuAction::RunningGuides(..) | MenuAction::RunningGuidesUnavailable(..)) => None,
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            Some(MenuAction::RunningGuidesNoticeUnavailable) => None,
            Some(MenuAction::RunningAchievements(..)) => None,
            Some(_) => Some(Cue::Confirm),
            None if cue_direction && menu.focus.moved && menu.focus.current != cue_before => Some(Cue::FocusMove),
            None => None,
        };
        if let Some(cue) = cue {
            play_input_cue(ui.ctx(), cue, menu.nav_sounds && ui.is_enabled() && ui.is_visible());
        }
    }
    match action {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(MenuAction::RunningGuides(id, generation)) => {
            if let Some(origin) = guide_origin.filter(|origin| {
                origin.app() == id && Some(origin.generation()) == generation
            }) {
                if super::screens::hub_reader::open_from_running(bp, ui, f, id, origin) {
                    super::nav_sound::play_input_cue(
                        ui.ctx(), super::nav_sound::Cue::Confirm, menu.nav_sounds,
                    );
                    // Do not put the taken menu back over the new Pages surface.
                    return;
                }
                if menu.running_card_current(&f.app.state, id)
                    && RunningGuidesOrigin::input_visible(bp, ui, f)
                {
                    let reason = native_running_guides(&f.app.state, id)
                        .err().unwrap_or(steam_ui::main_menu::RunningGuidesBlock::Session);
                    f.actions.push(Action::Toast(reason.label(t!("Guides"))));
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Some(MenuAction::RunningGuidesUnavailable(id, reason)) => {
            // A and the primary contact close through the same painted row
            // gate. This row can explain, but can never open a reader.
            if menu.view == View::RunningGame(id) && menu.running_card_current(&f.app.state, id)
                && RunningGuidesOrigin::input_visible(bp, ui, f)
                && native_running_guides(&f.app.state, id) == Err(reason)
            {
                f.actions.push(Action::Toast(reason.label(t!("Guides"))));
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Some(MenuAction::RunningGuidesNoticeUnavailable) => {}
        #[cfg(target_os = "linux")]
        Some(MenuAction::CurrentGameMedia(id)) => {
            if open_running_drawer_child(&mut menu, bp, ui, f, id, RunningDrawerChild::CurrentGameMedia) {
                return;
            }
        }
        Some(MenuAction::RunningDetails(id)) => {
            if open_running_drawer_child(&mut menu, bp, ui, f, id, RunningDrawerChild::Details) {
                return;
            }
        }
        Some(MenuAction::RunningController(id)) => {
            if let Some(origin)=RunningControllerOrigin::from_row(&menu,bp,ui,f,id,active) {
                let opener = RunningCardScope::current(&f.app.state, id)
                    .and_then(|scope| GuidePinOpener::capture(&menu, bp, ui, f, active, GuidePinRow::Controller(scope)));
                if bp.gate_pin_surface(super::system::family_pin::RestrictedSurface::Settings) {
                    remember_guide_pin(bp, opener);
                    ui.ctx().request_repaint();
                    return; // A denied route cannot leave an actionable return ticket.
                }
                bp.running_controller_return=None;
                bp.running_controller_pending=None;
                bp.open(Page::Controller(id),now);
                if origin.root_child_current(bp) && bp.page_focus_epoch==origin.source_visit.wrapping_add(1) {
                    bp.running_controller_return=Some(origin);
                    ui.ctx().request_repaint();
                    return; // The Controller page owns input, not the taken menu.
                }
            }
        }
        Some(MenuAction::RunningAchievements(id, notice)) => {
            // Offline/reconnecting still permits the existing owner-scoped cached page.
            // A stale paint or invalid session must not open it.
            if notice != Some(steam_ui::main_menu::RunningGuidesBlock::Session)
                && running_achievement_notice(&f.app.state, id, f.app.demo || f.app.exiting) == notice
                && let Some(origin)=RunningAchievementOrigin::from_row(&menu,bp,ui,f,id,active)
                && origin.open(bp,ui,f){
                super::nav_sound::play_input_cue(ui.ctx(),super::nav_sound::Cue::Confirm,menu.nav_sounds);
                return; // exact running page now owns the input, not the old menu
            }
        }
        Some(MenuAction::View(view)) => {
            if matches!(view, View::ConfirmLeave { .. } | View::ConfirmDesktop) {
                let opener = GuidePinRow::desktop_opener(&menu, view)
                    .and_then(|row| GuidePinOpener::capture(&menu, bp, ui, f, active, row));
                if gate_desktop_switch(bp, f.actions, super::pin_modal::current_unix_secs()) {
                    remember_guide_pin(bp, opener);
                    ui.ctx().request_repaint();
                    return;
                }
            }
            // Both skins refresh on entry, even if a pre-sleep capability
            // snapshot exists. A probe never acknowledges an uncertain action.
            if view == View::SystemPower || (steam_skin && !bp.in_game() && view == View::Power) {
                bp.power.probe_on_open();
            }
            let scoped=if let View::ConfirmSystem(kind)=view{
                let Some(ticket)=bp.power.review_power(kind)else{
                    f.actions.push(Action::Toast(t!("Power action unavailable.").into()));
                    menu.focus.current=Some(menu.view.default_item());menu.power_focus_touched=true;
                    menu.press=false;menu.pad_target=None;menu.wait_pointer_up=true;menu.cancelled=true;
                    bp.power.probe();bp.menu=Some(menu);ui.ctx().request_repaint();return;
                };
                bp.power.clear_outcome();Some(ticket)
            }else{None};
            // Cancel/blur/stale paths derive the restored row from the view.
            if view == View::ConfirmDesktop && desktop_target.is_none() { return; }
            let running_scope = match view {
                View::RunningGame(id) => {
                    let Some(scope) = RunningCardScope::current(&f.app.state, id) else {
                        bp.menu = Some(menu);
                        ui.ctx().request_repaint();
                        return;
                    };
                    Some(scope)
                }
                _ => None,
            };
            let stop_target = match view {
                View::ConfirmStop(id) => {
                    if matches!(menu.view, View::RunningGame(_)) && !menu.running_card_current(&f.app.state, id) {
                        menu.retire_stale_running_card_to_route(&f.app.state, steam_skin, route_fallback);
                        bp.menu = Some(menu);
                        ui.ctx().request_repaint();
                        return;
                    }
                    let Some(target) = StopScope::current(bp, f, id)
                        .and_then(|scope| GameStopReview::capture_with_info(&f.app.state, id).map(|route| (scope, route))) else {
                        f.actions.push(Action::Toast(t!("Unavailable").into()));
                        bp.menu = Some(menu);
                        ui.ctx().request_repaint();
                        return;
                    };
                    Some(target)
                }
                _ => None,
            };
            let guide_power = if menu.view == View::Main && view == View::Power {
                guide_power_scope(bp, f, steam_skin)
            } else { None };
            menu.open_action_view(view, steam_skin);
            if guide_power.is_some() {
                menu.guide_power_scope = guide_power;
            }
            if let Some(scope) = running_scope {
                menu.running_origin = Some(scope);
            }
            if let View::ConfirmClient { restart } = view {
                // Capture the opening frame too. A same-account relog or a start/stop
                // between opening and first paint must invalidate the old prompt.
                menu.lifecycle_stamp = f.app.client_lifecycle_confirmation_stamp();
                if menu.lifecycle_stamp.is_some() && client_row_ready(bp, f.app, restart) {
                    menu.reviewed = Some(review_snapshot(view, &f.app.state, &power).0);
                } else {
                    menu.leave_to_parent();
                    menu.wait_pointer_up=true;menu.cancelled=true;
                }
            }
            if menu.view==view {
                if view.confirm_id().is_some()&&!matches!(view,View::ConfirmStop(_)){
                    menu.review_identity=Some(MenuReviewIdentity::current(bp,f));
                }
                menu.scoped_power.0=scoped;
            }else if let Some(ticket)=scoped{
                ticket.revoke();
            }
            if let Some((scope, route)) = stop_target {
                menu.stop_review = Some(StopReview { scope, route, from_detail: false, force_quit: None, opened: now,
                    opened_frame: ui.ctx().cumulative_frame_nr(), presented: None });
            }
            if view == View::ConfirmDesktop {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                crate::odin_session::sample_controller_handoff(&f.app._rt, "review-desktop-switch");
                menu.desktop_switch = desktop_target.map(|target| DesktopSwitchReview::new(target, &f.app.state));
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::Cancel) => {
            menu.leave_to_parent();
            if let Some(command) = menu.take_force_cancel_command() {
                f.app.client.send(command);
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::System(action)) => {
            // Only the originally reviewed ticket may be admitted. Taking it
            // before set_view prevents cancelling a successfully queued clone.
            if let Some(ticket)=menu.scoped_power.0.take(){
                match bp.power.perform_scoped(action,ticket.clone()){
                    Ok(())=>{
                        menu.submitted_power=Some(ticket);
                        menu.submit_system_request(action,|_|true,||{});
                        menu.arm_parent_sleep_readout(parent_scope);
                    }
                    Err(reason)=>{
                        if reason!=PowerReviewRejection::AlreadySubmitted{ticket.revoke();}
                        menu.retire_power_review();
                        f.actions.push(Action::Toast(power_review_reason(reason).into()));
                        bp.power.probe();
                    }
                }
            }else{menu.retire_power_review();}
            ui.ctx().request_repaint();
        }
        Some(MenuAction::Tab(tab)) => {
            if tab == Tab::Store
                && bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Store)
            {
                let opener = GuidePinOpener::capture(&menu, bp, ui, f, active, GuidePinRow::Store);
                bp.switch_tab(tab, now, true);
                remember_guide_pin(bp, opener);
                ui.ctx().request_repaint();
                return;
            }
            menu.navigated = true;
            bp.switch_tab(tab, now, true);
            menu.closing = Some(now);
        }
        Some(MenuAction::Page(page)) => {
            let restricted = match &page {
                Page::Settings => {
                    bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings)
                }
                Page::StoreApp(_) | Page::Cart | Page::DiscoveryQueue(_) | Page::Market(_) => {
                    bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Store)
                }
                _ => false,
            };
            if restricted {
                let opener = (page == Page::Settings).then(|| {
                    GuidePinOpener::capture(&menu, bp, ui, f, active, GuidePinRow::Settings)
                }).flatten();
                bp.open(page, now);
                remember_guide_pin(bp, opener);
                ui.ctx().request_repaint();
                return;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if page == Page::Media(0) && open_idle_media_drawer_child(&menu, bp, ui, f, active) {
                return;
            }
            open_selected_menu_page(&mut menu, bp, page, now);
        }
        Some(MenuAction::RunningNotes(id)) => {
            if let Some(scope) = menu.running_controls_card(&f.app.state, id) {
                if has_running_overlay(f.app, id) {
                    f.app.overlay.open_for_game_request(ui.ctx());
                    f.app.overlay.open_ingame_panel(super::steam_skin_overlay::OverlayMenuItem::Notes, id);
                    menu.closing = Some(now);
                } else {
                    menu.set_view(View::RunningNotes(id));
                    menu.running_notes = Some(RunningNotesEditor::new(scope));
                }
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::RunningRecording(id)) => {
            // Navigation alone grants no recording or audio permission.
            let identity = (f.app.state.steam_id, id, f.app.state.playing_revision);
            if active && steam_skin && menu.closing.is_none()
                && matches!(menu.view, View::RunningGame(current) if current == id)
                && menu.running_controls_card(&f.app.state, id).is_some()
                && super::signed_recording_owner(f.app) == Some(identity.0)
                && id != 0 && identity.2 != 0 && f.app.state.playing == Some(id)
                && f.app.state.launching.is_none() && !bp.recording_drawer_blocked()
            {
                match running_recording_destination(bp.surface, has_running_overlay(f.app, id),
                    identity, super::recording_identity(f.app)) {
                    Some(RunningRecordingDestination::Overlay) => {
                        f.app.overlay.open_for_game_request(ui.ctx());
                        f.app.overlay.open_ingame_panel(super::steam_skin_overlay::OverlayMenuItem::GameRecording, id);
                        menu.closing = Some(now);
                    }
                    Some(RunningRecordingDestination::Settings) => {
                        if bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings) {
                            bp.open(Page::Settings, now);
                            ui.ctx().request_repaint();
                            return;
                        }
                        if open_running_drawer_child(&mut menu, bp, ui, f, id, RunningDrawerChild::RecordingSettings) {
                            return;
                        }
                    }
                    None => f.actions.push(Action::Toast(t!("Unavailable").into())),
                }
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::SaveRunningRecording(launch, ticket)) => {
            use crate::app::client_lifecycle::RecordingSurface;
            if super::recording_identity(f.app) == Some(launch)
                && menu.running_controls_card(&f.app.state, launch.1).is_some()
                && !bp.recording_drawer_blocked()
                && super::recording_controls(f.app, RecordingSurface::RunningMenu).sealed_ticket == Some(ticket)
                && let Err(reason) = super::request_recording_control(
                    f.app, RecordingSurface::RunningMenu, super::RecordingUiAction::SaveRecent)
            {
                f.actions.push(Action::Toast(i18n::tr(reason).into()));
            }
            ui.ctx().request_repaint();
        }
        #[cfg(target_os = "linux")]
        Some(MenuAction::OpenRunningRecordingMedia(launch)) => {
            use crate::app::client_lifecycle::RecordingSurface;
            if menu.running_controls_card(&f.app.state, launch.1).is_some() && !bp.recording_drawer_blocked()
                && running_saved_receipt_current(launch, super::recording_identity(f.app),
                    super::recording_controls(f.app, RecordingSurface::RunningMenu).recent)
            {
                if open_running_drawer_child(&mut menu, bp, ui, f, launch.1, RunningDrawerChild::RecordingMedia) {
                    return;
                }
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::SwitchRunningWindow(id)) => {
            if menu.running_card_current(&f.app.state, id) && f.app.state.playing == Some(id) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if running_menu_input_focused(ui.ctx())
                    && let Some(scope) = WindowMenuScope::current(bp, f, id)
                {
                    menu.game_windows.request_switch(scope, ui.ctx());
                }
            }
        }
        Some(MenuAction::QuickAccess) => {
            bp.open_quick_access(ui.ctx(), quick_access::Section::System, now);
            return;
        }
        Some(MenuAction::Fullscreen) => bp.toggle_fullscreen(ui.ctx()),
        Some(MenuAction::ResumeRunningGame(_)) => {
            // Admission above guarantees the overlay already belongs to the
            // displayed launch. Do not route the row through global Leave.
            bp.leave(ui.ctx());
            ui.ctx().request_repaint();
            return;
        }
        Some(MenuAction::ResumeShortcut(identity)) => {
            // The existing native shortcut resume closes the overlay only;
            // this path must never turn into a launcher exit or new launch.
            if bp.in_game() && current_running_shortcut(bp, f, steam_skin)
                .is_some_and(|running| running.identity == identity && running.in_game)
            {
                bp.leave(ui.ctx());
                ui.ctx().request_repaint();
                return;
            }
        }
        Some(MenuAction::ShortcutDetails(identity)) => {
            if !bp.in_game() && current_running_shortcut(bp, f, steam_skin)
                .is_some_and(|running| running.identity == identity && !running.in_game && running.details_available)
                && super::shortcuts::open_shortcut_detail(bp, ui, f, identity.owner, identity.key)
            {
                return;
            }
        }
        Some(MenuAction::Leave) => {
            if gate_desktop_switch(bp, f.actions, super::pin_modal::current_unix_secs()) {
                ui.ctx().request_repaint();
                return;
            }
            bp.leave(ui.ctx());
            ui.ctx().request_repaint();
            return;
        }
        Some(MenuAction::Stop(id)) => {
            if let Some(command) = menu.confirmed_stop(id, &f.app.state, now, ready) {
                f.app.client.send(command);
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::SignOut) => {
            bp.leave(ui.ctx());
            if !f.app.demo {
                f.app.client.send(Command::LogOut);
            }
            ui.ctx().request_repaint();
            return;
        }
        Some(MenuAction::ManagedDesktop) => {
            if !ready || bp.in_game() || gate_desktop_switch(bp, f.actions, super::pin_modal::current_unix_secs()) {
                return;
            }
            let target = menu.desktop_switch.take()
                .and_then(|guard| guard.confirm(desktop_target.as_ref(), &f.app.state));
            let switched = target.is_some_and(|(launcher, handoff)| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { bp.odin.switch_managed_desktop(&f.app._rt, &launcher, &handoff) }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                {
                    // No process-local Odin guard; still require a real passthrough readback.
                    super::system::power::request_managed_desktop_switch(&launcher, &handoff,
                        || super::system::power::desktop_mode_receipt(&f.app._rt)).is_ok()
                }
            });
            if switched {
                bp.handoff_tap = None;
                bp.queued.clear();
                bp.modal_keys.clear();
                bp.pointer_hint = None;
                let _ = bp.focus_arbitrator.close_all_overlays();
                // Use the ordinary viewport-close path only AFTER the existing
                // wrapper acknowledged and we verified the published intent.
                f.app.exiting = true;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            f.actions.push(Action::Toast(format!("{}: {}", t!("Switch to Desktop"), t!("Unavailable"))));
            menu.leave_to_parent();
            ui.ctx().request_repaint();
        }
        Some(MenuAction::ClientLifecycle(restart)) => {
            let permitted = steam_skin && client_row_ready(bp, f.app, restart) && menu.lifecycle_stamp.is_some()
                && menu.lifecycle_stamp == f.app.client_lifecycle_confirmation_stamp();
            // Consume the original focus/confirmation before calling the host. Refusal,
            // timeout and success all need a new explicit review before another request.
            menu.leave_to_parent();
            menu.wait_pointer_up = true;
            if permitted {
                let queued = f.app.request_client_lifecycle(restart).is_ok();
                let label = if restart { t!("Restart Steam") } else { t!("Quit Aurora") };
                f.actions.push(Action::Toast(format!("{label}: {}", if queued { t!("Queued") } else { t!("Unavailable") })));
            }
            ui.ctx().request_repaint();
        }
        Some(MenuAction::Quit) => {
            // The legacy desktop Quit route never substitutes for a managed client request.
            if native_managed_client_rows() {
                menu.leave_to_parent();
                ui.ctx().request_repaint();
                bp.menu = Some(menu);
                return;
            }
            // If an active or queued download is running, delegate to SteamApp's
            // unified exit-confirmation guard (Contract D / L08.14) instead of
            // quitting immediately.
            if BigPicture::has_active_downloads(&f.app.state) {
                f.app.request_exit(ui.ctx());
                ui.ctx().request_repaint();
                return;
            }
            // Only confirm_rows can emit Quit.
            f.app.exiting = true;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        None => {}
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if switched_window {
        // Let the layer observe a verified choice before removing this menu,
        // including when instant menus finish on the next draw.
        menu.switched_window_revision = Some(f.app.state.playing_revision);
        menu.closing = Some(now);
        ui.ctx().request_repaint();
    }
    if active && menu.closing.is_some() {
        ui.ctx().request_repaint();
    }
    if let Some(command) = menu.take_force_cancel_command() {
        f.app.client.send(command);
    }
    bp.menu = Some(menu);
}

// Called after the normal row, owner, contact and restricted-page gates.
// Reconfirming global Media closes only the drawer. Keep its parent focus
// and the original history entry for the next Back.
fn open_selected_menu_page(menu: &mut Menu, bp: &mut BigPicture, page: Page, now: f64) {
    menu.closing = Some(now);
    #[cfg(target_os = "linux")]
    if page == Page::Media(0) && bp.page() == page {
        return;
    }
    menu.navigated = true;
    bp.open(page, now);
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn w53_global_media_reconfirmation_closes_only_the_drawer() {
    let mut bp = BigPicture::default();
    bp.active = true;
    bp.surface = super::PictureSurface::Launcher;
    bp.open(Page::Game(42), 1.0);
    let state = client::State::default();
    let select_media = |menu: &mut Menu, bp: &mut BigPicture, now| {
        let MenuAction::Page(page) = map_main_menu_target(
            steam_ui::main_menu::MainMenuTarget::Media, &state,
        ) else { panic!("idle Media must map to the global page") };
        open_selected_menu_page(menu, bp, page, now);
    };
    let mut first = Menu::new(2.0);
    select_media(&mut first, &mut bp, 2.1);
    assert!(first.navigated && bp.page() == Page::Media(0));
    let stack = bp.stack.clone();
    let epoch = bp.page_focus_epoch;
    let mut again = Menu::new(3.0);
    again.parent_focus = Some(menu_id("media"));
    select_media(&mut again, &mut bp, 3.1);
    assert_eq!(again.closing, Some(3.1));
    assert!(!again.navigated);
    assert_eq!(again.parent_focus, Some(menu_id("media")));
    assert_eq!(bp.stack, stack);
    assert_eq!(bp.page_focus_epoch, epoch);
    bp.back(4.0);
    assert_eq!(bp.page(), Page::Game(42));
    bp.open(Page::Media(42), 5.0);
    let mut global = Menu::new(6.0);
    select_media(&mut global, &mut bp, 6.1);
    assert!(global.navigated && bp.page() == Page::Media(0));
    bp.back(7.0);
    assert_eq!(bp.page(), Page::Media(42));
    bp.switch_tab(Tab::Friends, 8.0, true);
    assert!(bp.stack.is_empty());
    assert_eq!(bp.tab, Tab::Friends);
}

enum MenuAction {
    View(View),
    /// Leave the current page/prompt for its parent, restoring remembered
    /// focus (used by Cancel and the System power page's Back row).
    Cancel,
    /// Queue a user-confirmed system action.
    System(PowerAction),
    Tab(Tab),
    Page(Page),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    RunningGuides(AppId, Option<u64>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    RunningGuidesUnavailable(AppId, steam_ui::main_menu::RunningGuidesBlock),
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    RunningGuidesNoticeUnavailable,
    RunningDetails(AppId),
    #[cfg(target_os = "linux")]
    CurrentGameMedia(AppId),
    RunningController(AppId),
    RunningAchievements(AppId, Option<steam_ui::main_menu::RunningGuidesBlock>),
    RunningNotes(AppId),
    RunningRecording(AppId),
    SaveRunningRecording(crate::app::client_lifecycle::RecordingIdentity, std::time::Instant),
    #[cfg(target_os = "linux")]
    OpenRunningRecordingMedia(crate::app::client_lifecycle::RecordingIdentity),
    SwitchRunningWindow(AppId),
    ResumeRunningGame(AppId),
    ResumeShortcut(steam_ui::main_menu::ShortcutRunningIdentity),
    ShortcutDetails(steam_ui::main_menu::ShortcutRunningIdentity),
    QuickAccess,
    Fullscreen,
    Leave,
    ManagedDesktop,
    Stop(AppId),
    ClientLifecycle(bool),
    SignOut,
    Quit,
}

fn main_rows(rows: &mut DrawerRows<'_>, state: &client::State, epochs: (u64, u64)) -> Option<MenuAction> {
    let mut action = None;
    if let Some(id) = state.playing {
        running_game(rows, state, id);
        if rows.menu_button(menu_id("game"), icons::PLAY, t!("Game details"), "", false) {
            action = Some(MenuAction::Page(Page::Game(id)));
        }
        let label = if GameStopReview::native_ticket_required(state, id) {
            if state.game_exit_status(id) == client::GameExitStatus::Available { t!("Stop game") }
            else { GameStopReview::status_text_in(rows.ui.ctx(), state, id, None, epochs, true) }
        } else { t!("Stop game") };
        if rows.menu_button(menu_id("stop"), icons::STOP, label, "", true) {
            action = Some(MenuAction::View(View::ConfirmStop(id)));
        }
        rows.separator();
    }
    let downloads = active_download_count(state);
    let online = state
        .friends
        .iter()
        .filter(|(id, relation)| {
            **relation == model::Relationship::Friend
                && state.personas.get(id).is_some_and(|p| p.steam_id == **id && friend_is_online(state, p))
        })
        .count();
    let downloads = (downloads > 0).then(|| downloads.to_string()).unwrap_or_default();
    let online = t!("{n} online", n = online);
    for (key, icon, tab, value) in [
        ("home", icons::HOUSE, Tab::Home, ""),
        ("library", icons::BOOKS, Tab::Library, ""),
        ("store", icons::STORE, Tab::Store, ""),
        ("downloads", icons::DOWNLOAD, Tab::Downloads, downloads.as_str()),
        ("friends", icons::USERS, Tab::Friends, online.as_str()),
    ] {
        if rows.menu_button(menu_id(key), icon, tab.label(), value, false) {
            action = Some(MenuAction::Tab(tab));
        }
    }
    // Only the explicit legacy navigation fixture has this row; the
    // production Steam Game Mode drawer never offers a profile route.
    #[cfg(test)]
    if let Some(owner) = super::identity::viewer(state)
        && rows.menu_button(menu_id("profile"), icons::USER_CIRCLE, t!("Profile"), "", false)
    {
        action = Some(MenuAction::Page(Page::Profile(owner)));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if state.online() && state.playing.is_none()
        && let Some(owner) = super::identity::viewer(state)
        && rows.menu_button(menu_id("broadcasts"), icons::MONITOR, t!("Broadcasts"), t!("Community"), false)
    {
        action = Some(MenuAction::Page(Page::Broadcasts(owner, None)));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if state.playing.is_none() && (state.online() || state.hub.has_news(state.steam_id,
        i18n::language().steam_name(), client::hub::NEWS_LIST, state.account == "demo"))
        && let Some(owner) = super::identity::viewer(state)
        && rows.menu_button(menu_id("community-news"), icons::NOTE, t!("News"), t!("Community"), false)
    {
        let games = crate::builtin::community_home::pad_news_games(state);
        let view = super::screens::community_news::View::Games(games.into());
        action = Some(MenuAction::Page(Page::CommunityNews(owner, view)));
    }
    if rows.menu_button(menu_id("quick-access"), icons::SLIDERS, t!("Quick Access"), "", false) {
        action = Some(MenuAction::QuickAccess);
    }
    if rows.menu_button(menu_id("settings"), icons::GEAR, t!("Settings"), "", false) {
        action = Some(MenuAction::Page(Page::Settings));
    }
    rows.separator();
    if rows.menu_button(menu_id("power"), icons::POWER, t!("Power"), icons::CARET_RIGHT, false) {
        action = Some(MenuAction::View(View::Power));
    }
    action
}

fn menu_footer(panel: Rect, s: f32, view: View) -> Rect {
    let height = if view == View::Main { (74.0 * s).min(panel.height() * 0.5) } else { 0.0 };
    Rect::from_min_max(pos2(panel.left(), panel.bottom() - height), panel.max)
}

fn footer_exit(rows: &mut DrawerRows<'_>, in_game: bool) -> bool {
    let (icon, label) = if in_game { (icons::PLAY, t!("Return to game")) } else { (icons::DESKTOP, t!("Exit Big Picture")) };
    rows.menu_button(menu_id("leave"), icon, label, "", false)
}

/// A registered logical row can remain offscreen for reveal or restoration.
/// For post-draw callers, require the actual full interactive rectangle from
/// this row in addition to the current focus registration. The frame broker
/// rechecks foreground ownership and reader opt-in before doing anything.
fn reader_row_visible(rect: Rect, clip: Rect, response: Rect) -> bool {
    rect.is_finite() && rect.is_positive()
        && clip.is_finite() && response.is_finite()
        && clip.contains_rect(rect) && response.contains_rect(rect)
}

pub(super) fn offer_presented_reader(
    ui: &Ui, focus: &Focus, active: bool, clip: Rect, id: Id, label: &str,
) {
    if !active || !ui.is_enabled() || !ui.is_visible() || ui.ctx().will_discard()
        || focus.current != Some(id) || !focus.exists(id)
    {
        return;
    }
    if let Some((rect, Place::Page)) = focus.focused()
        && let Some(response) = ui.ctx().read_response(id)
        && response.enabled()
        && reader_row_visible(rect, clip.intersect(ui.clip_rect()), response.interact_rect)
    {
        crate::bigpicture::focus::offer_reader_label(ui.ctx(), id, true, label);
    }
}

fn power_reader_label(id: Id, in_game: bool, system_page: bool) -> Option<&'static str> {
    if system_page {
        if id == menu_id("back") { return Some(t!("Back")); }
        return POWER_ACTIONS.into_iter().find(|&action| id == power_row_id(action)).map(power_action_label);
    }
    if in_game {
        return (id == menu_id("leave")).then(|| t!("Return to game"));
    }
    for (key, label) in [
        ("signout", t!("Change Account")), ("exit-big-picture", t!("Exit Big Picture Mode")),
        ("quit-client", t!("Quit Aurora")), ("restart-steam", t!("Restart Steam")),
        ("leave", t!("Switch to Desktop")), ("power-cancel", t!("Cancel")),
    ] {
        if id == menu_id(key) { return Some(label); }
    }
    [PowerAction::Sleep, PowerAction::ShutDown, PowerAction::Restart]
        .into_iter().find(|&action| id == power_row_id(action)).map(power_action_label)
}

#[test]
fn w50_reader_power_only_public_rows_and_full_visible_geometry() {
    assert_eq!(power_reader_label(menu_id("leave"), true, false), Some(t!("Return to game")));
    assert_eq!(power_reader_label(menu_id("leave"), false, false), Some(t!("Switch to Desktop")));
    assert_eq!(power_reader_label(menu_id("signout"), true, false), None);
    assert_eq!(power_reader_label(power_row_id(PowerAction::Restart), false, true), Some(t!("Restart")));
    assert_eq!(power_reader_label(menu_id("account-name"), false, false), None);
    assert_eq!(power_reader_label(menu_id("error"), false, true), None);
    let r = Rect::from_min_size(pos2(2.0, 3.0), vec2(120.0, 48.0));
    let partial = Rect::from_min_max(r.min, pos2(r.right(), r.bottom() - 1.0));
    assert!(reader_row_visible(r, r.expand(2.0), r));
    assert!(!reader_row_visible(r, partial, r));
    assert!(!reader_row_visible(r, r, partial));
    assert!(!reader_row_visible(r, r, Rect::NOTHING));
}

fn power_action_label(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => t!("Lock"),
        PowerAction::Sleep => t!("Sleep"),
        PowerAction::Restart => t!("Restart"),
        PowerAction::ShutDown => t!("Shut down"),
    }
}

fn power_action_icon(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => icons::LOCK,
        PowerAction::Sleep => icons::CLOCK,
        PowerAction::Restart => icons::REFRESH,
        PowerAction::ShutDown => icons::POWER,
    }
}

fn power_row_id(action: PowerAction) -> Id {
    menu_id(match action {
        PowerAction::Lock => "sys-lock",
        PowerAction::Sleep => "sys-sleep",
        PowerAction::Restart => "sys-restart",
        PowerAction::ShutDown => "sys-shut-down",
    })
}

fn power_question(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => t!("Lock this session?"),
        PowerAction::Sleep => t!("Put this device to sleep?"),
        PowerAction::Restart => t!("Restart this device?"),
        PowerAction::ShutDown => t!("Shut down this device?"),
    }
}

fn power_consequence(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => t!("The system will be asked to lock this session."),
        PowerAction::Sleep => t!("The device will sleep until you wake it."),
        PowerAction::Restart => t!("All apps and games will close and the device will restart."),
        PowerAction::ShutDown => t!("All apps and games will close and the device will turn off."),
    }
}

// These are the only user-visible causes. A refusal is never described as a
// completed action and never suggests bypassing polkit or inhibitors.
fn blocked_reason(blocked: Blocked) -> &'static str {
    match blocked {
        Blocked::Unsupported => t!("This device does not support this action."),
        Blocked::LockUnsupported => t!("This session does not support screen locking."),
        Blocked::LockHandlerMissing => t!("This session has no verified screen lock handler."),
        Blocked::NotPermitted => t!("System policy does not allow this action."),
        Blocked::Inhibited => t!("Another program is blocking this action."),
        Blocked::NoSession => t!("Aurora is not running in a login session."),
        Blocked::LoginUnavailable => t!("The system login service is not available."),
        Blocked::Timeout => t!("The system did not respond in time."),
        Blocked::Unknown => t!("The system returned an unexpected reply."),
    }
}

fn failure_reason(failure: Failure) -> &'static str {
    match failure {
        Failure::Blocked(blocked) => blocked_reason(blocked),
        Failure::AuthorizationRequired => {
            t!("Administrator authorization is required, but no authorization prompt is available.")
        }
        Failure::AuthorizationCancelled => t!("Authorization was cancelled."),
        Failure::NotAuthorized => {
            t!("The system refused the request. Authorization may be required, or another program may be blocking it.")
        }
        Failure::Failed => t!("The system could not complete the request."),
        Failure::OutcomeUnknown => {
            t!("The request was sent, but the system did not confirm whether it completed.")
        }
    }
}

fn power_failure_note(failure: Failure) -> String {
    t!("The request was not completed: {reason}", reason = failure_reason(failure))
}

fn power_rows(rows: &mut DrawerRows<'_>, windowed: bool, in_game: bool, power: &PowerStatus, managed: bool) -> Option<MenuAction> {
    rows.heading(t!("Power"));
    if in_game {
        // The overlay owns no desktop window or login session.
        rows.note(t!("Session and desktop controls are available from the launcher after the game closes."));
        if footer_exit(rows, true) {
            return Some(MenuAction::Leave);
        }
        return rows.menu_button(menu_id("back"), icons::BACK, t!("Back"), "", false).then_some(MenuAction::Cancel);
    }
    let mut action = None;
    if managed && rows.menu_button(menu_id("managed-desktop"), icons::DESKTOP, t!("Switch to Desktop"), "", false) {
        action = Some(MenuAction::View(View::ConfirmDesktop));
    } else if !managed && managed_desktop_session() {
        rows.note(t!("No trusted desktop handoff is available."));
    }
    let fullscreen = if windowed { t!("Off") } else { t!("On") };
    for (key, icon, label, danger, result) in [
        ("leave", icons::DESKTOP, t!("Exit Big Picture"), false, MenuAction::View(View::ConfirmLeave { from_power: true })),
        ("fullscreen", icons::MONITOR, t!("Fullscreen"), false, MenuAction::Fullscreen),
        ("signout", icons::SIGN_OUT, t!("Sign out of account"), true, MenuAction::View(View::ConfirmSignOut)),
    ] {
        let value = if key == "fullscreen" { fullscreen } else { "" };
        if rows.menu_button(menu_id(key), icon, label, value, danger) {
            action = Some(result);
        }
    }
    // Host power actions are separate from quitting Aurora and only exist
    // where a Linux logind implementation is compiled in.
    if power.supported {
        rows.separator();
        if power.indeterminate.is_some() {
            rows.note(t!(
                "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
            ));
        } else if power.in_flight.is_some() {
            rows.note(t!("The request may still be sent and complete even if you leave this page; do not send it again."));
        }
        if rows.menu_button(menu_id("system"), icons::POWER, t!("System power"), icons::CARET_RIGHT, false) {
            action = Some(MenuAction::View(View::SystemPower));
        }
    }
    for (key, icon, label, danger, result) in [
        ("quit", icons::POWER, t!("Quit Aurora"), true, MenuAction::View(View::ConfirmQuit)),
        ("back", icons::BACK, t!("Back"), false, MenuAction::Cancel),
    ] {
        if rows.menu_button(menu_id(key), icon, label, "", danger) {
            action = Some(result);
        }
    }
    action
}

fn system_power_rows(rows: &mut DrawerRows<'_>, power: &PowerStatus) -> Option<MenuAction> {
    rows.heading(t!("System power"));
    let mut action = None;
    // Back is first and default-focused: reasons and outcome notes can make
    // this page taller than one viewport at large UI scales.
    if rows.menu_button(menu_id("back"), icons::BACK, t!("Back"), "", false) {
        action = Some(MenuAction::Cancel);
    }
    if let Some(_action) = power.indeterminate {
        rows.note(t!(
            "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
        ));
        return action;
    }
    if power.in_flight.is_some() {
        rows.note(t!("Waiting for the system…"));
        rows.note(t!("The request may still be sent and complete even if you leave this page; do not send it again."));
        // Keep the action row that owns focus addressable without drawing or
        // offering it. This preserves focus restoration when the result
        // arrives, while ensuring a pending action cannot be selected again.
        for kind in POWER_ACTIONS {
            if rows.focus.current == Some(power_row_id(kind)) {
                let rect = rows.next_rect(50.0);
                let _ = rows.tile(power_row_id(kind), rect);
            }
        }
        return action;
    } else if power.loading || power.capabilities.is_none() {
        rows.note(t!("Checking what system power actions are available…"));
    } else {
        match power.outcome {
            Some(PowerOutcome::Accepted(_)) => rows.note(t!("Request sent.")),
            Some(PowerOutcome::Failed(_, failure)) => {
                rows.note(&t!("The request was not completed: {reason}", reason = failure_reason(failure)));
            }
            Some(PowerOutcome::Unknown(_)) => rows.note(t!(
                "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
            )),
            None => {}
        }
    }
    if power.loading {
        return action;
    }
    let Some(capabilities) = &power.capabilities else { return action };
    let values = POWER_ACTIONS.map(|kind| effective_availability(kind, capabilities.actions[kind.index()]));
    let all_blocked_alike = values.first().copied().filter(|first| {
        matches!(first, Availability::Blocked(_)) && values.iter().all(|value| value == first)
    });
    if let Some(Availability::Blocked(blocked)) = all_blocked_alike {
        // A bus/login failure applies to every row; say it once.
        rows.note(blocked_reason(blocked));
        return action;
    }
    for kind in POWER_ACTIONS {
        if effective_availability(kind, capabilities.actions[kind.index()]).is_available()
            && rows.menu_button(power_row_id(kind), power_action_icon(kind), power_action_label(kind), "", false)
        {
            action = Some(MenuAction::View(View::ConfirmSystem(kind)));
        }
    }
    for kind in POWER_ACTIONS {
        if let Availability::Blocked(blocked) = effective_availability(kind, capabilities.actions[kind.index()]) {
            rows.note(&t!("{action} isn't available: {reason}", action = power_action_label(kind), reason = blocked_reason(blocked)));
        }
    }
    action
}

fn confirm_rows(
    rows: &mut DrawerRows<'_>, f: &Frame<'_>, view: View, stop_route: Option<GameStopReview>,
    download: Option<AppId>, ready: bool, pressed: Option<Id>,
    power: &PowerStatus,
) -> Option<MenuAction> {
    let stop_information = stop_route.and_then(GameStopReview::information);
    let (title, label, icon, action) = match view {
        View::ConfirmDesktop => (t!("Switch to Desktop"), t!("Switch to Desktop"), icons::DESKTOP, MenuAction::ManagedDesktop),
        View::ConfirmLeave { .. } => (t!("Exit Big Picture?"), t!("Exit Big Picture"), icons::DESKTOP, MenuAction::Leave),
        View::ConfirmClient { restart } => client_confirmation(restart),
        View::ConfirmQuit if download.is_none() => (t!("Quit Aurora?"), t!("Quit Aurora"), icons::POWER, MenuAction::Quit),
        View::ConfirmQuit => (t!("A download is in progress"), t!("Exit anyway"), icons::POWER, MenuAction::Quit),
        View::ConfirmStop(id) => {
            let label = if stop_information.is_some() { t!("Exit game") }
                else if stop_route.is_some_and(GameStopReview::force_review) { t!("Force quit current game") }
                else { t!("Stop game") };
            (label, label, icons::STOP, MenuAction::Stop(id))
        },
        View::ConfirmSignOut => (t!("Sign out of account"), t!("Sign out"), icons::SIGN_OUT, MenuAction::SignOut),
        View::ConfirmSystem(action) => {
            (power_question(action), power_action_label(action), power_action_icon(action), MenuAction::System(action))
        }
        _ => unreachable!(),
    };
    rows.heading(title);
    if let Some(note) = affected_downloads_note(view, &f.app.state) {
        rows.note(&note);
    }
    match (view, download) {
        (View::ConfirmDesktop | View::ConfirmLeave { .. }, Some(_)) => rows.note(t!("A download is in progress. It may be interrupted.")),
        (View::ConfirmQuit, Some(id)) => {
            let game = game_name(&f.app.state, id);
            let (body, _) = crate::app::exit_download_copy(
                crate::app::exit_download_continuity(&f.app.state),
                &game,
                i18n::language(),
            );
            rows.note(&body);
        }
        (View::ConfirmStop(id), _) => {
            rows.note(&game_name(&f.app.state, id));
            if stop_route.is_some_and(GameStopReview::force_review) {
                rows.note(t!("Unsaved game progress may be lost."));
            }
            if GameStopReview::native_ticket_required(&f.app.state, id) {
                rows.note(GameStopReview::status_text_in(rows.ui.ctx(), &f.app.state, id,
                    stop_route, f.app.qam_identity_epochs(), false));
            }
        },
        (View::ConfirmSignOut, _) => {
            if !f.app.demo
                && let Some(who) = super::identity::current(&f.app.state)
            {
                rows.note(&who);
                rows.note(t!("To switch accounts, sign out and choose another account on the sign-in screen."));
            }
            if download.is_some() {
                rows.note(t!("A download is in progress. It may be interrupted."));
            }
        }
        (View::ConfirmSystem(action), _) => {
            rows.note(power_consequence(action));
            if power.confirm_availability(action) == Some(Availability::Challenge) {
                rows.note(t!("The system may ask you to authorize this action."));
            }
            if download.is_some() && action != PowerAction::Lock {
                rows.note(t!("A download is in progress. It may be interrupted."));
            }
            if matches!(action, PowerAction::Restart | PowerAction::ShutDown) && f.app.state.playing.is_some() {
                rows.note(t!("A game is running. It will be closed."));
            }
            if action == PowerAction::Sleep && f.app.state.playing.is_some() {
                rows.note(t!("A game is running. It will be suspended."));
            }
        }
        _ => {}
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if view == View::ConfirmQuit {
        rows.note(t!("Quitting Aurora may also end this game mode session."));
    }
    let read_only_stop = matches!(view, View::ConfirmStop(_)) && stop_information.is_some();
    let cancel = rows.menu_button(menu_id(if read_only_stop { "stop-information-back" } else { "cancel" }),
        icons::BACK, if read_only_stop { t!("Back") } else { t!("Cancel") }, "", false);
    if read_only_stop {
        return cancel.then_some(MenuAction::Cancel);
    }
    let id = view.confirm_id()?;
    let rect = rows.next_rect(50.0);
    let hit = rows.tile(id, rect);
    if rows.active { paint::qa_record_menu_control(rows.ui.painter(), id, rect.intersect(rows.clip), label); }
    rows.button_text(rect, icon, label, "", rows.theme.danger);
    let tapped = hit.response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let confirm = ready && hit.activated && (tapped || pressed == Some(id));
    if cancel { Some(MenuAction::Cancel) } else { confirm.then_some(action) }
}

// The live Steam drawer has no profile header. The old compatibility
// skin's geometry fixture may retain non-personal status text only. All
// avatar/profile rendering and selection belongs to the signed top bar.
fn legacy_status_header(bp: &BigPicture, ui: &Ui, f: &Frame<'_>, rect: Rect, clip: Rect) {
    let s = f.s;
    let p = ui.painter().with_clip_rect(clip);
    let center = rect.center().y;
    let battery = bp.sys_status.battery_display(icons::LIGHTNING);
    let align = if battery.is_some() { Align2::RIGHT_BOTTOM } else { Align2::RIGHT_CENTER };
    p.text(pos2(rect.right(), center), align, &bp.sys_status.clock, w::font_semibold(20.0 * s), f.t.text);
    if let Some(battery) = battery {
        p.text(pos2(rect.right(), center + 3.0 * s), Align2::RIGHT_TOP,
            battery, w::font_medium(17.0 * s), f.t.text_dim);
    }
}

pub(super) fn is_active_download(d: &DownloadStatus) -> bool {
    !matches!(d.phase, DownloadPhase::Done | DownloadPhase::Failed)
}

pub(super) fn active_downloads(state: &client::State) -> impl Iterator<Item = &DownloadStatus> {
    state.downloads.values().filter(|d| is_active_download(d))
}

pub(super) fn friend_is_online(state: &client::State, p: &Persona) -> bool {
    crate::shell::remote_friend_presence(state, p).online()
}

pub(super) fn friend_unread(state: &client::State, id: SteamId) -> usize {
    state.unread.get(&id).copied().unwrap_or_default()
}

pub(super) fn game_name(state: &client::State, id: AppId) -> String {
    state.app_name(id).map(str::to_owned).unwrap_or_else(|| id.to_string())
}

pub(super) fn avatar(ui: &Ui, t: &Theme, rect: Rect, hash: Option<&str>, color: Color32, s: f32) {
    let radius = rect.width() / 2.0;
    if !w::paint_cover(ui, rect, &model::art::avatar_full(hash), paint::radius(radius)) {
        ui.painter().circle_filled(rect.center(), radius, t.raised);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::USER, w::font(0.9 * radius), t.text_faint);
    }
    ui.painter().circle_stroke(rect.center(), radius + s, Stroke::new(2.0 * s, color));
}

pub(super) fn running_game(rows: &mut DrawerRows<'_>, state: &client::State, id: AppId) {
    let s = rows.s;
    let rect = rows.next_rect(66.0);
    let p = rows.ui.painter();
    p.rect_filled(rect, paint::radius(10.0 * s), rows.theme.raised);
    let x = rect.left() + 16.0 * s;
    paint::line(
        p,
        pos2(x, rect.top() + 11.0 * s),
        Align2::LEFT_TOP,
        t!("Running game"),
        w::font_semibold(15.0 * s),
        rows.theme.in_game,
        rect.width() - 32.0 * s,
    );
    paint::line(
        p,
        pos2(x, rect.bottom() - 10.0 * s),
        Align2::LEFT_BOTTOM,
        &game_name(state, id),
        w::font_bold(23.0 * s),
        rows.theme.text,
        rect.width() - 32.0 * s,
    );
}

fn menu_motion_immediate(ctx:&egui::Context,instant:bool)->bool{
    instant||paint::is_reduced_motion_ctx(ctx)
}

/// Normalized drawer edge motion. Root glass may carry its own clock across sides.
#[derive(Clone, Copy)]
pub(super) struct DrawerOpen {
    at: f64,
    from: f32,
}

impl DrawerOpen {
    pub(super) fn new(at: f64) -> Self {
        Self { at, from: 0.0 }
    }

    pub(super) fn reverse_close(self, now: f64, closed_at: f64, secs: f32) -> Self {
        let from = self.position(now, Some(closed_at), secs, false).map_or(0.0, |(extent, _)| extent);
        Self { at: now, from }
    }

    /// A live reduced-motion paint settles an open drawer permanently.
    /// Merely returning a full pose would let the previous entrance or
    /// closing reversal play again when normal motion is re-enabled.
    pub(super) fn present(&mut self, now: f64, closing: Option<f64>, secs: f32, instant: bool) -> Option<(f32, bool)> {
        if instant && closing.is_none() {
            self.from = 1.0;
        }
        self.position(now, closing, secs, instant)
    }

    /// None releases the layer; immediate mode has no animation tail.
    pub(super) fn position(self, now: f64, closing: Option<f64>, secs: f32, instant: bool) -> Option<(f32, bool)> {
        let duration = super::motion_duration(secs, instant);
        if duration <= 0.0 {
            return closing.is_none().then_some((1.0, false));
        }
        let animating = (closing.is_some() || self.from < 1.0)
            // The curve already samples f32 elapsed time. Match that precision so
            // the nominal terminal frame cannot hold an otherwise settled layer.
            && super::ui_motion::motion_before_terminal(now, closing.unwrap_or(self.at), duration);
        if closing.is_some() && !animating {
            return None;
        }
        Some((self.extent(now, closing, duration), animating))
    }

    fn extent(self, now: f64, closing: Option<f64>, secs: f32) -> f32 {
        let progress = ease(((closing.unwrap_or(now) - self.at) as f32) / secs);
        let open = self.from + (1.0 - self.from) * progress;
        open * closing.map_or(1.0, |at| 1.0 - ease((now - at) as f32 / secs))
    }
}

// Presentation-only receipt: no retained pixels, callback, input or permission.
// A previous actual painter submission is transferable at most one adjacent
// ROOT frame, and only on the explicit opposite-side swap from BigPicture.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct RootGlassScope {
    pub owner: SteamId,
    pub login: u64,
    pub page: u64,
    pub playing: Option<AppId>,
    pub playing_revision: u64,
    pub screen: Rect,
    pub body: Rect,
    pub picture_scale: f32,
    pub ppp: f32,
    pub text_scale: u8,
    pub high_contrast: bool,
}

#[derive(Clone, Copy)]
struct GlassMotion {
    opened: f64,
    now: f64,
    closing: Option<f64>,
    seconds: f32,
    instant: bool,
}

#[derive(Clone, Copy)]
pub(super) struct RootGlassPaint {
    frame: u64,
    side: DrawerEdge,
    pub extent: f32,
    opened: f64,
    clock: Option<DrawerOpen>,
    closing: Option<f64>,
}

#[derive(Clone, Copy)]
struct RootGlassFrame {
    scope: RootGlassScope,
    frame: u64,
    side: DrawerEdge,
    previous: Option<RootGlassPaint>,
    motion: Option<GlassMotion>,
    painted: Option<RootGlassPaint>,
}

fn root_glass_key() -> Id { Id::unique("root-drawer-glass-proven-paint") }

fn root_glass_pass(ctx: &egui::Context) -> bool {
    ctx.viewport_id() == egui::ViewportId::ROOT && ctx.current_pass_index() == 0
        && !ctx.will_discard() && super::handoff::focused(ctx)
}

pub(super) fn begin_root_glass(
    ctx: &egui::Context, scope: Option<(RootGlassScope, DrawerEdge)>,
    switch: Option<(DrawerEdge, DrawerEdge)>,
) {
    let frame = ctx.cumulative_frame_nr();
    let live = root_glass_pass(ctx);
    ctx.data_mut(|d| {
        let key = root_glass_key();
        let old = d.get_temp::<RootGlassFrame>(key);
        d.remove::<RootGlassFrame>(key);
        let Some((scope, side)) = scope.filter(|(scope, _)| live && !scope.high_contrast) else { return; };
        let previous = old.filter(|old| old.scope == scope && old.frame.checked_add(1) == Some(frame))
            .and_then(|old| old.painted)
            .filter(|old| old.side == side || switch == Some((old.side, side)));
        d.insert_temp(key, RootGlassFrame { scope, frame, side, previous, motion: None, painted: None });
    });
}

pub(super) fn root_glass_motion(
    ctx: &egui::Context, side: DrawerEdge, opened: f64, now: f64, closing: Option<f64>, seconds: f32, instant: bool,
) {
    if !root_glass_pass(ctx) { return; }
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if let Some(mut value) = d.get_temp::<RootGlassFrame>(root_glass_key())
            && value.frame == frame && value.side == side {
            value.motion = Some(GlassMotion { opened, now, closing, seconds, instant });
            d.insert_temp(root_glass_key(), value);
        }
    });
}

pub(super) fn root_glass_sample(
    ctx: &egui::Context, side: DrawerEdge, panel: f32,
) -> Option<RootGlassPaint> {
    if !root_glass_pass(ctx) || !panel.is_finite() { return None; }
    let frame = ctx.cumulative_frame_nr();
    let value = ctx.data(|d| d.get_temp::<RootGlassFrame>(root_glass_key()))?;
    if value.frame != frame || value.side != side || value.painted.is_some() { return None; }
    let motion = value.motion?;
    if !motion.now.is_finite() || !motion.opened.is_finite() { return None; }
    let clock = value.previous.filter(|_| !motion.instant).and_then(|old| {
        if old.side != side {
            // Start from the last emitted mask, not an extrapolated old edge.
            Some(DrawerOpen { at: motion.now, from: old.extent })
        } else if old.closing.is_some() && motion.closing.is_none() && old.clock.is_some() {
            Some(DrawerOpen { at: motion.now, from: old.extent })
        } else if old.opened == motion.opened {
            old.clock
        } else {
            None // A new same-side instance without the closing reversal.
        }
    });
    let extent = clock.and_then(|clock| clock.position(motion.now, motion.closing, motion.seconds, motion.instant))
        .map_or(panel, |(glass, animating)| {
            // A delayed first paint may finish after the independent edge.
            if animating { ctx.request_repaint(); }
            glass
        });
    Some(RootGlassPaint { frame, side, extent: extent.clamp(0.0, 1.0), opened: motion.opened,
        clock, closing: motion.closing })
}

// Called only after the existing body mask was actually submitted by the
// production painter. A missing/empty/cropped/hidden paint cannot seed a swap.
pub(super) fn record_root_glass(ctx: &egui::Context, paint: RootGlassPaint) {
    if !root_glass_pass(ctx) || paint.frame != ctx.cumulative_frame_nr() || paint.extent <= 0.0 { return; }
    ctx.data_mut(|d| {
        if let Some(mut value) = d.get_temp::<RootGlassFrame>(root_glass_key())
            && value.frame == paint.frame && value.side == paint.side && value.painted.is_none() {
            value.painted = Some(paint);
            d.insert_temp(root_glass_key(), value);
        }
    });
}

#[cfg(test)]
#[test]
fn m43f_drawer_motion_snap_retires_old_open_and_reversed_clocks() {
    for (hz, secs) in [(15.0, OPEN_SECS), (120.0, SpMotion::MAIN_MENU_SLIDE_SECS)] {
        let dt = 1.0 / hz;
        for reversed in [false, true] {
            let opened = 1.0;
            let mut slide = DrawerOpen::new(opened);
            if reversed {
                // The closing segment was actually visible when it reversed.
                let close = opened + dt;
                let reverse = opened + 2.0 * dt;
                let (visible, true) = slide.position(reverse, Some(close), secs, false).unwrap()
                    else { panic!("closing should be in flight") };
                assert!((0.0..1.0).contains(&visible) && visible > 0.0);
                slide = slide.reverse_close(reverse, close, secs);
            }
            let now = slide.at + dt;
            let (partly_open, true) = slide.position(now, None, secs, false).unwrap()
                else { panic!("opening should be in flight") };
            assert!((0.0..1.0).contains(&partly_open) && partly_open > 0.0);

            assert_eq!(slide.present(now, None, secs, true), Some((1.0, false)));
            let restored = now + dt;
            assert_eq!(slide.present(restored, None, secs, false), Some((1.0, false)),
                "turning motion back on must not re-run the old opening");

            // The next real close starts at the last visible extent, not
            // from a reversal sample that predates the reduced-motion frame.
            assert_eq!(slide.present(restored, Some(restored), secs, false), Some((1.0, true)));
            let (closing, true) = slide.present(restored + dt, Some(restored), secs, false).unwrap()
                else { panic!("a fresh close should animate") };
            assert!((0.0..1.0).contains(&closing) && closing > 0.0);
            assert_eq!(slide.present(restored + dt, Some(restored), secs, true), None);
            // The owner drops a closed drawer. A fresh instance can animate.
            let fresh_at = restored + 2.0 * dt;
            let mut fresh = DrawerOpen::new(fresh_at);
            assert_eq!(fresh.present(fresh_at, None, secs, false), Some((0.0, true)));
            assert_eq!(fresh.present(fresh_at + f64::from(secs) + dt, None, secs, false), Some((1.0, false)));
        }
    }
}

#[cfg(test)]
fn drawer_position(now: f64, opened: f64, closing: Option<f64>, secs: f32, instant: bool) -> Option<(f32, bool)> {
    DrawerOpen::new(opened).position(now, closing, secs, instant)
}

#[cfg(test)]
fn drawer_extent(now: f64, opened: f64, closing: Option<f64>, secs: f32) -> f32 {
    DrawerOpen::new(opened).extent(now, closing, secs)
}

// The in-game layer covers the entire output. Stop keeping it mapped for
// the tail of a cubic slide once no panel pixel centre is covered and both
// the scrim (u8 alpha) and the shadow are gone. Leave the opening intact.
pub(super) fn retracted(closing: bool, extent: f32, width: f32, ppp: f32) -> bool {
    closing
        && (0.0..1.0 / 150.0).contains(&extent)
        && width > 0.0
        && ppp > 0.0
        && extent * width * ppp < 0.5
}

pub(super) fn drawer_panel_rects(screen: Rect, width: f32, extent: f32, edge: DrawerEdge) -> (Rect, Rect) {
    let e = extent.clamp(0.0, 1.0);
    match edge {
        DrawerEdge::Left => {
            let panel = Rect::from_min_size(
                pos2(screen.left() - width * (1.0 - e), screen.top()),
                vec2(width, screen.height()),
            );
            let outside = Rect::from_min_max(
                pos2(panel.right().max(screen.left()), screen.top()),
                screen.max,
            );
            (panel, outside)
        }
        DrawerEdge::Right => {
            let panel = Rect::from_min_size(
                pos2(screen.right() - width * e, screen.top()),
                vec2(width, screen.height()),
            );
            let outside = Rect::from_min_max(
                screen.min,
                pos2(panel.left().min(screen.right()), screen.bottom()),
            );
            (panel, outside)
        }
    }
}

pub(super) fn drawer_panel_on_edge(
    ui: &Ui,
    t: &Theme,
    screen: Rect,
    width: f32,
    s: f32,
    e: f32,
    key: &str,
    edge: DrawerEdge,
) -> (Rect, bool) {
    let (panel, outside) = drawer_panel_rects(screen, width, e, edge);
    let p = ui.painter().with_clip_rect(screen);
    p.rect_filled(screen, 0.0, Color32::from_black_alpha((150.0 * e) as u8));
    paint::shadow(&p, panel, 0.0, s, e, Color32::from_black_alpha(200));
    p.rect_filled(panel, 0.0, t.chrome);
    let accent_edge = match edge {
        DrawerEdge::Left => Rect::from_min_size(pos2(panel.right() - 3.0 * s, panel.top()), vec2(3.0 * s, panel.height())),
        DrawerEdge::Right => Rect::from_min_size(panel.min, vec2(3.0 * s, panel.height())),
    };
    w::gradient(&p, accent_edge, t.accent, t.accent_2, false);
    let visible = panel.intersect(screen);
    if visible.is_positive() {
        ui.interact(visible, Id::unique((key, "panel")), Sense::click());
    }
    let clicked = outside.is_positive()
        && ui.interact(outside, Id::unique((key, "outside")), Sense::click()).clicked();
    (panel, clicked)
}

pub(super) fn drawer_panel(ui: &Ui, t: &Theme, screen: Rect, width: f32, s: f32, e: f32, key: &str) -> (Rect, bool) {
    drawer_panel_on_edge(ui, t, screen, width, s, e, key, DrawerEdge::Right)
}

pub(super) fn paint_vertical_scroll_fades(
    painter: &egui::Painter,
    viewport: Rect,
    scroll_pos: f32,
    content_height: f32,
    fade_height: f32,
    bg: Color32,
) {
    if !fade_height.is_finite() || fade_height <= 0.0 {
        return;
    }
    steam_ui::primitives::sp_scroll_fades(
        painter,
        viewport,
        scroll_pos,
        content_height,
        bg,
        fade_height / 20.0,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunningRecordingDestination { Overlay, Settings }

fn running_recording_destination(
    surface: super::PictureSurface, live_overlay: bool,
    identity: crate::app::client_lifecycle::RecordingIdentity,
    native_identity: Option<crate::app::client_lifecycle::RecordingIdentity>,
) -> Option<RunningRecordingDestination> {
    if live_overlay {
        Some(RunningRecordingDestination::Overlay)
    } else if surface == super::PictureSurface::Launcher || native_identity == Some(identity) {
        // Opening the native Guide fences the running capture scope even for
        // a valid sealed ticket. Use the existing covered Settings route; it
        // does not require a running capture or create recording authority.
        Some(RunningRecordingDestination::Settings)
    } else {
        None
    }
}

fn has_running_overlay(app: &super::SteamApp, id: AppId) -> bool {
    app.state.playing == Some(id) && app.overlay.accepts_game_request(id)
        && app.overlay.ingame.as_ref().is_some_and(|r| r.conn.app_id == id && r.is_alive())
}

type SettingsUpdateReadback = std::sync::Arc<
    dyn Fn(std::time::Instant) -> Option<std::time::Instant> + Send + Sync,
>;

const SETTINGS_UPDATE_READBACK: &str = "at:managed-settings-update-readback";

/// Installs only the projection of the existing Settings readback, never a
/// provider or a request to check for updates.
pub(super) fn install_settings_update_readback(
    ctx: &egui::Context,
    readback: impl Fn(std::time::Instant) -> Option<std::time::Instant> + Send + Sync + 'static,
) {
    if ctx.viewport_id() == egui::ViewportId::ROOT {
        ctx.data_mut(|data| {
            let id = Id::new(SETTINGS_UPDATE_READBACK);
            if data.get_temp::<SettingsUpdateReadback>(id).is_none() {
                let readback: SettingsUpdateReadback = std::sync::Arc::new(readback);
                data.insert_temp(id, readback);
            }
        });
    }
}

/// Read-only status shared by launcher chrome; false until a trusted
/// observation has been accepted. Schedule a paint, not a provider refresh,
/// so an idle drawer clears its indication even without input.
pub(super) fn cached_settings_update_available(ctx: &egui::Context) -> bool {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return false;
    }
    let readback = ctx.data(|data| data.get_temp::<SettingsUpdateReadback>(Id::new(SETTINGS_UPDATE_READBACK)));
    let now = std::time::Instant::now();
    let Some(remaining) = readback.and_then(|cached| cached(now))
        .and_then(|until| until.checked_duration_since(now))
        .filter(|left| !left.is_zero())
    else {
        return false;
    };
    ctx.request_repaint_after(remaining);
    true
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_running_guides(
    state: &client::State, app: AppId,
) -> Result<Option<u64>, steam_ui::main_menu::RunningGuidesBlock> {
    RunningGuidesIdentity::classify(state, app, crate::builtin::hub::native_reader_owner(state))
        .map(|scope| Some(scope.generation))
}

fn running_achievement_notice(state: &client::State, app: AppId, unavailable: bool) -> Option<steam_ui::main_menu::RunningGuidesBlock> {
    use steam_ui::main_menu::RunningGuidesBlock as Block;
    if unavailable || app == 0 || state.phase != client::state::Phase::LoggedIn ||
        state.steam_id == 0 || state.launch_epoch == 0 || state.playing_revision == 0 ||
        state.playing != Some(app) || state.launching.is_some() { return Some(Block::Session); }
    match state.link {
        client::Link::Offline => Some(Block::Offline),
        client::Link::Reconnecting { .. } => Some(Block::Reconnecting),
        client::Link::Online => None,
    }
}

/// A native Store child only belongs to the Store root while the actual
/// surviving stack is rooted there. A Store-shaped page reached from an
/// independent Library/Search parent does not inherit this active marker.
fn verified_store_child(bp: &BigPicture, page: &Page) -> bool {
    bp.tab == Tab::Store && !bp.pin_modal_open()
        && !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Store)
        && !bp.stack.is_empty() && bp.stack.last() == Some(page)
        && bp.stack.iter().all(BigPicture::is_store_route)
}

fn active_route_for_page(page: &Page, store_child: bool) -> steam_ui::main_menu::MainMenuRoute {
    use steam_ui::main_menu::MainMenuRoute;
    match page {
        Page::Tab(Tab::Home) => MainMenuRoute::Home,
        Page::Tab(Tab::Library) => MainMenuRoute::Library,
        Page::Tab(Tab::Store) => MainMenuRoute::Store,
        Page::Tab(Tab::Friends) => MainMenuRoute::Friends,
        Page::Tab(Tab::Downloads) => MainMenuRoute::Downloads,
        Page::Settings => MainMenuRoute::Settings,
        #[cfg(target_os = "linux")]
        Page::Media(_) => MainMenuRoute::Media,
        _ if store_child && BigPicture::is_store_route(page) => MainMenuRoute::Store,
        _ => MainMenuRoute::Other,
    }
}

fn active_route_for_bp(bp: &BigPicture) -> steam_ui::main_menu::MainMenuRoute {
    let page = bp.page();
    // Keep the frozen non-native routes unchanged. The host has already
    // retired denied/PIN/identity/online-only Store routes before menu paint.
    let store_child = cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && verified_store_child(bp, &page);
    active_route_for_page(&page, store_child)
}

fn active_route_menu_id(route: steam_ui::main_menu::MainMenuRoute) -> Id {
    use steam_ui::main_menu::MainMenuRoute;
    let key = match route {
        MainMenuRoute::Home => "home",
        MainMenuRoute::Library => "library",
        MainMenuRoute::Store => "store",
        MainMenuRoute::Friends => "friends",
        MainMenuRoute::Downloads => "downloads",
        MainMenuRoute::Settings => "settings",
        #[cfg(target_os = "linux")]
        MainMenuRoute::Media => "media",
        _ => "home",
    };
    steam_ui::main_menu::main_menu_item_id(key)
}

fn current_running_shortcut(
    bp: &BigPicture, f: &mut Frame, steam_skin: bool,
) -> Option<steam_ui::main_menu::MainMenuRunningShortcut> {
    if !steam_skin || f.app.state.playing.is_some_and(|app| app != 0) {
        return None;
    }
    let shortcut = super::shortcuts::running_menu_shortcut(bp, f);
    steam_ui::main_menu::active_running_shortcut(false, shortcut.as_ref()).cloned()
}

fn build_main_menu_model(
    bp: &BigPicture,
    app: &super::SteamApp,
    can_switch_windows: bool,
    settings_update_pending: bool,
) -> steam_ui::main_menu::MainMenuModel {
    use crate::app::client_lifecycle::RecordingSurface;
    use steam_ui::main_menu::{MainMenuModel, MainMenuRunningGame, RunningRecording};
    let state = &app.state;

    let active_route = active_route_for_bp(bp);

    let controls_available = !app.demo && !app.exiting
        && state.playing.and_then(|id| RunningCardScope::interactive(state, id)).is_some();
    let running_game = state.playing.filter(|&app_id| app_id != 0).map(|app_id| MainMenuRunningGame {
        app_id,
        name: game_name(state, app_id),
        icon_uri: state.apps.as_ref()
            .and_then(|apps| apps.get(&app_id))
            .and_then(|app| app.icon.as_deref())
            .filter(|hash| hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|hash| model::art::icon(app_id, hash)),
        in_game: bp.in_game(),
        can_resume: running_resume_scope(state, bp.playback, bp.in_game(), app_id).is_some(),
        closing: state.game_exit_status(app_id) == client::GameExitStatus::Closing,
        controls_available,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        guides: if app.demo || app.exiting {
            Err(steam_ui::main_menu::RunningGuidesBlock::Session)
        } else { native_running_guides(state, app_id) },
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        guides: Ok(None),
        achievement_notice: running_achievement_notice(state, app_id, app.demo || app.exiting),
        notes_available: controls_available,
        // Both destinations navigate without granting capture. The native
        // covered Settings review remains reachable without a Vulkan hook.
        recording_available: controls_available && super::signed_recording_owner(app) == Some(state.steam_id)
            && !bp.recording_drawer_blocked()
            && running_recording_destination(bp.surface, has_running_overlay(app, app_id),
                (state.steam_id, app_id, state.playing_revision), super::recording_identity(app)).is_some(),
        recording: super::recording_identity(app)
            .filter(|launch| {
                controls_available
                    && *launch == (state.steam_id, app_id, state.playing_revision)
                    && !bp.recording_drawer_blocked()
            })
            .map(|launch| {
                let control = super::recording_controls(app, RecordingSurface::RunningMenu);
                RunningRecording {
                    launch,
                    sealed_ticket: control.sealed_ticket,
                    savable_ms: control.savable_ms,
                    recent: control.recent,
                }
            }),
        can_switch_windows,
    });

    MainMenuModel {
        active_route,
        running_game,
        settings_update_pending,
    }
}

#[cfg(test)]
#[test]
fn m29v_running_targets_align_presentation_and_dispatch_across_launching_running_closing_exited() {
    use client::GameExitStatus::{Available, Closing};
    use steam_ui::main_menu::{build_running_game_rows, MainMenuRunningGame, MainMenuTarget as Target, RunningRecording};
    let id = 42;
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 1;
    state.launch_epoch = 2;
    state.playing = Some(id);
    state.playing_revision = 3;
    let mut menu = Menu::new(0.0);
    menu.set_view(View::RunningGame(id));
    menu.running_origin = RunningCardScope::current(&state, id);
    let mut game = MainMenuRunningGame {
        app_id: id, name: "Synthetic running game".into(), icon_uri: None,
        in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None),
        achievement_notice: None, notes_available: true, recording_available: true,
        recording: Some(RunningRecording {
            launch: (1, id, 3), sealed_ticket: Some(std::time::Instant::now()), savable_ms: Some(3000),
            recent: Some(crate::app::client_lifecycle::RecentRecordingState::Saved { duration_ms: 3000 }),
        }),
        can_switch_windows: false,
    };
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(840.0, 510.0));
    let scope = steam_ui::main_menu::MainMenuScope {
        owner: 1, login: 2, playing_revision: 3, page: 1, account: None,
    };
    for (scale, name) in [(1.0_f32, "Synthetic game"), (1.42_f32, "合成游戏"), (1.5_f32, "合成游戏")] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        menu.set_view(View::RunningGame(id));
        state.playing = Some(id);
        menu.running_origin = RunningCardScope::current(&state, id);
        menu.nav_sounds = false;
        game.name = name.into();
        for (index, (launching, status, playing)) in [
            (Some(id), Available, Some(id)), (None, Available, Some(id)),
            (None, Closing, Some(id)), (None, Available, None),
        ].into_iter().enumerate() {
            state.launching = launching;
            state.playing = playing;
            let current = RunningCardScope::interactive_with_status(&state, id, status);
            let permitted = playing.is_some() && launching.is_none() && status != Closing;
            assert_eq!(menu.admits_running_controls(id, current).is_some(), permitted);
            game.controls_available = current.is_some();
            game.closing = status == Closing;
            if playing.is_none() {
                assert!(menu.retire_stale_running_card_to_route(&state, true, menu_id("library")));
                assert_eq!(menu.view, View::Main);
            }
            if playing.is_some() {
                let rows = build_running_game_rows(&game);
                for target in [Target::ControllerSettings(id), Target::Notes(id), Target::GameRecording(id)] {
                    assert_eq!(rows.iter().any(|row| row.target == target), permitted);
                }
                assert_eq!(rows.iter().any(|row| matches!(row.target, Target::SaveRecentRecording(..))), permitted);
                #[cfg(target_os = "linux")]
                assert_eq!(rows.iter().any(|row| matches!(row.target, Target::RecordingMedia(..))), permitted);
                assert!(rows.iter().any(|row| row.target == Target::GameDetails(id)));
                let stop = rows.iter().find(|row| row.target == Target::ExitGame(id)).unwrap();
                assert_eq!(stop.danger, status != Closing);
            }
            // Paint the real drawer, including transition and exit frames. A
            // previously armed Controller row cannot dispatch into another
            // shape of the card; no external action is sent by this renderer.
            let model = steam_ui::main_menu::MainMenuModel {
                active_route: steam_ui::main_menu::MainMenuRoute::Library,
                running_game: playing.map(|_| game.clone()),
                settings_update_pending: false,
            };
            menu.take_frame_cancellation();
            if index == 1 { menu.focus.current = Some(menu_id("controller")); }
            if index == 2 { menu.press = true; }
            let now = 2.0 + index as f64 / 30.0;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                assert!(menu.draw_steam_main(
                    ui, screen, scale, 1.0, now, true, true, &model, None, None, None, scope, false,
                ).is_none());
            });
            textures.finish(&mut output);
        }
    }
}

#[test]
fn w47_settings_update_badge_reads_only_the_current_context_projection() {
    use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

    let ctx = egui::Context::default();
    assert!(!cached_settings_update_available(&ctx));
    let until = Arc::new(Mutex::new(Some(Instant::now() + Duration::from_secs(30))));
    let observed = until.clone();
    install_settings_update_readback(&ctx, move |_| *observed.lock().unwrap());
    assert!(cached_settings_update_available(&ctx));
    assert!(!cached_settings_update_available(&egui::Context::default()));
    *until.lock().unwrap() = Some(Instant::now());
    assert!(!cached_settings_update_available(&ctx));
    *until.lock().unwrap() = None;
    assert!(!cached_settings_update_available(&ctx));
}

#[cfg(test)]
#[test]
fn m29v_steam_game_takeover_or_empty_shortcut_retires_running_shortcut_view() {
    use steam_ui::main_menu::{active_running_shortcut, MainMenuRunningShortcut, ShortcutRunningIdentity};
    let identity = ShortcutRunningIdentity { owner: 1, login: 3, key: Id::new("shortcut"), serial: 7 };
    let mut shortcut = MainMenuRunningShortcut {
        identity, name: "Synthetic shortcut".into(), in_game: false, details_available: true,
    };
    let mut menu = Menu::new(0.0);
    let fallback = menu_id("library");
    for steam_running in [true, false] {
        shortcut.details_available = steam_running;
        menu.set_view(View::RunningShortcut(identity));
        menu.take_frame_cancellation();
        menu.press = true;
        let current = active_running_shortcut(steam_running, Some(&shortcut));
        assert!(current.is_none());
        assert!(menu.retire_stale_running_shortcut(current, fallback));
        assert_eq!(menu.view, View::Main);
        assert_eq!(menu.focus.current, Some(fallback));
        assert!(menu.wait_pointer_up && menu.running_back_wait_for_draw && !menu.press);
    }
    shortcut.details_available = true;
    menu.set_view(View::RunningShortcut(identity));
    assert!(!menu.retire_stale_running_shortcut(active_running_shortcut(false, Some(&shortcut)), fallback));
    assert_eq!(menu.view, View::RunningShortcut(identity));
}

#[cfg(test)]
#[test]
fn m29v_running_recorder_retires_pending_and_notice_on_relogin_launching_closing_and_blur() {
    use super::system::recording::RecordingScope;
    use client::GameExitStatus::{Available, Closing};
    use std::time::Instant;
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 1;
    state.launch_epoch = 2;
    state.playing = Some(42);
    state.playing_revision = 3;
    let original = RunningCardScope::interactive(&state, 42).unwrap();
    let scope = RecordingScope { account: 1, app_id: 42, session: 3, output: "synthetic".into() };
    for cause in 0..5 {
        let mut current = state.clone();
        match cause {
            0 => current.launch_epoch += 1,
            1 => current.launching = Some(42),
            3 => current.playing = None,
            _ => {}
        }
        let mut recorder = RunningRecorder {
            identity: Some(original), review: Some((scope.clone(), CaptureChoice::Replay, 7, 2.0)),
            pending: Some((scope.clone(), 5)),
            notice: Some((scope.clone(), "synthetic".into(), Instant::now())), button: 1,
        };
        let status = if cause == 2 { Closing } else { Available };
        let same = RunningCardScope::interactive_with_status(&current, 42, status);
        assert_eq!(recorder.prepare_frame(same, cause != 4), (cause == 4).then_some(original));
        assert!(recorder.review.is_none() && recorder.pending.is_none() && recorder.notice.is_none());
        assert_eq!(recorder.button, 0);
        assert!(!recorder.identity.is_some() || cause == 4);
    }
    let mut recorder = RunningRecorder {
        identity: Some(original), pending: Some((scope, 5)), ..RunningRecorder::default()
    };
    assert_eq!(recorder.prepare_frame(Some(original), true), Some(original));
    assert!(recorder.pending.is_some(), "active exact scope still owns its pending receipt");
}

#[test]
fn w30_running_shortcut_back_restores_exact_root_and_no_steam_action() {
    use steam_ui::main_menu::{MainMenuTarget, ShortcutRunningIdentity};
    let identity = ShortcutRunningIdentity { owner: 1, login: 3, key: Id::new("shortcut"), serial: 7 };
    let mut menu = Menu::new(1.0);
    menu.set_view(View::RunningShortcut(identity));
    assert!(menu.leave_to_parent());
    assert_eq!(menu.view, View::Main);
    assert_eq!(menu.focus.current, Some(steam_ui::main_menu::running_shortcut_item_id(identity)));
    let state = client::State::default();
    assert!(matches!(map_main_menu_target(MainMenuTarget::ResumeShortcut(identity), &state),
        MenuAction::ResumeShortcut(actual) if actual == identity));
    assert!(matches!(map_main_menu_target(MainMenuTarget::ShortcutDetails(identity), &state),
        MenuAction::ShortcutDetails(actual) if actual == identity));
}

fn map_main_menu_target(
    target: steam_ui::main_menu::MainMenuTarget,
    state: &client::State,
) -> MenuAction {
    use steam_ui::main_menu::MainMenuTarget;

    match target {
        MainMenuTarget::OpenRunningGame(id) => MenuAction::View(View::RunningGame(id)),
        MainMenuTarget::OpenRunningShortcut(id) => MenuAction::View(View::RunningShortcut(id)),
        MainMenuTarget::ResumeShortcut(id) => MenuAction::ResumeShortcut(id),
        MainMenuTarget::ShortcutDetails(id) => MenuAction::ShortcutDetails(id),
        MainMenuTarget::ResumeGame(id) => MenuAction::ResumeRunningGame(id),
        MainMenuTarget::ControllerSettings(id) => MenuAction::RunningController(id),
        MainMenuTarget::Achievements(id) => MenuAction::RunningAchievements(id, None),
        MainMenuTarget::AchievementsNotice(id, reason) => MenuAction::RunningAchievements(id, Some(reason)),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        MainMenuTarget::Guides(id, generation) => MenuAction::RunningGuides(id, generation),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        MainMenuTarget::GuidesUnavailable(id, reason) => MenuAction::RunningGuidesUnavailable(id, reason),
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        MainMenuTarget::Guides(id, _) => MenuAction::Page(Page::Embedded("guides".into(), Some(id.to_string()))),
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        MainMenuTarget::GuidesUnavailable(_, _) => MenuAction::RunningGuidesNoticeUnavailable,
        MainMenuTarget::Notes(id) => MenuAction::RunningNotes(id),
        MainMenuTarget::GameRecording(id) => MenuAction::RunningRecording(id),
        MainMenuTarget::SaveRecentRecording(launch, ticket) => MenuAction::SaveRunningRecording(launch, ticket),
        #[cfg(target_os = "linux")]
        MainMenuTarget::RecordingMedia(launch) => MenuAction::OpenRunningRecordingMedia(launch),
        #[cfg(not(target_os = "linux"))]
        MainMenuTarget::RecordingMedia(_) => MenuAction::Tab(Tab::Library),
        MainMenuTarget::GameDetails(id) => MenuAction::RunningDetails(id),
        MainMenuTarget::SwitchWindows(id) => MenuAction::SwitchRunningWindow(id),
        MainMenuTarget::ExitGame(id) => MenuAction::View(View::ConfirmStop(id)),
        MainMenuTarget::Tab(tab) => MenuAction::Tab(tab),
        MainMenuTarget::Media => {
            #[cfg(target_os = "linux")]
            {
                match state.playing {
                    Some(app @ 1..) => MenuAction::CurrentGameMedia(app),
                    _ => MenuAction::Page(Page::Media(0)),
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = state;
                MenuAction::Tab(Tab::Library)
            }
        }
        MainMenuTarget::Settings => MenuAction::Page(Page::Settings),
        MainMenuTarget::Power => MenuAction::View(View::Power),
    }
}

fn managed_desktop_session() -> bool {
    std::env::var_os("AURORA_SESSION_HANDOFF").is_some()
        || std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
}

// The advertised row and dispatched navigation use the same checked capability.
// A managed session never falls back to the unmanaged viewport action.
fn desktop_switch_intent(managed_session: bool, trusted_target: bool) -> Option<MenuAction> {
    if trusted_target {
        Some(MenuAction::View(View::ConfirmDesktop))
    } else if managed_session {
        None
    } else {
        Some(MenuAction::View(View::ConfirmLeave { from_power: true }))
    }
}

/// Native managed launcher only. A desktop handoff is not lifecycle authority.
fn native_managed_client_rows() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty())
        && std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_none_or(|v| v.is_empty())
}

fn client_row_ready(bp: &BigPicture, app: &super::SteamApp, restart: bool) -> bool {
    bp.surface == super::PictureSurface::Launcher && !bp.in_game() && !app.demo
        && app.state.steam_id != 0 && app.state.playing.is_none()
        && !BigPicture::has_active_downloads(&app.state) && app.client_lifecycle_ready(restart)
}

fn client_confirmation(restart: bool) -> (&'static str, &'static str, &'static str, MenuAction) {
    if restart {
        (t!("Restart Steam"), t!("Restart Steam"), icons::REFRESH, MenuAction::ClientLifecycle(true))
    } else {
        (t!("Quit Aurora?"), t!("Quit Aurora"), icons::SIGN_OUT, MenuAction::ClientLifecycle(false))
    }
}

fn steam_power_safety_note(in_game: bool, power: &PowerStatus) -> Option<&'static str> {
    if in_game {
        None
    } else if power.indeterminate.is_some() {
        Some(t!(
            "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
        ))
    } else if power.in_flight.is_some() {
        Some(t!("The request may still be sent and complete even if you leave this page; do not send it again."))
    } else {
        None
    }
}

fn steam_power_model(
    in_game: bool,
    power: &PowerStatus,
    show_exit_big_picture: bool,
    desktop_switch_available: bool,
    returned_sleep_failure: Option<Failure>,
) -> steam_ui::modals::PowerModalModel {
    // Reuse the confirmation capability gate: no in-flight, unavailable,
    // or indeterminate request can become a focusable host action.
    let host_available = |action| power.confirm_availability(action).is_some_and(Availability::is_available);
    let mut notes = Vec::new();
    if in_game {
        notes.push(
            t!("Session and desktop controls are available from the launcher after the game closes.")
                .to_owned(),
        );
    } else if let Some(note) = steam_power_safety_note(in_game, power) {
        notes.push(note.to_owned());
    } else if power.supported && (power.loading || power.capabilities.is_none()) {
        notes.push(t!("Checking what system power actions are available…").to_owned());
    }
    // The flat launcher view is the direct host-power entry. Report the
    // same current public causes as SystemPower; never reuse a stale/busy
    // capability or turn a refused action into a selectable row.
    if !in_game {
        let actions = [PowerAction::Sleep, PowerAction::ShutDown, PowerAction::Restart];
        let values = actions.map(|action| power.confirm_availability(action));
        if let Some(Some(Availability::Blocked(blocked))) = values.first().copied()
            && values.iter().all(|value| *value == Some(Availability::Blocked(blocked)))
        {
            notes.push(blocked_reason(blocked).to_owned());
        } else {
            for (action, value) in actions.into_iter().zip(values) {
                if let Some(Availability::Blocked(blocked)) = value {
                    notes.push(t!(
                        "{action} isn't available: {reason}",
                        action = power_action_label(action),
                        reason = blocked_reason(blocked)
                    ));
                }
            }
        }
    }
    if !in_game && let Some(failure) = returned_sleep_failure {
        notes.push(power_failure_note(failure));
    }
    if !in_game && !desktop_switch_available {
        notes.push(t!("No trusted desktop handoff is available.").to_owned());
    }
    steam_ui::modals::PowerModalModel {
        in_game,
        power_supported: power.supported,
        sleep_available: host_available(PowerAction::Sleep),
        shutdown_available: host_available(PowerAction::ShutDown),
        restart_available: host_available(PowerAction::Restart),
        show_exit_big_picture,
        show_unavailable_client_lifecycle: false,
        desktop_switch_available,
        status_notes: notes,
    }
}

fn steam_power_cancel_disclosure(
    label: &str, id: Id, focused: bool, first_note_presented: bool,
    model: &steam_ui::modals::PowerModalModel, power: &PowerStatus,
) -> Option<String> {
    if !focused || id != menu_id("power-cancel") || !first_note_presented {
        return None;
    }
    let note = steam_power_safety_note(model.in_game, power)?;
    model.status_notes.first().filter(|first| first.as_str() == note)?;
    Some(format!("{label}. {note}"))
}

/// Offer stable focused copy only after this modal's retained paint.
#[allow(clippy::too_many_arguments)]
fn draw_steam_power_with_reader(
    ui: &mut Ui, focus: &mut Focus, scroll: &mut Scroller, screen: Rect,
    page_scale: f32, picture_scale: f32, extent: f32, stick_delta: f32,
    active: bool, focused: bool, prior_focus: Option<Id>,
    model: &steam_ui::modals::PowerModalModel, power: &PowerStatus, client_ready: [bool; 2],
    root: Option<steam_ui::modals::PowerRootGeometry>,
) -> (Option<steam_ui::modals::PowerModalItemAction>, bool) {
    let (intent, first_note_presented) =
        steam_ui::modals::draw_power_modal_for_client_root_with_note(
            ui, focus, scroll, screen, page_scale, picture_scale, extent, stick_delta,
            active, model, client_ready, root,
        );
    // A new fallback has not yet been painted in focus. An activated row,
    // outside dismissal, or unrelated focused row cannot narrate this note.
    if intent == (None, false) && prior_focus == focus.current
        && let Some(id) = focus.current
        && let Some(label) = power_reader_label(id, model.in_game, false)
    {
        let disclosure = steam_power_cancel_disclosure(label, id, focused, first_note_presented, model, power);
        offer_presented_reader(ui, focus, active, screen, id, disclosure.as_deref().unwrap_or(label));
    }
    intent
}

/// Do not grant launcher authority to the in-game drawer, even if a
/// stale interaction survives a surface change. Client rows also need a
/// trusted supervisor capability that the current launcher does not have.
fn steam_power_row_permitted(item: steam_ui::modals::PowerModalItemAction, in_game: bool) -> bool {
    use steam_ui::modals::PowerModalItemAction::*;
    match item {
        ReturnToGame => in_game,
        QuitClient | RestartClient | Back => false,
        ConfirmSystem(_) | SwitchToDesktop | ChangeAccount | ExitBigPicture => !in_game,
    }
}

/// Same scope the native Guide uses to admit a Main row selection.
fn menu_parent_scope(bp:&BigPicture,f:&Frame<'_>,ctx:&egui::Context)->MenuParentScope {
    MenuParentScope{menu:main_menu_scope(bp,f),surface:bp.surface,viewport:ctx.viewport_id()}
}

fn main_menu_scope(bp: &BigPicture, f: &Frame<'_>) -> steam_ui::main_menu::MainMenuScope {
    main_menu_scope_for_app(bp, f.app)
}
fn main_menu_scope_for_app(bp: &BigPicture, app: &super::SteamApp) -> steam_ui::main_menu::MainMenuScope {
    let state=&app.state;
    let conceal=bp.pin_modal_open() || app.login.cancelling || app.login.signing_in.is_some();
    let account=super::settings::account_avatar_snapshot(state,app.demo,conceal)
        .map(|(identity,_)|identity);
    steam_ui::main_menu::MainMenuScope {
        owner:state.steam_id, login:state.launch_epoch, playing_revision:state.playing_revision,
        page:bp.page_focus_epoch, account,
    }
}

fn guide_power_scope(bp: &BigPicture, f: &Frame<'_>, steam_skin: bool) -> Option<steam_ui::main_menu::MainMenuScope> {
    (steam_skin && bp.surface == super::PictureSurface::Launcher && !bp.in_game())
        .then(|| main_menu_scope(bp, f))
}

/// SteamGameMode modal wiring (M4-W6): painting lives in
/// `steam_ui::modals`; this caller keeps the safety state machine
/// (`Review`/`ready`, `capture_pad`, `gate_desktop_switch`, PowerMonitor)
/// and maps painter outcomes back onto `MenuAction`. AuroraDefault never
/// reaches this function.
#[allow(clippy::too_many_arguments)]
fn show_steam_modal(
    bp: &BigPicture,
    menu: &mut Menu,
    ui: &mut Ui,
    f: &Frame<'_>,
    screen: Rect,
    page_scale: f32,
    picture_scale: f32,
    e: f32,
    focused: bool,
    active: bool,
    download: Option<AppId>,
    ready: bool,
    review_snapshot_started: bool,
    power: &PowerStatus,
    returned_sleep_failure: Option<Failure>,
    managed: bool,
) -> Option<MenuAction> {
    use steam_ui::modals::{
        PowerModalItemAction, SpConfirmModalSpec, SystemPowerModalModel,
    };

    let (s, now) = (page_scale, f.now);
    if menu.power_return_scroll.as_ref().is_some_and(|b|
        b.valid && b.child == View::ConfirmSystem(PowerAction::Sleep) && menu.view == b.child
            && (b.scope.geometry != [screen, ui.clip_rect(), f.view]
                || b.scope.scales != [s, picture_scale, ui.ctx().pixels_per_point()]
                || b.scope.text_pct != steam_ui::settings_paint::native_text_scale_pct(ui.ctx())))
    {
        menu.invalidate_power_return();
    }
    ui.input(|i| menu.keyboard(now, &i.raw.events));
    let (dir, press) = menu.take_navigation(active);
    let previous = menu.focus.current;
    menu.focus.begin_drawer(ui, dir, press, |_| false, false);
    let wheel = if active && ui.rect_contains_pointer(screen) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    let stick_delta = std::mem::take(&mut menu.stick) * 44.0 * s - wheel;

    let (action, dismissed_outside) = match menu.view {
        View::Power => {
            let show_exit_big_picture = std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_none_or(|v| v.is_empty())
                && !std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|v| v.eq_ignore_ascii_case("gamescope"))
                && std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1");
            let desktop_intent = desktop_switch_intent(managed_desktop_session(), managed);
            let mut model = steam_power_model(
                bp.in_game(), power, show_exit_big_picture, desktop_intent.is_some(), returned_sleep_failure,
            );
            model.show_unavailable_client_lifecycle = bp.surface == super::PictureSurface::Launcher
                && !model.in_game && native_managed_client_rows();
            menu.prepare_steam_power_focus(&model, dir, press);
            let prior_focus = menu.focus.current;
            let client_ready = [client_row_ready(bp, f.app, false), client_row_ready(bp, f.app, true)];
            // ROOT published its real interface HC-off/stock-text geometry
            // this pass. The existing live HC hint is an additional opt-out;
            // the committed mode (not the numeric scale) is the Auto witness.
            let high_contrast = ui.ctx().data(|d|
                d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
            let auto = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale)
                .is_some_and(|mode| mode.is_auto());
            let root = steam_ui::modals::launcher_power_root_geometry(
                ui, screen, f.view, auto, bp.is_steam_skin() && !model.in_game && !high_contrast,
            );
            let return_scope = PowerReturnScope {
                parent: menu_parent_scope(bp, f, ui.ctx()),
                identity: MenuReviewIdentity::current(bp, f),
                geometry: [screen, ui.clip_rect(), f.view],
                scales: [s, picture_scale, ui.ctx().pixels_per_point()],
                text_pct: steam_ui::settings_paint::native_text_scale_pct(ui.ctx()),
                appearance: (auto, high_contrast,
                    root.and_then(|_| steam_ui::chrome::root_launcher_geometry_scale(ui.ctx()))),
                rows: steam_ui::modals::build_power_modal_rows(&model),
                notes: model.status_notes.clone(), client_ready,
            };
            menu.restore_power_return(&return_scope, power.confirm_availability(PowerAction::Sleep));
            let (item, dismissed) = draw_steam_power_with_reader(
                ui,
                &mut menu.focus,
                &mut menu.scroll,
                screen,
                s,
                picture_scale,
                e,
                stick_delta,
                active,
                focused,
                prior_focus,
                &model,
                power,
                client_ready,
                root,
            );
            if item == Some(PowerModalItemAction::Back) {
                let live = guide_power_scope(bp, f, true);
                // The row is a distinct event, not a scrim or power request.
                // New Guide navigation requires a complete retained paint.
                let admitted = active && focused && (menu.guide_power_scope.is_none()
                    || (e >= 1.0 && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()));
                if menu.explicit_steam_power_cancel(live, admitted, now) {
                    ui.ctx().request_repaint();
                }
                return None;
            }
            // Focus::end falls back to Cancel (Return in game) when the
            // opener is no longer selectable. Do not steer the same A press
            // into the fallback; repaint after the renderer has reassigned it.
            if prior_focus != menu.focus.current {
                ui.ctx().request_repaint();
            }
            let action = item.filter(|&item| match item {
                PowerModalItemAction::QuitClient => !model.in_game && client_ready[0],
                PowerModalItemAction::RestartClient => !model.in_game && client_ready[1],
                other => steam_power_row_permitted(other, model.in_game),
            }).and_then(|item| match item {
                // Direct host rows still pass through the ConfirmSystem
                // review page; nothing executes from the Power modal.
                PowerModalItemAction::ConfirmSystem(action) => Some(MenuAction::View(View::ConfirmSystem(action))),
                PowerModalItemAction::SwitchToDesktop => {
                    // Pointer and controller select the same stable opener.
                    if desktop_intent.is_some() { menu.focus.current = Some(menu_id("leave")); }
                    desktop_intent
                }
                PowerModalItemAction::ExitBigPicture => {
                    menu.focus.current = Some(menu_id("exit-big-picture"));
                    Some(MenuAction::View(View::ConfirmLeave { from_power: true }))
                }
                PowerModalItemAction::ChangeAccount => Some(MenuAction::View(View::ConfirmSignOut)),
                PowerModalItemAction::ReturnToGame => Some(MenuAction::Leave),
                PowerModalItemAction::QuitClient => Some(MenuAction::View(View::ConfirmClient { restart: false })),
                PowerModalItemAction::RestartClient => Some(MenuAction::View(View::ConfirmClient { restart: true })),
                PowerModalItemAction::Back => None,
            });
            if active && focused && e >= 1.0 && !dismissed
                && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
                && let Some(MenuAction::View(child)) = action.as_ref()
            {
                if let Some(opener) = Menu::power_return_opener(*child) {
                    menu.capture_power_return(return_scope, *child, opener,
                        power.confirm_availability(PowerAction::Sleep));
                }
            }
            (action, dismissed)
        }
        View::SystemPower => {
            let mut notes = Vec::new();
            let mut available_actions = Vec::new();
            let mut pending_focus_id = None;
            if power.indeterminate.is_some() {
                notes.push(t!(
                    "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
                ).to_owned());
            } else if let Some(in_flight) = power.in_flight {
                notes.push(t!("Waiting for the system…").to_owned());
                notes.push(
                    t!("The request may still be sent and complete even if you leave this page; do not send it again.")
                        .to_owned(),
                );
                // Keep focus parked on the pending row without offering it.
                if menu.focus.current == Some(power_row_id(in_flight)) {
                    pending_focus_id = Some(power_row_id(in_flight));
                }
            } else if power.loading || power.capabilities.is_none() {
                notes.push(t!("Checking what system power actions are available…").to_owned());
            } else {
                match power.outcome {
                    Some(PowerOutcome::Accepted(_)) => notes.push(t!("Request sent.").to_owned()),
                    Some(PowerOutcome::Failed(_, failure)) => notes.push(power_failure_note(failure)),
                    Some(PowerOutcome::Unknown(_)) => notes.push(t!(
                        "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
                    ).to_owned()),
                    None => {}
                }
                if let Some(capabilities) = &power.capabilities {
                    let values = POWER_ACTIONS
                        .map(|kind| effective_availability(kind, capabilities.actions[kind.index()]));
                    let all_blocked_alike = values.first().copied().filter(|first| {
                        matches!(first, Availability::Blocked(_))
                            && values.iter().all(|value| value == first)
                    });
                    if let Some(Availability::Blocked(blocked)) = all_blocked_alike {
                        notes.push(blocked_reason(blocked).to_owned());
                    } else {
                        for kind in POWER_ACTIONS {
                            if effective_availability(kind, capabilities.actions[kind.index()])
                                .is_available()
                            {
                                available_actions.push((
                                    power_row_id(kind),
                                    power_action_icon(kind),
                                    power_action_label(kind).to_owned(),
                                    matches!(kind, PowerAction::Restart | PowerAction::ShutDown),
                                    kind,
                                ));
                            }
                        }
                        for kind in POWER_ACTIONS {
                            if let Availability::Blocked(blocked) =
                                effective_availability(kind, capabilities.actions[kind.index()])
                            {
                                notes.push(t!(
                                    "{action} isn't available: {reason}",
                                    action = power_action_label(kind),
                                    reason = blocked_reason(blocked)
                                ));
                            }
                        }
                    }
                }
            }
            let model = SystemPowerModalModel {
                available_actions,
                pending_focus_id,
                notes,
            };
            let (item, dismissed) = steam_ui::modals::draw_system_power_modal(
                ui,
                &mut menu.focus,
                &mut menu.scroll,
                screen,
                s,
                e,
                stick_delta,
                active,
                &model,
            );
            // A pending request may retain a logical ID, but there is no
            // painted command to read unless it is an actual available row.
            if !dismissed && item.is_none()
                && let Some(id) = menu.focus.current
                && (id == menu_id("back") || model.available_actions.iter().any(|row| row.0 == id))
                && let Some(label) = power_reader_label(id, false, true)
            {
                offer_presented_reader(ui, &menu.focus, active, screen, id, label);
            }
            let action = item.map(|item| match item {
                PowerModalItemAction::ConfirmSystem(action) => {
                    MenuAction::View(View::ConfirmSystem(action))
                }
                _ => MenuAction::Cancel,
            });
            (action, dismissed)
        }
        view => {
            let (title, label, icon, confirm_action) = match view {
                View::ConfirmDesktop => (t!("Switch to Desktop"), t!("Switch to Desktop"),
                    icons::DESKTOP, MenuAction::ManagedDesktop),
                View::ConfirmLeave { .. } => {
                    (t!("Exit Big Picture?"), t!("Exit Big Picture"), icons::DESKTOP, MenuAction::Leave)
                }
                View::ConfirmClient { restart } => client_confirmation(restart),
                View::ConfirmQuit if download.is_none() => {
                    (t!("Quit Aurora?"), t!("Quit Aurora"), icons::POWER, MenuAction::Quit)
                }
                View::ConfirmQuit => {
                    (t!("A download is in progress"), t!("Exit anyway"), icons::POWER, MenuAction::Quit)
                }
                View::ConfirmStop(id) => {
                    let label = if menu.stop_review.is_some_and(|r| r.route.information().is_some()) { t!("Exit game") }
                        else if menu.stop_review.is_some_and(|r| r.route.force_review()) { t!("Force quit current game") }
                        else { t!("Stop game") };
                    (label, label, icons::STOP, MenuAction::Stop(id))
                }
                View::ConfirmSignOut => {
                    (t!("Sign out of account"), t!("Sign out"), icons::SIGN_OUT, MenuAction::SignOut)
                }
                View::ConfirmSystem(action) => (
                    power_question(action),
                    power_action_label(action),
                    power_action_icon(action),
                    MenuAction::System(action),
                ),
                _ => unreachable!(),
            };
            let mut body_lines: Vec<String> = affected_downloads_note(view, &f.app.state).into_iter().collect();
            let mut warning_callout: Option<String> = None;
            match (view, download) {
                (View::ConfirmDesktop | View::ConfirmLeave { .. }, Some(_)) => {
                    warning_callout = Some(t!("A download is in progress. It may be interrupted.").to_owned());
                }
                (View::ConfirmQuit, Some(id)) => {
                    let game = game_name(&f.app.state, id);
                    let (body, _) = crate::app::exit_download_copy(
                        crate::app::exit_download_continuity(&f.app.state),
                        &game,
                        i18n::language(),
                    );
                    warning_callout = Some(body);
                }
                (View::ConfirmStop(id), _) => {
                    body_lines.push(game_name(&f.app.state, id));
                    if menu.stop_review.is_some_and(|r| r.route.force_review()) {
                        warning_callout = Some(t!("Unsaved game progress may be lost.").to_owned());
                    }
                    if GameStopReview::native_ticket_required(&f.app.state, id) {
                        body_lines.push(GameStopReview::status_text_in(ui.ctx(), &f.app.state, id,
                            menu.stop_review.map(|r| r.route), f.app.qam_identity_epochs(), false).to_owned());
                    }
                },
                (View::ConfirmSignOut, _) => {
                    if !f.app.demo
                        && let Some(who) = super::identity::current(&f.app.state)
                    {
                        body_lines.push(who);
                        body_lines.push(
                            t!("To switch accounts, sign out and choose another account on the sign-in screen.")
                                .to_owned(),
                        );
                    }
                    if download.is_some() {
                        warning_callout =
                            Some(t!("A download is in progress. It may be interrupted.").to_owned());
                    }
                }
                (View::ConfirmSystem(action), _) => {
                    body_lines.push(power_consequence(action).to_owned());
                    if power.confirm_availability(action) == Some(Availability::Challenge) {
                        body_lines
                            .push(t!("The system may ask you to authorize this action.").to_owned());
                    }
                    if download.is_some() && action != PowerAction::Lock {
                        warning_callout =
                            Some(t!("A download is in progress. It may be interrupted.").to_owned());
                    }
                    if matches!(action, PowerAction::Restart | PowerAction::ShutDown)
                        && f.app.state.playing.is_some()
                    {
                        body_lines.push(t!("A game is running. It will be closed.").to_owned());
                    }
                    if action == PowerAction::Sleep && f.app.state.playing.is_some() {
                        body_lines.push(t!("A game is running. It will be suspended.").to_owned());
                    }
                }
                _ => {}
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if view == View::ConfirmQuit {
                body_lines.push(t!("Quitting Aurora may also end this game mode session.").to_owned());
            }
            let Some(confirm_id) = view.confirm_id() else {
                return None;
            };
            let read_only_stop = menu.stop_information();
            let spec = SpConfirmModalSpec {
                title: title.to_owned(),
                body_lines,
                warning_callout,
                cancel_id: if read_only_stop { menu_id("stop-information-back") } else { menu_id("cancel") },
                cancel_label: if read_only_stop { t!("Back").to_owned() } else { t!("Cancel").to_owned() },
                confirm_id,
                confirm_icon: (!read_only_stop).then_some(icon),
                confirm_label: label.to_owned(),
                destructive: !read_only_stop,
            };
            let (outcome, stop_presentation_complete) = if let View::ConfirmStop(id) = view
                && let Some(review) = menu.stop_review.filter(|_| read_only_stop)
            {
                let live = StopScope::current(bp, f, id).filter(|_| review.source_current(bp));
                let frame = ui.ctx().cumulative_frame_nr();
                steam_ui::modals::draw_stop_information_modal(
                    ui, &mut menu.focus, &mut menu.scroll, screen, s, e,
                    stick_delta + wheel, active, &spec, review.paint_scope(),
                    ready && dir.is_none() && review.source_neutral(bp) && review.fresh(live, frame),
                )
            } else if matches!(view, View::ConfirmStop(_)) {
                steam_ui::modals::draw_stop_confirm_modal(
                    ui, &mut menu.focus, &mut menu.scroll, screen, s, e,
                    // The modal owns wheel events and inertia. Keep the physical stick.
                    stick_delta + wheel, active, &spec,
                    menu.stop_review.map(|review| review.paint_scope()),
                )
            } else {
                (steam_ui::modals::draw_confirm_modal(
                    ui, &mut menu.focus, &mut menu.scroll, screen, s, e,
                    stick_delta + wheel, active, &spec,
                ), false)
            };
            // Same deliberate-confirm gate as before: reviewed state, no
            // direction move this frame, and either a primary click or a
            // press that started on the confirm row.
            let pressed = press.then_some(previous).flatten();
            let mut reviewed_ready = ready && dir.is_none();
            if let View::ConfirmStop(id) = view {
                let frame = ui.ctx().cumulative_frame_nr();
                let live = StopScope::current(bp, f, id);
                let neutral = !press && dir.is_none() && menu.key_down.is_none()
                    && menu.pad_target.is_none() && !outcome.cancel_activated
                    && !outcome.confirm_activated && !outcome.dismissed_outside
                    && ui.input(|i| !i.pointer.any_down() && !i.pointer.any_released());
                if let Some(review) = &mut menu.stop_review {
                    let neutral = neutral && review.source_neutral(bp)
                        && (review.force_quit.is_none() || ui.input(|i| {
                            !i.key_down(egui::Key::Enter) && !i.key_down(egui::Key::Space)
                                && !i.key_released(egui::Key::Enter) && !i.key_released(egui::Key::Space)
                        }));
                    let live = live.filter(|_| review.source_current(bp));
                    review.observe(live, frame, now, stop_presentation_complete && active && ready
                        && e >= 0.999 && now >= review.opened + 0.5, neutral);
                    reviewed_ready &= review.source_neutral(bp) && review.fresh(live, frame);
                    if !reviewed_ready {
                        let released = ui.input(|i| i.pointer.any_released()
                            || i.key_released(egui::Key::Enter) || i.key_released(egui::Key::Space));
                        let painted = stop_presentation_complete && active && e >= 0.999
                            && ui.is_visible() && !ui.ctx().will_discard();
                        if let Some(delay) = review.next_presentation_wake(
                            live, frame, now, painted, ready, neutral,
                            review_snapshot_started || (ready && (released || dir.is_some() || press)),
                        ) {
                            if delay.is_zero() { ui.ctx().request_repaint(); }
                            else { ui.ctx().request_repaint_after(delay); }
                        }
                    }
                } else {
                    reviewed_ready = false;
                }
            }
            let action = if read_only_stop {
                // This branch has no affirmative intent even if a stale
                // response were to contain a positive activation.
                (active && reviewed_ready && !outcome.dismissed_outside && outcome.cancel_activated)
                    .then_some(MenuAction::Cancel)
            } else {
                steam_confirm_intent(outcome, active, reviewed_ready,
                    pressed == Some(confirm_id), confirm_action)
            };
            (action, outcome.dismissed_outside)
        }
    };

    if focused && dismissed_outside {
        if menu.dismiss_outside(now) {
            if let Some(command) = menu.take_force_cancel_command() {
                f.app.client.send(command);
            }
            ui.ctx().request_repaint();
        }
    }
    action
}


fn steam_confirm_intent(
    outcome: steam_ui::modals::SpConfirmOutcome,
    active: bool,
    ready_without_move: bool,
    pressed_on_confirm: bool,
    intent: MenuAction,
) -> Option<MenuAction> {
    if outcome.dismissed_outside || !active {
        // Outside/back dismissal is owned by the caller, not a confirm intent.
        None
    } else if outcome.cancel_activated {
        Some(MenuAction::Cancel)
    } else {
        (ready_without_move
            && outcome.confirm_activated
            && (outcome.confirm_clicked_primary || (pressed_on_confirm && outcome.confirm_focused)))
            .then_some(intent)
    }
}

#[cfg(test)]
#[test]
fn w02_power_desktop_capability_and_parent_restore_use_safe_navigation_only() {
    assert!(desktop_switch_intent(true, false).is_none());
    assert!(matches!(desktop_switch_intent(true, true), Some(MenuAction::View(View::ConfirmDesktop))));
    assert!(matches!(desktop_switch_intent(false, false),
        Some(MenuAction::View(View::ConfirmLeave { from_power: true }))));
    let power = PowerStatus::default();
    let blocked = steam_power_model(false, &power, false, false, None);
    assert!(!blocked.desktop_switch_available);
    assert!(blocked.status_notes.iter().any(|n| n.as_str() == t!("No trusted desktop handoff is available.")));
    for (steam, confirm, opener) in [
        (true, View::ConfirmDesktop, "leave"),
        (false, View::ConfirmDesktop, "managed-desktop"),
        (true, View::ConfirmSignOut, "signout"),
        (false, View::ConfirmSignOut, "signout"),
        (true, View::ConfirmClient { restart: true }, "restart-steam"),
        (true, View::ConfirmClient { restart: false }, "quit-client"),
        (false, View::ConfirmQuit, "quit"),
        (true, View::ConfirmLeave { from_power: true }, "exit-big-picture"),
        (false, View::ConfirmLeave { from_power: true }, "leave"),
    ] {
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        menu.open_action_view(View::Power, steam);
        menu.focus.current = Some(menu_id(opener));
        menu.open_action_view(confirm, steam);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(menu.view, View::Power);
        assert_eq!(menu.focus.current, Some(menu_id(opener)));
        assert!(menu.input(&[(Press::A, false), (Press::B, false)], 1.0) == Outcome::None);
        assert_eq!((menu.view, menu.focus.current), (View::Power, Some(menu_id(opener))));
        assert!(menu.closing.is_none() && !menu.press);
        assert!(menu.take_frame_cancellation()); // the restored Power frame
        let _ = menu.input(&[(Press::B, false)], 2.0);
        assert_eq!(menu.view, View::Main);
        assert_eq!(menu.focus.current, Some(menu_id("power")));
    }
    let mut unbound = Menu::new(0.0);
    unbound.set_view(View::ConfirmDesktop);
    assert!(unbound.leave_to_parent());
    assert_eq!(unbound.view, View::Power);
    assert_eq!(unbound.focus.current, Some(menu_id("power-cancel")));
}

#[cfg(test)]
#[test]
fn steam_power_confirmation_back_returns_to_original_row_without_changing_aurora_parent() {
    for (steam, origin) in [(true, View::Power), (false, View::SystemPower)] {
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        menu.set_view(origin);
        menu.open_action_view(View::ConfirmSystem(PowerAction::Restart), steam);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        let _ = menu.input(&[(Press::B, false)], 1.0);
        assert_eq!(menu.view, origin);
        assert_eq!(menu.focus.current, Some(power_row_id(PowerAction::Restart)));
    }
}

#[cfg(test)]
#[test]
fn integrated_confirmation_back_keeps_power_and_running_game_parents_separate() {
    let id = 440;
    let restart = PowerAction::Restart;
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut menu = Menu::new(0.0);
    menu.nav_sounds = false;
    for (origin, prompt, steam_skin, parent, row) in [
        (View::Power, View::ConfirmSystem(restart), true, View::Power, power_row_id(restart)),
        (View::RunningGame(id), View::ConfirmStop(id), true, View::RunningGame(id), menu_id("stop")),
        (View::SystemPower, View::ConfirmSystem(restart), false, View::SystemPower, power_row_id(restart)),
        (View::Main, View::ConfirmStop(id), false, View::Main, menu_id("home")),
    ] {
        menu.open_action_view(origin, steam_skin);
        menu.open_action_view(prompt, steam_skin);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(menu.view, parent);
        assert_eq!(menu.focus.current, Some(row));
        if parent == View::RunningGame(id) || parent.is_in_power_tree() {
            // A second edge in the same batch must not close the restored card.
            assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);
            assert_eq!(menu.view, parent);
            assert_eq!(menu.focus.current, Some(row));
        }

        // The shared drawer consumes cancellation on the parent draw, before
        // the next independent confirmation can own any input.
        let cancelled = menu.take_frame_cancellation();
        assert!(cancelled);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let (down, released) = ui.input(|i| (
                i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary),
            ));
            let blocked = menu.pointer_quarantined(down, released);
            let (dir, press) = menu.take_navigation(!cancelled && !blocked);
            assert!(dir.is_none() && !press);
            menu.focus.begin_drawer(ui, dir, press, |_| false, true);
        });
        textures.finish(&mut output);
        assert_eq!(menu.view, parent);
        assert_eq!(menu.focus.current, Some(row));
    }
}

#[cfg(test)]
#[test]
fn m4_power_confirm_host_blocks_dismiss_unready_and_same_frame_move() {
    use steam_ui::modals::SpConfirmOutcome;
    let actual = || MenuAction::System(PowerAction::Restart);
    let clicked = SpConfirmOutcome {
        dismissed_outside: false, cancel_activated: false,
        confirm_activated: true, confirm_clicked_primary: true, confirm_focused: true,
    };
    assert!(matches!(steam_confirm_intent(clicked, false, true, true, actual()), None));
    assert!(matches!(steam_confirm_intent(clicked, true, false, true, actual()), None));
    let outside = SpConfirmOutcome { dismissed_outside: true, ..clicked };
    assert!(matches!(steam_confirm_intent(outside, true, true, true, actual()), None));
    let back = SpConfirmOutcome { cancel_activated: true, ..clicked };
    assert!(matches!(steam_confirm_intent(back, true, true, true, actual()), Some(MenuAction::Cancel)));
    let controller = SpConfirmOutcome { confirm_clicked_primary: false, ..clicked };
    let lost_focus = SpConfirmOutcome { confirm_focused: false, ..controller };
    assert!(matches!(steam_confirm_intent(lost_focus, true, true, true, actual()), None));
    assert!(matches!(steam_confirm_intent(controller, true, true, false, actual()), None));
    assert!(matches!(steam_confirm_intent(controller, true, true, true, actual()), Some(MenuAction::System(PowerAction::Restart))));
}

pub(super) fn clipped_child(ui: &mut Ui, bounds: Rect, clip: Rect) -> Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
    child.set_clip_rect(clip);
    child
}

pub(super) fn scroll_body(
    ui: &Ui,
    focus: &Focus,
    scroll: &mut Scroller,
    viewport: Rect,
    height: f32,
    stick: f32,
    active: bool,
) {
    scroll_body_with_follow(ui, focus, scroll, viewport, height, stick, active, true);
}

// Content is measured as a length, but the viewport is stored as two
// f32 screen edges. Subtracting those edges need not recover the length
// used by Rect::from_min_size (e.g. a seven-row centered context menu).
// Only retire the positive round-trip residue if adding the SAME measured
// length at the actual viewport origin agrees with its actual bottom.
// There is no pixel/scale epsilon: any representable clipped bottom stays
// scrollable, including the genuine three-row Manage aperture.
fn scroll_body_height(viewport: Rect, height: f32) -> f32 {
    let view = viewport.height();
    if view.is_finite() && view > 0.0 && height.is_finite() && height > view
        && viewport.top().is_finite() && viewport.bottom().is_finite()
        && viewport.top() + height == viewport.bottom()
    {
        view
    } else {
        height
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scroll_body_with_follow(
    ui: &Ui,
    focus: &Focus,
    scroll: &mut Scroller,
    viewport: Rect,
    height: f32,
    stick: f32,
    active: bool,
    follow_focus: bool,
) {
    let wheel = if active && ui.rect_contains_pointer(viewport.intersect(ui.clip_rect())) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    scroll_body_with_wheel(ui, focus, scroll, viewport, height, stick, active, follow_focus, wheel);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scroll_body_with_wheel(
    ui: &Ui, focus: &Focus, scroll: &mut Scroller, viewport: Rect, height: f32,
    stick: f32, active: bool, follow_focus: bool, wheel: f32,
) {
    if active {
        scroll.target += stick - wheel;
        if follow_focus {
            scroll.follow_drawer(focus, viewport, wheel != 0.0 || stick != 0.0);
        }
    }
    // One local extent governs both the actual scroll limits and the thumb.
    // Do not change the viewport/clip, row geometry, focus or contact guards.
    let height = scroll_body_height(viewport, height);
    let view = viewport.height();
    scroll.clamp(height, view);
    let pos = scroll.pos;
    if !scroll.step(ui) && pos != scroll.pos {
        ui.ctx().request_repaint();
    }
    if view > 0.0 && height > view {
        let thumb = (view * view / height).clamp(view.min(24.0), view);
        let offset = (pos / (height - view)).clamp(0.0, 1.0) * (view - thumb);
        let rect = Rect::from_min_size(pos2(viewport.right() - 8.0, viewport.top() + offset), vec2(3.0, thumb));
        ui.painter().rect_filled(rect, 2.0, Color32::from_white_alpha(76));
    }
}

#[cfg(test)]
mod w52_menu_viewport_rounding_tests {
    use super::*;

    fn scrollbar(rects: &[egui::epaint::ClippedShape], viewport: Rect) -> Option<Rect> {
        rects.iter().find_map(|entry| match &entry.shape {
            egui::Shape::Rect(shape)
                if shape.fill == Color32::from_white_alpha(76)
                    && shape.rect.left() == viewport.right() - 8.0
                    && shape.rect.width() == 3.0 =>
                Some(shape.rect),
            _ => None,
        })
    }

    #[test]
    fn w52_full_context_menu_roundtrip_has_no_fake_scroll_extent() {
        // Exact binary32 measurements from the observed seven-row menu.
        let height = 469.199981689453125_f32;
        let view = Rect::from_min_size(pos2(767.0, 308.0), vec2(386.0, height));
        assert_eq!(view.height(), 469.199951171875_f32);
        assert!(height > view.height());
        assert_eq!(view.top() + height, view.bottom());
        assert_eq!(scroll_body_height(view, height), view.height());

        // Check the flat row/gap counts at the user scales, translated screen
        // origins and the native three-row Manage aperture. Exact fits may
        // round short or tall; neither creates a scroll range.
        for scale in [1.0_f32, 1.15, 1.38, 1.42, 1.50, 1.42 * 1.15, 1.42 * 1.50] {
            for (rows, gaps) in [(7.0, 2.0), (3.0, 0.0)] {
                let row_h = 48.0 * scale;
                let height = row_h * rows + (2.0 * scale).max(1.0) * gaps;
                for top in [0.0, 73.625, 308.0, 308.5, 512.25] {
                    let full = Rect::from_min_size(pos2(100.0, top), vec2(400.0, height));
                    assert!(scroll_body_height(full, height) <= full.height(),
                        "full rows do not scroll: scale={scale}, rows={rows}, top={top}");
                    // Change the real lower edge by an actual representable
                    // coordinate; don't swallow a small but genuine clip.
                    let below = f32::from_bits(full.bottom().to_bits() - 1);
                    let clipped = Rect::from_min_max(full.min, pos2(full.right(), below));
                    if clipped.height() < height {
                        assert_eq!(scroll_body_height(clipped, height), height,
                            "real clipped bottom survives: scale={scale}, rows={rows}, top={top}");
                    }
                    // A Manage list with additional local actions or a
                    // taller wrapped/content row must preserve its full length.
                    assert_eq!(scroll_body_height(full, height + row_h), height + row_h);
                }
            }
        }
    }

    #[test]
    fn w52_scroll_body_paint_and_clamp_share_the_actual_overflow() {
        let height = 469.199981689453125_f32;
        let full = Rect::from_min_size(pos2(767.0, 308.0), vec2(386.0, height));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let focus = Focus::default();
        let mut scroll = Scroller::default();
        scroll.pos = 0.25;
        scroll.target = 1.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let body = clipped_child(ui, full, full);
            scroll_body(&body, &focus, &mut scroll, full, height, 30.0, true);
        });
        textures.finish(&mut out);
        assert_eq!((scroll.pos, scroll.target), (0.0, 0.0));
        assert!(scrollbar(&out.shapes, full).is_none(), "fully visible menu paints no false thumb");

        // A representable one-coordinate cut is real, even when its thumb
        // fills nearly the entire aperture. No arbitrary near-zero threshold.
        let clipped = Rect::from_min_max(full.min, pos2(full.right(),
            f32::from_bits(full.bottom().to_bits() - 1)));
        let max = height - clipped.height();
        assert!(max > 0.0);
        scroll.pos = max;
        scroll.target = max;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let body = clipped_child(ui, clipped, clipped);
            scroll_body(&body, &focus, &mut scroll, clipped, height, 0.0, true);
        });
        textures.finish(&mut out);
        assert_eq!((scroll.pos, scroll.target), (max, max));
        assert!(scrollbar(&out.shapes, clipped).is_some());
    }

    #[test]
    fn w52_real_long_menu_follows_the_last_row_and_keeps_manual_scroll() {
        let view = Rect::from_min_size(pos2(700.0, 300.0), vec2(400.0, 180.0));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let last = Id::new("w52-menu-real-last-row");
        let height = 720.0;
        let row_h = 60.0;
        let max = height - view.height();
        focus.current = Some(last);

        // The real Focus/Scroller path reveals an initially clipped last
        // row; the initial focus edge is navigation, not an activation.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let body = clipped_child(ui, view, view);
            let rect = Rect::from_min_size(pos2(view.left(), view.top() + height - row_h - scroll.pos),
                vec2(view.width(), row_h));
            let hit = focus.item(&body, last, rect, view, Place::Page);
            assert!(hit.focused && !hit.activated);
            assert!(hit.response.is_none());
            focus.end(&[last], last);
            scroll_body(&body, &focus, &mut scroll, view, height, 0.0, true);
        });
        textures.finish(&mut out);
        assert_eq!(scroll.target, max);
        assert_eq!(focus.current, Some(last));
        assert!(scrollbar(&out.shapes, view).is_some());

        // At the settled limit the last row is fully inside the real clip.
        // The same existing key remains reachable and the thumb is at end.
        scroll.pos = max;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let body = clipped_child(ui, view, view);
            let rect = Rect::from_min_size(pos2(view.left(), view.top() + height - row_h - scroll.pos),
                vec2(view.width(), row_h));
            let hit = focus.item(&body, last, rect, view, Place::Page);
            assert!(hit.focused && !hit.activated && view.contains_rect(rect));
            assert_eq!(hit.response.expect("visible last row").interact_rect, rect);
            focus.end(&[last], last);
            scroll_body(&body, &focus, &mut scroll, view, height, 0.0, true);
        });
        textures.finish(&mut out);
        assert_eq!(scroll.target, max);
        let thumb = scrollbar(&out.shapes, view).expect("real menu scrollbar");
        assert!((thumb.bottom() - view.bottom()).abs() < 0.001);
        assert!(thumb.height() < view.height());

        // Real touch/stick/track displacement still uses the existing scroll
        // target; do not snap back to focus or clear focus just to hide a bar.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let body = clipped_child(ui, view, view);
            scroll_body_with_follow(&body, &focus, &mut scroll, view, height, -60.0, true, false);
        });
        textures.finish(&mut out);
        assert_eq!(scroll.target, max - 60.0);
        assert_eq!(focus.current, Some(last));
        assert!(scrollbar(&out.shapes, view).is_some());
    }
}

pub(super) struct DrawerRows<'a> {
    pub ui: &'a Ui,
    pub theme: &'a Theme,
    pub focus: &'a mut Focus,
    pub clip: Rect,
    pub span: Rangef,
    pub y: f32,
    pub s: f32,
    pub active: bool,
    pub place: Place,
    /// Open/airy visual mode (used by Quick Access): calmer surface fills and wider breathing room.
    pub open_style: bool,
}

impl DrawerRows<'_> {
    pub fn next_rect(&mut self, height: f32) -> Rect {
        let gap = if self.open_style { 10.0 } else { 8.0 };
        let rect = Rect::from_min_size(pos2(self.span.min, self.y), vec2(self.span.span(), height * self.s));
        self.y = rect.bottom() + gap * self.s;
        rect
    }

    pub fn gap(&mut self, amount: f32) {
        self.y += amount * self.s;
    }

    pub fn caption(&mut self, label: &str) {
        self.y += 6.0 * self.s;
        let rect = Rect::from_min_size(pos2(self.span.min + 4.0 * self.s, self.y), vec2(self.span.span() - 8.0 * self.s, 26.0 * self.s));
        paint::line(
            self.ui.painter(),
            rect.left_center(),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(15.5 * self.s),
            self.theme.text_faint,
            rect.width(),
        );
        self.y = rect.bottom() + 6.0 * self.s;
    }

    pub fn tile(&mut self, id: Id, rect: Rect) -> Hit {
        let clip = if self.active { self.clip } else { Rect::NOTHING };
        let hit = self.focus.item(self.ui, id, rect, clip, self.place);
        let radius = if self.open_style { 12.0 * self.s } else { 10.0 * self.s };
        let idle = if self.open_style {
            Color32::from_white_alpha(9)
        } else {
            self.theme.surface
        };
        let active_bg = if self.open_style {
            w::mix(self.theme.raised, self.theme.accent.gamma_multiply(0.22), 0.25)
        } else {
            self.theme.surface_hover
        };
        self.ui.painter().rect_filled(rect, paint::radius(radius), w::mix(idle, active_bg, hit.glow));
        if hit.focused {
            self.focus.ring_around_clipped(rect, radius, self.clip);
        }
        hit
    }

    pub fn button(&mut self, id: Id, icon: &str, label: &str, value: &str, danger: bool) -> bool {
        self.draw_button(id, icon, label, value, danger, false)
    }

    fn menu_button(&mut self, id: Id, icon: &str, label: &str, value: &str, danger: bool) -> bool {
        self.draw_button(id, icon, label, value, danger, true)
    }

    fn draw_button(&mut self, id: Id, icon: &str, label: &str, value: &str, danger: bool, menu: bool) -> bool {
        let h = if self.open_style { 56.0 } else { 50.0 };
        let r = self.next_rect(h);
        let hit = self.tile(id, r);
        let color = if danger { self.theme.danger } else { self.theme.text };
        if menu && self.active { paint::qa_record_menu_control(self.ui.painter(), id, r.intersect(self.clip), label); }
        self.button_text(r, icon, label, value, color);
        hit.activated
    }

    pub fn button_text(&self, r: Rect, icon: &str, label: &str, value: &str, color: Color32) {
        let s = self.s;
        let p = self.ui.painter();
        let pad_x = if self.open_style { 18.0 * s } else { 16.0 * s };
        p.text(pos2(r.left() + pad_x, r.center().y), Align2::LEFT_CENTER, icon, w::font(23.0 * s), color);
        let value_width = paint::text_width(p, value, w::font_medium(18.0 * s)).min(r.width() * 0.36);
        let x = r.left() + pad_x + 36.0 * s;
        paint::line(
            p,
            pos2(x, r.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(20.5 * s),
            color,
            (r.width() - (pad_x * 2.0 + 48.0 * s) - value_width).max(0.0),
        );
        if !value.is_empty() {
            paint::line(
                p,
                pos2(r.right() - pad_x, r.center().y),
                Align2::RIGHT_CENTER,
                value,
                w::font_medium(18.0 * s),
                self.theme.text_dim,
                value_width,
            );
        }
    }

    pub fn heading(&mut self, label: &str) {
        let rect = self.next_rect(34.0);
        paint::line(
            self.ui.painter(),
            pos2(rect.left() + 2.0 * self.s, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_bold(24.0 * self.s),
            self.theme.text,
            rect.width(),
        );
    }

    pub fn note(&mut self, text: &str) {
        let r = paint::wrapped(
            self.ui.painter(),
            pos2(self.span.min + 4.0 * self.s, self.y),
            text,
            w::font(17.5 * self.s),
            self.theme.text_dim,
            (self.span.span() - 8.0 * self.s).max(40.0),
            4,
        );
        self.y = r.bottom() + 16.0 * self.s;
    }

    pub fn separator(&mut self) {
        let h = if self.open_style { 22.0 } else { 12.0 };
        let r = self.next_rect(h);
        self.ui.painter().hline(r.x_range().shrink(4.0 * self.s), r.center().y, Stroke::new(1.0, Color32::from_white_alpha(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m44i_native_drawer_reversal_has_no_nominal_terminal_wake() {
        for hz in [60.0, 120.0] {
            for (name, duration, nominal) in [
                ("left-Steam", SpMotion::MAIN_MENU_SLIDE_SECS, 0.300_f64),
                ("right-QAM", 0.24, 0.240),
            ] {
                let dt = 1.0 / hz;
                let start = 128.0;
                let mut open = DrawerOpen::new(start);
                let closed_at = start + dt;
                let before_close = open.position(closed_at, None, duration, false).unwrap().0;
                assert_eq!(
                    open.position(closed_at, Some(closed_at), duration, false),
                    Some((before_close, true)),
                );

                let reverse_at = closed_at + dt * 1.125;
                let retracting = open.position(reverse_at, Some(closed_at), duration, false).unwrap().0;
                assert!(0.0 < retracting && retracting < before_close);
                open = open.reverse_close(reverse_at, closed_at, duration);
                assert_eq!(
                    open.present(reverse_at, None, duration, false),
                    Some((retracting, true)),
                );

                let end = reverse_at + nominal;
                let mut previous = retracting;
                for i in 1.. {
                    let jitter = if i % 2 == 0 { -0.125 } else { 0.125 };
                    let now = reverse_at + dt * (f64::from(i) + jitter);
                    if now >= end { break; }
                    let (sample, moving) = open.present(now, None, duration, false).unwrap();
                    assert!(moving && sample >= previous && sample <= 1.0, "{name} {hz} Hz {i}");
                    previous = sample;
                }
                assert!(open.present(end - dt * 0.125, None, duration, false).unwrap().1);
                assert_eq!(
                    open.present(end, None, duration, false), Some((1.0, false)),
                    "{name} {hz} Hz: terminal open must not request another frame",
                );
                assert_eq!(open.present(end + dt, None, duration, false), Some((1.0, false)));
                assert!(open.position(end + nominal - dt * 0.125, Some(end), duration, false).unwrap().1);
                assert_eq!(
                    open.position(end + nominal, Some(end), duration, false), None,
                    "{name} {hz} Hz: terminal close must release the layer",
                );
                assert_eq!(open.position(end + nominal + dt, Some(end), duration, false), None);
            }
        }
    }

    #[test]
    fn m41w_steam_quit_cancel_reflow_rejects_the_old_up_and_returns_once_on_fresh_click() {
        use steam_ui::modals::{PowerModalItemAction, SpConfirmModalSpec};
        use egui::{Event, Modifiers, PointerButton};
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        // Exercise both a retained hit from the old pass and a reflow that
        // has already painted underneath a stationary held mouse.
        for reflow_on_up in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            super::super::paint::set_reduced_motion_ctx(&ctx, true);
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.open_action_view(View::Power, true);
            let opener = menu_id("quit-client");
            let child = View::ConfirmClient { restart: false };
            let (title, label, icon, _) = client_confirmation(false);
            let spec = SpConfirmModalSpec {
                title: title.into(), body_lines: vec![], warning_callout: None,
                cancel_id: menu_id("cancel"), cancel_label: t!("Cancel").into(),
                confirm_id: child.confirm_id().unwrap(), confirm_icon: Some(icon),
                confirm_label: label.into(), destructive: true,
            };
            let model = steam_power_model(false, &PowerStatus::default(), true, false, None);
            let original = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 640.0));
            let larger = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 800.0));
            let mut counts = [0; 3]; // review opened, Cancel, affirmative; no dispatcher
            let mut frame = |menu: &mut Menu, bounds, events| {
                let mut responses = (None, None);
                let mut selected = None;
                let mut confirmation = None;
                let mut outside = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(bounds), events, focused: true, ..Default::default()
                }, |ui| {
                    let cancelled = menu.take_frame_cancellation();
                    let (down, up) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
                    let blocked = menu.pointer_quarantined(down, up);
                    let active = !cancelled && !blocked;
                    let (dir, press) = menu.take_navigation(active);
                    menu.focus.begin_drawer(ui, dir, press, |_| false, false);
                    if menu.view == View::Power {
                        (selected, outside) = steam_ui::modals::draw_power_modal_for_client(ui,
                            &mut menu.focus, &mut menu.scroll, bounds, 1.0, 1.0, 1.0, 0.0,
                            active, &model, [true, false]);
                        responses.0 = ui.ctx().read_response(opener);
                    } else {
                        let hit = steam_ui::modals::draw_confirm_modal(ui, &mut menu.focus,
                            &mut menu.scroll, bounds, 1.0, 1.0, 0.0, active, &spec);
                        outside = hit.dismissed_outside;
                        confirmation = steam_confirm_intent(hit, active, true, false, client_confirmation(false).3);
                        responses = (ui.ctx().read_response(spec.cancel_id), ui.ctx().read_response(spec.confirm_id));
                    }
                });
                textures.finish(&mut out);
                assert!(!outside, "the held mouse stays inside the dialog, not on the scrim");
                if let Some(action) = selected {
                    assert_eq!(action, PowerModalItemAction::QuitClient);
                    counts[0] += 1;
                    menu.open_action_view(child, true);
                }
                match confirmation {
                    Some(MenuAction::Cancel) => { counts[1] += 1; assert!(menu.leave_to_parent()); }
                    Some(MenuAction::ClientLifecycle(false)) => { counts[2] += 1; }
                    None => {}
                    _ => panic!("unexpected Steam menu intent"),
                }
                (responses.0, responses.1, counts)
            };
            frame(&mut menu, original, vec![]);
            let quit = frame(&mut menu, original, vec![]).0.expect("real enabled Quit row").rect.center();
            frame(&mut menu, original, vec![Event::PointerMoved(quit), edge(quit, true)]);
            assert_eq!(frame(&mut menu, original, vec![edge(quit, false)]).2, [1, 0, 0]);
            assert_eq!(menu.view, child);
            frame(&mut menu, original, vec![]);
            let initial = frame(&mut menu, original, vec![]).0.unwrap();
            assert_eq!(initial.rect, initial.interact_rect);
            let old = initial.rect.center();
            let down = frame(&mut menu, original, vec![Event::PointerMoved(old), edge(old, true)]).0.unwrap();
            assert!(down.is_pointer_button_down_on(), "the native down belongs to the old Cancel");
            if !reflow_on_up { frame(&mut menu, larger, vec![]); }
            let (cancel, confirm, intents) = frame(&mut menu, larger, vec![edge(old, false)]);
            let (cancel, confirm) = (cancel.unwrap(), confirm.unwrap());
            assert!(larger.contains_rect(cancel.rect) && cancel.rect == cancel.interact_rect);
            assert!(!cancel.rect.contains(old) && !confirm.rect.contains(old));
            assert_eq!(intents, [1, 0, 0], "stale up must not leave the current review or issue Quit");
            assert_eq!(menu.view, child);
            let fresh = cancel.rect.center();
            frame(&mut menu, larger, vec![Event::PointerMoved(fresh), edge(fresh, true)]);
            assert_eq!(frame(&mut menu, larger, vec![edge(fresh, false)]).2, [1, 1, 0]);
            assert_eq!((menu.view, menu.focus.current), (View::Power, Some(opener)));
            assert_eq!(frame(&mut menu, larger, vec![]).2, [1, 1, 0]);
        }
    }

    #[test]
    fn closing_layer_respects_physical_pixels_and_transparency() {
        assert!(!retracted(false, 0.0, 560.0, 1.0));
        assert!(!retracted(true, 0.01, 20.0, 1.0));
        assert!(!retracted(true, 0.001, 500.0, 1.0));
        assert!(!retracted(true, 0.0005, 500.0, 2.0));
        assert!(retracted(true, 0.0005, 500.0, 1.0));
        assert!(!retracted(true, f32::NAN, 500.0, 1.0));
        assert!(!retracted(true, 0.0001, 500.0, 0.0));
        for (width, secs) in [(560.0, 0.28), (660.0, 0.24)] {
            let close = |elapsed| drawer_extent(1.0 + elapsed, 0.0, Some(1.0), secs);
            assert!(!retracted(true, close(f64::from(secs) * 0.88), width, 1.0));
            assert!(retracted(true, close(f64::from(secs) * 0.92), width, 1.0));
        }
    }

    #[test]
    fn instant_drawers_open_fully_and_release_on_the_close_event() {
        for secs in [0.24, 0.28] {
            assert_eq!(drawer_position(0.0, 0.0, None, secs, true), Some((1.0, false)));
            assert_eq!(drawer_position(0.0, 0.0, Some(0.0), secs, true), None);
            assert_eq!(drawer_position(0.0, 0.0, None, secs, false), Some((0.0, true)));
            let (fraction, animating) = drawer_position(0.1, 0.0, None, secs, false).unwrap();
            assert!(fraction > 0.0 && fraction < 1.0 && animating);
            assert_eq!(drawer_position(1.0, 0.0, None, secs, false), Some((1.0, false)));
            assert_eq!(drawer_position(2.0, 0.0, Some(1.0), secs, false), None);
        }
    }

    #[test]
    fn instant_drawers_are_opt_in_and_survive_preference_reload() {
        let mut prefs: crate::app::Prefs = serde_json::from_str("{}").unwrap();
        assert!(!prefs.bigpicture_instant_menus);
        prefs.bigpicture_instant_menus = true;
        let encoded = serde_json::to_string(&prefs).unwrap();
        assert!(serde_json::from_str::<crate::app::Prefs>(&encoded).unwrap().bigpicture_instant_menus);
    }

    #[test]
    fn quit_confirmation_focuses_cancel() {
        let mut menu = Menu::new(0.0);
        menu.set_view(View::Power);
        menu.focus.current = Some(menu_id("quit"));
        menu.set_view(View::ConfirmQuit);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
    }

    #[test]
    fn quit_download_detects_active_paused_and_queued_and_ignores_finished() {
        let mut state = client::State::default();
        assert_eq!(quit_download(&state), None);

        state.downloads.insert(
            10,
            DownloadStatus { app_id: 10, phase: DownloadPhase::Done, ..Default::default() },
        );
        state.downloads.insert(
            11,
            DownloadStatus { app_id: 11, phase: DownloadPhase::Failed, ..Default::default() },
        );
        assert_eq!(quit_download(&state), None);

        state.download_queue.push(42);
        assert_eq!(quit_download(&state), Some(42));

        state.downloads.insert(
            17,
            DownloadStatus { app_id: 17, phase: DownloadPhase::Downloading, paused: true, ..Default::default() },
        );
        assert_eq!(quit_download(&state), Some(17));

        let mut menu = Menu::new(0.0);
        menu.set_view(View::ConfirmQuit);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        let first_review = Review {
            account: 7,
            playing: None,
            playing_revision: state.playing_revision,
            download_consent: Some(DownloadConsent::capture(&state)),
            download_continuity: Some(crate::app::exit_download_continuity(&state)),
            power: None,
        };
        // First frame must be reviewed before confirmation can succeed.
        assert!(!menu.review(&first_review, false));
        assert!(menu.review(&first_review, false));
        // Canceling via B returns to Power without exiting.
        menu.input(&[(Press::B, false)], 1.0);
        assert_eq!(menu.view, View::Power);
        assert!(menu.closing.is_none());
    }

    #[test]
    fn guide_cancels_each_confirmation_without_exiting() {
        for (view, parent) in
            [(View::ConfirmQuit, View::Power), (View::ConfirmSignOut, View::Power), (View::ConfirmStop(42), View::Main)]
        {
            let mut menu = Menu::new(0.0);
            menu.set_view(view);
            assert!(menu.input(&[(Press::Guide, false), (Press::A, false)], 1.0) == Outcome::None);
            assert_eq!(menu.view, parent);
            assert!(!menu.press);
            assert!(menu.closing.is_none());
        }
    }

    #[test]
    fn back_returns_from_power_before_closing() {
        let mut menu = Menu::new(0.0);
        menu.set_view(View::Power);
        menu.input(&[(Press::B, false)], 1.0);
        assert_eq!(menu.view, View::Main);
        assert!(menu.closing.is_none());
        assert!(menu.take_frame_cancellation()); // the restored Main frame
        menu.input(&[(Press::B, false)], 2.0);
        assert!(menu.closing.is_some());
    }

    #[test]
    fn w52_guide_reopen_keeps_edge_scrim_and_parent_b_until_fresh_paint() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let origin = Id::unique("w52-guide-page");
        let mut paint = |extent: f32| {
            let mut panel = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                panel = drawer_panel_on_edge(ui, &theme, screen, 400.0, 1.0, extent, "w52-guide", DrawerEdge::Left).0;
            });
            textures.finish(&mut out);
            let alpha = Color32::from_black_alpha((150.0 * extent) as u8);
            assert!(out.shapes.iter().any(|item| {
                matches!(&item.shape, egui::Shape::Rect(shape) if shape.rect == screen && shape.fill == alpha)
            }));
            panel
        };

        let mut bp = BigPicture::default();
        bp.focus.current = Some(origin);
        bp.open_menu(1.0);
        let secs = f64::from(Menu::slide_secs(true));
        let now = 2.0 + secs * 0.24;
        let guide = [(Press::Guide, false), (Press::B, false), (Press::A, false)];
        let prior = bp.menu.as_mut().unwrap();
        prior.capture_parent_focus(Some(origin));
        prior.input_steam_launcher(&[(Press::Guide, false)], 2.0);
        assert_eq!(prior.closing, Some(2.0));
        let (before, animating) = prior.position(now, true, false).unwrap();
        assert!(animating && (0.0..1.0).contains(&before));
        assert!(prior.wants_guide_reopen(&guide));
        assert!(!prior.wants_guide_reopen(&[(Press::B, false), (Press::Start, false)]));
        assert!(!prior.wants_guide_reopen(&[(Press::Guide, false), (Press::ToggleOsk, false)]));

        bp.open_menu(now);
        assert_eq!(bp.focus.current, Some(origin));
        let next = bp.menu.as_mut().unwrap();
        let (after, animating) = next.position(now, true, false).unwrap();
        assert!(animating);
        assert_eq!(before, after, "the reversal begins at the sampled closing extent");
        assert_eq!(paint(before), paint(after), "the edge and scrim use the same extent");
        assert!(next.position(now + secs * 0.2, true, false).unwrap().0 > after);
        assert_eq!(next.position(now + secs + 0.01, true, false), Some((1.0, false)));
        assert_eq!(next.position(now, true, true), Some((1.0, false)));
        next.input(&[(Press::B, false)], now);
        next.input(&[(Press::A, false), (Press::Start, false)], now);
        assert!(next.closing.is_none() && !next.press && next.view == View::Main);
        assert!(next.take_frame_cancellation(), "the first paint is still fenced");
        assert!(next.pointer_quarantined(false, true), "a pointer release from the old view is not a click");
        assert!(!next.pointer_quarantined(false, false));
        next.input(&[(Press::B, false)], now + 0.02);
        assert!(next.closing.is_some(), "a fresh Back closes, not goes to the covered page");
        assert!(next.position(now + secs + 0.1, true, false).is_none());
        let mut restored = None;
        next.restore_parent_focus(&mut restored);
        assert_eq!(restored, Some(origin));
    }

    #[test]
    fn left_drawer_slides_from_x_zero_and_right_drawer_stays_on_right_edge() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
        let width = steam_ui::main_menu::compute_main_menu_width(screen, 1.0);
        assert!((width - 240.0).abs() < 0.01);

        let (closed_l, out_closed_l) = drawer_panel_rects(screen, width, 0.0, DrawerEdge::Left);
        assert!((closed_l.right() - 0.0).abs() < 0.01);
        assert!((closed_l.left() - -240.0).abs() < 0.01);
        assert_eq!(out_closed_l, screen);

        let (mid_l, out_mid_l) = drawer_panel_rects(screen, width, 0.5, DrawerEdge::Left);
        assert!((mid_l.left() - -120.0).abs() < 0.01);
        assert!((mid_l.right() - 120.0).abs() < 0.01);
        assert!((out_mid_l.left() - 120.0).abs() < 0.01);

        let (open_l, out_open_l) = drawer_panel_rects(screen, width, 1.0, DrawerEdge::Left);
        assert!((open_l.left() - 0.0).abs() < 0.01);
        assert!((open_l.right() - 240.0).abs() < 0.01);
        assert!((out_open_l.left() - 240.0).abs() < 0.01);
        assert!((out_open_l.right() - 1920.0).abs() < 0.01);

        let (open_r, out_open_r) = drawer_panel_rects(screen, 380.0, 1.0, DrawerEdge::Right);
        assert!((open_r.right() - 1920.0).abs() < 0.01);
        assert!((open_r.left() - (1920.0 - 380.0)).abs() < 0.01);
        assert!((out_open_r.right() - open_r.left()).abs() < 0.01);
    }

    #[test]
    fn m25a_fast_root_reopen_keeps_same_owner_focus_and_scroll_without_old_input() {
        use steam_ui::main_menu::MainMenuScope;
        let origin=Id::new("m25a-fixture-library-card");
        let scope=MenuParentScope{menu:MainMenuScope{owner:7,login:3,playing_revision:4,page:5,account:Some((7,11))},
            surface:super::super::PictureSurface::Launcher,viewport:egui::ViewportId::ROOT};
        let old=||{
            let mut menu=Menu::new(0.0);let mut parent=Some(origin);
            menu.observe_parent_scope(scope,&mut parent);
            menu.focus.current=Some(menu_id("library"));
            menu.scroll.pos=48.0;menu.scroll.target=96.0;
            menu.press=true;menu.closing=Some(1.0);menu
        };
        let mut same=Menu::open_from(Some(old()),1.1,true);
        let mut parent=Some(origin);same.observe_parent_scope(scope,&mut parent);
        assert_eq!(same.focus.current,Some(menu_id("library")));
        assert_eq!((same.scroll.pos,same.scroll.target),(48.0,48.0));
        assert!(!same.press&&same.wait_pointer_up&&same.cancelled);
        assert!(same.root_reopen.is_none());
        let mut restored=None;same.restore_parent_focus(&mut restored);assert_eq!(restored,Some(origin));
        let mut changed=Menu::open_from(Some(old()),1.1,true);
        let replacement=MenuParentScope{menu:MainMenuScope{page:6,..scope.menu},..scope};
        changed.observe_parent_scope(replacement,&mut parent);
        assert_eq!(changed.focus.current,Some(menu_id("home")));
        assert_eq!((changed.scroll.pos,changed.scroll.target),(0.0,0.0));
        changed.observe_parent_scope(scope,&mut parent);
        assert_eq!(changed.focus.current,Some(menu_id("home")));
        assert!(changed.root_reopen.is_none()&&changed.parent_retired);
    }

    #[test]
    fn menu_captures_and_restores_parent_focus_unless_navigated() {
        let origin = Id::unique("parent-tile");
        let mut menu = Menu::new(0.0);
        menu.capture_parent_focus(Some(origin));
        // Subsequent frames must not overwrite the captured origin.
        menu.capture_parent_focus(Some(Id::unique("other-tile")));
        assert_eq!(menu.parent_focus, Some(origin));

        let mut bp_focus = None;
        menu.restore_parent_focus(&mut bp_focus);
        assert_eq!(bp_focus, Some(origin));

        // When the menu navigated to a new tab/page, closing must not clobber the new focus.
        let new_target = Id::unique("new-page-focus");
        let mut bp_focus_after_nav = Some(new_target);
        menu.navigated = true;
        menu.restore_parent_focus(&mut bp_focus_after_nav);
        assert_eq!(bp_focus_after_nav, Some(new_target));
    }

    #[test]
    fn w52_left_menu_parent_owner_return_retires_same_account_generation_and_aba() {
        use steam_ui::main_menu::MainMenuScope;
        let origin=steam_ui::chrome::top_avatar_id();
        let scope=MenuParentScope { menu:MainMenuScope{owner:7,login:3,playing_revision:4,page:5,account:Some((7,11))},
            surface:super::super::PictureSurface::Launcher,viewport:egui::ViewportId::ROOT };
        let mut menu=Menu::new(0.0);
        let mut current=Some(origin);
        menu.observe_parent_scope(scope,&mut current);
        assert_eq!(menu.parent_focus,Some(origin));
        let mut target=None;menu.restore_parent_focus(&mut target);assert_eq!(target,Some(origin));
        let replacement=MenuParentScope{menu:MainMenuScope{account:Some((7,12)),..scope.menu},..scope};
        menu.press=true;menu.dir=Some(Dir::Down);
        menu.observe_parent_scope(replacement,&mut current);
        assert_eq!(current,None);
        assert!(menu.parent_retired && menu.parent_focus.is_none() && menu.cancelled && menu.wait_pointer_up);
        assert!(!menu.press && menu.dir.is_none());
        menu.observe_parent_scope(scope,&mut current); // ABA cannot rearm the old bookmark
        let mut target=None;
        menu.restore_parent_focus(&mut target);assert_eq!(target,None);
        let mut independently_registered=Some(origin);
        menu.restore_parent_focus(&mut independently_registered);
        assert_eq!(independently_registered,Some(origin),"no overwrite of a different owner's fresh current focus");
        let fresh=Id::new("fixture-new-page");
        let mut target=Some(fresh);menu.restore_parent_focus(&mut target);assert_eq!(target,Some(fresh));
        menu.closing=Some(1.0);
        let reopened=Menu::open_from(Some(menu),1.1,true);
        assert!(reopened.parent_retired && reopened.parent_focus.is_none());
        let mut target=None;reopened.restore_parent_focus(&mut target);assert_eq!(target,None);
        let mut unproved=Menu::new(2.0);
        let mut target=Some(origin);
        unproved.observe_parent_scope(MenuParentScope{menu:MainMenuScope{account:None,..scope.menu},..scope},&mut target);
        assert_eq!(target,None);assert!(unproved.parent_retired);
    }

    #[test]
    fn steam_skin_detection_defaults_to_steam_game_mode_and_tracks_active_skin() {
        let ctx = egui::Context::default();
        assert!(is_steam_skin(&ctx));
        // Retired aliases must never override a fresh context's canonical key.
        ctx.data_mut(|d| {
            d.insert_temp(Id::NULL, ActiveSkin::AuroraDefault);
            d.insert_temp(Id::unique("aurora_steam_skin_active"), false);
        });
        assert!(is_steam_skin(&ctx));

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
        assert!(!is_steam_skin(&ctx));

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        assert!(is_steam_skin(&ctx));
    }

    #[test]
    fn steam_modal_card_is_centered_and_bounded_at_720p_and_1080p() {
        for (w, h, s) in [(1280.0, 720.0, 1.0), (1920.0, 1080.0, 1.35)] {
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(w, h));
            let card = steam_modal_card_rect(screen, s, 400.0 * s);
            assert!(screen.contains_rect(card));
            assert!((card.center().x - screen.center().x).abs() < 0.5);
            assert!((card.center().y - screen.center().y).abs() < 0.5);
            assert!((card.width() - (460.0 * s).min(w - 48.0 * s)).abs() < 0.5);
        }
    }

    #[test]
    fn steam_drawer_width_scales_from_240px_and_clamps_narrow_viewports() {
        let wide = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
        assert!((steam_ui::main_menu::compute_main_menu_width(wide, 1.0) - 240.0).abs() < 0.01);
        assert!((steam_ui::main_menu::compute_main_menu_width(wide, 1.25) - 300.0).abs() < 0.01);

        let narrow = Rect::from_min_max(pos2(0.0, 0.0), pos2(220.0, 600.0));
        assert!((steam_ui::main_menu::compute_main_menu_width(narrow, 1.0) - 220.0 * 0.92).abs() < 0.01);
    }
}

// Replay the real offline event order and pad menu without a client, a
// controller reader, a display, a game process or the layer test socket.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn offline_pad_reaches_settings_and_game_details() {
    use client::{Event, Link, State, state::Phase};

    for size in [vec2(1280.0, 720.0), vec2(1920.0, 1080.0)] {
        let mut state = State::default();
        state.apply(&Event::Link(Link::Offline));
        assert!(state.phase != Phase::LoggedIn);
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert!(state.phase == Phase::LoggedIn && !state.online());

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // Bind the menu's named weights to embedded egui fonts. No font discovery.
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(18.0), w::font_semibold(21.0), w::font_bold(23.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        let mut bp = BigPicture::default();
        assert!(bp.handle_pad_press(&ctx, Press::Guide, true, false));
        assert!(bp.active && !bp.in_game() && bp.queued.is_empty());
        assert_eq!(bp.page(), Page::Tab(Tab::Home));

        let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
        let s = super::scale(screen, 1.0, None, 1.0, true);
        let panel = Rect::from_min_size(screen.min, vec2(560.0 * s, size.y));
        let clip = Rect::from_min_max(pos2(0.0, 106.0 * s), menu_footer(panel, s, View::Main).right_top());
        let theme = Theme::default();
        let mut draw = |bp: &mut BigPicture, menu: &mut Menu, state: &State, key: Option<Press>| {
            if let Some(key) = key {
                assert!(!bp.handle_pad_press(&ctx, key, true, state.playing.is_some()));
                let presses = bp.drain_presses(Vec::new(), 1.0);
                assert_eq!(presses, [(key, false)]);
                assert!(menu.input(&presses, 1.0) == Outcome::None);
            }
            let active = !menu.take_frame_cancellation() && menu.closing.is_none();
            let mut nav = Some(menu.take_navigation(active));
            let mut action = None;
            let power = bp.power.snapshot();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let clip = Rect::from_min_max(clip.min, menu_footer(panel, s, menu.view).right_top());
                let (dir, press) = nav.take().unwrap_or_default();
                menu.focus.begin_drawer(ui, dir, press, |_| false, menu.view == View::Main);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut menu.focus, clip,
                    span: panel.x_range().shrink(28.0 * s), y: clip.top() + 16.0 * s,
                    s, active, place: Place::Page, open_style: false,
                };
                let picked = match menu.view {
                    View::Main => main_rows(&mut rows, state, (1, 1)),
                    View::Power => power_rows(&mut rows, false, false, &power, false),
                    _ => panic!("unexpected confirmation"),
                };
                if let Some(picked) = picked {
                    assert!(action.replace(picked).is_none());
                }
                let home = if menu.view == View::Power { menu_id("back") } else { menu.view.default_item() };
                menu.focus.end(&[home], home);
            });
            textures.finish(&mut out);
            action
        };

        let origin = Id::unique("fixture-home-tile");
        bp.focus.current = Some(origin);
        let settings = ["library", "store", "downloads", "friends", "profile", "quick-access", "settings"];
        for (dir, path, target) in [
            (Dir::Down, settings.as_slice(), Page::Settings),
            (Dir::Up, &["stop", "game"][..], Page::Game(42)),
        ] {
            if target == Page::Game(42) {
                state.apply(&Event::GameStarted { app_id: 42 });
            }
            bp.open_menu(0.0);
            let mut menu = bp.menu.take().unwrap();
            assert!(draw(&mut bp, &mut menu, &state, None).is_none());
            assert!(menu.on_home());
            for key in path {
                assert!(draw(&mut bp, &mut menu, &state, Some(Press::Move(dir))).is_none());
                assert_eq!(menu.focus.current, Some(menu_id(key)));
            }
            if target == Page::Settings {
                // Continue from the real Settings row with the same menu and focus.
                // Inspect actions only. Never run the launcher's action dispatcher.
                assert!(draw(&mut bp, &mut menu, &state, Some(Press::Move(Dir::Down))).is_none());
                assert_eq!(menu.focus.current, Some(menu_id("power")));
                let Some(MenuAction::View(View::Power)) = draw(&mut bp, &mut menu, &state, Some(Press::A)) else {
                    panic!("expected the power submenu");
                };
                menu.set_view(View::Power);
                assert!(draw(&mut bp, &mut menu, &state, None).is_none());
                assert_eq!(menu.focus.current, Some(menu_id("back")));
                assert!(!bp.handle_pad_press(&ctx, Press::B, true, false));
                let first = bp.drain_presses(Vec::new(), 1.1);
                assert_eq!(first, [(Press::B, false)]);
                assert!(menu.input(&first, 1.1) == Outcome::None);
                assert!(!menu.dismiss_outside(1.1));
                assert!(menu.on_home() && menu.cancelled);
                assert!(draw(&mut bp, &mut menu, &state, None).is_none());
                assert!(menu.on_home() && !menu.cancelled);
                assert_eq!(bp.page(), Page::Tab(Tab::Home));
                assert_eq!(bp.focus.current, Some(origin));
                assert!(bp.active && menu.closing.is_none());
                for key in settings {
                    assert!(draw(&mut bp, &mut menu, &state, Some(Press::Move(Dir::Down))).is_none());
                    assert_eq!(menu.focus.current, Some(menu_id(key)));
                }
            }
            let (rect, place) = menu.focus.focused().unwrap();
            assert_eq!(place, Place::Page);
            assert!(clip.contains_rect(rect));
            let Some(MenuAction::Page(page)) = draw(&mut bp, &mut menu, &state, Some(Press::A)) else {
                panic!("confirm must open the focused page");
            };
            assert_eq!(page, target);
            bp.open(page, 2.0);
            assert_eq!(bp.page(), target);
            assert!(!bp.handle_pad_press(&ctx, Press::B, true, state.playing.is_some()));
            let back = bp.drain_presses(Vec::new(), 3.0);
            assert_eq!(back, [(Press::B, false)]);
            bp.back(3.0);
            assert!(bp.active && !bp.in_game() && !state.online());
            assert_eq!(bp.page(), Page::Tab(Tab::Home));
            assert_eq!(bp.focus.current, Some(origin));
        }
    }
}

#[cfg(test)]
#[test]
fn main_menu_footer_keeps_exit_visible_and_selectable() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let panel = Rect::from_min_size(egui::Pos2::ZERO, vec2(560.0, 800.0));
    let mut focus = Focus::default();
    focus.current = Some(menu_id("user-header"));
    for (dir, press) in [(None, false), (Some(Dir::Up), true)] {
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(panel), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, dir, press, |_| false, true);
            focus.item(ui, menu_id("user-header"), Rect::from_min_size(panel.min, vec2(550.0, 88.0)), panel, Place::Bar);
            let power = Rect::from_min_size(pos2(0.0, 1100.0), vec2(550.0, 50.0));
            focus.item(ui, menu_id("power"), power, panel, Place::Page);
            let footer = menu_footer(panel, 1.25, View::Main);
            assert!(panel.contains_rect(footer) && footer.height() > 50.0);
            let mut rows = DrawerRows {
                ui, theme: &Theme::default(), focus: &mut focus, clip: footer,
                span: footer.x_range().shrink(28.0), y: footer.top() + 12.0 * 1.25,
                s: 1.25, active: true, place: Place::Bar, open_style: false,
            };
            assert_eq!(footer_exit(&mut rows, false), press);
            if press {
                assert_eq!(focus.current, Some(menu_id("leave")));
                let (rect, place) = focus.focused().unwrap();
                assert_eq!(place, Place::Bar);
                assert!(footer.contains_rect(rect));
            }
        });
        textures.finish(&mut output);
    }
}

#[cfg(test)]
mod power_tests {
    use super::*;
    use std::time::Duration;

    const STATE: Review = Review {
        account: 7,
        playing: Some(42),
        playing_revision: 0,
        download_consent: None,
        download_continuity: None,
        power: None,
    };

    fn seed_stop_route(menu: &mut Menu, state: &client::State) {
        let route = GameStopReview::capture_with_info(state, 42).expect("current source route");
        menu.stop_review = Some(StopReview {
            scope: StopScope { owner: state.steam_id, login: 1, instance: 1, app: 42,
                playing_revision: state.playing_revision, visit: 1, page: 1 },
            route, from_detail: false, force_quit: None,
            opened: 0.0, opened_frame: 0, presented: Some(1),
        });
    }

    #[test]
    fn m29d_stop_review_clock_parks_while_covered_or_held_then_paints_once() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "exit-fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 1;
        let mut menu = Menu::new(0.0);
        menu.set_view(View::ConfirmStop(42));
        seed_stop_route(&mut menu, &state);
        let review = menu.stop_review.as_mut().unwrap();
        review.presented = None;
        let source = Some(review.scope);

        // Two seconds of synthetic 120 Hz host wakes must not be turned
        // into owner-scheduled repaint requests or a complete review.
        for frame in 1..=240 {
            let at = f64::from(frame as u32) / 120.0;
            review.observe(source, frame, at, false, true);
            assert_eq!(review.next_presentation_wake(source, frame, at,
                false, true, true, false), None);
            review.observe(source, frame, at, at >= 0.5, false);
            assert_eq!(review.next_presentation_wake(source, frame, at,
                true, true, false, false), None);
        }
        assert!(review.presented.is_none());
        assert_eq!(review.next_presentation_wake(None, 241, 2.01,
            true, true, true, true), None);
        assert_eq!(review.next_presentation_wake(source, 241, 2.01,
            true, true, false, true), Some(Duration::ZERO));
        review.observe(source, 242, 2.02, true, true);
        assert!(!review.fresh(source, 242));
        assert_eq!(review.next_presentation_wake(source, 242, 2.02,
            true, true, true, false), Some(Duration::ZERO));
        assert!(review.fresh(source, 243));
        assert_eq!(review.next_presentation_wake(source, 243, 2.03,
            true, true, true, false), None);

        // A visible unopened review can arm one exact dwell timer without
        // granting a presentation until the deadline really passes.
        review.presented = None;
        review.opened = 4.0;
        review.opened_frame = 300;
        assert_eq!(review.next_presentation_wake(source, 300, 4.0,
            true, false, true, true), Some(Duration::ZERO));
        assert_eq!(review.next_presentation_wake(source, 301, 4.25,
            true, true, true, false), Some(Duration::from_millis(250)));
        review.observe(source, 302, 4.5, true, true);
        assert!(!review.fresh(source, 302));
        assert_eq!(review.next_presentation_wake(source, 302, 4.5,
            true, true, true, false), Some(Duration::ZERO));
        assert_eq!(review.next_presentation_wake(source, 303, 4.51,
            true, true, true, false), None);
    }

    #[test]
    fn w52_read_only_stop_back_returns_the_exact_source_not_a_new_stop_intent() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "exit-fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 1;
        for source in [View::Main, View::RunningGame(42)] {
            let mut menu = Menu::new(0.0);
            menu.set_view(source);
            menu.focus.current = Some(menu_id("stop"));
            menu.set_view(View::ConfirmStop(42));
            seed_stop_route(&mut menu, &state);
            menu.stop_review.as_mut().unwrap().route =
                GameStopReview::Informational { submitted: true, receipt: None };
            assert!(menu.leave_to_parent());
            assert_eq!(menu.view, source);
            assert_eq!(menu.focus.current, Some(menu_id("stop")));
            assert!(menu.stop_review.is_none());
            assert!(menu.confirmed_stop(42, &state, 120.0, true).is_none());
        }
        // Detail never invents a running pane; drawer teardown retains the
        // actual captured source focus for the existing parent restore path.
        let mut menu = Menu::new(0.0);
        let origin = menu_id("synthetic-detail-origin");
        menu.capture_parent_focus(Some(origin));
        menu.set_view(View::ConfirmStop(42));
        seed_stop_route(&mut menu, &state);
        let review = menu.stop_review.as_mut().unwrap();
        review.from_detail = true;
        review.route = GameStopReview::Informational { submitted: true, receipt: None };
        assert!(menu.leave_to_parent());
        assert!(menu.closing.is_some());
        assert_eq!(menu.parent_focus, Some(origin));
        assert!(menu.stop_review.is_none());
        assert!(menu.confirmed_stop(42, &state, 120.0, true).is_none());
    }

    // A native account without an actor-minted ticket draws only Back.
    // Exercise the real widgets and disclosure gate before delivering pad
    // edges; never mint a ticket or turn a missing Stop widget into authority.
    fn focus_drawn_stop_action(menu: &mut Menu, state: &client::State, ctx: &egui::Context, textures: &mut FrameTextures) {
        let stop = menu.view.confirm_id().expect("Stop view");
        let back = menu_id("stop-information-back");
        let information = GameStopReview::native_ticket_required(state, 42);
        assert!(state.stop_review_ticket(42).is_none());
        assert_eq!(menu.stop_information(), information);
        if information {
            assert_eq!(state.game_exit_status(42), client::GameExitStatus::Unavailable);
            menu.focus.current = Some(stop);
            assert!(!menu.capture_pad(Press::A), "an absent Stop cannot own a down");
            assert!(!menu.release_pad(Some(Duration::from_millis(40))));
            assert!(menu.confirmed_stop(42, state, 0.6, true).is_none());
        }

        let action = if information { back } else { stop };
        assert_eq!(menu.confirm_control_id(), Some(action));
        let spec = steam_ui::modals::SpConfirmModalSpec {
            title: "Exit game".into(), body_lines: vec!["Fixture game".into()],
            warning_callout: None, cancel_id: if information { back } else { menu_id("cancel") },
            cancel_label: if information { "Back" } else { "Cancel" }.into(),
            confirm_id: stop, confirm_icon: None, confirm_label: "Stop".into(),
            destructive: !information,
        };
        let opened = menu.stop_review.unwrap().opened;
        menu.stop_review.as_mut().unwrap().presented = None;
        paint::set_reduced_motion_ctx(ctx, true);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 650.0));
        let mut witnessed = false;
        for offset in [0.0, 0.55, 0.6, 0.65] {
            let now = opened + offset;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
            }, |ui| {
                let review = menu.stop_review.unwrap();
                let frame = ui.ctx().cumulative_frame_nr();
                let fresh = review.fresh(Some(review.scope), frame);
                menu.focus.begin(ui, None, false);
                let (outcome, visible) = if information {
                    steam_ui::modals::draw_stop_information_modal(ui, &mut menu.focus,
                        &mut menu.scroll, screen, 1.0, 1.0, 0.0, true, &spec, review.paint_scope(), fresh)
                } else {
                    steam_ui::modals::draw_stop_confirm_modal(ui, &mut menu.focus,
                        &mut menu.scroll, screen, 1.0, 1.0, 0.0, true, &spec, Some(review.paint_scope()))
                };
                assert!(!outcome.cancel_activated && !outcome.confirm_activated);
                if information { assert!(ui.ctx().read_response(stop).is_none()); }
                if fresh && visible {
                    let response = ui.ctx().read_response(action).expect("current rendered action");
                    assert!(response.rect.is_positive() && screen.contains_rect(response.interact_rect));
                    witnessed = true;
                }
                menu.stop_review.as_mut().unwrap().observe(Some(review.scope), frame, now, visible, true);
            });
            textures.finish(&mut output);
        }
        assert!(witnessed, "require a later neutral draw with the current action");
        menu.focus.current = Some(action);
    }

    #[test]
    fn w52_guide_information_back_requires_current_pad_and_b_wins_mixed_input() {
        // Keep both the ticketless native Back and the explicit demo Stop path.
        for account in ["exit-fixture", "demo"] { check_information_back_and_mixed_input(account); }
    }

    fn check_information_back_and_mixed_input(account: &str) {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = account.into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 1;
        let mut m = Menu::new(0.0);
        m.set_view(View::RunningGame(42));
        m.set_view(View::ConfirmStop(42));
        seed_stop_route(&mut m, &state);
        m.reviewed = Some(review_snapshot(m.view, &state, &PowerStatus::default()).0);
        let original = m.view.confirm_id();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        focus_drawn_stop_action(&mut m, &state, &ctx, &mut textures);
        let r = m.stop_review.as_mut().unwrap();
        r.observe(Some(r.scope), 2, 0.6, true, true);
        assert!(m.capture_pad(Press::A));

        let r = m.stop_review.as_mut().unwrap();
        r.route = GameStopReview::Informational { submitted: true, receipt: None };
        r.presented = None;
        let back = m.confirm_control_id();
        assert_eq!(back, Some(menu_id("stop-information-back")));
        assert_ne!(back, original);
        m.focus.current = back;
        assert!(!m.release_pad(Some(Duration::from_millis(40))));
        assert!(m.capture_pad(Press::A));
        assert!(!m.release_pad(Some(Duration::from_millis(40))));
        let r = m.stop_review.as_mut().unwrap();
        r.observe(Some(r.scope), 3, 0.7, true, true);
        assert!(r.fresh(Some(r.scope), 4));

        assert!(m.capture_pad(Press::A));
        assert!(m.release_pad(Some(Duration::from_millis(40))));
        m.input(&[(Press::A, false)], 0.8);
        assert_eq!(m.take_navigation(true), (None, true));
        assert!(m.confirmed_stop(42, &state, 0.8, true).is_none());
        assert!(m.capture_pad(Press::A));
        assert!(m.release_pad(Some(Duration::from_millis(40))));
        m.input(&[(Press::A, false), (Press::B, false)], 0.9);
        assert_eq!(m.view, View::RunningGame(42));
        assert_eq!(m.focus.current, Some(menu_id("stop")));
        assert!(m.stop_review.is_none() && m.running_back_wait_for_draw);
        m.input(&[(Press::A, false)], 0.91);
        assert_eq!(m.take_navigation(true), (None, false));
    }

    #[test]
    fn w52_exit_readback_replacement_never_restores_old_detail_opener() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "exit-fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 1;
        for same_scope in [false, true] {
            let mut menu = Menu::new(0.0);
            let opener = menu_id("synthetic-replaced-detail-stop");
            menu.capture_parent_focus(Some(opener));
            menu.set_view(View::ConfirmStop(42));
            seed_stop_route(&mut menu, &state);
            let review = menu.stop_review.as_mut().unwrap();
            review.from_detail = true;
            review.route = GameStopReview::Informational { submitted: true, receipt: None };
            // Scope loss means natural exit OR replacement, even same AppId.
            // Explicitly leaving the still-current review retains its origin.
            menu.retire_stale_stop_review(same_scope, false);
            assert!(menu.closing.is_some());
            assert!(menu.stop_review.is_none());
            assert_eq!(menu.parent_focus, same_scope.then_some(opener));
            assert!(menu.confirmed_stop(42, &state, 120.0, true).is_none());
        }
    }

    #[test]
    fn w52_exit_back_before_paint_retains_only_exact_return_owner() {
        let scope = StopScope { owner: 7, login: 9, instance: 2, app: 42,
            playing_revision: 3, visit: 4, page: 5 };
        let opener = menu_id("synthetic-detail-exit-opener");
        let unrelated = menu_id("new-owner-focus");
        for (live, survives) in [
            (None, false),
            (Some(StopScope { app: 43, ..scope }), false),
            (Some(StopScope { playing_revision: 4, ..scope }), false),
            (Some(StopScope { instance: 6, ..scope }), false),
            (Some(scope), true),
        ] {
            let mut m = Menu::new(0.0);
            m.capture_parent_focus(Some(opener));
            m.stop_parent_scope = Some(scope);
            m.set_view(View::ConfirmStop(42));
            m.stop_review = Some(StopReview { scope, route: GameStopReview::Legacy,
                from_detail: true, force_quit: None, opened: 0.0, opened_frame: 0, presented: None });
            m.input(&[(Press::A, false), (Press::B, false)], 0.1);
            assert!(m.stop_review.is_none() && m.closing.is_some());
            assert!(m.parent_scope.is_none(), "Back preceded the first paint");
            let mut current = Some(opener);
            m.observe_stop_parent_scope(live, &mut current);
            assert_eq!(current, survives.then_some(opener));
            let mut current = Some(unrelated);
            m.restore_parent_focus(&mut current);
            assert_eq!(current, Some(if survives { opener } else { unrelated }));
        }

        // A Guide reverse-close borrows the old bookmark but cannot transfer
        // it to a replacement launch, and an old confirm edge is fenced.
        let mut m = Menu::new(0.0);
        m.capture_parent_focus(Some(opener));
        m.stop_parent_scope = Some(scope);
        m.closing = Some(0.1);
        let mut reopened = Menu::open_from(Some(m), 0.11, true);
        let mut current = Some(opener);
        reopened.observe_stop_parent_scope(None, &mut current);
        reopened.restore_parent_focus(&mut current);
        assert_eq!(current, None);
        assert!(reopened.running_back_wait_for_draw && reopened.wait_pointer_up);
    }

    #[test]
    fn w52_exit_wait_reopen_rejects_old_launcher_and_native_confirm_edges() {
        // Keep both the ticketless native Back and the explicit demo Stop path.
        for account in ["exit-fixture", "demo"] { check_reopened_stop_edges(account); }
    }

    fn check_reopened_stop_edges(account: &str) {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = account.into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 1;
        let review_state = review_snapshot(View::ConfirmStop(42), &state, &PowerStatus::default()).0;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let open = |menu: &mut Menu, now: f64| {
            menu.set_view(View::ConfirmStop(42));
            assert_eq!(menu.focus.current, Some(menu_id("cancel")));
            seed_stop_route(menu, &state);
            menu.reviewed = Some(review_state.clone());
            let r = menu.stop_review.as_mut().unwrap();
            r.opened = now;
            r.opened_frame = ctx.cumulative_frame_nr();
            r.presented = None;
        };
        let mut m = Menu::new(0.0);
        open(&mut m, 0.0);
        focus_drawn_stop_action(&mut m, &state, &ctx, &mut textures);
        let original = m.stop_review.unwrap();
        let paint = original.paint_scope();
        assert_ne!(paint, StopReview {
            scope: StopScope { instance: 2, ..original.scope }, ..original
        }.paint_scope());
        assert_ne!(paint, StopReview { opened_frame: 2, ..original }.paint_scope());

        // Real launcher capture/release must retain the exact visible review,
        // not merely the same app's affirmative widget ID.
        assert!(m.capture_pad(Press::A));
        let r = m.stop_review.as_mut().unwrap();
        r.observe(Some(r.scope), 2, 0.55, false, true);
        r.observe(Some(r.scope), 3, 0.60, true, true);
        assert!(!m.release_pad(Some(Duration::from_millis(50))));
        m.input(&[(Press::A, false)], 0.7);
        assert!(!m.press, "raw or stale A must not arm a stop");
        assert!(m.capture_pad(Press::A));
        assert!(m.release_pad(Some(Duration::from_millis(50))));
        m.input(&[(Press::A, false)], 0.8);
        assert_eq!(m.take_navigation(true), (None, true));
        m.input(&[(Press::A, false)], 0.81);
        assert!(!m.press, "one release is consumed once");

        // Native producer release uses the same gate, and no actual command
        // is issued from this fixture.
        let start = std::time::Instant::now();
        assert!(!m.native_pad_edge(true, Some(start), start, 1, 7, 42, 1));
        assert!(m.native_pad_edge(false, Some(start), start + Duration::from_millis(40), 1, 7, 42, 1));
        m.input(&[(Press::A, false)], 0.9);
        assert_eq!(m.take_navigation(true), (None, true));

        // A read-only submitted wait cannot be upgraded by time or input.
        m.stop_review.as_mut().unwrap().route = GameStopReview::Informational {
            submitted: true, receipt: None,
        };
        assert!(m.confirmed_stop(42, &state, 120.0, true).is_none());
        m.focus.current = m.view.confirm_id(); // a delayed focus for the old Stop row
        assert!(!m.capture_pad(Press::A), "old Stop is not the Back target");
        assert!(m.leave_to_parent());
        assert_eq!(m.view, View::Main);
        assert_eq!(m.focus.current, Some(menu_id("stop")));
        assert!(m.running_back_wait_for_draw && m.wait_pointer_up);
        assert!(m.stop_review.is_none());
        m.input(&[(Press::A, false)], 120.1);
        assert!(!m.press);
        assert!(!m.release_pad(Some(Duration::from_millis(50))));
        m.take_frame_cancellation();
        assert!(!m.pointer_quarantined(false, false));
        open(&mut m, 120.2);
        let reopened = m.stop_review.unwrap();
        assert!(reopened.opened_frame > original.opened_frame);
        assert_ne!(reopened.paint_scope(), paint);
        assert!(reopened.presented.is_none());
        // Even the correct focus ID is not a receipt from this new visit.
        m.focus.current = m.confirm_control_id();
        m.input(&[(Press::A, false)], 120.2);
        assert!(!m.press);
        focus_drawn_stop_action(&mut m, &state, &ctx, &mut textures);
        let r = m.stop_review.as_mut().unwrap();
        assert!(r.fresh(Some(r.scope), ctx.cumulative_frame_nr()));
        assert!(m.capture_pad(Press::A));
        assert!(m.release_pad(Some(Duration::from_millis(50))));
        m.input(&[(Press::A, false)], 120.9);
        assert!(m.press);

        // Natural exit and same-AppId relaunch cannot use the old review.
        let mut exited = state.clone();
        exited.playing = None;
        assert!(m.confirmed_stop(42, &exited, 121.0, true).is_none());
        let mut replacement = state.clone();
        replacement.playing_revision += 1;
        assert!(m.confirmed_stop(42, &replacement, 121.0, true).is_none());
        m.retire_stale_stop_review(true, true);
        assert_eq!(m.view, View::ConfirmStop(42));
        m.retire_stale_stop_review(false, true);
        assert_eq!(m.view, View::Main);
        assert_eq!(m.focus.current, Some(View::Main.default_item()));
        assert!(m.stop_review.is_none() && !m.press && m.wait_pointer_up && m.running_back_wait_for_draw);
    }

    #[test]
    fn confirmed_stop_dispatch_retires_drawer_once_without_waiting_for_game_exit() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "exit-fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 1;
        state.launch_modes.insert(42, client::LaunchMode::HeadlessHost { steam_drm: false });
        let power = PowerStatus::default();
        let (review, _) = review_snapshot(View::ConfirmStop(42), &state, &power);
        let mut menu = Menu::new(0.0);
        menu.set_view(View::ConfirmStop(42));
        seed_stop_route(&mut menu, &state);
        assert!(!menu.review(&review, true));
        assert!(menu.confirmed_stop(42, &state, 2.0, false).is_none());
        assert!(menu.review(&review, true));
        assert!(menu.permits_dispatch(View::ConfirmStop(42), &state, &power, true));
        let command = menu.confirmed_stop(42, &state, 2.0, true);
        if GameStopReview::native_ticket_required(&state, 42) {
            // A desktop fixture cannot manufacture the actor's opaque ticket.
            // Native must stay read-only even after a seemingly ready review.
            assert_eq!(state.game_exit_status(42), client::GameExitStatus::Unavailable);
            assert!(command.is_none());
            assert_eq!(menu.stop_review.unwrap().route.information(), Some(false));
            assert!(menu.closing.is_none());
            assert!(menu.reviewed.is_some());
        } else {
            assert!(matches!(command, Some(Command::StopGame { app_id: 42 })));
            assert_eq!(menu.closing, Some(2.0));
            assert!(menu.reviewed.is_none());
        }
        assert_eq!(state.playing, Some(42), "dispatch or unavailable review is not game exit");
        assert!(menu.confirmed_stop(42, &state, 2.1, true).is_none());
    }

    #[test]
    fn w32_menu_stop_requires_an_original_route_even_when_the_row_is_ready() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.playing = Some(42);
        let mut menu = Menu::new(0.0);
        menu.set_view(View::ConfirmStop(42));
        menu.reviewed = Some(review_snapshot(menu.view, &state, &PowerStatus::default()).0);
        assert!(menu.confirmed_stop(42, &state, 2.0, true).is_none());
        assert!(menu.closing.is_none());
    }

    #[test]
    fn confirmed_stop_never_dispatches_a_different_account_app_or_same_id_relaunch() {
        for change in 0..3 {
            let mut state = client::State::default();
            state.steam_id = 7;
            state.account = "exit-fixture".into();
            state.phase = client::state::Phase::LoggedIn;
            state.launch_epoch = 9;
            state.playing = Some(42);
            state.playing_revision = 1;
            let power = PowerStatus::default();
            let (review, _) = review_snapshot(View::ConfirmStop(42), &state, &power);
            let mut menu = Menu::new(0.0);
            menu.set_view(View::ConfirmStop(42));
            seed_stop_route(&mut menu, &state);
            assert!(!menu.review(&review, true));
            assert!(menu.review(&review, true));
            match change {
                0 => state.steam_id = 8,
                1 => state.playing = Some(7),
                _ => state.playing_revision = state.playing_revision.wrapping_add(1),
            }
            assert!(menu.confirmed_stop(42, &state, 2.0, true).is_none());
            assert!(menu.closing.is_none());
            assert!(!menu.permits_dispatch(View::ConfirmStop(42), &state, &power, true));
        }
    }

    fn fixture_consent(id: Option<AppId>) -> Option<DownloadConsent> {
        let mut state = client::State::default();
        state.download_queue.extend(id);
        Some(DownloadConsent::capture(&state))
    }

    fn review_for(view: View) -> Review {
        let power = match view {
            View::ConfirmSystem(action) => {
                Some(PowerReview { action, availability: Some(Availability::Ready) })
            }
            _ => None,
        };
        Review { power, ..STATE }
    }

    fn shown(view: View) -> Menu {
        let state = review_for(view);
        let mut m = Menu::new(0.0);
        m.set_view(view);
        assert_eq!(m.focus.current, Some(menu_id("cancel")));
        assert!(!m.review(&state, false));
        assert!(m.review(&state, false));
        m.focus.current = view.confirm_id();
        m
    }

    #[test]
    fn navigation_and_activation_cannot_share_a_draw() {
        for reverse in [false, true] {
            for split in [false, true] {
                let mut m = shown(View::ConfirmQuit);
                m.focus.current = Some(menu_id("cancel"));
                let mut keys = [(Press::Move(Dir::Down), false), (Press::A, false)];
                if reverse {
                    keys.reverse();
                }
                for chunk in keys.chunks(if split { 1 } else { 2 }) {
                    m.input(chunk, 1.0);
                }
                assert_eq!(m.take_navigation(true), (Some(Dir::Down), false));
                assert_eq!(m.take_navigation(true), (None, false));
            }
        }
    }

    #[test]
    fn cancel_and_stale_target_reject_late_release() {
        for view in [
            View::ConfirmLeave { from_power: true },
            View::ConfirmLeave { from_power: false },
            View::ConfirmQuit,
            View::ConfirmSignOut,
            View::ConfirmStop(42),
        ] {
            for key in [Press::B, Press::Guide, Press::Start] {
                let mut m = shown(view);
                assert!(m.capture_pad(Press::A));
                m.input(&[(key, false)], 1.0);
                m.input(&[(Press::A, false)], 1.0);
                assert!(m.cancelled);
                assert_eq!(m.view, view.parent().unwrap());
                assert!(!m.release_pad(Some(Duration::from_millis(50))));
                assert_eq!(m.take_navigation(false), (None, false));
            }
            for next in [Review { account: 9, ..STATE }, Review { playing: Some(55), ..STATE }] {
                let mut m = shown(view);
                m.capture_pad(Press::A);
                assert!(!m.review(&next, false));
                assert!(m.cancelled);
                assert!(!m.release_pad(Some(Duration::from_millis(10))));
            }
        }
    }

    #[test]
    fn release_is_single_short_and_bound_to_the_original_focus() {
        for (delay, allowed) in
            [(None, false), (Some(10), true), (Some(650), true), (Some(651), false), (Some(2000), false)]
        {
            let mut m = shown(View::ConfirmSignOut);
            assert!(m.capture_pad(Press::A));
            assert_eq!(m.release_pad(delay.map(Duration::from_millis)), allowed);
            assert!(!m.release_pad(Some(Duration::from_millis(1))));
        }
        let mut m = shown(View::ConfirmSignOut);
        m.capture_pad(Press::A);
        m.focus.current = Some(menu_id("cancel"));
        assert!(!m.release_pad(Some(Duration::from_millis(30))));
        let mut m = shown(View::ConfirmQuit);
        m.capture_pad(Press::A);
        m.blur();
        assert_eq!(m.view, View::Power);
        assert_eq!(m.focus.current, Some(menu_id("power-cancel")));
        assert!(!m.release_pad(Some(Duration::from_millis(30))));
    }

    #[test]
    fn keyboard_repeat_never_renews_the_short_press() {
        let mut m = shown(View::ConfirmQuit);
        use egui::Key::{Enter, Space};
        let event = |key, pressed, repeat| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        for (release, repeat, elapsed, accepted) in [
            (Enter, true, 0.2, false),
            (Space, false, 0.1, false),
            (Enter, false, 1.0, false),
            (Enter, false, 0.1, true),
        ] {
            m.input(&[(Press::A, true)], 1.0);
            m.keyboard(1.0, &[event(Enter, true, false)]);
            assert!(!m.take_navigation(true).1);
            if repeat {
                m.keyboard(1.1, &[event(Enter, true, true)]);
            }
            m.keyboard(1.0 + elapsed, &[event(release, false, false)]);
            assert_eq!(m.take_navigation(true).1, accepted);
            m.keyboard(2.1, &[event(release, false, false)]);
            assert!(!m.take_navigation(true).1);
        }
    }

    #[test]
    fn back_and_outside_click_only_cancel_one_layer() {
        for view in [View::ConfirmQuit, View::ConfirmSignOut, View::ConfirmStop(42),
                     View::ConfirmLeave { from_power: false }, View::ConfirmLeave { from_power: true }] {
            let mut m = shown(view);
            assert!(m.capture_pad(Press::A));
            m.input(&[(Press::B, false)], 1.0);
            assert!(!m.dismiss_outside(1.0));
            assert_eq!(m.view, view.parent().unwrap());
            assert_eq!(m.focus.current, Some(m.view.default_item()));
            assert!(m.closing.is_none());
            assert!(!m.release_pad(Some(Duration::from_millis(50))));
            assert!(m.take_frame_cancellation());
            assert!(m.dismiss_outside(2.0));
            assert_eq!(m.closing, Some(2.0));
        }
    }

    #[test]
    fn back_wins_over_guide_in_either_order() {
        let mut presses = [(Press::Guide, false), (Press::B, true)];
        for _ in 0..2 {
            let mut m = Menu::new(0.0);
            assert!(m.input(&presses, 1.0) == Outcome::None);
            assert_eq!(m.closing, Some(1.0));
            presses.reverse();
        }
    }

    #[test]
    fn steam_launcher_menu_draws_and_returns_to_parent_only_on_b_or_guide() {
        use steam_ui::main_menu::{MainMenuModel, MainMenuRoute};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(18.0), w::font_semibold(21.0), w::font_bold(23.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let drawer_screen = Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom() - 40.0));
        let origin = Id::unique("fixture-home-tile");
        let model = MainMenuModel {
            active_route: MainMenuRoute::Home,
            running_game: None,
            settings_update_pending: false,
        };
        let mut paint = |menu: &mut Menu, now| {
            let Some((extent, _)) = drawer_position(
                now, menu.opened, menu.closing, SpMotion::MAIN_MENU_SLIDE_SECS, false,
            ) else {
                return false;
            };
            let active = menu.closing.is_none();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert_eq!(menu.draw_steam_main(ui, drawer_screen, 1.0, extent, now, active, false, &model, None, None, None, Default::default(), false), None);
            });
            textures.finish(&mut out);
            assert!(!out.shapes.is_empty());
            true
        };
        for input in [(Press::Guide, false), (Press::B, false), (Press::Guide, true), (Press::B, true)] {
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.capture_parent_focus(Some(origin));
            assert!(paint(&mut menu, 1.0));
            assert_eq!(menu.back_label(), t!("Close"));

            for chord in [
                [(Press::Guide, false), (Press::ToggleOsk, false)],
                [(Press::ToggleOsk, false), (Press::Guide, false)],
            ] {
                menu.input_steam_launcher(&chord, 1.05);
                assert_eq!(menu.view, View::Main);
                assert!(menu.closing.is_none());
            }
            for chord_or_x in [Press::ToggleOsk, Press::X] {
                menu.input_steam_launcher(&[(chord_or_x, false)], 1.1);
                assert!(menu.closing.is_none());
                assert_eq!(menu.view, View::Main);
                assert!(paint(&mut menu, 1.2));
            }

            menu.input_steam_launcher(&[input], 2.0);
            assert_eq!(menu.view, View::Main, "must not open exit confirmation");
            assert_eq!(menu.closing, Some(2.0));
            menu.input_steam_launcher(&[(Press::A, false), input], 2.03);
            assert!(!menu.press && menu.dir.is_none());
            assert_eq!(menu.take_navigation(false), (None, false));
            assert!(paint(&mut menu, 2.06));
            assert!(!paint(&mut menu, 2.5));
            let mut focus = None;
            menu.restore_parent_focus(&mut focus);
            assert_eq!(focus, Some(origin));
        }
    }

    #[test]
    fn legacy_guide_release_still_opens_cancel_focused_question() {
        let mut menu = Menu::new(0.0);
        assert!(menu.input(&[(Press::Guide, false)], 1.0) == Outcome::LeaveBigPicture);
        menu.ask_leave();
        assert_eq!(menu.view, View::ConfirmLeave { from_power: false });
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        assert!(!menu.review(&STATE, false));
        assert!(menu.input(&[(Press::Guide, false)], 1.1) == Outcome::None);
        assert_eq!(menu.view, View::Main);
    }

    #[test]
    fn changed_download_rejects_held_or_released_quit() {
        for released in [false, true] {
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmQuit);
            let first = Review { download_consent: fixture_consent(Some(7)), ..STATE };
            assert!(!m.review(&first, false));
            assert!(m.review(&first, false));
            m.focus.current = m.view.confirm_id();
            assert!(m.capture_pad(Press::A));
            if released {
                assert!(m.release_pad(Some(Duration::from_millis(40))));
                m.input(&[(Press::A, false)], 1.0);
            }
            assert!(!m.review(&Review { download_consent: fixture_consent(Some(8)), ..STATE }, false));
            assert!(m.cancelled && m.view == View::ConfirmQuit);
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
            assert!(!m.release_pad(Some(Duration::from_millis(50))));
            assert_eq!(m.take_navigation(true), (None, false));
        }
    }

    #[test]
    fn quit_warning_tracks_active_item_then_queue_head() {
        let mut state = client::State::default();
        assert_eq!(quit_download(&state), None);
        state.download_queue = vec![9, 8];
        assert_eq!(quit_download(&state), Some(9));
        for app_id in [6, 4] {
            state.downloads.insert(app_id, DownloadStatus { app_id, phase: DownloadPhase::Downloading, ..Default::default() });
        }
        assert_eq!(quit_download(&state), Some(4));
        state.downloads.get_mut(&4).unwrap().downloaded += 1;
        assert_eq!(quit_download(&state), Some(4));
        state.downloads.get_mut(&4).unwrap().phase = DownloadPhase::Done;
        assert_eq!(quit_download(&state), Some(6));
        state.downloads.get_mut(&6).unwrap().phase = DownloadPhase::Failed;
        assert_eq!(quit_download(&state), Some(9));
    }

    #[test]
    fn newly_started_download_and_layer_reject_old_quit() {
        let mut m = shown(View::ConfirmQuit);
        assert!(!m.review(&Review { download_consent: fixture_consent(Some(9)), ..STATE }, false));
        assert!(m.cancelled);
        let mut m = shown(View::ConfirmQuit);
        assert!(!m.review(&STATE, true));
        assert!(m.cancelled);
        let mut m = shown(View::ConfirmStop(42));
        assert!(m.review(&STATE, true));
    }

    #[test]
    fn s07_10_power_first_focus_promotes_only_an_untouched_launcher_cancel() {
        use steam_ui::modals::PowerModalModel;
        let loading = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: false,
            shutdown_available: false, restart_available: false,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let ready = PowerModalModel { sleep_available: true, ..loading.clone() };
        let mut m = Menu::new(0.0);
        m.set_view(View::Power);
        m.prepare_steam_power_focus(&loading, None, false);
        assert_eq!(m.focus.current, Some(menu_id("power-cancel")));
        m.prepare_steam_power_focus(&ready, None, false);
        assert_eq!(m.focus.current, Some(power_row_id(PowerAction::Sleep)));
        m.open_action_view(View::ConfirmSystem(PowerAction::Sleep), true);
        assert_eq!(m.focus.current, Some(menu_id("cancel")));
        for (dir, press) in [(Some(Dir::Up), false), (None, true)] {
            m.set_view(View::Power);
            m.prepare_steam_power_focus(&loading, dir, press);
            m.prepare_steam_power_focus(&ready, None, false);
            assert_eq!(m.focus.current, Some(menu_id("power-cancel")));
        }
        m.set_view(View::Power);
        m.prepare_steam_power_focus(&PowerModalModel { in_game: true, ..ready }, None, false);
        assert_eq!(m.focus.current, Some(menu_id("leave")));
    }

    #[test]
    fn system_power_views_have_safe_defaults_and_parents() {
        assert_eq!(View::SystemPower.parent(), Some(View::Power));
        assert_eq!(View::SystemPower.default_item(), menu_id("back"));
        let mut ids = std::collections::HashSet::new();
        for action in POWER_ACTIONS {
            let view = View::ConfirmSystem(action);
            assert_eq!(view.parent(), Some(View::SystemPower));
            assert_eq!(view.default_item(), menu_id("cancel"));
            assert!(view.confirm_id().is_some());
            assert!(ids.insert(view.confirm_id().unwrap()), "each system action needs its own confirm id");
        }
        assert_eq!(ids.len(), POWER_ACTIONS.len());
    }

    #[test]
    fn w07_fake_power_queue_accept_or_expire_restores_each_skins_power_origin() {
        for steam in [true, false] {
            for action in [PowerAction::Sleep, PowerAction::Restart, PowerAction::ShutDown] {
                for queued in [true, false] {
                    let mut menu = Menu::new(0.0);
                    menu.nav_sounds = false;
                    menu.set_view(if steam { View::Power } else { View::SystemPower });
                    let view = View::ConfirmSystem(action);
                    menu.open_action_view(view, steam);
                    assert_eq!(menu.focus.current, Some(menu_id("cancel")));
                    assert!(!menu.review(&review_for(view), false));
                    assert!(menu.review(&review_for(view), false));
                    menu.focus.current = view.confirm_id();
                    assert!(menu.capture_pad(Press::A));

                    let sent = std::cell::Cell::new(0);
                    let probes = std::cell::Cell::new(0);
                    menu.submit_system_request(action, |kind| {
                        assert_eq!(kind, action);
                        sent.set(sent.get() + 1);
                        queued
                    }, || probes.set(probes.get() + 1));

                    assert_eq!(menu.view, View::SystemPower);
                    assert_eq!(menu.focus.current, Some(power_row_id(action)));
                    assert!(!menu.release_pad(Some(Duration::from_millis(20))));
                    // In a pending/expired status render, Back may be the only
                    // focusable row. The enclosing Power opener is not Back.
                    menu.focus.current = Some(View::SystemPower.default_item());
                    assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);
                    assert_eq!(menu.view, View::Power);
                    let expected = if steam { power_row_id(action) } else { menu_id("system") };
                    assert_eq!(menu.focus.current, Some(expected));
                    assert!(menu.cancelled && menu.closing.is_none());
                    assert_eq!(sent.get(), 1, "Back must not enqueue again");
                    assert_eq!(probes.get(), if queued { 0 } else { 1 });
                }
            }
        }
    }

    #[test]
    fn w07_status_origin_survives_blur_and_nested_confirm_cancel() {
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        let opener = PowerAction::Restart;
        let another = PowerAction::Sleep;
        menu.set_view(View::Power);
        menu.open_action_view(View::ConfirmSystem(opener), true);
        menu.submit_system_request(opener, |_| true, || panic!("unexpected refresh"));
        menu.blur();
        assert_eq!(menu.view, View::SystemPower);
        assert_eq!(menu.focus.current, Some(menu_id("back")));

        menu.open_action_view(View::ConfirmSystem(another), true);
        assert!(!menu.review(&review_for(View::ConfirmSystem(another)), false));
        assert!(menu.review(&review_for(View::ConfirmSystem(another)), false));
        assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(menu.view, View::SystemPower);
        assert_eq!(menu.focus.current, Some(power_row_id(another)));
        assert!(menu.take_frame_cancellation()); // the restored SystemPower frame
        assert!(menu.input(&[(Press::B, false)], 2.0) == Outcome::None);
        assert_eq!(menu.view, View::Power);
        assert_eq!(menu.focus.current, Some(power_row_id(opener)));
    }

    fn w07_power_back_snapshots() -> Vec<(PowerStatus, bool, bool)> {
        use super::super::system::power::Capabilities;
        let action = PowerAction::Restart;
        let ready = PowerStatus {
            supported: true,
            capabilities: Some(Capabilities { actions: [Availability::Ready; POWER_ACTIONS.len()] }),
            outcome: Some(PowerOutcome::Accepted(action)),
            ..Default::default()
        };
        let mut blocked = ready.clone();
        blocked.capabilities.as_mut().unwrap().actions[action.index()] = Availability::Blocked(Blocked::Inhibited);
        blocked.outcome = Some(PowerOutcome::Failed(action, Failure::Blocked(Blocked::Inhibited)));
        vec![
            (ready.clone(), false, true),
            (PowerStatus { in_flight: Some(action), outcome: None, ..ready.clone() }, false, false),
            (PowerStatus { loading: true, outcome: None, ..ready.clone() }, false, false),
            (PowerStatus { indeterminate: Some(action), outcome: Some(PowerOutcome::Unknown(action)), ..ready.clone() }, false, false),
            (blocked, false, false),
            (PowerStatus::default(), false, false),
            (ready, true, false),
        ]
    }

    #[test]
    fn w52_flat_power_discloses_only_current_blocked_causes() {
        use super::super::system::power::Capabilities;
        let mut ready = PowerStatus {
            supported: true,
            capabilities: Some(Capabilities {
                actions: [Availability::Ready; POWER_ACTIONS.len()],
            }),
            ..Default::default()
        };
        let original = steam_power_model(false, &ready, false, true, None);
        assert!(original.status_notes.is_empty());
        assert!(original.sleep_available && original.restart_available && original.shutdown_available);

        // Only Sleep is inhibited. Other host commands keep their real eligibility.
        ready.capabilities.as_mut().unwrap().actions[PowerAction::Sleep.index()] =
            Availability::Blocked(Blocked::Inhibited);
        let blocked = steam_power_model(false, &ready, false, true, None);
        assert!(!blocked.sleep_available && blocked.restart_available && blocked.shutdown_available);
        assert!(blocked.status_notes.iter().any(|note| note.contains(blocked_reason(Blocked::Inhibited))));
        assert!(!steam_ui::modals::build_power_modal_rows(&blocked).iter()
            .any(|row| row.id == power_row_id(PowerAction::Sleep) && row.enabled));

        // Missing login session is one shared public reason, not three stale rows.
        ready.capabilities.as_mut().unwrap().actions =
            [Availability::Blocked(Blocked::NoSession); POWER_ACTIONS.len()];
        let missing = steam_power_model(false, &ready, false, true, None);
        assert!(!missing.sleep_available && !missing.restart_available && !missing.shutdown_available);
        assert_eq!(missing.status_notes, [blocked_reason(Blocked::NoSession).to_owned()]);
        let loading = steam_power_model(false, &PowerStatus { loading: true, ..ready.clone() }, false, true, None);
        assert!(!loading.sleep_available && !loading.restart_available && !loading.shutdown_available);
        assert!(!loading.status_notes.iter().any(|note| note.contains(blocked_reason(Blocked::NoSession))));
        let pending = steam_power_model(false, &PowerStatus {
            in_flight: Some(PowerAction::Sleep), ..ready.clone()
        }, false, true, None);
        assert!(!pending.sleep_available && !pending.status_notes.iter()
            .any(|note| note.contains(blocked_reason(Blocked::NoSession))));
        let game = steam_power_model(true, &ready, false, true, None);
        assert!(!game.status_notes.iter().any(|note| note.contains(blocked_reason(Blocked::NoSession))));
        assert_eq!(steam_ui::modals::build_power_modal_rows(&game).len(), 1);
    }

    #[test]
    fn m43l_power_reader_discloses_only_the_current_presented_cancel_safety() {
        use super::super::{focus::reader, system::power::Capabilities};
        use reader::Effect;
        use steam_ui::modals::PowerModalItemAction;

        let action = PowerAction::Sleep;
        let idle = PowerStatus {
            supported: true,
            capabilities: Some(Capabilities { actions: [Availability::Ready; POWER_ACTIONS.len()] }),
            ..PowerStatus::default()
        };
        let pending = PowerStatus { in_flight: Some(action), ..idle.clone() };
        let unknown = PowerStatus {
            indeterminate: Some(action), outcome: Some(PowerOutcome::Unknown(action)), ..idle.clone()
        };
        let blocked = PowerStatus { capabilities: Some(Capabilities {
            actions: [Availability::Blocked(Blocked::NoSession); POWER_ACTIONS.len()],
        }), ..idle.clone() };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 960.0));
        let compact = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 260.0));
        let cancel = menu_id("power-cancel");
        let scope = reader::Scope { owner: 1, login: 2, visit: 3, layer: reader::Layer::Menu };
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        menu.set_view(View::Power);
        let mut host_commands = Vec::new();

        // Each fixture pass uses the actual painter, presentation helper,
        // final visible-focus selector, and in-memory foreground broker.
        let mut frame = |status: &PowerStatus, bounds: Rect, target: Id, stick: f32,
                         enables: bool, front: bool, final_visit: Option<u64>, press: bool, extent: f32| {
            let mut selected = Effect::None;
            let mut speech = Effect::None;
            let mut outcome = (None, false);
            let model = steam_power_model(false, status, false, true, None);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(bounds), focused: front, ..Default::default()
            }, |ui| {
                reader::begin(ui.ctx(), enables);
                reader::begin_layer(ui.ctx(), Some(scope));
                menu.focus.current = Some(target);
                menu.focus.begin_drawer(ui, None, press, |_| false, false);
                outcome = draw_steam_power_with_reader(
                    ui, &mut menu.focus, &mut menu.scroll, bounds, 1.0, 1.0, extent, stick,
                    true, front, Some(target), &model, status, [false; 2], None,
                );
                let final_scope = final_visit.filter(|_| front).map(|visit| reader::Scope { visit, ..scope });
                selected = reader::select_public(
                    ui.ctx(), final_scope, menu.focus.current,
                    menu.focus.reader_visible_focus(ui.ctx()),
                );
                speech = reader::end(ui.ctx(), front);
            });
            textures.finish(&mut out);
            // The test sink records an intent that could reach the synthetic
            // host; only ConfirmSystem gets the host route, never Cancel.
            if let (Some(PowerModalItemAction::ConfirmSystem(action)), false) = outcome {
                host_commands.push(action);
            }
            (selected, speech, outcome)
        };

        let read = |status| Effect::Speak(format!(
            "{}. {}", t!("Cancel"), steam_power_safety_note(false, status).unwrap(),
        ));
        assert_eq!(frame(&pending, screen, cancel, 0.0, true, true, Some(3), false, 1.0).1, read(&pending));
        assert_eq!(frame(&pending, screen, cancel, 0.0, true, true, Some(3), false, 1.0).1, Effect::None);
        assert_eq!(frame(&unknown, screen, cancel, 0.0, true, true, Some(3), false, 1.0).1, read(&unknown));
        assert_eq!(frame(&unknown, screen, cancel, 0.0, true, true, Some(3), false, 1.0).1, Effect::None);
        assert_eq!(frame(&idle, screen, cancel, 0.0, true, true, Some(3), false, 1.0).1,
            Effect::Speak(t!("Cancel").to_owned()));
        assert_eq!(frame(&blocked, screen, cancel, 0.0, true, true, Some(3), false, 1.0).1, Effect::None);
        assert_eq!(frame(&unknown, compact, cancel, 10_000.0, true, true, Some(3), false, 1.0).1, Effect::None);
        // Cancel is visible at the bottom while the note is clipped above.
        let hidden_note = frame(&unknown, compact, cancel, 0.0, true, true, Some(3), false, 1.0);
        assert_eq!(hidden_note.0, Effect::None);
        assert_eq!(hidden_note.1, Effect::None);
        assert_eq!(frame(&unknown, screen, menu_id("signout"), 0.0, true, true, Some(3), false, 1.0).1,
            Effect::Speak(t!("Change Account").to_owned()));
        for (enables, front, final_visit, extent) in [
            (false, true, Some(3), 1.0), (true, false, Some(3), 1.0),
            (true, true, None, 1.0), // later cover removes the foreground owner
            (true, true, Some(4), 1.0), (true, true, Some(3), 0.5),
        ] {
            let (selected, speech, _) =
                frame(&unknown, screen, cancel, 0.0, enables, front, final_visit, false, extent);
            assert!(!matches!(selected, Effect::Speak(_) | Effect::RecoverClipped(_)));
            assert!(matches!(speech, Effect::None | Effect::Cancel)
                || speech == Effect::Speak(t!("Cancel").to_owned()));
        }
        let a = frame(&unknown, screen, cancel, 0.0, true, true, Some(3), true, 1.0);
        assert_eq!(a.2, (Some(PowerModalItemAction::Back), false));
        assert!(!matches!(a.1, Effect::Speak(_) | Effect::RecoverClipped(_)));
        assert!(menu.explicit_steam_power_cancel(None, true, 1.0));
        let mut back = Menu::new(0.0);
        back.nav_sounds = false;
        back.set_view(View::Power);
        assert!(back.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert!(host_commands.is_empty());
    }

    #[test]
    fn m43c_power_parent_reads_only_the_failed_sleep_return() {
        use super::super::system::power::Capabilities;
        let scope = MenuParentScope {
            menu: steam_ui::main_menu::MainMenuScope { owner: 1, login: 2, page: 3, ..Default::default() },
            surface: super::super::PictureSurface::Launcher,
            viewport: egui::ViewportId::ROOT,
        };
        let sleep = PowerAction::Sleep;
        let failure = Failure::AuthorizationCancelled;
        let mut ready = PowerStatus {
            supported: true,
            capabilities: Some(Capabilities { actions: [Availability::Ready; POWER_ACTIONS.len()] }),
            ..Default::default()
        };
        ready.capabilities.as_mut().unwrap().actions[sleep.index()] = Availability::Challenge;
        let pending = PowerStatus { in_flight: Some(sleep), ..ready.clone() };
        let failed = PowerStatus { outcome: Some(PowerOutcome::Failed(sleep, failure)), ..ready.clone() };
        let mut other_visit = scope;
        other_visit.menu.page += 1;
        let other_action = PowerStatus {
            outcome: Some(PowerOutcome::Failed(PowerAction::Restart, failure)), ..ready.clone()
        };
        let accepted = PowerStatus { outcome: Some(PowerOutcome::Accepted(sleep)), ..ready.clone() };
        let unknown = PowerStatus {
            outcome: Some(PowerOutcome::Unknown(sleep)), indeterminate: Some(sleep), ..ready.clone()
        };
        let wake = PowerStatus { capabilities: None, loading: true, ..ready.clone() };

        for (status, live, matches, return_early, submitted, expect_note) in [
            (&failed, scope, true, true, true, true),
            (&failed, other_visit, true, true, true, false),
            (&failed, scope, false, true, true, false), // superseding same-action request
            (&other_action, scope, true, true, true, false),
            (&accepted, scope, true, true, true, false),
            (&unknown, scope, true, true, true, false),
            (&wake, scope, false, true, true, false),
            (&failed, scope, true, false, true, false), // failure already visible before returning
            (&failed, scope, false, true, false, false), // cancelled review, never submitted
        ] {
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.set_view(View::Power);
            menu.open_action_view(View::ConfirmSystem(sleep), true);
            let submissions = std::cell::Cell::new(0);
            if submitted {
                menu.submit_system_request(sleep, |action| {
                    assert_eq!(action, sleep);
                    submissions.set(submissions.get() + 1);
                    true
                }, || panic!("synthetic ready submission must not refresh"));
                menu.arm_parent_sleep_readout(scope);
                assert_eq!(menu.parent_sleep_failure(scope, true, true, &pending), None);
                if !return_early {
                    assert_eq!(menu.parent_sleep_failure(scope, true, true, &failed), None);
                }
            }
            assert!(menu.leave_to_parent());
            assert_eq!(menu.view, View::Power);
            let result = menu.parent_sleep_failure(live, true, matches, status);
            assert_eq!(result, expect_note.then_some(failure));
            let model = steam_power_model(false, status, false, true, result);
            if expect_note {
                assert!(model.sleep_available); // display only: eligibility is unchanged
            }
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let ctx = egui::Context::default();
            let mut emitted_intent = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                menu.focus.begin_drawer(ui, None, false, |_| false, false);
                let (intent, dismissed) = steam_ui::modals::draw_power_modal(
                    ui, &mut menu.focus, &mut menu.scroll, screen, 1.0, 1.0, 1.0, 0.0, true, &model,
                );
                emitted_intent |= intent.is_some() || dismissed;
            });
            let mut textures = FrameTextures::default();
            textures.finish(&mut out);
            fn draws_note(shape: &egui::Shape, note: &str) -> bool {
                match shape {
                    egui::Shape::Text(text) => text.galley.job.text == note,
                    egui::Shape::Vec(shapes) => shapes.iter().any(|shape| draws_note(shape, note)),
                    _ => false,
                }
            }
            let wanted = power_failure_note(failure);
            assert_eq!(out.shapes.iter().any(|shape| draws_note(&shape.shape, &wanted)), expect_note);
            assert!(!emitted_intent);
            assert_eq!(submissions.get(), usize::from(submitted));
            menu.set_view(View::Main);
            menu.set_view(View::Power);
            assert_eq!(menu.parent_sleep_failure(scope, true, true, &failed), None);
        }
    }

    #[test]
    fn w07_steam_power_back_candidate_is_focusable_only_with_a_fresh_capability() {
        let action = PowerAction::Restart;
        for (status, in_game, can_restore) in w07_power_back_snapshots() {
            let model = steam_power_model(in_game, &status, false, true, None);
            let rows = steam_ui::modals::build_power_modal_rows(&model);
            assert!(!rows.iter().any(|row| row.id == menu_id("system")));
            assert!(rows.iter().any(|row| row.id == menu_id("leave") && row.enabled));
            assert_eq!(rows.iter().any(|row| row.id == power_row_id(action) && row.enabled), can_restore);
        }
    }

    #[test]
    fn w07_steam_power_back_resolves_registered_focus_without_activating_fallback() {
        let action = PowerAction::Restart;
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (status, in_game, can_restore) in w07_power_back_snapshots() {
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.set_view(View::Power);
            menu.open_action_view(View::ConfirmSystem(action), true);
            menu.submit_system_request(action, |_| true, || panic!("unexpected refresh"));
            assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);

            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let model = steam_power_model(in_game, &status, false, true, None);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
                |ui| {
                    // Even if availability disappears on an A frame, do not
                    // deliver A to the fallback Switch to Desktop / Return.
                    menu.focus.begin_drawer(ui, None, !can_restore, |_| false, false);
                    let (intent, dismissed) = steam_ui::modals::draw_power_modal(
                        ui, &mut menu.focus, &mut menu.scroll, viewport, 1.0, 1.0, 1.0, 0.0, true, &model,
                    );
                    let expected = if can_restore { power_row_id(action) } else if in_game { menu_id("leave") } else { menu_id("power-cancel") };
                    assert_eq!(menu.focus.current, Some(expected));
                    assert!(menu.focus.exists(expected) && !menu.focus.exists(menu_id("system")));
                    assert!(intent.is_none() && !dismissed);
                },
            );
            textures.finish(&mut out);
        }
    }

    #[test]
    fn system_confirmation_needs_a_fresh_ready_capability() {
        for action in POWER_ACTIONS {
            let view = View::ConfirmSystem(action);
            let ready = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let challenge = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Challenge) }),
                ..STATE
            };
            let blocked = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Blocked(Blocked::NotPermitted)) }),
                ..STATE
            };
            let loading = Review {
                power: Some(PowerReview { action, availability: None }),
                ..STATE
            };
            let mut m = Menu::new(0.0);
            m.set_view(view);
            // One draw separates the question from confirmation.
            assert!(!m.review(&ready, false));
            assert!(m.review(&ready, false));
            // A changed capability revokes the prompt and restores the row.
            assert!(!m.review(&challenge, false));
            assert!(m.cancelled);
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            for invalid in [blocked, loading] {
                let mut m = Menu::new(0.0);
                m.set_view(view);
                assert!(!m.review(&invalid, false));
                assert!(m.cancelled && m.view == View::SystemPower);
                assert_eq!(m.focus.current, Some(power_row_id(action)));
            }
            // The in-game layer never owns host power.
            let mut m = Menu::new(0.0);
            m.set_view(view);
            assert!(!m.review(&ready, true));
            assert!(m.cancelled && m.view == View::SystemPower);
            // Another action's capability cannot satisfy this prompt.
            let other = if action == PowerAction::Lock { PowerAction::Sleep } else { PowerAction::Lock };
            let mismatch = Review {
                power: Some(PowerReview { action: other, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let mut m = Menu::new(0.0);
            m.set_view(view);
            assert!(!m.review(&mismatch, false));
            assert!(m.cancelled && m.view == View::SystemPower);
        }
    }

    #[test]
    fn system_confirm_cancel_and_blur_restore_the_opening_row() {
        for action in POWER_ACTIONS {
            let state = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let open = |m: &mut Menu| {
                m.set_view(View::Power);
                m.set_view(View::SystemPower);
                m.set_view(View::ConfirmSystem(action));
                assert!(!m.review(&state, false));
                assert!(m.review(&state, false));
                m.focus.current = m.view.confirm_id();
            };
            // B returns to the action row; a second back restores the System
            // power entry on the Power page.
            let mut m = Menu::new(0.0);
            open(&mut m);
            assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            assert!(m.cancelled && m.closing.is_none());
            assert!(m.take_frame_cancellation()); // the restored SystemPower frame
            assert!(m.input(&[(Press::B, false)], 2.0) == Outcome::None);
            assert_eq!(m.view, View::Power);
            assert_eq!(m.focus.current, Some(menu_id("system")));
            assert!(m.closing.is_none());
            // Blur behaves like cancel for the prompt.
            let mut m = Menu::new(0.0);
            open(&mut m);
            m.blur();
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            assert!(m.cancelled);
            // Outside click steps back one layer from a prompt, but closes the
            // drawer from the System power page like the Power page.
            let mut m = Menu::new(0.0);
            open(&mut m);
            assert!(m.dismiss_outside(3.0));
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            assert!(m.closing.is_none());
            let mut m = Menu::new(0.0);
            m.set_view(View::Power);
            m.set_view(View::SystemPower);
            assert!(m.dismiss_outside(4.0));
            assert_eq!(m.closing, Some(4.0));
        }
    }

    #[test]
    fn system_confirm_cancels_without_leaking_a_release() {
        for action in POWER_ACTIONS {
            for key in [Press::B, Press::Guide, Press::Start] {
                let state = Review {
                    power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                    ..STATE
                };
                let mut m = Menu::new(0.0);
                m.set_view(View::ConfirmSystem(action));
                assert!(!m.review(&state, false));
                assert!(m.review(&state, false));
                m.focus.current = m.view.confirm_id();
                assert!(m.capture_pad(Press::A));
                m.input(&[(key, false)], 1.0);
                m.input(&[(Press::A, false)], 1.0);
                assert!(m.cancelled);
                assert_eq!(m.view, View::SystemPower);
                assert_eq!(m.focus.current, Some(power_row_id(action)));
                assert!(!m.release_pad(Some(Duration::from_millis(50))));
                assert_eq!(m.take_navigation(false), (None, false));
            }
        }
    }

    #[test]
    fn download_and_game_changes_revoke_a_system_confirmation() {
        for action in [PowerAction::Sleep, PowerAction::Restart, PowerAction::ShutDown] {
            let base = |download, playing| Review {
                playing,
                download_consent: fixture_consent(download),
                power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmSystem(action));
            assert!(!m.review(&base(Some(7), Some(42)), false));
            assert!(m.review(&base(Some(7), Some(42)), false));
            // A different download item revokes the old prompt.
            assert!(!m.review(&base(Some(8), Some(42)), false));
            assert!(m.cancelled && m.view == View::ConfirmSystem(action));
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
            // A game starting or ending revokes it too.
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmSystem(action));
            assert!(!m.review(&base(None, Some(42)), false));
            assert!(m.review(&base(None, Some(42)), false));
            assert!(!m.review(&base(None, None), false));
            assert!(m.cancelled && m.view == View::SystemPower);
        }
    }

    #[test]
    fn system_confirm_rejects_stale_pad_release_like_existing_prompts() {
        let ready = Review {
            power: Some(PowerReview { action: PowerAction::Restart, availability: Some(Availability::Ready) }),
            ..STATE
        };
        let mut m = Menu::new(0.0);
        m.set_view(View::ConfirmSystem(PowerAction::Restart));
        assert!(!m.review(&ready, false));
        assert!(m.review(&ready, false));
        m.focus.current = m.view.confirm_id();
        assert!(m.capture_pad(Press::A));
        assert!(!m.release_pad(Some(Duration::from_millis(651))));
        assert!(m.capture_pad(Press::A));
        assert!(m.release_pad(Some(Duration::from_millis(120))));
        // A capability change between press and release revokes the prompt.
        assert!(m.capture_pad(Press::A));
        let changed = Review {
            power: Some(PowerReview { action: PowerAction::Restart, availability: Some(Availability::Challenge) }),
            ..STATE
        };
        assert!(!m.review(&changed, false));
        assert!(m.cancelled);
        assert!(!m.release_pad(Some(Duration::from_millis(20))));
        assert_eq!(m.focus.current, Some(power_row_id(PowerAction::Restart)));
    }

    #[test]
    fn new_download_or_increased_active_count_invalidates_stale_power_and_exit_confirmations() {
        let mut power = PowerStatus::default();
        power.supported = true;
        power.capabilities = Some(super::super::system::power::Capabilities {
            actions: [Availability::Ready; 4],
        });

        for view in [
            View::ConfirmQuit,
            View::ConfirmDesktop,
            View::ConfirmSignOut,
            View::ConfirmSystem(PowerAction::Sleep),
            View::ConfirmSystem(PowerAction::Restart),
            View::ConfirmSystem(PowerAction::ShutDown),
        ] {
            // 1. Start with one active download (App 4). Review and move focus to Confirm.
            let mut state = client::State::default();
            state.steam_id = 7;
            state.downloads.insert(
                4,
                DownloadStatus {
                    app_id: 4,
                    phase: DownloadPhase::Downloading,
                    downloaded: 100,
                    ..Default::default()
                },
            );
            let mut m = Menu::new(0.0);
            m.set_view(view);
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
            let (first, dl) = review_snapshot(view, &state, &power);
            assert_eq!(dl, Some(4));
            assert_eq!(first.download_consent, Some(DownloadConsent::capture(&state)));
            assert!(!m.review(&first, false));
            assert!(m.review(&first, false));

            // Normal byte-progress ticks on App 4 must NOT invalidate the open confirmation.
            state.downloads.get_mut(&4).unwrap().downloaded += 500;
            let (progressed, _) = review_snapshot(view, &state, &power);
            assert!(m.review(&progressed, false));

            m.focus.current = view.confirm_id();
            assert!(m.capture_pad(Press::A));

            // 2. A second download (App 10) starts while the confirmation is open.
            // Even though min AppId is still 4, active_download_count increases 1 -> 2,
            // so the stale confirmation must be invalidated and held press rejected.
            state.downloads.insert(
                10,
                DownloadStatus {
                    app_id: 10,
                    phase: DownloadPhase::Downloading,
                    ..Default::default()
                },
            );
            let (second, dl2) = review_snapshot(view, &state, &power);
            assert_eq!(dl2, Some(4));
            assert_eq!(second.download_consent, Some(DownloadConsent::capture(&state)));
            assert!(!m.review(&second, false));
            assert!(m.cancelled);
            assert_eq!(m.view, view);
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
            assert!(!m.release_pad(Some(Duration::from_millis(20))));

            // 3. Reopening the confirmation resets focus safely to Cancel with the updated download state.
            m.set_view(view);
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
        }

        // 4. Starting a download from zero also invalidates an open ConfirmQuit / ConfirmSignOut / ConfirmSystem.
        let mut state = client::State::default();
        state.steam_id = 7;
        let mut m = Menu::new(0.0);
        m.set_view(View::ConfirmQuit);
        let (idle, dl0) = review_snapshot(View::ConfirmQuit, &state, &power);
        assert_eq!(dl0, None);
        assert!(!m.review(&idle, false));
        assert!(m.review(&idle, false));
        m.focus.current = View::ConfirmQuit.confirm_id();
        assert!(m.capture_pad(Press::A));
        state.download_queue.push(99);
        let (queued, dl1) = review_snapshot(View::ConfirmQuit, &state, &power);
        assert_eq!(dl1, Some(99));
        assert_eq!(queued.download_consent, Some(DownloadConsent::capture(&state)));
        assert!(!m.review(&queued, false));
        assert!(m.cancelled && m.view == View::ConfirmQuit);
        assert_eq!(m.focus.current, Some(menu_id("cancel")));
        assert!(!m.release_pad(Some(Duration::from_millis(20))));

        // 5. Locking the session does not interrupt downloads, so its review snapshot
        // does not bind to download state and stays valid when a download starts
        // (once a verified lock handler reports Lock as Ready).
        let mut lock_menu = Menu::new(0.0);
        lock_menu.set_view(View::ConfirmSystem(PowerAction::Lock));
        let mut lock_state = client::State::default();
        lock_state.steam_id = 7;
        let (mut before_lock, dl_lock0) = review_snapshot(View::ConfirmSystem(PowerAction::Lock), &lock_state, &power);
        assert_eq!(dl_lock0, None);
        assert!(before_lock.download_consent.is_none());
        assert_eq!(
            before_lock.power.and_then(|p| p.availability),
            Some(Availability::Blocked(Blocked::LockHandlerMissing))
        );
        before_lock.power = Some(PowerReview {
            action: PowerAction::Lock,
            availability: Some(Availability::Ready),
        });
        assert!(!lock_menu.review(&before_lock, false));
        assert!(lock_menu.review(&before_lock, false));
        lock_state.download_queue.push(55);
        let (mut after_lock, dl_lock1) = review_snapshot(View::ConfirmSystem(PowerAction::Lock), &lock_state, &power);
        assert_eq!(dl_lock1, None);
        assert!(after_lock.download_consent.is_none());
        after_lock.power = Some(PowerReview {
            action: PowerAction::Lock,
            availability: Some(Availability::Ready),
        });
        assert!(lock_menu.review(&after_lock, false));
    }

    #[test]
    fn w03_power_back_restores_only_a_recorded_main_opener() {
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        menu.open_action_view(View::Power, true);
        menu.open_action_view(View::ConfirmSystem(PowerAction::Sleep), true);

        assert!(menu.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(menu.view, View::Power);
        assert_eq!(menu.focus.current, Some(power_row_id(PowerAction::Sleep)));
        assert!(menu.take_frame_cancellation()); // Power has drawn its own Cancel row
        assert!(menu.leave_to_parent()); // The Power modal's Cancel action.
        assert_eq!(menu.view, View::Main);
        assert_eq!(menu.focus.current, Some(menu_id("power")));
        assert!(menu.take_frame_cancellation()); // Main has drawn before a distinct visit

        // Entering without a Main action must not reuse a previous opener.
        menu.set_view(View::Power);
        assert!(menu.input(&[(Press::B, false)], 2.0) == Outcome::None);
        assert_eq!(menu.view, View::Main);
        assert_eq!(menu.focus.current, Some(menu_id("home")));
        assert!(menu.cancelled);
        assert!(!menu.dismiss_outside(2.0));
        assert!(menu.closing.is_none());
        assert!(menu.take_frame_cancellation());
        assert!(menu.input(&[(Press::B, false)], 3.0) == Outcome::None);
        assert!(menu.closing.is_some());
    }

    #[test]
    fn w53_power_return_restores_first_quarantined_parent_paint_only_for_exact_scope() {
        use steam_ui::main_menu::MainMenuScope;
        use steam_ui::modals::{PowerModalModel, build_power_modal_rows, draw_power_modal};
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(640., 360.));
        let main = MainMenuScope { owner: 12, login: 3, page: 9, playing_revision: 4, account: None };
        let identity = MenuReviewIdentity {
            account: 12, login: 3, instance: None, playing: None, revision: 4,
            download_revision: 0, visit: 9, online: true, logged_in: true, launching: false,
        };
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true, show_exit_big_picture: true,
            show_unavailable_client_lifecycle: true, desktop_switch_available: true,
            status_notes: Vec::new(),
        };
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                for (scale, text_pct, strong) in [(1., 100, false), (1.42, 100, false), (1.5, 150, true)] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    ui::install_fonts(&ctx);
                    steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), strong));
                    let scope = PowerReturnScope {
                        parent: MenuParentScope { menu: main, surface: super::super::PictureSurface::Launcher,
                            viewport: egui::ViewportId::ROOT },
                        identity, geometry: [screen; 3], scales: [scale, scale, 1.],
                        text_pct, appearance: (scale == 1.42, strong, None),
                        rows: build_power_modal_rows(&model), notes: vec![], client_ready: [false; 2],
                    };
                    for (child, opener) in [(View::ConfirmSignOut, menu_id("signout")),
                        (View::ConfirmLeave { from_power: true }, menu_id("exit-big-picture"))] {
                        let mut menu = Menu::new(0.);
                        menu.nav_sounds = false;
                        menu.open_action_view(View::Power, true);
                        menu.guide_power_scope = Some(main);
                        menu.focus.current = Some(opener);
                        let mut frame = |menu: &mut Menu, active: bool| {
                            let mut outcome = None;
                            let mut focused = None;
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), focused: true, ..Default::default()
                            }, |ui| {
                                menu.focus.begin_drawer(ui, None, false, |_| false, false);
                                outcome = Some(draw_power_modal(ui, &mut menu.focus, &mut menu.scroll,
                                    screen, scale, scale, 1., 0., active, &model));
                                focused = menu.focus.focused().map(|(r, _)| r);
                            });
                            textures.finish(&mut out);
                            assert_eq!(outcome, Some((None, false)));
                            (focused, out)
                        };
                        // Real painter's reveal prepares the visible opener,
                        // then the next frame resolves the new scroll offset.
                        for _ in 0..4 { let _ = frame(&mut menu, true); }
                        let (rect, _) = frame(&mut menu, true);
                        let rect = rect.expect("real opener registered");
                        assert!(screen.contains_rect(rect), "{scale} / {text_pct}");
                        let offset = menu.scroll.pos;
                        if text_pct == 150 { assert!(offset > 0., "narrow parent really scrolled"); }
                        menu.capture_power_return(scope.clone(), child, opener, None);
                        assert!(menu.power_return_scroll.is_some());
                        menu.open_action_view(child, true);
                        assert_eq!(menu.scroll.pos, 0.);
                        if child == View::ConfirmSignOut {
                            menu.input_steam_launcher(&[(Press::B, false)], 1.);
                        } else {
                            assert!(menu.leave_to_parent()); // actual MenuAction::Cancel reducer
                        }
                        assert!(menu.running_back_wait_for_draw);
                        menu.restore_power_return(&scope, None);
                        assert!(menu.power_return_scroll.is_none());
                        let (_, first) = frame(&mut menu, false);
                        assert_eq!(menu.focus.current, Some(opener));
                        assert!((menu.scroll.pos - offset).abs() < 0.01);
                        assert!(first.shapes.iter().any(|shape|
                            matches!(&shape.shape, egui::Shape::Rect(r) if r.rect == rect
                                && shape.clip_rect.contains_rect(rect) && r.fill.a() > 0)),
                            "first inactive return retains a complete painted row");
                        menu.scroll.pos = 0.; menu.scroll.target = 0.;
                        menu.restore_power_return(&scope, None);
                        assert_eq!(menu.scroll.pos, 0., "bookmark cannot replay");

                        // Changed owner, geometry, capability and disabled target
                        // each reject the old offset and choose safe Cancel.
                        for stale in 0..4 {
                            menu.focus.current = Some(opener);
                            menu.scroll.pos = offset; menu.scroll.target = offset;
                            menu.capture_power_return(scope.clone(), child, opener, None);
                            menu.open_action_view(child, true);
                            assert!(menu.leave_to_parent());
                            let mut live = scope.clone();
                            match stale {
                                0 => live.identity.login += 1,
                                1 => live.geometry[0] = Rect::from_min_size(pos2(0., 0.), vec2(800., 360.)),
                                2 => live.client_ready[0] = true,
                                _ => live.rows.iter_mut().find(|r| r.id == opener).unwrap().enabled = false,
                            }
                            menu.restore_power_return(&live, None);
                            assert_eq!(menu.scroll.pos, 0.);
                            assert_eq!(menu.focus.current, Some(menu_id("power-cancel")));
                            assert!(menu.power_return_scroll.is_none());
                        }
                    }
                }
            });
        }
    }
    #[test]
    fn m35c_sleep_cancel_first_parent_paint_keeps_only_current_displayed_anchor() {
        use steam_ui::main_menu::MainMenuScope;
        use steam_ui::modals::{PowerModalModel, PowerModalItemAction, SpConfirmModalSpec};
        use super::super::system::power::Capabilities;
        let opener = power_row_id(PowerAction::Sleep);
        let child = View::ConfirmSystem(PowerAction::Sleep);
        assert_eq!(Menu::power_return_opener(child), Some(opener));
        for other in [PowerAction::Lock, PowerAction::Restart, PowerAction::ShutDown] {
            assert!(Menu::power_return_opener(View::ConfirmSystem(other)).is_none());
        }
        let main = MainMenuScope { owner: 12, login: 3, page: 9, playing_revision: 4, account: None };
        let identity = MenuReviewIdentity { account: 12, login: 3, instance: None, playing: None,
            revision: 4, download_revision: 0, visit: 9, online: true, logged_in: true, launching: false };
        let mut status = PowerStatus { supported: true, capabilities: Some(Capabilities {
            actions: [Availability::Ready; POWER_ACTIONS.len()],
        }), ..Default::default() };
        let capabilities = status.capabilities.as_mut().unwrap();
        capabilities.actions[PowerAction::Restart.index()] = Availability::Blocked(Blocked::Inhibited);
        capabilities.actions[PowerAction::ShutDown.index()] = Availability::Blocked(Blocked::NotPermitted);
        let available = status.confirm_availability(PowerAction::Sleep);

        fn parent_frame(ctx: &egui::Context, textures: &mut FrameTextures, menu: &mut Menu,
            screen: Rect, scale: f32, model: &PowerModalModel, enable: bool, events: Vec<egui::Event>)
            -> (Option<PowerModalItemAction>, Option<Rect>, egui::FullOutput) {
            let mut item = None;
            let mut rect = None;
            let mut dismissed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                focused: true, events, ..Default::default() }, |ui| {
                let cancelled = menu.take_frame_cancellation();
                let (down, released) = ui.input(|i| (i.pointer.primary_down(),
                    i.pointer.button_released(egui::PointerButton::Primary)));
                let pointer_blocked = menu.pointer_quarantined(down, released);
                let active = enable && !cancelled && !pointer_blocked;
                let (dir, press) = menu.take_navigation(active);
                menu.focus.begin_drawer(ui, dir, press, |_| false, false);
                (item, dismissed) = steam_ui::modals::draw_power_modal(ui, &mut menu.focus,
                    &mut menu.scroll, screen, scale, scale, 1., 0., active, model);
                rect = menu.focus.focused().map(|(r, _)| r);
            });
            textures.finish(&mut out);
            assert!(!dismissed, "synthetic frame does not dismiss outside");
            (item, rect, out)
        }

        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                let model = steam_power_model(false, &status, true, false, None);
                assert!(model.sleep_available && !model.restart_available && !model.shutdown_available);
                assert!(model.status_notes.len() >= 3 && !model.desktop_switch_available);
                for (size, scale, text_pct) in [(vec2(1920.,1080.), 1.,100), (vec2(640.,240.),1.5,150)] {
                    let screen = Rect::from_min_size(pos2(0.,0.), size);
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    ui::install_fonts(&ctx);
                    steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                    let scope = PowerReturnScope {
                        parent: MenuParentScope { menu: main, surface: super::super::PictureSurface::Launcher,
                            viewport: egui::ViewportId::ROOT }, identity, geometry: [screen;3],
                        scales: [scale, scale, 1.], text_pct, appearance: (false,false,None),
                        rows: steam_ui::modals::build_power_modal_rows(&model),
                        notes: model.status_notes.clone(), client_ready: [false;2],
                    };
                    for cancel_button in [false,true] {
                        let mut menu = Menu::new(0.);
                        menu.nav_sounds = false;
                        menu.open_action_view(View::Power,true);
                        menu.guide_power_scope = Some(main);
                        menu.focus.current = Some(opener);
                        for _ in 0..5 {
                            assert!(parent_frame(&ctx,&mut textures,&mut menu,screen,scale,&model,true,vec![]).0.is_none());
                        }
                        let (_, rect, visible) = parent_frame(&ctx,&mut textures,&mut menu,screen,scale,&model,true,vec![]);
                        let rect = rect.expect("actual Sleep row registered");
                        assert!(visible.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                            if r.rect == rect && shape.clip_rect.contains_rect(rect) && r.fill.a() > 0)),
                            "the whole focus row is actually visible");
                        let displayed = menu.scroll.pos;
                        if text_pct == 150 { assert!(displayed > 0., "the long notes require scrolling"); }
                        else { assert_eq!(displayed, 0., "roomy stock-text control does not scroll"); }
                        // Real parent painter must admit exactly Sleep (not a
                        // simulated host command) before saving its position.
                        menu.input_steam_launcher(&[(Press::A,false)], 1.);
                        let (item, admitted_rect, admitted) = parent_frame(&ctx,&mut textures,&mut menu,screen,scale,&model,true,vec![]);
                        assert_eq!(item, Some(PowerModalItemAction::ConfirmSystem(PowerAction::Sleep)));
                        let rect = admitted_rect.expect("admitted row registered");
                        assert!(admitted.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                            if r.rect == rect && shape.clip_rect.contains_rect(rect) && r.fill.a()>0)));
                        let displayed = menu.scroll.pos;
                        menu.scroll.target = displayed + 20.;
                        menu.capture_power_return(scope.clone(), child, opener, available);
                        assert_eq!(menu.power_return_scroll.as_ref().map(|b| (b.pos,b.target)),
                            Some((displayed,displayed)), "pending target is not displayed ink");
                        menu.open_action_view(child,true);
                        assert_eq!((menu.scroll.pos, menu.focus.current), (0.,Some(menu_id("cancel"))));
                        if cancel_button {
                            let spec = SpConfirmModalSpec { title: power_question(PowerAction::Sleep).to_owned(),
                                body_lines: vec![power_consequence(PowerAction::Sleep).to_owned()],
                                warning_callout: None, cancel_id: menu_id("cancel"), cancel_label: t!("Cancel").to_owned(),
                                confirm_id: child.confirm_id().unwrap(), confirm_icon: Some(icons::CLOCK),
                                confirm_label: t!("Sleep").to_owned(), destructive: true };
                            for press in [false,false,true] {
                                let mut outcome = None;
                                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                                    focused: true, ..Default::default() }, |ui| {
                                    menu.focus.begin_drawer(ui,None,press, |_| false, false);
                                    outcome = Some(steam_ui::modals::draw_confirm_modal(ui,&mut menu.focus,
                                        &mut menu.scroll,screen,scale,1.,0.,true,&spec));
                                });
                                textures.finish(&mut out);
                                let outcome = outcome.unwrap();
                                assert!(!outcome.confirm_activated && !outcome.dismissed_outside);
                                assert_eq!(outcome.cancel_activated,press);
                            }
                            assert!(menu.leave_to_parent()); // actual Cancel result reducer
                        } else {
                            menu.input_steam_launcher(&[(Press::B,false)],2.);
                        }
                        assert_eq!((menu.view,menu.focus.current),(View::Power,Some(opener)));
                        for press in [Press::B,Press::A,Press::Guide,Press::Move(Dir::Down),Press::Scroll(1)] {
                            menu.input_steam_launcher(&[(press,false)],2.);
                        }
                        assert!(menu.running_back_wait_for_draw && menu.cancelled && !menu.press);
                        menu.restore_power_return(&scope,available);
                        assert!(menu.power_return_scroll.is_none());
                        // First parent paint is still quarantined: restore only
                        // visual focus and position; no synthetic old edge acts.
                        let (item,_, first) = parent_frame(&ctx,&mut textures,&mut menu,screen,scale,&model,false,vec![]);
                        assert!(item.is_none());
                        assert_eq!(menu.focus.current,Some(opener));
                        assert!((menu.scroll.pos-displayed).abs()<0.01);
                        assert!(first.shapes.iter().any(|shape| matches!(&shape.shape,egui::Shape::Rect(r)
                            if r.rect == rect && shape.clip_rect.contains_rect(rect) && r.fill.a()>0)));
                        parent_frame(&ctx,&mut textures,&mut menu,screen,scale,&model,true,vec![]);
                        menu.input_steam_launcher(&[(Press::B,false)],3.);
                        assert_eq!((menu.view,menu.focus.current),(View::Main,Some(menu_id("power"))));

                        // A capture whose child did not actually open cannot
                        // overwrite a later parent offset or focus.
                        menu.open_action_view(View::Power,true);
                        menu.guide_power_scope=Some(main);
                        menu.focus.current=Some(opener);
                        menu.scroll.pos=displayed;
                        menu.scroll.target=displayed;
                        menu.capture_power_return(scope.clone(),child,opener,available);
                        menu.scroll.pos=displayed+7.;
                        menu.scroll.target=displayed+7.;
                        menu.restore_power_return(&scope,available);
                        assert_eq!(menu.scroll.pos,displayed+7.);
                        assert!(menu.power_return_scroll.is_none());
                        menu.set_view(View::Main);
                        for stale in 0..6 {
                            menu.open_action_view(View::Power,true);
                            menu.guide_power_scope = Some(main);
                            menu.focus.current=Some(opener);
                            menu.scroll.pos=displayed;
                            menu.scroll.target=displayed;
                            menu.capture_power_return(scope.clone(),child,opener,available);
                            menu.open_action_view(child,true);
                            if stale==5 { menu.invalidate_power_return(); } // invalid even if evidence recovers
                            assert!(menu.leave_to_parent());
                            let mut live=scope.clone();
                            let mut live_available=available;
                            match stale {
                                0 => live.identity.login+=1,
                                1 => live.geometry[0]=screen.shrink(1.),
                                2 => live_available=Some(Availability::Blocked(Blocked::NotPermitted)),
                                3 => live_available=Some(Availability::Challenge),
                                4 => live.rows.iter_mut().find(|row| row.id==opener).unwrap().enabled=false,
                                _ => (),
                            }
                            menu.restore_power_return(&live,live_available);
                            assert_eq!(menu.scroll.pos,0.);
                            assert_eq!(menu.focus.current,Some(menu_id("power-cancel")));
                            assert!(menu.power_return_scroll.is_none());
                            menu.set_view(View::Main);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_power_back_fences_each_native_edge_until_actual_parent_paint() {
        use steam_ui::main_menu::MainMenuScope;
        use steam_ui::modals::{PowerModalModel, SystemPowerModalModel};
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1920., 1080.));
        let scope = MainMenuScope { owner: 12, login: 3, page: 9, playing_revision: 4, account: None };
        let power_model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true, show_exit_big_picture: true,
            show_unavailable_client_lifecycle: false, desktop_switch_available: true,
            status_notes: Vec::new(),
        };
        let main_model = w26_menu_model(None);
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                let system_model = SystemPowerModalModel {
                    available_actions: vec![(power_row_id(PowerAction::Restart), icons::REFRESH,
                        t!("Restart").into(), true, PowerAction::Restart)],
                    pending_focus_id: None, notes: Vec::new(),
                };
                for (scale, high_contrast, text_pct) in [(1.0, false, 100), (1.42, true, 150)] {
                    for (launcher, action) in [(true, PowerAction::Restart), (false, PowerAction::Restart), (true, PowerAction::Sleep)] {
                        let ctx = egui::Context::default();
                        let mut textures = FrameTextures::default();
                        ui::install_fonts(&ctx);
                        steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
                        let mut menu = Menu::new(0.);
                        menu.nav_sounds = false;
                        menu.open_action_view(View::Power, true);
                        menu.guide_power_scope = Some(scope);
                        if !launcher { menu.set_view(View::SystemPower); }
                        menu.open_action_view(View::ConfirmSystem(action), launcher);
                        let press = |menu: &mut Menu, key: Press, now| {
                            if launcher {
                                menu.input_steam_launcher(&[(key, false)], now);
                            } else {
                                let key = if key == Press::Guide { Press::B } else { key };
                                assert!(matches!(menu.input(&[(key, false)], now), Outcome::None));
                            }
                        };
                        let outside = pos2(20., 20.);
                        let button = |pressed| egui::Event::PointerButton {
                            pos: outside, button: egui::PointerButton::Primary, pressed,
                            modifiers: egui::Modifiers::NONE,
                        };
                        let mut warmup = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), focused: true,
                            events: vec![egui::Event::PointerMoved(outside), button(true)],
                            ..Default::default()
                        }, |_| {});
                        textures.finish(&mut warmup);
                        let mut frame = |menu: &mut Menu, enabled: bool, events: Vec<egui::Event>| {
                            let mut idle = false;
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), focused: true, events, ..Default::default()
                            }, |ui| {
                                // Mirror the production cancellation and contact gate before
                                // the real Power/SystemPower/Main painter. No host dispatch.
                                let cancelled = menu.take_frame_cancellation();
                                let (down, released) = ui.input(|i| (i.pointer.primary_down(),
                                    i.pointer.button_released(egui::PointerButton::Primary)));
                                let pointer_blocked = menu.pointer_quarantined(down, released);
                                let active = enabled && !cancelled && !pointer_blocked;
                                idle = match menu.view {
                                    View::Power | View::SystemPower => {
                                        let (dir, accept) = menu.take_navigation(active);
                                        menu.focus.begin_drawer(ui, dir, accept, |_| false, false);
                                        let outcome = if menu.view == View::Power {
                                            steam_ui::modals::draw_power_modal(ui, &mut menu.focus,
                                                &mut menu.scroll, screen, scale, scale, 1., 0., active, &power_model)
                                        } else {
                                            steam_ui::modals::draw_system_power_modal(ui, &mut menu.focus,
                                                &mut menu.scroll, screen, scale, 1., 0., active, &system_model)
                                        };
                                        outcome == (None, false)
                                    }
                                    View::Main => menu.draw_steam_main(ui, screen, scale, 1., 2.,
                                        active, false, &main_model, None, None, None, scope, high_contrast).is_none(),
                                    _ => false,
                                };
                            });
                            textures.finish(&mut out);
                            assert!(idle, "old input must not select any virtual action");
                            assert!(!out.shapes.is_empty());
                        };
                        // Begin with an old physical contact. Every per-edge event
                        // arriving before the actual parent paint belongs to the
                        // confirmation, including native Guide aliases.
                        press(&mut menu, Press::B, 1.);
                        let first_parent = if launcher { View::Power } else { View::SystemPower };
                        let first_row = power_row_id(action);
                        assert_eq!((menu.view, menu.focus.current), (first_parent, Some(first_row)));
                        for key in [Press::B, Press::Guide, Press::Start, Press::A,
                            Press::Move(Dir::Down), Press::Scroll(1)] {
                            press(&mut menu, key, 1.);
                        }
                        assert_eq!((menu.view, menu.focus.current), (first_parent, Some(first_row)));
                        assert!(menu.running_back_wait_for_draw && menu.wait_pointer_up && menu.cancelled);
                        assert!(!menu.press && menu.dir.is_none() && menu.stick == 0.);
                        frame(&mut menu, false, vec![button(false)]);
                        assert!(menu.wait_pointer_up, "the old release is still quarantined");
                        assert!(menu.closing.is_none());
                        assert_eq!(menu.view, first_parent);
                        // A neutral real parent frame releases pointer quarantine.
                        frame(&mut menu, true, vec![]);
                        assert_eq!(menu.focus.current, Some(first_row));
                        press(&mut menu, Press::B, 2.);
                        if !launcher {
                            assert_eq!((menu.view, menu.focus.current), (View::Power, Some(menu_id("system"))));
                            press(&mut menu, Press::B, 2.);
                            assert_eq!(menu.view, View::Power);
                            frame(&mut menu, true, vec![]);
                            press(&mut menu, Press::B, 3.);
                        }
                        assert_eq!(menu.view, View::Main);
                        assert_eq!(menu.focus.current, Some(menu_id("power")));
                        for key in [Press::B, Press::Guide, Press::Start, Press::A, Press::Move(Dir::Up)] {
                            press(&mut menu, key, 3.);
                        }
                        assert!(menu.closing.is_none() && !menu.press && menu.dir.is_none());
                        frame(&mut menu, true, vec![]);
                        press(&mut menu, Press::B, 4.);
                        assert_eq!(menu.closing, Some(4.));
                    }
                }
            });
        }
    }

    #[test]
    fn w52_guide_power_cancel_real_painter_returns_one_layer_for_a_and_touch() {
        use steam_ui::main_menu::MainMenuScope;
        use steam_ui::modals::{PowerModalItemAction, PowerModalModel};
        let scope = MainMenuScope { owner: 12, login: 3, page: 9, playing_revision: 4, account: None };
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true, show_exit_big_picture: false,
            show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        for scale in [1.0, 1.42, 1.5] {
            for pointer in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut menu = Menu::new(0.0);
                menu.nav_sounds = false;
                menu.open_action_view(View::Power, true);
                menu.guide_power_scope = Some(scope);
                menu.focus.current = Some(menu_id("power-cancel"));
                let mut frame = |menu: &mut Menu, active, press, events| {
                    let mut result = ((None, false), None);
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events, focused: true, ..Default::default()
                    }, |ui| {
                        menu.focus.begin_drawer(ui, None, press, |_| false, false);
                        let outcome = steam_ui::modals::draw_power_modal(ui, &mut menu.focus,
                            &mut menu.scroll, screen, scale, scale, 1.0, 0.0, active, &model);
                        let hit = ui.ctx().read_response(menu_id("power-cancel"))
                            .filter(|r| screen.contains_rect(r.rect) && r.interact_rect.contains_rect(r.rect))
                            .map(|r| r.rect.center());
                        result = (outcome, hit);
                    });
                    textures.finish(&mut out);
                    result
                };
                let (idle, target) = frame(&mut menu, true, false, vec![]);
                assert_eq!(idle, (None, false));
                let target = target.expect("complete actual Cancel row");
                if pointer {
                    let btn = |pressed| egui::Event::PointerButton {
                        pos: target, button: egui::PointerButton::Primary, pressed,
                        modifiers: egui::Modifiers::NONE,
                    };
                    assert_eq!(frame(&mut menu, true, false, vec![egui::Event::PointerMoved(target), btn(true)]).0,
                        (None, false));
                    assert_eq!(frame(&mut menu, true, false, vec![btn(false)]).0,
                        (Some(PowerModalItemAction::Back), false));
                } else {
                    assert_eq!(frame(&mut menu, true, true, vec![]).0,
                        (Some(PowerModalItemAction::Back), false));
                }
                // The actual caller consumes exactly this event with the
                // same helper; the item never enters the host-action map.
                assert!(menu.explicit_steam_power_cancel(Some(scope), true, 1.0));
                assert_eq!(menu.view, View::Main);
                assert_eq!(menu.focus.current, Some(menu_id("power")));
                assert!(menu.closing.is_none() && menu.cancelled && menu.wait_pointer_up);
                assert_eq!(menu.main_power_opener, None);
                assert_eq!(menu.guide_power_scope, None);
                assert!(menu.input(&[(Press::B, false), (Press::A, false)], 1.1) == Outcome::None);
                assert!(menu.closing.is_none() && !menu.press, "old edges must not escape restored layer");
                assert!(menu.take_frame_cancellation());
                assert!(menu.pointer_quarantined(false, true));
                assert!(!menu.pointer_quarantined(false, false));
                menu.input_steam_launcher(&[(Press::B, false)], 2.0);
                assert!(menu.closing.is_some(), "only a fresh second Back closes Guide");
            }
        }
        let mut back = Menu::new(0.0);
        back.nav_sounds = false;
        back.open_action_view(View::Power, true);
        back.guide_power_scope = Some(scope);
        back.input_steam_launcher(&[(Press::B, false)], 1.0);
        assert_eq!((back.view, back.focus.current), (View::Main, Some(menu_id("power"))));
        assert!(back.closing.is_none());
    }

    #[test]
    fn w52_guide_power_cancel_rejects_stale_or_unpresented_opener_and_keeps_scrim_distinct() {
        use steam_ui::main_menu::MainMenuScope;
        let old = MainMenuScope { owner: 12, login: 3, page: 9, playing_revision: 4, account: None };
        let guide = || {
            let mut m = Menu::new(0.0);
            m.nav_sounds = false;
            m.open_action_view(View::Power, true);
            m.guide_power_scope = Some(old);
            m
        };
        for changed in [
            None,
            Some(MainMenuScope { owner: 13, ..old }),
            Some(MainMenuScope { login: 4, ..old }),
            Some(MainMenuScope { page: 10, ..old }),
            Some(MainMenuScope { playing_revision: 5, ..old }),
        ] {
            let mut m = guide();
            m.press = true;
            assert!(!m.explicit_steam_power_cancel(changed, true, 1.0));
            assert_eq!(m.view, View::Power);
            assert!(m.closing.is_none() && m.cancelled && m.wait_pointer_up && !m.press);
            assert!(m.guide_power_scope.is_none() && m.main_power_opener.is_none());
            assert!(!m.explicit_steam_power_cancel(Some(old), true, 1.1), "stale release has no opener");
        }
        let mut blocked = guide();
        assert!(!blocked.explicit_steam_power_cancel(Some(old), false, 1.0));
        assert_eq!(blocked.view, View::Power);
        assert!(blocked.closing.is_none());
        let mut scrim = guide();
        assert!(scrim.dismiss_outside(1.0));
        assert_eq!(scrim.view, View::Power);
        assert_eq!(scrim.closing, Some(1.0));
        let mut direct = Menu::new(1.0);
        direct.set_view(View::Power);
        assert!(direct.explicit_steam_power_cancel(None, true, 2.0));
        assert_eq!(direct.view, View::Power);
        assert_eq!(direct.closing, Some(2.0));
        let mut settings = Menu::new(1.0);
        let source = menu_id("settings-source-test");
        assert!(settings.admit_settings_power((9, 7, Some(source), 12, 1.0f64.to_bits()),9,12,3,7,true));
        assert!(settings.take_frame_cancellation());
        assert!(!settings.pointer_quarantined(false, false));
        assert!(settings.explicit_steam_power_cancel(None, true, 2.0));
        assert_eq!(settings.view, View::Power);
        let mut focus = None;
        settings.restore_parent_focus(&mut focus);
        assert_eq!(focus, Some(source));
        let mut review = guide();
        review.open_action_view(View::ConfirmSystem(PowerAction::Sleep), true);
        assert!(!review.explicit_steam_power_cancel(Some(old), true, 1.0), "not a Power row");
        assert_eq!(review.view, View::ConfirmSystem(PowerAction::Sleep));
        assert!(review.closing.is_none());
    }

    #[test]
    fn reduced_motion_collapses_menu_and_modal_durations_while_restoring_focus() {
        // Explicit 0s or reduced-motion flag both collapse slide/fade to instant completion.
        assert_eq!(drawer_position(0.0, 0.0, None, OPEN_SECS, true), Some((1.0, false)));
        assert_eq!(drawer_position(0.0, 0.0, None, 0.0, false), Some((1.0, false)));
        assert_eq!(drawer_position(0.0, 0.0, Some(0.0), OPEN_SECS, true), None);
        assert_eq!(drawer_position(0.0, 0.0, Some(0.0), 0.0, false), None);

        // Backing out of confirmation modal overlays still restores exact parent row focus
        // before collapsing the main menu drawer to closed on the final Back press.
        let mut m = Menu::new(1.0);
        m.set_view(View::ConfirmSystem(PowerAction::Sleep));
        assert_eq!(m.focus.current, Some(menu_id("cancel")));

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(m.view, View::SystemPower);
        assert_eq!(m.focus.current, Some(power_row_id(PowerAction::Sleep)));
        assert!(m.closing.is_none());
        assert!(m.take_frame_cancellation()); // a separate parent paint, even at zero duration

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(m.view, View::Power);
        assert_eq!(m.focus.current, Some(menu_id("system")));
        assert!(m.closing.is_none());
        assert!(m.take_frame_cancellation()); // a separate parent paint, even at zero duration

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(m.view, View::Main);
        assert_eq!(m.focus.current, Some(menu_id("home")));
        assert!(m.closing.is_none());
        assert!(m.take_frame_cancellation()); // a separate parent paint, even at zero duration

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert!(m.closing.is_some());
        assert_eq!(drawer_position(1.0, m.opened, m.closing, OPEN_SECS, true), None);
    }

    #[test]
    fn steam_row_and_modal_button_heights_enforce_44px_floor() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let layout_small = steam_ui::main_menu::compute_main_menu_layout(screen, 0.67, false);
        let layout_1x = steam_ui::main_menu::compute_main_menu_layout(screen, 1.0, false);
        assert!(layout_small.row_height >= 44.0);
        assert!(steam_modal_button_height(0.67) >= 44.0);
        assert!((layout_1x.row_height - 48.0).abs() < 0.01);
        assert!(steam_modal_button_height(1.0) >= 46.0);
    }

    #[test]
    fn steam_left_menu_fits_all_eight_idle_rows_between_chrome_bars() {
        // 1280x720 @ s=1.0 and 1920x1080 @ s=1.5 (drawer_screen already ends above 40px footer).
        for (size, s) in [(vec2(1280.0, 680.0), 1.0_f32), (vec2(1920.0, 1020.0), 1.5_f32)] {
            let drawer_screen = Rect::from_min_size(pos2(0.0, 0.0), size);
            let layout = steam_ui::main_menu::compute_main_menu_layout(drawer_screen, s, false);
            assert!((layout.width - 240.0 * s).abs() < 0.01);
            assert!((layout.bounds.top() - 40.0 * s).abs() < 0.01);
            assert!((layout.bounds.bottom() - drawer_screen.bottom()).abs() < 0.01);
            let total_idle_h = 24.0 * s + 8.0 * layout.row_height + 6.0 * (2.0 * s) + 16.0 * s;
            assert!(
                total_idle_h <= layout.bounds.height(),
                "8 idle Steam menu rows ({total_idle_h}) must fit inside bounds height ({}) at {size:?}, s={s}",
                layout.bounds.height()
            );
        }
    }

    #[test]
    fn dispatch_rechecks_live_transfers_after_the_last_draw() {
        let mut power = PowerStatus::default();
        power.supported = true;
        power.capabilities = Some(super::super::system::power::Capabilities {
            actions: [Availability::Ready; 4],
        });
        for view in [View::ConfirmQuit, View::ConfirmDesktop, View::ConfirmSignOut,
            View::ConfirmLeave { from_power: true }, View::ConfirmLeave { from_power: false },
            View::ConfirmSystem(PowerAction::Sleep), View::ConfirmSystem(PowerAction::Restart),
            View::ConfirmSystem(PowerAction::ShutDown)]
        {
            for resume in [false, true] {
                let mut state = client::State::default();
                state.downloads.insert(4, DownloadStatus {
                    app_id: 4, phase: DownloadPhase::Downloading, paused: true, ..Default::default()
                });
                let mut menu = Menu::new(0.0);
                menu.set_view(view);
                let (reviewed, _) = review_snapshot(view, &state, &power);
                assert!(!menu.review(&reviewed, false));
                assert!(menu.review(&reviewed, false));
                state.downloads.get_mut(&4).unwrap().downloaded += 100;
                assert!(menu.permits_dispatch(view, &state, &power, false));
                menu.focus.current = view.confirm_id();
                assert!(menu.capture_pad(Press::A));
                if resume {
                    state.downloads.get_mut(&4).unwrap().paused = false;
                } else {
                    state.download_queue.push(64);
                }
                // No new frame review: this is the activation-time check.
                assert!(!menu.permits_dispatch(view, &state, &power, false));
                assert_eq!(menu.view, view);
                assert_eq!(menu.focus.current, Some(menu_id("cancel")));
                assert!(menu.cancelled && menu.reviewed.is_none());
                assert!(!menu.release_pad(Some(Duration::from_millis(15))));
                assert!(menu.pointer_quarantined(true, false));
                assert!(menu.pointer_quarantined(false, true));
                assert!(!menu.pointer_quarantined(false, false));
            }
        }
    }

    #[test]
    fn w28_cancel_leaves_paused_jobs_and_deduplicated_queue_intact() {
        let mut state = client::State::default();
        state.download_queue = vec![22, 22, 44];
        state.downloads.insert(22, DownloadStatus {
            app_id: 22, phase: DownloadPhase::Downloading, paused: true, ..Default::default()
        });
        let before = DownloadConsent::capture(&state);
        let queue = state.download_queue.clone();
        let power = PowerStatus::default();
        for view in [View::ConfirmQuit, View::ConfirmDesktop, View::ConfirmLeave { from_power: true },
            View::ConfirmSystem(PowerAction::Restart), View::ConfirmSystem(PowerAction::ShutDown)] {
            assert_eq!(affected_downloads_note(view, &state), Some(format!("{}: 2", t!("Downloads"))));
            let mut menu = Menu::new(0.0);
            menu.set_view(view);
            assert_eq!(menu.focus.current, Some(menu_id("cancel")));
            assert!(!menu.capture_pad(Press::A));
            assert!(menu.leave_to_parent());
            assert!(!menu.permits_dispatch(view, &state, &power, false));
            assert_eq!(DownloadConsent::capture(&state), before);
            assert_eq!(state.download_queue, queue);
        }
        assert!(affected_downloads_note(View::ConfirmSystem(PowerAction::Lock), &state).is_none());
    }

    #[test]
    fn desktop_approval_rejects_same_app_resume_without_another_frame() {
        let target: DesktopTarget = ("bundle/launcher".into(), "session/A".into());
        let mut state = client::State::default();
        state.downloads.insert(7, DownloadStatus {
            app_id: 7, phase: DownloadPhase::Downloading, paused: true, ..Default::default()
        });
        let mut guard = DesktopSwitchReview::new(target.clone(), &state);
        assert!(!guard.modal.review(DesktopSwitchReview::context(&state)));
        assert!(guard.permits(Some(&target), &state));
        state.downloads.get_mut(&7).unwrap().paused = false;
        assert!(guard.confirm(Some(&target), &state).is_none());
    }

    #[test]
    fn managed_desktop_requires_fresh_target_and_exact_reviewed_downloads() {
        let target: DesktopTarget = ("bundle/launch-aurora".into(), "session/A".into());
        let other: DesktopTarget = ("bundle/launch-aurora".into(), "session/B".into());
        let mut state = client::State::default();
        state.download_queue = vec![11, 12];
        let make = |s: &client::State| DesktopSwitchReview::new(target.clone(), s);
        assert_eq!(View::ConfirmDesktop.default_item(), menu_id("cancel"));
        assert_eq!(View::ConfirmDesktop.parent(), Some(View::Power));
        assert!(!make(&state).permits(None, &state));
        assert!(make(&state).confirm(Some(&target), &state).is_none());
        let mut guard = make(&state);
        assert!(!guard.modal.review(DesktopSwitchReview::context(&state)));
        assert!(!guard.permits(Some(&other), &state));
        assert!(guard.confirm(Some(&target), &state).is_some());
        let mut guard = make(&state);
        state.download_queue[1] = 19; // Same minimum and count, different reviewed queue.
        assert!(!guard.permits(Some(&target), &state));
        state.download_queue[1] = 12;
        state.playing = Some(730);
        assert!(!guard.permits(Some(&target), &state));
        state.playing = None;
        state.playing_revision += 1;
        assert!(!guard.permits(Some(&target), &state));
    }

    #[test]
    fn desktop_switch_is_gated_by_family_pin_when_locked() {
        use super::super::system::family_pin::{
            LockScreenPolicy, PinCode, PinLockController, PinLockRecord, PinVerifyOutcome,
        };

        let mut bp = BigPicture::default();
        let mut actions = Vec::new();

        // Unconfigured PIN allows switching to Desktop unblocked.
        assert!(!gate_desktop_switch(&mut bp, &mut actions, 100));
        assert!(actions.is_empty());
        assert!(!bp.pin_modal_open());

        // Configure and lock PIN with Desktop switch protection enabled.
        let code = PinCode::from_digits("2580").expect("valid pin");
        let rec = PinLockRecord::with_salt(&code, "0011223344556677", LockScreenPolicy::default());
        bp.pin_controller = Some(PinLockController::from_record(rec));
        bp.menu = Some(Menu::new(0.0));

        assert!(gate_desktop_switch(&mut bp, &mut actions, 200));
        assert!(bp.pin_modal_open());
        assert!(bp.menu.is_none());
        assert!(matches!(
            actions.as_slice(),
            [Action::Toast(msg)] if msg == t!("Enter PIN to switch to Desktop")
        ));

        // Disabling both lock_on_desktop_switch and restrict_store_and_settings allows switch.
        bp.close_pin_modal();
        actions.clear();
        bp.pin_controller_mut().set_policy(LockScreenPolicy {
            lock_on_wake: true,
            lock_on_login: true,
            lock_on_desktop_switch: false,
            restrict_store_and_settings: false,
        });
        assert!(!gate_desktop_switch(&mut bp, &mut actions, 201));
        assert!(actions.is_empty());
        assert!(!bp.pin_modal_open());

        // Re-enable policy, then unlock with PIN -> Desktop switch proceeds cleanly.
        bp.pin_controller_mut().set_policy(LockScreenPolicy::default());
        assert_eq!(
            bp.pin_controller_mut().verify_pin(&code, 202),
            PinVerifyOutcome::Unlocked
        );
        assert!(!gate_desktop_switch(&mut bp, &mut actions, 203));
        assert!(actions.is_empty());
        assert!(!bp.pin_modal_open());
    }

    // Exercise the native menu input → draw → target path; never execute the target.
    fn w26_menu_frame(
        ctx: &egui::Context, textures: &mut FrameTextures, menu: &mut Menu, model: &steam_ui::main_menu::MainMenuModel,
        scope: steam_ui::main_menu::MainMenuScope, screen: Rect, scale: f32, extent: f32,
        presses: &[(Press, bool)], events: Vec<egui::Event>,
    ) -> Option<steam_ui::main_menu::MainMenuTarget> {
        let _ = menu.input(presses, 2.0);
        let active = !menu.take_frame_cancellation() && menu.closing.is_none();
        let mut picked = None;
        let mut frame_output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), events, ..Default::default()
        }, |ui| {
            picked = menu.draw_steam_main(ui, screen, scale, extent, 2.0, active, true, model, None, None, None, scope, false);
        });
        textures.finish(&mut frame_output);
        picked
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_running_media_and_details_reconfirmation_preserves_the_current_visit() {
        use steam_ui::main_menu::{MainMenuScope, MainMenuTarget};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0));
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 101;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 7;
        let model = w26_menu_model(state.playing);
        let signed = RunningCardScope::signed(&state, 42).unwrap();
        for (child, target) in [
            (RunningDrawerChild::CurrentGameMedia, MainMenuTarget::Media),
            (RunningDrawerChild::Details, MainMenuTarget::GameDetails(42)),
        ] {
            for use_pointer in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.surface = super::super::PictureSurface::Launcher;
                let parent = Page::Game(19);
                bp.open(parent.clone(), 0.5);
                let current = child.page(42);
                bp.open(current.clone(), 1.0);
                let scroll_key = "synthetic covered-page scroll".to_owned();
                let saved = bp.scroll.entry(scroll_key.clone()).or_default();
                saved.pos = 123.0;
                saved.target = 127.0;
                let opener = Id::new("covered page focus");
                bp.focus.current = Some(opener);
                let stack = bp.stack.clone();
                let epoch = bp.page_focus_epoch;
                let scope = MainMenuScope { owner: signed.owner, login: signed.login,
                    page: epoch, playing_revision: signed.revision, account: Some((signed.owner, signed.login)) };
                let mut menu = Menu::new(0.0);
                menu.nav_sounds = false;
                menu.capture_parent_focus(bp.focus.current);
                menu.set_view(child.source_view(42));
                if menu.view == View::RunningGame(42) {
                    menu.running_origin = Some(signed);
                }
                let mut frame = |menu: &mut Menu, presses: &[(Press, bool)], events| {
                    w26_menu_frame(&ctx, &mut textures, menu, &model, scope, screen, 1.0, 1.0, presses, events)
                };
                assert_eq!(frame(&mut menu, &[], vec![]), None);
                let row = child.row(signed);
                menu.focus.current = Some(row);
                assert_eq!(frame(&mut menu, &[], vec![]), None);
                assert_eq!(menu.focus.current, Some(row));
                let picked = if use_pointer {
                    let pos = menu.focus.focused().unwrap().0.center();
                    let button = |pressed| egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                    };
                    assert_eq!(frame(&mut menu, &[], vec![egui::Event::PointerMoved(pos), button(true)]), None);
                    frame(&mut menu, &[], vec![button(false)])
                } else {
                    frame(&mut menu, &[(Press::A, false)], vec![])
                };
                assert_eq!(picked, Some(target.clone()));
                let action = map_main_menu_target(picked.unwrap(), &state);
                let (id, child) = match action {
                    MenuAction::CurrentGameMedia(id) => (id, RunningDrawerChild::CurrentGameMedia),
                    MenuAction::RunningDetails(id) => (id, RunningDrawerChild::Details),
                    _ => panic!("the real row must dispatch its running target"),
                };

                // Both input sources feed the same production post-gate route choice.
                assert!(close_reconfirmed_running_page(&mut menu, &bp.page(), id, child, 2.0));
                assert_eq!(menu.closing, Some(2.0));
                assert!(!menu.navigated);
                assert_eq!(menu.parent_focus, Some(opener));
                assert_eq!(frame(&mut menu, &[(Press::A, false)], vec![]), None);
                assert_eq!(bp.stack, stack);
                assert_eq!(bp.page_focus_epoch, epoch);
                assert_eq!(bp.focus.current, Some(opener));
                let scroll = &bp.scroll[&scroll_key];
                assert_eq!((scroll.pos, scroll.target), (123.0, 127.0));

                // Distinct child keeps the ordinary one-push/one-pop navigation.
                let other = match child {
                    RunningDrawerChild::Details => RunningDrawerChild::CurrentGameMedia,
                    _ => RunningDrawerChild::Details,
                };
                let mut different = Menu::new(2.0);
                for (other_app, different_child) in [(99, child), (42, other)] {
                    assert!(!close_reconfirmed_running_page(
                        &mut different, &bp.page(), other_app, different_child, 3.0,
                    ));
                    assert!(different.closing.is_none());
                }
                bp.open(other.page(42), 3.0);
                assert_eq!(bp.stack.len(), stack.len() + 1);
                bp.back(4.0);
                assert_eq!(bp.page(), current);
                bp.back(5.0);
                assert_eq!(bp.page(), parent);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m45j_saved_running_row_requires_stable_pad_or_primary_touch_and_live_receipt() {
        use crate::app::client_lifecycle::{RecentRecordingState as Recent, RecordingSaveFailure};
        use steam_ui::main_menu::{build_running_game_rows, MainMenuScope, MainMenuTarget, RunningRecording};
        let launch = (101, 42, 7);
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = launch.0;
        state.launch_epoch = 9;
        state.playing = Some(launch.1);
        state.playing_revision = launch.2;
        let signed = RunningCardScope::signed(&state, launch.1).unwrap();
        let saved = Some(Recent::Saved { duration_ms: 3000 });
        let mut model = w26_menu_model(Some(launch.1));
        let game = model.running_game.as_mut().unwrap();
        game.recording_available = true;
        game.recording = Some(RunningRecording { launch, sealed_ticket: None, savable_ms: None, recent: saved });
        let target = MainMenuTarget::RecordingMedia(launch);
        for denied in [None, Some(Recent::Saving), Some(Recent::Failed { reason: RecordingSaveFailure::Unknown })] {
            game.recording.as_mut().unwrap().recent = denied;
            assert!(!build_running_game_rows(game).iter().any(|row| row.target == target));
            assert!(!running_saved_receipt_current(launch, Some(launch), denied));
        }
        game.recording.as_mut().unwrap().recent = saved;
        for replaced in [None, Some((102, 42, 7)), Some((101, 19, 7)), Some((101, 42, 8))] {
            assert!(!running_saved_receipt_current(launch, replaced, saved));
        }
        let scope = MainMenuScope { owner: signed.owner, login: signed.login, page: 3,
            playing_revision: signed.revision, account: Some((signed.owner, signed.login)) };
        let row = RunningDrawerChild::RecordingMedia.row(signed);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0));
        // Each gesture has its own Context, physical contact and persistent texture consumer.
        for gesture in 0..3 {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.set_view(View::RunningGame(launch.1));
            menu.running_origin = Some(signed);
            let mut draw = |m: &mut Menu, model: &steam_ui::main_menu::MainMenuModel, presses: &[(Press, bool)], events| {
                w26_menu_frame(&ctx, &mut textures, m, model, scope, screen, 1.0, 1.0, presses, events)
            };
            assert_eq!(draw(&mut menu, &model, &[], vec![]), None);
            menu.focus.current = Some(row);
            assert_eq!(draw(&mut menu, &model, &[], vec![]), None);
            assert_eq!(menu.focus.current, Some(row));
            let picked = if gesture == 0 {
                draw(&mut menu, &model, &[(Press::A, false)], vec![])
            } else {
                let pos = menu.focus.focused().unwrap().0.center();
                let touch = |phase| egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
                };
                let button = |pressed| egui::Event::PointerButton { pos,
                    button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                assert_eq!(draw(&mut menu, &model, &[], vec![touch(egui::TouchPhase::Start),
                    egui::Event::PointerMoved(pos), button(true)]), None);
                if gesture == 2 {
                    // The old physical contact cannot follow the disappearing Saved row.
                    let mut expired = model.clone();
                    expired.running_game.as_mut().unwrap().recording.as_mut().unwrap().recent = None;
                    assert_eq!(draw(&mut menu, &expired, &[], vec![button(false),
                        touch(egui::TouchPhase::End), egui::Event::PointerGone]), None);
                    continue;
                }
                draw(&mut menu, &model, &[], vec![button(false),
                    touch(egui::TouchPhase::End), egui::Event::PointerGone])
            };
            assert_eq!(picked, Some(target));
            assert!(matches!(map_main_menu_target(picked.unwrap(), &state),
                MenuAction::OpenRunningRecordingMedia(presented)
                    if running_saved_receipt_current(presented, Some(launch), saved)));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m45j_saved_media_direct_back_returns_only_to_a_live_source_row() {
        use crate::app::client_lifecycle::RecentRecordingState as Recent;
        use steam_ui::main_menu::{build_running_game_rows, RunningRecording};
        let scope = RunningCardScope { owner: 101, login: 9, app: 42, revision: 7 };
        let child = RunningDrawerChild::RecordingMedia;
        let row = child.row(scope);
        let parent_focus = Some(Id::new("synthetic-covered-page-row"));
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.surface = super::super::PictureSurface::Launcher;
        bp.open(Page::Game(19), 1.0);
        let origin = RunningDrawerReturn { scope, epochs: (1, 2), surface: bp.surface, tab: bp.tab,
            stack: bp.stack.clone(), visit: bp.page_focus_epoch, child, row,
            parent_focus, scroll: (83.0, 91.0) };
        bp.open(child.page(scope.app), 2.0);
        assert!(origin.child_current(&bp));
        bp.back(3.0);
        assert!(origin.returned_to_source(&bp));
        assert_eq!(bp.page(), Page::Game(19));
        let mut model = w26_menu_model(Some(scope.app));
        let game = model.running_game.as_mut().unwrap();
        game.recording_available = true;
        game.recording = Some(RunningRecording { launch: (101, 42, 7), sealed_ticket: None,
            savable_ms: None, recent: Some(Recent::Saved { duration_ms: 3000 }) });
        assert_eq!(origin.live_running_row(&build_running_game_rows(game)), Some(row));
        let restored = origin.make_menu(row, 3.0);
        assert_eq!(restored.focus.current, Some(row));
        assert_eq!(restored.parent_focus, parent_focus);
        assert_eq!((restored.scroll.pos, restored.scroll.target), (83.0, 91.0));
        game.recording.as_mut().unwrap().recent = None;
        assert_eq!(origin.live_running_row(&build_running_game_rows(game)), Some(menu_id("running-recording")));
        bp.open(Page::Game(99), 4.0);
        bp.back(5.0);
        assert!(!origin.returned_to_source(&bp), "a later pop must not reuse the old opener");
    }

    fn w26_menu_model(running: Option<AppId>) -> steam_ui::main_menu::MainMenuModel {
        use steam_ui::main_menu::{MainMenuModel, MainMenuRoute, MainMenuRunningGame};
        MainMenuModel {
            active_route: MainMenuRoute::Home,
            running_game: running.map(|app_id| MainMenuRunningGame {
                app_id, name: "Game".into(), icon_uri: None,
                in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: false, recording: None,
                can_switch_windows: false,
            }),
            settings_update_pending: false,
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m34n_idle_media_return_reveals_same_anchored_row_without_replaying_input() {
        use steam_ui::main_menu::{MainMenuScope, MainMenuTarget};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for (scale, size) in [(1.0, vec2(1280.0, 720.0)), (1.5, vec2(980.0, 600.0))] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
                    let model = w26_menu_model(None);
                    let mut bp = BigPicture::default();
                    bp.active = true;
                    bp.surface = super::super::PictureSurface::Launcher;
                    let source = MenuParentScope {
                        menu: MainMenuScope { owner: 7, login: 3, playing_revision: 4,
                            page: bp.page_focus_epoch, account: Some((7, 3)) },
                        surface: bp.surface, viewport: ctx.viewport_id(),
                    };
                    let origin = IdleMediaReturn { source, epochs: (1, 2), last_frame: ctx.cumulative_frame_nr(), tab: bp.tab,
                        stack: bp.stack.clone(), parent_focus: Some(menu_id("home")), scroll: 25.0 };
                    bp.open(Page::Media(0), 1.0);
                    assert!(origin.child_current(&bp));
                    bp.back(2.0);
                    assert!(origin.returned_to_source(&bp));
                    let parent = MenuParentScope { menu: MainMenuScope { page: bp.page_focus_epoch, ..source.menu }, ..source };
                    let mut menu = origin.make_menu(2.0, parent);
                    menu.nav_sounds = false;
                    assert_eq!((menu.scroll.pos, menu.scroll.target), (25.0, 25.0));
                    assert!(menu.wait_pointer_up && menu.running_back_wait_for_draw && menu.cancelled);
                    let old_pos = pos2(50.0, 110.0); // old child contact, not a new Media selection
                    let button = |pressed| egui::Event::PointerButton {
                        pos: old_pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                    };
                    let mut frame = |presses: &[(Press, bool)], events| {
                        let _ = menu.input(presses, 3.0);
                        let cancelled = menu.take_frame_cancellation();
                        let mut selected = None;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                            ..Default::default() }, |ui| {
                            let (down, released) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
                            let active = !menu.pointer_quarantined(down, released) && !cancelled;
                            selected = menu.draw_steam_main(ui, screen, scale, 1.0, 3.0, active, false,
                                &model, None, None, None, parent.menu, false);
                        });
                        textures.finish(&mut out);
                        assert_eq!(menu.focus.current, Some(menu_id("media")), "stable idle Media row");
                        selected
                    };
                    assert_eq!(frame(&[(Press::A, false)], vec![egui::Event::PointerMoved(old_pos), button(true)]), None);
                    assert_eq!(frame(&[(Press::A, false)], vec![button(false)]), None);
                    assert_eq!(frame(&[], vec![]), None);
                    assert_eq!(frame(&[], vec![]), None);
                    assert_eq!(frame(&[(Press::A, false)], vec![]), Some(MainMenuTarget::Media));
                    drop(frame);
                    assert!(menu.focus.exists(menu_id("media")));
                    let rect = menu.focus.focused().unwrap().0;
                    assert!(screen.contains(rect.min) && screen.contains(rect.max), "visible Media after reflow");
                }
            });
        }
    }

    #[test]
    fn w52_held_keyboard_a_cannot_select_after_an_open_drawer_changes_stage() {
        use egui::{Event, Key, Modifiers};
        use steam_ui::main_menu::{MainMenuScope, MainMenuTarget};

        for (scale, key) in [(1.42, Key::Enter), (1.50, Key::Space)] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0));
            let running = w26_menu_model(Some(42));
            let idle = w26_menu_model(None);
            let old = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
            let next = MainMenuScope { playing_revision: 4, ..old };
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.focus.current = Some(steam_ui::main_menu::running_game_item_id());
            let event = |pressed| Event::Key {
                key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
            };
            let mut frame = |model, scope, extent, events, other_press| {
                let mut picked = None;
                let mut frame_output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let mut presses: Vec<_> = crate::bigpicture::input::keyboard_root(ui.ctx(), false, false)
                        .into_iter().map(|key| (key, true)).collect();
                    if other_press { presses.push((Press::A, false)); }
                    menu.input_steam_launcher(&presses, 2.0);
                    let active = !menu.take_frame_cancellation() && menu.closing.is_none();
                    picked = menu.draw_steam_main(ui, screen, scale, extent, 2.0, active,
                        true, model, None, None, None, scope, false);
                });
                textures.finish(&mut frame_output);
                (picked, menu.focus.current)
            };
            // Press during the sliding game root, then keep holding past the
            // idle layout's first settled paint. Egui marks the later downs repeats.
            let opener = Some(steam_ui::main_menu::running_game_item_id());
            let home = Some(menu_id("home"));
            assert_eq!(frame(&running, old, 0.8, vec![event(true)], false), (None, opener));
            assert_eq!(frame(&idle, next, 1.0, vec![event(true)], false), (None, home));
            assert_eq!(frame(&idle, next, 1.0, vec![event(true)], false), (None, home));
            assert_eq!(frame(&idle, next, 1.0, vec![event(true)], true),
                (Some(MainMenuTarget::Tab(Tab::Home)), home), "a fresh pad edge is not a keyboard repeat");
            assert_eq!(frame(&idle, next, 1.0, vec![event(false)], false), (None, home));
            assert_eq!(frame(&idle, next, 1.0, vec![event(true)], false),
                (Some(MainMenuTarget::Tab(Tab::Home)), home));
        }
    }

    #[test]
    fn w52_running_menu_same_frame_a_idle_back_keeps_the_root_nonactivating() {
        use steam_ui::main_menu::{MainMenuScope, MainMenuTarget};

        for scale in [1.42, 1.50] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0));
            let mut state = client::State::default();
            state.phase = client::state::Phase::LoggedIn;
            state.steam_id = 1;
            state.launch_epoch = 2;
            state.playing = Some(42);
            state.playing_revision = 3;
            let old = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
            let next = MainMenuScope { playing_revision: 4, ..old };
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.set_view(View::RunningGame(42));
            menu.running_origin = RunningCardScope::current(&state, 42);
            let mut frame = |menu: &mut Menu, state: &client::State, scope, presses: &[(Press, bool)], focused: bool| {
                let model = w26_menu_model(state.playing);
                menu.input_steam_launcher(presses, 2.0);
                menu.retire_stale_running_card(state, true);
                if !focused { menu.blur(); }
                let active = !menu.take_frame_cancellation() && focused && menu.closing.is_none();
                let mut picked = None;
                let mut frame_output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused, ..Default::default()
                }, |ui| {
                    picked = menu.draw_steam_main(ui, screen, scale, 1.0, 2.0, active, true,
                        &model, None, None, None, scope, false);
                });
                textures.finish(&mut frame_output);
                picked
            };
            assert_eq!(frame(&mut menu, &state, old, &[], true), None);
            assert_eq!(frame(&mut menu, &state, old, &[(Press::A, false)], true),
                Some(MainMenuTarget::ResumeGame(42)));
            for id in ["resume-game", "controller", "running-achievements", "running-guides", "stop"] {
                assert!(menu.focus.exists(menu_id(id)), "{id} belongs only to the running pane");
            }
            menu.input_steam_launcher(&[(Press::A, false)], 2.0);
            state.playing = None;
            state.playing_revision += 1;
            assert_eq!(frame(&mut menu, &state, next, &[(Press::B, false)], true), None);
            assert_eq!(menu.view, View::Main);
            assert!(menu.closing.is_none(), "Back returns from the pane instead of closing the root");
            assert_eq!(frame(&mut menu, &state, next, &[], false), None);
            assert_eq!(frame(&mut menu, &state, next, &[(Press::A, false)], true), None);
            assert_eq!(menu.focus.current, Some(menu_id("home")));
            for id in ["resume-game", "controller", "running-achievements", "running-guides", "stop"] {
                assert!(!menu.focus.exists(menu_id(id)), "{id} was retired");
            }
            assert!(menu.focus.exists(menu_id("power")), "the idle power row is not the old game command");
            assert_eq!(frame(&mut menu, &state, next, &[(Press::A, false)], true),
                Some(MainMenuTarget::Tab(Tab::Home)));
        }
    }

    #[test]
    fn w52_running_resume_requires_single_playback_and_the_opened_launch() {
        use crate::bigpicture::Playback;
        use steam_ui::main_menu::{MainMenuTarget, build_running_game_rows};

        let app = 42;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 1;
        state.launch_epoch = 2;
        state.playing = Some(app);
        state.playing_revision = 3;
        let mut menu = Menu::new(0.0);
        menu.set_view(View::RunningGame(app));
        menu.running_origin = RunningCardScope::current(&state, app);
        let mut model = w26_menu_model(Some(app));
        let game = model.running_game.as_mut().unwrap();
        let shortcut = crate::builtin::library::RunningShortcut {
            launch_id: 8, pid: 9000, app_id: Some(app),
        };
        let single = Playback::resolve(Some(app), &[]);
        let multiple = Playback::resolve(Some(app), &[shortcut]);
        assert_eq!(single, Playback::Steam(app));
        assert_eq!(multiple, Playback::Multiple);
        for (playback, in_game, resumable) in [
            (single, true, true),
            (multiple, true, false),
            (Playback::Steam(app + 1), true, false),
            (Playback::Idle, true, false),
            (Playback::Steam(app), false, false),
        ] {
            game.in_game = in_game;
            game.can_resume = running_resume_scope(&state, playback, in_game, app).is_some();
            let rows = build_running_game_rows(game);
            let resume = rows.iter().find(|row| matches!(row.target, MainMenuTarget::ResumeGame(_)));
            assert_eq!(resume.is_some(), resumable, "{playback:?}, in_game={in_game}");
            if let Some(row) = resume {
                assert!(matches!(map_main_menu_target(row.target, &state),
                    MenuAction::ResumeRunningGame(id) if id == app));
            }
            assert!(rows.iter().any(|row| row.target == MainMenuTarget::ExitGame(app)));
            assert!(rows.iter().any(|row| row.target == MainMenuTarget::ControllerSettings(app)));
            assert_eq!(menu.admits_running_resume(&state, playback, in_game, app), resumable);
        }

        state.launching = Some(app + 1);
        assert!(!menu.admits_running_resume(&state, single, true, app));
        state.launching = None;
        state.playing_revision += 1;
        assert!(running_resume_scope(&state, single, true, app).is_some());
        assert!(!menu.admits_running_resume(&state, Playback::Steam(app), true, app));
        menu.running_origin = RunningCardScope::current(&state, app);
        assert!(menu.admits_running_resume(&state, Playback::Steam(app), true, app));
        state.launch_epoch += 1;
        assert!(!menu.admits_running_resume(&state, Playback::Steam(app), true, app));
        state.playing = Some(app + 1);
        assert!(!menu.admits_running_resume(&state, Playback::Steam(app + 1), true, app));
    }

    #[test]
    fn w26_menu_consumes_press_with_stick_even_when_deltas_cancel() {
        use steam_ui::main_menu::MainMenuTarget;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let model = w26_menu_model(None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        let mut frame = |presses: &[(Press, bool)]| {
            w26_menu_frame(&ctx, &mut textures, &mut menu, &model, Default::default(), screen, 1.5, 1.0, presses, vec![])
        };
        assert_eq!(frame(&[]), None);
        assert_eq!(frame(&[(Press::Scroll(1), false), (Press::A, false), (Press::Scroll(-1), false)]), None);
        assert_eq!(frame(&[]), None, "the old A must not replay");
        assert_eq!(frame(&[(Press::A, false)]), Some(MainMenuTarget::Tab(Tab::Home)));
        assert_eq!(frame(&[(Press::Move(Dir::Down), false), (Press::A, false)]), None);
        assert_eq!(frame(&[(Press::A, false)]), Some(MainMenuTarget::Tab(Tab::Library)));
    }

    #[test]
    fn w26_menu_right_column_refuses_full_row_while_scrolling_or_changing_session() {
        use steam_ui::main_menu::{MainMenuScope, MainMenuTarget, main_menu_item_id, running_game_item_id};

        let model = w26_menu_model(Some(440));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 400.0));
        let a = &[(Press::A, false)];
        let scope = MainMenuScope { owner: 10, login: 20, page: 30, playing_revision: 40, account: None };
        let replacement = MainMenuScope { playing_revision: 41, ..scope };
        for live in [scope, replacement] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.set_view(View::RunningGame(440));
            let mut frame = |menu: &mut Menu, scope, presses: &[(Press, bool)]| {
                w26_menu_frame(&ctx, &mut textures, menu, &model, scope, screen, 1.5, 1.0, presses, vec![])
            };

            assert_eq!(frame(&mut menu, scope, &[]), None);
            assert_eq!(frame(&mut menu, scope, a), Some(MainMenuTarget::ResumeGame(440)));
            menu.scroll.target = 45.0;
            assert_eq!(frame(&mut menu, scope, a), None, "smooth scrolling must block a still-visible row");
            menu.scroll.pos = 0.0;
            menu.scroll.target = 0.0;
            assert_eq!(frame(&mut menu, scope, &[]), None);
            if live != scope {
                assert_eq!(frame(&mut menu, live, a), None, "same AppID, replacement game launch");
            }
            assert_eq!(frame(&mut menu, live, a), Some(MainMenuTarget::ResumeGame(440)));

            assert!(menu.input(&[(Press::B, false)], 2.0) == Outcome::None);
            assert_eq!(menu.view, View::Main);
            assert_eq!(menu.focus.current, Some(running_game_item_id()), "Back input restores the provisional opener");
            // The visible Back paint checks the live launch even though its
            // selection is fenced. The same AppID need not be the same launch.
            assert_eq!(frame(&mut menu, live, &[]), None, "Back paint cannot activate a row");
            let root_focus = if live == scope { running_game_item_id() } else { main_menu_item_id("home") };
            assert_eq!(menu.focus.current, Some(root_focus), "Back paint checks the opener's owner");
            assert_eq!(frame(&mut menu, live, a), None, "right pane evidence cannot arm left");
            assert_eq!(menu.focus.current, Some(root_focus), "rejected A must not move focus");

            if live != scope {
                // The new game remains reachable via a fresh direction, not
                // by transferring the previous launch's actionable opener.
                assert_eq!(frame(&mut menu, live, &[]), None, "the rejected A must not replay");
                assert_eq!(menu.focus.current, Some(main_menu_item_id("home")));
                assert_eq!(frame(&mut menu, live, &[(Press::Move(Dir::Up), false)]), None);
            }
            assert_eq!(menu.focus.current, Some(running_game_item_id()));
            assert_eq!(frame(&mut menu, live, a), Some(MainMenuTarget::OpenRunningGame(440)));
        }
    }

    #[test]
    fn w26_menu_scroll_offscreen_a_only_reveals_without_replay() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let model = w26_menu_model(None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 360.0));
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        menu.scroll.pos = 130.0;
        menu.scroll.target = 130.0;
        menu.focus.by_pointer = true;
        assert_eq!(w26_menu_frame(&ctx, &mut textures, &mut menu, &model, Default::default(), screen, 1.5, 1.0,
            &[(Press::A, false)], vec![]), None);
        assert_eq!(menu.focus.current, Some(menu_id("home")));
        assert!(menu.scroll.target < 130.0, "the focused Home row must be revealed");
        assert!(!menu.focus.by_pointer);
        assert_eq!(w26_menu_frame(&ctx, &mut textures, &mut menu, &model, Default::default(), screen, 1.5, 1.0,
            &[], vec![]), None);
    }

    #[test]
    fn w26_menu_drag_release_is_not_selection_but_a_new_same_row_tap_is() {
        use steam_ui::main_menu::{MainMenuScope, MainMenuTarget};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let model = w26_menu_model(None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        let mut scope = MainMenuScope { owner: 10, login: 20, page: 30, playing_revision: 0, account: None };
        let mut frame = |menu: &mut Menu, scope, presses: &[(Press, bool)], events| {
            w26_menu_frame(&ctx, &mut textures, menu, &model, scope, screen, 1.0, 1.0, presses, events)
        };
        assert_eq!(frame(&mut menu, scope, &[], vec![]), None);
        let pos = menu.focus.focused().unwrap().0.center();
        let button = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&mut menu, scope, &[], vec![egui::Event::PointerMoved(pos), button(true)]), None);
        assert_eq!(frame(&mut menu, scope, &[], vec![egui::Event::PointerMoved(pos + vec2(18.0, 0.0))]), None);
        assert_eq!(frame(&mut menu, scope, &[(Press::A, false)], vec![button(false)]), None);
        // No invented neutral frame is needed after the actual drag release.
        assert_eq!(frame(&mut menu, scope, &[], vec![button(true)]), None);
        assert_eq!(frame(&mut menu, scope, &[], vec![button(false)]), Some(MainMenuTarget::Tab(Tab::Home)));
        assert_eq!(frame(&mut menu, scope, &[], vec![]), None);
        assert_eq!(frame(&mut menu, scope, &[], vec![button(true)]), None);
        scope.login += 1;
        assert_eq!(frame(&mut menu, scope, &[], vec![button(false)]), None, "old contact cannot cross login");
        assert_eq!(frame(&mut menu, scope, &[], vec![button(true)]), None);
        assert_eq!(frame(&mut menu, scope, &[], vec![button(false)]), Some(MainMenuTarget::Tab(Tab::Home)));
        assert_eq!(frame(&mut menu, scope, &[], vec![]), None, "fresh tap cannot replay");
        assert_eq!(frame(&mut menu, scope, &[], vec![button(true)]), None);
        scope.login += 1;
        assert_eq!(frame(&mut menu, scope, &[], vec![button(false)]), None);
        // The new row's passive geometry is not a previous clean A receipt.
        assert_eq!(frame(&mut menu, scope, &[(Press::A, false)], vec![]), None);
        assert_eq!(frame(&mut menu, scope, &[(Press::A, false)], vec![]), Some(MainMenuTarget::Tab(Tab::Home)));
    }

    #[test]
    fn steam_running_game_right_navigation_and_back_restore_each_focus() {
        use steam_ui::main_menu::{MainMenuModel, MainMenuRoute, MainMenuRunningGame, MainMenuTarget};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let app_id = 440;
        let model = MainMenuModel {
            active_route: MainMenuRoute::Home,
            running_game: Some(MainMenuRunningGame {
                app_id, name: "Anonymous game".into(), icon_uri: None,
                in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: false, recording: None, can_switch_windows: false,
            }),
            settings_update_pending: false,
        };
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        let mut frame = |menu: &mut Menu, input| {
            if let Some(key) = input {
                assert!(menu.input(&[(key, false)], 2.0) == Outcome::None);
            }
            let active = !menu.take_frame_cancellation() && menu.closing.is_none();
            let mut selected = None;
            let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                selected = menu.draw_steam_main(ui, screen, 1.0, 1.0, 2.0, active, true, &model, None, None, None, Default::default(), false);
            });
            textures.finish(&mut frame_output);
            selected
        };
        assert_eq!(frame(&mut menu, None), None);
        assert_eq!(menu.focus.current, Some(menu_id("home")));
        assert_eq!(frame(&mut menu, Some(Press::Move(Dir::Up))), None);
        assert_eq!(menu.focus.current, Some(steam_ui::main_menu::running_game_item_id()));
        let Some(target @ MainMenuTarget::OpenRunningGame(_)) = frame(&mut menu, Some(Press::Move(Dir::Right))) else {
            panic!("Right must activate the real running-game entry");
        };
        let mut state = client::State::default();
        state.playing = Some(app_id);
        let MenuAction::View(view) = map_main_menu_target(target, &state) else { panic!("not a view") };
        menu.set_view(view);
        assert_eq!(frame(&mut menu, None), None);
        assert_eq!(menu.view, View::RunningGame(app_id));
        assert_eq!(menu.focus.current, Some(menu_id("resume-game")));
        assert_eq!(menu.back_label(), t!("Back"));
        assert_eq!(frame(&mut menu, Some(Press::Move(Dir::Down))), None);
        assert_eq!(menu.focus.current, Some(menu_id("controller")));
        assert_eq!(frame(&mut menu, Some(Press::A)), Some(MainMenuTarget::ControllerSettings(app_id)));

        // Details is the next real focus target after Controller settings.
        assert_eq!(frame(&mut menu, Some(Press::Move(Dir::Down))), None);
        assert_eq!(menu.focus.current, Some(menu_id("game")));
        let target = frame(&mut menu, Some(Press::A)).expect("Details row selected");
        assert_eq!(target, MainMenuTarget::GameDetails(app_id));
        assert!(matches!(map_main_menu_target(target, &state), MenuAction::RunningDetails(id) if id == app_id));

        // Unavailable capabilities do not break the route down to Exit.
        for key in ["running-achievements", "running-guides", "stop"] {
            assert_eq!(frame(&mut menu, Some(Press::Move(Dir::Down))), None);
            assert_eq!(menu.focus.current, Some(menu_id(key)));
        }
        assert_eq!(menu.focus.current, Some(menu_id("stop")));
        let target = frame(&mut menu, Some(Press::A)).expect("Exit row selected");
        assert_eq!(target, MainMenuTarget::ExitGame(app_id));
        let MenuAction::View(view) = map_main_menu_target(target, &state) else { panic!("Exit must ask first") };
        menu.set_view(view);
        assert_eq!(menu.view, View::ConfirmStop(app_id));
        assert!(menu.input(&[(Press::B, false)], 2.0) == Outcome::None);
        assert_eq!(menu.view, View::RunningGame(app_id));
        assert_eq!(menu.focus.current, Some(menu_id("stop")));
        assert!(menu.closing.is_none());

        // The next Back belongs to a newly drawn parent, not the old review.
        assert_eq!(frame(&mut menu, None), None);
        assert_eq!(frame(&mut menu, Some(Press::B)), None);
        assert_eq!(menu.view, View::Main);
        assert_eq!(menu.focus.current, Some(steam_ui::main_menu::running_game_item_id()));
        assert!(menu.closing.is_none());
        assert_eq!(menu.back_label(), t!("Close"));
        assert!(menu.input(&[(Press::B, false)], 3.0) == Outcome::None);
        assert_eq!(menu.closing, Some(3.0));
    }

    #[test]
    fn w52_running_back_retires_split_edges_until_the_parent_draws() {
        use steam_ui::main_menu::{ShortcutRunningIdentity, running_game_item_id, running_shortcut_item_id};
        let app = 42;
        let shortcut = ShortcutRunningIdentity { owner: 1, login: 2, key: Id::new("fixture-local"), serial: 3 };
        let opener = Id::new("fixture-launcher-opener");
        for (view, parent, row) in [
            (View::RunningGame(app), View::Main, running_game_item_id()),
            (View::RunningShortcut(shortcut), View::Main, running_shortcut_item_id(shortcut)),
            (View::RunningNotes(app), View::RunningGame(app), menu_id("running-notes")),
            (View::RunningRecording(app), View::RunningGame(app), menu_id("running-recording")),
            (View::ConfirmStop(app), View::RunningGame(app), menu_id("stop")),
        ] {
            for launcher in [false, true] {
                let mut menu = Menu::new(0.0);
                menu.nav_sounds = false;
                menu.capture_parent_focus(Some(opener));
                menu.set_view(View::RunningGame(app));
                if view != menu.view { menu.set_view(view); }
                let edge = |menu: &mut Menu, press: Press, now| {
                    if launcher {
                        menu.input_steam_launcher(&[(press, false)], now);
                    } else {
                        // The actual Odin drain calls the menu once per edge
                        // and maps Guide to B before delivery.
                        let press = if press == Press::Guide { Press::B } else { press };
                        assert!(matches!(menu.input(&[(press, false)], now), Outcome::None));
                    }
                };
                edge(&mut menu, Press::B, 1.0);
                assert_eq!(menu.view, parent);
                assert_eq!(menu.focus.current, Some(row));
                for press in [Press::Guide, Press::A, Press::Move(Dir::Down), Press::B] {
                    edge(&mut menu, press, 1.0);
                }
                assert_eq!(menu.view, parent);
                assert_eq!(menu.focus.current, Some(row));
                assert!(menu.closing.is_none() && !menu.press && menu.dir.is_none());
                assert!(menu.wait_pointer_up && menu.take_frame_cancellation());
                edge(&mut menu, Press::B, 2.0);
                if parent == View::Main {
                    assert_eq!(menu.closing, Some(2.0));
                    let mut focus = None;
                    menu.restore_parent_focus(&mut focus);
                    assert_eq!(focus, Some(opener));
                } else {
                    assert_eq!(menu.view, View::Main);
                    assert_eq!(menu.focus.current, Some(running_game_item_id()));
                }
            }
        }
    }

    #[test]
    fn w52_running_left_does_not_apply_old_scrim_release_to_root() {
        use steam_ui::main_menu::{MainMenuScope, running_game_item_id};

        let app = 42;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let scope = MainMenuScope { owner: 1, login: 2, page: 3, playing_revision: 4, account: None };
        let model = w26_menu_model(Some(app));
        let outside = pos2(1248.0, 360.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: outside, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut menu = Menu::new(0.0);
            menu.nav_sounds = false;
            menu.set_view(View::RunningGame(app));
            let mut frame = |menu: &mut Menu, presses: &[(Press, bool)], events| {
                let _ = menu.input(presses, 2.0);
                let cancelled = menu.take_frame_cancellation();
                let mut picked = None;
                let mut frame_output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let (down, released) = ui.input(|i|
                        (i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary)));
                    let pointer_blocked = menu.pointer_quarantined(down, released);
                    let active = !cancelled && !pointer_blocked && menu.closing.is_none();
                    picked = menu.draw_steam_main(ui, screen, scale, 1.0, 2.0, active, true,
                        &model, None, None, None, scope, false);
                });
                textures.finish(&mut frame_output);
                picked
            };

            assert_eq!(frame(&mut menu, &[], vec![]), None);
            assert_eq!(frame(&mut menu, &[], vec![egui::Event::PointerMoved(outside), button(true)]), None);
            assert_eq!(frame(&mut menu, &[(Press::Move(Dir::Left), false), (Press::A, false)],
                vec![button(false)]), None);
            assert_eq!(menu.view, View::Main);
            assert_eq!(menu.focus.current, Some(running_game_item_id()));
            assert!(menu.closing.is_none(), "Left must only return one level at scale {scale}");

            // The cancelled transition paints the new parent. A fresh
            // contact on its own scrim is allowed to close it normally.
            assert_eq!(frame(&mut menu, &[], vec![]), None);
            assert_eq!(frame(&mut menu, &[], vec![button(true)]), None);
            assert_eq!(frame(&mut menu, &[], vec![button(false)]), None);
            assert_eq!(menu.closing, Some(2.0), "fresh scrim click at scale {scale}");
        }
    }

    #[test]
    fn m42b_native_guide_shared_footer_replays_touch_once_for_current_menu_and_mapping() {
        use super::super::{PictureSurface, nav_sound::PlaybackPolicy, steam_skin_switch::ActiveSkin};
        use steam_ui::{chrome, glyphs::PromptPresentation, main_menu::{MainMenuScope, MainMenuTarget, running_game_item_id}};
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let scope = MainMenuScope { owner: 7, login: 2, page: 1, playing_revision: 4, account: None };
        let model = w26_menu_model(Some(42));
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                for s in [1.0, 1.5] {
                    let ctx = egui::Context::default();
                    ctx.enable_accesskit();
                    ui::install_fonts(&ctx);
                    let mut textures = FrameTextures::default();
                    let mut bp = BigPicture::default();
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    bp.active = true;
                    bp.surface = PictureSurface::Drawer;
                    bp.menu = Some(Menu::new(0.0));
                    let host = Id::new("offline-native-guide");
                    let pad = |family, swap| PromptPresentation::capture(true, true, || (family, swap));
                    let odin = pad(None, false);
                    let ps = pad(Some(paint::GlyphFamily::PlayStation), true);
                    let xbox = pad(Some(paint::GlyphFamily::Xbox), false);
                    let edge = |p, down| vec![egui::Event::PointerMoved(p), egui::Event::PointerButton {
                        pos:p, button:egui::PointerButton::Primary, pressed:down, modifiers:egui::Modifiers::NONE,
                    }];
                    let mut frame = |bp:&mut BigPicture, events, host:Option<Id>, presentation, name:&str| {
                        let mut used = false;
                        let mut picked = None;
                        let mut false_controller_witness = false;
                        let mut band = 0.0;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), focused:true,
                            events, ..Default::default() }, |ui| {
                            used |= chrome::drain_native_guide_footer(bp,ui,host,presentation,2.0,PlaybackPolicy::SILENT);
                            let menu = bp.menu.as_mut().unwrap();
                            let cancelled = menu.take_frame_cancellation();
                            let (down, released) = ui.input(|i|(i.pointer.primary_down(),i.pointer.primary_released()));
                            let active = !menu.pointer_quarantined(down,released) && !cancelled && menu.closing.is_none();
                            menu.native_footer_ready=active;
                            let target=menu.draw_steam_main(ui,screen,s,1.0,2.0,active,true,&model,None,None,None,scope,false);
                            if used && target.is_some() { false_controller_witness |= menu.focus.lens_controller_owned(ui.ctx()); }
                            if target.is_some() { picked=target; }
                            band = chrome::draw_native_guide_footer(bp,ui,s,screen,s,host,presentation,None);
                        });
                        textures.finish(&mut out);
                        assert!(!false_controller_witness, "touch is not a controller witness");
                        assert_eq!(screen.bottom()-band,steam_ui::main_menu::compute_main_menu_bounds(screen,s,true).bottom());
                        assert!(bp.pointer_hint.is_none() && bp.queued.is_empty(), "native touch never becomes ROOT/pad input");
                        let nodes=&out.platform_output.accesskit_update.as_ref().unwrap().nodes;
                        let slot=nodes.iter().filter(|(_,n)| n.role()==egui::Role::Button && n.label()==Some(name))
                            .filter_map(|(_,n)|n.bounds()).find(|r|r.y0 >= f64::from(screen.bottom()-band)-0.01);
                        (used, picked, slot.map(|r|pos2(((r.x0+r.x1)*0.5) as f32,((r.y0+r.y1)*0.5) as f32)))
                    };
                    let select=t!("Select"); let back=t!("Back");
                    frame(&mut bp,vec![],Some(host),odin,select);
                    bp.menu.as_mut().unwrap().focus.current=Some(running_game_item_id());
                    frame(&mut bp,vec![],Some(host),odin,select);
                    let (_,_,button)=frame(&mut bp,vec![],Some(host),odin,select);
                    let button=button.expect("rendered Select");
                    frame(&mut bp,edge(button,true),Some(host),odin,select);
                    frame(&mut bp,edge(button,false),Some(host),ps,select);
                    assert!(!frame(&mut bp,vec![],Some(host),ps,select).0, "old Odin down cannot be spent as PS swapped");
                    let select_at=frame(&mut bp,vec![],Some(host),ps,select).2.unwrap();
                    frame(&mut bp,edge(select_at,true),Some(host),ps,select);
                    frame(&mut bp,edge(pos2(1.0,1.0),false),Some(host),ps,select);
                    assert!(!frame(&mut bp,vec![],Some(host),ps,select).0, "drag outside must cancel");
                    let select_at=frame(&mut bp,vec![],Some(host),ps,select).2.unwrap();
                    frame(&mut bp,edge(select_at,true),Some(host),ps,select);
                    frame(&mut bp,edge(select_at,false),Some(host),ps,select);
                    let (used,picked,_) = frame(&mut bp,vec![],Some(host),ps,select);
                    assert!(used);
                    assert_eq!(picked,Some(MainMenuTarget::OpenRunningGame(42)));
                    bp.menu.as_mut().unwrap().set_view(View::RunningGame(42));
                    let (used,picked,button)=frame(&mut bp,vec![],Some(host),xbox,back);
                    assert!(!used && picked.is_none());
                    let button=button.expect("rendered Back");
                    frame(&mut bp,edge(button,true),Some(host),xbox,back);
                    frame(&mut bp,edge(button,false),Some(host),xbox,back);
                    assert!(frame(&mut bp,vec![],Some(host),xbox,back).0);
                    assert_eq!(bp.menu.as_ref().unwrap().view,View::Main);
                    assert!(!frame(&mut bp,vec![],Some(host),xbox,t!("Close")).0);
                    assert!(bp.menu.as_ref().unwrap().closing.is_none(), "nested Back must not close root");
                    let close=frame(&mut bp,vec![],Some(host),xbox,t!("Close")).2.unwrap();
                    frame(&mut bp,edge(close,true),Some(host),xbox,t!("Close"));
                    frame(&mut bp,vec![],None,xbox,t!("Close"));
                    bp.menu=Some(Menu::new(4.0));
                    let host2=host.with("reopen");
                    frame(&mut bp,edge(close,false),Some(host2),xbox,t!("Close"));
                    assert!(!frame(&mut bp,vec![],Some(host2),xbox,t!("Close")).0);
                    assert!(bp.menu.as_ref().unwrap().closing.is_none());
                }
            });
        }
    }

    #[test]
    fn m42b_native_guide_footer_refuses_dangerous_select_and_old_menu_owner() {
        use super::super::nav_sound::PlaybackPolicy;
        let mut menu = Menu::new(0.0);
        menu.nav_sounds = false;
        menu.native_footer_ready=true;
        let root = menu.native_guide_footer_scope().unwrap();
        menu.set_view(View::ConfirmStop(42));
        menu.native_footer_ready=true;
        menu.focus.current = Some(Id::new("untrusted-confirm"));
        let review = menu.native_guide_footer_scope().unwrap();
        assert_ne!(root, review);
        assert!(!menu.input_native_guide_footer(root, Press::B, 2.0, PlaybackPolicy::SILENT));
        assert!(!menu.input_native_guide_footer(review, Press::A, 2.0, PlaybackPolicy::SILENT));
        assert!(menu.native_footer_select.is_none() && !menu.press && !menu.key_requested);
        assert_eq!(menu.view,View::ConfirmStop(42));
    }

    #[test]
    fn steam_running_game_footer_paints_pad_select_and_back_on_nested_layers() {
        use super::super::steam_ui::glyphs::SteamGlyph;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let footer = Rect::from_min_max(pos2(0.0, 680.0), screen.max);
        let mut menu = Menu::new(0.0);
        let family = paint::GlyphFamily::SteamDeck;
        for view in [View::RunningGame(440), View::ConfirmStop(440)] {
            menu.set_view(view);
            let hints = menu.running_game_footer_hints();
            let prompts = hints.each_ref().map(|(press, label)| steam_ui::chrome::FooterPrompt {
                glyph: SteamGlyph::from_press(*press, family), label,
                align_left: false, flashed: false, hint_index: if *press == Press::B { 1 } else { 0 },
            });
            assert_eq!(prompts[0].glyph, SteamGlyph::FaceConfirm);
            assert_eq!(prompts[1].glyph, SteamGlyph::FaceBack);
            assert_eq!((prompts[0].label, prompts[1].label), (t!("Select"), t!("Back")));
            let mut hit_rects = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                hit_rects = steam_ui::chrome::paint_footer_chrome(
                    ui.painter(), footer, &prompts, family, 1.0, false,
                );
            });
            textures.finish(&mut out);
            assert_eq!(hit_rects.len(), 2);
            assert!(hit_rects.iter().all(|(_, rect)| rect.is_positive() && footer.contains(rect.center())));
            assert!(!out.shapes.is_empty());
        }
    }

    #[test]
    fn steam_left_menu_clears_40px_chrome_bars_and_has_8_idle_items_with_zero_exit_footer() {
        let model = steam_ui::main_menu::MainMenuModel {
            active_route: steam_ui::main_menu::MainMenuRoute::Home,
            running_game: None,
            settings_update_pending: true,
        };
        let rows = steam_ui::main_menu::build_idle_menu_rows(&model);
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|r| r.id != menu_id("leave") && r.id != menu_id("user-header")));

        for (screen_size, s) in [
            (vec2(1280.0, 720.0), 0.67_f32),
            (vec2(1280.0, 720.0), 1.0_f32),
            (vec2(1920.0, 1080.0), 1.5_f32),
        ] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), screen_size);
            let launcher = steam_ui::main_menu::compute_main_menu_layout(screen, s, false);
            assert!((launcher.bounds.top() - 40.0 * s).abs() < 0.01);
            let ingame = steam_ui::main_menu::compute_main_menu_layout(screen, s, true);
            assert!((ingame.bounds.top() - 0.0).abs() < 0.01);
            assert!((screen.bottom() - ingame.bounds.bottom() - 40.0 * s).abs() < 0.01);
        }
    }

    #[test]
    fn tb0c_left_menu_ordinary_launcher_chrome_gates_only_active_main_and_running_views() {
        let mut menu = Menu::new(0.0);
        assert!(menu.ordinary_launcher_chrome());
        menu.set_view(View::RunningGame(570));
        assert!(menu.ordinary_launcher_chrome());
        for view in [
            View::Power,
            View::SystemPower,
            View::ConfirmQuit,
            View::ConfirmSignOut,
            View::ConfirmStop(570),
            View::ConfirmDesktop,
            View::ConfirmLeave { from_power: true },
            View::ConfirmSystem(PowerAction::Sleep),
        ] {
            menu.set_view(view);
            assert!(!menu.ordinary_launcher_chrome(), "protected view {view:?} must not claim drawer chrome");
        }
        menu.set_view(View::Main);
        assert!(menu.ordinary_launcher_chrome());
        menu.closing = Some(1.0);
        assert!(!menu.ordinary_launcher_chrome(), "closing menu must drop drawer chrome");
    }

    #[test]
    fn ui_w07_power_footer_guide_is_list_only_and_not_closing() {
        let mut menu = Menu::new(0.0);
        assert!(!menu.power_footer_guide_active());
        menu.set_view(View::Power);
        assert!(menu.power_footer_guide_active());
        menu.closing = Some(1.0);
        assert!(!menu.power_footer_guide_active());
        menu.closing = None;
        for view in [View::SystemPower, View::ConfirmQuit, View::ConfirmDesktop,
            View::ConfirmSystem(PowerAction::Restart), View::RunningGame(42)]
        {
            menu.set_view(view);
            assert!(!menu.power_footer_guide_active());
        }
    }

    #[test]
    fn w11_native_confirm_binds_physical_edge_drawer_game_and_time() {
        // Keep both the ticketless native Back and the explicit demo Stop path.
        for account in ["exit-fixture", "demo"] { check_native_stop_edge_identity(account); }
    }

    fn check_native_stop_edge_identity(account: &str) {
        use std::time::{Duration, Instant};
        let mut state = client::State::default();
        state.account = account.into();
        state.steam_id = 17; state.playing = Some(42); state.playing_revision = 9;
        let start = Instant::now();
        let open = || {
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmStop(42));
            let (review, _) = review_snapshot(m.view, &state, &PowerStatus::default());
            m.review(&review, true);
            seed_stop_route(&mut m, &state);
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            focus_drawn_stop_action(&mut m, &state, &ctx, &mut textures);
            m
        };
        for presented in [None, Some(1)] {
            let mut m = open();
            let review = m.stop_review.as_mut().unwrap();
            review.presented = presented;
            assert!(!m.native_pad_edge(true, Some(start), start, 5, 17, 42, 9));
            let review = m.stop_review.as_mut().unwrap();
            review.observe(Some(review.scope), 2, 0.55, false, true);
            review.observe(Some(review.scope), 3, 0.60, true, true);
            assert_eq!(review.presented, Some(3));
            let release = start + Duration::from_millis(150);
            assert!(!m.native_pad_edge(false, Some(start), release, 5, 17, 42, 9));
            assert!(!m.native_pad_edge(true, Some(release), release, 5, 17, 42, 9));
            assert!(m.native_pad_edge(false, Some(release), release + Duration::from_millis(50), 5, 17, 42, 9));
        }
        for (ms, allow) in [(500, true), (650, true), (651, false), (800, false)] {
            let mut m = open();
            assert!(m.native_pad_blocks_press());
            assert!(!m.native_pad_edge(true, Some(start), start, 5, 17, 42, 9));
            assert_eq!(m.native_pad_edge(false, Some(start), start+Duration::from_millis(ms), 5, 17, 42, 9), allow);
            assert!(!m.native_pad_edge(false, Some(start), start+Duration::from_millis(ms), 5, 17, 42, 9));
        }
        for (drawer, owner, app, rev) in [(6,17,42,9),(5,18,42,9),(5,17,43,9),(5,17,42,10)] {
            let mut m = open();
            m.native_pad_edge(true, Some(start), start, 5,17,42,9);
            assert!(!m.native_pad_edge(false, Some(start), start+Duration::from_millis(50), drawer,owner,app,rev));
        }
        let mut m = open();
        m.native_pad_edge(true, Some(start), start, 5,17,42,9);
        m.native_pad_edge(true, Some(start), start, 5,17,42,9); // repeated down poisons
        assert!(!m.native_pad_edge(false, Some(start), start+Duration::from_millis(50),5,17,42,9));
        m.native_pad_edge(true, Some(start), start, 5,17,42,9);
        m.cancel_native_pad();
        assert!(!m.native_pad_edge(false, Some(start), start+Duration::from_millis(50),5,17,42,9));
        m.native_pad_edge(true, Some(start), start, 5,17,42,9);
        m.focus.current = Some(menu_id("cancel"));
        assert!(!m.native_pad_edge(false, Some(start), start+Duration::from_millis(50),5,17,42,9));
    }

    #[test]
    fn w10_lifecycle_modal_rejects_same_app_relaunch_and_restores_its_own_opener() {
        for restart in [false, true] {
            let view = View::ConfirmClient { restart };
            let mut state = client::State::default();
            state.steam_id = 17; state.playing_revision = 9;
            let (initial, _) = review_snapshot(view, &state, &PowerStatus::default());
            let mut menu = Menu::new(0.0);
            menu.set_view(View::Power);
            menu.open_action_view(view, true);
            assert_eq!(menu.focus.current, Some(menu_id("cancel")));
            assert!(!menu.review(&initial, false));
            assert!(menu.review(&initial, false));
            let mut changed = initial.clone();
            changed.playing_revision += 1;
            assert!(!menu.review(&changed, false));
            assert_eq!(menu.view, View::Power);
            assert_eq!(menu.focus.current, Some(menu_id(if restart { "restart-steam" } else { "quit-client" })));
            assert!(matches!(client_confirmation(restart).3, MenuAction::ClientLifecycle(kind) if kind == restart));
        }
    }

    #[test]
    fn w10_local_notes_discard_and_identity_do_not_require_capture_or_real_notes() {
        let mut menu = Menu::new(0.0);
        menu.set_view(View::RunningNotes(42));
        let editor = RunningNotesEditor { owner: 11, app_id: 42, generation: 5, launch_epoch: 7,
            doc: Some(local::notes::GameNotes::empty(11, 42)), note_id: None,
            title: "draft".into(), body: String::new(), message: None, button: 0, discard_review: false };
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 11; state.playing = Some(42); state.playing_revision = 5; state.launch_epoch = 7;
        assert!(editor.matches(&state));
        state.launch_epoch = 8; assert!(!editor.matches(&state), "same owner/app/revision cannot inherit a retired login");
        state.launch_epoch = 0; assert!(!editor.matches(&state));
        state.launch_epoch = 7; state.launching = Some(42); assert!(!editor.matches(&state));
        state.launching = None; assert!(editor.matches(&state));
        state.playing_revision += 1; assert!(!editor.matches(&state));
        state.playing_revision = 5; state.steam_id = 9; assert!(!editor.matches(&state));
        menu.running_notes = Some(editor);
        assert!(menu.leave_to_parent());
        assert!(menu.running_notes.as_ref().unwrap().discard_review);
        assert_eq!(menu.view, View::RunningNotes(42));
        assert!(menu.leave_to_parent());
        assert!(!menu.running_notes.as_ref().unwrap().discard_review);
        menu.set_view(View::Main);
        assert!(menu.running_notes.is_none());
    }

    #[test]
    fn ui_w07_client_intents_never_reinterpret_missing_managed_authority() {
        use steam_ui::modals::PowerModalItemAction::*;
        for in_game in [false, true] {
            for intent in [QuitClient, RestartClient, Back] {
                assert!(!steam_power_row_permitted(intent, in_game));
                assert!(!steam_power_row_permitted(intent, in_game));
            }
        }
        let other = [ConfirmSystem(PowerAction::Restart), SwitchToDesktop,
            ChangeAccount, ExitBigPicture];
        for intent in other {
            assert!(steam_power_row_permitted(intent, false));
            assert!(!steam_power_row_permitted(intent, true));
        }
        assert!(!steam_power_row_permitted(ReturnToGame, false));
        assert!(steam_power_row_permitted(ReturnToGame, true));
    }

    #[test]
    fn w91_b8_power_overlay_uses_142x_launcher_metrics_and_preserves_accessibility_fallbacks() {
        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let legacy_drawer = Rect::from_min_max(full.min, pos2(1920.0, 1003.0));
        // Standard launcher at 1920x1080 locks both page_scale and picture_scale to 1.42x
        // and snaps the bottom edge above the unified 59px footer.
        let (overlay_screen, overlay_scale, overlay_pic) = steam_launcher_overlay_layout(
            full, legacy_drawer, 1.7665, 1.90, 1.0, true,
        );
        assert!((overlay_scale - 1.42).abs() < 1e-4);
        assert!((overlay_pic - 1.42).abs() < 1e-4);
        assert!((overlay_screen.bottom() - (1080.0 - 41.5 * 1.42)).abs() < 0.2);

        // Rendering the SteamOS Power modal at calibrated 1.42x produces exact SteamOS
        // geometry (397.6px list width, 68.16px row height, 2.84px group gap, 0px radius)
        // with zero power dispatch on idle frame.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let model = steam_ui::modals::PowerModalModel {
            in_game: false,
            power_supported: true,
            sleep_available: true,
            shutdown_available: true,
            restart_available: true,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
            desktop_switch_available: true, status_notes: Vec::new(),
        };
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(full), ..Default::default() },
            |ui| {
                focus.begin_drawer(ui, None, false, |_| false, false);
                let (intent, dismissed) = steam_ui::modals::draw_power_modal(
                    ui, &mut focus, &mut scroll, overlay_screen, overlay_scale, overlay_pic,
                    1.0, 0.0, true, &model,
                );
                assert_eq!(intent, None);
                assert!(!dismissed);
                let sleep_rect = ui.ctx().read_response(power_row_id(PowerAction::Sleep)).unwrap().rect;
                let restart_rect = ui.ctx().read_response(power_row_id(PowerAction::Restart)).unwrap().rect;
                let signout_rect = ui.ctx().read_response(menu_id("signout")).unwrap().rect;
                assert!((sleep_rect.width() - 280.0 * 1.42).abs() < 0.1);
                assert!((sleep_rect.height() - 48.0 * 1.42).abs() < 0.1);
                assert!((signout_rect.top() - restart_rect.bottom() - 2.0 * 1.42).abs() < 0.1);
            },
        );
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.corner_radius == egui::CornerRadius::ZERO
                && (r.rect.width() - 280.0 * 1.42).abs() < 0.1)));

        // Non-standard (in-game / high-contrast / custom text scale) preserves caller inputs unchanged.
        let (fallback_screen, fallback_s, fallback_pic) = steam_launcher_overlay_layout(
            full, legacy_drawer, 1.7665, 1.90, 1.0, false,
        );
        assert_eq!(fallback_screen, legacy_drawer);
        assert!((fallback_s - 1.7665).abs() < 1e-4);
        assert!((fallback_pic - 1.90).abs() < 1e-4);
    }
}


#[cfg(test)]
#[test]
fn detail_stop_requires_later_visible_neutral_frame_and_exact_instance() {
    let scope = StopScope { owner: 8, login: 2, instance: 6, app: 42,
        playing_revision: 7, visit: 10, page: 5 };
    let mut review = StopReview { scope, route: GameStopReview::Legacy, from_detail: true, force_quit: None, opened: 0.0,
        opened_frame: 10, presented: None };
    review.observe(Some(scope), 11, 0.6, true, false);
    assert!(!review.fresh(Some(scope), 12));
    review.observe(Some(scope), 12, 0.7, true, true);
    assert!(!review.fresh(Some(scope), 12));
    assert!(review.fresh(Some(scope), 13));
    for wrong in [
        StopScope { owner: 9, ..scope }, StopScope { login: 3, ..scope },
        StopScope { instance: 7, ..scope }, StopScope { visit: 11, ..scope },
    ] {
        assert!(!review.fresh(Some(wrong), 13));
    }
    review.observe(Some(scope), 13, 0.8, false, true);
    assert!(!review.fresh(Some(scope), 14));
}

#[cfg(test)]
#[test]
fn detail_stop_b_preempts_a_without_dispatch() {
    let mut menu = Menu::new(1.0);
    menu.set_view(View::ConfirmStop(42));
    let scope = StopScope { owner: 8, login: 2, instance: 6, app: 42,
        playing_revision: 7, visit: 10, page: 5 };
    menu.stop_review = Some(StopReview { scope, route: GameStopReview::Legacy, from_detail: true, force_quit: None, opened: 1.0,
        opened_frame: 10, presented: Some(12) });
    menu.focus.current = Some(Id::unique(("bp-stop", 42)));
    assert!(matches!(menu.input(&[(Press::A, false), (Press::B, false)], 2.0), Outcome::None));
    assert!(menu.closing.is_some() && menu.stop_review.is_none() && !menu.press);
}

#[cfg(test)]
#[test]
fn w24_force_quit_review_requires_matching_release_later_visible_and_fresh_confirm() {
    use super::input::ForceQuitTicket;
    let mut bp = BigPicture { active: true, ..Default::default() };
    let scope = StopScope { owner: 8, login: 2, instance: 6, app: 42,
        playing_revision: 7, visit: bp.page_focus_epoch, page: bp.page_since.to_bits() };
    let ticket = ForceQuitTicket::fixture(9, 1);
    let other = ForceQuitTicket::fixture(9, 2);
    bp.force_quit = Some(ForceQuitAdmission { ticket, scope, released: false, opened: true });
    let mut menu = Menu::new(0.0);
    let origin = Id::unique("force-quit-original-row");
    menu.capture_parent_focus(Some(origin));
    menu.set_view(View::ConfirmStop(42));
    menu.stop_review = Some(StopReview { scope, route: GameStopReview::Legacy, from_detail: false, force_quit: Some(ticket),
        opened: 0.0, opened_frame: 10, presented: None });
    menu.focus.current = menu.view.confirm_id();
    menu.wait_pointer_up = true;
    let mut state = client::State::default();
    state.steam_id = 8;
    state.playing = Some(42);
    state.playing_revision = 7;
    let review_state = review_snapshot(menu.view, &state, &PowerStatus::default()).0;
    menu.reviewed = Some(review_state);
    bp.force_quit.as_mut().unwrap().release(other);
    let review = menu.stop_review.as_mut().unwrap();
    assert!(!review.source_neutral(&bp));
    review.observe(Some(scope), 11, 1.0, true, review.source_neutral(&bp));
    assert!(!review.fresh(Some(scope), 12));
    assert!(menu.capture_pad(Press::A));
    assert!(!menu.release_pad(Some(std::time::Duration::from_millis(10))));
    assert!(menu.pointer_quarantined(false, true)); // stale touch release
    bp.force_quit.as_mut().unwrap().release(ticket);
    assert!(!menu.pointer_quarantined(false, false));
    let review = menu.stop_review.as_mut().unwrap();
    assert!(review.source_neutral(&bp));
    review.observe(Some(scope), 12, 1.1, true, review.source_neutral(&bp));
    assert!(!review.fresh(Some(scope), 12));
    assert!(review.fresh(Some(scope), 13));
    assert!(!review.fresh(Some(StopScope { instance: 8, ..scope }), 13));
    let _ = menu.input(&[(Press::A, false)], 1.2);
    assert!(!menu.press); // naked/queued A is not a fresh producer release
    assert!(menu.capture_pad(Press::A));
    assert!(menu.release_pad(Some(std::time::Duration::from_millis(25))));
    let _ = menu.input(&[(Press::A, false)], 1.3);
    assert!(menu.press);
    let _ = menu.input(&[(Press::A, false), (Press::B, false)], 1.4);
    assert!(menu.closing.is_some() && menu.stop_review.is_none() && !menu.press);
    let mut restored = None;
    menu.restore_parent_focus(&mut restored);
    assert_eq!(restored, Some(origin));
}

#[cfg(test)]
mod w16_menu_contract_tests{
    use super::*;
    #[test]
    fn w16_settings_power_source_same_visit_once_and_return(){
        let origin=Id::unique("power-settings-row");
        let source=(9,7,Some(origin),12,1.0f64.to_bits());
        let mut m=Menu::new(1.0);m.nav_sounds=false;
        assert!(!m.admit_settings_power(source,10,12,3,7,true));
        assert!(!m.admit_settings_power(source,9,13,3,7,true));
        assert!(!m.admit_settings_power(source,9,12,3,9,true));
        assert!(m.admit_settings_power(source,9,12,3,8,true));
        assert_eq!(m.view,View::Power);
        assert!(!m.settings_power_origin.unwrap().current(9,12,4,1.0,true));
        assert!(!m.admit_settings_power(source,9,12,3,8,true));
        assert!(m.leave_to_parent());assert!(m.closing.is_some());
        let mut focus=None;m.restore_parent_focus(&mut focus);assert_eq!(focus,Some(origin));
    }
    #[test]
    fn w16_expired_power_review_returns_safe_cancel_and_clears_edges(){
        let mut m=Menu::new(1.0);m.nav_sounds=false;
        m.open_action_view(View::Power,true);
        m.open_action_view(View::ConfirmSystem(PowerAction::Sleep),true);
        m.press=true;m.pad_target=Some(power_row_id(PowerAction::Sleep));
        m.retire_power_review();
        assert_eq!(m.view,View::Power);assert_eq!(m.focus.current,Some(menu_id("power-cancel")));
        assert!(m.cancelled&&m.wait_pointer_up&&!m.press&&m.pad_target.is_none());
    }
    #[test]
    fn w16_menu_motion_combines_reduced_and_instant_flags(){
        let ctx=egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx,false);assert!(!menu_motion_immediate(&ctx,false));
        assert!(menu_motion_immediate(&ctx,true));
        paint::set_reduced_motion_ctx(&ctx,true);assert!(menu_motion_immediate(&ctx,false));
        assert_eq!(drawer_position(1.0,0.9,None,OPEN_SECS,menu_motion_immediate(&ctx,false)),Some((1.0,false)));
        assert_eq!(drawer_position(1.0,0.9,Some(1.0),OPEN_SECS,menu_motion_immediate(&ctx,false)),None);
    }
}

#[cfg(test)]
#[test]
fn w19_nav_policy_menu_cancel_owns_mixed_input_without_early_confirm() {
    use super::nav_sound::{self, Cue, PlaybackPolicy};
    let allowed = PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
        system_muted: false, volume_percent: Some(60) };
    let (_, cues) = nav_sound::record_test_cues(|| {
        let mut menu = Menu::new(1.0);
        let _ = menu.input_for_frame(&[(Press::A, false), (Press::Move(Dir::Down), false)], 1.2, allowed);
        let _ = menu.input_for_frame(&[(Press::B, false), (Press::B, false)], 1.3, allowed);
        assert!(menu.closing.is_some());
        let _ = menu.input_for_frame(&[(Press::B, false)], 1.31, allowed);
        let mut muted = Menu::new(1.0);
        muted.nav_sounds = false;
        let _ = muted.input_for_frame(&[(Press::B, false)], 1.3, allowed);
        assert!(muted.closing.is_some());
    });
    assert_eq!(cues, vec![Cue::Back]);
}

#[cfg(test)]
#[test]
fn m29d_confirm_quit_review_invalidates_on_continuity_or_job_change() {
    use client::download::ExitDownloadContinuity as C;
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 7;
    state.launch_epoch = 4;
    state.downloads.insert(
        42,
        DownloadStatus {
            app_id: 42,
            phase: DownloadPhase::Downloading,
            ..Default::default()
        },
    );
    let power = PowerStatus::default();
    let (mut first, download) = review_snapshot(View::ConfirmQuit, &state, &power);
    assert_eq!(download, Some(42));
    assert_eq!(first.download_continuity, Some(crate::app::exit_download_continuity(&state)));

    let mut menu = Menu::new(0.0);
    menu.set_view(View::ConfirmQuit);
    first.download_continuity = Some(C::PersistedOrdinary);
    assert!(!menu.review(&first, false));
    assert!(menu.review(&first, false));

    // Even for the same AppId, continuity changing from PersistedOrdinary ->
    // FrozenReviewPending / FrozenAccepted / Unknown must invalidate the open
    // confirmation and snap focus back to Cancel for re-review.
    for next_continuity in [C::FrozenReviewPending, C::FrozenAccepted, C::Unknown] {
        menu.focus.current = View::ConfirmQuit.confirm_id();
        assert!(menu.capture_pad(Press::A));
        let next = Review { download_continuity: Some(next_continuity), ..first.clone() };
        assert!(!menu.review(&next, false));
        assert_eq!(menu.view, View::ConfirmQuit);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        assert!(menu.reviewed.is_none());
        assert!(!menu.release_pad(Some(std::time::Duration::from_millis(20))));
        // As in draw, consume the retired frame and wait through release.
        assert!(menu.take_frame_cancellation());
        assert!(menu.pointer_quarantined(true, false));
        assert!(menu.pointer_quarantined(false, true));
        assert!(!menu.pointer_quarantined(false, false));
        assert!(!menu.review(&next, false)); // first fresh review frame
        assert!(menu.review(&next, false));
    }

    // At activation time, even if the job identity has not changed, a new
    // continuity classification must revoke the older reviewed warning.
    let (live_review, _) = review_snapshot(View::ConfirmQuit, &state, &power);
    let previous = Review {
        download_continuity: Some(if live_review.download_continuity == Some(C::PersistedOrdinary) {
            C::FrozenReviewPending
        } else {
            C::PersistedOrdinary
        }),
        ..live_review.clone()
    };
    let mut menu = Menu::new(0.0);
    menu.set_view(View::ConfirmQuit);
    assert!(!menu.review(&previous, false));
    assert!(menu.review(&previous, false));
    menu.focus.current = View::ConfirmQuit.confirm_id();
    assert!(menu.capture_pad(Press::A));
    assert!(!menu.permits_dispatch(View::ConfirmQuit, &state, &power, false));
    assert_eq!(menu.focus.current, Some(menu_id("cancel")));
    assert!(!menu.release_pad(Some(std::time::Duration::from_millis(20))));
    assert!(menu.take_frame_cancellation());
    assert!(!menu.pointer_quarantined(false, false));

    // Swapping to another job also invalidates permits_dispatch, after a
    // fresh review and a neutral frame have reopened the action.
    assert!(!menu.review(&live_review, false));
    assert!(menu.review(&live_review, false));
    assert!(menu.permits_dispatch(View::ConfirmQuit, &state, &power, false));
    menu.focus.current = View::ConfirmQuit.confirm_id();
    assert!(menu.capture_pad(Press::A));
    state.downloads.remove(&42);
    state.downloads.insert(
        99,
        DownloadStatus {
            app_id: 99,
            phase: DownloadPhase::Preparing,
            ..Default::default()
        },
    );
    assert!(!menu.permits_dispatch(View::ConfirmQuit, &state, &power, false));
    assert_eq!(menu.focus.current, Some(menu_id("cancel")));
    assert!(!menu.release_pad(Some(std::time::Duration::from_millis(20))));
    assert!(menu.take_frame_cancellation());
    assert!(!menu.pointer_quarantined(false, false));
    menu.input(&[(Press::B, false)], 1.0);
    assert_eq!(menu.view, View::Power);
    assert!(menu.closing.is_none());
}
