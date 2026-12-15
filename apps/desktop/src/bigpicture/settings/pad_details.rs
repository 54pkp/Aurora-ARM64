//! Read-only pages inside the existing controller settings list.
use super::{Row, choice, step_act, step_index};
use client::{ConnectionKind, ControllerFamily, DetectedController, FamilyToggles};
use egui::{Context, Id};
use i18n::t;

// Keep just a page index in egui memory. Always rebuild the values from
// the current snapshot. No subscriptions, device probes or preference writes.
fn pages(ctx: &Context, key: String, label: &str, entries: &[(&str, &str)]) -> Row {
    let id = Id::unique(("bp-controller-detail", &key));
    let count = entries.len();
    let index = ctx.data(|data| data.get_temp::<usize>(id)).unwrap_or(0).min(count - 1);
    let (value, note) = entries[index];
    choice(
        key, label, note, value.to_owned(), index == 0, index + 1 == count,
        step_act(move |_, _, ctx, delta| {
            let next = step_index(count, index, delta, delta > 1);
            ctx.data_mut(|data| data.insert_temp(id, next));
            ctx.request_repaint();
        }),
    )
}

pub(super) fn shortcuts(ctx: &Context, swap: bool) -> Row {
    let quick = match (swap, cfg!(all(target_os = "linux", target_arch = "aarch64"))) {
        (true, true) => "Guide + A / B",
        (true, false) => "Guide + B",
        (false, _) => "Guide + A",
    };
    pages(ctx, "ctrl-shortcuts".into(), t!("Launcher shortcuts"), &[
        ("Guide", t!("Menu")),
        (quick, t!("Quick Access")),
        ("Guide + X", t!("On-screen keyboard")),
    ])
}

pub(super) fn device(ctx: &Context, index: usize, pad: &DetectedController, families: &FamilyToggles) -> Row {
    let family = match pad.family {
        ControllerFamily::Generic => t!("Generic"),
        other => other.label(),
    };
    let connection = match pad.connection {
        ConnectionKind::Wired => t!("Wired"),
        ConnectionKind::Wireless => t!("Wireless"),
        ConnectionKind::Unknown => t!("Unknown"),
    };
    let status = if pad.backend == "sysfs" {
        t!("Input unavailable")
    } else if families.is_enabled(pad.family) {
        t!("Steam Input allowed for this type")
    } else {
        t!("Steam Input off for this type")
    };
    let transport = match pad.battery_percent {
        _ if pad.backend == "sysfs" => t!("Input unavailable").to_owned(),
        Some(percent @ 0..=100) => format!("{} · {percent}%", pad.backend),
        _ => pad.backend.to_owned(),
    };
    pages(ctx, format!("ctrl-detail-{}", pad.id), &format!("#{} · {}", index + 1, pad.name), &[
        (connection, &transport),
        (family, status),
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
        let first = pad("a");
        let second = pad("b");
        let Row::Choice { key: a, .. } = device(&ctx, 0, &first, &cfg) else { panic!() };
        let Row::Choice { key: b, label, note, .. } = device(&ctx, 1, &second, &cfg) else { panic!() };
        assert_ne!(a, b);
        assert_eq!(label, "#2 · Twin");
        assert_eq!(note, "SDL3 · 0%");
        let Row::Choice { key, label, .. } = device(&ctx, 0, &second, &cfg) else { panic!() };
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
}
