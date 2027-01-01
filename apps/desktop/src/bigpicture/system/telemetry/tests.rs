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
        ("Full", Charge::Full, true),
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
    Health { battery: battery(text), wifi: Wifi::Connected, ..Default::default() }.apply(&mut status);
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

#[test]
fn wifi_distinguishes_connected_ssid_signal_disconnected_rfkill_airplane_and_unavailable() {
    // Connected with escaped colon in SSID and valid signal (picks highest active signal).
    let active = "no:Neighbor:95\nyes:Home\\:5GHz:78\nyes:Backup\\\\Net:42\n";
    let (state, details) = resolve_wifi(Some("wifi:connected"), None, Some(active));
    assert_eq!(state, Wifi::Connected);
    assert_eq!(details.ssid.as_deref(), Some("Home:5GHz"));
    assert_eq!(details.signal, Some(78));
    assert!(!details.airplane_mode && !details.rfkill_blocked);
    let mut sys = SystemStatus::default();
    Health { wifi: state, wifi_details: details, ..Default::default() }.apply(&mut sys);
    assert_eq!(sys.wifi_detail(), format!("{} · Home:5GHz (78%)", t!("Connected")));

    // Connected when active AP query fails/times out gracefully keeps Connected without SSID/signal.
    let (state, details) = resolve_wifi(Some("wifi:connected (externally)"), None, None);
    assert_eq!(state, Wifi::Connected);
    assert_eq!(details, WifiDetails::default());

    // Hidden SSID and out-of-range/malformed signal are sanitized cleanly.
    assert_eq!(parse_active_wifi("yes::64\n"), (None, Some(64)));
    assert_eq!(parse_active_wifi("yes:Cafe\u{202e}Net:150\n"), (Some("CafeNet".into()), None));
    assert_eq!(parse_active_wifi("yes:Cafe:--\n"), (Some("Cafe".into()), None));

    // Disconnection does not reuse previously cached active AP rows.
    let rf_unblocked = "wlan unblocked unblocked\nbluetooth unblocked unblocked\n";
    let (state, details) = resolve_wifi(Some("wifi:disconnected"), Some(rf_unblocked), Some(active));
    assert_eq!(state, Wifi::Disconnected);
    assert_eq!(details, WifiDetails::default());
    Health { wifi: state, wifi_details: details, ..Default::default() }.apply(&mut sys);
    assert!(!sys.wifi_detail().contains("Home:5GHz"));
    assert_eq!(sys.header_wifi_readback(), (None, true));

    // Wi-Fi soft-blocked only (Bluetooth still unblocked -> NOT airplane mode).
    let rf_wifi_only = "wlan blocked unblocked\nbluetooth unblocked unblocked\n";
    let (state, details) = resolve_wifi(Some("wifi:unavailable"), Some(rf_wifi_only), None);
    assert_eq!(state, Wifi::Blocked);
    assert!(details.rfkill_blocked);
    assert!(!details.airplane_mode);

    // Airplane mode (all rfkill radios blocked), even if nmcli is unavailable.
    let rf_airplane = "wlan blocked unblocked\nbluetooth blocked unblocked\n";
    for nm in [Some("wifi:unavailable"), None] {
        let (state, details) = resolve_wifi(nm, Some(rf_airplane), None);
        assert_eq!(state, Wifi::Blocked);
        assert!(details.rfkill_blocked);
        assert!(details.airplane_mode);
    }

    // Hard-blocked Wi-Fi reports Unavailable with rfkill_blocked set.
    let rf_hard = "wlan unblocked blocked\nbluetooth unblocked unblocked\n";
    let (state, details) = resolve_wifi(Some("wifi:unavailable"), Some(rf_hard), None);
    assert_eq!(state, Wifi::Unavailable);
    assert!(details.rfkill_blocked);
    assert!(!details.airplane_mode);

    // No Wi-Fi rfkill device when other radios exist and nmcli has no wifi -> Unavailable.
    let (state, details) = resolve_wifi(Some("ethernet:connected"), Some("bluetooth unblocked unblocked\n"), None);
    assert_eq!(state, Wifi::Unavailable);
    assert!(!details.rfkill_blocked && !details.airplane_mode);

    // Both nmcli and rfkill unavailable -> telemetry unavailable (Unknown).
    let (state, details) = resolve_wifi(None, None, None);
    assert_eq!(state, Wifi::Unknown);
    assert_eq!(details, WifiDetails::default());
    assert!(Health { battery: Battery::Absent, wifi: state, ..Default::default() }.incomplete());

    // nmcli unavailable with unblocked rfkill stays Unknown (never fabricates Disconnected).
    let (state, _) = resolve_wifi(None, Some(rf_unblocked), None);
    assert_eq!(state, Wifi::Unknown);
}

