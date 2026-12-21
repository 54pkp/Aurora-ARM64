//! Zero-dependency Wayland compositor A/B comparison parser, ranker, and
//! Chinese/English report renderer for Odin 3 (Sway vs KWin).
//!
//! Ingests JSON outputs from `tools/odin3-compositor-compare.py` (both `--json`
//! and `--ranking --json`), `tools/odin3-scanout-test.py`, panel run archives
//! (`docs/odin3-internal-panel.json`), and virtual matrix archives
//! (`docs/odin3-compositor-samples.json`).
//!
//! Design invariants:
//! - Pure `std` only (zero external crate dependencies, zero `unsafe`).
//! - Strictly separates four presentation paths:
//!   1. `NativeWindow` (native Wayland window / UI readiness only)
//!   2. `GpuComposite` (GPU composition or an unconfirmed panel path)
//!   3. `VerifiedDirectScanout` (physical panel primary-plane verified direct scanout)
//!   4. `Framegen` (frame-generation active, e.g. LSFG / interpolation)
//! - Virtual `ZERO_COPY` or hardware clock flags never prove physical direct scanout.
//! - Ranks candidates strictly in priority order:
//!   (1) Functional completeness > (2) P95/P99 frametime & latency > (3) Power draw.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;

const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;

/// Standard Odin 3 game-mode functional completeness checklist (matches `odin3_compare/ranking.py`).
const STANDARD_FEATURES: [&str; 7] = [
    "full_suite",
    "hdr",
    "controller",
    "menu",
    "plugins",
    "effects",
    "fallback",
];

/// Required per-game direct scanout evidence keys (matches `odin3_compare/ranking.py`).
const DIRECT_GAME_KEYS: [&str; 6] = [
    "native_wayland",
    "buffer_owner",
    "presentation",
    "compositor",
    "primary",
    "restored",
];

/// Required Wayland protocol short flags for Odin 3 game mode (`docs/odin3-compositor-samples.json`).
/// `p` presentation, `l` layer-shell, `a` activation, `c` color-manager, `s` explicit sync,
/// `d` DMA-BUF, `t` tearing control, `i` text-input-v3, `v` viewporter, `x` xdg-shell.
const REQUIRED_PROTOCOL_FLAGS: [char; 10] = ['p', 'l', 'a', 'c', 's', 'd', 't', 'i', 'v', 'x'];

/// Parser / validation error for A/B comparison inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReportError(String);

impl ReportError {
    fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for ReportError {}

/// Display measurement environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Scope {
    Panel,
    Virtual,
}

/// Normalized compositor family for Sway vs KWin comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum CompositorKind {
    Sway,
    KWin,
    Other,
}

impl CompositorKind {
    fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower == "sway" || lower.starts_with("sway-") || lower.starts_with("sway.") {
            Self::Sway
        } else if lower == "kwin" || lower.starts_with("kwin-") || lower.starts_with("kwin.") {
            Self::KWin
        } else {
            Self::Other
        }
    }
}

/// Strictly separated presentation pipeline category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PresentationPath {
    VerifiedDirectScanout,
    GpuComposite,
    NativeWindow,
    Framegen,
}

/// Specific functional gap recorded during ingestion.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FunctionalGap {
    FatalFailure,
    SoftwareFallback,
    AtomicOrTimeoutFault,
    MissingFeature(String),
    MissingPerGameScanout,
    MissingProtocols(String),
    UnverifiedDirectScanout,
    UnverifiedMenuRecovery,
    VirtualOnly,
}

/// Tier 1: functional completeness evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FunctionalCompleteness {
    pub fatal_failure: bool,
    pub software_fallback: bool,
    pub atomic_or_timeout_fault: bool,
    pub declared_features_passed: u8,
    pub declared_features_total: u8,
    pub games_verified: u16,
    pub games_total: u16,
    pub protocols_present: u8,
    pub protocols_expected: u8,
    pub verified_direct_scanout: bool,
    pub menu_recovery_ok: bool,
    pub gaps: Vec<FunctionalGap>,
}

impl FunctionalCompleteness {
    /// Basis-point score (0..=10000) for explicit `selection.features` + `selection.games`.
    pub(crate) fn declared_score_bps(&self) -> u16 {
        let total = u32::from(self.declared_features_total) + u32::from(self.games_total);
        if total == 0 {
            return 0;
        }
        let passed = u32::from(self.declared_features_passed) + u32::from(self.games_verified);
        ((passed.min(total) * 10_000) / total) as u16
    }

    /// Basis-point score (0..=10000) for Wayland protocol coverage (demo / matrix workloads).
    pub(crate) fn protocol_score_bps(&self) -> u16 {
        let total = u32::from(self.protocols_expected);
        if total == 0 {
            return 0;
        }
        let passed = u32::from(self.protocols_present).min(total);
        ((passed * 10_000) / total) as u16
    }

    /// Strict Tier-1 ordering key (larger tuple = more functionally complete).
    fn tier1_key(&self) -> (bool, bool, bool, u16, u16, bool, bool) {
        (
            !self.fatal_failure,
            !self.software_fallback,
            !self.atomic_or_timeout_fault,
            self.declared_score_bps(),
            self.protocol_score_bps(),
            self.verified_direct_scanout,
            self.menu_recovery_ok,
        )
    }
}

/// Tier 2: frametime stability & latency metrics.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TimingMetrics {
    pub output_hz: Option<u32>,
    pub fps: Option<u32>,
    pub submitted: u64,
    pub presented: u64,
    pub discarded: u64,
    pub timed_out: u64,
    pub missed_slots: u64,
    pub zero_copy: u64,
    pub long_intervals: u64,
    pub frametime_p50_ms: Option<f64>,
    pub frametime_p95_ms: Option<f64>,
    pub frametime_p99_ms: Option<f64>,
    pub max_interval_ms: Option<f64>,
    pub submit_to_present_p95_ms: Option<f64>,
    pub submit_to_present_p99_ms: Option<f64>,
    pub input_to_photon_ms: Option<f64>,
    pub menu_open_ms: Option<f64>,
    pub teardown_ms: Option<f64>,
    pub scanout_recovery_ms: Option<f64>,
    pub ready_ui_ms: Option<f64>,
}

impl TimingMetrics {
    pub(crate) fn dropped_or_missed(&self) -> u64 {
        self.discarded
            .saturating_add(self.timed_out)
            .saturating_add(self.missed_slots)
    }

    pub(crate) fn stutter_and_loss_count(&self) -> u64 {
        self.dropped_or_missed().saturating_add(self.long_intervals)
    }

    fn effective_latency(&self, use_physical: bool) -> Option<f64> {
        let raw = if use_physical {
            self.input_to_photon_ms
        } else {
            self.submit_to_present_p95_ms.or(self.ready_ui_ms)
        };
        raw.filter(|v| v.is_finite())
    }

    fn has_any_timing(&self) -> bool {
        [
            self.frametime_p95_ms,
            self.frametime_p99_ms,
            self.input_to_photon_ms,
            self.submit_to_present_p95_ms,
            self.ready_ui_ms,
        ]
        .into_iter()
        .any(|v| v.is_some_and(|x| x.is_finite()))
    }
}

/// Tier 3: power draw & per-frame energy metrics.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PowerMetrics {
    pub average_w: Option<f64>,
    pub joules_per_frame: Option<f64>,
    pub energy_j: Option<f64>,
    pub window_seconds: Option<f64>,
    pub verified_whole_system: bool,
}

impl PowerMetrics {
    fn effective_power_w(&self, require_verified: bool) -> Option<f64> {
        if require_verified && !self.verified_whole_system {
            None
        } else {
            self.average_w.filter(|v| v.is_finite())
        }
    }

    fn effective_j_per_frame(&self, require_verified: bool) -> Option<f64> {
        if require_verified && !self.verified_whole_system {
            None
        } else {
            self.joules_per_frame.filter(|v| v.is_finite())
        }
    }
}

/// Auxiliary compositor resource footprint (tie-breaker only after Tier 1–3).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResourceMetrics {
    pub cpu_one_core_pct: Option<f64>,
    pub pss_mib: Option<f64>,
}

/// Aggregated summary of one compositor configuration arm.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CandidateSummary {
    pub id: String,
    pub compositor: String,
    pub compositor_kind: CompositorKind,
    pub variant: String,
    pub renderer: Option<String>,
    pub compositor_version: Option<String>,
    pub scope: Scope,
    pub path: PresentationPath,
    pub pre_rotated: bool,
    pub effect_profile: Option<String>,
    pub runs: u32,
    pub functional: FunctionalCompleteness,
    pub timing: TimingMetrics,
    pub power: PowerMetrics,
    pub resources: ResourceMetrics,
    pub warnings: Vec<String>,
}

impl CandidateSummary {
    fn display_label(&self) -> String {
        let base = match self.compositor.as_str() {
            "sway" => "Sway GLES2".to_owned(),
            "sway-vk" => "Sway Vulkan".to_owned(),
            "kwin" => match self.renderer.as_deref() {
                Some(r) => format!("KWin {r}"),
                None => "KWin".to_owned(),
            },
            other => match self.renderer.as_deref() {
                Some(r) if !other.contains(r) => format!("{other} {r}"),
                _ => other.to_owned(),
            },
        };
        let mut out = base;
        if let Some(ver) = self.compositor_version.as_deref() {
            out.push_str(&format!(" {ver}"));
        }
        if self.variant != "stock" {
            out.push_str(&format!(" ({})", self.variant));
        }
        match (self.timing.output_hz, self.timing.fps) {
            (Some(hz), Some(fps)) if fps != hz => out.push_str(&format!(" @{hz}Hz/{fps}fps")),
            (Some(hz), _) => out.push_str(&format!(" @{hz}Hz")),
            (None, Some(fps)) => out.push_str(&format!(" @{fps}fps")),
            (None, None) => {}
        }
        if self.runs > 1 {
            out.push_str(&format!(" ×{}", self.runs));
        }
        if let Some(profile) = self.effect_profile.as_deref() {
            if self.path == PresentationPath::Framegen {
                out.push_str(&format!(" [{profile}]"));
            }
        }
        out
    }
}

/// Which priority tier decided a candidate's rank or head-to-head outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionTier {
    Functional,
    FrametimeAndLatency,
    PowerDraw,
    ResourceOrTie,
    SingleCandidate,
}

/// Ranked candidate entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RankedCandidate {
    pub rank: usize,
    pub in_timing_parity_band: bool,
    pub decided_by: DecisionTier,
    pub candidate: CandidateSummary,
}

/// Candidates partitioned strictly by presentation path.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PathBuckets {
    pub verified_direct_scanout: Vec<RankedCandidate>,
    pub gpu_composite: Vec<RankedCandidate>,
    pub native_window: Vec<RankedCandidate>,
    pub framegen: Vec<RankedCandidate>,
}

/// Direct Sway vs KWin summary when both families are present.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HeadToHead {
    pub best_sway: CandidateSummary,
    pub best_kwin: CandidateSummary,
    pub winner: Option<CompositorKind>,
    pub decided_by: DecisionTier,
}

/// Failed run recorded separately (never scored as a valid candidate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FailedRun {
    pub source: usize,
    pub compositor: String,
    pub exit_code: Option<u32>,
    pub reason: String,
}

/// Configuration for strict-priority ranking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RankConfig {
    /// Tie tolerance (ms) for Tier 2 P95/P99 frametime & latency before Tier 3 power breaks ties.
    /// Set to `0.0` for exact Tier 2 ordering with Tier 3 on exact ties only.
    pub timing_margin_ms: f64,
    /// When `true`, only verified whole-system steady-state power windows count in Tier 3.
    pub require_verified_power: bool,
}

impl Default for RankConfig {
    fn default() -> Self {
        Self {
            timing_margin_ms: 0.5,
            require_verified_power: false,
        }
    }
}

/// Output language for the concise Markdown comparison table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReportLanguage {
    ZhCn,
    En,
    Bilingual,
}

/// Complete parsed, separated, and ranked A/B comparison summary.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AbReportSummary {
    pub overall: Vec<RankedCandidate>,
    pub buckets: PathBuckets,
    pub sway_vs_kwin: Option<HeadToHead>,
    pub failures: Vec<FailedRun>,
    pub warnings: Vec<String>,
    pub config: RankConfig,
}

/// Parse one or more JSON documents and produce a separated & strictly ranked summary.
pub(crate) fn parse_and_summarize(
    inputs: &[&str],
    config: RankConfig,
) -> Result<AbReportSummary, ReportError> {
    if inputs.is_empty() {
        return Err(ReportError::new("no JSON inputs provided"));
    }
    if !config.timing_margin_ms.is_finite() || config.timing_margin_ms < 0.0 {
        return Err(ReportError::new(
            "timing_margin_ms must be a finite non-negative number",
        ));
    }
    let mut records = Vec::new();
    let mut failures = Vec::new();
    let mut warnings = Vec::new();

    for (idx, raw) in inputs.iter().enumerate() {
        let source = idx + 1;
        ingest_raw_input(raw, source, &mut records, &mut failures, &mut warnings)?;
    }

    if records.is_empty() && failures.is_empty() {
        return Err(ReportError::new(
            "no recognizable compositor measurements found in inputs",
        ));
    }

    let aggregated = aggregate_records(records);
    add_methodology_warnings(&aggregated, &failures, &mut warnings);
    dedup_strings(&mut warnings);

    let overall = rank_candidates(aggregated.clone(), config);
    let buckets = PathBuckets {
        verified_direct_scanout: rank_candidates(
            aggregated
                .iter()
                .filter(|c| c.path == PresentationPath::VerifiedDirectScanout)
                .cloned()
                .collect(),
            config,
        ),
        gpu_composite: rank_candidates(
            aggregated
                .iter()
                .filter(|c| c.path == PresentationPath::GpuComposite)
                .cloned()
                .collect(),
            config,
        ),
        native_window: rank_candidates(
            aggregated
                .iter()
                .filter(|c| c.path == PresentationPath::NativeWindow)
                .cloned()
                .collect(),
            config,
        ),
        framegen: rank_candidates(
            aggregated
                .iter()
                .filter(|c| c.path == PresentationPath::Framegen)
                .cloned()
                .collect(),
            config,
        ),
    };

    let sway_vs_kwin = build_head_to_head(&overall, config);

    Ok(AbReportSummary {
        overall,
        buckets,
        sway_vs_kwin,
        failures,
        warnings,
        config,
    })
}

/// Offline CLI entrypoint wired to `aurora --odin-ab-report`.
pub(crate) fn cli(args: &[impl AsRef<OsStr>]) -> Result<(), Box<dyn Error>> {
    let opts = CliOptions::parse(args)?;
    if let Some(align) = opts.align_flips {
        let flips_raw = read_bounded_file(&align.flips_log)?;
        let planes_raw = read_bounded_file(&align.planes_ndjson)?;
        let feedback_raw = read_bounded_file(&align.feedback_json)?;
        let flips = parse_flips(&flips_raw);
        let records = parse_plane_observations_ndjson(&planes_raw)?;
        let feedback = parse_feedback_pairs(&feedback_raw)?;
        let summary = join_flips(&records, &feedback, &flips, align.hz);
        println!("{}", format_flip_alignment_json(&summary));
        return Ok(());
    }
    let mut raw_docs = Vec::new();
    if opts.files.is_empty() {
        let mut buf = Vec::new();
        io::stdin()
            .take((MAX_INPUT_BYTES + 1) as u64)
            .read_to_end(&mut buf)?;
        if buf.len() > MAX_INPUT_BYTES {
            return Err(Box::new(ReportError::new("stdin input exceeds 16 MiB limit")));
        }
        raw_docs.push(String::from_utf8(buf)?);
    } else {
        for path in &opts.files {
            raw_docs.push(read_bounded_file(path)?);
        }
    }
    let refs: Vec<&str> = raw_docs.iter().map(String::as_str).collect();
    let summary = parse_and_summarize(&refs, opts.config)?;
    println!("{}", render_markdown(&summary, opts.lang));
    Ok(())
}

fn read_bounded_file(path: &PathBuf) -> Result<String, Box<dyn Error>> {
    let file = File::open(path)?;
    let mut buf = Vec::new();
    file.take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_INPUT_BYTES {
        return Err(Box::new(ReportError::new(format!(
            "file exceeds 16 MiB limit: {}",
            path.display()
        ))));
    }
    Ok(String::from_utf8(buf)?)
}

#[derive(Debug, PartialEq)]
struct AlignFlipsCli {
    flips_log: PathBuf,
    planes_ndjson: PathBuf,
    feedback_json: PathBuf,
    hz: u32,
}

#[derive(Debug, PartialEq)]
struct CliOptions {
    lang: ReportLanguage,
    config: RankConfig,
    files: Vec<PathBuf>,
    align_flips: Option<AlignFlipsCli>,
}

impl CliOptions {
    fn parse(args: &[impl AsRef<OsStr>]) -> Result<Self, ReportError> {
        let mut lang = ReportLanguage::Bilingual;
        let mut config = RankConfig::default();
        let mut files = Vec::new();
        let mut align_flips: Option<AlignFlipsCli> = None;
        let mut hz: u32 = 120;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.as_ref().to_str() {
                Some("--zh") => lang = ReportLanguage::ZhCn,
                Some("--en") => lang = ReportLanguage::En,
                Some("--bilingual") => lang = ReportLanguage::Bilingual,
                Some("--strict-power") => config.require_verified_power = true,
                Some("--hz") => {
                    let raw = iter
                        .next()
                        .and_then(|v| v.as_ref().to_str())
                        .ok_or_else(|| ReportError::new("--hz requires a positive integer"))?;
                    let parsed: u32 = raw
                        .parse()
                        .map_err(|_| ReportError::new("invalid --hz value"))?;
                    if parsed == 0 || parsed > 480 {
                        return Err(ReportError::new("--hz must be between 1 and 480"));
                    }
                    hz = parsed;
                    if let Some(a) = align_flips.as_mut() {
                        a.hz = hz;
                    }
                }
                Some("--align-flips") => {
                    let flips_log = iter
                        .next()
                        .ok_or_else(|| ReportError::new("--align-flips requires <flips.log> <planes.ndjson> <feedback.json>"))?;
                    let planes_ndjson = iter
                        .next()
                        .ok_or_else(|| ReportError::new("--align-flips requires <flips.log> <planes.ndjson> <feedback.json>"))?;
                    let feedback_json = iter
                        .next()
                        .ok_or_else(|| ReportError::new("--align-flips requires <flips.log> <planes.ndjson> <feedback.json>"))?;
                    align_flips = Some(AlignFlipsCli {
                        flips_log: PathBuf::from(flips_log.as_ref()),
                        planes_ndjson: PathBuf::from(planes_ndjson.as_ref()),
                        feedback_json: PathBuf::from(feedback_json.as_ref()),
                        hz,
                    });
                }
                Some("--margin-ms") => {
                    let raw = iter
                        .next()
                        .and_then(|v| v.as_ref().to_str())
                        .ok_or_else(|| ReportError::new("--margin-ms requires a number"))?;
                    let parsed: f64 = raw
                        .parse()
                        .map_err(|_| ReportError::new("invalid --margin-ms number"))?;
                    if !parsed.is_finite() || parsed < 0.0 {
                        return Err(ReportError::new("--margin-ms must be finite and >= 0"));
                    }
                    config.timing_margin_ms = parsed;
                }
                Some(flag) if flag.starts_with("--") => {
                    return Err(ReportError::new(format!("unknown option: {flag}")));
                }
                _ => files.push(PathBuf::from(arg.as_ref())),
            }
        }
        Ok(Self {
            lang,
            config,
            files,
            align_flips,
        })
    }
}

// ============================================================================
// Ingestion & Normalization
// ============================================================================

#[derive(Debug, Clone)]
struct RawRecord {
    compositor: String,
    variant: String,
    renderer: Option<String>,
    compositor_version: Option<String>,
    scope: Scope,
    path: PresentationPath,
    pre_rotated: bool,
    effect_profile: Option<String>,
    runs: u32,
    fatal_failure: bool,
    software_fallback: bool,
    atomic_or_timeout_fault: bool,
    declared_features: Option<BTreeMap<String, bool>>,
    games: Option<BTreeMap<String, bool>>,
    protocol_flags: Option<BTreeSet<char>>,
    verified_direct_scanout: bool,
    menu_recovery_ok: bool,
    output_hz: Option<u32>,
    fps: Option<u32>,
    submitted: u64,
    presented: u64,
    discarded: u64,
    timed_out: u64,
    missed_slots: u64,
    zero_copy: u64,
    long_intervals: u64,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_interval_ms: Option<f64>,
    submit_p95_ms: Option<f64>,
    submit_p99_ms: Option<f64>,
    input_to_photon_ms: Option<f64>,
    menu_open_ms: Option<f64>,
    teardown_ms: Option<f64>,
    scanout_recovery_ms: Option<f64>,
    ready_ui_ms: Option<f64>,
    power_w: Option<f64>,
    j_per_frame: Option<f64>,
    energy_j: Option<f64>,
    energy_seconds: Option<f64>,
    power_verified: bool,
    cpu_pct: Option<f64>,
    pss_mib: Option<f64>,
    warnings: Vec<String>,
}

fn ingest_document(
    doc: &json::Json,
    source: usize,
    out: &mut Vec<RawRecord>,
    failures: &mut Vec<FailedRun>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    if let Some(arr) = doc.as_array() {
        for item in arr {
            ingest_document(item, source, out, failures, warnings)?;
        }
        return Ok(());
    }
    let obj = doc
        .as_object()
        .ok_or_else(|| ReportError::new("expected JSON object or array"))?;

    if obj.contains_key("groups") && obj.contains_key("failures") {
        ingest_compare_summary(obj, source, out, failures, warnings)?;
    } else if obj.contains_key("cases") && obj.contains_key("failed_runs") {
        ingest_ranking_report(obj, source, out, warnings)?;
    } else if obj.contains_key("runs") {
        ingest_panel_archive(obj, source, out, failures, warnings)?;
    } else if obj.contains_key("scanout") && obj.contains_key("report") {
        ingest_scanout_trial(obj, out)?;
    } else if obj.contains_key("demo_60Hz")
        || obj.contains_key("paced_60Hz")
        || obj.contains_key("matched_rotation_120Hz")
        || obj.contains_key("lab_smoke")
    {
        ingest_virtual_matrix_archive(obj, out, warnings)?;
    } else if obj.contains_key("name") && (obj.contains_key("ready_ui_ms") || obj.contains_key("rot"))
    {
        ingest_matrix_row(obj, None, out)?;
    } else {
        return Err(ReportError::new(
            "unrecognized JSON format: expected odin3-compositor-compare, odin3-scanout-test, panel archive, or virtual matrix",
        ));
    }
    Ok(())
}

fn ingest_raw_input(
    raw: &str,
    source: usize,
    out: &mut Vec<RawRecord>,
    failures: &mut Vec<FailedRun>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    match json::parse(raw) {
        Ok(doc) => ingest_document(&doc, source, out, failures, warnings),
        Err(single_err) => {
            let rows = parse_ndjson_rows(raw).map_err(|nd_err| {
                ReportError::new(format!(
                    "invalid JSON ({single_err}); invalid NDJSON ({nd_err})"
                ))
            })?;
            ingest_ndjson_rows(&rows, source, out, failures, warnings)
        }
    }
}

fn parse_ndjson_rows(raw: &str) -> Result<Vec<json::Json>, ReportError> {
    if raw.len() > MAX_INPUT_BYTES {
        return Err(ReportError::new("JSON input exceeds maximum size"));
    }
    let mut rows = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match json::parse(trimmed) {
            Ok(value) => rows.push(value),
            Err(err) => {
                return Err(ReportError::new(format!("line {}: {err}", idx + 1)));
            }
        }
    }
    if rows.is_empty() {
        return Err(ReportError::new("empty NDJSON input"));
    }
    Ok(rows)
}

