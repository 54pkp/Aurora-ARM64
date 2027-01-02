//! Zero-dependency synthesized UI navigation sound effects for Big Picture.
//!
//! Generates subtle, short 16-bit mono PCM WAV cues in memory using pure Rust
//! stdlib and plays them asynchronously on a single background worker thread
//! via PipeWire (`pw-play`), falling back to PulseAudio (`paplay`) or ALSA
//! (`aplay`). Rapid inputs are debounced/coalesced so scrolling never queues a
//! backlog or spawns runaway processes, and playback silently no-ops when
//! disabled or when no audio playback binary is available.

use std::cell::RefCell;
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// PCM sample rate (Hz) used for all synthesized UI cues.
pub const SAMPLE_RATE: u32 = 44_100;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;

/// Minimum interval between consecutive focus-move ticks so rapid D-pad/stick
/// scrolling stays crisp and never floods the audio pipeline.
const FOCUS_DEBOUNCE: Duration = Duration::from_millis(45);
/// Minimum interval between other UI cues.
const ACTION_DEBOUNCE: Duration = Duration::from_millis(25);
/// Sliding burst-rate window used to cap sustained 120 Hz D-pad repeat or
/// rapid alternating input before it can crackle or flood PipeWire.
const BURST_WINDOW: Duration = Duration::from_millis(500);
/// Maximum `FocusMove` ticks allowed within `BURST_WINDOW` (<= 12 ticks/sec sustained).
const MAX_FOCUS_CUES_PER_WINDOW: usize = 6;
/// Maximum total UI cues (any kind) allowed within `BURST_WINDOW` (<= 20 cues/sec hard cap).
const MAX_TOTAL_CUES_PER_WINDOW: usize = 10;
/// Drop a cue past this age from admission, across both the retained frame and worker.
const MAX_QUEUE_AGE: Duration = Duration::from_millis(120);
/// Hard upper bound for a single short UI cue subprocess (all cues are <= 64 ms).
const PLAYBACK_TIMEOUT: Duration = Duration::from_millis(600);
/// Poll interval while waiting for the playback subprocess to exit.
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Initial cooldown after a backend failure or timeout (e.g. PipeWire restarting).
const INITIAL_FAILURE_BACKOFF: Duration = Duration::from_secs(3);
/// Maximum cooldown between automatic PipeWire recovery attempts.
const MAX_FAILURE_BACKOFF: Duration = Duration::from_secs(30);

/// Effective playback gates evaluated before enqueuing any UI navigation sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackPolicy {
    /// User setting: UI navigation sounds enabled (`Prefs::ui_nav_sounds`).
    pub ui_nav_sounds: bool,
    /// User setting: Do Not Disturb mode (`Prefs::do_not_disturb`).
    pub do_not_disturb: bool,
    /// System master audio mute state (`SystemStatus::volume_muted`).
    pub system_muted: bool,
    /// System master volume percentage 0..=100 if known (`SystemStatus::volume_percent`).
    pub volume_percent: Option<u8>,
}

impl PlaybackPolicy {
    /// Missing authorization is silent, not an enabled-but-unprobed policy.
    pub const SILENT: Self = Self {
        ui_nav_sounds: false,
        do_not_disturb: false,
        system_muted: false,
        volume_percent: None,
    };

    pub const fn with_local_enabled(mut self, enabled: bool) -> Self {
        self.ui_nav_sounds = self.ui_nav_sounds && enabled;
        self
    }

    /// Whether navigation audio is permitted under current user and system audio gates.
    pub const fn allows_playback(self) -> bool {
        self.ui_nav_sounds
            && !self.do_not_disturb
            && !self.system_muted
            && !matches!(self.volume_percent, Some(0))
    }

    /// Normalized master volume in `0.01..=1.0`, or `None` when suppressed.
    pub fn effective_volume(self) -> Option<f32> {
        if !self.allows_playback() {
            return None;
        }
        Some(match self.volume_percent {
            Some(pct) => (f32::from(pct.min(100)) / 100.0).clamp(0.01, 1.0),
            None => 1.0,
        })
    }
}

#[derive(Clone, Debug, Default)]
struct InputEpoch(Arc<AtomicU64>);

impl InputEpoch {
    fn permit(&self, master_generation: u64) -> InputPermit {
        InputPermit {
            epoch: self.0.clone(),
            generation: self.0.load(Ordering::Acquire),
            master_generation,
            navigation_frame: None,
            focus_generation: None,
        }
    }

    fn revoke(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    fn observe(&self, policy: PlaybackPolicy) {
        if !policy.allows_playback() {
            self.revoke();
        }
    }
}

#[derive(Clone, Debug)]
struct InputPermit {
    epoch: Arc<AtomicU64>,
    generation: u64,
    master_generation: u64,
    navigation_frame: Option<u64>,
    focus_generation: Option<u64>,
}

impl InputPermit {
    fn with_navigation(mut self, frame: u64, focus_generation: u64) -> Self {
        self.navigation_frame = Some(frame);
        self.focus_generation = Some(focus_generation);
        self
    }

    fn same_navigation_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.epoch, &other.epoch) && self.generation == other.generation
            && self.master_generation == other.master_generation
            && self.focus_generation == other.focus_generation
            && self.navigation_frame.is_some() && other.navigation_frame.is_some()
    }

    fn same_navigation(&self, other: &Self) -> bool {
        self.same_navigation_owner(other) && self.navigation_frame == other.navigation_frame
    }

    fn independent_navigation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.epoch, &other.epoch)
            && matches!(self.navigation_frame.zip(other.navigation_frame), Some((older, newer)) if older < newer)
    }

    fn confirmation_after_fence(&self, previous: &Self) -> bool {
        previous.independent_navigation(self)
            && (previous.master_generation < self.master_generation
                || matches!(
                    previous.focus_generation.zip(self.focus_generation),
                    Some((old, new)) if old < new
                ))
    }

    fn at_or_before_navigation(&self, other: &Self) -> bool {
        self.same_navigation_owner(other) && self.navigation_frame <= other.navigation_frame
    }

    fn current(&self) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation
    }
}

#[derive(Clone)]
struct InputPolicy {
    viewport: egui::ViewportId,
    pass: u64,
    frame: u64,
    policy: PlaybackPolicy,
    permit: InputPermit,
}

#[derive(Clone)]
struct DirectInput {
    ctx: egui::Context,
    viewport: egui::ViewportId,
    pass: u64,
    frame: u64,
}

thread_local! {
    // Existing controller/generic-focus callers do not take a Context. Bind
    // them to the same live publisher as the explicitly owned touch callers.
    static DIRECT_INPUT: RefCell<Option<DirectInput>> = const { RefCell::new(None) };
}

fn bind_direct_input(ctx: &egui::Context) {
    let input = DirectInput {
        ctx: ctx.clone(),
        viewport: ctx.viewport_id(),
        pass: ctx.cumulative_pass_nr(),
        frame: ctx.cumulative_frame_nr(),
    };
    DIRECT_INPUT.with(|slot| *slot.borrow_mut() = Some(input));
}

fn input_epoch_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::new(("w36-nav-playback-epoch", viewport))
}

fn input_policy_id() -> egui::Id { egui::Id::unique("w19-nav-policy-input-pass") }

// The existing focus and overlay readers still use this typed compatibility key.
fn generic_focus_policy_id() -> egui::Id { egui::Id::unique("aurora_nav_sound_policy") }
fn input_mute_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("w19-nav-suppress-owner", ctx.viewport_id()))
}
fn input_muted(ctx: &egui::Context) -> bool {
    let id = input_mute_id(ctx);
    ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false)
}

fn handoff_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("w40-nav-retired-handoff-frame", ctx.viewport_id()))
}

fn handoff_retired(ctx: &egui::Context) -> bool {
    let id = handoff_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(id)) == Some(frame)
}

fn policy_revision_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::new(("w40-nav-policy-revision", viewport))
}

fn ui_sounds_pref_id() -> egui::Id {
    egui::Id::unique("m29ye-ui-sounds-pref-enabled")
}

fn ui_sounds_pref_enabled(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(ui_sounds_pref_id())).unwrap_or(true)
}

/// Publish a persisted global UI-sound preference change. Never call on local
/// mute, discarded paint, or failed save; never cancels TTS or other outputs.
pub(in crate::bigpicture) fn publish_ui_sounds_preference(ctx: &egui::Context, enabled: bool) {
    #[cfg(test)]
    let mailbox = (!CAPTURED_CUES.with(|slot| slot.borrow().is_some())).then(|| shared_mailbox());
    #[cfg(not(test))]
    let mailbox = Some(shared_mailbox());
    publish_ui_sounds_preference_on(ctx, enabled, mailbox);
}

fn publish_ui_sounds_preference_on(ctx: &egui::Context, enabled: bool, mailbox: Option<&Mailbox>) {
    let prev = ctx.data_mut(|d| {
        let id = ui_sounds_pref_id();
        let prev = d.get_temp::<bool>(id).unwrap_or(true);
        d.insert_temp(id, enabled);
        prev
    });
    if !enabled || prev != enabled {
        let viewport = ctx.viewport_id();
        let epoch_id = input_epoch_id(viewport);
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            if let Some(epoch) = d.get_temp::<InputEpoch>(epoch_id) {
                epoch.revoke();
            }
            if viewport == egui::ViewportId::ROOT {
                let id = retained_feedback_id();
                if let Some(mut state) = d.get_temp::<RetainedFeedback>(id)
                    && state.frame == frame
                {
                    state.cues.clear();
                    d.insert_temp(id, state);
                }
            }
        });
        if !enabled {
            clear_input_policy(ctx);
        }
    }
    if let Some(mailbox) = mailbox {
        mailbox.observe_ui_sounds_preference(enabled);
    }
}

/// This web editor has actually left its input owner. Keep any already
/// accepted terminal cue, but do not let a stale controller snapshot, generic
/// focus restore or a nested painter emit a second cue in the same frame.
pub(super) fn seal_input_handoff(ctx: &egui::Context) {
    let id = handoff_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(id, frame));
    clear_input_policy(ctx);
    bind_direct_input(ctx);
}

/// Scoped denial for native delegation without a verified input owner. A
/// nested ROOT publisher cannot grant permission over this stronger gate.
pub(super) struct InputScopeMute { ctx: egui::Context, id: egui::Id, nested: bool }

impl Drop for InputScopeMute {
    fn drop(&mut self) {
        if !self.nested { self.ctx.data_mut(|d| d.remove::<bool>(self.id)); }
        clear_input_policy(&self.ctx);
    }
}

#[allow(dead_code)] // Serial W19-17 native-viewport consumer.
pub(super) fn mute_input_scope(ctx: &egui::Context) -> InputScopeMute {
    let id = input_mute_id(ctx);
    let nested = input_muted(ctx);
    let epoch_id = input_epoch_id(ctx.viewport_id());
    ctx.data_mut(|d| {
        d.insert_temp(id, true);
        if let Some(epoch) = d.get_temp::<InputEpoch>(epoch_id) {
            epoch.revoke();
        }
    });
    clear_input_policy(ctx);
    bind_direct_input(ctx);
    InputScopeMute { ctx: ctx.clone(), id, nested }
}

/// Publish the decision for this actual input pass, never for a later repaint.
pub(super) fn set_input_policy(ctx: &egui::Context, policy: PlaybackPolicy) -> PlaybackPolicy {
    set_input_policy_observing_master(ctx, policy, observe_master_policy)
}

fn set_input_policy_observing_master(
    ctx: &egui::Context,
    policy: PlaybackPolicy,
    observe_master: impl FnOnce(PlaybackPolicy) -> u64,
) -> PlaybackPolicy {
    let first_pass = ctx.current_pass_index() == 0;
    if !first_pass || input_muted(ctx) || handoff_retired(ctx) || !ui_sounds_pref_enabled(ctx) {
        // A local denial cannot grant or revoke global authority on its own,
        // but a fresh system veto still stops cues from other owners.
        if first_pass && master_blocks(policy) {
            observe_master(policy);
        }
        clear_input_policy(ctx);
        // Leave an explicit denied owner for this pass. Otherwise a retained
        // controller policy can fall through to the unowned compatibility API.
        bind_direct_input(ctx);
        return PlaybackPolicy::SILENT;
    }
    let viewport = ctx.viewport_id();
    let pass = ctx.cumulative_pass_nr();
    let frame = ctx.cumulative_frame_nr();
    let id = input_epoch_id(viewport);
    let revision_id = policy_revision_id(viewport);
    // Retire already admitted audio on a newly observed veto, even when no
    // later key attempts a cue. Local focus/privacy gates affect only this owner.
    let master_generation = observe_master(policy);
    let focus_generation = input_focus_generation();
    ctx.data_mut(|d| {
        let epoch = d.get_temp_mut_or_insert_with(id, InputEpoch::default);
        epoch.observe(policy);
        let permit = epoch.permit(master_generation).with_navigation(frame, focus_generation);
        d.insert_temp(input_policy_id(), InputPolicy { viewport, pass, frame, policy, permit });
        d.insert_temp(generic_focus_policy_id(), policy);
        let revision = d.get_temp::<u64>(revision_id).unwrap_or(0).wrapping_add(1);
        d.insert_temp(revision_id, revision);
    });
    bind_direct_input(ctx);
    policy
}

pub(super) fn clear_input_policy(ctx: &egui::Context) {
    let viewport = ctx.viewport_id();
    let frame = ctx.cumulative_frame_nr();
    if !input_muted(ctx) {
        DIRECT_INPUT.with(|slot| {
            let mut slot = slot.borrow_mut();
            // A cleared or discarded pass is still a denial for this
            // logical frame. Only later frames can use the truly unowned API.
            if slot.as_ref().is_some_and(|active| &active.ctx == ctx
                && active.viewport == viewport && active.frame != frame) {
                *slot = None;
            }
        });
    }
    ctx.data_mut(|d| {
        // A different viewport may still own the context's current policy.
        if d.get_temp::<InputPolicy>(input_policy_id()).is_some_and(|s| s.viewport != viewport) {
            return;
        }
        d.remove::<InputPolicy>(input_policy_id());
        d.remove::<PlaybackPolicy>(generic_focus_policy_id());
        let id = release_confirm_id(viewport);
        if let Some(mut release) = d.get_temp::<ReleaseConfirm>(id) {
            // Clearing a native owner or handing it off cannot revive a
            // provisional click if input is published again in this pass.
            release.permit = None;
            d.insert_temp(id, release);
        }
        let revision_id = policy_revision_id(viewport);
        let revision = d.get_temp::<u64>(revision_id).unwrap_or(0).wrapping_add(1);
        d.insert_temp(revision_id, revision);
    });
}

fn current_input(ctx: &egui::Context) -> Option<InputPolicy> {
    if ctx.current_pass_index() != 0 || input_muted(ctx) || handoff_retired(ctx) { return None; }
    let pass = ctx.cumulative_pass_nr();
    let viewport = ctx.viewport_id();
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<InputPolicy>(input_policy_id()))
        .filter(|s| s.pass == pass && s.frame == frame && s.viewport == viewport)
}

#[cfg(test)]
pub(super) fn input_policy(ctx: &egui::Context) -> PlaybackPolicy {
    current_input(ctx).map_or(PlaybackPolicy::SILENT, |s| s.policy)
}

#[derive(Clone)]
struct ReleaseConfirm {
    pass: u64,
    permit: Option<InputPermit>,
}

fn release_confirm_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::new(("nav-release-confirm", viewport))
}

fn cue_mask_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::new(("w19-nav-cue-mask", viewport))
}

fn has_navigation_action(bits: u8) -> bool {
    bits & ((1u8 << Cue::TabSwitch.index()) | (1u8 << Cue::Back.index())) != 0
}

#[derive(Clone)]
struct RetainedFeedback {
    frame: u64,
    settled: bool,
    cues: Vec<(Cue, InputPermit, Instant)>,
}

fn retained_feedback_id() -> egui::Id {
    egui::Id::new("w52-root-reader-navigation-feedback")
}

/// The ordinary ROOT paint installs the matching end callback. No standalone
/// notification, other viewport or compatibility caller can arm this lane.
pub(super) fn begin_reader_feedback(ctx: &egui::Context) {
    if ctx.viewport_id() != egui::ViewportId::ROOT || !cfg!(any(target_os = "linux", test)) {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        let id = retained_feedback_id();
        if !data.get_temp::<RetainedFeedback>(id).is_some_and(|s| s.frame == frame) {
            data.insert_temp(id, RetainedFeedback { frame, settled: false, cues: Vec::new() });
        }
    });
}

fn submit_input_cue(ctx: &egui::Context, cue: Cue, permit: InputPermit) -> bool {
    if ctx.viewport_id() == egui::ViewportId::ROOT {
        let frame = ctx.cumulative_frame_nr();
        let staged = ctx.data_mut(|data| {
            let id = retained_feedback_id();
            let mut state = data.get_temp::<RetainedFeedback>(id).filter(|s| s.frame == frame)?;
            if state.settled || state.cues.iter().any(|(queued, _, _)| *queued == cue) {
                return Some(false);
            }
            // The existing owned cue mask permits at most the four kinds.
            state.cues.push((cue, permit.clone(), Instant::now()));
            data.insert_temp(id, state);
            Some(true)
        });
        if let Some(staged) = staged {
            return staged;
        }
    }
    submit_cue(cue, Some(permit))
}

