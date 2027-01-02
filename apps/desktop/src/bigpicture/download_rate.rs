//! Pure download-rate projection shared by the native queue and settings readout.
//! No dependency on platform-specific screens or Settings UI state.

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use client::download::{TransferActivity, TransferReadback};

/// Report only measured progress on one axis. Floor the integer percentage
/// before converting to float and never paint an incomplete axis as full.
pub(crate) fn measured_transfer_progress(done: u64, total: u64) -> Option<(f32, u8)> {
    if total == 0 || done > total {
        return None;
    }
    let percent = (u128::from(done) * 100 / u128::from(total)) as u8;
    let fraction = if done == total {
        1.0
    } else {
        ((done as f64 / total as f64) as f32).min(1.0_f32.next_down())
    };
    Some((fraction, percent))
}

#[test]
fn measured_transfer_axis_never_rounds_incomplete_counts_up_to_full() {
    for (done, total) in [(999, 1000), (u64::MAX - 1, u64::MAX)] {
        let (fraction, percent) = measured_transfer_progress(done, total).unwrap();
        assert!(fraction < 1.0);
        assert_eq!(percent, 99);
    }
    assert_eq!(measured_transfer_progress(0, 100), Some((0.0, 0)));
    assert_eq!(measured_transfer_progress(13, 100), Some((0.13, 13)));
    assert_eq!(measured_transfer_progress(100, 100), Some((1.0, 100)));
    assert_eq!(measured_transfer_progress(100, 0), None);
    assert_eq!(measured_transfer_progress(101, 100), None);
}

pub(crate) const MIN_CAP_KIB: u32 = 256;
pub(crate) const MAX_CAP_KIB: u32 = 100_000;
pub(crate) const CAP_INPUT_MAX_BYTES: usize = 32;

// Whole KiB/s is the worker's unit; decimal kilo input preserves raw B/s or
// bit/s as an integer number of thousandths. Widen before the bit projection.
pub(crate) const fn cap_milli_per_kib(show_bits: bool) -> u64 {
    let bytes = client::download::BYTES_PER_KIB;
    if show_bits { bytes * 8 } else { bytes }
}

pub(crate) fn cap_input_is_bounded(text: &str) -> bool {
    text.len() <= CAP_INPUT_MAX_BYTES && !text.chars().any(char::is_control)
}

// The numeric cap and live labels agree on the locale's decimal separator.
pub(crate) fn rate_decimal_separator(lang: i18n::Lang) -> char {
    match lang {
        i18n::Lang::French | i18n::Lang::Spanish | i18n::Lang::Russian => ',',
        _ => '.',
    }
}

fn rate_one_decimal(value: u128, scale: u128, unit: &str, lang: i18n::Lang) -> String {
    let tenths = (value * 10 + scale / 2) / scale;
    let radix = rate_decimal_separator(lang);
    format!("{}{radix}{} {unit}", tenths / 10, tenths % 10)
}

// Native queue/readout use decimal units, with a smaller bit prefix for
// positive values that would round to 0 Mbps.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn observed_rate_label(bytes_per_sec: u64, show_bits: bool) -> String {
    observed_rate_label_in(bytes_per_sec, show_bits, i18n::language())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn observed_rate_label_in(bytes_per_sec: u64, show_bits: bool, lang: i18n::Lang) -> String {
    if let Some(label) = slow_wire_rate(bytes_per_sec, show_bits, lang) {
        return label;
    }
    let bytes = u128::from(bytes_per_sec);
    if show_bits {
        return rate_one_decimal(bytes * 8, 1_000_000, "Mbps", lang);
    }
    for (scale, unit) in [(1_000_000_000_000, "TB/s"), (1_000_000_000, "GB/s"),
                          (1_000_000, "MB/s"), (1_000, "KB/s")] {
        if bytes >= scale {
            return rate_one_decimal(bytes, scale, unit, lang);
        }
    }
    format!("{bytes} B/s")
}

