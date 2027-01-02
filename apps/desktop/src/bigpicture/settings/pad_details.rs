//! Controller detail pages, editable back paddles, ergonomics and slot ordering
//! inside the existing controller settings list.
use super::{Action, ChoiceChange, Row, act, choice, keyed_menu_step, menu_step, panel_button, step_act, step_index};
use super::system::report_settings_save;
use client::pads::haptics::{
    ControllerErgonomicsProfile, HapticUiStrength, RumbleConfig, StickResponseCurve, TriggerResponseMode,
};
use client::pads::reorder::{
    ControllerSlotManager, DiscoveredDevice, InputSourceKind, PhysicalDeviceKey, ReorderTicket, SlotAssignment,
    Paddle, PaddleAction, PaddleConfig, PaddleMapping, TransportKind,
};
use client::pads::{active_game_app_id, cached_paddle_pair, paddle_binding_readback, paddle_config};
use client::{ConnectionKind, ControllerFamily, DetectedController, FamilyToggles};
use egui::{Context, Id};
use i18n::t;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const ERGONOMICS_FILENAME: &str = "controller_ergonomics.json";

// The client exposes legacy bilingual names. Match its domain enums here so
// menus, selected values and read-only details all use the UI's active catalog.
fn curve_label(curve: StickResponseCurve) -> &'static str {
    match curve {
        StickResponseCurve::Linear => t!("Linear|stick response curve"),
        StickResponseCurve::Relaxed => t!("Relaxed|stick response curve"),
        StickResponseCurve::Aggressive => t!("Aggressive|stick response curve"),
        StickResponseCurve::Wide => t!("Wide"),
        StickResponseCurve::ExtraWide => t!("Extra Wide"),
    }
}

fn trigger_mode_label(mode: TriggerResponseMode) -> &'static str {
    match mode {
        TriggerResponseMode::SimpleThreshold => t!("Simple Threshold"),
        TriggerResponseMode::HairTrigger => t!("Hair Trigger|trigger response mode"),
        TriggerResponseMode::HipFireExclusive => t!("Hip Fire (Exclusive)"),
        TriggerResponseMode::HipFireAggressive => t!("Hip Fire (Aggressive)"),
    }
}

fn haptic_strength_label(level: HapticUiStrength) -> &'static str {
    match level {
        HapticUiStrength::Off => t!("Off"),
        HapticUiStrength::Low => t!("Low"),
        HapticUiStrength::Medium => t!("Medium|UI haptics"),
        HapticUiStrength::High => t!("High"),
    }
}

fn ergonomics_path() -> PathBuf {
    client::store::config_dir().join(ERGONOMICS_FILENAME)
}

fn load_ergonomics_from_path(path: &Path) -> ControllerErgonomicsProfile {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return ControllerErgonomicsProfile::default();
    };
    if !meta.file_type().is_file() || meta.len() > 128 * 1024 {
        return ControllerErgonomicsProfile::default();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| ControllerErgonomicsProfile::from_json(&raw).ok())
        .unwrap_or_default()
}

fn save_ergonomics_to_path(path: &Path, profile: &ControllerErgonomicsProfile) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = profile
        .to_json()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    // Use an owned unique staging file; never write through a reused/symlink
    // .tmp name. The runtime is not touched until the exact destination agrees.
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Not a regular settings file"));
        }
    }
    use std::io::Write;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(json.as_bytes())?;
    tmp.as_file().sync_all()?;
    if std::fs::read(tmp.path())? != json.as_bytes() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Staged ergonomics mismatch"));
    }
    tmp.persist(path).map_err(|err| err.error)?;
    if std::fs::read(path)? != json.as_bytes() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Ergonomics readback mismatch"));
    }
    Ok(())
}

fn ergonomics_store() -> &'static Mutex<ControllerErgonomicsProfile> {
    static STORE: OnceLock<Mutex<ControllerErgonomicsProfile>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(load_ergonomics_from_path(&ergonomics_path())))
}

#[test]
fn controller_ergonomics_save_failure_warns_and_keeps_live_profile() {
    let mut live = ControllerErgonomicsProfile::default();
    live.rumble.intensity_pct = 70;
    super::system::check_settings_save_receipt("controller ergonomics", |p| save_ergonomics_to_path(p, &live), |json| {
        assert_eq!(ControllerErgonomicsProfile::from_json(json).unwrap().rumble.intensity_pct, 70);
    });
    assert_eq!(live.rumble.intensity_pct, 70);
}

pub(super) fn ergonomics_profile() -> ControllerErgonomicsProfile {
    ergonomics_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clamped()
}

/// Change a single global preference only after the exact candidate is saved.
fn save_and_publish_ergonomics_change(
    live: &mut ControllerErgonomicsProfile,
    change: impl FnOnce(&mut ControllerErgonomicsProfile),
    save: impl FnOnce(&ControllerErgonomicsProfile) -> std::io::Result<()>,
    publish: impl FnOnce(ControllerErgonomicsProfile),
) -> std::io::Result<bool> {
    let mut next = live.clone();
    change(&mut next);
    let next = next.clamped();
    if &next == live { return Ok(false); }
    save(&next)?;
    *live = next.clone();
    // Keep this publication under the same edit lock: a second edit cannot
    // publish first while this older successful snapshot waits to reload.
    publish(next);
    Ok(true)
}

fn persist_ergonomics_change(
    change: impl FnOnce(&mut ControllerErgonomicsProfile), emit: impl FnOnce(Action),
) {
    let mut live = ergonomics_store().lock().unwrap_or_else(|e| e.into_inner());
    if let Err(err) = save_and_publish_ergonomics_change(&mut live, change,
        |next| save_ergonomics_to_path(&ergonomics_path(), next),
        client::pads::reload_ergonomics)
    {
        drop(live);
        tracing::warn!(kind = ?err.kind(), "Could not save global controller ergonomics");
        emit(Action::Toast(
            t!("Could not save the controller setting. The previous mapping is still active.").into(),
        ));
    }
}

struct SlotState {
    mgr: ControllerSlotManager,
    order_view: Option<OrderView>,
}

fn slot_manager() -> &'static Mutex<SlotState> {
    static MGR: OnceLock<Mutex<SlotState>> = OnceLock::new();
    MGR.get_or_init(|| {
        Mutex::new(SlotState {
            mgr: ControllerSlotManager::with_saved_order(client::pads::slot_order()),
            order_view: None,
        })
    })
}

fn detected_to_discovered(pads: &[DetectedController]) -> Vec<DiscoveredDevice> {
    pads.iter()
        .enumerate()
        .filter(|(_, pad)| addressable(pads, pad))
        .map(|(idx, pad)| {
            let source = match pad.backend.trim().to_ascii_lowercase().as_str() {
                "xinput" => InputSourceKind::XInput,
                "evdev" => InputSourceKind::Evdev,
                _ => InputSourceKind::Sdl3,
            };
            let physical_key = PhysicalDeviceKey::from_hardware(
                pad.vendor_id,
                pad.product_id,
                Some(pad.id.as_str()),
                &pad.name,
            );
            let transport = TransportKind::classify(&pad.name, Some(pad.id.as_str()), pad.connection);
            DiscoveredDevice {
                stream_id: (idx as u32) + 1,
                physical_key,
                name: controller_label(pad),
                vendor_id: pad.vendor_id,
                product_id: pad.product_id,
                transport,
                source,
                device_path: Some(pad.id.clone()),
            }
        })
        .collect()
}

pub(super) fn reconcile_controller_slots(pads: &[DetectedController]) -> Vec<SlotAssignment> {
    let discovered = detected_to_discovered(pads);
    let mut st = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
    let prior = st.mgr.slots().to_vec();
    let conflicts = client::pads::observe_slot_identity_conflicts(&discovered);
    let slots = st.mgr.reconcile_with_conflicts(&discovered, &conflicts).slots;
    if prior != slots {
        if let Some(view) = st.order_view.as_mut() { view.retired = true; }
    }
    slots
}

/// Only a current Settings view can own a distributed reorder presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OrderScope {
    pub owner: DevicePreferenceScope,
    pub page: u64,
    pub since: u64,
    pub advanced: bool,
    pub steam: bool,
    pub wake: u64,
    pub viewport: egui::ViewportId,
    pub context: u64,
}

fn order_nonce() -> Option<u64> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed,
        |n| n.checked_add(1)).ok().filter(|n| *n != 0)
}

pub(super) fn order_context(ctx: &Context) -> Option<u64> {
    let key = Id::unique("controller-order-context");
    ctx.data_mut(|d| {
        if let Some(id) = d.get_temp::<u64>(key) { return Some(id); }
        let id = order_nonce()?;
        d.insert_temp(key, id);
        Some(id)
    })
}

#[derive(Clone, PartialEq, Eq)]
struct OrderConnection {
    // The backend manager's stream index is derived from the current roster,
    // not a durable physical identity. Retain the actual endpoint generation.
    id: String,
    backend: &'static str,
    vendor: u16,
    product: u16,
    connection: ConnectionKind,
    generation: Option<u32>,
    native: Option<client::pads::NativeEndpoint>,
}

#[derive(Clone, PartialEq, Eq)]
struct OrderRoster {
    slots: Vec<SlotAssignment>,
    sources: Vec<OrderConnection>,
}

impl OrderRoster {
    fn capture_with(pads: &[DetectedController], slots: &[SlotAssignment],
        generation: impl FnMut(&str) -> Option<u32>,
        native: impl FnMut(&DetectedController) -> Option<client::pads::NativeEndpoint>,
    ) -> Option<Self> {
        if slots.len() < 2 { return None; }
        Self::capture_nonempty(pads, slots, generation, native)
    }

    fn capture_nonempty(pads: &[DetectedController], slots: &[SlotAssignment],
        mut generation: impl FnMut(&str) -> Option<u32>,
        mut native: impl FnMut(&DetectedController) -> Option<client::pads::NativeEndpoint>,
    ) -> Option<Self> {
        if slots.is_empty() { return None; }
        let mut sources = Vec::with_capacity(slots.len());
        for (index, slot) in slots.iter().enumerate() {
            let pad = pads.get(usize::try_from(slot.stream_id.checked_sub(1)?).ok()?)?;
            if slot.slot != index || slot.physical_key.is_session_endpoint()
                || !addressable(pads, pad) || indexed_detail_backend(pad)
                || PhysicalDeviceKey::from_hardware(pad.vendor_id, pad.product_id, Some(&pad.id), &pad.name)
                    != slot.physical_key {
                return None;
            }
            let g = generation(&pad.id).filter(|g| *g != 0);
            let src = native(pad);
            if g.is_none() && src.is_none()
                || src.as_ref().is_some_and(|ep| ep.generation() == 0
                    || g.is_some_and(|n| n != ep.generation())) {
                return None;
            }
            sources.push(OrderConnection {
                id: pad.id.clone(), backend: pad.backend, vendor: pad.vendor_id,
                product: pad.product_id, connection: pad.connection,
                generation: g, native: src,
            });
        }
        Some(Self { slots: slots.to_vec(), sources })
    }

    fn capture(pads: &[DetectedController], slots: &[SlotAssignment]) -> Option<Self> {
        Self::capture_with(pads, slots, controller_reader_generation, client::pads::native_edit_endpoint)
    }
}

// Keep hardware identity, backend order reconciliation and persistence here. The QAM
// holds an opaque snapshot for its visit, not a launcher Settings page credential.
use super::super::quick_access::{LocalQamPadOrder, QamPadBackend};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::bigpicture) struct QamPadSnapshot {
    roster: OrderRoster,
    // Indexed like roster.slots. These are reported player slots, not compact UI indexes.
    positions: Vec<usize>,
    preference: Vec<PhysicalDeviceKey>,
}

impl QamPadSnapshot {
    fn capture(pads: &[DetectedController], preference: Vec<PhysicalDeviceKey>,
        generation: impl FnMut(&str) -> Option<u32>,
        native: impl FnMut(&DetectedController) -> Option<client::pads::NativeEndpoint>,
    ) -> Option<Self> {
        Self::capture_with_conflicts(pads, preference, generation, native, &Default::default())
    }

    fn capture_with_conflicts(pads: &[DetectedController], preference: Vec<PhysicalDeviceKey>,
        generation: impl FnMut(&str) -> Option<u32>,
        native: impl FnMut(&DetectedController) -> Option<client::pads::NativeEndpoint>,
        conflicts: &client::pads::reorder::IdentityConflicts,
    ) -> Option<Self> {
        let input_count = pads.iter().filter(|p| !is_sysfs(p.backend)).count();
        let mut mgr = ControllerSlotManager::with_saved_order(preference.clone());
        let slots = mgr.reconcile_with_conflicts(&detected_to_discovered(pads), conflicts).slots;
        // Ambiguous, suppressed and overflow streams cannot grant order changes.
        if slots.len() != input_count { return None; }
        let mut roster = OrderRoster::capture_nonempty(pads, &slots, generation, native)?;
        let mut positions = Vec::with_capacity(slots.len());
        for slot in &mut roster.slots {
            let pad = pads.get(usize::try_from(slot.stream_id.checked_sub(1)?).ok()?)?;
            slot.name = inventory_label(pad);
            let at = pad.slot?;
            if at >= client::pads::reorder::DEFAULT_MAX_SLOTS || positions.contains(&at) { return None; }
            positions.push(at);
        }
        Some(Self { roster, positions, preference })
    }

    fn options(&self) -> Vec<(usize, usize, String)> {
        let mut order: Vec<_> = self.positions.iter().copied().enumerate().collect();
        order.sort_by_key(|(_, pos)| *pos);
        let mut out = Vec::new();
        for (n, &(i, from)) in order.iter().enumerate() {
            let mut offer = |to: usize| {
                // Put both player numbers before long device names on small screens.
                out.push((from, to, format!("P{} → P{} · {}", from + 1, to + 1,
                    self.roster.slots[i].name)));
            };
            if order.len() == 1 {
                if from != 0 { offer(0); }
            } else {
                if let Some(p) = n.checked_sub(1) { offer(order[p].1); }
                if let Some(p) = order.get(n + 1) { offer(p.1); }
            }
        }
        out
    }

    fn plan(&self, current: &Self, from: usize, to: usize) -> Option<Vec<PhysicalDeviceKey>> {
        if self != current || !self.options().iter().any(|(a,b,_)| (*a,*b)==(from,to)) { return None; }
        let mut ordered: Vec<_> = self.positions.iter().copied().zip(&self.roster.slots).collect();
        ordered.sort_by_key(|(pos,_)| *pos);
        let src = ordered.iter().position(|(pos,_)| *pos == from)?;
        let dst = if ordered.len() == 1 && to == 0 { 0 }
            else { ordered.iter().position(|(pos,_)| *pos == to)? };
        let row = ordered.remove(src);
        ordered.insert(dst, row);
        let mut next: Vec<_> = ordered.iter().map(|(_,s)| s.physical_key.clone()).collect();
        // Same policy as ControllerSlotManager::reorder: absent pads keep their relative affinity.
        for saved in &self.preference {
            if !next.contains(saved) { next.push(saved.clone()); }
        }
        next.truncate(2 * client::pads::reorder::DEFAULT_MAX_SLOTS);
        Some(next)
    }
}

impl QamPadBackend for LocalQamPadOrder {
    type Snapshot = QamPadSnapshot;

    fn observe() -> Option<Self::Snapshot> {
        let snapshot = client::poll_controllers();
        let conflicts = client::pads::observe_slot_identity_conflicts(&detected_to_discovered(&snapshot.controllers));
        QamPadSnapshot::capture_with_conflicts(&snapshot.controllers, client::pads::slot_order(),
            controller_reader_generation, client::pads::native_edit_endpoint, &conflicts)
    }

    fn choices(snapshot: &Self::Snapshot) -> Vec<(usize, usize, String)> { snapshot.options() }

    fn readback(old: &Self::Snapshot, now: &Self::Snapshot, from: usize, to: usize) -> Option<bool> {
        let expected = old.plan(old, from, to)?;
        if now.roster.sources.len() != old.roster.sources.len()
            || (now.preference != expected && now.preference != old.preference) { return None; }
        let mut reached = now.preference == expected;
        for (i, source) in old.roster.sources.iter().enumerate() {
            let j = now.roster.sources.iter().position(|s| s == source)?;
            if now.roster.slots[j].physical_key != old.roster.slots[i].physical_key { return None; }
            let was = old.positions[i];
            let wanted = if was == from { to } else if was == to { from } else { was };
            let actual = now.positions[j];
            if actual != was && actual != wanted { return None; }
            reached &= actual == wanted;
        }
        Some(reached)
    }

    fn apply(snapshot: &Self::Snapshot, game: model::AppId, from: usize, to: usize) -> Option<std::io::Result<()>> {
        if game == 0 || active_game_app_id() != game { return None; }
        let now = Self::observe()?;
        let order = snapshot.plan(&now, from, to)?;
        if active_game_app_id() != game || client::pads::slot_order() != snapshot.preference { return None; }
        let result = client::pads::save_slot_order(&order);
        if result.is_ok() {
            let mut state = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
            state.mgr.invalidate_reorder_confirmations();
            state.order_view = None;
            state.mgr = ControllerSlotManager::with_saved_order(order);
        }
        Some(result)
    }
}

#[derive(Clone)]
pub(super) struct OrderView {
    scope: OrderScope,
    roster: OrderRoster,
    nonce: u64,
    frame: u64,
    neutral_frame: Option<u64>,
    retired: bool,
}
impl OrderView {
    pub(super) fn ready(&self) -> bool {
        !self.retired && self.neutral_frame.is_some_and(|f| f < self.frame)
    }
    pub(super) fn same_presentation(&self, other: &Self) -> bool { self.nonce == other.nonce }
    pub(super) fn slot_count(&self) -> usize { self.roster.slots.len() }
    fn row_key(&self, index: usize) -> String { format!("ctrl-order-{}-{index}", self.nonce) }
    pub(super) fn first_key(&self) -> Option<String> {
        (!self.roster.slots.is_empty()).then(|| self.row_key(0))
    }
    pub(super) fn focus_remap(&self, previous: &Self, key: Id) -> Option<String> {
        if previous.scope != self.scope { return None; }
        let index = (0..previous.roster.slots.len()).find(|i|
            Id::unique(("bp-set-row", super::CONTROLLER, previous.row_key(*i))) == key)?;
        let same = self.roster.sources.iter().position(|source| *source == previous.roster.sources[index])?;
        Some(self.row_key(same))
    }
    pub(super) fn owns_focus(&self, id: Id) -> bool {
        (0..self.roster.slots.len()).any(|i|
            Id::unique(("bp-set-row", super::CONTROLLER, self.row_key(i))) == id)
    }
}

