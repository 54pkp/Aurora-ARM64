//! Family controls and PIN settings.
use super::*;

pub(super) fn family_readout_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let mut rows = bp.settings.family_readout.rows(ctx, &f.app.state, FamilyReceiptStamp::now());
    if !bp.in_game() && !f.app.demo {
        rows.insert(0, action_row("family-manage", icons::USERS, t!("Manage your Steam Family"),
            act(|bp, f, _| bp.open(Page::Embedded("bp-family-management".into(), None), f.now))));
    }
    rows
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
            act: act(|bp, f, _| {
                let ctrl = bp.pin_controller_mut();
                ctrl.lock();
                let _ = ctrl.save_to_disk();
                f.actions.push(Action::Toast(t!("Lock Family View").into()));
            }),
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
            act(|bp, _, _| {
                let ctrl = bp.pin_controller_mut();
                let mut pol = ctrl.policy();
                pol.lock_on_wake = !pol.lock_on_wake;
                ctrl.set_policy(pol);
                let _ = ctrl.save_to_disk();
            }),
        ),
        toggle(
            format!("{key_prefix}-login"),
            t!("Lock on startup / sign-in"),
            t!("Require PIN before entering Big Picture on startup or sign-in."),
            pin_policy.lock_on_login,
            act(|bp, _, _| {
                let ctrl = bp.pin_controller_mut();
                let mut pol = ctrl.policy();
                pol.lock_on_login = !pol.lock_on_login;
                ctrl.set_policy(pol);
                let _ = ctrl.save_to_disk();
            }),
        ),
        toggle(
            format!("{key_prefix}-desktop"),
            t!("Lock when switching to Desktop Mode"),
            t!("Protect switching out of Game Mode with your Lock Screen PIN."),
            pin_policy.lock_on_desktop_switch,
            act(|bp, _, _| {
                let ctrl = bp.pin_controller_mut();
                let mut pol = ctrl.policy();
                pol.lock_on_desktop_switch = !pol.lock_on_desktop_switch;
                ctrl.set_policy(pol);
                let _ = ctrl.save_to_disk();
            }),
        ),
        toggle(
            format!("{key_prefix}-restrict"),
            t!("Restrict Store & Settings in Family View"),
            t!("Require PIN unlock to access Store purchases and system settings."),
            pin_policy.restrict_store_and_settings,
            act(|bp, _, _| {
                let ctrl = bp.pin_controller_mut();
                let mut pol = ctrl.policy();
                pol.restrict_store_and_settings = !pol.restrict_store_and_settings;
                ctrl.set_policy(pol);
                let _ = ctrl.save_to_disk();
            }),
        ),
    ]);

    rows
}