pub(crate) fn slow_wire_rate(bytes_per_sec: u64, show_bits: bool, lang: i18n::Lang) -> Option<String> {
    if !show_bits || !(1..=6_250).contains(&bytes_per_sec) {
        return None;
    }
    let bits = u128::from(bytes_per_sec) * 8;
    Some(if bits >= 1_000 {
        rate_one_decimal(bits, 1_000, "Kbps", lang)
    } else {
        format!("{bits} bps")
    })
}

/// A positive measured rate or published cap must not round to zero Mbps.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn observed_wire_rate(
    bytes_per_sec: u64,
    show_bits: bool,
    regular: impl FnOnce(u64) -> String,
) -> String {
    observed_wire_rate_in(bytes_per_sec, show_bits, i18n::language(), regular)
}


/// The bit path owns both the scale and the decimal separator. The caller
/// only formats byte units (e.g. a throttle cap in whole KiB/s).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn observed_wire_rate_in(
    bytes_per_sec: u64,
    show_bits: bool,
    lang: i18n::Lang,
    regular: impl FnOnce(u64) -> String,
) -> String {
    if show_bits {
        observed_rate_label_in(bytes_per_sec, true, lang)
    } else {
        regular(bytes_per_sec)
    }
}

/// Retain admitted counters and the worker phase independently of the live
/// rate window. The provider qualified owner, login, app and job before
/// returning rates; a cached raw status cannot prove instantaneous I/O.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn qualify_transfer_rates(
    mut sample: TransferReadback, fresh_rates: Option<(u64, u64)>,
) -> TransferReadback {
    if matches!(sample.phase, TransferActivity::Paused(_))
        || fresh_rates != Some((sample.network_bps, sample.disk_bps))
    {
        sample.network_bps = 0;
        sample.disk_bps = 0;
        sample.eta_seconds = None;
        return sample;
    }
    // A matching rate tuple is not authority to revive a wire window in
    // Paused/Offline or any local-only phase. Keep the worker's actual
    // activity and independent counters; qualify instantaneous rates only.
    use TransferActivity::*;
    if sample.phase != Downloading || sample.network.remaining() == Some(0) {
        sample.network_bps = 0;
    }
    if !matches!(sample.phase, Checking | Downloading | DiskWrite | DiskReuse | Offline | Finishing | LocalVerify)
        || sample.disk.remaining() == Some(0)
    {
        sample.disk_bps = 0;
    }
    // Use only the provider's own consistent ETA. A missing ETA stays
    // missing; neither a completed wire nor a resumed cached rate creates one.
    let consistent_eta = if sample.network_bps > 0 {
        sample.network.remaining().filter(|&n| n > 0)
            .map(|n| n.div_ceil(sample.network_bps))
    } else { None };
    sample.eta_seconds = sample.eta_seconds.filter(|eta| Some(*eta) == consistent_eta);
    sample
}

#[cfg(test)]
mod rate_boundary_tests {
    use super::*;
    use client::download::{TransferPause, transfer_readback};
    use model::{DownloadPhase, DownloadStatus};

    fn rates(sample: TransferReadback) -> (u64, u64, Option<u64>) {
        (sample.network_bps, sample.disk_bps, sample.eta_seconds)
    }

    fn qualify(
        sample: TransferReadback,
        fresh: Option<(u64, u64)>,
        expected: (u64, u64, Option<u64>),
    ) -> TransferReadback {
        let qualified = qualify_transfer_rates(sample, fresh);
        assert_eq!(rates(qualified), expected);
        assert_eq!(
            (qualified.phase, qualified.network, qualified.disk, qualified.reused_bytes),
            (sample.phase, sample.network, sample.disk, sample.reused_bytes),
        );
        qualified
    }

