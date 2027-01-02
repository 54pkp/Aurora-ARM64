//! Steam Game Mode controller overview. The host owns all configuration,
//! while this renderer emits intents from the real focus and pointer targets.

use client::{ControllerFamily, DetectedController, DetectionSnapshot};
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use ui::{icons, widgets as w};

use super::super::focus::{Dir, Focus, Place};
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpPalette};
use super::super::system::display_ergonomics::ViewScalePreference;
#[cfg(test)]
use super::super::steam_skin_switch::ActiveSkin;
use super::controller_overview_paint::{self as overview_paint, overview_layout};
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::primitives::{self, SpButtonKind};

/// Steam Input property evidence is supplied by the desktop sampler, never by
/// the shared calibration brush or the standalone headless renderer.
pub(in crate::bigpicture) mod property_readback {
    use crate::bigpicture::settings::property_input::{self, PropertyInputPolicy};
    use std::time::{Duration, Instant};

    /// A hotplug scan in flight cannot confirm either the old positive rows or a
    /// new disconnection. The ordinary bounded scan provides the settle witness.
    pub(in crate::bigpicture) fn property_connection_status(
        sample: Option<(&client::DetectionSnapshot, bool)>,
    ) -> [Option<usize>; 4] {
        property_input::property_input_connections(
            sample.and_then(|(snapshot, settled)| settled.then_some(snapshot)),
        )
    }

    /// For the family readout only, distinguish the stored dropdown choice from
    /// its actual source. Modes 0 and 1 both honor global families at launch.
    /// Only the per-game Disable overrides those toggles outright.
    pub(in crate::bigpicture) fn property_family_readout_policy(
        policy: PropertyInputPolicy,
    ) -> PropertyInputPolicy {
        match policy {
            PropertyInputPolicy::EnabledForGame => PropertyInputPolicy::Inherited,
            other => other,
        }
    }

    /// Keep the source and enablement separate for the two-column property
    /// card. An unknown policy or family is not an observed disconnection.
    pub(in crate::bigpicture) fn property_family_state_reason(
        policy: PropertyInputPolicy, family: client::ControllerFamily,
        globals: Option<&client::FamilyToggles>,
    ) -> (&'static str, Option<&'static str>) {
        let projected = property_family_readout_policy(policy);
        let Some(enabled) = projected.family_enabled(family, globals) else {
            return (i18n::t!("Not verified"), None);
        };
        let state = if enabled { i18n::t!("Enabled") } else { i18n::t!("Disabled") };
        let reason = if projected == PropertyInputPolicy::DisabledForGame {
            i18n::t!("Per-game")
        } else {
            i18n::t!("Global settings")
        };
        (state, Some(reason))
    }

    /// Only an actual known count is a positive or negative observation.
    /// Do not give the uncertainty mark the same meaning as a known zero.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::bigpicture) enum PropertyConnectionIndicator {
        Unknown,
        Disconnected,
        Connected(usize),
    }
    impl PropertyConnectionIndicator {
        pub(in crate::bigpicture) const fn from_count(count: Option<usize>) -> Self {
            match count {
                None => Self::Unknown,
                Some(0) => Self::Disconnected,
                Some(n) => Self::Connected(n),
            }
        }

        pub(in crate::bigpicture) fn label(self) -> String {
            match self {
                Self::Unknown => i18n::t!("Not verified").into(),
                Self::Disconnected => i18n::t!("Disconnected").into(),
                Self::Connected(1) => i18n::t!("Connected").into(),
                Self::Connected(n) => format!("{} ({n})", i18n::t!("Connected")),
            }
        }
    }

    /// The extra row has no separate runtime family setting. Its connection
    /// evidence must not inherit an enablement claim from Generic.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::bigpicture) enum PropertyControllerStatus {
        Mapped(client::ControllerFamily),
        SteamController,
    }

    pub(in crate::bigpicture) fn property_controller_status_rows()
        -> [PropertyControllerStatus; property_input::PROPERTY_INPUT_STATUS_LEN]
    {
        std::array::from_fn(|index| {
            property_input::PROPERTY_INPUT_FAMILIES.get(index).copied()
                .map(PropertyControllerStatus::Mapped)
                .unwrap_or(PropertyControllerStatus::SteamController)
        })
    }

    /// Built only inside a producer callback, not when the UI rereads its
    /// inspection cache. An absent or expired sample never means disconnected.
    #[derive(Clone, Copy)]
    pub(in crate::bigpicture) struct PropertySteamControllerSample {
        observed_at: Instant,
        count: Option<usize>,
    }

    impl PropertySteamControllerSample {
        pub(in crate::bigpicture) fn from_producer(snapshot: &client::DetectionSnapshot, at: Instant) -> Self {
            Self {
                observed_at: at,
                count: property_input::property_input_status_counts(Some(snapshot))
                    [property_input::PROPERTY_INPUT_STEAM_INDEX],
            }
        }

        pub(in crate::bigpicture) fn refresh_due(self, now: Instant) -> bool {
            now.saturating_duration_since(self.observed_at) >= Duration::from_millis(250)
        }

        pub(in crate::bigpicture) fn count_at(self, now: Instant) -> Option<usize> {
            let age = now.checked_duration_since(self.observed_at)?;
            (age < Duration::from_millis(900)).then_some(self.count).flatten()
        }
    }

    #[cfg(test)]
    mod w42_steam_controller_status_tests {
        use super::*;
        use client::{ConnectionKind, ControllerFamily, DetectedController, DetectionSnapshot};

        fn pad(id: &str, vendor_id: u16, product_id: u16) -> DetectedController {
            DetectedController {
                id: id.into(), name: "Steam Controller".into(), family: ControllerFamily::Generic,
                vendor_id, product_id, connection: ConnectionKind::Unknown, slot: None,
                battery_percent: None, backend: "SDL3", has_rumble: false,
                has_gyro: false, live: Default::default(),
            }
        }

        fn fixture(controllers: Vec<DetectedController>) -> DetectionSnapshot {
            DetectionSnapshot { backend: "SDL3", controllers, note: None }
        }

        #[test]
        fn w42_steam_controller_is_one_extra_read_only_family_not_generic_or_remote() {
            use ControllerFamily::*;
            use PropertyControllerStatus::*;
            assert_eq!(property_controller_status_rows(),
                [Mapped(Xbox), Mapped(PlayStation), Mapped(SwitchPro), Mapped(Generic), SteamController]);
            let sample = fixture(vec![
                pad("wired", 0x28de, 0x1102),
                pad("wired", 0x28de, 0x1102),
                pad("wireless", 0x28de, 0x1142),
                pad("odin-deck-target", 0x28de, 0x12f0),
                pad("stream-target", 0x28de, 0x11ff),
                pad("same-name-other-vendor", 0x1234, 0x9999),
            ]);
            assert_eq!(property_input::property_input_status_counts(Some(&sample)),
                [Some(0), Some(0), Some(0), Some(1), Some(2)]);
            assert_eq!(property_connection_status(Some((&sample, false))), [None; 4]);
            assert_eq!(property_connection_status(Some((&sample, true))),
                [Some(0), Some(0), Some(0), Some(1)]);
        }

        #[test]
        fn w42_steam_controller_unknown_conflict_and_unavailable_provider_are_not_absence() {
            let bad = fixture(vec![
                pad("same", 0x28de, 0x1102),
                pad("same", 0x1234, 0x5678),
                pad("unverified-valve", 0x28de, 0x9999),
                pad("missing-vid-pid", 0, 0),
                pad("", 0x28de, 0x1142),
            ]);
            assert_eq!(property_input::property_input_status_counts(Some(&bad)),
                [Some(0), Some(0), Some(0), None, None]);
            assert_eq!(property_input::property_input_status_counts(None), [None; 5]);
            let off = DetectionSnapshot { backend: "XInput", ..Default::default() };
            let now = Instant::now();
            assert_eq!(PropertySteamControllerSample::from_producer(&off, now).count_at(now), None);
            let partial = DetectionSnapshot { note: Some("access limited".into()), ..fixture(Vec::new()) };
            assert_eq!(PropertySteamControllerSample::from_producer(&partial, now).count_at(now), None);
        }

        #[test]
        fn w42_steam_controller_producer_age_is_never_refreshed_by_readback() {
            let now = Instant::now();
            let live = PropertySteamControllerSample::from_producer(
                &fixture(vec![pad("real", 0x28de, 0x1102)]), now);
            assert_eq!(live.count_at(now), Some(1));
            assert!(!live.refresh_due(now + Duration::from_millis(249)));
            assert!(live.refresh_due(now + Duration::from_millis(250)));
            assert_eq!(live.count_at(now + Duration::from_millis(899)), Some(1));
            assert_eq!(live.count_at(now + Duration::from_millis(900)), None);
            assert_eq!(live.count_at(now - Duration::from_millis(1)), None);
            let empty = PropertySteamControllerSample::from_producer(&fixture(Vec::new()), now);
            assert_eq!(empty.count_at(now), Some(0));
            assert_eq!(empty.count_at(now + Duration::from_secs(2)), None);
        }

        #[test]
        fn w39_c50_hotplug_never_projects_the_old_positive_or_unverified_empty() {
            use client::{ConnectionKind, ControllerFamily, DetectedController, DetectionSnapshot};
            let empty = DetectionSnapshot { backend: "fixture", ..Default::default() };
            let one = DetectionSnapshot { controllers: vec![DetectedController {
                id: "fixture-pad".into(), name: "Synthetic".into(), family: ControllerFamily::Xbox,
                vendor_id: 0, product_id: 0, connection: ConnectionKind::Unknown, slot: None,
                battery_percent: None, backend: "fixture", has_rumble: false, has_gyro: false,
                live: Default::default(),
            }], ..empty.clone() };
            let failed = DetectionSnapshot { note: Some("fixture unavailable".into()), ..empty.clone() };
            assert_eq!(property_connection_status(None), [None; 4]);
            assert_eq!(property_connection_status(Some((&one, true))), [Some(1), Some(0), Some(0), Some(0)]);
            assert_eq!(property_connection_status(Some((&one, false))), [None; 4]);
            assert_eq!(property_connection_status(Some((&empty, false))), [None; 4]);
            assert_eq!(property_connection_status(Some((&empty, true))), [Some(0); 4]);
            assert_eq!(property_connection_status(Some((&failed, true))), [None; 4]);
            assert_eq!(property_connection_status(Some((&one, true)))[0], Some(1));
        }

        #[test]
        fn w52_property_card_state_reason_and_connection_are_independent() {
            use client::{ControllerFamily as F, FamilyToggles};
            use PropertyConnectionIndicator as C;
            let globals = FamilyToggles { xbox: false, playstation: true, switch_pro: false, generic: false };
            for requested in [0, 1] {
                let policy = PropertyInputPolicy::from_raw(Some(requested));
                assert_eq!(property_family_state_reason(policy, F::Xbox, Some(&globals)),
                    (i18n::t!("Disabled"), Some(i18n::t!("Global settings"))));
                assert_eq!(property_family_state_reason(policy, F::PlayStation, Some(&globals)),
                    (i18n::t!("Enabled"), Some(i18n::t!("Global settings"))));
                assert_eq!(property_family_state_reason(policy, F::Xbox, None), (i18n::t!("Not verified"), None));
                // These are separate dimensions: a physically observed pad can
                // have disabled translation, and an enabled policy can lack one.
                assert_eq!(C::from_count(Some(2)), C::Connected(2));
                assert_eq!(C::from_count(Some(0)), C::Disconnected);
            }
            assert_eq!(property_family_state_reason(PropertyInputPolicy::DisabledForGame, F::PlayStation, None),
                (i18n::t!("Disabled"), Some(i18n::t!("Per-game"))));
            assert_eq!(property_family_state_reason(PropertyInputPolicy::Unknown, F::Xbox, Some(&globals)),
                (i18n::t!("Not verified"), None));
            assert_eq!(C::from_count(None), C::Unknown);
            assert_ne!(C::Unknown.label(), C::Disconnected.label());
            assert_eq!(C::Connected(2).label(), format!("{} (2)", i18n::t!("Connected")));
        }

        #[test]
        fn w39_c50_game_choice_does_not_fabricate_device_or_global_override_state() {
            use client::{ControllerFamily as F, FamilyToggles};
            let globals = FamilyToggles { xbox: false, playstation: true, switch_pro: false, generic: false };
            for requested in [0, 1] {
                let policy = PropertyInputPolicy::from_raw(Some(requested));
                let projection = property_family_readout_policy(policy);
                assert_eq!(projection, PropertyInputPolicy::Inherited);
                assert_eq!(projection.family_enabled(F::Xbox, Some(&globals)), Some(false));
                assert_eq!(projection.family_enabled(F::PlayStation, Some(&globals)), Some(true));
                assert_eq!(projection.family_enabled(F::PlayStation, None), None);
                assert_eq!(policy, if requested == 0 {
                    PropertyInputPolicy::Inherited
                } else {
                    PropertyInputPolicy::EnabledForGame
                });
            }
            let off = property_family_readout_policy(PropertyInputPolicy::from_raw(Some(2)));
            assert_eq!(off, PropertyInputPolicy::DisabledForGame);
            assert_eq!(off.family_enabled(F::PlayStation, Some(&globals)), Some(false));
            let unknown = property_family_readout_policy(PropertyInputPolicy::Unknown);
            assert_eq!(unknown.family_enabled(F::Xbox, Some(&globals)), None);
        }
    }
}

#[path = "controller_calibration_paint.rs"]
pub(crate) mod controller_calibration_paint;
use controller_calibration_paint::controller_deep_bridge::{
    self, CalibrationPage, ConfiguratorPage, DeepPage, PageReadback, PanelLabels, PanelRows,
    ReadbackRow, ReadbackScope, ReadbackValue, SavedConfiguration, SavedConfigurationKey,
    SavedSelectionKind, SavedSummaryFacts, SavedSummaryLabels, RuntimeSummaryLabels,
};
const MAX_VISIBLE_PADS: usize = 4;
const CALIBRATION_READBACK: &str = "calibration-readback";
const ROUTE_CFG_SUMMARY: &str = "controller.cfg.summary";
const ROUTE_CAL_LEFT_INPUTS: &str = "controller.cal.linputs";
const ROUTE_CAL_RIGHT_INPUTS: &str = "controller.cal.rinputs";

pub(crate) use controller_calibration_paint::controller_deep_bridge::{
    RuntimeActionFacts, RuntimeLayoutFacts,
};

/// One current editor visit and its exact saved document identity. Login
/// generations and the chosen install copy are not inferred by the painter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedLayoutOrigin {
    pub owner: model::SteamId,
    pub app: AppId,
    pub visit: u64,
    pub actor_login: u64,
    pub login: u64,
    pub preferences: u64,
    pub revision: u64,
    pub root: std::path::PathBuf,
    pub selected_copy: Option<std::path::PathBuf>,
    pub choice: client::BindingChoice,
    pub digest: String,
}

impl SavedLayoutOrigin {
    fn scope(&self) -> ReadbackScope {
        ReadbackScope::Configuration {
            owner: self.owner, app: self.app, visit: self.visit, revision: self.revision,
        }
    }
}

pub(crate) struct ControllerSavedLayout {
    pub current: SavedLayoutOrigin,
    pub source: SavedLayoutOrigin,
    pub document: std::sync::Arc<client::LayoutDocument>,
    pub runtime: Option<RuntimeLayoutFacts>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SelectedStickCalibration {
    SavedDeviceKey([f32; 2]),
    InheritedGlobal([f32; 2]),
    SharedModel,
    Unknown,
}

impl SelectedStickCalibration {
    fn fractions(self) -> Option<[f32; 2]> {
        match self {
            Self::SavedDeviceKey(values) | Self::InheritedGlobal(values) => Some(values),
            Self::SharedModel | Self::Unknown => None,
        }
    }

    fn label(self, chinese: bool) -> &'static str {
        match (self, chinese) {
            (Self::SavedDeviceKey(_), false) => "Saved for device key",
            (Self::SavedDeviceKey(_), true) => "已保存的设备键设置",
            (Self::InheritedGlobal(_), false) => "Inherited global settings",
            (Self::InheritedGlobal(_), true) => "继承全局设置",
            (Self::SharedModel, false) => "Shared model; individual setting unknown",
            (Self::SharedModel, true) => "型号共享，无法确认单台设置",
            (Self::Unknown, _) => t!("Unavailable"),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ControllerAxesReadback {
    pub owner: model::SteamId,
    pub app: AppId,
    pub visit: u64,
    pub instance: u32,
    pub observation: u64,
    /// Screen coordinates, not calibrated virtual output and not game response.
    pub left: Option<(f32, f32)>,
    pub right: Option<(f32, f32)>,
    /// None is reserved for unscoped/global readback, never unknown device settings.
    pub calibration: Option<SelectedStickCalibration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerInputPreference {
    FollowDefault,
    Enabled,
    Disabled,
    Unknown,
    // The legacy fixture values above describe only a choice. These also carry
    // the effective launch policy from the same verified settings snapshot.
    CurrentDefault(bool),
    CurrentEnabled(bool),
}

impl ControllerInputPreference {
    pub(crate) fn from_readback(ready: bool, configured: u8, observed: u8,
        families: &client::FamilyToggles) -> Self {
        if !ready || configured != observed { return Self::Unknown; }
        match observed {
            0 => Self::CurrentDefault(client::resolve_steam_input(0, families).enabled),
            1 => Self::CurrentEnabled(client::resolve_steam_input(1, families).enabled),
            2 => Self::Disabled,
            _ => Self::Unknown,
        }
    }

    fn row_labels(self) -> (String, String) {
        let preference = match self {
            Self::FollowDefault | Self::CurrentDefault(_) => t!("Use global setting"),
            Self::Enabled | Self::CurrentEnabled(_) => t!("Enabled"),
            Self::Disabled => t!("Disabled"),
            Self::Unknown => t!("Unknown"),
        };
        let effective = match self {
            Self::CurrentDefault(true) | Self::CurrentEnabled(true) => t!("Enabled"),
            Self::CurrentDefault(false) | Self::CurrentEnabled(false) | Self::Disabled => t!("Disabled"),
            _ => t!("Unknown"),
        };
        (format!("{}: {preference}", t!("Per-game")), format!("{}: {effective}", t!("Current")))
    }

    pub(crate) fn from_override(value: u8) -> Self {
        match value {
            0 => Self::FollowDefault,
            1 => Self::Enabled,
            2 => Self::Disabled,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
pub(crate) enum ControllerAxisField { StickGain, StickInvert, PadGain, PadInvert }
impl ControllerAxisField {
    pub(crate) const ALL:[Self;4]=[Self::PadGain,Self::PadInvert,Self::StickGain,Self::StickInvert];
    pub(crate) fn title(self)->&'static str{match self{
        Self::StickGain=>t!("Right stick sensitivity"),Self::StickInvert=>t!("Right stick invert Y"),
        Self::PadGain=>t!("Right trackpad sensitivity"),Self::PadInvert=>t!("Right trackpad invert Y"),
    }}
    pub(crate) fn is_gain(self)->bool{matches!(self,Self::StickGain|Self::PadGain)}
    pub(crate) fn is_pad(self)->bool{matches!(self,Self::PadGain|Self::PadInvert)}
    pub(crate) fn gain(self,value:client::pads::ScopedAxisTuning)->u16{
        if self==Self::StickGain{value.right_stick_gain_pct}else{value.right_pad_gain_pct}
    }
    pub(crate) fn inverted(self,value:client::pads::ScopedAxisTuning)->bool{
        if self==Self::StickInvert{value.right_stick_invert_y}else{value.right_pad_invert_y}
    }
    fn saved(self,value:client::pads::ScopedAxisTuning)->u16{
        if self.is_gain(){self.gain(value)}else{u16::from(self.inverted(value))}
    }
}

#[derive(Clone,Copy)]
pub(crate) struct ControllerQuickAxes {
    pub tuning:Option<client::pads::ScopedAxisTuning>,
    pub proof:Option<Id>,
    pub reason:&'static str,
    pub pad_supported:bool,
}
impl ControllerQuickAxes {
    pub(crate) fn blocked(reason:&'static str)->Self{
        Self{tuning:None,proof:None,reason,pad_supported:false}
    }
    pub(crate) fn value(self,field:ControllerAxisField)->Option<client::pads::ScopedAxisTuning>{
        self.proof?;
        self.tuning.filter(|t|t.valid() && (!field.is_pad()||self.pad_supported))
    }
    pub(crate) fn reason(self,field:ControllerAxisField)->&'static str{
        if self.tuning.is_some()&&field.is_pad()&&!self.pad_supported{
            t!("Layout only: this controller does not expose a verified left/right trackpad pair.")
        }else{self.reason}
    }
}

pub(crate) struct ActionSetPill {
    /// None is a real source label without a qualified selection route.
    pub proof: Option<Id>,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RearBindingOrigin {
    Initial,
    ReadUnavailable,
    ScopeUnavailable,
    SourcePreview,
    SavedUnverified,
    EndpointProven,
}
impl RearBindingOrigin {
    fn label(self)->&'static str {
        match self {
            Self::Initial=>t!("Not saved"),
            Self::ReadUnavailable=>t!("Readback unavailable"),
            Self::ScopeUnavailable=>t!("Source layout unavailable"),
            Self::SourcePreview=>t!("Preview only. No settings will be written."),
            Self::SavedUnverified | Self::EndpointProven=>t!("Saved layout. Runtime bindings not verified."),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OdinMotionOverview {
    /// Managed reader status, not an SDL edit credential or calibration.
    pub status: &'static str,
    pub reason: &'static str,
    /// Current managed title/reader scoped navigation only.
    pub settings: Option<Id>,
}

pub(crate) struct ControllerQuickSummary {
    pub extended_buttons_enabled: bool,
    pub rear_origin: RearBindingOrigin,
    pub rear_scope_proof: Option<Id>,
    /// Exact producer evidence that no rear input is exposed on this selected
    /// device. Unknown or partial capabilities are not absence.
    pub rear_input_missing: bool,
    pub rear_bindings: [String; 4],
    pub r5_subcommand: Option<String>,
    pub r5_sub_proof: Option<Id>,
    pub action_set_reason: Option<&'static str>,
    pub gyro_mode: String,
    pub gyro_note: Option<&'static str>,
    /// Current same-frame scoped edit/explicit selection qualification, not a
    /// live sample or calibration receipt.
    pub gyro_proof: Option<Id>,
    /// Authorizes only the handheld motion preview, never a pad mapping.
    pub odin_test: Option<Id>,
    pub odin_overview: Option<OdinMotionOverview>,
    pub action_sets: Vec<ActionSetPill>,
    pub active_action_set: Option<usize>,
    pub saved_layout: Option<ControllerSavedLayout>,
    pub axes: Option<ControllerQuickAxes>,
}

impl ControllerQuickSummary {
    // A truthfully shown source is not permission to author its values.
    pub(crate) fn rear_bindings_editable(&self) -> bool {
        self.extended_buttons_enabled && self.rear_scope_proof.is_some() && !self.rear_input_missing
            && matches!(self.rear_origin, RearBindingOrigin::Initial
                | RearBindingOrigin::SavedUnverified | RearBindingOrigin::EndpointProven)
    }

    pub(crate) fn extended_toggle_available(&self) -> bool {
        !matches!(self.rear_origin, RearBindingOrigin::ReadUnavailable | RearBindingOrigin::SourcePreview)
    }
}

pub(crate) const OVERVIEW_PADDLES: [&str; 4] = ["L4", "R4", "L5", "R5"];

pub(crate) struct ControllerOverviewModel<'a> {
    pub app_id: AppId,
    pub game_title: &'a str,
    /// These are preferences, not evidence a physical device is connected.
    pub steam_input_preference: ControllerInputPreference,
    pub virtual_target_label: Option<&'a str>,
    pub virtual_face_label: Option<&'a str>,
    pub virtual_target_hint: Option<&'a str>,
    pub device_preset_label: Option<&'a str>,
    /// Current snapshot obtained by the host's existing controller observer.
    /// Pass None during initialization or when the host cannot attest freshness.
    pub observed: Option<&'a DetectionSnapshot>,
    pub layout_name: &'a str,
    pub can_edit: bool,
    pub can_view: bool,
    pub can_open_input: bool,
    pub can_open_calibration: bool,
    pub rumble_enabled: bool,
    pub quick: Option<ControllerQuickSummary>,
}

/// The same selected-device proof drives the menu entry and its description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum OverviewDeviceGear {
    Settings(Id),
    ReadOnly(Id),
}

impl OverviewDeviceGear {
    pub(in crate::bigpicture) fn proof(self) -> Id {
        match self { Self::Settings(id) | Self::ReadOnly(id) => id }
    }
}

fn overview_device_note(gear: Option<OverviewDeviceGear>, can_view: bool, can_edit: bool) -> Option<&'static str> {
    use OverviewDeviceGear::*;
    match (gear, can_view, can_edit) {
        (Some(Settings(_)), _, _) => Some(t!("Controller-specific changes are available through the gear icon menu above.")),
        (Some(ReadOnly(_)), _, _) => Some(t!("Use the gear to view calibration. Device settings can't be changed here.")),
        (None, true, true) => Some(t!("Use View Layout to inspect the bindings or Edit Layout to open the editor.")),
        (None, true, false) => Some(t!("Use View Layout to inspect the current bindings.")),
        (None, false, true) => Some(t!("Edit Layout opens this game's layout editor. Device options depend on the selected controller.")),
        (None, false, false) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerOverviewAction {
    OpenControllerSettings,
    OpenOdinGameSettings(Id),
    OpenControllerDeviceGear(Option<Id>),
    OpenCalibrationReadback,
    OpenSteamInput,
    OpenDevicePreferences,
    CycleVirtualTarget,
    CycleFaceLayout,
    ChooseLayout,
    EditLayout,
    ViewLayout,
    OpenOverviewHelp,
    // Some is a current document-bound review proof; None is catalog navigation only.
    SelectActionSet(Option<Id>),
    ToggleExtendedButtons(bool), // expected saved value
    OpenPaddle(usize, PaddleSource),
    OpenOverviewGyro(Id),
    OpenOdinMotionTest(Id),
    ReviewAxis { field:ControllerAxisField, proof:Id, proposed:Option<u16> },
}

/// Which actual overview cell opened the existing rear-button editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaddleSource { Binding, Gear, Commands, Subcommand }

impl PaddleSource {
    pub(crate) fn opener(self, app: AppId, slot: usize) -> Option<Id> {
        match self {
            Self::Binding if slot < 4 => Some(overview_paddle_id(app, slot, false)),
            Self::Gear if slot < 4 => Some(overview_paddle_id(app, slot, true)),
            // Commands is the gear of the independent sub-command row.
            Self::Commands if slot == 3 => Some(overview_r5_commands_id(app)),
            Self::Subcommand if slot == 3 => Some(overview_r5_subcommand_id(app)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    NotObserved,
    NoDevices,
    Detected(usize),
}

fn observation(snapshot: Option<&DetectionSnapshot>) -> Observation {
    match snapshot.filter(|snapshot| !snapshot.backend.trim().is_empty()) {
        None => Observation::NotObserved,
        Some(snapshot) if snapshot.controllers.is_empty() => Observation::NoDevices,
        Some(snapshot) => Observation::Detected(snapshot.controllers.len()),
    }
}

fn has_input(pad: &DetectedController) -> bool {
    matches!(pad.backend, "SDL3" | "XInput" | "evdev" | "js")
}

fn device_glyph_family(pad: &DetectedController) -> Option<GlyphFamily> {
    if !has_input(pad) {
        return None;
    }
    match pad.family {
        ControllerFamily::Xbox => Some(GlyphFamily::Xbox),
        ControllerFamily::PlayStation => Some(GlyphFamily::PlayStation),
        ControllerFamily::SwitchPro => Some(GlyphFamily::Nintendo),
        // Neither a virtual target nor an unverified name becomes a glyph
        // family. Odin may expose a Valve VID/PID, so corroborate the name.
        ControllerFamily::Generic
            if pad.vendor_id == 0x28de
                && pad.product_id == 0x1205
                && pad.name.to_ascii_lowercase().contains("steam deck") =>
        {
            Some(GlyphFamily::SteamDeck)
        }
        ControllerFamily::Generic => None,
    }
}

fn safe_device_label(pad: &DetectedController) -> String {
    let label = pad
        .name
        .chars()
        .filter(|c| !matches!(
            c,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
        ))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let label = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect::<String>();
    if label.is_empty() {
        t!("Controller").to_owned()
    } else {
        label.trim_end().to_owned()
    }
}


/* Device labels are presentation only. Backend ids are never printed. */
pub(in crate::bigpicture) fn roster_device_labels(snapshot: &DetectionSnapshot) -> Vec<String> {
    let pads = &snapshot.controllers;
    let names: Vec<_> = pads.iter().map(safe_device_label).collect();
    let keys: Vec<_> = pads.iter().map(|pad| (pad.backend, pad.id.as_str(), pad.slot.map(|s| s as usize))).collect();
    disambiguate_device_labels(&names, &keys)
}

fn disambiguate_device_labels(names: &[String], keys: &[(&str, &str, Option<usize>)]) -> Vec<String> {
    fn prefix_duplicates(
        labels: &mut [String],
        keys: &[(&str, &str, Option<usize>)],
        bracketed: bool,
    ) -> bool {
        let mut groups = std::collections::BTreeMap::<String, Vec<usize>>::new();
        for (index, label) in labels.iter().enumerate() {
            groups.entry(label.clone()).or_default().push(index);
        }
        let mut changed = false;
        for indices in groups.values_mut().filter(|indices| indices.len() > 1) {
            let slots: Option<std::collections::BTreeSet<_>> =
                indices.iter().map(|&index| keys[index].2).collect();
            let all_slots = slots.is_some_and(|slots| slots.len() == indices.len());
            // Preserve visible player slots when known and distinct. Otherwise
            // derive local ordinals from this same inventory, not list order.
            indices.sort_by_key(|&index| keys[index]);
            for (ordinal, &index) in indices.iter().enumerate() {
                let number = if all_slots { keys[index].2.unwrap() + 1 } else { ordinal + 1 };
                // Put the discriminator before the possibly very long name.
                labels[index] = if bracketed {
                    format!("[{number}] {}", labels[index])
                } else {
                    format!("#{number} {}", labels[index])
                };
            }
            changed = true;
        }
        changed
    }

    let mut labels = names.to_vec();
    if prefix_duplicates(&mut labels, keys, false) {
        while prefix_duplicates(&mut labels, keys, true) {}
    }
    labels
}

pub(in crate::bigpicture) fn device_title_galley(
    p: &egui::Painter, label: &str, font: egui::FontId, ink: egui::Color32, width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, ink, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}


#[cfg(test)]
#[test]
fn w52_device_badges_use_slots_or_stable_private_key_order_without_showing_keys() {
    let names = vec!["Twin".to_owned(), "Twin".to_owned(), "Other".to_owned()];
    let ids = [
        ("SDL3", "private-endpoint-b", Some(0)),
        ("SDL3", "private-endpoint-a", Some(1)),
        ("SDL3", "private-endpoint-c", None),
    ];
    assert_eq!(disambiguate_device_labels(&names, &ids), ["#1 Twin", "#2 Twin", "Other"]);
    let unknown = [("SDL3", "private-endpoint-b", None), ("SDL3", "private-endpoint-a", None), ids[2]];
    let labels = disambiguate_device_labels(&names, &unknown);
    assert_eq!(labels, ["#2 Twin", "#1 Twin", "Other"]);
    let reordered = disambiguate_device_labels(&names, &[unknown[1], unknown[0], unknown[2]]);
    assert_eq!(reordered, ["#1 Twin", "#2 Twin", "Other"]);
    assert!(labels.iter().all(|label| !label.contains("private") && !label.contains("SDL3")));
    let duplicate_slot = [ids[0], ("SDL3", "private-endpoint-a", Some(0)), ids[2]];
    assert_eq!(disambiguate_device_labels(&names, &duplicate_slot), labels);

    // Three-name collision: A/B share "Twin", C is literally "#1 Twin".
    let triple = vec!["Twin".to_owned(), "Twin".to_owned(), "#1 Twin".to_owned()];
    let slotted = [
        ("SDL3", "private-endpoint-a", Some(0)),
        ("SDL3", "private-endpoint-b", Some(1)),
        ("SDL3", "private-endpoint-c", Some(2)),
    ];
    let slotted_labels = disambiguate_device_labels(&triple, &slotted);
    assert_eq!(slotted_labels, ["[1] #1 Twin", "#2 Twin", "[3] #1 Twin"]);
    assert_eq!(slotted_labels.iter().collect::<std::collections::BTreeSet<_>>().len(), 3);
    assert!(slotted_labels.iter().all(|label| !label.contains("private") && !label.contains("SDL3")));

    // Slot swap moves the collision from A to B while keeping all three labels unique.
    let swapped_slots = [
        ("SDL3", "private-endpoint-a", Some(1)),
        ("SDL3", "private-endpoint-b", Some(0)),
        ("SDL3", "private-endpoint-c", Some(2)),
    ];
    assert_eq!(disambiguate_device_labels(&triple, &swapped_slots), ["#2 Twin", "[1] #1 Twin", "[3] #1 Twin"]);

    // List-order permutation preserves each device's exact final label.
    assert_eq!(
        disambiguate_device_labels(
            &[triple[2].clone(), triple[1].clone(), triple[0].clone()],
            &[swapped_slots[2], swapped_slots[1], swapped_slots[0]],
        ),
        ["[3] #1 Twin", "[1] #1 Twin", "#2 Twin"]
    );

    // Unknown-slot fallback on three-name collision uses stable private-key order.
    let triple_unknown = [
        ("SDL3", "private-endpoint-b", None),
        ("SDL3", "private-endpoint-a", None),
        ("SDL3", "private-endpoint-c", None),
    ];
    let unknown_triple = disambiguate_device_labels(&triple, &triple_unknown);
    assert_eq!(unknown_triple, ["#2 Twin", "[1] #1 Twin", "[2] #1 Twin"]);
    assert_eq!(
        disambiguate_device_labels(
            &[triple[2].clone(), triple[0].clone(), triple[1].clone()],
            &[triple_unknown[2], triple_unknown[0], triple_unknown[1]],
        ),
        ["[2] #1 Twin", "#2 Twin", "[1] #1 Twin"]
    );
    assert!(unknown_triple.iter().all(|label| !label.contains("private") && !label.contains("SDL3")));

    // Duplicate-slot collision on final label falls back to private-key order.
    let triple_dup_slot = [
        ("SDL3", "private-endpoint-a", Some(0)),
        ("SDL3", "private-endpoint-b", Some(1)),
        ("SDL3", "private-endpoint-c", Some(0)),
    ];
    assert_eq!(disambiguate_device_labels(&triple, &triple_dup_slot), ["[1] #1 Twin", "#2 Twin", "[2] #1 Twin"]);

    // Chained prefix collision: a fourth device literally matches "[1] #1 Twin".
    let chained = vec![
        "Twin".to_owned(),
        "Twin".to_owned(),
        "#1 Twin".to_owned(),
        "[1] #1 Twin".to_owned(),
    ];
    let chained_slots = [
        ("SDL3", "private-endpoint-a", Some(0)),
        ("SDL3", "private-endpoint-b", Some(1)),
        ("SDL3", "private-endpoint-c", Some(2)),
        ("SDL3", "private-endpoint-d", Some(3)),
    ];
    let chained_labels = disambiguate_device_labels(&chained, &chained_slots);
    assert_eq!(chained_labels, ["[1] [1] #1 Twin", "#2 Twin", "[3] #1 Twin", "[4] [1] #1 Twin"]);
    assert_eq!(chained_labels.iter().collect::<std::collections::BTreeSet<_>>().len(), 4);
    assert!(chained_labels.iter().all(|label| !label.contains("private") && !label.contains("SDL3")));
    assert_eq!(
        disambiguate_device_labels(
            &[chained[3].clone(), chained[2].clone(), chained[1].clone(), chained[0].clone()],
            &[chained_slots[3], chained_slots[2], chained_slots[1], chained_slots[0]],
        ),
        ["[4] [1] #1 Twin", "[3] #1 Twin", "#2 Twin", "[1] [1] #1 Twin"]
    );

    let chained_unknown = [
        ("SDL3", "private-endpoint-a", None),
        ("SDL3", "private-endpoint-b", None),
        ("SDL3", "private-endpoint-c", None),
        ("SDL3", "private-endpoint-d", None),
    ];
    let chained_unknown_labels = disambiguate_device_labels(&chained, &chained_unknown);
    assert_eq!(chained_unknown_labels, ["[1] [1] #1 Twin", "#2 Twin", "[2] #1 Twin", "[2] [1] #1 Twin"]);
    assert_eq!(chained_unknown_labels.iter().collect::<std::collections::BTreeSet<_>>().len(), 4);

    // End-to-end roster_device_labels cleans bidi/control characters before disambiguation.
    let make_pad = |id: &str, name: &str, slot: Option<usize>| DetectedController {
        id: id.into(),
        name: name.into(),
        family: ControllerFamily::Xbox,
        vendor_id: 0,
        product_id: 0,
        connection: client::ConnectionKind::Unknown,
        slot,
        battery_percent: None,
        backend: "SDL3",
        has_rumble: false,
        has_gyro: false,
        live: client::LiveInput::default(),
    };
    let dirty_snapshot = DetectionSnapshot {
        backend: "SDL3",
        controllers: vec![
            make_pad("private-a", "Twin", Some(0)),
            make_pad("private-b", "  Twin\t", Some(1)),
            make_pad("private-c", "\u{202e}#1   Twin\n", Some(2)),
        ],
        note: None,
    };
    assert_eq!(roster_device_labels(&dirty_snapshot), ["[1] #1 Twin", "#2 Twin", "[3] #1 Twin"]);
}

#[cfg(test)]
#[test]
fn w52_device_long_labels_wrap_at_150_percent_without_losing_discriminator() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let label = "#2 LangerContr\u{00f4}leurSansEspace\u{2013}mandat\u{00e9}\u{2013}\u{041a}\u{043e}\u{043d}\u{0442}\u{0440}\u{043e}\u{043b}\u{043b}\u{0435}\u{0440}UltraLongEdition";
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let width = 150.0;
        let galley = device_title_galley(ui.painter(), label, egui::FontId::proportional(16.0 * 1.5),
            egui::Color32::WHITE, width);
        assert!(galley.rows.len() > 2);
        assert!(!galley.elided);
        assert_eq!(galley.text(), label);
        assert!(galley.size().x <= width + 1.0);
        assert!(galley.size().y + 14.0 * 1.5 > 64.0 * 1.5);
    });
    textures.finish(&mut out);

    // Simplified Chinese and Russian colliding long names at 100% and 150% with real glyphs:
    // verify discriminator prefixes stay visible at the start of wrapped rows, overview paints
    // all three distinct labels without elision, and every focus action still carries its
    // original endpoint.
    let make_pad = |id: &str, name: String, slot: Option<usize>| DetectedController {
        id: id.into(),
        name,
        family: ControllerFamily::Xbox,
        vendor_id: 0,
        product_id: 0,
        connection: client::ConnectionKind::Unknown,
        slot,
        battery_percent: None,
        backend: "SDL3",
        has_rumble: false,
        has_gyro: false,
        live: client::LiveInput::default(),
    };
    let zh_base = "\u{84dd}\u{7259}\u{65e0}\u{7ebf}\u{6e38}\u{620f}\u{624b}\u{67c4}\u{4e13}\u{4e1a}\u{5b9a}\u{5236}\u{65d7}\u{8230}\u{8054}\u{673a}\u{7248}\u{63a7}\u{5236}\u{5668}\u{8d85}\u{957f}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}\u{6a21}\u{578b}\u{7248}\u{672c}";
    let ru_base = "\u{0411}\u{0435}\u{0441}\u{043f}\u{0440}\u{043e}\u{0432}\u{043e}\u{0434}\u{043d}\u{043e}\u{0439}\u{041a}\u{043e}\u{043d}\u{0442}\u{0440}\u{043e}\u{043b}\u{043b}\u{0435}\u{0440}\u{041f}\u{0440}\u{043e}\u{0444}\u{0435}\u{0441}\u{0441}\u{0438}\u{043e}\u{043d}\u{0430}\u{043b}\u{044c}\u{043d}\u{0430}\u{044f}\u{0412}\u{0435}\u{0440}\u{0441}\u{0438}\u{044f}\u{0414}\u{043b}\u{0438}\u{043d}\u{043d}\u{043e}\u{0435}\u{0418}\u{043c}\u{044f}";
    let expected_prefixes = ["[1] #1 ", "#2 ", "[3] #1 "];

    for (tag, base) in [("zh", zh_base), ("ru", ru_base)] {
        let snapshot = DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![
                make_pad(&format!("{tag}-endpoint-a"), base.to_owned(), Some(0)),
                make_pad(&format!("{tag}-endpoint-b"), base.to_owned(), Some(1)),
                make_pad(&format!("{tag}-endpoint-c"), format!("#1 {base}"), Some(2)),
            ],
            note: None,
        };
        let labels = roster_device_labels(&snapshot);
        assert_eq!(labels.len(), 3);
        assert_eq!(labels.iter().collect::<std::collections::BTreeSet<_>>().len(), 3);
        assert_eq!(
            labels,
            vec![
                format!("[1] #1 {base}"),
                format!("#2 {base}"),
                format!("[3] #1 {base}"),
            ]
        );
        assert!(labels.iter().all(|l| !l.contains("endpoint") && !l.contains("SDL3")));

        for scale in [1.0_f32, 1.5_f32] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0 * scale, 1200.0 * scale));
            let row_w = 180.0 * scale;
            let mut focus = Focus::default();

            for target_index in 0..snapshot.controllers.len() {
                let target_id = Id::new((tag, scale.to_bits(), snapshot.controllers[target_index].id.as_str()));
                focus.current = Some(target_id);
                let mut activated_endpoint: Option<(&'static str, String)> = None;
                let mut row_rects = Vec::with_capacity(snapshot.controllers.len());
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    focus.begin(ui, None, true);
                    let mut y = 12.0 * scale;
                    for (idx, (pad, label)) in snapshot.controllers.iter().zip(labels.iter()).enumerate() {
                        let galley = device_title_galley(
                            ui.painter(),
                            label,
                            w::font(16.0 * scale),
                            egui::Color32::WHITE,
                            row_w,
                        );
                        assert!(galley.rows.len() > 1, "{tag}@{scale} row {idx} should wrap");
                        assert!(!galley.elided, "{tag}@{scale} row {idx} must not elide");
                        assert_eq!(galley.text(), label.as_str());
                        assert!(galley.size().x <= row_w + 1.0);
                        assert!(
                            galley.rows.iter().any(|r| !r.visuals.glyph_vertex_range.is_empty()),
                            "{tag}@{scale} row {idx} must shape real glyphs"
                        );
                        let first_row: String =
                            galley.rows[0].row.glyphs.iter().map(|g| g.chr).collect();
                        assert!(
                            first_row.starts_with(expected_prefixes[idx]),
                            "{tag}@{scale} row {idx} first line {first_row:?} lost prefix {:?}",
                            expected_prefixes[idx]
                        );
                        let row_h = (galley.size().y + 14.0 * scale).max(paint::MIN_HIT_TARGET_PX);
                        let rect = Rect::from_min_size(pos2(12.0 * scale, y), vec2(row_w, row_h));
                        let row_id = Id::new((tag, scale.to_bits(), pad.id.as_str()));
                        let hit = focus.item(ui, row_id, rect, view, Place::Page);
                        if hit.activated {
                            activated_endpoint = Some((pad.backend, pad.id.clone()));
                        }
                        row_rects.push(rect);
                        y = rect.bottom() + 6.0 * scale;
                    }
                });
                textures.finish(&mut out);
                assert_eq!(
                    activated_endpoint,
                    Some((
                        snapshot.controllers[target_index].backend,
                        snapshot.controllers[target_index].id.clone(),
                    )),
                    "{tag}@{scale} focus action {target_index} must carry its original endpoint"
                );
                for pair in row_rects.windows(2) {
                    assert!(pair[0].bottom() <= pair[1].top(), "{tag}@{scale} wrapped rows overlapped");
                }
            }

            // Overview production surface renders all three disambiguated labels without elision.
            let overview_view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0 * scale, 1200.0 * scale));
            let model = ControllerOverviewModel {
                app_id: 42,
                game_title: "Synthetic game",
                steam_input_preference: ControllerInputPreference::Enabled,
                virtual_target_label: None,
                virtual_face_label: None,
                virtual_target_hint: None,
                device_preset_label: None,
                observed: Some(&snapshot),
                layout_name: "Fixture layout",
                can_edit: false,
                can_view: false,
                can_open_input: false,
                can_open_calibration: false,
                rumble_enabled: false,
                quick: None,
            };
            let mut overview_focus = Focus::default();
            let mut overview_out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(overview_view), ..Default::default() },
                |ui| {
                    overview_focus.begin(ui, None, false);
                    draw_controller_overview(ui, &mut overview_focus, overview_view, 0.0, scale, &model);
                },
            );
            textures.finish(&mut overview_out);
            let rendered: Vec<_> = overview_out
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.galley.elided)),
                    _ => None,
                })
                .collect();
            for expected in &labels {
                assert!(
                    rendered.iter().any(|(text, elided)| text == expected && !*elided),
                    "{tag}@{scale} overview missing unelided label {expected:?}"
                );
            }
        }
    }
}

