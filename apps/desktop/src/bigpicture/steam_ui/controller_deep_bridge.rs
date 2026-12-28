//! Passive TC-7 deep-page bridge. Route identity is separate from navigation,
//! and each snapshot is bound to its actual owner/context. No input, settings
//! mutation, calibration start/save, or provider discovery lives here.

use crate::bigpicture::settings::property_input::{self, PropertyInputPolicy};
use std::time::{Duration, Instant};

/// When the existing one-line columns would clip content, measure one stacked
/// card. Its height is also the scroll extent and the complete-row hit target.
pub(in crate::bigpicture) struct StackedPropertyController {
    pub height: f32,
    pub x: f32,
    pub title_y: f32,
    pub note_y: f32,
    pub well: egui::Rect,
    pub well_pad: f32,
    pub chevron: f32,
    pub text: [std::sync::Arc<egui::Galley>; 3],
}

pub(in crate::bigpicture) fn stacked_property_controller(
    painter: &egui::Painter,
    labels: [&str; 3],
    fonts: [egui::FontId; 3],
    width: f32,
    scale: f32,
    odin: bool,
) -> Option<StackedPropertyController> {
    use egui::{Color32, Rect, pos2, vec2};
    if !width.is_finite() || width <= 1.0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let pad = ((if odin { 12.0 } else { 14.0 }) * scale).min(width * 0.08);
    let inner = (width - 2.0 * pad).max(1.0);
    let full: [std::sync::Arc<egui::Galley>; 3] = std::array::from_fn(|i| {
        painter.layout_no_wrap(labels[i].to_owned(), fonts[i].clone(), Color32::PLACEHOLDER)
    });
    let full_value = full[2].size().x;
    let desired_well = (full_value + 48.0 * scale).clamp(250.0 * scale, 290.0 * scale);
    let (title_budget, value_budget) = if odin {
        let well = desired_well.min(inner * 0.5);
        (
            inner - well - 12.0 * scale,
            well - 2.0 * (14.0 * scale).min(well * 0.12) - 3.0 * (5.5 * scale).min(well * 0.08),
        )
    } else {
        let inline = (width - 28.0 * scale).max(1.0);
        (inline - full_value - 12.0 * scale, inline * 0.45)
    };
    if full.iter().all(|g| g.rows.len() == 1)
        && full[0].size().x.max(full[1].size().x) <= title_budget
        && full_value <= value_budget
    {
        return None;
    }

    let well_width = desired_well.min(inner);
    let well_pad = (14.0 * scale).min(well_width * 0.12);
    let chevron = (5.5 * scale).min(well_width * 0.08);
    let value_wrap = (well_width - 2.0 * well_pad - 3.0 * chevron).max(1.0);
    let text: [std::sync::Arc<egui::Galley>; 3] = std::array::from_fn(|i| {
        let wrap = if i == 2 { value_wrap } else { inner };
        painter.layout(labels[i].to_owned(), fonts[i].clone(), Color32::PLACEHOLDER, wrap)
    });
    let title_y = 8.0 * scale;
    let note_y = title_y + text[0].size().y + 3.0 * scale;
    let well_y = note_y + text[1].size().y + 8.0 * scale;
    let well_height = (40.0 * scale).max(text[2].size().y + 12.0 * scale);
    let well = Rect::from_min_size(pos2(width - pad - well_width, well_y), vec2(well_width, well_height));
    Some(StackedPropertyController {
        height: well.bottom() + 8.0 * scale,
        x: pad,
        title_y,
        note_y,
        well,
        well_pad,
        chevron,
        text,
    })
}

#[cfg(test)]
mod w45_property_controller_layout_tests {
    use super::*;
    use egui::{Context, FontId, LayerId, Painter, RawInput, Rect, pos2, vec2};

