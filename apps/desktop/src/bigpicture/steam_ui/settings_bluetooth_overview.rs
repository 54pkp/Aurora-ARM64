//! Read-only projection of the last Bluetooth publication. The parent owns
//! all live controls, cache refresh, and navigation; this file only paints
//! anonymous counts and cached radio state, and emits a Back action. Its isolated
//! contact helper also validates the parent device row's pointer receipt without doing I/O.

use std::time::{Duration, Instant};

use egui::{Id, Rangef, Rect, Ui};
use i18n::t;

use super::super::focus::{Focus, Place};
use super::super::steam_skin::SpPalette;
use super::super::steam_ui::primitives;
use super::network_details::{ReadoutLayout, draw_cached_back, reveal_reflow};
use super::{BLUETOOTH, BluetoothProbeSnapshot};

pub(super) const ENTRY_KEY: &str = "bluetooth-device-overview";
const BACK_KEY: &str = "bluetooth-overview-back";

// The cache publication and the worker's earlier sample time are distinct.
// Even recent samples describe cached observations, never a live scan.
pub(super) const CACHE_TTL: Duration = Duration::from_secs(6);
pub(super) const SIGNAL_TTL: Duration = Duration::from_secs(2);

pub(super) fn entry_id() -> Id {
    Id::unique(("bp-set-row", BLUETOOTH, ENTRY_KEY))
}

pub(super) fn back_id() -> Id {
    Id::unique(("bp-set-row", BLUETOOTH, BACK_KEY))
}

/// The generic Settings pointer lease already checks the actionable row, clipping and
/// scroll position. Its projected primary up does not say which physical finger ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy)]
struct RowPress {
    row: Id,
    rect: Rect,
    clip: Rect,
    frame: u64,
    pass: u64,
    source: RowContact,
}

impl RowPress {
    fn previous_source(
        self, row: Id, rect: Rect, clip: Rect, frame: u64, pass: u64,
    ) -> Option<RowContact> {
        (self.row == row && self.rect == rect && self.clip == clip
            && self.frame.checked_add(1) == Some(frame)
            && self.pass.checked_add(1) == Some(pass)).then_some(self.source)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RowPaint {
    row: Id,
    rect: Rect,
    clip: Rect,
    pixels_per_point: f32,
}

/// A contact first observed on a newly painted, moved or rescaled row is not
/// a receipt for the earlier screen. Keep only these two viewport frames.
#[derive(Clone)]
struct RowPaintRoster {
    frame: u64,
    pass: u64,
    previous: Vec<RowPaint>,
    current: Vec<RowPaint>,
}

impl RowPaintRoster {
    fn observe(&mut self, frame: u64, pass: u64, paint: RowPaint, active: bool) -> bool {
        if frame != self.frame || pass != self.pass {
            // Later passes replace the entire roster, rather than appending
            // the moved rows to an earlier pass's hit geometry.
            self.previous = if self.frame.checked_add(1) == Some(frame)
                && self.pass.checked_add(1) == Some(pass)
            {
                std::mem::take(&mut self.current)
            } else {
                self.current.clear();
                Vec::new()
            };
            self.frame = frame;
            self.pass = pass;
        }
        let stable = active
            && !self.current.iter().any(|old| old.row == paint.row)
            && self.previous.iter().filter(|old| old.row == paint.row).count() == 1
            && self.previous.contains(&paint);
        if active { self.current.push(paint); }
        stable
    }
}

fn row_contact_edges(
    events: &[egui::Event], rect: Rect, mut held: Option<RowContact>,
) -> (Option<RowContact>, bool) {
    use egui::{Event, PointerButton, TouchPhase};
    let native = matches!(held, Some(RowContact::Touch(..)))
        || events.iter().any(|e| matches!(e, Event::Touch { .. }));
    let native_end = events.iter().any(|e| matches!(e, Event::Touch { phase: TouchPhase::End, .. }));
    let mut released = false;
    for event in events {
        let (source, phase, pos) = match *event {
            Event::WindowFocused(false) => return (None, false),
            Event::PointerGone if held.is_some() => return (None, false),
            Event::Touch { device_id, id, phase, pos, .. } =>
                (RowContact::Touch(device_id, id), phase, pos),
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } if !native =>
                (RowContact::Mouse, if pressed { TouchPhase::Start } else { TouchPhase::End }, pos),
            Event::PointerMoved(pos) if held == Some(RowContact::Mouse) && !native =>
                (RowContact::Mouse, TouchPhase::Move, pos),
            // A projected up without the matching native End is not its receipt.
            Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }
                if native && !native_end =>
                return (None, false),
            _ => continue,
        };
        if !rect.contains(pos) { return (None, false); }
        match phase {
            TouchPhase::Start if held.is_none() && !released => held = Some(source),
            TouchPhase::Move if held == Some(source) => {}
            TouchPhase::End if held == Some(source) => { held = None; released = true; }
            _ => return (None, false),
        }
    }
    (held, released)
}

/// One short-lived receipt per viewport, never one cache entry per scan ticket.
/// The row ID includes the original publication, controller, object and operation.
pub(super) fn current_row_release(ui: &Ui, row: Id, rect: Rect, clip: Rect, eligible: bool) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    let active = eligible && ui.is_visible() && !ctx.will_discard()
        && ui.input(|i| i.raw.focused && i.viewport().focused != Some(false)
            && i.viewport().minimized != Some(true));
    let paint_key = Id::unique(("bluetooth-current-row-paint", ctx.viewport_id()));
    // Equal point rectangles do not prove equal physical hit geometry after
    // the window changes monitor scale or the UI zoom changes.
    let pixels_per_point = ctx.pixels_per_point();
    let stable = ctx.data_mut(|d| {
        let mut roster = d.get_temp::<RowPaintRoster>(paint_key).unwrap_or_else(|| RowPaintRoster {
            frame, pass, previous: Vec::new(), current: Vec::new(),
        });
        let stable = roster.observe(frame, pass, RowPaint { row, rect, clip, pixels_per_point },
            active && clip.contains_rect(rect));
        d.insert_temp(paint_key, roster);
        stable
    });
    // Replayed layout may record the final paint but must not consume the
    // same input again. Pass adjacency also rejects a press if a later
    // sibling discarded its pass after this row had already consumed input.
    if ctx.current_pass_index() != 0 { return false; }
    let key = Id::unique(("bluetooth-current-row-contact", ctx.viewport_id()));
    let old = ctx.data(|d| d.get_temp::<RowPress>(key));
    let previous = old.and_then(|p| p.previous_source(row, rect, clip, frame, pass));
    let (held, released) = if stable {
        ui.input(|i| row_contact_edges(&i.raw.events, rect, previous))
    } else {
        (None, false)
    };
    if let Some(source) = held {
        ctx.data_mut(|d| d.insert_temp(key, RowPress { row, rect, clip, frame, pass, source }));
    } else if old.is_some_and(|p| p.row == row) {
        ctx.data_mut(|d| d.remove::<RowPress>(key));
    }
    released
}