pub(crate) fn settings_id(app_id: AppId) -> Id {
    Id::unique(("bp-game-controller-settings", app_id))
}

pub(crate) fn global_controller_settings_id(app_id:AppId)->Id { quick_id(app_id,"rumble") }

fn quick_id(app_id: AppId, key: &'static str) -> Id {
    Id::unique(("bp-controller-quick", app_id, key))
}

pub(crate) fn overview_help_id(app_id: AppId) -> Id {
    quick_id(app_id, "help")
}

pub(crate) fn overview_gyro_id(app_id: AppId) -> Id {
    quick_id(app_id, "gyro")
}

pub(crate) fn odin_test_id(app_id: AppId) -> Id {
    quick_id(app_id, "odin-motion-test")
}

pub(crate) fn odin_game_settings_id(app_id: AppId) -> Id {
    quick_id(app_id, "odin-game-motion-settings")
}

pub(crate) fn overview_axis_id(app_id:AppId,field:ControllerAxisField)->Id{
    quick_id(app_id,"axis").with(field)
}

#[test]
fn w34_axis_gain_geometry_and_proof_retire_old_draft() {
    use client::pads::ScopedAxisTuning;
    for s in [1.0,1.42,1.5] {
        let row=overview_paint::overview_axis_row(40.0,380.0,200.0,s,true);
        let rail=primitives::compute_sp_slider_geometry(row.control,0.0,s).track;
        for value in [25,100,137,200] {
            let x=rail.left()+rail.width()*(f32::from(value)-25.0)/175.0;
            assert_eq!(gain_at(row.control,x,s),value);
        }
        let proof=Id::new("synthetic-axis-owner");
        let scale=s.to_bits();
        let draft=AxisDraft{proof,value:137,frame:4,card:row.card,scale,contact:Some(AxisContact::Mouse)};
        assert!(draft.continuous(proof,5,row.card,scale));
        assert!(!draft.continuous(Id::new("new-endpoint"),5,row.card,scale));
        assert!(!draft.continuous(proof,6,row.card,scale));
        assert!(!draft.continuous(proof,5,row.card.translate(vec2(0.0,1.0)),scale));
        assert!(!draft.continuous(proof,5,row.card,1.25_f32.to_bits()));
        let axes=ControllerQuickAxes{tuning:Some(ScopedAxisTuning::default()),proof:Some(proof),
            reason:"Saved",pad_supported:false};
        assert!(axes.value(ControllerAxisField::StickGain).is_some());
        assert!(axes.value(ControllerAxisField::PadGain).is_none());
        let total=overview_paint::overview_axes_height(s);
        assert!((total-4.0*(row.card.height()+6.0*s)).abs()<0.01);
    }
}
pub(crate) fn overview_action_set_id(app_id: AppId, proof: Option<Id>) -> Id {
    quick_id(app_id, "action-set-pill").with(proof)
}

pub(crate) fn overview_extended_buttons_id(app_id: AppId) -> Id {
    quick_id(app_id, "extended-buttons")
}

pub(crate) fn overview_r5_subcommand_id(app_id: AppId) -> Id {
    quick_id(app_id, "r5-subcommand")
}

pub(crate) fn overview_r5_commands_id(app_id: AppId) -> Id {
    quick_id(app_id, "r5-commands")
}

pub(crate) fn overview_paddle_id(app_id: AppId, slot: usize, gear: bool) -> Id {
    quick_id(app_id, "rear").with((slot, gear))
}

#[cfg(test)]
pub(crate) fn calibration_entry_id(app_id: AppId) -> Id {
    quick_id(app_id, CALIBRATION_READBACK)
}

pub(crate) fn calibration_back_id(app_id: AppId) -> Id {
    Id::unique(("bp-controller-calibration-back", app_id))
}

pub(crate) fn choose_layout_id(app_id: AppId) -> Id {
    Id::unique(("layout-open", app_id))
}

pub(crate) fn edit_layout_id(app_id: AppId) -> Id {
    Id::unique(("bp-edit-controller-layout", app_id))
}

pub(crate) fn view_layout_id(app_id: AppId) -> Id {
    Id::unique(("bp-open-view-layout-only", app_id))
}

pub(crate) fn overview_entry_focus(id: AppId, can_edit: bool, can_view: bool) -> Id {
    if can_view { view_layout_id(id) }
    else if can_edit { choose_layout_id(id) }
    else { settings_id(id) }
}

fn controller_standard_scale_eligible(ui: &Ui) -> bool {
    let ctx = ui.ctx();
    crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx)
        && !ctx.data(|d| {
            d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))
                .unwrap_or(false)
        })
}

fn legacy_controller_frame_scale(ui: &Ui, view: Rect, scale: f32) -> f32 {
    overview_paint::launcher_controller_scale(
        ui.ctx().content_rect(),
        view,
        scale,
        ui.ctx().pixels_per_point(),
        controller_standard_scale_eligible(ui),
    )
}

/// Native host adapter: preserve actual view preference and convert only its
/// explicit Auto evidence to the shared painter's crate-independent input.
pub(in crate::bigpicture) fn controller_scale_for_preference(
    screen: Rect,
    view: Rect,
    scale: f32,
    pixels_per_point: f32,
    standard: bool,
    preference: Option<ViewScalePreference>,
) -> f32 {
    overview_paint::launcher_controller_scale_for_mode(
        screen,
        view,
        scale,
        pixels_per_point,
        standard,
        preference.is_some_and(ViewScalePreference::is_auto),
    )
}

fn controller_overview_frame_scale(
    ui: &Ui,
    view: Rect,
    scale: f32,
    preference: Option<ViewScalePreference>,
) -> f32 {
    let ctx = ui.ctx();
    let ppp = ctx.pixels_per_point();
    // ROOT already publishes the standard-text, high-contrast-off scale for
    // this very pass, independently of Decky's merged view/text percentage.
    // At the measured 1080p reference, an upper cap on the old 1.38
    // page scale cannot produce the calibrated 1.42 overview band.
    if preference.is_some_and(ViewScalePreference::is_auto)
        && controller_standard_scale_eligible(ui)
        && overview_paint::is_reference_overview_viewport(ctx.content_rect(), view, ppp)
        && let Some(root) = super::chrome::root_launcher_geometry_scale(ctx)
        && (root * ppp - overview_paint::STEAMOS_CONTROLLER_DPR).abs() <= 0.002
    {
        return root;
    }
    controller_frame_scale(ui, view, scale, preference)
}

fn controller_frame_scale(
    ui: &Ui,
    view: Rect,
    scale: f32,
    preference: Option<ViewScalePreference>,
) -> f32 {
    let ctx = ui.ctx();
    // A same-frame accessibility scale above 100 is not standard. This hint
    // can only opt out of the cap; the preference, not the hint, decides Auto.
    let standard = controller_standard_scale_eligible(ui)
        && ctx.data(|d| d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct"))
            .is_none_or(|pct| pct == 100));
    controller_scale_for_preference(
        ctx.content_rect(),
        view,
        scale,
        ctx.pixels_per_point(),
        standard,
        preference,
    )
}

fn saved_selection_kind(choice: &client::BindingChoice) -> SavedSelectionKind {
    match choice {
        client::BindingChoice::LocalFile(_) => SavedSelectionKind::LocalFile,
        client::BindingChoice::Custom(_) => SavedSelectionKind::Custom,
        client::BindingChoice::Community(_) => SavedSelectionKind::CachedCommunity,
        client::BindingChoice::Template(client::TemplateChoice::Installed(_)) => {
            SavedSelectionKind::InstalledTemplate
        }
        client::BindingChoice::Auto
        | client::BindingChoice::Workshop(_)
        | client::BindingChoice::Template(client::TemplateChoice::BuiltIn(_)) => {
            SavedSelectionKind::Unresolved
        }
    }
}

fn saved_summary_labels() -> SavedSummaryLabels<'static> {
    SavedSummaryLabels {
        status: t!("Status"),
        saved_only: t!("Saved layout. Runtime bindings not verified."),
        runtime_status: t!("Steam Input"),
        runtime_unverified: t!("Not verified"),
        title: t!("Name"),
        native_action_pairs: t!("Game actions"),
        legacy_mapped_controls: t!("Mappings"),
        unknown: t!("Unknown"),
        missing: t!("Unavailable"),
        stale: t!("Not verified"),
        unsupported: t!("Unsupported"),
    }
}

