//! Shared per-game Steam Input policy and readback; no virtual device access.
use client::FamilyToggles;
use i18n::t;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::bigpicture::{GameRecordingPolicy, system::recording::RecordingMode};

/// One persisted policy observation drives the chooser and the effective mode.
/// Neither the choice nor the effective mode grants capture permission.
pub(in crate::bigpicture) struct RecordingPreferenceReadout {
    pub effective: RecordingMode,
    pub selected: Option<usize>,
    pub editable: bool,
}

pub(in crate::bigpicture) fn recording_preference_readout(
    master: RecordingMode,
    policy: Result<GameRecordingPolicy, &'static str>,
) -> RecordingPreferenceReadout {
    let selected = policy.ok().and_then(|value| {
        GameRecordingPolicy::OPTIONS.iter().position(|&choice| choice == value)
    });
    RecordingPreferenceReadout {
        effective: policy.map_or(RecordingMode::Off, |choice| choice.resolve(master)),
        selected,
        editable: master != RecordingMode::Off && selected.is_some(),
    }
}

/// Lay out both status and action captions before sizing their shared card.
/// No one-line ellipsis: a long description receives more vertical space.
pub(in crate::bigpicture) fn recording_wrapped_galley(
    painter: &egui::Painter, text: &str, font: egui::FontId, width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(), font, egui::Color32::PLACEHOLDER, width.max(1.0),
    );
    job.wrap.break_anywhere = true;
    painter.layout_job(job)
}

#[cfg(test)]
mod w45_recording_preferences {
    use super::*;
    use GameRecordingPolicy as P;
    use RecordingMode as M;

    #[test]
    fn w45_recording_preference_reloads_and_never_overrides_master_off() {
        let mut stored = BTreeMap::from([(42u32, P::Disabled), (43, P::RequestBackground), (44, P::RequestManual)]);
        let decode = |values: &BTreeMap<u32, P>| serde_json::from_str::<BTreeMap<u32, P>>(
            &serde_json::to_string(values).unwrap(),
        ).unwrap();

        let reloaded = decode(&stored);
        let read = |id| Ok(reloaded.get(&id).copied().unwrap_or_default());
        for (id, selected, resolved) in [(41, 0, M::Manual), (42, 1, M::Off),
            (43, 3, M::Background), (44, 2, M::Manual)]
        {
            let active = recording_preference_readout(M::Manual, read(id));
            assert_eq!(active.selected, Some(selected));
            assert_eq!(active.effective, resolved);
            assert!(active.editable);
            let hard_off = recording_preference_readout(M::Off, read(id));
            assert_eq!(hard_off.selected, Some(selected));
            assert_eq!(hard_off.effective, M::Off);
            assert!(!hard_off.editable);
        }

        // This is the persisted shape used when returning to Use Global.
        stored.remove(&43);
        let reloaded = decode(&stored);
        let inherited = recording_preference_readout(M::Manual, Ok(reloaded.get(&43).copied().unwrap_or_default()));
        assert_eq!(inherited.selected, Some(0));
        assert_eq!(inherited.effective, M::Manual);
        let corrupt = recording_preference_readout(M::Background, Err("fixture"));
        assert_eq!(corrupt.effective, M::Off);
        assert_eq!(corrupt.selected, None);
        assert!(!corrupt.editable);
    }

    #[test]
    fn w45_recording_long_failure_wraps_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::background());
            let font = egui::FontId::proportional(12.0 * 1.5);
            let width = 216.0;
            let layout = recording_wrapped_galley(&painter,
                "The previous capture was not saved. Free space on the recording drive before trying again.",
                font.clone(), width);
            let line = recording_wrapped_galley(&painter, "Off", font, width);
            assert!(layout.size().y > line.size().y);
            assert!(layout.size().x <= width + 1.0);
            assert!(!layout.elided);
        });
        textures.finish(&mut out);
    }
}

pub(in crate::bigpicture) const PROPERTY_INPUT_FAMILIES: [client::ControllerFamily; 4] = [
    client::ControllerFamily::Xbox,
    client::ControllerFamily::PlayStation,
    client::ControllerFamily::SwitchPro,
    client::ControllerFamily::Generic,
];

