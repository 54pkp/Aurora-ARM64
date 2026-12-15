use super::*;

#[test]
fn minute_boundary_is_recomputed_across_midnight() {
    assert_eq!(minute_at(86399), (1439, 1));
    assert_eq!(minute_at(86400), (1440, 60));
}

#[test]
fn bounded_retry_is_not_an_idle_timer() {
    let start = Instant::now();
    let mut refresh = Refresh::default();
    assert!(refresh.due(start));
    refresh.finish(start, true);
    assert_eq!(refresh.retry_after(start), Some(Duration::from_secs(3)));
    assert!(!refresh.due(start + Duration::from_secs(2)));
    let next = start + Duration::from_secs(3);
    assert!(refresh.due(next));
    refresh.finish(next, true);
    assert_eq!(refresh.retry_after(next), None);
    assert!(!refresh.due(next + Duration::from_secs(14)));
    assert!(refresh.due(next + Duration::from_secs(15)));
    let normal = next + Duration::from_secs(15);
    refresh.finish(normal, true);
    assert_eq!(refresh.retry_after(normal), None);
    refresh.finish(normal, false);
    refresh.finish(normal, true);
    assert_eq!(refresh.retry_after(normal), Some(Duration::from_secs(3)));
    refresh.finish(next, false);
    assert_eq!(refresh.retry_after(next), None);
}

const BASE: &str =
    "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=1\n";

fn battery(s: &str) -> Battery {
    let full = format!("{BASE}{s}");
    supplies([Some(full.as_str())])
}

#[test]
fn flash_is_reserved_for_charging_including_low_percent() {
    for (text, expected, bolt) in [
        ("Not charging", Charge::Stopped, false),
        ("Charging", Charge::Charging, true),
        ("Full", Charge::Full, false),
        ("Unknown", Charge::Unknown, false),
        ("Discharging", Charge::Discharging, false),
        ("", Charge::Unknown, false),
    ] {
        let pack = battery(&format!("POWER_SUPPLY_STATUS={text}\nPOWER_SUPPLY_CAPACITY=8"));
        assert_eq!(pack, Battery::Present { percent: Some(8), charge: expected, details: Details::default() });
        let mut status = SystemStatus::default();
        Health { battery: pack, ..Default::default() }.apply(&mut status);
        assert_eq!(status.battery_charging, bolt);
        assert_eq!(status.battery_badge("!").unwrap().contains('!'), bolt);
        assert!(!status.battery_detail().is_empty());
    }
}

#[test]
fn unknown_absent_and_incomplete_levels_are_distinct() {
    let mut status = SystemStatus::default();
    for (pack, badge) in [
        (Battery::Unknown, Some("—%")),
        (Battery::Absent, None),
        (battery("POWER_SUPPLY_STATUS=Charging"), Some("! —%")),
        (battery("POWER_SUPPLY_CAPACITY=9"), Some("9% ?")),
    ] {
        Health { battery: pack, ..Default::default() }.apply(&mut status);
        assert_eq!(status.battery_badge("!").as_deref(), badge);
    }
}

#[test]
fn reject_invalid_values_and_fall_back_only_to_compatible_units() {
    for raw in ["-1", "101", "255", "65535", "nan", ""] {
        assert_eq!(
            battery(&format!("POWER_SUPPLY_CAPACITY={raw}")),
            Battery::Present { percent: None, charge: Charge::Unknown, details: Details::default() }
        );
    }
    for (extra, pct) in [
        ("POWER_SUPPLY_CAPACITY=0", Some(0)),
        ("POWER_SUPPLY_ENERGY_NOW=2\nPOWER_SUPPLY_ENERGY_FULL=3", Some(67)),
        ("POWER_SUPPLY_CHARGE_NOW=18446744073709551615\nPOWER_SUPPLY_CHARGE_FULL=18446744073709551615", Some(100)),
        ("POWER_SUPPLY_CHARGE_NOW=1\nPOWER_SUPPLY_CHARGE_FULL=0", None),
        ("POWER_SUPPLY_ENERGY_NOW=5\nPOWER_SUPPLY_ENERGY_FULL=4", None),
        ("POWER_SUPPLY_ENERGY_NOW=1\nPOWER_SUPPLY_CHARGE_FULL=4", None),
        ("POWER_SUPPLY_ENERGY_NOW=1\nPOWER_SUPPLY_ENERGY_FULL_DESIGN=4", None),
    ] {
        assert_eq!(battery(extra), Battery::Present { percent: pct, charge: Charge::Unknown, details: Details::default() });
    }
}