fn observe_order_view(st: &mut SlotState, scope: OrderScope, roster: OrderRoster, frame: u64,
    neutral: bool, next_nonce: impl FnOnce() -> Option<u64>) -> Option<OrderView> {
    let continuous = st.order_view.as_ref().is_some_and(|old|
        !old.retired && old.scope == scope && old.roster == roster
        && frame >= old.frame && frame <= old.frame.saturating_add(1));
    if !continuous {
        st.mgr.invalidate_reorder_confirmations();
        st.order_view = None;
        st.order_view = Some(OrderView { scope, roster, nonce: next_nonce()?, frame,
            neutral_frame: None, retired: false });
    }
    let view = st.order_view.as_mut()?;
    view.frame = frame;
    if neutral && view.neutral_frame.is_none() { view.neutral_frame = Some(frame); }
    Some(view.clone())
}

pub(super) fn retire_order_view() {
    let mut st = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
    if st.order_view.take().is_some() { st.mgr.invalidate_reorder_confirmations(); }
}

pub(super) fn current_order_view() -> Option<OrderView> {
    slot_manager().lock().unwrap_or_else(|e| e.into_inner()).order_view.clone()
}

fn revoke_matching_order_view(st: &mut SlotState, nonce: u64) {
    if let Some(view) = st.order_view.as_mut().filter(|view| view.nonce == nonce) {
        view.retired = true;
        st.mgr.invalidate_reorder_confirmations();
    }
}

pub(super) fn present_order_view(scope: OrderScope, pads: &[DetectedController], frame: u64,
    neutral: bool) -> Option<OrderView> {
    let slots = reconcile_controller_slots(pads);
    let Some(roster) = OrderRoster::capture(pads, &slots) else {
        retire_order_view();
        return None;
    };
    let mut st = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
    if st.mgr.slots() != roster.slots { return None; }
    observe_order_view(&mut st, scope, roster, frame, neutral, order_nonce)
}

fn capture_order_options(st: &SlotState, view: &OrderView, source: usize) -> Vec<Option<ReorderTicket>> {
    let current = st.order_view.as_ref().is_some_and(|current|
        current.nonce == view.nonce && current.scope == view.scope && current.roster == view.roster
        && current.frame == view.frame && !current.retired);
    (0..view.roster.slots.len()).map(|to|
        current.then(|| st.mgr.capture_reorder(source, to)).flatten()).collect()
}

fn confirm_presented_order(st: &mut SlotState, shown: &OrderView, scope: Option<OrderScope>,
    frame: u64, roster: Option<&OrderRoster>, ticket: ReorderTicket) -> Option<Vec<PhysicalDeviceKey>> {
    let valid = scope == Some(shown.scope) && frame == shown.frame && shown.ready()
        && roster == Some(&shown.roster) && st.mgr.slots() == shown.roster.slots
        && st.order_view.as_ref().is_some_and(|current| current.nonce == shown.nonce
            && current.scope == shown.scope && current.frame == frame && current.ready());
    if !valid { return None; }
    if !st.mgr.confirm_reorder(ticket) { return None; }
    if let Some(current) = st.order_view.as_mut() { current.retired = true; }
    Some(st.mgr.preferred_order().to_vec())
}

fn persist_controller_order_after_move(
    order: Option<Vec<PhysicalDeviceKey>>, save: impl FnOnce(&[PhysicalDeviceKey]) -> std::io::Result<()>,
    emit: impl FnOnce(Action),
) {
    if let Some(order) = order {
        report_settings_save("controller order", save(&order), emit);
    }
}

fn apply_reviewed_ergonomics_choice<T: Copy + PartialEq>(
    options: &[T], target: &mut T, shown: T, change: ChoiceChange,
) -> bool {
    if matches!(change, ChoiceChange::Step(0))
        || (matches!(change, ChoiceChange::Pick(_)) && *target != shown) { return false; }
    let next = change.item(options, *target);
    if next == *target { return false; }
    *target = next;
    true
}

/// Interactive stick response curve selector (`Linear`/`Relaxed`/`Aggressive`/`Wide`/`ExtraWide`).
pub(super) fn stick_curve_row(left: bool) -> Row {
    let profile = ergonomics_profile();
    let current = if left { profile.left_stick.curve } else { profile.right_stick.curve };
    let idx = StickResponseCurve::ALL
        .iter()
        .position(|c| *c == current)
        .unwrap_or(0);
    let label = if left {
        t!("Left Stick Response Curve")
    } else {
        t!("Right Stick Response Curve")
    };
    let key = if left { "ctrl-curve-left" } else { "ctrl-curve-right" };
    choice(
        key,
        label,
        t!("Left/Right selects Steam Input stick response curve."),
        curve_label(current).to_owned(),
        idx == 0,
        idx + 1 >= StickResponseCurve::ALL.len(),
        menu_step(StickResponseCurve::ALL.map(curve_label), Some(idx), move |_, f, _, change| {
            persist_ergonomics_change(|p| {
                let target = if left { &mut p.left_stick.curve } else { &mut p.right_stick.curve };
                apply_reviewed_ergonomics_choice(&StickResponseCurve::ALL, target, current, change);
            }, |action| f.actions.push(action));
        }),
    )
}

// Each native trigger is independently configured in the client profile. Keep
// both its displayed value and the applied step on that exact side; changing
// one threshold must not clamp another control or overwrite the opposite side.
fn trigger_threshold_value(config: client::pads::haptics::DualStageTriggerConfig, full_pull: bool) -> f32 {
    if full_pull { config.full_pull_threshold } else { config.soft_pull_threshold }
}

fn trigger_threshold_next(
    config: client::pads::haptics::DualStageTriggerConfig, full_pull: bool, delta: i32,
) -> Option<f32> {
    const SOFT_STEPS: [u8; 10] = [5, 10, 20, 25, 35, 45, 55, 70, 85, 90];
    const FULL_STEPS: [u8; 8] = [50, 55, 65, 75, 85, 90, 95, 100];
    if delta == 0 { return None; }
    let config = config.clamped();
    let current = trigger_threshold_value(config, full_pull);
    let steps: &[u8] = if full_pull { &FULL_STEPS } else { &SOFT_STEPS };
    let legal = || steps.iter().map(|p| f32::from(*p) / 100.0).filter(move |next|
        if full_pull { *next >= config.soft_pull_threshold }
        else { *next <= config.full_pull_threshold });
    let same = |next: f32| (next - current).abs() < 0.000001;
    // Off-step values are real persisted readback, not the nearest preset.
    // Move to the first legal candidate in the requested direction.
    if delta < 0 {
        legal().rev().find(|next| *next < current && !same(*next))
    } else {
        legal().find(|next| *next > current && !same(*next))
            .or_else(|| (delta > 1).then(|| legal().next()).flatten().filter(|next| !same(*next)))
    }
}

fn apply_trigger_threshold_step(
    profile: &mut ControllerErgonomicsProfile, left: bool, full_pull: bool, delta: i32,
) -> bool {
    let config = if left { &mut profile.left_trigger } else { &mut profile.right_trigger };
    let Some(next) = trigger_threshold_next(*config, full_pull, delta) else { return false };
    if full_pull { config.full_pull_threshold = next; }
    else { config.soft_pull_threshold = next; }
    true
}


fn trigger_mode_of(profile: &ControllerErgonomicsProfile, left: bool) -> TriggerResponseMode {
    if left { profile.left_trigger.mode } else { profile.right_trigger.mode }
}

/// Persist the confirmed digital choice before publishing it. A stale picker,
/// canceled menu or failed write cannot replace either side's running mode.
fn save_confirmed_trigger_mode(
    live: &mut ControllerErgonomicsProfile, path: &Path, left: bool,
    shown: TriggerResponseMode, change: ChoiceChange,
) -> std::io::Result<bool> {
    let ChoiceChange::Pick(index) = change else { return Ok(false) };
    let Some(&mode) = TriggerResponseMode::ALL.get(index) else { return Ok(false) };
    if trigger_mode_of(live, left) != shown || mode == shown { return Ok(false); }
    let mut next = live.clone();
    let target = if left { &mut next.left_trigger } else { &mut next.right_trigger };
    target.mode = mode;
    save_ergonomics_to_path(path, &next)?;
    *live = next;
    Ok(true)
}

pub(super) fn trigger_mode_row(bp: &super::BigPicture, left: bool) -> Row {
    trigger_mode_row_for(&ergonomics_profile(), left, bp.page_focus_epoch,
        bp.settings.gap18_advanced_parent.is_some())
}

fn trigger_mode_row_for(
    profile: &ControllerErgonomicsProfile, left: bool, visit: u64, advanced: bool,
) -> Row {
    let shown = trigger_mode_of(profile, left);
    let index = TriggerResponseMode::ALL.iter().position(|&mode| mode == shown);
    let side = if left { "LT" } else { "RT" };
    let key = if left { "ctrl-trigger-mode-left" } else { "ctrl-trigger-mode-right" };
    let label = format!("{side} · {} · {}", t!("Triggers"), t!("Mode"));
    // The common listed picker refreshes only the exact open origin. Keep its
    // option IDs visit-scoped even when the values of a replacement row match.
    let options = TriggerResponseMode::ALL.into_iter().enumerate().map(|(index, mode)| {
        (format!("{visit}:{advanced}:{index}"), trigger_mode_label(mode).to_owned())
    });
    choice(
        key, &label, t!("Global settings"), trigger_mode_label(shown).to_owned(),
        false, false,
        keyed_menu_step(options, index, move |bp, f, ctx, change| {
            if bp.in_game() || bp.settings.section != super::CONTROLLER
                || bp.page_focus_epoch != visit || bp.settings.gap18_advanced_parent.is_some() != advanced
                || !super::dropdowns::listed_dropdown_root(bp) || ctx.will_discard()
                || !crate::bigpicture::handoff::focused(ctx) || f.app.demo || f.app.exiting
            {
                return;
            }
            let mut live = ergonomics_store().lock().unwrap_or_else(|e| e.into_inner());
            match save_confirmed_trigger_mode(&mut live, &ergonomics_path(), left, shown, change) {
                Ok(true) => {
                    client::pads::reload_ergonomics(live.clone());
                    drop(live);
                    ctx.request_repaint();
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(kind = ?err.kind(), "Could not save global digital trigger mode");
                    f.actions.push(Action::Toast(
                        t!("Could not save the controller setting. The previous mapping is still active.").into(),
                    ));
                }
            }
        }),
    )
}

pub(super) fn trigger_threshold_row(left: bool, full_pull: bool) -> Row {
    trigger_threshold_row_for(&ergonomics_profile(), left, full_pull)
}

fn trigger_threshold_row_for(profile: &ControllerErgonomicsProfile, left: bool, full_pull: bool) -> Row {
    let config = (if left { profile.left_trigger } else { profile.right_trigger }).clamped();
    let key = match (left, full_pull) {
        (true, false) => "ctrl-trig-soft",
        (true, true) => "ctrl-trig-full",
        (false, false) => "ctrl-trig-right-soft",
        (false, true) => "ctrl-trig-right-full",
    };
    let label = format!("{} · {}", if left { "LT" } else { "RT" },
        if full_pull { t!("Dual-stage trigger full pull") } else { t!("Dual-stage trigger soft pull") });
    let note = format!("{} · {}", t!("Global settings"), trigger_mode_label(config.mode));
    choice(
        key, &label, &note,
        format!("{:.1}%", trigger_threshold_value(config, full_pull) * 100.0),
        trigger_threshold_next(config, full_pull, -1).is_none(),
        trigger_threshold_next(config, full_pull, 1).is_none(),
        step_act(move |_, f, _, delta| {
            let mut snapshot = ergonomics_profile();
            if !apply_trigger_threshold_step(&mut snapshot, left, full_pull, delta) { return; }
            persist_ergonomics_change(|p| {
                apply_trigger_threshold_step(p, left, full_pull, delta);
            }, |action| f.actions.push(action));
        }),
    )
}

/// Configure UI haptics separately from the game's vibration channel. This changes
/// the existing ergonomics profile; it does not emit a test pulse.
pub(super) fn ui_haptics_row() -> Row {
    let levels = HapticUiStrength::ALL;
    let now = ergonomics_profile().rumble.ui_haptics;
    let index = levels.iter().position(|level| *level == now).unwrap_or(0);
    choice("ctrl-ui-haptics", t!("Interface haptics"), t!("Global settings"),
        haptic_strength_label(now).to_owned(), index == 0, index + 1 == levels.len(),
        menu_step(levels.map(haptic_strength_label), Some(index), move |_, f, _, change| {
            persist_ergonomics_change(|p| {
                apply_reviewed_ergonomics_choice(&levels, &mut p.rumble.ui_haptics, now, change);
            }, |action| f.actions.push(action));
        }))
}

/// Interactive rumble intensity selector (`0%..=100%` in 10% steps).
pub(super) fn rumble_intensity_row() -> Row {
    let profile = ergonomics_profile();
    let pct = profile.rumble.intensity_pct;
    choice(
        "ctrl-rumble-intensity",
        t!("Game Rumble"),
        t!("Global settings"),
        global_rumble_value(profile.rumble),
        pct == 0,
        pct >= 100,
        step_act(|_, f, _, delta| {
            persist_ergonomics_change(|p| {
                apply_global_rumble_step(&mut p.rumble, delta);
            }, |action| f.actions.push(action));
        }),
    )
}

fn apply_global_rumble_step(rumble: &mut RumbleConfig, delta: i32) -> bool {
    let next = global_rumble_step(rumble.intensity_pct, delta);
    if next == rumble.intensity_pct || delta == 0 { return false; }
    rumble.intensity_pct = next;
    rumble.enabled = next > 0;
    true
}

fn global_rumble_step(pct: u8, delta: i32) -> u8 {
    let pct = pct.min(100);
    let cur = usize::from(pct / 10);
    // Imported real percentages need a neighbouring grid value, not a
    // second step after first silently flooring the displayed value.
    if delta < 0 && pct % 10 != 0 { return (cur as u8) * 10; }
    if delta == 0 { return pct; }
    (step_index(11, cur, delta, delta > 1) as u8) * 10
}

fn global_rumble_value(rumble: RumbleConfig) -> String {
    let rumble = rumble.clamped();
    if rumble.enabled {
        format!("{}%", rumble.intensity_pct)
    } else {
        format!("{} · {}%", t!("Off"), rumble.intensity_pct)
    }
}

/// The UI has no per-device ergonomic gain or haptic-strength backend. The
/// details show the two existing global settings without an action or claim
/// that this device has either hardware capability.
pub(super) fn global_haptics_readout(rumble: RumbleConfig) -> [Row; 2] {
    [
        Row::Info { label: t!("Game Rumble").into(),
            value: format!("{} · {}", t!("Global settings"), global_rumble_value(rumble)) },
        Row::Info { label: t!("Interface haptics").into(),
            value: format!("{} · {}", t!("Global settings"), haptic_strength_label(rumble.ui_haptics)) },
    ]
}

fn slot_name(index: usize, name: &str) -> String {
    t!("P{slot} · {name}", slot = index + 1, name = name)
}

fn slot_position(index: usize, total: usize) -> String {
    t!("P{slot} / {total}", slot = index + 1, total = total)
}

/// Every target ticket is captured from the presented exact source and
/// destination before the deferred StepAct is handed to the settings picker.
pub(super) fn controller_order_row(view: &OrderView, slot_index: usize) -> Option<Row> {
    let slot = view.roster.slots.get(slot_index)?;
    let total = view.roster.slots.len();
    if total < 2 { return None; }
    let tickets = {
        let st = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
        capture_order_options(&st, view, slot_index)
    };
    Some(controller_order_row_with(view, slot_index, tickets, slot))
}

fn controller_order_row_with(view: &OrderView, slot_index: usize, mut tickets: Vec<Option<ReorderTicket>>,
    slot: &SlotAssignment) -> Row {
    let total = view.roster.slots.len();
    let label = slot_name(slot.slot, &slot.name);
    let note = t!("Left/Right reorders controller slot (P1–P4).");
    let shown = view.clone();
    choice(
        view.row_key(slot_index), &label, note, slot_position(slot.slot, total),
        slot.slot == 0, slot.slot + 1 >= total,
        keyed_menu_step(view.roster.slots.iter().enumerate().map(|(index, entry)| (
            format!("{}:{index}", view.nonce), slot_name(entry.slot, &entry.name)
        )), Some(slot_index), move |bp, f, ctx, change| {
            let target = match change {
                ChoiceChange::Step(delta) => step_index(total, slot_index, delta, false),
                ChoiceChange::Pick(i) => i,
            };
            let Some(ticket) = tickets.get_mut(target).and_then(Option::take) else { return; };
            // Never capture a replacement ticket at confirmation. Verify the
            // original page/owner and re-read the current published roster.
            let scope = super::controller::reorder_scope(bp, f, ctx);
            if scope != Some(shown.scope) || !shown.ready() || shown.frame != ctx.cumulative_frame_nr()
                || ctx.will_discard() {
                if scope != Some(shown.scope) {
                    let mut st = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
                    revoke_matching_order_view(&mut st, shown.nonce);
                }
                bp.settings.pending_step = None;
                ctx.request_repaint();
                return;
            }
            let snapshot = client::poll_controllers();
            let live = reconcile_controller_slots(&snapshot.controllers);
            let roster = OrderRoster::capture(&snapshot.controllers, &live);
            let scope = super::controller::reorder_scope(bp, f, ctx);
            let order = {
                let mut st = slot_manager().lock().unwrap_or_else(|e| e.into_inner());
                if scope != Some(shown.scope) || roster.as_ref() != Some(&shown.roster) {
                    revoke_matching_order_view(&mut st, shown.nonce);
                    None
                } else {
                    confirm_presented_order(&mut st, &shown, scope, ctx.cumulative_frame_nr(), roster.as_ref(), ticket)
                }
            };
            if let Some(order) = order.as_ref() {
                // Session order stays live even if the existing save fails.
                client::pads::reload_slot_order(order.clone());
            } else {
                bp.settings.controller_cache = None;
            }
            persist_controller_order_after_move(order, client::pads::save_slot_order,
                |action| f.actions.push(action));
            bp.settings.pending_step = None;
            ctx.request_repaint();
        }),
    )
}

pub(super) fn is_sysfs(backend: &str) -> bool {
    backend.trim().eq_ignore_ascii_case("sysfs")
}

