//! Single-source IIO illuminance in lux. Only processed lux or explicitly
//! calibrated illuminance counts; no backlight, intensity-count, or write interface.
use super::{AmbientIssue, AmbientLightView, AmbientSnapshot, ambient_brightness_suggestion};
use std::time::{Duration, Instant};

pub(in crate::bigpicture::system) const INPUT: &str = "in_illuminance_input";
pub(in crate::bigpicture::system) const CLEAR_INPUT: &str = "in_illuminance_clear_input";
pub(in crate::bigpicture::system) const RAW: &str = "in_illuminance_raw";
pub(in crate::bigpicture::system) const CLEAR_RAW: &str = "in_illuminance_clear_raw";
pub(in crate::bigpicture::system) const SCALE: &str = "in_illuminance_scale";
pub(in crate::bigpicture::system) const CLEAR_SCALE: &str = "in_illuminance_clear_scale";
pub(in crate::bigpicture::system) const OFFSET: &str = "in_illuminance_offset";
pub(in crate::bigpicture::system) const CLEAR_OFFSET: &str = "in_illuminance_clear_offset";
pub(in crate::bigpicture::system) const INPUT_LIMIT: usize = 64;
pub(in crate::bigpicture::system) const PROBE_BUDGET: Duration = Duration::from_millis(350);

/// Fixed IIO ABI names, never driver-name guesses or intensity/color counts.
/// Prefer the direct processed lux readout. With no processed value, two
/// different raw illuminance channels cannot identify a unique lux source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture::system) enum Channel {
    Processed(&'static str),
    Calibrated { raw: &'static str, scale: &'static str, offset: Option<&'static str> },
}

pub(in crate::bigpicture::system) fn select_channel(
    mut present: impl FnMut(&str) -> Result<bool, AmbientIssue>,
) -> Result<Option<Channel>, AmbientIssue> {
    for name in [INPUT, CLEAR_INPUT] {
        if present(name)? { return Ok(Some(Channel::Processed(name))); }
    }
    let raw = present(RAW)?;
    let clear = present(CLEAR_RAW)?;
    let (raw, specific_scale, specific_offset) = match (raw, clear) {
        (false, false) => return Ok(None),
        (true, true) => return Err(AmbientIssue::Ambiguous),
        (true, false) => (RAW, SCALE, OFFSET),
        (false, true) => (CLEAR_RAW, CLEAR_SCALE, CLEAR_OFFSET),
    };
    // With the one remaining illuminance channel, an ABI scale/offset shared
    // by channel type is meaningful; prefer its channel-specific attribute.
    let scale = if present(specific_scale)? { specific_scale }
        else if specific_scale != SCALE && present(SCALE)? { SCALE }
        else { return Err(AmbientIssue::ReadFailed); };
    let offset = if present(specific_offset)? { Some(specific_offset) }
        else if specific_offset != OFFSET && present(OFFSET)? { Some(OFFSET) }
        else { None };
    Ok(Some(Channel::Calibrated { raw, scale, offset }))
}
const PERIOD: Duration = Duration::from_secs(2);
const VALID: Duration = Duration::from_secs(6);
const BACKOFF: Duration = Duration::from_secs(30);
const DEBOUNCE: Duration = Duration::from_secs(2);
const DEADBAND: u8 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture::system) struct Source {
    pub directory: (u64, u64),
    pub attribute: (u64, u64),
    // A changed scale, offset, or calibration file is a new source generation,
    // even when the IIO directory and raw attribute inode remain the same.
    pub calibration: Option<Calibration>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture::system) struct Calibration {
    scale_inode: (u64, u64),
    offset_inode: Option<(u64, u64)>,
    scale_bits: u64,
    offset_bits: u64,
}

impl Calibration {
    pub fn new(
        scale: ((u64, u64), &str),
        offset: Option<((u64, u64), &str)>,
    ) -> Result<Self, AmbientIssue> {
        let factor = parse_lux(scale.1)?;
        if factor <= 0.0 { return Err(AmbientIssue::ReadFailed); }
        let origin = offset.map_or(Ok(0.0), |(_, text)| parse_decimal(text, true))?;
        Ok(Self {
            scale_inode: scale.0,
            offset_inode: offset.map(|(inode, _)| inode),
            scale_bits: factor.to_bits(),
            offset_bits: origin.to_bits(),
        })
    }

