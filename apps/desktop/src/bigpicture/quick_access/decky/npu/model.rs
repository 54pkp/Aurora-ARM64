//! Typed read-only status snapshot from Odin3 NPU Power 0.1.1.

use super::Failure;
use serde::Deserialize;
use serde_json::Value;

pub(super) const CORE: [u8; 5] = [0x40, 0x60, 0x80, 0x90, 0xa0];
pub(super) const BUS: [u8; 4] = [0x40, 0x60, 0x80, 0xa0];

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Preset {
    Auto,
    Eco,
    Saver,
    Balanced,
    High,
    Max,
    Passthrough,
    Custom,
}

impl Preset {
    pub(super) const PROFILES: [Self; 8] = [
        Self::Auto, Self::Eco, Self::Saver, Self::Balanced, Self::High, Self::Max, Self::Passthrough, Self::Custom,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Eco => "eco",
            Self::Saver => "saver",
            Self::Balanced => "balanced",
            Self::High => "high",
            Self::Max => "max",
            Self::Passthrough => "passthrough",
            Self::Custom => "custom",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct Settings {
    pub preset: Preset,
    pub core_max: u8,
    pub bus_max: u8,
    pub sleep_enable: bool,
}

#[derive(Deserialize)]
pub(super) struct Services {
    pub vela_npu_active: bool,
    pub vela_hooked: bool,
    pub fg_installed: bool,
    pub fg_hooked: bool,
    pub shim_installed: bool,
}

#[derive(Deserialize)]
pub(super) struct Sensors {
    pub hmx_temp_c: Option<f32>,
    pub hvx_temp_c: Option<f32>,
    pub ddr_temp_c: Option<f32>,
    pub sys_power_w: Option<f32>,
    pub power_source: String,
    pub battery_pct: Option<f32>,
}

#[derive(Deserialize)]
pub(super) struct Client {
    pub name: String,
    pub core_corner: String,
    pub bus_corner: String,
    pub client_idle: bool,
    pub sleep_disabled: bool,
    pub infer_fps: f32,
    pub avg_exec_ms: f32,
    pub duty_cycle_pct: f32,
}

#[derive(Deserialize)]
pub(crate) struct Snapshot {
    pub(super) settings: Settings,
    pub(super) services: Services,
    pub(super) sensors: Sensors,
    pub(super) clients: Vec<Client>,
}

impl Snapshot {
    pub(crate) fn decode(value: Value) -> Result<Self, Failure> {
        let data: Self = serde_json::from_value(value).map_err(|_| Failure::Invalid)?;
        // TURBO+ is a valid stored bus default but not a valid write in 0.1.1.
        if !CORE.contains(&data.settings.core_max) || !(BUS.contains(&data.settings.bus_max) || data.settings.bus_max == 0x90) {
            return Err(Failure::Invalid);
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({
            "settings":{"preset":"auto","core_max":160,"bus_max":144,"sleep_enable":true},
            "clients":[],
            "sensors":{"power_source":"USB-PD","sys_power_w":5.5,"battery_pct":null},
            "services":{"vela_npu_active":true,"vela_hooked":true,"fg_installed":false,"fg_hooked":false,"shim_installed":true}
        })
    }

    #[test]
    fn read_every_profile_and_the_existing_turbo_plus_bus_default() {
        let mut value = fixture();
        for profile in Preset::PROFILES {
            value["settings"]["preset"] = json!(profile.id());
            let data = Snapshot::decode(value.clone()).unwrap();
            assert_eq!(data.settings.preset, profile);
            assert_eq!(data.settings.bus_max, 0x90);
            assert!(data.clients.is_empty());
            assert!(data.services.vela_npu_active);
            assert_eq!(data.sensors.battery_pct, None);
        }
    }

    #[test]
    fn do_not_guess_missing_or_unsupported_settings() {
        let mut bad = fixture();
        bad["settings"]["preset"] = json!("unsupported");
        assert!(matches!(Snapshot::decode(bad), Err(Failure::Invalid)));
        bad["settings"]["preset"] = json!("auto");
        bad["settings"]["core_max"] = json!(255);
        assert!(matches!(Snapshot::decode(bad), Err(Failure::Invalid)));
        assert!(matches!(Snapshot::decode(Value::Null), Err(Failure::Invalid)));
    }
}