fn ingest_ndjson_rows(
    rows: &[json::Json],
    source: usize,
    out: &mut Vec<RawRecord>,
    failures: &mut Vec<FailedRun>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    let first_obj = rows.first().and_then(json::Json::as_object);
    let last_obj = rows.last().and_then(json::Json::as_object);
    let wrapped = rows.len() >= 2
        && first_obj
            .and_then(|o| o.get("start"))
            .and_then(json::Json::as_bool)
            == Some(true)
        && last_obj
            .and_then(|o| o.get("end"))
            .and_then(json::Json::as_bool)
            == Some(true);
    let body: &[json::Json] = if wrapped {
        if let (Some(a), Some(b)) = (
            first_obj.and_then(|o| o.get("brightness")),
            last_obj.and_then(|o| o.get("brightness")),
        ) {
            let differs = match (a.as_f64(), b.as_f64()) {
                (Some(x), Some(y)) => x != y,
                _ => a != b,
            };
            if differs {
                warnings.push(format!(
                    "source {source}: NDJSON start/end brightness differs; restoration not confirmed"
                ));
            }
        }
        &rows[1..rows.len() - 1]
    } else {
        rows
    };

    for row in body {
        let obj = row
            .as_object()
            .ok_or_else(|| ReportError::new("NDJSON row must be a JSON object"))?;
        if let Some(trial) = obj.get("trial") {
            ingest_document(trial, source, out, failures, warnings)?;
        } else if obj.contains_key("error") && obj.contains_key("opt") {
            let compositor = obj
                .get("opt")
                .and_then(json::Json::as_str)
                .map(|s| s.split_whitespace().next().unwrap_or("unknown"))
                .unwrap_or("unknown")
                .to_owned();
            let exit_code = obj
                .get("error")
                .and_then(json::Json::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            failures.push(FailedRun {
                source,
                compositor,
                exit_code,
                reason: "NDJSON log recorded failed run".to_owned(),
            });
        } else {
            ingest_document(row, source, out, failures, warnings)?;
        }
    }
    Ok(())
}

fn ingest_compare_summary(
    obj: &BTreeMap<String, json::Json>,
    source: usize,
    out: &mut Vec<RawRecord>,
    failures: &mut Vec<FailedRun>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    if let Some(arr) = obj.get("warnings").and_then(json::Json::as_array) {
        for w in arr {
            if let Some(s) = w.as_str() {
                warnings.push(s.to_owned());
            }
        }
    }
    if let Some(arr) = obj.get("failures").and_then(json::Json::as_array) {
        for f in arr {
            if let Some(fo) = f.as_object() {
                let comp = fo
                    .get("compositor")
                    .and_then(json::Json::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                let src = fo
                    .get("source")
                    .and_then(json::Json::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(source);
                let code = fo
                    .get("exit_code")
                    .and_then(json::Json::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                failures.push(FailedRun {
                    source: src,
                    compositor: comp,
                    exit_code: code,
                    reason: "compare summary failure".to_owned(),
                });
            }
        }
    }
    let groups = obj
        .get("groups")
        .and_then(json::Json::as_array)
        .ok_or_else(|| ReportError::new("compare summary missing groups array"))?;
    for g in groups {
        let go = g
            .as_object()
            .ok_or_else(|| ReportError::new("group entry must be an object"))?;
        let cond = go
            .get("conditions")
            .and_then(json::Json::as_object)
            .ok_or_else(|| ReportError::new("group missing conditions"))?;
        let scope = parse_scope(cond.get("scope").and_then(json::Json::as_str))?;
        let workload = cond
            .get("workload")
            .and_then(json::Json::as_str)
            .unwrap_or("guide");
        let output_hz = opt_u32(cond.get("output_hz"));
        let fps = opt_u32(cond.get("fps")).or(output_hz);
        let wl_transform = opt_u32(cond.get("wl_transform")).unwrap_or(0);
        let pre_rotated = wl_transform != 0;
        let cond_effect = extract_effect_profile_from_map(cond);

        let rows = go
            .get("rows")
            .and_then(json::Json::as_array)
            .ok_or_else(|| ReportError::new("group missing rows"))?;
        for r in rows {
            let ro = r
                .as_object()
                .ok_or_else(|| ReportError::new("row must be an object"))?;
            let compositor = req_str(ro, "compositor")?.to_owned();
            let variant = normalize_variant(
                ro.get("variant")
                    .and_then(json::Json::as_str)
                    .unwrap_or("stock"),
            );
            let renderer = infer_renderer(&compositor, ro.get("renderer").and_then(json::Json::as_str));
            let compositor_version = ro
                .get("compositor_version")
                .and_then(json::Json::as_str)
                .map(str::to_owned);
            let runs = opt_u32(ro.get("runs")).unwrap_or(1).max(1);
            let mut row_warnings = extract_string_vec(ro.get("warnings"));

            let selection = ro.get("selection").and_then(json::Json::as_object);
            let effect_profile = extract_effect_profile(ro, selection).or_else(|| cond_effect.clone());
            let framegen = is_framegen_active(ro, selection, effect_profile.as_deref());
            let (declared_features, games, input_to_photon_ms) = extract_selection_evidence(ro, selection);
            let (power_w, j_per_frame, energy_j, energy_seconds, power_verified) =
                extract_power(ro, selection);

            let software_fallback = renderer.as_deref() == Some("software")
                || renderer.as_deref() == Some("llvmpipe")
                || ro.get("software").and_then(json::Json::as_bool) == Some(true)
                || row_warnings.iter().any(|w| w.contains("软件渲染"));

            if workload == "demo" {
                let native_runs = opt_u32(ro.get("native_runs")).unwrap_or(0);
                let ready_ui_ms = ro.get("ready_ui_ms").and_then(json::Json::as_f64);
                let proto_flags = extract_protocol_flags(ro.get("flags"));
                let fatal = native_runs == 0 || ready_ui_ms.is_none();
                let path = if framegen {
                    PresentationPath::Framegen
                } else {
                    PresentationPath::NativeWindow
                };
                out.push(RawRecord {
                    compositor,
                    variant,
                    renderer,
                    compositor_version,
                    scope,
                    path,
                    pre_rotated,
                    effect_profile,
                    runs,
                    fatal_failure: fatal,
                    software_fallback,
                    atomic_or_timeout_fault: false,
                    declared_features,
                    games,
                    protocol_flags: proto_flags,
                    verified_direct_scanout: false,
                    menu_recovery_ok: false,
                    output_hz,
                    fps,
                    submitted: 0,
                    presented: 0,
                    discarded: 0,
                    timed_out: 0,
                    missed_slots: 0,
                    zero_copy: 0,
                    long_intervals: 0,
                    p50_ms: None,
                    p95_ms: None,
                    p99_ms: None,
                    max_interval_ms: None,
                    submit_p95_ms: None,
                    submit_p99_ms: None,
                    input_to_photon_ms,
                    menu_open_ms: None,
                    teardown_ms: None,
                    scanout_recovery_ms: None,
                    ready_ui_ms,
                    power_w,
                    j_per_frame,
                    energy_j,
                    energy_seconds,
                    power_verified,
                    cpu_pct: ro.get("cpu").and_then(json::Json::as_f64),
                    pss_mib: ro.get("pss_mib").and_then(json::Json::as_f64),
                    warnings: row_warnings,
                });
                continue;
            }

            let submitted = ro.get("submitted").and_then(json::Json::as_u64).unwrap_or(0);
            let presented = ro.get("presented").and_then(json::Json::as_u64).unwrap_or(0);
            let discarded = ro.get("discarded").and_then(json::Json::as_u64).unwrap_or(0);
            let timed_out = ro.get("timed_out").and_then(json::Json::as_u64).unwrap_or(0);
            let missed_slots = ro.get("missed_slots").and_then(json::Json::as_u64).unwrap_or(0);
            let zero_copy = ro.get("zero_copy").and_then(json::Json::as_u64).unwrap_or(0);

            let phases = ro.get("phases").and_then(json::Json::as_object);
            let pacing = ro.get("pacing").and_then(json::Json::as_object);
            let phase_stats = summarize_phases(phases, pacing);

            let recovered_ok = opt_u32(ro.get("recovered_runs")).map_or(true, |v| v == runs);
            let full_phase = phases
                .and_then(|p| p.get("full"))
                .and_then(json::Json::as_object);
            let resumed_phase = phases
                .and_then(|p| p.get("resumed"))
                .and_then(json::Json::as_object);
            let has_menu = phases.is_some_and(|p| p.contains_key("menu"));
            let has_resumed = phases.is_some_and(|p| p.contains_key("resumed"));
            let requires_recovery = has_menu || has_resumed;
            let full_verified = full_phase.is_some_and(|p| compare_phase_verified_direct(p, runs));
            let resumed_verified =
                resumed_phase.is_some_and(|p| compare_phase_verified_direct(p, runs));

            let atomic_fault = timed_out > 0
                || row_warnings.iter().any(|w| w.contains("原子提交失败"))
                || ro
                    .get("atomic_failures")
                    .and_then(json::Json::as_u64)
                    .unwrap_or(0)
                    > 0;
            let fatal = presented == 0
                || ro.get("failed").and_then(json::Json::as_bool) == Some(true)
                || row_warnings.iter().any(|w| w.contains("探针未成功"));

            let verified_direct_scanout = scope == Scope::Panel
                && matches!(cond.get("trace").and_then(json::Json::as_str), Some("on" | "partial"))
                && !fatal
                && !software_fallback
                && !atomic_fault
                && !framegen
                && zero_copy > 0
                && full_verified
                && (!requires_recovery || (resumed_verified && recovered_ok));

            let menu_recovery_ok = if requires_recovery {
                if verified_direct_scanout {
                    resumed_verified && recovered_ok
                } else {
                    !fatal && timed_out == 0 && phase_stats.resumed_presented > 0
                }
            } else {
                !fatal && timed_out == 0
            };

            if scope == Scope::Virtual && zero_copy > 0 {
                row_warnings.push(
                    "virtual zero_copy flag observed; not counted as physical direct scanout"
                        .to_owned(),
                );
            }

            let path = if framegen {
                PresentationPath::Framegen
            } else if verified_direct_scanout {
                PresentationPath::VerifiedDirectScanout
            } else {
                PresentationPath::GpuComposite
            };

            let scanout_recovery_ms = ro
                .get("paced_zero_after_close_ms")
                .and_then(json::Json::as_f64)
                .or_else(|| {
                    ro.get("sustained_zero_after_close_ms")
                        .and_then(json::Json::as_f64)
                })
                .or_else(|| {
                    ro.get("first_zero_after_close_ms")
                        .and_then(json::Json::as_f64)
                });

            out.push(RawRecord {
                compositor,
                variant,
                renderer,
                compositor_version,
                scope,
                path,
                pre_rotated,
                effect_profile,
                runs,
                fatal_failure: fatal,
                software_fallback,
                atomic_or_timeout_fault: atomic_fault,
                declared_features,
                games,
                protocol_flags: None,
                verified_direct_scanout,
                menu_recovery_ok,
                output_hz,
                fps,
                submitted,
                presented,
                discarded,
                timed_out,
                missed_slots,
                zero_copy,
                long_intervals: phase_stats.long_intervals,
                p50_ms: phase_stats.p50_ms,
                p95_ms: phase_stats.p95_ms,
                p99_ms: phase_stats.p99_ms,
                max_interval_ms: phase_stats.max_interval_ms,
                submit_p95_ms: phase_stats.submit_p95_ms,
                submit_p99_ms: phase_stats.submit_p99_ms,
                input_to_photon_ms,
                menu_open_ms: ro.get("opening_ms").and_then(json::Json::as_f64),
                teardown_ms: ro.get("teardown_ms").and_then(json::Json::as_f64),
                scanout_recovery_ms,
                ready_ui_ms: None,
                power_w,
                j_per_frame,
                energy_j,
                energy_seconds,
                power_verified,
                cpu_pct: ro.get("cpu").and_then(json::Json::as_f64),
                pss_mib: ro.get("pss_mib").and_then(json::Json::as_f64),
                warnings: row_warnings,
            });
        }
    }
    Ok(())
}

fn ingest_ranking_report(
    obj: &BTreeMap<String, json::Json>,
    source: usize,
    out: &mut Vec<RawRecord>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    let failed_runs = obj
        .get("failed_runs")
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    if failed_runs > 0 {
        warnings.push(format!(
            "source {source} ranking report notes {failed_runs} failed run(s)"
        ));
    }
    let cases = obj
        .get("cases")
        .and_then(json::Json::as_array)
        .ok_or_else(|| ReportError::new("ranking report missing cases array"))?;
    for c in cases {
        let co = c
            .as_object()
            .ok_or_else(|| ReportError::new("ranking case must be an object"))?;
        let scope = parse_scope(co.get("scope").and_then(json::Json::as_str))?;
        let output_hz = opt_u32(co.get("output_hz"));
        let wl_transform = opt_u32(co.get("wl_transform")).unwrap_or(0);
        let paired_rounds = opt_u32(co.get("paired_rounds")).unwrap_or(1).max(1);
        let status = co.get("status").and_then(json::Json::as_str).unwrap_or("unknown");
        let choice = co.get("choice").and_then(json::Json::as_str);
        let case_gaps = extract_string_vec(co.get("gaps"));
        let cands = co
            .get("candidates")
            .and_then(json::Json::as_array)
            .ok_or_else(|| ReportError::new("ranking case missing candidates"))?;
        let features_verified = co.get("features_verified").and_then(json::Json::as_bool);
        let required_games = obj
            .get("required_games")
            .and_then(json::Json::as_u64)
            .unwrap_or(0) as u16;
        let games_verified = co
            .get("games_verified")
            .and_then(json::Json::as_u64)
            .unwrap_or(0) as u16;

        for arm in cands {
            let arm_str = arm
                .as_str()
                .ok_or_else(|| ReportError::new("ranking candidate must be a string"))?;
            let (comp, var) = match arm_str.split_once('.') {
                Some((a, b)) => (a.to_owned(), normalize_variant(b)),
                None => (arm_str.to_owned(), "stock".to_owned()),
            };
            let renderer = infer_renderer(&comp, None);
            let mut declared = BTreeMap::new();
            for feat in STANDARD_FEATURES {
                let passed = match features_verified {
                    Some(true) => true,
                    Some(false) => !case_gaps.iter().any(|g| g == feat),
                    None => false,
                };
                declared.insert(feat.to_owned(), passed);
            }
            let mut game_map = BTreeMap::new();
            for i in 0..required_games {
                game_map.insert(format!("game-{}", i + 1), i < games_verified);
            }
            // Ranking status describes an untraced comparison. Preserve its
            // recovery result but do not reconstruct missing flip evidence.
            let menu_recovery_ok = scope == Scope::Panel
                && !case_gaps.iter().any(|g| g == "physical_path" || g == "per_game_scanout")
                && matches!(status, "timing" | "energy" | "energy_missing" | "margin_unknown");
            let mut warn = vec![format!("ingested from ranking summary (status={status})")];
            if choice == Some(arm_str) {
                warn.push("selected as conditional block leader in ranking report".to_owned());
            }
            out.push(RawRecord {
                compositor: comp,
                variant: var,
                renderer,
                compositor_version: None,
                scope,
                path: PresentationPath::GpuComposite,
                pre_rotated: wl_transform != 0,
                effect_profile: None,
                runs: paired_rounds,
                fatal_failure: false,
                software_fallback: false,
                atomic_or_timeout_fault: false,
                declared_features: if features_verified.is_some() {
                    Some(declared)
                } else {
                    None
                },
                games: if required_games > 0 {
                    Some(game_map)
                } else {
                    None
                },
                protocol_flags: None,
                verified_direct_scanout: false,
                menu_recovery_ok,
                output_hz,
                fps: output_hz,
                submitted: 0,
                presented: 0,
                discarded: 0,
                timed_out: 0,
                missed_slots: 0,
                zero_copy: 0,
                long_intervals: 0,
                p50_ms: None,
                p95_ms: None,
                p99_ms: None,
                max_interval_ms: None,
                submit_p95_ms: None,
                submit_p99_ms: None,
                input_to_photon_ms: None,
                menu_open_ms: None,
                teardown_ms: None,
                scanout_recovery_ms: None,
                ready_ui_ms: None,
                power_w: None,
                j_per_frame: None,
                energy_j: None,
                energy_seconds: None,
                power_verified: false,
                cpu_pct: None,
                pss_mib: None,
                warnings: warn,
            });
        }
    }
    Ok(())
}

fn ingest_panel_archive(
    obj: &BTreeMap<String, json::Json>,
    source: usize,
    out: &mut Vec<RawRecord>,
    failures: &mut Vec<FailedRun>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    if obj.get("brightness_restored").and_then(json::Json::as_bool) != Some(true) {
        warnings.push(format!(
            "source {source}: brightness restoration not confirmed"
        ));
    }
    let scope = parse_scope(
        obj.get("scope")
            .and_then(json::Json::as_str)
            .or(Some("panel")),
    )?;
    let doc_comparison = obj.get("comparison").and_then(json::Json::as_object);
    let runs = obj
        .get("runs")
        .and_then(json::Json::as_array)
        .ok_or_else(|| ReportError::new("panel archive missing runs array"))?;

    for r in runs {
        let ro = r
            .as_object()
            .ok_or_else(|| ReportError::new("panel run must be an object"))?;
        if let Some(code) = ro.get("exit_code").and_then(json::Json::as_u64) {
            let comp = ro
                .get("compositor")
                .and_then(json::Json::as_str)
                .unwrap_or("unknown")
                .to_owned();
            failures.push(FailedRun {
                source,
                compositor: comp,
                exit_code: u32::try_from(code).ok(),
                reason: "panel run exited with non-zero status".to_owned(),
            });
            continue;
        }
        let compositor = req_str(ro, "compositor")?.to_owned();
        let variant = normalize_variant(
            ro.get("variant")
                .and_then(json::Json::as_str)
                .unwrap_or("stock"),
        );
        let run_cmp = ro.get("comparison").and_then(json::Json::as_object);
        let explicit_renderer = ro
            .get("renderer")
            .and_then(json::Json::as_str)
            .or_else(|| run_cmp.and_then(|c| c.get("renderer")).and_then(json::Json::as_str))
            .or_else(|| {
                doc_comparison
                    .and_then(|c| c.get("renderer"))
                    .and_then(json::Json::as_str)
            });
        let renderer = infer_renderer(&compositor, explicit_renderer);
        let compositor_version = ro
            .get("compositor_version")
            .and_then(json::Json::as_str)
            .map(str::to_owned);
        let output_hz = opt_u32(ro.get("output_hz"));
        let fps = opt_u32(ro.get("fps"))
            .or_else(|| opt_u32(ro.get("hz")))
            .or_else(|| run_cmp.and_then(|c| opt_u32(c.get("fps"))))
            .or_else(|| doc_comparison.and_then(|c| opt_u32(c.get("fps"))))
            .or(output_hz);
        let wl_transform = opt_u32(ro.get("wl_transform")).unwrap_or(0);
        let pre_rotated = ro
            .get("pre_rotated")
            .and_then(json::Json::as_bool)
            .unwrap_or(wl_transform != 0);

        let totals = ro
            .get("totals")
            .and_then(json::Json::as_object)
            .ok_or_else(|| ReportError::new("panel run missing totals"))?;
        let submitted = totals.get("submitted").and_then(json::Json::as_u64).unwrap_or(0);
        let presented = totals.get("presented").and_then(json::Json::as_u64).unwrap_or(0);
        let discarded = totals.get("discarded").and_then(json::Json::as_u64).unwrap_or(0);
        let timed_out = totals.get("timed_out").and_then(json::Json::as_u64).unwrap_or(0);
        let missed_slots = totals
            .get("missed_slots")
            .and_then(json::Json::as_u64)
            .unwrap_or(0);
        let zero_copy = totals.get("zero_copy").and_then(json::Json::as_u64).unwrap_or(0);

        let atomic_failures = ro
            .get("atomic_failures")
            .and_then(json::Json::as_u64)
            .unwrap_or(0);
        let software_fallback = renderer.as_deref() == Some("software")
            || renderer.as_deref() == Some("llvmpipe")
            || ro
                .get("software")
                .and_then(json::Json::as_u64)
                .unwrap_or(0)
                > 0
            || ro.get("software").and_then(json::Json::as_bool) == Some(true);
        let status_bad = ro
            .get("status")
            .and_then(json::Json::as_str)
            .is_some_and(|s| s != "ok");
        let fatal = status_bad || presented == 0;
        let atomic_fault = atomic_failures > 0 || timed_out > 0;

        let selection = ro.get("selection").and_then(json::Json::as_object);
        let effect_profile = extract_effect_profile(ro, selection);
        let framegen = is_framegen_active(ro, selection, effect_profile.as_deref());
        let (declared_features, games, input_to_photon_ms) = extract_selection_evidence(ro, selection);
        let (power_w, j_per_frame, energy_j, energy_seconds, power_verified) =
            extract_power(ro, selection);

        let phases = ro.get("phases").and_then(json::Json::as_object);
        let pacing = ro.get("pacing").and_then(json::Json::as_object);
        let phase_stats = summarize_phases(phases, pacing);

        let full_verified = phases
            .and_then(|p| p.get("full"))
            .and_then(json::Json::as_object)
            .is_some_and(phase_is_verified_direct);
        let resumed_verified = phases
            .and_then(|p| p.get("resumed"))
            .and_then(json::Json::as_object)
            .is_some_and(phase_is_verified_direct);
        let has_menu = phases.is_some_and(|p| p.contains_key("menu"));
        let has_resumed = phases.is_some_and(|p| p.contains_key("resumed"));
        let requires_recovery = has_menu || has_resumed;

        let verified_direct_scanout = scope == Scope::Panel
            && !fatal
            && !software_fallback
            && !atomic_fault
            && !framegen
            && full_verified
            && (!requires_recovery || resumed_verified);

        let menu_recovery_ok = if requires_recovery {
            if verified_direct_scanout {
                resumed_verified
            } else {
                !fatal && timed_out == 0 && phase_stats.resumed_presented > 0
            }
        } else {
            !fatal && timed_out == 0
        };

        let path = if framegen {
            PresentationPath::Framegen
        } else if verified_direct_scanout {
            PresentationPath::VerifiedDirectScanout
        } else {
            PresentationPath::GpuComposite
        };

        let mut row_warnings = Vec::new();
        let pss_mib = parse_three_point_pss_mib(ro.get("pss_kib"), &mut row_warnings);
        if pre_rotated && verified_direct_scanout {
            row_warnings.push(
                "client pre-rotated buffer path; does not prove ordinary landscape hardware rotation"
                    .to_owned(),
            );
        }

        let scanout_recovery_ms = ro
            .get("paced_zero_after_close_ms")
            .and_then(json::Json::as_f64)
            .or_else(|| {
                ro.get("sustained_zero_after_close_ms")
                    .and_then(json::Json::as_f64)
            })
            .or_else(|| {
                ro.get("first_zero_after_close_ms")
                    .and_then(json::Json::as_f64)
            });

        out.push(RawRecord {
            compositor,
            variant,
            renderer,
            compositor_version,
            scope,
            path,
            pre_rotated,
            effect_profile,
            runs: 1,
            fatal_failure: fatal,
            software_fallback,
            atomic_or_timeout_fault: atomic_fault,
            declared_features,
            games,
            protocol_flags: None,
            verified_direct_scanout,
            menu_recovery_ok,
            output_hz,
            fps,
            submitted,
            presented,
            discarded,
            timed_out,
            missed_slots,
            zero_copy,
            long_intervals: phase_stats.long_intervals,
            p50_ms: phase_stats.p50_ms,
            p95_ms: phase_stats.p95_ms,
            p99_ms: phase_stats.p99_ms,
            max_interval_ms: phase_stats.max_interval_ms,
            submit_p95_ms: phase_stats.submit_p95_ms,
            submit_p99_ms: phase_stats.submit_p99_ms,
            input_to_photon_ms,
            menu_open_ms: ro.get("opening_ms").and_then(json::Json::as_f64),
            teardown_ms: ro.get("teardown_ms").and_then(json::Json::as_f64),
            scanout_recovery_ms,
            ready_ui_ms: None,
            power_w,
            j_per_frame,
            energy_j,
            energy_seconds,
            power_verified,
            cpu_pct: ro.get("cpu_one_core_pct").and_then(json::Json::as_f64),
            pss_mib,
            warnings: row_warnings,
        });
    }
    Ok(())
}

fn ingest_scanout_trial(
    obj: &BTreeMap<String, json::Json>,
    out: &mut Vec<RawRecord>,
) -> Result<(), ReportError> {
    let scope = parse_scope(obj.get("scope").and_then(json::Json::as_str))?;
    let scanout = obj
        .get("scanout")
        .and_then(json::Json::as_object)
        .ok_or_else(|| ReportError::new("scanout trial missing scanout object"))?;
    let scanout_scope = parse_scope(scanout.get("scope").and_then(json::Json::as_str))?;
    if scanout_scope != scope {
        return Err(ReportError::new(
            "scanout trial scope conflicts with scanout.scope",
        ));
    }
    let physical = match scanout.get("physical") {
        Some(json::Json::Null) | None => {
            if scope == Scope::Panel {
                return Err(ReportError::new(
                    "panel scanout trial must include physical evidence object",
                ));
            }
            None
        }
        Some(v) => {
            if scope == Scope::Virtual {
                return Err(ReportError::new(
                    "virtual scanout trial cannot claim physical scanout evidence",
                ));
            }
            Some(
                v.as_object()
                    .ok_or_else(|| ReportError::new("scanout.physical must be an object"))?,
            )
        }
    };

    let report = obj
        .get("report")
        .and_then(json::Json::as_object)
        .ok_or_else(|| ReportError::new("scanout trial missing report object"))?;
    let compositor = req_str(obj, "name")?.to_owned();
    let variant = normalize_variant(
        obj.get("lab")
            .and_then(json::Json::as_str)
            .unwrap_or("stock"),
    );
    let cmp = obj.get("comparison").and_then(json::Json::as_object);
    let explicit_renderer = obj
        .get("renderer")
        .and_then(json::Json::as_str)
        .or_else(|| cmp.and_then(|c| c.get("renderer")).and_then(json::Json::as_str));
    let renderer = infer_renderer(&compositor, explicit_renderer);
    let compositor_version = obj
        .get("compositor_version")
        .and_then(json::Json::as_str)
        .or_else(|| {
            cmp.and_then(|c| c.get("compositor_version"))
                .and_then(json::Json::as_str)
        })
        .map(str::to_owned);

    let output_hz = opt_u32(obj.get("output_hz")).or_else(|| opt_u32(report.get("hz")));
    let fps = opt_u32(report.get("hz")).or(output_hz);
    let wl_transform = opt_u32(report.get("wl_transform")).unwrap_or(0);
    let pre_rotated = obj
        .get("pre_rotate")
        .and_then(json::Json::as_bool)
        .unwrap_or(wl_transform != 0);

    let measured = report
        .get("measured")
        .and_then(json::Json::as_object)
        .ok_or_else(|| ReportError::new("scanout report missing measured totals"))?;
    let submitted = measured.get("submitted").and_then(json::Json::as_u64).unwrap_or(0);
    let presented = measured.get("presented").and_then(json::Json::as_u64).unwrap_or(0);
    let discarded = measured.get("discarded").and_then(json::Json::as_u64).unwrap_or(0);
    let timed_out = measured.get("timed_out").and_then(json::Json::as_u64).unwrap_or(0);
    let missed_slots = measured
        .get("missed_slots")
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    let zero_copy = measured.get("zero_copy").and_then(json::Json::as_u64).unwrap_or(0);

    let log_counts = obj.get("log_counts").and_then(json::Json::as_object);
    let atomic_failures = log_counts
        .and_then(|l| l.get("atomic commit failed"))
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    let llvmpipe_hits = log_counts
        .and_then(|l| l.get("llvmpipe"))
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    let software_fallback = llvmpipe_hits > 0
        || renderer.as_deref() == Some("software")
        || renderer.as_deref() == Some("llvmpipe");
    let fatal = presented == 0;
    let atomic_fault = atomic_failures > 0 || timed_out > 0;

    let selection = obj
        .get("selection")
        .or_else(|| report.get("selection"))
        .and_then(json::Json::as_object);
    let effect_profile = extract_effect_profile(obj, selection)
        .or_else(|| extract_effect_profile(report, None));
    let framegen = is_framegen_active(obj, selection, effect_profile.as_deref())
        || is_framegen_active(report, None, None);
    let (declared_features, games, input_to_photon_ms) = extract_selection_evidence(obj, selection);
    let (power_w, j_per_frame, energy_j, energy_seconds, power_verified) =
        extract_power(obj, selection);

    let phases = report.get("phases").and_then(json::Json::as_object);
    let pacing = report.get("pacing").and_then(json::Json::as_object);
    let phase_stats = summarize_phases(phases, pacing);

    let xwayland = obj.get("xwayland_per_frame").map(|ev| {
        verify_xwayland_frames(ev).and_then(|proof| {
            let hz = if proof.refresh_mhz < 100_000 { 60 } else { 120 };
            let xcb = ev.as_object().and_then(|o| xwl_u64(o, "schema")) == Some(2);
            if matches!(compositor.as_str(), "sway" | "sway-vk")
                && scope == Scope::Panel
                && proof.frames == presented
                && submitted == presented
                && (if xcb { zero_copy == 0 } else { zero_copy == presented })
                && discarded == 0
                && timed_out == 0
                && output_hz == Some(hz)
                && fps == Some(hz)
                && phases.is_none()
            {
                if xcb {
                    // X11 Present FLIP proves a client-to-Xwayland flip, not ownership
                    // of the native compositor's eventual scanout buffer.
                    Err("xcb-kms-timing-aligned; native buffer ownership unproven")
                } else {
                    Ok(proof)
                }
            } else {
                Err("report-scope-or-totals")
            }
        })
    });
    let full_verified = match &xwayland {
        Some(proof) => proof.is_ok(),
        None => physical
            .and_then(|p| p.get("full"))
            .and_then(json::Json::as_object)
            .is_some_and(|ev| {
                physical_evidence_verified(
                    ev,
                    phases.and_then(|ps| ps.get("full")).and_then(json::Json::as_object),
                )
            }),
    };
    let resumed_verified = physical
        .and_then(|p| p.get("resumed"))
        .and_then(json::Json::as_object)
        .is_some_and(|ev| {
            physical_evidence_verified(
                ev,
                phases
                    .and_then(|ps| ps.get("resumed"))
                    .and_then(json::Json::as_object),
            )
        });
    let has_menu = phases.is_some_and(|p| p.contains_key("menu"));
    let has_resumed = phases.is_some_and(|p| p.contains_key("resumed"));
    let requires_recovery = has_menu || has_resumed;

    let verified_direct_scanout = scope == Scope::Panel
        && !fatal
        && !software_fallback
        && !atomic_fault
        && !framegen
        && full_verified
        && (!requires_recovery || resumed_verified);

    let menu_recovery_ok = if requires_recovery {
        if verified_direct_scanout {
            resumed_verified
        } else {
            !fatal && timed_out == 0 && phase_stats.resumed_presented > 0
        }
    } else {
        !fatal && timed_out == 0
    };

    let path = if framegen {
        PresentationPath::Framegen
    } else if verified_direct_scanout {
        PresentationPath::VerifiedDirectScanout
    } else {
        PresentationPath::GpuComposite
    };

    let mut row_warnings = Vec::new();
    if let Some(Err(reason)) = xwayland {
        row_warnings.push(format!("Xwayland per-frame scanout not verified: {reason}"));
    }
    let (cpu_pct, pss_mib) = extract_scanout_resources(obj, &mut row_warnings);
    if scope == Scope::Virtual && zero_copy > 0 {
        row_warnings.push(
            "virtual zero_copy flag observed; not counted as physical direct scanout".to_owned(),
        );
    }
    if pre_rotated && verified_direct_scanout {
        row_warnings.push(
            "client pre-rotated buffer path; does not prove ordinary landscape hardware rotation"
                .to_owned(),
        );
    }

    let scanout_recovery_ms = report
        .get("paced_zero_after_close_ms")
        .and_then(json::Json::as_f64)
        .or_else(|| {
            report
                .get("sustained_zero_after_close_ms")
                .and_then(json::Json::as_f64)
        })
        .or_else(|| {
            report
                .get("first_zero_after_close_ms")
                .and_then(json::Json::as_f64)
        });

    out.push(RawRecord {
        compositor,
        variant,
        renderer,
        compositor_version,
        scope,
        path,
        pre_rotated,
        effect_profile,
        runs: 1,
        fatal_failure: fatal,
        software_fallback,
        atomic_or_timeout_fault: atomic_fault,
        declared_features,
        games,
        protocol_flags: None,
        verified_direct_scanout,
        menu_recovery_ok,
        output_hz,
        fps,
        submitted,
        presented,
        discarded,
        timed_out,
        missed_slots,
        zero_copy,
        long_intervals: phase_stats.long_intervals,
        p50_ms: phase_stats.p50_ms,
        p95_ms: phase_stats.p95_ms,
        p99_ms: phase_stats.p99_ms,
        max_interval_ms: phase_stats.max_interval_ms,
        submit_p95_ms: phase_stats.submit_p95_ms,
        submit_p99_ms: phase_stats.submit_p99_ms,
        input_to_photon_ms,
        menu_open_ms: report.get("opening_ms").and_then(json::Json::as_f64),
        teardown_ms: report.get("teardown_ms").and_then(json::Json::as_f64),
        scanout_recovery_ms,
        ready_ui_ms: None,
        power_w,
        j_per_frame,
        energy_j,
        energy_seconds,
        power_verified,
        cpu_pct,
        pss_mib,
        warnings: row_warnings,
    });
    Ok(())
}

fn ingest_virtual_matrix_archive(
    obj: &BTreeMap<String, json::Json>,
    out: &mut Vec<RawRecord>,
    warnings: &mut Vec<String>,
) -> Result<(), ReportError> {
    if obj.contains_key("existing_gamescope_session_only") {
        warnings.push(
            "existing Gamescope snapshot has no matched workload timing and was excluded"
                .to_owned(),
        );
    }
    for key in ["demo_60Hz", "paced_60Hz"] {
        if let Some(batches) = obj.get(key).and_then(json::Json::as_array) {
            for batch in batches {
                if let Some(rows) = batch.as_array() {
                    for row in rows {
                        let ro = row
                            .as_object()
                            .ok_or_else(|| ReportError::new("matrix row must be an object"))?;
                        ingest_matrix_row(ro, Some(key), out)?;
                    }
                }
            }
        }
    }
    for key in ["matched_rotation_120Hz", "lab_smoke"] {
        if let Some(rows) = obj.get(key).and_then(json::Json::as_array) {
            for row in rows {
                let ro = row
                    .as_object()
                    .ok_or_else(|| ReportError::new("matrix row must be an object"))?;
                ingest_matrix_row(ro, Some(key), out)?;
            }
        }
    }
    Ok(())
}

fn ingest_matrix_row(
    ro: &BTreeMap<String, json::Json>,
    archive: Option<&str>,
    out: &mut Vec<RawRecord>,
) -> Result<(), ReportError> {
    let compositor = req_str(ro, "name")?.to_owned();
    let variant = normalize_variant(
        ro.get("lab")
            .and_then(json::Json::as_str)
            .unwrap_or("stock"),
    );
    let extra = ro.get("comparison").and_then(json::Json::as_object);
    let explicit_renderer = ro
        .get("renderer")
        .and_then(json::Json::as_str)
        .or_else(|| extra.and_then(|c| c.get("renderer")).and_then(json::Json::as_str));
    let renderer = infer_renderer(&compositor, explicit_renderer);
    let compositor_version = ro
        .get("compositor_version")
        .and_then(json::Json::as_str)
        .map(str::to_owned);
    let software_fallback = renderer.as_deref() == Some("software")
        || renderer.as_deref() == Some("llvmpipe")
        || ro.get("software").and_then(json::Json::as_bool) == Some(true);
    let gpu_ok = ro.get("gpu").and_then(json::Json::as_bool) == Some(true);
    let unexpected_empty = ro
        .get("unexpected")
        .and_then(json::Json::as_array)
        .is_some_and(|a| a.is_empty());

    let selection = ro.get("selection").and_then(json::Json::as_object);
    let effect_profile = extract_effect_profile(ro, selection);
    let framegen = is_framegen_active(ro, selection, effect_profile.as_deref());
    let (declared_features, games, input_to_photon_ms) = extract_selection_evidence(ro, selection);
    let (power_w, j_per_frame, energy_j, energy_seconds, power_verified) =
        extract_power(ro, selection);

    if ro.contains_key("ready_ui_ms") {
        let ready_ui_ms = ro.get("ready_ui_ms").and_then(json::Json::as_f64);
        let native_ok = ["native", "dma", "app_gpu", "stopped"]
            .iter()
            .all(|k| ro.get(*k).and_then(json::Json::as_bool) == Some(true))
            && gpu_ok
            && unexpected_empty
            && ready_ui_ms.is_some()
            && ro.get("status").and_then(json::Json::as_str).unwrap_or("ok") == "ok";
        let output_hz = opt_u32(ro.get("output_hz"))
            .or_else(|| opt_u32(ro.get("hz")))
            .or(if archive == Some("demo_60Hz") {
                Some(60)
            } else {
                None
            });
        let pss_mib = ro
            .get("pss_kib")
            .and_then(json::Json::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|kib| kib / 1024.0);
        let proto_flags = extract_protocol_flags(ro.get("flags"));
        let path = if framegen {
            PresentationPath::Framegen
        } else {
            PresentationPath::NativeWindow
        };
        out.push(RawRecord {
            compositor,
            variant,
            renderer,
            compositor_version,
            scope: Scope::Virtual,
            path,
            pre_rotated: false,
            effect_profile,
            runs: 1,
            fatal_failure: !native_ok,
            software_fallback,
            atomic_or_timeout_fault: false,
            declared_features,
            games,
            protocol_flags: proto_flags,
            verified_direct_scanout: false,
            menu_recovery_ok: false,
            output_hz,
            fps: output_hz,
            submitted: 0,
            presented: 0,
            discarded: 0,
            timed_out: 0,
            missed_slots: 0,
            zero_copy: 0,
            long_intervals: 0,
            p50_ms: None,
            p95_ms: None,
            p99_ms: None,
            max_interval_ms: None,
            submit_p95_ms: None,
            submit_p99_ms: None,
            input_to_photon_ms,
            menu_open_ms: None,
            teardown_ms: None,
            scanout_recovery_ms: None,
            ready_ui_ms,
            power_w,
            j_per_frame,
            energy_j,
            energy_seconds,
            power_verified,
            cpu_pct: None,
            pss_mib,
            warnings: Vec::new(),
        });
        return Ok(());
    }

    let status_ok = ro.get("status").and_then(json::Json::as_str).unwrap_or("ok") == "ok";
    let hz = opt_u32(ro.get("hz"));
    let wl_transform = opt_u32(ro.get("wl_transform")).unwrap_or(0);
    let submitted = ro.get("submitted").and_then(json::Json::as_u64).unwrap_or(0);
    let presented = ro.get("presented").and_then(json::Json::as_u64).unwrap_or(0);
    let discarded = ro.get("discarded").and_then(json::Json::as_u64).unwrap_or(0);
    let timed_out = ro.get("timed_out").and_then(json::Json::as_u64).unwrap_or(0);
    let missed_slots = ro.get("missed_slots").and_then(json::Json::as_u64).unwrap_or(0);
    let zero_copy = ro.get("zero_copy").and_then(json::Json::as_u64).unwrap_or(0);
    let long_intervals = ro.get("long").and_then(json::Json::as_u64).unwrap_or(0);
    let interval = parse_triplet(ro.get("interval"));
    let submit = parse_triplet(ro.get("submit_to_present"));
    let pss_mib = ro
        .get("pss")
        .and_then(json::Json::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|kib| kib / 1024.0);
    let cpu_pct = ro.get("cpu").and_then(json::Json::as_f64);
    let fatal = !status_ok || !gpu_ok || !unexpected_empty || presented == 0;
    let path = if framegen {
        PresentationPath::Framegen
    } else {
        PresentationPath::GpuComposite
    };

    out.push(RawRecord {
        compositor,
        variant,
        renderer,
        compositor_version,
        scope: Scope::Virtual,
        path,
        pre_rotated: wl_transform != 0,
        effect_profile,
        runs: 1,
        fatal_failure: fatal,
        software_fallback,
        atomic_or_timeout_fault: timed_out > 0,
        declared_features,
        games,
        protocol_flags: None,
        verified_direct_scanout: false,
        menu_recovery_ok: !fatal && timed_out == 0,
        output_hz: hz,
        fps: hz,
        submitted,
        presented,
        discarded,
        timed_out,
        missed_slots,
        zero_copy,
        long_intervals,
        p50_ms: interval[0],
        p95_ms: interval[1],
        p99_ms: interval[2],
        max_interval_ms: None,
        submit_p95_ms: submit[1],
        submit_p99_ms: submit[2],
        input_to_photon_ms,
        menu_open_ms: None,
        teardown_ms: None,
        scanout_recovery_ms: None,
        ready_ui_ms: None,
        power_w,
        j_per_frame,
        energy_j,
        energy_seconds,
        power_verified,
        cpu_pct,
        pss_mib,
        warnings: Vec::new(),
    });
    Ok(())
}

// ============================================================================
// Aggregation
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct AggregateKey {
    compositor: String,
    variant: String,
    renderer: Option<String>,
    scope: Scope,
    path: PresentationPath,
    output_hz: Option<u32>,
    pre_rotated: bool,
    effect_profile: Option<String>,
}

fn aggregate_records(records: Vec<RawRecord>) -> Vec<CandidateSummary> {
    let mut grouped: BTreeMap<AggregateKey, Vec<RawRecord>> = BTreeMap::new();
    for rec in records {
        let key = AggregateKey {
            compositor: rec.compositor.clone(),
            variant: rec.variant.clone(),
            renderer: rec.renderer.clone(),
            scope: rec.scope,
            path: rec.path,
            output_hz: rec.output_hz,
            pre_rotated: rec.pre_rotated,
            effect_profile: rec.effect_profile.clone(),
        };
        grouped.entry(key).or_default().push(rec);
    }

    let mut out = Vec::with_capacity(grouped.len());
    for (key, list) in grouped {
        let runs: u32 = list
            .iter()
            .fold(0u32, |acc, r| acc.saturating_add(r.runs));
        let compositor_version = list
            .iter()
            .find_map(|r| r.compositor_version.clone());
        let fatal_failure = list.iter().any(|r| r.fatal_failure);
        let software_fallback = list.iter().any(|r| r.software_fallback);
        let atomic_or_timeout_fault = list.iter().any(|r| r.atomic_or_timeout_fault);
        let verified_direct_scanout = list.iter().all(|r| r.verified_direct_scanout);
        let menu_recovery_ok = list.iter().all(|r| r.menu_recovery_ok);

        let (declared_passed, declared_total, mut gaps) = merge_declared_features(&list);
        let (games_verified, games_total) = merge_games(&list);
        if games_total > 0 && games_verified < games_total {
            gaps.push(FunctionalGap::MissingPerGameScanout);
        }
        let (protocols_present, protocols_expected, missing_protos) = merge_protocols(&list);
        if !missing_protos.is_empty() {
            gaps.push(FunctionalGap::MissingProtocols(missing_protos));
        }

        if fatal_failure {
            gaps.push(FunctionalGap::FatalFailure);
        }
        if software_fallback {
            gaps.push(FunctionalGap::SoftwareFallback);
        }
        if atomic_or_timeout_fault {
            gaps.push(FunctionalGap::AtomicOrTimeoutFault);
        }
        if key.scope == Scope::Virtual {
            gaps.push(FunctionalGap::VirtualOnly);
        } else if key.path != PresentationPath::VerifiedDirectScanout
            && key.path != PresentationPath::NativeWindow
        {
            gaps.push(FunctionalGap::UnverifiedDirectScanout);
        }
        if !menu_recovery_ok && key.path != PresentationPath::NativeWindow {
            gaps.push(FunctionalGap::UnverifiedMenuRecovery);
        }
        gaps.sort();
        gaps.dedup();

        let timing = TimingMetrics {
            output_hz: key.output_hz,
            fps: list.iter().find_map(|r| r.fps),
            submitted: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.submitted)),
            presented: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.presented)),
            discarded: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.discarded)),
            timed_out: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.timed_out)),
            missed_slots: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.missed_slots)),
            zero_copy: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.zero_copy)),
            long_intervals: list
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.long_intervals)),
            frametime_p50_ms: median_opt(list.iter().filter_map(|r| r.p50_ms)),
            frametime_p95_ms: median_opt(list.iter().filter_map(|r| r.p95_ms)),
            frametime_p99_ms: median_opt(list.iter().filter_map(|r| r.p99_ms)),
            max_interval_ms: max_opt(list.iter().filter_map(|r| r.max_interval_ms)),
            submit_to_present_p95_ms: median_opt(list.iter().filter_map(|r| r.submit_p95_ms)),
            submit_to_present_p99_ms: median_opt(list.iter().filter_map(|r| r.submit_p99_ms)),
            input_to_photon_ms: median_opt(list.iter().filter_map(|r| r.input_to_photon_ms)),
            menu_open_ms: median_opt(list.iter().filter_map(|r| r.menu_open_ms)),
            teardown_ms: median_opt(list.iter().filter_map(|r| r.teardown_ms)),
            scanout_recovery_ms: median_opt(list.iter().filter_map(|r| r.scanout_recovery_ms)),
            ready_ui_ms: median_opt(list.iter().filter_map(|r| r.ready_ui_ms)),
        };

        let power_count = list.iter().filter(|r| r.power_w.is_some()).count();
        let verified_whole_system =
            power_count == list.len() && power_count > 0 && list.iter().all(|r| r.power_verified);
        let power = PowerMetrics {
            average_w: median_opt(list.iter().filter_map(|r| r.power_w)),
            joules_per_frame: median_opt(list.iter().filter_map(|r| r.j_per_frame)),
            energy_j: median_opt(list.iter().filter_map(|r| r.energy_j)),
            window_seconds: median_opt(list.iter().filter_map(|r| r.energy_seconds)),
            verified_whole_system,
        };

        let resources = ResourceMetrics {
            cpu_one_core_pct: median_opt(list.iter().filter_map(|r| r.cpu_pct)),
            pss_mib: median_opt(list.iter().filter_map(|r| r.pss_mib)),
        };

        let mut warnings = Vec::new();
        for r in &list {
            warnings.extend(r.warnings.iter().cloned());
        }
        if power.average_w.is_some() && !power.verified_whole_system {
            warnings.push("power reading is unverified (not a matched whole-system steady window)".to_owned());
        }
        dedup_strings(&mut warnings);

        let id = format!("{}.{}", key.compositor, key.variant);
        let compositor_kind = CompositorKind::from_name(&key.compositor);

        out.push(CandidateSummary {
            id,
            compositor: key.compositor,
            compositor_kind,
            variant: key.variant,
            renderer: key.renderer,
            compositor_version,
            scope: key.scope,
            path: key.path,
            pre_rotated: key.pre_rotated,
            effect_profile: key.effect_profile,
            runs,
            functional: FunctionalCompleteness {
                fatal_failure,
                software_fallback,
                atomic_or_timeout_fault,
                declared_features_passed: declared_passed,
                declared_features_total: declared_total,
                games_verified,
                games_total,
                protocols_present,
                protocols_expected,
                verified_direct_scanout,
                menu_recovery_ok,
                gaps,
            },
            timing,
            power,
            resources,
            warnings,
        });
    }
    out
}