fn deep_panel_labels(status: &'static str) -> PanelLabels<'static> {
    PanelLabels {
        status,
        empty: t!("None"),
        missing: t!("Unavailable"),
        stale: t!("Not verified"),
        unknown: t!("Unknown"),
        unsupported: t!("Unsupported"),
    }
}

fn observed_capability(has_live_input: bool, supported: bool) -> ReadbackValue<'static> {
    if !has_live_input {
        ReadbackValue::Unknown
    } else if supported {
        ReadbackValue::Observed(t!("Yes"))
    } else {
        ReadbackValue::Unsupported
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_saved_layout_summary_section(
    p: &egui::Painter,
    view: Rect,
    left: f32,
    width: f32,
    rows_top: f32,
    s: f32,
    scope: ReadbackScope,
    choice: &client::BindingChoice,
    document: Option<&client::LayoutDocument>,
) -> f32 {
    let page = DeepPage::from_route_id(ROUTE_CFG_SUMMARY)
        .unwrap_or(DeepPage::Configurator(ConfiguratorPage::Summary));
    let kind = saved_selection_kind(choice);
    let origin = (scope, kind);
    let current = SavedConfigurationKey {
        scope,
        origin: &origin,
        choice,
        kind,
    };
    let evidence = document.map(|document| SavedConfiguration {
        key: SavedConfigurationKey {
            scope,
            origin: &origin,
            choice,
            kind,
        },
        document,
    });
    let summary = controller_deep_bridge::saved_summary(
        page,
        &current,
        evidence.as_ref(),
        |doc| SavedSummaryFacts {
            title: doc.title(),
            native_action_pairs: doc.native_actions().len(),
            legacy_mapped_controls: doc.legacy_map().0.len(),
        },
    );
    let layout = controller_calibration_paint::CalibrationReadbackLayout::for_section(
        view, left, width, rows_top, s,
    );
    layout.paint_saved_summary(p, summary, &saved_summary_labels())
}


fn scoped_saved_layout_rows(
    saved: Option<&ControllerSavedLayout>,
) -> Vec<(&'static str, String)> {
    let labels = SavedSummaryLabels { saved_only: t!("Saved"), ..saved_summary_labels() };
    let Some(saved) = saved else {
        return labels.display_rows(controller_deep_bridge::SavedSummary::Missing);
    };
    let current = &saved.current;
    let source = &saved.source;
    if current.login == 0 || current.digest.is_empty() {
        return labels.display_rows(controller_deep_bridge::SavedSummary::InvalidScope);
    }
    let summary = controller_deep_bridge::saved_summary(
        DeepPage::Configurator(ConfiguratorPage::Summary),
        &SavedConfigurationKey {
            scope: current.scope(), origin: current, choice: &current.choice,
            kind: saved_selection_kind(&current.choice),
        },
        Some(&SavedConfiguration {
            key: SavedConfigurationKey {
                scope: source.scope(), origin: source, choice: &source.choice,
                kind: saved_selection_kind(&source.choice),
            },
            document: saved.document.as_ref(),
        }),
        |doc| SavedSummaryFacts {
            title: doc.title(),
            native_action_pairs: doc.native_actions().len(),
            legacy_mapped_controls: doc.legacy_map().0.len(),
        },
    );
    let names = if i18n::language().code() == "zh-CN" {
        RuntimeSummaryLabels {
            native_set: "原生输入动作集", native_layers: "原生输入动作层",
            legacy_set: "旧接口动作集", legacy_layers: "旧接口动作层",
            virtual_kernel_write: "虚拟手柄内核写入", game_response: "游戏实际响应",
            empty: t!("None"), observed: "已观测",
        }
    } else {
        RuntimeSummaryLabels {
            native_set: t!("Native input action set"), native_layers: t!("Native input action layers"),
            legacy_set: t!("Legacy input action set"), legacy_layers: t!("Legacy input action layers"),
            virtual_kernel_write: t!("Virtual controller kernel write"), game_response: t!("Game response"),
            empty: t!("None"), observed: t!("Observed"),
        }
    };
    labels.display_scoped_rows(summary, &names, saved.runtime.as_ref())
}

fn paint_calibration_deep_section(
    p: &egui::Painter,
    layout: &controller_calibration_paint::CalibrationReadbackLayout,
    route_id: &str,
    current: ReadbackScope,
    verified: Option<(ReadbackScope, &[ReadbackRow<'_>])>,
) -> f32 {
    let page = DeepPage::from_route_id(route_id)
        .unwrap_or(DeepPage::Calibration(CalibrationPage::LeftInputs));
    let snapshot = verified.map(|(scope, rows)| PageReadback { page, scope, rows });
    layout.paint_deep_rows(
        p,
        page,
        current,
        snapshot.as_ref(),
        &deep_panel_labels(t!("Calibration & Deadzones")),
    )
}

fn current_layout_recovery_reason(model: &ControllerOverviewModel<'_>) -> Option<&'static str> {
    let quick = model.quick.as_ref()?;
    // A saved choice is not a successful source read. Use the host's scoped
    // reason only until it has a document or a real action set to present.
    if model.can_edit && quick.saved_layout.is_none() && quick.action_sets.is_empty() {
        quick.action_set_reason
    } else {
        None
    }
}

fn current_layout_labels<'a>(model: &ControllerOverviewModel<'a>) -> (&'a str, &'a str) {
    match current_layout_recovery_reason(model) {
        Some(reason) => (reason, t!("Browse Layouts")),
        None => (t!("Current Layout"), model.layout_name),
    }
}

/// The card and its optional catalog cue are one focus / tap target, so
/// the original catalog back-anchor works for a click on either surface.
fn current_layout_card(
    ui: &Ui, focus: &mut Focus, rect: Rect, catalog_cue: Option<Rect>,
    clip: Rect, model: &ControllerOverviewModel<'_>, s: f32,
) -> (bool, bool) {
    let p = ui.painter().with_clip_rect(rect.intersect(clip));
    let target = catalog_cue.map_or(rect, |cue| rect.union(cue));
    let (caption, name) = current_layout_labels(model);
    let (focused, active) = if model.can_edit {
        let hit = primitives::sp_button(ui, focus, choose_layout_id(model.app_id), target, clip,
            None, "", SpButtonKind::Neutral, None, s);
        if let Some(response)=hit.response { response.on_hover_text(name); }
        (hit.focused, hit.activated)
    } else {
        overview_paint::paint_passive_layout_plate(&p, rect, s);
        (false, false)
    };
    let primary = if focused { SpPalette::FOCUS_INK }
        else if model.can_edit || model.can_view { SpPalette::HIGH_EMPHASIS }
        else { SpPalette::GREYNEUTRAL_11 };
    let secondary = if focused { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_12 };
    let (arrow, caption_visible) = overview_paint::paint_current_layout_labels_with_arrow(
        &p, rect, s, caption, name, model.can_edit.then_some(icons::CARET_RIGHT),
        primary, secondary,
    );
    if ui.is_visible() && ui.opacity() > 0.0 && let Some(arrow) = arrow {
        crate::shell::protect_visible_controller_top(ui.ctx(), crate::shell::ControllerNoticeTop::BrowseArrow,
            arrow.intersect(ui.clip_rect()));
    }
    (
        ui.is_enabled() && target.intersect(clip).is_positive() && active,
        ui.is_visible() && ui.opacity() > 0.0 && caption_visible,
    )
}

#[allow(clippy::too_many_arguments)]
fn overview_button(
    ui: &Ui, focus: &mut Focus, clip: Rect, id: Id, rect: Rect,
    icon: Option<&str>, label: &str, kind: SpButtonKind, enabled: bool, s: f32,
) -> bool {
    if !enabled {
        let p = ui.painter().with_clip_rect(clip);
        p.rect_filled(rect, primitives::corner_radius(SpMetrics::RADIUS_SM * s), SpPalette::GREYNEUTRAL_5);
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font(15.0 * s),
            SpPalette::GREYNEUTRAL_11, (rect.width() - 16.0 * s).max(1.0));
        return false;
    }
    let vector_gear=kind==SpButtonKind::IconSquare && icon==Some(icons::GEAR);
    let hit = primitives::sp_button(ui, focus, id, rect, clip,
        if vector_gear{None}else{icon}, label, kind, None, s);
    if vector_gear {
        let p=ui.painter().with_clip_rect(clip);
        let ink=if hit.focused{SpPalette::FOCUS_INK}else{overview_paint::QUICK_CARD_INK};
        overview_paint::paint_overview_icon(&p,rect,s,overview_paint::OverviewIcon::Gear,ink,SpPalette::ICON_BTN_BG);
    }
    if kind == SpButtonKind::IconSquare && let Some(response) = hit.response {
        response.on_hover_text(t!("Controller settings"));
    }
    ui.is_enabled() && rect.intersect(clip).is_positive() && hit.activated
}

fn overview_device_gear(ui:&Ui,focus:&mut Focus,clip:Rect,app:AppId,rect:Rect,gear:Option<OverviewDeviceGear>,s:f32)->bool {
    let proof=gear.map(OverviewDeviceGear::proof);
    let id=settings_id(app);
    // Keep the familiar target and geometry even while observation is
    // unavailable; an unavailable edge only reports a short reason.
    let hit=primitives::sp_button(ui,focus,id,rect,clip,None,"",SpButtonKind::IconSquare,None,s);
    let p=ui.painter().with_clip_rect(clip);
    let ink=if hit.focused {SpPalette::FOCUS_INK} else if proof.is_some(){overview_paint::QUICK_CARD_INK}
        else {SpPalette::GREYNEUTRAL_11};
    overview_paint::paint_overview_icon(&p,rect,s,overview_paint::OverviewIcon::Gear,ink,SpPalette::ICON_BTN_BG);
    // The real visible top gear is independently protected even when its
    // current device observation is unavailable. Geometry only: no change
    // to focus, touch, review or action admission.
    if ui.is_visible() && ui.opacity() > 0.0 && s.is_finite() && s > 0.0 {
        crate::shell::protect_visible_controller_top(ui.ctx(), crate::shell::ControllerNoticeTop::DeviceGear,
            rect.intersect(p.clip_rect()).intersect(ui.clip_rect()));
    }
    let clicked=hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
    if let Some(response)=hit.response {
        response.on_hover_text(match gear {
            Some(OverviewDeviceGear::Settings(_))=>t!("Controller settings"),
            Some(OverviewDeviceGear::ReadOnly(_))=>t!("Calibration"),
            None=>t!("Controller-specific settings are unavailable."),
        });
    }
    let bound=proof.unwrap_or_else(||Id::unique(("unavailable-controller-gear",app)));
    let stable=rear_sub_witness(ui,id,rect,clip,bound,true,clicked);
    stable && hit.activated && !focus.moved && focus.last_dir.is_none()
}

fn overview_help_rect(layout: &overview_paint::OverviewLayout, top: f32, s: f32) -> Rect {
    let y = top + 10.0 * s;
    let h = (30.0 * s).max(paint::MIN_HIT_TARGET_PX)
        .min((layout.current.top() - y - 4.0 * s).max(0.0));
    let w = (40.0 * s).max(paint::MIN_HIT_TARGET_PX).min(layout.width);
    Rect::from_min_size(pos2(layout.left + layout.width - w, y), vec2(w, h))
}

fn quick_columns(width: f32, s: f32) -> usize {
    if width >= (370.0 * s).max(4.0 * paint::MIN_HIT_TARGET_PX + 44.0 * s) { 2 } else { 1 }
}

fn quick_geometry(width: f32, s: f32) -> (usize, f32, f32, f32, f32) {
    let columns = quick_columns(width, s);
    let gap = 6.0 * s;
    let pill_h = (34.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let toggle_h = (46.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let card_h = (64.0 * s).max(paint::MIN_HIT_TARGET_PX + 12.0 * s);
    (columns, gap, pill_h, toggle_h, card_h)
}

// A narrow card still gets a real gear row; it must not hide one command.
fn rear_card_height(card_w: f32, card_h: f32, gap: f32, s: f32) -> (f32, bool) {
    let side = (40.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let inline = card_w >= side * 2.0 + 72.0 * s;
    (if inline { card_h } else { card_h + gap + side }, inline)
}

// Width computation is shared by measured row height and the four real
// L4/R4/L5/R5 paint/hit targets. Do not move a long chord into its gear.
fn rear_binding_span(card_w:f32,s:f32,inline:bool)->(f32,f32,f32,f32,bool){
    let side=(40.0*s).max(paint::MIN_HIT_TARGET_PX);
    let inset=(12.0*s).min(card_w*0.11);
    let key_r=card_w-inset-if inline{side+10.0*s}else{0.0};
    let tag_room=(key_r-inset-6.0*s-paint::MIN_HIT_TARGET_PX).max(0.0);
    let tag_size=(25.0*s).min(card_w*0.24).min(tag_room);
    let show_tag=tag_size>=14.0*s;
    let key_l=(key_r-(200.0*s).max(paint::MIN_HIT_TARGET_PX))
        .max(inset+if show_tag{tag_size+6.0*s}else{0.0});
    (inset,tag_size,key_l,key_r,show_tag)
}

fn measured_rear_grid(p:&egui::Painter,card_w:f32,card_h:f32,gap:f32,s:f32,
    bindings:&[&str;4])->(f32,f32,f32,bool) {
    let (_,inline)=rear_card_height(card_w,card_h,gap,s);
    let side=(40.0*s).max(paint::MIN_HIT_TARGET_PX);
    let (_,_,key_l,key_r,show_tag)=rear_binding_span(card_w,s,inline);
    let key_h=if key_r-key_l<paint::MIN_HIT_TARGET_PX{side}else{bindings.iter().zip(OVERVIEW_PADDLES).map(|(binding,tag)|{
        let prefixed=(!show_tag).then(||format!("{tag} · {binding}"));
        let text=prefixed.as_deref().unwrap_or(*binding);
        overview_paint::controller_label_galley(p,text,w::font(16.0*s),egui::Color32::WHITE,
            (key_r-key_l-12.0*s).max(1.0),Align2::CENTER_CENTER).size().y+8.0*s
    }).fold(side,f32::max)};
    let card_h=card_h.max(key_h+24.0*s);
    let total=if inline{card_h}else{card_h+gap+side};
    (card_h,key_h,total,inline)
}

struct R5SubGeometry {
    card: Rect,
    sub: Rect,
    gear: Rect,
    arrow: Option<Rect>,
    badge: Option<Rect>,
    height: f32,
}

fn r5_sub_geometry(p: &egui::Painter, left:f32, y:f32, card_w:f32, card_h:f32,
    gap:f32, s:f32, label:&str) -> R5SubGeometry {
    let (_,inline) = rear_card_height(card_w,card_h,gap,s);
    let side=(40.0*s).max(paint::MIN_HIT_TARGET_PX);
    let inset=(12.0*s).min(card_w*0.11);
    let key_r=card_w-inset-if inline {side+10.0*s} else {0.0};
    let symbols=key_r-inset>=paint::MIN_HIT_TARGET_PX+86.5*s;
    let key_l=(key_r-(200.0*s).max(paint::MIN_HIT_TARGET_PX))
        .max(inset+if symbols {86.5*s} else {0.0});
    let prefixed=(!symbols).then(||format!("R5 · {label}"));
    let key_h=side.max(overview_paint::controller_label_galley(p,prefixed.as_deref().unwrap_or(label),
        w::font(16.0*s),egui::Color32::WHITE,(key_r-key_l-12.0*s).max(1.0),Align2::CENTER_CENTER).size().y+8.0*s);
    let card=Rect::from_min_size(pos2(left,y),vec2(card_w,card_h.max(key_h+24.0*s)));
    let sub=Rect::from_min_max(pos2(left+key_l,card.center().y-key_h/2.0),
        pos2(left+key_r,card.center().y+key_h/2.0));
    let gear=if inline {
        Rect::from_center_size(pos2(card.right()-inset-side/2.0,card.center().y),vec2(side,side))
    } else { Rect::from_min_size(pos2(left+inset,card.bottom()+gap),vec2((card_w-2.0*inset).max(0.0),side)) };
    let arrow=symbols.then(||Rect::from_center_size(pos2(sub.left()-71.5*s,card.center().y),vec2(24.0*s,26.0*s)));
    let badge=symbols.then(||Rect::from_center_size(pos2(sub.left()-41.0*s,card.center().y),vec2(25.0*s,25.0*s)));
    R5SubGeometry {card,sub,gear,arrow,badge,height:gear.bottom().max(card.bottom())-y}
}

fn rear_binding_labels(quick: &ControllerQuickSummary) -> [&str; 4] {
    std::array::from_fn(|slot| quick.rear_bindings[slot].as_str())
}

fn extended_overview_note(quick: &ControllerQuickSummary, editable: bool) -> String {
    let status = quick.rear_origin.label();
    let mut note = match quick.rear_origin {
        RearBindingOrigin::SavedUnverified | RearBindingOrigin::EndpointProven => {
            let enabled = if quick.extended_buttons_enabled { t!("On") } else { t!("Off") };
            if editable && quick.rear_scope_proof.is_some() && !quick.rear_input_missing {
                format!("{enabled} \u{00b7} {status}")
            } else {
                format!("{enabled} \u{00b7} {status} \u{00b7} {}", t!("Read only"))
            }
        }
        RearBindingOrigin::Initial if !editable || quick.rear_scope_proof.is_none() =>
            format!("{status} \u{00b7} {}", t!("Read only")),
        RearBindingOrigin::Initial | RearBindingOrigin::ReadUnavailable
            | RearBindingOrigin::ScopeUnavailable | RearBindingOrigin::SourcePreview => status.to_owned(),
    };
    if quick.rear_input_missing {
        note.push_str(" \u{00b7} ");
        note.push_str(t!("Input unavailable"));
    }
    note
}

fn rear_grid_visible(quick: &ControllerQuickSummary) -> bool {
    quick.extended_buttons_enabled
        || matches!(quick.rear_origin, RearBindingOrigin::ReadUnavailable | RearBindingOrigin::SourcePreview)
}

/// A regular rear cell keeps its stable focus ID for directional navigation
/// and for returning from the editor. That ID is not a receipt for a press
/// against a different controller/action-set projection of the same cell.
fn overview_rear_grid_proof(
    ui: &Ui, app: AppId, observed: Option<&DetectionSnapshot>, quick: &ControllerQuickSummary,
) -> Id {
    let selected_set = quick.active_action_set
        .and_then(|index| quick.action_sets.get(index))
        .and_then(|pill| pill.proof);
    let origin = quick.saved_layout.as_ref().map(|saved| {
        let c = &saved.current;
        ((c.owner, c.app, c.visit, c.actor_login, c.login, c.preferences, c.revision),
            &c.root, &c.selected_copy, &c.digest)
    });
    // Compare actual observed identities, not count, display name, battery,
    // transient axis samples or the provider's enumeration order. A missing
    // observation and a verified empty roster are different projections.
    let roster = observed.map(|snapshot| {
        let mut devices: Vec<_> = snapshot.controllers.iter().map(|pad|
            (pad.id.as_str(), pad.backend, pad.vendor_id, pad.product_id, pad.slot)).collect();
        devices.sort_unstable();
        (snapshot.backend, devices)
    });
    let proof = Id::unique(("w52-rear-grid", app, selected_set, origin,
        quick.r5_sub_proof, quick.rear_origin, quick.rear_scope_proof, quick.rear_input_missing,
        &quick.rear_bindings, roster));
    // The native wake generation is additional retirement evidence only.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let proof = ui.ctx().data(|d| d.get_temp::<crate::odin_resume::Input>(Id::NULL))
        .map_or(proof, |input| proof.with(format!("{:?}", input.stamp())));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = ui;
    proof
}

/// View identity includes the published set list and the expanded state.
/// Keep focus IDs stable, while retiring a held press from an earlier projection.
fn quick_projection(ui: &Ui, app: AppId, observed: Option<&DetectionSnapshot>, quick: &ControllerQuickSummary) -> Id {
    let sets: Vec<_> = quick.action_sets.iter().map(|pill| (pill.proof, pill.label.as_str())).collect();
    overview_rear_grid_proof(ui, app, observed, quick)
        .with(("overview-quick", quick.extended_buttons_enabled, sets, quick.action_set_reason,
            quick.r5_subcommand.as_deref()))
}

fn overview_quick_proof(ui: &Ui, model: &ControllerOverviewModel<'_>, quick: &ControllerQuickSummary) -> Id {
    quick_projection(ui, model.app_id, model.observed, quick)
}

// The preference operation still uses the existing real store CAS, but a
// boolean alone is not proof of the frame, device, source or selected set.
#[derive(Clone, Copy, PartialEq)]
struct OverviewToggleWitness {
    frame: u64,
    rect: Rect,
    projection: Id,
    expected: bool,
}

fn overview_toggle_witness_id(ui: &Ui, app: AppId) -> Id {
    overview_extended_buttons_id(app).with(("dispatch-witness", ui.ctx().viewport_id()))
}

fn offer_overview_toggle(ui: &Ui, app: AppId, rect: Rect, projection: Id, expected: bool) {
    let receipt = OverviewToggleWitness { frame: ui.ctx().cumulative_frame_nr(), rect, projection, expected };
    // viewport_id() reads the same context that data_mut() write-locks.
    let key = overview_toggle_witness_id(ui, app);
    ui.ctx().data_mut(|d| d.insert_temp(key, receipt));
}

pub(crate) fn take_overview_toggle_witness(ui: &Ui, app: AppId, rect: Rect,
    expected: bool, observed: &DetectionSnapshot, quick: &ControllerQuickSummary) -> bool {
    let key = overview_toggle_witness_id(ui, app);
    let seen = ui.ctx().data_mut(|d| {
        let seen = d.get_temp::<OverviewToggleWitness>(key);
        d.remove::<OverviewToggleWitness>(key);
        seen
    });
    axis_review_input_live(ui) && ui.clip_rect().contains_rect(rect)
        && quick.extended_toggle_available() && quick.extended_buttons_enabled == expected
        && seen == Some(OverviewToggleWitness { frame: ui.ctx().cumulative_frame_nr(), rect,
            projection: quick_projection(ui, app, Some(observed), quick), expected })
}

// Stable focus IDs support Back/navigation; only this same-frame receipt
// authorizes opening the editor from the painted action set.
#[derive(Clone, Copy, PartialEq)]
struct OverviewPaddleWitness {
    frame: u64,
    opener: Id,
    rect: Rect,
    projection: Id,
}

fn overview_paddle_witness_id(ui: &Ui, app: AppId) -> Id {
    quick_id(app, "rear-editor-opener").with(ui.ctx().viewport_id())
}

fn offer_overview_paddle(
    ui: &Ui, intent: &mut Option<ControllerOverviewAction>, app: AppId,
    slot: usize, source: PaddleSource, rect: Rect, projection: Id,
) {
    if intent.is_some() { return; }
    let Some(opener) = source.opener(app, slot) else { return; };
    let receipt = OverviewPaddleWitness {
        frame: ui.ctx().cumulative_frame_nr(), opener, rect, projection,
    };
    // viewport_id() reads the same context that data_mut() write-locks.
    let key = overview_paddle_witness_id(ui, app);
    ui.ctx().data_mut(|d| d.insert_temp(key, receipt));
    *intent = Some(ControllerOverviewAction::OpenPaddle(slot, source));
}

pub(crate) fn take_overview_paddle_witness(
    ui: &Ui, app: AppId, opener: Id, rect: Rect, observed: &DetectionSnapshot,
    quick: &ControllerQuickSummary,
) -> bool {
    let key = overview_paddle_witness_id(ui, app);
    let seen = ui.ctx().data_mut(|d| {
        let seen = d.get_temp::<OverviewPaddleWitness>(key);
        d.remove::<OverviewPaddleWitness>(key);
        seen
    });
    axis_review_input_live(ui) && ui.clip_rect().contains_rect(rect)
        && quick.rear_bindings_editable()
        && seen == Some(OverviewPaddleWitness {
            frame: ui.ctx().cumulative_frame_nr(), opener, rect,
            projection: overview_rear_grid_proof(ui, app, Some(observed), quick),
        })
}

fn action_set_browse_needed(quick:&ControllerQuickSummary)->bool{
    !quick.action_sets.iter().any(|pill|pill.proof.is_some())
}
fn action_set_labels(quick:&ControllerQuickSummary)->Vec<&str>{
    let mut labels=quick.action_sets.iter().map(|pill|pill.label.as_str()).collect::<Vec<_>>();
    if action_set_browse_needed(quick){labels.push(t!("Browse Action Sets"));}
    labels
}
struct ActionSetReasonLayout {
    galley: std::sync::Arc<egui::Galley>,
    top: f32,
    extra_height: f32,
}

fn action_set_reason_layout(
    p: &egui::Painter,
    quick: &ControllerQuickSummary,
    sets: &overview_paint::ActionSetLayout,
    left: f32,
    width: f32,
    s: f32,
) -> Option<ActionSetReasonLayout> {
    let reason = quick.action_set_reason?;
    let galley = overview_paint::controller_label_galley(
        p, reason, w::font(14.0 * s), SpPalette::GREYNEUTRAL_11,
        width.max(1.0), Align2::LEFT_TOP,
    );
    let size = galley.size();
    // No-source state still has an honest reason and one real Browse action.
    // At wide sizes fit the passive reason beside, not inside, its centered
    // hit target. Keep the full stacked text when narrow or multiline.
    if quick.action_sets.is_empty()
        && let [browse] = sets.cells.as_slice()
        && galley.rows.len() == 1
        && size.x + 8.0 * s <= browse.left() - left
        && size.y <= browse.height()
    {
        return Some(ActionSetReasonLayout {
            galley, top: browse.center().y - size.y / 2.0, extra_height: 0.0,
        });
    }
    Some(ActionSetReasonLayout { galley, top: sets.height + 4.0 * s, extra_height: size.y + 8.0 * s })
}

// Use the same card boundaries for the touch and directional-focus graph. Disabled
// controls are drawn without adding any input item. Preserve a visible focus ring.
#[allow(clippy::too_many_arguments)]
fn quick_control(
    ui: &Ui, focus: &mut Focus, clip: Rect, id: Id, rect: Rect,
    label: &str, tooltip: Option<&str>, fill: egui::Color32, pill: bool, enabled: bool, s: f32,
) -> bool {
    quick_control_guarded(ui,focus,clip,id,rect,label,tooltip,fill,pill,enabled,s,None)
}

#[allow(clippy::too_many_arguments)]
fn quick_control_guarded(
    ui: &Ui, focus: &mut Focus, clip: Rect, id: Id, rect: Rect,
    label: &str, tooltip: Option<&str>, fill: egui::Color32, pill: bool, enabled: bool, s: f32,
    proof: Option<Id>,
) -> bool {
    quick_control_visual(ui,focus,clip,id,rect,label,tooltip,fill,pill,enabled,s,proof,None)
}

#[allow(clippy::too_many_arguments)]
fn quick_control_visual(
    ui: &Ui, focus: &mut Focus, clip: Rect, id: Id, rect: Rect,
    label: &str, tooltip: Option<&str>, fill: egui::Color32, pill: bool, enabled: bool, s: f32,
    proof: Option<Id>, icon: Option<overview_paint::OverviewIcon>,
) -> bool {
    if !rect.is_positive() { return false; }
    let visible = rect.intersect(clip);
    let hit = (enabled && ui.is_enabled())
        .then(|| focus.item(ui, id, rect, clip, Place::Page));
    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
    let p = ui.painter().with_clip_rect(visible);
    if enabled { paint::qa_record_control(&p, visible, tooltip.unwrap_or(label)); }
    p.rect_filled(rect, paint::radius(if pill { rect.height() / 2.0 } else { 2.0 * s }), fill);
    let ink = if !enabled { SpPalette::GREYNEUTRAL_11 }
        else if fill==egui::Color32::from_rgb(26,159,255) || (pill && fill!=egui::Color32::TRANSPARENT) {
            SpPalette::HIGH_EMPHASIS
        }else{overview_paint::QUICK_CARD_INK};
    let font = if pill { w::font_bold(12.0 * s) } else { w::font(16.0 * s) };
    let text_w=(rect.width()-12.0*s).max(1.0);
    if let Some(icon)=icon {
        overview_paint::paint_overview_icon(&p,rect,s,icon,ink,fill);
    }else if !label.contains('\n') && paint::text_width(&p,label,font.clone())<=text_w {
        paint::line(&p,rect.center(),Align2::CENTER_CENTER,label,font,ink,text_w);
    }else{
        let bounds=Rect::from_center_size(rect.center(),vec2(text_w,rect.height()));
        overview_paint::paint_controller_label(&p,bounds,label,font,ink,Align2::CENTER_CENTER);
    }
    if focused && visible.is_positive() {
        focus.ring_around_clipped(rect, if pill { rect.height() / 2.0 } else { 2.0 * s }, clip);
    }
    let activated = hit.as_ref().is_some_and(|h| h.activated);
    let stable=proof.is_none_or(|proof| overview_quick_witness(ui,id,rect,clip,proof,enabled,
        hit.as_ref().and_then(|h| h.response.as_ref())));
    if let Some(response) = hit.and_then(|h| h.response) {
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if let Some(label) = tooltip { response.on_hover_text(label); }
    }
    visible.contains_rect(rect) && ui.clip_rect().contains_rect(rect) && !focus.moved && activated && stable
}

#[derive(Clone,Copy)]
struct RearSubWitness { proof:Id, rect:Rect, clip:Rect, frame:u64, contact:Option<AxisContact>, short_ready:bool }

pub(in crate::bigpicture) fn device_menu_row_witness(ui:&Ui,id:Id,rect:Rect,clip:Rect,proof:Id,enabled:bool,clicked:bool)->bool {
    rear_sub_witness(ui,id,rect,clip,proof,enabled,clicked)
}

fn rear_sub_witness(ui:&Ui,id:Id,rect:Rect,clip:Rect,proof:Id,enabled:bool,clicked:bool)->bool {
    scoped_button_witness(ui,id,rect,clip,proof,enabled,clicked,false)
}

// Only the overview buttons may complete a physical click inside one batch.
// Keep sliders, device menus and directional confirmation on their original path.
fn overview_quick_witness(ui:&Ui,id:Id,rect:Rect,clip:Rect,proof:Id,enabled:bool,response:Option<&egui::Response>)->bool {
    let layer=ui.layer_id();
    let registered=response.is_some_and(|r| r.enabled() && r.layer_id==layer && r.rect==rect && r.interact_rect==rect)
        && ui.ctx().memory(|m| m.allows_interaction(layer) && m.layer_id_at(rect.center())==Some(layer));
    let clicked=response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let proof=proof.with((layer,ui.ctx().pixels_per_point().to_bits()));
    scoped_button_witness(ui,id,rect,clip,proof,enabled,clicked,registered)
}

#[allow(clippy::too_many_arguments)]
fn scoped_button_witness(ui:&Ui,id:Id,rect:Rect,clip:Rect,proof:Id,enabled:bool,clicked:bool,short_ready:bool)->bool {
    let key=id.with(("rear-sub-press",ui.ctx().viewport_id()));
    let frame=ui.ctx().cumulative_frame_nr();
    let clip=clip.intersect(ui.clip_rect());
    let live=enabled&&clip.contains_rect(rect)&&axis_review_input_live(ui);
    let old=ui.ctx().data(|d|d.get_temp::<RearSubWitness>(key));
    let current=old.filter(|w|w.proof==proof&&w.rect==rect&&w.clip==clip&&w.frame.checked_add(1)==Some(frame));
    let (contact,released,positional_release,tap,idle)=ui.input(|i| {
        let events=&i.raw.events;
        let (contact,_,released)=axis_contact_edges(events,rect,current.and_then(|w|w.contact),live&&current.is_some());
        let positional=events.iter().any(|event|matches!(event,
            egui::Event::PointerButton{button:egui::PointerButton::Primary,pressed:false,..}
            |egui::Event::Touch{phase:egui::TouchPhase::End,..}));
        let idle=!i.pointer.any_down() && !i.any_touches();
        let tap=if live && idle && short_ready && clicked && current.is_some_and(|w| w.short_ready && w.contact.is_none()) {
            overview_short_tap(events,rect)
        } else {None};
        (contact,released,positional,tap,idle)
    });
    let same_batch=tap.is_some_and(|positions| positions.into_iter().all(|pos|
        ui.ctx().layer_id_at(pos)==Some(ui.layer_id())));
    ui.ctx().data_mut(|d| {
        if live { d.insert_temp(key,RearSubWitness{proof,rect,clip,frame,contact,short_ready:short_ready&&idle}); }
        else { d.remove::<RearSubWitness>(key); }
    });
    // A touch/mouse click needs the witnessed same contact release; a
    // directional activation needs a previously painted same-scope target.
    live&&current.is_some()&&(!(clicked||positional_release)||released.is_some()||same_batch)
}

// Egui supplies projected mouse edges alongside native touches. Validate both
// streams rather than counting the mirrors as another source of authority.
fn overview_short_tap(events:&[egui::Event],rect:Rect)->Option<[egui::Pos2;2]> {
    use egui::{Event,PointerButton,TouchPhase};
    let (mut down,mut up,mut start,mut end)=(None,None,None,None);
    let mut gone=false;
    for event in events {
        match *event {
            Event::PointerButton{button:PointerButton::Primary,pos,pressed,..} => {
                if !rect.contains(pos) {return None;}
                if pressed && down.is_none() && end.is_none() && !gone {down=Some(pos);}
                else if !pressed && down.is_some() && up.is_none() {up=Some(pos);}
                else {return None;}
            }
            Event::PointerMoved(pos) if down.is_some() && up.is_none() && !rect.contains(pos) => return None,
            Event::Touch{device_id,id,phase,pos,..} => {
                let who=(device_id,id);
                if !rect.contains(pos) {return None;}
                match phase {
                    TouchPhase::Start if start.is_none() && up.is_none() && !gone => start=Some((who,pos)),
                    TouchPhase::Move if start.is_some_and(|(old,_)|old==who) && end.is_none() => (),
                    TouchPhase::End if start.is_some_and(|(old,_)|old==who) && end.is_none() => end=Some(pos),
                    _ => return None,
                }
            }
            // A compositor may remove the pointer after the native finger ends.
            Event::PointerGone if end.is_some() && !gone => gone=true,
            Event::PointerGone | Event::PointerButton{..} | Event::WindowFocused(false)
            | Event::MouseWheel{..} | Event::Zoom(_) | Event::Rotate(_) => return None,
            _=>(),
        }
    }
    let pair=[down?,up?];
    if let Some((_,pos))=start && [pos,end?]!=pair {return None;}
    Some(pair)
}

// Only the draft is modified by the visible row. An exact proof from the
// current scoped publication travels to the host's explicit review.
#[derive(Clone,Copy)]
struct AxisDraft {
    proof:Id, value:u16, frame:u64, card:Rect, scale:u32, contact:Option<AxisContact>,
}
impl AxisDraft {
    fn continuous(self,proof:Id,frame:u64,card:Rect,scale:u32)->bool{
        self.proof==proof && self.card==card && self.scale==scale
            && self.frame.checked_add(1)==Some(frame)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AxisContact { Mouse, Touch(egui::TouchDeviceId, egui::TouchId) }

/// The slider may move across its whole track, but a release still belongs to
/// the exact contact that started on the fully exposed widget. Ignore the
/// pointer events egui duplicates alongside real touch events.
fn axis_contact_edges(events:&[egui::Event],rect:Rect,prior:Option<AxisContact>,may_begin:bool)
    ->(Option<AxisContact>,Option<egui::Pos2>,Option<egui::Pos2>){
    use egui::{Event,PointerButton,TouchPhase};
    let touch=matches!(prior,Some(AxisContact::Touch(..)))
        || events.iter().any(|event|matches!(event,Event::Touch{..}));
    let mut held=prior;
    let mut position=None;
    let mut release=None;
    for event in events{
        let (contact,phase,pos)=match *event{
            Event::WindowFocused(false)=>return (None,None,None),
            Event::Touch{device_id,id,phase,pos,..}=>(AxisContact::Touch(device_id,id),phase,pos),
            Event::PointerButton{pos,button:PointerButton::Primary,pressed,..} if !touch=>
                (AxisContact::Mouse,if pressed{TouchPhase::Start}else{TouchPhase::End},pos),
            Event::PointerMoved(pos) if !touch && held==Some(AxisContact::Mouse)=>
                (AxisContact::Mouse,TouchPhase::Move,pos),
            Event::PointerGone if !touch && held.is_some()=>return (None,None,None),
            _=>continue,
        };
        if !rect.contains(pos){return (None,None,None);}
        match phase{
            TouchPhase::Start if may_begin&&held.is_none()&&release.is_none()=>{
                held=Some(contact);position=Some(pos);
            }
            TouchPhase::Move if held==Some(contact)=>{position=Some(pos);}
            TouchPhase::End if prior==Some(contact)&&held==Some(contact)&&release.is_none()=>{
                held=None;release=Some(pos);
            }
            _=>return (None,None,None),
        }
    }
    (held,position,release)
}

#[derive(Clone,Copy,PartialEq)]
struct GyroOverviewWitness {frame:u64,choice:Rect,proof:Id}
fn gyro_overview_witness_id(ui:&Ui,app:AppId)->Id{
    overview_gyro_id(app).with(("gyro-overview-witness",ui.ctx().viewport_id()))
}
pub(crate) fn take_overview_gyro_witness(ui:&Ui,app:AppId,choice:Rect,proof:Id)->bool{
    let key=gyro_overview_witness_id(ui,app);
    take_motion_witness(ui,key,choice,proof)
}

pub(crate) fn take_odin_test_witness(ui:&Ui,app:AppId,choice:Rect,proof:Id)->bool{
    take_motion_witness(ui,odin_test_id(app).with(ui.ctx().viewport_id()),choice,proof)
}

pub(crate) fn take_odin_game_settings_witness(ui:&Ui,app:AppId,choice:Rect,proof:Id)->bool{
    take_motion_witness(ui,odin_game_settings_id(app).with(ui.ctx().viewport_id()),choice,proof)
}

fn take_motion_witness(ui:&Ui,key:Id,choice:Rect,proof:Id)->bool{
    let seen=ui.ctx().data_mut(|d|{
        let old=d.get_temp::<GyroOverviewWitness>(key);d.remove::<GyroOverviewWitness>(key);old
    });
    axis_review_input_live(ui)&&ui.clip_rect().contains_rect(choice)
        && seen==Some(GyroOverviewWitness{frame:ui.ctx().cumulative_frame_nr(),choice,proof})
}

#[derive(Clone, Copy, PartialEq)]
struct AxisReviewWitness { frame:u64, card:Rect, proof:Id, proposed:Option<u16> }

fn axis_review_witness_id(ui:&Ui,id:Id)->Id{
    id.with(("axis-review-witness",ui.ctx().viewport_id()))
}
pub(crate) fn axis_review_input_live(ui:&Ui)->bool{
    ui.is_enabled() && ui.is_visible() && ui.opacity()>=0.99
        && crate::bigpicture::handoff::focused(ui.ctx())
        && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
}

/// A paint-time intent on a particular card is not a reusable review token.
pub(crate) fn take_overview_axis_witness(
    ui:&Ui,app:AppId,field:ControllerAxisField,proof:Id,proposed:Option<u16>,card:Rect,
)->bool{
    let key=axis_review_witness_id(ui,overview_axis_id(app,field));
    let observed=ui.ctx().data_mut(|d|{
        let value=d.get_temp::<AxisReviewWitness>(key);
        d.remove::<AxisReviewWitness>(key);
        value
    });
    axis_review_input_live(ui) && ui.clip_rect().contains_rect(card)
        && observed==Some(AxisReviewWitness{frame:ui.ctx().cumulative_frame_nr(),card,proof,proposed})
}
fn gain_at(rect:Rect, x:f32, s:f32)->u16{
    let track=primitives::compute_sp_slider_geometry(rect,0.0,s).track;
    if track.width()<=0.0||!x.is_finite(){return 25;}
    (25.0+((x-track.left())/track.width()).clamp(0.0,1.0)*175.0).round() as u16
}
#[allow(clippy::too_many_arguments)]
fn draw_overview_axis(
    ui:&Ui,focus:&mut Focus,clip:Rect,app:AppId,field:ControllerAxisField,
    axes:ControllerQuickAxes,left:f32,width:f32,y:f32,s:f32,can_edit:bool,
)->Option<ControllerOverviewAction>{
    let row=overview_paint::overview_axis_row(left,width,y,s,field.is_gain());
    let id=overview_axis_id(app,field);
    let slot=id.with("review-draft");
    let p=ui.painter().with_clip_rect(row.card.intersect(clip));
    let value=axes.value(field).map(|t|field.saved(t));
    let enabled=can_edit&&ui.is_enabled()&&value.is_some()&&row.control.width()>=paint::MIN_HIT_TARGET_PX;
    let fully_visible=row.card.is_finite()&&row.card.is_positive()
        && clip.contains_rect(row.card)&&ui.clip_rect().contains_rect(row.card);
    let frame=ui.ctx().cumulative_frame_nr();
    let scale=s.to_bits();
    let live=enabled&&fully_visible&&axis_review_input_live(ui);
    let old=ui.ctx().data(|d|d.get_temp::<AxisDraft>(slot));
    let mut shown=value;
    let mut action=None;
    if enabled{
        let proof=axes.proof.expect("a usable axis has a proof");
        let saved=value.unwrap_or(0);
        let mut draft=AxisDraft{proof,value:saved,frame,card:row.card,scale,contact:None};
        let continuous=old.is_some_and(|old|old.continuous(proof,frame,row.card,scale));
        if let Some(old)=old.filter(|_|continuous){
            if focus.current==Some(id)||focus.direction_source_id()==Some(id)||old.contact.is_some(){
                draft.value=old.value;draft.contact=old.contact;
            }
        }
        let delta=if live&&continuous&&field.is_gain()&&focus.direction_source_id()==Some(id){
            match focus.last_dir{Some(Dir::Left)=>-1,Some(Dir::Right)=>1,_=>0}
        }else{0};
        if delta!=0{
            focus.redirect_direction(id);
            draft.value=(i32::from(draft.value)+delta).clamp(25,200) as u16;
        }
        if field.is_gain(){focus.mark_steppable(id);}
        // The separate pointer response owns the only actual touch target.
        // Take a visible directed A before the focus-only registration,
        // which would otherwise treat any A as a clipped-page reveal.
        let pad_activate=live&&focus.controller_press_on(id)&&!focus.moved&&focus.last_dir.is_none();
        if pad_activate{focus.take_press();}
        focus.item(ui,id,row.card,Rect::NOTHING,Place::Page);
        if live {
            let response=ui.interact(row.control,id.with((proof,"axis-touch")),
                if field.is_gain(){egui::Sense::click_and_drag()}else{egui::Sense::click()});
            let owns=response.enabled()&&response.rect==row.control&&response.interact_rect==row.control;
            let primary=egui::PointerButton::Primary;
            let allow_contact=owns&&continuous&&!focus.moved&&!pad_activate&&focus.last_dir.is_none();
            let begin=allow_contact&&(response.is_pointer_button_down_on()||response.clicked_by(primary));
            let (pointer_busy,(held,position,release))=ui.input(|i|{
                let busy=i.pointer.primary_pressed()||i.pointer.primary_down()||i.pointer.primary_released()
                    || i.events.iter().any(|e|matches!(e,egui::Event::Touch{..}));
                let edges=if allow_contact{axis_contact_edges(&i.events,row.control,draft.contact,begin)}
                    else{(None,None,None)};
                (busy,edges)
            });
            draft.contact=held;
            if let Some(pos)=release.or(position){
                focus.current=Some(id);focus.by_pointer=true;
                if field.is_gain(){draft.value=gain_at(row.control,pos.x,s);}
            }
            if release.is_some()&&(response.clicked_by(primary)||response.drag_stopped()){
                action=Some(ControllerOverviewAction::ReviewAxis{field,proof,
                    proposed:Some(if field.is_gain(){draft.value}else{1-saved})});
            }
            if action.is_none()&&continuous&&pad_activate&&!pointer_busy{
                action=Some(ControllerOverviewAction::ReviewAxis{field,proof,
                    proposed:if field.is_gain(){(draft.value!=saved).then_some(draft.value)}else{Some(1-saved)}});
            }
            if focus.current!=Some(id)&&draft.contact.is_none(){draft.value=saved;}
            if action.is_some(){ui.ctx().data_mut(|d|d.remove::<AxisDraft>(slot));}
            else{ui.ctx().data_mut(|d|d.insert_temp(slot,draft));}
            shown=Some(draft.value);
        }else{
            // A later reappearance, changed scope or clipped row cannot
            // conclude a gesture begun before this exposure.
            ui.ctx().data_mut(|d|d.remove::<AxisDraft>(slot));
        }
        if focus.current==Some(id)&&row.card.intersect(clip).is_positive(){
            focus.ring_around_clipped(row.card,2.0*s,clip);
        }
        if row.card.intersect(clip).is_positive(){paint::qa_record_control(&p,row.card.intersect(clip),field.title());}
    }else{
        ui.ctx().data_mut(|d|d.remove::<AxisDraft>(slot));
        if focus.current==Some(id){
            focus.take_press();
            focus.redirect_direction(edit_layout_id(app));
        }
        if row.card.intersect(clip).is_positive() && value.is_none(){
            ui.interact(row.card.intersect(clip),id.with("disabled-reason"),egui::Sense::hover())
                .on_hover_text(axes.reason(field));
        }
    }
    let ink=if enabled{SpPalette::HIGH_EMPHASIS}else{SpPalette::GREYNEUTRAL_11};
    p.rect_filled(row.card,paint::radius(2.0*s),egui::Color32::from_rgb(35,38,46));
    paint::line(&p,pos2(row.label.left(),row.label.top()+2.0*s),Align2::LEFT_TOP,
        field.title(),w::font(16.0*s),ink,row.label.width());
    let caption=if !enabled&&value.is_none(){axes.reason(field).to_owned()}
        else if let Some(value)=shown{if field.is_gain(){format!("{value}%")}
            else if value!=0{t!("On").into()}else{t!("Off").into()}}
        else{t!("Unavailable").into()};
    paint::line(&p,pos2(row.label.right(),row.label.bottom()-1.0*s),Align2::RIGHT_BOTTOM,
        &caption,w::font(14.0*s),ink,row.label.width());
    if field.is_gain(){
        if let Some(gain)=shown{
            primitives::paint_sp_slider_control(&p,row.control,(f32::from(gain)-25.0)/175.0,None,
                enabled&&focus.current==Some(id),false,s,true,None);
        }else{
            let rail=primitives::compute_sp_slider_geometry(row.control,0.0,s).track;
            p.rect_filled(rail,paint::radius(3.0*s),SpPalette::GREYNEUTRAL_5);
        }
    }else{
        let track=primitives::toggle_track_rect(row.control,s);
        if let Some(value)=shown{primitives::sp_toggle(&p,track,value!=0,enabled&&focus.current==Some(id),
            if value!=0{1.0}else{0.0},s);}
        else{p.rect_filled(track,paint::radius(track.height()/2.0),SpPalette::GREYNEUTRAL_5);}
    }
    let witness=axis_review_witness_id(ui,id);
    ui.ctx().data_mut(|d|{
        if let Some(ControllerOverviewAction::ReviewAxis{proof,proposed,..})=action{
            d.insert_temp(witness,AxisReviewWitness{frame,card:row.card,proof,proposed});
        }else{
            d.remove::<AxisReviewWitness>(witness);
        }
    });
    action
}

#[test]
fn w34_overview_axis_real_pointer_and_pad_only_emit_scoped_review() {
    use egui::{Event,Modifiers,PointerButton};
    use ControllerAxisField as Field;
    use ControllerOverviewAction as Action;
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,600.0));
    let proof=Id::new("synthetic-axis-proof");
    let axes=ControllerQuickAxes{tuning:Some(client::pads::ScopedAxisTuning::default()),
        proof:Some(proof),reason:"Saved",pad_supported:true};
    let row=overview_paint::overview_axis_row(60.0,500.0,100.0,1.0,true);
    let rail=primitives::compute_sp_slider_geometry(row.control,0.0,1.0).track;
    let target=pos2(rail.left()+rail.width()*112.0/175.0,rail.center().y);
    let pointer=|pressed|Event::PointerButton{pos:target,button:PointerButton::Primary,pressed,
        modifiers:Modifiers::NONE};
    let ctx=egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut focus=Focus::default();
    let mut time=1.0;
    let mut frame=|field,axes,dir,press,events,clip|{
        time+=0.05;
        let mut action=None;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),events,
            ..Default::default()},|ui|{
            focus.begin(ui,dir,press);
            action=draw_overview_axis(ui,&mut focus,clip,42,field,axes,60.0,500.0,100.0,1.0,true);
            if let Some(Action::ReviewAxis{field,proof,proposed})=action{
                let card=overview_paint::overview_axis_row(60.0,500.0,100.0,1.0,field.is_gain()).card;
                assert!(take_overview_axis_witness(ui,42,field,proof,proposed,card));
                assert!(!take_overview_axis_witness(ui,42,field,proof,proposed,card));
            }
        });
        textures.finish(&mut out);
        action
    };
    assert_eq!(frame(Field::StickGain,axes,None,false,vec![],screen),None);
    assert_eq!(frame(Field::StickGain,axes,None,false,vec![Event::PointerMoved(target),pointer(true)],screen),None);
    assert_eq!(frame(Field::StickGain,axes,None,false,vec![pointer(false)],screen),
        Some(Action::ReviewAxis{field:Field::StickGain,proof,proposed:Some(137)}));
    // New presentation is required before another interaction. A changed
    // owner/endpoint proof while held cannot confirm its replacement.
    assert_eq!(frame(Field::StickGain,axes,None,false,vec![],screen),None);
    assert_eq!(frame(Field::StickGain,axes,None,false,vec![Event::PointerMoved(target),pointer(true)],screen),None);
    let replacement=ControllerQuickAxes{proof:Some(Id::new("new-proof")),..axes};
    assert_eq!(frame(Field::StickGain,replacement,None,false,vec![pointer(false)],screen),None);
    assert_eq!(frame(Field::StickGain,replacement,None,false,vec![],screen),None);
    let cropped=Rect::from_min_max(screen.min,pos2(screen.right(),row.control.top()+1.0));
    assert_eq!(frame(Field::StickGain,replacement,None,true,vec![],cropped),None);
    // Restore, then horizontal steps are purely draft edits, not writes or
    // review submissions. A later directed press opens exactly one review.
    assert_eq!(frame(Field::StickGain,replacement,None,false,vec![],screen),None);
    for _ in 0..37{
        assert_eq!(frame(Field::StickGain,replacement,Some(Dir::Right),false,vec![],screen),None);
    }
    assert_eq!(frame(Field::StickGain,replacement,None,true,vec![],screen),
        Some(Action::ReviewAxis{field:Field::StickGain,proof:replacement.proof.unwrap(),proposed:Some(137)}));

    for field in [Field::PadGain,Field::StickInvert,Field::PadInvert]{
        assert_eq!(frame(field,axes,None,false,vec![],screen),None);
        assert_eq!(frame(field,axes,None,false,vec![Event::PointerMoved(target),pointer(true)],screen),None);
        assert_eq!(frame(field,axes,None,false,vec![pointer(false)],screen),
            Some(Action::ReviewAxis{field,proof,proposed:Some(if field.is_gain(){137}else{1})}));
    }
    let blocked=ControllerQuickAxes::blocked("No source layout");
    assert_eq!(frame(Field::PadInvert,blocked,None,true,vec![],screen),None);
}

#[test]
fn w34_axis_touch_keeps_its_contact_even_on_a_long_slider_drag(){
    use egui::{Event,TouchDeviceId,TouchId,TouchPhase};
    let rect=Rect::from_min_size(pos2(20.0,20.0),vec2(520.0,50.0));
    let from=pos2(200.0,45.0);
    let to=pos2(430.0,45.0);
    let touch=|id,phase,pos|Event::Touch{device_id:TouchDeviceId(1),id:TouchId(id),phase,pos,force:None};
    let (held,pos,release)=axis_contact_edges(&[touch(7,TouchPhase::Start,from)],rect,None,true);
    assert!(held==Some(AxisContact::Touch(TouchDeviceId(1),TouchId(7))));
    assert_eq!((pos,release),(Some(from),None));
    let moved=axis_contact_edges(&[touch(7,TouchPhase::Move,to)],rect,held,false);
    assert!(moved==(held,Some(to),None)); // No tap-only distance clamp for a slider.
    assert!(axis_contact_edges(&[touch(7,TouchPhase::End,to)],rect,held,false)==(None,None,Some(to)));
    assert!(axis_contact_edges(&[touch(8,TouchPhase::End,to)],rect,held,false)==(None,None,None));
    assert!(axis_contact_edges(&[touch(7,TouchPhase::Cancel,to)],rect,held,false)==(None,None,None));
    assert!(axis_contact_edges(&[touch(8,TouchPhase::Start,from),touch(7,TouchPhase::End,to)],
        rect,held,true)==(None,None,None));
    assert!(axis_contact_edges(&[touch(7,TouchPhase::End,pos2(600.0,45.0))],
        rect,held,false)==(None,None,None));
    assert!(axis_contact_edges(&[Event::WindowFocused(false),touch(7,TouchPhase::End,to)],
        rect,held,false)==(None,None,None));
    assert!(axis_contact_edges(&[touch(7,TouchPhase::End,to)],rect,None,false)==(None,None,None));
}

#[test]
fn w34_axis_review_witness_rejects_stale_or_discarded_draw(){
    use ControllerAxisField as Field;
    let ctx=egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|o|o.max_passes=std::num::NonZeroUsize::new(2).unwrap());
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,600.0));
    let row=overview_paint::overview_axis_row(60.0,500.0,100.0,1.0,true);
    let proof=Id::new("synthetic-axis-witness");
    let mut passes=0;
    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
        passes+=1;
        let key=axis_review_witness_id(ui,overview_axis_id(42,Field::StickGain));
        let actual=AxisReviewWitness{frame:ui.ctx().cumulative_frame_nr(),card:row.card,proof,proposed:Some(137)};
        if ui.ctx().current_pass_index()==0{
            ui.ctx().data_mut(|d|d.insert_temp(key,AxisReviewWitness{frame:actual.frame.wrapping_sub(1),..actual}));
            assert!(!take_overview_axis_witness(ui,42,Field::StickGain,proof,Some(137),row.card));
            ui.ctx().data_mut(|d|d.insert_temp(key,actual));
            assert!(!take_overview_axis_witness(ui,42,Field::StickGain,proof,Some(138),row.card));
            ui.ctx().request_discard("synthetic stale axis review");
        }
        ui.ctx().data_mut(|d|d.insert_temp(key,actual));
        assert!(!take_overview_axis_witness(ui,42,Field::StickGain,proof,Some(137),row.card));
    });
    textures.finish(&mut out);
    assert_eq!(passes,2);
}

