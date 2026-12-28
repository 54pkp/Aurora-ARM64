//! Shared per-game Steam Input policy and readback; no virtual device access.
use client::FamilyToggles;
use i18n::t;
use std::collections::BTreeMap;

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

/// Two pads with the same product name remain two pads. A repeated backend ID
/// is one pad, while an empty/conflicting ID cannot prove a disconnection.
pub(in crate::bigpicture) fn property_input_connections(
    observation: Option<&client::DetectionSnapshot>,
) -> [Option<usize>; 4] {
    let Some(snapshot) = observation.filter(|sample| !sample.backend.is_empty()) else {
        return [None; 4];
    };
    let mut counts = std::array::from_fn(|_| snapshot.note.is_none().then_some(0usize));
    let mut seen: BTreeMap<&str, Option<usize>> = BTreeMap::new();
    let mut ambiguous = [false; 4];
    for pad in &snapshot.controllers {
        let Some(index) = PROPERTY_INPUT_FAMILIES.iter().position(|kind| *kind == pad.family) else {
            continue;
        };
        if pad.id.trim().is_empty() {
            ambiguous[index] = true;
        } else if let Some(previous) = seen.get_mut(pad.id.as_str()) {
            if *previous != Some(index) {
                if let Some(other) = previous.take() {
                    ambiguous[other] = true;
                }
                ambiguous[index] = true;
            }
        } else {
            seen.insert(pad.id.as_str(), Some(index));
        }
    }
    for index in seen.values().flatten().copied() {
        counts[index] = Some(counts[index].unwrap_or(0) + 1);
    }
    for (count, ambiguous) in counts.iter_mut().zip(ambiguous) {
        if ambiguous && *count == Some(0) {
            *count = None;
        }
    }
    counts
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
