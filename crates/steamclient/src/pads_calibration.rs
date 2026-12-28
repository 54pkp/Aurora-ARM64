/// Calibration, deadzone, gyro, rumble, and layout preferences shared between
/// Aurora and the injected `steamclient` DLL.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PadCalibration {
    pub left_deadzone: f32,
    pub right_deadzone: f32,
    pub trigger_threshold: f32,
    pub gyro_enabled: bool,
    pub gyro_sensitivity: f32,
    pub rumble_enabled: bool,
    pub nintendo_layout: bool,
}

impl Default for PadCalibration {
    fn default() -> Self {
        Self {
            left_deadzone: 0.15,
            right_deadzone: 0.15,
            trigger_threshold: 0.10,
            gyro_enabled: true,
            gyro_sensitivity: 1.0,
            rumble_enabled: true,
            nintendo_layout: false,
        }
    }
}
