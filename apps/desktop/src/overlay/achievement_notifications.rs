use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::ToastPlacement;
#[cfg(test)]
use crate::bigpicture::system::notif_rules::ToastCorner;
use egui::{Align, Align2, CornerRadius, Margin, Rect, Stroke, vec2};
use i18n::t;
use model::{Achievement, AppId};
use ui::{Theme, icons, widgets as w};

const POLL_INTERVAL: Duration = Duration::from_secs(15);
const TOAST_DURATION: Duration = Duration::from_secs(5);
// Match the existing HUD's three routine-card presentation budget.
pub(super) const MAX_VISIBLE_TOASTS: usize = 3;
const MAX_QUEUED_TOASTS: usize = MAX_VISIBLE_TOASTS;
// Keep a short simultaneous burst separate from the active presentation budget.
const MAX_WAITING_TOASTS: usize = 8;
const PENDING_TOAST_TTL: Duration = Duration::from_secs(20);
const MAX_TOAST_TITLE_CHARS: usize = 96;
const MAX_TOAST_BODY_CHARS: usize = 160;

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

// On Linux Instant does not count time spent suspended. Keep a second,
// monotonic boot-time deadline for presentation only; never use wall time to
// extend cards or infer which launch owns an unlock.
fn presentation_boottime() -> Option<Duration> {
    #[cfg(target_os = "linux")]
    {
        let mut raw = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime writes one initialized timespec.
        (unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut raw) } == 0
            && raw.tv_sec >= 0 && (0..1_000_000_000).contains(&raw.tv_nsec))
            .then(|| Duration::new(raw.tv_sec as u64, raw.tv_nsec as u32))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

fn boot_remaining(deadline: Option<Duration>, now: Option<Duration>) -> Option<Duration> {
    Some(deadline?.saturating_sub(now?))
}

fn dated_unlock_age(unlock_time: u64, received_unix: u64) -> Duration {
    // Immediate IPC notices can legitimately carry no timestamp. Do not guess
    // one from the session or change their existing launch/identity checks.
    if unlock_time == 0 { Duration::ZERO } else {
        Duration::from_secs(received_unix.saturating_sub(unlock_time))
    }
}

// Logical authenticated launch, independent of whether it is foreground.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HookAchievementScope {
    pub(super) owner: u64,
    pub(super) login: u64,
    pub(super) app: AppId,
    pub(super) launch: u64,
}

// Exact live compositor observation; app id or renderer liveness is not a
// visibility grant. A same-launch reconnect cannot inherit a prior offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HookAchievementOutput {
    pub(super) connection: u64,
    pub(super) output: u32,
    pub(super) resource: u32,
    pub(super) peer: u32,
    pub(super) birth: u64,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NativeHookAchievements {
    pub(super) scope: Option<HookAchievementScope>,
    pub(super) output: Option<HookAchievementOutput>,
}

impl NativeHookAchievements {
    fn visible(self) -> bool {
        self.scope.is_some() && self.output.is_some()
    }
}

#[derive(Default)]
pub(super) struct Notifications {
    session: Option<(AppId, u64)>,
    last_since: u64,
    // Stored events may have no generation token. Reject known pre-launch timestamps.
    stored_since: u64,
    next_poll: Option<Instant>,
    seen: HashSet<u32>,
    seen_keys: HashMap<AchievementDedupKey, AchievementDelivery>,
    seen_unnamed_stored: bool,
    queue: VecDeque<PendingAchievement>,
    waiting: VecDeque<PendingAchievement>,
    active: VecDeque<ActiveAchievement>,
    native_hook: NativeHookAchievements,
    // Paint identity, not an achievement ID (which is scoped to a game).
    next_presentation_id: u64,
    // Independent game/fallback viewports can start or finish a card after
    // ROOT already scheduled the longer pending TTL. Keep ROOT's handle so
    // expiry and frame-interruption recovery can wake advance() on time.
    root_ctx: Option<egui::Context>,
    quiet: bool,
    private: bool,
}

struct PendingAchievement {
    id: u64,
    // Source age if dated; otherwise the first qualified receipt time.
    admitted: Instant,
    admission_boot_deadline: Option<Duration>,
    achievement: Achievement,
}

impl PendingAchievement {
    fn is_fresh_at(&self, now: Instant, boot: Option<Duration>) -> bool {
        now.checked_duration_since(self.admitted)
            .is_some_and(|age| age < PENDING_TOAST_TTL)
            && !boot_remaining(self.admission_boot_deadline, boot).is_some_and(|left| left.is_zero())
    }
}

struct ActiveAchievement {
    id: u64,
    // Bounded egui Area/layer identity; surviving cards retain their slot
    // while positions compact. The independent serial above still wakes
    // painters for a different achievement reusing a retired slot.
    slot: usize,
    achievement: Achievement,
    admitted: Instant,
    admission_boot_deadline: Option<Duration>,
    // The ROOT update offers the candidate before the game may paint it.
    // Until then, it consumes queue age, not on-screen time.
    visible_until: Cell<Option<Instant>>,
    visible_boot_deadline: Cell<Option<Duration>>,
    // A verified screenshot can borrow the slot without replaying this card.
    // Once suspended, the original admission TTL is a hard presentation cap.
    screenshot_remaining: Cell<Option<Duration>>,
    screenshot_yielded: Cell<bool>,
    // The game overlay has its own paint clock. A ROOT pass with the same
    // visible flag cannot retire an already-submitted card there by itself.
    paint_target: RefCell<Option<(egui::Context, egui::ViewportId)>>,
}

impl ActiveAchievement {
    fn deadline(&self) -> Instant {
        let admission_deadline = self.admitted + PENDING_TOAST_TTL;
        if self.screenshot_remaining.get().is_some() {
            return admission_deadline;
        }
        let deadline = self.visible_until.get().unwrap_or(admission_deadline);
        if self.screenshot_yielded.get() { deadline.min(admission_deadline) } else { deadline }
    }

    fn boot_deadline(&self) -> Option<Duration> {
        if self.screenshot_remaining.get().is_some() {
            return self.admission_boot_deadline;
        }
        match (self.visible_boot_deadline.get(), self.admission_boot_deadline) {
            (Some(visible), Some(admission)) if self.screenshot_yielded.get() => {
                Some(visible.min(admission))
            }
            (visible, admission) => visible.or(admission),
        }
    }

    fn remaining_at(&self, now: Instant, boot: Option<Duration>) -> Duration {
        let mono = self.deadline().saturating_duration_since(now);
        boot_remaining(self.boot_deadline(), boot).map_or(mono, |left| mono.min(left))
    }

    fn pause_for_screenshot_at(&self, now: Instant, boot: Option<Duration>) {
        if self.screenshot_remaining.get().is_some() {
            return;
        }
        let Some(_) = self.visible_until.get() else { return; };
        let remaining = self.remaining_at(now, boot);
        if remaining.is_zero() || remaining > TOAST_DURATION
            || now >= self.admitted + PENDING_TOAST_TTL
            || boot_remaining(self.admission_boot_deadline, boot).is_some_and(|left| left.is_zero())
        {
            return;
        }
        self.screenshot_remaining.set(Some(remaining));
        self.screenshot_yielded.set(true);
        self.wake_last_painter();
    }

    #[cfg(test)]
    fn begin_paint_at(&self, now: Instant) -> Option<Duration> {
        self.begin_paint_with_boot_at(now, None)
    }

    fn begin_paint_with_boot_at(&self, now: Instant, boot: Option<Duration>) -> Option<Duration> {
        if now < self.admitted || self.remaining_at(now, boot).is_zero() {
            return None;
        }
        let restart = self.screenshot_remaining.take().or_else(|| {
            self.visible_until.get().is_none().then_some(TOAST_DURATION)
        });
        if let Some(duration) = restart {
            self.visible_until.set(Some(now + duration));
            self.visible_boot_deadline.set(boot.and_then(|stamp| stamp.checked_add(duration)));
        }
        let mono = self.visible_until.get()?.saturating_duration_since(now);
        // Use the visible clock for fade, not the shorter screenshot hard cap.
        Some(boot_remaining(self.visible_boot_deadline.get(), boot)
            .map_or(mono, |left| mono.min(left)))
    }

    fn wake_last_painter(&self) {
        let target = self.paint_target.borrow().clone();
        if let Some((ctx, viewport)) = target {
            ctx.request_repaint_of(viewport);
        }
    }
}

fn redact_achievement(achievement: &mut Achievement) {
    achievement.name.clear();
    achievement.description.clear();
    achievement.icon.clear();
    achievement.global_percent = f32::NAN;
}

pub(super) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 2.5)
    } else {
        1.0
    }
}

pub(super) fn toast_max_width(viewport_width: f32) -> f32 {
    if viewport_width.is_finite() && viewport_width > 0.0 {
        (viewport_width - 40.0_f32.min(viewport_width * 0.20)).clamp(1.0, 310.0)
    } else {
        310.0
    }
}

pub(super) fn toast_max_height(viewport_height: f32) -> f32 {
    if viewport_height.is_finite() && viewport_height > 0.0 {
        (viewport_height - 44.0).clamp(56.0, 88.0).min(viewport_height * 0.8)
    } else {
        88.0
    }
}

pub(super) fn clean_toast_text(raw: &str, max_chars: usize) -> String {
    let normalized = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = normalized.chars();
    let kept: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut trimmed: String = kept.chars().take(max_chars.saturating_sub(1)).collect();
        while trimmed.ends_with(' ') {
            trimmed.pop();
        }
        trimmed.push('…');
        trimmed
    } else {
        kept
    }
}

fn clean_toast_title(raw: &str) -> String {
    clean_toast_text(raw, MAX_TOAST_TITLE_CHARS)
}

fn is_chat_preview_title(clean_title: &str) -> bool {
    clean_title == i18n::tr_dyn("New chat messages")
        || clean_title == "New chat messages"
        || clean_title == i18n::tr_dyn("New message")
        || clean_title == "New message"
}

pub(super) fn format_hud_toast(title: &str, body: &str, hide_previews: bool) -> (String, String) {
    let clean_title = clean_toast_text(title, MAX_TOAST_TITLE_CHARS);
    let clean_body = if hide_previews && is_chat_preview_title(&clean_title) {
        String::new()
    } else {
        clean_toast_text(body, MAX_TOAST_BODY_CHARS)
    };
    (clean_title, clean_body)
}

// Completion events carry either an authoritative internal poll ID or the
// immediate stored notification's title/icon pair. Display elision and the
// wall-clock second are not identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AchievementDedupKey {
    title: String,
    icon: String,
}

#[derive(Default)]
struct AchievementDelivery {
    stored: bool,
    polled: bool,
}

fn achievement_dedup_key(achievement: &Achievement) -> Option<AchievementDedupKey> {
    let title=achievement.name.chars().map(|c|if c.is_control(){' '}else{c})
        .collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    // The URL/path can be case-sensitive; don't lowercase the actual icon.
    let icon=achievement.icon.trim().to_owned();
    (!title.is_empty()||!icon.is_empty()).then_some(AchievementDedupKey{title,icon})
}

fn steam_achievement_text_lane(card: Rect) -> (f32, f32) {
    // Match the existing Steam card's badge and text columns. At and above
    // its nominal height these stay fixed, so a taller title never moves X.
    let pad = 12.0_f32.min(card.height() * 0.16);
    let icon_side = (card.height() - 2.0 * pad).clamp(0.0, 48.0).min(card.width() * 0.25);
    let left = card.left() + pad + icon_side + 12.0_f32.min(card.width() * 0.04);
    (left, (card.right() - left - pad).max(1.0))
}

fn steam_achievement_galley(
    painter: &egui::Painter, text: &str, font: egui::FontId, width: f32, rows: usize,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, egui::Color32::PLACEHOLDER, width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job.clone());
    if !job.wrap.break_anywhere && galley.rect.union(galley.mesh_bounds).width() > width {
        // Long unbroken localized words (e.g. compound nouns or unspaced CJK)
        // need character wrapping to stay inside the two-row text lane.
        job.wrap.break_anywhere = true;
        painter.layout_job(job)
    } else {
        galley
    }
}

/// Keep ordinary Steam cards unchanged when both lines fit. For an elided
/// title or description, reuse the shared card, badge and pose and reserve
/// measured room for up to two lines of each in their own bands.
fn paint_expanded_steam_achievement(
    painter: &egui::Painter, placement: ToastPlacement,
    spec: &crate::bigpicture::steam_skin_overlay::SteamToastSpec, reduced_motion: bool,
) -> Option<Rect> {
    use crate::bigpicture::steam_skin_overlay as skin;
    let viewport = placement.bounds;
    let nominal = skin::compute_toast_rect_in_corner(viewport, placement.anchor, 0.0);
    let room = viewport.height() - 2.0 * skin::TOAST_MARGIN.min(viewport.height() * 0.10);
    if nominal.height() < skin::TOAST_HEIGHT || room <= nominal.height() {
        return None;
    }
    let (tag, title, subtitle) = spec.resolved_copy();
    let (left, width) = steam_achievement_text_lane(nominal);
    let title_font = w::font_bold(15.0);
    let subtitle_font = w::font(12.0);
    let single_title = steam_achievement_galley(painter, &title, title_font.clone(), width, 1);
    let single_subtitle = steam_achievement_galley(painter, &subtitle, subtitle_font.clone(), width, 1);
    if !single_title.elided && !single_subtitle.elided {
        return None;
    }
    let expanded = |single: &egui::Galley, text: &str, font| {
        let galley = single.elided.then(|| steam_achievement_galley(painter, text, font, width, 2))?;
        (galley.rows.len() == 2).then_some(galley)
    };
    let long_title = expanded(&single_title, &title, title_font);
    let long_subtitle = expanded(&single_subtitle, &subtitle, subtitle_font);
    let tag = steam_achievement_galley(painter, tag, w::font_semibold(11.0), width, 1);
    // If both do not fit the available height, prefer preserving the existing
    // two-line title. Only paint a second subtitle row when its ink is safe.
    let (wrapped_title, wrapped_subtitle, height) = [
        (long_title.as_ref(), long_subtitle.as_ref()),
        (long_title.as_ref(), None),
        (None, long_subtitle.as_ref()),
    ].into_iter().find_map(|(title, subtitle)| {
        if title.is_none() && subtitle.is_none() {
            return None;
        }
        let title_h = title.unwrap_or(&single_title).size().y;
        let subtitle_h = subtitle.unwrap_or(&single_subtitle).size().y;
        // Centers of the shared title/subtitle are at 50%/78%. Leave room
        // between bands, and below the subtitle, without shrinking any font.
        let height = (((title_h + tag.size().y.max(subtitle_h)) * 0.5 + 3.0) / 0.28)
            .max((subtitle_h * 0.5 + 3.0) / 0.22)
            .ceil()
            .max(nominal.height());
        (height <= room).then_some((title, subtitle, height))
    })?;
    let top = if placement.anchor.y() == Align::Min { nominal.top() } else { nominal.bottom() - height };
    let resting = Rect::from_min_size(egui::pos2(nominal.left(), top), vec2(nominal.width(), height));
    let pose = skin::SteamToastPose::for_frame(painter.ctx(), spec.elapsed_ms, spec.duration_ms, placement.anchor, reduced_motion)?;
    let mut base = spec.clone();
    if let skin::SteamToastKind::AchievementUnlock { title, description, .. } = &mut base.kind {
        if wrapped_title.is_some() {
            title.clear();
        }
        if wrapped_subtitle.is_some() {
            description.clear();
        }
    }
    if let Some(visible) = skin::paint_steam_toast_at(
        painter, viewport, &base, placement.anchor, reduced_motion, resting,
    ) {
        let clipped = painter.with_clip_rect(visible);
        for (wrapped, band, color) in [
            (wrapped_title, 0.50, skin::COLOR_TEXT_PRIMARY),
            (wrapped_subtitle, 0.78, skin::COLOR_TEXT_SECONDARY),
        ] {
            if let Some(galley) = wrapped {
                let y = resting.top() + band * height - galley.size().y * 0.5;
                let origin = egui::pos2(left + pose.dx, y) - galley.rect.min.to_vec2();
                clipped.galley(origin, galley.clone(), color.gamma_multiply(pose.alpha));
            }
        }
    }
    // Reserve the full resting footprint during entry and exit, including a
    // clipped first frame, so neighboring HUD cards cannot overlap.
    Some(resting)
}

#[derive(Default, Debug, Clone, Copy)]
pub(super) struct StackFootprint {
    pub(super) occupied: Option<Rect>,
    pub(super) count: usize,
}

impl Notifications {
    pub(super) fn start(&mut self, app_id: AppId) {
        self.start_at(app_id, unix_seconds());
    }

    fn start_at(&mut self, app_id: AppId, since: u64) {
        self.retire_active();
        *self = Self {
            quiet: self.quiet,
            private: self.private,
            last_since: self.last_since,
            root_ctx: self.root_ctx.clone(),
            next_presentation_id: self.next_presentation_id,
            ..Self::default()
        };
        if app_id == 0 {
            return;
        }
        // The IPC poll reply echoes seconds, not a request ID. Do not accept a
        // previous generation's reply if two starts land in the same second.
        self.stored_since = since;
        self.last_since = since.max(self.last_since.saturating_add(1));
        self.session = Some((app_id, self.last_since));
    }

    /// A renderer replacement is not a new authenticated game launch. Retire
    /// every old presentation and poll generation but retain the same launch's
    /// consumed completion identities. Only an actual start admits a new app.
    pub(super) fn restart_renderer(&mut self, app_id: AppId) {
        self.restart_renderer_at(app_id, unix_seconds());
    }

    fn restart_renderer_at(&mut self, app_id: AppId, since: u64) {
        if app_id == 0 || !self.session.is_some_and(|(id, _)| id == app_id) {
            // In particular, a renderer arriving after account retirement
            // cannot recreate the absent achievement session by itself.
            self.start_at(0, since);
            return;
        }
        self.clear_presentation();
        self.next_poll = None;
        self.stored_since = self.stored_since.max(since);
        self.last_since = since.max(self.last_since.saturating_add(1));
        self.session = Some((app_id, self.last_since));
    }

    fn retire_active(&mut self) {
        for active in self.active.drain(..) {
            active.wake_last_painter();
        }
    }

    fn wake_active_painters(&self) {
        for active in &self.active { active.wake_last_painter(); }
    }

    // Higher-priority feedback takes the drawing space without refreshing
    // this routine queue. Drop each already-painted card, retaining only
    // unpainted offers with their original FIFO position and admission age.
    pub(super) fn yield_to_priority_feedback(&mut self) {
        self.active.retain(|toast| {
            if toast.visible_until.get().is_some() {
                toast.wake_last_painter();
                false
            } else { true }
        });
    }

    pub(super) fn yield_to_verified_screenshot_at(&mut self, now: Instant) {
        let boot = presentation_boottime();
        self.active.retain(|toast| {
            if now >= toast.admitted + PENDING_TOAST_TTL
                || boot_remaining(toast.admission_boot_deadline, boot).is_some_and(|left| left.is_zero())
                || toast.remaining_at(now, boot).is_zero()
            {
                toast.wake_last_painter();
                false
            } else {
                toast.pause_for_screenshot_at(now, boot);
                true
            }
        });
    }

    fn clear_presentation(&mut self) {
        self.native_hook = NativeHookAchievements::default();
        self.retire_active();
        self.queue.clear();
        self.waiting.clear();
    }