    #[test]
    fn compact_150_percent_keeps_long_title_note_and_value_in_same_card() {
        let ctx = Context::default();
        let _ = ctx.run(RawInput::default(), |ctx| {
            let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 800.0));
            let painter = Painter::new(ctx.clone(), LayerId::background(), rect);
            let words = [
                "A very long game title for a narrow handheld display · Steam Input",
                "Изменения вступают в силу после перезапуска игры.",
                "Использовать настройки по умолчанию",
            ];
            for odin in [false, true] {
                let layout = stacked_property_controller(
                    &painter, words, [FontId::proportional(24.0), FontId::proportional(20.0), FontId::proportional(24.0)],
                    rect.width(), 1.5, odin,
                ).expect("long text needs the measured fallback");
                let card = Rect::from_min_size(rect.min, vec2(rect.width(), layout.height));
                assert!(layout.text[0].rows.len() > 1);
                let title = Rect::from_min_size(pos2(layout.x, layout.title_y), layout.text[0].size());
                let note = Rect::from_min_size(pos2(layout.x, layout.note_y), layout.text[1].size());
                let value = Rect::from_min_size(
                    pos2(layout.well.left() + layout.well_pad, layout.well.center().y - layout.text[2].size().y * 0.5),
                    layout.text[2].size(),
                );
                assert!(card.contains_rect(title) && card.contains_rect(note) && card.contains_rect(layout.well));
                assert!(title.bottom() < note.top() && note.bottom() < layout.well.top());
                assert!(layout.well.contains_rect(value));
                assert!(value.right() <= layout.well.right() - layout.well_pad - 2.0 * layout.chevron + 1.0);
                assert!(layout.text.iter().all(|galley| !galley.elided));
            }
        });
    }

    #[test]
    fn ordinary_wide_card_retains_the_existing_presentation() {
        let ctx = Context::default();
        let _ = ctx.run(RawInput::default(), |ctx| {
            let painter = Painter::new(ctx.clone(), LayerId::background(), Rect::EVERYTHING);
            for odin in [false, true] {
                assert!(stacked_property_controller(
                    &painter, ["Game · Steam Input", "Changes apply on restart.", "Use default"],
                    [FontId::proportional(16.0), FontId::proportional(14.0), FontId::proportional(16.0)],
                    820.0, 1.0, odin,
                ).is_none());
            }
        });
    }
}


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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfiguratorPage {
    Summary,
    Preview,
    ActionSets,
    Buttons,
    Dpad,
    Triggers,
    Sticks,
    Touchpads,
    Gyroscopes,
    VirtualMenus,
    ChooseConfiguration,
    ChooseCommunity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalibrationPage {
    LeftInputs,
    RightInputs,
    Trackpads,
    Gyro,
    Sensors,
    Outputs,
    Leds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeepPage {
    Configurator(ConfiguratorPage),
    Calibration(CalibrationPage),
}

impl DeepPage {
    pub(crate) const ALL: [Self; 19] = [
        Self::Configurator(ConfiguratorPage::Summary),
        Self::Configurator(ConfiguratorPage::Preview),
        Self::Configurator(ConfiguratorPage::ActionSets),
        Self::Configurator(ConfiguratorPage::Buttons),
        Self::Configurator(ConfiguratorPage::Dpad),
        Self::Configurator(ConfiguratorPage::Triggers),
        Self::Configurator(ConfiguratorPage::Sticks),
        Self::Configurator(ConfiguratorPage::Touchpads),
        Self::Configurator(ConfiguratorPage::Gyroscopes),
        Self::Configurator(ConfiguratorPage::VirtualMenus),
        Self::Configurator(ConfiguratorPage::ChooseConfiguration),
        Self::Configurator(ConfiguratorPage::ChooseCommunity),
        Self::Calibration(CalibrationPage::LeftInputs),
        Self::Calibration(CalibrationPage::RightInputs),
        Self::Calibration(CalibrationPage::Trackpads),
        Self::Calibration(CalibrationPage::Gyro),
        Self::Calibration(CalibrationPage::Sensors),
        Self::Calibration(CalibrationPage::Outputs),
        Self::Calibration(CalibrationPage::Leds),
    ];

    /// Ledger identity, not an executable URL. Nested pickers/OSK are not routes.
    pub(crate) fn route_id(self) -> &'static str {
        use CalibrationPage as K;
        use ConfiguratorPage as C;
        match self {
            Self::Configurator(C::Summary) => "controller.cfg.summary",
            Self::Configurator(C::Preview) => "controller.cfg.preview",
            Self::Configurator(C::ActionSets) => "controller.cfg.actionsets",
            Self::Configurator(C::Buttons) => "controller.cfg.buttons",
            Self::Configurator(C::Dpad) => "controller.cfg.dpad",
            Self::Configurator(C::Triggers) => "controller.cfg.triggers",
            Self::Configurator(C::Sticks) => "controller.cfg.sticks",
            Self::Configurator(C::Touchpads) => "controller.cfg.touchpads",
            Self::Configurator(C::Gyroscopes) => "controller.cfg.gyroscopes",
            Self::Configurator(C::VirtualMenus) => "controller.cfg.virtualmenus",
            Self::Configurator(C::ChooseConfiguration) => "controller.cfg.chooseconfiguration",
            Self::Configurator(C::ChooseCommunity) => {
                "controller.cfg.chooseconfiguration-community"
            }
            Self::Calibration(K::LeftInputs) => "controller.cal.linputs",
            Self::Calibration(K::RightInputs) => "controller.cal.rinputs",
            Self::Calibration(K::Trackpads) => "controller.cal.trackpads",
            Self::Calibration(K::Gyro) => "controller.cal.gyro",
            Self::Calibration(K::Sensors) => "controller.cal.sensors",
            Self::Calibration(K::Outputs) => "controller.cal.outputs",
            Self::Calibration(K::Leds) => "controller.cal.leds",
        }
    }

    pub(crate) fn from_route_id(route: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.route_id() == route)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadbackScope {
    /// The host must resolve the current selected layout, not a fabricated default.
    Configuration {
        owner: u64,
        app: u32,
        visit: u64,
        revision: u64,
    },
    /// Host-attested device instance plus fresh observation generation. Global
    /// PadCalibration preferences are NOT a physical device observation.
    Device {
        owner: u64,
        app: u32,
        visit: u64,
        instance: u64,
        observation: u64,
    },
}

impl ReadbackScope {
    fn valid_for(self, page: DeepPage) -> bool {
        match (self, page) {
            (
                Self::Configuration {
                    owner,
                    app,
                    visit,
                    revision,
                },
                DeepPage::Configurator(_),
            ) => owner != 0 && app != 0 && visit != 0 && revision != 0,
            (
                Self::Device {
                    owner,
                    app,
                    visit,
                    instance,
                    observation,
                },
                DeepPage::Calibration(_),
            ) => owner != 0 && app != 0 && visit != 0 && instance != 0 && observation != 0,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadbackValue<'a> {
    Observed(&'a str),
    Unknown,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadbackRow<'a> {
    pub(crate) label: &'a str,
    pub(crate) value: ReadbackValue<'a>,
}

/// Evidence assembled by a host from one immutable, already verified source.
/// This type never claims to check a real device or resolve a Steam document.
pub(crate) struct PageReadback<'a> {
    pub(crate) page: DeepPage,
    pub(crate) scope: ReadbackScope,
    pub(crate) rows: &'a [ReadbackRow<'a>],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelRows<'a> {
    Ready(&'a [ReadbackRow<'a>]),
    Empty,
    Missing,
    Stale,
    InvalidScope,
}

pub(crate) fn project<'a>(
    page: DeepPage,
    current: ReadbackScope,
    readback: Option<&'a PageReadback<'a>>,
) -> PanelRows<'a> {
    if !current.valid_for(page) {
        return PanelRows::InvalidScope;
    }
    let Some(readback) = readback else {
        return PanelRows::Missing;
    };
    if readback.page != page || readback.scope != current {
        return PanelRows::Stale;
    }
    if readback.rows.is_empty() {
        return PanelRows::Empty;
    }
    PanelRows::Ready(readback.rows)
}