fn info_id(key: &'static str) -> Id {
    Id::unique(("bp-settings-bluetooth-overview", key))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CachedRadio {
    #[default]
    Unknown,
    Unavailable,
    Off,
    Blocked,
    On,
}

impl CachedRadio {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => t!("Unknown"),
            Self::Unavailable => t!("Bluetooth unavailable"),
            Self::Off => t!("Off"),
            Self::Blocked => t!("Bluetooth adapter is blocked"),
            Self::On => t!("On"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DeviceOverview {
    pub paired: Option<usize>,
    pub nearby: Option<usize>,
    pub unknown: Option<usize>,
    radio: CachedRadio,
    connected: Option<usize>,
    repaint_in: Option<Duration>,
}

/// Use one existing publication only. The host should pass None when it knows
/// a legacy refresh is pending or an active scan could change the snapshot.
/// No values are borrowed: names, MACs, and raw RSSI cannot escape this function.
pub(super) fn project(
    cache: Option<&(Instant, BluetoothProbeSnapshot)>,
    now: Instant,
) -> DeviceOverview {
    let Some((published_at, cached)) = cache else {
        return DeviceOverview::default();
    };
    let Some(age) = now.checked_duration_since(*published_at) else {
        return DeviceOverview::default();
    };
    if age >= CACHE_TTL {
        return DeviceOverview::default();
    }
    let sampled_age = cached.sampled_at.filter(|sample| sample <= published_at)
        .and_then(|sample| now.checked_duration_since(sample));
    let remaining = |ttl: Duration| sampled_age
        .and_then(|age| ttl.checked_sub(age)).filter(|delay| !delay.is_zero());
    // The publication clock cannot certify older or missing underlying
    // evidence. Revoke *all* counts on loss of the actual sample lease,
    // not just the radio and dynamic connected/signal fields.
    let Some(cache_remaining) = remaining(CACHE_TTL) else {
        return DeviceOverview::default();
    };
    let rfkill_blocked =
        crate::bigpicture::system::bluez_manager::find_bluetooth_rfkill(&cached.rfkill)
            .is_some_and(|e| e.soft_blocked || e.hard_blocked);
    if !cached.available || cached.failure.is_some() {
        // A failed BlueZ snapshot does not revoke an independent, fresh
        // onboard rfkill observation. Match the root's blocked recovery
        // state, but do not infer device counts from the missing snapshot.
        return DeviceOverview {
            radio: if rfkill_blocked { CachedRadio::Blocked } else { CachedRadio::Unavailable },
            repaint_in: Some(cache_remaining),
            ..Default::default()
        };
    }

    let blocked = cached.adapter.hard_blocked || rfkill_blocked;
    #[cfg(any(test, target_os = "linux"))]
    let blocked = blocked || cached.adapter.soft_blocked;
    let radio = if blocked {
        CachedRadio::Blocked
    } else if !cached.adapter.powered {
        CachedRadio::Off
    } else {
        CachedRadio::On
    };
    let signal_remaining = if radio == CachedRadio::On { remaining(SIGNAL_TTL) } else { None };
    let signal_recent = signal_remaining.is_some();
    let (mut paired, mut nearby, mut unknown, mut connected) = (0, 0, 0, 0);
    // One normalized identity can describe only one count. Duplicate
    // addresses are the same ambiguity which denies an action ticket in
    // the parent. Keep that identity unclassified, never sum positives.
    let mut devices = std::collections::BTreeMap::new();
    for device in &cached.devices {
        let Ok(mac) = crate::bigpicture::system::bluez_manager::normalize_mac(&device.mac) else { continue };
        devices.entry(mac).and_modify(|seen| *seen = None).or_insert(Some(device));
    }
    for device in devices.into_values() {
        let Some(device) = device else { unknown += 1; continue; };
        // BlueZ list-only rows default to paired=false. That alone is not a
        // confirmed "unpaired" or "nearby" classification.
        #[cfg(any(test, target_os = "linux"))]
        let saw_signal = signal_recent && device.rssi.is_some_and(|rssi| rssi < 0);
        #[cfg(not(any(test, target_os = "linux")))]
        let saw_signal = {
            let _ = signal_recent;
            false
        };

        let connected_now = signal_recent && device.connected;
        connected += usize::from(connected_now);
        if device.paired {
            paired += 1;
        } else if connected_now {
            // A connected device without a paired bit is observed, not nearby.
        } else if saw_signal && !device.connected {
            nearby += 1;
        } else {
            unknown += 1;
        }
    }
    // It is possible for adapter show to succeed but device enumeration or
    // individual info to fail. Do not present unobserved categories as zero.
    DeviceOverview {
        paired: (paired > 0).then_some(paired),
        nearby: (nearby > 0).then_some(nearby),
        unknown: (unknown > 0).then_some(unknown),
        radio,
        connected: (connected > 0).then_some(connected),
        repaint_in: signal_remaining.or(Some(cache_remaining)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OverviewAction {
    Back,
}

pub(super) struct BodyResult {
    pub next_y: f32,
    pub action: Option<OverviewAction>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    overview: &DeviceOverview,
) -> BodyResult {
    let s = primitives::sanitize_scale(scale);
    let clip = clip.intersect(ui.clip_rect());
    let active = active && ui.is_enabled();
    // The host also wakes for cache publication expiry. A slow worker can
    // put the sample's shorter cutoff first; expire it even on an idle pane.
    if active && let Some(delay) = overview.repaint_in {
        ui.ctx().request_repaint_after(delay);
    }
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit_clip = if active { clip } else { Rect::NOTHING };
    let p = ui.painter().with_clip_rect(clip);
    // Same actual global setting and outline as the Back row. The readouts
    // still retain their own scroll/focus IDs, not a synthetic device action.
    let high_contrast = ui.ctx().data(|data|
        data.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    let row = |y, height| super::settings_detail_row(span, y, height, s);
    let (first, back) = draw_cached_back(
        ui, focus, back_id(), clip, span, start_y, s, active, place, t!("Cached device overview"),
    );
    let action = back.then_some(OverviewAction::Back);
    let mut y = first.bottom();
    let mut focused_readout = None;
    let count_text = |value: Option<usize>| value.map(|n| n.to_string())
        .unwrap_or_else(|| t!("Unknown").to_owned());
    for (key, label, text) in [
        ("paired", t!("Paired"), count_text(overview.paired)),
        (
            "nearby",
            t!("Nearby (cached signal)"),
            count_text(overview.nearby),
        ),
        (
            "unknown",
            t!("Unclassified devices"),
            count_text(overview.unknown),
        ),
        ("radio", t!("Bluetooth"), overview.radio.label().to_owned()),
        ("connected", t!("Connected"), count_text(overview.connected)),
    ] {
        let layout = ReadoutLayout::new(&p, span, s, label, &text);
        let rect = row(y, layout.row_height(61.0, s));
        y = rect.bottom();
        let id = info_id(key);
        let hit = {
            // Keep pointer/DPAD focus and the reader registration, but a
            // read-only count is not a confirmation action or a control.
            let _readout_cue = super::super::nav_sound::mute_generic_focus_cues(ui.ctx());
            focus.item(ui, id, rect, hit_clip, place)
        };
        if active && hit.focused {
            focused_readout = Some((id, rect));
        }
        let visible = rect.intersect(clip);
        if !visible.is_positive() {
            continue;
        }
        let painter = p.with_clip_rect(visible);
        if hit.focused {
            focus.hide_ring();
            let radius = primitives::corner_radius(4.0 * s);
            painter.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8);
            if high_contrast {
                painter.rect_stroke(rect, radius,
                    egui::Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                    egui::StrokeKind::Inside);
            }
        }
        layout.paint(&painter, rect);
    }
    // A covered/passive duplicate paint must not clear the active owner's
    // previous geometry observation in this context. The shared helper
    // already rejects nonadjacent frames when the leaf is actually reopened.
    if active {
        reveal_reflow(ui, focus, back_id(), clip, start_y, focused_readout);
    }
    BodyResult { next_y: y, action }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, Shape, vec2};

    use super::super::super::system::bluez_manager::{
        parse_bluetoothctl_devices, parse_bluetoothctl_info,
    };
    use super::*;

    // Locally administered synthetic addresses and invented labels, not device data.
    const FIXTURE_ADDR: &str = "02:00:00:00:00:01";
    const FIXTURE_NAME: &str = "Private fixture name";

    #[test]
    fn w52_bluetooth_release_requires_original_device_contact_and_row() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase::*};
        let p = egui::pos2(35.0, 25.0);
        let r = Rect::from_min_size(egui::pos2(10.0, 10.0), vec2(140.0, 52.0));
        let other = r.translate(vec2(0.0, 60.0));
        let t = |device, id, phase| Event::Touch {
            device_id: TouchDeviceId(device), id: TouchId(id), phase, pos: p, force: None,
        };
        let mouse = |pressed| Event::PointerButton {
            pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let (held, reset) = row_contact_edges(&[t(1, 7, Start), mouse(true)], r, None);
        assert!(held.is_some() && !reset);
        assert_eq!(row_contact_edges(&[t(1, 7, Move)], r, held).0, held);
        for events in [
            vec![t(2, 7, End), mouse(false)], vec![t(1, 8, End), mouse(false)],
            vec![mouse(false)], vec![t(1, 7, Cancel), mouse(false)],
            vec![t(1, 9, Start), t(1, 7, End)], vec![Event::PointerGone, t(1, 7, End)],
            vec![t(1, 7, End), Event::WindowFocused(false)],
        ] {
            assert_eq!(row_contact_edges(&events, r, held), (None, false));
        }
        let up = [t(1, 7, End), mouse(false), Event::PointerGone];
        assert_eq!(row_contact_edges(&up, r, held), (None, true));
        assert_eq!(row_contact_edges(&up, r, None), (None, false), "new same-name ticket");
        assert_eq!(row_contact_edges(&up, other, held), (None, false), "resorted geometry");
        assert_eq!(row_contact_edges(&[mouse(true), mouse(false)], r, None), (None, true));
        assert_eq!(row_contact_edges(&[t(1, 7, Start), t(1, 7, End)], r, None), (None, true));
    }

    #[test]
    fn w52_bluetooth_changed_ticket_or_geometry_retires_original_contact() {
        let original = Id::unique(("paired-synthetic", 1_u8));
        let replacement = Id::unique(("paired-synthetic", 2_u8));
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(140.0, 52.0));
        let clip = rect.expand(10.0);
        let held = RowPress {
            row: original, rect, clip, frame: 9, pass: 13,
            source: RowContact::Touch(egui::TouchDeviceId(1), egui::TouchId(7)),
        };
        assert_eq!(held.previous_source(original, rect, clip, 10, 14), Some(held.source));
        assert_eq!(held.previous_source(replacement, rect, clip, 10, 14), None);
        assert_eq!(held.previous_source(original, rect.translate(vec2(0.0, 1.0)), clip, 10, 14), None);
        assert_eq!(held.previous_source(original, rect, clip.shrink(1.0), 10, 14), None);
        assert_eq!(held.previous_source(original, rect, clip, 12, 16), None);
        assert_eq!(held.previous_source(original, rect, clip, 10, 15), None);
    }

    fn publication(now: Instant) -> (Instant, BluetoothProbeSnapshot) {
        let mut snapshot = BluetoothProbeSnapshot {
            available: true,
            sampled_at: Some(now),
            ..Default::default()
        };
        snapshot.adapter.powered = true;
        let paired = parse_bluetoothctl_info(&format!(
            "Device {FIXTURE_ADDR}\nName: {FIXTURE_NAME}\nPaired: yes\nRSSI: -40"
        ))
        .unwrap();
        let signal =
            parse_bluetoothctl_info("Device 02:00:00:00:00:02\nName: Synthetic beacon\nRSSI: -51")
                .unwrap();
        let mut list_only =
            parse_bluetoothctl_devices("Device 02:00:00:00:00:03 Unknown cached device");
        assert_eq!(list_only.len(), 1);
        snapshot
            .devices
            .extend([paired, signal, list_only.remove(0)]);
        (now, snapshot)
    }

    #[test]
    fn m42d_overview_reopen_projects_only_current_events_of_same_name_peers() {
        let now = Instant::now();
        let before = concat!(
            "Device 02:00:00:00:00:01 Twin\n",
            "Device 02:00:00:00:00:02 Twin\n",
            "[CHG] Device 02:00:00:00:00:01 Paired: yes\n",
            "[CHG] Device 02:00:00:00:00:01 Connected: yes\n",
            "[CHG] Device 02:00:00:00:00:02 RSSI: -42\n",
        );
        let mut sample = (now, BluetoothProbeSnapshot {
            available: true, sampled_at: Some(now), devices: parse_bluetoothctl_devices(before),
            ..Default::default()
        });
        sample.1.adapter.powered = true;
        let old = project(Some(&sample), now);
        assert_eq!((old.paired, old.connected, old.nearby), (Some(1), Some(1), Some(1)));

        // No old counts during the refresh. Reopening is read-only: a late
        // change for the removed address is not a change to its namesake.
        assert_eq!(project(None, now), DeviceOverview::default());
        let after = concat!(
            "[DEL] Device 02:00:00:00:00:01 Twin\n",
            "[CHG] Device 02:00:00:00:00:01 Connected: yes\n",
            "[CHG] Device 02:00:00:00:00:02 Paired: yes\n",
        );
        let at = now + Duration::from_millis(100);
        sample.0 = at;
        sample.1.sampled_at = Some(at);
        sample.1.devices = parse_bluetoothctl_devices(&format!("{before}{after}"));
        let fresh = project(Some(&sample), at);
        assert_eq!((fresh.paired, fresh.connected, fresh.nearby, fresh.unknown),
            (Some(1), None, None, None));
        sample.1.devices = parse_bluetoothctl_devices(&format!(
            "{before}{after}[CHG] Device 02:00:00:00:00:02 Connected: yes\n"));
        let linked_at = at + Duration::from_millis(20);
        sample.0 = linked_at;
        sample.1.sampled_at = Some(linked_at);
        let linked = project(Some(&sample), linked_at);
        assert_eq!((linked.paired, linked.connected, linked.nearby, linked.unknown),
            (Some(1), Some(1), None, None));
    }

    #[test]
    fn w44_bluetooth_back_reveals_before_acting_at_large_text_scale() {
        let cached = DeviceOverview::default();
        super::super::network_details::check_cached_back_reveal(back_id(), |ui, focus, clip, y, s, active| {
            draw(ui, focus, clip, clip.x_range(), y, s, active, Place::Page, &cached).action
                == Some(OverviewAction::Back)
        });
    }

    #[test]
    fn m5_bluetooth_overview_classifies_only_one_recent_publication() {
        let now = Instant::now();
        let mut cache = publication(now);
        assert_eq!(
            project(Some(&cache), now),
            DeviceOverview {
                paired: Some(1),
                nearby: Some(1),
                unknown: Some(1),
                radio: CachedRadio::On,
                repaint_in: Some(SIGNAL_TTL),
                ..Default::default()
            },
        );
        assert_eq!(
            project(Some(&cache), now + Duration::from_secs(3)),
            DeviceOverview {
                paired: Some(1),
                nearby: None,
                unknown: Some(2),
                radio: CachedRadio::On,
                repaint_in: Some(Duration::from_secs(3)),
                ..Default::default()
            },
        );
        assert_eq!(
            project(Some(&cache), now + Duration::from_secs(7)),
            DeviceOverview::default()
        );
        assert_eq!(project(None, now), DeviceOverview::default());
        let future_publication = publication(now + Duration::from_secs(1));
        assert_eq!(
            project(Some(&future_publication), now),
            DeviceOverview::default()
        );

        cache.1.adapter.powered = false;
        assert_eq!(project(Some(&cache), now).nearby, None);
        assert_eq!(project(Some(&cache), now).paired, Some(1));
        cache.1.adapter.powered = true;
        cache.1.adapter.hard_blocked = true;
        assert_eq!(project(Some(&cache), now).nearby, None);
        cache.1.adapter.hard_blocked = false;
        cache.1.rfkill = crate::bigpicture::system::bluez_manager::parse_rfkill_list("0: hci0: Bluetooth\n\tSoft blocked: yes\n\tHard blocked: no");
        assert_eq!(project(Some(&cache), now).nearby, None);
        cache.1.rfkill.clear();
        cache.1.available = false;
        assert_eq!(project(Some(&cache), now).radio, CachedRadio::Unavailable);
        cache.1.available = true;
        cache.1.devices.clear();
        assert_eq!(
            project(Some(&cache), now),
            DeviceOverview { radio: CachedRadio::On, repaint_in: Some(SIGNAL_TTL), ..Default::default() }
        );
    }

    #[test]
    fn w42_bluetooth_link_status_follows_the_sample_not_the_publication() {
        let now = Instant::now();
        let mut cache = publication(now);
        // A synthetic pairing replacement can have the same name and signal.
        // Only an actual connected bit can create a positive connection count.
        cache.1.devices[0].connected = true;
        assert_eq!(project(Some(&cache), now).connected, Some(1));
        cache.1.devices[0].connected = false;
        assert_eq!(project(Some(&cache), now).connected, None);
        cache.1.devices[1].connected = true;
        let connected = project(Some(&cache), now);
        assert_eq!(connected.connected, Some(1));
        assert_eq!(connected.nearby, None);
        cache.0 = now + Duration::from_secs(1);
        let queued = project(Some(&cache), cache.0);
        assert_eq!(queued.repaint_in, Some(Duration::from_secs(1)));
        cache.0 = now + SIGNAL_TTL;
        let delayed = project(Some(&cache), cache.0);
        assert_eq!(delayed.radio, CachedRadio::On);
        assert_eq!((delayed.connected, delayed.nearby), (None, None));
        cache.0 = now + CACHE_TTL;
        assert_eq!(project(Some(&cache), cache.0).radio, CachedRadio::Unknown);

        cache.0 = now;
        cache.1.adapter.powered = false;
        let off = project(Some(&cache), now);
        assert_eq!((off.radio, off.connected, off.paired), (CachedRadio::Off, None, Some(1)));
        cache.1.adapter.powered = true;
        cache.1.adapter.soft_blocked = true;
        let blocked = project(Some(&cache), now);
        assert_eq!((blocked.radio, blocked.connected), (CachedRadio::Blocked, None));
        cache.1.adapter.soft_blocked = false;
        cache.1.sampled_at = Some(now + Duration::from_millis(1));
        assert_eq!(project(Some(&cache), now).radio, CachedRadio::Unknown);
        cache.1.sampled_at = None;
        assert_eq!(project(Some(&cache), now).connected, None);
    }

    #[test]
    fn w50_cached_bluetooth_preserves_verified_block_on_bluez_failure() {
        use super::super::super::system::bluez_manager::{
            apply_bluetooth_rfkill, parse_rfkill_list,
        };
        let now = Instant::now();
        let mut cache = publication(now);
        cache.1.available = false;
        for (observed, expected) in [
            ("0: hci0: Bluetooth\n\tSoft blocked: yes\n\tHard blocked: no", CachedRadio::Blocked),
            ("0: hci0: Bluetooth\n\tSoft blocked: no\n\tHard blocked: yes", CachedRadio::Blocked),
            ("0: hci0: Bluetooth\n\tSoft blocked: no\n\tHard blocked: no", CachedRadio::Unavailable),
            ("1: phy0: WLAN\n\tSoft blocked: yes\n\tHard blocked: yes", CachedRadio::Unavailable),
            ("1: hci1: Bluetooth\n\tSoft blocked: yes\n\tHard blocked: yes", CachedRadio::Unavailable),
            ("", CachedRadio::Unavailable),
        ] {
            // Same independent observations as the failed BlueZ probe:
            // default adapter, then rfkill merge. Retained synthetic device
            // rows are deliberately untrusted while availability is false.
            cache.1.adapter = Default::default();
            cache.1.rfkill = parse_rfkill_list(observed);
            apply_bluetooth_rfkill(&mut cache.1.adapter, &cache.1.rfkill);
            assert_eq!(
                project(Some(&cache), now),
                DeviceOverview {
                    radio: expected,
                    repaint_in: Some(CACHE_TTL),
                    ..Default::default()
                },
                "{observed:?}",
            );
            assert_eq!(
                project(Some(&cache), now + CACHE_TTL),
                DeviceOverview::default(),
                "no stale block or device count",
            );
        }
        // Even two otherwise valid entries cannot prove the onboard
        // controller's identity when both claim its name.
        cache.1.adapter = Default::default();
        cache.1.rfkill = parse_rfkill_list("0: hci0: Bluetooth\n\tSoft blocked: yes\n\tHard blocked: no\n1: hci0: Bluetooth\n\tSoft blocked: no\n\tHard blocked: yes");
        apply_bluetooth_rfkill(&mut cache.1.adapter, &cache.1.rfkill);
        assert_eq!(project(Some(&cache), now).radio, CachedRadio::Unavailable);
    }

    #[test]
    fn w48_cached_bluetooth_counts_require_actual_sample_and_unique_identity() {
        let now = Instant::now();
        let original = publication(now);
        for sampled_at in [None, Some(now + Duration::from_millis(1)),
            Some(now - CACHE_TTL), Some(now - CACHE_TTL - Duration::from_millis(1))]
        {
            let mut cache = original.clone();
            cache.1.sampled_at = sampled_at;
            assert_eq!(project(Some(&cache), now), DeviceOverview::default());
        }
        let mut duplicate = original.clone();
        let mut same = duplicate.1.devices[0].clone();
        same.mac = same.mac.to_ascii_lowercase();
        same.connected = true;
        duplicate.1.devices.push(same);
        let readout = project(Some(&duplicate), now);
        assert_eq!(readout.paired, None);
        assert_eq!(readout.connected, None);
        assert_eq!(readout.nearby, Some(1));
        assert_eq!(readout.unknown, Some(2));
        assert_eq!(readout.radio, CachedRadio::On);
        // The same actual sample loses all anonymous counts if publication
        // itself was delayed beyond the sample lease.
        duplicate.0 = now + CACHE_TTL;
        assert_eq!(project(Some(&duplicate), duplicate.0), DeviceOverview::default());
    }

    #[test]
    fn w51_same_long_names_remain_distinct_and_case_duplicate_retires_count() {
        let now = Instant::now();
        let mut cache = publication(now);
        let label = "Synthetic identical label ".repeat(12);
        let first = parse_bluetoothctl_info(&format!(
            "Device 02:AB:00:00:00:01\nName: {label}\nPaired: yes\nConnected: yes"
        )).unwrap();
        let second = parse_bluetoothctl_info(&format!(
            "Device 02:AB:00:00:00:02\nName: {label}\nPaired: yes\nConnected: no"
        )).unwrap();
        cache.1.devices = vec![first.clone(), second];
        let observed = project(Some(&cache), now);
        assert_eq!((observed.paired, observed.connected, observed.unknown), (Some(2), Some(1), None));
        let mut conflicting = first;
        conflicting.mac = conflicting.mac.to_ascii_lowercase();
        conflicting.connected = false;
        cache.1.devices.insert(0, conflicting);
        let duplicate = project(Some(&cache), now);
        assert_eq!((duplicate.paired, duplicate.connected, duplicate.unknown), (Some(1), None, Some(1)));
        cache.1.devices.reverse();
        assert_eq!(project(Some(&cache), now), duplicate, "publication ordering is not an identity");
        assert_eq!(project(Some(&cache), now + CACHE_TTL), DeviceOverview::default());
    }

    #[test]
    fn w51_cached_readout_high_contrast_stroke_tracks_actual_focus_at_scaled_text() {
        use crate::bigpicture::steam_ui::settings_paint;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 720.0));
        let pane = Rect::from_min_size(egui::pos2(250.0, 12.0), vec2(180.0, 690.0));
        let overview = DeviceOverview { radio: CachedRadio::Unavailable, ..Default::default() };
        for scale in [1.0, 1.25, 1.5] {
            for pct in [100_u8, 125, 150] {
                for high_contrast in [false, true] {
                    let ctx = egui::Context::default();
                    settings_paint::publish_native_text_scale(&ctx, pct);
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
                    let mut focus = Focus::default();
                    let mut focused_rect = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.current = Some(info_id("paired"));
                        focus.begin(ui, None, true);
                        let body = draw(ui, &mut focus, pane, pane.x_range(), pane.top(), scale, true, Place::Page, &overview);
                        assert_eq!(body.action, None, "readout confirm never acts");
                        assert_eq!(focus.current, Some(info_id("paired")));
                        focused_rect = focus.focused().expect("actual readout registration").0;
                        assert!(pane.contains_rect(focused_rect));
                        assert!(body.next_y > focused_rect.bottom());
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert_eq!(out.shapes.iter().filter(|shape| matches!(&shape.shape, Shape::Rect(r)
                        if r.rect == focused_rect && r.stroke.color == SpPalette::FOCUS_BG
                            && r.stroke.width >= 1.5 && r.stroke_kind == egui::StrokeKind::Inside)).count(),
                        usize::from(high_contrast));
                }
            }
        }
    }

    #[test]
    fn w51_passive_paint_cannot_erase_owner_reflow_observation() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let old = Rect::from_min_size(egui::pos2(240.0, 20.0), vec2(460.0, 660.0));
        let next = Rect::from_min_size(old.min, vec2(180.0, 100.0));
        let ctx = egui::Context::default();
        let overview = DeviceOverview::default();
        let mut focus = Focus::default();
        let id = info_id("connected");
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(id);
            focus.begin(ui, None, false);
            assert_eq!(draw(ui, &mut focus, old, old.x_range(), old.top(), 1.0, true, Place::Page, &overview).action, None);
            assert!(old.contains_rect(focus.focused().unwrap().0));
            assert_eq!(draw(ui, &mut focus, old, old.x_range(), old.top(), 1.0, false, Place::Page, &overview).action, None);
            assert_eq!(focus.current, Some(id));
        }));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(draw(ui, &mut focus, next, next.x_range(), next.top(), 1.0, true, Place::Page, &overview).action, None);
            assert_eq!(focus.current, Some(id));
            assert!(!next.intersects(focus.focused().unwrap().0));
            assert!(focus.moved, "same active focus must reveal after actual viewport reflow");
        }));
    }

    #[test]
    fn w34_large_cached_count_respects_t_without_changing_focus_or_exposing_identity() {
        let overview = DeviceOverview { unknown: Some(usize::MAX), ..Default::default() };
        let value = usize::MAX.to_string();
        super::super::network_details::check_long_cached_readout(
            info_id("unknown"),
            t!("Unclassified devices"),
            &value,
            2,
            |ui, focus, pane, span, origin, s| {
                let body = draw(ui, focus, pane, span, origin, s, true, Place::Page, &overview);
                assert_eq!(body.action, None);
                body.next_y
            },
        );
    }

    fn visit_text(shape: &Shape, check: &mut impl FnMut(&str)) {
        match shape {
            Shape::Text(text) => check(&text.galley.job.text),
            Shape::Vec(children) => {
                for child in children {
                    visit_text(child, check);
                }
            }
            _ => (),
        }
    }

    #[test]
    fn m5_bluetooth_overview_paints_only_anonymous_readouts_and_back() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let cache = publication(now);
        let overview = project(Some(&cache), now);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 940.0));
        let mut focus = Focus::default();
        for (scale, id, active, expected) in [1.0, 1.5].into_iter().flat_map(|scale| [
            (scale, info_id("nearby"), true, None),
            (scale, back_id(), false, None),
            (scale, back_id(), true, Some(OverviewAction::Back)),
        ]) {
            let mut result = None;
            let mut back_registered = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    focus.current = Some(id);
                    focus.begin(ui, None, true);
                    result = Some(draw(
                        ui,
                        &mut focus,
                        screen,
                        Rangef::new(420.0, 720.0),
                        50.0,
                        scale,
                        active,
                        Place::Page,
                        &overview,
                    ));
                    back_registered = focus.exists(back_id());
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            let result = result.unwrap();
            assert_eq!(back_registered, active, "covered Steam child must leave the owner focus registry alone");
            assert_eq!(result.action, expected);
            assert!(result.next_y > 50.0 && result.next_y < screen.bottom());
            let mut anonymous_values = 0;
            for clipped in out.shapes {
                visit_text(&clipped.shape, &mut |value| {
                    assert!(!value.contains(FIXTURE_ADDR) && !value.contains(FIXTURE_NAME));
                    assert!(
                        !value.contains("Synthetic beacon")
                            && !value.contains("Unknown cached device")
                    );
                    anonymous_values += usize::from(value == "1");
                });
            }
            assert_eq!(anonymous_values, 3);
        }
    }
}