#[test]
fn peripheral_absent_and_malformed_entries_never_hide_a_valid_pack() {
    let system = format!("{BASE}POWER_SUPPLY_CAPACITY=72\nPOWER_SUPPLY_STATUS=Discharging");
    let peripheral = system.replace("System", "Device").replace("72", "90");
    let absent = system.replace("PRESENT=1", "PRESENT=0").replace("72", "100");
    let broken = system.replace("72", "bad");
    let unscoped = "POWER_SUPPLY_NAME=hid\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CAPACITY=8";
    assert_eq!(
        supplies([Some(unscoped), Some(broken.as_str())]),
        Battery::Present { percent: None, charge: Charge::Discharging, details: Details::default() }
    );
    let samples = [
        None,
        Some(absent.as_str()),
        Some(peripheral.as_str()),
        Some(broken.as_str()),
        Some(unscoped),
        Some(system.as_str()),
    ];
    let expected = Battery::Present { percent: Some(72), charge: Charge::Discharging, details: Details::default() };
    assert_eq!(supplies(samples), expected);
    assert_eq!(supplies(samples.into_iter().rev()), expected);
    assert_eq!(supplies([Some(absent.as_str()), Some(peripheral.as_str())]), Battery::Absent);
    assert_eq!(supplies([None]), Battery::Unknown);
    let conflicting = system.replace("72", "73");
    assert_eq!(supplies([Some(system.as_str()), Some(conflicting.as_str())]), Battery::Unknown);
}

#[test]
fn wifi_is_not_inferred_from_any_other_connection() {
    for (text, result) in [
        ("ethernet:connected\nwifi:disconnected", Wifi::Disconnected),
        ("wifi:connected (externally)\nwifi:disconnected", Wifi::Connected),
        ("wifi:unavailable", Wifi::Unavailable),
        ("wifi:connecting (configuring)", Wifi::Connecting),
        ("wifi-p2p:connected\nloopback:connected", Wifi::Unknown),
        ("wifi:unmanaged", Wifi::Unknown),
        ("", Wifi::Unknown),
    ] {
        assert_eq!(wifi(text), result);
    }
}

#[test]
fn system_scope_wins_even_if_only_the_other_pack_reports_a_level() {
    let system = "POWER_SUPPLY_NAME=main\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\n\
                  POWER_SUPPLY_STATUS=Not charging\nPOWER_SUPPLY_CAPACITY=invalid";
    let other = "POWER_SUPPLY_NAME=BAT0\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CAPACITY=99\n\
                 POWER_SUPPLY_STATUS=Charging";
    let expected = Battery::Present { percent: None, charge: Charge::Stopped, details: Details::default() };
    for pair in [[system, other], [other, system]] {
        assert_eq!(supplies(pair.map(Some)), expected);
    }
}

#[test]
fn unverified_nonstandard_pack_never_supplies_the_system_badge() {
    for scope in ["", "POWER_SUPPLY_SCOPE=Unknown\n"] {
        for name in ["hid_gamepad", "earbuds", "battery-case", "BAT0-hid"] {
            let row = format!(
                "POWER_SUPPLY_NAME={name}\nPOWER_SUPPLY_TYPE=Battery\n{scope}\
                 POWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_CAPACITY=100\nPOWER_SUPPLY_STATUS=Charging"
            );
            assert_eq!(supplies([Some(row.as_str())]), Battery::Unknown, "{name} {scope}");
        }
    }
    let no_name = "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CAPACITY=90";
    assert_eq!(supplies([Some(no_name)]), Battery::Unknown);
}

#[test]
fn explicit_device_or_absent_overrides_a_familiar_pack_name() {
    let device = "POWER_SUPPLY_NAME=BAT0\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=Device\n\
                  POWER_SUPPLY_CAPACITY=85\nPOWER_SUPPLY_STATUS=Charging";
    let absent = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\n\
                  POWER_SUPPLY_PRESENT=0\nPOWER_SUPPLY_CAPACITY=100";
    assert_eq!(supplies([Some(device), Some(absent)]), Battery::Absent);
    assert_eq!(supplies([Some(device), None, Some(absent)]), Battery::Unknown);
    for bad in ["2", "unknown", "-1"] {
        let malformed = absent.replace("PRESENT=0", &format!("PRESENT={bad}"));
        assert_eq!(supplies([Some(malformed.as_str())]), Battery::Unknown);
    }
}