#[test]
fn bluetooth_parses_powered_connected_devices_and_degrades_on_timeout_or_errors() {
    let show_on = "Controller AA:BB:CC:DD:EE:FF (public)\n\tName: odin\n\tPowered: yes\n";
    let show_off = "Controller AA:BB:CC:DD:EE:FF (public)\n\tPowered: no\n";
    let connected = concat!(
        "\x1b[0;94mDevice 11:22:33:44:55:66 DualSense Wireless Controller\x1b[0m\n",
        "Device 11:22:33:44:55:66 Duplicate Should Be Ignored\n",
        "Device AA:BB:CC:DD:EE:FF Sony\u{202e} WH-1000XM5\n",
        "Device not-a-mac Should Ignore Error Text\n",
        "Waiting to connect to bluetoothd...\n",
    );

    let bt = resolve_bluetooth(Some(show_on), None, Some(connected));
    assert_eq!(bt.power, BluetoothPower::On);
    assert_eq!(bt.connected_count(), 2);
    assert_eq!(bt.connected_devices, vec!["DualSense Wireless Controller", "Sony WH-1000XM5"]);
    let mut sys = SystemStatus::default();
    Health { bluetooth: bt, ..Default::default() }.apply(&mut sys);
    assert!(sys.bluetooth_detail().contains("DualSense Wireless Controller"));
    assert!(sys.bluetooth_detail().contains("(2)"));

    // Timeout / failure on `bluetoothctl devices Connected` degrades cleanly to 0 devices while keeping On.
    let bt_timeout = resolve_bluetooth(Some(show_on), None, None);
    assert_eq!(bt_timeout.power, BluetoothPower::On);
    assert_eq!(bt_timeout.connected_count(), 0);

    // Powered off or rfkill soft-blocked never leaks connected peripherals.
    let bt_off = resolve_bluetooth(Some(show_off), None, Some(connected));
    assert_eq!(bt_off.power, BluetoothPower::Off);
    assert_eq!(bt_off.connected_count(), 0);

    let bt_rfkill = resolve_bluetooth(Some(show_on), Some("bluetooth blocked unblocked\n"), Some(connected));
    assert_eq!(bt_rfkill.power, BluetoothPower::Off);
    assert_eq!(bt_rfkill.connected_count(), 0);

    // No default controller or hard-blocked -> Unavailable.
    assert_eq!(
        resolve_bluetooth(Some("No default controller available\n"), None, None).power,
        BluetoothPower::Unavailable
    );
    assert_eq!(
        resolve_bluetooth(None, Some("bluetooth unblocked blocked\n"), None).power,
        BluetoothPower::Unavailable
    );

    // D-Bus / bluetoothctl completely unavailable -> Unknown without hanging or fabricating devices.
    let bt_unknown = resolve_bluetooth(None, None, None);
    assert_eq!(bt_unknown.power, BluetoothPower::Unknown);
    assert_eq!(bt_unknown.connected_count(), 0);
}

#[test]
fn qcom_battmgr_power_wrap_guard_and_ac_only_battery_handling() {
    // Qualcomm qcom-battmgr-bat is recognized even without SCOPE=System.
    let qcom_discharging = concat!(
        "POWER_SUPPLY_NAME=qcom-battmgr-bat\n",
        "POWER_SUPPLY_TYPE=Battery\n",
        "POWER_SUPPLY_PRESENT=1\n",
        "POWER_SUPPLY_STATUS=Discharging\n",
        "POWER_SUPPLY_CAPACITY=84\n",
        "POWER_SUPPLY_POWER_NOW=12500000\n",
        "POWER_SUPPLY_TIME_TO_EMPTY_AVG=5400\n",
    );
    let mut sys = SystemStatus::default();
    Health { battery: supplies([Some(qcom_discharging)]), wifi: Wifi::Connected, ..Default::default() }
        .apply(&mut sys);
    assert_eq!(sys.battery_percent, Some(84));
    assert!(!sys.battery_charging);
    assert!(sys.battery_detail().contains("12.5 W"));
    assert!(sys.battery_detail().contains(&t!("{n} min", n = 90)));

    // Bogus unsigned 32-bit wrapped POWER_NOW and CURRENT_NOW values are rejected.
    for bogus in [
        "POWER_SUPPLY_POWER_NOW=4294967295",
        "POWER_SUPPLY_POWER_NOW=4294950000",
        "POWER_SUPPLY_POWER_NOW=2147483647",
        "POWER_SUPPLY_POWER_NOW=-4294967295",
        "POWER_SUPPLY_CURRENT_NOW=4294967295\nPOWER_SUPPLY_VOLTAGE_NOW=4200000",
        "POWER_SUPPLY_CURRENT_NOW=-4294967295\nPOWER_SUPPLY_VOLTAGE_NOW=4200000",
    ] {
        for status in ["Charging", "Discharging"] {
            let sys = sample_status(&format!("POWER_SUPPLY_STATUS={status}\nPOWER_SUPPLY_CAPACITY=95\n{bogus}"));
            assert!(!sys.battery_detail().contains(" W"), "bogus power leaked for {status}: {bogus}");
        }
    }

    // Full battery sets plugged green charging flag while suppressing bogus wrapped power and ETA.
    let full = sample_status(
        "POWER_SUPPLY_STATUS=Full\nPOWER_SUPPLY_CAPACITY=100\nPOWER_SUPPLY_POWER_NOW=4294967295\n\
         POWER_SUPPLY_TIME_TO_FULL_NOW=120\nPOWER_SUPPLY_TIME_TO_EMPTY_AVG=120",
    );
    assert_eq!(full.battery_percent, Some(100));
    assert!(full.battery_charging);
    assert!(full.battery_detail().contains(t!("Fully charged")));
    assert!(!full.battery_detail().contains(" W"));
    assert!(!full.battery_detail().contains(&t!("{n} min", n = 2)));

    // Valid CURRENT_NOW * VOLTAGE_NOW fallback when POWER_NOW is absent.
    let charging = sample_status(
        "POWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_CAPACITY=45\n\
         POWER_SUPPLY_CURRENT_NOW=-2500000\nPOWER_SUPPLY_VOLTAGE_NOW=4200000",
    );
    assert!(charging.battery_charging);
    assert!(charging.battery_detail().contains("10.5 W"));

    // AC-only / missing battery returns Battery::Absent cleanly and is not incomplete.
    let ac_only = "POWER_SUPPLY_NAME=ACAD\nPOWER_SUPPLY_TYPE=Mains\nPOWER_SUPPLY_ONLINE=1\n";
    let usb_only = "POWER_SUPPLY_NAME=usb\nPOWER_SUPPLY_TYPE=USB\nPOWER_SUPPLY_ONLINE=1\n";
    let mut ac_sys = SystemStatus::default();
    let health = Health {
        battery: supplies([Some(ac_only), Some(usb_only)]),
        wifi: Wifi::Connected,
        ..Default::default()
    };
    assert!(!health.incomplete());
    health.apply(&mut ac_sys);
    assert_eq!(ac_sys.battery_badge("!"), None);
    assert_eq!(ac_sys.battery_detail(), t!("No system battery"));
}