struct OdinOverviewLayout {
    status: Option<std::sync::Arc<egui::Galley>>,
    reason: std::sync::Arc<egui::Galley>,
    button_h: f32,
    height: f32,
}

fn odin_overview_layout(p: &egui::Painter, width: f32, s: f32, card_h: f32,
    motion: OdinMotionOverview, status_in_gyro_card: bool) -> OdinOverviewLayout {
    let status = (!status_in_gyro_card).then(|| p.layout(motion.status.into(), w::font(16.0*s),
        SpPalette::HIGH_EMPHASIS, width.max(1.0)));
    let reason = p.layout(motion.reason.into(), w::font(14.0*s),
        SpPalette::GREYNEUTRAL_11, width.max(1.0));
    let label = p.layout(t!("Controller settings").into(), w::font(16.0*s),
        SpPalette::HIGH_EMPHASIS, (width-12.0*s).max(1.0));
    let button_h = card_h.max(label.size().y+12.0*s);
    let height = status.as_ref().map_or(0.0, |g| g.size().y+3.0*s)+reason.size().y+9.0*s
        + if motion.settings.is_some() { button_h+6.0*s } else { 0.0 };
    OdinOverviewLayout { status, reason, button_h, height }
}

fn overview_axis_note(p:&egui::Painter,width:f32,s:f32)->std::sync::Arc<egui::Galley>{
    p.layout(t!("Saved for this controller and game copy; output is not confirmed.").to_owned(),
        w::font(14.0*s),SpPalette::GREYNEUTRAL_11,width.max(1.0))
}