    fn lux(self, raw: &str) -> Result<f64, AmbientIssue> {
        // Linux IIO illuminance ABI: (raw + offset) * scale yields lux.
        // Do not clamp a missing/negative/overflowed sample into a fake zero.
        let raw = parse_lux(raw)?;
        let lux = (raw + f64::from_bits(self.offset_bits)) * f64::from_bits(self.scale_bits);
        if !lux.is_finite() || lux < 0.0 { return Err(AmbientIssue::ReadFailed); }
        Ok(lux)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::bigpicture::system) struct Sample {
    pub source: Source,
    pub lux: f64,
}

pub(in crate::bigpicture::system) trait Iio {
    type OpenDevice;
    fn candidates(
        &mut self,
        valid: &dyn Fn() -> bool,
    ) -> Result<Vec<(Source, Self::OpenDevice)>, AmbientIssue>;
    fn input(&mut self, device: &mut Self::OpenDevice) -> Result<String, AmbientIssue>;
}

pub(in crate::bigpicture::system) fn is_iio_device(name: &str) -> bool {
    name.strip_prefix("iio:device").is_some_and(|id| {
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
    })
}

fn parse_decimal(text: &str, signed: bool) -> Result<f64, AmbientIssue> {
    let text = text.trim();
    let digits = if signed { text.strip_prefix('-').unwrap_or(text) } else { text };
    if text.len() > INPUT_LIMIT || digits.is_empty()
        || !digits.bytes().all(|c| c.is_ascii_digit() || c == b'.')
    {
        return Err(AmbientIssue::ReadFailed);
    }
    text.parse::<f64>().ok()
        .filter(|v| v.is_finite() && (signed || *v >= 0.0))
        .ok_or(AmbientIssue::ReadFailed)
}

fn parse_lux(text: &str) -> Result<f64, AmbientIssue> {
    parse_decimal(text, false)
}

fn unique<T>(nodes: Vec<(Source, T)>) -> Result<(Source, T), AmbientIssue> {
    if nodes.len() > 1 {
        return Err(AmbientIssue::Ambiguous);
    }
    nodes.into_iter().next().ok_or(AmbientIssue::NoSensor)
}

pub(in crate::bigpicture::system) fn observe(
    sysfs: &mut impl Iio,
    valid: &dyn Fn() -> bool,
) -> Result<Sample, AmbientIssue> {
    if !valid() {
        return Err(AmbientIssue::Stale);
    }
    let (source, mut bound) = unique(sysfs.candidates(valid)?)?;
    if !valid() {
        return Err(AmbientIssue::Stale);
    }
    let value = sysfs.input(&mut bound)?;
    let lux = match source.calibration {
        Some(calibration) => calibration.lux(&value)?,
        None => parse_lux(&value)?,
    };
    // Keep the original directory/attribute open until the new inventory has
    // proved the exact same unique source; never join readings across devices.
    if !valid() {
        return Err(AmbientIssue::Stale);
    }
    let (current, _) = unique(sysfs.candidates(valid)?)?;
    if source != current || !valid() {
        return Err(AmbientIssue::Stale);
    }
    drop(bound);
    Ok(Sample { source, lux })
}

/// Interpret only the two requested unit properties. A unit's presence or
/// activity is not evidence of a readable light channel, much less a sample.
fn missing_input_issue(report: Option<&str>) -> AmbientIssue {
    let Some(report) = report.filter(|s| s.len() <= 256) else {
        return AmbientIssue::Stale;
    };
    let mut loaded = None;
    let mut active = None;
    for line in report.lines() {
        match line.split_once('=') {
            Some(("LoadState", value)) if loaded.is_none() => loaded = Some(value),
            Some(("ActiveState", value)) if active.is_none() => active = Some(value),
            _ => return AmbientIssue::Stale,
        }
    }
    match (loaded, active) {
        (Some("loaded"), Some("active")) | (Some("not-found"), Some("inactive")) =>
            AmbientIssue::NoSensor,
        (Some("loaded"), Some("inactive" | "activating" | "deactivating" | "failed" | "reloading"))
        | (Some("masked"), Some("inactive")) => AmbientIssue::ServiceNotReady,
        _ => AmbientIssue::Stale,
    }
}

/// A native, verified IIO result always wins. Query service readiness only
/// after an empty input inventory, without changing admission or permissions.
pub(in crate::bigpicture::system) fn with_missing_input_context(
    observation: Result<Sample, AmbientIssue>,
    valid: &dyn Fn() -> bool,
    read_unit: impl FnOnce() -> Option<String>,
) -> Result<Sample, AmbientIssue> {
    if observation != Err(AmbientIssue::NoSensor) {
        return observation;
    }
    if !valid() {
        return Err(AmbientIssue::Stale);
    }
    let report = read_unit();
    if !valid() {
        return Err(AmbientIssue::Stale);
    }
    Err(missing_input_issue(report.as_deref()))
}

#[derive(Default)]
struct Suggestion {
    current: Option<u8>,
    candidate: Option<(u8, Instant)>,
}

impl Suggestion {
    fn update(&mut self, lux: f64, at: Instant) -> Option<u8> {
        let target = ambient_brightness_suggestion(lux);
        if self.current.is_some_and(|p| p.abs_diff(target) < DEADBAND) {
            self.candidate = None;
        } else if let Some((prior, first_at)) = self.candidate
            && prior.abs_diff(target) < DEADBAND
        {
            if at.checked_duration_since(first_at).is_some_and(|age| age >= DEBOUNCE) {
                self.current = Some(target);
                self.candidate = None;
            }
        } else {
            self.candidate = Some((target, at));
        }
        self.current
    }
}

/// Pending is a single opaque ticket for queued/in-flight work. Installed
/// samples have their worker capture time, never their UI/queue delivery time.
#[derive(Default)]
pub(in crate::bigpicture::system) struct Cache {
    pending: Option<u64>,
    sequence: u64,
    generation: u64,
    next: Option<Instant>,
    issue: Option<AmbientIssue>,
    last: Option<(Source, AmbientSnapshot)>,
    corroborating_at: Option<Instant>,
    suggestion: Suggestion,
}

impl Cache {
    pub fn request(&mut self, now: Instant) -> Option<u64> {
        if self.pending.is_some() || self.next.is_some_and(|next| now < next) {
            return None;
        }
        self.sequence = self.sequence.checked_add(1)?;
        self.pending = Some(self.sequence);
        self.pending
    }

    pub fn invalidate(&mut self) {
        self.pending = None;
        self.next = None;
        self.issue = Some(AmbientIssue::Stale);
        self.retire_source();
    }

    fn retire_source(&mut self) {
        self.last = None;
        self.corroborating_at = None;
        self.suggestion = Suggestion::default();
    }

    pub fn view(&self, now: Instant) -> AmbientLightView {
        if let Some((_, sample)) = self.last {
            if now.checked_duration_since(sample.sampled_at).is_some_and(|age| age < VALID) {
                return AmbientLightView::Observed(sample);
            }
            return AmbientLightView::Unavailable(AmbientIssue::Stale);
        }
        // An invalidated source is not a current sample. Once the existing
        // fresh ticket is pending, show checking, not a terminal stale read.
        // Retain known failure/no-sensor/permission results during backoff.
        if self.pending.is_some() && self.issue == Some(AmbientIssue::Stale) {
            return AmbientLightView::Pending;
        }
        self.issue.map_or(AmbientLightView::Pending, AmbientLightView::Unavailable)
    }

    // A prior advisory value remains useful for presentation during debounce,
    // but is not authority to write while a new candidate is unstable.
    pub(in crate::bigpicture::system) fn adaptive_sample(&self, now: Instant) -> Option<(Source,AmbientSnapshot,bool)> {
        let (source,sample)=self.last?;
        (now.checked_duration_since(sample.sampled_at).is_some_and(|age|age<VALID))
            .then_some((source,sample,self.suggestion.candidate.is_none()
                && self.suggestion.current.is_some()))
    }

