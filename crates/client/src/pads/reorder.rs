//! Multi-gamepad hotplug, deterministic slot ordering, user reordering,
//! disconnect zero-stuck-button guards, device ownership restoration (G07),
//! and back-paddle P1–P4 mapping with per-game overrides (G08.10).

use super::{ConnectionKind, LauncherPadFrame, LauncherPadSample};
use model::AppId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

/// Default maximum number of active controller slots exposed to games/launcher.
pub const DEFAULT_MAX_SLOTS: usize = 4;

/// Schema version for serialized [`PaddleConfig`] documents.
pub const PADDLE_CONFIG_VERSION: u32 = 1;

// ============================================================================
// G07: Multi-gamepad hotplug, reorder & disconnect zero-stuck-button guard
// ============================================================================

/// Physical transport of a controller. Variant order defines default slot priority:
/// built-in handheld gamepad first, then USB, then Bluetooth, then unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    BuiltIn,
    Usb,
    Bluetooth,
    Unknown,
}

impl TransportKind {
    /// Classify controller transport from its name, optional OS device path, and connection hint.
    pub fn classify(name: &str, device_path: Option<&str>, connection: ConnectionKind) -> Self {
        let lower_name = name.to_ascii_lowercase();
        let lower_path = device_path.unwrap_or("").to_ascii_lowercase();

        if lower_name.contains("odin")
            || lower_name.contains("ayn")
            || lower_name.contains("steam deck")
            || lower_name.contains("neptune")
            || lower_name.contains("built-in")
            || lower_name.contains("builtin")
            || lower_name.contains("internal")
            || lower_path.contains("platform-")
            || lower_path.contains("soc:")
            || lower_path.contains("gpio")
            || lower_path.contains("i2c-")
        {
            return Self::BuiltIn;
        }

        if lower_name.contains("bluetooth")
            || lower_path.contains("bluetooth")
            || lower_path.contains("uhid")
            || lower_path.contains("bth")
            || lower_path.contains("0005:")
            || connection == ConnectionKind::Wireless
        {
            return Self::Bluetooth;
        }

        if lower_name.contains("usb")
            || lower_path.contains("usb")
            || lower_path.contains("0003:")
            || lower_path.contains("xhci")
            || connection == ConnectionKind::Wired
        {
            return Self::Usb;
        }

        Self::Unknown
    }
}

/// Backend that produced a discovered controller stream.
/// Variant order defines deduplication priority: SDL3 wins over evdev and XInput
/// so a single physical device never produces duplicate SDL3 + evdev input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputSourceKind {
    Sdl3,
    Evdev,
    XInput,
}

/// Canonical physical-device identity used to deduplicate streams across SDL3 and evdev
/// and to keep user-reordered slots stable across hotplug cycles.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PhysicalDeviceKey(String);

impl PhysicalDeviceKey {
    /// Build a stable physical identity from USB/BT vendor/product IDs, an optional
    /// hardware serial or topology path, and the device name.
    ///
    /// Bare transient Linux device nodes (`/dev/input/eventN`, `/dev/input/jsN`) are
    /// ignored in favor of `(vid, pid, normalized_name)` so SDL3 and evdev always
    /// collapse onto the same key even when they report different path formats.
    pub fn from_hardware(
        vendor_id: u16,
        product_id: u16,
        serial_or_phys: Option<&str>,
        name: &str,
    ) -> Self {
        if let Some(id) = serial_or_phys
            && (id.starts_with("sdl-") || id.starts_with("linux-event"))
            && id.ends_with("#ip=odin-0") {
            // This tag is attached only after an owner-pinned CompositeDevice0 read.
            return Self("inputplumber:odin-0".to_owned());
        }
        // Connection generation remains in the public selection ID (stale commands must fail),
        // but only the appended hardware token belongs in persistent P1-P4 bindings.
        let stable_id = serial_or_phys
            .map(|s| s.split_once("#hw=").map_or(s, |(_, hardware)| hardware))
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_transient_devnode(s))
            .map(normalize_token);

        let key = match stable_id {
            Some(id) if !id.is_empty() => format!("{vendor_id:04x}:{product_id:04x}:id:{id}"),
            _ => {
                let norm_name = normalize_token(name);
                if norm_name.is_empty() {
                    format!("{vendor_id:04x}:{product_id:04x}:unnamed")
                } else {
                    format!("{vendor_id:04x}:{product_id:04x}:name:{norm_name}")
                }
            }
        };
        Self(key)
    }

    /// Construct directly from a pre-normalized canonical identifier.
    pub fn from_raw(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A live ambiguous endpoint is never a persistent controller preference.
    pub fn is_session_endpoint(&self) -> bool {
        self.0.starts_with("live-endpoint:")
    }
}

impl fmt::Display for PhysicalDeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_transient_devnode(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let trimmed = lower.trim();
    if let Some(rest) = trimmed
        .strip_prefix("/dev/input/event")
        .or_else(|| trimmed.strip_prefix("/dev/input/js"))
        .or_else(|| trimmed.strip_prefix("event"))
        .or_else(|| trimmed.strip_prefix("js"))
    {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn normalize_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if matches!(ch, ':' | '-' | '_' | '/' | '.' | ' ') && !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// A candidate controller input stream reported by a backend (SDL3, evdev, or XInput).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub stream_id: u32,
    pub physical_key: PhysicalDeviceKey,
    pub name: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub transport: TransportKind,
    pub source: InputSourceKind,
    pub device_path: Option<String>,
}

// The stable hardware token is a *candidate* alias, not sufficient proof
// when independent live endpoints report it. Count distinct observations
// from the same backend, and contradictory known transports across backends.
fn source_collision(group: &[&DiscoveredDevice]) -> bool {
    group.iter().enumerate().any(|(i, a)| group[i+1..].iter().any(|b|
        a.source == b.source &&
        (a.stream_id != b.stream_id || a.device_path != b.device_path || a.transport != b.transport)))
}

fn transport_collision(group: &[&DiscoveredDevice]) -> bool {
    // The owner-pinned InputPlumber composite tag is stronger evidence than
    // a reported virtual transport. Independent same-backend observations
    // still disprove uniqueness through source_collision.
    if group.first().is_some_and(|d| d.physical_key.as_str() == "inputplumber:odin-0")
        && !source_collision(group) {
        return false;
    }
    group.iter().filter(|d| d.transport != TransportKind::Unknown)
        .map(|d| d.transport).collect::<BTreeSet<_>>().len() > 1
}

fn physical_groups(discovered: &[DiscoveredDevice]) -> BTreeMap<PhysicalDeviceKey, Vec<&DiscoveredDevice>> {
    let mut by_key = BTreeMap::<_, Vec<_>>::new();
    for dev in discovered { by_key.entry(dev.physical_key.clone()).or_default().push(dev); }
    by_key
}

/// Shared by live runtime sorting and Settings inventory. Once a real
/// overlap disproves a durable token, a surviving endpoint cannot regain
/// its historical player binding simply because the other one unplugged.
/// This memory is process-local, bounded, and never written to settings.
#[derive(Debug, Clone, Default)]
pub struct IdentityConflicts {
    keys: BTreeSet<PhysicalDeviceKey>,
    overflow: bool,
}

impl IdentityConflicts {
    const MAX_KEYS: usize = 128;
    pub fn observe(&mut self, discovered: &[DiscoveredDevice]) {
        for (key, group) in physical_groups(discovered) {
            if source_collision(&group) || transport_collision(&group) { self.remember(key); }
        }
    }
    fn remember(&mut self, key: PhysicalDeviceKey) {
        if self.keys.contains(&key) { return; }
        if self.keys.len() < Self::MAX_KEYS { self.keys.insert(key); }
        else { self.overflow = true; }
    }
    pub fn blocks(&self, key: &PhysicalDeviceKey) -> bool {
        self.overflow || key.is_session_endpoint() || self.keys.contains(key)
    }
    fn merge(&mut self, other: &Self) {
        for key in &other.keys { self.remember(key.clone()); }
        self.overflow |= other.overflow;
    }
}

fn session_endpoint(d: &DiscoveredDevice) -> PhysicalDeviceKey {
    // Include the complete connection ID and stream, not a user display
    // label or the collided durable token alone. These keys cannot escape
    // to saved order or authorize a persistent reorder.
    PhysicalDeviceKey::from_raw(format!("live-endpoint:{:?}:{:?}:{}:{}:{:?}",
        d.source, d.transport, d.stream_id, d.physical_key.as_str(), d.device_path))
}

fn disambiguate_slots(discovered: &[DiscoveredDevice], conflicts: &IdentityConflicts) -> Vec<DiscoveredDevice> {
    let mut result = Vec::with_capacity(discovered.len());
    for (key, group) in physical_groups(discovered) {
        if !conflicts.blocks(&key) {
            result.extend(group.into_iter().cloned());
            continue;
        }
        let mut cohorts: BTreeMap<TransportKind, Vec<&DiscoveredDevice>> = BTreeMap::new();
        if transport_collision(&group) {
            // Explicit USB vs BT is contrary evidence. Unknown cannot be
            // guessed onto either; within each known cohort a unique
            // cross-backend alias still has the existing SDL3 priority.
            for d in group { cohorts.entry(d.transport).or_default().push(d); }
        } else {
            cohorts.insert(TransportKind::Unknown, group);
        }
        for mut cohort in cohorts.into_values() {
            cohort.sort_by(|a,b| (a.source, a.stream_id, &a.device_path, a.transport).cmp(&(b.source, b.stream_id, &b.device_path, b.transport)));
            if source_collision(&cohort) {
                // Multiple endpoints of one backend without enough evidence
                // to pair other observations: keep them independent, don't
                // silently pick one or assign an unproven cross-source alias.
                for d in cohort {
                    let mut copy = d.clone(); copy.physical_key = session_endpoint(d);
                    result.push(copy);
                }
            } else if let Some(first) = cohort.first() {
                let alias = session_endpoint(first);
                for d in cohort {
                    let mut copy = d.clone(); copy.physical_key = alias.clone();
                    result.push(copy);
                }
            }
        }
    }
    result
}

/// Active deterministic slot assignment for a single physical controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotAssignment {
    pub slot: usize,
    pub stream_id: u32,
    pub physical_key: PhysicalDeviceKey,
    pub name: String,
    pub transport: TransportKind,
    pub source: InputSourceKind,
}

/// Outcome of reconciling discovered devices into deterministic active slots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReconcileResult {
    /// Active deduplicated slot assignments in slot order (`0..slots.len()`).
    pub slots: Vec<SlotAssignment>,
    /// Duplicate or over-capacity stream IDs suppressed so no double input can occur.
    pub suppressed_stream_ids: Vec<u32>,
    /// Neutral release samples emitted for devices that disconnected during this reconcile.
    pub disconnect_releases: Vec<LauncherPadSample>,
    /// Physical devices newly connected in this reconcile.
    pub connected_keys: Vec<PhysicalDeviceKey>,
    /// Physical devices disconnected in this reconcile.
    pub disconnected_keys: Vec<PhysicalDeviceKey>,
}

/// Recorded pre-session device ownership / grab state so original ownership can be
/// cleanly restored on controller disconnect or Game Mode exit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceOwnershipRecord {
    pub device_path: String,
    pub physical_key: PhysicalDeviceKey,
    pub original_owner: String,
    pub original_mode: u32,
    pub exclusive_grab: bool,
}

/// Tracks acquired controller device nodes and restores original ownership cleanly in LIFO order.
#[derive(Debug, Clone, Default)]
pub struct OwnershipTracker {
    records: Vec<DeviceOwnershipRecord>,
}

impl OwnershipTracker {
    pub fn new() -> Self {
        Self { records: Vec::new() }
    }

    /// Record device acquisition. Idempotent per `device_path` so the original
    /// pre-session owner/mode is never overwritten by a repeat acquire.
    pub fn acquire(&mut self, record: DeviceOwnershipRecord) -> bool {
        if self.records.iter().any(|r| r.device_path == record.device_path) {
            return false;
        }
        self.records.push(record);
        true
    }

