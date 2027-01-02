//! Navigation shared by the Settings controller guide and calibration wizard.
//! No settings or device writes occur when entering, advancing, or leaving a page.

use crate::bigpicture::system::accessibility::label_for;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Step {
    LeftStick,
    RightStick,
    Gyro,
    Haptics,
}
use self::Step::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Panel {
    Tests,
    Guide(GuidePage),
    Calibration(Step),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GuidePage {
    Input,
    Commands,
    Bindings,
    PerGame,
    Review,
}
use self::GuidePage::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TestOrigin {
    ExistingRoot,
    CalibrationReadOnly,
    WizardObserve,
    WizardGyro,
}

impl TestOrigin {
    pub(super) fn read_only(self) -> bool {
        matches!(self, Self::CalibrationReadOnly | Self::WizardObserve)
    }

    // The read-only stick test and the selected gyro wizard belong to
    // explicit steps. Neither may follow an automatic composite replacement.
    pub(super) fn pins_instance(self) -> bool {
        matches!(self, Self::WizardObserve | Self::WizardGyro)
    }

    pub(super) fn allows_panel(self, current: Option<Panel>) -> bool {
        match self {
            Self::ExistingRoot => current.is_none(),
            Self::CalibrationReadOnly => current == Some(Panel::Tests),
            Self::WizardObserve => {
                matches!(current, Some(Panel::Calibration(LeftStick | RightStick)))
            }
            Self::WizardGyro => current == Some(Panel::Calibration(Gyro)),
        }
    }
}

/// An input-test row is an admission for exactly one wizard visit and step,
/// not a generic permission to start any later test. Both pointer and pad
/// dispatch use this same witness before the existing reader is constructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WizardVisit {
    panel: Panel,
    epoch: u64,
    wake: u64,
    viewport: egui::ViewportId,
}

impl WizardVisit {
    pub(super) fn capture(panel: Option<Panel>, epoch: u64, wake: u64,
        viewport: egui::ViewportId) -> Option<Self> {
        let panel = panel.filter(|p| matches!(p, Panel::Calibration(_)))?;
        Some(Self { panel, epoch, wake, viewport })
    }

    pub(super) fn admits(self, origin: TestOrigin, current: Option<Self>) -> bool {
        origin.pins_instance() && origin.allows_panel(Some(self.panel))
            && current == Some(self)
    }
}

/// A calibration which keeps receiving moving samples must still terminate.
/// Match the existing layout calibration's bounded ten-second attempt.
pub(super) const MOTION_CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MotionFailure {
    Lost,
    TimedOut,
    Rejected,
}

/// A host publication or a repaint is not a sensor observation. Watermark at
/// explicit start and accept only new reports on that same source/instance.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MotionCapture {
    started_at: Option<std::time::Instant>,
    watermark: Option<client::pads::GyroReportStamp>,
    pending: Option<(client::pads::GyroReportStamp, [f32; 3])>,
    failure: Option<MotionFailure>,
}

impl MotionCapture {
    pub(super) fn start(
        &mut self, baseline: Option<client::pads::GyroReportStamp>, now: std::time::Instant,
    ) -> bool {
        self.stop();
        self.watermark = baseline.filter(|stamp| stamp.is_fresh_at(now));
        self.started_at = self.watermark.map(|_| now);
        if self.started_at.is_none() {
            self.failure = Some(MotionFailure::Lost);
        }
        self.started_at.is_some()
    }

    pub(super) fn stop(&mut self) {
        *self = Self::default();
    }

    pub(super) fn retire(&mut self, reason: MotionFailure) {
        // Keep only the stream identity for an expired or rejected receipt. No
        // pending sample or start time survives and recovery cannot resume it.
        let receipt = matches!(reason, MotionFailure::TimedOut | MotionFailure::Rejected)
            .then_some(self.watermark).flatten();
        self.stop();
        self.watermark = receipt;
        self.failure = Some(reason);
    }

    pub(super) fn started(&self) -> bool { self.started_at.is_some() }

    pub(super) fn remaining_at(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let deadline = MOTION_CAPTURE_TIMEOUT.checked_sub(now.checked_duration_since(self.started_at?)?)?;
        let stamp = self.watermark.filter(|stamp| stamp.is_fresh_at(now))?;
        let freshness = client::pads::GYRO_REPORT_MAX_AGE - now.duration_since(stamp.received_at);
        let mut remaining = deadline.min(freshness);
        // A coalesced movement report must actually reach the stationary
        // gate. Fresh near-rest publications may renew the stream lease,
        // but must not let the retained movement expire unseen.
        if let Some((stamp, _)) = self.pending.filter(|(_, rate)| Self::beyond_rest(*rate)) {
            let age = now.checked_duration_since(stamp.received_at)?;
            remaining = remaining.min(client::pads::GYRO_REPORT_MAX_AGE.checked_sub(age)?);
        }
        (!remaining.is_zero()).then_some(remaining)
    }

    pub(super) fn failure_at(&self, now: std::time::Instant) -> Option<MotionFailure> {
        if self.started() && self.remaining_at(now).is_none() {
            return Some(MotionFailure::TimedOut);
        }
        self.failure
    }

    pub(super) fn is_live_at(&self, now: std::time::Instant) -> bool {
        self.remaining_at(now).is_some()
    }