#[test]
fn w52_m24g_bluetooth_new_or_rescaled_row_requires_prior_whole_paint() {
    let row = Id::new("synthetic-bt-a");
    let adjacent = Id::new("synthetic-bt-b");
    let rect = Rect::from_min_size(egui::pos2(20.0, 30.0), egui::vec2(200.0, 40.0));
    let clip = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 500.0));
    let a = RowPaint { row, rect, clip, pixels_per_point: 1.0 };
    let b = RowPaint { row: adjacent, ..a };
    let enlarged = RowPaint { rect: Rect::from_min_size(rect.min, rect.size() * 1.5), ..a };
    let mut roster = RowPaintRoster { frame: 1, pass: 1, previous: Vec::new(), current: Vec::new() };
    assert!(!roster.observe(1, 1, a, true));
    assert!(roster.observe(2, 2, a, true));
    assert!(!roster.observe(2, 2, b, true)); // same geometry does not own A's receipt
    assert!(!roster.observe(3, 3, enlarged, true));
    assert!(roster.observe(4, 4, enlarged, true));
    assert!(!roster.observe(4, 4, enlarged, true)); // same-pass duplication
    assert!(!roster.observe(5, 5, enlarged, true)); // ambiguous previous row
    assert!(!roster.observe(6, 6, enlarged, false)); // clipped/covered/focus lost
    assert!(!roster.observe(7, 7, enlarged, true));
    assert!(!roster.observe(9, 9, enlarged, true)); // no adjacent prior frame
    assert!(roster.observe(10, 10, enlarged, true));
}

