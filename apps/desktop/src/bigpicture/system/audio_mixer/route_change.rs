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
/// disappeared, was replaced, duplicated, changed sink/identity/channel layout, or lost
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
        || old.app_identity.lost_channel_layout(&row.app_identity)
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
/// Changes of volume values, mute values, row order, or new unrelated tracks are not cutovers,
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
/// Changes of volume values, mute values, row order, or new unrelated tracks are not cutovers.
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

    #[test]
    fn m45x_hot_switch_and_rebuild_only_retire_the_exact_game_track() {
        use super::super::{parse_pulse_stream_sample, set_sink_mute, set_stream_mute};

        // Actual native Pulse parser, synthetic independently proved births and sinks.
        fn pulse_row(id: u32, pid: u32, serial: u64, sink: u32, pct: u32, muted: bool) -> String {
            let native = (pct * 65_536 + 50) / 100;
            let mute = if muted { "yes" } else { "no" };
            format!(
                "Sink Input #{id}\nSink: {sink}\nMute: {mute}\nChannel Map: mono\n\
                 Volume: mono: {native} / {pct}% / 0.0 dB\nProperties:\n\
                 \t\tapplication.name = \"Same title\"\n\
                 \t\tapplication.process.binary = \"player\"\n\
                 \t\tsteam.app_id = \"42\"\n\
                 \t\tpipewire.sec.pid = \"{pid}\"\n\
                 \t\tobject.serial = \"{serial}\"\n"
            )
        }
        let unrelated_pid = pulse_row(40, 20, 72, 9, 25, true);
        let sibling = pulse_row(42, 19, 74, 9, 35, false);
        let target = pulse_row(41, 19, 73, 9, 40, false);
        let inventory = |target: &str| {
            let mut sample = parse_pulse_stream_sample(&format!("{unrelated_pid}{target}{sibling}"));
            for row in &mut sample.streams {
                let receipt = row.pulse_receipt.as_mut().expect("synthetic route proof");
                receipt.track_owner = Some(PulseTrackOwner {
                    daemon_cookie: 7,
                    process_start: if receipt.process_pid == Some(19) { 99 } else { 101 },
                    sink_serial: if receipt.sink == 9 { 501 } else { 502 },
                });
            }
            sample
        };
        let before = inventory(&target);
        let settled = inventory(&pulse_row(41, 19, 73, 9, 60, true));
        let moved = inventory(&pulse_row(41, 19, 73, 11, 60, true));
        let rebuilt = inventory(&pulse_row(41, 19, 95, 11, 60, true));
        let reused_by_other_process = inventory(&pulse_row(41, 29, 96, 11, 25, true));
        let displayed_level = |row: &AppAudioStream| {
            (row.observed_pulse_volume(), row.observed_pulse_mute())
        };

        assert!(before.streams.iter().all(|row| row.app_name == "Same title" && row.app_id == Some(42)));
        assert_eq!(before.streams[1].pulse_receipt.unwrap().secure_process(),
                   before.streams[2].pulse_receipt.unwrap().secure_process());
        assert_ne!(before.streams[0].pulse_receipt.unwrap().secure_process(),
                   before.streams[1].pulse_receipt.unwrap().secure_process());
        assert!(!lost_proven_tracks(&before.streams, &settled.streams).any());
        assert_eq!(displayed_level(&settled.streams[1]), (Some(60), Some(true)));

        for pair in [(&settled, &moved), (&moved, &rebuilt), (&rebuilt, &reused_by_other_process)] {
            let lost = lost_proven_tracks(&pair.0.streams, &pair.1.streams);
            assert_eq!(lost.lost_ids, BTreeSet::from([41]));
            assert!(!lost.unparseable);
            assert_eq!(displayed_level(&pair.1.streams[0]), (Some(25), Some(true)));
            assert_eq!(displayed_level(&pair.1.streams[2]), (Some(35), Some(false)));
        }
        let old = before.streams[1].pulse_receipt.unwrap();
        let moved_receipt = moved.streams[1].pulse_receipt.unwrap();
        let rebuilt_receipt = rebuilt.streams[1].pulse_receipt.unwrap();
        assert_eq!(old.focus_identity(), moved_receipt.focus_identity());
        assert!(!old.same_track(moved_receipt), "same focus never carries write authority");
        assert_ne!(moved_receipt.focus_identity(), rebuilt_receipt.focus_identity());

        // A same-route fresh gesture addresses the exact input and only its own levels.
        // The system sink mute retains a separate native verb and unchanged target.
        let (argv, _) = rebuilt.gains["41"].command("41", 60, 100).unwrap();
        assert_eq!(argv.args, ["set-sink-input-volume", "41", "39322"]);
        assert_eq!(set_stream_mute("41", false).unwrap().args, ["set-sink-input-mute", "41", "0"]);
        assert_eq!(set_sink_mute("11", false).unwrap().args, ["set-sink-mute", "11", "0"]);
    }

    #[test]
    fn m45x_new_valid_readback_does_not_erase_an_intermediate_level_gap() {
        let current = track("41", 73, 11, 502);
        let same_process = track("42", 74, 11, 502);
        let baseline = [current.clone(), same_process.clone()];
        for (observed_gain, observed_mute) in [(false, Some(false)), (true, None)] {
            let mut torn = current.clone();
            let receipt = torn.pulse_receipt.as_mut().unwrap();
            receipt.observed_gain = observed_gain;
            receipt.observed_mute = observed_mute;
            let gap = [torn, same_process.clone()];
            let loss = lost_proven_tracks(&baseline, &gap);
            assert_eq!(loss.lost_ids, BTreeSet::from([41]));
            assert!(!loss.unparseable);
            assert!(!lost_proven_tracks(&gap, &baseline).any(),
                "renewed levels are a new read, not another loss or a reversal of the recorded cutover");
            assert_eq!(baseline[1].observed_pulse_mute(), Some(false));
            assert_eq!(baseline[1].observed_pulse_volume(), Some(38));
        }
    }

    #[test]
    fn m52f_twin_game_late_gain_route_replacement_and_fresh_mute() {
        // Same visible title/binary but separate native inputs and process
        // births. Re-use one numeric input after a game/default-sink handoff.
        // An old captured success cannot hide the independently observed loss.
        use super::super::{parse_pulse_stream_sample, set_stream_mute};
        use std::time::Duration;
        let raw = |id: u32, pid: u32, serial: u64, sink: u32, game: u32, gain: u8, mute: bool| {
            let native = u32::from(gain) * 65536 / 100;
            let mute = if mute { "yes" } else { "no" };
            format!("Sink Input #{id}\nSink: {sink}\nMute: {mute}\nChannel Map: mono\nVolume: mono: {native} / {gain}% / 0 dB\nProperties:\n\t\tapplication.name = \"Twin\"\n\t\tapplication.process.binary = \"player\"\n\t\tsteam.app_id = \"{game}\"\n\t\tpipewire.sec.pid = \"{pid}\"\n\t\tobject.serial = \"{serial}\"\n")
        };
        let peer = raw(42, 20, 75, 11, 99, 25, true);
        let observe = |own: String, sink_serial: u64| {
            let mut sample = parse_pulse_stream_sample(&format!("{own}{peer}"));
            for row in &mut sample.streams {
                let r = row.pulse_receipt.as_mut().expect("valid synthetic Pulse row");
                r.track_owner = Some(PulseTrackOwner {
                    daemon_cookie: 7,
                    process_start: 100 + u64::from(r.process_pid.unwrap()),
                    sink_serial: if r.sink == 9 { sink_serial } else { 502 },
                });
            }
            sample
        };
        let old = observe(raw(41, 19, 74, 9, 42, 50, false), 501);
        let old_confirm = observe(raw(41, 19, 74, 9, 42, 75, false), 501);
        let fresh = observe(raw(41, 21, 87, 9, 77, 75, false), 900);
        assert_eq!(old.streams[0].app_name, fresh.streams[0].app_name);
        assert_eq!(old.streams[0].binary_name, fresh.streams[0].binary_name);
        assert_eq!(old.streams[0].stream_id, fresh.streams[0].stream_id);
        assert!(!lost_proven_tracks(&old.streams, &old_confirm.streams).any());
        let lost = lost_proven_tracks(&old_confirm.streams, &fresh.streams);
        assert_eq!(lost.lost_ids, BTreeSet::from([41]));
        assert!(!lost.unparseable);
        assert!(!old_confirm.streams[0].pulse_receipt.unwrap().same_track(fresh.streams[0].pulse_receipt.unwrap()));
        assert!(old_confirm.streams[1].pulse_receipt.unwrap().same_track(fresh.streams[1].pulse_receipt.unwrap()));
        let first = Instant::now();
        let later = first + Duration::from_millis(1);
        assert!(superseded_output_observation(Some(later), Some(first)));
        assert!(!superseded_output_observation(Some(first), Some(later)));

        let (cmd, _) = fresh.gains["41"].command("41", 25, 100).unwrap();
        assert_eq!(cmd.args, ["set-sink-input-volume", "41", "16384"]);
        let adjusted = observe(raw(41, 21, 87, 9, 77, 25, false), 900);
        let muted = observe(raw(41, 21, 87, 9, 77, 25, true), 900);
        let restored = observe(raw(41, 21, 87, 9, 77, 25, false), 900);
        assert_eq!(set_stream_mute("41", true).unwrap().args, ["set-sink-input-mute", "41", "1"]);
        assert_eq!(set_stream_mute("41", false).unwrap().args, ["set-sink-input-mute", "41", "0"]);
        for pair in [(&fresh, &adjusted), (&adjusted, &muted), (&muted, &restored)] {
            assert!(!lost_proven_tracks(&pair.0.streams, &pair.1.streams).any());
            assert_eq!(pair.1.streams[1].observed_pulse_volume(), Some(25));
            assert_eq!(pair.1.streams[1].observed_pulse_mute(), Some(true));
        }
        assert_eq!(muted.streams[0].observed_pulse_volume(), Some(25));
        assert_eq!(muted.streams[0].observed_pulse_mute(), Some(true));
        assert_eq!(restored.streams[0].observed_pulse_mute(), Some(false));
    }

    #[test]
    fn m55e_reconnect_with_same_process_sibling_preserves_only_live_levels() {
        use super::super::{parse_pulse_stream_sample, set_stream_mute, PulseStreamSample};

        // Same process and title, separate playback streams. A Bluetooth
        // profile change can replace a sink at the same numeric index.
        let raw = |id, serial, sink, map: &str, volume: &str, mute: &str| {
            format!(
                "Sink Input #{id}\nSink: {sink}\nMute: {mute}\nChannel Map: {map}\n\
                 Volume: {volume}\nProperties:\n\
                 \t\tapplication.name = \"Game\"\n\t\tapplication.process.binary = \"player\"\n\
                 \t\tsteam.app_id = \"42\"\n\t\tpipewire.sec.pid = \"19\"\n\
                 \t\tobject.serial = \"{serial}\"\n"
            )
        };
        let sample = |target: String, peer: String, sink_serial| {
            let mut sample = parse_pulse_stream_sample(&format!("{peer}{target}"));
            for row in &mut sample.streams {
                let receipt = row.pulse_receipt.as_mut().unwrap();
                receipt.track_owner = Some(PulseTrackOwner {
                    daemon_cookie: 7,
                    process_start: 99,
                    sink_serial: if receipt.sink == 9 { sink_serial } else { 502 },
                });
            }
            sample
        };
        fn snapshot(sample: &PulseStreamSample, id: &str) -> (Option<u8>, Option<bool>) {
            let row = sample.streams.iter().find(|row| row.stream_id == id).unwrap();
            (row.observed_pulse_volume(), row.observed_pulse_mute())
        }
        let stereo = "front-left,front-right";
        let skewed = "front-left: 16384 / 25% / 0 dB, front-right: 49152 / 75% / 0 dB";
        let peer = raw(42, 74, 11, stereo, skewed, "yes");
        let before = sample(raw(41, 73, 9, stereo, skewed, "no"), peer.clone(), 501);
        let capture = |serial, volume, mute| {
            sample(raw(41, serial, 9, "mono", volume, mute), peer.clone(), 601)
        };

        let moved = capture(73, "mono: 32768 / 50% / 0 dB", "no");
        let old_proof = before.streams[1].pulse_receipt.unwrap();
        let moved_proof = moved.streams[1].pulse_receipt.unwrap();
        assert_eq!(snapshot(&before, "41"), snapshot(&moved, "41"));
        assert_eq!(old_proof.focus_identity(), moved_proof.focus_identity());
        assert!(!old_proof.same_track(moved_proof));
        let loss = lost_proven_tracks(&before.streams, &moved.streams);
        assert_eq!(loss.lost_ids, BTreeSet::from([41]));
        assert!(!loss.unparseable);

        // A torn first gain sample on the new profile must not replace the
        // mute observation with a fallback, or revoke the intact peer.
        let torn = capture(73, "front-left: 32768 / 50% / 0 dB", "no");
        assert_eq!(snapshot(&torn, "41"), (None, Some(false)));
        assert!(!torn.gains.contains_key("41"));
        assert_eq!(lost_proven_tracks(&moved.streams, &torn.streams).lost_ids, BTreeSet::from([41]));
        let recovered = capture(73, "mono: 32768 / 50% / 0 dB", "no");
        assert!(!lost_proven_tracks(&torn.streams, &recovered.streams).any());

        let reused = capture(91, "mono: 32768 / 50% / 0 dB", "no");
        assert_eq!(snapshot(&recovered, "41"), snapshot(&reused, "41"));
        assert_eq!(lost_proven_tracks(&recovered.streams, &reused.streams).lost_ids, BTreeSet::from([41]));
        assert!(!moved_proof.same_track(reused.streams[1].pulse_receipt.unwrap()));

        // The fresh track takes a mono write, not the retired stereo shape.
        let (argv, expected) = reused.gains["41"].command("41", 25, 100).unwrap();
        assert_eq!(argv.args, ["set-sink-input-volume", "41", "16384"]);
        let softer = capture(91, "mono: 16384 / 25% / 0 dB", "no");
        assert_eq!(softer.gains["41"], expected);
        assert_eq!(set_stream_mute("41", true).unwrap().args, ["set-sink-input-mute", "41", "1"]);
        let muted = capture(91, "mono: 16384 / 25% / 0 dB", "yes");
        assert_eq!(muted.gains["41"], softer.gains["41"]);
        let (argv, expected) = muted.gains["41"].command("41", 75, 100).unwrap();
        assert_eq!(argv.args, ["set-sink-input-volume", "41", "49152"]);
        let louder = capture(91, "mono: 49152 / 75% / 0 dB", "yes");
        assert_eq!(louder.gains["41"], expected);
        assert_eq!(snapshot(&louder, "41"), (Some(75), Some(true)));
        for (prior, current) in [(&reused, &softer), (&softer, &muted), (&muted, &louder)] {
            assert!(!lost_proven_tracks(&prior.streams, &current.streams).any());
            assert_eq!(snapshot(current, "42"), (Some(50), Some(true)));
            assert_eq!(current.gains["42"], before.gains["42"]);
        }
    }

    #[test]
    fn m56t_same_node_profile_reconfig_retires_only_the_changed_channel_route() {
        use super::super::{parse_pulse_stream_sample, set_stream_mute};
        use std::time::Duration;
        let raw = |id, serial, pid, sink, map: &str, volume: &str, mute: &str| format!(
            r#"Sink Input #{id}
Sink: {sink}
Mute: {mute}
Channel Map: {map}
Volume: {volume}
Properties:
		application.name = "Same title"
		application.process.binary = "player"
		application.id = "org.fixture.Game"
		steam.app_id = "42"
		pipewire.sec.pid = "{pid}"
		object.serial = "{serial}"
"#
        );
        let stereo = "front-left,front-right";
        let balance = "front-left: 16384 / 25% / 0 dB, front-right: 49152 / 75% / 0 dB";
        let plain = "mono: 32768 / 50% / 0 dB";
        let partner = raw(42, 74, 19, 11, stereo, balance, "yes");
        let unrelated = raw(43, 75, 29, 12, "mono", plain, "no");
        let capture = |id, serial, pid, map, volume, mute, born, sink_serial| {
            let mut s = parse_pulse_stream_sample(&format!("{}{}{}", raw(id,serial,pid,9,map,volume,mute),partner,unrelated));
            for row in &mut s.streams {
                let receipt=row.pulse_receipt.as_mut().unwrap();
                receipt.track_owner=Some(PulseTrackOwner {
                    daemon_cookie:7,
                    process_start: if row.stream_id=="41" {born} else if row.stream_id=="42"{99}else{201},
                    sink_serial: if receipt.sink==9 {sink_serial}else if receipt.sink==11 {502}else{503},
                });
            }
            s
        };
        let before=capture(41,73,19,stereo,balance,"no",99,501);
        let changed=capture(41,73,19,"mono",plain,"no",99,501);
        let a=&before.streams[0];
        let b=&changed.streams[0];
        assert_eq!(a.pulse_receipt.unwrap().focus_identity(),b.pulse_receipt.unwrap().focus_identity());
        assert!(a.pulse_receipt.unwrap().same_track(b.pulse_receipt.unwrap()));
        assert_eq!(a.app_identity,b.app_identity);
        assert_eq!(format!("{:?}",a.app_identity),format!("{:?}",b.app_identity));
        assert_eq!((a.observed_pulse_volume(),a.observed_pulse_mute()),(b.observed_pulse_volume(),b.observed_pulse_mute()));
        // Hardware can rebuild a channel map on the same playback node and
        // sink incarnation. A same-average level read is not the old route.
        let loss=lost_proven_tracks(&before.streams,&changed.streams);
        assert_eq!(loss.lost_ids,BTreeSet::from([41]));
        assert!(!loss.unparseable);
        assert_eq!(before.gains["42"],changed.gains["42"]);
        assert_eq!(before.gains["43"],changed.gains["43"]);
        assert_eq!(changed.streams[1].observed_pulse_mute(),Some(true));
        assert_eq!(changed.streams[2].observed_pulse_volume(),Some(50));

        let reordered=capture(41,73,19,"front-right,front-left",
            "front-right: 49152 / 75% / 0 dB, front-left: 16384 / 25% / 0 dB","no",99,501);
        assert_eq!(before.streams[0].observed_pulse_volume(),reordered.streams[0].observed_pulse_volume());
        assert_eq!(lost_proven_tracks(&before.streams,&reordered.streams).lost_ids,BTreeSet::from([41]));
        assert_eq!(before.gains["42"],reordered.gains["42"]);
        assert_eq!(before.gains["43"],reordered.gains["43"]);

        // The same layout but changed levels are not a route cutover.
        let lower=capture(41,73,19,"mono","mono: 16384 / 25% / 0 dB","yes",99,501);
        assert!(!lost_proven_tracks(&changed.streams,&lower.streams).any());
        // A newly observed channel layout can reappear, but must not erase
        // the intervening loss of route authority or resurrect old shape.
        let torn=capture(41,73,19,"mono","front-left: 16384 / 25% / 0 dB","yes",99,501);
        assert_eq!(torn.streams[0].observed_pulse_volume(),None);
        assert_eq!(torn.streams[0].observed_pulse_mute(),Some(true));
        assert_eq!(lost_proven_tracks(&lower.streams,&torn.streams).lost_ids,BTreeSet::from([41]));
        assert!(!lost_proven_tracks(&torn.streams,&lower.streams).any());

        let recreated=capture(41,87,31,stereo,balance,"yes",251,901);
        assert_eq!(lost_proven_tracks(&lower.streams,&recreated.streams).lost_ids,BTreeSet::from([41]));
        assert_eq!(recreated.streams[0].observed_pulse_volume(),Some(50));
        assert_eq!(recreated.streams[0].observed_pulse_mute(),Some(true));
        let (argv,_)=recreated.gains["41"].command("41",25,100).unwrap();
        assert_eq!(argv.args,["set-sink-input-volume","41","8192","24576"]);
        assert_eq!(set_stream_mute("41",false).unwrap().args,["set-sink-input-mute","41","0"]);
        let prior=Instant::now();let fresh=prior+Duration::from_millis(1);
        assert!(superseded_output_observation(Some(fresh),Some(prior)));
        assert!(!superseded_output_observation(Some(prior),Some(fresh)));
    }
}