    /// Remove and return the ownership record for a specific device path.
    pub fn release_path(&mut self, device_path: &str) -> Option<DeviceOwnershipRecord> {
        let pos = self.records.iter().position(|r| r.device_path == device_path)?;
        Some(self.records.remove(pos))
    }

    /// Remove and return all ownership records belonging to a physical device (LIFO order).
    pub fn release_physical(&mut self, key: &PhysicalDeviceKey) -> Vec<DeviceOwnershipRecord> {
        let mut released = Vec::new();
        let mut idx = self.records.len();
        while idx > 0 {
            idx -= 1;
            if &self.records[idx].physical_key == key {
                released.push(self.records.remove(idx));
            }
        }
        released
    }

    /// Restore all tracked device ownerships in reverse acquisition (LIFO) order using `restore_fn`.
    /// Records for which `restore_fn` returns `true` are removed and returned; any that fail
    /// remain tracked so a subsequent retry can restore them.
    pub fn restore_all_with<F>(&mut self, mut restore_fn: F) -> Vec<DeviceOwnershipRecord>
    where
        F: FnMut(&DeviceOwnershipRecord) -> bool,
    {
        let mut restored = Vec::new();
        let mut remaining = Vec::new();
        while let Some(record) = self.records.pop() {
            if restore_fn(&record) {
                restored.push(record);
            } else {
                remaining.push(record);
            }
        }
        remaining.reverse();
        self.records = remaining;
        restored
    }

    /// Drain all tracked ownership records in LIFO order (idempotent on repeat calls).
    pub fn restore_all(&mut self) -> Vec<DeviceOwnershipRecord> {
        self.restore_all_with(|_| true)
    }

    pub fn active_records(&self) -> &[DeviceOwnershipRecord] {
        &self.records
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

/// Summary returned by [`ControllerSlotManager::shutdown`] on clean exit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExitCleanupReport {
    pub released_samples: Vec<LauncherPadSample>,
    pub restored_ownerships: Vec<DeviceOwnershipRecord>,
}

/// Return a completely neutral sample for `id` (all buttons released, all axes zeroed).
pub fn neutral_sample(id: u32) -> LauncherPadSample {
    LauncherPadSample { id, ..Default::default() }
}

/// Whether a sample has no pressed buttons, no deflected sticks/triggers, and no active touchpads.
pub fn is_neutral_sample(sample: &LauncherPadSample) -> bool {
    sample.buttons == 0
        && !sample.misc
        && sample.lx.abs() <= 0.25
        && sample.ly.abs() <= 0.25
        && sample.rx.abs() <= 0.25
        && sample.ry.abs() <= 0.25
        && sample.lt <= 0.2
        && sample.rt <= 0.2
        && sample.touchpads.iter().all(|t| !t.down && !t.click)
}

fn sanitize_axis(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        let clamped = v.clamp(min, max);
        if clamped == 0.0 { 0.0 } else { clamped }
    } else {
        0.0
    }
}

fn sanitize_sample(sample: &mut LauncherPadSample) {
    sample.lx = sanitize_axis(sample.lx, -1.0, 1.0);
    sample.ly = sanitize_axis(sample.ly, -1.0, 1.0);
    sample.rx = sanitize_axis(sample.rx, -1.0, 1.0);
    sample.ry = sanitize_axis(sample.ry, -1.0, 1.0);
    sample.lt = sanitize_axis(sample.lt, 0.0, 1.0);
    sample.rt = sanitize_axis(sample.rt, 0.0, 1.0);
    for pad in &mut sample.touchpads {
        pad.x = sanitize_axis(pad.x, 0.0, 1.0);
        pad.y = sanitize_axis(pad.y, 0.0, 1.0);
    }
}

/// Suppress any controls that are still held from `guard` until each control independently
/// returns to neutral. Returns `true` if any control is still being suppressed.
fn suppress_until_neutral(guard: &mut LauncherPadSample, current: &mut LauncherPadSample) -> bool {
    guard.buttons &= current.buttons;
    current.buttons &= !guard.buttons;
    guard.misc &= current.misc;
    current.misc &= !guard.misc;

    let mut pending = guard.buttons != 0 || guard.misc;

    for (ox, oy, x, y) in [
        (&mut guard.lx, &mut guard.ly, &mut current.lx, &mut current.ly),
        (&mut guard.rx, &mut guard.ry, &mut current.rx, &mut current.ry),
    ] {
        if ox.abs().max(oy.abs()) > 0.25 && x.abs().max(y.abs()) > 0.25 {
            (*x, *y) = (0.0, 0.0);
            pending = true;
        } else {
            (*ox, *oy) = (0.0, 0.0);
        }
    }

    for (before, now) in [(&mut guard.lt, &mut current.lt), (&mut guard.rt, &mut current.rt)] {
        if *before > 0.2 && *now > 0.2 {
            *now = 0.0;
            pending = true;
        } else {
            *before = 0.0;
        }
    }

    for (before, now) in guard.touchpads.iter_mut().zip(&mut current.touchpads) {
        if (before.down || before.click) && (now.down || now.click) {
            *now = Default::default();
            pending = true;
        } else {
            *before = Default::default();
        }
    }

    pending
}

// A fresh seal per change (and per manager clone). A retained ticket keeps its
// old seal alive, so a later identical roster cannot revive it.
#[derive(Debug, Default)]
struct ReorderEpoch(Arc<()>);

impl Clone for ReorderEpoch {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// One deferred reorder, bound to the ordered live roster when it was captured.
/// The physical key used for long-lived preference is not a connection proof.
#[derive(Debug)]
pub struct ReorderTicket {
    epoch: Arc<()>,
    from_slot: usize,
    to_slot: usize,
}

/// Manages deterministic multi-gamepad slot assignment, user reordering, SDL3/evdev
/// stream deduplication, zero-stuck-button disconnect/reconnect guards, and exit cleanup.
#[derive(Debug, Clone)]
pub struct ControllerSlotManager {
    max_slots: usize,
    has_inventory: bool,
    identity_conflicts: IdentityConflicts,
    reorder_epoch: ReorderEpoch,
    preferred_order: Vec<PhysicalDeviceKey>,
    // Bounded identity affinity, never a reservation: only live winners occupy slots.
    hotplug_order: Vec<PhysicalDeviceKey>,
    slots: Vec<SlotAssignment>,
    // Full observed endpoint, including public connection generation. A stable
    // physical key and compact stream index are not a live connection proof.
    slot_paths: HashMap<u32, Option<String>>,
    suppressed_stream_ids: BTreeSet<u32>,
    active_samples: HashMap<u32, LauncherPadSample>,
    // A polled frame may detect loss before inventory does. Release each generation once.
    released_before_inventory: BTreeSet<u32>,
    /// Stream IDs that recently disconnected or reconnected and must arm a neutral-release
    /// guard if their first post-reconnect sample arrives with held controls.
    awaiting_clean_reconnect: BTreeSet<u32>,
    /// Per-stream held controls being suppressed until returned to neutral after reconnect.
    reconnect_suppression: HashMap<u32, LauncherPadSample>,
    ownership: OwnershipTracker,
}

impl Default for ControllerSlotManager {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_SLOTS)
    }
}

impl ControllerSlotManager {
    pub fn new(max_slots: usize) -> Self {
        Self {
            max_slots: max_slots.clamp(1, DEFAULT_MAX_SLOTS),
            has_inventory: false,
            identity_conflicts: IdentityConflicts::default(),
            reorder_epoch: ReorderEpoch::default(),
            preferred_order: Vec::new(),
            hotplug_order: Vec::new(),
            slots: Vec::new(),
            slot_paths: HashMap::new(),
            suppressed_stream_ids: BTreeSet::new(),
            active_samples: HashMap::new(),
            released_before_inventory: BTreeSet::new(),
            awaiting_clean_reconnect: BTreeSet::new(),
            reconnect_suppression: HashMap::new(),
            ownership: OwnershipTracker::new(),
        }
    }

    /// Seed a fresh manager with the saved identity order, including devices
    /// which are not plugged in when this view first observes the roster.
    /// The saved keys are ranks, not reservations for vacant seats.
    pub fn with_saved_order(order: Vec<PhysicalDeviceKey>) -> Self {
        let mut mgr = Self::default();
        for key in order {
            if mgr.preferred_order.len() == 2 * mgr.max_slots {
                break;
            }
            if !key.is_session_endpoint() && !mgr.preferred_order.contains(&key) {
                mgr.preferred_order.push(key);
            }
        }
        mgr
    }

    pub fn slots(&self) -> &[SlotAssignment] {
        &self.slots
    }

    pub fn suppressed_stream_ids(&self) -> &BTreeSet<u32> {
        &self.suppressed_stream_ids
    }

    pub fn preferred_order(&self) -> &[PhysicalDeviceKey] {
        &self.preferred_order
    }

    pub fn ownership(&self) -> &OwnershipTracker {
        &self.ownership
    }

    pub fn ownership_mut(&mut self) -> &mut OwnershipTracker {
        &mut self.ownership
    }

    /// Reconcile a fresh backend discovery snapshot into deterministic, deduplicated slots.
    ///
    /// - A non-conflicting physical identity yields at most one active input
    ///   stream (SDL3 preferred over evdev); contradictory live endpoints
    ///   remain separate and never claim that saved identity.
    /// - Slot order respects user [`reorder`](Self::reorder) preferences first, then
    ///   deterministic transport priority (`BuiltIn < Usb < Bluetooth < Unknown`) and
    ///   stable hardware tie-breakers.
    /// - Any device that disappears produces a clean neutral release sample so no buttons
    ///   or axes can remain stuck, and arms the reconnect guard for its stream ID.
    pub fn reconcile_with_conflicts(&mut self, discovered: &[DiscoveredDevice], conflicts: &IdentityConflicts) -> ReconcileResult {
        self.identity_conflicts.merge(conflicts);
        self.reconcile(discovered)
    }