    #[cfg(test)]
    pub(super) fn publish(
        &mut self, report: Option<client::pads::GyroReportStamp>, rate: [f32; 3], now: std::time::Instant,
    ) {
        self.publish_scoped(report, true, rate, now);
    }

    pub(super) fn publish_scoped(
        &mut self, report: Option<client::pads::GyroReportStamp>, scope_available: bool,
        rate: [f32; 3], now: std::time::Instant,
    ) {
        let Some(previous) = self.watermark else { return; };
        // An observed replacement is stronger evidence than a stale old
        // watermark. Do not describe a new sensor as a retry on the old one.
        if report.is_some_and(|stamp| stamp.is_fresh_at(now) && !stamp.same_stream(previous)) {
            self.retire(MotionFailure::Lost);
            return;
        }
        if !self.started() { return; }
        if let Some(reason) = self.failure_at(now) {
            self.retire(reason);
            return;
        }
        // A report may identify a replacement even when no write scope exists,
        // but it cannot supply a calibration sample without that scope.
        let Some(stamp) = report.filter(|stamp| scope_available
            && stamp.is_fresh_at(now) && stamp.same_stream(previous)) else {
            self.retire(MotionFailure::Lost);
            return;
        };
        // Duplicate and reordered publishes cannot renew or erase an unconsumed ticket.
        if stamp.timestamp_ns <= previous.timestamp_ns { return; }
        if stamp.received_at < previous.received_at || !rate.iter().all(|axis| axis.is_finite()) {
            self.retire(MotionFailure::Lost);
            return;
        }
        self.watermark = Some(stamp);
        // A late callback can carry an already-read report newer than the
        // snapshot obtained on entry. It updates the watermark, not the sample count.
        if self.started_at.is_some_and(|started| stamp.received_at <= started) { return; }
        // A UI frame may coalesce independent reports, but a subsequent
        // near-rest sample must not conceal observed motion from the bias gate.
        // Use the calibrator's fixed zero-rate envelope, not an output setting.
        if self.pending.is_some_and(|(_, previous)| Self::beyond_rest(previous)) && !Self::beyond_rest(rate) {
            return;
        }
        self.pending = Some((stamp, rate));
    }

    fn beyond_rest(rate: [f32; 3]) -> bool {
        let limit = f64::from(client::pads::gyro::DEFAULT_DEADZONE_DEG_S);
        rate.into_iter().map(|axis| f64::from(axis).powi(2)).sum::<f64>() > limit * limit
    }

    pub(super) fn take(&mut self, now: std::time::Instant) -> Option<[f32; 3]> {
        if !self.is_live_at(now) {
            if let Some(reason) = self.failure_at(now) { self.retire(reason); }
            return None;
        }
        self.pending.take().filter(|(stamp, _)| stamp.is_fresh_at(now)).map(|(_, rate)| rate)
    }
}

pub(super) type Text = &'static str;

pub(super) struct GuideCard {
    pub title: Text,
    pub body: Text,
    pub example: Text,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Illustration {
    Controller,
    CommandTypes,
    BindingList,
    MouseClick,
}

impl GuidePage {
    pub(super) fn illustration(self) -> Illustration {
        match self {
            Input | PerGame => Illustration::Controller,
            Commands => Illustration::CommandTypes,
            Bindings => Illustration::BindingList,
            Review => Illustration::MouseClick,
        }
    }

    pub fn number(self) -> usize {
        match self {
            Input => 1,
            Commands => 2,
            Bindings => 3,
            PerGame => 4,
            Review => 5,
        }
    }
    pub fn card(self) -> GuideCard { self.card_for(i18n::language()) }

    fn card_for(self, lang: i18n::Lang) -> GuideCard {
        // The captured guide demonstrates input-to-command translation and a per-game binding
        // list. Examples below illustrate those concepts, not the attached controller's bindings.
        match self {
            Input => GuideCard {
                title: label_for!(lang, t!("From controller input to game action")),
                body: label_for!(lang, t!("Steam Input translates a physical input into a command that the game understands.")),
                example: label_for!(lang, t!("Press a face button → send a game command.")),
            },
            Commands => GuideCard {
                title: label_for!(lang, t!("What counts as a command?")),
                body: label_for!(lang, t!("A command can be a gamepad button, a keyboard key, or a mouse click.")),
                example: label_for!(lang, t!("B button · Enter key · left mouse click")),
            },
            Bindings => GuideCard {
                title: label_for!(lang, t!("Read a binding")),
                body: label_for!(lang, t!("The left side is the control you press. The right side is the command the game receives.")),
                example: label_for!(lang, t!("B → Start    X → Space")),
            },
            PerGame => GuideCard {
                title: label_for!(lang, t!("Each game has its own layout")),
                body: label_for!(lang, t!("A layout lists physical controls and their assigned commands. The same button can do something different in another game.")),
                example: label_for!(lang, t!("X → Space in one layout; X → gamepad X in another.")),
            },
            Review => GuideCard {
                title: label_for!(lang, t!("Choose a command the game supports")),
                body: label_for!(lang, t!("If a game expects a keyboard or mouse, use commands it recognizes. This guide has not changed your layout.")),
                example: label_for!(lang, t!("Controller button → left mouse click → select in game")),
            },
        }
    }
}

impl Step {
    pub fn number(self) -> usize {
        match self {
            LeftStick => 1,
            RightStick => 2,
            Gyro => 3,
            Haptics => 4,
        }
    }
    pub fn title(self) -> Text { self.title_for(i18n::language()) }

