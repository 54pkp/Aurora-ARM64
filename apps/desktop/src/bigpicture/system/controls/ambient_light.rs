//! Single-source processed IIO lux. No backlight, raw-count, or write interface.
use super::{AmbientIssue, AmbientLightView, AmbientSnapshot, ambient_brightness_suggestion};
use std::time::{Duration, Instant};

pub(in crate::bigpicture::system) const INPUT: &str = "in_illuminance_input";
pub(in crate::bigpicture::system) const INPUT_LIMIT: usize = 64;
pub(in crate::bigpicture::system) const PROBE_BUDGET: Duration = Duration::from_millis(350);
const PERIOD: Duration = Duration::from_secs(2);
const VALID: Duration = Duration::from_secs(6);
const BACKOFF: Duration = Duration::from_secs(30);
const DEBOUNCE: Duration = Duration::from_secs(2);
const DEADBAND: u8 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture::system) struct Source {
    pub directory: (u64, u64),
    pub attribute: (u64, u64),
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

fn parse_lux(text: &str) -> Result<f64, AmbientIssue> {
    let text = text.trim();
    if text.len() > INPUT_LIMIT
        || text.is_empty()
        || !text.bytes().all(|c| c.is_ascii_digit() || c == b'.')
    {
        return Err(AmbientIssue::ReadFailed);
    }
    text.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or(AmbientIssue::ReadFailed)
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
    let lux = parse_lux(&sysfs.input(&mut bound)?)?;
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

    pub(in crate::bigpicture::system) fn pending_matches(&self, ticket:u64)->bool {self.pending==Some(ticket)}

    pub fn wakeup(&self, now: Instant) -> Option<Duration> {
        let refresh = self.pending.is_none().then_some(self.next).flatten()
            .map(|time| time.saturating_duration_since(now));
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
        match if timely { sample } else { Err(AmbientIssue::Stale) } {
            Ok(sample) => {
                let continuous = self.last.is_some_and(|(source, previous)| {
                    sample.source == source
                        && at.checked_duration_since(previous.sampled_at)
                            .is_some_and(|age| !age.is_zero() && age < VALID)
                        && completed.checked_duration_since(previous.sampled_at)
                            .is_some_and(|age| age < VALID)
                });
                if !continuous {
                    self.retire_source();
                    self.generation = self.generation.saturating_add(1);
                }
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

    const A: Source = Source { directory: (3, 1), attribute: (3, 2) };
    const B: Source = Source { directory: (3, 1), attribute: (3, 5) };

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
}