#[test]
fn telemetry_disconnect_and_reconnect_clears_stale_network_and_bluetooth_details() {
    let mut sys = SystemStatus::default();
    Health {
        battery: battery("POWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_CAPACITY=60\nPOWER_SUPPLY_POWER_NOW=15000000"),
        wifi: Wifi::Connected,
        wifi_details: WifiDetails { ssid: Some("HomeWiFi".into()), signal: Some(85), ..Default::default() },
        bluetooth: Bluetooth { power: BluetoothPower::On, connected_devices: vec!["Gamepad".into()] },
    }
    .apply(&mut sys);
    assert!(sys.wifi_detail().contains("HomeWiFi"));
    assert_eq!(sys.health.bluetooth.connected_count(), 1);

    // Disconnect / telemetry loss clears stale SSID, signal, Bluetooth devices, and battery.
    Health::default().apply(&mut sys);
    assert_eq!(sys.health.wifi, Wifi::Unknown);
    assert_eq!(sys.health.wifi_details, WifiDetails::default());
    assert_eq!(sys.health.bluetooth.connected_count(), 0);
    assert_eq!(sys.battery_percent, None);
    assert!(!sys.battery_charging);

    // Reconnect restores fresh readings cleanly.
    Health {
        battery: battery("POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY=58"),
        wifi: Wifi::Connected,
        wifi_details: WifiDetails { ssid: Some("Office5G".into()), signal: Some(92), ..Default::default() },
        bluetooth: Bluetooth { power: BluetoothPower::On, connected_devices: vec!["Headset".into()] },
    }
    .apply(&mut sys);
    assert!(sys.wifi_detail().contains("Office5G (92%)"));
    assert_eq!(sys.health.bluetooth.connected_devices, vec!["Headset"]);
    assert_eq!(sys.battery_percent, Some(58));
}

#[test]
fn bluetooth_and_airplane_mode_details_combine_telemetry_and_radio_controls() {
    use super::super::controls::RadioState;

    let mut sys = SystemStatus::default();
    assert_eq!(sys.bluetooth_detail(), t!("Unknown"));
    assert_eq!(sys.bluetooth_toggle_target(), None);
    assert_eq!(sys.airplane_mode_detail(), t!("Unknown"));

    // Falls back to controls.radios when health telemetry has not reported yet.
    sys.controls.radios.bluetooth = RadioState::Off;
    sys.controls.radios.airplane_mode = RadioState::Off;
    assert_eq!(sys.bluetooth_detail(), t!("Off"));
    assert_eq!(sys.bluetooth_toggle_target(), Some(true));
    assert_eq!(sys.airplane_mode_detail(), t!("Off"));

    // Connected devices from bluetoothctl telemetry enrich the On state.
    sys.controls.radios.bluetooth = RadioState::On;
    sys.health.bluetooth = Bluetooth {
        power: BluetoothPower::On,
        connected_devices: vec!["Odin Controller".into()],
    };
    assert_eq!(sys.bluetooth_detail(), format!("{} · Odin Controller", t!("Connected")));
    assert_eq!(sys.bluetooth_toggle_target(), Some(false));

    // Airplane mode reflects rfkill telemetry when controls.radios is Unknown.
    sys.controls.radios.airplane_mode = RadioState::Unknown;
    sys.health.wifi = Wifi::Blocked;
    sys.health.wifi_details.airplane_mode = true;
    assert_eq!(sys.airplane_mode_detail(), t!("On"));

    sys.health.wifi_details.airplane_mode = false;
    sys.health.wifi = Wifi::Connected;
    assert_eq!(sys.airplane_mode_detail(), t!("Off"));

    // Explicit Unavailable radio blocks toggling.
    sys.controls.radios.bluetooth = RadioState::Unavailable;
    sys.controls.radios.airplane_mode = RadioState::Unavailable;
    assert_eq!(sys.bluetooth_toggle_target(), None);
    assert_eq!(sys.airplane_mode_detail(), t!("Unavailable"));
}

