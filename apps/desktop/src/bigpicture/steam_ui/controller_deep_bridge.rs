//! Passive TC-7 deep-page bridge. Route identity is separate from navigation,
//! and each snapshot is bound to its actual owner/context. No input, settings
//! mutation, calibration start/save, or provider discovery lives here.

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
