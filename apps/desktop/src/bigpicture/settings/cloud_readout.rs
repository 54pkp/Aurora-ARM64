//! Read-only projection of the existing device-wide Steam Cloud preference.
use super::{Row, bi};

/// This flag describes local policy, not supported titles, account state, or
/// current transfer health. Keep the input to one copied flag so displaying
/// this page cannot poll the client, touch saves, or change the setting.
pub(super) fn rows(allowed: bool) -> Vec<Row> {
    vec![Row::Info {
        label: bi("Steam Cloud (local preference)", "Steam 云（本机偏好）").into(),
        value: if allowed { bi("Enabled", "已开启") } else { bi("Disabled", "已关闭") }.into(),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_page_exposes_only_a_local_readout_in_both_languages() {
        for (lang, label, on, off) in [
            (i18n::Lang::English, "Steam Cloud (local preference)", "Enabled", "Disabled"),
            (i18n::Lang::SimplifiedChinese, "Steam 云（本机偏好）", "已开启", "已关闭"),
        ] {
            crate::builtin::with_language(lang, || {
                for (allowed, expected) in [(true, on), (false, off)] {
                    let rows = rows(allowed);
                    assert!(matches!(rows.as_slice(),
                        [Row::Info { label: name, value }] if name == label && value == expected));
                }
            });
        }
    }
}