#[test]
fn effective_bluetooth_power_unifies_detail_toggle_and_active_indicator() {
    use super::super::controls::RadioState;

    // Fresh controls.radios.bluetooth == On overrides stale health.bluetooth.power == Off.
    let mut sys = SystemStatus::default();
    sys.health.bluetooth = Bluetooth { power: BluetoothPower::Off, connected_devices: Vec::new() };
    sys.controls.radios.bluetooth = RadioState::On;
    assert_eq!(sys.effective_bluetooth_power(), BluetoothPower::On);
    assert_eq!(sys.bluetooth_detail(), t!("On"));
    assert_eq!(sys.bluetooth_toggle_target(), Some(false));
    assert!(sys.bluetooth_active());

    // Fresh controls.radios.bluetooth == Off overrides stale health.bluetooth.power == On
    // (including stale connected_devices and top-bar bluetooth_active indicator).
    sys.health.bluetooth = Bluetooth {
        power: BluetoothPower::On,
        connected_devices: vec!["Odin Controller".into()],
    };
    sys.controls.radios.bluetooth = RadioState::Off;
    assert_eq!(sys.effective_bluetooth_power(), BluetoothPower::Off);
    assert_eq!(sys.bluetooth_detail(), t!("Off"));
    assert_eq!(sys.bluetooth_toggle_target(), Some(true));
    assert!(!sys.bluetooth_active());

    // Unavailable radio blocks toggle and clears active indicator even if health is stale On.
    sys.controls.radios.bluetooth = RadioState::Unavailable;
    assert_eq!(sys.effective_bluetooth_power(), BluetoothPower::Unavailable);
    assert_eq!(sys.bluetooth_detail(), t!("Unavailable"));
    assert_eq!(sys.bluetooth_toggle_target(), None);
    assert!(!sys.bluetooth_active());

    // When controls.radios.bluetooth is Unknown, all three fall back consistently to health.
    sys.controls.radios.bluetooth = RadioState::Unknown;
    assert_eq!(sys.effective_bluetooth_power(), BluetoothPower::On);
    assert_eq!(sys.bluetooth_detail(), format!("{} · Odin Controller", t!("Connected")));
    assert_eq!(sys.bluetooth_toggle_target(), Some(false));
    assert!(sys.bluetooth_active());
}

#[test]
fn vpower_source_transition_falls_back_without_stale_eta() {
    let mut ac_reads = 0;
    let sample = vpower_sample(|key| match key {
        "ac_status" => { ac_reads += 1; Some(if ac_reads == 1 { "1" } else { "0" }.into()) }
        "battery_percent" => Some("82".into()),
        "battery_status" => Some("Charging".into()),
        "secs_until_battery_full" => Some("300".into()),
        _ => None,
    }, Battery::Unknown);
    assert!(sample.is_none());
}

#[test]
fn busy_wifi_operation_retires_old_name_and_strength_until_settled() {
    let mut sys = SystemStatus::default();
    sys.health.wifi = Wifi::Connected;
    sys.health.wifi_details.ssid = Some("previous-association".into());
    sys.health.wifi_details.signal = Some(72);
    sys.controls.wifi_busy = true;
    // A picker scan alone is not a connection operation.
    assert!(sys.wifi_detail().contains("previous-association"));
    assert!(sys.wifi_detail().contains("72%"));
    sys.controls.wifi_change_pending = true;
    assert!(!sys.wifi_detail().contains("previous-association"));
    assert!(!sys.wifi_detail().contains("72%"));
    sys.controls.wifi_change_pending = false;
    sys.controls.wifi_busy = false;
    assert!(sys.wifi_detail().contains("previous-association"));
}

#[test]
fn full_charge_sets_green_charging_state_unless_vpower_ac_is_offline() {
    // Sysfs Full (including whitespace/mixed-case) reports plugged-in green charging state.
    for raw_status in ["Full", "  full \r", "FULL"] {
        let sys = sample_status(&format!(
            "POWER_SUPPLY_STATUS={raw_status}\nPOWER_SUPPLY_CAPACITY=100"
        ));
        assert_eq!(sys.battery_percent, Some(100));
        assert!(sys.battery_charging, "status {raw_status:?} must be green/charging");
        assert_eq!(sys.battery_badge("!").as_deref(), Some("! 100%"));
        assert!(sys.battery_detail().contains(t!("Fully charged")));
    }

    // /run/vpower Full with AC online -> green charging state.
    let vpower_full_ac = vpower_sample(
        |key| match key {
            "ac_status" => Some("online\n".into()),
            "battery_percent" => Some("100%\n".into()),
            "battery_status" => Some("Full\n".into()),
            _ => None,
        },
        Battery::Unknown,
    )
    .expect("valid vpower full on AC");
    let mut on_ac = SystemStatus::default();
    Health { battery: vpower_full_ac, ..Default::default() }.apply(&mut on_ac);
    assert!(on_ac.battery_charging);
    assert_eq!(on_ac.battery_badge("!").as_deref(), Some("! 100%"));

    // /run/vpower Full with AC explicitly offline -> NOT green/charging.
    let vpower_full_unplugged = vpower_sample(
        |key| match key {
            "ac_status" => Some("offline\n".into()),
            "battery_percent" => Some("100\n".into()),
            "battery_status" => Some("Full\n".into()),
            _ => None,
        },
        Battery::Unknown,
    )
    .expect("valid vpower full unplugged");
    let mut off_ac = SystemStatus::default();
    Health { battery: vpower_full_unplugged, ..Default::default() }.apply(&mut off_ac);
    assert!(!off_ac.battery_charging);
    assert_eq!(off_ac.battery_badge("!").as_deref(), Some("100%"));
}