/// Policy for the next launch, never a claim that a pad is present or that a
/// running game is using translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PropertyInputPolicy {
    Inherited,
    EnabledForGame,
    DisabledForGame,
    Unknown,
}

impl PropertyInputPolicy {
    pub(in crate::bigpicture) fn from_raw(value: Option<u8>) -> Self {
        match value {
            Some(0) => Self::Inherited,
            Some(1) => Self::EnabledForGame,
            Some(2) => Self::DisabledForGame,
            _ => Self::Unknown,
        }
    }

    pub(in crate::bigpicture) fn label(self) -> &'static str {
        match self {
            Self::Inherited => t!("Use the default settings"),
            Self::EnabledForGame => t!("Enable Steam Input"),
            Self::DisabledForGame => t!("Disable Steam Input"),
            Self::Unknown => t!("Not verified"),
        }
    }

    pub(in crate::bigpicture) fn family_enabled(
        self, family: client::ControllerFamily, globals: Option<&FamilyToggles>,
    ) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::DisabledForGame => Some(false),
            Self::Inherited | Self::EnabledForGame => {
                let global = globals?;
                let mode = u8::from(self == Self::EnabledForGame);
                let next = client::resolve_steam_input(mode, global);
                Some(next.enabled && (next.families_mask & family.bit()) != 0)
            }
        }
    }

    pub(in crate::bigpicture) fn family_label(
        self, family: client::ControllerFamily, globals: Option<&FamilyToggles>,
    ) -> String {
        let Some(enabled) = self.family_enabled(family, globals) else {
            return t!("Not verified").into();
        };
        let state = if enabled { t!("Enabled") } else { t!("Disabled") };
        let source = if self == Self::DisabledForGame
            || (self == Self::EnabledForGame && enabled)
        {
            t!("Per-game")
        } else {
            t!("Global settings")
        };
        format!("{state} · {source}")
    }
}

/// Per-game status only: do not add a mapped runtime family for Valve pads.
pub(in crate::bigpicture) const PROPERTY_INPUT_STEAM_INDEX: usize = PROPERTY_INPUT_FAMILIES.len();
pub(in crate::bigpicture) const PROPERTY_INPUT_STATUS_LEN: usize = PROPERTY_INPUT_STEAM_INDEX + 1;

/// The complete connection column comes from one passive producer frame, not
/// a mixture of an inspection cache and a separately timed Steam row.
#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct PropertyConnectionSample {
    stamp: egui::Id,
    observed_at: Instant,
    counts: [Option<usize>; PROPERTY_INPUT_STATUS_LEN],
}

impl PropertyConnectionSample {
    pub(in crate::bigpicture) fn from_producer(
        previous: Option<Self>, snapshot: &client::DetectionSnapshot, observed_at: Instant,
    ) -> Self {
        // The scope stays in memory and never stores rendered device names,
        // raw endpoint strings, axes or other irrelevant input reports.
        let stamp = snapshot.controllers.iter().fold(
            egui::Id::new((snapshot.backend, snapshot.note.is_none())),
            |key, pad| key.with((pad.backend, pad.id.trim(), pad.family.bit(), pad.vendor_id, pad.product_id)),
        );
        let counts = previous.filter(|sample| sample.stamp == stamp)
            .map_or_else(|| property_input_status_counts(Some(snapshot)), |sample| sample.counts);
        Self { stamp, observed_at, counts }
    }

    pub(in crate::bigpicture) fn counts_at(self, now: Instant) -> Option<[Option<usize>; PROPERTY_INPUT_STATUS_LEN]> {
        let age = now.checked_duration_since(self.observed_at)?;
        (age < Duration::from_millis(900)).then_some(self.counts)
    }
}

pub(in crate::bigpicture) fn property_input_connections(
    observation: Option<&client::DetectionSnapshot>,
) -> [Option<usize>; PROPERTY_INPUT_FAMILIES.len()] {
    let counts = property_input_status_counts(observation);
    std::array::from_fn(|index| counts[index])
}