    pub(super) fn set_quiet(&mut self, quiet: bool) {
        if self.quiet == quiet {
            return;
        }
        self.quiet = quiet;
        self.clear_presentation();
        self.next_poll = None;
        if !quiet && let Some((_, since)) = &mut self.session {
            // CheckAchievementUnlocks compares inclusive, whole-second timestamps.
            // Skip the muted interval, including the ambiguous transition second.
            let now = unix_seconds();
            self.stored_since = self.stored_since.max(now.saturating_add(1));
            // A second quiet cycle in the same second must still retire
            // the first cycle's in-flight polling generation.
            *since = (*since).max(now.saturating_add(1)).max(self.last_since.saturating_add(1));
            self.last_since = *since;
        }
    }

    pub(super) fn set_private(&mut self, private: bool) {
        let revoke_preview = private && !self.private;
        // Keep delivery, but never recover a preview that was admitted or
        // displayed in private mode. Dedupe uses the original identity.
        if self.private || private {
            for active in &mut self.active {
                redact_achievement(&mut active.achievement);
            }
            for toast in self.queue.iter_mut().chain(self.waiting.iter_mut()) {
                redact_achievement(&mut toast.achievement);
            }
        }
        self.private = private;
        if revoke_preview {
            // Redact every already-painted card, including on an independent
            // viewport whose static reduced-motion stack might otherwise sleep.
            self.wake_active_painters();
        }
    }

    pub(super) fn poll(&mut self, client: &client::Client, ctx: &egui::Context) {
        if self.quiet {
            return;
        }
        let Some((app_id, since)) = self.session else { return };
        let now = Instant::now();
        if self.next_poll.is_none_or(|next| now >= next) {
            self.next_poll = Some(now + POLL_INTERVAL);
            client.send(client::Command::CheckAchievementUnlocks {
                app_id,
                since,
                seen: self.seen.iter().copied().collect(),
                language: i18n::language().steam_name().into(),
            });
        }
        if let Some(next) = self.next_poll {
            ctx.request_repaint_after_for(next.saturating_duration_since(now), egui::ViewportId::ROOT);
        }
    }

    fn ready_len(&self) -> usize {
        self.queue.len() + self.active.len()
    }

    fn promote_waiting(&mut self, now: Instant, boot: Option<Duration>) {
        self.active.retain(|toast| {
            if toast.remaining_at(now, boot).is_zero() {
                toast.wake_last_painter();
                false
            } else { true }
        });
        self.queue.retain(|toast| toast.is_fresh_at(now, boot));
        self.waiting.retain(|toast| toast.is_fresh_at(now, boot));
        while self.ready_len() < MAX_QUEUED_TOASTS {
            let Some(toast) = self.waiting.pop_front() else { break };
            // Promotion does not restart the original admission deadline.
            self.queue.push_back(toast);
        }
    }

    fn queue_completion(&mut self, achievement: &Achievement, now: Instant, event_age: Duration) {
        self.queue_completion_at(achievement, now, event_age, presentation_boottime());
    }

    fn queue_completion_at(
        &mut self, achievement: &Achievement, now: Instant, event_age: Duration,
        boot: Option<Duration>,
    ) {
        // Poll replies may arrive late. Keep a dated completion's known age
        // when translating once into the monotonic presentation clock; a poll
        // response or later promotion is not a fresh unlock.
        if event_age >= PENDING_TOAST_TTL {
            return;
        }
        let Some(admitted) = now.checked_sub(event_age) else { return };
        self.promote_waiting(now, boot);
        let ready = self.ready_len() < MAX_QUEUED_TOASTS;
        if !ready && self.waiting.len() >= MAX_WAITING_TOASTS {
            return;
        }
        let mut achievement = achievement.clone();
        if self.private {
            redact_achievement(&mut achievement);
        }
        let Some(id) = self.next_presentation_id.checked_add(1) else { return; };
        self.next_presentation_id = id;
        let admission_boot_deadline = boot.and_then(|stamp| stamp.checked_add(PENDING_TOAST_TTL - event_age));
        let toast = PendingAchievement { id, admitted, admission_boot_deadline, achievement };
        if ready {
            self.queue.push_back(toast);
        } else {
            self.waiting.push_back(toast);
        }
    }

    pub(super) fn enqueue(&mut self, app_id: AppId, since: u64, achievements: &[(u32, Achievement)]) {
        self.enqueue_at(app_id, since, achievements, Instant::now(), unix_seconds());
    }

    fn enqueue_at(
        &mut self, app_id: AppId, since: u64, achievements: &[(u32, Achievement)],
        now: Instant, received_unix: u64,
    ) {
        if self.quiet || self.session != Some((app_id, since)) {
            return;
        }
        for (id, a) in achievements {
            // The actual producer is a completion-only watch. A locked
            // snapshot/progress row must not reserve the real unlock's ID or
            // consume its presentation slot, even if received on this route.
            if !a.unlocked || (a.unlock_time != 0 && a.unlock_time < since) {
                continue;
            }
            if !self.seen.insert(*id) {
                continue;
            }
            if let Some(key)=achievement_dedup_key(a) {
                let delivery=self.seen_keys.entry(key).or_default();
                // Only one prior immediate notification can reconcile with a
                // fresh numeric ID. Two different numeric IDs never collapse
                // into each other, even with identical labels/icons.
                let already_stored=delivery.stored&&!delivery.polled;
                delivery.polled=true;
                if already_stored {continue;}
            }
            self.queue_completion(a, now, dated_unlock_age(a.unlock_time, received_unix));
        }
    }

    pub(super) fn enqueue_stored(&mut self, app_id: AppId, achievements: &[Achievement]) {
        self.enqueue_stored_at(app_id, achievements, Instant::now(), unix_seconds());
    }

    fn enqueue_stored_at(
        &mut self, app_id: AppId, achievements: &[Achievement], now: Instant, received_unix: u64,
    ) {
        if self.quiet || !self.session.is_some_and(|(id, _)| id == app_id) {
            return;
        }
        for a in achievements {
            // Stored receipts carry only confirmed completion, not progress.
            // Keep the previous generation/dated checks before deduplication.
            if !a.unlocked || (a.unlock_time != 0 && a.unlock_time < self.stored_since) { continue; }
            match achievement_dedup_key(a) {
                Some(key) => {
                    let delivery=self.seen_keys.entry(key).or_default();
                    if delivery.stored {continue;}
                    delivery.stored=true;
                    if delivery.polled {continue;}
                }
                None => {
                    if self.seen_unnamed_stored {
                        continue;
                    }
                    self.seen_unnamed_stored = true;
                }
            }
            self.queue_completion(a, now, dated_unlock_age(a.unlock_time, received_unix));
        }
    }

    fn advance(&mut self, now: Instant, visible: bool) -> Option<Instant> {
        self.advance_with_boot_at(now, visible, presentation_boottime())
    }

    fn advance_with_boot_at(
        &mut self, now: Instant, visible: bool, boot: Option<Duration>,
    ) -> Option<Instant> {
        if self.quiet {
            self.clear_presentation();
            return None;
        }
        let old_ids: Vec<_> = self.active.iter().map(|toast| toast.id).collect();
        if !visible {
            while let Some(active) = self.active.pop_back() {
                if active.visible_until.get().is_none() {
                    // Requeue only never-painted offers, in their original
                    // FIFO order and without minting a new identity or TTL.
                    self.queue.push_front(PendingAchievement {
                        id: active.id,
                        admitted: active.admitted,
                        admission_boot_deadline: active.admission_boot_deadline,
                        achievement: active.achievement,
                    });
                } else {
                    active.wake_last_painter();
                }
            }
        }
        self.promote_waiting(now, boot);
        while visible && self.active.len() < MAX_VISIBLE_TOASTS {
            let Some(slot) = (0..MAX_VISIBLE_TOASTS)
                .find(|&slot| !self.active.iter().any(|toast| toast.slot == slot)) else { break; };
            let Some(toast) = self.queue.pop_front() else { break; };
            self.active.push_back(ActiveAchievement {
                id: toast.id,
                slot,
                achievement: toast.achievement,
                admitted: toast.admitted,
                admission_boot_deadline: toast.admission_boot_deadline,
                visible_until: Cell::default(),
                visible_boot_deadline: Cell::default(),
                screenshot_remaining: Cell::default(),
                screenshot_yielded: Cell::default(),
                paint_target: RefCell::default(),
            });
        }
        // A sibling can arrive/expire while an existing reduced-motion card
        // is visible. Wake its painter for a new stack layout, not just on
        // the first/last visibility edge.
        if self.active.iter().map(|toast| toast.id).ne(old_ids) {
            self.wake_active_painters();
        }
        self.active.iter().map(ActiveAchievement::deadline).min()
    }

    pub(super) fn update(&mut self, visible: bool, ctx: &egui::Context) {
        self.update_at(visible, ctx, Instant::now());
    }

    pub(super) fn sync_native_hook(
        &mut self, observation: NativeHookAchievements, ctx: &egui::Context, now: Instant,
    ) {
        if self.native_hook.scope.is_some() && self.native_hook.scope != observation.scope {
            // Login/app/launch changes are stronger than a covered view.
            self.clear_presentation();
        } else if self.native_hook.output.is_some() && self.native_hook != observation {
            // Loss or replacement of the visible output retires only painted
            // cards. The unpainted offers keep FIFO and their admission TTL.
            self.advance(now, false);
        }
        self.native_hook = observation;
        self.update_at(observation.visible(), ctx, now);
    }

    pub(super) fn native_hook_ready(
        &mut self, observation: NativeHookAchievements, now: Instant,
    ) -> bool {
        if observation.visible() && self.native_hook == observation {
            return true;
        }
        if self.native_hook.scope.is_some() && self.native_hook.scope != observation.scope {
            self.clear_presentation();
        } else if self.native_hook.output.take().is_some() {
            self.advance(now, false);
        }
        // Paint can only revoke. A new grant belongs to the next ROOT tick.
        false
    }

    fn update_at(&mut self, visible: bool, ctx: &egui::Context, now: Instant) {
        self.root_ctx = Some(ctx.clone());
        let before = self.visible_signature_at(now);
        let boot = presentation_boottime();
        self.advance_with_boot_at(now, visible, boot);
        if before != self.visible_signature_at(now) {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        if let Some(delay) = self.active.iter().map(|toast| toast.remaining_at(now, boot)).min() {
            ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT);
        }
    }

    fn visible_signature_at(&self, now: Instant) -> [u64; MAX_VISIBLE_TOASTS] {
        self.visible_signature_with_boot_at(now, presentation_boottime())
    }

    fn visible_signature_with_boot_at(
        &self, now: Instant, boot: Option<Duration>,
    ) -> [u64; MAX_VISIBLE_TOASTS] {
        let mut ids = [0; MAX_VISIBLE_TOASTS];
        if !self.quiet {
            for (slot, toast) in ids.iter_mut().zip(
                self.active.iter().filter(|toast| !toast.remaining_at(now, boot).is_zero())
            ) {
                *slot = toast.id;
            }
        }
        ids
    }

    /// Identity-only change detector for ROOT and each independent viewport.
    pub(super) fn visible_signature(&self) -> [u64; MAX_VISIBLE_TOASTS] {
        self.visible_signature_at(Instant::now())
    }

    pub(super) fn visible(&self) -> bool {
        !self.quiet && self.active.iter().any(|toast| Instant::now() < toast.deadline())
    }

    fn displayed_title(&self, achievement: &Achievement) -> Option<String> {
        if self.private {
            return None;
        }
        let title = clean_toast_title(&achievement.name);
        (!title.is_empty()).then_some(title)
    }

    fn steam_achievement_kind(
        &self, achievement: &Achievement,
    ) -> crate::bigpicture::steam_skin_overlay::SteamToastKind {
        use crate::bigpicture::steam_skin_overlay::SteamToastKind;
        let title = self.displayed_title(achievement)
            .unwrap_or_else(|| t!("Achievement unlocked").to_string());
        let description = if self.private {
            String::new()
        } else {
            clean_toast_text(&achievement.description, MAX_TOAST_BODY_CHARS)
        };
        // The Steam skin selects a distinctive rarity tag and art independently
        // of the title/body. Private mode must not pass its identifying value.
        let rare_percent = if !self.private && achievement.global_percent.is_finite()
            && achievement.global_percent > 0.0
        {
            achievement.global_percent
        } else {
            f32::NAN
        };
        SteamToastKind::AchievementUnlock { title, description, rare_percent }
    }

    #[cfg(test)]
    pub(super) fn show(
        &self, ctx: &egui::Context, theme: &Theme, corner: ToastCorner,
        reduced_motion: bool, overlay_open: bool,
    ) -> Option<Rect> {
        self.show_at(ctx, theme, ToastPlacement::from_policy(ctx.content_rect(), corner, overlay_open), reduced_motion)
    }

    /// Reserve the actual painted stack footprint and count for the shared
    /// routine HUD budget. Offers without room retain their admission TTL
    /// and no presentation clock until there is a real slot to paint.
    pub(super) fn show_stack(
        &self, ctx: &egui::Context, theme: &Theme, placement: ToastPlacement, reduced_motion: bool,
    ) -> StackFootprint {
        self.show_stack_at_time(ctx, theme, placement, reduced_motion, Instant::now())
    }

    pub(super) fn show_native_hook_stack(
        &mut self, ctx: &egui::Context, theme: &Theme, placement: ToastPlacement,
        reduced_motion: bool, observation: NativeHookAchievements, now: Instant,
    ) -> StackFootprint {
        if !self.native_hook_ready(observation, now) {
            return StackFootprint::default();
        }
        self.show_stack_at_time(ctx, theme, placement, reduced_motion, now)
    }

    #[cfg(test)]
    pub(super) fn show_at(
        &self, ctx: &egui::Context, theme: &Theme, placement: ToastPlacement, reduced_motion: bool,
    ) -> Option<Rect> {
        self.show_stack(ctx, theme, placement, reduced_motion).occupied
    }

    #[cfg(test)]
    fn show_at_time(
        &self, ctx: &egui::Context, theme: &Theme, placement: ToastPlacement, reduced_motion: bool,
        now: Instant,
    ) -> Option<Rect> {
        self.show_stack_at_time(ctx, theme, placement, reduced_motion, now).occupied
    }

    fn show_stack_at_time(
        &self, ctx: &egui::Context, theme: &Theme, placement: ToastPlacement,
        reduced_motion: bool, now: Instant,
    ) -> StackFootprint {
        self.show_stack_with_boot_at(ctx, theme, placement, reduced_motion, (now, presentation_boottime()))
    }