    #[test]
    fn w53_rate_window_cannot_reappear_across_pause_resume_without_freshness() {
        let mut worker = DownloadStatus {
            phase: DownloadPhase::Downloading,
            downloaded: 99,
            download_total: 200,
            disk_done: 17,
            disk_total: 314,
            reused: 5,
            speed: 10,
            disk_speed: 3,
            ..Default::default()
        };
        let same_window = Some((10, 3));

        let active = transfer_readback(&worker, true, None);
        assert_eq!(active.phase, TransferActivity::Downloading);
        qualify(active, same_window, (10, 3, Some(11)));

        let paused = transfer_readback(&worker, true, Some(TransferPause::Storage));
        assert_eq!(paused.phase, TransferActivity::Paused(TransferPause::Storage));
        qualify(paused, same_window, (0, 0, None));

        // The worker still shows the exact old tuple after resuming. Numeric
        // equality on its own is not a newly admitted provider window.
        let resumed = transfer_readback(&worker, true, None);
        assert_eq!(resumed, active);
        let retired = qualify(resumed, None, (0, 0, None));
        qualify(retired, same_window, (0, 0, None));

        // A truly admitted, identical-valued window can resume showing rates,
        // but an unknown wire denominator must not resurrect the old ETA.
        worker.download_total = 0;
        let unknown = transfer_readback(&worker, true, None);
        assert_eq!((unknown.network.done, unknown.network.total), (99, None));
        assert_eq!((unknown.disk.done, unknown.disk.total), (17, Some(314)));
        let mut inconsistent = unknown;
        inconsistent.eta_seconds = active.eta_seconds;
        qualify(inconsistent, same_window, (10, 3, None));
        qualify(unknown, Some((10, 2)), (0, 0, None));
    }

    #[test]
    fn w53_wire_completion_then_offline_verify_keeps_independent_disk_window() {
        let mut worker = DownloadStatus {
            phase: DownloadPhase::Downloading,
            downloaded: u64::MAX - 1,
            download_total: u64::MAX,
            disk_done: 0,
            disk_total: u64::MAX,
            speed: u64::MAX,
            disk_speed: 7,
            ..Default::default()
        };
        let downloading = transfer_readback(&worker, true, None);
        let live = qualify(downloading, Some((u64::MAX, 7)), (u64::MAX, 7, Some(1)));
        assert_eq!(measured_transfer_progress(live.network.done, u64::MAX).unwrap().1, 99);
        assert_eq!(measured_transfer_progress(live.disk.done, u64::MAX), Some((0.0, 0)));

        worker.downloaded = u64::MAX;
        let writing = transfer_readback(&worker, true, None);
        assert_eq!(writing.phase, TransferActivity::DiskWrite);
        assert_eq!(writing.network.remaining(), Some(0));
        assert_eq!(writing.disk.remaining(), Some(u64::MAX));
        let mut old_write = writing;
        old_write.network_bps = u64::MAX;
        old_write.eta_seconds = Some(1);
        qualify(old_write, Some((0, 7)), (0, 0, None));
        qualify(old_write, Some((u64::MAX, 7)), (0, 7, None));
        qualify(writing, Some((0, 7)), (0, 7, None));

        worker.phase = DownloadPhase::Verifying;
        worker.paused = true;
        worker.disk_done = 1;
        let verifying = transfer_readback(&worker, false, Some(TransferPause::Storage));
        assert_eq!(verifying.phase, TransferActivity::LocalVerify);
        assert_eq!((verifying.network.done, verifying.network.total), (0, None));
        assert_eq!((verifying.disk.done, verifying.disk.total), (1, Some(u64::MAX)));
        qualify(verifying, None, (0, 0, None));
        qualify(verifying, Some((0, 7)), (0, 7, None));

        worker.disk_done = u64::MAX;
        let mut settled = transfer_readback(&worker, false, None);
        settled.disk_bps = 7;
        qualify(settled, Some((0, 7)), (0, 0, None));
    }

    #[test]
    fn w53_rate_qualifier_preserves_only_confirmed_wire_eta() {
        let worker = DownloadStatus {
            phase: DownloadPhase::Downloading,
            download_total: u64::MAX,
            speed: 1,
            ..Default::default()
        };
        let mut sample = transfer_readback(&worker, true, None);
        assert_eq!(rates(sample), (1, 0, Some(u64::MAX)));
        qualify(sample, Some((1, 0)), (1, 0, Some(u64::MAX)));
        for replaced_eta in [None, Some(0), Some(u64::MAX - 1)] {
            sample.eta_seconds = replaced_eta;
            qualify(sample, Some((1, 0)), (1, 0, None));
        }

        let zero = transfer_readback(&DownloadStatus { speed: 0, download_total: 0, ..worker }, true, None);
        assert_eq!(zero.phase, TransferActivity::Waiting);
        assert_eq!((zero.network.done, zero.network.total), (0, None));
        qualify(zero, Some((0, 0)), (0, 0, None));
    }

