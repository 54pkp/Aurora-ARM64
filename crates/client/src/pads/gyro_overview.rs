//! Read-only capability projection for the game controller editor.
//! A sensor advertisement or a cached motion report is not edit authority.

use super::{
    unique_native_endpoint, ActionDeviceDuration, ActionDeviceInstant, DetectedController,
    DetectionSnapshot, GyroReportSource, GyroReportStamp, NativeEndpoint, NativeGyroSnapshot,
    NATIVE_GYRO_ENDPOINTS,
};
use std::sync::Mutex;

/// Ready attests only the existing scoped native configuration endpoint.
/// A calibration or live-motion operation must independently revalidate its
/// same-generation fresh report and all existing operation-specific gates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GyroOverview {
    Missing,
    NoSensor,
    SensorOnly,
    SelectDevice,
    Stale,
    Ready(NativeEndpoint),
}

/// Project the provided current UI inventory with one nonblocking read of the
/// existing native gyro roster. Never starts a reader, opens a device, reads
/// storage, claims a companion, or uses the native binding/vpad roster.
pub fn gyro_overview(snapshot: &DetectionSnapshot, selected: Option<&NativeEndpoint>) -> GyroOverview {
    overview_from_lock(snapshot, selected, NATIVE_GYRO_ENDPOINTS.get(), ActionDeviceInstant::now)
}

fn overview_from_lock(
    snapshot: &DetectionSnapshot, selected: Option<&NativeEndpoint>,
    roster: Option<&Mutex<NativeGyroSnapshot>>, now: impl FnOnce() -> ActionDeviceInstant,
) -> GyroOverview {
    let guard = roster.and_then(|roster| roster.try_lock().ok());
    // Read the clock after acquiring the guard, so a just-published receipt
    // doesn't appear to come from the future because of a producer race.
    overview(snapshot, selected, guard.as_deref(), now())
}

#[derive(Clone, Copy)]
enum SourceIdentity {
    Sdl(u64),
    Odin(u64),
}

impl SourceIdentity {
    fn from_endpoint(endpoint: &NativeEndpoint) -> Option<Self> {
        // The existing native producer alone supplies these two source forms.
        // Do not substitute device/slot/name or assume a transport.
        let (kind, generation) = endpoint.gyro_source.as_deref()?.split_once(':')?;
        let generation = generation.parse::<u64>().ok().filter(|g| *g != 0)?;
        match kind {
            "sdl3" => Some(Self::Sdl(generation)),
            "odin" => Some(Self::Odin(generation)),
            _ => None,
        }
    }

    fn matches(self, report: GyroReportStamp) -> bool {
        if report.timestamp_ns == 0 { return false; }
        match self {
            Self::Sdl(g) => report.generation == g
                && matches!(report.source, GyroReportSource::SdlEvent | GyroReportSource::SdlDevice),
            Self::Odin(g) => report.generation == g && report.source == GyroReportSource::OdinEvdev,
        }
    }
}

fn observed_sensor(pad: &DetectedController, now: ActionDeviceInstant) -> bool {
    pad.has_gyro || pad.live.raw_gyro_report.is_some_and(|stamp| stamp.is_fresh_at(now))
}

fn current_source<'a>(
    snapshot: &DetectionSnapshot, roster: &'a NativeGyroSnapshot, pad: &DetectedController,
) -> Option<(&'a NativeEndpoint, SourceIdentity)> {
    if pad.backend != "SDL3" || pad.id.is_empty()
        || snapshot.controllers.iter().filter(|other| other.id == pad.id).count() != 1 {
        return None;
    }
    // Same guard as native_gyro_edit_endpoint, including unique generation
    // across the whole producer roster (not just matching UI rows).
    let one = unique_native_endpoint(&roster.1, &pad.id, None)?;
    if one.vendor != pad.vendor_id || one.product != pad.product_id { return None; }
    Some((one, SourceIdentity::from_endpoint(one)?))
}

