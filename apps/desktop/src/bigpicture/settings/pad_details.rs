//! Read-only pages inside the existing controller settings list.
use super::{Row, choice, step_act, step_index};
use client::{ConnectionKind, ControllerFamily, DetectedController, FamilyToggles};
use egui::{Context, Id};
use i18n::t;

pub(super) fn is_sysfs(backend: &str) -> bool {
    backend.trim().eq_ignore_ascii_case("sysfs")
}

// A sysfs row describes hardware, not an independent input stream.
pub(super) fn addressable(pads: &[DetectedController], pad: &DetectedController) -> bool {
    let id = pad.id.trim();
    !is_sysfs(pad.backend) && !pad.backend.trim().is_empty() && !id.is_empty()
        && pads.iter().filter(|other| !is_sysfs(other.backend) && other.id.trim() == id).count() == 1
}

fn family_label(pad: &DetectedController) -> &'static str {
    match pad.family {
        ControllerFamily::Generic => t!("Generic"),
        other => other.label(),
    }
}

pub(super) fn controller_label(pad: &DetectedController) -> String {
    let raw = &pad.name;
    let clean: String = raw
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
        .chars()
        .take(80)
        .collect::<String>()
        .trim_end()
        .to_owned();
    if clean.is_empty() { family_label(pad).to_owned() } else { clean }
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
    let connection = match pad.connection {
        ConnectionKind::Wired => t!("Wired"),
        ConnectionKind::Wireless => t!("Wireless"),
        ConnectionKind::Unknown => t!("Unknown"),
    };
    let status = if !unique {
        t!("Input unavailable")
    } else if families.is_enabled(pad.family) {
        t!("Steam Input allowed for this type")
    } else {
        t!("Steam Input off for this type")
    };
    let transport = safe_transport(pad);
    let (caps_value, caps_note) = capabilities_page(pad, unique);
    let name = controller_label(pad);
    // Keep stable IDs across order changes. Ambiguous rows use a separate namespace.
    let key = if unique { format!("ctrl-detail-{}", pad.id.trim()) } else { format!("ctrl-info-{index}") };
    pages(ctx, key, &format!("#{} · {}", index + 1, name), &[
        (connection, &transport),
        (family, status),
        (&caps_value, &caps_note),
        (&format!("#{}", index + 1), t!("Detection order only. Game order unknown.")),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
