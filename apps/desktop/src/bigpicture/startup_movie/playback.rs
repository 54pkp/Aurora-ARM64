//! Wrapper around the existing streaming and verified-local `video::Player`.
//! Local playback uses pinned regular descriptors verified by digest; no
//! external decoder/network is touched by the pure fixture tests.
use egui::{Align2,Color32,Context,Rect,Sense,Ui};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use tokio::runtime::Handle;
use std::time::{Duration, Instant};

static NEXT_LOCAL_TICKET: AtomicU64 = AtomicU64::new(1);

fn next_local_ticket() -> u64 {
    loop {
        let ticket = NEXT_LOCAL_TICKET.fetch_add(1, Ordering::Relaxed);
        if ticket != 0 {
            return ticket;
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum PlaybackSource {
    /// Verified locally cached owned startup movie (works offline).
    Local {
        clip: super::owned_cache::VerifiedClip,
        /// Verified online URL fallback when local decoding is unavailable.
        /// Always `None` while offline.
        remote_fallback: Option<String>,
    },
    /// Verified online Steam CDN URL (never admitted while offline).
    Remote(String),
}

impl PlaybackSource {
    pub(super) fn local_only(&self) -> bool { matches!(self, Self::Local { remote_fallback: None, .. }) }
}

// A retained texture is not evidence that the playback clock is advancing.
// Autoplay has no user-controlled pause. A stuck player must release ROOT.
#[derive(Default)]
struct PlaybackClock {
    last:Option<(Instant,f64)>,
}
impl PlaybackClock {
    fn stalled(&mut self,now:Instant,position:Option<f64>)->bool {
        let (at,high)=self.last.get_or_insert((now,-1.0));
        if let Some(value)=position.filter(|v|v.is_finite() && *v>*high) {
            *at=now;
            *high=value;
        }
        now.saturating_duration_since(*at)>=super::LOAD_LIMIT
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        self.last.map(|(last, _)| super::LOAD_LIMIT.saturating_sub(now.saturating_duration_since(last)))
    }
}

/// Only a submitted cover may open this attempt's audio output. Keep the
/// historical receipt separate from whether the current paint was visible.
#[derive(Default)]
struct CoverOutput { ever_painted: bool }
impl CoverOutput {
    fn submit(&mut self, painted: bool, system_muted: bool, set_muted: impl FnOnce(bool)) {
        self.ever_painted |= painted;
        set_muted(system_muted || !painted);
    }
}

fn startup_options() -> video::Options {
    // The decoder and its independent audio worker can run immediately.
    video::Options { autoplay: true, muted: true, looping: false, ..Default::default() }
}

// The common player reports admission refusal with a static error string.
// Only that result is retryable; decoder/asset failures keep their old path.
enum LocalOpenFailure {
    Draining,
    Failed,
}

impl LocalOpenFailure {
    fn from_player(message: &str) -> Self {
        if message == "Local player is still stopping" {
            Self::Draining
        } else {
            Self::Failed
        }
    }
}

enum LocalState {
    None,
    Active {
        lease: video::LocalPlayback,
        allowed: Arc<AtomicBool>,
        started_play: bool,
    },
}

pub(super) enum Progress {Waiting,Playing,Ended,Failed}
pub(super) struct Movie {
    probe:Option<Receiver<bool>>,
    probe_started: bool,
    player:Option<video::Player>,
    local: LocalState,
    // Only a genuine local open/decoder error rejects the pinned source.
    // A revoked visibility lease, skip, timeout, and remote error do not.
    rejected_local: bool,
    // A decoder texture alone is not proof that this cover displayed anything.
    output: CoverOutput,
    clock:PlaybackClock,
}

impl Drop for Movie {
    fn drop(&mut self) {
        self.silence();
    }
}

fn publish_probe_result(tx: SyncSender<bool>, supported: bool, wake: impl FnOnce()) {
    // An abandoned attempt must not schedule another ROOT frame.
    if tx.send(supported).is_ok() {
        wake();
    }
}

/// Called after the original owned item, login epoch and AppID checks, both
/// while selecting a candidate and immediately before opening its decoder.
pub(super) fn source(url: &str) -> Option<video::Source> {
    video::Source::steam_mp4(url)
        .or_else(|_| video::Source::steam_webm(url))
        .ok()
}

impl Movie {
    #[cfg(test)]
    pub(super) fn synthetic(presented: bool) -> Self {
        let mut movie = Self {
            probe: None,
            probe_started: true,
            player: None,
            local: LocalState::None,
            rejected_local: false,
            output: CoverOutput::default(),
            clock: PlaybackClock::default(),
        };
        if presented {
            movie.record_painted_frame(Instant::now());
        }
        movie
    }

    #[cfg(test)]
    pub(super) fn pending_fixture() -> (Self, SyncSender<bool>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut movie = Self::synthetic(false);
        movie.probe = Some(rx);
        movie.probe_started = true;
        (movie, tx)
    }

    pub(super) fn local_ready() -> Self {
        Self {
            probe: None,
            probe_started: false,
            player: None,
            local: LocalState::None,
            rejected_local: false,
            output: CoverOutput::default(),
            clock: PlaybackClock::default(),
        }
    }

    pub(super) fn take_probe(&mut self) -> Option<bool> {
        match self.probe.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) => None,
            result => {
                self.probe = None;
                Some(matches!(result, Some(Ok(true))))
            }
        }
    }

    fn spawn_probe(rt:&Handle,ctx:&Context)->Receiver<bool> {
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        let repaint=ctx.clone();
        rt.spawn_blocking(move || {
            publish_probe_result(tx, video::supported(), || {
                repaint.request_repaint_of(egui::ViewportId::ROOT);
            });
        });
        rx
    }

    pub(super) fn probe(rt:&Handle,ctx:&Context)->Self {
        Self {
            probe: Some(Self::spawn_probe(rt, ctx)),
            probe_started: true,
            player: None,
            local: LocalState::None,
            rejected_local: false,
            output: CoverOutput::default(),
            clock: PlaybackClock::default(),
        }
    }

    #[cfg(test)]
    fn record_painted_frame(&mut self, now: Instant) { self.finish_paint(true, true, now); }

    pub(super) fn has_presented_frame(&self) -> bool { self.output.ever_painted }

    pub(super) fn silence(&mut self) {
        // Retire the probe at the explicit stop boundary, not later when the
        // surrounding Attempt happens to drop. A late probe cannot wake ROOT
        // while this attempt is already being disposed.
        self.probe = None;
        if let Some(player) = self.player.as_mut() { player.set_muted(true); }
        if let LocalState::Active { lease, allowed, .. } = &self.local {
            allowed.store(false, Ordering::Release);
            lease.cancel();
        }
        // Explicit retirement and Drop use the same idempotent resource release.
        self.player = None;
        self.local = LocalState::None;
    }

    pub(super) fn rejected_local(&self) -> bool { self.rejected_local }

    pub(super) fn stall_remaining(&self, now: Instant) -> Option<Duration> {
        self.clock.remaining(now)
    }

    /// Audio follows the live cover paint, not the worker's first decoded frame.
    /// A retained texture from a previous paint is not an audible presentation.
    pub(super) fn finish_paint(&mut self, painted: bool, muted: bool, now: Instant) {
        let local_receipt = match &mut self.local {
            LocalState::None => None,
            LocalState::Active { lease, started_play, .. } => {
                let verified = painted && self.player.as_mut().is_some_and(|player| {
                    let Some(frame) = player.local_decoded_frame() else { return false; };
                    if !lease.mark_view_frame(&frame) { return false; }
                    if !*started_play {
                        player.play();
                        *started_play = true;
                    }
                    true
                });
                Some(verified)
            }
        };
        self.record_cover_submission(painted, local_receipt, muted, now);
    }

    fn record_cover_submission(&mut self, painted: bool, local_receipt: Option<bool>, muted: bool, now: Instant) {
        // A local lease/epoch may expire after texture() but before the paint
        // receipt. Geometry alone is not an authorized first frame in that case.
        let submitted = painted && local_receipt.unwrap_or(true);
        if submitted {
            self.clock.last.get_or_insert((now, -1.0));
        }
        self.output.submit(submitted, muted, |mute| {
            if let Some(player) = self.player.as_mut() { player.set_muted(mute); }
        });
    }

    fn after_local_open_failure(
        &mut self,
        error: LocalOpenFailure,
        supported: bool,
        request_retry: impl FnOnce(Duration),
    ) -> Option<Progress> {
        match error {
            LocalOpenFailure::Draining => {
                // The old worker owns the decoder until its join is done.
                // Keep this cover cold and use the caller's existing deadline;
                // neither this clip nor its remote fallback failed.
                self.rejected_local = false;
                request_retry(Duration::from_millis(100));
                Some(Progress::Waiting)
            }
            LocalOpenFailure::Failed => {
                self.rejected_local = supported;
                None
            }
        }
    }

    fn open_local_player(
        ctx: &Context,
        clip: &super::owned_cache::VerifiedClip,
    ) -> Result<(video::Player, video::LocalPlayback, Arc<AtomicBool>), LocalOpenFailure> {
        if !clip.format.local_player_supported() {
            return Err(LocalOpenFailure::Failed);
        }
        let file = clip
            .open_verified_file()
            .map_err(|_| LocalOpenFailure::Failed)?;
        let allowed = Arc::new(AtomicBool::new(true));
        let check_allowed = Arc::clone(&allowed);
        let check_clip = clip.clone();
        let ticket = next_local_ticket();
        let local_file = video::LocalFile::new(file, clip.len, ticket, move |bytes| {
            check_allowed.load(Ordering::Acquire) && check_clip.verify_bytes_digest(bytes)
        }).map_err(|_| LocalOpenFailure::Failed)?;
        match video::Player::new_local(ctx, local_file, startup_options()) {
            Ok((player, lease)) => Ok((player, lease, allowed)),
            Err(err) => {
                allowed.store(false, Ordering::Release);
                Err(LocalOpenFailure::from_player(err))
            }
        }
    }

    fn ensure_remote_player(&mut self, rt: &Handle, ctx: &Context, url: &str) -> Progress {
        if !self.probe_started {
            self.probe = Some(Self::spawn_probe(rt, ctx));
            self.probe_started = true;
            return Progress::Waiting;
        }
        match self.take_probe() {
            Some(true) => {
                let Some(source) = source(url) else {
                    return Progress::Failed;
                };
                self.player = Some(video::Player::new(rt, ctx, source, startup_options()));
                Progress::Waiting
            }
            Some(false) => Progress::Failed,
            None => Progress::Waiting,
        }
    }

    pub(super) fn advance(&mut self, rt: &Handle, ctx: &Context, target: &PlaybackSource) -> Progress {
        self.rejected_local = false;
        if self.player.is_none() {
            match target {
                PlaybackSource::Local { clip, remote_fallback } => {
                    match Self::open_local_player(ctx, clip) {
                        Ok((player, lease, allowed)) => {
                            self.probe = None;
                            self.player = Some(player);
                            self.local = LocalState::Active {
                                lease,
                                allowed,
                                started_play: false,
                            };
                        }
                        Err(error) => {
                            if let Some(progress) = self.after_local_open_failure(
                                error,
                                clip.format.local_player_supported(),
                                |delay| ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT),
                            ) {
                                return progress;
                            }
                            let Some(url) = remote_fallback.as_deref() else {
                                return Progress::Failed;
                            };
                            let step = self.ensure_remote_player(rt, ctx, url);
                            if self.player.is_none() {
                                return step;
                            }
                        }
                    }
                }
                PlaybackSource::Remote(url) => {
                    let step = self.ensure_remote_player(rt, ctx, url);
                    if self.player.is_none() {
                        return step;
                    }
                }
            }
        }
        if let LocalState::Active { lease, .. } = &self.local
            && !lease.renew_visible()
        {
            return Progress::Failed;
        }
        let p=self.player.as_mut().unwrap();
        p.poll(ctx);
        let status = p.status();
        self.rejected_local = matches!(self.local, LocalState::Active { .. })
            && matches!(status, video::Status::Failed);
        let decoded = p.texture().is_some();
        let position = (decoded && matches!(status, video::Status::Playing)).then(|| p.position());
        self.sample(status, decoded, position, Instant::now())
    }

    fn sample(&mut self, status: video::Status, decoded: bool, position: Option<f64>, now: Instant) -> Progress {
        let stalled = self.output.ever_painted && self.clock.stalled(now, position);
        match status {
            video::Status::Failed => Progress::Failed,
            // poll can mint its first texture and report EOF in the same poll.
            // The caller returns before drawing that texture, so recover as
            // an unseen movie rather than counting it as played.
            video::Status::Ended if self.output.ever_painted => Progress::Ended,
            video::Status::Ended => Progress::Failed,
            _ if stalled => Progress::Failed,
            video::Status::Playing if decoded => Progress::Playing,
            _ => Progress::Waiting,
        }
    }

    pub(super) fn texture(&self)->Option<(egui::TextureId,egui::Vec2)> {
        self.player.as_ref()?.texture()
    }
}

