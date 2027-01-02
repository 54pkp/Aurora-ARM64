//! Downloads: update queue, recently updated games, and download settings.
//! The transfer engine itself (depot downloader) plugs in here next; until
//! then the queue shows what Steam has marked as needing an update.

use egui::{Align, Layout, Rect, Sense, Ui, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{InstallState, art};
use serde::{Deserialize, Serialize};
use ui::{Theme, icons, widgets as w};

#[path = "../bigpicture/download_rate.rs"]
pub(crate) mod download_rate;
use download_rate::{MAX_CAP_KIB, MIN_CAP_KIB, cap_input_is_bounded, cap_milli_per_kib, rate_decimal_separator};

// The official settings input uses kilo units, not the queue's rounded
// Mbps/MB/s labels. Every stored KiB/s has an exact value at three decimals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadRateUnit { Kilobits, Kilobytes }

impl DownloadRateUnit {
    pub(crate) fn for_bits(show_bits: bool) -> Self {
        if show_bits { Self::Kilobits } else { Self::Kilobytes }
    }
    fn milli_per_kib(self) -> u64 {
        cap_milli_per_kib(self == Self::Kilobits)
    }
    pub(crate) fn label(self) -> &'static str {
        match self { Self::Kilobits => "Kbps", Self::Kilobytes => "KB/s" }
    }
    pub(crate) fn decimal(self, kib: u32, lang: i18n::Lang) -> String {
        let milli = u64::from(kib) * self.milli_per_kib();
        let whole = milli / 1_000;
        let fraction = milli % 1_000;
        if fraction == 0 { return whole.to_string(); }
        let fraction = format!("{fraction:03}");
        let radix = rate_decimal_separator(lang);
        format!("{whole}{radix}{}", fraction.trim_end_matches('0'))
    }
    pub(crate) fn display(self, kib: u32, lang: i18n::Lang) -> String {
        format!("{} {}", self.decimal(kib, lang), self.label())
    }
    // The requested number is a ceiling: once checked against the worker's
    // real bounds, round down exactly once into whole KiB/s, never above it.
    pub(crate) fn parse(self, text: &str, lang: i18n::Lang) -> Option<u32> {
        if !cap_input_is_bounded(text) { return None; }
        let comma = rate_decimal_separator(lang) == ',';
        let fullwidth = lang == i18n::Lang::SimplifiedChinese;
        let mut whole = 0_u64;
        let mut fraction = 0_u64;
        let mut whole_len = 0;
        let mut fraction_len = 0;
        let mut radix_seen = false;
        for ch in text.trim().chars() {
            let digit = match ch {
                '0'..='9' => u64::from(ch as u32 - '0' as u32),
                '\u{ff10}'..='\u{ff19}' if fullwidth => u64::from(ch as u32 - 0xff10),
                // Keep the ASCII decimal key usable for every keyboard. A
                // second radix or a thousands/grouping separator is not input.
                c if c == '.' || (comma && c == ',') || (fullwidth && c == '\u{ff0e}') => {
                    if radix_seen || whole_len == 0 { return None; }
                    radix_seen = true;
                    continue;
                }
                _ => return None,
            };
            if radix_seen {
                if fraction_len == 3 { return None; }
                fraction_len += 1;
                fraction = fraction * 10 + digit;
            } else {
                if whole_len == 6 { return None; }
                whole_len += 1;
                whole = whole * 10 + digit;
            }
        }
        if whole_len == 0 || (radix_seen && fraction_len == 0) { return None; }
        let milli = whole * 1_000 + fraction * 10_u64.pow(3 - fraction_len);
        let factor = self.milli_per_kib();
        if !(u64::from(MIN_CAP_KIB) * factor..=u64::from(MAX_CAP_KIB) * factor).contains(&milli) {
            return None;
        }
        u32::try_from(milli / factor).ok()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    pub region: String,
    pub limit_bandwidth: bool,
    /// Canonical KiB/s. Keep the historical serialized field name.
    pub limit_kbps: u32,
    pub while_playing: bool,
    pub schedule: bool,
    pub schedule_from: u8,
    pub schedule_to: u8,
    pub show_bits: bool,
    /// Parallel chunk downloads.
    pub connections: u32,
}

const MIN_LIMIT_KBPS: u32 = MIN_CAP_KIB;
const MAX_LIMIT_KBPS: u32 = MAX_CAP_KIB;
const MIN_CONNECTIONS: u32 = 4;
const MAX_CONNECTIONS: u32 = 48;

impl DownloadSettings {
    fn from_persisted(data: &str) -> Option<Self> {
        // Missing legacy fields and present-but-damaged fields are not
        // equivalent. In particular a damaged switch is not permission to
        // lift a persisted cap or open a download window.
        #[derive(Default)]
        enum Field<T> {
            #[default]
            Missing,
            Invalid,
            Valid(T),
        }

        impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Field<T> {
            fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
                let raw = serde_json::Value::deserialize(de)?;
                Ok(T::deserialize(&raw).map_or(Self::Invalid, Self::Valid))
            }
        }

        impl<T> Field<T> {
            fn read(self, missing: T, invalid: T) -> T {
                match self {
                    Self::Missing => missing,
                    Self::Invalid => invalid,
                    Self::Valid(value) => value,
                }
            }
        }

        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Persisted {
            region: Field<String>,
            limit_bandwidth: Field<bool>,
            limit_kbps: Field<u32>,
            while_playing: Field<bool>,
            schedule: Field<bool>,
            schedule_from: Field<u8>,
            schedule_to: Field<u8>,
            show_bits: Field<bool>,
            connections: Field<u32>,
        }

        let wire: Persisted = serde_json::from_str(data).ok()?;
        let defaults = Self::default();
        let damaged_schedule = matches!(wire.schedule, Field::Invalid);
        let schedule = wire.schedule.read(defaults.schedule, true);
        let (schedule_from, schedule_to) = if damaged_schedule {
            (0, 0)
        } else {
            // An enabled but incomplete window cannot borrow legacy default
            // hours. An invalid endpoint closes the whole window in sanitize().
            let (from, to) = if schedule {
                (u8::MAX, u8::MAX)
            } else {
                (defaults.schedule_from, defaults.schedule_to)
            };
            (
                wire.schedule_from.read(from, u8::MAX),
                wire.schedule_to.read(to, u8::MAX),
            )
        };
        let limit_bandwidth = wire.limit_bandwidth.read(defaults.limit_bandwidth, true);
        let missing_limit = if limit_bandwidth { MIN_LIMIT_KBPS } else { defaults.limit_kbps };
        Some(Self {
            region: wire.region.read(defaults.region, "auto".into()),
            limit_bandwidth,
            limit_kbps: wire.limit_kbps.read(missing_limit, MIN_LIMIT_KBPS),
            while_playing: wire.while_playing.read(defaults.while_playing, false),
            schedule,
            schedule_from,
            schedule_to,
            show_bits: wire.show_bits.read(defaults.show_bits, false),
            connections: wire.connections.read(defaults.connections, MIN_CONNECTIONS),
        })
    }

    /// Clamp persisted or externally supplied values to safe bounds so
    /// enabling a bandwidth cap can never send `0` (unlimited) or `0` workers.
    fn sanitize(&mut self) {
        let region = self.region.trim();
        self.region = if let Some(host) = region.strip_prefix("host:") {
            let host = host.trim();
            if host.is_empty() { "auto".into() } else { format!("host:{host}") }
        } else {
            region.parse::<u32>().ok().filter(|&n| n > 0)
                .map(|n| n.to_string()).unwrap_or_else(|| "auto".into())
        };
        // A damaged schedule must never turn into permission to download all day.
        if self.schedule_from > 23 || self.schedule_to > 23 {
            self.schedule_from = 0;
            self.schedule_to = 0;
        }
        self.limit_kbps = self.limit_kbps.clamp(MIN_LIMIT_KBPS, MAX_LIMIT_KBPS);
        self.connections = self.connections.clamp(MIN_CONNECTIONS, MAX_CONNECTIONS);
    }

    fn throttle_policy(&self, auto_updates: bool) -> client::download::ThrottlePolicy {
        use client::download::{ScheduleWindow, ThrottlePolicy};
        // The UI defines equal hours as closed for NEW automatic transfers.
        let closed = self.schedule && (self.schedule_from >= 24 || self.schedule_to >= 24 || self.schedule_from == self.schedule_to);
        ThrottlePolicy {
            auto_updates_enabled: auto_updates && !closed,
            allow_while_playing: self.while_playing,
            allowed_window: (self.schedule && !closed).then(|| ScheduleWindow::from_hours(self.schedule_from, self.schedule_to)),
            limit_bandwidth: self.limit_bandwidth,
            limit_kib_per_sec: self.limit_kbps.clamp(MIN_LIMIT_KBPS, MAX_LIMIT_KBPS),
        }
    }

    /// Effective `(limit_kbps, concurrency)` sent to the transfer engine.
    fn effective_limits(&self) -> (u64, u32) {
        let limit_kbps = if self.limit_bandwidth {
            self.limit_kbps.clamp(MIN_LIMIT_KBPS, MAX_LIMIT_KBPS) as u64
        } else {
            0
        };
        let connections = self.connections.clamp(MIN_CONNECTIONS, MAX_CONNECTIONS);
        (limit_kbps, connections)
    }
}

/// Temporary text/slider state for one desktop Settings visit. This cannot
/// reach the worker or persistence until the live settings match and Confirm wins.
#[derive(Clone)]
struct DesktopCapDraft {
    before: u32,
    unit: DownloadRateUnit,
    lang: i18n::Lang,
    frame: u64,
    text: String,
}

impl DesktopCapDraft {
    fn new(settings: &DownloadSettings, lang: i18n::Lang, frame: u64) -> Self {
        let unit = DownloadRateUnit::for_bits(settings.show_bits);
        let before = settings.limit_kbps;
        Self { before, unit, lang, frame, text: unit.decimal(before, lang) }
    }

    fn same_setting(&self, settings: &DownloadSettings, lang: i18n::Lang) -> bool {
        settings.limit_bandwidth && self.before == settings.limit_kbps
            && self.unit == DownloadRateUnit::for_bits(settings.show_bits) && self.lang == lang
    }

    fn current(&self, settings: &DownloadSettings, lang: i18n::Lang, frame: u64) -> bool {
        self.same_setting(settings, lang) && (self.frame..=self.frame.saturating_add(1)).contains(&frame)
    }

    fn selection(&self, settings: &DownloadSettings, lang: i18n::Lang,
        confirmed: bool, cancelled: bool) -> Option<u32> {
        if !confirmed || cancelled || !self.same_setting(settings, lang) { return None; }
        self.unit.parse(&self.text, self.lang).filter(|&after| after != self.before)
    }
}

fn desktop_cap_editor(ui: &mut Ui, id: egui::Id, settings: &DownloadSettings) -> Option<DesktopCapDraft> {
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let lang = i18n::language();
    let mut draft = ctx.data(|data| data.get_temp::<DesktopCapDraft>(id))
        .filter(|draft| draft.current(settings, lang, frame))
        .unwrap_or_else(|| DesktopCapDraft::new(settings, lang, frame));
    draft.frame = frame;
    let editing_id = id.with((draft.before, draft.unit.label(), rate_decimal_separator(lang)));
    let mut cancelled = ui.input(|input| !input.focused || input.key_pressed(egui::Key::Escape));
    let mut confirmed = false;
    ui.horizontal_wrapped(|ui| {
        let mut proposed = draft.unit.parse(&draft.text, lang).unwrap_or(draft.before);
        if ui.add(egui::Slider::new(&mut proposed, MIN_LIMIT_KBPS..=MAX_LIMIT_KBPS)
            .logarithmic(true).show_value(false)).changed()
        {
            draft.text = draft.unit.decimal(proposed, lang);
        }
        let damaged_event = ui.input(|input| input.events.iter().any(|event|
            matches!(event, egui::Event::Text(s) | egui::Event::Paste(s) if !cap_input_is_bounded(s))));
        let had_focus = ui.memory(|memory| memory.has_focus(editing_id));
        let field = ui.add(egui::TextEdit::singleline(&mut draft.text).id(editing_id).desired_width(100.0));
        if !cap_input_is_bounded(&draft.text) || (damaged_event && (had_focus || field.has_focus() || field.changed())) {
            // Do not turn an overlong/multiline paste into a clipped cap.
            draft.text.clear();
        }
        ui.label(draft.unit.label());
        confirmed = ui.add_enabled(draft.selection(settings, lang, true, false).is_some(),
            egui::Button::new(t!("Confirm"))).clicked();
        cancelled |= ui.add_enabled(draft.text != draft.unit.decimal(draft.before, lang),
            egui::Button::new(t!("Cancel"))).clicked();
    });
    ui.label(format!("{}: {}", t!("Speed limit"), draft.unit.display(settings.limit_kbps, lang)));
    if cancelled {
        ctx.data_mut(|data| data.remove::<DesktopCapDraft>(id));
        ctx.request_repaint();
        return None;
    }
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return None; }
    if confirmed { return Some(draft); }
    ctx.data_mut(|data| data.insert_temp(id, draft));
    None
}

#[cfg(test)]
mod desktop_cap_tests {
    use super::*;

    #[test]
    fn w52_m26w_desktop_preview_cancel_and_unit_switch_do_not_publish_limits() {
        let en = i18n::Lang::English;
        let mut settings = DownloadSettings { limit_bandwidth: true, limit_kbps: 712, ..Default::default() };
        let worker = settings.effective_limits();
        let mut draft = DesktopCapDraft::new(&settings, en, 10);
        draft.text = "1001".into();
        let measured = formatted_network_rate(125_000, settings.show_bits);
        assert_eq!(draft.selection(&settings, en, false, false), None);
        assert_eq!(draft.selection(&settings, en, true, true), None);
        assert_eq!(settings.effective_limits(), worker);
        assert_eq!(formatted_network_rate(125_000, settings.show_bits), measured);
        settings.show_bits = true;
        assert_eq!(formatted_network_rate(125_000, settings.show_bits), "1.0 Mbps");
        assert_eq!(settings.effective_limits(), worker);
        assert_eq!(draft.selection(&settings, en, true, false), None);
        let bits = DesktopCapDraft::new(&settings, en, 11);
        assert_eq!(bits.text, "5832.704");
        settings.limit_bandwidth = false;
        assert_eq!(settings.effective_limits().0, 0);
        assert_eq!(bits.selection(&settings, en, true, false), None);
        settings.limit_bandwidth = true;
        assert_eq!(settings.effective_limits(), worker);
        settings.show_bits = false;
        let mut current = DesktopCapDraft::new(&settings, en, 12);
        assert_eq!(current.text, "729.088");
        current.text = "1001".into();
        settings.limit_kbps = current.selection(&settings, en, true, false).unwrap();
        assert_eq!(settings.effective_limits().0, 977);
        assert_eq!(current.selection(&settings, en, true, false), None);
    }

    #[test]
    fn w52_m26w_desktop_boundary_and_discontinuous_visit_reject_old_drafts() {
        let en = i18n::Lang::English;
        let settings = DownloadSettings { limit_bandwidth: true, limit_kbps: 712,
            show_bits: true, ..Default::default() };
        let mut draft = DesktopCapDraft::new(&settings, en, 20);
        for invalid in ["", " ", "99999999999999", "819200.001", "2097.151", "5832.704
9000"] {
            draft.text = invalid.into();
            assert_eq!(draft.selection(&settings, en, true, false), None, "{invalid:?}");
        }
        draft.text = "819200".into();
        assert_eq!(draft.selection(&settings, en, true, false), Some(MAX_LIMIT_KBPS));
        assert!(draft.current(&settings, en, 21));
        assert!(!draft.current(&settings, en, 22));
        assert!(!draft.current(&settings, i18n::Lang::French, 21));
    }
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            region: "auto".into(),
            limit_bandwidth: false,
            limit_kbps: 10_000,
            while_playing: false,
            schedule: false,
            schedule_from: 1,
            schedule_to: 7,
            show_bits: false,
            connections: 16,
        }
    }
}

#[derive(Default)]
struct PageListCache {
    fingerprint: Option<u64>,
    queue_idx: Vec<usize>,
    recent_idx: Vec<usize>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use client::ReconnectSweep;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CapsuleWorker {
    pub owner: model::SteamId,
    pub app: model::AppId,
    pub job: u64,
}

// The pure presentation phase is shared with the standalone painter.
pub(crate) use crate::bigpicture::steam_ui::chrome::CapsulePhase;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapsuleTransfer {
    pub worker: CapsuleWorker,
    pub phase: CapsulePhase,
    pub amount: Option<(u64, u64)>,
    network_rate: Option<CapsuleNetworkRate>,
    // Only the exact retired, bounded failure witness carries a deadline.
    // A persistent live Failed phase has no polling or expiry contract.
    failure_expires_at: Option<std::time::Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CapsuleNetworkRate {
    worker: CapsuleWorker,
    login_epoch: u64,
    recorded_at: std::time::Instant,
    bytes_per_sec: u64,
    show_bits: bool,
}

const NATIVE_RATE_FRESHNESS: std::time::Duration = std::time::Duration::from_secs(2);

fn formatted_network_rate(bytes_per_sec: u64, show_bits: bool) -> String {
    if let Some(label) = download_rate::slow_wire_rate(bytes_per_sec, show_bits, i18n::language()) {
        label
    } else if show_bits {
        format!("{} Mbps", ui::decimal_one(bytes_per_sec as f64 * 8.0 / 1_000_000.0))
    } else {
        format!("{}/s", ui::bytes(bytes_per_sec))
    }
}

impl CapsuleTransfer {
    /// Absolute expiry attached to this exact owner/worker failure receipt.
    /// A draw that races the deadline still needs one final removal frame;
    /// a newly queried live Failed capsule has no deadline.
    pub(crate) fn current_failure_remaining(self, owner: model::SteamId,
        now: std::time::Instant) -> Option<std::time::Duration> {
        if self.worker.owner != owner || self.phase != CapsulePhase::Failed { return None; }
        self.failure_expires_at.map(|expiry| expiry.saturating_duration_since(now))
    }

    /// A presentation-only scalar receipt from the same worker's fresh
    /// graph sample. Check the current login and age again at presentation;
    /// the render never moves the sample clock, queries I/O or admits a job.
    pub(crate) fn current_network_rate(self, owner: model::SteamId, login_epoch: u64,
        now: std::time::Instant) -> Option<(String, std::time::Duration)> {
        let rate = self.network_rate?;
        if self.phase != CapsulePhase::Network || self.worker != rate.worker
            || self.worker.owner != owner || rate.login_epoch != login_epoch
            || login_epoch == 0 || rate.bytes_per_sec == 0
        {
            return None;
        }
        let age = now.checked_duration_since(rate.recorded_at)?;
        let remaining = NATIVE_RATE_FRESHNESS.checked_sub(age)?;
        // Retain the configured bit/byte convention, but don't show a
        // positive wire measurement rounded to 0.0 Mbps as a zero rate.
        let text = formatted_network_rate(rate.bytes_per_sec, rate.show_bits);
        Some((text, remaining))
    }

    /// A link to this job is not a Pause/Retry/Resume command. Idle and
    /// non-active statuses may be painted, but must never register a click.
    pub(crate) fn focus_target(self) -> Option<CapsuleWorker> {
        match self.phase {
            CapsulePhase::Paused | CapsulePhase::Failed | CapsulePhase::Offline | CapsulePhase::Finishing => None,
            _ => Some(self.worker),
        }
    }
}

/// Scope for the consumer's current native queue. Worker presence and a
/// matching worker sample are deliberately two independent facts.
#[derive(Clone, Debug)]
pub(crate) struct NativeQueueFrame {
    pub worker: Option<(model::AppId, u64)>,
    pub current: Option<NativeTransfer>,
    pub upcoming: Vec<model::AppId>,
    pub queue_published: bool,
    pub catalog_ready: bool,
    pub last_result: Option<NativeTransferResult>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeTransfer {
    pub owner: model::SteamId,
    pub login_epoch: u64,
    pub app: model::AppId,
    pub job: u64,
    pub metrics: client::download::TransferReadback,
    pub cancellable: bool,
    pub pausable: bool,
    pub resumable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeTransferOutcome { Completed, Cancelled, Failed }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeTransferResult {
    pub owner: model::SteamId,
    pub login_epoch: u64,
    pub app: model::AppId,
    pub job: u64,
    pub outcome: NativeTransferOutcome,
}

impl NativeTransferResult {
    /// A terminal receipt is not itself a retained terminal row. Require
    /// the current record to agree with the typed actor outcome.
    pub(crate) fn matches_terminal(self, d: &model::DownloadStatus) -> bool {
        use model::DownloadPhase as Phase;
        self.app != 0 && self.job != 0 && d.app_id == self.app && match self.outcome {
            NativeTransferOutcome::Completed => d.phase == Phase::Done && d.error.is_none(),
            NativeTransferOutcome::Failed => d.phase == Phase::Failed && d.error.is_some(),
            NativeTransferOutcome::Cancelled => d.phase == Phase::Failed
                && d.error.as_deref().is_some_and(cancelled_result),
        }
    }
}



/// Historical, observed counters only. This has no rate, ETA, command
/// eligibility, file-survival or resumability claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeCancelledAmount {
    pub done: u64,
    pub total: Option<u64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NativeObservedCancelProgress {
    network: Option<NativeCancelledAmount>,
    disk: Option<NativeCancelledAmount>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeCancelledObservation {
    pub receipt: NativeTransferResult,
    pub network: Option<NativeCancelledAmount>,
    pub disk: Option<NativeCancelledAmount>,
}

impl NativeCancelledObservation {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn current_for(self, state: &client::State, worker: Option<(model::AppId,u64)>) -> bool {
        let r = self.receipt;
        native_queue_scope(state) == Some((r.owner,r.login_epoch))
            && r.app != 0 && r.job != 0 && r.outcome == NativeTransferOutcome::Cancelled
            && !state.download_queue.contains(&r.app) && !state.download_held(r.app)
            && !worker.is_some_and(|(app,job)| app==r.app && job!=r.job)
            // Cancellation normally removes this row altogether. A later
            // independent Verify or contradictory live/result row retires it.
            && state.downloads.get(&r.app).is_none_or(|d| r.matches_terminal(d))
    }

    pub(crate) fn label(self) -> String {
        use i18n::Lang;
        let mut text = t!("Download canceled.").to_owned();
        if self.network.is_none() && self.disk.is_none() { return text; }
        // The words concern past observation, not bytes still on the drive.
        let observed = match i18n::language() {
            Lang::SimplifiedChinese => "取消前的观测进度",
            Lang::French => "Progression observée avant l’annulation",
            Lang::Spanish => "Progreso observado antes de cancelar",
            Lang::Russian => "Прогресс, наблюдавшийся до отмены",
            _ => "Progress observed before cancellation",
        };
        text.push_str(&format!("\n{observed}"));
        for (axis, amount) in [(t!("Network"),self.network),(t!("Disk"),self.disk)] {
            if let Some(amount) = amount {
                let done = ui::bytes(amount.done);
                let count = amount.total.map_or_else(|| format!("{done} · {}", t!("Total unknown")), |total| {
                    let finished = ui::bytes(total);
                    if amount.done < total && done == finished {
                        format!("{} / {} {}",amount.done,total,t!("B"))
                    } else {
                        format!("{done} / {finished}")
                    }
                });
                text.push_str(&format!("\n{axis} {count}"));
            }
        }
        text
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeCancelledAmount {
    fn from_observed(amount: client::download::TransferAmount, raw_total: u64) -> Option<Self> {
        // The producer qualifies the denominator. An unknown denominator can
        // carry a real nonzero measured numerator; a contradictory positive
        // denominator or the uninitialized (0,0) pair proves no new amount.
        let total = amount.total;
        (total.is_some() || (raw_total==0 && amount.done>0))
            .then_some(Self { done:amount.done, total })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_upcoming(
    queue: &[model::AppId], worker: Option<model::AppId>,
    held: impl Fn(model::AppId) -> bool,
) -> Vec<model::AppId> {
    // The actor, not title, AppID or UI sort order, supplies the schedule.
    let mut seen = std::collections::BTreeSet::new();
    queue.iter().copied().filter(|&id| id != 0 && worker != Some(id)
        && !held(id) && seen.insert(id)).collect()
}

/// A one-second slot comes from an accepted Download event (or a confirmed
/// pause transition), not from the renderer's frame clock. Missing seconds
/// remain missing, including while no page is open. The local monotonic
/// receipt time does not claim to be Steam's server sample timestamp.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(crate) struct NativeThroughputHistory {
    local_clock: Option<std::time::Instant>,
    origin: Option<std::time::Instant>,
    samples: std::collections::VecDeque<ThroughputBucket>,
    peak: Option<u64>,
    current: Option<(std::time::Instant, u64, u64)>,
    last_link_boundary: Option<std::time::Instant>,
    last_pause_boundary: Option<std::time::Instant>,
    break_before_next: bool,
    paused: bool,
    producer: ProducerRateWindow,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
struct ThroughputBucket {
    second: u64,
    net: u64,
    disk: u64,
    break_before: bool,
}

pub(crate) const NATIVE_THROUGHPUT_SLOTS: usize = 120;

/// An owned, bounded frame projection. Drawing and inspecting a download
/// should not allocate three Vecs or retain mutable worker state per frame.
#[derive(Clone, Debug)]
pub(crate) struct ThroughputSlots<T> {
    data: [T; NATIVE_THROUGHPUT_SLOTS],
    len: usize,
}

impl<T: Copy + Default> Default for ThroughputSlots<T> {
    fn default() -> Self {
        Self { data: [T::default(); NATIVE_THROUGHPUT_SLOTS], len: 0 }
    }
}

impl<T> ThroughputSlots<T> {
    pub(crate) fn as_slice(&self) -> &[T] { &self.data[..self.len] }
}

impl<T: Copy> ThroughputSlots<T> {
    fn filled(len: usize, value: T) -> Self {
        debug_assert!(len <= NATIVE_THROUGHPUT_SLOTS);
        Self { data: [value; NATIVE_THROUGHPUT_SLOTS], len }
    }
}

impl<T> std::ops::Deref for ThroughputSlots<T> {
    type Target = [T];

    fn deref(&self) -> &Self::Target { self.as_slice() }
}

#[cfg(test)]
impl<T> std::ops::DerefMut for ThroughputSlots<T> {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.data[..self.len] }
}

#[cfg(test)]
impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for ThroughputSlots<T> {
    fn eq(&self, other: &[T; N]) -> bool { self.as_slice() == other.as_slice() }
}

/// Owned display samples and explicit breaks, including a subsecond Link
/// transition between adjacent buckets. A break is not a measured zero.
#[derive(Default)]
pub(crate) struct NativeDiskThroughput {
    pub(crate) values: ThroughputSlots<f64>,
    pub(crate) breaks: ThroughputSlots<bool>,
}

#[cfg(test)]
impl NativeDiskThroughput {
    pub(crate) fn from_slices(values: &[f64], breaks: &[bool]) -> Self {
        assert_eq!(values.len(), breaks.len());
        let mut out = Self {
            values: ThroughputSlots::filled(values.len(), f64::NAN),
            breaks: ThroughputSlots::filled(breaks.len(), false),
        };
        out.values.copy_from_slice(values);
        out.breaks.copy_from_slice(breaks);
        out
    }
}

impl std::ops::Deref for NativeDiskThroughput {
    type Target = [f64];

    fn deref(&self) -> &Self::Target { &self.values }
}

#[derive(Default)]
pub(crate) struct NativeThroughputView {
    pub(crate) net: ThroughputSlots<f64>,
    pub(crate) disk: NativeDiskThroughput,
    pub(crate) peak: Option<u64>,
    pub(crate) rates: Option<(u64, u64)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeThroughputHistory {
    const SLOTS: u64 = NATIVE_THROUGHPUT_SLOTS as u64;

    fn second(origin: std::time::Instant, now: std::time::Instant) -> Option<u64> {
        Some(now.checked_duration_since(origin)?.as_secs_f64().round() as u64)
    }

    // Only a trusted read of this process's clock may start a new era.
    // A separately ordered/late receipt still goes through precedes_latest.
    fn observe_local_clock(&mut self, now: std::time::Instant) {
        let previous = self.local_clock.replace(now);
        if !previous.is_some_and(|old| now < old) {
            return;
        }
        let had_window = self.current.is_some() || self.producer.latest.is_some()
            || self.producer.invalidated;
        *self = Self {
            local_clock: Some(now),
            paused: self.paused,
            // Retire both the observed rates and the producer's moving
            // average. Time catching up cannot confirm the old rates again.
            producer: ProducerRateWindow { invalidated: had_window, ..Default::default() },
            ..Default::default()
        };
    }

    fn precedes_latest(&self, now: std::time::Instant) -> bool {
        self.last_link_boundary.is_some_and(|boundary| now < boundary)
            || self.last_pause_boundary.is_some_and(|boundary| now < boundary)
            || self.current.is_some_and(|(old, _, _)| now < old)
    }

    fn begin_resume(&mut self, now: std::time::Instant) {
        // Paused RE-8 can still show the same worker's genuine older history.
        // Resuming starts a new graph and peak interval, even for that worker.
        // The policy transition itself does not certify any new I/O.
        self.origin = None;
        self.samples.clear();
        self.peak = None;
        self.current = None;
        self.last_pause_boundary = Some(now);
        self.break_before_next = false;
        self.paused = false;
    }

    pub(crate) fn record(&mut self, now: std::time::Instant, rates: (u64, u64), paused: bool) {
        if self.precedes_latest(now) { return; }
        // A raw Download tick may be the first proof of resume; an intervening
        // Held publication is not guaranteed, including within the same frame.
        if self.paused && !paused {
            self.begin_resume(now);
        } else if paused && !self.paused {
            self.last_pause_boundary = Some(now);
        }
        let origin = *self.origin.get_or_insert(now);
        let Some(second) = Self::second(origin, now) else { return };
        if self.samples.back().is_some_and(|old| second < old.second) { return; }
        let (net, disk) = if paused { (0, 0) } else { rates };
        self.paused = paused;
        self.current = Some((now, net, disk));
        if !paused {
            self.peak = Some(self.peak.map_or(net, |old| old.max(net)));
        }
        let mut break_before = std::mem::take(&mut self.break_before_next);
        let (mut bucket_net, mut bucket_disk) = (net, disk);
        if self.samples.back().is_some_and(|old| old.second == second) {
            let old = self.samples.pop_back().expect("matching bucket");
            // Preserve the observed maximum of each axis, not a synthesized
            // pair for the live rates above. A pause zeroes its tail, and
            // a new segment must not fold in any pre-boundary value.
            if !paused && !break_before {
                bucket_net = bucket_net.max(old.net);
                bucket_disk = bucket_disk.max(old.disk);
            }
            break_before |= old.break_before;
        }
        self.samples.push_back(ThroughputBucket {
            second, net: bucket_net, disk: bucket_disk, break_before,
        });
        let oldest = second.saturating_sub(Self::SLOTS - 1);
        while self.samples.front().is_some_and(|bucket| bucket.second < oldest) {
            self.samples.pop_front();
        }
    }

    fn record_status(&mut self, now: std::time::Instant, d: &model::DownloadStatus,
        rates: (u64, u64), paused: bool) {
        if self.precedes_latest(now) { return; }
        if paused {
            self.producer.invalidate();
            self.record(now, (0, 0), true);
            return;
        }
        if self.paused {
            self.begin_resume(now);
        }
        match self.producer.observe(now, d) {
            RateAdmission::Ready => self.record(now, rates, false),
            RateAdmission::NewInterval => self.begin_resume(now),
            RateAdmission::ReceiptGap => {
                // No counter, phase or ownership boundary was observed.
                // Keep the measured history; don't connect across the gap
                // or publish rates while the producer window re-primes.
                self.current = None;
                self.break_before_next = true;
            }
            RateAdmission::Awaiting | RateAdmission::Reject => {}
        }
    }

    fn link_boundary(&mut self, now: std::time::Instant) {
        if self.precedes_latest(now) { return; }
        // Keep only history that the already-admitted worker actually
        // produced. Neither the event itself nor its cached status is a tick.
        self.last_link_boundary = Some(now);
        self.producer.invalidate();
        self.current = None;
        self.break_before_next = true;
    }

    /// The actor may publish a held pause before the ticker's paused bit.
    /// Keep aged, same-worker samples while paused, not as the next interval.
    fn pause_boundary(&mut self, now: std::time::Instant, paused: bool) {
        if paused == self.paused || self.precedes_latest(now) { return; }
        self.producer.invalidate();
        if paused { self.record(now, (0, 0), true); }
        else { self.begin_resume(now); }
    }

    fn fresh_sample(&self, now: std::time::Instant) -> Option<(std::time::Instant, u64, u64)> {
        // Real native events are published about twice a second. Four
        // missed nominal ticks do not renew the last instantaneous rate.
        if self.local_clock.is_some_and(|old| now < old) { return None; }
        self.current.filter(|(at, _, _)| !self.paused &&
            now.checked_duration_since(*at).is_some_and(|dt| dt <= NATIVE_RATE_FRESHNESS))
    }

    pub(crate) fn view(&self, now: std::time::Instant, paused: bool) -> NativeThroughputView {
        if self.local_clock.is_some_and(|old| now < old) {
            return NativeThroughputView::default();
        }
        if self.paused && !paused {
            // A newer UI snapshot cannot turn the paused timeline into a
            // resumed one before either admitted source crosses the boundary.
            return NativeThroughputView::default();
        }
        let rates = if paused {
            Some((0, 0)) // current worker's explicitly observed policy
        } else {
            self.fresh_sample(now).map(|(_, net, disk)| (net, disk))
        };
        let mut view = NativeThroughputView { peak: self.peak, rates, ..Default::default() };
        let Some(second) = self.origin.and_then(|origin| Self::second(origin, now)) else { return view };
        let oldest = second.saturating_sub(Self::SLOTS - 1);
        let Some(first) = self.samples.iter().find(|bucket|
            bucket.second >= oldest && bucket.second <= second)
            .map(|bucket| bucket.second) else { return view };
        let count = (second - first + 1) as usize;
        view.net = ThroughputSlots::filled(count, f64::NAN);
        view.disk.values = ThroughputSlots::filled(count, f64::NAN);
        view.disk.breaks = ThroughputSlots::filled(count, false);
        for &bucket in &self.samples {
            if bucket.second >= first && bucket.second <= second {
                let slot = (bucket.second - first) as usize;
                view.net.data[slot] = bucket.net as f64;
                view.disk.values.data[slot] = bucket.disk as f64;
                view.disk.breaks.data[slot] = bucket.break_before;
            }
        }
        view
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct CapsuleEvidence {
    scope: Option<(model::SteamId, u64)>,
    queue_scope: Option<(model::SteamId, u64)>,
    // The latest worker receipt fences trailing ticks. Other apps' retained
    // terminal rows have independent current-session receipts.
    result: Option<NativeTransferResult>,
    retained_results: std::collections::BTreeMap<model::AppId, NativeTransferResult>,
    cancel_progress: NativeObservedCancelProgress,
    cancelled_observed: std::collections::VecDeque<NativeCancelledObservation>,
    announced: Option<CapsuleWorker>,
    sampled: Option<CapsuleWorker>,
    graph: NativeThroughputHistory,
    failure: Option<(CapsuleWorker, std::time::Instant)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl CapsuleEvidence {
    fn set_scope(&mut self, scope: (model::SteamId, u64)) {
        if self.scope != Some(scope) {
            *self = Self { scope: Some(scope), queue_scope: self.queue_scope.filter(|&old| old == scope),
                ..Self::default() };
        }
    }

    fn on_link(&mut self, now: std::time::Instant, link: client::Link) {
        self.failure = None;
        self.graph.link_boundary(now);
        // An online return must certify a new tick for the same worker,
        // not reopen the hero or its controls on a cached status.
        if link == client::Link::Online { self.sampled = None; }
    }

    fn observe_result(
        &mut self, worker: CapsuleWorker, outcome: NativeTransferOutcome,
    ) {
        let Some((owner, login_epoch)) = self.scope.filter(|(owner, _)| *owner == worker.owner) else { return };
        if !self.ready(worker) { return; }
        if owner == 0 || login_epoch == 0 || worker.app == 0 || worker.job == 0 { return; }
        let result = NativeTransferResult { owner, login_epoch, app: worker.app, job: worker.job, outcome };
        self.result = Some(result);
        self.retained_results.insert(worker.app, result);
        if outcome == NativeTransferOutcome::Cancelled {
            // Separate from row-backed terminal receipts; an actual cancel
            // deletes the State row before this event is observed.
            const LIMIT: usize = 16;
            self.cancelled_observed.retain(|h| h.receipt.app!=worker.app);
            if self.cancelled_observed.len()>=LIMIT { self.cancelled_observed.pop_front(); }
            self.cancelled_observed.push_back(NativeCancelledObservation {
                receipt:result, network:self.cancel_progress.network, disk:self.cancel_progress.disk,
            });
        }
    }

    fn announce(&mut self, worker: Option<CapsuleWorker>) {
        if self.announced == worker {
            return;
        }
        self.announced = worker;
        self.sampled = None;
        self.cancel_progress=NativeObservedCancelProgress::default();
        self.graph = NativeThroughputHistory::default();
        // A new worker supersedes the short error indication of a retired one.
        if let Some(worker) = worker {
            self.failure = None;
            self.result = None;
            // A newly announced worker supersedes only its own app's result.
            self.retained_results.remove(&worker.app);
            self.cancelled_observed.retain(|h| h.receipt.app!=worker.app);
        }
    }

    fn terminal_still_owned(
        scope: (model::SteamId, u64), state: &client::State,
        worker: Option<CapsuleWorker>, result: NativeTransferResult,
    ) -> bool {
        (result.owner, result.login_epoch) == scope
            && scope.0 != 0 && scope.1 != 0
            && !state.download_queue.contains(&result.app)
            && !state.download_held(result.app)
            && !worker.is_some_and(|w| w.app == result.app
                && (w.owner, w.job) != (result.owner, result.job))
            && state.downloads.get(&result.app).is_some_and(|d| result.matches_terminal(d))
    }

    fn prune_results(&mut self, scope: (model::SteamId, u64), state: &client::State, worker: Option<CapsuleWorker>) {
        if self.scope != Some(scope) { return; }
        // Permanently revoke, rather than just filtering a frame: a later
        // Done-looking cache cannot resurrect an invalidated receipt.
        self.retained_results.retain(|_, result| Self::terminal_still_owned(scope, state, worker, *result));
        let active=worker.map(|w|(w.app,w.job));
        self.cancelled_observed.retain(|h| h.current_for(state,active));
        if let Some(w)=worker && (state.download_queue.contains(&w.app) || state.download_held(w.app)
            || state.downloads.get(&w.app).is_some_and(|d| d.verifying())) {
            self.cancel_progress=NativeObservedCancelProgress::default();
        }
    }

    fn retained_result(&self, scope: (model::SteamId, u64), state: &client::State,
        worker: Option<CapsuleWorker>, app: model::AppId) -> Option<NativeTransferResult> {
        if self.scope != Some(scope) { return None; }
        self.retained_results.get(&app).copied()
            .filter(|r| Self::terminal_still_owned(scope, state, worker, *r))
    }

    fn sample(&mut self, d: &model::DownloadStatus) {
        use model::DownloadPhase::*;
        let Some(worker) = self.announced.filter(|w| w.app == d.app_id) else { return };
        // Once the actor's terminal receipt was observed, no following tick
        // from that worker can resurrect progress, even before Held updates.
        if self.result.is_some_and(|r| (r.owner, r.app, r.job) == (worker.owner, worker.app, worker.job)) {
            return;
        }
        match d.phase {
            Preparing | Checking | Downloading | Finishing if d.error.is_none() => {
                self.sampled = Some(worker);
            }
            // A verify tick is independent of the install worker. Do not
            // certify it, or the old sample previously held under that AppID.
            Verifying | Queued => {
                self.sampled = None;
                self.cancel_progress=NativeObservedCancelProgress::default();
                self.graph = NativeThroughputHistory::default();
            }
            _ => {}
        }
    }



    // Exact transfer-event reducer used after State has accepted the event and
    // the actor publication supplies current worker identity. The synthetic
    // replay supplies a typed worker explicitly, never an old same-App tick.
    fn observe_transfer_event(&mut self,event:&client::Event,state:&client::State,
        scope:(model::SteamId,u64),worker:Option<CapsuleWorker>,
        pause:Option<client::download::TransferPause>,now:std::time::Instant) {
        use client::Event;
        self.prune_results(scope,state,worker);
        if self.scope!=Some(scope) || self.announced!=worker {return;}
        match event {
            Event::Download(d) if worker.is_some() => {
                self.sample(d);
                if scope.1 != 0
                    && let Some(w) = worker.filter(|w| self.ready(*w) && w.app == d.app_id)
                    && !state.download_held(w.app) && !state.download_queue.contains(&w.app)
                    && d.error.is_none()
                    && matches!(d.phase, model::DownloadPhase::Preparing | model::DownloadPhase::Checking
                        | model::DownloadPhase::Downloading | model::DownloadPhase::Finishing)
                    && let Some(current)=state.downloads.get(&w.app)
                {
                    let event_metrics=client::download::transfer_readback(d,state.online(),pause);
                    let live=client::download::transfer_readback(current,state.online(),pause);
                    if current.app_id==w.app && current.install_dir==d.install_dir && live==event_metrics {
                        self.observe_cancel_progress(w,current,live);
                        self.graph.record_status(now,current,(live.network_bps,live.disk_bps),
                            matches!(live.phase,client::download::TransferActivity::Paused(_)));
                    }
                }
            }
            Event::DownloadFinished{app_id,result,..} => {
                if let Some(w)=worker.filter(|w|w.app==*app_id) {
                    let outcome=match result {
                        Ok(_)=>NativeTransferOutcome::Completed,
                        Err(client::DownloadFinishError::Cancelled)=>NativeTransferOutcome::Cancelled,
                        Err(client::DownloadFinishError::Failed(_))=>NativeTransferOutcome::Failed,
                    };
                    self.observe_result(w,outcome);
                    self.terminal(*app_id,outcome==NativeTransferOutcome::Failed,now);
                    self.prune_results(scope,state,worker);
                }
            }
            _=>{}
        }
    }


    /// Called only from the real, admitted event/live equality branch, using
    /// the same worker identity as graph.record_status. Observe each axis
    /// independently; do not inject the other axis or pair new bytes with an
    /// obsolete denominator when a producer no longer qualifies one.
    fn observe_cancel_progress(&mut self, worker: CapsuleWorker, status: &model::DownloadStatus,
        metrics: client::download::TransferReadback) {
        if !self.ready(worker) || self.scope.is_none_or(|(owner,epoch)| owner!=worker.owner || epoch==0)
            || worker.app!=status.app_id || status.error.is_some()
            || status.phase!=model::DownloadPhase::Downloading {
            return;
        }
        if let Some(network)=NativeCancelledAmount::from_observed(metrics.network,status.download_total) {
            self.cancel_progress.network=Some(network);
        }
        if let Some(disk)=NativeCancelledAmount::from_observed(metrics.disk,status.disk_total) {
            self.cancel_progress.disk=Some(disk);
        }
    }


    fn queue_frame(&self,state:&client::State,scope:(model::SteamId,u64),
        native:Option<CapsuleWorker>,pause:Option<client::download::TransferPause>,
        catalog_ready:bool)->Option<NativeQueueFrame> {
        if self.scope!=Some(scope) {return None;}
        let worker=native.map(|w|(w.app,w.job));
        let current=native.filter(|w|self.ready(*w)).and_then(|w|{
            if state.download_held(w.app) || state.download_queue.contains(&w.app) {return None;}
            let d=state.downloads.get(&w.app).filter(|d|d.app_id==w.app && d.error.is_none()
                && matches!(d.phase,model::DownloadPhase::Preparing | model::DownloadPhase::Checking
                    | model::DownloadPhase::Downloading | model::DownloadPhase::Finishing))?;
            let metrics=client::download::transfer_readback(d,state.online(),pause);
            let controls=transfer_controls(d,worker,true);
            Some(NativeTransfer {owner:scope.0,login_epoch:scope.1,app:w.app,job:w.job,metrics,
                cancellable:controls.can_cancel,pausable:pause.is_none()&&controls.can_pause,
                resumable:controls.can_cancel&&(pause.is_some()||controls.can_resume)})
        });
        let queue_published=self.queue_scope==Some(scope);
        let upcoming=if queue_published {
            native_upcoming(&state.download_queue,native.map(|w|w.app),|id|state.download_held(id))
        } else {Vec::new()};
        let last_result=self.result.and_then(|r|self.retained_result(scope,state,native,r.app));
        Some(NativeQueueFrame {worker,current,upcoming,queue_published,catalog_ready,last_result})
    }


    fn cancelled_history(&self, scope: (model::SteamId, u64), state: &client::State,
        worker: Option<CapsuleWorker>) -> Vec<NativeCancelledObservation> {
        if self.scope!=Some(scope) { return Vec::new(); }
        let worker=worker.map(|w|(w.app,w.job));
        self.cancelled_observed.iter().rev().copied().filter(|h|h.current_for(state,worker)).collect()
    }

    fn ready(&self, worker: CapsuleWorker) -> bool {
        self.announced == Some(worker) && self.sampled == Some(worker)
    }

    fn terminal(&mut self, id: model::AppId, failed: bool, now: std::time::Instant) {
        if let Some(worker) = self.announced.filter(|w| w.app == id) {
            self.failure = (failed && self.ready(worker)).then_some((worker, now));
            self.sampled = None;
            self.cancel_progress=NativeObservedCancelProgress::default();
            self.graph = NativeThroughputHistory::default();
        }
    }

    /// Project only the announced worker's accepted live sample. The rate
    /// keeps its separate freshness check even when the wire size is unknown.
    fn project_live_capsule(
        &self, scope: (model::SteamId, u64), worker: CapsuleWorker,
        d: &model::DownloadStatus, online: bool,
        pause: Option<client::download::TransferPause>, now: std::time::Instant,
        show_bits: bool,
    ) -> Option<CapsuleTransfer> {
        if self.scope != Some(scope) || !self.ready(worker) { return None; }
        let mut capsule = capsule_sample(worker, d, online, pause.is_some())?;
        if capsule.phase == CapsulePhase::Network {
            let metrics = client::download::transfer_readback(d, online, pause);
            capsule.network_rate = self.network_rate(scope, &capsule, metrics, now, show_bits);
        }
        Some(capsule)
    }

    fn network_rate(&self, scope: (model::SteamId, u64), capsule: &CapsuleTransfer,
        metrics: client::download::TransferReadback, now: std::time::Instant,
        show_bits: bool) -> Option<CapsuleNetworkRate> {
        use client::download::TransferActivity;
        let worker = capsule.worker;
        if scope.0 == 0 || scope.1 == 0 || scope.0 != worker.owner
            || worker.app == 0 || worker.job == 0
            || self.scope != Some(scope) || !self.ready(worker)
            || capsule.phase != CapsulePhase::Network || metrics.phase != TransferActivity::Downloading
            || metrics.network_bps == 0
        {
            return None;
        }
        let (recorded_at, net, disk) = self.graph.fresh_sample(now)?;
        // Same exact equality as the existing graph projection, including
        // disk. No Vec allocation or sample mutation on the chrome path.
        (net == metrics.network_bps && disk == metrics.disk_bps).then_some(CapsuleNetworkRate {
            worker, login_epoch: scope.1, recorded_at, bytes_per_sec: net, show_bits,
        })
    }

    fn recent_failure(&self, owner: model::SteamId, online: bool, now: std::time::Instant) -> Option<CapsuleTransfer> {
        let (worker, recorded) = self.failure?;
        (worker.owner == owner && online
            && now.saturating_duration_since(recorded) < std::time::Duration::from_secs(4))
            .then_some(CapsuleTransfer { worker, phase: CapsulePhase::Failed, amount: None, network_rate: None,
                failure_expires_at: recorded.checked_add(std::time::Duration::from_secs(4)) })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn capsule_sample(
    worker: CapsuleWorker, d: &model::DownloadStatus, online: bool, paused: bool,
) -> Option<CapsuleTransfer> {
    use model::DownloadPhase as Phase;
    if worker.app != d.app_id || matches!(d.phase, Phase::Queued | Phase::Verifying | Phase::Done) {
        return None;
    }
    let remaining = |done, total| (total > 0 && done < total).then_some((done, total));
    let (phase, amount) = if d.phase == Phase::Failed {
        (CapsulePhase::Failed, None)
    } else if d.error.is_some() {
        return None;
    } else if d.phase == Phase::Finishing {
        // Shared readback gives publication precedence over residual pause
        // bits and link loss. No rate, amount or action.
        (CapsulePhase::Finishing, None)
    } else if paused || d.paused {
        (CapsulePhase::Paused, None)
    } else if !online {
        (CapsulePhase::Offline, None)
    } else {
        match d.phase {
            Phase::Preparing => (CapsulePhase::Preparing, None),
            // While checking, the planner has not finalized either total.
            Phase::Checking => (CapsulePhase::Checking, None),
            Phase::Finishing => unreachable!("finishing handled above"),
            Phase::Downloading => {
                let net = remaining(d.downloaded, d.download_total);
                let disk = remaining(d.disk_done, d.disk_total);
                if net.is_some() {
                    (CapsulePhase::Network, net)
                } else if d.download_total == 0 && d.downloaded > 0
                    && client::download::transfer_readback(d, online, None).phase
                        == client::download::TransferActivity::Downloading
                {
                    // An accepted tick proves wire activity, not a denominator.
                    // Do not substitute disk progress, a synthetic percentage or ETA.
                    (CapsulePhase::Network, None)
                } else if (d.download_total != 0 && d.downloaded == d.download_total
                    || d.download_total == 0 && d.downloaded == 0)
                    && (disk.is_some() || (d.disk_total == 0 && d.disk_speed > 0))
                {
                    (CapsulePhase::Disk, disk)
                } else {
                    // Never turn an unknown / inconsistent / nonterminal
                    // fully consumed denominator into 0% or 100%.
                    (CapsulePhase::Unknown, None)
                }
            }
            _ => unreachable!("non-worker phase was rejected above"),
        }
    };
    Some(CapsuleTransfer { worker, phase, amount, network_rate: None, failure_expires_at: None })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_queue_scope(state: &client::State) -> Option<(model::SteamId, u64)> {
    (state.phase == client::state::Phase::LoggedIn && state.steam_id != 0
        && state.launch_epoch != 0 && state.account != "demo")
        .then_some((state.steam_id, state.launch_epoch))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_transfer_pause(state: &client::State, app: model::AppId) -> Option<client::download::TransferPause> {
    use client::download::TransferPause;
    let gaming = state.held.paused_for_game(app);
    let storage = state.held.paused.as_ref().is_some_and(|(id, _)| *id == app);
    match (gaming, storage) {
        (true, false) => Some(TransferPause::Gameplay),
        (false, true) => Some(TransferPause::Storage),
        (true, true) => Some(TransferPause::Unspecified),
        _ => None,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn capsule_worker(state: &client::State) -> Option<CapsuleWorker> {
    native_queue_scope(state)?;
    let (app, job) = state.held.worker()?;
    (app != 0 && job != 0).then_some(CapsuleWorker { owner: state.steam_id, app, job })
}



#[cfg(test)]
fn cancelled_observation_replay() -> (client::State,CapsuleEvidence,NativeQueueFrame,NativeCancelledObservation) {
    use model::{DownloadPhase as Phase, DownloadStatus};
    use client::Event;
    let scope=(7,3);
    let a=CapsuleWorker {owner:7,app:91,job:5};
    let b=CapsuleWorker {owner:7,app:92,job:6};
    let mut state=client::State::default();
    state.apply(&Event::LoggedIn{steam_id:scope.0,account:"synthetic-cancel-observed".into()});
    state.apply(&Event::LaunchEpoch{owner:scope.0,epoch:scope.1});
    state.apply(&Event::Link(client::Link::Online));
    assert_eq!(native_queue_scope(&state),Some(scope));
    let mut e=CapsuleEvidence::default();
    e.set_scope(scope);
    // This is the actual event/live reducer with an explicit synthetic typed
    // worker publication. held::Queue::dispatch/matches_cancel are client-only
    // private actor operations; do not manufacture a live held or Arc.
    state.apply(&Event::DownloadQueue(vec![]));
    e.queue_scope=Some(scope);
    e.announce(Some(a));
    let now=std::time::Instant::now();
    let apply=|e:&mut CapsuleEvidence,state:&mut client::State,w:CapsuleWorker,event:Event| {
        state.apply(&event);
        e.observe_transfer_event(&event,state,scope,Some(w),None,now);
    };
    let sample=|w:CapsuleWorker,n,d| Event::Download(DownloadStatus {
        app_id:w.app,phase:Phase::Downloading,downloaded:n,download_total:256,
        disk_done:d,disk_total:100,speed:0,disk_speed:0,..Default::default()
    });
    apply(&mut e,&mut state,a,sample(a,64,20));
    let active=e.queue_frame(&state,scope,Some(a),None,true).unwrap().current.unwrap();
    assert_eq!((active.app,active.job,active.metrics.network.done),(a.app,a.job,64));
    assert!(active.cancellable);
    let review=DesktopCancelReview::current_with_worker(&state,a.app,CancelRow::Transfer{paused:false},
        10,Some((a.app,a.job)),true).unwrap();
    assert_eq!((review.owner,review.login_epoch,review.id),(scope.0,scope.1,a.app));
    assert!(review_actionable(review.opened,review.last,11));
    assert!(DesktopCancelReview::current_with_worker(&state,a.app,CancelRow::Transfer{paused:false},
        10,Some((b.app,b.job)),true).is_none());
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    assert!(matches!(review.command(),client::Command::CancelReviewedDownload {
        owner:7,app_id:91,expected:client::download::held::CancelTarget::Active {job:5,paused:false},online:true
    }));
    // A mismatched event/state observation is not a new accepted amount.
    e.observe_transfer_event(&sample(a,200,90),&state,scope,Some(a),None,now);
    assert_eq!(e.cancel_progress.network,Some(NativeCancelledAmount{done:64,total:Some(256)}));
    assert_eq!(e.cancel_progress.disk,Some(NativeCancelledAmount{done:20,total:Some(100)}));
    // A real same-worker final ticker sample after the reviewed cancel; no
    // live command is sent. The actor stops/joins it before typed completion
    // (session.rs), then State applies Cancelled and removes the live row.
    apply(&mut e,&mut state,a,sample(a,96,32));
    apply(&mut e,&mut state,a,Event::DownloadFinished{app_id:a.app,notice: None, result:Err(client::DownloadFinishError::Cancelled)});
    assert!(!state.downloads.contains_key(&a.app));
    assert!(e.queue_frame(&state,scope,Some(a),None,true).unwrap().current.is_none());
    assert!(e.retained_result(scope,&state,Some(a),a.app).is_none());
    let history=e.cancelled_history(scope,&state,Some(a));
    assert_eq!(history.len(),1);
    let observation=history[0];
    assert_eq!(observation.receipt,NativeTransferResult {owner:7,login_epoch:3,app:91,job:5,outcome:NativeTransferOutcome::Cancelled});
    assert_eq!(observation.network,Some(NativeCancelledAmount {done:96,total:Some(256)}));
    assert_eq!(observation.disk,Some(NativeCancelledAmount {done:32,total:Some(100)}));
    // Defense only, before reannouncement: actual actor stops the old ticker
    // and matches the terminal Arc. Do not publish an invented unscoped old
    // Event::Download after a same-App A' has been announced.
    let stale=DownloadStatus {app_id:a.app,phase:Phase::Downloading,downloaded:220,download_total:256,..Default::default()};
    e.sample(&stale);
    e.observe_cancel_progress(a,&stale,client::download::transfer_readback(&stale,true,None));
    assert!(!e.ready(a));
    apply(&mut e,&mut state,a,Event::DownloadFinished{app_id:a.app,notice: None, result:Err(client::DownloadFinishError::Cancelled)});
    assert_eq!(e.cancelled_history(scope,&state,Some(a)),vec![observation]);
    e.announce(Some(b));
    apply(&mut e,&mut state,b,sample(b,11,2));
    let frame=e.queue_frame(&state,scope,Some(b),None,true).unwrap();
    let current=frame.current.unwrap();
    assert_eq!((current.app,current.job,current.metrics.network.done,current.metrics.disk.done),(b.app,b.job,11,2));
    assert_eq!(e.cancelled_history(scope,&state,Some(b)),vec![observation]);
    assert!(!state.downloads.contains_key(&a.app));
    (state,e,frame,observation)
}

#[cfg(test)]
#[test]
fn w53_m47r_native_queue_pause_continue_cancel_keeps_only_current_worker_amounts() {
    use client::download::{TransferActivity as Activity, TransferAmount, TransferPause};
    use client::Event;
    use model::{DownloadPhase as Phase, DownloadStatus};

    let scope = (7, 3);
    let a = CapsuleWorker { owner: 7, app: 91, job: 5 };
    let b = CapsuleWorker { owner: 7, app: 92, job: 6 };
    let c = CapsuleWorker { owner: 7, app: 93, job: 7 };
    let mut state = client::State::default();
    state.apply(&Event::LoggedIn { steam_id: scope.0, account: "synthetic-queue-controls".into() });
    state.apply(&Event::LaunchEpoch { owner: scope.0, epoch: scope.1 });
    state.apply(&Event::Link(client::Link::Online));
    assert_eq!(native_queue_scope(&state), Some(scope));
    let mut evidence = CapsuleEvidence::default();
    evidence.set_scope(scope);
    evidence.queue_scope = Some(scope);
    let t0 = std::time::Instant::now();
    let receipt = |e: &mut CapsuleEvidence, state: &mut client::State, w, event: Event, tick| {
        state.apply(&event);
        e.observe_transfer_event(&event, state, scope, Some(w), None,
            t0 + std::time::Duration::from_secs(tick));
    };
    let sample = |w: CapsuleWorker, wire, disk, paused| Event::Download(DownloadStatus {
        app_id: w.app, phase: Phase::Downloading, paused,
        downloaded: wire, download_total: 256, disk_done: disk, disk_total: 100,
        speed: 32, disk_speed: 10, ..Default::default()
    });
    let frame = |e: &CapsuleEvidence, state: &client::State, w, pause| {
        e.queue_frame(state, scope, w, pause, true).unwrap()
    };
    let assert_amounts = |job: NativeTransfer, w: CapsuleWorker, wire, disk| {
        assert_eq!((job.owner, job.login_epoch, job.app, job.job), (scope.0, scope.1, w.app, w.job));
        assert_eq!(job.metrics.network, TransferAmount { done: wire, total: Some(256) });
        assert_eq!(job.metrics.disk, TransferAmount { done: disk, total: Some(100) });
    };

    // An admitted earlier completion stays a separate receipt. No real
    // client or file operation is needed to publish these scoped events.
    evidence.announce(Some(c));
    receipt(&mut evidence, &mut state, c, sample(c, 128, 50, false), 0);
    receipt(&mut evidence, &mut state, c,
        Event::DownloadFinished { app_id: c.app, notice: None, result: Ok("synthetic-success".into()) }, 1);
    assert!(evidence.retained_result(scope, &state, None, c.app)
        .is_some_and(|r| r.outcome == NativeTransferOutcome::Completed));

    state.apply(&Event::DownloadQueue(vec![b.app]));
    evidence.announce(Some(a));
    receipt(&mut evidence, &mut state, a, sample(a, 64, 20, false), 2);
    let running = frame(&evidence, &state, Some(a), None);
    assert_eq!(running.upcoming, vec![b.app]);
    let running = running.current.unwrap();
    assert_amounts(running, a, 64, 20);
    assert_eq!((running.pausable, running.resumable, running.cancellable), (true, false, true));

    // Repeated projections of the same frame do not mutate the queue or
    // optimistically transition the button until a pause is observed.
    for _ in 0..3 {
        let next = frame(&evidence, &state, Some(a), None);
        assert_eq!(next.upcoming, vec![b.app]);
        assert!(next.current.unwrap().pausable);
    }
    receipt(&mut evidence, &mut state, a, sample(a, 64, 20, true), 3);
    let paused = frame(&evidence, &state, Some(a), None);
    assert_eq!(paused.upcoming, vec![b.app]);
    let paused = paused.current.unwrap();
    assert_amounts(paused, a, 64, 20);
    assert_eq!(paused.metrics.phase, Activity::Paused(TransferPause::Unspecified));
    assert_eq!((paused.pausable, paused.resumable, paused.cancellable), (false, true, true));
    assert_eq!((paused.metrics.network_bps, paused.metrics.disk_bps, paused.metrics.eta_seconds),
        (0, 0, None));

    receipt(&mut evidence, &mut state, a, sample(a, 96, 32, false), 4);
    let resumed = frame(&evidence, &state, Some(a), None);
    assert_eq!(resumed.upcoming, vec![b.app]);
    let resumed = resumed.current.unwrap();
    assert_amounts(resumed, a, 96, 32);
    assert_eq!((resumed.metrics.phase, resumed.pausable, resumed.resumable, resumed.cancellable),
        (Activity::Downloading, true, false, true));

    receipt(&mut evidence, &mut state, a,
        Event::DownloadFinished { app_id: a.app, notice: None, result: Err(client::DownloadFinishError::Cancelled) }, 5);
    let cancelled = frame(&evidence, &state, Some(a), None);
    assert!(cancelled.current.is_none());
    assert_eq!(cancelled.upcoming, vec![b.app]);
    assert!(!state.downloads.contains_key(&a.app));
    let history = evidence.cancelled_history(scope, &state, Some(a));
    assert_eq!(history.len(), 1);
    assert_eq!((history[0].receipt.app, history[0].receipt.job), (a.app, a.job));
    assert_eq!(history[0].network, Some(NativeCancelledAmount { done: 96, total: Some(256) }));
    assert_eq!(history[0].disk, Some(NativeCancelledAmount { done: 32, total: Some(100) }));

    // Model the authoritative history-row deletion after the clear action.
    // The UI's next focus is owned by the Steam page, not this projection.
    state.downloads.remove(&c.app);
    state.apply(&Event::DownloadQueue(vec![]));
    evidence.announce(Some(b));
    receipt(&mut evidence, &mut state, b, sample(b, 5, 2, false), 6);
    let successor = frame(&evidence, &state, Some(b), None);
    assert!(successor.upcoming.is_empty());
    assert_amounts(successor.current.unwrap(), b, 5, 2);
    assert!(evidence.retained_result(scope, &state, Some(b), c.app).is_none());
    assert_eq!(evidence.cancelled_history(scope, &state, Some(b)), history);
}

#[cfg(test)]
#[test]
fn m49r_queue_reorder_after_resume_keeps_hold_rate_and_worker_evidence_separate() {
    use client::download::{TransferActivity, TransferPause};
    use client::{DownloadFinishError, Event, Link};
    use model::{DownloadPhase, DownloadStatus};
    use std::time::{Duration, Instant};

    let scope = (7, 3);
    let previous = CapsuleWorker { owner: scope.0, app: 91, job: 5 };
    let next = CapsuleWorker { owner: scope.0, app: 93, job: 6 };
    let original_order = vec![92, next.app, 94];
    let changed_order = vec![next.app, 92, 94];
    let mut state = client::State::default();
    state.apply(&Event::LoggedIn { steam_id: scope.0, account: "synthetic-resume-reorder".into() });
    state.apply(&Event::LaunchEpoch { owner: scope.0, epoch: scope.1 });
    state.apply(&Event::Link(Link::Online));
    state.apply(&Event::DownloadQueue(original_order.clone()));
    assert_eq!(native_queue_scope(&state), Some(scope));

    let mut evidence = CapsuleEvidence::default();
    evidence.set_scope(scope);
    evidence.queue_scope = Some(scope);
    evidence.announce(Some(previous));
    let t0 = Instant::now();
    let at = |tick: u64| t0 + Duration::from_millis(tick * 500);
    let read = |e: &CapsuleEvidence, state: &client::State, worker, pause| {
        e.queue_frame(state, scope, Some(worker), pause, true).unwrap()
    };
    let publish = |e: &mut CapsuleEvidence, state: &mut client::State, worker, event: Event, pause, tick| {
        state.apply(&event);
        e.observe_transfer_event(&event, state, scope, Some(worker), pause, at(tick));
    };
    let status = |app_id, downloaded, disk_done, speed, paused| {
        Event::Download(DownloadStatus {
            app_id, phase: DownloadPhase::Downloading, downloaded, download_total: 256,
            disk_done, disk_total: 100, speed, disk_speed: 0, paused, ..Default::default()
        })
    };

    publish(&mut evidence, &mut state, previous, status(previous.app, 64, 20, 32, false), None, 0);
    assert_eq!(evidence.graph.view(at(0), false).rates, Some((32, 0)));
    let pause = Some(TransferPause::Gameplay);
    evidence.graph.pause_boundary(at(1), true);
    let snapshot = read(&evidence, &state, previous, pause);
    let paused = snapshot.current.unwrap();
    assert_eq!(paused.metrics.phase, TransferActivity::Paused(TransferPause::Gameplay));
    assert_eq!((paused.pausable, paused.resumable, paused.cancellable), (false, true, true));

    publish(&mut evidence, &mut state, previous, status(previous.app, 64, 20, 32, true), pause, 2);
    // The first resumed receipt retains the producer's old 32 B/s window.
    // It certifies the current job and buttons, not new instantaneous rates.
    publish(&mut evidence, &mut state, previous, status(previous.app, 64, 20, 32, false), None, 3);
    let resumed = read(&evidence, &state, previous, None);
    let job = resumed.current.unwrap();
    assert_eq!((job.app, job.job, job.metrics.network.done, job.metrics.disk.done), (previous.app, previous.job, 64, 20));
    assert_eq!((job.pausable, job.resumable, job.cancellable), (true, false, true));
    assert_eq!(evidence.graph.view(at(3), false).rates, None, "old producer window");
    assert_eq!(resumed.upcoming, original_order);

    let movement = QueueMove::Front(1);
    let mut pending = reorder_queue(&resumed.upcoming, movement);
    let proposed = pending.as_ref().unwrap();
    assert_eq!(*proposed, changed_order);
    assert_eq!(checked_move_pair(&resumed.upcoming, proposed, movement), Some((next.app, 92)));
    assert_eq!(reconcile_pending_order(&mut pending, resumed.upcoming), original_order, "before actor publication");
    assert_eq!(pending.as_ref(), Some(&changed_order));
    state.apply(&Event::DownloadQueue(changed_order.clone()));
    let published = read(&evidence, &state, previous, None);
    assert_eq!(reconcile_pending_order(&mut pending, published.upcoming), changed_order);
    assert!(pending.is_none());
    assert_eq!(published.current.unwrap().job, previous.job);

    state.apply(&Event::Link(Link::Offline));
    evidence.on_link(at(4), Link::Offline);
    publish(&mut evidence, &mut state, previous, status(previous.app, 256, 100, 32, false), None, 5);
    let offline = read(&evidence, &state, previous, None);
    let job = offline.current.unwrap();
    assert_eq!(job.metrics.phase, TransferActivity::Offline);
    assert_eq!((job.metrics.network_bps, job.metrics.eta_seconds), (0, None));
    assert!(offline.last_result.is_none(), "byte equality offline is not a terminal receipt");

    publish(&mut evidence, &mut state, previous,
        Event::DownloadFinished { app_id: previous.app, notice: None, result: Err(DownloadFinishError::Cancelled) }, None, 6);
    assert!(read(&evidence, &state, previous, None).last_result.is_none());
    let cancelled = evidence.cancelled_history(scope, &state, Some(previous));
    assert_eq!(cancelled.len(), 1);
    let receipt = cancelled[0].receipt;
    assert_eq!((receipt.app, receipt.job, receipt.outcome),
        (previous.app, previous.job, NativeTransferOutcome::Cancelled));
    state.apply(&Event::Link(Link::Online));
    evidence.on_link(at(7), Link::Online);
    state.apply(&Event::DownloadQueue(vec![92, 94]));
    evidence.announce(Some(next));
    // Even if an old app row is still observable, it belongs neither to the
    // newly announced worker nor to the newly published order.
    publish(&mut evidence, &mut state, next, status(previous.app, 256, 100, 32, false), None, 8);
    let awaiting = read(&evidence, &state, next, None);
    assert_eq!(awaiting.worker, Some((next.app, next.job)));
    assert_eq!(awaiting.upcoming, [92, 94]);
    assert!(awaiting.current.is_none());
    assert!(awaiting.last_result.is_none());

    publish(&mut evidence, &mut state, next, status(next.app, 5, 2, 0, false), None, 9);
    let current = read(&evidence, &state, next, None).current.unwrap();
    assert_eq!((current.app, current.job, current.metrics.network.done, current.metrics.disk.done),
        (next.app, next.job, 5, 2));
    assert_eq!(current.metrics.phase, TransferActivity::Waiting);
    assert_eq!((current.pausable, current.resumable, current.cancellable), (true, false, true));
}

#[cfg(test)]
pub(crate) fn cancelled_observation_readout_fixture()->(client::State,NativeQueueFrame,Vec<NativeCancelledObservation>) {
    let (state,e,frame,_)=cancelled_observation_replay();
    let worker=frame.worker.map(|(app,job)|CapsuleWorker {owner:state.steam_id,app,job});
    let observations=e.cancelled_history((state.steam_id,state.launch_epoch),&state,worker);
    (state,frame,observations)
}

#[cfg(test)]
#[test]
fn downloads_typed_cancel_retains_only_same_worker_observed_progress() {
    use model::{DownloadPhase as Phase,DownloadStatus};
    use client::Event;
    let scope=(7,3);
    let a=CapsuleWorker {owner:7,app:91,job:5};
    let b=CapsuleWorker {owner:7,app:92,job:6};
    let (mut state,mut evidence,_,observed)=cancelled_observation_replay();
    state.apply(&Event::DownloadQueue(vec![a.app]));
    assert!(evidence.cancelled_history(scope,&state,Some(b)).is_empty());
    evidence.prune_results(scope,&state,Some(b));
    state.apply(&Event::DownloadQueue(vec![]));
    assert!(evidence.cancelled_history(scope,&state,Some(b)).is_empty(),"requeue permanently retires history");

    let (mut state,mut evidence,_,_)=cancelled_observation_replay();
    let second=CapsuleWorker {job:9,..a};
    evidence.announce(Some(second));
    assert!(evidence.cancelled_history(scope,&state,Some(second)).is_empty());
    // A genuine new same-App job's current tick must not borrow the old
    // result; then an old *typed worker* terminal is a defensive negative.
    // The real actor rejects that obsolete Arc before emitting an AppID event.
    let new_sample=Event::Download(DownloadStatus{app_id:second.app,phase:Phase::Downloading,
        downloaded:3,download_total:8,..Default::default()});
    state.apply(&new_sample);
    evidence.observe_transfer_event(&new_sample,&state,scope,Some(second),None,std::time::Instant::now());
    assert!(evidence.ready(second));
    evidence.observe_result(a,NativeTransferOutcome::Cancelled);
    assert!(evidence.result.is_none());
    evidence.announce(None);
    assert!(evidence.cancelled_history(scope,&state,None).is_empty());
    state.launch_epoch=4;
    evidence.set_scope((7,4));
    assert!(evidence.cancelled_history((7,4),&state,None).is_empty());

    let (mut state,mut evidence,_,_)=cancelled_observation_replay();
    state.apply(&Event::Download(DownloadStatus {app_id:a.app,phase:Phase::Verifying,..Default::default()}));
    evidence.prune_results(scope,&state,Some(b));
    state.apply(&Event::DownloadFinished{app_id:a.app,notice: None, result:Err(client::DownloadFinishError::Cancelled)});
    assert!(state.downloads[&a.app].verifying());
    assert!(evidence.cancelled_history(scope,&state,Some(b)).is_empty());

    let now=std::time::Instant::now();
    let mut state=client::State::default();
    state.phase=client::state::Phase::LoggedIn;
    state.steam_id=7;
    state.launch_epoch=3;
    state.account="synthetic-cancel-observed".into();
    state.link=client::Link::Online;
    let mut evidence=CapsuleEvidence::default();
    evidence.set_scope(scope);
    let apply=|e:&mut CapsuleEvidence,s:&mut client::State,w:Option<CapsuleWorker>,event:Event|{
        s.apply(&event);
        e.observe_transfer_event(&event,s,scope,w,None,now);
    };
    apply(&mut evidence,&mut state,None,Event::DownloadQueue(vec![a.app]));
    apply(&mut evidence,&mut state,None,Event::DownloadQueue(vec![]));
    assert!(evidence.cancelled_history(scope,&state,None).is_empty());
    evidence.announce(Some(a));
    apply(&mut evidence,&mut state,Some(a),Event::Download(DownloadStatus {
        app_id:a.app,phase:Phase::Downloading,downloaded:64,download_total:256,..Default::default()
    }));
    apply(&mut evidence,&mut state,Some(a),Event::DownloadFinished{app_id:a.app,notice: None, result:Err(client::DownloadFinishError::Failed("cancelled".into()))});
    assert!(evidence.cancelled_history(scope,&state,Some(a)).is_empty());
    assert_eq!(evidence.retained_result(scope,&state,Some(a),a.app).unwrap().outcome,NativeTransferOutcome::Failed);

    // Each axis keeps only its latest independently qualified value. A final
    // zero/unusable network denominator cannot erase the last valid network
    // measurement or donate a made-up disk denominator.
    let next=CapsuleWorker {job:11,..a};
    evidence.announce(Some(next));
    apply(&mut evidence,&mut state,Some(next),Event::Download(DownloadStatus {
        app_id:a.app,phase:Phase::Downloading,downloaded:64,download_total:256,
        disk_done:10,disk_total:80,..Default::default()
    }));
    apply(&mut evidence,&mut state,Some(next),Event::Download(DownloadStatus {
        app_id:a.app,phase:Phase::Downloading,downloaded:0,download_total:0,
        disk_done:20,disk_total:80,..Default::default()
    }));
    apply(&mut evidence,&mut state,Some(next),Event::DownloadFinished{app_id:a.app,notice: None, result:Err(client::DownloadFinishError::Cancelled)});
    let h=evidence.cancelled_history(scope,&state,Some(next))[0];
    assert_eq!(h.network,Some(NativeCancelledAmount {done:64,total:Some(256)}));
    assert_eq!(h.disk,Some(NativeCancelledAmount {done:20,total:Some(80)}));
    assert_ne!(h,observed);

    let empty=CapsuleWorker {job:12,..a};
    evidence.announce(Some(empty));
    apply(&mut evidence,&mut state,Some(empty),Event::Download(DownloadStatus {
        app_id:a.app,phase:Phase::Preparing,..Default::default()
    }));
    apply(&mut evidence,&mut state,Some(empty),Event::DownloadFinished{app_id:a.app,notice: None, result:Err(client::DownloadFinishError::Cancelled)});
    let h=evidence.cancelled_history(scope,&state,Some(empty))[0];
    assert_eq!((h.network,h.disk),(None,None));
    assert_eq!(h.label(),t!("Download canceled."));
    // Bounded and independent: distinct jobs do not enlarge a session's
    // presentation cache without limit, and a retired app cannot reappear.
    for job in 20..40 {
        let w=CapsuleWorker {owner:7,app:job as model::AppId,job};
        evidence.announce(Some(w));
        apply(&mut evidence,&mut state,Some(w),Event::Download(DownloadStatus {
            app_id:w.app,phase:Phase::Downloading,downloaded:1,download_total:2,..Default::default()
        }));
        apply(&mut evidence,&mut state,Some(w),Event::DownloadFinished{app_id:w.app,notice: None, result:Err(client::DownloadFinishError::Cancelled)});
    }
    let history=evidence.cancelled_history(scope,&state,None);
    assert_eq!(history.len(),16);
    assert_eq!(history.first().unwrap().receipt.app,39);
    assert_eq!(history.last().unwrap().receipt.app,24);
}


#[cfg(test)]
mod capsule_tests {
    use super::*;
    use model::{DownloadPhase as Phase, DownloadStatus};

    const WORKER: CapsuleWorker = CapsuleWorker { owner: 7, app: 91, job: 5 };

    #[test]
    fn w47_native_graph_uses_real_equal_receipts_and_sparse_seconds_across_pause() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut history = NativeThroughputHistory::default();
        history.record(at(0), (80, 25), false);
        history.record(at(1000), (80, 25), false); // equal, but a fresh real event
        history.record(at(4000), (50, 0), false);
        let view = history.view(at(4000), false);
        assert_eq!(&view.net[..2], &[80.0, 80.0]);
        assert!(view.net[2..4].iter().all(|n| n.is_nan()));
        assert!(view.disk[2..4].iter().all(|n| n.is_nan()));
        assert_eq!((view.net[4], view.disk[4]), (50.0, 0.0));
        assert_eq!(view.rates, Some((50, 0)));
        assert_eq!(view.peak, Some(80));
        history.pause_boundary(at(4100), true);
        let paused = history.view(at(24000), true);
        assert_eq!((paused.net[4], paused.disk[4]), (0.0, 0.0));
        assert!(paused.net[5..].iter().all(|n| n.is_nan()));
        assert_eq!(paused.rates, Some((0, 0)));
        assert_eq!(paused.peak, Some(80));
        history.pause_boundary(at(24100), false);
        let awaiting = history.view(at(24100), false);
        assert_eq!((awaiting.rates, awaiting.peak), (None, None));
        assert!(awaiting.net.is_empty() && awaiting.disk.is_empty());
        history.record(at(25000), (17, 25), false);
        let resumed = history.view(at(25000), false);
        assert_eq!((resumed.rates, resumed.peak), (Some((17, 25)), Some(17)));
        assert_eq!(resumed.net, [17.0]);
        assert_eq!(resumed.disk.values, [25.0]);
        assert_eq!(history.view(at(28000), false).rates, None);
        assert!(history.view(at(146000), false).net.is_empty());

        let mut evidence = CapsuleEvidence::default();
        evidence.set_scope((7, 3));
        evidence.announce(Some(WORKER));
        evidence.graph = history;
        evidence.announce(Some(CapsuleWorker { job: WORKER.job + 1, ..WORKER }));
        assert!(evidence.graph.view(at(25000), false).net.is_empty());
        assert_eq!(evidence.graph.peak, None);
        evidence.graph.record(at(25000), (80, 25), false);
        evidence.set_scope((7, 4));
        assert_eq!(evidence.graph.view(at(26000), false).rates, None);
    }

    #[test]
    fn w53_download_graph_preserves_admitted_bursts_and_sparse_same_worker_history() {
        use crate::bigpicture::steam_skin_views::{
            DOWNLOADS_GRAPH_SAMPLES, layout_downloads_active_top_section, paint_downloads_active_graph,
        };
        use egui::{Pos2, Shape, pos2};
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut evidence = CapsuleEvidence::default();
        evidence.set_scope((WORKER.owner, 3));
        evidence.announce(Some(WORKER));
        let mut tick = live(WORKER.app, Phase::Downloading);
        let row = |tick: &mut DownloadStatus, bytes| {
            tick.downloaded = bytes;
            tick.disk_done = bytes;
        };
        for (ms, bytes, rates) in [(0, 1, (15, 10)), (600, 2, (80, 50)),
            (1_100, 3, (12, 9))] {
            row(&mut tick, bytes);
            evidence.sample(&tick);
            evidence.graph.record_status(at(ms), &tick, rates, false);
        }
        let burst = evidence.graph.view(at(1_100), false);
        assert_eq!(burst.net, [15.0, 80.0]);
        assert_eq!(burst.disk.values, [10.0, 50.0]);
        assert_eq!((burst.rates, burst.peak), (Some((12, 9)), Some(80)));
        assert_eq!(evidence.graph.view(at(3_101), false).rates, None);

        // A second app's paused state is not a pause of the current worker.
        let mut other = live(WORKER.app + 1, Phase::Downloading);
        other.paused = true;
        evidence.sample(&other);
        assert!(evidence.ready(WORKER));

        for n in 0..9 {
            let ms = 4_100 + n * 500;
            row(&mut tick, 4 + n);
            evidence.graph.record_status(at(ms), &tick, (999, 999), false);
            let waiting = evidence.graph.view(at(ms), false);
            assert_eq!(&waiting.net[..2], &[15.0, 80.0]);
            assert_eq!(&waiting.disk[..2], &[10.0, 50.0]);
            assert!(waiting.net[2..].iter().all(|x| x.is_nan()));
            assert!(waiting.disk[2..].iter().all(|x| x.is_nan()));
            assert_eq!((waiting.rates, waiting.peak), (None, Some(80)));
        }
        row(&mut tick, 13);
        evidence.graph.record_status(at(8_600), &tick, (30, 22), false);
        let sparse = evidence.graph.view(at(8_600), false);
        let last = sparse.net.len() - 1;
        assert_eq!(last, 9);
        assert!(sparse.net[2..last].iter().all(|x| x.is_nan()));
        assert!(sparse.disk[2..last].iter().all(|x| x.is_nan()));
        assert!(sparse.disk.breaks[last]);
        assert_eq!((sparse.net[last], sparse.disk[last]), (30.0, 22.0));
        assert_eq!((sparse.rates, sparse.peak), (Some((30, 22)), Some(80)));

        // Real chart painting, same context and texture consumer for all frames.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for s in [1.0, 1.5] {
            let top = Rect::from_min_size(pos2(23.0, 70.0), vec2(1850.0, 240.0 * s));
            let layout = layout_downloads_active_top_section(top, true, true, false, true, s);
            let plot = layout.graph_rect;
            let x_at = |len: usize, i| {
                plot.left() + ((DOWNLOADS_GRAPH_SAMPLES - len + i) as f32 + 0.5)
                    * plot.width() / (DOWNLOADS_GRAPH_SAMPLES as f32 + 0.5)
            };
            let mut paint = |view: &NativeThroughputView| {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    paint_downloads_active_graph(ui.painter(), &layout, &view.net, &view.disk, s);
                });
                textures.finish(&mut out);
                let mut bars = Vec::new();
                let mut strokes = Vec::new();
                let mut points = Vec::new();
                for clipped in out.shapes {
                    match clipped.shape {
                        Shape::Rect(r) if r.fill.b() > r.fill.r() => bars.push(r.rect),
                        Shape::LineSegment { points, stroke } if stroke.color.g() > stroke.color.b() =>
                            strokes.push(points),
                        Shape::Circle(c) if c.fill.g() > c.fill.b() => points.push(c.center),
                        _ => {}
                    }
                }
                (bars, strokes, points)
            };
            let (bars, strokes, points) = paint(&burst);
            assert_eq!((bars.len(), strokes.len(), points.len()), (2, 1, 0));
            assert!(bars[1].height() > bars[0].height());
            assert!(strokes[0][1].y < strokes[0][0].y);
            let (bars, strokes, points) = paint(&sparse);
            assert_eq!((bars.len(), strokes.len(), points.len()), (3, 1, 1));
            for (bar, i) in bars.iter().zip([0, 1, last]) {
                assert!((bar.center().x - x_at(sparse.net.len(), i)).abs() < 0.02);
            }
            let x = |i| x_at(sparse.disk.len(), i);
            assert!((strokes[0][0].x - x(0)).abs() < 0.02);
            assert!((strokes[0][1].x - x(1)).abs() < 0.02);
            assert!((points[0].x - x(last)).abs() < 0.02);
        }

        // An actual phase boundary after silence still clears the graph.
        tick.phase = Phase::Checking;
        evidence.graph.record_status(at(12_000), &tick, (0, 5), false);
        let changed = evidence.graph.view(at(12_000), false);
        assert!(changed.net.is_empty());
        assert_eq!((changed.rates, changed.peak), (None, None));

        // A new native job can't borrow any prior peak or samples.
        evidence.graph.record(at(12_001), (20, 16), false);
        evidence.announce(Some(CapsuleWorker { job: WORKER.job + 1, ..WORKER }));
        let new_job = evidence.graph.view(at(12_001), false);
        assert!(new_job.net.is_empty() && new_job.disk.is_empty());
        assert_eq!((new_job.rates, new_job.peak), (None, None));
    }

    #[test]
    fn w52_pause_to_resume_tick_does_not_inherit_the_old_graph_even_in_the_same_bucket() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut history = NativeThroughputHistory::default();
        history.record(at(0), (900, 150), false);
        history.record(at(220), (1000, 850), true); // a paused tick is only zero
        let paused = history.view(at(220), true);
        assert_eq!((paused.rates, paused.peak), (Some((0, 0)), Some(900)));
        assert_eq!(paused.net, [0.0]);
        assert!(history.view(at(220), false).net.is_empty());

        // The next admitted source may be Download, not a Held event.
        history.record(at(220), (24, 100), false);
        history.record(at(219), (2000, 999), false);
        let resumed = history.view(at(220), false);
        assert_eq!((resumed.rates, resumed.peak), (Some((24, 100)), Some(24)));
        assert_eq!(resumed.net, [24.0]);
        assert_eq!(resumed.disk.values, [100.0]);

        history.pause_boundary(at(230), true);
        history.pause_boundary(at(240), false);
        history.record(at(239), (3000, 999), false); // closed epoch still fences events
        let awaiting = history.view(at(240), false);
        assert_eq!((awaiting.rates, awaiting.peak), (None, None));
        assert!(awaiting.net.is_empty());
        history.record(at(240), (0, 64), false);
        let disk_only = history.view(at(240), false);
        assert_eq!((disk_only.rates, disk_only.peak), (Some((0, 64)), Some(0)));
        assert_eq!(disk_only.net, [0.0]);
        assert_eq!(disk_only.disk.values, [64.0]);

        let mut never_started = NativeThroughputHistory::default();
        never_started.pause_boundary(at(0), true);
        assert_eq!(never_started.view(at(0), true).peak, None);
    }

    #[test]
    fn m25a_graph_keeps_a_bounded_window_through_burst_and_pause() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut history = NativeThroughputHistory::default();
        for sec in 0..=300 {
            history.record(at(sec * 1000), (sec + 1, sec + 2), false);
        }
        let full = history.view(at(300_000), false);
        assert_eq!((full.net.len(), full.disk.len(), full.disk.breaks.len()), (120, 120, 120));
        assert_eq!((full.net[0], full.net[119]), (182.0, 301.0));
        history.record(at(300_200), (50_000, 800), false);
        history.record(at(300_100), (90_000, 900), false);
        let burst = history.view(at(300_200), false);
        assert_eq!((burst.net[119], burst.peak), (50_000.0, Some(50_000)));

        history.link_boundary(at(300_300));
        let gap = history.view(at(301_000), false);
        assert_eq!(gap.rates, None);
        assert!(gap.net[119].is_nan() && gap.disk[119].is_nan());
        history.record(at(302_000), (0, 80), false);
        let resumed = history.view(at(302_000), false);
        assert_eq!(resumed.net[119], 0.0);
        assert_eq!(resumed.disk[119], 80.0);
        assert!(resumed.disk.breaks[119]);
        assert_eq!(resumed.peak, Some(50_000));

        history.pause_boundary(at(302_150), true);
        let paused = history.view(at(302_150), true);
        assert_eq!((paused.net[119], paused.disk[119], paused.rates), (0.0, 0.0, Some((0, 0))));
        assert_eq!(paused.peak, Some(50_000));
        history.pause_boundary(at(302_250), false);
        history.record(at(302_249), (90_000, 900), false);
        assert!(history.view(at(302_250), false).net.is_empty());
        history.record(at(302_250), (5, 6), false);
        let next = history.view(at(302_250), false);
        assert_eq!(next.net, [5.0]);
        assert_eq!((next.rates, next.peak), (Some((5, 6)), Some(5)));
    }

    #[test]
    fn w52_download_wave_same_worker_link_break_retires_only_live_measurements() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut evidence = CapsuleEvidence::default();
        evidence.set_scope((WORKER.owner, 3));
        evidence.announce(Some(WORKER));
        evidence.sample(&live(WORKER.app, Phase::Downloading));
        evidence.graph.record(at(0), (80, 25), false);
        evidence.graph.record(at(1000), (60, 20), false);

        evidence.on_link(at(1100), client::Link::Offline);
        evidence.graph.record(at(1050), (999, 999), false); // pre-boundary clock
        let offline = evidence.graph.view(at(1200), false);
        assert_eq!(offline.net, [80.0, 60.0]);
        assert_eq!(offline.peak, Some(80));
        assert_eq!(offline.rates, None);
        assert!(evidence.ready(WORKER)); // same-worker local work remains eligible
        evidence.graph.record(at(1200), (0, 15), false);
        assert_eq!(evidence.graph.view(at(1200), false).rates, Some((0, 15)));

        evidence.on_link(at(1300), client::Link::Online);
        assert!(!evidence.ready(WORKER));
        assert_eq!(evidence.graph.view(at(1300), false).rates, None);
        evidence.sample(&live(WORKER.app, Phase::Downloading));
        evidence.graph.record(at(1500), (40, 8), false);
        evidence.graph.record(at(1650), (45, 9), false); // overwrite same bucket
        let resumed = evidence.graph.view(at(1650), false);
        assert!(evidence.ready(WORKER));
        assert_eq!(resumed.net, [80.0, 0.0, 45.0]);
        assert_eq!(&resumed.disk[..], &[25.0, 15.0, 9.0]);
        assert_eq!(resumed.disk.breaks, [false, true, true]);
        assert_eq!(resumed.rates, Some((45, 9)));
        assert_eq!(resumed.peak, Some(80));
        let aged = evidence.graph.view(at(120_000), false);
        assert_eq!(aged.net.len(), 120);
        assert_eq!(aged.net[0], 0.0);
        assert_eq!(aged.net[1], 45.0);
        assert!(aged.net[2..].iter().all(|n| n.is_nan()));
        assert_eq!(aged.rates, None);
        assert_eq!(aged.peak, Some(80));

        evidence.announce(Some(CapsuleWorker { job: WORKER.job + 1, ..WORKER }));
        let replacement = evidence.graph.view(at(1650), false);
        assert!(replacement.net.is_empty() && replacement.disk.breaks.is_empty());
        assert_eq!((replacement.peak, replacement.rates), (None, None));
        evidence.graph.record(at(1800), (5, 6), false);
        evidence.announce(Some(CapsuleWorker { app: WORKER.app + 1, ..WORKER }));
        assert_eq!(evidence.graph.view(at(1800), false).peak, None);
        evidence.graph.record(at(2000), (7, 8), false);
        evidence.set_scope((WORKER.owner, 4));
        assert_eq!(evidence.graph.view(at(2000), false).peak, None);
        evidence.graph.record(at(2100), (9, 10), false);
        evidence.set_scope((WORKER.owner + 1, 4));
        assert_eq!(evidence.graph.view(at(2100), false).peak, None);
    }

    #[test]
    fn m33v_unknown_wire_total_projects_real_header_network_without_a_fraction() {
        use client::download::{TransferActivity, TransferPause, transfer_readback};
        use std::time::{Duration, Instant};
        // The actual W44 Downloads readback fixture, on this capsule's job.
        let mut tick = DownloadStatus {
            app_id: WORKER.app, phase: Phase::Downloading, downloaded: 9, download_total: 0,
            disk_done: 20, disk_total: 100, speed: 60, disk_speed: 5, reused: 56,
            ..Default::default()
        };
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let scope = (WORKER.owner, 3);
        let mut evidence = CapsuleEvidence::default();
        evidence.set_scope(scope);
        evidence.announce(Some(WORKER));
        let project = |e: &CapsuleEvidence, d: &DownloadStatus, online, pause, ms| {
            e.project_live_capsule(scope, WORKER, d, online, pause, at(ms), true)
        };

        let metrics = transfer_readback(&tick, true, None);
        assert_eq!((metrics.phase, metrics.network.total, metrics.disk.total, metrics.eta_seconds),
            (TransferActivity::Downloading, None, Some(100), None));
        assert!(project(&evidence, &tick, true, None, 0).is_none());
        evidence.sample(&tick);
        evidence.graph.record_status(at(0), &tick, (metrics.network_bps, metrics.disk_bps), false);
        let live = project(&evidence, &tick, true, None, 100).unwrap();
        assert_eq!((live.phase, live.amount), (CapsulePhase::Network, None));
        assert_eq!(live.current_network_rate(scope.0, scope.1, at(100)).unwrap().0, "480 bps");
        assert!(live.current_network_rate(scope.0, scope.1 + 1, at(100)).is_none());
        assert!(live.current_network_rate(scope.0 + 1, scope.1, at(100)).is_none());

        // Disk progress never becomes the wire percentage. Known inconsistent
        // totals stay neutral, and a disk-only worker keeps its disk axis.
        let mut other = tick.clone();
        other.download_total = 4;
        let contradiction = project(&evidence, &other, true, None, 100).unwrap();
        assert_eq!((contradiction.phase, contradiction.amount), (CapsulePhase::Unknown, None));
        assert!(contradiction.network_rate.is_none());
        other.download_total = 0;
        other.downloaded = 0;
        let disk = project(&evidence, &other, true, None, 100).unwrap();
        assert_eq!((disk.phase, disk.amount), (CapsulePhase::Disk, Some((20, 100))));
        assert!(disk.network_rate.is_none());
        other.disk_done = 0;
        other.disk_total = 0;
        other.disk_speed = 0;
        other.speed = 0;
        let no_wire = project(&evidence, &other, true, None, 100).unwrap();
        assert_eq!((no_wire.phase, no_wire.amount), (CapsulePhase::Unknown, None));

        for (online, pause, phase) in [
            (false, None, CapsulePhase::Offline),
            (true, Some(TransferPause::Gameplay), CapsulePhase::Paused),
        ] {
            let passive = project(&evidence, &tick, online, pause, 100).unwrap();
            assert_eq!((passive.phase, passive.amount, passive.network_rate), (phase, None, None));
        }
        let mut terminal = tick.clone();
        terminal.phase = Phase::Finishing;
        let finishing = project(&evidence, &terminal, true, None, 100).unwrap();
        assert_eq!((finishing.phase, finishing.amount, finishing.network_rate),
            (CapsulePhase::Finishing, None, None));
        terminal.phase = Phase::Done;
        assert!(project(&evidence, &terminal, true, None, 100).is_none());

        let aged = project(&evidence, &tick, true, None, 2_001).unwrap();
        assert_eq!((aged.phase, aged.amount, aged.network_rate), (CapsulePhase::Network, None, None));
        evidence.on_link(at(2_100), client::Link::Online);
        assert!(project(&evidence, &tick, true, None, 2_100).is_none());
        tick.downloaded += 1;
        evidence.sample(&tick);
        evidence.graph.record_status(at(2_200), &tick, (metrics.network_bps, metrics.disk_bps), false);
        let rejoined = project(&evidence, &tick, true, None, 2_200).unwrap();
        assert_eq!((rejoined.phase, rejoined.amount, rejoined.network_rate),
            (CapsulePhase::Network, None, None));
        tick.speed = 70;
        for step in 1..=9 {
            let ms = 2_200 + 500 * step;
            tick.downloaded += 1;
            evidence.sample(&tick);
            evidence.graph.record_status(at(ms), &tick, (tick.speed, tick.disk_speed), false);
        }
        let new_rate = project(&evidence, &tick, true, None, 6_700).unwrap();
        assert_eq!(new_rate.current_network_rate(scope.0, scope.1, at(6_700)).unwrap().0, "560 bps");
        evidence.announce(Some(CapsuleWorker { job: WORKER.job + 1, ..WORKER }));
        assert!(project(&evidence, &tick, true, None, 6_800).is_none());
        evidence.set_scope((scope.0, scope.1 + 1));
        assert!(project(&evidence, &tick, true, None, 6_800).is_none());
    }

    #[test]
    fn w51_header_scalar_rate_requires_exact_fresh_network_job_and_unit() {
        use std::time::{Duration, Instant};
        use client::download::transfer_readback;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let scope = (WORKER.owner, 3);
        let mut d = live(WORKER.app, Phase::Downloading);
        d.speed = 125_000; d.disk_speed = 40;
        let metrics = transfer_readback(&d, true, None);
        let mut e = CapsuleEvidence::default();
        e.set_scope(scope); e.announce(Some(WORKER)); e.sample(&d);
        let mut c = capsule_sample(WORKER, &d, true, false).unwrap();
        assert!(e.network_rate(scope, &c, metrics, at(0), true).is_none());
        e.graph.record(at(0), (metrics.network_bps, metrics.disk_bps), false);
        c.network_rate = e.network_rate(scope, &c, metrics, at(100), true);
        assert_eq!(c.current_network_rate(WORKER.owner, 3, at(100)).unwrap().0, "1.0 Mbps");
        assert_eq!(c.current_network_rate(WORKER.owner, 3, at(2000)).unwrap().1, Duration::ZERO);
        assert!(c.current_network_rate(WORKER.owner, 3, at(2001)).is_none());
        assert!(c.current_network_rate(WORKER.owner, 4, at(100)).is_none());
        assert!(c.current_network_rate(WORKER.owner + 1, 3, at(100)).is_none());
        assert!(e.network_rate((scope.0, 0), &c, metrics, at(100), true).is_none());
        assert!(e.network_rate((scope.0, 4), &c, metrics, at(100), true).is_none());
        let mut bytes = c;
        bytes.network_rate = e.network_rate(scope, &bytes, metrics, at(100), false);
        assert_eq!(bytes.current_network_rate(scope.0, 3, at(100)).unwrap().0,
            format!("{}/s", ui::bytes(125_000)));
        let mut tiny = c;
        tiny.network_rate.as_mut().unwrap().bytes_per_sec = 1;
        assert_eq!(tiny.current_network_rate(scope.0, 3, at(100)).unwrap().0, "8 bps");
        let mut mismatch = metrics;
        mismatch.disk_bps += 1;
        assert!(e.network_rate(scope, &c, mismatch, at(100), true).is_none());
        mismatch = metrics; mismatch.network_bps += 1;
        assert!(e.network_rate(scope, &c, mismatch, at(100), true).is_none());
        assert!(e.network_rate(scope, &c, metrics, at(2001), true).is_none());
        for (online, pause) in [(false, false), (true, true)] {
            let passive = capsule_sample(WORKER, &d, online, pause).unwrap();
            assert!(e.network_rate(scope, &passive, metrics, at(100), true).is_none());
        }
        let mut disk = d.clone();
        disk.downloaded = disk.download_total;
        let disk_capsule = capsule_sample(WORKER, &disk, true, false).unwrap();
        assert!(e.network_rate(scope, &disk_capsule, transfer_readback(&disk, true, None), at(100), true).is_none());
        let mut idle = d.clone(); idle.speed = 0;
        assert!(e.network_rate(scope, &c, transfer_readback(&idle, true, None), at(100), true).is_none());
        e.graph.pause_boundary(at(200), true);
        e.graph.pause_boundary(at(300), false);
        assert!(e.network_rate(scope, &c, metrics, at(300), true).is_none());
        e.graph.record(at(400), (metrics.network_bps, metrics.disk_bps), false);
        e.announce(Some(CapsuleWorker { job: WORKER.job + 1, ..WORKER }));
        assert!(e.network_rate(scope, &c, metrics, at(400), true).is_none());
        e.set_scope((scope.0, 4));
        assert!(e.network_rate(scope, &c, metrics, at(400), true).is_none());
    }

    #[test]
    fn w52_native_queue_requires_actual_nonzero_login_epoch_even_for_offline_marker() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.account = "synthetic".into();
        state.link = client::Link::Online;
        assert!(native_queue_scope(&state).is_none());
        state.link = client::Link::Offline;
        assert!(native_queue_scope(&state).is_none());
        state.launch_epoch = 4;
        assert_eq!(native_queue_scope(&state), Some((7, 4)));
        assert!(!state.online(), "real offline marker does not imply live throughput");
        state.launch_epoch = 5;
        assert_eq!(native_queue_scope(&state), Some((7, 5)));
        state.phase = client::state::Phase::LoggedOut;
        assert!(native_queue_scope(&state).is_none());
    }

    #[test]
    fn ui_w14_queue_frame_keeps_actor_order_and_never_promotes_an_old_row() {
        assert!(native_upcoming(&[], None, |_| false).is_empty());
        assert_eq!(native_upcoming(&[18, 91, 17, 18, 0, 41], Some(91), |id| id == 41), [18, 17]);
    }

    #[test]
    fn ui_w14_worker_result_does_not_reanimate_or_follow_same_owner_to_new_login() {
        let mut cv = CapsuleEvidence::default();
        cv.queue_scope = Some((7, 3)); // queue may publish just before Held
        cv.set_scope((7, 3));
        assert_eq!(cv.queue_scope, Some((7, 3)));
        cv.announce(Some(WORKER));
        cv.sample(&live(17, Phase::Downloading));
        cv.observe_result(WORKER, NativeTransferOutcome::Completed);
        assert!(cv.result.is_none());
        cv.sample(&live(91, Phase::Checking));
        cv.observe_result(WORKER, NativeTransferOutcome::Completed);
        assert_eq!(cv.result.map(|r| (r.login_epoch, r.job, r.outcome)),
            Some((3, 5, NativeTransferOutcome::Completed)));
        cv.terminal(91, false, std::time::Instant::now());
        cv.sample(&live(91, Phase::Downloading));
        assert!(!cv.ready(WORKER));
        cv.announce(None);
        assert!(cv.result.is_some());
        cv.set_scope((7, 4));
        assert!(cv.queue_scope.is_none());
        assert!(cv.result.is_none());
        assert!(!cv.ready(WORKER));
        cv.announce(Some(CapsuleWorker { job: 6, ..WORKER }));
        cv.observe_result(WORKER, NativeTransferOutcome::Failed);
        assert!(cv.result.is_none());
        cv.set_scope((8, 5));
        assert!(cv.announced.is_none());
    }
    #[test]
    fn w52_retained_terminal_receipts_survive_other_app_and_revoke_per_app() {
        let scope = (7, 3);
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = scope.0;
        state.launch_epoch = scope.1;
        let mut cv = CapsuleEvidence::default();
        cv.set_scope(scope);
        cv.announce(Some(WORKER));
        cv.sample(&live(WORKER.app, Phase::Finishing));
        state.downloads.insert(WORKER.app, live(WORKER.app, Phase::Done));
        cv.observe_result(WORKER, NativeTransferOutcome::Completed);
        cv.terminal(WORKER.app, false, std::time::Instant::now());
        cv.prune_results(scope, &state, Some(WORKER));
        let first = cv.retained_result(scope, &state, None, WORKER.app).unwrap();
        assert_eq!((first.job, first.outcome), (WORKER.job, NativeTransferOutcome::Completed));

        let b = CapsuleWorker { app: 92, job: 6, ..WORKER };
        cv.announce(Some(b));
        cv.sample(&live(b.app, Phase::Downloading));
        assert_eq!(cv.retained_result(scope, &state, Some(b), WORKER.app), Some(first));
        state.downloads.insert(b.app, live(b.app, Phase::Done));
        cv.observe_result(b, NativeTransferOutcome::Completed);
        cv.terminal(b.app, false, std::time::Instant::now());
        cv.announce(None);
        cv.prune_results(scope, &state, None);
        assert_eq!(cv.retained_result(scope, &state, None, WORKER.app), Some(first));
        let second = cv.retained_result(scope, &state, None, b.app).unwrap();
        assert_eq!(second.job, b.job);

        // Even if a stale Done cache survives the requeue, it is revoked.
        state.download_queue.push(WORKER.app);
        assert!(cv.retained_result(scope, &state, None, WORKER.app).is_none());
        cv.prune_results(scope, &state, None);
        state.download_queue.clear();
        assert!(cv.retained_result(scope, &state, None, WORKER.app).is_none());
        assert_eq!(cv.retained_result(scope, &state, None, b.app), Some(second));
        let next = CapsuleWorker { job: 7, ..b };
        assert!(cv.retained_result(scope, &state, Some(next), b.app).is_none());
        cv.announce(Some(next));
        cv.announce(None);
        assert!(cv.retained_result(scope, &state, None, b.app).is_none());
    }

    #[test]
    fn w52_terminal_proof_retires_on_row_loss_verify_type_and_login() {
        let scope = (7, 3);
        let mut state = client::State::default();
        state.steam_id = scope.0;
        state.launch_epoch = scope.1;
        let make = || {
            let mut cv = CapsuleEvidence::default();
            cv.set_scope(scope);
            cv.announce(Some(WORKER));
            cv.sample(&live(WORKER.app, Phase::Downloading));
            cv.observe_result(WORKER, NativeTransferOutcome::Completed);
            cv.terminal(WORKER.app, false, std::time::Instant::now());
            cv.announce(None);
            cv
        };
        for invalid in [None, Some(Phase::Verifying), Some(Phase::Failed), Some(Phase::Downloading)] {
            let mut cv = make();
            state.downloads.clear();
            if let Some(phase) = invalid { state.downloads.insert(WORKER.app, live(WORKER.app, phase)); }
            cv.prune_results(scope, &state, None);
            state.downloads.insert(WORKER.app, live(WORKER.app, Phase::Done));
            assert!(cv.retained_result(scope, &state, None, WORKER.app).is_none());
        }
        let mut cv = make();
        assert!(cv.retained_result((7, 4), &state, None, WORKER.app).is_none());
        cv.set_scope((7, 4));
        assert!(cv.retained_results.is_empty());
        assert!(cv.retained_result((7, 4), &state, None, WORKER.app).is_none());
    }

    fn live(app: model::AppId, phase: Phase) -> DownloadStatus {
        DownloadStatus { app_id: app, phase, downloaded: 33, download_total: 80, ..Default::default() }
    }

    #[test]
    fn ui_w13_native_capsule_ignores_old_17_local_verify_and_waits_for_current_91() {
        let mut e = CapsuleEvidence::default();
        e.sample(&live(91, Phase::Downloading)); // no authoritative worker yet
        e.announce(Some(WORKER));
        e.sample(&live(17, Phase::Downloading));
        e.sample(&live(91, Phase::Verifying));
        assert!(!e.ready(WORKER));
        assert_eq!(capsule_sample(WORKER, &live(17, Phase::Downloading), true, false), None);
        assert_eq!(capsule_sample(WORKER, &live(91, Phase::Verifying), true, false), None);
        e.sample(&live(91, Phase::Downloading));
        assert!(e.ready(WORKER));
        e.sample(&live(17, Phase::Downloading)); // a second non-owner task cannot replace it
        assert!(e.ready(WORKER));
        let replacement = CapsuleWorker { job: 6, ..WORKER };
        e.announce(Some(replacement));
        assert!(!e.ready(WORKER));
        assert!(!e.ready(replacement));
        e.sample(&live(91, Phase::Checking));
        assert!(e.ready(replacement));
        let new_account = CapsuleWorker { owner: 8, ..replacement };
        e.announce(Some(new_account));
        assert!(!e.ready(replacement));
        assert!(!e.ready(new_account));
    }

    #[test]
    fn ui_w13_capsule_keeps_network_disk_offline_paused_unknown_and_publish_distinct() {
        let mut d = live(91, Phase::Downloading);
        fn summary(d: &DownloadStatus, online: bool, paused: bool) -> CapsuleTransfer {
            capsule_sample(WORKER, d, online, paused).unwrap()
        }
        let row = summary(&d, true, false);
        assert_eq!((row.phase, row.amount, row.focus_target()), (CapsulePhase::Network, Some((33, 80)), Some(WORKER)));
        for (online, paused, phase) in [(false, false, CapsulePhase::Offline), (true, true, CapsulePhase::Paused)] {
            let row = summary(&d, online, paused);
            assert_eq!((row.phase, row.amount, row.focus_target()), (phase, None, None));
        }
        d.downloaded = d.download_total;
        d.disk_done = 22;
        d.disk_total = 40;
        let disk = summary(&d, true, false);
        assert_eq!((disk.phase, disk.amount), (CapsulePhase::Disk, Some((22, 40))));
        d.phase = Phase::Checking;
        let check = summary(&d, true, false);
        assert_eq!((check.phase, check.amount), (CapsulePhase::Checking, None));
        d.phase = Phase::Finishing;
        for (online, paused, tick_paused) in [(true, false, false), (false, false, false),
            (true, true, true), (false, true, true), (false, false, true)] {
            d.paused = tick_paused;
            d.speed = 900;
            let finish = summary(&d, online, paused);
            assert_eq!((finish.phase, finish.amount, finish.focus_target()),
                (CapsulePhase::Finishing, None, None));
            assert!(finish.current_network_rate(WORKER.owner, 3, std::time::Instant::now()).is_none());
            let native_pause = paused.then_some(client::download::TransferPause::Gameplay);
            let metrics = client::download::transfer_readback(&d, online, native_pause);
            assert_eq!(metrics.phase, client::download::TransferActivity::Finishing);
            assert_eq!(metrics.network_bps, 0);
            let controls = transfer_controls(&d, Some((WORKER.app, WORKER.job)), true);
            assert!(!controls.can_pause && !controls.can_cancel && !controls.can_resume);
        }
        d.paused = false;
        d.speed = 0;
        d.phase = Phase::Downloading;
        d.download_total = 0;
        d.disk_total = 0;
        d.disk_speed = 0;
        let unknown = summary(&d, true, false);
        assert_eq!((unknown.phase, unknown.amount), (CapsulePhase::Unknown, None));
        d.error = Some("fixture".into());
        assert!(capsule_sample(WORKER, &d, true, false).is_none()); // contradictory tick
        d.phase = Phase::Failed;
        let error = summary(&d, true, false);
        assert_eq!((error.phase, error.amount, error.focus_target()), (CapsulePhase::Failed, None, None));
        assert_eq!(error.current_failure_remaining(WORKER.owner,std::time::Instant::now()),None,
            "persistent live Failed is event-driven, not a periodic timer");
    }

    #[test]
    fn ui_w13_capsule_retired_failure_is_owned_bounded_and_never_actionable() {
        let mut e = CapsuleEvidence::default();
        let now = std::time::Instant::now();
        e.announce(Some(WORKER));
        e.sample(&live(91, Phase::Downloading));
        e.terminal(17, true, now);
        assert!(e.recent_failure(7, true, now).is_none());
        e.terminal(91, true, now);
        assert!(!e.ready(WORKER));
        e.announce(None);
        let r = e.recent_failure(7, true, now).unwrap();
        assert_eq!((r.phase, r.focus_target()), (CapsulePhase::Failed, None));
        use std::time::Duration;
        assert_eq!(r.current_failure_remaining(7,now),Some(Duration::from_secs(4)));
        assert_eq!(r.current_failure_remaining(7,now+Duration::from_millis(3750)),Some(Duration::from_millis(250)));
        assert_eq!(r.current_failure_remaining(7,now+Duration::from_secs(4)),Some(Duration::ZERO));
        assert_eq!(r.current_failure_remaining(8,now),None);
        assert!(e.recent_failure(7, false, now).is_none());
        assert!(e.recent_failure(8, true, now).is_none());
        assert!(e.recent_failure(7, true, now + std::time::Duration::from_secs(4)).is_none());
        e.announce(Some(CapsuleWorker { job: 6, ..WORKER }));
        assert!(e.recent_failure(7, true, now).is_none());
    }
}

/// A verified physical copy shown in the independent integrity surface.
/// It is neither a transfer job nor an AppID-only cancel permission.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IntegrityCopy {
    pub owner: model::SteamId,
    pub epoch: u64,
    pub app: model::AppId,
    pub library: std::path::PathBuf,
    pub install_dir: std::path::PathBuf,
    pub updated: Option<u64>,
    pub state: model::InstallState,
    pub volume: local::odin_storage::LibraryId,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntegrityActivity {
    Idle,
    Waiting,
    Running,
    CancelSent,
    Cancelling,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl IntegrityActivity {
    fn from_readback(waiting: bool, cancel_sent: bool, phase: Option<&client::IntegrityVerifyPhase>) -> Self {
        use client::IntegrityVerifyPhase as P;
        if waiting {
            return Self::Waiting;
        }
        match phase {
            Some(P::Running) if cancel_sent => Self::CancelSent,
            Some(P::Running) => Self::Running,
            Some(P::CancelRequested) => Self::Cancelling,
            _ => Self::Idle, // No active work; any terminal outcome is still in the readout.
        }
    }

    pub(crate) fn worker_active(self) -> bool {
        matches!(self, Self::Running | Self::CancelSent | Self::Cancelling)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
pub(crate) struct IntegrityView {
    pub copy: IntegrityCopy,
    pub title: String,
    pub status: String,
    pub fraction: Option<f32>,
    pub ticket: Option<client::IntegrityVerifyTicket>,
    pub can_start: bool,
    pub can_cancel: bool,
    pub has_job: bool,
    pub activity: IntegrityActivity,
}

#[cfg(any(test, all(target_os="linux",target_arch="aarch64")))]
pub(crate) fn installed_verify_pending_label(activity: IntegrityActivity,
    lang: i18n::Lang) -> Option<&'static str>
{
    use IntegrityActivity as A;
    match activity {
        A::Waiting => Some(t!("Waiting for verification acceptance", @lang lang)),
        A::CancelSent => Some(t!("Cancellation requested. Waiting for confirmation.", @lang lang)),
        A::Cancelling => Some(t!("Cancelling verification", @lang lang)),
        A::Idle | A::Running => None,
    }
}

#[cfg(any(test, all(target_os="linux",target_arch="aarch64")))]
pub(crate) fn installed_verify_other_copy_label(active: bool, has_job: bool, lang: i18n::Lang) -> Option<&'static str> {
    (active && !has_job).then(|| t!("Another installation copy is being verified.", @lang lang))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn detail_integrity_label(activity: IntegrityActivity, fraction: Option<f32>, lang: i18n::Lang) -> Option<String> {
    if activity == IntegrityActivity::Idle { return None; }
    let label = installed_verify_pending_label(activity, lang)
        .unwrap_or_else(|| t!("Verifying files", @lang lang));
    Some(match fraction.filter(|_| activity.worker_active()) {
        Some(f) => format!("{} · {:.0}%", label, f64::from(f) * 100.0),
        None => label.to_owned(),
    })
}

#[cfg(test)]
#[test]
fn m29yg_verify_pending_labels_and_other_copy_readout() {
    use crate::builtin::downloads::IntegrityActivity as A;
    for (lang, waiting, requested, cancelling, other) in [
        (i18n::Lang::English, "Waiting for verification acceptance",
            "Cancellation requested. Waiting for confirmation.", "Cancelling verification",
            "Another installation copy is being verified."),
        (i18n::Lang::SimplifiedChinese, "正在等待验证请求被受理",
            "已请求取消，正在等待确认。", "正在取消验证", "正在验证另一个安装副本。"),
    ] {
        assert_eq!(installed_verify_pending_label(A::Waiting, lang), Some(waiting));
        assert_eq!(installed_verify_pending_label(A::CancelSent, lang), Some(requested));
        assert_eq!(installed_verify_pending_label(A::Cancelling, lang), Some(cancelling));
        assert_eq!(installed_verify_pending_label(A::Idle, lang), None);
        assert_eq!(installed_verify_pending_label(A::Running, lang), None);
        assert_eq!(installed_verify_other_copy_label(true, false, lang), Some(other));
        assert_eq!(installed_verify_other_copy_label(true, true, lang), None);
        assert_eq!(installed_verify_other_copy_label(false, false, lang), None);
    }
}

#[cfg(test)]
#[test]
fn m29yg_integrity_activity_uses_current_request_and_worker_phase() {
    use client::{IntegrityVerifyOutcome as O, IntegrityVerifyPhase as P};
    let activity = IntegrityActivity::from_readback;
    let running = P::Running;
    let cancelling = P::CancelRequested;
    let cancelled = P::Terminal(O::Cancelled);
    let passed = P::Terminal(O::Passed { report: Default::default() });
    let review = P::Terminal(O::NeedsReview { report: Default::default() });
    let failed = P::Terminal(O::Failed { reason: "fixture".into() });
    assert_eq!(activity(false, false, None), IntegrityActivity::Idle);
    assert_eq!(activity(true, false, Some(&passed)), IntegrityActivity::Waiting);
    assert_eq!(activity(false, false, Some(&running)), IntegrityActivity::Running);
    assert_eq!(activity(false, true, Some(&running)), IntegrityActivity::CancelSent);
    assert_eq!(activity(false, true, Some(&cancelling)), IntegrityActivity::Cancelling);
    assert!(!IntegrityActivity::Waiting.worker_active());
    for phase in [&cancelled, &passed, &review, &failed] {
        assert_eq!(activity(false, true, Some(phase)), IntegrityActivity::Idle);
        assert!(!activity(false, false, Some(phase)).worker_active());
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn integrity_fraction(progress: client::IntegrityVerifyProgress) -> Option<f32> {
    let total = progress.total_bytes.filter(|&total| total > 0)?;
    Some((progress.done_bytes.min(total) as f64 / total as f64) as f32)
}

#[cfg(test)]
#[test]
fn m45v_detail_integrity_label_uses_worker_proof_and_never_invents_zero() {
    use IntegrityActivity as A;
    let lang = i18n::Lang::English;
    let p = |a,frac| detail_integrity_label(a,frac,lang).unwrap();
    assert_eq!(p(A::Waiting, Some(0.27)), "Waiting for verification acceptance");
    assert_eq!(p(A::Running, Some(0.27)), "Verifying files · 27%");
    assert!(!p(A::Running, None).contains('%'));
    assert!(p(A::CancelSent, Some(0.27)).contains("Waiting for confirmation."));
    assert!(p(A::Cancelling, Some(0.27)).starts_with("Cancelling verification"));
    assert_eq!(detail_integrity_label(A::Idle,Some(0.27),lang), None);
}

#[cfg(test)]
#[test]
fn w29_integrity_unknown_total_is_not_zero_percent_and_no_overflow() {
    use client::IntegrityVerifyProgress as P;
    assert_eq!(integrity_fraction(P { done_bytes: 17, total_bytes: None }), None);
    assert_eq!(integrity_fraction(P { done_bytes: 17, total_bytes: Some(0) }), None);
    assert_eq!(integrity_fraction(P { done_bytes: 5, total_bytes: Some(10) }), Some(0.5));
    assert_eq!(integrity_fraction(P { done_bytes: u64::MAX, total_bytes: Some(1) }), Some(1.0));
}

pub struct Downloads {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    capsule: CapsuleEvidence,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    reconnect: ReconnectSweep,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    integrity_pending: std::collections::HashMap<model::AppId, client::IntegrityVerifyRequest>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    integrity_cancel_sent: Vec<client::IntegrityVerifyTicket>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    queue_owner: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    queue_revision: u64,
    flags: super::settings::SharedFlags,
    /// Regions measured from this PC, fastest first.
    regions: Option<Vec<model::DownloadRegion>>,
    region_probe: RegionProbe,
    preferences: PreferenceAttempts,
    settings: DownloadSettings,
    throughput: DesktopThroughput,
    cancel_review: Option<DesktopCancelReview>,
    /// Queued game being dragged to a new place.
    dragging: Option<model::AppId>,
    /// Requested order, retained only until an engine snapshot supersedes it.
    pending_order: Option<Vec<model::AppId>>,
    #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
    pending_native_reorder: Option<((u64,u64),std::time::Instant,Box<dyn FnMut()->std::task::Poll<Option<client::DownloadReorderOutcome>>+Send>)>,
    #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
    native_drag_witness: Option<client::DownloadReorderWitness>,
    /// Cached sorted indices for "Up next" and "Recently updated" on the Downloads page.
    page_cache: PageListCache,
}

/// Seconds of speed history the graph shows.
const HISTORY: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelRow { Queued, Transfer { paused: bool }, Verify }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DesktopCancelReview {
    owner: model::SteamId,
    login_epoch: u64,
    id: model::AppId,
    row: CancelRow,
    online: bool,
    opened: u64,
    last: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ticket: Option<client::download::held::CancelTarget>,
}

impl DesktopCancelReview {
    fn current(state: &client::State, id: model::AppId, row: CancelRow, frame: u64) -> Option<Self> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let worker = state.held.worker();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let worker = None;
        Self::current_with_worker(state,id,row,frame,worker,cfg!(all(target_os="linux",target_arch="aarch64")))
    }

    fn current_with_worker(state:&client::State,id:model::AppId,row:CancelRow,frame:u64,
        worker:Option<(model::AppId,u64)>,require_worker:bool)->Option<Self> {
        if id == 0 || state.steam_id == 0 || state.phase != client::state::Phase::LoggedIn
            || state.account == "demo" || state.download_held(id) {
            return None;
        }
        let status = state.downloads.get(&id);
        let valid = match row {
            CancelRow::Queued => state.download_queue.contains(&id)
                && !worker.is_some_and(|(app, _)| app == id)
                && !status.is_some_and(is_running),
            CancelRow::Verify => status.is_some_and(model::DownloadStatus::verifying),
            CancelRow::Transfer { paused } => status.is_some_and(|d| {
                let c = transfer_controls(d, worker, require_worker);
                c.can_cancel && !c.cancel_verify && d.error.is_none() && d.paused == paused
            }) && !state.download_queue.contains(&id),
        };
        if !valid { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let ticket = match row {
            CancelRow::Queued => Some(state.held.queued_target()?),
            CancelRow::Transfer { paused } => Some(client::download::held::CancelTarget::Active { job: worker?.1, paused }),
            CancelRow::Verify => None,
        };
        Some(Self { owner: state.steam_id, login_epoch: state.launch_epoch, id, row, online: state.online(), opened: frame, last: frame,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            ticket,
        })
    }

    fn command(self) -> client::Command {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(expected) = self.ticket {
            return client::Command::CancelReviewedDownload { owner: self.owner, app_id: self.id, expected, online: self.online };
        }
        if self.row == CancelRow::Verify { client::Command::CancelVerify { app_id: self.id } }
        else { client::Command::CancelDownload { app_id: self.id } }
    }
}

// Require an uninterrupted visible dialog and a fresh click after the opening frame.
fn review_actionable(opened: u64, last: u64, now: u64) -> bool {
    now > opened && now >= last && now - last <= 1
}

pub(crate) fn cancelled_result(text: &str) -> bool {
    let t = text.trim().trim_end_matches('.').trim_end();
    ["cancelled", "canceled", "download cancelled", "download canceled"].iter().any(|v| t.eq_ignore_ascii_case(v))
}

// Recognize the fixed terminal notice and the existing legacy HTTP status
// envelopes, not a matching number or phrase inside a path or request URL.
pub(crate) fn http_access_code(text: &str) -> Option<u16> {
    let text = text.trim();
    if text == CDN_AUTH_TERMINAL_NOTICE {
        return Some(403);
    }
    let lower = text.to_ascii_lowercase();
    let message = legacy_http_message(&lower);
    let status = match message.split_once(" for url (") {
        Some((status, url)) if url.ends_with(')') => status,
        Some(_) => return None,
        None => message,
    };
    let token = status
        .strip_prefix("http status client error (")
        .and_then(|code| code.strip_suffix(')'))
        .or_else(|| status.strip_prefix("http status "))
        .or_else(|| status.strip_prefix("http "))
        .or_else(|| status.strip_prefix("status code: "))?;
    match token {
        "401" | "401 unauthorized" => Some(401),
        "403" | "403 forbidden" => Some(403),
        _ => None,
    }
}

fn legacy_http_message(lower: &str) -> &str {
    lower.strip_prefix("download failed: ").unwrap_or(lower)
}

/// The local choice suppresses repeat sends. Only a current, exact worker
/// readback can independently confirm a choice.
#[derive(Default)]
struct PreferenceAttempts {
    owner: Option<model::SteamId>,
    epoch: u64,
    region: Option<String>,
    limits: Option<(u64, u32)>,
    region_receipt: Option<PreferenceAttempt>,
    limits_receipt: Option<PreferenceAttempt>,
    retry_at: Option<std::time::Instant>,
}

impl PreferenceAttempts {
    fn observe(&mut self, owner: Option<model::SteamId>, epoch: u64) -> bool {
        if (self.owner, self.epoch) == (owner, epoch) { return false; }
        *self = Self { owner, epoch, ..Self::default() };
        true
    }

    fn receive(
        &mut self, owner: model::SteamId, epoch: u64, request_id: u64,
        result: &Result<client::DownloadSettings, String>, now: std::time::Instant,
    ) {
        if owner == 0 || epoch == 0 || request_id == 0
            || (self.owner, self.epoch) != (Some(owner), epoch)
        { return; }
        let attempt = self.region_receipt.iter_mut().chain(self.limits_receipt.iter_mut())
            .find(|attempt| attempt.request_id == Some(request_id));
        let Some(attempt) = attempt else { return; };
        if attempt.status(now) != PreferenceRequest::WorkerPending { return; }
        attempt.readback = match result {
            Ok(actual) if actual == &attempt.requested => PreferenceRequest::WorkerReadback,
            Ok(_) => PreferenceRequest::WorkerDifferent,
            Err(_) => PreferenceRequest::WorkerRejected,
        };
    }
}

const PREFERENCE_RECEIPT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(15);

struct PreferenceAttempt {
    request_id: Option<u64>,
    requested: client::DownloadSettings,
    started: std::time::Instant,
    readback: PreferenceRequest,
}

impl PreferenceAttempt {
    fn submit(
        requested: client::DownloadSettings,
        send: impl FnOnce(u64, client::DownloadSettings) -> bool,
    ) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        // Process-wide and nonreusable across extension reload, owner or wire
        // reconnect. Treat exhaustion as no delivery rather than wrapping.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let started = std::time::Instant::now();
        let id = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)).ok();
        let request_id = id.filter(|&id| send(id, requested.clone()));
        Self {
            request_id, requested, started,
            readback: if request_id.is_some() {
                PreferenceRequest::WorkerPending
            } else { PreferenceRequest::DeliveryFailed },
        }
    }

    fn status(&self, now: std::time::Instant) -> PreferenceRequest {
        if self.readback == PreferenceRequest::WorkerPending
            && now.checked_duration_since(self.started).is_none_or(|age| age >= PREFERENCE_RECEIPT_MAX_AGE)
        {
            return PreferenceRequest::ReceiptExpired;
        }
        self.readback
    }

    fn can_retry(&self, now: std::time::Instant) -> bool {
        !matches!(self.status(now), PreferenceRequest::WorkerPending | PreferenceRequest::WorkerReadback)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreferenceRequest {
    LocalOnly,
    WaitingForCatalog,
    RegionUnavailable,
    AttemptedUnconfirmed,
    DeliveryFailed,
    WorkerPending,
    WorkerReadback,
    WorkerDifferent,
    WorkerRejected,
    ReceiptExpired,
}

impl PreferenceRequest {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::LocalOnly => t!("Local choice; delivery unconfirmed"),
            Self::WaitingForCatalog => t!("Waiting for current region measurement"),
            Self::RegionUnavailable => t!("Region not in measured list; request withheld"),
            Self::AttemptedUnconfirmed => t!("Requested; queue, acceptance and effect unconfirmed"),
            Self::DeliveryFailed => t!("Request not queued"),
            Self::WorkerPending => t!("Queued; waiting for worker readback"),
            Self::WorkerReadback => t!("Worker readback matches current choice"),
            Self::WorkerDifferent => t!("Worker readback differs from current choice"),
            Self::WorkerRejected => t!("Worker rejected request"),
            Self::ReceiptExpired => t!("Worker readback timed out; effect unconfirmed"),
        }
    }
}

fn region_online(state: &client::State) -> bool {
    state.steam_id != 0 && state.account != "demo"
        && state.phase == client::state::Phase::LoggedIn && state.online()
}

// The same 60 seconds is the request budget and the local receipt window.
// The budget survives a logout, reconnect or extension view re-entry.
const REGION_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
type RegionProbeScope = (model::SteamId, u64);

#[derive(Default)]
struct RegionProbe {
    scope: Option<RegionProbeScope>,
    pending: Option<u64>,
    catalog_received: bool,
    catalog_request: Option<u64>,
    attempted: bool,
    last_attempt: Option<std::time::Instant>,
}

impl RegionProbe {
    fn observe(&mut self, scope: Option<RegionProbeScope>) -> bool {
        if self.scope == scope {
            return false;
        }
        self.invalidate_scope();
        self.scope = scope;
        true
    }

    fn invalidate_scope(&mut self) {
        self.scope = None;
        self.pending = None;
        self.catalog_received = false;
        self.catalog_request = None;
        self.attempted = false;
    }

    fn in_flight(&self, now: std::time::Instant) -> bool {
        self.pending.is_some() && self.last_attempt.is_some_and(|at| {
            now.checked_duration_since(at).is_some_and(|age| age < REGION_PROBE_INTERVAL)
        })
    }

    fn cooldown_elapsed(&self, now: std::time::Instant) -> bool {
        self.last_attempt.is_none_or(|at| {
            now.checked_duration_since(at).is_some_and(|age| age >= REGION_PROBE_INTERVAL)
        })
    }

    fn begin(&mut self, scope: RegionProbeScope, force: bool, now: std::time::Instant) -> Option<u64> {
        if scope.0 == 0 || scope.1 == 0 || self.scope != Some(scope)
            || (!force && self.attempted) || !self.cooldown_elapsed(now)
        {
            return None;
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        // A singleton across page/backend recreation. Exhaustion fails closed.
        static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
        self.pending = None;
        let request = NEXT_REQUEST.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        self.pending = Some(request);
        self.catalog_received = false;
        self.catalog_request = None;
        self.attempted = true;
        self.last_attempt = Some(now);
        Some(request)
    }

    fn accept(
        &mut self, scope: Option<RegionProbeScope>, receipt: &client::RegionProbeReceipt,
        now: std::time::Instant,
    ) -> bool {
        let source = (receipt.owner, receipt.epoch);
        if source.0 == 0 || source.1 == 0 || receipt.request_id == 0
            || scope != Some(source) || self.scope != Some(source)
            || self.pending != Some(receipt.request_id) || !self.in_flight(now)
        {
            return false;
        }
        match receipt.stage {
            client::RegionProbeStage::Catalog => {
                if self.catalog_received || !receipt.regions.iter().any(|r| region_id(r).is_some()
                    && !r.name.is_empty() && client::download::valid_region_host(&r.host))
                    || receipt.regions.iter().any(|r| r.ping_ms.is_some() || r.speed_kbps.is_some())
                { return false; }
                self.catalog_received = true;
            }
            client::RegionProbeStage::Final => self.pending = None,
        }
        self.catalog_request = Some(receipt.request_id);
        true
    }
}

fn region_probe_scope(state: &client::State) -> Option<RegionProbeScope> {
    (region_online(state) && state.launch_epoch != 0).then_some((state.steam_id, state.launch_epoch))
}

fn region_id(row: &model::DownloadRegion) -> Option<String> {
    if row.cell_id != 0 {
        Some(row.cell_id.to_string())
    } else if client::download::valid_region_host(&row.host) {
        Some(format!("host:{}", row.host))
    } else {
        None
    }
}

// Display-only projection of the client catalogue's known city semantics.
// No row is admitted here by its caption: region_id remains the sole policy
// identity, and only an already-present positive cell can use this table.
// Keep the allowlist aligned with client::regions city/region_label.
fn native_download_city(code: &str) -> Option<&'static str> {
    Some(match code {
        "ams" => "Amsterdam",
        "atl" => "Atlanta",
        "bom" => "Mumbai",
        "can" => "Guangzhou",
        "cdg" | "par" => "Paris",
        "chi" | "ord" => "Chicago",
        "dfw" => "Dallas",
        "dxb" => "Dubai",
        "eze" => "Buenos Aires",
        "fra" => "Frankfurt",
        "gru" => "São Paulo",
        "hel" => "Helsinki",
        "hkg" => "Hong Kong",
        "iad" => "Washington, D.C.",
        "icn" | "sel" => "Seoul",
        "jnb" => "Johannesburg",
        "lax" => "Los Angeles",
        "lhr" | "lon" => "London",
        "lim" => "Lima",
        "mad" => "Madrid",
        "man" => "Manchester",
        "mel" => "Melbourne",
        "mia" => "Miami",
        "mil" | "mxp" => "Milan",
        "mow" | "svo" | "dme" => "Moscow",
        "nrt" | "tyo" | "hnd" => "Tokyo",
        "nyc" | "jfk" | "ewr" => "New York",
        "osa" | "kix" => "Osaka",
        "per" => "Perth",
        "prg" => "Prague",
        "scl" => "Santiago",
        "sea" => "Seattle",
        "sgp" | "sin" => "Singapore",
        "sto" | "arn" => "Stockholm",
        "syd" => "Sydney",
        "tpe" | "tsa" => "Taipei",
        "vie" => "Vienna",
        "waw" => "Warsaw",
        "led" => "Saint Petersburg",
        "ala" => "Almaty",
        "ist" => "Istanbul",
        "bkk" => "Bangkok",
        "kul" => "Kuala Lumpur",
        "mnl" => "Manila",
        "sjc" => "San Jose",
        "den" => "Denver",
        "yyz" => "Toronto",
        "yvr" => "Vancouver",
        "bog" => "Bogotá",
        "mex" => "Mexico City",
        "tlv" => "Tel Aviv",
        "cph" => "Copenhagen",
        "bru" => "Brussels",
        "zrh" => "Zurich",
        "dub" => "Dublin",
        "osl" => "Oslo",
        "lis" => "Lisbon",
        "bud" => "Budapest",
        "buh" | "otp" => "Bucharest",
        "kiv" => "Chișinău",
        "kbp" | "iev" => "Kyiv",
        "tas" => "Tashkent",
        "nqz" | "tse" => "Astana",
        "akl" => "Auckland",
        "bne" => "Brisbane",
        "hyd" => "Hyderabad",
        "maa" => "Chennai",
        "del" => "Delhi",
        "cgk" | "jkt" => "Jakarta",
        "sha" | "pvg" => "Shanghai",
        "pek" | "bjs" | "pkx" => "Beijing",
        "ctu" | "tfu" => "Chengdu",
        "szx" => "Shenzhen",
        "wuh" => "Wuhan",
        "khh" => "Kaohsiung",
        "mfm" => "Macau",
        "fuk" => "Fukuoka",
        "pus" => "Busan",
        "sgn" => "Ho Chi Minh City",
        "han" => "Hanoi",
        "blr" => "Bengaluru",
        "sfo" => "San Francisco",
        "ckg" => "Chongqing",
        "hgh" => "Hangzhou",
        "nkg" => "Nanjing",
        "tsn" => "Tianjin",
        "xiy" | "sia" => "Xi'an",
        "csx" => "Changsha",
        "cgo" => "Zhengzhou",
        "tao" => "Qingdao",
        "tna" => "Jinan",
        "dlc" => "Dalian",
        "she" => "Shenyang",
        "hrb" => "Harbin",
        "cgq" => "Changchun",
        "foc" => "Fuzhou",
        "xmn" => "Xiamen",
        "kmg" => "Kunming",
        "nng" => "Nanning",
        "hfe" => "Hefei",
        "khn" => "Nanchang",
        "sjw" => "Shijiazhuang",
        "tyn" => "Taiyuan",
        "ngb" => "Ningbo",
        "wux" => "Wuxi",
        "urc" => "Urumqi",
        "lhw" => "Lanzhou",
        "kwe" => "Guiyang",
        "hak" => "Haikou",
        _ => return None,
    })
}

pub(crate) fn native_download_region_entry(
    row: &model::DownloadRegion, lang: i18n::Lang,
) -> Option<(String, String)> {
    let id = region_id(row)?;
    if lang != i18n::Lang::SimplifiedChinese || row.cell_id == 0 {
        return Some((id, row.name.clone()));
    }
    let Some(city) = native_download_city(&row.code) else {
        return Some((id, row.name.clone()));
    };
    // Accept only the canonical provider-generated city label, optionally
    // with its own code suffix. Unknown/mismatched names and CDN captions
    // remain exactly as before; never derive a city from a raw ID or host.
    if row.name != city && row.name != format!("{city} ({})", row.code.to_ascii_uppercase()) {
        return Some((id, row.name.clone()));
    }
    let key = format!("Download region: {city}");
    let caption = i18n::tr_dyn_for_language(lang, &key);
    let caption = if caption == key || caption.trim().is_empty() {
        row.name.clone()
    } else { caption };
    Some((id, caption))
}


fn region_selection_allowed(previous: &str, picked: &str, verified: Option<&[model::DownloadRegion]>) -> bool {
    picked != previous && (picked == "auto" || verified.is_some_and(|rows| {
        rows.iter().any(|row| region_id(row).as_deref() == Some(picked))
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegionProbeStatus {
    Offline,
    CheckingSession,
    NotMeasured,
    AwaitingReceipt,
    Unconfirmed,
    Empty,
    CatalogChecking,
    CatalogAvailable,
    Measured,
}

impl RegionProbeStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Offline => t!("Offline"),
            Self::CheckingSession => t!("Waiting for the current sign-in"),
            Self::NotMeasured => t!("Region list unavailable."),
            Self::AwaitingReceipt => t!("Waiting for a region measurement; delivery unconfirmed"),
            Self::Unconfirmed => t!("No region measurement received. Try refreshing."),
            Self::Empty => t!("No measured regions are available. Try refreshing."),
            Self::CatalogChecking => t!("Region list available; speed measurement pending."),
            Self::CatalogAvailable => t!("Region list available; download speed not measured."),
            Self::Measured => t!("Measured from this PC: the closest servers usually download fastest."),
        }
    }
}

/// A worker can publish the control state before its speed counters drain.
pub(crate) fn live_rates(d: &model::DownloadStatus, online: bool) -> (u64, u64) {
    use model::DownloadPhase::*;
    if d.paused || d.error.is_some() { return (0, 0); }
    match d.phase {
        Downloading => (if online { d.speed } else { 0 }, d.disk_speed),
        Checking | Verifying | Finishing => (0, d.disk_speed),
        Queued | Preparing | Done | Failed => (0, 0),
    }
}

// The worker publishes a 10-tick (~500 ms cadence) moving window. Pausing
// zeros the projection, not that window. A counter rewind, changed total,
// new phase or missed local interval cannot promote retained rates again.
// disk_done is progress (including reuse), NOT the producer's written-byte
// counter: it fences a reset but is never divided by time to invent disk I/O.
#[derive(Default)]
struct ProducerRateWindow {
    latest: Option<ProducerRateSample>,
    priming: Option<(std::time::Instant, u8)>,
    invalidated: bool,
}

struct ProducerRateSample {
    at: std::time::Instant,
    phase: model::DownloadPhase,
    downloaded: u64,
    download_total: u64,
    disk_done: u64,
    disk_total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RateAdmission { Ready, NewInterval, ReceiptGap, Awaiting, Reject }

impl ProducerRateWindow {
    const SOURCE_SAMPLES: u8 = 10;
    const MIN_RECEIPT_SPACING: std::time::Duration = std::time::Duration::from_millis(250);

    fn invalidate(&mut self) { self.invalidated |= self.latest.is_some(); }

    fn observe(&mut self, now: std::time::Instant, d: &model::DownloadStatus) -> RateAdmission {
        let mut new_interval = false;
        let mut receipt_gap = false;
        if let Some(last) = &self.latest {
            let Some(elapsed) = now.checked_duration_since(last.at) else { return RateAdmission::Reject };
            if elapsed.is_zero() { return RateAdmission::Reject; }
            // A replan can change a denominator without advancing or
            // rewinding either counter. Numerically matching rates are
            // still from the old window and cannot drive the new ETA.
            new_interval = d.phase != last.phase || d.downloaded < last.downloaded
                || d.disk_done < last.disk_done || d.download_total != last.download_total
                || d.disk_total != last.disk_total;
            receipt_gap = elapsed > NATIVE_RATE_FRESHNESS;
        }
        self.latest = Some(ProducerRateSample {
            at: now, phase: d.phase, downloaded: d.downloaded, download_total: d.download_total,
            disk_done: d.disk_done, disk_total: d.disk_total,
        });
        let invalidated = std::mem::take(&mut self.invalidated);
        if new_interval || receipt_gap || invalidated {
            self.priming = Some((now, 1));
            // A simultaneous real boundary takes precedence over a time gap.
            return if new_interval || (receipt_gap && invalidated) {
                RateAdmission::NewInterval
            } else if receipt_gap {
                RateAdmission::ReceiptGap
            } else {
                RateAdmission::Awaiting
            };
        }
        if let Some((last, count)) = self.priming {
            // A burst of receipts delivered together cannot flush a
            // pre-pause window. Keep that interval unmeasured, not zero.
            if now.duration_since(last) < Self::MIN_RECEIPT_SPACING {
                return RateAdmission::Awaiting;
            }
            if count + 1 < Self::SOURCE_SAMPLES {
                self.priming = Some((now, count + 1));
                return RateAdmission::Awaiting;
            }
            self.priming = None;
        }
        RateAdmission::Ready
    }
}

#[test]
fn w53_rate_window_resets_on_replanned_totals() {
    use client::download::transfer_readback;
    use download_rate::qualify_transfer_rates;
    use std::time::{Duration, Instant};

    for (wire_total, disk_total, recovered_eta) in [
        (900, 500, Some(6)),  // wire reservation expands
        (90, 500, None),      // corrected total closes the wire axis
        (0, 500, None),       // denominator becomes unknown
        (100, 800, Some(1)), // disk-only replan
    ] {
        let start = Instant::now();
        let at = |tick: u64| start + Duration::from_millis(tick * 500);
        let mut graph = NativeThroughputHistory::default();
        let mut worker = model::DownloadStatus {
            phase: model::DownloadPhase::Downloading,
            downloaded: 89,
            download_total: 100,
            disk_done: 19,
            disk_total: 500,
            speed: 80,
            disk_speed: 4,
            ..Default::default()
        };
        let mut observe = |now, worker: &model::DownloadStatus| {
            let raw = transfer_readback(worker, true, None);
            let rates = (raw.network_bps, raw.disk_bps);
            graph.record_status(now, worker, rates, false);
            let admitted = graph.view(now, false).rates;
            (admitted, qualify_transfer_rates(raw, admitted))
        };

        for tick in 0..=1 {
            let (admitted, shown) = observe(at(tick), &worker);
            assert_eq!(admitted, Some((80, 4)), "unchanged totals keep live rates");
            assert_eq!(shown.eta_seconds, Some(1));
            if tick == 0 {
                worker.downloaded += 1;
                worker.disk_done += 1;
            }
        }
        worker.download_total = wire_total;
        worker.disk_total = disk_total;
        for tick in 2..=10 {
            let (admitted, shown) = observe(at(tick), &worker);
            assert_eq!(admitted, None, "old window at tick {tick}, totals {wire_total}/{disk_total}");
            assert_eq!((shown.network_bps, shown.disk_bps, shown.eta_seconds), (0, 0, None));
            assert_eq!(shown.network.total, (wire_total != 0).then_some(wire_total));
            assert_eq!(shown.disk.total, Some(disk_total));
            if wire_total == 900 {
                worker.downloaded += 40;
            }
            worker.disk_done += 2;
        }

        let (admitted, shown) = observe(at(11), &worker);
        let network_bps = if wire_total == 90 { 0 } else { 80 };
        assert_eq!(admitted, Some((network_bps, 4)));
        assert_eq!(shown.eta_seconds, recovered_eta);
    }
}

#[cfg(test)]
fn throughput_now<'a>(rows: impl Iterator<Item = &'a model::DownloadStatus>, online: bool) -> (u64, u64) {
    rows.map(|d| live_rates(d, online)).fold((0u64, 0u64), |(net, disk), (n, w)|
        (net.saturating_add(n), disk.saturating_add(w)))
}

/// Keep historical buckets, but publish pause/failure to the current graph
/// endpoint immediately rather than waiting for the next one-second tick.
fn record_rates(
    history: &mut std::collections::VecDeque<(u64, u64)>, last: &mut Option<std::time::Instant>,
    now: std::time::Instant, live: Option<(u64, u64)>,
) {
    let Some(rates) = live else { history.clear(); *last = None; return };
    if last.is_some_and(|start| now.saturating_duration_since(start).as_secs() == 0) {
        if let Some(tail) = history.back_mut() { *tail = rates; }
        return;
    }
    *last = Some(now);
    history.push_back(rates);
    if history.len() > HISTORY { history.pop_front(); }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopRateScope {
    owner: model::SteamId,
    epoch: u64,
    link: client::Link,
    worker: Option<(model::AppId, u64)>,
    rows: Vec<(model::AppId, model::DownloadPhase, bool)>,
}

#[derive(Default)]
struct DesktopThroughput {
    scope: Option<DesktopRateScope>,
    local_clock: Option<std::time::Instant>,
    // Each concurrent row must supply its own post-boundary event. An event
    // for the next task is not evidence of another row's cached rate.
    current: std::collections::BTreeMap<model::AppId, (std::time::Instant, (u64, u64))>,
    producers: std::collections::BTreeMap<model::AppId, ProducerRateWindow>,
    history: std::collections::VecDeque<(u64, u64)>,
    last_sample: Option<std::time::Instant>,
    revision: u64,
}

impl DesktopThroughput {
    fn reset(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            local_clock: self.local_clock,
            ..Self::default()
        };
    }

    // Only tick/page/event receipt boundaries observe this process clock.
    // An arbitrary stale sample must never start another clock era.
    fn observe_local_clock(&mut self, now: std::time::Instant) {
        let previous = self.local_clock.replace(now);
        if !previous.is_some_and(|old| now < old) {
            return;
        }
        self.current.clear();
        self.history.clear();
        self.last_sample = None;
        for producer in self.producers.values_mut() {
            let had_window = producer.latest.is_some() || producer.invalidated;
            *producer = ProducerRateWindow { invalidated: had_window, ..Default::default() };
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn set_scope(&mut self, scope: Option<DesktopRateScope>) {
        if self.scope != scope {
            let mut producers = std::mem::take(&mut self.producers);
            if let (Some(old), Some(new)) = (&self.scope, &scope)
                && (old.owner, old.epoch, old.worker) == (new.owner, new.epoch, new.worker)
            {
                producers.retain(|app, producer| {
                    let Some(row) = new.rows.iter().find(|(id, _, _)| id == app) else { return false };
                    if old.link != new.link || !old.rows.contains(row) { producer.invalidate(); }
                    true
                });
            } else {
                producers.clear();
            }
            self.reset();
            self.producers = producers;
            self.scope = scope;
        }
    }

    fn record_status(&mut self, now: std::time::Instant, d: &model::DownloadStatus, rates: (u64, u64)) {
        // A receipt timestamp from the retired era cannot establish a
        // producer window ahead of the trusted local receipt boundary.
        if self.local_clock.is_some_and(|at| now > at) { return; }
        let Some(scope) = &self.scope else { return; };
        let Some((_, _, paused)) = scope.rows.iter().find(|(id, _, _)| *id == d.app_id) else { return; };
        let producer = self.producers.entry(d.app_id).or_default();
        if *paused {
            producer.invalidate();
            self.record(d.app_id, now, (0, 0));
            return;
        }
        match producer.observe(now, d) {
            RateAdmission::Ready => self.record(d.app_id, now, rates),
            RateAdmission::NewInterval | RateAdmission::ReceiptGap | RateAdmission::Awaiting =>
                self.reject_row_sample(d.app_id),
            RateAdmission::Reject => {}
        }
    }

    fn reject_row_sample(&mut self, app: model::AppId) {
        self.current.remove(&app);
        self.history.clear();
        self.last_sample = None;
    }

    fn row_rates(&self, scope: &DesktopRateScope, app: model::AppId, now: std::time::Instant)
        -> Option<(u64, u64)> {
        if self.scope.as_ref() != Some(scope) { return None; }
        let (_, _, paused) = scope.rows.iter().find(|(id, _, _)| *id == app)?;
        if *paused { return Some((0, 0)); }
        let &(at, rates) = self.current.get(&app)?;
        (now.checked_duration_since(at)? <= NATIVE_RATE_FRESHNESS).then_some(rates)
    }

    fn rates(&self, scope: &DesktopRateScope, now: std::time::Instant) -> Option<(u64, u64)> {
        scope.rows.iter().try_fold((0u64, 0u64), |(net, disk), &(app, _, _)| {
            let (n, d) = self.row_rates(scope, app, now)?;
            Some((net.saturating_add(n), disk.saturating_add(d)))
        })
    }

    fn record(&mut self, app: model::AppId, now: std::time::Instant, rates: (u64, u64)) {
        if self.local_clock.is_some_and(|at| now > at) { return; }
        let Some(scope) = self.scope.as_ref() else { return; };
        if !scope.rows.iter().any(|(id, _, _)| *id == app)
            || self.current.get(&app).is_some_and(|(at, _)| now < *at)
        { return; }
        let rates = (if scope.link == client::Link::Online { rates.0 } else { 0 }, rates.1);
        self.current.insert(app, (now, rates));
        let live = self.rates(scope, now);
        // Do not connect a later measurement through an unobserved interval.
        if self.last_sample.is_some_and(|at| now.saturating_duration_since(at) > NATIVE_RATE_FRESHNESS) {
            self.history.clear();
            self.last_sample = None;
        }
        record_rates(&mut self.history, &mut self.last_sample, now, live);
    }
}

/// Translate raw download, network, HTTP/CDN, or filesystem error strings into
/// localized, path-redacted user messages.
pub(crate) fn format_download_error(error: &str) -> String {
    format_download_error_with(error, redacted_download_error)
}

// Keep known I/O reasons, but do not surface an unknown transport or storage
// string in either the paused card or the terminal row/notification.
fn redacted_download_error(error: &str) -> String {
    super::library::format_known_io_or(error, |_| t!("The last download did not finish.").to_owned())
}

// Exact fixed backend message (client/src/session.rs: MANUAL_METADATA_FAILURE_MESSAGE).
// The client constant is private; never treat arbitrary matching substrings as trusted text.
const MANUAL_METADATA_FAILURE_MESSAGE: &str = "Could not fetch current app metadata from Steam. Retry in Downloads.";

// Canonical messages projected from typed failures by client/download/failure.rs.
// Display the special guidance only for the whole receipt, never a substring.
// The producer's proxy constant is crate-private; desktop has no depot dependency.
const PROXY_AUTH_NOTICE: &str =
    "Proxy authentication required (HTTP 407). Check your proxy settings and retry.";
const CDN_AUTH_TERMINAL_NOTICE: &str =
    "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready.";

fn proxy_auth_failure_text(lang: i18n::Lang) -> &'static str {
    use i18n::Lang::*;
    let text = t!("Proxy authentication required (HTTP 407). Check your proxy settings and retry.", @lang lang);
    if text != PROXY_AUTH_NOTICE {
        return text;
    }
    // The catalogs are outside this change. Until this key is added to them,
    // keep the actionable guidance in the same language as the Downloads UI.
    match lang {
        English => text,
        SimplifiedChinese => "代理服务器要求身份验证（HTTP 407）。请检查代理设置后重试。",
        French => "Le proxy exige une authentification (HTTP 407). Vérifiez vos paramètres de proxy, puis réessayez.",
        Spanish => "El proxy requiere autenticación (HTTP 407). Comprueba la configuración del proxy y vuelve a intentarlo.",
        Russian => "Прокси-сервер требует аутентификации (HTTP 407). Проверьте настройки прокси и повторите попытку.",
    }
}

fn manual_metadata_failure_text(lang: i18n::Lang) -> &'static str {
    use i18n::Lang::*;
    match lang {
        English => MANUAL_METADATA_FAILURE_MESSAGE,
        SimplifiedChinese => "无法从 Steam 获取当前应用元数据。请在下载页面重试。",
        French => "Impossible de récupérer les métadonnées actuelles de l’application auprès de Steam. Réessayez dans Téléchargements.",
        Spanish => "No se pudieron obtener los metadatos actuales de la aplicación desde Steam. Vuelve a intentarlo en Descargas.",
        Russian => "Не удалось получить актуальные метаданные приложения из Steam. Повторите попытку в разделе загрузок.",
    }
}

fn format_download_error_with(error: &str, otherwise: impl FnOnce(&str) -> String) -> String {
    if cancelled_result(error) {
        // Legacy untyped status detail only, never a terminal disposition.
        return t!("Download canceled.").to_owned();
    }
    format_download_failure_with(error, otherwise)
}

pub(super) fn download_finish_notice(error: &client::DownloadFinishError, name: Option<&str>) -> String {
    match error {
        client::DownloadFinishError::Cancelled => t!("Download canceled.").to_owned(),
        client::DownloadFinishError::Failed(message) => {
            let detail = format_download_failure_with(message, redacted_download_error);
            match name.filter(|n| !n.is_empty()) {
                Some(name) => t!("{name}: download failed. {error}", name = name, error = detail),
                None => t!("Download failed: {error}", error = detail),
            }
        }
    }
}

fn format_download_failure_with(error: &str, otherwise: impl FnOnce(&str) -> String) -> String {
    let trimmed = error.trim();
    if trimmed == MANUAL_METADATA_FAILURE_MESSAGE {
        return manual_metadata_failure_text(i18n::language()).to_owned();
    }
    if trimmed == PROXY_AUTH_NOTICE {
        return proxy_auth_failure_text(i18n::language()).to_owned();
    }
    if trimmed == CDN_AUTH_TERMINAL_NOTICE {
        return t!(
            "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready."
        )
        .to_owned();
    }
    if trimmed.is_empty() {
        return t!("The last download did not finish.").to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // The shared storage formatter also parses HTTP status strings.
        // Do not let its loose match turn an arbitrary path into a status.
        let message = legacy_http_message(&lower);
        if !lower.contains("http status ")
            || message.starts_with("http status client error (")
            || message.starts_with("http status server error (")
        {
            if let Some(storage) = super::library::install_storage::failure(trimmed) {
                return storage;
            }
        }
    }
    if trimmed == client::download::PAUSED_FAILURE_NOTICE {
        return t!("Download paused after an error. Resume or review in Downloads.").to_owned();
    }
    if lower.contains("no eligible") || lower.contains("no https content servers") {
        return t!(
            "No eligible Steam content servers available for your download region. Check your region or proxy settings and retry."
        )
        .to_owned();
    }
    if lower.contains("manifest request code") || lower.contains("denied manifest access") {
        return t!(
            "Steam denied manifest access for this depot. Check account ownership or retry later."
        )
        .to_owned();
    }
    if let Some(code) = http_access_code(trimmed) {
        return t!("The download server refused access (HTTP {code}). Retry later from Downloads.", code = code).to_owned();
    }
    if lower.contains("http status")
        || lower.contains("http ")
        || lower.contains("cdn")
        || lower.contains("no content servers")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("connection closed")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("etimedout")
        || lower.contains("dns")
        || lower.contains("lookup address")
        || lower.contains("network")
        || lower.contains("unreachable")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("certificate")
        || lower.contains("bad gateway")
        || lower.contains("service unavailable")
        || lower.contains("server error")
        || lower.contains("reqwest")
        || lower.contains("hyper")
        || lower.contains("eof while")
        || lower.contains("broken pipe")
    {
        t!("Download failed due to a network or server error.").to_owned()
    } else {
        otherwise(trimmed)
    }
}

fn is_running(d: &model::DownloadStatus) -> bool {
    !matches!(
        d.phase,
        model::DownloadPhase::Queued | model::DownloadPhase::Done | model::DownloadPhase::Failed
    )
}

fn is_finished_result(
    d: &model::DownloadStatus,
    queue: &[model::AppId],
    held: bool,
    worker_active: bool,
) -> bool {
    !worker_active
        && !held
        && !queue.contains(&d.app_id)
        && matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)
}

fn queued_apps(queue: &[model::AppId], active: &[model::DownloadStatus]) -> Vec<model::AppId> {
    let mut out = Vec::with_capacity(queue.len());
    for &id in queue {
        if id != 0 && !active.iter().any(|d| d.app_id == id) && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn is_same_unique_set(a: &[model::AppId], b: &[model::AppId]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (idx, id) in a.iter().enumerate() {
        if !b.contains(id) || a[..idx].contains(id) {
            return false;
        }
    }
    true
}

fn reconcile_pending_order(
    pending: &mut Option<Vec<model::AppId>>,
    engine: Vec<model::AppId>,
) -> Vec<model::AppId> {
    match pending.as_ref() {
        Some(p) if *p == engine => {
            *pending = None;
            engine
        }
        Some(p) if is_same_unique_set(p, &engine) => engine,
        _ => {
            *pending = None;
            engine
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueueMove {
    Up(usize),
    Down(usize),
    Front(usize),
    DragTo { app_id: model::AppId, index: usize },
}

fn reorder_queue(queue: &[model::AppId], mv: QueueMove) -> Option<Vec<model::AppId>> {
    let mut order = queue.to_vec();
    match mv {
        QueueMove::Up(i) => {
            if i == 0 || i >= order.len() {
                return None;
            }
            order.swap(i, i - 1);
        }
        QueueMove::Down(i) => {
            if i >= order.len().saturating_sub(1) {
                return None;
            }
            order.swap(i, i + 1);
        }
        QueueMove::Front(i) => {
            if i == 0 || i >= order.len() {
                return None;
            }
            let id = order.remove(i);
            order.insert(0, id);
        }
        QueueMove::DragTo { app_id, index } => {
            let pos = order.iter().position(|&id| id == app_id)?;
            order.remove(pos);
            order.insert(index.min(order.len()), app_id);
        }
    }
    (order != queue).then_some(order)
}

#[cfg(any(test,all(target_os = "linux",target_arch = "aarch64")))]
fn checked_move_pair(queue:&[model::AppId],order:&[model::AppId],mv:QueueMove)
    ->Option<(model::AppId,model::AppId)> {
    let app=match mv{
        QueueMove::Up(i)|QueueMove::Down(i)|QueueMove::Front(i)=>queue.get(i).copied(),
        QueueMove::DragTo{app_id,..}=>Some(app_id),
    }?;
    let index=order.iter().position(|id|*id==app)?;
    let target=*queue.get(index)?;
    (app!=target).then_some((app,target))
}

#[cfg(all(target_os = "linux",target_arch = "aarch64"))]
fn finish_native_reorder(pending:&mut Option<Vec<model::AppId>>,result:Option<client::DownloadReorderOutcome>)->bool {
    *pending=None;
    result!=Some(client::DownloadReorderOutcome::Applied)
}

#[test]
fn w53_desktop_checked_move_keeps_original_app_and_target() {
    let queue=[11,22,33,44];
    for (mv,pair) in [
        (QueueMove::Up(2),(33,22)),(QueueMove::Down(1),(22,33)),
        (QueueMove::Front(3),(44,11)),
        (QueueMove::DragTo{app_id:11,index:3},(11,44)),
    ]{
        let order=reorder_queue(&queue,mv).unwrap();
        assert_eq!(checked_move_pair(&queue,&order,mv),Some(pair));
    }
    assert!(reorder_queue(&queue,QueueMove::DragTo{app_id:11,index:0}).is_none());
}

#[cfg(all(test,target_os = "linux",target_arch = "aarch64"))]
#[test]
fn w53_native_reorder_terminal_ack_clears_pending_on_applied_or_rejected() {
    use client::DownloadReorderOutcome::*;
    for (outcome,rejected) in [(Some(Applied),false),(Some(Stale),true),(Some(Unavailable),true),(None,true)]{
        let mut pending=Some(vec![22,11]);
        assert_eq!(finish_native_reorder(&mut pending,outcome),rejected);
        assert!(pending.is_none());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TransferControls {
    can_pause: bool,
    can_resume: bool,
    can_cancel: bool,
    cancel_verify: bool,
}

impl TransferControls {
    fn any(self) -> bool {
        self.can_pause || self.can_resume || self.can_cancel
    }
}

/// Allowed transfer actions for a live download row. Publishing (`Finishing`),
/// terminal (`Done`/`Failed`), `Queued`, and mismatched worker rows never expose
/// pause/resume/cancel controls; `Verifying` only permits `CancelVerify`.
fn transfer_controls(
    d: &model::DownloadStatus,
    worker: Option<(model::AppId, u64)>,
    require_worker: bool,
) -> TransferControls {
    use model::DownloadPhase::*;
    match d.phase {
        Verifying => TransferControls {
            can_pause: false,
            can_resume: false,
            can_cancel: true,
            cancel_verify: true,
        },
        Preparing | Checking | Downloading => {
            if require_worker && !worker.is_some_and(|(id, _)| id == d.app_id) {
                TransferControls {
                    can_pause: false,
                    can_resume: false,
                    can_cancel: false,
                    cancel_verify: false,
                }
            } else {
                TransferControls {
                    can_pause: !d.paused,
                    can_resume: d.paused,
                    can_cancel: true,
                    cancel_verify: false,
                }
            }
        }
        Queued | Finishing | Failed | Done => TransferControls {
            can_pause: false,
            can_resume: false,
            can_cancel: false,
            cancel_verify: false,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExitSafety {
    /// No active, queued, verifying, or finishing transfers.
    SafeToExit,
    /// Active, paused, verifying, or queued downloads exist; require explicit confirmation.
    ConfirmActive { keep_in_tray: bool },
    /// A download is publishing manifests (`Finishing`); interrupting now risks partial commit.
    PublishingInProgress,
}

impl ExitSafety {
    fn requires_confirmation(self) -> bool {
        !matches!(self, Self::SafeToExit)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TransferSummary {
    active: usize,
    paused: usize,
    queued: usize,
    verifying: usize,
    finishing: usize,
    worker_starting: bool,
    primary_app: Option<model::AppId>,
}

impl TransferSummary {
    fn from_parts<'a>(
        downloads: impl IntoIterator<Item = &'a model::DownloadStatus>,
        queue: &[model::AppId],
        worker: Option<(model::AppId, u64)>,
    ) -> Self {
        let mut active_list: Vec<&model::DownloadStatus> = downloads
            .into_iter()
            .filter(|d| is_running(d))
            .collect();
        active_list.sort_by_key(|d| d.app_id);

        let active = active_list.len();
        let finishing = active_list
            .iter()
            .filter(|d| d.phase == model::DownloadPhase::Finishing)
            .count();
        let verifying = active_list
            .iter()
            .filter(|d| d.phase == model::DownloadPhase::Verifying)
            .count();
        let paused = active_list
            .iter()
            .filter(|d| {
                d.paused
                    && !matches!(
                        d.phase,
                        model::DownloadPhase::Finishing | model::DownloadPhase::Verifying
                    )
            })
            .count();

        let active_owned: Vec<model::DownloadStatus> =
            active_list.iter().copied().cloned().collect();
        let queued_list = queued_apps(queue, &active_owned);
        let queued = queued_list.len();
        let worker_starting = worker
            .is_some_and(|(id, _)| id != 0 && !active_list.iter().any(|d| d.app_id == id));

        let primary_app = active_list
            .iter()
            .find(|d| d.phase == model::DownloadPhase::Finishing)
            .or_else(|| active_list.iter().find(|d| !d.paused))
            .or_else(|| active_list.first())
            .map(|d| d.app_id)
            .or_else(|| worker.map(|(id, _)| id).filter(|&id| id != 0))
            .or_else(|| queued_list.first().copied());

        Self {
            active,
            paused,
            queued,
            verifying,
            finishing,
            worker_starting,
            primary_app,
        }
    }

    fn from_state(state: &client::State) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let worker = state.held.worker();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let worker = None;
        Self::from_parts(state.downloads.values(), &state.download_queue, worker)
    }

    fn exit_safety(&self, tray_available: bool) -> ExitSafety {
        if self.finishing > 0 {
            ExitSafety::PublishingInProgress
        } else if self.active > 0 || self.queued > 0 || self.worker_starting {
            ExitSafety::ConfirmActive { keep_in_tray: tray_available }
        } else {
            ExitSafety::SafeToExit
        }
    }

    fn speed_card_message(&self) -> Option<&'static str> {
        if self.finishing > 0 {
            Some(t!("Finishing…"))
        } else if self.active == 0 {
            if self.worker_starting {
                Some(t!("Preparing…"))
            } else if self.queued > 0 {
                Some(t!("Queued"))
            } else {
                Some(t!("No active downloads"))
            }
        } else if self.verifying == 0 && self.paused == self.active {
            Some(t!("Paused"))
        } else {
            None
        }
    }
}

fn all_paused(active: &[&model::DownloadStatus]) -> bool {
    !active.is_empty()
        && active.iter().all(|d| {
            d.paused
                && !matches!(
                    d.phase,
                    model::DownloadPhase::Finishing | model::DownloadPhase::Verifying
                )
        })
}

fn desktop_download_link_text(link: client::Link) -> Option<String> {
    match link {
        client::Link::Online => None,
        client::Link::Offline => Some(t!("Offline").to_owned()),
        client::Link::Reconnecting { .. } => Some(t!("Reconnecting…").to_owned()),
    }
}

/// Downloads that are still running (not queued, finished, or failed).
fn running(state: &client::State) -> impl Iterator<Item = &model::DownloadStatus> {
    state.downloads.values().filter(|d| is_running(d))
}

impl Downloads {
    pub fn new(flags: super::settings::SharedFlags) -> Self {
        Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            capsule: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            reconnect: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            integrity_pending: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            integrity_cancel_sent: Default::default(),
            flags, regions: None, region_probe: RegionProbe::default(),
            preferences: Default::default(), settings: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            queue_owner: 0,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            queue_revision: 0,
            throughput: Default::default(), cancel_review: None, dragging: None, pending_order: None,
            #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
            pending_native_reorder: None,
            #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
            native_drag_witness: None,
            page_cache: PageListCache::default() }
    }


    /// Called after client::State applies this same event. The native session
    /// publishes (owner, app, job) before starting its transfer ticker, and
    /// stops/joins that ticker before publishing the terminal result and
    /// dispatching the next worker. Do not accept AppID-only history.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn observe_capsule(&mut self, event: &client::Event, state: &client::State, now: std::time::Instant) {
        use client::Event;
        if matches!(event, Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginFailed(_) | Event::LoginCancelled | Event::ConnectionError { .. })
        {
            self.capsule = CapsuleEvidence::default();
            return;
        }
        let Some(scope) = native_queue_scope(state) else {
            // A login without its actual nonzero generation owns no worker
            // projection, even if an old Held row is still in the snapshot.
            self.capsule = CapsuleEvidence::default();
            return;
        };
        let worker = capsule_worker(state);
        self.capsule.graph.observe_local_clock(now);
        // Do not accept a retained per-App row or queue after even a
        // same-account re-login without a fresh actor publication.
        if let Event::HeldDownloads { owner, .. } = event {
            if *owner == scope.0 {
                self.capsule.set_scope(scope);
                self.capsule.announce(worker);
                self.capsule.prune_results(scope, state, worker);
                if scope.1 != 0
                    && let Some(w) = worker.filter(|w| self.capsule.ready(*w))
                    && let Some(d) = state.downloads.get(&w.app)
                    && !state.download_held(w.app) && !state.download_queue.contains(&w.app)
                {
                    self.capsule.graph.pause_boundary(now,
                        d.paused || native_transfer_pause(state, w.app).is_some());
                }
            }
            return;
        }
        if matches!(event, Event::DownloadQueue(_)) { self.capsule.queue_scope = Some(scope); }
        if let Event::Link(link)=event {
            self.capsule.prune_results(scope,state,worker);
            if self.capsule.scope==Some(scope) && self.capsule.announced==worker {
                self.capsule.on_link(now,*link);
            }
            return;
        }
        let pause=worker.and_then(|w|native_transfer_pause(state,w.app));
        self.capsule.observe_transfer_event(event,state,scope,worker,pause,now);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn capsule_worker_seen(&self, state: &client::State, app: model::AppId) -> bool {
        native_queue_scope(state).is_some_and(|scope| self.capsule.scope == Some(scope))
            && capsule_worker(state).filter(|w| w.app == app).is_some_and(|w| self.capsule.ready(w))
    }

    /// Shared coherent-volume reconciliation used by Integrity Verify views so
    /// a newer global discovery cache ahead of inventory publication (or a
    /// missing/stale paired proof) never binds an old copy to another volume.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn coherent_verify_volume<V: PartialEq, E: Copy>(
        paired: Result<V, E>,
        inventory_gen: u64,
        live: Result<V, E>,
        published_gen: u64,
        changed: E,
        unknown: E,
    ) -> Option<V> {
        local::reconcile_published_volume_with_generation(
            paired,
            inventory_gen,
            live,
            published_gen,
            changed,
            unknown,
        )
        .ok()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn integrity_copy(ctx: &Ctx, game: &model::InstalledGame) -> Option<IntegrityCopy> {
        if ctx.state.steam_id == 0 || ctx.state.account == "demo"
            || ctx.state.phase != client::state::Phase::LoggedIn
            || ctx.state.integrity_verify_epoch != Some((ctx.state.steam_id,ctx.state.launch_epoch))
            || ctx.local.incomplete_scans.iter().any(|root| root==&game.library) { return None; }
        if !local::odin_verify::manual_targets(game.app_id, &ctx.local.installations)
            .any(|g| g.library == game.library && g.install_dir == game.install_dir
                && g.last_updated == game.last_updated && g.state == game.state) { return None; }
        // Require the exact volume proof paired with this published inventory
        // batch (cross-checked against the latest discovery cache). Do not
        // adopt a freshly mounted replacement just because it shares the path.
        let volume = ctx.local.scanned_library(&game.library).ok()?;
        Some(IntegrityCopy { owner: ctx.state.steam_id, epoch: ctx.state.launch_epoch,
            app: game.app_id, library: game.library.clone(), install_dir: game.install_dir.clone(),
            updated: game.last_updated, state: game.state, volume })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn integrity_game<'a>(ctx: &'a Ctx<'_>, copy: &IntegrityCopy) -> Option<&'a model::InstalledGame> {
        local::odin_verify::manual_targets(copy.app, &ctx.local.installations)
            .find(|g| Self::integrity_copy(ctx,g).as_ref() == Some(copy))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn prune_integrity(&mut self, state: &client::State) {
        self.integrity_pending.retain(|_, request| request.matches_context(state.steam_id, state.launch_epoch)
            && state.phase == client::state::Phase::LoggedIn && state.account != "demo");
        self.integrity_cancel_sent.retain(|ticket| state.integrity_verifies.get(&ticket.app_id()).is_some_and(|s|
            s.ticket == *ticket && s.phase.active() && ticket.matches_context(state.steam_id, state.launch_epoch)));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn detail_integrity_status(&self, ctx: &Ctx, app: model::AppId, selected: &model::InstalledGame) -> Option<String> {
        let state = ctx.state;
        if app == 0 || selected.app_id != app || state.steam_id == 0 || state.launch_epoch == 0
            || state.account == "demo" || state.phase != client::state::Phase::LoggedIn
            || state.integrity_verify_epoch != Some((state.steam_id, state.launch_epoch))
        { return None; }
        let (active, waiting) = self.integrity_app_activity(state, app);
        if !active && !waiting { return None; }
        // App-wide exclusion is never a certificate for a copy. Use the same
        // exact current inventory/volume/ticket as Installed Files for progress.
        let exact = Self::integrity_copy(ctx, selected).map(|copy| self.integrity_view(ctx, selected, copy));
        Some(exact.and_then(|row| detail_integrity_label(row.activity, row.fraction, i18n::language()))
            .unwrap_or_else(|| t!("File integrity verification").to_owned()))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn integrity_app_activity(&self, state: &client::State, app: model::AppId) -> (bool, bool) {
        let current = state.integrity_verifies.get(&app);
        let active = current.is_some_and(|s| s.ticket.app_id() == app
            && s.ticket.matches_context(state.steam_id, state.launch_epoch) && s.phase.active());
        let waiting = self.integrity_pending.get(&app).is_some_and(|r| r.app_id() == app
            && r.matches_context(state.steam_id, state.launch_epoch)
            && state.integrity_verify_rejection(r).is_none()
            && current.is_none_or(|s| s.ticket.request() != r));
        (active, waiting)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn integrity_view(&self, ctx: &Ctx, game: &model::InstalledGame, copy: IntegrityCopy) -> IntegrityView {
        use client::{IntegrityVerifyPhase as P, IntegrityVerifyOutcome as O};
        let snapshot = ctx.state.integrity_verify_for(game, &copy.volume);
        let pending = self.integrity_pending.get(&copy.app).filter(|r|
            r.matches_context(copy.owner,copy.epoch) && r.matches_game(game) && r.matches_volume(&copy.volume));
        let rejected = pending.and_then(|r| ctx.state.integrity_verify_rejection(r));
        let waiting = pending.is_some_and(|r| snapshot.is_none_or(|s| s.ticket.request()!=r)) && rejected.is_none();
        let cancel_sent = snapshot.is_some_and(|s| self.integrity_cancel_sent.contains(&s.ticket));
        let (active_app, waiting_app) = self.integrity_app_activity(ctx.state, copy.app);
        let can_start = !active_app && !waiting_app && ctx.state.playing != Some(copy.app)
            && ctx.state.launching != Some(copy.app);
        let (status, fraction, ticket, can_cancel) = if waiting {
            (t!("Waiting for verification acceptance").to_owned(),None,None,false)
        } else if let Some(reason) = rejected {
            (format!("{}: {}",t!("Verification unavailable"),super::library::format_generic_io_error(reason)),None,None,false)
        } else if let Some(s) = snapshot {
            let fraction = integrity_fraction(s.progress);
            let progress = match s.progress.total_bytes.filter(|&n| n > 0) {
                Some(total) => format!("{} / {} · {:.0}%", ui::bytes(s.progress.done_bytes.min(total)), ui::bytes(total),
                    f64::from(fraction.unwrap_or_default())*100.0),
                None => format!("{} · {}", ui::bytes(s.progress.done_bytes), t!("Total unknown")),
            };
            let status = match &s.phase {
                P::Running if cancel_sent => format!("{} · {}",t!("Cancellation requested. Waiting for confirmation."), progress),
                P::Running => format!("{} · {}", t!("Verifying files"),progress),
                P::CancelRequested => format!("{} · {}", t!("Cancelling verification"),progress),
                P::Terminal(O::Cancelled) => t!("Verification cancelled").to_owned(),
                P::Terminal(O::Failed { reason }) => format!("{}: {}",t!("Verification failed"),super::library::format_generic_io_error(reason)),
                P::Terminal(O::Passed { report }) => format!("{} · {}/{}",t!("Verification completed"),report.ok,report.files),
                P::Terminal(O::NeedsReview { report }) => format!("{} · {} missing / {} corrupt / {} unchecked",t!("Review required"),
                    report.missing.len(),report.corrupt.len(),report.unchecked_depots.len()),
            };
            let active = s.phase.active();
            (status, if active { fraction } else { None }, Some(s.ticket.clone()),
                matches!(s.phase,P::Running) && !cancel_sent)
        } else {
            (if can_start { t!("Read-only verification").into() } else { t!("Verification unavailable").into() },
                None,None,false)
        };
        IntegrityView { copy, title: game.name.clone(), status, fraction, ticket, can_start, can_cancel,
            has_job: waiting || rejected.is_some() || snapshot.is_some(),
            activity: IntegrityActivity::from_readback(waiting, cancel_sent, snapshot.map(|s| &s.phase)) }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn integrity_views(&mut self, ctx: &Ctx, app: Option<model::AppId>) -> Vec<IntegrityView> {
        self.prune_integrity(ctx.state);
        let mut ids: Vec<_> = match app {
            Some(id) => vec![id],
            None => ctx.state.integrity_verifies.keys().chain(self.integrity_pending.keys()).copied().collect(),
        };
        ids.sort_unstable(); ids.dedup();
        ids.into_iter().flat_map(|id| local::odin_verify::manual_targets(id,&ctx.local.installations))
            .filter_map(|g| Some(self.integrity_view(ctx,g,Self::integrity_copy(ctx,g)?)))
            .filter(|view| app.is_some() || view.has_job).collect()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn begin_integrity(&mut self, ctx: &Ctx, expected: &IntegrityCopy,
        old_ticket: Option<&client::IntegrityVerifyTicket>) -> bool {
        self.prune_integrity(ctx.state);
        let Some(game) = Self::integrity_game(ctx,expected) else {return false;};
        let view=self.integrity_view(ctx,game,expected.clone());
        if !view.can_start || view.ticket.as_ref()!=old_ticket {return false;}
        let Some(request) = ctx.state.integrity_verify_request(game,ctx.local.steam_root.clone(),expected.volume.clone())
            else{return false;};
        record_integrity_admission(request,
            |request| ctx.try_enqueue_verify_scoped(request.clone()),
            |request| { self.integrity_pending.insert(expected.app, request); })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn cancel_integrity(&mut self, ctx: &Ctx, expected: &IntegrityCopy,
        ticket: &client::IntegrityVerifyTicket) -> bool {
        self.prune_integrity(ctx.state);
        let Some(game) = Self::integrity_game(ctx,expected) else {return false;};
        let view = self.integrity_view(ctx,game,expected.clone());
        if !view.can_cancel || view.ticket.as_ref()!=Some(ticket) {return false;}
        record_integrity_admission(ticket.clone(),
            |ticket| ctx.try_enqueue_cancel_verify_scoped(ticket.clone()),
            |ticket| self.integrity_cancel_sent.push(ticket))
    }

    pub(crate) fn native_queue_frame(&self, state: &client::State) -> Option<NativeQueueFrame> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let scope=native_queue_scope(state)?;
            let native=capsule_worker(state);
            let pause=native.and_then(|w|native_transfer_pause(state,w.app));
            self.capsule.queue_frame(state,scope,native,pause,state.held.catalog_ready)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _=state; None }
    }

    /// Independent, bounded, read-only cancellation history, newest first.
    /// Consumers must not derive a transfer, pause/retry, retained file or
    /// resumed byte claim from an observation. Scope is checked at read time.
    pub(crate) fn native_cancelled_history(&self,state:&client::State)->Vec<NativeCancelledObservation> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Some(scope)=native_queue_scope(state) else {return Vec::new()};
            self.capsule.cancelled_history(scope,state,capsule_worker(state))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _=state; Vec::new() }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn native_queue_terminal_result(&self, state: &client::State, app: model::AppId)
        -> Option<NativeTransferResult> {
        let scope = native_queue_scope(state)?;
        self.capsule.retained_result(scope, state, capsule_worker(state), app)
    }

    /// Read-only snapshot for the exact native hero. Rendering cannot add a
    /// sample. A same-app replacement, new login, or missing worker supplies
    /// neither a graph nor a current rate.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn native_throughput(&self, state: &client::State, job: &NativeTransfer) -> Option<NativeThroughputView> {
        if job.login_epoch == 0 || native_queue_scope(state) != Some((job.owner, job.login_epoch))
            || self.capsule.scope != Some((job.owner, job.login_epoch))
            || capsule_worker(state) != Some(CapsuleWorker { owner: job.owner, app: job.app, job: job.job })
            || !self.capsule_worker_seen(state, job.app)
            || state.download_held(job.app) || state.download_queue.contains(&job.app)
        { return None; }
        let paused = matches!(job.metrics.phase, client::download::TransferActivity::Paused(_));
        let mut view = self.capsule.graph.view(std::time::Instant::now(), paused);
        // An independently changed policy or an unconfirmed resume cannot
        // recycle a previous event's instantaneous values.
        view.rates = view.rates.filter(|rates| *rates == (job.metrics.network_bps, job.metrics.disk_bps));
        Some(view)
    }

    pub(crate) fn header_capsule(&self, state: &client::State) -> Option<CapsuleTransfer> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let scope = native_queue_scope(state)?;
            if self.capsule.scope != Some(scope) { return None; }
            let now = std::time::Instant::now();
            let Some(worker) = capsule_worker(state) else {
                return self.capsule.recent_failure(state.steam_id, state.online(), now);
            };
            if let Some(error) = self.capsule.recent_failure(state.steam_id, state.online(), now)
                .filter(|error| error.worker == worker)
            {
                return Some(error);
            }
            if state.download_queue.contains(&worker.app) || state.download_held(worker.app) {
                return None;
            }
            let pause = native_transfer_pause(state, worker.app);
            let live = state.downloads.get(&worker.app)?;
            self.capsule.project_live_capsule(scope, worker, live, state.online(), pause, now,
                self.settings.show_bits)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            // This path has no native owner/job publication. Do not invent
            // a capsule target from a queue entry or a local verifier.
            let _ = state;
            None
        }
    }


    fn sync_page_lists(&mut self, ctx: &Ctx) {
        use std::hash::{Hash, Hasher};
        let busy = |id: model::AppId| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if held_ui::worker_active(ctx.state, id) {
                return true;
            }
            ctx.state.download_held(id)
                || running(ctx.state).any(|d| d.app_id == id)
                || ctx.state.download_queue.contains(&id)
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ctx.local.games.len().hash(&mut h);
        for g in &ctx.local.games {
            g.app_id.hash(&mut h);
            (g.state as u8).hash(&mut h);
            g.last_updated.hash(&mut h);
            if matches!(g.state, InstallState::UpdateRequired | InstallState::Downloading) {
                busy(g.app_id).hash(&mut h);
                g.name.hash(&mut h);
            }
        }
        let fp = h.finish();
        let valid = self.page_cache.fingerprint == Some(fp)
            && self
                .page_cache
                .queue_idx
                .iter()
                .chain(&self.page_cache.recent_idx)
                .all(|&i| i < ctx.local.games.len());
        if valid {
            return;
        }
        self.page_cache.queue_idx.clear();
        self.page_cache.recent_idx.clear();
        for (i, g) in ctx.local.games.iter().enumerate() {
            if matches!(g.state, InstallState::UpdateRequired | InstallState::Downloading) && !busy(g.app_id) {
                self.page_cache.queue_idx.push(i);
            }
            if g.last_updated.is_some() {
                self.page_cache.recent_idx.push(i);
            }
        }
        self.page_cache
            .queue_idx
            .sort_by(|&a, &b| model::cmp_ignore_case(&ctx.local.games[a].name, &ctx.local.games[b].name));
        self.page_cache
            .recent_idx
            .sort_by_key(|&i| std::cmp::Reverse(ctx.local.games[i].last_updated));
        self.page_cache.recent_idx.truncate(12);
        self.page_cache.fingerprint = Some(fp);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn invalidate_queue(&mut self) {
        // An engine response wins even if it lists the same apps in another
        // order. A removed and requeued app must not inherit the old click.
        self.queue_revision = self.queue_revision.wrapping_add(1);
        self.pending_order = None;
        self.dragging = None;
        self.native_drag_witness=None;
    }

    #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
    fn poll_native_reorder(&mut self, ctx:&mut Ctx) {
        use std::task::Poll;
        let Some((scope,started,poll))=self.pending_native_reorder.as_mut() else {return;};
        if native_queue_scope(ctx.state)!=Some(*scope) || !ctx.state.online() {
            self.pending_native_reorder=None;
            self.pending_order=None;
            return;
        }
        if started.elapsed()>=std::time::Duration::from_secs(30) {
            self.pending_native_reorder=None;
            self.pending_order=None;
            ctx.toast(t!("Worker readback timed out; effect unconfirmed"));
            return;
        }
        match poll() {
            Poll::Pending=>{},
            Poll::Ready(result)=>{
                self.pending_native_reorder=None;
                if finish_native_reorder(&mut self.pending_order,result) {
                    ctx.toast(t!("Unavailable"));
                }
            }
        }
    }

    fn desktop_rate_scope(&self, state: &client::State) -> Option<DesktopRateScope> {
        if state.phase != client::state::Phase::LoggedIn || state.steam_id == 0
            || state.account == "demo"
        { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let frame = self.native_queue_frame(state)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let worker = frame.worker;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let worker = None;
        let mut rows = Vec::new();
        for (&id, d) in &state.downloads {
            if id == 0 || id != d.app_id || !is_running(d) || d.error.is_some()
                || (!d.verifying() && state.download_queue.contains(&id))
            { continue; }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let paused = if d.verifying() {
                false
            } else if let Some(current) = frame.current.as_ref().filter(|j| j.app == id) {
                matches!(current.metrics.phase, client::download::TransferActivity::Paused(_))
            } else {
                // A raw AppID row cannot adopt the new worker's graph.
                continue;
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let paused = d.paused;
            rows.push((id, d.phase, paused));
        }
        rows.sort_unstable_by_key(|&(app, _, _)| app);
        (!rows.is_empty()).then_some(DesktopRateScope {
            owner: state.steam_id, epoch: state.launch_epoch, link: state.link, worker, rows,
        })
    }

    fn desktop_download_activity(
        d: &model::DownloadStatus,
        link: client::Link,
        rates: Option<(u64, u64)>,
    ) -> String {
        match d.phase {
            model::DownloadPhase::Finishing => t!("Finishing…").to_owned(),
            model::DownloadPhase::Downloading if !d.paused && d.error.is_none() => {
                desktop_download_link_text(link).unwrap_or_else(|| match rates {
                    Some((net, _)) if net > 50_000 => t!("Downloading").to_owned(),
                    Some((_, disk)) if disk > 0 => t!("Writing to disk").to_owned(),
                    Some(_) => t!("Waiting for content servers…").to_owned(),
                    None => t!("Unknown").to_owned(),
                })
            }
            _ => i18n::tr_dyn(d.activity()).to_string(),
        }
    }

    fn observe_desktop_rates(&mut self, event: &client::Event, state: &client::State, now: std::time::Instant) {
        self.throughput.observe_local_clock(now);
        use client::Event;
        match event {
            Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginFailed(_)
            | Event::LoginCancelled | Event::ConnectionError { .. } => {
                self.throughput.reset();
                return;
            }
            Event::Link(_) | Event::DownloadQueue(_) | Event::DownloadFinished { .. }
            | Event::VerifyFinished { .. } | Event::Download(_) => {}
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::HeldDownloads { .. } => {}
            _ => return,
        }
        let scope = self.desktop_rate_scope(state);
        self.throughput.set_scope(scope);
        let Event::Download(d) = event else { return; };
        let Some(current) = state.downloads.get(&d.app_id) else { return; };
        if current.app_id != d.app_id || current.phase != d.phase || current.install_dir != d.install_dir
            || current.paused != d.paused || current.downloaded != d.downloaded || current.disk_done != d.disk_done
        { return; }
        let rates = live_rates(d, state.online());
        if rates != live_rates(current, state.online()) { return; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !d.verifying() {
            let Some(rates) = self.native_queue_frame(state).and_then(|f| f.current)
                .filter(|j| j.app == d.app_id)
                .and_then(|j| self.native_throughput(state, &j))
                .and_then(|v| v.rates) else {
                    // An exact native tick with an unqualified window cannot
                    // leave the old desktop aggregate usable for two seconds.
                    if self.throughput.scope.as_ref()
                        .is_some_and(|scope| scope.rows.iter().any(|(id, _, _)| *id == d.app_id))
                    {
                        self.throughput.reject_row_sample(d.app_id);
                    }
                    return;
                };
            // Already qualified by the same worker's producer fence above.
            self.throughput.record(d.app_id, now, rates);
            return;
        }
        self.throughput.record_status(now, d, rates);
    }
}

impl Extension for Downloads {
    fn manifest(&self) -> Manifest {
        Manifest { id: "downloads", name: "Downloads", author: "Aurora", description: "Download queue and settings", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("downloads", "Downloads", icons::DOWNLOAD).hidden().order(900)]
    }

    fn tick(&mut self, ctx: &mut Ctx) {
        let now = std::time::Instant::now();
        self.throughput.observe_local_clock(now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.capsule.graph.observe_local_clock(now);
            self.retry_after_reconnect(ctx);
            self.poll_native_reorder(ctx);
        }
        if self.host_region_status()==Some(PreferenceRequest::WaitingForCatalog) {
            self.observe_preference_scope(ctx.state);
            self.probe_saved_host(ctx);
        }
    }

    fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        let now = std::time::Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.observe_capsule(event, ctx.state, now);
        self.observe_desktop_rates(event, ctx.state, now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Accepted/progress/terminal are actual actor publications.
            // Rejection stays bound to the exact request for the retry UI.
            use client::IntegrityVerifyEvent as I;
            if let client::Event::IntegrityVerify(I::Accepted(s)|I::Progress(s)|I::Terminal(s))=event {
                let app=s.ticket.app_id();
                if ctx.state.integrity_verifies.get(&app).is_some_and(|current|current.ticket==s.ticket)
                    && self.integrity_pending.get(&app)==Some(s.ticket.request()) {
                    self.integrity_pending.remove(&app);
                }
            }
            self.prune_integrity(ctx.state);

            let owner = ctx.state.steam_id;
            if self.reconnect.last_owner().is_some_and(|id| id != owner) {
                self.reconnect = Default::default();
            }
            match event {
                client::Event::HeldReconnectResult { issue, result } => self.reconnect.receive(*issue, *result),
                client::Event::Link(link) => {
                    let held = &ctx.state.held;
                    self.reconnect.link(owner, *link, held.worker(), held.reconnect_generation(),
                        held.rows.iter().filter_map(|r| r.reconnect_ticket()));
                }
                client::Event::LoggedIn { steam_id, account } => {
                    if account=="demo" {self.reconnect=Default::default();}
                    else {self.reconnect.logged_in(*steam_id,ctx.state.held.reconnect_generation());}
                }
                client::Event::LoggedOut { .. }
                | client::Event::LoginFailed(_) | client::Event::LoginCancelled
                | client::Event::ConnectionError { .. } => self.reconnect = Default::default(),
                _ => {}
            }
            // State broadcasts run without paint. A bounded session wake also
            // supplies a fresh HeldDownloads when everything else is quiet.
            self.retry_after_reconnect(ctx);
        }
        if self.cancel_review.is_some_and(|r| match event {
            client::Event::DownloadQueue(_) => r.row == CancelRow::Queued,
            client::Event::DownloadFinished { app_id, .. } | client::Event::VerifyFinished { app_id, .. } => *app_id == r.id,
            client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. } | client::Event::ConnectionError { .. }
                | client::Event::LoginFailed(_) | client::Event::Link(_) => true,
            _ => false,
        }) { self.cancel_review = None; }
        self.observe_preference_scope(ctx.state);
        if matches!(event, client::Event::Link(link) if *link != client::Link::Online) {
            self.reset_preference_requests();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if self.queue_owner != ctx.state.steam_id {
                self.queue_owner = ctx.state.steam_id;
                self.invalidate_queue();
            } else if matches!(event, client::Event::DownloadQueue(_)) {
                self.invalidate_queue();
            }
        }
        match event {
            client::Event::LoggedIn { .. }
            | client::Event::LoggedOut { .. }
            | client::Event::LoginFailed(_)
            | client::Event::ConnectionError { .. } => {
                self.reset_preference_requests();
                self.pending_order = None;
                self.dragging = None;
                #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
                {self.pending_native_reorder=None;self.native_drag_witness=None;}
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            client::Event::DownloadQueue(_) => {
                self.pending_order = None;
                self.dragging = None;
            }
            client::Event::DownloadSettingsApplied { owner, epoch, request_id, result } => {
                if client::STANDALONE_ARM && region_online(ctx.state)
                    && (ctx.state.steam_id, ctx.state.launch_epoch) == (*owner, *epoch)
                {
                    self.preferences.receive(*owner, *epoch, *request_id, result, std::time::Instant::now());
                }
            }
            client::Event::Regions(receipt) => {
                self.accept_region_receipt(ctx.state, receipt, std::time::Instant::now());
            }
            _ => {}
        }
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        self.poll_native_reorder(ctx);
        self.sync_limits(ctx);
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let now = std::time::Instant::now();
        self.throughput.observe_local_clock(now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.capsule.graph.observe_local_clock(now);
        let t = ctx.theme.clone();
        if exit_review_owns_input(ui.ctx()) {
            // Draw read-only underneath the quit dialog. The same worker is
            // still running: "Stay" must not replay a remove/reorder/resume.
            self.park_for_exit_review();
            self.speed_card(ui, &t, ctx, now);
            return;
        }
        self.sync_limits(ctx);
        let summary = TransferSummary::from_state(ctx.state);
        if summary.exit_safety(false).requires_confirmation() {
            // Keep the speed and graph moving while active, starting, or queued transfers exist.
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(26.0);
            w::centered(ui, 1100.0, 32.0, |ui| {
                w::page_title(ui, &t, t!("Downloads"), None);
                self.speed_card(ui, &t, ctx, now);
                ui.add_space(20.0);
                self.active(ui, &t, ctx, now);

                // Games already downloading or queued are listed above, not here.
                self.sync_page_lists(ctx);
                w::section(ui, &t, &t!("Up next ({n})", n = self.page_cache.queue_idx.len()), None);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let clear = held_ui::all_clear(ctx.state);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let clear = ctx.state.online() && summary.active == 0 && summary.queued == 0
                    && ctx.state.downloads.values().all(|d| d.phase == model::DownloadPhase::Done && d.error.is_none());
                if self.page_cache.queue_idx.is_empty() && clear {
                    w::card(&t).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(w::text(icons::CHECK, 22.0, t.play));
                            ui.vertical(|ui| {
                                ui.label(w::text_semibold(t!("Everything is up to date"), 15.0, t.text));
                                ui.label(w::text(t!("Updates show up here when a game needs one."), 13.0, t.text_dim));
                            });
                        });
                    });
                }
                for &i in &self.page_cache.queue_idx {
                    let g = &ctx.local.games[i];
                    let label = if g.state == InstallState::Downloading {
                        // The active worker and queue are excluded above. A manifest
                        // flag alone does not establish an ongoing transfer.
                        t!("The last download did not finish.")
                    } else { t!("Update required") };
                    row(ui, &t, ctx, g.app_id, &g.name, label, &ui::bytes(g.size_on_disk), true);
                }
                ui.add_space(20.0);

                w::section(ui, &t, t!("Recently updated"), None);
                if self.page_cache.recent_idx.is_empty() {
                    ui.label(w::text(t!("No games installed on this PC yet."), 13.5, t.text_faint));
                }
                for &i in &self.page_cache.recent_idx {
                    let g = &ctx.local.games[i];
                    let when = g.last_updated.map(ui::ago).unwrap_or_default();
                    let mut detail = t!("Updated {when}", when = when);
                    if let Some(b) = g.last_update_bytes {
                        detail = format!("{detail}  ·  {}", t!("{size} downloaded", size = ui::bytes(b)));
                    }
                    row(ui, &t, ctx, g.app_id, &g.name, &detail, &t!("{size} on disk", size = ui::bytes(g.size_on_disk)), false);
                }
                ui.add_space(40.0);
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui, ctx: &mut Ctx) -> bool {
        let t = ctx.theme.clone();
        self.settings_card(ui, &t, ctx);
        self.sync_limits(ctx);
        let (region, limits, local) = self.tv_preference_readout(ctx.state);
        ui.label(w::text(t!("Download region request"), 12.5, t.text_dim));
        ui.label(w::text(region.label(), 12.5, t.text_faint));
        ui.label(w::text(t!("Limits request"), 12.5, t.text_dim));
        ui.label(w::text(limits.label(), 12.5, t.text_faint));
        ui.label(w::text(t!("Disk save and next-transfer settings are not confirmed here."), 12.5, t.text_faint));
        ui.label(w::text(if local { t!("Local throttle policy matches current choice") }
            else { t!("Local throttle policy not yet published") }, 12.5, t.text_faint));
        ui.add_enabled_ui(region_online(ctx.state), |ui| {
            if w::button(ui, &t, Some(icons::REFRESH), t!("Retry current download settings request"), w::Kind::Ghost, w::Size::Sm).clicked() {
                self.tv_retry_preferences(ctx);
            }
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.flags.lock().unwrap().auto_window = self.settings.auto_window();
        }
        true
    }

    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn save(&self) -> Option<String> {
        self.sync_policy();
        serde_json::to_string(&self.settings).ok()
    }

    fn load(&mut self, data: &str) {
        if let Some(settings) = DownloadSettings::from_persisted(data) {
            self.settings = settings;
        }
        self.settings.sanitize();
        self.sync_policy();
        self.reset_preference_requests();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.flags.lock().unwrap().auto_window = self.settings.auto_window(); }
    }
}

// Match both quit surfaces and the frame before egui has promoted the modal.
fn exit_review_owns_input(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().close_requested()) || ctx.memory(|m| m.top_modal_layer().is_some_and(|layer| {
        layer.id == egui::Id::unique("confirm-exit") || layer.id == egui::Id::unique("confirm-exit-steam")
    }))
}

impl Downloads {
    fn park_for_exit_review(&mut self) {
        // Only discard uncommitted UI gestures. The engine queue, last sent
        // limits, persisted window and any already-submitted order stay put.
        self.dragging = None;
        self.cancel_review = None;
    }

    /// The settings, for Big Picture's settings page.
    pub(crate) fn tv_settings(&self) -> DownloadSettings {
        self.settings.clone()
    }

    /// Apply settings changed in Big Picture, like this page would.
    pub(crate) fn tv_apply(&mut self, ctx: &Ctx, mut s: DownloadSettings) {
        s.sanitize();
        self.settings = s;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.flags.lock().unwrap().auto_window = self.settings.auto_window(); }
        self.sync_limits(ctx);
    }

    /// Format a transfer speed using the user's bytes/bits preference.
    pub(crate) fn tv_rate(&self, bytes_per_sec: u64) -> String {
        self.rate(bytes_per_sec)
    }

    /// Only the last matching measurement for this live owner can populate
    /// selectable locations. Automatic is a policy, not a catalog entry.
    pub(crate) fn tv_regions(&mut self, ctx: &Ctx) -> (Vec<(String, String)>, RegionProbeStatus, Option<u64>) {
        self.observe_preference_scope(ctx.state);
        if self.regions.is_none() {
            self.request_region_probe(ctx, false);
        }
        let status = self.region_probe_status(ctx.state, std::time::Instant::now());
        let lang = i18n::language();
        let rows = self.regions.iter().flatten().filter_map(|region| {
            native_download_region_entry(region, lang)
        }).collect();
        (rows, status, self.region_probe.catalog_request)
    }

    /// Narrow settings action; unlike retrying preferences this cannot resend a
    /// preference write. Existing catalog choices retire before the new probe.
    pub(crate) fn tv_refresh_regions(&mut self, ctx: &Ctx) -> bool {
        self.observe_preference_scope(ctx.state);
        self.request_region_probe(ctx, true)
    }

    /// Commit only an explicit, still-current choice from the open picker.
    pub(crate) fn tv_select_region(
        &mut self, ctx: &Ctx, owner: model::SteamId, epoch: u64, previous: &str,
        choice: &str, catalog_request: Option<u64>,
    ) -> bool {
        self.observe_preference_scope(ctx.state);
        if region_probe_scope(ctx.state) != Some((owner, epoch))
            || self.region_probe.catalog_request != catalog_request
            || self.settings.region != previous
            || !region_selection_allowed(previous, choice, self.regions.as_deref())
        {
            return false;
        }
        let mut next = self.tv_settings();
        next.region = choice.to_owned();
        self.tv_apply(ctx, next);
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn retry_after_reconnect(&mut self, ctx: &Ctx) {
        let Some((owner, generation)) = self.reconnect.active() else { return };
        let Some(scope) = native_queue_scope(ctx.state) else { return };
        if owner != scope.0 || !ctx.state.online() || self.capsule.scope != Some(scope) { return; }
        let held = &ctx.state.held;
        if held.reconnect_generation() != Some(generation) { return; }
        self.reconnect.late(held.worker(), |job| {
            held.rows.iter().find_map(|row| row.reconnect_ticket_for_job(job))
        });
        let visit = held.visit();
        let current = |key| held.admits_reconnect(generation, key);
        self.reconnect.prune_issues(owner, scope.1, visit, current);
        if !region_online(ctx.state) || !held.catalog_ready || held.unsaved || held.unreadable || held.damaged
            || held.worker().is_some() || !ctx.state.download_queue.is_empty()
            || !self.reconnect.may_poll(std::time::Instant::now()) { return; }
        if !self.flags.lock().is_ok_and(|f| f.auto_updates) { return; }
        if let Some(window) = self.settings.auto_window() {
            let (hm, _) = crate::bigpicture::system::local_clock_hm();
            if !admits_update(Some(window), &hm) { return; }
        }
        self.sync_limits(ctx);
        // Do not replay a new failure from this attempt or a human review
        // ticket. Busy rows may be retried; one cannot starve another.
        if let Some(issue) = self.reconnect.issue(owner, scope.1, visit, current,
            |window| window.current_phase()) {
            ctx.send(client::Command::ReconnectHeldDownload(issue));
        }
    }

    fn sync_policy(&self) {
        let enabled = self.flags.lock().map(|f| f.auto_updates).unwrap_or(false);
        let policy = self.settings.throttle_policy(enabled);
        if client::download::active_throttle_policy() != policy {
            client::download::set_throttle_policy(policy);
        }
    }

    fn reset_preference_requests(&mut self) {
        self.preferences = PreferenceAttempts::default();
        self.region_probe.invalidate_scope();
        self.regions = None;
    }

    fn observe_preference_scope(&mut self, state: &client::State) {
        let owner = region_online(state).then_some(state.steam_id);
        let epoch = owner.filter(|_| client::STANDALONE_ARM).map_or(0, |_| state.launch_epoch);
        self.preferences.observe(owner, epoch);
        if self.region_probe.observe(region_probe_scope(state)) {
            self.regions = None;
        }
    }

    fn host_region_status(&self) -> Option<PreferenceRequest> {
        let host = self.settings.region.strip_prefix("host:")?;
        if !client::download::valid_region_host(host) {
            return Some(PreferenceRequest::RegionUnavailable);
        }
        match self.regions.as_ref() {
            None => Some(PreferenceRequest::WaitingForCatalog),
            Some(regions) if !regions.iter().any(|r| r.cell_id == 0 && r.host == host) =>
                Some(PreferenceRequest::RegionUnavailable),
            Some(_) => None,
        }
    }

    fn reserve_saved_host_probe(&mut self,state:&client::State,now:std::time::Instant)
        -> Option<(RegionProbeScope,u64)> {
        if self.host_region_status()!=Some(PreferenceRequest::WaitingForCatalog){return None;}
        let scope=region_probe_scope(state)?;
        let request=self.region_probe.begin(scope,false,now)?;
        self.regions=None;
        Some((scope,request))
    }

    fn probe_saved_host(&mut self, ctx:&Ctx)->bool {
        let Some((scope,request_id))=self.reserve_saved_host_probe(ctx.state,std::time::Instant::now()) else {return false;};
        ctx.send(client::Command::ProbeRegions{owner:scope.0,epoch:scope.1,request_id});
        true
    }

    fn request_region_probe(&mut self, ctx: &Ctx, force: bool) -> bool {
        let Some(scope) = region_probe_scope(ctx.state) else { return false; };
        let Some(request_id) = self.region_probe.begin(scope, force, std::time::Instant::now())
        else { return false; };
        // Ctx::send has no admission return value. Never label this "queued"
        // or "measured"; only a matching worker receipt proves completion.
        self.regions = None;
        ctx.send(client::Command::ProbeRegions { owner: scope.0, epoch: scope.1, request_id });
        true
    }

    fn accept_region_receipt(
        &mut self, state: &client::State, receipt: &client::RegionProbeReceipt,
        now: std::time::Instant,
    ) -> bool {
        self.observe_preference_scope(state);
        if !self.region_probe.accept(region_probe_scope(state), receipt, now) {
            return false;
        }
        let mut rows: Vec<_> = receipt.regions.iter().filter(|r| region_id(r).is_some()
            && (receipt.stage == client::RegionProbeStage::Final
                || (!r.name.is_empty() && client::download::valid_region_host(&r.host))))
            .cloned().collect();
        if receipt.stage == client::RegionProbeStage::Final && self.region_probe.catalog_received {
            // Same request: never erase a real early option because a late
            // final is empty or the old city dedup picked a different cell.
            if let Some(early) = &self.regions {
                let mut keys: std::collections::HashSet<_> = rows.iter().filter_map(region_id).collect();
                rows.extend(early.iter().filter(|r| region_id(r).is_some_and(|key| keys.insert(key))).cloned());
            }
        }
        self.regions = Some(rows);
        true
    }

    fn region_probe_status(&self, state: &client::State, now: std::time::Instant) -> RegionProbeStatus {
        let Some(scope) = region_probe_scope(state) else {
            return if region_online(state) { RegionProbeStatus::CheckingSession } else { RegionProbeStatus::Offline };
        };
        if self.region_probe.scope != Some(scope) {
            return RegionProbeStatus::NotMeasured;
        }
        match self.regions.as_ref() {
            Some(rows) if rows.iter().any(|r| r.speed_kbps.is_some_and(|speed| speed > 0)) => RegionProbeStatus::Measured,
            Some(rows) if !rows.is_empty() && self.region_probe.in_flight(now) => RegionProbeStatus::CatalogChecking,
            Some(rows) if !rows.is_empty() => RegionProbeStatus::CatalogAvailable,
            Some(_) => RegionProbeStatus::Empty,
            None if self.region_probe.in_flight(now) => RegionProbeStatus::AwaitingReceipt,
            None if self.region_probe.attempted => RegionProbeStatus::Unconfirmed,
            None => RegionProbeStatus::NotMeasured,
        }
    }

    /// These are three independent observations: region worker readback,
    /// limits worker readback, and the in-process throttle policy.
    /// None verifies disk persistence or the next transfer.
    pub(crate) fn tv_preference_readout(&self, state: &client::State)
        -> (PreferenceRequest, PreferenceRequest, bool)
    {
        let enabled = self.flags.lock().map(|f| f.auto_updates).unwrap_or(false);
        let local = client::download::active_throttle_policy() == self.settings.throttle_policy(enabled);
        if !region_online(state) || self.preferences.owner != Some(state.steam_id) {
            return (PreferenceRequest::LocalOnly, PreferenceRequest::LocalOnly, local);
        }
        if client::STANDALONE_ARM && self.preferences.epoch != state.launch_epoch {
            return (PreferenceRequest::LocalOnly, PreferenceRequest::LocalOnly, local);
        }
        let now = std::time::Instant::now();
        let region = self.host_region_status().unwrap_or_else(|| {
            if self.preferences.region.as_deref() == Some(self.settings.region.as_str()) {
                self.preferences.region_receipt.as_ref().map_or(
                    PreferenceRequest::AttemptedUnconfirmed, |attempt| attempt.status(now),
                )
            } else { PreferenceRequest::LocalOnly }
        });
        let limits = if self.preferences.limits == Some(self.settings.effective_limits()) {
            self.preferences.limits_receipt.as_ref().map_or(
                PreferenceRequest::AttemptedUnconfirmed, |attempt| attempt.status(now),
            )
        } else { PreferenceRequest::LocalOnly };
        (region, limits, local)
    }

    /// Explicit retry of the current choice, never a stale captured settings value.
    pub(crate) fn tv_retry_preferences(&mut self, ctx: &mut Ctx) {
        self.observe_preference_scope(ctx.state);
        if self.preferences.owner.is_none()
            || self.preferences.retry_at.is_some_and(|at|at.elapsed().as_secs()<2) {return;}
        let now=std::time::Instant::now();
        let mut attempted=false;
        if self.host_region_status().is_some() {
            if self.tv_refresh_regions(ctx) {
                self.preferences.region=None;self.preferences.region_receipt=None;attempted=true;
            } else if !self.region_probe.cooldown_elapsed(now) {
                let left=self.region_probe.last_attempt.and_then(|at|now.checked_duration_since(at))
                    .map_or(REGION_PROBE_INTERVAL,|age|REGION_PROBE_INTERVAL.saturating_sub(age));
                let secs=left.as_secs()+u64::from(left.subsec_nanos()!=0);
                ctx.toast(format!("{} ({secs}s)",t!("Refresh available shortly")));
            }
        } else if self.preferences.region_receipt.as_ref().is_none_or(|a|a.can_retry(now)) {
            self.preferences.region=None;self.preferences.region_receipt=None;attempted=true;
        }
        if self.preferences.limits_receipt.as_ref().is_none_or(|a|a.can_retry(now)) {
            self.preferences.limits=None;self.preferences.limits_receipt=None;attempted=true;
        }
        if attempted {self.preferences.retry_at=Some(now);}
        self.sync_limits(ctx);
    }

    fn sync_limits(&mut self, ctx: &Ctx) {
        self.sync_policy();
        self.observe_preference_scope(ctx.state);
        // The authenticated link can publish before the actor's generation.
        // Wait for that readback rather than report a synthetic send failure.
        if self.preferences.owner.is_none() || (client::STANDALONE_ARM && self.preferences.epoch == 0) {
            return;
        }
        self.probe_saved_host(ctx);
        if self.preferences.region.as_deref() != Some(self.settings.region.as_str())
            && self.host_region_status().is_none()
        {
            if client::STANDALONE_ARM {
                let (cell_id, host) = region_target(&self.settings.region);
                self.preferences.region_receipt = Some(PreferenceAttempt::submit(
                    client::DownloadSettings::Region { cell_id, host },
                    |id, settings| ctx.try_download_settings(id, settings),
                ));
            } else {
                ctx.send(region_command(&self.settings.region));
            }
            self.preferences.region = Some(self.settings.region.clone());
        }
        let want = self.settings.effective_limits();
        if self.preferences.limits != Some(want) {
            if client::STANDALONE_ARM {
                self.preferences.limits_receipt = Some(PreferenceAttempt::submit(
                    client::DownloadSettings::Limits { limit_kbps: want.0, concurrency: want.1 },
                    |id, settings| ctx.try_download_settings(id, settings),
                ));
            } else {
                ctx.send(client::Command::DownloadLimits { limit_kbps: want.0, concurrency: want.1 });
            }
            self.preferences.limits = Some(want);
        }
    }

    fn rate(&self, bytes_per_sec: u64) -> String {
        formatted_network_rate(bytes_per_sec, self.settings.show_bits)
    }

    /// The running download, the queue, and what finished this session.
    fn active(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, now: std::time::Instant) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let visit = held_ui::enter(ui.ctx(), ctx.state, false);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !visit.continued { self.invalidate_queue(); }
        let scope = self.desktop_rate_scope(ctx.state);
        let mut running: Vec<model::DownloadStatus> = running(ctx.state).cloned().collect();
        running.sort_by_key(|d| d.app_id);
        if !running.is_empty() || !ctx.state.download_queue.is_empty() {
            w::section(ui, t, t!("Downloading"), None);
        }
        for d in &running {
            let name = ctx.state.app_name(d.app_id).unwrap_or_default().to_string();
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(184.0, 86.0), Sense::hover());
                    w::image_or_skeleton(ui, t, r, &art::header(d.app_id), t.corner_small());
                    ui.vertical(|ui| {
                        ui.label(w::text_bold(&name, 17.0, t.text));
                        let rates = scope.as_ref()
                            .and_then(|scope| self.throughput.row_rates(scope, d.app_id, now));
                        let activity = Self::desktop_download_activity(d, ctx.state.link, rates);
                        ui.label(w::text_semibold(activity, 13.5, t.accent));
                        let width = (ui.available_width() - 120.0).max(80.0);
                        // Like Steam: an update shows only its own size (0 / 6 GB),
                        // a verification how much of the game it has checked.
                        let (done, total) = d.shown();
                        w::progress(ui, t, d.fraction(), width);
                        let line = if d.verifying() {
                            format!("{} / {}   ·   {}%", ui::bytes(done), ui::bytes(total), (d.fraction() * 100.0) as u32)
                        } else {
                            let left = d.download_total.saturating_sub(d.downloaded);
                            let (net, disk) = rates.map_or((None, None), |(net, disk)| (Some(net), Some(disk)));
                            let eta = net.filter(|&rate| rate > 0 && left > 0)
                                .map_or_else(|| "—".into(), |rate| ui::playtime(left.div_ceil(rate).div_ceil(60)));
                            format!(
                                "{} / {}   ·   {}   ·   {}   ·   {}",
                                ui::bytes(done),
                                ui::bytes(total),
                                t!("network {rate}", rate = net.map_or_else(|| "—".into(), |rate| self.rate(rate))),
                                // Disk in MB/s like Steam; network in the unit picked in settings.
                                t!("disk {rate}", rate = disk.map_or_else(|| "—".into(), |rate| format!("{}/s", ui::bytes(rate)))),
                                t!("{time} left", time = eta)
                            )
                        };
                        ui.label(w::text(line, 12.5, t.text_dim));
                        if d.reused > 0 {
                            ui.label(w::text(t!("Verified and reused locally: {size}", size = ui::bytes(d.reused)), 12.5, t.text_dim));
                        }
                        notes(ui, t, d);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if d.paused && d.phase != model::DownloadPhase::Finishing {
                            if let Some(reason) = held_ui::pause_error(&ctx.state.held, d.app_id) {
                                let color = if ctx.state.held.paused_for_game(d.app_id) { t.text_dim } else { t.danger };
                                ui.label(w::text(reason, 13.0, color));
                            }
                        }
                    });
                    let layout = egui::UiBuilder::new().layout(Layout::right_to_left(Align::Center))
                        .id_salt(("desktop-download", d.app_id, self.throughput.revision, d.phase as u8, d.paused));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let layout = layout.id_salt((visit.control_key(d, ctx.state.held.worker()),
                        self.throughput.revision, d.phase as u8));
                    ui.scope_builder(layout, |ui| {
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let send = |cmd| ctx.send(cmd);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let controls = {
                            let mut controls = transfer_controls(d, ctx.state.held.worker(), true);
                            if !d.verifying() {
                                let current = self.native_queue_frame(ctx.state).and_then(|f| f.current)
                                    .filter(|j| j.app == d.app_id);
                                controls.can_pause &= current.as_ref().is_some_and(|j| j.pausable);
                                controls.can_resume &= current.as_ref().is_some_and(|j| j.resumable);
                                controls.can_cancel &= current.as_ref().is_some_and(|j| j.cancellable);
                            }
                            controls
                        };
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let controls = transfer_controls(d, None, false);
                        if !controls.any() { return; }
                        if controls.can_cancel && w::icon_button(ui, t, ui::icons::X, t!("Cancel"), false, 0).clicked() {
                            let row = if controls.cancel_verify { CancelRow::Verify } else { CancelRow::Transfer { paused: d.paused } };
                            self.cancel_review = DesktopCancelReview::current(ctx.state, d.app_id, row, ui.ctx().cumulative_frame_nr());
                        }
                        if controls.can_resume {
                            if w::icon_button(ui, t, ui::icons::PLAY, t!("Resume"), false, 0).clicked() {
                                #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
                                send(client::Command::ResumeDownload { app_id:d.app_id });
                                #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
                                if !self.native_queue_frame(ctx.state).and_then(|f|f.current)
                                    .filter(|j|j.app==d.app_id&&j.resumable)
                                    .is_some_and(|j|visit.with_current(||ctx.try_manual_download(j.owner,j.login_epoch,
                                        (j.app,j.job),d,client::ManualDownloadDirection::Resume))==Some(true)) {
                                    ctx.toast(t!("Unavailable"));
                                }
                            }
                        } else if controls.can_pause && w::icon_button(ui, t, "\u{E39E}", t!("Pause"), false, 0).clicked() {
                            #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
                            send(client::Command::PauseDownload { app_id:d.app_id });
                            #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
                            if !self.native_queue_frame(ctx.state).and_then(|f|f.current)
                                .filter(|j|j.app==d.app_id&&j.pausable)
                                .is_some_and(|j|visit.with_current(||ctx.try_manual_download(j.owner,j.login_epoch,
                                    (j.app,j.job),d,client::ManualDownloadDirection::Pause))==Some(true)) {
                                ctx.toast(t!("Unavailable"));
                            }
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        held_ui::desktop(ui, t, ctx, &visit);
        self.queued(ui, t, ctx, &running,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            &visit,
        );
        self.confirm_cancel(ui, t, ctx,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            &visit,
        );
        let mut finished: Vec<model::DownloadStatus> = ctx.state.downloads.values().filter(|d| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let worker = held_ui::worker_active(ctx.state, d.app_id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let worker = false;
            is_finished_result(d, &ctx.state.download_queue, ctx.state.download_held(d.app_id), worker)
        }).cloned().collect();
        let cancelled_history=self.native_cancelled_history(ctx.state);
        // A compatible terminal row and the independent typed history can
        // describe the same app. Paint one result, with observed bytes.
        finished.retain(|d|!cancelled_history.iter().any(|h| h.receipt.app==d.app_id));
        finished.sort_by_key(|d| d.app_id);
        if !finished.is_empty() || !cancelled_history.is_empty() {
            ui.add_space(12.0);
            w::section(ui, t, t!("Download results"), None);
            for observation in cancelled_history {
                let app=observation.receipt.app;
                let name=ctx.state.app_name(app).map(|name|name.to_string()).unwrap_or_else(||format!("#{app}"));
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text(ui::icons::X, 16.0, t.text_dim));
                    ui.label(w::text_medium(name,14.0,t.text));
                    ui.label(w::text(observation.label(),12.5,t.text_dim));
                });
            }
            for d in finished {
                let name = ctx.state.app_name(d.app_id).unwrap_or_default().to_string();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let typed = self.native_queue_terminal_result(ctx.state,d.app_id).map(|r|r.outcome);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let typed = None::<NativeTransferOutcome>;
                ui.horizontal_wrapped(|ui| {
                    let cancelled = typed.map_or_else(||d.error.as_deref().is_some_and(cancelled_result),
                        |outcome|outcome==NativeTransferOutcome::Cancelled);
                    let failed = !cancelled && (d.phase == model::DownloadPhase::Failed || d.error.is_some());
                    let (icon, color) = if cancelled { (ui::icons::X, t.text_dim) } else if failed { (ui::icons::WARNING, t.danger) } else { (ui::icons::CHECK, t.play) };
                    ui.label(w::text(icon, 16.0, color));
                    ui.label(w::text_medium(name, 14.0, t.text));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if failed && d.app_id != 0 && ctx.state.steam_id != 0
                        && ctx.state.apps.as_ref().is_some_and(|apps| apps.contains_key(&d.app_id))
                        && ui.push_id(("failed", visit.id, d.app_id), |ui| {
                            w::button(ui, t, Some(icons::SLIDERS), t!("Properties…"), w::Kind::Ghost, w::Size::Sm)
                        }).inner.clicked()
                    {
                        // Use an explicit, non-mutating route. A bare app id can
                        // inherit an older pending action while the library loads.
                        ctx.navigate("library", Some(format!("props:{}", d.app_id)));
                    }
                    if let Some(e) = &d.error {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let detail = if typed==Some(NativeTransferOutcome::Failed) && cancelled_result(e) {
                            t!("The last download did not finish.").to_owned()
                        } else { held_ui::failure_detail(e) };
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let detail = format_download_error(e);
                        ui.label(w::text(detail, 12.5, if cancelled { t.text_dim } else { t.danger }));
                    } else if failed {
                        ui.label(w::text(t!("Failed"), 12.5, t.danger));
                    } else {
                        // What came over the network (an update's own size).
                        let size = if d.download_total > 0 { d.download_total } else { d.disk_total };
                        ui.label(w::text(ui::bytes(size), 12.5, t.text_faint));
                    }
                });
                notes(ui, t, &d);
            }
        }
        ui.add_space(20.0);
    }

    fn confirm_cancel(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] visit: &held_ui::Visit,
    ) {
        let Some(mut review) = self.cancel_review.take() else { return };
        let frame = ui.ctx().cumulative_frame_nr();
        let enabled = ui.is_enabled() && ui.ctx().input(|i| i.focused);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let enabled = enabled && (visit.continued || frame == review.opened);
        if !enabled || (frame != review.opened && !review_actionable(review.opened, review.last, frame)) {
            return;
        }
        let Some(mut current) = DesktopCancelReview::current(ctx.state, review.id, review.row, frame) else { return };
        current.opened = review.opened;
        current.last = review.last;
        if current != review { return; }
        let title = match review.row {
            CancelRow::Queued => t!("Remove from queue"),
            CancelRow::Verify => t!("Cancel verification"),
            CancelRow::Transfer { .. } => t!("Cancel download"),
        };
        let detail = match review.row {
            CancelRow::Queued => t!("Removing this task may stop automatic updates for this version."),
            CancelRow::Verify => t!("Cancel verification"),
            CancelRow::Transfer { .. } => t!("Canceling may delete partial files and stop automatic updates for this version."),
        };
        let key = egui::Id::unique(("desktop-download-review", review.owner, review.id, review.opened));
        let modal = w::modal(ui.ctx(), key).show(ui.ctx(), |ui| {
            let width = (ui.ctx().content_rect().width() - 48.0).clamp(1.0, 440.0);
            ui.set_width(width);
            ui.label(w::text_bold(title, 18.0, t.text));
            ui.label(w::text_medium(format!("{}  #{}", ctx.state.app_name(review.id).unwrap_or_default(), review.id), 14.0, t.text));
            ui.label(w::text(detail, 13.0, t.text_dim));
            ui.horizontal_wrapped(|ui| {
                let back = w::button(ui, t, None, t!("Back"), w::Kind::Secondary, w::Size::Md);
                if frame == review.opened { back.request_focus(); }
                let yes = w::button(ui, t, Some(icons::X), title, w::Kind::Danger, w::Size::Md);
                (back.clicked(), yes.clicked())
            }).inner
        });
        if modal.inner.0 || modal.should_close() { return; }
        if modal.inner.1 && review_actionable(review.opened, review.last, frame)
            && ui.ctx().current_pass_index() == 0 {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            visit.send(review.command(), |cmd| ctx.send(cmd));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            ctx.send(review.command());
        } else {
            review.last = frame;
            self.cancel_review = Some(review);
        }
    }

    /// Queued games, in download order; the one downloading is never listed
    /// twice. Drag a row by its handle, or use the arrows, to reorder.
    fn queued(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, running: &[model::DownloadStatus],
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        visit: &held_ui::Visit,
    ) {
        #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
        let engine=queued_apps(&ctx.state.download_queue,running);
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        let frame=self.native_queue_frame(ctx.state);
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        let engine=frame.as_ref().filter(|f|f.queue_published).map(|f|f.upcoming.clone()).unwrap_or_default();
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        let native_witness=frame.as_ref().and_then(|f|client::DownloadReorderWitness::capture(
            ctx.state,f.queue_published,&f.upcoming,f.worker));
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        let reorder_enabled=ctx.state.online()&&native_witness.is_some()&&self.pending_native_reorder.is_none();
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        if self.dragging.is_some() && (!reorder_enabled || self.native_drag_witness!=native_witness) {
            self.dragging=None;self.native_drag_witness=None;
        }
        #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
        let reorder_enabled=true;
        // Render the authoritative engine order even during an unconfirmed request.
        let queue = reconcile_pending_order(&mut self.pending_order, engine);
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        let waiting=self.pending_native_reorder.is_some();
        #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
        let waiting=self.pending_order.is_some();
        if waiting {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            ui.label(w::text(t!("Reorder requested; waiting for engine"), 12.5, t.text_faint));
        }
        if self.dragging.is_some_and(|d| !queue.contains(&d)) {
            self.dragging = None;
        }
        let n = queue.len();
        let mut rects = Vec::with_capacity(n);
        let mut moved: Option<QueueMove> = None;
        for (i, &id) in queue.iter().enumerate() {
            let name = ctx.state.app_name(id).unwrap_or_default().to_string();
            let dragged = self.dragging == Some(id);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let key = ("queued",visit.id,self.queue_revision,
                native_queue_scope(ctx.state),ctx.state.held.worker(),
                ctx.state.held.queued_target().and_then(|target| match target {
                    client::download::held::CancelTarget::Queued{revision}=>Some(revision),_=>None,
                }),id,i);
            let item = |ui: &mut Ui| {
                let handle = ui
                    .add(egui::Label::new(w::text(icons::DOTS, 18.0, if dragged { t.accent } else { t.text_faint })).sense(Sense::drag()))
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(t!("Drag to change the order"));
                if reorder_enabled && handle.drag_started_by(egui::PointerButton::Primary) {
                    self.dragging = Some(id);
                    #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
                    {self.native_drag_witness=native_witness.clone();}
                }
                let (r, _) = ui.allocate_exact_size(vec2(92.0, 43.0), Sense::hover());
                w::image_or_skeleton(ui, t, r, &art::header(id), t.corner_small());
                ui.label(w::text_medium(name, 14.0, t.text));
                ui.label(w::text(t!("Queued · #{n}", n = i + 1), 12.5, t.text_faint));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, ui::icons::X, t!("Remove from queue"), false, 0).clicked() {
                        self.cancel_review = DesktopCancelReview::current(ctx.state, id, CancelRow::Queued, ui.ctx().cumulative_frame_nr());
                        return;
                    }
                    if ui.add_enabled_ui(reorder_enabled && i + 1 < n, |ui| w::icon_button(ui, t, icons::CARET_DOWN, t!("Move down"), false, 0)).inner.clicked() {
                        moved=Some(QueueMove::Down(i));
                    }
                    if ui.add_enabled_ui(reorder_enabled && i > 0, |ui| w::icon_button(ui, t, icons::CARET_UP, t!("Move up"), false, 0)).inner.clicked() {
                        moved=Some(QueueMove::Up(i));
                    }
                    if reorder_enabled && i > 0 && w::icon_button(ui, t, icons::LIGHTNING, t!("Download next"), false, 0).clicked() {
                        moved=Some(QueueMove::Front(i));
                    }
                });
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let row = ui.push_id(key, |ui| ui.horizontal(item));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let row = ui.horizontal(item);
            let rect = row.response.rect;
            if dragged {
                ui.painter().rect_filled(rect.expand(3.0), t.corner_small(), t.accent.gamma_multiply(0.12));
            }
            rects.push((id, rect));
            ui.add_space(4.0);
        }
        // Dragging: a line shows where the game will land; letting go moves it.
        if let Some(d) = self.dragging {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let others: Vec<(model::AppId, egui::Rect)> = rects.iter().copied().filter(|(id, _)| *id != d).collect();
            if let Some(pos) = ui.ctx().pointer_latest_pos() {
                let at = others.iter().filter(|(_, r)| r.center().y < pos.y).count();
                if let (Some(first), Some(last)) = (rects.first(), rects.last()) {
                    let y = match others.get(at) {
                        Some((_, r)) => r.top() - 2.0,
                        None => others.last().map(|(_, r)| r.bottom() + 2.0).unwrap_or(last.1.bottom()),
                    };
                    ui.painter().hline(first.1.left()..=first.1.right(), y, egui::Stroke::new(2.0, t.accent));
                }
                if ui.input(|i| i.pointer.primary_released()) {
                    if reorder_enabled {moved=Some(QueueMove::DragTo{app_id:d,index:at});}
                    self.dragging = None;
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.dragging = None;
            }
        }
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        if self.dragging.is_none(){self.native_drag_witness=None;}
        if let Some(mv)=moved && let Some(order)=reorder_queue(&queue,mv) {
            #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
            {
                let pair=checked_move_pair(&queue,&order,mv);
                let receipt=native_witness.zip(frame).zip(pair).and_then(|((w,f),(app,target))|
                    visit.with_current(||ctx.try_reorder_downloads(w,app,target,f.queue_published,&f.upcoming,f.worker)).flatten());
                if let Some(receipt)=receipt && let Some(scope)=native_queue_scope(ctx.state) {
                    self.pending_native_reorder=Some((scope,std::time::Instant::now(),receipt));
                    self.pending_order=Some(order);
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                } else {ctx.toast(t!("Unavailable"));}
            }
            #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
            {
                ctx.send(client::Command::ReorderDownloads(order.clone()));
                self.pending_order=Some(order);
            }
        }
    }

    fn speed_card(&self, ui: &mut Ui, t: &Theme, ctx: &Ctx, now: std::time::Instant) {
        let installed = local::summarize_installed_with(ctx.local.games.iter(), |game| {
            super::is_soundtrack_app(&ctx.state, &ctx.local, game.app_id)
        });
        let total = installed.bytes();
        let installed_label = if installed.soundtracks == 0 {
            t!("{n} games · {size}", n = installed.games, size = ui::bytes(total))
        } else {
            t!("{n} games · {m} soundtracks · {size}", n = installed.games, m = installed.soundtracks, size = ui::bytes(total))
        };
        let active: Vec<&model::DownloadStatus> = running(ctx.state).collect();
        let scope = self.desktop_rate_scope(ctx.state);
        let rates = scope.as_ref().and_then(|scope| self.throughput.rates(scope, now));
        let (speed, disk) = rates.map_or((None, None), |(n, d)| (Some(n), Some(d)));
        let history = &self.throughput.history;
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                w::stat(ui, t, t!("Current speed"), &speed.map_or_else(|| "—".into(), |rate| self.rate(rate)));
                ui.add_space(28.0);
                w::stat(ui, t, t!("Disk"), &disk.map_or_else(|| "—".into(), |rate| format!("{}/s", ui::bytes(rate))));
                ui.add_space(28.0);
                w::stat(ui, t, t!("Installed"), &installed_label);
                ui.add_space(28.0);
                w::stat(ui, t, t!("Libraries"), &ctx.local.libraries.len().to_string());
            });
            ui.add_space(8.0);
            // Network speed over the last two minutes (disk speed as a fainter line).
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::hover());
            let p = ui.painter_at(rect);
            p.rect_filled(rect, t.corner_small(), t.raised);
            for i in 1..4 {
                let y = rect.top() + rect.height() * i as f32 / 4.0;
                p.hline(rect.x_range(), y, egui::Stroke::new(1.0, t.border));
            }
            let summary = TransferSummary::from_state(ctx.state);
            match summary.exit_safety(false) {
                ExitSafety::SafeToExit => {}
                ExitSafety::PublishingInProgress => {
                    let _ = resp.on_hover_text(t!("Finishing…"));
                }
                ExitSafety::ConfirmActive { keep_in_tray } => {
                    let tip = summary
                        .primary_app
                        .and_then(|id| ctx.state.app_name(id))
                        .filter(|n| !n.is_empty())
                        .map(|name| format!("{name} · {}", i18n::tr("A download is in progress")))
                        .unwrap_or_else(|| {
                            if keep_in_tray {
                                i18n::tr("Keep downloading in the tray").to_string()
                            } else {
                                i18n::tr("A download is in progress").to_string()
                            }
                        });
                    let _ = resp.on_hover_text(tip);
                }
            }
            let message = desktop_download_link_text(ctx.state.link)
                .or_else(|| summary.speed_card_message().map(str::to_string)).or_else(|| {
                all_paused(&active).then(|| t!("Paused").to_string())
            });
            if history.len() >= 2 && rates.is_some() && message.is_none() {
                let peak = history.iter().map(|(n, d)| (*n).max(*d)).max().unwrap_or(0).max(1_000_000) as f32;
                let inner = rect.shrink2(vec2(0.0, 6.0));
                let x_of = |i: usize| rect.right() - (history.len() - 1 - i) as f32 * rect.width() / (HISTORY - 1) as f32;
                let y_of = |v: u64| inner.bottom() - inner.height() * (v as f32 / peak);
                let line = |pick: fn(&(u64, u64)) -> u64| -> Vec<egui::Pos2> {
                    history.iter().enumerate().map(|(i, s)| egui::pos2(x_of(i), y_of(pick(s)))).collect()
                };
                let net = line(|s| s.0);
                // Filled area under the network line, one quad per sample.
                let fill = t.accent.gamma_multiply(0.18);
                for pair in net.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    let quad = vec![a, b, egui::pos2(b.x, rect.bottom()), egui::pos2(a.x, rect.bottom())];
                    p.add(egui::Shape::convex_polygon(quad, fill, egui::Stroke::NONE));
                }
                p.add(egui::Shape::line(line(|s| s.1), egui::Stroke::new(1.0, t.text_faint)));
                p.add(egui::Shape::line(net, egui::Stroke::new(1.5, t.accent)));
            } else {
                // Checking files (no transfer yet) shows what it is doing.
                let text = message.unwrap_or_else(|| {
                    active.first().map(|d| {
                        let rates = scope.as_ref().and_then(|scope|
                            self.throughput.row_rates(scope, d.app_id, now));
                        Self::desktop_download_activity(d, ctx.state.link, rates)
                    }).unwrap_or_default()
                });
                p.text(rect.center(), egui::Align2::CENTER_CENTER, text, w::font(12.5), t.text_faint);
            }
        });
    }

    /// Settings → Downloads (below the automatic updates switch there).
    fn settings_card(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.observe_preference_scope(ctx.state);
        if self.regions.is_none() { self.request_region_probe(ctx, false); }
        ui.add_space(10.0);
        self.region_card(ui, t, ctx);
        ui.add_space(10.0);
        let s = &mut self.settings;
        let mut cap_change = None;
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Grid::new("dl-settings").num_columns(2).spacing(vec2(32.0, 14.0)).show(ui, |ui| {

                ui.label(w::text_medium(t!("Limit bandwidth"), 14.0, t.text));
                ui.vertical(|ui| {
                    let cap_enabled = ui.add(super::settings::toggle(&mut s.limit_bandwidth));
                    let draft_id = ui.id().with(("download-cap-draft", ui.ctx().viewport_id()));
                    if !s.limit_bandwidth || cap_enabled.changed() {
                        ui.ctx().data_mut(|data| data.remove::<DesktopCapDraft>(draft_id));
                    }
                    if s.limit_bandwidth {
                        cap_change = desktop_cap_editor(ui, draft_id, s);
                    }
                });
                ui.end_row();

                ui.label(w::text_medium(t!("Allow downloads while playing"), 14.0, t.text));
                ui.add(super::settings::toggle(&mut s.while_playing));
                ui.end_row();

                ui.label(w::text_medium(t!("Only auto-update games between"), 14.0, t.text));
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add(super::settings::toggle(&mut s.schedule));
                        ui.add_enabled_ui(s.schedule, |ui| {
                            ui.add(egui::DragValue::new(&mut s.schedule_from).range(0..=23).suffix(":00"));
                            ui.label("—");
                            ui.add(egui::DragValue::new(&mut s.schedule_to).range(0..=23).suffix(":00"));
                        });
                    });
                    if s.schedule {
                        let note = if s.schedule_from == s.schedule_to {
                            t!("Equal hours block all new automatic updates.")
                        } else {
                            t!("Local time. Existing downloads continue. No scheduled wake.")
                        };
                        ui.label(w::text(note, 12.0, if s.schedule_from == s.schedule_to { t.away } else { t.text_faint }));
                    }
                });
                ui.end_row();

                ui.label(w::text_medium(t!("Show speeds in bits per second"), 14.0, t.text));
                ui.add(super::settings::toggle(&mut s.show_bits));
                ui.end_row();

                ui.label(w::text_medium(t!("Parallel connections"), 14.0, t.text));
                ui.add(egui::Slider::new(&mut s.connections, MIN_CONNECTIONS..=MAX_CONNECTIONS));
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.label(w::text(t!("Aurora measures Steam's content servers and uses the fastest one, reuses unchanged parts of games when updating, and checks every piece as it arrives."), 12.5, t.text_faint));
        });
        // Recheck after all controls: the units toggle may have changed in this pass.
        if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && let Some(draft) = cap_change
            && let Some(kib) = draft.selection(s, i18n::language(), true, false)
        {
            s.limit_kbps = kib;
        }
    }
}

impl Downloads {
    /// Every download region, measured from this PC, fastest first.
    fn region_card(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(w::text_semibold(t!("Download region"), 14.5, t.text));
                    ui.label(w::text(self.region_probe_status(ctx.state, std::time::Instant::now()).label(), 12.5, t.text_dim));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ready = region_probe_scope(ctx.state).is_some()
                        && self.region_probe.cooldown_elapsed(std::time::Instant::now());
                    ui.add_enabled_ui(ready, |ui| {
                        if w::button(ui, t, Some(icons::REFRESH), t!("Measure again"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            self.tv_refresh_regions(ctx);
                        }
                    });
                });
            });
            ui.add_space(8.0);
            let mut pick: Option<String> = None;
            let current = self.settings.region.clone();
            let catalog_request = self.region_probe.catalog_request;
            let mut option = |ui: &mut Ui, id: String, name: String, ping: Option<u32>, speed: Option<u32>, tier: Option<u8>| {
                let on = current == id;
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                let resp = ui.interact(r, ui.id().with(("download-region", catalog_request, &id)), Sense::click());
                if on || resp.hovered() {
                    ui.painter().rect_filled(r, t.corner_small(), if on { t.accent.gamma_multiply(0.16) } else { t.surface_hover });
                }
                let dot = egui::pos2(r.left() + 14.0, r.center().y);
                ui.painter().circle_stroke(dot, 6.5, egui::Stroke::new(1.5, if on { t.accent } else { t.text_faint }));
                if on {
                    ui.painter().circle_filled(dot, 3.5, t.accent);
                }
                ui.painter().text(egui::pos2(r.left() + 30.0, r.center().y), egui::Align2::LEFT_CENTER, &name, w::font_medium(13.5), t.text);
                if let Some(tier) = tier {
                    let (label, color) = match tier {
                        3 => (t!("Fastest"), t.online),
                        2 => (t!("Fast"), t.online),
                        1 => (t!("Average"), t.away),
                        _ => (t!("Slow"), t.text_faint),
                    };
                    // Speed bars + label, then the measured speed (or ping).
                    let x = r.right() - 200.0;
                    for i in 0..4u8 {
                        let bar = Rect::from_min_size(egui::pos2(x + i as f32 * 6.0, r.center().y + 5.0 - (i as f32 + 1.0) * 3.0), vec2(4.0, (i as f32 + 1.0) * 3.0));
                        ui.painter().rect_filled(bar, 1.0, if i <= tier { color } else { t.raised });
                    }
                    ui.painter().text(egui::pos2(x + 30.0, r.center().y), egui::Align2::LEFT_CENTER, label, w::font(12.5), color);
                }
                let ping_text = match (speed, ping) {
                    (Some(0), _) => t!("didn't download").to_string(),
                    (Some(kb), _) => format!("{} MB/s", ui::decimal_one(f64::from(kb as f32 / 1024.0))),
                    (None, Some(ms)) => format!("{ms} ms"),
                    (None, None) if tier.is_some() => t!("unreachable").to_string(),
                    (None, None) => String::new(),
                };
                ui.painter().text(egui::pos2(r.right() - 12.0, r.center().y), egui::Align2::RIGHT_CENTER, ping_text, w::font(12.5), t.text_dim);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    pick = Some(id);
                }
            };
            option(ui, "auto".into(), t!("Automatic (recommended)").to_string(), None, None, None);
            match &self.regions {
                None if !region_online(ctx.state) => { ui.label(w::text(t!("Offline"), 12.5, t.text_faint)); }
                None => {
                    let status = self.region_probe_status(ctx.state, std::time::Instant::now());
                    ui.label(w::text(status.label(), 12.5, t.text_faint));
                }
                Some(list) if list.is_empty() => {
                    ui.label(w::text(RegionProbeStatus::Empty.label(), 12.5, t.text_faint));
                }
                Some(list) => {
                    // The whole list, fastest first (no tiny scroll box).
                    for r in list {
                        let id = if r.cell_id == 0 { format!("host:{}", r.host) } else { r.cell_id.to_string() };
                        option(ui, id, r.name.clone(), r.ping_ms, r.speed_kbps,
                            r.speed_kbps.filter(|&speed| speed > 0).map(|_| r.speed_tier()));
                    }
                }
            }
            if let Some(id) = pick {
                self.settings.region = id;
                self.sync_limits(ctx);
            }
        });
    }
}

/// "auto", a Steam cell id, or "host:<name>" for a partner CDN.
fn region_command(region: &str) -> client::Command {
    let (cell_id, host) = region_target(region);
    client::Command::DownloadRegion { cell_id, host }
}

fn region_target(region: &str) -> (Option<u32>, Option<String>) {
    let trimmed = region.trim();
    match trimmed.strip_prefix("host:") {
        Some(host) => {
            let host = host.trim();
            (None, (!host.is_empty()).then(|| host.to_owned()))
        }
        None => (trimmed.parse::<u32>().ok().filter(|&id| id > 0), None),
    }
}

fn row(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app_id: u32, name: &str, status: &str, size: &str, pending: bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(rect, t.corner(), w::mix(t.surface, t.surface_hover, hover));
    // Click opens the game; right-click has Steam's usual actions.
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        ctx.navigate("library", Some(app_id.to_string()));
    }
    resp.context_menu(|ui| {
        ui.set_min_width(220.0);
        let mut go = |ui: &mut Ui, icon: &str, label: &str, arg: String| {
            if ui.button(format!("{icon}   {label}")).clicked() {
                ctx.navigate("library", Some(arg));
                ui.close();
            }
        };
        go(ui, icons::BOOKS, t!("Open game page"), app_id.to_string());
        go(ui, icons::NOTE, t!("See what's new"), format!("news:{app_id}"));
        go(ui, icons::SHIELD, t!("Verify game files"), format!("verify:{app_id}"));
        go(ui, icons::SLIDERS, t!("Properties…"), format!("props:{app_id}"));
        if ui.button(format!("{}   {}", icons::FOLDER, t!("Browse local files"))).clicked() {
            if let Some(g) = ctx.local.games.iter().find(|g| g.app_id == app_id) {
                local::open_folder(&g.install_dir);
            }
            ui.close();
        }
    });
    let img = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(116.0, 54.0));
    w::image_or_skeleton(ui, t, img, &art::header(app_id), t.corner_small());
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(egui::pos2(img.right() + 16.0, rect.top()), rect.max - vec2(14.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
    c.vertical(|ui| {
        ui.add_space(14.0);
        ui.label(w::text_semibold(name, 15.0, t.text));
        ui.label(w::text(format!("{status}  ·  {size}"), 12.5, if pending { t.away } else { t.text_dim }));
    });
    c.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if pending {
            if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update"), w::Kind::Primary, w::Size::Sm).clicked() && !ctx.request(&format!("update:{app_id}")) {
                // No library to ask (turned off): its page does it.
                ctx.navigate("library", Some(format!("update:{app_id}")));
            }
        } else if w::button(ui, t, Some(icons::NOTE), t!("What's new"), w::Kind::Ghost, w::Size::Sm).clicked() {
            ctx.navigate("library", Some(format!("news:{app_id}")));
        }
    });
    ui.add_space(8.0);
}

/// Things that didn't stop the download but are worth knowing, like a part
/// of the game the account's license doesn't include (Steam skips those too).
fn notes(ui: &mut Ui, t: &Theme, d: &model::DownloadStatus) {
    if d.notes.is_empty() {
        return;
    }
    let text = if d.notes.len() == 1 {
        t!("1 part of this game was skipped: {why}", why = d.notes[0])
    } else {
        t!("{n} parts of this game were skipped (your license doesn't include them)", n = d.notes.len())
    };
    ui.label(w::text(format!("{}  {text}", ui::icons::INFO), 12.0, t.text_faint)).on_hover_text(d.notes.join("\n"));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod held_ui {
    use super::*;
    use crate::builtin::library::install_storage;
    use client::download::held::{Action, Queue, Reason, Row, Step};

    // A dequeued job can own the app before its first progress event.
    pub(crate) fn worker_active(state: &client::State, id: model::AppId) -> bool {
        state.held.worker().is_some_and(|(app, _)| app == id)
    }

    fn settled<'a>(worker: bool, queued: bool, mut rows: impl Iterator<Item = &'a model::DownloadStatus>) -> bool {
        !worker && !queued && rows.all(|d| d.phase == model::DownloadPhase::Done && d.error.is_none())
    }

    pub(super) fn all_clear(state: &client::State) -> bool {
        state.online() && state.held.is_empty() && warning(&state.held).is_none()
            && settled(state.held.worker().is_some(), !state.download_queue.is_empty(), state.downloads.values())
    }

    #[test]
    fn queue_is_not_clear_until_the_last_success() {
        use model::{DownloadPhase as P, DownloadStatus};
        let mut d = DownloadStatus { phase: P::Done, ..Default::default() };
        assert!(settled(false, false, [&d].into_iter()));
        assert!(!settled(true, false, std::iter::empty()));
        assert!(!settled(false, true, [&d].into_iter()));
        d.error = Some("offline".into());
        assert!(!settled(false, false, [&d].into_iter()));
        d.error = None;
        for phase in [P::Preparing, P::Downloading, P::Verifying, P::Finishing, P::Failed] {
            d.phase = phase;
            assert!(!settled(false, false, [&d].into_iter()));
        }
    }

    // Transfer controls must not target a retired worker or a publishing job.
    pub(crate) fn active_controls(d: &model::DownloadStatus, worker: Option<(model::AppId, u64)>) -> bool {
        transfer_controls(d, worker, true).any()
    }

    pub(crate) fn activity(d: &model::DownloadStatus) -> &'static str {
        if d.phase == model::DownloadPhase::Finishing { "Finishing…" } else { d.activity() }
    }

    #[test]
    fn publish_is_neither_paused_nor_cancellable() {
        use model::{DownloadPhase as P, DownloadStatus};
        let mut d = DownloadStatus { app_id: 9, paused: true, ..Default::default() };
        for phase in [P::Preparing, P::Checking, P::Downloading] {
            d.phase = phase;
            assert!(active_controls(&d, Some((9, 1))));
            assert!(!active_controls(&d, Some((10, 1))));
            assert!(!active_controls(&d, None));
            assert_eq!(activity(&d), "Paused");
        }
        d.phase = P::Verifying;
        assert!(active_controls(&d, None));
        for phase in [P::Queued, P::Failed, P::Done, P::Finishing] {
            d.phase = phase;
            assert!(!active_controls(&d, Some((9, 1))));
        }
        assert_eq!(activity(&d), "Finishing…");
    }

    pub(crate) fn warning(queue: &Queue) -> Option<&'static str> {
        if queue.unreadable {
            Some(t!("Cannot read the saved queue. Changes will not be saved."))
        } else if queue.unsaved {
            Some(t!("Queue not saved. Canceled downloads may return after restart."))
        } else if queue.damaged {
            Some(t!("Some saved entries could not be read. They have been kept."))
        } else {
            None
        }
    }

    pub(crate) fn pause_error(queue: &Queue, id: model::AppId) -> Option<String> {
        if queue.paused_for_game(id) { return Some(t!("Downloads paused while you play").to_owned()); }
        let (_, error) = queue.paused.filter(|(app, _)| *app == id)?;
        Some(format!("{} · {}  {}", t!("Paused"), install_storage::message(error), t!("Resume checks the original drive. Cancel may delete partial files.")))
    }

    #[derive(Clone, Copy)]
    struct Seen {
        frame: u64,
        owner: model::SteamId,
        big_picture: bool,
        stamp: Option<crate::odin_resume::InputStamp>,
        focused: bool,
    }

    impl Seen {
        fn continues(self, next: Self) -> bool {
            self.owner == next.owner && self.big_picture == next.big_picture && self.focused && next.focused
                && self.stamp == next.stamp && (self.frame..=self.frame.saturating_add(1)).contains(&next.frame)
        }
    }

    #[cfg(test)]
    #[test]
    fn confirmation_requires_same_account_mode_focus_frame_and_wake() {
        let (input, change) = crate::odin_resume::Input::test_pair();
        let old = Seen { frame: 12, owner: 50, focused: true, big_picture: true, stamp: Some(input.stamp()) };
        assert!(old.continues(Seen { frame: 13, ..old }));
        assert!(!old.continues(Seen { frame: 14, ..old }));
        assert!(!old.continues(Seen { owner: 51, ..old }));
        assert!(!old.continues(Seen { big_picture: false, ..old }));
        assert!(!old.continues(Seen { focused: false, ..old }));
        change(crate::odin_resume::Action::PrepareForSleep);
        change(crate::odin_resume::Action::Resume);
        assert!(!old.continues(Seen { stamp: Some(input.stamp()), ..old }));
    }

    pub(crate) struct Visit {
        pub id: u64,
        seen: Seen,
        pub(super) continued: bool,
        input: Option<crate::odin_resume::Input>,
    }

    // A page that did not draw this frame must not retain an in-flight
    // authorization, even when a response is still waiting in the channel.
    pub(crate) fn finish(ctx: &egui::Context, state: &client::State) {
        if state.held.is_empty() { return; }
        let frame = ctx.cumulative_frame_nr();
        let key = egui::Id::unique("download-confirmation-view");
        ctx.data_mut(|d| {
            if d.get_temp::<Seen>(key).is_some_and(|previous| previous.frame != frame) {
                d.remove::<Seen>(key);
                state.held.leave();
            }
        });
    }

    pub(crate) fn enter(ctx: &egui::Context, state: &client::State, big_picture: bool) -> Visit {
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(egui::Id::NULL));
        let seen = Seen {
            frame: ctx.cumulative_frame_nr(), owner: state.steam_id, big_picture,
            stamp: input.as_ref().map(|i| i.stamp()),
            focused: crate::bigpicture::handoff::focused(ctx) && !exit_review_owns_input(ctx),
        };
        let key = egui::Id::unique("download-confirmation-view");
        let continued = ctx.data_mut(|d| {
            let old = d.get_temp::<Seen>(key);
            d.insert_temp(key, seen);
            old.is_some_and(|last| last.continues(seen))
        });
        if !continued { state.held.leave(); }
        Visit { id: state.held.visit(), seen, input, continued }
    }

    impl Visit {
        // The worker ticket changes even when the same app starts again.
        // Changing from Pause to Resume must also interrupt a held click.
        pub(super) fn control_key(
            &self, d: &model::DownloadStatus, worker: Option<(model::AppId, u64)>,
        ) -> (model::SteamId, u64, model::AppId, Option<u64>, bool, bool) {
            let job = worker.filter(|(id, _)| *id == d.app_id).map(|(_, job)| job);
            (self.seen.owner, self.id, d.app_id, job, d.verifying(), d.paused)
        }

        // True only means we invoked the nonblocking sender in this visit.
        // Only an engine event can confirm a queue change.
        pub(super) fn with_current<T>(&self,call:impl FnOnce()->T)->Option<T>{
            if !self.seen.focused || self.seen.owner==0 {return None;}
            if let (Some(input),Some(stamp))=(&self.input,self.seen.stamp) {
                input.if_current(stamp,call)
            } else {Some(call())}
        }

        pub(crate) fn send(&self, cmd: client::Command, enqueue: impl FnOnce(client::Command)) -> bool {
            if !self.seen.focused || self.seen.owner == 0 { return false; }
            if let (Some(input), Some(stamp)) = (&self.input, self.seen.stamp) {
                input.if_current(stamp, || enqueue(cmd)).is_some()
            } else {
                enqueue(cmd);
                true
            }
        }
    }

    #[test]
    fn queue_snapshot_ends_drag_even_when_app_ids_match() {
        let mut page = Downloads::new(Default::default());
        page.pending_order = Some(vec![42, 17]);
        page.dragging = Some(17);
        let old = page.queue_revision;
        page.invalidate_queue();
        assert_ne!(old, page.queue_revision);
        assert!(page.pending_order.is_none());
        assert!(page.dragging.is_none());
    }

    #[cfg(test)]
    fn sample_visit() -> (Visit, impl Fn(crate::odin_resume::Action)) {
        let (input, change) = crate::odin_resume::Input::test_pair();
        let seen = Seen { frame: 20, owner: 9, focused: true, big_picture: false, stamp: Some(input.stamp()) };
        (Visit { id: 4, input: Some(input), seen, continued: true }, change)
    }

    #[test]
    fn transfer_click_follows_one_worker_and_one_button() {
        use model::{DownloadPhase, DownloadStatus};
        let (mut visit, _change) = sample_visit();
        let mut d = DownloadStatus { app_id: 17, phase: DownloadPhase::Downloading, ..Default::default() };
        let job = Some((17, 20));
        let key = visit.control_key(&d, job);
        d.downloaded = 200;
        assert_eq!(key, visit.control_key(&d, job));
        assert_ne!(key, visit.control_key(&d, Some((17, 21))));
        d.paused = true;
        assert_ne!(key, visit.control_key(&d, job));
        d.paused = false;
        d.phase = DownloadPhase::Verifying;
        assert_ne!(key, visit.control_key(&d, job));
        d.phase = DownloadPhase::Downloading;
        visit.id += 1;
        assert_ne!(key, visit.control_key(&d, job));
    }

    #[test]
    fn queue_input_rejects_late_cancel_and_accepts_fresh_resume() {
        use client::Command;
        use crate::odin_resume::Action;
        let (mut visit, change) = sample_visit();
        let mut accepted = 0;
        let mut enqueue = |_| accepted += 1;
        change(Action::PrepareForSleep);
        assert!(!visit.send(Command::CancelDownload { app_id: 17 }, &mut enqueue));
        visit.seen.stamp = visit.input.as_ref().map(|i| i.stamp());
        assert!(!visit.send(Command::PauseDownload { app_id: 17 }, &mut enqueue));
        change(Action::Resume);
        assert!(!visit.send(Command::ReorderDownloads(vec![17, 42]), &mut enqueue));
        visit.seen.stamp = visit.input.as_ref().map(|i| i.stamp());
        assert!(visit.send(Command::ResumeDownload { app_id: 17 }, &mut enqueue));
        visit.seen.focused = false;
        assert!(!visit.send(Command::CancelVerify { app_id: 17 }, &mut enqueue));
        assert_eq!(accepted, 1);
    }

    /// Presentation source, independent of AppID, label text and the current menu step.
    #[derive(Clone, Copy)]
    pub(crate) enum CardSource<'a> {
        Transfer(&'a Row),
        SkipPolicy(model::AppId),
    }

    pub(crate) struct View<'a> {
        pub source: CardSource<'a>,
        pub ticket: u64,
        pub row_id: u64,
        pub title: String,
        pub detail: String,
        pub location: String,
        pub buttons: Vec<(Action, &'static str)>,
    }

    /// Unknown backend details may contain a path, account name, or opaque
    /// identifier. They are not user-facing reasons. Known failures retain
    /// the existing localized, structured classification and safe parameters.
    fn held_error(raw: &str) -> String {
        super::format_download_error(raw)
    }

    pub(crate) fn hold_reason(reason: &Reason) -> String {
        match reason {
            Reason::Saved => t!("Waiting for the library or automatic downloads").to_string(),
            Reason::PausedFailure(reason) => {
                let text = t!("Download failed while paused. Review before resuming.");
                reason.as_ref().map_or_else(|| text.to_owned(), |r| format!("{}  {}", text, held_error(r)))
            }
            Reason::Paused => t!("Paused").to_string(),
            Reason::Legacy => t!("Original location unverified. Remove this task and choose a library again.").to_string(),
            Reason::ReleaseChanged => t!("Version changed or skipped. Check automatic updates or choose a new download.").to_string(),
            Reason::NotReady => t!("Check your connection, game access and pending file operations.").to_string(),
            Reason::Storage(text) | Reason::Transfer(text) => held_error(text),
        }
    }

    #[test]
    fn w113_held_metadata_failure_retains_localized_reason_and_redacts_near_matches() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let exact = super::MANUAL_METADATA_FAILURE_MESSAGE;
            let shown = hold_reason(&Reason::Transfer(exact.into()));
            assert_eq!(shown, "无法从 Steam 获取当前应用元数据。请在下载页面重试。");
            let paused = hold_reason(&Reason::PausedFailure(Some(exact.into())));
            assert!(paused.contains(shown.as_str()));
            let secret = "opaque-custom-account-or-ticket-23873";
            for raw in [format!("{exact} {secret}"), format!("{secret} {exact}")] {
                let result = hold_reason(&Reason::Transfer(raw));
                assert_eq!(result, t!("The last download did not finish."));
                assert!(!result.contains(secret));
            }
        });
    }

    #[test]
    fn w112_held_reason_keeps_known_errors_but_never_echoes_unknown_details() {
        let secret = "opaque-custom-account-or-ticket-23873";
        for reason in [
            Reason::Transfer(secret.into()), Reason::Storage(secret.into()),
            Reason::PausedFailure(Some(secret.into())),
        ] {
            let shown = hold_reason(&reason);
            assert!(!shown.is_empty() && !shown.contains(secret));
        }
        assert_eq!(hold_reason(&Reason::Transfer("connection reset by peer".into())),
            super::format_download_error("connection reset by peer"));
        assert_eq!(hold_reason(&Reason::Storage("ENOSPC".into())),
            super::format_download_error("ENOSPC"));
    }

    pub(crate) fn failure_detail(error: &str) -> String {
        super::format_download_error(error)
    }

    #[test]
    fn w52_held_and_paused_use_exact_auth_notices_and_hide_near_matches() {
        crate::builtin::with_language(i18n::Lang::English, || {
            for receipt in [super::PROXY_AUTH_NOTICE, super::CDN_AUTH_TERMINAL_NOTICE] {
                let expected = super::format_download_error(receipt);
                assert_eq!(hold_reason(&Reason::Transfer(receipt.into())), expected);
                let prefix = t!("Download failed while paused. Review before resuming.");
                assert_eq!(
                    hold_reason(&Reason::PausedFailure(Some(receipt.into()))),
                    format!("{prefix}  {expected}")
                );
                for raw in [
                    format!("{receipt} opaque-proxy-addr"),
                    format!("C:/staging/opaque-proxy-addr/{receipt}"),
                ] {
                    for reason in [Reason::Transfer(raw.clone()), Reason::PausedFailure(Some(raw))] {
                        let shown = hold_reason(&reason);
                        assert!(!shown.contains(expected.as_str()), "{shown}");
                        assert!(!shown.contains("opaque-proxy-addr"), "{shown}");
                    }
                }
            }
        });
    }

    #[test]
    fn failure_detail_normalizes_cancelled_and_blank_reasons() {
        for raw in ["cancelled", "canceled", " Cancelled ", "CANCELED"] {
            assert_eq!(failure_detail(raw), t!("Download canceled."));
        }
        assert_eq!(failure_detail("   "), t!("The last download did not finish."));
    }

    fn view<'a>(state: &client::State, row: &'a Row, visit: u64) -> View<'a> {
        let req = &row.request;
        let title = format!("{}  #{}", state.app_name(req.app_id).unwrap_or_default(), req.app_id);
        let mut location = req.library.display().to_string();
        let (detail, buttons) = match row.step(visit) {
            Step::Review(target) => {
                let (canonical, mount) = target.location();
                location = format!("{} → {}   [{}]", location, canonical.join("steamapps/common").join(target.folder()).display(), mount.display());
                (t!("Check the drive and folder. Some data may need to be downloaded again.").to_string(),
                    vec![(Action::Back, t!("Back")), (Action::Confirm, t!("Confirm and queue"))])
            }
            Step::Removing => (t!("Remove the task and keep its files?").to_string(),
                vec![(Action::Back, t!("Back")), (Action::Remove, t!("Remove task"))]),
            Step::Idle => {
                let reason = hold_reason(&row.reason);
                let mut buttons = Vec::new();
                if req.target.is_some() {
                    let primary = match &row.reason {
                        Reason::Transfer(_) => t!("Retry / Resume"),
                        Reason::Paused => t!("Resume"),
                        _ => t!("Review location"),
                    };
                    buttons.push((Action::Review, primary));
                }
                buttons.push((Action::AskRemove, t!("Remove task")));
                (reason, buttons)
            }
        };
        let detail = if row.commit_failed {
            format!("{}  {}", t!("Could not save. The task is still on hold. Try again."), detail)
        } else { detail };
        View { source: CardSource::Transfer(row), title, detail, location, buttons, ticket: row.ticket, row_id: row.row_id }
    }

    pub(crate) fn cards(state: &client::State, visit: u64) -> impl Iterator<Item = View<'_>> + '_ {
        let held = &state.held;
        let rows = held.rows.iter().map(move |row| view(state, row, visit));
        let skipped = held.skipped().map(move |item| {
            let title = format!("{}  #{}", state.app_name(item.app_id).unwrap_or_default(), item.app_id);
            let location = item.releases.iter().map(|r| format!("{} · #{}", r.branch, r.build_id))
                .collect::<Vec<_>>().join("  /  ");
            let (detail, buttons) = if item.confirming(visit) {
                (t!("Clear all skips for this game? Canceled tasks stay removed. The next check may download an update."),
                    vec![(Action::Back, t!("Back")), (Action::Enable, t!("Resume automatic updates"))])
            } else {
                let reason = if !item.unknown {
                    t!("Skipped versions are listed below. Other verified versions can update automatically.")
                } else {
                    t!("Canceled version unknown. Automatic updates for this game are paused.")
                };
                (reason, vec![(Action::AskEnable, t!("Resume automatic updates"))])
            };
            let detail = if item.commit_failed { format!("{}  {}", t!("Could not save. The task is still on hold. Try again."), detail) }
                else { detail.to_owned() };
            View { source: CardSource::SkipPolicy(item.app_id), title, detail, location, buttons, ticket: item.ticket, row_id: item.row_id }
        });
        rows.chain(skipped)
    }

    pub(super) fn desktop(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, visit: &Visit) {
        let held = &ctx.state.held;
        let mut send = None;
        if let Some(msg) = warning(held) {
            ui.label(w::text(msg, 14.0, t.danger));
            if held.unsaved && !held.unreadable && ui.push_id(("save-queue", visit.id), |ui| {
                w::button(ui, t, None, t!("Retry saving"), w::Kind::Ghost, w::Size::Sm)
            }).inner.clicked() {
                send = Some(client::Command::RetryQueueSave);
            }
        }
        if !held.is_empty() {
            w::section(ui, t, t!("Downloads on hold"), None);
        }
        for card in cards(ctx.state, visit.id) {
            ui.push_id(("held", visit.id, card.ticket), |ui| {
                w::card(t).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(w::text_bold(&card.title, 16.0, t.text));
                    ui.label(w::text(&card.detail, 14.0, t.text));
                    ui.label(w::text(&card.location, 13.0, t.text_dim));
                    ui.horizontal_wrapped(|ui| {
                        for (action, label) in card.buttons {
                            let button = ui.push_id(std::mem::discriminant(&action), |ui| {
                                w::button(ui, t, None, label, w::Kind::Ghost, w::Size::Sm)
                            });
                            if button.inner.clicked() {
                                send = Some(client::Command::HeldDownload { ticket: card.ticket, visit: visit.id, action });
                            }
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        if let Some(cmd) = send { visit.send(cmd, |cmd| ctx.send(cmd)); }
    }
}

// Only new automatic queue admissions are subject to this window. Never send
// pause/resume here: a queued request may be manual or explicitly paused.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DownloadSettings {
    fn auto_window(&self) -> Option<(u8, u8)> {
        self.schedule.then_some((self.schedule_from, self.schedule_to))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_local_hm(local_hm: &str) -> Option<(u8, u8)> {
    let (h, m) = local_hm.split_once(':')?;
    if !(1..=2).contains(&h.len()) || m.len() != 2 {
        return None;
    }
    if !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour = h.parse::<u8>().ok()?;
    let minute = m.parse::<u8>().ok()?;
    (hour < 24 && minute < 60).then_some((hour, minute))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn admits_update(window: Option<(u8, u8)>, local_hm: &str) -> bool {
    let Some((start, end)) = window else { return true };
    if start >= 24 || end >= 24 { return false; }
    let Some((hour, _minute)) = parse_local_hm(local_hm) else { return false };
    if start <= end {
        (start..end).contains(&hour)
    } else {
        hour >= start || hour < end
    }
}

// Check a deferred scan at a local hour boundary without maintaining a
// per-frame clock or an OS wake alarm. Re-evaluate local time there for DST.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn next_update_check(window: (u8, u8), hm: &str, seconds_remaining: u64) -> Option<u64> {
    if window.0 >= 24 || window.1 >= 24 || window.0 == window.1 {
        return None;
    }
    let (_hour, minute) = parse_local_hm(hm)?;
    if !(1..=60).contains(&seconds_remaining) {
        return None;
    }
    Some((59 - minute as u64) * 60 + seconds_remaining)
}

// The desktop sliders store arbitrary values. A controller step should
// move to the next strictly higher/lower preset, even between presets.
pub(crate) fn download_step(presets: &[u32], current: u32, delta: i32) -> u32 {
    if delta == 0 { return current; }
    if delta < 0 {
        presets.iter().rev().copied().find(|v| *v < current).unwrap_or(current)
    } else if let Some(next) = presets.iter().copied().find(|v| *v > current) {
        next
    } else if delta > 1 {
        presets.first().copied().unwrap_or(current)
    } else {
        current
    }
}

/// Publish a local pending request or cancellation latch only after the
/// transport admitted that exact receipt. The actor event remains authoritative.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn record_integrity_admission<T>(
    receipt: T,
    admit: impl FnOnce(&T) -> bool,
    publish: impl FnOnce(T),
) -> bool {
    if !admit(&receipt) { return false; }
    publish(receipt);
    true
}

#[cfg(test)]
mod w52_integrity_admission_tests {
    use super::record_integrity_admission;

    #[test]
    fn definite_rejection_preserves_existing_receipts_and_allows_fresh_retry() {
        let mut pending = std::collections::HashMap::from([(7, (4, 10))]);
        let mut cancelled = vec![(4, 8)];
        // A failed enqueue can neither replace the existing request nor add
        // a false cancellation receipt, so both affordances remain retryable.
        assert!(!record_integrity_admission((4, 11), |r| {
            assert_eq!(*r, (4, 11));
            false
        }, |r| { pending.insert(7, r); }));
        assert_eq!(pending.get(&7), Some(&(4, 10)));
        assert!(!record_integrity_admission((4, 11), |_| false, |t| cancelled.push(t)));
        assert_eq!(cancelled, vec![(4, 8)]);
        assert!(record_integrity_admission((4, 12), |r| *r == (4, 12),
            |r| { pending.insert(7, r); }));
        assert!(record_integrity_admission((4, 12), |t| *t == (4, 12),
            |t| cancelled.push(t)));
        assert_eq!(pending.get(&7), Some(&(4, 12)));
        assert_eq!(cancelled, vec![(4, 8), (4, 12)]);
    }
}

#[cfg(test)]
mod download_policy_tests {
    use super::*;

    #[test]
    fn w3_cancel_review_requires_fresh_contiguous_frame() {
        assert!(!review_actionable(10, 10, 10));
        assert!(review_actionable(10, 10, 11));
        assert!(review_actionable(10, 11, 11));
        assert!(!review_actionable(10, 11, 13));
        assert!(!review_actionable(10, 12, 11));
    }

    #[test]
    fn w3_result_keys_do_not_turn_a_path_or_game_id_into_an_auth_failure() {
        for (raw, expected) in [("HTTP 401", Some(401)), ("HTTP status 403", Some(403)),
            ("HTTP status client error (403 Forbidden) for url (https://example.invalid/401)", Some(403)),
            ("download failed: HTTP status client error (403 Forbidden)", Some(403)),
            (CDN_AUTH_TERMINAL_NOTICE, Some(403)),
            ("HTTP 4030", None), ("id 40103", None), ("disk path /tmp/403", None),
            ("request for url (https://example.invalid/403)", None),
            ("disk path /tmp/HTTP 403", None), ("HTTP 403/opaque", None),
            ("disk path /tmp/HTTP status client error (403 Forbidden)", None)] {
            assert_eq!(http_access_code(raw), expected, "{raw}");
        }
        assert!(cancelled_result(" Download CANCELLED. "));
        assert!(cancelled_result("canceled"));
        assert!(!cancelled_result("retry cancelled game"));
    }

    #[test]
    fn w127_cancel_is_neutral_but_an_ordinary_failure_with_the_same_text_is_not() {
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(download_finish_notice(&client::DownloadFinishError::Cancelled, Some("FTL")), t!("Download canceled."));
            for error in ["cancelled", "connection reset by peer"] {
                let failure = client::DownloadFinishError::Failed(error.into());
                assert!(download_finish_notice(&failure, Some("FTL")).starts_with("FTL: download failed."));
                assert!(download_finish_notice(&failure, None).starts_with("Download failed:"));
            }
        });
    }

    #[test]
    fn w3_cancel_review_binds_target_kind_and_ignores_demo_or_signed_out() {
        use model::{DownloadPhase, DownloadStatus};
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let id = 42;
        state.downloads.insert(id, DownloadStatus { app_id: id, phase: DownloadPhase::Verifying, ..Default::default() });
        let live = DesktopCancelReview::current(&state, id, CancelRow::Verify, 10).unwrap();
        assert!(matches!(live.command(), client::Command::CancelVerify { app_id: 42 }));
        assert!(DesktopCancelReview::current(&state, id, CancelRow::Queued, 10).is_none());
        assert!(DesktopCancelReview::current(&state, id, CancelRow::Transfer { paused: false }, 10).is_none());
        state.account = "demo".into();
        assert!(DesktopCancelReview::current(&state, id, CancelRow::Verify, 11).is_none());
        state.account.clear();
        state.steam_id = 0;
        assert!(DesktopCancelReview::current(&state, id, CancelRow::Verify, 11).is_none());
    }

    #[test]
    fn w3_queue_rejects_stale_indices_and_allows_second_to_front() {
        use QueueMove::*;
        assert_eq!(reorder_queue(&[1, 2, 3], Front(1)), Some(vec![2, 1, 3]));
        assert_eq!(reorder_queue(&[1], Down(usize::MAX)), None);
        assert_eq!(reorder_queue(&[], Down(0)), None);
    }

    #[test]
    fn w3_throughput_ignores_stale_offline_network_and_terminal_or_paused_rows() {
        use model::{DownloadPhase as P, DownloadStatus as D};
        let row = |phase, paused, speed, disk_speed| D { phase, paused, speed, disk_speed, ..Default::default() };
        let rows = [row(P::Downloading, false, 5, 3), row(P::Checking, false, 999, 2),
            row(P::Verifying, false, 999, 0),
            row(P::Downloading, true, 900, 900), row(P::Failed, false, 90, 90)];
        assert_eq!(throughput_now(rows.iter(), true), (5, 5));
        let failed_early = D { error: Some("stopped".into()), ..row(P::Downloading, false, 123, 456) };
        let stale = [failed_early, row(P::Preparing, false, 987, 654), row(P::Done, false, 8, 8)];
        assert_eq!(throughput_now(rows.iter().chain(stale.iter()), true), (5, 5));
        assert_eq!(throughput_now(stale.iter(), true), (0, 0));
        assert_eq!(live_rates(&row(P::Finishing, false, 75, 9), true), (0, 9));
        assert_eq!(throughput_now(rows.iter(), false), (0, 5));
        assert_eq!(throughput_now([&row(P::Downloading, false, u64::MAX, u64::MAX), &rows[0]].into_iter(), true), (u64::MAX, u64::MAX));
    }

    #[test]
    fn w52_desktop_download_rates_follow_job_pause_phase_and_link_lifetime() {
        use model::DownloadPhase::{Checking, Downloading};
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let active = DesktopRateScope { owner: 7, epoch: 3, link: client::Link::Online,
            worker: Some((11, 5)), rows: vec![(11, Downloading, false), (12, Downloading, false)] };
        let mut rates = DesktopThroughput::default();
        rates.set_scope(Some(active.clone()));
        rates.record(11, at(0), (90, 9));
        assert_eq!(rates.rates(&active, at(0)), None); // row 12 not observed
        rates.record(12, at(0), (30, 3));
        rates.record(11, at(1000), (99, 9));
        assert_eq!(rates.rates(&active, at(1000)), Some((129, 12)));
        assert_eq!(rates.history.len(), 2);

        let mut paused = active.clone();
        paused.rows[0].2 = true;
        let first_revision = rates.revision;
        rates.set_scope(Some(paused.clone()));
        assert_ne!(rates.revision, first_revision);
        assert_eq!(rates.row_rates(&paused, 11, at(1010)), Some((0, 0)));
        rates.set_scope(Some(active.clone()));
        assert_eq!(rates.row_rates(&active, 11, at(1020)), None);
        assert!(rates.history.is_empty());

        let verifying = DesktopRateScope { rows: vec![(11, Checking, false)], ..active.clone() };
        rates.set_scope(Some(verifying.clone()));
        rates.record(11, at(1200), (0, 19));
        assert_eq!(rates.rates(&verifying, at(1200)), Some((0, 19)));

        let successor = DesktopRateScope { worker: Some((12, 6)),
            rows: vec![(12, Downloading, false)], ..active.clone() };
        assert_eq!(rates.rates(&successor, at(1201)), None); // paint can't certify it
        rates.set_scope(Some(successor.clone()));
        rates.record(11, at(1201), (99, 9)); // retired head
        assert!(rates.history.is_empty());
        rates.record(12, at(1202), (5, 2));
        assert_eq!(rates.rates(&successor, at(1202)), Some((5, 2)));

        let offline = DesktopRateScope { link: client::Link::Offline, ..successor.clone() };
        rates.set_scope(Some(offline.clone()));
        rates.record(12, at(1250), (99, 1)); // disk only while offline
        assert_eq!(rates.rates(&offline, at(1250)), Some((0, 1)));
        rates.set_scope(Some(successor.clone()));
        assert_eq!(rates.rates(&successor, at(1300)), None);
        assert!(rates.history.is_empty());
        for second in 0..125 {
            rates.record(12, at(1300 + second * 1000), (2, 1));
        }
        assert_eq!(rates.history.len(), 120);
        assert_eq!(rates.rates(&successor, at(1300 + 127_000)), None);
    }

    #[test]
    fn m26c_worker_rate_window_retires_peak_and_eta_witness_until_post_boundary_ticks() {
        use model::{DownloadPhase as P, DownloadStatus as D};
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut graph = NativeThroughputHistory::default();
        let mut tick = D { phase: P::Downloading, downloaded: 900, disk_done: 700, ..D::default() };
        graph.record_status(at(0), &tick, (4000, 3000), false);
        assert_eq!(graph.view(at(0), false).peak, Some(4000));

        graph.pause_boundary(at(1), true);
        graph.pause_boundary(at(2), false);
        graph.record_status(at(500), &tick, (4000, 3000), false);
        for ms in 501..520 { graph.record_status(at(ms), &tick, (4000, 3000), false); }
        assert_eq!(graph.view(at(519), false).rates, None);
        for n in 1..9 {
            graph.record_status(at(500 + n * 500), &tick, (4000, 3000), false);
            assert_eq!(graph.view(at(500 + n * 500), false).peak, None);
        }
        tick.downloaded += 10;
        // A positive write sample is independent of the disk progress total.
        graph.record_status(at(5000), &tick, (21, 7), false);
        assert_eq!(graph.view(at(5000), false).rates, Some((21, 7)));
        assert_eq!(graph.view(at(5000), false).peak, Some(21));

        tick.downloaded = 4;
        graph.record_status(at(5500), &tick, (9000, 8000), false);
        assert_eq!(graph.view(at(5500), false).rates, None);
        assert_eq!(graph.view(at(5500), false).peak, None);
        graph.record_status(at(5499), &tick, (9999, 9999), false);
        assert!(graph.view(at(5500), false).net.is_empty());
        tick.phase = P::Checking;
        graph.record_status(at(6000), &tick, (0, 8000), false);
        assert_eq!(graph.view(at(6000), false).rates, None);
        graph.record_status(at(12_000), &tick, (0, 8000), false);
        assert_eq!(graph.view(at(12_000), false).peak, None);
    }

    #[test]
    fn w53_m43f_native_rate_clock_rollback_retires_window_until_fresh_ticks() {
        use model::{DownloadPhase as P, DownloadStatus as D};
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut tick = D { phase: P::Downloading, downloaded: 100, disk_done: 50, ..D::default() };
        let mut history = NativeThroughputHistory::default();

        history.observe_local_clock(at(8_000));
        history.record_status(at(8_000), &tick, (50, 30), false);
        assert_eq!(history.view(at(8_000), false).rates, Some((50, 30)));
        // Read-before-poll must also hide a future window.
        assert_eq!(history.view(at(500), false).rates, None);
        history.observe_local_clock(at(500));
        assert_eq!(history.view(at(8_000), false).rates, None);
        assert_eq!(history.view(at(8_000), false).peak, None);

        for n in 0..9 {
            let now = at(500 + n * 500);
            history.observe_local_clock(now);
            history.record_status(now, &tick, (50, 30), false);
            assert_eq!(history.view(now, false).rates, None);
        }
        tick.downloaded += 10;
        let now = at(5_000);
        history.observe_local_clock(now);
        history.record_status(now, &tick, (11, 7), false);
        assert_eq!(history.view(now, false).rates, Some((11, 7)));
        // An out-of-order receipt is not a trusted local clock observation.
        history.record_status(at(4_999), &tick, (999, 999), false);
        assert_eq!(history.view(now, false).rates, Some((11, 7)));
        assert_eq!(history.view(at(7_001), false).rates, None);
    }

    #[test]
    fn m26c_desktop_counter_rewind_fences_row_and_shared_graph() {
        use model::{DownloadPhase as P, DownloadStatus as D};
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let scope = DesktopRateScope { owner: 3, epoch: 7, link: client::Link::Online,
            worker: None, rows: vec![(9, P::Downloading, false)] };
        let mut rates = DesktopThroughput::default();
        rates.set_scope(Some(scope.clone()));
        let mut tick = D { app_id: 9, phase: P::Downloading, downloaded: 99, disk_done: 88, ..D::default() };
        rates.record_status(at(0), &tick, (90, 70));
        assert_eq!(rates.rates(&scope, at(0)), Some((90, 70)));
        tick.disk_done = 4;
        rates.record_status(at(500), &tick, (90, 70));
        assert_eq!(rates.rates(&scope, at(500)), None);
        assert!(rates.history.is_empty());
        for n in 1..9 { rates.record_status(at(500 + n * 500), &tick, (90, 70)); }
        assert_eq!(rates.rates(&scope, at(4500)), None);
        rates.record_status(at(5000), &tick, (0, 31));
        assert_eq!(rates.rates(&scope, at(5000)), Some((0, 31)));
        assert_eq!(rates.history.front(), Some(&(0, 31)));
    }

    #[test]
    fn graph_tail_zeroes_on_pause_in_the_same_second_without_erasing_past_samples() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let mut history = std::collections::VecDeque::new();
        let mut last = None;
        record_rates(&mut history, &mut last, now, Some((9, 2)));
        record_rates(&mut history, &mut last, now + Duration::from_secs(1), Some((7, 4)));
        record_rates(&mut history, &mut last, now + Duration::from_millis(1010), Some((0, 0)));
        assert_eq!(history.into_iter().collect::<Vec<_>>(), [(9, 2), (0, 0)]);
        let mut history = [(9, 7)].into_iter().collect();
        record_rates(&mut history, &mut last, now + Duration::from_secs(2), None);
        assert!(history.is_empty() && last.is_none());
    }

    #[test]
    fn w3_both_settings_surfaces_share_persistable_fail_closed_preferences() {
        let mut s = DownloadSettings { region: " 0 ".into(), schedule: true, schedule_from: 250, schedule_to: 7,
            while_playing: true, limit_bandwidth: true, limit_kbps: 3400, ..Default::default() };
        s.sanitize();
        assert_eq!(s.region, "auto");
        assert_eq!(s.auto_window(), Some((0, 0)));
        assert!(!admits_update(s.auto_window(), "06:00"));
        s.region = " host: cdn.example ".into();
        s.sanitize();
        let saved = serde_json::to_string(&s).unwrap();
        let mut other: DownloadSettings = serde_json::from_str(&saved).unwrap();
        other.sanitize();
        assert_eq!(other.region, "host:cdn.example");
        assert!(other.while_playing);
        assert_eq!(other.effective_limits().0, 3400);
        assert_eq!(other.auto_window(), Some((0, 0)));
    }

    #[test]
    fn stored_windows_wrap_midnight_and_end_exclusively() {
        let mut s = DownloadSettings::default();
        assert!(admits_update(s.auto_window(), "--:--"));
        s.schedule = true;
        for (from, to) in [(1, 7), (22, 6), (23, 0), (0, 1), (6, 6)] {
            s.schedule_from = from;
            s.schedule_to = to;
            for h in 0..24 {
                let inside = (h + 24 - from) % 24 < (to + 24 - from) % 24;
                for m in ["00", "59"] {
                    assert_eq!(admits_update(s.auto_window(), &format!("{h:02}:{m}")), inside);
                }
            }
        }
        for bad in ["--:--", "24:00", "02:60", ""] {
            assert!(!admits_update(Some((1, 7)), bad));
        }
        assert!(!admits_update(Some((25, 7)), "02:30"));
        assert!(!admits_update(Some((1, 24)), "02:30"));
    }

    #[test]
    fn deferred_scans_recheck_at_the_hour_but_never_schedule_disabled_windows() {
        assert_eq!(next_update_check((22, 6), "21:59", 1), Some(1));
        assert_eq!(next_update_check((1, 6), "23:00", 60), Some(3600));
        assert_eq!(next_update_check((1, 6), "00:17", 4), Some(2524));
        for (window, clock) in [((0, 0), "00:00"), ((1, 24), "21:00"), ((1, 7), "--:--")] {
            assert!(next_update_check(window, clock, 60).is_none());
        }
    }

    #[test]
    fn controller_keeps_custom_settings_until_a_direction_is_chosen() {
        let speeds = [256, 500, 1_000, 2_500, 5_000, 10_000];
        assert_eq!(download_step(&speeds, 7_500, 0), 7_500);
        assert_eq!(download_step(&speeds, 7_500, -1), 5_000);
        assert_eq!(download_step(&speeds, 7_500, 1), 10_000);
        assert_eq!(download_step(&speeds, 350, -1), 256);
        assert_eq!(download_step(&speeds, 256, -1), 256);
        assert_eq!(download_step(&speeds, 10_000, 1), 10_000);
        assert_eq!(download_step(&speeds, 10_000, 2), 256);
        assert_eq!(download_step(&[4, 8, 16, 24, 32, 48], 31, 1), 32);
    }

    #[test]
    fn queued_phase_stays_in_queue_controls_and_never_masquerades_as_active() {
        use model::{DownloadPhase as P, DownloadStatus};

        for phase in [P::Preparing, P::Checking, P::Downloading, P::Verifying, P::Finishing] {
            assert!(is_running(&DownloadStatus { phase, ..Default::default() }));
        }
        for phase in [P::Queued, P::Done, P::Failed] {
            assert!(!is_running(&DownloadStatus { phase, ..Default::default() }));
        }

        let active_dl = DownloadStatus { app_id: 10, phase: P::Downloading, paused: true, ..Default::default() };
        let queued_dl = DownloadStatus { app_id: 20, phase: P::Queued, paused: false, ..Default::default() };
        let failed_dl = DownloadStatus { app_id: 30, phase: P::Failed, ..Default::default() };

        let active: Vec<DownloadStatus> = [&active_dl, &queued_dl, &failed_dl]
            .into_iter()
            .filter(|d| is_running(d))
            .cloned()
            .collect();
        assert_eq!(active.iter().map(|d| d.app_id).collect::<Vec<_>>(), vec![10]);

        // Queued app with a DownloadPhase::Queued status stays in the reorderable/cancellable queue.
        assert_eq!(queued_apps(&[10, 20, 30], &active), vec![20, 30]);

        // Paused banner is accurate when only active transfers are checked, not Queued entries.
        let active_refs: Vec<&DownloadStatus> = active.iter().collect();
        assert!(all_paused(&active_refs));
        let finishing = DownloadStatus { app_id: 10, phase: P::Finishing, paused: true, ..Default::default() };
        assert!(!all_paused(&[&finishing]));

        // Re-queued, held, or worker-active failures are not duplicated in finished results.
        assert!(!is_finished_result(&failed_dl, &[30], false, false));
        assert!(!is_finished_result(&failed_dl, &[], true, false));
        assert!(!is_finished_result(&failed_dl, &[], false, true));
        assert!(is_finished_result(&failed_dl, &[20], false, false));

        // Verifying is never reported as paused even if a stale paused flag is set.
        let verifying = DownloadStatus { app_id: 11, phase: P::Verifying, paused: true, ..Default::default() };
        assert!(!all_paused(&[&verifying]));
    }

    #[test]
    fn bandwidth_and_connection_limits_clamp_bounds_and_never_disable_throttle_on_zero() {
        let mut s = DownloadSettings {
            region: "  host:   ".into(),
            limit_bandwidth: true,
            limit_kbps: 0,
            connections: 0,
            ..Default::default()
        };
        // Even before sanitize(), effective_limits() never sends 0 KB/s (unlimited) when throttling is on.
        assert_eq!(s.effective_limits(), (MIN_LIMIT_KBPS as u64, MIN_CONNECTIONS));

        s.sanitize();
        assert_eq!(s.region, "auto");
        assert_eq!(s.limit_kbps, MIN_LIMIT_KBPS);
        assert_eq!(s.connections, MIN_CONNECTIONS);

        // Excessive values clamp to the upper slider bounds.
        s.limit_kbps = u32::MAX;
        s.connections = 999;
        assert_eq!(s.effective_limits(), (MAX_LIMIT_KBPS as u64, MAX_CONNECTIONS));
        s.sanitize();
        assert_eq!(s.limit_kbps, MAX_LIMIT_KBPS);
        assert_eq!(s.connections, MAX_CONNECTIONS);

        // Disabling limit_bandwidth sends 0 KB/s while still clamping concurrency.
        s.limit_bandwidth = false;
        s.connections = 2;
        assert_eq!(s.effective_limits(), (0, MIN_CONNECTIONS));

        // Corrupted JSON loaded through Extension::load is sanitized immediately.
        let mut page = Downloads::new(Default::default());
        page.load(r#"{"limit_bandwidth":true,"limit_kbps":0,"connections":0,"region":"   "}"#);
        assert_eq!(page.settings.region, "auto");
        assert_eq!(page.settings.limit_kbps, MIN_LIMIT_KBPS);
        assert_eq!(page.settings.connections, MIN_CONNECTIONS);
        assert_eq!(page.settings.effective_limits(), (MIN_LIMIT_KBPS as u64, MIN_CONNECTIONS));
    }

    #[test]
    fn persisted_download_preferences_isolate_bad_concurrency_across_extension_round_trip() {
        let mut page = Downloads::new(Default::default());
        for bad in ["-1", "null", "4294967296", "\"16\"", "[]"] {
            let data = format!(
                r#"{{"region":"42","limit_bandwidth":true,"limit_kbps":4096,
                     "schedule":true,"schedule_from":23,"schedule_to":6,
                     "while_playing":false,"show_bits":true,"connections":{bad}}}"#
            );
            Extension::load(&mut page, &data);
            for _ in 0..2 {
                let settings = &page.settings;
                assert_eq!(settings.region, "42");
                assert_eq!(settings.effective_limits(), (4096, MIN_CONNECTIONS));
                assert_eq!(settings.auto_window(), Some((23, 6)));
                assert!(settings.show_bits);
                assert!(!settings.while_playing);
                let policy = settings.throttle_policy(true);
                assert!(policy.auto_updates_enabled && policy.allowed_window.is_some());
                assert!(!admits_update(settings.auto_window(), "12:00"));
                assert!(admits_update(settings.auto_window(), "00:00"));
                let encoded = Extension::save(&page).unwrap();
                Extension::load(&mut page, &encoded);
            }
        }
    }

    #[test]
    fn persisted_download_preferences_never_open_damaged_enabled_window_or_lift_cap() {
        let mut page = Downloads::new(Default::default());
        for data in [
            r#"{"schedule":true,"schedule_from":23,"schedule_to":-1,"limit_bandwidth":true,"limit_kbps":-1}"#,
            r#"{"schedule":true,"schedule_from":null,"schedule_to":6,"limit_bandwidth":true,"limit_kbps":null}"#,
            r#"{"schedule":true,"schedule_to":6,"limit_bandwidth":true}"#,
            r#"{"schedule":true,"schedule_from":256,"schedule_to":6,"limit_bandwidth":"broken"}"#,
            r#"{"schedule":"false","schedule_from":23,"schedule_to":6,"limit_bandwidth":null}"#,
        ] {
            Extension::load(&mut page, data);
            for _ in 0..2 {
                assert_eq!(page.settings.auto_window(), Some((0, 0)));
                assert!(!admits_update(page.settings.auto_window(), "03:00"));
                let policy = page.settings.throttle_policy(true);
                assert!(!policy.auto_updates_enabled && policy.allowed_window.is_none());
                assert!(policy.limit_bandwidth);
                assert_eq!(page.settings.effective_limits(), (u64::from(MIN_LIMIT_KBPS), 16));
                let encoded = Extension::save(&page).unwrap();
                Extension::load(&mut page, &encoded);
            }
        }
    }

    #[test]
    fn persisted_download_preferences_keep_legacy_defaults_and_respect_explicit_disable() {
        let mut page = Downloads::new(Default::default());
        Extension::load(&mut page, r#"{"region":" 042 ","limit_kbps":4294967295,"connections":999,"obsolete":true}"#);
        assert_eq!(page.settings.region, "42");
        assert_eq!(page.settings.limit_kbps, MAX_LIMIT_KBPS);
        assert_eq!(page.settings.effective_limits(), (0, MAX_CONNECTIONS));
        assert_eq!(page.settings.auto_window(), None);
        assert_eq!((page.settings.schedule_from, page.settings.schedule_to), (1, 7));

        Extension::load(&mut page, r#"{"region":"auto","schedule":false,"limit_bandwidth":false,"connections":0}"#);
        assert_eq!(page.settings.region, "auto");
        assert_eq!(page.settings.effective_limits(), (0, MIN_CONNECTIONS));
        assert_eq!(page.settings.auto_window(), None);
    }

    #[test]
    fn persisted_download_preferences_keep_known_policy_on_unreadable_document() {
        let mut page = Downloads::new(Default::default());
        Extension::load(&mut page, r#"{"region":"42","limit_bandwidth":true,"limit_kbps":4096,"schedule":true,"schedule_from":23,"schedule_to":6}"#);
        let before = Extension::save(&page).unwrap();
        for damaged in ["{", "null", r#"{"schedule":true,"schedule":false}"#] {
            Extension::load(&mut page, damaged);
            assert_eq!(Extension::save(&page).unwrap(), before);
        }
    }

    #[test]
    fn region_command_sanitizes_whitespace_zero_cell_and_blank_host() {
        assert!(matches!(
            region_command("auto"),
            client::Command::DownloadRegion { cell_id: None, host: None }
        ));
        assert!(matches!(
            region_command("  42 "),
            client::Command::DownloadRegion { cell_id: Some(42), host: None }
        ));
        assert!(matches!(
            region_command("0"),
            client::Command::DownloadRegion { cell_id: None, host: None }
        ));
        assert!(matches!(
            region_command("host:   "),
            client::Command::DownloadRegion { cell_id: None, host: None }
        ));
        assert!(matches!(
            region_command(" host: cdn.example.com "),
            client::Command::DownloadRegion { cell_id: None, host: Some(h) } if h == "cdn.example.com"
        ));
    }

    #[test]
    fn schedule_window_rejects_signed_or_malformed_clocks_and_handles_midnight_wrap() {
        // Midnight wrap-around boundaries: 22:00..06:00 admits 22:00..23:59 and 00:00..05:59 only.
        assert!(!admits_update(Some((22, 6)), "21:59"));
        assert!(admits_update(Some((22, 6)), "22:00"));
        assert!(admits_update(Some((22, 6)), "23:59"));
        assert!(admits_update(Some((22, 6)), "00:00"));
        assert!(admits_update(Some((22, 6)), "05:59"));
        assert!(!admits_update(Some((22, 6)), "06:00"));
        assert!(admits_update(Some((23, 0)), "23:59"));
        assert!(!admits_update(Some((23, 0)), "00:00"));

        // Strict HH:MM parsing rejects signs, single-digit minutes, leading zeroes, and extra fields.
        for bad in ["+02:00", "02:+30", "-1:00", "02:5", "002:30", "02:30:00", " 02:30", "02:30 "] {
            assert!(!admits_update(Some((0, 23)), bad), "accepted malformed time {bad:?}");
            assert!(next_update_check((22, 6), bad, 30).is_none(), "scheduled malformed time {bad:?}");
        }
        assert!(next_update_check((22, 6), "21:59", 0).is_none());
        assert!(next_update_check((22, 6), "21:59", 61).is_none());
        assert_eq!(next_update_check((22, 6), "23:59", 60), Some(60));
    }

    #[test]
    fn queue_reordering_dedups_reconciles_pending_and_rejects_noop_or_oob() {
        use model::{DownloadPhase as P, DownloadStatus};

        let active = [DownloadStatus { app_id: 10, phase: P::Downloading, ..Default::default() }];
        assert_eq!(queued_apps(&[0, 10, 20, 30, 20, 40, 0], &active), vec![20, 30, 40]);

        let q = vec![20, 30, 40];
        assert_eq!(reorder_queue(&q, QueueMove::Up(0)), None);
        assert_eq!(reorder_queue(&q, QueueMove::Up(3)), None);
        assert_eq!(reorder_queue(&q, QueueMove::Up(1)), Some(vec![30, 20, 40]));
        assert_eq!(reorder_queue(&q, QueueMove::Down(2)), None);
        assert_eq!(reorder_queue(&q, QueueMove::Down(0)), Some(vec![30, 20, 40]));
        assert_eq!(reorder_queue(&q, QueueMove::Front(0)), None);
        assert_eq!(reorder_queue(&q, QueueMove::Front(2)), Some(vec![40, 20, 30]));
        assert_eq!(reorder_queue(&q, QueueMove::DragTo { app_id: 99, index: 0 }), None);
        assert_eq!(reorder_queue(&q, QueueMove::DragTo { app_id: 20, index: 0 }), None);
        assert_eq!(reorder_queue(&q, QueueMove::DragTo { app_id: 20, index: 99 }), Some(vec![30, 40, 20]));

        // Pending order with duplicates must be rejected even if lengths match.
        let mut pending = Some(vec![20, 20, 30]);
        assert_eq!(reconcile_pending_order(&mut pending, vec![20, 30, 40]), vec![20, 30, 40]);
        assert!(pending.is_none());

        // Valid request is retained, but only actual engine order is drawn.
        let mut pending = Some(vec![40, 20, 30]);
        assert_eq!(reconcile_pending_order(&mut pending, vec![20, 30, 40]), vec![20, 30, 40]);
        assert!(pending.is_some());
        assert_eq!(reconcile_pending_order(&mut pending, vec![40, 20, 30]), vec![40, 20, 30]);
        assert!(pending.is_none());
    }

    #[test]
    fn transfer_controls_guard_pause_resume_cancel_verify_finishing_and_workers() {
        use model::{DownloadPhase as P, DownloadStatus};

        let mut d = DownloadStatus { app_id: 17, phase: P::Downloading, paused: false, ..Default::default() };
        let active = transfer_controls(&d, Some((17, 5)), true);
        assert!(active.can_pause && !active.can_resume && active.can_cancel && !active.cancel_verify);

        d.paused = true;
        let paused = transfer_controls(&d, Some((17, 5)), true);
        assert!(!paused.can_pause && paused.can_resume && paused.can_cancel && !paused.cancel_verify);

        // Retired or mismatched worker blocks all transfer controls when worker binding is required.
        assert!(!transfer_controls(&d, None, true).any());
        assert!(!transfer_controls(&d, Some((99, 5)), true).any());

        // Verifying allows CancelVerify only (never Pause/Resume).
        d.phase = P::Verifying;
        let verify = transfer_controls(&d, None, true);
        assert!(!verify.can_pause && !verify.can_resume && verify.can_cancel && verify.cancel_verify);

        // Finishing, Queued, Done, and Failed never expose transfer controls.
        for phase in [P::Queued, P::Finishing, P::Done, P::Failed] {
            d.phase = phase;
            assert!(!transfer_controls(&d, Some((17, 5)), true).any());
            assert!(!transfer_controls(&d, None, false).any());
        }
    }

    #[test]
    fn settings_publish_the_complete_policy_and_closed_window_fails_closed() {
        let mut s = DownloadSettings { limit_bandwidth: true, limit_kbps: 712,
            while_playing: true, schedule: true, schedule_from: 23, schedule_to: 6, ..Default::default() };
        let p = s.throttle_policy(true);
        assert_eq!(p.effective_limit_kbps(), 712);
        assert!(p.allow_while_playing && p.auto_updates_enabled);
        assert_eq!(p.allowed_window, Some(client::download::ScheduleWindow::from_hours(23, 6)));
        s.schedule_to = 23;
        assert!(!s.throttle_policy(true).auto_updates_enabled);
        s.schedule = false;
        assert!(s.throttle_policy(true).allowed_window.is_none());
    }

    #[test]
    fn preference_attempts_scope_reconnect_and_owner_replacement() {
        let mut attempts = PreferenceAttempts::default();
        assert!(attempts.observe(Some(1), 1));
        attempts.region = Some("auto".into());
        attempts.limits = Some((512, 8));
        assert!(!attempts.observe(Some(1), 1));
        assert_eq!(attempts.limits, Some((512, 8)));
        assert!(attempts.observe(None, 0));
        assert!(attempts.region.is_none() && attempts.limits.is_none());
        assert!(attempts.observe(Some(1), 2));
        attempts.limits = Some((999, 16));
        assert!(attempts.observe(Some(2), 3));
        assert!(attempts.limits.is_none());
    }

    #[test]
    fn worker_settings_exact_readback_is_independent_of_failed_batch_member() {
        use client::DownloadSettings::{Limits, Region};
        use PreferenceRequest::*;
        let mut attempts = PreferenceAttempts::default();
        assert!(attempts.observe(Some(7), 4));
        let requested = Limits { limit_kbps: 256, concurrency: 8 };
        let rejected = Region { cell_id: Some(17), host: None };
        attempts.limits_receipt = Some(PreferenceAttempt::submit(requested.clone(), |_, _| true));
        attempts.region_receipt = Some(PreferenceAttempt::submit(rejected.clone(), |_, _| false));
        let sent = attempts.limits_receipt.as_ref().unwrap();
        let id = sent.request_id.unwrap();
        let now = std::time::Instant::now();
        assert_eq!(sent.status(now), WorkerPending);
        assert!(!sent.can_retry(now));
        assert_eq!(attempts.region_receipt.as_ref().unwrap().status(now), DeliveryFailed);
        assert!(attempts.region_receipt.as_ref().unwrap().can_retry(now));
        attempts.receive(7, 4, id, &Ok(requested.clone()), now);
        assert_eq!(attempts.limits_receipt.as_ref().unwrap().status(now), WorkerReadback);
        assert!(!attempts.limits_receipt.as_ref().unwrap().can_retry(now));
        attempts.receive(7, 4, id, &Err("duplicate".into()), now);
        assert_eq!(attempts.limits_receipt.as_ref().unwrap().status(now), WorkerReadback);
        assert_eq!(attempts.region_receipt.as_ref().unwrap().status(now), DeliveryFailed);
    }

    #[test]
    fn worker_settings_expired_reply_wrong_scope_retry_and_failure_do_not_confirm() {
        use client::DownloadSettings::Limits;
        use PreferenceRequest::*;
        let mut attempts = PreferenceAttempts::default();
        attempts.observe(Some(7), 4);
        let requested = Limits { limit_kbps: 256, concurrency: 8 };
        attempts.limits_receipt = Some(PreferenceAttempt::submit(requested.clone(), |_, _| true));
        let first = attempts.limits_receipt.as_ref().unwrap();
        let old_id = first.request_id.unwrap();
        let late = first.started + PREFERENCE_RECEIPT_MAX_AGE;
        attempts.receive(7, 4, old_id, &Ok(requested.clone()), late);
        assert_eq!(attempts.limits_receipt.as_ref().unwrap().status(late), ReceiptExpired);
        assert!(attempts.limits_receipt.as_ref().unwrap().can_retry(late));

        // An explicit retry for the very same value still owns a new ID.
        attempts.limits_receipt = Some(PreferenceAttempt::submit(requested.clone(), |_, _| true));
        let second = attempts.limits_receipt.as_ref().unwrap();
        let second_id = second.request_id.unwrap();
        assert_ne!(old_id, second_id);
        let now = std::time::Instant::now();
        attempts.receive(7, 4, old_id, &Ok(requested.clone()), now);
        attempts.receive(7, 3, second_id, &Ok(requested.clone()), now);
        attempts.receive(8, 4, second_id, &Ok(requested.clone()), now);
        assert_eq!(attempts.limits_receipt.as_ref().unwrap().status(now), WorkerPending);
        attempts.receive(7, 4, second_id, &Err("rejected".into()), now);
        assert_eq!(attempts.limits_receipt.as_ref().unwrap().status(now), WorkerRejected);

        // Offline and a same-owner replacement discard both previous slots.
        assert!(attempts.observe(None, 0));
        assert!(attempts.observe(Some(7), 5));
        attempts.receive(7, 4, second_id, &Ok(requested.clone()), now);
        assert!(attempts.limits_receipt.is_none() && attempts.region_receipt.is_none());
        attempts.limits_receipt = Some(PreferenceAttempt::submit(requested, |_, _| true));
        let third = attempts.limits_receipt.as_ref().unwrap().request_id.unwrap();
        let now = std::time::Instant::now();
        let other = Limits { limit_kbps: 256, concurrency: 12 };
        attempts.receive(7, 5, third, &Ok(other), now);
        assert_eq!(attempts.limits_receipt.as_ref().unwrap().status(now), WorkerDifferent);
    }

    #[test]
    fn ui_w25_region_probe_requires_current_nonzero_receipt_and_consumes_once() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let within = now + Duration::from_secs(1);
        let scope = (7, 4);
        let mut p = RegionProbe::default();
        assert!(p.begin(scope, true, now).is_none());
        assert!(p.observe(Some(scope)));
        let id = p.begin(scope, false, now).expect("first admitted local attempt");
        assert_ne!(id, 0);
        assert!(p.in_flight(within)); // attempted; no queue success is inferred
        assert!(p.begin(scope, true, within).is_none());

        let receipt = |owner, epoch, request_id| client::RegionProbeReceipt {
            owner, epoch, request_id, stage: client::RegionProbeStage::Final, regions: vec![],
        };
        for (owner, epoch, rid) in [(0, 4, id), (8, 4, id), (7, 3, id), (7, 4, 0), (7, 4, id + 1)] {
            assert!(!p.accept(Some(scope), &receipt(owner, epoch, rid), within));
        }
        assert!(!p.accept(None, &receipt(7, 4, id), within));
        assert!(!p.accept(Some(scope), &receipt(7, 4, id), now + REGION_PROBE_INTERVAL));
        assert!(p.accept(Some(scope), &receipt(7, 4, id), within));
        assert!(!p.accept(Some(scope), &receipt(7, 4, id), within));

        let later = now + REGION_PROBE_INTERVAL;
        assert!(p.begin(scope, false, later).is_none(), "no silent retry loop on repaint");
        let retry = p.begin(scope, true, later).expect("explicit retry");
        assert!(retry > id);
        assert!(!p.accept(Some(scope), &receipt(7, 4, id), later));

        // Logout retires pending; a late result from the old session cannot
        // reappear under another owner or under a same-owner new generation.
        assert!(p.observe(None));
        assert!(p.observe(Some((7, 5))));
        assert!(p.begin((7, 5), true, later).is_none(), "cooldown survives scope loss");
        assert!(!p.accept(Some((7, 5)), &receipt(7, 4, retry), later));
        let mut recreated = RegionProbe::default();
        recreated.observe(Some(scope));
        let rebuilt = recreated.begin(scope, true, later).unwrap();
        assert!(rebuilt > retry, "a rebuilt extension must not reuse request IDs");
        assert!(!recreated.accept(Some(scope), &receipt(7, 4, retry), later));
    }

    #[test]
    fn w53_saved_host_background_probe_respects_scope_budget_and_catalog() {
        use std::time::{Duration,Instant};
        let mut page=Downloads::new(Default::default());
        page.settings.region="host:cache1-fra.steamcontent.com".into();
        let mut state=client::State::default();
        state.steam_id=7;state.phase=client::state::Phase::LoggedIn;
        state.link=client::Link::Online;state.launch_epoch=4;
        page.observe_preference_scope(&state);
        let now=Instant::now();
        let (scope,request_id)=page.reserve_saved_host_probe(&state,now).unwrap();
        assert_eq!(scope,(7,4));
        assert!(page.reserve_saved_host_probe(&state,now+Duration::from_secs(1)).is_none());
        assert!(!page.region_probe.cooldown_elapsed(now+Duration::from_secs(59)));
        let receipt=client::RegionProbeReceipt{owner:7,epoch:4,request_id,
            stage:client::RegionProbeStage::Catalog,regions:vec![model::DownloadRegion{
                cell_id:0,host:"cache1-fra.steamcontent.com".into(),name:"Synthetic region".into(),..Default::default()}]};
        assert!(page.accept_region_receipt(&state,&receipt,now+Duration::from_secs(1)));
        assert_eq!(page.host_region_status(),None);
        state.launch_epoch=5;page.observe_preference_scope(&state);
        assert!(page.reserve_saved_host_probe(&state,now+Duration::from_secs(59)).is_none());
        assert!(page.reserve_saved_host_probe(&state,now+Duration::from_secs(60)).is_some());
        assert!(!page.accept_region_receipt(&state,&receipt,now+Duration::from_secs(60)));
    }

    #[test]
    fn w52_region_catalog_ui_retains_valid_keys_during_expiry_and_empty_final() {
        use std::time::{Duration, Instant};
        use client::RegionProbeStage::{Catalog, Final};
        let mut page = Downloads::new(Default::default());
        let mut state = client::State::default();
        state.steam_id = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 4;
        page.observe_preference_scope(&state);
        let scope = (7, 4);
        let start = Instant::now();
        let first = page.region_probe.begin(scope, true, start).unwrap();
        let row = |cell_id, speed_kbps| model::DownloadRegion { cell_id, name: "Synthetic".into(),
            host: "cache1-fra.steamcontent.com".into(), speed_kbps, ..Default::default() };
        let receipt = |request_id, stage, regions| client::RegionProbeReceipt {
            owner: 7, epoch: 4, request_id, stage, regions,
        };
        let early = receipt(first, Catalog, vec![row(41, None)]);
        let at = start + Duration::from_secs(1);
        assert!(!page.accept_region_receipt(&state, &receipt(first, Catalog, vec![]), at));
        assert!(!page.accept_region_receipt(&state, &receipt(first, Catalog, vec![Default::default()]), at));
        assert!(!page.accept_region_receipt(&state, &receipt(first, Catalog, vec![row(41, Some(9))]), at));
        assert!(page.accept_region_receipt(&state, &early, at));
        assert_eq!(page.region_probe.catalog_request, Some(first));
        assert!(!page.accept_region_receipt(&state, &early, at));
        assert!(page.region_probe_status(&state, at) == RegionProbeStatus::CatalogChecking);
        assert!(region_selection_allowed("auto", "41", page.regions.as_deref()));
        assert!(page.accept_region_receipt(&state, &receipt(first, Final, vec![]), at));
        assert_eq!(page.region_probe.catalog_request, Some(first));
        assert!(page.region_probe_status(&state, at) == RegionProbeStatus::CatalogAvailable);
        assert!(region_selection_allowed("auto", "41", page.regions.as_deref()));
        assert!(!page.accept_region_receipt(&state, &early, at));
        let later = start + REGION_PROBE_INTERVAL;
        let id = page.region_probe.begin(scope, true, later).unwrap();
        assert_eq!(page.region_probe.catalog_request, None);
        page.regions = None;
        assert!(!page.accept_region_receipt(&state, &early, later));
        assert!(page.accept_region_receipt(&state, &receipt(id, Catalog, vec![row(41, None)]), later));
        assert!(page.accept_region_receipt(&state, &receipt(id, Final, vec![row(42, Some(100)), row(41, None)]), later));
        let actual: Vec<_> = page.regions.as_ref().unwrap().iter().filter_map(region_id).collect();
        assert_eq!(actual, ["42", "41"]);
        assert!(page.region_probe_status(&state, later) == RegionProbeStatus::Measured);
        let deadline = later + REGION_PROBE_INTERVAL;
        let third = page.region_probe.begin(scope, true, deadline).unwrap();
        page.regions = None;
        assert!(page.accept_region_receipt(&state, &receipt(third, Catalog, vec![row(41, None)]), deadline));
        let expired = deadline + REGION_PROBE_INTERVAL;
        assert!(!page.accept_region_receipt(&state, &receipt(third, Final, vec![row(42, Some(1))]), expired));
        assert!(page.region_probe_status(&state, expired) == RegionProbeStatus::CatalogAvailable);
        assert!(region_selection_allowed("auto", "41", page.regions.as_deref()));
        assert!(!region_selection_allowed("auto", "42", page.regions.as_deref()));
        state.launch_epoch += 1;
        page.observe_preference_scope(&state);
        assert!(page.regions.is_none());
        assert!(!page.accept_region_receipt(&state, &receipt(third, Catalog, vec![row(41, None)]), expired));
    }

    #[test]
    fn w53_native_region_locale_only_translates_matching_known_cells() {
        use i18n::Lang::{English, SimplifiedChinese};
        let cell = |id, code: &str, name: &str| model::DownloadRegion {
            cell_id: id, code: code.to_owned(), name: name.to_owned(), ..Default::default()
        };
        let hgh = cell(41, "hgh", "Hangzhou (HGH)");
        assert_eq!(native_download_region_entry(&hgh, SimplifiedChinese),
            Some(("41".into(), "中国 - 杭州".into())));
        assert_eq!(native_download_region_entry(&hgh, English),
            Some(("41".into(), hgh.name.clone())));
        let beijing = cell(42, "pkx", "Beijing (PKX)");
        assert_eq!(native_download_region_entry(&beijing, SimplifiedChinese),
            Some(("42".into(), "中国 - 北京".into())));
        assert_eq!(native_download_region_entry(&cell(43, "nrt", "Tokyo"), SimplifiedChinese),
            Some(("43".into(), "东京".into())));
        for row in [cell(44, "xyz", "Hangzhou (HGH)"), cell(45, "hgh", "Other"),
            cell(46, "hgh", "Hangzhou (PKX)"), cell(47, "xyz", "XYZ")] {
            assert_eq!(native_download_region_entry(&row, SimplifiedChinese),
                Some((row.cell_id.to_string(), row.name.clone())));
        }
        let partner = model::DownloadRegion {
            host: "cdn.example.com".into(), code: "hgh".into(), name: "Hangzhou (HGH)".into(),
            ..Default::default()
        };
        assert_eq!(native_download_region_entry(&partner, SimplifiedChinese),
            Some(("host:cdn.example.com".into(), partner.name.clone())));
        assert!(native_download_region_entry(&cell(0, "hgh", "Hangzhou (HGH)"), SimplifiedChinese).is_none());
        assert!(!region_selection_allowed("auto", "中国 - 杭州", Some(&[hgh])));
    }


    #[test]
    fn ui_w25_automatic_is_the_only_catalog_free_region_change() {
        let rows = [
            model::DownloadRegion { cell_id: 41, ..Default::default() },
            model::DownloadRegion { host: "cdn.example.com".into(), ..Default::default() },
        ];
        for saved in ["81", "host:disappeared.example.com"] {
            assert!(region_selection_allowed(saved, "auto", None));
            assert!(region_selection_allowed(saved, "auto", Some(&[])));
        }
        assert!(!region_selection_allowed("auto", "auto", None));
        for target in ["41", "host:cdn.example.com", "host:other.example.com", "82", ""] {
            assert!(!region_selection_allowed("auto", target, None));
            assert!(!region_selection_allowed("auto", target, Some(&[])));
        }
        assert!(region_selection_allowed("auto", "41", Some(&rows)));
        assert!(region_selection_allowed("auto", "host:cdn.example.com", Some(&rows)));
        assert!(!region_selection_allowed("auto", "host:other.example.com", Some(&rows)));
        assert!(!region_selection_allowed("auto", "82", Some(&rows)));
    }

    #[test]
    fn preference_readout_never_claims_worker_acceptance_and_rejects_unlisted_host() {
        use std::time::{Duration, Instant};
        let mut page = Downloads::new(Default::default());
        let mut state = client::State::default();
        state.steam_id = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        // A link can be online before the actor has supplied its generation.
        // Such a view cannot acquire a measured region catalog.
        assert!(region_probe_scope(&state).is_none());
        state.launch_epoch = 4;
        let scope = (state.steam_id, state.launch_epoch);
        page.observe_preference_scope(&state);
        page.preferences.region = Some("auto".into());
        page.preferences.limits = Some(page.settings.effective_limits());
        assert_eq!(page.tv_preference_readout(&state).0, PreferenceRequest::AttemptedUnconfirmed);
        assert_eq!(page.tv_preference_readout(&state).1, PreferenceRequest::AttemptedUnconfirmed);
        page.settings.connections = 24;
        assert_eq!(page.tv_preference_readout(&state).1, PreferenceRequest::LocalOnly);
        page.settings.region = "host:cdn.example.com".into();
        assert_eq!(page.tv_preference_readout(&state).0, PreferenceRequest::WaitingForCatalog);

        // Exercise the same receipt consumer as Event::Regions, not a catalog
        // injected without a live nonzero ticket and measurement window.
        let now = Instant::now();
        let receipt = |request_id, host: &str| client::RegionProbeReceipt {
            owner: scope.0, epoch: scope.1, request_id, stage: client::RegionProbeStage::Final,
            regions: vec![model::DownloadRegion { host: host.into(), ..Default::default() }],
        };
        let first = page.region_probe.begin(scope, false, now).expect("current probe ticket");
        let first_receipt = receipt(first, "other.example.com");
        let within = now + Duration::from_secs(1);
        assert!(page.accept_region_receipt(&state, &first_receipt, within));
        assert!(!page.accept_region_receipt(&state, &first_receipt, within));
        assert_eq!(page.tv_preference_readout(&state).0, PreferenceRequest::RegionUnavailable);
        assert!(!region_selection_allowed("auto", &page.settings.region, page.regions.as_deref()));

        let later = now + REGION_PROBE_INTERVAL;
        let second = page.region_probe.begin(scope, true, later).expect("explicit refresh after cooldown");
        // Invalidate the prior catalog just as request_region_probe does.
        page.regions = None;
        assert!(!page.accept_region_receipt(&state, &first_receipt, later));
        assert_eq!(page.tv_preference_readout(&state).0, PreferenceRequest::WaitingForCatalog);
        let second_receipt = receipt(second, "cdn.example.com");
        assert!(page.accept_region_receipt(&state, &second_receipt, later));
        assert!(region_selection_allowed("auto", &page.settings.region, page.regions.as_deref()));
        // A measured location is eligible, not a confirmation of the write.
        assert_eq!(page.tv_preference_readout(&state).0, PreferenceRequest::LocalOnly);
        state.steam_id = 8;
        assert_eq!(page.tv_preference_readout(&state).0, PreferenceRequest::LocalOnly);
        page.observe_preference_scope(&state);
        assert!(page.preferences.region.is_none() && page.regions.is_none());
        assert!(!page.accept_region_receipt(&state, &second_receipt, later));
        assert!(page.regions.is_none());
        state.account = "demo".into();
        page.observe_preference_scope(&state);
        assert_eq!(page.preferences.owner, None);
    }

    #[test]
    fn l08_14_stay_discards_only_unsubmitted_download_gestures() {
        let mut page = Downloads::new(Default::default());
        page.settings.schedule = true;
        page.settings.schedule_from = 23;
        page.settings.schedule_to = 7;
        page.settings.limit_bandwidth = true;
        page.settings.limit_kbps = 512;
        page.preferences.limits = Some(page.settings.effective_limits());
        let policy = page.settings.throttle_policy(true);
        let limits = page.preferences.limits;
        page.pending_order = Some(vec![24, 12]);
        page.dragging = Some(12);
        page.cancel_review = Some(DesktopCancelReview {
            owner: 3, login_epoch: 1, id: 12, row: CancelRow::Queued, online: true, opened: 4, last: 4,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            ticket: None,
        });
        // Repeated frames and the dismissal do not submit or restore a job.
        page.park_for_exit_review();
        page.park_for_exit_review();
        assert!(page.cancel_review.is_none() && page.dragging.is_none());
        assert_eq!(page.pending_order.as_deref(), Some([24, 12].as_slice()));
        assert_eq!(page.settings.throttle_policy(true), policy);
        assert_eq!(page.preferences.limits, limits);
    }

    #[test]
    fn exit_confirmation_guards_active_queued_verifying_worker_and_finishing_transfers() {
        use model::{DownloadPhase as P, DownloadStatus};

        // Empty or terminal-only downloads are safe to exit without confirmation.
        let done = DownloadStatus { app_id: 1, phase: P::Done, ..Default::default() };
        let failed = DownloadStatus { app_id: 2, phase: P::Failed, ..Default::default() };
        let idle = TransferSummary::from_parts([&done, &failed], &[], None);
        assert_eq!(idle.exit_safety(true), ExitSafety::SafeToExit);
        assert!(!idle.exit_safety(true).requires_confirmation());
        assert_eq!(idle.speed_card_message(), Some(t!("No active downloads")));

        // Queued-only downloads require confirmation and never claim "No active downloads".
        let queued = TransferSummary::from_parts(std::iter::empty::<&DownloadStatus>(), &[20, 30], None);
        assert_eq!(queued.exit_safety(true), ExitSafety::ConfirmActive { keep_in_tray: true });
        assert_eq!(queued.exit_safety(false), ExitSafety::ConfirmActive { keep_in_tray: false });
        assert_eq!(queued.primary_app, Some(20));
        assert_eq!(queued.speed_card_message(), Some(t!("Queued")));

        // Dequeued worker before first progress tick still blocks silent exit.
        let starting = TransferSummary::from_parts(std::iter::empty::<&DownloadStatus>(), &[], Some((42, 7)));
        assert!(starting.worker_starting);
        assert_eq!(starting.exit_safety(false), ExitSafety::ConfirmActive { keep_in_tray: false });
        assert_eq!(starting.primary_app, Some(42));
        assert_eq!(starting.speed_card_message(), Some(t!("Preparing…")));

        // Paused download still requires exit confirmation and shows Paused banner.
        let paused = DownloadStatus { app_id: 10, phase: P::Downloading, paused: true, ..Default::default() };
        let paused_sum = TransferSummary::from_parts([&paused], &[], None);
        assert_eq!(paused_sum.exit_safety(true), ExitSafety::ConfirmActive { keep_in_tray: true });
        assert_eq!(paused_sum.speed_card_message(), Some(t!("Paused")));

        // Verifying requires exit confirmation and is not treated as Paused.
        let verifying = DownloadStatus { app_id: 15, phase: P::Verifying, paused: true, ..Default::default() };
        let verify_sum = TransferSummary::from_parts([&verifying], &[], None);
        assert_eq!(verify_sum.exit_safety(false), ExitSafety::ConfirmActive { keep_in_tray: false });
        assert_eq!(verify_sum.speed_card_message(), None);

        // Finishing/publishing escalates to PublishingInProgress and prioritizes the publishing app.
        let finishing = DownloadStatus { app_id: 55, phase: P::Finishing, paused: true, ..Default::default() };
        let fin_sum = TransferSummary::from_parts([&paused, &finishing], &[20], None);
        assert_eq!(fin_sum.exit_safety(true), ExitSafety::PublishingInProgress);
        assert!(fin_sum.exit_safety(true).requires_confirmation());
        assert_eq!(fin_sum.primary_app, Some(55));
        assert_eq!(fin_sum.speed_card_message(), Some(t!("Finishing…")));
    }

    #[test]
    fn c05_05_format_download_error_translates_network_timeout_permission_and_cancelled() {
        assert_eq!(format_download_error("  "), t!("The last download did not finish."));
        for raw in ["cancelled", "canceled", "Download canceled.", "Download cancelled."] {
            assert_eq!(format_download_error(raw), t!("Download canceled."));
        }
        for raw in [
            "connection reset by peer",
            "dns error: failed to lookup address information",
            "reqwest::Error: request timed out",
            "TLS handshake error: invalid certificate",
            "CDN server error 502 Bad Gateway",
        ] {
            let out = format_download_error(raw);
            assert_eq!(out, t!("Download failed due to a network or server error."), "raw={raw}");
        }
        let perm = format_download_error("Permission denied (os error 13): /run/media/sd/SteamLibrary");
        assert_eq!(perm, t!("File permission denied. Check folder access rights."));
        assert!(!perm.contains("/run/media"));
    }

    #[test]
    fn w113_manual_metadata_failure_is_exact_and_localized_in_all_languages() {
        use i18n::Lang::*;
        let exact = MANUAL_METADATA_FAILURE_MESSAGE;
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let shown = format_download_error(exact);
                assert_eq!(shown, manual_metadata_failure_text(lang));
                assert_eq!(shown == exact, lang == English);
                assert_ne!(shown, t!("The last download did not finish."));
                assert_eq!(format_download_error(&format!("  {exact}  ")), shown);
                // Only the entire fixed message gets the special mapping.
                for near in [format!("prefix {exact}"), format!("{exact} suffix")] {
                    assert_eq!(format_download_error_with(&near, |_| "fallback".into()), "fallback");
                }
            });
        }
        assert_eq!(manual_metadata_failure_text(SimplifiedChinese), "无法从 Steam 获取当前应用元数据。请在下载页面重试。");
    }

    #[test]
    fn w52_terminal_407_and_confirmed_cdn_403_preserve_exact_localized_guidance() {
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let proxy = proxy_auth_failure_text(lang);
                let cdn = t!(
                    "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready."
                );
                assert!(proxy.contains("407"));
                assert_eq!(proxy == PROXY_AUTH_NOTICE, lang == i18n::Lang::English);
                for (receipt, expected) in [(PROXY_AUTH_NOTICE, proxy), (CDN_AUTH_TERMINAL_NOTICE, cdn)] {
                    assert_eq!(format_download_error(&format!("  {receipt}  ")), expected);
                    assert!(download_finish_notice(&client::DownloadFinishError::Failed(receipt.into()), None).contains(expected));
                    assert!(download_finish_notice(&client::DownloadFinishError::Failed(receipt.into()), Some("Example")).contains(expected));
                }
            });
        }
    }

    #[test]
    fn w52_unverified_detail_never_promises_saved_progress_or_displays_raw_text() {
        crate::builtin::with_language(i18n::Lang::English, || {
            let proxy = proxy_auth_failure_text(i18n::Lang::English);
            let cdn = format_download_error(CDN_AUTH_TERMINAL_NOTICE);
            for raw in [
                "forbidden".to_owned(),
                "unauthorized".to_owned(),
                "opaque-proxy-addr:8123".to_owned(),
                "C:/staging/opaque-proxy-addr/HTTP status client error (403 Forbidden)".to_owned(),
                "download failed: HTTP status client error (403 Forbidden) for url (https://opaque-proxy-addr/path)".to_owned(),
                format!("{CDN_AUTH_TERMINAL_NOTICE} opaque-proxy-addr"),
                format!("C:/staging/opaque-proxy-addr/{PROXY_AUTH_NOTICE}"),
            ] {
                for shown in [
                    format_download_error(&raw),
                    download_finish_notice(&client::DownloadFinishError::Failed(raw.clone()), None),
                ] {
                    assert!(!shown.contains(proxy) && !shown.contains(cdn.as_str()), "{shown}");
                    assert!(!shown.contains("opaque-proxy-addr"), "{shown}");
                    assert!(!shown.contains(raw.as_str()), "{shown}");
                    if raw.starts_with("C:/staging/") {
                        assert!(!shown.contains("HTTP 403"), "{shown}");
                    }
                }
            }
            assert_eq!(
                format_download_error("HTTP 403"),
                t!("The download server refused access (HTTP {code}). Retry later from Downloads.", code = 403)
            );
        });
    }

    #[test]
    fn format_download_error_distinguishes_no_servers_mrc_denied_and_terminal_403() {
        let no_servers = format_download_error(
            "No eligible Steam content servers available for download region (cell 47, 12 returned).",
        );
        let mrc_denied = format_download_error(
            "Steam denied manifest access for depot 553421 (EResult 15).",
        );
        let cdn_auth = format_download_error(
            "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready.",
        );
        let network = format_download_error("connection reset by peer");

        assert_ne!(no_servers, network);
        assert_ne!(mrc_denied, network);
        assert_ne!(cdn_auth, network);
        assert_ne!(no_servers, cdn_auth);
        assert_ne!(mrc_denied, cdn_auth);
        assert!(!cdn_auth.contains("Retrying on another server"));
    }
}

#[cfg(test)]
mod m56j_desktop_rate_tests {
    use super::*;
    use model::{DownloadPhase as P, DownloadStatus as D};

    #[test]
    fn trusted_rollback_retires_rates_and_reprime_is_per_producer() {
        let anchor = std::time::Instant::now();
        let t = |ms| anchor + std::time::Duration::from_millis(ms);
        let scope = DesktopRateScope {
            owner: 7, epoch: 4, link: client::Link::Online, worker: None,
            rows: vec![(41, P::Downloading, false), (42, P::Downloading, false)],
        };
        let mut x = DesktopThroughput::default();
        x.set_scope(Some(scope.clone()));
        let a = D { app_id: 41, phase: P::Downloading, ..Default::default() };
        let b = D { app_id: 42, phase: P::Downloading, ..Default::default() };
        x.observe_local_clock(t(8000));
        x.record_status(t(8000), &a, (11, 5));
        x.record_status(t(8000), &b, (1, 2));
        assert_eq!(x.rates(&scope, t(8000)), Some((12, 7)));
        x.record_status(t(7999), &a, (99, 99));
        assert_eq!(x.rates(&scope, t(8000)), Some((12, 7)));
        x.observe_local_clock(t(500));
        assert_eq!(x.rates(&scope, t(500)), None);
        assert_eq!(x.row_rates(&scope, 41, t(500)), None);
        assert!(x.history.is_empty());
        assert!(x.last_sample.is_none());
        // A separately delivered old timestamp ahead of this new era
        // is not itself a trusted clock observation or a fresh receipt.
        x.record_status(t(8000), &a, (91, 92));
        x.record(42, t(8000), (93, 94));
        assert!(x.producers[&41].latest.is_none());
        assert!(x.current.is_empty());
        x.observe_local_clock(t(8000));
        assert_eq!(x.rates(&scope, t(8000)), None,
            "old aggregate reappears after trusted clock rollback");
        for n in 0..9 {
            let now = t(8000 + n * 500);
            x.observe_local_clock(now);
            x.record_status(now, &a, (1, 4));
            x.record_status(now, &b, (2, 3));
            assert_eq!(x.row_rates(&scope, 41, now), None);
            assert_eq!(x.rates(&scope, now), None);
        }
        let now = t(12500);
        x.observe_local_clock(now);
        x.record_status(now, &a, (1, 4));
        assert_eq!(x.row_rates(&scope, 41, now), Some((1, 4)));
        assert_eq!(x.rates(&scope, now), None);
        x.record_status(now, &b, (2, 3));
        assert_eq!(x.rates(&scope, now), Some((3, 7)));
        assert_eq!(x.history.back(), Some(&(3, 7)));
    }

    #[test]
    fn desktop_and_capsule_share_positive_slow_wire_labels_only() {
        for bytes in [1, 124, 125, 6250] {
            assert_eq!(formatted_network_rate(bytes, true),
                download_rate::observed_rate_label(bytes, true));
            assert_eq!(formatted_network_rate(bytes, false), format!("{}/s", ui::bytes(bytes)));
        }
        assert_eq!(formatted_network_rate(0, true), format!("{} Mbps", ui::decimal_one(0.0)));
        assert_eq!(formatted_network_rate(125_000, true), format!("{} Mbps", ui::decimal_one(1.0)));
        assert_eq!(formatted_network_rate(6251, true),
            format!("{} Mbps", ui::decimal_one(6251.0 * 8.0 / 1_000_000.0)));
    }

    #[test]
    fn native_scalar_uses_common_label_without_relaxing_receipt_fence() {
        use std::time::{Duration, Instant};
        let anchor = Instant::now();
        let recorded_at = anchor + Duration::from_secs(1);
        let worker = CapsuleWorker { owner: 7, app: 41, job: 13 };
        for bytes in [1, 125, 6250, 6251, 125_000] {
            for show_bits in [false, true] {
                let r = CapsuleNetworkRate {
                    worker, login_epoch: 9, recorded_at, bytes_per_sec: bytes, show_bits,
                };
                let c = CapsuleTransfer { worker, phase: CapsulePhase::Network,
                    amount: None, network_rate: Some(r), failure_expires_at: None };
                assert_eq!(c.current_network_rate(7, 9, recorded_at),
                    Some((formatted_network_rate(bytes, show_bits), NATIVE_RATE_FRESHNESS)));
                assert!(c.current_network_rate(7, 9, anchor).is_none());
                assert!(c.current_network_rate(7, 9, recorded_at + Duration::from_millis(2001)).is_none());
                assert!(c.current_network_rate(7, 10, recorded_at).is_none());
                assert!(c.current_network_rate(8, 9, recorded_at).is_none());
                assert!(CapsuleTransfer { phase: CapsulePhase::Disk, ..c }
                    .current_network_rate(7, 9, recorded_at).is_none());
                assert!(CapsuleTransfer { network_rate: Some(CapsuleNetworkRate {
                    worker: CapsuleWorker { job: 14, ..worker }, ..r }), ..c }
                    .current_network_rate(7, 9, recorded_at).is_none());
            }
        }
    }
}