/// One aggregation for all rows prevents a known Steam pad also appearing in
/// Generic. A provider's display name, virtual target or family bit is not a
/// Steam hardware identity. Same-model pads need separate backend instances.
pub(in crate::bigpicture) fn property_input_status_counts(
    observation: Option<&client::DetectionSnapshot>,
) -> [Option<usize>; PROPERTY_INPUT_STATUS_LEN] {
    let Some(snapshot) = observation.filter(|sample| !sample.backend.is_empty()) else {
        return [None; PROPERTY_INPUT_STATUS_LEN];
    };
    let steam = PROPERTY_INPUT_STEAM_INDEX;
    let generic = PROPERTY_INPUT_FAMILIES.len() - 1;
    let can_observe_steam = matches!(snapshot.backend, "SDL3" | "Linux evdev/js");
    let complete = snapshot.note.is_none();
    let mut counts = std::array::from_fn(|index| {
        (complete && (index != steam || can_observe_steam)).then_some(0usize)
    });
    let mut ambiguous = [false; PROPERTY_INPUT_STATUS_LEN];
    let mut seen: BTreeMap<&str, Option<(usize, u16, u16)>> = BTreeMap::new();
    for pad in &snapshot.controllers {
        let group = match (pad.vendor_id, pad.product_id) {
            // First-generation Steam Controller USB and wireless input
            // endpoints. The producer must report an actual input instance.
            (0x28de, 0x1102 | 0x1142) if can_observe_steam && !pad.backend.is_empty() => Some(steam),
            // Virtual/streaming pad and Deck IDs shared by emulated targets.
            // A physical Deck cannot be proven by that pair alone.
            (0x28de, 0x11ff | 0x1205 | 0x1206 | 0x12f0) => continue,
            (0x28de, _) => None,
            (0, _) | (_, 0) if pad.family == client::ControllerFamily::Generic => None,
            _ => PROPERTY_INPUT_FAMILIES.iter().position(|kind| *kind == pad.family),
        };
        let id = pad.id.trim();
        if group.is_none() {
            ambiguous[steam] = true;
            ambiguous[generic] = true;
        }
        if id.is_empty() {
            if let Some(index) = group {
                ambiguous[index] = true;
            }
            continue;
        }
        let identity = group.map(|index| (index, pad.vendor_id, pad.product_id));
        if let Some(previous) = seen.get_mut(id) {
            if *previous != identity {
                if let Some((index, _, _)) = previous.take() {
                    ambiguous[index] = true;
                }
                if let Some((index, _, _)) = identity {
                    ambiguous[index] = true;
                }
            }
        } else {
            seen.insert(id, identity);
        }
    }
    for (index, _, _) in seen.values().flatten().copied() {
        counts[index] = Some(counts[index].unwrap_or(0) + 1);
    }
    for (count, ambiguous) in counts.iter_mut().zip(ambiguous) {
        if ambiguous && *count == Some(0) {
            *count = None;
        }
    }
    counts
}

/// The displayed value is an expected-value fence, not optimistic state.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PropertyCommit<E> {
    Unchanged,
    Verified,
    Stale,
    Failed(E),
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PropertyApplyIssue {
    Rejected,
    ReadbackChanged,
}

impl<E> PropertyCommit<E> {
    pub(in crate::bigpicture) fn apply_issue(&self) -> Option<PropertyApplyIssue> {
        match self {
            Self::Failed(_) => Some(PropertyApplyIssue::Rejected),
            Self::Stale | Self::Unverified => Some(PropertyApplyIssue::ReadbackChanged),
            Self::Unchanged | Self::Verified => None,
        }
    }
}

pub(in crate::bigpicture) fn commit_property_value<T: PartialEq, E>(
    displayed: &T,
    current: Option<T>,
    wanted: T,
    save_and_read: impl FnOnce(&T) -> Result<Option<T>, E>,
) -> PropertyCommit<E> {
    if current.as_ref() != Some(displayed) {
        return PropertyCommit::Stale;
    }
    if &wanted == displayed {
        return PropertyCommit::Unchanged;
    }
    match save_and_read(&wanted) {
        Ok(Some(value)) if value == wanted => PropertyCommit::Verified,
        Ok(_) => PropertyCommit::Unverified,
        Err(error) => PropertyCommit::Failed(error),
    }
}

