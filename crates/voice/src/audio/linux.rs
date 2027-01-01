// SPDX-License-Identifier: MIT
// Audio interface adapted from SteamInRust 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
// Copyright (c) 2026 SteamInRust contributors (upstream interface).
// See the accompanying MIT LICENSE. The Linux transport is an Aurora addition.

//! Linux audio via PipeWire's native clients. Only capture opens a source;
//! enumeration opens a graph connection and playback opens a sink. PCM never
//! leaves the process pipes or goes to disk.

use super::{Device, DeviceRoute, Devices, OnFrame, OutputRetirement, PcmTime, Pull, Stream, output_cancelled};
use crate::codec::{FRAME, SAMPLE_RATE};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

#[cfg(any(all(target_os = "linux", aurora_pipewire_native), test))]
#[path = "linux/native_output.rs"]
mod native_output;

const FRAME_BYTES: usize = FRAME * size_of::<i16>(); // capture: mono
const PLAYBACK_BYTES: usize = FRAME * 2 * size_of::<i16>(); // output: interleaved FL,FR
static SILENT_PLAYBACK: [u8; PLAYBACK_BYTES] = [0; PLAYBACK_BYTES];
const PERIOD: Duration = Duration::from_millis(20);
// More than twelve normal PCM periods of discontinuity is not a short
// read/write any more. Do not replay an incomplete old frame into a live
// stream. This is a conservative continuity guard, not measured latency.
const PCM_CONTINUITY_LIMIT: Duration = Duration::from_millis(250);
const TICK: Duration = Duration::from_millis(20);
const STALL: Duration = Duration::from_secs(2);
const START_PROBE: Duration = Duration::from_millis(100);
const PROBE_PERIOD: Duration = Duration::from_millis(1600);
const DUMP_LIMIT: Duration = Duration::from_millis(1000);
const DUMP_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Input,
    Output,
}

impl Direction {
    fn label(self) -> &'static str {
        match self {
            Self::Input => "microphone",
            Self::Output => "speakers",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Endpoint {
    device: Device,
    // PipeWire object serials (not recyclable graph IDs) pin the stream to the
    // object validated in this graph. Saved selections remain node.name.
    serial: u64,
    node: u64,
    direction: Direction,
    // Optional endpoint layout as actually advertised; never infer it from
    // the requested mono/stereo pw-cat format or the device display name.
    layout: ChannelLayout,
    endpoint_rate: RawRate,
    endpoint_channels: RawChannels,
    endpoint_encoding: RawEncoding,
}

// The endpoint's negotiated raw rate, not EnumFormat, an advertised
// node.audio.rate, the graph tick rate or our fixed 48 kHz app format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RawRate {
    #[default]
    Unreported,
    Hz(u32),
    Unusable,
}

impl RawRate {
    fn read(info: &Value) -> Self {
        let mut seen = None;
        for row in info["params"]["Format"].as_array().into_iter().flatten() {
            if row["mediaType"].as_str() != Some("audio") || row["mediaSubtype"].as_str() != Some("raw") {
                continue;
            }
            let rate = match row.get("rate") {
                None => Self::Unreported,
                Some(v) => match number(v).and_then(|n| u32::try_from(n).ok()).filter(|n| *n != 0) {
                    Some(hz) => Self::Hz(hz),
                    None => return Self::Unusable,
                },
            };
            if seen.is_some_and(|old| old != rate) { return Self::Unusable; }
            seen = Some(rate);
        }
        seen.unwrap_or_default()
    }
}

// Identity of the current raw sample representation, not a list of supported
// formats. A stable node may renegotiate (e.g. S16LE -> F32LE) without changing
// its sample rate, channel count, map or wires. Keep that PCM boundary as well.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum RawEncoding {
    #[default]
    Unreported,
    Name(String),
    Id(u32),
    Unusable,
}

impl RawEncoding {
    fn read(info: &Value) -> Self {
        let mut seen = None;
        for row in info["params"]["Format"].as_array().into_iter().flatten() {
            if row["mediaType"].as_str() != Some("audio") || row["mediaSubtype"].as_str() != Some("raw") {
                continue;
            }
            let current = match row.get("format") {
                None => Self::Unreported,
                Some(v) if nonempty(v).is_some() => Self::Name(v.as_str().unwrap().trim().to_owned()),
                Some(v) => match v.as_u64().and_then(|id| u32::try_from(id).ok()).filter(|id| *id != 0) {
                    Some(id) => Self::Id(id),
                    None => return Self::Unusable,
                },
            };
            if seen.as_ref().is_some_and(|prior| prior != &current) { return Self::Unusable; }
            seen = Some(current);
        }
        seen.unwrap_or_default()
    }

    fn continues(&self, prior: &Self) -> bool {
        *self != Self::Unusable && (*prior == Self::Unreported || self == prior)
    }
}

// Negotiated raw channel count (e.g. BT A2DP 2ch vs HFP 1ch even when a node
// omits audio.position). Never read EnumFormat capability ranges here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RawChannels {
    #[default]
    Unreported,
    Count(u32),
    Unusable,
}

impl RawChannels {
    fn read(info: &Value) -> Self {
        let mut seen = None;
        for row in info["params"]["Format"].as_array().into_iter().flatten() {
            if row["mediaType"].as_str() != Some("audio") || row["mediaSubtype"].as_str() != Some("raw") {
                continue;
            }
            let channels = match row.get("channels") {
                None => Self::Unreported,
                Some(v) => match number(v).and_then(|n| u32::try_from(n).ok()).filter(|n| *n != 0) {
                    Some(count) => Self::Count(count),
                    None => return Self::Unusable,
                },
            };
            if let Self::Count(count) = channels
                && let Some(map) = endpoint_channels(&row["position"])
                && map.len() != count as usize
            {
                return Self::Unusable;
            }
            if seen.is_some_and(|old| old != channels) { return Self::Unusable; }
            seen = Some(channels);
        }
        seen.unwrap_or_default()
    }

    fn matches_layout(self, layout: Option<&ChannelLayout>) -> bool {
        match (self, layout) {
            (Self::Unusable, _) => false,
            (Self::Count(count), Some(layout)) => {
                layout.current.iter().all(|map| map.len() == count as usize)
            }
            _ => true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ChannelLayout {
    advertised: Option<Vec<String>>,
    advertised_channels: Option<u32>,
    invalid_advertised: bool,
    invalid_current: bool,
    // Only the current raw Format is a negotiated map. EnumFormat is a
    // capability list; it does not say which channels current PCM uses.
    current: Vec<Vec<String>>,
}

impl ChannelLayout {
    fn read(info: &Value) -> Self {
        let advertised = endpoint_channels(&info["props"]["audio.position"]);
        let raw_channels = &info["props"]["audio.channels"];
        let (advertised_channels, mut invalid_advertised) = if raw_channels.is_null() {
            (None, false)
        } else {
            match number(raw_channels).and_then(|n| u32::try_from(n).ok()).filter(|n| *n != 0) {
                Some(count) => (Some(count), false),
                None => (None, true),
            }
        };
        if let (Some(count), Some(map)) = (advertised_channels, advertised.as_ref())
            && map.len() != count as usize
        {
            invalid_advertised = true;
        }
        let mut current = Vec::new();
        let mut invalid_current = false;
        for format in info["params"]["Format"].as_array().into_iter().flatten() {
            if format["mediaType"].as_str() != Some("audio") || format["mediaSubtype"].as_str() != Some("raw") { continue; }
            let position = &format["position"];
            match endpoint_channels(position) {
                Some(map) if !current.contains(&map) => {
                    current.push(map);
                    if current.len() == 2 { break; } // conflicting current formats: pending, never grant
                }
                // Missing/empty maps may use identifiable wires. A nonempty
                // negotiated array with an unreadable lane is not mapless:
                // do not join an old partial frame across this graph change.
                None if position.as_array().is_some_and(|lanes| !lanes.is_empty()) => {
                    invalid_current = true;
                    break;
                }
                _ => {}
            }
        }
        Self { advertised, advertised_channels, invalid_advertised, invalid_current, current }
    }

    fn ambiguous(&self) -> bool {
        self.invalid_advertised || self.invalid_current || self.current.len() > 1
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct StreamFormat {
    encoding: RawEncoding,
    rate: RawRate,
    channels: RawChannels,
    layout: ChannelLayout,
}

impl StreamFormat {
    fn read(info: &Value) -> Self {
        Self {
            encoding: RawEncoding::read(info),
            rate: RawRate::read(info),
            channels: RawChannels::read(info),
            layout: ChannelLayout::read(info),
        }
    }

    fn ambiguous(&self) -> bool {
        self.encoding == RawEncoding::Unusable
            || self.rate == RawRate::Unusable
            || self.layout.ambiguous()
            || !self.channels.matches_layout(Some(&self.layout))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkState {
    Active,
    Pending,
    Failed,
}

// Some graph versions omit serial/port metadata. Even then, the number of
// active wires is meaningful; never infer two physical ports from stereo PCM.
type Wire = (Option<u64>, Option<u64>, Option<u64>);
#[derive(Debug)]
struct GraphLink { from: u64, to: u64, state: LinkState, wire: Wire }

#[derive(Debug)]
struct GraphStream { node: u64, serial: u64, client: u64, direction: Direction, format: StreamFormat }

#[derive(Debug, Default)]
struct Graph {
    endpoints: Vec<Endpoint>,
    // A same-name node without a usable serial (or a monitor) still makes a
    // saved node.name ambiguous; filtering it from enumeration is not proof
    // that the remaining node is the intended one.
    unselectable_names: Vec<(Direction, String)>,
    default_input: Option<String>,
    default_output: Option<String>,
    ambiguous_default_input: bool,
    ambiguous_default_output: bool,
    instance: Option<u64>,
    clients: Vec<(u64, u64)>,
    streams: Vec<GraphStream>,
    links: Vec<GraphLink>,
    failed_nodes: Vec<u64>,
    // Link activation alone is not evidence that a stream node is running.
    // Unknown/incomplete/idle/suspended nodes remain pending before opening;
    // after a live link they retire this pipe rather than revive old PCM.
    nonrunning_streams: Vec<u64>,
    // Enumeration can legitimately see an idle device. A live voice route
    // cannot: an active-looking link attached to a suspended sink/source
    // does not prove transfer at that end.
    nonrunning_endpoints: Vec<u64>,
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn endpoint_channels(value: &Value) -> Option<Vec<String>> {
    let channels: Vec<String> = if let Some(array) = value.as_array() {
        array.iter().map(|v| nonempty(v).map(|s| s.trim().to_owned())).collect::<Option<_>>()?
    } else {
        nonempty(value)?.trim_matches(|c: char| c.is_whitespace() || c == '[' || c == ']')
            .split(|c: char| c.is_whitespace() || c == ',').filter(|s| !s.is_empty())
            .map(str::to_owned).collect()
    };
    (!channels.is_empty()).then_some(channels)
}

fn default_name(value: &Value) -> Option<String> {
    if let Some(name) = nonempty(&value["name"]) {
        return Some(name.to_owned());
    }
    let decoded: Value = serde_json::from_str(value.as_str()?).ok()?;
    nonempty(&decoded["name"]).map(str::to_owned)
}

// A default can be reported by overlapping metadata authorities while the
// graph is changing. Do not make selection depend on iteration order, and do
// not let a later valid-looking value erase a conflicting removal/assignment.
fn note_default(slot: &mut Option<String>, seen: &mut bool, ambiguous: &mut bool, value: Option<String>) {
    if *seen {
        if *slot != value { *ambiguous = true; }
    } else {
        *slot = value;
        *seen = true;
    }
}

impl Graph {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let entries: Vec<Value> = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid PipeWire graph reply: {e}"))?;
        let mut graph = Self::default();
        let mut input_seen = false;
        let mut output_seen = false;
        for entry in &entries {
            match entry["type"].as_str() {
                Some("PipeWire:Interface:Core") if number(&entry["id"]) == Some(0) => {
                    let cookie = number(&entry["info"]["cookie"]).filter(|cookie| *cookie != 0)
                        .ok_or("PipeWire core did not report an instance cookie")?;
                    if graph.instance.replace(cookie).is_some() {
                        return Err("ambiguous PipeWire core instance".into());
                    }
                }
                Some("PipeWire:Interface:Client") => {
                    // Server-injected peer credentials; never a node's client-
                    // supplied application.process.id or its display name.
                    if let (Some(id), Some(pid)) = (
                        number(&entry["id"]),
                        number(&entry["info"]["props"]["pipewire.sec.pid"]).filter(|pid| *pid != 0),
                    ) { graph.clients.push((id, pid)); }
                }
                Some("PipeWire:Interface:Link") => {
                    let info = &entry["info"];
                    if let (Some(from), Some(to)) = (number(&info["output-node-id"]), number(&info["input-node-id"])) {
                        let state = match info["state"].as_str() {
                            Some("active") => LinkState::Active,
                            Some("error") => LinkState::Failed,
                            _ => LinkState::Pending,
                        };
                        let wire = (number(&info["output-port-id"]), number(&info["input-port-id"]),
                            number(&info["props"]["object.serial"]));
                        graph.links.push(GraphLink { from, to, state, wire });
                    }
                }
                Some("PipeWire:Interface:Node") => {
                    let props = &entry["info"]["props"];
                    let Some(node) = number(&entry["id"]).filter(|id| *id != 0) else { continue; };
                    if entry["info"]["state"].as_str() == Some("error") {
                        graph.failed_nodes.push(node);
                    }
                    let stream_direction = match props["media.class"].as_str() {
                        Some("Stream/Input/Audio") => Some(Direction::Input),
                        Some("Stream/Output/Audio") => Some(Direction::Output),
                        _ => None,
                    };
                    if let Some(direction) = stream_direction {
                        // The native stream's own state is an independent
                        // witness. A paused node can temporarily retain active
                        // links and buffered pipe bytes; do not grant on that.
                        if entry["info"]["state"].as_str() != Some("running") {
                            graph.nonrunning_streams.push(node);
                        }
                        if let (Some(client), Some(serial)) = (number(&props["client.id"]),
                            number(&props["object.serial"]).filter(|serial| *serial != 0))
                        {
                            graph.streams.push(GraphStream {
                                node,
                                serial,
                                client,
                                direction,
                                format: StreamFormat::read(&entry["info"]),
                            });
                        }
                        continue;
                    }
                    let direction = match props["media.class"].as_str() {
                        Some("Audio/Source" | "Audio/Source/Virtual") => Direction::Input,
                        Some("Audio/Sink" | "Audio/Sink/Virtual") => Direction::Output,
                        _ => continue,
                    };
                    let Some(id) = nonempty(&props["node.name"]) else { continue; };
                    let Some(serial) = number(&props["object.serial"]).filter(|n| *n != 0) else {
                        graph.unselectable_names.push((direction, id.to_owned()));
                        continue;
                    };
                    // A playback monitor is never a microphone fallback.
                    if direction == Direction::Input
                        && (id.ends_with(".monitor")
                            || props["device.class"].as_str() == Some("monitor")
                            || props["stream.capture.sink"].as_bool() == Some(true)
                            || matches!(props["stream.capture.sink"].as_str(), Some("true" | "1")))
                    {
                        graph.unselectable_names.push((direction, id.to_owned()));
                        continue;
                    }
                    let name = nonempty(&props["node.description"])
                        .or_else(|| nonempty(&props["node.nick"]))
                        .unwrap_or(id);
                    if entry["info"]["state"].as_str() != Some("running") {
                        graph.nonrunning_endpoints.push(node);
                    }
                    graph.endpoints.push(Endpoint {
                        device: Device { id: id.to_owned(), name: name.to_owned() },
                        serial,
                        node,
                        direction,
                        layout: ChannelLayout::read(&entry["info"]),
                        endpoint_rate: RawRate::read(&entry["info"]),
                        endpoint_encoding: RawEncoding::read(&entry["info"]),
                        endpoint_channels: RawChannels::read(&entry["info"]),
                    });
                }
                Some("PipeWire:Interface:Metadata")
                    if entry["props"]["metadata.name"].as_str() == Some("default")
                        || entry["info"]["props"]["metadata.name"].as_str() == Some("default") =>
                {
                    if let Some(items) = entry["metadata"].as_array() {
                        for item in items {
                            if number(&item["subject"]) != Some(0) {
                                continue;
                            }
                            match item["key"].as_str() {
                                Some("default.audio.source") => note_default(&mut graph.default_input,
                                    &mut input_seen, &mut graph.ambiguous_default_input, default_name(&item["value"])),
                                Some("default.audio.sink") => note_default(&mut graph.default_output,
                                    &mut output_seen, &mut graph.ambiguous_default_output, default_name(&item["value"])),
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // A pw-dump is not ordered. Comparing port pairs (not just the set of
        // source and sink IDs) catches a crossed FL/FR route on the same nodes.
        graph.links.sort_unstable_by_key(|l| (l.from, l.to, l.wire));
        Ok(graph)
    }

    fn ambiguous_default(&self, direction: Direction) -> bool {
        match direction {
            Direction::Input => self.ambiguous_default_input,
            Direction::Output => self.ambiguous_default_output,
        }
    }

    fn default_id(&self, direction: Direction) -> Option<&str> {
        if self.ambiguous_default(direction) { return None; }
        match direction {
            Direction::Input => self.default_input.as_deref(),
            Direction::Output => self.default_output.as_deref(),
        }
    }

    fn pick(&self, direction: Direction, requested: Option<&str>) -> Result<&Endpoint, String> {
        let _ = self.instance.ok_or("PipeWire core instance unavailable")?;
        if requested.is_none() && self.ambiguous_default(direction) {
            return Err(format!("ambiguous PipeWire default {}", direction.label()));
        }
        let id = requested
            .or_else(|| self.default_id(direction))
            .ok_or_else(|| format!("no PipeWire default {}", direction.label()))?;
        let mut found = self.endpoints.iter().filter(|p| p.direction == direction && p.device.id == id);
        let endpoint = found.next().ok_or_else(|| format!("PipeWire {} is unavailable", direction.label()))?;
        if found.next().is_some()
            || self.unselectable_names.iter().any(|(dir, name)| *dir == direction && name == id)
            || self.endpoints.iter().filter(|p| p.serial == endpoint.serial || p.node == endpoint.node).count() != 1
            || self.streams.iter().any(|p| p.serial == endpoint.serial || p.node == endpoint.node)
        {
            return Err(format!("ambiguous PipeWire {} selection", direction.label()));
        }
        if self.failed_nodes.contains(&endpoint.node) {
            return Err(format!("PipeWire {} device node reported an error", direction.label()));
        }
        Ok(endpoint)
    }

    fn list(&self, direction: Direction) -> Vec<Device> {
        let default = self.default_id(direction);
        let mut items: Vec<_> = self.endpoints.iter()
            .filter(|p| p.direction == direction && self.pick(direction, Some(&p.device.id)).is_ok())
            .map(|p| p.device.clone())
            .collect();
        items.sort_by(|a, b| {
            (Some(a.id.as_str()) != default, &a.name, &a.id)
                .cmp(&(Some(b.id.as_str()) != default, &b.name, &b.id))
        });
        items
    }

    fn route(&self, chosen: &Endpoint) -> Result<DeviceRoute, String> {
        Ok(DeviceRoute {
            id: chosen.device.id.clone(), serial: chosen.serial,
            instance: self.instance.ok_or("PipeWire core instance unavailable")?,
        })
    }

    fn check_route(&self, chosen: &Endpoint, route: &DeviceRoute, follows_default: bool) -> Result<(), String> {
        if follows_default && self.default_id(chosen.direction) != Some(chosen.device.id.as_str()) {
            return Err(format!("default PipeWire {} changed; reopen explicitly", chosen.direction.label()));
        }
        let current = self.pick(chosen.direction, Some(&chosen.device.id))?;
        if self.route(current)? != *route || current.node != chosen.node {
            return Err(format!("PipeWire {} was replaced; reopen explicitly", chosen.direction.label()));
        }
        Ok(())
    }

    /// Match the private pw-cat child's server-credentialed stream node and
    /// every link in its audio direction, not a writable pipe or a display ID.
    /// No link or incomplete activation is pending on startup. A graph error
    /// or a link to any other endpoint is a hard fault even if another link
    /// still appears active.
    fn stream_linked(&self, chosen: &Endpoint, pid: u32) -> Result<Option<(u64, u64)>, String> {
        self.stream_linked_at(chosen, pid, None)
    }

    // In-process SDK output shares the application PID. Its own official
    // stream node ID is required, not just some other stream of that PID.
    fn stream_linked_at(&self, chosen: &Endpoint, pid: u32, exact_node: Option<u64>) -> Result<Option<(u64, u64)>, String> {
        let mut streams = self.streams.iter().filter(|stream| {
            stream.direction == chosen.direction
                && exact_node.is_none_or(|node| stream.node == node)
                && self.clients.iter().any(|&(id, peer)| id == stream.client && peer == u64::from(pid))
                && self.clients.iter().filter(|&&(id, _)| id == stream.client).count() == 1
        });
        let Some(stream) = streams.next() else { return Ok(None); };
        if streams.next().is_some()
            || self.streams.iter().filter(|other| other.node == stream.node || other.serial == stream.serial).count() != 1
            || self.endpoints.iter().any(|other| other.node == stream.node || other.serial == stream.serial)
        {
            return Err("ambiguous PipeWire voice stream for the current client".into());
        }
        if self.failed_nodes.contains(&stream.node) {
            return Err(format!("PipeWire {} stream node reported an error", chosen.direction.label()));
        }
        let mut has_link = false;
        let mut all_active = true;
        for link in &self.links {
            let other = match chosen.direction {
                Direction::Input if link.to == stream.node => link.from,
                Direction::Output if link.from == stream.node => link.to,
                _ => continue,
            };
            if other != chosen.node { return Err("PipeWire voice stream connected to a different route".into()); }
            if link.state == LinkState::Failed {
                return Err(format!("PipeWire {} link reported an error", chosen.direction.label()));
            }
            has_link = true;
            all_active &= link.state == LinkState::Active;
        }
        Ok((has_link && all_active && !self.nonrunning_streams.contains(&stream.node)
            && !self.nonrunning_endpoints.contains(&chosen.node))
            .then_some((stream.node, stream.serial)))
    }

    fn check_input_link(&self, chosen: &Endpoint, route: &DeviceRoute, follows_default: bool, link: ActiveLink) -> Result<(), String> {
        if chosen.direction != Direction::Input { return Err("PipeWire stream is not capture".into()); }
        self.check_route(chosen, route, follows_default)?;
        if self.stream_linked(chosen, link.pid)? != Some(link.stream) {
            return Err("PipeWire capture link disappeared or was replaced while opening".into());
        }
        Ok(())
    }

    fn check_output_link(&self, chosen: &Endpoint, route: &DeviceRoute, follows_default: bool, link: ActiveLink) -> Result<(), String> {
        if chosen.direction != Direction::Output {
            return Err("PipeWire stream is not playback".into());
        }
        self.check_route(chosen, route, follows_default)?;
        if self.stream_linked(chosen, link.pid)? != Some(link.stream) {
            return Err("PipeWire playback route lost or replaced before selection".into());
        }
        Ok(())
    }
}

// Reap every child, including errors during setup/read/write. These direct
// PipeWire clients neither inherit caller stdin nor launch a shell/descendant.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn snapshot(stop: &AtomicBool) -> Result<Graph, String> {
    snapshot_until(|| stop.load(Ordering::Acquire))
}

fn snapshot_until(mut stopped: impl FnMut() -> bool) -> Result<Graph, String> {
    if stopped() {
        return Err("PipeWire graph read cancelled".into());
    }
    let mut child = ChildGuard(Command::new("pw-dump")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run pw-dump: {e}"))?);
    let stdout = child.0.stdout.take().ok_or("missing pw-dump stdout")?;
    let reader = thread::Builder::new().name("voice-pw-graph-read".into()).spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(DUMP_BYTES + 1).read_to_end(&mut bytes).map(|_| bytes)
    }).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + DUMP_LIMIT;
    let status = loop {
        if stopped() || Instant::now() >= deadline {
            break Err("PipeWire graph read cancelled or timed out".into());
        }
        match child.0.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => thread::park_timeout(TICK),
            Err(e) => break Err(format!("pw-dump failed: {e}")),
        }
    };
    // On timeout, closing the only writer also releases a blocked pipe reader.
    drop(child);
    let bytes = reader.join().map_err(|_| "pw-dump reader stopped")?
        .map_err(|e| format!("cannot read pw-dump: {e}"))?;
    if bytes.len() as u64 > DUMP_BYTES {
        return Err("PipeWire graph exceeds the read limit".into());
    }
    let status = status?;
    if !status.success() {
        return Err(format!("pw-dump exited: {status}"));
    }
    Graph::parse(&bytes)
}

pub fn devices() -> Result<Devices, String> {
    let graph = snapshot(&AtomicBool::new(false))?;
    let _ = graph.instance.ok_or("PipeWire core instance unavailable")?;
    Ok(Devices { inputs: graph.list(Direction::Input), outputs: graph.list(Direction::Output) })
}

fn client(direction: Direction, serial: u64) -> Command {
    let mut cmd = Command::new("pw-cat");
    cmd.arg(match direction {
            Direction::Input => "--record",
            Direction::Output => "--playback",
        })
        .arg(format!("--target={serial}"))
        .arg(format!("--rate={SAMPLE_RATE}"))
        // The raw pipe has a fixed native layout; rate/channel conversion for
        // the actual sink belongs to PipeWire, never to the Opus frame clock.
        .args(match direction {
            Direction::Input => ["--channels=1", "--channel-map=mono"],
            Direction::Output => ["--channels=2", "--channel-map=FL,FR"],
        })
        .args([
            "--format=s16",
            "--latency=20ms", "--media-role=Communication",
            "--properties={ node.dont-reconnect = true node.dont-fallback = true }",
            "--raw",
            "-",
        ])
        .stderr(Stdio::null());
    match direction {
        Direction::Input => cmd.stdin(Stdio::null()).stdout(Stdio::piped()),
        Direction::Output => cmd.stdin(Stdio::piped()).stdout(Stdio::null()),
    };
    cmd
}

// One irreversible state per pipe, never reused for a replacement. A permit
// covers exactly one playback Write or one capture delivery. Retiring a stream
// closes new admissions without waiting for already admitted I/O.
const MEDIA_OPEN: u8 = 0;
const MEDIA_IN_FLIGHT: u8 = 1;
const MEDIA_RETIRED: u8 = 2;
const MEDIA_FAILED: u8 = 3;

struct MediaAdmission<'a>(&'a AtomicU8);

impl Drop for MediaAdmission<'_> {
    fn drop(&mut self) {
        // Neither cancellation nor a fault can be undone by an in-flight
        // callback or a short write returning to the worker.
        let _ = self.0.compare_exchange(
            MEDIA_IN_FLIGHT, MEDIA_OPEN, Ordering::AcqRel, Ordering::Acquire,
        );
    }
}

#[derive(Debug)]
struct RouteWiring {
    wires: Vec<Wire>,
    layout: Option<ChannelLayout>,
    endpoint_rate: RawRate,
    endpoint_channels: RawChannels,
    endpoint_encoding: RawEncoding,
    stream_format: StreamFormat,
}

#[derive(Default)]
struct Signal {
    stop: AtomicBool,
    media_admission: AtomicU8,
    // A receive-policy cut may invalidate a frame after Pull has returned.
    // This is local per pipe; a retired handle cannot touch a replacement.
    playback_epoch: AtomicU64,
    // Only graph probes touch this witness; no graph lock or allocation on
    // the PCM path. A new pipe starts without its predecessor's port layout.
    route_wiring: Mutex<Option<RouteWiring>>,
    // Complete pipe transfer may be startup silence or pre-proof input.
    // Only a frame started and completed after route proof qualifies ready.
    io_pulse: AtomicU64,
    // The exact proof/transfer time, not the time the graph supervisor
    // notices a pulse. Both directions can block inside the OS pipe.
    pcm_progress: Mutex<Option<PcmTime>>,
    pulse: AtomicU64,
    verified: AtomicBool,
    failure: Mutex<Option<String>>,
    io_thread: Mutex<Option<ThreadId>>,
}

impl Signal {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
            || self.media_admission.load(Ordering::Acquire) >= MEDIA_RETIRED
    }

    fn live(&self) -> bool {
        self.verified.load(Ordering::Acquire) && !self.stopping()
    }

    fn seal(&self, terminal: u8) -> bool {
        if self.media_admission.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state < MEDIA_RETIRED).then_some(terminal)
        }).is_err() {
            return false;
        }
        self.stop.store(true, Ordering::Release);
        self.verified.store(false, Ordering::Release);
        true
    }

    fn retire(&self) {
        // An exact-stream retirement never waits for results, a lock or I/O.
        self.seal(MEDIA_RETIRED);
    }

    fn admit_media(&self) -> Option<MediaAdmission<'_>> {
        if self.stopping() {
            return None;
        }
        self.media_admission.compare_exchange(
            MEDIA_OPEN, MEDIA_IN_FLIGHT, Ordering::AcqRel, Ordering::Acquire,
        ).ok().map(|_| MediaAdmission(&self.media_admission))
    }

    fn playback_current(&self, epoch: u64) -> bool {
        self.live() && self.playback_epoch.load(Ordering::Acquire) == epoch
    }

    // A stale fill must not acquire another mixer callback after a policy cut.
    // A callback already admitted before the cut may finish; its output must
    // still pass the epoch check at the separate write/queue boundary.
    fn admit_playback_callback(&self, epoch: u64) -> Option<MediaAdmission<'_>> {
        if !self.playback_current(epoch) { return None; }
        let permit = self.admit_media()?;
        self.playback_current(epoch).then_some(permit)
    }

    fn register_io_thread(&self, id: ThreadId) {
        *self.io_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
    }

    fn join_supervisor(&self, thread: JoinHandle<()>) {
        // Both backends' supervisors join their own I/O worker. A callback
        // dropping its exact stream must not join that supervisor in return.
        // On other threads, keep normal synchronous owner cleanup.
        thread.thread().unpark();
        let from_io = *self.io_thread.lock().unwrap_or_else(|e| e.into_inner())
            == Some(thread::current().id());
        if !from_io { let _ = thread.join(); }
    }

    fn discard_playback_pcm(&self) {
        if !self.stopping() && self.playback_epoch.fetch_update(
            Ordering::AcqRel, Ordering::Acquire, |epoch| epoch.checked_add(1),
        ).is_err() {
            // Never wrap into an older permitted PCM epoch.
            self.retire();
        }
    }

    // Called only after every directional link is active and points to the
    // authenticated endpoint. A port/profile rewire need not replace either
    // node. Both capture and playback must retire their local PCM on a change.
    fn check_wiring(&self, graph: &Graph, direction: Direction, stream: u64, endpoint: u64) -> Result<bool, String> {
        let (from, to) = match direction {
            Direction::Input => (endpoint, stream),
            Direction::Output => (stream, endpoint),
        };
        let wires = graph.links.iter().filter(|l| l.from == from && l.to == to).map(|l| l.wire);
        let endpoint = graph.endpoints.iter().find(|p| p.direction == direction && p.node == endpoint);
        let layout = endpoint.map(|p| &p.layout);
        let rate = endpoint.map(|p| p.endpoint_rate).unwrap_or_default();
        let encoding = endpoint.map(|p| &p.endpoint_encoding).unwrap_or(&RawEncoding::Unreported);
        let channels = endpoint.map(|p| p.endpoint_channels).unwrap_or_default();
        // The input client can also renegotiate independently of the source.
        // Pin both ends, not the --channels=1 command or the last device name.
        let stream_format = graph.streams.iter()
            .find(|s| s.direction == direction && s.node == stream)
            .map(|s| s.format.clone())
            .unwrap_or_default();
        let mut expected = self.route_wiring.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prior) = expected.as_mut() {
            // First positive evidence pins rate and channel count. Once pinned,
            // loss or change cannot bridge old PCM into a newly negotiated route.
            let rate_ok = (rate == prior.endpoint_rate
                || (prior.endpoint_rate == RawRate::Unreported && matches!(rate, RawRate::Hz(_))))
                && (stream_format.rate == prior.stream_format.rate
                    || (prior.stream_format.rate == RawRate::Unreported
                        && matches!(stream_format.rate, RawRate::Hz(_))));
            let channels_ok = channels.matches_layout(layout)
                && (channels == prior.endpoint_channels
                    || (prior.endpoint_channels == RawChannels::Unreported
                        && matches!(channels, RawChannels::Count(_))))
                && stream_format.channels.matches_layout(Some(&stream_format.layout))
                && (stream_format.channels == prior.stream_format.channels
                    || (prior.stream_format.channels == RawChannels::Unreported
                        && matches!(stream_format.channels, RawChannels::Count(_))));
            let layout_ok = !layout.is_some_and(ChannelLayout::ambiguous)
                && layout == prior.layout.as_ref()
                && !stream_format.layout.ambiguous()
                && stream_format.layout == prior.stream_format.layout;
            let encoding_ok = encoding.continues(&prior.endpoint_encoding)
                && stream_format.encoding.continues(&prior.stream_format.encoding);
            if !encoding_ok || !rate_ok || !channels_ok || !layout_ok || !prior.wires.iter().copied().eq(wires) {
                drop(expected);
                let reason = if !encoding_ok {
                    format!("PipeWire {} negotiated sample format changed or became ambiguous; reopen explicitly", direction.label())
                } else if !rate_ok {
                    match direction {
                        Direction::Input => "PipeWire capture negotiated rate changed or became ambiguous; reopen explicitly",
                        Direction::Output => "PipeWire playback negotiated sink rate changed or became ambiguous; reopen explicitly",
                    }.to_owned()
                } else {
                    format!("PipeWire {} port wiring or channel map changed; reopen explicitly", direction.label())
                };
                self.fail(reason.clone());
                return Err(reason);
            }
            prior.endpoint_encoding.clone_from(encoding);
            prior.stream_format.encoding = stream_format.encoding;
            prior.endpoint_rate = rate;
            prior.endpoint_channels = channels;
            prior.stream_format.rate = stream_format.rate;
            prior.stream_format.channels = stream_format.channels;
        } else {
            let wires: Vec<_> = wires.collect();
            // An absent channel map is not a fallback or a reason to invent
            // FL/FR. Require separately identifiable wires. During discovery
            // incomplete data remains pending, never proof of recovery.
            if *encoding == RawEncoding::Unusable
                || rate == RawRate::Unusable
                || !channels.matches_layout(layout)
                || layout.is_some_and(ChannelLayout::ambiguous)
                || stream_format.ambiguous()
                || wires.is_empty() || wires.windows(2).any(|w| w[0] == w[1])
                || wires.iter().any(|&(out, input, serial)| {
                    serial.unwrap_or(0) == 0 && (out.unwrap_or(0) == 0 || input.unwrap_or(0) == 0)
                }) {
                return Ok(false);
            }
            *expected = Some(RouteWiring {
                wires,
                layout: layout.cloned(),
                endpoint_encoding: encoding.clone(),
                endpoint_rate: rate,
                endpoint_channels: channels,
                stream_format,
            });
        }
        Ok(true)
    }

    fn arm_pcm_watch(&self, at: PcmTime) {
        *self.pcm_progress.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
    }

    fn note_pcm_transfer(&self, at: PcmTime) {
        let mut progress = self.pcm_progress.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = progress.as_mut() && at.monotonic >= last.monotonic {
            *last = at;
        }
    }

    fn pcm_overdue(&self, now: PcmTime) -> bool {
        self.pcm_progress.lock().unwrap_or_else(|e| e.into_inner())
            .is_some_and(|last| now.exceeds(last, PCM_CONTINUITY_LIMIT))
    }

    fn fail_overdue_pcm(&self, direction: Direction, now: PcmTime) {
        if !self.live() { return; }
        let progress = self.pcm_progress.lock().unwrap_or_else(|e| e.into_inner());
        if progress.is_some_and(|last| now.exceeds(last, PCM_CONTINUITY_LIMIT)) {
            // The pump may still be in a syscall or callback. Seal this pipe
            // before teardown; already-admitted I/O cannot be retracted.
            self.fail(frame_timeout(direction.label()).to_string());
        }
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn verify(&self) -> bool {
        if self.stopping() { return false; }
        self.verified.store(true, Ordering::Release);
        if self.stopping() {
            self.verified.store(false, Ordering::Release);
            return false;
        }
        true
    }

    fn admit_callback(&self) -> Option<MediaAdmission<'_>> {
        if !self.live() { return None; }
        let permit = self.admit_media()?;
        // A callback and each PCM write share the same irreversible stream
        // gate. The mixer callback permit is dropped before the write attempt.
        self.live().then_some(permit)
    }

    fn fail(&self, error: String) {
        // Publish the reason under the same lock the reader uses. A prior
        // intentional stop must not become a user-facing backend error.
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        if !self.seal(MEDIA_FAILED) {
            return;
        }
        *failure = Some(error.clone());
        drop(failure);
        tracing::warn!("voice: {error}");
    }
}

// Keep the existing continuity limit across completed frames too. A
// delayed wake between frames must not reset the age of queued PCM. This
// clock belongs to one pump/pipe and is never carried to a new stream.
#[derive(Default)]
struct PcmContinuity(Option<Instant>);

impl PcmContinuity {
    fn deadline(&self, started: Instant) -> Instant {
        self.0.unwrap_or(started) + PCM_CONTINUITY_LIMIT
    }