    fn title_for(self, lang: i18n::Lang) -> Text {
        match self {
            LeftStick => label_for!(lang, t!("Left stick deadzone")),
            RightStick => label_for!(lang, t!("Right stick deadzone")),
            Gyro => label_for!(lang, t!("Gyro calibration")),
            Haptics => label_for!(lang, t!("Haptic settings")),
        }
    }
}

impl Panel {
    pub const GUIDE: Self = Self::Guide(Input);
    pub const WIZARD: Self = Self::Calibration(LeftStick);

    pub fn next(self) -> Option<Self> {
        use Panel::*;
        Some(match self {
            Guide(Input) => Guide(Commands),
            Guide(Commands) => Guide(Bindings),
            Guide(Bindings) => Guide(PerGame),
            Guide(PerGame) => Guide(Review),
            Calibration(LeftStick) => Calibration(RightStick),
            Calibration(RightStick) => Calibration(Gyro),
            Calibration(Gyro) => Calibration(Haptics),
            Tests | Guide(Review) | Calibration(Haptics) => return None,
        })
    }

    pub fn previous(self) -> Option<Self> {
        use Panel::*;
        Some(match self {
            Guide(Commands) => Guide(Input),
            Guide(Bindings) => Guide(Commands),
            Guide(PerGame) => Guide(Bindings),
            Guide(Review) => Guide(PerGame),
            Calibration(RightStick) => Calibration(LeftStick),
            Calibration(Gyro) => Calibration(RightStick),
            Calibration(Haptics) => Calibration(Gyro),
            Tests | Guide(Input) | Calibration(LeftStick) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w195_gap3_guide_illustrations_and_copy_follow_the_real_five_page_sequence() {
        use Illustration::*;
        let mut next = Some(Panel::GUIDE);
        for (idx, expected) in [Controller, CommandTypes, BindingList, Controller, MouseClick].into_iter().enumerate() {
            let Some(panel @ Panel::Guide(page)) = next else { panic!("guide ended early") };
            assert_eq!((page.number(), page.illustration()), (idx + 1, expected));
            let card = page.card();
            for text in [card.title, card.body, card.example] {
                assert!(!text.trim().is_empty());
            }
            next = panel.next();
        }
        assert!(next.is_none());
    }

    #[test]
    fn w183_guide_all_five_pages_advance_back_and_finish() {
        let mut p = Panel::GUIDE;
        assert_eq!(p.previous(), None);
        for n in 1..=5 {
            let Panel::Guide(g) = p else { panic!() };
            assert_eq!(g.number(), n);
            let en = g.card_for(i18n::Lang::English);
            for lang in i18n::Lang::ALL.into_iter().filter(|l| *l != i18n::Lang::English) {
                let other = g.card_for(lang);
                for (base, translated) in [(en.title, other.title), (en.body, other.body), (en.example, other.example)] {
                    assert!(!translated.is_empty() && base != translated, "{lang:?}: {base}");
                }
            }
            if n < 5 {
                let next = p.next().unwrap();
                assert_eq!(next.previous(), Some(p));
                p = next;
            }
        }
        assert_eq!(p.next(), None);
        assert!(Bindings.card_for(i18n::Lang::English).example.contains("X → Space"));
    }

    #[test]
    fn w51_wizard_steps_pin_even_a_matching_replacement_composite() {
        assert!(TestOrigin::WizardObserve.pins_instance());
        assert!(TestOrigin::WizardGyro.pins_instance());
        assert!(!TestOrigin::ExistingRoot.pins_instance());
        assert!(!TestOrigin::CalibrationReadOnly.pins_instance());
    }

    #[test]
    fn w52_dock_link_wizard_visit_rejects_other_step_reopened_wake_and_viewport() {
        let root = egui::ViewportId::ROOT;
        let other = egui::ViewportId::from_hash_of("synthetic-other");
        let left = Some(Panel::Calibration(LeftStick));
        let right = Some(Panel::Calibration(RightStick));
        let review = WizardVisit::capture(left, 7, 3, root).unwrap();
        assert!(review.admits(TestOrigin::WizardObserve, WizardVisit::capture(left, 7, 3, root)));
        for now in [
            WizardVisit::capture(right, 7, 3, root),
            WizardVisit::capture(left, 8, 3, root),
            WizardVisit::capture(left, 7, 4, root),
            WizardVisit::capture(left, 7, 3, other),
            WizardVisit::capture(Some(Panel::Tests), 7, 3, root),
            None,
        ] {
            assert!(!review.admits(TestOrigin::WizardObserve, now));
        }
        assert!(!review.admits(TestOrigin::WizardGyro, Some(review)));
    }

    #[test]
    fn w183_stale_test_actions_cannot_cross_panel_or_elevate_read_only_stick_test() {
        use TestOrigin::*;
        for panel in [
            None,
            Some(Panel::Tests),
            Some(Panel::GUIDE),
            Some(Panel::Calibration(LeftStick)),
            Some(Panel::Calibration(RightStick)),
            Some(Panel::Calibration(Gyro)),
            Some(Panel::Calibration(Haptics)),
        ] {
            assert_eq!(ExistingRoot.allows_panel(panel), panel.is_none());
            assert_eq!(
                CalibrationReadOnly.allows_panel(panel),
                panel == Some(Panel::Tests)
            );
            assert_eq!(
                WizardObserve.allows_panel(panel),
                matches!(panel, Some(Panel::Calibration(LeftStick | RightStick)))
            );
            assert_eq!(
                WizardGyro.allows_panel(panel),
                panel == Some(Panel::Calibration(Gyro))
            );
        }
        assert!(CalibrationReadOnly.read_only() && WizardObserve.read_only());
        assert!(!WizardGyro.read_only());
    }

    fn gyro_report(
        generation: u64, timestamp_ns: u64, at: std::time::Instant,
    ) -> client::pads::GyroReportStamp {
        client::pads::GyroReportStamp {
            source: client::pads::GyroReportSource::OdinEvdev,
            generation, timestamp_ns, received_at: at,
        }
    }

    #[test]
    fn ui_w19_imu_duplicate_and_reordered_publications_keep_unconsumed_ticket() {
        use std::time::{Duration, Instant};
        let anchor = Instant::now();
        let v = [0.0, 1.25, -0.5];
        for interval in [8, 16, 33].map(Duration::from_millis) {
            let mut cap = MotionCapture::default();
            let baseline = gyro_report(7, 10, anchor);
            cap.publish(Some(baseline), v, anchor);
            assert_eq!(cap.take(anchor), None);
            assert!(cap.start(Some(baseline), anchor));
            cap.publish(Some(baseline), v, anchor);
            assert_eq!(cap.take(anchor), None); // recorded before explicit Start
            let observed = anchor + interval;
            let sample = gyro_report(7, 11, observed);
            for _ in 0..5 { cap.publish(Some(sample), v, observed); }
            cap.publish(Some(baseline), v, observed);
            assert_eq!(cap.take(observed), Some(v));
            cap.publish(Some(sample), v, observed + interval);
            assert_eq!(cap.take(observed + interval), None);
            let next = observed + interval * 2;
            cap.publish(Some(gyro_report(7, 12, next)), v, next);
            assert_eq!(cap.take(next), Some(v)); // equal values, independent report
            assert_eq!(cap.take(next), None);
        }
    }

    #[test]
    fn ui_w19_imu_delayed_pre_start_publication_is_only_a_watermark() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let lagged = gyro_report(4, 10, now);
        let before = gyro_report(4, 11, now + Duration::from_millis(1));
        let start = now + Duration::from_millis(8);
        let after = gyro_report(4, 12, now + Duration::from_millis(16));
        let mut cap = MotionCapture::default();
        assert!(cap.start(Some(lagged), start));
        cap.publish(Some(before), [0.25; 3], start);
        assert_eq!(cap.take(start), None);
        cap.publish(Some(after), [0.25; 3], after.received_at);
        assert_eq!(cap.take(after.received_at), Some([0.25; 3]));
    }

    #[test]
    fn w39_motion_capture_has_bounded_attempt_and_retry_requires_new_scope_report() {
        use std::time::{Duration,Instant};
        let now=Instant::now();
        let baseline=gyro_report(7,10,now);
        let mut cap=MotionCapture::default();
        assert!(cap.start(Some(baseline),now));
        // A different stamp from the same pre-start batch is not a sample.
        cap.publish(Some(gyro_report(7,11,now)),[0.;3],now);
        assert!(cap.take(now).is_none());
        // Live moving reports continue, but not indefinitely.
        for step in 1..100 {
            let at=now+Duration::from_millis(step*100);
            let moving=gyro_report(7,11+step,at);
            cap.publish(Some(moving),[0.,90.,0.],at);
            assert_eq!(cap.take(at),Some([0.,90.,0.]));
        }
        let deadline=now+MOTION_CAPTURE_TIMEOUT;
        cap.publish(Some(gyro_report(7,111,deadline)),[0.;3],deadline);
        assert_eq!(cap.failure_at(deadline),Some(MotionFailure::TimedOut));
        assert!(cap.take(deadline).is_none());
        let reconnect=deadline+Duration::from_millis(10);
        let new=gyro_report(8,1,reconnect);
        cap.publish(Some(new),[0.;3],reconnect);
        assert!(cap.take(reconnect).is_none()); // no auto retry after loss/timeout
        assert!(cap.start(Some(new),reconnect));
        assert!(cap.take(reconnect).is_none());
        let later=reconnect+Duration::from_millis(10);
        cap.publish(Some(gyro_report(8,2,later)),[0.;3],later);
        assert_eq!(cap.take(later),Some([0.;3]));
        cap.publish(Some(gyro_report(7,112,later)),[0.;3],later);
        assert_eq!(cap.failure_at(later),Some(MotionFailure::Lost));
        assert!(cap.take(later).is_none());
    }

    #[test]
    fn ui_w19_imu_abort_on_expiry_invalid_transport_clock_or_reconnect() {
        use client::pads::{GYRO_REPORT_MAX_AGE, GyroReportSource};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let later = now + Duration::from_millis(8);
        let first = gyro_report(1, 5, now);
        let same = gyro_report(1, 6, later);
        let mut cap = MotionCapture::default();
        assert!(!cap.start(None, now));
        for report in [None, Some(gyro_report(2, 7, later)),
            Some(client::pads::GyroReportStamp { source: GyroReportSource::SdlDevice, ..same })] {
            assert!(cap.start(Some(first), now));
            cap.publish(Some(same), [0.0; 3], later);
            cap.publish(report, [0.0; 3], later);
            assert_eq!(cap.take(later), None);
            assert!(!cap.is_live_at(later));
            cap.publish(Some(same), [0.0; 3], later);
            assert_eq!(cap.take(later), None); // no automatic regrant
        }
        assert!(cap.start(Some(first), now));
        cap.publish(Some(same), [0.0; 3], later);
        let expired = later + GYRO_REPORT_MAX_AGE;
        cap.publish(Some(same), [0.0; 3], expired);
        assert_eq!(cap.take(expired), None);
        assert!(!cap.is_live_at(expired));

        assert!(cap.start(Some(first), now));
        cap.publish(Some(same), [f32::NAN, 0.0, 0.0], later);
        assert!(!cap.is_live_at(later));
        assert!(cap.start(Some(first), now));
        cap.publish(Some(same), [0.0; 3], later);
        cap.stop(); // B or the owning surface exits before the next UI consume
        assert_eq!(cap.take(later), None);
    }

    #[test]
    fn w52_motion_retry_distinguishes_expired_report_from_observed_replacement() {
        use std::time::{Duration,Instant};
        let now=Instant::now();
        let old=gyro_report(91,1,now);
        let mut cap=MotionCapture::default();
        assert!(!cap.start(None,now));
        assert_eq!(cap.failure_at(now),Some(MotionFailure::Lost));
        assert!(cap.start(Some(old),now));
        let expired=now+client::pads::GYRO_REPORT_MAX_AGE+Duration::from_millis(1);
        let replacement=gyro_report(92,1,expired);
        cap.publish(Some(replacement),[0.;3],expired);
        assert_eq!(cap.failure_at(expired),Some(MotionFailure::Lost));
        assert!(cap.take(expired).is_none());
        assert!(!cap.start(Some(old),expired));
        assert!(cap.start(Some(replacement),expired));
        assert_eq!(cap.failure_at(expired),None);
        assert!(cap.take(expired).is_none());
        let later=expired+Duration::from_millis(10);
        cap.publish(Some(gyro_report(92,2,later)),[0.;3],later);
        assert_eq!(cap.take(later),Some([0.;3]));
    }

    #[test]
    fn w52_nearby_motion_timeout_receipt_survives_same_stream_recovery() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let ttl = client::pads::GYRO_REPORT_MAX_AGE;
        let mut cap = MotionCapture::default();
        assert!(cap.start(Some(gyro_report(11, 1, now)), now));
        assert_eq!(cap.remaining_at(now), Some(ttl));
        assert_eq!(cap.remaining_at(now + ttl - Duration::from_millis(1)), Some(Duration::from_millis(1)));
        let expired = now + ttl;
        cap.publish_scoped(None, false, [0.; 3], expired);
        assert_eq!(cap.remaining_at(expired), None);
        assert_eq!(cap.failure_at(expired), Some(MotionFailure::TimedOut));
        assert!(!cap.started() && cap.take(expired).is_none());

        let recovered = expired + Duration::from_millis(4);
        let same = gyro_report(11, 2, recovered);
        cap.publish_scoped(Some(same), true, [0.; 3], recovered);
        assert_eq!(cap.failure_at(recovered), Some(MotionFailure::TimedOut));
        assert!(cap.take(recovered).is_none()); // no implicit retry
        let new = gyro_report(12, 1, recovered);
        cap.publish_scoped(Some(new), false, [0.; 3], recovered);
        assert_eq!(cap.failure_at(recovered), Some(MotionFailure::Lost));
        assert!(cap.take(recovered).is_none());

        assert!(cap.start(Some(new), recovered)); // explicit Start does not count the baseline
        assert!(cap.take(recovered).is_none());
        let next = recovered + Duration::from_millis(4);
        cap.publish_scoped(Some(gyro_report(12, 2, next)), false, [0.; 3], next);
        assert_eq!(cap.failure_at(next), Some(MotionFailure::Lost));
        assert!(cap.take(next).is_none()); // no scope, no counted sample
    }

    #[test]
    fn w183_wizard_preserves_stick_order_separates_gyro_haptics_and_exits() {
        let mut current = Some(Panel::WIZARD);
        let mut previous = None;
        for (i, step) in [LeftStick, RightStick, Gyro, Haptics]
            .into_iter()
            .enumerate()
        {
            let p = current.unwrap();
            assert_eq!(p, Panel::Calibration(step));
            assert_eq!(p.previous(), previous);
            assert_eq!(step.number(), i + 1);
            let en = step.title_for(i18n::Lang::English);
            assert!(!step.title().is_empty());
            for lang in i18n::Lang::ALL.into_iter().filter(|l| *l != i18n::Lang::English) {
                let other = step.title_for(lang);
                assert!(!other.is_empty() && other != en, "{lang:?}: {en}");
            }
            previous = Some(p);
            current = p.next();
        }
        assert_eq!(current, None);
        assert_eq!(Panel::Tests.next(), None);
        assert_eq!(Panel::Tests.previous(), None);
    }

    #[test]
    fn m27u_gyro_calibration_return_clears_cancel_and_replaces_rejected_stream_echo() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let pad_a = gyro_report(21, 1, now);
        let mut cap = MotionCapture::default();

        // Incomplete attempt cancelled via B (stop) must not commit a pending
        // sample or leave any failure/cancel echo for later publications.
        assert!(cap.start(Some(pad_a), now));
        let t1 = now + Duration::from_millis(8);
        cap.publish_scoped(Some(gyro_report(21, 2, t1)), true, [0.02, -0.01, 0.0], t1);
        cap.stop();
        assert!(!cap.started());
        assert_eq!(cap.take(t1), None);
        assert_eq!(cap.failure_at(t1), None);
        let t2 = t1 + Duration::from_millis(8);
        cap.publish_scoped(Some(gyro_report(21, 3, t2)), true, [0.0, 0.0, 0.0], t2);
        assert_eq!(cap.take(t2), None);
        assert_eq!(cap.failure_at(t2), None);

        // A rejected verification on controller A keeps its receipt only for
        // stream A (no implicit retry); a fresh report from replacement
        // controller B retires the stale Rejected echo to Lost.
        assert!(cap.start(Some(gyro_report(21, 4, t2)), t2));
        cap.retire(MotionFailure::Rejected);
        assert!(!cap.started());
        assert_eq!(cap.failure_at(t2), Some(MotionFailure::Rejected));
        let t3 = t2 + Duration::from_millis(8);
        cap.publish_scoped(Some(gyro_report(21, 5, t3)), true, [0.0, 0.0, 0.0], t3);
        assert_eq!(cap.failure_at(t3), Some(MotionFailure::Rejected));
        assert_eq!(cap.take(t3), None);

        let pad_b = gyro_report(22, 1, t3);
        cap.publish_scoped(Some(pad_b), true, [0.0, 0.0, 0.0], t3);
        assert_eq!(cap.failure_at(t3), Some(MotionFailure::Lost));
        assert_eq!(cap.take(t3), None);

        // Explicit start on replacement controller B clears Lost and only
        // accepts new reports from B.
        assert!(cap.start(Some(pad_b), t3));
        assert_eq!(cap.failure_at(t3), None);
        assert_eq!(cap.take(t3), None);
        let t4 = t3 + Duration::from_millis(8);
        cap.publish_scoped(Some(gyro_report(22, 2, t4)), true, [0.01, 0.0, -0.01], t4);
        assert_eq!(cap.take(t4), Some([0.01, 0.0, -0.01]));
    }