#[test]
fn w38_property_commit_refuses_stale_and_does_not_retry_or_claim_failed_write() {
    use std::cell::Cell;
    let value = Cell::new((1280, true));
    let calls = Cell::new(0);
    let expected = value.get();
    let wanted = (1920, true);
    let stale = commit_property_value(&expected, Some((800, true)), wanted, |_| -> Result<Option<(i32, bool)>, &str> {
        panic!("stale selection must not write")
    });
    assert_eq!(stale, PropertyCommit::Stale);
    let failed = commit_property_value(&expected, Some(value.get()), wanted, |_| {
        calls.set(calls.get() + 1);
        Err("writer rejected")
    });
    assert_eq!(failed, PropertyCommit::Failed("writer rejected"));
    assert_eq!(value.get(), expected);
    let saved = commit_property_value(&expected, Some(value.get()), wanted, |next| {
        calls.set(calls.get() + 1);
        value.set(*next);
        Ok::<_, &str>(Some(value.get()))
    });
    assert_eq!(saved, PropertyCommit::Verified);
    assert_eq!(value.get(), wanted);
    assert_eq!(calls.get(), 2);
    let unverified = commit_property_value(&wanted, Some(value.get()), (800, false), |_| {
        calls.set(calls.get() + 1);
        Ok::<_, &str>(Some((800, true)))
    });
    assert_eq!(unverified, PropertyCommit::Unverified);
    assert_eq!(calls.get(), 3, "unknown outcome must not trigger an inverse write");
    assert_eq!(failed.apply_issue(), Some(PropertyApplyIssue::Rejected));
    assert_eq!(stale.apply_issue(), Some(PropertyApplyIssue::ReadbackChanged));
    assert_eq!(unverified.apply_issue(), Some(PropertyApplyIssue::ReadbackChanged));
    assert_eq!(saved.apply_issue(), None);
    assert_eq!(PropertyCommit::<&str>::Unchanged.apply_issue(), None);
}

/// Called after the game/tab/owner scope has been validated. Both runtime
/// indexes must read back the requested mode. The outer application owns the
/// later disk flush; this is not a disk receipt.
pub(in crate::bigpicture) fn commit_property_steam_input(
    expected: u8, current: u8, requested: u8,
    mut apply: impl FnMut(u8) -> Option<(u8, u8)>,
) -> bool {
    if expected > 2 || current != expected || requested > 2 {
        return false;
    }
    if current == requested {
        return true;
    }
    match apply(requested) {
        Some((live, configured)) if live == requested && configured == requested => true,
        Some(_) => {
            let _ = apply(current);
            false
        }
        None => false,
    }
}

#[cfg(test)]
mod property_input_tests {
    use super::*;
    use client::{ConnectionKind, ControllerFamily as Family, DetectedController, DetectionSnapshot};

    fn pad(index: &str, family: Family) -> DetectedController {
        DetectedController {
            id: index.into(), name: "Same device name".into(), family,
            vendor_id: 0, product_id: 0, connection: ConnectionKind::Unknown,
            slot: None, battery_percent: None, backend: "fixture",
            has_rumble: false, has_gyro: false, live: Default::default(),
        }
    }

    #[test]
    fn ui_w13_06_missing_inventory_is_not_disconnected_and_no_pad_is_not_disabled() {
        assert_eq!(property_input_connections(None), [None; 4]);
        assert_eq!(property_input_connections(Some(&DetectionSnapshot::default())), [None; 4]);
        let empty = DetectionSnapshot { backend: "fixture", ..Default::default() };
        assert_eq!(property_input_connections(Some(&empty)), [Some(0); 4]);
        let config = FamilyToggles::default();
        assert_eq!(PropertyInputPolicy::Inherited.family_enabled(Family::Xbox, Some(&config)), Some(true));
    }

    #[test]
    fn ui_w13_06_controller_identity_does_not_dedup_same_display_names() {
        let snap = DetectionSnapshot {
            backend: "fixture",
            controllers: vec![pad("unit-a", Family::Xbox), pad("unit-b", Family::Xbox),
                pad("unit-b", Family::Xbox), pad("unit-c", Family::PlayStation)],
            note: None,
        };
        assert_eq!(property_input_connections(Some(&snap)), [Some(2), Some(1), Some(0), Some(0)]);
        let ambiguous = DetectionSnapshot { controllers: vec![
            pad("ambiguous", Family::Xbox), pad("ambiguous", Family::PlayStation),
            pad("", Family::Generic)], ..snap };
        assert_eq!(property_input_connections(Some(&ambiguous)), [None, None, Some(0), None]);
    }