fn merge_declared_features(list: &[RawRecord]) -> (u8, u8, Vec<FunctionalGap>) {
    let any_declared = list.iter().any(|r| r.declared_features.is_some());
    if !any_declared {
        return (0, 0, Vec::new());
    }
    let mut keys: BTreeSet<String> = STANDARD_FEATURES.iter().map(|s| (*s).to_owned()).collect();
    for r in list {
        if let Some(map) = &r.declared_features {
            for k in map.keys() {
                keys.insert(k.clone());
            }
        }
    }
    let mut passed: u8 = 0;
    let mut gaps = Vec::new();
    for k in &keys {
        let ok_all = list.iter().all(|r| {
            r.declared_features
                .as_ref()
                .and_then(|m| m.get(k))
                .copied()
                .unwrap_or(false)
        });
        if ok_all {
            passed = passed.saturating_add(1);
        } else {
            gaps.push(FunctionalGap::MissingFeature(k.clone()));
        }
    }
    let total = u8::try_from(keys.len()).unwrap_or(u8::MAX);
    (passed, total, gaps)
}

fn merge_games(list: &[RawRecord]) -> (u16, u16) {
    let mut all_games: BTreeSet<String> = BTreeSet::new();
    for r in list {
        if let Some(map) = &r.games {
            for k in map.keys() {
                all_games.insert(k.clone());
            }
        }
    }
    if all_games.is_empty() {
        return (0, 0);
    }
    let mut verified: u16 = 0;
    for g in &all_games {
        let ok = list.iter().all(|r| {
            r.games
                .as_ref()
                .and_then(|m| m.get(g))
                .copied()
                .unwrap_or(false)
        });
        if ok {
            verified = verified.saturating_add(1);
        }
    }
    (verified, u16::try_from(all_games.len()).unwrap_or(u16::MAX))
}

fn merge_protocols(list: &[RawRecord]) -> (u8, u8, String) {
    let mut sets = list.iter().filter_map(|r| r.protocol_flags.as_ref());
    let Some(first) = sets.next() else {
        return (0, 0, String::new());
    };
    let mut common = first.clone();
    for s in sets {
        common.retain(|c| s.contains(c));
    }
    let mut present: u8 = 0;
    let mut missing = String::new();
    for flag in REQUIRED_PROTOCOL_FLAGS {
        if common.contains(&flag) {
            present += 1;
        } else {
            missing.push(flag);
        }
    }
    (present, REQUIRED_PROTOCOL_FLAGS.len() as u8, missing)
}

// ============================================================================
// Strict 3-Tier Ranking:
//   (1) Functional Completeness > (2) P95/P99 Frametime & Latency > (3) Power
// ============================================================================

/// Wrapper enabling total ordering for optional finite floats (smaller is better; `Some` beats `None`).
/// Non-finite values are normalized to `None` so NaN/Inf can never leak into ranking.
#[derive(Debug, Clone, Copy)]
struct AscOptF64(Option<f64>);

impl AscOptF64 {
    fn sanitized(self) -> Option<f64> {
        self.0.filter(|v| v.is_finite())
    }
}

impl PartialEq for AscOptF64 {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for AscOptF64 {}

impl PartialOrd for AscOptF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AscOptF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.sanitized(), other.sanitized()) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    }
}

fn exact_timing_key(
    c: &CandidateSummary,
    use_physical_latency: bool,
) -> (
    bool,
    u64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
    AscOptF64,
) {
    (
        !c.timing.has_any_timing(),
        c.timing.stutter_and_loss_count(),
        AscOptF64(c.timing.frametime_p99_ms),
        AscOptF64(c.timing.frametime_p95_ms),
        AscOptF64(c.timing.effective_latency(use_physical_latency)),
        AscOptF64(c.timing.submit_to_present_p99_ms),
        AscOptF64(c.timing.max_interval_ms),
        AscOptF64(c.timing.frametime_p50_ms),
        AscOptF64(c.timing.scanout_recovery_ms),
        AscOptF64(c.timing.menu_open_ms),
        AscOptF64(c.timing.teardown_ms),
    )
}

fn power_key(c: &CandidateSummary, config: RankConfig) -> (AscOptF64, AscOptF64) {
    (
        AscOptF64(c.power.effective_power_w(config.require_verified_power)),
        AscOptF64(c.power.effective_j_per_frame(config.require_verified_power)),
    )
}

fn resource_key(c: &CandidateSummary) -> (AscOptF64, AscOptF64) {
    (
        AscOptF64(c.resources.pss_mib),
        AscOptF64(c.resources.cpu_one_core_pct),
    )
}

fn rank_candidates(candidates: Vec<CandidateSummary>, config: RankConfig) -> Vec<RankedCandidate> {
    if candidates.is_empty() {
        return Vec::new();
    }

    // Partition by exact Tier-1 key (descending: higher completeness first).
    let mut tier1_groups: BTreeMap<std::cmp::Reverse<(bool, bool, bool, u16, u16, bool, bool)>, Vec<CandidateSummary>> =
        BTreeMap::new();
    for c in candidates {
        tier1_groups
            .entry(std::cmp::Reverse(c.functional.tier1_key()))
            .or_default()
            .push(c);
    }

    let mut ordered: Vec<(CandidateSummary, bool, bool)> = Vec::new();
    for (_tier1, mut group) in tier1_groups {
        let use_physical_latency = group.iter().all(|c| c.timing.input_to_photon_ms.is_some());

        // Compute best-in-class Tier-2 anchors for the parity band.
        // Precomputing `in_band` before sorting guarantees a 100% strict total order.
        let min_stutter = group
            .iter()
            .filter(|c| c.timing.has_any_timing())
            .map(|c| c.timing.stutter_and_loss_count())
            .min();
        let min_p95 = group
            .iter()
            .filter_map(|c| c.timing.frametime_p95_ms.filter(|v| v.is_finite()))
            .min_by(f64::total_cmp);
        let min_p99 = group
            .iter()
            .filter_map(|c| c.timing.frametime_p99_ms.filter(|v| v.is_finite()))
            .min_by(f64::total_cmp);
        let min_lat = group
            .iter()
            .filter_map(|c| c.timing.effective_latency(use_physical_latency))
            .min_by(f64::total_cmp);

        let margin = config.timing_margin_ms;
        let mut tagged: Vec<(CandidateSummary, bool)> = group
            .drain(..)
            .map(|c| {
                let in_band = if !c.timing.has_any_timing() {
                    false
                } else {
                    let stutter_ok = min_stutter
                        .is_some_and(|m| c.timing.stutter_and_loss_count() == m);
                    let p95_ok = match (c.timing.frametime_p95_ms, min_p95) {
                        (Some(v), Some(m)) if v.is_finite() => v <= m + margin,
                        (None, None) => true,
                        _ => false,
                    };
                    let p99_ok = match (c.timing.frametime_p99_ms, min_p99) {
                        (Some(v), Some(m)) if v.is_finite() => v <= m + margin,
                        (None, None) => true,
                        _ => false,
                    };
                    let lat_ok = match (c.timing.effective_latency(use_physical_latency), min_lat) {
                        (Some(v), Some(m)) if v.is_finite() => v <= m + margin,
                        (None, None) => true,
                        _ => false,
                    };
                    stutter_ok && p95_ok && p99_ok && lat_ok
                };
                (c, in_band)
            })
            .collect();

        tagged.sort_by(|(a, a_band), (b, b_band)| {
            // Candidates inside the best-in-class timing parity band always beat those outside.
            b_band
                .cmp(a_band)
                .then_with(|| {
                    if *a_band && *b_band && margin > 0.0 {
                        // Tier 2 parity -> Tier 3 Power Draw decides!
                        power_key(a, config)
                            .cmp(&power_key(b, config))
                            .then_with(|| {
                                exact_timing_key(a, use_physical_latency)
                                    .cmp(&exact_timing_key(b, use_physical_latency))
                            })
                    } else {
                        // Outside parity band (or margin == 0) -> Strict Tier 2 then Tier 3!
                        exact_timing_key(a, use_physical_latency)
                            .cmp(&exact_timing_key(b, use_physical_latency))
                            .then_with(|| power_key(a, config).cmp(&power_key(b, config)))
                    }
                })
                .then_with(|| resource_key(a).cmp(&resource_key(b)))
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.path.cmp(&b.path))
        });

        for (c, in_band) in tagged {
            ordered.push((c, in_band, use_physical_latency));
        }
    }

    let len = ordered.len();
    let mut ranked = Vec::with_capacity(len);
    for idx in 0..len {
        let decided_by = if len == 1 {
            DecisionTier::SingleCandidate
        } else {
            let neighbor = if idx + 1 < len { idx + 1 } else { idx - 1 };
            classify_decision_tier(
                &ordered[idx].0,
                ordered[idx].1,
                &ordered[neighbor].0,
                ordered[neighbor].1,
                ordered[idx].2 && ordered[neighbor].2,
                config,
            )
        };
        ranked.push(RankedCandidate {
            rank: idx + 1,
            in_timing_parity_band: ordered[idx].1,
            decided_by,
            candidate: ordered[idx].0.clone(),
        });
    }
    ranked
}

fn classify_decision_tier(
    a: &CandidateSummary,
    a_band: bool,
    b: &CandidateSummary,
    b_band: bool,
    use_physical_latency: bool,
    config: RankConfig,
) -> DecisionTier {
    if a.functional.tier1_key() != b.functional.tier1_key() {
        return DecisionTier::Functional;
    }
    if a_band && b_band && config.timing_margin_ms > 0.0 {
        if power_key(a, config) != power_key(b, config) {
            return DecisionTier::PowerDraw;
        }
        if exact_timing_key(a, use_physical_latency) != exact_timing_key(b, use_physical_latency) {
            return DecisionTier::FrametimeAndLatency;
        }
        return DecisionTier::ResourceOrTie;
    }
    if exact_timing_key(a, use_physical_latency) != exact_timing_key(b, use_physical_latency) {
        return DecisionTier::FrametimeAndLatency;
    }
    if power_key(a, config) != power_key(b, config) {
        return DecisionTier::PowerDraw;
    }
    DecisionTier::ResourceOrTie
}

