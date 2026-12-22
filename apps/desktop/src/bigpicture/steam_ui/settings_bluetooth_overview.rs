//! Read-only projection of the last Bluetooth publication. The parent owns
//! all live controls, cache refresh, and navigation; this file only paints
//! anonymous counts and emits a Back action.

use std::time::{Duration, Instant};

use egui::{Id, Rangef, Rect, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpPalette, SpTypography};
use super::super::steam_ui::primitives;
use super::{BLUETOOTH, BluetoothProbeSnapshot};

pub(super) const ENTRY_KEY: &str = "bluetooth-device-overview";
const BACK_KEY: &str = "bluetooth-overview-back";

// A timestamp here is when Settings published the cache, not when BlueZ last
// saw each peripheral. The shorter RSSI window still describes *cached*
// signal evidence, not a live scan or a guarantee the peripheral is present.
pub(super) const CACHE_TTL: Duration = Duration::from_secs(6);
pub(super) const SIGNAL_TTL: Duration = Duration::from_secs(2);

pub(super) fn entry_id() -> Id {
    Id::unique(("bp-set-row", BLUETOOTH, ENTRY_KEY))
}

pub(super) fn back_id() -> Id {
    Id::unique(("bp-set-row", BLUETOOTH, BACK_KEY))
}

fn info_id(key: &'static str) -> Id {
    Id::unique(("bp-settings-bluetooth-overview", key))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DeviceOverview {
    pub paired: Option<usize>,
    pub nearby: Option<usize>,
    pub unknown: Option<usize>,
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
    if !cached.available || age >= CACHE_TTL {
        return DeviceOverview::default();
    }

    let soft = crate::bigpicture::system::bluez_manager::find_bluetooth_rfkill(&cached.rfkill)
        .is_some_and(|e| e.soft_blocked);
    let signal_recent = age < SIGNAL_TTL && cached.adapter.powered && !cached.adapter.hard_blocked && !soft;
    let (mut paired, mut nearby, mut unknown) = (0, 0, 0);
    for device in &cached.devices {
        // BlueZ list-only rows default to paired=false. That alone is not a
        // confirmed "unpaired" or "nearby" classification.
        #[cfg(any(test, target_os = "linux"))]
        let saw_signal = signal_recent && device.rssi.is_some_and(|rssi| rssi < 0);
        #[cfg(not(any(test, target_os = "linux")))]
        let saw_signal = {
            let _ = signal_recent;
            false
        };

        if device.paired {
            paired += 1;
        } else if saw_signal {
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
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit_clip = if active { clip } else { Rect::NOTHING };
    let p = ui.painter().with_clip_rect(clip);
    let row = |y: f32, height: f32| {
        Rect::from_min_max(
            pos2(span.min, y),
            pos2(span.max.max(span.min), y + paint::row_height(height, s)),
        )
    };
    let first = row(start_y, 48.0);
    let back = primitives::sp_row_action(
        ui,
        focus,
        back_id(),
        first,
        hit_clip,
        t!("Cached device overview"),
        None,
        Some(icons::CARET_LEFT),
        false,
        s,
    );
    let action = (active && back.activated).then_some(OverviewAction::Back);
    let mut y = first.bottom();
    for (key, label, value) in [
        ("paired", t!("Paired"), overview.paired),
        (
            "nearby",
            t!("Nearby (cached signal)"),
            overview.nearby,
        ),
        (
            "unknown",
            t!("Unclassified devices"),
            overview.unknown,
        ),
    ] {
        let width = (span.max - span.min - 24.0 * s).max(1.0);
        let text = value.map(|n| n.to_string()).unwrap_or_else(|| t!("Unknown").to_owned());
        let label_font = w::font_medium(SpTypography::FIELD_LABEL * s);
        let value_font = w::font(SpTypography::ACTIVITY_META * s);
        let value_top = 11.0 * s + super::network_details::wrapped_height(&p, label, label_font.clone(), width);
        let value_h = super::network_details::wrapped_height(&p, &text, value_font.clone(), width);
        let rect = row(y, 61.0_f32.max((value_top + value_h) / s + 7.0));
        y = rect.bottom();
        let hit = focus.item(ui, info_id(key), rect, hit_clip, place);
        let visible = rect.intersect(clip);
        if !visible.is_positive() {
            continue;
        }
        let painter = p.with_clip_rect(visible);
        if hit.focused {
            focus.hide_ring();
            painter.rect_filled(
                rect,
                primitives::corner_radius(4.0 * s),
                SpPalette::GREYNEUTRAL_8,
            );
        }
        let left = rect.left() + 12.0 * s;
        paint::wrapped(&painter, pos2(left, rect.top() + 7.0 * s),
            label, label_font, SpPalette::FIELD_LABEL, width, 2);
        paint::wrapped(&painter, pos2(left, rect.top() + value_top),
            &text, value_font, SpPalette::HIGH_EMPHASIS, width, 2);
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

    fn publication(now: Instant) -> (Instant, BluetoothProbeSnapshot) {
        let mut snapshot = BluetoothProbeSnapshot {
            available: true,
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
    fn m5_bluetooth_overview_classifies_only_one_recent_publication() {
        let now = Instant::now();
        let mut cache = publication(now);
        assert_eq!(
            project(Some(&cache), now),
            DeviceOverview {
                paired: Some(1),
                nearby: Some(1),
                unknown: Some(1)
            },
        );
        assert_eq!(
            project(Some(&cache), now + Duration::from_secs(3)),
            DeviceOverview {
                paired: Some(1),
                nearby: None,
                unknown: Some(2)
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
        assert_eq!(project(Some(&cache), now), DeviceOverview::default());
        cache.1.available = true;
        cache.1.devices.clear();
        assert_eq!(project(Some(&cache), now), DeviceOverview::default());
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
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 620.0));
        let mut focus = Focus::default();
        for (id, active, expected) in [
            (info_id("nearby"), true, None),
            (back_id(), false, None),
            (back_id(), true, Some(OverviewAction::Back)),
        ] {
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
                        1.0,
                        active,
                        Place::Page,
                        &overview,
                    ));
                    back_registered = focus.exists(back_id());
                },
            );
            let result = result.unwrap();
            assert_eq!(back_registered, active, "covered Steam child must leave the owner focus registry alone");
            assert_eq!(result.action, expected);
            assert!(result.next_y > 50.0 && result.next_y < screen.bottom());
            let mut anonymous_values = 0;
            out.textures_delta.clear();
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
