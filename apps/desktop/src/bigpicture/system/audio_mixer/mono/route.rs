//! Pure PipeWire graph receipts and a Linux-only, session-owned playback lease.
//! Never requests a capture device. The loopback inlet is an Audio/Sink
//! (applications write playback samples to it), not an Audio/Source.
//! PipeWire's documented common channel position is MONO, between the
//! stereo inlet and the physical sink's own channel map:
//! https://docs.pipewire.org/page_module_loopback.html
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{NODE_PREFIX as PREFIX, RECEIPT_AGE};
use std::time::{Duration, Instant};
const ROUTE_KEY: &str = "default.audio.sink";
const CONFIGURED_KEY: &str = "default.configured.audio.sink";
const TYPE_JSON: &str = "Spa:String:JSON";

fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
fn serial(v: &Value) -> Option<u64> {
    num(v).filter(|s| *s != 0)
}
fn integer(v: &Value) -> Option<u32> {
    u32::try_from(num(v)?).ok().filter(|v| *v != u32::MAX)
}
fn flag(v: &Value) -> bool {
    v.as_bool() == Some(true) || v.as_str() == Some("true")
}
fn unique<T>(mut it: impl Iterator<Item = T>) -> Option<T> {
    let first = it.next()?;
    it.next().is_none().then_some(first)
}
fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'))
}
fn name_of(v: &Value) -> Option<String> {
    let parsed;
    let obj = if let Some(s) = v.as_str() {
        parsed = serde_json::from_str::<Value>(s).ok()?;
        &parsed
    } else { v };
    let name = obj.get("name")?.as_str()?;
    valid_name(name).then(|| name.to_owned())
}
fn props(row: &Value) -> &Value {
    row.get("props").unwrap_or(&row["info"]["props"])
}
fn id(row: &Value) -> Option<u32> { integer(&row["id"]) }
fn interface(row: &Value, kind: &str) -> bool {
    row["type"].as_str().and_then(|t| t.strip_prefix("PipeWire:Interface:")) == Some(kind)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Authority { core: u64, metadata: u64, manager: u64, pulse: u32 }

#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    id: u32,
    serial: u64,
    name: String,
}
impl Node {
    fn parse(row: &Value) -> Option<Self> {
        let p = props(row);
        let name = p["node.name"].as_str()?;
        if !valid_name(name) { return None; }
        Some(Self { id: id(row)?, serial: serial(&p["object.serial"])?, name: name.into() })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Port {
    id: u32,
    serial: u64,
    channel: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    node: Node,
    device_id: u32,
    device_serial: u64,
    ports: Vec<Port>,
}
impl Target {
    fn channels(&self) -> Vec<String> {
        self.ports.iter().map(|p| p.channel.clone()).collect()
    }
}

struct Graph {
    rows: Vec<Value>,
    authority: Authority,
    default: Option<String>,
    pulse_default: Option<String>,
    configured: Option<String>,
}

impl Graph {
    #[cfg(test)]
    fn parse(raw: &[u8], pulse: u32, pulse_default: &str) -> Option<Self> {
        let sample = Self::sample(raw, pulse, pulse_default)?;
        sample.coherent().then_some(sample)
    }

    #[cfg(test)]
    fn sample(raw: &[u8], pulse: u32, pulse_default: &str) -> Option<Self> {
        Self::sample_with_defaults(raw, pulse, Some(pulse_default))
    }

    fn sample_with_defaults(raw: &[u8], pulse: u32, pulse_default: Option<&str>) -> Option<Self> {
        if raw.len() > 4 * 1024 * 1024 || pulse == 0 || pulse_default.is_some_and(|name| !valid_name(name)) {
            return None;
        }
        let rows: Vec<Value> = serde_json::from_slice(raw).ok()?;
        let core = unique(rows.iter().filter(|r| interface(r,"Core") && id(r) == Some(0)))?;
        let meta = unique(rows.iter().filter(|r| interface(r, "Metadata")
            && props(r)["metadata.name"] == "default"))?;
        let manager_id = integer(&props(meta)["client.id"])?;
        let manager = unique(rows.iter().filter(|r| interface(r, "Client") && id(r) == Some(manager_id)
            && props(r)["application.process.binary"] == "wireplumber"))?;
        let authority = Authority {
            core: serial(&core["info"]["cookie"])?,
            metadata: serial(&props(meta)["object.serial"])?,
            manager: serial(&props(manager)["object.serial"])?,
            pulse,
        };
        let entries = meta["metadata"].as_array()?;
        let get = |key: &str| -> Option<Option<String>> {
            let mut hits = entries.iter().filter(|r| num(&r["subject"]) == Some(0) && r["key"] == key);
            let Some(v) = hits.next() else { return Some(None); };
            if hits.next().is_some() || v["type"] != TYPE_JSON { return None; }
            Some(Some(name_of(&v["value"])?))
        };
        let default = get(ROUTE_KEY)?;
        let configured = get(CONFIGURED_KEY)?;
        // An absent endpoint cannot confirm a route. Preserve the other
        // observation: a named foreign endpoint is still a revocation.
        Some(Self { rows, authority, default, pulse_default: pulse_default.map(str::to_owned), configured })
    }

    fn coherent(&self) -> bool { self.default.is_some() && self.default == self.pulse_default }
    // A reused or torn object number/serial is not an identity. Every
    // authority in the resolved path must have this property, not only nodes.
    fn unique_object(&self, object: u32, birth: u64) -> bool {
        self.rows.iter().filter(|r| id(r) == Some(object)).count() == 1
            && self.rows.iter().filter(|r| serial(&props(r)["object.serial"]) == Some(birth)).count() == 1
    }

    fn node_row(&self, name: &str) -> Option<&Value> {
        let row = unique(self.rows.iter().filter(|r| interface(r,"Node") && props(r)["node.name"] == name))?;
        let n = Node::parse(row)?;
        // A valid idle/suspended sink is legitimate; an explicitly failed or
        // still-creating node is not a current usable output. Older dumps can
        // omit the state, in which case exact links remain the authority.
        if !self.unique_object(n.id, n.serial)
            || row["info"].get("state").is_some_and(|state|
                !matches!(state.as_str(), Some("suspended" | "idle" | "running"))) {
            return None;
        }
        Some(row)
    }
    fn ports(&self, node: u32, input: bool) -> Option<Vec<Port>> {
        let mut result = vec![];
        let mut seen_ids = BTreeSet::new();
        let mut seen_channels = BTreeSet::new();
        for row in self.rows.iter().filter(|r| interface(r,"Port")
            && integer(&props(r)["node.id"]) == Some(node)) {
            let p = props(row);
            let is_input = match p["port.direction"].as_str().or_else(|| row["info"]["direction"].as_str()) {
                Some("in" | "input") => true,
                Some("out" | "output") => false,
                _ => return None,
            };
            if is_input != input { continue; }
            let channel = p["audio.channel"].as_str()?;
            // Only named PCM speaker layouts that PipeWire can remix. No
            // arbitrary AUX/raw IEC958 or unidentified hardware positions.
            if !matches!(channel, "MONO" | "FL" | "FR" | "FC" | "LFE" | "RL" | "RR" | "RC" | "SL" | "SR" | "FLC" | "FRC") {
                return None;
            }
            let port = Port { id: id(row)?, serial: serial(&p["object.serial"])?, channel: channel.into() };
            if !seen_ids.insert(port.id) || !seen_channels.insert(port.channel.clone())
                || !self.unique_object(port.id, port.serial) {
                return None;
            }
            result.push(port);
        }
        if result.is_empty() || result.len() > 8 { return None; }
        result.sort_by_key(|p| p.id);
        Some(result)
    }
    fn bluetooth_duplex(&self, row: &Value, dev: &Value, device_id: u32) -> bool {
        let p = props(row);
        let dp = props(dev);
        for key in ["api.bluez5.profile", "bluez5.profile", "device.profile.name"] {
            for props in [p, dp] {
                if let Some(profile) = props[key].as_str() {
                    let lower = profile.to_ascii_lowercase();
                    let playback_only = (lower.starts_with("a2dp-sink")
                        || lower.starts_with("a2dp_sink")
                        || lower.starts_with("bap-sink")
                        || lower.starts_with("bap_sink"))
                        && !lower.contains("duplex")
                        && !lower.contains("faststream");
                    if !playback_only {
                        return true;
                    }
                }
            }
        }
        self.rows.iter().any(|r| {
            interface(r, "Node")
                && integer(&props(r)["device.id"]) == Some(device_id)
                && !flag(&props(r)["node.virtual"])
                && props(r)["media.class"].as_str().is_some_and(|c| {
                    c == "Audio/Source"
                        || c.starts_with("Audio/Source/")
                        || c == "Audio/Duplex"
                        || c.starts_with("Audio/Duplex/")
                })
        })
    }
    fn physical(&self, name: &str) -> Option<Target> {
        let row = self.node_row(name)?;
        let p = props(row);
        if p["media.class"] != "Audio/Sink" || flag(&p["node.virtual"])
            || flag(&p["node.network"]) || name.starts_with(PREFIX) { return None; }
        let node = Node::parse(row)?;
        let device_id = integer(&p["device.id"])?;
        let dev = unique(self.rows.iter().filter(|r| interface(r,"Device") && id(r) == Some(device_id)))?;
        let dev_props = props(dev);
        if flag(&dev_props["node.network"]) { return None; }
        // A real local ALSA or Bluetooth playback-only device, not a network
        // sink, Bluetooth duplex call profile, or another virtual sink whose
        // output could lead back to our inlet.
        let api = dev_props["device.api"].as_str()?;
        if !matches!(api, "alsa" | "bluez5") { return None; }
        if api == "bluez5" && self.bluetooth_duplex(row, dev, device_id) { return None; }
        let device_serial = serial(&dev_props["object.serial"])?;
        if !self.unique_object(device_id, device_serial) { return None; }
        let ports = self.ports(node.id, true)?;
        let channels = ports.iter().map(|p| p.channel.as_str()).collect::<BTreeSet<_>>();
        if channels != BTreeSet::from(["MONO"]) && !(channels.contains("FL") && channels.contains("FR") && !channels.contains("MONO")) {
            return None;
        }
        Some(Target { node, device_id, device_serial, ports })
    }
    // Wire device Route params are the selected hardware route (not EnumRoute
    // choices or FL/FR graph ports). Never identify a jack by its sink label.
    fn host_port_matches(&self, target: &Target, expected: Option<&str>) -> bool {
        let Some(device) = unique(self.rows.iter().filter(|r| interface(r, "Device")
            && id(r) == Some(target.device_id) && serial(&props(r)["object.serial"]) == Some(target.device_serial)))
            else { return false };
        let Some(routes) = device.pointer("/info/params/Route").and_then(Value::as_array) else { return false };
        if routes.iter().any(|r| !matches!(r["direction"].as_str(), Some("Input" | "Output"))) { return false; }
        let mut outputs = routes.iter().filter(|r| r["direction"] == "Output");
        let Some(name) = expected else { return outputs.next().is_none() };
        let Some(node) = self.node_row(&target.node.name) else { return false };
        let Some(profile_device) = integer(&props(node)["card.profile.device"]) else { return false };
        if outputs.clone().any(|r| integer(&r["device"]).is_none()) { return false; }
        unique(outputs.filter(|r| integer(&r["device"]) == Some(profile_device)))
            .is_some_and(|r| r["name"].as_str() == Some(name) && r["available"].as_str() != Some("no"))
    }

    fn playback_readback(&self, target: &Target, inlet: &Node, outlet: &Node) -> Readback {
        self.playback_probe(target, inlet, outlet, false)
    }

    fn playback_probe(&self, target: &Target, inlet: &Node, outlet: &Node,
        awaiting_default: bool) -> Readback {
        // The owned pair is already proven. Prove the *upstream* side as
        // well: the default is not evidence for an independently routed app.
        let mut nodes = BTreeMap::new();
        let mut hardware = BTreeSet::new();
        let mut players = BTreeSet::new();
        let mut running = BTreeSet::new();
        // A link may retain node numbers while a channel port has been
        // removed or re-enumerated. Validate both ends against this graph,
        // not only the node ids in the link. Count ids and births once so
        // repeated branches through a shared filter remain bounded.
        let mut ports = BTreeMap::new();
        let mut object_counts = BTreeMap::new();
        let mut birth_counts = BTreeMap::new();
        let mut complete = true;
        for row in &self.rows {
            let p = props(row);
            if let Some(object) = id(row) { *object_counts.entry(object).or_insert(0usize) += 1; }
            if let Some(birth) = serial(&p["object.serial"]) { *birth_counts.entry(birth).or_insert(0usize) += 1; }
            if interface(row, "Port") {
                let witness = || {
                    let input = match p["port.direction"].as_str().or_else(|| row["info"]["direction"].as_str()) {
                        Some("in" | "input") => true,
                        Some("out" | "output") => false,
                        _ => return None,
                    };
                    Some((integer(&p["node.id"])?, serial(&p["object.serial"])?, input, flag(&p["port.monitor"])))
                };
                if let Some(object) = id(row) {
                    ports.entry(object).and_modify(|known| *known = None).or_insert_with(witness);
                }
            }
            if !interface(row, "Node") { continue; }
            let player = p["media.class"] == "Stream/Output/Audio";
            let live = row["info"]["state"] == "running";
            let Some(node) = id(row) else {
                if player && live { complete = false; }
                continue;
            };
            nodes.entry(node).and_modify(|known| *known = None).or_insert(Some(row));
            if matches!(p["media.class"].as_str(), Some("Audio/Sink" | "Audio/Duplex"))
                && !flag(&p["node.virtual"]) {
                hardware.insert(node);
            }
            if player && node != outlet.id {
                players.insert(node);
                if live { running.insert(node); }
            }
        }

        // Return the monitor flag only for a uniquely identified current
        // port owned by the endpoint in the link, with the proper direction.
        let current_port = |port: &Value, node: Option<u32>, input: bool| -> Option<bool> {
            let object = integer(port)?;
            let (owner, birth, direction, monitor) = ports.get(&object).copied().flatten()?;
            (node == Some(owner) && direction == input
                && object_counts.get(&object) == Some(&1)
                && birth_counts.get(&birth) == Some(&1)).then_some(monitor)
        };

        let mut outputs: BTreeMap<u32, Vec<&Value>> = BTreeMap::new();
        for link in self.rows.iter().filter(|r| interface(r, "Link")) {
            let info = &link["info"];
            let source = integer(&info["output-node-id"]);
            let sink = integer(&info["input-node-id"]);
            if sink == Some(target.node.id) {
                // While the default write propagates, a player may still
                // feed the previous physical sink. No other sink is expected.
                if source != Some(outlet.id) && !awaiting_default { return Readback::Revoked; }
            } else if sink.is_some_and(|id| hardware.contains(&id)) {
                // Preserve decisive foreign hardware edges even when another
                // destination is torn, regardless of enumeration order.
                return Readback::Revoked;
            }
            if let Some(source) = source {
                outputs.entry(source).or_default().push(info);
            }
        }

        // Follow all witnessed playback branches to the exact inlet. An
        // iterative walk bounds repeated work on shared filters; an unresolved
        // branch or cycle cannot confirm, nor can it mask a definite bypass.
        let mut work: Vec<_> = players.iter().copied()
            .filter(|id| running.contains(id) || outputs.contains_key(id))
            .map(|id| (id, false)).collect();
        let mut visiting = BTreeSet::new();
        let mut done = BTreeSet::new();
        while let Some((node, leave)) = work.pop() {
            if leave {
                visiting.remove(&node);
                done.insert(node);
                continue;
            }
            if done.contains(&node) { continue; }
            if !visiting.insert(node) {
                complete = false;
                continue;
            }
            work.push((node, true));
            let Some(row) = nodes.get(&node).copied().flatten() else {
                complete = false;
                continue;
            };
            let p = props(row);
            let mut has_playback_edge = false;
            for &info in outputs.get(&node).into_iter().flatten() {
                // A monitor tap/capture client is not an audible downstream
                // route and cannot turn a terminal network sink into a relay.
                let source = current_port(&info["output-port-id"], Some(node), false);
                if source == Some(true) { continue; }
                let sink = integer(&info["input-node-id"]);
                let class = sink.and_then(|id| nodes.get(&id).copied().flatten())
                    .and_then(|r| props(r)["media.class"].as_str());
                if matches!(class, Some("Stream/Input/Audio" | "Audio/Source" | "Audio/Source/Virtual")) {
                    continue;
                }
                has_playback_edge = true;
                if source.is_none() || current_port(&info["input-port-id"], sink, true).is_none()
                    || !matches!(info["state"].as_str(), Some("active" | "paused")) {
                    complete = false;
                } else if sink == Some(inlet.id) {
                    continue; // the unique, owned generation checked by pair/owned
                } else if let (Some(next), Some("Audio/Filter" | "Audio/Sink" | "Audio/Duplex"
                    | "Audio/Sink/Virtual" | "Stream/Filter/Audio")) = (sink, class) {
                    work.push((next, false));
                } else {
                    complete = false;
                }
            }
            if !has_playback_edge {
                if matches!(p["media.class"].as_str(), Some("Audio/Sink" | "Audio/Duplex" | "Audio/Sink/Virtual"))
                    && flag(&p["node.network"]) {
                    return Readback::Revoked;
                }
                // A running player with no link or an opaque local filter
                // is insufficient evidence (including during a device move).
                complete = false;
            }
        }
        if complete { Readback::Confirmed } else { Readback::Unavailable }
    }
    fn any_mono(&self) -> bool {
        self.rows.iter().any(|r| interface(r,"Node")
            && props(r)["node.name"].as_str().is_some_and(|n| n.starts_with(PREFIX)))
    }

    fn owned(&self, name: &str, class: &str, group: &str, pid: u32) -> Option<Node> {
        let row = self.node_row(name)?;
        let p = props(row);
        if p["media.class"] != class || p["node.group"] != group { return None; }
        let client = integer(&p["client.id"])?;
        let owner = unique(self.rows.iter().filter(|r| interface(r,"Client") && id(r) == Some(client)))?;
        // Secure server-provided PID, never an application-supplied label.
        if integer(&props(owner)["pipewire.sec.pid"]) != Some(pid) { return None; }
        let owner_serial = serial(&props(owner)["object.serial"])?;
        if !self.unique_object(client, owner_serial) { return None; }
        Node::parse(row)
    }
    fn pair(&self, plan: &Plan, pid: u32, target: &Target) -> Option<(Node,Node)> {
        let inlet = self.owned(&plan.inlet, "Audio/Sink", &plan.group, pid)?;
        let outlet = self.owned(&plan.outlet, "Stream/Output/Audio", &plan.group, pid)?;
        let in_ports = self.ports(inlet.id, true)?;
        if in_ports.iter().map(|p| p.channel.as_str()).collect::<BTreeSet<_>>() != BTreeSet::from(["FL","FR"]) {
            return None;
        }
        let out_ports = self.ports(outlet.id, false)?;
        let out_row = self.node_row(&plan.outlet)?;
        if serial(&props(out_row)["target.object"]) != Some(target.node.serial)
            || !flag(&props(out_row)["node.dont-reconnect"]) { return None; }
        // Trust the actual graph edges, not just process exit or desired port
        // labels. Every physical playback channel gets exactly one matching
        // outlet, and the loopback outlet links nowhere else.
        if out_ports.len() != target.ports.len() { return None; }
        let mut covered = BTreeSet::new();
        for link in self.rows.iter().filter(|r| interface(r,"Link")
            && integer(&r["info"]["output-node-id"]) == Some(outlet.id)) {
            let i = &link["info"];
            if integer(&i["input-node-id"]) != Some(target.node.id)
                || !matches!(i["state"].as_str(), Some("active" | "paused")) { return None; }
            let op = unique(out_ports.iter().filter(|p| Some(p.id) == integer(&i["output-port-id"])))?;
            let ip = unique(target.ports.iter().filter(|p| Some(p.id) == integer(&i["input-port-id"])))?;
            if op.channel != ip.channel || !covered.insert(ip.id) { return None; }
        }
        (covered.len() == target.ports.len()).then_some((inlet,outlet))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Readback {
    Confirmed,
    Unavailable,
    Revoked,
}

/// Classify the independently observed default names before discarding a
/// partial read. A default witness alone never confirms playback links.
fn admit_default_pair(
    wire: Option<&str>, pulse: Option<&str>, inlet: &str, previous: &str, previous_allowed: bool,
) -> Result<(), Readback> {
    let expected = |name: &str| name == inlet || (previous_allowed && name == previous);
    if [wire, pulse].into_iter().flatten().any(|name| !expected(name)) {
        return Err(Readback::Revoked);
    }
    let (Some(wire), Some(pulse)) = (wire, pulse) else {
        return Err(Readback::Unavailable);
    };
    if wire != pulse {
        // Before publishing On, the previous sink and our inlet can
        // legitimately be observed on opposite sides of the write.
        return Err(Readback::Unavailable);
    }
    Ok(())
}

/// A later graph can look identical even after this lease has lost the
/// effective default. Only this lease's successful write may be rolled back,
/// and an observed revocation (or an expired proof) is irreversible.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RestoreAuthority {
    #[default]
    Unpublished,
    Published,
    Retired,
}

impl RestoreAuthority {
    fn published(&mut self) {
        if *self == Self::Unpublished {
            *self = Self::Published;
        }
    }

    fn retire(&mut self) {
        *self = Self::Retired;
    }

    fn observe(&mut self, readback: Readback) -> Readback {
        if readback == Readback::Revoked {
            self.retire();
        }
        readback
    }

    fn permits_probe(self) -> bool {
        self == Self::Published
    }

    // Both the re-probe and the write must fit inside the lease's last
    // verified receipt window. An old matching graph is not fresh authority.
    fn within_window(self, now: Instant, deadline: Instant) -> bool {
        self.permits_probe() && now < deadline
    }

    fn target<'a>(
        self,
        plan: &'a Plan,
        graph: &Graph,
        pid: u32,
        inlet: Option<&Node>,
    ) -> Option<&'a str> {
        (self.permits_probe() && plan.can_restore(graph, pid, inlet))
            .then_some(plan.target.node.name.as_str())
    }

    fn release_target<'a>(
        self, plan: &'a Plan, graph: &Graph, pid: u32,
        inlet: Option<&Node>, outlet: Option<&Node>,
    ) -> Option<&'a str> {
        self.target(plan, graph, pid, inlet)
            .filter(|_| plan.readback(Some(graph), pid, inlet, outlet) == Readback::Confirmed)
    }
}

