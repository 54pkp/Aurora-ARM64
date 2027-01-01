//! Query a single bounded snapshot which the bundled Sway froze when the
//! Aurora menu was mapped. Never infer scanout from the renderer, GPU or FPS.
use super::ipc;
use crate::bigpicture::system::{
    CurrentOutputDensityReadback, DensityOutputTarget, DrmDensityRead,
    OutputDensityUnavailableReason, read_current_drm_density,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};

#[derive(Deserialize, Debug, PartialEq, Eq, Clone, Copy)]
struct Record {
    version: u8,
    frames: u8,
    hardware: u8,
    direct: u8,
    zero_copy: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    NoFrames,
    Virtual(u8),
    Incomplete,
    Output { frames: u8, confirmed: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputSummary {
    pub view: Option<View>,
    pub internal_active: bool,
    pub external_active: bool,
    pub virtual_active: bool,
    pub active_connector: Option<String>,
    pub refresh_mhz: Option<u32>,
    pub hdr: Option<bool>,
}

fn powered_output(data: &Value, virtual_output: bool) -> Option<&Value> {
    let name = if virtual_output { "HEADLESS-1" } else { "DSI-1" };
    // Check identity before filtering lifecycle flags. A stale duplicate
    // or an unknown power state cannot confirm either presentation path.
    let outputs = data.as_array()?;
    // A mixed virtual/physical topology is not isolated per-output proof.
    if outputs.iter().any(|o| o["active"] != false && o["power"] != false
        && o["name"].as_str().is_none_or(|n| virtual_name(n) != virtual_output)) {
        return None;
    }
    let mut matches = outputs.iter().filter(|x| x["name"] == name);
    let single = matches.next()?;
    if matches.next().is_some() || single["active"] != true || single["power"] != true {
        return None;
    }
    Some(single)
}

// Sway reports mode refresh in mHz. Neither logical dimensions nor the
// buffer transform identifies the mode, and this snapshot has no FPS clock.
fn panel_hz(data: &Value) -> Option<String> {
    let mode = powered_output(data, false)?.get("current_mode")?;
    let mhz = i32::try_from(mode.get("refresh")?.as_u64()?).ok()?;
    if mhz == 0 {
        return None;
    }
    let rate = format!("{}.{:03}", mhz / 1000, mhz % 1000);
    Some(format!("{} Hz", rate.trim_end_matches('0').trim_end_matches('.')))
}

fn parse(data: &Value, virtual_output: bool) -> Option<View> {
    let single = powered_output(data, virtual_output)?;
    let evidence = single.get("aurora_before_menu")?;
    let r: Record = serde_json::from_value(evidence.clone()).ok()?;
    if r.version != 1 || r.frames > 120 || r.direct > r.frames || r.hardware > r.frames || r.zero_copy > r.direct.min(r.hardware)
    {
        return None;
    }
    // A tagged Xwayland report must satisfy the strict join; do not fall
    // back to the legacy counters if that independent proof is absent or bad.
    if let Some(per_frame) = evidence.get("xwayland_per_frame") {
        if virtual_output {
            return None;
        }
        let confirmed = r.hardware == r.frames
            && r.direct == r.frames
            && r.zero_copy == r.frames
            && mode_refresh_mhz(single).is_some_and(|mhz| {
                super::ab_report::xwayland_report_frames(&per_frame.to_string(), mhz)
                    == Some(u64::from(r.frames))
            });
        return Some(if confirmed {
            View::Output { frames: r.frames, confirmed: r.frames }
        } else {
            View::Incomplete
        });
    }
    Some(if virtual_output {
        if r.hardware > 0 || r.direct > 0 || r.zero_copy > 0 {
            return None;
        }
        View::Virtual(r.frames)
    } else if r.frames == 0 {
        View::NoFrames
    } else if r.hardware != r.frames || r.direct != 0 || r.zero_copy != 0 {
        // These are marginal totals, not a frame-by-frame attribution. Do not
        // let an aggregate-only 120/120 light up the UI as hardware-direct.
        View::Incomplete
    } else {
        View::Output { frames: r.frames, confirmed: 0 }
    })
}

fn virtual_name(name: &str) -> bool {
    ["HEADLESS-", "WL-", "X11-", "VIRTUAL-"].iter().any(|prefix| name.starts_with(*prefix))
}

fn sane_output_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn mode_refresh_mhz(output: &Value) -> Option<u32> {
    let raw = output.get("current_mode")?.get("refresh")?.as_u64()?;
    let mhz = i32::try_from(raw).ok()?;
    (mhz > 0).then_some(mhz as u32)
}

/// Only public compositor mode metadata, not the logical rect, a game buffer,
/// a saved preference, or evidence that a frame was presented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CurrentOutputMode {
    pub(crate) connector: String,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) refresh_mhz: u32,
}

pub(super) fn current_mode_fields(output: &Value) -> Option<(u32, u32, Option<u32>)> {
    let mode = output.get("current_mode")?;
    let dimension = |k: &str| u32::try_from(mode.get(k)?.as_u64()?).ok().filter(|n| (1..=16384).contains(n));
    Some((dimension("width")?, dimension("height")?, mode_refresh_mhz(output)))
}

// Connector and power are explicit compositor metadata, independent of the
// nominal mode. Do not select a connector from two active entries, an
// unknown lifecycle, or even an inactive duplicate of the selected name.
fn unique_powered_physical_output(data: &Value) -> Option<&Value> {
    let outputs = data.as_array()?;
    let mut active = outputs.iter().filter(|o| o["active"] != false);
    let selected = active.next()?;
    if active.next().is_some() || selected["active"] != true || selected["power"] != true {
        return None;
    }
    let name = selected["name"].as_str().filter(|name| sane_output_name(name))?;
    if !["DSI-", "eDP-", "DP-", "HDMI-", "DVI-", "VGA-"].iter().any(|p| name.starts_with(p))
        || outputs.iter().filter(|o| o["name"].as_str() == Some(name)).count() != 1
    { return None; }
    Some(selected)
}

fn physical_output_mode(output: &Value) -> Option<CurrentOutputMode> {
    let (width_px, height_px, refresh_mhz) = current_mode_fields(output)?;
    Some(CurrentOutputMode {
        connector: output.get("name")?.as_str()?.to_owned(),
        width_px, height_px, refresh_mhz: refresh_mhz?,
    })
}

fn current_output_mode(data: &Value) -> Option<CurrentOutputMode> {
    physical_output_mode(unique_powered_physical_output(data)?)
}

/// Negative nominal-mode evidence is distinct from a failed query. Only a
/// complete, explicitly classified topology can say why no Hz is available.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MissingNominalMode {
    NoUniqueOutput,
    MissingMode { connector: String, node_id: Option<u64> },
}

fn missing_nominal_mode(data: &Value) -> Option<MissingNominalMode> {
    let outputs = data.as_array()?;
    // A malformed or unknown lifecycle is not proof of a missing output.
    if outputs.iter().any(|o| o["active"].as_bool().is_none()) { return None; }
    let mut active = outputs.iter().filter(|o| o["active"] == true);
    let Some(selected) = active.next() else { return Some(MissingNominalMode::NoUniqueOutput); };
    if active.next().is_some() { return Some(MissingNominalMode::NoUniqueOutput); }
    if !selected["power"].as_bool()? { return Some(MissingNominalMode::NoUniqueOutput); }
    let name = selected["name"].as_str().filter(|name| sane_output_name(name))?;
    if !["DSI-", "eDP-", "DP-", "HDMI-", "DVI-", "VGA-"].iter().any(|p| name.starts_with(p))
        || outputs.iter().filter(|o| o["name"].as_str() == Some(name)).count() != 1
    { return Some(MissingNominalMode::NoUniqueOutput); }
    if current_mode_fields(selected).and_then(|(_, _, rate)| rate).is_none() {
        return Some(MissingNominalMode::MissingMode { connector: name.to_owned(),
            node_id: selected.get("id").and_then(Value::as_u64) });
    }
    None
}

fn joined_missing_nominal_mode(before: &Value, after: &Value,
    before_ns: u64, after_ns: u64, floor_ns: u64) -> Option<MissingNominalMode> {
    if after_ns < before_ns || before_ns < floor_ns { return None; }
    let first = missing_nominal_mode(before)?;
    let second = missing_nominal_mode(after)?;
    (first == second).then_some(second)
}

/// Displayed physical axis order for the Properties resolution readout only.
/// Keep CurrentOutputMode in native KMS order for every other consumer.
#[cfg(test)]
fn property_display_size(data: &Value) -> Option<(u32, u32)> {
    let selected = unique_powered_physical_output(data)?;
    property_axes(&physical_output_mode(selected)?, selected)
}

fn property_axes(raw: &CurrentOutputMode, selected: &Value) -> Option<(u32, u32)> {
    // Only a verified physical mode and the transform from that same output
    // describe its displayed axis order; never use the scaled logical rect.
    match selected.get("transform")?.as_str()? {
        "normal" | "180" | "flipped" | "flipped-180" => Some((raw.width_px, raw.height_px)),
        "90" | "270" | "flipped-90" | "flipped-270" => Some((raw.height_px, raw.width_px)),
        _ => None,
    }
}

// Exactly one explicit powered native physical output can identify the
// composited target. Unknown/mixed/duplicate outputs are never inferred.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayTarget {
    mode: CurrentOutputMode,
    // When exposed by the compositor this is an observed output node ID,
    // not a fabricated activation-generation or a saved preference.
    node_id: Option<u64>,
}

// Native version 1 presentation receipt. This is not the before-menu
// history, the UI refresh rate, or a fabricated activation identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LivePresentation { activation: u64, commit_seq: u32, present_ns: u64, direct: Option<bool> }

impl LivePresentation {
    fn parse(value: &Value) -> Option<Self> {
        if value.get("version")?.as_u64()? != 1 { return None; }
        let activation = value.get("activation")?.as_u64()?;
        if activation == 0 { return None; }
        let commit_seq = u32::try_from(value.get("commit_seq")?.as_u64()?).ok()?;
        let present_ns = value.get("present_ns")?.as_u64()?;
        let direct = match value.get("direct")? {
            Value::Null => None,
            Value::Bool(value) => Some(*value),
            _ => return None,
        };
        if direct.is_some() && present_ns == 0 { return None; }
        if direct.is_none() && (commit_seq != 0 || present_ns != 0) { return None; }
        Some(Self { activation, commit_seq, present_ns, direct })
    }

    fn follows(self, earlier: Self) -> bool {
        if self.activation != earlier.activation { return false; }
        // The native publisher initializes the generation with null/0/0,
        // then emits a genuine first presentation (whose wrapping seq may be 0).
        match (earlier.direct, self.direct) {
            (None, Some(_)) => return self.present_ns > 0,
            (Some(_), None) => return false,
            _ => {},
        }
        let delta = self.commit_seq.wrapping_sub(earlier.commit_seq);
        if delta == 0 { return self == earlier; }
        // u32 compositor serial arithmetic: a half-range or reverse serial
        // is ambiguous; advancing commits must also advance presentation time.
        delta < (1 << 31) && self.present_ns > earlier.present_ns
    }
}

/// One completed native DRM flip on one output, not proof that a particular
/// surface/swapchain requested it or that changing an Aurora preference worked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrmOutputFlip {
    pub output_node: u64,
    pub activation: u64,
    pub commit_seq: u32,
    pub present_ns: u64,
    pub asynchronous: bool,
}

impl DrmOutputFlip {
    fn join(output_node: u64, scene: LivePresentation, seq: u32, at: u64, asynchronous: bool) -> Option<Self> {
        // Zero is a valid wrapped commit serial; zero time or an uncompleted
        // scene is not. Direct scanout by itself says nothing about tearing.
        if output_node == 0 || scene.activation == 0 || scene.direct.is_none() || at == 0 ||
            scene.commit_seq != seq || scene.present_ns != at { return None; }
        Some(Self { output_node, activation: scene.activation, commit_seq: seq, present_ns: at, asynchronous })
    }
}

fn drm_output_flip(outputs: &Value, observed: &DisplayObservation) -> Option<DrmOutputFlip> {
    let out = outputs.as_array()?.iter().find(|o| o["name"].as_str() == Some(observed.target.mode.connector.as_str()))?;
    let raw = out.get("aurora_drm_output_flip")?;
    if raw.get("version")?.as_u64()? != 1 { return None; }
    DrmOutputFlip::join(observed.target.node_id?, observed.live?,
        u32::try_from(raw.get("commit_seq")?.as_u64()?).ok()?, raw.get("present_ns")?.as_u64()?,
        raw.get("async")?.as_bool()?)
}

/// Applied DSI color mapping on one completed KMS buffer. This is neither
/// an optical measurement nor the saved/requested policy or panel capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DsiAppliedMode { NativePq, StandardPq, Auto }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DsiFrame {
    node: u64, epoch: u64, seq: u32, ns: u64, mode: DsiAppliedMode,
}

impl DsiFrame {
    fn follows(self, old: Self) -> bool {
        if self.node != old.node || self.epoch != old.epoch { return false; }
        let delta = self.seq.wrapping_sub(old.seq);
        if delta == 0 { self == old }
        else { delta < 1 << 31 && self.ns > old.ns }
    }

    fn remaining(self, clock: u64, floor: u64) -> Option<Duration> {
        if self.ns <= self.epoch || self.ns < floor { return None; }
        DISPLAY_PRESENT_TTL.checked_sub(Duration::from_nanos(clock.checked_sub(self.ns)?))
            .filter(|left| !left.is_zero())
    }
}

fn dsi_frame(outputs: &Value, observed: &DisplayObservation) -> Option<DsiFrame> {
    if observed.target.mode.connector != "DSI-1" { return None; }
    let out = outputs.as_array()?.iter().find(|o| o["name"].as_str() == Some("DSI-1"))?;
    let flip = out.get("aurora_drm_output_flip")?;
    let raw = flip.get("dsi_color")?;
    if flip.get("version")?.as_u64()? != 1 || raw.get("version")?.as_u64()? != 1 { return None; }
    flip.get("async")?.as_bool()?; // must be a real v1 DRM flip, either sync mode
    let node = raw.get("output_id")?.as_u64()?;
    let epoch = raw.get("activation")?.as_u64()?;
    let seq = u32::try_from(flip.get("commit_seq")?.as_u64()?).ok()?;
    let ns = flip.get("present_ns")?.as_u64()?;
    if node == 0 || node != observed.target.node_id? || epoch == 0 || ns <= epoch { return None; }
    // The isolated native-color chain predates aurora_live_output. It has its
    // own real mode/master generation. If both contracts exist they must
    // agree on the physical direct frame; their epoch namespaces are distinct.
    if observed.live.is_some_and(|p| p.direct != Some(true) || p.commit_seq != seq || p.present_ns != ns) {
        return None;
    }
    let mode = match raw.get("mapping")?.as_str()? {
        "native-pq" => DsiAppliedMode::NativePq,
        "standard-pq" => DsiAppliedMode::StandardPq,
        "auto" => DsiAppliedMode::Auto,
        _ => return None,
    };
    // Sway's flag is derived from an applied output image description.
    // The native paths reject that description; the standard path requires
    // PQ/BT.2020. A lone flag cannot nominate any mapping.
    if observed.hdr.is_some_and(|hdr| hdr != (mode == DsiAppliedMode::StandardPq)) { return None; }
    Some(DsiFrame { node, epoch, seq, ns, mode })
}

// This sibling is an authenticated game attachment -> physical presentation
// series, not the output clock. Never append one poll to another: a missing
// attachment or epoch boundary cannot produce a fabricated long interval.
const GAME_PRESENT_TTL_NS: u64 = 2_000_000_000;
const GAME_PRESENT_CAP: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GameStamp { source: u64, commit: u32, ns: u64 }

impl GameStamp {
    fn later(self, earlier: Self) -> bool {
        let delta = self.commit.wrapping_sub(earlier.commit);
        self.source > earlier.source && self.ns > earlier.ns && (1..(1u32 << 31)).contains(&delta)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GameSeries {
    activation: u64,
    resource: u32,
    output: u32,
    epoch: u64,
    observed_ns: u64,
    frames: Vec<GameStamp>,
}

impl GameSeries {
    fn parse(raw: &Value, activation: u64, observed_ns: u64) -> Option<Self> {
        let resource = u32::try_from(raw.get("resource_epoch")?.as_u64()?).ok()?;
        let output = u32::try_from(raw.get("output_generation")?.as_u64()?).ok()?;
        let epoch = raw.get("series_epoch")?.as_u64()?;
        let rows = raw.get("frames")?.as_array()?;
        if raw.get("version")?.as_u64()? != 1 || !raw.get("valid")?.as_bool()?
            || activation == 0 || raw.get("activation")?.as_u64()? != activation
            || resource == 0 || output == 0 || epoch == 0 || epoch == u64::MAX
            || raw.get("ttl_ns")?.as_u64()? != GAME_PRESENT_TTL_NS
            || !(1..=GAME_PRESENT_CAP).contains(&rows.len()) { return None; }
        let mut frames: Vec<GameStamp> = Vec::with_capacity(rows.len());
        for row in rows {
            let frame = GameStamp { source: row.get("source_seq")?.as_u64()?,
                commit: u32::try_from(row.get("commit_seq")?.as_u64()?).ok()?,
                ns: row.get("present_ns")?.as_u64()? };
            if frame.source == 0 || frame.commit == 0 || frame.ns == 0
                || observed_ns.checked_sub(frame.ns)? >= GAME_PRESENT_TTL_NS { return None; }
            if let Some(old) = frames.last().copied()
                && (old.source.checked_add(1) != Some(frame.source) || !frame.later(old)) { return None; }
            frames.push(frame);
        }
        Some(Self { activation, resource, output, epoch, observed_ns, frames })
    }

    fn authority(&self) -> (u64,u32,u32) { (self.activation, self.resource, self.output) }

    // Both bounded GET_OUTPUTS replies must name the same activation, root
    // and series. Overlapping samples are immutable, including commit serial.
    fn follows(&self, old: &Self) -> bool {
        if self.authority() != old.authority() || self.epoch != old.epoch
            || self.observed_ns < old.observed_ns { return false; }
        let a = old.frames[0];
        let b = self.frames[0];
        let last = *self.frames.last().unwrap();
        let prev = *old.frames.last().unwrap();
        if b.source < a.source || (last != prev && !last.later(prev)) { return false; }
        if b.source > prev.source { return b.later(prev); }
        let offset = (b.source - a.source) as usize; // inside the verified <=120-element window
        old.frames[offset..].iter().zip(&self.frames).all(|(a,b)| a == b)
    }

    fn from_output(outputs: &Value, obs: &DisplayObservation, ns: u64) -> Option<Self> {
        let out = outputs.as_array()?.iter().find(|o| o["name"].as_str() == Some(obs.target.mode.connector.as_str()))?;
        Self::parse(out.get("aurora_game_present_series")?, obs.live?.activation, ns)
    }

    fn fresh_ring(&self, resource: u32, output: u32, floor: u64, now_ns: u64)
        -> Option<crate::bigpicture::perf_hud_layout::FrametimeRing>
    {
        if self.resource != resource || self.output != output || now_ns < self.observed_ns || floor == 0 {
            return None;
        }
        let mut ring = crate::bigpicture::perf_hud_layout::FrametimeRing::default();
        for pair in self.frames.windows(2) {
            if pair[0].ns >= floor && now_ns.checked_sub(pair[0].ns)? < GAME_PRESENT_TTL_NS {
                ring.push((pair[1].ns - pair[0].ns) as f32 / 1_000_000.0);
            }
        }
        (!ring.is_empty()).then_some(ring)
    }
}

const DISPLAY_PRESENT_TTL: Duration = Duration::from_secs(1);

pub(super) fn monotonic_ns() -> Option<u64> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: CLOCK_MONOTONIC, one initialized writable timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0
        || !(0..1_000_000_000).contains(&ts.tv_nsec) { return None; }
    u64::try_from(ts.tv_sec).ok()?.checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(ts.tv_nsec).ok()?)
}

fn live_time_left(live: LivePresentation, floor_ns: u64, observed_ns: u64) -> Option<Duration> {
    if live.present_ns == 0 || live.present_ns < floor_ns { return None; }
    let age = Duration::from_nanos(observed_ns.checked_sub(live.present_ns)?);
    DISPLAY_PRESENT_TTL.checked_sub(age).filter(|duration| !duration.is_zero())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayObservation {
    target: DisplayTarget,
    // Derived from the very same bracketed output as the accepted nominal
    // mode; a later independent GET_OUTPUTS cannot transfer its axis order.
    property_size: Option<(u32, u32)>,
    hdr: Option<bool>,
    direct_scanout: Option<bool>,
    output_flip: Option<DrmOutputFlip>,
    dsi: Option<(DsiFrame, std::time::Instant)>,
    /// Presence of an optional DSI contract in either bracket; malformed or
    /// expired evidence cannot masquerade as a legacy no-mapping observation.
    dsi_contract_seen: bool,
    game_series: Option<GameSeries>,
    live: Option<LivePresentation>,
}

fn display_observation(data: &Value) -> Option<DisplayObservation> {
    observe_physical_output(unique_powered_physical_output(data)?)
}

fn observe_physical_output(out: &Value) -> Option<DisplayObservation> {
    let mode = physical_output_mode(out)?;
    // Old Sway reports no live field. Preserve the mode/HDR observation;
    // even twelve perfectly direct frozen before-menu frames are not live.
    let live = match out.get("aurora_live_output") {
        None | Some(Value::Null) => None,
        Some(raw) => Some(LivePresentation::parse(raw)?),
    };
    let dsi_contract_seen = mode.connector == "DSI-1" && out.get("aurora_drm_output_flip")
        .and_then(|flip| flip.get("dsi_color")).is_some();
    Some(DisplayObservation {
        property_size: property_axes(&mode, out),
        target: DisplayTarget { mode, node_id: out.get("id").and_then(Value::as_u64) },
        hdr: out.get("hdr").and_then(Value::as_bool),
        direct_scanout: None,
        output_flip: None,
        dsi: None,
        dsi_contract_seen,
        game_series: None,
        live,
    })
}

fn joined_display_observation(before: &Value, after: &Value) -> Option<DisplayObservation> {
    let first_out = unique_powered_physical_output(before)?;
    let second_out = unique_powered_physical_output(after)?;
    // A rotation, including a half-turn, can leave the native mode and
    // logical axis order identical. Do not publish a torn observation while
    // the OUTPUT event is still in flight. Legacy absence on both sides
    // does not change the existing mode/HDR contract.
    if first_out.get("transform") != second_out.get("transform") { return None; }
    // A fractional output scale change can precede the OUTPUT event without
    // changing connector, KMS mode, or presentation activation. Both reads
    // must agree on that presentation context; only paired legacy omission
    // can stand in for an explicit finite positive scale.
    match (first_out.get("scale"), second_out.get("scale")) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            let scale = a.as_f64().filter(|s| s.is_finite() && *s > 0.0)?;
            if b.as_f64() != Some(scale) { return None; }
        }
        _ => return None,
    }
    let first = observe_physical_output(first_out)?;
    let mut second = observe_physical_output(second_out)?;
    if first.target != second.target || first.hdr != second.hdr { return None; }
    second.dsi_contract_seen |= first.dsi_contract_seen;
    match (first.live, second.live) {
        (None, None) => Some(second),
        (Some(a), Some(b)) if b.follows(a) => Some(second),
        _ => None, // activation/contract changed, non-monotonic or contradictory
    }
}