    pub fn reconcile(&mut self, discovered: &[DiscoveredDevice]) -> ReconcileResult {
        self.identity_conflicts.observe(discovered);
        let resolved = disambiguate_slots(discovered, &self.identity_conflicts);
        let discovered = resolved.as_slice();
        // Prefer the same backend's current owner over a transient lower SDL instance ID.
        let mut owners = BTreeMap::new();
        let mut suppressed = BTreeSet::new();
        for dev in discovered {
            // A frame has only a stream ID. A recycled ID claimed simultaneously by
            // two different physical devices cannot be assigned to either player.
            if owners.insert(dev.stream_id, &dev.physical_key).is_some_and(|old| old != &dev.physical_key) {
                suppressed.insert(dev.stream_id);
            }
        }
        let mut by_key: BTreeMap<PhysicalDeviceKey, Vec<&DiscoveredDevice>> = BTreeMap::new();
        for dev in discovered.iter().filter(|dev| !suppressed.contains(&dev.stream_id)) {
            by_key.entry(dev.physical_key.clone()).or_default().push(dev);
        }

        let mut winners: Vec<&DiscoveredDevice> = Vec::with_capacity(by_key.len());
        for (key, mut group) in by_key {
            let previous = self.slots.iter().find(|s| s.physical_key == key).map(|s| s.stream_id);
            group.sort_by_key(|d| (d.source, Some(d.stream_id) != previous, d.stream_id));
            if let Some((winner, dupes)) = group.split_first() {
                winners.push(*winner);
                for dup in dupes {
                    if dup.stream_id != winner.stream_id {
                        suppressed.insert(dup.stream_id);
                    }
                }
            }
        }

        // Manual order wins. Previously assigned identities keep their relative order;
        // transport only orders newcomers (a newly plugged USB must not steal a live BT P1).
        let affinity = |key: &PhysicalDeviceKey| {
            self.hotplug_order.iter().position(|k| k == key).unwrap_or(usize::MAX)
        };
        winners.sort_by(|a, b| {
            let pref_a = self
                .preferred_order
                .iter()
                .position(|k| k == &a.physical_key)
                .unwrap_or(usize::MAX);
            let pref_b = self
                .preferred_order
                .iter()
                .position(|k| k == &b.physical_key)
                .unwrap_or(usize::MAX);
            (
                pref_a,
                affinity(&a.physical_key),
                a.transport,
                &a.physical_key,
                a.vendor_id,
                a.product_id,
                &a.name,
                a.stream_id,
            )
                .cmp(&(
                    pref_b,
                    affinity(&b.physical_key),
                    b.transport,
                    &b.physical_key,
                    b.vendor_id,
                    b.product_id,
                    &b.name,
                    b.stream_id,
                ))
        });

        // Cap to max_slots; overflow streams are suppressed deterministically.
        let live = |d: &DiscoveredDevice| self.slots.iter().any(|s| s.physical_key == d.physical_key);
        if winners.len() > self.max_slots && self.preferred_order.is_empty() {
            // Remembering an old P1 is not a license to evict one of four live players.
            let mut vacant = self.max_slots.saturating_sub(winners.iter().filter(|d| live(d)).count());
            winners.retain(|d| {
                if live(d) { return true; }
                if vacant > 0 { vacant -= 1; return true; }
                suppressed.insert(d.stream_id);
                false
            });
        } else if winners.len() > self.max_slots {
            for overflow in winners.drain(self.max_slots..) { suppressed.insert(overflow.stream_id); }
        }
        if self.preferred_order.is_empty() && winners.iter().any(|d| !live(d))
            && winners.iter().filter(|d| !live(d)).all(|d| !self.hotplug_order.contains(&d.physical_key)) {
            // A simultaneous replacement fills the vacated seat, rather than renumbering
            // the surviving P2-P4. Genuine returning identities use their remembered rank.
            let mut fixed = vec![None; winners.len()];
            let mut loose = Vec::new();
            for d in winners {
                let old = self.slots.iter().find(|s| s.physical_key == d.physical_key);
                if let Some(place) = old.and_then(|s| fixed.get_mut(s.slot)) { *place = Some(d); }
                else { loose.push(d); }
            }
            let mut loose = loose.into_iter();
            winners = fixed.into_iter().filter_map(|seat| seat.or_else(|| loose.next())).collect();
        }

        let new_paths: HashMap<u32, Option<String>> = winners
            .iter().map(|d| (d.stream_id, d.device_path.clone())).collect();
        let new_slots: Vec<SlotAssignment> = winners
            .into_iter()
            .enumerate()
            .map(|(slot, d)| SlotAssignment {
                slot,
                stream_id: d.stream_id,
                physical_key: d.physical_key.clone(),
                name: d.name.clone(),
                transport: d.transport,
                source: d.source,
            })
            .collect();

        // 3. Diff previous vs new active physical keys & streams.
        let prev_by_key: HashMap<PhysicalDeviceKey, (u32, InputSourceKind, TransportKind)> = self
            .slots
            .iter()
            .map(|s| (s.physical_key.clone(), (s.stream_id, s.source, s.transport)))
            .collect();
        let next_keys: BTreeSet<PhysicalDeviceKey> =
            new_slots.iter().map(|s| s.physical_key.clone()).collect();

        for slot in &new_slots {
            if !self.hotplug_order.contains(&slot.physical_key) {
                self.hotplug_order.push(slot.physical_key.clone());
            }
        }
        // Persist a replacement's position between inventory snapshots, leaving absent
        // identities in the ranking so a later return to a free seat can recover affinity.
        let mut ordered = new_slots.iter();
        for key in &mut self.hotplug_order {
            if next_keys.contains(key) && let Some(s) = ordered.next() { *key = s.physical_key.clone(); }
        }
        // Retain up to one additional full set for quick reattachment. No device
        // absent from this snapshot can keep P1 empty or consume one of P1-P4.
        while self.hotplug_order.len() > 2 * self.max_slots {
            let Some(old) = self.hotplug_order.iter().position(|k| !next_keys.contains(k)) else { break };
            self.hotplug_order.remove(old);
        }

        let mut connected_keys = Vec::new();
        for s in &new_slots {
            if !prev_by_key.contains_key(&s.physical_key) {
                connected_keys.push(s.physical_key.clone());
            }
        }

        let mut disconnected_keys = Vec::new();
        let mut disconnect_releases = Vec::new();
        for old in &self.slots {
            if !next_keys.contains(&old.physical_key) {
                disconnected_keys.push(old.physical_key.clone());
            }
            if !new_slots.iter().any(|s| s.physical_key == old.physical_key && s.stream_id == old.stream_id && s.source == old.source
                && s.transport == old.transport
                && new_paths.get(&s.stream_id) == self.slot_paths.get(&old.stream_id)) {
                self.active_samples.remove(&old.stream_id);
                self.reconnect_suppression.remove(&old.stream_id);
                self.awaiting_clean_reconnect.remove(&old.stream_id);
                if !self.released_before_inventory.remove(&old.stream_id) {
                    disconnect_releases.push(neutral_sample(old.stream_id));
                }
            }
        }

        // Also release any active sample whose stream_id switched (e.g. evdev -> SDL3 takeover).
        let next_stream_ids: BTreeSet<u32> = new_slots.iter().map(|s| s.stream_id).collect();
        let stale_streams: Vec<u32> = self
            .active_samples
            .keys()
            .copied()
            .filter(|id| !next_stream_ids.contains(id))
            .collect();
        for id in stale_streams {
            self.active_samples.remove(&id);
            self.reconnect_suppression.remove(&id);
            self.awaiting_clean_reconnect.insert(id);
            if !disconnect_releases.iter().any(|s| s.id == id) {
                disconnect_releases.push(neutral_sample(id));
            }
        }

        self.released_before_inventory.retain(|id| next_stream_ids.contains(id));
        self.awaiting_clean_reconnect.retain(|id| next_stream_ids.contains(id));
        // A recycled endpoint may retain its public ID and source while its transport changes.
        // Its persistent player rank is unchanged, but held controls belong to the retired stream.
        for s in &new_slots {
            if prev_by_key.get(&s.physical_key) != Some(&(s.stream_id, s.source, s.transport))
                || new_paths.get(&s.stream_id) != self.slot_paths.get(&s.stream_id) {
                self.awaiting_clean_reconnect.insert(s.stream_id);
            }
        }
        // Include the ordered source streams, not just the persistent keys:
        // reconnecting the same pad can leave the entire key order unchanged.
        if self.slots != new_slots || self.slot_paths != new_paths {
            self.invalidate_reorder_confirmations();
        }
        self.has_inventory = true;
        self.slots = new_slots.clone();
        self.slot_paths = new_paths;
        self.suppressed_stream_ids = suppressed.clone();

        ReconcileResult {
            slots: new_slots,
            suppressed_stream_ids: suppressed.into_iter().collect(),
            disconnect_releases,
            connected_keys,
            disconnected_keys,
        }
    }

    /// Capture at the displayed roster, before deferring input. Both the source
    /// and the destination are bound; neither index may be reinterpreted later.
    pub fn capture_reorder(&self, from_slot: usize, to_slot: usize) -> Option<ReorderTicket> {
        if !self.has_inventory
            || from_slot == to_slot
            || from_slot >= self.slots.len()
            || to_slot >= self.slots.len()
            || !self.released_before_inventory.is_empty()
            || self.slots.iter().any(|s| s.physical_key.is_session_endpoint())
        {
            return None;
        }

        Some(ReorderTicket {
            epoch: Arc::clone(&self.reorder_epoch.0),
            from_slot,
            to_slot,
        })
    }

    /// Apply a captured move once. Rejection leaves live order and preference
    /// untouched. Callers must reconcile current input before confirming.
    pub fn confirm_reorder(&mut self, ticket: ReorderTicket) -> bool {
        if !Arc::ptr_eq(&self.reorder_epoch.0, &ticket.epoch) {
            return false;
        }
        self.reorder(ticket.from_slot, ticket.to_slot)
    }

    /// Retire gestures when their interaction layer closes without clearing the
    /// committed preference or changing ownership of any device.
    pub fn invalidate_reorder_confirmations(&mut self) {
        self.reorder_epoch = ReorderEpoch::default();
    }

    /// Immediate move of the current roster, e.g. restoring an existing order.
    /// A delayed UI action must use capture/confirm instead of passing old indices.
    pub fn reorder(&mut self, from_slot: usize, to_slot: usize) -> bool {
        if from_slot >= self.slots.len() || to_slot >= self.slots.len()
            || self.slots.iter().any(|s| s.physical_key.is_session_endpoint()) {
            return false;
        }
        if from_slot == to_slot {
            return true;
        }

        let moved = self.slots.remove(from_slot);
        self.slots.insert(to_slot, moved);
        for (idx, assignment) in self.slots.iter_mut().enumerate() {
            assignment.slot = idx;
        }

        // Persist the new active order at the front of preferred_order while keeping
        // any currently-disconnected preferred keys after them in relative order.
        let active_keys: Vec<PhysicalDeviceKey> =
            self.slots.iter().map(|s| s.physical_key.clone()).collect();
        let active_set: BTreeSet<PhysicalDeviceKey> = active_keys.iter().cloned().collect();
        let mut next_pref = active_keys;
        for old_key in &self.preferred_order {
            if !active_set.contains(old_key) {
                next_pref.push(old_key.clone());
            }
        }
        next_pref.truncate(2 * self.max_slots);
        self.preferred_order = next_pref;
        self.invalidate_reorder_confirmations();
        true
    }

    /// Move a specific physical controller to `target_slot`.
    pub fn move_to_slot(&mut self, key: &PhysicalDeviceKey, target_slot: usize) -> bool {
        let Some(from_slot) = self.slots.iter().position(|s| &s.physical_key == key) else {
            return false;
        };
        self.reorder(from_slot, target_slot)
    }

    /// Clear user-defined ordering so the next [`reconcile`](Self::reconcile) restores
    /// default deterministic transport ordering (`BuiltIn -> Usb -> Bluetooth`).
    pub fn reset_order(&mut self) {
        self.invalidate_reorder_confirmations();
        self.preferred_order.clear();
        self.hotplug_order.clear();
    }

    /// Filter a live [`LauncherPadFrame`] through the slot manager:
    ///
    /// 1. Drops suppressed duplicate streams (preventing SDL3 + evdev double input).
    /// 2. Deduplicates any duplicate stream IDs and sanitizes non-finite axes.
    /// 3. Orders samples to match active slot assignments.
    /// 4. Emits clean neutral release samples for any previously active stream that
    ///    disappeared mid-frame, and arms the reconnect guard so a reconnecting pad
    ///    with held buttons/axes never causes stuck inputs or phantom repeats.
    pub fn filter_frame(&mut self, frame: &mut LauncherPadFrame) -> Vec<LauncherPadSample> {
        let mut unique: Vec<LauncherPadSample> = Vec::with_capacity(frame.pads.len().min(self.max_slots));
        for mut sample in frame.pads.drain(..) {
            if self.suppressed_stream_ids.contains(&sample.id)
                || (self.has_inventory && !self.slots.iter().any(|slot| slot.stream_id == sample.id)) {
                continue;
            }
            sanitize_sample(&mut sample);
            if let Some(existing) = unique.iter_mut().find(|p| p.id == sample.id) {
                *existing = sample;
            } else if unique.len() < self.max_slots {
                unique.push(sample);
            }
        }

        // Order samples by active slot assignment when slots are populated.
        if !self.slots.is_empty() {
            unique.sort_by_key(|s| {
                self.slots
                    .iter()
                    .position(|slot| slot.stream_id == s.id)
                    .unwrap_or(usize::MAX)
            });
        }

        let present_ids: BTreeSet<u32> = unique.iter().map(|s| s.id).collect();

        // Emit neutral release for any stream that was active and disappeared.
        let mut disconnect_releases = Vec::new();
        let vanished: Vec<u32> = self
            .active_samples
            .keys()
            .copied()
            .filter(|id| !present_ids.contains(id))
            .collect();
        if !vanished.is_empty() {
            self.invalidate_reorder_confirmations();
        }
        for id in vanished {
            self.active_samples.remove(&id);
            self.reconnect_suppression.remove(&id);
            self.awaiting_clean_reconnect.insert(id);
            if self.has_inventory { self.released_before_inventory.insert(id); }
            disconnect_releases.push(neutral_sample(id));
        }

        // Apply zero-stuck-button guard for newly reconnected streams.
        for sample in &mut unique {
            self.released_before_inventory.remove(&sample.id);
            if self.awaiting_clean_reconnect.remove(&sample.id) {
                if !is_neutral_sample(sample) {
                    let mut guard = *sample;
                    if suppress_until_neutral(&mut guard, sample) {
                        self.reconnect_suppression.insert(sample.id, guard);
                    }
                }
            } else {
                let clear_guard = match self.reconnect_suppression.get_mut(&sample.id) {
                    Some(guard) => !suppress_until_neutral(guard, sample),
                    None => false,
                };
                if clear_guard {
                    self.reconnect_suppression.remove(&sample.id);
                }
            }
            self.active_samples.insert(sample.id, *sample);
        }

        frame.connected = unique.len();
        frame.pads = unique;
        disconnect_releases
    }

