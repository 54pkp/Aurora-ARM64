//! Family controls and PIN settings.
use super::*;

pub(super) fn family_readout_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let now = FamilyReceiptStamp::now();
    if f.app.demo || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings) {
        return vec![Row::Info { label: t!("Family data").into(), value: t!("Unavailable").into() }];
    }
    if bp.in_game() {
        return bp.settings.family_readout.rows(ctx, &f.app.state, now);
    }
    let account = client::family::viewer(&f.app.state).filter(|_| f.app.state.online());
    if bp.settings.family_readout.begin_refresh(&f.app.state, now, false) {
        f.app.client.send(Command::LoadFamily { language: i18n::language().steam_name().to_owned() });
    }
    let mut rows = bp.settings.family_readout.rows(ctx, &f.app.state, now);
    // Neither navigation nor an explicit refresh is a management mutation.
    rows.insert(0, action_row("family-manage", icons::USERS, t!("Manage your Steam Family"),
        act(|bp, f, _| {
            if !bp.in_game() && !f.app.demo && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings) {
                bp.open(Page::Embedded("bp-family-management".into(), None), f.now);
            }
        })));
    if let Some(owner) = account {
        if let Some(wait) = bp.settings.family_readout.manual_wait(owner, now) {
            ctx.request_repaint_after(wait);
            rows.insert(1, Row::Info { label: t!("Refresh Steam Family").into(), value: t!("Refresh available shortly").into() });
            return rows;
        }
        rows.insert(1, action_row("family-refresh", icons::REFRESH, t!("Refresh Steam Family"),
            act(move |bp, f, _| {
                if !bp.in_game() && !f.app.demo && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
                    && client::family::viewer(&f.app.state) == Some(owner)
                    && bp.settings.family_readout.begin_refresh(&f.app.state, FamilyReceiptStamp::now(), true) {
                    f.app.client.send(Command::LoadFamily { language: i18n::language().steam_name().to_owned() });
                }
            })));
    }
    rows
}

#[derive(Clone, Copy)]
enum FamilyChange { Lock, Wake, Login, DesktopSwitch, Restrict }

fn apply_family_change(
    ctrl: &mut family_pin::PinLockController,
    change: FamilyChange,
    save: impl FnOnce(&family_pin::PinLockController) -> std::io::Result<()>,
) -> Option<Action> {
    // Apply to this session first. A write failure must never undo the lock
    // or quietly present the in-memory policy as durable.
    let mut policy = ctrl.policy();
    let setting = match change {
        FamilyChange::Lock => { ctrl.lock(); None }
        FamilyChange::Wake => Some(&mut policy.lock_on_wake),
        FamilyChange::Login => Some(&mut policy.lock_on_login),
        FamilyChange::DesktopSwitch => Some(&mut policy.lock_on_desktop_switch),
        FamilyChange::Restrict => Some(&mut policy.restrict_store_and_settings),
    };
    if let Some(setting) = setting {
        *setting = !*setting;
        ctrl.set_policy(policy);
    }
    match save(ctrl) {
        Err(_) => Some(Action::Toast(t!("This Family View change is active for this session only. It could not be saved.").into())),
        Ok(()) if matches!(change, FamilyChange::Lock) => Some(Action::Toast(t!("Lock Family View").into())),
        Ok(()) => None,
    }
}

fn family_change(change: FamilyChange) -> Act {
    act(move |bp, f, _| {
        if let Some(notice) = apply_family_change(bp.pin_controller_mut(), change, family_pin::PinLockController::save_to_disk) {
            f.actions.push(notice);
        }
    })
}