    #[test]
    fn w52_property_connection_source_replaces_all_rows_without_overriding_the_game() {
        let now = Instant::now();
        let mut valve = pad("steam-unit-a", Family::Generic);
        (valve.vendor_id, valve.product_id, valve.backend) = (0x28de, 0x1102, "SDL3");
        let mut twin = valve.clone();
        twin.id = "steam-unit-b".into();
        let sdl = DetectionSnapshot {
            backend: "SDL3", controllers: vec![valve, twin], note: None,
        };
        let first = PropertyConnectionSample::from_producer(None, &sdl, now);
        assert_eq!(first.counts_at(now), Some([Some(0), Some(0), Some(0), Some(0), Some(2)]));

        let fallback = DetectionSnapshot {
            backend: "Linux evdev/js",
            controllers: vec![pad("ps-a", Family::PlayStation), pad("ps-b", Family::PlayStation)],
            note: Some("fixture: fallback cannot prove absent families".into()),
        };
        let second = PropertyConnectionSample::from_producer(Some(first), &fallback, now + Duration::from_millis(1));
        assert_eq!(
            second.counts_at(now + Duration::from_millis(1)),
            Some([None, Some(2), None, None, None]),
        );
        assert_eq!(second.counts_at(now + Duration::from_millis(901)), None);

        let restarted = DetectionSnapshot { backend: "SDL3", ..Default::default() };
        let third = PropertyConnectionSample::from_producer(Some(second), &restarted, now + Duration::from_secs(1));
        assert_eq!(third.counts_at(now + Duration::from_secs(1)), Some([Some(0); 5]));
        for state in [first, second, third] {
            let policy = PropertyInputPolicy::from_raw(Some(2));
            assert_eq!(policy, PropertyInputPolicy::DisabledForGame);
            assert_eq!(policy.family_enabled(Family::PlayStation, Some(&FamilyToggles::default())), Some(false));
            assert!(state.counts_at(state.observed_at).is_some());
        }
    }

    #[test]
    fn m49b_controller_rows_do_not_carry_counts_or_policy_between_observations() {
        use crate::bigpicture::steam_ui::controller::property_readback::{
            PropertyConnectionIndicator, property_family_state_reason,
        };
        use PropertyConnectionIndicator::{Connected, Disconnected, Unknown};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut steam = pad("same display, independent input", Family::Generic);
        (steam.vendor_id, steam.product_id, steam.backend) = (0x28de, 0x1102, "SDL3");
        let complete = DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![pad("xbox", Family::Xbox), steam],
            note: None,
        };
        let title_a = PropertyInputPolicy::from_raw(Some(2));
        let title_b_pending = PropertyInputPolicy::from_raw(None);
        let title_b_committed = PropertyInputPolicy::from_raw(Some(1));
        let globals = FamilyToggles {
            xbox: false, playstation: true, switch_pro: false, generic: false,
        };

        let readout = |sample: PropertyConnectionSample, time, policy| {
            let counts = sample.counts_at(time).unwrap_or([None; PROPERTY_INPUT_STATUS_LEN]);
            (
                counts.map(PropertyConnectionIndicator::from_count),
                property_family_state_reason(policy, Family::Xbox, Some(&globals)),
                property_family_state_reason(policy, Family::PlayStation, Some(&globals)),
            )
        };
        // Other UI tests can change the process-wide locale. Assert the
        // semantic caption keys without depending on that shared state.
        let matches_caption = |actual, key| {
            i18n::Lang::ALL.into_iter().any(|lang| i18n::tr_for_language(lang, key) == actual)
        };
        let assert_rows = |sample, time, policy, expected_rows, xbox, ps| {
            let (rows, xbox_actual, ps_actual) = readout(sample, time, policy);
            assert_eq!(rows, expected_rows);
            for ((caption, reason), (expected_caption, expected_reason)) in
                [(xbox_actual, xbox), (ps_actual, ps)]
            {
                assert!(matches_caption(caption, expected_caption), "{caption:?} != {expected_caption:?}");
                match (reason, expected_reason) {
                    (Some(actual), Some(key)) => assert!(matches_caption(actual, key), "{actual:?} != {key:?}"),
                    (None, None) => {}
                    (actual, expected) => panic!("unexpected reason: {actual:?}, expected {expected:?}"),
                }
            }
        };
        let disabled = "Disabled";
        let enabled = "Enabled";
        let per_game = Some("Per-game");
        let global = Some("Global settings");
        let unverified = ("Not verified", None);
        let observation_a = PropertyConnectionSample::from_producer(None, &complete, at(0));
        let full_rows = [Connected(1), Disconnected, Disconnected, Disconnected, Connected(1)];
        assert_rows(observation_a, at(0), title_a,
            full_rows, (disabled, per_game), (disabled, per_game));