    /// Cleanly release all held buttons/axes on every active stream and restore all
    /// tracked original device ownerships in LIFO order. Safe to call multiple times.
    pub fn shutdown(&mut self) -> ExitCleanupReport {
        self.invalidate_reorder_confirmations();
        let mut ids: BTreeSet<u32> = self.active_samples.keys().copied().collect();
        for slot in &self.slots {
            ids.insert(slot.stream_id);
        }
        let released_samples: Vec<LauncherPadSample> = ids.into_iter()
            .filter(|id| !self.released_before_inventory.contains(id))
            .map(neutral_sample).collect();

        self.active_samples.clear();
        self.released_before_inventory.clear();
        self.reconnect_suppression.clear();
        self.awaiting_clean_reconnect.clear();
        self.slots.clear();
        self.slot_paths.clear();
        self.hotplug_order.clear();
        self.has_inventory = false;
        self.suppressed_stream_ids.clear();

        let restored_ownerships = self.ownership.restore_all();

        ExitCleanupReport { released_samples, restored_ownerships }
    }
}

// ============================================================================
// G08.10: Back paddles P1–P4 mapping model
// ============================================================================

/// Odin 3 / Steam Deck back paddles (`P1`–`P4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Paddle {
    Paddle1,
    Paddle2,
    Paddle3,
    Paddle4,
}

impl Paddle {
    pub const ALL: [Self; 4] = [Self::Paddle1, Self::Paddle2, Self::Paddle3, Self::Paddle4];

    pub const fn index(self) -> usize {
        match self {
            Self::Paddle1 => 0,
            Self::Paddle2 => 1,
            Self::Paddle3 => 2,
            Self::Paddle4 => 3,
        }
    }

    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Paddle1),
            1 => Some(Self::Paddle2),
            2 => Some(Self::Paddle3),
            3 => Some(Self::Paddle4),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Paddle1 => "P1",
            Self::Paddle2 => "P2",
            Self::Paddle3 => "P3",
            Self::Paddle4 => "P4",
        }
    }

    /// Steam Deck / SDL3 paddle label matching `LiveInput::paddles` order (`[R4, L4, R5, L5]`).
    pub const fn steam_deck_label(self) -> &'static str {
        match self {
            Self::Paddle1 => "R4",
            Self::Paddle2 => "L4",
            Self::Paddle3 => "R5",
            Self::Paddle4 => "L5",
        }
    }
}

/// Standard gamepad action that a back paddle can emit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaddleAction {
    #[default]
    Unbound,
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    L3,
    R3,
}

impl PaddleAction {
    pub const ALL: [Self; 9] = [
        Self::Unbound,
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::Lb,
        Self::Rb,
        Self::L3,
        Self::R3,
    ];

    /// XInput button bitmask matching `pads::sdl_dyn::BUTTONS` and `LauncherPadSample::buttons`.
    pub const fn xinput_bit(self) -> u16 {
        match self {
            Self::Unbound => 0,
            Self::A => 0x1000,
            Self::B => 0x2000,
            Self::X => 0x4000,
            Self::Y => 0x8000,
            Self::Lb => 0x0100,
            Self::Rb => 0x0200,
            Self::L3 => 0x0040,
            Self::R3 => 0x0080,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Unbound => "Unbound",
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::Lb => "LB",
            Self::Rb => "RB",
            Self::L3 => "L3",
            Self::R3 => "R3",
        }
    }

    pub const fn is_bound(self) -> bool {
        !matches!(self, Self::Unbound)
    }
}

/// Action bindings for all four back paddles (`Paddle1`..`Paddle4`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaddleMapping {
    pub paddle1: PaddleAction,
    pub paddle2: PaddleAction,
    pub paddle3: PaddleAction,
    pub paddle4: PaddleAction,
}

impl PaddleMapping {
    pub const fn new(
        paddle1: PaddleAction,
        paddle2: PaddleAction,
        paddle3: PaddleAction,
        paddle4: PaddleAction,
    ) -> Self {
        Self { paddle1, paddle2, paddle3, paddle4 }
    }

    pub const fn get(&self, paddle: Paddle) -> PaddleAction {
        match paddle {
            Paddle::Paddle1 => self.paddle1,
            Paddle::Paddle2 => self.paddle2,
            Paddle::Paddle3 => self.paddle3,
            Paddle::Paddle4 => self.paddle4,
        }
    }

    pub fn set(&mut self, paddle: Paddle, action: PaddleAction) {
        match paddle {
            Paddle::Paddle1 => self.paddle1 = action,
            Paddle::Paddle2 => self.paddle2 = action,
            Paddle::Paddle3 => self.paddle3 = action,
            Paddle::Paddle4 => self.paddle4 = action,
        }
    }

    pub const fn is_all_unbound(&self) -> bool {
        !self.paddle1.is_bound()
            && !self.paddle2.is_bound()
            && !self.paddle3.is_bound()
            && !self.paddle4.is_bound()
    }

    /// Merge currently pressed back paddles (`[P1, P2, P3, P4]`) into an XInput button bitmask.
    pub fn apply_to_buttons(&self, mut buttons: u16, paddles: [bool; 4]) -> u16 {
        for paddle in Paddle::ALL {
            if paddles[paddle.index()] {
                buttons |= self.get(paddle).xinput_bit();
            }
        }
        buttons
    }

    /// Apply currently pressed back paddles directly onto a [`LauncherPadSample`].
    pub fn apply_to_sample(&self, sample: &mut LauncherPadSample, paddles: [bool; 4]) {
        sample.buttons = self.apply_to_buttons(sample.buttons, paddles);
    }
}

/// Validation or serialization error for [`PaddleConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaddleConfigError {
    UnsupportedVersion { found: u32, supported: u32 },
    InvalidAppId(AppId),
    Serialization(String),
}

impl fmt::Display for PaddleConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion { found, supported } => {
                write!(f, "unsupported paddle config version {found} (expected {supported})")
            }
            Self::InvalidAppId(app_id) => {
                write!(f, "invalid app_id {app_id} for per-game paddle override")
            }
            Self::Serialization(msg) => write!(f, "paddle config serialization error: {msg}"),
        }
    }
}

impl std::error::Error for PaddleConfigError {}

/// Global back-paddle bindings plus optional per-game overrides keyed by [`AppId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaddleConfig {
    pub version: u32,
    #[serde(default)]
    pub global: PaddleMapping,
    #[serde(default)]
    pub per_game: BTreeMap<AppId, PaddleMapping>,
}

impl Default for PaddleConfig {
    fn default() -> Self {
        Self {
            version: PADDLE_CONFIG_VERSION,
            global: PaddleMapping::default(),
            per_game: BTreeMap::new(),
        }
    }
}

impl PaddleConfig {
    /// Resolve the effective paddle mapping for `app_id`, falling back to `global`.
    pub fn effective_for_app(&self, app_id: Option<AppId>) -> &PaddleMapping {
        app_id
            .and_then(|id| self.per_game.get(&id))
            .unwrap_or(&self.global)
    }

    /// A copy for one polling frame (0 denotes the launcher). Never copy the override map.
    pub(super) fn effective_mapping(&self, app_id: AppId) -> Option<PaddleMapping> {
        let map = self.effective_for_app((app_id != 0).then_some(app_id));
        (!map.is_all_unbound()).then_some(*map)
    }

    pub fn set_global(&mut self, mapping: PaddleMapping) {
        self.global = mapping;
    }

    /// Set a per-game override. Rejects `app_id == 0`.
    pub fn set_app_override(
        &mut self,
        app_id: AppId,
        mapping: PaddleMapping,
    ) -> Result<(), PaddleConfigError> {
        if app_id == 0 {
            return Err(PaddleConfigError::InvalidAppId(app_id));
        }
        self.per_game.insert(app_id, mapping);
        Ok(())
    }

    pub fn clear_app_override(&mut self, app_id: AppId) -> bool {
        self.per_game.remove(&app_id).is_some()
    }

    pub fn has_app_override(&self, app_id: AppId) -> bool {
        self.per_game.contains_key(&app_id)
    }

    /// Validate schema version and per-game override keys.
    pub fn validate(&self) -> Result<(), PaddleConfigError> {
        if self.version != PADDLE_CONFIG_VERSION {
            return Err(PaddleConfigError::UnsupportedVersion {
                found: self.version,
                supported: PADDLE_CONFIG_VERSION,
            });
        }
        if self.per_game.contains_key(&0) {
            return Err(PaddleConfigError::InvalidAppId(0));
        }
        Ok(())
    }

    /// Validate and serialize to pretty JSON.
    pub fn to_json(&self) -> Result<String, PaddleConfigError> {
        self.validate()?;
        serde_json::to_string_pretty(self)
            .map_err(|e| PaddleConfigError::Serialization(e.to_string()))
    }

