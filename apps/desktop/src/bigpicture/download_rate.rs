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
    }
    sample
}