// A sysfs row describes hardware, not an independent input stream.
pub(super) fn addressable(pads: &[DetectedController], pad: &DetectedController) -> bool {
    let id = pad.id.trim();
    !is_sysfs(pad.backend) && !pad.backend.trim().is_empty() && !id.is_empty()
        && pads.iter().filter(|other| !is_sysfs(other.backend) && other.id.trim() == id).count() == 1
}

// The visible card must agree with the details/return guard: a reused
// backend token on the new transport is a different focus target. This key
// is UI-only and does not change the backend token used for test dispatch.
fn controller_card_key(
    id: &str,
    backend: &str,
    vendor: u16,
    product: u16,
    connection: ConnectionKind,
) -> String {
    format!(
        "ctrl-w13-device-{connection:?}:{}:{backend}:{vendor:04x}:{product:04x}:{}",
        backend.len(),
        id.trim(),
    )
}

// Share the qualified UI test row identity with the actual TestRequest
// producer. This key is never the backend reader token used for dispatch.
fn controller_test_key(id: &str, backend: &str, vendor: u16, product: u16,
    connection: ConnectionKind) -> String {
    format!("ctrl-test-{}", controller_card_key(id, backend, vendor, product, connection))
}

pub(super) fn controller_test_row_key(pad: &DetectedController) -> String {
    controller_test_key(&pad.id, pad.backend, pad.vendor_id, pad.product_id, pad.connection)
}

/// An ephemeral, observed input instance, never a controller display name or
/// a source node. Once a view observes removal it cannot bind to a replacement.
#[derive(Clone)]
pub(super) struct ControllerInstance {
    id: String,
    backend: &'static str,
    vendor_id: u16,
    product_id: u16,
    connection: ConnectionKind,
    generation: Option<u32>,
    disconnected: bool,
}

fn controller_reader_generation(id:&str)->Option<u32>{
    client::ActionSetSummary::input_action_device_generation(id).filter(|g|*g!=0)
}

impl ControllerInstance {
    pub(super) fn current(pads: &[DetectedController], pad: &DetectedController) -> Option<Self> {
        Self::current_with(pads,pad,controller_reader_generation)
    }

    fn current_with(pads:&[DetectedController],pad:&DetectedController,
        generation:impl FnOnce(&str)->Option<u32>)->Option<Self>{
        addressable(pads, pad).then(|| Self {
            id: pad.id.clone(),
            backend: pad.backend,
            vendor_id: pad.vendor_id,
            product_id: pad.product_id,
            connection: pad.connection,
            generation:generation(&pad.id),
            disconnected: false,
        })
    }

    pub(super) fn index(&self, pads: &[DetectedController]) -> Option<usize> {
        self.index_with(pads,controller_reader_generation)
    }

    fn index_with(&self,pads:&[DetectedController],generation:impl FnOnce(&str)->Option<u32>)->Option<usize>{
        if self.disconnected { return None; }
        let index=pads.iter().position(|pad| {
            pad.id == self.id && pad.backend == self.backend && pad.vendor_id == self.vendor_id
                && pad.product_id == self.product_id && pad.connection == self.connection
                && addressable(pads, pad)
        })?;
        // A recycled endpoint can look identical without an intervening UI
        // publication. The generation captured on the original row must match.
        (generation(&pads[index].id)==self.generation).then_some(index)
    }

    pub(super) fn observe(&mut self, pads: &[DetectedController]) -> Option<usize> {
        self.observe_with(pads,controller_reader_generation)
    }

    fn observe_with(&mut self,pads:&[DetectedController],generation:impl FnOnce(&str)->Option<u32>)->Option<usize>{
        let index = self.index_with(pads,generation);
        if index.is_none() { self.retire(); }
        index
    }

    pub(super) fn retire(&mut self) { self.disconnected = true; }

    pub(super) fn row_key(&self) -> String {
        controller_card_key(&self.id, self.backend, self.vendor_id, self.product_id, self.connection)
    }

    pub(super) fn input_key(&self) -> String {
        controller_test_key(&self.id, self.backend, self.vendor_id, self.product_id, self.connection)
    }
}

// Sysfs records enumerate possible physical nodes, not connected input
// streams. Unknown or ambiguous identity remains non-interactive.
pub(super) fn inventory_devices(pads: &[DetectedController]) -> impl Iterator<Item = &DetectedController> {
    pads.iter().filter(|pad| !is_sysfs(pad.backend) && !pad.backend.trim().is_empty())
}

pub(super) fn inventory_label(pad: &DetectedController) -> String {
    if let Some(label) = visible_device_name(&pad.name, &pad.id) {
        return bounded_device_text(label);
    }
    // An absent name retains its known family, while a raw source token is
    // not a user-facing name. Check the full token before the 80-char cap.
    if pad.family == ControllerFamily::Generic && !clean_device_text(&pad.name).is_empty() {
        t!("Controller").into()
    } else {
        family_label(pad).into()
    }
}

pub(super) fn inventory_card(pad: &DetectedController, pads: &[DetectedController]) -> Row {
    let label = inventory_label(pad);
    let Some(instance) = ControllerInstance::current(pads, pad) else {
        return Row::Info { label, value: t!("Input unavailable").into() };
    };
    // Same display names are valid. Disambiguate the visible names without
    // exposing node paths or pretending the inventory position is game order.
    let (mut ordinal, mut same_count) = (1, 0);
    for other in inventory_devices(pads).filter(|other| inventory_label(other) == label) {
        same_count += 1;
        if other.id == pad.id { ordinal = same_count; }
    }
    let label = if same_count > 1 { format!("#{ordinal} · {label}") } else { label };
    panel_button(&instance.row_key(), "", &label, act(move |bp, _, ctx| {
        super::controller::open_device_details(bp, ctx, instance);
    }))
}

fn detail_connection_label(pad: &DetectedController) -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        return super::controller::inventory_transport_label(pad);
    }
    match pad.connection {
        ConnectionKind::Wired => t!("Wired"),
        ConnectionKind::Wireless => t!("Wireless"),
        ConnectionKind::Unknown => t!("Unknown"),
    }
}

pub(super) fn steam_device_summary(pad: &DetectedController, families: &FamilyToggles) -> [Row; 2] {
    let connection = detail_connection_label(pad);
    let connection = match pad.battery_percent {
        Some(percent @ 0..=100) => format!("{connection} · {percent}%"),
        _ => connection.into(),
    };
    let state = if families.is_enabled(pad.family) {
        t!("Steam Input allowed for this type")
    } else {
        t!("Steam Input off for this type")
    };
    [
        Row::Info { label: inventory_label(pad), value: connection },
        Row::Info { label: family_label(pad).into(), value: state.into() },
    ]
}

fn family_label(pad: &DetectedController) -> &'static str {
    match pad.family {
        ControllerFamily::Generic => t!("Generic"),
        other => other.label(),
    }
}

pub(super) fn controller_label(pad: &DetectedController) -> String {
    let clean = clean_device_text(&pad.name);
    if clean.is_empty() { family_label(pad).to_owned() } else { clean }
}

// A single display-only name boundary for inventory, detail and test
// header. Do not rewrite the reader token or the actual matching identity.
pub(super) fn visible_device_name(raw: &str, reader_id: &str) -> Option<String> {
    let label = normalized_device_text(raw);
    (!label.is_empty()
        && !label.starts_with("/dev/") && !label.starts_with("/sys/")
        && !label.starts_with(r"\\?\")
        && label != normalized_device_text(reader_id))
        .then_some(label)
}

fn normalized_device_text(raw: &str) -> String {
    raw
        .chars()
        .filter(|c| !matches!(
            c,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
        ))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn bounded_device_text(label: String) -> String {
    label.chars().take(80).collect::<String>().trim_end().to_owned()
}

fn clean_device_text(raw: &str) -> String {
    bounded_device_text(normalized_device_text(raw))
}

fn safe_transport(pad: &DetectedController) -> String {
    if is_sysfs(pad.backend) {
        return t!("Input unavailable").to_owned();
    }
    let backend = pad.backend.trim();
    match (backend.is_empty(), pad.battery_percent) {
        (false, Some(percent @ 0..=100)) => format!("{backend} · {percent}%"),
        (false, _) => backend.to_owned(),
        (true, Some(percent @ 0..=100)) => format!("{percent}%"),
        (true, _) => t!("Unknown").to_owned(),
    }
}

fn capabilities_page(pad: &DetectedController, unique: bool) -> (String, String) {
    if !unique {
        return (t!("Input unavailable").to_owned(), t!("Read only").to_owned());
    }
    let value = match (pad.has_gyro, pad.has_rumble) {
        (true, true) => format!("{} · {}", t!("Gyro"), t!("Rumble")),
        (true, false) => t!("Gyro").to_owned(),
        (false, true) => t!("Rumble").to_owned(),
        (false, false) => t!("Standard input").to_owned(),
    };
    let motion_note = if pad.has_gyro {
        t!("Motion sensor reported")
    } else if pad.vendor_id == 0x045e && pad.product_id == 0x028e {
        t!("No gyro (Xbox 360 profile)")
    } else {
        t!("No motion sensor detected")
    };
    let note = if pad.vendor_id != 0 || pad.product_id != 0 {
        format!("{:04X}:{:04X} · {motion_note}", pad.vendor_id, pad.product_id)
    } else {
        motion_note.to_owned()
    };
    (value, note)
}

// The native Windows fallback exposes a reusable player index, not a
// connection generation. Never use it as a physical-device action target.
pub(super) fn indexed_detail_backend(pad: &DetectedController) -> bool {
    pad.backend.trim().eq_ignore_ascii_case("xinput") || pad.id.trim().starts_with("xinput-")
}

/// One live connection, not a model-level calibration key or the reassigned
/// player slot. Keep this only in the controller view; never persist it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DetailEndpoint {
    id: String,
    backend: &'static str,
    name: String,
    family: ControllerFamily,
    vendor: u16,
    product: u16,
    connection: ConnectionKind,
    rumble: bool,
    gyro: bool,
    // The inventory descriptor may be recycled between two paints. Keep its
    // reader stamp for connection-local settings; action callers still check
    // their own native source, capability and visit witnesses.
    reader_generation: Option<u32>,
}

impl DetailEndpoint {
    pub(super) fn select(pads: &[DetectedController], pad: &DetectedController) -> Option<Self> {
        Self::select_with(pads, pad, controller_reader_generation)
    }

    fn select_with(
        pads: &[DetectedController],
        pad: &DetectedController,
        generation: impl FnOnce(&str) -> Option<u32>,
    ) -> Option<Self> {
        (addressable(pads, pad) && !indexed_detail_backend(pad)).then(|| Self {
            id: pad.id.clone(),
            backend: pad.backend,
            name: pad.name.clone(),
            family: pad.family,
            vendor: pad.vendor_id,
            product: pad.product_id,
            connection: pad.connection,
            rumble: pad.has_rumble,
            gyro: pad.has_gyro,
            reader_generation: generation(&pad.id).filter(|&generation| generation != 0),
        })
    }

    pub(super) fn resolve<'a>(&self, pads: &'a [DetectedController]) -> Option<&'a DetectedController> {
        let pad = pads.iter().find(|pad| pad.id == self.id)?;
        (addressable(pads, pad)
            && !indexed_detail_backend(pad)
            && pad.backend == self.backend
            && pad.name == self.name
            && pad.family == self.family
            && pad.vendor_id == self.vendor
            && pad.product_id == self.product
            && pad.connection == self.connection
            && pad.has_rumble == self.rumble
            && pad.has_gyro == self.gyro)
            .then_some(pad)
    }

    pub(super) fn card_key(&self) -> String {
        controller_card_key(&self.id, self.backend, self.vendor, self.product, self.connection)
    }

    pub(super) fn input_key(&self) -> String {
        controller_test_key(&self.id, self.backend, self.vendor, self.product, self.connection)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DevicePreferenceScope {
    pub owner: model::SteamId,
    pub epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct DevicePreference {
    pub alias: String,
    pub allow_identify: bool,
}
impl Default for DevicePreference {
    fn default() -> Self { Self { alias: String::new(), allow_identify: true } }
}
impl DevicePreference {
    pub(super) fn set_alias(&mut self, raw: &str) { self.alias = clean_device_text(raw); }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DevicePreferenceTarget {
    Durable(String),
    Connection(DetailEndpoint),
}

fn hardware_token(pad: &DetectedController) -> Option<String> {
    if indexed_detail_backend(pad) || is_sysfs(pad.backend) || pad.backend.trim().is_empty() { return None; }
    // These are exact producer-owned connection markers, not a name
    // containing "Odin". The generation-bearing UHID source is still physical Odin.
    if pad.id.split('#').skip(1).any(|part| {
        part == "ip=odin-0" || part.strip_prefix("ip=odin-uhid-").is_some_and(|g| {
            !g.is_empty() && g.parse::<u64>().is_ok_and(|n| n != 0)
        })
    }) {
        return Some("odin-integrated".into());
    }
    let mut tokens = pad.id.split('#').skip(1).filter_map(|part| part.strip_prefix("hw="));
    let token = tokens.next()?;
    if tokens.next().is_some() || token.is_empty() || token.len() > 512
        || token.len() % 2 != 0 || !token.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let bytes: Option<Vec<u8>> = (0..token.len()).step_by(2)
        .map(|i| u8::from_str_radix(&token[i..i+2], 16).ok()).collect();
    let decoded = String::from_utf8(bytes?).ok()?;
    // Producer encodes kernel uniq or phys, or raw SDL serial. Phys denotes a
    // replaceable USB position, not a controller. Reject obvious placeholders.
    if decoded.starts_with("phys:") { return None; }
    let value = decoded.strip_prefix("uniq:").unwrap_or(&decoded).trim();
    if value.chars().count() < 4 || value.chars().any(char::is_control)
        || matches!(value.to_ascii_lowercase().as_str(), "unknown" | "none" | "null" | "default" | "n/a" | "not set"
            | "123456" | "12345678" | "0123456789" | "1234567890")
        || value.chars().filter(|c| c.is_ascii_alphanumeric()).all(|c| c == '0' || c == 'f' || c == 'F')
        || value.chars().all(|c| Some(c) == value.chars().next()) { return None; }
    if pad.vendor_id == 0 || pad.product_id == 0 { return None; }
    Some(format!("{:04x}:{:04x}:{}", pad.vendor_id, pad.product_id, token.to_ascii_lowercase()))
}

#[cfg(test)]
fn preference_target(pad: &DetectedController, pads: &[DetectedController]) -> Option<DevicePreferenceTarget> {
    DevicePreferenceMemory::default().target(pad, pads)
}

type DurablePreferences = std::collections::BTreeMap<String, DevicePreference>;

fn device_preferences_path(owner: model::SteamId) -> PathBuf {
    client::store::config_dir().join(format!("controller-device-preferences-{owner}.json"))
}

fn load_device_preferences(path: &Path) -> std::io::Result<DurablePreferences> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > 256 * 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid controller preferences"));
    }
    let map: DurablePreferences = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(std::io::Error::other)?;
    if map.len() > 256 || map.values().any(|p| clean_device_text(&p.alias) != p.alias) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid controller preference values"));
    }
    Ok(map)
}

fn write_device_preferences(path: &Path, map: &DurablePreferences) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().ok_or_else(|| std::io::Error::other("Missing device preferences directory"))?;
    let json = serde_json::to_vec(map).map_err(std::io::Error::other)?;
    if map.len() > 256 || json.len() > 256 * 1024 { return Err(std::io::Error::other("Too many device preferences")); }
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&json)?;
    tmp.as_file().sync_all()?;
    if &load_device_preferences(tmp.path())? != map { return Err(std::io::Error::other("Device preferences staging mismatch")); }
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn persist_device_preferences(path: &Path, before: &DurablePreferences, after: &DurablePreferences) -> std::io::Result<()> {
    // Do not overwrite an externally changed/invalid file; publish in memory
    // only after the atomic replacement has been independently read back.
    if &load_device_preferences(path)? != before { return Err(std::io::Error::other("Device preferences changed")); }
    write_device_preferences(path, after)?;
    match load_device_preferences(path) {
        Ok(saved) if &saved == after => Ok(()),
        _ => {
            write_device_preferences(path, before)?;
            Err(std::io::Error::other("Device preferences did not read back; previous values restored"))
        }
    }
}

#[derive(Clone, Default)]
struct DevicePreferenceMemory {
    scope: Option<DevicePreferenceScope>,
    // None is an unread account table; Some(empty) is a verified default.
    durable: Option<DurablePreferences>,
    identify_revision: u64,
    connections: Vec<(DetailEndpoint, DevicePreference)>,
    // Once simultaneous endpoints expose the same token, it cannot identify
    // any one of them even after one disappears. Never promote that token
    // again in this settings context on a later account visit.
    conflicted: std::collections::BTreeSet<String>,
}
impl DevicePreferenceMemory {
    fn reconcile(&mut self, scope: Option<DevicePreferenceScope>, pads: &[DetectedController], load: impl FnOnce(model::SteamId) -> std::io::Result<DurablePreferences>) {
        self.reconcile_with(scope, pads, controller_reader_generation, load);
    }

    fn reconcile_with(
        &mut self,
        scope: Option<DevicePreferenceScope>,
        pads: &[DetectedController],
        mut generation: impl FnMut(&str) -> Option<u32>,
        load: impl FnOnce(model::SteamId) -> std::io::Result<DurablePreferences>,
    ) {
        if self.scope != scope {
            self.scope = scope;
            self.connections.clear();
            self.durable = None;
            self.identify_revision = self.identify_revision.saturating_add(1);
        }
        if self.durable.is_none() && let Some(s) = scope.filter(|s| s.owner != 0 && s.epoch != 0) {
            // A read error is not a cached empty table. Retry during ordinary reconciliation.
            self.durable = load(s.owner).ok();
        }
        self.connections.retain(|(endpoint, _)| {
            endpoint.resolve(pads).is_some_and(|pad| {
                generation(&pad.id).filter(|&generation| generation != 0)
                    == endpoint.reader_generation
            })
        });
        let mut seen = std::collections::BTreeSet::new();
        for key in pads.iter().filter_map(hardware_token) {
            if !seen.insert(key.clone()) { self.conflicted.insert(key); }
        }
    }

    fn target(&self, pad: &DetectedController, pads: &[DetectedController]) -> Option<DevicePreferenceTarget> {
        Some(self.target_for_endpoint(pad, pads, DetailEndpoint::select(pads, pad)?))
    }