// Join native output identity and mode on the same query socket, with local
// CLOCK_MONOTONIC time after each actual response. No SystemTime/Unix epoch.
fn timed_display_observation(before: &Value, after: &Value, before_ns: u64, after_ns: u64,
    floor_ns: u64, received: std::time::Instant) -> Option<(DisplayObservation, Option<std::time::Instant>)> {
    if after_ns < before_ns { return None; }
    let mut joined = joined_display_observation(before, after)?;
    let prior = display_observation(before)?;
    if prior.live.is_some_and(|live| live.present_ns > before_ns)
        || joined.live.is_some_and(|live| live.present_ns > after_ns) { return None; }
    let expires = joined.live.and_then(|live| {
        let direct = live.direct?;
        let left = live_time_left(live, floor_ns, after_ns)?;
        let expires = received.checked_add(left)?;
        joined.direct_scanout = Some(direct);
        Some(expires)
    });
    if expires.is_some() {
        joined.output_flip = drm_output_flip(after, &joined).filter(|flip| {
            // One completed serial cannot have two flip modes. Legacy, absent
            // or contradictory secondary evidence must not erase HDR/direct.
            prior.live != joined.live || drm_output_flip(before, &prior) == Some(*flip)
        });
    }
    joined.dsi = (|| {
        let a = dsi_frame(before, &prior)?;
        let b = dsi_frame(after, &joined)?;
        a.remaining(before_ns, floor_ns)?;
        if !b.follows(a) || a.mode != b.mode { return None; }
        Some((b, received.checked_add(b.remaining(after_ns, floor_ns)?)?))
    })();
    joined.game_series = (|| {
        let a = GameSeries::from_output(before, &prior, before_ns)?;
        let b = GameSeries::from_output(after, &joined, after_ns)?;
        b.follows(&a).then_some(b)
    })();
    Some((joined, expires))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayConnection {
    socket: PathBuf,
    pid: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayScope {
    wake: u64,
    connection: Option<DisplayConnection>,
}

fn display_scope(wake: u64) -> Option<DisplayScope> {
    // No hardware or procfs inspection on the UI thread. The worker
    // authenticates the actual peer. Isolated fixtures never drive this latch.
    let isolated_fixture = ["AURORA_BEFORE_MENU_FIXTURE", "AURORA_ISOLATED_PROBE",
        "AURORA_WAYLAND_PROBE", "AURORA_MENU_PROBE"].iter().all(|key| env::var(key).as_deref() == Ok("1"))
        && env::var("XDG_RUNTIME_DIR").as_deref() == Ok("/tmp/run");
    if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1") || isolated_fixture { return None; }
    let connection = (|| {
        let socket = PathBuf::from(env::var_os("SWAYSOCK")?);
        let pid = env::var("AURORA_SWAY_PID").ok()?.parse::<i32>().ok()?;
        (socket.is_absolute() && pid > 1).then_some(DisplayConnection { socket, pid })
    })();
    Some(DisplayScope { wake, connection })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SocketInstance {
    dev: u64,
    inode: u64,
    ctime: i64,
    ctime_ns: i64,
}

fn socket_instance(path: &Path) -> Option<SocketInstance> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_socket() { return None; }
    Some(SocketInstance { dev: meta.dev(), inode: meta.ino(),
        ctime: meta.ctime(), ctime_ns: meta.ctime_nsec() })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScopedDisplayReceipt {
    connection: SocketInstance,
    observation: DisplayObservation,
    direct_expires: Option<std::time::Instant>,
    density: Option<DensityObservation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DensityObservation {
    before: Result<DensityOutputTarget, OutputDensityUnavailableReason>,
    after: Result<DensityOutputTarget, OutputDensityUnavailableReason>,
    probe: DensityProbe,
}

impl DensityObservation {
    fn joined(&self) -> Result<&DensityOutputTarget, OutputDensityUnavailableReason> {
        let a = self.before.as_ref().map_err(|r| *r)?;
        let b = self.after.as_ref().map_err(|r| *r)?;
        if a != b {
            return Err(OutputDensityUnavailableReason::IdentityOrViewportMismatch);
        }
        Ok(a)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DensityProbe {
    NotRequested,
    Pending,
    Read(Option<DrmDensityRead>),
}

async fn read_density_between_outputs(target: DensityOutputTarget) -> DensityProbe {
    use std::sync::atomic::{AtomicBool, Ordering};
    static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    if IN_FLIGHT.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return DensityProbe::Pending;
    }
    struct Permit;
    impl Drop for Permit {
        fn drop(&mut self) {
            IN_FLIGHT.store(false, Ordering::Release);
        }
    }

    // A timed-out blocking ioctl cannot be killed. The attached permit stays
    // with that invocation even after timeout, bounding future kernel work.
    let permit = Permit;
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read_current_drm_density(&target)
    });
    match timeout(Duration::from_millis(80), job).await {
        Ok(Ok(read)) => DensityProbe::Read(read),
        _ => DensityProbe::Pending,
    }
}

enum ScopedDisplayQuery {
    Observed(ScopedDisplayReceipt),
    Missing { connection: SocketInstance, reason: MissingNominalMode },
}

/// A subscription ACK from the same verified process and socket inode as the
/// query. The time floor retires observations from before an OUTPUT event.
#[derive(Clone, Debug)]
struct DisplayWatch<P = super::recording_scope::ManagedPeer> {
    peer: P,
    connection: SocketInstance,
    floor_ns: u64,
    // This latch belongs to exactly one successful subscription ACK. It never
    // resets; even an identical endpoint on a later connection has a new latch.
    retired: tokio::sync::watch::Sender<bool>,
}

impl<P: PartialEq> PartialEq for DisplayWatch<P> {
    fn eq(&self, other: &Self) -> bool {
        self.retired.same_channel(&other.retired) && self.peer == other.peer
            && self.connection == other.connection && self.floor_ns == other.floor_ns
    }
}
impl<P: Eq> Eq for DisplayWatch<P> {}

impl<P: PartialEq> DisplayWatch<P> {
    fn acknowledged(peer: P, connection: SocketInstance, floor_ns: u64)
        -> (Self, tokio::sync::watch::Receiver<bool>) {
        let (retired, signal) = tokio::sync::watch::channel(false);
        (Self { peer, connection, floor_ns, retired }, signal)
    }

    // Called only with a fresh credential-checked query connection and stable
    // peer/inode witnesses. Missing evidence alone must not evict an idle watch.
    fn confirm_query_endpoint(&self, peer: &P, connection: &SocketInstance) -> bool {
        if &self.peer != peer || &self.connection != connection {
            self.retired.send_replace(true);
        }
        !*self.retired.borrow()
    }
}

/// Existing managed external-mode protocol's real generation, only when
/// a native snapshot has identified that connector. Extra invalidation and
/// target cross-check, never standalone HDR proof.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ManagedModeHint { generation: u64, connector: String, mode: Option<(u32, u32, u32)>, settled: bool }

impl ManagedModeHint {
    fn agrees(&self, observation: &DisplayObservation) -> bool {
        self.settled && self.connector == observation.target.mode.connector
            && self.mode == Some((observation.target.mode.width_px, observation.target.mode.height_px,
                observation.target.mode.refresh_mhz))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayTicket {
    request: u64,
    // Not a compositor generation: this invalidates an in-flight observation
    // even when its scope/mode hint changes away and back before completion.
    context_revision: u64,
    scope: DisplayScope,
    mode_hint: Option<ManagedModeHint>,
    watch: Option<DisplayWatch>,
    floor_ns: u64,
    began: std::time::Instant,
}

#[derive(Clone, Debug)]
struct AcceptedDisplay {
    scope: DisplayScope,
    request: u64,
    /// Monotonic *observed* output generation within this broker, not
    /// claimed to be a compositor-provided activation generation.
    observed_generation: u64,
    began: std::time::Instant,
    received: std::time::Instant,
    receipt: ScopedDisplayReceipt,
}

const DISPLAY_TTL: Duration = Duration::from_secs(2);
const DISPLAY_PENDING_LIMIT: Duration = Duration::from_secs(2);
const DENSITY_REFRESH: Duration = Duration::from_millis(1550);
const DISPLAY_RETRY_MIN: Duration = Duration::from_millis(250);
const DISPLAY_RETRY_MAX: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LiveDisplayFeedback {
    pub managed: bool,
    pub hdr: Option<bool>,
    pub direct_scanout: Option<bool>,
    /// Read-only output evidence. Never use this as an application lease.
    pub output_flip: Option<DrmOutputFlip>,
    pub dsi_applied: Option<DsiAppliedMode>,
    /// A formerly observed/currently advertised mapping is not confirmed.
    pub dsi_mapping_unconfirmed: bool,
}

impl LiveDisplayFeedback {
    pub(crate) fn color_observation(self) -> crate::bigpicture::color_pass::ColorOutputObservation {
        use crate::bigpicture::color_pass::{ColorOutputObservation, OutputColorMapping};
        let mapping = match self.dsi_applied {
            Some(DsiAppliedMode::NativePq) => OutputColorMapping::NativePq,
            Some(DsiAppliedMode::StandardPq) => OutputColorMapping::StandardPq,
            Some(DsiAppliedMode::Auto) => OutputColorMapping::Auto,
            None if self.dsi_mapping_unconfirmed => OutputColorMapping::Unconfirmed,
            None => OutputColorMapping::Legacy,
        };
        ColorOutputObservation { managed: self.managed, hdr: self.hdr,
            direct_scanout: self.direct_scanout, mapping }
    }
}

/// Negative evidence has no positive output authority. Its watch/sequence
/// and query-start floor still require the exact authenticated scope.
struct MissingNominalReceipt<P = super::recording_scope::ManagedPeer> {
    scope: DisplayScope,
    request: u64,
    context_revision: u64,
    watch: DisplayWatch<P>,
    began: std::time::Instant,
    received: std::time::Instant,
    reason: MissingNominalMode,
}

impl<P: PartialEq> MissingNominalReceipt<P> {
    fn current(&self, scope: &DisplayScope, request: u64, revision: u64, watch: Option<&DisplayWatch<P>>,
        after: std::time::Instant, now: std::time::Instant) -> Option<&MissingNominalMode> {
        (&self.scope == scope && self.request == request && self.context_revision == revision
            && watch == Some(&self.watch) && !*self.watch.retired.borrow()
            && self.began >= after && now.checked_duration_since(self.received).is_some_and(|age| age < DISPLAY_TTL))
            .then_some(&self.reason)
    }
}

struct CachedOutputDensity {
    revision: u64,
    generation: u64,
    connection: SocketInstance,
    began: std::time::Instant,
    target: Option<DensityOutputTarget>,
    readback: CurrentOutputDensityReadback,
}

#[derive(Default)]
struct FeedbackCache {
    scope: Option<DisplayScope>,
    mode_hint: Option<ManagedModeHint>,
    mode_hint_at: Option<std::time::Instant>,
    seq: u64,
    context_revision: u64,
    observed_generation: u64,
    accepted: Option<AcceptedDisplay>,
    last_target: Option<(DisplayScope, SocketInstance, DisplayTarget)>,
    last_dsi: Option<(DisplayScope, SocketInstance, DisplayTarget, DsiFrame)>,
    last_live: Option<(DisplayScope, SocketInstance, DisplayTarget, LivePresentation)>,
    last_game: Option<(SocketInstance, GameSeries)>,
    watch: Option<DisplayWatch>,
    scope_floor_ns: u64,
    pending: Option<DisplayTicket>,
    next_due: Option<std::time::Instant>,
    failures: u32,
    // A requested QAM observation floor is not a new output authority. The
    // same bounded shared worker fulfils all requests for this scope.
    nominal_after: Option<std::time::Instant>,
    missing_nominal: Option<MissingNominalReceipt>,
    output_density: Option<CachedOutputDensity>,
    density_interest_until: Option<std::time::Instant>,
}

impl FeedbackCache {
    fn invalidate_context(&mut self) {
        // Do not release the pending slot here. The old worker must drain
        // normally (or reach its existing timeout); its receipt cannot publish.
        // Saturation permanently fails closed instead of reusing a revision.
        self.context_revision = self.context_revision.saturating_add(1);
        self.missing_nominal = None;
        self.output_density = None;
    }

    fn observe_scope(&mut self, scope: &DisplayScope, now: std::time::Instant) {
        if self.scope.as_ref() == Some(scope) { return; }
        self.invalidate_context();
        self.scope = Some(scope.clone());
        self.nominal_after = None;
        self.density_interest_until = None;
        self.scope_floor_ns = monotonic_ns().unwrap_or(u64::MAX);
        self.mode_hint = None;
        self.mode_hint_at = None;
        self.accepted = None;
        self.last_target = None;
        self.next_due = Some(now);
        self.failures = 0;
    }

    fn observe_mode_hint(&mut self, scope: &DisplayScope, hint: Option<ManagedModeHint>, now: std::time::Instant) {
        self.observe_scope(scope, now);
        self.mode_hint_at = hint.as_ref().map(|_| now);
        if self.mode_hint == hint { return; }
        self.invalidate_context();
        self.mode_hint = hint;
        self.scope_floor_ns = monotonic_ns().unwrap_or(u64::MAX);
        self.accepted = None;
        self.last_target = None;
        self.next_due = Some(now);
        self.failures = 0;
    }

    fn retire_output(&mut self, watch: Option<DisplayWatch>, now: std::time::Instant) {
        self.invalidate_context();
        self.watch = watch;
        self.accepted = None;
        self.pending = None;
        self.last_target = None;
        // Coalesce event bursts. This is a new read, never a display command.
        self.next_due = Some(now + DISPLAY_RETRY_MIN);
        self.failures = 0;
    }


    // A failed reconnect is not an OUTPUT event. With no prior authority to
    // retire, keep the caller's pending no-watch read and its retry budget:
    // read_scoped_display cannot read anything until it has a verified watch.
    // Some(watch) is always a real event, even if the socket/floor is unchanged.
    fn update_watch(&mut self, watch: Option<DisplayWatch>, now: std::time::Instant) -> bool {
        if watch.is_none() && self.watch.is_none() && self.accepted.is_none()
            && self.missing_nominal.is_none()
            && !self.pending.as_ref().is_some_and(|ticket| ticket.watch.is_some())
        {
            return false;
        }
        self.retire_output(watch, now);
        true
    }

    fn request_nominal_after(&mut self, scope: &DisplayScope, after: std::time::Instant, now: std::time::Instant) {
        self.observe_scope(scope, now);
        if after > now || self.nominal_after.is_some_and(|previous| after <= previous) { return; }
        self.nominal_after = Some(after);
        self.expedite_nominal_after(now);
    }

    fn expedite_nominal_after(&mut self, now: std::time::Instant) {
        if self.pending.is_some() || self.failures != 0 { return; }
        let (Some(after), Some(accepted)) = (self.nominal_after, self.accepted.as_ref()) else { return; };
        if accepted.began >= after { return; }
        // A successful but pre-visit observation may advance the normal TTL
        // deadline once; never bypass a failure retry, event debounce, or an
        // in-flight query. Rapid reopens still obey the minimum spacing.
        let due = now.max(accepted.received + DISPLAY_RETRY_MIN);
        self.next_due = Some(self.next_due.map_or(due, |old| old.min(due)));
    }

    fn request_density(&mut self, scope: &DisplayScope, now: std::time::Instant) {
        self.observe_scope(scope, now);
        self.density_interest_until = Some(now + DISPLAY_TTL);
        self.expedite_density(now);
    }

    fn expedite_density(&mut self, now: std::time::Instant) {
        if self.pending.is_some() || self.failures != 0
            || self.density_interest_until.is_none_or(|until| now >= until)
        {
            return;
        }
        let due = if let Some(density) = self.output_density.as_ref() {
            density.began + DENSITY_REFRESH
        } else if let Some(accepted) = self.accepted.as_ref() {
            // A first Auto frame may follow an ordinary non-density read.
            // Preserve existing retry, debounce and minimum request spacing.
            now.max(accepted.received + DISPLAY_RETRY_MIN)
        } else {
            return;
        };
        // While Auto is in use, let the shared worker refresh before strict
        // expiry instead of dropping the page scale on every ordinary refresh.
        self.next_due = Some(self.next_due.map_or(due, |old| old.min(due)));
    }

    fn density_due(&self, now: std::time::Instant) -> bool {
        self.density_interest_until.is_some_and(|until| now < until)
            && self.output_density.as_ref().is_none_or(|p| now >= p.began + DENSITY_REFRESH)
    }

    fn record_density<P: PartialEq>(
        &mut self,
        ticket: &DisplayTicket,
        receipt: &ScopedDisplayReceipt,
        watch: Option<&DisplayWatch<P>>,
    ) {
        use CurrentOutputDensityReadback::Unavailable;
        use OutputDensityUnavailableReason::Pending;
        if watch.is_none_or(|w| *w.retired.borrow() || w.connection != receipt.connection) {
            self.output_density = None;
            return;
        }
        let Some(density) = receipt.density.as_ref() else {
            self.output_density = None;
            return;
        };
        let generation = self.observed_generation;
        let revision = self.context_revision;
        let (target, readback) = match density.joined() {
            Err(reason) => (None, Unavailable(reason)),
            Ok(target) => (Some(target.clone()), match density.probe {
                DensityProbe::NotRequested => {
                    if self.output_density.as_ref().is_some_and(|p|
                        p.revision != revision || p.generation != generation || p.target.as_ref() != Some(target))
                    {
                        self.output_density = None;
                    }
                    // A normal display query neither ages nor refreshes DRM proof.
                    return;
                }
                DensityProbe::Pending => Unavailable(Pending),
                DensityProbe::Read(data) => {
                    // joined() already certified that both compositor witnesses
                    // are exactly the same (including full transform).
                    target.readback(target, data, generation)
                }
            }),
        };
        self.output_density = Some(CachedOutputDensity {
            revision, generation, connection: receipt.connection.clone(),
            began: ticket.began, target, readback,
        });
    }

    fn density_with_watch<P: PartialEq>(
        &self,
        scope: &DisplayScope,
        now: std::time::Instant,
        watch: Option<&DisplayWatch<P>>,
    ) -> CurrentOutputDensityReadback {
        use CurrentOutputDensityReadback::Unavailable;
        use OutputDensityUnavailableReason::*;
        if scope.connection.is_none() {
            return Unavailable(MissingProvider);
        }
        if self.scope.as_ref() != Some(scope) || self.context_revision == u64::MAX
            || watch.is_none_or(|w| *w.retired.borrow())
            || self.mode_hint_at.is_some_and(|at| now.checked_duration_since(at).is_none_or(|age| age >= DISPLAY_TTL))
        {
            return Unavailable(Pending);
        }
        if let Some(p) = self.output_density.as_ref()
            && p.revision == self.context_revision && p.generation == self.observed_generation
            && watch.is_some_and(|w| w.connection == p.connection)
            && now.checked_duration_since(p.began).is_some_and(|age| age < DISPLAY_TTL)
        {
            return p.readback.clone();
        }
        let Some(after) = now.checked_sub(DISPLAY_TTL) else { return Unavailable(Pending); };
        match self.nominal_status(scope, after, now) {
            NominalOutputReadback::NoUniqueOutput => Unavailable(AmbiguousTopology),
            NominalOutputReadback::MissingMode => Unavailable(IdentityOrViewportMismatch),
            _ => Unavailable(Pending),
        }
    }

    fn begin(&mut self, scope: &DisplayScope, now: std::time::Instant) -> Option<DisplayTicket> {
        self.observe_scope(scope, now);
        // External selector observations expire when that view closes; stale
        // hints cannot indefinitely prevent a fresh native readback elsewhere.
        if self.mode_hint_at.is_some_and(|at| now.saturating_duration_since(at) >= DISPLAY_TTL) {
            self.invalidate_context();
            self.scope_floor_ns = monotonic_ns().unwrap_or(u64::MAX);
            self.mode_hint = None;
            self.mode_hint_at = None;
            self.accepted = None;
            self.last_target = None;
            self.next_due = Some(now);
        }
        if let Some(pending) = &self.pending {
            if now.saturating_duration_since(pending.began) < DISPLAY_PENDING_LIMIT {
                return None;
            }
            // Retire a hung request, even if it later delivers a receipt.
            self.pending = None;
            self.accepted = None;
            self.failed(now);
            return None;
        }
        if self.context_revision == u64::MAX || self.next_due.is_some_and(|due| now < due) { return None; }
        self.seq = self.seq.checked_add(1)?;
        let floor_ns = self.scope_floor_ns.max(self.watch.as_ref().map_or(0, |watch| watch.floor_ns));
        let ticket = DisplayTicket { request: self.seq, context_revision: self.context_revision,
            scope: scope.clone(), mode_hint: self.mode_hint.clone(), watch: self.watch.clone(), floor_ns, began: now };
        self.pending = Some(ticket.clone());
        self.accepted = None;
        self.missing_nominal = None;
        Some(ticket)
    }

    fn failed(&mut self, now: std::time::Instant) {
        self.accepted = None;
        self.missing_nominal = None;
        self.output_density = None;
        self.failures = self.failures.saturating_add(1);
        let exponent = self.failures.saturating_sub(1).min(4);
        let delay = (DISPLAY_RETRY_MIN * (1u32 << exponent)).min(DISPLAY_RETRY_MAX);
        self.next_due = Some(now + delay);
    }

    fn finish(&mut self, ticket: &DisplayTicket, now: std::time::Instant, receipt: Option<ScopedDisplayReceipt>) {
        if self.pending.as_ref() != Some(ticket) { return; }
        self.pending = None;
        if self.context_revision == u64::MAX || self.context_revision != ticket.context_revision
            || self.scope.as_ref() != Some(&ticket.scope) || self.mode_hint != ticket.mode_hint
            || self.watch != ticket.watch { return; }
        if now.saturating_duration_since(ticket.began) >= DISPLAY_PENDING_LIMIT {
            self.failed(now);
            return;
        }
        let Some(mut receipt) = receipt else { self.failed(now); return; };
        if ticket.watch.as_ref().is_some_and(|w| *w.retired.borrow() || w.connection != receipt.connection)
            || ticket.mode_hint.as_ref().is_some_and(|hint| !hint.agrees(&receipt.observation)) {
            self.failed(now); return;
        }
        let target = (ticket.scope.clone(), receipt.connection.clone(), receipt.observation.target.clone());
        if let Some(live) = receipt.observation.live {
            // Global compositor activation is never recycled across output
            // identity or mode. Keep the watermark after event and TTL expiry.
            if self.last_live.as_ref().is_some_and(|(scope, socket, output, earlier)|
                scope.connection == ticket.scope.connection && socket == &receipt.connection &&
                (if live.activation == earlier.activation {
                    output != &receipt.observation.target || !live.follows(*earlier)
                } else { live.activation <= earlier.activation ||
                    (live.present_ns != 0 && live.present_ns <= earlier.present_ns) })) {
                self.failed(now); return;
            }
            self.last_live = Some((target.0.clone(), target.1.clone(), target.2.clone(), live));
        }
        if let Some((dsi, _)) = receipt.observation.dsi {
            let contradictory = self.last_dsi.as_ref().is_some_and(|(scope, socket, output, old)|
                scope.connection == ticket.scope.connection && socket == &receipt.connection &&
                (if dsi.epoch == old.epoch {
                    output != &receipt.observation.target || !dsi.follows(*old)
                } else { dsi.epoch <= old.epoch || dsi.ns <= old.ns }));
            if contradictory { receipt.observation.dsi = None; }
            else { self.last_dsi = Some((target.0.clone(), target.1.clone(), target.2.clone(), dsi)); }
        }
        if let Some(series) = &receipt.observation.game_series {
            let stale = self.last_game.as_ref().is_some_and(|(endpoint, old)| {
                endpoint == &receipt.connection && old.authority() == series.authority()
                    && (series.epoch < old.epoch || if series.epoch == old.epoch {
                        !series.follows(old)
                    } else { series.frames[0].ns <= old.frames.last().unwrap().ns })
            });
            if stale { receipt.observation.game_series = None; }
            else { self.last_game = Some((receipt.connection.clone(), series.clone())); }
        }
        if self.last_target.as_ref() != Some(&target) {
            let Some(next) = self.observed_generation.checked_add(1) else { self.failed(now); return; };
            self.observed_generation = next;
            self.last_target = Some(target);
        }
        self.record_density(ticket, &receipt, ticket.watch.as_ref());
        let next_expiry = receipt.direct_expires.into_iter().chain(receipt.observation.dsi.map(|(_, e)| e)).min();
        let next_due = next_expiry.map_or(now + DISPLAY_TTL, |expires|
            expires.min(now + DISPLAY_TTL).max(now + DISPLAY_RETRY_MIN));
        self.accepted = Some(AcceptedDisplay { scope: ticket.scope.clone(), request: ticket.request,
            observed_generation: self.observed_generation, began: ticket.began, received: now, receipt });
        self.failures = 0;
        self.next_due = Some(next_due);
        // A query already underway at view entry may finish successfully
        // for other consumers, but cannot satisfy the newer QAM floor.
        self.expedite_nominal_after(now);
        self.expedite_density(now);
    }

    fn finish_missing_nominal(&mut self, ticket: &DisplayTicket, now: std::time::Instant,
        connection: SocketInstance, reason: MissingNominalMode) {
        if self.pending.as_ref() != Some(ticket) { return; }
        self.pending = None;
        if self.context_revision == u64::MAX || self.context_revision != ticket.context_revision
            || self.scope.as_ref() != Some(&ticket.scope) || self.mode_hint != ticket.mode_hint
            || self.watch != ticket.watch { return; }
        let Some(watch) = ticket.watch.as_ref() else { self.failed(now); return; };
        if now.saturating_duration_since(ticket.began) >= DISPLAY_PENDING_LIMIT
            || *watch.retired.borrow() || watch.connection != connection || ticket.mode_hint.is_some()
        { self.failed(now); return; }
        // No positive mode/HDR/flip can be obtained from this result.
        self.failed(now);
        self.missing_nominal = Some(MissingNominalReceipt { scope: ticket.scope.clone(), request: ticket.request,
            context_revision: ticket.context_revision, watch: watch.clone(), began: ticket.began, received: now, reason });
    }

    fn current_receipt(&self, scope: &DisplayScope, now: std::time::Instant) -> Option<&AcceptedDisplay> {
        let accepted = self.accepted.as_ref()?;
        if self.scope.as_ref() != Some(scope) || &accepted.scope != scope
            || accepted.request != self.seq || accepted.observed_generation != self.observed_generation
            || self.watch.as_ref().is_some_and(|w| *w.retired.borrow())
            || self.pending.is_some() || now.saturating_duration_since(accepted.received) >= DISPLAY_TTL
            || self.mode_hint_at.is_some_and(|at| now.saturating_duration_since(at) >= DISPLAY_TTL)
        { return None; }
        Some(accepted)
    }

    fn night_sdr_identity(&self, scope: &DisplayScope, now: std::time::Instant) -> Option<(u64,u64)> {
        let accepted = self.current_receipt(scope, now)?;
        if scope.connection.is_none() || accepted.observed_generation == 0
            || self.context_revision == u64::MAX
            || self.watch.as_ref().is_some_and(|watch| watch.connection != accepted.receipt.connection)
            || self.mode_hint.as_ref().is_some_and(|hint| !hint.agrees(&accepted.receipt.observation))
        { return None; }
        let color = self.snapshot(scope, now).color_observation();
        (color.managed && color.hdr == Some(false)
            && color.mapping == crate::bigpicture::color_pass::OutputColorMapping::Legacy)
            .then_some((accepted.observed_generation, self.context_revision))
    }

    fn snapshot(&self, scope: &DisplayScope, now: std::time::Instant) -> LiveDisplayFeedback {
        let Some(accepted) = self.current_receipt(scope, now) else {
            return LiveDisplayFeedback { managed: true, ..Default::default() };
        };
        let direct_scanout = accepted.receipt.direct_expires.filter(|expires| now < *expires)
            .and(accepted.receipt.observation.direct_scanout);
        let output_flip = accepted.receipt.direct_expires.filter(|expires| now < *expires)
            .and(accepted.receipt.observation.output_flip);
        let observation = &accepted.receipt.observation;
        let dsi_applied = observation.dsi.filter(|(_, expires)| now < *expires).map(|(f, _)| f.mode);
        // Keep an old mapping watermark solely as a veto, never as a mode
        // claim. The same DSI node may reconfigure or wake without changing
        // its raw hdr flag. A new composed SDR flip, with neither bracket
        // reporting this optional mapping, proves return to the legacy path.
        let previous_dsi = self.last_dsi.as_ref().filter(|(old_scope, endpoint, old_target, _)|
            old_scope.connection == scope.connection && endpoint == &accepted.receipt.connection
            && observation.target.mode.connector == "DSI-1"
            && old_target.mode.connector == observation.target.mode.connector
            && (observation.target.node_id.is_none() || old_target.node_id == observation.target.node_id));
        let composed_exit = !observation.dsi_contract_seen && observation.dsi.is_none()
            && observation.hdr == Some(false) && direct_scanout == Some(false)
            && previous_dsi.is_some_and(|(_, _, _, old)|
                output_flip.is_some_and(|flip| flip.output_node == old.node && flip.present_ns > old.ns));
        let dsi_mapping_unconfirmed = dsi_applied.is_none()
            && (observation.dsi_contract_seen || observation.dsi.is_some() || previous_dsi.is_some() && !composed_exit);
        LiveDisplayFeedback { managed: true, hdr: observation.hdr, direct_scanout, output_flip,
            dsi_applied, dsi_mapping_unconfirmed }
    }

    // Nominal physical mode only. Unlike presentation/direct-scanout evidence,
    // this does not depend on a completed flip. It DOES require the existing
    // accepted query and its continuously verified, unretired output watch.
    fn current_mode_with_watch<P>(&self, scope: &DisplayScope, now: std::time::Instant,
        watch: Option<&DisplayWatch<P>>) -> Option<ObservedCurrentOutputMode> {
        let accepted = self.accepted.as_ref()?;
        let watch = watch?;
        if scope.connection.is_none() || self.scope.as_ref() != Some(scope) || &accepted.scope != scope
            || accepted.request != self.seq || accepted.observed_generation != self.observed_generation
            || accepted.observed_generation == 0 || *watch.retired.borrow()
            || watch.connection != accepted.receipt.connection || self.pending.is_some()
            || now.checked_duration_since(accepted.received).is_none_or(|age| age >= DISPLAY_TTL)
            || self.mode_hint_at.is_some_and(|at| now.checked_duration_since(at).is_none_or(|age| age >= DISPLAY_TTL))
            || self.mode_hint.as_ref().is_some_and(|hint| !hint.agrees(&accepted.receipt.observation))
        { return None; }
        Some(ObservedCurrentOutputMode {
            mode: accepted.receipt.observation.target.mode.clone(),
            observed_generation: accepted.observed_generation,
            began: accepted.began,
            observed_at: accepted.received,
        })
    }

    fn current_property_size_with_watch<P>(&self, scope: &DisplayScope, now: std::time::Instant,
        watch: Option<&DisplayWatch<P>>) -> Option<(u32, u32)> {
        // Use the identical freshness/connection/scope gate as the nominal
        // mode. Snapshot the axis order under the same cache lock.
        self.current_mode_with_watch(scope, now, watch)?;
        self.accepted.as_ref()?.receipt.observation.property_size
    }

    fn nominal_status(&self, scope: &DisplayScope, after: std::time::Instant,
        now: std::time::Instant) -> NominalOutputReadback {
        use NominalOutputReadback::*;
        if scope.connection.is_none() { return NoManagedChannel; }
        if self.scope.as_ref() != Some(scope) || self.pending.is_some() { return Waiting; }
        if let Some(mode) = self.current_mode_with_watch(scope, now, self.watch.as_ref()) {
            return if mode.began >= after { Current(mode) } else { Waiting };
        }
        if self.mode_hint.is_none() && let Some(reason) = self.missing_nominal.as_ref().and_then(|receipt|
            receipt.current(scope, self.seq, self.context_revision, self.watch.as_ref(), after, now)) {
            return match reason {
                MissingNominalMode::NoUniqueOutput => NoUniqueOutput,
                MissingNominalMode::MissingMode { .. } => MissingMode,
            };
        }
        if self.failures != 0 { Unavailable } else { Waiting }
    }
}

/// A read-only sample of the broker's exact unique powered output mode.
/// Its generation is the broker's observed output identity, NOT a game render
/// or native game-scaling ticket generation and NOT a presentation rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ObservedCurrentOutputMode {
    pub(crate) mode: CurrentOutputMode,
    pub(crate) observed_generation: u64,
    pub(crate) began: std::time::Instant,
    pub(crate) observed_at: std::time::Instant,
}

/// Only authenticated bracketed absence can distinguish an unusable topology
/// from a unique display with missing mode metadata; transport/cache misses
/// are not negative topology evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NominalOutputReadback {
    Current(ObservedCurrentOutputMode),
    Waiting,
    NoManagedChannel,
    NoUniqueOutput,
    MissingMode,
    Unavailable,
}

static DISPLAY_FEEDBACK: std::sync::LazyLock<std::sync::Mutex<FeedbackCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(FeedbackCache::default()));

/// Both launcher and drawer consumers read the same account-independent
/// physical output cache. A locked cache or an unproved current scope is
/// unknown, never an assertion of SDR or no direct scanout.
pub(crate) fn live_display_feedback(wake: u64) -> LiveDisplayFeedback {
    let Some(scope) = display_scope(wake) else { return LiveDisplayFeedback::default(); };
    DISPLAY_FEEDBACK.try_lock().ok().map_or(LiveDisplayFeedback {
        managed: true, ..Default::default()
    }, |cache| cache.snapshot(&scope, std::time::Instant::now()))
}

/// Passive same-scope read: no additional IPC, hardware or process inspection.
/// The existing worker/watch, peer checks and output retirement own freshness.
pub(crate) fn live_current_output_mode(wake: u64, after: std::time::Instant) -> NominalOutputReadback {
    let Some(scope) = display_scope(wake) else { return NominalOutputReadback::NoManagedChannel; };
    if scope.connection.is_none() { return NominalOutputReadback::NoManagedChannel; }
    let Ok(cache) = DISPLAY_FEEDBACK.try_lock() else { return NominalOutputReadback::Waiting; };
    cache.nominal_status(&scope, after, std::time::Instant::now())
}

/// Fast passive Auto density read. The only physical reads are bounded on
/// the existing authenticated Sway worker; a busy broker never blocks paint.
pub(crate) fn live_current_output_density(wake: u64) -> CurrentOutputDensityReadback {
    use CurrentOutputDensityReadback::Unavailable;
    use OutputDensityUnavailableReason::{MissingProvider, Pending};
    let Some(scope) = display_scope(wake) else { return Unavailable(MissingProvider); };
    if scope.connection.is_none() {
        return Unavailable(MissingProvider);
    }
    let Ok(cache) = DISPLAY_FEEDBACK.try_lock() else { return Unavailable(Pending); };
    cache.density_with_watch(&scope, std::time::Instant::now(), cache.watch.as_ref())
}

/// Passive exact *observed* output/context revision for the native Night
/// Mode input fence. Reuse the currently accepted authenticated color sample;
/// old Sway need not provide optional DRM flip or DSI mapping fields.
/// This is a readback identity, not an output write/physical tint receipt.
pub(crate) fn live_night_sdr_identity(wake: u64) -> Option<(u64, u64)> {
    let scope = display_scope(wake)?;
    DISPLAY_FEEDBACK.try_lock().ok()?.night_sdr_identity(&scope, std::time::Instant::now())
}

/// Passive joint proof for automatic *internal* backlight only. Mode and
/// color are resolved from the same accepted authenticated broker sample,
/// same wake/watch/query/TTL, under one read lock. No device/IPC action and
/// no equivalence to a game or compositor activation generation.
pub(crate) fn live_ambient_sdr_generation(wake: u64, after: Option<std::time::Instant>) -> Option<u64> {
    ambient_sdr_status(wake,after).0
}

// A serial refresh on the unretired authenticated watch may temporarily
// pause an existing session, never authorize it. Missing/retired watch,
// actual incompatible output/HDR, expired channel or cache contention does
// not have that limited pending classification.
pub(crate) fn ambient_sdr_status(wake:u64,after:Option<std::time::Instant>)->(Option<u64>,bool){
    let (view,refreshing)=ambient_sdr_view(wake,after);
    (view.generation(),refreshing)
}

use crate::bigpicture::system::display_ergonomics::AmbientOutputView;

/// A current output reason from the *same* locked broker read used for the
/// automatic brightness proof. The old generation/refresh gate is unchanged.
pub(crate) fn ambient_sdr_view(wake:u64,after:Option<std::time::Instant>)->(AmbientOutputView,bool){
    let Some(scope)=display_scope(wake) else{return (AmbientOutputView::NoManagedChannel,false);};
    let Ok(cache)=DISPLAY_FEEDBACK.try_lock() else{return (AmbientOutputView::Checking,false);};
    cache.ambient_sdr_view(&scope,after,std::time::Instant::now())
}

fn ambient_mode_view(mode:&ObservedCurrentOutputMode,
    color:crate::bigpicture::color_pass::ColorOutputObservation,
    after:Option<std::time::Instant>)->AmbientOutputView {
    use crate::bigpicture::color_pass::OutputColorMapping;
    if after.is_some_and(|floor|mode.began<floor){return AmbientOutputView::Checking;}
    if mode.mode.connector!="DSI-1" {return AmbientOutputView::Incompatible;}
    if color.managed && color.hdr==Some(false) && color.mapping==OutputColorMapping::Legacy{
        AmbientOutputView::Ready(mode.observed_generation)
    }else if color.hdr==Some(true) || color.mapping.confirmed_hdr(){
        AmbientOutputView::Incompatible
    }else{
        AmbientOutputView::Unconfirmed
    }
}

impl FeedbackCache {
    fn ambient_sdr_view(&self,scope:&DisplayScope,after:Option<std::time::Instant>,
        now:std::time::Instant)->(AmbientOutputView,bool){
        use AmbientOutputView::*;
        if scope.connection.is_none(){return (NoManagedChannel,false);}
        if let Some(mode)=self.current_mode_with_watch(scope,now,self.watch.as_ref()){
            let color=self.snapshot(scope,now).color_observation();
            return (ambient_mode_view(&mode,color,after),false);
        }
        // Keep the original small pending-lease exception exactly. In
        // particular first load, lock contention and a retired watch are
        // NOT authority to retain an active session.
        let refreshing=self.scope.as_ref()==Some(scope) && scope.connection.is_some()
            && self.observed_generation!=0 && self.failures==0
            && self.watch.as_ref().is_some_and(|watch| !*watch.retired.borrow()
                && self.pending.as_ref().is_some_and(|p|&p.scope==scope
                    && p.watch.as_ref()==Some(watch)
                    && now.checked_duration_since(p.began).is_some_and(|age|age<DISPLAY_PENDING_LIMIT)));
        if self.scope.as_ref()!=Some(scope) || self.pending.is_some(){return (Checking,refreshing);}
        // Only a current authenticated bracketed negative can describe a
        // missing/ambiguous output mode as incompatible, not a cache miss.
        let incompatible=self.mode_hint.is_none() && self.missing_nominal.as_ref().is_some_and(|receipt|
            receipt.current(scope,self.seq,self.context_revision,self.watch.as_ref(),
                after.unwrap_or(receipt.began),now).is_some());
        (if incompatible{Incompatible}
            else if self.failures!=0{Unconfirmed}
            else{Checking},refreshing)
    }
}

/// Current read-only subscription and the private foreground Wayland observer
/// must have authenticated the exact same managed process birth and endpoints.
pub(super) fn game_present_ring(wake: u64, peer: &super::recording_scope::ManagedPeer,
    resource: u32, output: u32, arm_floor: u64, now_ns: u64)
    -> Option<crate::bigpicture::perf_hud_layout::FrametimeRing>
{
    let scope = display_scope(wake)?;
    let cache = DISPLAY_FEEDBACK.try_lock().ok()?;
    let accepted = cache.current_receipt(&scope, std::time::Instant::now())?;
    accepted.receipt.game_ring_for_watch(cache.watch.as_ref()?, peer, resource, output,
        arm_floor.max(cache.scope_floor_ns), now_ns)
}

impl ScopedDisplayReceipt {
    fn game_ring_for_watch<P: PartialEq>(&self, watch: &DisplayWatch<P>, peer: &P,
        resource: u32, output: u32, floor: u64, now_ns: u64)
        -> Option<crate::bigpicture::perf_hud_layout::FrametimeRing> {
        if &watch.peer != peer || watch.connection != self.connection || *watch.retired.borrow() { return None; }
        let series = self.observation.game_series.as_ref()?;
        if self.observation.live?.activation != series.activation { return None; }
        series.fresh_ring(resource, output, floor.max(watch.floor_ns), now_ns)
    }
}

// These legacy atomics are a protection latch, not UI evidence. Serialize a
// release with OUTPUT revocation so an already-retired sample cannot clear
// the guard between the scoped plan and the actual color-pass paint.
fn set_display_protection(sample: LiveDisplayFeedback) {
    use crate::bigpicture::color_pass;
    color_pass::set_live_output_hdr_active(sample.hdr != Some(false)
        || sample.color_observation().mapping.protects_sdr());
    color_pass::set_live_direct_scanout_active(sample.direct_scanout != Some(false));
}

pub(crate) fn publish_live_display_protection(wake: u64) {
    let Some(scope) = display_scope(wake) else { return; };
    if let Ok(cache) = DISPLAY_FEEDBACK.try_lock() {
        set_display_protection(cache.snapshot(&scope, std::time::Instant::now()));
    } else {
        set_display_protection(LiveDisplayFeedback::default()); // conservative, not an HDR readout
    }
}

fn update_display_watch(watch: Option<DisplayWatch>, repaint: &egui::Context) {
    if let Ok(mut cache) = DISPLAY_FEEDBACK.lock() {
        let changed = cache.update_watch(watch, std::time::Instant::now());
        set_display_protection(LiveDisplayFeedback::default());
        if !changed { return; }
    } else {
        set_display_protection(LiveDisplayFeedback::default());
    }
    repaint.request_repaint();
}

// Normal queries neither notify nor recreate the IPC decoder. A positive
// retirement may interrupt even a partial frame, but only to discard its entire
// socket; a later subscription always starts with a new authenticated stream.
async fn next_watched_output<S: tokio::io::AsyncRead + Unpin>(
    socket: &mut S, retired: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        biased;
        _ = retired.wait_for(|retired| *retired) => false,
        event = ipc::next_display_output(socket) => event.is_ok(),
    }
}

// Acknowledged but short-lived replacements share the failed-connect budget.
fn reconnect_delay(retry: &mut Duration, lifetime: Option<Duration>) -> Duration {
    let delay = if lifetime.is_some_and(|elapsed| elapsed >= DISPLAY_TTL) { DISPLAY_RETRY_MIN } else { *retry };
    *retry = (delay * 2).min(DISPLAY_RETRY_MAX);
    delay
}

async fn watch_display_events(repaint: egui::Context) {
    let mut retry = DISPLAY_RETRY_MIN;
    loop {
        let established = async {
            let request = Request::detect(false)?;
            if request.demo { return None; }
            let peer = super::recording_scope::ManagedPeer::current()?;
            let connection = socket_instance(&request.socket)?;
            let socket = timeout(Duration::from_millis(400), async {
                let mut socket = UnixStream::connect(&request.socket).await.ok()?;
                let credential = socket.peer_cred().ok()?;
                if credential.pid() != Some(request.pid) || credential.uid() != unsafe { libc::geteuid() } {
                    return None;
                }
                ipc::subscribe_display_output(&mut socket).await.ok()?;
                Some(socket)
            }).await.ok().flatten()?;
            if super::recording_scope::ManagedPeer::current().as_ref() != Some(&peer)
                || socket_instance(&request.socket).as_ref() != Some(&connection) { return None; }
            let (watch, retired) = DisplayWatch::acknowledged(peer, connection, monotonic_ns()?);
            Some((request, socket, watch, retired))
        }.await;
        let lifetime = if let Some((request, mut socket, mut watch, mut retired)) = established {
            let connected_at = std::time::Instant::now();
            update_display_watch(Some(watch.clone()), &repaint);
            while next_watched_output(&mut socket, &mut retired).await {
                if super::recording_scope::ManagedPeer::current().as_ref() != Some(&watch.peer)
                    || socket_instance(&request.socket).as_ref() != Some(&watch.connection) { break; }
                let Some(floor_ns) = monotonic_ns() else { break; };
                watch.floor_ns = floor_ns.max(watch.floor_ns);
                update_display_watch(Some(watch.clone()), &repaint);
            }
            Some(connected_at.elapsed())
        } else { None };
        update_display_watch(None, &repaint);
        tokio::time::sleep(reconnect_delay(&mut retry, lifetime)).await;
    }
}

struct DisplayWork {
    ticket: DisplayTicket,
    density: bool,
    repaint: egui::Context,
}
static DISPLAY_WORKER: std::sync::Mutex<Option<tokio::sync::mpsc::Sender<DisplayWork>>> =
    std::sync::Mutex::new(None);

fn deliver_display_work(work: DisplayWork) -> Result<(), DisplayWork> {
    use tokio::sync::mpsc::error::TrySendError;
    let Ok(mut sender) = DISPLAY_WORKER.try_lock() else { return Err(work); };
    if let Some(tx) = sender.as_ref() {
        return match tx.try_send(work) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(work)) => Err(work),
            Err(TrySendError::Closed(work)) => { *sender = None; Err(work) }
        };
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<DisplayWork>(1);
    let repaint = work.repaint.clone();
    let worker = std::thread::Builder::new().name("aurora-display-feedback".into()).spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            rt.block_on(async {
                let read_work = async {
                    while let Some(work) = rx.recv().await {
                        let receipt = async {
                            let request = Request::detect(false)?;
                            if work.ticket.scope.connection.as_ref() != Some(&request.display_connection()) { return None; }
                            request.read_scoped_display(&work.ticket, work.density).await
                        }.await;
                        let now = std::time::Instant::now();
                        if let Ok(mut cache) = DISPLAY_FEEDBACK.lock() {
                            match receipt {
                                Some(ScopedDisplayQuery::Observed(receipt)) => cache.finish(&work.ticket, now, Some(receipt)),
                                Some(ScopedDisplayQuery::Missing { connection, reason }) =>
                                    cache.finish_missing_nominal(&work.ticket, now, connection, reason),
                                None => cache.finish(&work.ticket, now, None),
                            }
                        }
                        work.repaint.request_repaint();
                    }
                };
                tokio::select! {
                    _ = watch_display_events(repaint.clone()) => {},
                    _ = read_work => {},
                }
            });
        }
        update_display_watch(None, &repaint);
    });
    if worker.is_err() { return Err(work); }
    *sender = Some(tx.clone());
    tx.try_send(work).map_err(|e| e.into_inner())
}