/// Which already selected saved document the host has actually resolved.
/// Auto, unresolved Workshop and a synthesized built-in template must stay
/// Unresolved. This is never a Steam runtime binding acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SavedSelectionKind {
    LocalFile,
    Custom,
    CachedCommunity,
    InstalledTemplate,
    Unresolved,
}

/// Borrow the host's full existing origin (including wake/root/online
/// generations) and exact selected choice, rather than a title or AppID alone.
/// The host must construct current from the live visit, not the cached origin.
pub(crate) struct SavedConfigurationKey<'a, Origin, Choice> {
    pub(crate) scope: ReadbackScope,
    pub(crate) origin: &'a Origin,
    pub(crate) choice: &'a Choice,
    pub(crate) kind: SavedSelectionKind,
}

pub(crate) struct SavedConfiguration<'a, Origin, Choice, Document> {
    pub(crate) key: SavedConfigurationKey<'a, Origin, Choice>,
    /// Already parsed immutable local memory; no loader/network/device here.
    pub(crate) document: &'a Document,
}

/// Only these projections of a verified saved document are known. Zero is a
/// valid count of entries in that document, not a measured runtime setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SavedSummaryFacts<'a> {
    pub(crate) title: Option<&'a str>,
    pub(crate) native_action_pairs: usize,
    pub(crate) legacy_mapped_controls: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SavedSummary<'a> {
    Ready(SavedSummaryFacts<'a>),
    Missing,
    Stale,
    InvalidScope,
    UnsupportedRoute,
}