fn fitted(view:Rect,size:egui::Vec2)->Option<Rect> {
    if !view.is_finite() || !view.is_positive() || !size.x.is_finite() || !size.y.is_finite() || size.x<=0.0 || size.y<=0.0 {return None;}
    let factor=(view.width()/size.x).min(view.height()/size.y);
    (factor.is_finite() && factor>0.0).then(||Rect::from_center_size(view.center(),size*factor))
}

fn back_layout(p:&egui::Painter,view:Rect,scale:f32,text:String)->(Rect,std::sync::Arc<egui::Galley>) {
    let inset=(16.0*scale).min(view.width()*0.05).min(view.height()*0.05);
    let inner=view.shrink(inset);
    let padding=(12.0*scale).min(inner.width()*0.1);
    let label=p.layout(text,egui::FontId::proportional(17.0*scale),Color32::WHITE,
        (inner.width()-padding*2.0).max(1.0));
    (back_rect(inner,scale,label.size(),padding),label)
}

fn back_rect(inner:Rect,scale:f32,label:egui::Vec2,padding:f32)->Rect {
    let min_hit=super::super::paint::MIN_HIT_TARGET_PX;
    let size=egui::vec2(
        (label.x+padding*2.0).max(140.0*scale).max(min_hit).min(inner.width()),
        (label.y+12.0*scale).max(min_hit*scale).max(min_hit).min(inner.height()),
    );
    Rect::from_min_size(inner.right_bottom()-size,size)
}