/// Feed only the already-observed native external mode generation. A
/// change or provisional mode invalidates older feedback immediately.
pub(crate) fn observe_display_mode_hint(wake: u64, generation: u64, connector: &str,
    mode: Option<(u32, u32, u32)>, settled: bool) {
    let Some(scope) = display_scope(wake) else { return; };
    let hint = (generation != 0 && sane_output_name(connector)).then(|| ManagedModeHint {
        generation, connector: connector.to_owned(), mode, settled,
    });
    if let Ok(mut cache) = DISPLAY_FEEDBACK.try_lock() {
        cache.observe_mode_hint(&scope, hint, std::time::Instant::now());
    }
}

/// Nonblocking scheduling: a single worker, one current request ticket,
/// finite read time and bounded failure backoff. A stale request can never
/// publish a result after its scope/sequence changes.
pub(crate) use super::ipc::ManagedHdrProfile;

/// Verified managed G22 receipt pinned to the authenticated Sway socket
/// instance key `(dev, inode, ctime, ctime_ns)` so a reconnected or replaced
/// compositor socket can never reuse an older connection's revision algebra.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScopedManagedHdrReceipt {
    pub connection_key: (u64, u64, i64, i64),
    pub profile: ManagedHdrProfile,
}

impl SocketInstance {
    fn key(&self) -> (u64, u64, i64, i64) {
        (self.dev, self.inode, self.ctime, self.ctime_ns)
    }
}