/// Summary-only adapter. Configurator editing, remote choice lists and real
/// calibration still require their own scoped providers. The inspector may
/// only project the passed document (title/native_actions/legacy_map); it is
/// not called for an absent/revoked/mismatched source.
pub(crate) fn saved_summary<'a, O: Eq, C: Eq, D>(
    page: DeepPage,
    current: &SavedConfigurationKey<'_, O, C>,
    evidence: Option<&SavedConfiguration<'a, O, C, D>>,
    inspect: impl FnOnce(&'a D) -> SavedSummaryFacts<'a>,
) -> SavedSummary<'a> {
    if page != DeepPage::Configurator(ConfiguratorPage::Summary) {
        return SavedSummary::UnsupportedRoute;
    }
    if !current.scope.valid_for(page) {
        return SavedSummary::InvalidScope;
    }
    if current.kind == SavedSelectionKind::Unresolved {
        return SavedSummary::Missing;
    }
    let Some(evidence) = evidence else { return SavedSummary::Missing };
    let key = &evidence.key;
    if key.scope != current.scope || key.origin != current.origin
        || key.choice != current.choice || key.kind != current.kind
    {
        return SavedSummary::Stale;
    }
    SavedSummary::Ready(inspect(evidence.document))
}

/// Never omit the saved-only qualifier on a successful summary. Labels are
/// supplied by the host, and no action, runtime flag or provider ID is drawn.
pub(crate) struct SavedSummaryLabels<'a> {
    pub(crate) status: &'a str,
    pub(crate) saved_only: &'a str,
    pub(crate) runtime_status: &'a str,
    pub(crate) runtime_unverified: &'a str,
    pub(crate) title: &'a str,
    pub(crate) native_action_pairs: &'a str,
    pub(crate) legacy_mapped_controls: &'a str,
    pub(crate) unknown: &'a str,
    pub(crate) missing: &'a str,
    pub(crate) stale: &'a str,
    pub(crate) unsupported: &'a str,
}

impl<'a> SavedSummaryLabels<'a> {
    pub(crate) fn display_rows(&self, summary: SavedSummary<'_>) -> Vec<(&'a str, String)> {
        match summary {
            SavedSummary::Ready(facts) => {
                let title = facts.title.map(str::trim).filter(|title| {
                    !title.is_empty() && title.chars().count() <= 128
                        && !title.chars().any(|c| c.is_control()
                            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                });
                vec![
                    (self.status, self.saved_only.to_owned()),
                    (self.runtime_status, self.runtime_unverified.to_owned()),
                    (self.title, title.unwrap_or(self.unknown).to_owned()),
                    (self.native_action_pairs, facts.native_action_pairs.to_string()),
                    (self.legacy_mapped_controls, facts.legacy_mapped_controls.to_string()),
                ]
            }
            SavedSummary::Missing | SavedSummary::InvalidScope => vec![(self.status, self.missing.to_owned())],
            SavedSummary::Stale => vec![(self.status, self.stale.to_owned())],
            SavedSummary::UnsupportedRoute => vec![(self.status, self.unsupported.to_owned())],
        }
    }
}


/// Separate observations, not a verdict that bindings were applied in the game.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RuntimeActionFacts {
    pub(crate) set: Option<String>,
    pub(crate) layers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RuntimeLayoutFacts {
    pub(crate) native: Option<RuntimeActionFacts>,
    pub(crate) legacy: Option<RuntimeActionFacts>,
    pub(crate) virtual_kernel_write: bool,
}

pub(crate) struct RuntimeSummaryLabels<'a> {
    pub(crate) native_set: &'a str,
    pub(crate) native_layers: &'a str,
    pub(crate) legacy_set: &'a str,
    pub(crate) legacy_layers: &'a str,
    pub(crate) virtual_kernel_write: &'a str,
    pub(crate) game_response: &'a str,
    pub(crate) empty: &'a str,
    pub(crate) observed: &'a str,
}