pub(super) struct Cover {
    painter: egui::Painter,
    view: Rect,
    back: Rect,
    label: std::sync::Arc<egui::Galley>,
}

impl Cover {
    pub(super) fn layout(ui: &Ui, screen: Rect, scale: f32) -> Option<Self> {
        let view = screen.intersect(ui.clip_rect());
        if !view.is_finite() || !view.is_positive() {
            return None;
        }
        let painter = ui.painter().with_clip_rect(view);
        let (back, label) =
            back_layout(&painter, view, scale, format!("B / Esc  {}", i18n::t!("Back")));
        Some(Self { painter, view, back, label })
    }

    pub(super) fn skip(&self, ui: &mut Ui, attempt: Instant) -> bool {
        let back = self.back;
        let id = ui.id().with((
            "startup-movie-back",
            attempt,
            [back.min, back.max].map(|p| (p.x.to_bits(), p.y.to_bits())),
        ));
        ui.interact(back, id, Sense::click()).clicked()
    }

    pub(super) fn paint(self, scale: f32, movie: Option<(egui::TextureId, egui::Vec2)>) -> bool {
        let Self { painter: p, view, back, label } = self;
        p.rect_filled(view, 0.0, Color32::BLACK);
        let presented = if let Some((texture, size)) = movie
            && let Some(rect) = fitted(view, size)
        {
            p.image(texture, rect, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
            true
        } else {
            p.text(view.center(), Align2::CENTER_CENTER, i18n::t!("Loading…"),
                egui::FontId::proportional(22.0 * scale), Color32::WHITE);
            false
        };
        p.rect_filled(back, 4.0 * scale, Color32::from_black_alpha(180));
        let start = back.center() - label.size() * 0.5;
        p.with_clip_rect(back).galley(start, label, Color32::WHITE);
        presented
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn m48v_pointer_skip_at_terminal_deadline_retires_a_ready_probe_without_fallback() {
        use super::super::{Attempt, Cause, Choice, FrameResult, Prefs, Runtime, Scope, LOAD_LIMIT, PLAY_LIMIT};
        use std::sync::mpsc::TrySendError;

        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
        for shown in [false, true] {
            let at = Instant::now();
            let deadline = at + if shown { PLAY_LIMIT } else { LOAD_LIMIT };
            let ctx = Context::default();
            let mut pos = screen.center();
            let (mut player, probe) = Movie::pending_fixture();
            if shown { player.record_painted_frame(at); }
            let mut runtime = Runtime {
                active: Some(Attempt {
                    scope: Scope { owner: 12, epoch: 4 },
                    cause: Cause::Launch,
                    prefs: Prefs { owner: 12, id: 9, shuffle: false, resume: false },
                    at,
                    retiring: false,
                    retired_preview_origin: None,
                    preview: None,
                    selected: Some(Choice { id: 9, app_id: 10, url: "synthetic.mp4".into() }),
                    source: None,
                    player: Some(player),
                }),
                suppress_legacy: true,
                ..Default::default()
            };
            for step in 0..3 {
                let mut input = egui::RawInput {
                    screen_rect: Some(screen), focused: true,
                    time: Some(1.0 + step as f64 * 0.016), ..Default::default()
                };
                if step != 0 {
                    input.events.push(egui::Event::PointerMoved(pos));
                    input.events.push(egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed: step == 1,
                        modifiers: Default::default(),
                    });
                }
                let mut frame = ctx.run_ui(input, |ui| {
                    let cover = Cover::layout(ui, screen, 1.0).unwrap();
                    pos = cover.back.center();
                    let skip = cover.skip(ui, at);
                    if step == 2 {
                        assert!(skip, "actual release owns the movie's Back widget");
                        probe.try_send(true).unwrap();
                        assert_eq!(runtime.finish_if_due(skip, deadline), Some(FrameResult::Completed));
                    } else {
                        assert!(!skip);
                        assert_eq!(runtime.finish_if_due(skip, deadline - Duration::from_millis(1)), None);
                        cover.paint(1.0, None);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
            }
            assert!(matches!(probe.try_send(true), Err(TrySendError::Disconnected(true))));
            assert!(runtime.failed_sources.is_empty(), "skip is not a decoder failure");
            assert!(!runtime.legacy_intro(), "skip must not start the legacy intro");
            assert_eq!(runtime.finish_if_due(false, deadline), None, "terminal result emitted only once");
        }
    }

    #[test]
    fn m48v_decode_failure_and_short_eof_distinguish_submitted_pixels_and_retire_once() {
        use super::super::{Attempt, Cause, Choice, FrameResult, Prefs, Runtime, Scope};
        use std::sync::mpsc::TrySendError;

        for (shown, eof) in [(false, false), (false, true), (true, false), (true, true)] {
            let at = Instant::now();
            let (mut player, late_probe) = Movie::pending_fixture();
            if shown { player.record_painted_frame(at); }
            let mut runtime = Runtime {
                active: Some(Attempt {
                    scope: Scope { owner: 12, epoch: 4 },
                    cause: Cause::Wake,
                    prefs: Prefs { owner: 12, id: 9, shuffle: false, resume: true },
                    at,
                    retiring: false,
                    retired_preview_origin: None,
                    preview: None,
                    selected: Some(Choice { id: 9, app_id: 10, url: "synthetic.mp4".into() }),
                    source: None,
                    player: Some(player),
                }),
                suppress_legacy: true,
                ..Default::default()
            };
            let now = at + Duration::from_millis(16);
            assert_eq!(runtime.finish_if_due(false, now), None);
            let player = runtime.active.as_mut().unwrap().player.as_mut().unwrap();
            let status = if eof { video::Status::Ended } else { video::Status::Failed };
            // A decoded texture without a submitted cover must not count as playback.
            let result = match player.sample(status, eof || shown, None, now) {
                Progress::Failed => runtime.finish_failed_source(now),
                Progress::Ended => runtime.finish(false),
                _ => panic!("terminal decoder status did not retire the cover"),
            };
            assert_eq!(result, if shown { FrameResult::Completed } else { FrameResult::RestartIntro });
            assert_eq!(runtime.legacy_intro(), !shown);
            assert_eq!(runtime.failed_sources.len(), usize::from(!eof || !shown));
            assert!(matches!(late_probe.try_send(false), Err(TrySendError::Disconnected(false))));
            assert_eq!(runtime.finish_if_due(false, now), None);
        }
    }

    #[test]
    fn m49v_retired_preview_probe_cannot_reopen_cover_or_take_new_visit_focus() {
        use super::super::{Attempt, Cause, Choice, FrameResult, Prefs, Preview,
            PreviewReturn, Runtime, Scope};
        use egui::{Event, Id, Key};
        for queued_before_cancel in [false, true] {
            for supported in [false, true] {
                let at = Instant::now();
                let scope = Scope { owner: 12, epoch: 4 };
                let prefs = Prefs { owner: 12, id: 9, shuffle: false, resume: true };
                let choice = Choice { id: 17, app_id: 10, url: "synthetic.webm".into() };
                let (player, probe) = Movie::pending_fixture();
                let mut probe = Some(probe);
                let mut rt = Runtime {
                    active: Some(Attempt {
                        scope, prefs, cause: Cause::Preview(17), at, retiring: false,
                        retired_preview_origin: None,
                        preview: Some(Preview {
                            scope, visit: 8, choice: choice.clone(), prefs, frame: 1,
                        }),
                        selected: Some(choice.clone()), source: None, player: Some(player),
                    }),
                    ..Default::default()
                };
                let wakes = std::cell::Cell::new(0);
                if queued_before_cancel {
                    publish_probe_result(probe.take().unwrap(), supported, || wakes.set(wakes.get() + 1));
                    assert_eq!(wakes.get(), 1);
                }

                let ctx = Context::default();
                let mut textures = FrameTextures::default();
                let key = |key, pressed, repeat| Event::Key {
                    key, physical_key: Some(key), pressed, repeat, modifiers: Default::default(),
                };
                // Selection/settings visit changed while the old cover still owns its
                // final input frame. Retire real decoder and consume its completion
                // once, with the old origin (not the newly selected page).
                let mut closed = ctx.run_ui(egui::RawInput {
                    focused: true, events: vec![key(Key::Escape, true, false)],
                    ..Default::default()
                }, |ui| {
                    assert!(rt.owns_existing_frame(scope, prefs, Some(9)));
                    assert_eq!(rt.preview_origin(), Some((scope, 8)));
                    assert!(rt.active.as_ref().unwrap().player.is_none());
                    let origin = rt.preview_origin().unwrap();
                    assert_eq!(rt.finish_if_due(false, at), Some(FrameResult::Completed));
                    rt.preview_return = PreviewReturn::capture(ui.ctx(), origin.0, origin.1);
                    assert!(rt.preview_return.is_some());
                });
                textures.finish(&mut closed);
                let fresh_focus = Id::new("m49v-new-visit");
                let mut next_page = ctx.run_ui(egui::RawInput {
                    focused: true,
                    events: vec![key(Key::Escape, false, false), key(Key::Enter, true, false)],
                    ..Default::default()
                }, |ui| {
                    rt.filter_preview_return(ui.ctx(), Some(scope), Some(9));
                    ui.interact(ui.available_rect_before_wrap(), fresh_focus, Sense::click())
                        .request_focus();
                    assert!(ui.ctx().input(|input| input.key_pressed(Key::Enter)));
                    assert!(rt.preview_return.is_none());
                    if let Some(late) = probe.take() {
                        publish_probe_result(late, supported, || wakes.set(wakes.get() + 1));
                    }
                    assert_eq!(wakes.get(), usize::from(queued_before_cancel));
                    assert_eq!(rt.finish_if_due(false, at), None);
                    assert!(rt.active.is_none());
                    assert!(rt.failed_sources.is_empty());
                    assert!(rt.legacy_intro(), "preview retirement must not change startup preference");
                    assert!(ui.ctx().memory(|memory| memory.has_focus(fresh_focus)));
                });
                textures.finish(&mut next_page);
            }
        }
    }

    #[test]
    fn m49v_cancelled_launch_or_wake_cannot_supply_a_successor_preview_probe() {
        use super::super::{Attempt, Cause, Choice, FrameResult, Prefs, Preview, Runtime, Scope, LOAD_LIMIT};
        for cause in [Cause::Launch, Cause::Wake] {
            for supported in [false, true] {
                let at = Instant::now();
                let scope = Scope { owner: 12, epoch: 4 };
                let prefs = Prefs { owner: 12, id: 9, shuffle: false, resume: true };
                let choice = Choice { id: 9, app_id: 10, url: "synthetic.webm".into() };
                let (old, late) = Movie::pending_fixture();
                let mut rt = Runtime {
                    active: Some(Attempt {
                        scope, prefs, cause, at, retiring: false, retired_preview_origin: None,
                        preview: None, selected: Some(choice.clone()), source: None, player: Some(old),
                    }),
                    suppress_legacy: true,
                    ..Default::default()
                };
                assert_eq!(rt.finish_if_due(true, at), Some(FrameResult::Completed));
                assert!(rt.active.is_none());
                assert!(!rt.legacy_intro());
                // The exact same item may be deliberately previewed on the next
                // page; only that fresh attempt's reply may be received.
                let (fresh, fresh_probe) = Movie::pending_fixture();
                let new_at = at + Duration::from_millis(16);
                rt.active = Some(Attempt {
                    scope, prefs, cause: Cause::Preview(9), at: new_at, retiring: false,
                    retired_preview_origin: None,
                    preview: Some(Preview {
                        scope, visit: 9, choice: choice.clone(), prefs, frame: 2,
                    }),
                    selected: Some(choice), source: None, player: Some(fresh),
                });
                let wakes = std::cell::Cell::new(0);
                publish_probe_result(late, supported, || wakes.set(wakes.get() + 1));
                assert_eq!(wakes.get(), 0);
                assert_eq!(rt.finish_if_due(false, new_at + LOAD_LIMIT / 2), None);
                let active = rt.active.as_mut().unwrap();
                assert!(active.current(scope, prefs, Some(9)));
                let player = active.player.as_mut().unwrap();
                assert_eq!(player.take_probe(), None);
                assert!(!player.has_presented_frame());
                publish_probe_result(fresh_probe, true, || wakes.set(wakes.get() + 1));
                assert_eq!(wakes.get(), 1);
                assert_eq!(player.take_probe(), Some(true));
                assert_eq!(rt.finish_if_due(true, new_at + LOAD_LIMIT / 2), Some(FrameResult::Completed));
                assert_eq!(rt.finish_if_due(false, new_at + LOAD_LIMIT), None);
                assert!(rt.failed_sources.is_empty());
                assert!(!rt.legacy_intro(), "no second startup segment after explicit skip");
            }
        }
    }


    #[test]
    fn w52_movie_resume_audio_follows_current_cover_and_not_retained_pixels() {
        let options = startup_options();
        assert!(options.autoplay && options.muted && !options.looping);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
        let mut output = CoverOutput::default();
        let mut mutes = vec![];
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let tex = |width| Some((egui::TextureId::User(17), egui::vec2(width, 240.)));
        for (image, system_muted, ever) in [
            (None, false, false), (tex(0.), false, false), (tex(320.), false, true),
            (tex(320.), true, true), (None, false, true),
        ] {
            let mut last_mute = None;
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let painted = Cover::layout(ui, screen, 1.).unwrap().paint(1., image);
                output.submit(painted, system_muted, |mute| last_mute = Some(mute));
                assert_eq!(output.ever_painted, ever);
            });
            textures.finish(&mut frame);
            mutes.push(last_mute.expect("cover submitted"));
        }
        assert_eq!(mutes, [true, true, false, true, true]);
        assert!(!CoverOutput::default().ever_painted); // the replacement starts cold
    }

    #[test]
    fn w52_probe_completion_only_wakes_a_live_attempt() {
        let wakes = std::cell::Cell::new(0);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        publish_probe_result(tx, true, || wakes.set(wakes.get() + 1));
        assert_eq!(rx.try_recv(), Ok(true));
        assert_eq!(wakes.get(), 1);

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        drop(rx);
        publish_probe_result(tx, false, || wakes.set(wakes.get() + 1));
        assert_eq!(wakes.get(), 1);
    }

    #[test]
    fn w53_movie_exit_discards_old_probe_and_paint_before_same_preview_reopens() {
        let now = Instant::now();
        let wake = std::cell::Cell::new(0);
        let signal = || wake.set(wake.get() + 1);

        // A completed probe can already be queued when Back drops the old
        // cover. Neither it nor the old painted-frame receipt belongs to B.
        let (mut completed, completed_tx) = Movie::pending_fixture();
        publish_probe_result(completed_tx, true, signal);
        completed.record_painted_frame(now);
        assert!(matches!(
            completed.sample(video::Status::Ended, true, None, now),
            Progress::Ended
        ));
        drop(completed);
        let (mut failed, failure_tx) = Movie::pending_fixture();
        assert_eq!(failed.take_probe(), None);
        assert!(!failed.has_presented_frame());
        publish_probe_result(failure_tx, false, signal);
        assert_eq!(failed.take_probe(), Some(false));
        assert!(matches!(
            failed.sample(video::Status::Failed, true, None, now),
            Progress::Failed
        ));
        drop(failed);

        // Old work completing after cancel must neither wake ROOT again nor
        // supply a successful response to the replacement.
        let (cancelled, late_tx) = Movie::pending_fixture();
        drop(cancelled);
        let (mut fresh, fresh_tx) = Movie::pending_fixture();
        publish_probe_result(late_tx, true, signal);
        assert_eq!(wake.get(), 2, "a dropped preview cannot wake ROOT");
        assert_eq!(fresh.take_probe(), None);
        assert!(!fresh.rejected_local());
        assert!(matches!(
            fresh.sample(video::Status::Ended, true, None, now),
            Progress::Failed
        ));
        publish_probe_result(fresh_tx, true, signal);
        assert_eq!(wake.get(), 3);
        assert_eq!(fresh.take_probe(), Some(true));

        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let image = Some((egui::TextureId::User(17), egui::vec2(320., 240.)));
        let mut audio_gate = Vec::new();
        for (texture, expected_mute) in [(None, true), (image, false), (None, true)] {
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let painted = Cover::layout(ui, screen, 1.).unwrap().paint(1., texture);
                    fresh.output.submit(painted, false, |mute| audio_gate.push(mute));
                    assert_eq!(audio_gate.last(), Some(&expected_mute));
                },
            );
            textures.finish(&mut frame);
        }
        assert_eq!(audio_gate, [true, false, true]);
        assert!(fresh.has_presented_frame());
    }

