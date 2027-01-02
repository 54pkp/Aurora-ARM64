//! Read-only civil clock projection; no service call or clock setting.
use std::time::{Duration, Instant};

pub(super) const RECHECK: Duration = Duration::from_secs(5);
pub(super) const MAX_AGE: Duration = Duration::from_secs(8);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Reading {
    pub(super) utc_minute: u64,
    pub(super) window: (u64, u64),
    pub(super) label: String,
}

impl Reading {
    fn from_offset(utc: u64, offset_secs: i64) -> Option<Self> {
        if offset_secs.unsigned_abs() >= 86_400 {
            return None;
        }
        let local = ((utc % 86_400) as i64 + offset_secs).rem_euclid(86_400) as u64;
        let min = local / 60;
        Some(Self {
            utc_minute: utc / 60,
            window: (
                utc.saturating_sub(local % 60),
                utc.checked_add(60 - local % 60)?,
            ),
            label: format!("{:02}:{:02}", min / 60, min % 60),
        })
    }
}

pub(super) fn wall_seconds() -> Option<u64> {
    Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    )
}

pub(super) fn sample_is_current(utc: u64, minute: u64, (start, end): (u64, u64)) -> bool {
    utc / 60 == minute && (start..end).contains(&utc)
}

pub(super) fn should_read(
    utc: u64,
    sample: Option<(u64, (u64, u64))>,
    sampled_at: Option<Instant>,
    now: Instant,
) -> bool {
    sample.is_some_and(|(minute, until)| !sample_is_current(utc, minute, until))
        || sampled_at
            .and_then(|at| now.checked_duration_since(at))
            .is_none_or(|age| age >= RECHECK)
}

pub(super) fn age_remaining(now: Instant, at: Instant, limit: Duration) -> Option<Duration> {
    limit
        .checked_sub(now.checked_duration_since(at)?)
        .filter(|left| !left.is_zero())
}