fn overview(
    snapshot: &DetectionSnapshot, selected: Option<&NativeEndpoint>,
    roster: Option<&NativeGyroSnapshot>, now: ActionDeviceInstant,
) -> GyroOverview {
    use GyroOverview::*;
    if snapshot.controllers.is_empty() {
        return if selected.is_some() { Stale } else { Missing };
    }
    let sensor = snapshot.controllers.iter().any(|pad| observed_sensor(pad, now));
    let native_possible = snapshot.controllers.iter().any(|pad| pad.backend == "SDL3");
    let Some(roster) = roster.filter(|roster| {
        now.checked_duration_since(roster.0).is_some_and(|age| age <= ActionDeviceDuration::from_millis(250))
            && roster.1.len() == roster.2.len() && roster.1.len() == roster.3.len()
    }) else {
        // An explicit selection never silently falls back or switches. A
        // fallback inspection-only sensor has no native edit roster to await.
        return if selected.is_some() { Stale } else if native_possible { Missing }
            else if sensor { SensorOnly } else { NoSensor };
    };

    let mut source_evidence = false;
    let mut first = None;
    for pad in &snapshot.controllers {
        let Some((endpoint, source)) = current_source(snapshot, roster, pad) else { continue; };
        source_evidence = true;
        // Keep the existing has_gyro edit guard. If an observed sample is
        // explicitly from another source/generation, never borrow it. A
        // missing or aged matching report is not a live sample, but an
        // otherwise valid current configuration endpoint can remain editable.
        if !pad.has_gyro || pad.live.raw_gyro_report.is_some_and(|stamp| !source.matches(stamp)) {
            continue;
        }
        if let Some(wanted) = selected {
            if endpoint == wanted { return Ready(endpoint.clone()); }
        } else if first.is_none() {
            first = Some(endpoint);
        }
    }

    if selected.is_some() { return Stale; }
    match first {
        Some(endpoint) if snapshot.controllers.len() == 1 => Ready(endpoint.clone()),
        // Even if only one of several detected controllers has an editor,
        // the existing UI policy requires an explicit choice.
        Some(_) => SelectDevice,
        None if sensor || source_evidence => SensorOnly,
        None => NoSensor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pads::{ConnectionKind, ControllerFamily, GyroActivationCapabilities, GyroOutputCapability, LiveInput};

    fn pad(id: &str, backend: &'static str, sensor: bool) -> DetectedController {
        DetectedController {
            id: id.into(), name: "identical fixture controller".into(),
            family: ControllerFamily::Generic, vendor_id: 7, product_id: 8,
            connection: ConnectionKind::Unknown, slot: None, battery_percent: None,
            backend, has_rumble: false, has_gyro: sensor, live: LiveInput::default(),
        }
    }
    fn endpoint(id: &str, generation: u32, source: &str) -> NativeEndpoint {
        NativeEndpoint { id: id.into(), generation, vendor: 7, product: 8,
            epoch: "fixture-process".into(), gyro_source: Some(source.into()) }
    }
    fn detection(pads: Vec<DetectedController>) -> DetectionSnapshot {
        DetectionSnapshot { controllers: pads, ..Default::default() }
    }
    fn roster_with_outputs(
        at: ActionDeviceInstant, rows: Vec<(NativeEndpoint, GyroOutputCapability)>,
    ) -> NativeGyroSnapshot {
        // Like the native producer, preserve each endpoint's separate output
        // fact in the same order; a sensor source alone proves no output route.
        let (endpoints, outputs): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let caps = vec![GyroActivationCapabilities::default(); endpoints.len()];
        (at, endpoints, caps, outputs)
    }
    fn roster(at: ActionDeviceInstant, endpoints: Vec<NativeEndpoint>) -> NativeGyroSnapshot {
        roster_with_outputs(at, endpoints.into_iter()
            .map(|endpoint| (endpoint, GyroOutputCapability::Unavailable)).collect())
    }
    fn stamp(source: GyroReportSource, generation: u64, at: ActionDeviceInstant) -> GyroReportStamp {
        GyroReportStamp { source, generation, timestamp_ns: 1, received_at: at }
    }

    #[test]
    fn w50_gyro_overview_cold_missing_no_sensor_and_fallback_sensor_only() {
        let now = ActionDeviceInstant::now();
        let empty = roster(now, vec![]);
        assert_eq!(overview(&DetectionSnapshot::default(), None, None, now), GyroOverview::Missing);
        let no_sensor = detection(vec![pad("one", "SDL3", false)]);
        assert_eq!(overview(&no_sensor, None, None, now), GyroOverview::Missing);
        assert_eq!(overview(&no_sensor, None, Some(&empty), now), GyroOverview::NoSensor);
        let sensor = detection(vec![pad("one", "SDL3", true)]);
        assert_eq!(overview(&sensor, None, None, now), GyroOverview::Missing);
        assert_eq!(overview(&sensor, None, Some(&empty), now), GyroOverview::SensorOnly);
        let fallback = detection(vec![pad("one", "evdev", true)]);
        let plausible = roster(now, vec![endpoint("one", 1, "odin:9")]);
        assert_eq!(overview(&fallback, None, None, now), GyroOverview::SensorOnly);
        assert_eq!(overview(&fallback, None, Some(&plausible), now), GyroOverview::SensorOnly);
        assert_eq!(overview(&no_sensor, None, Some(&plausible), now), GyroOverview::SensorOnly);
    }

    #[test]
    fn w50_gyro_overview_idle_ready_is_config_only_and_exact_source_report_conflicts_deny() {
        let now = ActionDeviceInstant::now();
        let a = endpoint("one", 1, "sdl3:9");
        let r = roster(now, vec![a.clone()]);
        assert_eq!(r.3, vec![GyroOutputCapability::Unavailable]);
        let mut s = detection(vec![pad("one", "SDL3", true)]);
        assert!(s.controllers[0].live.raw_gyro_report.is_none());
        assert_eq!(overview(&s, None, Some(&r), now), GyroOverview::Ready(a.clone()));
        let aged = now - super::super::GYRO_REPORT_MAX_AGE;
        s.controllers[0].live.raw_gyro_report = Some(stamp(GyroReportSource::SdlEvent, 9, aged));
        assert!(!s.controllers[0].live.raw_gyro_report.unwrap().is_fresh_at(now));
        assert_eq!(overview(&s, Some(&a), Some(&r), now), GyroOverview::Ready(a.clone()));
        for conflict in [stamp(GyroReportSource::SdlDevice, 8, now),
            stamp(GyroReportSource::OdinEvdev, 9, now)] {
            s.controllers[0].live.raw_gyro_report = Some(conflict);
            assert_eq!(overview(&s, None, Some(&r), now), GyroOverview::SensorOnly);
            assert_eq!(overview(&s, Some(&a), Some(&r), now), GyroOverview::Stale);
        }
        let odin = endpoint("one", 1, "odin:21");
        let r = roster(now, vec![odin.clone()]);
        s.controllers[0].live.raw_gyro_report = Some(stamp(GyroReportSource::OdinEvdev, 21, now));
        assert_eq!(overview(&s, None, Some(&r), now), GyroOverview::Ready(odin));
    }

    #[test]
    fn w50_gyro_overview_multiple_requires_exact_selection_and_never_retargets_stale() {
        let now = ActionDeviceInstant::now();
        let a = endpoint("one", 1, "sdl3:1");
        let b = endpoint("two", 2, "sdl3:2");
        let one = pad("one", "SDL3", true);
        let two = pad("two", "SDL3", true);
        let s = detection(vec![one.clone(), two.clone()]);
        let r = roster_with_outputs(now, vec![
            (b.clone(), GyroOutputCapability::NativePad),
            (a.clone(), GyroOutputCapability::RelativeOnly),
        ]);
        assert_eq!(r.1, vec![b.clone(), a.clone()]);
        assert_eq!(r.3, vec![GyroOutputCapability::NativePad, GyroOutputCapability::RelativeOnly]);
        assert_eq!(overview(&s, None, Some(&r), now), GyroOverview::SelectDevice);
        assert_eq!(overview(&s, Some(&a), Some(&r), now), GyroOverview::Ready(a.clone()));
        let reordered = detection(vec![two.clone(), one.clone()]);
        assert_eq!(overview(&reordered, Some(&b), Some(&r), now), GyroOverview::Ready(b.clone()));
        let one_eligible = roster(now, vec![a.clone()]);
        assert_eq!(overview(&s, None, Some(&one_eligible), now), GyroOverview::SelectDevice);
        let replacement = endpoint("one", 3, "sdl3:33");
        let new = roster(now, vec![replacement, b.clone()]);
        assert_eq!(overview(&s, Some(&a), Some(&new), now), GyroOverview::Stale);
        assert_eq!(overview(&detection(vec![two]), Some(&a), Some(&r), now), GyroOverview::Stale);
        let mut changed = a.clone(); changed.epoch = "different-process".into();
        assert_eq!(overview(&detection(vec![one]), Some(&a), Some(&roster(now, vec![changed])), now), GyroOverview::Stale);
    }

    #[test]
    fn w50_gyro_overview_duplicate_identity_bad_source_and_stale_roster_fail_closed() {
        let now = ActionDeviceInstant::now();
        let a = endpoint("one", 1, "sdl3:1");
        let s = detection(vec![pad("one", "SDL3", true)]);
        for endpoints in [
            vec![a.clone(), a.clone()],
            vec![a.clone(), endpoint("other", 1, "sdl3:4")],
            vec![endpoint("one", 1, "sdl3:0")],
            vec![endpoint("one", 1, "unknown:1")],
        ] {
            let r = roster(now, endpoints);
            assert_eq!(overview(&s, None, Some(&r), now), GyroOverview::SensorOnly);
            assert_eq!(overview(&s, Some(&a), Some(&r), now), GyroOverview::Stale);
        }
        let r = roster(now, vec![a.clone()]);
        let duplicate = detection(vec![pad("one", "SDL3", true), pad("one", "SDL3", false)]);
        assert_eq!(overview(&duplicate, Some(&a), Some(&r), now), GyroOverview::Stale);
        let mut changed = pad("one", "SDL3", true); changed.product_id = 99;
        assert_eq!(overview(&detection(vec![changed]), Some(&a), Some(&r), now), GyroOverview::Stale);
        let stale = roster(now - ActionDeviceDuration::from_millis(251), vec![a.clone()]);
        let future = roster(now + ActionDeviceDuration::from_millis(1), vec![a.clone()]);
        // Preserve the old malformed activation roster independently of
        // the newly required, correctly paired output vector.
        let invalid: NativeGyroSnapshot =
            (now, vec![a.clone()], vec![], vec![GyroOutputCapability::Unavailable]);
        for bad in [&stale, &future, &invalid] {
            assert_eq!(overview(&s, None, Some(bad), now), GyroOverview::Missing);
            assert_eq!(overview(&s, Some(&a), Some(bad), now), GyroOverview::Stale);
        }
    }

    #[test]
    fn w53_gyro_overview_replacement_source_cannot_reuse_selected_output_or_activation() {
        use crate::pads::{
            gyro_editor_capabilities_in, gyro::GyroActivation,
            GyroActivationCapability::{Missing, Supported}, ScopedGyroMode,
        };
        let now = ActionDeviceInstant::now();
        let old = endpoint("one", 1, "sdl3:9");
        // Same id, connection generation, epoch and hardware; only the
        // verified IMU lease and its paired capabilities have changed.
        let new = endpoint("one", 1, "odin:21");
        let mut detected = detection(vec![pad("one", "SDL3", true)]);
        detected.controllers[0].live.raw_gyro_report =
            Some(stamp(GyroReportSource::SdlEvent, 9, now));
        let mut old_roster = roster_with_outputs(now, vec![(old.clone(), GyroOutputCapability::NativePad)]);
        old_roster.2[0].back_paddle = Supported;
        assert_eq!(overview(&detected, Some(&old), Some(&old_roster), now),
            GyroOverview::Ready(old.clone()));
        let old_caps = gyro_editor_capabilities_in(&old_roster, &old).unwrap();
        assert!(old_caps.output.allows(ScopedGyroMode::AsMouse));
        assert!(old_caps.output.allows(ScopedGyroMode::AsRightStick));
        assert_eq!(old_caps.activation.for_mode(GyroActivation::BackPaddle), Supported);

        let replacement_at = ActionDeviceInstant::now();
        let mut new_roster =
            roster_with_outputs(replacement_at, vec![(new.clone(), GyroOutputCapability::RelativeOnly)]);
        new_roster.2[0].back_paddle = Missing;
        assert_eq!(overview(&detected, None, Some(&new_roster), replacement_at),
            GyroOverview::SensorOnly, "cached old-source report is not new-source evidence");
        assert_eq!(overview(&detected, Some(&new), Some(&new_roster), replacement_at),
            GyroOverview::Stale);
        detected.controllers[0].live.raw_gyro_report =
            Some(stamp(GyroReportSource::OdinEvdev, 21, replacement_at));
        assert_eq!(overview(&detected, Some(&old), Some(&new_roster), replacement_at),
            GyroOverview::Stale, "an old explicit selection must not retarget");
        assert_eq!(gyro_editor_capabilities_in(&new_roster, &old), None);
        assert_eq!(overview(&detected, Some(&new), Some(&new_roster), replacement_at),
            GyroOverview::Ready(new.clone()));
        let new_caps = gyro_editor_capabilities_in(&new_roster, &new).unwrap();
        assert!(new_caps.output.allows(ScopedGyroMode::AsMouse));
        assert!(!new_caps.output.allows(ScopedGyroMode::AsRightStick));
        assert_eq!(new_caps.activation.for_mode(GyroActivation::BackPaddle), Missing);
    }

    #[test]
    fn w50_gyro_overview_contended_native_roster_never_waits_or_claims() {
        let now = ActionDeviceInstant::now();
        let a = endpoint("one", 1, "sdl3:1");
        let s = detection(vec![pad("one", "SDL3", true)]);
        let r = Mutex::new(roster(now, vec![a.clone()]));
        let held = r.lock().unwrap();
        assert_eq!(overview_from_lock(&s, None, Some(&r), || now), GyroOverview::Missing);
        assert_eq!(overview_from_lock(&s, Some(&a), Some(&r), || now), GyroOverview::Stale);
        drop(held);
        assert_eq!(overview_from_lock(&s, None, Some(&r), || now), GyroOverview::Ready(a));
    }

    #[test]
    fn m51a_gyro_overview_rejects_unpaired_output_roster_before_mode_review() {
        use crate::pads::gyro_editor_capabilities_in;
        let now=ActionDeviceInstant::now();
        let a=endpoint("one",1,"sdl3:1");
        let b=endpoint("two",2,"sdl3:2");
        let s=detection(vec![pad("one","SDL3",true),pad("two","SDL3",true)]);
        let good=roster_with_outputs(now,vec![(a.clone(),GyroOutputCapability::RelativeOnly),
            (b.clone(),GyroOutputCapability::NativePad)]);
        assert_eq!(overview(&s,None,Some(&good),now),GyroOverview::SelectDevice);
        for target in [&a,&b] {
            assert_eq!(overview(&s,Some(target),Some(&good),now),GyroOverview::Ready(target.clone()));
            assert!(gyro_editor_capabilities_in(&good,target).is_some());
        }
        // A malformed parallel vector cannot be recognized as a current
        // output witness, even for the first endpoint whose index exists.
        let mut short=good.clone();
        short.3.pop();
        assert!(gyro_editor_capabilities_in(&short,&b).is_none());
        let mut long=good.clone();
        long.3.push(GyroOutputCapability::Unavailable);
        for bad in [&short,&long] {
            assert_eq!(overview(&s,None,Some(bad),now),GyroOverview::Missing);
            assert_eq!(overview(&s,Some(&a),Some(bad),now),GyroOverview::Stale);
            assert_eq!(overview(&s,Some(&b),Some(bad),now),GyroOverview::Stale);
        }
        // A fully paired fresh roster supports the original exact mode
        // choices; the guard did not disable its legitimate output facts.
        let one=gyro_editor_capabilities_in(&good,&a).unwrap().output;
        let two=gyro_editor_capabilities_in(&good,&b).unwrap().output;
        assert!(one.allows(crate::pads::ScopedGyroMode::AsMouse));
        assert!(!one.allows(crate::pads::ScopedGyroMode::AsRightStick));
        assert!(two.allows(crate::pads::ScopedGyroMode::AsRightStick));
    }

    #[test]
    fn m54s_gyro_mode_roundtrip_keeps_response_and_gate_per_game_and_set() {
        use crate::input_config::{NativeAxisGroup, ScopedAxisTuning, ScopedGyroGate, ScopedGyroResponse};
        use crate::pads::gyro::GyroActivation;
        use crate::pads::ScopedGyroMode::{AsMouse, AsRightStick, Off};

        let now = ActionDeviceInstant::now();
        let pad_id = endpoint("one", 1, "sdl3:9");
        let snapshot = detection(vec![pad("one", "SDL3", true)]);
        let roster =
            roster_with_outputs(now, vec![(pad_id.clone(), GyroOutputCapability::NativePad)]);
        let GyroOverview::Ready(selected) = overview(&snapshot, Some(&pad_id), Some(&roster), now)
        else {
            panic!("fixture must expose the same exact scoped endpoint");
        };
        let outputs = roster.3[0];
        let scope = |app: u32, name: &str, index: u64| {
            serde_json::json!({
                "scope_version": 2, "owner": 76561197960265729_u64, "account": 1,
                "login_epoch": 7, "game": app, "choice": "Auto",
                "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
                "device": selected.identity(),
                "gyro_set_version": 1, "set": name, "index": index
            })
        };
        let main = scope(42, "Aim", 0);
        let sibling = scope(42, "Explore", 1);
        // Same UI label and same device; neither is permission to borrow
        // the first game's activation or response.
        let other = scope(84, "Aim", 0);
        let response = |sensitivity, deadzone| ScopedGyroResponse {
            sensitivity_pct: Some(sensitivity),
            deadzone_deg_s: Some(deadzone),
        };
        let mouse = response(135, 5);
        let stick = response(210, 14);
        let defaults = ScopedAxisTuning::default();
        let mut aim = ScopedAxisTuning {
            gyro_mode: AsMouse,
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonHold,
                button_mask: 0x0200,
            }),
            ..defaults
        };
        assert!(aim.set_gyro_response(AsMouse, mouse));
        assert!(aim.set_gyro_response(AsRightStick, stick));
        let explore = ScopedAxisTuning {
            gyro_mode: AsRightStick,
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonNotHeld,
                button_mask: 0x0100,
            }),
            gyro_stick_response: response(65, 1),
            ..defaults
        };
        let other_aim = ScopedAxisTuning {
            gyro_mode: AsMouse,
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::LeftTriggerPull,
                button_mask: 0,
            }),
            gyro_mouse_response: response(310, 21),
            ..defaults
        };
        let mut games = [Vec::new(), Vec::new()];
        assert!(NativeAxisGroup::set(42, &mut games[0], &main, defaults, aim));
        assert!(NativeAxisGroup::set(42, &mut games[0], &sibling, defaults, explore));
        assert!(NativeAxisGroup::set(84, &mut games[1], &other, defaults, other_aim));

        for mode in [AsRightStick, Off, AsMouse] {
            assert!(outputs.allows(mode));
            let expected = aim;
            aim.gyro_mode = mode;
            assert!(NativeAxisGroup::set(42, &mut games[0], &main, expected, aim));

            // Save/reopen the real scoped wire rows, not just cloned structs.
            let disk = serde_json::to_string(&games).unwrap();
            games = serde_json::from_str(&disk).unwrap();
            assert_eq!(NativeAxisGroup::desired(84, &games[1], &other), Some(other_aim));
            assert_eq!(NativeAxisGroup::desired(84, &games[1], &main), None);
            assert_eq!(NativeAxisGroup::desired(42, &games[0], &sibling), Some(explore));
            let reopened = NativeAxisGroup::desired(42, &games[0], &main).unwrap();
            assert_eq!(reopened.gyro_mode, mode);
            assert_eq!(reopened.gyro_gate, expected.gyro_gate);
            assert_eq!(reopened.gyro_response(AsMouse), Some(mouse));
            assert_eq!(reopened.gyro_response(AsRightStick), Some(stick));
            assert_eq!(reopened.gyro_response(Off), None);
            assert_eq!(reopened.gyro_response(mode), match mode {
                AsMouse => Some(mouse),
                AsRightStick => Some(stick),
                _ => None,
            });
        }
    }
}