fn build_head_to_head(overall: &[RankedCandidate], config: RankConfig) -> Option<HeadToHead> {
    let best_sway = overall
        .iter()
        .find(|r| r.candidate.compositor_kind == CompositorKind::Sway)?
        .candidate
        .clone();
    let best_kwin = overall
        .iter()
        .find(|r| r.candidate.compositor_kind == CompositorKind::KWin)?
        .candidate
        .clone();
    let pair = rank_candidates(vec![best_sway.clone(), best_kwin.clone()], config);
    let first = &pair[0];
    let second = &pair[1];
    let use_phys = first.candidate.timing.input_to_photon_ms.is_some()
        && second.candidate.timing.input_to_photon_ms.is_some();
    let decided_by = classify_decision_tier(
        &first.candidate,
        first.in_timing_parity_band,
        &second.candidate,
        second.in_timing_parity_band,
        use_phys,
        config,
    );
    let winner = if decided_by == DecisionTier::ResourceOrTie
        && resource_key(&first.candidate) == resource_key(&second.candidate)
    {
        None
    } else {
        Some(first.candidate.compositor_kind)
    };
    Some(HeadToHead {
        best_sway,
        best_kwin,
        winner,
        decided_by,
    })
}

fn add_methodology_warnings(
    candidates: &[CandidateSummary],
    failures: &[FailedRun],
    warnings: &mut Vec<String>,
) {
    if !failures.is_empty() {
        warnings.push(
            "failed runs are listed separately and excluded from ranking / 失败轮次单列且不参与评分"
                .to_owned(),
        );
    }
    let has_panel = candidates.iter().any(|c| c.scope == Scope::Panel);
    let has_virtual = candidates.iter().any(|c| c.scope == Scope::Virtual);
    if has_virtual && !has_panel {
        warnings.push(
            "virtual outputs only: cannot prove physical direct scanout or input-to-photon latency / 仅含虚拟屏数据，不能证明实体直出或输入至亮屏延迟"
                .to_owned(),
        );
    }
    if has_panel
        && !candidates
            .iter()
            .any(|c| c.scope == Scope::Panel && c.compositor_kind == CompositorKind::KWin)
    {
        warnings.push(
            "missing physical panel KWin baseline / 缺少 KWin 实体内屏基线".to_owned(),
        );
    }
    if candidates.iter().any(|c| c.path == PresentationPath::Framegen) {
        warnings.push(
            "framegen runs are isolated from native/composite/direct-scanout paths / 插帧路径已与原生/合成/直出严格分离"
                .to_owned(),
        );
    }
    let some_phys = candidates
        .iter()
        .any(|c| c.timing.input_to_photon_ms.is_some());
    let some_non_phys = candidates
        .iter()
        .any(|c| c.timing.input_to_photon_ms.is_none() && c.timing.submit_to_present_p95_ms.is_some());
    if some_phys && some_non_phys {
        warnings.push(
            "mixed physical input-to-photon and Wayland submit-to-present latency; compared on common metric only / 物理输入延迟与提交等待不可混比，已按同口径比较"
                .to_owned(),
        );
    }
    if candidates.iter().any(|c| {
        c.power
            .window_seconds
            .is_some_and(|secs| secs < 59.5 && c.power.energy_j.is_some())
    }) {
        warnings.push(
            "power window shorter than ~60 s; avoid treating short-window energy as steady-state draw / 功耗采样窗口不足 60 秒，不宜作为稳态功耗结论"
                .to_owned(),
        );
    }
}

// ============================================================================
// Concise Chinese / English / Bilingual Markdown Renderer
// ============================================================================

/// Render a concise Chinese, English, or Bilingual Markdown comparison report.
pub(crate) fn render_markdown(summary: &AbReportSummary, lang: ReportLanguage) -> String {
    let mut lines: Vec<String> = Vec::new();
    match lang {
        ReportLanguage::ZhCn => {
            lines.push("# Odin 3 Wayland 合成器 A/B 对照摘要（Sway vs KWin）".to_owned());
            lines.push(String::new());
            lines.push(format!(
                "排序优先级：(1) 功能完整性 > (2) P95/P99 帧时间与延迟（容差 {} ms）> (3) 整机功耗。",
                fmt_num(summary.config.timing_margin_ms)
            ));
        }
        ReportLanguage::En => {
            lines.push("# Odin 3 Wayland Compositor A/B Summary (Sway vs KWin)".to_owned());
            lines.push(String::new());
            lines.push(format!(
                "Ranking priority: (1) Functional completeness > (2) P95/P99 frametime & latency (margin {} ms) > (3) Power draw.",
                fmt_num(summary.config.timing_margin_ms)
            ));
        }
        ReportLanguage::Bilingual => {
            lines.push(
                "# Odin 3 Wayland 合成器 A/B 对照摘要 / Compositor A/B Summary (Sway vs KWin)"
                    .to_owned(),
            );
            lines.push(String::new());
            lines.push(format!(
                "排序优先级 / Priority: (1) 功能完整 / Functional > (2) P95/P99 帧时间与延迟 / Frametime & Latency (±{} ms) > (3) 功耗 / Power.",
                fmt_num(summary.config.timing_margin_ms)
            ));
        }
    }

    // Path separation summary line
    lines.push(match lang {
        ReportLanguage::ZhCn => format!(
            "路径分离：直出已验证 {} · GPU 合成或未确认 {} · 原生窗口 {} · 插帧 {} · 失败 {}。",
            summary.buckets.verified_direct_scanout.len(),
            summary.buckets.gpu_composite.len(),
            summary.buckets.native_window.len(),
            summary.buckets.framegen.len(),
            summary.failures.len()
        ),
        ReportLanguage::En => format!(
            "Path separation: Verified Scanout {} · GPU Composite or Unconfirmed {} · Native Window {} · Framegen {} · Failed {}.",
            summary.buckets.verified_direct_scanout.len(),
            summary.buckets.gpu_composite.len(),
            summary.buckets.native_window.len(),
            summary.buckets.framegen.len(),
            summary.failures.len()
        ),
        ReportLanguage::Bilingual => format!(
            "路径分离 / Paths: 直出已验证/Scanout {} · GPU合成或未确认/Composite or Unconfirmed {} · 原生窗口/Native {} · 插帧/Framegen {} · 失败/Failed {}.",
            summary.buckets.verified_direct_scanout.len(),
            summary.buckets.gpu_composite.len(),
            summary.buckets.native_window.len(),
            summary.buckets.framegen.len(),
            summary.failures.len()
        ),
    });

    let total_submitted: u64 = summary
        .overall
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.candidate.timing.submitted));
    let total_presented: u64 = summary
        .overall
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.candidate.timing.presented));
    let total_zero_copy: u64 = summary
        .overall
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.candidate.timing.zero_copy));
    if total_submitted > 0 {
        lines.push(match lang {
            ReportLanguage::ZhCn => format!(
                "累计帧数：呈现 {total_presented}/{total_submitted}（零拷贝标记 {total_zero_copy}）。"
            ),
            ReportLanguage::En => format!(
                "Total frames: presented {total_presented}/{total_submitted} (zero-copy flagged {total_zero_copy})."
            ),
            ReportLanguage::Bilingual => format!(
                "累计帧数 / Frames: {total_presented}/{total_submitted} (zero-copy {total_zero_copy})."
            ),
        });
    }

    if let Some(h2h) = &summary.sway_vs_kwin {
        lines.push(format_head_to_head(h2h, lang));
    }

    if !summary.overall.is_empty() {
        lines.push(String::new());
        render_table(&mut lines, &summary.overall, lang);
    }

    // Path-separated sub-summaries when multiple paths exist
    let populated_buckets = [
        (
            PresentationPath::VerifiedDirectScanout,
            &summary.buckets.verified_direct_scanout,
        ),
        (PresentationPath::GpuComposite, &summary.buckets.gpu_composite),
        (PresentationPath::NativeWindow, &summary.buckets.native_window),
        (PresentationPath::Framegen, &summary.buckets.framegen),
    ];
    let active_paths = populated_buckets.iter().filter(|(_, v)| !v.is_empty()).count();
    if active_paths > 1 {
        for (path, rows) in populated_buckets {
            if rows.is_empty() {
                continue;
            }
            lines.push(String::new());
            lines.push(format!("## {}", fmt_path_heading(path, lang)));
            lines.push(String::new());
            render_table(&mut lines, rows, lang);
        }
    }

    if !summary.failures.is_empty() {
        lines.push(String::new());
        lines.push(match lang {
            ReportLanguage::ZhCn => "### 失败轮次（未计分）".to_owned(),
            ReportLanguage::En => "### Failed Runs (Unranked)".to_owned(),
            ReportLanguage::Bilingual => "### 失败轮次 / Failed Runs (Unranked)".to_owned(),
        });
        for f in &summary.failures {
            let code = f
                .exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "—".to_owned());
            lines.push(match lang {
                ReportLanguage::ZhCn => {
                    format!("- 批次 {} · {}：退出码 {}（{}）", f.source, f.compositor, code, f.reason)
                }
                ReportLanguage::En => {
                    format!("- Source {} · {}: exit {} ({})", f.source, f.compositor, code, f.reason)
                }
                ReportLanguage::Bilingual => format!(
                    "- 批次/Src {} · {}: exit={} ({})",
                    f.source, f.compositor, code, f.reason
                ),
            });
        }
    }

    let has_candidate_warnings = summary
        .overall
        .iter()
        .any(|r| !r.candidate.warnings.is_empty());
    if !summary.warnings.is_empty() || has_candidate_warnings {
        lines.push(String::new());
        lines.push(match lang {
            ReportLanguage::ZhCn => "### 说明与核验边界".to_owned(),
            ReportLanguage::En => "### Notes & Measurement Limits".to_owned(),
            ReportLanguage::Bilingual => "### 说明 / Notes".to_owned(),
        });
        for w in &summary.warnings {
            lines.push(format!("- {w}"));
        }
        for r in &summary.overall {
            if !r.candidate.warnings.is_empty() {
                let label = r.candidate.display_label();
                for w in &r.candidate.warnings {
                    lines.push(format!("- `{label}`: {w}"));
                }
            }
        }
    }

    lines.join("\n")
}

fn render_table(lines: &mut Vec<String>, rows: &[RankedCandidate], lang: ReportLanguage) {
    let header = match lang {
        ReportLanguage::ZhCn => {
            "| 排名 | 候选 | 环境 | 呈现路径 | 功能完整 | P95 / P99 (ms) | 延迟 (ms) | 功耗 | PSS | 判定 |"
        }
        ReportLanguage::En => {
            "| Rank | Candidate | Scope | Path | Functional | P95 / P99 (ms) | Latency (ms) | Power | PSS | Tier |"
        }
        ReportLanguage::Bilingual => {
            "| 排名/Rank | 候选/Candidate | 环境/Scope | 路径/Path | 功能/Func | P95 / P99 (ms) | 延迟/Lat (ms) | 功耗/Power | PSS | 依据/Tier |"
        }
    };
    lines.push(header.to_owned());
    lines.push("| ---: | --- | --- | --- | --- | ---: | ---: | ---: | ---: | --- |".to_owned());

    for r in rows {
        let c = &r.candidate;
        lines.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.rank,
            c.display_label(),
            fmt_scope(c.scope, lang),
            fmt_path(c.path, c.scope, c.pre_rotated, lang),
            fmt_functional(&c.functional, lang),
            fmt_frametime(&c.timing),
            fmt_latency(&c.timing, lang),
            fmt_power(&c.power),
            fmt_pss(&c.resources),
            fmt_tier(r.decided_by, lang),
        ));
    }
}

fn format_head_to_head(h2h: &HeadToHead, lang: ReportLanguage) -> String {
    let winner_str = match (h2h.winner, lang) {
        (Some(CompositorKind::Sway), ReportLanguage::ZhCn) => "Sway 领先",
        (Some(CompositorKind::KWin), ReportLanguage::ZhCn) => "KWin 领先",
        (_, ReportLanguage::ZhCn) => "双方并列",
        (Some(CompositorKind::Sway), ReportLanguage::En) => "Sway leads",
        (Some(CompositorKind::KWin), ReportLanguage::En) => "KWin leads",
        (_, ReportLanguage::En) => "Tie",
        (Some(CompositorKind::Sway), ReportLanguage::Bilingual) => "Sway 领先 / Sway leads",
        (Some(CompositorKind::KWin), ReportLanguage::Bilingual) => "KWin 领先 / KWin leads",
        (_, ReportLanguage::Bilingual) => "并列 / Tie",
    };
    let tier = fmt_tier(h2h.decided_by, lang);
    match lang {
        ReportLanguage::ZhCn => format!(
            "**Sway vs KWin 结论**：{}（依据：{}；最佳 Sway=`{}`，最佳 KWin=`{}`）。",
            winner_str,
            tier,
            h2h.best_sway.display_label(),
            h2h.best_kwin.display_label()
        ),
        ReportLanguage::En => format!(
            "**Sway vs KWin**: {} (decided by {}; best Sway=`{}`, best KWin=`{}`).",
            winner_str,
            tier,
            h2h.best_sway.display_label(),
            h2h.best_kwin.display_label()
        ),
        ReportLanguage::Bilingual => format!(
            "**Sway vs KWin**: {} ({} · Sway=`{}` vs KWin=`{}`).",
            winner_str,
            tier,
            h2h.best_sway.display_label(),
            h2h.best_kwin.display_label()
        ),
    }
}

fn fmt_scope(scope: Scope, lang: ReportLanguage) -> &'static str {
    match (scope, lang) {
        (Scope::Panel, ReportLanguage::ZhCn) => "实体内屏",
        (Scope::Virtual, ReportLanguage::ZhCn) => "虚拟屏",
        (Scope::Panel, ReportLanguage::En) => "Panel",
        (Scope::Virtual, ReportLanguage::En) => "Virtual",
        (Scope::Panel, ReportLanguage::Bilingual) => "内屏/Panel",
        (Scope::Virtual, ReportLanguage::Bilingual) => "虚拟/Virtual",
    }
}

fn fmt_path(path: PresentationPath, scope: Scope, pre_rotated: bool, lang: ReportLanguage) -> String {
    let base = match (path, lang) {
        (PresentationPath::GpuComposite, _) if scope == Scope::Panel => match lang {
            ReportLanguage::ZhCn => "直出未确认",
            ReportLanguage::En => "Scanout Unconfirmed",
            ReportLanguage::Bilingual => "直出未确认/Scanout Unconfirmed",
        },
        (PresentationPath::VerifiedDirectScanout, ReportLanguage::ZhCn) => "直出已验证",
        (PresentationPath::GpuComposite, ReportLanguage::ZhCn) => "GPU 合成",
        (PresentationPath::NativeWindow, ReportLanguage::ZhCn) => "原生窗口",
        (PresentationPath::Framegen, ReportLanguage::ZhCn) => "插帧",
        (PresentationPath::VerifiedDirectScanout, ReportLanguage::En) => "Verified Scanout",
        (PresentationPath::GpuComposite, ReportLanguage::En) => "GPU Composite",
        (PresentationPath::NativeWindow, ReportLanguage::En) => "Native Window",
        (PresentationPath::Framegen, ReportLanguage::En) => "Framegen",
        (PresentationPath::VerifiedDirectScanout, ReportLanguage::Bilingual) => {
            "直出已验证/Scanout"
        }
        (PresentationPath::GpuComposite, ReportLanguage::Bilingual) => "GPU合成/Composite",
        (PresentationPath::NativeWindow, ReportLanguage::Bilingual) => "原生窗口/Native",
        (PresentationPath::Framegen, ReportLanguage::Bilingual) => "插帧/Framegen",
    };
    if pre_rotated {
        match lang {
            ReportLanguage::ZhCn => format!("{base} (预旋转)"),
            ReportLanguage::En => format!("{base} (pre-rot)"),
            ReportLanguage::Bilingual => format!("{base} (预旋转/pre-rot)"),
        }
    } else {
        base.to_owned()
    }
}

fn fmt_path_heading(path: PresentationPath, lang: ReportLanguage) -> &'static str {
    match (path, lang) {
        (PresentationPath::VerifiedDirectScanout, ReportLanguage::ZhCn) => "已验证硬件直出",
        (PresentationPath::GpuComposite, ReportLanguage::ZhCn) => "GPU 合成或直出未确认",
        (PresentationPath::NativeWindow, ReportLanguage::ZhCn) => "原生窗口验证",
        (PresentationPath::Framegen, ReportLanguage::ZhCn) => "插帧路径（单列）",
        (PresentationPath::VerifiedDirectScanout, ReportLanguage::En) => "Verified Direct Scanout",
        (PresentationPath::GpuComposite, ReportLanguage::En) => "GPU Composite or Unconfirmed",
        (PresentationPath::NativeWindow, ReportLanguage::En) => "Native Window",
        (PresentationPath::Framegen, ReportLanguage::En) => "Framegen (Isolated)",
        (PresentationPath::VerifiedDirectScanout, ReportLanguage::Bilingual) => {
            "已验证硬件直出 / Verified Direct Scanout"
        }
        (PresentationPath::GpuComposite, ReportLanguage::Bilingual) => {
            "GPU 合成或直出未确认 / GPU Composite or Unconfirmed"
        }
        (PresentationPath::NativeWindow, ReportLanguage::Bilingual) => {
            "原生窗口 / Native Window"
        }
        (PresentationPath::Framegen, ReportLanguage::Bilingual) => "插帧 / Framegen",
    }
}

fn fmt_functional(f: &FunctionalCompleteness, lang: ReportLanguage) -> String {
    if f.fatal_failure {
        return match lang {
            ReportLanguage::ZhCn => "失败".to_owned(),
            ReportLanguage::En => "Failed".to_owned(),
            ReportLanguage::Bilingual => "失败/Failed".to_owned(),
        };
    }
    if f.software_fallback {
        return match lang {
            ReportLanguage::ZhCn => "软件回退".to_owned(),
            ReportLanguage::En => "SW Fallback".to_owned(),
            ReportLanguage::Bilingual => "软渲染/SW".to_owned(),
        };
    }
    if f.atomic_or_timeout_fault {
        return match lang {
            ReportLanguage::ZhCn => "提交/超时异常".to_owned(),
            ReportLanguage::En => "Atomic/Timeout Fault".to_owned(),
            ReportLanguage::Bilingual => "异常/Fault".to_owned(),
        };
    }
    let mut parts = Vec::new();
    if f.declared_features_total > 0 {
        parts.push(format!("{}/{}", f.declared_features_passed, f.declared_features_total));
    }
    if f.games_total > 0 {
        parts.push(format!("G:{}/{}", f.games_verified, f.games_total));
    }
    if f.protocols_expected > 0 {
        parts.push(format!("P:{}/{}", f.protocols_present, f.protocols_expected));
    }
    if f.verified_direct_scanout {
        parts.push(match lang {
            ReportLanguage::ZhCn => "直出✓".to_owned(),
            ReportLanguage::En => "Scanout✓".to_owned(),
            ReportLanguage::Bilingual => "直出/SO✓".to_owned(),
        });
    }
    if parts.is_empty() {
        return match lang {
            ReportLanguage::ZhCn => "基础通过".to_owned(),
            ReportLanguage::En => "Basic OK".to_owned(),
            ReportLanguage::Bilingual => "基础/OK".to_owned(),
        };
    }
    let missing_feats: Vec<&str> = f
        .gaps
        .iter()
        .filter_map(|g| match g {
            FunctionalGap::MissingFeature(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    if !missing_feats.is_empty() {
        parts.push(format!("-{}", missing_feats.join(",")));
    }
    for g in &f.gaps {
        if let FunctionalGap::MissingProtocols(protos) = g {
            if !protos.is_empty() {
                parts.push(format!("-proto:{protos}"));
            }
        }
    }
    parts.join(" ")
}

fn fmt_frametime(t: &TimingMetrics) -> String {
    let p95 = t.frametime_p95_ms.filter(|v| v.is_finite());
    let p99 = t.frametime_p99_ms.filter(|v| v.is_finite());
    if p95.is_none() && p99.is_none() {
        return "—".to_owned();
    }
    let p95_s = p95.map(fmt_num).unwrap_or_else(|| "—".to_owned());
    let p99_s = p99.map(fmt_num).unwrap_or_else(|| "—".to_owned());
    let mut s = format!("{p95_s} / {p99_s}");
    let drops = t.dropped_or_missed();
    if t.long_intervals > 0 || drops > 0 {
        s.push_str(&format!(" ({}L/{}D)", t.long_intervals, drops));
    }
    s
}

fn fmt_latency(t: &TimingMetrics, lang: ReportLanguage) -> String {
    if let Some(v) = t.input_to_photon_ms.filter(|v| v.is_finite()) {
        let tag = match lang {
            ReportLanguage::ZhCn => "实测",
            ReportLanguage::En => "phys",
            ReportLanguage::Bilingual => "实测/phys",
        };
        return format!("{} ({tag})", fmt_num(v));
    }
    if let Some(v) = t.submit_to_present_p95_ms.filter(|v| v.is_finite()) {
        let tag = match lang {
            ReportLanguage::ZhCn => "提交",
            ReportLanguage::En => "sub",
            ReportLanguage::Bilingual => "提交/sub",
        };
        return format!("{} ({tag})", fmt_num(v));
    }
    if let Some(v) = t.ready_ui_ms.filter(|v| v.is_finite()) {
        return format!("{} (UI)", fmt_num(v));
    }
    "—".to_owned()
}

fn fmt_power(p: &PowerMetrics) -> String {
    let w = p.average_w.filter(|v| v.is_finite());
    let jpf = p.joules_per_frame.filter(|v| v.is_finite());
    let fmt_jpf = |jpf: f64, mark: &str| {
        let mj = jpf * 1000.0;
        if mj.is_finite() {
            format!("{:.1} mJ/f{}", mj, mark)
        } else {
            format!("{jpf:.3e} J/f{}", mark)
        }
    };
    match (w, jpf) {
        (Some(w), Some(jpf)) => {
            let mark = if p.verified_whole_system { "" } else { "*" };
            format!("{:.2} W{} ({})", w, mark, fmt_jpf(jpf, ""))
        }
        (Some(w), None) => {
            let mark = if p.verified_whole_system { "" } else { "*" };
            format!("{:.2} W{}", w, mark)
        }
        (None, Some(jpf)) => {
            let mark = if p.verified_whole_system { "" } else { "*" };
            fmt_jpf(jpf, mark)
        }
        _ => "—".to_owned(),
    }
}

fn fmt_pss(r: &ResourceMetrics) -> String {
    match r.pss_mib.filter(|v| v.is_finite()) {
        Some(mib) => format!("{:.1} MiB", mib),
        None => "—".to_owned(),
    }
}

fn fmt_tier(tier: DecisionTier, lang: ReportLanguage) -> &'static str {
    match (tier, lang) {
        (DecisionTier::Functional, ReportLanguage::ZhCn) => "1:功能完整",
        (DecisionTier::FrametimeAndLatency, ReportLanguage::ZhCn) => "2:帧时/延迟",
        (DecisionTier::PowerDraw, ReportLanguage::ZhCn) => "3:功耗",
        (DecisionTier::ResourceOrTie, ReportLanguage::ZhCn) => "资源/并列",
        (DecisionTier::SingleCandidate, ReportLanguage::ZhCn) => "单候选",
        (DecisionTier::Functional, ReportLanguage::En) => "1:Functional",
        (DecisionTier::FrametimeAndLatency, ReportLanguage::En) => "2:Timing/Lat",
        (DecisionTier::PowerDraw, ReportLanguage::En) => "3:Power",
        (DecisionTier::ResourceOrTie, ReportLanguage::En) => "Resource/Tie",
        (DecisionTier::SingleCandidate, ReportLanguage::En) => "Single",
        (DecisionTier::Functional, ReportLanguage::Bilingual) => "1:功能/Func",
        (DecisionTier::FrametimeAndLatency, ReportLanguage::Bilingual) => "2:帧时/Timing",
        (DecisionTier::PowerDraw, ReportLanguage::Bilingual) => "3:功耗/Power",
        (DecisionTier::ResourceOrTie, ReportLanguage::Bilingual) => "并列/Tie",
        (DecisionTier::SingleCandidate, ReportLanguage::Bilingual) => "单候选/Single",
    }
}

fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "—".to_owned();
    }
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

// ============================================================================
// Parsing Helpers
// ============================================================================

struct PhaseSummaryStats {
    long_intervals: u64,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_interval_ms: Option<f64>,
    submit_p95_ms: Option<f64>,
    submit_p99_ms: Option<f64>,
    resumed_presented: u64,
}

fn summarize_phases(
    phases: Option<&BTreeMap<String, json::Json>>,
    pacing: Option<&BTreeMap<String, json::Json>>,
) -> PhaseSummaryStats {
    let mut phase_long: u64 = 0;
    let mut p50s = Vec::new();
    let mut p95s = Vec::new();
    let mut p99s = Vec::new();
    let mut maxes = Vec::new();
    let mut lat_p95s = Vec::new();
    let mut lat_p99s = Vec::new();
    let mut resumed_presented = 0;

    if let Some(pm) = phases {
        for stage in ["full", "menu", "resumed"] {
            let Some(po) = pm.get(stage).and_then(json::Json::as_object) else {
                continue;
            };
            phase_long = phase_long.saturating_add(
                po.get("long").and_then(json::Json::as_u64).unwrap_or(0),
            );
            if stage == "resumed" {
                resumed_presented = po
                    .get("presented")
                    .and_then(json::Json::as_u64)
                    .unwrap_or(0);
            }
            let iv = parse_triplet(po.get("interval_ms"));
            if let Some(v) = iv[0] {
                p50s.push(v);
            }
            if let Some(v) = iv[1] {
                p95s.push(v);
            }
            if let Some(v) = iv[2] {
                p99s.push(v);
            }
            if let Some(v) = po
                .get("max_interval_ms")
                .and_then(json::Json::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                maxes.push(v);
            }
            let lat = parse_triplet(po.get("latency_ms"));
            if let Some(v) = lat[1] {
                lat_p95s.push(v);
            }
            if let Some(v) = lat[2] {
                lat_p99s.push(v);
            }
        }
    }

    let pacing_iv = pacing
        .map(|p| parse_triplet(p.get("interval_ms")))
        .unwrap_or([None, None, None]);
    let pacing_long = pacing.and_then(|p| p.get("long")).and_then(json::Json::as_u64);
    let pacing_max = pacing
        .and_then(|p| p.get("max_interval_ms"))
        .and_then(json::Json::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0);

    // Prefer whole-run pacing quantiles when present; otherwise use worst-case phase P95/P99
    // so a menu/resume stutter is never masked by averaging across phases.
    PhaseSummaryStats {
        long_intervals: pacing_long.unwrap_or(phase_long),
        p50_ms: pacing_iv[0].or_else(|| median_opt(p50s.into_iter())),
        p95_ms: pacing_iv[1].or_else(|| max_opt(p95s.into_iter())),
        p99_ms: pacing_iv[2].or_else(|| max_opt(p99s.into_iter())),
        max_interval_ms: pacing_max.or_else(|| max_opt(maxes.into_iter())),
        submit_p95_ms: max_opt(lat_p95s.into_iter()),
        submit_p99_ms: max_opt(lat_p99s.into_iter()),
        resumed_presented,
    }
}

/// Compare-summary rows only carry aggregate phase counters. A phase counts as
/// verified direct scanout only when frames were actually presented zero-copy
/// and the phase did not report a timeout / regression.
fn compare_phase_verified_direct(
    phase: &BTreeMap<String, json::Json>,
    runs: u32,
) -> bool {
    if let Some(verdict) = phase.get("verdict").and_then(json::Json::as_str) {
        if verdict != "primary-consistent" {
            return false;
        }
    }
    let presented = phase
        .get("presented")
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    let zero = phase.get("zero").and_then(json::Json::as_u64).unwrap_or(0);
    if presented == 0 || zero != presented {
        return false;
    }
    if let Some(hardware) = phase.get("hardware") {
        if hardware.as_u64() != Some(presented) {
            return false;
        }
    }
    if phase
        .get("timed_out")
        .and_then(json::Json::as_u64)
        .unwrap_or(0)
        > 0
    {
        return false;
    }
    if let Some(flips) = phase.get("flips") {
        let Some(flips) = flips.as_object() else {
            return false;
        };
        if flips.get("state").and_then(json::Json::as_str) != Some("aligned") {
            return false;
        }
        if flips
            .get("duplicate")
            .and_then(json::Json::as_u64)
            .unwrap_or(1)
            != 0
        {
            return false;
        }
        if flips.get("matched").and_then(json::Json::as_u64) != Some(presented) {
            return false;
        }
    }
    // The comparison producer counts runs with independent primary-plane evidence.
    // Zero-copy flags and an aligned flip trace alone do not establish ownership.
    let runs = Some(u64::from(runs));
    phase.get("consistent_runs").and_then(json::Json::as_u64) == runs
        && phase.get("trace_runs").and_then(json::Json::as_u64) == runs
        && phase.get("aligned_frames").and_then(json::Json::as_u64) == Some(presented)
}

fn phase_is_verified_direct(phase: &BTreeMap<String, json::Json>) -> bool {
    if phase.get("verdict").and_then(json::Json::as_str) != Some("primary-consistent") {
        return false;
    }
    let presented = phase
        .get("presented")
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    let zero = phase.get("zero").and_then(json::Json::as_u64).unwrap_or(0);
    let hardware = phase
        .get("hardware")
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    let timed_out = phase
        .get("timed_out")
        .and_then(json::Json::as_u64)
        .unwrap_or(0);
    if presented == 0 || zero != presented || hardware != presented || timed_out > 0 {
        return false;
    }
    // A panel archive is one row per run, not a compare summary. Its
    // independent evidence is the observed primary plane, not consistent_runs.
    let Some(observations) = phase
        .get("observations")
        .and_then(json::Json::as_u64)
        .filter(|&n| n >= 3)
    else {
        return false;
    };
    let Some([plane]) = phase
        .get("planes")
        .and_then(json::Json::as_array)
    else {
        return false;
    };
    let Some([id, format, rotation, _, width, height, dst_width, dst_height]) =
        plane.as_array()
    else {
        return false;
    };
    let Some(id) = opt_u32(Some(id)).filter(|&id| id != 0) else {
        return false;
    };
    let Some(rotation) = rotation.as_u64() else {
        return false;
    };
    if !format.as_str().is_some_and(|s| !s.trim().is_empty())
        || !matches!(
            (rotation, width.as_u64(), height.as_u64()),
            (1, Some(1080), Some(1920)) | (2 | 8, Some(1920), Some(1080))
        )
        || (dst_width.as_u64(), dst_height.as_u64()) != (Some(1080), Some(1920))
    {
        return false;
    }

    // A legacy archive without flip evidence still supplies observations
    // and timings, but it cannot verify a physical direct-scanout phase.
    let Some(flips) = phase.get("flips").and_then(json::Json::as_object) else {
        return false;
    };
    let rotation_matches = matches!(
        flips.get("requested_rotation").and_then(json::Json::as_array),
        Some([request]) if request.as_u64().map(|r| r.max(1)) == Some(rotation)
    );
    let plane_matches = flips.get("planes").map_or(true, |v| {
        matches!(v.as_array(), Some([p]) if opt_u32(Some(p)) == Some(id))
    });
    rotation_matches && plane_matches && flip_trace_covers_phase(flips, presented, observations)
}

fn flip_trace_covers_phase(trace: &BTreeMap<String, json::Json>, presented: u64, observations: u64) -> bool {
    let count = |key: &str| trace.get(key).and_then(json::Json::as_u64);
    observations >= 3
        && trace.get("state").and_then(json::Json::as_str) == Some("aligned")
        && count("matched") == Some(presented)
        && count("expected") == Some(presented)
        && count("snapshots") == Some(observations)
        && count("duplicate") == Some(0)
        && count("framebuffers").is_some_and(|n| (2..=presented).contains(&n))
}

fn physical_evidence_verified(
    ev: &BTreeMap<String, json::Json>,
    phase: Option<&BTreeMap<String, json::Json>>,
) -> bool {
    if ev.get("verdict").and_then(json::Json::as_str) != Some("primary-consistent") {
        return false;
    }
    if ev
        .get("framebuffers")
        .and_then(json::Json::as_u64)
        .unwrap_or(0)
        < 2
    {
        return false;
    }
    if let Some(arr) = ev.get("scene_direct").and_then(json::Json::as_array) {
        if arr.iter().any(|v| v.as_bool() == Some(false)) {
            return false;
        }
    }
    let (Some(trace), Some(phase), Some(samples)) = (
        ev.get("flip_trace").and_then(json::Json::as_object),
        phase,
        ev.get("samples").and_then(json::Json::as_array),
    ) else {
        return false;
    };
    let presented = phase.get("presented").and_then(json::Json::as_u64).unwrap_or(0);
    let zero = phase.get("zero").and_then(json::Json::as_u64).unwrap_or(0);
    let hardware = phase.get("hardware").and_then(json::Json::as_u64).unwrap_or(0);
    presented > 0
        && zero == presented
        && hardware == presented
        && flip_trace_covers_phase(trace, presented, samples.len() as u64)
}

type XwaylandObject = BTreeMap<String, json::Json>;

#[derive(Debug, PartialEq, Eq)]
struct XwaylandTarget {
    xid: u32,
    pid: u32,
    container: u64,
    refresh_mhz: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct XwaylandFrameProof {
    frames: u64,
    refresh_mhz: u32,
}

fn xwl_u64(obj: &XwaylandObject, key: &str) -> Option<u64> {
    obj.get(key)?.as_u64()
}

fn xwl_id(obj: &XwaylandObject, key: &str) -> Option<u32> {
    opt_u32(obj.get(key)).filter(|&v| v != 0)
}

fn xwl_target(obj: &XwaylandObject, key: &str) -> Option<XwaylandTarget> {
    let obj = obj.get(key)?.as_object()?;
    if obj.get("output")?.as_str()? != "DSI-1" {
        return None;
    }
    Some(XwaylandTarget {
        xid: xwl_id(obj, "xid")?,
        pid: xwl_id(obj, "pid")?,
        container: xwl_u64(obj, "container").filter(|&v| v != 0)?,
        refresh_mhz: xwl_id(obj, "refresh_mhz")
            .filter(|m| (59_500..=60_500).contains(m) || (119_500..=120_500).contains(m))?,
    })
}

struct XwaylandPlane {
    begin: u64,
    end: u64,
    crtc: u32,
    plane: u32,
    fb: u32,
}

struct XwaylandVblank {
    seq: u32,
    at: u64,
    fb: u32,
}

fn xwl_array<'a>(obj: &'a XwaylandObject, key: &str) -> Option<&'a [json::Json]> {
    obj.get(key)?.as_array()
}