pub(super) fn family_pin_rows(bp: &mut BigPicture, key_prefix: &str) -> Vec<Row> {
    let now_secs = net_diag::current_unix_secs().unwrap_or(0);
    let restricted = bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store);
    let pin_ctrl = bp.pin_controller_mut();
    pin_ctrl.tick(now_secs);
    let pin_configured = pin_ctrl.is_configured();
    let pin_state = pin_ctrl.state();
    let pin_policy = pin_ctrl.policy();
    let mut pin_status = match (pin_configured, pin_state) {
        (false, _) => t!("Not configured").to_owned(),
        (true, family_pin::PinLockState::Locked) => {
            t!("PIN configured · Locked").to_owned()
        }
        (true, family_pin::PinLockState::Unlocked) => {
            t!("PIN configured · Unlocked").to_owned()
        }
        (true, family_pin::PinLockState::CooldownUntil(_)) => {
            t!("PIN configured · Cooldown active").to_owned()
        }
    };
    if restricted {
        pin_status.push_str(&format!(" · {}", t!("Restricted by Family View PIN")));
    }

    let mut rows = vec![Row::Info {
        label: t!("Family View PIN").into(),
        value: pin_status,
    }];

    if !pin_configured {
        rows.push(Row::Button {
            key: format!("{key_prefix}-set"),
            icon: icons::KEY,
            label: t!("Set Family View PIN").into(),
            danger: false,
            checked: false,
            act: act(|bp, _, _| {
                let now = net_diag::current_unix_secs().unwrap_or(0);
                bp.open_pin_modal(crate::bigpicture::pin_modal::PinModalPurpose::ConfigureNew, now);
            }),
        });
    } else if matches!(pin_state, family_pin::PinLockState::Unlocked) {
        rows.push(Row::Button {
            key: format!("{key_prefix}-lock"),
            icon: icons::LOCK,
            label: t!("Lock Family View").into(),
            danger: false,
            checked: false,
            act: family_change(FamilyChange::Lock),
        });
        rows.push(Row::Button {
            key: format!("{key_prefix}-set"),
            icon: icons::KEY,
            label: t!("Set Family View PIN").into(),
            danger: false,
            checked: false,
            act: act(|bp, _, _| {
                let now = net_diag::current_unix_secs().unwrap_or(0);
                bp.open_pin_modal(crate::bigpicture::pin_modal::PinModalPurpose::ConfigureNew, now);
            }),
        });
        rows.push(Row::Button {
            key: format!("{key_prefix}-remove"),
            icon: icons::TRASH,
            label: t!("Remove PIN").into(),
            danger: true,
            checked: false,
            act: act(|bp, _, _| {
                let now = net_diag::current_unix_secs().unwrap_or(0);
                bp.open_pin_modal(crate::bigpicture::pin_modal::PinModalPurpose::VerifyToDisable, now);
            }),
        });
    } else {
        rows.push(Row::Button {
            key: format!("{key_prefix}-unlock"),
            icon: icons::LOCK_SIMPLE,
            label: t!("Unlock Family View").into(),
            danger: false,
            checked: false,
            act: act(|bp, _, _| {
                let now = net_diag::current_unix_secs().unwrap_or(0);
                bp.open_pin_modal(crate::bigpicture::pin_modal::PinModalPurpose::Unlock, now);
            }),
        });
    }

    rows.extend([
        toggle(
            format!("{key_prefix}-wake"),
            t!("Lock on wake from sleep"),
            t!("Require your Family View PIN after waking the handheld from sleep."),
            pin_policy.lock_on_wake,
            family_change(FamilyChange::Wake),
        ),
        toggle(
            format!("{key_prefix}-login"),
            t!("Lock on startup / sign-in"),
            t!("Require PIN before entering Big Picture on startup or sign-in."),
            pin_policy.lock_on_login,
            family_change(FamilyChange::Login),
        ),
        toggle(
            format!("{key_prefix}-desktop"),
            t!("Lock when switching to Desktop Mode"),
            t!("Protect switching out of Game Mode with your Lock Screen PIN."),
            pin_policy.lock_on_desktop_switch,
            family_change(FamilyChange::DesktopSwitch),
        ),
        toggle(
            format!("{key_prefix}-restrict"),
            t!("Restrict Store & Settings in Family View"),
            t!("Require PIN unlock to access Store purchases and system settings."),
            pin_policy.restrict_store_and_settings,
            family_change(FamilyChange::Restrict),
        ),
    ]);

    rows
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    fn failed_save(_: &family_pin::PinLockController) -> std::io::Result<()> {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }

    fn assert_session_only(notice: Option<Action>) {
        assert!(matches!(notice, Some(Action::Toast(text)) if text == t!("This Family View change is active for this session only. It could not be saved.")));
    }

    #[test]
    fn lock_stays_enforced_and_warns_if_saving_fails() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        assert_eq!(ctrl.state(), family_pin::PinLockState::Unlocked);
        assert_session_only(apply_family_change(&mut ctrl, FamilyChange::Lock, failed_save));
        assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
        assert!(!ctrl.can_access_surface(family_pin::RestrictedSurface::Store));
        assert!(!ctrl.can_access_surface(family_pin::RestrictedSurface::Settings));
    }

    #[test]
    fn each_policy_change_stays_active_and_warns_if_saving_fails() {
        use family_pin::LockScreenPolicy;
        let off = LockScreenPolicy { lock_on_wake: false, lock_on_login: false,
            lock_on_desktop_switch: false, restrict_store_and_settings: false };
        for (change, expected) in [
            (FamilyChange::Wake, LockScreenPolicy { lock_on_wake: true, ..off }),
            (FamilyChange::Login, LockScreenPolicy { lock_on_login: true, ..off }),
            (FamilyChange::DesktopSwitch, LockScreenPolicy { lock_on_desktop_switch: true, ..off }),
            (FamilyChange::Restrict, LockScreenPolicy { restrict_store_and_settings: true, ..off }),
        ] {
            let mut ctrl = family_pin::PinLockController::unconfigured();
            ctrl.set_policy(off);
            let notice = apply_family_change(&mut ctrl, change, |active| {
                assert_eq!(active.policy(), expected);
                failed_save(active)
            });
            assert_session_only(notice);
            assert_eq!(ctrl.policy(), expected);
        }
    }

    #[test]
    fn successful_writes_keep_the_existing_feedback() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        assert!(matches!(apply_family_change(&mut ctrl, FamilyChange::Lock, |_| Ok(())),
            Some(Action::Toast(text)) if text == t!("Lock Family View")));
        assert!(apply_family_change(&mut ctrl, FamilyChange::Wake, |_| Ok(())).is_none());
    }
}
