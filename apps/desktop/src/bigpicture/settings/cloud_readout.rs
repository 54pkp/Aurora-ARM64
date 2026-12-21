//! Cloud uses the existing launcher policy, not a new flag or account-wide sync.
use i18n::t;
use super::{Row, Page, act, action_row, flag, toggle};

pub(super) fn rows(allowed: bool, after_exit: bool) -> Vec<Row> {
    vec![
        toggle("cloud-enable", t!("Enable Steam Cloud"),
            t!("Enable Steam Cloud for supported games on this device."),
            allowed, flag(|flags| &mut flags.cloud)),
        toggle("cloud-manage-after-game", t!("Screenshot management"),
            t!("After a game with a saved screenshot, open the screenshot manager in Big Picture."),
            after_exit, act(|_, f, _| f.app.prefs.bp_manage_screenshots_after_game = !f.app.prefs.bp_manage_screenshots_after_game)),
        action_row("cloud-screenshots", ui::icons::CAMERA, t!("Open screenshot manager"),
            act(|bp, f, _| bp.open(Page::Embedded("screenshots".into(), None), f.now))),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w181_cloud_shows_real_policy_and_manual_screenshot_manager() {
        for allowed in [false, true] {
            let rows = rows(allowed, !allowed);
            assert!(matches!(&rows[..], [Row::Toggle { key, on, enabled:true, .. },
                Row::Toggle { key: auto, on: after, enabled:true, .. }, Row::Button { key: gallery, .. }]
                if key == "cloud-enable" && *on == allowed && auto == "cloud-manage-after-game" && *after != allowed
                    && gallery == "cloud-screenshots"));
        }
    }
}