/// Resolve feedback once at the same retained ROOT frame that chose speech.
/// A discarded paint cannot emit, and a superseded frame never flushes in a
/// later one. Previously admitted non-provisional input may survive layout
/// retries within the same frame; pointer release keeps its existing fence.
pub(super) fn finish_reader_feedback(ctx: &egui::Context, focused: bool, speech_claimed: bool) {
    if ctx.viewport_id() != egui::ViewportId::ROOT || (focused && ctx.will_discard()) {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let epoch_id = input_epoch_id(ctx.viewport_id());
    let cues = ctx.data_mut(|data| {
        // Early-return frames can reach this callback without publishing a
        // new policy. Explicit blur must also revoke an earlier queued or
        // already dequeued ROOT cue, not just this frame's staged cues.
        if !focused && let Some(epoch) = data.get_temp::<InputEpoch>(epoch_id) {
            epoch.revoke();
        }
        let id = retained_feedback_id();
        let mut state = data.get_temp::<RetainedFeedback>(id)?;
        if state.frame != frame || state.settled {
            return None;
        }
        state.settled = true;
        let cues = std::mem::take(&mut state.cues);
        data.insert_temp(id, state);
        Some(cues)
    });
    if focused && !speech_claimed && ui_sounds_pref_enabled(ctx) && let Some(cues) = cues {
        let now = Instant::now();
        let mut focus = None;
        let mut action = None;
        for (cue, permit, at) in cues {
            if !permit.current() || now.saturating_duration_since(at) > MAX_QUEUE_AGE {
                continue;
            }
            let priority = match cue {
                Cue::FocusMove => {
                    focus = Some((permit, at));
                    continue;
                }
                Cue::Confirm => 0,
                Cue::TabSwitch => 1,
                Cue::Back => 2,
            };
            if action.as_ref().is_none_or(|(old, _, _, _)| priority > *old) {
                action = Some((priority, cue, permit, at));
            }
        }
        // Resolve competing accepted actions before waking the worker: a
        // terminal Back/TabSwitch supersedes a same-frame Confirm. Never race
        // the worker by enqueuing both, or play an incidental focus tick too.
        let action_admitted = action.is_some_and(|(_, cue, permit, at)| submit_cue_at(cue, Some(permit), at));
        if !action_admitted && let Some((permit, at)) = focus {
            submit_cue_at(Cue::FocusMove, Some(permit), at);
        }
    }
}

pub(super) struct InputFrame {
    ctx: egui::Context,
    release_pass: Option<(egui::ViewportId, u64, u64)>,
}

impl Drop for InputFrame {
    fn drop(&mut self) {
        if let Some((viewport, pass, frame)) = self.release_pass {
            let permit = self.ctx.data_mut(|d| {
                let id = release_confirm_id(viewport);
                let staged = d.get_temp::<ReleaseConfirm>(id);
                d.remove::<ReleaseConfirm>(id);
                let superseded = d.get_temp::<(u64, u8)>(cue_mask_id(viewport))
                    .is_some_and(|(seen, bits)| seen == frame && has_navigation_action(bits));
                staged.filter(|s| s.pass == pass && !superseded).and_then(|s| s.permit)
            });
            if let Some(permit) = permit
                && self.ctx.viewport_id() == viewport
                && self.ctx.cumulative_pass_nr() == pass
                && self.ctx.cumulative_frame_nr() == frame
                // The provisional pointer action was never committed on a discarded draw.
                && !self.ctx.will_discard()
                && current_input(&self.ctx).is_some_and(|input| {
                    input.policy.allows_playback() && input.permit.current()
                })
                && permit.current()
                && !std::thread::panicking()
            {
                submit_input_cue(&self.ctx, Cue::Confirm, permit);
            }
        }
        clear_input_policy(&self.ctx);
    }
}

pub(super) fn input_frame(ctx: &egui::Context) -> InputFrame {
    clear_input_policy(ctx);
    // Bind before a current owner publishes; no compatibility escape in this frame.
    bind_direct_input(ctx);
    let viewport = ctx.viewport_id();
    let pass = ctx.cumulative_pass_nr();
    let frame = ctx.cumulative_frame_nr();
    let release_pass = if ctx.current_pass_index() == 0
        && ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary))
    {
        ctx.data_mut(|d| {
            let id = release_confirm_id(viewport);
            if d.get_temp::<ReleaseConfirm>(id).is_some_and(|s| s.pass == pass) {
                None // A nested input scope does not own the outer flush.
            } else {
                d.insert_temp(id, ReleaseConfirm { pass, permit: None });
                Some((viewport, pass, frame))
            }
        })
    } else {
        None
    };
    InputFrame { ctx: ctx.clone(), release_pass }
}

/// Owned widgets admit their own final action. Do not let the generic focus
/// click preempt it, play twice, or leak a locally-silent/private key press.
pub(super) struct GenericFocusMute {
    ctx: egui::Context,
    previous: Option<PlaybackPolicy>,
    viewport: egui::ViewportId,
    revision: u64,
}

impl Drop for GenericFocusMute {
    fn drop(&mut self) {
        if let Some(previous) = self.previous
            && self.ctx.viewport_id() == self.viewport && !handoff_retired(&self.ctx) {
            let revision_id = policy_revision_id(self.viewport);
            self.ctx.data_mut(|d| {
                let id = generic_focus_policy_id();
                // Preserve the typed compatibility policy for live legacy
                // widgets, but never restore it after an owner was cleared
                // or republished while this local focus scope was active.
                if d.get_temp::<u64>(revision_id).unwrap_or(0) == self.revision
                    && d.get_temp::<PlaybackPolicy>(id).is_none() {
                    d.insert_temp(id, previous);
                }
            });
        }
    }
}

pub(super) fn mute_generic_focus_cues(ctx: &egui::Context) -> GenericFocusMute {
    let viewport = ctx.viewport_id();
    let revision_id = policy_revision_id(viewport);
    let (previous, revision) = ctx.data_mut(|d| {
        let id = generic_focus_policy_id();
        let previous = d.get_temp::<PlaybackPolicy>(id);
        d.remove::<PlaybackPolicy>(id);
        (previous, d.get_temp::<u64>(revision_id).unwrap_or(0))
    });
    GenericFocusMute { ctx: ctx.clone(), previous, viewport, revision }
}

/// Exactly one cue of each kind in the same logical input frame, whether it came
/// from the controller, generic focus click or an owned touch widget.
pub(super) fn play_input_cue(ctx: &egui::Context, cue: Cue, local_enabled: bool) -> bool {
    local_enabled && current_input(ctx).is_some_and(|input| play_for_input(ctx, cue, input, false))
}

/// Generic focus clicks need both the exact drawing viewport's current-pass
/// owner and compatibility opt-in. Never use play_with_policy's unowned
/// fallback from a stale overlay/context snapshot. Owned widgets still use
/// their explicit cue API; the same per-pass mask coalesces both.
pub(super) fn play_generic_focus_confirm(ctx: &egui::Context) -> bool {
    let Some(input) = current_input(ctx) else { return false; };
    if ctx.data(|d| d.get_temp::<PlaybackPolicy>(generic_focus_policy_id())) != Some(input.policy) {
        return false;
    }
    play_for_input(ctx, Cue::Confirm, input, true)
}

fn play_for_input(ctx: &egui::Context, cue: Cue, input: InputPolicy, legacy: bool) -> bool {
    if !input.policy.allows_playback() || !input.permit.current() { return false; }
    enum Admission { Denied, Deferred, Immediate }
    let id = cue_mask_id(input.viewport);
    let release_id = release_confirm_id(input.viewport);
    let pass = input.pass;
    let frame = input.frame;
    let admission = ctx.data_mut(|d| {
        let bits = d.get_temp::<(u64, u8)>(id)
            .filter(|(seen, _)| *seen == frame)
            .map_or(0, |(_, bits)| bits);
        let bit = 1u8 << cue.index();
        if cue == Cue::Confirm
            && let Some(mut release) = d.get_temp::<ReleaseConfirm>(release_id)
                .filter(|s| s.pass == pass)
        {
            if legacy {
                if bits & bit != 0 || has_navigation_action(bits) {
                    return Admission::Denied;
                }
                // A Focus::item release can be followed by the actual page
                // TabSwitch/Back in this input pass. Do not race the worker
                // with both cues; wait only for this pass to finish.
                release.permit = Some(input.permit.clone());
                d.insert_temp(release_id, release);
                d.insert_temp(id, (frame, bits | bit));
                return Admission::Deferred;
            }
            if release.permit.take().is_some() {
                // An explicit owned Confirm may replace the generic fallback.
                d.insert_temp(release_id, release);
                return Admission::Immediate;
            }
        }
        if bits & bit != 0 { return Admission::Denied; }
        d.insert_temp(id, (frame, bits | bit));
        Admission::Immediate
    });
    match admission {
        Admission::Denied => false,
        Admission::Deferred => true,
        Admission::Immediate => submit_input_cue(ctx, cue, input.permit),
    }
}

#[cfg(test)]
thread_local! {
    static CAPTURED_CUES: std::cell::RefCell<Option<Vec<Cue>>> = const { std::cell::RefCell::new(None) };
}

/// Synthetic enqueue server: tests see admitted production calls without
/// creating cue files, initializing Player, starting a worker, or emitting sound.
#[cfg(test)]
pub(super) fn record_test_cues<T>(run: impl FnOnce() -> T) -> (T, Vec<Cue>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { CAPTURED_CUES.with(|slot| { slot.borrow_mut().take(); }); }
    }
    CAPTURED_CUES.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(Vec::new());
    });
    let _reset = Reset;
    let result = run();
    let cues = CAPTURED_CUES.with(|slot| slot.borrow_mut().take().unwrap());
    (result, cues)
}

fn observe_master_policy(policy: PlaybackPolicy) -> u64 {
    // A synthetic UI run must never touch the process-wide worker or queue.
    #[cfg(test)]
    if CAPTURED_CUES.with(|slot| slot.borrow().is_some()) { return 0; }
    shared_mailbox().observe_master_policy(policy)
}

/// Publish cached system audio readback, never query a backend on the UI
/// thread. The Odin path tracks the confirmed current playback endpoint only.
pub(super) fn observe_system_audio(status: &super::system::SystemStatus) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        #[cfg(target_arch = "aarch64")]
        let (output_route, route_unknown) = {
            let route = status.controls.nav_output_route();
            (route, route.is_none() || status.controls.switching)
        };
        #[cfg(not(target_arch = "aarch64"))]
        let (output_route, route_unknown) = (None, false);

        shared_mailbox().observe_audio_readback(
            output_route,
            route_unknown || status.volume_muted || status.volume_percent == Some(0),
        );
    }
    #[cfg(any(not(target_os = "linux"), test))]
    let _ = status;
}

fn input_focus_generation() -> u64 {
    // Synthetic UI tests never touch the process-wide sound worker or mailbox.
    #[cfg(test)]
    { 0 }
    #[cfg(not(test))]
    { shared_mailbox().focus_generation.load(Ordering::Acquire) }
}

/// Retire only traversal feedback from a departed foreground. Never cancel
/// an accepted Back/Confirm/TabSwitch that caused the actual transition.
pub(super) fn retire_foreground_focus_feedback() {
    #[cfg(not(test))]
    shared_mailbox().revoke_focus();
}

/// The actual directional edge must have changed a settled logical target.
/// An initial real movement may select the first target; an automatic
/// restore with no direction, a boundary, or a disappeared target is silent.
pub(super) fn verified_focus_move<T: Eq>(directional: bool, moved: bool, before: Option<T>, after: Option<T>) -> bool {
    directional && moved && after.is_some() && before != after
}

fn master_blocks(policy: PlaybackPolicy) -> bool {
    // ui_nav_sounds also encodes a local ownership veto at existing call sites.
    // Do not mistake an inactive surface for a system-wide settings change.
    policy.do_not_disturb || policy.system_muted || matches!(policy.volume_percent, Some(0))
}

const BACKOFF_PARTITIONS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RouteBackoffEntry {
    route: u64,
    active: bool,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

/// Exponential cooldown applied when the audio server (e.g. PipeWire) is
/// temporarily unavailable or hangs, partitioned by confirmed output route so
/// switching to a healthy endpoint is not blocked by an earlier failing route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FailureBackoff {
    entries: [RouteBackoffEntry; BACKOFF_PARTITIONS],
}

impl FailureBackoff {
    fn entry_index(&self, route: u64) -> Option<usize> {
        self.entries.iter().position(|entry| entry.active && entry.route == route)
    }

    pub(crate) fn is_cooling_down(&self, now: Instant) -> bool {
        self.is_cooling_down_for(0, now)
    }

    pub(crate) fn is_cooling_down_for(&self, route: u64, now: Instant) -> bool {
        self.entry_index(route)
            .and_then(|idx| self.entries[idx].cooldown_until)
            .is_some_and(|until| now < until)
    }

    pub(crate) fn record_success(&mut self) {
        self.record_success_for(0);
    }

    pub(crate) fn record_success_for(&mut self, route: u64) {
        if let Some(idx) = self.entry_index(route) {
            self.entries[idx] = RouteBackoffEntry::default();
        }
    }

    pub(crate) fn record_failure(&mut self, now: Instant) -> Duration {
        self.record_failure_for(0, now)
    }

    pub(crate) fn record_failure_for(&mut self, route: u64, now: Instant) -> Duration {
        let idx = self.entry_index(route)
            .or_else(|| self.entries.iter().position(|entry| !entry.active))
            .or_else(|| {
                self.entries.iter().position(|entry| {
                    entry.cooldown_until.is_none_or(|until| now >= until)
                })
            })
            .unwrap_or_else(|| {
                self.entries.iter().enumerate()
                    .min_by_key(|(_, entry)| entry.cooldown_until)
                    .map_or(0, |(idx, _)| idx)
            });
        let entry = &mut self.entries[idx];
        if !entry.active || entry.route != route {
            *entry = RouteBackoffEntry { route, active: true, consecutive_failures: 0, cooldown_until: None };
        }
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        let shift = entry.consecutive_failures.saturating_sub(1).min(4);
        let delay = INITIAL_FAILURE_BACKOFF
            .saturating_mul(1u32 << shift)
            .min(MAX_FAILURE_BACKOFF);
        entry.cooldown_until = Some(now + delay);
        delay
    }
}

/// UI navigation audio cues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cue {
    /// Subtle, crisp tick when focus moves between items.
    FocusMove,
    /// Soft two-tone ascending chime on confirm/select.
    Confirm,
    /// Soft descending thud on back/cancel.
    Back,
    /// Gentle ascending pip on tab switch.
    TabSwitch,
}

impl Cue {
    #[cfg(test)]
    pub const ALL: [Cue; 4] = [Cue::FocusMove, Cue::Confirm, Cue::Back, Cue::TabSwitch];

    fn filename(self) -> &'static str {
        match self {
            Cue::FocusMove => "focus_move.wav",
            Cue::Confirm => "confirm.wav",
            Cue::Back => "back.wav",
            Cue::TabSwitch => "tab_switch.wav",
        }
    }

    const fn index(self) -> usize {
        match self {
            Cue::FocusMove => 0,
            Cue::Confirm => 1,
            Cue::Back => 2,
            Cue::TabSwitch => 3,
        }
    }

    fn min_interval(self) -> Duration {
        match self {
            Cue::FocusMove => FOCUS_DEBOUNCE,
            Cue::Confirm | Cue::Back | Cue::TabSwitch => ACTION_DEBOUNCE,
        }
    }
}

/// Synthesize a clean, subtle 16-bit mono PCM WAV buffer for `cue`.
pub fn synthesize_wav(cue: Cue) -> Vec<u8> {
    let samples = synthesize_pcm(cue);
    encode_wav_pcm16(&samples, SAMPLE_RATE)
}

/// Synthesize mono 16-bit signed PCM samples for `cue`.
pub fn synthesize_pcm(cue: Cue) -> Vec<i16> {
    match cue {
        Cue::FocusMove => {
            // Short 24 ms gentle wooden/glass tick (860 -> 1080 Hz).
            synth_sweep(24, 860.0, 1080.0, 0.11, 2.5, 16.0)
        }
        Cue::Confirm => {
            // Subtle 64 ms two-note ascending chime (660 Hz then 990 Hz).
            let mut a = synth_sweep(30, 660.0, 680.0, 0.14, 3.0, 12.0);
            let b = synth_sweep(44, 990.0, 1010.0, 0.13, 3.0, 16.0);
            let overlap = (SAMPLE_RATE as usize * 10) / 1000;
            let total = a.len() + b.len().saturating_sub(overlap);
            a.resize(total, 0);
            let start = total - b.len();
            for (i, sample) in b.into_iter().enumerate() {
                a[start + i] = a[start + i].saturating_add(sample);
            }
            a
        }
        Cue::Back => {
            // Soft 48 ms descending thud (410 -> 210 Hz).
            synth_sweep(48, 410.0, 210.0, 0.14, 3.0, 18.0)
        }
        Cue::TabSwitch => {
            // Crisp 42 ms ascending sweep (520 -> 780 Hz) with slight harmonic.
            synth_sweep(42, 520.0, 780.0, 0.12, 2.5, 15.0)
        }
    }
}