    #[test]
    fn w51_stalled_movie_releases_cover_even_with_cached_texture() {
        let t=Instant::now();
        let limit=super::super::LOAD_LIMIT;
        let mut clock=PlaybackClock::default();
        assert!(!clock.stalled(t,Some(0.0)));
        assert!(!clock.stalled(t+limit/2,Some(1.0)));
        assert!(!clock.stalled(t+limit,None));
        assert!(clock.stalled(t+limit+limit/2,Some(1.0)));
        assert!(clock.stalled(t+limit*2,Some(f64::NAN)));
    }

    #[test]
    fn w53_startup_movie_draining_previous_player_does_not_reject_fresh_preview() {
        let mut fresh = Movie::local_ready();
        for _ in 0..2 {
            let mut retry = None;
            assert!(matches!(
                fresh.after_local_open_failure(
                    LocalOpenFailure::from_player("Local player is still stopping"),
                    true,
                    |delay| retry = Some(delay),
                ),
                Some(Progress::Waiting)
            ));
            assert_eq!(retry, Some(Duration::from_millis(100)));
            assert!(!fresh.rejected_local());
            assert!(!fresh.probe_started && fresh.probe.is_none());
            assert!(fresh.texture().is_none());
            assert!(!fresh.has_presented_frame());
            assert_eq!(fresh.stall_remaining(Instant::now()), None);
        }

        // Once admitted, only this Movie's own presented frame can make EOF
        // a successful completion; a retired attempt never contributes it.
        let now = Instant::now();
        assert!(matches!(
            fresh.sample(video::Status::Paused, true, None, now),
            Progress::Waiting
        ));
        assert!(matches!(
            fresh.sample(video::Status::Ended, true, None, now),
            Progress::Failed
        ));
        fresh.record_painted_frame(now);
        assert!(matches!(
            fresh.sample(video::Status::Ended, true, None, now),
            Progress::Ended
        ));

        let mut failed = Movie::synthetic(false);
        assert!(failed.after_local_open_failure(
            LocalOpenFailure::from_player("Could not start local playback reader"),
            true,
            |_| panic!("real failure must not wait for admission"),
        ).is_none());
        assert!(failed.rejected_local());
        assert!(failed.after_local_open_failure(
            LocalOpenFailure::Failed,
            false,
            |_| panic!("unavailable decoder must not retry admission"),
        ).is_none());
        assert!(!failed.rejected_local());
    }