/// Recompute the complete three-way join. The Python "alignment" object is
/// diagnostic only and neither that summary nor ZERO_COPY can certify a run.
fn verify_xwayland_frames(value: &json::Json) -> Result<XwaylandFrameProof, &'static str> {
    const GAP: u64 = 8_000_000;
    let ev = value.as_object().ok_or("invalid-schema")?;
    let xcb = xwl_u64(ev, "schema") == Some(2);
    if xcb && (ev.get("feedback_source").and_then(json::Json::as_str) != Some("xcb_present")
        || ev.get("kms_source").and_then(json::Json::as_str) != Some("odin3-planes")
        || !matches!(ev.get("target_kind").and_then(json::Json::as_str), Some("existing" | "probe"))) {
        return Err("xcb-kms-provenance");
    }
    if !xcb && (ev.get("feedback_source").and_then(json::Json::as_str) == Some("xcb_present")
        || ev.get("kms_source").and_then(json::Json::as_str) == Some("odin3-planes")) {
        return Err("mixed-provenance");
    }
    if !xcb && xwl_u64(ev, "schema") != Some(1) {
        return Err("invalid-schema");
    }
    if !matches!(ev.get("capture_error"), Some(json::Json::Null)) {
        return Err("unavailable");
    }
    let target = xwl_target(ev, "target_before").ok_or("window-changed")?;
    if xwl_target(ev, "target_after").as_ref() != Some(&target) {
        return Err("window-changed");
    }

    let samples = xwl_array(ev, "snapshots").ok_or("invalid-snapshots")?;
    if !(3..=120).contains(&samples.len()) {
        return Err("undersampled");
    }
    let mut rows = Vec::with_capacity(samples.len());
    let mut sampled: Vec<(u32, u64, u32)> = Vec::new();
    for sample in samples {
        let r = sample.as_object().ok_or("invalid-snapshots")?;
        let begin = xwl_u64(r, "begin_ns").filter(|&v| v != 0).ok_or("invalid-snapshots")?;
        let end = xwl_u64(r, "end_ns").ok_or("invalid-snapshots")?;
        if !(begin..begin.saturating_add(GAP)).contains(&end) {
            return Err("undersampled");
        }
        if xwl_u64(r, "plane_count") != Some(1) {
            return Err("not-single-primary-plane");
        }
        if xcb {
            if r.get("source").and_then(json::Json::as_str) != Some("odin3-planes")
                || r.get("vblank_source").and_then(json::Json::as_str) != Some("drm_wait_vblank")
                || r.get("output").and_then(json::Json::as_str) != Some("DSI-1")
                || r.get("clock").and_then(json::Json::as_str) != Some("CLOCK_MONOTONIC") {
                return Err("xcb-kms-provenance");
            }
            let seq = opt_u32(r.get("seq")).ok_or("invalid-vblank")?;
            let at = xwl_u64(r, "vblank_ns").filter(|&v| v != 0 && v % 1000 == 0 && v <= begin)
                .ok_or("vblank-timebase-or-cadence")?;
            if (begin - at).saturating_mul(u64::from(target.refresh_mhz)) >= 1_200_000_000_000 {
                return Err("vblank-timebase-or-cadence");
            }
            let fb = xwl_id(r, "primary_fb_id").ok_or("not-single-primary-plane")?;
            match sampled.last() {
                Some(previous) if *previous == (seq, at, fb) => {}
                Some(&(ps, pt, _)) if seq != ps.wrapping_add(1) || at <= pt => {
                    return Err("xcb-kms-inconsistent-raw-samples");
                }
                _ => sampled.push((seq, at, fb)),
            }
        }
        rows.push(XwaylandPlane {
            begin,
            end,
            crtc: xwl_id(r, "crtc").ok_or("not-single-primary-plane")?,
            plane: xwl_id(r, "primary_plane_id").ok_or("not-single-primary-plane")?,
            fb: xwl_id(r, "primary_fb_id").ok_or("not-single-primary-plane")?,
        });
    }
    if rows.windows(2).any(|p| p[1].begin <= p[0].end || p[1].end - p[0].begin >= GAP) {
        return Err("undersampled");
    }
    let first = &rows[0];
    if rows.iter().any(|p| (p.crtc, p.plane) != (first.crtc, first.plane)) {
        return Err("not-single-primary-plane");
    }
    let changes: Vec<_> = rows.windows(2).filter(|p| p[0].fb != p[1].fb).collect();
    if changes.is_empty() {
        return Err("no-fb-flips");
    }
    let window = |at: u64| first.end < at && at < rows[rows.len() - 1].begin;

    let frames = xwl_array(ev, "feedback").ok_or("invalid-feedback")?;
    let completions = xwl_array(ev, "vblanks").ok_or("invalid-vblank")?;
    if frames.len() < 3 || completions.len() < 3 {
        return Err("missing-timed-feedback-or-vblank");
    }
    if frames.len() > 120 || completions.len() > 120 {
        return Err("invalid-frame-count");
    }
    if xwl_u64(ev, "discarded") != Some(0) {
        return Err("feedback-not-hardware-zero-copy");
    }
    let mut client_keys = BTreeSet::new();
    let mut last: Option<(u64, u64)> = None;
    for frame in frames {
        let f = frame.as_object().ok_or("invalid-feedback")?;
        let seq = xwl_u64(f, "seq").ok_or("invalid-feedback")?;
        let at = xwl_u64(f, "present_ns").filter(|&v| window(v)).ok_or("invalid-feedback")?;
        let clock = if xcb { "X11_UST" } else { "CLOCK_MONOTONIC" };
        if xwl_id(f, "xid") != Some(target.xid)
            || f.get("output").and_then(json::Json::as_str) != Some("DSI-1")
            || f.get("clock").and_then(json::Json::as_str) != Some(clock)
        {
            return Err("feedback-surface-or-clock");
        }
        if xcb {
            if f.get("source").and_then(json::Json::as_str) != Some("xcb_present")
                || f.get("mode").and_then(json::Json::as_str) != Some("flip")
                || f.get("kind").and_then(json::Json::as_str) != Some("pixmap")
                || xwl_u64(f, "msc") != Some(seq)
                || xwl_u64(f, "ust").and_then(|v| v.checked_mul(1000)) != Some(at)
                || opt_u32(f.get("serial")).is_none()
                || !xwl_u64(f, "received_ns").is_some_and(|v| (at..=at.saturating_add(250_000_000)).contains(&v)) {
                return Err("xcb-kms-provenance-or-copy");
            }
        } else if f.get("source").and_then(json::Json::as_str) == Some("xcb_present")
            || opt_u32(f.get("flags")).ok_or("invalid-feedback")? & 15 != 15 {
            return Err("feedback-not-hardware-zero-copy");
        }
        if last.is_some_and(|(prev_seq, prev_at)| prev_seq.checked_add(1) != Some(seq) || at <= prev_at) {
            return Err("feedback-timebase-or-sequence");
        }
        client_keys.insert((seq as u32, at));
        last = Some((seq, at));
    }

    let mut flips: Vec<XwaylandVblank> = Vec::with_capacity(completions.len());
    let mhz = u64::from(target.refresh_mhz);
    for completion in completions {
        let v = completion.as_object().ok_or("invalid-vblank")?;
        if xcb && v.get("source").and_then(json::Json::as_str) != Some("drm_wait_vblank") {
            return Err("xcb-kms-provenance");
        }
        let seq = opt_u32(v.get("seq")).ok_or("invalid-vblank")?;
        let at = xwl_u64(v, "vblank_ns")
            .filter(|&v| window(v) && v % 1000 == 0)
            .ok_or("vblank-timebase-or-cadence")?;
        let fb = xwl_id(v, "fb_id").ok_or("invalid-vblank")?;
        if xwl_id(v, "crtc") != Some(first.crtc) || xwl_id(v, "plane_id") != Some(first.plane)
            || flips.last().is_some_and(|p| {
                p.seq.wrapping_add(1) != seq
                    || !at.checked_sub(p.at).is_some_and(|delta| {
                        (800_000_000_000..=1_200_000_000_000)
                            .contains(&delta.saturating_mul(mhz))
                    })
            })
        {
            return Err("vblank-timebase-or-cadence");
        }
        flips.push(XwaylandVblank { seq, at, fb });
    }

    if xcb && sampled.into_iter().filter(|&(_, at, _)| window(at))
        .ne(flips.iter().map(|f| (f.seq, f.at, f.fb))) {
        return Err("xcb-kms-inconsistent-raw-samples");
    }
    let mut matched = BTreeSet::new();
    for pair in changes.iter() {
        let mut possible = flips.iter().filter(|v| pair[0].begin <= v.at && v.at <= pair[1].end);
        let candidate = possible.next().ok_or("unconfirmed")?;
        let key = (candidate.seq, candidate.at);
        // A competing (including non-client) vblank makes this edge ambiguous.
        if possible.next().is_some()
            || candidate.fb != pair[1].fb
            || !client_keys.contains(&key)
            || !matched.insert(key)
        {
            return Err("unconfirmed");
        }
    }
    if matched.len() != flips.len() || matched.len() != client_keys.len() {
        return Err("unconfirmed");
    }
    Ok(XwaylandFrameProof {
        frames: matched.len() as u64,
        refresh_mhz: target.refresh_mhz,
    })
}

/// Used by the read-only feedback view when a tagged per-frame payload is
/// present. Older compositor counters alone are not a per-frame proof.
pub(super) fn xwayland_report_frames(raw: &str, refresh_mhz: u32) -> Option<u64> {
    let value = json::parse(raw).ok()?;
    if xwl_u64(value.as_object()?, "schema") != Some(1) { return None; }
    let proof = verify_xwayland_frames(&value).ok()?;
    (proof.refresh_mhz == refresh_mhz).then_some(proof.frames)
}


fn parse_scope(raw: Option<&str>) -> Result<Scope, ReportError> {
    match raw {
        Some("panel") => Ok(Scope::Panel),
        Some("virtual") => Ok(Scope::Virtual),
        Some(other) => Err(ReportError::new(format!("unknown scope: {other}"))),
        None => Err(ReportError::new("missing scope field")),
    }
}

fn normalize_variant(v: &str) -> String {
    match v {
        "enabled" => "on".to_owned(),
        "disabled" => "off".to_owned(),
        other => other.to_owned(),
    }
}

fn infer_renderer(compositor: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(r) = explicit {
        return Some(r.to_owned());
    }
    match compositor {
        "sway-vk" => Some("vulkan".to_owned()),
        "sway" => Some("gles2".to_owned()),
        _ => None,
    }
}

fn extract_effect_profile_from_map(map: &BTreeMap<String, json::Json>) -> Option<String> {
    for key in ["effect_profile", "effects_profile", "framegen_mode"] {
        if let Some(s) = map.get(key).and_then(json::Json::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    if let Some(fg) = map.get("framegen").and_then(json::Json::as_object) {
        if fg.get("enabled").and_then(json::Json::as_bool) == Some(true) {
            return Some(
                fg.get("mode")
                    .and_then(json::Json::as_str)
                    .unwrap_or("framegen")
                    .to_owned(),
            );
        }
    }
    if let Some(lsfg) = map.get("lsfg").and_then(json::Json::as_object) {
        if lsfg.get("enabled").and_then(json::Json::as_bool) == Some(true) {
            return Some("lsfg".to_owned());
        }
    }
    None
}

fn extract_effect_profile(
    row: &BTreeMap<String, json::Json>,
    selection: Option<&BTreeMap<String, json::Json>>,
) -> Option<String> {
    selection
        .and_then(extract_effect_profile_from_map)
        .or_else(|| extract_effect_profile_from_map(row))
}

fn is_framegen_active(
    row: &BTreeMap<String, json::Json>,
    selection: Option<&BTreeMap<String, json::Json>>,
    profile: Option<&str>,
) -> bool {
    for src in [Some(row), selection].into_iter().flatten() {
        if src.get("framegen").and_then(json::Json::as_bool) == Some(true)
            || src.get("lsfg").and_then(json::Json::as_bool) == Some(true)
        {
            return true;
        }
        if let Some(fg) = src.get("framegen").and_then(json::Json::as_object) {
            if fg.get("enabled").and_then(json::Json::as_bool) == Some(true) {
                return true;
            }
            if fg
                .get("multiplier")
                .and_then(json::Json::as_f64)
                .is_some_and(|m| m > 1.0)
            {
                return true;
            }
        }
        if let Some(lsfg) = src.get("lsfg").and_then(json::Json::as_object) {
            if lsfg.get("enabled").and_then(json::Json::as_bool) == Some(true) {
                return true;
            }
        }
        if src
            .get("framegen_multiplier")
            .and_then(json::Json::as_f64)
            .is_some_and(|m| m > 1.0)
        {
            return true;
        }
    }
    if let Some(p) = profile {
        let lower = p.to_ascii_lowercase();
        for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
            if matches!(
                token,
                "lsfg" | "lsfgvk" | "framegen" | "fg" | "interpolation" | "interp"
            ) {
                return true;
            }
        }
    }
    false
}

fn extract_selection_evidence(
    row: &BTreeMap<String, json::Json>,
    selection: Option<&BTreeMap<String, json::Json>>,
) -> (
    Option<BTreeMap<String, bool>>,
    Option<BTreeMap<String, bool>>,
    Option<f64>,
) {
    let features = selection
        .and_then(|s| s.get("features"))
        .or_else(|| row.get("features"))
        .and_then(json::Json::as_object)
        .map(|fm| {
            let mut out = BTreeMap::new();
            for (k, v) in fm {
                out.insert(k.clone(), v.as_bool() == Some(true));
            }
            out
        });

    let games = selection
        .and_then(|s| s.get("games"))
        .or_else(|| row.get("games"))
        .and_then(json::Json::as_object)
        .map(|gm| {
            let mut out = BTreeMap::new();
            for (name, v) in gm {
                let ok = if let Some(b) = v.as_bool() {
                    b
                } else if let Some(go) = v.as_object() {
                    go.get("scope").and_then(json::Json::as_str) == Some("panel")
                        && go.get("wl_transform").and_then(json::Json::as_u64) == Some(0)
                        && DIRECT_GAME_KEYS
                            .iter()
                            .all(|k| go.get(*k).and_then(json::Json::as_bool) == Some(true))
                } else {
                    false
                };
                out.insert(name.clone(), ok);
            }
            out
        });

    let input_to_photon_ms = selection
        .and_then(|s| {
            if s.get("physical_input_measurement")
                .and_then(json::Json::as_bool)
                == Some(true)
            {
                s.get("input_to_photon_ms")
                    .and_then(json::Json::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0)
            } else {
                None
            }
        })
        .or_else(|| {
            if row
                .get("physical_input_measurement")
                .and_then(json::Json::as_bool)
                != Some(false)
            {
                row.get("input_to_photon_ms")
                    .and_then(json::Json::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0)
            } else {
                None
            }
        });

    (features, games, input_to_photon_ms)
}

fn extract_power(
    row: &BTreeMap<String, json::Json>,
    selection: Option<&BTreeMap<String, json::Json>>,
) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>, bool) {
    fn positive(val: Option<&json::Json>) -> Option<f64> {
        val.and_then(json::Json::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
    }

    fn ratio(num: Option<f64>, denom: Option<f64>) -> Option<f64> {
        match (num, denom) {
            (Some(n), Some(d)) if n.is_finite() && d.is_finite() && d > 0.0 => {
                let v = n / d;
                v.is_finite().then_some(v)
            }
            _ => None,
        }
    }

    // 1. Prefer `selection.energy` (strict `ranking.py` schema)
    if let Some(e) = selection
        .and_then(|s| s.get("energy"))
        .or_else(|| row.get("energy"))
        .and_then(json::Json::as_object)
    {
        let joules = positive(e.get("joules").or_else(|| e.get("energy_j")));
        let seconds = positive(e.get("seconds"));
        let presented = e
            .get("presented")
            .and_then(json::Json::as_u64)
            .filter(|v| *v > 0);
        let avg_w = positive(e.get("average_w")).or_else(|| ratio(joules, seconds));
        let jpf = positive(e.get("joules_per_frame"))
            .or_else(|| ratio(joules, presented.map(|p| p as f64)));
        let verified = e.get("scope").and_then(json::Json::as_str) == Some("whole_system")
            && e.get("window").and_then(json::Json::as_str) == Some("independent_steady")
            && e.get("matched_window").and_then(json::Json::as_bool) == Some(true)
            && e.get("controls_verified").and_then(json::Json::as_bool) == Some(true)
            && joules.is_some()
            && seconds.is_some()
            && presented.is_some();
        if avg_w.is_some() || jpf.is_some() {
            return (avg_w, jpf, joules, seconds, verified);
        }
    }

    // 2. `power` object (e.g. `odin3_compare/power.py` output)
    if let Some(p) = row.get("power").and_then(json::Json::as_object) {
        let joules = positive(p.get("energy_j").or_else(|| p.get("joules")));
        let seconds = positive(p.get("seconds"));
        let presented = p
            .get("presented")
            .and_then(json::Json::as_u64)
            .filter(|v| *v > 0);
        let avg_w =
            positive(p.get("average_w").or_else(|| p.get("power_w"))).or_else(|| ratio(joules, seconds));
        let jpf = positive(p.get("joules_per_frame"))
            .or_else(|| ratio(joules, presented.map(|pr| pr as f64)));
        let verified = p.get("scope").and_then(json::Json::as_str) == Some("whole_system")
            && p.get("controls_verified").and_then(json::Json::as_bool) == Some(true);
        if avg_w.is_some() || jpf.is_some() {
            return (avg_w, jpf, joules, seconds, verified);
        }
    }

    // 3. Flat shorthand fields on a run/row
    let avg_w = positive(row.get("power_w").or_else(|| row.get("average_w")));
    let jpf = positive(row.get("joules_per_frame").or_else(|| row.get("j_per_frame")));
    (avg_w, jpf, None, None, false)
}

fn extract_scanout_resources(
    obj: &BTreeMap<String, json::Json>,
    warnings: &mut Vec<String>,
) -> (Option<f64>, Option<f64>) {
    let Some(res) = obj.get("resources").and_then(json::Json::as_object) else {
        return (None, None);
    };
    let stages = ["full", "menu", "resumed"];
    let mut pss_vals = Vec::with_capacity(3);
    for s in stages {
        if let Some(kb) = res
            .get(s)
            .and_then(json::Json::as_object)
            .and_then(|o| o.get("pss_kb"))
            .and_then(json::Json::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            pss_vals.push(kb / 1024.0);
        }
    }
    let pss_mib = if pss_vals.len() == 3 {
        max_opt(pss_vals.into_iter())
    } else {
        warnings.push("PSS missing in one or more phases; kept as N/A without zero-fill".to_owned());
        None
    };

    let cpu_pct = (|| {
        let tick_hz = obj.get("tick_hz")?.as_u64()?;
        if tick_hz == 0 {
            return None;
        }
        let first = res.get("full")?.as_object()?;
        let last = res.get("resumed")?.as_object()?;
        let t0 = first.get("time_ns")?.as_u64()?;
        let t1 = last.get("time_ns")?.as_u64()?;
        let k0 = first.get("ticks")?.as_u64()?;
        let k1 = last.get("ticks")?.as_u64()?;
        if t1 <= t0 || k1 < k0 {
            return None;
        }
        let elapsed = (t1 - t0) as f64;
        let delta = (k1 - k0) as f64;
        let pct = delta * 1e11 / ((tick_hz as f64) * elapsed);
        pct.is_finite().then_some(pct)
    })();

    (cpu_pct, pss_mib)
}

fn parse_three_point_pss_mib(
    val: Option<&json::Json>,
    warnings: &mut Vec<String>,
) -> Option<f64> {
    let arr = val.and_then(json::Json::as_array)?;
    if arr.len() != 3 {
        return None;
    }
    let mut vals = Vec::with_capacity(3);
    for item in arr {
        match item.as_f64() {
            Some(kb) if kb.is_finite() && kb >= 0.0 => vals.push(kb / 1024.0),
            _ => {
                warnings.push(
                    "PSS missing in one or more phases; kept as N/A without zero-fill".to_owned(),
                );
                return None;
            }
        }
    }
    max_opt(vals.into_iter())
}

fn extract_protocol_flags(val: Option<&json::Json>) -> Option<BTreeSet<char>> {
    match val? {
        json::Json::Str(s) => Some(s.chars().collect()),
        json::Json::Array(arr) => {
            let mut iter = arr.iter().filter_map(json::Json::as_str);
            let first = iter.next()?;
            let mut set: BTreeSet<char> = first.chars().collect();
            for s in iter {
                let other: BTreeSet<char> = s.chars().collect();
                set.retain(|c| other.contains(c));
            }
            Some(set)
        }
        _ => None,
    }
}

fn parse_triplet(val: Option<&json::Json>) -> [Option<f64>; 3] {
    let Some(arr) = val.and_then(json::Json::as_array) else {
        return [None, None, None];
    };
    if arr.len() != 3 {
        return [None, None, None];
    }
    [
        arr[0].as_f64().filter(|v| v.is_finite() && *v >= 0.0),
        arr[1].as_f64().filter(|v| v.is_finite() && *v >= 0.0),
        arr[2].as_f64().filter(|v| v.is_finite() && *v >= 0.0),
    ]
}

fn extract_string_vec(val: Option<&json::Json>) -> Vec<String> {
    val.and_then(json::Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(json::Json::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, json::Json>,
    key: &str,
) -> Result<&'a str, ReportError> {
    obj.get(key)
        .and_then(json::Json::as_str)
        .ok_or_else(|| ReportError::new(format!("missing string field '{key}'")))
}

fn opt_u32(val: Option<&json::Json>) -> Option<u32> {
    val.and_then(json::Json::as_u64)
        .and_then(|v| u32::try_from(v).ok())
}

fn median_opt(iter: impl Iterator<Item = f64>) -> Option<f64> {
    let mut vals: Vec<f64> = iter.filter(|v| v.is_finite()).collect();
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f64::total_cmp);
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        let mid_val = vals[mid - 1] * 0.5 + vals[mid] * 0.5;
        mid_val.is_finite().then_some(mid_val)
    }
}