#[test]
fn wifi_ssid_preserves_association_spacing_and_escape_without_a_blank_label() {
    let connected = Some("wifi:connected");
    let (_, old) = resolve_wifi(connected, None, Some("yes:Home:73\n"));
    let (link, next) = resolve_wifi(connected, None, Some("yes:Home :73\n"));
    // controls.rs compares these same readback values before retiring the old association.
    assert_eq!(old.ssid.as_deref(), Some("Home"));
    assert_eq!(next.ssid.as_deref(), Some("Home "));
    assert_ne!(old.ssid, next.ssid);
    let mut sys = SystemStatus::default();
    Health { wifi: link, wifi_details: next, ..Default::default() }.apply(&mut sys);
    assert_eq!(sys.wifi_detail(), format!("{} · Home  (73%)", t!("Connected")));

    assert_eq!(
        parse_active_wifi("no:Neighbor:100\r\nyes: Lab\\:5G\\\\Room :73\r\n"),
        (Some(" Lab:5G\\Room ".into()), Some(73)),
    );
    assert_eq!(
        parse_active_wifi("yes: \u{061c}\r\u{200e}\u{200f}Home\u{202e}\u{2069}\t :73\n"),
        (Some(" Home ".into()), Some(73)),
    );
    assert_eq!(parse_active_wifi("yes:\t\u{200f}:73\n"), (None, Some(73)));
    let (link, blank) = resolve_wifi(connected, None, Some("yes:   :73\n"));
    assert_eq!(blank.ssid.as_deref(), Some("   "));
    assert_ne!(blank.ssid, parse_active_wifi("yes:  :73\n").0);
    Health { wifi: link, wifi_details: blank, ..Default::default() }.apply(&mut sys);
    assert_eq!(sys.wifi_detail(), format!("{} (73%)", t!("Connected")));
    assert_eq!(sanitize_label("  Odin Pad  ", 64).as_deref(), Some("Odin Pad"));
}

#[test]
fn w50_wifi_live_uses_only_existing_read_only_status_and_cached_signal() {
    let mut calls = Vec::new();
    let (link, details) = read_live_wifi(|tool, args| {
        calls.push((tool.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>()));
        match args.last().copied() {
            Some("status") => Some("wifi:connected".to_owned()),
            Some("no") => Some("yes: synthetic\\:ap\\\\5G :73".to_owned()),
            _ => panic!("unexpected read"),
        }
    });
    assert_eq!(link, Wifi::Connected);
    assert_eq!(details.ssid.as_deref(), Some(" synthetic:ap\\5G "));
    assert_eq!(details.signal, Some(73));
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|(tool, _)| tool == "/usr/bin/nmcli"));
    assert_eq!(&calls[1].1[7..], ["dev", "wifi", "list", "--rescan", "no"]);
    let (lost, details) = read_live_wifi(|tool, args| match (tool, args.last().copied()) {
        ("/usr/bin/nmcli", Some("status")) => Some("wifi:disconnected".into()),
        ("rfkill", _) => Some("wlan unblocked unblocked".into()),
        _ => panic!("a lost link must not read an active SSID"),
    });
    assert_eq!(lost, Wifi::Disconnected);
    assert_eq!(details, WifiDetails::default());
    let (unknown, details) = read_live_wifi(|_, _| None);
    assert_eq!(unknown, Wifi::Unknown);
    assert_eq!(details, WifiDetails::default());
}


#[test]
fn w50_bluetooth_live_only_reads_existing_rf_and_bluez_sources() {
    let mut calls = Vec::new();
    let bt = read_live_bluetooth(|tool, args| {
        calls.push((tool.to_owned(), args.join(" ")));
        match (tool, args) {
            ("bluetoothctl", ["show"]) => Some("Powered: yes".into()),
            ("rfkill", ["-n", "-o", "TYPE,SOFT,HARD"]) => Some("bluetooth unblocked unblocked".into()),
            ("bluetoothctl", ["devices", "Connected"]) => Some("Device 00:11:22:33:44:55 synthetic-pad".into()),
            _ => panic!("not a passive read"),
        }
    });
    assert_eq!(bt.power, BluetoothPower::On);
    assert_eq!(bt.connected_count(), 1);
    assert_eq!(calls.len(), 3);
    let bt = read_live_bluetooth(|_, _| None);
    assert_eq!(bt.power, BluetoothPower::Unknown);
    assert_eq!(bt.connected_count(), 0);
}

#[test]
fn w52_host_telemetry_wake_retires_still_fresh_observations_and_cpu_baseline() {
    let now = Instant::now();
    let before = HostReadStamp { started: now, wake_epoch: 7 };
    let after = HostReadStamp { started: now + Duration::from_millis(1), wake_epoch: 8 };
    let next = HostReadStamp { started: now + Duration::from_millis(2), wake_epoch: 8 };
    let mut load = HostLoad::default();
    load.update(before, Some([0; 8]), Some(64.0));
    let temperatures = HostTemperatureSample { stamp: before, celsius: (Some(61.5), Some(73.0)) };

    assert_eq!(load.at(now, 7), (None, Some(64.0)));
    assert_eq!(temperatures.for_hud(now, 7, true), (Some(61.5), Some(73.0)));
    // Less than a frame of monotonic time may have passed across real suspend.
    assert_eq!(load.at(after.started, 8), (None, None));
    assert_eq!(temperatures.for_hud(after.started, 8, true), (None, None));
    load.update(after, Some([0, 0, 2, 2, 0, 0, 0, 0]), Some(0.0));
    assert_eq!(load.at(after.started, 8), (None, Some(0.0)));
    load.update(next, Some([0, 0, 3, 3, 0, 0, 0, 0]), None);
    assert_eq!(load.at(next.started, 8), (Some(50.0), None));

    let post_wake = HostTemperatureSample { stamp: after, celsius: (None, Some(67.0)) };
    assert_eq!(post_wake.for_hud(after.started, 8, true), (None, Some(67.0)));
    assert_eq!(post_wake.for_hud(after.started, 8, false), (None, None));
    assert_eq!(post_wake.for_hud(after.started + HOST_TEMPERATURE_MAX_AGE
        + Duration::from_nanos(1), 8, true), (None, None));
}