    fn transferred(&mut self, checked_at: Instant) {
        self.0 = Some(checked_at);
    }

    fn frame_finished(&mut self, checked_at: Instant, measured_after_proof: bool) {
        if measured_after_proof {
            self.transferred(checked_at);
        } else {
            // Startup silence/discarded input never ran the post-proof
            // time witness. Its pre-read clock is not a continuity receipt:
            // a slow proof-crossing frame may finish hundreds of ms later.
            self.0 = None;
        }
    }
}

// Retain the actual clock read at the last transfer boundary. A separate
// clock read after the frame helper returns could hide a scheduler pause.
fn pcm_expired(signal: &Signal, checked_at: &mut PcmTime, deadline: Instant) -> bool {
    *checked_at = PcmTime::now();
    checked_at.monotonic >= deadline || signal.pcm_overdue(*checked_at)
}

fn frame_timeout(direction: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, format!("PipeWire {direction} PCM frame exceeded continuity budget"))
}

fn read_frame(reader: &mut impl Read, signal: &Signal, frame: &mut [u8; FRAME_BYTES],
    mut expired: impl FnMut() -> bool) -> io::Result<bool> {
    let mut filled = 0;
    while filled < frame.len() {
        if signal.stopping() { return Ok(false); }
        if expired() { return Err(frame_timeout("capture")); }
        let result = reader.read(&mut frame[filled..]);
        if signal.stopping() { return Ok(false); }
        // A short read can resume much later, or in the middle of one s16
        // sample. Do not present old+new bytes as a fresh sample frame.
        if expired() { return Err(frame_timeout("capture")); }
        match result {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "PipeWire capture closed")),
            Ok(n) if n <= frame.len() - filled => filled += n,
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid capture read length")),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(!signal.stopping())
}

#[derive(Clone, Copy)]
enum CaptureCheckpoint {
    Pipe,
    Callback,
}

/// One fixed-size mono frame on this exact pipe. The supplied time witness
/// lets offline tests prove discontinuity without sleeping or opening audio.
fn capture_one_frame_checked(pipe: &mut impl Read, on_frame: &mut OnFrame, signal: &Signal,
    bytes: &mut [u8; FRAME_BYTES], frame: &mut [f32; FRAME],
    mut expired: impl FnMut(CaptureCheckpoint) -> bool) -> io::Result<bool> {
    let began_verified = signal.verified.load(Ordering::Acquire);
    if !read_frame(pipe, signal, bytes, || began_verified && expired(CaptureCheckpoint::Pipe))? {
        return Ok(false);
    }
    if signal.stopping() { return Ok(false); }
    signal.io_pulse.fetch_add(1, Ordering::Relaxed);
    // The first read may straddle initial proof. Keep byte alignment but
    // discard the entire frame, never splice it into the next callback.
    if !began_verified || !signal.verified.load(Ordering::Acquire) { return Ok(true); }
    for (sample, pair) in frame.iter_mut().zip(bytes.chunks_exact(2)) {
        *sample = f32::from(i16::from_ne_bytes([pair[0], pair[1]])) / 32768.0;
    }
    // Check the clock before acquiring the final callback permit. If the
    // stream is retired while checking time, no callback has been admitted.
    // An already-executing callback remains nonblocking on retirement.
    if expired(CaptureCheckpoint::Callback) { return Err(frame_timeout("capture")); }
    let Some(_callback) = signal.admit_callback() else { return Ok(!signal.stopping()); };
    on_frame(frame);
    if signal.stopping() { return Ok(false); }
    // The already-admitted callback may have consumed that frame. Do not
    // call it a timely media proof or drain more old input after a long stall.
    if expired(CaptureCheckpoint::Callback) { return Err(frame_timeout("capture")); }
    signal.pulse.fetch_add(1, Ordering::Relaxed);
    Ok(true)
}

#[cfg(test)]
fn capture_one_frame(pipe: &mut impl Read, on_frame: &mut OnFrame, signal: &Signal,
    bytes: &mut [u8; FRAME_BYTES], frame: &mut [f32; FRAME],
    mut expired: impl FnMut() -> bool) -> io::Result<bool> {
    capture_one_frame_checked(pipe, on_frame, signal, bytes, frame, |_| expired())
}

fn capture_continuous_frame(pipe: &mut impl Read, on_frame: &mut OnFrame, signal: &Signal,
    bytes: &mut [u8; FRAME_BYTES], frame: &mut [f32; FRAME],
    continuity: &mut PcmContinuity, mut now: impl FnMut() -> PcmTime) -> io::Result<bool> {
    let started = now().monotonic;
    let deadline = continuity.deadline(started);
    let mut pipe_checked_at = None;
    let keep = capture_one_frame_checked(pipe, on_frame, signal, bytes, frame, |checkpoint| {
        let checked_at = now();
        if matches!(checkpoint, CaptureCheckpoint::Pipe) {
            pipe_checked_at = Some(checked_at);
        }
        checked_at.monotonic >= deadline || signal.pcm_overdue(checked_at)
    })?;
    if keep {
        // Callback work is bounded by the same deadline, but is not a byte
        // transfer. A delayed callback must not lend the old pipe a fresh age.
        continuity.frame_finished(pipe_checked_at.map_or(started, |at| at.monotonic), pipe_checked_at.is_some());
        if let Some(at) = pipe_checked_at {
            signal.note_pcm_transfer(at);
        }
    }
    Ok(keep)
}

fn capture(mut pipe: impl Read, mut on_frame: OnFrame, signal: &Signal) -> io::Result<()> {
    let mut bytes = [0; FRAME_BYTES];
    let mut frame = [0.0; FRAME];
    let mut continuity = PcmContinuity::default();
    while !signal.stopping() {
        if !capture_continuous_frame(&mut pipe, &mut on_frame, signal,
            &mut bytes, &mut frame, &mut continuity, PcmTime::now)? {
            break;
        }
    }
    Ok(())
}

// Pull is one 20 ms MONO session mix (including the generation, roster and
// gain gates), not interleaved input. Centre it after mixing: asking for
// twice as many samples or pulling each side separately would advance speech.
fn encode_playback(samples: &[f32; FRAME], bytes: &mut [u8; PLAYBACK_BYTES]) {
    for (sample, stereo) in samples.iter().copied().zip(bytes.chunks_exact_mut(4)) {
        let value = if sample.is_finite() { (sample * 32768.0).round() as i16 } else { 0 };
        let sample = value.to_ne_bytes();
        stereo[..2].copy_from_slice(&sample);
        stereo[2..].copy_from_slice(&sample);
    }
}