/// Admit a live managed G22 IPC probe only when the broker's active watch is
/// unretired for `scope` and no observed output proves an external connector
/// or PQ HDR signaling/mapping (which are strict no-op paths).
fn managed_hdr_cache_allows_probe<P: Clone>(
    cache: &FeedbackCache,
    scope: &DisplayScope,
    now: std::time::Instant,
    watch: Option<&DisplayWatch<P>>,
) -> Option<DisplayWatch<P>> {
    if cache.scope.as_ref() != Some(scope) {
        return None;
    }
    let watch = watch?.clone();
    if *watch.retired.borrow() {
        return None;
    }
    if let Some(accepted) = cache.current_receipt(scope, now) {
        let obs = &accepted.receipt.observation;
        if obs.target.mode.connector != "DSI-1"
            || obs.hdr == Some(true)
            || obs.dsi.is_some_and(|(frame, _)| matches!(frame.mode, DsiAppliedMode::StandardPq | DsiAppliedMode::NativePq))
        {
            return None;
        }
    }
    Some(watch)
}

/// The actual paired compositor owns admission, request revision and the
/// physical receipt. Reuse the existing supervised peer/watch and pin the
/// socket instance/wake across connect and response; an env hint is insufficient.
pub(crate) async fn read_or_select_managed_hdr(
    wake: u64,
    edit: Option<(ManagedHdrProfile, u8)>,
) -> Option<ScopedManagedHdrReceipt> {
    use super::recording_scope::ManagedPeer;
    use crate::odin_resume::recovery::global_wake_epoch;
    let req = Request::detect(false)?;
    let scope = display_scope(wake)?;
    if scope.connection.as_ref() != Some(&req.display_connection()) {
        return None;
    }
    let watch = {
        let cache = DISPLAY_FEEDBACK.try_lock().ok()?;
        managed_hdr_cache_allows_probe(&cache, &scope, std::time::Instant::now(), cache.watch.as_ref())?
    };
    let current = || {
        global_wake_epoch() == wake
            && !*watch.retired.borrow()
            && socket_instance(&req.socket).as_ref() == Some(&watch.connection)
            && ManagedPeer::current().as_ref() == Some(&watch.peer)
    };
    if !current() {
        return None;
    }
    let mut socket = timeout(Duration::from_millis(200), UnixStream::connect(&req.socket))
        .await
        .ok()?
        .ok()?;
    let credential = socket.peer_cred().ok()?;
    if credential.pid() != Some(req.pid) || credential.uid() != unsafe { libc::geteuid() } || !current() {
        return None;
    }
    let profile = ipc::managed_hdr_profile(&mut socket, edit).await?;
    current().then_some(ScopedManagedHdrReceipt {
        connection_key: watch.connection.key(),
        profile,
    })
}

pub(crate) fn schedule_display_feedback(ctx: &egui::Context, wake: u64) {
    schedule_display_feedback_inner(ctx, wake, None, false);
}

/// The Auto launcher only expresses read interest; this does not open a
/// second Sway connection or issue output commands on the render thread.
pub(crate) fn schedule_output_density_feedback(ctx: &egui::Context, wake: u64) {
    schedule_display_feedback_inner(ctx, wake, None, true);
}

/// Same worker and bounded mailbox, with a view's minimum query-start stamp.
/// A blocked cache/mailbox follows the existing retry path, not a second query.
pub(crate) fn schedule_nominal_output_feedback(ctx: &egui::Context, wake: u64, after: std::time::Instant) {
    schedule_display_feedback_inner(ctx, wake, Some(after), false);
}

fn schedule_display_feedback_inner(
    ctx: &egui::Context,
    wake: u64,
    after: Option<std::time::Instant>,
    density_interest: bool,
) {
    let Some(scope) = display_scope(wake) else { return; };
    if (after.is_some() || density_interest) && scope.connection.is_none() { return; }
    let now = std::time::Instant::now();
    // egui repaint can enter user callbacks. Do not ask under the cache lock.
    let (work, delay) = {
        if let Ok(mut cache) = DISPLAY_FEEDBACK.try_lock() {
            if let Some(after) = after { cache.request_nominal_after(&scope, after, now); }
            if density_interest { cache.request_density(&scope, now); }
            let work = cache.begin(&scope, now).map(|ticket| {
                let density = cache.density_due(now);
                DisplayWork { ticket, density, repaint: ctx.clone() }
            });
            let base = cache.pending.as_ref().map(|p| (p.began + DISPLAY_PENDING_LIMIT).saturating_duration_since(now))
                .or_else(|| cache.next_due.map(|due| due.saturating_duration_since(now)))
                .unwrap_or(DISPLAY_RETRY_MIN);
            let expiry = cache.output_density.as_ref().map(|p| p.began + DISPLAY_TTL)
                .filter(|&expires| density_interest && now < expires);
            let delay = expiry.map_or(base, |at| base.min(at.saturating_duration_since(now)));
            (work, delay.max(Duration::from_millis(16)))
        } else {
            (None, DISPLAY_RETRY_MIN)
        }
    };
    ctx.request_repaint_after(delay);
    if let Some(work) = work {
        if let Err(work) = deliver_display_work(work) {
            if let Ok(mut cache) = DISPLAY_FEEDBACK.try_lock() {
                cache.finish(&work.ticket, std::time::Instant::now(), None);
            }
            ctx.request_repaint_after(DISPLAY_RETRY_MIN);
        }
    }
}

fn parse_summary(data: &Value, virtual_output: bool) -> Option<OutputSummary> {
    let outputs = data.as_array()?;
    let mut internal: Option<&Value> = None;
    let mut external: Option<&Value> = None;
    let mut virtual_out: Option<&Value> = None;
    for output in outputs {
        if output["active"] != true || output["power"] != true {
            continue;
        }
        let Some(name) = output.get("name").and_then(Value::as_str).filter(|n| sane_output_name(n)) else {
            continue;
        };
        if virtual_name(name) != virtual_output { continue; }
        if virtual_name(name) {
            virtual_out.get_or_insert(output);
        } else if name.starts_with("DSI-") || name.starts_with("eDP-") {
            internal.get_or_insert(output);
        } else if name.starts_with("DP-")
            || name.starts_with("HDMI-")
            || name.starts_with("DVI-")
            || name.starts_with("VGA-")
        {
            external.get_or_insert(output);
        }
    }
    if internal.is_none() && external.is_none() && virtual_out.is_none() { return None; }
    // Select only a unique explicit target. The topology flags can remain
    // true for both physical outputs without claiming either as primary.
    let primary = if virtual_output { powered_output(data, true) }
        else { unique_powered_physical_output(data) };
    // Keep the powered connector visible while Sway omits current_mode.
    // The connector alone must not promote an advertised refresh rate or
    // fabricate HDR/scanout evidence during that gap.
    let details = primary.filter(|out| virtual_output
        || current_mode_fields(out).and_then(|(_, _, refresh)| refresh).is_some());
    let view = details.and_then(|_| parse(data, virtual_output));
    Some(OutputSummary {
        view,
        internal_active: internal.is_some(),
        external_active: external.is_some(),
        virtual_active: virtual_out.is_some(),
        active_connector: primary.and_then(|o| o.get("name")?.as_str()).map(str::to_owned),
        refresh_mhz: details.and_then(mode_refresh_mhz),
        hdr: details.and_then(|o| o.get("hdr")?.as_bool()),
    })
}

// Sway clears its rolling physical history on unmap/destroy and exposes a
// frozen sample only once the NEXT menu maps. Never poll, force a repaint,
// or treat a Wayland barrier or an empty frame history as scanout evidence.
pub(crate) struct DrawerCloseWindow {
    started: std::time::Instant,
    watchdog: super::scanout_guard::ScanoutWatchdog,
    token: std::sync::Arc<()>,
    sample_due: bool,
}

#[derive(Default)]
struct CloseEpoch {
    latest: Option<std::sync::Arc<()>>,
    window: Option<DrawerCloseWindow>,
}

impl CloseEpoch {
    fn begin(&mut self, token: &std::sync::Arc<()>) {
        self.latest = Some(token.clone());
        self.window = None;
    }

    fn current(&self, token: &std::sync::Arc<()>) -> bool {
        self.latest.as_ref().is_some_and(|v| std::sync::Arc::ptr_eq(v, token))
    }

    fn release(&mut self, window: DrawerCloseWindow) {
        if self.current(&window.token) { self.window = Some(window); }
    }

    fn take_due(&mut self) -> Option<DrawerCloseWindow> {
        if self.window.as_ref().is_some_and(|w| w.sample_due) { self.window.take() } else { None }
    }
}

static CLOSED_DRAWER: std::sync::Mutex<CloseEpoch> =
    std::sync::Mutex::new(CloseEpoch { latest: None, window: None });

impl DrawerCloseWindow {
    fn new() -> Self {
        let mut watchdog = super::scanout_guard::ScanoutWatchdog::default();
        watchdog.begin_overlay_drawer_close(0);
        Self { started: std::time::Instant::now(), watchdog, token: std::sync::Arc::new(()), sample_due: false }
    }

    pub(crate) fn begin() -> Self {
        let window = Self::new();
        CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).begin(&window.token);
        tracing::debug!("Odin drawer close: unmapping, scanout unconfirmed");
        window
    }

    pub(crate) fn released(self) {
        tracing::debug!(release_ms = self.started.elapsed().as_millis() as u64,
            "Odin drawer close: destroy acknowledged, awaiting a physical window");
        CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).release(self);
    }
}

pub(crate) fn next_menu_frame() {
    if let Some(w) = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).window.as_mut() {
        w.sample_due = true;
    }
}

// Aggregate eligibility alone cannot establish stable return to a game.
// Use the existing three-way join of wp_presentation, KMS vblanks and observed
// FB changes on the same DSI primary. Never stitch a later live snapshot to it.
fn verified_close_times(data: &Value) -> Option<Vec<u64>> {
    let out = powered_output(data, false)?;
    let evidence = out.get("aurora_before_menu")?;
    let raw = evidence.get("xwayland_per_frame")?;
    let Some(View::Output { frames, confirmed }) = parse(data, false) else { return None };
    if !(3..=120).contains(&frames) || frames != confirmed { return None; }
    let rows = raw.get("feedback")?.as_array()?;
    if rows.len() != usize::from(frames) { return None; }
    rows.iter().map(|f| f.get("present_ns")?.as_u64()).collect()
}

pub(crate) fn schedule_close_sample(rt: &tokio::runtime::Runtime) {
    let Some(mut window) = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).take_due() else { return };
    let Some(request) = Request::detect(false) else { return };
    rt.spawn(async move {
        use crate::bigpicture::system::SystemStatus;
        let sample = request.outputs().await.and_then(|outputs| verified_close_times(&outputs));
        let stats = sample.as_deref().and_then(SystemStatus::joined_interval_stats);
        let frames = sample.as_ref().and_then(|s| u8::try_from(s.len()).ok());
        let (cpu_pct, gpu_pct) = SystemStatus::cached_host_load();
        let state = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner());
        if !state.current(&window.token) { return; }
        let confirmed = stats.is_some() && frames.is_some_and(|n| window.watchdog.confirm_drawer_window(n, n));
        // Host load is contextual and is never evidence of direct presentation.
        tracing::info!(?frames, confirmed, intervals_ms = ?stats, ?cpu_pct, ?gpu_pct,
            since_close_ms = window.started.elapsed().as_millis() as u64,
            "Odin drawer close: frozen physical presentation window");
    });
}

pub(crate) struct Request {
    socket: PathBuf,
    pid: i32,
    demo: bool,
}

impl Request {
    pub(crate) fn detect(demo: bool) -> Option<Self> {
        let marked = |k| env::var(k).as_deref() == Ok("1");
        if !marked("AURORA_ODIN_SESSION") {
            return None;
        }
        if demo {
            if !marked("AURORA_BEFORE_MENU_FIXTURE")
                || !marked("AURORA_ISOLATED_PROBE")
                || !marked("AURORA_WAYLAND_PROBE")
                || !marked("AURORA_MENU_PROBE")
                || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/tmp/run")
                || Path::new("/dev/input").exists()
                || Path::new("/dev/dri/card1").exists()
            {
                return None;
            }
        } else if super::drm_probe::virtual_session() {
            return None;
        }
        let runtime = env::var_os("XDG_RUNTIME_DIR")?;
        let socket = PathBuf::from(env::var_os("SWAYSOCK")?);
        let pid = env::var("AURORA_SWAY_PID").ok()?.parse::<i32>().ok()?;
        if !socket.is_absolute() || socket.parent() != Some(Path::new(&runtime)) || pid <= 1 {
            return None;
        }
        Some(Self { socket, pid, demo })
    }
    fn display_connection(&self) -> DisplayConnection {
        DisplayConnection { socket: self.socket.clone(), pid: self.pid }
    }

    async fn read_scoped_display(
        self, ticket: &DisplayTicket, request_density: bool,
    ) -> Option<ScopedDisplayQuery> {
        if self.demo { return None; }
        let watch = ticket.watch.as_ref()?;
        let peer = super::recording_scope::ManagedPeer::current()?;
        let instance = socket_instance(&self.socket)?;
        if *watch.retired.borrow() { return None; }
        let result = timeout(Duration::from_millis(400), async {
            let mut socket = UnixStream::connect(&self.socket).await.ok()?;
            let credential = socket.peer_cred().ok()?;
            if credential.pid() != Some(self.pid) || credential.uid() != unsafe { libc::geteuid() } {
                return None;
            }
            // Failed detection/connect/credentials, or a path changing during
            // connect, is not a verified replacement. Never cut a healthy
            // subscription for any of those transient query failures.
            if super::recording_scope::ManagedPeer::current().as_ref() != Some(&peer)
                || socket_instance(&self.socket).as_ref() != Some(&instance)
                || !watch.confirm_query_endpoint(&peer, &instance) { return None; }
            let before = ipc::outputs(&mut socket).await.ok()?;
            let before_ns = monotonic_ns()?;
            let density_before = DensityOutputTarget::from_outputs(&before);
            let probe = if request_density && before_ns >= ticket.floor_ns
                && !*watch.retired.borrow()
                && let Ok(ref target) = density_before
            {
                read_density_between_outputs(target.clone()).await
            } else {
                DensityProbe::NotRequested
            };
            let after = ipc::outputs(&mut socket).await.ok()?;
            let after_ns = monotonic_ns()?;
            if let Some((observation, direct_expires)) = timed_display_observation(&before, &after,
                before_ns, after_ns, ticket.floor_ns, std::time::Instant::now()) {
                Some(ScopedDisplayQuery::Observed(ScopedDisplayReceipt {
                    connection: instance.clone(), observation, direct_expires,
                    density: Some(DensityObservation {
                        before: density_before, after: DensityOutputTarget::from_outputs(&after), probe,
                    }),
                }))
            } else {
                let reason = joined_missing_nominal_mode(&before, &after, before_ns, after_ns, ticket.floor_ns)?;
                Some(ScopedDisplayQuery::Missing { connection: instance.clone(), reason })
            }
        }).await.ok().flatten()?;
        if super::recording_scope::ManagedPeer::current().as_ref() != Some(&peer)
            || socket_instance(&self.socket).as_ref() != Some(&instance) || *watch.retired.borrow()
        { return None; }
        let mut result = result;
        if let ScopedDisplayQuery::Observed(receipt) = &mut result {
            if receipt.direct_expires.is_none_or(|expires| std::time::Instant::now() >= expires) {
                receipt.observation.direct_scanout = None;
            }
        }
        Some(result)
    }

    pub(crate) async fn read_summary(self) -> Option<OutputSummary> {
        parse_summary(&self.outputs().await?, self.demo)
    }

    /// Read-only. Available without a recording grant; never returns scene or
    /// account identity. Ambiguous topology, fixture and missing mode yield None.
    pub(crate) async fn read_current_mode(self) -> Option<CurrentOutputMode> {
        current_output_mode(&self.verified_mode_outputs().await?)
    }

    /// Properties can describe the orientation of the active physical display,
    /// not the game's render buffer or an applied resolution override.
    pub(crate) async fn read_property_display_size(self) -> Option<(u32, u32)> {
        if self.demo { return None; }
        let scope = display_scope(crate::odin_resume::recovery::global_wake_epoch())?;
        if scope.connection.as_ref() != Some(&self.display_connection()) { return None; }
        let cache = DISPLAY_FEEDBACK.try_lock().ok()?;
        cache.current_property_size_with_watch(&scope, std::time::Instant::now(), cache.watch.as_ref())
    }

    async fn verified_mode_outputs(&self) -> Option<Value> {
        if self.demo { return None; }
        let peer = super::recording_scope::ManagedPeer::current()?;
        let outputs = self.outputs().await?;
        if super::recording_scope::ManagedPeer::current().as_ref() != Some(&peer) {
            return None;
        }
        Some(outputs)
    }

    pub(crate) async fn read_panel_hz(self) -> Option<String> {
        if self.demo {
            return None;
        }
        panel_hz(&self.outputs().await?)
    }

