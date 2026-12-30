//! Pure continuity checks for the QAM per-app route publication.
//! A logical focus may return after a hotplug, but a gesture may not.

use super::AppAudioStream;

/// Was any previously proved track lost/replaced in this publication?
/// Changes of volume, mute, order, or new unrelated tracks are not cutovers.
/// Keep the newly read inventory; this only retires old gesture authority.
pub(in crate::bigpicture) fn lost_proven_track(prior: &[AppAudioStream], current: &[AppAudioStream]) -> bool {
    prior.iter().any(|old| {
        let Some(receipt) = old.pulse_receipt.filter(|r| r.focus_identity().is_some()) else {
            return false;
        };
        let mut rows = current.iter().filter(|row| row.stream_id == old.stream_id);
        let Some(row) = rows.next() else { return true; };
        rows.next().is_some()
            || current.iter().filter(|s| s.pulse_receipt.is_some_and(|r| r.serial == receipt.serial)).count() != 1
            || row.app_identity != old.app_identity
            || row.app_id != old.app_id || row.app_name != old.app_name || row.binary_name != old.binary_name
            || !row.pulse_receipt.is_some_and(|now| {
                // Loss of a previously readable control is a gap, even if
                // the same track recovers before the next paint. Mere value
                // changes or the arrival of new observations are not gaps.
                receipt.same_track(now)
                    && (!receipt.observed_gain || now.observed_gain)
                    && (receipt.observed_mute.is_none() || now.observed_mute.is_some())
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{PulseStreamReceipt, PulseTrackOwner};

    fn track(id: &str, serial: u64, sink: u32, sink_serial: u64) -> AppAudioStream {
        AppAudioStream {
            app_identity: Default::default(),
            stream_id: id.into(), app_name: "Fixture".into(), binary_name: "fixture".into(),
            app_id: Some(42), secure_pid: Some(19), volume_pct: 38, muted: false,
            pulse_receipt: Some(PulseStreamReceipt {
                sink, serial, game: Some(42), process_pid: Some(19), secure_pid: Some(19),
                observed_gain: true, observed_mute: Some(false),
                track_owner: Some(PulseTrackOwner { daemon_cookie: 7, process_start: 99, sink_serial }),
            }),
        }
    }

    #[test]
    fn m24p_route_continuity_changes_only_on_observed_bound_track_loss() {
        let a = track("41", 73, 9, 501);
        let b = track("42", 74, 11, 502);
        let old = [a.clone(), b.clone()];
        let mut gain = a.clone();
        gain.volume_pct = 60;
        gain.muted = true;
        gain.pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
        assert!(!lost_proven_track(&old, &[b.clone(), gain, track("43", 75, 9, 501)]));
        for replacement in [
            track("41", 73, 11, 502), // same logical track on Bluetooth
            track("41", 73, 9, 601), // reused sink index
            track("41", 81, 9, 501), // rebuilt PipeWire node
        ] {
            assert!(lost_proven_track(&old, &[replacement, b.clone()]));
        }
        let mut no_proof = a.clone();
        no_proof.pulse_receipt.as_mut().unwrap().track_owner = None;
        assert!(lost_proven_track(&old, &[no_proof, b.clone()]));
        assert!(lost_proven_track(&old, &[b.clone()]));
        assert!(lost_proven_track(&old, &[a.clone(), a.clone(), b.clone()]));
        assert!(!lost_proven_track(&old, &[a,b]));
    }
}