fn max_opt(iter: impl Iterator<Item = f64>) -> Option<f64> {
    iter.filter(|v| v.is_finite()).max_by(f64::total_cmp)
}

fn dedup_strings(items: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    items.retain(|s| seen.insert(s.clone()));
}

// ============================================================================
// Zero-Dependency Strict RFC 8259 JSON Parser (rejects duplicate keys & NaN)
// ============================================================================

mod json {
    use super::{MAX_INPUT_BYTES, MAX_JSON_DEPTH, ReportError};
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, PartialEq)]
    pub(super) enum Json {
        Null,
        Bool(bool),
        Int(i64),
        Float(f64),
        Str(String),
        Array(Vec<Json>),
        Object(BTreeMap<String, Json>),
    }

    impl Json {
        pub(super) fn as_object(&self) -> Option<&BTreeMap<String, Json>> {
            match self {
                Self::Object(m) => Some(m),
                _ => None,
            }
        }

        pub(super) fn as_array(&self) -> Option<&[Json]> {
            match self {
                Self::Array(a) => Some(a),
                _ => None,
            }
        }

        pub(super) fn as_str(&self) -> Option<&str> {
            match self {
                Self::Str(s) => Some(s),
                _ => None,
            }
        }

        pub(super) fn as_bool(&self) -> Option<bool> {
            match self {
                Self::Bool(b) => Some(*b),
                _ => None,
            }
        }

        pub(super) fn as_u64(&self) -> Option<u64> {
            match self {
                Self::Int(n) if *n >= 0 => Some(*n as u64),
                _ => None,
            }
        }

        pub(super) fn as_f64(&self) -> Option<f64> {
            match self {
                Self::Int(n) => Some(*n as f64),
                Self::Float(f) if f.is_finite() => Some(*f),
                _ => None,
            }
        }
    }

    pub(super) fn parse(input: &str) -> Result<Json, ReportError> {
        let stripped = input.strip_prefix('\u{feff}').unwrap_or(input);
        if stripped.len() > MAX_INPUT_BYTES {
            return Err(ReportError::new("JSON input exceeds maximum size"));
        }
        let mut p = Parser {
            bytes: stripped.as_bytes(),
            pos: 0,
        };
        let value = p.parse_value(0)?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(ReportError::new("unexpected trailing characters in JSON"));
        }
        Ok(value)
    }

    struct Parser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl<'a> Parser<'a> {
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }

        fn bump(&mut self) -> Option<u8> {
            let b = self.peek()?;
            self.pos += 1;
            Some(b)
        }

        fn skip_ws(&mut self) {
            while let Some(b) = self.peek() {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        fn parse_value(&mut self, depth: usize) -> Result<Json, ReportError> {
            if depth > MAX_JSON_DEPTH {
                return Err(ReportError::new("JSON nesting depth exceeded"));
            }
            self.skip_ws();
            match self.peek() {
                Some(b'n') => self.parse_literal(b"null", Json::Null),
                Some(b't') => self.parse_literal(b"true", Json::Bool(true)),
                Some(b'f') => self.parse_literal(b"false", Json::Bool(false)),
                Some(b'"') => self.parse_string().map(Json::Str),
                Some(b'[') => self.parse_array(depth + 1),
                Some(b'{') => self.parse_object(depth + 1),
                Some(b'-' | b'0'..=b'9') => self.parse_number(),
                Some(_) => Err(ReportError::new("unexpected token in JSON")),
                None => Err(ReportError::new("unexpected end of JSON input")),
            }
        }

        fn parse_literal(&mut self, expected: &[u8], value: Json) -> Result<Json, ReportError> {
            if self.bytes[self.pos..].starts_with(expected) {
                self.pos += expected.len();
                Ok(value)
            } else {
                Err(ReportError::new("invalid JSON literal"))
            }
        }

        fn parse_array(&mut self, depth: usize) -> Result<Json, ReportError> {
            self.pos += 1; // '['
            let mut items = Vec::new();
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(Json::Array(items));
            }
            loop {
                items.push(self.parse_value(depth)?);
                self.skip_ws();
                match self.bump() {
                    Some(b',') => continue,
                    Some(b']') => return Ok(Json::Array(items)),
                    _ => return Err(ReportError::new("expected ',' or ']' in JSON array")),
                }
            }
        }

        fn parse_object(&mut self, depth: usize) -> Result<Json, ReportError> {
            self.pos += 1; // '{'
            let mut map = BTreeMap::new();
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(Json::Object(map));
            }
            loop {
                self.skip_ws();
                if self.peek() != Some(b'"') {
                    return Err(ReportError::new("expected string key in JSON object"));
                }
                let key = self.parse_string()?;
                self.skip_ws();
                if self.bump() != Some(b':') {
                    return Err(ReportError::new("expected ':' after JSON object key"));
                }
                let val = self.parse_value(depth)?;
                if map.insert(key, val).is_some() {
                    return Err(ReportError::new("duplicate key in JSON object"));
                }
                self.skip_ws();
                match self.bump() {
                    Some(b',') => continue,
                    Some(b'}') => return Ok(Json::Object(map)),
                    _ => return Err(ReportError::new("expected ',' or '}' in JSON object")),
                }
            }
        }

        fn parse_string(&mut self) -> Result<String, ReportError> {
            self.pos += 1; // opening '"'
            let mut out = String::new();
            let mut chunk_start = self.pos;
            while let Some(b) = self.peek() {
                match b {
                    b'"' => {
                        let slice = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                            .map_err(|_| ReportError::new("invalid UTF-8 in JSON string"))?;
                        out.push_str(slice);
                        self.pos += 1;
                        return Ok(out);
                    }
                    b'\\' => {
                        let slice = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                            .map_err(|_| ReportError::new("invalid UTF-8 in JSON string"))?;
                        out.push_str(slice);
                        self.pos += 1;
                        let esc = self
                            .bump()
                            .ok_or_else(|| ReportError::new("unterminated escape sequence"))?;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let code = self.parse_hex4()?;
                                if (0xD800..=0xDBFF).contains(&code) {
                                    if !self.bytes[self.pos..].starts_with(b"\\u") {
                                        return Err(ReportError::new("unpaired high surrogate"));
                                    }
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if !(0xDC00..=0xDFFF).contains(&low) {
                                        return Err(ReportError::new("invalid low surrogate"));
                                    }
                                    let combined = 0x10000
                                        + (((u32::from(code) - 0xD800) << 10)
                                            | (u32::from(low) - 0xDC00));
                                    let ch = char::from_u32(combined)
                                        .ok_or_else(|| ReportError::new("invalid unicode scalar"))?;
                                    out.push(ch);
                                } else if (0xDC00..=0xDFFF).contains(&code) {
                                    return Err(ReportError::new("unexpected low surrogate"));
                                } else {
                                    let ch = char::from_u32(u32::from(code))
                                        .ok_or_else(|| ReportError::new("invalid unicode scalar"))?;
                                    out.push(ch);
                                }
                            }
                            _ => return Err(ReportError::new("invalid JSON string escape")),
                        }
                        chunk_start = self.pos;
                    }
                    0x00..=0x1F => {
                        return Err(ReportError::new("unescaped control character in JSON string"));
                    }
                    _ => {
                        self.pos += 1;
                    }
                }
            }
            Err(ReportError::new("unterminated JSON string"))
        }

        fn parse_hex4(&mut self) -> Result<u16, ReportError> {
            if self.pos + 4 > self.bytes.len() {
                return Err(ReportError::new("truncated \\uXXXX escape"));
            }
            let hex_bytes = &self.bytes[self.pos..self.pos + 4];
            let mut value: u16 = 0;
            for &b in hex_bytes {
                let digit = match b {
                    b'0'..=b'9' => b - b'0',
                    b'a'..=b'f' => b - b'a' + 10,
                    b'A'..=b'F' => b - b'A' + 10,
                    _ => return Err(ReportError::new("invalid hex digits in \\uXXXX escape")),
                };
                value = (value << 4) | u16::from(digit);
            }
            self.pos += 4;
            Ok(value)
        }

        fn parse_number(&mut self) -> Result<Json, ReportError> {
            let start = self.pos;
            if self.peek() == Some(b'-') {
                self.pos += 1;
            }
            match self.peek() {
                Some(b'0') => {
                    self.pos += 1;
                    if matches!(self.peek(), Some(b'0'..=b'9')) {
                        return Err(ReportError::new("leading zero in JSON number"));
                    }
                }
                Some(b'1'..=b'9') => {
                    self.pos += 1;
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                }
                _ => return Err(ReportError::new("invalid JSON number")),
            }
            let mut is_float = false;
            if self.peek() == Some(b'.') {
                is_float = true;
                self.pos += 1;
                if !matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(ReportError::new("missing fractional digits in JSON number"));
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                is_float = true;
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                if !matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(ReportError::new("missing exponent digits in JSON number"));
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            let raw = std::str::from_utf8(&self.bytes[start..self.pos])
                .map_err(|_| ReportError::new("invalid UTF-8 in JSON number"))?;
            if !is_float {
                if let Ok(int_val) = raw.parse::<i64>() {
                    return Ok(Json::Int(int_val));
                }
            }
            let float_val: f64 = raw
                .parse()
                .map_err(|_| ReportError::new("failed to parse JSON number"))?;
            if !float_val.is_finite() {
                return Err(ReportError::new("non-finite JSON number"));
            }
            Ok(Json::Float(float_val))
        }
    }
}

// ============================================================================
// Frame-by-Frame wp_presentation <-> WLR_ODIN_TRACE_FLIPS <-> odin3-planes Aligner
// ============================================================================

/// Key uniquely identifying a DRM page-flip completion on a specific CRTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct FlipKey {
    pub crtc: u32,
    pub seq: u32,
    pub at_ns: u64,
}

/// Kernel page-flip completion metadata logged by `WLR_ODIN_TRACE_FLIPS=1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlipRecord {
    pub plane: u32,
    pub fb: u32,
    pub requested_rotation: u32,
}

/// Single multi-sample `odin3-planes` observation row used for flip alignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlaneObservation {
    pub t_ns: u64,
    pub crtc: u32,
    pub panel_crtc: u32,
    pub plane: u32,
    pub plane_type: String,
    pub fb: u32,
    pub stable: bool,
    pub rotation_mask: u64,
}

/// Alignment verdict between `wp_presentation` feedback, `WLR_ODIN_TRACE_FLIPS=1`
/// kernel flip completions, and multi-sample `odin3-planes` snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlipAlignmentState {
    Aligned,
    Unconfirmed,
    Incomplete,
    Conflicting,
}

impl FlipAlignmentState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Aligned => "aligned",
            Self::Unconfirmed => "unconfirmed",
            Self::Incomplete => "incomplete",
            Self::Conflicting => "conflicting",
        }
    }
}

/// Summary returned by [`join_flips`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FlipAlignmentSummary {
    pub state: FlipAlignmentState,
    pub matched: usize,
    pub expected: usize,
    pub duplicate: usize,
    pub snapshots: usize,
    pub planes: Vec<u32>,
    pub framebuffers: usize,
    pub requested_rotation: Vec<u32>,
}

/// Parse `WLR_ODIN_TRACE_FLIPS=1` compositor log lines (`Odin flip <seq> <ns> <crtc> <plane> <fb> <rot>`).
///
/// Mirrors `tools/odin3-scanout-test.py:parse_flips`: indexes only valid physical
/// completion events and marks duplicate `(crtc, seq, at_ns)` keys as `None`.
pub(crate) fn parse_flips(raw: &str) -> BTreeMap<FlipKey, Option<FlipRecord>> {
    let mut flips = BTreeMap::new();
    for line in raw.lines() {
        let Some(pos) = line.rfind("Odin flip ") else {
            continue;
        };
        if pos > 0 {
            let prev = line.as_bytes()[pos - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                continue;
            }
        }
        let tail = &line[pos + "Odin flip ".len()..];
        let parts: Vec<&str> = tail.split_ascii_whitespace().collect();
        if parts.len() != 6 {
            continue;
        }
        let (Ok(seq), Ok(at_ns), Ok(crtc), Ok(plane), Ok(fb), Ok(request)) = (
            parts[0].parse::<u32>(),
            parts[1].parse::<u64>(),
            parts[2].parse::<u32>(),
            parts[3].parse::<u32>(),
            parts[4].parse::<u32>(),
            parts[5].parse::<u32>(),
        ) else {
            continue;
        };
        if seq == 0
            || at_ns == 0
            || at_ns >= (1u64 << 63)
            || at_ns % 1000 != 0
            || crtc == 0
            || plane == 0
            || fb == 0
            || !matches!(request, 0 | 2 | 8)
        {
            continue;
        }
        let key = FlipKey { crtc, seq, at_ns };
        if flips.contains_key(&key) {
            flips.insert(key, None);
        } else {
            flips.insert(
                key,
                Some(FlipRecord {
                    plane,
                    fb,
                    requested_rotation: request,
                }),
            );
        }
    }
    flips
}

/// Align `wp_presentation` `(seq, present_ns)` feedback pairs against
/// `WLR_ODIN_TRACE_FLIPS=1` completions and multi-sample `odin3-planes` records.
///
/// The trace schema follows `tools/odin3-scanout-test.py:join_flips`. A snapshot must
/// have exactly one plausible adjacent flip; alignment alone does not prove ownership.
pub(crate) fn join_flips(
    records: &[Vec<PlaneObservation>],
    feedback: &[(u32, u64)],
    flips: &BTreeMap<FlipKey, Option<FlipRecord>>,
    hz: u32,
) -> FlipAlignmentSummary {
    let mut controllers = BTreeSet::new();
    for rec in records {
        for p in rec {
            controllers.insert(p.panel_crtc);
        }
    }
    if controllers.len() != 1 || controllers.contains(&0) || feedback.is_empty() || hz == 0 {
        return FlipAlignmentSummary {
            state: FlipAlignmentState::Incomplete,
            matched: 0,
            expected: feedback.len(),
            duplicate: 0,
            snapshots: 0,
            planes: Vec::new(),
            framebuffers: 0,
            requested_rotation: Vec::new(),
        };
    }
    let crtc = *controllers.iter().next().unwrap();
    let mut timeline: Vec<(u64, u32)> = flips
        .keys()
        .filter(|k| k.crtc == crtc)
        .map(|k| (k.at_ns, k.seq))
        .collect();
    timeline.sort_unstable();
    let mut by_time: BTreeMap<u64, usize> = BTreeMap::new();
    let mut by_seq: BTreeMap<u32, usize> = BTreeMap::new();
    for &(at, seq) in &timeline {
        *by_time.entry(at).or_insert(0) += 1;
        *by_seq.entry(seq).or_insert(0) += 1;
    }

    let mut frames: Vec<(u64, FlipRecord)> = Vec::new();
    let mut duplicate = 0usize;
    let mut seen_seq = BTreeSet::new();
    let mut seen_time = BTreeSet::new();
    for &(seq, at_ns) in feedback {
        let key = FlipKey { crtc, seq, at_ns };
        let dup_flip = matches!(flips.get(&key), Some(None));
        if seen_seq.contains(&seq)
            || seen_time.contains(&at_ns)
            || by_seq.get(&seq).copied().unwrap_or(0) > 1
            || by_time.get(&at_ns).copied().unwrap_or(0) > 1
            || dup_flip
        {
            duplicate += 1;
        } else if let Some(Some(rec)) = flips.get(&key) {
            frames.push((at_ns, *rec));
        }
        seen_seq.insert(seq);
        seen_time.insert(at_ns);
    }

    let ids: BTreeSet<u32> = frames.iter().map(|(_, r)| r.plane).collect();
    let buffers: BTreeSet<u32> = frames.iter().map(|(_, r)| r.fb).collect();
    let rotations: BTreeSet<u32> = frames.iter().map(|(_, r)| r.requested_rotation).collect();

    let mut snapshots = 0usize;
    let mut last_stamp = 0u64;
    if ids.len() == 1 && !frames.is_empty() {
        let plane = *ids.iter().next().unwrap();
        let matched: BTreeSet<u64> = frames.iter().map(|&(at, _)| at).collect();
        let first_at = frames[0].0;
        let last_at = frames[frames.len() - 1].0;
        for rec in records {
            let selected: Vec<&PlaneObservation> = rec
                .iter()
                .filter(|p| p.crtc == crtc && p.plane == plane && p.plane_type == "primary")
                .collect();
            if selected.len() != 1 || !selected[0].stable {
                continue;
            }
            let p = selected[0];
            let stamp = p.t_ns;
            if stamp <= last_stamp {
                continue;
            }
            last_stamp = stamp;
            let pos = timeline.partition_point(|&(at, _)| at <= stamp);
            let prev = pos.checked_sub(1).and_then(|i| timeline.get(i));
            let next = timeline.get(pos);
            let mut candidates = [prev, next].into_iter().flatten().filter_map(|&(at, seq)| {
                if stamp.abs_diff(at).saturating_mul(u64::from(hz)) > 1_500_000_000 {
                    return None;
                }
                // An ambiguous completion or a matching non-client flip can also
                // explain this sample. Do not discard it before checking uniqueness.
                let key = FlipKey { crtc, seq, at_ns: at };
                let rec = match flips.get(&key) {
                    Some(Some(rec)) if by_time[&at] == 1 => rec,
                    _ => return Some(false),
                };
                let rotation = u64::from(if rec.requested_rotation == 0 {
                    1
                } else {
                    rec.requested_rotation
                });
                (rec.plane == plane && rec.fb == p.fb && rotation == p.rotation_mask)
                    .then(|| matched.contains(&at))
            });
            if (first_at..=last_at).contains(&stamp)
                && candidates.next() == Some(true)
                && candidates.next().is_none()
            {
                snapshots += 1;
            }
        }
    }

    let backwards = feedback.windows(2).any(|w| {
        let diff = w[1].0.wrapping_sub(w[0].0);
        !(diff > 0 && diff < (1u32 << 31))
    });
    let non_increasing = frames.windows(2).any(|w| w[1].0 <= w[0].0);

    let state = if duplicate > 0
        || backwards
        || ids.len() > 1
        || rotations.len() > 1
        || non_increasing
    {
        FlipAlignmentState::Conflicting
    } else if frames.len() != feedback.len() || records.len() < 3 || buffers.len() < 2 {
        FlipAlignmentState::Incomplete
    } else if snapshots != records.len() {
        FlipAlignmentState::Unconfirmed
    } else {
        FlipAlignmentState::Aligned
    };

    FlipAlignmentSummary {
        state,
        matched: frames.len(),
        expected: feedback.len(),
        duplicate,
        snapshots,
        planes: ids.into_iter().collect(),
        framebuffers: buffers.len(),
        requested_rotation: rotations.into_iter().collect(),
    }
}