#[test]
fn w52_host_telemetry_publish_rejects_pre_wake_late_and_expired_reads() {
    let now = Instant::now();
    let old = HostReadStamp { started: now, wake_epoch: 7 };
    let new = HostReadStamp { started: now + Duration::from_millis(1), wake_epoch: 8 };
    let later = HostReadStamp { started: now + Duration::from_millis(2), wake_epoch: 8 };
    for max_age in [HOST_LOAD_MAX_AGE, HOST_TEMPERATURE_MAX_AGE] {
        assert!(!old.can_publish(None, new.started, 8, max_age));
        assert!(!old.can_publish(Some(new), new.started, 8, max_age));
        assert!(new.can_publish(Some(old), new.started, 8, max_age));
        assert!(!new.can_publish(Some(later), later.started, 8, max_age));
        assert!(!new.can_publish(Some(new), new.started, 8, max_age));
        assert!(!new.can_publish(None, now, 8, max_age));
        assert!(new.can_publish(None, new.started + max_age, 8, max_age));
        assert!(!new.can_publish(None, new.started + max_age + Duration::from_nanos(1), 8, max_age));
    }
}

#[test]
fn m26o_hud_worker_wake_makes_a_same_instant_missing_sample_authoritative() {
    let tick = Instant::now();
    let old = HostReadStamp { started: tick, wake_epoch: 7 };
    let first = HostReadStamp { started: tick, wake_epoch: 8 };
    let recovery = HostReadStamp { started: tick + Duration::from_millis(16), wake_epoch: 8 };
    let previous = HostHudSensorSample {
        stamp: old,
        readout: HudSensorReadout { fan_rpm: Some(1700), ..Default::default() },
    };
    let missing = HostHudSensorSample { stamp: first, readout: HudSensorReadout::default() };
    let available = HostHudSensorSample {
        stamp: recovery,
        readout: HudSensorReadout { fan_rpm: Some(0), ..Default::default() },
    };
    assert_eq!(previous.at(tick, 7).unwrap().0.fan_rpm, Some(1700));
    assert_eq!(previous.at(tick, 8), None);
    assert!(first.can_publish(Some(old), tick, 8, HOST_HUD_SENSOR_MAX_AGE));
    assert!(!old.can_publish(Some(first), tick, 8, HOST_HUD_SENSOR_MAX_AGE));
    assert_eq!(missing.at(tick, 8).unwrap().0.fan_rpm, None);
    assert!(recovery.can_publish(Some(first), recovery.started, 8, HOST_HUD_SENSOR_MAX_AGE));
    assert!(!first.can_publish(Some(recovery), recovery.started, 8, HOST_HUD_SENSOR_MAX_AGE));
    assert_eq!(available.at(recovery.started, 8).unwrap().0.fan_rpm, Some(0));
    assert!(available.at(recovery.started + HOST_HUD_SENSOR_MAX_AGE, 8).is_none());
}

#[test]
fn w52_hud_sensor_cache_keeps_zero_and_rejects_old_generations() {
    let started = Instant::now();
    let stamp = HostReadStamp { started, wake_epoch: 7 };
    assert_eq!(single_hud_tachometer(&[0], 1, true), Some(0));
    assert_eq!(single_hud_tachometer(&[], 0, true), None);
    assert_eq!(single_hud_tachometer(&[], 1, true), None);
    assert_eq!(single_hud_tachometer(&[0], 2, true), None);
    assert_eq!(single_hud_tachometer(&[0, 1700], 2, true), None);
    assert_eq!(single_hud_tachometer(&[0], 1, false), None);
    let sample = HostHudSensorSample {
        stamp,
        readout: HudSensorReadout {
            fan_rpm: single_hud_tachometer(&[0], 1, true),
            gpu_clock_hz: Some(501_125_000),
            cpu_clock_hz: Some((300_000_000, 3_456_789_000)),
        },
    };
    let before_expiry = started + HOST_HUD_SENSOR_MAX_AGE - Duration::from_millis(1);
    assert_eq!(sample.at(before_expiry, 7), Some((sample.readout, Duration::from_millis(1))));
    assert_eq!(sample.at(started + HOST_HUD_SENSOR_MAX_AGE, 7), None);
    assert_eq!(sample.at(started, 8), None);

    let next = HostReadStamp { started: started + Duration::from_millis(1), wake_epoch: 8 };
    assert!(next.can_publish(Some(stamp), next.started, 8, HOST_HUD_SENSOR_MAX_AGE));
    assert!(!stamp.can_publish(Some(next), next.started, 8, HOST_HUD_SENSOR_MAX_AGE));
    let empty = HostHudSensorSample { stamp: next, readout: HudSensorReadout::default() };
    assert_eq!(empty.at(next.started, 8).map(|(readout, _)| readout), Some(HudSensorReadout::default()));
    let only_gpu = HostHudSensorSample {
        stamp: next,
        readout: HudSensorReadout { fan_rpm: None, gpu_clock_hz: Some(0), cpu_clock_hz: None },
    };
    assert_eq!(only_gpu.at(next.started, 8).map(|(readout, _)| readout), Some(only_gpu.readout));
    assert!(only_gpu.at(next.started, 8).unwrap().0.cpu_clock_hz.is_none(),
        "a new missing CPU channel cannot inherit the previous hardware range");
    assert_eq!(sample.at(before_expiry, 7).unwrap().0.cpu_clock_hz,
        Some((300_000_000, 3_456_789_000)));
}

