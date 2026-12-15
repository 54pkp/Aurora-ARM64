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
        assert_eq!(pack, Battery::Present { percent: Some(8), charge: expected });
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
            Battery::Present { percent: None, charge: Charge::Unknown }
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
        assert_eq!(battery(extra), Battery::Present { percent: pct, charge: Charge::Unknown });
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
        Battery::Present { percent: None, charge: Charge::Discharging }
    );
    let samples = [
        None,
        Some(absent.as_str()),
        Some(peripheral.as_str()),
        Some(broken.as_str()),
        Some(unscoped),
        Some(system.as_str()),
    ];
    let expected = Battery::Present { percent: Some(72), charge: Charge::Discharging };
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
    let expected = Battery::Present { percent: None, charge: Charge::Stopped };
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
        Health { battery: Battery::Present { percent: Some(90), charge: Charge::Charging }, ..Default::default() };
    health.apply(&mut status);
    assert_eq!(status.battery_percent, Some(90));
    assert!(status.battery_charging);
    for battery in [Battery::Unknown, Battery::Absent] {
        health.battery = battery;
        health.apply(&mut status);
        assert_eq!(status.battery_percent, None);
        assert!(!status.battery_charging);
    }
    health.battery = Battery::Present { percent: Some(0), charge: Charge::Discharging };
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
    assert_eq!(supplies([Some(a), Some(b)]), Battery::Present { percent: None, charge: Charge::Unknown });
    let fixed = format!("{a}\nPOWER_SUPPLY_ENERGY_FULL=0\nPOWER_SUPPLY_CHARGE_NOW=3");
    assert_eq!(supplies([Some(fixed.as_str())]), Battery::Present { percent: Some(30), charge: Charge::Unknown });
}