/// Parse multi-sample `odin3-planes` NDJSON into per-snapshot `PlaneObservation` batches.
pub(crate) fn parse_plane_observations_ndjson(
    raw: &str,
) -> Result<Vec<Vec<PlaneObservation>>, ReportError> {
    let rows = parse_ndjson_rows(raw)?;
    let mut batches: Vec<Vec<PlaneObservation>> = Vec::new();
    let mut current: Vec<PlaneObservation> = Vec::new();
    let mut current_sample_ts: Option<u64> = None;
    let mut seen_planes = BTreeSet::new();
    let mut last_t_ns: u64 = 0;

    for row in rows {
        let obj = row
            .as_object()
            .ok_or_else(|| ReportError::new("plane NDJSON row must be a JSON object"))?;
        let t_ns = obj
            .get("t_ns")
            .and_then(json::Json::as_u64)
            .ok_or_else(|| ReportError::new("plane row missing t_ns"))?;
        let sample_ts = obj
            .get("sample_ts_ns")
            .map(|v| v.as_u64().ok_or_else(|| ReportError::new("invalid sample_ts_ns")))
            .transpose()?;
        let plane = obj
            .get("plane")
            .and_then(json::Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| ReportError::new("plane row missing plane"))?;
        let crtc = obj
            .get("crtc")
            .and_then(json::Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| ReportError::new("plane row missing crtc"))?;
        let panel_crtc = obj
            .get("panel_crtc")
            .and_then(json::Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let framebuffer = |v: &json::Json| v.as_u64().and_then(|v| u32::try_from(v).ok());
        let fb = match (obj.get("fb"), obj.get("fb_id")) {
            (Some(a), Some(b)) => framebuffer(a)
                .filter(|id| Some(*id) == framebuffer(b))
                .ok_or_else(|| ReportError::new("invalid or conflicting fb and fb_id"))?,
            (Some(v), None) | (None, Some(v)) => framebuffer(v).unwrap_or(0),
            (None, None) => 0,
        };
        let plane_type = obj
            .get("type")
            .and_then(json::Json::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let stable = obj
            .get("stable")
            .and_then(json::Json::as_bool)
            .unwrap_or(false);
        let rotation_mask = obj
            .get("rotation_mask")
            .and_then(json::Json::as_u64)
            .unwrap_or(0);

        let start_new = match (current_sample_ts, sample_ts) {
            _ if current.is_empty() => false,
            (Some(prev), Some(next)) if next < prev => {
                return Err(ReportError::new("sample_ts_ns batches are out of order"));
            }
            (Some(prev), Some(next)) => next != prev,
            (None, None) => seen_planes.contains(&plane) || t_ns.abs_diff(last_t_ns) > 2_000_000,
            _ => return Err(ReportError::new("mixed rows with and without sample_ts_ns")),
        };
        if start_new && !current.is_empty() {
            batches.push(std::mem::take(&mut current));
            seen_planes.clear();
        }
        current_sample_ts = sample_ts;
        seen_planes.insert(plane);
        last_t_ns = t_ns;
        current.push(PlaneObservation {
            t_ns,
            crtc,
            panel_crtc,
            plane,
            plane_type,
            fb,
            stable,
            rotation_mask,
        });
    }
    if !current.is_empty() {
        batches.push(current);
    }
    Ok(batches)
}

fn parse_feedback_pairs(raw: &str) -> Result<Vec<(u32, u64)>, ReportError> {
    let doc = json::parse(raw)?;
    let arr = doc
        .as_array()
        .ok_or_else(|| ReportError::new("feedback JSON must be an array of [seq, ns] pairs"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let pair = item
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or_else(|| ReportError::new("each feedback entry must be [seq, ns]"))?;
        let seq = pair[0]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| ReportError::new("invalid feedback sequence"))?;
        let at_ns = pair[1]
            .as_u64()
            .ok_or_else(|| ReportError::new("invalid feedback timestamp"))?;
        out.push((seq, at_ns));
    }
    Ok(out)
}

fn format_flip_alignment_json(summary: &FlipAlignmentSummary) -> String {
    let planes: Vec<String> = summary.planes.iter().map(u32::to_string).collect();
    let rots: Vec<String> = summary
        .requested_rotation
        .iter()
        .map(u32::to_string)
        .collect();
    format!(
        "{{\"state\":\"{}\",\"matched\":{},\"expected\":{},\"duplicate\":{},\"snapshots\":{},\"planes\":[{}],\"framebuffers\":{},\"requested_rotation\":[{}]}}",
        summary.state.as_str(),
        summary.matched,
        summary.expected,
        summary.duplicate,
        summary.snapshots,
        planes.join(","),
        summary.framebuffers,
        rots.join(","),
    )
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn xwayland_trial_fixture() -> json::Json {
        let target = json::parse(
            r#"{"xid":42,"container":98,"pid":730,"output":"DSI-1","refresh_mhz":120000}"#,
        ).unwrap();
        let snapshots = (0..=9).map(|i| {
            let start = 100_000_000 + i * 4_000_000;
            let fb = [40, 40, 41, 41, 42, 42, 43, 43, 43, 43][i as usize];
            format!(r#"{{"begin_ns":{start},"end_ns":{},"crtc":118,"plane_count":1,"primary_plane_id":47,"primary_fb_id":{fb}}}"#, start + 200_000)
        }).collect::<Vec<_>>().join(",");
        // Use a 32-bit KMS wrap without resetting the 64-bit Wayland sequence.
        let mut frames = Vec::new();
        let mut vblanks = Vec::new();
        for (i, at) in [105_000_000, 113_333_000, 121_666_000].into_iter().enumerate() {
            let seq = u64::from(u32::MAX) - 1 + i as u64;
            let kseq = seq as u32;
            let fb = 41 + i;
            frames.push(format!(r#"{{"xid":42,"output":"DSI-1","clock":"CLOCK_MONOTONIC","seq":{seq},"present_ns":{at},"flags":15}}"#));
            vblanks.push(format!(r#"{{"seq":{kseq},"vblank_ns":{at},"crtc":118,"plane_id":47,"fb_id":{fb}}}"#));
        }
        let mut evidence = json::parse(&format!(
            r#"{{"schema":1,"capture_error":null,"discarded":0,"snapshots":[{snapshots}],"feedback":[{}],"vblanks":[{}],"alignment":{{"state":"aligned"}}}}"#,
            frames.join(","), vblanks.join(",")
        )).unwrap();
        let json::Json::Object(fields) = &mut evidence else { unreachable!() };
        fields.insert("target_before".into(), target.clone());
        fields.insert("target_after".into(), target);
        let mut trial = json::parse(
            r#"{"name":"sway","scope":"panel","report":{"hz":120,"measured":{"submitted":3,"presented":3,"zero_copy":3,"discarded":0}},"scanout":{"scope":"panel","physical":{}}}"#,
        ).unwrap();
        let json::Json::Object(fields) = &mut trial else { unreachable!() };
        fields.insert("xwayland_per_frame".into(), evidence);
        trial
    }

    fn xwayland_trial_evidence_mut(doc: &mut json::Json) -> &mut XwaylandObject {
        let json::Json::Object(fields) = doc else { unreachable!() };
        let Some(json::Json::Object(ev)) = fields.get_mut("xwayland_per_frame") else { unreachable!() };
        ev
    }

    fn set_xwayland_row(ev: &mut XwaylandObject, table: &str, i: usize, key: &str, value: i64) {
        let Some(json::Json::Array(rows)) = ev.get_mut(table) else { unreachable!() };
        let json::Json::Object(row) = &mut rows[i] else { unreachable!() };
        row.insert(key.into(), json::Json::Int(value));
    }

    #[test]
    fn xwayland_verified_at_120hz_only_with_unique_triple_join() {
        let trial = xwayland_trial_fixture();
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Ok(XwaylandFrameProof { frames: 3, refresh_mhz: 120_000 }));
        let mut records = Vec::new();
        ingest_scanout_trial(trial.as_object().unwrap(), &mut records).unwrap();
        assert_eq!(records[0].path, PresentationPath::VerifiedDirectScanout);
    }

    #[test]
    fn xcb_kms_native_samples_correlate_but_do_not_certify_buffer_identity() {
        use json::Json::{Array, Int, Object, Str as Text};
        let mut trial = xwayland_trial_fixture();
        let e = xwayland_trial_evidence_mut(&mut trial);
        e.insert("schema".into(), Int(2));
        e.insert("feedback_source".into(), Text("xcb_present".into()));
        e.insert("kms_source".into(), Text("odin3-planes".into()));
        e.insert("target_kind".into(), Text("probe".into()));
        let Some(Array(samples)) = e.get_mut("snapshots") else { panic!() };
        samples.truncate(8);
        let stamps = [96_667_000, 105_000_000, 113_333_000, 121_666_000];
        for (i, s) in samples.iter_mut().enumerate() {
            let Object(row) = s else { panic!() };
            for (k, v) in [("source","odin3-planes"),("vblank_source","drm_wait_vblank"),
                    ("output","DSI-1"),("clock","CLOCK_MONOTONIC")] {
                row.insert(k.into(), Text(v.into()));
            }
            row.insert("seq".into(), Int(i64::from(0xfffffffdu32.wrapping_add((i/2) as u32))));
            row.insert("vblank_ns".into(), Int(stamps[i/2]));
        }
        let Some(Array(vblanks)) = e.get_mut("vblanks") else { panic!() };
        for v in vblanks {
            let Object(row) = v else { panic!() };
            row.insert("source".into(), Text("drm_wait_vblank".into()));
        }
        let Some(Array(frames)) = e.get_mut("feedback") else { panic!() };
        for (i, f) in frames.iter_mut().enumerate() {
            let Object(row) = f else { panic!() };
            for (k, v) in [("mode","flip"),("clock","X11_UST"),("kind","pixmap"),("source","xcb_present")] {
                row.insert(k.into(), Text(v.into()));
            }
            row.insert("serial".into(), Int(i as i64 + 1));
            row.insert("msc".into(), row["seq"].clone());
            row.insert("ust".into(), Int(stamps[i+1]/1000));
            row.insert("received_ns".into(), Int(stamps[i+1]+10000));
            row.remove("flags");
        }
        assert_eq!(verify_xwayland_frames(&Object(e.clone())).unwrap().frames, 3);
        let Some(Object(report)) = (match &mut trial { Object(f) => f.get_mut("report"), _ => None }) else { panic!() };
        let Some(Object(measured)) = report.get_mut("measured") else { panic!() };
        measured.insert("zero_copy".into(), Int(0));
        let mut records = Vec::new();
        ingest_scanout_trial(trial.as_object().unwrap(), &mut records).unwrap();
        assert_eq!(records[0].path, PresentationPath::GpuComposite);
        let e = xwayland_trial_evidence_mut(&mut trial);
        set_xwayland_row(e, "snapshots", 3, "seq", 7);
        assert!(verify_xwayland_frames(&Object(e.clone())).is_err());
    }

    #[test]
    fn xwayland_zero_copy_does_not_allow_multiple_planes_or_static_fb() {
        let mut trial = xwayland_trial_fixture();
        set_xwayland_row(xwayland_trial_evidence_mut(&mut trial), "snapshots", 3, "plane_count", 2);
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Err("not-single-primary-plane"));
        let mut records = Vec::new();
        ingest_scanout_trial(trial.as_object().unwrap(), &mut records).unwrap();
        assert_eq!(records[0].path, PresentationPath::GpuComposite);

        let mut trial = xwayland_trial_fixture();
        let evidence = xwayland_trial_evidence_mut(&mut trial);
        for i in 0..10 {
            set_xwayland_row(evidence, "snapshots", i, "primary_fb_id", 40);
        }
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Err("no-fb-flips"));
    }

    #[test]
    fn xwayland_warns_on_sample_gap_clock_drift_or_conflicting_vblank() {
        let mut trial = xwayland_trial_fixture();
        set_xwayland_row(xwayland_trial_evidence_mut(&mut trial), "snapshots", 3, "end_ns", 120_000_000);
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Err("undersampled"));

        let mut trial = xwayland_trial_fixture();
        set_xwayland_row(xwayland_trial_evidence_mut(&mut trial), "vblanks", 1, "vblank_ns", 117_000_000);
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Err("vblank-timebase-or-cadence"));

        let mut trial = xwayland_trial_fixture();
        set_xwayland_row(xwayland_trial_evidence_mut(&mut trial), "feedback", 1, "present_ns", 113_433_000);
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Err("unconfirmed"));

        let mut trial = xwayland_trial_fixture();
        set_xwayland_row(xwayland_trial_evidence_mut(&mut trial), "vblanks", 1, "seq", 0);
        let e = trial.as_object().unwrap().get("xwayland_per_frame").unwrap();
        assert_eq!(verify_xwayland_frames(e), Err("vblank-timebase-or-cadence"));
    }

    fn scanout_trial_json(
        scope: &str,
        name: &str,
        lab: &str,
        direct: bool,
        p95: f64,
        p99: f64,
        lat_p95: f64,
        extra: &str,
    ) -> String {
        let zero = if direct { 148 } else { 0 };
        let total_zero = if direct { 362 } else { 0 };
        let verdict = if direct {
            "primary-consistent"
        } else {
            "no-zero-copy"
        };
        let physical = if scope == "panel" {
            let phase = |presented| format!(
                r#"{{"verdict":"{verdict}","samples":["rotated-primary","rotated-primary","rotated-primary"],
                    "framebuffers":3,"scene_direct":[true],"flip_trace":{{"state":"aligned","matched":{presented},
                    "expected":{presented},"duplicate":0,"snapshots":3,"framebuffers":3}}}}"#
            );
            let full = phase(148);
            let resumed = phase(214);
            format!(
                r#"{{"full":{full},"menu":{{"verdict":"no-zero-copy","samples":["different"],"framebuffers":2,
                      "scene_direct":[false]}},"resumed":{resumed}}}"#
            )
        } else {
            "null".to_owned()
        };
        let extra_comma = if extra.is_empty() {
            String::new()
        } else {
            format!(",{extra}")
        };
        let resumed_zero = if direct { 214 } else { 0 };
        format!(
            r#"{{
                "scope": "{scope}",
                "name": "{name}",
                "lab": "{lab}",
                "pre_rotate": false,
                "output_hz": 120,
                "control_no_menu": false,
                "report": {{
                    "size": [1920, 1080],
                    "hz": 120,
                    "buffer": [1920, 1080],
                    "wl_transform": 0,
                    "rgb_bits": [10, 10, 10],
                    "alpha_bits": 0,
                    "opening_ms": 22.5,
                    "teardown_ms": 180.0,
                    "first_zero_after_close_ms": 5.1,
                    "sustained_zero_after_close_ms": 5.1,
                    "paced_zero_after_close_ms": 5.1,
                    "streak_frames": 30,
                    "measured": {{
                        "submitted": 600,
                        "presented": 600,
                        "discarded": 0,
                        "timed_out": 0,
                        "missed_slots": 0,
                        "zero_copy": {total_zero},
                        "vsync": 600,
                        "hw_clock": 600,
                        "hw_completion": 600
                    }},
                    "phases": {{
                        "full": {{
                            "submitted": 148,
                            "presented": 148,
                            "zero": {zero},
                            "longest_zero": {zero},
                            "hardware": 148,
                            "long": 0,
                            "interval_ms": [8.32, {p95}, {p99}],
                            "latency_ms": [2.5, {lat_p95}, {lat_p95}],
                            "max_interval_ms": {p99},
                            "refresh_ns": [8333333]
                        }},
                        "menu": {{
                            "submitted": 106,
                            "presented": 106,
                            "zero": 0,
                            "longest_zero": 0,
                            "hardware": 106,
                            "long": 0,
                            "interval_ms": [8.32, {p95}, {p99}],
                            "latency_ms": [2.5, {lat_p95}, {lat_p95}],
                            "max_interval_ms": {p99},
                            "refresh_ns": [8333333]
                        }},
                        "resumed": {{
                            "submitted": 214,
                            "presented": 214,
                            "zero": {resumed_zero},
                            "longest_zero": {resumed_zero},
                            "hardware": 214,
                            "long": 0,
                            "interval_ms": [8.32, {p95}, {p99}],
                            "latency_ms": [2.5, {lat_p95}, {lat_p95}],
                            "max_interval_ms": {p99},
                            "refresh_ns": [8333333]
                        }}
                    }},
                    "pacing": {{
                        "interval_ms": [8.32, {p95}, {p99}],
                        "max_interval_ms": {p99},
                        "long": 0
                    }}
                }},
                "scanout": {{
                    "scope": "{scope}",
                    "physical": {physical}
                }},
                "tick_hz": 100,
                "resources": {{
                    "full": {{"time_ns": 1000000000, "ticks": 10, "pss_kb": 51200}},
                    "menu": {{"time_ns": 2000000000, "ticks": 12, "pss_kb": 52224}},
                    "resumed": {{"time_ns": 3000000000, "ticks": 14, "pss_kb": 51200}}
                }},
                "log_counts": {{
                    "atomic commit failed": 0,
                    "llvmpipe": 0
                }}{extra_comma}
            }}"#,
        )
    }

    #[test]
    fn json_parser_handles_bom_escapes_surrogates_and_rejects_malformed() {
        let valid = "\u{feff}{\"zh\":\"\\u4f60\\u597d\",\"emoji\":\"\\uD83D\\uDE00\",\"int\":3001000000,\"neg\":-1.25e-2,\"ok\":true,\"none\":null}";
        let parsed = json::parse(valid).unwrap();
        let obj = parsed.as_object().unwrap();
        assert_eq!(obj["zh"].as_str(), Some("你好"));
        assert_eq!(obj["emoji"].as_str(), Some("😀"));
        assert_eq!(obj["int"].as_u64(), Some(3_001_000_000));
        assert!((obj["neg"].as_f64().unwrap() + 0.0125).abs() < 1e-12);
        assert_eq!(obj["ok"].as_bool(), Some(true));
        assert_eq!(obj["ok"].as_u64(), None);

        for bad in [
            r#"{"a":1,"a":2}"#,          // duplicate key
            r#"{"a":01}"#,               // leading zero
            r#"{"a":1.}"#,               // dangling dot
            r#"{"a":1e}"#,               // dangling exponent
            r#"{"a":1e999}"#,            // non-finite
            r#"{"a":"\uD800"}"#,         // unpaired surrogate
            "{\"a\":\"raw\nnewline\"}",  // unescaped control char
            r#"{"a":1} trailing"#,       // trailing tokens
            "",                          // empty
        ] {
            assert!(json::parse(bad).is_err(), "expected error for {bad}");
        }

        let too_deep = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH + 2),
            "]".repeat(MAX_JSON_DEPTH + 2)
        );
        assert!(json::parse(&too_deep).is_err());
    }

    #[test]
    fn separates_native_window_gpu_composite_direct_scanout_and_framegen() {
        let direct_sway = scanout_trial_json("panel", "sway-vk", "on", true, 8.33, 8.34, 3.1, "");
        let composite_kwin =
            scanout_trial_json("panel", "kwin", "stock", false, 8.35, 8.38, 4.0, r#""renderer":"gl""#);
        let virtual_zero_copy = scanout_trial_json("virtual", "sway-vk", "on", true, 8.33, 8.34, 2.0, "");
        let framegen_kwin = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            8.33,
            8.34,
            2.1,
            r#""renderer":"gl","effect_profile":"lsfg+sgsr""#,
        );
        let native_demo = r#"{
            "name": "sway-vk",
            "ready_ui_ms": 128.6,
            "flags": "placsdtifgvx",
            "gpu": true,
            "native": true,
            "dma": true,
            "app_gpu": true,
            "stopped": true,
            "pss_kib": 45056,
            "unexpected": []
        }"#;

        let summary = parse_and_summarize(
            &[
                &direct_sway,
                &composite_kwin,
                &virtual_zero_copy,
                &framegen_kwin,
                native_demo,
            ],
            RankConfig::default(),
        )
        .unwrap();

        assert_eq!(summary.buckets.verified_direct_scanout.len(), 1);
        assert_eq!(
            summary.buckets.verified_direct_scanout[0].candidate.id,
            "sway-vk.on"
        );
        // Both panel KWin (no-zero-copy) and virtual Sway (virtual ZERO_COPY never proves scanout)
        // must stay in GpuComposite.
        assert_eq!(summary.buckets.gpu_composite.len(), 2);
        assert!(summary
            .buckets
            .gpu_composite
            .iter()
            .any(|r| r.candidate.scope == Scope::Virtual && !r.candidate.functional.verified_direct_scanout));
        assert_eq!(summary.buckets.native_window.len(), 1);
        assert_eq!(summary.buckets.framegen.len(), 1);
        assert_eq!(summary.buckets.framegen[0].candidate.compositor_kind, CompositorKind::KWin);
    }

    #[test]
    fn strict_tier1_functional_completeness_beats_frametime_and_power() {
        // Sway has better P99 (8.33 vs 11.20 ms) and lower power (4.2W vs 6.5W),
        // but misses HDR (6/7 features). KWin has 7/7 features -> KWin MUST rank #1.
        let sway_missing_hdr = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.32,
            8.33,
            2.5,
            r#""selection":{
                "features":{"full_suite":true,"hdr":false,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":9.5,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":252.0,"seconds":60.0,"presented":7200}
            }"#,
        );
        let kwin_complete = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            10.50,
            11.20,
            5.0,
            r#""renderer":"gl","selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":14.0,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":390.0,"seconds":60.0,"presented":7200}
            }"#,
        );

        let summary =
            parse_and_summarize(&[&sway_missing_hdr, &kwin_complete], RankConfig::default())
                .unwrap();

        assert_eq!(summary.overall[0].candidate.compositor_kind, CompositorKind::KWin);
        assert_eq!(summary.overall[0].decided_by, DecisionTier::Functional);
        assert_eq!(summary.overall[1].candidate.compositor_kind, CompositorKind::Sway);
        assert!(summary.overall[1]
            .candidate
            .functional
            .gaps
            .contains(&FunctionalGap::MissingFeature("hdr".to_owned())));

        let h2h = summary.sway_vs_kwin.as_ref().unwrap();
        assert_eq!(h2h.winner, Some(CompositorKind::KWin));
        assert_eq!(h2h.decided_by, DecisionTier::Functional);
    }

    #[test]
    fn strict_tier2_frametime_and_latency_beats_power_when_functional_ties() {
        // Both have 7/7 features + verified direct scanout.
        // Sway has much better P99 (8.33 vs 12.10 ms) and input latency (10.0 vs 14.5 ms).
        // KWin has lower power (4.0W vs 5.5W). Tier 2 MUST win -> Sway #1.
        let sway_fast = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.32,
            8.33,
            2.5,
            r#""selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":10.0,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":330.0,"seconds":60.0,"presented":7200}
            }"#,
        );
        let kwin_low_power = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            10.20,
            12.10,
            4.5,
            r#""renderer":"gl","selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":14.5,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":240.0,"seconds":60.0,"presented":7200}
            }"#,
        );

        let summary =
            parse_and_summarize(&[&sway_fast, &kwin_low_power], RankConfig::default()).unwrap();

        assert_eq!(summary.overall[0].candidate.compositor_kind, CompositorKind::Sway);
        assert_eq!(
            summary.overall[0].decided_by,
            DecisionTier::FrametimeAndLatency
        );
        let h2h = summary.sway_vs_kwin.as_ref().unwrap();
        assert_eq!(h2h.winner, Some(CompositorKind::Sway));
        assert_eq!(h2h.decided_by, DecisionTier::FrametimeAndLatency);
    }

    #[test]
    fn strict_tier3_power_breaks_tie_within_timing_margin() {
        // Both have 7/7 features + verified direct scanout, and P95/P99/input latency within 0.5 ms margin.
        // KWin draws 4.60 W vs Sway 5.40 W -> Tier 3 power MUST select KWin.
        let sway_higher_w = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.32,
            8.33,
            2.5,
            r#""selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":10.1,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":324.0,"seconds":60.0,"presented":7200}
            }"#,
        );
        let kwin_lower_w = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            8.34,
            8.36,
            2.6,
            r#""renderer":"gl","selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":10.3,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":276.0,"seconds":60.0,"presented":7200}
            }"#,
        );

        let cfg = RankConfig {
            timing_margin_ms: 0.5,
            require_verified_power: true,
        };
        let summary = parse_and_summarize(&[&sway_higher_w, &kwin_lower_w], cfg).unwrap();

        assert!(summary.overall[0].in_timing_parity_band);
        assert!(summary.overall[1].in_timing_parity_band);
        assert_eq!(summary.overall[0].candidate.compositor_kind, CompositorKind::KWin);
        assert_eq!(summary.overall[0].decided_by, DecisionTier::PowerDraw);

        // With timing_margin_ms = 0.0, exact Tier 2 timing wins (Sway 8.33ms < KWin 8.36ms).
        let strict_zero = parse_and_summarize(
            &[&sway_higher_w, &kwin_lower_w],
            RankConfig {
                timing_margin_ms: 0.0,
                require_verified_power: true,
            },
        )
        .unwrap();
        assert_eq!(
            strict_zero.overall[0].candidate.compositor_kind,
            CompositorKind::Sway
        );
        assert_eq!(
            strict_zero.overall[0].decided_by,
            DecisionTier::FrametimeAndLatency
        );
    }

    #[test]
    fn ingests_compare_json_panel_archive_ranking_and_virtual_matrix() {
        let compare_json = r#"{
            "groups": [
                {
                    "source": 1,
                    "conditions": {
                        "scope": "panel",
                        "workload": "guide",
                        "output_hz": 120,
                        "fps": 120,
                        "wl_transform": 0,
                        "trace": "on"
                    },
                    "unknown": [],
                    "warnings": [],
                    "rows": [
                        {
                            "compositor": "sway-vk",
                            "variant": "on",
                            "renderer": "vulkan",
                            "runs": 3,
                            "submitted": 1800,
                            "presented": 1800,
                            "discarded": 0,
                            "timed_out": 0,
                            "missed_slots": 0,
                            "zero_copy": 1200,
                            "recovered_runs": 3,
                            "opening_ms": 24.0,
                            "cpu": 1.2,
                            "pss_mib": 53.7,
                            "pacing": {"interval_ms": [8.32, 8.33, 8.34], "max_interval_ms": 8.40, "long": 0},
                            "phases": {
                                "full": {"submitted": 444, "presented": 444, "zero": 444, "long": 0, "consistent_runs": 3, "trace_runs": 3, "aligned_frames": 444, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [2.0, 2.5, 2.8]},
                                "menu": {"submitted": 318, "presented": 318, "zero": 0, "long": 0, "consistent_runs": 0, "trace_runs": 3, "aligned_frames": 318, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [1.5, 2.0, 2.2]},
                                "resumed": {"submitted": 642, "presented": 642, "zero": 642, "long": 0, "consistent_runs": 3, "trace_runs": 3, "aligned_frames": 642, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [2.0, 2.6, 2.9]}
                            },
                            "warnings": []
                        }
                    ]
                }
            ],
            "failures": [{"source": 1, "compositor": "kwin", "exit_code": 1}],
            "warnings": []
        }"#;

        let panel_archive = r#"{
            "brightness_restored": true,
            "phase_order": ["full", "menu", "resumed"],
            "percentiles": [50, 95, 99],
            "runs": [
                {"compositor": "kwin", "exit_code": 2},
                {
                    "compositor": "sway",
                    "variant": "stock",
                    "pre_rotated": false,
                    "output_hz": 120,
                    "wl_transform": 0,
                    "totals": {"submitted": 600, "presented": 599, "discarded": 1, "timed_out": 0, "missed_slots": 0, "zero_copy": 0},
                    "phases": {
                        "full": {"submitted": 148, "presented": 148, "zero": 0, "hardware": 148, "long": 0, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [1.0, 1.5, 1.8], "verdict": "no-zero-copy"},
                        "menu": {"submitted": 106, "presented": 106, "zero": 0, "hardware": 106, "long": 0, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [2.0, 2.5, 2.8], "verdict": "no-zero-copy"},
                        "resumed": {"submitted": 213, "presented": 213, "zero": 0, "hardware": 213, "long": 0, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [2.0, 2.5, 2.8], "verdict": "no-zero-copy"}
                    },
                    "cpu_one_core_pct": 2.1,
                    "pss_kib": [55000, null, 55000],
                    "atomic_failures": 0
                }
            ]
        }"#;

        let virtual_matrix = r#"{
            "demo_60Hz": [[
                {"name": "kwin", "flags": "plachsdtifvx", "gpu": true, "ready_ui_ms": 173.1, "dma": true, "native": true, "pss_kib": 174687, "app_gpu": true, "unexpected": [], "stopped": true},
                {"name": "cage", "flags": "pdvx", "gpu": true, "ready_ui_ms": 126.1, "dma": true, "native": true, "pss_kib": 48827, "app_gpu": true, "unexpected": [], "stopped": true}
            ]]
        }"#;

        let summary = parse_and_summarize(
            &[compare_json, panel_archive, virtual_matrix],
            RankConfig::default(),
        )
        .unwrap();

        assert_eq!(summary.failures.len(), 2);
        assert_eq!(summary.buckets.verified_direct_scanout.len(), 1);
        assert_eq!(summary.buckets.gpu_composite.len(), 1);
        assert_eq!(summary.buckets.native_window.len(), 2);
        // In NativeWindow, KWin (10/10 protocols) MUST outrank Cage (4/10 protocols)
        // despite Cage's faster ready_ui_ms (126.1 vs 173.1).
        assert_eq!(
            summary.buckets.native_window[0].candidate.compositor,
            "kwin"
        );
        assert_eq!(
            summary.buckets.native_window[0].decided_by,
            DecisionTier::Functional
        );
        // Missing PSS in one phase stays None (never zero-filled).
        assert_eq!(summary.buckets.gpu_composite[0].candidate.resources.pss_mib, None);

        // Ranking JSON ingestion smoke test
        let ranking_json = r#"{
            "winner": null,
            "failed_runs": 0,
            "required_games": 1,
            "margin_ms": 1.0,
            "cases": [{
                "group": 1, "source": 1, "scope": "panel", "output_hz": 120,
                "wl_transform": 0, "candidates": ["kwin.stock", "sway-vk.on"],
                "paired_rounds": 3, "status": "timing", "gaps": [],
                "choice": "sway-vk.on", "features_verified": true, "games_verified": 1
            }]
        }"#;
        let r_summary = parse_and_summarize(&[ranking_json], RankConfig::default()).unwrap();
        assert_eq!(r_summary.overall.len(), 2);
        assert!(r_summary.buckets.verified_direct_scanout.is_empty());
        assert!(r_summary.failures.is_empty());
    }

    #[test]
    fn sorting_is_strictly_transitive_across_overlapping_margins() {
        // Classic non-transitivity trap: A=8.0, B=8.4, C=8.8, D=9.2 with margin=0.5.
        // Precomputed parity band guarantees total ordering and zero panic.
        let docs: Vec<String> = [
            ("sway", 8.0, 6.0),
            ("sway-vk", 8.4, 5.0),
            ("kwin", 8.8, 4.0),
            ("weston", 9.2, 3.0),
        ]
        .iter()
        .map(|(name, p99, watts)| {
            scanout_trial_json(
                "panel",
                name,
                "stock",
                true,
                *p99,
                *p99,
                2.0,
                &format!(r#""power":{{"average_w":{watts}}}"#),
            )
        })
        .collect();
        let refs: Vec<&str> = docs.iter().map(String::as_str).collect();
        let summary = parse_and_summarize(
            &refs,
            RankConfig {
                timing_margin_ms: 0.5,
                require_verified_power: false,
            },
        )
        .unwrap();

        assert_eq!(summary.overall.len(), 4);
        // Anchored at min P99=8.0, parity band is <= 8.5 -> sway (8.0, 6W) and sway-vk (8.4, 5W).
        // Within parity band, sway-vk wins on lower power (5W < 6W).
        // Outside parity band, kwin (8.8) beats weston (9.2) on Tier 2 timing despite weston's 3W power.
        assert_eq!(summary.overall[0].candidate.compositor, "sway-vk");
        assert_eq!(summary.overall[1].candidate.compositor, "sway");
        assert_eq!(summary.overall[2].candidate.compositor, "kwin");
        assert_eq!(summary.overall[3].candidate.compositor, "weston");
    }

    #[test]
    fn scanout_trial_without_flip_trace_is_unconfirmed_not_failed() {
        let direct = scanout_trial_json("panel", "sway-vk", "on", true, 8.1, 8.2, 2.5, "");
        let verified = parse_and_summarize(&[&direct], RankConfig::default()).unwrap();
        assert_eq!(verified.buckets.verified_direct_scanout.len(), 1);

        let untraced = direct.replace(r#""flip_trace":"#, r#""omitted_trace":"#);
        assert_ne!(untraced, direct);
        let unknown = parse_and_summarize(&[&untraced], RankConfig::default()).unwrap();
        assert!(unknown.buckets.verified_direct_scanout.is_empty());
        assert!(unknown.failures.is_empty());
        assert_eq!(unknown.overall[0].candidate.timing.presented, 600);
        assert!(render_markdown(&unknown, ReportLanguage::En).contains("Scanout Unconfirmed"));

        let partial = direct.replace(r#""expected":214"#, r#""expected":213"#);
        assert_ne!(partial, direct);
        let unknown = parse_and_summarize(&[&partial], RankConfig::default()).unwrap();
        assert!(unknown.buckets.verified_direct_scanout.is_empty());
    }

    #[test]
    fn scene_direct_false_or_software_fallback_downgrades_scanout() {
        let mut trial = scanout_trial_json("panel", "sway-vk", "on", true, 8.33, 8.34, 2.5, "");
        trial = trial.replace(r#""scene_direct":[true]"#, r#""scene_direct":[false]"#);
        let summary = parse_and_summarize(&[&trial], RankConfig::default()).unwrap();
        assert!(summary.buckets.verified_direct_scanout.is_empty());
        assert_eq!(summary.buckets.gpu_composite.len(), 1);

        let mut sw_trial = scanout_trial_json("panel", "sway-vk", "on", true, 8.33, 8.34, 2.5, "");
        sw_trial = sw_trial.replace(r#""llvmpipe": 0"#, r#""llvmpipe": 2"#);
        let sw_summary = parse_and_summarize(&[&sw_trial], RankConfig::default()).unwrap();
        assert!(sw_summary.overall[0].candidate.functional.software_fallback);
        assert!(sw_summary.buckets.verified_direct_scanout.is_empty());
    }

    #[test]
    fn renders_concise_chinese_english_and_bilingual_tables() {
        let sway = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.32,
            8.33,
            2.4,
            r#""selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":10.2,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":288.0,"seconds":60.0,"presented":7200}
            }"#,
        );
        let kwin = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            false,
            8.35,
            8.40,
            3.2,
            r#""renderer":"gl","selection":{
                "features":{"full_suite":true,"hdr":true,"controller":true,"menu":true,"plugins":true,"effects":true,"fallback":true},
                "physical_input_measurement":true,
                "input_to_photon_ms":12.1,
                "energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":342.0,"seconds":60.0,"presented":7200}
            }"#,
        );
        let summary = parse_and_summarize(&[&sway, &kwin], RankConfig::default()).unwrap();

        let zh = render_markdown(&summary, ReportLanguage::ZhCn);
        assert!(zh.contains("Odin 3 Wayland 合成器 A/B 对照摘要"));
        assert!(zh.contains("直出已验证"));
        assert!(zh.contains("GPU 合成"));
        assert!(zh.contains("Sway 领先"));
        assert!(zh.contains("4.80 W"));

        let en = render_markdown(&summary, ReportLanguage::En);
        assert!(en.contains("Odin 3 Wayland Compositor A/B Summary"));
        assert!(en.contains("Verified Scanout"));
        assert!(en.contains("GPU Composite"));
        assert!(en.contains("Sway leads"));
        assert!(en.contains("10.2 (phys)"));

        let bi = render_markdown(&summary, ReportLanguage::Bilingual);
        assert!(bi.contains("排名/Rank"));
        assert!(bi.contains("直出已验证/Scanout"));
        assert!(bi.contains("Sway 领先 / Sway leads"));
    }

    #[test]
    fn cli_option_parser_validates_flags() {
        let ok = CliOptions::parse(&["--zh", "--margin-ms", "1.5", "--strict-power", "a.json"])
            .unwrap();
        assert_eq!(ok.lang, ReportLanguage::ZhCn);
        assert!((ok.config.timing_margin_ms - 1.5).abs() < 1e-12);
        assert!(ok.config.require_verified_power);
        assert_eq!(ok.files, vec![PathBuf::from("a.json")]);

        for bad in [
            vec!["--unknown"],
            vec!["--margin-ms"],
            vec!["--margin-ms", "-1"],
            vec!["--margin-ms", "NaN"],
        ] {
            assert!(CliOptions::parse(&bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn mixed_physical_and_submit_latency_warns_and_uses_common_metric() {
        // Sway has physical input_to_photon_ms = 10.0 ms and submit_p95 = 2.0 ms.
        // KWin has NO physical measurement and submit_p95 = 4.0 ms.
        // Ranking must compare them on common submit_p95 (2.0 < 4.0 -> Sway #1)
        // instead of comparing Sway's 10.0 ms physical latency against KWin's 4.0 ms submit wait.
        let sway = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.33,
            8.34,
            2.0,
            r#""selection":{"physical_input_measurement":true,"input_to_photon_ms":10.0,"energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":120.0,"seconds":30.0,"presented":3600}}"#,
        );
        let kwin = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            8.33,
            8.34,
            4.0,
            r#""renderer":"gl""#,
        );
        let summary = parse_and_summarize(
            &[&sway, &kwin],
            RankConfig {
                timing_margin_ms: 0.0,
                require_verified_power: false,
            },
        )
        .unwrap();

        assert_eq!(summary.overall[0].candidate.compositor_kind, CompositorKind::Sway);
        assert!(summary
            .warnings
            .iter()
            .any(|w| w.contains("mixed physical input-to-photon")));
        assert!(summary
            .warnings
            .iter()
            .any(|w| w.contains("shorter than ~60 s")));
    }

    #[test]
    fn missing_timing_and_power_fields_are_not_fabricated() {
        let base = scanout_trial_json("panel", "sway-vk", "on", true, 8.10, 9.10, 2.5, "");
        assert!(base.contains("[8.32, 8.1, 9.1]"));

        let missing_p99 = base.replace("[8.32, 8.1, 9.1]", "[8.32, 8.1, null]");
        let summary = parse_and_summarize(&[&missing_p99], RankConfig::default()).unwrap();
        let c = &summary.overall[0].candidate;
        assert_eq!(c.timing.frametime_p95_ms, Some(8.1));
        assert_eq!(c.timing.frametime_p99_ms, None);
        assert_eq!(c.timing.max_interval_ms, Some(9.1));
        assert!(c.power.average_w.is_none());
        assert!(c.power.joules_per_frame.is_none());
        let md = render_markdown(&summary, ReportLanguage::En);
        assert!(md.contains("8.1 / —"));
        assert!(!md.contains("NaN"));
        assert!(!md.contains("inf"));
        assert!(!md.contains("0.00 W"));

        let missing_p95 = base.replace("[8.32, 8.1, 9.1]", "[8.32, null, 9.1]");
        let s2 = parse_and_summarize(&[&missing_p95], RankConfig::default()).unwrap();
        let c2 = &s2.overall[0].candidate;
        assert_eq!(c2.timing.frametime_p95_ms, None);
        assert_eq!(c2.timing.frametime_p99_ms, Some(9.1));
        let md2 = render_markdown(&s2, ReportLanguage::En);
        assert!(md2.contains("— / 9.1"));
    }

    #[test]
    fn missing_metrics_and_power_cannot_outrank_complete_candidates() {
        let complete = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.10,
            8.20,
            2.5,
            r#""power":{"average_w":5.0}"#,
        );
        let missing_timing = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            8.10,
            8.20,
            2.5,
            r#""renderer":"gl""#,
        )
        .replace("[8.32, 8.1, 8.2]", "[8.32, null, null]");
        let summary =
            parse_and_summarize(&[&complete, &missing_timing], RankConfig::default()).unwrap();
        assert_eq!(
            summary.overall[0].candidate.compositor_kind,
            CompositorKind::Sway
        );
        assert_eq!(
            summary.overall[0].decided_by,
            DecisionTier::FrametimeAndLatency
        );

        let no_power = scanout_trial_json("panel", "sway-vk", "on", true, 8.10, 8.20, 2.5, "");
        let with_power = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            true,
            8.10,
            8.20,
            2.5,
            r#""renderer":"gl","power":{"average_w":4.0}"#,
        );
        let power_summary =
            parse_and_summarize(&[&no_power, &with_power], RankConfig::default()).unwrap();
        assert!(power_summary.overall[0].in_timing_parity_band);
        assert!(power_summary.overall[1].in_timing_parity_band);
        assert_eq!(
            power_summary.overall[0].candidate.compositor_kind,
            CompositorKind::KWin
        );
        assert_eq!(power_summary.overall[0].decided_by, DecisionTier::PowerDraw);
    }

    #[test]
    fn direct_scanout_regression_from_full_through_menu_to_resumed_downgrades() {
        // Scanout trial: phase counters regress in "resumed" even though the
        // physical evidence verdict still claims primary-consistent.
        let direct = scanout_trial_json("panel", "sway-vk", "on", true, 8.10, 8.20, 2.5, "");
        let regressed = direct.replace("\"zero\": 214", "\"zero\": 0");
        assert_ne!(regressed, direct);
        let summary = parse_and_summarize(&[&regressed], RankConfig::default()).unwrap();
        assert!(summary.buckets.verified_direct_scanout.is_empty());
        assert_eq!(summary.buckets.gpu_composite.len(), 1);
        assert!(!summary.overall[0].candidate.functional.verified_direct_scanout);

        // Compare summary: full is zero-copy verified, resumed regresses back to
        // zero=0 while lying about recovered_runs / consistent_runs.
        let compare_regressed = r#"{
            "groups": [{
                "conditions": {"scope": "panel", "workload": "guide", "output_hz": 120, "wl_transform": 0, "trace": "on"},
                "rows": [{
                    "compositor": "sway-vk", "variant": "on", "runs": 3,
                    "submitted": 1800, "presented": 1800, "zero_copy": 1200,
                    "recovered_runs": 3,
                    "pacing": {"interval_ms": [8.32, 8.33, 8.34], "max_interval_ms": 8.40, "long": 0},
                    "phases": {
                        "full": {"submitted": 444, "presented": 444, "zero": 444, "consistent_runs": 3, "trace_runs": 3, "aligned_frames": 444, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [2.0, 2.5, 2.8]},
                        "menu": {"submitted": 318, "presented": 318, "zero": 0, "consistent_runs": 0, "trace_runs": 3, "aligned_frames": 318, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [1.5, 2.0, 2.2]},
                        "resumed": {"submitted": 642, "presented": 642, "zero": 0, "consistent_runs": 3, "trace_runs": 3, "aligned_frames": 642, "interval_ms": [8.32, 8.33, 8.34], "latency_ms": [2.0, 2.6, 2.9]}
                    }
                }]
            }],
            "failures": [],
            "warnings": []
        }"#;
        let c_summary =
            parse_and_summarize(&[compare_regressed], RankConfig::default()).unwrap();
        assert!(c_summary.buckets.verified_direct_scanout.is_empty());
        assert_eq!(c_summary.buckets.gpu_composite.len(), 1);

        let compare_ok = compare_regressed.replace(
            "\"zero\": 0, \"consistent_runs\": 3",
            "\"zero\": 642, \"consistent_runs\": 3",
        );
        assert_ne!(compare_ok, compare_regressed);
        let ok_summary = parse_and_summarize(&[&compare_ok], RankConfig::default()).unwrap();
        assert_eq!(ok_summary.buckets.verified_direct_scanout.len(), 1);

        // Panel archive: full verified, resumed regressed -> never verified scanout.
        let panel_regressed = r#"{
            "brightness_restored": true,
            "runs": [{
                "compositor": "sway", "variant": "on", "output_hz": 120,
                "totals": {"submitted": 600, "presented": 600, "zero_copy": 400},
                "phases": {
                    "full": {"presented": 148, "zero": 148, "hardware": 148, "verdict": "primary-consistent",
                             "observations": 4, "planes": [[47,"XR30",8,"0x0500000000000001",1920,1080,1080,1920]],
                             "flips": {"state":"aligned","matched":148,"expected":148,
                                       "snapshots":4,"duplicate":0,"framebuffers":3,"requested_rotation":[8]}},
                    "menu": {"presented": 106, "zero": 0, "hardware": 106, "verdict": "no-zero-copy"},
                    "resumed": {"presented": 214, "zero": 0, "hardware": 214, "verdict": "primary-consistent",
                                "observations": 4, "planes": [[47,"XR30",8,"0x0500000000000001",1920,1080,1080,1920]],
                                "flips": {"state":"aligned","matched":214,"expected":214,
                                          "snapshots":4,"duplicate":0,"framebuffers":3,"requested_rotation":[8]}}
                }
            }]
        }"#;
        let p_summary =
            parse_and_summarize(&[panel_regressed], RankConfig::default()).unwrap();
        assert!(p_summary.buckets.verified_direct_scanout.is_empty());
        assert_eq!(p_summary.buckets.gpu_composite.len(), 1);

        let panel_ok = panel_regressed.replace(
            r#""zero": 0, "hardware": 214"#,
            r#""zero": 214, "hardware": 214"#,
        );
        let p_summary = parse_and_summarize(&[&panel_ok], RankConfig::default()).unwrap();
        assert_eq!(p_summary.buckets.verified_direct_scanout.len(), 1);
    }

    #[test]
    fn panel_archive_requires_primary_observations_and_consistent_claimed_trace() {
        let primary = r#","observations":3,"planes":[[47,"XR30",8,"0x0500000000000001",1920,1080,1080,1920]]"#;
        let trace = r#","flips":{"state":"aligned","matched":4,"expected":4,"snapshots":3,"duplicate":0,
                                 "framebuffers":2,"requested_rotation":[8]}"#;
        let is_verified = |primary: &str, trace: &str| {
            let archive = format!(
                r#"{{"brightness_restored":true,"runs":[{{
                    "compositor":"sway-vk","output_hz":120,
                    "totals":{{"submitted":4,"presented":4,"zero_copy":4}},
                    "phases":{{"full":{{"presented":4,"zero":4,"hardware":4,
                                      "verdict":"primary-consistent"{primary}{trace}}}}}
                }}]}}"#
            );
            let summary = parse_and_summarize(&[&archive], RankConfig::default()).unwrap();
            !summary.buckets.verified_direct_scanout.is_empty()
        };
        assert!(is_verified(primary, trace));
        assert!(!is_verified(primary, ""));
        assert!(!is_verified("", trace));
        assert!(!is_verified(&primary.replace(r#""observations":3"#, r#""observations":2"#), trace));
        let ambiguous_plane = primary.replace(
            "1920]]",
            r#"1920],[48,"XR30",8,"0x0500000000000001",1920,1080,1080,1920]]"#,
        );
        assert!(!is_verified(&ambiguous_plane, trace));

        for (from, to) in [
            (r#""expected":4"#, r#""expected":5"#),
            (r#""snapshots":3"#, r#""snapshots":2"#),
            (r#""state":"aligned""#, r#""state":"unconfirmed""#),
            (r#""framebuffers":2"#, r#""framebuffers":1"#),
            (r#""requested_rotation":[8]"#, r#""requested_rotation":[2]"#),
        ] {
            assert!(!is_verified(primary, &trace.replace(from, to)), "{from} -> {to}");
        }
        assert!(!is_verified(primary, r#","flips":null"#));
    }

    #[test]
    fn malformed_json_and_ndjson_fail_closed() {
        for bad in [
            "",
            "{",
            r#"{"groups":[],"failures":[]"#,
            r#"{"a":NaN}"#,
            r#"{"a":Infinity}"#,
            r#"{"a":"\u+123"}"#,
            r#"{"a":1,"a":2}"#,
            "{}\n{",
        ] {
            assert!(
                parse_and_summarize(&[bad], RankConfig::default()).is_err(),
                "expected fail-closed error for {bad:?}"
            );
        }

        let sway = scanout_trial_json("panel", "sway-vk", "on", true, 8.10, 8.20, 2.5, "");
        let kwin = scanout_trial_json(
            "panel",
            "kwin",
            "stock",
            false,
            8.10,
            8.20,
            2.5,
            r#""renderer":"gl""#,
        );
        let sway_line = sway.replace('\n', " ");
        let kwin_line = kwin.replace('\n', " ");

        // Valid NDJSON (one document per line, blank lines ignored).
        let ndjson = format!("{sway_line}\n\n{kwin_line}\n");
        let summary = parse_and_summarize(&[&ndjson], RankConfig::default()).unwrap();
        assert_eq!(summary.overall.len(), 2);
        assert_eq!(summary.buckets.verified_direct_scanout.len(), 1);

        // One malformed line in the middle fails closed instead of skipping.
        let broken = format!("{sway_line}\n{{not valid json}}\n{kwin_line}\n");
        assert!(parse_and_summarize(&[&broken], RankConfig::default()).is_err());
        let non_object = format!("{sway_line}\n[1,2]\n");
        assert!(parse_and_summarize(&[&non_object], RankConfig::default()).is_err());

        // Start/end envelope, wrapped trial rows, error rows and brightness mismatch.
        let wrapped = format!(
            "{{\"start\":true,\"brightness\":80}}\n{{\"trial\":{sway_line}}}\n{{\"error\":7,\"opt\":\"kwin --wayland\"}}\n{{\"end\":true,\"brightness\":20}}\n"
        );
        let wrapped_summary =
            parse_and_summarize(&[&wrapped], RankConfig::default()).unwrap();
        assert_eq!(wrapped_summary.overall.len(), 1);
        assert_eq!(wrapped_summary.failures.len(), 1);
        assert_eq!(wrapped_summary.failures[0].compositor, "kwin");
        assert_eq!(wrapped_summary.failures[0].exit_code, Some(7));
        assert!(wrapped_summary
            .warnings
            .iter()
            .any(|w| w.contains("brightness differs")));
    }

    #[test]
    fn nan_and_infinity_are_sanitized_from_metrics_and_rendering() {
        assert_eq!(fmt_num(f64::NAN), "—");
        assert_eq!(fmt_num(f64::INFINITY), "—");
        assert_eq!(median_opt([1e308, 1e308].into_iter()), Some(1e308));
        assert_eq!(
            max_opt([f64::NAN, f64::INFINITY, 2.0].into_iter()),
            Some(2.0)
        );
        assert_eq!(AscOptF64(Some(f64::NAN)), AscOptF64(None));
        assert_eq!(AscOptF64(Some(f64::INFINITY)), AscOptF64(None));

        // Extreme but finite JSON energy must never derive Infinity/NaN power.
        let extreme = scanout_trial_json(
            "panel",
            "sway-vk",
            "on",
            true,
            8.10,
            8.20,
            2.5,
            r#""selection":{"energy":{"scope":"whole_system","window":"independent_steady","matched_window":true,"controls_verified":true,"joules":1e308,"seconds":1e-200,"presented":1}}"#,
        );
        let summary = parse_and_summarize(&[&extreme], RankConfig::default()).unwrap();
        let power = &summary.overall[0].candidate.power;
        assert!(power.average_w.is_none());
        assert!(power.joules_per_frame.is_some_and(|v| v.is_finite()));
        let md = render_markdown(&summary, ReportLanguage::En);
        assert!(!md.contains("NaN"));
        assert!(!md.contains("inf"));
    }

    fn plane_row(t_ns: u64, plane: u32, fields: &str) -> String {
        format!(r#"{{"t_ns":{t_ns},"plane":{plane},"crtc":118{fields}}}"#)
    }

    #[test]
    fn plane_batches_accept_aliases_and_contiguous_multiplane_samples() {
        let rows = [
            plane_row(10, 47, r#","sample_ts_ns":10,"fb":201,"fb_id":201"#),
            plane_row(11, 48, r#","sample_ts_ns":10,"fb_id":202"#),
            plane_row(21, 47, r#","sample_ts_ns":20,"fb":203"#),
        ];
        let batches = parse_plane_observations_ndjson(&rows.join("\n")).unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!((batches[0].len(), batches[1].len()), (2, 1));
        assert_eq!((batches[0][0].fb, batches[0][1].fb, batches[1][0].fb), (201, 202, 203));
    }

    #[test]
    fn plane_batches_reject_conflicting_framebuffer_aliases() {
        for fields in [r#","fb":201,"fb_id":202"#, r#","fb":201,"fb_id":null"#] {
            assert!(parse_plane_observations_ndjson(&plane_row(10, 47, fields)).is_err());
        }
    }

    #[test]
    fn plane_batches_reject_reordered_reused_or_mixed_markers() {
        let first = plane_row(10, 47, r#","sample_ts_ns":10"#);
        let second = plane_row(20, 48, r#","sample_ts_ns":20"#);
        let reused = plane_row(30, 49, r#","sample_ts_ns":10"#);
        let legacy = plane_row(11, 48, "");
        for rows in [
            vec![first.as_str(), second.as_str(), reused.as_str()],
            vec![second.as_str(), first.as_str()],
            vec![first.as_str(), legacy.as_str()],
            vec![legacy.as_str(), first.as_str()],
        ] {
            let raw = rows.join("\n");
            assert!(parse_plane_observations_ndjson(&raw).is_err());
        }
        assert!(parse_plane_observations_ndjson(&plane_row(10, 47, r#","sample_ts_ns":null"#)).is_err());
    }

    #[test]
    fn plane_batches_keep_unmarked_repeat_and_time_gap_boundaries() {
        let rows = [
            plane_row(10, 47, ""),
            plane_row(11, 48, ""),
            plane_row(12, 47, ""),
            plane_row(2_000_013, 48, ""),
        ];
        let batches = parse_plane_observations_ndjson(&rows.join("\n")).unwrap();
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 1, 1]);
    }

    #[test]
    fn compare_requires_independent_run_counts_and_full_trace_coverage() {
        let is_verified = |trace: &str, evidence: &str| {
            let report = format!(
                r#"{{"groups":[{{"conditions":{{"scope":"panel","trace":"{trace}"}},"rows":[{{
                    "compositor":"sway-vk","runs":1,"presented":4,"zero_copy":4,
                    "phases":{{"full":{{"presented":4,"zero":4,"hardware":4{evidence}}}}}
                }}]}}],"failures":[]}}"#
            );
            let summary = parse_and_summarize(&[&report], RankConfig::default()).unwrap();
            assert!(summary.failures.is_empty());
            !summary.buckets.verified_direct_scanout.is_empty()
        };
        let coverage = r#","trace_runs":1,"aligned_frames":4"#;
        let consistency = r#","consistent_runs":1"#;
        let complete = format!("{consistency}{coverage}");
        assert!(is_verified("on", &complete));
        assert!(!is_verified("off", consistency));
        assert!(!is_verified("off", &complete));
        assert!(!is_verified("on", consistency));
        assert!(!is_verified("on", coverage));
        assert!(!is_verified("on", &complete.replace(r#""aligned_frames":4"#, r#""aligned_frames":3"#)));
    }

    #[test]
    fn flip_alignment_rejects_ambiguous_adjacent_framebuffers() {
        let all = [
            (1, 10_000_000), (2, 18_333_000), (3, 26_666_000), (4, 35_000_000), (5, 43_333_000),
        ];
        let without_second = [all[0], all[2], all[3], all[4]];
        // Same synthetic timeline and samples as Python's
        // test_flip_snapshot_requires_unique_client_explanation.
        let trace = |second, extra: &str| {
            let attrs = [(47, 201, 8), second, (47, 202, 8), (47, 201, 8), (47, 202, 8)];
            let log = all.iter()
                .zip(attrs)
                .map(|(&(seq, at), (plane, fb, rot))| {
                    format!("Odin flip {seq} {at} 118 {plane} {fb} {rot}\n")
                })
                .collect::<Vec<_>>()
                .concat();
            parse_flips(&(log + extra))
        };
        let flips = trace((47, 201, 8), "");
        let records = [(14_000_000, 201), (28_000_000, 202), (36_000_000, 201)].map(|(t_ns, fb)| {
            vec![PlaneObservation {
                t_ns,
                crtc: 118,
                panel_crtc: 118,
                plane: 47,
                plane_type: "primary".to_owned(),
                fb,
                stable: true,
                rotation_mask: 8,
            }]
        });
        // The first sample could be flip 1 or 2, even if flip 2 belongs
        // to a different client and therefore has no feedback in our input.
        for feedback in [all.as_slice(), without_second.as_slice()] {
            let result = join_flips(&records, feedback, &flips, 120);
            assert_eq!(result.matched, feedback.len());
            assert_eq!(result.snapshots, 2);
            assert_eq!(result.state, FlipAlignmentState::Unconfirmed);
        }
        // A distinct FB, plane or rotation rules out the intervening completion.
        for other in [(47, 203, 8), (48, 201, 8), (47, 201, 2)] {
            let result = join_flips(&records, &without_second, &trace(other, ""), 120);
            assert_eq!(result.snapshots, 3);
            assert_eq!(result.state, FlipAlignmentState::Aligned);
        }
        for extra in [
            "Odin flip 2 18333000 118 47 204 8\n",
            "Odin flip 20 18333000 118 48 204 8\n",
        ] {
            let result = join_flips(&records, &without_second, &trace((47, 203, 8), extra), 120);
            assert_eq!(result.snapshots, 2);
            assert_eq!(result.state, FlipAlignmentState::Unconfirmed);
        }

        let two_outputs = trace((47, 203, 8), concat!(
            "Odin flip 1 10000000 119 47 201 8\n",
            "Odin flip 2 18333000 119 47 201 8\n",
        ));
        let result = join_flips(&records, &without_second, &two_outputs, 120);
        assert_eq!((result.state, result.matched, result.snapshots), (FlipAlignmentState::Aligned, 4, 3));

        let mut mixed = records.clone();
        mixed[1][0].panel_crtc = 119;
        mixed[1][0].crtc = 119;
        let result = join_flips(&mixed, &without_second, &two_outputs, 120);
        assert_eq!((result.state, result.matched, result.snapshots), (FlipAlignmentState::Incomplete, 0, 0));

        let result = join_flips(&records, &without_second, &parse_flips(""), 120);
        assert_eq!((result.state, result.matched, result.snapshots), (FlipAlignmentState::Incomplete, 0, 0));
        assert_eq!(
            join_flips(&records, &without_second, &two_outputs, 0).state,
            FlipAlignmentState::Incomplete,
        );
    }

    #[test]
    fn parse_flips_and_join_flips_align_presentation_with_planes() {
        let log = "\
            [DRM] Odin flip 100 10000000000 118 47 201 8\n\
            [DRM] Odin flip 101 10008333000 118 47 202 8\n\
            [DRM] Odin flip 102 10016666000 118 47 201 8\n\
            [DRM] Odin flip 103 10025000000 118 47 202 8\n";
        let flips = parse_flips(log);
        assert_eq!(flips.len(), 4);

        let planes_ndjson = "\
            {\"t_ns\":10001000000,\"sample_ts_ns\":10001000000,\"plane\":47,\"type\":\"primary\",\"crtc\":118,\"panel_crtc\":118,\"fb_id\":201,\"stable\":true,\"rotation_mask\":8}\n\
            {\"t_ns\":10009000000,\"sample_ts_ns\":10009000000,\"plane\":47,\"type\":\"primary\",\"crtc\":118,\"panel_crtc\":118,\"fb_id\":202,\"stable\":true,\"rotation_mask\":8}\n\
            {\"t_ns\":10017000000,\"sample_ts_ns\":10017000000,\"plane\":47,\"type\":\"primary\",\"crtc\":118,\"panel_crtc\":118,\"fb_id\":201,\"stable\":true,\"rotation_mask\":8}\n";
        let records = parse_plane_observations_ndjson(planes_ndjson).unwrap();
        assert_eq!(records.len(), 3);

        let feedback = vec![
            (100, 10_000_000_000),
            (101, 10_008_333_000),
            (102, 10_016_666_000),
            (103, 10_025_000_000),
        ];
        let aligned = join_flips(&records, &feedback, &flips, 120);
        assert_eq!(aligned.state, FlipAlignmentState::Aligned);
        assert_eq!(aligned.matched, 4);
        assert_eq!(aligned.expected, 4);
        assert_eq!(aligned.snapshots, 3);
        assert_eq!(aligned.framebuffers, 2);
        assert_eq!(aligned.planes, vec![47]);
        assert_eq!(aligned.requested_rotation, vec![8]);

        // Duplicate flip record -> Conflicting.
        let dup_log = format!("{log}[DRM] Odin flip 101 10008333000 118 47 202 8\n");
        let dup_flips = parse_flips(&dup_log);
        let conflict = join_flips(&records, &feedback, &dup_flips, 120);
        assert_eq!(conflict.state, FlipAlignmentState::Conflicting);
        assert_eq!(conflict.duplicate, 1);

        // Fewer than 3 plane samples -> Incomplete.
        let incomplete = join_flips(&records[..2], &feedback, &flips, 120);
        assert_eq!(incomplete.state, FlipAlignmentState::Incomplete);

        // Wrong rotation mask in plane sample -> Unconfirmed.
        let mut wrong_rot = records.clone();
        wrong_rot[1][0].rotation_mask = 1;
        let unconfirmed = join_flips(&wrong_rot, &feedback, &flips, 120);
        assert_eq!(unconfirmed.state, FlipAlignmentState::Unconfirmed);
    }
}