    /// The last accepted observation has an adjacent, agreeing observation
    /// captured strictly after the display recovered. This is independent of
    /// the advisory value retained for presentation during a refresh.
    pub(in crate::bigpicture::system) fn corroborated_after(&self, after: Instant) -> bool {
        self.corroborating_at.is_some_and(|at| at > after)
    }

    pub(in crate::bigpicture::system) fn pending_matches(&self, ticket:u64)->bool {self.pending==Some(ticket)}

    pub fn wakeup(&self, now: Instant) -> Option<Duration> {
        let refresh = self.pending.is_none().then_some(self.next).flatten()
            .and_then(|time| time.checked_duration_since(now).filter(|wait| !wait.is_zero()));
        let expiry = self.last.and_then(|(_, sample)| (sample.sampled_at + VALID)
            .checked_duration_since(now).filter(|wait| !wait.is_zero()));
        [refresh, expiry].into_iter().flatten().min()
    }

    pub fn complete(
        &mut self,
        ticket: u64,
        at: Instant,
        completed: Instant,
        sample: Result<Sample, AmbientIssue>,
    ) {
        if self.pending != Some(ticket) {
            return;
        }
        self.pending = None;
        let timely = completed.checked_duration_since(at).is_some_and(|age| age < PROBE_BUDGET);
        let validated = match sample {
            Ok(s) if s.lux.is_finite() && s.lux >= 0.0 => Ok(s),
            Ok(_) => Err(AmbientIssue::ReadFailed),
            Err(issue) => Err(issue),
        };
        match if timely { validated } else { Err(AmbientIssue::Stale) } {
            Ok(sample) => {
                let sample_gap = self.last.and_then(|(_, previous)| {
                    at.checked_duration_since(previous.sampled_at)
                });
                let continuous = self.last.is_some_and(|(source, previous)| {
                    sample.source == source
                        && sample_gap.is_some_and(|age| !age.is_zero() && age < VALID)
                        && completed.checked_duration_since(previous.sampled_at)
                            .is_some_and(|age| age < VALID)
                });
                let corroborating_at = self.last.and_then(|(_, previous)| {
                    (continuous
                        && sample_gap.is_some_and(|age| age >= DEBOUNCE && age < PERIOD * 2)
                        && ambient_brightness_suggestion(previous.lux)
                            .abs_diff(ambient_brightness_suggestion(sample.lux)) < DEADBAND)
                        .then_some(previous.sampled_at)
                });
                if !continuous {
                    self.retire_source();
                    self.generation = self.generation.saturating_add(1);
                } else if sample_gap.is_some_and(|age| age >= PERIOD * 2) {
                    // One full poll was missed. Keep the verified source and
                    // settled advice, but the next read must corroborate any
                    // change instead of counting the old candidate.
                    self.suggestion.candidate = None;
                }
                self.corroborating_at = corroborating_at;
                self.last = Some((sample.source, AmbientSnapshot {
                    lux: sample.lux,
                    sampled_at: at,
                    source_generation: self.generation,
                    suggested_percent: self.suggestion.update(sample.lux, at),
                }));
                self.issue = None;
                self.next = Some(at + PERIOD);
            }
            Err(issue) => {
                self.retire_source();
                self.issue = Some(issue);
                self.next = Some(completed + BACKOFF);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const A: Source = Source { directory: (3, 1), attribute: (3, 2), calibration: None };
    const B: Source = Source { directory: (3, 1), attribute: (3, 5), calibration: None };

    // Synthetic sysfs inventories carry identity even if their IIO number is
    // reused. No real files, sensor or permissions are needed on any test host.
    struct Fixture {
        lists: VecDeque<Vec<Source>>,
        text: &'static str,
        reads: usize,
    }
    impl Iio for Fixture {
        type OpenDevice = Source;
        fn candidates(
            &mut self,
            _: &dyn Fn() -> bool,
        ) -> Result<Vec<(Source, Source)>, AmbientIssue> {
            Ok(self.lists.pop_front().expect("only expected scans")
                .into_iter().map(|id| (id, id)).collect())
        }
        fn input(&mut self, _: &mut Source) -> Result<String, AmbientIssue> {
            self.reads += 1;
            Ok(self.text.to_owned())
        }
    }
    fn fixture(lists: Vec<Vec<Source>>, text: &'static str) -> Fixture {
        Fixture { lists: lists.into(), text, reads: 0 }
    }

    // Recreate the adapter's fixed attribute inventory in memory, but use
    // the real selector, calibration, double observation, and cache paths.
    #[derive(Clone, Copy)]
    struct RawInventory {
        name: &'static str,
        source: Source,
        scale: Option<&'static str>,
        offset: Option<&'static str>,
    }

    const RAW_BEFORE_SLEEP: RawInventory = RawInventory {
        name: "iio:device4",
        source: A,
        scale: Some("0.25\n"),
        offset: Some("-4\n"),
    };
    const RAW_AFTER_SLEEP: RawInventory = RawInventory {
        name: "iio:device17",
        source: Source { directory: (3, 11), attribute: (3, 12), calibration: None },
        scale: Some("0.5\n"),
        offset: None,
    };

    struct RawFixture {
        scans: VecDeque<RawInventory>,
        raw: &'static str,
        reads: usize,
    }

    impl Iio for RawFixture {
        type OpenDevice = Source;

        fn candidates(
            &mut self,
            valid: &dyn Fn() -> bool,
        ) -> Result<Vec<(Source, Source)>, AmbientIssue> {
            let inv = self.scans.pop_front().expect("only expected scans");
            if !is_iio_device(inv.name) {
                return Ok(Vec::new());
            }
            let channel = select_channel(|name| {
                if !valid() {
                    return Err(AmbientIssue::Stale);
                }
                Ok(match name {
                    RAW => true,
                    SCALE => inv.scale.is_some(),
                    OFFSET => inv.offset.is_some(),
                    _ => false,
                })
            })?;
            let Some(Channel::Calibrated { raw: RAW, scale: SCALE, offset }) = channel else {
                panic!("synthetic inventory selects only its calibrated illuminance channel");
            };
            let calibration = Calibration::new(
                ((inv.source.directory.0, inv.source.attribute.1 + 1), inv.scale.unwrap()),
                offset.map(|_| {
                    ((inv.source.directory.0, inv.source.attribute.1 + 2), inv.offset.unwrap())
                }),
            )?;
            let source = Source { calibration: Some(calibration), ..inv.source };
            Ok(vec![(source, source)])
        }

        fn input(&mut self, _: &mut Source) -> Result<String, AmbientIssue> {
            self.reads += 1;
            Ok(self.raw.to_owned())
        }
    }

    fn observe_raw(
        scans: impl IntoIterator<Item = RawInventory>,
        raw: &'static str,
        expected_reads: usize,
    ) -> Result<Sample, AmbientIssue> {
        let mut fixture = RawFixture { scans: scans.into_iter().collect(), raw, reads: 0 };
        let result = observe(&mut fixture, &|| true);
        assert!(fixture.scans.is_empty());
        assert_eq!(fixture.reads, expected_reads);
        result
    }

    #[test]
    fn w53_m42m_ambient_resume_requires_calibrated_replacement_and_own_sample_window() {
        let mut c = Cache::default();
        let t = Instant::now();
        let before = observe_raw([RAW_BEFORE_SLEEP; 2], "484\n", 1).unwrap();
        // Offset and scale are both applied in lux, not guessed from counts.
        assert_eq!(before.lux, 120.0);
        for at in [t, t + PERIOD] {
            let ticket = c.request(at).unwrap();
            c.complete(ticket, at, at, Ok(before));
        }
        let (_, steady, true) = c.adaptive_sample(t + PERIOD).unwrap() else {
            panic!("the old calibrated source must settle before sleep");
        };
        assert_eq!(steady.suggested_percent, Some(44));

        let before_suspend = t + PERIOD * 2;
        let retired_ticket = c.request(before_suspend).unwrap();
        c.invalidate();
        let wake = before_suspend + Duration::from_millis(100);
        let unknown_ticket = c.request(wake).unwrap();
        c.complete(retired_ticket, before_suspend, wake, Ok(before));
        assert!(c.pending_matches(unknown_ticket));
        assert_eq!(c.view(wake), AmbientLightView::Pending);
        assert!(c.adaptive_sample(wake).is_none());

        let missing_scale = RawInventory { scale: None, ..RAW_AFTER_SLEEP };
        let unknown = observe_raw([missing_scale], "1000\n", 0);
        assert_eq!(unknown, Err(AmbientIssue::ReadFailed));
        c.complete(unknown_ticket, wake, wake, unknown);
        assert_eq!(c.view(wake), AmbientLightView::Unavailable(AmbientIssue::ReadFailed));
        assert!(c.adaptive_sample(wake).is_none());
        assert_eq!(c.request(wake + BACKOFF - Duration::from_millis(1)), None);

        let retry = wake + BACKOFF;
        let fresh_ticket = c.request(retry).unwrap();
        c.complete(unknown_ticket, wake, retry, Ok(before));
        assert!(c.pending_matches(fresh_ticket));
        let fresh = observe_raw([RAW_AFTER_SLEEP; 2], "1000\n", 1).unwrap();
        assert_ne!(fresh.source.directory, before.source.directory);
        assert_eq!(fresh.lux, 500.0);
        c.complete(fresh_ticket, retry, retry, Ok(fresh));
        let (source, first, false) = c.adaptive_sample(retry).unwrap() else {
            panic!("a replacement must earn its own stable suggestion");
        };
        assert_eq!(source, fresh.source);
        assert!(first.source_generation > steady.source_generation);
        assert_eq!(first.suggested_percent, None);

        let next = retry + PERIOD;
        let slow = observe_raw([RAW_AFTER_SLEEP; 2], "1008\n", 1).unwrap();
        assert_eq!(slow.lux, 504.0);
        let next_ticket = c.request(next).unwrap();
        c.complete(next_ticket, next, next, Ok(slow));
        let (source, settled, true) = c.adaptive_sample(next).unwrap() else {
            panic!("legal slow changes within the new source must settle");
        };
        assert_eq!(source, fresh.source);
        assert_eq!(settled.source_generation, first.source_generation);
        assert_eq!(settled.suggested_percent, Some(62));
        assert!(c.adaptive_sample(next + VALID - Duration::from_millis(1)).is_some());
        assert!(c.adaptive_sample(next + VALID).is_none());
    }

    #[test]
    fn w53_m42m_ambient_recheck_fences_replacement_and_calibration_loss() {
        let missing_scale = RawInventory { scale: None, ..RAW_AFTER_SLEEP };
        assert_eq!(
            observe_raw([RAW_BEFORE_SLEEP, RAW_AFTER_SLEEP], "484\n", 1),
            Err(AmbientIssue::Stale),
        );
        let failed = observe_raw([RAW_AFTER_SLEEP, missing_scale], "1000\n", 1);
        assert_eq!(failed, Err(AmbientIssue::ReadFailed));

        let t = Instant::now();
        let mut c = Cache::default();
        let sample = observe_raw([RAW_AFTER_SLEEP; 2], "1000\n", 1).unwrap();
        let id = c.request(t).unwrap();
        let within = t + PROBE_BUDGET - Duration::from_millis(1);
        c.complete(id, t, within, Ok(sample));
        assert!(matches!(c.adaptive_sample(within), Some((_, _, false))));
        let retry = t + PERIOD;
        let id = c.request(retry).unwrap();
        c.complete(id, retry, retry, failed);
        assert_eq!(c.view(retry), AmbientLightView::Unavailable(AmbientIssue::ReadFailed));
        assert!(c.adaptive_sample(retry).is_none());

        let at = retry + BACKOFF;
        let id = c.request(at).unwrap();
        c.complete(id, at, at + PROBE_BUDGET, Ok(sample));
        let end = at + PROBE_BUDGET;
        assert_eq!(c.view(end), AmbientLightView::Unavailable(AmbientIssue::Stale));
        assert!(c.adaptive_sample(end).is_none());
    }

    #[test]
    fn w52_ambient_zero_and_fraction_are_real_lux_no_other_unit() {
        for (text, lux) in [("0\n", 0.0), ("12.375\n", 12.375)] {
            let mut fs = fixture(vec![vec![A], vec![A]], text);
            assert_eq!(observe(&mut fs, &|| true), Ok(Sample { source: A, lux }));
            assert_eq!(fs.reads, 1);
        }
        for bad in ["", "-0", "-1", "0x10", "NaN", "inf", "1e3", "10 lx", "1\n2", "1..2"] {
            assert_eq!(parse_lux(bad), Err(AmbientIssue::ReadFailed), "{bad}");
        }
        for other in ["iio:device", "iio:device1e2", "backlight", "trigger0"] {
            assert!(!is_iio_device(other));
        }
        assert!(is_iio_device("iio:device12"));
    }

    #[test]
    fn m27e_ambient_selects_only_processed_or_calibrated_illuminance_channels() {
        let pick = |names: &[&str]| select_channel(|name| Ok(names.contains(&name)));
        assert_eq!(pick(&["in_intensity_clear_raw", "in_intensity_clear_scale"]), Ok(None));
        assert_eq!(pick(&["in_intensity_clear_input", "in_proximity_raw"]), Ok(None));
        assert_eq!(pick(&[INPUT, RAW, SCALE, CLEAR_RAW]), Ok(Some(Channel::Processed(INPUT))));
        assert_eq!(pick(&[CLEAR_INPUT]), Ok(Some(Channel::Processed(CLEAR_INPUT))));
        assert_eq!(pick(&[RAW]), Err(AmbientIssue::ReadFailed));
        assert_eq!(pick(&[RAW, SCALE]), Ok(Some(Channel::Calibrated { raw: RAW, scale: SCALE, offset: None })));
        assert_eq!(pick(&[CLEAR_RAW, CLEAR_SCALE, CLEAR_OFFSET]),
            Ok(Some(Channel::Calibrated { raw: CLEAR_RAW, scale: CLEAR_SCALE, offset: Some(CLEAR_OFFSET) })));
        assert_eq!(pick(&[CLEAR_RAW, SCALE, OFFSET]),
            Ok(Some(Channel::Calibrated { raw: CLEAR_RAW, scale: SCALE, offset: Some(OFFSET) })));
        assert_eq!(pick(&[RAW, CLEAR_RAW, SCALE]), Err(AmbientIssue::Ambiguous));
        assert_eq!(select_channel(|_| Err(AmbientIssue::PermissionDenied)), Err(AmbientIssue::PermissionDenied));
    }

    #[test]
    fn m27e_ambient_calibration_identity_values_and_signed_offset_fence_samples() {
        let raw = |scale: &str, offset: Option<&str>| Source { calibration: Some(Calibration::new(((3, 6), scale),
            offset.map(|value| ((3, 7), value))).unwrap()), ..A };
        let source = raw("0.25", Some("-4"));
        let mut fs = fixture(vec![vec![source], vec![source]], "12");
        assert_eq!(observe(&mut fs, &|| true), Ok(Sample { source, lux: 2.0 }));
        let mut fs = fixture(vec![vec![source], vec![source]], "4");
        assert_eq!(observe(&mut fs, &|| true), Ok(Sample { source, lux: 0.0 }));
        let mut fs = fixture(vec![vec![source], vec![source]], "3");
        assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::ReadFailed));
        for bad in ["0", "-1", "NaN", "inf", "1 lx", "1e3", ""] {
            assert_eq!(Calibration::new(((3, 6), bad), None), Err(AmbientIssue::ReadFailed));
        }
        assert_eq!(Calibration::new(((3, 6), "0.25"), Some(((3, 7), "invalid"))), Err(AmbientIssue::ReadFailed));
        let shifted = raw("0.5", Some("-4"));
        let offset_changed = raw("0.25", Some("-2"));
        let offset_disappeared = raw("0.25", None);
        let scale_replaced = Source { calibration: Some(Calibration::new(((3, 8), "0.25"),
            Some(((3, 7), "-4"))).unwrap()), ..A };
        for changed in [shifted, offset_changed, offset_disappeared, scale_replaced, A] {
            let mut fs = fixture(vec![vec![source], vec![changed]], "12");
            assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::Stale));
        }

