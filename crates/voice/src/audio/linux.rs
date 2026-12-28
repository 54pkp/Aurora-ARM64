// SPDX-License-Identifier: MIT
// Audio interface adapted from SteamInRust 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
// Copyright (c) 2026 SteamInRust contributors (upstream interface).
// See the accompanying MIT LICENSE. The Linux transport is an Aurora addition.

//! Linux audio via PipeWire's native clients. Only capture opens a source;
//! enumeration opens a graph connection and playback opens a sink. PCM never
//! leaves the process pipes or goes to disk.

use super::{Device, Devices, OnFrame, Pull, Stream};
use crate::codec::{FRAME, SAMPLE_RATE};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

const FRAME_BYTES: usize = FRAME * 2;
const PERIOD: Duration = Duration::from_millis(20);
const TICK: Duration = Duration::from_millis(20);
const STALL: Duration = Duration::from_secs(2);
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
    direction: Direction,
}

#[derive(Debug, Default)]
struct Graph {
    endpoints: Vec<Endpoint>,
    default_input: Option<String>,
    default_output: Option<String>,
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn default_name(value: &Value) -> Option<String> {
    if let Some(name) = nonempty(&value["name"]) {
        return Some(name.to_owned());
    }
    let decoded: Value = serde_json::from_str(value.as_str()?).ok()?;
    nonempty(&decoded["name"]).map(str::to_owned)
}

impl Graph {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let entries: Vec<Value> = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid PipeWire graph reply: {e}"))?;
        let mut graph = Self::default();
        for entry in &entries {
            match entry["type"].as_str() {
                Some("PipeWire:Interface:Node") => {
                    let props = &entry["info"]["props"];
                    let direction = match props["media.class"].as_str() {
                        Some("Audio/Source" | "Audio/Source/Virtual") => Direction::Input,
                        Some("Audio/Sink" | "Audio/Sink/Virtual") => Direction::Output,
                        _ => continue,
                    };
                    let (Some(id), Some(serial)) = (
                        nonempty(&props["node.name"]),
                        number(&props["object.serial"]).filter(|n| *n != 0),
                    ) else {
                        continue;
                    };
                    // A playback monitor is never a microphone fallback.
                    if direction == Direction::Input
                        && (id.ends_with(".monitor")
                            || props["device.class"].as_str() == Some("monitor")
                            || props["stream.capture.sink"].as_bool() == Some(true))
                    {
                        continue;
                    }
                    let name = nonempty(&props["node.description"])
                        .or_else(|| nonempty(&props["node.nick"]))
                        .unwrap_or(id);
                    graph.endpoints.push(Endpoint {
                        device: Device { id: id.to_owned(), name: name.to_owned() },
                        serial,
                        direction,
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
                                Some("default.audio.source") => graph.default_input = default_name(&item["value"]),
                                Some("default.audio.sink") => graph.default_output = default_name(&item["value"]),
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(graph)
    }

    fn default_id(&self, direction: Direction) -> Option<&str> {
        match direction {
            Direction::Input => self.default_input.as_deref(),
            Direction::Output => self.default_output.as_deref(),
        }
    }

    fn pick(&self, direction: Direction, requested: Option<&str>) -> Result<&Endpoint, String> {
        let id = requested
            .or_else(|| self.default_id(direction))
            .ok_or_else(|| format!("no PipeWire default {}", direction.label()))?;
        let mut found = self.endpoints.iter().filter(|p| p.direction == direction && p.device.id == id);
        let endpoint = found.next().ok_or_else(|| format!("PipeWire {} is unavailable", direction.label()))?;
        if found.next().is_some() {
            return Err(format!("ambiguous PipeWire {} selection", direction.label()));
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

    fn check_route(&self, chosen: &Endpoint, follows_default: bool) -> Result<(), String> {
        if follows_default && self.default_id(chosen.direction) != Some(chosen.device.id.as_str()) {
            return Err(format!("default PipeWire {} changed; reopen explicitly", chosen.direction.label()));
        }
        if self.pick(chosen.direction, Some(&chosen.device.id))?.serial != chosen.serial {
            return Err(format!("PipeWire {} was replaced; reopen explicitly", chosen.direction.label()));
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
    if stop.load(Ordering::Acquire) {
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
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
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
        .args([
            "--channels=1", "--channel-map=mono", "--format=s16",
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

#[derive(Default)]
struct Signal {
    stop: AtomicBool,
    pulse: AtomicU64,
    failure: Mutex<Option<String>>,
    io_thread: Mutex<Option<ThreadId>>,
}

impl Signal {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn fail(&self, error: String) {
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        if failure.is_none() {
            tracing::warn!("voice: {error}");
            *failure = Some(error);
        }
    }
}

fn read_frame(reader: &mut impl Read, stop: &AtomicBool, frame: &mut [u8; FRAME_BYTES]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < frame.len() {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        match reader.read(&mut frame[filled..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "PipeWire capture closed")),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(!stop.load(Ordering::Acquire))
}

fn capture(mut pipe: impl Read, mut on_frame: OnFrame, signal: &Signal) -> io::Result<()> {
    let mut bytes = [0; FRAME_BYTES];
    let mut frame = [0.0; FRAME];
    while read_frame(&mut pipe, &signal.stop, &mut bytes)? {
        for (sample, pair) in frame.iter_mut().zip(bytes.chunks_exact(2)) {
            *sample = f32::from(i16::from_ne_bytes([pair[0], pair[1]])) / 32768.0;
        }
        if signal.stopping() {
            break;
        }
        signal.pulse.fetch_add(1, Ordering::Relaxed);
        on_frame(&frame);
    }
    Ok(())
}

fn encode(samples: &[f32; FRAME], bytes: &mut [u8; FRAME_BYTES]) {
    for (sample, pair) in samples.iter().copied().zip(bytes.chunks_exact_mut(2)) {
        let value = if sample.is_finite() { (sample * 32768.0).round() as i16 } else { 0 };
        pair.copy_from_slice(&value.to_ne_bytes());
    }
}

fn playback(mut pipe: impl Write, mut pull: Pull, signal: &Signal) -> io::Result<()> {
    let mut bytes = [0; FRAME_BYTES];
    let mut frame = [0.0; FRAME];
    while !signal.stopping() {
        let next = Instant::now() + PERIOD;
        // A partial speaker callback produces silence, never old voice samples.
        frame.fill(0.0);
        pull(&mut frame);
        if signal.stopping() {
            break;
        }
        encode(&frame, &mut bytes);
        pipe.write_all(&bytes)?;
        signal.pulse.fetch_add(1, Ordering::Relaxed);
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

struct Running {
    signal: Arc<Signal>,
    supervisor: Option<JoinHandle<()>>,
}

impl Stream for Running {
    fn failure(&self) -> Option<String> {
        self.signal.failure.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.signal.stop.store(true, Ordering::Release);
        if let Some(thread) = self.supervisor.take() {
            thread.thread().unpark();
            let from_io = *self.signal.io_thread.lock().unwrap_or_else(|e| e.into_inner())
                == Some(thread::current().id());
            if !from_io {
                let _ = thread.join();
            }
        }
    }
}

fn supervise(
    chosen: Endpoint,
    follows_default: bool,
    pump: Pump,
    signal: Arc<Signal>,
    ready: mpsc::SyncSender<Result<(), String>>,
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
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let builder = thread::Builder::new().name(format!("voice-pw-{}-io", chosen.direction.label()));
        let io = match pump {
            Pump::Capture(callback) => {
                let pipe = child.0.stdout.take().ok_or("missing PipeWire capture pipe")?;
                builder.spawn(move || {
                    let result = capture(pipe, callback, &state);
                    let _ = done_tx.send(result);
                })
            }
            Pump::Playback(callback) => {
                let pipe = child.0.stdin.take().ok_or("missing PipeWire playback pipe")?;
                builder.spawn(move || {
                    let result = playback(pipe, callback, &state);
                    let _ = done_tx.send(result);
                })
            }
        }.map_err(|e| e.to_string())?;
        *signal.io_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(io.thread().id());
        Ok((child, io, done_rx))
    })();
    let (mut child, io, done) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };

    let mut ready = Some(ready);
    let mut last_pulse = 0;
    let mut last_io = Instant::now();
    let mut next_probe = last_io + PROBE_PERIOD;
    let fault = loop {
        if signal.stopping() {
            break None;
        }
        match done.try_recv() {
            Ok(Err(e)) => break Some(format!("PipeWire {} stopped: {e}", chosen.direction.label())),
            Ok(Ok(())) | Err(mpsc::TryRecvError::Disconnected) =>
                break Some(format!("PipeWire {} I/O stopped", chosen.direction.label())),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        match child.0.try_wait() {
            Ok(Some(status)) => break Some(format!("pw-cat {} exited: {status}", chosen.direction.label())),
            Ok(None) => {}
            Err(e) => break Some(format!("cannot monitor pw-cat: {e}")),
        }
        let pulse = signal.pulse.load(Ordering::Relaxed);
        if pulse != last_pulse {
            last_pulse = pulse;
            last_io = Instant::now();
            // Readiness means complete pipe I/O, not a physical loopback
            // measurement. Later device/routing errors surface via failure().
            if let Some(tx) = ready.take() {
                let _ = tx.send(Ok(()));
            }
        } else if last_io.elapsed() >= STALL {
            break Some(format!("PipeWire {} stopped transferring frames", chosen.direction.label()));
        }
        // Detect changed defaults and disappearing/reused nodes independently
        // of data flow (PipeWire can still supply silence on a stale stream).
        if Instant::now() >= next_probe {
            let probe = snapshot(&signal.stop).and_then(|graph| graph.check_route(&chosen, follows_default));
            if let Err(error) = probe {
                if signal.stopping() {
                    break None;
                }
                break Some(error);
            }
            next_probe = Instant::now() + PROBE_PERIOD;
        }
        thread::park_timeout(TICK);
    };

    signal.stop.store(true, Ordering::Release);
    // Stop/reap native audio before joining I/O, so blocked capture/read or
    // playback/write wakes up even if its PipeWire graph stopped making progress.
    drop(child);
    io.thread().unpark();
    if let Some(error) = fault {
        if let Some(tx) = ready.take() {
            let _ = tx.send(Err(error.clone()));
        }
        signal.fail(error);
    }
    let _ = io.join();
}

fn open(direction: Direction, requested: Option<&str>, pump: Pump) -> Result<Box<dyn Stream>, String> {
    let signal = Arc::new(Signal::default());
    let chosen = snapshot(&signal.stop)?.pick(direction, requested)?.clone();
    let state = signal.clone();
    let follows_default = requested.is_none();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let supervisor = thread::Builder::new().name(format!("voice-pw-{}", direction.label()))
        .spawn(move || supervise(chosen, follows_default, pump, state, ready_tx))
        .map_err(|e| e.to_string())?;
    let stream = Running { signal, supervisor: Some(supervisor) };
    match ready_rx.recv_timeout(STALL + DUMP_LIMIT + TICK) {
        Ok(Ok(())) => Ok(Box::new(stream)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(format!("timed out opening PipeWire {}", direction.label())),
    }
}

pub fn open_input(device: Option<&str>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
    open(Direction::Input, device, Pump::Capture(on_frame))
}

pub fn open_output(device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String> {
    open(Direction::Output, device, Pump::Playback(pull))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // Synthetic CLI-shaped graph; never invokes PipeWire or reaches any device.
    const GRAPH: &[u8] = br#"[
        {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
          {"subject":0,"key":"default.audio.source","value":{"name":"mic.usb"}},
          {"subject":0,"key":"default.audio.sink","value":"{\"name\":\"sink.usb\"}"}
        ]},
        {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"mic.builtin","object.serial":21,"media.class":"Audio/Source"}}},
        {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"mic.usb","object.serial":"22","media.class":"Audio/Source","node.description":"USB microphone"}}},
        {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"sink.usb","object.serial":23,"media.class":"Audio/Sink"}}},
        {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"sink.usb.monitor","object.serial":24,"media.class":"Audio/Source"}}},
        {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"app.rec","object.serial":25,"media.class":"Stream/Input/Audio"}}}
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

    #[test]
    fn audio_pipewire_reports_default_change_hot_unplug_and_serial_reuse() {
        let mut graph = Graph::parse(GRAPH).unwrap();
        let chosen = graph.pick(Direction::Input, None).unwrap().clone();
        graph.default_input = Some("mic.builtin".into());
        assert!(graph.check_route(&chosen, true).is_err());
        assert!(graph.check_route(&chosen, false).is_ok());
        graph.endpoints.iter_mut().find(|p| p.serial == 22).unwrap().serial = 30;
        assert!(graph.check_route(&chosen, false).is_err());
        graph.endpoints.retain(|p| p.serial != 30);
        assert!(graph.check_route(&chosen, false).is_err());
        graph.default_input = Some("sink.usb.monitor".into());
        assert!(graph.pick(Direction::Input, None).is_err());
    }

    #[test]
    fn audio_pipewire_mode_arguments_are_directional_and_never_use_files() {
        let mic = client(Direction::Input, 22);
        let speaker = client(Direction::Output, 23);
        for (cmd, mode, other, target) in [
            (mic, "--record", "--playback", "--target=22"),
            (speaker, "--playback", "--record", "--target=23"),
        ] {
            let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(cmd.get_program(), "pw-cat");
            assert!(args.contains(&mode) && !args.contains(&other));
            for arg in [target, "--rate=48000", "--channels=1", "--format=s16", "--latency=20ms"] {
                assert!(args.contains(&arg), "{arg}");
            }
            assert_eq!(args.last(), Some(&"-"));
            let properties = "--properties={ node.dont-reconnect = true node.dont-fallback = true }";
            assert_eq!(args.iter().filter(|arg| **arg == "--raw").count(), 1);
            assert!(args.ends_with(&[properties, "--raw", "-"]));
            // Exact shared PCM contract in both directions: no file header,
            // alternate endpoint, format change, fallback or reconnect.
            assert_eq!(args.as_slice(), &[mode, target, "--rate=48000",
                "--channels=1", "--channel-map=mono", "--format=s16",
                "--latency=20ms", "--media-role=Communication", properties, "--raw", "-"]);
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
        let result = capture(Short(Cursor::new(bytes)), Box::new(move |s| {
            samples.lock().unwrap().push((s.len(), s[0], s[1]));
        }), &signal);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(*seen.lock().unwrap(), [(960, -1.0, 0.0)]);
        signal.stop.store(true, Ordering::Release);
        capture(Cursor::new([0; FRAME_BYTES]), Box::new(|_| panic!("capture after revoke")), &signal).unwrap();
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
                if self.bytes.len() == FRAME_BYTES {
                    self.signal.stop.store(true, Ordering::Release);
                }
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let signal = Signal::default();
        let mut sink = CancellingSink { signal: &signal, bytes: Vec::new() };
        playback(&mut sink, Box::new(|frame| {
            assert_eq!(frame.len(), 960);
            assert!(frame.iter().all(|s| *s == 0.0));
            frame[0] = f32::NAN;
            frame[1] = 4.0;
            frame[2] = -4.0;
        }), &signal).unwrap();
        assert_eq!(sink.bytes.len(), FRAME_BYTES);
        assert_eq!(sink.bytes[..2], [0, 0]);
        assert_eq!(sink.bytes[2..4], i16::MAX.to_ne_bytes());
        assert_eq!(sink.bytes[4..6], i16::MIN.to_ne_bytes());
        playback(&mut sink, Box::new(|_| panic!("playback after stop")), &signal).unwrap();
        assert_eq!(sink.bytes.len(), FRAME_BYTES);
    }
}