    async fn outputs(&self) -> Option<Value> {
        timeout(Duration::from_millis(400), async {
            let mut socket = UnixStream::connect(&self.socket).await.ok()?;
            let peer = socket.peer_cred().ok()?;
            // SAFETY: geteuid has no preconditions.
            if peer.pid() != Some(self.pid) || peer.uid() != unsafe { libc::geteuid() } {
                return None;
            }
            ipc::outputs(&mut socket).await.ok()
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture_output(connector: &str, hdr: Option<bool>, width: u32, mhz: u32) -> Value {
        let mut out = json!({"name":connector,"id":17,"active":true,"power":true,
            "current_mode":{"width":width,"height":1080,"refresh":mhz},
            "aurora_before_menu":{"version":1,"frames":12,"hardware":12,"direct":0,"zero_copy":0}});
        if let Some(hdr) = hdr { out["hdr"] = json!(hdr); }
        json!([out])
    }

    fn fixture_scope(wake: u64, pid: i32) -> DisplayScope {
        DisplayScope { wake, connection: Some(DisplayConnection { socket: PathBuf::from("/tmp/fixture-sway.sock"), pid }) }
    }

    fn fixture_receipt(data: &Value, inode: u64) -> ScopedDisplayReceipt {
        ScopedDisplayReceipt { connection: SocketInstance { dev: 1, inode, ctime: 2, ctime_ns: 3 },
            observation: display_observation(data).unwrap(), direct_expires: None, density: None }
    }

    fn density_fixture_receipt(
        before: &Value, after: &Value, probe: DensityProbe, inode: u64,
    ) -> ScopedDisplayReceipt {
        let mut receipt = fixture_receipt(after, inode);
        receipt.density = Some(DensityObservation {
            before: DensityOutputTarget::from_outputs(before),
            after: DensityOutputTarget::from_outputs(after),
            probe,
        });
        receipt
    }

    fn density_fixture_output() -> Value {
        let mut data = fixture_output("DSI-1", Some(false), 1920, 120_000);
        data[0]["transform"] = json!("normal");
        data
    }

    fn density_fixture_probe() -> DensityProbe {
        DensityProbe::Read(Some(DrmDensityRead {
            mode: (1920, 1080, 120_000), millimeters: (154, 87),
        }))
    }

    #[test]
    fn m33j_broker_density_is_within_ttl_and_retires_on_replug_or_wake() {
        use CurrentOutputDensityReadback::{Unavailable, Verified};
        use OutputDensityUnavailableReason::Pending;

        let now = std::time::Instant::now();
        let done = now + Duration::from_millis(40);
        let scope = fixture_scope(7, 41);
        let wake = fixture_scope(8, 41);
        let data = density_fixture_output();
        let first = density_fixture_receipt(&data, &data, density_fixture_probe(), 10);
        let (watch, _signal) = DisplayWatch::acknowledged(41u32, first.connection.clone(), 0);
        let mut cache = FeedbackCache::default();
        cache.request_density(&scope, now);
        let ticket = cache.begin(&scope, now).unwrap();
        assert!(cache.density_due(now));
        cache.finish(&ticket, done, Some(first.clone()));
        // The in-memory emitter fixture intentionally has no real watch or
        // socket. Supply an explicit synthetic acknowledged endpoint to the
        // same production publication and read barriers.
        assert_eq!(cache.density_with_watch::<u32>(&scope, done, None), Unavailable(Pending));
        cache.record_density(&ticket, &first, Some(&watch));
        let Verified(density) = cache.density_with_watch(&scope, done, Some(&watch)) else {
            panic!("authenticated matching endpoint should publish density");
        };
        assert_eq!(density.output.output_node, Some(17));
        let (different_socket, _signal) = DisplayWatch::acknowledged(
            41u32, SocketInstance { inode: 11, ..first.connection.clone() }, 0,
        );
        assert_eq!(cache.density_with_watch(&scope, done, Some(&different_socket)), Unavailable(Pending));
        assert_eq!(cache.density_with_watch(&wake, done, Some(&watch)), Unavailable(Pending));
        assert_eq!(cache.density_with_watch(&scope, now + DISPLAY_TTL, Some(&watch)), Unavailable(Pending));

        let refresh = now + DENSITY_REFRESH;
        cache.request_density(&scope, refresh);
        let old = cache.begin(&scope, refresh).unwrap();
        assert!(cache.density_due(refresh));
        assert_eq!(cache.density_with_watch(&scope, refresh, Some(&watch)), Verified(density.clone()));
        watch.retired.send_replace(true);
        assert_eq!(cache.density_with_watch(&scope, refresh, Some(&watch)), Unavailable(Pending));
        cache.retire_output(None, refresh);
        cache.finish(&old, refresh, Some(first));
        assert!(cache.output_density.is_none());

        // Same connector, node and pixels, but a new output-watch epoch.
        let retry = refresh + DISPLAY_RETRY_MIN;
        let second = density_fixture_receipt(&data, &data, density_fixture_probe(), 10);
        let (renewed, _signal) = DisplayWatch::acknowledged(41u32, second.connection.clone(), 1);
        let new = cache.begin(&scope, retry).unwrap();
        cache.finish(&new, retry, Some(second.clone()));
        cache.record_density(&new, &second, Some(&renewed));
        let Verified(after) = cache.density_with_watch(&scope, retry, Some(&renewed)) else {
            panic!("a new acknowledged epoch with fresh proof should recover");
        };
        assert!(after.output.generation > density.output.generation);
        assert_eq!(after.output.output_node, density.output.output_node);
        cache.observe_scope(&wake, retry);
        assert_eq!(cache.density_with_watch(&wake, retry, Some(&renewed)), Unavailable(Pending));
    }

    #[test]
    fn m33j_broker_density_retires_on_missing_dimensions_or_transform_mismatch() {
        use CurrentOutputDensityReadback::{Unavailable, Verified};
        use OutputDensityUnavailableReason::{IdentityOrViewportMismatch, NoVerifiedEdid, Pending};

        let now = std::time::Instant::now();
        let scope = fixture_scope(7, 41);
        let data = density_fixture_output();
        let mut changed = data.clone();
        changed[0]["transform"] = json!("flipped");
        let first = density_fixture_receipt(&data, &data, density_fixture_probe(), 10);
        let (watch, _signal) = DisplayWatch::acknowledged(41u32, first.connection.clone(), 0);
        let mut cache = FeedbackCache::default();
        let ticket = cache.begin(&scope, now).unwrap();
        assert!(!cache.density_due(now));
        cache.finish(&ticket, now, Some(first.clone()));
        cache.record_density(&ticket, &first, Some(&watch));
        assert!(matches!(cache.density_with_watch(&scope, now, Some(&watch)), Verified(_)));

        // An ordinary query with identical full identity must not renew an
        // older DRM proof. A transform change must retire it immediately.
        let later = now + Duration::from_millis(400);
        let ordinary = density_fixture_receipt(&data, &data, DensityProbe::NotRequested, 10);
        cache.record_density(&ticket, &ordinary, Some(&watch));
        assert!(matches!(cache.density_with_watch(&scope, later, Some(&watch)), Verified(_)));
        let other_transform = density_fixture_receipt(&changed, &changed, DensityProbe::NotRequested, 10);
        cache.record_density(&ticket, &other_transform, Some(&watch));
        assert_eq!(cache.density_with_watch(&scope, later, Some(&watch)), Unavailable(Pending));

        for (after, probe, expected) in [
            (&changed, density_fixture_probe(), IdentityOrViewportMismatch),
            (&data, DensityProbe::Read(None), NoVerifiedEdid),
            (&data, DensityProbe::Pending, Pending),
        ] {
            let failed = density_fixture_receipt(&data, after, probe, 10);
            cache.record_density(&ticket, &failed, Some(&watch));
            assert_eq!(cache.density_with_watch(&scope, later, Some(&watch)), Unavailable(expected));
        }
    }


    fn live_fixture(activation: u64, seq: u32, at: u64, direct: Option<bool>) -> Value {
        let mut output = fixture_output("DSI-1", Some(false), 1920, 60000);
        output[0]["aurora_live_output"] = json!({
            "version":1,"activation":activation,"commit_seq":seq,"present_ns":at,"direct":direct
        });
        output
    }

    fn w52_series_fixture(seq: u64, ns: u64) -> Value {
        json!({"version":1, "valid":true, "activation":5, "resource_epoch":17,
            "output_generation":22, "series_epoch":3, "ttl_ns":2_000_000_000u64,
            "frames":[{"source_seq":seq,"commit_seq":u32::MAX-2,"present_ns":ns},
            {"source_seq":seq+1,"commit_seq":2,"present_ns":ns+8_000_000},
            {"source_seq":seq+2,"commit_seq":10,"present_ns":ns+32_000_000}]})
    }

    #[test]
    fn w52_night_sdr_identity_uses_real_legacy_output_and_retires_context() {
        let scope=fixture_scope(1,77);
        let t=std::time::Instant::now();
        let mut cache=FeedbackCache::default();
        let accept=|cache:&mut FeedbackCache,now,connector,hdr| {
            let ticket=cache.begin(&scope,now).unwrap();
            cache.finish(&ticket,now,Some(fixture_receipt(&fixture_output(connector,hdr,1920,60000),22)));
        };
        accept(&mut cache,t,"DSI-1",Some(false));
        let a=cache.night_sdr_identity(&scope,t).unwrap();
        assert_ne!(a.0,0);
        assert!(cache.night_sdr_identity(&fixture_scope(2,77),t).is_none());
        assert!(cache.night_sdr_identity(&scope,t+DISPLAY_TTL).is_none());
        // Even if same connector/Bool returns after a real context retirement,
        // the previous contact must not survive. No optional DRM flip needed.
        cache.retire_output(None,t);
        assert!(cache.night_sdr_identity(&scope,t).is_none());
        let t=t+DISPLAY_RETRY_MIN;
        accept(&mut cache,t,"DSI-1",Some(false));
        let b=cache.night_sdr_identity(&scope,t).unwrap();
        assert_ne!(a,b);
        let t=t+DISPLAY_TTL;
        accept(&mut cache,t,"HDMI-A-1",Some(false));
        let external=cache.night_sdr_identity(&scope,t).unwrap();
        assert_ne!(b,external,"legitimate external SDR uses the same original gate");
        let t=t+DISPLAY_TTL;
        accept(&mut cache,t,"HDMI-A-1",Some(true));
        assert!(cache.night_sdr_identity(&scope,t).is_none());
        let t=t+DISPLAY_TTL;
        accept(&mut cache,t,"HDMI-A-1",None);
        assert!(cache.night_sdr_identity(&scope,t).is_none());
    }

    #[test]
    fn w52_game_present_wire_fails_closed_without_disabling_output_receipts() {
        let start = 2_100_000_000u64;
        let now = start+32_000_000;
        let good = w52_series_fixture(45,start);
        let decode = |v: &Value| GameSeries::parse(v,5,now);
        assert!(decode(&good).is_some());
        for (key,value) in [("version",json!(2)),("valid",json!(false)),("valid",json!(1)),
            ("activation",json!(4)),("activation",json!(0)),("resource_epoch",json!(0)),
            ("resource_epoch",json!(u64::MAX)),("output_generation",json!(0)),
            ("series_epoch",json!(0)),("series_epoch",json!(u64::MAX)),("ttl_ns",json!(1)),
            ("frames",json!([])),("frames",json!(vec![good["frames"][0].clone();121]))] {
            let mut raw=good.clone(); raw[key]=value;
            assert!(decode(&raw).is_none(),"{key}");
        }
        for (index,key,value) in [(0,"source_seq",json!(0)),(1,"source_seq",json!(45)),
            (1,"source_seq",json!(47)),(1,"commit_seq",json!(0)),(1,"commit_seq",json!(u64::MAX)),
            (1,"commit_seq",json!(u32::MAX-3)),(1,"commit_seq",json!(u32::MAX-2)),
            (1,"present_ns",json!(start)),(2,"present_ns",json!(now+1)),
            (0,"present_ns",json!(now-GAME_PRESENT_TTL_NS))] {
            let mut raw=good.clone(); raw["frames"][index][key]=value;
            assert!(decode(&raw).is_none(),"{index} {key}");
        }
        let recv=std::time::Instant::now();
        let mut out=live_fixture(5,12,now,Some(true));
        let mut read=|row: Option<&Value>| {
            out[0]["aurora_game_present_series"]=row.cloned().unwrap_or(Value::Null);
            let (obs,_) = timed_display_observation(&out,&out,now,now,start,recv).unwrap();
            assert_eq!(obs.direct_scanout,Some(true));
            obs.game_series
        };
        assert!(read(None).is_none()); // old independent recipe
        assert!(read(Some(&good)).is_some());
        let mut bad=good; bad["version"]=json!(9);
        assert!(read(Some(&bad)).is_none());
    }

    #[test]
    fn w52_game_present_ring_uses_only_fresh_adjacent_samples_and_never_refreshes_ttl() {
        let start=10_000_000_000u64;
        let raw=w52_series_fixture(60,start);
        let seen=start+32_000_000;
        let s = GameSeries::parse(&raw,5,seen).unwrap();
        let ring = s.fresh_ring(17,22,start,seen).unwrap();
        let stats = ring.stats().unwrap();
        assert_eq!((ring.len(),ring.latest(),stats.min_ms,stats.avg_ms,stats.max_ms),
            (2,Some(24.0),8.0,16.0,24.0));
        assert!(s.fresh_ring(18,22,start,seen).is_none());
        assert!(s.fresh_ring(17,23,start,seen).is_none());
        assert!(s.fresh_ring(17,22,0,seen).is_none());
        assert!(s.fresh_ring(17,22,start,seen-1).is_none());
        let later=GameSeries::parse(&raw,5,seen+100).unwrap();
        assert!(later.follows(&s));
        assert_eq!(later.fresh_ring(17,22,start+1,seen+100).unwrap().len(),1);
        assert_eq!(later.fresh_ring(17,22,start,start+GAME_PRESENT_TTL_NS).unwrap().len(),1);
        assert!(later.fresh_ring(17,22,start,start+GAME_PRESENT_TTL_NS+8_000_000).is_none());
        assert!(later.fresh_ring(17,22,seen+1,seen+101).is_none());
    }

    #[test]
    fn w52_game_present_watch_requires_same_peer_incarnation_socket_activation_and_floors() {
        let start=10_000_000_000u64;
        let ns=start+32_000_000;
        let out=live_fixture(5,12,ns,Some(true));
        let mut receipt=fixture_receipt(&out,31);
        receipt.observation.game_series=GameSeries::parse(&w52_series_fixture(50,start),5,ns);
        let owner=(7,11); // synthetic compositor identity + birth
        let (mut watch,_)=DisplayWatch::acknowledged(owner,receipt.connection.clone(),start);
        let ring=|r: &ScopedDisplayReceipt,w: &DisplayWatch<(i32,i32)>,p: &(i32,i32),floor|
            r.game_ring_for_watch(w,p,17,22,floor,ns);
        assert_eq!(ring(&receipt,&watch,&owner,start).unwrap().len(),2);
        assert!(ring(&receipt,&watch,&(7,12),start).is_none());
        let mut other=receipt.clone(); other.connection.inode+=1;
        assert!(ring(&other,&watch,&owner,start).is_none());
        other=receipt.clone(); other.observation.live.as_mut().unwrap().activation+=1;
        assert!(ring(&other,&watch,&owner,start).is_none());
        watch.floor_ns=start+1;
        assert_eq!(ring(&receipt,&watch,&owner,start).unwrap().len(),1);
        assert!(ring(&receipt,&watch,&owner,ns).is_none());
        watch.retired.send_replace(true);
        assert!(ring(&receipt,&watch,&owner,start).is_none());
    }

    #[test]
    fn w52_game_present_overlap_is_immutable_and_independent_epochs_never_join() {
        let start=100_000_000u64;
        let good=w52_series_fixture(11,start);
        let old=GameSeries::parse(&good,5,start+40_000_000).unwrap();
        for (key,value) in [("present_ns",json!(start+9_000_000)),("commit_seq",json!(4))] {
            let mut changed=good.clone(); changed["frames"][1][key]=value;
            assert!(!GameSeries::parse(&changed,5,start+41_000_000).unwrap().follows(&old));
        }
        for (key,val) in [("series_epoch",4),("output_generation",23),("resource_epoch",18)] {
            let mut diff=good.clone(); diff[key]=json!(val);
            assert!(!GameSeries::parse(&diff,5,start+41_000_000).unwrap().follows(&old));
        }
        let mut slid=good.clone();
        let rows=slid["frames"].as_array_mut().unwrap();
        rows.remove(0); rows.push(json!({"source_seq":14,"commit_seq":28,"present_ns":start+42_000_000}));
        let next=GameSeries::parse(&slid,5,start+43_000_000).unwrap();
        assert!(next.follows(&old)); assert!(!old.follows(&next));
        let mut dense=good;
        dense["frames"]=json!((0..120u64).map(|i| json!({"source_seq":i+1,"commit_seq":i+2,
            "present_ns":start+i*1_000_000})).collect::<Vec<_>>());
        let full=GameSeries::parse(&dense,5,start+120_000_000).unwrap();
        assert_eq!(full.frames.len(),120);
        assert_eq!(full.fresh_ring(17,22,start,start+120_000_000).unwrap().len(),60);
    }

    fn m46z_frame_feedback_output(
        mhz: u32, activation: u64, epoch: u64, output: u32, frames: &[(u64, u32, u64)],
    ) -> Value {
        let (commit, at, direct) = frames.last().map_or((0, 0, None),
            |&(_, commit, at)| (commit, at, Some(true)));
        let mut data = live_fixture(activation, commit, at, direct);
        data[0]["current_mode"]["refresh"] = json!(mhz);
        data[0]["aurora_game_present_series"] = json!({
            "version": 1, "valid": !frames.is_empty(), "activation": activation,
            "resource_epoch": 17, "output_generation": output, "series_epoch": epoch,
            "ttl_ns": GAME_PRESENT_TTL_NS,
            "frames": frames.iter().map(|&(source, commit, at)| json!({
                "source_seq": source, "commit_seq": commit, "present_ns": at,
            })).collect::<Vec<_>>(),
        });
        data
    }

    #[test]
    fn m46z_frame_feedback_drop_and_mode_switch_show_only_recovered_intervals() {
        let t = 3_000_000_000_u64;
        let recv = std::time::Instant::now();
        let old = m46z_frame_feedback_output(120_000, 5, 3, 22,
            &[(1, 11, t), (2, 13, t + 8_000_000)]);
        let old_seen = t + 9_000_000;
        let (obs, _) = timed_display_observation(&old, &old, old_seen, old_seen, t, recv).unwrap();
        let old_ring = obs.game_series.unwrap().fresh_ring(17, 22, t, old_seen).unwrap();
        assert_eq!((old_ring.len(), old_ring.latest()), (1, Some(8.0)));

        // The producer reset the series after an unpresented attachment.
        // New output evidence can be valid while the game history is not.
        let resumed_at = t + 200_000_000;
        let first = m46z_frame_feedback_output(120_000, 5, 4, 22, &[(1, 28, resumed_at)]);
        let (crossed_drop, _) =
            timed_display_observation(&old, &first, old_seen, resumed_at, t, recv).unwrap();
        assert_eq!(crossed_drop.direct_scanout, Some(true));
        assert!(crossed_drop.game_series.is_none());
        let (one_frame, _) =
            timed_display_observation(&first, &first, resumed_at, resumed_at, t, recv).unwrap();
        assert!(one_frame.game_series.unwrap().fresh_ring(17, 22, t, resumed_at).is_none());
        let resumed = m46z_frame_feedback_output(120_000, 5, 4, 22,
            &[(1, 28, resumed_at), (2, 30, resumed_at + 9_000_000)]);
        let resumed_seen = resumed_at + 9_000_000;
        let (obs, _) =
            timed_display_observation(&first, &resumed, resumed_at, resumed_seen, t, recv).unwrap();
        let ring = obs.game_series.unwrap().fresh_ring(17, 22, t, resumed_seen).unwrap();
        assert_eq!((ring.len(), ring.latest()), (1, Some(9.0)));

        // A real modeset changes activation. Nominal refresh and a measured
        // interval are separate evidence; 59.94 Hz does not synthesize a frame.
        let switch = resumed_seen + 20_000_000;
        let blank = m46z_frame_feedback_output(59_940, 6, 5, 23, &[]);
        assert!(timed_display_observation(&resumed, &blank, resumed_seen, switch, t, recv).is_none());
        let (obs, _) = timed_display_observation(&blank, &blank, switch, switch, t, recv).unwrap();
        assert_eq!(obs.target.mode.refresh_mhz, 59_940);
        assert!(obs.game_series.is_none());
        let new_first = m46z_frame_feedback_output(59_940, 6, 5, 23, &[(1, 31, switch)]);
        let new_second = m46z_frame_feedback_output(59_940, 6, 5, 23,
            &[(1, 31, switch), (2, 34, switch + 20_000_000)]);
        let now = switch + 20_000_000;
        let (obs, _) = timed_display_observation(&new_first, &new_second, switch, now, t, recv).unwrap();
        let series = obs.game_series.unwrap();
        assert!(series.fresh_ring(17, 22, t, now).is_none());
        assert!(series.fresh_ring(17, 23, switch + 1, now).is_none());
        let ring = series.fresh_ring(17, 23, switch, now).unwrap();
        assert_eq!((ring.len(), ring.latest()), (1, Some(20.0)));
    }

    #[test]
    fn m49x_property_axes_are_from_accepted_bracket_not_unrelated_later_reply() {
        let now = std::time::Instant::now();
        let scope = fixture_scope(19, 42);
        let socket = SocketInstance { dev: 1, inode: 55, ctime: 2, ctime_ns: 3 };
        let (watch, _rx) = DisplayWatch::acknowledged(1u32, socket.clone(), 10);
        let mut panel = fixture_output("DSI-1", Some(false), 1080, 120_000);
        panel[0]["current_mode"]["height"] = json!(1920);
        panel[0]["transform"] = json!("90");
        panel[0]["scale"] = json!(1.42);
        panel[0]["rect"] = json!({"width":1352,"height":760});
        let mut late = panel.clone();
        late[0]["name"] = json!("DP-1");
        late[0]["id"] = json!(99);
        late[0]["transform"] = json!("normal");
        late[0]["scale"] = json!(1.5);
        // The old independent reply admitted this width/height because the
        // UI's native-or-transposed extent check alone cannot join identity.
        assert_eq!(property_display_size(&late), Some((1080,1920)));
        assert!(joined_display_observation(&panel, &late).is_none());
        let mut cache = FeedbackCache { scope: Some(scope.clone()), seq: 1,
            observed_generation: 1, ..Default::default() };
        let observation = joined_display_observation(&panel, &panel).unwrap();
        cache.accepted = Some(AcceptedDisplay { scope: scope.clone(), request: 1,
            observed_generation: 1, began: now, received: now,
            receipt: ScopedDisplayReceipt { connection: socket.clone(), observation,
                direct_expires: None, density: None } });
        assert_eq!(cache.current_property_size_with_watch(&scope, now, Some(&watch)), Some((1920,1080)));
        // The projection is retired by exactly the existing nominal gate:
        // an old scope, missing/retired watch, wrong socket or an expired
        // receipt cannot carry either dimensions or direction into a new view.
        assert_eq!(cache.current_property_size_with_watch(&fixture_scope(20,42), now, Some(&watch)), None);
        assert_eq!(cache.current_property_size_with_watch::<u32>(&scope, now, None), None);
        assert_eq!(cache.current_property_size_with_watch(&scope, now + DISPLAY_TTL, Some(&watch)), None);
        let (other, _rx) = DisplayWatch::acknowledged(1u32,
            SocketInstance { inode: 56, ..socket.clone() }, 10);
        assert_eq!(cache.current_property_size_with_watch(&scope, now, Some(&other)), None);
        watch.retired.send_replace(true);
        assert_eq!(cache.current_property_size_with_watch(&scope, now, Some(&watch)), None);
        let (fresh, _rx) = DisplayWatch::acknowledged(1u32, socket.clone(), 11);
        let second = joined_display_observation(&late, &late).unwrap();
        cache.seq = 2;
        cache.observed_generation = 2;
        cache.accepted = Some(AcceptedDisplay { scope: scope.clone(), request: 2,
            observed_generation: 2, began: now, received: now,
            receipt: ScopedDisplayReceipt { connection: socket, observation: second,
                direct_expires: None, density: None } });
        assert_eq!(cache.current_property_size_with_watch(&scope, now, Some(&fresh)), Some((1080,1920)));
    }

    #[test]
    fn m49x_fractional_layout_axes_preserve_native_mode_and_missing_transform_is_unknown() {
        let mut panel = fixture_output("DSI-1", Some(false),1080,120_000);
        panel[0]["current_mode"]["height"] = json!(1920);
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for (transform, expected) in [("normal",(1080,1920)),("90",(1920,1080)),
                ("180",(1080,1920)),("270",(1920,1080)),("flipped-90",(1920,1080))] {
                panel[0]["scale"] = json!(scale);
                panel[0]["transform"] = json!(transform);
                panel[0]["rect"] = json!({"width":777,"height":333});
                let joined = joined_display_observation(&panel, &panel).unwrap();
                assert_eq!(joined.property_size, Some(expected));
                assert_eq!((joined.target.mode.width_px, joined.target.mode.height_px), (1080,1920));
            }
        }
        for bad in [json!(null), json!(45), json!("unknown")] {
            panel[0]["transform"] = bad;
            let joined = joined_display_observation(&panel, &panel).unwrap();
            assert_eq!(joined.property_size, None);
            assert_eq!(joined.target.mode.refresh_mhz, 120000);
        }
        panel[0].as_object_mut().unwrap().remove("transform");
        assert_eq!(joined_display_observation(&panel, &panel).unwrap().property_size, None);
        let mut rotated = panel.clone();
        rotated[0]["transform"] = json!("90");
        assert!(joined_display_observation(&panel, &rotated).is_none());
        let mut resized = rotated.clone();
        resized[0]["scale"] = json!(1.42);
        assert!(joined_display_observation(&rotated, &resized).is_none());
    }

    #[test]
    fn m48y_scale_only_transition_cannot_publish_torn_game_or_output_feedback() {
        let t = 5_000_000_000_u64;
        let before_ns = t + 8_000_000;
        let after_ns = t + 16_000_000;
        let now = std::time::Instant::now();
        let mut before = m46z_frame_feedback_output(120_000, 5, 3, 22,
            &[(1, 11, t), (2, 12, before_ns)]);
        let mut after = m46z_frame_feedback_output(120_000, 5, 3, 22,
            &[(1, 11, t), (2, 12, before_ns), (3, 13, after_ns)]);
        before[0]["scale"] = json!(1);
        after[0]["scale"] = json!(1.25);
        assert_eq!(current_output_mode(&before), current_output_mode(&after));
        assert!(timed_display_observation(&before, &after, before_ns, after_ns, t, now).is_none(),
            "same connector/mode/activation do not prove a continuous scale context");

        // A new foreground at the settled scale may establish new game
        // evidence, but may not join the earlier foreground's history.
        before[0]["scale"] = json!(1.25);
        after[0]["aurora_game_present_series"]["resource_epoch"] = json!(18);
        let (joined, _) =
            timed_display_observation(&before, &after, before_ns, after_ns, t, now).unwrap();
        assert_eq!(joined.direct_scanout, Some(true));
        assert!(joined.game_series.is_none());
        let (fresh, _) =
            timed_display_observation(&after, &after, after_ns, after_ns, t, now).unwrap();
        let fresh = fresh.game_series.unwrap();
        assert!(fresh.fresh_ring(17, 22, t, after_ns).is_none());
        assert_eq!(fresh.fresh_ring(18, 22, before_ns, after_ns).unwrap().latest(), Some(8.0));
    }

    #[test]
    fn m48y_scale_bracket_rejects_missing_or_malformed_witness_but_keeps_legacy() {
        let legacy = fixture_output("DSI-1", Some(false), 1920, 120_000);
        assert!(joined_display_observation(&legacy, &legacy).is_some());
        let mut numeric = legacy.clone();
        numeric[0]["scale"] = json!(1);
        let mut real = legacy.clone();
        real[0]["scale"] = json!(1.0);
        assert!(joined_display_observation(&numeric, &real).is_some());
        assert!(joined_display_observation(&legacy, &numeric).is_none());
        assert!(joined_display_observation(&numeric, &legacy).is_none());

        for bad in [json!(null), json!("1.0"), json!(0), json!(-1.5), json!(true)] {
            let mut invalid = legacy.clone();
            invalid[0]["scale"] = bad;
            assert!(joined_display_observation(&invalid, &invalid).is_none());
        }
    }

    #[test]
    fn m46z_frame_feedback_invalid_game_clock_never_poison_independent_output() {
        let start = 5_000_000_000_u64;
        let now = start + 40_000_000;
        let recv = std::time::Instant::now();
        let good = m46z_frame_feedback_output(120_000, 5, 3, 22,
            &[(1, 11, start), (2, 13, start + 8_000_000), (3, 14, start + 17_000_000)]);
        let (obs, _) = timed_display_observation(&good, &good, now, now, start, recv).unwrap();
        assert!(obs.game_series.unwrap().fresh_ring(17, 22, start, now - 1).is_none());
        for at in [start - 1, start, now + 1, u64::MAX] {
            let mut bad = good.clone();
            bad[0]["aurora_game_present_series"]["frames"][1]["present_ns"] = json!(at);
            let (obs, _) = timed_display_observation(&good, &bad, now, now, start, recv).unwrap();
            assert!(obs.game_series.is_none(), "invalid game stamp {at}");
            assert_eq!((obs.target.mode.refresh_mhz, obs.direct_scanout), (120_000, Some(true)));
        }
        let (obs, _) = timed_display_observation(&good, &good, now, now, start, recv).unwrap();
        let series = obs.game_series.unwrap();
        let expires = start + GAME_PRESENT_TTL_NS;
        assert_eq!(series.fresh_ring(17, 22, start, expires - 1).unwrap().len(), 2);
        assert_eq!(series.fresh_ring(17, 22, start, expires).unwrap().latest(), Some(9.0));
        assert!(series.fresh_ring(17, 22, start, expires + 8_000_000).is_none());
    }

    #[test]
    fn w52_dsi_mapping_is_same_real_flip_not_hdr_bool_inventory_or_request() {
        let recv = std::time::Instant::now();
        let epoch = 1_000_000;
        let at = 2_000_000_000;
        let output = |seq: u32, ns: u64, mode: &str| {
            let mut row = fixture_output("DSI-1", Some(mode == "standard-pq"), 1080, 60_000);
            row[0]["aurora_drm_output_flip"] = json!({"version":1,"commit_seq":seq,"present_ns":ns,
                "async":false,"dsi_color":{"version":1,"output_id":17,"activation":epoch,"mapping":mode}});
            row
        };
        let sample = |a: &Value, b: &Value, t0, t1, floor| {
            timed_display_observation(a, b, t0, t1, floor, recv)
                .and_then(|(o, _)| o.dsi.map(|(frame, expiry)| (frame.mode, expiry)))
        };
        for (token, mode) in [("native-pq", DsiAppliedMode::NativePq),
                ("standard-pq", DsiAppliedMode::StandardPq), ("auto", DsiAppliedMode::Auto)] {
            let a = output(u32::MAX, at, token);
            let b = output(0, at + 100, token);
            assert_eq!(sample(&a, &b, at, at + 100, at).unwrap().0, mode);
            assert_eq!(sample(&b, &b, at + 200, at + 200, at).unwrap().1,
                recv + DISPLAY_PRESENT_TTL - Duration::from_nanos(100));
            assert!(sample(&b, &a, at + 200, at + 200, at).is_none());
        }
        let a = output(4, at, "auto");
        for (key, value) in [("version", json!(2)), ("activation", json!(0)), ("activation", json!(epoch+1)),
                ("activation", json!(at)), ("output_id", json!(0)), ("output_id", json!(18)),
                ("mapping", json!("p3-uniform")), ("mapping", json!("requested-auto")), ("mapping", Value::Null)] {
            let mut b = a.clone();
            b[0]["aurora_drm_output_flip"]["dsi_color"][key] = value;
            assert!(sample(&a, &b, at, at, 0).is_none(), "{key}");
        }
        for (key, value) in [("version", json!(2)), ("async", Value::Null),
                ("present_ns", json!(at - 1)), ("commit_seq", json!(u64::MAX)), ("dsi_color", Value::Null)] {
            let mut b = a.clone();
            b[0]["aurora_drm_output_flip"][key] = value;
            assert!(sample(&a, &b, at, at, 0).is_none(), "{key}");
        }
        assert!(sample(&a, &a, at, at+1_000_000_000, 0).is_none(), "expired even if GET_OUTPUTS is fresh");
        assert!(sample(&a, &a, at-1, at, 0).is_none(), "future first frame");
        assert!(sample(&a, &a, at, at, at+1).is_none(), "pre-activation/wake frame");
        for token in ["native-pq", "standard-pq", "auto"] {
            let mut conflict = output(4, at, token);
            conflict[0]["hdr"] = json!(token != "standard-pq");
            assert!(sample(&conflict, &conflict, at, at, 0).is_none(), "conflicting output signal");
        }
        let mut legacy = fixture_output("DSI-1", Some(true), 1080, 60_000);
        legacy[0]["requested"] = json!("auto");
        legacy[0]["available"] = json!(["standard-pq", "native-pq"]);
        assert!(sample(&legacy, &legacy, at, at, 0).is_none());
        assert!(sample(&legacy, &a, at, at, 0).is_none(), "no half-bracket");
        for (key, value) in [("name", json!("DP-1")), ("power", json!(false)), ("active", json!(false)),
                ("id", json!(7)), ("current_mode", Value::Null)] {
            let mut wrong = a.clone(); wrong[0][key] = value;
            assert!(sample(&wrong, &wrong, at, at, 0).is_none(), "{key}");
        }
        let mut mixed = a.clone(); let copy = mixed[0].clone(); mixed.as_array_mut().unwrap().push(copy);
        assert!(sample(&mixed, &mixed, at, at, 0).is_none());
        let mut dual = a.clone();
        dual[0]["aurora_live_output"] = json!({"version":1,"activation":123,"commit_seq":4,"present_ns":at,"direct":true});
        assert!(sample(&dual, &dual, at, at, 0).is_some(), "separate contracts can agree on one flip");
        for (k,v) in [("commit_seq", json!(3)), ("present_ns", json!(at-1)), ("direct", json!(false))] {
            let mut other = dual.clone(); other[0]["aurora_live_output"][k] = v;
            assert!(sample(&other, &other, at, at, 0).is_none(), "{k}");
        }
    }

    #[test]
    fn w52_dsi_actual_mapping_protects_even_false_signal_and_releases_only_fresh_legacy() {
        use crate::bigpicture::color_pass::OutputColorMapping;
        let scope = fixture_scope(1, 77);
        let now = std::time::Instant::now();
        let at = 2_000_000_000u64;
        let mapped = |token: &str, signal: bool| {
            let mut output = live_fixture(500, 7, at, Some(true));
            output[0]["hdr"] = json!(signal);
            output[0]["aurora_drm_output_flip"] = json!({"version":1,"commit_seq":7,"present_ns":at,
                "async":false,"dsi_color":{"version":1,"output_id":17,"activation":100,"mapping":token}});
            output
        };
        let accept = |cache: &mut FeedbackCache, input: &Value, ns, time| {
            let (observation, direct_expires) =
                timed_display_observation(input, input, ns, ns, 0, time).unwrap();
            let mut receipt = fixture_receipt(input, 22);
            receipt.observation = observation;
            receipt.direct_expires = direct_expires;
            cache.next_due = Some(time);
            let ticket = cache.begin(&scope, time).unwrap();
            cache.finish(&ticket, time, Some(receipt));
        };
        for (token, signal, mapping) in [
            ("native-pq", false, OutputColorMapping::NativePq),
            ("auto", false, OutputColorMapping::Auto),
            ("standard-pq", true, OutputColorMapping::StandardPq),
        ] {
            let mut cache = FeedbackCache::default();
            let input = mapped(token, signal);
            accept(&mut cache, &input, at, now);
            let observation = cache.snapshot(&scope, now).color_observation();
            assert_eq!(observation.hdr, Some(signal));
            assert_eq!(observation.mapping, mapping);
            assert!(observation.hdr_protected(false, false));
            let expired = cache.snapshot(&scope, now + DISPLAY_PRESENT_TTL).color_observation();
            assert_eq!(expired.hdr, Some(signal), "raw GET_OUTPUTS has its own freshness");
            assert_eq!(expired.mapping, OutputColorMapping::Unconfirmed);
            assert!(expired.hdr_protected(false, false));
            let resumed = cache.snapshot(&fixture_scope(2, 77), now).color_observation();
            assert_eq!(resumed.hdr, None);
            assert!(!resumed.mapping.confirmed_hdr());
            assert!(resumed.hdr_protected(false, false));
        }
        let mut cache = FeedbackCache::default();
        let active = mapped("auto", false);
        accept(&mut cache, &active, at, now);
        // Dropping the optional mapping on the same physical flip is not a
        // proof that the current mapping went back to ordinary SDR.
        let mut absent = active.clone();
        absent[0]["aurora_drm_output_flip"].as_object_mut().unwrap().remove("dsi_color");
        let t = now + Duration::from_millis(1);
        accept(&mut cache, &absent, at + 1, t);
        assert_eq!(cache.snapshot(&scope, t).color_observation().mapping, OutputColorMapping::Unconfirmed);

        let ns = at + 100_000_000;
        let mut composed = live_fixture(500, 8, ns, Some(false));
        composed[0]["aurora_drm_output_flip"] = json!({"version":1,"commit_seq":8,"present_ns":ns,"async":false});
        let t = now + Duration::from_millis(100);
        accept(&mut cache, &composed, ns, t);
        let exit = cache.snapshot(&scope, t).color_observation();
        assert_eq!(exit.mapping, OutputColorMapping::Legacy);
        assert_eq!(exit.hdr, Some(false));
        assert!(!exit.hdr_protected(false, false));
        assert!(exit.hdr_protected(true, false), "independent protection still vetoes");

        // A malformed advertised mapping is unknown even before any prior
        // valid mapping has been accepted, not a legacy SDR authorization.
        let mut invalid = mapped("unknown", false);
        let mut cache = FeedbackCache::default();
        accept(&mut cache, &invalid, at, now);
        assert_eq!(cache.snapshot(&scope, now).color_observation().mapping, OutputColorMapping::Unconfirmed);
        invalid[0]["aurora_drm_output_flip"].as_object_mut().unwrap().remove("dsi_color");
        let mut legacy = FeedbackCache::default();
        accept(&mut legacy, &invalid, at, now);
        assert_eq!(legacy.snapshot(&scope, now).color_observation().mapping, OutputColorMapping::Legacy);
    }

    #[test]
    fn w52_dsi_broker_never_renews_an_old_frame_or_an_old_activation() {
        let scope = fixture_scope(1, 77);
        let now = std::time::Instant::now();
        let mut cache = FeedbackCache::default();
        let frame = DsiFrame { node: 17, epoch: 100, seq: 7, ns: 1000, mode: DsiAppliedMode::Auto };
        let apply = |cache: &mut FeedbackCache, sample: DsiFrame, t, target_width| {
            let data = fixture_output("DSI-1", Some(false), target_width, 60_000);
            let mut receipt = fixture_receipt(&data, 22);
            receipt.observation.dsi = Some((sample, t + DISPLAY_PRESENT_TTL));
            cache.next_due = Some(t);
            let req = cache.begin(&scope, t).unwrap();
            cache.finish(&req, t, Some(receipt));
        };
        apply(&mut cache, frame, now, 1080);
        assert_eq!(cache.snapshot(&scope, now).dsi_applied, Some(DsiAppliedMode::Auto));
        assert_eq!(cache.snapshot(&scope, now + DISPLAY_PRESENT_TTL).dsi_applied, None);
        assert_eq!(cache.snapshot(&fixture_scope(2, 77), now).dsi_applied, None);
        let later = now + DISPLAY_PRESENT_TTL;
        cache.retire_output(None, later);
        assert_eq!(cache.snapshot(&scope, later).dsi_applied, None);
        apply(&mut cache, DsiFrame { mode: DsiAppliedMode::NativePq, ..frame }, later, 1080);
        assert_eq!(cache.snapshot(&scope, later).dsi_applied, None, "one physical frame cannot have two modes");
        apply(&mut cache, DsiFrame { seq: 8, ns: 1100, ..frame }, later, 1920);
        assert_eq!(cache.snapshot(&scope, later).dsi_applied, None, "mode changed without fresh generation");
        apply(&mut cache, DsiFrame { epoch: 90, seq: 9, ns: 1200, ..frame }, later, 1080);
        assert_eq!(cache.snapshot(&scope, later).dsi_applied, None, "retired generation cannot return");
        apply(&mut cache, DsiFrame { epoch: 1100, seq: 0, ns: 1200, ..frame }, later, 1920);
        assert_eq!(cache.snapshot(&scope, later).dsi_applied, Some(DsiAppliedMode::Auto));
    }

    #[test]
    fn w35_drm_flip_is_exact_output_evidence_not_game_policy() {
        let now = std::time::Instant::now();
        let scene = |seq, at| live_fixture(9, seq, at, Some(false));
        let mut a = scene(7, 3_000_000_000);
        a[0]["allow_tearing"] = json!(true);
        let sample = |seq: u32, at: u64, asynchronous: bool|
            json!({"version":1,"commit_seq":seq,"present_ns":at,"async":asynchronous});
        let timed = |a: &Value, b: &Value, floor| timed_display_observation(
            a, b, 3_001_000_000, 3_020_000_000, floor, now).unwrap().0;
        assert!(timed(&a, &a, 0).output_flip.is_none());
        let mut b = scene(8, 3_010_000_000);
        b[0]["aurora_drm_output_flip"] = sample(8, 3_010_000_000, true);
        let flip = timed(&a, &b, 0).output_flip.unwrap();
        assert_eq!((flip.output_node, flip.activation, flip.commit_seq, flip.present_ns, flip.asynchronous),
            (17, 9, 8, 3_010_000_000, true));
        assert!(timed(&a, &b, 3_011_000_000).output_flip.is_none(), "event/wake floor");
        for wrong in [sample(7, 3_010_000_000, true), sample(8, 3_000_000_000, true),
            json!({"version":1,"commit_seq":8,"present_ns":3_010_000_000u64}),
            json!({"version":2,"commit_seq":8,"present_ns":3_010_000_000u64,"async":true})] {
            let mut other = b.clone();
            other[0]["aurora_drm_output_flip"] = wrong;
            let seen = timed(&a, &other, 0);
            assert!(seen.output_flip.is_none());
            assert_eq!(seen.direct_scanout, Some(false), "orthogonal evidence is preserved");
        }
        let mut contradictory = a.clone();
        a[0]["aurora_drm_output_flip"] = sample(7, 3_000_000_000, false);
        contradictory[0]["aurora_drm_output_flip"] = sample(7, 3_000_000_000, true);
        assert!(timed(&a, &contradictory, 0).output_flip.is_none());
        b[0]["aurora_drm_output_flip"] = sample(8, 3_010_000_000, false);
        assert!(!timed(&contradictory, &b, 0).output_flip.unwrap().asynchronous,
            "a later synchronized output flip is not proof of an application's restore");
        for (key, val) in [("name", json!("DP-2")), ("id", json!(23))] {
            let mut moved = b.clone();
            moved[0][key] = val;
            assert!(timed_display_observation(&a, &moved, 3_001_000_000, 3_020_000_000, 0, now).is_none());
        }
        let mut new_activation = b.clone();
        new_activation[0]["aurora_live_output"]["activation"] = json!(10);
        assert!(timed_display_observation(&a, &new_activation, 3_001_000_000, 3_020_000_000, 0, now).is_none());
    }

    #[test]
    fn w31_live_output_monotonic_bracket_wrap_first_present_expiry_and_old_sway() {
        let now = std::time::Instant::now();
        let first = live_fixture(9, u32::MAX, 3_000_000_000, Some(false));
        let next = live_fixture(9, 0, 3_010_000_000, Some(true));
        let observed = |a: &Value, b: &Value, floor| timed_display_observation(
            a, b, 3_005_000_000, 3_020_000_000, floor, now);
        let (value, expires) = observed(&first, &next, 3_000_000_000).unwrap();
        assert_eq!(value.direct_scanout, Some(true));
        assert_eq!(expires, Some(now + Duration::from_millis(990)));
        assert_eq!(observed(&first, &next, 3_011_000_000).unwrap().0.direct_scanout, None,
            "sample older than OUTPUT/wake floor cannot clear current protection");
        assert!(observed(&next, &first, 0).is_none());
        let pending = live_fixture(9, 0, 0, None);
        assert_eq!(observed(&pending, &next, 0).unwrap().0.direct_scanout, Some(true));
        assert!(observed(&first, &pending, 0).is_none());
        assert!(observed(&first, &live_fixture(10, 0, 3_010_000_000, Some(false)), 0).is_none());
        assert!(observed(&first, &live_fixture(9, 0, 3_030_000_000, Some(false)), 0).is_none());
        assert!(observed(&first, &live_fixture(9, u32::MAX, 3_000_000_000, Some(true)), 0).is_none());
        let stale = live_fixture(9, 0, 2_000_000_000, Some(false));
        assert_eq!(observed(&stale, &stale, 0).unwrap().0.direct_scanout, None);
        let mut changed_mode = next.clone();
        changed_mode[0]["current_mode"]["width"] = json!(1280);
        assert!(observed(&first, &changed_mode, 0).is_none());
        let mut invalid = next.clone();
        invalid[0]["aurora_live_output"]["version"] = json!(2);
        assert!(observed(&invalid, &invalid, 0).is_none());
        invalid = live_fixture(0, 1, 3_000_000_000, Some(false));
        assert!(observed(&invalid, &invalid, 0).is_none());
        invalid = live_fixture(9, 1, 0, None);
        assert!(observed(&invalid, &invalid, 0).is_none());
        let old = fixture_output("DSI-1", Some(false), 1920, 60000);
        assert_eq!(observed(&old, &old, 0).unwrap().0.direct_scanout, None);
        assert!(observed(&old, &next, 0).is_none());
    }

    #[tokio::test]
    async fn w52_silent_watch_retires_on_verified_replacement_and_rejects_late_receipts() {
        // Pure memory: no compositor, procfs, pathname or OS socket.
        let now = std::time::Instant::now();
        let scope = fixture_scope(7, 41);
        let mut cache = FeedbackCache::default();
        let old_ticket = cache.begin(&scope, now).unwrap();
        let old = fixture_receipt(&fixture_output("DSI-1", Some(false), 1920, 60000), 10);
        let new = fixture_receipt(&fixture_output("DSI-1", Some(true), 1920, 60000), 20);
        let (a, mut a_rx) = DisplayWatch::acknowledged(41u32, old.connection.clone(), 100);
        let (mut stream, _silent_writer) = tokio::io::duplex(64);
        let mut idle = std::pin::pin!(next_watched_output(&mut stream, &mut a_rx));
        assert!(a.confirm_query_endpoint(&41, &old.connection));
        tokio::select! {
            biased;
            _ = &mut idle => panic!("ordinary reads must leave an idle watch asleep"),
            _ = std::future::ready(()) => {},
        }
        assert!(!a.confirm_query_endpoint(&41, &new.connection), "same PID, replaced inode");
        tokio::select! {
            biased;
            frame = &mut idle => assert!(!frame),
            _ = std::future::ready(()) => panic!("replacement must wake without a first byte"),
        }
        cache.retire_output(None, now);
        assert!(cache.begin(&scope, now).is_none());
        let due = now + DISPLAY_RETRY_MIN;
        let current_ticket = cache.begin(&scope, due).unwrap();
        cache.finish(&old_ticket, due, Some(old.clone()));
        assert_eq!(cache.pending.as_ref(), Some(&current_ticket));
        assert_eq!(cache.snapshot(&scope, due).hdr, None);
        cache.finish(&current_ticket, due, Some(new));
        cache.finish(&old_ticket, due, Some(old));
        assert_eq!(cache.snapshot(&scope, due).hdr, Some(true));
    }

    #[tokio::test]
    async fn w52_partial_event_survives_matching_query_but_never_crosses_subscriptions() {
        use tokio::io::AsyncWriteExt;
        let inode = SocketInstance { dev: 1, inode: 8, ctime: 2, ctime_ns: 3 };
        let (old, mut signal) = DisplayWatch::acknowledged(1u32, inode.clone(), 9);
        let (mut client, mut writer) = tokio::io::duplex(64);
        let mut frame = b"i3-ipc".to_vec();
        frame.extend_from_slice(&2u32.to_ne_bytes());
        frame.extend_from_slice(&0x8000_0001u32.to_ne_bytes()); // OUTPUT
        frame.extend_from_slice(b"{}");
        writer.write_all(&frame[..8]).await.unwrap();
        {
            let mut partial = std::pin::pin!(next_watched_output(&mut client, &mut signal));
            tokio::select! {
                biased;
                _ = &mut partial => panic!("partial header must wait for its own suffix"),
                _ = std::future::ready(()) => {},
            }
            assert!(old.confirm_query_endpoint(&1, &inode));
            writer.write_all(&frame[8..]).await.unwrap();
            assert!(partial.await, "a healthy read must not restart the decoder mid-frame");
        }
        writer.write_all(&frame[..15]).await.unwrap();
        {
            let mut partial = std::pin::pin!(next_watched_output(&mut client, &mut signal));
            tokio::select! {
                biased;
                _ = &mut partial => panic!("partial body still belongs to old stream"),
                _ = std::future::ready(()) => {},
            }
            assert!(!old.confirm_query_endpoint(&2, &inode), "new peer, same inode");
            tokio::select! {
                biased;
                frame = &mut partial => assert!(!frame),
                _ = std::future::ready(()) => panic!("retirement must not wait for the partial body timeout"),
            }
        }
        drop(client);
        assert!(writer.write_all(&frame[15..]).await.is_err(), "old suffix has no reader");
        let (fresh, mut signal) = DisplayWatch::acknowledged(1u32, inode.clone(), 9);
        assert_ne!(old, fresh, "even identical peers, inodes and floors do not reuse an ACK");
        assert!(!old.confirm_query_endpoint(&1, &inode), "retirement is permanent");
        assert!(!old.confirm_query_endpoint(&2, &inode), "late notice stays on retired stream");
        assert!(fresh.confirm_query_endpoint(&1, &inode));
        let (mut client, mut writer) = tokio::io::duplex(64);
        writer.write_all(&frame).await.unwrap();
        assert!(next_watched_output(&mut client, &mut signal).await);
    }


    #[test]
    fn m28w_reconnect_without_output_does_not_repaint_or_reset_backoff() {
        let scope = fixture_scope(1, 77);
        // Seed the scope so only the injected clock is consulted.
        let mut cache = FeedbackCache { scope: Some(scope.clone()), ..Default::default() };
        let start = std::time::Instant::now();
        let mut now = start;
        for _ in 0..6 {
            let ticket = cache.begin(&scope, now).unwrap();
            let revision = cache.context_revision;
            // The failed subscribe must not cancel an unrelated in-flight
            // request or turn a zero-authority retry into a UI wake.
            assert!(!cache.update_watch(None, now));
            assert_eq!(cache.pending.as_ref(), Some(&ticket));
            cache.finish(&ticket, now, None);
            let failures = cache.failures;
            let due = cache.next_due.unwrap();
            assert!(!cache.update_watch(None, now + Duration::from_millis(1)));
            assert_eq!((cache.failures, cache.next_due, cache.context_revision),
                (failures, Some(due), revision));
            assert!(cache.begin(&scope, due - Duration::from_nanos(1)).is_none());
            now = due;
        }
        assert_eq!(cache.failures, 6);

        // A previously accepted output must still retire once and immediately.
        // Use a fixture receipt, not a socket, notification, or display command.
        let ticket = cache.begin(&scope, now).unwrap();
        let output = fixture_output("DSI-1", Some(false), 1920, 60000);
        cache.finish(&ticket, now, Some(fixture_receipt(&output, 19)));
        assert!(cache.current_receipt(&scope, now).is_some());
        assert!(cache.update_watch(None, now));
        assert!(cache.current_receipt(&scope, now).is_none());
        assert!(!cache.update_watch(None, now + DISPLAY_RETRY_MIN));
        // A late completion cannot resurrect the retired receipt.
        cache.finish(&ticket, now, Some(fixture_receipt(&output, 19)));
        assert!(cache.current_receipt(&scope, now).is_none());
    }

    #[test]
    fn w52_repeated_endpoint_replacements_share_capped_subscription_backoff() {
        let mut retry = DISPLAY_RETRY_MIN;
        for ms in [250, 500, 1000, 2000, 4000, 4000] {
            assert_eq!(reconnect_delay(&mut retry, Some(Duration::ZERO)), Duration::from_millis(ms));
        }
        assert_eq!(reconnect_delay(&mut retry, None), DISPLAY_RETRY_MAX);
        assert_eq!(reconnect_delay(&mut retry, Some(DISPLAY_TTL)), DISPLAY_RETRY_MIN);
        assert_eq!(reconnect_delay(&mut retry, None), DISPLAY_RETRY_MIN * 2);
    }

    #[test]
    fn w31_output_event_retires_pending_ticket_and_expired_or_replayed_live_proof() {
        let now = std::time::Instant::now();
        let scope = fixture_scope(1, 41);
        let mut cache = FeedbackCache::default();
        let old = cache.begin(&scope, now).unwrap();
        let output = live_fixture(9, 8, 9_000_000_000, Some(false));
        let mut receipt = fixture_receipt(&output, 10);
        let (observation, expires) = timed_display_observation(&output, &output,
            9_000_000_001, 9_000_000_001, 0, now).unwrap();
        receipt.observation = observation;
        receipt.direct_expires = expires;
        cache.retire_output(None, now); // actual OUTPUT/disconnect handler retires same ticket
        cache.finish(&old, now, Some(receipt.clone()));
        assert_eq!(cache.snapshot(&scope, now).direct_scanout, None);
        assert!(cache.begin(&scope, now).is_none(), "event burst must be coalesced");
        let due = now + DISPLAY_RETRY_MIN;
        let new = cache.begin(&scope, due).unwrap();
        cache.finish(&new, due, Some(receipt.clone()));
        assert_eq!(cache.snapshot(&scope, due).direct_scanout, Some(false));
        assert_eq!(cache.snapshot(&scope, now + DISPLAY_PRESENT_TTL).direct_scanout, None);
        let next = now + DISPLAY_TTL;
        cache.retire_output(None, next);
        let next = next + DISPLAY_RETRY_MIN;
        let stale_ticket = cache.begin(&scope, next).unwrap();
        let mut replay = receipt.clone();
        replay.observation.live.as_mut().unwrap().activation = 8;
        cache.finish(&stale_ticket, next, Some(replay));
        assert_eq!(cache.snapshot(&scope, next).hdr, None, "older activation cannot publish HDR either");
        let next = next + DISPLAY_RETRY_MIN;
        let reattach = cache.begin(&scope, next).unwrap();
        let mut other_output = receipt.clone();
        other_output.observation.target.mode.connector = "DP-1".into();
        cache.finish(&reattach, next, Some(other_output));
        assert_eq!(cache.snapshot(&scope, next).hdr, None, "activation reuse on another output is invalid");
    }

    #[test]
    fn w30_unique_native_target_and_bracketed_hdr_not_frozen_direct_history() {
        let a = fixture_output("DSI-1", Some(false), 1920, 60000);
        let b = fixture_output("DP-1", Some(true), 1920, 60000);
        assert_eq!(joined_display_observation(&a, &a).unwrap().hdr, Some(false));
        assert_eq!(joined_display_observation(&a, &a).unwrap().direct_scanout, None,
            "historical non-direct counters cannot clear current protection");
        assert_eq!(joined_display_observation(&b, &b).unwrap().hdr, Some(true));
        assert!(joined_display_observation(&a, &b).is_none());
        assert!(joined_display_observation(&b, &fixture_output("DP-1", Some(true), 1280, 60000)).is_none());
        assert!(joined_display_observation(&b, &fixture_output("DP-1", Some(false), 1920, 60000)).is_none());
        let missing = fixture_output("DP-1", None, 1920, 60000);
        assert_eq!(joined_display_observation(&missing, &missing).unwrap().hdr, None);
        let mixed = json!([a[0],b[0]]);
        assert!(display_observation(&mixed).is_none());
        let summary = parse_summary(&mixed, false).unwrap();
        assert!(summary.internal_active && summary.external_active);
        assert_eq!((summary.active_connector, summary.hdr, summary.view), (None, None, None));
        let mut stale = a.clone();
        stale[0]["power"] = json!(null);
        assert!(display_observation(&stale).is_none());
    }

    #[test]
    fn w30_feedback_first_failure_retry_same_wake_mode_change_late_reply_and_ttl() {
        let now = std::time::Instant::now();
        let sc = fixture_scope(7, 41);
        let mut cache = FeedbackCache::default();
        let a = fixture_receipt(&fixture_output("DSI-1", Some(false), 1920, 60000), 10);
        let b = fixture_receipt(&fixture_output("DP-1", Some(true), 1920, 60000), 10);
        let first = cache.begin(&sc, now).unwrap();
        cache.finish(&first, now, None);
        assert!(cache.begin(&sc, now + Duration::from_millis(249)).is_none());
        assert_eq!(cache.snapshot(&sc, now).hdr, None);
        let t1 = now + DISPLAY_RETRY_MIN;
        let retry = cache.begin(&sc, t1).unwrap();
        cache.finish(&retry, t1, Some(a.clone()));
        assert_eq!(cache.snapshot(&sc, t1).hdr, Some(false));
        assert_eq!(cache.snapshot(&sc, t1 + DISPLAY_TTL).hdr, None);
        let due = t1 + DISPLAY_TTL;
        let old = cache.begin(&sc, due).unwrap();
        let mode = ManagedModeHint { generation: 9, connector:"DP-1".into(), mode:Some((1920,1080,60000)), settled:true };
        cache.observe_mode_hint(&sc, Some(mode), due);
        cache.finish(&old, due, Some(a.clone()));
        assert_eq!(cache.snapshot(&sc, due).hdr, None);
        let new = cache.begin(&sc, due).unwrap();
        cache.finish(&new, due, Some(a.clone())); // wrong target even on current request
        assert_eq!(cache.snapshot(&sc, due).hdr, None);
        let next = due + DISPLAY_RETRY_MIN;
        let ticket = cache.begin(&sc, next).unwrap();
        cache.finish(&ticket, next, Some(b));
        assert_eq!(cache.snapshot(&sc, next).hdr, Some(true));
        assert_eq!(cache.snapshot(&sc, next).direct_scanout, None);
        let sdr = fixture_receipt(&fixture_output("DP-1", Some(false), 1920, 60000), 10);
        let next = next + DISPLAY_TTL;
        let ticket = cache.begin(&sc, next).unwrap();
        cache.finish(&ticket, next, Some(sdr));
        assert_eq!(cache.snapshot(&sc, next).hdr, Some(false));
    }

    #[test]
    fn w52_feedback_scope_and_mode_round_trips_never_republish_old_output() {
        let now = std::time::Instant::now();
        let a = fixture_scope(7, 41);
        let b = fixture_scope(8, 42);
        let stale = fixture_receipt(&fixture_output("DSI-1", Some(false), 1920, 60000), 10);
        let current = fixture_receipt(&fixture_output("DSI-1", Some(true), 1920, 60000), 10);
        let mut cache = FeedbackCache::default();
        let old = cache.begin(&a, now).unwrap();
        cache.observe_scope(&b, now);
        cache.observe_scope(&a, now);
        assert!(cache.begin(&a, now).is_none(), "do not start a second live probe");
        cache.finish(&old, now, Some(stale.clone()));
        assert_eq!(cache.snapshot(&a, now), LiveDisplayFeedback { managed: true, ..Default::default() });
        let new = cache.begin(&a, now).unwrap();
        assert_ne!(old.context_revision, new.context_revision);
        cache.finish(&old, now, Some(stale.clone()));
        assert_eq!(cache.pending.as_ref(), Some(&new));
        cache.finish(&new, now, Some(current.clone()));
        assert_eq!(cache.snapshot(&a, now).hdr, Some(true));

        let hint = ManagedModeHint { generation: 9, connector: "DSI-1".into(),
            mode: Some((1920,1080,60000)), settled: true };
        cache.observe_mode_hint(&a, Some(hint.clone()), now);
        let old = cache.begin(&a, now).unwrap();
        cache.observe_mode_hint(&a, Some(ManagedModeHint { settled: false, ..hint.clone() }), now);
        cache.observe_mode_hint(&a, Some(hint.clone()), now);
        assert_eq!(old.mode_hint, cache.mode_hint);
        assert!(cache.begin(&a, now).is_none());
        cache.finish(&old, now, Some(stale.clone()));
        assert_eq!(cache.snapshot(&a, now).hdr, None, "same restored mode is not its old receipt");
        let new = cache.begin(&a, now).unwrap();
        cache.finish(&new, now, Some(current.clone()));
        assert_eq!(cache.snapshot(&a, now).hdr, Some(true));

        // Hint expiry during a single flight, then a fresh observation of the
        // same hint, must also reject the old response.
        let mut cache = FeedbackCache::default();
        cache.observe_mode_hint(&a, Some(hint.clone()), now);
        let near = now + DISPLAY_TTL - Duration::from_millis(1);
        let pending = cache.begin(&a, near).unwrap();
        let expiry = now + DISPLAY_TTL;
        assert!(cache.begin(&a, expiry).is_none());
        cache.observe_mode_hint(&a, Some(hint), expiry);
        cache.finish(&pending, expiry, Some(stale));
        assert_eq!(cache.snapshot(&a, expiry).hdr, None);
        let final_ticket = cache.begin(&a, expiry).unwrap();
        cache.finish(&final_ticket, expiry, Some(current));
        assert_eq!(cache.snapshot(&a, expiry).hdr, Some(true));
    }

    #[test]
    fn w30_feedback_wake_connection_generation_and_timeout_revoke_old_ticket() {
        let now = std::time::Instant::now();
        let a = fixture_scope(7, 41);
        let b = fixture_scope(8, 42);
        let mut cache = FeedbackCache::default();
        let ticket = cache.begin(&a, now).unwrap();
        assert!(cache.begin(&b, now).is_none());
        let receipt = fixture_receipt(&fixture_output("DSI-1", Some(true), 1920, 60000), 1);
        cache.finish(&ticket, now, Some(receipt.clone()));
        assert_eq!(cache.snapshot(&b, now).hdr, None);
        let old = cache.begin(&b, now).unwrap();
        let timeout = now + DISPLAY_PENDING_LIMIT;
        assert!(cache.begin(&b, timeout).is_none());
        cache.finish(&old, timeout, Some(receipt.clone()));
        assert_eq!(cache.snapshot(&b, timeout).hdr, None);
        let after = timeout + DISPLAY_RETRY_MIN;
        let new = cache.begin(&b, after).unwrap();
        cache.finish(&new, after, Some(receipt));
        assert_eq!(cache.snapshot(&b, after).hdr, Some(true));
        assert_eq!(cache.snapshot(&a, after).hdr, None);
        let generation = cache.observed_generation;
        let changed = after + DISPLAY_TTL;
        let ticket = cache.begin(&b, changed).unwrap();
        cache.finish(&ticket, changed, Some(fixture_receipt(
            &fixture_output("DSI-1", Some(true), 1920, 60000), 2)));
        assert!(cache.observed_generation > generation);
    }

    #[test]
    fn w52_qam_current_mode_is_bound_to_the_accepted_watch_and_current_output_generation() {
        let now = std::time::Instant::now();
        let scope = fixture_scope(7, 41);
        let other = fixture_scope(8, 42);
        let internal = fixture_receipt(&fixture_output("DSI-1", Some(false), 1920, 59940), 10);
        let external = fixture_receipt(&fixture_output("DP-1", Some(false), 1920, 59940), 11);
        let (old_watch, _) = DisplayWatch::acknowledged(41u32, internal.connection.clone(), 10);
        let (new_watch, _) = DisplayWatch::acknowledged(42u32, external.connection.clone(), 20);
        let mut cache = FeedbackCache::default();
        let old = cache.begin(&scope, now).unwrap();
        let done = now + Duration::from_millis(20);
        cache.finish(&old, done, Some(internal.clone()));
        assert!(cache.current_mode_with_watch::<u32>(&scope, done, None).is_none());
        let first = cache.current_mode_with_watch(&scope, done, Some(&old_watch)).unwrap();
        assert_eq!(first.mode.connector, "DSI-1");
        assert_eq!(first.mode.refresh_mhz, 59_940);
        assert_eq!(first.began, now);
        assert_eq!(first.observed_at, done);
        assert!(cache.current_mode_with_watch(&other, done, Some(&old_watch)).is_none());
        assert!(cache.current_mode_with_watch(&scope, done + DISPLAY_TTL, Some(&old_watch)).is_none());

        // An event/peer loss revokes even before the replacement is read.
        old_watch.retired.send_replace(true);
        assert!(cache.current_mode_with_watch(&scope, done, Some(&old_watch)).is_none());
        cache.retire_output(None, done);
        let due = done + DISPLAY_RETRY_MIN;
        let next = cache.begin(&scope, due).unwrap();
        cache.finish(&old, due, Some(internal));
        assert!(cache.current_mode_with_watch(&scope, due, Some(&new_watch)).is_none());
        cache.finish(&next, due, Some(external));
        let second = cache.current_mode_with_watch(&scope, due, Some(&new_watch)).unwrap();
        assert_eq!(second.mode.connector, "DP-1");
        assert_eq!(second.mode.refresh_mhz, first.mode.refresh_mhz);
        assert!(second.observed_generation > first.observed_generation);
        assert!(cache.current_mode_with_watch(&scope, due, Some(&old_watch)).is_none());
        cache.observe_scope(&other, due);
        assert!(cache.current_mode_with_watch(&scope, due, Some(&new_watch)).is_none());
        assert!(cache.current_mode_with_watch(&other, due, Some(&new_watch)).is_none());
    }

    #[test]
    fn w52_ambient_output_reasons_never_promote_unknown_or_old_color() {
        use AmbientOutputView::*;
        let now=std::time::Instant::now();
        let scope=fixture_scope(7,41);
        let mut cache=FeedbackCache::default();
        assert_eq!(cache.ambient_sdr_view(&scope,None,now),(Checking,false));
        let no_channel=DisplayScope{connection:None,..scope.clone()};
        assert_eq!(cache.ambient_sdr_view(&no_channel,None,now),(NoManagedChannel,false));
        for (connector,hdr,expected) in [
            ("DSI-1",Some(false),None),("DSI-1",Some(true),Some(Incompatible)),
            ("DSI-1",None,Some(Unconfirmed)),("DP-1",Some(false),Some(Incompatible))
        ] {
            let r=fixture_receipt(&fixture_output(connector,hdr,1920,120_000),10);
            let (watch,_)=DisplayWatch::acknowledged(41u32,r.connection.clone(),10);
            let mut cache=FeedbackCache::default();
            let ticket=cache.begin(&scope,now).unwrap();
            cache.finish(&ticket,now,Some(r));
            // A synthetic verified peer is enough for this in-memory mode
            // join, not for the production cache's real watch authority.
            assert_eq!(cache.ambient_sdr_view(&scope,None,now),(Checking,false));
            let mode=cache.current_mode_with_watch(&scope,now,Some(&watch)).unwrap();
            let color=cache.snapshot(&scope,now).color_observation();
            let expected=expected.unwrap_or(Ready(mode.observed_generation));
            assert_eq!(ambient_mode_view(&mode,color,None),expected);
            assert_eq!(ambient_mode_view(&mode,color,Some(now+Duration::from_millis(1))),Checking);
            assert_eq!(ambient_mode_view(&mode,
                crate::bigpicture::color_pass::ColorOutputObservation {
                    hdr:None, ..color
                },None).generation(),None);
            assert!(cache.current_mode_with_watch(&scope,now+DISPLAY_TTL,Some(&watch)).is_none());
            watch.retired.send_replace(true);
            assert!(cache.current_mode_with_watch(&scope,now,Some(&watch)).is_none());
        }
        let t=cache.begin(&scope,now).unwrap();
        cache.finish(&t,now,None);
        assert_eq!(cache.ambient_sdr_view(&scope,None,now),(Unconfirmed,false));
        assert_eq!(cache.ambient_sdr_view(&fixture_scope(8,42),None,now),(Checking,false));
    }

    #[test]
    fn w52_qam_nominal_floor_coalesces_and_preserves_failure_backoff() {
        let start = std::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let scope = fixture_scope(7, 41);
        let other = fixture_scope(8, 42);
        let old = fixture_receipt(&fixture_output("DSI-1", Some(false), 1920, 59_940), 10);
        let refreshed = fixture_receipt(&fixture_output("DSI-1", Some(false), 1920, 120_000), 10);
        let (watch, _) = DisplayWatch::acknowledged(41u32, old.connection.clone(), 10);
        let mut cache = FeedbackCache::default();
        let first = cache.begin(&scope, at(0)).unwrap();
        cache.finish(&first, at(20), Some(old.clone()));
        assert_eq!(cache.current_mode_with_watch(&scope, at(20), Some(&watch)).unwrap().mode.refresh_mhz, 59_940);
        assert_eq!(cache.next_due, Some(at(20) + DISPLAY_TTL));
        // A restored advanced visit asks for a new query, not the old value.
        let restored = at(100);
        cache.request_nominal_after(&scope, restored, restored);
        let due = at(20) + DISPLAY_RETRY_MIN;
        assert_eq!(cache.next_due, Some(due));
        assert!(cache.begin(&scope, at(101)).is_none());
        let second = cache.begin(&scope, due).unwrap();
        assert!(second.began >= restored);
        let reopened = due + Duration::from_millis(1);
        cache.request_nominal_after(&scope, restored, due);
        cache.request_nominal_after(&scope, reopened, reopened);
        assert!(cache.begin(&scope, reopened).is_none());
        let done = due + Duration::from_millis(20);
        cache.finish(&second, done, Some(old));
        let third_due = done + DISPLAY_RETRY_MIN;
        assert_eq!(cache.next_due, Some(third_due));
        let third = cache.begin(&scope, third_due).unwrap();
        assert!(third.began >= reopened);
        cache.finish(&third, third_due, Some(refreshed));
        let current = cache.current_mode_with_watch(&scope, third_due, Some(&watch)).unwrap();
        assert_eq!((current.mode.refresh_mhz, current.began), (120_000, third_due));
        let regular = cache.next_due;
        cache.request_nominal_after(&scope, reopened, third_due);
        assert_eq!(cache.next_due, regular, "same floor is already fulfilled");
        assert!(cache.current_mode_with_watch(&scope, third_due + DISPLAY_TTL, Some(&watch)).is_none());

        // Failure or bounded-mailbox rejection must not spin on new visits.
        let fourth_due = third_due + DISPLAY_RETRY_MIN;
        cache.request_nominal_after(&scope, fourth_due, fourth_due);
        let fourth = cache.begin(&scope, fourth_due).unwrap();
        cache.finish(&fourth, fourth_due, None);
        let retry = cache.next_due.unwrap();
        let next_floor = fourth_due + Duration::from_millis(1);
        cache.request_nominal_after(&scope, next_floor, next_floor);
        assert_eq!(cache.next_due, Some(retry));
        assert_eq!(cache.nominal_status(&scope, next_floor, next_floor), NominalOutputReadback::Unavailable);
        assert!(cache.begin(&scope, next_floor).is_none());
        watch.retired.send_replace(true);
        assert!(cache.current_mode_with_watch(&scope, retry, Some(&watch)).is_none());
        cache.observe_scope(&other, retry);
        assert_eq!(cache.nominal_after, None);
        assert_eq!(cache.nominal_status(&scope, restored, retry), NominalOutputReadback::Waiting);
        let no_channel = DisplayScope { connection: None, ..other };
        assert_eq!(cache.nominal_status(&no_channel, restored, retry), NominalOutputReadback::NoManagedChannel);
    }

    #[test]
    fn w52_qam_negative_nominal_reason_requires_matching_brackets_watch_and_age() {
        let now = std::time::Instant::now();
        let p = fixture_output("DSI-1", Some(false), 1920, 120_000);
        let receipt = fixture_receipt(&p, 10);
        let mut dual = p.clone();
        dual.as_array_mut().unwrap().push(fixture_output("DP-1", Some(false), 1920, 59_940)[0].clone());
        let mut missing = p.clone();
        missing[0]["current_mode"]["refresh"] = Value::Null;
        let reason = MissingNominalMode::MissingMode { connector: "DSI-1".into(), node_id: Some(17) };
        assert_eq!(joined_missing_nominal_mode(&missing, &missing, 11, 12, 10), Some(reason.clone()));
        assert_eq!(joined_missing_nominal_mode(&dual, &dual, 11, 12, 10), Some(MissingNominalMode::NoUniqueOutput));
        for (a, b, t0, t1, floor) in [
            (&p, &missing, 11, 12, 10), (&missing, &dual, 11, 12, 10),
            (&missing, &missing, 9, 12, 10), (&missing, &missing, 12, 11, 10),
        ] { assert!(joined_missing_nominal_mode(a, b, t0, t1, floor).is_none()); }
        let mut malformed = p.clone();
        malformed[0]["active"] = Value::Null;
        assert!(joined_missing_nominal_mode(&malformed, &malformed, 11, 12, 10).is_none());
        let mut replaced = missing.clone();
        replaced[0]["id"] = json!(18);
        assert!(joined_missing_nominal_mode(&missing, &replaced, 11, 12, 10).is_none());

        let scope = fixture_scope(7, 41);
        let other = fixture_scope(8, 42);
        let (watch, _) = DisplayWatch::acknowledged(41u32, receipt.connection.clone(), 10);
        let (replacement, _) = DisplayWatch::acknowledged(41u32, receipt.connection.clone(), 10);
        let negative = MissingNominalReceipt { scope: scope.clone(), request: 2, context_revision: 3,
            watch: watch.clone(), began: now, received: now, reason: reason.clone() };
        assert_eq!(negative.current(&scope, 2, 3, Some(&watch), now, now), Some(&reason));
        assert!(negative.current(&scope, 2, 3, Some(&watch), now, now + DISPLAY_TTL).is_none());
        assert!(negative.current(&scope, 2, 3, Some(&watch), now + Duration::from_millis(1), now).is_none());
        assert!(negative.current(&scope, 3, 3, Some(&watch), now, now).is_none());
        assert!(negative.current(&scope, 2, 4, Some(&watch), now, now).is_none());
        assert!(negative.current(&other, 2, 3, Some(&watch), now, now).is_none());
        assert!(negative.current(&scope, 2, 3, Some(&replacement), now, now).is_none());
        watch.retired.send_replace(true);
        assert!(negative.current(&scope, 2, 3, Some(&watch), now, now).is_none());
    }

    #[test]
    fn w13_current_mode_uses_only_one_powered_physical_connector_and_current_mode() {
        let p = json!({"name":"DSI-1","active":true,"power":true,
            "rect":{"width":1280,"height":720},"modes":[{"width":3840,"height":2160,"refresh":120000}],
            "current_mode":{"width":1080,"height":1920,"refresh":59940}});
        assert_eq!(current_output_mode(&json!([p.clone()])), Some(CurrentOutputMode {
            connector:"DSI-1".into(), width_px:1080, height_px:1920, refresh_mhz:59940,
        }));
        let mut bad = p.clone();
        bad["name"] = json!("HEADLESS-1");
        assert!(current_output_mode(&json!([bad])).is_none());
        let mut stale = p.clone();
        stale["active"] = json!(false);
        assert!(current_output_mode(&json!([p.clone(),stale])).is_none());
        assert!(current_output_mode(&json!([p.clone(),{"name":"DP-1","power":true}])).is_none());
        for key in ["width", "height", "refresh"] {
            let mut invalid = p.clone();
            invalid["current_mode"][key] = json!(0);
            assert!(current_output_mode(&json!([invalid])).is_none());
        }
    }

    #[test]
    fn property_display_size_obeys_transform_without_changing_native_mode() {
        let mut p = json!({"name":"DSI-1","active":true,"power":true,
            "rect":{"width":960,"height":540}, "scale":2.0,
            "current_mode":{"width":1080,"height":1920,"refresh":59940}});
        for (transform, expected) in [
            ("normal", (1080, 1920)), ("180", (1080, 1920)),
            ("flipped", (1080, 1920)), ("flipped-180", (1080, 1920)),
            ("90", (1920, 1080)), ("270", (1920, 1080)),
            ("flipped-90", (1920, 1080)), ("flipped-270", (1920, 1080)),
        ] {
            p["transform"] = json!(transform);
            let reply = json!([p.clone()]);
            assert_eq!(property_display_size(&reply), Some(expected), "{transform}");
            assert_eq!(current_mode_fields(&p), Some((1080, 1920, Some(59940))));
            assert_eq!(current_output_mode(&reply), Some(CurrentOutputMode {
                connector:"DSI-1".into(), width_px:1080, height_px:1920, refresh_mhz:59940,
            }));
        }
        for unknown in [Value::Null, json!(""), json!("45"), json!(90), json!("Normal")] {
            p["transform"] = unknown;
            assert!(property_display_size(&json!([p.clone()])).is_none());
            assert!(current_output_mode(&json!([p.clone()])).is_some());
        }
        p.as_object_mut().unwrap().remove("transform");
        assert!(property_display_size(&json!([p.clone()])).is_none());
        p["transform"] = json!("90");
        assert!(property_display_size(&json!([])).is_none());
        assert!(property_display_size(&json!([p.clone(), {"name":"DP-1","active":true,"power":true}])).is_none());
        let mut duplicate = p.clone();
        duplicate["active"] = json!(false);
        assert!(property_display_size(&json!([p.clone(),duplicate])).is_none());
        let mut virtual_out = p.clone();
        virtual_out["name"] = json!("HEADLESS-1");
        assert!(property_display_size(&json!([virtual_out])).is_none());
        let mut unpowered = p.clone();
        unpowered["power"] = json!(false);
        assert!(property_display_size(&json!([unpowered])).is_none());
        let mut invalid = p.clone();
        invalid["current_mode"]["refresh"] = json!(0);
        assert!(property_display_size(&json!([invalid])).is_none());
    }

    #[test]
    fn panel_mode_uses_only_powered_dsi_current_refresh() {
        let mut p = json!({"name":"DSI-1","active":true,"power":true,
            "modes":[{"refresh":120000}],"current_mode":{"refresh":59940}});
        let other = json!({"name":"DP-1","active":true,"power":true,"current_mode":{"refresh":144000}});
        assert_eq!(panel_hz(&json!([other, p])).as_deref(), Some("59.94 Hz"));
        assert_eq!(panel_hz(&json!([other])), None);
        assert_eq!(panel_hz(&json!([p, p])), None);
        for (rate, label) in [(120000, "120 Hz"), (119881, "119.881 Hz"), (60001, "60.001 Hz")] {
            p["current_mode"]["refresh"] = json!(rate);
            assert_eq!(panel_hz(&json!([p])).as_deref(), Some(label));
        }
        for invalid in [json!(0), json!(-1), json!(2147483648_u64), json!("60000"), json!(true), json!(null)] {
            p["current_mode"]["refresh"] = invalid;
            assert_eq!(panel_hz(&json!([p])), None);
        }
        assert!(p.as_object_mut().unwrap().remove("current_mode").is_some());
        assert_eq!(panel_hz(&json!([p])), None);
    }

    #[test]
    fn w33_virtual_or_unknown_output_cannot_certify_physical_presentation() {
        let panel = json!({"name":"DSI-1","active":true,"power":true});
        let uncertain = json!({"name":"HEADLESS-1","power":true});
        assert!(parse(&json!([panel.clone()]), false).is_none());
        assert!(powered_output(&json!([panel, uncertain]), false).is_none());
    }

    #[test]
    fn require_one_explicitly_powered_output() {
        let panel = json!({"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":6,"hardware":6,"direct":6,"zero_copy":6
        }});
        let other = json!({"name":"DP-1","active":true,"power":true});
        assert_eq!(
            parse(&json!([other, panel]), false),
            Some(View::Incomplete)
        );
        let stale = json!({"name":"DSI-1","active":false,"power":false});
        assert_eq!(parse(&json!([panel, stale]), false), None);
        assert_eq!(parse(&json!([stale, panel]), false), None);
        for key in ["active", "power"] {
            let mut bad = panel.clone();
            assert!(bad.as_object_mut().unwrap().remove(key).is_some());
            assert_eq!(parse(&json!([bad]), false), None);
            for value in [json!(null), json!(false), json!(0), json!("true")] {
                bad[key] = value;
                assert_eq!(parse(&json!([bad]), false), None);
            }
        }
    }

    #[test]
    fn require_direct_scene_and_presentation_for_the_same_output() {
        let mut d = json!([{"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":120,"hardware":120,"direct":110,"zero_copy":110
        }}]);
        assert_eq!(
            parse(&d, false),
            Some(View::Incomplete)
        );
        assert_eq!(parse(&d, true), None);
        let both = json!([d[0], d[0]]);
        assert_eq!(parse(&both, false), None);
        for (k, v) in [
            ("version", 2),
            ("frames", 121),
            ("hardware", -1),
            ("direct", 121),
            ("zero_copy", 111),
        ] {
            let mut bad = d.clone();
            bad[0]["aurora_before_menu"][k] = json!(v);
            assert_eq!(parse(&bad, false), None);
        }
        d[0]["aurora_before_menu"]["zero_copy"] = json!(0);
        assert_eq!(parse(&d, false), Some(View::Incomplete));
        d[0]["aurora_before_menu"]["direct"] = json!(0);
        assert_eq!(
            parse(&d, false),
            Some(View::Output {
                frames: 120,
                confirmed: 0
            })
        );
        d[0]["aurora_before_menu"]["hardware"] = json!(0);
        assert_eq!(parse(&d, false), Some(View::Incomplete));
        d[0]["name"] = json!("HEADLESS-1");
        assert_eq!(parse(&d, true), Some(View::Virtual(120)));
        assert_eq!(parse(&d, false), None);
        d[0]["aurora_before_menu"]["hardware"] = json!(1);
        assert_eq!(parse(&d, true), None);
    }