#[allow(clippy::too_many_arguments)]
fn draw_overview_quick(
    ui: &Ui, focus: &mut Focus, clip: Rect, model: &ControllerOverviewModel<'_>,
    quick: &ControllerQuickSummary, sets: &overview_paint::ActionSetLayout,
    reason: Option<&ActionSetReasonLayout>, top_has_reason: bool,
    left: f32, width: f32, mut y: f32, s: f32, intent: &mut Option<ControllerOverviewAction>,
) -> f32 {
    use ControllerOverviewAction as Action;
    let (cols, gap, _, _, card_h) = quick_geometry(width, s);
    let p = ui.painter().with_clip_rect(clip);
    let bg = overview_paint::QUICK_CARD_SURFACE;
    let field = egui::Color32::from_rgb(66, 69, 76);
    let projection = overview_quick_proof(ui, model, quick);
    for (index, (pill, cell)) in quick.action_sets.iter().zip(&sets.cells).enumerate() {
        let r = cell.translate(vec2(0.0, y));
        let selected = pill.proof.is_some() && quick.active_action_set == Some(index);
        let fill = if selected { egui::Color32::from_rgb(50,55,61) } else { egui::Color32::TRANSPARENT };
        let id = pill.proof.map(|proof|overview_action_set_id(model.app_id,Some(proof)))
            .unwrap_or_else(||Id::new(("bp-read-only-action-set",model.app_id,index)));
        if quick_control_guarded(ui, focus, clip, id, r, &pill.label, Some(&pill.label), fill, true,
            pill.proof.is_some() && model.can_edit && r.width() >= paint::MIN_HIT_TARGET_PX, s,
            Some(projection)) {
            if let Some(proof)=pill.proof {intent.get_or_insert(Action::SelectActionSet(Some(proof)));}
        }
    }
    if action_set_browse_needed(quick) && let Some(cell)=sets.cells.get(quick.action_sets.len()) {
        let r=cell.translate(vec2(0.0,y));
        if quick_control_guarded(ui,focus,clip,overview_action_set_id(model.app_id,None),r,
            t!("Browse Action Sets"),None,egui::Color32::from_rgb(50,55,61),true,
            model.can_edit && r.width()>=paint::MIN_HIT_TARGET_PX,s,Some(projection)) {
            intent.get_or_insert(Action::SelectActionSet(None));
        }
    }
    if !top_has_reason && let Some(reason) = reason {
        p.galley(pos2(left, y + reason.top), reason.galley.clone(), SpPalette::GREYNEUTRAL_11);
    }
    // Keep the same scroll geometry as the top card moves offscreen.
    y += sets.height + reason.map_or(0.0, |reason| reason.extra_height) + 12.0 * s;

    // The switch is the persisted per-game preference, not a hardware status.
    let label=t!("Enable Extended Buttons");
    let editable=model.can_edit&&ui.is_enabled();
    let note=extended_overview_note(quick,editable);
    let toggle_layout=overview_paint::extended_card_layout(&p,left,y,width,s,label,Some(&note));
    let toggle=toggle_layout.card;
    let visible = toggle.intersect(clip);
    let toggle_id = overview_extended_buttons_id(model.app_id);
    let actionable=editable&&quick.extended_toggle_available();
    let rear_editable=editable&&quick.rear_bindings_editable();
    let sub_editable = rear_editable && quick.r5_sub_proof.is_some() && quick.r5_subcommand.is_some();
    if ui.is_enabled() && focus.current.is_some_and(|current|
        (!actionable && current == toggle_id)
        || (!sub_editable && (current == overview_r5_commands_id(model.app_id)
            || current == overview_r5_subcommand_id(model.app_id)))
        || (!rear_editable && (0..4).any(|slot| [false, true].into_iter()
            .any(|gear| current == overview_paddle_id(model.app_id, slot, gear)))))
    {
        focus.current = if actionable {
            Some(toggle_id)
        } else {
            Some(overview_entry_focus(model.app_id, model.can_edit, model.can_view))
        };
        focus.moved = true;
    }
    // Keep the original focus ID and exact card admission; the production
    // ToggleMotion state still follows the confirmed preference, not an
    // optimistic click. Only the surface differs from flat properties rows.
    let display_enabled=quick.extended_buttons_enabled && quick.extended_toggle_available();
    // Retain immediate directional confirmation, but never reinterpret a
    // release of a contact held over another controller/bank/expanded state.
    let positional_release=ui.input(|i|i.raw.events.iter().any(|e|matches!(e,
        egui::Event::PointerButton{button:egui::PointerButton::Primary,pressed:false,..}
        |egui::Event::Touch{phase:egui::TouchPhase::End,..})));
    let (focused,glow,activated,thumb,rail,response)=if actionable{
        // Do not reconstruct an already full-size card from its center: at
        // fractional scale that can round a boundary away from the painted rect.
        let min=paint::MIN_HIT_TARGET_PX;
        let hit_rect=if toggle.width()>=min && toggle.height()>=min {toggle}
            else {Rect::from_center_size(toggle.center(),vec2(toggle.width().max(min),toggle.height().max(min)))};
        let hit=focus.item(ui,toggle_id,hit_rect,clip,Place::Page);
        let moving=ui.opacity()>=0.99&&toggle_layout.track.intersect(visible).intersect(ui.clip_rect()).is_positive();
        let (thumb,rail)=primitives::toggle_motion_sample(ui.ctx(),toggle_id,display_enabled,moving);
        if hit.focused {focus.hide_ring();}
        let response=hit.response.map(|r| r.on_hover_cursor(egui::CursorIcon::PointingHand));
        (hit.focused,hit.glow,hit.activated,thumb,rail,response)
    }else{
        let endpoint=if display_enabled{1.0}else{0.0};
        (false,0.0,false,endpoint,endpoint,None)
    };
    let toggle_stable=overview_quick_witness(ui,toggle_id,toggle,clip,projection,actionable,response.as_ref());
    // A missing/failed read has no committed switch endpoint. Draw its
    // neutral center, not an invented blue On or settled Off. Explicit
    // first edit still receives the original default seed through its gate.
    let (thumb,rail)=if !quick.extended_toggle_available() || quick.rear_origin==RearBindingOrigin::Initial {
        (0.5,0.0)
    } else {(thumb,rail)};
    let high_contrast=ui.ctx().data(|d|d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    overview_paint::paint_extended_card(&p,&toggle_layout,label,Some(&note),display_enabled,
        actionable,focused,glow,high_contrast,thumb,rail,s);
    if actionable && visible.contains_rect(toggle) && ui.clip_rect().contains_rect(toggle)
        && activated && !focus.moved && (!positional_release || toggle_stable) && intent.is_none() {
        offer_overview_toggle(ui, model.app_id, toggle, projection, quick.extended_buttons_enabled);
        *intent = Some(Action::ToggleExtendedButtons(quick.extended_buttons_enabled));
    }
    y += toggle.height()+gap;

    if rear_grid_visible(quick) {
        let rear_proof = projection;
        let opener_projection = overview_rear_grid_proof(ui, model.app_id, model.observed, quick);
        let card_w = (width - gap * (cols - 1) as f32) / cols as f32;
        let binding_labels = rear_binding_labels(quick);
        let (rear_card_h,key_h,rear_h,inline_gear)=measured_rear_grid(&p,card_w,card_h,gap,s,&binding_labels);
        let (inset,tag_size,key_l,key_r,show_tag)=rear_binding_span(card_w,s,inline_gear);
        for (slot, &label) in OVERVIEW_PADDLES.iter().enumerate() {
            let x = left + (slot % cols) as f32 * (card_w + gap);
            let row_y = y + (slot / cols) as f32 * (rear_h + gap);
            let card = Rect::from_min_size(pos2(x, row_y), vec2(card_w, rear_card_h));
            let side = (40.0 * s).max(paint::MIN_HIT_TARGET_PX);
            let gear_width = if inline_gear { side } else { 0.0 };
            let gear = if inline_gear {
                Rect::from_center_size(pos2(card.right()-inset-gear_width/2.0, card.center().y),
                    vec2(gear_width, side))
            } else {
                Rect::from_min_size(pos2(x+inset, card.bottom()+gap), vec2((card_w-2.0*inset).max(0.0), side))
            };
            p.rect_filled(card.union(gear),paint::radius(2.0*s),bg);
            let key = Rect::from_min_max(pos2(x+key_l,card.center().y-key_h/2.0),
                pos2(x+key_r,card.center().y+key_h/2.0));
            if show_tag {
                let tag = Rect::from_center_size(pos2(x + inset + tag_size / 2.0, card.center().y),
                    vec2(tag_size, tag_size));
                p.rect_filled(tag, paint::radius(2.0 * s), egui::Color32::WHITE);
                paint::line(&p, tag.center(), Align2::CENTER_CENTER, label, w::font_bold(13.0 * s),
                    SpPalette::FOCUS_INK, tag.width());
            }
            // At extreme widths the badge gives way to the real binding target.
            let tooltip=format!("{label} · {}",binding_labels[slot]);
            let binding_label=if show_tag{binding_labels[slot]}else{tooltip.as_str()};
            if quick_control_guarded(ui, focus, clip, overview_paddle_id(model.app_id, slot, false), key,
                binding_label, Some(&tooltip), if rear_editable { field } else { bg }, false,
                rear_editable && key.width() >= paint::MIN_HIT_TARGET_PX, s, Some(rear_proof))
            {
                offer_overview_paddle(ui, intent, model.app_id, slot, PaddleSource::Binding, key, opener_projection);
            }
            let gear_tip = format!("{label} \u{00b7} {}", t!("Edit binding"));
            if rear_editable && gear.width() >= paint::MIN_HIT_TARGET_PX && quick_control_visual(ui, focus, clip,
                overview_paddle_id(model.app_id, slot, true), gear,
                t!("Edit binding"),Some(&gear_tip), field, false, true,s,Some(rear_proof),
                Some(overview_paint::OverviewIcon::Gear))
            {
                offer_overview_paddle(ui, intent, model.app_id, slot, PaddleSource::Gear, gear, opener_projection);
            }
        }
        y += (4 / cols) as f32 * (rear_h + gap);
        if let Some(label)=quick.r5_subcommand.as_deref() {
            let sub=r5_sub_geometry(&p,left,y,card_w,card_h,gap,s,label);
            p.rect_filled(sub.card.union(sub.gear),paint::radius(2.0*s),bg);
            if let Some(arrow)=sub.arrow {
                let tip=pos2(arrow.right(),arrow.center().y+4.0*s);
                let stroke=egui::Stroke::new(2.0*s,SpPalette::GREYNEUTRAL_11);
                p.add(egui::Shape::line(vec![arrow.left_top()+vec2(1.0*s,2.0*s),
                    pos2(arrow.left()+1.0*s,tip.y),tip],stroke));
                p.line_segment([tip-vec2(7.0*s,6.0*s),tip],stroke);
                p.line_segment([tip-vec2(7.0*s,-6.0*s),tip],stroke);
            }
            if let Some(badge)=sub.badge {
                p.rect_filled(badge,paint::radius(2.0*s),egui::Color32::WHITE);
                paint::line(&p,badge.center(),Align2::CENTER_CENTER,"R5",w::font_bold(13.0*s),SpPalette::FOCUS_INK,badge.width());
            }
            let prefixed=sub.badge.is_none().then(||format!("R5 · {label}"));
            let proof=projection.with((quick.r5_sub_proof,quick.r5_subcommand.as_deref()));
            if quick_control_guarded(ui,focus,clip,overview_r5_subcommand_id(model.app_id),sub.sub,
                prefixed.as_deref().unwrap_or(label),Some(label),if sub_editable { field } else { bg },false,
                sub_editable&&sub.sub.width()>=paint::MIN_HIT_TARGET_PX,s,Some(proof)) {
                offer_overview_paddle(ui, intent, model.app_id, 3, PaddleSource::Subcommand, sub.sub, opener_projection);
            }
            if sub_editable && sub.gear.width()>=paint::MIN_HIT_TARGET_PX
                && quick_control_visual(ui,focus,clip,overview_r5_commands_id(model.app_id),sub.gear,
                t!("Edit binding"),Some(t!("Edit binding")),field,false,true,s,Some(proof),
                Some(overview_paint::OverviewIcon::Gear)) {
                offer_overview_paddle(ui, intent, model.app_id, 3, PaddleSource::Commands, sub.gear, opener_projection);
            }
            y += sub.height + gap;
        }
    }
    let gyro_editable=editable && quick.gyro_proof.is_some();
    let gyro=overview_paint::overview_gyro_layout(&p,left,y,width,s,card_h,
        t!("Gyro behavior"),quick.gyro_note,&quick.gyro_mode,gyro_editable);
    let gyro_row=gyro.card;
    p.rect_filled(gyro_row, paint::radius(2.0 * s), bg);
    let painted_gyro=gyro_row.intersect(clip).intersect(ui.clip_rect()).intersect(p.clip_rect());
    if ui.is_visible() && ui.opacity()>0.0 && painted_gyro.is_positive() {
        crate::shell::protect_visible_controller_row(ui.ctx(),painted_gyro);
    }
    let choice=gyro.choice;
    let gyro_available = gyro_editable && choice.width() >= paint::MIN_HIT_TARGET_PX;
    if ui.is_enabled() && !gyro_available && focus.current == Some(overview_gyro_id(model.app_id)) {
        focus.current=Some(overview_entry_focus(model.app_id,model.can_edit,model.can_view));
        focus.moved=true;
    }
    overview_paint::paint_controller_label(&p,gyro.label,t!("Gyro behavior"),w::font(16.0*s),
        SpPalette::HIGH_EMPHASIS,Align2::LEFT_CENTER);
    if let Some((rect,note))=gyro.note.zip(quick.gyro_note){
        overview_paint::paint_controller_label(&p,rect,note,w::font(13.0*s),
            SpPalette::GREYNEUTRAL_11,Align2::LEFT_CENTER);
    }
    // The whole choice remains the hit target, but value and caret have distinct
    // paint bounds. The card can expand without changing the proof or action.
    let gyro_target=quick_control_guarded(ui,focus,clip,overview_gyro_id(model.app_id),choice,"",
        Some(&quick.gyro_mode),if gyro_available {field} else {bg},false,gyro_available,s,
        Some(projection.with(quick.gyro_proof)));
    overview_paint::paint_controller_label(&p,gyro.value,&quick.gyro_mode,w::font(16.0*s),
        if gyro_available {overview_paint::QUICK_CARD_INK}else{SpPalette::GREYNEUTRAL_11},Align2::LEFT_CENTER);
    if gyro_target {
        if let Some(proof)=quick.gyro_proof.filter(|_|axis_review_input_live(ui)){
            let witnessed=GyroOverviewWitness{frame:ui.ctx().cumulative_frame_nr(),choice,proof};
            let key=gyro_overview_witness_id(ui,model.app_id);
            ui.ctx().data_mut(|d|d.insert_temp(key,witnessed));
            intent.get_or_insert(Action::OpenOverviewGyro(proof));
        }
    }
    if gyro_available {
        let marker=gyro.caret.center();
        let half=(6.0*s).min(gyro.caret.width()/2.0);
        let h=(4.0*s).min(gyro.caret.height()/2.0);
        p.with_clip_rect(p.clip_rect().intersect(gyro.caret)).add(egui::Shape::convex_polygon(
            vec![marker+vec2(-half,-h),marker+vec2(half,-h),marker+vec2(0.0,h)],
            SpPalette::GREYNEUTRAL_11,egui::Stroke::NONE,
        ));
    }
    y += gyro_row.height() + 16.0 * s;
    if let Some(proof) = quick.odin_test {
        let id = odin_test_id(model.app_id);
        let row = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
        if quick_control_guarded(ui, focus, clip, id, row, t!("Test Odin gyro"), None,
            field, false, model.can_edit, s, Some(proof)) && axis_review_input_live(ui) {
            let witness = GyroOverviewWitness { frame: ui.ctx().cumulative_frame_nr(), choice: row, proof };
            let key = id.with(ui.ctx().viewport_id());
            ui.ctx().data_mut(|d| d.insert_temp(key, witness));
            intent.get_or_insert(Action::OpenOdinMotionTest(proof));
        }
        y += card_h + gap;
    }
    if let Some(motion) = quick.odin_overview {
        let layout=odin_overview_layout(&p,width,s,card_h,motion,quick.gyro_mode==motion.status);
        let reason_y=y+layout.status.as_ref().map_or(0.0, |g| g.size().y+3.0*s);
        if let Some(status)=layout.status {
            p.galley(pos2(left,y),status,SpPalette::HIGH_EMPHASIS);
        }
        p.galley(pos2(left,reason_y),layout.reason.clone(),SpPalette::GREYNEUTRAL_11);
        if let Some(proof)=motion.settings {
            let row=Rect::from_min_size(pos2(left,reason_y+layout.reason.size().y+3.0*s),vec2(width,layout.button_h));
            let id=odin_game_settings_id(model.app_id);
            if quick_control_guarded(ui,focus,clip,id,row,t!("Controller settings"),Some(t!("Odin gyro as mouse")),
                field,false,model.can_edit,s,Some(proof)) && axis_review_input_live(ui) {
                // No edit/enable action here. Distinguish this exact CTA
                // from all ordinary global Settings navigation.
                let witness=GyroOverviewWitness{frame:ui.ctx().cumulative_frame_nr(),choice:row,proof};
                // Context::data_mut already holds the Context write lock.
                // Snapshot the viewport key before taking it, as with the test CTA.
                let key=id.with(ui.ctx().viewport_id());
                ui.ctx().data_mut(|d|d.insert_temp(key,witness));
                intent.get_or_insert(Action::OpenOdinGameSettings(proof));
            }
        }
        y+=layout.height;
    }
    if let Some(axes)=quick.axes{
        for field in ControllerAxisField::ALL {
            if let Some(next)=draw_overview_axis(ui,focus,clip,model.app_id,field,axes,left,width,y,s,model.can_edit){
                intent.get_or_insert(next);
            }
            y+=overview_paint::overview_axis_row(left,width,y,s,field.is_gain()).card.height()+6.0*s;
        }
        let note=overview_axis_note(&p,width,s);
        let height=note.size().y+8.0*s;
        p.galley(pos2(left,y),note,SpPalette::GREYNEUTRAL_11);
        y+=height;
    }
    y
}

// Headless fixtures have no live, saved view preference.
#[cfg(test)]
pub(crate) fn draw_controller_overview(
    ui: &Ui,
    focus: &mut Focus,
    view: Rect,
    top: f32,
    scale: f32,
    model: &ControllerOverviewModel<'_>,
) -> (f32, Option<ControllerOverviewAction>) {
    let s = legacy_controller_frame_scale(ui, view, scale);
    let (height, action, _) = draw_controller_overview_mode(ui, focus, view, top, s, model, None);
    (height, action)
}

/// Return the exact painted View Layout target clipped by this frame's hit
/// boundary, so the host does not reconstruct it from a different scale.
pub(in crate::bigpicture) fn draw_controller_overview_mode(
    ui: &Ui,
    focus: &mut Focus,
    view: Rect,
    top: f32,
    scale: f32,
    model: &ControllerOverviewModel<'_>,
    preference: Option<ViewScalePreference>,
) -> (f32, Option<ControllerOverviewAction>, Rect) {
    draw_controller_overview_mode_with_device_gear(ui,focus,view,top,scale,model,preference,None)
}

pub(in crate::bigpicture) fn draw_controller_overview_mode_with_device_gear(
    ui:&Ui,focus:&mut Focus,view:Rect,top:f32,scale:f32,model:&ControllerOverviewModel<'_>,
    preference:Option<ViewScalePreference>,device_gear:Option<OverviewDeviceGear>,
)->(f32,Option<ControllerOverviewAction>,Rect) {
    if !primitives::rect_is_finite(view) || !view.is_positive() || !top.is_finite() {
        return (0.0, None, Rect::NOTHING);
    }
    use ControllerOverviewAction as Action;
    let s = controller_overview_frame_scale(ui, view, scale, preference);
    let clip = view.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(clip);
    let (caption, name) = current_layout_labels(model);
    let mut layout = overview_paint::overview_layout_named(
        &p, view, top, s, caption, name, model.can_edit,
    );
    // Conditional explanation only: layout provenance cannot prove official support.
    let community_hint=model.can_edit.then(||t!("For games without official controller support, browse Community Layouts."));
    let controller_note = overview_device_note(device_gear, model.can_view, model.can_edit);
    let mut community=overview_paint::community_hint_rect(&layout,s);
    if let Some(text)=community_hint {
        let pad=(11.0*s).min(community.width()*0.12);
        let h=overview_paint::controller_label_galley(&p,text,w::font(12.0*s),
            SpPalette::GREYNEUTRAL_12,(community.width()-2.0*pad).max(1.0),Align2::LEFT_CENTER).size().y+6.0*s;
        let extra=(h-community.height()).max(0.0);
        community.max.y+=extra;
        layout.edit=layout.edit.translate(vec2(0.0,extra));
        layout.inspect=layout.inspect.translate(vec2(0.0,extra));
        layout.settings=layout.settings.translate(vec2(0.0,extra));
        layout.top_h+=extra;
    }
    let note_top=layout.edit.bottom().max(layout.inspect.bottom()).max(layout.settings.bottom())+10.0*s;
    let note_h=controller_note.map_or(24.0*s,|text| {
        (24.0*s).max(overview_paint::controller_label_galley(&p,text,w::font(16.0*s),
            SpPalette::HIGH_EMPHASIS,layout.width,Align2::LEFT_CENTER).size().y+4.0*s)
    });
    let note=Rect::from_min_size(pos2(layout.left,note_top),vec2(layout.width,note_h));
    layout.top_h+=(note_h-24.0*s).max(0.0);
    let (left, section_w) = (layout.left, layout.width);
    let right = left + section_w;
    let state = observation(model.observed);
    let shown = match state {
        Observation::Detected(count) => count.min(MAX_VISIBLE_PADS),
        Observation::NotObserved | Observation::NoDevices => 0,
    };
    let quick_rows = 1 + model.can_open_input as usize + model.can_open_calibration as usize
        + model.device_preset_label.is_some() as usize;
    let quick_inset = (10.0 * s).min(section_w * 0.08);
    let quick_left = left + quick_inset;
    let quick_width = section_w - 2.0 * quick_inset;
    let quick_flow = model.quick.as_ref().map(|quick| {
        let labels = action_set_labels(quick);
        let sets = overview_paint::action_set_layout(
            &p, &labels, quick_left, quick_width, s, quick_geometry(quick_width, s).2,
        );
        let reason = action_set_reason_layout(&p, quick, &sets, quick_left, quick_width, s);
        (quick, sets, reason)
    });
    let actual_quick_h = if let Some((quick, sets, reason)) = &quick_flow {
        let (cols, gap, _, _, card_h) = quick_geometry(quick_width, s);
        let editable=model.can_edit&&ui.is_enabled();
        let note=extended_overview_note(quick,editable);
        let toggle_h=overview_paint::extended_card_layout(&p,quick_left,0.0,quick_width,s,
            t!("Enable Extended Buttons"),Some(&note)).card.height();
        let card_w = (quick_width - gap * (cols - 1) as f32) / cols as f32;
        let binding_labels = rear_binding_labels(quick);
        let (_,_,rear_card_h,_)=measured_rear_grid(&p,card_w,card_h,gap,s,&binding_labels);
        let rear_h = if rear_grid_visible(quick) {
            (4 / cols) as f32 * (rear_card_h + gap)
                + quick.r5_subcommand.as_deref().map_or(0.0, |label|
                    r5_sub_geometry(&p,quick_left,0.0,card_w,card_h,gap,s,label).height + gap)
        } else { 0.0 };
        let gyro_h=overview_paint::overview_gyro_layout(&p,quick_left,0.0,quick_width,s,card_h,
            t!("Gyro behavior"),quick.gyro_note,&quick.gyro_mode,editable&&quick.gyro_proof.is_some()).card.height();
        sets.height + reason.as_ref().map_or(0.0, |reason| reason.extra_height)
            + 12.0 * s + toggle_h + gap + rear_h + gyro_h + 16.0 * s
            + if quick.odin_test.is_some() { card_h + gap } else { 0.0 }
            + quick.odin_overview.map_or(0.0,|motion|odin_overview_layout(
                 &p,quick_width,s,card_h,motion,quick.gyro_mode==motion.status).height)
            + quick.axes.map_or(0.0,|_|overview_paint::overview_axes_height(s)
                + overview_axis_note(&p,quick_width,s).size().y+8.0*s)
    } else { 0.0 };
    // sp_row_action expands the hit target to 44 physical points. Space the
    // actual rows by that amount too, so adjacent targets never cover one another.
    let quick_h = (42.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let step = (44.0 * s).max(quick_h);
    let edit_target = model.can_edit && model.virtual_target_label.is_some();
    let target_hint = model.virtual_target_hint.map(|text|
        p.layout(text.to_owned(), w::font(14.0 * s), SpPalette::GREYNEUTRAL_12, section_w.max(1.0)));
    let target_rows_h = if edit_target { step * (1 + usize::from(model.virtual_face_label.is_some())) as f32 }
        else if model.virtual_target_label.is_some() { 28.0 * s } else { 0.0 };
    let target_h = target_rows_h + target_hint.as_ref().map_or(0.0, |hint| hint.size().y + 8.0 * s);
    let saved_rows = scoped_saved_layout_rows(model.quick.as_ref().and_then(|q| q.saved_layout.as_ref())
        .filter(|saved| saved.current.app == model.app_id));
    let summary_measure = controller_calibration_paint::CalibrationReadbackLayout::for_section(
        view, left, section_w, 0.0, s,
    );
    let saved_summary_h = summary_measure.paint_rows(&p.with_clip_rect(Rect::NOTHING), &saved_rows);
    let quick_heading=if model.quick.is_some(){t!("Quick Settings by Action Set")}else{t!("Quick Settings")};
    let heading_galley=overview_paint::controller_label_galley(&p,quick_heading,w::font_medium(16.0*s),
        SpPalette::HIGH_EMPHASIS,quick_width,Align2::LEFT_TOP);
    let quick_heading_h=(42.0*s).max(heading_galley.size().y+18.0*s);
    let device_status = section_w >= 220.0 * s;
    let device_caps = section_w >= 280.0 * s;
    let device_rows: Vec<_> = model.observed.into_iter().flat_map(|snapshot| {
        snapshot.controllers.iter().zip(roster_device_labels(snapshot)).take(shown)
    }).map(|(pad, title)| {
        let family = device_glyph_family(pad).filter(|_| device_status);
        let inset = if family.is_some() { 50.0 * s } else { 0.0 };
        let name_w = (section_w * if device_status { 0.60 } else { 1.0 } - inset).max(1.0);
        let name = device_title_galley(&p, &title, w::font(14.0 * s), SpPalette::HIGH_EMPHASIS, name_w);
        let text_h = name.size().y + if device_caps { 16.0 * s } else { 0.0 };
        let row_h = (44.0 * s).max(text_h + 9.0 * s);
        (pad, family, name, name_w, inset, text_h, row_h)
    }).collect();
    let device_rows_h: f32 = device_rows.iter().map(|row| row.6).sum();
    let controller_heading = match state {
        Observation::NotObserved => t!("Input unavailable").to_owned(),
        Observation::NoDevices => t!("No controllers detected").to_owned(),
        Observation::Detected(count) => format!("{} ({count})", t!("Controller")),
    };
    let controller_heading = if model.game_title.is_empty() { controller_heading } else {
        format!("{controller_heading} · {}", model.game_title)
    };
    let controller_heading_galley = device_title_galley(&p, &controller_heading, w::font_semibold(16.0 * s),
        SpPalette::HIGH_EMPHASIS, section_w);
    let controller_heading_h = (28.0 * s).max(controller_heading_galley.size().y + 6.0 * s);
    let bottom_layout_h = 100.0 * s + (controller_heading_h - 28.0 * s)
        + device_rows_h + step * quick_rows as f32
        + target_h + saved_summary_h + actual_quick_h + quick_heading_h-33.0*s;
    overview_paint::paint_overview_shell(
        &p, view, top, &layout, bottom_layout_h, s, t!("Current Button Layout"),
    );
    let catalog_cue = community_hint.map(|_| community);

    let id = model.app_id;
    let (catalog_activated, caption_visible) =
        current_layout_card(ui, focus, layout.current, catalog_cue, clip, model, s);
    let mut intent = catalog_activated.then_some(Action::ChooseLayout);
    overview_paint::paint_overview_notes_measured(&p, community, note, s, community_hint, controller_note);
    if model.can_view && quick_control(ui, focus, clip, view_layout_id(id), layout.inspect,
        t!("View Layout"), None, egui::Color32::from_rgb(26,159,255), false, true, s)
    { intent.get_or_insert(Action::ViewLayout); }
    if model.can_edit {
        let help = overview_help_rect(&layout, top, s);
        if quick_control_visual(ui, focus, clip, overview_help_id(id),
            help, t!("Controller help"), Some(t!("Controller help")),
            egui::Color32::from_rgb(46,49,52), false, true, s,None,
            Some(overview_paint::OverviewIcon::Help))
        { intent.get_or_insert(Action::OpenOverviewHelp); }
        crate::shell::protect_visible_controller_top(ui.ctx(), crate::shell::ControllerNoticeTop::Help,
            help.intersect(clip).intersect(ui.clip_rect()));
    }
    for (action, id, rect, icon, label, kind, enabled) in [
        (Action::EditLayout, edit_layout_id(id), layout.edit, None, t!("Edit Layout"), SpButtonKind::Neutral, model.can_edit),
        (Action::ViewLayout, view_layout_id(id), layout.inspect, None, t!("View Layout"), SpButtonKind::Neutral, false),
    ] {
        if action == Action::ViewLayout && model.can_view { continue; }
        if overview_button(ui, focus, clip, id, rect, icon, label, kind, enabled, s) && intent.is_none() {
            intent = Some(action);
        }
    }

    if overview_device_gear(ui,focus,clip,id,layout.settings,device_gear,s) && intent.is_none() {
        intent=Some(Action::OpenControllerDeviceGear(device_gear.map(OverviewDeviceGear::proof)));
    }

    let mut y = top + layout.top_h + 15.0 * s;
    p.galley(pos2(quick_left,y),heading_galley,SpPalette::HIGH_EMPHASIS);
    y += quick_heading_h;
    if let Some((quick, sets, reason)) = &quick_flow {
        y = draw_overview_quick(
            ui, focus, clip, model, quick, sets, reason.as_ref(),
            current_layout_recovery_reason(model).is_some() && caption_visible,
            quick_left, quick_width, y, s, &mut intent,
        );
    }
    let input = model.steam_input_preference.row_labels();
    {
        let projection=model.quick.as_ref().map(|quick|overview_quick_proof(ui,model,quick));
        let positional_release=ui.input(|i|i.raw.events.iter().any(|e|matches!(e,
            egui::Event::PointerButton{button:egui::PointerButton::Primary,pressed:false,..}
            |egui::Event::Touch{phase:egui::TouchPhase::End,..})));
        let mut quick_row = |key: &'static str, label: &str, value: &str, action| {
            let rect = Rect::from_min_size(pos2(left, y), vec2(section_w, quick_h));
            let subtitle = (key == "steaminput").then_some(input.0.as_str());
            let hit = primitives::sp_row_action(
                ui, focus, quick_id(id, key), rect, clip,
                label, subtitle, Some(value), false, s,
            );
            // A rear-grid expansion or newly wrapped bank name moves the row.
            // A release must not activate a different row or its new geometry.
            let target=Rect::from_center_size(rect.center(),vec2(
                rect.width().max(paint::MIN_HIT_TARGET_PX),rect.height().max(paint::MIN_HIT_TARGET_PX)));
            let stable=rear_sub_witness(ui,quick_id(id,key),target,clip,
                Id::new((projection,key,subtitle,value)),ui.is_enabled(),false);
            if ui.is_enabled() && rect.intersect(clip).is_positive() && hit.activated && intent.is_none()
                && (!positional_release || stable) {
                intent = Some(action);
            }
            y += step;
        };
        quick_row("rumble", t!("Controller vibration (rumble)"),
            if model.rumble_enabled { t!("On") } else { t!("Off") }, Action::OpenControllerSettings);
        if model.can_open_input {
            quick_row("steaminput", t!("Steam Input"), &input.1, Action::OpenSteamInput);
        }
        if let Some(preset) = model.device_preset_label {
            quick_row("device-preset", t!("Device emulation preset"), preset, Action::OpenDevicePreferences);
        }
        if model.can_open_calibration {
            quick_row(CALIBRATION_READBACK, t!("Calibration and advanced settings"), t!("Read-only"),
                Action::OpenCalibrationReadback);
        }
        if edit_target && let Some(target) = model.virtual_target_label {
            quick_row("virtual-target", t!("Virtual controller target"), target, Action::CycleVirtualTarget);
            if let Some(face) = model.virtual_face_label {
                quick_row("face-layout", t!("Face button labels"), face, Action::CycleFaceLayout);
            }
        }
    }
    if !edit_target && let Some(target) = model.virtual_target_label {
        paint::line(
            &p, pos2(left, y + 4.0 * s), Align2::LEFT_TOP,
            &format!("{}: {target}", t!("Virtual controller target")), w::font(14.0 * s),
            SpPalette::GREYNEUTRAL_12, section_w,
        );
        y += 28.0 * s;
    }
    if let Some(hint) = target_hint {
        let height = hint.size().y;
        p.galley(pos2(left, y + 4.0 * s), hint, SpPalette::GREYNEUTRAL_12);
        y += height + 8.0 * s;
    }
    y += 10.0 * s;
    paint::line_galley(&p, pos2(left, y), Align2::LEFT_TOP, &controller_heading,
        controller_heading_galley, SpPalette::HIGH_EMPHASIS);
    y += controller_heading_h;
    for (pad, family, name, name_w, inset, text_h, row_h) in device_rows {
        let cy = y + row_h * 0.5 - 3.0 * s;
        let name_top = cy - text_h * 0.5;
        if let Some(family) = family {
            for (idx, glyph) in [SteamGlyph::FaceConfirm, SteamGlyph::FaceBack].into_iter().enumerate() {
                let rect = Rect::from_center_size(
                    pos2(left + (12.0 + 24.0 * idx as f32) * s, cy), vec2(20.0 * s, 20.0 * s),
                );
                glyphs::paint_glyph(&p, rect, glyph, family, GlyphStyle::FooterLight, s);
            }
        }
        let live = has_input(pad);
        let cap_rows = [
            ReadbackRow { label: t!("Gyro"), value: observed_capability(live, pad.has_gyro) },
            ReadbackRow { label: t!("Game rumble"), value: observed_capability(live, pad.has_rumble) },
        ];
        let cap_pairs = deep_panel_labels(t!("Status")).display_rows(PanelRows::Ready(&cap_rows));
        let caps_y = name_top + name.size().y + 7.0 * s;
        p.galley(pos2(left + inset, name_top), name, SpPalette::HIGH_EMPHASIS);
        if device_caps {
            let caps = format!("{}: {} · {}: {}", cap_pairs[0].0, cap_pairs[0].1, cap_pairs[1].0, cap_pairs[1].1);
            paint::line(&p, pos2(left + inset, caps_y), Align2::LEFT_CENTER, &caps,
                w::font(11.5 * s), SpPalette::GREYNEUTRAL_11, name_w);
        }
        if device_status {
            let (label, ink) = if live {
                (t!("Connected"), SpPalette::PLAY_GREEN)
            } else {
                (t!("Input unavailable"), SpPalette::GREYNEUTRAL_12)
            };
            paint::line(&p, pos2(right, cy), Align2::RIGHT_CENTER, label, w::font(13.0 * s),
                ink, section_w * 0.35);
        }
        y += row_h;
    }

    let summary_h = controller_calibration_paint::CalibrationReadbackLayout::for_section(
        view, left, section_w, y, s,
    ).paint_rows(&p, &saved_rows);
    let total_h = (y - top + summary_h).max(layout.top_h + bottom_layout_h);

    (total_h, intent, layout.inspect.intersect(clip))
}

// The client exposes normalized global defaults, not a live per-controller
// calibration result. Do not fabricate a value if a future source is invalid.
fn calibration_percent(value: f32) -> String {
    if (0.0..=0.50).contains(&value) {
        format!("{:.1}%", value * 100.0)
    } else {
        t!("Unknown").into()
    }
}

fn calibration_sensitivity(value: f32) -> String {
    if (0.1..=4.0).contains(&value) {
        format!("{value:.2}\u{00d7}")
    } else {
        t!("Unknown").into()
    }
}

fn calibration_rows(values: Option<client::PadCalibration>) -> [(&'static str, String); 7] {
    let toggle = |on| if on { t!("On").to_owned() } else { t!("Off").to_owned() };
    let unavailable = || t!("Unavailable").to_owned();
    [
        (t!("Left stick deadzone"), values.map_or_else(unavailable, |v| calibration_percent(v.left_deadzone))),
        (t!("Right stick deadzone"), values.map_or_else(unavailable, |v| calibration_percent(v.right_deadzone))),
        (t!("Trigger threshold"), values.map_or_else(unavailable, |v| calibration_percent(v.trigger_threshold))),
        (t!("Gyro"), values.map_or_else(unavailable, |v| toggle(v.gyro_enabled))),
        (t!("Game rumble"), values.map_or_else(unavailable, |v| toggle(v.rumble_enabled))),
        (t!("Gyro sensitivity"), values.map_or_else(unavailable, |v| calibration_sensitivity(v.gyro_sensitivity))),
        (t!("Nintendo face-button layout (global)"), values.map_or_else(unavailable, |v| toggle(v.nintendo_layout))),
    ]
}

/// Native Steam-skin view of the current global settings. The only emitted
/// intent is Back. There are no sliders, edit handles, or device callbacks.
pub(crate) fn draw_calibration_with_axes(
    ui: &Ui, focus: &mut Focus, view: Rect, top: f32, scale: f32, app_id: AppId,
    values: Option<client::PadCalibration>,
    axes: Option<ControllerAxesReadback>,
) -> (f32, bool) {
    // Preserve compatibility until the host callsite supplies its observed
    // preference. A compatibility cap is not evidence of Auto.
    let s = legacy_controller_frame_scale(ui, view, scale);
    draw_calibration_with_axes_mode(ui, focus, view, top, s, app_id, values, axes, None)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_calibration_with_axes_mode(
    ui: &Ui, focus: &mut Focus, view: Rect, top: f32, scale: f32, app_id: AppId,
    values: Option<client::PadCalibration>,
    axes: Option<ControllerAxesReadback>,
    preference: Option<ViewScalePreference>,
) -> (f32, bool) {
    if !primitives::rect_is_finite(view) || !view.is_positive() || !top.is_finite() {
        return (0.0, false);
    }
    let s = controller_frame_scale(ui, view, scale, preference);
    let clip = view.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(clip);
    let layout = controller_calibration_paint::CalibrationReadbackLayout::new(view, top, s);
    let scope = format!("{} ({})", t!("Global settings"), t!("Read-only"));
    layout.paint_header(&p, t!("Calibration and advanced settings"), &scope);
    let close = overview_button(ui, focus, clip, calibration_back_id(app_id), layout.back,
        Some(icons::CARET_LEFT), t!("Back"), SpButtonKind::Neutral, true, s);
    let rows = calibration_rows(values);
    let _ = layout.paint_rows(&p, &rows);
    // The saved global deadzones above neither select a physical stick nor
    // prove motion. A fresh scoped sample alone permits drawing its marker.
    let axes = axes.filter(|a| a.app == app_id
        && a.owner != 0 && a.visit != 0 && a.instance != 0 && a.observation != 0);
    let lc = i18n::language().code() == "zh-CN";
    let left_label = if lc { "左摇杆输入" } else { t!("Left Inputs") };
    let right_label = if lc { "右摇杆输入" } else { t!("Right Inputs") };
    let draw_axis = |layout: &controller_calibration_paint::CalibrationReadbackLayout,
        route, label, reading: Option<(f32, f32)>| {
        let x = reading.map(|(x, _)| format!("{x:+.3}"));
        // The printed value is the controller axis (up is positive).
        let y = reading.map(|(_, y)| format!("{:+.3}", -y));
        let axis_rows = [
            ReadbackRow { label, value: if lc { ReadbackValue::Observed("原始轴") }
                else { ReadbackValue::Observed(t!("Raw axes")) } },
            ReadbackRow { label: "X",
                value: x.as_deref().map_or(ReadbackValue::Unknown, ReadbackValue::Observed) },
            ReadbackRow { label: "Y",
                value: y.as_deref().map_or(ReadbackValue::Unknown, ReadbackValue::Observed) },
        ];
        if let Some(a) = axes {
            let scope = ReadbackScope::Device {
                owner: a.owner, app: a.app, visit: a.visit,
                instance: u64::from(a.instance), observation: a.observation,
            };
            paint_calibration_deep_section(&p, layout, route, scope, Some((scope, &axis_rows)))
        } else {
            let unavailable = t!("Unknown");
            layout.paint_rows(&p, &[(label, unavailable), ("X", unavailable), ("Y", unavailable)])
        }
    };
    // Keep verified raw X/Y even when the selected settings are ambiguous.
    // The legacy unscoped route keeps its original rows.
    let calibration_status = axes.map_or(Some(t!("Unavailable")),
        |sample| sample.calibration.map(|source| source.label(lc)));
    let axis_start = if let Some(status) = calibration_status {
        layout.after_rows(rows.len()).paint_rows(&p, &[
            (t!("Calibration & Deadzones"), status),
        ]);
        rows.len() + 1
    } else {
        rows.len()
    };
    let _ = draw_axis(&layout.after_rows(axis_start), ROUTE_CAL_LEFT_INPUTS,
        left_label, axes.and_then(|a| a.left));
    let mut total_h = draw_axis(&layout.after_rows(axis_start + 3), ROUTE_CAL_RIGHT_INPUTS,
        right_label, axes.and_then(|a| a.right));
    if let Some(sample) = axes
        && let Some([left_fraction, right_fraction]) = match sample.calibration {
            Some(selected) => selected.fractions(),
            None => values.map(|global| [global.left_deadzone, global.right_deadzone]),
        }
        && (sample.left.is_some() || sample.right.is_some())
        && view.width() >= 900.0 * s
        && view.height() >= 600.0 * s
    {
        let section_w = (view.width() * 0.90).min(800.0 * s);
        let section_left = view.center().x - section_w * 0.5;
        let gauge_top = top + total_h + 8.0 * s;
        let gap = 16.0 * s;
        let half_w = ((section_w - gap) * 0.5).max(1.0);
        let gauge_h = (half_w * (controller_calibration_paint::CALIBRATION_STAGE_H_CSS
            / controller_calibration_paint::CALIBRATION_STAGE_W_CSS))
            .min(controller_calibration_paint::CALIBRATION_STAGE_H_CSS * s);
        for (idx, (side, dz_frac, reading)) in [
            (controller_calibration_paint::StickCalibrationSide::Left, left_fraction, sample.left),
            (controller_calibration_paint::StickCalibrationSide::Right, right_fraction, sample.right),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(stick) = reading else { continue };
            if !dz_frac.is_finite() || !(0.0..=0.5).contains(&dz_frac) { continue; }
            let stage = Rect::from_min_size(
                pos2(section_left + idx as f32 * (half_w + gap), gauge_top),
                vec2(half_w, gauge_h),
            );
            let gauge = controller_calibration_paint::StickDeadzoneGaugeLayout::compute(stage, side, s);
            let raw = controller_calibration_paint::calibration_deadzone_raw_from_fraction(dz_frac);
            controller_calibration_paint::paint_stick_deadzone_gauge(&p, &gauge, side, raw, stick);
        }
        total_h += gauge_h + 24.0 * s;
    }
    (total_h, close)
}

#[cfg(test)]
fn draw_calibration_readback(
    ui: &Ui, focus: &mut Focus, view: Rect, top: f32, scale: f32, app_id: AppId,
    values: Option<client::PadCalibration>,
) -> (f32, bool) {
    draw_calibration_with_axes(ui, focus, view, top, scale, app_id, values, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(family: ControllerFamily, backend: &'static str) -> DetectedController {
        DetectedController {
            id: "synthetic-pad".into(), name: "fixture".into(), family,
            vendor_id: 0, product_id: 0, connection: client::ConnectionKind::Unknown,
            slot: None, battery_percent: None, backend, has_rumble: false, has_gyro: false,
            live: client::LiveInput::default(),
        }
    }

    #[test]
    fn controller_status_requires_an_observed_snapshot_and_suppresses_metadata_glyphs() {
        assert_eq!(observation(None), Observation::NotObserved);
        assert_eq!(observation(Some(&DetectionSnapshot::default())), Observation::NotObserved);
        let mut observed = DetectionSnapshot { backend: "SDL3", ..Default::default() };
        assert_eq!(observation(Some(&observed)), Observation::NoDevices);
        observed.controllers.push(pad(ControllerFamily::Xbox, "sysfs"));
        assert_eq!(observation(Some(&observed)), Observation::Detected(1));
        assert!(!has_input(&observed.controllers[0]));
        assert_eq!(device_glyph_family(&observed.controllers[0]), None);
        for (family, glyph) in [
            (ControllerFamily::Xbox, GlyphFamily::Xbox),
            (ControllerFamily::PlayStation, GlyphFamily::PlayStation),
            (ControllerFamily::SwitchPro, GlyphFamily::Nintendo),
        ] {
            assert_eq!(device_glyph_family(&pad(family, "SDL3")), Some(glyph));
        }
        let mut generic = pad(ControllerFamily::Generic, "evdev");
        generic.vendor_id = 0x28de;
        generic.product_id = 0x1205;
        generic.name = "AYN Odin 3".into();
        assert_eq!(device_glyph_family(&generic), None);
        generic.name = "Steam Deck".into();
        assert_eq!(device_glyph_family(&generic), Some(GlyphFamily::SteamDeck));
        generic.name = "\u{202e}\n\t".into();
        assert_eq!(safe_device_label(&generic), t!("Controller"));
    }

    #[test]
    fn w53_controller_input_preference_and_current_policy_share_one_real_row() {
        let mut families = client::FamilyToggles { xbox:false, playstation:false, switch_pro:false, generic:false };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1400.0));
        let row = quick_id(42,"steaminput");
        for (ready,configured,observed,allow,choice,status) in [
            (true,1,1,false,t!("Enabled"),t!("Disabled")),
            (true,1,1,true,t!("Enabled"),t!("Enabled")),
            (true,2,2,true,t!("Disabled"),t!("Disabled")),
            (true,0,0,true,t!("Use global setting"),t!("Enabled")),
            (true,0,0,false,t!("Use global setting"),t!("Disabled")),
            (false,0,0,true,t!("Unknown"),t!("Unknown")),
            (true,0,1,true,t!("Unknown"),t!("Unknown")),
            (true,7,7,true,t!("Unknown"),t!("Unknown")),
            (true,1,1,false,t!("Enabled"),t!("Disabled")),
        ] {
            families.xbox=allow;
            let model=ControllerOverviewModel { app_id:42, game_title:"Synthetic game",
                steam_input_preference:ControllerInputPreference::from_readback(ready,configured,observed,&families),
                virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
                observed:None,layout_name:"Synthetic layout",can_edit:false,can_view:false,can_open_input:true,
                can_open_calibration:false,rumble_enabled:false,quick:None };
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                assert_eq!(draw_controller_overview(ui,&mut focus,view,0.0,1.0,&model).1,None);
                assert!(ui.ctx().read_response(row).is_some());
            });
            textures.finish(&mut out);
            let rect=ctx.read_response(row).unwrap().rect;
            for expected in [format!("{}: {choice}",t!("Per-game")),format!("{}: {status}",t!("Current"))] {
                assert!(out.shapes.iter().any(|item| matches!(&item.shape,egui::Shape::Text(text)
                    if text.galley.text()==expected && rect.contains(text.pos))), "{expected}");
            }
        }
    }

    fn test_action_sets() -> Vec<ActionSetPill> {
        ["Combat", "Menu"].into_iter()
            .map(|label| ActionSetPill { proof: Some(Id::new(label)), label: label.to_owned() }).collect()
    }

    #[test]
    fn w50_read_only_real_sets_keep_labels_and_browse_without_edit_targets() {
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,1080.0));
        let model=ControllerOverviewModel{
            app_id:42,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
            observed:None,layout_name:"Read-only fixture",can_edit:true,can_view:true,can_open_input:false,
            can_open_calibration:false,rumble_enabled:false,
            quick:Some(ControllerQuickSummary{extended_buttons_enabled:false, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:None,rear_input_missing:false,
                rear_bindings:["A","B","X","Y"].map(str::to_owned),r5_subcommand:None,r5_sub_proof:None,
                action_set_reason:Some(t!("Read only")),gyro_mode:t!("Input unavailable").to_owned(), gyro_note:None, gyro_proof:None, odin_test:None, odin_overview: None,
                action_sets:vec![ActionSetPill{proof:None,label:"Verified source set".into()}],
                active_action_set:None,saved_layout:None,axes:None}),
        };
        let quick=model.quick.as_ref().unwrap();
        assert_eq!(action_set_labels(quick),vec!["Verified source set",t!("Browse Action Sets")]);
        assert!(action_set_browse_needed(quick));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus=Focus::default();
        let mut target=None;
        let mut intent=None;
        for (time,edge) in [(1.0,None),(1.1,Some(true)),(1.2,Some(false))]{
            let events=if let Some(pressed)=edge{
                let pos=target.unwrap();
                vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
                    pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}]
            }else{vec![]};
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),time:Some(time),events,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                intent=draw_controller_overview(ui,&mut focus,view,0.0,1.0,&model).1;
            });
            textures.finish(&mut out);
            let labels:Vec<_>=out.shapes.iter().filter_map(|shape|match &shape.shape{
                egui::Shape::Text(text)=>Some(text.galley.text()), _=>None
            }).collect();
            assert!(labels.contains(&"Verified source set"));
            assert!(labels.contains(&t!("Read only")));
            assert!(ctx.read_response(Id::new(("bp-read-only-action-set",42u32,0usize))).is_none());
            let browse=ctx.read_response(overview_action_set_id(42,None)).expect("real browse navigation");
            assert!(view.contains_rect(browse.interact_rect));
            if edge.is_none(){target=Some(browse.interact_rect.center());}
            if edge!=Some(false){assert_eq!(intent,None);}
        }
        assert_eq!(intent,Some(ControllerOverviewAction::SelectActionSet(None)));
    }

    #[test]
    fn w51_missing_source_browse_pill_accepts_a_only_on_registered_visible_recovery() {
        use ControllerOverviewAction as Action;
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,1800.0));
            let mut fixture=ControllerOverviewModel {
                app_id:42,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
                virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
                observed:None,layout_name:"Synthetic layout",can_edit:true,can_view:true,can_open_input:false,
                can_open_calibration:false,rumble_enabled:false,
                quick:Some(ControllerQuickSummary{extended_buttons_enabled:false, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:None,rear_input_missing:false,
                    rear_bindings:["A","B","X","Y"].map(str::to_owned),r5_subcommand:None,r5_sub_proof:None,
                    action_set_reason:Some(t!("No source layout")),gyro_mode:t!("Checking…").to_owned(), gyro_note:None, gyro_proof:None, odin_test:None, odin_overview: None,
                    action_sets:vec![],active_action_set:None,saved_layout:None,axes:None}),
            };
            let id=overview_action_set_id(fixture.app_id,None);
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                assert_eq!(draw_controller_overview_mode(ui,&mut focus,view,0.0,s,&fixture,None).1,None);
                let response=ui.ctx().read_response(id).expect("registered real recovery pill");
                assert!(response.interact_rect.is_positive() && view.contains_rect(response.interact_rect));
                // Focus the real registered row, not a test-only action dispatch.
                focus.current=Some(response.id);
                let quick=fixture.quick.as_ref().unwrap();
                assert_eq!(action_set_labels(quick),vec![t!("Browse Action Sets")]);
                assert!(quick.active_action_set.is_none());
            });
            textures.finish(&mut out);
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                focus.begin(ui,None,true);
                assert_eq!(draw_controller_overview_mode(ui,&mut focus,view,0.0,s,&fixture,None).1,Some(Action::SelectActionSet(None)));
            });
            textures.finish(&mut out);
            // Readback supersedes recovery: the old action cannot remain a hit
            // target when the actual source supplies selectable identities.
            fixture.quick.as_mut().unwrap().action_sets=test_action_sets();
            fixture.quick.as_mut().unwrap().action_set_reason=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                assert_eq!(draw_controller_overview_mode(ui,&mut focus,view,0.0,s,&fixture,None).1,None);
                assert!(!action_set_browse_needed(fixture.quick.as_ref().unwrap()));
                for pill in &fixture.quick.as_ref().unwrap().action_sets {
                    let proof = pill.proof.expect("actual fixture source proof");
                    assert!(ui.ctx().read_response(overview_action_set_id(fixture.app_id,Some(proof))).is_some());
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_game_layout_source_card_shows_read_state_and_opens_only_catalog() {
        use ControllerOverviewAction as Action;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1080.0));
        let layout = overview_layout(view, 0.0, 1.0);
        for (reason, readable, can_edit) in [
            (Some(t!("Checking layout")), false, true),
            (Some(t!("No source layout")), false, true),
            (Some(t!("Source layout unavailable")), false, true),
            (Some(t!("Read only")), true, true),
            (Some(t!("No source layout")), false, false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let app_id = 42;
            let model = ControllerOverviewModel {
                app_id,
                game_title: "Synthetic game",
                steam_input_preference: ControllerInputPreference::Enabled,
                virtual_target_label: None,
                virtual_face_label: None,
                virtual_target_hint: None,
                device_preset_label: None,
                observed: None,
                layout_name: "Original layout choice",
                can_edit,
                can_view: true,
                can_open_input: false,
                can_open_calibration: false,
                rumble_enabled: false,
                quick: Some(ControllerQuickSummary {
                    extended_buttons_enabled: false, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:None,rear_input_missing:false,
                    rear_bindings: ["A", "B", "X", "Y"].map(str::to_owned),
                    r5_subcommand: None,
                    r5_sub_proof: None,
                    action_set_reason: reason,
                    gyro_mode: t!("Input unavailable").to_owned(), gyro_note:None, gyro_proof: None,
                    odin_test: None, odin_overview: None,
                    action_sets: if readable {
                        vec![ActionSetPill { proof: None, label: "Real source set".into() }]
                    } else { Vec::new() },
                    active_action_set: None,
                    saved_layout: None,
                    axes: None,
                }),
            };
            let chooser = choose_layout_id(app_id);
            let raw = || egui::RawInput { screen_rect: Some(view), ..Default::default() };
            let mut intent = None;
            let mut out = ctx.run_ui(raw(), |ui| {
                focus.begin(ui, None, false);
                intent = draw_controller_overview_mode(ui, &mut focus, view, 0.0, 1.0, &model, None).1;
            });
            textures.finish(&mut out);
            assert_eq!(intent, None);
            let card_contains = |label: &str| out.shapes.iter().any(|item| match &item.shape {
                egui::Shape::Text(text) => text.galley.text() == label && layout.current.contains(text.pos),
                _ => false,
            });
            if can_edit && !readable {
                assert!(card_contains(reason.unwrap()));
                assert!(card_contains(t!("Browse Layouts")));
                assert!(!card_contains(model.layout_name));
            } else {
                assert!(card_contains(t!("Current Layout")));
                assert!(card_contains(model.layout_name));
                assert!(!card_contains(t!("Browse Layouts")));
            }
            assert_eq!(ctx.read_response(chooser).is_some(), can_edit);
            assert_eq!(ctx.read_response(edit_layout_id(app_id)).is_some(), can_edit);
            assert!(ctx.read_response(view_layout_id(app_id)).is_some());
            focus.current = Some(chooser);
            let mut out = ctx.run_ui(raw(), |ui| {
                focus.begin(ui, None, true);
                intent = draw_controller_overview_mode(ui, &mut focus, view, 0.0, 1.0, &model, None).1;
            });
            textures.finish(&mut out);
            assert_eq!(intent, can_edit.then_some(Action::ChooseLayout));
        }
    }

    #[test]
    fn controller_overview_pointer_routes_visible_controls_without_legacy_list() {
        use ControllerOverviewAction as Action;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let layout = overview_layout(view, 0.0, 1.0);
        // The native 1x row is 44pt high so View Layout has a full target
        // without sp_button's hit-rect expansion. The gear stays 40pt wide.
        assert_eq!(layout.settings.size(), vec2(40.0, 44.0));
        assert_eq!(layout.inspect.height(), 44.0);
        assert_eq!(layout.current.width(), 800.0);
        assert_eq!(layout.edit.center().y, layout.inspect.center().y);

        // The official 1080p overview has a 40x40 CSS gear at 1.42x.
        let reference = overview_layout(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
            0.0,
            1.42,
        );
        assert!((reference.settings.width() - 56.8).abs() < 0.1);
        assert!((reference.settings.height() - 56.8).abs() < 0.1);
        let mut fixture = ControllerOverviewModel {
            app_id: 42, game_title: "Synthetic game", steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None, device_preset_label: None, observed: None, layout_name: "Fixture layout",
            can_edit: true, can_view: true, can_open_input: true, can_open_calibration: true, rumble_enabled: true,
            quick: Some(ControllerQuickSummary {
                extended_buttons_enabled: true, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:None,rear_input_missing:false,
                rear_bindings: ["A", "B", "X", "Y"].map(str::to_owned),
                r5_subcommand: Some(t!("Add command").into()), r5_sub_proof: Some(Id::new("synthetic-r5-scope")), action_set_reason: None,
                gyro_mode: "Off".to_owned(), gyro_note:None, gyro_proof: None, odin_test: None, odin_overview: None, action_sets: test_action_sets(), active_action_set: Some(1), saved_layout: None, axes: None,
            }),
        };
        for (point, expected) in [
            (Some(layout.current.center()), Action::ChooseLayout),
            (Some(overview_paint::community_hint_rect(&layout, 1.0).center()), Action::ChooseLayout),
            (Some(layout.edit.center()), Action::EditLayout),
            (Some(layout.inspect.center()), Action::ViewLayout),
            (Some(layout.settings.center()), Action::OpenControllerDeviceGear(None)),
            (Some(overview_help_rect(&layout, 0.0, 1.0).center()), Action::OpenOverviewHelp),
            (None, Action::SelectActionSet(Some(Id::new("Combat")))),
            (None, Action::SelectActionSet(Some(Id::new("Menu")))),
            (None, Action::SelectActionSet(None)),
            (Some(pos2(view.center().x, layout.top_h + 48.0
                + quick_geometry(layout.width, 1.0).2 + 12.0 + quick_geometry(layout.width, 1.0).3 / 2.0)),
                Action::ToggleExtendedButtons(true)),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut actual = None;
            let quick = fixture.quick.as_mut().unwrap();
            quick.action_sets = test_action_sets();
            quick.active_action_set = Some(1);
            if expected == Action::SelectActionSet(None) {
                quick.action_sets.clear();
                quick.active_action_set = None;
            }
            let mut target = point;
            let pointer = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            for (time, edge) in [(1.0, None), (1.04, Some(true)), (1.09, Some(false))] {
                let events = if let Some(pressed) = edge {
                    let target = target.expect("real target after warm frame");
                    if pressed { vec![egui::Event::PointerMoved(target), pointer(target, true)] }
                    else { vec![pointer(target, false)] }
                } else { vec![] };
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), time: Some(time), events,
                    ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    actual = draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &fixture).1;
                });
                textures.finish(&mut out);
                if edge.is_none() {
                    let hit = |id| {
                        crate::test_textures::last_pass_widget(&ctx, id)
                            .expect("visible toolbar control registered this pass")
                            .interact_rect
                    };
                    let gear = hit(settings_id(fixture.app_id));
                    let edit = hit(edit_layout_id(fixture.app_id));
                    let inspect = hit(view_layout_id(fixture.app_id));
                    assert_eq!(gear.size(), vec2(44.0, 44.0));
                    assert_eq!(inspect.height(), 44.0);
                    assert_eq!(gear.center().y, edit.center().y);
                    assert_eq!(edit.center().y, inspect.center().y);
                    assert!(view.contains_rect(gear) && view.contains_rect(inspect));
                    assert!(!gear.intersect(edit).is_positive());
                    assert!(!edit.intersect(inspect).is_positive());
                }
                let labels: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                }).collect();
                assert!(labels.iter().any(|s| s.contains("Fixture layout")));
                assert!(labels.contains(&t!("Current Button Layout")));
                assert!(!labels.contains(&t!("Controller settings")));
                assert!(labels.contains(&t!("For games without official controller support, browse Community Layouts.")));
                assert!(labels.contains(&t!("Quick Settings by Action Set")));
                assert!(!labels.contains(&t!("Enable Steam Input")));
                if target.is_none() {
                    let Action::SelectActionSet(proof) = expected else { unreachable!() };
                    let id = overview_action_set_id(fixture.app_id, proof);
                    let hit = ctx.read_response(id).expect("real Action Set pill");
                    assert!(hit.interact_rect.is_positive() && view.contains_rect(hit.interact_rect));
                    if let Some(proof) = proof {
                        let other = if proof == Id::new("Combat") { "Menu" } else { "Combat" };
                        let other_hit = ctx.read_response(overview_action_set_id(fixture.app_id, Some(Id::new(other))))
                            .expect("both independently focusable pills");
                        assert!(!hit.interact_rect.intersects(other_hit.interact_rect));
                        assert!(labels.iter().any(|label| label.contains("Combat")));
                        assert!(labels.iter().any(|label| label.contains("Menu")));
                    } else {
                        assert!(labels.contains(&t!("Browse Action Sets")));
                        assert!(ctx.read_response(overview_action_set_id(fixture.app_id, Some(Id::new("Combat")))).is_none());
                    }
                    target = Some(hit.interact_rect.center());
                }
                if time < 1.09 {
                    assert_eq!(actual, None);
                }
            }
            assert_eq!(actual, Some(expected));
        }
    }

    #[test]
    fn w52_odin_motion_overview_real_settings_navigation_and_status_at_scales() {
        use crate::bigpicture::{BigPicture,Page};
        use ControllerOverviewAction as A;
        for (scale,lang) in [(1.0,i18n::Lang::English),(1.42,i18n::Lang::SimplifiedChinese),(1.5,i18n::Lang::French)] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,1800.0));
            let mut bp=BigPicture::default();
            let id=42;
            bp.stack.push(Page::Controller(id));
            let opener=odin_game_settings_id(id);
            let old=Id::new("managed-motion-source-old");
            let fresh=Id::new("managed-motion-source-fresh");
            let status=i18n::tr_for_language(lang,"Odin · Waiting for motion");
            let ready_reason=i18n::tr_for_language(lang,"Odin gyro as mouse");
            let denied_reason=i18n::tr_for_language(lang,"Input unavailable");
            let outside_game=i18n::tr_for_language(lang,"Start this game to configure Odin gyro as mouse.");
            let mut fixture=ControllerOverviewModel {
                app_id:id,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
                virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
                observed:None,layout_name:"Fixture",can_edit:true,can_view:true,can_open_input:false,
                can_open_calibration:false,rumble_enabled:false,quick:Some(ControllerQuickSummary{
                    extended_buttons_enabled:false,rear_origin:RearBindingOrigin::Initial,rear_scope_proof:None,rear_input_missing:false,
                    rear_bindings:["A","B","X","Y"].map(str::to_owned),r5_subcommand:None,r5_sub_proof:None,
                    action_set_reason:None,gyro_mode:t!("Gyroscope inspection only").to_owned(), gyro_note:None, gyro_proof:None,
                    odin_test:None,odin_overview:None,action_sets:test_action_sets(),active_action_set:None,
                    saved_layout:None,axes:None,
                }),
            };
            for (proof,reason,pressed,want) in [
                (None,outside_game,true,None),(None,denied_reason,true,None),
                (Some(old),ready_reason,false,None),(Some(fresh),ready_reason,true,None),
                (Some(fresh),ready_reason,false,None),(Some(fresh),ready_reason,true,Some(A::OpenOdinGameSettings(fresh))),
            ] {
                // No SDL source, no calibrated/readback claim: only the
                // current same-game settings navigation can be interactive.
                fixture.quick.as_mut().unwrap().odin_overview=Some(OdinMotionOverview{status,reason,settings:proof});
                let mut actual=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                    bp.focus.current=Some(opener);
                    bp.focus.begin(ui,None,pressed);
                    let intent=draw_controller_overview_mode(ui,&mut bp.focus,view,0.0,scale,&fixture,None).1;
                    if ui.ctx().current_pass_index()==0 {
                        actual=intent;
                        assert!(ui.ctx().read_response(overview_gyro_id(id)).is_none());
                        if proof.is_none(){assert!(ui.ctx().read_response(opener).is_none());}
                        else {
                            let rect=ui.ctx().read_response(opener).unwrap().rect;
                            assert!(view.contains_rect(rect));
                            if actual==Some(A::OpenOdinGameSettings(fresh)) {
                                assert!(take_odin_game_settings_witness(ui,id,rect,fresh));
                                assert!(!take_odin_game_settings_witness(ui,id,rect,fresh));
                            }
                        }
                    }
                });
                textures.finish(&mut out);
                assert_eq!(actual,want);
                assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)
                    if text.galley.text()==status && !text.galley.elided)));
                assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)
                    if text.galley.text()==reason && !text.galley.elided)));
                if actual==Some(A::OpenOdinGameSettings(fresh)) {
                    // Same original host action and B stack, never inline
                    // writes to gyro preferences, input routing or calibration.
                    bp.open_settings_at(crate::bigpicture::settings::CONTROLLER,1.0);
                    assert_eq!(bp.page(),Page::Settings);
                    bp.back(2.0);
                    assert_eq!(bp.page(),Page::Controller(id));
                }
            }
        }
    }

    #[test]
    fn w52_odin_motion_settings_touch_cannot_follow_reader_generation() {
        use ControllerOverviewAction as A;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,1800.0));
        let mut focus=Focus::default();
        let id=42;
        let target=odin_game_settings_id(id);
        let old=Id::new("old-current-reader");
        let fresh=Id::new("new-current-reader");
        let mut model=ControllerOverviewModel{
            app_id:id,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,
            device_preset_label:None,observed:None,layout_name:"Fixture",can_edit:true,can_view:true,
            can_open_input:false,can_open_calibration:false,rumble_enabled:false,
            quick:Some(ControllerQuickSummary{
                extended_buttons_enabled:false,rear_origin:RearBindingOrigin::Initial,rear_scope_proof:None,rear_input_missing:false,
                rear_bindings:["A","B","X","Y"].map(str::to_owned),r5_subcommand:None,r5_sub_proof:None,
                action_set_reason:None,gyro_mode:t!("Gyroscope inspection only").to_owned(), gyro_note:None, gyro_proof:None,odin_test:None,
                odin_overview:Some(OdinMotionOverview{status:"Synthetic motion",reason:"Exact game",settings:Some(old)}),
                action_sets:test_action_sets(),active_action_set:None,saved_layout:None,axes:None,
            }),
        };
        let mut pos=None;
        let mut time=1.0;
        for (proof,edge,want) in [(old,None,None),(old,Some(true),None),(fresh,Some(false),None),
            (fresh,None,None),(fresh,Some(true),None),(fresh,Some(false),Some(A::OpenOdinGameSettings(fresh)))] {
            model.quick.as_mut().unwrap().odin_overview.as_mut().unwrap().settings=Some(proof);
            let events=match (edge,pos) {
                (Some(pressed),Some(pos))=>vec![
                    egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
                        phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE},
                ],_=>vec![],
            };
            let mut actual=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),time:Some(time),focused:true,events,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                let intent=draw_controller_overview_mode(ui,&mut focus,view,0.0,1.42,&model,None).1;
                if ui.ctx().current_pass_index()==0{
                    actual=intent;
                    let hit=ui.ctx().read_response(target).unwrap();
                    assert!(view.contains_rect(hit.rect));
                    pos=Some(hit.rect.center());
                    if actual==Some(A::OpenOdinGameSettings(fresh)) {
                        // The real current touch release must publish the
                        // same viewport/frame/rect witness exactly once.
                        assert!(take_odin_game_settings_witness(ui,id,hit.rect,fresh));
                        assert!(!take_odin_game_settings_witness(ui,id,hit.rect,fresh));
                    }
                }
            });
            textures.finish(&mut out);
            assert_eq!(actual,want);
            time+=0.1;
        }
    }

    #[test]
    fn w52_controller_browse_arrow_protects_only_real_painted_glyph_not_card() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,1600.0));
        let mut focus=Focus::default();
        let id=42;
        let mut model=ControllerOverviewModel{
            app_id:id,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,
            device_preset_label:None,observed:None,layout_name:"Fixture layout",can_edit:true,can_view:false,
            can_open_input:false,can_open_calibration:false,rumble_enabled:false,quick:None,
        };
        for scale in [1.0,1.42,1.5] {
            for editing in [true,false] {
                model.can_edit=editing;
                let mut protection=None;
                let mut card=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                    focus.begin(ui,None,false);
                    assert!(draw_controller_overview_mode(ui,&mut focus,view,0.0,scale,&model,None).1.is_none());
                    if ui.ctx().current_pass_index()==0{
                        protection=crate::shell::painted_controller_notice_top(ui.ctx())[3];
                        if editing {card=ui.ctx().read_response(choose_layout_id(id)).map(|r|r.rect);}
                    }
                });
                textures.finish(&mut out);
                if editing {
                    let arrow=protection.expect("real emitted Browse arrow");
                    let card=card.expect("original actual Browse target");
                    assert!(card.contains_rect(arrow)&&arrow.is_positive()&&arrow.width()<card.width()*0.2);
                    assert!(arrow.center().x>card.center().x);
                    assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)
                        if text.galley.text()==icons::CARET_RIGHT
                            && arrow.expand(1.0).intersects(text.galley.mesh_bounds.translate(text.pos.to_vec2())))));
                } else {assert!(protection.is_none());}
            }
        }
    }

    #[test]
    fn w50_gyro_overview_requires_current_painted_qualification_not_sensor_advertisement() {
        use ControllerOverviewAction as A;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1400.0,1600.0));
        let mut focus=Focus::default();
        let id=42;
        let opener=overview_gyro_id(id);
        let old=Id::new("synthetic-gyro-old-connection");
        let current=Id::new("synthetic-gyro-current-connection");
        let mut fixture=ControllerOverviewModel{
            app_id:id,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
            observed:None,layout_name:"Fixture",can_edit:true,can_view:true,can_open_input:false,can_open_calibration:false,
            rumble_enabled:false,quick:Some(ControllerQuickSummary{
                extended_buttons_enabled:false, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:None,rear_input_missing:false,rear_bindings:["A","B","X","Y"].map(str::to_owned),
                r5_subcommand:None,r5_sub_proof:None,action_set_reason:None,gyro_mode:"Off".to_owned(), gyro_note:None, gyro_proof:None, odin_test:None, odin_overview: None,
                action_sets:test_action_sets(),active_action_set:Some(0),saved_layout:None,axes:None,
            }),
        };
        for (proof,pressed,want) in [
            (None,true,None),(Some(old),false,None),(Some(current),true,None),
            (Some(current),false,None),(Some(current),true,Some(A::OpenOverviewGyro(current))),
        ] {
            let quick=fixture.quick.as_mut().unwrap();
            quick.gyro_proof=proof;
            quick.gyro_mode=(if proof.is_some(){"Off"}else{"Fixture motion detected"}).to_owned();
            quick.gyro_note=proof.is_none().then_some(t!("Gyroscope inspection only"));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                focus.current=Some(opener);
                focus.begin(ui,None,pressed);
                let action=draw_controller_overview(ui,&mut focus,view,0.0,1.0,&fixture).1;
                if ui.ctx().current_pass_index()==0{
                    assert_eq!(action,want);
                    if proof.is_none(){assert!(ui.ctx().read_response(opener).is_none());}
                    if action.is_some(){
                        let card=ui.ctx().read_response(opener).unwrap().rect;
                        assert!(take_overview_gyro_witness(ui,id,card,current));
                        assert!(!take_overview_gyro_witness(ui,id,card,current));
                    }
                }
            });
            textures.finish(&mut out);
            if proof.is_none() {
                let painted=|label:&str|out.shapes.iter().any(|shape|
                    matches!(&shape.shape,egui::Shape::Text(text) if text.galley.text()==label));
                assert!(painted("Fixture motion detected"));
                assert!(painted(t!("Gyroscope inspection only")));
            }
        }
    }

    #[test]
    fn w50_r5_independent_sub_geometry_and_stale_contact_guard() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,1080.0));
        let mut output=ctx.run_ui(egui::RawInput {screen_rect:Some(view),..Default::default()},|ui|{
            for s in [1.0,1.25,1.42,1.5] {
                let card_w=387.0*s;
                let geometry=r5_sub_geometry(ui.painter(),10.0,20.0,card_w,64.0*s,6.0*s,s,"Add command");
                assert!((geometry.card.width()-card_w).abs()<0.01);
                assert!(geometry.sub.right()<geometry.gear.left());
                assert!(geometry.card.contains_rect(geometry.sub)&&geometry.card.contains_rect(geometry.gear));
                assert!(geometry.arrow.unwrap().right()<geometry.badge.unwrap().left());
                assert!(geometry.badge.unwrap().right()<geometry.sub.left());
                assert!((geometry.sub.width()-200.0*s).abs()<1.0);
                let narrow=r5_sub_geometry(ui.painter(),10.0,20.0,120.0*s,64.0*s,6.0*s,s,
                    "A deliberately long secondary command label that must never cover its gear");
                assert!(narrow.sub.bottom()<narrow.gear.top());
                assert!(narrow.sub.height()>0.0&&narrow.gear.height()>=paint::MIN_HIT_TARGET_PX);
                assert!(narrow.height>=narrow.gear.bottom()-20.0);
            }
        });
        textures.finish(&mut output);
        let id=Id::new("r5-sub-contact");
        let a=Id::new("old-scope");
        let b=Id::new("new-scope");
        let rect=Rect::from_min_size(pos2(100.0,100.0),vec2(200.0,50.0));
        let shifted=rect.translate(vec2(20.0,0.0));
        for (proof,card,edge,want) in [
            (a,rect,None,false),(a,rect,Some(true),true),(b,rect,Some(false),false),
            (b,rect,None,true),(b,rect,Some(true),true),(b,shifted,Some(false),false),
            (b,shifted,None,true),(b,shifted,Some(true),true),(b,shifted,Some(false),true),
        ] {
            let events=edge.map(|pressed|vec![egui::Event::PointerButton{
                pos:card.center(),button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE
            }]).unwrap_or_default();
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,events,..Default::default()},|ui|{
                let actual=rear_sub_witness(ui,id,card,view,proof,true,edge==Some(false));
                if ui.ctx().current_pass_index()==0 {assert_eq!(actual,want);}
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w45_long_overview_labels_keep_real_set_proofs_and_rear_order_at_150_percent() {
        use ControllerOverviewAction as Action;
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(720.0,2400.0));
        let prefix="A very long synthetic action set caption with identical first words ";
        let names=[format!("{prefix} alpha"),format!("{prefix} beta"),format!("{prefix} gamma")];
        let proofs=[Id::new("fixture-a"),Id::new("fixture-b"),Id::new("fixture-c")];
        let long="Synthetic current layout name with an exceptionally long distinct suffix ".repeat(3);
        let chords=["L4 · Ctrl + Shift + Key F12 / command alpha",
            "R4 · Ctrl + Shift + Key F11 / command beta",
            "L5 · Alt + Meta + Key F10 / command gamma",
            "R5 · Ctrl + Alt + Key F9 / command delta"].map(str::to_owned);
        let model=ControllerOverviewModel{
            app_id:42,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,observed:None,
            layout_name:&long,can_edit:true,can_view:true,can_open_input:false,can_open_calibration:false,rumble_enabled:false,
            quick:Some(ControllerQuickSummary{extended_buttons_enabled:true, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:Some(Id::new("rear-fixture-source")),rear_input_missing:false,rear_bindings:chords.clone(),gyro_mode:"Off".to_owned(), gyro_note:None, gyro_proof:None, odin_test:None, odin_overview: None,
                 r5_subcommand:Some(chords[3].clone()),r5_sub_proof:Some(Id::new("long-sub-proof")),action_set_reason:None,
                 action_sets:names.iter().zip(proofs).map(|(label,proof)|ActionSetPill{proof:Some(proof),label:label.clone()}).collect(),
                active_action_set:Some(1),saved_layout:None,axes:None}),
        };
        let targets = std::iter::once((
            overview_action_set_id(42, Some(proofs[1])), Action::SelectActionSet(Some(proofs[1])),
        )).chain((0..4).flat_map(|slot| {
            [PaddleSource::Binding, PaddleSource::Gear].map(move |source| {
                (source.opener(42, slot).unwrap(), Action::OpenPaddle(slot, source))
            })
        })).chain([
            (overview_r5_subcommand_id(42), Action::OpenPaddle(3, PaddleSource::Subcommand)),
            (overview_r5_commands_id(42), Action::OpenPaddle(3, PaddleSource::Commands)),
        ]);
        for (id,want) in targets {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let mut target=None;
            let mut action=None;
            for (time,edge) in [(1.0,None),(1.1,Some(true)),(1.2,Some(false))] {
                let events=if let Some(pressed)=edge{
                    let pos=target.unwrap();
                    vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
                        pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}]
                }else{vec![]};
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),time:Some(time),events,..Default::default()},|ui|{
                    focus.begin(ui,None,false);
                    action=draw_controller_overview_mode(ui,&mut focus,view,0.0,1.5,&model,None).1;
                });
                textures.finish(&mut out);
                if edge.is_none(){
                    let hit=|id|ctx.read_response(id).expect("registered production control").rect;
                    let pills=proofs.map(|proof|hit(overview_action_set_id(42,Some(proof))));
                    for (i,r) in pills.iter().enumerate(){assert!(view.contains_rect(*r));assert!(pills[i+1..].iter().all(|other|!r.intersect(*other).is_positive()));}
                    let rear=std::array::from_fn::<_,8,_>(|i|hit(overview_paddle_id(42,i/2,i%2==1)));
                    for(i,r)in rear.iter().enumerate(){assert!(view.contains_rect(*r));assert!(rear[i+1..].iter().all(|other|!r.intersect(*other).is_positive()));}
                    assert!(rear[0].right()<rear[2].left() && rear[0].bottom()<rear[4].top());
                    let labels=out.shapes.iter().filter_map(|s|match &s.shape{
                        egui::Shape::Text(t)=>Some(t.galley.text()),_=>None
                    }).collect::<Vec<_>>();
                    assert!(labels.contains(&long.as_str()));
                    for label in names.iter().chain(chords.iter()){assert!(labels.contains(&label.as_str()));}
                    target=Some(hit(id).center());
                }
                if time<1.2{assert_eq!(action,None);}
            }
            assert_eq!(action,Some(want));
        }
    }

    #[test]
    fn ui_w06_paddle_card_and_gear_have_distinct_targets_without_fake_gyro() {
        use ControllerOverviewAction as Action;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1000.0));
        let fixture = ControllerOverviewModel {
            app_id: 42, game_title: "Synthetic game", steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
            device_preset_label: None, observed: None, layout_name: "Fixture layout",
            can_edit: true, can_view: true, can_open_input: false, can_open_calibration: false, rumble_enabled: false,
            quick: Some(ControllerQuickSummary { extended_buttons_enabled: true, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:Some(Id::new("rear-fixture-source")),rear_input_missing:false, rear_bindings: ["A", "B", "X", "Y"].map(str::to_owned),
                r5_subcommand: Some(t!("Add command").into()), r5_sub_proof: Some(Id::new("synthetic-r5-scope")), action_set_reason: None,
                gyro_mode: "Off".to_owned(), gyro_note:None, gyro_proof: None, odin_test: None, odin_overview: None, action_sets: test_action_sets(), active_action_set: Some(0), saved_layout: None, axes: None, }),
        };
        for (target, expected) in [
            (overview_paddle_id(42, 2, false), Some(Action::OpenPaddle(2, PaddleSource::Binding))),
            (overview_paddle_id(42, 2, true), Some(Action::OpenPaddle(2, PaddleSource::Gear))),
            (overview_paddle_id(42, 3, false), Some(Action::OpenPaddle(3, PaddleSource::Binding))),
            (overview_paddle_id(42, 3, true), Some(Action::OpenPaddle(3, PaddleSource::Gear))),
            (overview_r5_commands_id(42), Some(Action::OpenPaddle(3, PaddleSource::Commands))),
            (overview_r5_subcommand_id(42), Some(Action::OpenPaddle(3, PaddleSource::Subcommand))),
            (overview_gyro_id(42), None),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                focus.current = Some(target);
                focus.begin(ui, None, false);
                assert_eq!(draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &fixture).1,None);
            });
            textures.finish(&mut out);
            let mut out=ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                focus.current = Some(target);
                focus.begin(ui, None, true);
                assert_eq!(draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &fixture).1, expected);
                let rect_for = |slot, gear| ui.ctx().read_response(overview_paddle_id(42, slot, gear)).unwrap().rect;
                assert!(rect_for(0, false).right() < rect_for(1, false).left());
                assert!(rect_for(0, false).bottom() < rect_for(2, false).top());
                assert!(rect_for(2, false).right() < rect_for(2, true).left());
                let sub=ui.ctx().read_response(overview_r5_subcommand_id(42)).unwrap().rect;
                let gear=ui.ctx().read_response(overview_r5_commands_id(42)).unwrap().rect;
                assert!(sub.right()<gear.left());
                assert!(sub.bottom()>sub.top() && gear.right()<=rect_for(0,true).right()+1.0);
                assert!(ui.ctx().read_response(overview_gyro_id(42)).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m28u_rear_missing_input_keeps_saved_preview_and_real_toggle_with_exact_dispatch() {
        use ControllerOverviewAction as Action;
        let before = DetectionSnapshot { backend:"fixture", controllers:vec![pad(ControllerFamily::Xbox,"synthetic")], note:None };
        let mut replacement=before.controllers[0].clone();
        replacement.id="different-fixture-id".into();
        let after=DetectionSnapshot { backend:"fixture",controllers:vec![replacement],note:None };
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(720.0,2400.0));
        let labels=["A \u{00b7} Chord LB plus L4 \u{00b7} Sub: X (+150 ms) (300 ms)",
            "B \u{00b7} Double press \u{00b7} Sub: Y (+200 ms) (350 ms)",t!("Not set"),
            "Y \u{00b7} Long press (+400 ms) (700 ms)"].map(str::to_owned);
        for scale in [1.0,1.42,1.5] {
            let mut model=ControllerOverviewModel {
                app_id:42,game_title:"Synthetic",steam_input_preference:ControllerInputPreference::Enabled,
                virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
                observed:Some(&before),layout_name:"Synthetic",can_edit:true,can_view:true,can_open_input:false,
                can_open_calibration:false,rumble_enabled:false,
                quick:Some(ControllerQuickSummary { extended_buttons_enabled:true,
                    rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:Some(Id::new("fixture-owner")),
                    rear_input_missing:true,rear_bindings:labels.clone(),r5_subcommand:Some("X (+250 ms) (400 ms)".into()),
                    r5_sub_proof:Some(Id::new("fixture-sub")),action_set_reason:None,gyro_mode:"Off".into(),
                    gyro_note:None,gyro_proof:None,odin_test:None,odin_overview:None,
                    action_sets:test_action_sets(),active_action_set:Some(0),saved_layout:None,axes:None }),
            };
            let toggle=overview_extended_buttons_id(42);
            let ctx=egui::Context::default(); let mut focus=Focus::default();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                focus.current=Some(toggle);focus.begin(ui,None,true);
                assert_eq!(draw_controller_overview_mode(ui,&mut focus,view,0.0,scale,&model,None).1,
                    Some(Action::ToggleExtendedButtons(true)));
                let quick=model.quick.as_ref().unwrap();
                assert!(!quick.rear_bindings_editable());
                assert!(extended_overview_note(quick,true).contains(t!("Input unavailable")));
                for slot in 0..4 { for gear in [false,true] {
                    assert!(ctx.read_response(overview_paddle_id(42,slot,gear)).is_none());
                }}
                let (rect,Place::Page)=focus.focused().unwrap() else {panic!("missing real toggle focus")};
                assert!(!take_overview_toggle_witness(ui,42,rect,true,&after,quick));
                assert!(!take_overview_toggle_witness(ui,42,rect,true,&before,quick),"reject consumes old receipt");
                offer_overview_toggle(ui,42,rect,quick_projection(ui,42,Some(&before),quick),true);
                assert!(take_overview_toggle_witness(ui,42,rect,true,&before,quick));
                assert!(!take_overview_toggle_witness(ui,42,rect,true,&before,quick),"only once");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let painted=out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if !t.galley.elided => Some(t.galley.text()),_=>None
            }).collect::<Vec<_>>();
            for label in &labels { assert!(painted.contains(&label.as_str()),"saved preview missing: {label}"); }
            model.quick.as_mut().unwrap().rear_input_missing=false;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                let _ = draw_controller_overview_mode(ui,&mut focus,view,0.0,scale,&model,None);
                assert!(model.quick.as_ref().unwrap().rear_bindings_editable());
                for slot in 0..4 { for gear in [false,true] {
                    let rect=ctx.read_response(overview_paddle_id(42,slot,gear)).expect("current real rear control").rect;
                    assert!(view.contains_rect(rect) && rect.width()>=paint::MIN_HIT_TARGET_PX);
                }}
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    // Production overview + real Focus.item responses. Each run owns one
    // Context/texture consumer, including warm, obscured and empty frames.
    fn m42n_model<'a>(observed:&'a DetectionSnapshot)->ControllerOverviewModel<'a> {
        ControllerOverviewModel {
            app_id:42,game_title:"Synthetic",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
            observed:Some(observed),layout_name:"Layout",can_edit:true,can_view:true,
            can_open_input:false,can_open_calibration:false,rumble_enabled:false,
            quick:Some(ControllerQuickSummary {
                extended_buttons_enabled:true,rear_origin:RearBindingOrigin::EndpointProven,
                rear_scope_proof:Some(Id::new("m42n-visit")),rear_input_missing:false,
                rear_bindings:["A","B","X","Y"].map(str::to_owned),r5_subcommand:None,r5_sub_proof:None,
                action_set_reason:None,gyro_mode:"Mouse".to_owned(),gyro_note:None,
                gyro_proof:Some(Id::new("m42n-gyro")),odin_test:None,odin_overview:None,
                action_sets:test_action_sets(),active_action_set:Some(0),saved_layout:None,axes:None,
            }),
        }
    }

    fn m42n_mouse(p:egui::Pos2,pressed:bool)->egui::Event {
        egui::Event::PointerButton {pos:p,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}
    }
    fn m42n_touch(p:egui::Pos2,id:u64,phase:egui::TouchPhase)->egui::Event {
        egui::Event::Touch{device_id:egui::TouchDeviceId(7),id:egui::TouchId(id),phase,pos:p,force:None}
    }
    fn m42n_edge(p:egui::Pos2,pressed:bool,touch:bool)->Vec<egui::Event>{
        let mut e=vec![];
        if touch {e.push(m42n_touch(p,9,if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End}));}
        if pressed {e.push(egui::Event::PointerMoved(p));}
        e.push(m42n_mouse(p,pressed));e
    }

    struct M42nPage {
        ctx:egui::Context, textures:crate::test_textures::FrameTextures, focus:Focus,
        view:Rect, clip:Rect, top:f32, cover:Option<Rect>, draw:bool, frame:u32,
    }
    impl M42nPage {
        fn new()->Self {
            let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,2400.0));
            Self{ctx:Default::default(),textures:Default::default(),focus:Default::default(),view,clip:view,
                top:0.0,cover:None,draw:true,frame:0}
        }
        fn paint(&mut self,model:&ControllerOverviewModel<'_>,s:f32,id:Id,want:ControllerOverviewAction,
            events:Vec<egui::Event>)->(Option<ControllerOverviewAction>,Option<Rect>,[bool;2],bool) {
            use ControllerOverviewAction as A;
            let mut seen=(None,None,[false;2],false);
            let input=egui::RawInput{screen_rect:Some(self.view),time:Some(1.0+0.04*f64::from(self.frame)),
                focused:true,events,..Default::default()};
            self.frame+=1;
            let mut out=self.ctx.run_ui(input,|ui|{
                if let Some(rect)=self.cover {
                    egui::Area::new(Id::new("m42n-cover")).order(egui::Order::Foreground)
                        .fixed_pos(rect.min).show(ui.ctx(),|overlay|{
                            overlay.allocate_exact_size(rect.size(),egui::Sense::click());
                        });
                }
                self.focus.begin(ui,None,false);
                if self.draw {
                    ui.set_clip_rect(self.clip.intersect(ui.clip_rect()));
                    seen.0=draw_controller_overview_mode(ui,&mut self.focus,self.view,self.top,s,model,None).1;
                    if let Some(resp)=ui.ctx().read_response(id) {
                        let rect=resp.rect;seen.1=Some(rect);seen.3=resp.clicked_by(egui::PointerButton::Primary);
                        if let (Some(obs),Some(q))=(model.observed,model.quick.as_ref()) {
                            for accepted in &mut seen.2 {
                                *accepted=match want {
                                    A::OpenPaddle(_,_)=>take_overview_paddle_witness(ui,model.app_id,id,rect,obs,q),
                                    A::ToggleExtendedButtons(value)=>take_overview_toggle_witness(ui,model.app_id,rect,value,obs,q),
                                    A::OpenOverviewGyro(proof)=>take_overview_gyro_witness(ui,model.app_id,rect,proof),
                                    _=>false,
                                };
                            }
                        }
                    }
                }
            });
            self.textures.finish(&mut out);
            seen
        }
    }

    #[test]
    fn m42n_overview_unique_batch_uses_real_buttons_and_consumes_each_receipt_once() {
        use ControllerOverviewAction as A;
        let obs=DetectionSnapshot{backend:"fixture",controllers:vec![pad(ControllerFamily::Xbox,"fixture")],note:None};
        let model=m42n_model(&obs);
        let bank=Id::new("Menu");let gyro=Id::new("m42n-gyro");
        for scale in [1.25,1.5] {
            for (id,want,receipt) in [
                (overview_paddle_id(42,1,true),A::OpenPaddle(1,PaddleSource::Gear),true),
                (overview_action_set_id(42,Some(bank)),A::SelectActionSet(Some(bank)),false),
                (overview_extended_buttons_id(42),A::ToggleExtendedButtons(true),true),
                (overview_gyro_id(42),A::OpenOverviewGyro(gyro),true),
            ] {
                let mut page=M42nPage::new();
                let (warm,rect,_,_)=page.paint(&model,scale,id,want,vec![]);
                assert_eq!(warm,None);let rect=rect.expect("registered production control");
                assert!(page.view.contains_rect(rect)&&rect.is_positive());let p=rect.center();
                // A split-frame reference proves hit routing before the fast batches.
                assert_eq!(page.paint(&model,scale,id,want,m42n_edge(p,true,false)).0,None);
                let split=page.paint(&model,scale,id,want,m42n_edge(p,false,false));
                assert_eq!((split.0,split.2,split.3),(Some(want),[receipt,false],true),"split {want:?} @ {scale}");
                for touch in [false,true] {
                    let mut events=m42n_edge(p,true,touch);events.extend(m42n_edge(p,false,touch));
                    let got=page.paint(&model,scale,id,want,events);
                    assert_eq!((got.0,got.2,got.3),(Some(want),[receipt,false],true),"{want:?} @ {scale} touch={touch}");
                    let next=page.paint(&model,scale,id,want,vec![]);
                    assert_eq!((next.0,next.2,next.3),(None,[false;2],false),"no unclaimed replay");
                }
            }
        }
    }

    #[test]
    fn m42n_overview_fast_press_rejects_ambiguous_changed_or_unavailable_targets() {
        use egui::{Event,TouchPhase};
        use ControllerOverviewAction as A;
        let obs=DetectionSnapshot{backend:"fixture",controllers:vec![pad(ControllerFamily::Xbox,"fixture")],note:None};
        let mut other=pad(ControllerFamily::Xbox,"fixture");other.id="replacement with same display name".into();
        let after=DetectionSnapshot{backend:"fixture",controllers:vec![other],note:None};
        for case in ["orphan","reversed","duplicate","two fingers","reversed native","duplicate mirror",
                     "unmatched mirror","disjoint pairs","previous finger","focus loss","half visible","scroll","scale","new view",
                     "device","bank","visit","read only","occluded"] {
            let mut model=m42n_model(&obs);
            let mut page=M42nPage::new();
            let id=overview_paddle_id(42,1,true);let want=A::OpenPaddle(1,PaddleSource::Gear);
            let scale=1.5;
            let rect=page.paint(&model,scale,id,want,vec![]).1.expect("real gear after warm frame");
            let p=rect.center();let mut events=m42n_edge(p,true,true);events.extend(m42n_edge(p,false,true));
            match case {
                "orphan"=>events=m42n_edge(p,false,false),
                "reversed"=>events=vec![m42n_mouse(p,false),m42n_mouse(p,true)],
                "duplicate"=>events.extend(m42n_edge(p,false,true)),
                "two fingers"=>events.insert(2,m42n_touch(p,10,TouchPhase::Start)),
                "reversed native"=>events.swap(0,3),
                "duplicate mirror"=>events.insert(3,m42n_mouse(p,true)),
                "unmatched mirror"=>events[2]=m42n_mouse(p+vec2(1.0,0.0),true),
                "disjoint pairs"=>events=vec![m42n_mouse(p,true),m42n_mouse(p,false),
                    m42n_touch(p,9,TouchPhase::Start),m42n_touch(p,9,TouchPhase::End)],
                "previous finger"=>{ // Another finger is still down outside this control.
                    page.paint(&model,scale,id,want,vec![m42n_touch(pos2(1.0,1.0),10,TouchPhase::Start)]);
                }
                "focus loss"=>{events.insert(3,Event::WindowFocused(false));events.push(Event::WindowFocused(true));}
                "half visible"=>page.clip.max.y=p.y,
                "scroll"=>page.top-=3.0,
                "scale"=>(),
                "new view"=>{page.draw=false;page.paint(&model,scale,id,want,vec![]);page.draw=true;}
                "device"=>model.observed=Some(&after),
                "bank"=>model.quick.as_mut().unwrap().active_action_set=Some(1),
                "visit"=>model.quick.as_mut().unwrap().rear_scope_proof=Some(Id::new("replacement visit")),
                "read only"=>model.can_edit=false,
                "occluded"=>{page.cover=Some(rect);page.paint(&model,scale,id,want,vec![]);}
                _=>unreachable!()
            }
            let got=page.paint(&model,if case=="scale"{1.25}else{scale},id,want,events);
            if case=="occluded" {assert_eq!(page.ctx.layer_id_at(p),
                Some(egui::LayerId::new(egui::Order::Foreground,Id::new("m42n-cover"))),"fixture must really cover the gear");}
            assert_eq!((got.0,got.2),(None,[false;2]),"{case}");
            let next=page.paint(&model,scale,id,want,vec![]);
            assert_eq!((next.0,next.2),(None,[false;2]),"{case} left a reusable receipt");
        }
    }

    #[test]
    fn w52_overview_bank_and_toggle_retire_replaced_projection_touch() {
        use ControllerOverviewAction as Action;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,2400.0));
        for scale in [1.42_f32,1.5] {
            for toggle in [false,true] {
                let before=DetectionSnapshot { backend:"fixture",controllers:vec![pad(ControllerFamily::Xbox,"same-name")],note:None };
                let mut replacement=before.controllers[0].clone();
                replacement.id="replacement-fixture-id".into();
                let after=DetectionSnapshot {backend:"fixture",controllers:vec![replacement],note:None};
                let sets=test_action_sets();
                let proof=sets[1].proof.unwrap();
                let mut model=ControllerOverviewModel {
                    app_id:42,game_title:"Synthetic",steam_input_preference:ControllerInputPreference::Enabled,
                    virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
                    observed:Some(&before),layout_name:"Synthetic",can_edit:true,can_view:true,
                    can_open_input:false,can_open_calibration:false,rumble_enabled:false,
                    quick:Some(ControllerQuickSummary{
                        extended_buttons_enabled:true,rear_origin:RearBindingOrigin::EndpointProven,
                        rear_scope_proof:None,rear_input_missing:false,rear_bindings:["A","B","X","Y"].map(str::to_owned),
                        r5_subcommand:None,r5_sub_proof:None,action_set_reason:None,
                        gyro_mode:"Off".to_owned(), gyro_note:None, gyro_proof:None,odin_test:None,odin_overview:None,
                        action_sets:sets,active_action_set:Some(0),saved_layout:None,axes:None,
                    }),
                };
                let id=if toggle{overview_extended_buttons_id(42)}else{overview_action_set_id(42,Some(proof))};
                let ctx=egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus=Focus::default();
                let mut target=None;
                for (frame,edge) in [None,Some(true),Some(false),None,Some(true),Some(false)].into_iter().enumerate(){
                    if frame==2 {model.observed=Some(&after);}
                    let events=edge.map_or_else(Vec::new,|pressed|{
                        let pos=target.unwrap();
                        vec![Event::Touch{device_id:TouchDeviceId(7),id:TouchId(9),
                            phase:if pressed{TouchPhase::Start}else{TouchPhase::End},pos,force:None},
                            Event::PointerMoved(pos),
                            Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE}]
                    });
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),time:Some(1.0+frame as f64*0.1),
                        focused:true,events,..Default::default()},|ui|{
                        focus.begin(ui,None,false);
                        let action=draw_controller_overview_mode(ui,&mut focus,view,0.0,scale,&model,None).1;
                        assert_eq!(action,if frame==5 {Some(if toggle{Action::ToggleExtendedButtons(true)}
                            else{Action::SelectActionSet(Some(proof))})}else{None});
                    });
                    textures.finish(&mut out);
                    let point=ctx.read_response(id).expect("real control remains registered").rect.center();
                    if let Some(old)=target {assert_eq!(old,point);}
                    target=Some(point);
                }
            }
        }
    }

    #[test]
    fn w52_gyro_overview_measured_choice_keeps_value_and_caret_separate() {
        let title="Synthetic long localized gyro behavior label";
        let value="A long synthetic distinct gyro mode name that wraps without hiding its suffix".repeat(3);
        for s in [1.42_f32,1.5] {
            for width in [780.0*s,320.0*s,125.0*s] {
                let ctx=egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
                    let p=ui.painter();
                    let l=overview_paint::overview_gyro_layout(p,0.0,0.0,width,s,64.0*s,title,Some(t!("Read only")),&value,true);
                    let note=l.note.expect("separate permission note");
                    assert!(l.card.contains_rect(note));
                    assert!(!note.intersect(l.label).is_positive());
                    assert!(!note.intersect(l.choice).is_positive());
                    assert!(l.card.contains_rect(l.label));
                    assert!(l.card.contains_rect(l.choice));
                    assert!(l.choice.contains_rect(l.value));
                    assert!(l.choice.contains_rect(l.caret));
                    assert!(!l.label.intersect(l.choice).is_positive());
                    assert!(!l.value.intersect(l.caret).is_positive());
                    assert!(l.choice.width()>=paint::MIN_HIT_TARGET_PX);
                    assert!(l.card.height()>64.0*s);
                    let g=overview_paint::controller_label_galley(p,&value,w::font(16.0*s),
                        egui::Color32::WHITE,l.value.width(),Align2::LEFT_CENTER);
                    assert!(g.size().y<=l.value.height());
                });
                textures.finish(&mut output);
            }
        }
    }

    #[test]
    fn w52_overview_rear_retires_old_touch_and_accepts_fresh_pad_or_touch() {
        use ControllerOverviewAction as Action;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1000.0));
        for (gear,change_visit,lose_scope) in [
            (false,false,false),(true,false,false),(false,true,false),(true,true,false),
            (false,false,true),(true,false,true),
        ] {
            let original_pad = pad(ControllerFamily::Xbox, "fixture");
            let mut replacement = original_pad.clone();
            replacement.id = "another-controller-with-the-same-name".into();
            let before = DetectionSnapshot { backend: "fixture", controllers: vec![original_pad], note: None };
            let after = DetectionSnapshot { backend: "fixture", controllers: vec![replacement], note: None };
            let mut model = ControllerOverviewModel {
                app_id: 42, game_title: "Synthetic", steam_input_preference: ControllerInputPreference::Enabled,
                virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
                device_preset_label: None, observed: Some(&before), layout_name: "Fixture layout",
                can_edit: true, can_view: true, can_open_input: false, can_open_calibration: false,
                rumble_enabled: false, quick: Some(ControllerQuickSummary {
                    extended_buttons_enabled: true, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:Some(Id::new("owner-visit")),rear_input_missing:false, rear_bindings: ["A", "B", "X", "Y"].map(str::to_owned),
                    r5_subcommand: None, r5_sub_proof: None, action_set_reason: None,
                    gyro_mode: "Off".to_owned(), gyro_note:None, gyro_proof: None, odin_test: None, odin_overview: None, action_sets: test_action_sets(),
                    active_action_set: Some(0), saved_layout: None, axes: None,
                }),
            };
            // The visible rear label and hit rectangle do not change. Either a
            // new active bank or a replaced same-name controller must retire it.
            let id = overview_paddle_id(model.app_id, 1, gear);
            let source = if gear { PaddleSource::Gear } else { PaddleSource::Binding };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut target = None;
            for (frame, edge) in [None, Some(true), Some(false), None, Some(true), Some(false)]
                .into_iter().enumerate()
            {
                if frame == 2 {
                    if lose_scope {
                        model.quick.as_mut().unwrap().rear_origin=RearBindingOrigin::ScopeUnavailable;
                    } else if change_visit {
                        // Same app, label, controller and selected bank, but
                        // the exact owner/visit readback witness was replaced.
                        model.quick.as_mut().unwrap().rear_scope_proof=Some(Id::new("new-owner-visit"));
                    } else if gear {
                        model.observed = Some(&after);
                    } else {
                        model.quick.as_mut().unwrap().active_action_set = Some(1);
                    }
                } else if lose_scope && frame == 3 {
                    model.quick.as_mut().unwrap().rear_origin=RearBindingOrigin::EndpointProven;
                }
                let events = edge.map_or_else(Vec::new, |pressed| {
                    let pos = target.expect("warm frame registered the rear cell");
                    vec![
                        Event::Touch { device_id: TouchDeviceId(7), id: TouchId(9),
                            phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                            pos, force: None },
                        Event::PointerMoved(pos),
                        Event::PointerButton { pos, button: PointerButton::Primary,
                            pressed, modifiers: Modifiers::NONE },
                    ]
                });
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), time: Some(1.0 + frame as f64 * 0.1), focused: true,
                    events, ..Default::default()
                }, |ui| {
                    let pad_confirm = frame == 3 && !lose_scope;
                    if pad_confirm || (lose_scope && frame == 2) { focus.current = Some(id); }
                    focus.begin(ui, None, pad_confirm);
                    let action = draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &model).1;
                    assert_eq!(action, if pad_confirm || frame == 5 {
                        Some(Action::OpenPaddle(1, source))
                    } else { None });
                    if action.is_some() {
                        let rect = ui.ctx().read_response(id).unwrap().rect;
                        let observed = model.observed.unwrap();
                        let quick = model.quick.as_mut().unwrap();
                        // Exercise the gap after the real painter admitted the
                        // press. An A-B-A bank switch or same-name replacement
                        // consumes the old receipt without opening an editor.
                        let changed_at_dispatch = !change_visit && !lose_scope && pad_confirm;
                        let sampled = if changed_at_dispatch && gear { &before } else { observed };
                        let painted_bank = quick.active_action_set;
                        if changed_at_dispatch && !gear { quick.active_action_set = Some(0); }
                        assert_eq!(
                            take_overview_paddle_witness(ui, 42, id, rect, sampled, quick),
                            !changed_at_dispatch,
                        );
                        quick.active_action_set = painted_bank;
                        assert!(!take_overview_paddle_witness(ui, 42, id, rect, observed, quick));
                    }
                    if lose_scope && frame == 2 {
                        assert_eq!(focus.current, Some(overview_extended_buttons_id(42)));
                        assert!(focus.moved);
                    }
                });
                textures.finish(&mut out);
                if lose_scope && frame == 2 { continue; }
                let point = ctx.read_response(id).expect("actual rear control remains registered").rect.center();
                if let Some(target) = target { assert_eq!(target, point); }
                target = Some(point);
            }
        }
    }

    #[test]
    fn m27i_rear_overview_initial_saved_and_preview_use_values_with_only_qualified_actions() {
        use ControllerOverviewAction as Action;
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,2000.0));
        use RearBindingOrigin as O;
        for (origin, source, can_edit, value, show_toggle) in [
            (O::Initial, false, true, t!("Not set"), true),
            (O::Initial, true, true, t!("Not set"), true),
            (O::SavedUnverified, true, false, "Key F12", false),
            (O::EndpointProven, true, true, "Key F12", true),
            (O::SourcePreview, false, true, "Key F12", false),
            (O::ScopeUnavailable, false, true, t!("Unavailable"), true),
            (O::ReadUnavailable, false, true, t!("Readback unavailable"), false),
        ] {
            for scale in [1.0,1.25,1.42,1.5] {
                let ctx=egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let rear_enabled=source && can_edit;
                let fixture=ControllerOverviewModel{
                    app_id:42,game_title:"Fixture",steam_input_preference:ControllerInputPreference::Enabled,
                    virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,
                    device_preset_label:None,observed:None,layout_name:"Auto",can_edit,can_view:true,
                    can_open_input:false,can_open_calibration:false,rumble_enabled:false,
                    quick:Some(ControllerQuickSummary{
                        extended_buttons_enabled:true,rear_origin:origin,rear_scope_proof:source.then(||Id::new(origin)),rear_input_missing:false,
                        rear_bindings:std::array::from_fn(|_|value.to_owned()),
                        r5_subcommand:None,r5_sub_proof:None,action_set_reason:Some(t!("No source layout")),
                        gyro_mode:"Off".to_owned(), gyro_note:None, gyro_proof:None,odin_test:None, odin_overview: None,action_sets:vec![],active_action_set:None,
                        saved_layout:None,axes:None,
                    }),
                };
                let mut focus=Focus::default();
                let toggle=overview_extended_buttons_id(42);
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
                    focus.current=Some(toggle);
                    focus.begin(ui,None,true);
                    let action=draw_controller_overview(ui,&mut focus,view,0.0,scale,&fixture).1;
                    assert_eq!(action,if show_toggle{Some(Action::ToggleExtendedButtons(true))}else{None});
                    assert_eq!(ui.ctx().read_response(toggle).is_some(),show_toggle);
                    for slot in 0..4 {for gear in [false,true] {
                        assert_eq!(ui.ctx().read_response(overview_paddle_id(42,slot,gear)).is_some(),rear_enabled);
                    }}
                });
                textures.finish(&mut out);
                let note=extended_overview_note(fixture.quick.as_ref().unwrap(),can_edit);
                assert!(note.contains(origin.label()));
                let painted = |label: &str| out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label && !t.galley.elided => {
                        let rect = t.galley.rect.translate(t.pos.to_vec2()).intersect(s.clip_rect);
                        rect.is_positive().then_some(rect)
                    }
                    _ => None,
                }).collect::<Vec<_>>();
                let only = |label: &str| {
                    let hits = painted(label);
                    assert_eq!(hits.len(), 1, "{origin:?} {scale}: {label}");
                    hits[0]
                };
                let title = only(t!("Enable Extended Buttons"));
                let tags = OVERVIEW_PADDLES.map(only);
                // The independent missing saved-layout summary also paints "Unavailable".
                // Verify the toggle note and the binding in each painted cell, not a screen-wide count.
                assert_eq!(painted(&note).iter().filter(|n|
                    n.center().y > title.bottom() && n.center().y < tags[0].top()).count(), 1,
                    "{origin:?} {scale}: toggle note");
                assert!(painted(t!("Edit binding")).is_empty(), "the value is never an editor verb");
                let values = painted(value);
                for (slot, tag) in tags.iter().enumerate() {
                    let right = if slot % 2 == 0 { tags[slot + 1].left() } else { view.right() };
                    assert_eq!(values.iter().filter(|r| {
                        let y = r.center().y;
                        y >= tag.top() && y <= tag.bottom() && r.left() >= tag.right() && r.right() <= right
                    }).count(), 1, "{origin:?} {scale}: {}", OVERVIEW_PADDLES[slot]);
                }
            }
        }
    }

    #[test]
    fn rear15_extended_toggle_and_off_grid_use_actual_focus_targets() {
        use ControllerOverviewAction as Action;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1000.0));
        for enabled in [true, false] {
            let fixture = ControllerOverviewModel {
                app_id: 42, game_title: "Fixture", steam_input_preference: ControllerInputPreference::Enabled,
                virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
                device_preset_label: None, observed: None, layout_name: "Fixture",
                can_edit: true, can_view: true, can_open_input: false, can_open_calibration: false,
                rumble_enabled: false, quick: Some(ControllerQuickSummary {
                    extended_buttons_enabled: enabled, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:Some(Id::new("rear-fixture-source")),rear_input_missing:false, rear_bindings: ["A","B","X","Y"].map(str::to_owned),
                    r5_subcommand: Some(t!("Add command").into()), r5_sub_proof: Some(Id::new("synthetic-r5-scope")), action_set_reason: None,
                gyro_mode: "Off".to_owned(), gyro_note:None, gyro_proof: None, odin_test: None, odin_overview: None, action_sets: test_action_sets(), active_action_set: Some(0), saved_layout: None, axes: None,
                }),
            };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let toggle = overview_extended_buttons_id(42);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                focus.current = Some(toggle);
                focus.begin(ui, None, true);
                assert_eq!(draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &fixture).1,
                    Some(Action::ToggleExtendedButtons(enabled)));
                assert!(ui.ctx().read_response(toggle).is_some());
                for slot in 0..4 {
                    for gear in [false,true] {
                        assert_eq!(ui.ctx().read_response(overview_paddle_id(42, slot, gear)).is_some(), enabled);
                    }
                }
            });
            textures.finish(&mut out);
            if !enabled {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    focus.current = Some(overview_paddle_id(42, 3, true));
                    focus.begin(ui, None, true);
                    assert_eq!(draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &fixture).1,None);
                    assert_eq!(focus.current, Some(toggle));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn reduced_scale_overview_pointer_and_direction_reach_distinct_controls() {
        use crate::bigpicture::focus::Dir;
        use ControllerOverviewAction as Action;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 520.0));
        let s = 0.55;
        let layout = overview_layout(view, 0.0, s);
        let point = pos2(layout.inspect.right() - 1.0, layout.inspect.center().y);
        let fixture = ControllerOverviewModel {
            app_id: 42, game_title: "Game", steam_input_preference: ControllerInputPreference::Unknown,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
            device_preset_label: None, observed: None, layout_name: "Fixture layout",
            can_edit: true, can_view: true, can_open_input: false, can_open_calibration: false,
            rumble_enabled: false, quick: None,
        };
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let mut focus = Focus::default();
        for (time, events, direction, press, expected) in [
            (1.0, vec![], None, false, None),
            (1.04, vec![egui::Event::PointerMoved(point), pointer(true)], None, false, None),
            (1.09, vec![pointer(false)], None, false, Some(Action::ViewLayout)),
            (1.14, vec![], Some(Dir::Right), false, None),
            (1.19, vec![], None, true, Some(Action::EditLayout)),
            (1.24, vec![], Some(Dir::Right), false, None),
            (1.29, vec![], None, true, Some(Action::OpenControllerDeviceGear(None))),
        ] {
            let mut actual = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, direction, press);
                actual = draw_controller_overview(ui, &mut focus, view, 0.0, s, &fixture).1;
            });
            textures.finish(&mut out);
            assert_eq!(actual, expected);
            if direction.is_some() {
                let expected_focus = if time < 1.2 { edit_layout_id(fixture.app_id) } else { settings_id(fixture.app_id) };
                assert_eq!(focus.current, Some(expected_focus));
            }
        }
    }

    #[test]
    fn calibration_readback_keeps_distinct_global_axes_and_refuses_invalid_values() {
        let mut values = client::PadCalibration::default();
        values.left_deadzone = 0.125;
        values.right_deadzone = 0.35;
        values.trigger_threshold = f32::NAN;
        values.gyro_enabled = false;
        values.rumble_enabled = true;
        values.gyro_sensitivity = 1.25;
        values.nintendo_layout = true;
        let rows = calibration_rows(Some(values));
        assert_eq!(rows[0].1, "12.5%");
        assert_eq!(rows[1].1, "35.0%");
        assert_eq!(rows[2].1, t!("Unknown"));
        assert_eq!(rows[3].1, t!("Off"));
        assert_eq!(rows[4].1, t!("On"));
        assert_eq!(rows[5].1, "1.25\u{00d7}");
        assert_eq!(rows[6].1, t!("On"));
        assert_eq!(calibration_sensitivity(0.0), t!("Unknown"));
        assert_eq!(calibration_sensitivity(4.01), t!("Unknown"));
        assert_eq!(calibration_sensitivity(f32::NAN), t!("Unknown"));
        assert!(calibration_rows(None).iter().all(|(_, value)| value == t!("Unavailable")));
        assert_eq!(calibration_percent(-0.01), t!("Unknown"));
        assert_eq!(calibration_percent(0.51), t!("Unknown"));
        assert_eq!(calibration_percent(f32::INFINITY), t!("Unknown"));
    }

    #[test]
    fn calibration_readback_only_registers_back_and_one_app_cannot_close_another() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 520.0));
        let mut focus = Focus::default();
        for (selected, press, expected) in [
            (calibration_entry_id(42), true, false),
            (calibration_back_id(7), true, false),
            (calibration_back_id(42), false, false),
            (calibration_back_id(42), true, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                focus.current = Some(selected);
                focus.begin(ui, None, press);
                let (height, close) = draw_calibration_readback(ui, &mut focus, view, 0.0, 1.0, 42,
                    Some(client::PadCalibration::default()));
                assert!(height > view.height()); // Both passive sections extend into the scroller.
                assert_eq!(close, expected);
                assert!(focus.exists(calibration_back_id(42)));
                assert!(!focus.exists(calibration_entry_id(42)));
                assert!(!focus.exists(calibration_back_id(7)));
            });
            textures.finish(&mut out);
            let labels: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            }).collect();
            assert!(labels.iter().any(|label| label.contains(t!("Read-only"))));
            assert!(labels.contains(&t!("Gyro sensitivity")));
            assert!(labels.contains(&t!("Nintendo face-button layout (global)")));
        }
    }

    #[test]
    fn w52_overview_note_uses_menu_access_not_layout_or_virtual_target() {
        use OverviewDeviceGear::{ReadOnly, Settings};
        let id = Id::new("synthetic-endpoint-generation");
        assert_eq!(Settings(id).proof(), id);
        assert_eq!(ReadOnly(id).proof(), id);
        for (gear, view, edit, note) in [
            (Some(Settings(id)), true, true, Some(t!("Controller-specific changes are available through the gear icon menu above."))),
            (Some(ReadOnly(id)), true, true, Some(t!("Use the gear to view calibration. Device settings can't be changed here."))),
            (None, true, true, Some(t!("Use View Layout to inspect the bindings or Edit Layout to open the editor."))),
            (None, true, false, Some(t!("Use View Layout to inspect the current bindings."))),
            (None, false, true, Some(t!("Edit Layout opens this game's layout editor. Device options depend on the selected controller."))),
            (None, false, false, None),
        ] {
            assert_eq!(overview_device_note(gear, view, edit), note);
        }
    }

    #[test]
    fn w52_overview_paints_live_gear_note_below_toolbar_without_losing_layout_or_help() {
        use OverviewDeviceGear::{ReadOnly, Settings};
        let proof = Id::new("synthetic-endpoint-generation");
        let fixture = ControllerOverviewModel {
            app_id: 42, game_title: "Fixture", steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: Some("Virtual fixture"), virtual_face_label: None, virtual_target_hint: None,
            device_preset_label: None, observed: None, layout_name: "Fixture", can_edit: true, can_view: true,
            can_open_input: false, can_open_calibration: false, rumble_enabled: false, quick: None,
        };
        for (width, scale) in [(1280.0, 1.0), (1920.0, 1.5), (360.0, 1.5)] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 1300.0));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            for gear in [None, Some(Settings(proof)), None, Some(ReadOnly(proof))] {
                let expected = overview_device_note(gear, true, true).unwrap();
                let settings = t!("Controller-specific changes are available through the gear icon menu above.");
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                    focus.current = Some(view_layout_id(42));
                    focus.begin(ui, None, false);
                    let (_, action, _) = draw_controller_overview_mode_with_device_gear(
                        ui, &mut focus, view, 0.0, scale, &fixture, None, gear);
                    assert_eq!(action, None);
                });
                textures.finish(&mut out);
                let rect = |id| ctx.read_response(id).expect("existing control").interact_rect;
                let (inspect, edit, gear_rect) = (rect(view_layout_id(42)), rect(edit_layout_id(42)), rect(settings_id(42)));
                assert!(rect(overview_help_id(42)).is_positive());
                if width >= 1280.0 {
                    assert!((inspect.center().y-edit.center().y).abs() < 1.0);
                    assert!((edit.center().y-gear_rect.center().y).abs() < 1.0);
                    assert!(inspect.right() <= edit.left() && edit.right() <= gear_rect.left());
                }
                let text = |label: &str| out.shapes.iter().find_map(|item| match &item.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some((Rect::from_min_size(t.pos, t.galley.size()), item.clip_rect))
                    }
                    _ => None,
                });
                let (bounds, clip) = text(expected).expect("actual guidance");
                assert_eq!(text(settings).is_some(), matches!(gear, Some(Settings(_))));
                assert!(clip.expand(1.0).contains_rect(bounds), "whole translated note fits");
                assert!(gear_rect.bottom() <= bounds.top() && bounds.bottom() <= text(t!("Quick Settings")).unwrap().0.top());
            }
        }
    }

    #[test]
    fn view_only_overview_focuses_view_and_does_not_register_unavailable_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 520.0));
        let model = ControllerOverviewModel {
            app_id: 42, game_title: "Game", steam_input_preference: ControllerInputPreference::Unknown,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None, device_preset_label: None, observed: None, layout_name: "Fixture layout",
            can_edit: false, can_view: true, can_open_input: false, can_open_calibration: false, rumble_enabled: false, quick: None,
        };
        let mut focus = Focus::default();
        let first = overview_entry_focus(42, false, true);
        assert_eq!(first, view_layout_id(42));
        assert_eq!(overview_entry_focus(42, true, true), view_layout_id(42));
        assert_eq!(overview_entry_focus(42, false, false), settings_id(42));
        let layout = overview_layout(screen, 0.0, 1.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(first);
            focus.begin(ui, None, true);
            assert_eq!(draw_controller_overview(ui, &mut focus, screen, 0.0, 1.0, &model).1,
                Some(ControllerOverviewAction::ViewLayout));
            for id in [choose_layout_id(42), edit_layout_id(42), quick_id(42, "steaminput"), calibration_entry_id(42)] {
                assert!(ui.ctx().read_response(id).is_none());
            }
        });
        textures.finish(&mut out);
        let text_pos = |label: &str| out.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Text(text) if text.galley.text() == label && layout.current.contains(text.pos) => Some(text.pos),
            _ => None,
        });
        let caption = text_pos(t!("Current Layout")).expect("card caption");
        let value = text_pos("Fixture layout").expect("resolved layout name");
        assert_eq!(caption.x, value.x);
        assert!(caption.y < value.y);
    }

    #[test]
    fn editable_virtual_preferences_emit_separate_game_scoped_intents() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 880.0));
        let model = ControllerOverviewModel {
            app_id: 42, game_title: "Game", steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: Some("deck-uhid"), virtual_face_label: Some("Xbox (ABXY)"),
            virtual_target_hint: Some("test"), device_preset_label: Some("Steam Deck OLED"), observed: None, layout_name: "Local",
            can_edit: true, can_view: false, can_open_input: false, can_open_calibration: false, rumble_enabled: false, quick: None,
        };
        for (key, expected) in [("virtual-target", ControllerOverviewAction::CycleVirtualTarget),
                                ("face-layout", ControllerOverviewAction::CycleFaceLayout),
                                ("device-preset", ControllerOverviewAction::OpenDevicePreferences)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            for pressed in [false, true] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    focus.current = Some(quick_id(model.app_id, key));
                    focus.begin(ui, None, pressed);
                    assert_eq!(draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &model).1,
                        pressed.then_some(expected));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn configured_virtual_controller_does_not_count_as_connected_and_only_settings_can_open() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut focus = Focus::default();
        let empty = DetectionSnapshot { backend: "SDL3", ..Default::default() };
        let mut model = ControllerOverviewModel {
            app_id: 42, game_title: "", steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: Some("Configured virtual pad"), virtual_face_label: None, virtual_target_hint: None, device_preset_label: None, observed: Some(&empty),
            layout_name: t!("Unavailable"), can_edit: false, can_view: false, can_open_input: false, can_open_calibration: false,
            rumble_enabled: false, quick: None,
        };
        let entry = overview_entry_focus(model.app_id, model.can_edit, model.can_view);
        assert_eq!(entry, settings_id(model.app_id));
        let bare_notice = t!("No controllers detected");
        let scoped_notice = format!("{bare_notice} · Synthetic game");
        let target = format!("{}: Configured virtual pad", t!("Virtual controller target"));
        // The hardware notice is one complete heading, optionally scoped to the game.
        // The configured virtual target is a separate preference, not a detected row.
        for (title, expected_notice) in [("Synthetic game", scoped_notice.as_str()), ("", bare_notice)] {
            model.game_title = title;
            for press in [false, true] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        focus.current = Some(entry);
                        focus.begin(ui, None, press);
                        let (_, intent) = draw_controller_overview(ui, &mut focus, screen, 0.0, 1.0, &model);
                        assert_eq!(intent, press.then_some(ControllerOverviewAction::OpenControllerDeviceGear(None)));
                        assert!(ui.ctx().read_response(entry).is_some());
                        for id in [choose_layout_id(model.app_id), edit_layout_id(model.app_id),
                            view_layout_id(model.app_id), quick_id(model.app_id, "virtual-target"),
                            overview_extended_buttons_id(model.app_id), calibration_entry_id(model.app_id)] {
                            assert!(ui.ctx().read_response(id).is_none(), "disabled control registered: {id:?}");
                        }
                    },
                );
                textures.finish(&mut out);
                let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                }).collect();
                assert!(text.contains(&target.as_str()));
                assert!(text.contains(&t!("Edit Layout")));
                assert!(text.contains(&t!("View Layout")));
                assert!(!text.contains(&t!("Connected")));
                let (clip, bounds) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == expected_notice => Some((
                        shape.clip_rect.intersect(screen), Rect::from_min_size(text.pos, text.galley.size()),
                    )),
                    _ => None,
                }).expect("complete observed-empty notice is painted");
                assert!(bounds.is_positive());
                assert!(clip.contains_rect(bounds), "observed-empty notice is clipped");
            }
        }
    }

    #[test]
    fn production_saved_summary_bridge_projects_real_vdf_and_rejects_unresolved_or_stale() {
        let vdf = r##""controller_mappings"
{
    "version" "3"
    "title" "Odin Custom Layout"
    "controller_type" "controller_xboxone"
    "actions" { "InGame" { "title" "In-Game" } }
    "group" { "id" "0" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame jump, Jump, " } } } } } }
    "preset" { "id" "0" "name" "InGame" "group_source_bindings" { "0" "button_diamond active" } }
}"##;
        let doc = client::LayoutDocument::parse(vdf).expect("valid VDF");
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let valid_scope = ReadbackScope::Configuration {
            owner: 1, app: 42, visit: 7, revision: 3,
        };
        let render = |scope, choice: client::BindingChoice, doc_opt: Option<&client::LayoutDocument>| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                paint_saved_layout_summary_section(
                    ui.painter(), view, 50.0, 800.0, 40.0, 1.0, scope, &choice, doc_opt,
                );
            });
            textures.finish(&mut out);
            out.shapes.into_iter().filter_map(|shape| match shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>()
        };

        let ready = render(valid_scope, client::BindingChoice::LocalFile("custom.vdf".into()), Some(&doc));
        assert!(ready.iter().any(|s| s == t!("Saved layout. Runtime bindings not verified.")));
        assert!(ready.iter().any(|s| s == t!("Not verified")));
        assert!(ready.iter().any(|s| s == "Odin Custom Layout"));
        assert!(ready.iter().any(|s| s == "1"));

        for unresolved in [
            client::BindingChoice::Auto,
            client::BindingChoice::Workshop(999),
            client::BindingChoice::Template(client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Gamepad)),
        ] {
            let rows = render(valid_scope, unresolved, Some(&doc));
            assert_eq!(rows, vec![t!("Status"), t!("Unavailable")]);
        }

        let unverified = ReadbackScope::Configuration { owner: 0, app: 42, visit: 0, revision: 3 };
        let denied = render(unverified, client::BindingChoice::LocalFile("custom.vdf".into()), Some(&doc));
        assert_eq!(denied, vec![t!("Status"), t!("Unavailable")]);
    }


    #[test]
    fn w22_saved_layout_scope_rejects_app_login_copy_revision_and_digest_rotation() {
        let document = client::LayoutDocument::parse(r#""controller_mappings" {
            "version" "3" "title" "W22 fixture A" "controller_type" "controller_xboxone"
        }"#).unwrap();
        let origin = SavedLayoutOrigin {
            owner: 76561197960265729, app: 42, visit: 4, actor_login: 5, login: 6,
            preferences: 7, revision: 8, root: "fixture-root".into(),
            selected_copy: Some("fixture-copy-a".into()),
            choice: client::BindingChoice::LocalFile("fixture.vdf".into()),
            digest: "fixture-canonical-digest".into(),
        };
        let mut saved = ControllerSavedLayout { current: origin.clone(), source: origin.clone(),
            document: std::sync::Arc::new(document), runtime: Some(RuntimeLayoutFacts { native: Some(RuntimeActionFacts {
                set: Some("Fixture Native".into()), layers: vec!["Fixture Layer".into()],
            }), legacy: None, virtual_kernel_write: true }) };
        let known = scoped_saved_layout_rows(Some(&saved));
        assert!(known.iter().any(|(_, value)| value == "W22 fixture A"));
        assert!(known.iter().any(|(_, value)| value == "Fixture Native"));
        let none = scoped_saved_layout_rows(None);
        assert_eq!(none.len(), 1);
        let changes: [fn(&mut SavedLayoutOrigin); 10] = [
            |o: &mut SavedLayoutOrigin| o.app += 1,
            |o: &mut SavedLayoutOrigin| o.visit += 1,
            |o: &mut SavedLayoutOrigin| o.owner += 1,
            |o: &mut SavedLayoutOrigin| o.login += 1,
            |o: &mut SavedLayoutOrigin| o.actor_login += 1,
            |o: &mut SavedLayoutOrigin| o.preferences += 1,
            |o: &mut SavedLayoutOrigin| o.revision += 1,
            |o: &mut SavedLayoutOrigin| o.selected_copy = Some("fixture-copy-b".into()),
            |o: &mut SavedLayoutOrigin| o.choice = client::BindingChoice::Auto,
            |o: &mut SavedLayoutOrigin| o.digest.push('b'),
        ];
        for alter in changes {
            saved.current = origin.clone();
            alter(&mut saved.current);
            let rows = scoped_saved_layout_rows(Some(&saved));
            assert_eq!(rows.len(), 1);
            assert!(!rows.iter().any(|(_, value)| value.contains("Fixture")));
        }
    }

    #[test]
    fn w52_overview_uses_same_pass_auto_1080p_root_without_shrinking_manual_or_large_text() {
        let auto = ViewScalePreference::Auto { restore: 1.30 };
        let manual_100 = ViewScalePreference::Manual(1.00);
        let manual_150 = ViewScalePreference::Manual(1.50);
        let model = ControllerOverviewModel {
            app_id: 42, game_title: "Synthetic game",
            steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
            device_preset_label: None, observed: None, layout_name: "Fixture layout",
            can_edit: false, can_view: true, can_open_input: false, can_open_calibration: false,
            rumble_enabled: true, quick: None,
        };
        for ppp in [1.0, 1.25, 2.0] {
            let screen = Rect::from_min_size(pos2(37.0, 19.0), vec2(1920.0, 1080.0) / ppp);
            // A chrome-bounded body retains the full horizontal extent even
            // while its own origin moves. Do not base the band on clipped width.
            let view = Rect::from_min_max(screen.min + vec2(0.0, 58.0) / ppp,
                screen.max - vec2(0.0, 58.0) / ppp).translate(vec2(36.0 / ppp, 0.0));
            // At 2 px/point the gear needs an 88 px pointer target. Its left
            // overhang plus one point of clearance can exceed the 10 CSS px gap.
            // Both text buttons share that excess; the 800 CSS px band is unchanged.
            for (pref, root_pref, merged_pct, expected_physical, view_px_at_2x) in [
                (auto, Some(auto), 130_u8, 1.42, 523.7),
                (manual_100, Some(manual_100), 100, 1.38, 508.3),
                (manual_150, Some(manual_150), 150, 2.07, 765.9),
                (auto, None, 150, 1.38, 508.3),
            ] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let input = || {
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    raw
                };
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                    d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), merged_pct);
                });
                let mut exact_hit = Rect::NOTHING;
                let mut gear_hit = Rect::NOTHING;
                let mut focus = Focus::default();
                let frame = crate::bigpicture::picture_scale(
                    screen, ppp, 1.0, Some(215.0 * ppp), pref.effective_multiplier(), false,
                );
                assert!((frame * ppp - 1.38 * pref.effective_multiplier()).abs() < 0.001);
                let mut out = ctx.run_ui(input(), |ui| {
                    super::super::chrome::publish_root_launcher_geometry(ui.ctx(), screen, root_pref, frame);
                    focus.begin(ui, None, false);
                    exact_hit = draw_controller_overview_mode(
                        ui, &mut focus, view, view.top(), frame, &model, Some(pref),
                    ).2;
                    assert_eq!(ui.ctx().read_response(view_layout_id(model.app_id))
                        .expect("View pointer target in the painting pass").rect, exact_hit);
                    gear_hit = ui.ctx().read_response(settings_id(model.app_id))
                        .expect("gear pointer target in the painting pass").rect;
                });
                textures.finish(&mut out);
                let card = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.fill == SpPalette::GREYNEUTRAL_5
                        && rect.rect.width() * ppp > 800.0 => Some(rect.rect),
                    _ => None,
                }).expect("overview card painted through the production path");
                assert!((card.width() * ppp - 800.0 * expected_physical).abs() < 0.2);
                assert!((card.center().x - view.center().x).abs() < 0.1);
                let face = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.fill == egui::Color32::from_rgb(26, 159, 255) =>
                        Some(rect.rect.intersect(shape.clip_rect)),
                    _ => None,
                }).expect("painted View face");
                assert_eq!(face, exact_hit);
                let expected_view_px = if ppp == 2.0 { view_px_at_2x } else { 370.0 * expected_physical };
                assert!((exact_hit.width() * ppp - expected_view_px).abs() < 0.2,
                    "ppp={ppp}, scale={expected_physical}, view={exact_hit:?}");
                assert!((gear_hit.width() * ppp - (40.0 * expected_physical).max(44.0 * ppp)).abs() < 0.2);
                let edit_right = exact_hit.right() + 10.0 * expected_physical / ppp + exact_hit.width();
                assert!(gear_hit.left() - edit_right >= 1.0 - 0.1, "gear overlaps the edit target");
                if expected_physical == 1.42 {
                    let mut out = ctx.run_ui(input(), |ui| {
                        // The previous pass cannot authorize the Auto reference.
                        let stale = controller_overview_frame_scale(ui, view, frame, Some(pref));
                        assert!((stale - frame).abs() < 0.001);
                        super::super::chrome::publish_root_launcher_geometry(ui.ctx(), screen, root_pref, frame);
                        let panel = view.shrink2(vec2(120.0 / ppp, 0.0));
                        assert!((controller_overview_frame_scale(ui, panel, frame, Some(pref)) - frame).abs() < 0.001);
                    });
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn w52_overview_keeps_honest_browse_row_and_scroll_extent_when_the_reason_wraps() {
        let short = "No source layout";
        let long = "The source layout is not available for this synthetic controller and title.";
        for (width, scale, reason, inline) in [
            (1920.0, 1.0, short, true),
            (1920.0, 1.42, short, true),
            (1920.0, 1.5, short, true),
            (285.0, 1.5, long, false),
        ] {
            let full = Rect::from_min_size(pos2(13.0, 11.0), vec2(width, 1400.0));
            let body = Rect::from_min_size(full.min, vec2(width, 520.0));
            let mut model = ControllerOverviewModel {
                app_id: 42, game_title: "Synthetic game",
                steam_input_preference: ControllerInputPreference::FollowDefault,
                virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
                device_preset_label: None, observed: None, layout_name: "Fixture layout",
                can_edit: true, can_view: true, can_open_input: false, can_open_calibration: false,
                rumble_enabled: true, quick: Some(ControllerQuickSummary {
                    extended_buttons_enabled: true, rear_origin:RearBindingOrigin::EndpointProven,rear_scope_proof:None,rear_input_missing:false,
                    rear_bindings: ["A", "B", "X", "Y"].map(str::to_owned),
                    r5_subcommand: None, r5_sub_proof: None, action_set_reason: Some(reason),
                    gyro_mode: "Unavailable".to_owned(), gyro_note:None, gyro_proof: None, odin_test: None, odin_overview: None,
                    action_sets: vec![], active_action_set: None, saved_layout: None, axes: None,
                }),
            };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let rumble = quick_id(42, "rumble");
            let mut height = 0.0;
            let mut unscrolled = Rect::NOTHING;
            let mut browse = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                ui.set_clip_rect(full);
                focus.begin(ui, None, false);
                focus.current = Some(rumble);
                let (h, intent, _) = draw_controller_overview_mode(ui, &mut focus, full, full.top(), scale, &model, None);
                height = h;
                assert_eq!(intent, None);
                let (row, place) = focus.focused().expect("full logical rumble target, even offscreen");
                assert_eq!(focus.current, Some(rumble));
                assert_eq!(place, Place::Page);
                unscrolled = row;
                browse = ui.ctx().read_response(overview_action_set_id(42, None))
                    .expect("actual Browse target in the painting pass").rect;
            });
            textures.finish(&mut out);
            let visible_reason = |shapes: &[egui::epaint::ClippedShape]| {
                shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == reason => {
                        let ink = Rect::from_min_size(text.pos, text.galley.size());
                        ink.intersect(shape.clip_rect).is_positive().then_some(ink)
                    }
                    _ => None,
                }).collect::<Vec<_>>()
            };
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if matches!(text.galley.text(), "DESKTOP" | "GAMEPAD"))));
            let notes = visible_reason(&out.shapes);
            assert_eq!(notes.len(), 1, "the fully visible source card owns the status");
            assert!(notes[0].bottom() < browse.top());
            assert!((browse.center().x - full.center().x).abs() < 0.1);

            // Scroll the source card away while the genuine action-set
            // catalog target remains reachable. Keep its status nearby
            // without resizing the logical page or the target.
            let shift = body.top() + 55.0 - browse.center().y;
            let mut scrolled_browse = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(body), ..Default::default() }, |ui| {
                ui.set_clip_rect(body);
                focus.begin(ui, None, false);
                let (h, intent, _) = draw_controller_overview_mode(ui, &mut focus, body, full.top() + shift, scale, &model, None);
                assert_eq!(intent, None);
                assert!((height - h).abs() < 0.1);
                scrolled_browse = ui.ctx().read_response(overview_action_set_id(42, None))
                    .expect("the real catalog target remains registered").rect;
            });
            textures.finish(&mut out);
            assert!(body.contains_rect(scrolled_browse));
            let notes = visible_reason(&out.shapes);
            assert_eq!(notes.len(), 1);
            let note = notes[0];
            if inline {
                assert!(note.right() < scrolled_browse.left());
                assert!((note.center().y - scrolled_browse.center().y).abs() < 0.1);
            } else {
                assert!(note.top() > scrolled_browse.bottom());
            }
            assert!(height > body.height());
            let top = body.top() - (height - body.height());
            let mut scroll_h = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(body), ..Default::default() }, |ui| {
                ui.set_clip_rect(body);
                focus.begin(ui, None, false);
                focus.current = Some(rumble);
                let (h, intent, _) = draw_controller_overview_mode(ui, &mut focus, body, top, scale, &model, None);
                scroll_h = h;
                assert_eq!(intent, None);
                // read_response after end_pass may resolve the unscrolled widget.
                // Check the full current focus rect first: a clipped pointer sliver is not enough.
                let (last, place) = focus.focused().expect("bottom real row registered this pass");
                assert_eq!(focus.current, Some(rumble));
                assert_eq!(place, Place::Page);
                assert!(body.expand(0.1).contains_rect(last), "bottom row {last:?} in {body:?}");
                let expected = unscrolled.translate(vec2(0.0, top - full.top()));
                assert!(last.min.distance(expected.min) < 0.1 && last.max.distance(expected.max) < 0.1,
                    "expected scrolled row {expected:?}, got {last:?}");
                let pointer = ui.ctx().read_response(rumble).expect("bottom real row is reachable").rect;
                assert_eq!(pointer, last, "whole current row must accept pointer input");
            });
            textures.finish(&mut out);
            assert!((height - scroll_h).abs() < 0.1);

            model.quick.as_mut().unwrap().action_set_reason = None;
            let mut no_reason_height = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                ui.set_clip_rect(full);
                focus.begin(ui, None, false);
                no_reason_height =
                    draw_controller_overview_mode(ui, &mut focus, full, full.top(), scale, &model, None).0;
            });
            textures.finish(&mut out);
            if inline {
                assert!((height - no_reason_height).abs() < 0.1);
            } else {
                assert!(height - no_reason_height >= note.height());
            }
        }
    }

    #[test]
    fn production_controller_surfaces_use_single_142_scale_at_odin3_130_percent() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 70.7), pos2(1920.0, 1009.3));
        let inflated = 1.7665554;
        let model = ControllerOverviewModel {
            app_id: 42, game_title: "Synthetic game",
            steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
            device_preset_label: None, observed: None, layout_name: "Fixture layout",
            can_edit: false, can_view: true, can_open_input: false, can_open_calibration: true,
            rumble_enabled: true, quick: None,
        };
        let auto = Some(ViewScalePreference::Auto { restore: 1.30 });
        let measure_card_and_hit = |high_contrast: bool, skin: Option<ActiveSkin>| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast);
                d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), 100_u8);
                if let Some(skin) = skin {
                    d.insert_temp(Id::unique("aurora_active_skin"), skin);
                }
            });
            let mut focus = Focus::default();
            let mut hit = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                hit = draw_controller_overview_mode(ui, &mut focus, view, view.top(), inflated, &model, auto).2;
            });
            textures.finish(&mut out);
            let width = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == SpPalette::GREYNEUTRAL_5 && rect.rect.width() > 700.0 => {
                    Some(rect.rect.width())
                }
                _ => None,
            }).expect("passive current-layout card");
            (width, hit)
        };
        // Standard Steam Game Mode Auto on Odin 3 retains the single 1.42x cap.
        let (standard_w, hit) = measure_card_and_hit(false, Some(ActiveSkin::SteamGameMode));
        assert_eq!(measure_card_and_hit(false, None).0, standard_w, "frame-zero controller scale");
        assert!((standard_w - 1136.0).abs() < 0.2, "expected 1136px, got {standard_w}");
        assert!((hit.width() - 525.4).abs() < 0.2, "expected 370*1.42=525.4px, got {}", hit.width());
        // High-contrast and AuroraDefault retain the caller's enlarged scale.
        assert!(measure_card_and_hit(true, Some(ActiveSkin::SteamGameMode)).0 > 1250.0);
        assert!(measure_card_and_hit(false, Some(ActiveSkin::AuroraDefault)).0 > 1250.0);

        // The calibration entry remains a real visible overview action at this scale.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), false);
            d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), 130_u8);
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let mut focus = Focus::default();
        let entry = calibration_entry_id(model.app_id);
        focus.current = Some(entry);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let (_, intent) = draw_controller_overview(ui, &mut focus, view, view.top(), inflated, &model);
            assert_eq!(intent, Some(ControllerOverviewAction::OpenCalibrationReadback));
            let hit = ui.ctx().read_response(entry).expect("real calibration entry");
            assert!(hit.interact_rect.is_positive() && view.contains_rect(hit.interact_rect));
            assert!((hit.interact_rect.width() - 1136.0).abs() < 0.2);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.text() == t!("Calibration and advanced settings")
                && !text.galley.elided && view.intersect(shape.clip_rect)
                    .contains_rect(text.galley.rect.translate(text.pos.to_vec2())))));

        // Calibration readback also uses single 1.42x (row width 800*1.42=1136px) and emits the passive deep row.
        // A stale sample from another game is just as unavailable as no sample.
        for axes in [None, Some(ControllerAxesReadback {
            owner: 76561197960265729, app: 7, visit: 4, instance: 7, observation: 12,
            left: Some((0.875, 0.625)), right: Some((-0.875, -0.625)),
            calibration: None,
        })] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), false);
                d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), 130_u8);
                d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            });
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let (_, back) = draw_calibration_with_axes(ui, &mut focus, view, view.top(), inflated, 42,
                    Some(client::PadCalibration::default()), axes);
                assert!(!back);
                assert!(focus.exists(calibration_back_id(42)));
                assert!(!focus.exists(calibration_entry_id(42)));
            });
            textures.finish(&mut out);
            let separator_w = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::LineSegment { points, stroke } if stroke.color == SpPalette::FIELD_SEPARATOR => {
                    Some((points[1].x - points[0].x).abs())
                }
                _ => None,
            }).expect("calibration row separator");
            assert!((separator_w - 1136.0).abs() < 0.2, "expected 1136px, got {separator_w}");
            let labels: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            }).collect();
            assert!(labels.contains(&t!("Calibration & Deadzones")));
            let (status_clip, status_bounds) = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == t!("Calibration & Deadzones") => {
                    assert!(!text.galley.elided);
                    Some((shape.clip_rect, text.galley.rect.translate(text.pos.to_vec2())))
                }
                _ => None,
            }).expect("visible calibration/deadzones status row");
            assert!(status_bounds.is_positive());
            assert!(view.intersect(status_clip).contains_rect(status_bounds));
            // The row separator above still proves the single 1.42x 800-CSS
            // width. The real calibration painter now clips label and value
            // to distinct 60/40 slots, not the old shared whole-row clip.
            let s = 1.42;
            let row_left = view.center().x - 1136.0 * 0.5;
            let row_top = view.top() + (78.0 + 40.0 + 10.0 + 7.0 * 42.0) * s;
            let row = Rect::from_min_size(pos2(row_left,row_top),vec2(1136.0,42.0*s));
            let inner = row.shrink2(vec2(12.0*s,3.0*s));
            let split = inner.left() + inner.width()*0.6;
            let expected_name = Rect::from_min_max(inner.min,pos2(split-2.0*s,inner.bottom()));
            let expected_value = Rect::from_min_max(pos2(split+2.0*s,inner.top()),inner.max);
            let same_rect = |a: Rect,b: Rect| (a.left()-b.left()).abs()<0.2
                && (a.right()-b.right()).abs()<0.2 && (a.top()-b.top()).abs()<0.2
                && (a.bottom()-b.bottom()).abs()<0.2;
            assert!(same_rect(status_clip, expected_name));
            let (value_clip,value_bounds) = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == t!("Unavailable")
                    && same_rect(shape.clip_rect, expected_value) => {
                    assert!(!text.galley.elided);
                    assert!(text.galley.num_vertices > 0);
                    Some((shape.clip_rect,text.galley.rect.translate(text.pos.to_vec2())))
                }
                _=>None,
            }).expect("unavailable value in the same exact readback row");
            assert!(value_clip.contains_rect(value_bounds));
            assert!(!status_clip.intersect(value_clip).is_positive());
            assert!((value_clip.left()-status_clip.right()-4.0*s).abs()<0.2);
            assert!(row.contains_rect(status_bounds) && row.contains_rect(value_bounds));
            for stale in ["+0.875", "-0.875", "+0.625", "-0.625"] {
                assert!(!labels.contains(&stale), "stale scope must not expose {stale}");
            }
        }
    }

    #[test]
    fn w32_controller_scale_keeps_manual_dpi_and_caps_only_standard_auto() {
        let manual_values = [
            (0.85, 1.173),
            (0.90, 1.242),
            (1.00, 1.380),
            (1.10, 1.518),
            (1.20, 1.656),
            (1.25, 1.725),
            (1.30, 1.794),
            (1.40, 1.932),
            (1.50, 2.070),
        ];
        for ppp in [1.0_f32, 2.0] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0) / ppp);
            for (manual, want_at_1x) in manual_values {
                let mode = ViewScalePreference::from_manual(manual).unwrap();
                let frame = crate::bigpicture::picture_scale(
                    screen, ppp, 1.0, Some(215.0), mode.effective_multiplier(), false,
                );
                let s = controller_scale_for_preference(screen, screen, frame, ppp, true, Some(mode));
                assert_eq!(s, frame, "ppp={ppp} manual={manual}");
                if ppp == 1.0 {
                    assert!((s - want_at_1x).abs() < 0.001, "manual={manual} s={s}");
                }
            }
            let frame = 2.07 / ppp;
            let manual = ViewScalePreference::Manual(1.5);
            let auto = manual.request_auto(true).unwrap();
            assert!((controller_scale_for_preference(screen, screen, frame, ppp, true, Some(auto))
                * ppp - 1.42).abs() < 0.001);
            assert_eq!(controller_scale_for_preference(screen, screen, frame, ppp, false, Some(auto)), frame);
            assert_eq!(controller_scale_for_preference(screen, screen, frame, ppp, true, None), frame);
            assert_eq!(controller_scale_for_preference(screen, screen, frame, ppp, true,
                auto.request_auto(false)), frame);
        }
    }

    #[test]
    fn w32_controller_overview_mode_handoff_uses_the_painted_hit_and_scroll_extent() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(980.0, 520.0));
        let scale = 2.07;
        let mode = Some(ViewScalePreference::Manual(1.5));
        let long = "Synthetic status from the currently selected controller detail. ".repeat(8);
        let model = ControllerOverviewModel {
            app_id: 42,
            game_title: "Fixture",
            steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: None,
            virtual_face_label: None,
            virtual_target_hint: Some(&long),
            device_preset_label: None,
            observed: None,
            layout_name: "Fixture layout",
            can_edit: false,
            can_view: true,
            can_open_input: false,
            can_open_calibration: false,
            rumble_enabled: false,
            quick: None,
        };
        let layout = overview_layout(view, view.top(), scale);
        let point = layout.inspect.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut height = 0.0;
        for (time, events, want) in [
            (1.0, vec![], None),
            (1.04, vec![egui::Event::PointerMoved(point), pointer(true)], None),
            (1.09, vec![pointer(false)], Some(ControllerOverviewAction::ViewLayout)),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(time), events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                focus.begin(ui, None, false);
                let (h, action, rect) = draw_controller_overview_mode(
                    ui, &mut focus, view, view.top(), scale, &model, mode,
                );
                assert_eq!(rect, layout.inspect);
                assert_eq!(action, want);
                height = h;
            });
            textures.finish(&mut out);
        }

        // A partially clipped draw still returns the real visible target, but
        // neither it nor an A edge authorizes the higher-level View action.
        let top = view.bottom() - layout.inspect.bottom() + 1.0;
        let partial = overview_layout(view, top, scale).inspect;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(1.14), ..Default::default()
        }, |ui| {
            ui.set_clip_rect(view);
            focus.current = Some(view_layout_id(model.app_id));
            focus.begin(ui, None, true);
            let (_, action, rect) = draw_controller_overview_mode(
                ui, &mut focus, view, top, scale, &model, mode,
            );
            assert_eq!(rect, partial.intersect(view));
            assert!(rect.is_positive() && rect.height() < partial.height());
            assert_eq!(action, None);
        });
        textures.finish(&mut out);

        assert!(height > view.height());
        let scroll = layout.top_h.min(height - view.height());
        let detail_top = view.top() - scroll;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(1.19), ..Default::default()
        }, |ui| {
            ui.set_clip_rect(view);
            focus.begin(ui, None, false);
            draw_controller_overview_mode(ui, &mut focus, view, detail_top, scale, &model, mode);
        });
        textures.finish(&mut out);
        let (clip, wrapped) = out.shapes.iter().find_map(|shape| {
            if let egui::Shape::Text(text) = &shape.shape
                && text.galley.text().trim_end() == long.trim_end()
            {
                assert!(text.galley.rows.len() > 1);
                Some((shape.clip_rect, Rect::from_min_size(text.pos, text.galley.size())))
            } else {
                None
            }
        }).expect("full wrapped detail has a scroll position");
        assert!(clip.expand(0.1).contains_rect(wrapped), "clipped detail {wrapped:?} in {clip:?}");
    }

    #[test]
    fn w32_controller_calibration_mode_keeps_manual_and_back_at_the_rendered_scale() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let auto = Some(ViewScalePreference::Auto { restore: 1.50 });
        let manual = Some(ViewScalePreference::Manual(1.50));
        for (mode, text_pct, expected) in [
            (auto, 100_u8, 1.42),
            (manual, 100, 2.07),
            (auto, 150, 2.07),
            (None, 100, 2.07),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), text_pct);
                d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            });
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), ..Default::default()
            }, |ui| {
                focus.current = Some(calibration_back_id(42));
                focus.begin(ui, None, true);
                let (height, back) = draw_calibration_with_axes_mode(
                    ui, &mut focus, view, view.top(), 2.07, 42,
                    Some(client::PadCalibration::default()), None, mode,
                );
                assert!(height > 0.0 && back);
            });
            textures.finish(&mut out);
            let width = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::LineSegment { points, stroke } if stroke.color == SpPalette::FIELD_SEPARATOR => {
                    Some((points[1].x - points[0].x).abs())
                }
                _ => None,
            }).expect("read-only calibration row separator");
            assert!((width - 800.0 * expected).abs() < 0.2, "mode={mode:?} text={text_pct}: {width}");
        }
    }

    #[test]
    fn production_observed_controller_capabilities_distinguish_observed_unsupported_and_unknown() {
        let mut live_pad = pad(ControllerFamily::Xbox, "SDL3");
        live_pad.name = "Odin Pad".into();
        live_pad.has_gyro = true;
        live_pad.has_rumble = false;
        let mut meta_pad = pad(ControllerFamily::Xbox, "sysfs");
        meta_pad.name = "Sysfs Pad".into();
        meta_pad.has_gyro = true;
        meta_pad.has_rumble = true;
        let snapshot = DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![live_pad, meta_pad],
            note: None,
        };
        let model = ControllerOverviewModel {
            app_id: 42, game_title: "Synthetic game",
            steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
            device_preset_label: None, observed: Some(&snapshot), layout_name: "Fixture layout",
            can_edit: false, can_view: false, can_open_input: false, can_open_calibration: false,
            rumble_enabled: false, quick: None,
        };
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            draw_controller_overview(ui, &mut focus, view, 0.0, 1.0, &model);
        });
        textures.finish(&mut out);
        let labels: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
            _ => None,
        }).collect();
        let expected_live = format!("{}: {} · {}: {}", t!("Gyro"), t!("Yes"), t!("Game rumble"), t!("Unsupported"));
        let expected_meta = format!("{}: {} · {}: {}", t!("Gyro"), t!("Unknown"), t!("Game rumble"), t!("Unknown"));
        assert!(labels.contains(&expected_live), "missing {expected_live:?} in {labels:?}");
        assert!(labels.contains(&expected_meta), "missing {expected_meta:?} in {labels:?}");
    }

    #[test]
    fn tb1d3_controller_tokens_and_calibration_readback_gauges_match_official_spec() {
        use overview_paint::configurator as cfg;
        // Core TB-1d-3 constants: #3D4450 summary focus, 200+10+40 binding+gear, r=64 h=34 pills,
        // and 91.5 / 28.9 / 10 concentric calibration rings.
        assert_eq!(cfg::SUMMARY_FOCUS_BG, egui::Color32::from_rgb(0x3D, 0x44, 0x50));
        assert_eq!(cfg::SUMMARY_ROW_RADIUS_CSS, 2.0);
        assert_eq!(cfg::BINDING_BTN_W_CSS, 200.0);
        assert_eq!(cfg::BINDING_GEAR_GAP_CSS, 10.0);
        assert_eq!(cfg::GEAR_BTN_SIZE_CSS, 40.0);
        assert_eq!(cfg::CHOOSE_PILL_RADIUS_CSS, 64.0);
        assert_eq!(cfg::CHOOSE_PILL_H_CSS, 34.0);
        assert_eq!(controller_calibration_paint::CALIBRATION_OUTER_RADIUS_CSS, 91.5);
        assert_eq!(controller_calibration_paint::CALIBRATION_DEFAULT_DEADZONE_RADIUS_CSS, 28.9);
        assert_eq!(controller_calibration_paint::CALIBRATION_CENTER_DOT_DIAMETER_CSS, 10.0);
        assert_eq!(
            controller_calibration_paint::CALIBRATION_OUTER_FILL,
            egui::Color32::from_rgb(0x3A, 0x40, 0x4C)
        );
        assert_eq!(
            controller_calibration_paint::CALIBRATION_INNER_FILL,
            egui::Color32::from_rgb(0x57, 0x78, 0x89)
        );

        // On full 1080p calibration readback, twin concentric deadzone gauges emit #3A404C / #577889 / #E0E6EA.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1021.1));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), false);
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let mut cal = client::PadCalibration::default();
        cal.left_deadzone = 10_000.0 / 32_768.0;
        cal.right_deadzone = 10_000.0 / 32_768.0;
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let top = view.top() - 320.0; // Scroll to the measured long-page bottom.
            let sample = ControllerAxesReadback {
                owner: 76561197960265729, app: 42, visit: 4, instance: 7, observation: 12,
                left: Some((0.25, -0.40)), right: Some((-0.33, 0.10)),
                calibration: None,
            };
            let (_, back) = draw_calibration_with_axes(ui, &mut focus, view, top, 1.42, 42, Some(cal), Some(sample));
            assert!(!back);
        });
        textures.finish(&mut out);
        let outer_circles = out.shapes.iter().filter(|sh| {
            matches!(&sh.shape, egui::Shape::Circle(c) if c.fill == controller_calibration_paint::CALIBRATION_OUTER_FILL)
        }).count();
        let inner_circles = out.shapes.iter().filter(|sh| {
            matches!(&sh.shape, egui::Shape::Circle(c) if c.fill == controller_calibration_paint::CALIBRATION_INNER_FILL)
        }).count();
        let dot_halos = out.shapes.iter().filter(|sh| {
            matches!(&sh.shape, egui::Shape::Circle(c) if c.fill == controller_calibration_paint::CALIBRATION_DOT_HALO)
        }).count();
        let center_dots = out.shapes.iter().filter(|sh| {
            matches!(&sh.shape, egui::Shape::Circle(c) if c.fill == controller_calibration_paint::CALIBRATION_DOT_FILL)
        }).count();
        assert_eq!(outer_circles, 2);
        assert_eq!(inner_circles, 2);
        assert_eq!(dot_halos, 2);
        // Each stick bull's-eye dot paints outer + core `#E0E6EA` circles around `#B6C4CC` halo (2 * 2 = 4).
        assert_eq!(center_dots, 4);
    }
}