#[test]
fn w52_m27v_overview_failure_retires_stale_devices_and_recovers_same_name_snapshot() {
    use super::super::system::bluez_manager::{
        BtNativeFailure, apply_bluetooth_rfkill, parse_bluetoothctl_info, parse_rfkill_list,
    };
    let now = Instant::now();
    let mut cache = (now, BluetoothProbeSnapshot {
        available: true,
        sampled_at: Some(now),
        ..Default::default()
    });
    cache.1.adapter.powered = true;
    cache.1.devices = vec![
        parse_bluetoothctl_info("Device 02:00:00:00:00:21\nName: Odin Gamepad\nPaired: yes\nConnected: yes\nRSSI: -41").unwrap(),
        parse_bluetoothctl_info("Device 02:00:00:00:00:22\nName: Odin Gamepad\nPaired: no\nRSSI: -52").unwrap(),
    ];
    let baseline = project(Some(&cache), now);
    assert_eq!((baseline.paired, baseline.nearby, baseline.connected, baseline.radio),
        (Some(1), Some(1), Some(1), CachedRadio::On));

    // Daemon restart / native error must never leak prior devices even if available stayed true.
    for failure in [BtNativeFailure::DaemonNotRunning, BtNativeFailure::TargetChanged, BtNativeFailure::TimedOut] {
        let mut failed = cache.clone();
        failed.1.failure = Some(failure);
        assert_eq!(
            project(Some(&failed), now),
            DeviceOverview { radio: CachedRadio::Unavailable, repaint_in: Some(CACHE_TTL), ..Default::default() },
        );
        failed.1.rfkill = parse_rfkill_list("0: hci0: Bluetooth\n\tSoft blocked: yes\n\tHard blocked: no");
        apply_bluetooth_rfkill(&mut failed.1.adapter, &failed.1.rfkill);
        assert_eq!(
            project(Some(&failed), now),
            DeviceOverview { radio: CachedRadio::Blocked, repaint_in: Some(CACHE_TTL), ..Default::default() },
        );
    }

    // Recovery publication after restart reflects only current same-name devices.
    let recovered_at = now + Duration::from_secs(1);
    let mut recovered = (recovered_at, BluetoothProbeSnapshot {
        available: true,
        sampled_at: Some(recovered_at),
        ..Default::default()
    });
    recovered.1.adapter.powered = true;
    recovered.1.devices = vec![
        parse_bluetoothctl_info("Device 02:00:00:00:00:21\nName: Odin Gamepad\nPaired: yes\nConnected: no").unwrap(),
        parse_bluetoothctl_info("Device 02:00:00:00:00:22\nName: Odin Gamepad\nPaired: yes\nConnected: yes\nRSSI: -48").unwrap(),
    ];
    let after = project(Some(&recovered), recovered_at);
    assert_eq!((after.paired, after.nearby, after.connected, after.unknown, after.radio),
        (Some(2), None, Some(1), None, CachedRadio::On));
}