    #[test]
    fn w52_start_intro_eof_with_first_texture_is_not_a_painted_frame() {
        let at = Instant::now();
        let mut movie = Movie::synthetic(false);
        assert!(matches!(movie.sample(video::Status::Loading, true, None, at), Progress::Waiting));
        assert!(!movie.has_presented_frame());
        assert!(matches!(movie.sample(video::Status::Ended, true, None, at), Progress::Failed));
        assert!(!movie.has_presented_frame());
        assert_eq!(movie.stall_remaining(at), None);

        movie.record_painted_frame(at);
        assert!(matches!(movie.sample(video::Status::Ended, true, None, at), Progress::Ended));
    }

    #[test]
    fn w52_start_intro_static_picture_wakes_at_the_stall_deadline() {
        let at = Instant::now();
        let limit = super::super::LOAD_LIMIT;
        let mut movie = Movie::synthetic(false);
        movie.record_painted_frame(at);
        assert_eq!(movie.stall_remaining(at), Some(limit));
        assert!(matches!(movie.sample(video::Status::Playing, true, Some(0.5), at + limit / 2), Progress::Playing));
        assert_eq!(movie.stall_remaining(at + limit), Some(limit / 2));
        assert!(matches!(
            movie.sample(video::Status::Paused, true, None, at + limit + limit / 2),
            Progress::Failed
        ));
    }

