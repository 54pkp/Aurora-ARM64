//! Managed limits and GPU-clock capability are deliberately separate.
//! A GPU target (MHz), measured frequency (Hz), and a power limit (mW) are
//! never substitutes for one another.

/// The scope of a managed limit is part of its contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerDomain {
    Cpu,
    Gpu,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerLimitUnit {
    Milliwatts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerLimitAvailability {
    NoVerifiedProvider,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PowerLimitReadout {
    pub(crate) domain: PowerDomain,
    pub(crate) unit: PowerLimitUnit,
    pub(crate) availability: PowerLimitAvailability,
    pub(crate) legal_range_mw: Option<(u32, u32)>,
    pub(crate) discrete_targets_mw: &'static [u32],
    pub(crate) writable: bool,
    pub(crate) readback_mw: Option<u32>,
}

/// W17 and the UIW81 public capability snapshot have no verified independent
/// CPU/GPU/system mW limit provider. RootManager's SetTdpLimit method name
/// alone establishes neither the board's legal range nor its current limit.
/// Until a reviewed provider attests domain, unit, legal targets and a
/// same-provider/ticket readback, there is no setter or lease for this state.
/// Profiles, clocks, power draw and battery readings cannot populate this.
pub(crate) const fn power_limit_readout(domain: PowerDomain) -> PowerLimitReadout {
    PowerLimitReadout {
        domain,
        unit: PowerLimitUnit::Milliwatts,
        availability: PowerLimitAvailability::NoVerifiedProvider,
        legal_range_mw: None,
        discrete_targets_mw: &[],
        writable: false,
        readback_mw: None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GpuControl {
    pub(super) legal_mhz: Vec<u16>,
    // Declared operations only. The service still authorizes the current
    // caller at Set time; this is not a grant or evidence of a successful Set.
    pub(super) requestable: bool,
}

#[cfg(any(test, target_os = "linux"))]
pub(super) const GPU_MODES: &str = "AvailableGpuPerformanceLevels";
#[cfg(any(test, target_os = "linux"))]
pub(super) const GPU_CLOCK_MIN: &str = "ManualGpuClockMin";
#[cfg(any(test, target_os = "linux"))]
pub(super) const GPU_CLOCK_MAX: &str = "ManualGpuClockMax";

#[cfg(any(test, target_os = "linux"))]
impl GpuControl {
    /// Match the signed Power1 contract against the live Adreno OPPs.
    /// The daemon supplies a range, not a step. Exactly representable OPPs
    /// become choices, never a fabricated integer grid or fixed fixture.
    pub(super) fn verified(
        introspection: &str,
        modes: &str,
        min: &str,
        max: &str,
        configured_mhz: u16,
        available_hz: &[u64],
    ) -> Option<Self> {
        const HZ_PER_MHZ: u64 = 1_000_000;
        if !matches!(
            super::strip_busctl_variant_prefix(modes)
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .as_slice(),
            ["as", "2", "\"auto\"", "\"manual\""] | ["as", "2", "\"manual\"", "\"auto\""]
        ) {
            return None;
        }
        let ("u", min) = super::parse_clock(min)? else {
            return None;
        };
        let ("u", max) = super::parse_clock(max)? else {
            return None;
        };
        let properties = Power1GpuProperties::parse(introspection)?;
        let lo_hz = u64::from(min) * HZ_PER_MHZ;
        let hi_hz = u64::from(max) * HZ_PER_MHZ;
        // The signed read-only sample inferred MHz from this correspondence.
        // Each provider endpoint must land on a real OPP; a smaller valid
        // provider range still yields only its intersection with the OPPs.
        if min == 0
            || min > max
            || available_hz.windows(2).any(|w| w[0] >= w[1])
            || available_hz.binary_search(&lo_hz).is_err()
            || available_hz.binary_search(&hi_hz).is_err()
        {
            return None;
        }
        let legal_mhz: Vec<u16> = available_hz
            .iter()
            .copied()
            .filter(|hz| (lo_hz..=hi_hz).contains(hz) && hz % HZ_PER_MHZ == 0)
            .map(|hz| (hz / HZ_PER_MHZ) as u16)
            .collect();
        // Do not expose a writable mode when its configured baseline could
        // not be restored exactly. This value is not instantaneous cur_freq.
        let requestable = properties.mode_writable
            && properties.clock_writable
            && legal_mhz.binary_search(&configured_mhz).is_ok();
        Some(Self {
            legal_mhz,
            requestable,
        })
    }
}

#[cfg(any(test, target_os = "linux"))]
struct Power1GpuProperties {
    mode_writable: bool,
    clock_writable: bool,
}

#[cfg(any(test, target_os = "linux"))]
impl Power1GpuProperties {
    fn word(input: &str) -> Option<(&str, &str)> {
        let input = input.trim_start();
        let end = input.find(|c: char| c.is_ascii_whitespace()).unwrap_or(input.len());
        (end != 0).then_some((&input[..end], &input[end..]))
    }

    fn quoted_tail(input: &str) -> Option<&str> {
        let (_, tail) = super::parse_quoted_token(input.trim_start())?;
        // A flag must be separated from the data column, not merely follow
        // a quote in malformed output.
        (tail.is_empty() || tail.starts_with(|c: char| c.is_ascii_whitespace())).then_some(tail)
    }

    fn property(input: &str, name: &str, signature: &str) -> Option<bool> {
        let mut rows = input.lines().filter_map(|line| {
            let (field, rest) = Self::word(line)?;
            (field.strip_prefix('.').unwrap_or(field) == name).then_some(rest)
        });
        let row = rows.next()?;
        let (kind, row) = Self::word(row)?;
        let (sig, data) = Self::word(row)?;
        if rows.next().is_some() || kind != "property" || sig != signature {
            return None;
        }
        // Consume the typed Data column before interpreting the flags.
        // split_ascii_whitespace on the whole row would mistake e.g.
        // "not writable here" for an actual writable flag.
        let (first, tail) = Self::word(data)?;
        let flags = if first == "-" {
            tail // busctl may omit the introspected value; Get is checked separately
        } else {
            match signature {
                "s" => Self::quoted_tail(data)?,
                "u" => {
                    first.parse::<u32>().ok()?;
                    tail
                }
                "as" => {
                    let count = first.parse::<usize>().ok().filter(|n| *n <= 128)?;
                    let mut rest = tail;
                    for _ in 0..count {
                        rest = Self::quoted_tail(rest)?;
                    }
                    rest
                }
                _ => return None,
            }
        };
        // The remaining data must contain only complete flag tokens.
        // Unknown/malformed introspection is not a grant to write.
        let mut writable = false;
        let mut constant = false;
        for flag in flags.split_ascii_whitespace() {
            match flag {
                "writable" if !writable => writable = true,
                "const" if !constant => constant = true,
                "-" | "emits-change" | "emits-invalidation"
                | "deprecated" | "privileged" | "explicit" | "hidden" => {}
                _ => return None,
            }
        }
        (!(writable && constant)).then_some(writable)
    }

    fn parse(input: &str) -> Option<Self> {
        // These three must be read-only according to the signed contract.
        if Self::property(input, GPU_MODES, "as")?
            || Self::property(input, GPU_CLOCK_MIN, "u")?
            || Self::property(input, GPU_CLOCK_MAX, "u")?
        {
            return None;
        }
        Some(Self {
            mode_writable: Self::property(input, "GpuPerformanceLevel", "s")?,
            clock_writable: Self::property(input, "ManualGpuClock", "u")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        "org.armada.Power1 interface - - -\n",
        ".AvailableGpuPerformanceLevels property as 2 \"auto\" \"manual\" const\n",
        ".GpuPerformanceLevel property s \"auto\" emits-change writable\n",
        ".ManualGpuClock property u 1100 emits-change writable\n",
        ".ManualGpuClockMin property u 160 const\n",
        ".ManualGpuClockMax property u 1100 const\n",
    );
    const MODES: &str = r#"as 2 "auto" "manual""#;
    const OPP: [u16; 14] = [160, 222, 342, 389, 443, 525, 607, 660, 734, 832, 900, 967, 1050, 1100];

    #[test]
    fn w18_real_gpu_range_only_admits_exact_discrete_opps() {
        let mut hz = OPP.map(|v| u64::from(v) * 1_000_000).to_vec();
        hz.insert(1, 201_500_000); // not representable by the provider's unit
        let cap = GpuControl::verified(FIXTURE, MODES, "u 160", "u 1100", 1100, &hz).unwrap();
        assert!(cap.requestable);
        assert_eq!(cap.legal_mhz.as_slice(), &OPP);
        assert!(!cap.legal_mhz.contains(&201));
        let restricted = GpuControl::verified(FIXTURE, MODES, "u 222", "u 1050", 734, &hz).unwrap();
        assert_eq!(restricted.legal_mhz.as_slice(), &OPP[1..13]);
        assert!(GpuControl::verified(FIXTURE, MODES, "u 160000000", "u 1100000000", 1100, &hz).is_none());
        assert!(GpuControl::verified(FIXTURE, MODES, "u 160", "u 1099", 1100, &hz).is_none());
    }

    #[test]
    fn w38_singleton_live_provider_range_is_one_exact_opp() {
        let hz = [160_000_000, 734_000_000, 1100_000_000];
        let cap = GpuControl::verified(FIXTURE, MODES, "u 734", "u 734", 734, &hz).unwrap();
        assert_eq!(cap.legal_mhz, [734]);
        assert!(cap.requestable);
        assert!(!GpuControl::verified(FIXTURE, MODES, "u 734", "u 734", 1100, &hz).unwrap().requestable);
        assert!(GpuControl::verified(FIXTURE, MODES, "u 735", "u 735", 735, &hz).is_none());
    }

    #[test]
    fn w18_gpu_rejects_wrong_contract_and_does_not_assume_writable() {
        let hz = [160_000_000, 1100_000_000];
        let clock_read_only = FIXTURE.replace("u 1100 emits-change writable", "u 1100 emits-change");
        assert!(!GpuControl::verified(&clock_read_only, MODES, "u 160", "u 1100", 1100, &hz).unwrap().requestable);
        let clock_wrong_type = FIXTURE.replace("property u 1100 emits-change", "property t 1100 emits-change");
        assert!(GpuControl::verified(&clock_wrong_type, MODES, "u 160", "u 1100", 1100, &hz).is_none());
        assert!(GpuControl::verified(FIXTURE, r#"as 1 "manual""#, "u 160", "u 1100", 1100, &hz).is_none());
        assert!(!GpuControl::verified(FIXTURE, MODES, "u 160", "u 1100", 999, &hz).unwrap().requestable);
        let duplicate = format!("{FIXTURE}.ManualGpuClock property u 1100 writable\n");
        assert!(GpuControl::verified(&duplicate, MODES, "u 160", "u 1100", 1100, &hz).is_none());
    }

    #[test]
    fn w51_introspection_value_cannot_masquerade_as_writable_flag() {
        let hz = [160_000_000, 1100_000_000];
        let quoted = FIXTURE.replace(r#"s "auto" emits-change writable"#,
            r#"s "not writable here" emits-change"#);
        let cap = GpuControl::verified(&quoted, MODES, "u 160", "u 1100", 1100, &hz).unwrap();
        assert_eq!(cap.legal_mhz, [160, 1100]);
        assert!(!cap.requestable, "a quoted value is never an operation flag");
        let escaped = FIXTURE.replace(r#"s "auto" emits-change writable"#,
            r#"s "test \" writable phrase" emits-change"#);
        assert!(!GpuControl::verified(&escaped, MODES, "u 160", "u 1100", 1100, &hz).unwrap().requestable);
        let joined = FIXTURE.replace(r#"s "auto" emits-change writable"#,
            r#"s "auto"writable"#);
        assert!(GpuControl::verified(&joined, MODES, "u 160", "u 1100", 1100, &hz).is_none());
        let contradictory = FIXTURE.replace("emits-change writable", "const writable");
        assert!(GpuControl::verified(&contradictory, MODES, "u 160", "u 1100", 1100, &hz).is_none());
        let malformed = FIXTURE.replace(r#"as 2 "auto" "manual" const"#,
            r#"as 3 "auto" "manual" const"#);
        assert!(GpuControl::verified(&malformed, MODES, "u 160", "u 1100", 1100, &hz).is_none());
    }

    #[test]
    fn w18_no_verified_milliwatt_provider_never_produces_any_control() {
        for domain in [PowerDomain::Cpu, PowerDomain::Gpu, PowerDomain::System] {
            let readout = power_limit_readout(domain);
            assert_eq!(readout.domain, domain);
            assert_eq!(readout.unit, PowerLimitUnit::Milliwatts);
            assert_eq!(readout.availability, PowerLimitAvailability::NoVerifiedProvider);
            assert_eq!(readout.legal_range_mw, None);
            assert!(readout.discrete_targets_mw.is_empty());
            assert!(!readout.writable);
            assert_eq!(readout.readback_mw, None);
        }
    }
}