#[derive(Debug)]
struct Plan {
    // None only in unbound pure graph fixtures; runtime always binds a verified port (including portless).
    physical_port: Option<Option<String>>,
    target: Target,
    authority: Authority,
    configured: Option<String>,
    group: String,
    inlet: String,
    outlet: String,
}
impl Plan {
    fn new(graph: &Graph, unique_token: &str) -> Option<Self> {
        if !graph.coherent() || graph.any_mono() || !valid_name(unique_token) { return None; }
        let target = graph.physical(graph.default.as_deref()?)?;
        let group = format!("{PREFIX}{unique_token}");
        Some(Self {
            physical_port: None, target, authority: graph.authority.clone(), configured: graph.configured.clone(),
            inlet: format!("{group}.in"), outlet: format!("{group}.out"), group,
        })
    }
    fn for_output(graph: &Graph, token: &str, output: &super::PhysicalOutput) -> Option<Self> {
        let mut plan = Self::new(graph, token)?;
        // Pulse indices and Wire node ids are different namespaces. The
        // pinned local server, object.serial, exact native name and selected
        // physical port join the two independent, current observations.
        if graph.authority.pulse != output.target.server.cookie
            || plan.target.node.serial != output.target.serial || plan.target.node.name != output.target.name
            || !graph.host_port_matches(&plan.target, output.port.as_deref()) { return None; }
        plan.physical_port = Some(output.port.clone());
        Some(plan)
    }
    fn same_policy(&self, graph: &Graph) -> bool {
        graph.authority == self.authority && graph.configured == self.configured
    }
    fn readable_probe<'a>(
        &self, sample: Option<&'a Graph>, previous_allowed: bool,
    ) -> Result<&'a Graph, Readback> {
        let graph = sample.ok_or(Readback::Unavailable)?;
        if !self.same_policy(graph) || !self.same_target(graph) {
            return Err(Readback::Revoked);
        }
        admit_default_pair(graph.default.as_deref(), graph.pulse_default.as_deref(),
            &self.inlet, &self.target.node.name, previous_allowed)?;
        Ok(graph)
    }

    fn same_target(&self, graph: &Graph) -> bool {
        graph.physical(&self.target.node.name).as_ref() == Some(&self.target)
            && self.physical_port.as_ref().is_none_or(|port| graph.host_port_matches(&self.target, port.as_deref()))
    }
    fn argv(&self) -> Vec<String> {
        // The loopback common layout is one MONO channel. PipeWire converts
        // both sides to/from that layout. Normalization avoids summed clipping;
        // explicit simple upmix copies front signal to rear instead of using
        // an L-R difference (which would cancel a mono signal). No source or
        // monitor target is specified. Output targets exact object.serial.
        let capture = json!({
            "node.name": self.inlet, "node.group": self.group, "node.link-group": self.group,
            "node.description": "Aurora Mono Audio", "media.class": "Audio/Sink",
            "node.virtual": true, "priority.session": 0, "node.autoconnect": false,
            "audio.channels": 2, "audio.position": ["FL","FR"],
            "stream.dont-remix": false, "channelmix.disable": false, "channelmix.normalize": true,
        });
        let playback = json!({
            "node.name": self.outlet, "node.group": self.group, "node.link-group": self.group,
            "media.class": "Stream/Output/Audio", "target.object": self.target.node.serial.to_string(),
            "node.autoconnect": true, "node.dont-reconnect": true, "node.passive": false,
            "audio.channels": self.target.ports.len(), "audio.position": self.target.channels(),
            "stream.dont-remix": true, "channelmix.disable": false, "channelmix.upmix": true,
            "channelmix.upmix-method": "simple", "channelmix.normalize": true, "channelmix.lfe-cutoff": 150,
        });
        vec!["--name".into(), self.group.clone(), "--group".into(), self.group.clone(),
            "--channels".into(), "1".into(), "--channel-map".into(), "[ MONO ]".into(),
            "--capture-props".into(), capture.to_string(),
            "--playback-props".into(), playback.to_string()]
    }
    fn route_args(name: &str) -> Option<Vec<String>> {
        if !valid_name(name) { return None; }
        // Deliberately write only the effective, transient default sink
        // metadata, not default.configured.* (WirePlumber persists those).
        // No wpctl/pactl setting source/volume, no config file or module in
        // the daemon, no changing policy preferences.
        Some(vec!["-n".into(),"default".into(),"0".into(), ROUTE_KEY.into(),
            json!({"name": name}).to_string(), TYPE_JSON.into()])
    }
    fn readback(
        &self,
        graph: Option<&Graph>,
        pid: u32,
        inlet: Option<&Node>,
        outlet: Option<&Node>,
    ) -> Readback {
        let graph = match self.readable_probe(graph, false) {
            Ok(graph) => graph,
            Err(reason) => return reason,
        };
        if self.same_target(graph) {
            if let Some((i, o)) = graph.pair(self, pid, &self.target) {
                if inlet == Some(&i) && outlet == Some(&o) {
                    return graph.playback_readback(&self.target, &i, &o);
                }
            }
        }
        Readback::Revoked
    }

    fn activation_readback(
        &self,
        graph: Option<&Graph>,
        pid: u32,
        inlet: Option<&Node>,
        outlet: Option<&Node>,
        saw_inlet_default: &mut bool,
    ) -> Readback {
        let Some(graph) = graph else { return Readback::Unavailable };
        let defaults = self.readable_probe(Some(graph), !*saw_inlet_default);
        if matches!(defaults, Err(Readback::Revoked)) { return Readback::Revoked; }
        let (Some(inlet), Some(outlet)) = (inlet, outlet) else { return Readback::Revoked };
        if graph.owned(&self.inlet, "Audio/Sink", &self.group, pid).as_ref() != Some(inlet)
            || graph.owned(&self.outlet, "Stream/Output/Audio", &self.group, pid).as_ref()
                != Some(outlet)
        {
            return Readback::Revoked;
        }
        if defaults.is_err() || graph.default.as_deref() != Some(self.inlet.as_str()) {
            // Old/old and old/inlet are allowed propagation, not evidence
            // that an already observed move to a third output can be undone.
            return match graph.playback_probe(&self.target, inlet, outlet, true) {
                Readback::Revoked => Readback::Revoked,
                _ => Readback::Unavailable,
            };
        }
        *saw_inlet_default = true;
        let playback = graph.playback_readback(&self.target, inlet, outlet);
        if playback == Readback::Revoked || graph.pair(self, pid, &self.target).is_some() {
            playback
        } else {
            // The owned pair can still be settling. An explicit third-party
            // bypass above is decisive, even if an outlet link is also torn.
            Readback::Unavailable
        }
    }

    // The two default aliases can agree after their node has disappeared.
    // Require a current sink witness before declaring the cutover settled,
    // but allow a legitimate external (including virtual) sink without
    // acquiring any authority to change it.
    fn release_settled(&self, graph: Option<&Graph>) -> bool {
        graph.is_some_and(|g| {
            let Some(default) = g.default.as_deref() else { return false };
            g.coherent() && default != self.inlet
                && g.node_row(default).is_some_and(|r| matches!(
                    props(r)["media.class"].as_str(), Some("Audio/Sink" | "Audio/Duplex")))
                && !g.rows.iter().any(|r| {
                    interface(r, "Node") && (props(r)["node.name"] == self.inlet
                        || props(r)["node.name"] == self.outlet)
                })
        })
    }

    fn can_restore(&self, graph: &Graph, pid: u32, published: Option<&Node>) -> bool {
        graph.coherent() && self.same_policy(graph) && self.same_target(graph) && graph.default.as_deref() == Some(self.inlet.as_str())
            && graph.owned(&self.inlet,"Audio/Sink",&self.group,pid)
                .is_some_and(|node| published.is_some_and(|p| *p == node))
    }
}