        // The producer can weaken completeness without changing any of the
        // device identities, even while B has no verified choice of its own.
        let incomplete = DetectionSnapshot {
            note: Some("fixture: scan cannot prove absence".into()), ..complete.clone()
        };
        let observation_b = PropertyConnectionSample::from_producer(Some(observation_a), &incomplete, at(1));
        let partial_rows = [Connected(1), Unknown, Unknown, Unknown, Connected(1)];
        assert_rows(observation_b, at(1), title_b_pending,
            partial_rows, unverified, unverified);
        assert_rows(observation_b, at(2), title_b_committed,
            partial_rows, (disabled, global), (enabled, global));

        // Recovery restores only the connection column; neither a known zero
        // nor sample expiration changes the current game's verified rule.
        let recovered = PropertyConnectionSample::from_producer(Some(observation_b), &complete, at(10));
        assert_rows(recovered, at(909), title_b_committed,
            full_rows, (disabled, global), (enabled, global));
        assert_rows(recovered, at(910), title_b_committed,
            [Unknown; PROPERTY_INPUT_STATUS_LEN], (disabled, global), (enabled, global));
        assert_rows(recovered, at(910), title_a,
            [Unknown; PROPERTY_INPUT_STATUS_LEN], (disabled, per_game), (disabled, per_game));
    }

    #[test]
    fn ui_w13_06_policy_separates_game_override_and_global_family() {
        let global = FamilyToggles { xbox: false, switch_pro: false, generic: false, playstation: true };
        for raw in [0, 1] {
            let policy = PropertyInputPolicy::from_raw(Some(raw));
            assert_eq!(policy.family_enabled(Family::PlayStation, Some(&global)), Some(true));
            assert_eq!(policy.family_enabled(Family::Xbox, Some(&global)), Some(false));
        }
        assert_eq!(PropertyInputPolicy::DisabledForGame.family_enabled(Family::PlayStation, Some(&global)), Some(false));
        assert_eq!(PropertyInputPolicy::from_raw(Some(9)).family_enabled(Family::PlayStation, Some(&global)), None);
    }

    #[test]
    fn ui_w13_06_controller_scope_or_unknown_has_no_write() {
        for (expected, current, wanted) in [(0, 1, 2), (9, 9, 1), (0, 0, 9)] {
            assert!(!commit_property_steam_input(expected, current, wanted, |_| panic!("unexpected write")));
        }
        assert!(commit_property_steam_input(0, 0, 0, |_| panic!("unchanged choice wrote")));
    }

    #[test]
    fn ui_w13_06_readback_failure_returns_false_and_restores_previous_choice() {
        let mut writes = Vec::new();
        assert!(!commit_property_steam_input(2, 2, 1, |new| {
            writes.push(new);
            Some((new, 2))
        }));
        assert_eq!(writes, [1, 2]);
        assert!(!commit_property_steam_input(0, 0, 1, |_| None));
        assert!(commit_property_steam_input(0, 0, 2, |new| Some((new, new))));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn ui_w13_06_target_motion_is_not_inferred_from_connected_device() {
        use crate::bigpicture::odin::controller_target::ArmadaControllerTarget as T;
        assert!(!T::XboxSeries.supports_gyro());
        assert!(!T::Xb360.supports_gyro());
        assert!(T::DeckUhid.supports_gyro());
        assert!(T::Ds5.supports_gyro());
        assert!(T::from_armada_id("unverified-fixture").is_none());
    }
}