#[test]
fn m46n_fixed_host_parse_receipt_hud_roundtrip() {
    use super::super::super::perf_hud_layout::{
        HudCorner, HudLocale, PerfHudSnapshot, PerfOverlayLevel, compute_perf_hud_layout,
    };

    let start = Instant::now();
    let stamp = |offset| HostReadStamp { started: start + Duration::from_secs(offset), wake_epoch: 7 };
    let mut load = HostLoad::default();
    let mut temperatures = None::<HostTemperatureSample>;
    let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
    let show = |load: &HostLoad, temperatures: HostTemperatureSample, now, wake, visible,
                cpu: &str, gpu: &str| {
        let (cpu_percent, gpu_percent) = load.at(now, wake);
        let (cpu_temp_c, gpu_temp_c) = temperatures.for_hud(now, wake, visible);
        let snapshot = PerfHudSnapshot {
            native_fps: Some(60.0),
            cpu_percent: cpu_percent.map(|v| v as f32),
            gpu_percent: gpu_percent.map(|v| v as f32),
            cpu_temp_c,
            gpu_temp_c,
            ..Default::default()
        };
        for level in [PerfOverlayLevel::FpsOnly, PerfOverlayLevel::HorizontalBar,
                      PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
            let layout = compute_perf_hud_layout(level, &snapshot, viewport, HudCorner::TopLeft,
                HudLocale::En).expect("visible HUD level");
            assert_eq!(layout.level, level);
            let segments: Vec<_> = layout.rows.iter().flat_map(|row| &row.segments).collect();
            let values = |label| segments.iter().filter(|s| s.label == label)
                .map(|s| s.value.as_str()).collect::<Vec<_>>();
            assert_eq!(values("Native FPS"), ["60"]);
            if level == PerfOverlayLevel::FpsOnly {
                assert!(values("CPU").is_empty() && values("GPU").is_empty());
            } else {
                assert_eq!(values("CPU"), [cpu], "{level:?}");
                assert_eq!(values("GPU"), [gpu], "{level:?}");
            }
        }
    };

    for (offset, cpu, gpu, cpu_temp, gpu_temp, expected_cpu, expected_gpu) in [
        (0, "cpu 100 0 10 100 0 0 0 0 10 0", "82 100", "61000", "75000", "-- 61°C", "82% 75°C"),
        (1, "cpu 101 0 10 101 0 0 0 0 11 0", "NaN %", "62000", "0", "50% 62°C", "-- --"),
        (2, "cpu 102 0 10 102 0 0 0 0 12 0", "0 %", "63000", "64000", "50% 63°C", "0% 64°C"),
    ] {
        let sample = stamp(offset);
        let parsed_cpu = cpu_ticks(cpu);
        assert!(parsed_cpu.is_some());
        assert!(sample.can_publish(load.last, sample.started, 7, HOST_LOAD_MAX_AGE));
        load.update(sample, parsed_cpu, gpu_load(gpu));

        let mut scan = OdinThermalReadings::default();
        scan.record("cpuss-0", Some(&[0, 0, 0, 8, 0, 0, 0, 1]), Some(cpu_temp));
        scan.record("gpuss-0", Some(&[0, 0, 0, 8, 0, 0, 0, 2]), Some(gpu_temp));
        assert!(sample.can_publish(temperatures.map(|s| s.stamp),
            sample.started, 7, HOST_TEMPERATURE_MAX_AGE));
        temperatures = Some(HostTemperatureSample { stamp: sample, celsius: scan.celsius() });
        show(&load, temperatures.unwrap(), sample.started, 7, true, expected_cpu, expected_gpu);
    }

    let last = stamp(2);
    // Duplicate delivery and an older in-flight receipt cannot restore withdrawn display values.
    for rejected in [stamp(1), last] {
        assert!(!rejected.can_publish(load.last, last.started, 7, HOST_LOAD_MAX_AGE));
        assert!(!rejected.can_publish(temperatures.map(|s| s.stamp),
            last.started, 7, HOST_TEMPERATURE_MAX_AGE));
    }
    let temperatures = temperatures.unwrap();
    assert_eq!(temperatures.for_hud(last.started, 7, false), (None, None));
    show(&load, temperatures, last.started, 8, true, "-- --", "-- --");
    let after_expiry = last.started + HOST_LOAD_MAX_AGE.max(HOST_TEMPERATURE_MAX_AGE)
        + Duration::from_nanos(1);
    show(&load, temperatures, after_expiry, 7, true, "-- --", "-- --");
}

#[test]
fn m46n_cpu_baseline_recovers_without_recounting_invalid_or_guest_ticks() {
    let mut load = HostLoad::default();
    let start = Instant::now();
    for (offset, raw, expected) in [
        (0, "cpu 100 0 10 100 0 0 0 0 10 0", None),
        (1, "cpu 101 0 10 101 0 0 0 0 11 0", Some(50.0)),
        (2, "cpu 101 0 10 101 0 0 0 0 11 0", None), // repeated counters, not another interval
        (3, "cpu invalid", None),
        (4, "cpu 109 0 10 102 0 0 0 0 17 0", None), // a first valid baseline is not a delta
        (5, "cpu 110 0 10 105 0 0 0 0 18 0", Some(25.0)),
    ] {
        let stamp = HostReadStamp {
            started: start + Duration::from_secs(offset),
            wake_epoch: 7,
        };
        assert!(stamp.can_publish(load.last, stamp.started, 7, HOST_LOAD_MAX_AGE));
        load.update(stamp, cpu_ticks(raw), None);
        assert_eq!(load.at(stamp.started, 7), (expected, None));
    }
}

