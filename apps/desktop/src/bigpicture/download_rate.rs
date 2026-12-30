//! Pure download-rate projection shared by the native queue and settings readout.
//! No dependency on platform-specific screens or Settings UI state.

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use client::download::{TransferActivity, TransferReadback};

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

// Native queue/readout use decimal units, with a smaller bit prefix for
// positive values that would round to 0 Mbps.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn observed_rate_label(bytes_per_sec: u64, show_bits: bool) -> String {
    observed_wire_rate(bytes_per_sec, show_bits, |bytes| {
        if show_bits {
            format!("{:.1} Mbps", bytes as f64 * 8.0 / 1_000_000.0)
        } else {
            for (scale, unit) in [(1_000_000_000_000_u128, "TB/s"), (1_000_000_000, "GB/s"),
                                  (1_000_000, "MB/s"), (1_000, "KB/s")] {
                if u128::from(bytes) >= scale {
                    let tenths = (u128::from(bytes) * 10 + scale / 2) / scale;
                    return format!("{}.{:01} {unit}", tenths / 10, tenths % 10);
                }
            }
            format!("{bytes} B/s")
        }
    })
}

/// A positive measured rate or published cap must not round to zero Mbps.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn observed_wire_rate(
    bytes_per_sec: u64,
    show_bits: bool,
    regular: impl FnOnce(u64) -> String,
) -> String {
    if show_bits && (1..=6_250).contains(&bytes_per_sec) {
        let bits = bytes_per_sec * 8;
        if bits >= 1000 {
            format!("{:.1} Kbps", bits as f64 / 1000.0)
        } else {
            format!("{bits} bps")
        }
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