    #[test]
    fn m48b_wizard_cancel_reenter_pins_the_new_device_to_the_new_visit() {
        use std::time::{Duration, Instant};

        let view = egui::ViewportId::ROOT;
        let left = Panel::WIZARD;
        let right = left.next().unwrap();
        let gyro = right.next().unwrap();
        let haptics = gyro.next().unwrap();
        assert_eq!(
            [left, right, gyro, haptics],
            [LeftStick, RightStick, Gyro, Haptics].map(Panel::Calibration),
        );
        let old_gyro = WizardVisit::capture(Some(gyro), 10, 0, view).unwrap();
        assert!(old_gyro.admits(TestOrigin::WizardGyro, Some(old_gyro)));
        let back = gyro.previous();
        assert_eq!(back, Some(right));
        let back_visit = WizardVisit::capture(back, 11, 0, view).unwrap();
        assert!(back_visit.admits(TestOrigin::WizardObserve, Some(back_visit)));
        assert!(TestOrigin::WizardObserve.read_only());
        assert!(!back_visit.admits(TestOrigin::WizardGyro, Some(back_visit)));
        assert!(!old_gyro.admits(TestOrigin::WizardGyro, Some(back_visit)));

        let anchor = Instant::now();
        let at = |ms| anchor + Duration::from_millis(ms);
        let a_rate = [0.01, -0.02, 0.03];
        let b_rate = [-0.04, 0.05, 0.06];
        let mut capture = MotionCapture::default();
        assert!(capture.start(Some(gyro_report(21, 1, at(0))), at(0)));
        capture.publish_scoped(Some(gyro_report(21, 2, at(4))), true, a_rate, at(4));
        // Leave an admitted A report pending at the time of Back; cancellation
        // must discard it even though its transport stamp remains fresh.
        assert_eq!(capture.clone().take(at(4)), Some(a_rate));
        capture.stop();
        assert_eq!(capture.take(at(4)), None);
        capture.publish_scoped(Some(gyro_report(21, 3, at(8))), true, a_rate, at(8));
        assert_eq!(capture.take(at(8)), None);
        assert_eq!(capture.failure_at(at(8)), None);

        // The same row is visible at the same step again, but a delayed
        // touch release from the cancelled visit cannot authorize it.
        let new_gyro = WizardVisit::capture(right.next(), 12, 0, view).unwrap();
        assert!(!old_gyro.admits(TestOrigin::WizardGyro, Some(new_gyro)));
        assert!(new_gyro.admits(TestOrigin::WizardGyro, Some(new_gyro)));

        // Simulate reconnect on the same transport with a different device
        // generation. B cannot complete an armed attempt for A,
        // even when its timestamp is newer than the outstanding A ticket.
        assert!(capture.start(Some(gyro_report(21, 4, at(12))), at(12)));
        capture.publish_scoped(Some(gyro_report(21, 5, at(16))), true, a_rate, at(16));
        let b_baseline = gyro_report(22, 6, at(20));
        capture.publish_scoped(Some(b_baseline), true, b_rate, at(20));
        assert_eq!(capture.failure_at(at(20)), Some(MotionFailure::Lost));
        assert_eq!(capture.take(at(20)), None);
        let b_selected = gyro_report(22, 7, at(24));
        capture.publish_scoped(Some(b_selected), true, b_rate, at(24));
        assert!(!capture.started());
        assert_eq!(capture.take(at(24)), None);

        // Only the newly made explicit selection and Start can accept B.
        assert!(capture.start(Some(b_selected), at(24)));
        capture.publish_scoped(Some(b_selected), true, b_rate, at(24));
        assert_eq!(capture.take(at(24)), None);
        capture.publish_scoped(Some(gyro_report(22, 8, at(28))), true, b_rate, at(28));
        assert_eq!(capture.take(at(28)), Some(b_rate));
        assert_eq!(capture.take(at(28)), None);
    }

