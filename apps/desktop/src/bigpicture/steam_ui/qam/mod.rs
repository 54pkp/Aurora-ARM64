//! SteamSkin QAM renderers for the integrated M4 rows only.
pub(crate) mod activity;
pub(crate) mod help;
pub(crate) mod performance;
pub(crate) mod quick_settings;
pub(crate) mod rail;

use crate::bigpicture::menu::DrawerRows;
use crate::bigpicture::steam_skin::SpMetrics;
use crate::builtin::settings::SharedFlags;
use quick_settings::{QuickSettingsAction, QuickSettingsModel};

/// The renderer emits a typed intent. Apply it to the existing shared app
/// preference so notifications and the Settings page have one source of truth.
pub(in crate::bigpicture) fn render_do_not_disturb(rows: &mut DrawerRows<'_>, shared: &SharedFlags) -> bool {
    let model = QuickSettingsModel {
        do_not_disturb: shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb,
    };
    let rect = rows.next_rect(SpMetrics::FIELD_ROW_HEIGHT);
    let action = quick_settings::draw(rows.ui, rows.focus, rect, rows.clip, rows.s, rows.active, &model);
    let Some(QuickSettingsAction::ToggleDoNotDisturb) = action else {
        return false;
    };
    shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = !model.do_not_disturb;
    true
}