#[test]
fn w52_m27v_row_release_rejects_replacement_overlay_and_out_of_order_cancel() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase::*};
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 400.0));
    let rect = Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(260.0, 52.0));
    let pos = rect.center();
    let touch = |id, phase| Event::Touch {
        device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
    };
    let mouse = |pressed| Event::PointerButton {
        pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
    };

    // Out-of-order Cancel mixed with new Start/End in one batch never mints a release.
    for events in [
        vec![touch(7, Cancel), touch(8, Start), touch(8, End)],
        vec![touch(8, Start), touch(7, Cancel), touch(8, End)],
        vec![touch(8, Start), touch(8, End), touch(7, Cancel)],
    ] {
        assert_eq!(row_contact_edges(&events, rect, None), (None, false));
    }

    // End-to-end across frames: replaced ticket ID or modal overlay retires prior press.
    let ctx = egui::Context::default();
    let row_old = Id::unique(("m27v-bt-row", 1_u8));
    let row_replaced = Id::unique(("m27v-bt-row", 2_u8));
    let step = |events: Vec<Event>, row: Id, eligible: bool| {
        let mut released = false;
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
            |ui| { released |= current_row_release(ui, row, rect, screen, eligible); },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
        released
    };

    assert!(!step(vec![], row_old, true)); // initial paint
    assert!(!step(vec![touch(7, Start), mouse(true)], row_old, true)); // held on old row
    assert!(!step(vec![touch(7, End), mouse(false)], row_replaced, true)); // replaced row at same rect
    assert!(!step(vec![touch(7, End), mouse(false)], row_replaced, true)); // no held contact on replacement

    // Overlay (eligible=false) retires held press even when the same row returns next frame.
    assert!(!step(vec![touch(9, Start), mouse(true)], row_replaced, true));
    assert!(!step(vec![], row_replaced, false)); // pairing modal covered row
    assert!(!step(vec![touch(9, End), mouse(false)], row_replaced, true)); // first frame back not stable
    assert!(!step(vec![touch(9, End), mouse(false)], row_replaced, true)); // prior press retired

    // Fresh complete tap on the stabilized current row succeeds cleanly.
    assert!(!step(vec![touch(10, Start), mouse(true)], row_replaced, true));
    assert!(step(vec![touch(10, End), mouse(false)], row_replaced, true));
}