    #[test]
    fn m49w_wizard_deadline_retires_an_unconsumed_fresh_sample_on_read() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let deadline = start + MOTION_CAPTURE_TIMEOUT;
        let just_before = deadline - Duration::from_nanos(1);
        let mut capture = MotionCapture::default();
        let rate = [0.02, -0.01, 0.03];
        assert!(capture.start(Some(gyro_report(31, 1, start)), start));
        // Keep the same sensor alive for the whole attempt without
        // resting long enough for the transport freshness window to expire.
        for n in 1..100 {
            let at = start + Duration::from_millis(100 * n);
            capture.publish_scoped(Some(gyro_report(31, n + 1, at)), true, rate, at);
            assert_eq!(capture.take(at), Some(rate));
        }
        let last = gyro_report(31, 101, just_before);
        capture.publish_scoped(Some(last), true, rate, just_before);
        assert_eq!(capture.remaining_at(just_before), Some(Duration::from_nanos(1)));
        assert_eq!(capture.clone().take(just_before), Some(rate));
        assert!(last.is_fresh_at(deadline));

        // No next sensor publication is needed to retire the pending sample:
        // repaint/consume at the absolute boundary must not offer a bias sample.
        assert_eq!(capture.take(deadline), None);
        assert_eq!(capture.failure_at(deadline), Some(MotionFailure::TimedOut));
        assert_eq!(capture.remaining_at(deadline), None);
        assert!(!capture.started());