fn synth_sweep(
    duration_ms: u32,
    start_hz: f32,
    end_hz: f32,
    gain: f32,
    attack_ms: f32,
    decay_ms: f32,
) -> Vec<i16> {
    let n = ((SAMPLE_RATE as u64 * u64::from(duration_ms)) / 1000).max(1) as usize;
    let sr = SAMPLE_RATE as f32;
    let attack_s = (attack_ms / 1000.0).max(0.0005);
    let decay_s = (decay_ms / 1000.0).max(0.001);
    let total_s = n as f32 / sr;
    let mut out = Vec::with_capacity(n);
    let mut phase = 0.0_f32;

    for i in 0..n {
        let t = i as f32 / sr;
        let frac = (t / total_s).clamp(0.0, 1.0);
        let freq = start_hz + (end_hz - start_hz) * frac;
        phase = (phase + TAU * freq / sr) % TAU;

        // Smooth attack + exponential tail + short fade-out at the very end to avoid clicks.
        let attack = (t / attack_s).min(1.0);
        let decay = (-(t / decay_s)).exp();
        let tail_fade = if frac > 0.85 {
            ((1.0 - frac) / 0.15).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let env = attack * decay * tail_fade;
        let wave = phase.sin() * 0.85 + (phase * 2.0).sin() * 0.15;
        let v = (wave * env * gain).clamp(-1.0, 1.0);
        out.push((v * i16::MAX as f32).round() as i16);
    }
    out
}

/// Encode mono 16-bit little-endian PCM samples into a standard RIFF WAVE file.
pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    wav.extend_from_slice(&CHANNELS.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

/// Zero-allocation sliding-window rate-limiter and debouncer used to prevent
/// audio crackle and PipeWire flooding during fast 120 Hz D-pad repeat or
/// rapid alternating inputs.
pub(crate) struct RateLimiter {
    last_played: Option<(Cue, Instant)>,
    last_owner: Option<InputPermit>,
    // An intervening action must not let a retained focus frame play twice.
    last_focus_owner: Option<InputPermit>,
    last_per_cue: [Option<Instant>; 4],
    last_confirm_owner: Option<InputPermit>,
    focus_window: [Option<Instant>; MAX_FOCUS_CUES_PER_WINDOW],
    focus_head: usize,
    total_window: [Option<Instant>; MAX_TOTAL_CUES_PER_WINDOW],
    total_head: usize,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self {
            last_played: None,
            last_owner: None,
            last_focus_owner: None,
            last_per_cue: [None; 4],
            last_confirm_owner: None,
            focus_window: [None; MAX_FOCUS_CUES_PER_WINDOW],
            focus_head: 0,
            total_window: [None; MAX_TOTAL_CUES_PER_WINDOW],
            total_head: 0,
        }
    }
}

impl RateLimiter {
    fn window_saturated<const N: usize>(window: &[Option<Instant>; N], now: Instant) -> bool {
        let mut active = 0usize;
        for slot in window.iter().flatten() {
            if now.saturating_duration_since(*slot) < BURST_WINDOW {
                active += 1;
            }
        }
        active >= N
    }

    fn record_in_window<const N: usize>(
        window: &mut [Option<Instant>; N],
        head: &mut usize,
        now: Instant,
    ) {
        window[*head] = Some(now);
        *head = (*head + 1) % N;
    }

    fn can_allow(&self, cue: Cue, now: Instant) -> bool {
        self.can_allow_with_navigation(cue, now, false)
    }

    fn can_allow_item(&self, item: &QueuedCue, now: Instant) -> bool {
        let pair = self.last_owner.as_ref().zip(item.owner.as_ref());
        if item.cue == Cue::FocusMove
            && item.owner.as_ref().zip(self.last_focus_owner.as_ref())
                .is_some_and(|(next, last)| next.at_or_before_navigation(last))
        {
            return false;
        }
        let independent_move = item.cue == Cue::FocusMove
            && pair.is_some_and(|(last, next)| last.independent_navigation(next));
        // Suppressed traversal or an old modal action must not silence the
        // first verified confirmation after a foreground/audio fence. Limit
        // the exception to the same live input lane, and keep the hard cap.
        let fresh_confirm = item.cue == Cue::Confirm
            && item.owner.as_ref().zip(self.last_confirm_owner.as_ref())
                .is_some_and(|(next, last)| next.confirmation_after_fence(last));
        self.can_allow_with_navigation(item.cue, now, independent_move || fresh_confirm)
    }

    fn can_allow_with_navigation(&self, cue: Cue, now: Instant, bypass_debounce: bool) -> bool {
        // 1. Per-cue debounce prevents alternating-cue bursts from bypassing
        //    each cue's minimum interval.
        if !bypass_debounce && let Some(prev_same_at) = self.last_per_cue[cue.index()] {
            if now.saturating_duration_since(prev_same_at) < cue.min_interval() {
                return false;
            }
        }

        // 2. Focus-move ticks also respect FOCUS_DEBOUNCE after any other cue
        //    so a scroll tick right after confirm/tab doesn't overlap/crackle,
        //    while distinct action cues remain immediately responsive after focus.
        if !bypass_debounce && let Some((prev_cue, prev_at)) = self.last_played {
            let elapsed = now.saturating_duration_since(prev_at);
            let min_gap = if prev_cue == cue {
                cue.min_interval()
            } else if cue == Cue::FocusMove {
                FOCUS_DEBOUNCE
            } else {
                Duration::ZERO
            };
            if elapsed < min_gap {
                return false;
            }
        }

        // 3. Sliding-window burst ceiling: caps sustained 120 Hz D-pad repeat
        //    and overall PipeWire spawn rate without heap allocations.
        if cue == Cue::FocusMove && Self::window_saturated(&self.focus_window, now) {
            return false;
        }
        !Self::window_saturated(&self.total_window, now)
    }

    pub(crate) fn allow(&mut self, cue: Cue, now: Instant) -> bool {
        if !self.can_allow(cue, now) {
            return false;
        }
        self.record(cue, now, None)
    }

    fn allow_item(&mut self, item: &QueuedCue, now: Instant) -> bool {
        if !self.can_allow_item(item, now) { return false; }
        self.record(item.cue, now, item.owner.clone())
    }

    fn record(&mut self, cue: Cue, now: Instant, owner: Option<InputPermit>) -> bool {
        self.last_played = Some((cue, now));
        if cue == Cue::FocusMove {
            if let Some(permit) = owner.as_ref().filter(|permit| permit.navigation_frame.is_some()) {
                self.last_focus_owner = Some(permit.clone());
            }
            Self::record_in_window(&mut self.focus_window, &mut self.focus_head, now);
        }
        if cue == Cue::Confirm {
            self.last_confirm_owner = owner.clone();
        }
        self.last_owner = owner;
        self.last_per_cue[cue.index()] = Some(now);
        Self::record_in_window(&mut self.total_window, &mut self.total_head, now);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackendKind {
    PwPlay,
    PaPlay,
    APlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackOutcome {
    Finished,
    Failed,
    Revoked,
}

#[derive(Clone, Debug)]
struct Backend {
    kind: BackendKind,
    bin: PathBuf,
}

impl Backend {
    fn detect() -> Option<Self> {
        let candidates = [
            (BackendKind::PwPlay, "pw-play"),
            (BackendKind::PaPlay, "paplay"),
            (BackendKind::APlay, "aplay"),
        ];
        for (kind, name) in candidates {
            if let Some(bin) = find_in_path(name) {
                return Some(Self { kind, bin });
            }
        }
        None
    }

    fn play_file(
        &self,
        path: &Path,
        admit_start: impl FnOnce() -> bool,
        still_authorized: impl Fn() -> bool,
    ) -> PlaybackOutcome {
        let mut cmd = Command::new(&self.bin);
        if self.kind == BackendKind::APlay {
            cmd.arg("-q");
        }
        cmd.arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !admit_start() || !still_authorized() {
            return PlaybackOutcome::Revoked;
        }
        let Ok(mut child) = cmd.spawn() else {
            return PlaybackOutcome::Failed;
        };
        let started = Instant::now();
        loop {
            if !still_authorized() {
                let _ = child.kill();
                let _ = child.wait();
                return PlaybackOutcome::Revoked;
            }
            match child.try_wait() {
                Ok(Some(status)) => return if status.success() {
                    PlaybackOutcome::Finished
                } else {
                    PlaybackOutcome::Failed
                },
                Ok(None) => {
                    if started.elapsed() >= PLAYBACK_TIMEOUT {
                        let _ = child.kill();
                        let _ = child.wait();
                        return PlaybackOutcome::Failed;
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return PlaybackOutcome::Failed;
                }
            }
        }
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    #[cfg(unix)]
    {
        for dir in ["/usr/bin", "/usr/local/bin", "/bin"] {
            let candidate = Path::new(dir).join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

struct CueFiles {
    focus_move: PathBuf,
    confirm: PathBuf,
    back: PathBuf,
    tab_switch: PathBuf,
}

impl CueFiles {
    fn materialize() -> Option<Self> {
        let dir = std::env::temp_dir().join(format!("aurora-nav-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        let write = |cue: Cue| -> Option<PathBuf> {
            let path = dir.join(cue.filename());
            std::fs::write(&path, synthesize_wav(cue)).ok()?;
            Some(path)
        };
        Some(Self {
            focus_move: write(Cue::FocusMove)?,
            confirm: write(Cue::Confirm)?,
            back: write(Cue::Back)?,
            tab_switch: write(Cue::TabSwitch)?,
        })
    }

    fn path(&self, cue: Cue) -> &Path {
        match cue {
            Cue::FocusMove => &self.focus_move,
            Cue::Confirm => &self.confirm,
            Cue::Back => &self.back,
            Cue::TabSwitch => &self.tab_switch,
        }
    }
}

#[derive(Debug)]
struct QueuedCue {
    cue: Cue,
    queued_at: Instant,
    generation: u64,
    focus_generation: u64,
    ui_sounds_generation: u64,
    output_route: u64,
    owner: Option<InputPermit>,
}

impl QueuedCue {
    fn same_navigation(&self, other: &Self) -> bool {
        self.cue == other.cue && self.owner.as_ref().zip(other.owner.as_ref())
            .is_some_and(|(left, right)| left.same_navigation(right))
    }

    fn independent_navigation(&self, other: &Self) -> bool {
        self.owner.as_ref().zip(other.owner.as_ref())
            .is_some_and(|(left, right)| left.independent_navigation(right))
    }
}

/// At most two pending items. A verified adjacent movement may wait behind
/// its predecessor, never extend the predecessor's age or create an unbounded
/// high-rate queue. Unowned/ambiguous repeated input keeps the prior coalescer.
#[derive(Default)]
struct PendingCues {
    head: Option<QueuedCue>,
    successor: Option<QueuedCue>,
}

impl PendingCues {
    fn as_ref(&self) -> Option<&QueuedCue> { self.head.as_ref() }
    fn is_none(&self) -> bool { self.head.is_none() }
    fn take(&mut self) -> Option<QueuedCue> {
        let first = self.head.take();
        self.head = self.successor.take();
        first
    }
    fn retain(&mut self, mut keep: impl FnMut(&QueuedCue) -> bool) {
        if self.successor.as_ref().is_some_and(|item| !keep(item)) { self.successor = None; }
        if self.head.as_ref().is_some_and(|item| !keep(item)) { self.head = self.successor.take(); }
    }
    fn includes(&self, item: &QueuedCue) -> bool {
        [&self.head, &self.successor].into_iter().flatten().any(|old| old.same_navigation(item))
    }
}

struct Mailbox {
    pending: Mutex<PendingCues>,
    generation: AtomicU64,
    focus_generation: AtomicU64,
    ui_sounds_enabled: AtomicBool,
    ui_sounds_generation: AtomicU64,
    #[cfg(any(target_os = "linux", test))]
    output_generation: AtomicU64,
    output_blocked: AtomicBool,
    limiter: Mutex<RateLimiter>,
    backoff: Mutex<FailureBackoff>,
    available: AtomicBool,
    wake: Condvar,
}

impl Mailbox {
    fn new() -> Self {
        Self {
            pending: Mutex::new(PendingCues::default()),
            generation: AtomicU64::new(0),
            focus_generation: AtomicU64::new(0),
            ui_sounds_enabled: AtomicBool::new(true),
            ui_sounds_generation: AtomicU64::new(0),
            #[cfg(any(target_os = "linux", test))]
            output_generation: AtomicU64::new(0),
            output_blocked: AtomicBool::new(false),
            limiter: Mutex::new(RateLimiter::default()),
            backoff: Mutex::new(FailureBackoff::default()),
            available: AtomicBool::new(true),
            wake: Condvar::new(),
        }
    }

    fn observe_master_policy(&self, policy: PlaybackPolicy) -> u64 {
        if master_blocks(policy) {
            self.revoke_master();
        }
        self.master_generation()
    }

    fn observe_ui_sounds_preference(&self, enabled: bool) -> u64 {
        let prev = self.ui_sounds_enabled.swap(enabled, Ordering::AcqRel);
        if !enabled || prev != enabled {
            self.ui_sounds_generation.fetch_add(1, Ordering::AcqRel);
            self.revoke_master();
        }
        self.ui_sounds_generation.load(Ordering::Acquire)
    }

    fn master_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn current_output_route(&self) -> u64 {
        #[cfg(any(target_os = "linux", test))]
        {
            self.output_generation.load(Ordering::Acquire)
        }
        #[cfg(not(any(target_os = "linux", test)))]
        {
            0
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn observe_audio_readback(&self, output_route: Option<u64>, blocked: bool) {
        // The UI owns this publication, while the player may already hold a
        // cue. Fence both queued and taken work without waiting for its lock.
        if blocked {
            self.output_blocked.store(true, Ordering::Release);
        }
        let changed_route = output_route.is_some_and(|next| {
            self.output_generation.swap(next, Ordering::AcqRel) != next
        });
        if changed_route || blocked {
            self.revoke_master();
        }
        if !blocked {
            self.output_blocked.store(false, Ordering::Release);
        }
    }

    fn authorized(&self, item: &QueuedCue) -> bool {
        self.ui_sounds_enabled.load(Ordering::Acquire)
            && !self.output_blocked.load(Ordering::Acquire)
            && self.master_generation() == item.generation
            && self.ui_sounds_generation.load(Ordering::Acquire) == item.ui_sounds_generation
            && self.current_output_route() == item.output_route
            && (item.cue != Cue::FocusMove
                || self.focus_generation.load(Ordering::Acquire) == item.focus_generation)
            && item.owner.as_ref().is_none_or(InputPermit::current)
    }

    fn record_playback_outcome(&self, item: &QueuedCue, outcome: PlaybackOutcome, now: Instant) {
        self.record_playback_outcome_with(item, outcome, now, || self.backoff.lock().ok());
    }

    fn record_playback_outcome_with<'a>(
        &self,
        item: &QueuedCue,
        outcome: PlaybackOutcome,
        now: Instant,
        lock_backoff: impl FnOnce() -> Option<std::sync::MutexGuard<'a, FailureBackoff>>,
    ) {
        if !self.authorized(item) {
            return;
        }
        // Waiting for the backoff lock can cross a mute, route change, or
        // foreground retirement. Do not publish an old outcome afterwards.
        if let Some(mut backoff) = lock_backoff()
            && self.authorized(item)
        {
            match outcome {
                PlaybackOutcome::Finished => backoff.record_success_for(item.output_route),
                PlaybackOutcome::Failed => {
                    backoff.record_failure_for(item.output_route, now);
                }
                PlaybackOutcome::Revoked => {}
            }
        }
    }

    fn playable(&self, item: &QueuedCue, now: Instant) -> bool {
        self.authorized(item) && now.saturating_duration_since(item.queued_at) <= MAX_QUEUE_AGE
    }

    fn revoke_master(&self) {
        // Invalidate even if the worker already took the item or holds the
        // queue lock. Restoring an audible policy never revives the old item.
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut pending) = self.pending.try_lock() {
            pending.retain(|item| self.authorized(item));
        }
    }

    fn revoke_focus(&self) {
        self.focus_generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut pending) = self.pending.try_lock() {
            pending.retain(|item| self.authorized(item));
        }
    }

    #[cfg(test)]
    fn try_enqueue(&self, cue: Cue, now: Instant) -> bool {
        self.try_enqueue_owned(cue, now, None)
    }

    #[cfg(test)]
    fn try_enqueue_owned(&self, cue: Cue, now: Instant, owner: Option<InputPermit>) -> bool {
        self.try_enqueue_at(cue, now, now, owner)
    }

    /// Non-blocking enqueue for the UI thread: drops cleanly if the worker is
    /// available, PipeWire is in failure cooldown, rate-limited, or contended.
    fn try_enqueue_at(
        &self,
        cue: Cue,
        admitted_at: Instant,
        now: Instant,
        owner: Option<InputPermit>,
    ) -> bool {
        // An older owner's accepted input cannot borrow a post-mute generation
        // just because it reached the mailbox after another publisher's veto.
        let generation = owner.as_ref().map_or_else(
            || self.master_generation(),
            |owner| owner.master_generation,
        );
        let focus_generation = owner.as_ref().and_then(|permit| permit.focus_generation)
            .unwrap_or_else(|| self.focus_generation.load(Ordering::Acquire));
        let ui_sounds_generation = self.ui_sounds_generation.load(Ordering::Acquire);
        let output_route = self.current_output_route();
        let item = QueuedCue {
            cue, queued_at: admitted_at, generation, focus_generation, ui_sounds_generation, output_route, owner,
        };
        if !self.available.load(Ordering::Acquire) || !self.playable(&item, now) {
            return false;
        }
        match self.backoff.try_lock() {
            Ok(backoff) if backoff.is_cooling_down_for(output_route, now) => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
        if let Ok(mut pending) = self.pending.try_lock() {
            // A waiting repeat must neither move the head's timestamp nor
            // replace a live action. A stale or revoked slot holds no claim.
            if !self.authorized(&item) { return false; }
            pending.retain(|old| self.playable(old, now));
            if pending.includes(&item) { return false; }
            let append = cue == Cue::FocusMove && pending.successor.is_none()
                && pending.as_ref().is_some_and(|old| old.independent_navigation(&item));
            if !append && pending.as_ref().is_some_and(|old| cue == Cue::FocusMove || cue == old.cue) {
                return false;
            }
            match self.limiter.try_lock() {
                Ok(limiter) if limiter.can_allow_item(&item, now) => {}
                _ => return false,
            }
            let notify = pending.is_none();
            if append {
                pending.successor = Some(item);
            } else {
                // Preserve existing action priority; an incidental focus move
                // under the same logical ROOT input is not a separate action.
                pending.head = Some(item);
                pending.successor = None;
            }
            if notify {
                self.wake.notify_one();
            }
            true
        } else {
            false
        }
    }

    /// Only a live worker attempt spends the spawn budget. Discarded,
    /// superseded, expired or revoked reservations do not debit the limiter.
    fn admit_playback(&self, item: &QueuedCue, now: Instant) -> bool {
        self.limiter
            .lock()
            .is_ok_and(|mut limiter| self.playable(item, now) && limiter.allow_item(item, now))
    }
}

fn shared_mailbox() -> &'static Mailbox {
    static MAILBOX: OnceLock<Mailbox> = OnceLock::new();
    MAILBOX.get_or_init(Mailbox::new)
}

struct Player {
    mailbox: &'static Mailbox,
}

impl Player {
    fn global() -> Option<&'static Self> {
        static PLAYER: OnceLock<Option<Player>> = OnceLock::new();
        PLAYER
            .get_or_init(|| {
                let mailbox = shared_mailbox();
                let spawn_ok = std::thread::Builder::new()
                    .name("bp-nav-sound".into())
                    .spawn(move || worker_loop(mailbox))
                    .is_ok();
                if !spawn_ok {
                    mailbox.available.store(false, Ordering::Release);
                    return None;
                }
                Some(Player { mailbox })
            })
            .as_ref()
    }

    fn enqueue(&self, cue: Cue, admitted_at: Instant, owner: Option<InputPermit>) -> bool {
        self.mailbox.try_enqueue_at(cue, admitted_at, Instant::now(), owner)
    }
}

/// The worker owns setup and stays asleep when there is no admitted cue.
/// Cold setup is shared across routes, unlike playback failure cooldown.
trait WorkerIo {
    type Backend;
    type Files;

    fn now(&self) -> Instant;
    fn detect(&mut self) -> Option<Self::Backend>;
    fn materialize(&mut self) -> Option<Self::Files>;
    fn has_cue(&self, files: &Self::Files, cue: Cue) -> bool;
    fn play(
        &mut self,
        backend: &Self::Backend,
        files: &Self::Files,
        mailbox: &Mailbox,
        item: &QueuedCue,
    ) -> PlaybackOutcome;
}

struct LocalWorkerIo;

impl WorkerIo for LocalWorkerIo {
    type Backend = Backend;
    type Files = CueFiles;

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn detect(&mut self) -> Option<Backend> {
        Backend::detect()
    }

    fn materialize(&mut self) -> Option<CueFiles> {
        CueFiles::materialize()
    }

    fn has_cue(&self, files: &CueFiles, cue: Cue) -> bool {
        files.path(cue).is_file()
    }

    fn play(
        &mut self,
        backend: &Backend,
        files: &CueFiles,
        mailbox: &Mailbox,
        item: &QueuedCue,
    ) -> PlaybackOutcome {
        backend.play_file(
            files.path(item.cue),
            || mailbox.admit_playback(item, Instant::now()),
            || mailbox.authorized(item),
        )
    }
}

struct PlaybackWorker<I: WorkerIo> {
    io: I,
    backend: Option<I::Backend>,
    files: Option<I::Files>,
    setup_retry_after: Option<Instant>,
}

impl<I: WorkerIo> PlaybackWorker<I> {
    fn new(io: I) -> Self {
        Self { io, backend: None, files: None, setup_retry_after: None }
    }

    fn process(&mut self, mailbox: &Mailbox, item: QueuedCue) {
        let now = self.io.now();
        if !mailbox.playable(&item, now)
            || self.setup_retry_after.is_some_and(|until| now < until)
        {
            return;
        }
        if let Ok(backoff) = mailbox.backoff.lock()
            && backoff.is_cooling_down_for(item.output_route, now)
        {
            return;
        }
        if self.backend.is_none() {
            self.backend = self.io.detect();
            if self.backend.is_none() {
                self.setup_retry_after = Some(self.io.now() + INITIAL_FAILURE_BACKOFF);
                return;
            }
        }
        // Backend discovery itself can spend the entire queue lifetime.
        if !mailbox.playable(&item, self.io.now()) {
            return;
        }
        if self.files.as_ref().is_none_or(|files| !self.io.has_cue(files, item.cue)) {
            let Some(files) = self.io.materialize() else {
                let now = self.io.now();
                self.setup_retry_after = Some(now + INITIAL_FAILURE_BACKOFF);
                if self.files.is_some() {
                    mailbox.record_playback_outcome(&item, PlaybackOutcome::Failed, now);
                }
                return;
            };
            self.files = Some(files);
        }
        self.setup_retry_after = None;
        // Do not replay a cue that aged out or lost authority during setup.
        if !mailbox.playable(&item, self.io.now()) {
            return;
        }
        if let (Some(backend), Some(files)) = (&self.backend, &self.files) {
            let outcome = self.io.play(backend, files, mailbox, &item);
            mailbox.record_playback_outcome(&item, outcome, self.io.now());
        }
    }
}

fn wait_for_cue(mailbox: &Mailbox) -> Option<QueuedCue> {
    let mut guard = mailbox.pending.lock().ok()?;
    while guard.is_none() {
        guard = mailbox.wake.wait(guard).ok()?;
    }
    guard.take()
}

fn worker_loop(mailbox: &'static Mailbox) {
    let mut worker = PlaybackWorker::new(LocalWorkerIo);
    while let Some(item) = wait_for_cue(mailbox) {
        worker.process(mailbox, item);
    }
}

/// Play a UI navigation cue asynchronously if `policy` allows playback.
///
/// Respects the UI nav-sound toggle, Do Not Disturb, system mute, and 0%
/// volume; non-blocking, debounced/coalesced, and silently backs off if
/// PipeWire is temporarily unavailable.
pub fn play_with_policy(cue: Cue, policy: PlaybackPolicy) -> bool {
    if !policy.allows_playback() {
        if master_blocks(policy) { observe_master_policy(policy); }
        return false;
    }
    let direct = DIRECT_INPUT.with(|slot| slot.borrow().clone());
    if let Some(direct) = direct
        && direct.ctx.cumulative_frame_nr() == direct.frame
    {
        // A controller snapshot cannot override a newer veto, a repeated
        // paint or a nested viewport during the logical input frame.
        return direct.ctx.viewport_id() == direct.viewport
            && direct.ctx.cumulative_pass_nr() == direct.pass
            && current_input(&direct.ctx).is_some_and(|input| play_for_input(&direct.ctx, cue, input, true));
    }
    // Independent notification deliveries outside an input frame retain the
    // full-policy compatibility path; no stale same-frame owner can use it.
    submit_cue(cue, None)
}

/// The local controller-low-battery producer has its own event authority,
/// independent of whichever viewport owns navigation. Reuse the worker's
/// existing permit check both in the queue and just before backend playback.
#[derive(Default)]
pub(crate) struct ControllerNoticeSound(InputEpoch);

impl ControllerNoticeSound {
    pub(crate) fn revoke(&self) { self.0.revoke(); }

    fn permit(&self, master_generation: u64) -> InputPermit {
        self.0.permit(master_generation)
    }

    pub(crate) fn play(&self, policy: PlaybackPolicy) -> bool {
        if !policy.allows_playback() {
            self.revoke();
            return false;
        }
        submit_cue(Cue::Confirm, Some(self.permit(observe_master_policy(policy))))
    }
}

impl Drop for ControllerNoticeSound {
    fn drop(&mut self) { self.revoke(); }
}

fn submit_cue(cue: Cue, owner: Option<InputPermit>) -> bool {
    submit_cue_at(cue, owner, Instant::now())
}

fn submit_cue_at(cue: Cue, owner: Option<InputPermit>, admitted_at: Instant) -> bool {
    // The playback subprocess already mixes through the master sink.
    #[cfg(test)]
    if CAPTURED_CUES.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(cues) = slot.as_mut() {
            cues.push(cue);
            true
        } else {
            false
        }
    }) { return true; }
    let Some(player) = Player::global() else { return false; };
    player.enqueue(cue, admitted_at, owner)
}

/// Temporary compatibility for the separate Odin migration: a bool alone
/// authorizes no playback. A caller must supply the current full policy.
pub fn play(cue: Cue, _enabled: bool) -> bool {
    play_with_policy(cue, PlaybackPolicy::SILENT)
}

#[cfg(test)]
mod tests {
use crate::test_textures::FrameTextures;
    use super::*;

    fn audible() -> PlaybackPolicy {
        PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(60) }
    }



    #[test]
    fn m54o_hover_background_return_touch_and_fresh_pad_each_have_their_own_feedback() {
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let a = egui::Id::new("m54o-nav-a");
        let b = egui::Id::new("m54o-nav-b");
        let row = |y| egui::Rect::from_min_size(egui::pos2(25.0, y), egui::vec2(150.0, 40.0));
        let (ra, rb) = (row(28.0), row(90.0));
        let at = rb.center();
        let edge = |pressed| Event::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(4), id: TouchId(1), phase, pos: at, force: None,
        };
        let mapped_direction = |key, pressed| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE,
        };

        let mut current = a;
        let (_, cues) = record_test_cues(|| {
            for (index, (events, live, restored, speech, expected, expected_hover, expected_click)) in [
                (vec![], true, None, false, a, false, false),
                (vec![Event::PointerMoved(at)], true, None, false, b, true, false),
                (vec![Event::WindowFocused(false)], false, None, false, b, false, false),
                (vec![Event::WindowFocused(true), Event::PointerGone], true, Some(a), false, a, false, false),
                (vec![touch(TouchPhase::Start), Event::PointerMoved(at), edge(true)], true, None, false, b, false, false),
                (vec![touch(TouchPhase::End), edge(false)], true, None, false, b, false, true),
                (vec![mapped_direction(Key::ArrowUp, true)], true, None, false, a, false, false),
                (vec![mapped_direction(Key::ArrowUp, false), mapped_direction(Key::ArrowDown, true)], true, None, true, b, false, false),
                (vec![mapped_direction(Key::ArrowDown, false), mapped_direction(Key::ArrowUp, true)], true, None, false, a, false, false),
            ].into_iter().enumerate() {
                let start = CAPTURED_CUES.with(|slot| slot.borrow().as_ref().unwrap().len());
                let mut observed = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 240.0))),
                    time: Some(1.0 + index as f64 * 0.05),
                    events,
                    focused: live,
                    ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    begin_reader_feedback(ctx);
                    if !live {
                        finish_reader_feedback(ctx, false, false);
                        return;
                    }
                    {
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        let before = current;
                        let direction = ctx.input(|i| {
                            if i.key_pressed(Key::ArrowUp) { Some(a) }
                            else if i.key_pressed(Key::ArrowDown) { Some(b) }
                            else { None }
                        });
                        let pointer_motion = ctx.input(|i| {
                            i.events.iter().any(|e| matches!(e, Event::PointerMoved(_)))
                        });
                        let first = ui.interact(ra, a, egui::Sense::click());
                        let second = ui.interact(rb, b, egui::Sense::click());
                        let clicked = second.clicked();
                        let hover = pointer_motion && second.hovered() && !clicked;
                        current = direction.or(restored)
                            .or((hover || clicked).then_some(b)).unwrap_or(before);
                        if clicked {
                            let _ = play_generic_focus_confirm(ctx);
                        }
                        if verified_focus_move(direction.is_some(), before != current, Some(before), Some(current)) {
                            let _ = play_input_cue(ctx, Cue::FocusMove, policy.allows_playback());
                            let _ = play_with_policy(Cue::FocusMove, policy); // same settled move, second caller
                        }
                        observed = Some((current, hover, clicked, first.clicked()));
                    }
                    finish_reader_feedback(ctx, live, speech);
                    finish_reader_feedback(ctx, live, false); // same retained frame cannot flush twice
                });
                textures.finish(&mut out);
                assert_eq!(current, expected, "logical row at frame {index}");
                let expected_cues: &[_] = match index {
                    5 => &[Cue::Confirm],
                    6 | 8 => &[Cue::FocusMove],
                    _ => &[],
                };
                CAPTURED_CUES.with(|slot| {
                    assert_eq!(&slot.borrow().as_ref().unwrap()[start..], expected_cues,
                        "feedback at logical frame {index}");
                });
                if live {
                    let (_, hover, click, other_click) = observed.expect("foreground frame");
                    if index != 4 { // touch down can own hover depending on platform pointer emulation
                        assert_eq!(hover, expected_hover, "actual mouse hover at frame {index}");
                    }
                    assert_eq!(click, expected_click, "actual pointer activation at frame {index}");
                    assert!(!other_click);
                }
            }
        });
        assert_eq!(cues, [Cue::Confirm, Cue::FocusMove, Cue::FocusMove]);
    }


    #[test]
    fn m57e_mapped_repeat_disabled_target_back_and_next_valid_action_are_distinct() {
        use egui::{Event, Key, Modifiers, PointerButton, Rect, Sense, pos2, vec2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let ids = [egui::Id::new("m57e-origin"), egui::Id::new("m57e-disabled"),
            egui::Id::new("m57e-next"), egui::Id::new("m57e-overlay-tail")];
        let row = |i| Rect::from_min_size(pos2(30.0, 25.0 + i as f32 * 44.0), vec2(180.0, 38.0));
        let key = |key, pressed, repeat| Event::Key {
            key, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };
        let disabled = row(1).center();
        let point = |pressed| Event::PointerButton {
            pos: disabled, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        // The fixture represents the already-mapped direction and settled
        // focus reported by the parent. It never reads a controller or plays
        // audio. Disabled target admission is the actual egui response.
        let mut focus = ids[0];
        let mut overlay = true;
        let (_, cues) = record_test_cues(|| {
            for (step, (events, proposed, root_repeat_fenced, expected)) in [
                (vec![], 0, false, None),
                (vec![key(Key::ArrowDown, true, false)], 1, false, None),
                (vec![key(Key::ArrowDown, true, true), Event::PointerMoved(disabled), point(true)], 1, false, None),
                (vec![key(Key::ArrowDown, true, true), point(false), Event::PointerGone], 2, false, Some(Cue::FocusMove)),
                (vec![key(Key::ArrowDown, true, true)], 2, false, None),
                (vec![key(Key::ArrowDown, true, true), key(Key::Escape, true, false)], 3, false, Some(Cue::Back)),
                (vec![key(Key::Escape, false, false), key(Key::ArrowDown, true, true)], 2, true, None),
                (vec![key(Key::ArrowDown, false, false)], 0, true, None),
                (vec![key(Key::ArrowDown, true, false)], 2, false, Some(Cue::FocusMove)),
                (vec![key(Key::ArrowDown, false, false), key(Key::Enter, true, false)], 2, false, Some(Cue::Confirm)),
            ].into_iter().enumerate() {
                let n = CAPTURED_CUES.with(|slot| slot.borrow().as_ref().unwrap().len());
                let mut frame = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 280.0))),
                    time: Some(1.0 + step as f64 * 0.1), focused: true, events, ..Default::default()
                }, |ui| {
                    let context = ui.ctx().clone();
                    let ctx = &context;
                    begin_reader_feedback(ctx);
                    {
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        let responses = ids.iter().enumerate().map(|(i, id)| {
                            ui.add_enabled_ui(i != 1, |ui| ui.interact(row(i), *id, Sense::click())).inner
                        }).collect::<Vec<_>>();
                        assert!(!responses[1].enabled());
                        assert!(!responses[1].clicked(), "disabled pointer release cannot own Confirm");
                        assert!(!play_input_cue(ctx, Cue::Confirm, responses[1].enabled()));
                        let before = focus;
                        let directional = ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !root_repeat_fenced;
                        if directional && responses[proposed].enabled() {
                            focus = ids[proposed];
                        }
                        // A direction may exist without an accepted focus change.
                        // Two readers of one action use the real per-frame cue mask.
                        if verified_focus_move(directional, directional, Some(before), Some(focus)) {
                            assert!(play_input_cue(ctx, Cue::FocusMove, policy.allows_playback()));
                            assert!(!play_with_policy(Cue::FocusMove, policy));
                        }
                        if ctx.input(|i| i.key_pressed(Key::Escape)) && overlay {
                            assert!(play_input_cue(ctx, Cue::Back, true));
                            assert!(!play_with_policy(Cue::Back, policy));
                            overlay = false;
                            focus = ids[0]; // parent restore is not a second action
                            seal_input_handoff(ctx);
                            assert!(!play_input_cue(ctx, Cue::FocusMove, true));
                            assert!(!play_with_policy(Cue::Confirm, policy));
                        }
                        if ctx.input(|i| i.key_pressed(Key::Enter)) && !overlay
                            && responses[proposed].enabled() && focus == ids[proposed] {
                            assert!(play_input_cue(ctx, Cue::Confirm, true));
                            assert!(!play_generic_focus_confirm(ctx));
                        }
                    }
                    finish_reader_feedback(ctx, true, false);
                    finish_reader_feedback(ctx, true, false);
                });
                textures.finish(&mut frame);
                CAPTURED_CUES.with(|slot| {
                    let expected = expected.into_iter().collect::<Vec<_>>();
                    assert_eq!(&slot.borrow().as_ref().unwrap()[n..], expected.as_slice(),
                        "logical frame {step}: no disabled/boundary/retired repeat cue or doubled Back");
                });
            }
        });
        assert_eq!(focus, ids[2]);
        assert_eq!(cues, [Cue::FocusMove, Cue::Back, Cue::FocusMove, Cue::Confirm]);
    }

    #[test]
    fn m49u_retained_feedback_after_touch_release_and_held_pad_boundary() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        let point = egui::pos2(40.0, 40.0);
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(2),
            id: TouchId(1),
            phase,
            pos: point,
            force: None,
        };
        let pointer = |pressed| Event::PointerButton {
            pos: point,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let (_, cues) = record_test_cues(|| {
            for (events, direction, before, after, confirm) in [
                (vec![], true, 1, 2, false),
                (vec![touch(TouchPhase::Start), Event::PointerMoved(point), pointer(true)], false, 2, 4, false),
                (vec![touch(TouchPhase::End), pointer(false), Event::PointerGone], true, 4, 5, true),
                (vec![], true, 5, 5, false),
                (vec![], true, 5, 3, false),
            ] {
                let mut observed = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    events, focused: true, ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    begin_reader_feedback(ctx);
                    let (first, repeated, generic, explicit) = {
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        let tick = || verified_focus_move(direction, true, Some(before), Some(after))
                            && play_with_policy(Cue::FocusMove, policy);
                        (tick(), tick(),
                            confirm && play_generic_focus_confirm(ctx),
                            confirm && play_input_cue(ctx, Cue::Confirm, true))
                    };
                    finish_reader_feedback(ctx, true, false);
                    finish_reader_feedback(ctx, true, false);
                    observed = Some((first, repeated, generic, explicit));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(observed, Some((direction && before != after, false, confirm, confirm)));
            }
        });
        assert_eq!(cues, [Cue::FocusMove, Cue::Confirm, Cue::FocusMove]);
    }

    #[test]
    fn m48v_departed_worker_failure_cannot_debounce_a_fresh_confirm_after_unmute() {
        let mailbox = Mailbox::new();
        let owner = InputEpoch::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let permit = |frame| owner.permit(mailbox.master_generation())
            .with_navigation(frame, mailbox.focus_generation.load(Ordering::Acquire));
        mailbox.observe_audio_readback(Some(17), false);

        assert!(mailbox.try_enqueue_owned(Cue::Back, at(0), Some(permit(1))));
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(1), Some(permit(2))));
        // Holding the queue at the fence leaves both reservations physically
        // pending. Only the navigation action owns the transition.
        {
            let pending = mailbox.pending.lock().unwrap();
            mailbox.revoke_focus();
            assert!(mailbox.authorized(pending.head.as_ref().unwrap()));
            assert!(!mailbox.authorized(pending.successor.as_ref().unwrap()));
        }
        let action = wait_for_cue(&mailbox).unwrap();
        assert_eq!(action.cue, Cue::Back);
        assert!(mailbox.admit_playback(&action, at(2)));
        let departed_move = wait_for_cue(&mailbox).unwrap();
        assert!(!mailbox.admit_playback(&departed_move, at(2)));

        let mut cutover = false;
        mailbox.record_playback_outcome_with(&action, PlaybackOutcome::Failed, at(3), || {
            // Deterministic scheduling point: the old outcome is ready, but
            // the route's cooldown lock has not been acquired yet.
            cutover = true;
            mailbox.observe_audio_readback(Some(17), true);
            mailbox.observe_audio_readback(Some(17), false);
            mailbox.backoff.lock().ok()
        });
        assert!(cutover);
        assert!(!mailbox.authorized(&action));
        assert!(!mailbox.backoff.lock().unwrap().is_cooling_down_for(17, at(4)),
            "retired outcome must not cool down the still-current route");
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(4), Some(permit(3))));
        let current = wait_for_cue(&mailbox).unwrap();
        assert_eq!(current.cue, Cue::Confirm);
        assert!(mailbox.admit_playback(&current, at(4)));
        assert!(mailbox.pending.lock().unwrap().is_none());
    }

    #[test]
    fn m46c_direction_repeat_popup_then_output_recovery_never_replays_old_cues() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mailbox = Mailbox::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        mailbox.observe_audio_readback(Some(11), false);

        let repeat = |ctx: &egui::Context, first: u32| {
            for step in 0..3 {
                assert!(verified_focus_move(true, true, Some(first + step), Some(first + step + 1)));
                assert_eq!(play_input_cue(ctx, Cue::FocusMove, true), step == 0);
            }
            assert!(!verified_focus_move(true, true, Some(first + 3), Some(first + 3)));
        };
        let publish = |ctx: &egui::Context| {
            set_input_policy_observing_master(ctx, audible(), |policy| mailbox.observe_master_policy(policy))
        };
        let mut old = None;
        let mut fresh = None;
        let (_, cues) = record_test_cues(|| {
            let mut frame = |mut paint: Box<dyn FnMut(&egui::Context) + '_>| {
                let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    begin_reader_feedback(ctx);
                    {
                        let _frame = input_frame(ctx);
                        paint(ctx);
                    }
                    finish_reader_feedback(ctx, true, false);
                    finish_reader_feedback(ctx, true, false); // duplicate settlement is inert
                });
                textures.finish(&mut out);
            };
            frame(Box::new(|ctx| {
                assert_eq!(publish(ctx), audible());
                old = current_input(ctx).map(|input| input.permit);
                repeat(ctx, 10);
            }));
            let old = old.take().unwrap();
            // Bridge the event-only UI capture into the real synthetic queue,
            // without invoking the worker, backend, or cue-file setup.
            assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(0), Some(old.clone())));
            let taken = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(mailbox.authorized(&taken));
            frame(Box::new(|ctx| {
                assert_eq!(publish(ctx), audible());
                repeat(ctx, 30);
                let waiting = current_input(ctx).unwrap().permit;
                assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(9), Some(waiting)));
                {
                    let _popup = mute_input_scope(ctx);
                    assert_eq!(publish(ctx), PlaybackPolicy::SILENT);
                    assert!(!play_input_cue(ctx, Cue::FocusMove, true));
                    assert!(!play_with_policy(Cue::FocusMove, audible()));
                    assert!(!mailbox.authorized(&taken));
                    // An unknown route must revoke existing work even while
                    // the worker owns the queue lock.
                    let pending = mailbox.pending.lock().unwrap();
                    mailbox.observe_audio_readback(None, true);
                    assert!(!mailbox.authorized(pending.as_ref().unwrap()));
                }
                assert!(!play_input_cue(ctx, Cue::Confirm, true)); // closed, same logical frame
            }));
            let expired = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(!mailbox.admit_playback(&taken, at(10)));
            assert!(!mailbox.admit_playback(&expired, at(10)));
            assert!(!mailbox.try_enqueue_owned(Cue::FocusMove, at(10), Some(old.clone())));

            mailbox.observe_audio_readback(Some(12), true); // known answer, still muted
            assert!(!mailbox.try_enqueue(Cue::FocusMove, at(11)));
            mailbox.observe_audio_readback(Some(12), false);
            assert!(!mailbox.try_enqueue_owned(Cue::FocusMove, at(12), Some(old)));
            frame(Box::new(|ctx| {
                assert_eq!(publish(ctx), audible());
                fresh = current_input(ctx).map(|input| input.permit);
                repeat(ctx, 60);
            }));
        });
        assert_eq!(cues, [Cue::FocusMove, Cue::FocusMove]);
        // Revoked pre-handoff attempts spent no budget. The one current event
        // is fresh both in UI and in the route-specific mailbox.
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(12), fresh));
        let current = mailbox.pending.lock().unwrap().take().unwrap();
        assert_eq!(current.output_route, 12);
        assert!(mailbox.admit_playback(&current, at(12)));
        assert!(!mailbox.playable(&current, at(12) + MAX_QUEUE_AGE + Duration::from_millis(1)));
    }

    #[test]
    fn m46c_repeat_admission_drops_without_waiting_for_worker_locks() {
        let mailbox = Mailbox::new();
        let now = Instant::now();
        enum Contention<'a> {
            Pending(std::sync::MutexGuard<'a, PendingCues>),
            Limiter(std::sync::MutexGuard<'a, RateLimiter>),
            Backoff(std::sync::MutexGuard<'a, FailureBackoff>),
        }
        for index in 0..3 {
            let guard = match index {
                0 => Contention::Pending(mailbox.pending.lock().unwrap()),
                1 => Contention::Limiter(mailbox.limiter.lock().unwrap()),
                _ => Contention::Backoff(mailbox.backoff.lock().unwrap()),
            };
            std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::channel();
                let mailbox = &mailbox;
                scope.spawn(move || tx.send(mailbox.try_enqueue(Cue::FocusMove, now)).unwrap());
                let result = rx.recv_timeout(Duration::from_secs(2));
                // Release before asserting so an accidental blocking
                // implementation reports a failed assertion, not a deadlock.
                match guard {
                    Contention::Pending(held) => drop(held),
                    Contention::Limiter(held) => drop(held),
                    Contention::Backoff(held) => drop(held),
                }
                assert_eq!(result, Ok(false));
            });
        }
        assert!(mailbox.pending.lock().unwrap().is_none());
        assert!(mailbox.try_enqueue(Cue::FocusMove, now));
        let current = mailbox.pending.lock().unwrap().take().unwrap();
        assert!(mailbox.admit_playback(&current, now));
    }

    #[test]
    fn retained_root_prefers_touch_action_over_same_frame_pad_tick_in_either_order() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let (_, cues) = record_test_cues(|| {
            for controller_first in [true, false] {
                let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    begin_reader_feedback(ctx);
                    {
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        let controller = || play_with_policy(Cue::FocusMove, policy);
                        let touch = || play_input_cue(ctx, Cue::Confirm, true);
                        if controller_first {
                            assert!(controller());
                            assert!(touch());
                        } else {
                            assert!(touch());
                            assert!(controller());
                        }
                        assert!(!controller()); // nominally the same accepted focus change
                    }
                    finish_reader_feedback(ctx, true, false);
                });
                textures.finish(&mut out);
            }
            // A direction that did not move has no submitted cue at all.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                begin_reader_feedback(ctx);
                {
                    let _frame = input_frame(ctx);
                    set_input_policy(ctx, audible());
                }
                finish_reader_feedback(ctx, true, false);
            });
            textures.finish(&mut out);
        });
        assert_eq!(cues, [Cue::Confirm, Cue::Confirm]);
    }

    #[test]
    fn m28k_retained_root_plays_one_terminal_action_in_either_order_and_fresh_confirm_next_frame() {
        let ctx = egui::Context::default();
        let (_, cues) = record_test_cues(|| {
            for (terminal, confirm_first) in [(Cue::Back, true), (Cue::Back, false),
                (Cue::TabSwitch, true), (Cue::TabSwitch, false)] {
                let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    begin_reader_feedback(ctx);
                    {
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        let (first, second) = if confirm_first {
                            (Cue::Confirm, terminal)
                        } else {
                            (terminal, Cue::Confirm)
                        };
                        assert!(play_input_cue(ctx, Cue::FocusMove, true));
                        assert!(play_with_policy(first, policy));
                        assert!(play_input_cue(ctx, second, true));
                        assert!(!play_with_policy(terminal, policy)); // generic duplicate
                    }
                    finish_reader_feedback(ctx, true, false);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                begin_reader_feedback(ctx);
                {
                    let _frame = input_frame(ctx);
                    let policy = set_input_policy(ctx, audible());
                    assert!(play_with_policy(Cue::Confirm, policy));
                }
                finish_reader_feedback(ctx, true, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        });
        assert_eq!(cues, [Cue::Back, Cue::Back, Cue::TabSwitch, Cue::TabSwitch, Cue::Confirm]);
    }

    #[test]
    fn m28k_audio_readback_fences_queued_and_taken_cues_without_spending_budget() {
        let mailbox = Mailbox::new();
        let owner = InputEpoch::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let permit = |frame| owner.permit(mailbox.master_generation())
            .with_navigation(frame, mailbox.focus_generation.load(Ordering::Acquire));
        let take = || mailbox.pending.lock().unwrap().take().unwrap();

        mailbox.observe_audio_readback(Some(11), false);
        let retained = permit(1);
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(0), Some(retained.clone())));
        let taken = take();
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(1), Some(permit(2))));
        mailbox.observe_audio_readback(Some(11), false);
        assert!(mailbox.authorized(&taken)); // unchanged audible readback is stable
        {
            let pending = mailbox.pending.lock().unwrap();
            mailbox.observe_audio_readback(Some(12), false);
            assert!(!mailbox.authorized(pending.as_ref().unwrap()));
        }
        assert!(!mailbox.admit_playback(&taken, at(2)));
        assert!(!mailbox.admit_playback(&take(), at(2)));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, at(2), Some(retained)));

        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(3), Some(permit(3))));
        let playing = take();
        assert!(mailbox.admit_playback(&playing, at(3)));
        mailbox.observe_audio_readback(Some(12), true);
        assert!(!mailbox.authorized(&playing));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, at(4), Some(permit(4))));
        assert!(!mailbox.try_enqueue(Cue::Back, at(4)));
        mailbox.observe_audio_readback(Some(13), false); // A -> B -> A, new witness
        assert!(!mailbox.authorized(&playing));
        // Late outcomes from the retired route cannot mutate the new route's backoff.
        mailbox.record_playback_outcome(&playing, PlaybackOutcome::Failed, at(5));
        assert!(mailbox.try_enqueue_owned(Cue::Back, at(5), Some(permit(5))));
        assert!(mailbox.admit_playback(&take(), at(5)));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, at(6), Some(permit(6))));
    }

    #[test]
    fn m29ye_ui_sounds_off_retires_staged_and_taken_cues() {
        let ctx = egui::Context::default();
        let mailbox = Mailbox::new();
        let t0 = Instant::now();
        let owner = InputEpoch::default();

        // Queued and already-dequeued cues exist before the user disables UI sounds.
        let prior_permit = owner.permit(mailbox.master_generation());
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, t0, Some(prior_permit.clone())));
        let taken = mailbox.pending.lock().unwrap().take().unwrap();
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, t0 + FOCUS_DEBOUNCE, Some(prior_permit.clone())));
        assert!(mailbox.authorized(&taken));

        // Same retained ROOT frame: stage a cue, then persist Off -> settle must emit nothing
        // and retire both queued and already-dequeued cues.
        let (_, cues_off) = record_test_cues(|| {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                begin_reader_feedback(ctx);
                {
                    let _frame = input_frame(ctx);
                    set_input_policy(ctx, audible());
                    assert!(play_with_policy(Cue::Confirm, audible()));
                    publish_ui_sounds_preference_on(ctx, false, Some(&mailbox));
                    // Same frame after Off cannot stage another cue.
                    assert!(!play_with_policy(Cue::Back, audible()));
                }
                finish_reader_feedback(ctx, true, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        });
        assert!(cues_off.is_empty(), "same-frame staged cue must be retired when UI sounds turn Off");
        assert!(!mailbox.authorized(&taken));
        assert!(mailbox.pending.lock().unwrap().is_none());
        assert!(!mailbox.try_enqueue_owned(Cue::Back, t0 + Duration::from_millis(60), Some(prior_permit.clone())));

        // Turning back On cannot revive old cues or permits; only fresh input can emit.
        publish_ui_sounds_preference_on(&ctx, true, Some(&mailbox));
        assert!(!mailbox.authorized(&taken));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, t0 + Duration::from_millis(70), Some(prior_permit)));

        // Failed save does not call publish_ui_sounds_preference_on: staged cue settles normally.
        let (_, cues_on) = record_test_cues(|| {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                begin_reader_feedback(ctx);
                {
                    let _frame = input_frame(ctx);
                    set_input_policy(ctx, audible());
                    assert!(play_with_policy(Cue::Confirm, audible()));
                }
                finish_reader_feedback(ctx, true, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        });
        assert_eq!(cues_on, [Cue::Confirm]);
        let fresh_permit = owner.permit(mailbox.master_generation());
        assert!(mailbox.try_enqueue_owned(Cue::Back, t0 + Duration::from_millis(80), Some(fresh_permit)));
    }

    struct SyntheticWorkerIo<'a> {
        mailbox: &'a Mailbox,
        now: Instant,
        backend_ready: bool,
        files_ready: bool,
        materialize_delay: Duration,
        invalidate_during_setup: Option<Option<u64>>,
        probes: usize,
        materializations: usize,
        played: Vec<(Cue, u64)>,
    }

    impl<'a> SyntheticWorkerIo<'a> {
        fn new(mailbox: &'a Mailbox, now: Instant) -> Self {
            Self {
                mailbox, now, backend_ready: true, files_ready: true,
                materialize_delay: Duration::ZERO, invalidate_during_setup: None,
                probes: 0, materializations: 0, played: Vec::new(),
            }
        }
    }

    impl WorkerIo for SyntheticWorkerIo<'_> {
        type Backend = ();
        type Files = ();

        fn now(&self) -> Instant { self.now }

        fn detect(&mut self) -> Option<()> {
            self.probes += 1;
            self.backend_ready.then_some(())
        }

        fn materialize(&mut self) -> Option<()> {
            self.materializations += 1;
            self.now += self.materialize_delay;
            if let Some(route) = self.invalidate_during_setup.take() {
                self.mailbox.observe_audio_readback(route, route.is_none());
            }
            self.files_ready.then_some(())
        }

        fn has_cue(&self, _: &(), _: Cue) -> bool { true }

        fn play(&mut self, _: &(), _: &(), mailbox: &Mailbox, item: &QueuedCue) -> PlaybackOutcome {
            if !mailbox.admit_playback(item, self.now) || !mailbox.authorized(item) {
                return PlaybackOutcome::Revoked;
            }
            self.played.push((item.cue, item.output_route));
            PlaybackOutcome::Finished
        }
    }

    fn process_admitted(worker: &mut PlaybackWorker<SyntheticWorkerIo<'_>>, cue: Cue) {
        let mailbox = worker.io.mailbox;
        assert!(mailbox.try_enqueue(cue, worker.io.now));
        assert!(!mailbox.pending.lock().unwrap().is_none());
        worker.process(mailbox, wait_for_cue(mailbox).unwrap());
        assert!(mailbox.pending.lock().unwrap().is_none());
    }

    #[test]
    fn w53_nav_worker_cold_setup_recovers_only_for_fresh_admitted_cues() {
        let mailbox = Mailbox::new();
        mailbox.observe_audio_readback(Some(10), false);
        let start = Instant::now();
        let mut worker = PlaybackWorker::new(SyntheticWorkerIo::new(&mailbox, start));
        worker.io.backend_ready = false;
        process_admitted(&mut worker, Cue::Confirm);
        assert_eq!((worker.io.probes, worker.io.materializations), (1, 0));

        // Even switching outputs cannot spin the shared setup before its retry window.
        worker.io.now = start + Duration::from_millis(100);
        mailbox.observe_audio_readback(Some(11), false);
        process_admitted(&mut worker, Cue::Back);
        assert_eq!((worker.io.probes, worker.io.materializations), (1, 0));

        worker.io.now = start + INITIAL_FAILURE_BACKOFF;
        worker.io.backend_ready = true;
        worker.io.files_ready = false;
        process_admitted(&mut worker, Cue::FocusMove);
        assert_eq!((worker.io.probes, worker.io.materializations), (2, 1));

        worker.io.files_ready = true;
        worker.io.now += Duration::from_millis(100);
        process_admitted(&mut worker, Cue::Back);
        assert_eq!((worker.io.probes, worker.io.materializations), (2, 1));

        // Successful but slow preparation may warm the backend, never play stale input.
        worker.io.now = start + INITIAL_FAILURE_BACKOFF * 2;
        worker.io.materialize_delay = MAX_QUEUE_AGE + Duration::from_millis(1);
        process_admitted(&mut worker, Cue::Confirm);
        assert_eq!((worker.io.probes, worker.io.materializations), (2, 2));
        assert!(worker.io.played.is_empty());

        process_admitted(&mut worker, Cue::TabSwitch);
        assert_eq!(worker.io.played, [(Cue::TabSwitch, 11)]);
        assert!(!mailbox.try_enqueue(Cue::TabSwitch, worker.io.now));
        assert!(mailbox.pending.lock().unwrap().is_none());
    }

    #[test]
    fn w53_nav_worker_setup_drops_muted_and_rebound_cues() {
        for route_change in [None, Some(12)] {
            let mailbox = Mailbox::new();
            mailbox.observe_audio_readback(Some(11), false);
            let mut worker = PlaybackWorker::new(SyntheticWorkerIo::new(&mailbox, Instant::now()));
            worker.io.invalidate_during_setup = Some(route_change);
            process_admitted(&mut worker, Cue::Confirm);
            assert_eq!((worker.io.probes, worker.io.materializations), (1, 1));
            assert!(worker.io.played.is_empty());

            let current_route = route_change.unwrap_or(11);
            if route_change.is_none() {
                assert!(!mailbox.try_enqueue(Cue::Back, worker.io.now));
                mailbox.observe_audio_readback(Some(current_route), false);
            }
            process_admitted(&mut worker, Cue::Back);
            assert_eq!(worker.io.played, [(Cue::Back, current_route)]);
            assert_eq!((worker.io.probes, worker.io.materializations), (1, 1));
        }
    }

    #[test]
    fn m29ye_nav_route_recovery_keeps_current_only_and_partitions_backoff() {
        let mailbox = Mailbox::new();
        let owner = InputEpoch::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let permit = |frame| owner.permit(mailbox.master_generation())
            .with_navigation(frame, mailbox.focus_generation.load(Ordering::Acquire));
        let take = || mailbox.pending.lock().unwrap().take().unwrap();

        // Confirmed endpoint A (route 10): inventory changes of unrelated B keep route 10 unchanged.
        mailbox.observe_audio_readback(Some(10), false);
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(0), Some(permit(1))));
        let taken_a = take();
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(1), Some(permit(2))));
        mailbox.observe_audio_readback(Some(10), false);
        assert!(mailbox.authorized(&taken_a));
        assert!(mailbox.authorized(mailbox.pending.lock().unwrap().as_ref().unwrap()));

        // A fails and enters cooldown; switching through unknown retires all old cues on A.
        mailbox.record_playback_outcome(&taken_a, PlaybackOutcome::Failed, at(10));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, at(50), Some(permit(3))));
        mailbox.observe_audio_readback(None, true);
        assert!(!mailbox.authorized(&taken_a));
        assert!(mailbox.pending.lock().unwrap().is_none());

        // Returning to same A via A -> unknown -> A jitter cannot bypass A's cooldown.
        mailbox.observe_audio_readback(Some(10), false);
        assert!(!mailbox.authorized(&taken_a));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, at(60), Some(permit(4))));

        // Switching to confirmed B (route 20) gets its own backoff partition and allows a fresh cue.
        mailbox.observe_audio_readback(Some(20), false);
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(70), Some(permit(5))));
        let taken_b = take();
        assert!(mailbox.admit_playback(&taken_b, at(70)));

        // Late Finished/Failed outcomes from A are isolated and cannot touch B or clear A's backoff.
        mailbox.record_playback_outcome(&taken_a, PlaybackOutcome::Finished, at(80));
        mailbox.record_playback_outcome(&taken_a, PlaybackOutcome::Failed, at(80));
        assert!(mailbox.backoff.lock().unwrap().is_cooling_down_for(10, at(80)));
        assert!(!mailbox.backoff.lock().unwrap().is_cooling_down_for(20, at(80)));
        // Rate limiter and TTL remain active on B.
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(75), Some(permit(6))));
        assert!(!mailbox.playable(&taken_b, at(70) + MAX_QUEUE_AGE + Duration::from_millis(1)));
    }

    #[test]
    fn root_blur_without_new_policy_retires_only_its_old_owner() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mailbox = Mailbox::new();
        let unrelated_epoch = InputEpoch::default();
        let t = Instant::now();
        let (_, cues) = record_test_cues(|| {
            let mut previous = None;
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                begin_reader_feedback(ctx);
                {
                    let _frame = input_frame(ctx);
                    set_input_policy(ctx, audible());
                    previous = current_input(ctx).map(|s| s.permit);
                }
                finish_reader_feedback(ctx, true, false);
            });
            textures.finish(&mut out);
            let previous = previous.unwrap();
            assert!(mailbox.try_enqueue_owned(Cue::Confirm, t, Some(previous.clone())));
            let dequeued = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(mailbox.try_enqueue_owned(Cue::FocusMove, t, Some(previous)));
            let unrelated = unrelated_epoch.permit(mailbox.master_generation());

            let mut out = ctx.run_ui(egui::RawInput { focused: false, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                begin_reader_feedback(ctx);
                finish_reader_feedback(ctx, false, false); // no set_input_policy on early exit
            });
            textures.finish(&mut out);

            assert!(!mailbox.authorized(&dequeued));
            assert!(!mailbox.authorized(mailbox.pending.lock().unwrap().as_ref().unwrap()));
            assert!(unrelated.current());
            assert_eq!(mailbox.master_generation(), unrelated.master_generation);
        });
        assert!(cues.is_empty());
    }

    #[test]
    fn w52_verified_focus_move_rejects_boundaries_and_automatic_corrections_but_keeps_first_real_edge() {
        assert!(!verified_focus_move(false,true,Some(1),Some(2)));
        assert!(!verified_focus_move(true,false,Some(1),Some(2)));
        assert!(!verified_focus_move(true,true,Some(1),Some(1)));
        assert!(!verified_focus_move(true,true,Some(1),None));
        assert!(verified_focus_move(true,true,None,Some(1)));
        assert!(verified_focus_move(true,true,Some(1),Some(2)));
        assert!(verified_focus_move(true,true,Some(2),Some(3)));
    }

    #[test]
    fn w52_two_independent_navigation_frames_survive_without_duplicate_tick_or_timestamp_rewrite() {
        let mb = Mailbox::new();
        let epoch = InputEpoch::default();
        let t = Instant::now();
        let step = |frame| epoch.permit(mb.master_generation())
            .with_navigation(frame, mb.focus_generation.load(Ordering::Acquire));
        let dt = Duration::from_micros(8_333);
        assert!(mb.try_enqueue_owned(Cue::FocusMove, t, Some(step(9))));
        assert!(!mb.try_enqueue_owned(Cue::FocusMove,t + dt/2,Some(step(9))));
        assert!(mb.try_enqueue_owned(Cue::FocusMove,t + dt,Some(step(10))));
        assert!(!mb.try_enqueue_owned(Cue::FocusMove,t + dt*2,Some(step(11))));
        let first=mb.pending.lock().unwrap().take().unwrap();
        let second=mb.pending.lock().unwrap().take().unwrap();
        assert_eq!((first.queued_at,second.queued_at),(t,t+dt));
        assert!(mb.admit_playback(&first,t+dt));
        assert!(!mb.try_enqueue_owned(Cue::FocusMove,t+dt,Some(step(9))));
        assert!(mb.admit_playback(&second,t+dt*2));
        assert!(!mb.try_enqueue_owned(Cue::FocusMove,t+dt*2,Some(step(10))));
        assert!(mb.try_enqueue_owned(Cue::FocusMove,t+dt*3,Some(step(11))));
    }

    #[test]
    fn late_focus_frames_never_replay_after_a_later_move_or_action() {
        let mailbox = Mailbox::new();
        let epoch = InputEpoch::default();
        let start = Instant::now();
        let ticket = |frame| epoch.permit(mailbox.master_generation())
            .with_navigation(frame, mailbox.focus_generation.load(Ordering::Acquire));
        let at = |ms| start + Duration::from_millis(ms);
        let take = || mailbox.pending.lock().unwrap().take().unwrap();

        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(0), Some(ticket(11))));
        // A stale frame must not be treated as the forward successor.
        assert!(!mailbox.try_enqueue_owned(Cue::FocusMove, at(1), Some(ticket(10))));
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(8), Some(ticket(12))));
        assert!(mailbox.admit_playback(&take(), at(8)));
        assert!(mailbox.admit_playback(&take(), at(9)));
        assert!(!mailbox.try_enqueue_owned(Cue::FocusMove, at(10), Some(ticket(11))));

        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(12), Some(ticket(13))));
        assert!(mailbox.admit_playback(&take(), at(12)));
        // The replay remains stale even once the action debounce is over.
        assert!(!mailbox.try_enqueue_owned(Cue::FocusMove, at(60), Some(ticket(12))));
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(61), Some(ticket(14))));
        assert!(mailbox.admit_playback(&take(), at(61)));

        mailbox.revoke_focus();
        assert!(mailbox.try_enqueue_owned(Cue::Back, at(62), Some(ticket(15))));
        assert!(mailbox.admit_playback(&take(), at(62)));
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(68), Some(ticket(16))));
        assert!(mailbox.admit_playback(&take(), at(68)));
    }

    #[test]
    fn w52_foreground_retirement_invalidates_queued_or_taken_moves_but_preserves_terminal_action() {
        let mb=Mailbox::new();
        let owner=InputEpoch::default();
        let t=Instant::now();
        let permit=|frame|owner.permit(mb.master_generation())
            .with_navigation(frame,mb.focus_generation.load(Ordering::Acquire));
        let old=permit(1);
        assert!(mb.try_enqueue_owned(Cue::FocusMove,t,Some(old.clone())));
        let active=mb.pending.lock().unwrap().take().unwrap();
        assert!(mb.try_enqueue_owned(Cue::Back,t,Some(permit(2))));
        let waiting=permit(3);
        assert!(mb.try_enqueue_owned(Cue::FocusMove,t+Duration::from_millis(8),Some(waiting.clone())));
        {
            let pending=mb.pending.lock().unwrap();
            mb.revoke_focus(); // even when a worker holds the queue
            assert!(mb.authorized(pending.as_ref().unwrap()));
            assert!(!mb.authorized(pending.successor.as_ref().unwrap()));
        }
        assert!(!mb.authorized(&active));
        assert!(!mb.try_enqueue_owned(Cue::FocusMove,t+Duration::from_millis(9),Some(waiting)));
        let back=mb.pending.lock().unwrap().take().unwrap();
        assert_eq!(back.cue,Cue::Back);
        assert!(mb.admit_playback(&back,t+Duration::from_millis(10)));
        let stale=mb.pending.lock().unwrap().take().unwrap();
        assert!(!mb.admit_playback(&stale,t+Duration::from_millis(11)));
        assert!(mb.try_enqueue_owned(Cue::FocusMove,t+Duration::from_millis(12),Some(permit(4))));
        mb.revoke_master();
        assert!(mb.pending.lock().unwrap().is_none());
    }

    #[test]
    fn w52_verified_navigation_burst_still_respects_hard_budget() {
        let mb=Mailbox::new();
        let owner=InputEpoch::default();
        let t=Instant::now();
        for i in 0..MAX_FOCUS_CUES_PER_WINDOW {
            let at=t+Duration::from_micros(8_333*i as u64);
            let ticket=owner.permit(mb.master_generation())
                .with_navigation(i as u64,mb.focus_generation.load(Ordering::Acquire));
            assert!(mb.try_enqueue_owned(Cue::FocusMove,at,Some(ticket)));
            let item=mb.pending.lock().unwrap().take().unwrap();
            assert!(mb.admit_playback(&item,at));
        }
        let too_soon=owner.permit(mb.master_generation())
            .with_navigation(90,mb.focus_generation.load(Ordering::Acquire));
        assert!(!mb.try_enqueue_owned(Cue::FocusMove,t+Duration::from_millis(55),Some(too_soon)));
        let later=owner.permit(mb.master_generation())
            .with_navigation(91,mb.focus_generation.load(Ordering::Acquire));
        assert!(mb.try_enqueue_owned(Cue::FocusMove,t+BURST_WINDOW+Duration::from_millis(1),Some(later)));
    }

    #[test]
    fn waiting_focus_repeats_do_not_refresh_age_or_spend_playback_budget() {
        let mb = Mailbox::new();
        let t = Instant::now();
        assert!(mb.try_enqueue(Cue::FocusMove, t));
        for frame in 1..=14 {
            assert!(!mb.try_enqueue(Cue::FocusMove, t + Duration::from_micros(8_333 * frame)));
        }
        let head = mb.pending.lock().unwrap().take().unwrap();
        assert_eq!(head.queued_at, t);
        let next = t + MAX_QUEUE_AGE + Duration::from_millis(1);
        assert!(!mb.admit_playback(&head, next));
        assert!(mb.try_enqueue(Cue::FocusMove, next));
        let fresh = mb.pending.lock().unwrap().take().unwrap();
        assert!(mb.admit_playback(&fresh, next));
        assert!(!mb.try_enqueue(Cue::FocusMove, next + FOCUS_DEBOUNCE - Duration::from_millis(1)));
        assert!(mb.try_enqueue(Cue::FocusMove, next + FOCUS_DEBOUNCE));
    }

    #[test]
    fn superseded_or_revoked_waiting_cues_do_not_suppress_first_action() {
        let mb = Mailbox::new();
        let owner = InputEpoch::default();
        let t = Instant::now();
        let permit = || owner.permit(mb.master_generation());
        assert!(mb.try_enqueue_owned(Cue::Confirm, t, Some(permit())));
        assert!(mb.try_enqueue_owned(Cue::Back, t + Duration::from_millis(3), Some(permit())));
        owner.revoke();
        assert!(mb.try_enqueue_owned(Cue::Confirm, t + Duration::from_millis(6), Some(permit())));
        let fresh = mb.pending.lock().unwrap().take().unwrap();
        assert_eq!(fresh.cue, Cue::Confirm);
        assert!(mb.admit_playback(&fresh, t + Duration::from_millis(6)));
        assert!(!mb.try_enqueue_owned(Cue::Confirm, t + Duration::from_millis(7), Some(permit())));
        assert!(mb.try_enqueue_owned(Cue::Confirm, t + Duration::from_millis(6) + ACTION_DEBOUNCE, Some(permit())));
    }

    #[test]
    fn m43f_first_owned_confirmation_after_foreground_is_not_a_repeat() {
        assert_first_confirmation_after_fence(false);
    }

    #[test]
    fn m43f_first_owned_confirmation_after_unmute_is_not_a_repeat() {
        assert_first_confirmation_after_fence(true);
    }

    fn assert_first_confirmation_after_fence(mute: bool) {
        let mailbox = Mailbox::new();
        let root = InputEpoch::default();
        let unrelated = InputEpoch::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let ticket = |epoch: &InputEpoch, frame| {
            epoch.permit(mailbox.master_generation())
                .with_navigation(frame, mailbox.focus_generation.load(Ordering::Acquire))
        };
        let take = || mailbox.pending.lock().unwrap().take().unwrap();

        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(0), Some(ticket(&root, 1))));
        let previous = take();
        assert!(mailbox.admit_playback(&previous, at(0)));
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(1), Some(ticket(&root, 2))));

        // Old direction feedback may already be held by the worker.
        assert!(mailbox.try_enqueue_owned(Cue::FocusMove, at(2), Some(ticket(&root, 2))));
        let old_move = take();
        if mute {
            mailbox.observe_audio_readback(None, true);
            assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(3), Some(ticket(&root, 3))));
            mailbox.observe_audio_readback(None, false);
            assert!(!mailbox.authorized(&previous));
        } else {
            // The actual modal cancellation keeps its accepted Back,
            // but its old traversal feedback must not follow it.
            assert!(mailbox.try_enqueue_owned(Cue::Back, at(3), Some(ticket(&root, 3))));
            mailbox.revoke_focus();
            let back = take();
            assert_eq!(back.cue, Cue::Back);
            assert!(mailbox.admit_playback(&back, at(4)));
            assert!(mailbox.authorized(&previous));
        }
        assert!(!mailbox.admit_playback(&old_move, at(5)));
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(6), Some(ticket(&root, 1))));
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(6), Some(ticket(&unrelated, 4))));
        assert!(!mailbox.try_enqueue(Cue::Confirm, at(6)));

        // A new accepted confirmation under the current ROOT ticket
        // is not the old same-surface debounce repeat.
        let fresh = ticket(&root, 4);
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, at(7), Some(fresh.clone())));
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(8), Some(fresh)));
        let confirm = take();
        assert_eq!((confirm.cue, confirm.queued_at), (Cue::Confirm, at(7)));
        assert!(mailbox.admit_playback(&confirm, at(8)));
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, at(9), Some(ticket(&root, 5))));
        assert!(mailbox.pending.lock().unwrap().is_none());
    }

    #[test]
    fn m43f_fresh_confirmation_still_cannot_escape_the_hard_burst_cap() {
        let mailbox = Mailbox::new();
        let root = InputEpoch::default();
        let t = Instant::now();
        let ticket = |frame| {
            root.permit(mailbox.master_generation())
                .with_navigation(frame, mailbox.focus_generation.load(Ordering::Acquire))
        };
        for frame in 0..MAX_TOTAL_CUES_PER_WINDOW as u64 {
            let now = t + Duration::from_millis(frame * 26);
            let cue = [Cue::Confirm, Cue::Back, Cue::TabSwitch][frame as usize % 3];
            assert!(mailbox.try_enqueue_owned(cue, now, Some(ticket(frame))));
            let item = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(mailbox.admit_playback(&item, now));
        }
        mailbox.revoke_focus();
        assert!(!mailbox.try_enqueue_owned(
            Cue::Confirm,
            t + Duration::from_millis(235),
            Some(ticket(10))
        ));
        let after_window = t + BURST_WINDOW;
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, after_window, Some(ticket(11))));
        let item = mailbox.pending.lock().unwrap().take().unwrap();
        assert!(mailbox.admit_playback(&item, after_window));
    }

    #[test]
    fn retained_age_is_not_reset_on_mailbox_enqueue() {
        let mb = Mailbox::new();
        let t = Instant::now();
        assert!(mb.try_enqueue_at(Cue::Confirm, t, t + Duration::from_millis(100), None));
        let retained = mb.pending.lock().unwrap().take().unwrap();
        assert_eq!(retained.queued_at, t);
        assert!(mb.playable(&retained, t + MAX_QUEUE_AGE));
        let expired = t + MAX_QUEUE_AGE + Duration::from_millis(1);
        assert!(!mb.admit_playback(&retained, expired));
        assert!(!mb.try_enqueue_at(Cue::Confirm, t, expired, None));
        assert!(mb.try_enqueue_at(Cue::Confirm, expired, expired, None));
    }

    #[test]
    fn w19_nav_policy_each_gate_prevents_any_enqueue() {
        let live = audible();
        let denied = [
            live.with_local_enabled(false),
            PlaybackPolicy { ui_nav_sounds: false, ..live },
            PlaybackPolicy { do_not_disturb: true, ..live },
            PlaybackPolicy { system_muted: true, ..live },
            PlaybackPolicy { volume_percent: Some(0), ..live },
        ];
        let (_, cues) = record_test_cues(|| {
            for policy in denied {
                for cue in Cue::ALL { assert!(!play_with_policy(cue, policy)); }
            }
            assert!(!play(Cue::Confirm, true));
            for cue in Cue::ALL { assert!(play_with_policy(cue, live)); }
        });
        assert_eq!(cues, Cue::ALL);
    }

    #[test]
    fn w52_voice_feedback_fallback_obeys_original_owner_veto_and_frame() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let (_, cues) = record_test_cues(|| {
            for mode in 0..4 {
                let mut admission = (false, true);
                let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    begin_reader_feedback(ctx);
                    {
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        admission = (play_with_policy(Cue::Confirm, policy),
                            play_input_cue(ctx, Cue::Confirm, true));
                        if mode == 0 {
                            set_input_policy(ctx, PlaybackPolicy { system_muted: true, ..policy });
                        }
                    }
                    if mode != 2 {
                        finish_reader_feedback(ctx, mode != 1, false);
                        finish_reader_feedback(ctx, mode != 1, false);
                    }
                    // mode 2 leaves before end; its prior cue cannot be played
                    // in the following frame. Only mode 3's live cue plays.
                });
                textures.finish(&mut out);
                assert_eq!(admission, (true, false));
            }
        });
        assert_eq!(cues, [Cue::Confirm]);
    }

    #[test]
    fn w52_voice_feedback_pointer_release_needs_retained_frame_without_speech() {
        for (discard, spoken, expected) in [
            (false, false, vec![Cue::Confirm]),
            (false, true, Vec::new()),
            (true, false, Vec::new()),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
            let (_, cues) = record_test_cues(|| {
                let mut release = None;
                for (time, pressed) in [(1.0, true), (1.01, false)] {
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            focused: true,
                            time: Some(time),
                            events: vec![egui::Event::PointerButton {
                                pos: egui::pos2(50., 50.), button: egui::PointerButton::Primary,
                                pressed, modifiers: egui::Modifiers::NONE,
                            }],
                            ..Default::default()
                        },
                        |ui| {
                            let ctx = ui.ctx();
                            begin_reader_feedback(ctx);
                            if ctx.current_pass_index() == 0 {
                                let _frame = input_frame(ctx);
                                set_input_policy(ctx, audible());
                                if !pressed {
                                    let edge = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
                                    let accepted = play_generic_focus_confirm(ctx);
                                    if discard {
                                        ctx.request_discard("provisional public focus input");
                                    }
                                    release = Some((edge, accepted, ctx.will_discard()));
                                }
                            }
                            finish_reader_feedback(ctx, true, !pressed && spoken);
                        },
                    );
                    textures.finish(&mut out);
                }
                assert_eq!(release, Some((true, true, discard)));
            });
            assert_eq!(cues, expected);
        }
    }

    #[test]
    fn w19_nav_policy_scope_and_owned_actions_without_duplicate() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let drawer = egui::Context::default();
        let (_, cues) = record_test_cues(|| {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                let _frame = input_frame(ctx);
                assert_eq!(input_policy(ctx), PlaybackPolicy::SILENT);
                {
                    let _mute = mute_input_scope(ctx);
                    let _inner_frame = input_frame(ctx);
                    assert_eq!(set_input_policy(ctx, audible()), PlaybackPolicy::SILENT);
                    assert!(!play_input_cue(ctx, Cue::Confirm, true));
                }
                assert_eq!(input_policy(ctx), PlaybackPolicy::SILENT);
                assert_eq!(set_input_policy(ctx, audible()), audible());
                assert_eq!(input_policy(&drawer), PlaybackPolicy::SILENT);
                assert!(!play_input_cue(ctx, Cue::Confirm, false));
                assert!(play_input_cue(ctx, Cue::Confirm, true));
                assert!(!play_input_cue(ctx, Cue::Confirm, true));
                assert!(play_input_cue(ctx, Cue::FocusMove, true));
                assert!(play_input_cue(ctx, Cue::Back, true));
                assert!(play_input_cue(ctx, Cue::TabSwitch, true));
                {
                    let _mute_generic = mute_generic_focus_cues(ctx);
                    assert_eq!(ctx.data(|d| d.get_temp::<PlaybackPolicy>(generic_focus_policy_id())), None);
                    assert_eq!(input_policy(ctx), audible());
                }
                assert_eq!(ctx.data(|d| d.get_temp::<PlaybackPolicy>(generic_focus_policy_id())), Some(audible()));
            });
            textures.finish(&mut out);
            assert_eq!(input_policy(&ctx), PlaybackPolicy::SILENT);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                assert!(!play_input_cue(ctx, Cue::Confirm, true));
                set_input_policy(ctx, audible());
                assert!(play_input_cue(ctx, Cue::Confirm, true));
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                assert_eq!(input_policy(ctx), PlaybackPolicy::SILENT);
            });
            textures.finish(&mut out);
        });
        assert_eq!(cues, [Cue::Confirm, Cue::FocusMove, Cue::Back, Cue::TabSwitch, Cue::Confirm]);
    }

    #[test]
    fn w36_controller_and_touch_share_a_cue_pass_in_either_order() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let (_, cues) = record_test_cues(|| {
            for controller_first in [true, false] {
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    let ctx = ui.ctx();
                    let _frame = input_frame(ctx);
                    let controller_snapshot = set_input_policy(ctx, audible());
                    if controller_first {
                        assert!(play_with_policy(Cue::Confirm, controller_snapshot));
                        assert!(!play_input_cue(ctx, Cue::Confirm, true));
                    } else {
                        assert!(play_input_cue(ctx, Cue::Confirm, true));
                        assert!(!play_with_policy(Cue::Confirm, controller_snapshot));
                    }
                    assert!(play_with_policy(Cue::TabSwitch, controller_snapshot));

                    set_input_policy(ctx, PlaybackPolicy { system_muted: true, ..audible() });
                    assert!(!play_with_policy(Cue::Back, controller_snapshot));
                    assert!(!play_input_cue(ctx, Cue::Back, true));
                    let _mute = mute_input_scope(ctx);
                    assert!(!play_with_policy(Cue::Back, controller_snapshot));
                });
                textures.finish(&mut out);
            }
        });
        assert_eq!(cues, [Cue::Confirm, Cue::TabSwitch, Cue::Confirm, Cue::TabSwitch]);
    }

    #[test]
    fn w41_generic_focus_requires_exact_live_draw_owner_and_never_borrows_compatibility_policy() {
        let owner = egui::Context::default();
        let mut owner_textures = FrameTextures::default();
        let other = egui::Context::default();
        let mut other_textures = FrameTextures::default();
        let (_, cues) = record_test_cues(|| {
            let mut out = owner.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                let _frame = input_frame(ctx);
                set_input_policy(ctx, audible());
                assert!(play_generic_focus_confirm(ctx));
                assert!(!play_input_cue(ctx, Cue::Confirm, true));
                clear_input_policy(ctx);
                // An old compatibility-only snapshot cannot revive it.
                ctx.data_mut(|d| d.insert_temp(generic_focus_policy_id(), audible()));
                assert!(!play_generic_focus_confirm(ctx));
            });
            owner_textures.finish(&mut out);
            let mut out = other.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                ctx.data_mut(|d| d.insert_temp(generic_focus_policy_id(), audible()));
                assert!(!play_generic_focus_confirm(ctx));
                let _frame = input_frame(ctx);
                set_input_policy(ctx, audible());
                let mute = mute_generic_focus_cues(ctx);
                assert!(!play_generic_focus_confirm(ctx));
                drop(mute);
                assert!(play_generic_focus_confirm(ctx));
            });
            other_textures.finish(&mut out);
        });
        assert_eq!(cues, [Cue::Confirm, Cue::Confirm]);
    }

    #[test]
    fn w43_pointer_confirm_yields_to_actual_tab_or_back_without_retiring_next_frame() {
        enum Sequence { TabAfter, TabBefore, BackAfter, ConfirmOnly, Explicit, Retired }
        for (order, expected) in [
            (Sequence::TabAfter, vec![Cue::TabSwitch, Cue::TabSwitch]),
            (Sequence::TabBefore, vec![Cue::TabSwitch, Cue::TabSwitch]),
            (Sequence::BackAfter, vec![Cue::Back, Cue::TabSwitch]),
            (Sequence::ConfirmOnly, vec![Cue::Confirm, Cue::TabSwitch]),
            (Sequence::Explicit, vec![Cue::Confirm, Cue::TabSwitch]),
            (Sequence::Retired, vec![Cue::TabSwitch]),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let (_, cues) = record_test_cues(|| {
                for (time, pressed) in [(1.0, true), (1.01, false)] {
                    let mut out = ctx.run_ui(egui::RawInput {
                        time: Some(time),
                        events: vec![egui::Event::PointerButton {
                            pos: egui::pos2(50.0, 50.0),
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        }],
                        ..Default::default()
                    }, |ui| {
                        let ctx = ui.ctx();
                        if ctx.current_pass_index() != 0 { return; }
                        let _frame = input_frame(ctx);
                        let policy = set_input_policy(ctx, audible());
                        if pressed { return; }
                        assert!(ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary)));
                        if matches!(order, Sequence::TabBefore) {
                            assert!(play_with_policy(Cue::TabSwitch, policy));
                            assert!(!play_with_policy(Cue::Confirm, policy));
                            return;
                        }
                        assert!(play_with_policy(Cue::Confirm, policy));
                        assert!(!play_with_policy(Cue::Confirm, policy));
                        match order {
                            Sequence::TabAfter => assert!(play_with_policy(Cue::TabSwitch, policy)),
                            Sequence::BackAfter => assert!(play_input_cue(ctx, Cue::Back, true)),
                            Sequence::Explicit => assert!(play_input_cue(ctx, Cue::Confirm, true)),
                            Sequence::Retired => seal_input_handoff(ctx),
                            Sequence::ConfirmOnly | Sequence::TabBefore => {}
                        }
                    });
                    textures.finish(&mut out);
                }
                let mut out = ctx.run_ui(egui::RawInput { time: Some(1.02), ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    let _frame = input_frame(ctx);
                    let policy = set_input_policy(ctx, audible());
                    assert!(play_with_policy(Cue::TabSwitch, policy));
                });
                textures.finish(&mut out);
            });
            assert_eq!(cues, expected);
        }
    }

    #[test]
    fn w52_discarded_touch_release_stays_silent_and_back_has_one_owner() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let (_, cues) = record_test_cues(|| {
            let mut discarded_repaints = 0;
            for (step, pressed) in [true, false, true, false, true, false].into_iter().enumerate() {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        time: Some(1.0 + step as f64 * 0.01),
                        events: vec![egui::Event::PointerButton {
                            pos: egui::pos2(50.0, 50.0),
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        }],
                        ..Default::default()
                    },
                    |ui| {
                        let ctx = ui.ctx();
                        if ctx.current_pass_index() != 0 {
                            discarded_repaints += 1;
                            assert!(!play_generic_focus_confirm(ctx));
                            assert!(!play_with_policy(Cue::Confirm, audible()));
                            return;
                        }
                        let _frame = input_frame(ctx);
                        let snapshot = set_input_policy(ctx, audible());
                        if pressed {
                            return;
                        }
                        assert!(ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary)));
                        assert!(play_generic_focus_confirm(ctx));
                        if step == 1 {
                            ctx.request_discard("w52 provisional touch click");
                            assert!(ctx.will_discard());
                        } else if step == 3 {
                            assert!(play_with_policy(Cue::Back, snapshot));
                            assert!(!play_input_cue(ctx, Cue::Back, true));
                        }
                    },
                );
                textures.finish(&mut out);
            }
            assert_eq!(discarded_repaints, 1);
        });
        assert_eq!(cues, [Cue::Back, Cue::Confirm]);
    }

    #[test]
    fn w40_web_handoff_keeps_one_accepted_cue_and_rejects_retired_pass_suffix() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let (_, cues) = record_test_cues(|| {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                let _frame = input_frame(ctx);
                let stale = set_input_policy(ctx, audible());
                assert!(play_input_cue(ctx, Cue::Back, true));
                let generic = mute_generic_focus_cues(ctx);
                seal_input_handoff(ctx);
                drop(generic);
                assert!(ctx.data(|d| d.get_temp::<PlaybackPolicy>(generic_focus_policy_id())).is_none());
                assert!(!play_with_policy(Cue::Back, stale));
                assert!(!play_with_policy(Cue::FocusMove, stale));
                assert_eq!(set_input_policy(ctx, audible()), PlaybackPolicy::SILENT);
                assert!(!play_input_cue(ctx, Cue::Confirm, true));
            });
            textures.finish(&mut out);
            // A fresh native input frame gets the usual live policy.
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                let _frame = input_frame(ctx);
                let published = set_input_policy(ctx, audible());
                assert!(play_with_policy(Cue::Confirm, published));
                let generic = mute_generic_focus_cues(ctx);
                clear_input_policy(ctx);
                drop(generic);
                assert!(ctx.data(|d| d.get_temp::<PlaybackPolicy>(generic_focus_policy_id())).is_none());
                assert!(!play_with_policy(Cue::Back, published));
            });
            textures.finish(&mut out);
        });
        assert_eq!(cues, [Cue::Back, Cue::Confirm]);
    }

    #[test]
    fn w47_discarded_input_pass_cannot_emit_again_via_direct_compatibility() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let (_, cues) = record_test_cues(|| {
            let mut passes = 0;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                passes += 1;
                if ctx.current_pass_index() == 0 {
                    let _frame = input_frame(ctx);
                    assert!(!play_with_policy(Cue::Confirm, audible()), "not yet published");
                    let snapshot = set_input_policy(ctx, audible());
                    assert!(play_with_policy(Cue::Confirm, snapshot));
                    assert!(!play_generic_focus_confirm(ctx));
                    ctx.request_discard("w47 deliberately replay a paint on the same frame");
                } else {
                    // The first pass already retired its owner. A stale direct
                    // snapshot cannot gain an unowned cue during repaint.
                    assert!(!play_with_policy(Cue::Confirm, audible()));
                    let _frame = input_frame(ctx);
                    assert_eq!(set_input_policy(ctx, audible()), PlaybackPolicy::SILENT);
                    assert!(!play_with_policy(Cue::Back, audible()));
                    assert!(!play_input_cue(ctx, Cue::Confirm, true));
                }
            });
            textures.finish(&mut out);
            assert_eq!(passes, 2);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let _frame = input_frame(ui.ctx());
                assert!(!play_with_policy(Cue::Confirm, audible()));
                set_input_policy(ui.ctx(), audible());
                assert!(play_generic_focus_confirm(ui.ctx()));
                assert!(!play_with_policy(Cue::Confirm, audible()));
            });
            textures.finish(&mut out);
            // Independently authorized notification delivery is not a
            // discarded paint and retains its compatibility entry point.
            assert!(play_with_policy(Cue::Back, audible()));
        });
        assert_eq!(cues, [Cue::Confirm, Cue::Confirm, Cue::Back]);
    }

    #[test]
    fn w36_each_observed_mute_retires_pending_and_already_dequeued_repeats() {
        let enabled = audible();
        for denied in [
            PlaybackPolicy { ui_nav_sounds: false, ..enabled },
            PlaybackPolicy { do_not_disturb: true, ..enabled },
            PlaybackPolicy { system_muted: true, ..enabled },
            PlaybackPolicy { volume_percent: Some(0), ..enabled },
        ] {
            let mailbox = Mailbox::new();
            let epoch = InputEpoch::default();
            let start = Instant::now();
            assert!(mailbox.try_enqueue_owned(Cue::FocusMove, start, Some(epoch.permit(mailbox.master_generation()))));
            let active = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(mailbox.playable(&active, start));
            assert!(mailbox.try_enqueue_owned(Cue::FocusMove, start + FOCUS_DEBOUNCE, Some(epoch.permit(mailbox.master_generation()))));

            // Simulate the worker holding the slot at publication. Revocation
            // must still invalidate both the waiting and already-started cue.
            let pending = mailbox.pending.lock().unwrap();
            epoch.observe(denied);
            if master_blocks(denied) { mailbox.revoke_master(); }
            let muted_at = start + FOCUS_DEBOUNCE + Duration::from_millis(1);
            assert!(!mailbox.playable(pending.as_ref().unwrap(), muted_at));
            assert!(!mailbox.authorized(&active));
            drop(pending);

            let waiting = mailbox.pending.lock().unwrap().take().unwrap();
            epoch.observe(enabled);
            assert!(!mailbox.playable(&waiting, muted_at));
            assert!(mailbox.try_enqueue_owned(Cue::FocusMove, start + FOCUS_DEBOUNCE * 2, Some(epoch.permit(mailbox.master_generation()))));
            let fresh = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(mailbox.playable(&fresh, fresh.queued_at));
            assert!(!mailbox.playable(&fresh, fresh.queued_at + MAX_QUEUE_AGE + Duration::from_millis(1)));
            assert_eq!(*mailbox.backoff.lock().unwrap(), FailureBackoff::default());
        }
    }

    #[test]
    fn w52_local_scope_still_publishes_real_master_veto() {
        let enabled = audible();
        for veto in [
            PlaybackPolicy { do_not_disturb: true, ..enabled },
            PlaybackPolicy { system_muted: true, ..enabled },
            PlaybackPolicy { volume_percent: Some(0), ..enabled },
        ] {
            let mailbox = Mailbox::new();
            let foreground = InputEpoch::default();
            let now = Instant::now();
            let permit = foreground.permit(mailbox.master_generation());
            assert!(mailbox.try_enqueue_owned(Cue::Back, now, Some(permit.clone())));
            let active = mailbox.pending.lock().unwrap().take().unwrap();
            assert!(mailbox.try_enqueue_owned(
                Cue::FocusMove, now + FOCUS_DEBOUNCE, Some(permit.clone()),
            ));
            let pending = mailbox.pending.lock().unwrap();

            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                let _scope = mute_input_scope(ctx);
                let report = |policy| {
                    set_input_policy_observing_master(ctx, policy, |policy| {
                        mailbox.observe_master_policy(policy)
                    })
                };
                assert_eq!(report(PlaybackPolicy::SILENT), PlaybackPolicy::SILENT);
                assert!(mailbox.authorized(&active));
                assert!(mailbox.authorized(pending.as_ref().unwrap()));

                assert_eq!(report(veto), PlaybackPolicy::SILENT);
                assert!(!mailbox.authorized(&active));
                assert!(!mailbox.authorized(pending.as_ref().unwrap()));
                assert!(permit.current(), "foreground local authority did not change");

                assert_eq!(report(enabled), PlaybackPolicy::SILENT);
                assert!(!mailbox.authorized(&active));
                assert!(!mailbox.authorized(pending.as_ref().unwrap()));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m30m_controller_notice_epoch_revokes_unplayed_audio_not_input() {
        let mailbox = Mailbox::new();
        let notification = ControllerNoticeSound::default();
        let input = InputEpoch::default();
        let now = Instant::now();
        let first = notification.permit(mailbox.master_generation());
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, now, Some(first.clone())));
        let taken = mailbox.pending.lock().unwrap().take().unwrap();
        assert!(mailbox.try_enqueue_owned(Cue::Back, now, Some(input.permit(mailbox.master_generation()))));
        notification.revoke();
        let later = now + Duration::from_millis(1);
        assert!(!mailbox.admit_playback(&taken, later), "even a worker-held but unplayed cue is revoked");
        assert!(!mailbox.try_enqueue_owned(Cue::Confirm, later, Some(first)), "old permit cannot replay");
        let back = mailbox.pending.lock().unwrap().take().unwrap();
        assert_eq!(back.cue, Cue::Back);
        assert!(mailbox.authorized(&back), "other input sound authority is unchanged");
        let next = notification.permit(mailbox.master_generation());
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, later, Some(next)));
        drop(notification);
        assert!(!mailbox.authorized(mailbox.pending.lock().unwrap().as_ref().unwrap()));
    }

    #[test]
    fn w36_inactive_viewport_cannot_cancel_a_foreground_cue() {
        let mailbox = Mailbox::new();
        let foreground = InputEpoch::default();
        let background = InputEpoch::default();
        let now = Instant::now();
        let prior = foreground.permit(mailbox.master_generation());
        assert!(mailbox.try_enqueue_owned(Cue::Confirm, now, Some(prior.clone())));
        let playing = mailbox.pending.lock().unwrap().take().unwrap();

        background.observe(PlaybackPolicy::SILENT);
        assert!(!master_blocks(PlaybackPolicy::SILENT));
        assert!(mailbox.playable(&playing, now));

        let muted = PlaybackPolicy { system_muted: true, ..audible() };
        assert!(master_blocks(muted));
        mailbox.revoke_master();
        assert!(!mailbox.authorized(&playing));
        assert!(!mailbox.try_enqueue_owned(Cue::Back, now, Some(prior)));
    }

    #[test]
    fn wav_headers_and_pcm_payloads_are_valid_for_all_cues() {
        for cue in Cue::ALL {
            let pcm = synthesize_pcm(cue);
            assert!(!pcm.is_empty(), "{cue:?} produced empty PCM");
            assert!(pcm.iter().any(|&s| s != 0), "{cue:?} produced silent PCM");
            // Keep cues subtle (well below clipping).
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            assert!(peak < 12_000, "{cue:?} peak {peak} is too loud for a subtle UI cue");

            let wav = synthesize_wav(cue);
            assert!(wav.len() > 44);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            assert_eq!(&wav[36..40], b"data");

            let riff_size = u32::from_le_bytes(wav[4..8].try_into().unwrap());
            let audio_format = u16::from_le_bytes(wav[20..22].try_into().unwrap());
            let channels = u16::from_le_bytes(wav[22..24].try_into().unwrap());
            let sample_rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
            let bits = u16::from_le_bytes(wav[34..36].try_into().unwrap());
            let data_size = u32::from_le_bytes(wav[40..44].try_into().unwrap());

            assert_eq!(audio_format, 1);
            assert_eq!(channels, 1);
            assert_eq!(sample_rate, SAMPLE_RATE);
            assert_eq!(bits, 16);
            assert_eq!(data_size as usize, pcm.len() * 2);
            assert_eq!(riff_size, 36 + data_size);
            assert_eq!(wav.len(), 44 + data_size as usize);
        }
    }

    #[test]
    fn rate_limiter_debounces_rapid_focus_moves_without_blocking_actions() {
        let mut limiter = RateLimiter::default();
        let t0 = Instant::now();

        assert!(limiter.allow(Cue::FocusMove, t0));
        // Rapid scroll ticks inside the debounce window are dropped.
        assert!(!limiter.allow(Cue::FocusMove, t0 + Duration::from_millis(10)));
        assert!(!limiter.allow(Cue::FocusMove, t0 + Duration::from_millis(44)));
        // Once past FOCUS_DEBOUNCE, focus tick is allowed again.
        assert!(limiter.allow(Cue::FocusMove, t0 + FOCUS_DEBOUNCE));

        // A distinct confirm/back/tab cue immediately after a focus move is allowed.
        let t1 = t0 + FOCUS_DEBOUNCE + Duration::from_millis(5);
        assert!(limiter.allow(Cue::Confirm, t1));
        // Duplicate confirm within ACTION_DEBOUNCE is throttled.
        assert!(!limiter.allow(Cue::Confirm, t1 + Duration::from_millis(10)));
        assert!(limiter.allow(Cue::Confirm, t1 + ACTION_DEBOUNCE));
    }

    #[test]
    fn disabled_play_is_silent_noop() {
        for cue in Cue::ALL {
            let policy = PlaybackPolicy {
                ui_nav_sounds: false, do_not_disturb: false, system_muted: false, volume_percent: None,
            };
            assert!(!play_with_policy(cue, policy));
        }
    }

    #[test]
    fn ui_nav_sounds_setting_defaults_true_and_roundtrips() {
        let mut prefs = crate::app::Prefs::default();
        assert!(prefs.ui_nav_sounds);

        // Missing field in older saved JSON defaults to true.
        let legacy: crate::app::Prefs = serde_json::from_str("{}").unwrap();
        assert!(legacy.ui_nav_sounds);

        // Explicit false persists across JSON roundtrip.
        prefs.ui_nav_sounds = false;
        let encoded = serde_json::to_string(&prefs).unwrap();
        let decoded: crate::app::Prefs = serde_json::from_str(&encoded).unwrap();
        assert!(!decoded.ui_nav_sounds);

        // Explicit true persists across JSON roundtrip.
        prefs.ui_nav_sounds = true;
        let encoded = serde_json::to_string(&prefs).unwrap();
        let decoded: crate::app::Prefs = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.ui_nav_sounds);
    }

    #[test]
    fn playback_policy_respects_toggle_dnd_mute_and_zero_volume() {
        let base = PlaybackPolicy {
            ui_nav_sounds: true,
            do_not_disturb: false,
            system_muted: false,
            volume_percent: Some(65),
        };
        assert!(base.allows_playback());
        assert_eq!(base.effective_volume(), Some(0.65));

        // Unknown volume (host without volume probe) still allows playback.
        let unknown_vol = PlaybackPolicy { volume_percent: None, ..base };
        assert!(unknown_vol.allows_playback());
        assert_eq!(unknown_vol.effective_volume(), Some(1.0));

        // Each mute/suppression gate blocks playback cleanly.
        for blocked in [
            PlaybackPolicy { ui_nav_sounds: false, ..base },
            PlaybackPolicy { do_not_disturb: true, ..base },
            PlaybackPolicy { system_muted: true, ..base },
            PlaybackPolicy { volume_percent: Some(0), ..base },
        ] {
            assert!(!blocked.allows_playback());
            assert_eq!(blocked.effective_volume(), None);
            for cue in Cue::ALL {
                assert!(!play_with_policy(cue, blocked));
            }
        }
    }

    #[test]
    fn failure_backoff_cools_down_exponentially_and_resets_on_success() {
        let mut backoff = FailureBackoff::default();
        let t0 = Instant::now();
        assert!(!backoff.is_cooling_down(t0));

        let d1 = backoff.record_failure(t0);
        assert_eq!(d1, INITIAL_FAILURE_BACKOFF);
        assert!(backoff.is_cooling_down(t0 + Duration::from_secs(1)));
        assert!(!backoff.is_cooling_down(t0 + d1));

        let d2 = backoff.record_failure(t0 + d1);
        assert_eq!(d2, INITIAL_FAILURE_BACKOFF * 2);

        // Repeated failures cap at MAX_FAILURE_BACKOFF.
        let mut t = t0 + d1 + d2;
        for _ in 0..8 {
            let d = backoff.record_failure(t);
            assert!(d <= MAX_FAILURE_BACKOFF);
            t += d;
        }
        assert_eq!(backoff.record_failure(t), MAX_FAILURE_BACKOFF);

        // Recovery clears cooldown immediately.
        backoff.record_success();
        assert!(!backoff.is_cooling_down(t));

        // Partitioned routes cool down independently without leaking across endpoints.
        assert_eq!(backoff.record_failure_for(10, t), INITIAL_FAILURE_BACKOFF);
        assert!(backoff.is_cooling_down_for(10, t + Duration::from_secs(1)));
        assert!(!backoff.is_cooling_down_for(20, t + Duration::from_secs(1)));
        backoff.record_success_for(20);
        assert!(backoff.is_cooling_down_for(10, t + Duration::from_secs(1)));
        backoff.record_success_for(10);
        assert_eq!(backoff, FailureBackoff::default());
    }

    #[test]
    fn mailbox_coalesces_bursts_and_drops_when_unavailable_or_cooling_down() {
        let mb = Mailbox::new();
        let t0 = Instant::now();

        // First focus move enqueues; rapid burst within debounce window is dropped.
        assert!(mb.try_enqueue(Cue::FocusMove, t0));
        assert!(!mb.try_enqueue(Cue::FocusMove, t0 + Duration::from_millis(10)));

        // A distinct action cue overwrites the single pending slot without building a queue.
        let t1 = t0 + Duration::from_millis(15);
        assert!(mb.try_enqueue(Cue::Confirm, t1));
        assert_eq!(mb.pending.lock().unwrap().as_ref().map(|item| (item.cue, item.queued_at)), Some((Cue::Confirm, t1)));
        assert!(!mb.try_enqueue(Cue::FocusMove, t1 + Duration::from_millis(75)));
        assert_eq!(mb.pending.lock().unwrap().as_ref().map(|item| (item.cue, item.queued_at)), Some((Cue::Confirm, t1)));

        // When PipeWire is cooling down, UI enqueue silently returns false without waking.
        mb.backoff.lock().unwrap().record_failure(t1);
        assert!(!mb.try_enqueue(Cue::Back, t1 + Duration::from_millis(30)));

        // If the worker itself failed to spawn, enqueue always returns false.
        mb.backoff.lock().unwrap().record_success();
        mb.available.store(false, Ordering::Release);
        assert!(!mb.try_enqueue(Cue::TabSwitch, t1 + Duration::from_millis(100)));
    }

    #[test]
    fn fast_120hz_dpad_repeat_is_burst_limited_and_recovers_cleanly() {
        let mut limiter = RateLimiter::default();
        let t0 = Instant::now();

        // Simulate 1 second of continuous 120 Hz D-pad repeat (120 events, ~8.33 ms apart).
        let mut allowed_first_half = 0usize;
        let mut allowed_total = 0usize;
        for frame in 0..120u64 {
            let ts = t0 + Duration::from_micros(frame * 8_333);
            if limiter.allow(Cue::FocusMove, ts) {
                allowed_total += 1;
                if ts.saturating_duration_since(t0) < BURST_WINDOW {
                    allowed_first_half += 1;
                }
            }
        }
        assert!(
            allowed_first_half <= MAX_FOCUS_CUES_PER_WINDOW,
            "120 Hz burst emitted {allowed_first_half} focus cues in 500ms (cap {MAX_FOCUS_CUES_PER_WINDOW})"
        );
        assert!(
            allowed_total <= MAX_FOCUS_CUES_PER_WINDOW * 2,
            "120 Hz 1s burst emitted {allowed_total} focus cues (cap {})",
            MAX_FOCUS_CUES_PER_WINDOW * 2
        );
        assert!(allowed_total >= MAX_FOCUS_CUES_PER_WINDOW);

        // Even right after focus burst saturation, a distinct Confirm cue remains responsive
        // because MAX_TOTAL_CUES_PER_WINDOW reserves headroom above MAX_FOCUS_CUES_PER_WINDOW.
        let mut sat = RateLimiter::default();
        for i in 0..MAX_FOCUS_CUES_PER_WINDOW {
            assert!(sat.allow(Cue::FocusMove, t0 + FOCUS_DEBOUNCE * i as u32));
        }
        let sat_time = t0 + FOCUS_DEBOUNCE * MAX_FOCUS_CUES_PER_WINDOW as u32;
        assert!(!sat.allow(Cue::FocusMove, sat_time));
        assert!(sat.allow(Cue::Confirm, sat_time + Duration::from_millis(5)));

        // After the burst window ages out, focus ticks resume normally.
        assert!(sat.allow(Cue::FocusMove, t0 + BURST_WINDOW + Duration::from_millis(1)));
    }

    #[test]
    fn alternating_action_spam_respects_per_cue_debounce_and_global_burst_cap() {
        let mut limiter = RateLimiter::default();
        let t0 = Instant::now();

        // Alternating Confirm / Back at 8 ms (120 Hz) must still enforce per-cue ACTION_DEBOUNCE.
        assert!(limiter.allow(Cue::Confirm, t0));
        assert!(limiter.allow(Cue::Back, t0 + Duration::from_millis(8)));
        assert!(!limiter.allow(Cue::Confirm, t0 + Duration::from_millis(16)));
        assert!(!limiter.allow(Cue::Back, t0 + Duration::from_millis(24)));
        assert!(limiter.allow(Cue::Confirm, t0 + ACTION_DEBOUNCE));

        // Sustained 120 Hz alternating spam over 500 ms never exceeds MAX_TOTAL_CUES_PER_WINDOW.
        let mut mixed = RateLimiter::default();
        let cues = [Cue::Confirm, Cue::Back, Cue::TabSwitch];
        let mut allowed = 0usize;
        for frame in 0..60u64 {
            let cue = cues[(frame as usize) % cues.len()];
            let ts = t0 + Duration::from_micros(frame * 8_333);
            if mixed.allow(cue, ts) {
                allowed += 1;
            }
        }
        assert!(
            allowed <= MAX_TOTAL_CUES_PER_WINDOW,
            "mixed 120 Hz spam emitted {allowed} cues in 500ms (cap {MAX_TOTAL_CUES_PER_WINDOW})"
        );
    }
}

#[cfg(test)]
mod w27b_nav {
    use super::*;
    #[test]
    fn dropped_automatic_focus_does_not_silence_next_real_move() {
        let mb = Mailbox::new();
        let t = Instant::now();
        assert!(mb.try_enqueue(Cue::Confirm, t));
        assert!(!mb.try_enqueue(Cue::FocusMove, t + FOCUS_DEBOUNCE));
        let _ = mb.pending.lock().unwrap().take();
        assert!(mb.try_enqueue(Cue::FocusMove, t + FOCUS_DEBOUNCE + Duration::from_millis(1)));
    }
}