#[test]
fn w53_m43r_same_name_reorder_retires_contact_before_fresh_tap() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 260.0));
    let top = Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(300.0, 52.0));
    let bottom = top.translate(egui::vec2(0.0, 64.0));
    // Model the caller's opaque ticket IDs: physical identities are distinct
    // despite identical names, and a link/action change replaces the ticket.
    let a = Id::unique(("m43r", "Wireless Controller", 1_u8, "disconnect"));
    let b = Id::unique(("m43r", "Wireless Controller", 2_u8, "connect"));
    let b_connected = Id::unique(("m43r", "Wireless Controller", 2_u8, "disconnect"));
    let before = [(a, top), (b, bottom)];
    let reordered = [(b_connected, top), (a, bottom)];
    let touch = |id, phase, rect: Rect| {
        let pos = rect.center();
        vec![
            Event::Touch {
                device_id: TouchDeviceId(1),
                id: TouchId(id),
                phase,
                pos,
                force: None,
            },
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: phase == TouchPhase::Start,
                modifiers: Modifiers::NONE,
            },
        ]
    };

    for release_at in [top, bottom] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut step = |rows: &[(Id, Rect)], events, eligible| {
            let mut receipts = Vec::new();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    for &(id, row) in rows {
                        if current_row_release(ui, id, row, screen, eligible) {
                            receipts.push(id);
                        }
                    }
                },
            );
            textures.finish(&mut output);
            receipts
        };

        assert!(step(&before, vec![], true).is_empty());
        assert!(step(&before, touch(1, TouchPhase::Start, top), true).is_empty());
        // An old release at its original position hits the now-connected
        // twin; following the original row to its new position is also stale.
        assert!(
            step(&reordered, touch(1, TouchPhase::End, release_at), true).is_empty()
        );
        assert!(
            step(&reordered, touch(1, TouchPhase::End, release_at), true).is_empty()
        );

        // Cover the list during a new gesture (e.g. Forget confirmation).
        // Cancelling the overlay cannot turn that stale up into another action.
        assert!(step(&reordered, touch(2, TouchPhase::Start, bottom), true).is_empty());
        assert!(step(&reordered, vec![], false).is_empty());
        assert!(step(&reordered, touch(2, TouchPhase::End, bottom), true).is_empty());

        assert!(step(&reordered, touch(3, TouchPhase::Start, bottom), true).is_empty());
        assert_eq!(step(&reordered, touch(3, TouchPhase::End, bottom), true), vec![a]);
        assert!(step(&reordered, touch(4, TouchPhase::Start, top), true).is_empty());
        assert_eq!(
            step(&reordered, touch(4, TouchPhase::End, top), true),
            vec![b_connected],
        );
    }
}

#[test]
fn m44i_bluetooth_retires_a_contact_on_native_dpi_reflow() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    let ctx = egui::Context::default();
    ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
    let mut textures = crate::test_textures::FrameTextures::default();
    let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 400.0));
    let row = Rect::from_min_size(egui::pos2(30.0, 60.0), egui::vec2(280.0, 72.0));
    let key = Id::unique("m44i-bt-synthetic-stable-ticket");
    let mut step = |dpi: f32, events: Vec<Event>, active: bool| {
        let mut input = egui::RawInput {
            focused: true,
            screen_rect: Some(pane),
            events,
            ..Default::default()
        };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
        let mut result = None;
        let mut out = ctx.run_ui(input, |ui| {
            result = Some((
                ui.ctx().pixels_per_point(),
                current_row_release(ui, key, row, pane, active),
            ));
        });
        textures.finish(&mut out);
        let (effective, released) = result.unwrap();
        assert_eq!(effective, dpi);
        released
    };
    let button = |pressed| Event::PointerButton {
        pos: row.center(),
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let touch = |id, phase| vec![
        Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos: row.center(),
            force: None,
        },
        button(phase == TouchPhase::Start),
    ];

    assert!(!step(1.0, vec![], true));
    assert!(!step(1.0, vec![button(true)], true));
    assert!(
        !step(1.5, vec![button(false)], true),
        "an old mouse up cannot claim the same DIP rectangle on a new pixel grid"
    );
    assert!(!step(1.5, vec![button(true)], true));
    assert!(step(1.5, vec![button(false)], true));

    assert!(!step(1.5, touch(1, TouchPhase::Start), true));
    assert!(!step(1.25, touch(1, TouchPhase::End), true));
    assert!(!step(1.25, touch(2, TouchPhase::Start), true));
    assert!(!step(1.25, vec![], false), "local keyboard/modal coverage");
    assert!(!step(1.25, touch(2, TouchPhase::End), true));
    assert!(!step(1.25, touch(3, TouchPhase::Start), true));
    assert!(step(1.25, touch(3, TouchPhase::End), true));
}