#[cfg(test)]
#[test]
fn narrow_controller_overview_keeps_real_gear_height() {
    let gap = 8.0;
    assert_eq!(rear_card_height(800.0, 64.0, gap, 1.0), (64.0, true));
    let (h, inline) = rear_card_height(120.0, 76.0, gap, 1.5);
    assert!(!inline);
    assert!(h >= 76.0 + gap + paint::MIN_HIT_TARGET_PX);
}


#[cfg(test)]
#[test]
fn w52_overview_device_gear_actual_paint_clips_and_retires_notice_footprint() {
    for scale in [1.0, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let rect = Rect::from_min_size(pos2(100.0, 80.0), vec2(40.0 * scale, 40.0 * scale));
        let partial = Rect::from_min_max(pos2(rect.left(), rect.top()), pos2(rect.center().x, rect.bottom()));
        let mut focus = Focus::default();
        for (draw, clip, expected) in [(true, view, Some(rect)), (true, partial, Some(partial)),
            (true, Rect::from_min_max(pos2(400.0, 280.0), view.max), None), (false, view, None)] {
            let mut seen = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                assert_eq!(crate::shell::painted_controller_notice_top(ui.ctx()), [None; 5]);
                if draw {
                    focus.begin(ui, None, false);
                    // Unavailable observation is still a genuinely painted gear.
                    assert!(!overview_device_gear(ui, &mut focus, clip, 42, rect, None, scale));
                    focus.end(&[settings_id(42)], settings_id(42));
                }
                let receipts = crate::shell::painted_controller_notice_top(ui.ctx());
                assert_eq!(&receipts[..4], &[None; 4]);
                seen = receipts[4];
            });
            textures.finish(&mut out);
            assert_eq!(seen, expected);
            let mesh_clip = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.vertices.len() == 64 && mesh.indices.len() == 192
                    && shape.clip_rect.intersect(rect).is_positive() => Some(shape.clip_rect.intersect(rect)),
                _ => None,
            });
            assert_eq!(mesh_clip, expected, "only the actually visible clipped vector gear has a receipt");
        }
    }
}