    #[test]
    fn late_releases_and_duplicate_menu_frames_do_not_reuse_a_close_epoch() {
        let mut state = CloseEpoch::default();
        let a = DrawerCloseWindow::new();
        let old_token = a.token.clone();
        state.begin(&a.token);
        let b = DrawerCloseWindow::new();
        state.begin(&b.token);
        state.release(a);
        assert!(state.window.is_none());
        assert!(!state.current(&old_token));
        state.release(b);
        assert!(state.take_due().is_none());
        state.window.as_mut().unwrap().sample_due = true;
        let sampling = state.take_due().unwrap();
        assert!(state.take_due().is_none());
        assert!(state.current(&sampling.token));
        state.begin(&DrawerCloseWindow::new().token);
        assert!(!state.current(&sampling.token));
    }

    #[test]
    fn only_contiguous_game_presentations_on_one_panel_plane_can_settle_return() {
        let target = json!({"xid":42,"pid":730,"container":98,"output":"DSI-1","refresh_mhz":120000});
        let times = [105_000_000u64, 113_333_000, 121_666_000];
        let snaps: Vec<_> = (0..=9).map(|i| {
            let start = 100_000_000 + i * 4_000_000;
            let fb = [40,40,41,41,42,42,43,43,43,43][i as usize];
            json!({"begin_ns":start,"end_ns":start+200_000,"crtc":118,"plane_count":1,
                "primary_plane_id":47,"primary_fb_id":fb})
        }).collect();
        let frames: Vec<_> = times.iter().enumerate().map(|(i, at)| json!({
            "xid":42,"output":"DSI-1","clock":"CLOCK_MONOTONIC","seq":10+i,"present_ns":at,"flags":15})).collect();
        let vblanks: Vec<_> = times.iter().enumerate().map(|(i, at)| json!({
            "seq":10+i,"vblank_ns":at,"crtc":118,"plane_id":47,"fb_id":41+i})).collect();
        let data = json!([{"name":"DSI-1","active":true,"power":true,"current_mode":{"refresh":120000},
            "aurora_before_menu":{"version":1,"frames":3,"direct":3,"hardware":3,"zero_copy":3,
                "xwayland_per_frame":{"schema":1,"capture_error":null,"discarded":0,"target_before":target,
                    "target_after":target,"feedback":frames,"vblanks":vblanks,"snapshots":snaps}}}]);
        assert_eq!(verified_close_times(&data), Some(times.to_vec()));
        for (row, key, value) in [("feedback", "xid", 99), ("feedback", "flags", 7),
            ("vblanks", "seq", 123), ("snapshots", "plane_count", 2),
            ("snapshots", "primary_plane_id", 90)] {
            let mut wrong = data.clone();
            wrong[0]["aurora_before_menu"]["xwayland_per_frame"][row][1][key] = json!(value);
            assert_eq!(verified_close_times(&wrong), None);
        }
    }