        let restart = deadline + Duration::from_millis(1);
        let baseline = gyro_report(31, 102, restart);
        capture.publish_scoped(Some(baseline), true, rate, restart);
        assert_eq!(capture.failure_at(restart), Some(MotionFailure::TimedOut));
        assert_eq!(capture.take(restart), None);
        assert!(!capture.start(None, restart)); // no report cannot begin a new attempt
        assert_eq!(capture.take(restart), None);

        assert!(capture.start(Some(baseline), restart));
        capture.publish_scoped(Some(last), true, rate, restart);
        assert_eq!(capture.take(restart), None);
        let observed = restart + Duration::from_millis(1);
        let new_rate = [-0.02, 0.01, -0.03];
        capture.publish_scoped(Some(gyro_report(31, 103, observed)), true, new_rate, observed);
        assert_eq!(capture.take(observed), Some(new_rate));
        assert_eq!(capture.take(observed), None);
    }
#[test]
    fn m52f_coalesced_motion_cannot_be_hidden_by_the_threshold_sample() {
        use client::pads::gyro::{CalibrationSampleOutcome, CalibrationState, GyroBias,
            GyroCalibrator, DEFAULT_CALIBRATION_SAMPLES};
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let at = |n| start + Duration::from_millis(n);
        let prior = GyroBias { offset_deg_s: [-0.125, 0.0, 0.0], calibrated: true };
        let rest = [0.25, 0.0, 0.0];
        let mut capture = MotionCapture::default();
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        assert!(capture.start(Some(gyro_report(8, 1, start)), start));
        cal.start().unwrap();

        for n in 1..DEFAULT_CALIBRATION_SAMPLES as u64 {
            let t = at(n * 8);
            capture.publish(Some(gyro_report(8, n + 1, t)), rest, t);
            assert!(matches!(cal.push_sample(capture.take(t).unwrap()).unwrap(),
                CalibrationSampleOutcome::Accepted { collected, .. } if collected == n as usize));
        }
        let n = DEFAULT_CALIBRATION_SAMPLES as u64;
        let before_draw = at(n * 8);
        let draw = at(n * 8 + 1);
        // Real callbacks can publish twice before UI consumption. This report
        // is below the spike cutoff, but makes the stationary window invalid.
        let moving = gyro_report(8, n + 2, before_draw);
        let still = gyro_report(8, n + 3, draw);
        capture.publish(Some(moving), [12.0, 0.0, 0.0], before_draw);
        capture.publish(Some(still), rest, draw);
        assert!(matches!(cal.push_sample(capture.take(draw).unwrap()).unwrap(),
            CalibrationSampleOutcome::RejectedSpike { .. }), "motion was lost and a false stationary bias became writable");
        assert!(matches!(cal.state(), CalibrationState::Sampling { collected: 0, .. }));
        assert_eq!(cal.bias(), prior);
        capture.publish(Some(still), rest, draw);
        assert_eq!(capture.take(draw), None, "the coalesced report must never be recounted");

        // Real independent stationary reports can still finish after rejection;
        // sample count, timeout and verified-bias ownership stay unchanged.
        for i in 1..=n {
            let t = draw + Duration::from_millis(i * 8);
            capture.publish(Some(gyro_report(8, n + 3 + i, t)), rest, t);
            let outcome = cal.push_sample(capture.take(t).unwrap()).unwrap();
            if i == n {
                assert_eq!(outcome, CalibrationSampleOutcome::Completed(GyroBias {
                    offset_deg_s: rest, calibrated: true,
                }));
            } else {
                assert!(matches!(outcome, CalibrationSampleOutcome::Accepted { .. }));
                assert_eq!(cal.bias(), prior);
            }
        }
    }