    #[test]
    fn w53_network_stall_drops_eta_and_reopens_with_current_total() {
        let mut worker = DownloadStatus {
            phase: DownloadPhase::Downloading,
            downloaded: 120,
            download_total: 180,
            disk_done: 88,
            disk_total: 512,
            speed: 30,
            disk_speed: 7,
            ..Default::default()
        };
        let live = qualify(transfer_readback(&worker, true, None), Some((30, 7)), (30, 7, Some(2)));

        // No new producer sample: the same admitted amounts stay visible,
        // but the expired wire window no longer owns the countdown.
        qualify(live, None, (0, 0, None));

        // A wire stall can coexist with measured writes on the disk axis.
        // New disk evidence can't certify the previous wire throughput.
        worker.speed = 0;
        worker.disk_done += 7;
        worker.download_total = 420;
        let stalled = transfer_readback(&worker, true, None);
        assert_eq!(stalled.phase, TransferActivity::DiskWrite);
        assert_eq!(stalled.network.remaining(), Some(300));
        assert_eq!(stalled.disk.remaining(), Some(417));
        qualify(stalled, Some((0, 7)), (0, 7, None));

        // After fresh traffic returns, the current wire denominator and
        // rate must agree with the ETA; a late countdown can't replace it.
        worker.speed = 30;
        worker.downloaded += 30;
        let resumed = transfer_readback(&worker, true, None);
        qualify(resumed, Some((30, 7)), (30, 7, Some(9)));
        let late_eta = TransferReadback { eta_seconds: live.eta_seconds, ..resumed };
        qualify(late_eta, Some((30, 7)), (30, 7, None));
    }

    #[test]
    fn w53_observed_byte_rates_keep_decimal_units_and_locale_at_u64_bounds() {
        use i18n::Lang::*;
        let cases = [
            (0, "0 B/s", "0 B/s"),
            (999, "999 B/s", "999 B/s"),
            (1250, "1.3 KB/s", "1,3 KB/s"),
            (1_250_000, "1.3 MB/s", "1,3 MB/s"),
            (1_250_000_000, "1.3 GB/s", "1,3 GB/s"),
            (u64::MAX, "18446744.1 TB/s", "18446744,1 TB/s"),
        ];
        for (bytes, dot, comma) in cases {
            for lang in [English, SimplifiedChinese, French, Spanish, Russian] {
                let expected = if matches!(lang, French | Spanish | Russian) { comma } else { dot };
                assert_eq!(observed_rate_label_in(bytes, false, lang), expected, "{lang:?}: {bytes}");
            }
        }
    }

    #[test]
    fn w53_wire_and_throttle_share_bit_units_and_radix_without_changing_byte_units() {
        use i18n::Lang::*;
        let cases = [
            (0, "0.0 Mbps"),
            (1, "8 bps"),
            (124, "992 bps"),
            (125, "1.0 Kbps"),
            (6_250, "50.0 Kbps"),
            (6_251, "0.1 Mbps"),
            (31_250, "0.3 Mbps"),
            (125_000, "1.0 Mbps"),
            (u64::MAX, "147573952589676.4 Mbps"),
        ];
        for lang in [English, SimplifiedChinese, French, Spanish, Russian] {
            for (bytes, english) in cases {
                let expected = if matches!(lang, French | Spanish | Russian) {
                    english.replace('.', ",")
                } else {
                    english.to_owned()
                };
                let shown = observed_wire_rate_in(bytes, true, lang, |_| {
                    panic!("bit units must not delegate their formatting to the byte caller")
                });
                assert_eq!(shown, expected, "{lang:?}: {bytes}");
                assert_eq!(shown, observed_rate_label_in(bytes, true, lang));
            }
            assert_eq!(
                observed_wire_rate_in(1024, false, lang, |bytes| format!("{} KiB/s", bytes / 1024)),
                "1 KiB/s",
            );
        }
    }
}