// Never use this wait to regain restore authority. Reject even a positive
// receipt if the read-only probe finished after the shared deadline.
fn poll_release(remaining: impl Fn() -> Duration, mut settled: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration)) -> bool
{
    while !remaining().is_zero() {
        let cleared = settled();
        let left = remaining();
        if left.is_zero() { break; }
        if cleared { return true; }
        sleep(left.min(Duration::from_millis(40)));
    }
    false
}

#[cfg(target_os = "linux")]
mod runtime {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    static EXCLUSIVE: AtomicBool = AtomicBool::new(false);
    static NEXT: AtomicU64 = AtomicU64::new(1);
    struct Exclusive;
    impl Exclusive {
        fn take() -> Option<Self> {
            EXCLUSIVE.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).ok().map(|_| Self)
        }
    }
    impl Drop for Exclusive { fn drop(&mut self) { EXCLUSIVE.store(false,Ordering::Release); } }

    const DUMP_LIMIT: u64 = 4 * 1024 * 1024;
    const CMD_LIMIT: Duration = Duration::from_millis(700);

    // Fixed absolute programs. A command is executable only by this worker,
    // using fixed grammar above (never a shell or external executable value).
    fn command(path: &'static str) -> Command {
        let mut cmd = Command::new(path);
        cmd.env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null());
        // Runtime client processes must not survive an abrupt Aurora exit.
        let parent = std::process::id();
        // SAFETY: pre_exec does only async-signal-safe libc calls, checks the
        // original parent and does not touch Rust state or any other process.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG,libc::SIGKILL,0,0,0) != 0
                    || libc::getppid() != parent as libc::pid_t {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        cmd
    }
    fn stop(child: &mut Child) -> bool {
        if matches!(child.try_wait(), Ok(Some(_))) { return true; }
        let _ = child.kill(); // exclusively our own Child handle
        let until = Instant::now() + Duration::from_millis(400);
        while Instant::now() < until {
            if matches!(child.try_wait(), Ok(Some(_))) { return true; }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
    fn output(path: &'static str, args: &[String], cap: u64, current: &impl Fn()->bool) -> Option<Vec<u8>> {
        if !current() { return None; }
        // Anonymous private temp file (existing tempfile dependency), not a
        // config or a user file. Avoid an unread stdout pipe blocking child
        // completion. No logs or graph names are persisted or reported.
        let mut f = tempfile::tempfile().ok()?;
        let mut cmd = command(path);
        let mut child = cmd.args(args).stdout(f.try_clone().ok()?).spawn().ok()?;
        let until = Instant::now() + CMD_LIMIT;
        loop {
            if !current() || Instant::now() >= until || !f.metadata().is_ok_and(|m| m.len() <= cap) {
                stop(&mut child);
                return None;
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return None,
                Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {},
                Err(_) => { stop(&mut child); return None; }
            }
        }
        f.seek(SeekFrom::Start(0)).ok()?;
        let mut bytes = vec![];
        f.take(cap + 1).read_to_end(&mut bytes).ok()?;
        (current() && bytes.len() as u64 <= cap).then_some(bytes)
    }
    fn local_peer(want: &super::super::PhysicalOutput) -> Option<String> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let root = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        if !root.is_absolute() { return None; }
        let owner = std::fs::symlink_metadata(&root).ok()?;
        let path = root.join("pulse").join("native");
        let socket = std::fs::symlink_metadata(&path).ok()?;
        (owner.is_dir() && socket.file_type().is_socket() && socket.uid() == owner.uid()
            && socket.dev() == want.target.server.socket_device && socket.ino() == want.target.server.socket_inode)
            .then(|| path.to_str().map(|p| format!("unix:{p}"))).flatten()
    }
    fn observe(peer: &str, current: &impl Fn()->bool) -> Option<Graph> {
        let dump = output("/usr/bin/pw-dump",&["-N".into()],DUMP_LIMIT,current)?;
        let raw = output("/usr/bin/pactl",&["--server".into(),peer.to_owned(),"info".into()],65536,current)?;
        let text = std::str::from_utf8(&raw).ok()?;
        let (pulse, sink, _) = super::super::super::settings_audio_server_info(text)?;
        Graph::sample_with_defaults(&dump,pulse,sink)
    }
    fn set_default(name: &str, current: &impl Fn()->bool) -> bool {
        Plan::route_args(name).is_some_and(|args|
            output("/usr/bin/pw-metadata",&args,65536,current).is_some())
    }

    pub(crate) struct Lease {
        peer: String,
        plan: Plan,
        child: Child,
        inlet: Option<Node>,
        outlet: Option<Node>,
        released: bool,
        restore: RestoreAuthority,
        restore_deadline: Instant,
        _exclusive: Exclusive,
    }
    impl Lease {
        pub(crate) fn activate(want: &super::super::PhysicalOutput, current: &impl Fn()->bool) -> Result<Self, bool> {
            let live = || current() && want.current(Instant::now());
            if !live() { return Err(false); }
            let exclusive = Exclusive::take().ok_or(false)?;
            let peer = local_peer(want).ok_or(false)?;
            let graph = observe(&peer, &live).ok_or(false)?;
            let token = format!("{}-{}", std::process::id(), NEXT.fetch_add(1,Ordering::Relaxed));
            let plan = Plan::for_output(&graph,&token,want).ok_or(false)?;
            if !live() || local_peer(want).as_deref() != Some(peer.as_str()) { return Err(false); }
            let child = command("/usr/bin/pw-loopback").args(plan.argv()).stdout(Stdio::null()).spawn().map_err(|_| false)?;
            let mut lease = Self {
                peer, plan,
                child,
                inlet: None,
                outlet: None,
                released: false,
                restore: RestoreAuthority::default(),
                restore_deadline: Instant::now(),
                _exclusive: exclusive,
            };
            if !lease.start(want, current) { return Err(!lease.release()); }
            Ok(lease)
        }
        fn alive(&mut self) -> bool { matches!(self.child.try_wait(), Ok(None)) }
        fn start(&mut self, want: &super::super::PhysicalOutput, current: &impl Fn()->bool) -> bool {
            let until = Instant::now() + Duration::from_secs(3);
            let pid = self.child.id();
            while current() && Instant::now() < until && self.alive() {
                let sample = observe(&self.peer, current);
                let sample = match self.plan.readable_probe(sample.as_ref(), true) {
                    Ok(graph) => Some(graph),
                    Err(Readback::Revoked) => return false,
                    Err(_) => None,
                };
                if let Some(graph) = sample {
                    if !self.plan.same_target(graph) { return false; }
                    if let Some((inlet,outlet)) = graph.pair(&self.plan,pid,&self.plan.target) {
                        // Do not publish a default over an already-observed
                        // independent output. Ordinary previous-sink playback
                        // can still be waiting for this first write.
                        let mut saw_inlet_default = false;
                        if self.plan.activation_readback(Some(graph), pid, Some(&inlet),
                            Some(&outlet), &mut saw_inlet_default) == Readback::Revoked {
                            return false;
                        }
                        self.inlet = Some(inlet);
                        self.outlet = Some(outlet);
                        if !current() { return false; }
                        if graph.default.as_deref() != Some(self.plan.inlet.as_str()) {
                            if !want.current(Instant::now()) || !set_default(&self.plan.inlet, current) {
                                return false;
                            }
                            self.restore.published();
                        }
                        // Resample only in the original confirmation window.
                        // A proved route change retires this attempt, rather
                        // than allowing a later sample to revive its lease.
                        let confirm_until = Instant::now() + RECEIPT_AGE;
                        self.restore_deadline = confirm_until;
                        let confirm_current = || current() && Instant::now() < confirm_until;
                        while confirm_current() && self.alive() {
                            let observed = observe(&self.peer, &confirm_current);
                            let readback = self.plan.activation_readback(
                                observed.as_ref(), pid, self.inlet.as_ref(), self.outlet.as_ref(),
                                &mut saw_inlet_default,
                            );
                            let readback = self.restore.observe(readback);
                            if Instant::now() >= confirm_until {
                                self.restore.retire();
                                return false;
                            }
                            if !confirm_current() || !self.alive() { return false; }
                            match readback {
                                Readback::Confirmed => {
                                    self.restore_deadline = Instant::now() + RECEIPT_AGE;
                                    return true;
                                }
                                Readback::Revoked => return false,
                                Readback::Unavailable => std::thread::sleep(Duration::from_millis(40)),
                            }
                        }
                        if Instant::now() >= confirm_until {
                            self.restore.retire();
                        }
                        return false;
                    }
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            false
        }
        pub(crate) fn readback(&mut self, current: &impl Fn() -> bool) -> Readback {
            if !current() || !self.alive() {
                return Readback::Revoked;
            }
            let graph = observe(&self.peer, current);
            let readback = self.plan.readback(
                graph.as_ref(), self.child.id(), self.inlet.as_ref(), self.outlet.as_ref(),
            );
            // Preserve any coherent loss even if Off was requested during
            // the same sample. Off itself is not a route revocation.
            let readback = self.restore.observe(readback);
            if !current() || !self.alive() {
                return Readback::Revoked;
            }
            if readback == Readback::Confirmed {
                self.restore_deadline = Instant::now() + RECEIPT_AGE;
            }
            readback
        }

        pub(crate) fn retire_restore(&mut self) {
            self.restore.retire();
        }

        pub(crate) fn release(&mut self) -> bool {
            if self.released { return true; }
            self.released = true;
            let pid = self.child.id();
            // Do not let a later equal-looking snapshot reacquire a revoked
            // write. A lease that did not publish the default owns only its
            // nodes. Healthy Off still revalidates before restoring.
            let authority = self.restore;
            let deadline = self.restore_deadline;
            let fresh = || authority.within_window(Instant::now(), deadline);
            let restored = if fresh() && self.alive() {
                match observe(&self.peer, &fresh) {
                    Some(graph) if fresh() => {
                        self.restore.release_target(&self.plan, &graph, pid,
                            self.inlet.as_ref(), self.outlet.as_ref())
                            .is_none_or(|name| !fresh() || set_default(name, &fresh))
                    }
                    // A probe that exhausts the receipt window has no write
                    // authority. Stop our child and let current session policy
                    // resolve the default; do not revive a past endpoint.
                    _ if !fresh() => true,
                    _ => false,
                }
            } else {
                true
            };
            let stopped = stop(&mut self.child);
            // On physical loss or external change, remove only our node and
            // let normal session policy decide; never redirect to a new sink.
            let until = Instant::now() + Duration::from_millis(1500);
            let remaining = || until.saturating_duration_since(Instant::now());
            let settled = poll_release(remaining,
                || self.plan.release_settled(observe(&self.peer, &|| Instant::now() < until).as_ref()),
                std::thread::sleep);
            restored && stopped && settled
        }
    }
    impl Drop for Lease { fn drop(&mut self) { let _ = self.release(); } }
}

#[cfg(target_os = "linux")]
pub(super) use runtime::Lease;

#[cfg(test)]
mod tests {
    use super::*;
    fn graph_rows() -> Vec<Value> {
        let mut rows = vec![
            json!({"id":0,"type":"PipeWire:Interface:Core","info":{"cookie":16}}),
            json!({"id":2,"type":"PipeWire:Interface:Client","info":{"props":{"object.serial":20,"application.process.binary":"wireplumber"}}}),
            json!({"id":3,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default","object.serial":30,"client.id":2},
                "metadata":[{"subject":0,"key":ROUTE_KEY,"type":TYPE_JSON,"value":{"name":"alsa_output.card.stereo"}},
                {"subject":0,"key":CONFIGURED_KEY,"type":TYPE_JSON,"value":{"name":"alsa_output.card.stereo"}},
                {"subject":0,"key":"default.audio.source","type":TYPE_JSON,"value":{"name":"mic_unused"}}]}),
            json!({"id":4,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":40,"device.api":"alsa"}}}),
            json!({"id":5,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":50,"device.id":4,
                "node.name":"alsa_output.card.stereo","media.class":"Audio/Sink"}}}),
        ];
        for (id,c) in [(6,"FL"),(7,"FR")] {
            rows.push(port(id,5,c,"in"));
        }
        rows
    }
    fn port(id:u32,node:u32,channel:&str,direction:&str) -> Value {
        json!({"id":id,"type":"PipeWire:Interface:Port","info":{"props":{"object.serial":id*10,
            "node.id":node,"port.direction":direction,"audio.channel":channel}}})
    }
    fn graph(rows:&[Value],name:&str) -> Option<Graph> {
        Graph::parse(&serde_json::to_vec(rows).unwrap(),7,name)
    }
    #[test]
    fn w53_m34k_first_graph_cannot_substitute_reused_output_or_active_port() {
        use super::super::PhysicalOutput;
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        let name = "alsa_output.card.stereo";
        let mut rows = graph_rows();
        rows[4]["info"]["props"]["card.profile.device"] = json!(0);
        rows[3]["info"]["params"]["Route"] = json!([{"device":0,"direction":"Output","name":"speaker"}]);
        let target = SettingsAudioTarget { kind: SettingsAudioKind::Output, index: 77, serial: 50,
            name: name.into(), server: SettingsAudioServer { cookie:7, socket_device:1, socket_inode:2 } };
        let witness = PhysicalOutput { target, port:Some("speaker".into()), epoch:0,
            lease: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)), sampled_at: Instant::now() };
        let plan = |r:&[Value], w:&PhysicalOutput| Plan::for_output(&graph(r,name).unwrap(),"fixture",w);
        let original = plan(&rows,&witness).expect("distinct Pulse index and Wire id join by object.serial");
        let mut switched = rows.clone();
        switched[4]["info"]["props"]["object.serial"] = json!(150);
        assert!(plan(&switched,&witness).is_none(), "same name and node number, different birth");
        switched = rows.clone();
        switched[3]["info"]["params"]["Route"][0]["name"] = json!("headphone");
        assert!(plan(&switched,&witness).is_none());
        assert!(!original.same_target(&graph(&switched,name).unwrap()));
        let mut fresh = witness.clone();
        fresh.port = Some("headphone".into());
        assert!(plan(&switched,&fresh).is_some());
        fresh.target.server.cookie += 1;
        assert!(plan(&switched,&fresh).is_none());
        switched[3]["info"]["params"]["Route"] = Value::Null;
        assert!(plan(&switched,&witness).is_none());
        let mut portless = witness.clone();
        portless.port = None;
        assert!(plan(&switched,&portless).is_none(), "unknown is not portless");
        switched[3]["info"]["params"]["Route"] = json!([]);
        assert!(plan(&switched,&portless).is_some());
    }
    fn create(rows:&mut Vec<Value>,plan:&Plan) {
        rows.extend([
            json!({"id":8,"type":"PipeWire:Interface:Client","info":{"props":{"object.serial":80,"pipewire.sec.pid":44}}}),
            json!({"id":9,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":90,"client.id":8,
                "node.name":plan.inlet,"node.group":plan.group,"media.class":"Audio/Sink","node.virtual":true}}}),
            json!({"id":10,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":100,"client.id":8,
                "node.name":plan.outlet,"node.group":plan.group,"media.class":"Stream/Output/Audio",
                "target.object":"50","node.dont-reconnect":true}}}),
            port(11,9,"FL","in"),port(12,9,"FR","in"),port(13,10,"FL","out"),port(14,10,"FR","out"),
            json!({"id":15,"type":"PipeWire:Interface:Link","info":{"output-node-id":10,"output-port-id":13,"input-node-id":5,"input-port-id":6,"state":"active"}}),
            json!({"id":16,"type":"PipeWire:Interface:Link","info":{"output-node-id":10,"output-port-id":14,"input-node-id":5,"input-port-id":7,"state":"paused"}}),
        ]);
        rows[2]["metadata"][0]["value"]["name"] = json!(plan.inlet);
    }
    #[test]
    fn w53_mono_release_waits_for_coherent_default_and_both_nodes() {
        let name = "alsa_output.card.stereo";
        let clean = graph_rows();
        let plan = Plan::new(&graph(&clean, name).unwrap(), "settle").unwrap();
        let mut residual = clean.clone();
        create(&mut residual, &plan);
        residual[2]["metadata"][0]["value"]["name"] = json!(name);
        let mut inlet = residual.clone();
        inlet.retain(|r| props(r)["node.name"] != plan.outlet);
        let mut outlet = residual.clone();
        outlet.retain(|r| props(r)["node.name"] != plan.inlet);
        let mut old_default = clean.clone();
        old_default[2]["metadata"][0]["value"]["name"] = json!(&plan.inlet);
        let mut other = clean.clone();
        other[4]["info"]["props"]["node.name"] = json!("alsa_output.new");
        other[2]["metadata"][0]["value"]["name"] = json!("alsa_output.new");
        let torn = graph(&clean, &plan.inlet);
        assert!(torn.is_none());
        let mut receipts = [torn, Some(graph(&residual, name).unwrap()),
            Some(graph(&inlet, name).unwrap()), Some(graph(&outlet, name).unwrap()),
            Some(graph(&old_default, &plan.inlet).unwrap()),
            Some(graph(&other, "alsa_output.new").unwrap())].into_iter();
        let elapsed = std::cell::Cell::new(0u64);
        assert!(poll_release(|| Duration::from_millis(1500 - elapsed.get()),
            || plan.release_settled(receipts.next().expect("no probe after clearance").as_ref()),
            |step| elapsed.set(elapsed.get() + u64::try_from(step.as_millis()).unwrap())));
        assert_eq!(elapsed.get(), 200);
    }

    #[test]
    fn w53_mono_release_deadline_caps_polling_and_rejects_late_receipt() {
        let elapsed = std::cell::Cell::new(0u64);
        let left = || Duration::from_millis(85u64.saturating_sub(elapsed.get()));
        let mut pauses = Vec::new();
        let mut probes = 0;
        assert!(!poll_release(left, || { probes += 1; false }, |step| {
            let ms = u64::try_from(step.as_millis()).unwrap();
            pauses.push(ms);
            elapsed.set(elapsed.get() + ms);
        }));
        assert_eq!((probes, pauses), (3, vec![40, 40, 5]));
        elapsed.set(0);
        assert!(!poll_release(left, || { elapsed.set(86); true }, |_| panic!("late probe slept")));
        assert!(!poll_release(left, || panic!("expired probe ran"), |_| panic!("expired sleep")));
        elapsed.set(0);
        assert!(poll_release(left, || true, |_| panic!("clean probe slept")));
    }

    #[test]
    fn w50_mono_argv_has_one_common_mono_layout_and_all_physical_output_channels() {
        let mut rows = graph_rows();
        rows.push(port(17,5,"FC","in"));
        rows.push(port(18,5,"RL","in"));
        rows.push(port(19,5,"RR","in"));
        let g = graph(&rows,"alsa_output.card.stereo").unwrap();
        let p = Plan::new(&g,"test").unwrap();
        let args = p.argv();
        assert_eq!(&args[4..8], ["--channels","1","--channel-map","[ MONO ]"]);
        let cap: Value = serde_json::from_str(&args[9]).unwrap();
        let out: Value = serde_json::from_str(&args[11]).unwrap();
        assert_eq!(cap["media.class"],"Audio/Sink");
        assert!(cap.get("target.object").is_none());
        assert_eq!(cap["audio.position"], json!(["FL","FR"]));
        assert_eq!(cap["channelmix.normalize"], true);
        assert_eq!(out["audio.position"], json!(["FL","FR","FC","RL","RR"]));
        assert_eq!(out["target.object"],"50");
        assert_eq!(out["node.dont-reconnect"],true);
        assert_eq!(out["channelmix.upmix-method"],"simple");
        let route = Plan::route_args(&p.inlet).unwrap();
        assert_eq!(&route[..4],["-n","default","0","default.audio.sink"]);
        assert!(!route.iter().any(|s| s.contains("configured") || s.contains("source")));
        assert!(Plan::route_args("--untrusted").is_none());
    }
    #[test]
    fn w50_mono_requires_owned_sink_and_exact_all_channel_playback_links() {
        let mut rows = graph_rows();
        let original = graph(&rows,"alsa_output.card.stereo").unwrap();
        let p = Plan::new(&original,"test").unwrap();
        create(&mut rows,&p);
        let seen = graph(&rows,&p.inlet).unwrap();
        let (inlet,outlet) = seen.pair(&p,44,&p.target).unwrap();
        assert!(p.can_restore(&seen,44,Some(&inlet)));
        assert_eq!(seen.playback_readback(&p.target,&inlet,&outlet), Readback::Confirmed);
        let mut bypass = rows.clone();
        bypass.push(json!({"id":17,"type":"PipeWire:Interface:Link","info":{"output-node-id":777,"output-port-id":778,"input-node-id":5,"input-port-id":6,"state":"active"}}));
        assert_eq!(graph(&bypass,&p.inlet).unwrap().playback_readback(&p.target,&inlet,&outlet), Readback::Revoked);
        assert!(Plan::new(&seen,"second").is_none()); // no stacked loopback
        assert!(seen.pair(&p,45,&p.target).is_none());
        let mut broken = rows.clone();
        broken.pop(); // right channel missing
        assert!(graph(&broken,&p.inlet).unwrap().pair(&p,44,&p.target).is_none());
        broken = rows.clone();
        broken.last_mut().unwrap()["info"]["input-node-id"] = json!(9); // self-routing
        assert!(graph(&broken,&p.inlet).unwrap().pair(&p,44,&p.target).is_none());
        broken = rows.clone();
        broken.last_mut().unwrap()["info"]["input-port-id"] = json!(6); // left channel twice
        assert!(graph(&broken,&p.inlet).unwrap().pair(&p,44,&p.target).is_none());
        broken = rows.clone();
        broken[7]["info"]["props"]["pipewire.sec.pid"] = json!(45);
        assert!(graph(&broken,&p.inlet).unwrap().pair(&p,44,&p.target).is_none());
    }
    #[test]
    fn w52_mono_receipt_retires_if_stereo_media_bypasses_to_another_physical_device() {
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, "alsa_output.card.stereo").unwrap(), "test").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let classify = |r: &[Value]| plan.readback(
            graph(r, &plan.inlet).as_ref(), 44, Some(&inlet), Some(&outlet),
        );
        // A game still feeds the mono inlet; the media player's own stereo
        // ports and gains are not ours. Only passive fixture edges change.
        for (api, name) in [("bluez5", "bluez_output.headset"), ("alsa", "alsa_output.usb-dock")] {
            let mut switched = rows.clone();
            switched.extend([
                json!({"id":20,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":200,"device.api":api}}}),
                json!({"id":21,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":210,"media.class":"Audio/Sink","node.name":name,"device.id":20}}}),
                port(22,21,"FL","in"), port(23,21,"FR","in"),
                json!({"id":24,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":240,"node.name":"game","media.class":"Stream/Output/Audio"}}}),
                json!({"id":25,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":250,"node.name":"player","media.class":"Stream/Output/Audio"}}}),
                port(26,24,"FL","out"), port(27,24,"FR","out"),
                port(28,25,"FL","out"), port(29,25,"FR","out"),
            ]);
            let edge = |id: u32, src: u32, op: u32, dst: u32, ip: u32, state: &str| json!({
                "id":id,"type":"PipeWire:Interface:Link",
                "info":{"output-node-id":src,"output-port-id":op,"input-node-id":dst,"input-port-id":ip,"state":state}
            });
            switched.extend([edge(30,24,26,9,11,"active"), edge(31,24,27,9,12,"active"),
                edge(32,25,28,9,11,"active"), edge(33,25,29,9,12,"active")]);
            assert_eq!(classify(&switched), Readback::Confirmed); // a second idle output is harmless
            for state in ["active", "paused", "negotiating"] {
                let mut split = switched.clone();
                split.truncate(split.len() - 2);
                split.extend([edge(32,25,28,21,22,state), edge(33,25,29,21,23,state)]);
                let mut restore = RestoreAuthority::default();
                restore.published();
                assert_eq!(restore.observe(classify(&split)), Readback::Revoked);
                assert!(!restore.permits_probe()); // no reselect, move or mute on recovery
                assert!(restore.target(&plan,&active,44,Some(&inlet)).is_none());
                let g = graph(&split, &plan.inlet).unwrap();
                let mut saw = true;
                assert_ne!(plan.activation_readback(Some(&g),44,Some(&inlet),Some(&outlet),&mut saw),
                    Readback::Confirmed);
            }
            // After external policy settles and the old lease is gone, only
            // a fresh explicit enable can construct a plan for the new device.
            let mut clean = graph_rows();
            clean.extend_from_slice(&switched[rows.len()..rows.len()+4]);
            clean[2]["metadata"][0]["value"]["name"] = json!(name);
            clean[2]["metadata"][1]["value"]["name"] = json!(name);
            let fresh = Plan::new(&graph(&clean,name).unwrap(),"new-request").unwrap();
            assert_eq!((fresh.target.node.id, fresh.target.device_serial), (21,200));
            assert_ne!(fresh.inlet, plan.inlet);
        }
    }

    #[test]
    fn w52_m28j_mono_withdraws_old_bluetooth_receipt_until_playback_destination_resolves() {
        let bt = "bluez_output.headphones";
        let mut rows = graph_rows();
        rows[2]["metadata"][0]["value"]["name"] = json!(bt);
        rows[2]["metadata"][1]["value"]["name"] = json!(bt);
        rows[3]["info"]["props"]["device.api"] = json!("bluez5");
        rows[4]["info"]["props"]["node.name"] = json!(bt);
        let plan = Plan::new(&graph(&rows, bt).unwrap(), "bt").unwrap();
        create(&mut rows, &plan);
        rows.extend([
            json!({"id":24,"type":"PipeWire:Interface:Node","info":{"props":{
                "object.serial":240,"node.name":"player","media.class":"Stream/Output/Audio"}}}),
            port(25,24,"FL","out"), port(26,24,"FR","out"),
        ]);
        let edge = |id:u32, output:u32, dest:u32, input:u32| json!({
            "id":id,"type":"PipeWire:Interface:Link","info":{"output-node-id":24,
            "output-port-id":output,"input-node-id":dest,"input-port-id":input,"state":"active"}
        });
        rows.extend([edge(27,25,9,11), edge(28,26,9,12)]);
        let old = graph(&rows, &plan.inlet).unwrap();
        let (i,o) = old.pair(&plan, 44, &plan.target).unwrap();
        let classify = |g: &Graph| plan.readback(Some(g), 44, Some(&i), Some(&o));
        let mut authority = RestoreAuthority::default();
        authority.published();
        assert_eq!(authority.observe(classify(&old)), Readback::Confirmed);

        // The player now points elsewhere. Its link can outlive the old
        // destination, or arrive before the built-in sink is enumerated.
        let n = rows.len();
        rows[n-2] = edge(27,25,21,22);
        rows[n-1] = edge(28,26,21,23);
        let torn = graph(&rows, &plan.inlet).unwrap();
        assert_eq!(authority.observe(classify(&torn)), Readback::Unavailable);
        assert!(authority.release_target(&plan, &torn, 44, Some(&i), Some(&o)).is_none());
        let mut saw_inlet = true;
        assert_eq!(plan.activation_readback(Some(&torn),44,Some(&i),Some(&o),&mut saw_inlet),
            Readback::Unavailable);
        // Capture-only or unrelated monitor routing is not player evidence.
        let mut capture = rows.clone();
        let player = capture.iter_mut().find(|r| id(r) == Some(24)).unwrap();
        player["info"]["props"]["media.class"] = json!("Audio/Source");
        assert_eq!(classify(&graph(&capture, &plan.inlet).unwrap()), Readback::Confirmed);

        rows.extend([
            json!({"id":20,"type":"PipeWire:Interface:Device","info":{"props":{
                "object.serial":200,"device.api":"alsa"}}}),
            json!({"id":21,"type":"PipeWire:Interface:Node","info":{"props":{
                "object.serial":210,"device.id":20,"node.name":"alsa_output.builtin","media.class":"Audio/Sink"}}}),
            port(22,21,"FL","in"), port(23,21,"FR","in"),
        ]);
        // A second torn edge must never mask the proved bypass, in either order.
        rows.push(edge(29,25,40,41));
        for _ in 0..2 {
            assert_eq!(authority.observe(classify(&graph(&rows, &plan.inlet).unwrap())), Readback::Revoked);
            rows.reverse();
        }
        assert!(!authority.permits_probe());
        assert!(authority.release_target(&plan, &old, 44, Some(&i), Some(&o)).is_none());
    }

    #[test]
    fn m29yr_mono_active_track_cannot_confirm_foreign_virtual_sink_or_gap() {
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, "alsa_output.card.stereo").unwrap(), "coverage").unwrap();
        create(&mut rows, &plan);
        let prepared = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = prepared.pair(&plan, 44, &plan.target).unwrap();
        let node = |id: u32, class: &str, state: &str| json!({
            "id":id, "type":"PipeWire:Interface:Node", "info":{
                "state":state,"props":{"object.serial":id*10,"node.name":format!("fixture-{id}"),"media.class":class}
            }
        });
        let edge = |id:u32, src:u32, op:u32, dst:u32, ip:u32| json!({
            "id":id,"type":"PipeWire:Interface:Link","info":{
                "state":"active","output-node-id":src,"output-port-id":op,"input-node-id":dst,"input-port-id":ip
            }
        });
        let verify = |rows:&[Value], expected| {
            for reverse in [false, true] {
                let mut sample = rows.to_vec();
                if reverse { sample.reverse(); }
                let g = graph(&sample, &plan.inlet).unwrap();
                assert_eq!(plan.readback(Some(&g),44,Some(&inlet),Some(&outlet)), expected);
                let mut saw = false;
                assert_eq!(plan.activation_readback(Some(&g),44,Some(&inlet),Some(&outlet),&mut saw), expected);
                assert!(saw);
                assert_eq!(g.rows.iter().find(|r| id(r)==Some(24)).unwrap()
                    ["info"]["params"]["Props"][0]["channelVolumes"], json!([0.25,0.75]));
            }
        };

        let mut game = node(24,"Stream/Output/Audio","running");
        game["info"]["params"]["Props"] = json!([{"channelVolumes":[0.25,0.75]}]);
        let mut network = node(50,"Audio/Sink","running");
        network["info"]["props"]["node.virtual"] = json!(true);
        network["info"]["props"]["node.network"] = json!(true);
        rows.extend([game, node(25,"Stream/Output/Audio","running"),
            port(26,24,"FL","out"),port(27,24,"FR","out"),port(28,25,"FL","out"),port(29,25,"FR","out"),
            edge(30,24,26,9,11),edge(31,24,27,9,12),
            network,port(51,50,"FL","in"),port(52,50,"FR","in"),
            node(60,"Stream/Output/Audio","idle"),node(61,"Audio/Source","running"),
            node(62,"Stream/Input/Audio","running"),edge(63,61,64,62,65)]);
        verify(&rows, Readback::Unavailable); // A is good, B is running but temporarily unlinked.
        let mut quiet = rows.clone();
        quiet.iter_mut().find(|r| id(r)==Some(25)).unwrap()["info"]["state"] = json!("idle");
        verify(&quiet, Readback::Confirmed); // no audible B route while idle is not a gap
        let mut current = rows.clone();
        current.extend([edge(32,25,28,9,11),edge(33,25,29,9,12)]);
        verify(&current, Readback::Confirmed);
        let mut bypass = rows.clone();
        bypass.extend([edge(32,25,28,50,51),edge(33,25,29,50,52)]);
        verify(&bypass, Readback::Revoked); // no dangling edge needed to prove the foreign output
        let mut tapped = bypass.clone();
        let mut monitor = port(53,50,"FL","out");
        monitor["info"]["props"]["port.monitor"] = json!(true);
        tapped.extend([monitor,edge(54,50,53,9,11)]);
        verify(&tapped, Readback::Revoked); // a copied monitor signal is not the playback route
        bypass.push(edge(34,25,28,404,405));
        verify(&bypass, Readback::Revoked); // a torn edge cannot mask the other destination
        let mut authority = RestoreAuthority::default();
        authority.published();
        let g = graph(&bypass,&plan.inlet).unwrap();
        authority.observe(plan.readback(Some(&g),44,Some(&inlet),Some(&outlet)));
        let recovered = graph(&current,&plan.inlet).unwrap();
        assert!(authority.release_target(&plan,&recovered,44,Some(&inlet),Some(&outlet)).is_none());

        // A local intermediate with authoritative links into this inlet is
        // neither a bypass nor a reason to retire the lease.
        let mut relay = rows.clone();
        relay.extend([node(70,"Audio/Filter","running"),port(71,70,"FL","in"),port(72,70,"FL","out"),
            port(73,70,"FR","in"),port(74,70,"FR","out"),
            edge(75,25,28,70,71),edge(76,25,29,70,73),edge(77,70,72,9,11),edge(78,70,74,9,12)]);
        verify(&relay, Readback::Confirmed);
        let mut settling = relay.clone();
        settling.last_mut().unwrap()["info"]["state"] = json!("negotiating");
        verify(&settling, Readback::Unavailable);
        relay.push(edge(79,70,72,70,71)); // cyclic/insufficient proof
        verify(&relay, Readback::Unavailable);
    }

    #[test]
    fn w52_mono_readback_distinguishes_torn_sample_from_route_revocation() {
        let mut rows = graph_rows();
        let original = graph(&rows, "alsa_output.card.stereo").unwrap();
        let plan = Plan::new(&original, "test").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let classify = |observation: Option<&Graph>| {
            plan.readback(observation, 44, Some(&inlet), Some(&outlet))
        };
        assert_eq!(classify(Some(&active)), Readback::Confirmed);
        let torn = graph(&rows, "alsa_output.card.stereo");
        assert!(torn.is_none());
        assert_eq!(classify(torn.as_ref()), Readback::Unavailable);
        assert_eq!(classify(Some(&active)), Readback::Confirmed);
        assert_eq!(classify(Some(&original)), Readback::Revoked);

        rows[4]["info"]["props"]["object.serial"] = json!(500);
        let replaced = graph(&rows, &plan.inlet).unwrap();
        assert_eq!(classify(Some(&replaced)), Readback::Revoked);
    }

    #[test]
    fn w52_mono_activation_waits_for_original_default_and_exact_links_only() {
        let mut rows = graph_rows();
        let original_name = "alsa_output.card.stereo";
        let plan = Plan::new(&graph(&rows, original_name).unwrap(), "test").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let mut saw_inlet = false;
        let mut poll = |g| plan.activation_readback(g, 44, Some(&inlet), Some(&outlet), &mut saw_inlet);
        let torn = graph(&rows, original_name);
        assert!(torn.is_none());
        assert_eq!(poll(torn.as_ref()), Readback::Unavailable);
        let mut before = rows.clone();
        before[2]["metadata"][0]["value"]["name"] = json!(original_name);
        let before = graph(&before, original_name).unwrap();
        assert_eq!(poll(Some(&before)), Readback::Unavailable);
        assert_eq!(poll(Some(&before)), Readback::Unavailable); // duplicate observation
        let mut settling = rows.clone();
        settling.pop(); // Same owned endpoint/default, one playback link not ready.
        let settling = graph(&settling, &plan.inlet).unwrap();
        assert_eq!(poll(Some(&settling)), Readback::Unavailable);
        assert_eq!(poll(Some(&before)), Readback::Revoked); // Reverted after inlet was observed.
        let mut fresh_attempt = false;
        assert_eq!(
            plan.activation_readback(Some(&active), 44, Some(&inlet), Some(&outlet), &mut fresh_attempt),
            Readback::Confirmed
        );
        assert!(fresh_attempt);
    }

    #[test]
    fn w52_m24t_headset_route_refuses_failed_or_ambiguous_output_and_torn_other_sink() {
        let mut rows = graph_rows();
        let original = "alsa_output.card.stereo";
        let plan = Plan::new(&graph(&rows, original).unwrap(), "headset-receipt").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan,44,&plan.target).unwrap();
        let classify = |r: &[Value]| plan.readback(graph(r,&plan.inlet).as_ref(),44,Some(&inlet),Some(&outlet));
        for state in ["idle", "suspended", "running"] {
            let mut same = rows.clone();
            same[4]["info"]["state"] = json!(state);
            assert_eq!(classify(&same), Readback::Confirmed);
        }
        let mut failures = Vec::new();
        for index in [4, 8, 9] {
            let mut failed = rows.clone();
            failed[index]["info"]["state"] = json!("error");
            failures.push(failed);
        }
        let mut creating = rows.clone();
        creating[4]["info"]["state"] = json!("creating");
        failures.push(creating);
        let mut unknown_state = rows.clone();
        unknown_state[4]["info"]["state"] = json!(0);
        failures.push(unknown_state);
        let mut duplicate_device = rows.clone();
        duplicate_device.push(json!({"id":66,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":40,"device.api":"bluez5"}}}));
        failures.push(duplicate_device);
        let mut duplicate_port = rows.clone();
        duplicate_port.push(json!({"id":66,"type":"PipeWire:Interface:Port","info":{"props":{"object.serial":60,"node.id":77,"port.direction":"in","audio.channel":"FL"}}}));
        failures.push(duplicate_port);
        let mut duplicate_owner = rows.clone();
        duplicate_owner.push(json!({"id":66,"type":"PipeWire:Interface:Client","info":{"props":{"object.serial":80,"pipewire.sec.pid":999}}}));
        failures.push(duplicate_owner);
        let mut torn_sink = rows.clone();
        torn_sink.push(json!({"id":66,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":660,
            "node.name":"bluez_output.headset","media.class":"Audio/Sink","device.id":67}}}));
        assert_eq!(classify(&torn_sink), Readback::Confirmed); // idle unresolved endpoint alone is not a bypass
        torn_sink.push(json!({"id":68,"type":"PipeWire:Interface:Link","info":{
            "output-node-id":77,"output-port-id":78,"input-node-id":66,"input-port-id":69,"state":"paused"}}));
        failures.push(torn_sink);
        for failed in failures {
            let mut authority = RestoreAuthority::default();
            authority.published();
            assert_eq!(authority.observe(classify(&failed)), Readback::Revoked);
            assert!(authority.release_target(&plan,&active,44,Some(&inlet),Some(&outlet)).is_none());
        }
        // A fresh user request can bind the new output after the retired nodes
        // are gone; it never inherits the old plan or touches speaker gains.
        let mut next = graph_rows();
        next[2]["metadata"][0]["value"]["name"] = json!("bluez_output.headset");
        next[2]["metadata"][1]["value"]["name"] = json!("bluez_output.headset");
        next[3]["info"]["props"]["device.api"] = json!("bluez5");
        next[3]["info"]["props"]["object.serial"] = json!(400);
        next[4]["info"]["props"]["node.name"] = json!("bluez_output.headset");
        next[4]["info"]["props"]["object.serial"] = json!(500);
        let next = Plan::new(&graph(&next,"bluez_output.headset").unwrap(),"new-headset").unwrap();
        assert_eq!(next.target.node.serial,500);
        assert_eq!(next.target.device_serial,400);
        assert_ne!(next.inlet,plan.inlet);
        assert!(!Plan::route_args(&next.inlet).unwrap().iter().any(|arg|
            arg.contains("volume") || arg.contains("mute") || arg.contains("configured")));
    }

    #[test]
    fn w52_mono_activation_rejects_switched_default_and_bluetooth_replacement() {
        let mut rows = graph_rows();
        let bt_name = "bluez_output.fixture.stereo";
        rows[2]["metadata"][0]["value"]["name"] = json!(bt_name);
        rows[2]["metadata"][1]["value"]["name"] = json!(bt_name);
        rows[3]["info"]["props"]["device.api"] = json!("bluez5");
        rows[4]["info"]["props"]["node.name"] = json!(bt_name);
        let plan = Plan::new(&graph(&rows, bt_name).unwrap(), "bt").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();

        let mut switched = rows.clone();
        switched[2]["metadata"][0]["value"]["name"] = json!("other_output");
        let switched = graph(&switched, "other_output").unwrap();
        let mut unplugged = rows.clone();
        unplugged.remove(4);
        let unplugged = graph(&unplugged, &plan.inlet).unwrap();
        let mut replugged = rows.clone();
        replugged[3]["info"]["props"]["object.serial"] = json!(400);
        let replugged = graph(&replugged, &plan.inlet).unwrap();

        for observed in [&switched, &unplugged, &replugged] {
            let mut saw_inlet = false;
            assert_eq!(
                plan.activation_readback(Some(observed), 44, Some(&inlet), Some(&outlet), &mut saw_inlet),
                Readback::Revoked
            );
            assert!(!plan.can_restore(observed, 44, Some(&inlet)));
        }
    }

    #[test]
    fn w53_m42l_default_pair_requires_current_two_sided_evidence() {
        let old = "alsa_output.speakers";
        let inlet = "aurora.accessibility.mono.44-1.in";
        let bt = "bluez_output.headset";
        let headset = "alsa_output.headset";
        for foreign in [bt, headset] {
            for (wire, pulse) in [(foreign, inlet), (inlet, foreign), (old, foreign), (foreign, old)] {
                for initial in [true, false] {
                    assert_eq!(admit_default_pair(Some(wire), Some(pulse), inlet, old, initial), Err(Readback::Revoked));
                }
            }
        }
        for (wire, pulse) in [(old, inlet), (inlet, old)] {
            assert_eq!(admit_default_pair(Some(wire), Some(pulse), inlet, old, true), Err(Readback::Unavailable));
            assert_eq!(admit_default_pair(Some(wire), Some(pulse), inlet, old, false), Err(Readback::Revoked));
        }
        assert_eq!(admit_default_pair(Some(old), Some(old), inlet, old, true), Ok(()));
        assert_eq!(admit_default_pair(Some(old), Some(old), inlet, old, false), Err(Readback::Revoked));
        assert_eq!(admit_default_pair(Some(inlet), Some(inlet), inlet, old, false), Ok(()));
    }

    #[test]
    fn w53_m42l_split_default_revokes_the_old_mono_lease_before_an_equal_return() {
        let mut rows = graph_rows();
        let previous = "alsa_output.card.stereo";
        let plan = Plan::new(&graph(&rows, previous).unwrap(), "split-default").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let sample = |rows: &[Value], pulse_default: &str| {
            Graph::sample(&serde_json::to_vec(rows).unwrap(), 7, pulse_default).unwrap()
        };
        let foreign = "bluez_output.headset.stereo";
        let pulse_led = sample(&rows, foreign);
        let mut wire_rows = rows.clone();
        wire_rows[2]["metadata"][0]["value"]["name"] = json!(foreign);
        let wire_led = sample(&wire_rows, &plan.inlet);
        let propagating = sample(&rows, previous);
        let activation = |probe: &Graph, saw: &mut bool| {
            plan.activation_readback(Some(probe), 44, Some(&inlet), Some(&outlet), saw)
        };

        // Normal propagation uses these two exact endpoints only. A split
        // initial observation cannot create a new plan or publish On.
        let mut saw = false;
        assert_eq!(activation(&propagating, &mut saw), Readback::Unavailable);
        assert!(!saw && Plan::new(&propagating, "unproven").is_none());
        assert_eq!(activation(&active, &mut saw), Readback::Confirmed);
        assert!(saw);
        assert_eq!(activation(&propagating, &mut saw), Readback::Revoked);

        for split in [&pulse_led, &wire_led] {
            assert_eq!(activation(split, &mut false), Readback::Revoked);
            let mut authority = RestoreAuthority::default();
            authority.published();
            assert_eq!(
                authority.observe(plan.readback(Some(split), 44, Some(&inlet), Some(&outlet))),
                Readback::Revoked,
            );
            // The later graph can equal the original receipt bit for bit.
            // It cannot turn the revoked lease into a rollback write.
            assert_eq!(plan.readback(Some(&active), 44, Some(&inlet), Some(&outlet)), Readback::Confirmed);
            authority.published();
            assert_eq!(authority.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)), None);
        }

        let mut healthy = RestoreAuthority::default();
        healthy.published();
        assert_eq!(healthy.observe(plan.readback(None, 44, Some(&inlet), Some(&outlet))), Readback::Unavailable);
        assert_eq!(healthy.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)), Some(previous));

        // A fresh action on a real local single-channel layout retains a
        // separate exact physical link, not the departed stereo lease.
        let mut mono_rows = graph_rows();
        let mono = "alsa_output.handheld.mono";
        mono_rows[2]["metadata"][0]["value"]["name"] = json!(mono);
        mono_rows[2]["metadata"][1]["value"]["name"] = json!(mono);
        mono_rows[4]["info"]["props"]["node.name"] = json!(mono);
        mono_rows[4]["info"]["props"]["object.serial"] = json!(550);
        mono_rows.retain(|r| id(r) != Some(6) && id(r) != Some(7));
        mono_rows.push(port(6, 5, "MONO", "in"));
        let fresh = Plan::new(&graph(&mono_rows, mono).unwrap(), "fresh-mono").unwrap();
        assert_eq!(fresh.target.channels(), vec!["MONO"]);
        assert_ne!(fresh.inlet, plan.inlet);
        assert!(!plan.release_settled(Some(&sample(&mono_rows, foreign))));
        assert!(plan.release_settled(graph(&mono_rows, mono).as_ref()));
    }

    #[test]
    fn w52_mono_lost_default_cannot_regain_rollback_through_equal_later_graph() {
        let mut rows = graph_rows();
        let original_name = "alsa_output.card.stereo";
        let plan = Plan::new(&graph(&rows, original_name).unwrap(), "rollback").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let mut authority = RestoreAuthority::default();

        // Session policy selected the inlet, but not through our write.
        assert!(plan.can_restore(&active, 44, Some(&inlet)));
        assert!(authority.target(&plan, &active, 44, Some(&inlet)).is_none());
        authority.published();
        assert!(authority.target(&plan, &active, 44, None).is_none());
        assert_eq!(authority.target(&plan, &active, 44, Some(&inlet)), Some(original_name));

        let mut external = rows.clone();
        external[2]["metadata"][0]["value"]["name"] = json!("another_output");
        let external = graph(&external, "another_output").unwrap();
        assert_eq!(
            authority.observe(plan.readback(Some(&external), 44, Some(&inlet), Some(&outlet))),
            Readback::Revoked
        );
        // A -> B -> A. Even a fully equal graph cannot revive the old write.
        assert_eq!(plan.readback(Some(&active), 44, Some(&inlet), Some(&outlet)), Readback::Confirmed);
        authority.published();
        assert!(authority.target(&plan, &active, 44, Some(&inlet)).is_none());
    }

    #[test]
    fn w52_mono_replaced_endpoint_or_expired_proof_releases_without_writing_default() {
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, "alsa_output.card.stereo").unwrap(), "expiry").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let mut expired = RestoreAuthority::default();
        expired.published();
        // A torn read may recover once inside the original receipt window.
        assert_eq!(expired.observe(plan.readback(None, 44, Some(&inlet), Some(&outlet))),
                   Readback::Unavailable);
        assert!(expired.target(&plan, &active, 44, Some(&inlet)).is_some());
        expired.retire();
        assert!(expired.target(&plan, &active, 44, Some(&inlet)).is_none());

        let mut replaced = RestoreAuthority::default();
        replaced.published();
        rows[4]["info"]["props"]["object.serial"] = json!(500);
        let replacement = graph(&rows, &plan.inlet).unwrap();
        assert_eq!(
            replaced.observe(plan.readback(Some(&replacement), 44, Some(&inlet), Some(&outlet))),
            Readback::Revoked
        );
        assert!(replaced.target(&plan, &active, 44, Some(&inlet)).is_none());
    }

    #[test]
    fn w52_mono_release_probe_never_reacquires_expired_default() {
        let mut rows = graph_rows();
        let original_name = "alsa_output.card.stereo";
        let plan = Plan::new(&graph(&rows, original_name).unwrap(), "release").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let mut authority = RestoreAuthority::default();
        let at = Instant::now();
        let deadline = at + RECEIPT_AGE;
        assert!(!authority.within_window(at, deadline));
        authority.published();
        assert!(authority.within_window(at, deadline));
        assert_eq!(authority.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)), Some(original_name));
        // A manual per-app output change after the last poll but before Off's
        // final probe cannot restore the old default, despite owned inlet.
        let mut bypass = rows.clone();
        bypass.push(json!({"id":17,"type":"PipeWire:Interface:Link","info":{
            "output-node-id":777,"output-port-id":778,"input-node-id":5,"input-port-id":6,"state":"active"}}));
        let bypass = graph(&bypass, &plan.inlet).unwrap();
        assert!(authority.target(&plan, &bypass, 44, Some(&inlet)).is_some());
        assert!(authority.release_target(&plan, &bypass, 44, Some(&inlet), Some(&outlet)).is_none());
        // Off was requested with a current receipt, but a slow final probe
        // consumes the remaining authority. Same graph cannot authorize write.
        assert!(authority.within_window(deadline - std::time::Duration::from_millis(1), deadline));
        assert!(!authority.within_window(deadline, deadline));
        assert!(!authority.within_window(deadline + RECEIPT_AGE, deadline));
        authority.retire();
        assert!(!authority.within_window(at, deadline));
        assert!(authority.target(&plan, &active, 44, Some(&inlet)).is_none());
    }

    #[test]
    fn m53z_partial_default_cutover_cannot_revive_mono_rollback_or_old_track() {
        use super::super::MixerRouteFence;
        use super::super::super::{parse_pulse_stream_sample, PulseTrackOwner};
        use super::super::super::route_change::lost_proven_tracks;

        let previous = "alsa_output.card.stereo";
        let bt = "bluez_output.fixture.stereo";
        let wired = "alsa_output.dock.stereo";
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, previous).unwrap(), "44-1").unwrap();
        create(&mut rows, &plan);
        for (device, node, api, name) in [(20,21,"bluez5",bt), (30,31,"alsa",wired)] {
            rows.push(json!({"id":device,"type":"PipeWire:Interface:Device","info":{"props":{
                "object.serial":device*10,"device.api":api}}}));
            rows.push(json!({"id":node,"type":"PipeWire:Interface:Node","info":{"props":{
                "object.serial":node*10,"device.id":device,"node.name":name,"media.class":"Audio/Sink",
                "api.bluez5.profile":"a2dp-sink"}}}));
            rows.extend([port(node+1,node,"FL","in"), port(node+2,node,"FR","in")]);
        }
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();
        let readback = |g: Option<&Graph>| plan.readback(g, 44, Some(&inlet), Some(&outlet));
        assert_eq!(readback(Some(&active)), Readback::Confirmed);

        let pulse = |sink, sink_serial, gain: u32, muted| {
            let mute = if muted { "yes" } else { "no" };
            let native = gain * 65536 / 100;
            let raw = format!("Sink Input #41\nSink: {sink}\nMute: {mute}\nChannel Map: mono\nVolume: mono: {native} / {gain}% / 0 dB\nProperties:\n\t\tapplication.name = \"Game\"\n\t\tpipewire.sec.pid = \"101\"\n\t\tobject.serial = \"410\"\n");
            let mut parsed = parse_pulse_stream_sample(&raw);
            parsed.streams[0].pulse_receipt.as_mut().unwrap().track_owner = Some(PulseTrackOwner {
                daemon_cookie: 7, process_start: 1001, sink_serial,
            });
            parsed
        };
        let old = pulse(9, 90, 25, false);
        let manual = pulse(9, 90, 75, true);
        let assert_manual = |s: &super::super::super::AppAudioStream| {
            assert_eq!(s.observed_pulse_volume(), Some(75));
            assert_eq!(s.observed_pulse_mute(), Some(true));
        };
        assert_manual(&manual.streams[0]);
        assert!(!lost_proven_tracks(&old.streams, &manual.streams).any(),
            "changing gain and mute on the same track is not a cutover");

        // A valid Wire snapshot loses just the effective default entry while
        // Pulse positively reports the Bluetooth switch. A late equal-looking
        // graph cannot give the previous activation its rollback write back.
        let sample = |rows: &[Value], pulse_default| {
            Graph::sample(&serde_json::to_vec(rows).unwrap(), 7, pulse_default)
        };
        let mut absent = rows.clone();
        absent[2]["metadata"].as_array_mut().unwrap().remove(0);
        let gap = sample(&absent, &plan.inlet);
        assert_eq!(readback(gap.as_ref()), Readback::Unavailable);
        let moved = sample(&absent, bt);
        let mut authority = RestoreAuthority::default();
        authority.published();
        assert_eq!(authority.observe(readback(moved.as_ref())), Readback::Revoked);
        assert_eq!(authority.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)), None);

        // Mirror the transition with a wired endpoint positively observed by
        // Wire and no usable Pulse default; neither side alone proves On.
        let mut wire_led = rows.clone();
        wire_led[2]["metadata"][0]["value"]["name"] = json!(wired);
        let no_pulse = |rows: &[Value]| {
            let info = "Server Name: PulseAudio (on PipeWire)\nCookie: 0000:0007\n";
            let (cookie, sink, _) = super::super::super::settings_audio_server_info(info).unwrap();
            Graph::sample_with_defaults(&serde_json::to_vec(rows).unwrap(), cookie, sink)
        };
        for same in [&rows, &absent] {
            let partially_known = no_pulse(same);
            assert_eq!(readback(partially_known.as_ref()), Readback::Unavailable);
            assert!(Plan::new(partially_known.as_ref().unwrap(), "44-2").is_none());
            assert!(!plan.release_settled(partially_known.as_ref()));
        }
        let mut wire_authority = RestoreAuthority::default();
        wire_authority.published();
        let wired_observation = no_pulse(&wire_led);
        assert_eq!(wire_authority.observe(readback(wired_observation.as_ref())), Readback::Revoked);
        assert_eq!(wire_authority.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)), None);
        assert_eq!(plan.activation_readback(wired_observation.as_ref(), 44, Some(&inlet), Some(&outlet), &mut false),
            Readback::Revoked);

        let mut teardown = rows.clone();
        teardown.retain(|r| !id(r).is_some_and(|id| (8..=16).contains(&id)));
        let mut no_effective_default = teardown.clone();
        no_effective_default[2]["metadata"].as_array_mut().unwrap().remove(0);
        assert!(!plan.release_settled(no_pulse(&no_effective_default).as_ref()),
            "removing both mono nodes does not make a missing default coherent");
        let mut fence = MixerRouteFence::default();
        let t = Instant::now();
        assert!(fence.current(t));
        fence.begin(1, t + Duration::from_millis(1));
        assert!(!fence.current(t + Duration::from_millis(2)));
        let bluetooth = pulse(21, 210, 75, true);
        let wired_track = pulse(31, 310, 75, true);
        for (from, to, output, at) in [
            (&manual, &bluetooth, bt, t + Duration::from_millis(3)),
            (&bluetooth, &wired_track, wired, t + Duration::from_millis(6)),
        ] {
            teardown[2]["metadata"][0]["value"]["name"] = json!(output);
            let restored = sample(&teardown, output).unwrap();
            assert!(plan.release_settled(Some(&restored)));
            assert_eq!(lost_proven_tracks(&from.streams, &to.streams).lost_ids, BTreeSet::from([41]));
            assert!(!from.streams[0].pulse_receipt.unwrap().same_track(to.streams[0].pulse_receipt.unwrap()));
            assert_manual(&to.streams[0]);
            fence.settle(1, at);
            assert!(!fence.current(at - Duration::from_millis(1)));
            assert_eq!(fence.settled_cutover(at), Some(at));
            fence.begin(1, at + Duration::from_millis(1));
        }
        // An old Pulse track timestamp is never current merely because the
        // later route and stream fields are again equal.
        assert!(!fence.current(t));
        let ready = t + Duration::from_millis(9);
        fence.settle(1, ready);
        assert!(!fence.current(t));
        assert!(fence.current(ready));
    }


    #[test]
    fn w52_mono_per_app_manual_levels_follow_actual_sink_after_release() {
        use super::super::super::parse_pulse_stream_sample;
        fn row(index: u32, sink: u32, object: u64, pid: u32, left: u32, right: u32, mute: &str, name: &str, group: &str) -> String {
            format!("Sink Input #{index}\n    Sink: {sink}\n    Mute: {mute}\n    Channel Map: front-left,front-right\n    Volume: front-left: {left} / {}% / 0.00 dB, front-right: {right} / {}% / 0.00 dB\n    Properties:\n        object.serial = \"{object}\"\n        pipewire.sec.pid = \"{pid}\"\n        node.name = \"{name}\"\n        node.group = \"{group}\"\n        application.name = \"fixture\"\n", left * 100 / 65536, right * 100 / 65536)
        }
        let verify = |raw: &str, sink: u32, level: u8, muted: bool| {
            let sample = parse_pulse_stream_sample(raw);
            assert_eq!(sample.streams.len(), 2);
            let game = sample.streams.iter().find(|s| s.stream_id == "41").unwrap();
            let player = sample.streams.iter().find(|s| s.stream_id == "42").unwrap();
            assert_eq!(game.pulse_receipt.unwrap().sink, sink);
            assert_eq!(game.observed_pulse_volume(), Some(level));
            assert_eq!(game.observed_pulse_mute(), Some(muted));
            assert_eq!(player.observed_pulse_volume(), Some(25));
            assert_eq!(player.observed_pulse_mute(), Some(true));
            assert_eq!(sample.gains.len(), 2);
        };
        let sample = |sink, gain, mute| -> String {
            let mut text = row(41, sink, 410, 101, gain, gain, mute, "game", "game");
            text.push_str(row(42, sink, 420, 102, 16384, 16384, "yes", "player", "player").as_str());
            text
        };
        verify(&sample(5, 32768, "no"), 5, 50, false);
        // Mono inlet is a routing node, not a third independently mutable app.
        let mut active = sample(9, 32768, "no");
        active.push_str(row(43, 5, 430, 44, 65536, 65536, "no",
            "aurora.accessibility.mono.44-1.out", "aurora.accessibility.mono.44-1").as_str());
        verify(&active, 9, 50, false);
        // Explicit user adjustment while routed via mono is actual data, not
        // an activation-time volume/mute snapshot to replay at Off.
        verify(&sample(9, 49152, "yes"), 9, 75, true);
        verify(&sample(21, 49152, "yes"), 21, 75, true);
        let args = Plan::route_args("alsa_output.card.stereo").unwrap();
        assert_eq!(&args[..4], ["-n", "default", "0", ROUTE_KEY]);
        assert!(!args.iter().any(|arg| arg.contains("volume") || arg.contains("mute") || arg.contains("configured")));
    }

    #[test]
    fn w50_mono_rollback_never_overrides_external_choice_replacement_or_torn_default() {
        let mut rows = graph_rows();
        let original = graph(&rows,"alsa_output.card.stereo").unwrap();
        let p = Plan::new(&original,"test").unwrap();
        create(&mut rows,&p);
        let active = graph(&rows,&p.inlet).unwrap();
        let (inlet,_) = active.pair(&p,44,&p.target).unwrap();
        assert!(p.can_restore(&active,44,Some(&inlet)));
        let changed = |i: usize, k: &str, value: Value| {
            let mut r = rows.clone(); r[i]["info"]["props"][k] = value; r
        };
        for r in [changed(4,"object.serial",json!(55)), changed(3,"object.serial",json!(99)),
            changed(8,"object.serial",json!(999)), changed(7,"pipewire.sec.pid",json!(111))] {
            assert!(!p.can_restore(&graph(&r,&p.inlet).unwrap(),44,Some(&inlet)));
        }
        let mut external = rows.clone();
        external[2]["metadata"][0]["value"]["name"] = json!("new_output");
        assert!(graph(&external,&p.inlet).is_none()); // Pulse disagrees
        assert!(!p.can_restore(&graph(&external,"new_output").unwrap(),44,Some(&inlet)));
        let mut policy = rows.clone();
        policy[2]["metadata"][1]["value"]["name"] = json!("another_choice");
        assert!(!p.can_restore(&graph(&policy,&p.inlet).unwrap(),44,Some(&inlet)));
        let mut reboot = rows.clone();
        reboot[0]["info"]["cookie"] = json!(17);
        assert!(!p.can_restore(&graph(&reboot,&p.inlet).unwrap(),44,Some(&inlet)));
        let mut duplicate = rows.clone();
        let same = duplicate[2]["metadata"][0].clone();
        duplicate[2]["metadata"].as_array_mut().unwrap().push(same);
        assert!(graph(&duplicate,&p.inlet).is_none());
    }

    #[test]
    fn w52_m27l_mono_distinguishes_network_bluetooth_duplex_and_hardware_mono() {
        // 1. Network audio sinks are never local physical playback targets.
        let mut net_api = graph_rows();
        net_api[2]["metadata"][0]["value"]["name"] = json!("raop_sink.living_room");
        net_api[3]["info"]["props"]["device.api"] = json!("raop");
        net_api[4]["info"]["props"]["node.name"] = json!("raop_sink.living_room");
        assert!(Plan::new(&graph(&net_api, "raop_sink.living_room").unwrap(), "net-api").is_none());

        let mut net_flag = graph_rows();
        net_flag[4]["info"]["props"]["node.network"] = json!(true);
        assert!(Plan::new(&graph(&net_flag, "alsa_output.card.stereo").unwrap(), "net-flag").is_none());

        // 2. Bluetooth A2DP playback-only is allowed, while Bluetooth duplex
        // (HFP/HSP profile, BAP duplex, FastStream, Audio/Duplex, or companion
        // capture source on the same bluez5 device) is rejected.
        let bt_name = "bluez_output.headset.1";
        let bt_base = || {
            let mut rows = graph_rows();
            rows[2]["metadata"][0]["value"]["name"] = json!(bt_name);
            rows[2]["metadata"][1]["value"]["name"] = json!(bt_name);
            rows[3]["info"]["props"]["device.api"] = json!("bluez5");
            rows[4]["info"]["props"]["node.name"] = json!(bt_name);
            rows
        };
        let mut a2dp = bt_base();
        a2dp[4]["info"]["props"]["api.bluez5.profile"] = json!("a2dp-sink-ldac");
        let a2dp_plan = Plan::new(&graph(&a2dp, bt_name).unwrap(), "bt-a2dp").unwrap();
        create(&mut a2dp, &a2dp_plan);
        let a2dp_active = graph(&a2dp, &a2dp_plan.inlet).unwrap();
        let (inlet, outlet) = a2dp_active.pair(&a2dp_plan, 44, &a2dp_plan.target).unwrap();

        for profile in ["headset-head-unit", "headset-head-unit-msbc", "bap-duplex", "a2dp-sink-faststream"] {
            let mut hfp = bt_base();
            hfp[4]["info"]["props"]["api.bluez5.profile"] = json!(profile);
            hfp.retain(|r| id(r) != Some(6) && id(r) != Some(7));
            hfp.push(port(6, 5, "MONO", "in"));
            assert!(Plan::new(&graph(&hfp, bt_name).unwrap(), "bt-hfp").is_none(), "profile {profile} must be rejected");
        }
        let mut bt_duplex_class = bt_base();
        bt_duplex_class[4]["info"]["props"]["media.class"] = json!("Audio/Duplex");
        assert!(Plan::new(&graph(&bt_duplex_class, bt_name).unwrap(), "bt-duplex-class").is_none());

        let mut bt_companion_mic = bt_base();
        bt_companion_mic.push(json!({"id":20,"type":"PipeWire:Interface:Node","info":{"props":{
            "object.serial":200,"device.id":4,"node.name":"bluez_input.headset.1","media.class":"Audio/Source"}}}));
        assert!(Plan::new(&graph(&bt_companion_mic, bt_name).unwrap(), "bt-mic").is_none());

        // Switching an active A2DP mono route into Bluetooth duplex revokes
        // readback and permanently retires rollback authority.
        let mut switched_to_hfp = a2dp.clone();
        switched_to_hfp[4]["info"]["props"]["api.bluez5.profile"] = json!("headset-head-unit-msbc");
        let mut authority = RestoreAuthority::default();
        authority.published();
        assert_eq!(
            authority.observe(a2dp_plan.readback(
                graph(&switched_to_hfp, &a2dp_plan.inlet).as_ref(), 44, Some(&inlet), Some(&outlet)
            )),
            Readback::Revoked
        );
        assert!(authority.release_target(&a2dp_plan, &a2dp_active, 44, Some(&inlet), Some(&outlet)).is_none());

        // 3. Local ALSA hardware mono speaker is distinct from BT duplex and
        // network audio: switching from stereo mono to it revokes the old
        // route (never carries over On), while a fresh explicit enable can
        // bind its MONO port.
        let mut hw_mono = graph_rows();
        hw_mono[2]["metadata"][0]["value"]["name"] = json!("alsa_output.handheld.mono");
        hw_mono[2]["metadata"][1]["value"]["name"] = json!("alsa_output.handheld.mono");
        hw_mono[4]["info"]["props"]["node.name"] = json!("alsa_output.handheld.mono");
        hw_mono[4]["info"]["props"]["object.serial"] = json!(550);
        hw_mono.retain(|r| id(r) != Some(6) && id(r) != Some(7));
        hw_mono.push(port(6, 5, "MONO", "in"));
        let hw_mono_graph = graph(&hw_mono, "alsa_output.handheld.mono").unwrap();
        assert_eq!(
            a2dp_plan.readback(Some(&hw_mono_graph), 44, Some(&inlet), Some(&outlet)),
            Readback::Revoked
        );
        let mono_plan = Plan::new(&hw_mono_graph, "hw-mono").unwrap();
        assert_eq!(mono_plan.target.channels(), vec!["MONO"]);
        let out: Value = serde_json::from_str(&mono_plan.argv()[11]).unwrap();
        assert_eq!(out["audio.position"], json!(["MONO"]));
    }

    #[test]
    fn w52_m27l_mono_same_name_switch_and_reconnect_prevent_stale_writeback() {
        let same_name = "alsa_output.usb-dac.stereo";
        let mut rows = graph_rows();
        rows[2]["metadata"][0]["value"]["name"] = json!(same_name);
        rows[2]["metadata"][1]["value"]["name"] = json!(same_name);
        rows[4]["info"]["props"]["node.name"] = json!(same_name);
        let original = graph(&rows, same_name).unwrap();
        let plan = Plan::new(&original, "dac-1").unwrap();
        create(&mut rows, &plan);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet, outlet) = active.pair(&plan, 44, &plan.target).unwrap();

        // Simultaneous duplicate same-name sink: ambiguous, revokes and blocks restore.
        let mut dup = rows.clone();
        dup.push(json!({"id":30,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":300,"device.api":"alsa"}}}));
        dup.push(json!({"id":31,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":310,"device.id":30,
            "node.name":same_name,"media.class":"Audio/Sink"}}}));
        let mut dup_auth = RestoreAuthority::default();
        dup_auth.published();
        assert_eq!(
            dup_auth.observe(plan.readback(graph(&dup, &plan.inlet).as_ref(), 44, Some(&inlet), Some(&outlet))),
            Readback::Revoked
        );
        assert!(dup_auth.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)).is_none());

        // Sequential same-name replacement (second identical USB DAC):
        // old route must not write back default.audio.sink to the new device.
        let mut swapped = rows.clone();
        swapped[3]["info"]["props"]["object.serial"] = json!(410);
        swapped[4]["info"]["props"]["object.serial"] = json!(510);
        let mut swap_auth = RestoreAuthority::default();
        swap_auth.published();
        assert_eq!(
            swap_auth.observe(plan.readback(graph(&swapped, &plan.inlet).as_ref(), 44, Some(&inlet), Some(&outlet))),
            Readback::Revoked
        );
        assert!(!plan.can_restore(&graph(&swapped, &plan.inlet).unwrap(), 44, Some(&inlet)));
        assert!(swap_auth.release_target(&plan, &active, 44, Some(&inlet), Some(&outlet)).is_none());

        // Once the retired loopback nodes are gone, a fresh explicit request
        // immediately binds the new same-name device with its own serials.
        let mut fresh_rows = graph_rows();
        fresh_rows[2]["metadata"][0]["value"]["name"] = json!(same_name);
        fresh_rows[2]["metadata"][1]["value"]["name"] = json!(same_name);
        fresh_rows[3]["info"]["props"]["object.serial"] = json!(410);
        fresh_rows[4]["info"]["props"]["node.name"] = json!(same_name);
        fresh_rows[4]["info"]["props"]["object.serial"] = json!(510);
        let fresh_plan = Plan::new(&graph(&fresh_rows, same_name).unwrap(), "dac-2").unwrap();
        assert_eq!((fresh_plan.target.device_serial, fresh_plan.target.node.serial), (410, 510));
        assert_ne!(fresh_plan.inlet, plan.inlet);
    }
    #[test]
    fn m44g_playback_switch_checks_both_live_ports_before_confirming_rollback() {
        let previous = "alsa_output.card.stereo";
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, previous).unwrap(), "track-cutover").unwrap();
        create(&mut rows, &plan);
        rows.extend([
            json!({"id":24,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{
                "object.serial":240,"node.name":"left-right-player","media.class":"Stream/Output/Audio"}}}),
            port(25,24,"FL","out"), port(26,24,"FR","out"),
            json!({"id":27,"type":"PipeWire:Interface:Link","info":{"state":"active","output-node-id":24,
                "output-port-id":25,"input-node-id":9,"input-port-id":11}}),
            json!({"id":28,"type":"PipeWire:Interface:Link","info":{"state":"active","output-node-id":24,
                "output-port-id":26,"input-node-id":9,"input-port-id":12}}),
            json!({"id":29,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{
                "object.serial":290,"node.name":"other-player","media.class":"Stream/Output/Audio"}}}),
            port(30,29,"FR","out"),
        ]);
        let active = graph(&rows, &plan.inlet).unwrap();
        let (inlet,outlet) = active.pair(&plan,44,&plan.target).unwrap();
        let classify = |g:&Graph| plan.readback(Some(g),44,Some(&inlet),Some(&outlet));
        assert_eq!(classify(&active), Readback::Confirmed);
        let mut restore = RestoreAuthority::default();
        restore.published();
        assert_eq!(restore.release_target(&plan,&active,44,Some(&inlet),Some(&outlet)),Some(previous));
        // During the channel switch, a link's retained node number alone cannot
        // prove that its port still exists or belongs to that node/direction.
        for (key, wrong) in [("input-port-id",999),("input-port-id",6),
                              ("output-port-id",999),("output-port-id",30),
                              ("output-port-id",11)] {
            let mut torn = rows.clone();
            torn.iter_mut().find(|r| id(r)==Some(28)).unwrap()["info"][key] = json!(wrong);
            for reverse in [false,true] {
                if reverse { torn.reverse(); }
                let sample = graph(&torn,&plan.inlet).unwrap();
                assert_eq!(restore.observe(classify(&sample)),Readback::Unavailable, "{key}={wrong}");
                assert!(restore.release_target(&plan,&sample,44,Some(&inlet),Some(&outlet)).is_none());
                let mut saw = true;
                assert_eq!(plan.activation_readback(Some(&sample),44,Some(&inlet),Some(&outlet),&mut saw),Readback::Unavailable);
            }
        }
        // Duplicate object birth/number and a borrowed monitor marker must
        // neither prove the channel route nor hide a torn playback branch.
        let mut ambiguous = rows.clone();
        ambiguous.push(port(26,29,"FL","out"));
        let mut reused_birth = rows.clone();
        let mut reused = port(32,29,"FL","out");
        reused["info"]["props"]["object.serial"] = json!(260);
        reused_birth.push(reused);
        let mut borrowed_monitor = rows.clone();
        borrowed_monitor.iter_mut().find(|r| id(r)==Some(30)).unwrap()["info"]["props"]["port.monitor"] = json!(true);
        borrowed_monitor.iter_mut().find(|r| id(r)==Some(28)).unwrap()["info"]["output-port-id"] = json!(30);
        for torn in [ambiguous,reused_birth,borrowed_monitor] {
            let sample = graph(&torn,&plan.inlet).unwrap();
            assert_eq!(restore.observe(classify(&sample)),Readback::Unavailable);
            assert!(restore.release_target(&plan,&sample,44,Some(&inlet),Some(&outlet)).is_none());
        }
        // A current re-enumeration of a new FR output is allowed; no stale
        // generation can authorize rollback to a removed or changed default.
        let mut newer = rows.clone();
        newer.retain(|r| id(r)!=Some(26));
        newer.push(port(31,24,"FR","out"));
        newer.iter_mut().find(|r| id(r)==Some(28)).unwrap()["info"]["output-port-id"] = json!(31);
        let recovered = graph(&newer,&plan.inlet).unwrap();
        assert_eq!(restore.observe(classify(&recovered)),Readback::Confirmed);
        assert_eq!(restore.release_target(&plan,&recovered,44,Some(&inlet),Some(&outlet)),Some(previous));
        let mut removed = newer.clone();
        removed.retain(|r| id(r)!=Some(5));
        assert_eq!(restore.observe(classify(&graph(&removed,&plan.inlet).unwrap())),Readback::Revoked);
        assert!(restore.release_target(&plan,&recovered,44,Some(&inlet),Some(&outlet)).is_none());
        let mut hot_switch = RestoreAuthority::default();
        hot_switch.published();
        let foreign = "alsa_output.usb-new";
        let mut switched = newer.clone();
        switched[2]["metadata"][0]["value"]["name"] = json!(foreign);
        let split = Graph::sample(&serde_json::to_vec(&switched).unwrap(),7,&plan.inlet).unwrap();
        assert_eq!(hot_switch.observe(classify(&split)),Readback::Revoked);
        assert!(hot_switch.release_target(&plan,&recovered,44,Some(&inlet),Some(&outlet)).is_none());
    }

    #[test]
    fn m46l_activation_does_not_reacquire_a_replaced_mono_node_while_defaults_propagate() {
        let previous = "alsa_output.card.stereo";
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, previous).unwrap(), "replug").unwrap();
        create(&mut rows, &plan);
        let current = graph(&rows, &plan.inlet).unwrap();
        let (i, o) = current.pair(&plan, 44, &plan.target).unwrap();
        let sample = |wire: &str, pulse: &str, replaced: Option<u32>| {
            let mut rows = rows.clone();
            rows[2]["metadata"][0]["value"]["name"] = json!(wire);
            if let Some(object) = replaced {
                let node = rows.iter_mut().find(|r| id(r) == Some(object)).unwrap();
                node["info"]["props"]["object.serial"] = json!(987);
            }
            Graph::sample(&serde_json::to_vec(&rows).unwrap(), 7, pulse).unwrap()
        };
        let poll = |g: &Graph| {
            plan.activation_readback(Some(g), 44, Some(&i), Some(&o), &mut false)
        };
        for (wire, pulse) in [(previous, plan.inlet.as_str()), (plan.inlet.as_str(), previous)] {
            assert_eq!(poll(&sample(wire, pulse, None)), Readback::Unavailable);
            for object in [i.id, o.id] {
                // Both labels and the child PID still match. The node birth no longer does.
                let changed = sample(wire, pulse, Some(object));
                let mut restore = RestoreAuthority::default();
                restore.published();
                assert_eq!(restore.observe(poll(&changed)), Readback::Revoked);
                assert_eq!(poll(&current), Readback::Confirmed); // late otherwise-good sample
                assert!(restore.release_target(&plan, &current, 44, Some(&i), Some(&o)).is_none());
            }
        }
    }

    #[test]
    fn m46l_independent_playback_switch_retires_a_pending_default_without_moving_the_stream() {
        let previous = "alsa_output.card.stereo";
        let mut rows = graph_rows();
        let plan = Plan::new(&graph(&rows, previous).unwrap(), "foreign-output").unwrap();
        create(&mut rows, &plan);
        let current = graph(&rows, &plan.inlet).unwrap();
        let (i, o) = current.pair(&plan, 44, &plan.target).unwrap();
        rows.extend([
            json!({"id":20,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":200,"device.api":"alsa"}}}),
            json!({"id":21,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":210,
                "device.id":20,"media.class":"Audio/Sink","node.name":"alsa_output.dock"}}}),
            port(22,21,"FL","in"), port(23,21,"FR","in"),
            json!({"id":24,"type":"PipeWire:Interface:Node","info":{"state":"running",
                "props":{"object.serial":240,"media.class":"Stream/Output/Audio","node.name":"player"},
                "params":{"Props":[{"mute":false,"channelVolumes":[0.25,0.75]}]}}}),
            port(25,24,"FL","out"), port(26,24,"FR","out"),
        ]);
        let sample = |dest: u32, ports: [u32;2], wire: &str, pulse: &str| {
            let mut rows = rows.clone();
            rows[2]["metadata"][0]["value"]["name"] = json!(wire);
            for (index, port) in ports.into_iter().enumerate() {
                rows.push(json!({"id":30+index,"type":"PipeWire:Interface:Link","info":{
                    "state":"active","output-node-id":24,"output-port-id":25+index,
                    "input-node-id":dest,"input-port-id":port}}));
            }
            Graph::sample(&serde_json::to_vec(&rows).unwrap(), 7, pulse).unwrap()
        };
        let poll = |g: &Graph| {
            plan.activation_readback(Some(g), 44, Some(&i), Some(&o), &mut false)
        };
        let late = sample(i.id, [11,12], &plan.inlet, &plan.inlet);
        assert_eq!(poll(&late), Readback::Confirmed);
        for (wire, pulse) in [(previous, previous), (previous, plan.inlet.as_str()),
            (plan.inlet.as_str(), previous)] {
            let old = sample(plan.target.node.id, [6,7], wire, pulse);
            assert_eq!(poll(&old), Readback::Unavailable); // player has not migrated yet
            let foreign = sample(21, [22,23], wire, pulse);
            let mut restore = RestoreAuthority::default();
            restore.published();
            assert_eq!(restore.observe(poll(&foreign)), Readback::Revoked);
            assert!(restore.release_target(&plan, &late, 44, Some(&i), Some(&o)).is_none());
            assert_eq!(foreign.node_row("player").unwrap()["info"]["params"]["Props"][0],
                json!({"mute":false,"channelVolumes":[0.25,0.75]}));
        }
    }


    #[test]
    fn m55z_reselect_requires_current_default_node_and_retires_old_command() {
        use super::super::PhysicalOutput;
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        use std::sync::{Arc, atomic::{AtomicBool,Ordering}};
        let a="alsa_output.card.stereo";
        let b="alsa_output.dock.stereo";
        let mut rows=graph_rows();
        rows[3]["info"]["params"]["Route"]=json!([]);
        rows.extend([
            json!({"id":20,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":200,"device.api":"alsa"},"params":{"Route":[]}}}),
            json!({"id":21,"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":210,"device.id":20,"media.class":"Audio/Sink","node.name":b}}}),
            port(22,21,"FL","in"),port(23,21,"FR","in"),
        ]);
        let at=Instant::now();
        let witness=|name:&str,serial,index,epoch| PhysicalOutput {
            target:SettingsAudioTarget {kind:SettingsAudioKind::Output,index,serial,name:name.into(),
                server:SettingsAudioServer {cookie:7,socket_device:1,socket_inode:2}},
            port:None,epoch,lease:Arc::new(AtomicBool::new(true)),sampled_at:at,
        };
        let wa=witness(a,50,70,1);
        let pa=Plan::for_output(&graph(&rows,a).unwrap(),"44-1",&wa).unwrap();
        create(&mut rows,&pa);
        let late_a=graph(&rows,&pa.inlet).unwrap();
        let (i,o)=late_a.pair(&pa,44,&pa.target).unwrap();
        use super::super::{MixerRouteFence, State, MonoFailure};
        let mut state=State::default();
        let mut fence=MixerRouteFence::default();
        assert!(state.request_if_current(state.snapshot(at),true,at));
        let rev_a=state.revision;
        assert!(state.confirm(rev_a,at));
        let shown_a=state.snapshot(at);
        let mut auth=RestoreAuthority::default();
        auth.published();
        assert_eq!(auth.observe(pa.readback(Some(&late_a),44,Some(&i),Some(&o))),Readback::Confirmed);
        wa.lease.store(false,Ordering::Release);
        let mut switched=rows.clone();
        switched[2]["metadata"][0]["value"]["name"]=json!(b);
        let split=Graph::sample(&serde_json::to_vec(&switched).unwrap(),7,&pa.inlet).unwrap();
        assert_eq!(auth.observe(pa.readback(Some(&split),44,Some(&i),Some(&o))),Readback::Revoked);
        assert!(auth.release_target(&pa,&late_a,44,Some(&i),Some(&o)).is_none());
        assert!(!wa.current(at));
        let cut=at+Duration::from_millis(1);
        fence.begin(1,cut);
        assert!(state.suspend_receipt(rev_a));
        let pending=state.snapshot(cut);
        assert!(!pending.enabled && pending.pending);
        assert!(!state.request_if_current(shown_a,false,cut));
        assert!(!state.request_if_current(pending,true,cut));
        assert!(!fence.current(at));
        // Both default names still echo B, but the dock node vanished.
        // A matching pair of stale aliases is not settlement.
        let mut torn=switched.clone();
        torn.retain(|r| !matches!(id(r),Some(8..=16)|Some(21..=23)));
        let missing=graph(&torn,b).unwrap();
        assert!(!pa.release_settled(Some(&missing)));
        let mut clean=switched.clone();
        clean.retain(|r| !matches!(id(r),Some(8..=16)));
        let gb=graph(&clean,b).unwrap();
        assert!(pa.release_settled(Some(&gb)));
        let elapsed=std::cell::Cell::new(0u64);
        let mut probes=[&missing,&gb].into_iter();
        assert!(poll_release(|| Duration::from_millis(1500-elapsed.get()),
            || pa.release_settled(probes.next()),
            |step| elapsed.set(elapsed.get()+step.as_millis() as u64)));
        assert_eq!(elapsed.get(),40, "must not settle before the real default returns");
        let settled=cut+Duration::from_millis(40);
        state.finish_release(rev_a,Some(MonoFailure::Readback));
        fence.settle(1,settled);
        assert!(!state.confirm(rev_a,settled));
        assert!(!fence.current(cut));
        assert!(fence.current(settled));
        assert!(state.request_if_current(state.snapshot(settled),true,settled));
        let rev_b=state.revision;
        assert!(!state.request_if_current(state.snapshot(settled),true,settled));
        assert!(state.confirm(rev_b,settled));
        let shown_b=state.snapshot(settled);
        state.finish_release(rev_a,Some(MonoFailure::Cleanup));
        assert_eq!(state.snapshot(settled),shown_b);
        let mut virtual_sink=clean.clone();
        virtual_sink.iter_mut().find(|r| id(r)==Some(21)).unwrap()["info"]["props"]["node.virtual"]=json!(true);
        let gv=graph(&virtual_sink,b).unwrap();
        assert!(pa.release_settled(Some(&gv)));
        assert!(Plan::new(&gv,"44-foreign").is_none());
        let mut ambiguous=clean.clone();
        let mut duplicate=ambiguous.iter().find(|r| id(r)==Some(21)).unwrap().clone();
        duplicate["id"]=json!(30);
        duplicate["info"]["props"]["object.serial"]=json!(300);
        ambiguous.push(duplicate);
        assert!(!pa.release_settled(graph(&ambiguous,b).as_ref()));
        let wb=witness(b,210,71,2);
        assert!(Plan::for_output(&gb,"44-2",&wa).is_none());
        let pb=Plan::for_output(&gb,"44-2",&wb).unwrap();
        let props_b:Value=serde_json::from_str(&pb.argv()[11]).unwrap();
        assert_eq!(props_b["target.object"],"210");
        assert_eq!(serde_json::from_str::<Value>(&Plan::route_args(&pb.inlet).unwrap()[4]).unwrap()["name"],pb.inlet);
        // Fast return to A rejects the B target and retired A lease.
        wb.lease.store(false,Ordering::Release);
        clean[2]["metadata"][0]["value"]["name"]=json!(a);
        let ga=graph(&clean,a).unwrap();
        assert!(Plan::for_output(&ga,"44-3",&wb).is_none());
        let wa2=witness(a,50,70,3);
        assert!(!wa.same_route(&wa2));
        let fresh=Plan::for_output(&ga,"44-3",&wa2).unwrap();
        let props_a:Value=serde_json::from_str(&fresh.argv()[11]).unwrap();
        assert_eq!(props_a["target.object"],"50");
        assert_ne!(fresh.inlet,pa.inlet);
        assert_ne!(fresh.inlet,pb.inlet);
        let returned=settled+Duration::from_millis(1);
        fence.begin(1,returned);
        assert!(state.suspend_receipt(rev_b));
        state.finish_release(rev_b,Some(MonoFailure::Readback));
        fence.settle(1,returned);
        assert!(!state.request_if_current(shown_b,false,returned));
        assert!(state.request_if_current(state.snapshot(returned),true,returned));
        let rev_a2=state.revision;
        assert!(state.confirm(rev_a2,returned));
        let shown_a2=state.snapshot(returned);
        assert_ne!(shown_a2.input_epoch,shown_a.input_epoch);
        assert!(!state.confirm(rev_a,returned));
        assert!(!state.confirm(rev_b,returned));
        assert!(!state.request_if_current(shown_a,false,returned));
        assert!(state.request_if_current(shown_a2,false,returned));
        assert!(auth.release_target(&pa,&late_a,44,Some(&i),Some(&o)).is_none());
    }

}