#[cfg(test)]
#[test]
fn w52_overview_device_gear_requires_same_painted_endpoint_through_touch_release() {
    for scale in [1.0,1.42,1.5] {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(640.0,360.0));
        let rect=Rect::from_min_size(pos2(100.0,80.0),vec2(40.0*scale,40.0*scale));
        let point=rect.center();
        let pointer=|pressed|egui::Event::PointerButton{pos:point,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        let mut focus=Focus::default();
        let id=settings_id(42);
        for (proof,events,expected) in [
            (1,vec![],false),(1,vec![egui::Event::PointerMoved(point),pointer(true)],false),
            (2,vec![pointer(false)],false),(2,vec![],false),
            (2,vec![egui::Event::PointerMoved(point),pointer(true)],false),(2,vec![pointer(false)],true)
        ]{
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,events,..Default::default()},|ui|{
                focus.current=Some(id);
                focus.begin(ui,None,false);
                assert_eq!(overview_device_gear(ui,&mut focus,view,42,rect,Some(OverviewDeviceGear::Settings(Id::new(proof))),scale),expected);
                assert_eq!(crate::shell::painted_controller_notice_top(ui.ctx()), [None,None,None,None,Some(rect)]);
                focus.end(&[id],id);
            });
            textures.finish(&mut out);
        }
    }
}