#[cfg(test)]
mod m56d_combined_rate_tests {
    use super::*;
    use client::download::{TransferPause, transfer_readback};
    use model::{DownloadPhase, DownloadStatus};

    #[test]
    fn pause_counter_reset_and_target_switch_never_reuse_old_window_or_eta() {
        use i18n::Lang::{English, French};
        let mut worker = DownloadStatus {
            app_id: 41, phase: DownloadPhase::Downloading,
            downloaded: 50, download_total: 100, disk_done: 25, disk_total: u64::MAX,
            speed: 10, disk_speed: u64::MAX, ..Default::default()
        };
        let before = transfer_readback(&worker, true, None);
        let live = qualify_transfer_rates(before, Some((10, u64::MAX)));
        assert_eq!(live.eta_seconds, Some(5));
        assert_eq!(observed_rate_label_in(live.network_bps, true, English), "80 bps");
        assert_eq!(observed_rate_label_in(live.disk_bps, false, English), "18446744.1 TB/s");
        assert_eq!(observed_rate_label_in(live.disk_bps, true, French), "147573952589676,4 Mbps");

        let paused = transfer_readback(&worker, true, Some(TransferPause::Gameplay));
        let q = qualify_transfer_rates(paused, Some((10, u64::MAX)));
        assert_eq!((q.network_bps, q.disk_bps, q.eta_seconds), (0, 0, None));
        // Counter reset/replan of this job; only the provider owns the new
        // admission. The old exact numeric rates are not a fresh window.
        worker.downloaded = 0;
        worker.disk_done = 0;
        worker.download_total = 70;
        let reset = transfer_readback(&worker, true, None);
        let unavailable = qualify_transfer_rates(reset, None);
        assert_eq!((unavailable.network.done, unavailable.network.total), (0, Some(70)));
        assert_eq!((unavailable.disk.done, unavailable.disk.total), (0, Some(u64::MAX)));
        assert_eq!((unavailable.network_bps, unavailable.disk_bps, unavailable.eta_seconds), (0, 0, None));
        let confirmed = qualify_transfer_rates(reset, Some((10, u64::MAX)));
        assert_eq!(confirmed.eta_seconds, Some(7));
        assert_eq!(observed_rate_label_in(confirmed.network_bps, false, English), "10 B/s");
        assert_eq!(observed_rate_label_in(confirmed.network_bps, true, English), "80 bps");
        assert_eq!(confirmed.network, reset.network);

        // A new game/aggregate view cannot hand this leaf an old provider
        // admission: test the documented unavailable input, not guessed IDs.
        let next = DownloadStatus { app_id: 42, downloaded: 0, download_total: 1_000,
            disk_done: 0, disk_total: 100, speed: 1, disk_speed: 5, ..worker };
        let raw = transfer_readback(&next, true, None);
        let absent = qualify_transfer_rates(raw, None);
        assert_eq!((absent.network_bps, absent.disk_bps, absent.eta_seconds), (0, 0, None));
        assert_eq!((absent.network, absent.disk), (raw.network,raw.disk));
        let mismatch = qualify_transfer_rates(raw, Some((10, u64::MAX)));
        assert_eq!(mismatch, absent);
        let admitted = qualify_transfer_rates(raw, Some((1,5)));
        assert_eq!(admitted.eta_seconds, Some(1_000));
        assert_eq!(observed_rate_label_in(admitted.network_bps, true, English), "8 bps");
        assert_eq!(observed_rate_label_in(admitted.disk_bps, false, English), "5 B/s");
        let idle = transfer_readback(&DownloadStatus { phase: DownloadPhase::Queued, ..next }, true, None);
        let idle = qualify_transfer_rates(idle, None);
        assert_eq!((idle.network_bps,idle.disk_bps,idle.eta_seconds), (0,0,None));
        assert_eq!(idle.phase, TransferActivity::Queued);
    }
}
