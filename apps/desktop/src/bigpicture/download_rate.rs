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

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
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

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn slow_wire_rate(bytes_per_sec: u64, show_bits: bool, lang: i18n::Lang) -> Option<String> {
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
    slow_wire_rate(bytes_per_sec, show_bits, i18n::language()).unwrap_or_else(|| regular(bytes_per_sec))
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