    fn target_for_endpoint(&self, pad: &DetectedController, pads: &[DetectedController], endpoint: DetailEndpoint) -> DevicePreferenceTarget {
        if let Some(key) = hardware_token(pad)
            && !self.conflicted.contains(&key)
            && pads.iter().filter(|other| hardware_token(other).as_ref() == Some(&key)).count() == 1
        {
            DevicePreferenceTarget::Durable(key)
        } else {
            DevicePreferenceTarget::Connection(endpoint)
        }
    }

    fn preference(&self, target: &DevicePreferenceTarget) -> Option<DevicePreference> {
        let durable = self.durable.as_ref()?;
        let entry = match target {
            DevicePreferenceTarget::Durable(key) => durable.get(key),
            DevicePreferenceTarget::Connection(endpoint) => self.connections.iter().find(|(e, _)| e == endpoint).map(|(_, p)| p),
        };
        Some(entry.cloned().unwrap_or_default())
    }

    fn pulse_row_with(&self, scope: Option<DevicePreferenceScope>, pad: &DetectedController, pads: &[DetectedController],
        generation: impl FnOnce(&str) -> Option<u32>, diagnostic_allowed: impl FnOnce(&DetectedController) -> bool,
    ) -> Option<IdentifyPulseRow> {
        let scope = scope.filter(|s| Some(*s) == self.scope && s.owner != 0 && s.epoch != 0)?;
        let endpoint = DetailEndpoint::select_with(pads, pad, generation)?;
        let target = self.target_for_endpoint(pad, pads, endpoint.clone());
        (self.identify_revision != u64::MAX && self.preference(&target)?.allow_identify && diagnostic_allowed(pad))
            .then_some(IdentifyPulseRow { scope, endpoint, target, revision: self.identify_revision })
    }

    fn apply(&mut self, scope: DevicePreferenceScope, target: &DevicePreferenceTarget, preference: DevicePreference,
        persist: impl FnOnce(&DurablePreferences, &DurablePreferences) -> std::io::Result<()>) -> std::io::Result<()> {
        if self.scope != Some(scope) || scope.owner == 0 || scope.epoch == 0 {
            return Err(std::io::Error::other("Controller account or connection changed"));
        }
        let previous = self.preference(target).ok_or_else(|| std::io::Error::other("Previous device preferences unavailable"))?;
        let identify_changed = previous.allow_identify != preference.allow_identify;
        match target {
            DevicePreferenceTarget::Durable(key) => {
                let before = self.durable.as_ref().ok_or_else(|| std::io::Error::other("Previous device preferences unavailable"))?;
                let mut after = (*before).clone();
                if preference == DevicePreference::default() { after.remove(key); }
                else { after.insert(key.clone(), preference); }
                if after != *before { persist(before, &after)?; self.durable = Some(after); }
            }
            DevicePreferenceTarget::Connection(endpoint) => {
                self.connections.retain(|(e, _)| e != endpoint);
                if preference != DevicePreference::default() { self.connections.push((endpoint.clone(), preference)); }
            }
        }
        if identify_changed { self.identify_revision = self.identify_revision.saturating_add(1); }
        Ok(())
    }
}

// A drawable button is a permit for one view of the account and reader, not just a stable row key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IdentifyPulseRow {
    scope: DevicePreferenceScope,
    endpoint: DetailEndpoint,
    target: DevicePreferenceTarget,
    revision: u64,
}

impl IdentifyPulseRow {
    pub(super) fn request_if_current(&self, current: Option<Self>, queue: impl FnOnce() -> bool) -> bool {
        current.as_ref() == Some(self) && queue()
    }
}

fn preferences_id() -> Id { Id::unique("bp-device-personalization") }

pub(super) fn reconcile_device_preferences(ctx: &Context, scope: Option<DevicePreferenceScope>, pads: &[DetectedController]) {
    let mut memory: DevicePreferenceMemory = ctx.data(|data| data.get_temp(preferences_id())).unwrap_or_default();
    memory.reconcile(scope, pads, |owner| load_device_preferences(&device_preferences_path(owner)));
    ctx.data_mut(|data| data.insert_temp(preferences_id(), memory));
}

pub(super) fn scoped_preference_target(ctx: &Context, pad: &DetectedController, pads: &[DetectedController]) -> Option<DevicePreferenceTarget> {
    ctx.data(|data| data.get_temp::<DevicePreferenceMemory>(preferences_id()))
        .unwrap_or_default().target(pad, pads)
}

pub(super) fn device_preference(ctx: &Context, target: &DevicePreferenceTarget) -> Option<DevicePreference> {
    ctx.data(|data| data.get_temp::<DevicePreferenceMemory>(preferences_id()))?.preference(target)
}

pub(super) fn identify_pulse_row(ctx: &Context, scope: Option<DevicePreferenceScope>, pad: &DetectedController,
    pads: &[DetectedController]) -> Option<IdentifyPulseRow> {
    let memory = ctx.data(|data| data.get_temp::<DevicePreferenceMemory>(preferences_id()))?;
    memory.pulse_row_with(scope, pad, pads, controller_reader_generation, client::pads::haptics::diagnostic_pulse_allowed)
}

pub(super) fn update_device_preference(ctx: &Context, scope: DevicePreferenceScope, target: &DevicePreferenceTarget,
    change: impl FnOnce(&mut DevicePreference)) -> std::io::Result<()> {
    let mut memory: DevicePreferenceMemory = ctx.data(|data| data.get_temp(preferences_id())).unwrap_or_default();
    let mut value = memory.preference(target).ok_or_else(|| std::io::Error::other("Previous device preferences unavailable"))?;
    change(&mut value);
    memory.apply(scope, target, value, |before, after| persist_device_preferences(&device_preferences_path(scope.owner), before, after))?;
    ctx.data_mut(|data| data.insert_temp(preferences_id(), memory));
    ctx.request_repaint();
    Ok(())
}

pub(super) fn personalized_label(ctx: &Context, pad: &DetectedController, pads: &[DetectedController]) -> String {
    let alias = scoped_preference_target(ctx, pad, pads).and_then(|target| device_preference(ctx, &target)).map(|p| p.alias).unwrap_or_default();
    if alias.is_empty() { inventory_label(pad) } else { alias }
}

pub(super) fn detail_readout(pad: &DetectedController) -> Vec<Row> {
    let (capabilities, note) = capabilities_page(pad, true);
    vec![
        Row::Info { label: inventory_label(pad), value: safe_transport(pad) },
        Row::Info { label: capabilities, value: note },
    ]
}

fn current_page(ctx: &Context, id: Id, count: usize) -> usize {
    ctx.data(|data| data.get_temp::<usize>(id))
        .unwrap_or(0)
        .min(count.saturating_sub(1))
}

fn store_page(ctx: &Context, id: Id, current: usize, next: usize) -> bool {
    if next == current {
        return false;
    }
    ctx.data_mut(|data| data.insert_temp(id, next));
    ctx.request_repaint();
    true
}

// Keep just a page index in egui memory. Always rebuild the values from
// the current snapshot. No subscriptions, device probes or preference writes.
fn pages(ctx: &Context, key: String, label: &str, entries: &[(&str, &str)]) -> Row {
    let id = Id::unique(("bp-controller-detail", &key));
    let count = entries.len();
    if count == 0 {
        return choice(key, label, "", String::new(), true, true, step_act(|_, _, _, _| {}));
    }
    let index = current_page(ctx, id, count);
    let (value, note) = entries[index];
    choice(
        key, label, note, value.to_owned(), index == 0, index + 1 == count,
        step_act(move |_, _, ctx, delta| {
            let current = current_page(ctx, id, count);
            let next = step_index(count, current, delta, delta > 1);
            store_page(ctx, id, current, next);
        }),
    )
}

fn paddle_label(paddle: Paddle) -> &'static str {
    match paddle {
        Paddle::Paddle1 => t!("P1 (R4)"),
        Paddle::Paddle2 => t!("P2 (L4)"),
        Paddle::Paddle3 => t!("P3 (R5)"),
        Paddle::Paddle4 => t!("P4 (L5)"),
    }
}

fn action_label(action: PaddleAction) -> &'static str {
    match action {
        PaddleAction::Unbound => t!("Unbound"),
        PaddleAction::A => t!("A"),
        PaddleAction::B => t!("B"),
        PaddleAction::X => t!("X"),
        PaddleAction::Y => t!("Y"),
        PaddleAction::Lb => t!("LB"),
        PaddleAction::Rb => t!("RB"),
        PaddleAction::L3 => t!("L3"),
        PaddleAction::R3 => t!("R3"),
    }
}

fn next_paddle_action(action: PaddleAction, delta: i32) -> PaddleAction {
    let choices = PaddleAction::ALL;
    let current = choices.iter().position(|&a| a == action).unwrap_or(0);
    let next = (current as i32 + delta.signum()).rem_euclid(choices.len() as i32);
    choices[next as usize]
}

fn paddle_save_notice(result: std::io::Result<()>) -> Option<extensions::Action> {
    result.err().map(|err| {
        tracing::warn!(kind = ?err.kind(), "Could not save global back paddle binding");
        extensions::Action::Toast(
            t!("Could not save the controller setting. The previous mapping is still active.").into(),
        )
    })
}

type PaddlePair = (PaddleMapping, Option<PaddleMapping>);
type PaddleReadback = (u16, u16, bool, bool);

/// Stable choices in the controller root, independent of attached devices.
/// Only observe already-published runtime caches here: rendering never loads
/// a profile or runs a hardware probe. The four rows share one config pair.
pub(super) fn back_paddle_rows() -> [Row; 4] {
    let app = active_game_app_id();
    let pair = cached_paddle_pair(app);
    let readbacks = Paddle::ALL.map(|paddle| {
        if pair.is_some() && app != 0 {
            paddle_binding_readback(app, paddle.index())
        } else {
            None
        }
    });
    if active_game_app_id() != app {
        return paddle_rows_from_snapshot(None, None, [None; 4]);
    }
    paddle_rows_from_snapshot(Some(app), pair, readbacks)
}

fn paddle_rows_from_snapshot(
    app: Option<u32>,
    pair: Option<PaddlePair>,
    readbacks: [Option<PaddleReadback>; 4],
) -> [Row; 4] {
    Paddle::ALL.map(|p| paddle_choice(p, app, pair, readbacks[p.index()]))
}

fn paddle_key(paddle: Paddle) -> &'static str {
    ["ctrl-paddle-1", "ctrl-paddle-2", "ctrl-paddle-3", "ctrl-paddle-4"][paddle.index()]
}

// Preserve every non-global record and the other three global slots. Unbinding
// here deliberately does NOT unset a game override or its legacy/R5 binding.
fn global_paddle_change(
    mut cfg: PaddleConfig, paddle: Paddle, change: ChoiceChange,
) -> Option<PaddleConfig> {
    let old = cfg.global.get(paddle);
    let next = match change {
        ChoiceChange::Pick(i) => PaddleAction::ALL.get(i).copied().unwrap_or(old),
        ChoiceChange::Step(delta) => next_paddle_action(old, delta),
    };
    if next == old { return None; }
    cfg.global.set(paddle, next);
    Some(cfg)
}

// Read at activation, not menu creation: a stale menu must not overwrite other
// global or per-game edits. The client replaces the file before publishing it.
#[cfg(test)] // Also exercises the real global-only save path in controller.rs.
pub(super) fn save_global_paddle(paddle: Paddle, change: ChoiceChange) -> std::io::Result<()> {
    if let Some(cfg) = global_paddle_change(paddle_config(), paddle, change) {
        client::pads::reload_paddle_config(cfg)?;
    }
    Ok(())
}

fn reviewed_paddle_change(
    cfg: PaddleConfig, paddle: Paddle, change: ChoiceChange,
    reviewed_app: u32, current_app: u32, reviewed_global: PaddleAction,
) -> Option<PaddleConfig> {
    if reviewed_app != current_app || cfg.global.get(paddle) != reviewed_global {
        return None;
    }
    global_paddle_change(cfg, paddle, change)
}

// Same XInput bit definitions as the existing native paddle mapping. Include
// the additional legacy keys, and keep any unrecognized bits explicit.
fn paddle_mask_label(mask: u16) -> String {
    if mask == 0 { return action_label(PaddleAction::Unbound).into(); }
    let mut labels = Vec::new();
    let mut remaining = mask;
    for action in PaddleAction::ALL {
        let bit = action.xinput_bit();
        if remaining & bit != 0 {
            labels.push(action_label(action).to_owned());
            remaining &= !bit;
        }
    }
    for (bit, label) in [
        (0x0010, t!("Menu")), (0x0020, t!("View")),
        (0x0001, t!("D-Pad Up")), (0x0002, t!("D-Pad Down")),
        (0x0004, t!("D-Pad Left")), (0x0008, t!("D-Pad Right")),
    ] {
        if remaining & bit != 0 {
            labels.push(label.to_owned());
            remaining &= !bit;
        }
    }
    if remaining != 0 { labels.push(format!("0x{remaining:04X}")); }
    labels.join(" + ")
}

fn paddle_readback_note(paddle: Paddle, readback: Option<PaddleReadback>) -> String {
    // Both masks are post-gate and represent cached runtime mapping, not a
    // physical press or confirmed hardware delivery. A programmed R5 can
    // emit its own commands, so do not call the entire button unbound.
    let Some((legacy, reorder, extended, r5_owned)) = readback else {
        return t!("Runtime mapping unavailable (configuration only)").into();
    };
    let cached = t!("Cached mapping (not an input test)");
    if !extended {
        return format!("{cached}: {}", t!("Extended buttons off"));
    }
    if paddle == Paddle::Paddle3 && r5_owned {
        return format!("{cached}: {}", t!("R5 program owns this button"));
    }
    format!("{cached}: {} {} | {} {} | OR {}",
        t!("Legacy"), paddle_mask_label(legacy), t!("Reorder"), paddle_mask_label(reorder),
        paddle_mask_label(legacy | reorder))
}

fn paddle_source_note(
    paddle: Paddle, app: u32, global: PaddleMapping, game_override: Option<PaddleMapping>,
    readback: Option<PaddleReadback>,
) -> String {
    let editing = t!("Editing global mapping");
    let game_entry = format!("{} > {}", t!("Controller Layout"), t!("Back Paddles"));
    if app == 0 {
        return format!("{editing} | {}\n{}: {game_entry}", t!("No active game"), t!("Per-game legacy"));
    }
    let (source, configured) = if let Some(mapping) = game_override {
        (t!("Game override"), mapping.get(paddle))
    } else {
        (t!("Game inherits global"), global.get(paddle))
    };
    // A full per-game reorder override is separate from the legacy game
    // layout source; the Controller Layout entry edits only that latter source.
    format!("{editing} | #{app} {source}: {}\n{}\n{}: {game_entry}",
        action_label(configured), paddle_readback_note(paddle, readback), t!("Per-game legacy"))
}

fn paddle_choice(
    paddle: Paddle, app: Option<u32>, pair: Option<PaddlePair>, readback: Option<PaddleReadback>,
) -> Row {
    let (Some(app), Some((global, game_override))) = (app, pair) else {
        return choice(paddle_key(paddle), paddle_label(paddle),
            t!("Global mapping snapshot temporarily unavailable"), t!("Unknown").into(),
            true, true, step_act(|_, _, ctx, _| ctx.request_repaint()));
    };
    let current = global.get(paddle);
    let choices = PaddleAction::ALL;
    let note = paddle_source_note(paddle, app, global, game_override, readback);
    // ListedDropdown compares the origin's whole option list, not translated
    // labels alone. Bind menu tokens to the reviewed game context without
    // changing stable row/focus identities or the global-only edit target.
    let menu = choices.iter().map(|a| (
        format!("global-paddle-{app}-{}", a.label()), action_label(*a).to_owned()
    ));
    choice(paddle_key(paddle), paddle_label(paddle), &note,
        action_label(current).into(), false, false,
        keyed_menu_step(menu, choices.iter().position(|&a| a == current), move |_, f, ctx, change| {
            // Explicit setting action only. The render snapshot never reads
            // disk, and the client owns save-before-publish outside UI locks.
            if active_game_app_id() == app {
                if let Some(cfg) = reviewed_paddle_change(paddle_config(), paddle, change,
                    app, active_game_app_id(), current)
                    && active_game_app_id() == app
                {
                    f.actions.extend(paddle_save_notice(client::pads::reload_paddle_config(cfg)));
                }
            }
            ctx.request_repaint();
        }),
    )
}


fn editable_details(ctx: &Context, key: String, label: &str, entries: &[(&str, &str)]) -> Row {
    let id = Id::unique(("bp-controller-detail", &key));
    let n = entries.len();
    if n == 0 { return pages(ctx, key, label, entries); }
    let page = current_page(ctx, id, n);
    let (value, note) = entries[page];
    let menu = entries.iter().enumerate().map(|(i, (value, _))|
        (format!("detail-{i}"), (*value).to_owned())
    );
    choice(key, label, note, value.into(), page == 0, page + 1 == n,
        keyed_menu_step(menu, Some(page), move |_, _, ctx, change| {
            let current = current_page(ctx, id, n);
            store_page(ctx, id, current, change.index(n, current));
        }))
}

pub(super) fn shortcuts(ctx: &Context, swap: bool) -> Row {
    let quick = match (swap, cfg!(all(target_os = "linux", target_arch = "aarch64"))) {
        (true, true) => t!("Guide + A / B"),
        (true, false) => t!("Guide + B"),
        (false, _) => t!("Guide + A"),
    };
    pages(ctx, "ctrl-shortcuts".into(), t!("Launcher shortcuts"), &[
        (t!("Guide button"), t!("Menu")),
        (quick, t!("Quick Access")),
        (t!("Guide + X"), t!("On-screen keyboard")),
    ])
}