    #[test]
    fn aggregates_or_mixed_outputs_cannot_confirm_a_physical_close() {
        let panel = json!({"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":120,"hardware":120,"direct":120,"zero_copy":120}});
        let mut fake = json!({"name":"HEADLESS-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":120,"hardware":0,"direct":0,"zero_copy":0}});
        assert!(verified_close_times(&json!([panel])).is_none());
        for demo in [true, false] { assert_eq!(parse(&json!([panel, fake]), demo), None); }
        fake["aurora_before_menu"]["direct"] = json!(120);
        assert_eq!(parse(&json!([fake]), true), None);
        assert!(parse_summary(&json!([panel]), true).is_none());
        assert!(parse_summary(&json!([fake]), false).is_none());
    }

    #[test]
    fn tagged_xwayland_refuses_to_fall_back_to_zero_copy_counters() {
        let mut data = json!([{"name":"DSI-1","active":true,"power":true,
            "current_mode":{"refresh":120000},"aurora_before_menu":{
            "version":1,"frames":6,"hardware":6,"direct":6,"zero_copy":6,
            "xwayland_per_frame":{"schema":1,"alignment":{"state":"aligned","matched":6}}
        }}]);
        assert_eq!(parse(&data, false), Some(View::Incomplete));
        data[0]["aurora_before_menu"]["xwayland_per_frame"] = Value::Null;
        assert_eq!(parse(&data, false), Some(View::Incomplete));
        data[0]["aurora_before_menu"].as_object_mut().unwrap().remove("xwayland_per_frame");
        assert_eq!(parse(&data, false), Some(View::Incomplete));
    }

    #[test]
    fn m44r_powered_connector_survives_missing_mode_without_stale_rate() {
        let internal = json!({"name":"DSI-1","id":17,"active":true,"power":true,
            "transform":"normal","hdr":false,
            "current_mode":{"width":1080,"height":1920,"refresh":120000}});
        let external = json!({"name":"DP-1","id":31,"active":true,"power":true,
            "transform":"90","hdr":true,
            "current_mode":{"width":1920,"height":1080,"refresh":60000}});
        let mut asleep = internal.clone();
        asleep["active"] = json!(false);
        asleep["power"] = json!(false);
        let dual = json!([external.clone(), internal.clone()]);
        let both = parse_summary(&dual, false).unwrap();
        assert!(both.internal_active && both.external_active);
        assert_eq!((both.active_connector, both.refresh_mhz, both.hdr, both.view),
            (None, None, None, None));
        let docked = json!([asleep.clone(), external.clone()]);
        let docked_summary = parse_summary(&docked, false).unwrap();
        assert_eq!(docked_summary.active_connector.as_deref(), Some("DP-1"));
        assert_eq!(docked_summary.refresh_mhz, Some(60000));
        assert_eq!(docked_summary.hdr, Some(true));

        for (mut powered, expected_internal) in [(internal.clone(), true), (external, false)] {
            let connector = powered["name"].as_str().unwrap().to_owned();
            let node_id = powered["id"].as_u64();
            let previous = json!([powered.clone()]);
            assert_eq!(parse_summary(&previous, false).unwrap().refresh_mhz,
                Some(if expected_internal {120000} else {60000}));
            let mode = powered.as_object_mut().unwrap().remove("current_mode").unwrap();
            // The advertised list is neither an active mode nor proof of power.
            powered["modes"] = json!([mode]);
            let mut gap = json!([powered.clone()]);
            if !expected_internal { gap.as_array_mut().unwrap().push(asleep.clone()); }
            let summary = parse_summary(&gap, false).unwrap();
            assert_eq!((summary.internal_active, summary.external_active),
                (expected_internal, !expected_internal));
            assert_eq!(summary.active_connector.as_deref(), Some(connector.as_str()),
                "a powered connector remains identified while mode is missing");
            assert_eq!((summary.refresh_mhz, summary.hdr, summary.view), (None, None, None));
            assert_eq!(joined_missing_nominal_mode(&gap, &gap, 11, 12, 10),
                Some(MissingNominalMode::MissingMode { connector: connector.clone(), node_id }));
            assert!(joined_display_observation(&previous, &gap).is_none());
            assert!(joined_missing_nominal_mode(&previous, &gap, 11, 12, 10).is_none());

            let mut unknown_power = powered.clone();
            unknown_power["power"] = Value::Null;
            let unknown = json!([unknown_power]);
            assert!(parse_summary(&unknown, false).is_none());
            assert!(missing_nominal_mode(&unknown).is_none());
            powered["power"] = json!(false);
            let off = json!([powered]);
            assert!(parse_summary(&off, false).is_none());
            assert_eq!(missing_nominal_mode(&off), Some(MissingNominalMode::NoUniqueOutput));
        }
        let mut returned = internal;
        returned["transform"] = json!("270");
        let fresh = json!([returned]);
        let fresh_summary = parse_summary(&fresh, false).unwrap();
        assert_eq!(fresh_summary.active_connector.as_deref(), Some("DSI-1"));
        assert_eq!(fresh_summary.refresh_mhz, Some(120000));
        assert_eq!(property_display_size(&fresh), Some((1920,1080)));
        assert!(joined_display_observation(&docked, &fresh).is_none());
    }

    #[test]
    fn m44r_bracket_rejects_rotation_on_same_native_mode() {
        let mut panel = fixture_output("DSI-1", Some(false), 1920, 120000);
        panel[0]["transform"] = json!("normal");
        let mut rotated = panel.clone();
        rotated[0]["transform"] = json!("180");
        // The logical axis order and KMS mode are unchanged at 180°,
        // but a bracket spanning a rotation is not continuous evidence.
        assert_eq!(current_output_mode(&panel), current_output_mode(&rotated));
        assert_eq!(property_display_size(&panel), property_display_size(&rotated));
        assert!(joined_display_observation(&panel, &rotated).is_none());
        assert!(joined_display_observation(&rotated, &panel).is_none());
        assert_eq!(joined_display_observation(&rotated, &rotated).unwrap().hdr, Some(false));
        let mut absent = rotated.clone();
        absent[0].as_object_mut().unwrap().remove("transform");
        assert!(joined_display_observation(&rotated, &absent).is_none());
        assert!(joined_display_observation(&absent, &absent).is_some(),
            "old compositor without transform on both readings remains supported");
    }

    #[test]
    fn output_summary_distinguishes_internal_docked_and_hdr_state() {
        let internal = json!([{
            "name": "DSI-1",
            "active": true,
            "power": true,
            "hdr": false,
            "current_mode": {"width": 1080, "height": 1920, "refresh": 120000},
            "aurora_before_menu": {"version": 1, "frames": 60, "hardware": 60, "direct": 60, "zero_copy": 60}
        }]);
        let summary = parse_summary(&internal, false).unwrap();
        assert!(summary.internal_active && !summary.external_active && !summary.virtual_active);
        assert_eq!(summary.active_connector.as_deref(), Some("DSI-1"));
        assert_eq!(summary.refresh_mhz, Some(120000));
        assert_eq!(summary.hdr, Some(false));
        assert_eq!(summary.view, Some(View::Incomplete));

        let docked = json!([
            {"name": "DSI-1", "active": false, "power": false, "current_mode": {"refresh": 120000}},
            {"name": "DP-1", "active": true, "power": true, "hdr": true, "current_mode": {"width": 1920, "height": 1080, "refresh": 60000}}
        ]);
        let summary = parse_summary(&docked, false).unwrap();
        assert!(!summary.internal_active && summary.external_active);
        assert_eq!(summary.active_connector.as_deref(), Some("DP-1"));
        assert_eq!(summary.refresh_mhz, Some(60000));
        assert_eq!(summary.hdr, Some(true));
        assert_eq!(summary.view, None);
    }

    #[test]
    fn managed_hdr_probe_gate_blocks_external_pq_retired_watch_and_wrong_scope() {
        let now = std::time::Instant::now();
        let conn = DisplayConnection { socket: PathBuf::from("/tmp/sway.sock"), pid: 42 };
        let scope = DisplayScope { wake: 5, connection: Some(conn.clone()) };
        let other_scope = DisplayScope { wake: 6, connection: Some(conn) };
        let sock = SocketInstance { dev: 1, inode: 2, ctime: 3, ctime_ns: 4 };
        let (watch, _rx) = DisplayWatch::acknowledged(41u32, sock.clone(), 100);
        let make_obs = |connector: &str, hdr: Option<bool>, dsi: Option<DsiAppliedMode>| DisplayObservation {
            property_size: None,
            target: DisplayTarget {
                mode: CurrentOutputMode {
                    connector: connector.to_owned(),
                    width_px: 1080,
                    height_px: 1920,
                    refresh_mhz: 120000,
                },
                node_id: Some(7),
            },
            hdr,
            direct_scanout: Some(true),
            output_flip: None,
            dsi: dsi.map(|mode| (DsiFrame { node: 7, epoch: 10, seq: 1, ns: 20, mode }, now + Duration::from_secs(1))),
            dsi_contract_seen: dsi.is_some(),
            game_series: None,
            live: None,
        };
        let mut cache = FeedbackCache {
            scope: Some(scope.clone()),
            seq: 1,
            observed_generation: 1,
            ..Default::default()
        };
        let set_obs = |cache: &mut FeedbackCache, observation: DisplayObservation| {
            cache.accepted = Some(AcceptedDisplay {
                scope: scope.clone(),
                request: 1,
                observed_generation: 1,
                began: now,
                received: now,
                receipt: ScopedDisplayReceipt {
                    connection: sock.clone(),
                    observation,
                    direct_expires: Some(now + Duration::from_secs(1)),
                    density: None,
                },
            });
        };

        // Internal DSI-1 Auto-HDR / SDR paths are eligible for G22_PROFILE1 probing.
        set_obs(&mut cache, make_obs("DSI-1", Some(false), Some(DsiAppliedMode::Auto)));
        assert_eq!(
            managed_hdr_cache_allows_probe(&cache, &scope, now, Some(&watch)).map(|w| w.connection.key()),
            Some((1, 2, 3, 4))
        );
        set_obs(&mut cache, make_obs("DSI-1", Some(false), None));
        assert!(managed_hdr_cache_allows_probe(&cache, &scope, now, Some(&watch)).is_some());

        // External connector, PQ signaling, StandardPq, NativePq, and wrong scope are blocked.
        for blocked in [
            make_obs("DP-1", Some(false), None),
            make_obs("DSI-1", Some(true), None),
            make_obs("DSI-1", Some(false), Some(DsiAppliedMode::StandardPq)),
            make_obs("DSI-1", Some(false), Some(DsiAppliedMode::NativePq)),
        ] {
            set_obs(&mut cache, blocked);
            assert!(managed_hdr_cache_allows_probe(&cache, &scope, now, Some(&watch)).is_none());
        }
        set_obs(&mut cache, make_obs("DSI-1", Some(false), Some(DsiAppliedMode::Auto)));
        assert!(managed_hdr_cache_allows_probe(&cache, &other_scope, now, Some(&watch)).is_none());
        assert!(managed_hdr_cache_allows_probe::<u32>(&cache, &scope, now, None).is_none());

        // Retired watch blocks immediately.
        watch.retired.send_replace(true);
        assert!(managed_hdr_cache_allows_probe(&cache, &scope, now, Some(&watch)).is_none());
    }
}
