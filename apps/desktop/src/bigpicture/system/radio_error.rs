//! Radio operation outcomes shared by the device worker and portable QAM code.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RadioError {
    #[default]
    None,
    Unconfirmed,
    Unavailable,
    SshSessionActive,
}

#[cfg(test)]
mod tests {
    use super::super::RadioError;

    #[test]
    fn w52_radio_error_portable_export_preserves_outcomes() {
        assert_eq!(RadioError::default(), RadioError::None);
        let rejected = [
            RadioError::Unconfirmed,
            RadioError::Unavailable,
            RadioError::SshSessionActive,
        ];
        for (index, reason) in rejected.iter().enumerate() {
            assert_ne!(*reason, RadioError::default());
            assert!(!rejected[..index].contains(reason));
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_radio_error_device_path_exports_the_same_type() {
        use super::super::controls;
        let rejected: controls::RadioError = RadioError::SshSessionActive;
        let portable: RadioError = rejected;
        assert_eq!(portable, RadioError::SshSessionActive);
    }
}