pub(super) fn device(ctx: &Context, index: usize, pads: &[DetectedController], families: &FamilyToggles) -> Row {
    let Some(pad) = pads.get(index) else {
        return Row::Info {
            label: format!("#{}", index + 1),
            value: t!("Input unavailable").to_owned(),
        };
    };
    let family = family_label(pad);
    let unique = addressable(pads, pad);
    let connection = detail_connection_label(pad);
    let status = if !unique {
        t!("Input unavailable")
    } else if families.is_enabled(pad.family) {
        t!("Steam Input allowed for this type")
    } else {
        t!("Steam Input off for this type")
    };
    let transport = safe_transport(pad);
    let (caps_value, caps_note) = capabilities_page(pad, unique);
    let name = inventory_label(pad);
    // Keep stable IDs across order changes. Ambiguous rows use a separate namespace.
    let key = if unique { format!("ctrl-detail-{}", pad.id.trim()) } else { format!("ctrl-info-{index}") };
    let order_value = format!("#{}", index + 1);
    if !unique {
        return pages(ctx, key, &format!("#{} · {}", index + 1, name), &[
            (connection, &transport),
            (family, status),
            (&caps_value, &caps_note),
            (&order_value, t!("Detection order only. Game order unknown.")),
        ]);
    }

    let slots = reconcile_controller_slots(pads);
    let pad_key = PhysicalDeviceKey::from_hardware(
        pad.vendor_id,
        pad.product_id,
        Some(pad.id.as_str()),
        &pad.name,
    );
    let slot_text = slots
        .iter()
        .find(|s| s.physical_key == pad_key)
        .map(|s| slot_position(s.slot, slots.len().max(1)))
        .unwrap_or_else(|| order_value.clone());
    let ergo = ergonomics_profile();
    let curve_val = format!(
        "{} / {}",
        curve_label(ergo.left_stick.curve),
        curve_label(ergo.right_stick.curve),
    );
    let curve_note = format!("{} · {}", t!("Global settings"), t!("Left Stick Response Curve"));
    let trig_val = format!(
        "LT {:.1}% / {:.1}% · RT {:.1}% / {:.1}%",
        ergo.left_trigger.soft_pull_threshold * 100.0,
        ergo.left_trigger.full_pull_threshold * 100.0,
        ergo.right_trigger.soft_pull_threshold * 100.0,
        ergo.right_trigger.full_pull_threshold * 100.0,
    );
    let trig_note = format!("{} · {}", t!("Global settings"), t!("Dual-stage trigger soft / full pull"));
    let live_rumble = client::pads::ergonomics().rumble;
    let rumble_val = global_rumble_value(live_rumble);
    let rumble_note = format!("{} · {}", t!("Global settings"), t!("Game Rumble"));
    let haptics_val = haptic_strength_label(live_rumble.ui_haptics);
    let haptics_note = format!("{} · {}", t!("Global settings"), t!("Interface haptics"));
    let slot_note = t!("Multi-pad order (P1–P4)");

    editable_details(ctx, key, &format!("#{} · {}", index + 1, name), &[
        (connection, &transport),
        (family, status),
        (&caps_value, &caps_note),
        (&order_value, t!("Detection order only. Game order unknown.")),
        (&curve_val, &curve_note),
        (&trig_val, &trig_note),
        (&rumble_val, &rumble_note),
        (haptics_val, &haptics_note),
        (&slot_text, slot_note),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn m26l_global_rumble_and_ui_haptics_readbacks_are_independent_read_only() {
        let cfg = RumbleConfig { enabled: false, intensity_pct: 37, ui_haptics: HapticUiStrength::High };
        let [Row::Info { label: game_label, value: game }, Row::Info { label: ui_label, value: ui }] =
            global_haptics_readout(cfg) else { panic!("both global values are read-only") };
        assert_eq!(game_label, t!("Game Rumble"));
        assert_eq!(ui_label, t!("Interface haptics"));
        assert!(game.contains(t!("Global settings")) && game.contains(t!("Off")) && game.contains("37%"));
        assert_eq!(ui, format!("{} · {}", t!("Global settings"), haptic_strength_label(HapticUiStrength::High)));
        let changed_game = RumbleConfig { enabled: true, intensity_pct: 90, ..cfg };
        let [Row::Info { value: next_game, .. }, Row::Info { value: same_ui, .. }] =
            global_haptics_readout(changed_game) else { panic!() };
        assert_ne!(game, next_game);
        assert_eq!(ui, same_ui);
        let changed_ui = RumbleConfig { ui_haptics: HapticUiStrength::Off, ..changed_game };
        let [Row::Info { value: same_game, .. }, Row::Info { value: next_ui, .. }] =
            global_haptics_readout(changed_ui) else { panic!() };
        assert_eq!(next_game, same_game);
        assert_ne!(same_ui, next_ui);
        assert_eq!(global_rumble_step(37, -1), 30);
        assert_eq!(global_rumble_step(37, 1), 40);
        assert_eq!(global_rumble_step(1, -1), 0);
        assert_eq!(global_rumble_step(99, 1), 100);
        assert_eq!(global_rumble_step(37, 0), 37);
    }

    #[test]
    fn controller_details_follow_the_selected_catalog_in_all_five_languages() {
        use i18n::Lang::*;
        for (lang, linear, hair_trigger, medium, order) in [
            (English, "Linear", "Hair Trigger", "Medium", "Multi-pad order (P1–P4)"),
            (SimplifiedChinese, "线性", "一触即发", "中", "多手柄槽位顺序（P1–P4）"),
            (Spanish, "Lineal", "Gatillo sensible", "Media", "Orden de los mandos (P1–P4)"),
            (French, "Linéaire", "Gâchette sensible", "Moyenne", "Ordre des manettes (P1–P4)"),
            (Russian, "Линейная", "Чувствительный триггер", "Средняя", "Порядок контроллеров (P1–P4)"),
        ] {
            crate::builtin::with_language(lang, || {
                assert_eq!(curve_label(StickResponseCurve::Linear), linear);
                assert_eq!(trigger_mode_label(TriggerResponseMode::HairTrigger), hair_trigger);
                assert_eq!(haptic_strength_label(HapticUiStrength::Medium), medium);
                assert_eq!(t!("Multi-pad order (P1–P4)"), order);
                assert_eq!(slot_name(3, "Pad {slot}"), "P4 · Pad {slot}");
                assert_eq!(slot_position(0, 4), "P1 / 4");
                assert_eq!(Paddle::ALL.map(paddle_label), ["P1 (R4)", "P2 (L4)", "P3 (R5)", "P4 (L5)"]);
                if lang == SimplifiedChinese {
                    assert_eq!(curve_label(StickResponseCurve::Relaxed), "舒缓");
                    assert_eq!(curve_label(StickResponseCurve::Aggressive), "激进");
                }
            });
        }
    }

    fn pad(id: &str) -> DetectedController {
        DetectedController {
            id: id.into(), name: "Twin".into(), backend: "SDL3",
            family: ControllerFamily::Xbox, vendor_id: 0, product_id: 0,
            connection: ConnectionKind::Wireless, slot: None, battery_percent: Some(0),
            has_rumble: false, has_gyro: false, live: Default::default(),
        }
    }

    #[test]
    fn matching_names_keep_distinct_focus_keys_and_follow_snapshot_order() {
        let ctx = Context::default();
        let cfg = FamilyToggles::default();
        let mut pads = [pad("a"), pad("b")];
        let Row::Choice { key: a, .. } = device(&ctx, 0, &pads, &cfg) else { panic!() };
        let Row::Choice { key: b, label, note, .. } = device(&ctx, 1, &pads, &cfg) else { panic!() };
        assert_ne!(a, b);
        assert_eq!(label, "#2 · Twin");
        assert_eq!(note, "SDL3 · 0%");
        pads.swap(0, 1);
        let Row::Choice { key, label, .. } = device(&ctx, 0, &pads, &cfg) else { panic!() };
        assert_eq!(key, b);
        assert_eq!(label, "#1 · Twin");
    }

    #[test]
    fn w52_player_info_inventory_and_detail_never_reexpose_reader_name() {
        let token = "synthetic-reader-identifier-".repeat(8);
        let mut selected = pad(&token);
        selected.family = ControllerFamily::Generic;
        selected.name = token.clone();
        let label = inventory_label(&selected);
        assert_eq!(label, t!("Controller"));
        let rows = detail_readout(&selected);
        assert!(matches!(&rows[0], Row::Info { label: detail, .. } if detail == &label));
        assert!(!label.contains("synthetic-reader"));
        selected.name = "/dev/input/event99".into();
        assert_eq!(inventory_label(&selected), t!("Controller"));
        assert!(matches!(&detail_readout(&selected)[0], Row::Info { label, .. } if label == t!("Controller")));
        selected.name = "\u{202e}Twin\tPad".into();
        assert_eq!(inventory_label(&selected), "Twin Pad");
        assert!(matches!(&detail_readout(&selected)[0], Row::Info { label, .. } if label == "Twin Pad"));
        assert_eq!(visible_device_name(&selected.name, &selected.id).as_deref(), Some("Twin Pad"));
        assert_eq!(selected.id, token, "display sanitization must never rewrite source identity");
    }

    #[test]
    fn ui_w13_inventory_uses_input_instances_not_nodes_or_display_names() {
        let mut node = pad("debug");
        node.backend = "sysfs";
        node.name = "/dev/input/event47".into();
        let mut first = pad("same-name-a");
        first.name = "/dev/input/event19".into();
        let second = pad("same-name-b");
        let mut pads = vec![node, first, second];
        assert_eq!(inventory_devices(&pads).count(), 2);
        assert!(!inventory_label(&pads[1]).contains("/dev/"));
        let a = ControllerInstance::current(&pads, &pads[1]).unwrap();
        let mut b = ControllerInstance::current(&pads, &pads[2]).unwrap();
        assert_ne!(a.row_key(), b.row_key());
        pads.swap(1, 2);
        assert_eq!((a.index(&pads), b.observe(&pads)), (Some(2), Some(1)));
        let lost = pads.remove(1);
        assert_eq!((a.index(&pads), b.observe(&pads)), (Some(1), None));
        pads.push(lost);
        assert!(b.index(&pads).is_none(), "view must not rebind after loss");
        pads.push(pad("same-name-a"));
        assert!(a.index(&pads).is_none(), "ambiguous endpoint must be unaddressable");
        assert!(matches!(inventory_card(&pads[1], &pads), Row::Info { .. }));
        assert!(inventory_devices(&[]).next().is_none());
    }

    fn order_fixture_scope() -> OrderScope {
        OrderScope { owner: DevicePreferenceScope { owner: 17, epoch: 2 },
            page: 5, since: 0, advanced: true, steam: true, wake: 1,
            viewport: egui::ViewportId::ROOT, context: 22 }
    }
    fn order_fixture_state() -> SlotState {
        SlotState { mgr: ControllerSlotManager::default(), order_view: None }
    }
    fn order_fixture_roster(st: &mut SlotState, pads: &[DetectedController], generation: u32) -> Option<OrderRoster> {
        let slots = st.mgr.reconcile(&detected_to_discovered(pads)).slots;
        OrderRoster::capture_with(pads, &slots, |id| Some(if id == "pad-a" { generation } else { 9 }), |_| None)
    }
    fn order_fixture_ticket(st: &SlotState, view: &OrderView) -> ReorderTicket {
        let mut tickets = capture_order_options(st, view, 0);
        tickets[1].take().unwrap()
    }

    #[test]
    fn ui_w13_stale_reorder_menu_never_moves_the_other_identically_named_pad() {
        let pads = [pad("pad-a"), pad("pad-b")];
        let mut st = order_fixture_state();
        let roster = order_fixture_roster(&mut st, &pads, 7).unwrap();
        assert_eq!(roster.slots.len(), 2);
        let scope = order_fixture_scope();
        let first = observe_order_view(&mut st, scope, roster.clone(), 1, true, || Some(11)).unwrap();
        assert!(!first.ready());
        let shown = observe_order_view(&mut st, scope, roster.clone(), 2, false, || Some(12)).unwrap();
        let ticket = order_fixture_ticket(&st, &shown);
        assert!(order_fixture_roster(&mut st, &pads[..1], 7).is_none());
        let remaining = st.mgr.slots().to_vec();
        assert!(confirm_presented_order(&mut st, &shown, Some(scope), 2, None, ticket).is_none());
        assert_eq!(st.mgr.slots(), remaining);
        // QAM: use confirmed player positions, not compact roster order (single P3 is possible).
        let mut pair = pads.clone();
        pair[0].slot=Some(0); pair[1].slot=Some(1);
        let seen = |p:&[DetectedController],g:u32| QamPadSnapshot::capture(p,Vec::new(),|_| Some(g), |_|None);
        let two=seen(&pair,7).unwrap();
        let swapped=two.plan(&two,0,1).unwrap();
        assert_eq!(swapped,vec![two.roster.slots[1].physical_key.clone(),two.roster.slots[0].physical_key.clone()]);
        let snapshot = |pads:&[DetectedController], preference:Vec<PhysicalDeviceKey>, gen_:u32|
            QamPadSnapshot::capture(pads, preference, |_|Some(gen_), |_|None).unwrap();
        // Persisted ranking alone is not evidence of actual player slots.
        assert_eq!(LocalQamPadOrder::readback(&two,&snapshot(&pair,swapped.clone(),7),0,1),Some(false));
        let mut reported = pair.clone();
        reported[0].slot=Some(1); reported[1].slot=Some(0);
        assert_eq!(LocalQamPadOrder::readback(&two,&snapshot(&reported,swapped.clone(),7),0,1),Some(true));
        assert_eq!(LocalQamPadOrder::readback(&two,&snapshot(&reported,swapped,8),0,1),None);
        let mut single=vec![pair[1].clone()];
        single[0].slot=Some(2);
        let p3=seen(&single,7).unwrap();
        assert_eq!(p3.options().iter().map(|(a,b,_)| (*a,*b)).collect::<Vec<_>>(),[(2,0)]);
        assert_eq!(p3.plan(&p3,2,0),Some(vec![p3.roster.slots[0].physical_key.clone()]));
        single[0].slot=Some(0); let p1=seen(&single,7).unwrap();
        assert!(p1.options().is_empty() && p1.plan(&p1,0,0).is_none());
        assert_eq!(LocalQamPadOrder::readback(&p3,
            &snapshot(&single,p3.plan(&p3,2,0).unwrap(),7),2,0),Some(true));
        assert!(two.plan(&seen(&pair,8).unwrap(),0,1).is_none()); // same id, later generation
        crate::bigpicture::quick_access::replay_qam_pad_visit(two.clone(),seen(&pair,8).unwrap());
        pair[1].id="replacement".into();
        assert!(two.plan(&seen(&pair,7).unwrap(),0,1).is_none()); // same name/slot, different pad
        single[0].slot=None; assert!(seen(&single,7).is_none());
        pair[1].slot=Some(0); assert!(seen(&pair,7).is_none()); // ambiguous reporting
    }

    #[test]
    fn w52_order_presented_ticket_rejects_aba_reconnect_scope_and_old_pointer() {
        let pads = [pad("pad-a"), pad("pad-b")];
        let mut st = order_fixture_state();
        let scope = order_fixture_scope();
        let roster = order_fixture_roster(&mut st, &pads, 7).unwrap();
        let first = observe_order_view(&mut st, scope, roster.clone(), 10, false, || Some(20)).unwrap();
        let early = order_fixture_ticket(&st, &first);
        assert!(confirm_presented_order(&mut st, &first, Some(scope), 10, Some(&roster), early).is_none());
        let quiet = observe_order_view(&mut st, scope, roster.clone(), 11, true, || Some(21)).unwrap();
        assert!(!quiet.ready());
        let old = observe_order_view(&mut st, scope, roster.clone(), 12, false, || Some(22)).unwrap();
        assert!(old.ready());
        let stale = order_fixture_ticket(&st, &old);
        let stale_owner = order_fixture_ticket(&st, &old);
        let mut other = scope; other.owner.epoch += 1;
        assert!(confirm_presented_order(&mut st, &old, Some(other), 12, Some(&roster), stale_owner).is_none());
        let late = order_fixture_ticket(&st, &old);
        assert!(confirm_presented_order(&mut st, &old, Some(scope), 13, Some(&roster), late).is_none());
        let swapped = [pads[1].clone(), pads[0].clone()];
        let _ = order_fixture_roster(&mut st, &swapped, 7).unwrap();
        let again = order_fixture_roster(&mut st, &pads, 7).unwrap();
        assert_eq!(again.slots, roster.slots);
        assert!(confirm_presented_order(&mut st, &old, Some(scope), 12, Some(&again), stale).is_none());
        // Even if source and persistent order look identical, a new reader generation invalidates the UI.
        let reconnect = order_fixture_roster(&mut st, &pads, 8).unwrap();
        assert_eq!(reconnect.slots, roster.slots);
        assert!(reconnect.sources != roster.sources);
        let late = order_fixture_ticket(&st, &old);
        assert!(confirm_presented_order(&mut st, &old, Some(scope), 12, Some(&reconnect), late).is_none());
        let remount = observe_order_view(&mut st, scope, reconnect.clone(), 13, true, || Some(23)).unwrap();
        assert_ne!(old.row_key(0), remount.row_key(0));
        let old_options = controller_order_row_with(&old, 0, vec![], &old.roster.slots[0]);
        let new_options = controller_order_row_with(&remount, 0, vec![], &remount.roster.slots[0]);
        let Row::Choice { step: old_menu, .. } = old_options else { panic!("old row") };
        let Row::Choice { step: new_menu, .. } = new_options else { panic!("new row") };
        assert_ne!(old_menu.menu, new_menu.menu); // actual ListedChoiceOrigin options comparator
        assert!(!remount.ready());
        let fresh = observe_order_view(&mut st, scope, reconnect.clone(), 14, false, || Some(24)).unwrap();
        let ticket = order_fixture_ticket(&st, &fresh);
        let replay = order_fixture_ticket(&st, &fresh);
        let order = confirm_presented_order(&mut st, &fresh, Some(scope), 14, Some(&reconnect), ticket).unwrap();
        assert_eq!(order[0], reconnect.slots[1].physical_key);
        assert!(confirm_presented_order(&mut st, &fresh, Some(scope), 14, Some(&reconnect), replay).is_none());
        let moved = order_fixture_roster(&mut st, &pads, 8).unwrap();
        let restored = observe_order_view(&mut st, scope, moved, 15, true, || Some(25)).unwrap();
        let old_id = Id::unique(("bp-set-row", super::super::CONTROLLER, fresh.row_key(0)));
        assert_eq!(restored.focus_remap(&fresh, old_id), Some(restored.row_key(1)));
        assert!(!restored.ready());
        // Explicit layer retirement (same owner and exact roster) must still reject.
        let entered = observe_order_view(&mut st, scope, restored.roster.clone(), 16, false, || Some(26)).unwrap();
        let exit_ticket = order_fixture_ticket(&st, &entered);
        st.mgr.invalidate_reorder_confirmations(); st.order_view = None;
        assert!(confirm_presented_order(&mut st, &entered, Some(scope), 16, Some(&entered.roster), exit_ticket).is_none());
        assert_eq!(st.mgr.preferred_order(), order);
        assert!(OrderRoster::capture_with(&pads, st.mgr.slots(), |_| None, |_| None).is_none());
    }

    #[test]
    fn w52_order_replaced_listed_menu_cannot_refresh_old_option_callback() {
        use super::super::dropdowns::{ListedChoiceOrigin, ListedDropdown};
        let pads = [pad("pad-a"), pad("pad-b")];
        let mut st = order_fixture_state();
        let roster = order_fixture_roster(&mut st, &pads, 7).unwrap();
        let scope = order_fixture_scope();
        let old = observe_order_view(&mut st, scope, roster, 1, true, || Some(31)).unwrap();
        let old_row = controller_order_row_with(&old, 0, capture_order_options(&st, &old, 0), &old.roster.slots[0]);
        let Row::Choice { key, label, value, step, .. } = old_row else { panic!("actual order row"); };
        let origin = ListedChoiceOrigin { section: super::super::CONTROLLER,
            row: Id::unique(("bp-set-row", super::super::CONTROLLER, key)), title: label,
            value, options: step.menu.clone().unwrap() };
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut dropdown = ListedDropdown::default();
        let mut opening = Some((origin.clone(), step));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            if let Some((origin, step)) = opening.take() {
                dropdown.route_row(ui.ctx(), origin, step, true);
            }
            assert!(dropdown.is_open());
        });
        textures.finish(&mut out);
        let fresh_roster = order_fixture_roster(&mut st, &pads, 8).unwrap();
        let new = observe_order_view(&mut st, scope, fresh_roster, 2, true, || Some(32)).unwrap();
        let Row::Choice { key, label, value, step, .. } = controller_order_row_with(
            &new, 0, capture_order_options(&st, &new, 0), &new.roster.slots[0]) else { panic!("new row"); };
        let replacement = ListedChoiceOrigin { section: super::super::CONTROLLER,
            row: Id::unique(("bp-set-row", super::super::CONTROLLER, key)), title: label,
            value, options: step.menu.clone().unwrap() };
        assert_ne!(replacement, origin);
        let origin_id = origin.row;
        let mut opening = Some((replacement, step));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            if let Some((origin, step)) = opening.take() {
                dropdown.route_row(ui.ctx(), origin, step, false);
                assert!(dropdown.fresh.as_ref().is_none_or(|(frame, _)| *frame != ui.ctx().cumulative_frame_nr()));
                // The old menu's actual same-frame callback cannot be refreshed by
                // the replacement connection. Close using its original opener.
                assert_eq!(dropdown.close(ui.ctx()), Some((super::super::CONTROLLER, origin_id)));
            } else {
                assert!(dropdown.fresh.is_none());
            }
        });
        textures.finish(&mut out);
        assert!(dropdown.fresh.is_none());
        assert_eq!(st.mgr.slots(), new.roster.slots);
    }

    #[test]
    fn ui_w13_transport_changes_do_not_retarget_an_open_card() {
        let mut current = [pad("usb-id")];
        let address = ControllerInstance::current(&current, &current[0]).unwrap();
        current[0].connection = ConnectionKind::Wired;
        assert!(address.index(&current).is_none());
    }

    #[test]
    fn w52_controller_instance_never_retargets_reused_id_at_new_reader_generation() {
        let pads=[pad("synthetic-reused")];
        let mut old=ControllerInstance::current_with(&pads,&pads[0],|_|Some(15)).unwrap();
        assert_eq!(old.index_with(&pads,|_|Some(15)),Some(0));
        assert_eq!(old.observe_with(&pads,|_|Some(16)),None);
        assert_eq!(old.index_with(&pads,|_|Some(15)),None);
        let next=ControllerInstance::current_with(&pads,&pads[0],|_|Some(16)).unwrap();
        assert_eq!(next.index_with(&pads,|_|Some(16)),Some(0));
        assert_eq!(next.index_with(&pads,|_|None),None);
        let unsupported=ControllerInstance::current_with(&pads,&pads[0],|_|None).unwrap();
        assert_eq!(unsupported.index_with(&pads,|_|None),Some(0));
        assert_eq!(unsupported.index_with(&pads,|_|Some(16)),None);
    }

    #[test]
    fn w42_controller_cards_match_live_transport_without_reusing_old_focus() {
        let mut current = [pad("reusable-reader-id")];
        current[0].name = "W".repeat(80);
        let mut address = ControllerInstance::current(&current, &current[0]).unwrap();
        let endpoint = DetailEndpoint::select(&current, &current[0]).unwrap();
        let wireless = address.row_key();
        assert_eq!(wireless, endpoint.card_key());
        let wireless_test=address.input_key();
        assert_eq!(wireless_test, endpoint.input_key());
        assert_eq!(wireless_test, controller_test_row_key(&current[0]));
        let [Row::Info { label, value }, _] = steam_device_summary(&current[0], &FamilyToggles::default())
            else { panic!("device summary changed") };
        assert_eq!(label.len(), 80);
        let expected_wireless = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            // Synthetic controller only has a generic bus report; the card
            // and details must agree on unknown origin without a live receipt.
            assert_eq!(detail_connection_label(&current[0]), super::super::controller::inventory_transport_label(&current[0]));
            t!("Unknown")
        } else { t!("Wireless") };
        assert_eq!(value, format!("{} · 0%", expected_wireless));

        current[0].connection = ConnectionKind::Wired;
        current[0].battery_percent = None;
        assert!(address.observe(&current).is_none());
        assert!(endpoint.resolve(&current).is_none());
        let next = ControllerInstance::current(&current, &current[0]).unwrap();
        assert_ne!(next.row_key(), wireless);
        assert_ne!(next.input_key(), wireless_test);
        assert_eq!(next.input_key(), controller_test_row_key(&current[0]));
        assert_eq!(next.row_key(), DetailEndpoint::select(&current, &current[0]).unwrap().card_key());
        let [Row::Info { value, .. }, _] = steam_device_summary(&current[0], &FamilyToggles::default())
            else { panic!("device summary changed") };
        let expected_wired = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            assert_eq!(detail_connection_label(&current[0]), super::super::controller::inventory_transport_label(&current[0]));
            t!("Unknown")
        } else { t!("Wired") };
        assert_eq!(value, expected_wired);

        // Re-pair starts a separate native reader even when the model and
        // displayed name are identical. It cannot resurrect the old view.
        current[0].connection = ConnectionKind::Wireless;
        current[0].id = "new-native-generation".into();
        let repaired = ControllerInstance::current(&current, &current[0]).unwrap();
        assert_ne!(repaired.row_key(), wireless);
        assert!(address.index(&current).is_none());
        current[0].id = "reusable-reader-id".into();
        assert!(address.index(&current).is_none(), "observed loss is sticky");
    }

    #[test]
    fn shortcuts_follow_launcher_confirm_mapping() {
        let ctx = Context::default();
        let id = Id::unique(("bp-controller-detail", "ctrl-shortcuts"));
        ctx.data_mut(|d| d.insert_temp(id, 1usize));
        let swapped = if cfg!(all(target_os = "linux", target_arch = "aarch64")) { "Guide + A / B" } else { "Guide + B" };
        for (swap, expected) in [(false, "Guide + A"), (true, swapped)] {
            let Row::Choice { value, .. } = shortcuts(&ctx, swap) else { panic!() };
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn partial_device_data_keeps_safe_labels_and_distinct_keys() {
        let ctx = Context::default();
        let cfg = FamilyToggles::default();
        let mut first = pad("");
        first.name = "  \n\t ".into();
        first.backend = "";
        first.battery_percent = Some(42);
        let mut second = pad("   ");
        second.name = "\r".into();
        second.family = ControllerFamily::Generic;
        second.backend = "";
        second.battery_percent = None;
        let partial = [first, second];
        let Row::Choice { key: k1, label: l1, note: n1, .. } = device(&ctx, 0, &partial, &cfg) else { panic!() };
        let Row::Choice { key: k2, label: l2, note: n2, .. } = device(&ctx, 1, &partial, &cfg) else { panic!() };
        assert_ne!(k1, k2);
        assert_eq!(l1, "#1 · Xbox");
        assert_eq!(n1, "42%");
        assert_eq!(l2, format!("#2 · {}", t!("Generic")));
        assert_eq!(n2, t!("Unknown"));
        let mut sysfs = pad("s");
        sysfs.backend = "sysfs";
        sysfs.battery_percent = Some(80);
        let Row::Choice { note: sysfs_note, .. } = device(&ctx, 0, &[sysfs], &cfg) else { panic!() };
        assert_eq!(sysfs_note, t!("Input unavailable"));
        let mut spaced = pad("m");
        spaced.name = "  Xbox\n\tPad  ".into();
        let Row::Choice { label: spaced_label, .. } = device(&ctx, 0, &[spaced], &cfg) else { panic!() };
        assert_eq!(spaced_label, "#1 · Xbox Pad");
    }

    #[test]
    fn ambiguous_devices_never_share_detail_focus_or_test_targets() {
        let ctx = Context::default();
        let cfg = FamilyToggles::default();
        let mut shadow = pad("ok");
        shadow.backend = "sysfs";
        let pads = [pad("dup"), pad("dup"), pad("dup-0"), pad(" "), pad("slot-3"), shadow, pad("ok")];
        let mut keys = std::collections::HashSet::new();
        for (i, item) in pads.iter().enumerate() {
            let Row::Choice { key, .. } = device(&ctx, i, &pads, &cfg) else { panic!() };
            assert!(keys.insert(key));
            assert_eq!(addressable(&pads, item), matches!(i, 2 | 4 | 6));
        }
    }

    #[test]
    fn step_page_advances_from_latest_index_and_ignores_bound_noops() {
        let ctx = Context::default();
        let id = Id::unique(("bp-controller-detail", "ctrl-detail-a"));
        let cur = current_page(&ctx, id, 3);
        assert!(!store_page(&ctx, id, cur, step_index(3, cur, -1, false)));
        let cur = current_page(&ctx, id, 3);
        assert!(store_page(&ctx, id, cur, step_index(3, cur, 1, false)));
        let cur = current_page(&ctx, id, 3);
        assert!(store_page(&ctx, id, cur, step_index(3, cur, 1, false)));
        assert_eq!(current_page(&ctx, id, 3), 2);
        assert!(!store_page(&ctx, id, 2, step_index(3, 2, 1, false)));
        assert!(store_page(&ctx, id, 2, step_index(3, 2, -1, false)));
        assert_eq!(current_page(&ctx, id, 3), 1);
        assert_eq!(current_page(&ctx, id, 0), 0);
    }

    #[test]
    fn empty_device_list_and_out_of_bounds_index_never_panic() {
        let ctx = Context::default();
        let cfg = FamilyToggles::default();
        let empty: [DetectedController; 0] = [];
        let Row::Info { label, value } = device(&ctx, 0, &empty, &cfg) else { panic!() };
        assert_eq!(label, "#1");
        assert_eq!(value, t!("Input unavailable"));

        let one = [pad("only")];
        let Row::Info { label, value } = device(&ctx, 3, &one, &cfg) else { panic!() };
        assert_eq!(label, "#4");
        assert_eq!(value, t!("Input unavailable"));
    }

    #[test]
    fn out_of_range_battery_bidi_names_and_read_only_capabilities_are_sanitized() {
        let ctx = Context::default();
        let cfg = FamilyToggles::default();

        let mut xb360 = pad("  xb-1  ");
        xb360.name = format!("\u{202e}Odin\tPad {}", "X".repeat(120));
        xb360.vendor_id = 0x045e;
        xb360.product_id = 0x028e;
        xb360.battery_percent = Some(150);
        xb360.has_rumble = true;
        xb360.has_gyro = false;

        let Row::Choice { key, label, note, .. } = device(&ctx, 0, &[xb360.clone()], &cfg) else { panic!() };
        assert_eq!(key, "ctrl-detail-xb-1");
        assert!(!label.contains('\u{202e}'));
        assert!(controller_label(&xb360).chars().count() <= 80);
        assert_eq!(note, "SDL3");

        let id = Id::unique(("bp-controller-detail", &key));
        ctx.data_mut(|d| d.insert_temp(id, 2usize));
        let Row::Choice { value: cap_val, note: cap_note, .. } = device(&ctx, 0, &[xb360], &cfg) else { panic!() };
        assert_eq!(cap_val, t!("Rumble"));
        assert_eq!(cap_note, format!("045E:028E · {}", t!("No gyro (Xbox 360 profile)")));

        let mut gyro_pad = pad("ds-1");
        gyro_pad.vendor_id = 0x054c;
        gyro_pad.product_id = 0x0ce6;
        gyro_pad.has_gyro = true;
        gyro_pad.has_rumble = true;
        let gyro_id = Id::unique(("bp-controller-detail", "ctrl-detail-ds-1"));
        ctx.data_mut(|d| d.insert_temp(gyro_id, 2usize));
        let Row::Choice { value: g_val, note: g_note, .. } = device(&ctx, 0, &[gyro_pad], &cfg) else { panic!() };
        assert_eq!(g_val, format!("{} · {}", t!("Gyro"), t!("Rumble")));
        assert_eq!(g_note, format!("054C:0CE6 · {}", t!("Motion sensor reported")));

        let mut upper_sysfs = pad("s1");
        upper_sysfs.backend = " SYSFS ";
        assert!(!addressable(&[upper_sysfs.clone()], &upper_sysfs));
        assert_eq!(safe_transport(&upper_sysfs), t!("Input unavailable"));
    }

    #[test]
    fn m44v_detail_pulse_retries_unknown_and_recovers_explicit_denial() {
        let mut p = pad("sdl-proof#hw=756e69713a414243313233");
        p.vendor_id = 0x054c; p.product_id = 0x0ce6; p.has_rumble = true;
        let pads = std::slice::from_ref(&p);
        let scope = Some(DevicePreferenceScope { owner: 7, epoch: 11 });
        let mut memory = DevicePreferenceMemory::default();
        let mut reads = 0;
        let mut queued = 0;
        let key = hardware_token(&p).unwrap();
        let target = DevicePreferenceTarget::Durable(key.clone());
        let read = |m: &DevicePreferenceMemory| m.pulse_row_with(scope, &p, pads, |_| Some(3), |_| true);
        // Keep a genuine old button, then leave the view's account scope.
        memory.reconcile_with(scope, pads, |_| Some(3), |_| Ok(DurablePreferences::new()));
        let old = read(&memory).expect("known empty table permits the default");
        memory.reconcile_with(None, pads, |_| Some(3), |_| panic!("no owner I/O"));
        memory.reconcile_with(scope, pads, |_| Some(3), |_| {
            reads += 1;
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(memory.preference(&target), None);
        assert!(read(&memory).is_none(), "unknown must render no actionable pulse");
        assert!(!old.request_if_current(read(&memory), || { queued += 1; true }));
        memory.reconcile_with(scope, pads, |_| Some(3), |owner| {
            reads += 1;
            assert_eq!(owner, 7);
            Ok([(key, DevicePreference { alias: "Synthetic off".into(), allow_identify: false })].into())
        });
        assert_eq!(reads, 2);
        assert!(!memory.preference(&target).unwrap().allow_identify);
        assert!(read(&memory).is_none());
        assert!(!old.request_if_current(read(&memory), || { queued += 1; true }));
        memory.reconcile_with(scope, pads, |_| Some(3), |_| panic!("do not re-read a known table"));
        assert_eq!(queued, 0);
    }

    #[test]
    fn m44v_detail_pulse_counts_only_current_painted_and_permitted_endpoint() {
        let mut p = pad("sdl-proof#hw=756e69713a414243313233");
        p.vendor_id = 0x054c; p.product_id = 0x0ce6; p.has_rumble = true;
        let pads = std::slice::from_ref(&p);
        let scope = Some(DevicePreferenceScope { owner: 8, epoch: 3 });
        let mut memory = DevicePreferenceMemory::default();
        let key = hardware_token(&p).unwrap();
        memory.reconcile_with(scope, pads, |_| Some(5), |_| {
            Ok([(key, DevicePreference { alias: "Explicit true".into(), allow_identify: true })].into())
        });
        // This is the same row producer and admission method as the Details action.
        // Replace only the diagnostic policy provider and queue; never touch a controller.
        let read = |global, device| memory.pulse_row_with(scope, &p, pads, |_| Some(5),
            |pad| pad.has_rumble && global && device);
        let shown = read(true, true).unwrap();
        let mut queued = 0;
        assert!(shown.request_if_current(read(true, true), || { queued += 1; true }));
        for (global, device) in [(false,true), (true,false), (false,false)] {
            assert!(read(global, device).is_none());
            assert!(!shown.request_if_current(read(global, device), || { queued += 1; true }));
        }
        for missing in [&[][..], &[p.clone(),p.clone()][..]] {
            let unavailable = memory.pulse_row_with(scope, &p, missing, |_| Some(5), |_| true);
            assert!(!shown.request_if_current(unavailable, || { queued += 1; true }));
        }
        assert_eq!(queued, 1);
    }

    #[test]
    fn m44v_detail_pulse_rejects_stale_reader_account_and_recovered_visit() {
        let mut p = pad("sdl-proof#hw=756e69713a414243313233");
        p.vendor_id = 0x054c; p.product_id = 0x0ce6; p.has_rumble = true;
        let pads = std::slice::from_ref(&p);
        let scope = DevicePreferenceScope { owner: 7, epoch: 1 };
        let mut memory = DevicePreferenceMemory::default();
        let read = |m: &DevicePreferenceMemory, who, g| m.pulse_row_with(who, &p, pads, |_| Some(g), |_| true);
        memory.reconcile_with(Some(scope), pads, |_| Some(1), |_| Ok(DurablePreferences::new()));
        let shown = read(&memory, Some(scope), 1).unwrap();
        let target = DevicePreferenceTarget::Durable(hardware_token(&p).unwrap());
        let mut queued = 0;
        // Same durable serial and display key but a different live reader.
        let replacement = read(&memory, Some(scope), 2);
        assert!(replacement.is_some());
        assert!(!shown.request_if_current(replacement, || { queued += 1; true }));
        assert!(read(&memory, None, 1).is_none());
        assert!(read(&memory, Some(DevicePreferenceScope { epoch: 2, ..scope }), 1).is_none());
        // Toggle off and back on: even a valid current action cannot revive the old click.
        memory.apply(scope, &target, DevicePreference { alias: String::new(), allow_identify: false }, |_,_| Ok(())).unwrap();
        assert!(read(&memory, Some(scope), 1).is_none());
        memory.apply(scope, &target, DevicePreference::default(), |_,_| Ok(())).unwrap();
        assert!(!shown.request_if_current(read(&memory, Some(scope), 1), || { queued += 1; true }));
        let before_return = read(&memory, Some(scope), 1).unwrap();
        memory.reconcile_with(None, pads, |_| Some(1), |_| panic!("no owner I/O"));
        memory.reconcile_with(Some(scope), pads, |_| Some(1), |_| Err(std::io::ErrorKind::PermissionDenied.into()));
        memory.reconcile_with(Some(scope), pads, |_| Some(1), |_| Ok(DurablePreferences::new()));
        assert!(read(&memory, Some(scope), 1).is_some(), "known empty after recovery");
        assert!(!before_return.request_if_current(read(&memory, Some(scope), 1), || { queued += 1; true }));
        assert_eq!(queued, 0);
    }

    #[test]
    fn w26_device_preferences_do_not_merge_twins_or_reusable_topology() {
        let mut a = pad("sdl-1-2#hw=756e69713a414243313233"); // uniq:ABC123
        a.vendor_id = 0x054c; a.product_id = 0x0ce6;
        let mut b = a.clone();
        b.id = "sdl-2-3#hw=756e69713a444546343536".into(); // uniq:DEF456
        let list = [a.clone(), b.clone()];
        let a_key = preference_target(&a, &list).unwrap();
        let b_key = preference_target(&b, &list).unwrap();
        assert!(matches!(&a_key, DevicePreferenceTarget::Durable(_)));
        assert_ne!(a_key, b_key);
        let mut same_token = b.clone(); same_token.id = "sdl-3-4#hw=756e69713a414243313233".into();
        assert!(matches!(preference_target(&a, &[a.clone(), same_token.clone()]), Some(DevicePreferenceTarget::Connection(_))));
        let mut memory = DevicePreferenceMemory::default();
        let scope = DevicePreferenceScope { owner: 7, epoch: 1 };
        memory.reconcile(Some(scope), &[a.clone(), same_token], |_| Ok(Default::default()));
        memory.reconcile(Some(scope), std::slice::from_ref(&a), |_| unreachable!());
        assert!(matches!(memory.target(&a, std::slice::from_ref(&a)), Some(DevicePreferenceTarget::Connection(_))));
        let mut topology = b.clone(); topology.id = "sdl-4-5#hw=706879733a7573622d313233".into(); // phys:usb-123
        assert!(matches!(preference_target(&topology, std::slice::from_ref(&topology)), Some(DevicePreferenceTarget::Connection(_))));
        let mut reconnected = a.clone(); reconnected.id = "sdl-8-6#hw=756e69713a414243313233".into();
        assert_eq!(preference_target(&reconnected, std::slice::from_ref(&reconnected)), Some(a_key));
    }

    #[test]
    fn w26_device_preference_atomic_roundtrip_reads_back_and_refuses_stale_overwrite() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("synthetic-preferences.json");
        let before = DurablePreferences::new();
        let mut after = before.clone();
        after.insert("054c:0ce6:756e69713a414243313233".into(),
            DevicePreference { alias: "Synthetic left".into(), allow_identify: false });
        persist_device_preferences(&path, &before, &after).unwrap();
        assert_eq!(load_device_preferences(&path).unwrap(), after);
        assert!(persist_device_preferences(&path, &before, &before).is_err());
        assert_eq!(load_device_preferences(&path).unwrap(), after);
        persist_device_preferences(&path, &after, &before).unwrap();
        assert!(load_device_preferences(&path).unwrap().is_empty());
    }

    #[test]
    fn w26_device_preferences_isolate_accounts_and_only_publish_after_verified_save() {
        let mut a = pad("sdl-1-2#hw=756e69713a414243313233");
        a.vendor_id = 0x054c; a.product_id = 0x0ce6;
        let mut b = a.clone(); b.id = "sdl-2-3#hw=756e69713a444546343536".into();
        let mut unkeyed = a.clone(); unkeyed.id = "sdl-4-5".into();
        let list = [a.clone(), b.clone(), unkeyed.clone()];
        let a_key = preference_target(&a, &list).unwrap();
        let b_key = preference_target(&b, &list).unwrap();
        let connection = preference_target(&unkeyed, &list).unwrap();
        let owner = DevicePreferenceScope { owner: 7, epoch: 1 };
        let mut memory = DevicePreferenceMemory::default();
        memory.reconcile(Some(owner), &list, |_| Ok(Default::default()));
        let custom = DevicePreference { alias: "Left pad".into(), allow_identify: false };
        assert!(memory.apply(owner, &a_key, custom.clone(), |_, _| Err(std::io::Error::other("read-only"))).is_err());
        assert_eq!(memory.preference(&a_key).expect("known account table"), DevicePreference::default());
        memory.apply(owner, &a_key, custom.clone(), |_, next| { assert_eq!(next.len(), 1); Ok(()) }).unwrap();
        assert_eq!(memory.preference(&a_key).expect("known account table"), custom);
        assert_eq!(memory.preference(&b_key).expect("known account table"), DevicePreference::default());
        memory.apply(owner, &connection, custom.clone(), |_, _| panic!("ephemeral must not persist")).unwrap();
        memory.reconcile(Some(owner), &[a.clone(), b.clone()], |_| unreachable!());
        assert_eq!(memory.preference(&connection).expect("known account table"), DevicePreference::default());
        let next_owner = DevicePreferenceScope { owner: 8, epoch: 2 };
        memory.reconcile(Some(next_owner), &list, |owner| { assert_eq!(owner, 8); Ok(Default::default()) });
        assert_eq!(memory.preference(&a_key).expect("known account table"), DevicePreference::default());
        assert!(memory.apply(owner, &a_key, custom, |_, _| panic!("stale owner")).is_err());
    }

    #[test]
    fn m42h_connection_preferences_follow_reader_generation_not_reused_row() {
        let mut a = pad("m42h-reused");
        a.has_rumble = true;
        let mut b = a.clone();
        b.id = "m42h-twin".into();
        let shown = [a.clone(), b.clone()];
        let owner = DevicePreferenceScope { owner: 7, epoch: 1 };
        let reader = |id: &str| Some(if id == "m42h-reused" { 10 } else { 20 });
        let mut memory = DevicePreferenceMemory::default();
        memory.reconcile_with(Some(owner), &shown, reader, |_| Ok(Default::default()));
        let a_endpoint = DetailEndpoint::select_with(&shown, &a, reader).unwrap();
        let a_before = DevicePreferenceTarget::Connection(a_endpoint.clone());
        let b_key = DevicePreferenceTarget::Connection(DetailEndpoint::select_with(&shown, &b, reader).unwrap());
        let old_a = DevicePreference { alias: "First connection".into(), allow_identify: false };
        let old_b = DevicePreference { alias: "Twin stays".into(), allow_identify: false };
        let ephemeral = |_: &DurablePreferences, _: &DurablePreferences| panic!("transient preference must not persist");
        memory.apply(owner, &a_before, old_a.clone(), ephemeral).unwrap();
        memory.apply(owner, &b_key, old_b.clone(), ephemeral).unwrap();
        let reordered = [b.clone(), a.clone()];
        memory.reconcile_with(Some(owner), &reordered, reader, |_| unreachable!());
        assert_eq!(memory.preference(&a_before).expect("known account table"), old_a);
        assert_eq!(memory.preference(&b_key).expect("known account table"), old_b);

        // No empty snapshot between reports; only the captured reader changes.
        let replacement = |id: &str| Some(if id == "m42h-reused" { 11 } else { 20 });
        let next_endpoint = DetailEndpoint::select_with(&reordered, &a, replacement).unwrap();
        assert_eq!(a_endpoint.card_key(), next_endpoint.card_key(), "keep the focus key stable");
        let a_now = DevicePreferenceTarget::Connection(next_endpoint);
        memory.reconcile_with(Some(owner), &reordered, replacement, |_| unreachable!());
        assert_eq!(memory.preference(&a_now).expect("known account table"), DevicePreference::default());
        assert_eq!(memory.preference(&a_before).expect("known account table"), DevicePreference::default());
        assert_eq!(memory.preference(&b_key).expect("known account table"), old_b);
        let new_a = DevicePreference { alias: "Replacement edit".into(), allow_identify: false };
        memory.apply(owner, &a_now, new_a.clone(), ephemeral).unwrap();
        assert_eq!(memory.preference(&a_now).expect("known account table"), new_a);

        // A gap retires transient state, including an observed loss of the
        // reader while its inventory descriptor is still present.
        memory.reconcile_with(Some(owner), &reordered, |id| (id == b.id).then_some(20), |_| unreachable!());
        memory.reconcile_with(Some(owner), &reordered, replacement, |_| unreachable!());
        assert_eq!(memory.preference(&a_now).expect("known account table"), DevicePreference::default());
        assert_eq!(memory.preference(&b_key).expect("known account table"), old_b);
        memory.reconcile_with(Some(owner), &[], |_| unreachable!(), |_| unreachable!());
        memory.reconcile_with(Some(owner), &reordered, replacement, |_| unreachable!());
        assert_eq!(memory.preference(&b_key).expect("known account table"), DevicePreference::default());
    }

    #[test]
    fn m42h_current_controller_after_empty_roster_does_not_revive_old_calibration_owner() {
        let old_pad = pad("m42h-old");
        let old_roster = [old_pad.clone()];
        let mut old = ControllerInstance::current_with(&old_roster, &old_pad, |_| Some(30)).unwrap();
        assert_eq!(old.observe_with(&old_roster, |_| Some(30)), Some(0));
        assert_eq!(old.observe_with(&[], |_| unreachable!()), None);

        let mut new_pad = old_pad.clone();
        new_pad.id = "m42h-new".into();
        let new_roster = [new_pad.clone(), old_pad.clone()];
        assert_eq!(old.index_with(&new_roster, |_| Some(30)), None);
        let current = ControllerInstance::current_with(&new_roster, &new_pad, |_| Some(31)).unwrap();
        assert_ne!(old.input_key(), current.input_key());
        assert_eq!(current.index_with(&new_roster, |_| Some(31)), Some(0));
        let reordered = [old_pad, new_pad];
        assert_eq!(current.index_with(&reordered, |_| Some(31)), Some(1));
    }

    #[test]
    fn detail_connection_revalidates_after_reorder_and_fails_closed_on_replacement() {
        let mut selected = pad("sdl-11");
        selected.name = "Same model".into();
        selected.vendor_id = 0x054c;
        selected.product_id = 0x0ce6;
        selected.has_rumble = true;
        selected.slot = Some(0);
        let mut second = selected.clone();
        second.id = "sdl-12".into();
        second.slot = Some(1);
        let endpoint = DetailEndpoint::select(&[selected.clone(), second.clone()], &selected).unwrap();
        assert_ne!(endpoint.card_key(), DetailEndpoint::select(&[second.clone()], &second).unwrap().card_key());
        selected.slot = Some(1);
        second.slot = Some(0);
        let reordered = [second.clone(), selected.clone()];
        assert_eq!(endpoint.resolve(&reordered).unwrap().slot, Some(1));
        assert!(endpoint.resolve(&[second]).is_none());
        let mut duplicate = selected.clone();
        duplicate.id.push(' ');
        assert!(DetailEndpoint::select(&[selected.clone(), duplicate.clone()], &selected).is_none());
        assert!(endpoint.resolve(&[selected.clone(), duplicate]).is_none());
        let mut changed = selected.clone();
        changed.has_rumble = false;
        assert!(endpoint.resolve(&[changed]).is_none());
        let mut reconnected = selected.clone();
        reconnected.id = "sdl-13".into();
        assert!(endpoint.resolve(&[reconnected]).is_none());
        selected.backend = "sysfs";
        assert!(endpoint.resolve(&[selected]).is_none());
        let mut index = pad("xinput-0");
        index.backend = "XInput";
        assert!(addressable(std::slice::from_ref(&index), &index));
        assert!(DetailEndpoint::select(std::slice::from_ref(&index), &index).is_none());
    }

    #[test]
    fn failed_paddle_save_is_visible_and_success_is_quiet() {
        assert!(paddle_save_notice(Ok(())).is_none());
        let denied = Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(matches!(paddle_save_notice(denied), Some(extensions::Action::Toast(t)) if !t.is_empty()));
    }

    #[test]
    fn four_paddle_editors_are_reachable_without_writing_and_cycle_all_actions() {
        let ctx = Context::default();
        let entries = [("USB", ""), ("Gyro", "")];
        let Row::Choice { step, .. } = editable_details(&ctx, "ctrl-detail-test".into(), "Pad", &entries)
            else { panic!() };
        let options = step.menu.unwrap().entries;
        assert_eq!(options.len(), entries.len());
        // Known in-memory profile fixture; the render path must not initialize a
        // user's process-wide store as a side effect of constructing a row.
        let rows = paddle_rows_from_snapshot(Some(0), Some((PaddleMapping::default(), None)), [None; 4]);
        for (p, row) in Paddle::ALL.into_iter().zip(rows) {
            let Row::Choice { key, label, step, .. } = row else { panic!() };
            assert_eq!(key, paddle_key(p));
            assert_eq!(label, paddle_label(p));
            let menu = step.menu.unwrap();
            assert!(menu.entries.iter().take(9).map(|(_, text)| text.as_str())
                .eq(PaddleAction::ALL.map(action_label)));
            assert_eq!(menu.entries.len(), PaddleAction::ALL.len());
        }
        for (i, current) in PaddleAction::ALL.into_iter().enumerate() {
            let next = next_paddle_action(current, 1);
            assert_eq!(next, PaddleAction::ALL[(i + 1) % PaddleAction::ALL.len()]);
            assert_eq!(next_paddle_action(next, -1), current);
        }
        assert!(matches!(stick_curve_row(true), Row::Choice { key, .. } if key == "ctrl-curve-left"));
    }

    #[test]
    fn ui_w23_paddle_rows_distinguish_global_override_and_runtime_sources() {
        use PaddleAction as A;
        crate::builtin::with_language(i18n::Lang::English, || {
            let global = PaddleMapping::new(A::A, A::B, A::X, A::Y);
            let override_map = PaddleMapping::new(A::B, A::Unbound, A::L3, A::Rb);
            let rows = paddle_rows_from_snapshot(Some(42), Some((global, Some(override_map))), [
                Some((A::Y.xinput_bit(), A::B.xinput_bit(), true, false)),
                Some((A::X.xinput_bit(), 0, true, false)),
                Some((0, 0, true, true)),
                Some((0, 0, false, false)),
            ]);
            for (p, row) in Paddle::ALL.into_iter().zip(rows) {
                let Row::Choice { key, label, value, note, step, .. } = row else { panic!() };
                assert_eq!(key, paddle_key(p));
                assert_eq!(label, paddle_label(p));
                assert_eq!(value, action_label(global.get(p)), "editor remains global");
                assert!(note.contains(&format!("#42 Game override: {}", action_label(override_map.get(p)))));
                assert!(note.contains("Editing global mapping"));
                assert!(note.contains("Cached mapping (not an input test)"));
                assert!(note.contains("Per-game legacy: Controller Layout > Back Paddles"));
                assert_eq!(step.menu.unwrap().entries.len(), A::ALL.len());
                match p {
                    Paddle::Paddle1 => assert!(note.contains("Legacy Y | Reorder B | OR B + Y")),
                    Paddle::Paddle2 => assert!(note.contains("Legacy X | Reorder Unbound | OR X")),
                    Paddle::Paddle3 => {
                        assert!(note.contains("R5 program owns this button"));
                        assert!(!note.contains("OR Unbound"));
                    }
                    Paddle::Paddle4 => assert!(note.contains("Extended buttons off")),
                }
            }
            assert_eq!(paddle_mask_label(0x1101), "A + LB + D-Pad Up");
            assert_eq!(paddle_mask_label(0x1000 | 0x1000), "A");
            assert_eq!(paddle_mask_label(0x0400), "0x0400");
            let Row::Choice { note, value, .. } = paddle_choice(Paddle::Paddle1,
                Some(99), Some((global, None)), None) else { panic!() };
            assert_eq!(value, "A");
            assert!(note.contains("#99 Game inherits global: A"));
            assert!(note.contains("Runtime mapping unavailable (configuration only)"));
            assert!(!note.contains("OR"));
            let Row::Choice { value, note, step, .. } = paddle_choice(Paddle::Paddle1,
                None, None, None) else { panic!() };
            assert_eq!(value, "Unknown");
            assert!(note.contains("temporarily unavailable"));
            assert!(step.menu.is_none(), "unknown config cannot be edited blindly");
        });
    }

    #[test]
    fn ui_w23_global_paddle_review_never_retargets_or_unbinds_game_source() {
        use PaddleAction as A;
        let mut cfg = PaddleConfig::default();
        cfg.global = PaddleMapping::new(A::A, A::B, A::X, A::Y);
        cfg.set_app_override(42, PaddleMapping::new(A::R3, A::L3, A::Rb, A::Lb)).unwrap();
        let pair = Some((cfg.global, cfg.per_game.get(&42).copied()));
        for p in Paddle::ALL {
            let old = cfg.global.get(p);
            let next = reviewed_paddle_change(cfg.clone(), p, ChoiceChange::Pick(0), 42, 42, old).unwrap();
            assert_eq!(next.global.get(p), A::Unbound);
            assert_eq!(next.per_game, cfg.per_game);
            for other in Paddle::ALL.into_iter().filter(|other| *other != p) {
                assert_eq!(next.global.get(other), cfg.global.get(other));
            }
            assert!(reviewed_paddle_change(cfg.clone(), p, ChoiceChange::Pick(0), 42, 9, old).is_none());
            assert!(reviewed_paddle_change(cfg.clone(), p, ChoiceChange::Pick(0), 42, 42, A::Unbound).is_none());
            assert!(reviewed_paddle_change(cfg.clone(), p, ChoiceChange::Pick(A::ALL.len()), 42, 42, old).is_none());
            let Row::Choice { key: old_key, step: old_step, .. } = paddle_choice(p, Some(42), pair, None)
                else { panic!() };
            let Row::Choice { key: new_key, step: new_step, .. } = paddle_choice(p, Some(9),
                Some((cfg.global, None)), None) else { panic!() };
            assert_eq!(old_key, new_key, "paddle focus identity is stable");
            assert_ne!(old_step.menu.unwrap().entries, new_step.menu.unwrap().entries,
                "same labels in a different game cannot satisfy the existing fresh menu origin guard");
        }
    }

    #[test]
    fn trigger_threshold_steps_keep_each_source_and_pair_order() {
        let mut profile = ControllerErgonomicsProfile::default();
        profile.left_trigger.soft_pull_threshold = 0.32;
        profile.left_trigger.full_pull_threshold = 0.55;
        profile.right_trigger.soft_pull_threshold = 0.85;
        profile.right_trigger.full_pull_threshold = 0.95;
        assert!(matches!(trigger_threshold_row_for(&profile, true, false),
            Row::Choice { value, at_start: false, at_end: false, .. } if value == "32.0%"));
        assert!(matches!(trigger_threshold_row_for(&profile, false, false),
            Row::Choice { value, .. } if value == "85.0%"));
        let right_before = profile.right_trigger;
        assert!(apply_trigger_threshold_step(&mut profile, true, false, 1));
        assert_eq!(profile.left_trigger.soft_pull_threshold, 0.35);
        assert_eq!(profile.left_trigger.full_pull_threshold, 0.55);
        assert_eq!(profile.right_trigger, right_before);
        profile.left_trigger.soft_pull_threshold = 0.55;
        assert!(!apply_trigger_threshold_step(&mut profile, true, false, 1));
        assert!(!apply_trigger_threshold_step(&mut profile, true, true, -1));
        assert!(apply_trigger_threshold_step(&mut profile, true, false, 2));
        assert_eq!(profile.left_trigger.soft_pull_threshold, 0.05);
        let left_before = profile.left_trigger;
        assert!(apply_trigger_threshold_step(&mut profile, false, true, -1));
        assert_eq!(profile.right_trigger.full_pull_threshold, 0.90);
        assert!(apply_trigger_threshold_step(&mut profile, false, true, -1));
        assert_eq!(profile.right_trigger.full_pull_threshold, 0.85);
        assert!(!apply_trigger_threshold_step(&mut profile, false, true, -1));
        assert_eq!(profile.left_trigger, left_before);
        let before = profile.clone();
        assert!(!apply_trigger_threshold_step(&mut profile, false, true, 0));
        assert_eq!(profile.left_trigger, before.left_trigger);
        assert_eq!(profile.right_trigger, before.right_trigger);
        let normalized = profile.clone().clamped();
        assert_eq!(profile.left_trigger, normalized.left_trigger);
        assert_eq!(profile.right_trigger, normalized.right_trigger);
    }

    #[test]
    fn m29ye_global_digital_trigger_mode_updates_only_confirmed_side() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ERGONOMICS_FILENAME);
        let mut live = ControllerErgonomicsProfile::default();
        live.left_trigger.soft_pull_threshold = 0.35;
        live.left_trigger.full_pull_threshold = 0.85;
        live.left_trigger.mode = TriggerResponseMode::HipFireExclusive;
        live.right_trigger.soft_pull_threshold = 0.45;
        live.right_trigger.full_pull_threshold = 0.95;
        live.right_trigger.hair_trigger_release_delta = 0.07;
        let before = live.clone();
        save_ergonomics_to_path(&path, &before).unwrap();

        for (left, expected_key, expected_selected) in [
            (true, "ctrl-trigger-mode-left", 2),
            (false, "ctrl-trigger-mode-right", 0),
        ] {
            let Row::Choice { key, note, value, step, .. } = trigger_mode_row_for(&live, left, 17, true)
                else { panic!("global mode must present a Choice row") };
            assert_eq!(key, expected_key);
            assert_eq!(note, t!("Global settings"));
            assert_eq!(value, trigger_mode_label(TriggerResponseMode::ALL[expected_selected]));
            let menu = step.menu.expect("explicit four-mode selection");
            assert_eq!(menu.selected, Some(expected_selected));
            assert_eq!(menu.entries.iter().map(|(_, label)| label.as_str()).collect::<Vec<_>>(),
                TriggerResponseMode::ALL.map(trigger_mode_label).to_vec());
            for (visit, advanced) in [(18, true), (17, false)] {
                let Row::Choice { step, .. } = trigger_mode_row_for(&live, left, visit, advanced)
                    else { panic!("replacement must still render") };
                assert_ne!(menu, step.menu.unwrap(), "a replacement cannot refresh an open choice");
            }
        }

        let shown = TriggerResponseMode::SimpleThreshold;
        for rejected in [ChoiceChange::Step(1), ChoiceChange::Pick(4), ChoiceChange::Pick(0)] {
            assert!(!save_confirmed_trigger_mode(&mut live, &path, false, shown, rejected).unwrap());
        }
        assert_eq!(live, before);
        assert_eq!(load_ergonomics_from_path(&path), before);

        let blocked = dir.path().join("not-a-directory");
        std::fs::write(&blocked, b"unchanged").unwrap();
        assert!(save_confirmed_trigger_mode(&mut live, &blocked.join(ERGONOMICS_FILENAME),
            false, shown, ChoiceChange::Pick(1)).is_err());
        assert_eq!(live, before);
        assert_eq!(std::fs::read(blocked).unwrap(), b"unchanged");

        assert!(save_confirmed_trigger_mode(&mut live, &path, false, shown, ChoiceChange::Pick(1)).unwrap());
        let mut expected = before;
        expected.right_trigger.mode = TriggerResponseMode::HairTrigger;
        assert_eq!(live, expected);
        assert_eq!(load_ergonomics_from_path(&path), expected);
        assert!(!save_confirmed_trigger_mode(&mut live, &path, false, shown, ChoiceChange::Pick(3)).unwrap());
        assert_eq!(load_ergonomics_from_path(&path), expected, "stale confirmation cannot overwrite readback");
    }

    #[test]
    fn haptics_curves_dual_stage_triggers_rumble_and_multi_pad_reorder_work() {
        // Ergonomics JSON roundtrip & clamping.
        let mut profile = ControllerErgonomicsProfile::default();
        profile.left_stick.curve = StickResponseCurve::Aggressive;
        profile.right_stick.curve = StickResponseCurve::ExtraWide;
        profile.left_trigger.soft_pull_threshold = 0.35;
        profile.left_trigger.full_pull_threshold = 0.85;
        profile.rumble.intensity_pct = 70;
        let json = profile.to_json().expect("ergonomics json");
        let parsed = ControllerErgonomicsProfile::from_json(&json).expect("parse ergonomics");
        assert_eq!(parsed.left_stick.curve, StickResponseCurve::Aggressive);
        assert_eq!(parsed.right_stick.curve, StickResponseCurve::ExtraWide);
        assert_eq!(parsed.rumble.intensity_pct, 70);

        // Stick curve, trigger threshold, and rumble rows are constructible.
        assert!(matches!(stick_curve_row(true), Row::Choice { key, .. } if key == "ctrl-curve-left"));
        assert!(matches!(stick_curve_row(false), Row::Choice { key, .. } if key == "ctrl-curve-right"));
        assert!(matches!(trigger_threshold_row_for(&profile, true, false), Row::Choice { key, .. } if key == "ctrl-trig-soft"));
        assert!(matches!(trigger_threshold_row_for(&profile, true, true), Row::Choice { key, .. } if key == "ctrl-trig-full"));
        assert!(matches!(trigger_threshold_row_for(&profile, false, false), Row::Choice { key, .. } if key == "ctrl-trig-right-soft"));
        assert!(matches!(trigger_threshold_row_for(&profile, false, true), Row::Choice { key, .. } if key == "ctrl-trig-right-full"));
        assert!(matches!(rumble_intensity_row(), Row::Choice { key, .. } if key == "ctrl-rumble-intensity"));

        // Multi-pad P1–P4 deterministic reorder with sysfs shadow ignored.
        let mut builtin = pad("odin-builtin");
        builtin.name = "AYN Odin 3".into();
        builtin.vendor_id = 0x28de;
        builtin.product_id = 0x1205;
        let mut bt = pad("bt-ds5");
        bt.name = "DualSense Wireless".into();
        bt.vendor_id = 0x054c;
        bt.product_id = 0x0ce6;
        let mut shadow = pad("bt-ds5");
        shadow.backend = "sysfs";
        let mut st = order_fixture_state();
        assert!(order_fixture_roster(&mut st, &[], 7).is_none());
        assert!(order_fixture_roster(&mut st, std::slice::from_ref(&bt), 7).is_none());
        let one_with_shadow = [bt.clone(), shadow.clone()];
        assert!(order_fixture_roster(&mut st, &one_with_shadow, 7).is_none());
        let pads = [bt, builtin, shadow];

        let roster = order_fixture_roster(&mut st, &pads, 7).unwrap();
        assert_eq!(roster.slots.len(), 2);
        let first_key = roster.slots[0].physical_key.clone();
        let second_key = roster.slots[1].physical_key.clone();
        let scope = order_fixture_scope();
        let _ = observe_order_view(&mut st, scope, roster.clone(), 1, true, || Some(11)).unwrap();
        let view = observe_order_view(&mut st, scope, roster.clone(), 2, false, || Some(12)).unwrap();
        let ticket = order_fixture_ticket(&st, &view);
        let order = confirm_presented_order(&mut st, &view, Some(scope), 2, Some(&roster), ticket).unwrap();
        let reordered = order_fixture_roster(&mut st, &pads, 7).unwrap();
        assert_eq!(reordered.slots[0].physical_key, second_key);
        assert_eq!(reordered.slots[1].physical_key, first_key);
        assert_eq!(order.first(), Some(&second_key));

        // Exercise the exact live-order receipt using a real, isolated write error.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"unchanged").unwrap();
        let mut actions = Vec::new();
        persist_controller_order_after_move(Some(order), |order| {
            assert_eq!(order.first(), Some(&second_key));
            std::fs::write(blocker.join("slots.json"), b"fixture")
        }, |a| actions.push(a));
        assert!(matches!(actions.as_slice(), [Action::Toast(message)]
            if message == t!("Settings applied for this session, but failed to save to disk.")));
        assert_eq!(st.mgr.preferred_order().first(), Some(&second_key));
        assert_eq!(std::fs::read(blocker).unwrap(), b"unchanged");
        persist_controller_order_after_move(None, |_| panic!("no move must not write"), |_| panic!("no move must be quiet"));
        let next = observe_order_view(&mut st, scope, reordered, 3, true, || Some(13)).unwrap();
        let Row::Choice { key, .. } = controller_order_row_with(&next, 0,
            capture_order_options(&st, &next, 0), &next.roster.slots[0]) else {
            panic!("reorder uses the live Choice row");
        };
        assert_eq!(next.first_key(), Some(key));
    }

    #[test]
    fn m54o_ergonomics_commit_only_after_exact_save_and_noop_never_reloads() {
        use std::cell::RefCell;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ERGONOMICS_FILENAME);
        let mut live = ControllerErgonomicsProfile::default();
        live.left_stick.curve = StickResponseCurve::Relaxed;
        live.right_trigger.soft_pull_threshold = 0.35;
        live.right_trigger.full_pull_threshold = 0.85;
        live.rumble = RumbleConfig { enabled:false,intensity_pct:70,ui_haptics:HapticUiStrength::Off };
        let before = live.clone();
        save_ergonomics_to_path(&path,&before).unwrap();
        let bytes=std::fs::read(&path).unwrap();
        let blocker=dir.path().join("not-a-directory");
        std::fs::write(&blocker,b"blocked").unwrap();
        let publications=RefCell::new(Vec::new());
        let change = |p:&mut ControllerErgonomicsProfile| {
            p.left_stick.curve=StickResponseCurve::Aggressive;
            assert!(apply_trigger_threshold_step(p,false,true,1));
            assert!(apply_global_rumble_step(&mut p.rumble,1));
        };
        assert!(save_and_publish_ergonomics_change(&mut live,change,
            |p|save_ergonomics_to_path(&blocker.join(ERGONOMICS_FILENAME),p),
            |p|publications.borrow_mut().push(p)).is_err());
        assert_eq!(live,before);
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        assert_eq!(std::fs::read(&blocker).unwrap(),b"blocked");
        assert!(publications.borrow().is_empty(),"failed save must never enqueue a runtime reload");
        assert!(!save_and_publish_ergonomics_change(&mut live,
            |p|{assert!(!apply_global_rumble_step(&mut p.rumble,0));},
            |_|panic!("no-op write"), |_|panic!("no-op reload")).unwrap());
        assert_eq!(live,before);
        assert!(save_and_publish_ergonomics_change(&mut live,change,
            |p|save_ergonomics_to_path(&path,p), |p|{
                assert_eq!(load_ergonomics_from_path(&path),p,"exact persisted candidate precedes publication");
                publications.borrow_mut().push(p);
            }).unwrap());
        let mut expected=before.clone(); change(&mut expected);
        assert_eq!(live,expected);
        assert_eq!(publications.borrow().as_slice(),[expected.clone()]);
        assert_eq!(load_ergonomics_from_path(&path),expected);

        // Off with a retained intensity is real persisted input. A no-op at
        // the maximum must not turn the motor gate on or reload the profile.
        live.rumble=RumbleConfig{enabled:false,intensity_pct:100,ui_haptics:HapticUiStrength::Off};
        let off=live.clone();
        assert!(!save_and_publish_ergonomics_change(&mut live,
            |p|{assert!(!apply_global_rumble_step(&mut p.rumble,1));},
            |_|panic!("bound no-op wrote"), |_|panic!("bound no-op reloaded")).unwrap());
        assert_eq!(live,off); assert_eq!(live.rumble.scale_motor(u16::MAX),0);
        assert_eq!(live.rumble.ui_haptics,HapticUiStrength::Off);
    }

    #[test]
    fn m54o_unique_ergonomics_staging_never_overwrites_peer_temp_or_device_readout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ERGONOMICS_FILENAME);
        let peer=path.with_extension("json.tmp");
        std::fs::write(&peer,b"peer-stage").unwrap();
        let before=ControllerErgonomicsProfile::default();
        save_ergonomics_to_path(&path,&before).unwrap();
        assert_eq!(std::fs::read(&peer).unwrap(),b"peer-stage");
        let mut live=before.clone();
        live.rumble=RumbleConfig{enabled:false,intensity_pct:70,ui_haptics:HapticUiStrength::High};
        save_ergonomics_to_path(&path,&live).unwrap();
        assert_eq!(load_ergonomics_from_path(&path),live);
        assert_eq!(std::fs::read(&peer).unwrap(),b"peer-stage");
        let [rumble,haptics]=global_haptics_readout(live.rumble);
        assert!(matches!(rumble,Row::Info{value,..} if value.contains(t!("Off"))&&value.contains("70%")));
        assert!(matches!(haptics,Row::Info{value,..} if value.contains(t!("High"))));
        assert_eq!(live.rumble.scale_motor(65000),0);
    }


    #[test]
    fn m54o_reviewed_curve_and_haptics_picks_keep_newer_values_and_independent_gain() {
        let mut p=ControllerErgonomicsProfile::default();
        p.rumble.enabled=false;p.rumble.intensity_pct=70;
        let curve=p.left_stick.curve;
        assert!(apply_reviewed_ergonomics_choice(&StickResponseCurve::ALL,&mut p.left_stick.curve,curve,ChoiceChange::Pick(1)));
        assert!(!apply_reviewed_ergonomics_choice(&StickResponseCurve::ALL,&mut p.left_stick.curve,curve,ChoiceChange::Pick(2)));
        let current=p.left_stick.curve;
        assert!(!apply_reviewed_ergonomics_choice(&StickResponseCurve::ALL,&mut p.left_stick.curve,current,ChoiceChange::Step(0)));
        assert_eq!(p.left_stick.curve,StickResponseCurve::Relaxed);
        assert_eq!(p.right_stick.curve,StickResponseCurve::Linear);
        let haptics=p.rumble.ui_haptics;
        assert!(apply_reviewed_ergonomics_choice(&HapticUiStrength::ALL,&mut p.rumble.ui_haptics,haptics,ChoiceChange::Pick(0)));
        assert!(!apply_reviewed_ergonomics_choice(&HapticUiStrength::ALL,&mut p.rumble.ui_haptics,haptics,ChoiceChange::Pick(3)));
        assert!(!apply_reviewed_ergonomics_choice(&HapticUiStrength::ALL,&mut p.rumble.ui_haptics,HapticUiStrength::Off,ChoiceChange::Step(0)));
        assert_eq!(p.rumble.ui_haptics,HapticUiStrength::Off);
        assert_eq!(p.rumble.intensity_pct,70);assert!(!p.rumble.enabled);
        assert_eq!(p.rumble.scale_motor(u16::MAX),0);
    }

}