    /// Deserialize from JSON and validate schema/keys.
    pub fn from_json(raw: &str) -> Result<Self, PaddleConfigError> {
        let cfg: Self = serde_json::from_str(raw)
            .map_err(|e| PaddleConfigError::Serialization(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }
}


const MAX_PADDLE_CONFIG_BYTES: u64 = 128 * 1024;

/// A missing, unsupported or malformed private config leaves physical input untouched.
pub(super) fn load_paddle_config(path: &Path) -> PaddleConfig {
    let read = || -> Option<PaddleConfig> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_PADDLE_CONFIG_BYTES { return None; }
        let file = std::fs::File::open(path).ok()?;
        if !file.metadata().ok()?.is_file() { return None; }
        let mut raw = String::new();
        file.take(MAX_PADDLE_CONFIG_BYTES + 1).read_to_string(&mut raw).ok()?;
        if raw.len() as u64 > MAX_PADDLE_CONFIG_BYTES { return None; }
        PaddleConfig::from_json(&raw).ok()
    };
    read().unwrap_or_default()
}

/// Stage in the same directory. An invalid, oversized, or failed write cannot
/// truncate the previously working file, including on Windows.
pub(super) fn save_paddle_config(path: &Path, cfg: &PaddleConfig) -> io::Result<()> {
    use std::io::{Error, ErrorKind};
    cfg.validate().map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
    let parent = path.parent().ok_or(ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(ErrorKind::InvalidInput.into()),
        Err(err) if err.kind() != ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(tmp.as_file_mut(), cfg).map_err(Error::other)?;
    if tmp.as_file().metadata()?.len() > MAX_PADDLE_CONFIG_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "paddle config exceeds size limit"));
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path).map(|_| ()).map_err(|e| e.error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pads::TouchpadFinger;

    fn dev(
        stream_id: u32,
        vid: u16,
        pid: u16,
        serial_or_phys: Option<&str>,
        name: &str,
        transport: TransportKind,
        source: InputSourceKind,
    ) -> DiscoveredDevice {
        DiscoveredDevice {
            stream_id,
            physical_key: PhysicalDeviceKey::from_hardware(vid, pid, serial_or_phys, name),
            name: name.to_string(),
            vendor_id: vid,
            product_id: pid,
            transport,
            source,
            device_path: serial_or_phys.map(str::to_string),
        }
    }

    fn pad(id: u32, buttons: u16) -> LauncherPadSample {
        LauncherPadSample { id, buttons, ..Default::default() }
    }

    #[test]
    fn deduplicates_sdl3_and_evdev_for_same_physical_device() {
        let mut mgr = ControllerSlotManager::default();
        let builtin_sdl = dev(
            10,
            0x2dc8,
            0x3106,
            None,
            "AYN Odin 3 Gamepad",
            TransportKind::BuiltIn,
            InputSourceKind::Sdl3,
        );
        // Same physical device reported by Linux evdev with a transient /dev/input/event4 path.
        let builtin_evdev = dev(
            101,
            0x2dc8,
            0x3106,
            Some("/dev/input/event4"),
            "AYN Odin 3 Gamepad",
            TransportKind::BuiltIn,
            InputSourceKind::Evdev,
        );

        assert_eq!(builtin_sdl.physical_key, builtin_evdev.physical_key);

        let res = mgr.reconcile(&[builtin_evdev.clone(), builtin_sdl.clone()]);
        assert_eq!(res.slots.len(), 1);
        assert_eq!(res.slots[0].stream_id, 10);
        assert_eq!(res.slots[0].source, InputSourceKind::Sdl3);
        assert_eq!(res.suppressed_stream_ids, vec![101]);

        // Incoming frame carrying both SDL3 and evdev samples must drop the evdev duplicate.
        let mut frame = LauncherPadFrame {
            connected: 2,
            pads: vec![pad(10, 0x1000), pad(101, 0x1000)],
        };
        let releases = mgr.filter_frame(&mut frame);
        assert!(releases.is_empty());
        assert_eq!(frame.connected, 1);
        assert_eq!(frame.pads.len(), 1);
        assert_eq!(frame.pads[0].id, 10);
    }

    #[test]
    fn deterministic_slot_assignment_and_user_reorder_persist_across_hotplug() {
        let mut mgr = ControllerSlotManager::default();
        let bt = dev(
            30,
            0x054c,
            0x0ce6,
            Some("aa:bb:cc:dd:ee:01"),
            "DualSense Wireless",
            TransportKind::Bluetooth,
            InputSourceKind::Sdl3,
        );
        let usb = dev(
            20,
            0x045e,
            0x02ea,
            Some("usb-0000:00:14.0-1"),
            "Xbox One USB",
            TransportKind::Usb,
            InputSourceKind::Sdl3,
        );
        let builtin = dev(
            10,
            0x2dc8,
            0x3106,
            Some("platform-odin-pad"),
            "Odin 3 Built-in",
            TransportKind::BuiltIn,
            InputSourceKind::Sdl3,
        );

        // Regardless of discovery order, default priority is BuiltIn -> Usb -> Bluetooth.
        let res = mgr.reconcile(&[bt.clone(), usb.clone(), builtin.clone()]);
        assert_eq!(
            res.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(),
            vec![10, 20, 30]
        );

        // User moves Bluetooth controller (slot 2) to slot 0 (Player 1).
        assert!(mgr.reorder(2, 0));
        assert_eq!(
            mgr.slots().iter().map(|s| s.stream_id).collect::<Vec<_>>(),
            vec![30, 10, 20]
        );

        // Unplug Bluetooth controller -> remaining slots keep relative order (BuiltIn, Usb).
        let unplug = mgr.reconcile(&[usb.clone(), builtin.clone()]);
        assert_eq!(
            unplug.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(unplug.disconnected_keys, vec![bt.physical_key.clone()]);
        assert_eq!(unplug.disconnect_releases, vec![neutral_sample(30)]);

        // Reconnect Bluetooth controller with a new stream_id -> returns to Player 1 (slot 0)!
        let mut bt_reconnected = bt.clone();
        bt_reconnected.stream_id = 31;
        let replug = mgr.reconcile(&[usb.clone(), builtin.clone(), bt_reconnected]);
        assert_eq!(
            replug.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(),
            vec![31, 10, 20]
        );
        assert_eq!(replug.connected_keys, vec![bt.physical_key.clone()]);

        // Frame samples are automatically ordered to match active slot order.
        let mut frame = LauncherPadFrame {
            connected: 3,
            pads: vec![pad(20, 0), pad(10, 0), pad(31, 0)],
        };
        mgr.filter_frame(&mut frame);
        assert_eq!(
            frame.pads.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![31, 10, 20]
        );

        // Resetting order restores deterministic BuiltIn -> Usb -> Bluetooth.
        mgr.reset_order();
        let reset = mgr.reconcile(&[bt, usb, builtin]);
        assert_eq!(
            reset.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
    }

    #[test]
    fn disconnect_releases_held_controls_and_reconnect_prevents_stuck_buttons() {
        let mut mgr = ControllerSlotManager::default();
        let pad_dev = dev(
            7,
            0x045e,
            0x02ea,
            Some("usb-1"),
            "Xbox Pad",
            TransportKind::Usb,
            InputSourceKind::Sdl3,
        );
        mgr.reconcile(&[pad_dev.clone()]);

        // First neutral frame clears initial connect guard.
        let mut neutral = LauncherPadFrame { connected: 1, pads: vec![pad(7, 0)] };
        assert!(mgr.filter_frame(&mut neutral).is_empty());

        // Player holds A + stick + trigger + touchpad.
        let held = LauncherPadSample {
            id: 7,
            glyph_family: None,
            fallback_quicktest: None,
            buttons: 0x1000,
            misc: true,
            lx: 0.95,
            ly: -0.8,
            rx: 0.0,
            ry: 0.0,
            lt: 0.9,
            rt: 0.0,
            touchpads: [
                TouchpadFinger { down: true, click: true, x: 0.5, y: 0.5 },
                TouchpadFinger::default(),
            ],
        };
        let mut active = LauncherPadFrame { connected: 1, pads: vec![held] };
        assert!(mgr.filter_frame(&mut active).is_empty());
        assert_eq!(active.pads, vec![held]);

        // Controller abruptly disconnects while buttons & axes are held -> clean neutral release!
        let mut empty = LauncherPadFrame { connected: 0, pads: vec![] };
        let releases = mgr.filter_frame(&mut empty);
        assert_eq!(releases, vec![neutral_sample(7)]);

        // Reconnect while A & left stick are still held -> suppressed until released (no phantom repeat).
        let mut reconnected_held = LauncherPadFrame { connected: 1, pads: vec![held] };
        assert!(mgr.filter_frame(&mut reconnected_held).is_empty());
        assert_eq!(reconnected_held.pads, vec![neutral_sample(7)]);

        // Once controls return to neutral, subsequent fresh presses pass through cleanly.
        let mut settled = LauncherPadFrame { connected: 1, pads: vec![pad(7, 0)] };
        mgr.filter_frame(&mut settled);
        let mut fresh_press = LauncherPadFrame { connected: 1, pads: vec![pad(7, 0x1000)] };
        mgr.filter_frame(&mut fresh_press);
        assert_eq!(fresh_press.pads, vec![pad(7, 0x1000)]);
    }

    #[test]
    fn duplicate_source_takeover_releases_and_arms_only_the_new_stream() {
        let mut mgr = ControllerSlotManager::default();
        let mut xb = dev(7, 0x045e, 0x028e, Some("composite-0"), "xb360", TransportKind::BuiltIn, InputSourceKind::Evdev);
        xb.physical_key = PhysicalDeviceKey::from_raw("inputplumber:odin0");
        let mut deck = xb.clone(); deck.stream_id = 9; deck.name = "deck-uhid".into(); deck.source = InputSourceKind::Sdl3;
        mgr.reconcile(&[xb.clone()]);
        let mut frame = LauncherPadFrame { connected: 1, pads: vec![pad(7, 0)] }; mgr.filter_frame(&mut frame);
        frame.pads[0].buttons = 0xffff; mgr.filter_frame(&mut frame);
        let changed = mgr.reconcile(&[deck.clone(), xb, deck]);
        assert_eq!(changed.slots.len(), 1);
        assert_eq!(changed.suppressed_stream_ids, [7]);
        assert_eq!(changed.disconnect_releases, [neutral_sample(7)]);
        frame.pads = vec![LauncherPadSample { id: 9, buttons: 0xffff, lt: 1., rx: 1., ..Default::default() }];
        mgr.filter_frame(&mut frame); assert_eq!(frame.pads, [neutral_sample(9)]);
        mgr.reconcile(&[]);
        frame.pads = vec![pad(9, 0xffff)]; mgr.filter_frame(&mut frame);
        assert!(frame.pads.is_empty()); assert_eq!(frame.connected, 0);
    }

    #[test]
    fn frame_then_inventory_disconnect_releases_once_and_a_reused_id_rearms() {
        let first = dev(7, 1, 2, Some("bt-controller-a"), "Twin", TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let second = dev(7, 1, 2, Some("usb-controller-b"), "Twin", TransportKind::Usb, InputSourceKind::Evdev);
        let mut mgr = ControllerSlotManager::default();
        mgr.reconcile(std::slice::from_ref(&first));
        let mut frame = LauncherPadFrame { connected: 1, pads: vec![pad(7, 0)] };
        mgr.filter_frame(&mut frame);
        frame.pads[0].buttons = 0xffff;
        mgr.filter_frame(&mut frame);
        frame.pads.clear();
        assert_eq!(mgr.filter_frame(&mut frame), [neutral_sample(7)]);
        let ambiguous = mgr.reconcile(&[first, second.clone()]);
        assert!(ambiguous.slots.is_empty());
        assert_eq!(ambiguous.suppressed_stream_ids, [7]);
        assert!(ambiguous.disconnect_releases.is_empty());
        frame.pads = vec![pad(7, 0xffff)];
        mgr.filter_frame(&mut frame);
        assert!(frame.pads.is_empty());
        let unambiguous = mgr.reconcile(&[second]);
        assert_eq!(unambiguous.slots.len(), 1);
        frame.pads = vec![pad(7, 0xffff)];
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [neutral_sample(7)]);
    }

    #[test]
    fn backend_takeover_with_same_number_releases_all_controls_and_rearms() {
        let mut dev = dev(9, 2, 3, Some("usb-device-a"), "Pad", TransportKind::Usb, InputSourceKind::Evdev);
        let mut mgr = ControllerSlotManager::default();
        mgr.reconcile(std::slice::from_ref(&dev));
        let mut frame = LauncherPadFrame { connected: 1, pads: vec![pad(9, 0)] };
        mgr.filter_frame(&mut frame);
        let held = LauncherPadSample {
            buttons: u16::MAX, misc: true, lx: -1.0, ly: 1.0, rx: 1.0, ry: -1.0, lt: 1.0, rt: 1.0,
            touchpads: [TouchpadFinger { down: true, click: true, x: 1.0, y: 1.0 }; 2], ..pad(9, 0)
        };
        frame.pads[0] = held;
        mgr.filter_frame(&mut frame);
        dev.source = InputSourceKind::Sdl3;
        assert_eq!(mgr.reconcile(&[dev]).disconnect_releases, [neutral_sample(9)]);
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [neutral_sample(9)]);
        frame.pads[0] = neutral_sample(9);
        mgr.filter_frame(&mut frame);
        frame.pads[0] = held;
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [held]);
        frame.pads.clear();
        assert_eq!(mgr.filter_frame(&mut frame), [neutral_sample(9)]);
        assert!(mgr.shutdown().released_samples.is_empty());
    }

    #[test]
    fn live_bt_keeps_p1_while_usb_slots_fill_and_pinned_targets_change() {
        use InputSourceKind::{Evdev, Sdl3};
        use TransportKind::{Bluetooth, BuiltIn, Usb};
        let bt = dev(90, 1, 1, Some("bt-serial"), "External BT", Bluetooth, Sdl3);
        let usb = dev(20, 2, 2, Some("usb-serial"), "External USB", Usb, Sdl3);
        let other = dev(40, 2, 2, Some("different-serial"), "External USB", Usb, Sdl3);
        let deck = dev(10, 0x28de, 0x1205, Some("sdl-10-3#ip=odin-0"), "deck-uhid", BuiltIn, Sdl3);
        let ds5 = dev(11, 0x054c, 0x0ce6, Some("linux-event4-19#ip=odin-0"), "ds5", BuiltIn, Evdev);
        let xb = dev(12, 0x045e, 0x028e, Some("sdl-12-21#ip=odin-0"), "xb360", BuiltIn, Sdl3);
        let mut m = ControllerSlotManager::new(usize::MAX);
        let ids = |r: &ReconcileResult| r.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>();
        m.reconcile(std::slice::from_ref(&bt));
        let joined = m.reconcile(&[deck.clone(), other.clone(), usb.clone(), bt.clone(), ds5.clone()]);
        assert_eq!(joined.slots.len(), 4);
        assert_eq!(joined.slots[0].stream_id, 90);
        assert_eq!(joined.suppressed_stream_ids, [11]);
        let ds = m.reconcile(&[usb.clone(), bt.clone(), ds5.clone(), other.clone()]);
        assert_eq!(ds.slots[1].stream_id, 11);
        assert_eq!(ds.disconnect_releases, [neutral_sample(10)]);
        let unpl = m.reconcile(&[usb.clone(), other.clone(), xb.clone()]);
        assert_eq!(unpl.slots[0].stream_id, 12);
        assert!(unpl.slots.iter().enumerate().all(|(i,s)| s.slot == i));
        let mut again = bt.clone();
        again.stream_id = 199;
        let back = m.reconcile(&[other.clone(), xb.clone(), again.clone(), usb.clone(), ds5]);
        assert_eq!(ids(&back), [199, 12, joined.slots[2].stream_id, joined.slots[3].stream_id]);
        assert!(!m.reorder(usize::MAX, 0) && !m.move_to_slot(&again.physical_key, usize::MAX));
        let extra = dev(22, 3, 3, Some("new"), "Fifth", Usb, Sdl3);
        let cap = m.reconcile(&[extra, other, usb, xb, again]);
        assert_eq!(ids(&cap), ids(&back));
        assert_eq!(cap.suppressed_stream_ids, [22]);
    }

    #[test]
    fn hotplug_replacement_preserves_live_middle_seats_and_no_stale_p1_eviction() {
        let pad = |id| dev(id, 1, 1, Some(&format!("port-{id}")), "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
        let mut m = ControllerSlotManager::default();
        let order = |m: &mut ControllerSlotManager, ids: &[u32]| {
            let devices: Vec<_> = ids.iter().map(|&id| pad(id)).collect();
            m.reconcile(&devices).slots.into_iter().map(|s| s.stream_id).collect::<Vec<_>>()
        };
        assert_eq!(order(&mut m, &[1,2,3,4]), [1,2,3,4]);
        assert_eq!(order(&mut m, &[5,4,1,3]), [1,5,3,4]);
        assert_eq!(order(&mut m, &[3,1,4,5]), [1,5,3,4]);
        assert_eq!(order(&mut m, &[6,5,3,4]), [6,5,3,4]);
        assert_eq!(order(&mut m, &[1,6,5,3,4]), [6,5,3,4]);
        assert_eq!(order(&mut m, &[1,5,3,4]), [1,5,3,4]);
    }

    #[test]
    fn four_player_bindings_ignore_generation_but_distinguish_same_model_serials() {
        let key = |id: u32, token: &str| PhysicalDeviceKey::from_hardware(42, 2,
            Some(&format!("sdl-{id}-1#hw={token}")), "Twin");
        let base: Vec<_> = ["61", "62", "63", "64"].into_iter().enumerate().map(|(i,t)| {
            let mut d = dev(i as u32, 42, 2, None, "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
            d.physical_key = key(i as u32, t); d
        }).collect();
        let mut m = ControllerSlotManager::default(); m.reconcile(&base); assert!(m.reorder(3, 0));
        m.reconcile(&[]);
        let mut returned = base.clone(); returned.reverse();
        for d in &mut returned { d.stream_id += 20; }
        assert_eq!(m.reconcile(&returned).slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(), [23,20,21,22]);
        assert_eq!(PhysicalDeviceKey::from_hardware(0x28de, 0x1205, Some("sdl-1-4#ip=odin-0"), "Deck"),
                   PhysicalDeviceKey::from_hardware(0x045e, 0x028e, Some("linux-event2-9#ip=odin-0"), "XB"));
        assert_eq!(key(1, "64"), key(11, "64")); assert_ne!(key(1, "61"), key(1, "64"));
    }

    fn w52_reorder_fixture() -> [DiscoveredDevice; 3] {
        [
            dev(10, 1, 2, Some("sdl-10-1#ip=odin-0"), "Built-in", TransportKind::BuiltIn, InputSourceKind::Sdl3),
            dev(20, 42, 2, Some("sdl-20-1#hw=61"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3),
            dev(30, 42, 2, Some("sdl-30-1#hw=62"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3),
        ]
    }

    #[test]
    fn saved_order_survives_start_without_the_preferred_twin() {
        let [built_in, first_twin, preferred_twin] = w52_reorder_fixture();
        let preferred = vec![
            preferred_twin.physical_key.clone(),
            built_in.physical_key.clone(),
            first_twin.physical_key.clone(),
        ];
        let mut manager = ControllerSlotManager::with_saved_order(preferred.clone());
        let streams = |result: ReconcileResult| {
            result.slots.into_iter().map(|slot| slot.stream_id).collect::<Vec<u32>>()
        };

        // The absent preferred pad neither reserves a seat nor gets discarded
        // merely because the two visible entries are already in their order.
        assert_eq!(streams(manager.reconcile(&[])), Vec::<u32>::new());
        assert_eq!(streams(manager.reconcile(&[first_twin.clone(), built_in.clone()])), [10, 20]);
        assert_eq!(manager.preferred_order(), preferred);
        let stale = manager.capture_reorder(1, 0).unwrap();

        // Replug the identically named pad on a fresh reader stream.
        let mut returned = preferred_twin;
        returned.stream_id = 31;
        assert_eq!(streams(manager.reconcile(&[first_twin.clone(), returned.clone(), built_in.clone()])), [31, 10, 20]);
        assert!(!manager.confirm_reorder(stale));
        let pressed = manager.capture_reorder(2, 1).unwrap();
        let repeated = manager.capture_reorder(2, 1).unwrap();
        assert!(manager.confirm_reorder(pressed));
        assert!(!manager.confirm_reorder(repeated));
        assert_eq!(streams(manager.reconcile(&[returned, built_in, first_twin])), [31, 20, 10]);
    }

    #[test]
    fn w52_reorder_rejects_recycled_stream_and_same_hardware_new_generation() {
        let [builtin, first, second] = w52_reorder_fixture();
        let mut m = ControllerSlotManager::default();
        m.reconcile(&[builtin.clone(), first.clone(), second.clone()]);
        assert!(m.reorder(1, 2));
        let saved = m.preferred_order().to_vec();

        let move_out = m.capture_reorder(2, 1).unwrap();
        let replacement = dev(20, 42, 2, Some("sdl-20-2#hw=63"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
        assert_ne!(first.physical_key, replacement.physical_key);
        m.reconcile(&[second.clone(), replacement, builtin.clone()]);
        let active = m.slots().to_vec();
        assert_eq!(active.iter().map(|s| s.stream_id).collect::<Vec<_>>(), [10, 30, 20]);
        assert!(!m.confirm_reorder(move_out));
        assert_eq!(m.slots(), active);
        assert_eq!(m.preferred_order(), saved);

        m.reconcile(&[builtin.clone(), first.clone(), second.clone()]);
        let move_out = m.capture_reorder(2, 1).unwrap();
        let returning = dev(21, 42, 2, Some("sdl-21-3#hw=61"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
        assert_eq!(first.physical_key, returning.physical_key);
        m.reconcile(&[returning, builtin, second]);
        assert!(!m.confirm_reorder(move_out));
        assert_eq!(m.preferred_order(), saved);
        assert_eq!(m.slots().iter().map(|s| s.stream_id).collect::<Vec<_>>(), [10, 30, 21]);
    }

    #[test]
    fn w52_reorder_rejects_aba_but_allows_one_fresh_confirmation() {
        let [builtin, first, second] = w52_reorder_fixture();
        let all = [builtin.clone(), first, second.clone()];
        let mut m = ControllerSlotManager::default();
        m.reconcile(&all);
        let original = m.slots().to_vec();
        let before_hotplug = m.capture_reorder(1, 2).unwrap();
        m.reconcile(&[builtin, second]);
        m.reconcile(&all);
        assert_eq!(m.slots(), original);
        assert!(!m.confirm_reorder(before_hotplug));
        assert!(m.preferred_order().is_empty());

        let before_swap = m.capture_reorder(1, 2).unwrap();
        assert!(m.reorder(1, 2));
        assert!(m.reorder(2, 1));
        assert_eq!(m.slots(), original);
        assert!(!m.confirm_reorder(before_swap));

        let first_confirm = m.capture_reorder(1, 2).unwrap();
        let replay = m.capture_reorder(1, 2).unwrap();
        m.reconcile(&[all[2].clone(), all[1].clone(), all[0].clone()]);
        assert!(m.confirm_reorder(first_confirm));
        assert!(!m.confirm_reorder(replay));
        assert_eq!(m.slots().iter().map(|s| s.stream_id).collect::<Vec<_>>(), [10, 30, 20]);
    }

    #[test]
    fn w52_reorder_requires_a_new_gesture_after_frame_loss_before_discovery() {
        let all = w52_reorder_fixture();
        let mut m = ControllerSlotManager::default();
        m.reconcile(&all);
        let mut frame = LauncherPadFrame {
            connected: 3,
            pads: vec![pad(10, 0), pad(20, 0), pad(30, 0)],
        };
        m.filter_frame(&mut frame);
        let old = m.capture_reorder(1, 2).unwrap();

        frame.pads.retain(|p| p.id != 20);
        assert_eq!(m.filter_frame(&mut frame), [neutral_sample(20)]);
        assert_eq!(m.slots().len(), 3);
        assert!(!m.confirm_reorder(old));
        assert!(m.capture_reorder(1, 2).is_none());
        assert!(m.preferred_order().is_empty());

        frame.pads.push(pad(20, 0));
        assert!(m.filter_frame(&mut frame).is_empty());
        let fresh = m.capture_reorder(1, 2).unwrap();
        assert!(m.confirm_reorder(fresh));
    }

    #[test]
    fn same_number_backend_handoff_retires_only_the_old_reorder_gesture() {
        let [builtin, first, mut second] = w52_reorder_fixture();
        assert_eq!(first.name, second.name);
        assert_ne!(first.physical_key, second.physical_key);
        second.source = InputSourceKind::Evdev;
        let saved = vec![
            builtin.physical_key.clone(),
            first.physical_key.clone(),
            second.physical_key.clone(),
        ];
        let mut manager = ControllerSlotManager::with_saved_order(saved.clone());
        let before = manager.reconcile(&[first.clone(), second.clone(), builtin.clone()]).slots;
        let stale = manager.capture_reorder(1, 2).unwrap();

        // No row moves and no displayed name, stream number or physical key
        // changes. The destination nevertheless became a different input source.
        second.source = InputSourceKind::Sdl3;
        let handoff = manager.reconcile(&[second.clone(), builtin.clone(), first.clone()]);
        let mut shown = before;
        shown[2].source = InputSourceKind::Sdl3;
        assert_eq!(handoff.slots, shown);
        assert_eq!(handoff.disconnect_releases, [neutral_sample(30)]);
        assert!(!manager.confirm_reorder(stale), "old backend's gesture was accepted");
        assert_eq!(manager.slots(), shown);
        assert_eq!(manager.preferred_order(), saved);

        let fresh = manager.capture_reorder(1, 2).unwrap();
        let replay = manager.capture_reorder(1, 2).unwrap();
        assert_eq!(manager.reconcile(&[builtin, first, second]).slots, shown);
        assert!(manager.confirm_reorder(fresh));
        assert!(!manager.confirm_reorder(replay));
        assert_eq!(manager.preferred_order(), [saved[0].clone(), saved[2].clone(), saved[1].clone()]);
        assert_eq!(manager.slots().iter().map(|s| (s.slot, s.stream_id)).collect::<Vec<_>>(),
            [(0, 10), (1, 30), (2, 20)]);
    }

    #[test]
    fn ambiguous_same_name_stream_withdrawal_does_not_revive_old_reorder_on_aba() {
        let [builtin, first, second] = w52_reorder_fixture();
        assert_eq!(first.name, second.name);
        assert_ne!(first.physical_key, second.physical_key);
        let original = [builtin.clone(), first.clone(), second.clone()];
        let mut manager = ControllerSlotManager::default();
        let shown = manager.reconcile(&original).slots;
        let mut frame = LauncherPadFrame {
            connected: 3,
            pads: vec![pad(10, 0), pad(20, 0), pad(30, 0)],
        };
        manager.filter_frame(&mut frame);
        let stale = manager.capture_reorder(2, 1).unwrap();

        // A recycled stream is briefly claimed by two physical controllers.
        // Withdraw both rows instead of assigning the ambiguous sample to either.
        let mut duplicate = second.clone();
        duplicate.stream_id = first.stream_id;
        let withdrawn = manager.reconcile(&[duplicate, builtin.clone(), first.clone()]);
        assert_eq!(withdrawn.slots, [shown[0].clone()]);
        assert_eq!(withdrawn.suppressed_stream_ids, [20]);
        assert_eq!(withdrawn.disconnect_releases, [neutral_sample(20), neutral_sample(30)]);
        assert!(manager.capture_reorder(0, 1).is_none());
        frame.pads = vec![pad(20, 0x1000), pad(10, 0)];
        assert!(manager.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [pad(10, 0)]);

        // The visual roster is byte-for-byte the original again. Old positional
        // intent must still fail; the fresh gesture moves only the chosen twin.
        assert_eq!(manager.reconcile(&[second.clone(), first.clone(), builtin.clone()]).slots, shown);
        assert!(!manager.confirm_reorder(stale), "withdrawn presentation revived its gesture");
        assert_eq!(manager.slots(), shown);
        assert!(manager.preferred_order().is_empty());
        let fresh = manager.capture_reorder(2, 1).unwrap();
        assert!(manager.confirm_reorder(fresh));
        assert_eq!(manager.preferred_order(), [builtin.physical_key, second.physical_key, first.physical_key]);
        frame.pads = vec![pad(20, 0), pad(30, 0), pad(10, 0)];
        assert!(manager.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [pad(10, 0), pad(30, 0), pad(20, 0)]);
    }

    #[test]
    fn w52_reorder_layer_exit_and_manager_reset_reject_previous_gestures() {
        let all = w52_reorder_fixture();
        let mut m = ControllerSlotManager::default();
        m.reconcile(&all);
        let initial = m.capture_reorder(1, 2).unwrap();
        assert!(m.confirm_reorder(initial));
        let saved = m.preferred_order().to_vec();
        let owner = DeviceOwnershipRecord {
            device_path: "synthetic-event10".into(),
            physical_key: all[0].physical_key.clone(),
            original_owner: "fixture".into(),
            original_mode: 0o640,
            exclusive_grab: false,
        };
        assert!(m.ownership_mut().acquire(owner.clone()));

        let other_manager = m.capture_reorder(1, 2).unwrap();
        assert!(!m.clone().confirm_reorder(other_manager));

        let leaving = m.capture_reorder(1, 2).unwrap();
        m.invalidate_reorder_confirmations();
        assert!(!m.confirm_reorder(leaving));
        assert_eq!(m.preferred_order(), saved);
        assert_eq!(m.ownership().active_records(), std::slice::from_ref(&owner));

        let old_session = m.capture_reorder(1, 2).unwrap();
        assert_eq!(m.shutdown().restored_ownerships, [owner]);
        m.reconcile(&all);
        assert!(!m.confirm_reorder(old_session));
        assert_eq!(m.preferred_order(), saved);
        let before_reset = m.capture_reorder(1, 2).unwrap();
        m.reset_order();
        assert!(!m.confirm_reorder(before_reset));
        m.reconcile(&all);
        assert_eq!(m.slots().iter().map(|s| s.stream_id).collect::<Vec<_>>(), [10, 20, 30]);
    }

    #[test]
    fn ownership_restores_cleanly_in_lifo_order_on_exit() {
        let mut mgr = ControllerSlotManager::default();
        let d1 = dev(
            1,
            0x2dc8,
            0x3106,
            Some("platform-odin"),
            "Odin Built-in",
            TransportKind::BuiltIn,
            InputSourceKind::Sdl3,
        );
        let d2 = dev(
            2,
            0x054c,
            0x0ce6,
            Some("bt-01"),
            "DualSense",
            TransportKind::Bluetooth,
            InputSourceKind::Sdl3,
        );
        mgr.reconcile(&[d1.clone(), d2.clone()]);

        let rec1 = DeviceOwnershipRecord {
            device_path: "/dev/input/event2".into(),
            physical_key: d1.physical_key.clone(),
            original_owner: "root:input".into(),
            original_mode: 0o660,
            exclusive_grab: true,
        };
        let rec2 = DeviceOwnershipRecord {
            device_path: "/dev/input/event5".into(),
            physical_key: d2.physical_key.clone(),
            original_owner: "root:input".into(),
            original_mode: 0o660,
            exclusive_grab: false,
        };

        assert!(mgr.ownership_mut().acquire(rec1.clone()));
        // Duplicate acquire for same path is idempotent and preserves original metadata.
        assert!(!mgr.ownership_mut().acquire(DeviceOwnershipRecord {
            original_owner: "aurora:aurora".into(),
            ..rec1.clone()
        }));
        assert!(mgr.ownership_mut().acquire(rec2.clone()));
        assert_eq!(mgr.ownership().active_records().len(), 2);

        let report = mgr.shutdown();
        assert_eq!(report.released_samples, vec![neutral_sample(1), neutral_sample(2)]);
        assert_eq!(report.restored_ownerships, vec![rec2, rec1]);
        assert!(mgr.ownership().is_empty());
        assert!(mgr.slots().is_empty());

        // Second shutdown is idempotent.
        let second = mgr.shutdown();
        assert!(second.released_samples.is_empty());
        assert!(second.restored_ownerships.is_empty());
    }

    #[test]
    fn transport_classification_handles_builtin_usb_bluetooth() {
        assert_eq!(
            TransportKind::classify("AYN Odin 3 Controller", None, ConnectionKind::Unknown),
            TransportKind::BuiltIn
        );
        assert_eq!(
            TransportKind::classify("Generic Pad", Some("/dev/input/by-path/platform-gpio"), ConnectionKind::Wired),
            TransportKind::BuiltIn
        );
        assert_eq!(
            TransportKind::classify("DualSense", None, ConnectionKind::Wireless),
            TransportKind::Bluetooth
        );
        assert_eq!(
            TransportKind::classify("Xbox Controller", Some("usb-0000:00:14.0-2"), ConnectionKind::Wired),
            TransportKind::Usb
        );
    }

    #[test]
    fn paddle_mapping_applies_p1_to_p4_actions_to_buttons() {
        let mut mapping = PaddleMapping::default();
        assert!(mapping.is_all_unbound());

        mapping.set(Paddle::Paddle1, PaddleAction::A);
        mapping.set(Paddle::Paddle2, PaddleAction::B);
        mapping.set(Paddle::Paddle3, PaddleAction::L3);
        mapping.set(Paddle::Paddle4, PaddleAction::Rb);
        assert!(!mapping.is_all_unbound());

        // Pressing P1 + P3 adds A (0x1000) and L3 (0x0040) without clobbering existing X (0x4000).
        let mut sample = pad(1, PaddleAction::X.xinput_bit());
        mapping.apply_to_sample(&mut sample, [true, false, true, false]);
        assert_eq!(
            sample.buttons,
            PaddleAction::X.xinput_bit()
                | PaddleAction::A.xinput_bit()
                | PaddleAction::L3.xinput_bit()
        );

        // Unbound paddle contributes zero bits.
        let unbound = PaddleMapping::default();
        assert_eq!(unbound.apply_to_buttons(0x0010, [true, true, true, true]), 0x0010);
    }

    #[test]
    fn paddle_disk_roundtrip_replacement_and_safe_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("paddle_config.json");
        let mut cfg = PaddleConfig::default();
        cfg.global.set(Paddle::Paddle2, PaddleAction::X);
        save_paddle_config(&path, &cfg).unwrap();
        cfg.set_app_override(570, PaddleMapping::new(
            PaddleAction::A, PaddleAction::B, PaddleAction::L3, PaddleAction::R3,
        )).unwrap();
        save_paddle_config(&path, &cfg).unwrap();
        assert_eq!(load_paddle_config(&path), cfg);
        let original = std::fs::read(&path).unwrap();
        let mut invalid = cfg.clone();
        invalid.version += 1;
        assert!(save_paddle_config(&path, &invalid).is_err());
        let mut huge = cfg.clone();
        huge.per_game.extend((1..4096).map(|id| (id, cfg.global)));
        assert!(save_paddle_config(&path, &huge).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        for raw in [br#"{"version":0}"#.as_slice(), br#"{"global":{"paddle1":"a"}}"#, b"bad json"] {
            std::fs::write(&path, raw).unwrap();
            assert_eq!(load_paddle_config(&path), PaddleConfig::default());
        }
        std::fs::write(&path, vec![b'x'; MAX_PADDLE_CONFIG_BYTES as usize + 1]).unwrap();
        assert_eq!(load_paddle_config(&path), PaddleConfig::default());
        assert!(save_paddle_config(dir.path(), &cfg).is_err());
    }

    #[test]
    fn paddle_config_per_game_override_serialization_and_validation() {
        let mut cfg = PaddleConfig::default();
        cfg.set_global(PaddleMapping::new(
            PaddleAction::A,
            PaddleAction::B,
            PaddleAction::Lb,
            PaddleAction::Rb,
        ));
        let elden_ring: AppId = 1245620;
        let override_map = PaddleMapping::new(
            PaddleAction::B,
            PaddleAction::L3,
            PaddleAction::R3,
            PaddleAction::Unbound,
        );
        assert_eq!(cfg.set_app_override(0, override_map), Err(PaddleConfigError::InvalidAppId(0)));
        assert!(cfg.set_app_override(elden_ring, override_map).is_ok());

        assert_eq!(cfg.effective_for_app(None), &cfg.global);
        assert_eq!(cfg.effective_for_app(Some(570)), &cfg.global);
        assert_eq!(cfg.effective_for_app(Some(elden_ring)), &override_map);

        // Round-trip JSON serialization + validation.
        let json = cfg.to_json().expect("valid paddle config must serialize");
        let parsed = PaddleConfig::from_json(&json).expect("serialized config must round-trip");
        assert_eq!(parsed, cfg);

        // Clearing override falls back to global.
        assert!(cfg.clear_app_override(elden_ring));
        assert!(!cfg.has_app_override(elden_ring));
        assert_eq!(cfg.effective_for_app(Some(elden_ring)), &cfg.global);

        // Validation rejects unsupported versions, app_id 0, and unknown JSON fields.
        let bad_version = r#"{"version": 99, "global": {}, "per_game": {}}"#;
        assert_eq!(
            PaddleConfig::from_json(bad_version),
            Err(PaddleConfigError::UnsupportedVersion { found: 99, supported: 1 })
        );

        let bad_app_id = r#"{"version": 1, "global": {}, "per_game": {"0": {"paddle1": "a"}}}"#;
        assert_eq!(
            PaddleConfig::from_json(bad_app_id),
            Err(PaddleConfigError::InvalidAppId(0))
        );

        let unknown_field = r#"{"version": 1, "global": {"paddle5": "a"}, "per_game": {}}"#;
        assert!(matches!(
            PaddleConfig::from_json(unknown_field),
            Err(PaddleConfigError::Serialization(_))
        ));
    }

    #[test]
    fn same_model_bluetooth_cancel_reconnect_then_confirms_only_the_selected_instance() {
        let first = dev(20, 0x045e, 0x02fd, Some("sdl-20-1#hw=alpha"), "Twin",
            TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let second = dev(30, 0x045e, 0x02fd, Some("sdl-30-1#hw=beta"), "Twin",
            TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let mut m = ControllerSlotManager::default();
        m.reconcile(&[first.clone(), second.clone()]);
        assert_eq!(m.slots().iter().map(|s| s.stream_id).collect::<Vec<_>>(), [20, 30]);
        assert!(m.confirm_reorder(m.capture_reorder(1, 0).unwrap()));
        let saved = m.preferred_order().to_vec();
        assert_eq!(saved, [second.physical_key.clone(), first.physical_key.clone()]);

        let canceled = m.capture_reorder(1, 0).unwrap();
        m.invalidate_reorder_confirmations();
        assert!(!m.confirm_reorder(canceled));
        assert_eq!(m.preferred_order(), saved);
        let old_source = m.capture_reorder(1, 0).unwrap();
        let old_destination = m.capture_reorder(0, 1).unwrap();
        let mut frame = LauncherPadFrame { connected: 2, pads: vec![pad(30, 0), pad(20, 0)] };
        assert!(m.filter_frame(&mut frame).is_empty());
        frame.pads = vec![pad(30, 0), pad(20, 0x1000)];
        assert!(m.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [pad(30, 0), pad(20, 0x1000)]);
        frame.pads.retain(|sample| sample.id != 20);
        assert_eq!(m.filter_frame(&mut frame), [neutral_sample(20)]);
        let absent = m.reconcile(std::slice::from_ref(&second));
        assert_eq!(absent.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(), [30]);
        assert!(absent.disconnect_releases.is_empty());
        assert!(m.capture_reorder(0, 1).is_none());
        assert_eq!(m.preferred_order(), saved);

        let returned = dev(21, 0x045e, 0x02fd, Some("sdl-21-2#hw=alpha"), "Twin",
            TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let duplicate = dev(121, 0x045e, 0x02fd, Some("linux-event-121#hw=alpha"), "Twin",
            TransportKind::Bluetooth, InputSourceKind::Evdev);
        assert_eq!(returned.physical_key, first.physical_key);
        let restored = m.reconcile(&[duplicate.clone(), returned.clone(), second.clone()]);
        assert_eq!(restored.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(), [30, 21]);
        assert_eq!(restored.suppressed_stream_ids, [121]);
        assert!(!m.confirm_reorder(old_source));
        assert!(!m.confirm_reorder(old_destination));
        assert_eq!(m.preferred_order(), saved);

        frame.pads = vec![pad(121, 0x2000), pad(21, 0x1000), pad(30, 0)];
        assert!(m.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [pad(30, 0), pad(21, 0)]);
        frame.pads = vec![pad(21, 0), pad(30, 0)];
        assert!(m.filter_frame(&mut frame).is_empty());
        frame.pads = vec![pad(21, 0x1000), pad(30, 0)];
        assert!(m.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [pad(30, 0), pad(21, 0x1000)]);

        let fresh = m.capture_reorder(1, 0).unwrap();
        let replay = m.capture_reorder(1, 0).unwrap();
        assert!(m.confirm_reorder(fresh));
        assert!(!m.confirm_reorder(replay));
        let steady = m.reconcile(&[second, duplicate, returned]);
        assert_eq!(steady.slots.iter().map(|s| (s.slot, s.stream_id)).collect::<Vec<_>>(),
            [(0, 21), (1, 30)]);
        assert_eq!(m.preferred_order(), [first.physical_key, saved[0].clone()]);
    }

    #[test]
    fn m49v_same_numeric_slot_new_connection_retires_ticket_without_losing_physical_order() {
        let [builtin, first, second] = w52_reorder_fixture();
        let mut m = ControllerSlotManager::default();
        m.reconcile(&[builtin.clone(), first.clone(), second.clone()]);
        assert!(m.confirm_reorder(m.capture_reorder(2, 0).unwrap()));
        let saved = m.preferred_order().to_vec();
        let stale_from = m.capture_reorder(0, 1).unwrap();
        let stale_to = m.capture_reorder(1, 0).unwrap();
        let replacement = dev(30, 42, 2, Some("sdl-30-2#hw=62"), "Twin",
            TransportKind::Usb, InputSourceKind::Sdl3);
        assert_eq!(second.physical_key, replacement.physical_key);
        assert_ne!(second.device_path, replacement.device_path);
        let unchanged_display_slots = m.slots().to_vec();
        m.reconcile(&[first.clone(), replacement.clone(), builtin.clone()]);
        assert_eq!(m.slots(), unchanged_display_slots);
        assert!(!m.confirm_reorder(stale_from), "retired source generation moved P1");
        assert!(!m.confirm_reorder(stale_to), "retired destination generation accepted a move");
        assert_eq!(m.preferred_order(), saved);
        let fresh = m.capture_reorder(0, 2).unwrap();
        // Enumeration order alone is not a connection change.
        m.reconcile(&[builtin.clone(), replacement, first.clone()]);
        assert!(m.confirm_reorder(fresh));
        assert_eq!(m.slots().iter().map(|s| s.stream_id).collect::<Vec<_>>(), [10,20,30]);

        let vanished_destination = m.capture_reorder(0, 2).unwrap();
        let surviving = m.reconcile(&[first, builtin]);
        assert_eq!(surviving.slots.iter().map(|s| (s.slot,s.stream_id)).collect::<Vec<_>>(),
                   [(0,10),(1,20)]);
        assert!(!m.confirm_reorder(vanished_destination));
        assert!(m.capture_reorder(0,2).is_none());
        assert!(m.capture_reorder(0,usize::MAX).is_none());
    }

    #[test]
    fn m49v_same_stream_new_public_generation_releases_and_rearms_held_controls() {
        let [builtin, first, second] = w52_reorder_fixture();
        let mut m = ControllerSlotManager::default();
        m.reconcile(&[builtin.clone(), first.clone(), second.clone()]);
        let mut frame = LauncherPadFrame { connected: 3, pads: vec![pad(10,0),pad(20,0),pad(30,0)] };
        m.filter_frame(&mut frame);
        frame.pads[2].buttons = 0x1000;
        frame.pads[2].lx = 0.8;
        m.filter_frame(&mut frame);
        assert_eq!(frame.pads[2].buttons,0x1000);
        let replugged = dev(30,42,2,Some("sdl-30-2#hw=62"),"Twin",TransportKind::Usb,InputSourceKind::Sdl3);
        let changes = m.reconcile(&[builtin.clone(), first.clone(), replugged.clone()]);
        assert_eq!(changes.disconnect_releases, [neutral_sample(30)]);
        assert!(changes.connected_keys.is_empty() && changes.disconnected_keys.is_empty(),
            "physical identity did not change");
        m.filter_frame(&mut frame);
        assert_eq!(frame.pads[2],neutral_sample(30));
        frame.pads[2] = pad(30,0);
        m.filter_frame(&mut frame);
        frame.pads[2].buttons=0x1000;
        m.filter_frame(&mut frame);
        assert_eq!(frame.pads[2].buttons,0x1000);
        assert!(m.reconcile(&[replugged,builtin,first]).disconnect_releases.is_empty());
    }


    #[test]
    fn mixed_hotplug_swaps_stream_ids_without_swapping_preferred_players() {
        let mut mgr = ControllerSlotManager::default();
        let bt = dev(10, 42, 2, Some("sdl-20-1#hw=42"), "Twin", TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let usb = dev(20, 42, 2, Some("sdl-10-2#hw=55"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
        assert_ne!(bt.physical_key, usb.physical_key);
        let list = mgr.reconcile(&[bt.clone(), usb.clone()]);
        assert!(list.suppressed_stream_ids.is_empty());
        assert_eq!(list.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(), [20, 10]);
        assert!(mgr.confirm_reorder(mgr.capture_reorder(1, 0).unwrap()));
        let stale = mgr.capture_reorder(0, 1).unwrap();

        let mut frame = LauncherPadFrame { connected: 2, pads: vec![pad(20, 0), pad(10, 0)] };
        mgr.filter_frame(&mut frame);
        frame.pads = vec![pad(20, 2), pad(10, 1)];
        assert!(mgr.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [pad(10, 1), pad(20, 2)]);
        assert_eq!(mgr.reconcile(&[]).disconnect_releases, [neutral_sample(10), neutral_sample(20)]);

        let a = dev(20, 42, 2, Some("sdl-5-3#hw=42"), "Twin", TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let b = dev(10, 42, 2, Some("sdl-19-4#hw=55"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
        let returning = mgr.reconcile(&[b, a]);
        assert!(returning.suppressed_stream_ids.is_empty() && returning.disconnect_releases.is_empty());
        assert_eq!(
            returning.slots.iter().map(|s| (&s.physical_key, s.slot, s.stream_id)).collect::<Vec<_>>(),
            [(&bt.physical_key, 0, 20), (&usb.physical_key, 1, 10)],
        );
        assert!(!mgr.confirm_reorder(stale));
        frame.pads = vec![pad(10, 2), pad(20, 1)];
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [neutral_sample(20), neutral_sample(10)]);
        frame.pads = vec![pad(10, 0), pad(20, 0)];
        mgr.filter_frame(&mut frame);
        frame.pads = vec![pad(10, 4), pad(20, 8)];
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [pad(20, 8), pad(10, 4)]);
    }

    #[test]
    fn transport_change_on_reused_endpoint_releases_only_that_players_controls() {
        let mut mgr = ControllerSlotManager::default();
        let mut changing = dev(10, 42, 2, Some("sdl-10-1#hw=42"), "Twin", TransportKind::Bluetooth, InputSourceKind::Sdl3);
        let peer = dev(20, 42, 2, Some("sdl-20-2#hw=55"), "Twin", TransportKind::Usb, InputSourceKind::Sdl3);
        mgr.reconcile(&[changing.clone(), peer.clone()]);
        assert!(mgr.confirm_reorder(mgr.capture_reorder(1, 0).unwrap()));
        let stale = mgr.capture_reorder(0, 1).unwrap();
        let mut frame = LauncherPadFrame { connected: 2, pads: vec![pad(20, 0), pad(10, 0)] };
        mgr.filter_frame(&mut frame);
        let mut held = pad(10, 1);
        held.lx = 0.8;
        frame.pads = vec![pad(20, 2), held];
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [held, pad(20, 2)]);

        // The current reader reports a new transport despite recycling its public ID.
        // Physical order stays, but the former transport's control lease cannot follow.
        changing.transport = TransportKind::Usb;
        let changes = mgr.reconcile(&[peer.clone(), changing.clone()]);
        assert_eq!(changes.disconnect_releases, [neutral_sample(10)]);
        assert!(changes.connected_keys.is_empty() && changes.disconnected_keys.is_empty());
        assert_eq!(changes.slots.iter().map(|s| s.stream_id).collect::<Vec<_>>(), [10, 20]);
        assert!(!mgr.confirm_reorder(stale));
        assert!(mgr.reconcile(&[changing, peer]).disconnect_releases.is_empty());

        frame.pads = vec![pad(20, 2), held];
        assert!(mgr.filter_frame(&mut frame).is_empty());
        assert_eq!(frame.pads, [neutral_sample(10), pad(20, 2)]);
        frame.pads = vec![pad(10, 0), pad(20, 2)];
        mgr.filter_frame(&mut frame);
        frame.pads = vec![held, pad(20, 2)];
        mgr.filter_frame(&mut frame);
        assert_eq!(frame.pads, [held, pad(20, 2)]);
    }

}