fn runtime_name(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value.chars().count() <= 128 &&
        !value.chars().any(|c| c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')))
        .then_some(value)
}

impl<'a> SavedSummaryLabels<'a> {
    /// The verified saved document remains the source of its own rows. A
    /// runtime observation is never a substitute for an invalid saved source.
    pub(crate) fn display_scoped_rows(
        &self,
        summary: SavedSummary<'_>,
        labels: &RuntimeSummaryLabels<'a>,
        runtime: Option<&RuntimeLayoutFacts>,
    ) -> Vec<(&'a str, String)> {
        let mut rows = self.display_rows(summary);
        if !matches!(summary, SavedSummary::Ready(_)) {
            return rows;
        }
        rows.remove(1); // Replace the original generic unverified row, not the saved source row.
        let set = |value: Option<&RuntimeActionFacts>| {
            value.and_then(|facts| facts.set.as_deref()).and_then(runtime_name)
                .unwrap_or(self.runtime_unverified).to_owned()
        };
        let layers = |value: Option<&RuntimeActionFacts>| match value {
            Some(facts) if facts.layers.is_empty() => labels.empty.to_owned(),
            Some(facts) if facts.layers.len() <= 32 => facts.layers.iter()
                .map(|name| runtime_name(name)).collect::<Option<Vec<_>>>()
                .map_or_else(|| self.runtime_unverified.to_owned(), |names| names.join(", ")),
            _ => self.runtime_unverified.to_owned(),
        };
        let native = runtime.and_then(|facts| facts.native.as_ref());
        let legacy = runtime.and_then(|facts| facts.legacy.as_ref());
        rows.extend([
            (labels.native_set, set(native)),
            (labels.native_layers, layers(native)),
            (labels.legacy_set, set(legacy)),
            (labels.legacy_layers, layers(legacy)),
            (labels.virtual_kernel_write, if runtime.is_some_and(|r| r.virtual_kernel_write) {
                labels.observed
            } else {
                self.runtime_unverified
            }.to_owned()),
            (labels.game_response, self.runtime_unverified.to_owned()),
        ]);
        rows
    }
}

/// Translated by the caller; UI-only labels must not be interpreted as actions.
pub(crate) struct PanelLabels<'a> {
    pub(crate) status: &'a str,
    pub(crate) empty: &'a str,
    pub(crate) missing: &'a str,
    pub(crate) stale: &'a str,
    pub(crate) unknown: &'a str,
    pub(crate) unsupported: &'a str,
}

