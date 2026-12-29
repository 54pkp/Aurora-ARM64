//! Pure download-rate projection shared by the native queue and settings readout.
//! No dependency on platform-specific screens or Settings UI state.

use client::download::{TransferActivity, TransferReadback};

/// A positive measured rate or published cap must not round to zero Mbps.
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