#[cfg(test)]
mod m55i_identity_inventory {
    use super::*;
    fn synthetic(id: &str, transport: ConnectionKind, slot: usize) -> DetectedController {
        DetectedController {
            id: format!("{id}#hw=746f6b656e"), name: "Twin".into(), backend: "SDL3",
            family: ControllerFamily::Xbox, vendor_id: 42, product_id: 2, connection: transport,
            slot: Some(slot), battery_percent: None, has_rumble: false, has_gyro: false,
            live: Default::default(),
        }
    }

    #[test]
    fn duplicate_marker_inventory_retires_saved_order_and_qam_on_survivor() {
        use client::pads::reorder::IdentityConflicts;
        let a = synthetic("sdl-1-5", ConnectionKind::Wireless, 0);
        let b = synthetic("sdl-2-7", ConnectionKind::Wired, 1);
        let rows = [a.clone(), b];
        let discovered = detected_to_discovered(&rows);
        assert_eq!(discovered.len(), 2);
        assert_eq!(discovered[0].physical_key, discovered[1].physical_key);
        let old = discovered[0].physical_key.clone();
        let mut c = IdentityConflicts::default();
        c.observe(&discovered);
        let mut mgr = ControllerSlotManager::with_saved_order(vec![old.clone()]);
        let slots = mgr.reconcile_with_conflicts(&discovered, &c).slots;
        assert_eq!(slots.len(), 2);
        assert!(slots.iter().all(|s| s.physical_key.is_session_endpoint()));
        assert!(OrderRoster::capture_nonempty(&rows, &slots, |_| Some(1), |_| None).is_none());
        assert!(QamPadSnapshot::capture_with_conflicts(&rows, vec![old.clone()], |_| Some(1), |_| None, &c).is_none());
        assert!(QamPadSnapshot::capture_with_conflicts(&[a.clone()], vec![old.clone()], |_| Some(1), |_| None, &c).is_none());
        // Isolated clean reference: the same single endpoint with no contrary
        // evidence remains eligible, and existing verified bindings still work.
        assert!(QamPadSnapshot::capture(&[a], vec![old], |_| Some(1), |_| None).is_some());
    }
}