    fn show_stack_with_boot_at(
        &self, ctx: &egui::Context, theme: &Theme, mut placement: ToastPlacement,
        reduced_motion: bool, (now, boot): (Instant, Option<Duration>),
    ) -> StackFootprint {
        let mut stack = StackFootprint::default();
        if self.quiet { return stack; }
        let steam = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx);
        for active in &self.active {
            if active.remaining_at(now, boot).is_zero() {
                if let Some(root) = &self.root_ctx { root.request_repaint_of(egui::ViewportId::ROOT); }
                continue;
            }
            if now < active.admitted { continue; }
            let aperture = if steam { placement.steam_aperture(reduced_motion) } else { placement };
            let content = aperture.bounds;
            if !content.is_finite() || !content.is_positive() { break; }
            if stack.count > 0 {
                // Do not squeeze a cropped stub into an already occupied
                // corner. Native cards need their 42pt badge and real frame
                // margins; Steam uses its official nominal card height.
                let fits = if steam {
                    let nominal = crate::bigpicture::steam_skin_overlay::compute_toast_rect_in_corner(content, placement.anchor, 0.0);
                    nominal.height() >= crate::bigpicture::steam_skin_overlay::TOAST_HEIGHT
                } else {
                    content.height() >= 62.0 + 22.0_f32.min(content.height() * 0.10)
                };
                if !fits { break; }
            }
            if let Some(resting) = self.show_card_at_time(active, ctx, theme, aperture, reduced_motion, (now, boot)) {
                let resting = resting.intersect(content);
                if !resting.is_positive() { break; }
                stack.occupied = Some(stack.occupied.map_or(resting, |old| old.union(resting)));
                stack.count += 1;
                placement = placement.after(Some(resting));
            }
        }
        stack
    }

    fn show_card_at_time(
        &self, active: &ActiveAchievement, ctx: &egui::Context, theme: &Theme,
        placement: ToastPlacement, reduced_motion: bool, (now, boot): (Instant, Option<Duration>),
    ) -> Option<Rect> {
        let achievement = &active.achievement;
        let content = placement.bounds;
        let was_unpainted = active.visible_until.get().is_none()
            || active.screenshot_remaining.get().is_some();
        let Some(remaining) = active.begin_paint_with_boot_at(now, boot) else {
            if active.remaining_at(now, boot).is_zero()
                && let Some(root_ctx) = self.root_ctx.as_ref()
            {
                // A frame interruption past expiry must immediately wake ROOT
                // to retire the stale card and promote any queued unlock.
                root_ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
            return None;
        };
        let duration_ms = TOAST_DURATION.as_millis() as u32;
        let elapsed_ms = TOAST_DURATION.saturating_sub(remaining).as_millis() as u32;
        let viewport = ctx.viewport_id();
        let _ = active.paint_target.replace(Some((ctx.clone(), viewport)));
        // ROOT previously scheduled the pending deadline. The independent
        // game painter also needs the real expiry, even with reduced motion.
        let expiry_delay = active.remaining_at(now, boot);
        ctx.request_repaint_after_for(expiry_delay, viewport);
        if was_unpainted
            && let Some(root_ctx) = self.root_ctx.as_ref()
        {
            root_ctx.request_repaint_after_for(expiry_delay, egui::ViewportId::ROOT);
        }
        if crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx) {
            let spec = crate::bigpicture::steam_skin_overlay::SteamToastSpec {
                kind: self.steam_achievement_kind(achievement),
                elapsed_ms,
                duration_ms,
                hide_preview: self.private,
            };
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique(("overlay-achievement-notification-steam", active.slot)),
            ));
            use crate::bigpicture::steam_skin_overlay as skin;
            if let Some(resting) = paint_expanded_steam_achievement(&painter, placement, &spec, reduced_motion) {
                return Some(resting);
            }
            if placement.anchor == Align2::RIGHT_BOTTOM && !reduced_motion {
                let _ = skin::paint_steam_toast(&painter, content, &spec);
            } else {
                let _ = skin::paint_steam_toast_in_corner(&painter, content, &spec, placement.anchor, reduced_motion);
            }
            // Reserve the resting slot even during an almost-transparent fade.
            return Some(skin::compute_toast_rect_in_corner(content, placement.anchor, 0.0));
        }
        // Reduced motion uses a static card from its first paint, as on Steam.
        // Its expiry is already scheduled above; only animated cards need fade ticks.
        let alpha = if reduced_motion {
            1.0
        } else {
            crate::bigpicture::steam_skin_overlay::toast_alpha_and_tick(ctx, elapsed_ms, duration_ms)
        };
        let _scale = sanitize_scale(ctx.pixels_per_point());
        let max_w = toast_max_width(content.width());
        let max_h = toast_max_height(content.height());
        let text_w = (max_w - 76.0).clamp(1.0, 234.0);
        let area = placement.area(egui::Id::unique(("overlay-achievement-notification", active.slot)), 20.0, 22.0)
            .show(ctx, |ui| {
                ui.multiply_opacity(alpha);
                ui.set_clip_rect(ui.clip_rect().intersect(content));
                egui::Frame::new()
                    .fill(theme.raised)
                    .stroke(Stroke::new(1.0, theme.accent))
                    .corner_radius(theme.corner_small())
                    .inner_margin(Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.set_max_height(max_h);
                        ui.horizontal(|ui| {
                            let (icon, _) = ui.allocate_exact_size(vec2(42.0, 42.0), egui::Sense::hover());
                            if self.private || !w::paint_cover(ui, icon, &achievement.icon, CornerRadius::same(4)) {
                                ui.painter().text(icon.center(), Align2::CENTER_CENTER, icons::TROPHY, w::font(24.0), theme.accent);
                            }
                            ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                                ui.set_max_width(text_w);
                                ui.add(egui::Label::new(w::text(t!("Achievement unlocked"), 12.0, theme.accent)).truncate());
                                if let Some(title) = self.displayed_title(achievement) {
                                    ui.add(egui::Label::new(w::text_semibold(title, 15.0, theme.text)).truncate());
                                }
                            });
                        });
                    });
            });
        Some(area.response.rect.intersect(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_hook_top_right_achievement_and_replay_avoid_same_frame_perf_ink() {
        use crate::app::{ReplayFeedbackKey, Toast};
        use crate::bigpicture::perf_hud_layout::{PerfHudSnapshot, PerfOverlayLevel};
        use crate::builtin::settings::FpsCorner;
        use crate::bigpicture::steam_skin_overlay::{COLOR_PANEL_BG, TOAST_HEIGHT, TOAST_MARGIN};
        use egui::{FontDefinitions, FontFamily, Shape};
        use super::super::{HudQuiet, managed_hud_appearance, paint_game_notice_stack, paint_hook_perf_panel, sync_overlay_active_skin_ctx};

        fn card(out: &egui::FullOutput, label: &str) -> Option<Rect> {
            card_in(&out.shapes, label)
        }
        fn card_in(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Rect> {
            let ink = shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.job.text == label => {
                    let ink = s.shape.visual_bounding_rect().intersect(s.clip_rect);
                    ink.is_positive().then_some(ink)
                }
                _ => None,
            })?;
            // The same-size blurred shadow is submitted first and four points lower.
            // These samples are before exit fade: require the real opaque card face.
            shapes.iter().find_map(|s| match &s.shape {
                Shape::Rect(r) if r.fill == COLOR_PANEL_BG && (r.rect.height() - TOAST_HEIGHT).abs() < 0.1
                    && r.rect.contains(ink.center()) => Some(r.rect.intersect(s.clip_rect)),
                _ => None,
            })
        }

        for (lang, names, replay_names) in [
            (i18n::Lang::English, ["Award one", "Award two", "Award three"], ["Replay started", "Clip saved"]),
            (i18n::Lang::SimplifiedChinese, ["成就一", "成就二", "成就三"], ["已开始回放", "已保存片段"]),
        ] {
            for (width_px, ppp) in [(1280.0, 1.0), (1280.0, 1.5), (560.0, 1.0), (560.0, 1.5)] {
                for reduced in [false, true] {
                    crate::builtin::with_language(lang, || {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let mut fonts = FontDefinitions::default();
                        let fallback = fonts.families[&FontFamily::Proportional].clone();
                        for family in ["semibold", "bold"] {
                            fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
                        }
                        ctx.set_fonts(fonts);
                        sync_overlay_active_skin_ctx(&ctx, true);
                        let theme = Theme::aurora();
                        let at = Instant::now();
                        let obs = NativeHookAchievements {
                            scope: Some(HookAchievementScope { owner: 11, login: 1, app: 7, launch: 9 }),
                            output: Some(HookAchievementOutput { connection: 1, output: 2, resource: 3, peer: 4, birth: 5 }),
                        };
                        let fps = PerfOverlayLevel::FpsOnly;
                        let capture = PerfHudSnapshot { native_fps: Some(61.0), ..Default::default() };
                        let mut notices = Notifications::default();
                        notices.start_at(7, 100);
                        // Use the real Hook painter with a committed, in-memory
                        // 100% text setting; never lazily read host preferences.
                        let mut picture = crate::bigpicture::BigPicture::default();
                        picture.seed_perf_hud_accessibility(100, true);
                        let mut frame = |notices: &mut Notifications, time: Instant, height: f32,
                                         level: PerfOverlayLevel, observation: NativeHookAchievements, hud: &[Toast]| {
                            let mut panel: Option<Rect> = None;
                            let mut stack = StackFootprint::default();
                            let mut raw = egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width_px / ppp, height))),
                                ..Default::default()
                            };
                            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                            let mut out = ctx.run_ui(raw, |ui| {
                                let ctx = ui.ctx();
                                panel = paint_hook_perf_panel(ctx, &mut picture, level, &capture,
                                    managed_hud_appearance(level, FpsCorner::TopRight, false), (7, 9), [None; 2]).map(|draw| draw.panel_rect);
                                let mut placement = ToastPlacement::new(ctx.content_rect(), Align2::RIGHT_TOP, false);
                                placement.hook_perf = panel;
                                stack = paint_game_notice_stack(notices, true, Some(observation),
                                    HudQuiet::default().allowed(hud), false, true, ctx, &theme, 1.0, time,
                                    true, true, placement, reduced, false);
                            });
                            textures.finish(&mut out);
                            if let Some(rect) = panel {
                                assert!(rect.is_positive(), "a painted HUD must reserve nonempty panel geometry");
                            }
                            (panel, stack, out)
                        };
                        let h = 720.0 / ppp;
                        let enqueue = |n: &mut Notifications, i: usize, now| {
                            let unlock = Achievement { name: names[i].into(), unlocked: true, ..Default::default() };
                            n.enqueue_at(7, 100, &[(i as u32 + 1, unlock)], now, 100);
                            n.sync_native_hook(obs, &ctx, now);
                        };
                        enqueue(&mut notices, 0, at);
                        // Tight but nonempty: the FPS pill fits, the original edge cannot fit a full card.
                        let (p, stack, out) = frame(&mut notices, at, 76.0, fps, obs, &[]);
                        assert!(p.is_some(), "the actual managed painter must submit a panel");
                        assert_eq!(stack.count, 0);
                        assert!(card(&out, names[0]).is_none());
                        assert!(notices.active[0].visible_until.get().is_none());
                        assert_eq!(notices.active[0].deadline(), at + PENDING_TOAST_TTL);

                        for i in 0..3 {
                            let now = at + Duration::from_millis(600 * (i as u64 + 1));
                            if i > 0 { enqueue(&mut notices, i, now); }
                            let _ = frame(&mut notices, now, h, fps, obs, &[]); // first ink may be transparent
                            let (p, stack, out) = frame(&mut notices, now + Duration::from_millis(220), h, fps, obs, &[]);
                            let p = p.expect("current, painted FPS panel");
                            assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))
                                && s.shape.visual_bounding_rect().intersect(s.clip_rect).intersect(p).is_positive()));
                            assert_eq!(stack.count, i + 1);
                            let cards: Vec<_> = names[..=i].iter().map(|label| card(&out, label).expect("actual card and label")).collect();
                            assert!(cards.iter().all(|r| r.is_positive() && r.top() >= p.bottom()
                                && !r.intersect(p).is_positive()));
                            assert!(cards.windows(2).all(|w| w[0].bottom() < w[1].top()), "FIFO and nonoverlap");
                            for label in &names[..=i] {
                                let glyphs: Vec<_> = out.shapes.iter().filter(|s| matches!(&s.shape,
                                    Shape::Text(t) if t.galley.job.text == *label)).cloned().collect();
                                let mut has_ink = false;
                                for prim in ctx.tessellate(glyphs, out.pixels_per_point) {
                                    if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                                        let mut bounds = Rect::NOTHING;
                                        for v in mesh.vertices.iter().filter(|v| v.color.a() > 0) {
                                            bounds.extend_with(v.pos);
                                        }
                                        let ink = bounds.intersect(prim.clip_rect);
                                        if ink.is_positive() {
                                            assert!(!ink.intersect(p).is_positive(), "tessellated notice over HUD");
                                            has_ink = true;
                                        }
                                    }
                                }
                                assert!(has_ink, "no visible font-atlas triangles for the drawn label");
                            }
                            assert_eq!(notices.active[i].visible_until.get(), Some(now + TOAST_DURATION));
                        }

                        let typed: Vec<_> = replay_names.iter().enumerate().map(|(i, title)| Toast::replay_feedback_for_test(
                            ReplayFeedbackKey::new(11, 7, 3, 9, i as u64 + 1), *title, "", 5.0)).collect();
                        let now = at + Duration::from_secs(3);
                        let (p, stack, out) = frame(&mut notices, now, h, fps, obs, &typed);
                        let p = p.expect("actual same-pass panel");
                        assert_eq!(stack.count, 0, "typed replay feedback preempts the routine awards");
                        assert!(names.iter().all(|s| card(&out, s).is_none()));
                        let [start, saved] = replay_names.map(|s| card(&out, s).expect("typed replay ink"));
                        assert!(saved.top() >= p.bottom() && saved.bottom() < start.top());
                        assert!(!p.intersect(start).is_positive() && !p.intersect(saved).is_positive());

                        let (p, _, out) = frame(&mut notices, now, h, PerfOverlayLevel::Off, obs, &typed);
                        assert!(p.is_none());
                        let saved = card(&out, replay_names[1]).expect("saved receipt remains visible");
                        assert!((saved.top() - TOAST_MARGIN).abs() < 1.0, "Off releases the original corner immediately");

                        let without_faces: Vec<_> = out.shapes.iter().filter(|s|
                            !matches!(&s.shape, Shape::Rect(r) if r.fill == COLOR_PANEL_BG)).cloned().collect();
                        assert!(without_faces.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
                            if r.blur_width > 0.0 && r.rect.contains(saved.center()))));
                        assert!(card_in(&without_faces, replay_names[1]).is_none(),
                            "shadow, border and label alone are not a painted card face");
                        let (p, _, again) = frame(&mut notices, now, h, fps, obs, &typed);
                        assert!(card(&again, replay_names[1]).expect("restored HUD")
                            .top() >= p.expect("current pass reclaims the corner").bottom());
                        let (p, _, again) = frame(&mut notices, now, h, PerfOverlayLevel::Off, obs, &typed);
                        assert!(p.is_none());
                        assert_eq!(card(&again, replay_names[1]), Some(saved),
                            "repeated On/Off cannot retain the old panel's reservation");

                        // A new renderer cannot paint an old surface's offer even if the launch is unchanged.
                        let fresh = "Fresh output receipt";
                        let later = now + Duration::from_millis(100);
                        notices.enqueue_at(7, 100, &[(99, Achievement { name: fresh.into(), unlocked: true,
                            ..Default::default() })], later, 100);
                        notices.sync_native_hook(obs, &ctx, later);
                        let replacement = NativeHookAchievements {
                            scope: obs.scope,
                            output: obs.output.map(|old| HookAchievementOutput { birth: old.birth + 1, ..old }),
                        };
                        let (p, stack, out) = frame(&mut notices, later, h, PerfOverlayLevel::Off, replacement, &[]);
                        assert!(p.is_none() && stack.count == 0 && card(&out, fresh).is_none());
                        notices.sync_native_hook(replacement, &ctx, later);
                        let _ = frame(&mut notices, later, h, PerfOverlayLevel::Off, replacement, &[]);
                        let (_, _, out) = frame(&mut notices, later + Duration::from_millis(350), h,
                            PerfOverlayLevel::Off, replacement, &[]);
                        assert!((card(&out, fresh).expect("reauthorized output").top() - TOAST_MARGIN).abs() < 1.0);

                        notices.start_at(8, 110);
                        let next = NativeHookAchievements {
                            scope: Some(HookAchievementScope { owner: 11, login: 1, app: 8, launch: 10 }),
                            output: Some(HookAchievementOutput { connection: 2, output: 3, resource: 4, peer: 5, birth: 6 }),
                        };
                        notices.sync_native_hook(next, &ctx, now);
                        let (p, stack, out) = frame(&mut notices, now, h, PerfOverlayLevel::Off, next, &[]);
                        assert!(p.is_none() && stack.count == 0);
                        assert!(names.iter().chain(replay_names.iter()).all(|s| card(&out, s).is_none()));
                    });
                }
            }
        }
    }

    #[test]
    fn hud_and_achievement_paint_separate_cards_in_each_corner_on_both_skins() {
        use super::super::{render_toasts_hud, sync_overlay_active_skin_ctx};
        use crate::app::Toast;
        use egui::{FontDefinitions, FontFamily, Id, Shape};

        let theme = Theme::aurora();
        let screen = Rect::from_min_size(egui::pos2(35.0, 47.0), vec2(1280.0, 720.0));
        let toasts = [
            Toast::feedback_for_test("Screenshot probe", "", 5.0),
            Toast::feedback_for_test("Recording probe", "", 5.0),
        ];
        for steam in [false, true] {
            for corner in [Align2::LEFT_TOP, Align2::RIGHT_TOP, Align2::LEFT_BOTTOM, Align2::RIGHT_BOTTOM] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut fonts = FontDefinitions::default();
                let fallback = fonts.families[&FontFamily::Proportional].clone();
                for family in ["semibold", "bold"] {
                    fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
                }
                ctx.set_fonts(fonts);
                sync_overlay_active_skin_ctx(&ctx, steam);
                let mut notices = Notifications::default();
                notices.start(7);
                let admitted = Instant::now();
                notices.queue_completion(&Achievement { name: "Ach probe".into(), ..Default::default() }, admitted, Duration::ZERO);
                assert_eq!(notices.advance(admitted, true), Some(admitted + PENDING_TOAST_TTL));
                // The actual game painter may appear after the old five-second
                // offer clock would have already discarded the card.
                let first_frame = admitted + Duration::from_secs(8);
                assert_eq!(notices.advance(first_frame, true), Some(admitted + PENDING_TOAST_TTL));
                let no_surface = ToastPlacement::new(Rect::NOTHING, corner, false);
                assert!(notices.show_at_time(&ctx, &theme, no_surface, true, first_frame).is_none());
                assert!(notices.active.front().unwrap().visible_until.get().is_none());
                let mut render = |at| {
                    let mut achievement = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let placement = ToastPlacement::new(ui.ctx().content_rect(), corner, true);
                        achievement = notices.show_at_time(ui.ctx(), &theme, placement, true, at);
                        render_toasts_hud(
                            &toasts, false, steam, ui.ctx(), &theme, 1.0, true, placement.after(achievement), true, false,
                        );
                    });
                    textures.finish(&mut out);
                    (achievement.expect("achievement footprint"), out)
                };
                let _ = render(first_frame); // egui Area measures itself on its first pass.
                let (achievement, out) = render(first_frame + Duration::from_secs(1));
                let live = notices.active.front().unwrap();
                assert_eq!(live.visible_until.get(), Some(first_frame + TOAST_DURATION));
                assert!(out.shapes.iter().any(|s| matches!(&s.shape,
                    Shape::Text(t) if t.galley.job.text == "Ach probe"
                        && s.shape.visual_bounding_rect().intersect(s.clip_rect).intersect(achievement).is_positive()
                )), "the delayed offer reaches the visible game paint");
                let labels = ["Screenshot probe", "Recording probe"].map(|title| {
                    out.shapes.iter().find_map(|s| match &s.shape {
                        Shape::Text(t) if t.galley.job.text == title =>
                            Some(s.shape.visual_bounding_rect().intersect(s.clip_rect)),
                        _ => None,
                    }).expect("visible same-frame HUD label")
                });
                assert!(labels.iter().all(|r| r.is_positive() && !achievement.intersect(*r).is_positive()));
                assert!(!labels[0].intersect(labels[1]).is_positive());
                let hud_label = labels[0];
                let hud = if steam {
                    // Check the actual painted outer card, not just its label.
                    out.shapes.iter().find_map(|s| match &s.shape {
                        Shape::Rect(r) if (r.rect.width() - crate::bigpicture::steam_skin_overlay::TOAST_WIDTH).abs() < 0.1
                            && (r.rect.height() - crate::bigpicture::steam_skin_overlay::TOAST_HEIGHT).abs() < 0.1
                            && r.rect.contains(hud_label.center()) => Some(r.rect),
                        _ => None,
                    }).expect("painted Steam HUD card")
                } else {
                    ctx.memory(|m| m.area_rect(Id::unique("ov-toasts-hud"))).expect("Aurora HUD area")
                };
                assert!(screen.expand(1.0).contains_rect(achievement));
                assert!(screen.expand(1.0).contains_rect(hud));
                assert!(!achievement.intersect(hud).is_positive(), "{steam:?} {corner:?}: {achievement:?} {hud:?}");
                assert_eq!(achievement.center().x < screen.center().x, corner.x() == Align::Min);
                assert_eq!(hud.center().x < screen.center().x, corner.x() == Align::Min);
                assert_eq!(achievement.center().y < hud.center().y, corner.y() == Align::Min);
            }
        }
    }

    #[test]
    fn w52_m27u_visible_achievement_stack_respects_aperture_lifetimes_and_shared_budget() {
        use egui::{FontDefinitions, FontFamily, Shape};
        use super::super::{HudQuiet, render_toasts_hud_view_budget, sync_overlay_active_skin_ctx};
        let at = Instant::now();
        for steam in [false, true] {
            for corner in [Align2::LEFT_TOP, Align2::RIGHT_BOTTOM] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut fonts = FontDefinitions::default();
                let fallback = fonts.families[&FontFamily::Proportional].clone();
                for family in ["semibold", "bold"] {
                    fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
                }
                ctx.set_fonts(fonts);
                sync_overlay_active_skin_ctx(&ctx, steam);
                let theme = Theme::aurora();
                let mut notices = Notifications::default();
                notices.start_at(7, 100);
                let burst: Vec<_> = (1..=5).map(|id| (id, Achievement {
                    name:format!("Synthetic award {id}"), unlocked:true, ..Default::default()
                })).collect();
                notices.enqueue_at(7, 100, &burst, at, 100);
                // Drive both presentation clocks in the replay. Sampling real
                // CLOCK_BOOTTIME on every synthetic frame makes equal Instants
                // disagree on Linux and can turn the zero-age entry nonzero.
                let boot_start = notices.queue.front()
                    .and_then(|toast| toast.admission_boot_deadline)
                    .and_then(|deadline| deadline.checked_sub(PENDING_TOAST_TTL))
                    .unwrap_or(Duration::from_secs(100));
                let boot_at = |time: Instant| Some(boot_start + time.duration_since(at));
                assert_eq!(notices.advance_with_boot_at(at, true, boot_at(at)), Some(at + PENDING_TOAST_TTL));
                assert_eq!(notices.active.len(), MAX_VISIBLE_TOASTS);
                assert_eq!(notices.waiting.len(), 2);
                let first_signature = notices.visible_signature_with_boot_at(at, boot_at(at));
                let slots = notices.active.iter().map(|toast| toast.slot).collect::<Vec<_>>();
                assert_eq!(slots, [0, 1, 2]);
                let hud = [crate::app::Toast::feedback_for_test("Extra HUD card", "", 5.0)];
                let mut paint_motion = |n: &Notifications, time, height: f32, reduced_motion: bool| {
                    let screen = Rect::from_min_size(egui::pos2(23.0, 31.0), vec2(600.0, height));
                    let mut footprint = StackFootprint::default();
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let placement = ToastPlacement::new(ui.ctx().content_rect(), corner, false);
                        footprint = n.show_stack_with_boot_at(
                            ui.ctx(), &theme, placement, reduced_motion, (time, boot_at(time)),
                        );
                        render_toasts_hud_view_budget(
                            HudQuiet::default().allowed(&hud), false, steam, ui.ctx(), &theme,
                            1.0, true, placement.after(footprint.occupied), reduced_motion, false,
                            MAX_VISIBLE_TOASTS.saturating_sub(footprint.count),
                        );
                    });
                    textures.finish(&mut out);
                    let inks = (1..=5).map(|id| {
                        let label = format!("Synthetic award {id}");
                        out.shapes.iter().find_map(|shape| match &shape.shape {
                            Shape::Text(text) if text.galley.job.text == label => {
                                let ink = shape.shape.visual_bounding_rect().intersect(shape.clip_rect);
                                ink.is_positive().then_some(ink)
                            }
                            _ => None,
                        })
                    }).collect::<Vec<_>>();
                    let extra_hud = out.shapes.iter().any(|shape| matches!(&shape.shape,
                        Shape::Text(text) if text.galley.job.text == "Extra HUD card"));
                    (footprint, inks, extra_hud)
                };
                let _ = paint_motion(&notices, at, 120.0, true); // native Area measures on first pass
                let (tiny, inks, _) = paint_motion(&notices, at, 120.0, true);
                assert_eq!(tiny.count, 1);
                assert!(inks[0].is_some() && inks[1..].iter().all(Option::is_none));
                assert_eq!(notices.active[0].visible_until.get(), Some(at + TOAST_DURATION));
                assert!(notices.active.iter().skip(1).all(|toast| toast.visible_until.get().is_none()));

                if !steam {
                    // At the very same instant the non-reduced native card reserves
                    // its slot but has no ink yet. It fades in without a new admission.
                    let (entry, ink, _) = paint_motion(&notices, at, 120.0, false);
                    assert_eq!(entry.count, tiny.count);
                    assert!(ink.iter().all(Option::is_none), "normal entry still fades in");
                    assert_eq!(notices.active[0].visible_boot_deadline.get(), boot_at(at + TOAST_DURATION));
                    let (_, ink, _) = paint_motion(&notices, at + Duration::from_millis(250), 120.0, false);
                    assert!(ink[0].is_some() && ink[1..].iter().all(Option::is_none));
                    assert_eq!(notices.active[0].deadline(), at + TOAST_DURATION);
                }

                // A larger logical aperture (resolution or DPI change) makes
                // room for actual sibling cards, each with its own paint clock.
                let larger = at + Duration::from_secs(2);
                let _ = paint_motion(&notices, larger, 600.0, true);
                let (stack, inks, extra) = paint_motion(&notices, larger, 600.0, true);
                assert_eq!(stack.count, MAX_VISIBLE_TOASTS);
                assert!(inks[..3].iter().all(Option::is_some));
                assert!(inks[3..].iter().all(Option::is_none));
                assert!(!extra, "no fourth HUD card beyond the shared budget");
                let [a,b,c] = [inks[0].unwrap(), inks[1].unwrap(), inks[2].unwrap()];
                assert!(!a.intersect(b).is_positive() && !b.intersect(c).is_positive());
                assert_eq!(a.center().y < b.center().y, corner.y() == Align::Min);
                assert_eq!(b.center().y < c.center().y, corner.y() == Align::Min);
                assert_eq!(notices.active[1].visible_until.get(), Some(larger + TOAST_DURATION));

                let expiry = at + TOAST_DURATION;
                notices.advance_with_boot_at(expiry, true, boot_at(expiry));
                let next_signature = notices.visible_signature_with_boot_at(expiry, boot_at(expiry));
                assert_ne!(first_signature, next_signature);
                assert_eq!(notices.active.len(), 3);
                assert_eq!(notices.waiting.len(), 1);
                assert_eq!(notices.active.iter().map(|toast| toast.slot).collect::<Vec<_>>(), [1, 2, 0]);
                assert_eq!(notices.active[0].visible_until.get(), Some(larger + TOAST_DURATION));
                assert!(notices.active[2].visible_until.get().is_none());
                let _ = paint_motion(&notices, at + TOAST_DURATION, 600.0, true);
                notices.set_private(true);
                notices.set_private(false);
                let (_, inks, _) = paint_motion(&notices, at + TOAST_DURATION, 600.0, true);
                assert!(inks.iter().all(Option::is_none), "no redacted preview returns");
                notices.set_quiet(true);
                assert!(notices.active.is_empty() && notices.queue.is_empty() && notices.waiting.is_empty());
                notices.set_quiet(false);
                notices.start_at(8, 110);
                let (_, epoch) = notices.session.unwrap();
                notices.enqueue_at(8, epoch, &[(1, Achievement { name:"Synthetic award 1".into(),
                    unlocked:true, ..Default::default() })], larger, epoch);
                assert_eq!(notices.ready_len(), 1, "equal numeric ID in next game is independent");
            }
        }
    }

    #[test]
    fn w53_native_achievement_burst_fades_then_promotes_fifo_without_replay() {
        use super::super::{
            screenshot_receipts::ReceiptLog,
            session_isolation::{PresentationBoundary, retire_presentation},
            sync_overlay_active_skin_ctx,
        };
        use egui::{FontDefinitions, FontFamily, Shape};

        const A: AppId = 440;
        const B: AppId = 730;
        const TITLES: [&str; 5] = ["Shared award", "Second award", "Third award", "Fourth award", "Fifth award"];
        let at = Instant::now();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        for family in ["semibold", "bold"] {
            fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
        }
        ctx.set_fonts(fonts);
        sync_overlay_active_skin_ctx(&ctx, true);
        let theme = Theme::aurora();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 720.0));
        let output = HookAchievementOutput { connection: 1, output: 2, resource: 3, peer: 4, birth: 5 };
        let observation = |app, owner, login, launch| NativeHookAchievements {
            scope: Some(HookAchievementScope { app, owner, login, launch }),
            output: Some(output),
        };
        let old = observation(A, 11, 21, 31);
        let next = observation(B, 12, 22, 32);
        // Sample real title meshes and their live atlas, not the expected alpha
        // curve in isolation. A duplicate shape cannot pass as one card.
        let mut draw = |n: &mut Notifications, time, grant, observed| {
            n.sync_native_hook(grant, &ctx, time);
            let mut footprint = StackFootprint::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let placement = ToastPlacement::new(ui.ctx().content_rect(), Align2::RIGHT_TOP, false);
                footprint = n.show_native_hook_stack(ui.ctx(), &theme, placement, false, observed, time);
            });
            let alpha = textures.with_frame(&mut out, |frame, out| {
                TITLES.map(|title| {
                    let shapes: Vec<_> = out.shapes.iter().filter(|shape|
                        matches!(&shape.shape, Shape::Text(text) if text.galley.job.text == title)
                    ).cloned().collect();
                    assert!(shapes.len() <= 1, "duplicate visible title: {title}");
                    let mut alpha = 0;
                    for part in ctx.tessellate(shapes, out.pixels_per_point) {
                        if let egui::epaint::Primitive::Mesh(mesh) = part.primitive {
                            assert!(frame.image(mesh.texture_id).is_some(), "title atlas must be resident");
                            for vertex in mesh.vertices {
                                alpha = alpha.max(vertex.color.a());
                            }
                        }
                    }
                    alpha
                })
            });
            (footprint.count, alpha)
        };
        let stored: Vec<_> = TITLES.iter().map(|&title| Achievement {
            name: title.into(), unlocked: true, ..Default::default()
        }).collect();
        let polled: Vec<_> = stored.iter().enumerate().map(|(i, a)| (i as u32 + 1, a.clone())).collect();
        let mut n = Notifications::default();
        n.start_at(A, 100);
        n.enqueue_stored_at(A, &stored, at, 100);
        n.enqueue_stored_at(A, &stored, at, 100);
        n.enqueue_at(A, 100, &polled, at, 100);
        assert_eq!(n.waiting.iter().map(|item| item.achievement.name.as_str()).collect::<Vec<_>>(), &TITLES[3..]);
        let _ = draw(&mut n, at, old, old);
        let (count, hold) = draw(&mut n, at + Duration::from_secs(1), old, old);
        assert_eq!(count, 3);
        assert!(hold[..3].iter().all(|&alpha| alpha > 0));
        assert_eq!(hold[3..], [0, 0]);
        let first = n.active.iter().map(|item| item.id).collect::<Vec<_>>();
        let expiry = at + TOAST_DURATION;
        let fade_at = expiry - Duration::from_millis(110);
        // A double-forward during the exit animation must not reset its clock,
        // evict the older waiting awards, or paint a second copy.
        n.enqueue_at(A, 100, &polled, fade_at, 104);
        n.enqueue_stored_at(A, &stored, fade_at, 104);
        let (count, fade) = draw(&mut n, fade_at, old, old);
        assert_eq!(count, 3);
        for i in 0..3 {
            assert!(0 < fade[i] && fade[i] < hold[i], "award {i} must be fading out");
            assert_eq!(n.active[i].id, first[i]);
            assert_eq!(n.active[i].visible_until.get(), Some(expiry));
        }
        assert_eq!(fade[3..], [0, 0]);

        let (count, at_expiry) = draw(&mut n, expiry, old, old);
        assert_eq!(count, 2, "exact expiry frees the slots for the original FIFO backlog");
        assert_eq!(at_expiry[..3], [0, 0, 0]);
        assert_eq!(n.active.iter().map(|item| item.achievement.name.as_str()).collect::<Vec<_>>(), &TITLES[3..]);
        assert!(n.active.iter().all(|item| item.admitted == at
            && item.visible_until.get() == Some(expiry + TOAST_DURATION)));
        let (count, promoted) = draw(&mut n, expiry + Duration::from_secs(1), old, old);
        assert_eq!(count, 2);
        assert_eq!(promoted[..3], [0, 0, 0]);
        assert!(promoted[3..].iter().all(|&alpha| alpha > 0));

        // The real exit/account boundary must retire both promoted awards and
        // future events belonging to the old app; the exact same title and ID
        // can be awarded independently to the other AppId under a new owner.
        let cut = expiry + Duration::from_secs(2);
        let mut receipts = ReceiptLog::default();
        let (mut focused, mut had_focus, mut window) = (true, true, 1);
        retire_presentation(0, PresentationBoundary::LaunchOrAccount, &mut n, &mut receipts,
            (&mut focused, &mut had_focus, &mut window));
        n.enqueue_stored_at(A, &stored, cut, 107);
        assert_eq!(draw(&mut n, cut, NativeHookAchievements::default(), old), (0, [0; 5]));
        n.start_at(B, 108);
        n.enqueue_at(A, 100, &polled, cut, 108);
        n.enqueue_stored_at(A, &stored, cut, 108);
        assert_eq!(draw(&mut n, cut, next, next), (0, [0; 5]));
        let generation = n.session.unwrap().1;
        n.enqueue_at(B, generation, &polled[..1], cut, 108);
        n.enqueue_stored_at(B, &stored[..1], cut, 108);
        let _ = draw(&mut n, cut, next, next);
        let (count, independent) = draw(&mut n, cut + Duration::from_secs(1), next, next);
        assert_eq!(count, 1);
        assert!(independent[0] > 0);
        assert_eq!(independent[1..], [0, 0, 0, 0]);
    }

    #[test]
    fn w52_unpainted_offer_keeps_its_fifo_age_and_never_crosses_game_switch() {
        let admitted = Instant::now();
        let ttl = admitted + PENDING_TOAST_TTL;
        let mut n = Notifications::default();
        // Drive the real stored-completion admission path. Default
        // Achievement is a locked progress row, not an unlock.
        n.start_at(7, 100);
        let a = |name: &str| Achievement { name: name.into(), unlocked: true, ..Achievement::default() };
        n.enqueue_stored_at(7, &[a("First game card"), a("Second game card")], admitted, 100);
        assert_eq!(n.queue.len(), 2);
        assert_eq!(n.advance(admitted, true), Some(ttl));
        assert_eq!(n.advance(admitted + Duration::from_secs(9), false), None);
        assert_eq!(n.queue.front().unwrap().admitted, admitted);
        assert_eq!(n.queue.front().unwrap().achievement.name, "First game card");
        let before_expiry = ttl - Duration::from_millis(1);
        assert_eq!(n.advance(before_expiry, true), Some(ttl));
        let active = n.active.front().unwrap();
        assert_eq!(active.begin_paint_at(ttl), None, "exact waiting expiry cannot start a card");
        assert!(active.visible_until.get().is_none());
        assert_eq!(n.advance(ttl, true), None);
        assert!(n.queue.is_empty());

        n.enqueue_stored_at(7, &[a("Unpainted old game")], ttl, 120);
        assert!(n.advance(ttl, true).is_some());
        n.start_at(8, 120);
        assert_eq!(n.session, Some((8, 120)));
        assert!(n.active.is_empty() && n.queue.is_empty() && n.waiting.is_empty());
        n.enqueue_stored_at(7, &[a("Late old game")], ttl, 120);
        assert_eq!(n.advance(ttl, true), None);
        // A locked same-key notification must not consume the actual fresh
        // completion. A known prelaunch timestamp also remains ineligible.
        let current = a("Current game");
        n.enqueue_stored_at(8, &[Achievement { unlocked: false, ..current.clone() },
            Achievement { unlock_time: 119, ..current.clone() }], ttl, 120);
        assert!(n.seen_keys.is_empty() && n.queue.is_empty());
        assert_eq!(n.advance(ttl, true), None);
        n.enqueue_stored_at(8, &[current], ttl, 120);
        assert_eq!(n.advance(ttl, true), Some(ttl + PENDING_TOAST_TTL));
        let shown = n.active.front().unwrap();
        assert_eq!(shown.achievement.name, "Current game");
        assert_eq!(shown.begin_paint_at(ttl), Some(TOAST_DURATION));
        assert_eq!(shown.begin_paint_at(ttl + Duration::from_secs(4)), Some(Duration::from_secs(1)));
        assert_eq!(shown.begin_paint_at(ttl + TOAST_DURATION), None, "exact display expiry cannot restart");
    }

    #[test]
    fn w52_reduced_motion_privacy_and_card_handoff_wake_the_game_painter() {
        use egui::{FontDefinitions, FontFamily, Shape};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

        let game_ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        for family in ["semibold", "bold"] {
            fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
        }
        game_ctx.set_fonts(fonts);
        super::super::sync_overlay_active_skin_ctx(&game_ctx, true);
        let wakes = Arc::new(AtomicUsize::new(0));
        let callback_wakes = Arc::clone(&wakes);
        game_ctx.set_request_repaint_callback(move |info| {
            if info.viewport_id == egui::ViewportId::ROOT && info.delay.is_zero() {
                callback_wakes.fetch_add(1, Ordering::Relaxed);
            }
        });

        let name = "Synthetic visible unlock";
        let mut n = Notifications::default();
        n.start(7);
        n.enqueue_stored(7, &[
            Achievement { name: name.into(), global_percent: 2.0, unlocked: true, ..Default::default() },
            Achievement { name: "Synthetic next unlock".into(), unlocked: true, ..Default::default() },
        ]);
        let now = Instant::now();
        let first_pending = n.queue.front().unwrap().admitted + PENDING_TOAST_TTL;
        assert_eq!(n.advance(now, true), Some(first_pending));
        // This fixture exercises two real visible cards below the 76pt open strip.
        let screen = Rect::from_min_size(egui::pos2(23.0, 31.0), vec2(500.0, 340.0));
        let placement = ToastPlacement::new(screen, Align2::LEFT_TOP, true);
        let theme = Theme::aurora();
        let mut draws_name = |n: &Notifications, at: Instant| {
            let mut out = game_ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert!(n.show_at_time(ui.ctx(), &theme, placement, true, at).is_some());
            });
            textures.finish(&mut out);
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                Shape::Text(t) if t.galley.job.text == "Synthetic successor")),
                "a privately admitted successor cannot expose its title");
            out.shapes.iter().any(|shape| matches!(&shape.shape,
                Shape::Text(t) if t.galley.job.text == name))
        };
        // Drain the initial forced egui passes; a stable reduced-motion card
        // schedules only its later expiry in this separate painter context.
        for _ in 0..4 {
            assert!(draws_name(&n, now));
        }
        wakes.store(0, Ordering::Relaxed);
        assert_eq!(n.active.len(), 2);
        assert!(n.active.iter().all(|toast| toast.visible_until.get().is_some()));
        n.set_private(true);
        assert!(n.visible(), "redaction does not remove the generic cards");
        let privacy_wakes = wakes.load(Ordering::Relaxed);
        assert!(privacy_wakes >= 1);
        assert!(n.active.iter().all(|toast| toast.achievement.name.is_empty()
            && toast.achievement.global_percent.is_nan()));
        n.set_private(true);
        assert_eq!(wakes.load(Ordering::Relaxed), privacy_wakes, "no recurring wake at the same policy");
        // Admit through the stored-unlock route in this same private interval,
        // before draining its repaint. A pending immediate request coalesces
        // subsequent callbacks and cannot measure whether handoff wakes a sleeping painter.
        let admitted = now;
        n.enqueue_stored_at(7, &[Achievement {
            name: "Synthetic successor".into(), unlocked: true, ..Default::default()
        }], admitted, unix_seconds());
        assert_eq!(n.queue.len(), 1);
        n.set_private(false);
        for _ in 0..4 {
            assert!(!draws_name(&n, now), "the retired previews may not return");
        }

        let handoff = n.active.front().unwrap().deadline();
        wakes.store(0, Ordering::Relaxed);
        assert_eq!(n.advance(handoff, true), Some(admitted + PENDING_TOAST_TTL));
        assert!(wakes.load(Ordering::Relaxed) >= 1, "stack replaced without an empty visibility edge");
        assert_eq!(n.active.len(), 1);
        assert!(n.active.front().unwrap().paint_target.borrow().is_none());
        assert!(n.active.front().unwrap().achievement.global_percent.is_nan());
        for _ in 0..4 {
            assert!(!draws_name(&n, handoff));
        }
        assert_eq!(n.active.front().unwrap().deadline(), handoff + TOAST_DURATION);
        wakes.store(0, Ordering::Relaxed);
        n.start(8);
        assert!(n.active.is_empty() && n.queue.is_empty() && n.waiting.is_empty());
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "retire the old game's painted card");
    }

    #[test]
    fn quiet_discards_current_pending_and_late_unlocks() {
        let mut n = Notifications::default();
        n.start(7);
        n.session = Some((7, 1));
        n.enqueue(7, 1, &[(1, Achievement { unlocked: true, ..Achievement::default() })]);
        n.enqueue_stored(7, &[Achievement { unlocked: true, ..Achievement::default() }]);
        let _ = n.advance(Instant::now(), true);
        assert!(n.visible() && n.ready_len() == 2);
        n.set_quiet(true);
        n.enqueue(7, 1, &[(2, Achievement { unlocked: true, ..Achievement::default() })]);
        n.enqueue_stored(7, &[Achievement { unlocked: true, ..Achievement::default() }]);
        assert!(n.queue.is_empty() && !n.visible() && n.active.is_empty());
        n.set_quiet(false);
        let (_, since) = n.session.unwrap();
        assert!(since > 1);
        n.enqueue(7, 1, &[(2, Achievement { unlocked: true, ..Achievement::default() })]);
        assert!(n.queue.is_empty());
        n.enqueue(7, since, &[(3, Achievement { unlocked: true, ..Achievement::default() })]);
        assert_eq!(n.queue.len(), 1);
        n.set_quiet(true);
        n.start(8);
        n.enqueue_stored(8, &[Achievement { unlocked: true, ..Achievement::default() }]);
        assert!(n.queue.is_empty());
    }

    #[test]
    fn dated_stored_unlock_is_scoped_to_game_and_current_launch_before_dedup() {
        let mut notices = Notifications::default();
        notices.start(440);
        notices.stored_since = 20;
        let row = |at| Achievement { name: "Unlocked".into(), unlock_time: at, unlocked: true, ..Achievement::default() };
        let now = Instant::now();
        notices.enqueue_stored_at(440, &[row(19)], now, 20);
        notices.enqueue_stored_at(730, &[row(20)], now, 20);
        assert!(notices.queue.is_empty());
        notices.enqueue_stored_at(440, &[row(20)], now, 20);
        assert_eq!(notices.queue.len(), 1);
        notices.start(0);
        notices.enqueue_stored_at(440, &[row(21)], now, 21);
        assert!(notices.queue.is_empty());
    }

    #[test]
    fn only_queues_each_unlock_once_for_the_current_session() {
        let mut notices = Notifications::default();
        notices.start(440);
        let (_, since) = notices.session.unwrap();
        let unlock = [(42, Achievement { unlocked: true, ..Achievement::default() })];
        notices.enqueue(730, since, &unlock);
        notices.enqueue(440, since - 1, &unlock);
        assert!(notices.queue.is_empty());
        notices.enqueue(440, since, &unlock);
        notices.enqueue(440, since, &unlock);
        assert_eq!(notices.queue.len(), 1);
        assert!(!notices.visible());
        let ctx = egui::Context::default();
        notices.update(true, &ctx);
        assert!(notices.visible());
        notices.active.front().unwrap().visible_until.set(Some(Instant::now()));
        notices.update(true, &ctx);
        assert!(!notices.visible());
    }

    #[test]
    fn w53_hook_achievement_starts_clock_only_when_visible() {
        use egui::{FontDefinitions, FontFamily, Shape, ViewportId};

        let t0 = Instant::now();
        let t6 = t0 + Duration::from_secs(6);
        let t7 = t0 + Duration::from_secs(7);
        let t8 = t0 + Duration::from_secs(8);
        let t9 = t0 + Duration::from_secs(9);
        let t21 = t0 + Duration::from_secs(21);
        let scope = HookAchievementScope { owner: 10, login: 20, app: 440, launch: 30 };
        let output = HookAchievementOutput { connection: 40, output: 50, resource: 60, peer: 70, birth: 80 };
        let foreground = NativeHookAchievements { scope: Some(scope), output: Some(output) };
        let hidden = NativeHookAchievements { output: None, ..foreground };
        let returned = NativeHookAchievements {
            output: Some(HookAchievementOutput { connection: 41, ..output }), ..foreground
        };
        let other_game = NativeHookAchievements {
            scope: Some(HookAchievementScope { app: 441, launch: 31, ..scope }),
            output: Some(HookAchievementOutput { connection: 42, ..output }),
        };
        let other_owner = NativeHookAchievements {
            scope: Some(HookAchievementScope { owner: 11, login: 21, ..scope }),
            output: Some(HookAchievementOutput { connection: 43, ..output }),
        };

        for (scale, title, next) in [(1.0, "First unlock", "Second unlock"), (1.5, "首次解锁", "再次解锁")] {
            for reduced_motion in [false, true] {
                let root = egui::Context::default();
                let game = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut fonts = FontDefinitions::default();
                let fallback = fonts.families[&FontFamily::Proportional].clone();
                for family in ["semibold", "bold"] {
                    fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
                }
                game.set_fonts(fonts);
                super::super::sync_overlay_active_skin_ctx(&game, true);
                let screen = Rect::from_min_size(egui::pos2(13.0, 17.0), vec2(850.0, 540.0));
                let placement = ToastPlacement::new(screen, Align2::LEFT_TOP, false);
                let theme = Theme::aurora();
                let mut frame = |n: &mut Notifications, observation, now: Instant| {
                    let mut input = egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(now.saturating_duration_since(t0).as_secs_f64()),
                        ..Default::default()
                    };
                    input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                    let mut count = 0;
                    let mut out = game.run_ui(input, |ui| {
                        count = n.show_native_hook_stack(
                            ui.ctx(), &theme, placement, reduced_motion, observation, now,
                        ).count;
                    });
                    textures.finish(&mut out);
                    let labels: Vec<_> = out.shapes.iter().filter_map(|clip| match &clip.shape {
                        Shape::Text(shape) => Some(shape.galley.job.text.clone()),
                        _ => None,
                    }).collect();
                    (count, labels)
                };
                let unlock = |name: &str| Achievement {
                    name: name.into(), unlocked: true, ..Default::default()
                };
                let mut n = Notifications::default();
                n.start_at(scope.app, 100);
                n.enqueue_stored_at(scope.app, &[unlock(title)], t0, 100);
                n.sync_native_hook(hidden, &root, t0);
                assert_eq!(frame(&mut n, hidden, t0).0, 0);
                assert_eq!(n.queue.front().unwrap().admitted, t0);
                // A hook render without a current ROOT admission is not a grant.
                assert_eq!(frame(&mut n, foreground, t6).0, 0);
                n.sync_native_hook(foreground, &root, t6);
                assert_eq!(n.active.front().unwrap().visible_until.get(), None);
                assert_eq!(frame(&mut n, foreground, t6).0, 1);
                assert_eq!(n.active.front().unwrap().visible_until.get(), Some(t6 + TOAST_DURATION));
                let settled = frame(&mut n, foreground, t6 + Duration::from_millis(400));
                assert!(settled.1.iter().any(|label| label.contains(title)));
                assert_eq!(n.active.front().unwrap().visible_until.get(), Some(t6 + TOAST_DURATION));

                // Actual paint can detect loss before the next ROOT tick.
                n.enqueue_stored_at(scope.app, &[unlock(next)], t7, 107);
                assert_eq!(frame(&mut n, hidden, t7).0, 0);
                assert!(n.active.is_empty());
                assert_eq!(n.queue.len(), 1);
                n.sync_native_hook(returned, &root, t8);
                assert_eq!(frame(&mut n, foreground, t8).0, 0, "stale same-launch output");
                assert_eq!(n.queue.front().unwrap().admitted, t7);
                n.sync_native_hook(returned, &root, t8);
                let resumed = frame(&mut n, returned, t8 + Duration::from_millis(400));
                assert!(resumed.1.iter().all(|label| !label.contains(title)));
                assert_eq!(resumed.0, 1);
                assert_eq!(frame(&mut n, other_game, t9).0, 0, "another app cannot borrow A's frame");
                assert!(n.active.is_empty());
                n.sync_native_hook(returned, &root, t9);
                assert_eq!(frame(&mut n, returned, t9).0, 0, "A cannot replay on return");

                n.enqueue_stored_at(scope.app, &[unlock("Owner-bound pending award")], t9, 109);
                n.sync_native_hook(returned, &root, t9);
                assert_eq!(frame(&mut n, other_owner, t9).0, 0, "old owner's pending card is retired");
                assert!(n.active.is_empty() && n.queue.is_empty());
                n.sync_native_hook(returned, &root, t9);
                assert_eq!(frame(&mut n, returned, t9).0, 0);

                let mut expired = Notifications::default();
                expired.start_at(scope.app, 100);
                expired.enqueue_stored_at(scope.app, &[unlock(title)], t0, 100);
                expired.sync_native_hook(hidden, &root, t0);
                expired.sync_native_hook(returned, &root, t21);
                assert_eq!(frame(&mut expired, returned, t21).0, 0, "admission expiry does not reset");
                assert!(expired.queue.is_empty());
            }
        }
    }

    #[test]
    fn m45x_covered_fifo_and_painted_card_expire_across_boot_clock_jump() {
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(50);
        let boot = |seconds| Some(Duration::from_secs(seconds));
        let award = |name: &str| Achievement { name: name.into(), unlocked: true, ..Default::default() };
        n.queue_completion_at(&award("painted"), t0, Duration::ZERO, boot(100));
        n.queue_completion_at(&award("covered"), t0, Duration::ZERO, boot(100));
        n.advance_with_boot_at(t0, false, boot(100));
        assert_eq!(n.queue.len(), 2);
        n.advance_with_boot_at(t0, true, boot(100));
        assert_eq!(n.active[0].begin_paint_with_boot_at(t0, boot(100)), Some(TOAST_DURATION));

        // Only 50 ms of CLOCK_MONOTONIC elapsed; six seconds passed on
        // CLOCK_BOOTTIME. Rendering may run before ROOT finishes its pass.
        assert_eq!(n.active[0].begin_paint_with_boot_at(t1, boot(106)), None, "the stale painted card must not replay on wake");
        n.advance_with_boot_at(t1, false, boot(106));
        assert_eq!(n.queue.len(), 1);
        assert_eq!(n.queue[0].achievement.name, "covered");

        // The still-valid covered card was not thrown away on the shorter
        // suspend, but a later wake discards it before admitting a new offer.
        n.queue_completion_at(&award("fresh"), t1, Duration::ZERO, boot(121));
        n.advance_with_boot_at(t1, true, boot(121));
        assert_eq!(n.active.len(), 1);
        assert_eq!(n.active[0].achievement.name, "fresh");
        assert_eq!(n.active[0].begin_paint_with_boot_at(t1, boot(121)), Some(TOAST_DURATION));
    }

    #[test]
    fn w41_focus_loss_retires_only_the_card_that_started_displaying() {
        let mut n = Notifications::default();
        n.start(440);
        let admitted = Instant::now();
        for (name, icon) in [("First unlock", "first.png"), ("Next unlock", "next.png")] {
            n.queue_completion(&Achievement {
                name: name.into(), icon: icon.into(), ..Achievement::default()
            }, admitted, Duration::ZERO);
        }
        assert_eq!(n.advance(admitted, true), Some(admitted + PENDING_TOAST_TTL));
        let first = n.active.front().unwrap();
        assert_eq!(first.achievement.name, "First unlock");
        assert_eq!(first.begin_paint_at(admitted), Some(TOAST_DURATION));
        assert_eq!(n.ready_len(), 2);

        assert_eq!(n.advance(admitted + Duration::from_secs(1), false), None);
        assert!(n.active.is_empty());
        assert_eq!(n.queue.len(), 1);

        let reentered = admitted + TOAST_DURATION + Duration::from_secs(1);
        assert_eq!(n.advance(reentered, true), Some(admitted + PENDING_TOAST_TTL));
        let active = n.active.front().unwrap();
        assert_eq!(active.achievement.name, "Next unlock");
        assert_eq!(active.begin_paint_at(reentered), Some(TOAST_DURATION));
        assert_eq!(active.achievement.icon, "next.png");
        assert_eq!(n.advance(reentered + TOAST_DURATION, true), None);
        assert!(n.queue.is_empty());
    }

    #[test]
    fn w41_hidden_backlog_expires_at_admission_even_after_promotion() {
        let mut n = Notifications::default();
        n.start(440);
        let admitted = Instant::now();
        for i in 0..=MAX_QUEUED_TOASTS {
            n.queue_completion(&Achievement {
                name: format!("Old {i}"), icon: format!("old-{i}.png"), ..Achievement::default()
            }, admitted, Duration::ZERO);
        }
        assert_eq!(n.waiting.len(), 1);
        let _ = n.advance(admitted, true);
        assert_eq!(n.active.front().unwrap().begin_paint_at(admitted), Some(TOAST_DURATION));
        let _ = n.advance(admitted + Duration::from_secs(1), false);
        assert!(n.waiting.is_empty());
        assert_eq!(n.queue.back().unwrap().admitted, admitted);
        assert_eq!(n.queue.back().unwrap().achievement.name, "Old 3");

        let reentered = admitted + PENDING_TOAST_TTL;
        n.queue_completion(&Achievement {
            name: "Fresh unlock".into(), icon: "fresh.png".into(), ..Achievement::default()
        }, reentered - Duration::from_secs(1), Duration::ZERO);
        assert_eq!(n.waiting.len(), 1);
        assert_eq!(n.advance(reentered, true), Some(reentered - Duration::from_secs(1) + PENDING_TOAST_TTL));
        let active = n.active.front().unwrap();
        assert_eq!(active.achievement.name, "Fresh unlock");
        assert_eq!(active.achievement.icon, "fresh.png");
        assert!(n.queue.is_empty() && n.waiting.is_empty());
    }

    #[test]
    fn a_zero_app_clears_the_overlay_without_a_polling_session() {
        let mut notices = Notifications::default();
        notices.start(12);
        notices.enqueue_stored(12, &[Achievement { unlocked: true, ..Achievement::default() }]);
        assert_eq!(notices.queue.len(), 1);
        notices.start(0);
        notices.enqueue_stored(12, &[Achievement { unlocked: true, ..Achievement::default() }]);
        assert!(notices.session.is_none() && notices.next_poll.is_none() && notices.queue.is_empty());
    }

    #[test]
    fn toast_width_and_title_stay_bounded_for_small_screens_and_long_labels() {
        assert_eq!(toast_max_width(240.0), 200.0);
        assert_eq!(toast_max_width(180.0), 144.0);
        assert_eq!(toast_max_width(1280.0), 310.0);
        assert_eq!(toast_max_width(0.0), 310.0);
        assert_eq!(toast_max_width(f32::NAN), 310.0);
        assert_eq!(toast_max_height(720.0), 88.0);
        assert_eq!(toast_max_height(100.0), 56.0);
        assert_eq!(toast_max_height(0.0), 88.0);
        assert_eq!(toast_max_height(f32::NAN), 88.0);
        assert_eq!(clean_toast_title("  Very\n\tLong  Title "), "Very Long Title");
        assert!(clean_toast_title(" \n\t ").is_empty());
        let huge = clean_toast_title(&"A".repeat(400));
        assert_eq!(huge.chars().count(), MAX_TOAST_TITLE_CHARS);
        assert!(huge.ends_with('…'));
    }

    #[test]
    fn w52_achievement_queue_locked_rows_never_consume_true_completion() {
        let now = Instant::now();
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let (_, epoch) = n.session.unwrap();
        let progress = Achievement {
            name: "Synthetic progress".into(), icon: "current".into(),
            ..Default::default()
        };
        // Repeated progress/locked snapshots have neither a toast nor a
        // consumed internal key, no matter which completion-shaped input
        // they accidentally reached. A dated pre-generation receipt is
        // rejected before consuming the exact same ID as well.
        n.enqueue_at(7, epoch, &[(17, progress.clone()), (17, progress.clone())], now, 100);
        n.enqueue_stored_at(7, &[progress.clone(), progress.clone()], now, 100);
        let stale = Achievement { unlocked: true, unlock_time: 99, ..progress.clone() };
        n.enqueue_at(7, epoch, &[(17, stale.clone())], now, 100);
        n.enqueue_stored_at(7, &[stale], now, 100);
        assert!(n.seen.is_empty() && n.seen_keys.is_empty());
        assert!(n.queue.is_empty() && n.waiting.is_empty() && n.active.is_empty());
        let completed = Achievement { unlocked: true, unlock_time: 100, ..progress.clone() };
        n.enqueue_stored_at(7, &[completed.clone()], now, 100);
        n.enqueue_at(7, epoch, &[(17, completed.clone()), (17, completed.clone())], now, 100);
        n.enqueue_stored_at(7, &[progress, completed], now, 100);
        assert_eq!(n.ready_len(), 1);
        assert_eq!(n.seen.len(), 1);
        assert_eq!(n.advance(now, true), Some(now + PENDING_TOAST_TTL));
        let visible = n.active.front().unwrap();
        assert!(visible.achievement.unlocked);
        assert_eq!(visible.achievement.icon, "current");
        assert_eq!(visible.begin_paint_at(now), Some(TOAST_DURATION));
        assert_eq!(n.advance(now + TOAST_DURATION, true), None);
    }

    #[test]
    fn w52_achievement_queue_renderer_restart_retires_cards_but_not_consumed_ids() {
        let now = Instant::now();
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let (_, epoch) = n.session.unwrap();
        let first = Achievement { name: "Game A".into(), icon: "A-art".into(),
            unlocked: true, unlock_time: 100, ..Default::default() };
        let next = Achievement { name: "Queued A".into(), icon: "A-queued".into(),
            ..first.clone() };
        n.enqueue_at(7, epoch, &[(1, first.clone()), (2, next.clone())], now, 100);
        assert_eq!(n.advance(now, true), Some(now + PENDING_TOAST_TTL));
        assert_eq!(n.active.front().unwrap().begin_paint_at(now), Some(TOAST_DURATION));
        n.next_poll = Some(now + POLL_INTERVAL);
        // Same-second renderer connection loss/replacement, not GameStarted.
        n.restart_renderer_at(7, 100);
        let (_, retry) = n.session.unwrap();
        assert!(retry > epoch);
        assert!(n.active.is_empty() && n.queue.is_empty() && n.waiting.is_empty());
        assert!(n.next_poll.is_none());
        assert_eq!(n.seen.len(), 2);
        // A late reply of the retired poll, then an undated stored duplicate
        // and a new-poll duplicate of the first receipt cannot revive art.
        n.enqueue_at(7, epoch, &[(3, next.clone())], now, 101);
        n.enqueue_stored_at(7, &[Achievement { unlock_time: 0, ..first.clone() }], now, 101);
        n.enqueue_at(7, retry, &[(1, Achievement { unlock_time: retry, ..first.clone() })], now, retry);
        assert!(n.queue.is_empty());
        let independent = Achievement { name: "Fresh A".into(), icon: "A-fresh".into(),
            unlock_time: retry, ..first.clone() };
        n.enqueue_at(7, retry, &[(3, independent)], now, retry);
        assert_eq!(n.queue.len(), 1);
        assert_eq!(n.queue[0].achievement.icon, "A-fresh");

        // A new AppId (or same-App relaunch through start) truly resets
        // identity. Reused numeric key belongs only to the new game.
        n.start_at(8, 102);
        let (_, current) = n.session.unwrap();
        n.enqueue_at(7, retry, &[(8, next)], now, current);
        n.enqueue_stored_at(7, &[first.clone()], now, current);
        assert!(n.queue.is_empty());
        let b = Achievement { name: "Game B".into(), icon: "B-art".into(),
            unlock_time: current, ..first };
        n.enqueue_at(8, current, &[(1, b)], now, current);
        assert_eq!(n.advance(now, true), Some(now + PENDING_TOAST_TTL));
        assert_eq!(n.active.front().unwrap().achievement.icon, "B-art");
        n.start_at(0, 103);
        n.restart_renderer_at(8, 103);
        assert!(n.session.is_none() && n.queue.is_empty() && n.active.is_empty());
    }

    #[test]
    fn w52_achievement_queue_renderer_reconnect_preserves_private_quiet_and_relaunch() {
        let now = Instant::now();
        let mut n = Notifications::default();
        n.set_private(true);
        n.start_at(7, 100);
        let (_, epoch) = n.session.unwrap();
        let row = Achievement { name: "Private A".into(), icon: "private-A".into(),
            description: "private caption".into(), unlocked: true, ..Default::default() };
        n.enqueue_stored_at(7, &[row.clone()], now, 100);
        assert!(n.queue[0].achievement.icon.is_empty());
        n.restart_renderer_at(7, 100);
        n.set_private(false);
        n.enqueue_stored_at(7, &[row.clone()], now, 101);
        assert!(n.queue.is_empty(), "retired redacted receipt cannot restore its preview");
        n.set_quiet(true);
        n.restart_renderer_at(7, 102);
        assert!(n.quiet);
        n.enqueue_stored_at(7, &[Achievement { name: "Quiet".into(), ..row.clone() }], now, 102);
        assert!(n.queue.is_empty());
        n.set_quiet(false);
        n.start_at(7, n.last_since.saturating_add(1));
        let (_, fresh) = n.session.unwrap();
        assert!(fresh > epoch);
        let row = Achievement { unlock_time: fresh, ..row };
        n.enqueue_at(7, epoch, &[(1, row.clone())], now, fresh);
        assert!(n.queue.is_empty());
        n.enqueue_at(7, fresh, &[(1, row)], now, fresh);
        assert_eq!(n.queue.len(), 1);
        assert_eq!(n.queue[0].achievement.icon, "private-A");
    }

    #[test]
    fn stored_and_polled_unlocks_deduplicate_across_the_session() {
        let mut n = Notifications::default();
        n.start(440);
        let (_, since) = n.session.unwrap();

        let first = Achievement { name: "First Blood".into(), unlocked: true, ..Achievement::default() };
        let first_dirty = Achievement { name: "  first\nblood  ".into(), unlocked: true, ..Achievement::default() };
        let second = Achievement { name: "Legend".into(), unlocked: true, ..Achievement::default() };

        // Stored unlock followed by duplicate stored and polled unlock queues once.
        n.enqueue_stored(440, &[first.clone(), first_dirty.clone()]);
        n.enqueue(440, since, &[(10, first_dirty)]);
        assert_eq!(n.queue.len(), 1);

        // Polled unlock followed by stored unlock for the same achievement queues once.
        n.enqueue(440, since, &[(11, second.clone())]);
        n.enqueue_stored(440, &[second]);
        assert_eq!(n.queue.len(), 2);

        // New game session resets seen tracking.
        n.start(730);
        n.enqueue_stored(730, &[first]);
        assert_eq!(n.queue.len(), 1);
    }

    #[test]
    fn w37_distinct_poll_ids_and_full_stored_identity_rotate_same_second() {
        let mut n=Notifications::default();
        n.start(7);
        let (_,since)=n.session.unwrap();
        let first=Achievement{name:"Shared title".into(),icon:"same.png".into(),unlocked:true,..Default::default()};
        n.enqueue_stored(7,&[first.clone()]);
        n.enqueue(7,since,&[(11,first.clone()),(12,first.clone()),(12,first.clone()),(13,first.clone())]);
        assert_eq!(n.queue.len(),3,"one stored/polled reconciliation; distinct IDs remain distinct");
        let fourth=Achievement{icon:"different.png".into(),..first.clone()};
        n.enqueue_stored(7,&[fourth.clone(),fourth]);
        assert_eq!(n.waiting.len(),1);
        let a=Achievement{name:format!("{} A","x".repeat(MAX_TOAST_TITLE_CHARS+20)),..first.clone()};
        let b=Achievement{name:format!("{} B","x".repeat(MAX_TOAST_TITLE_CHARS+20)),..first};
        assert_eq!(clean_toast_title(&a.name),clean_toast_title(&b.name));
        n.enqueue_stored(7,&[a,b]);
        assert_eq!(n.waiting.len(),3,"elided display titles are not dedupe keys");
        let _ = n.advance(Instant::now(), true);
        n.active.front().unwrap().visible_until.set(Some(Instant::now()));
        n.update(true,&egui::Context::default());
        assert_eq!(n.active.back().unwrap().achievement.icon,"different.png");
        assert_eq!(n.active.len(), MAX_VISIBLE_TOASTS);
        assert_eq!(n.waiting.len(),2);
        n.start(8);
        assert!(n.waiting.is_empty()&&n.queue.is_empty());
        n.enqueue(7,since,&[(11,Achievement { unlocked: true, ..Achievement::default() })]);
        assert!(n.queue.is_empty());
    }

    #[test]
    fn m43j_same_frame_awards_keep_distinct_ids_across_renderer_and_launch_reentry() {
        const APP: AppId = 7;
        let start = 100;
        let now = Instant::now() + Duration::from_secs(1);
        let mut notices = Notifications::default();
        notices.start_at(APP, start);
        let (_, epoch) = notices.session.unwrap();
        let immediate = Achievement {
            name: "Same display title".into(),
            icon: "same.png".into(),
            unlocked: true,
            ..Default::default()
        };
        let award = |body: &str| Achievement {
            description: body.into(),
            unlock_time: start,
            ..immediate.clone()
        };

        // The real IPC lane omits the internal key. It reconciles once with
        // the numeric lane without consuming the other same-name/icon awards.
        notices.enqueue_stored_at(APP, &[immediate.clone(), immediate.clone()], now, start);
        notices.enqueue_at(
            APP,
            epoch,
            &[
                (41, award("First")),
                (42, award("Second")),
                (42, award("Second replay")),
                (43, award("Third")),
            ],
            now,
            start,
        );
        notices.enqueue_stored_at(APP, &[immediate.clone()], now, start);
        let wrong_game = Achievement { name: "Wrong game".into(), ..immediate.clone() };
        notices.enqueue_at(APP + 1, epoch, &[(44, wrong_game.clone())], now, start);
        notices.enqueue_stored_at(APP + 1, &[wrong_game], now, start);
        assert_eq!(notices.advance(now, true), Some(now + PENDING_TOAST_TTL));
        assert_eq!(notices.active.len(), 3);
        assert_eq!(
            notices.active.iter().map(|card| card.achievement.description.as_str()).collect::<Vec<_>>(),
            ["", "Second", "Third"],
            "same-frame awards retain one reconciled immediate card and two numeric siblings",
        );

        let [first, second, third] = notices.visible_signature_at(now);
        assert!(first != 0 && first < second && second < third);
        let paint = now + Duration::from_millis(250);
        assert_eq!(notices.active[0].begin_paint_at(paint), Some(TOAST_DURATION));
        assert_eq!(notices.active[1].visible_until.get(), None);
        assert_eq!(
            notices.advance(paint + Duration::from_secs(1), true),
            Some(paint + TOAST_DURATION),
            "another admission pass may not restart the already-painted card's clock",
        );
        assert_eq!(notices.visible_signature_at(paint), [first, second, third]);

        // Renderer reconnect keeps consumed IDs, but retires both painted
        // and offered cards and invalidates the previous poll generation.
        let reconnect = now + Duration::from_secs(2);
        notices.restart_renderer_at(APP, start + 2);
        assert_eq!(notices.visible_signature_at(reconnect), [0; MAX_VISIBLE_TOASTS]);
        let (_, new_epoch) = notices.session.unwrap();
        assert_ne!(new_epoch, epoch);
        let fresh = |body| Achievement { unlock_time: start + 2, ..award(body) };
        notices.enqueue_at(APP, epoch, &[(44, fresh("Old callback"))], reconnect, start + 2);
        notices.enqueue_stored_at(APP, &[immediate.clone()], reconnect, start + 2);
        notices.enqueue_at(APP, new_epoch, &[(42, fresh("Old unlock"))], reconnect, start + 2);
        assert_eq!(notices.advance(reconnect, true), None);
        notices.enqueue_at(APP, new_epoch, &[(44, fresh("Fresh unlock"))], reconnect, start + 2);
        assert_eq!(notices.advance(reconnect, true), Some(reconnect + PENDING_TOAST_TTL));
        assert!(notices.active[0].id > third);
        assert_eq!(notices.active[0].achievement.description, "Fresh unlock");

        // A genuinely retired launch may reuse an in-app ID. A renderer
        // reconnect alone must not recreate the retired session.
        let next_launch = reconnect + Duration::from_secs(1);
        notices.start_at(0, start + 3);
        notices.restart_renderer_at(APP, start + 3);
        assert!(notices.session.is_none());
        notices.enqueue_at(APP, new_epoch, &[(42, fresh("Late unlock"))], next_launch, start + 3);
        assert_eq!(notices.advance(next_launch, true), None);
        notices.start_at(APP, start + 3);
        let (_, launch_epoch) = notices.session.unwrap();
        assert_ne!(launch_epoch, new_epoch);
        notices.enqueue_at(
            APP,
            launch_epoch,
            &[(42, Achievement { unlock_time: launch_epoch, ..award("New launch") })],
            next_launch,
            launch_epoch,
        );
        assert_eq!(notices.advance(next_launch, true), Some(next_launch + PENDING_TOAST_TTL));
        assert_eq!(notices.active.len(), 1);
        assert_eq!(notices.active[0].achievement.description, "New launch");
    }


    #[test]
    fn w37_same_second_quiet_cycles_revoke_old_poll_and_waiting_burst(){
        let mut n=Notifications::default();
        n.start(7);
        let (_,initial)=n.session.unwrap();
        n.set_quiet(true);n.set_quiet(false);
        let (_,first)=n.session.unwrap();
        n.set_quiet(true);n.set_quiet(false);
        let (_,second)=n.session.unwrap();
        assert!(initial<first&&first<second);
        n.enqueue(7,first,&[(7,Achievement { unlocked: true, ..Achievement::default() })]);
        assert!(n.queue.is_empty());
        for id in 1..=5 { n.enqueue(7,second,&[(id,Achievement { unlocked: true, ..Achievement::default() })]); }
        assert_eq!(n.queue.len(),3);
        assert_eq!(n.waiting.len(),2);
        n.set_quiet(true);
        assert!(n.queue.is_empty()&&n.waiting.is_empty());
    }

    #[test]
    fn privacy_mode_redacts_achievement_and_chat_previews_deterministically() {
        let mut n = Notifications::default();
        n.start(570);
        let secret = Achievement { name: "Secret Boss".into(), icon: "https://example.invalid/boss.png".into(), unlocked: true, ..Achievement::default() };
        n.enqueue_stored(570, &[secret.clone()]);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        n.update(true, &ctx);
        assert_eq!(n.displayed_title(&secret).as_deref(), Some("Secret Boss"));

        n.set_private(true);
        let active = &n.active.front().unwrap().achievement;
        assert!(active.name.is_empty() && active.icon.is_empty());
        assert_eq!(n.displayed_title(&secret), None);

        // Render pass under 1080p @ 150% (1280x720 logical) stays bounded and omits redacted title.
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = n.show(ui.ctx(), &Theme::default(), ToastCorner::BottomRight, false, false);
        });
        textures.finish(&mut out);
        let texts: Vec<&str> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(!texts.iter().any(|txt| txt.contains("Secret Boss")));

        // Privacy setting survives session changes.
        n.start(730);
        assert_eq!(n.displayed_title(&secret), None);

        // HUD toast redaction clears leaked chat preview body while preserving local feedback.
        let (chat_title, chat_body) = format_hud_toast(&i18n::tr_dyn("New chat messages"), "Alice: secret", true);
        assert_eq!(chat_title, i18n::tr_dyn("New chat messages"));
        assert!(chat_body.is_empty());

        let (shot_title, shot_body) = format_hud_toast("Screenshot saved", "  App\n\t570 ", true);
        assert_eq!(shot_title, "Screenshot saved");
        assert_eq!(shot_body, "App 570");
    }

    #[test]
    fn queue_stays_bounded_and_quiet_suppresses_updates() {
        let mut n = Notifications::default();
        n.start(100);
        for i in 0..(MAX_QUEUED_TOASTS + 20) {
            n.enqueue_stored(100, &[Achievement { name: format!("Ach {i}"), unlocked: true, ..Achievement::default() }]);
        }
        assert_eq!(n.queue.len(), MAX_QUEUED_TOASTS);

        let ctx = egui::Context::default();
        n.set_quiet(true);
        n.update(true, &ctx);
        assert!(!n.visible() && n.queue.is_empty() && n.active.is_empty());
    }

    #[test]
    fn w38_private_achievement_keeps_delivery_but_never_restores_old_preview() {
        use crate::bigpicture::steam_skin_overlay::SteamToastKind;
        let mut notices = Notifications::default();
        notices.start(440);
        let (_, generation) = notices.session.unwrap();
        let first = Achievement {
            name: "Synthetic rare unlock".into(),
            description: "Synthetic private description".into(),
            icon: "synthetic-icon".into(),
            global_percent: 1.25,
            unlocked: true,
            ..Default::default()
        };
        assert!(matches!(notices.steam_achievement_kind(&first),
            SteamToastKind::AchievementUnlock { rare_percent, .. } if rare_percent == 1.25));
        notices.enqueue(440, generation, &[(1, first.clone())]);
        notices.set_private(true);
        assert!(matches!(notices.steam_achievement_kind(&first),
            SteamToastKind::AchievementUnlock { title, description, rare_percent }
                if title == t!("Achievement unlocked") && description.is_empty() && rare_percent.is_nan()));
        assert!(notices.queue[0].achievement.name.is_empty());

        // An unlock arrives after the last rendered private frame and before
        // the preference is turned off. Its generic notification still has a
        // place, but raw preview details and distinctive rarity may not return.
        let second = Achievement { name: "Another synthetic unlock".into(), ..first.clone() };
        let third = Achievement { name: "Third synthetic unlock".into(), ..first.clone() };
        let waiting = Achievement { name: "Deferred synthetic unlock".into(), ..first.clone() };
        notices.enqueue(440, generation, &[(2, second.clone()), (3, third), (4, waiting.clone())]);
        assert_eq!(notices.queue.len(), MAX_QUEUED_TOASTS);
        let waiting_toast = notices.waiting.front().unwrap();
        let waiting_admitted_at = waiting_toast.admitted;
        // This undated award is promoted at its admission instant on both clocks.
        let waiting_admitted_boot = waiting_toast.admission_boot_deadline
            .map(|deadline| deadline - PENDING_TOAST_TTL);
        notices.set_private(false);
        assert_eq!(notices.queue.len(), MAX_QUEUED_TOASTS);
        assert_eq!(notices.waiting.len(), 1);
        for queued in notices.queue.iter().chain(&notices.waiting).map(|toast| &toast.achievement) {
            assert!(queued.name.is_empty() && queued.icon.is_empty() && queued.description.is_empty());
            assert!(matches!(notices.steam_achievement_kind(queued),
                SteamToastKind::AchievementUnlock { title, description, rare_percent }
                    if title == t!("Achievement unlocked") && description.is_empty() && rare_percent.is_nan()));
        }

        // Presentation redaction must neither replay the same event nor hide
        // a genuine new event that arrives under the now-visible preference.
        notices.enqueue(440, generation, &[(2, second), (4, waiting)]);
        assert_eq!(notices.waiting.len(), 1);
        notices.queue.pop_front();
        notices.promote_waiting(waiting_admitted_at, waiting_admitted_boot);
        assert!(notices.waiting.is_empty());
        assert!(notices.displayed_title(&notices.queue.back().unwrap().achievement).is_none());
        notices.queue.pop_front();
        let new = Achievement { name: "Public new unlock".into(), ..first };
        notices.enqueue(440, generation, &[(5, new)]);
        assert_eq!(notices.queue.len(), MAX_QUEUED_TOASTS);
        assert_eq!(notices.displayed_title(&notices.queue.back().unwrap().achievement).as_deref(), Some("Public new unlock"));
    }

    #[test]
    fn m26o_verified_screenshot_burst_resumes_same_award_without_replaying_entry() {
        let at = Instant::now();
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let row = |name: &str| Achievement {
            name: name.into(), unlocked: true, ..Default::default()
        };
        n.enqueue_stored_at(7, &[row("First"), row("Second")], at, 100);
        n.advance(at, true);
        // A screenshot before the first paint does not start the award clock.
        n.yield_to_verified_screenshot_at(at);
        let first_paint = at + Duration::from_secs(1);
        assert_eq!(n.active.front().unwrap().begin_paint_at(first_paint), Some(TOAST_DURATION));
        let screenshot = first_paint + Duration::from_secs(1);
        n.yield_to_verified_screenshot_at(screenshot);
        let later = screenshot + Duration::from_secs(8);
        n.yield_to_verified_screenshot_at(later);
        assert_eq!(n.advance(later, true), Some(at + PENDING_TOAST_TTL));
        let active = n.active.front().unwrap();
        assert_eq!(active.achievement.name, "First");
        assert_eq!(active.begin_paint_at(later), Some(Duration::from_secs(4)));
        // Cross-source repeats do not add another First, before or after yield.
        let since = n.session.unwrap().1;
        n.enqueue_at(7, since, &[(1, row("First"))], later, 110);
        let after = later + Duration::from_secs(4);
        n.advance(after, true);
        assert_eq!(n.active.front().unwrap().achievement.name, "Second");
        assert!(n.queue.is_empty());
    }

    #[test]
    fn m26o_suspended_awards_expire_and_do_not_cross_app_or_launch() {
        let at = Instant::now();
        let row = Achievement { name: "Same title".into(), unlocked: true, ..Default::default() };
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let old_generation = n.session.unwrap().1;
        n.enqueue_at(7, old_generation, &[(1, row.clone())], at, 100);
        let paint = at + Duration::from_secs(16);
        n.advance(paint, true);
        assert_eq!(n.active.front().unwrap().begin_paint_at(paint), Some(TOAST_DURATION));
        n.yield_to_verified_screenshot_at(paint + Duration::from_secs(1));
        let resume = at + PENDING_TOAST_TTL - Duration::from_secs(1);
        assert_eq!(n.active.front().unwrap().begin_paint_at(resume), Some(Duration::from_secs(4)));
        assert_eq!(n.advance(at + PENDING_TOAST_TTL, true), None);
        n.start_at(8, 110);
        let next_generation = n.session.unwrap().1;
        let later = at + Duration::from_secs(21);
        n.enqueue_at(7, old_generation, &[(1, row.clone())], later, 121);
        n.enqueue_stored_at(7, &[row.clone()], later, 121);
        assert_eq!(n.advance(later, true), None);
        n.enqueue_at(8, next_generation, &[(1, row.clone())], later, 121);
        n.advance(later, true);
        assert_eq!(n.active.front().unwrap().begin_paint_at(later), Some(TOAST_DURATION));
        n.yield_to_verified_screenshot_at(later + Duration::from_millis(300));
        n.restart_renderer_at(8, 122);
        n.enqueue_at(8, next_generation, &[(2, row.clone())], later, 122);
        n.enqueue_stored_at(8, &[Achievement { unlock_time: 110, ..row }], later, 122);
        assert_eq!(n.advance(later, true), None);
    }

    #[test]
    fn m25h_priority_feedback_defers_unpainted_award_without_restarting_it() {
        let at = Instant::now();
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let row = |name: &str| Achievement {
            name: name.into(), unlocked: true, ..Default::default()
        };
        n.enqueue_stored_at(7, &[row("A"), row("B"), row("C")], at, 100);
        assert_eq!(n.advance(at, true), Some(at + PENDING_TOAST_TTL));
        n.yield_to_priority_feedback();
        assert_eq!(n.active.front().unwrap().achievement.name, "A");
        assert_eq!(n.active.front().unwrap().deadline(), at + PENDING_TOAST_TTL);

        let first_paint = at + Duration::from_secs(4);
        assert_eq!(n.active.front().unwrap().begin_paint_at(first_paint), Some(TOAST_DURATION));
        n.yield_to_priority_feedback();
        n.yield_to_priority_feedback();
        assert_eq!(n.active.iter().map(|toast| toast.achievement.name.as_str()).collect::<Vec<_>>(), ["B", "C"]);
        assert!(n.active.iter().all(|toast| toast.visible_until.get().is_none()));

        let just_before_ttl = at + PENDING_TOAST_TTL - Duration::from_millis(1);
        assert_eq!(n.advance(just_before_ttl, true), Some(at + PENDING_TOAST_TTL));
        assert_eq!(n.active.front().unwrap().achievement.name, "B");
        n.yield_to_priority_feedback();
        assert_eq!(n.advance(at + PENDING_TOAST_TTL, true), None);
        assert!(n.queue.is_empty() && n.waiting.is_empty());
        n.enqueue_stored_at(7, &[row("A"), row("B"), row("C")], at + PENDING_TOAST_TTL, 120);
        assert!(n.queue.is_empty(), "offered, shown and expired awards must not replay");
    }

    #[test]
    fn m25h_burst_keeps_distinct_ids_and_discards_backlog_on_policy_and_owner_cuts() {
        let at = Instant::now();
        let mut n = Notifications::default();
        n.start_at(7, 100);
        let row = Achievement { name: "Same title".into(), icon: "same.png".into(),
            unlocked: true, ..Default::default() };
        let burst: Vec<_> = (1..=12).map(|id| (id, row.clone())).collect();
        n.enqueue_at(7, 100, &[(1, Achievement { unlocked: false, ..row.clone() })], at, 100);
        n.enqueue_at(7, 100, &burst, at, 100);
        assert_eq!(n.ready_len(), MAX_QUEUED_TOASTS);
        assert_eq!(n.waiting.len(), MAX_WAITING_TOASTS);
        n.enqueue_at(7, 100, &burst, at, 100);
        assert_eq!(n.ready_len() + n.waiting.len(), MAX_QUEUED_TOASTS + MAX_WAITING_TOASTS);
        assert!(n.advance(at, true).is_some());
        assert_eq!(n.active.front().unwrap().begin_paint_at(at), Some(TOAST_DURATION));
        n.set_quiet(true);
        assert!(n.active.is_empty() && n.queue.is_empty() && n.waiting.is_empty());
        n.set_quiet(false);
        let (_, current) = n.session.unwrap();
        let next = at + Duration::from_secs(1);
        n.enqueue_at(7, 100, &[(1, row.clone())], next, current);
        n.enqueue_at(7, current, &burst, next, current);
        assert!(n.queue.is_empty(), "quiet and overflow retire old work, not defer it");
        n.start_at(0, current);
        n.start_at(8, current);
        let (_, replacement) = n.session.unwrap();
        n.enqueue_at(7, current, &burst, next, replacement);
        assert!(n.queue.is_empty());
        n.enqueue_at(8, replacement, &[(1, row)], next, replacement);
        assert_eq!(n.queue.len(), 1, "equal title and numeric ID in a new AppId are independent");
    }


    #[test]
    fn w53_unlock_same_locale_reentry_expiry_and_scaled_real_paint() {
        use crate::bigpicture::perf_hud_layout::{PerfHudSnapshot, PerfOverlayLevel};
        use crate::builtin::settings::FpsCorner;
        use crate::bigpicture::steam_skin_overlay::{self as skin, GuideScreenshotHint, TOAST_HEIGHT};
        use super::super::{HudQuiet, managed_hud_appearance, paint_game_notice_stack, paint_hook_perf_panel, sync_overlay_active_skin_ctx};
        use client::{Event, State};
        use egui::{FontData, FontDefinitions, FontFamily, Shape};
        use std::sync::Arc;

        const A: AppId = 2_089_002_401;
        const B: AppId = A + 1;
        const KEY: u32 = 17;
        for (lang, steam_lang, title, description) in [
            (i18n::Lang::English, "english",
                "An unexpected triumph beyond the northern mountains and ancient fortresses",
                "Recovered the hidden map and returned safely before the ancient gates closed."),
            (i18n::Lang::SimplifiedChinese, "schinese",
                "翻越北方崇山峻岭并寻回失落城堡深处的古代宝藏与星空下的秘密地图",
                "在城门关闭之前寻找城堡里失落的宝藏并安全返回最初启程的营地。"),
        ] {
            for scale in [1.0_f32, 1.5] {
                crate::builtin::with_language(lang, || {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    // Actual bundled fonts only: the CJK fixture supplies Han glyphs
                    // rather than testing with missing-character boxes/system fonts.
                    let mut fonts = FontDefinitions::default();
                    for (name, bytes) in [
                        ("unlock-bold", &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf"))[..]),
                        ("unlock-semi", &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-SemiBold.ttf"))[..]),
                        ("unlock-han", &include_bytes!("../bigpicture/steam_ui/sort_font_w52/DroidSansFallback-W52.ttf")[..]),
                        ("unlock-icons", &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/Phosphor.ttf"))[..]),
                    ] {
                        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
                    }
                    fonts.families.entry(FontFamily::Proportional).or_default().push("unlock-han".into());
                    for (family, name) in [("bold", "unlock-bold"), ("semibold", "unlock-semi"), ("medium", "unlock-semi")] {
                        fonts.families.insert(FontFamily::Name(family.into()),
                            vec![name.into(), "unlock-han".into(), "unlock-icons".into()]);
                    }
                    ctx.set_fonts(fonts);
                    sync_overlay_active_skin_ctx(&ctx, true);
                    let theme = Theme::aurora();
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0) / scale);
                    let perf = PerfHudSnapshot { native_fps: Some(60.0), ..Default::default() };
                    let at = Instant::now() + Duration::from_secs(30);
                    let obs = NativeHookAchievements {
                        scope: Some(HookAchievementScope { owner: 11, login: 5, app: A, launch: 9 }),
                        output: Some(HookAchievementOutput { connection: 1, output: 2, resource: 3, peer: 4, birth: 5 }),
                    };
                    let obscured = NativeHookAchievements { scope: obs.scope, output: None };

                    // Same reducer and receipt branches as g13_02, with explicit
                    // Unix and monotonic timestamps (never reset visible_until).
                    let mut state = State::default();
                    let mut n = Notifications::default();
                    n.start_at(A, 100);
                    let snapshot = |app_id, row: Achievement| Event::Achievements {
                        app_id, language: steam_lang.into(), result: Ok(vec![row]),
                    };
                    let consume = |state: &mut State, n: &mut Notifications, event: Event, second: u64| {
                        let now = at + Duration::from_secs(second);
                        match &event {
                            Event::GameAchievementsUnlocked { app_id, achievements } =>
                                n.enqueue_stored_at(*app_id, achievements, now, 100 + second),
                            Event::AchievementUnlocks { app_id, since, achievements } =>
                                n.enqueue_at(*app_id, *since, achievements, now, 100 + second),
                            _ => {}
                        }
                        state.apply(&event);
                    };
                    // Match production's committed text readback and panel-rect
                    // reservation without consulting or writing real preferences.
                    let mut picture = crate::bigpicture::BigPicture::default();
                    picture.seed_perf_hud_accessibility(100, true);
                    let mut render = |n: &mut Notifications, time: Instant, observation: NativeHookAchievements,
                                      prompt: bool, sync_root: bool| {
                        if sync_root {
                            n.sync_native_hook(observation, &ctx, time);
                        }
                        let mut panel: Option<Rect> = None;
                        let mut stack = StackFootprint::default();
                        let mut guide = None;
                        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                        let mut out = ctx.run_ui(raw, |ui| {
                            panel = paint_hook_perf_panel(ui.ctx(), &mut picture, PerfOverlayLevel::FpsOnly,
                                &perf, managed_hud_appearance(PerfOverlayLevel::FpsOnly, FpsCorner::TopRight, false),
                                observation.scope.map_or((A, 9), |s| (s.app, s.launch)),
                                [None; 2]).map(|draw| draw.panel_rect);
                            let mut placement = ToastPlacement::new(ui.ctx().content_rect(), Align2::RIGHT_TOP, false);
                            placement.hook_perf = panel;
                            stack = paint_game_notice_stack(n, observation.visible(), Some(observation),
                                HudQuiet::default().allowed(&[]), false, true, ui.ctx(), &theme,
                                1.0, time, true, true, placement, true, false);
                            if prompt {
                                // Covered view: real controller prompt painter,
                                // not a fabricated action in the achievement card.
                                guide = Some(skin::paint_chord_sheet(ui.painter(), screen, 1.0,
                                    GuideScreenshotHint::Unavailable));
                            }
                        });
                        textures.finish(&mut out);
                        if let Some(rect) = panel {
                            assert!(rect.is_positive(), "a painted HUD must reserve nonempty panel geometry");
                        }
                        (panel, stack, guide, out)
                    };

                    let locate = |out: &egui::FullOutput, copy: &str| {
                        out.shapes.iter().filter(|shape| matches!(&shape.shape, Shape::Text(t)
                            if t.galley.job.text == copy)).cloned().collect::<Vec<_>>()
                    };
                    let verify_ink = |out: &egui::FullOutput, copy: &str, panel: Rect, card: Rect, max_rows| {
                        let shapes = locate(out, copy);
                        assert_eq!(shapes.len(), 1, "one real visible label: {copy}");
                        let layer = &shapes[0];
                        let Shape::Text(text) = &layer.shape else { panic!("actual text expected"); };
                        assert!(!text.galley.rows.is_empty() && text.galley.rows.len() <= max_rows);
                        let ink = layer.shape.visual_bounding_rect();
                        assert!(ink.is_positive() && layer.clip_rect.expand(0.5).contains_rect(ink));
                        assert!(card.expand(0.5).contains_rect(ink) && !panel.intersect(ink).is_positive());
                        let mut drawn = false;
                        for part in ctx.tessellate(shapes, out.pixels_per_point) {
                            if let egui::epaint::Primitive::Mesh(mesh) = part.primitive {
                                let mut b = Rect::NOTHING;
                                for vertex in mesh.vertices.iter().filter(|v| v.color.a() > 0) {
                                    b.extend_with(vertex.pos);
                                }
                                let b = b.intersect(part.clip_rect);
                                if b.is_positive() {
                                    assert!(card.expand(0.5).contains_rect(b) && !panel.intersect(b).is_positive());
                                    drawn = true;
                                }
                            }
                        }
                        assert!(drawn, "the real galley must produce visible mesh ink: {copy}");
                        ink
                    };
                    let assert_empty = |stack: StackFootprint, out: &egui::FullOutput| {
                        assert_eq!(stack.count, 0);
                        assert!(stack.occupied.is_none());
                        assert!(locate(out, title).is_empty());
                        assert!(locate(out, t!("Achievement unlocked")).is_empty());
                        assert!(locate(out, icons::TROPHY).is_empty());
                    };

                    let a = Achievement { name: title.into(), description: description.into(),
                        unlocked: true, unlock_time: 100, ..Default::default() };
                    consume(&mut state, &mut n, snapshot(A, Achievement { unlocked: false, ..a.clone() }), 0);
                    consume(&mut state, &mut n, snapshot(A, a.clone()), 0);
                    consume(&mut state, &mut n, Event::GameAchievementsUnlocked { app_id: A,
                        achievements: vec![a.clone()] }, 0);
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY, a.clone())] }, 0);

                    let (panel, stack, _, out) = render(&mut n, at, obs, false, true);
                    let panel = panel.expect("real performance panel");
                    let card = stack.occupied.expect("one actual achievement card");
                    assert_eq!(stack.count, 1);
                    assert!(card.height() > TOAST_HEIGHT && !card.intersect(panel).is_positive(),
                        "a long title/body must reserve real expanded height rather than clip the nominal card");
                    let title_ink = verify_ink(&out, title, panel, card, 2);
                    let body_ink = verify_ink(&out, description, panel, card, 2);
                    assert!(title_ink.bottom() <= body_ink.top());
                    verify_ink(&out, t!("Achievement unlocked"), panel, card, 1);
                    verify_ink(&out, icons::TROPHY, panel, card, 1);
                    let first_id = n.active.front().unwrap().id;
                    assert_eq!(n.active.front().unwrap().visible_until.get(), Some(at + TOAST_DURATION));

                    // Manual reload of same language + repeated typed poll and
                    // immediate event must not generate a second card or reset age.
                    consume(&mut state, &mut n, snapshot(A, a.clone()), 1);
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY, a.clone())] }, 1);
                    consume(&mut state, &mut n, Event::GameAchievementsUnlocked { app_id: A,
                        achievements: vec![a.clone()] }, 1);
                    let (panel, stack, _, out) = render(&mut n, at + Duration::from_secs(1), obs, false, true);
                    assert_eq!(stack.count, 1);
                    verify_ink(&out, title, panel.unwrap(), stack.occupied.unwrap(), 2);
                    assert_eq!(n.active.front().unwrap().id, first_id);
                    assert_eq!(n.active.front().unwrap().visible_until.get(), Some(at + TOAST_DURATION));
                    assert_eq!(state.achievements.get(&A), Some(&(1, 1)));
                    assert_eq!(state.achievement_list.get(&A).and_then(|x| x.as_ref().ok()).unwrap().len(), 1);

                    // Leave the visible output, preserving the same authenticated
                    // visit. Use an actual controller prompt on the covered frame.
                    let (_, stack, guide, out) = render(&mut n, at + Duration::from_secs(2), obscured, true, true);
                    assert_empty(stack, &out);
                    let guide = guide.expect("actual covered-view chord prompt");
                    let prompt = t!("Hold STEAM / Guide and press a button");
                    let prompt_shapes = locate(&out, prompt);
                    assert_eq!(prompt_shapes.len(), 1);
                    let layer = &prompt_shapes[0];
                    let ink = layer.shape.visual_bounding_rect();
                    assert!(ink.is_positive() && guide.header_rect.expand(0.5).contains_rect(ink)
                        && layer.clip_rect.expand(0.5).contains_rect(ink));
                    consume(&mut state, &mut n, snapshot(A, a.clone()), 3);
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY, a.clone())] }, 3);
                    // Paint cannot grant a retired output by itself, then the
                    // same ROOT-authenticated visit returns without replay.
                    for sync in [false, true] {
                        let (_, stack, _, out) = render(&mut n, at + Duration::from_secs(3), obs, false, sync);
                        assert_empty(stack, &out);
                    }

                    // A different confirmed award starts its own real paint
                    // clock. At the exact deadline no raw or tessellated title
                    // survives, even if the last cleanup tick hasn't run.
                    let second_title = format!("{title} II");
                    let b = Achievement { name: second_title.clone(), unlock_time: 104, ..a.clone() };
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY + 1, b.clone())] }, 4);
                    let (panel, stack, _, out) = render(&mut n, at + Duration::from_secs(4), obs, false, true);
                    assert_eq!(stack.count, 1);
                    verify_ink(&out, &second_title, panel.unwrap(), stack.occupied.unwrap(), 2);
                    assert_eq!(n.active.front().unwrap().visible_until.get(),
                        Some(at + Duration::from_secs(4) + TOAST_DURATION));
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY + 1, b)] }, 9);
                    for sync in [false, true] {
                        let (_, stack, _, out) = render(&mut n, at + Duration::from_secs(9), obs, false, sync);
                        assert_empty(stack, &out);
                        assert!(locate(&out, &second_title).is_empty());
                    }

                    // A never-painted dated receipt expires on its original
                    // pending TTL while covered; a duplicate cannot resurrect it.
                    let (_, stack, _, out) = render(&mut n, at + Duration::from_secs(12), obscured, false, true);
                    assert_empty(stack, &out);
                    let late = Achievement { name: "Unpainted TTL fixture".into(), unlock_time: 112, ..a.clone() };
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY + 2, late.clone())] }, 12);
                    let expiry = at + Duration::from_secs(12) + PENDING_TOAST_TTL;
                    let (_, stack, _, out) = render(&mut n, expiry, obs, false, true);
                    assert_empty(stack, &out);
                    assert!(locate(&out, &late.name).is_empty());
                    consume(&mut state, &mut n, Event::GameAchievementsUnlocked { app_id: A,
                        achievements: vec![late.clone()] }, 33);
                    let (_, stack, _, out) = render(&mut n, at + Duration::from_secs(33), obs, false, true);
                    assert_empty(stack, &out);
                    assert!(locate(&out, &late.name).is_empty());

                    // New app reuses numeric KEY legitimately; stale A poll
                    // cannot paint or update B's achievement list.
                    n.start_at(B, 140);
                    let other = NativeHookAchievements {
                        scope: Some(HookAchievementScope { app: B, launch: 10, ..obs.scope.unwrap() }),
                        output: obs.output,
                    };
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since: 100,
                        achievements: vec![(KEY, a.clone())] }, 40);
                    let (_, stack, _, out) = render(&mut n, at + Duration::from_secs(40), other, false, true);
                    assert_empty(stack, &out);
                    assert!(state.achievements.get(&B).is_none());
                    let own = Achievement { unlock_time: 140, ..a.clone() };
                    consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: B, since: 140,
                        achievements: vec![(KEY, own.clone())] }, 40);
                    let (panel, stack, _, out) = render(&mut n, at + Duration::from_secs(40), other, false, true);
                    assert_eq!(stack.count, 1);
                    verify_ink(&out, title, panel.unwrap(), stack.occupied.unwrap(), 2);
                    assert!(state.achievements.get(&B).is_none(), "cue is not a list completion");
                    consume(&mut state, &mut n, snapshot(B, own), 40);
                    assert_eq!(state.achievements.get(&B), Some(&(1, 1)));
                    assert_eq!(state.achievements.get(&A), Some(&(1, 1)));
                });
            }
        }
    }

    #[test]
    fn w45_dated_poll_keeps_its_age_across_wait_and_app_switch() {
        let mut n = Notifications::default();
        // Use one coherent synthetic Unix clock for the launch generation,
        // receipt and unlock timestamp. Never mix wall-clock now with 70/114.
        n.start_at(7, 70);
        assert_eq!(n.session, Some((7, 70)));
        assert_eq!(n.stored_since, 70);
        let now = Instant::now() + Duration::from_secs(30);
        let row = |name: &str, unlock_time| Achievement {
            name: name.into(), unlock_time, unlocked: true, ..Default::default()
        };
        let expired = row("Late dated unlock", 80);
        let waiting = row("Expires while hidden", 94);
        let immediate = row("Fresh immediate unlock", 0);
        n.enqueue_at(7, 70, &[(1, expired.clone()), (2, waiting)], now, 100);
        assert_eq!(n.queue.len(), 1);
        assert_eq!(n.queue[0].admitted, now - Duration::from_secs(6));
        // A repeated immediate receipt for the already-consumed dated ID cannot
        // resurrect it. A different undated, correctly scoped receipt can.
        n.enqueue_stored_at(7, &[Achievement { unlock_time: 0, ..expired }, immediate.clone()], now, 100);
        assert_eq!(n.queue.len(), 2);
        assert_eq!(n.advance(now + Duration::from_secs(13), false), None);
        let reenter = now + Duration::from_secs(14);
        assert_eq!(n.advance(reenter, true), Some(now + PENDING_TOAST_TTL));
        assert_eq!(n.active.front().unwrap().achievement.name, immediate.name);
        assert!(n.queue.is_empty() && n.waiting.is_empty());

        n.start_at(0, 114);
        n.enqueue_stored_at(7, &[immediate.clone()], reenter, 114);
        n.start_at(8, 114);
        n.enqueue_at(7, 70, &[(3, immediate)], reenter, 114);
        assert!(n.active.is_empty() && n.queue.is_empty() && n.waiting.is_empty());
        let (_, epoch) = n.session.unwrap();
        assert_eq!(epoch, 114);
        let current = row("Current game unlock", 114);
        n.enqueue_at(8, epoch, &[(1, Achievement { unlock_time: 113, ..current.clone() })], reenter, 114);
        assert!(!n.seen.contains(&1) && n.queue.is_empty());
        n.enqueue_at(8, epoch, &[(1, current)], reenter, 114);
        assert_eq!(n.queue.len(), 1);
        assert_eq!(n.queue[0].achievement.name, "Current game unlock");
        assert_eq!(n.queue[0].admitted, reenter);
        assert_eq!(n.advance(reenter, true), Some(reenter + PENDING_TOAST_TTL));
    }

    #[test]
    fn w45_steam_achievement_keeps_two_measured_title_rows_inside_top_safe_area() {
        use crate::bigpicture::steam_skin_overlay as skin;
        use egui::{FontDefinitions, FontFamily, Shape};

        let name = "Une réussite inattendue au-delà des montagnes et des anciennes forteresses";
        for scale in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = FontDefinitions::default();
            let mut fallback = fonts.families[&FontFamily::Proportional].clone();
            let icon_font = "w45-notification-icons";
            fonts.font_data.insert(icon_font.into(), std::sync::Arc::new(egui::FontData::from_static(
                include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/Phosphor.ttf")),
            )));
            fallback.push(icon_font.into());
            for family in ["semibold", "bold"] {
                fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
            }
            ctx.set_fonts(fonts);
            super::super::sync_overlay_active_skin_ctx(&ctx, true);
            let theme = Theme::aurora();
            let mut notices = Notifications::default();
            notices.start(7);
            notices.enqueue_stored(7, &[Achievement { name: name.into(), description: "Jeu terminé".into(), unlocked: true, ..Default::default() }]);
            let _ = notices.advance(Instant::now(), true);
            notices.active.front().unwrap().visible_until.set(Some(Instant::now() + Duration::from_secs(3)));
            // The same physical aperture at two logical scales; use real fonts
            // and the production painter, not an estimated character count.
            let screen = Rect::from_min_size(egui::pos2(23.0, 31.0), vec2(400.0, 400.0) / scale);
            let placement = ToastPlacement::new(screen, Align2::LEFT_TOP, true);
            let mut occupied = None;
            let mut result = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                occupied = notices.show_at(ui.ctx(), &theme, placement, true);
            });
            textures.finish(&mut result);
            let reserved = occupied.expect("visible achievement footprint");
            assert!(reserved.height() > skin::TOAST_HEIGHT);
            assert!(placement.bounds.contains_rect(reserved));
            assert!(placement.after(Some(reserved)).bounds.top() >= reserved.bottom() + 8.0);
            let (ink, clip, rows) = result.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == name => Some((
                    shape.shape.visual_bounding_rect(), shape.clip_rect, t.galley.rows.len(),
                )),
                _ => None,
            }).expect("actual title galleys");
            assert_eq!(rows, 2);
            assert!(ink.is_positive() && clip.expand(0.5).contains_rect(ink));
            assert!(ink.top() >= placement.bounds.top());
            assert!(result.shapes.iter().any(|shape| matches!(&shape.shape,
                Shape::Text(t) if t.galley.job.text == icons::TROPHY
                    && reserved.contains_rect(shape.shape.visual_bounding_rect()))),
                "the fallback badge is painted inside the card without an icon source");
        }
    }

    #[test]
    fn w51_steam_achievement_long_description_has_its_own_safe_band() {
        use crate::bigpicture::steam_skin_overlay as skin;
        use egui::{FontDefinitions, FontFamily, Shape};

        let description = "Explore the ancient fortress, recover the hidden map from the highest tower, and return before the gates close for the night.";
        for (scale, title) in [
            (1.0_f32, "Fortress"),
            (1.25, "Fortress"),
            (1.42, "Fortress"),
            (1.5, "Une réussite inattendue au-delà des montagnes et des anciennes forteresses"),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = FontDefinitions::default();
            let mut fallback = fonts.families[&FontFamily::Proportional].clone();
            let icon_font = "w51-notification-icons";
            fonts.font_data.insert(icon_font.into(), std::sync::Arc::new(egui::FontData::from_static(
                include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/Phosphor.ttf")),
            )));
            fallback.push(icon_font.into());
            for family in ["semibold", "bold"] {
                fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
            }
            ctx.set_fonts(fonts);
            super::super::sync_overlay_active_skin_ctx(&ctx, true);
            let theme = Theme::aurora();
            let mut notices = Notifications::default();
            notices.start(7);
            notices.enqueue_stored(7, &[Achievement {
                name: title.into(), description: description.into(), unlocked: true, ..Default::default()
            }]);
            let _ = notices.advance(Instant::now(), true);
            notices.active.front().unwrap().visible_until.set(Some(Instant::now() + Duration::from_secs(3)));

            let screen = Rect::from_min_size(egui::pos2(23.0, 31.0), vec2(400.0, 400.0) / scale);
            let placement = ToastPlacement::new(screen, Align2::RIGHT_BOTTOM, true);
            let mut occupied = None;
            let mut result = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                occupied = notices.show_at(ui.ctx(), &theme, placement, true);
            });
            textures.finish(&mut result);

            let reserved = occupied.expect("visible achievement footprint");
            assert!(reserved.height() > skin::TOAST_HEIGHT);
            assert!(placement.bounds.contains_rect(reserved));
            let find_text = |copy: &str| result.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == copy => Some((
                    shape.shape.visual_bounding_rect(), shape.clip_rect, t.galley.rows.len(),
                )),
                _ => None,
            }).expect("visible achievement text");
            let (title_ink, _, title_rows) = find_text(title);
            let (body_ink, clip, body_rows) = find_text(description);
            assert_eq!(title_rows, if scale == 1.5 { 2 } else { 1 });
            assert_eq!(body_rows, 2);
            assert!(title_ink.bottom() <= body_ink.top());
            assert!(body_ink.is_positive() && clip.expand(0.5).contains_rect(body_ink));
            assert!(placement.after(Some(reserved)).bounds.bottom() <= reserved.top() - 8.0);
        }
    }

    #[test]
    fn sanitize_scale_handles_non_finite_and_out_of_range_values() {
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_scale(f32::INFINITY), 1.0);
        assert_eq!(sanitize_scale(0.0), 1.0);
        assert_eq!(sanitize_scale(-2.0), 1.0);
        assert_eq!(sanitize_scale(0.1), 0.5);
        assert_eq!(sanitize_scale(5.0), 2.5);
        assert_eq!(sanitize_scale(1.5), 1.5);
    }

    #[test]
    fn hide_chat_previews_redacts_chat_titles_across_variants() {
        let (_, body_en) = format_hud_toast("New chat messages", "Secret DM", true);
        assert!(body_en.is_empty());
        let (_, body_single) = format_hud_toast("New message", "Secret DM", true);
        assert!(body_single.is_empty());
        let (_, body_visible) = format_hud_toast("New chat messages", "Visible DM", false);
        assert_eq!(body_visible, "Visible DM");
    }

    #[test]
    fn steam_skin_renders_achievement_unlock_toast_without_changing_aurora_default() {
        let mut n = Notifications::default();
        n.start(553420);
        n.enqueue_stored(
            553420,
            &[Achievement {
                name: "Golden Path".into(),
                description: "Solve the mountain door".into(),
                global_percent: 4.2,
                unlocked: true,
                ..Achievement::default()
            }],
        );
        let _ = n.advance(Instant::now(), true);
        n.active.front().unwrap().visible_until.set(Some(Instant::now() + Duration::from_secs(3)));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::aurora();
        let mut out_steam = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = n.show(ui.ctx(), &theme, ToastCorner::BottomRight, false, false);
        });
        textures.finish(&mut out_steam);
        assert!(!out_steam.shapes.is_empty(), "SteamGameMode achievement toast must emit shapes");
        let has_steam_title = out_steam.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.job.text.contains("Golden Path"),
            _ => false,
        });
        assert!(has_steam_title, "SteamGameMode achievement toast must render achievement title");

        // Switching back to AuroraDefault renders the native theme toast untouched.
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
            );
        });
        let mut out_default = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = n.show(ui.ctx(), &theme, ToastCorner::BottomRight, false, false);
        });
        textures.finish(&mut out_default);
        assert!(!out_default.shapes.is_empty(), "AuroraDefault achievement toast must continue rendering");
    }

    // Cross the existing toast/list split without constructing SteamApp,
    // dispatching a command, or claiming that this fixture synced to Steam.
    #[test]
    fn g13_02_polled_snapshot_updates_only_selected_game_and_shows_one_unlock() {
        use client::{Event, State};
        use egui::epaint::{ClippedShape, Shape};
        use egui::{Color32, FontData, FontDefinitions, FontFamily, Pos2, Rect};
        use std::sync::Arc;

        const A: AppId = 2_089_001_302;
        const B: AppId = A + 1;
        const KEY: u32 = 17; // An internal row ID is only unique inside an app.
        const ALPHA: &str = "QA Alpha";
        const BETA: &str = "QA Beta";
        const STALE: &str = "QA Old Poll";

        // The application forwards these two event variants to the overlay
        // and independently applies the typed event to its real client state.
        fn consume(state: &mut State, n: &mut Notifications, event: Event) {
            match &event {
                Event::GameAchievementsUnlocked { app_id, achievements } => n.enqueue_stored(*app_id, achievements),
                Event::AchievementUnlocks { app_id, since, achievements } => n.enqueue(*app_id, *since, achievements),
                _ => {}
            }
            state.apply(&event);
        }

        fn snapshot(app_id: AppId, row: Achievement) -> Event {
            Event::Achievements { app_id, language: "english".into(), result: Ok(vec![row]) }
        }

        fn visible_labels(shapes: &[ClippedShape], name: &str) -> usize {
            fn count(shape: &Shape, clip: Rect, name: &str) -> usize {
                match shape {
                    Shape::Text(t) if t.galley.job.text == name && !t.galley.elided
                        && t.galley.job.sections.iter().any(|s| s.format.color != Color32::TRANSPARENT) =>
                    {
                        let ink = shape.visual_bounding_rect();
                        usize::from(ink.is_finite() && ink.is_positive() && clip.expand(0.5).contains_rect(ink))
                    }
                    Shape::Vec(children) => children.iter().map(|s| count(s, clip, name)).sum(),
                    _ => 0,
                }
            }
            shapes.iter().map(|s| count(&s.shape, s.clip_rect, name)).sum()
        }

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // Use only bundled fonts and egui defaults. Installing platform
        // fallbacks could consult HOME, the system font cache, or fontconfig.
        let mut fonts = FontDefinitions::default();
        for (name, bytes) in [
            ("g13-bold", &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf"))[..]),
            ("g13-semi", &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-SemiBold.ttf"))[..]),
            ("g13-icons", &include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/Phosphor.ttf"))[..]),
        ] {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
        }
        for (family, name) in [("semibold", "g13-semi"), ("bold", "g13-bold")] {
            fonts.families.insert(FontFamily::Name(family.into()), vec![name.into(), "g13-icons".into()]);
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| d.insert_temp(
            egui::Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
        ));
        let theme = Theme::aurora();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut render = |n: &mut Notifications| {
            n.update(true, &ctx);
            if n.visible() {
                // Sample the real stable paint phase rather than waiting out
                // the animation (or mistaking a transparent entry for no cue).
                n.active.front().unwrap().visible_until.set(Some(Instant::now() + Duration::from_secs(3)));
            }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let _ = n.show(ui.ctx(), &theme, ToastCorner::BottomRight, false, false);
            });
            textures.finish(&mut out);
            [ALPHA, BETA, STALE].map(|name| visible_labels(&out.shapes, name))
        };

        let locked = |name: &str| Achievement { name: name.into(), ..Default::default() };
        let unlocked = |name: &str, at| Achievement { name: name.into(), unlocked: true, unlock_time: at, ..Default::default() };
        let mut state = State::default();
        let mut n = Notifications::default();
        n.start(A);
        let (_, since) = n.session.expect("fixture has an active game");
        consume(&mut state, &mut n, snapshot(A, locked(ALPHA)));
        consume(&mut state, &mut n, snapshot(B, locked(BETA)));

        // Wrong-game immediate/positive poll and same-game stale poll all
        // leave the current paint and both decoded lists exactly as before.
        consume(&mut state, &mut n, Event::GameAchievementsUnlocked { app_id: B, achievements: vec![unlocked(BETA, 0)] });
        consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: B, since, achievements: vec![(KEY, unlocked(BETA, since))] });
        consume(&mut state, &mut n, Event::AchievementUnlocks {
            app_id: A, since: since.checked_sub(1).expect("nonzero time"),
            achievements: vec![(KEY, unlocked(STALE, since))],
        });
        assert_eq!(render(&mut n), [0, 0, 0]);
        assert_eq!(state.achievements.get(&A), Some(&(0, 1)));
        assert_eq!(state.achievements.get(&B), Some(&(0, 1)));

        consume(&mut state, &mut n, Event::GameAchievementsUnlocked { app_id: A, achievements: vec![unlocked(ALPHA, 0)] });
        assert_eq!(render(&mut n), [1, 0, 0], "one actual Alpha title in the live clip");
        assert_eq!(state.achievements.get(&A), Some(&(0, 1)), "a toast is not an unlock-list update");

        // The successful poll carries both a cue and a separate real list
        // event. Only that list may advance the progress/details reducer.
        let a_after = unlocked(ALPHA, since);
        consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since, achievements: vec![(KEY, a_after.clone())] });
        assert_eq!(state.achievements.get(&A), Some(&(0, 1)), "a polling cue is not an unlock-list update either");
        consume(&mut state, &mut n, snapshot(A, a_after));
        assert_eq!(state.achievements.get(&A), Some(&(1, 1)));
        assert!(matches!(state.achievement_list.get(&A), Some(Ok(rows))
            if rows.len() == 1 && rows[0].name == ALPHA && rows[0].unlocked && rows[0].unlock_time == since));
        assert!(matches!(state.achievement_list.get(&B), Some(Ok(rows))
            if rows.len() == 1 && rows[0].name == BETA && !rows[0].unlocked));
        n.active.front().unwrap().visible_until.set(Some(Instant::now()));
        assert_eq!(render(&mut n), [0, 0, 0], "after the actual expiry, no duplicate title may surface");

        n.start(B);
        let (_, b_since) = n.session.unwrap();
        consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: A, since, achievements: vec![(KEY + 1, unlocked(ALPHA, since))] });
        consume(&mut state, &mut n, Event::GameAchievementsUnlocked { app_id: A, achievements: vec![unlocked(ALPHA, 0)] });
        assert_eq!(render(&mut n), [0, 0, 0], "late App A cannot paint over the next App B");
        // Positive control: the same in-app row ID is valid after the switch.
        consume(&mut state, &mut n, Event::AchievementUnlocks { app_id: B, since: b_since, achievements: vec![(KEY, unlocked(BETA, b_since))] });
        assert_eq!(render(&mut n), [0, 1, 0]);
        assert_eq!(state.achievements.get(&B), Some(&(0, 1)), "B is still locked without its own list snapshot");
        assert_eq!(state.achievements.get(&A), Some(&(1, 1)));
    }

    #[test]
    fn m55n_boot_cap_after_screenshot_resume_and_same_key_new_game() {
        let t0 = Instant::now() + Duration::from_secs(30);
        let boot = |ms| Some(Duration::from_millis(ms));
        let award = |body: &str, at| Achievement {
            name: "Shared synthetic label".into(), icon: "same-icon".into(),
            description: body.into(), unlocked: true, unlock_time: at,
            ..Default::default()
        };

        // Real presentation admission and paint-clock methods receive the
        // synthetic boot timestamp explicitly, even on a Windows test host.
        // Neither elapsed wall time nor a fresh paint may renew a screen-
        // shot-paused card's absolute admission bound after suspend.
        let mut n = Notifications::default();
        n.start_at(7, 100);
        n.queue_completion_at(&award("old", 100), t0, Duration::ZERO, boot(100_000));
        let second_at = t0 + Duration::from_secs(2);
        n.queue_completion_at(&award("next", 102), second_at, Duration::ZERO, boot(102_000));
        let first_paint = t0 + Duration::from_secs(16);
        n.advance_with_boot_at(first_paint, true, boot(116_000));
        let [first, second, empty] = n.visible_signature_with_boot_at(first_paint, boot(116_000));
        assert!(first > 0 && second > first && empty == 0);
        assert_eq!(n.active[0].begin_paint_with_boot_at(first_paint, boot(116_000)), Some(TOAST_DURATION));
        assert_eq!(n.active[1].visible_until.get(), None);
        let pause = first_paint + Duration::from_secs(1);
        n.active[0].pause_for_screenshot_at(pause, boot(117_000));
        assert_eq!(n.active[0].screenshot_remaining.get(), Some(Duration::from_secs(4)));

        // Suspend compresses boot-time progression into a small monotonic
        // step. The real fade clock resumes the 4s budget, but only 1ms of
        // admission remains. The next frame cannot show the old card.
        let resume = pause + Duration::from_millis(100);
        assert_eq!(n.active[0].begin_paint_with_boot_at(resume, boot(119_999)), Some(Duration::from_secs(4)));
        assert_eq!(n.active[0].remaining_at(resume, boot(119_999)), Duration::from_millis(1));
        let cap = resume + Duration::from_millis(1);
        assert_eq!(n.active[0].begin_paint_with_boot_at(cap, boot(120_000)), None);
        assert_eq!(n.visible_signature_with_boot_at(cap, boot(120_000)), [second, 0, 0]);
        n.advance_with_boot_at(cap, true, boot(120_000));
        assert_eq!(n.active.len(), 1);
        assert_eq!(n.active[0].id, second);
        assert_eq!(n.active[0].achievement.description, "next");
        assert_eq!(n.active[0].begin_paint_with_boot_at(cap, boot(120_000)), Some(TOAST_DURATION));
        n.advance_with_boot_at(cap + Duration::from_millis(100), false, boot(120_100));
        assert!(n.active.is_empty() && n.queue.is_empty() && n.waiting.is_empty());

        // In a separate delivery lifecycle, use the exact stored and poll
        // admission functions. A short cover retires the painted receipt,
        // not its unpainted numeric sibling with the same full dedupe key.
        let mut m = Notifications::default();
        m.start_at(7, 200);
        let a = m.session.unwrap().1;
        let now = t0 + Duration::from_secs(25);
        m.enqueue_stored_at(7, &[award("A first", 200)], now, 200);
        m.enqueue_at(7, a, &[(17, award("A first", 200)), (18, award("A sibling", 200))], now, 200);
        m.advance(now, true);
        let [a_first, a_next, none] = m.visible_signature_at(now);
        assert!(a_first > 0 && a_next > a_first && none == 0);
        assert_eq!(m.active[0].begin_paint_at(now), Some(TOAST_DURATION));
        let hidden = now + Duration::from_millis(250);
        m.advance(hidden, false);
        assert_eq!(m.queue.len(), 1);
        assert_eq!(m.queue[0].id, a_next);
        assert_eq!(m.queue[0].admitted, now);
        let shown = hidden + Duration::from_millis(250);
        m.enqueue_stored_at(7, &[award("A replay", 200)], shown, 200);
        m.enqueue_at(7, a, &[(17, award("A replay", 200)), (18, award("A sibling replay", 200))], shown, 200);
        m.advance(shown, true);
        assert_eq!(m.visible_signature_at(shown), [a_next, 0, 0]);
        assert_eq!(m.active[0].achievement.description, "A sibling");
        assert_eq!(m.active[0].begin_paint_at(shown), Some(TOAST_DURATION));

        // Same label, icon and numeric key in B are independent. A late
        // return from A cannot consume B's new key even in the same second.
        m.start_at(8, 201);
        let b = m.session.unwrap().1;
        m.enqueue_at(7, a, &[(17, award("A late", 201))], shown, 201);
        m.enqueue_stored_at(7, &[award("A late", 201)], shown, 201);
        m.enqueue_at(8, b, &[(17, award("B current", 201))], shown, 201);
        m.enqueue_stored_at(8, &[award("B current", 201)], shown, 201);
        m.advance(shown, true);
        let [b_card, zero1, zero2] = m.visible_signature_at(shown);
        assert!(b_card > a_next && zero1 == 0 && zero2 == 0);
        assert_eq!(m.active[0].achievement.description, "B current");
        assert_eq!(m.active[0].begin_paint_at(shown), Some(TOAST_DURATION));
        assert_eq!(m.advance(shown + TOAST_DURATION, true), None);
        assert!(m.active.is_empty() && m.queue.is_empty() && m.waiting.is_empty());
    }
}