        let at = Instant::now();
        let mut cache = Cache::default();
        for (now, source, value) in [(at, source, 2.0), (at + PERIOD, source, 2.0),
            (at + PERIOD * 2, shifted, 4.0)] {
            let ticket = cache.request(now).unwrap();
            cache.complete(ticket, now, now, Ok(Sample { source, lux: value }));
        }
        let (_, measured, stable) = cache.adaptive_sample(at + PERIOD * 2).unwrap();
        assert_eq!(measured.source_generation, 2);
        assert_eq!(measured.suggested_percent, None);
        assert!(!stable);
        let old = cache.request(at + PERIOD * 3).unwrap();
        cache.invalidate();
        let fresh = cache.request(at + PERIOD * 3).unwrap();
        cache.complete(old, at + PERIOD * 3, at + PERIOD * 3, Ok(Sample { source, lux: 2.0 }));
        assert!(cache.adaptive_sample(at + PERIOD * 3).is_none());
        cache.complete(fresh, at + PERIOD * 3, at + PERIOD * 3, Ok(Sample { source: shifted, lux: 4.0 }));
        assert!(matches!(cache.adaptive_sample(at + PERIOD * 3), Some((s, _, false)) if s == shifted));
    }

    #[test]
    fn w52_ambient_candidates_never_guess_or_reuse_lux_across_hotplug() {
        let mut fs = fixture(vec![vec![]], "0");
        assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::NoSensor));
        assert_eq!(fs.reads, 0);
        let mut fs = fixture(vec![vec![A, B]], "0");
        assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::Ambiguous));
        assert_eq!(fs.reads, 0);
        let mut fs = fixture(vec![vec![A], vec![B]], "0");
        assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::Stale));
        let mut fs = fixture(vec![vec![A], vec![]], "0");
        assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::NoSensor));
        let mut fs = fixture(vec![vec![A], vec![A, B]], "0");
        assert_eq!(observe(&mut fs, &|| true), Err(AmbientIssue::Ambiguous));
        let mut fs = fixture(vec![], "0");
        assert_eq!(observe(&mut fs, &|| false), Err(AmbientIssue::Stale));
    }

    #[test]
    fn w52_ambient_empty_input_service_state_never_creates_capability() {
        let classify = |unit: &str| with_missing_input_context(
            Err(AmbientIssue::NoSensor), &|| true, || Some(unit.to_owned()),
        );
        for state in ["inactive", "activating", "failed", "deactivating"] {
            assert_eq!(classify(&format!("ActiveState={state}\nLoadState=loaded\n")),
                Err(AmbientIssue::ServiceNotReady));
        }
        for unit in ["LoadState=loaded\nActiveState=active\n",
            "ActiveState=inactive\nLoadState=not-found\n"]
        {
            assert_eq!(classify(unit), Err(AmbientIssue::NoSensor));
        }
        for unit in ["", "ActiveState=inactive", "LoadState=loaded\nActiveState=active\nActiveState=inactive"] {
            assert_eq!(classify(unit), Err(AmbientIssue::Stale));
        }
        assert_eq!(with_missing_input_context(Err(AmbientIssue::NoSensor), &|| true, || None),
            Err(AmbientIssue::Stale));

        let should_not_read = || panic!("only empty inventory may read unit state");
        for observation in [Ok(Sample { source: A, lux: 0.0 }),
            Err(AmbientIssue::Ambiguous), Err(AmbientIssue::PermissionDenied), Err(AmbientIssue::Stale)]
        {
            assert_eq!(with_missing_input_context(observation, &|| true, should_not_read), observation);
        }
        assert_eq!(with_missing_input_context(Err(AmbientIssue::NoSensor), &|| false, should_not_read),
            Err(AmbientIssue::Stale));

        let valid = std::cell::Cell::new(true);
        assert_eq!(with_missing_input_context(Err(AmbientIssue::NoSensor), &|| valid.get(), || {
            valid.set(false); // Suspend or foreground owner retirement while reading.
            Some("LoadState=loaded\nActiveState=inactive\n".to_owned())
        }), Err(AmbientIssue::Stale));
    }

    #[test]
    fn w52_ambient_unready_service_recovers_only_with_new_verified_device() {
        let mut c = Cache::default();
        let at = Instant::now();
        let old = c.request(at).unwrap();
        c.complete(old, at, at, Ok(Sample { source: A, lux: 42.0 }));
        let gone_at = at + PERIOD;
        let gone = c.request(gone_at).unwrap();
        c.complete(gone, gone_at, gone_at, with_missing_input_context(
            Err(AmbientIssue::NoSensor), &|| true,
            || Some("LoadState=loaded\nActiveState=inactive\n".to_owned()),
        ));
        assert_eq!(c.view(gone_at), AmbientLightView::Unavailable(AmbientIssue::ServiceNotReady));
        assert!(c.adaptive_sample(gone_at).is_none());
        assert_eq!(c.wakeup(gone_at), Some(BACKOFF));
        assert!(c.request(gone_at + PERIOD).is_none());

        let resume_at = gone_at + PERIOD; // Resume bypasses the old backoff, not identity proof.
        c.invalidate();
        let new = c.request(resume_at).unwrap();
        c.complete(gone, resume_at, resume_at, Ok(Sample { source: A, lux: 42.0 }));
        assert_eq!(c.view(resume_at), AmbientLightView::Pending);
        let mut replacement = fixture(vec![vec![B], vec![B]], "0");
        c.complete(new, resume_at, resume_at, observe(&mut replacement, &|| true));
        assert!(matches!(c.view(resume_at), AmbientLightView::Observed(sample)
            if sample.lux == 0.0 && sample.source_generation == 2));
        assert!(matches!(c.adaptive_sample(resume_at), Some((B, _, false))));
    }

    #[test]
    fn w52_ambient_pending_permission_absence_and_recovery_use_current_ticket_only() {
        let mut c = Cache::default();
        let t = Instant::now();
        c.invalidate();
        assert_eq!(c.view(t), AmbientLightView::Unavailable(AmbientIssue::Stale));
        let old = c.request(t).unwrap();
        assert_eq!(c.view(t), AmbientLightView::Pending);
        c.complete(old, t, t, Err(AmbientIssue::PermissionDenied));
        assert_eq!(c.view(t), AmbientLightView::Unavailable(AmbientIssue::PermissionDenied));
        assert!(c.adaptive_sample(t).is_none());
        assert!(c.request(t + BACKOFF - Duration::from_millis(1)).is_none());
        let retry = t + BACKOFF;
        let ticket = c.request(retry).unwrap();
        assert_eq!(c.view(retry), AmbientLightView::Unavailable(AmbientIssue::PermissionDenied));
        c.complete(ticket, retry, retry, Err(AmbientIssue::NoSensor));
        assert_eq!(c.view(retry), AmbientLightView::Unavailable(AmbientIssue::NoSensor));
        c.invalidate();
        let current = c.request(retry).unwrap();
        c.complete(ticket, retry, retry, Ok(Sample { source: A, lux: 75.0 }));
        assert_eq!(c.view(retry), AmbientLightView::Pending);
        assert!(c.adaptive_sample(retry).is_none());
        c.complete(current, retry, retry, Ok(Sample { source: B, lux: 0.0 }));
        assert!(matches!(c.view(retry), AmbientLightView::Observed(v) if v.lux == 0.0));
    }

    #[test]
    fn w52_ambient_freshness_and_single_flight_do_not_renew_on_draw() {
        let mut c = Cache::default();
        let t = Instant::now();
        let old = c.request(t).unwrap();
        assert_eq!(c.request(t + VALID), None);
        c.complete(old, t, t + PROBE_BUDGET, Ok(Sample { source: A, lux: 0.0 }));
        assert_eq!(c.view(t + PROBE_BUDGET), AmbientLightView::Unavailable(AmbientIssue::Stale));
        let baseline = t + PROBE_BUDGET;
        for i in 1..30 {
            assert_eq!(c.request(baseline + Duration::from_secs(i)), None);
        }
        let now = baseline + BACKOFF;
        let fresh = c.request(now).unwrap();
        c.complete(fresh, now, now, Ok(Sample { source: A, lux: 0.0 }));
        assert!(matches!(c.view(now), AmbientLightView::Observed(v) if v.lux == 0.0));
        assert_eq!(c.wakeup(now), Some(PERIOD));
        assert_eq!(c.view(now + VALID), AmbientLightView::Unavailable(AmbientIssue::Stale));
    }

    #[test]
    fn w52_ambient_suggestion_is_debounced_and_fails_closed_on_resume() {
        let mut c = Cache::default();
        let t = Instant::now();
        let publish = |c: &mut Cache, at, source, lux| {
            let id = c.request(at).unwrap();
            c.complete(id, at, at, Ok(Sample { source, lux }));
            let AmbientLightView::Observed(v) = c.view(at) else { panic!("actual sample expected") };
            v
        };
        let first = publish(&mut c, t, A, 100.0);
        assert_eq!(first.suggested_percent, None);
        let steady = publish(&mut c, t + PERIOD, A, 105.0);
        assert_eq!(steady.source_generation, first.source_generation);
        assert!(steady.suggested_percent.is_some());
        let flash = publish(&mut c, t + PERIOD * 2, A, 10_000.0);
        assert_eq!(flash.suggested_percent, steady.suggested_percent);
        let replaced = publish(&mut c, t + PERIOD * 3, B, 10_000.0);
        assert!(replaced.source_generation > steady.source_generation);
        assert_eq!(replaced.suggested_percent, None);
        let t = t + PERIOD * 4;
        let before_suspend = c.request(t).unwrap();
        c.invalidate();
        assert_eq!(c.view(t), AmbientLightView::Unavailable(AmbientIssue::Stale));
        assert!(c.adaptive_sample(t).is_none());
        let fresh = c.request(t).unwrap();
        assert_eq!(c.view(t), AmbientLightView::Pending);
        c.complete(before_suspend, t, t, Ok(Sample { source: B, lux: 20.0 }));
        assert_eq!(c.view(t), AmbientLightView::Pending);
        assert!(c.pending_matches(fresh));
        assert!(c.adaptive_sample(t).is_none());
        c.complete(fresh, t, t, Ok(Sample { source: B, lux: 0.0 }));
        assert!(matches!(c.view(t), AmbientLightView::Observed(v)
            if v.source_generation > replaced.source_generation && v.suggested_percent.is_none()));
    }

    #[test]
    fn m28c_ambient_wakeup_avoids_zero_spin_and_invalid_lux_fails_closed_before_recovery() {
        let mut c = Cache::default();
        let t = Instant::now();
        let first = c.request(t).unwrap();
        c.complete(first, t, t, Ok(Sample { source: A, lux: 120.0 }));
        // Once the next poll deadline has passed without a new request, wakeup
        // must not return Duration::ZERO (which would spin-repaint at 0ms).
        assert_eq!(c.wakeup(t + PERIOD), Some(VALID - PERIOD));
        assert_eq!(c.wakeup(t + VALID), None);

        // Non-finite or negative lux fails closed without manufacturing a 100%
        // brightness suggestion, enters backoff, and recovers cleanly afterward.
        for bad in [f64::NAN, f64::INFINITY, -1.0] {
            let mut invalid = Cache::default();
            let id = invalid.request(t).unwrap();
            invalid.complete(id, t, t, Ok(Sample { source: A, lux: bad }));
            assert_eq!(invalid.view(t), AmbientLightView::Unavailable(AmbientIssue::ReadFailed));
            assert!(invalid.adaptive_sample(t).is_none());
            assert_eq!(invalid.wakeup(t), Some(BACKOFF));
            assert_eq!(invalid.wakeup(t + BACKOFF), None);

            let recover_at = t + BACKOFF;
            let rec1 = invalid.request(recover_at).unwrap();
            invalid.complete(rec1, recover_at, recover_at, Ok(Sample { source: A, lux: 30.0 }));
            assert!(matches!(invalid.adaptive_sample(recover_at), Some((A, snap, false)) if snap.suggested_percent.is_none()));
            let rec2_at = recover_at + PERIOD;
            let rec2 = invalid.request(rec2_at).unwrap();
            invalid.complete(rec2, rec2_at, rec2_at, Ok(Sample { source: A, lux: 30.0 }));
            assert!(matches!(invalid.adaptive_sample(rec2_at), Some((A, snap, true)) if snap.suggested_percent == Some(30)));
        }
    }

    #[test]
    fn m28y_ambient_filters_rapid_jitter_across_disconnect_sleep_gap_and_recovery() {
        let mut c = Cache::default();
        let t0 = Instant::now();
        let push = |c: &mut Cache, at: Instant, completed: Instant, sample: Result<Sample, AmbientIssue>| {
            let id = c.request(at).unwrap();
            c.complete(id, at, completed, sample);
        };

        // Establish a steady baseline (120 lx -> 44%).
        push(&mut c, t0, t0, Ok(Sample { source: A, lux: 120.0 }));
        assert!(matches!(c.adaptive_sample(t0), Some((A, s, false))
            if s.source_generation == 1 && s.suggested_percent.is_none()));
        let t1 = t0 + PERIOD;
        push(&mut c, t1, t1, Ok(Sample { source: A, lux: 120.0 }));
        assert!(matches!(c.adaptive_sample(t1), Some((A, s, true))
            if s.source_generation == 1 && s.suggested_percent == Some(44)));

        // Rapid alternating swings stay unstable and never shift the suggestion.
        let t2 = t1 + PERIOD;
        push(&mut c, t2, t2, Ok(Sample { source: A, lux: 10_000.0 }));
        assert!(matches!(c.adaptive_sample(t2), Some((A, s, false)) if s.suggested_percent == Some(44)));
        let t3 = t2 + PERIOD;
        push(&mut c, t3, t3, Ok(Sample { source: A, lux: 0.0 }));
        assert!(matches!(c.adaptive_sample(t3), Some((A, s, false)) if s.suggested_percent == Some(44)));
        let t4 = t3 + PERIOD;
        push(&mut c, t4, t4, Ok(Sample { source: A, lux: 10_000.0 }));
        assert!(matches!(c.adaptive_sample(t4), Some((A, s, false)) if s.suggested_percent == Some(44)));
        let t5 = t4 + PERIOD;
        push(&mut c, t5, t5, Ok(Sample { source: A, lux: 120.0 }));
        assert!(matches!(c.adaptive_sample(t5), Some((A, s, true)) if s.suggested_percent == Some(44)));

        // A sleep/suspend gap (>= VALID) resets debounce and bumps generation.
        let wake = t5 + VALID;
        push(&mut c, wake, wake, Ok(Sample { source: A, lux: 10_000.0 }));
        assert!(matches!(c.adaptive_sample(wake), Some((A, s, false))
            if s.source_generation == 2 && s.suggested_percent.is_none()));
        // Sub-debounce repeat (< DEBOUNCE) still withholds stability.
        let short_req = wake + PERIOD;
        let short_id = c.request(short_req).unwrap();
        let short_at = wake + DEBOUNCE - Duration::from_millis(1);
        c.complete(short_id, short_at, short_at + Duration::from_millis(1), Ok(Sample { source: A, lux: 10_000.0 }));
        assert!(matches!(c.adaptive_sample(short_at + Duration::from_millis(1)), Some((A, s, false))
            if s.source_generation == 2 && s.suggested_percent.is_none()));
        let settled = short_at + PERIOD;
        push(&mut c, settled, settled, Ok(Sample { source: A, lux: 10_000.0 }));
        assert!(matches!(c.adaptive_sample(settled), Some((A, s, true))
            if s.source_generation == 2 && s.suggested_percent == Some(100)));

        // Sensor disconnect clears suggestion, enters backoff, and rejects stale
        // in-flight samples across invalidate/recovery.
        let drop_at = settled + PERIOD;
        push(&mut c, drop_at, drop_at, Err(AmbientIssue::NoSensor));
        assert_eq!(c.view(drop_at), AmbientLightView::Unavailable(AmbientIssue::NoSensor));
        assert!(c.adaptive_sample(drop_at).is_none());
        assert!(c.request(drop_at + PERIOD).is_none());

        let rec = drop_at + BACKOFF;
        let stale_id = c.request(rec).unwrap();
        c.invalidate();
        let fresh_id = c.request(rec).unwrap();
        c.complete(stale_id, rec, rec, Ok(Sample { source: A, lux: 0.0 }));
        assert_eq!(c.view(rec), AmbientLightView::Pending);
        assert!(c.adaptive_sample(rec).is_none());
        c.complete(fresh_id, rec, rec, Ok(Sample { source: A, lux: 120.0 }));
        assert!(matches!(c.adaptive_sample(rec), Some((A, s, false))
            if s.source_generation == 3 && s.suggested_percent.is_none()));
        let rec2 = rec + PERIOD;
        let fresh2 = c.request(rec2).unwrap();
        c.complete(fresh2, rec2, rec2, Ok(Sample { source: A, lux: 120.0 }));
        assert!(matches!(c.adaptive_sample(rec2), Some((A, s, true))
            if s.source_generation == 3 && s.suggested_percent == Some(44)));
    }
    #[test]
    fn m56t_capture_budget_and_expiry_use_capture_not_delivery() {
        for (delay,accepted) in [(PROBE_BUDGET-Duration::from_millis(1),true),(PROBE_BUDGET,false)] {
            let mut c=Cache::default();
            let at=Instant::now();
            let id=c.request(at).unwrap();
            c.complete(id,at,at+delay,Ok(Sample{source:A,lux:0.0}));
            if accepted {
                let (src,snap,stable)=c.adaptive_sample(at+delay).unwrap();
                assert_eq!((src,snap.sampled_at,stable),(A,at,false));
                assert!(c.adaptive_sample(at+VALID-Duration::from_millis(1)).is_some());
                assert!(c.adaptive_sample(at+VALID).is_none());
                let next=at+PERIOD;
                let follow=c.request(next).unwrap();
                c.complete(follow,next,next+delay,Ok(Sample{source:A,lux:0.0}));
                let (src,snap,stable)=c.adaptive_sample(next+delay).unwrap();
                assert_eq!((src,snap.sampled_at,snap.suggested_percent,stable),(A,next,Some(12),true));
                assert!(c.adaptive_sample(next+VALID).is_none());
            }else{
                assert_eq!(c.view(at+delay),AmbientLightView::Unavailable(AmbientIssue::Stale));
                assert!(c.request(at+delay+BACKOFF-Duration::from_millis(1)).is_none());
                assert!(c.request(at+delay+BACKOFF).is_some());
            }
        }
    }

}