#[test]
fn discordant_equal_rank_charge_states_stay_unknown_in_any_order() {
    let a = "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_NAME=main_a\nPOWER_SUPPLY_SCOPE=System\n\
             POWER_SUPPLY_CAPACITY=41\nPOWER_SUPPLY_STATUS=Charging";
    let b = a.replace("main_a", "main_b").replace("Charging", "Discharging");
    let b = b.as_str();
    for rows in [[a, a, b], [a, b, a], [b, a, a]] {
        assert_eq!(supplies(rows.map(Some)), Battery::Unknown);
    }
}

#[test]
fn failed_sample_clears_old_level_and_bolt_and_recovery_can_report_zero() {
    let mut status = SystemStatus::default();
    let mut health =
        Health { battery: Battery::Present { percent: Some(90), charge: Charge::Charging, details: Details::default() }, ..Default::default() };
    health.apply(&mut status);
    assert_eq!(status.battery_percent, Some(90));
    assert!(status.battery_charging);
    for battery in [Battery::Unknown, Battery::Absent] {
        health.battery = battery;
        health.apply(&mut status);
        assert_eq!(status.battery_percent, None);
        assert!(!status.battery_charging);
    }
    health.battery = Battery::Present { percent: Some(0), charge: Charge::Discharging, details: Details::default() };
    health.apply(&mut status);
    assert_eq!(status.battery_percent, Some(0));
    assert!(!status.battery_charging);
}

#[test]
fn ratio_fallback_never_combines_two_batteries_or_two_units() {
    let a = "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_NAME=primary_a\nPOWER_SUPPLY_SCOPE=System\n\
             POWER_SUPPLY_ENERGY_NOW=9\nPOWER_SUPPLY_CHARGE_FULL=10";
    let b = "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_NAME=primary_b\nPOWER_SUPPLY_SCOPE=System\n\
             POWER_SUPPLY_ENERGY_FULL=10\nPOWER_SUPPLY_CHARGE_NOW=9";
    assert_eq!(supplies([Some(a), Some(b)]), Battery::Present { percent: None, charge: Charge::Unknown, details: Details::default() });
    let fixed = format!("{a}\nPOWER_SUPPLY_ENERGY_FULL=0\nPOWER_SUPPLY_CHARGE_NOW=3");
    assert_eq!(supplies([Some(fixed.as_str())]), Battery::Present { percent: Some(30), charge: Charge::Unknown, details: Details::default() });
}

fn sample_status(text: &str) -> SystemStatus {
    let mut status = SystemStatus::default();
    Health { battery: battery(text), wifi: Wifi::Connected }.apply(&mut status);
    status
}

#[test]
fn usable_percentage_honors_the_empty_point_without_crossing_units() {
    for key in ["ENERGY", "CHARGE"] {
        for (n, b, d, want) in [
            (60, 20, 100, Some(50)),
            (20, 20, 100, Some(0)),
            (19, 20, 100, None),
            (21, 20, 20, None),
            (21, 23, 20, None),
            (21, 20, 220, Some(1)),
            (21, 20, 221, Some(0)),
        ] {
            let sample =
                format!("POWER_SUPPLY_{key}_EMPTY={b}\nPOWER_SUPPLY_{key}_NOW={n}\nPOWER_SUPPLY_{key}_FULL={d}");
            assert_eq!(sample_status(&sample).battery_percent, want);
        }
    }
    let invalid = "POWER_SUPPLY_CHARGE_EMPTY=-1\nPOWER_SUPPLY_CHARGE_NOW=44\nPOWER_SUPPLY_CHARGE_FULL=50";
    assert_eq!(sample_status(invalid).battery_percent, None);
    assert_eq!(sample_status(&format!("{invalid}\nPOWER_SUPPLY_CAPACITY=42")).battery_percent, Some(42));
}

#[test]
fn conflicting_fields_do_not_grant_a_charging_bolt_or_valid_presence() {
    for (a, b) in [("Charging", "Discharging"), ("Discharging", "Charging")] {
        let text = format!(
            "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_STATUS={a}\nPOWER_SUPPLY_STATUS={b}\nPOWER_SUPPLY_CAPACITY=28"
        );
        let sys = sample_status(&text);
        assert!(!sys.battery_charging);
        assert_eq!(sys.battery_percent, Some(28));
    }
    assert_eq!(battery("POWER_SUPPLY_PRESENT=0"), Battery::Unknown);
    assert_eq!(supplies([Some("POWER_SUPPLY_TYPE=Unknown")]), Battery::Unknown);
    assert_eq!(battery("POWER_SUPPLY_NAME=other"), Battery::Unknown);
}

