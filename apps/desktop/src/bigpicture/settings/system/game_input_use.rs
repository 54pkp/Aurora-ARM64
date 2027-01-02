//! Passive evidence for the in-game input picker. These observations can only
//! veto an already-authorized Settings route; they never grant microphone access.
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

/// A queued request keeps its particular idle interval, not a reusable boolean.
#[derive(Default)]
pub(super) struct IdleInterval(Option<Arc<AtomicBool>>);

impl IdleInterval {
    pub(super) fn observe(&mut self, call: bool, scoped_call: bool, recorder_idle: bool) {
        if call || scoped_call || !recorder_idle {
            self.revoke();
        } else if self.0.is_none() {
            self.0 = Some(Arc::new(AtomicBool::new(true)));
        }
    }

    pub(super) fn ticket(&self) -> Option<Arc<AtomicBool>> { self.0.clone() }

    pub(super) fn revoke(&mut self) {
        if let Some(ticket) = self.0.take() { ticket.store(false, Ordering::Release); }
    }
}

impl Drop for IdleInterval {
    fn drop(&mut self) { self.revoke(); }
}

/// Pulse source-outputs do not enumerate native PipeWire capture clients.
/// Use the existing bounded pw-dump from the same observation, not a second
/// device probe. Suspended input streams and direct links from sources are not
/// idle: routing them could change a call before its next audio packet.
pub(super) fn capture_idle(pulse: Option<bool>, dump: Option<&[u8]>) -> Option<bool> {
    use serde_json::Value;
    use std::collections::BTreeSet;
    if pulse != Some(true) { return pulse; }
    let raw = dump.filter(|v| !v.is_empty() && v.len() <= 4 * 1024 * 1024)?;
    let rows: Vec<Value> = serde_json::from_slice(raw).ok()?;
    let mut core = false;
    let mut sources = BTreeSet::new();
    let mut known = BTreeSet::new();
    let mut link_origins = Vec::new();
    for row in &rows {
        match row.get("type")?.as_str()? {
            "PipeWire:Interface:Core" => {
                if core || row.get("id")?.as_u64()? != 0 { return None; }
                core = true;
            }
            "PipeWire:Interface:Node" => {
                let id = row.get("id")?.as_u64()?;
                if id == 0 || !known.insert(id) { return None; }
                let props = row.pointer("/info/props")?.as_object()?;
                match props.get("media.class").and_then(Value::as_str) {
                    Some(kind) if kind == "Stream/Input/Audio" || kind.starts_with("Stream/Input/Audio/") => return Some(false),
                    Some(kind) if kind == "Audio/Source" || kind.starts_with("Audio/Source/") ||
                        kind == "Audio/Duplex" || kind.starts_with("Audio/Duplex/") => { sources.insert(id); }
                    Some("Stream/Input") | Some("") => return None,
                    Some(_) => {}
                    None if props.get("node.driver").is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true")) => {}
                    None => return None,
                }
            }
            "PipeWire:Interface:Link" => {
                link_origins.push(row.pointer("/info/output-node-id")?.as_u64()?);
            }
            _ => {}
        }
    }
    if !core || sources.is_empty() || link_origins.iter().any(|id| !known.contains(id)) { return None; }
    Some(!link_origins.iter().any(|id| sources.contains(id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    fn graph(extra: impl IntoIterator<Item = Value>) -> Vec<u8> {
        let mut rows = vec![
            json!({"id":0,"type":"PipeWire:Interface:Core"}),
            json!({"id":21,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Audio/Source"}}}),
            json!({"id":10,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Audio/Sink"}}}),
        ];
        rows.extend(extra);
        serde_json::to_vec(&rows).unwrap()
    }
    #[test]
    fn w52_game_input_needs_both_capture_backends_idle() {
        let idle = graph([]);
        assert_eq!(capture_idle(Some(true),Some(&idle)),Some(true));
        assert_eq!(capture_idle(Some(false),Some(&idle)),Some(false));
        for raw in [None,Some(&b"[]"[..]),Some(&b"{}"[..])] {
            assert_eq!(capture_idle(Some(true),raw),None);
        }
        assert_eq!(capture_idle(None,Some(&idle)),None);
    }
    #[test]
    fn w52_game_input_native_muted_call_and_live_source_link_veto() {
        let stream = |class:&str| json!({"id":88,"type":"PipeWire:Interface:Node","info":{"state":"suspended","props":{"media.class":class}}});
        let link = |id:u64| json!({"type":"PipeWire:Interface:Link","info":{"output-node-id":id}});
        for raw in [graph([stream("Stream/Input/Audio")]),graph([link(21)])] {
            assert_eq!(capture_idle(Some(true),Some(&raw)),Some(false));
        }
        assert_eq!(capture_idle(Some(true),Some(&graph([stream("Stream/Output/Audio"),link(88)]))),Some(true));
        assert_eq!(capture_idle(Some(true),Some(&graph([link(99)]))),None);
        assert_eq!(capture_idle(Some(true),Some(&graph([stream("")]))),None);
    }
    #[test]
    fn w52_game_input_call_recording_back_and_reopen_never_revive_request() {
        let mut gate = IdleInterval::default();
        for blocked in [(true,false,true),(false,true,true),(false,false,false)] {
            gate.observe(false,false,true);
            let old=gate.ticket().unwrap();
            for _ in 0..2 {gate.observe(blocked.0,blocked.1,blocked.2);}
            assert!(gate.ticket().is_none()&&!old.load(Ordering::Acquire));
            gate.observe(false,false,true);
            assert!(!Arc::ptr_eq(&old,&gate.ticket().unwrap())&&!old.load(Ordering::Acquire));
        }
        let last=gate.ticket().unwrap();drop(gate);assert!(!last.load(Ordering::Acquire));
    }

    #[test]
    fn m54m_ambiguous_idle_graph_retires_ticket_and_recovery_is_new_interval() {
        let mut guard=IdleInterval::default();
        let idle=graph([]);
        assert_eq!(capture_idle(Some(true),Some(&idle)),Some(true));
        guard.observe(false,false,capture_idle(Some(true),Some(&idle))==Some(true));
        let old=guard.ticket().unwrap();
        // A duplicate native node ID with a different classification is a
        // malformed observation, not permission to reuse a prior idle value.
        let duplicate=graph([json!({"id":21,"type":"PipeWire:Interface:Node",
            "info":{"props":{"media.class":"Audio/Sink"}}})]);
        assert_eq!(capture_idle(Some(true),Some(&duplicate)),None);
        for _ in 0..3 {
            guard.observe(false,false,capture_idle(Some(true),Some(&duplicate))==Some(true));
            assert!(guard.ticket().is_none());
            assert!(!old.load(Ordering::Acquire));
        }
        // A paused duplex/source stream is still a capture source when it
        // has an outgoing link. Unknown graph or active call vetoes routing.
        let linked=graph([
            json!({"id":30,"type":"PipeWire:Interface:Node","info":{"state":"suspended",
                "props":{"media.class":"Audio/Duplex/Virtual"}}}),
            json!({"type":"PipeWire:Interface:Link","info":{"output-node-id":30}}),
        ]);
        assert_eq!(capture_idle(Some(true),Some(&linked)),Some(false));
        guard.observe(false,false,capture_idle(Some(true),Some(&linked))==Some(true));
        assert!(guard.ticket().is_none());
        guard.observe(false,false,capture_idle(Some(true),Some(&idle))==Some(true));
        let fresh=guard.ticket().unwrap();
        assert!(!Arc::ptr_eq(&fresh,&old));
        assert!(!old.load(Ordering::Acquire)&&fresh.load(Ordering::Acquire));
        guard.observe(false,true,true);
        assert!(!fresh.load(Ordering::Acquire)&&guard.ticket().is_none());
    }

}