/// Only the existing bounded clock worker uses this host path; the GUI reads
/// its cached report. Refresh libc's process-local timezone rules before the
/// single UTC-to-local conversion so a replaced /etc/localtime is observed.
/// This does not set the system timezone, change TZ, or call timedate1.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn read() -> Option<Reading> {
    unsafe extern "C" {
        fn tzset();
    }

    if std::env::var_os("TZ").is_none() && std::fs::metadata("/etc/localtime").is_err() {
        return None;
    }
    let utc = wall_seconds()?;
    let source = libc::time_t::try_from(utc).ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: tzset takes no arguments; localtime_r writes only the supplied
    // tm and a non-null result establishes that it initialized that tm.
    let local = unsafe {
        tzset();
        if libc::localtime_r(&source, local.as_mut_ptr()).is_null() {
            return None;
        }
        local.assume_init()
    };
    Reading::from_offset(utc, local.tm_gmtoff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_time_includes_fractional_offsets_and_midnight_rollover() {
        for (utc, offset, text, wait) in [
            (0, -12_600, "20:30", 60),
            (0, 20_700, "05:45", 60),
            (18 * 3600 + 14 * 60 + 59, 20_700, "23:59", 1),
            (18 * 3600 + 15 * 60, 20_700, "00:00", 60),
            (0, 30, "00:00", 30),
        ] {
            let value = Reading::from_offset(utc, offset).unwrap();
            assert_eq!((value.label.as_str(), value.window.1 - utc), (text, wait));
            assert_eq!(value.utc_minute, utc / 60);
        }
        let split_minute = Reading::from_offset(35, 30).unwrap();
        assert!(!sample_is_current(20, 0, split_minute.window));
        assert!(sample_is_current(30, 0, split_minute.window));
        assert!(Reading::from_offset(u64::MAX, 0).is_none());
        assert!(Reading::from_offset(0, 86_400).is_none());
    }

    #[test]
    fn dst_spring_forward_and_fall_back_keep_distinct_source_minutes() {
        // Pacific transition fixtures: offsets read at each instant, never
        // inferred from local labels or re-used from the earlier sample.
        for (before, before_offset, after_offset, expected_before, expected_after) in [
            (1_772_963_999, -28_800, -25_200, "01:59", "03:00"),
            (1_793_523_599, -25_200, -28_800, "01:59", "01:00"),
        ] {
            let a = Reading::from_offset(before, before_offset).unwrap();
            let b = Reading::from_offset(before + 1, after_offset).unwrap();
            assert_eq!(a.label, expected_before);
            assert_eq!(b.label, expected_after);
            assert!(!sample_is_current(before + 1, a.utc_minute, a.window));
            assert!(!sample_is_current(before, b.utc_minute, b.window));
        }
    }

    #[test]
    fn repeated_frame_reads_wait_but_timezone_recheck_and_clock_steps_do_not() {
        let t = Instant::now();
        let utc = 3600 + 20;
        let first = Reading::from_offset(utc, 0).unwrap();
        let key = Some((first.utc_minute, first.window));
        for ms in 0..5000 {
            assert!(!should_read(
                utc + 1,
                key,
                Some(t),
                t + Duration::from_millis(ms)
            ));
        }
        assert!(should_read(utc + 1, key, Some(t), t + RECHECK));
        let new_zone = Reading::from_offset(utc + 1, 20_700).unwrap();
        assert_eq!(new_zone.utc_minute, first.utc_minute);
        assert_eq!(new_zone.label, "06:45");
        assert!(should_read(utc - 61, key, Some(t), t));
        assert!(should_read(utc + 61, key, Some(t), t));
        // A failed read retries once at the cadence, not once per frame.
        assert!(!should_read(utc, None, Some(t), t));
        assert!(should_read(utc, None, Some(t), t + RECHECK));
        assert_eq!(
            age_remaining(t + RECHECK, t, MAX_AGE),
            Some(MAX_AGE - RECHECK)
        );
        assert_eq!(age_remaining(t + MAX_AGE, t, MAX_AGE), None);
    }

    #[test]
    fn m45e_wall_rollback_across_civil_midnight_within_one_utc_minute() {
        let t = Instant::now();
        // A sub-minute offset puts civil midnight before the UTC boundary.
        // A rollback across it must invalidate the cache even when utc_minute agrees.
        let midnight = 86_400 - 30;
        let after = Reading::from_offset(midnight + 4, 30).unwrap();
        let before = Reading::from_offset(midnight - 1, 30).unwrap();
        let key = |r: &Reading| Some((r.utc_minute, r.window));
        assert_eq!(after.utc_minute, before.utc_minute);
        assert_eq!(
            (after.label.as_str(), before.label.as_str()),
            ("00:00", "23:59")
        );
        assert_eq!(after.window.0, midnight);
        assert_eq!(before.window.1, midnight);

        let returned = t + Duration::from_secs(1);
        assert!(!should_read(midnight, key(&after), Some(t), returned));
        assert!(!sample_is_current(
            midnight - 1,
            after.utc_minute,
            after.window
        ));
        assert!(should_read(midnight - 1, key(&after), Some(t), returned));
        assert!(sample_is_current(
            midnight - 1,
            before.utc_minute,
            before.window
        ));
        assert!(!should_read(
            midnight - 1,
            key(&before),
            Some(returned),
            returned
        ));
        // The next forward tick falls outside the replacement sample at the
        // exact half-open end and must request a fresh timezone conversion.
        assert!(should_read(
            midnight,
            key(&before),
            Some(returned),
            returned + Duration::from_secs(1),
        ));
    }

    #[test]
    fn m45e_same_window_offset_replacement_and_failed_read_keep_bounded_cadence() {
        let t = Instant::now();
        let utc = 3_620;
        let old = Reading::from_offset(utc, 20_700).unwrap();
        let key = |r: &Reading| Some((r.utc_minute, r.window));
        // Another timezone with a minute-aligned offset has the exact same
        // UTC key and civil boundaries. Only the bounded reread can find it.
        let new = Reading::from_offset(utc + 5, -12_600).unwrap();
        assert_eq!(key(&old), key(&new));
        assert_eq!((old.label.as_str(), new.label.as_str()), ("06:45", "21:30"));
        for ms in 0..5_000 {
            let now = t + Duration::from_millis(ms);
            assert!(!should_read(utc + ms / 1_000, key(&old), Some(t), now));
        }
        let reread = t + Duration::from_secs(5);
        assert!(should_read(utc + 5, key(&old), Some(t), reread));
        assert_eq!(
            age_remaining(reread, t, MAX_AGE),
            Some(Duration::from_secs(3))
        );
        let expiry = t + Duration::from_secs(8);
        assert_eq!(
            age_remaining(expiry - Duration::from_nanos(1), t, MAX_AGE),
            Some(Duration::from_nanos(1))
        );
        assert_eq!(age_remaining(expiry, t, MAX_AGE), None);
        assert_eq!(age_remaining(t, reread, MAX_AGE), None);

        for ms in 0..5_000 {
            let now = reread + Duration::from_millis(ms);
            let wall = utc + 5 + ms / 1_000;
            assert!(!should_read(wall, key(&new), Some(reread), now));
            assert!(!should_read(wall, None, Some(reread), now));
        }
        assert!(should_read(
            utc + 10,
            None,
            Some(reread),
            reread + Duration::from_secs(5)
        ));
    }

    #[test]
    fn m47u_resume_rejects_prior_day_even_if_the_label_and_minute_phase_match() {
        let then = Instant::now();
        let offset = 20_700;
        let utc = 2 * 86_400 + 18 * 3600 + 14 * 60 + 59;
        let old = Reading::from_offset(utc, offset).unwrap();
        let key = |r: &Reading| Some((r.utc_minute, r.window));
        assert_eq!(old.label, "23:59");
        assert!(!should_read(utc, key(&old), Some(then), then));

        // Model a monotonic source that barely advanced during suspension.
        // The old sample is young in monotonic time but wrong for today's wall time.
        let now = then + Duration::from_millis(1);
        let wake = utc + 86_400;
        assert!(age_remaining(now, then, MAX_AGE).is_some());
        let same_time_next_day = Reading::from_offset(wake, offset).unwrap();
        assert_eq!(same_time_next_day.label, old.label);
        assert_ne!(same_time_next_day.utc_minute, old.utc_minute);
        assert!(!sample_is_current(wake, old.utc_minute, old.window));
        assert!(should_read(wake, key(&old), Some(then), now));
        assert!(!should_read(wake, key(&same_time_next_day), Some(now), now));

        let midnight = wake + 1;
        assert_eq!(same_time_next_day.window.1, midnight);
        assert!(should_read(
            midnight,
            key(&same_time_next_day),
            Some(now),
            now
        ));
        let current = Reading::from_offset(midnight, offset).unwrap();
        assert_eq!(current.label, "00:00");
        assert!(sample_is_current(
            midnight,
            current.utc_minute,
            current.window
        ));
        assert!(!sample_is_current(wake, current.utc_minute, current.window));
    }

    #[test]
    fn m55e_future_attempt_cannot_hide_cross_zone_midnight_recheck() {
        let now = Instant::now();
        let wall = 86_400 - 32;
        let old = Reading::from_offset(wall, 0).unwrap();
        let key = |reading: &Reading| Some((reading.utc_minute, reading.window));
        let obsolete_at = now + Duration::from_secs(1);

        // After an anomalous monotonic regression, an old attempt falls in
        // the future. The wall-clock key can still match even though the
        // user's timezone has changed; it is not a freshness certificate.
        let wake_wall = wall + 1;
        assert!(sample_is_current(wake_wall, old.utc_minute, old.window));
        assert_eq!(age_remaining(now, obsolete_at, MAX_AGE), None);
        assert!(should_read(wake_wall, key(&old), Some(obsolete_at), now));

        let read = Reading::from_offset(wake_wall, 30).unwrap();
        assert_eq!(read.utc_minute, old.utc_minute);
        assert_eq!(read.label, "23:59");
        assert_eq!(read.window.1 - wake_wall, 1);
        assert!(!should_read(wake_wall, key(&read), Some(now), now));

        let next_wall = wake_wall + 1;
        let next = now + Duration::from_secs(1);
        assert!(!sample_is_current(next_wall, read.utc_minute, read.window));
        assert!(should_read(next_wall, key(&read), Some(now), next));
        let midnight = Reading::from_offset(next_wall, 30).unwrap();
        assert_eq!(midnight.utc_minute, read.utc_minute);
        assert_eq!(midnight.label, "00:00");
        assert!(!should_read(next_wall, key(&midnight), Some(next), next));
        assert_eq!(age_remaining(next, next, RECHECK), Some(RECHECK));
        assert!(should_read(
            next_wall + RECHECK.as_secs(),
            key(&midnight),
            Some(next),
            next + RECHECK,
        ));
    }
}