    #[test]
    fn m52f_coalesced_motion_does_not_cross_cancel_or_seed_the_new_scope() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |n| start + Duration::from_millis(n);
        let mut capture = MotionCapture::default();
        assert!(capture.start(Some(gyro_report(3, 1, at(0))), at(0)));
        capture.publish(Some(gyro_report(3, 2, at(1))), [0.0, 0.0, 20.0], at(1));
        capture.publish(Some(gyro_report(3, 3, at(2))), [0.0; 3], at(2));
        capture.stop();
        let twin = gyro_report(4, 1, at(3));
        assert!(capture.start(Some(twin), at(3)));
        assert_eq!(capture.take(at(3)), None);
        let latest_rest = [0.0, 0.5, 0.0];
        capture.publish(Some(gyro_report(4, 2, at(4))), [0.25, 0.0, 0.0], at(4));
        capture.publish(Some(gyro_report(4, 3, at(5))), latest_rest, at(5));
        assert_eq!(capture.take(at(5)), Some(latest_rest));
        assert_eq!(capture.take(at(5)), None);

        // At a live generation change the older unconsumed motion cannot be
        // used, even though neither sample's freshness window has elapsed.
        capture.publish(Some(gyro_report(4, 4, at(6))), [20.0, 0.0, 0.0], at(6));
        capture.publish(Some(gyro_report(5, 1, at(7))), [0.0; 3], at(7));
        assert_eq!(capture.failure_at(at(7)), Some(MotionFailure::Lost));
        assert_eq!(capture.take(at(7)), None);
    }

    #[test]
    fn m55x_expired_coalesced_motion_cannot_complete_a_reopened_wizard() {
        use client::pads::gyro::{CalibrationSampleOutcome, CalibrationState, GyroBias,
            GyroCalibrator, DEFAULT_CALIBRATION_SAMPLES};
        use client::pads::GYRO_REPORT_MAX_AGE;
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let rest = [0.25, 0.0, 0.0];
        let prior = GyroBias { offset_deg_s: [-0.125, 0.0, 0.0], calibrated: true };
        let mut capture = MotionCapture::default();
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        assert!(capture.start(Some(gyro_report(41, 1, start)), start));
        cal.start().unwrap();
        let n = DEFAULT_CALIBRATION_SAMPLES as u64;
        for i in 1..n {
            let now = at(i * 8);
            capture.publish_scoped(Some(gyro_report(41, 1 + i, now)), true, rest, now);
            assert!(matches!(cal.push_sample(capture.take(now).unwrap()).unwrap(),
                CalibrationSampleOutcome::Accepted { collected, .. } if collected == i as usize));
        }
        // A foreground interruption can leave the last moving report in the
        // coalesced slot across several fresh near-rest publications. The
        // transport remains live, but that unobserved motion must not vanish
        // solely because a repaint arrives after the report freshness limit.
        let moving_at = at(n * 8);
        capture.publish_scoped(Some(gyro_report(41, n + 1, moving_at)), true,
            [12.0, 0.0, 0.0], moving_at);
        for i in 1..=3 {
            let now = moving_at + GYRO_REPORT_MAX_AGE * i / 3;
            capture.publish_scoped(Some(gyro_report(41, n + 1 + u64::from(i), now)),
                true, rest, now);
        }
        let expiration = moving_at + GYRO_REPORT_MAX_AGE;
        assert_eq!(capture.take(expiration), None);
        let later = expiration + Duration::from_millis(4);
        capture.publish_scoped(Some(gyro_report(41, n + 5, later)), true, rest, later);
        if let Some(sample) = capture.take(later) {
            assert!(!matches!(cal.push_sample(sample).unwrap(), CalibrationSampleOutcome::Completed(_)),
                "expired unconsumed motion was hidden and the previous stationary window completed");
        }
        assert_eq!(capture.failure_at(later), Some(MotionFailure::TimedOut));
        assert!(!capture.started());
        assert_eq!(cal.cancel(), prior);

        // The old visit and old stream must not be reused by a re-entry.
        let panel = Some(Panel::Calibration(Gyro));
        let previous = WizardVisit::capture(panel, 17, 2, egui::ViewportId::ROOT).unwrap();
        let current = WizardVisit::capture(panel, 18, 2, egui::ViewportId::ROOT).unwrap();
        assert!(!previous.admits(TestOrigin::WizardGyro, Some(current)));
        assert!(current.admits(TestOrigin::WizardGyro, Some(current)));
        let reenter = later + Duration::from_millis(4);
        capture.stop();
        let baseline = gyro_report(42, 1, reenter);
        assert!(capture.start(Some(baseline), reenter));
        assert_eq!(capture.take(reenter), None);
        let mut next = GyroCalibrator::with_prior_bias(true, prior);
        next.start().unwrap();
        let observed = reenter + Duration::from_millis(4);
        capture.publish_scoped(Some(gyro_report(42, 2, observed)), true, rest, observed);
        assert!(matches!(next.push_sample(capture.take(observed).unwrap()).unwrap(),
            CalibrationSampleOutcome::Accepted { collected: 1, .. }));
        assert_eq!(next.bias(), prior);
        assert!(matches!(next.state(), CalibrationState::Sampling { collected: 1, .. }));
    }
}
