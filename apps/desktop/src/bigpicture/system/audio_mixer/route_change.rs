//! Pure continuity checks for audio output and QAM per-app publications.
//! A logical focus may return after a hotplug, but a gesture may not.

use std::collections::BTreeSet;
use std::time::Instant;

use super::AppAudioStream;

/// A report finishing later is not necessarily a later observation. Failed
/// reads also establish a floor once accepted: an older success may not
/// revive a route that a more recent attempt withdrew.
pub(in crate::bigpicture) fn superseded_output_observation(
    published: Option<Instant>,
    incoming: Option<Instant>,
) -> bool {
    published.is_some_and(|seen| incoming.is_none_or(|at| at < seen))
}

/// Per-track continuity loss report for a Pulse publication transition.
/// `lost_ids` records each previously proved numeric sink-input ID that
/// disappeared, was replaced, duplicated, changed sink/identity, or lost
/// an observed gain/mute control. `unparseable` forces a fail-closed
/// global cutover if any lost proven row lacked a valid numeric ID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::bigpicture) struct LostProvenTracks {
    pub(in crate::bigpicture) lost_ids: BTreeSet<u32>,
    pub(in crate::bigpicture) unparseable: bool,
}

impl LostProvenTracks {
    pub(in crate::bigpicture) fn any(&self) -> bool {
        self.unparseable || !self.lost_ids.is_empty()
    }
}

fn proven_track_lost(old: &AppAudioStream, current: &[AppAudioStream]) -> bool {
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
}

/// Which previously proved tracks were lost/replaced in this publication?
/// Changes of volume, mute, order, or new unrelated tracks are not cutovers,
/// and the loss of an unrelated track does not mark untouched peers as lost.
pub(in crate::bigpicture) fn lost_proven_tracks(
    prior: &[AppAudioStream],
    current: &[AppAudioStream],
) -> LostProvenTracks {
    let mut report = LostProvenTracks::default();
    for old in prior {
        if proven_track_lost(old, current) {
            let numeric = (!old.stream_id.is_empty()
                && old.stream_id.bytes().all(|b| b.is_ascii_digit()))
                .then(|| old.stream_id.parse::<u32>().ok())
                .flatten();
            if let Some(id) = numeric {
                report.lost_ids.insert(id);
            } else {
                report.unparseable = true;
            }
        }
    }
    report
}

/// Was any previously proved track lost/replaced in this publication?
/// Changes of volume, mute, order, or new unrelated tracks are not cutovers.
/// Keep the newly read inventory; this only retires old gesture authority.
#[cfg(test)]
pub(in crate::bigpicture) fn lost_proven_track(prior: &[AppAudioStream], current: &[AppAudioStream]) -> bool {
    lost_proven_tracks(prior, current).any()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{PulseStreamReceipt, PulseTrackOwner};

    #[test]
    fn w53_m43h_output_observation_order_uses_capture_not_delivery() {
        use std::time::Duration;

        let first = Instant::now();
        let restored = first + Duration::from_millis(1);
        assert!(!superseded_output_observation(None, Some(first)));
        assert!(!superseded_output_observation(None, None));
        assert!(superseded_output_observation(Some(restored), Some(first)));
        assert!(superseded_output_observation(Some(restored), None));
        assert!(!superseded_output_observation(Some(restored), Some(restored)));
        assert!(!superseded_output_observation(Some(first), Some(restored)));
    }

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

    #[test]
    fn w53_m29f_route_change_retires_container_identity_and_multidevice_loss() {
        let tagged = |id: &str, app: &str| {
            let raw = format!(
                "Sink Input #{id}\nSink: 9\nProperties:\n\t\tapplication.id = \"{app}\"\n"
            );
            super::super::parse_pactl_list_sink_inputs(&raw)[0].app_identity.clone()
        };
        let mut a = track("41", 73, 9, 501);
        a.app_identity = tagged("41", "org.fixture.A");
        let b = track("42", 74, 11, 502);
        let old = [a.clone(), b.clone()];

        let mut handoff = a.clone();
        handoff.app_identity = tagged("41", "org.fixture.B");
        assert!(lost_proven_track(&old, &[handoff, b.clone()]));

        let mut cleared_identity = a.clone();
        cleared_identity.app_identity = Default::default();
        assert!(lost_proven_track(&old, &[cleared_identity, b.clone()]));

        let mut lost_gain = a.clone();
        lost_gain.pulse_receipt.as_mut().unwrap().observed_gain = false;
        assert!(lost_proven_track(&old, &[lost_gain, b.clone()]));

        let mut lost_mute = a.clone();
        lost_mute.pulse_receipt.as_mut().unwrap().observed_mute = None;
        assert!(lost_proven_track(&old, &[lost_mute, b.clone()]));

        // Second device track replaced on its sink while first track is untouched.
        let replaced_peer = track("42", 74, 11, 602);
        assert!(lost_proven_track(&old, &[a.clone(), replaced_peer.clone()]));
        let scoped_peer = lost_proven_tracks(&old, &[a.clone(), replaced_peer]);
        assert_eq!(scoped_peer.lost_ids, BTreeSet::from([42]));
        assert!(!scoped_peer.unparseable);

        // Unrelated tail track exiting reports only the missing track, never untouched A.
        let tail_exit = lost_proven_tracks(&old, &[a.clone()]);
        assert_eq!(tail_exit.lost_ids, BTreeSet::from([42]));
        assert!(!tail_exit.unparseable);
        assert!(lost_proven_track(&old, &[a.clone()]));

        assert!(!lost_proven_track(&old, &[b, a]));
    }
}