#[test]
fn m48v_bluetooth_empty_scan_retires_contact_before_same_ticket_returns() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    for (native_touch, dpi) in [(false, 1.0), (false, 1.5), (true, 1.0), (true, 1.5)] {
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 280.0));
        let top = Rect::from_min_size(egui::pos2(16.0, 40.0), egui::vec2(320.0, 52.0));
        let bottom = top.translate(egui::vec2(0.0, 64.0));
        // Same visible label, different physical identity. Keep the original
        // ticket and its exact rectangle when the empty scan is replaced.
        let a = Id::unique(("m48v-bt", "Wireless Controller", 1_u8));
        let b = Id::unique(("m48v-bt", "Wireless Controller", 2_u8));
        let rows = [(a, top), (b, bottom)];
        let mut step = |rows: &[(Id, Rect)], events: Vec<Event>| {
            let mut input = egui::RawInput {
                focused: true,
                screen_rect: Some(pane),
                events,
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                Some(dpi);
            let mut receipts = Vec::new();
            let mut output = ctx.run_ui(input, |ui| {
                assert_eq!(ui.ctx().pixels_per_point(), dpi);
                for &(id, rect) in rows {
                    if current_row_release(ui, id, rect, pane, true) {
                        receipts.push(id);
                    }
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            receipts
        };
        let events = |finger, pressed, row: Rect| {
            let pos = row.center();
            let mut events = Vec::new();
            if native_touch {
                events.push(Event::Touch {
                    device_id: TouchDeviceId(1),
                    id: TouchId(finger),
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                    pos,
                    force: None,
                });
            }
            events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            events
        };

        assert!(step(&rows, vec![]).is_empty());
        assert!(step(&rows, events(1, true, top)).is_empty());
        // Empty scan means the parent makes no per-row helper call at all.
        assert!(step(&[], vec![]).is_empty());
        assert!(step(&rows, events(1, false, top)).is_empty());
        assert!(step(&rows, events(1, false, bottom)).is_empty());
        assert!(step(&rows, events(2, true, top)).is_empty());
        assert_eq!(step(&rows, events(2, false, top)), vec![a]);
        assert!(step(&rows, events(3, true, bottom)).is_empty());
        assert_eq!(step(&rows, events(3, false, bottom)), vec![b]);
    }
}

#[test]
fn m51d_bluetooth_discarded_reorder_cannot_arm_old_contact() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440., 300.));
    let top = Rect::from_min_size(egui::pos2(28., 50.), egui::vec2(270., 52.));
    let bottom = top.translate(egui::vec2(0., 70.));
    let a = Id::unique(("same-name scan", 1_u8, "Connect"));
    let b = Id::unique(("same-name scan", 2_u8, "Pair"));
    let promoted = Id::unique(("same-name scan", 2_u8, "Disconnect"));
    let original = [(a, top), (b, bottom)];
    let scroll = egui::vec2(0., -40.);
    let reordered = [(promoted, top.translate(scroll)), (a, bottom.translate(scroll))];
    let overlap = egui::pos2(70., 91.);
    assert!(original[0].1.contains(overlap) && reordered[1].1.contains(overlap));
    assert!(!reordered[0].1.contains(overlap));

    for (native, final_rows) in [
        (false, &reordered[..]), (true, &reordered[..]),
        (false, &original[..]), (true, &[][..]),
    ] {
        let ctx = egui::Context::default();
        ctx.options_mut(|opt| opt.max_passes = 2.try_into().unwrap());
        let pointer = |finger, pressed, pos| {
            let mut events = vec![Event::PointerMoved(pos)];
            if native {
                events.push(Event::Touch {
                    device_id: TouchDeviceId(1), id: TouchId(finger), pos, force: None,
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                });
            }
            events.push(Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            });
            events
        };
        let step = |events, first: &[(Id, Rect)], final_rows: Option<&[(Id, Rect)]>| {
            let mut receipts = Vec::new();
            let mut passes = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(pane), events, ..Default::default() },
                |ui| {
                    let pass = ui.ctx().current_pass_index();
                    let rows = if pass == 0 { first } else { final_rows.unwrap() };
                    passes.push(pass);
                    for &(id, rect) in rows {
                        let _hit = ui.interact(rect, id, egui::Sense::click());
                        if current_row_release(ui, id, rect, pane, true) {
                            receipts.push(id);
                        }
                    }
                    if pass == 0 && final_rows.is_some() {
                        // A later sibling changes layout after the device rows ran.
                        assert!(!ui.ctx().will_discard());
                        ui.ctx().request_discard("Bluetooth scan reordered while laying out");
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(passes, if final_rows.is_some() { vec![0, 1] } else { vec![0] });
            receipts
        };
        assert!(step(vec![], &original, None).is_empty());
        assert!(step(pointer(1, true, overlap), &original, Some(final_rows)).is_empty());
        // The old geometry can reappear immediately. Its unpresented first
        // pass must never transfer that edge to A or to the promoted twin.
        assert!(
            step(pointer(1, false, overlap), &original, None).is_empty(),
            "abandoned press at the pre-scroll position was accepted"
        );
        assert!(step(vec![], &reordered, None).is_empty());
        for (finger, (id, rect)) in [(2, reordered[1]), (3, reordered[0])] {
            assert!(step(pointer(finger, true, rect.center()), &reordered, None).is_empty());
            assert_eq!(step(pointer(finger, false, rect.center()), &reordered, None), vec![id]);
        }
    }
}

#[test]
fn m51d_bluetooth_keeps_unmoved_row_through_nonempty_scan_refresh() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440., 300.));
    let a = Id::unique(("same-name stable", 1_u8, "Connect"));
    let b = Id::unique(("same-name stable", 2_u8, "Pair"));
    let promoted = Id::unique(("same-name stable", 2_u8, "Disconnect"));
    let c = Id::unique(("same-name stable", 3_u8, "Pair"));
    let anchor = Rect::from_min_size(egui::pos2(28., 35.), egui::vec2(270., 48.));
    let second = anchor.translate(egui::vec2(0., 62.));
    let third = second.translate(egui::vec2(0., 62.));
    let before = [(a, anchor), (b, second), (c, third)];
    let after = [(a, anchor), (c, second), (promoted, third)];
    let ctx = egui::Context::default();
    ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
    let step = |rows: &[(Id, Rect)], events| {
        let mut receipts = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(pane), events, ..Default::default() },
            |ui| {
                for &(id, rect) in rows {
                    let _hit = ui.interact(rect, id, egui::Sense::click());
                    if current_row_release(ui, id, rect, pane, true) {
                        receipts.push(id);
                    }
                }
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
        receipts
    };
    let touch = |finger, phase, pos| vec![
        Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(finger), phase, pos, force: None,
        },
        Event::PointerButton {
            pos, button: PointerButton::Primary, pressed: phase == TouchPhase::Start,
            modifiers: Modifiers::NONE,
        },
    ];
    assert!(step(&before, vec![]).is_empty());
    assert!(step(&before, touch(1, TouchPhase::Start, anchor.center())).is_empty());
    assert_eq!(step(&after, touch(1, TouchPhase::End, anchor.center())), vec![a]);
    assert!(step(&after, touch(2, TouchPhase::Start, second.center())).is_empty());
    assert!(step(&before, touch(2, TouchPhase::End, second.center())).is_empty());
    assert!(step(&before, touch(3, TouchPhase::Start, third.center())).is_empty());
    assert_eq!(step(&before, touch(3, TouchPhase::End, third.center())), vec![c]);
}

#[test]
fn m51d_bluetooth_committed_reordered_paint_owns_next_fast_tap() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420., 300.));
    let top = Rect::from_min_size(egui::pos2(24., 44.), egui::vec2(280., 52.));
    let bottom = top.translate(egui::vec2(0., 68.));
    let a = Id::unique(("same label, first device", "Connect"));
    let b = Id::unique(("same label, second device", "Pair"));
    let connected = Id::unique(("same label, second device", "Disconnect"));
    let before = [(a, top), (b, bottom)];
    let after = [(connected, top), (a, bottom)];
    let ctx = egui::Context::default();
    ctx.options_mut(|opt| opt.max_passes = 2.try_into().unwrap());
    let mut twice = ctx.run_ui(
        egui::RawInput { focused: true, screen_rect: Some(pane), ..Default::default() },
        |ui| {
            let pass = ui.ctx().current_pass_index();
            for (row, rect) in if pass == 0 { before } else { after } {
                assert!(!current_row_release(ui, row, rect, pane, true));
            }
            if pass == 0 {
                ui.ctx().request_discard("latest Bluetooth scan changes row positions");
            }
        },
    );
    let completed_passes = twice.platform_output.num_completed_passes;
    crate::test_textures::finish_frame(&ctx, &mut twice);
    assert_eq!(completed_passes, 2);
    let pos = top.center();
    let mut events = vec![Event::PointerMoved(pos)];
    for phase in [TouchPhase::Start, TouchPhase::End] {
        events.push(Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None,
        });
        events.push(Event::PointerButton {
            pos, button: PointerButton::Primary, pressed: phase == TouchPhase::Start,
            modifiers: Modifiers::NONE,
        });
    }
    let mut receipts = Vec::new();
    let mut next = ctx.run_ui(
        egui::RawInput { focused: true, screen_rect: Some(pane), events, ..Default::default() },
        |ui| {
            for (row, rect) in after {
                if current_row_release(ui, row, rect, pane, true) {
                    receipts.push(row);
                }
            }
        },
    );
    crate::test_textures::finish_frame(&ctx, &mut next);
    assert_eq!(receipts, vec![connected], "the genuinely shown row can receive a fresh tap");
}