#[test]
fn m49c_live_projection_retires_reset_gap_and_pre_wake_samples_together() {
    let base = Instant::now();
    let stamp = |ms, wake_epoch| HostReadStamp { started: base + Duration::from_millis(ms), wake_epoch };
    let mut load = HostLoad::default();
    let start = stamp(0, 7);
    let live = stamp(16, 7);
    load.update(start, cpu_ticks("cpu 100 0 0 100 0 0 0 0"), gpu_load("70 %"));
    load.update(live, cpu_ticks("cpu 101 0 0 101 0 0 0 0"), gpu_load("75 %"));
    let hot = HostTemperatureSample { stamp: live, celsius: (Some(60.0), Some(72.0)) };
    let mut thermal = Some(hot);
    assert_eq!(load.at(live.started, 7), (Some(50.0), Some(75.0)));
    assert_eq!(thermal.unwrap().for_hud(live.started, 7, true), hot.celsius);
    let frames = |times: &[u64]| SystemStatus::joined_interval_stats(times);
    assert_eq!(frames(&[1, 16_000_001, 32_000_001]).unwrap().p95_ms, Some(16.0));

    // A real counter reset after a valid sample cannot underflow into a new
    // utilization, while a new measured 0% GPU value is not a missing value.
    let reset = stamp(32, 7);
    assert!(reset.can_publish(load.last, reset.started, 7, HOST_LOAD_MAX_AGE));
    load.update(reset, cpu_ticks("cpu 0 0 0 0 0 0 0 0"), gpu_load("0 %"));
    assert_eq!(load.at(reset.started, 7), (None, Some(0.0)));
    for broken in [
        &[16_000_001, 32_000_001, 1, 16_000_001][..],
        &[1, 16_000_001, 16_000_001][..],
        &[1, 16_000_001, 10_016_000_002][..],
        &[][..],
    ] {
        assert!(frames(broken).is_none(), "a reset, duplicate, gap or empty frame window is not current");
    }

    // Suspend is not required to advance the monotonic clock. It must still
    // retire independently fresh CPU/GPU and temperature receipts.
    let wake = stamp(32, 8);
    assert_eq!(wake.started, reset.started);
    assert_eq!(load.at(wake.started, 8), (None, None));
    assert_eq!(thermal.unwrap().for_hud(wake.started, 8, true), (None, None));
    assert!(!reset.can_publish(load.last, wake.started, 8, HOST_LOAD_MAX_AGE));
    assert!(!reset.can_publish(thermal.map(|last| last.stamp), wake.started, 8, HOST_TEMPERATURE_MAX_AGE));

    assert!(wake.can_publish(load.last, wake.started, 8, HOST_LOAD_MAX_AGE));
    assert!(wake.can_publish(thermal.map(|last| last.stamp), wake.started, 8, HOST_TEMPERATURE_MAX_AGE));
    load.update(wake, None, None);
    thermal = Some(HostTemperatureSample { stamp: wake, celsius: (None, None) });
    assert_eq!(load.at(wake.started, 8), (None, None));
    assert_eq!(thermal.unwrap().for_hud(wake.started, 8, true), (None, None));
    assert!(!wake.can_publish(load.last, wake.started, 8, HOST_LOAD_MAX_AGE));

    let first = stamp(48, 8);
    load.update(first, cpu_ticks("cpu 1 0 0 0 0 0 0 0"), None);
    assert_eq!(load.at(first.started, 8), (None, None));
    let next = stamp(64, 8);
    load.update(next, cpu_ticks("cpu 1 0 0 1 0 0 0 0"), Some(0.0));
    assert_eq!(load.at(next.started, 8), (Some(0.0), Some(0.0)));
    assert!(!wake.can_publish(load.last, next.started, 8, HOST_LOAD_MAX_AGE));
    let cool = HostTemperatureSample { stamp: next, celsius: (None, Some(64.0)) };
    assert!(next.can_publish(thermal.map(|last| last.stamp), next.started, 8, HOST_TEMPERATURE_MAX_AGE));
    assert_eq!(cool.for_hud(next.started, 8, true), (None, Some(64.0)));
    assert_eq!(cool.for_hud(next.started, 8, false), (None, None));
    let expired = next.started + HOST_LOAD_MAX_AGE.max(HOST_TEMPERATURE_MAX_AGE) + Duration::from_nanos(1);
    assert_eq!(load.at(expired, 8), (None, None));
    assert_eq!(cool.for_hud(expired, 8, true), (None, None));
    assert_eq!(frames(&[1, 16_000_001, 33_000_001]).unwrap().max_ms, Some(17.0));
}

#[test]
fn m49c_busy_worker_does_not_wait_on_the_hud_cache_path() {
    // Do not change global samples. The caller must return missing readouts
    // before the other thread can release the actual worker cache locks.
    let loads = HOST_LOAD.lock().unwrap_or_else(|e| e.into_inner());
    let temperatures = HOST_TEMPERATURES.lock().unwrap_or_else(|e| e.into_inner());
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(0);
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let caller = std::thread::spawn(move || {
        ready_tx.send(()).unwrap();
        let usage = SystemStatus::cached_host_load();
        let temp = SystemStatus::cached_host_temperatures(Instant::now(), true);
        let _ = read_tx.send((usage, temp));
    });
    let result = if ready_rx.recv_timeout(Duration::from_secs(5)).is_ok() {
        read_rx.recv_timeout(Duration::from_secs(5))
    } else {
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    };
    drop(ready_rx);
    // Cleanly release and join even when the guard against blocking regresses.
    drop(temperatures);
    drop(loads);
    let _ = caller.join();
    assert_eq!(result, Ok(((None, None), (None, None))),
        "HUD cache reads must return before the worker releases either lock");
}