impl<'a> PanelLabels<'a> {
    /// Return borrowed display rows only; do not retain the provider scope or
    /// synthesize "off", zero, an axis waveform or a connected-device claim.
    pub(crate) fn display_rows(&self, rows: PanelRows<'a>) -> Vec<(&'a str, &'a str)> {
        match rows {
            PanelRows::Ready(rows) => rows
                .iter()
                .map(|row| {
                    let value = match row.value {
                        ReadbackValue::Observed(value) if !value.trim().is_empty() => value,
                        ReadbackValue::Observed(_) | ReadbackValue::Unknown => self.unknown,
                        ReadbackValue::Unsupported => self.unsupported,
                    };
                    (row.label, value)
                })
                .collect(),
            PanelRows::Empty => vec![(self.status, self.empty)],
            PanelRows::Missing | PanelRows::InvalidScope => vec![(self.status, self.missing)],
            PanelRows::Stale => vec![(self.status, self.stale)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CalibrationPage as K;
    use ConfiguratorPage as C;
    use std::collections::HashSet;
    const CFG: ReadbackScope = ReadbackScope::Configuration {
        owner: 1,
        app: 42,
        visit: 7,
        revision: 9,
    };
    const PAD: ReadbackScope = ReadbackScope::Device {
        owner: 1,
        app: 42,
        visit: 7,
        instance: 3,
        observation: 9,
    };
    const CFG_PAGE: DeepPage = DeepPage::Configurator(C::Summary);
    const PAD_PAGE: DeepPage = DeepPage::Calibration(K::LeftInputs);
    const ROWS: [ReadbackRow; 3] = [
        ReadbackRow {
            label: "Observed",
            value: ReadbackValue::Observed("0"),
        },
        ReadbackRow {
            label: "Unknown",
            value: ReadbackValue::Unknown,
        },
        ReadbackRow {
            label: "Unsupported",
            value: ReadbackValue::Unsupported,
        },
    ];
    fn readback(page: DeepPage, scope: ReadbackScope) -> PageReadback<'static> {
        PageReadback {
            page,
            scope,
            rows: &ROWS,
        }
    }
    fn labels() -> PanelLabels<'static> {
        PanelLabels {
            status: "Status",
            empty: "Empty",
            missing: "Unavailable",
            stale: "Stale",
            unknown: "Unknown",
            unsupported: "Unsupported",
        }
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

    #[test]
    fn exact_nineteen_ledger_ids_have_no_duplicate_or_nested_state() {
        let cfg = [
            C::Summary,
            C::Preview,
            C::ActionSets,
            C::Buttons,
            C::Dpad,
            C::Triggers,
            C::Sticks,
            C::Touchpads,
            C::Gyroscopes,
            C::VirtualMenus,
            C::ChooseConfiguration,
            C::ChooseCommunity,
        ]
        .map(DeepPage::Configurator);
        let cal = [
            K::LeftInputs,
            K::RightInputs,
            K::Trackpads,
            K::Gyro,
            K::Sensors,
            K::Outputs,
            K::Leds,
        ]
        .map(DeepPage::Calibration);
        let ids: HashSet<_> = cfg.into_iter().chain(cal).map(DeepPage::route_id).collect();
        assert_eq!(ids.len(), 19);
        assert!(ids.contains("controller.cfg.chooseconfiguration-community"));
        assert!(ids.contains("controller.cal.rinputs"));
        assert!(!ids.contains("controller.cfg.main"));
        assert!(!ids.contains("controller.cal.general"));
        for page in DeepPage::ALL {
            assert_eq!(DeepPage::from_route_id(page.route_id()), Some(page));
        }
        assert_eq!(DeepPage::from_route_id("controller.cfg.main"), None);
        assert_eq!(DeepPage::from_route_id("controller.cal.general"), None);
    }

    #[test]
    fn cfg_scope_requires_account_app_visit_and_revision() {
        let snap = readback(CFG_PAGE, CFG);
        assert_eq!(project(CFG_PAGE, CFG, Some(&snap)), PanelRows::Ready(&ROWS));
        for current in [
            ReadbackScope::Configuration {
                owner: 2,
                app: 42,
                visit: 7,
                revision: 9,
            },
            ReadbackScope::Configuration {
                owner: 1,
                app: 43,
                visit: 7,
                revision: 9,
            },
            ReadbackScope::Configuration {
                owner: 1,
                app: 42,
                visit: 8,
                revision: 9,
            },
            ReadbackScope::Configuration {
                owner: 1,
                app: 42,
                visit: 7,
                revision: 10,
            },
        ] {
            assert_eq!(project(CFG_PAGE, current, Some(&snap)), PanelRows::Stale);
        }
        assert_eq!(
            project(DeepPage::Configurator(C::Preview), CFG, Some(&snap)),
            PanelRows::Stale
        );
        assert_eq!(
            project(
                CFG_PAGE,
                ReadbackScope::Configuration {
                    owner: 0,
                    app: 42,
                    visit: 7,
                    revision: 9
                },
                Some(&snap)
            ),
            PanelRows::InvalidScope
        );
    }

    #[test]
    fn calibration_never_accepts_configuration_or_another_instance_or_epoch() {
        let snap = readback(PAD_PAGE, PAD);
        assert_eq!(project(PAD_PAGE, PAD, Some(&snap)), PanelRows::Ready(&ROWS));
        assert_eq!(project(PAD_PAGE, CFG, Some(&snap)), PanelRows::InvalidScope);
        let cfg = readback(PAD_PAGE, CFG);
        assert_eq!(project(PAD_PAGE, PAD, Some(&cfg)), PanelRows::Stale);
        for current in [
            ReadbackScope::Device {
                owner: 1,
                app: 42,
                visit: 7,
                instance: 4,
                observation: 9,
            },
            ReadbackScope::Device {
                owner: 1,
                app: 42,
                visit: 7,
                instance: 3,
                observation: 10,
            },
        ] {
            assert_eq!(project(PAD_PAGE, current, Some(&snap)), PanelRows::Stale);
        }
        assert_eq!(
            project(DeepPage::Calibration(K::RightInputs), PAD, Some(&snap)),
            PanelRows::Stale
        );
        assert_eq!(
            project(
                PAD_PAGE,
                ReadbackScope::Device {
                    owner: 1,
                    app: 42,
                    visit: 7,
                    instance: 0,
                    observation: 9
                },
                Some(&snap)
            ),
            PanelRows::InvalidScope
        );
    }

    #[test]
    fn saved_summary_inspects_only_exact_current_local_document() {
        use SavedSelectionKind as K;
        let origin = (5, "owned fixture root", true); // Synthetic host origin.
        let choice = "local fixture choice";
        let doc = ("Parsed title", 2usize, 3usize);
        type Origin = (i32, &'static str, bool);
        type Choice = &'static str;
        type Document = (&'static str, usize, usize);
        fn key<'a>(scope: ReadbackScope, host: &'a Origin, selection: &'a Choice, kind: K)
            -> SavedConfigurationKey<'a, Origin, Choice>
        {
            SavedConfigurationKey { scope, origin: host, choice: selection, kind }
        }
        let evidence = SavedConfiguration { key: key(CFG, &origin, &choice, K::LocalFile), document: &doc };
        fn inspect(document: &Document) -> SavedSummaryFacts<'_> {
            SavedSummaryFacts { title: Some(document.0), native_action_pairs: document.1, legacy_mapped_controls: document.2 }
        }
        assert_eq!(saved_summary(CFG_PAGE, &key(CFG, &origin, &choice, K::LocalFile),
            Some(&evidence), inspect), SavedSummary::Ready(SavedSummaryFacts {
                title: Some("Parsed title"), native_action_pairs: 2, legacy_mapped_controls: 3,
            }));
        let different_wake = (6, "owned fixture root", true);
        let different_root = (5, "other root", true);
        let offline = (5, "owned fixture root", false);
        let other = "other selected document";
        let stale_scope = ReadbackScope::Configuration { owner: 1, app: 42, visit: 8, revision: 9 };
        for (scope, host, selected, kind, expected) in [
            (CFG, &different_wake, &choice, K::LocalFile, SavedSummary::Stale),
            (CFG, &different_root, &choice, K::LocalFile, SavedSummary::Stale),
            (CFG, &offline, &choice, K::LocalFile, SavedSummary::Stale),
            (CFG, &origin, &other, K::LocalFile, SavedSummary::Stale),
            (CFG, &origin, &choice, K::Custom, SavedSummary::Stale),
            (stale_scope, &origin, &choice, K::LocalFile, SavedSummary::Stale),
            (CFG, &origin, &choice, K::Unresolved, SavedSummary::Missing),
            (PAD, &origin, &choice, K::LocalFile, SavedSummary::InvalidScope),
        ] {
            assert_eq!(saved_summary(CFG_PAGE, &key(scope, host, selected, kind), Some(&evidence),
                |_| panic!("stale/invalid provider must not be inspected")), expected);
        }
        for page in [DeepPage::Configurator(C::Buttons), PAD_PAGE] {
            assert_eq!(saved_summary(page, &evidence.key, Some(&evidence), |_| panic!("unsupported route")),
                SavedSummary::UnsupportedRoute);
        }
        assert_eq!(saved_summary(CFG_PAGE, &evidence.key, None::<&SavedConfiguration<'_, _, _, (&str, usize, usize)>>,
            |_| panic!("missing provider")), SavedSummary::Missing);
    }

    #[test]
    fn saved_summary_source_qualifier_and_blank_title_are_distinct() {
        let labels = SavedSummaryLabels {
            status: "Status", saved_only: "Saved layout",
            runtime_status: "Runtime bindings", runtime_unverified: "Not verified",
            title: "Title", native_action_pairs: "Native action pairs", legacy_mapped_controls: "Legacy controls",
            unknown: "Unknown", missing: "Unavailable", stale: "Stale", unsupported: "Unsupported",
        };
        for title in [None, Some(" "), Some("title\u{202e}spoof")] {
            let rows = labels.display_rows(SavedSummary::Ready(SavedSummaryFacts {
                title, native_action_pairs: 0, legacy_mapped_controls: 0,
            }));
            assert_eq!(rows[0], ("Status", labels.saved_only.to_owned()));
            assert_eq!(rows[1], ("Runtime bindings", "Not verified".into()));
            assert_eq!(rows[2], ("Title", "Unknown".into()));
            assert_eq!(rows[3], ("Native action pairs", "0".into()));
            assert_eq!(rows[4], ("Legacy controls", "0".into()));
        }
        assert_eq!(labels.display_rows(SavedSummary::Stale), [("Status", "Stale".to_owned())]);
    }

    #[test]
    fn zero_is_observed_unknown_and_unsupported_are_distinct() {
        assert_eq!(
            labels().display_rows(PanelRows::Ready(&ROWS)),
            vec![
                ("Observed", "0"),
                ("Unknown", "Unknown"),
                ("Unsupported", "Unsupported")
            ]
        );
        let blank = [ReadbackRow {
            label: "Blank",
            value: ReadbackValue::Observed(" "),
        }];
        assert_eq!(
            labels().display_rows(PanelRows::Ready(&blank)),
            vec![("Blank", "Unknown")]
        );
        assert_eq!(
            labels().display_rows(project(CFG_PAGE, CFG, None)),
            vec![("Status", "Unavailable")]
        );
        assert_eq!(
            labels().display_rows(PanelRows::Stale),
            vec![("Status", "Stale")]
        );
        let empty = PageReadback {
            page: CFG_PAGE,
            scope: CFG,
            rows: &[],
        };
        assert_eq!(
            labels().display_rows(project(CFG_PAGE, CFG, Some(&empty))),
            vec![("Status", "Empty")]
        );
    }
}


#[cfg(test)]
#[test]
fn w22_render_does_not_merge_independent_expiration_or_claim_game_response() {
    let saved = SavedSummary::Ready(SavedSummaryFacts {
        title: Some("fixture saved"), native_action_pairs: 2, legacy_mapped_controls: 3,
    });
    let labels = SavedSummaryLabels {
        status: "status", saved_only: "saved", runtime_status: "old", runtime_unverified: "unverified",
        title: "title", native_action_pairs: "pairs", legacy_mapped_controls: "controls",
        unknown: "unknown", missing: "missing", stale: "stale", unsupported: "unsupported",
    };
    let runtime_labels = RuntimeSummaryLabels {
        native_set: "native", native_layers: "native layers", legacy_set: "legacy",
        legacy_layers: "legacy layers", virtual_kernel_write: "kernel", game_response: "game",
        empty: "none", observed: "observed",
    };
    // Simulate the signed provider independently expiring the virtual write
    // (250ms), Native (2s), and Legacy (2s), while its foreground is renewed.
    let action = |name: &str, layers: &[&str]| RuntimeActionFacts {
        set: Some(name.to_owned()), layers: layers.iter().map(|s| (*s).to_owned()).collect(),
    };
    let native = action("native gameplay", &["aim"]);
    let legacy = action("legacy menu", &[]);
    let set = |now: u64, at: u64, max: u64| now.checked_sub(at).is_some_and(|age| age <= max);
    for (now, expected) in [
        (250, ["native gameplay", "aim", "legacy menu", "none", "observed"]),
        (251, ["native gameplay", "aim", "legacy menu", "none", "unverified"]),
        (2001, ["unverified", "unverified", "legacy menu", "none", "unverified"]),
        (2201, ["unverified", "unverified", "unverified", "unverified", "unverified"]),
    ] {
        let r = RuntimeLayoutFacts {
            native: set(now, 0, 2000).then_some(native.clone()),
            legacy: set(now, 200, 2000).then_some(legacy.clone()),
            virtual_kernel_write: set(now, 0, 250),
        };
        let rows = labels.display_scoped_rows(saved, &runtime_labels, Some(&r));
        assert_eq!(rows.first(), Some(&("status", "saved".to_owned())));
        assert_eq!(rows.last(), Some(&("game", "unverified".to_owned())));
        assert_eq!(rows[4..9].iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), expected);
        assert_eq!(labels.display_scoped_rows(SavedSummary::Stale, &runtime_labels, Some(&r)),
            vec![("status", "stale".to_owned())]);
    }
}