// Do not use Write::write_all: its internal short-write and Interrupted loops
// cannot see retirement or a stale PCM suffix. Every attempted syscall gets its
// own same-stream permit, released immediately on return.
fn write_playback_frame_epoch(pipe: &mut impl Write, bytes: &[u8; PLAYBACK_BYTES],
    signal: &Signal, epoch: u64, mut expired: impl FnMut() -> bool) -> io::Result<bool> {
    let mut written = 0;
    while written < bytes.len() {
        if signal.stopping() { return Ok(false); }
        if expired() { return Err(frame_timeout("playback")); }
        let result = {
            let Some(_admission) = signal.admit_media() else { return Ok(false); };
            // A mute, roster or connection cut may happen after Pull,
            // including between odd short writes. Preserve sample alignment
            // with zero bytes, never send an unadmitted old-frame suffix.
            // The single syscall admitted before a concurrent cut may finish.
            let fresh = signal.playback_epoch.load(Ordering::Acquire) == epoch;
            let data = if fresh { bytes } else { &SILENT_PLAYBACK };
            pipe.write(&data[written..])
        };
        if signal.stopping() {
            // In-flight bytes may have reached the consumer and hardware
            // buffering; cancellation is not a claim they were flushed.
            return Ok(false);
        }
        // A late syscall may have delivered an odd byte or even all of the
        // old frame. Fail the stream, not the sample: dropping only the suffix
        // and reusing the pipe would lose its PCM channel/sample alignment.
        if expired() { return Err(frame_timeout("playback")); }
        match result {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "PipeWire playback closed")),
            Ok(n) if n <= bytes.len() - written => written += n,
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid playback write length")),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

#[cfg(test)]
fn write_playback_frame_before(pipe: &mut impl Write, bytes: &[u8; PLAYBACK_BYTES],
    signal: &Signal, expired: impl FnMut() -> bool) -> io::Result<bool> {
    write_playback_frame_epoch(pipe, bytes, signal, signal.playback_epoch.load(Ordering::Acquire), expired)
}

#[cfg(test)]
fn write_playback_frame(pipe: &mut impl Write, bytes: &[u8; PLAYBACK_BYTES], signal: &Signal) -> io::Result<bool> {
    write_playback_frame_before(pipe, bytes, signal, || false)
}

fn playback_one_frame(pipe: &mut impl Write, pull: &mut Pull, signal: &Signal,
    bytes: &mut [u8; PLAYBACK_BYTES], frame: &mut [f32; FRAME],
    mut expired: impl FnMut() -> bool) -> io::Result<bool> {
    // A partial/empty callback outputs zero, never a previous frame tail.
    // Before proof the sink must still receive silence to establish its link,
    // but cannot consume the mixer/cue queue or count as post-proof media.
    let began_verified = signal.verified.load(Ordering::Acquire);
    let epoch = signal.playback_epoch.load(Ordering::Acquire);
    frame.fill(0.0);
    let mut pulled = false;
    if began_verified && signal.live() {
        // As for capture, the clock check must precede the final admission;
        // retirement during that check cannot start an old mixer callback.
        if expired() { return Err(frame_timeout("playback")); }
        if let Some(_callback) = signal.admit_playback_callback(epoch) {
            pull(frame);
            pulled = true;
        }
    }
    if signal.stopping() { return Ok(false); }
    encode_playback(frame, bytes);
    if !write_playback_frame_epoch(pipe, bytes, signal, epoch, || began_verified && expired())?
        || signal.stopping()
    {
        return Ok(false);
    }
    signal.io_pulse.fetch_add(1, Ordering::Relaxed);
    if began_verified && pulled && signal.playback_current(epoch) {
        signal.pulse.fetch_add(1, Ordering::Relaxed);
    }
    Ok(true)
}

// Scheduling every period from the actual wake lets even a small recurring
// oversleep grow the queue indefinitely. Keep an independent clock per pipe,
// but never repay a missed period with a burst of queue-consuming pulls.
#[derive(Default)]
struct PlayoutClock(Option<Instant>);

impl PlayoutClock {
    fn next_tick(&mut self, started: Instant) -> Instant {
        let due = self.0.unwrap_or(started);
        let next = if started.saturating_duration_since(due) >= PERIOD {
            started + PERIOD
        } else {
            // Correct ordinary jitter without ever scheduling an almost
            // immediate next pull (at most 1/8 of a period of correction).
            (due + PERIOD).max(started + (PERIOD - PERIOD / 8))
        };
        self.0 = Some(next);
        next
    }
}

fn playback(mut pipe: impl Write, mut pull: Pull, signal: &Signal) -> io::Result<()> {
    let mut bytes = [0; PLAYBACK_BYTES];
    let mut frame = [0.0; FRAME];
    let mut continuity = PcmContinuity::default();
    let mut cadence = PlayoutClock::default();
    while !signal.stopping() {
        let started = PcmTime::now();
        let next = cadence.next_tick(started.monotonic);
        let deadline = continuity.deadline(started.monotonic);
        let mut checked_at = started;
        let mut measured = false;
        if !playback_one_frame(&mut pipe, &mut pull, signal, &mut bytes, &mut frame,
            || { measured = true; pcm_expired(signal, &mut checked_at, deadline) })? {
            break;
        }
        continuity.frame_finished(checked_at.monotonic, measured);
        if measured {
            signal.note_pcm_transfer(checked_at);
        }
        // Do not use a pipe's free capacity to drain the mixer ahead of time.
        // Missed ticks are discarded rather than replayed in a burst.
        while !signal.stopping() && Instant::now() < next {
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
    }
    Ok(())
}

enum Pump {
    Capture(OnFrame),
    Playback(Pull),
}

fn finish_io(signal: &Signal, direction: Direction, result: io::Result<()>) {
    // A pipe failure or exit may happen while the supervisor is blocked on a
    // graph snapshot. Seal here, before waiting for the next snapshot/poll.
    let label = direction.label();
    match result {
        Err(error) => signal.fail(format!("PipeWire {label} stopped: {error}")),
        Ok(()) if !signal.stopping() => signal.fail(format!("PipeWire {label} I/O stopped")),
        Ok(()) => {}
    }
}

/// Only the first active link admits a new stream. Once admitted, a missing,
/// partial or replacement link is terminal even if its pipe is still open.
fn observe_link(
    direction: Direction,
    previous: Option<(u64, u64)>,
    observed: Result<Option<(u64, u64)>, String>,
) -> Result<Option<(u64, u64)>, String> {
    match (previous, observed?) {
        (None, current) => Ok(current),
        (Some(old), Some(current)) if old == current => Ok(None),
        (Some(_), Some(_)) => Err(format!("PipeWire {} stream was replaced", direction.label())),
        (Some(_), None) => Err(format!("PipeWire {} lost its active route", direction.label())),
    }
}

#[derive(Clone, Copy)]
struct ActiveLink {
    pid: u32,
    stream: (u64, u64),
}

struct Running {
    route: DeviceRoute,
    chosen: Endpoint,
    follows_default: bool,
    link: Option<ActiveLink>,
    signal: Arc<Signal>,
    supervisor: Option<JoinHandle<()>>,
}

impl Running {
    fn check_live_graph(&self, graph: &Graph, link: ActiveLink) -> Result<(), String> {
        let link_proof = match self.chosen.direction {
            Direction::Input => graph.check_input_link(&self.chosen, &self.route, self.follows_default, link),
            Direction::Output => graph.check_output_link(&self.chosen, &self.route, self.follows_default, link),
        };
        let proof = link_proof.and_then(|()| {
            if self.signal.check_wiring(graph, self.chosen.direction, link.stream.0, self.chosen.node)? {
                Ok(())
            } else {
                Err("PipeWire port wiring not yet confirmed".into())
            }
        });
        // The supervisor and handoff may observe different graph snapshots.
        // Once either rejects this pipe, an older successful snapshot must
        // never open its PCM gate again.
        if let Err(reason) = &proof { self.signal.fail(reason.clone()); }
        proof
    }

    fn require_live_route(&self, reason: &str) -> Result<DeviceRoute, String> {
        self.route().ok_or_else(|| self.failure().unwrap_or_else(|| reason.into()))
    }
}

impl Stream for Running {
    fn route(&self) -> Option<DeviceRoute> {
        self.signal.live().then(|| self.route.clone())
    }

    fn failure(&self) -> Option<String> {
        // The engine may wake before the supervisor. Reject locally queued
        // capture and staged transport audio before either can be sent.
        self.signal.fail_overdue_pcm(self.chosen.direction, PcmTime::now());
        self.signal.failure()
    }

    fn confirm_output_route(&self, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
        output_cancelled(cancelled)?;
        if let Some(error) = self.failure() {
            return Err(error);
        }
        let route = self.require_live_route("PipeWire output stopped before selection could be confirmed")?;
        let link = self.link.ok_or("PipeWire output has no confirmed live stream")?;
        // The ready notification proves a previous verified graph and one
        // media frame, not that a candidate is still bound at commit time.
        if self.chosen.direction != Direction::Output { return Err("PipeWire stream is not playback".into()); }
        let probed = snapshot_until(|| self.signal.stopping() || cancelled.load(Ordering::Acquire));
        output_cancelled(cancelled)?;
        let graph = probed?;
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.check_live_graph(&graph, link)?;
        output_cancelled(cancelled)?;
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.require_live_route("PipeWire output stopped during selection")?;
        Ok(route)
    }

    fn retire_output(&self) {
        self.signal.retire();
        if let Some(thread) = &self.supervisor {
            thread.thread().unpark();
        }
    }

    fn local_input_retirement(&self) -> Option<OutputRetirement> {
        if self.chosen.direction != Direction::Input { return None; }
        let signal = self.signal.clone();
        let supervisor = self.supervisor.as_ref().map(|t| t.thread().clone());
        Some(OutputRetirement::new(move || {
            signal.retire();
            if let Some(thread) = &supervisor { thread.unpark(); }
        }))
    }

    fn output_retirement(&self)->Option<OutputRetirement>{
        if self.chosen.direction!=Direction::Output{return None;}
        // A pw-cat stdin transfer plus pw-dump graph can confirm the route,
        // never the same stream's playback position/time. Keep presented_source
        // absent; neither this call stream nor local monitoring is a clock tap.
        // This closure owns precisely the current pipe's irreversible Signal,
        // not a global flag, a pipe lock, or a future replacement backend.
        let signal=self.signal.clone();
        let live=signal.clone();
        let pcm=signal.clone();
        let supervisor=self.supervisor.as_ref().map(|t|t.thread().clone());
        Some(OutputRetirement::with_frame_control(move||{
            signal.retire();
            if let Some(thread)=&supervisor{thread.unpark();}
        }, move||live.live(), move||pcm.discard_playback_pcm()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.signal.retire();
        if let Some(thread) = self.supervisor.take() {
            self.signal.join_supervisor(thread);
        }
    }
}

fn supervise(
    chosen: Endpoint,
    route: DeviceRoute,
    follows_default: bool,
    pump: Pump,
    signal: Arc<Signal>,
    ready: mpsc::SyncSender<Result<ActiveLink, String>>,
) {
    // On input this whole worker is created only by Backend::open_input.
    // Device listing and the playback constructor never reach this capture arm.
    let opened = (|| -> Result<_, String> {
        if signal.stopping() {
            return Err("PipeWire stream opening cancelled".into());
        }
        let mut child = ChildGuard(client(chosen.direction, chosen.serial).spawn()
            .map_err(|e| format!("cannot start native PipeWire {}: {e}", chosen.direction.label()))?);
        let state = signal.clone();
        let wake = thread::current();
        let direction = chosen.direction;
        let builder = thread::Builder::new().name(format!("voice-pw-{}-io", chosen.direction.label()));
        let io = match pump {
            Pump::Capture(callback) => {
                let pipe = child.0.stdout.take().ok_or("missing PipeWire capture pipe")?;
                builder.spawn(move || {
                    let result = capture(pipe, callback, &state);
                    finish_io(&state, direction, result);
                    wake.unpark();
                })
            }
            Pump::Playback(callback) => {
                let pipe = child.0.stdin.take().ok_or("missing PipeWire playback pipe")?;
                builder.spawn(move || {
                    let result = playback(pipe, callback, &state);
                    finish_io(&state, direction, result);
                    wake.unpark();
                })
            }
        }.map_err(|e| e.to_string())?;
        signal.register_io_thread(io.thread().id());
        Ok((child, io))
    })();
    let (mut child, io) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };

    let mut ready = Some(ready);
    let pid = child.0.id();
    let started = Instant::now();
    let mut last_pulse = 0;
    let mut last_io_pulse = 0;
    let mut last_io = started;
    let mut next_probe = started;
    let mut linked_stream = None;
    let media_stopped = || {
        signal.fail_overdue_pcm(chosen.direction, PcmTime::now());
        signal.stopping()
    };
    let fault = loop {
        if media_stopped() {
            // A pump can fail closed immediately while the graph supervisor
            // is waiting for its next poll. Preserve that actual failure.
            break signal.failure();
        }
        if io.is_finished() {
            break Some(format!("PipeWire {} I/O stopped", chosen.direction.label()));
        }
        match child.0.try_wait() {
            Ok(Some(status)) => break Some(format!("pw-cat {} exited: {status}", chosen.direction.label())),
            Ok(None) => {}
            Err(e) => break Some(format!("cannot monitor pw-cat: {e}")),
        }
        if ready.is_some() && started.elapsed() >= STALL + DUMP_LIMIT {
            break Some(format!("PipeWire {} did not confirm its active route and media", chosen.direction.label()));
        }
        // Probe immediately before granting the path and independently of
        // later PCM: a stale pw-cat pipe can remain writable without a route.
        if Instant::now() >= next_probe {
            // Check both verified PCM deadlines even while pw-dump is
            // pending, rather than waiting for a blocked pump or a graph timeout.
            let probe = snapshot_until(&media_stopped).and_then(|graph| {
                graph.check_route(&chosen, &route, follows_default)?;
                let observed = graph.stream_linked(&chosen, pid)?;
                if let Some((stream, _)) = observed
                    && !signal.check_wiring(&graph, chosen.direction, stream, chosen.node)? {
                    return Ok(None);
                }
                Ok(observed)
            });
            if media_stopped() { break signal.failure(); }
            match observe_link(chosen.direction, linked_stream, probe) {
                Ok(Some(identity)) => {
                    if signal.stopping() { break None; }
                    if !matches!(child.0.try_wait(), Ok(None)) {
                        break Some("PipeWire client exited before route confirmation".into());
                    }
                    linked_stream = Some(identity);
                    last_pulse = signal.pulse.load(Ordering::Relaxed);
                    let proof_at = PcmTime::now();
                    last_io = proof_at.monotonic;
                    signal.arm_pcm_watch(proof_at);
                    if !signal.verify() { break signal.failure(); }
                }
                Ok(None) => {}
                Err(_) if signal.stopping() => break signal.failure(),
                Err(error) => break Some(error),
            }
            next_probe = Instant::now() + if signal.live() { PROBE_PERIOD } else { START_PROBE };
        }
        let io_pulse = signal.io_pulse.load(Ordering::Relaxed);
        if io_pulse != last_io_pulse {
            last_io_pulse = io_pulse;
            last_io = Instant::now();
        }
        let pulse = signal.pulse.load(Ordering::Relaxed);
        if pulse != last_pulse {
            last_pulse = pulse;
            // Require service proof AND a complete frame whose callback was
            // admitted after proof. Startup silence only proves pipe liveness,
            // never ready. This is not a physical loopback measurement.
            if signal.live()
                && let Some(stream) = linked_stream
                && let Some(tx) = ready.take()
            {
                let _ = tx.send(Ok(ActiveLink { pid, stream }));
            }
        }
        if last_io.elapsed() >= STALL {
            break Some(format!("PipeWire {} stopped transferring frames", chosen.direction.label()));
        }
        thread::park_timeout(TICK);
    };

    if let Some(error) = fault {
        signal.fail(error);
    }
    signal.retire();
    if let Some(tx) = ready.take() {
        let error = signal.failure().unwrap_or_else(|| "PipeWire stream opening cancelled".into());
        let _ = tx.send(Err(error));
    }
    // Fail closed before potentially blocking teardown. Closing the pipe
    // releases I/O even if the service graph stopped making progress.
    drop(child);
    io.thread().unpark();
    let _ = io.join();
}

pub fn resolve_input(device: Option<&str>) -> Result<DeviceRoute, String> {
    resolve_input_candidate(device, &AtomicBool::new(false))
}

pub fn resolve_input_candidate(device: Option<&str>, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
    let graph = snapshot(cancelled)?;
    super::input_cancelled(cancelled)?;
    graph.route(graph.pick(Direction::Input, device)?)
}

fn open(direction: Direction, requested: Option<&str>, expected: Option<&DeviceRoute>, pump: Pump, cancelled: Option<&AtomicBool>) -> Result<Box<dyn Stream>, String> {
    let signal = Arc::new(Signal::default());
    let cancel = cancelled.unwrap_or(&signal.stop);
    let check_cancel = || if direction == Direction::Input {
        super::input_cancelled(cancel)
    } else { output_cancelled(cancel) };
    let graph = snapshot(cancel)?;
    let chosen = graph.pick(direction, requested)?.clone();
    let route = graph.route(&chosen)?;
    if expected.is_some_and(|expected| expected != &route) {
        return Err(format!("PipeWire {} changed; select and authorize it again", direction.label()));
    }
    let state = signal.clone();
    let actual = route.clone();
    let follows_default = requested.is_none();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let endpoint = chosen.clone();
    check_cancel()?;
    let supervisor = thread::Builder::new().name(format!("voice-pw-{}", direction.label()))
        .spawn(move || supervise(chosen, actual, follows_default, pump, state, ready_tx))
        .map_err(|e| e.to_string())?;
    let mut stream = Running { route, chosen: endpoint, follows_default, link: None, signal: signal.clone(), supervisor: Some(supervisor) };
    let deadline = Instant::now() + STALL + DUMP_LIMIT + TICK;
    loop {
        check_cancel()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("timed out opening PipeWire {}", direction.label()));
        }
        let receipt = ready_rx.recv_timeout(TICK.min(remaining));
        check_cancel()?;
        match receipt {
            Ok(Ok(link)) => {
                stream.require_live_route("PipeWire stream lost its route during setup")?;
                if direction == Direction::Input || cancelled.is_none() {
                    // Direct output (like capture) has no later candidate
                    // commit hook. Recheck the complete current route before
                    // publishing an asynchronous ready notification as live.
                    let proof = snapshot_until(|| signal.stopping() || cancel.load(Ordering::Acquire))
                        .and_then(|graph| stream.check_live_graph(&graph, link));
                    stream.require_live_route("PipeWire stream stopped during confirmation")?;
                    proof?;
                }
                check_cancel()?;
                stream.link = Some(link);
                return Ok(Box::new(stream));
            }
            Ok(Err(error)) => return Err(error),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) =>
                return Err(format!("PipeWire {} stopped during setup", direction.label())),
        }
    }
}

pub fn open_input(device: Option<&str>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
    open_input_pinned(device, None, on_frame)
}

pub fn open_input_pinned(device: Option<&str>, pin: Option<&DeviceRoute>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
    open(Direction::Input, device, pin, Pump::Capture(on_frame), None)
}

pub fn open_input_candidate(device: Option<&str>, pin: Option<&DeviceRoute>, on_frame: OnFrame,
    cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
    open(Direction::Input, device, pin, Pump::Capture(on_frame), Some(cancelled))
}

pub fn resolve_local_output(device: &str, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
    let graph = snapshot(cancelled)?;
    output_cancelled(cancelled)?;
    graph.route(graph.pick(Direction::Output, Some(device))?)
}

pub fn open_local_output(device: &str, expected: &DeviceRoute, pull: Pull,
    cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
    open(Direction::Output, Some(device), Some(expected), Pump::Playback(pull), Some(cancelled))
}