#[cfg(test)]
mod m43r_ambient_gap_tests {
    use super::*;

    #[test]
    fn m43r_ambient_missed_poll_restarts_unconfirmed_swing_without_losing_settled_advice() {
        let source = Source { directory: (8, 1), attribute: (8, 2), calibration: None };
        let t = Instant::now();
        let publish = |cache: &mut Cache, at: Instant, lux: f64| {
            let ticket = cache.request(at).expect("poll due");
            cache.complete(ticket, at, at, Ok(Sample { source, lux }));
            let (actual, snap, stable) = cache.adaptive_sample(at).expect("timely sample");
            assert_eq!(actual, source);
            assert_eq!(snap.sampled_at, at);
            assert_eq!(snap.lux, lux);
            (snap.source_generation, snap.suggested_percent, stable)
        };

        for gap in [PERIOD * 2 - Duration::from_millis(1), PERIOD * 2, VALID - Duration::from_millis(1)] {
            let mut cache = Cache::default();
            let (generation, _, false) = publish(&mut cache, t, 120.0) else {
                panic!("first ordinary read is not stable");
            };
            assert_eq!(publish(&mut cache, t + PERIOD, 120.0), (generation, Some(44), true));
            let flash = t + PERIOD * 2;
            assert_eq!(publish(&mut cache, flash, 10_000.0), (generation, Some(44), false));
            let next = flash + gap;
            let missed = gap >= PERIOD * 2;
            assert_eq!(
                publish(&mut cache, next, 10_000.0),
                (generation, Some(if missed { 44 } else { 100 }), !missed),
                "consecutive proof across {gap:?}",
            );
            assert_eq!(publish(&mut cache, next + PERIOD, 10_000.0), (generation, Some(100), true));
        }
    }
}