#[test]
fn driver_time_is_directional_and_temperature_uses_tenths() {
    let data = "POWER_SUPPLY_TEMP=-3\nPOWER_SUPPLY_TIME_TO_EMPTY_AVG=120\nPOWER_SUPPLY_TIME_TO_FULL_NOW=300";
    let read = |v: &str| sample_status(&format!("POWER_SUPPLY_STATUS={v}\n{data}")).battery_detail();
    for v in ["Charging", "Discharging", "Full", "Unknown", "Not charging"] {
        let text = read(v);
        assert!(text.contains("-0.3 °C"));
        assert_eq!(text.contains(&t!("{n} min", n = 2)), v == "Discharging");
        assert_eq!(text.contains(&t!("{n} min", n = 5)), v == "Charging");
    }
}

#[test]
fn fault_does_not_look_like_normal_charging() {
    for health in ["Dead", "Cold", "Overheat", "Over voltage", "Unspecified failure"] {
        let sys = sample_status(&format!(
            "POWER_SUPPLY_CAPACITY=8\nPOWER_SUPPLY_HEALTH={health}\nPOWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_TIME_TO_FULL_AVG=300"
        ));
        assert!(sys.battery_charging);
        assert_eq!(sys.battery_badge("bolt").as_deref(), Some("! 8%"));
        assert!(!sys.battery_detail().contains(&t!("{n} min", n = 5)));
    }
}
#[test]
fn low_level_hint_and_missing_detail_do_not_change_retry_policy() {
    for (pct, low) in [(0, true), (15, true), (16, false), (90, false)] {
        let s = sample_status(&format!("POWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_CAPACITY={pct}"));
        assert_eq!(s.battery_alert(), low);
        assert!(!s.health.incomplete());
        assert!(s.battery_badge("bolt").unwrap().contains("bolt"));
    }
    let sys = sample_status("POWER_SUPPLY_CAPACITY_LEVEL=Critical\nPOWER_SUPPLY_STATUS=Discharging");
    assert!(sys.battery_alert());
    assert_eq!(sys.battery_percent, None);
    assert!(sys.health.incomplete());
}

#[test]
fn invalid_estimates_and_temperatures_do_not_leak_or_invent_health() {
    for invalid in ["0", "-1", "65535", "2147483647", "4294967295", "invalid"] {
        let text = format!(
            "POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_TIME_TO_EMPTY_AVG={invalid}\nPOWER_SUPPLY_TEMP=32000\nPOWER_SUPPLY_HEALTH=Unknown"
        );
        let pack = battery(&text);
        assert!(matches!(pack,Battery::Present{details,..} if details==Details::default()));
    }
    let detail=sample_status("POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_TIME_TO_EMPTY_AVG=0\nPOWER_SUPPLY_TIME_TO_EMPTY_NOW=18\nPOWER_SUPPLY_TEMP=327").battery_detail();
    assert!(detail.contains(t!("Under a minute left")));
    assert!(detail.contains("32.7 °C"));
    let mut sys = sample_status("POWER_SUPPLY_HEALTH=Cold\nPOWER_SUPPLY_TEMP=-90");
    Health::default().apply(&mut sys);
    assert!(!sys.battery_alert());
    assert!(!sys.battery_detail().contains("°C"));
}

#[test]
fn secondary_pack_cannot_supply_missing_metrics_or_erase_agreed_charge() {
    let main = format!("{BASE}POWER_SUPPLY_CAPACITY=52\nPOWER_SUPPLY_STATUS=Discharging");
    let other = main.replace("NAME=battery", "NAME=secondary") + "\nPOWER_SUPPLY_TEMP=321";
    let same_rank = main.clone() + "\nPOWER_SUPPLY_TEMP=300";
    let expected = battery("POWER_SUPPLY_CAPACITY=52\nPOWER_SUPPLY_STATUS=Discharging");
    for b in [&other, &same_rank] {
        for pair in [[main.as_str(), b.as_str()], [b.as_str(), main.as_str()]] {
            assert_eq!(supplies(pair.map(Some)), expected);
        }
    }
}

#[test]
fn rounding_does_not_invent_full_or_drop_low_charge_status() {
    let s = sample_status("POWER_SUPPLY_ENERGY_NOW=199\nPOWER_SUPPLY_ENERGY_FULL=200\nPOWER_SUPPLY_STATUS=Charging");
    assert_eq!(s.battery_percent, Some(100));
    assert!(s.battery_charging);
    assert!(s.battery_detail().contains(t!("Charging")));
    let low = sample_status("POWER_SUPPLY_CAPACITY_LEVEL=Low\nPOWER_SUPPLY_STATUS=Charging");
    assert!(low.battery_alert());
    assert_eq!(low.battery_badge("bolt").as_deref(), Some("bolt —%"));
}