#[test]
fn m53w_bluetooth_mixed_pad_contact_keeps_identity_and_fresh_focus() {
    use super::dropdowns::{W21BodyInput, W21BodyActivation as Activation};
    use super::super::focus::Dir;
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480., 340.));
    let refresh = Id::unique(("bp-set-row", BLUETOOTH, "fixture-refresh"));
    // These are opaque exact tickets like BtRowTicket::id: same display
    // names do not make two devices, or two publications, interchangeable.
    let a = Id::unique(("bp-set-row", BLUETOOTH, "synthetic-ticket-a"));
    let renewed_a = Id::unique(("bp-set-row", BLUETOOTH, "synthetic-ticket-a-renewed"));
    let b = Id::unique(("bp-set-row", BLUETOOTH, "synthetic-ticket-b"));
    let r = Rect::from_min_size(egui::pos2(24., 24.), egui::vec2(300., 50.));
    let top = r.translate(egui::vec2(0., 64.));
    let bottom = top.translate(egui::vec2(0., 64.));
    let before = [(refresh, r), (a, top), (b, bottom)];
    for (native, surviving) in [(false, Some(a)), (true, Some(a)),
        (false, Some(renewed_a)), (true, Some(renewed_a)), (false, None), (true, None)] {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        focus.current = Some(a);
        let mut after = vec![(refresh, r), (b, top)];
        if let Some(id) = surviving { after.push((id, bottom)); }
        let touch = |finger, pressed, pos| {
            let mut events = vec![Event::PointerMoved(pos)];
            if native {
                events.push(Event::Touch {
                    device_id: TouchDeviceId(1), id: TouchId(finger), pos, force: None,
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                });
            }
            events.push(Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            });
            events
        };
        let mut step = |rows: &[(Id, Rect)], events, dir, press, rebind: Option<Id>| {
            let mut admitted = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(pane), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, press);
                // Owner projection is separate from contact authority. A new
                // semantic ID may be focused only after old A is retired.
                // The actual system.rs focus projection is tested independently.
                if let Some(id) = rebind {
                    focus.take_press();
                    focus.retire_drawer_pointer_for_repaint();
                    focus.redirect_direction(id);
                }
                let body = W21BodyInput {
                    native: true, active: true, scrolling: false,
                    direction: dir, clip: pane, reveal: std::cell::Cell::new(None),
                };
                for &(id, rect) in rows {
                    let hit = body.focus_item(&mut focus, ui, id, rect, pane);
                    let released = current_row_release(ui, id, rect, pane, true);
                    let clicked = hit.response.as_ref()
                        .is_some_and(|r| r.clicked_by(PointerButton::Primary));
                    let activation = body.activate(ui, id, &hit, rect, Some(rect));
                    // Exact Settings Bluetooth dispatch gate; no actual act.
                    if (!clicked || released) && activation != Activation::None {
                        admitted.push((id, activation));
                    }
                }
                focus.end(&[refresh], refresh);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (admitted, focus.current)
        };
        assert_eq!(step(&before, vec![], None, false, None), (vec![], Some(a)));
        assert!(step(&before, touch(1, true, top.center()), None, false, None).0.is_empty());
        // Pad confirmation arrives while the finger is still down, then the
        // scan replaces the row under that finger; neither can become B.
        assert!(step(&before, vec![], None, true, None).0.is_empty());
        let expected = surviving.unwrap_or(refresh);
        let old_up = step(&after, touch(1, false, top.center()), None, true,
            (surviving != Some(a)).then_some(expected));
        assert!(old_up.0.is_empty(), "old touch/pad edge selected a replacement: {native} {surviving:?}");
        // After gesture retirement the actual surviving row or safe Refresh
        // must remain logically reachable. The projection is only focus.
        assert_eq!(old_up.1, Some(expected));
        assert_eq!(step(&after, vec![], None, false, None), (vec![], Some(expected)));
        assert_eq!(step(&after, vec![], None, true, None).0, vec![(expected, Activation::Confirm)]);
        assert!(step(&after, vec![], None, false, None).0.is_empty());
        // A fresh touch on the now-present B can activate only B once.
        assert!(step(&after, touch(2, true, top.center()), None, false, None).0.is_empty());
        assert_eq!(step(&after, touch(2, false, top.center()), None, false, None).0,
            vec![(b, Activation::Pointer)]);
        assert!(step(&after, vec![], None, false, None).0.is_empty());
        let dir = if surviving.is_some() { Dir::Down } else { Dir::Up };
        assert_eq!(step(&after, vec![], Some(dir), false, None), (vec![], Some(expected)));
        assert_eq!(step(&after, vec![], None, true, None).0, vec![(expected, Activation::Confirm)]);
    }
}

#[test]
fn m56d_bluetooth_mixed_tiles_focus_loss_and_scroll_keep_only_fresh_action() {
    use egui::{Event, Modifiers, PointerButton, RawInput, TouchDeviceId, TouchId, TouchPhase, pos2, vec2};
    let pane = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 410.0));
    // Fixture only: the parent owns measured text, radio toggle and actual
    // device action. These opaque row IDs represent its device tickets.
    let headset = Id::unique(("synthetic headset", "Disconnect", 1u64));
    let controller = Id::unique(("synthetic controller", "Connect", 2u64));
    let pairing = Id::unique(("synthetic controller", "Pair", 3u64));
    let resolved = Id::unique(("synthetic controller", "Disconnect", 4u64));
    let h = Rect::from_min_size(pos2(28.0, 32.0), vec2(420.0, 92.0));
    let c = Rect::from_min_size(pos2(28.0, 140.0), vec2(420.0, 108.0));
    let p = Rect::from_min_size(pos2(28.0, 264.0), vec2(420.0, 80.0));
    let before = [(headset, h, true), (controller, c, true), (pairing, p, false)];
    let pending = [(headset, h, true), (controller, c, false), (pairing, p, false)];
    let after = [(headset, h, true), (resolved, c, true), (pairing, p, false)];
    let clipped = pane.with_min_y(h.center().y);
    let moved = [(headset, h.translate(vec2(0.0, -44.0)), true),
        (resolved, c.translate(vec2(0.0, -44.0)), true),
        (pairing, p.translate(vec2(0.0, -44.0)), false)];
    for (native, dpi) in [(false, 1.0), (true, 1.0), (false, 1.5), (true, 1.5)] {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let make = |finger, pressed, pos| {
            let mut events = vec![Event::PointerMoved(pos)];
            if native {
                events.push(Event::Touch {
                    device_id: TouchDeviceId(1), id: TouchId(finger),
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                    pos, force: None,
                });
            }
            events.push(Event::PointerButton { pos, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE });
            events
        };
        let mut step = |rows: &[(Id, Rect, bool)], clip: Rect, focused: bool,
                        viewport_focused: bool, minimized: bool, events: Vec<Event>| {
            let mut raw = RawInput { focused, screen_rect: Some(pane), events, ..Default::default() };
            let viewport = raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            viewport.native_pixels_per_point = Some(dpi);
            viewport.focused = Some(viewport_focused);
            viewport.minimized = Some(minimized);
            let mut receipts = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                assert_eq!(ui.ctx().pixels_per_point(), dpi);
                for &(id, rect, eligible) in rows {
                    let _ = ui.interact(rect, id, egui::Sense::click());
                    if current_row_release(ui, id, rect, clip, eligible) {
                        receipts.push(id);
                    }
                }
            });
            textures.finish(&mut out);
            receipts
        };
        // Begin while controller is eligible; background connection state
        // makes that row unavailable independently of the connected headset.
        assert!(step(&before, pane, true, true, false, vec![]).is_empty());
        assert!(step(&before, pane, true, true, false, make(1, true, c.center())).is_empty());
        assert!(step(&pending, pane, true, true, false, vec![]).is_empty());
        assert!(step(&pending, pane, true, true, false, make(1, false, c.center())).is_empty());
        assert!(step(&pending, pane, true, true, false, make(2, true, p.center())).is_empty());
        assert!(step(&pending, pane, true, true, false, make(2, false, p.center())).is_empty());
        assert!(step(&pending, pane, true, true, false, make(3, true, h.center())).is_empty());
        assert_eq!(step(&pending, pane, true, true, false, make(3, false, h.center())), vec![headset]);

        // The same headset remains on screen while viewport focus is lost
        // (no release event). Neither a later up nor a held minimized frame
        // may transfer the old contact to a restored row.
        assert!(step(&after, pane, true, true, false, make(4, true, h.center())).is_empty());
        assert!(step(&after, pane, false, false, false, vec![]).is_empty());
        assert!(step(&after, pane, true, true, false, make(4, false, h.center())).is_empty());
        assert!(step(&after, pane, true, true, false, make(5, true, c.center())).is_empty());
        assert!(step(&after, pane, true, true, true, vec![]).is_empty());
        assert!(step(&after, pane, true, true, false, make(5, false, c.center())).is_empty());

        // A scrolled/clipped long row cannot activate from its old hit point.
        assert!(step(&after, pane, true, true, false, make(6, true, h.center())).is_empty());
        assert!(step(&moved, clipped, true, true, false, make(6, false, h.center())).is_empty());
        assert!(step(&moved, clipped, true, true, false, make(7, true, moved[1].1.center())).is_empty());
        assert_eq!(step(&moved, clipped, true, true, false, make(7, false, moved[1].1.center())), vec![resolved]);
        assert!(step(&moved, clipped, true, true, false, vec![]).is_empty());
    }
}