pub fn open_output(device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String> {
    open(Direction::Output, device, None, Pump::Playback(pull), None)
}

pub fn open_output_candidate(device: Option<&str>, pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
    open(Direction::Output, device, None, Pump::Playback(pull), Some(cancelled))
}

// A late hotplug observation is read-only. In particular an unavailable
// explicit node.name cannot use the current default or a matching label.
pub(super) fn observe_call_output_route(device: Option<&str>, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
    output_cancelled(cancelled)?;
    let graph = snapshot(cancelled)?;
    output_cancelled(cancelled)?;
    graph.route(graph.pick(Direction::Output, device)?)
}

/// Only the engine's actual call output may get a clock-capable source.
/// Ringer, local monitor and ordinary playback retain the existing path.
pub(super) fn open_call_output_candidate(device: Option<&str>, pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
    open_call_output_pinned_candidate(device,None,pull,cancelled)
}

pub(super) fn open_call_output_pinned_candidate(device: Option<&str>, expected:Option<&DeviceRoute>,
    pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
    #[cfg(all(target_os = "linux", aurora_pipewire_native))]
    { native_output::open(device, expected, pull, cancelled) }
    #[cfg(not(all(target_os = "linux", aurora_pipewire_native)))]
    { open(Direction::Output, device, expected, Pump::Playback(pull), Some(cancelled)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // Synthetic CLI-shaped graph; never invokes PipeWire or reaches any device.
    const GRAPH: &[u8] = br#"[
        {"id":0,"type":"PipeWire:Interface:Core","info":{"cookie":501}},
        {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
          {"subject":0,"key":"default.audio.source","value":{"name":"mic.usb"}},
          {"subject":0,"key":"default.audio.sink","value":"{\"name\":\"sink.usb\"}"}
        ]},
        {"id":11,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"mic.builtin","object.serial":21,"media.class":"Audio/Source"}}},
        {"id":12,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"mic.usb","object.serial":"22","media.class":"Audio/Source","node.description":"USB microphone"}}},
        {"id":13,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink.usb","object.serial":23,"media.class":"Audio/Sink"}}},
        {"id":14,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink.usb.monitor","object.serial":24,"media.class":"Audio/Source"}}},
        {"id":15,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"app.rec","object.serial":25,"media.class":"Stream/Input/Audio"}}}
    ]"#;

    #[test]
    fn audio_pipewire_selects_default_and_explicit_serial_without_monitor_fallback() {
        let graph = Graph::parse(GRAPH).unwrap();
        assert_eq!(graph.list(Direction::Input).iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            ["mic.usb", "mic.builtin"]);
        assert_eq!(graph.pick(Direction::Input, None).unwrap().serial, 22);
        assert_eq!(graph.pick(Direction::Output, None).unwrap().serial, 23);
        assert_eq!(graph.pick(Direction::Input, Some("mic.builtin")).unwrap().serial, 21);
        assert!(graph.pick(Direction::Input, Some("sink.usb.monitor")).is_err());
        assert!(graph.pick(Direction::Input, Some("unplugged")).is_err());
        assert!(graph.pick(Direction::Output, Some("mic.usb")).is_err());
    }

    // Exercise the input path, not the analogous output rebind fixture: two
    // profiles can share an ordinary display label while the saved node.name
    // is absent, ambiguous, or recreated after a graph refresh.
    #[test]
    fn m43t_source_profiles_refresh_keep_explicit_id_and_reject_old_pin() {
        use serde_json::json;
        let mut entries: Vec<Value> = serde_json::from_slice(GRAPH).unwrap();
        let usb = entries.iter().position(|e| number(&e["id"]) == Some(12)).unwrap();
        let builtin = entries.iter().position(|e| number(&e["id"]) == Some(11)).unwrap();
        let metadata = entries.iter().position(|e| e["type"] == "PipeWire:Interface:Metadata").unwrap();
        entries[usb]["info"]["props"]["node.description"] = json!("Headset");
        entries[builtin]["info"]["props"]["node.description"] = json!("Headset");
        let profile = json!({"id":16,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{
            "media.class":"Audio/Source","node.name":"mic.usb-hfp","node.description":"Headset",
            "object.serial":26}}});
        entries.push(profile);
        let parse = |rows: &[Value]| Graph::parse(&serde_json::to_vec(rows).unwrap()).unwrap();
        let list_ids = |graph: &Graph| graph.list(Direction::Input).into_iter()
            .map(|device| device.id).collect::<Vec<_>>();
        let initial = parse(&entries);
        assert_eq!(list_ids(&initial), ["mic.usb", "mic.builtin", "mic.usb-hfp"]);
        let chosen = initial.pick(Direction::Input, Some("mic.usb")).unwrap().clone();
        let pin = initial.route(&chosen).unwrap();

        // Withdrawal of the default alone does not change explicit selection.
        entries[metadata]["metadata"][0]["value"] = Value::Null;
        let no_default = parse(&entries);
        assert!(no_default.pick(Direction::Input, None).is_err());
        assert!(no_default.check_route(&chosen, &pin, true).is_err());
        assert!(no_default.check_route(&chosen, &pin, false).is_ok());

        // A different default/profile with the same label must not replace
        // the missing explicit choice. Neither aliasing monitor nor an
        // endpoint whose serial is not known may masquerade as that choice.
        entries[metadata]["metadata"][0]["value"] = json!({"name":"mic.usb-hfp"});
        let mut absent = entries.clone();
        absent.remove(usb);
        for alias in [
            json!({"id":51,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{
                "media.class":"Audio/Source","node.name":"mic.usb","node.description":"Headset",
                "object.serial":101,"device.class":"monitor"}}}),
            json!({"id":52,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{
                "media.class":"Audio/Source","node.name":"mic.usb","node.description":"Headset",
                "object.serial":0}}}),
        ] {
            let mut rows = absent.clone();
            rows.push(alias.clone());
            let graph = parse(&rows);
            assert_eq!(list_ids(&graph), ["mic.usb-hfp", "mic.builtin"]);
            assert!(graph.pick(Direction::Input, Some("mic.usb")).is_err());
            assert_eq!(graph.pick(Direction::Input, None).unwrap().device.id, "mic.usb-hfp");
            assert!(graph.check_route(&chosen, &pin, false).is_err());

            // A real source reappears while a same-name placeholder or
            // monitor is still in the graph. It is not uniquely selectable.
            rows.push(entries[usb].clone());
            let ambiguous = parse(&rows);
            assert!(ambiguous.pick(Direction::Input, Some("mic.usb")).is_err());
            assert!(!list_ids(&ambiguous).iter().any(|id| id == "mic.usb"));
        }

        // Once the conflicting row is withdrawn, the exact saved profile
        // can return with a new serial; the prior route remains unusable.
        entries[usb]["info"]["props"]["object.serial"] = json!(220);
        entries[usb]["info"]["props"]["node.description"] = json!("Headset (reconnected)");
        let fresh = parse(&entries);
        let selected = fresh.pick(Direction::Input, Some("mic.usb")).unwrap().clone();
        let fresh_pin = fresh.route(&selected).unwrap();
        assert_eq!(selected.device.id, chosen.device.id);
        assert_ne!(fresh_pin, pin);
        assert!(fresh.check_route(&chosen, &pin, false).is_err());
        assert!(fresh.check_route(&selected, &fresh_pin, false).is_ok());
        assert_eq!(fresh.pick(Direction::Input, None).unwrap().device.id, "mic.usb-hfp");
        assert!(fresh.list(Direction::Input).iter().any(|d|
            d.id == "mic.usb" && d.name == "Headset (reconnected)"));

        // Metadata recovers to the explicit source; both modes may now use
        // the fresh witness, never the pre-refresh pin.
        entries[metadata]["metadata"][0]["value"] = json!({"name":"mic.usb"});
        let restored = parse(&entries);
        assert!(restored.check_route(&selected, &fresh_pin, true).is_ok());
        assert!(restored.check_route(&chosen, &pin, true).is_err());
    }

    #[test]
    fn audio_pipewire_reports_default_change_hot_unplug_and_serial_reuse() {
        let mut graph = Graph::parse(GRAPH).unwrap();
        let chosen = graph.pick(Direction::Input, None).unwrap().clone();
        let pin = graph.route(&chosen).unwrap();
        graph.default_input = Some("mic.builtin".into());
        assert!(graph.check_route(&chosen, &pin, true).is_err());
        assert!(graph.check_route(&chosen, &pin, false).is_ok());
        graph.instance = Some(502); // server restart can reuse the same name and serial
        assert!(graph.check_route(&chosen, &pin, false).is_err());
        graph.instance = Some(501);
        graph.endpoints.iter_mut().find(|p| p.serial == 22).unwrap().serial = 30;
        assert!(graph.check_route(&chosen, &pin, false).is_err());
        graph.endpoints.retain(|p| p.serial != 30);
        assert!(graph.check_route(&chosen, &pin, false).is_err());
        graph.default_input = Some("sink.usb.monitor".into());
        assert!(graph.pick(Direction::Input, None).is_err());
    }

    #[test]
    fn w52_local_monitor_pinned_default_change_removal_and_old_playout_never_retarget() {
        let mut graph=Graph::parse(GRAPH).unwrap();
        let chosen=graph.pick(Direction::Input,Some("mic.usb")).unwrap().clone();
        let pin=graph.route(&chosen).unwrap();
        graph.default_input=Some("mic.builtin".into());
        assert!(graph.check_route(&chosen,&pin,false).is_ok());
        assert_ne!(graph.pick(Direction::Input,None).unwrap().serial, pin.serial);
        graph.endpoints.retain(|p|p.serial!=pin.serial);
        assert!(graph.check_route(&chosen,&pin,false).is_err());
        assert!(graph.pick(Direction::Input,Some("mic.usb")).is_err());

        // Synthetic write admission only. A pending old sidetone buffer is
        // not transferable to a fresh output; no actual device/PCM I/O.
        let old=Signal::default();
        assert!(old.verify());
        let epoch=old.playback_epoch.load(Ordering::Acquire);
        let invited=old.admit_playback_callback(epoch).unwrap();
        old.retire();
        drop(invited);
        assert!(old.admit_playback_callback(epoch).is_none());
        assert!(old.admit_media().is_none());
        let replacement=Signal::default();
        assert!(replacement.verify());
        assert!(replacement.admit_playback_callback(0).is_some());
        old.retire();
        assert!(replacement.live());
    }

    #[test]
    fn w49_pipewire_conflicting_default_never_selects_by_dump_order_or_revives_after_removal() {
        use serde_json::json;
        let base = Graph::parse(GRAPH).unwrap();
        let old = base.pick(Direction::Input, None).unwrap().clone();
        let route = base.route(&old).unwrap();
        for conflict in [json!({"name":"mic.builtin"}), Value::Null, json!({"name":""})] {
            let mut entries: Vec<Value> = serde_json::from_slice(GRAPH).unwrap();
            entries.push(json!({"id":70,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
                {"subject":0,"key":"default.audio.source","value":conflict},
                {"subject":0,"key":"default.audio.source","value":{"name":"mic.usb"}},
                {"subject":0,"key":"default.audio.sink","value":{"name":"sink.usb"}},
                {"subject":99,"key":"default.audio.sink","value":{"name":"unrelated"}}
            ]}));
            for reverse in [false,true] {
                if reverse { entries.reverse(); }
                let graph = Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
                assert!(graph.pick(Direction::Input,None).unwrap_err().contains("ambiguous"));
                assert!(graph.check_route(&old,&route,true).is_err());
                assert!(graph.check_route(&old,&route,false).is_ok());
                assert_eq!(graph.pick(Direction::Input,Some("mic.builtin")).unwrap().serial,21);
                assert_eq!(graph.pick(Direction::Output,None).unwrap().serial,23);
            }
        }
        let mut entries: Vec<Value> = serde_json::from_slice(GRAPH).unwrap();
        entries.push(json!({"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
            {"subject":0,"key":"default.audio.source","value":{"name":"mic.usb"}},
            {"subject":0,"key":"default.audio.sink","value":{"name":"sink.other"}}
        ]}));
        let graph=Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        assert!(graph.pick(Direction::Output,None).is_err());
        assert_eq!(graph.pick(Direction::Output,Some("sink.usb")).unwrap().serial,23);
        assert_eq!(graph.pick(Direction::Input,None).unwrap().serial,22);
    }

    #[test]
    fn w49_pipewire_nonrunning_stream_with_active_link_never_reuses_old_pcm_admission() {
        use serde_json::json;
        for direction in [Direction::Input, Direction::Output] {
            let base=Graph::parse(GRAPH).unwrap();
            let chosen=base.pick(direction,None).unwrap().clone();
            let route=base.route(&chosen).unwrap();
            let (from,to,class)=match direction {
                Direction::Input => (chosen.node,32,"Stream/Input/Audio"),
                Direction::Output => (32,chosen.node,"Stream/Output/Audio"),
            };
            let mut entries:Vec<Value>=serde_json::from_slice(GRAPH).unwrap();
            let index=entries.len()+1;
            entries.extend([
                json!({"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":9001}}}),
                json!({"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":class,"client.id":31,"object.serial":700}}}),
                json!({"id":33,"type":"PipeWire:Interface:Link","info":{"output-node-id":from,"input-node-id":to,"state":"active"}}),
            ]);
            let inspect=|entries:&[Value], previous| {
                let graph=Graph::parse(&serde_json::to_vec(entries).unwrap()).unwrap();
                observe_link(direction,previous,graph.check_route(&chosen,&route,true)
                    .and_then(|()|graph.stream_linked(&chosen,9001)))
            };
            let linked=inspect(&entries,None).unwrap();
            assert_eq!(linked,Some((32,700)));
            for state in [Value::from("idle"),Value::from("suspended"),Value::from("creating"),Value::Null,Value::from("unknown")] {
                entries[index]["info"]["state"]=state;
                assert_eq!(inspect(&entries,None).unwrap(),None);
                let error=inspect(&entries,linked).unwrap_err();
                assert!(error.contains("lost its active route"));
                let signal=Signal::default();
                assert!(signal.verify());
                // This is the same actual terminal path as the supervisor.
                signal.fail(error);
                assert!(!signal.live() && signal.admit_callback().is_none());
                let mut bytes=[0;FRAME_BYTES]; let mut frame=[0.0;FRAME];
                let mut captured:OnFrame=Box::new(|_|panic!("old capture callback after graph pause"));
                let mut pull:Pull=Box::new(|_|panic!("old playback callback after graph pause"));
                let mut input=Cursor::new([0x63;FRAME_BYTES]);
                let mut output=Vec::new();
                assert!(!capture_one_frame(&mut input,&mut captured,&signal,&mut bytes,&mut frame,||false).unwrap());
                assert!(!playback_one_frame(&mut output,&mut pull,&signal,&mut [0;PLAYBACK_BYTES],&mut frame,||false).unwrap());
                assert_eq!(input.position(),0);
                assert!(output.is_empty());
                entries[index]["info"]["state"]=Value::from("running");
                assert_eq!(inspect(&entries,linked).unwrap(),None); // native id may return
                assert!(!signal.verify()); // but never this retired pipe
            }
            // A fresh graph with a new stream can establish a fresh signal;
            // neither the old partial bytes nor old callback authority carry.
            entries[index]["info"]["props"]["object.serial"]=Value::from(701);
            assert_eq!(inspect(&entries,None).unwrap(),Some((32,701)));
            assert!(inspect(&entries,linked).is_err());
            let fresh=Signal::default();
            assert!(fresh.verify());
            assert!(fresh.admit_callback().is_some());
        }
    }

    #[test]
    fn w49_pipewire_graph_loss_during_odd_short_transfer_cannot_join_replacement_pcm() {
        struct PausedCapture<'a> { signal: &'a Signal, prefix: usize, reads: usize }
        impl Read for PausedCapture<'_> {
            fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
                self.reads+=1;
                match self.reads {
                    1 => { into[..self.prefix].fill(0x21); Ok(self.prefix) }
                    2 => {
                        let fault=observe_link(Direction::Input,Some((32,700)),Ok(None)).unwrap_err();
                        self.signal.fail(fault);
                        into.fill(0x21);
                        Ok(into.len())
                    }
                    _ => panic!("old input pipe read after route loss"),
                }
            }
        }
        struct PausedPlayback<'a> { signal: &'a Signal, prefix: usize, old: Vec<u8> }
        impl Write for PausedPlayback<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert!(self.old.is_empty());
                self.old.extend_from_slice(&bytes[..self.prefix]);
                let fault=observe_link(Direction::Output,Some((32,700)),Ok(None)).unwrap_err();
                self.signal.fail(fault);
                Ok(self.prefix)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("retired PCM must not flush") }
        }
        for prefix in [1,17,FRAME_BYTES/2-1] {
            let old=Signal::default();
            assert!(old.verify());
            let mut read=PausedCapture{signal:&old,prefix,reads:0};
            let mut old_callback:OnFrame=Box::new(|_|panic!("partial old capture was delivered"));
            let mut bytes=[0;FRAME_BYTES];let mut frame=[0.0;FRAME];
            assert!(!capture_one_frame(&mut read,&mut old_callback,&old,&mut bytes,&mut frame,||false).unwrap());
            assert_eq!(read.reads,2);
            assert!(!old.verify());
            let fresh=Signal::default();
            assert!(fresh.verify());
            let frames=Arc::new(AtomicU64::new(0));
            let delivered=frames.clone();
            let mut callback:OnFrame=Box::new(move|pcm|{
                assert_eq!(pcm.len(),FRAME);
                assert!(pcm.iter().all(|v| *v==f32::from(0x4242_i16)/32768.0));
                delivered.fetch_add(1,Ordering::Relaxed);
            });
            // Reuse scratch deliberately: the fresh pipe must overwrite
            // every byte, never splice data from the old odd partial sample.
            let mut input=Short(Cursor::new([0x42;FRAME_BYTES]));
            assert!(capture_one_frame(&mut input,&mut callback,&fresh,&mut bytes,&mut frame,||false).unwrap());
            assert_eq!(frames.load(Ordering::Relaxed),1);

            let old=Signal::default();
            assert!(old.verify());
            let mut output=PausedPlayback{signal:&old,prefix,old:Vec::new()};
            let mut pull:Pull=Box::new(|pcm|pcm.fill(0.75));
            let mut playback_bytes=[0;PLAYBACK_BYTES];
            assert!(!playback_one_frame(&mut output,&mut pull,&old,&mut playback_bytes,&mut frame,||false).unwrap());
            assert_eq!(output.old.len(),prefix);
            assert!(!old.verify());
            let fresh=Signal::default();
            assert!(fresh.verify());
            let mut output=Vec::new();
            let mut fresh_pull:Pull=Box::new(|pcm|pcm.fill(0.0));
            assert!(playback_one_frame(&mut output,&mut fresh_pull,&fresh,&mut playback_bytes,&mut frame,||false).unwrap());
            assert_eq!(output.len(),PLAYBACK_BYTES);
            assert!(output.iter().all(|byte|*byte==0));
        }
    }

    #[test]
    fn w49_pipewire_cross_client_node_or_serial_alias_cannot_claim_live_link() {
        use serde_json::json;
        let mut entries:Vec<Value>=serde_json::from_slice(GRAPH).unwrap();
        entries.extend([
            json!({"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":9001}}}),
            json!({"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":"Stream/Output/Audio","client.id":31,"object.serial":700}}}),
            json!({"id":33,"type":"PipeWire:Interface:Link","info":{"output-node-id":32,"input-node-id":13,"state":"active"}}),
            json!({"id":41,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":9002}}}),
        ]);
        for (node,serial) in [(32,701),(42,700)] {
            let mut graph_entries=entries.clone();
            graph_entries.push(json!({"id":node,"type":"PipeWire:Interface:Node","info":{"state":"running",
                "props":{"media.class":"Stream/Input/Audio","client.id":41,"object.serial":serial}}}));
            let graph=Graph::parse(&serde_json::to_vec(&graph_entries).unwrap()).unwrap();
            let chosen=graph.pick(Direction::Output,None).unwrap();
            assert!(graph.stream_linked(chosen,9001).unwrap_err().contains("ambiguous"));
        }
        entries.push(json!({"id":42,"type":"PipeWire:Interface:Node","info":{"state":"running",
            "props":{"media.class":"Stream/Input/Audio","client.id":41,"object.serial":23}}}));
        let graph=Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        assert!(graph.pick(Direction::Output,None).is_err());
    }

    #[test]
    fn w52_native_output_exact_own_node_rejects_other_same_pid_and_replacement() {
        use serde_json::json;
        let mut entries:Vec<Value>=serde_json::from_slice(GRAPH).unwrap();
        entries.extend([
            json!({"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":9001}}}),
            json!({"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":"Stream/Output/Audio","client.id":31,"object.serial":700}}}),
            json!({"id":33,"type":"PipeWire:Interface:Link","info":{"output-node-id":32,"input-node-id":13,"state":"active"}}),
            json!({"id":42,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":"Stream/Output/Audio","client.id":31,"object.serial":701}}}),
            json!({"id":43,"type":"PipeWire:Interface:Link","info":{"output-node-id":42,"input-node-id":13,"state":"active"}}),
        ]);
        let graph=Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        let chosen=graph.pick(Direction::Output,None).unwrap();
        assert!(graph.stream_linked(chosen,9001).is_err());
        assert_eq!(graph.stream_linked_at(chosen,9001,Some(32)).unwrap(),Some((32,700)));
        assert_eq!(graph.stream_linked_at(chosen,9002,Some(32)).unwrap(),None);
        assert_eq!(graph.stream_linked_at(chosen,9001,Some(99)).unwrap(),None);
        entries.retain(|e|e["id"]!=Value::from(32) && e["id"]!=Value::from(33));
        let graph=Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        let chosen=graph.pick(Direction::Output,None).unwrap();
        assert_eq!(graph.stream_linked_at(chosen,9001,Some(32)).unwrap(),None);
        assert_eq!(graph.stream_linked_at(chosen,9001,Some(42)).unwrap(),Some((42,701)));
    }

    #[test]
    fn w15_pipewire_output_needs_server_peer_active_link_and_unique_target() {
        let mut entries: Vec<Value> = serde_json::from_slice(GRAPH).unwrap();
        entries.extend(serde_json::from_str::<Vec<Value>>(r#"[
            {"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":"9321"}}},
            {"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":"Stream/Output/Audio","client.id":31,"object.serial":700,"application.process.id":8321}}},
            {"id":33,"type":"PipeWire:Interface:Link","info":{"output-node-id":32,"input-node-id":13,"state":"paused"}}
        ]"#).unwrap());
        let graph = Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        let chosen = graph.pick(Direction::Output, None).unwrap().clone();
        assert_eq!(graph.stream_linked(&chosen, 9321).unwrap(), None);
        entries.last_mut().unwrap()["info"]["state"] = Value::from("active");
        let graph = Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        assert_eq!(graph.stream_linked(&chosen, 9321).unwrap(), Some((32, 700)));
        assert_eq!(graph.stream_linked(&chosen, 8321).unwrap(), None);
        entries.last_mut().unwrap()["info"]["input-node-id"] = Value::from(70);
        let graph = Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap();
        assert!(graph.stream_linked(&chosen, 9321).is_err());
        let mut graph = Graph::parse(GRAPH).unwrap();
        graph.endpoints.push(Endpoint { node: 75, serial: chosen.serial, ..chosen.clone() });
        assert!(graph.pick(Direction::Output, None).is_err());
    }

    #[test]
    fn w17_default_rebind_and_graph_identity_never_adopt_a_stranger() {
        let mut graph = Graph::parse(GRAPH).unwrap();
        let a = graph.pick(Direction::Output, None).unwrap().clone();
        let a_route = graph.route(&a).unwrap();
        let b = Endpoint {
            device: Device { id: "sink.other".into(), name: a.device.name.clone() },
            serial: 29, node: 19, direction: Direction::Output, layout: ChannelLayout::default(),
            endpoint_rate: RawRate::Unreported, endpoint_channels: RawChannels::Unreported,
            endpoint_encoding: RawEncoding::Unreported,
        };
        graph.endpoints.push(b.clone());
        graph.clients.push((31, 9001));
        graph.streams.push(GraphStream {
            node: 32, serial: 700, client: 31, direction: Direction::Output,
            format: StreamFormat::default(),
        });
        graph.links.push(GraphLink { from: 32, to: a.node, state: LinkState::Active, wire: (None, None, None) });
        let link = ActiveLink { pid: 9001, stream: (32, 700) };
        assert!(graph.check_output_link(&a, &a_route, true, link).is_ok());

        graph.default_output = Some(b.device.id.clone());
        assert!(graph.check_output_link(&a, &a_route, true, link).is_err());
        assert!(graph.check_output_link(&a, &a_route, false, link).is_ok());
        assert!(graph.check_output_link(&b, &graph.route(&b).unwrap(), true, link).is_err());
        graph.links[0].to = b.node;
        assert!(graph.check_output_link(&a, &a_route, false, link).is_err());
        let b_route = graph.route(&b).unwrap();
        assert!(graph.check_output_link(&b, &b_route, true, link).is_ok());
        graph.streams[0].serial += 1; // same node ID, not the same native stream
        assert!(graph.check_output_link(&b, &b_route, true, link).is_err());
        let link = ActiveLink { pid: 9001, stream: (32, 701) };
        graph.instance = Some(502);
        assert!(graph.check_output_link(&b, &b_route, true, link).is_err());
        graph.instance = Some(501);
        graph.endpoints.iter_mut().find(|p| p.node == b.node).unwrap().serial += 1;
        assert!(graph.check_output_link(&b, &b_route, true, link).is_err());
    }

    #[test]
    fn audio_pipewire_mode_arguments_are_directional_and_never_use_files() {
        let mic = client(Direction::Input, 22);
        let speaker = client(Direction::Output, 23);
        for (cmd, mode, other, target, channels, map) in [
            (mic, "--record", "--playback", "--target=22", "--channels=1", "--channel-map=mono"),
            (speaker, "--playback", "--record", "--target=23", "--channels=2", "--channel-map=FL,FR"),
        ] {
            let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(cmd.get_program(), "pw-cat");
            assert!(args.contains(&mode) && !args.contains(&other));
            for arg in [target, "--rate=48000", channels, "--format=s16", "--latency=20ms"] {
                assert!(args.contains(&arg), "{arg}");
            }
            assert_eq!(args.last(), Some(&"-"));
            let properties = "--properties={ node.dont-reconnect = true node.dont-fallback = true }";
            assert_eq!(args.iter().filter(|arg| **arg == "--raw").count(), 1);
            assert!(args.ends_with(&[properties, "--raw", "-"]));
            // Exact shared PCM contract in both directions: no file header,
            // alternate endpoint, format change, fallback or reconnect.
            assert_eq!(args.as_slice(), &[mode, target, "--rate=48000",
                channels, map, "--format=s16",
                "--latency=20ms", "--media-role=Communication", properties, "--raw", "-"]);
        }
    }

    // Only synthetic CLI-shaped JSON and in-memory byte slices are used here.
    // No server, pw-cat, worker thread, device or microphone is opened.
    fn rebind_fixture(direction: Direction, endpoint: u64, default: &str) -> Vec<Value> {
        use serde_json::json;
        let mut entries: Vec<Value> = serde_json::from_slice(GRAPH).unwrap();
        let (key, class, from, to) = match direction {
            Direction::Input => ("default.audio.source", "Stream/Input/Audio", endpoint, 32),
            Direction::Output => ("default.audio.sink", "Stream/Output/Audio", 32, endpoint),
        };
        for item in entries[1]["metadata"].as_array_mut().unwrap() {
            if item["key"].as_str() == Some(key) { item["value"] = json!({"name":default}); }
        }
        entries.extend([
            json!({"id":19,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{
                "media.class":"Audio/Sink","node.name":"sink.bt","node.description":"Headset","object.serial":29}}}),
            json!({"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":9001}}}),
            json!({"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{
                "media.class":class,"client.id":31,"object.serial":700}}}),
            json!({"id":33,"type":"PipeWire:Interface:Link","info":{"output-node-id":from,"input-node-id":to,
                "state":"active","output-port-id":51,"input-port-id":52,"props":{"object.serial":900}}}),
        ]);
        entries.iter_mut().find(|e| number(&e["id"]) == Some(13)).unwrap()["info"]["props"]["node.description"] =
            Value::from("Headset");
        entries
    }

    fn rebind_graph(entries: &[Value]) -> Graph {
        Graph::parse(&serde_json::to_vec(entries).unwrap()).unwrap()
    }

    fn rebind_pipe(graph: &Graph, direction: Direction, selected: Option<&str>) -> Running {
        let chosen = graph.pick(direction, selected).unwrap().clone();
        let route = graph.route(&chosen).unwrap();
        let signal = Arc::new(Signal::default());
        let stream = graph.stream_linked(&chosen, 9001).unwrap().unwrap();
        assert!(signal.check_wiring(graph, direction, stream.0, chosen.node).unwrap());
        assert!(signal.verify());
        Running { route, chosen, follows_default: selected.is_none(), link: Some(ActiveLink { pid: 9001, stream }),
            signal, supervisor: None }
    }

    #[test]
    fn w52_local_input_junction_retirement_seals_only_exact_capture_stream() {
        let graph = rebind_graph(&rebind_fixture(Direction::Input, 12, "mic.usb"));
        let old = rebind_pipe(&graph, Direction::Input, Some("mic.usb"));
        let fresh = rebind_pipe(&graph, Direction::Input, Some("mic.usb"));
        let handle = old.local_input_retirement().unwrap();
        assert!(old.output_retirement().is_none());
        let admitted = old.signal.admit_callback().unwrap();
        handle.retire();
        assert!(old.signal.admit_callback().is_none());
        assert!(!old.signal.verify());
        assert!(fresh.signal.live());
        drop(admitted);
        handle.retire();
        assert!(old.signal.admit_callback().is_none());
        assert!(fresh.signal.admit_callback().is_some());
        let output_graph = rebind_graph(&rebind_fixture(Direction::Output, 13, "sink.usb"));
        let output = rebind_pipe(&output_graph, Direction::Output, Some("sink.usb"));
        assert!(output.local_input_retirement().is_none());
    }

    #[test]
    fn w52_device_rebind_default_wired_bt_return_never_replays_old_stereo_suffix() {
        use serde_json::json;
        struct MoveDuringWrite<'a> { old: &'a Running, changed: &'a Graph, bytes: Vec<u8> }
        impl Write for MoveDuringWrite<'_> {
            fn write(&mut self, pcm: &[u8]) -> io::Result<usize> {
                assert!(self.bytes.is_empty());
                self.bytes.push(pcm[0]);
                assert!(self.old.check_live_graph(self.changed, self.old.link.unwrap()).is_err());
                Ok(1) // only this already-admitted byte may have reached the old pipe
            }
            fn flush(&mut self) -> io::Result<()> { panic!("retired route flushed") }
        }
        let wired = rebind_graph(&rebind_fixture(Direction::Output, 13, "sink.usb"));
        let bt = rebind_graph(&rebind_fixture(Direction::Output, 19, "sink.bt"));
        assert_eq!(wired.pick(Direction::Output, Some("sink.usb")).unwrap().device.name,
            bt.pick(Direction::Output, Some("sink.bt")).unwrap().device.name);
        let old = rebind_pipe(&wired, Direction::Output, None);
        let mut sink = MoveDuringWrite { old: &old, changed: &bt, bytes: vec![] };
        let mut pull: Pull = Box::new(|pcm| pcm.fill(0.75));
        let mut bytes = [0; PLAYBACK_BYTES]; let mut frame = [0.0; FRAME];
        assert!(!playback_one_frame(&mut sink, &mut pull, &old.signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(sink.bytes.len(), 1);
        assert!(old.failure().is_some() && old.route().is_none() && !old.signal.verify());

        // A still-explicit USB selection does not follow a metadata change if
        // its actual client links remain on USB; it cannot follow a link to BT.
        let pinned = rebind_pipe(&wired, Direction::Output, Some("sink.usb"));
        let metadata_only = rebind_graph(&rebind_fixture(Direction::Output, 13, "sink.bt"));
        pinned.check_live_graph(&metadata_only, pinned.link.unwrap()).unwrap();
        assert!(pinned.check_live_graph(&bt, pinned.link.unwrap()).is_err());

        let mut removed = rebind_fixture(Direction::Output, 19, "sink.bt");
        removed.retain(|e| number(&e["id"]) != Some(13));
        assert!(rebind_graph(&removed).pick(Direction::Output, Some("sink.usb")).is_err());
        let fresh_bt = rebind_pipe(&bt, Direction::Output, Some("sink.bt"));
        let again_wired = rebind_pipe(&wired, Direction::Output, Some("sink.usb"));
        assert_ne!(old.route.serial, fresh_bt.route.serial);
        let mut silent: Pull = Box::new(|_| {});
        let mut played = Vec::new();
        assert!(playback_one_frame(&mut played, &mut silent, &again_wired.signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(played, vec![0; PLAYBACK_BYTES]);
        assert!(!old.signal.verify());

        let mut same = rebind_fixture(Direction::Output, 13, "sink.usb");
        same.push(json!({"id":55,"type":"PipeWire:Interface:Node","info":{"props":{
            "media.class":"Audio/Sink","node.name":"sink.usb","object.serial":0}}}));
        let ambiguous = rebind_graph(&same);
        assert!(ambiguous.pick(Direction::Output, None).is_err());
        assert!(ambiguous.pick(Direction::Output, Some("sink.usb")).is_err());
        assert!(ambiguous.pick(Direction::Output, Some("sink.bt")).is_ok());
    }

    #[test]
    fn w52_output_hotswap_graph_same_label_and_same_name_recreation_are_distinct(){
        use serde_json::json;
        let wired=rebind_graph(&rebind_fixture(Direction::Output,13,"sink.usb"));
        let old=wired.pick(Direction::Output,Some("sink.usb")).unwrap().clone();
        let route=wired.route(&old).unwrap();
        let mut missing=rebind_fixture(Direction::Output,19,"sink.bt");
        missing.retain(|node|number(&node["id"])!=Some(13));
        let missing=rebind_graph(&missing);
        assert!(missing.pick(Direction::Output,Some("sink.usb")).is_err());
        assert_eq!(missing.pick(Direction::Output,None).unwrap().device.id,"sink.bt");
        // Recreated node keeps the canonical name but not its previous
        // serial or displayed title; no old stream can use that witness.
        let mut recreated=rebind_fixture(Direction::Output,19,"sink.bt");
        let replacement=recreated.iter_mut().find(|node|number(&node["id"])==Some(13)).unwrap();
        replacement["info"]["props"]["object.serial"]=json!(230);
        replacement["info"]["props"]["node.description"]=json!("New headset description");
        let graph=rebind_graph(&recreated);
        let new=graph.pick(Direction::Output,Some("sink.usb")).unwrap();
        assert_eq!(new.device.id,old.device.id);
        assert_ne!(graph.route(new).unwrap(),route);
        assert!(graph.check_route(&old,&route,false).is_err());
        assert!(graph.list(Direction::Output).iter().any(|dev|
            dev.id=="sink.usb"&&dev.name=="New headset description"));
        assert_eq!(graph.pick(Direction::Output,None).unwrap().device.id,"sink.bt");
    }

    #[test]
    fn w52_device_rebind_capture_port_or_map_loss_cuts_odd_old_read_before_delivery() {
        use serde_json::json;
        struct MoveDuringRead<'a> { old: &'a Running, changed: &'a Graph, calls: usize }
        impl Read for MoveDuringRead<'_> {
            fn read(&mut self, pcm: &mut [u8]) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == 1 { pcm[0] = 0x11; return Ok(1); }
                assert_eq!(self.calls, 2);
                assert!(self.old.check_live_graph(self.changed, self.old.link.unwrap()).is_err());
                pcm.fill(0x22);
                Ok(pcm.len())
            }
        }
        let mut base = rebind_fixture(Direction::Input, 12, "mic.usb");
        let mic = base.iter().position(|e| number(&e["id"]) == Some(12)).unwrap();
        let wire = base.len() - 1;
        base[mic]["info"]["props"]["audio.position"] = json!("[ FL, FR ]");
        base[mic]["info"]["params"]["Format"] = json!([{"mediaType":"audio","mediaSubtype":"raw","position":["FL","FR"]}]);
        let initial = rebind_graph(&base);
        for scenario in 0..7 {
            let old = rebind_pipe(&initial, Direction::Input, Some("mic.usb"));
            let mut altered = base.clone();
            altered[mic]["info"]["props"]["audio.position"] = json!(["FL","FR"]);
            old.check_live_graph(&rebind_graph(&altered), old.link.unwrap()).unwrap();
            match scenario {
                0 => altered[wire]["info"]["input-port-id"] = json!(53),
                1 => altered[mic]["info"]["props"]["audio.position"] = Value::Null,
                2 => altered[mic]["info"]["props"]["audio.position"] = json!(["FR","FL"]),
                3 => altered[mic]["info"]["props"]["object.serial"] = json!(222),
                4 => altered[mic]["info"]["state"] = json!("suspended"),
                5 => altered[mic]["info"]["params"]["Format"][0]["position"] = json!(["FR","FL"]),
                _ => altered[mic]["info"]["params"]["Format"] = json!([]),
            }
            let changed = rebind_graph(&altered);
            let mut reader = MoveDuringRead { old: &old, changed: &changed, calls: 0 };
            let mut denied: OnFrame = Box::new(|_| panic!("old microphone PCM delivered"));
            let mut bytes = [0; FRAME_BYTES]; let mut frame = [0.0; FRAME];
            assert!(!capture_one_frame(&mut reader, &mut denied, &old.signal, &mut bytes, &mut frame, || false).unwrap());
            assert_eq!(reader.calls, 2);
            assert!(old.route().is_none() && !old.signal.verify());
            if scenario == 3 {
                // Returning node.name with a new serial is not the old pin.
                assert_ne!(old.route, changed.route(changed.pick(Direction::Input, Some("mic.usb")).unwrap()).unwrap());
            }
            let fresh = rebind_pipe(&initial, Direction::Input, Some("mic.usb"));
            let frames = Arc::new(AtomicU64::new(0)); let count = frames.clone();
            let mut authorized: OnFrame = Box::new(move |pcm| {
                assert!(pcm.iter().all(|v| *v == f32::from(0x4242_i16) / 32768.0));
                count.fetch_add(1, Ordering::Relaxed);
            });
            assert!(capture_one_frame(&mut Cursor::new([0x42; FRAME_BYTES]), &mut authorized, &fresh.signal,
                &mut bytes, &mut frame, || false).unwrap());
            assert_eq!(frames.load(Ordering::Relaxed), 1);
            assert!(!old.signal.verify());
        }
    }


    #[test]
    fn m44r_source_format_loss_cannot_join_capture_across_default_or_explicit_routes() {
        use serde_json::json;
        let mut entries = rebind_fixture(Direction::Input, 12, "mic.usb");
        let mic = entries.iter().position(|e| number(&e["id"]) == Some(12)).unwrap();
        let stream = entries.iter().position(|e| number(&e["id"]) == Some(32)).unwrap();
        // A source need not advertise a position map. Its negotiated channel
        // count can change without changing its links, serial, or node name.
        let raw = json!({"mediaType":"audio","mediaSubtype":"raw","channels":2,"rate":48000});
        entries[mic]["info"]["params"]["Format"] = json!([raw]);
        entries[stream]["info"]["params"]["Format"] = json!([
            {"mediaType":"audio","mediaSubtype":"raw","channels":1,"position":["MONO"],"rate":48000}
        ]);
        let initial = rebind_graph(&entries);
        for selection in [None, Some("mic.usb")] {
            for case in 0..5 {
                let old = rebind_pipe(&initial, Direction::Input, selection);
                let mut rows = entries.clone();
                // Reordering inventory or changing capabilities is not a
                // renegotiation and must not revoke a current grant.
                rows[mic]["info"]["params"]["EnumFormat"] = json!([{"channels":8}]);
                let mut same = rows.clone();
                same.reverse();
                old.check_live_graph(&rebind_graph(&same), old.link.unwrap()).unwrap();
                match case {
                    0 => rows[mic]["info"]["params"]["Format"][0]["channels"] = json!(1),
                    1 => rows[mic]["info"]["params"]["Format"] = json!([]),
                    2 => rows[stream]["info"]["params"]["Format"][0]["position"] = json!(["FC"]),
                    3 => rows[stream]["info"]["params"]["Format"][0]["channels"] = json!(2),
                    _ => rows[mic]["info"]["params"]["Format"][0]["rate"] = json!(16000),
                }
                let changed = rebind_graph(&rows);
                let mut calls = 0;
                let mut reader = std::io::Read::chain(Cursor::new([0x11; 1]), Cursor::new([0x22; FRAME_BYTES]));
                let mut callback: OnFrame = Box::new(|_| panic!("retired microphone data delivered"));
                let mut bytes = [0; FRAME_BYTES];
                let mut pcm = [0.0; FRAME];
                let keep = capture_one_frame(&mut reader, &mut callback, &old.signal, &mut bytes, &mut pcm, || {
                    calls += 1;
                    if calls == 2 { // after the odd first byte, before another read
                        assert!(old.check_live_graph(&changed, old.link.unwrap()).is_err(), "case {case}, {selection:?}");
                    }
                    false
                }).unwrap();
                assert!(!keep);
                assert_eq!(old.signal.pulse.load(Ordering::Relaxed), 0);
                assert!(old.failure().is_some() && old.route().is_none());
                // An out-of-order old graph cannot revive the retired pipe.
                let _ = old.check_live_graph(&initial, old.link.unwrap());
                assert!(!old.signal.verify());
            }
        }
        // A contradictory graph cannot grant a new capture in the first place.
        entries[stream]["info"]["params"]["Format"][0]["channels"] = json!(2);
        let pending = Signal::default();
        assert!(!pending.check_wiring(&rebind_graph(&entries), Direction::Input, 32, 12).unwrap());
        assert!(!pending.live());
    }

    #[test]
    fn m44r_default_source_restore_does_not_revive_closed_or_muted_capture() {
        use serde_json::json;
        let entries = rebind_fixture(Direction::Input, 12, "mic.usb");
        let initial = rebind_graph(&entries);
        let follows = rebind_pipe(&initial, Direction::Input, None);
        let pinned = rebind_pipe(&initial, Direction::Input, Some("mic.usb"));
        let mut rows = entries.clone();
        let defaults = rows.iter_mut().find(|e| e["type"] == "PipeWire:Interface:Metadata").unwrap();
        defaults["metadata"][0]["value"] = json!({"name":"mic.builtin"});
        let changed = rebind_graph(&rows);
        assert!(follows.check_live_graph(&changed, follows.link.unwrap()).is_err());
        pinned.check_live_graph(&changed, pinned.link.unwrap()).unwrap();
        assert_eq!(pinned.route().unwrap().id, "mic.usb");
        // The owner revokes this exact activation. Graph proof is never an
        // unmute or a new grant, even if the original default has returned.
        pinned.local_input_retirement().unwrap().retire();
        let mut denied: OnFrame = Box::new(|_| panic!("closed capture callback"));
        let mut bytes = [0; FRAME_BYTES];
        let mut pcm = [0.0; FRAME];
        for old in [&follows, &pinned] {
            let _ = old.check_live_graph(&initial, old.link.unwrap());
            assert!(old.route().is_none() && !old.signal.verify());
            assert!(!capture_one_frame(&mut Cursor::new([0x55; FRAME_BYTES]), &mut denied, &old.signal,
                &mut bytes, &mut pcm, || false).unwrap());
            assert_eq!(old.signal.pulse.load(Ordering::Relaxed), 0);
        }
        // The separately reopened capture needs its own route witness.
        // Discard pre-proof PCM and deliver only the fresh complete frame.
        let fresh = Signal::default();
        assert!(capture_one_frame(&mut Cursor::new([0x55; FRAME_BYTES]), &mut denied, &fresh,
            &mut bytes, &mut pcm, || false).unwrap());
        let chosen = initial.pick(Direction::Input, None).unwrap();
        let (node, _) = initial.stream_linked(chosen, 9001).unwrap().unwrap();
        assert!(fresh.check_wiring(&initial, Direction::Input, node, chosen.node).unwrap() && fresh.verify());
        let mut authorized: OnFrame = Box::new(|frame| {
            assert!(frame.iter().all(|&s| s == f32::from(0x2323_i16) / 32768.0));
        });
        assert!(capture_one_frame(&mut Cursor::new([0x23; FRAME_BYTES]), &mut authorized, &fresh,
            &mut bytes, &mut pcm, || false).unwrap());
        assert_eq!(fresh.pulse.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w52_m25g_negotiated_sink_rate_fences_old_output_and_reprimes_only_a_new_session() {
        use serde_json::json;
        let mut entries = rebind_fixture(Direction::Output, 13, "sink.usb");
        let sink = entries.iter().position(|e| number(&e["id"]) == Some(13)).unwrap();
        let raw = json!({"mediaType":"audio", "mediaSubtype":"raw", "position":["FL","FR"]});
        entries[sink]["info"]["params"]["Format"] = json!([raw]);
        let old = rebind_pipe(&rebind_graph(&entries), Direction::Output, Some("sink.usb"));
        // The old map-and-link proof still works without a reported rate.
        // A later exact rate pins this same generation, not its capability list.
        entries[sink]["info"]["params"]["Format"][0]["rate"] = json!(48000);
        old.check_live_graph(&rebind_graph(&entries), old.link.unwrap()).unwrap();
        entries[sink]["info"]["params"]["EnumFormat"] = json!([{"rate":96000}]);
        entries[sink]["info"]["params"]["Format"][0]["rate"] = json!("48000");
        old.check_live_graph(&rebind_graph(&entries), old.link.unwrap()).unwrap();
        for replacement in [json!(44100), Value::Null, json!(0), json!(4294967296_u64), json!({"min":44100, "max":48000})] {
            let mut bad = entries.clone();
            bad[sink]["info"]["params"]["Format"][0]["rate"] = replacement;
            let prior = rebind_pipe(&rebind_graph(&entries), Direction::Output, Some("sink.usb"));
            assert!(prior.check_live_graph(&rebind_graph(&bad), prior.link.unwrap()).is_err());
            assert!(!prior.signal.verify());
        }
        let mut ambiguous = entries.clone();
        let mut second = raw.clone();
        second["rate"] = json!(44100);
        ambiguous[sink]["info"]["params"]["Format"].as_array_mut().unwrap().push(second);
        let undecided = Signal::default();
        assert!(!undecided.check_wiring(&rebind_graph(&ambiguous), Direction::Output, 32, 13).unwrap());
        assert!(!undecided.live());
        entries[sink]["info"]["params"]["Format"][0]["rate"] = json!(44100);
        let changed = rebind_graph(&entries);
        // Simulate the graph update between short writes; only the already
        // admitted odd prefix is irreversible. No old suffix or retry.
        struct Cut<'a>(&'a Running, &'a Graph, usize);
        impl Write for Cut<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert_eq!(self.2, 0);
                assert!(!bytes.is_empty());
                self.2 += 1;
                assert!(self.0.check_live_graph(self.1, self.0.link.unwrap()).is_err());
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("no old flush") }
        }
        let mut output = Cut(&old, &changed, 0);
        let mut mix: Pull = Box::new(|pcm| pcm.fill(0.25));
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        assert!(!playback_one_frame(&mut output, &mut mix, &old.signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(output.2, 1);
        assert!(!old.signal.verify());

        let fresh = Signal::default();
        let mut new_mix: Pull = Box::new(|pcm| pcm.fill(-0.5));
        let mut written = Vec::new();
        assert!(playback_one_frame(&mut written, &mut new_mix, &fresh, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(written, vec![0; PLAYBACK_BYTES]);
        assert_eq!(fresh.pulse.load(Ordering::Relaxed), 0);
        assert!(fresh.check_wiring(&changed, Direction::Output, 32, 13).unwrap() && fresh.verify());
        assert!(playback_one_frame(&mut written, &mut new_mix, &fresh, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(written.len(), 2 * PLAYBACK_BYTES);
        assert!(written[PLAYBACK_BYTES..].chunks_exact(2).all(|s| s == (-16384_i16).to_ne_bytes().as_slice()));
        assert!(!old.signal.verify());
    }

    #[test]
    fn w52_device_rebind_mapless_route_waits_for_identifiable_active_wiring() {
        use serde_json::json;
        for (direction, node, id) in [(Direction::Input,12,"mic.usb"),(Direction::Output,13,"sink.usb")] {
            let mut entries = rebind_fixture(direction, node, id);
            let wire = entries.len()-1;
            entries[wire]["info"]["output-port-id"] = Value::Null;
            entries[wire]["info"]["input-port-id"] = Value::Null;
            entries[wire]["info"]["props"]["object.serial"] = Value::Null;
            let state = Signal::default();
            let incomplete = rebind_graph(&entries);
            assert_eq!(incomplete.stream_linked(incomplete.pick(direction, Some(id)).unwrap(),9001).unwrap(),Some((32,700)));
            assert!(!state.check_wiring(&incomplete,direction,32,node).unwrap());
            assert!(!state.live());
            entries[wire]["info"]["props"]["object.serial"] = json!(901);
            let device = entries.iter().position(|e| number(&e["id"]) == Some(node)).unwrap();
            let mut unproved = entries.clone();
            unproved[device]["info"]["state"] = json!("suspended");
            let suspended = rebind_graph(&unproved);
            assert_eq!(suspended.stream_linked(suspended.pick(direction, Some(id)).unwrap(),9001).unwrap(),None);
            unproved[device]["info"]["state"] = json!("running");
            unproved[device]["info"]["params"]["Format"] = json!([
                {"mediaType":"audio","mediaSubtype":"raw","position":["FL","FR"]},
                {"mediaType":"audio","mediaSubtype":"raw","position":["MONO"]}]);
            assert!(!state.check_wiring(&rebind_graph(&unproved),direction,32,node).unwrap());
            let proved = rebind_graph(&entries);
            assert!(state.check_wiring(&proved,direction,32,node).unwrap());
            assert!(state.verify());
            assert!(state.check_wiring(&incomplete,direction,32,node).is_err());
            assert!(!state.verify());
        }
    }

    #[test]
    fn w52_playout_stereo_small_oversleeps_do_not_accumulate_or_burst_after_a_stall() {
        let start = Instant::now();
        let mut clock = PlayoutClock::default();
        let mut due = clock.next_tick(start);
        for index in 1..100 {
            assert_eq!(due, start + PERIOD * index);
            due = clock.next_tick(due + Duration::from_micros(750));
        }
        let near_miss = due + PERIOD - Duration::from_micros(1);
        let bounded = clock.next_tick(near_miss);
        assert!(bounded - near_miss >= PERIOD - PERIOD / 8);
        let stalled = bounded + PERIOD * 4;
        assert_eq!(clock.next_tick(stalled), stalled + PERIOD);
        let mut replacement = PlayoutClock::default();
        assert_eq!(replacement.next_tick(start), start + PERIOD);
    }

    #[test]
    fn w52_playout_stereo_rewire_seals_old_pipe_even_on_same_nodes() {
        use serde_json::json;
        let make_link = |source: u64, target: u64, serial: u64| json!({
            "type":"PipeWire:Interface:Link","info":{
                "state":"active","output-node-id":32,"input-node-id":13,
                "output-port-id":source,"input-port-id":target,"props":{"object.serial":serial}
            }
        });
        let graph = |entries: Vec<Value>| {
            Graph::parse(&serde_json::to_vec(&entries).unwrap()).unwrap()
        };
        let left = make_link(101, 201, 900);
        let right = make_link(102, 202, 901);
        let initial = graph(vec![left.clone(), right.clone()]);
        for changed in [
            graph(vec![left.clone()]), // partial renegotiation
            graph(vec![make_link(101, 202, 900), make_link(102, 201, 901)]), // same ports, crossed pairs
            graph(vec![left.clone(), make_link(102, 202, 999)]), // same ports, replacement wire
        ] {
            let old = Signal::default();
            assert!(old.check_wiring(&initial, Direction::Output, 32, 13).unwrap());
            assert!(old.verify());
            assert!(old.check_wiring(&graph(vec![right.clone(), left.clone()]), Direction::Output, 32, 13).unwrap());
            assert!(old.live());
            assert!(old.check_wiring(&changed, Direction::Output, 32, 13).is_err());
            assert!(old.stopping() && old.admit_callback().is_none());
            let replacement = Signal::default();
            assert!(replacement.check_wiring(&changed, Direction::Output, 32, 13).unwrap());
            assert!(replacement.verify());
            old.discard_playback_pcm();
            assert!(replacement.live());
        }
    }

    // Exercise the actual output transport with distinguishable synthetic
    // channels. An odd byte ceiling bisects both samples and channel pairs.
    #[test]
    fn w52_playout_stereo_odd_writes_keep_both_lanes_and_never_rewind() {
        struct FixedSink<'a> { from: &'a [u8], to: &'a mut [u8], used: usize, limit: usize }
        impl Write for FixedSink<'_> {
            fn write(&mut self, src: &[u8]) -> io::Result<usize> {
                // Every submission borrows the remaining part of the same
                // frame; no per-chunk staging, allocation, or repeated prefix.
                assert_eq!(src.as_ptr(), self.from[self.used..].as_ptr());
                let n = src.len().min(self.limit);
                self.to[self.used..self.used + n].copy_from_slice(&src[..n]);
                self.used += n;
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("no PCM flush") }
        }
        let mut raw = [0; PLAYBACK_BYTES];
        for (index, value) in [(0, 1234i16), (3, -2345), (FRAME * 2 - 1, 8191)] {
            raw[index * 2..index * 2 + 2].copy_from_slice(&value.to_ne_bytes());
        }
        let signal = Signal::default();
        assert!(signal.verify());
        for limit in [1, 3, 5, 17, 257] {
            let mut received = [0xaa; PLAYBACK_BYTES];
            let mut sink = FixedSink { from: &raw, to: &mut received, used: 0, limit };
            assert!(write_playback_frame(&mut sink, &raw, &signal).unwrap());
            assert_eq!(sink.used, PLAYBACK_BYTES);
            assert_eq!(received, raw);
        }
    }

    #[test]
    fn w52_playout_stereo_one_mono_pull_per_period_and_silent_underrun() {
        let signal = Signal::default();
        assert!(signal.verify());
        let mut calls = 0;
        let mut pull: Pull = Box::new(move |out| {
            calls += 1;
            assert_eq!(out.len(), FRAME);
            assert!(out.iter().all(|&s| s == 0.0));
            match calls {
                1 => { out[0] = 0.5; out[FRAME - 1] = -0.25; }
                2 => (), // no admitted samples: never replay the previous block
                _ => panic!("more than one pull per period"),
            }
        });
        let mut scratch = [0xcc; PLAYBACK_BYTES];
        let mut mono = [1.0; FRAME];
        let mut received = [0xff; PLAYBACK_BYTES];
        for block in 0..2 {
            let mut sink = Cursor::new(&mut received[..]);
            assert!(playback_one_frame(&mut sink, &mut pull, &signal,
                &mut scratch, &mut mono, || false).unwrap());
            assert_eq!(sink.position(), PLAYBACK_BYTES as u64);
            for (i, pair) in received.chunks_exact(4).enumerate() {
                let expected: i16 = match (block, i) {
                    (0, 0) => 16384,
                    (0, last) if last == FRAME - 1 => -8192,
                    _ => 0,
                };
                assert_eq!(pair[..2], expected.to_ne_bytes());
                assert_eq!(pair[2..], expected.to_ne_bytes());
            }
        }
    }

    struct Short<R>(R);

    impl<R: Read> Read for Short<R> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = out.len().min(7);
            self.0.read(&mut out[..n])
        }
    }

    #[test]
    fn audio_pipewire_full_frames_only_and_capture_cancels_without_replay() {
        let mut bytes = vec![0; FRAME_BYTES + 9];
        bytes[..2].copy_from_slice(&i16::MIN.to_ne_bytes());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let samples = seen.clone();
        let signal = Signal::default();
        signal.verified.store(true, Ordering::Release);
        let result = capture(Short(Cursor::new(bytes)), Box::new(move |s| {
            samples.lock().unwrap().push((s.len(), s[0], s[1]));
        }), &signal);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(*seen.lock().unwrap(), [(960, -1.0, 0.0)]);
        signal.stop.store(true, Ordering::Release);
        capture(Cursor::new([0; FRAME_BYTES]), Box::new(|_| panic!("capture after revoke")), &signal).unwrap();
    }

    #[test]
    fn w52_voice_capture_continuous_odd_chunks_keep_exact_frame_boundaries() {
        // PipeWire's raw stream is already 48 kHz mono S16. Exercise the
        // actual read/assembly path with odd seven-byte chunks, not a new
        // resampler or a real microphone. Distinct pulses at every frame's
        // first/last sample expose a dropped, repeated or shifted sample.
        let mut expected = Vec::new();
        let mut source = Vec::new();
        for f in 0..3 {
            let mut pcm = [0i16; FRAME];
            pcm[0] = (f as i16 + 1) * 1024;
            pcm[FRAME - 1] = -(f as i16 + 1) * 2048;
            for sample in pcm {
                source.extend_from_slice(&sample.to_ne_bytes());
            }
            expected.push(pcm.map(|v| f32::from(v) / 32768.0).to_vec());
        }
        source.extend_from_slice(&[0x33; 9]); // odd incomplete fourth frame
        let mut input = Short(Cursor::new(source));
        let old = Signal::default();
        assert!(old.verify());
        let received = Arc::new(Mutex::new(Vec::<Vec<f32>>::new()));
        let delivered = received.clone();
        let mut callback: OnFrame = Box::new(move |frame| delivered.lock().unwrap().push(frame.to_vec()));
        let mut bytes = [0; FRAME_BYTES];
        let mut pcm = [0.0; FRAME];
        for i in 0..3 {
            assert!(capture_one_frame(&mut input, &mut callback, &old, &mut bytes, &mut pcm, || false).unwrap());
            assert_eq!(input.0.position(), ((i + 1) * FRAME_BYTES) as u64);
            assert_eq!(*received.lock().unwrap(), expected[..=i]);
        }
        let err = capture_one_frame(&mut input, &mut callback, &old, &mut bytes, &mut pcm, || false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(*received.lock().unwrap(), expected);
        assert_eq!(old.pulse.load(Ordering::Relaxed), 3);
        finish_io(&old, Direction::Input, Err(err));
        assert!(old.stopping() && old.admit_callback().is_none());

        let mut next_pcm = [0i16; FRAME];
        next_pcm[0] = i16::MIN;
        next_pcm[FRAME - 1] = i16::MAX;
        let mut next_bytes = Vec::new();
        for sample in next_pcm {
            next_bytes.extend_from_slice(&sample.to_ne_bytes());
        }
        let mut next_input = Short(Cursor::new(next_bytes));
        assert!(!capture_one_frame(&mut next_input, &mut callback, &old, &mut bytes, &mut pcm, || false).unwrap());
        assert_eq!(next_input.0.position(), 0);
        let fresh = Signal::default();
        assert!(fresh.verify());
        // Deliberately reuse the scratch storage: neither partial old bytes
        // nor old callback authority can splice into this fresh frame.
        assert!(capture_one_frame(&mut next_input, &mut callback, &fresh, &mut bytes, &mut pcm, || false).unwrap());
        expected.push(next_pcm.map(|v| f32::from(v) / 32768.0).to_vec());
        assert_eq!(*received.lock().unwrap(), expected);
        assert_eq!(fresh.pulse.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w36_capture_discards_frame_started_before_route_proof() {
        // Synthetic ring only. Flip verification after the first half-frame.
        struct Ring<'a> { signal: &'a Signal, halves: u8 }
        impl Read for Ring<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                if self.halves == 4 { return Ok(0); }
                let n = dst.len().min(FRAME_BYTES / 2);
                dst[..n].fill(if self.halves < 2 { 0x21 } else { 0x42 });
                self.halves += 1;
                if self.halves == 1 { self.signal.verified.store(true, Ordering::Release); }
                Ok(n)
            }
        }
        let signal = Signal::default();
        let count = Arc::new(AtomicU64::new(0));
        let seen = count.clone();
        let err = capture(Ring { signal: &signal, halves: 0 }, Box::new(move |frame| {
            assert!(frame.iter().all(|s| *s == f32::from(0x4242_i16) / 32768.0));
            seen.fetch_add(1, Ordering::Relaxed);
        }), &signal).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w36_capture_rechecks_default_removed_or_replaced_stream_before_handoff() {
        let mut graph = Graph::parse(GRAPH).unwrap();
        let mic = graph.pick(Direction::Input, None).unwrap().clone();
        let pin = graph.route(&mic).unwrap();
        let link = ActiveLink { pid: 9001, stream: (32, 700) };
        graph.clients.push((31, 9001));
        graph.streams.push(GraphStream {
            node: 32, serial: 700, client: 31, direction: Direction::Input,
            format: StreamFormat::default(),
        });
        graph.links.push(GraphLink { from: mic.node, to: 32, state: LinkState::Active, wire: (None, None, None) });
        assert!(graph.check_input_link(&mic, &pin, true, link).is_ok());
        graph.default_input = Some("mic.builtin".into());
        assert!(graph.check_input_link(&mic, &pin, true, link).is_err());
        assert!(graph.check_input_link(&mic, &pin, false, link).is_ok());
        graph.streams[0].serial += 1;
        assert!(graph.check_input_link(&mic, &pin, false, link).is_err());
        graph.streams[0].serial -= 1;
        graph.instance = Some(502);
        assert!(graph.check_input_link(&mic, &pin, false, link).is_err());
        graph.instance = Some(501);
        graph.endpoints.retain(|e| e.node != mic.node);
        assert!(graph.check_input_link(&mic, &pin, false, link).is_err());
    }

    fn synthetic_output(signal: Arc<Signal>, supervisor: Option<JoinHandle<()>>) -> Running {
        let graph = Graph::parse(GRAPH).unwrap();
        let chosen = graph.pick(Direction::Output, None).unwrap().clone();
        let route = graph.route(&chosen).unwrap();
        Running { route, chosen, follows_default: true, link: None, signal, supervisor }
    }

    #[test]
    fn w37_pipewire_runtime_graph_distinguishes_pending_loss_and_explicit_error() {
        for direction in [Direction::Input, Direction::Output] {
            let parsed = Graph::parse(GRAPH).unwrap();
            let chosen = parsed.pick(direction, None).unwrap().clone();
            let route = parsed.route(&chosen).unwrap();
            let (from, to, class) = match direction {
                Direction::Input => (chosen.node, 32, "Stream/Input/Audio"),
                Direction::Output => (32, chosen.node, "Stream/Output/Audio"),
            };
            let mut entries: Vec<Value> = serde_json::from_slice(GRAPH).unwrap();
            let stream_index = entries.len() + 1;
            entries.extend([
                serde_json::json!({"id":31,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":9001}}}),
                serde_json::json!({"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"media.class":class,"client.id":31,"object.serial":700}}}),
                serde_json::json!({"id":33,"type":"PipeWire:Interface:Link","info":{"output-node-id":from,"input-node-id":to,"state":"active"}}),
                serde_json::json!({"id":34,"type":"PipeWire:Interface:Link","info":{"output-node-id":from,"input-node-id":to,"state":"paused"}}),
            ]);
            let inspect = |entries: &[Value], previous| {
                let graph = Graph::parse(&serde_json::to_vec(entries).unwrap()).unwrap();
                let observed = graph.check_route(&chosen, &route, true)
                    .and_then(|()| graph.stream_linked(&chosen, 9001));
                observe_link(direction, previous, observed)
            };

            assert_eq!(inspect(&entries, None).unwrap(), None);
            entries.last_mut().unwrap()["info"]["state"] = Value::from("active");
            let linked = inspect(&entries, None).unwrap();
            assert_eq!(linked, Some((32, 700)));
            assert_eq!(inspect(&entries, linked).unwrap(), None);

            entries.last_mut().unwrap()["info"]["state"] = Value::from("paused");
            assert!(inspect(&entries, linked).unwrap_err().contains("lost its active route"));
            entries.last_mut().unwrap()["info"]["state"] = Value::from("error");
            assert!(inspect(&entries, linked).unwrap_err().contains("link reported an error"));
            entries.last_mut().unwrap()["info"]["state"] = Value::from("active");
            entries[stream_index]["info"]["state"] = Value::from("error");
            assert!(inspect(&entries, linked).unwrap_err().contains("stream node reported an error"));
            entries[stream_index]["info"]["state"] = Value::from("running");
            entries[stream_index]["info"]["props"]["object.serial"] = Value::from(701);
            assert!(inspect(&entries, linked).unwrap_err().contains("stream was replaced"));

            let device = entries.iter_mut().find(|entry| number(&entry["id"]) == Some(chosen.node)).unwrap();
            device["info"]["state"] = Value::from("error");
            assert!(inspect(&entries, linked).unwrap_err().contains("device node reported an error"));
        }
    }

    #[test]
    fn w37_pipewire_capture_fault_drops_partial_pcm_and_old_capture_proof() {
        struct FaultDuringRead<'a> {
            signal: &'a Signal,
            reads: u8,
        }
        impl Read for FaultDuringRead<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                match self.reads {
                    1 => {
                        out.fill(0x11);
                        Ok(out.len())
                    }
                    2 => {
                        let half = out.len() / 2;
                        out[..half].fill(0x55);
                        Ok(half)
                    }
                    3 => {
                        finish_io(self.signal, Direction::Input, Err(io::Error::from(io::ErrorKind::BrokenPipe)));
                        out.fill(0x55);
                        Ok(out.len())
                    }
                    _ => panic!("retired capture must not read again"),
                }
            }
        }
        let graph = Graph::parse(GRAPH).unwrap();
        let chosen = graph.pick(Direction::Input, None).unwrap().clone();
        let route = graph.route(&chosen).unwrap();
        let signal = Arc::new(Signal::default());
        signal.verified.store(true, Ordering::Release);
        let old = Running { route: route.clone(), chosen, follows_default: true, link: None, signal: signal.clone(), supervisor: None };
        assert_eq!(old.route(), Some(route));
        let frames = Arc::new(AtomicU64::new(0));
        let seen = frames.clone();
        capture(FaultDuringRead { signal: &signal, reads: 0 }, Box::new(move |frame| {
            assert!(frame.iter().all(|s| *s == f32::from(0x1111_i16) / 32768.0));
            seen.fetch_add(1, Ordering::Relaxed);
        }), &signal).unwrap();
        assert_eq!(frames.load(Ordering::Relaxed), 1);
        assert!(old.failure().unwrap().contains("microphone stopped"));
        // Model a successful graph probe already in flight when the pipe died.
        signal.verified.store(true, Ordering::Release);
        assert!(old.route().is_none());
        assert!(signal.admit_media().is_none());
    }

    #[test]
    fn w37_pipewire_playback_fault_stops_partial_write_and_cancel_stays_silent() {
        struct BrokenAfterPrefix<'a> {
            signal: &'a Signal,
            bytes: usize,
        }
        impl Write for BrokenAfterPrefix<'_> {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                assert_eq!(self.bytes, 0);
                self.bytes = 11;
                finish_io(self.signal, Direction::Output, Err(io::Error::from(io::ErrorKind::BrokenPipe)));
                Ok(self.bytes)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("do not flush retired playback") }
        }
        let signal = Arc::new(Signal::default());
        signal.verified.store(true, Ordering::Release);
        let old = synthetic_output(signal.clone(), None);
        let bytes = [0x33; PLAYBACK_BYTES];
        let mut sink = BrokenAfterPrefix { signal: &signal, bytes: 0 };
        assert!(!write_playback_frame(&mut sink, &bytes, &signal).unwrap());
        assert!(!write_playback_frame(&mut sink, &bytes, &signal).unwrap());
        assert_eq!(sink.bytes, 11); // already admitted; the old suffix was dropped
        assert!(old.route().is_none());
        assert!(old.failure().unwrap().contains("speakers stopped"));

        let replacement = Arc::new(Signal::default());
        replacement.verified.store(true, Ordering::Release);
        let new = synthetic_output(replacement.clone(), None);
        drop(old);
        assert!(new.route().is_some());
        let mut next = Vec::new();
        assert!(write_playback_frame(&mut next, &[0; PLAYBACK_BYTES], &replacement).unwrap());
        assert_eq!(next.as_slice(), &[0; PLAYBACK_BYTES]);
        new.retire_output();
        finish_io(&replacement, Direction::Output, Err(io::Error::from(io::ErrorKind::BrokenPipe)));
        assert!(new.route().is_none());
        assert_eq!(new.failure(), None);
    }

    #[test]
    fn w37_pipewire_readiness_needs_post_proof_playback_frame() {
        struct ProvingSink<'a> {
            signal: &'a Signal,
            bytes: Vec<u8>,
            frames: usize,
        }

        impl Write for ProvingSink<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert_eq!(bytes.len(), PLAYBACK_BYTES);
                // A third write is a test failure, not an endless silence loop.
                assert!(self.frames < 2, "retired playback must not write again");
                assert_eq!(
                    self.signal.io_pulse.load(Ordering::Relaxed),
                    self.frames as u64,
                );
                assert_eq!(self.signal.pulse.load(Ordering::Relaxed), 0);
                if self.frames == 0 {
                    // Route verification is external to Pull: it is forbidden
                    // before proof. Model that proof arriving during the first
                    // complete write, which must still not count as ready.
                    assert!(!self.signal.live());
                    assert!(bytes.iter().all(|b| *b == 0));
                    assert!(self.signal.verify());
                }
                self.frames += 1;
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                panic!("retired playback must not flush");
            }
        }

        let signal = Arc::new(Signal::default());
        let state = signal.clone();
        let mut pulls = 0;
        let mut sink = ProvingSink { signal: &signal, bytes: Vec::new(), frames: 0 };
        playback(&mut sink, Box::new(move |frame| {
            assert!(state.live(), "unverified playback must not pull");
            pulls += 1;
            match pulls {
                1 => frame.fill(0.25),
                2 => state.retire(),
                _ => panic!("cancelled playback must not pull again"),
            }
        }), &signal).unwrap();

        assert_eq!(sink.frames, 2);
        assert_eq!(sink.bytes.len(), PLAYBACK_BYTES * 2);
        assert!(sink.bytes[..PLAYBACK_BYTES].iter().all(|b| *b == 0));
        assert!(sink.bytes[PLAYBACK_BYTES..].chunks_exact(2).all(|b| b == 8192_i16.to_ne_bytes()));
        assert_eq!(signal.io_pulse.load(Ordering::Relaxed), 2);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 1);
        assert!(signal.stopping());
    }

    #[test]
    fn w51_pipewire_policy_cut_after_pull_and_odd_short_write_never_reuses_old_suffix() {
        let signal = Arc::new(Signal::default());
        assert!(signal.verify());
        let stream = synthetic_output(signal.clone(), None);
        let handle = stream.output_retirement().unwrap();
        assert!(handle.is_live());
        let from_pull = handle.clone();
        let mut pull: Pull = Box::new(move |out| {
            out.fill(0.25);
            from_pull.discard_pcm(); // no backend/device operation
        });
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        let mut first = Vec::new();
        assert!(playback_one_frame(&mut first, &mut pull, &signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(first, vec![0; PLAYBACK_BYTES]);

        struct CutWriter { handle: OutputRetirement, data: Vec<u8>, writes: usize }
        impl Write for CutWriter {
            fn write(&mut self, src: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                let n = if self.writes == 1 { src.len().min(17) } else { src.len() };
                self.data.extend_from_slice(&src[..n]);
                if self.writes == 1 { self.handle.discard_pcm(); }
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("PCM cut never flushes the backend"); }
        }
        let mut sink = CutWriter { handle: handle.clone(), data: Vec::new(), writes: 0 };
        let epoch = signal.playback_epoch.load(Ordering::Acquire);
        encode_playback(&[0.25; FRAME], &mut bytes);
        assert!(write_playback_frame_epoch(&mut sink, &bytes, &signal, epoch, || false).unwrap());
        assert_eq!(&sink.data[..17], &bytes[..17]); // bytes admitted before the cut
        assert_eq!(sink.data.len(), PLAYBACK_BYTES); // alignment is preserved
        assert!(sink.data[17..].iter().all(|&byte| byte == 0));
        assert!(handle.is_live(), "a policy cut does not fake a device disconnect");

        // A fresh frame from the new epoch is allowed. Old handle lifetime
        // still has no authority over any separate replacement signal.
        let mut fresh = Vec::new();
        assert!(write_playback_frame(&mut fresh, &bytes, &signal).unwrap());
        assert_eq!(fresh, bytes.to_vec());
        signal.fail("synthetic route loss".into());
        assert!(!handle.is_live());
        assert!(stream.route().is_none());
        let next = Arc::new(Signal::default());
        assert!(next.verify());
        let replacement = synthetic_output(next.clone(), None);
        let next_handle = replacement.output_retirement().unwrap();
        handle.discard_pcm();
        handle.retire();
        assert!(next_handle.is_live());
        assert_eq!(next.playback_epoch.load(Ordering::Acquire), 0);
    }

    #[test]
    fn w31_output_retirement_handle_seals_after_pull_before_first_or_next_short_write(){
        let old_signal=Arc::new(Signal::default());
        let old=synthetic_output(old_signal.clone(),None);
        let old_handle=old.output_retirement().unwrap();
        let mut bytes=[0;PLAYBACK_BYTES];
        // An old frame has already left Pull and has been encoded, but it
        // has not been admitted to the pipe. No real audio device involved.
        encode_playback(&[0.25;FRAME],&mut bytes);
        old_handle.retire();
        let mut first=Vec::new();
        assert!(!write_playback_frame(&mut first,&bytes,&old_signal).unwrap());
        assert!(first.is_empty());

        struct ShortThenRetire{handle:OutputRetirement,bytes:Vec<u8>,calls:usize}
        impl Write for ShortThenRetire{
            fn write(&mut self,bytes:&[u8])->io::Result<usize>{
                self.calls+=1;
                assert_eq!(self.calls,1);
                let n=bytes.len().min(17);
                self.bytes.extend_from_slice(&bytes[..n]);
                self.handle.retire();
                Ok(n)
            }
            fn flush(&mut self)->io::Result<()>{panic!("retiring cannot flush old PCM")}
        }
        let second_signal=Arc::new(Signal::default());
        let second=synthetic_output(second_signal.clone(),None);
        let handle=second.output_retirement().unwrap();
        let mut sink=ShortThenRetire{handle:handle.clone(),bytes:Vec::new(),calls:0};
        assert!(!write_playback_frame(&mut sink,&bytes,&second_signal).unwrap());
        assert_eq!(sink.calls,1);
        assert_eq!(sink.bytes.len(),17); // already-admitted bytes are not claimed erased
        handle.retire();old_handle.retire();

        let replacement_signal=Arc::new(Signal::default());
        let replacement=synthetic_output(replacement_signal.clone(),None);
        let next_handle=replacement.output_retirement().unwrap();
        drop(old);drop(second);
        old_handle.retire();handle.retire();
        assert!(!replacement_signal.stopping());
        let mut next=Vec::new();
        assert!(write_playback_frame(&mut next,&bytes,&replacement_signal).unwrap());
        assert_eq!(next.len(),PLAYBACK_BYTES);
        next_handle.retire();
        assert!(!write_playback_frame(&mut next,&bytes,&replacement_signal).unwrap());
    }

    #[test]
    fn audio_pipewire_playback_rechecks_each_short_write_and_interrupted_retry() {
        struct RetiringSink<'a> {
            stream: &'a Running,
            interrupted: bool,
            calls: usize,
            data: Vec<u8>,
        }
        impl Write for RetiringSink<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                assert_eq!(self.calls, 1, "old pipe got another Write after retirement");
                // Retire synchronously inside an admitted call. This must not
                // wait on that call, nor require the caller's Engine lock.
                self.stream.retire_output();
                if self.interrupted {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let n = bytes.len().min(71);
                self.data.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("retirement must not flush stale PCM") }
        }
        let bytes = [23; PLAYBACK_BYTES];
        for interrupted in [false, true] {
            let signal = Arc::new(Signal::default());
            signal.verified.store(true, Ordering::Release);
            let old = synthetic_output(signal.clone(), None);
            let mut sink = RetiringSink { stream: &old, interrupted, calls: 0, data: Vec::new() };
            assert!(!write_playback_frame(&mut sink, &bytes, &signal).unwrap());
            assert_eq!(sink.calls, 1);
            assert_eq!(sink.data.len(), if interrupted { 0 } else { 71 });
            assert!(sink.data.iter().all(|byte| *byte == 23));
            assert!(!write_playback_frame(&mut sink, &bytes, &signal).unwrap());
            assert_eq!(sink.calls, 1);
            assert!(old.route().is_none());
            assert!(signal.admit_media().is_none());
        }
    }

    #[test]
    fn audio_pipewire_playback_pull_retirement_cannot_admit_encoded_frame() {
        let signal = Arc::new(Signal::default());
        assert!(signal.verify());
        let cancel = signal.clone();
        let mut sink = Vec::new();
        playback(&mut sink, Box::new(move |pcm| {
            pcm.fill(0.5);
            cancel.retire();
        }), &signal).unwrap();
        assert!(sink.is_empty());
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn audio_pipewire_playback_live_short_writes_retry_and_finish_frame() {
        struct RecoveringSink { interrupted: bool, data: Vec<u8> }
        impl Write for RecoveringSink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let n = bytes.len().min(17);
                self.data.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let signal = Signal::default();
        let mut sink = RecoveringSink { interrupted: false, data: Vec::new() };
        let bytes = [17; PLAYBACK_BYTES];
        assert!(write_playback_frame(&mut sink, &bytes, &signal).unwrap());
        assert!(sink.interrupted);
        assert_eq!(sink.data.as_slice(), &bytes[..]);
        // A normal finished frame returns its permit for the next frame.
        assert!(write_playback_frame(&mut sink, &bytes, &signal).unwrap());
        assert_eq!(sink.data.len(), PLAYBACK_BYTES * 2);
        assert!(signal.admit_media().is_some());
    }

    #[test]
    fn audio_pipewire_retired_in_flight_permit_cannot_reopen_old_or_block_new_stream() {
        let old_signal = Arc::new(Signal::default());
        let state = old_signal.clone();
        let (done, checked) = mpsc::sync_channel(1);
        let supervisor = thread::spawn(move || {
            // Synthetic worker: no processes, sockets, devices or audio.
            let deadline = Instant::now() + Duration::from_secs(1);
            while !state.stopping() && Instant::now() < deadline {
                thread::park_timeout(TICK);
            }
            done.send(state.stopping()).unwrap();
        });
        let old = synthetic_output(old_signal.clone(), Some(supervisor));
        let admitted_before_retire = old_signal.admit_media().unwrap();
        old.retire_output();
        assert!(old_signal.admit_media().is_none());

        // Reopening the same selected graph route creates an independent
        // signal. Finishing or dropping the old stream cannot revoke it.
        let new_signal = Arc::new(Signal::default());
        let new = synthetic_output(new_signal.clone(), None);
        assert_eq!(old.route, new.route);
        let mut sink = Vec::new();
        let bytes = [0; PLAYBACK_BYTES];
        assert!(write_playback_frame(&mut sink, &bytes, &new_signal).unwrap());
        drop(old); // teardown/reap does not wait for admission release
        assert!(checked.recv_timeout(Duration::from_secs(1)).unwrap());
        drop(admitted_before_retire);
        assert!(old_signal.admit_media().is_none());
        assert!(write_playback_frame(&mut sink, &bytes, &new_signal).unwrap());
        assert_eq!(sink.len(), PLAYBACK_BYTES * 2);
        assert!(!new_signal.stopping());
    }

    #[test]
    fn audio_pipewire_drop_from_synthetic_io_thread_does_not_self_join() {
        let signal = Arc::new(Signal::default());
        *signal.io_thread.lock().unwrap() = Some(thread::current().id());
        let state = signal.clone();
        let (after_drop, wait) = mpsc::channel();
        let (done, checked) = mpsc::sync_channel(1);
        let supervisor = thread::spawn(move || {
            // A real supervisor joins its I/O thread; modelling that
            // dependency prevents an accidental join cycle in Running::drop.
            let io_returned = wait.recv_timeout(Duration::from_secs(1)).is_ok();
            done.send(io_returned && state.stopping()).unwrap();
        });
        let old = synthetic_output(signal.clone(), Some(supervisor));
        let permit = signal.admit_media().unwrap();
        drop(old);
        assert!(signal.stopping());
        assert!(signal.admit_media().is_none());
        drop(permit);
        after_drop.send(()).unwrap();
        assert!(checked.recv_timeout(Duration::from_secs(1)).unwrap());
        assert!(signal.admit_media().is_none());
    }

    #[test]
    fn audio_pipewire_playback_frames_sanitize_and_stop_before_write() {
        struct CancellingSink<'a> {
            signal: &'a Signal,
            bytes: Vec<u8>,
        }
        impl Write for CancellingSink<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let n = bytes.len().min(71);
                self.bytes.extend_from_slice(&bytes[..n]);
                if self.bytes.len() == PLAYBACK_BYTES {
                    self.signal.retire();
                }
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let signal = Signal::default();
        assert!(signal.verify());
        let mut sink = CancellingSink { signal: &signal, bytes: Vec::new() };
        playback(&mut sink, Box::new(|frame| {
            assert_eq!(frame.len(), 960);
            assert!(frame.iter().all(|s| *s == 0.0));
            frame[0] = f32::NAN;
            frame[1] = 4.0;
            frame[2] = -4.0;
        }), &signal).unwrap();
        assert_eq!(sink.bytes.len(), PLAYBACK_BYTES);
        assert_eq!(sink.bytes[..4], [0; 4]);
        assert!(sink.bytes[4..8].chunks_exact(2).all(|s| s == i16::MAX.to_ne_bytes()));
        assert!(sink.bytes[8..12].chunks_exact(2).all(|s| s == i16::MIN.to_ne_bytes()));
        playback(&mut sink, Box::new(|_| panic!("playback after stop")), &signal).unwrap();
        assert_eq!(sink.bytes.len(), PLAYBACK_BYTES);
    }

    #[test]
    fn w41_inter_frame_stall_faults_before_old_pull_or_capture_read() {
        let opened = Instant::now();
        let last = opened + PERIOD;
        let late = last + PCM_CONTINUITY_LIMIT;
        let mut continuity = PcmContinuity::default();
        continuity.transferred(last);
        assert_eq!(continuity.deadline(late), late);

        let old_output = Signal::default();
        let old_input = Signal::default();
        assert!(old_output.verify());
        assert!(old_input.verify());
        let mut sink = Vec::new();
        let mut pending = Cursor::new([17; FRAME_BYTES]);
        let mut output: Pull = Box::new(|_| panic!("stale pipe must not consume the mixer"));
        let mut input: OnFrame = Box::new(|_| panic!("stale pipe must not deliver a callback"));
        let mut playback_bytes = [17; PLAYBACK_BYTES];
        let mut bytes = [17; FRAME_BYTES];
        let mut frame = [0.75; FRAME];
        let expired = || late >= continuity.deadline(late);
        let output_error = playback_one_frame(
            &mut sink, &mut output, &old_output, &mut playback_bytes, &mut frame, expired,
        ).unwrap_err();
        assert_eq!(output_error.kind(), io::ErrorKind::TimedOut);
        assert!(sink.is_empty());
        let input_error = capture_one_frame(
            &mut pending, &mut input, &old_input, &mut bytes, &mut frame, expired,
        ).unwrap_err();
        assert_eq!(input_error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(pending.position(), 0);
        assert_eq!(old_output.pulse.load(Ordering::Relaxed), 0);
        assert_eq!(old_input.pulse.load(Ordering::Relaxed), 0);

        // Production workers finish each pipe independently before waking the supervisor.
        finish_io(&old_output, Direction::Output, Err(output_error));
        finish_io(&old_input, Direction::Input, Err(input_error));
        assert!(old_output.stopping() && old_input.stopping());
        assert!(old_output.failure().is_some() && old_input.failure().is_some());
        assert!(old_output.admit_media().is_none());
        assert!(old_output.admit_callback().is_none());
        assert!(old_input.admit_callback().is_none());
        assert!(!playback_one_frame(
            &mut sink, &mut output, &old_output, &mut playback_bytes, &mut frame, || false,
        ).unwrap());
        assert!(!capture_one_frame(
            &mut pending, &mut input, &old_input, &mut bytes, &mut frame, || false,
        ).unwrap());
        assert!(sink.is_empty());
        assert_eq!(pending.position(), 0);

        // Fresh pipes use independent signals/clocks, not the failed pipes' PCM.
        let replacement = Signal::default();
        let fresh = PcmContinuity::default();
        assert!(replacement.verify());
        let mut output: Pull = Box::new(|pcm| pcm[0] = 0.25);
        frame.fill(0.75);
        assert!(playback_one_frame(
            &mut sink, &mut output, &replacement, &mut playback_bytes, &mut frame,
            || late >= fresh.deadline(late),
        ).unwrap());
        assert_eq!(sink.len(), PLAYBACK_BYTES);
        assert!(sink[..4].chunks_exact(2).all(|s| s == 8192i16.to_ne_bytes()));
        assert!(sink[4..].iter().all(|&byte| byte == 0));
        assert_eq!(replacement.pulse.load(Ordering::Relaxed), 1);

        let replacement_input = Signal::default();
        let fresh_input = PcmContinuity::default();
        assert!(replacement_input.verify());
        let mut new_pcm = [0; FRAME_BYTES];
        new_pcm[..2].copy_from_slice(&16384i16.to_ne_bytes());
        let mut source = Cursor::new(new_pcm);
        let mut input: OnFrame = Box::new(|pcm| {
            assert_eq!(pcm[0], 0.5);
            assert!(pcm[1..].iter().all(|&sample| sample == 0.0));
        });
        assert!(capture_one_frame(
            &mut source, &mut input, &replacement_input, &mut bytes, &mut frame,
            || late >= fresh_input.deadline(late),
        ).unwrap());
        assert_eq!(source.position(), FRAME_BYTES as u64);
        assert_eq!(replacement_input.pulse.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w52_capture_callback_does_not_extend_the_last_pipe_read_deadline() {
        let start = Instant::now();
        let read_at = start + PERIOD;
        let callback_returned = start + Duration::from_millis(240);
        let next_iteration = read_at + PCM_CONTINUITY_LIMIT;
        let signal = Signal::default();
        assert!(signal.verify());
        let deliveries = Arc::new(AtomicU64::new(0));
        let count = deliveries.clone();
        let mut callback: OnFrame = Box::new(move |_| { count.fetch_add(1, Ordering::Relaxed); });
        let mut pipe = Cursor::new([0; FRAME_BYTES * 2]);
        let mut bytes = [0; FRAME_BYTES];
        let mut frame = [0.0; FRAME];
        let mut continuity = PcmContinuity::default();
        let wall = std::time::SystemTime::now();
        let stamp = |monotonic: Instant| PcmTime { monotonic, wall: wall + monotonic.saturating_duration_since(start) };
        let mut clock = [start, start, read_at, read_at, callback_returned].into_iter();
        assert!(capture_continuous_frame(&mut pipe, &mut callback, &signal, &mut bytes,
            &mut frame, &mut continuity, || stamp(clock.next().unwrap())).unwrap());
        assert_eq!(deliveries.load(Ordering::Relaxed), 1);
        assert_eq!(continuity.deadline(next_iteration), next_iteration);

        let error = capture_continuous_frame(&mut pipe, &mut callback, &signal, &mut bytes,
            &mut frame, &mut continuity, || stamp(next_iteration)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(pipe.position(), FRAME_BYTES as u64, "old pipe must not read a second frame");
        assert_eq!(deliveries.load(Ordering::Relaxed), 1);
        finish_io(&signal, Direction::Input, Err(error));
        assert!(signal.admit_callback().is_none());
        assert!(!signal.verify(), "the faulted pipe cannot be revived");
    }

    #[test]
    fn w51_preproof_frame_never_backdates_first_verified_pcm_continuity() {
        let old = Instant::now();
        let slow = old + PCM_CONTINUITY_LIMIT + PERIOD;
        let signal = Signal::default();
        let mut clock_calls = 0;
        let mut pulled = false;
        let mut pull: Pull = Box::new(|_| panic!("unverified startup must not consume the mixer"));
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        let mut sink = Vec::new();
        let mut continuity = PcmContinuity::default();
        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || {
            clock_calls += 1;
            false
        }).unwrap());
        assert_eq!(clock_calls, 0);
        continuity.frame_finished(old, clock_calls != 0);
        assert!(signal.verify());
        assert_eq!(continuity.deadline(slow), slow + PCM_CONTINUITY_LIMIT);
        drop(pull);
        let flag = Arc::new(AtomicBool::new(false));
        let observed = flag.clone();
        let mut pull: Pull = Box::new(move |out| { observed.store(true, Ordering::Release); out.fill(0.125); });
        let mut sink = Vec::new();
        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || {
            clock_calls += 1;
            slow >= continuity.deadline(slow)
        }).unwrap());
        pulled |= flag.load(Ordering::Acquire);
        assert!(pulled && clock_calls > 0 && sink.iter().any(|&byte| byte != 0));
        continuity.frame_finished(slow, clock_calls != 0);
        // Once measured, later elapsed time must not rebase the existing
        // continuity deadline, including an inter-frame scheduler stall.
        assert_eq!(continuity.deadline(slow + PCM_CONTINUITY_LIMIT), slow + PCM_CONTINUITY_LIMIT);
    }

    #[test]
    fn w39_output_preproof_silence_never_counts_as_media_or_pulls_even_when_proof_arrives_mid_write() {
        struct VerifyWhileWriting<'a> { signal: &'a Signal, bytes: Vec<u8> }
        impl Write for VerifyWhileWriting<'_> {
            fn write(&mut self, src: &[u8]) -> io::Result<usize> {
                if self.bytes.is_empty() { assert!(self.signal.verify()); }
                let n = src.len().min(7); // odd sample boundary is a legitimate short write
                self.bytes.extend_from_slice(&src[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("no PCM flush") }
        }
        let signal = Signal::default();
        let pulls = Arc::new(AtomicU64::new(0));
        let count = pulls.clone();
        let mut pull: Pull = Box::new(move |frame| {
            assert!(frame.iter().all(|s| *s == 0.0));
            count.fetch_add(1, Ordering::Relaxed);
            frame[0] = -1.0;
            frame[1] = 0.5; // intentionally leave the rest untouched
        });
        let mut sink = VerifyWhileWriting { signal: &signal, bytes: Vec::new() };
        let mut bytes = [123; PLAYBACK_BYTES];
        let mut frame = [0.9; FRAME];
        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(pulls.load(Ordering::Relaxed), 0);
        assert_eq!(signal.io_pulse.load(Ordering::Relaxed), 1);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
        assert_eq!(sink.bytes, vec![0; PLAYBACK_BYTES]);

        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(pulls.load(Ordering::Relaxed), 1);
        assert_eq!(signal.io_pulse.load(Ordering::Relaxed), 2);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 1);
        let second = &sink.bytes[PLAYBACK_BYTES..];
        assert!(second[..4].chunks_exact(2).all(|s| s == i16::MIN.to_ne_bytes()));
        assert!(second[4..8].chunks_exact(2).all(|s| s == 16384_i16.to_ne_bytes()));
        assert!(second[8..].iter().all(|b| *b == 0));
    }

    #[test]
    fn w39_capture_discontinuity_cannot_splice_an_odd_old_sample_into_a_new_pipe() {
        use std::cell::Cell;
        struct LateRead<'a> { late: &'a Cell<bool>, reads: usize }
        impl Read for LateRead<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                out[..7].fill(0x11);
                self.late.set(true);
                Ok(7)
            }
        }
        let old = Signal::default();
        assert!(old.verify());
        let late = Cell::new(false);
        let mut pipe = LateRead { late: &late, reads: 0 };
        let mut callback: OnFrame = Box::new(|_| panic!("partial stale microphone frame admitted"));
        let mut bytes = [0; FRAME_BYTES];
        let mut samples = [0.0; FRAME];
        let result = capture_one_frame(&mut pipe, &mut callback, &old, &mut bytes, &mut samples, || late.get());
        assert_eq!(result.as_ref().unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(pipe.reads, 1);
        assert_eq!(old.io_pulse.load(Ordering::Relaxed), 0);
        assert_eq!(old.pulse.load(Ordering::Relaxed), 0);
        finish_io(&old, Direction::Input, result.map(|_| ()));
        assert!(old.stopping() && old.admit_callback().is_none());
        assert!(old.failure.lock().unwrap().is_some());

        let next = Signal::default();
        assert!(next.verify());
        let mut source = [0; FRAME_BYTES];
        source[..2].copy_from_slice(&i16::MIN.to_ne_bytes());
        source[2..4].copy_from_slice(&16384_i16.to_ne_bytes());
        let observed = Arc::new(AtomicU64::new(0));
        let count = observed.clone();
        let mut callback: OnFrame = Box::new(move |frame| {
            assert_eq!(frame.len(), FRAME);
            assert_eq!(frame[0], -1.0);
            assert_eq!(frame[1], 0.5);
            assert!(frame[2..].iter().all(|s| *s == 0.0));
            count.fetch_add(1, Ordering::Relaxed);
        });
        // Alternating odd chunks and EINTR still align fixed s16 mono samples.
        struct InterruptedOdd<R> { reader: R, interrupt: bool }
        impl<R: Read> Read for InterruptedOdd<R> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.interrupt = !self.interrupt;
                if self.interrupt { return Err(io::Error::from(io::ErrorKind::Interrupted)); }
                let n = out.len().min(7);
                self.reader.read(&mut out[..n])
            }
        }
        let mut source = InterruptedOdd { reader: Cursor::new(source), interrupt: false };
        assert!(capture_one_frame(&mut source, &mut callback, &next, &mut bytes, &mut samples, || false).unwrap());
        assert_eq!(observed.load(Ordering::Relaxed), 1);
        assert_eq!(next.pulse.load(Ordering::Relaxed), 1);
        old.retire();
        assert!(!next.stopping());
    }

    #[test]
    fn w52_voice_resume_suspend_seals_both_pipes_before_a_blocked_io_returns() {
        let proof = PcmTime::now();
        let resumed = PcmTime { monotonic: proof.monotonic + PERIOD, wall: proof.wall + STALL };
        for direction in [Direction::Input, Direction::Output] {
            let old = Signal::default();
            old.arm_pcm_watch(proof);
            assert!(old.verify());
            let inflight = old.admit_media().unwrap();
            // Model sleep on a platform where Instant does not advance.
            old.fail_overdue_pcm(direction, resumed);
            assert!(!old.live());
            assert!(old.failure().unwrap().contains("continuity budget"));
            drop(inflight);
            assert!(old.admit_media().is_none());
            assert!(old.admit_callback().is_none());
            assert!(!old.verify());

            let fresh = Signal::default();
            fresh.arm_pcm_watch(resumed);
            assert!(fresh.verify());
            let next = PcmTime { monotonic: resumed.monotonic + PERIOD, wall: resumed.wall + PERIOD };
            fresh.fail_overdue_pcm(direction, next);
            assert!(fresh.live());
        }
    }

    #[test]
    fn w52_playback_watchdog_seals_a_stalled_verified_pipe_before_io_returns() {
        let proof = PcmTime::now();
        let stamp = |offset| PcmTime { monotonic: proof.monotonic + offset, wall: proof.wall + offset };
        let old = Signal::default();
        // A slow initial graph/quiet startup must not use the verified budget.
        old.fail_overdue_pcm(Direction::Output, stamp(STALL));
        assert!(!old.stopping());
        old.arm_pcm_watch(proof);
        assert!(old.verify());
        old.note_pcm_transfer(stamp(PERIOD));
        let admitted = old.admit_media().unwrap(); // simulate one stuck syscall
        let deadline = PERIOD + PCM_CONTINUITY_LIMIT;
        old.fail_overdue_pcm(Direction::Output, stamp(deadline - Duration::from_millis(1)));
        assert!(old.live());
        old.fail_overdue_pcm(Direction::Output, stamp(deadline));
        assert!(!old.live());
        assert!(old.failure().unwrap().contains("continuity budget"));
        drop(admitted);
        assert!(old.admit_media().is_none());
        assert!(old.admit_callback().is_none());

        let replacement = Signal::default();
        replacement.arm_pcm_watch(stamp(deadline));
        assert!(replacement.verify());
        old.note_pcm_transfer(stamp(deadline));
        old.retire();
        replacement.fail_overdue_pcm(Direction::Output, stamp(deadline + PERIOD));
        assert!(replacement.live());
        assert!(replacement.failure().is_none());
    }

    #[test]
    fn w39_stale_playback_suffix_terminates_old_odd_byte_pipe_and_replacement_is_silent_except_current_pull() {
        use std::cell::Cell;
        struct LateWrite<'a> { late: &'a Cell<bool>, bytes: Vec<u8>, calls: usize }
        impl Write for LateWrite<'_> {
            fn write(&mut self, src: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                let n = src.len().min(7);
                self.bytes.extend_from_slice(&src[..n]);
                self.late.set(true);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("old PCM must not flush") }
        }
        let old = Signal::default();
        assert!(old.verify());
        let late = Cell::new(false);
        let mut sink = LateWrite { late: &late, bytes: Vec::new(), calls: 0 };
        let mut pull: Pull = Box::new(|frame| frame.fill(0.75));
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut samples = [0.0; FRAME];
        let result = playback_one_frame(&mut sink, &mut pull, &old, &mut bytes, &mut samples, || late.get());
        assert_eq!(result.as_ref().unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(sink.calls, 1);
        assert_eq!(sink.bytes.len(), 7); // admitted bytes are not retrospectively erased
        assert_eq!(old.pulse.load(Ordering::Relaxed), 0);
        finish_io(&old, Direction::Output, result.map(|_| ()));
        assert!(old.stopping() && old.admit_media().is_none() && old.admit_callback().is_none());
        assert!(!write_playback_frame(&mut sink, &bytes, &old).unwrap());
        assert_eq!(sink.calls, 1);

        let next = Signal::default();
        assert!(next.verify());
        let mut fresh = Vec::new();
        let mut fresh_pull: Pull = Box::new(|frame| frame[0] = -0.5);
        assert!(playback_one_frame(&mut fresh, &mut fresh_pull, &next, &mut bytes, &mut samples, || false).unwrap());
        assert_eq!(fresh.len(), PLAYBACK_BYTES);
        assert!(fresh[..4].chunks_exact(2).all(|s| s == (-16384_i16).to_ne_bytes()));
        assert!(fresh[4..].iter().all(|b| *b == 0));
        assert_eq!(next.pulse.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w39_callback_retirement_is_nonblocking_exact_stream_and_never_reopens_permission() {
        let old = Signal::default();
        assert!(old.admit_callback().is_none(), "unverified callback cannot enter");
        assert!(old.verify());
        let admitted = old.admit_callback().unwrap();
        assert!(old.admit_callback().is_none());
        old.retire(); // independent of the already-admitted callback
        assert!(old.admit_callback().is_none());
        assert!(!old.verify());
        let next = Signal::default();
        assert!(next.verify());
        let successor = next.admit_callback().unwrap();
        drop(admitted);
        old.retire();
        assert!(old.admit_callback().is_none());
        drop(successor);
        assert!(next.admit_callback().is_some());
        assert!(!next.stopping());
    }

    #[test]
    fn w52_playback_cut_between_clock_and_pull_never_consumes_new_mix_or_marks_ready() {
        let signal = Signal::default();
        assert!(signal.verify());
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        let mut sink = Vec::new();
        let mut pull: Pull = Box::new(|_| panic!("stale fill consumed the current mix"));
        let mut first = true;
        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || {
            if first {
                first = false;
                signal.discard_playback_pcm();
            }
            false
        }).unwrap());
        assert_eq!(sink.as_slice(), &SILENT_PLAYBACK[..]);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
        assert_eq!(signal.io_pulse.load(Ordering::Relaxed), 1);
        let mut pull: Pull = Box::new(|out| out[0] = 0.25);
        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 1);
        assert_eq!(&sink[PLAYBACK_BYTES..PLAYBACK_BYTES + 2], &8192i16.to_ne_bytes());
    }

    #[test]
    fn w52_playback_cut_during_admitted_callback_reports_no_stale_ready_pulse() {
        let signal = Arc::new(Signal::default());
        assert!(signal.verify());
        let old = signal.clone();
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        let mut sink = Vec::new();
        let mut pull: Pull = Box::new(move |out| {
            out.fill(0.5);
            old.discard_playback_pcm();
        });
        assert!(playback_one_frame(&mut sink, &mut pull, &signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(sink.as_slice(), &SILENT_PLAYBACK[..]);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
        assert!(signal.admit_playback_callback(0).is_none());
        assert!(signal.admit_playback_callback(1).is_some());
    }

    #[test]
    fn w46_retirement_during_last_clock_check_cannot_start_old_callback() {
        let mut bytes = [0; FRAME_BYTES];
        let mut frame = [0.0; FRAME];
        for failed in [false, true] {
            let input = Signal::default();
            assert!(input.verify());
            let mut calls = 0;
            let mut callback: OnFrame = Box::new(|_| panic!("retired capture began"));
            // A full read: before read, after read, then callback admission.
            // The last injected clock observation represents concurrent
            // removal/retirement just before entering the actual callback.
            let result = capture_one_frame(&mut Cursor::new([0; FRAME_BYTES]), &mut callback,
                &input, &mut bytes, &mut frame, || {
                    calls += 1;
                    if calls == 3 {
                        if failed { input.fail("fixture route lost".into()); }
                        else { input.retire(); }
                    }
                    false
                });
            assert!(!result.unwrap());
            assert_eq!(calls, 3);
            assert_eq!(input.pulse.load(Ordering::Relaxed), 0);
            assert_eq!(input.failure().is_some(), failed);
            assert!(!input.verify());

            let mut playback_bytes = [0; PLAYBACK_BYTES];
            let output = Signal::default();
            assert!(output.verify());
            let mut callback: Pull = Box::new(|_| panic!("retired playback began"));
            let mut sink = Vec::new();
            assert!(!playback_one_frame(&mut sink, &mut callback, &output,
                &mut playback_bytes, &mut frame, || {
                    if failed { output.fail("fixture route lost".into()); }
                    else { output.retire(); }
                    false
                }).unwrap());
            assert!(sink.is_empty());
            assert_eq!(output.pulse.load(Ordering::Relaxed), 0);
            assert_eq!(output.failure().is_some(), failed);
            assert!(!output.verify());

            // A new pipe remains completely independent of the old stop gate.
            let fresh = Signal::default();
            assert!(fresh.verify());
            let mut callback: Pull = Box::new(|out| out[0] = 0.25);
            assert!(playback_one_frame(&mut sink, &mut callback, &fresh,
                &mut playback_bytes, &mut frame, || false).unwrap());
            assert_eq!(sink.len(), PLAYBACK_BYTES);
            assert!(sink[..4].chunks_exact(2).all(|s| s == 8192i16.to_ne_bytes()));
            assert_eq!(fresh.pulse.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn w39_late_callback_cannot_report_ready_or_enqueue_another_old_frame() {
        let capture_signal = Signal::default();
        assert!(capture_signal.verify());
        let elapsed = Arc::new(AtomicBool::new(false));
        let clock = elapsed.clone();
        let mut on_frame: OnFrame = Box::new(move |_| clock.store(true, Ordering::Release));
        let mut bytes = [0; FRAME_BYTES];
        let mut samples = [0.0; FRAME];
        let result = capture_one_frame(&mut Cursor::new([0; FRAME_BYTES]), &mut on_frame,
            &capture_signal, &mut bytes, &mut samples, || elapsed.load(Ordering::Acquire));
        assert_eq!(result.as_ref().unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(capture_signal.io_pulse.load(Ordering::Relaxed), 1);
        assert_eq!(capture_signal.pulse.load(Ordering::Relaxed), 0);
        finish_io(&capture_signal, Direction::Input, result.map(|_| ()));
        assert!(capture_signal.admit_callback().is_none());

        let output = Signal::default();
        assert!(output.verify());
        let elapsed = Arc::new(AtomicBool::new(false));
        let clock = elapsed.clone();
        let mut pull: Pull = Box::new(move |out| { out.fill(0.5); clock.store(true, Ordering::Release); });
        let mut sink = Vec::new();
        let mut playback_bytes = [0; PLAYBACK_BYTES];
        let result = playback_one_frame(&mut sink, &mut pull, &output, &mut playback_bytes, &mut samples,
            || elapsed.load(Ordering::Acquire));
        assert_eq!(result.as_ref().unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(sink.is_empty(), "late Pull may not enter the PCM pipe");
        assert_eq!(output.pulse.load(Ordering::Relaxed), 0);
        finish_io(&output, Direction::Output, result.map(|_| ()));
        assert!(output.admit_media().is_none());
    }

    #[test]
    fn w52_m28c_channel_count_and_stream_format_switch_fences_old_output_and_opens_clean_replacement() {
        use serde_json::json;
        // Model BT A2DP (2ch 48kHz without audio.position) switching to HFP
        // (1ch 16kHz) or renegotiating the stream node's own Format.
        let mut entries = rebind_fixture(Direction::Output, 19, "sink.bt");
        let sink = entries.iter().position(|e| number(&e["id"]) == Some(19)).unwrap();
        let stream = entries.iter().position(|e| number(&e["id"]) == Some(32)).unwrap();
        entries[sink]["info"]["props"]["audio.channels"] = json!(2);
        entries[sink]["info"]["params"]["Format"] = json!([
            {"mediaType":"audio","mediaSubtype":"raw","rate":48000,"channels":2}
        ]);
        entries[stream]["info"]["params"]["Format"] = json!([
            {"mediaType":"audio","mediaSubtype":"raw","rate":48000,"channels":2,"position":["FL","FR"]}
        ]);
        let initial = rebind_graph(&entries);
        for scenario in 0..7 {
            let old = rebind_pipe(&initial, Direction::Output, Some("sink.bt"));
            let mut altered = entries.clone();
            match scenario {
                0 => altered[sink]["info"]["params"]["Format"][0]["channels"] = json!(1),
                1 => altered[sink]["info"]["params"]["Format"][0]["channels"] = Value::Null,
                2 => altered[sink]["info"]["props"]["audio.channels"] = json!(1),
                3 => altered[sink]["info"]["params"]["Format"][0]["position"] = json!(["MONO"]),
                4 => altered[stream]["info"]["params"]["Format"][0]["rate"] = json!(16000),
                5 => altered[stream]["info"]["params"]["Format"][0]["channels"] = json!(1),
                _ => altered[stream]["info"]["params"]["Format"][0]["position"] = json!(["FR","FL"]),
            }
            let changed = rebind_graph(&altered);
            assert!(old.check_live_graph(&changed, old.link.unwrap()).is_err(), "scenario {scenario}");
            assert!(old.failure().is_some() && !old.signal.verify());
        }

        // Contradictory channels vs position stays pending during discovery.
        let mut invalid = entries.clone();
        invalid[sink]["info"]["params"]["Format"][0]["position"] = json!(["MONO"]);
        let pending = Signal::default();
        assert!(!pending.check_wiring(&rebind_graph(&invalid), Direction::Output, 32, 19).unwrap());
        assert!(!pending.live());

        // Switching to a fresh built-in sink stream must not inherit BT's
        // error, silence epoch, or overdue clock, and must still respect
        // pre-proof permission and active mute.
        let bt_old = rebind_pipe(&initial, Direction::Output, Some("sink.bt"));
        let mut hfp = entries.clone();
        hfp[sink]["info"]["props"]["audio.channels"] = json!(1);
        hfp[sink]["info"]["params"]["Format"] = json!([
            {"mediaType":"audio","mediaSubtype":"raw","rate":16000,"channels":1}
        ]);
        let hfp_graph = rebind_graph(&hfp);
        assert!(bt_old.check_live_graph(&hfp_graph, bt_old.link.unwrap()).is_err());
        bt_old.signal.discard_playback_pcm();
        assert!(bt_old.failure().is_some() && bt_old.route().is_none());

        let builtin_graph = rebind_graph(&rebind_fixture(Direction::Output, 13, "sink.usb"));
        let fresh = Signal::default();
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        let mut denied: Pull = Box::new(|_| panic!("unverified replacement pulled mixer"));
        let mut out = Vec::new();
        assert!(playback_one_frame(&mut out, &mut denied, &fresh, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(out, vec![0; PLAYBACK_BYTES]);
        assert!(fresh.check_wiring(&builtin_graph, Direction::Output, 32, 13).unwrap() && fresh.verify());
        assert!(fresh.failure().is_none() && fresh.playback_epoch.load(Ordering::Acquire) == 0);

        // Active mute remains silent; unmuted pull sounds cleanly on fresh stream.
        let mut muted: Pull = Box::new(|_| {});
        out.clear();
        assert!(playback_one_frame(&mut out, &mut muted, &fresh, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(out, vec![0; PLAYBACK_BYTES]);
        let mut live_pull: Pull = Box::new(|pcm| pcm.fill(0.25));
        out.clear();
        assert!(playback_one_frame(&mut out, &mut live_pull, &fresh, &mut bytes, &mut frame, || false).unwrap());
        assert!(out.chunks_exact(2).all(|s| s == 8192_i16.to_ne_bytes().as_slice()));
    }

    #[test]
    fn w52_m28c_confirm_output_route_respects_cancellation_and_overdue_pcm_without_leaking_old_error() {
        let graph = rebind_graph(&rebind_fixture(Direction::Output, 19, "sink.bt"));
        let cancelled_stream = rebind_pipe(&graph, Direction::Output, Some("sink.bt"));
        let cancelled = AtomicBool::new(true);
        let err = cancelled_stream.confirm_output_route(&cancelled).unwrap_err();
        assert!(err.contains("superseded"), "{err}");
        // Intentional supersession must not fabricate a backend failure.
        assert!(cancelled_stream.failure().is_none());

        let overdue = rebind_pipe(&graph, Direction::Output, Some("sink.bt"));
        let past = PcmTime {
            monotonic: Instant::now() - PCM_CONTINUITY_LIMIT - PERIOD,
            wall: std::time::SystemTime::now() - PCM_CONTINUITY_LIMIT - PERIOD,
        };
        overdue.signal.arm_pcm_watch(past);
        let active = AtomicBool::new(false);
        let err = overdue.confirm_output_route(&active).unwrap_err();
        assert!(err.contains("continuity budget"), "{err}");
        assert!(overdue.route().is_none() && overdue.failure().is_some());

        // Replacement built-in stream does not inherit overdue error or delay.
        let builtin = rebind_graph(&rebind_fixture(Direction::Output, 13, "sink.usb"));
        let fresh = rebind_pipe(&builtin, Direction::Output, Some("sink.usb"));
        fresh.signal.arm_pcm_watch(PcmTime::now());
        assert!(fresh.route().is_some() && fresh.failure().is_none());
    }

    #[test]
    fn w53_m29d_pause_break_rate_change_reconnect_isolates_tail_and_stabilizes_cadence() {
        use serde_json::json;

        // 1. Pause / suspend / link-break mid-short-write seals the old stream
        // and drops the remaining tail of Channel 1 without touching a mic.
        let mut entries = rebind_fixture(Direction::Output, 13, "sink.usb");
        let sink = entries.iter().position(|e| number(&e["id"]) == Some(13)).unwrap();
        let stream = entries.iter().position(|e| number(&e["id"]) == Some(32)).unwrap();
        let link = entries.iter().position(|e| number(&e["id"]) == Some(33)).unwrap();
        entries[sink]["info"]["params"]["Format"] = json!([
            {"mediaType":"audio","mediaSubtype":"raw","rate":48000,"channels":2,"position":["FL","FR"]}
        ]);
        let initial = rebind_graph(&entries);

        struct BreakOnWrite<'a> { old: &'a Running, broken: &'a Graph, bytes: Vec<u8>, calls: usize }
        impl Write for BreakOnWrite<'_> {
            fn write(&mut self, pcm: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                assert_eq!(self.calls, 1, "sealed stream must not write remaining tail");
                let n = pcm.len().min(17);
                self.bytes.extend_from_slice(&pcm[..n]);
                assert!(self.old.check_live_graph(self.broken, self.old.link.unwrap()).is_err());
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { panic!("broken stream must not flush") }
        }

        let mut bytes = [0u8; PLAYBACK_BYTES];
        let mut frame = [0.0f32; FRAME];
        for mode in 0..3 {
            let old = rebind_pipe(&initial, Direction::Output, Some("sink.usb"));
            let mut altered = entries.clone();
            match mode {
                0 => altered[stream]["info"]["state"] = json!("paused"),
                1 => altered[sink]["info"]["state"] = json!("suspended"),
                _ => altered[link]["info"]["state"] = json!("paused"),
            }
            let broken = rebind_graph(&altered);
            let mut writer = BreakOnWrite { old: &old, broken: &broken, bytes: Vec::new(), calls: 0 };
            let mut ch1: Pull = Box::new(|out| out.fill(0.75));
            assert!(!playback_one_frame(&mut writer, &mut ch1, &old.signal, &mut bytes, &mut frame, || false).unwrap());
            assert_eq!((writer.calls, writer.bytes.len()), (1, 17));
            assert!(old.failure().is_some() && old.route().is_none() && !old.signal.verify());
        }

        // 2. Real sink sample rate changes (48000 -> 44100 -> 96000 -> 48000)
        // fence the previous stream and re-prime each fresh stream silently
        // before emitting only the reconnected channel's PCM.
        let mut active = rebind_pipe(&initial, Direction::Output, Some("sink.usb"));
        for next_rate in [44100_u32, 96000, 48000] {
            entries[sink]["info"]["params"]["Format"][0]["rate"] = json!(next_rate);
            let changed = rebind_graph(&entries);
            assert!(active.check_live_graph(&changed, active.link.unwrap()).is_err());
            assert!(active.failure().is_some() && !active.signal.verify());

            let fresh = Signal::default();
            let mut out = Vec::new();
            let mut denied: Pull = Box::new(|_| panic!("unverified replacement pulled mixer"));
            assert!(playback_one_frame(&mut out, &mut denied, &fresh, &mut bytes, &mut frame, || false).unwrap());
            assert_eq!(out, vec![0; PLAYBACK_BYTES]);
            assert_eq!(fresh.pulse.load(Ordering::Relaxed), 0);

            assert!(fresh.check_wiring(&changed, Direction::Output, 32, 13).unwrap() && fresh.verify());
            out.clear();
            let mut muted: Pull = Box::new(|_| {});
            assert!(playback_one_frame(&mut out, &mut muted, &fresh, &mut bytes, &mut frame, || false).unwrap());
            assert_eq!(out, vec![0; PLAYBACK_BYTES]);

            out.clear();
            let mut ch2: Pull = Box::new(|pcm| pcm.fill(-0.25));
            assert!(playback_one_frame(&mut out, &mut ch2, &fresh, &mut bytes, &mut frame, || false).unwrap());
            assert!(out.chunks_exact(2).all(|s| s == (-8192_i16).to_ne_bytes().as_slice()));
            assert_eq!(fresh.pulse.load(Ordering::Relaxed), 2);
            active = rebind_pipe(&changed, Direction::Output, Some("sink.usb"));
        }

        // 3. Output cadence discards missed ticks after a pause/rate-switch stall
        // and settles back to steady 20 ms spacing without a catch-up burst.
        let t0 = Instant::now();
        let mut cadence = PlayoutClock::default();
        let due = cadence.next_tick(t0);
        assert_eq!(due, t0 + PERIOD);
        let after_stall = due + Duration::from_millis(75);
        let resumed = cadence.next_tick(after_stall);
        assert_eq!(resumed, after_stall + PERIOD);
        let jittered = resumed + Duration::from_millis(5);
        let damped = cadence.next_tick(jittered);
        assert_eq!(damped, jittered + (PERIOD - PERIOD / 8));
        let settled = cadence.next_tick(damped);
        assert_eq!(settled, damped + PERIOD);
    }


    #[test]
    fn m46v_partial_channel_map_during_short_capture_retires_only_old_pipe() {
        use serde_json::json;
        let mut entries = rebind_fixture(Direction::Input, 12, "mic.usb");
        let mic = entries.iter().position(|n| n["id"] == 12).unwrap();
        let raw = json!({"mediaType":"audio","mediaSubtype":"raw","rate":48000,"channels":2});
        entries[mic]["info"]["params"]["Format"] = json!([raw]);
        let clean = rebind_graph(&entries);
        let old = rebind_pipe(&clean, Direction::Input, None);
        let mut rows = entries.clone();
        rows[mic]["info"]["params"]["Format"][0]["position"] = json!(["FL", null]);
        let partial = rebind_graph(&rows);

        struct Changing<'a> { old: &'a Running, partial: &'a Graph, reads: usize }
        impl Read for Changing<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                if self.reads == 1 {
                    out[0] = 0x11; // One byte from the previous capture profile.
                    let _ = self.old.check_live_graph(self.partial, self.old.link.unwrap());
                    return Ok(1);
                }
                out.fill(0x22);
                Ok(out.len())
            }
        }
        let received = Arc::new(AtomicU64::new(0));
        let count = received.clone();
        let mut callback: OnFrame = Box::new(move |frame| {
            // If admitted, this frame contains the old low byte and new high byte.
            assert_eq!(frame[0], f32::from(i16::from_ne_bytes([0x11, 0x22])) / 32768.0);
            assert!(frame[1..].iter().all(|&s| s == f32::from(0x2222_i16) / 32768.0));
            count.fetch_add(1, Ordering::Relaxed);
        });
        let mut reader = Changing { old: &old, partial: &partial, reads: 0 };
        let mut bytes = [0; FRAME_BYTES];
        let mut pcm = [0.0; FRAME];
        let keep = capture_one_frame(&mut reader, &mut callback, &old.signal, &mut bytes, &mut pcm, || false).unwrap();
        assert_eq!((keep, reader.reads, received.load(Ordering::Relaxed)), (false, 1, 0));
        assert!(old.failure().is_some() && old.route().is_none());
        let _ = old.check_live_graph(&clean, old.link.unwrap());
        assert!(!old.signal.verify());

        // Only a separately opened stream with fresh proof can deliver new PCM.
        rows[mic]["info"]["params"]["Format"][0]["position"] = json!(["FL","FR"]);
        let fresh = rebind_pipe(&rebind_graph(&rows), Direction::Input, Some("mic.usb"));
        let mut verified: OnFrame = Box::new(|frame| assert!(frame.iter().all(|&x| x == 0.25)));
        let clean_bytes = 8192i16.to_ne_bytes().repeat(FRAME);
        assert!(capture_one_frame(&mut Cursor::new(clean_bytes), &mut verified, &fresh.signal,
            &mut bytes, &mut pcm, || false).unwrap());
        assert_eq!(fresh.signal.pulse.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn m46v_partial_report_is_not_a_mapless_format_or_a_capability() {
        use serde_json::json;
        for (direction, endpoint, id) in [(Direction::Input, 12, "mic.usb"), (Direction::Output, 13, "sink.usb")] {
            for node in [endpoint, 32] {
                let mut rows = rebind_fixture(direction, endpoint, id);
                let at = rows.iter().position(|e| number(&e["id"]) == Some(node)).unwrap();
                let raw = json!({"mediaType":"audio","mediaSubtype":"raw","channels":2,"rate":48000});
                rows[at]["info"]["params"]["EnumFormat"] = json!([{"position":["FL",null]}]);
                rows[at]["info"]["params"]["Format"] = json!([raw]);
                let check = |rows: &[Value]| Signal::default()
                    .check_wiring(&rebind_graph(rows), direction, 32, endpoint).unwrap();
                assert!(check(&rows), "missing map may use identified wires, never EnumFormat");
                for absent in [Value::Null, json!([])] {
                    rows[at]["info"]["params"]["Format"][0]["position"] = absent;
                    assert!(check(&rows), "unpositioned formats retain wire-based validation");
                }
                // The readable first row cannot erase a partially decoded second row.
                rows[at]["info"]["params"]["Format"] = json!([raw, raw]);
                rows[at]["info"]["params"]["Format"][0]["position"] = json!(["FL","FR"]);
                rows[at]["info"]["params"]["Format"][1]["position"] = json!(["FL"," "]);
                assert!(!check(&rows), "incomplete raw channel position must not grant: {direction:?} {node}");
                rows[at]["info"]["params"]["Format"][1]["position"] = json!(["FL","FR"]);
                assert!(check(&rows), "complete identical rows are not a conflict");
            }
        }
    }


    #[test]
    fn m48u_raw_encoding_change_discards_an_inflight_odd_playback_suffix() {
        use serde_json::json;
        let mut rows = rebind_fixture(Direction::Output, 13, "sink.usb");
        let sink = rows.iter().position(|row| row["id"] == 13).unwrap();
        let raw = json!({"mediaType":"audio","mediaSubtype":"raw","channels":2,"rate":48000,
            "position":["FL","FR"],"format":"S16LE"});
        rows[sink]["info"]["params"]["Format"] = json!([raw]);
        let old = rebind_pipe(&rebind_graph(&rows), Direction::Output, None);
        // Capabilities can change without changing the negotiated representation.
        rows[sink]["info"]["params"]["EnumFormat"] = json!([{"format":"F32LE"}]);
        old.check_live_graph(&rebind_graph(&rows), old.link.unwrap()).unwrap();

        rows[sink]["info"]["params"]["Format"][0]["format"] = json!("F32LE");
        let changed = rebind_graph(&rows);
        struct Switch<'a> { old: &'a Running, changed: &'a Graph, data: Vec<u8> }
        impl Write for Switch<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.data.is_empty() {
                    self.data.push(bytes[0]);
                    let _ = self.old.check_live_graph(self.changed, self.old.link.unwrap());
                    Ok(1) // already admitted: cannot retract this odd prefix
                } else {
                    self.data.extend_from_slice(bytes);
                    Ok(bytes.len())
                }
            }
            fn flush(&mut self) -> io::Result<()> { panic!("no pipe flush") }
        }
        let mut mix: Pull = Box::new(|frame| frame.fill(-0.15));
        let mut out = Switch { old: &old, changed: &changed, data: vec![] };
        let mut bytes = [0; PLAYBACK_BYTES];
        let mut frame = [0.0; FRAME];
        let keep = playback_one_frame(&mut out, &mut mix, &old.signal, &mut bytes, &mut frame, || false).unwrap();
        assert_eq!((keep, out.data.len()), (false, 1));
        assert!(old.failure().is_some() && !old.signal.verify());

        let fresh = rebind_pipe(&changed, Direction::Output, None);
        let mut silent = Vec::new();
        let mut empty: Pull = Box::new(|_| {});
        assert!(playback_one_frame(&mut silent, &mut empty, &fresh.signal, &mut bytes, &mut frame, || false).unwrap());
        assert_eq!(silent, vec![0; PLAYBACK_BYTES]);
    }

    #[test]
    fn m48u_raw_encoding_learns_once_for_source_sink_and_stream() {
        use serde_json::json;
        for (direction, endpoint, name) in [(Direction::Input, 12, "mic.usb"), (Direction::Output, 13, "sink.usb")] {
            for node in [endpoint, 32] {
                let mut rows = rebind_fixture(direction, endpoint, name);
                let at = rows.iter().position(|row| row["id"] == node).unwrap();
                let raw = json!({"mediaType":"audio","mediaSubtype":"raw","rate":48000,"channels":2});
                rows[at]["info"]["params"]["Format"] = json!([raw]);
                for replacement in [None, Some(json!("S24LE")), Some(Value::Null), Some(json!(["S16LE","F32LE"]))] {
                    let mut observed = rows.clone();
                    let old = rebind_pipe(&rebind_graph(&rows), direction, Some(name));
                    observed[at]["info"]["params"]["Format"][0]["format"] = json!("S16LE");
                    let fixed = rebind_graph(&observed);
                    old.check_live_graph(&fixed, old.link.unwrap()).unwrap();
                    old.check_live_graph(&fixed, old.link.unwrap()).unwrap();
                    match replacement {
                        Some(value) => observed[at]["info"]["params"]["Format"][0]["format"] = value,
                        None => { observed[at]["info"]["params"]["Format"] = json!([raw]); }
                    }
                    assert!(old.check_live_graph(&rebind_graph(&observed), old.link.unwrap()).is_err());
                    assert!(!old.signal.verify());
                }
                let mut first = raw.clone(); first["format"] = json!(259);
                let mut second = raw.clone(); second["format"] = json!(260);
                rows[at]["info"]["params"]["Format"] = json!([first, second]);
                assert!(!Signal::default().check_wiring(&rebind_graph(&rows), direction, 32, endpoint).unwrap());
            }
        }
    }
}