// The live overview interaction fixture belongs to the desktop host. The
// shared overview painter is also included by the independent headless crate,
// which intentionally has no desktop controller, focus or client sampler.
#[cfg(test)]
mod m54i_assignment_handoff {
    use super::*;
    use crate::bigpicture::{focus::{Dir,Focus},system::display_ergonomics::ViewScalePreference};
    use client::{ControllerFamily,DetectedController,DetectionSnapshot};
    use egui::{Color32,Event,Id,Modifiers,PointerButton,RawInput,TouchDeviceId,TouchId,TouchPhase,ViewportId};

    #[test]
    fn live_overview_keeps_distinct_controls_through_set_device_and_scale_handoff() {
        use ControllerOverviewAction as Action;
        let pad = |id:&str| DetectedController {
            id:id.into(),name:"Synthetic same name".into(),family:ControllerFamily::Xbox,
            vendor_id:0,product_id:0,connection:client::ConnectionKind::Unknown,slot:None,battery_percent:None,
            backend:"fixture",has_rumble:false,has_gyro:false,live:client::LiveInput::default(),
        };
        let a=DetectionSnapshot{backend:"fixture",controllers:vec![pad("A")],note:None};
        let b=DetectionSnapshot{backend:"fixture",controllers:vec![pad("B")],note:None};
        let proofs=[Id::unique("m54i-combat"),Id::unique("m54i-menu")];
        let device=[Id::unique("m54i-device-a"),Id::unique("m54i-device-b")];
        let mk=|after:bool| ControllerOverviewModel{
            app_id:42,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
            observed:Some(if after{&b}else{&a}),layout_name:"Synthetic Layout",
            can_edit:true,can_view:true,can_open_input:false,can_open_calibration:false,rumble_enabled:false,
            quick:Some(ControllerQuickSummary{
                extended_buttons_enabled:true,rear_origin:RearBindingOrigin::EndpointProven,
                rear_scope_proof:Some(Id::unique(("m54i-rear-source",after))),rear_input_missing:false,
                rear_bindings:if after{["B Menu","X Menu","A Menu","Y Menu"]}else{["A Combat","B Combat","X Combat","Y Combat"]}.map(str::to_owned),
                r5_subcommand:None,r5_sub_proof:None,action_set_reason:None,gyro_mode:"Off".into(),
                gyro_note:None,gyro_proof:None,odin_test:None,odin_overview:None,
                action_sets:["Combat","Menu"].into_iter().zip(proofs).map(|(label,proof)|ActionSetPill{proof:Some(proof),label:label.into()}).collect(),
                active_action_set:Some(usize::from(after)),saved_layout:None,axes:None,
            }),
        };
        let view_id=view_layout_id(42);let edit_id=edit_layout_id(42);let gear_id=settings_id(42);
        let set_id=overview_action_set_id(42,Some(proofs[1]));
        let rear_id=overview_paddle_id(42,1,false);
        let rear_gear=overview_paddle_id(42,1,true);
        for ppp in [1.0_f32,1.42,2.0] {
        for (pref,physical) in [
            (ViewScalePreference::Manual(1.00),1.38_f32),
            (ViewScalePreference::Auto{restore:1.30},1.42),
            (ViewScalePreference::Manual(1.50),2.07),
        ] {
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(1920.,1080.)/ppp);
            let view=Rect::from_min_max(pos2(0.,58./ppp),pos2(screen.right(),screen.bottom()-59./ppp));
            let frame_scale=if pref.is_auto(){1.38/ppp}else{physical/ppp};
            let ctx=egui::Context::default();
            crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let mut tick=0_u32;
            let mut render=|after:bool,scroll:f32,entry:Option<Id>,dir:Option<Dir>,confirm:bool,events:Vec<Event>| {
                tick+=1;
                let model=mk(after);
                let q=model.quick.as_ref().unwrap();
                let mut raw=RawInput{screen_rect:Some(screen),time:Some(1.+f64::from(tick)*0.1),focused:true,events,..Default::default()};
                raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                let mut seen=None;
                let mut out=ctx.run_ui(raw,|ui|{
                    super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,Some(pref),frame_scale);
                    if let Some(id)=entry{focus.current=Some(id);}
                    focus.begin(ui,dir,confirm);
                    let (extent,action,view_rect)=draw_controller_overview_mode_with_device_gear(
                        ui,&mut focus,view,view.top()-scroll,frame_scale,&model,Some(pref),
                        Some(OverviewDeviceGear::Settings(device[usize::from(after)])));
                    let review=match action{
                        Some(Action::OpenPaddle(1,source))=>{
                            let id=source.opener(42,1).unwrap();
                            let r=ui.ctx().read_response(id).unwrap().rect;
                            let positive=take_overview_paddle_witness(ui,42,id,r,model.observed.unwrap(),q);
                            let duplicate=take_overview_paddle_witness(ui,42,id,r,model.observed.unwrap(),q);
                            assert!(positive&&!duplicate,"only exact current one-shot opener");
                            true
                        }
                        _=>false,
                    };
                    focus.end(&[view_id],view_id);
                    seen=Some((extent,action,[None;6],focus.current,review,view_rect));
                });
                textures.finish(&mut out);
                let painted_view=out.shapes.iter().find_map(|sh|match &sh.shape{
                    egui::Shape::Rect(r) if r.fill==Color32::from_rgb(26,159,255)=>Some(r.rect.intersect(sh.clip_rect)),
                    _=>None
                });
                let mut result=seen.unwrap();
                let hit=|id|crate::test_textures::last_pass_widget(&ctx,id)
                    .filter(|r|r.interact_rect==r.rect&&view.contains_rect(r.rect)&&r.rect.is_positive())
                    .map(|r|r.interact_rect);
                result.2=[view_id,edit_id,gear_id,set_id,rear_id,rear_gear].map(hit);
                if let Some(r)=result.2[0]{assert_eq!(result.5,r);assert_eq!(painted_view,Some(r));}
                for (i,r) in result.2.iter().enumerate(){if let Some(r)=r{
                    assert!(result.2[i+1..].iter().flatten().all(|other|!r.intersect(*other).is_positive()));
                }}
                (result,out.shapes.iter().filter_map(|sh|match &sh.shape{
                    egui::Shape::Text(t)=>Some(t.galley.text().to_owned()), _=>None
                }).collect::<Vec<_>>())
            };
            let touch=|id,down,pos|vec![
                Event::PointerMoved(pos),
                Event::Touch{device_id:TouchDeviceId(3),id:TouchId(id),phase:if down{TouchPhase::Start}else{TouchPhase::End},pos,force:None},
                Event::PointerButton{pos,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE}
            ];
            let start=render(false,0.,Some(view_id),None,false,vec![]).0;
            let v=start.2[0].unwrap();let e=start.2[1].unwrap();let g=start.2[2].unwrap();
            assert!(v.right()<e.left()&&e.right()<g.left());
            assert!(v.height()>=paint::MIN_HIT_TARGET_PX);
            assert!((g.width()*ppp-(40.*physical).max(44.*ppp)).abs()<0.3);
            // Real left-to-right direction and a later A produce Edit, not View or gear.
            assert_eq!(render(false,0.,Some(view_id),Some(Dir::Right),false,vec![]).0.3,Some(edit_id));
            assert_eq!(render(false,0.,None,None,true,vec![]).0.1,Some(Action::EditLayout));
            let _=render(false,0.,Some(view_id),None,false,vec![]);
            assert!(render(false,0.,None,None,false,touch(1,true,v.center())).0.1.is_none());
            assert_eq!(render(false,0.,None,None,false,touch(1,false,v.center())).0.1,Some(Action::ViewLayout));
            // Swap the selected device while a real gear contact is held.
            assert!(render(false,0.,Some(gear_id),None,false,touch(2,true,g.center())).0.1.is_none());
            assert!(render(true,0.,Some(gear_id),None,true,touch(2,false,g.center())).0.1.is_none());
            let _=render(true,0.,Some(gear_id),None,false,vec![]);
            assert_eq!(render(true,0.,None,None,true,vec![]).0.1,Some(Action::OpenControllerDeviceGear(Some(device[1]))));
            // Scroll to the actual row; each set and rear binding still owns a separate registered control.
            let scroll=260.*physical/ppp;
            let x=render(false,scroll,Some(set_id),None,false,vec![]);
            let set=x.0.2[3].unwrap();
            let rear=x.0.2[4].unwrap();
            let rg=x.0.2[5].unwrap();
            assert!(x.1.iter().any(|t|t=="B Combat"));
            assert!(render(false,scroll,None,None,false,touch(3,true,set.center())).0.1.is_none());
            assert_eq!(render(false,scroll,None,None,false,touch(3,false,set.center())).0.1,Some(Action::SelectActionSet(Some(proofs[1]))));
            let _=render(false,scroll,Some(rear_id),None,false,vec![]);
            assert!(render(false,scroll,None,None,false,touch(4,true,rear.center())).0.1.is_none());
            let rebound=render(true,scroll,Some(rear_id),None,true,touch(4,false,rear.center()));
            assert_eq!(rebound.0.1,None,"old rear release and same-batch A cannot authorize new set/device");
            assert!(rebound.1.iter().any(|t|t=="X Menu"));
            assert!(!rebound.1.iter().any(|t|t=="B Combat"));
            let _=render(true,scroll,Some(rear_id),None,false,vec![]);
            let fresh=render(true,scroll,None,None,true,vec![]);
            assert_eq!((fresh.0.1,fresh.0.4),(Some(Action::OpenPaddle(1,PaddleSource::Binding)),true));
            let gear=render(true,scroll,Some(rear_gear),None,false,vec![]).0.2[5].unwrap();
            assert_eq!(gear,rg,"synthetic same-width binding change preserves gear target");
            assert!(render(true,scroll,None,None,false,touch(5,true,gear.center())).0.1.is_none());
            let fresh_gear=render(true,scroll,None,None,false,touch(5,false,gear.center()));
            assert_eq!((fresh_gear.0.1,fresh_gear.0.4),(Some(Action::OpenPaddle(1,PaddleSource::Gear)),true));
        }}
    }
}