    #[test]
    fn w52_start_intro_cover_records_only_valid_painted_texture() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut frame = ctx.run_ui(input, |ui| {
            assert!(!Cover::layout(ui, screen, 1.0).unwrap().paint(1.0, None));
            assert!(!Cover::layout(ui, screen, 1.0).unwrap().paint(
                1.0,
                Some((egui::TextureId::User(42), egui::vec2(0.0, 720.0))),
            ));
            assert!(Cover::layout(ui, screen, 1.0).unwrap().paint(
                1.0,
                Some((egui::TextureId::User(42), egui::vec2(1280.0, 720.0))),
            ));
        });
        textures.finish(&mut frame);
    }

    #[test]
    fn w51_skip_stays_inside_the_visible_viewport() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (w,h) in [(1920.0,1080.0),(128.0,64.0),(96.0,36.0),(480.0,360.0)] {
                let view=Rect::from_min_size(egui::pos2(35.,56.),egui::vec2(w,h));
                let back=back_rect(view.shrink(16.0_f32.min(w*0.05).min(h*0.05)),
                    1.0,egui::vec2(260.0,17.0),12.0);
                assert!(view.contains_rect(back) && back.is_positive());
                for scale in [0.9,1.0,1.15,1.30,1.42,1.50] {
                    let (back,label)=back_layout(ui.painter(),view,scale,
                        "B / Esc  Return to startup movie settings and close the current preview".into());
                    assert!(view.contains_rect(back) && back.is_positive());
                    if w>=480.0 {
                        assert!(back.height()>=44.0 && back.height()>=44.0*scale-0.01);
                        assert!(label.size().x<=back.width() && label.size().y<=back.height());
                        if w==480.0 && scale==1.5 { assert!(label.rows.len()>1 && !label.elided); }
                    }
                }
            }
        });
        textures.finish(&mut frame);
    }

    #[test]
    fn w52_preview_touch_back_releases_only_this_attempt() {
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1280.,800.));
        for scale in [0.9,1.0,1.15,1.3,1.42,1.5] {
            let ctx=Context::default();
            let mut textures = FrameTextures::default();
            let attempt=Instant::now();
            let mut pos=screen.center();
            for step in 0..5 {
                let mut input=egui::RawInput {screen_rect:Some(screen),focused:true,time:Some(1.0+step as f64*0.016),..Default::default()};
                if step>0 {
                    input.events.push(egui::Event::PointerMoved(pos));
                    input.events.push(egui::Event::PointerButton {pos,
                        button:egui::PointerButton::Primary,pressed:step%2==1,modifiers:Default::default()});
                }
                let mut frame = ctx.run_ui(input, |ui| {
                    let cover = Cover::layout(ui, screen, scale).unwrap();
                    pos = cover.back.center();
                    // A release over the same rectangle from another attempt must not skip.
                    let current=if step==4 { attempt+std::time::Duration::from_secs(1) } else { attempt };
                    let skipped = cover.skip(ui, current);
                    assert_eq!(skipped, step == 2);
                    // Only the covered branch paints: skip reveals the next surface.
                    if !skipped {
                        cover.paint(scale, None);
                    }
                });
                textures.finish(&mut frame);
            }
        }
    }

    #[test]
    fn w52_m27q_offline_local_source_fails_closed_without_remote_probe() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = Context::default();
        let dir = tempfile::tempdir().unwrap();
        let missing_clip = super::super::owned_cache::VerifiedClip {
            owner: 1001,
            item_id: 7,
            app_id: 42,
            version: "items/42/missing.mp4".into(),
            format: super::super::owned_cache::MediaFormat::Mp4,
            source_url: "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/42/missing.mp4".into(),
            name: "Synthetic".into(),
            thumbnail: None,
            path: dir.path().join("u-1001").join("clip-7-0000000000000000.mp4"),
            len: 128,
            sha256: "0".repeat(64),
            cached_at_unix: 1,
        };
        let target = PlaybackSource::Local {
            clip: missing_clip,
            remote_fallback: None,
        };
        let mut movie = Movie::local_ready();
        assert!(matches!(movie.advance(rt.handle(), &ctx, &target), Progress::Failed));
        assert!(!movie.probe_started, "offline local failure must never probe remote fallback");
        assert_eq!(movie.rejected_local(), video::local_decode_available(),
            "reject a real local open failure, not the unavailability of a platform decoder");

        // Initial decoded frame from Player::new_local starts Paused before paint;
        // it must wait for cover paint + play() rather than failing immediately.
        let now = Instant::now();
        let mut paused_start = Movie::synthetic(false);
        assert!(matches!(
            paused_start.sample(video::Status::Paused, true, None, now),
            Progress::Waiting
        ));
        assert!(!paused_start.has_presented_frame());
        paused_start.record_painted_frame(now);
        assert!(matches!(
            paused_start.sample(video::Status::Playing, true, Some(0.1), now + Duration::from_millis(50)),
            Progress::Playing
        ));
    }

    #[test]
    fn w49_movies_use_real_aspect_containment_not_stretched_geometry() {
        let screen=Rect::from_min_size(egui::pos2(0.,0.),egui::vec2(1920.,1080.));
        let r=fitted(screen,egui::vec2(1080.,1080.)).unwrap();
        assert_eq!(r.size(),egui::vec2(1080.,1080.));assert_eq!(r.center(),screen.center());
        assert!(fitted(screen,egui::vec2(f32::NAN,1.)).is_none());
    }

    #[test]
    fn w53_startup_movie_source_anchors_mp4_and_rejects_unvalidated_urls() {
        for mp4 in [
            "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/10/hero.mp4",
            "https://shared.akamai.steamstatic.com/community_assets/images/items/10/hero.mp4",
            "https://shared.fastly.steamstatic.com/community_assets/images/items/10/hero.mp4",
        ] {
            assert_eq!(source(mp4), Some(video::Source::SteamMp4(mp4.to_owned())));
        }
        for webm in [
            "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/10/hero.webm",
            "https://shared.akamai.steamstatic.com/community_assets/images/items/10/hero.webm",
            "https://shared.fastly.steamstatic.com/community_assets/images/items/10/hero.webm",
        ] {
            assert_eq!(source(webm), Some(video::Source::Webm(webm.to_owned())));
        }
        for rejected in [
            "https://shared.fastly.steamstatic.com/community_assets/images/items/10/hero.mp4?token=1",
            "https://shared.fastly.steamstatic.com/community_assets/images/items/10/hero.mp4#clip",
            "https://shared.fastly.steamstatic.com/community_assets/images/items/10/hero.MP4",
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/10/hero.mp4",
            "https://video.fastly.steamstatic.com/community_assets/images/items/10/hero.mp4",
            "https://cdn.akamai.steamstatic.com/community_assets/images/items/10/hero.mp4",
            "http://shared.fastly.steamstatic.com/community_assets/images/items/10/hero.mp4",
            "https://shared.fastly.steamstatic.com:8443/community_assets/images/items/10/hero.mp4",
            "https://user@shared.fastly.steamstatic.com/community_assets/images/items/10/hero.mp4",
            "https://evil.example/community_assets/images/items/10/hero.mp4",
            "https://shared.fastly.steamstatic.com/community_assets/images/items/0/hero.mp4",
            "https://shared.fastly.steamstatic.com/community_assets/images/items/10/../11/hero.mp4",
            "file:///tmp/movie.mp4",
        ] {
            assert!(source(rejected).is_none(), "must reject unanchored startup movie URL: {rejected}");
        }
    }
    #[test]
    fn m56k_explicit_stop_disconnects_probe_before_drop_and_keeps_successor_cold() {
        for queued in [false, true] {
            let (mut old, tx) = Movie::pending_fixture();
            let wakes = std::cell::Cell::new(0);
            if queued { tx.try_send(true).unwrap(); }
            old.silence();
            assert!(old.probe.is_none());
            assert!(old.texture().is_none());
            assert!(matches!(old.local, LocalState::None));
            // Test before the destructor (the runtime calls silence explicitly).
            publish_probe_result(tx, false, || wakes.set(wakes.get() + 1));
            assert_eq!(wakes.get(), 0);
            old.silence();
            let (mut fresh, fresh_tx) = Movie::pending_fixture();
            drop(old);
            assert_eq!(fresh.take_probe(), None);
            assert!(!fresh.has_presented_frame());
            publish_probe_result(fresh_tx, true, || wakes.set(wakes.get() + 1));
            assert_eq!(wakes.get(), 1);
            assert_eq!(fresh.take_probe(), Some(true));
        }
    }

    #[test]
    fn m56k_denied_local_paint_receipt_cannot_promote_first_frame_or_restart_budget() {
        let now = Instant::now();
        let mut movie = Movie::synthetic(false);
        // The painter has a valid rectangle, but the local decoder can
        // revoke the lease or discard this epoch before mark_view_frame.
        movie.record_cover_submission(true, Some(false), false, now);
        assert!(!movie.has_presented_frame());
        assert_eq!(movie.stall_remaining(now), None);
        assert!(matches!(movie.sample(video::Status::Ended, true, None, now), Progress::Failed));
        // A fresh verified local paint supplies the only positive proof.
        let mut fresh = Movie::synthetic(false);
        fresh.record_cover_submission(true, Some(true), false, now);
        assert!(fresh.has_presented_frame());
        assert_eq!(fresh.stall_remaining(now), Some(super::super::LOAD_LIMIT));
        // A previously presented attempt retains its historic receipt.
        // Loss of the current frame must not extend its clock/budget.
        fresh.record_cover_submission(true, Some(false), false, now + Duration::from_secs(1));
        assert_eq!(fresh.stall_remaining(now + Duration::from_secs(1)), Some(super::super::LOAD_LIMIT - Duration::from_secs(1)));
        assert!(matches!(fresh.sample(video::Status::Failed, true, None, now), Progress::Failed));
        assert!(fresh.has_presented_frame());
        // Remote/synthetic paint retains the existing behavior.
        let mut remote = Movie::synthetic(false);
        remote.record_cover_submission(true, None, false, now);
        assert!(remote.has_presented_frame());
    }

}
