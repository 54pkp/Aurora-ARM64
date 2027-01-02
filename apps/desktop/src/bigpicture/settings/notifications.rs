//! Notification, overlay, appearance, compatibility and keyboard settings.

use super::*;
use super::super::osk;
use client::pads::haptics::HapticUiStrength;
use osk_prefs::OskPositionSurface;

#[path = "notification_provider.rs"]
pub(super) mod notification_provider;
#[path = "startup_movie.rs"]
mod startup_movie_settings;
#[path = "quick_chat.rs"]
pub(in crate::bigpicture) mod quick_chat;

pub(super) const NOTIF_RULES_FILENAME: &str = "notif_rules.json";

// One notification settings view is active on the UI thread. Reset this
// diagnostic when a new SettingsState loads; it carries no policy or profile data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotifRead { Saved, FirstUse, Corrupt, Unreadable }

impl NotifRead {
    fn message(self) -> Option<&'static str> {
        match self {
            Self::Saved => None,
            Self::FirstUse => Some(t!("No saved notification settings were found. Using defaults.")),
            Self::Corrupt => Some(t!("Saved notification settings are damaged. Showing a protected edit view.")),
            Self::Unreadable => Some(t!("Could not read saved notification settings. Showing a protected edit view.")),
        }
    }
}

thread_local! {
    // Keep the read result independent of a subsequent failed save.
    static NOTIF_FILE_STATE: std::cell::Cell<(NotifRead, Option<notif_rules::PolicyWriteError>)> = const {
        std::cell::Cell::new((NotifRead::Saved, None))
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NotifUiScope {
    owner: model::SteamId,
    login_epoch: u64,
    logged_in: bool,
    online: bool,
    visit: u64,
    entered_at: u64,
    in_game: bool,
}

impl NotifUiScope {
    fn current(bp: &BigPicture, frame: &Frame<'_>) -> Self {
        let state = &frame.app.state;
        Self {
            owner: state.steam_id,
            login_epoch: state.launch_epoch,
            logged_in: state.phase == client::state::Phase::LoggedIn,
            online: state.online(),
            visit: bp.page_focus_epoch,
            entered_at: bp.page_since.to_bits(),
            in_game: bp.in_game(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NotifGesture {
    scope: NotifUiScope,
    viewport: egui::ViewportId,
    frame: u64,
    pass: u64,
}

impl NotifGesture {
    fn current(scope: NotifUiScope, ctx: &egui::Context) -> Self {
        Self {
            scope,
            viewport: ctx.viewport_id(),
            frame: ctx.cumulative_frame_nr(),
            pass: ctx.cumulative_pass_nr(),
        }
    }

    fn permits(self, bp: &BigPicture, frame: &Frame<'_>, ctx: &egui::Context) -> bool {
        bp.active && bp.settings.section == NOTIFICATIONS && !frame.app.exiting
            && !ctx.will_discard() && ctx.current_pass_index() == 0
            && crate::bigpicture::handoff::focused(ctx)
            && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
            && !bp.settings.steam_theme_nav.is_open()
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            && self == Self::current(NotifUiScope::current(bp, frame), ctx)
    }
}

// A current-frame action receipt alone cannot identify the start of a
// held contact. Game/launcher projection, group removal and text/view reflow
// can rebuild the rows while that contact still belongs to the old view.
#[derive(Clone, Copy, PartialEq, Eq)]
struct NotifPresentation {
    scope: NotifUiScope,
    layout: Id,
}

#[derive(Clone, Copy)]
struct NotifPresentationWitness {
    presentation: NotifPresentation,
    frame: u64,
    neutral: bool,
    armed: bool,
}

fn observe_notif_presentation(
    ctx: &egui::Context, presentation: NotifPresentation, neutral: bool, eligible: bool,
) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let id = Id::unique(("notif-settings-presentation", ctx.viewport_id()));
    let armed = ctx.data_mut(|data| {
        if !eligible {
            data.remove::<NotifPresentationWitness>(id);
            return false;
        }
        let prior = data.get_temp::<NotifPresentationWitness>(id).filter(|old|
            old.presentation == presentation
                && (old.frame == frame || old.frame.checked_add(1) == Some(frame)));
        let armed = prior.is_some_and(|old| old.armed
            || (old.frame.checked_add(1) == Some(frame) && old.neutral));
        // A repeated/discarded pass cannot turn an earlier non-neutral pass
        // into a new presentation witness.
        let neutral = neutral && prior.is_none_or(|old| old.frame != frame || old.neutral);
        data.insert_temp(id, NotifPresentationWitness { presentation, frame, neutral, armed });
        armed
    });
    if eligible && !armed && neutral { ctx.request_repaint(); }
    armed
}

fn notif_contact_neutral(ctx: &egui::Context, controller_confirm: bool) -> bool {
    !controller_confirm && !ctx.will_discard() && !ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
        || i.pointer.primary_released() || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space)
        || i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)
        || i.key_released(egui::Key::Enter) || i.key_released(egui::Key::Space)
        || i.events.iter().any(|event| matches!(event,
            egui::Event::PointerGone | egui::Event::Touch { .. } | egui::Event::WindowFocused(_))))
}

fn notif_layout_identity(
    rows: &[Row], view: egui::Rect, content: egui::Rect, scale: f32, ppp: f32,
    text_scale: u8, launcher: bool, language: &str,
) -> Id {
    // Only the ordered visible control structure, not preference values or
    // notification contents. The painter still owns exact rectangle/clip.
    let keys: Vec<_> = rows.iter().map(|row| match row {
        Row::Toggle { key, .. } => (0, key.as_str()),
        Row::Button { key, .. } => (1, key.as_str()),
        Row::Choice { key, .. } => (2, key.as_str()),
        Row::Info { label, .. } => (3, label.as_str()),
        _ => (4, ""),
    }).collect();
    let bits = |r: egui::Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
    Id::unique(("notif-settings-layout", keys, bits(view), bits(content), scale.to_bits(),
        ppp.to_bits(), text_scale, launcher, language))
}

// The disk receipt proves bytes, not the identity of the Settings action.
// Keep the exact handoff for touch/A/step and the dropdown's *fresh* pick.
// The account matrix already owns a stronger CM lease and stays untouched.
fn bind_notif_gestures(rows: &mut [Row], gesture: Option<NotifGesture>) {
    let local = |key: &str| key.starts_with("notif-")
        && !key.starts_with("notif-account-") && key != "notif-open-inbox";
    for row in rows {
        match row {
            Row::Toggle { key, act: effect, .. } | Row::Button { key, act: effect, .. }
                if local(key) =>
            {
                let prior = std::mem::replace(effect, act(|_, _, _| {}));
                *effect = match prior {
                    Act::Effect(run) => act(move |bp, frame, ctx| {
                        if gesture.is_some_and(|g| g.permits(bp, frame, ctx)) { run(bp, frame, ctx); }
                    }),
                    other => other,
                };
            }
            Row::Choice { key, step, .. } if local(key) => {
                let run = std::mem::replace(&mut step.run, Box::new(|_, _, _, _| {}));
                step.run = Box::new(move |bp, frame, ctx, change| {
                    if gesture.is_some_and(|g| g.permits(bp, frame, ctx)) { run(bp, frame, ctx, change); }
                });
            }
            _ => {}
        }
    }
}

fn retire_notif_picker(picker: &mut ListedDropdown, ctx: &egui::Context) -> bool {
    if picker.mode_preview.is_some()
        || !picker.opened.as_ref().is_some_and(|(origin, _)| origin.section == NOTIFICATIONS)
    {
        return false;
    }
    // Do not transfer the previous owner's focus bookmark or invoke a
    // generic Settings back action (which can touch another section's state).
    picker.close(ctx).is_some()
}

#[derive(Clone)]
struct NotifVisit {
    path: std::path::PathBuf,
    scope: NotifUiScope,
    frame: u64,
}

fn observe_notif_visit(ctx: &egui::Context, path: std::path::PathBuf, scope: NotifUiScope) -> bool {
    let current = NotifVisit { path, scope, frame: ctx.cumulative_frame_nr() };
    let id = Id::new(("notif-policy-visit", ctx.viewport_id()));
    let preview_id = notification_preview_state_id(ctx);
    ctx.data_mut(|data| {
        let prior = data.get_temp::<NotifVisit>(id);
        let contiguous = |prior: &NotifVisit| {
            prior.path == current.path
                && (prior.frame == current.frame || prior.frame.checked_add(1) == Some(current.frame))
        };
        let continuous = prior.as_ref().is_some_and(|prior|
            contiguous(prior) && prior.scope == current.scope);
        // A preview belongs to a Settings visit, not an observation receipt.
        // Keep it during a same-visit temporary disconnect/eligibility change;
        // the stricter policy/gesture identity still retires edits separately.
        let same_preview_visit = prior.as_ref().is_some_and(|prior| {
            contiguous(prior) && prior.scope.owner == current.scope.owner
                && prior.scope.login_epoch == current.scope.login_epoch
                && prior.scope.logged_in == current.scope.logged_in
                && prior.scope.visit == current.scope.visit
                && prior.scope.entered_at == current.scope.entered_at
        });
        if !same_preview_visit {
            // Remove only the transient category, so both preview and adjacent
            // action derive the existing Achievement unlocked default.
            data.remove::<usize>(preview_id);
        }
        data.insert_temp(id, current);
        !continuous
    })
}

fn load_notif_policy_from_path(path: &std::path::Path) -> std::io::Result<notif_rules::NotificationPolicy> {
    let bytes = notif_rules::read_policy_revision(path)?;
    notif_rules::decode_policy_revision(&bytes)
}

pub(super) fn load_notif_policy_from_disk() -> std::io::Result<notif_rules::NotificationPolicy> {
    load_notif_policy_from_path(&client::store::config_dir().join(NOTIF_RULES_FILENAME))
}

#[cfg(test)]
fn save_notif_policy_to_path(
    path: &std::path::Path,
    policy: &notif_rules::NotificationPolicy,
) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(policy)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    notif_rules::save_policy_json_durable(path, &json)
}

fn apply_live_notif_change(
    current: &mut notif_rules::NotificationPolicy,
    observed: Option<&notif_rules::PolicyObservation>,
    edit: notif_rules::PolicyEdit,
    ctx: &egui::Context,
) -> Option<Action> {
    let path = client::store::config_dir().join(NOTIF_RULES_FILENAME);
    let result = observed.ok_or(notif_rules::PolicyWriteError::Invalid)
        .and_then(|observed| notif_rules::transact_policy(&path, observed, edit,
            |path, json| {
                if client::store::config_dir().join(NOTIF_RULES_FILENAME) != path {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                notif_rules::save_policy_json_durable(path, json)
            }))
        .and_then(|readback| {
            if client::store::config_dir().join(NOTIF_RULES_FILENAME) != path {
                Err(notif_rules::PolicyWriteError::ScopeChanged)
            } else { Ok(readback) }
        });
    if result.is_err() {
        // Reload the actual policy. An error can occur *after* a storage write;
        // do not replay the edit or optimistically install the intended value.
        notif_rules::invalidate_live_policy_readback();
    }
    let feedback = finish_notif_change(current, result);
    // On success the dispatcher already has verified readback.
    ctx.request_repaint();
    feedback
}

fn notif_write_problem_for_lang(error: notif_rules::PolicyWriteError, lang: i18n::Lang) -> &'static str {
    use notif_rules::PolicyWriteError::*;
    match error {
        ScopeChanged => t!("The notification settings source changed. Review the current settings.", @lang lang),
        Conflict => t!("Notification settings changed before confirmation. Review the current values.", @lang lang),
        Invalid => t!("Could not verify the notification settings. Review the current values.", @lang lang),
        TooLarge => match lang {
            i18n::Lang::SimplifiedChinese => "通知设置已达到 64 KiB 容量上限。请先将部分单游戏设置恢复为“使用全局设置”，再保存新更改。",
            i18n::Lang::Russian => "Достигнут лимит размера настроек уведомлений (64 КиБ). Сбросьте часть настроек для отдельных игр на глобальные перед добавлением новых.",
            i18n::Lang::French => "Les paramètres de notification ont atteint la limite de 64 Kio. Réinitialisez certains paramètres par jeu sur le paramètre général avant d'en ajouter d'autres.",
            i18n::Lang::Spanish => "Los ajustes de notificación alcanzaron el límite de 64 KiB. Restablece algunos ajustes por juego al ajuste global antes de añadir más.",
            i18n::Lang::English => "Notification settings reached the 64 KiB storage limit. Reset some per-game overrides to Use global setting before adding more.",
        },
        Failed => t!("Could not confirm the notification change. Check the current settings before retrying.", @lang lang),
    }
}

fn notif_write_problem(error: notif_rules::PolicyWriteError) -> &'static str {
    notif_write_problem_for_lang(error, i18n::language())
}

fn finish_notif_change(
    current: &mut notif_rules::NotificationPolicy,
    result: Result<notif_rules::NotificationPolicy, notif_rules::PolicyWriteError>,
) -> Option<Action> {
    match result {
        Ok(readback) => {
            *current = readback;
            NOTIF_FILE_STATE.set((NotifRead::Saved, None));
            None
        }
        Err(error) => {
            NOTIF_FILE_STATE.set((NOTIF_FILE_STATE.get().0, Some(error)));
            Some(Action::Toast(notif_write_problem(error).into()))
        }
    }
}

fn notif_load_view(
    saved: std::io::Result<notif_rules::NotificationPolicy>,
    active: impl FnOnce() -> notif_rules::NotificationPolicy,
) -> (notif_rules::NotificationPolicy, NotifRead) {
    match saved {
        Ok(policy) => (policy, NotifRead::Saved),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Default::default(), NotifRead::FirstUse),
        // Do not silently unmute a user or expose previews on a damaged file.
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => (active().protected_presentation(), NotifRead::Corrupt),
        Err(_) => (active().protected_presentation(), NotifRead::Unreadable),
    }
}

#[cfg(test)]
fn apply_notif_change(
    current: &mut notif_rules::NotificationPolicy,
    change: impl FnOnce(&mut notif_rules::NotificationPolicy),
    save: impl FnOnce(&notif_rules::NotificationPolicy) -> std::io::Result<()>,
) -> Option<Action> {
    let mut next = current.clone();
    change(&mut next);
    // Toast rendering and filtering read the disk-backed live policy. Do not
    // display an uncommitted choice or promise a session override they cannot see.
    finish_notif_change(current, save(&next).map(|()| next)
        .map_err(|_| notif_rules::PolicyWriteError::Failed))
}

pub(super) const OSK_PREFS_CTX_KEY: &str = "aurora_osk_prefs";
pub(super) const OSK_SCALE_STEPS_PCT: [u8; 11] = [75, 80, 85, 90, 95, 100, 105, 110, 115, 120, 125];
pub(super) const OSK_OPACITY_STEPS_PCT: [u8; 9] = [60, 65, 70, 75, 80, 85, 90, 95, 100];
pub(super) const OSK_TRACKPAD_SENS_STEPS_PCT: [u8; 7] = [50, 75, 100, 125, 150, 175, 200];

pub(super) const CORNERS: [FpsCorner; 5] = [
    FpsCorner::Off,
    FpsCorner::TopLeft,
    FpsCorner::TopRight,
    FpsCorner::BottomLeft,
    FpsCorner::BottomRight,
];

pub(crate) fn step_osk_theme(current: OskThemePreset, delta: i32) -> OskThemePreset {
    step_in(&OskThemePreset::ALL, current, delta)
}

pub(crate) fn step_osk_position(current: OskPositionMode, delta: i32) -> OskPositionMode {
    step_in(&OskPositionMode::ALL, current, delta)
}

pub(super) fn set_osk_position(
    settings: &mut SettingsState, ctx: &egui::Context, target: OskPositionMode,
    save: impl FnOnce(&OskPreferences),
) {
    if !settings.osk_prefs_loaded { return; }
    let mut next = settings.osk_prefs.clone();
    if !next.set_position_for(OskPositionSurface::Desktop, target) {
        publish_osk_prefs(ctx, &settings.osk_prefs);
        return;
    }
    next.sanitize();
    let restore = DesktopPrefSave(DESKTOP_PREF_SAVE.replace(DesktopSaveState::Pending));
    save(&next);
    let receipt = DESKTOP_PREF_SAVE.get();
    drop(restore);
    // The signed host has a unit-returning writer. Its production write
    // must report readback; existing isolated test hosts supply a fake sink.
    if receipt == DesktopSaveState::Confirmed
        || cfg!(test) && receipt == DesktopSaveState::Pending
    {
        settings.osk_prefs = next;
        publish_osk_prefs(ctx, &settings.osk_prefs);
    } else if receipt == DesktopSaveState::Failed {
        // Keep the last confirmed snapshot until this page independently reloads.
        settings.osk_prefs_loaded = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DesktopSaveState { Inactive, Pending, Confirmed, Failed, ReadOnly }

struct DesktopPrefSave(DesktopSaveState);
impl Drop for DesktopPrefSave {
    fn drop(&mut self) { DESKTOP_PREF_SAVE.set(self.0); }
}

// draw_settings_dropdown_host takes a synchronous FnOnce(&OskPreferences)
// without a Frame. Transfer that one save's receipt into its owning egui
// context in publish_osk_prefs; never keep warnings shared across UI frames.
thread_local! {
    static DESKTOP_PREF_SAVE: std::cell::Cell<DesktopSaveState> = const { std::cell::Cell::new(DesktopSaveState::Inactive) };
    static OSK_DROPDOWN_FEEDBACK: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
}
const OSK_WARNING_KEY: &str = "aurora_osk_save_warning";

fn report_osk_save(result: std::io::Result<()>, emit: impl FnOnce(Action)) {
    if let Err(error) = result {
        tracing::warn!(kind = ?error.kind(), "could not persist on-screen keyboard preferences");
        emit(Action::Toast(t!("Settings applied for this session, but failed to save to disk.").into()));
    }
}

#[cfg(test)]
pub(super) fn persist_osk_prefs_or_toast(prefs: &OskPreferences, emit: impl FnOnce(Action)) {
    report_osk_save(prefs.save_to_disk(), emit);
}

// Adapt the signed host's one-argument sink without treating an attempted
// write as a receipt. The caller supplies the actual reviewed before-image.
pub(super) fn desktop_position_receipt(writable: bool, write: impl FnOnce() -> std::io::Result<()>, emit: impl FnOnce(Action)) {
    if DESKTOP_PREF_SAVE.get() != DesktopSaveState::Pending { return; }
    if !writable {
        DESKTOP_PREF_SAVE.set(DesktopSaveState::ReadOnly);
    } else if let Err(error) = write() {
        DESKTOP_PREF_SAVE.set(DesktopSaveState::Failed);
        tracing::warn!(kind = ?error.kind(), "could not confirm desktop keyboard position save");
        emit(Action::Toast(t!("Keyboard setting save could not be confirmed.").into()));
    } else {
        DESKTOP_PREF_SAVE.set(DesktopSaveState::Confirmed);
    }
}

// Keep the legacy one-argument saver available to offline test hosts.
#[cfg(test)]
pub(super) fn persist_osk_prefs(prefs: &OskPreferences) {
    persist_osk_prefs_or_toast(prefs, defer_osk_dropdown_feedback);
}

#[cfg(test)]
fn defer_osk_dropdown_feedback(action: Action) {
    if let Action::Toast(message) = action {
        OSK_DROPDOWN_FEEDBACK.set(Some(message));
    }
}

pub(super) fn publish_osk_prefs(ctx: &egui::Context, prefs: &OskPreferences) {
    let warning = OSK_DROPDOWN_FEEDBACK.take();
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone());
        let id = Id::unique(OSK_WARNING_KEY);
        if let Some(message) = warning {
            d.insert_temp(id, message);
        } else {
            d.remove::<String>(id);
        }
    });
}

pub(super) fn set_osk_theme(
    settings: &mut SettingsState, ctx: &egui::Context, reviewed: OskThemePreset, target: OskThemePreset,
    save: impl FnOnce(&OskPreferences, &OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let before = &settings.osk_prefs;
    if before.theme != reviewed || reviewed == target { return Ok(()); }
    let mut next = before.clone();
    next.theme = target;
    save(before, &next)?;
    settings.osk_prefs = next;
    publish_osk_prefs(ctx, &settings.osk_prefs);
    Ok(())
}

pub(super) fn osk_theme_save_warning(error: std::io::Error) -> Action {
    tracing::warn!(kind = ?error.kind(), "could not confirm on-screen keyboard theme save");
    Action::Toast(t!("Keyboard setting save could not be confirmed.").into())
}

pub(super) fn osk_theme_row(prefs: &OskPreferences, lang: i18n::Lang, visit: osk_position_dropdown::KeyboardPrefsVisit) -> Row {
    let reviewed = prefs.theme;
    let theme_idx = OskThemePreset::ALL.iter().position(|&p| p == prefs.theme).unwrap_or(0);
    choice(
        osk_position_dropdown::THEME_ROW_KEY,
        t!("Keyboard theme"),
        t!("Visual style for the Big Picture on-screen keyboard."),
        prefs.theme.display_name(lang).to_string(),
        theme_idx == 0,
        theme_idx + 1 >= OskThemePreset::ALL.len(),
        step_act(move |bp, f, ctx, delta| {
            if delta == 0 || !keyboard_settings_root(bp) || !bp.settings.osk_prefs_loaded
                || settings_dropdown_open(bp) || !crate::bigpicture::handoff::focused(ctx)
                || ctx.will_discard() || ctx.current_pass_index() != 0 || ctx.viewport_id() != egui::ViewportId::ROOT
                || osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx) != visit
                || f.app.demo || f.app.exiting
            { return; }
            let target = step_osk_theme(reviewed, delta);
            if let Err(error) = set_osk_theme(&mut bp.settings, ctx, reviewed, target, OskPreferences::save_theme_confirmed) {
                f.actions.push(osk_theme_save_warning(error));
            }
        }),
    )
}

// Existing geometry fixtures only inspect the row; never arm an unowned callback.
#[cfg(test)]
pub(super) fn osk_position_row(prefs: &OskPreferences, lang: i18n::Lang) -> Row {
    osk_position_row_for_visit(prefs, lang, None)
}

fn osk_position_row_for_visit(
    prefs: &OskPreferences, lang: i18n::Lang, visit: Option<osk_position_dropdown::PositionPrefsVisit>,
) -> Row {
    let before = prefs.clone();
    let pos_idx = OskPositionMode::ALL.iter().position(|&mode| mode == prefs.position).unwrap_or(0);
    choice(
        osk_position_dropdown::ROW_KEY,
        &i18n::steam_loc_or("#Settings_Keyboard_Location_Desktop", t!("Initial Location (Desktop)")),
        "",
        prefs.position.display_name(lang).to_string(),
        pos_idx == 0,
        pos_idx + 1 >= OskPositionMode::ALL.len(),
        step_act(move |bp, f, ctx, delta| {
            if delta == 0 || !keyboard_settings_root(bp) || !bp.settings.osk_prefs_loaded
                || settings_dropdown_open(bp) || !crate::bigpicture::handoff::focused(ctx)
                || ctx.will_discard() || ctx.current_pass_index() != 0 || ctx.viewport_id() != egui::ViewportId::ROOT
                || visit != Some(osk_position_dropdown::PositionPrefsVisit::for_root(bp, ctx))
                || bp.settings.osk_prefs != before || f.app.demo || f.app.exiting
            { return; }
            let target = step_osk_position(before.position, delta);
            set_osk_position(&mut bp.settings, ctx, target, |next| {
                desktop_position_receipt(true, || OskPreferences::save_position_confirmed(&before, next, OskPositionSurface::Desktop), |a| f.actions.push(a));
            });
        }),
    )
}

pub(crate) fn step_osk_scale_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &OSK_SCALE_STEPS_PCT,
        current.clamp(osk_prefs::SCALE_PCT_MIN, osk_prefs::SCALE_PCT_MAX),
        delta,
    )
}

pub(crate) fn step_osk_opacity_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &OSK_OPACITY_STEPS_PCT,
        current.clamp(osk_prefs::OPACITY_PCT_MIN, osk_prefs::OPACITY_PCT_MAX),
        delta,
    )
}

pub(crate) fn step_osk_trackpad_sensitivity_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &OSK_TRACKPAD_SENS_STEPS_PCT,
        current.clamp(
            osk_prefs::TRACKPAD_SENSITIVITY_MIN,
            osk_prefs::TRACKPAD_SENSITIVITY_MAX,
        ),
        delta,
    )
}

pub(super) fn level_name(level: u8) -> &'static str {
    match level {
        0 => t!("Low"),
        2 => t!("High"),
        _ => t!("Normal"),
    }
}

pub(super) fn speed_name(level: u8) -> &'static str {
    match level {
        0 => t!("Slow"),
        2 => t!("Fast"),
        _ => t!("Normal"),
    }
}

pub(super) fn hour(h: u8) -> String {
    format!("{h:02}:00")
}

/// A local display/notification projection, not Steam social account settings.
pub(super) fn local_chat_notification_rows(popups: bool, hide_previews: bool, popup: Act, preview: Act) -> [Row; 2] {
    [
        toggle("notif-chat", t!("New chat messages"),
            t!("Show a pop-up when a friend messages you."), popups, popup),
        toggle("notif-hide-chat", t!("Hide chat previews"),
            t!("Hide names and messages in pop-ups. Notification history stays visible."),
            hide_previews, preview),
    ]
}

pub(super) fn appearance_identity_and_theme_rows(
    _active_skin: ActiveSkin,
    themes_list: &[(Option<String>, String)],
    active_theme_id: Option<&str>,
) -> Vec<Row> {
    themes_list
        .iter()
        .map(|(id, name)| {
            let selected = id.clone();
            Row::Button {
                key: format!("theme-{}", id.as_deref().unwrap_or("default")),
                icon: icons::PAINT,
                label: name.clone(),
                danger: false,
                checked: id.as_deref() == active_theme_id,
                act: act(move |_, f, _| f.actions.push(Action::ActivateTheme(selected))),
            }
        })
        .collect()
}

pub(super) fn appearance_reload_theme_row() -> Row {
    Row::Button {
        key: "theme-reload".into(),
        icon: icons::REFRESH,
        label: t!("Reload themes").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, _| {
            bp.settings.themes = None;
            f.actions.push(Action::ReloadThemes);
        }),
    }
}

const TOAST_CORNERS: [notif_rules::ToastCorner; 4] = [
    notif_rules::ToastCorner::BottomRight,
    notif_rules::ToastCorner::TopRight,
    notif_rules::ToastCorner::BottomLeft,
    notif_rules::ToastCorner::TopLeft,
];

fn toast_corner_label(corner: notif_rules::ToastCorner) -> &'static str {
    match corner {
        notif_rules::ToastCorner::BottomRight => t!("Bottom right"),
        notif_rules::ToastCorner::TopRight => t!("Top right"),
        notif_rules::ToastCorner::BottomLeft => t!("Bottom left"),
        notif_rules::ToastCorner::TopLeft => t!("Top left"),
    }
}

use notif_rules::{AppNotificationKey, NotificationCategory as EventCategory, PopupSchedule, PresentationChannel as Channel};

fn popup_schedule_label(schedule: PopupSchedule) -> &'static str {
    match schedule {
        PopupSchedule::Always => t!("Always"),
        PopupSchedule::OutsideGames => t!("Outside games"),
        PopupSchedule::Never => t!("Never"),
    }
}

fn channel_disabled_note(
    policy: &notif_rules::NotificationPolicy,
    category: EventCategory,
    channel: Channel,
) -> Option<&'static str> {
    if policy.cell_value(category, channel).is_none() {
        return Some(t!("This event does not have an independent notification channel."));
    }
    if channel == Channel::Sound {
        if !policy.play_popup_sounds {
            return Some(t!("Enable the notification sound setting above first."));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DownloadPlayingPopupReason {
    PolicyApplies, Quiet, SteamOff, PopupOff, WhilePlayingOff, ScanoutUnreachable,
}

fn download_playing_popup_reason(
    policy: &notif_rules::NotificationPolicy, shared_quiet: bool, shared_steam: bool,
    scanout_unreachable: bool,
) -> DownloadPlayingPopupReason {
    // Same policy precedence as PopupPolicy's independent download channel.
    // A presentation route never upgrades saved permission or disables editing.
    if shared_quiet || policy.effective_dnd(true) {
        DownloadPlayingPopupReason::Quiet
    } else if !shared_steam {
        DownloadPlayingPopupReason::SteamOff
    } else if policy.cell_value(EventCategory::DownloadComplete, Channel::Popup) != Some(true) {
        DownloadPlayingPopupReason::PopupOff
    } else if policy.cell_value(EventCategory::DownloadComplete, Channel::WhilePlaying) != Some(true) {
        DownloadPlayingPopupReason::WhilePlayingOff
    } else if scanout_unreachable {
        DownloadPlayingPopupReason::ScanoutUnreachable
    } else {
        DownloadPlayingPopupReason::PolicyApplies
    }
}

impl DownloadPlayingPopupReason {
    fn note(self) -> String {
        match self {
            Self::PolicyApplies => t!("The pop-up and quiet-mode settings still apply.").into(),
            Self::Quiet => format!("{}: {}", t!("Do Not Disturb"), t!("On")),
            Self::SteamOff => format!("{}: {}", t!("Steam notifications"), t!("Off")),
            Self::PopupOff => format!("{}: {}", t!("Download complete pop-ups"), t!("Off")),
            Self::WhilePlayingOff => format!("{}: {}", t!("While playing"), t!("Off")),
            Self::ScanoutUnreachable => format!("{} / {}: {}", t!("Direct scanout"),
                t!("In-game overlay"), t!("Notifications unavailable")),
        }
    }
}

fn save_while_playing_note(category: EventCategory) -> &'static str {
    if Channel::WhilePlaying.supported(category) {
        // The real show_in_game bit applies to both independently selected
        // delivery channels, not only the visual card.
        t!("Allow the selected pop-up and sound during games.")
    } else {
        t!("The pop-up and quiet-mode settings still apply.")
    }
}

// Every retained row is paired to a channel consumed by the live dispatcher.
// Its ID and order do not depend on focus, DND, current event data or save outcome.
fn local_notification_cell(
    policy: &notif_rules::NotificationPolicy,
    observation: Option<&notif_rules::PolicyObservation>,
    readable: bool,
    key: &'static str,
    label: &str,
    category: EventCategory,
    channel: Channel,
    note: &str,
) -> Row {
    let disabled = if readable { channel_disabled_note(policy, category, channel) }
        else { Some(t!("Notifications unavailable")) };
    // All callers are explicit provider-backed cells. Unsupported callers
    // must not render a fabricated checked/unchecked control.
    let Some(on) = policy.cell_value(category, channel) else {
        return Row::Info {
            label: label.into(),
            value: disabled.unwrap_or(t!("Unavailable")).into(),
        };
    };
    let observed = observation.cloned();
    let action = if disabled.is_none() {
        act(move |bp, f, ctx| {
            // The intended target is the original rendered value, not a toggle
            // of an asynchronously replaced policy. Storage rechecks sound gates.
            f.actions.extend(apply_live_notif_change(&mut bp.settings.notif_policy,
                observed.as_ref(), notif_rules::PolicyEdit::Cell(category, channel, !on), ctx));
        })
    } else {
        // A disabled painted row has no edit, even if its callback is retained.
        act(|_, _, _| {})
    };
    toggle_enabled(key, label, disabled.map_or(note, |reason| reason), on, disabled.is_none(), action)
}

fn controller_connection_title() -> String {
    format!("{} / {}", t!("Controller connected"), t!("Controller disconnected"))
}

// Only the three connect-side keys can carry an ordinary mixed action. The
// typed face comes from the exact production observation that built its Act;
// no icon, formatted label or cached account-matrix data grants authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ControllerMixedColumn { Popup, Sound, WhilePlaying }

impl ControllerMixedColumn {
    pub(super) const ALL: [Self; 3] = [Self::Popup, Self::Sound, Self::WhilePlaying];

    pub(super) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|column| column.key() == key)
    }

    pub(super) fn key(self) -> &'static str {
        NOTIFICATION_PAIR_KEYS[1][self as usize]
    }

    fn channel(self) -> Channel {
        match self {
            Self::Popup => Channel::Popup,
            Self::Sound => Channel::Sound,
            Self::WhilePlaying => Channel::WhilePlaying,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ControllerMixedFace {
    pub(super) bits: [bool; 2],
    pub(super) readable: bool,
    pub(super) enabled: bool,
}

impl ControllerMixedFace {
    pub(super) fn observed(policy: &notif_rules::NotificationPolicy, readable: bool,
        channel: Channel) -> Option<Self>
    {
        let bits = policy.controller_connection_cell(channel);
        (bits[0] != bits[1]).then(|| Self {
            bits, readable,
            enabled: readable && channel_disabled_note(policy, EventCategory::ControllerConnected, channel).is_none(),
        })
    }
}

#[derive(Clone, Copy)]
struct ControllerMixedPaintRead {
    gesture: NotifGesture,
    faces: [Option<ControllerMixedFace>; 3],
}

fn controller_mixed_read_key(ctx: &egui::Context) -> Id {
    Id::unique(("w53-mixed-controller-exact-read", ctx.viewport_id()))
}

pub(super) fn ordinary_controller_mixed_face(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    column: ControllerMixedColumn) -> Option<(Id, ControllerMixedFace)>
{
    let key = controller_mixed_read_key(ctx);
    let read = ctx.data(|d| d.get_temp::<ControllerMixedPaintRead>(key))?;
    if !read.gesture.permits(bp, f, ctx) { return None; }
    let s = read.gesture.scope;
    let domain = Id::unique(("w53-mixed-controller-scope", s.owner, s.login_epoch, s.logged_in,
        s.online, s.visit, s.entered_at, s.in_game, read.gesture.viewport, column));
    Some((domain, read.faces[column as usize]?))
}

fn controller_connection_cell(
    policy: &notif_rules::NotificationPolicy,
    observation: Option<&notif_rules::PolicyObservation>,
    readable: bool,
    key: &'static str,
    channel: Channel,
    suffix: &str,
) -> Row {
    let [connected, disconnected] = policy.controller_connection_cell(channel);
    let disabled = if readable {
        channel_disabled_note(policy, EventCategory::ControllerConnected, channel)
    } else {
        Some(t!("Notifications unavailable"))
    };
    let on = connected && disconnected;
    let observed = observation.cloned();
    let apply = act(move |bp, f, ctx| {
        if let Some(reason) = disabled {
            if connected == disconnected { f.actions.push(Action::Toast(reason.into())); }
            return;
        }
        f.actions.extend(apply_live_notif_change(&mut bp.settings.notif_policy,
            observed.as_ref(), notif_rules::PolicyEdit::ControllerConnectionCell(channel, !on), ctx));
    });
    if connected == disconnected {
        return toggle_enabled(key, &format!("{} · {suffix}", controller_connection_title()),
            disabled.unwrap_or_else(|| if channel == Channel::WhilePlaying {
                save_while_playing_note(EventCategory::ControllerConnected)
            } else { t!("Steam notifications and Do Not Disturb still apply.") }),
            on, disabled.is_none(), apply);
    }

    // A mixed cell is an explicit action rather than an unchecked toggle.
    // This representation is also honest when the matrix cannot fit.
    let value = |on| if on { t!("On") } else { t!("Off") };
    let state = format!("{suffix}: {} {} / {} {}",
        t!("Controller connected"), value(connected),
        t!("Controller disconnected"), value(disconnected));
    let label = if let Some(reason) = disabled {
        format!("{state} · {reason}")
    } else {
        format!("{state} → {}", t!("On"))
    };
    action_row(key, if disabled.is_some() { icons::LOCK } else { icons::BELL }, &label, apply)
}

#[cfg(test)]
fn local_notification_event_rows(policy: &notif_rules::NotificationPolicy) -> Vec<Row> {
    local_notification_event_rows_observed(policy, None, true, DownloadPlayingPopupReason::PolicyApplies, false)
}

// The shared application preference remains authoritative as an independent
// privacy guard. This local policy is additionally consumed by live notification
// presentation; editing it does not toggle the shared preference or emit a preview.
fn local_chat_preview_privacy_row(
    policy: &notif_rules::NotificationPolicy,
    observation: Option<&notif_rules::PolicyObservation>,
    shared_hide: bool,
) -> Row {
    let observed = observation.cloned();
    let hide = policy.hide_chat_previews;
    let enabled = observed.is_some();
    let note = if !enabled {
        t!("Notifications unavailable")
    } else if shared_hide {
        t!("The shared chat privacy setting still applies.")
    } else {
        t!("Hide sender and message text where local notification previews are shown.")
    };
    toggle_enabled("notif-local-hide-chat", t!("Hide direct chat previews"), note, hide, enabled,
        act(move |bp, f, ctx| {
            if let Some(observed) = &observed {
                f.actions.extend(apply_live_notif_change(&mut bp.settings.notif_policy,
                    Some(observed), notif_rules::PolicyEdit::ChatPreviewPrivacy(!hide), ctx));
            }
        }))
}

fn local_notification_event_rows_observed(policy: &notif_rules::NotificationPolicy,
    observation: Option<&notif_rules::PolicyObservation>,
    readable: bool, download_playing_reason: DownloadPlayingPopupReason,
    combine_controller: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    rows.push(Row::Info {
        label: t!("Client notifications").into(),
        value: t!("Pop-ups and sound").into(),
    });
    rows.extend([
        local_notification_cell(policy, observation, readable, "notif-achievements",
            t!("Achievement unlocked pop-ups"), EventCategory::AchievementUnlocked, Channel::Popup,
            t!("Show a toast when you earn an achievement.")),
        local_notification_cell(policy, observation, readable, "notif-achievements-sound",
            t!("Achievement unlocked sound"), EventCategory::AchievementUnlocked, Channel::Sound,
            t!("Play a sound for a new confirmed unlock in the current game.")),
        local_notification_cell(policy, observation, readable, "notif-achievements-ingame",
            &format!("{} · {}", event_matrix_title(0), t!("While playing")),
            EventCategory::AchievementUnlocked, Channel::WhilePlaying,
            save_while_playing_note(EventCategory::AchievementUnlocked)),
    ]);
    // The launcher shares the connection preferences, not the dispatcher
    // categories. Reuse the connect-side focus IDs; legacy layouts stay split.
    for (event, category, title) in [
        (1, EventCategory::ControllerConnected, t!("Controller connected")),
        (2, EventCategory::ControllerDisconnected, t!("Controller disconnected")),
        (3, EventCategory::ControllerLowBattery, t!("Controller battery low")),
    ] {
        if combine_controller && event == 2 { continue; }
        for (index, (channel, suffix)) in [
            (Channel::Popup, t!("Pop-ups")),
            (Channel::Sound, t!("Play sound")),
            (Channel::WhilePlaying, t!("While playing")),
        ].into_iter().enumerate() {
            let key = NOTIFICATION_PAIR_KEYS[event][index];
            rows.push(if combine_controller && event == 1 {
                controller_connection_cell(policy, observation, readable, key, channel, suffix)
            } else {
                local_notification_cell(policy, observation, readable, key,
                    &format!("{title} · {suffix}"), category, channel,
                    if channel == Channel::WhilePlaying { save_while_playing_note(category) }
                    else { t!("Steam notifications and Do Not Disturb still apply.") })
            });
        }
    }
    rows.extend([
        local_notification_cell(policy, observation, readable, "notif-downloads",
            t!("Download complete pop-ups"), EventCategory::DownloadComplete, Channel::Popup,
            t!("Show a toast when a game download finishes.")),
        local_notification_cell(policy, observation, readable, "notif-downloads-sound",
            t!("Download complete sound"), EventCategory::DownloadComplete, Channel::Sound,
            t!("Play a sound for a completed download, even when its pop-up is off.")),
        local_notification_cell(policy, observation, readable, "notif-downloads-ingame",
            &format!("{} · {}", event_matrix_title(4), t!("While playing")),
            EventCategory::DownloadComplete, Channel::WhilePlaying,
            &format!("{} {}", save_while_playing_note(EventCategory::DownloadComplete), download_playing_reason.note())),
        local_notification_cell(policy, observation, readable, "notif-screenshot",
            t!("Screenshot saved pop-ups"), EventCategory::ScreenshotSaved, Channel::Popup,
            t!("Screenshot confirmation can remain visible during Do Not Disturb.")),
        local_notification_cell(policy, observation, readable, "notif-screenshot-sound",
            t!("Screenshot saved sound"), EventCategory::ScreenshotSaved, Channel::Sound,
            t!("Play a sound for a confirmed save, even when its pop-up is off.")),
        local_notification_cell(policy, observation, readable, "notif-screenshot-ingame",
            &format!("{} · {}", event_matrix_title(5), t!("While playing")),
            EventCategory::ScreenshotSaved, Channel::WhilePlaying,
            save_while_playing_note(EventCategory::ScreenshotSaved)),
    ]);
    for (key, (channel, suffix, note)) in NOTIFICATION_PAIR_KEYS[6].into_iter().zip([
        (Channel::Popup, t!("Pop-ups"), t!("Show a save confirmation even during Do Not Disturb.")),
        (Channel::Sound, t!("Play sound"), t!("Play a sound for a confirmed save, even when its pop-up is off.")),
        (Channel::WhilePlaying, t!("While playing"), save_while_playing_note(EventCategory::RecordingSaved)),
    ]) {
        rows.push(local_notification_cell(policy, observation, readable, key,
            &format!("{} · {suffix}", event_matrix_title(6)), EventCategory::RecordingSaved, channel, note));
    }
    rows.push(Row::Info {
        label: t!("Friends notifications").into(),
        value: t!("Pop-ups").into(),
    });
    rows.extend([
        local_notification_cell(policy, observation, readable, "notif-chat-message-toast",
            &format!("{} · {}", t!("New chat messages"), t!("Pop-ups")), EventCategory::ChatMessage, Channel::Popup,
            t!("The shared chat, Steam inbox and quiet-mode settings still apply.")),
        local_notification_cell(policy, observation, readable, "notif-chat-message-sound",
            t!("Direct chat message sound"), EventCategory::ChatMessage, Channel::Sound,
            &format!("{} · {}", t!("Direct chat message sound"),
                t!("Play a sound for incoming messages without showing their contents."))),
        local_notification_cell(policy, observation, readable, "notif-chat-message-ingame",
            &format!("{} · {}", t!("New chat messages"), t!("While playing")), EventCategory::ChatMessage, Channel::WhilePlaying,
            save_while_playing_note(EventCategory::ChatMessage)),
        local_notification_cell(policy, observation, readable, "notif-friend-online",
            t!("Friend online pop-ups"), EventCategory::FriendOnline, Channel::Popup,
            t!("Steam notifications and Do Not Disturb still apply.")),
        local_notification_cell(policy, observation, readable, "notif-friend-online-sound",
            t!("Friend online sound"), EventCategory::FriendOnline, Channel::Sound,
            t!("Steam notifications and Do Not Disturb still apply.")),
        local_notification_cell(policy, observation, readable, "notif-friend-online-ingame",
            t!("Friend online notifications while playing"), EventCategory::FriendOnline, Channel::WhilePlaying,
            save_while_playing_note(EventCategory::FriendOnline)),
        local_notification_cell(policy, observation, readable, "notif-friend-ingame",
            t!("Friend game start pop-ups"), EventCategory::FriendInGame, Channel::Popup,
            t!("Steam notifications and Do Not Disturb still apply.")),
        local_notification_cell(policy, observation, readable, "notif-friend-ingame-sound",
            t!("Friend game start sound"), EventCategory::FriendInGame, Channel::Sound,
            t!("Steam notifications and Do Not Disturb still apply.")),
        local_notification_cell(policy, observation, readable, "notif-friend-ingame-while-playing",
            t!("Friend game start notifications while playing"), EventCategory::FriendInGame, Channel::WhilePlaying,
            save_while_playing_note(EventCategory::FriendInGame)),
        local_notification_cell(policy, observation, readable, NOTIFICATION_PAIR_KEYS[10][0],
            &format!("{} · {}", t!("Chat room messages"), t!("Pop-ups")), EventCategory::ChatRoomMessage, Channel::Popup,
            t!("The pop-up and quiet-mode settings still apply.")),
        local_notification_cell(policy, observation, readable, NOTIFICATION_PAIR_KEYS[10][1],
            &format!("{} · {}", t!("Chat room messages"), t!("Play sound")), EventCategory::ChatRoomMessage, Channel::Sound,
            t!("Play a sound for incoming messages without showing their contents.")),
        local_notification_cell(policy, observation, readable, NOTIFICATION_PAIR_KEYS[10][2],
            &format!("{} · {}", t!("Chat room messages"), t!("While playing")), EventCategory::ChatRoomMessage,
            Channel::WhilePlaying, save_while_playing_note(EventCategory::ChatRoomMessage)),
    ]);
    rows
}


/// Provider-backed event triplets in their exact displayed matrix order.
pub(super) const NOTIFICATION_PAIR_KEYS: [[&str; 3]; 11] = [
    ["notif-achievements", "notif-achievements-sound", "notif-achievements-ingame"],
    ["notif-controller-connected", "notif-controller-connected-sound", "notif-controller-connected-ingame"],
    ["notif-controller-disconnected", "notif-controller-disconnected-sound", "notif-controller-disconnected-ingame"],
    ["notif-controller-battery", "notif-controller-battery-sound", "notif-controller-battery-ingame"],
    ["notif-downloads", "notif-downloads-sound", "notif-downloads-ingame"],
    ["notif-screenshot", "notif-screenshot-sound", "notif-screenshot-ingame"],
    ["notif-recording", "notif-recording-sound", "notif-recording-ingame"],
    ["notif-friend-ingame", "notif-friend-ingame-sound", "notif-friend-ingame-while-playing"],
    ["notif-friend-online", "notif-friend-online-sound", "notif-friend-online-ingame"],
    ["notif-chat-message-toast", "notif-chat-message-sound", "notif-chat-message-ingame"],
    ["notif-chat-room-toast", "notif-chat-room-sound", "notif-chat-room-ingame"],
];

fn event_matrix_title(index: usize) -> &'static str {
    match index {
        0 => t!("Achievement unlocked"),
        1 => t!("Controller connected"),
        2 => t!("Controller disconnected"),
        3 => t!("Controller battery low"),
        4 => t!("Download complete"),
        5 => t!("Screenshot saved"),
        6 => t!("Recording or replay saved"),
        7 => t!("Friend starts a game"),
        8 => t!("Friend online"),
        9 => t!("New chat messages"),
        10 => t!("Chat room messages"),
        _ => unreachable!("validated event matrix index"),
    }
}

#[cfg(test)]
#[test]
fn w52_notification_matrix_rejects_old_touch_after_readback_at_three_scales() {
    use crate::bigpicture::steam_ui::settings_paint::{
        account_email_matrix_geometry, paint_account_notification_checkbox,
    };
    use crate::bigpicture::focus::Hit;
    use crate::test_textures::FrameTextures;
    use egui::{Color32, Event, FontId, Modifiers, PointerButton, Pos2, Rect, Sense, Vec2};

    for scale in [1.0, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(590.0, 464.0));
        let sticky = Rect::from_min_max(egui::pos2(28.0, 41.0), egui::pos2(554.0, 110.0));
        let body_clip = Rect::from_min_max(egui::pos2(28.0, sticky.bottom()), egui::pos2(554.0, 443.0));
        // Synthetic long label on the final visible row, below a sticky header.
        let row = Rect::from_min_size(egui::pos2(28.0, 201.0), Vec2::new(526.0, 216.0));
        let layout = account_email_matrix_geometry(row, scale).unwrap();
        let (mail, feed) = (layout.cells[0], layout.cells[3]);
        let id = Id::unique(("notifications-fixture", 8, 3)); // same event + Feed across refresh
        let scope = (7, 9, 4, egui::ViewportId::ROOT);
        let mut time = 0.0;
        let mut frame = |events: Vec<Event>, value: bool, enabled: bool| {
            time += 1.0/60.0;
            let mut accepted = false;
            let mut out = ctx.run_ui(egui::RawInput { focused:true, screen_rect: Some(screen),
                time: Some(time), events, ..Default::default() }, |ui| {
                let painter = ui.painter();
                let label = painter.layout(
                    "Benachrichtigungen zu Antworten auf abonnierte Diskussionen und Beiträgen".into(),
                    FontId::proportional(15.0*scale), Color32::WHITE, layout.label.width());
                assert!(label.size().y <= row.height());
                painter.with_clip_rect(layout.label).galley(layout.label.min,label,Color32::WHITE);
                let fixed = paint_account_notification_checkbox(painter, mail, true, false, scale);
                let actual = paint_account_notification_checkbox(painter, feed, value, enabled, scale);
                assert!(mail.contains_rect(fixed) && feed.contains_rect(actual));
                assert!(body_clip.contains_rect(feed) && !feed.intersects(sticky));
                let body = dropdowns::W21BodyInput { native:true, active:true, scrolling:false,
                    direction:None, clip:body_clip, reveal: std::cell::Cell::new(None) };
                if enabled {
                    let response=ui.interact(feed,id,Sense::click());
                    let hit=Hit { focused:true, activated:response.clicked(), glow:0.0,
                        response: Some(response) };
                    let contact = account_matrix_contact(Some(scope),value);
                    accepted |= body.activate_scoped(ui,id,&hit,feed,Some(actual),body_clip,contact)
                        == dropdowns::W21BodyActivation::Pointer;
                } else {
                    assert!(hold_locked_matrix_focus(id, Some(id), Some(id), true));
                    // The original fixed Email cell never becomes a navigation source.
                    assert!(!hold_locked_matrix_focus(id.with("fixed-mail"), Some(id), Some(id), true));
                }
            });
            textures.finish(&mut out);
            accepted
        };
        let at = |pos, pressed| Event::PointerButton { pos, button:PointerButton::Primary,
            pressed, modifiers:Modifiers::NONE };
        let c=feed.center();
        assert!(!frame(vec![Event::PointerMoved(c)], false, true));
        assert!(!frame(vec![at(c,true)], false, true));
        assert!(!frame(vec![], true, true)); // same placement and control ID, changed readback
        assert!(!frame(vec![], true, true)); // enough time for newer paint proof to stabilize
        assert!(!frame(vec![at(c,false)], true, true));
        assert!(!frame(vec![at(c,true)], true, true));
        assert!(frame(vec![at(c,false)], true, true)); // independent new contact
        assert!(!frame(vec![at(c,true)], true, true));
        assert!(!frame(vec![], true, false)); // linked or waiting
        assert!(!frame(vec![at(c,false)], true, true));
    }
}

pub(super) fn account_matrix_contact(
    scope: Option<(model::SteamId, u64, u64, egui::ViewportId)>, readback: bool,
) -> Option<Id> {
    scope.map(|scope| Id::unique(("w52-notif-account-contact", scope, readback)))
}

// Only retain an already-focused, previously witnessed control. This is a
// navigation source, not a new stop, touch region, or submission target.
pub(super) fn hold_locked_matrix_focus<T: Copy + Eq>(
    cell: T, current: Option<T>, witnessed: Option<T>, current_body: bool,
) -> bool {
    current_body && current == Some(cell) && witnessed == Some(cell)
}

// Pick from the painter's ordered IDs rather than walking the static
// provider catalogue. Catalogue coordinates identify a channel and category;
// they are not display indices after a subsection is inserted or reordered.
pub(super) fn four_column_neighbour<T: Copy + Eq>(
    source: T, dir: Dir, rendered: &[T], address: impl Fn(T) -> Option<(usize, usize)>,
) -> Option<T> {
    let index = rendered.iter().position(|id| *id == source)?;
    let (row, column) = address(source)?;
    let next = |id: &T| address(*id).is_some_and(|(r, c)| match dir {
        Dir::Left => r == row && c < column,
        Dir::Right => r == row && c > column,
        Dir::Up | Dir::Down => r != row && c == column,
    });
    match dir {
        Dir::Left | Dir::Up => rendered[..index].iter().rev().copied().find(next),
        Dir::Right | Dir::Down => rendered[index + 1..].iter().copied().find(next),
    }
}

// Some rows have only Email (and others have no selectable Email). At an
// exhausted vertical edge a geometric nearest neighbour can be diagonal.
// Allow a normal exit to an ordinary control, but never substitute another
// matrix column. Find the real following/preceding body control if present.
pub(super) fn four_column_edge<T: Copy + Eq>(
    source: T, dir: Dir, matrix: &[T], body: &[T], tentative: Option<T>,
) -> Option<T> {
    if !matrix.contains(&source) { return None; }
    match dir {
        Dir::Left => None, // intentional left-edge rail navigation
        Dir::Right => Some(source),
        Dir::Up | Dir::Down => {
            if tentative.is_some_and(|id| !matrix.contains(&id)) { return None; }
            let exit = if dir == Dir::Up {
                matrix.first().and_then(|edge| body.iter().position(|id| id == edge))
                    .and_then(|idx| body[..idx].last())
            } else {
                matrix.last().and_then(|edge| body.iter().position(|id| id == edge))
                    .and_then(|idx| body.get(idx + 1))
            };
            Some(exit.copied().filter(|id| !matrix.contains(id)).unwrap_or(source))
        }
    }
}

#[cfg(test)]
mod w52_email_nav_tests {
    use super::{four_column_edge, four_column_neighbour, Dir};

    #[test]
    fn w52_notification_navigation_uses_painted_subsection_order_and_keeps_channel() {
        // Rendered order intentionally differs from catalogue order; disabled
        // cells and mail-only rows have no synthetic counterpart in other columns.
        let cells = [(6,0), (6,1), (6,3), (9,0), (2,0), (2,2), (2,3), (5,2)];
        let go = |from, dir| four_column_neighbour(from, dir, &cells, Some);
        assert_eq!(go((6,0), Dir::Down), Some((9,0)));
        assert_eq!(go((9,0), Dir::Down), Some((2,0)));
        assert_eq!(go((2,0), Dir::Up), Some((9,0)));
        assert_eq!(go((6,3), Dir::Down), Some((2,3)));
        assert_eq!(go((2,2), Dir::Down), Some((5,2)));
        assert_eq!(go((6,1), Dir::Right), Some((6,3)));
        assert_eq!(go((2,2), Dir::Left), Some((2,0)));
        assert_eq!(go((9,0), Dir::Right), None);
        assert_eq!(go((6,2), Dir::Right), None); // not registered
    }

    #[test]
    fn w52_locked_matrix_focus_is_only_the_witnessed_current_navigation_source() {
        use super::hold_locked_matrix_focus;
        assert!(hold_locked_matrix_focus(7, Some(7), Some(7), true));
        assert!(!hold_locked_matrix_focus(7, Some(7), Some(7), false));
        assert!(!hold_locked_matrix_focus(7, Some(7), Some(8), true));
        assert!(!hold_locked_matrix_focus(7, Some(8), Some(7), true));
        assert!(!hold_locked_matrix_focus(7, Some(7), None, true));
    }

    #[test]
    fn w52_notification_navigation_never_substitutes_a_diagonal_at_an_edge() {
        // Last mobile control above sparse mail-only rows; pressing Down
        // may exit the grid, never select a creator's email instead.
        let grid = [11, 12, 20, 30];
        let body = [8, 11, 12, 20, 30, 99];
        assert_eq!(four_column_edge(12, Dir::Down, &grid, &body, Some(20)), Some(99));
        assert_eq!(four_column_edge(11, Dir::Up, &grid, &body, Some(12)), Some(8));
        assert_eq!(four_column_edge(12, Dir::Down, &grid, &grid, Some(20)), Some(12));
        assert_eq!(four_column_edge(12, Dir::Down, &grid, &body, Some(99)), None);
        assert_eq!(four_column_edge(30, Dir::Right, &grid, &body, None), Some(30));
        assert_eq!(four_column_edge(20, Dir::Left, &grid, &body, Some(8)), None);
        assert_eq!(four_column_edge(8, Dir::Down, &grid, &body, Some(11)), None);
    }
}

pub(super) struct NotificationMatrixCell {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) note: String,
    pub(super) on: bool,
    pub(super) enabled: bool,
    pub(super) mixed: bool,
    pub(super) act: Act,
}

pub(super) enum NotificationLayoutRow {
    Ordinary(Row),
    Heading { label: String, columns: bool },
    Pair { label: String, popup: NotificationMatrixCell, sound: NotificationMatrixCell },
    AccountHeading { label: String },
    Account { label: &'static str, cells: [NotificationMatrixCell; 3], email: AccountEmailCell },
    AccountMailOnly { label: &'static str, email: AccountEmailCell },
}

pub(super) enum AccountEmailCell {
    Blank,
    Fixed,
    Optional(Option<NotificationMatrixCell>),
}

fn matrix_cell(row: Row) -> NotificationMatrixCell {
    let Row::Toggle { key, label, note, on, enabled, act } = row
        else { unreachable!("validated event matrix cell"); };
    NotificationMatrixCell { key, label, note, on, enabled, mixed: false, act }
}

fn local_matrix_cell(row: Row) -> NotificationMatrixCell {
    match row {
        Row::Button { key, icon, label, act, .. } => NotificationMatrixCell {
            key,
            note: label.clone(),
            label,
            on: false,
            enabled: icon != icons::LOCK,
            mixed: true,
            act,
        },
        row => matrix_cell(row),
    }
}

/// Convert only the complete, exact known provider row block. This is a move
/// of the original one-shot actions and their actual readback/availability,
/// not a copy or a new notification backend. Unrecognized or unsupported
/// shapes retain every original row (including Info) in their original order.
pub(super) fn notification_matrix_layout(rows: Vec<Row>, paired: bool) -> (Vec<NotificationLayoutRow>, bool) {
    use NotificationLayoutRow::*;
    let start = rows.iter().position(|row| matches!(row,
        Row::Toggle { key, .. } if key == NOTIFICATION_PAIR_KEYS[0][0]))
        .and_then(|i| i.checked_sub(1));
    // The single connection row preserves the connect-side stable keys.
    // Both source shapes are checked exactly before moving any actions.
    let combined = start.and_then(|i| rows.get(i + 7)).is_some_and(|row|
        matches!(row, Row::Toggle { key, .. } if key == NOTIFICATION_PAIR_KEYS[3][0]));
    let (friends_heading, events): (usize, &[(usize, usize)]) = if combined {
        (19, &[(0,1), (1,4), (3,7), (4,10), (5,13), (6,16), (7,26), (8,23), (9,20), (10,29)])
    } else {
        (22, &[(0,1), (1,4), (2,7), (3,10), (4,13), (5,16), (6,19), (7,29), (8,26), (9,23), (10,32)])
    };
    let block_len = 2 + events.len() * 3;
    let valid = paired && start.is_some_and(|start| {
        rows.get(start..start + block_len).is_some_and(|block| {
            matches!(&block[0], Row::Info { label, .. } if label == t!("Client notifications"))
                && matches!(&block[friends_heading], Row::Info { label, .. } if label == t!("Friends notifications"))
                && events.iter().all(|&(event, offset)| {
                    NOTIFICATION_PAIR_KEYS[event].iter().enumerate().all(|(channel, key)| {
                        let row = &block[offset + channel];
                        matches!(row, Row::Toggle { key: actual, .. } if actual.as_str() == *key)
                            || (combined && event == 1 && matches!(row,
                                Row::Button { key: actual, icon, danger: false, checked: false, .. }
                                if actual.as_str() == *key && (*icon == icons::BELL || *icon == icons::LOCK)))
                    })
                })
        })
    });
    if !valid { return (rows.into_iter().map(Ordinary).collect(), false); }
    let start = start.expect("validated source block");
    let mut rows: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
    let mut output: Vec<_> = rows[..start].iter_mut().map(|r| Ordinary(r.take().unwrap())).collect();
    let mut while_playing = Vec::new();
    for &(event, offset) in events {
        if event == 0 || event == 7 {
            let heading = start + if event == 0 { 0 } else { friends_heading };
            let Row::Info { label, .. } = rows[heading].take().unwrap() else { unreachable!() };
            output.push(Heading { label, columns: true });
        }
        let popup = local_matrix_cell(rows[start + offset].take().unwrap());
        let sound = local_matrix_cell(rows[start + offset + 1].take().unwrap());
        let label = if combined && event == 1 {
            controller_connection_title()
        } else {
            event_matrix_title(event).into()
        };
        output.push(Pair { label, popup, sound });
        // While-playing is a third real condition, not a duplicate popup or
        // sound column. Keep it as a dedicated group with its original action.
        while_playing.push(Ordinary(rows[start + offset + 2].take().unwrap()));
    }
    output.push(Heading { label: t!("While playing").into(), columns: false });
    output.extend(while_playing);
    output.extend(rows[start + block_len..].iter_mut().map(|r| Ordinary(r.take().unwrap())));
    debug_assert!(rows.into_iter().all(|r| r.is_none()));
    (output, true)
}

#[cfg(test)]
pub(super) fn ordinary_controller_mixed_fixture(policy: &notif_rules::NotificationPolicy,
    readable: bool, paired: bool, column: ControllerMixedColumn) -> (String, ControllerMixedFace)
{
    let channel = column.channel();
    let (rows, paired_result) = notification_matrix_layout(local_notification_event_rows_observed(
        policy, None, readable, DownloadPlayingPopupReason::PolicyApplies, true), paired);
    assert_eq!(paired_result, paired);
    let face = ControllerMixedFace::observed(policy, readable, channel).expect("actual mixed readback");
    let label = rows.into_iter().find_map(|row| match row {
        NotificationLayoutRow::Ordinary(Row::Button { key, label, .. })
            if ControllerMixedColumn::from_key(&key) == Some(column) => Some(label),
        _ => None,
    }).expect("the actual ordinary consumer, not a paired cell");
    (label, face)
}

/// Move each original typed email Act at most once, with its own confirmation
/// buttons. The delivery triple is still recognized using the original keys.
struct MatrixMailRow {
    option: client::EmailOption,
    cell: NotificationMatrixCell,
    review: Vec<NotificationLayoutRow>,
}

fn take_matrix_mail(
    rows: &mut Vec<MatrixMailRow>, option: client::EmailOption,
) -> (AccountEmailCell, Vec<NotificationLayoutRow>) {
    match rows.iter().position(|row| row.option == option) {
        Some(index) => {
            let row = rows.remove(index);
            (AccountEmailCell::Optional(Some(row.cell)), row.review)
        }
        None => (AccountEmailCell::Optional(None), Vec::new()),
    }
}

fn append_matrix_mail_group(
    output: &mut Vec<NotificationLayoutRow>, rows: &mut Vec<MatrixMailRow>,
    seen: &mut Vec<client::EmailOption>, group: notification_provider::Group, include: bool,
) {
    if !include {return;}
    for &option in notification_provider::group_email(group) {
        if seen.contains(&option) {continue;}
        let Some(label)=notification_provider::notification_email::option_label(option) else{continue;};
        let (email,review)=take_matrix_mail(rows,option);
        output.push(NotificationLayoutRow::AccountMailOnly{label,email});
        output.extend(review);
        seen.push(option);
    }
}

pub(super) fn account_notification_layout(rows: Vec<NotificationLayoutRow>, enabled: bool)
    -> Vec<NotificationLayoutRow>
{
    use NotificationLayoutRow::*;
    use notification_provider::{notification_email as email, MatrixEmail};
    let include = rows.iter().any(|row| match row {
        Ordinary(Row::Button{key,..}) => email::matrix_anchor(key),
        Ordinary(Row::Info{label,..}) => label==t!("Email preferences"),
        _ => false,
    });
    if !enabled {
        if !include {return rows;}
        // A narrow pane cannot fit four safe targets. Keep every real
        // original action in its labeled fallback and add the four known
        // fixed email observations only for complete delivery triples.
        let mut input=std::collections::VecDeque::from(rows);
        let mut out=Vec::new();
        while !input.is_empty() {
            let position=|offset| match input.get(offset) {
                Some(Ordinary(Row::Toggle{key,..}))=>notification_provider::matrix_position(key),
                _=>None,
            };
            if let Some((row,0))=position(0)
                && position(1)==Some((row,1))&&position(2)==Some((row,2))
                && let Some(key)=notification_provider::fixed_email_fallback_key(row)
                && let Some((label,_))=notification_provider::matrix_labels(row)
            {
                for _ in 0..3 {out.push(input.pop_front().unwrap());}
                let label=format!("{label} — {}",t!("Email"));
                out.push(Ordinary(toggle_enabled(key,&label,"",true,false,act(|_,_,_|{}))));
            } else {
                out.push(input.pop_front().unwrap());
            }
        }
        return out;
    }
    let mut seen_source=Vec::new();
    if rows.iter().any(|row| {
        let Ordinary(Row::Toggle{key,..})=row else{return false;};
        let Some(option)=email::matrix_option(key) else{return false;};
        if seen_source.contains(&option){true}else{seen_source.push(option);false}
    }) {return rows;} // malformed source: never duplicate or guess a write.
    let mut input: std::collections::VecDeque<_> = rows.into();
    let mut other=std::collections::VecDeque::new();
    let mut mail=Vec::new();
    let mut global=Vec::new();
    while let Some(row)=input.pop_front() {
        let option=match &row {
            Ordinary(Row::Toggle{key,..}) if include => email::matrix_option(key),
            _=>None,
        };
        let global_row=matches!(&row,Ordinary(Row::Toggle{key,..}) if include &&
            email::option_key(client::EmailOption::AllMarketing)==Some(key.as_str()));
        if option.is_some() || global_row {
            let mut review=Vec::new();
            while matches!(input.front(),Some(Ordinary(Row::Button{key,..})) if email::matrix_review_button(key)) {
                review.push(input.pop_front().unwrap());
            }
            if let Some(option)=option {
                let Ordinary(row)=row else{unreachable!()};
                mail.push(MatrixMailRow{option,cell:matrix_cell(row),review});
            } else {
                global.push(row);
                global.extend(review);
            }
        } else {other.push_back(row);}
    }
    let mut input=other;
    let mut output=Vec::new();
    let mut seen=Vec::new();
    let mut emitted=Vec::new();
    let mut account_end=0;
    let mut group=None;
    let triple = |input: &std::collections::VecDeque<NotificationLayoutRow>, offset: usize| {
        let position = |i| match input.get(offset+i)? {
            Ordinary(Row::Toggle {key,..}) => notification_provider::matrix_position(key),
            _ => None,
        };
        let (row,0) = position(0)? else {return None;};
        if position(1)!=Some((row,1)) || position(2)!=Some((row,2)){return None;}
        Some((row,notification_provider::matrix_labels(row)?.0,notification_provider::matrix_group(row)?))
    };
    while let Some(front) = input.front() {
        if let Ordinary(Row::Info {label,value}) = front
            && value.is_empty() && triple(&input,1).is_some_and(|(_,_,g)| g.label()==label.as_str())
        {
            if let Some(old)=group.take() {
                append_matrix_mail_group(&mut output,&mut mail,&mut seen,old,include);
                account_end=output.len();
            }
            let Ordinary(Row::Info {label,..})=input.pop_front().unwrap() else {unreachable!()};
            group=triple(&input,0).map(|(_,_,g)|g);
            if let Some(g)=group {
                if include {
                    for missing in notification_provider::MATRIX_GROUPS.into_iter().take_while(|prior|*prior!=g) {
                        if !emitted.contains(&missing) && !notification_provider::group_email(missing).is_empty() {
                            output.push(AccountHeading{label:missing.label().into()});
                            append_matrix_mail_group(&mut output,&mut mail,&mut seen,missing,true);
                            emitted.push(missing);
                        }
                    }
                }
                emitted.push(g);
            }
            output.push(AccountHeading{label});
            account_end=output.len();
        } else if let Some((row,label,g))=triple(&input,0)
            && group==Some(g)
        {
            let cells=std::array::from_fn(|_|{
                let Ordinary(row)=input.pop_front().expect("validated three cells") else {unreachable!()};
                matrix_cell(row)
            });
            let (email,review)=match notification_provider::matrix_email(row) {
                MatrixEmail::Blank=>(AccountEmailCell::Blank,Vec::new()),
                MatrixEmail::Fixed=>(AccountEmailCell::Fixed,Vec::new()),
                MatrixEmail::Optional(option)=>{
                    seen.push(option);
                    take_matrix_mail(&mut mail,option)
                }
            };
            output.push(Account{label,cells,email});
            output.extend(review);
            account_end=output.len();
        } else {
            if let Some(g)=group.take(){
                append_matrix_mail_group(&mut output,&mut mail,&mut seen,g,include);
                account_end=output.len();
            }
            let row=input.pop_front().unwrap();
            let anchor=matches!(&row,Ordinary(Row::Button{key,..}) if email::matrix_anchor(key))
                || matches!(&row,Ordinary(Row::Info{label,..}) if label==t!("Account notification preferences") || label==t!("Email preferences"));
            output.push(row);
            if anchor{account_end=output.len();}
        }
    }
    if let Some(g)=group {
        append_matrix_mail_group(&mut output,&mut mail,&mut seen,g,include);
        account_end=output.len();
    }
    if include {
        let mut tail=Vec::new();
        for g in notification_provider::MATRIX_GROUPS {
            if !emitted.contains(&g) && !notification_provider::group_email(g).is_empty() {
                tail.push(AccountHeading{label:g.label().into()});
                append_matrix_mail_group(&mut tail,&mut mail,&mut seen,g,true);
            }
        }
        // A globally opted-out account still shows the four fixed checks.
        // The explicit marketing preference/review belongs after the matrix.
        tail.extend(global);
        // Defensive fallback: no original one-shot Act is dropped if a future
        // mapped catalogue omits a cell. The current exact mapping exhausts mail.
        for row in mail {
            let NotificationMatrixCell{key,label,note,on,enabled,act,..}=row.cell;
            tail.push(Ordinary(Row::Toggle{key,label,note,on,enabled,act}));
            tail.extend(row.review);
        }
        output.splice(account_end..account_end,tail);
    }
    output
}

#[test]
fn w52_account_email_matrix_moves_exact_cells_and_review_without_inventing_delivery_bits() {
    use NotificationLayoutRow::*;
    use AccountEmailCell::*;
    use client::EmailOption::*;
    use notification_provider::{notification_email as email,MatrixEmail,Group};
    let row=|option| Ordinary(toggle_enabled(email::option_key(option).unwrap(),
        email::option_label(option).unwrap(),"",true,true,act(|_,_,_|{})));
    let button=|key:&str| Ordinary(action_row(key,icons::BELL,"fixture",act(|_,_,_|{})));
    let mut source=vec![button("notif-account-email-open"),row(AllMarketing),row(PartnerMessages),
        row(SeasonalPromo),button("notif-account-email-cancel"),button("notif-account-email-confirm"),
        row(WishlistSales),row(CreatorHomeReleases)];
    for (group,cat) in [(Group::Store,0),(Group::Personal,4)] {
        source.push(Ordinary(Row::Info{label:group.label().into(),value:String::new()}));
        for col in 0..3 {
            source.push(Ordinary(toggle_enabled(notification_provider::matrix_key(cat,col).unwrap(),
                "delivery","",true,col!=2,act(|_,_,_|{}))));
        }
    }
    let result=account_notification_layout(source,true);
    let seasonal=result.iter().position(|r|matches!(r,Account{email:Optional(Some(c)),..}
        if c.key==email::option_key(SeasonalPromo).unwrap())).unwrap();
    assert!(matches!(&result[seasonal+1],Ordinary(Row::Button{key,..}) if key=="notif-account-email-cancel"));
    assert!(matches!(&result[seasonal+2],Ordinary(Row::Button{key,..}) if key=="notif-account-email-confirm"));
    assert_eq!(result.iter().filter(|r|matches!(r,Account{email:Fixed,..})).count(),1);
    assert!(result.iter().any(|r|matches!(r,AccountMailOnly{email:Optional(Some(c)),..}
        if c.key==email::option_key(WishlistSales).unwrap())));
    assert!(result.iter().any(|r|matches!(r,AccountMailOnly{email:Optional(Some(c)),..}
        if c.key==email::option_key(CreatorHomeReleases).unwrap())));
    assert_eq!(result.iter().filter(|r|matches!(r,AccountMailOnly{..})).count(),11);
    assert_eq!(result.iter().filter(|r|matches!(r,Ordinary(Row::Toggle{key,..})
        if email::matrix_option(key).is_some())).count(),0,"no duplicated independent Act");
    assert_eq!(result.iter().filter(|r|matches!(r,Ordinary(Row::Toggle{key,..})
        if key==email::option_key(PartnerMessages).unwrap())).count(),1);
    assert!(matches!(result.last(),Some(Ordinary(Row::Toggle{key,..})) if key==email::option_key(AllMarketing).unwrap()));
    for r in [4,6,10,11] {assert_eq!(notification_provider::matrix_email(r),MatrixEmail::Fixed);}
    assert_eq!(notification_provider::matrix_email(0),MatrixEmail::Optional(SeasonalPromo));
    assert_eq!(notification_provider::matrix_email(9),MatrixEmail::Optional(WishlistSales));
    assert_eq!(notification_provider::matrix_email(1),MatrixEmail::Blank);
    assert!(notification_provider::matrix_position("notif-account-6-4").is_none());
    let narrow=account_notification_layout(vec![
        button("notif-account-email-open"),row(CuratorConnect),
        Ordinary(toggle_enabled(notification_provider::matrix_key(4,0).unwrap(),"popup","",true,true,act(|_,_,_|{}))),
        Ordinary(toggle_enabled(notification_provider::matrix_key(4,1).unwrap(),"mobile","",true,true,act(|_,_,_|{}))),
        Ordinary(toggle_enabled(notification_provider::matrix_key(4,2).unwrap(),"feed","",true,false,act(|_,_,_|{}))),
    ],false);
    assert_eq!(narrow.len(),6);
    assert!(matches!(narrow.last(),Some(Ordinary(Row::Toggle{key,on:true,enabled:false,..}))
        if notification_provider::fixed_email_fallback(key)));
}

#[test]
fn w48_account_notification_projection_moves_only_exact_three_channel_actions() {
    use NotificationLayoutRow::*;
    let row=|i,col|{
        let key=notification_provider::matrix_key(i,col).unwrap();
        Ordinary(toggle_enabled(key,"Synthetic","reason",col==0,col!=2,act(|_,_,_|{})))
    };
    let base=|| vec![Ordinary(Row::Info{label:notification_provider::matrix_labels(0).unwrap().1.into(),value:String::new()}),
        row(0,0),row(0,1),row(0,2),Ordinary(Row::Info{label:"other".into(),value:"untouched".into()})];
    let mut result=account_notification_layout(base(),true).into_iter();
    assert!(matches!(result.next(),Some(AccountHeading{..})));
    let Some(Account{cells,..})=result.next() else {panic!("real triple")};
    for (i,cell) in cells.into_iter().enumerate(){
        assert_eq!(cell.key,notification_provider::matrix_key(0,i).unwrap());
        assert_eq!((cell.on,cell.enabled),(i==0,i!=2));
        assert_eq!(cell.note,"reason");
    }
    assert!(matches!(result.next(),Some(Ordinary(Row::Info{..}))));
    assert!(result.next().is_none());
    let mut incomplete=base();incomplete.remove(2);
    assert_eq!(account_notification_layout(incomplete,true).len(),4);
    assert!(account_notification_layout(base(),false).into_iter().all(|r|matches!(r,Ordinary(_))));
}

fn persisted_notif_choice<T: Copy + PartialEq + 'static, const N: usize>(
    key: &'static str,
    label: &str,
    note: &str,
    options: [T; N],
    label_for: fn(T) -> &'static str,
    value: Option<T>,
    edit: fn(T) -> notif_rules::PolicyEdit,
    observation: Option<&notif_rules::PolicyObservation>,
) -> Row {
    let (Some(receipt), Some(value)) = (observation.cloned(), value) else {
        // Only display a retained value if this field actually has one.
        // Even legacy/manual step dispatch must have no write path.
        return choice(key, label, t!("Notifications unavailable"),
            value.map_or(t!("Unavailable"), label_for).into(), true, true, step_act(|_, _, _, _| {}));
    };
    let selected = options.iter().position(|item| *item == value).unwrap_or(0);
    let step = menu_step(options.map(label_for), Some(selected), move |bp, f, ctx, change| {
        let target = change.item(&options, value);
        if target != value {
            f.actions.extend(apply_live_notif_change(
                &mut bp.settings.notif_policy, Some(&receipt), edit(target), ctx,
            ));
        }
    });
    choice(key, label, note, label_for(value).into(), selected == 0, selected + 1 == N, step)
}

fn master_sound_note(available: bool) -> &'static str {
    if available {
        t!("When turned off, notification pop-ups will no longer play sounds. Individual event sound settings are kept.")
    } else {
        t!("Notifications unavailable")
    }
}

fn persisted_notif_rows(
    policy: &notif_rules::NotificationPolicy,
    observation: Option<&notif_rules::PolicyObservation>,
) -> [Row; 3] {
    let sound = policy.play_popup_sounds;
    let (enabled, note, sound_action) = match observation.cloned() {
        Some(receipt) => (
            true,
            master_sound_note(true),
            act(move |bp, f, ctx| {
                f.actions.extend(apply_live_notif_change(
                    &mut bp.settings.notif_policy, Some(&receipt),
                    notif_rules::PolicyEdit::MasterSound(!sound), ctx,
                ));
            }),
        ),
        None => (false, master_sound_note(false), act(|_, _, _| {})),
    };
    [
        persisted_notif_choice(
            "notif-popup-schedule", t!("Show routine pop-ups..."),
            t!("Choose when to permit routine notifications. Save confirmations and independent safety alerts are separate."),
            // Fail-closed presentation forces quiet; only the read receipt knows the saved schedule.
            PopupSchedule::ALL, popup_schedule_label, observation.map(|receipt| receipt.policy.popup_schedule()),
            notif_rules::PolicyEdit::Schedule, observation,
        ),
        toggle_enabled("notif-master-sound", t!("Play notification toast sounds"), note, sound, enabled, sound_action),
        persisted_notif_choice(
            "notif-toast-corner", t!("Notification corner"),
            t!("Choose which screen corner displays Game Mode notification toasts."),
            TOAST_CORNERS, toast_corner_label, Some(policy.corner), notif_rules::PolicyEdit::Corner, observation,
        ),
    ]
}

// These are real locally editable categories, not account delivery targets
// or per-game profiles. Keep option identity independent of translated text.
const NOTIFICATION_PREVIEW_EVENTS: [(EventCategory, &str, fn() -> &'static str); 9] = [
    (EventCategory::AchievementUnlocked, "achievement", || t!("Achievement unlocked")),
    (EventCategory::ControllerLowBattery, "controller-low-battery", || t!("Controller battery low")),
    (EventCategory::DownloadComplete, "download", || t!("Download complete")),
    (EventCategory::ScreenshotSaved, "screenshot", || t!("Screenshot saved")),
    (EventCategory::RecordingSaved, "recording", || t!("Recording or replay saved")),
    (EventCategory::ChatMessage, "chat", || t!("Direct chat messages")),
    (EventCategory::FriendOnline, "friend-online", || t!("Friend online")),
    (EventCategory::FriendInGame, "friend-ingame", || t!("Friend game start")),
    (EventCategory::ChatRoomMessage, "chat-room", || t!("Chat room messages")),
];

#[cfg(test)]
fn notification_preview_channels(
    policy: &notif_rules::NotificationPolicy, category: EventCategory, flags: AppFlags, in_game: bool,
) -> (bool, bool) {
    notification_preview_channels_for(policy, category, flags, in_game, None)
}

fn notification_preview_channels_for(
    policy: &notif_rules::NotificationPolicy, category: EventCategory, flags: AppFlags,
    in_game: bool, key: Option<AppNotificationKey>,
) -> (bool, bool) {
    // Use the dispatcher's shared policy gates. This is eligibility, not
    // a promise that an event, visible overlay, or audio device exists.
    let popup = crate::app::PopupPolicy::from_flags_and_app_rules(
        flags.do_not_disturb, flags.toast_messages, flags.toast_notifications,
        flags.hide_chat_previews, in_game, policy, key,
    );
    let local_popup = policy.allows_category_for(category, in_game, key);
    let local_sound = policy.allows_sound_for(category, in_game, key);
    // ChatMessage is the live direct-message route, not the Steam
    // type-13 inbox copy (which requires steam && chat and owns no sound).
    match category {
        EventCategory::ScreenshotSaved => (popup.screenshots, !flags.do_not_disturb && local_sound),
        // Explicit recording feedback bypasses quiet mode visually only.
        EventCategory::RecordingSaved => (local_popup, popup.steam && local_sound),
        EventCategory::AchievementUnlocked => (in_game && popup.achievements, in_game && popup.steam && local_sound),
        EventCategory::ChatMessage => (
            flags.toast_messages && !flags.do_not_disturb && local_popup,
            flags.toast_messages && popup.steam && local_sound,
        ),
        EventCategory::ChatRoomMessage => popup.room_notification_channels(),
        _ => (popup.steam && local_popup, popup.steam && local_sound),
    }
}

#[cfg(test)]
fn notification_rule_preview(
    policy: Option<&notif_rules::NotificationPolicy>, category: EventCategory, flags: AppFlags, in_game: bool,
) -> &'static str {
    let Some(policy) = policy else { return t!("Unavailable"); };
    notification_channel_label(notification_preview_channels(policy, category, flags, in_game))
}

#[cfg(test)]
fn preview_playback(ui_nav_sounds: bool) -> crate::bigpicture::nav_sound::PlaybackPolicy {
    crate::bigpicture::nav_sound::PlaybackPolicy {
        ui_nav_sounds, ..crate::bigpicture::nav_sound::PlaybackPolicy::SILENT
    }
}

fn notification_preview_status_row(
    label: &str, policy: Option<&notif_rules::NotificationPolicy>, category: EventCategory,
    flags: AppFlags, in_game: bool, key: Option<AppNotificationKey>,
    playback: crate::bigpicture::nav_sound::PlaybackPolicy,
) -> (Row, bool) {
    let mut navigation_mutes = false;
    let value = policy.map_or(t!("Unavailable"), |policy| {
        let (popup, sound) = notification_preview_channels_for(policy, category, flags, in_game, key);
        // Achievement uses its independent cue, not the navigation playback path.
        if category == EventCategory::AchievementUnlocked {
            return notification_channel_label((popup, sound));
        }
        navigation_mutes = sound && !playback.ui_nav_sounds
            && (crate::bigpicture::nav_sound::PlaybackPolicy {
                ui_nav_sounds: true, ..playback
            }).allows_playback();
        notification_channel_label((popup, sound && playback.allows_playback()))
    });
    (Row::Info { label: label.into(), value: value.into() }, navigation_mutes)
}

fn notification_channel_label(channels: (bool, bool)) -> &'static str {
    match channels {
        (true, true) => t!("Pop-ups and sound"),
        (true, false) => t!("Pop-ups only"),
        (false, true) => t!("Sound only"),
        (false, false) => t!("Off"),
    }
}

fn notification_preview_state_id(ctx: &egui::Context) -> Id {
    Id::new(("notif-preview-category", ctx.viewport_id()))
}

fn notification_preview_selection(ctx: &egui::Context) -> (Id, usize) {
    let id = notification_preview_state_id(ctx);
    let index = ctx.data(|data| data.get_temp::<usize>(id))
        .filter(|&i| i < NOTIFICATION_PREVIEW_EVENTS.len()).unwrap_or(0);
    (id, index)
}

fn apply_notification_preview_selection(ctx: &egui::Context, state: Id, selected: usize, change: ChoiceChange) {
    // View-only, no policy edit or notification dispatch.
    let next = change.index(NOTIFICATION_PREVIEW_EVENTS.len(), selected);
    ctx.data_mut(|data| data.insert_temp(state, next));
    ctx.request_repaint();
}

fn notification_playing_choices(key: &str) -> [(String, String); 2] {
    [
        (format!("{key}:off"), t!("Off").into()),
        (format!("{key}:on"), t!("On").into()),
    ]
}

fn notification_playing_target(
    category: EventCategory, selected: EventCategory, on: bool, change: ChoiceChange,
) -> Option<notif_rules::PolicyEdit> {
    let target = change.item(&[false, true], on);
    (category == selected && target != on)
        .then_some(notif_rules::PolicyEdit::Cell(category, Channel::WhilePlaying, target))
}

fn notification_playing_category(ctx: &egui::Context) -> (EventCategory, &'static str) {
    let (category, key, _) = NOTIFICATION_PREVIEW_EVENTS[notification_preview_selection(ctx).1];
    (category, key)
}

fn notification_playing_override_row(
    ctx: &egui::Context, observation: Option<&notif_rules::PolicyObservation>,
) -> Row {
    let (category, category_key) = notification_playing_category(ctx);
    let current = observation.and_then(|receipt| receipt.policy.cell_value(category, Channel::WhilePlaying));
    let step = match (current, observation.cloned()) {
        (Some(on), Some(receipt)) => keyed_menu_step(
            notification_playing_choices(category_key), Some(usize::from(on)),
            move |bp, f, ctx, change| {
                let selected = NOTIFICATION_PREVIEW_EVENTS[notification_preview_selection(ctx).1].0;
                if let Some(edit) = notification_playing_target(category, selected, on, change) {
                    f.actions.extend(apply_live_notif_change(&mut bp.settings.notif_policy, Some(&receipt), edit, ctx));
                }
            },
        ),
        _ => step_act(|_, _, _, _| {}),
    };
    choice(
        "notif-preview-playing", t!("Allow this category while playing"),
        if current.is_none() { t!("Notifications unavailable") }
        else { save_while_playing_note(category) },
        current.map_or(t!("Unavailable"), |on| if on { t!("On") } else { t!("Off") }).into(),
        current != Some(true), current != Some(false), step,
    )
}

fn notification_preview_rows(
    ctx: &egui::Context,
    policy: Option<&notif_rules::NotificationPolicy>,
    flags: AppFlags,
    playback: crate::bigpicture::nav_sound::PlaybackPolicy,
) -> Vec<Row> {
    let (state, selected) = notification_preview_selection(ctx);
    let (category, _, label) = NOTIFICATION_PREVIEW_EVENTS[selected];
    let available = policy.is_some();
    let step = if available {
        keyed_menu_step(
            NOTIFICATION_PREVIEW_EVENTS.iter().map(|&(_, key, name)| (key.to_owned(), name().to_owned())),
            Some(selected),
            move |_, _, ctx, change| {
                // This is view-only state. Cancel never runs a ChoiceEffect,
                // and no selection can write preferences or dispatch a toast.
                apply_notification_preview_selection(ctx, state, selected, change);
            },
        )
    } else {
        step_act(|_, _, _, _| {})
    };
    let mut rows = vec![
        choice(
            "notif-preview-category", t!("Notification preview"),
            if available {
                t!("Local pop-up and sound eligibility only. The Steam notification feed and unread badge are separate.")
            } else {
                t!("Notifications unavailable")
            },
            label().to_owned(), !available || selected == 0,
            !available || selected + 1 == NOTIFICATION_PREVIEW_EVENTS.len(), step,
        ),
    ];
    let mut navigation_mutes_preview = false;
    for (label, in_game) in [(t!("Outside games"), false), (t!("While playing"), true)] {
        let (row, muted) = notification_preview_status_row(
            label, policy, category, flags, in_game, None, playback,
        );
        navigation_mutes_preview |= muted;
        rows.push(row);
    }
    if matches!(category, EventCategory::ChatMessage | EventCategory::ChatRoomMessage) {
        rows.push(Row::Info {
            label: t!("Chat previews").into(),
            value: match policy {
                Some(policy) if flags.hide_chat_previews || policy.hide_chat_previews => t!("Hidden"),
                Some(_) => t!("Visible"),
                None => t!("Unavailable"),
            }.into(),
        });
    }
    if navigation_mutes_preview {
        rows.push(Row::Info {
            label: t!("UI navigation sounds").into(),
            value: t!("Off").into(),
        });
    }
    rows
}

type AppNotificationVisit = (model::SteamId, u64, u64, u64);

fn notification_app_settings_visit(bp: &BigPicture, frame: &Frame<'_>) -> Option<AppNotificationVisit> {
    if bp.settings.section != NOTIFICATIONS || bp.in_game() || !listed_dropdown_root(bp) {
        return None;
    }
    let owner = frame.app.notification_app_owner()?;
    Some((owner, frame.app.state.launch_epoch, bp.page_focus_epoch, bp.page_since.to_bits()))
}

fn notification_catalog_game(state: &client::State, app: model::AppId) -> Option<&str> {
    if !state.has_current_catalog_license(app) { return None; }
    let game = state.apps.as_ref()?.get(&app)?;
    let title = game.name.trim();
    (!title.is_empty() && matches!(game.kind.as_str(), "game" | "demo")).then_some(title)
}

fn app_rule_label(value: Option<bool>) -> &'static str {
    match value {
        None => t!("Use global setting"),
        Some(false) => t!("Off"),
        Some(true) => t!("On"),
    }
}

fn notification_game_picker_entries(state: &client::State) -> Vec<(model::AppId, String)> {
    let mut games: Vec<_> = state.apps.iter().flat_map(|apps| apps.keys())
        .filter_map(|&app| notification_catalog_game(state, app)
            .map(|name| (app, name, name.to_lowercase())))
        .collect();
    games.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    let mut out = Vec::with_capacity(games.len());
    for (index, (app, title, lower)) in games.iter().enumerate() {
        let app = *app;
        let duplicate = (index > 0 && games[index - 1].2.as_str() == lower.as_str())
            || (index + 1 < games.len() && games[index + 1].2.as_str() == lower.as_str());
        let label = if duplicate {
            // Keep the stable AppId ahead of the shared title so single-line
            // elision in narrow selectors and menus preserves the distinction.
            format!("#{app} \u{00b7} {title}")
        } else {
            (*title).to_owned()
        };
        out.push((app, label));
    }
    out
}

/// The picker projects only the current licensed catalogue supplied by
/// notification_game_picker_entries, never a second source of entitlement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotificationGameOption {
    Entry(String),
    Search,
    Cancel,
}

pub(super) fn notification_game_options(entries: &[(String, String)], query: &str)
    -> Vec<(NotificationGameOption, String)>
{
    let filter = query.trim().to_lowercase();
    let mut visible = entries.iter().filter(|(key, label)| {
        filter.is_empty() || (key != "none" &&
            (label.to_lowercase().contains(&filter) ||
                key.strip_prefix("app:").is_some_and(|id| {
                    let typed = filter.strip_prefix('#').unwrap_or(&filter);
                    !typed.is_empty() && id == typed
                })))
    }).map(|(key, label)| (NotificationGameOption::Entry(key.clone()), label.clone()))
        .collect::<Vec<_>>();
    let search = if !filter.is_empty() && visible.is_empty() {
        format!("{} · {}", t!("Search"), t!("No matching games"))
    } else if !filter.is_empty() {
        format!("{}: {}", t!("Search"), query.trim())
    } else { t!("Search").to_owned() };
    visible.push((NotificationGameOption::Search, search));
    visible.push((NotificationGameOption::Cancel, t!("Cancel").to_owned()));
    visible
}

pub(super) fn notification_game_catalogue(entries: &[(String, String)]) -> bool {
    let mut seen = std::collections::HashSet::new();
    entries.first().is_some_and(|(key, _)| key == "none")
        && entries.iter().enumerate().all(|(index, (key, label))|
            !label.is_empty() && seen.insert(key.as_str()) && (index == 0 ||
                key.strip_prefix("app:").and_then(|id| id.parse::<model::AppId>().ok())
                    .is_some_and(|id| id != 0 && *key == format!("app:{id}"))))
}

pub(super) fn notification_game_option_index(
    entries: &[(String, String)], option: &NotificationGameOption,
) -> Option<usize> {
    let NotificationGameOption::Entry(key) = option else { return None; };
    let mut matches = entries.iter().enumerate().filter(|(_, (candidate, _))| candidate == key);
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

#[test]
fn w53_notify_multi_query_exact_target_and_no_match_navigation_only() {
    use NotificationGameOption::{Cancel, Entry, Search};
    let old = vec![("none".into(), "Choose".into()), ("app:12".into(), "#12 · Same".into()),
        ("app:21".into(), "#21 · Same".into()), ("app:70".into(), "Zed".into())];
    let current = vec![old[0].clone(), old[3].clone(), old[2].clone(), old[1].clone()];
    assert!(notification_game_catalogue(&old) && notification_game_catalogue(&current));
    let matching = notification_game_options(&old, " SaMe ");
    assert_eq!(matching.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        [Entry("app:12".into()), Entry("app:21".into()), Search, Cancel]);
    assert_eq!(notification_game_option_index(&current, &matching[0].0), Some(3));
    let with_new = [old.clone(), vec![("app:91".into(), "#91 · Same".into())]].concat();
    let after = notification_game_options(&with_new, "same");
    assert_eq!(after.iter().position(|(key, _)| key == &matching[1].0), Some(1));
    let partial = notification_game_options(&old, "#21");
    assert_eq!(partial[0].0, Entry("app:21".into()));
    assert_eq!(notification_game_options(&old, "unknown").into_iter().map(|(key, _)| key)
        .collect::<Vec<_>>(), [Search, Cancel]);
    assert_eq!(notification_game_option_index(&old, &Search), None);
    assert_eq!(notification_game_option_index(&old, &Cancel), None);
    assert_eq!(notification_game_option_index(&old, &Entry("app:99".into())), None);
    let duplicate = [old.clone(), vec![old[1].clone()]].concat();
    assert!(!notification_game_catalogue(&duplicate));
    assert_eq!(notification_game_option_index(&duplicate, &matching[0].0), None);
    assert_eq!(notification_game_options(&old, "").first().unwrap().0, Entry("none".into()));
}

fn notification_app_rows(
    bp: &BigPicture, frame: &Frame<'_>, ctx: &egui::Context,
    observation: Option<&notif_rules::PolicyObservation>, flags: AppFlags,
) -> Vec<Row> {
    let unavailable = |reason: &str| vec![Row::Info {
        label: t!("Per-game notifications").into(), value: reason.into(),
    }];
    let Some(visit) = notification_app_settings_visit(bp, frame) else {
        return unavailable(t!("Sign in to choose a game."));
    };
    let Some(observed) = observation else { return unavailable(t!("Notifications unavailable")); };
    let games = notification_game_picker_entries(&frame.app.state);
    if games.is_empty() { return unavailable(t!("No games are available in your current library.")); }

    // Zero is the explicit no-selection row, never a saved game identity.
    let selection = Id::new(("notif-game-selection", ctx.viewport_id(), visit));
    let current = ctx.data(|data| data.get_temp::<model::AppId>(selection)).unwrap_or(0);
    let selected = games.iter().position(|(app, _)| *app == current).map_or(0, |i| i + 1);
    let game_title = (selected > 0).then(|| games[selected - 1].1.as_str());
    let ids = std::iter::once(0).chain(games.iter().map(|(id, _)| *id)).collect::<Vec<_>>();
    let game_step = keyed_menu_step(
        std::iter::once(("none".to_owned(), t!("Choose a game").to_owned()))
            .chain(games.iter().map(|(id, name)| (format!("app:{id}"), name.clone()))),
        Some(selected),
        move |bp, frame, ctx, change| {
            let actual = ctx.data(|data| data.get_temp::<model::AppId>(selection)).unwrap_or(0);
            if notification_app_settings_visit(bp, frame) != Some(visit) || actual != current { return; }
            let target = ids[change.index(ids.len(), selected)];
            if target != 0 && notification_catalog_game(&frame.app.state, target).is_none() { return; }
            ctx.data_mut(|data| data.insert_temp(selection, target));
            ctx.request_repaint();
        },
    );
    let mut rows = vec![choice(
        "notif-game", t!("Per-game notifications"),
        t!("Local pop-ups and sounds only, for events that identify this game and account."),
        game_title.unwrap_or_else(|| t!("Choose a game")).into(),
        selected == 0, selected == games.len(), game_step,
    )];
    let Some(key) = game_title.and_then(|_| AppNotificationKey::new(visit.0, current)) else { return rows; };

    let categories = NOTIFICATION_PREVIEW_EVENTS
        .iter().copied().filter(|(category, _, _)| AppNotificationKey::CATEGORIES.contains(category))
        .collect::<Vec<_>>();
    let category_select = Id::new(("notif-game-category", selection, current));
    let shown = ctx.data(|data| data.get_temp::<EventCategory>(category_select));
    let index = categories.iter().position(|&(cat, _, _)| Some(cat) == shown).unwrap_or(0);
    let (category, _, title) = categories[index];
    let category_step = keyed_menu_step(
        categories.iter().map(|&(_, key, name)| (key.to_owned(), name().to_owned())).collect::<Vec<_>>(),
        Some(index),
        move |bp, frame, ctx, change| {
            if notification_app_settings_visit(bp, frame) != Some(visit)
                || notification_catalog_game(&frame.app.state, current).is_none()
                || ctx.data(|data| data.get_temp::<model::AppId>(selection)) != Some(current)
                || ctx.data(|data| data.get_temp::<EventCategory>(category_select)) != shown
            {
                return;
            }
            let next = categories[change.index(categories.len(), index)].0;
            ctx.data_mut(|data| data.insert_temp(category_select, next));
            ctx.request_repaint();
        },
    );
    rows.push(choice("notif-game-category", t!("Event category"), "", title().into(),
        index == 0, index + 1 == AppNotificationKey::CATEGORIES.len(), category_step));

    let options = [None, Some(false), Some(true)];
    for (row, label, channel) in [
        ("notif-game-popup", t!("Pop-ups for this game"), Channel::Popup),
        ("notif-game-sound", t!("Sounds for this game"), Channel::Sound),
        ("notif-game-playing", t!("Allow while playing"), Channel::WhilePlaying),
    ] {
        let stored = observed.policy.app_cell_value(key, category, channel);
        let selected = options.iter().position(|&v| v == stored).unwrap_or(0);
        let receipt = observed.clone();
        let step = keyed_menu_step(
            options.into_iter().zip(["inherit", "off", "on"]).map(|(value, id)|
                (id.to_owned(), app_rule_label(value).to_owned())),
            Some(selected),
            move |bp, frame, ctx, change| {
                if notification_app_settings_visit(bp, frame) != Some(visit)
                    || notification_catalog_game(&frame.app.state, current).is_none()
                    || ctx.data(|data| data.get_temp::<model::AppId>(selection)) != Some(current)
                    || ctx.data(|data| data.get_temp::<EventCategory>(category_select)) != shown
                {
                    return;
                }
                let target = options[change.index(options.len(), selected)];
                if target != stored {
                    frame.actions.extend(apply_live_notif_change(
                        &mut bp.settings.notif_policy, Some(&receipt),
                        notif_rules::PolicyEdit::AppCell(key, category, channel, target), ctx,
                    ));
                }
            },
        );
        let note = if channel == Channel::WhilePlaying
            && observed.policy.cell_value(category, Channel::WhilePlaying) == Some(false)
        {
            t!("The global category setting currently blocks in-game pop-ups and sounds.")
        } else if channel == Channel::WhilePlaying {
            save_while_playing_note(category)
        } else {
            ""
        };
        rows.push(choice(row, label, note, app_rule_label(stored).into(),
            selected == 0, selected + 1 == options.len(), step));
    }
    let playback = bp.nav_sound_policy(frame.app);
    for (label, in_game) in [(t!("Outside games"), false), (t!("While playing"), true)] {
        rows.push(notification_preview_status_row(
            label, Some(&observed.policy), category, flags, in_game, Some(key), playback,
        ).0);
    }
    rows
}

/// Settings and Quick Access share these live flags. Each Settings action
/// must apply the value its row offered, never invert a newer readback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SharedNoticeFlag { Quiet, ChatPopup, ChatPrivacy, SteamPopup }

impl SharedNoticeFlag {
    fn value_mut(self, flags: &mut AppFlags) -> &mut bool {
        match self {
            Self::Quiet => &mut flags.do_not_disturb,
            Self::ChatPopup => &mut flags.toast_messages,
            Self::ChatPrivacy => &mut flags.hide_chat_previews,
            Self::SteamPopup => &mut flags.toast_notifications,
        }
    }

    fn apply(self, flags: &mut AppFlags, expected: bool, privacy_locked: bool) -> bool {
        if self == Self::ChatPrivacy && privacy_locked { return false; }
        let actual = self.value_mut(flags);
        if *actual != expected { return false; }
        *actual = !expected;
        true
    }
}

fn shared_notice_action(field: SharedNoticeFlag, expected: bool) -> Act {
    act(move |_, f, ctx| {
        // Match Quick Access: a saved/protected independent privacy policy
        // cannot be bypassed by a stale shared-preference action.
        let locked = field == SharedNoticeFlag::ChatPrivacy
            && notif_rules::live_policy().hide_chat_previews;
        let shared = f.app.shared_flags();
        match shared.lock() {
            Ok(mut current) => { field.apply(&mut current, expected, locked); }
            Err(_) => f.actions.push(Action::Toast(t!("Could not save notification settings. The change was not applied.").into())),
        }
        // A competing surface may already have applied the intended value.
        // Do not replay or undo it; the next row projects actual shared state.
        ctx.request_repaint();
    })
}

fn shared_chat_privacy_row(requested: bool, policy_locked: bool, read: NotifRead) -> Row {
    let note = if policy_locked {
        read.message().unwrap_or(t!("The saved notification policy also hides previews."))
    } else {
        t!("Hide names and messages in pop-ups. Notification history stays visible.")
    };
    let action = if policy_locked {
        // A row painted locked cannot acquire write authority later.
        act(|_, _, _| {})
    } else {
        shared_notice_action(SharedNoticeFlag::ChatPrivacy, requested)
    };
    // Preserve the requested shared flag independently, but display effective
    // privacy (shared OR local policy) just as the live dispatcher does.
    toggle_enabled("notif-hide-chat", t!("Hide chat previews"), note,
        requested || policy_locked, !policy_locked, action)
}

// The reader receives only fixed public settings captions, never a
// notification body, account/provider name, game title, preview or value.
fn public_notification_reader_description(key: &str, launcher: bool) -> Option<String> {
    if let Some((event,channel))=NOTIFICATION_PAIR_KEYS.iter().enumerate()
        .find_map(|(event,keys)|keys.iter().position(|candidate|*candidate==key).map(|channel|(event,channel))) {
        let title=if launcher && event==1 { controller_connection_title() }
            else { event_matrix_title(event).to_owned() };
        let channel=match channel {0=>t!("Pop-ups"),1=>t!("Play sound"),2=>t!("While playing"),_=>return None};
        return Some(format!("{title}, {channel}"));
    }
    Some(match key {
        "notif-quiet"=>t!("Do Not Disturb"),
        "notif-chat"=>t!("Allow chat pop-ups"),
        "notif-steam"=>t!("Steam notifications"),
        "notif-open-inbox"=>t!("Open notifications"),
        _=>return None,
    }.to_owned())
}

fn selected_notification_reader_description(rows: &[Row], id: Id) -> Option<(Id, String)> {
    let mut matches = rows.iter().filter_map(|row| {
        // This is a settings category, not an inbox action, notification
        // payload, provider/error text, or dynamic per-user switch.
        let Row::Toggle { key, enabled: true, .. } = row else { return None; };
        (Id::unique(("bp-set-row", NOTIFICATIONS, key.as_str())) == id).then_some(key)
    });
    let key = matches.next()?;
    if matches.next().is_some() || key == "notif-open-inbox" { return None; }
    public_notification_reader_description(key, true).map(|label| (id, label))
}

// Publish a single selected static label under the existing per-pass bounded
// map. Focus's real hit/clip/enabled check is still the only offer authority.
fn register_notification_reader_description(ctx: &egui::Context, rows: &[Row], focus: Option<Id>, launcher: bool) {
    if ctx.viewport_id()!=egui::ViewportId::ROOT {return;}
    let labels: Vec<_> = focus.filter(|_| launcher)
        .and_then(|id| selected_notification_reader_description(rows, id))
        .into_iter().collect();
    let key=Id::new(("w50-reader-accessibility-labels",ctx.viewport_id()));
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    ctx.data_mut(|d|d.insert_temp(key,(frame,pass,labels)));
}

#[test]
fn w52_m24g_notification_reader_description_is_static_and_rejects_private_keys() {
    assert!(public_notification_reader_description("notif-achievements-sound",true).is_some());
    assert!(public_notification_reader_description("notif-chat-room-toast",true).is_some());
    assert!(public_notification_reader_description("notif-open-inbox",true).is_some());
    for key in ["notif-account-6-4","notif-app-private-fixture","notif-preview","chat-message-body","password"] {
        assert!(public_notification_reader_description(key,true).is_none());
    }
}

#[test]
fn w52_m24l_notification_reader_only_projects_enabled_static_settings() {
    let make = |key: &'static str| toggle(key, "Synthetic hidden text", "Synthetic private preview",
        true, act(|_, _, _| {}));
    let id = Id::unique(("bp-set-row", NOTIFICATIONS, "notif-achievements-sound"));
    let public = public_notification_reader_description("notif-achievements-sound", true).unwrap();
    assert_eq!(selected_notification_reader_description(
        &[make("notif-achievements-sound")], id), Some((id, public)));
    assert!(selected_notification_reader_description(
        &[make("notif-achievements-sound"), make("notif-achievements-sound")], id).is_none());
    let unknown = "notif-provider-private-key";
    assert!(selected_notification_reader_description(
        &[make(unknown)], Id::unique(("bp-set-row", NOTIFICATIONS, unknown))).is_none());
    let disabled = toggle_enabled("notif-achievements-sound", "Fixture", "", true, false, act(|_, _, _| {}));
    assert!(selected_notification_reader_description(&[disabled], id).is_none());
    let inbox = action_row("notif-open-inbox", icons::REFRESH, "Private action", act(|_, _, _| {}));
    let inbox_id = Id::unique(("bp-set-row", NOTIFICATIONS, "notif-open-inbox"));
    assert!(selected_notification_reader_description(&[inbox], inbox_id).is_none());
    assert!(selected_notification_reader_description(&[make("notif-open-inbox")], inbox_id).is_none());
}

pub(super) fn notification_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    flags: AppFlags, download_scanout_unreachable: bool) -> Vec<Row> {
    let path = client::store::config_dir().join(NOTIF_RULES_FILENAME);
    // Leaving this section and returning, or pressing B out of Settings
    // before reopening it, must not inherit a recent cached read.
    let scope = NotifUiScope::current(bp, f);
    let gesture = NotifGesture::current(scope, ctx);
    let new_visit = observe_notif_visit(ctx, path, scope);
    if new_visit { bp.settings.pending_step = None; }
    let reset = !bp.settings.notif_policy_loaded || new_visit;
    bp.settings.notif_policy_loaded = true;
    if reset { notif_rules::invalidate_live_policy_readback(); }
    // A last-good protected projection is not an edit authorization receipt.
    use notif_rules::PolicyReadState::*;
    let (policy, read, observation) = notif_rules::live_policy_observation();
    // Even identical options must not rearm a picker after a login/visit
    // change or loss of its read receipt. Eat that frame's inherited gesture.
    let retired_picker = (new_visit || observation.is_none())
        && retire_notif_picker(&mut bp.settings.listed_dropdown, ctx);
    bp.settings.notif_policy = policy;
    let read = match read {
        Saved => NotifRead::Saved,
        FirstUse => NotifRead::FirstUse,
        Invalid => NotifRead::Corrupt,
        Unreadable => NotifRead::Unreadable,
    };
    NOTIF_FILE_STATE.set((read, if reset { None } else { NOTIF_FILE_STATE.get().1 }));
    let policy = &bp.settings.notif_policy;
    let [schedule, sound, corner] = persisted_notif_rows(policy, observation.as_ref());
    let launcher = bp.is_steam_skin() && !bp.in_game();
    let mut rows = vec![schedule, sound];
    let mut supplemental = vec![
        toggle(
            "notif-quiet",
            t!("Do Not Disturb"),
            t!("The shared Quick Access setting can mute routine pop-ups independently of the schedule."),
            flags.do_not_disturb,
            shared_notice_action(SharedNoticeFlag::Quiet, flags.do_not_disturb),
        ),
        corner,
        toggle(
            "notif-chat",
            t!("Allow chat pop-ups"),
            t!("Shared chat setting; direct chat also has an event preference below."),
            flags.toast_messages,
            shared_notice_action(SharedNoticeFlag::ChatPopup, flags.toast_messages),
        ),
        shared_chat_privacy_row(flags.hide_chat_previews, policy.hide_chat_previews, read),
        toggle(
            "notif-steam",
            t!("Steam notifications"),
            t!("Master setting for Steam, achievement and download pop-ups."),
            flags.toast_notifications,
            shared_notice_action(SharedNoticeFlag::SteamPopup, flags.toast_notifications),
        ),
    ];
    // Steam's two top-level controls lead directly into the client/friend
    // event matrices. Keep the real Aurora-specific controls as a separate
    // tail, not as obstacles before the first official event. The legacy
    // and in-game routes retain their previous ordering.
    if !launcher { rows.append(&mut supplemental); }
    let download_playing_reason = download_playing_popup_reason(policy, flags.do_not_disturb,
        flags.toast_notifications, download_scanout_unreachable);
    let mixed_faces = ControllerMixedColumn::ALL
        .map(|column| ControllerMixedFace::observed(policy, observation.is_some(), column.channel()));
    rows.extend(local_notification_event_rows_observed(policy, observation.as_ref(),
        observation.is_some(), download_playing_reason, launcher));
    if launcher {
        notification_provider::append(&mut rows, bp, f, ctx);
        dropdowns::wishlist_category_picker::append(&mut rows, bp, f, ctx);
        rows.append(&mut supplemental);
    }
    let policy = &bp.settings.notif_policy;
    rows.push(local_chat_preview_privacy_row(policy, observation.as_ref(), flags.hide_chat_previews));
    if bp.is_steam_skin() {
        rows.extend(notification_preview_rows(ctx, observation.as_ref().map(|receipt| &receipt.policy),
            flags, bp.nav_sound_policy(f.app)));
        rows.push(notification_playing_override_row(ctx, observation.as_ref()));
        if launcher {
            rows.extend(notification_app_rows(bp, f, ctx, observation.as_ref(), flags));
        }
    }
    rows.push(Row::Button {
        key: "notif-open-inbox".into(),
        icon: icons::BELL,
        label: t!("Open notifications").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, _| bp.open(Page::Notifications, f.now)),
    });
    if !launcher { notification_provider::append(&mut rows, bp, f, ctx); }
    // The forced privacy fallback must not be attributed to a saved choice.
    // Diagnostic rows remain non-selectable, preserving cell indices.
    if read == NotifRead::Saved && bp.settings.notif_policy.hide_chat_previews {
        rows.push(Row::Info {
            label: t!("Chat previews").into(),
            value: t!("The saved notification policy also hides previews.").into(),
        });
    }
    let (read, write_problem) = NOTIF_FILE_STATE.get();
    if let Some(message) = read.message() {
        rows.push(Row::Info { label: t!("Notifications").into(), value: message.into() });
    }
    if let Some(error) = write_problem {
        rows.push(Row::Info {
            label: t!("Notifications").into(),
            value: notif_write_problem(error).into(),
        });
    }
    // Scope this additional input handoff to Steam Game Mode. The existing
    // row IDs/focus/scroll stay intact; only notification-local effects wait
    // for a clean input witness from the current projection.
    let local_ready = if bp.is_steam_skin() {
        let layout = notif_layout_identity(&rows, f.view, ctx.content_rect(), f.s,
            ctx.pixels_per_point(),
            crate::bigpicture::steam_ui::settings_paint::settings_text_scale_pct(ctx),
            launcher, i18n::language().steam_name());
        let confirm = bp.focus.current.is_some_and(|row| bp.focus.controller_press_on(row));
        observe_notif_presentation(ctx, NotifPresentation { scope, layout },
            notif_contact_neutral(ctx, confirm),
            bp.active && !f.app.exiting && crate::bigpicture::handoff::focused(ctx)
                && !ctx.input(|i| i.events.iter().any(|ev| matches!(ev, egui::Event::WindowFocused(false))))
                && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings))
    } else { true };
    bind_notif_gestures(&mut rows, (!retired_picker && local_ready).then_some(gesture));
    let key = controller_mixed_read_key(ctx);
    if launcher && !retired_picker {
        ctx.data_mut(|data| data.insert_temp(key, ControllerMixedPaintRead { gesture, faces: mixed_faces }));
    } else {
        ctx.data_mut(|data| data.remove::<ControllerMixedPaintRead>(key));
    }
    // No configuration edit or notification business is involved.
    register_notification_reader_description(ctx,&rows,bp.focus.current,launcher);
    rows
}

pub(super) fn overlay_rows(flags: AppFlags) -> Vec<Row> {
    let corner_idx = CORNERS.iter().position(|c| *c == flags.fps_counter).unwrap_or(0);
    let corner = match flags.fps_counter {
        FpsCorner::Off => t!("Off"),
        FpsCorner::TopLeft => t!("Top left"),
        FpsCorner::TopRight => t!("Top right"),
        FpsCorner::BottomLeft => t!("Bottom left"),
        FpsCorner::BottomRight => t!("Bottom right"),
    };
    let mut out = vec![
        toggle(
            "ov-enabled",
            t!("Show the overlay in games"),
            t!("Open in supported games with Shift+Tab or Guide. Applies on the next game launch."),
            flags.overlay_enabled,
            flag(|x| &mut x.overlay_enabled),
        ),
        choice(
            "ov-fps",
            t!("FPS counter"),
            t!("Shows how many frames per second the game draws, in a corner of the screen."),
            corner.to_string(),
            corner_idx == 0,
            corner_idx + 1 >= CORNERS.len(),
            menu_step([t!("Off"), t!("Top left"), t!("Top right"), t!("Bottom left"), t!("Bottom right")], Some(corner_idx), |_, f, _, change| {
                let flags = f.app.shared_flags();
                let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
                l.fps_counter = change.item(&CORNERS, l.fps_counter);
            }),
        ),
    ];
    if flags.fps_counter != FpsCorner::Off {
        out.push(toggle(
            "ov-fps-hc",
            t!("High contrast color"),
            t!("Draw the FPS counter in bright high-contrast green for visibility."),
            flags.fps_high_contrast,
            flag(|x| &mut x.fps_high_contrast),
        ));
    }
    out.push(Row::Button {
        key: "ov-preview".into(),
        icon: icons::EYE,
        label: t!("Preview overlay").into(),
        danger: false,
        checked: false,
        act: act(|_, f, _| f.actions.push(Action::ToggleOverlay)),
    });
    out
}

pub(super) fn appearance_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let themes_list = bp
        .settings
        .themes
        .get_or_insert_with(|| {
            let state = f.app.themes.lock().unwrap_or_else(|e| e.into_inner());
            std::iter::once((None, t!("Default").into()))
                .chain(state.manager.installed.iter().map(|theme| {
                    let meta = &theme.manifest.meta;
                    (Some(meta.id.clone()), meta.name.clone())
                }))
                .collect()
        })
        .clone();

    let mut out = startup_movie_settings::rows(bp, f, ctx);
    out.extend(appearance_identity_and_theme_rows(
        ActiveSkin::SteamGameMode,
        &themes_list,
        f.app.prefs.active_theme_id.as_deref(),
    ));

    // Active theme options (Bool, Select, Slider) right inside Big Picture!
    let active_options = {
        let st = f.app.themes.lock().unwrap_or_else(|e| e.into_inner());
        st.manager.active_manifest().and_then(|m| {
            if m.options.is_empty() {
                None
            } else {
                let id = m.meta.id.clone();
                let values = st.manager.load_option_values(&id);
                let opts: Vec<(String, themes::ThemeOption)> =
                    m.options.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                Some((id, values, opts))
            }
        })
    };
    let tr_theme = |raw: &str| {
        if matches!(raw, "Standard" | "System") {
            i18n::tr_dyn(&format!("{raw}|theme"))
        } else {
            i18n::tr_dyn(raw)
        }
    };
    if let Some((theme_id, values, options)) = active_options {
        for (opt_key, opt) in options {
            let current = values.get(&opt_key).unwrap_or(&opt.default);
            let row_key = format!("theme-opt-{theme_id}-{opt_key}");
            match opt.kind {
                themes::OptionKind::Bool => {
                    let cur = current.as_bool().unwrap_or(false);
                    let tid = theme_id.clone();
                    let k = opt_key.clone();
                    out.push(toggle(
                        row_key,
                        &tr_theme(&opt.label),
                        &tr_theme(&opt.description),
                        cur,
                        act(move |_, f, _| {
                            f.actions.push(Action::SetThemeOption {
                                theme_id: tid,
                                key: k,
                                value: (!cur).to_string(),
                            });
                        }),
                    ));
                }
                themes::OptionKind::Select if !opt.choices.is_empty() => {
                    let cur_val = current.as_str().unwrap_or("");
                    let idx = opt.choices.iter().position(|c| c.value == cur_val).unwrap_or(0);
                    let label_shown = tr_theme(&opt.choices[idx].label);
                    let choices: Vec<String> = opt.choices.iter().map(|c| c.value.clone()).collect();
                    let tid = theme_id.clone();
                    let k = opt_key.clone();
                    out.push(choice(
                        row_key,
                        &tr_theme(&opt.label),
                        &tr_theme(&opt.description),
                        label_shown,
                        idx == 0,
                        idx + 1 >= choices.len(),
                        keyed_menu_step(opt.choices.iter().map(|c| (c.value.clone(), tr_theme(&c.label))), opt.choices.iter().position(|c| c.value == cur_val), move |_, f, _, change| {
                            let next = change.index(choices.len(), idx);
                            f.actions.push(Action::SetThemeOption {
                                theme_id: tid,
                                key: k,
                                value: choices[next].clone(),
                            });
                        }),
                    ));
                }
                themes::OptionKind::Slider => {
                    let min = opt.min.filter(|v| v.is_finite()).unwrap_or(0.0);
                    let max = opt.max.filter(|v| v.is_finite()).unwrap_or(100.0).max(min);
                    let step_v = opt.step.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(((max - min) / 10.0).max(1.0));
                    let cur = current.as_f32().filter(|v| v.is_finite()).unwrap_or(min).clamp(min, max);
                    let tid = theme_id.clone();
                    let k = opt_key.clone();
                    out.push(choice(
                        row_key,
                        &tr_theme(&opt.label),
                        &tr_theme(&opt.description),
                        format!("{cur:.1}"),
                        cur <= min + step_v * 0.01,
                        cur >= max - step_v * 0.01,
                        step_act(move |_, f, _, delta| {
                            let next = if delta < 0 {
                                (cur - step_v).max(min)
                            } else if cur + step_v <= max + 0.001 {
                                (cur + step_v).min(max)
                            } else if delta > 1 {
                                min
                            } else {
                                max
                            };
                            f.actions.push(Action::SetThemeOption {
                                theme_id: tid,
                                key: k,
                                value: themes::OptionValue::Number(f64::from(next)).to_string_value(),
                            });
                        }),
                    ));
                }
                _ => {}
            }
        }
    }

    out.push(appearance_reload_theme_row());
    out
}

#[cfg(target_os = "linux")]
type CompatCatalogScope = (model::SteamId, u64, u64, u64);

#[cfg(target_os = "linux")]
#[derive(Clone, PartialEq, Eq)]
struct CompatCatalogOwner {
    scope: CompatCatalogScope,
    show_all: bool,
    saved: Option<String>,
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct CompatCatalog {
    owner: CompatCatalogOwner,
    at: Instant,
    sequence: u64,
    registry: client::runtime_config::GlobalCompatCatalog,
}

#[cfg(target_os = "linux")]
fn compatibility_settings_scope(bp: &BigPicture, frame: &Frame<'_>)
    -> Option<CompatCatalogScope>
{
    (bp.settings.section == COMPATIBILITY && listed_dropdown_root(bp)
        && frame.app.compatibility_controls_writable())
        .then_some((frame.app.state.steam_id, frame.app.state.launch_epoch,
            bp.page_focus_epoch, bp.page_since.to_bits()))
}

#[cfg(target_os = "linux")]
fn compatibility_catalog_for_owner(cached: Option<CompatCatalog>, owner: CompatCatalogOwner,
    opened: bool, now: Instant, discover: impl FnOnce() -> client::runtime_config::GlobalCompatCatalog)
    -> Option<CompatCatalog>
{
    if opened {
        // ListedDropdown refreshes its callback each identical repaint. Keep
        // the exact presented registry for this open visit, even after the
        // usual cache TTL. A same-label replacement must not become the new
        // callback's authority. A lost/changed owner retires the whole sheet.
        return cached.filter(|snapshot| snapshot.owner==owner);
    }
    if let Some(cached)=cached
        && cached.owner==owner
        && now.checked_duration_since(cached.at).is_some_and(|age|age<Duration::from_secs(5))
    {
        return Some(cached);
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT:AtomicU64=AtomicU64::new(1);
    Some(CompatCatalog{owner,at:now,sequence:NEXT.fetch_add(1,Ordering::Relaxed),registry:discover()})
}

#[cfg(target_os = "linux")]
fn compatibility_catalog(bp:&BigPicture,ctx:&egui::Context,owner:CompatCatalogOwner)->Option<CompatCatalog>{
    let key=Id::new(("w41-compatibility-catalog",ctx.viewport_id()));
    let opened=bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin,_)|
        origin.section==COMPATIBILITY && origin.row==Id::unique(("bp-set-row",COMPATIBILITY,"compat-tool")));
    let cached=ctx.data(|data|data.get_temp::<CompatCatalog>(key));
    let result=compatibility_catalog_for_owner(cached,owner,opened,Instant::now(),
        client::runtime_config::discovered_global_compat_catalog);
    if let Some(snapshot)=result.as_ref(){
        ctx.data_mut(|data|data.insert_temp(key,snapshot.clone()));
    }
    result
}

#[cfg(target_os = "linux")]
fn compatibility_catalog_label(tool: &client::runtime_config::DiscoveredTool) -> String {
    let label: String = tool.display.chars().filter(|ch| !ch.is_control()).take(88).collect();
    if label.trim().is_empty() { t!("Unavailable").to_owned() } else { label.trim().to_owned() }
}

#[cfg(target_os = "linux")]
fn global_registration_conflict_note() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Installed, but conflicting registrations make this tool unavailable.",
        i18n::Lang::SimplifiedChinese => "已安装，但多个注册冲突，暂不可选。",
        i18n::Lang::Russian => "Инструмент установлен, но недоступен из-за конфликта регистраций.",
        i18n::Lang::French => "Outil installé, mais indisponible en raison de plusieurs enregistrements en conflit.",
        i18n::Lang::Spanish => "La herramienta está instalada, pero no se puede seleccionar por registros en conflicto.",
    }
}

#[cfg(target_os = "linux")]
fn global_default_tool_label() -> String {
    // The official token belongs to Settings -> Steam Play, not per-title
    // Properties. Older offline Steam catalogs may not contain this token.
    let fallback = match i18n::language() {
        i18n::Lang::English => "Default compatibility tool:",
        i18n::Lang::SimplifiedChinese => "默认兼容性工具：",
        i18n::Lang::Russian => "Инструмент совместимости по умолчанию:",
        i18n::Lang::French => "Outil de compatibilité par défaut :",
        i18n::Lang::Spanish => "Herramienta de compatibilidad predeterminada:",
    };
    i18n::steam_loc_or("#Settings_SteamPlay_DefaultTool", fallback).trim().to_owned()
}

#[cfg(target_os = "linux")]
fn compatibility_catalog_labels(tools: &[client::runtime_config::DiscoveredTool], automatic: &str) -> Vec<String> {
    let base: Vec<_> = tools.iter().map(compatibility_catalog_label).collect();
    // Assign an ordinal over exact public registration keys rather than menu
    // order. Use the whole admitted catalogue even when Show all is off so a
    // closed value and the same row in the picker keep the same identity.
    let mut order: Vec<_> = (0..tools.len()).collect();
    order.sort_by(|&a, &b| tools[a].name.cmp(&tools[b].name));
    let mut ranks = vec![0; tools.len()];
    for (rank, index) in order.into_iter().enumerate() { ranks[index] = rank + 1; }
    base.iter().enumerate().map(|(index, label)| {
        // Reserve the prefix for our own disambiguation. A friendly name
        // that imitates it or Automatic must not collide with a generated label.
        if !label.starts_with('#') && label != automatic
            && base.iter().filter(|other| *other == label).count() == 1 {
            return label.clone();
        }
        let tool = &tools[index];
        // A registration key is public metadata, not its installation or
        // command. Only a bounded, plain identifier is eligible for display;
        // arbitrary names use the stable catalogue ordinal instead.
        let key = tool.name.as_str();
        let hint = if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
            let key = if key.len() <= 22 { key.to_owned() }
                else { format!("{}…{}", &key[..8], &key[key.len()-12..]) };
            format!(" {key}")
        } else { String::new() };
        let arch = if tool.arm64 { " ARM64" } else { "" };
        // Put the distinguishing portion *before* a long common display
        // prefix. Keep the original 88-character presentation bound.
        let prefix = format!("#{}{arch}{hint} · ", ranks[index]);
        let rest: String = label.chars().take(88usize.saturating_sub(prefix.chars().count())).collect();
        prefix + rest.as_str()
    }).collect()
}

#[cfg(target_os = "linux")]
fn global_tool_choices(tools: &[client::runtime_config::DiscoveredTool], saved: Option<&str>,
    show_all: bool, arm64: bool, registered: impl Fn(&client::runtime_config::DiscoveredTool)->bool)
    -> Vec<client::runtime_config::DiscoveredTool>
{
    use client::runtime_config::{CompatToolOrigin, named_compat_tool_eligibility, tool_name_matches};
    let valve_version = |tool: &client::runtime_config::DiscoveredTool| {
        if tool.origin != CompatToolOrigin::ValveProton { return None; }
        tool.name.trim_end_matches("-arm64").strip_prefix("proton_")?.parse::<u32>().ok()
    };
    let eligible: Vec<_> = tools.iter().filter(|&tool| {
        named_compat_tool_eligibility(tools, &tool.name, arm64).is_ok_and(|entry| entry == tool)
            && registered(tool)
    }).collect();
    let newest = eligible.iter().filter_map(|tool| valve_version(tool)).max();
    eligible.into_iter().filter(|tool| show_all
        || saved.is_some_and(|name| tool_name_matches(name, &tool.name))
        || (tool.origin != CompatToolOrigin::WineCellar
            && valve_version(tool).is_none_or(|version| Some(version) == newest)))
        .cloned().collect()
}

#[cfg(target_os = "linux")]
fn confirm_global_tool(fresh:&client::runtime_config::GlobalCompatCatalog,
    presented:&client::runtime_config::GlobalCompatCatalog,
    shown:&client::runtime_config::DiscoveredTool,arm64:bool)->Option<String>{
    let (row,registration)=presented.eligible_registration(&shown.name,arm64).ok()?;
    if row!=shown{return None;}
    fresh.confirm_registration(shown,registration,arm64)
}

#[cfg(target_os = "linux")]
pub(super) fn compatibility_rows(bp: &mut BigPicture, frame: &Frame<'_>, ctx: &egui::Context) -> Vec<Row> {
    let scope = compatibility_settings_scope(bp, frame);
    let show_all = frame.app.compatibility_show_all();
    let enabled = scope.is_some() && show_all.is_some();
    let arm64 = cfg!(target_arch = "aarch64");
    let saved = if enabled { client::proton_override() } else { None };
    let catalog=scope.zip(show_all).and_then(|(scope,show_all)|compatibility_catalog(bp,ctx,
        CompatCatalogOwner{scope,show_all,saved:saved.clone()}));
    compatibility_rows_from_catalog(scope, show_all, saved, catalog, arm64)
}

// The actual Settings row constructor shares its immutable catalogue input
// with offline regression fixtures. Its effect retains the real owner,
// registration re-observation and compare-and-set checks below.
#[cfg(target_os = "linux")]
fn compatibility_rows_from_catalog(scope: Option<CompatCatalogScope>, show_all: Option<bool>,
    saved: Option<String>, catalog: Option<CompatCatalog>, arm64: bool) -> Vec<Row> {
    use client::runtime_config::{CompatToolEligibilityError, named_compat_tool_eligibility};
    let label = global_default_tool_label();
    let show_all_label = i18n::steam_loc_or("#Settings_SteamPlay_ShowAll", t!("Show all compatibility tools"));
    let enabled = scope.is_some() && show_all.is_some();
    let empty=client::runtime_config::GlobalCompatCatalog::default();
    let registry=catalog.as_ref().map(|snapshot|&snapshot.registry).unwrap_or(&empty);
    let tools=&registry.tools;
    let live=saved.as_deref().and_then(|name|registry.eligible_registration(name,arm64).ok().map(|(tool,_)|tool));
    let registered=|tool:&client::runtime_config::DiscoveredTool|
        registry.eligible_registration(&tool.name,arm64).is_ok_and(|(row,_)|row==tool);
    let projected=global_tool_choices(tools,saved.as_deref(),show_all.unwrap_or(false),arm64,&registered);
    let all = global_tool_choices(tools, saved.as_deref(), true, arm64, &registered);
    let automatic = t!("Automatic");
    let labels = compatibility_catalog_labels(&all, automatic);
    let label_for = |tool: &client::runtime_config::DiscoveredTool| {
        all.iter().position(|item| item == tool).map(|i| labels[i].clone())
            .unwrap_or_else(|| compatibility_catalog_label(tool))
    };
    let selected = if saved.is_none() { Some(0) } else {
        live.and_then(|tool| projected.iter().position(|item| item == tool)).map(|i| i + 1)
    };
    let value = if !enabled {
        t!("Unavailable").to_owned()
    } else if saved.is_none() { t!("Automatic").to_owned() } else {
        live.map(&label_for).unwrap_or_else(|| t!("Unavailable").to_owned())
    };
    let note = if !enabled {
        t!("Compatibility preferences are unavailable.").to_owned()
    } else if catalog.is_none(){
        t!("Compatibility selection changed. Open the list again.").to_owned()
    } else if arm64 && tools.iter().any(|tool| tool.arm64
        && saved.as_deref().is_none_or(|name| client::runtime_config::tool_name_matches(name, &tool.name))
        && matches!(registry.eligible_registration(&tool.name, true), Err(CompatToolEligibilityError::Ambiguous)))
    {
        global_registration_conflict_note().to_owned()
    } else if saved.is_some() && live.is_none() {
        let reason = match named_compat_tool_eligibility(tools, saved.as_deref().unwrap_or_default(), arm64) {
            Err(CompatToolEligibilityError::IncompatibleArchitecture) => t!("The saved tool is not compatible with this device."),
            _ => t!("Saved Proton is unavailable"),
        };
        reason.to_owned()
    } else {
        // The picker is a projection of eligible registrations, not the
        // installation inventory. Explain known exclusions before an empty
        // picker falls back to the no-installation message.
        let incompatible = if show_all == Some(true) {
            let mut excluded = tools.iter().filter(|tool| matches!(
                named_compat_tool_eligibility(tools, &tool.name, arm64),
                Err(CompatToolEligibilityError::IncompatibleArchitecture),
            ));
            excluded.next().map(|tool| {
                let name = compatibility_catalog_label(tool);
                if excluded.next().is_some() {
                    t!("{name} and other tools are not compatible with this device.", name = name).to_owned()
                } else {
                    t!("{name} is not compatible with this device.", name = name).to_owned()
                }
            })
        } else { None };
        if let Some(reason) = incompatible {
            reason
        } else if projected.is_empty() && saved.is_none() {
            if show_all == Some(false) && !all.is_empty() {
                t!("Turn on Show all to see more compatibility tools.").to_owned()
            } else {
                t!("No installed Proton versions found.").to_owned()
            }
        } else { String::new() }
    };
    let step = if let Some(catalog)=catalog.filter(|_|enabled && (!projected.is_empty() || saved.is_some())){
        // Opaque catalog sequence binds this actual presentation, not a path,
        // command, argument list or other private installation information.
        let keys=std::iter::once((format!("automatic:{}",catalog.sequence),automatic.to_owned()))
            .chain(projected.iter().map(|tool|(format!("tool:{}:{}",catalog.sequence,tool.name),label_for(tool))))
            .collect::<Vec<_>>();
        keyed_menu_step(keys, selected, move |bp, frame, ctx, change| {
            let ChoiceChange::Pick(index) = change else { return; };
            if scope.is_none() || compatibility_settings_scope(bp, frame) != scope
                || frame.app.compatibility_show_all() != show_all
                || client::proton_override() != saved
            {
                frame.actions.push(Action::Toast(t!("Compatibility selection changed. Open the list again.").into()));
                return;
            }
            if index == 0 && Some(index) == selected { return; }
            let choice = if index == 0 { None } else {
                let Some(shown) = projected.get(index - 1) else { return; };
                let fresh=client::runtime_config::discovered_global_compat_catalog();
                let Some(name)=confirm_global_tool(&fresh,&catalog.registry,shown,arm64) else {
                    let key=Id::new(("w41-compatibility-catalog",ctx.viewport_id()));
                    ctx.data_mut(|data|data.remove::<CompatCatalog>(key));
                    frame.actions.push(Action::Toast(t!("Compatibility selection changed. Open the list again.").into()));
                    ctx.request_repaint();
                    return;
                };
                Some(name)
            };
            // The fresh registry observation is read-only; the original
            // scope, prior saved preference and CAS still own the write.
            if compatibility_settings_scope(bp,frame)!=scope
                || frame.app.compatibility_show_all()!=show_all || client::proton_override()!=saved {
                frame.actions.push(Action::Toast(t!("Compatibility selection changed. Open the list again.").into()));
                ctx.request_repaint();
                return;
            }
            if Some(index) == selected { return; }
            if frame.app.commit_compatibility_default(&saved, choice).is_err() {
                frame.actions.push(Action::Toast(t!("Could not save settings.").into()));
            } else {
                bp.compat_cache = None;
                bp.manage.invalidate_steam_compat_snapshot();
            }
            ctx.request_repaint();
        })
    } else { step_act(|_, _, _, _| {}) };
    vec![
        choice("compat-tool", &label, &note, value, true, true, step),
        Row::Toggle {
            key: "compat-show-all".into(), label: show_all_label.to_owned(),
            note: if show_all.is_none() { t!("Not confirmed").into() } else { String::new() },
            on: show_all.unwrap_or(false), enabled,
            act: act(move |bp, frame, ctx| {
                if scope.is_none() || compatibility_settings_scope(bp, frame) != scope { return; }
                if let Some(expected) = show_all
                    && frame.app.commit_compatibility_show_all(expected).is_err()
                {
                    frame.actions.push(Action::Toast(t!("Could not save settings.").into()));
                }
                ctx.request_repaint();
            }),
        },
    ]
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn w41_global_catalog_filters_legacy_and_never_confirms_an_off_arch_removed_or_ambiguous_option() {
    use client::runtime_config::{CompatToolOrigin, DiscoveredTool, named_compat_tool_eligibility};
    let valve = |name: &str, arm64| DiscoveredTool {
        name: name.to_owned(), display: name.to_owned(), origin: CompatToolOrigin::ValveProton, arm64,
    };
    let modern = valve("proton_11-arm64", true);
    let old = valve("proton_9-arm64", true);
    let x86 = valve("proton_11", false);
    let entries = vec![modern.clone(), old.clone(), x86.clone()];
    assert_eq!(global_tool_choices(&entries, None, false, true, |_|true), [modern.clone()]);
    assert_eq!(global_tool_choices(&entries, Some(&old.name), false, true, |_|true), [modern.clone(), old.clone()]);
    assert_eq!(global_tool_choices(&entries, Some(&x86.name), true, true, |_|true), [modern.clone(), old.clone()]);
    assert!(global_tool_choices(&[], None, true, true, |_|true).is_empty());
    assert_eq!(named_compat_tool_eligibility(&entries,&modern.name,true).ok(),Some(&modern));
    assert!(named_compat_tool_eligibility(&entries[1..],&modern.name,true).is_err());
    assert!(named_compat_tool_eligibility(&entries,&x86.name,true).is_err());
    let alias=valve("4628740",true);
    assert!(global_tool_choices(&[modern.clone(),alias],None,true,true, |_|true).is_empty());
    // A label-only entry never hides the next real registered choice.
    assert_eq!(global_tool_choices(&entries,None,false,true,|t|t==&old),[old]);
    // Full confirmation assertions, including all existing wrong-arch,
    // removal and alias cases, use opaque real-shape synthetic witnesses
    // in runtime_config::tests, not fabricated public registration fields.
}

#[cfg(all(test,target_os="linux"))]
#[test]
fn w52_global_compat_catalog_keeps_opening_identity_and_retires_changed_owner(){
    use client::runtime_config::GlobalCompatCatalog;
    let now=Instant::now();
    let owner=CompatCatalogOwner{scope:(17,11,2,3),show_all:false,saved:Some("old".into())};
    let original=compatibility_catalog_for_owner(None,owner.clone(),false,now,GlobalCompatCatalog::default).unwrap();
    let late=now+Duration::from_secs(9);
    let still_open=compatibility_catalog_for_owner(Some(original.clone()),owner.clone(),true,late,
        ||panic!("open picker must not substitute fresh registry")).unwrap();
    assert_eq!(still_open.sequence,original.sequence);
    assert_eq!(still_open.at,original.at);
    for changed in [CompatCatalogOwner{show_all:true,..owner.clone()},
        CompatCatalogOwner{saved:None,..owner.clone()},
        CompatCatalogOwner{scope:(17,12,2,3),..owner.clone()},
        CompatCatalogOwner{scope:(17,11,2,4),..owner.clone()}] {
        assert!(compatibility_catalog_for_owner(Some(original.clone()),changed,true,late,
            ||panic!("changed owner must retire, not discover")).is_none());
    }
    assert!(compatibility_catalog_for_owner(None,owner.clone(),true,late,
        ||panic!("missing opening witness must retire")).is_none());
    let reopened=compatibility_catalog_for_owner(Some(original.clone()),owner,false,late,
        GlobalCompatCatalog::default).unwrap();
    assert_ne!(reopened.sequence,original.sequence);
    assert_eq!(reopened.at,late);
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn w53_global_compat_default_scope_and_duplicate_arm_builds_are_readable() {
    use crate::bigpicture::{Press, steam_skin_switch::ActiveSkin};
    use crate::bigpicture::focus::Dir;
    use client::runtime_config::{CompatToolEligibilityError, global_compat_catalog_from_root};
    use std::os::unix::fs::PermissionsExt;

    // Real VDF discovery in an explicit temporary root. No discovery of a
    // user's installations, environment mutation, executable launch or writes
    // to the actual compatibility setting.
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let dirs = root.join("compatibilitytools.d");
    std::fs::create_dir_all(root.join("steamapps")).unwrap();
    let common = "Synthetic Proton common version title ".repeat(4);
    let make = |dirs: &std::path::Path, folder: &str, name: &str, title: &str, machine: u16| {
        let dir = dirs.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compatibilitytool.vdf"), format!(
            r#""compatibilitytools" {{ "compat_tools" {{ "{name}" {{ "display_name" "{title}" }} }} }}"#
        )).unwrap();
        let mut elf = vec![0u8; 120];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16..18].copy_from_slice(&3u16.to_le_bytes());
        elf[18..20].copy_from_slice(&machine.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());
        let command = dir.join("proton");
        std::fs::write(&command, &elf).unwrap();
        std::fs::set_permissions(command, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let first = "fixture-arm64-v1";
    let second = "fixture-arm64-v2";
    make(&dirs, "private-path-a", first, &format!("{common} v1"), 183);
    make(&dirs, "private-path-b", second, &format!("{common} v2"), 183);
    // Documented aliases with different physical registrations must stay
    // ambiguous and never gain an interactive row through label handling.
    make(&dirs, "alias-one", "proton_11-arm64", "Alias one", 183);
    make(&dirs, "alias-two", "4628740", "Alias two", 183);
    let registry = global_compat_catalog_from_root(root, [dirs.clone()]);
    let (one, _) = registry.eligible_registration(first, true).unwrap();
    let (two, _) = registry.eligible_registration(second, true).unwrap();
    assert_eq!(compatibility_catalog_label(one), compatibility_catalog_label(two));
    assert_eq!(confirm_global_tool(&registry, &registry, one, true).as_deref(), Some(first));
    assert_eq!(confirm_global_tool(&registry, &registry, two, true).as_deref(), Some(second));
    assert_eq!(registry.eligible_registration("4628740", true).unwrap_err(), CompatToolEligibilityError::Ambiguous);
    assert!(registry.eligible_registration("proton_11-arm64", true).is_err());

    // Separate, caller-owned roots: one real x86-64 registration versus
    // no registration at all. Neither directory is an installed Steam root.
    let x86_fixture = tempfile::tempdir().unwrap();
    let x86_root = x86_fixture.path();
    let x86_dirs = x86_root.join("compatibilitytools.d");
    std::fs::create_dir_all(x86_root.join("steamapps")).unwrap();
    let x86_key = "fixture-x86-only";
    let x86_title = "Synthetic x86 Proton";
    make(&x86_dirs, "x86-only", x86_key, x86_title, 62);
    let x86 = global_compat_catalog_from_root(x86_root, [x86_dirs]);
    assert_eq!(x86.tools.len(), 1);
    assert!(x86.eligible_registration(x86_key, false).is_ok());
    assert_eq!(x86.eligible_registration(x86_key, true).unwrap_err(),
        CompatToolEligibilityError::IncompatibleArchitecture);

    let empty_fixture = tempfile::tempdir().unwrap();
    let empty_root = empty_fixture.path();
    let empty_dirs = empty_root.join("compatibilitytools.d");
    std::fs::create_dir_all(empty_root.join("steamapps")).unwrap();
    std::fs::create_dir_all(&empty_dirs).unwrap();
    let empty = global_compat_catalog_from_root(empty_root, [empty_dirs]);
    assert!(empty.tools.is_empty());

    // Two physical installations under the same public key are inventory but
    // not choices. Re-observe after removing one; never launch either command.
    let dupe_fixture = tempfile::tempdir().unwrap();
    let dupe_root = dupe_fixture.path();
    let dupe_dirs = dupe_root.join("compatibilitytools.d");
    std::fs::create_dir_all(dupe_root.join("steamapps")).unwrap();
    let dupe_key = "fixture-arm64-duplicate";
    make(&dupe_dirs, "a", dupe_key, "Synthetic ARM A", 183);
    make(&dupe_dirs, "b", dupe_key, "Synthetic ARM B", 183);
    let duplicates = global_compat_catalog_from_root(dupe_root, [dupe_dirs.clone()]);
    assert_eq!(duplicates.eligible_registration(dupe_key, true).unwrap_err(), CompatToolEligibilityError::Ambiguous);
    std::fs::rename(dupe_dirs.join("b"), dupe_root.join("withdrawn")).unwrap();
    let unique = global_compat_catalog_from_root(dupe_root, [dupe_dirs]);
    assert!(unique.eligible_registration(dupe_key, true).is_ok());

    let cellar_fixture = tempfile::tempdir().unwrap();
    let cellar_root = cellar_fixture.path();
    let cellar_dirs = cellar_root.join("wine-cellar");
    std::fs::create_dir_all(cellar_root.join("steamapps")).unwrap();
    let cellar_key = "fixture-cellar";
    make(&cellar_dirs, "arm64-tool", cellar_key, "Synthetic Cellar Proton", 183);
    let cellar = global_compat_catalog_from_root(cellar_root, [cellar_dirs]);
    let (cellar_tool, _) = cellar.eligible_registration(cellar_key, true).unwrap();
    assert_eq!(cellar_tool.origin, client::runtime_config::CompatToolOrigin::WineCellar);

    crate::builtin::with_language(i18n::Lang::English, || {
        let scope = (17, 11, 2, 3);
        for (catalog, expected) in [
            (x86, format!("{x86_title} is not compatible with this device.")),
            (empty, "No installed Proton versions found.".into()),
        ] {
            let owner = CompatCatalogOwner { scope, show_all: true, saved: None };
            let snapshot = CompatCatalog { owner, at: Instant::now(), sequence: 40, registry: catalog };
            let rows = compatibility_rows_from_catalog(Some(scope), Some(true), None, Some(snapshot), true);
            let Some(Row::Choice { label, note, value, step, .. }) = rows.into_iter()
                .find(|row| matches!(row, Row::Choice { key, .. } if key == "compat-tool"))
                else { panic!("global default tool row missing") };
            assert_eq!(value, "Automatic");
            assert_eq!(note, expected);
            assert!(step.menu.is_none(), "there must be no selectable compatibility option");
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(COMPATIBILITY, 0.0);
            let source = Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool"));
            let mut activation = Some(step);
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                if let Some(step) = activation.take() {
                    route_listed_setting_row(&mut bp, ui.ctx(), source, &label, &value, true, true, step);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!bp.settings.listed_dropdown.is_open(),
                "activation without a picker must not yield a selection or save");
        }
        for show_all in [false, true] {
            for (sequence, catalog, conflict) in [(50, &duplicates, true), (51, &unique, false)] {
                let owner = CompatCatalogOwner { scope, show_all, saved: None };
                let snapshot = CompatCatalog { owner, at: Instant::now(), sequence, registry: catalog.clone() };
                let rows = compatibility_rows_from_catalog(Some(scope), Some(show_all), None, Some(snapshot), true);
                let Some(Row::Choice { note, step, value, .. }) = rows.into_iter()
                    .find(|row| matches!(row, Row::Choice { key, .. } if key == "compat-tool"))
                    else { panic!("missing compatibility row") };
                assert_eq!(value, "Automatic");
                if conflict {
                    assert_eq!(note, "Installed, but conflicting registrations make this tool unavailable.");
                    assert!(step.menu.is_none());
                } else {
                    assert!(note.is_empty());
                    let menu = step.menu.expect("unique installation becomes selectable on a fresh observation");
                    assert_eq!(menu.entries.len(), 2);
                    assert!(menu.entries.iter().any(|(key, _)| key == &format!("tool:51:{dupe_key}")));
                }
            }
            let owner = CompatCatalogOwner { scope, show_all, saved: None };
            let snapshot = CompatCatalog { owner, at: Instant::now(), sequence: 41, registry: cellar.clone() };
            let rows = compatibility_rows_from_catalog(Some(scope), Some(show_all), None, Some(snapshot), true);
            let Some(Row::Choice { note, step, .. }) = rows.into_iter()
                .find(|row| matches!(row, Row::Choice { key, .. } if key == "compat-tool"))
                else { panic!("global default tool row missing") };
            if show_all {
                let menu = step.menu.expect("Show all reveals the eligible ARM64 Cellar installation");
                assert_eq!(menu.entries.len(), 2);
                assert!(menu.entries.iter().any(|(key, _)| key == &format!("tool:41:{cellar_key}")));
            } else {
                assert!(step.menu.is_none(), "Cellar remains hidden when Show all is off");
                assert_eq!(note, "Turn on Show all to see more compatibility tools.");
            }
        }
    });

    for (lang, fallback) in [
        (i18n::Lang::English, "Default compatibility tool:"),
        (i18n::Lang::SimplifiedChinese, "默认兼容性工具："),
        (i18n::Lang::Russian, "Инструмент совместимости по умолчанию:"),
    ] {
        crate::builtin::with_language(lang, || {
            for scale in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut bp = BigPicture::default();
                bp.open_settings_at(COMPATIBILITY, 0.0);
                apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                bp.sync_skin_with_ctx(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
                let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(960.0, 500.0));
                let source = Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool"));
                let scope = (17, 11, 2, 3);
                let make_rows = |sequence, all, saved: &str| {
                    let owner = CompatCatalogOwner { scope, show_all: all, saved: Some(saved.to_owned()) };
                    let snapshot = CompatCatalog { owner, at: Instant::now(), sequence, registry: registry.clone() };
                    compatibility_rows_from_catalog(Some(scope), Some(all), Some(saved.to_owned()), Some(snapshot), true)
                };
                let extract = |rows: Vec<Row>| -> (String, String, StepAct) {
                    assert!(rows.iter().any(|row| matches!(row, Row::Toggle { key, .. } if key == "compat-show-all")));
                    let Some(Row::Choice { label, value, step, .. }) = rows.into_iter()
                        .find(|row| matches!(row, Row::Choice { key, .. } if key == "compat-tool"))
                        else { panic!("global default tool row missing") };
                    (label, value, step)
                };
                let (title, closed, step) = extract(make_rows(7, true, first));
                assert_eq!(title, i18n::steam_loc_for_lang(lang, "#Settings_SteamPlay_DefaultTool", fallback).trim());
                assert_ne!(title, i18n::steam_loc_or("#Settings_SteamPlay_SelectTool", t!("Select compatibility tool")));
                let options = step.menu.as_ref().unwrap();
                assert_eq!(options.entries.len(), 3);
                let first_index = options.entries.iter().position(|(key, _)| key == &format!("tool:7:{first}")).unwrap();
                let second_index = options.entries.iter().position(|(key, _)| key == &format!("tool:7:{second}")).unwrap();
                // Original production order and exact IDs, no alias proxy.
                assert_eq!(options.selected, Some(first_index));
                assert_eq!(closed, options.entries[first_index].1);
                let names = [options.entries[first_index].1.clone(), options.entries[second_index].1.clone()];
                assert_ne!(names[0], names[1]);
                for (name, identity) in names.iter().zip([first, second]) {
                    assert!(name.starts_with('#') && name.contains("ARM64") && name.contains(identity));
                    assert!(name.chars().count() <= 88 && !name.contains("private-path"));
                }
                let (_, second_closed, _) = extract(make_rows(8, true, second));
                assert_eq!(second_closed, names[1]);
                let (_, hidden_closed, _) = extract(make_rows(9, false, first));
                assert_eq!(hidden_closed, names[0]);

                let mut clock = 0.0;
                let mut drive = |bp: &mut BigPicture, sequence, activated, saved: &str, mut presses: Vec<(Press, bool)>| {
                    clock += 0.25;
                    let mut result = None;
                    let mut input = egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(clock), ..Default::default() };
                    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(if scale == 1.0 { 1.0 } else { 1.42 });
                    let mut out = ctx.run_ui(input, |ui| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, if scale == 1.5 { 150 } else { 100 });
                        let captured = capture_settings_dropdown(bp, ui.ctx(), &mut presses, true, true);
                        let (label, value, step) = extract(make_rows(sequence, true, saved));
                        route_listed_setting_row(bp, ui.ctx(), source, &label, &value, true, activated, step);
                        if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, body, scale, &captured, None) {
                            assert_eq!((section, row), (COMPATIBILITY, source));
                            restore_listed_choice(bp, section, row);
                            // Inspect the actual returned option key rather than
                            // invoking the production preference-writing effect.
                            result = Some(pick.map(|(step, index)| step.menu.unwrap().entries[index].0.clone()));
                        }
                    });
                    textures.finish(&mut out);
                    (result, out)
                };
                assert_eq!(drive(&mut bp, 7, true, first, vec![]).0, None);
                let (_, drawn) = drive(&mut bp, 7, false, first, vec![]);
                for name in &names {
                    let shape = drawn.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.job.text == *name => Some(t),
                        _ => None,
                    }).expect("actual duplicate-build dropdown row painted");
                    assert!(!shape.galley.elided, "distinct build must remain readable");
                    assert!(body.intersects(shape.galley.mesh_bounds.translate(shape.pos.to_vec2())));
                }
                let dir = if second_index > first_index { Dir::Down } else { Dir::Up };
                assert_eq!(drive(&mut bp, 7, false, first, vec![(Press::Move(dir), false)]).0, None);
                assert_eq!(drive(&mut bp, 7, false, first, vec![(Press::A, false)]).0,
                    Some(Some(format!("tool:7:{second}"))));
                assert_eq!(bp.focus.current, Some(source));
                assert_eq!(drive(&mut bp, 8, true, second, vec![]).0, None);
                assert_eq!(drive(&mut bp, 8, false, second, vec![]).0, None);
                // A changed presentation sequence retires the old opening.
                assert_eq!(drive(&mut bp, 9, false, second, vec![(Press::A, false)]).0, Some(None));
                assert!(!bp.settings.listed_dropdown.is_open());
            }
        });
    }

    // The collision policy also handles control-stripped names and a public
    // display that imitates a reserved prefix, without ever printing a path
    // or command as a disambiguator.
    let mut copies = [one.clone(), two.clone(), one.clone()];
    copies[0].display = "Same\u{0007} Name".into();
    copies[1].display = "Same Name".into();
    copies[2].name = "private/path with spaces".into();
    copies[2].display = "Same Name".into();
    let labels = compatibility_catalog_labels(&copies, "Automatic");
    assert_ne!(labels[0], labels[1]);
    assert_ne!(labels[1], labels[2]);
    assert!(!labels[2].contains("private/path"));
}


/// Keyboard trigger setting is a single-field transaction. A failed write
/// must not change either the live OSK or its visible saved preference.
fn commit_trigger_clicks(
    prefs: &mut OskPreferences,
    expected: bool,
    save: impl FnOnce(&OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    if prefs.trigger_clicks != expected { return Ok(false); }
    let mut next = prefs.clone();
    next.trigger_clicks = !expected;
    next.sanitize();
    save(&next)?;
    *prefs = next;
    Ok(true)
}

fn confirms_trigger_readback(raw: &str, expected: &OskPreferences) -> bool {
    // serde defaults are legitimate for reading an old file, not evidence
    // that the newly requested explicit field was written.
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else { return false; };
    value.get("trigger_clicks").and_then(serde_json::Value::as_bool) == Some(expected.trigger_clicks)
        && OskPreferences::try_from_json(raw).is_ok_and(|actual| &actual == expected)
}

fn save_trigger_clicks_confirmed(next: &OskPreferences) -> std::io::Result<()> {
    use std::io::Read as _;
    let path = OskPreferences::default_store_path().ok_or(std::io::ErrorKind::NotFound)?;
    next.save_to_path(&path)?;
    // Re-read only Aurora's own bounded regular preferences file via the
    // existing path contract. Do not use the load-or-default fallback.
    const MAX: u64 = 64 * 1024;
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.file_type().is_file() || meta.len() > MAX {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let file = std::fs::File::open(&path)?;
    if !file.metadata()?.is_file() { return Err(std::io::ErrorKind::InvalidData.into()); }
    let mut raw = String::new();
    file.take(MAX+1).read_to_string(&mut raw)?;
    if raw.len() as u64 > MAX || !confirms_trigger_readback(&raw, next) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeKeyboardChoice {
    HapticStrength(HapticUiStrength),
    OverlayPosition(OskPositionMode),
    Current(OskInputLanguage),
}

impl NativeKeyboardChoice {
    fn apply(self, prefs: &mut OskPreferences) -> bool {
        match self {
            Self::HapticStrength(strength) => prefs.set_haptic_strength(strength),
            Self::OverlayPosition(mode) => prefs.set_position_for(OskPositionSurface::GameOverlay, mode),
            Self::Current(lang) => prefs.select_layout(lang),
        }
    }
}

fn commit_native_keyboard_choice(
    prefs: &mut OskPreferences, before: &OskPreferences, choice: NativeKeyboardChoice,
    save: impl FnOnce(&OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    if prefs != before { return Ok(false); }
    let mut next = before.clone();
    if !choice.apply(&mut next) { return Ok(false); }
    next.sanitize();
    save(&next)?;
    *prefs = next;
    Ok(true)
}

impl SettingsState {
    // Only a live ordinary host calls this. Share the already loaded root
    // preference with an isolated editor context; no new unowned disk read.
    pub(in crate::bigpicture) fn sync_globe_context(&self, root: &egui::Context, surface: &egui::Context) {
        let known = root.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY)));
        if self.osk_prefs_loaded && known.as_ref().is_some_and(|p| p != &self.osk_prefs) { return; }
        if let Some(prefs) = known.or_else(|| self.osk_prefs_loaded.then(|| self.osk_prefs.clone())) {
            surface.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs));
        }
    }

    pub(in crate::bigpicture) fn commit_globe_layout<T: Eq>(
        &mut self, root: &egui::Context, surface: &egui::Context,
        origin: Option<&T>, current: Option<&T>, receipt: &osk::GlobeLayoutSwitch,
    ) -> std::io::Result<Option<OskPreferences>> {
        self.commit_globe_layout_with(root, surface, origin, current, receipt, OskPreferences::save_globe_layout_confirmed)
    }

    fn commit_globe_layout_with<T: Eq>(
        &mut self, root: &egui::Context, surface: &egui::Context,
        origin: Option<&T>, current: Option<&T>, receipt: &osk::GlobeLayoutSwitch,
        save: impl FnOnce(&OskPreferences, OskInputLanguage) -> std::io::Result<OskPreferences>,
    ) -> std::io::Result<Option<OskPreferences>> {
        use std::io::ErrorKind;
        if origin.is_none() || origin != current { return Ok(None); }
        let before = &receipt.before;
        let cycle = &before.enabled_languages;
        let exact_next = cycle.len() > 1 && cycle.iter().position(|&l| l == receipt.from)
            .is_some_and(|i| cycle[(i+1) % cycle.len()] == receipt.to);
        if !exact_next || receipt.from == receipt.to { return Ok(None); }
        if self.osk_prefs_loaded && &self.osk_prefs != before { return Err(ErrorKind::WouldBlock.into()); }
        for ctx in [root, surface] {
            if ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY)))
                .is_some_and(|p| &p != before) { return Err(ErrorKind::WouldBlock.into()); }
        }
        let mut expected = before.clone();
        if !expected.select_layout(receipt.to) { return Ok(None); }
        let saved = save(before, receipt.to)?;
        if saved != expected { return Err(ErrorKind::InvalidData.into()); }
        // One confirmed preference object, shared by Settings and both
        // window contexts. Failed/retired/local switches never publish it.
        self.osk_prefs_loaded = true;
        self.osk_prefs = saved.clone();
        publish_osk_prefs(root, &saved);
        surface.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), saved.clone()));
        Ok(Some(saved))
    }
}

fn publish_native_keyboard_choice(
    settings: &mut SettingsState, ctx: &egui::Context, before: &OskPreferences,
    choice: NativeKeyboardChoice, save: impl FnOnce(&OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if !settings.osk_prefs_loaded { return Ok(()); }
    let changed = match commit_native_keyboard_choice(&mut settings.osk_prefs, before, choice, save) {
        Ok(changed) => changed,
        Err(error) => {
            // Retain the displayed/context snapshots on rejection, but do not
            // leave Settings permanently stuck comparing against a stale row.
            if matches!(choice, NativeKeyboardChoice::Current(_) | NativeKeyboardChoice::OverlayPosition(_))
                || (matches!(choice, NativeKeyboardChoice::HapticStrength(_))
                    && error.kind() == std::io::ErrorKind::WouldBlock)
            {
                settings.osk_prefs_loaded = false;
            }
            return Err(error);
        }
    };
    if changed {
        // Do not replay a queued pulse after confirming a new level.
        #[cfg(not(test))]
        if matches!(choice, NativeKeyboardChoice::HapticStrength(_)) {
            client::pads::retire_osk_haptics();
        }
        publish_osk_prefs(ctx, &settings.osk_prefs);
    }
    Ok(())
}

fn apply_native_keyboard_choice(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    visit: osk_position_dropdown::KeyboardPrefsVisit, before: &OskPreferences,
    choice: NativeKeyboardChoice,
) {
    if !quick_chat::surface_live(bp, ctx) || ctx.will_discard()
        || ctx.current_pass_index() != 0 || f.app.demo || f.app.exiting
        || osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx) != visit
    { return; }
    let result = publish_native_keyboard_choice(&mut bp.settings, ctx, before, choice, |next| match choice {
        NativeKeyboardChoice::Current(_) => OskPreferences::save_current_layout_confirmed(before, next),
        NativeKeyboardChoice::OverlayPosition(_) => OskPreferences::save_position_confirmed(before, next, OskPositionSurface::GameOverlay),
        NativeKeyboardChoice::HapticStrength(_) => OskPreferences::save_haptic_strength_confirmed(before, next),
    });
    if result.is_err() {
        f.actions.push(Action::Toast(t!("Keyboard setting save could not be confirmed.").into()));
    }
}

fn osk_haptic_strength_row(
    prefs: &OskPreferences, visit: osk_position_dropdown::KeyboardPrefsVisit,
) -> Row {
    let strengths = HapticUiStrength::ALL;
    let label = |strength| match strength {
        HapticUiStrength::Off => t!("Off"),
        HapticUiStrength::Low => t!("Low"),
        HapticUiStrength::Medium => t!("Medium"),
        HapticUiStrength::High => t!("High"),
    };
    let strength = prefs.haptic_strength();
    let selected = strengths.iter().position(|&candidate| candidate == strength);
    let keys = strengths.into_iter().map(|candidate| {
        (visit.option_key(candidate.label_en()), label(candidate).to_owned())
    });
    let before = prefs.clone();
    choice(
        "osk-haptic-strength",
        &i18n::steam_loc_or("#Settings_Keyboard_Haptics", t!("Haptics")),
        "",
        label(strength).into(),
        false, false,
        keyed_menu_step(keys, selected, move |bp, f, ctx, change| {
            let ChoiceChange::Pick(index) = change else { return; };
            if let Some(&chosen) = strengths.get(index) {
                apply_native_keyboard_choice(bp, f, ctx, visit, &before, NativeKeyboardChoice::HapticStrength(chosen));
            }
        }),
    )
}

fn osk_overlay_location_row(
    prefs: &OskPreferences, lang: i18n::Lang, visit: osk_position_dropdown::KeyboardPrefsVisit,
) -> Row {
    let position = prefs.position_for(OskPositionSurface::GameOverlay);
    let modes = OskPositionMode::ALL;
    let selected = modes.iter().position(|mode| *mode == position);
    let keys = modes.into_iter().map(|mode| (visit.option_key(mode.display_name_en()), mode.display_name(lang).to_owned()));
    let before = prefs.clone();
    choice("osk-position-overlay",
        &i18n::steam_loc_or("#Settings_Keyboard_Location_Overlay", t!("Initial Location (Overlay)")),
        "",
        position.display_name(lang).into(), false, false,
        keyed_menu_step(keys, selected, move |bp, f, ctx, change| {
            let ChoiceChange::Pick(index) = change else { return; };
            if let Some(&mode) = modes.get(index) {
                apply_native_keyboard_choice(bp, f, ctx, visit, &before, NativeKeyboardChoice::OverlayPosition(mode));
            }
        }))
}

fn osk_layout_automatic_note(prefs:&OskPreferences,native:bool)->String {
    if native && prefs.current_layout.is_none() {
        t!("Automatic (language and input field)").into()
    } else { String::new() }
}

fn rail_value(prefs:&OskPreferences,kind:dropdowns::keyboard_rails::Kind)->u8 {
    use dropdowns::keyboard_rails::Kind::*;
    match kind {Scale=>prefs.scale_pct,Opacity=>prefs.opacity_pct,Sensitivity=>prefs.trackpad_sensitivity_pct}
}

fn set_rail_value(prefs:&mut OskPreferences,kind:dropdowns::keyboard_rails::Kind,value:u8) {
    use dropdowns::keyboard_rails::Kind::*;
    match kind {Scale=>prefs.set_scale_pct(value),Opacity=>prefs.set_opacity_pct(value),
        Sensitivity=>prefs.set_trackpad_sensitivity_pct(value)}
}

fn commit_keyboard_rail(
    prefs:&mut OskPreferences,before:&OskPreferences,kind:dropdowns::keyboard_rails::Kind,change:ChoiceChange,
    save:impl FnOnce(&OskPreferences,&OskPreferences)->std::io::Result<()>,
)->std::io::Result<bool> {
    if prefs!=before {return Ok(false);}
    let Some(value)=kind.target(rail_value(before,kind),change)else{return Ok(false);};
    let mut next=before.clone();
    set_rail_value(&mut next,kind,value);
    // Only a confirmed write publishes the new preference. A failed
    // readback neither changes the old live value nor claims success.
    save(before,&next)?;
    *prefs=next;
    Ok(true)
}

// The legacy rail still applies an edit in-session if an ordinary write
// fails. A conflict or unverified record is different: the old snapshot may
// have stale layouts, so keep it unchanged and ask the owner to reload it.
fn legacy_rail_requires_reload(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::InvalidData)
}

fn commit_legacy_keyboard_rail(
    prefs: &mut OskPreferences,
    kind: dropdowns::keyboard_rails::Kind,
    delta: i32,
    save: impl FnOnce(&OskPreferences, &OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    use dropdowns::keyboard_rails::Kind::*;
    let current = rail_value(prefs, kind);
    let value = match kind {
        Scale => step_osk_scale_pct(current, delta),
        Opacity => step_osk_opacity_pct(current, delta),
        Sensitivity => step_osk_trackpad_sensitivity_pct(current, delta),
    };
    if current == value { return Ok(false); }
    let mut next = prefs.clone();
    set_rail_value(&mut next, kind, value);
    let result = save(prefs, &next);
    if !result.as_ref().is_err_and(legacy_rail_requires_reload) {
        *prefs = next;
    }
    result.map(|()| true)
}

 #[allow(clippy::too_many_arguments)]
fn keyboard_rail_row(bp:&BigPicture,f:&Frame,ctx:&egui::Context,prefs:&OskPreferences,
    visit:osk_position_dropdown::KeyboardPrefsVisit,kind:dropdowns::keyboard_rails::Kind,label:&str,note:&str,
)->Row {
    let current=rail_value(prefs,kind);
    let fraction=kind.fraction(current);
    let native=bp.is_steam_skin() && !bp.in_game();
    if !native {
        // Preserve the old non-native setting and its established step policy.
        return slider_choice(kind.key(),label,note,format!("{current}%"),
            kind.target(current,ChoiceChange::Step(-1)).is_none(),kind.target(current,ChoiceChange::Step(1)).is_none(),
            fraction.unwrap_or(0.0),step_act(move |bp,f,ctx,delta|{
                match commit_legacy_keyboard_rail(
                    &mut bp.settings.osk_prefs, kind, delta, OskPreferences::save_keyboard_rail_confirmed,
                ) {
                    Ok(true) => publish_osk_prefs(ctx, &bp.settings.osk_prefs),
                    Ok(false) => {}
                    Err(error) if legacy_rail_requires_reload(&error) => {
                        bp.settings.osk_prefs_loaded = false;
                        f.actions.push(Action::Toast(t!("Keyboard setting save could not be confirmed.").into()));
                    }
                    Err(error) => {
                        report_osk_save(Err(error), |action| f.actions.push(action));
                        publish_osk_prefs(ctx, &bp.settings.osk_prefs);
                    }
                }
            }));
    }
    let before=prefs.clone();
    let scope=(f.app.state.steam_id,f.app.state.launch_epoch,current_wake_epoch());
    let owner = keyboard_read_owner(visit, f);
    let reviewed = keyboard_review_frame(ctx);
    let enabled=bp.settings.osk_prefs_loaded && quick_chat::surface_live(bp,ctx)
        && reviewed != Some(ctx.cumulative_frame_nr())
        && !f.app.demo && !f.app.exiting && ctx.viewport_id()==egui::ViewportId::ROOT && fraction.is_some();
    Row::Choice{
        key:kind.key().into(),label:label.into(),note:note.into(),
        value:fraction.map_or_else(||t!("Unavailable").to_owned(),|_|kind.value(current)),
        at_start:kind.target(current,ChoiceChange::Step(-1)).is_none(),
        at_end:kind.target(current,ChoiceChange::Step(1)).is_none(),
        slider_fraction:fraction,
        wide_slider:Some(WideSlider{kind:WideSliderKind::Keyboard(kind),steps:kind.steps().len(),enabled}),
        step:StepAct{menu:None,run:Box::new(move |bp,f,ctx,change|{
            if !enabled || !quick_chat::surface_live(bp,ctx) || ctx.will_discard()
                || ctx.current_pass_index()!=0 || ctx.viewport_id()!=egui::ViewportId::ROOT
                || f.app.demo || f.app.exiting
                || osk_position_dropdown::KeyboardPrefsVisit::for_root(bp,ctx)!=visit
                || (f.app.state.steam_id,f.app.state.launch_epoch,current_wake_epoch())!=scope
            {return;}
            if !bp.settings.osk_prefs_loaded || keyboard_review_frame(ctx) != reviewed { return; }
            match commit_keyboard_rail(&mut bp.settings.osk_prefs,&before,kind,change,OskPreferences::save_keyboard_rail_confirmed) {
                Ok(true)=>publish_osk_prefs(ctx,&bp.settings.osk_prefs),
                Ok(false)=>{},
                Err(error)=>{
                    if error.kind() == std::io::ErrorKind::WouldBlock {
                        request_keyboard_read(&mut bp.settings, ctx, owner);
                    }
                    f.actions.push(Action::Toast(t!("Keyboard setting save could not be confirmed.").into()));
                }
            }
        })},
    }
}

fn osk_layout_rows(
    prefs: &OskPreferences, lang: i18n::Lang, visit: osk_position_dropdown::KeyboardPrefsVisit,
    native: bool, recent: Option<osk_prefs::OskInputLanguage>,
) -> Vec<Row> {
    let before = prefs.clone();
    let marked = if native { prefs.settings_current_layout(lang, recent) } else { prefs.current_layout };
    let mut rows = vec![
        Row::Info {
            label: i18n::steam_loc_or("#Settings_Keyboard_ActiveKeyboards", t!("Active Keyboards")).into(),
            value: osk_layout_automatic_note(prefs,native),
        },
        Row::Button {
            key: dropdowns::keyboard_layout_picker::EDIT_KEY.into(),
            icon: icons::KEYBOARD,
            label: i18n::steam_loc_or("#Settings_Keyboard_SelectKeyboards", t!("Select Available Keyboards")).into(),
            danger: false, checked: false,
            act: act(move |bp,f,ctx| dropdowns::keyboard_layout_picker::open(bp,f,ctx,visit,&before)),
        },
    ];
    for &input in &prefs.enabled_languages {
        let selected = marked == Some(input);
        let before = prefs.clone();
        rows.push(Row::Button {
            key: visit.option_key(&format!("osk-current:{}", input.bcp47())),
            icon: icons::KEYBOARD, label: input.display_name(lang).to_owned(), danger: false, checked: selected,
            act: act(move |bp, f, ctx| apply_native_keyboard_choice(
                bp, f, ctx, visit, &before, NativeKeyboardChoice::Current(input))),
        });
    }
    rows
}

// The shop entry is a navigation edge, not a preference write or a URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemePointsKind { Keyboard, StartupMovie }

impl ThemePointsKind {
    fn section(self) -> usize {
        match self { Self::Keyboard => KEYBOARD, Self::StartupMovie => APPEARANCE }
    }

    fn key(self) -> &'static str {
        // Page memory restores this exact row after B. Do not hash the
        // page_focus_epoch or the changing inventory into the focus ID.
        match self { Self::Keyboard => "osk-points-shop", Self::StartupMovie => "startup-movie-points-shop" }
    }

    fn title(self) -> String {
        match self {
            Self::Keyboard => i18n::steam_loc_or("#Settings_Keyboard_PointsShop", "Find More Keyboard Themes"),
            Self::StartupMovie => i18n::steam_loc_or("#Settings_Customization_StartupVideo_PointsShop", "Find More Startup Movies"),
        }.into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThemePointsOrigin {
    kind: ThemePointsKind,
    owner: u64,
    login: u64,
    connection_floor: u64,
    visit: u64,
    entered_at: u64,
    painted_at: u64,
}

impl ThemePointsOrigin {
    fn capture(kind: ThemePointsKind, bp: &BigPicture, f: &Frame<'_>) -> Option<Self> {
        Self::capture_state(kind, bp, &f.app.state, f.app.demo, f.app.exiting, f.now)
    }

    fn capture_state(kind: ThemePointsKind, bp: &BigPicture, state: &client::State,
        demo: bool, exiting: bool, now: f64) -> Option<Self>
    {
        if bp.page() != Page::Settings || bp.settings.section != kind.section()
            || !bp.active || !bp.is_steam_skin() || bp.in_game()
            || demo || exiting || bp.page_focus_epoch == 0 || !now.is_finite()
        { return None; }
        let (owner, login, connection_floor) =
            crate::builtin::store::Store::native_theme_points_session(state)?;
        Some(Self { kind, owner, login, connection_floor,
            visit: bp.page_focus_epoch, entered_at: bp.page_since.to_bits(),
            painted_at: now.to_bits() })
    }

    fn current(self, bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
        Self::capture(self.kind, bp, f) == Some(self)
            && ctx.viewport_id() == egui::ViewportId::ROOT
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && listed_dropdown_root(bp) && !settings_dropdown_visible(bp)
            && !bp.settings.steam_theme_nav.is_open()
            && !bp.is_lock_screen_active() && !bp.launch_modal_owns_input()
            && !bp.guide_chord_sheet && bp.shortcut_picker.is_none()
            && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
            && super::super::handoff::focused(ctx)
            && (self.kind != ThemePointsKind::Keyboard || quick_chat::surface_live(bp, ctx))
    }
}

// Stable focus IDs let B return, but must not let a pointer contact or
// held old navigation edge acquire a replacement account's action.
#[derive(Clone, Copy)]
struct ThemePointsWitness {
    origin: ThemePointsOrigin,
    frame: u64,
    neutral: bool,
    armed: bool,
}

fn next_theme_points_witness(previous: Option<ThemePointsWitness>, origin: ThemePointsOrigin,
    frame: u64, neutral: bool) -> ThemePointsWitness
{
    let same = previous.filter(|old| {
        ThemePointsOrigin { painted_at: origin.painted_at, ..old.origin } == origin
            && (old.frame == frame || old.frame.checked_add(1) == Some(frame))
    });
    let armed = same.is_some_and(|old| old.armed
        || (old.frame.checked_add(1) == Some(frame) && old.neutral));
    let neutral = neutral && same.is_none_or(|old| old.frame != frame || old.neutral);
    ThemePointsWitness { origin, frame, neutral, armed }
}

fn theme_points_witness_id(kind: ThemePointsKind, ctx: &egui::Context) -> Id {
    Id::unique(("w52-theme-points-gesture", kind.key(), ctx.viewport_id()))
}

fn observe_theme_points_witness(kind: ThemePointsKind, origin: Option<ThemePointsOrigin>,
    bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context)
{
    let id = theme_points_witness_id(kind, ctx);
    let current = origin.filter(|o| o.current(bp,f,ctx));
    let frame = ctx.cumulative_frame_nr();
    let neutral = !ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
        || i.pointer.primary_released() || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space)
        || i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)
        || i.key_released(egui::Key::Enter) || i.key_released(egui::Key::Space))
        && !bp.focus.current.is_some_and(|row| bp.focus.controller_press_on(row));
    ctx.data_mut(|d| {
        if let Some(origin) = current {
            let next = next_theme_points_witness(d.get_temp(id), origin, frame, neutral);
            d.insert_temp(id, next);
        } else {
            d.remove::<ThemePointsWitness>(id);
        }
    });
}

fn consume_theme_points_witness(origin: ThemePointsOrigin, ctx: &egui::Context) -> bool {
    let id = theme_points_witness_id(origin.kind, ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if d.get_temp::<ThemePointsWitness>(id).is_some_and(|w|
            w.origin == origin && w.frame == frame && w.armed)
        {
            d.remove::<ThemePointsWitness>(id);
            true
        } else { false }
    })
}

fn theme_points_action(origin: ThemePointsOrigin) -> Act {
    act(move |bp, f, ctx| {
        if origin.current(bp, f, ctx) && consume_theme_points_witness(origin,ctx) {
            open_theme_points(origin, bp, ctx, f.now);
        }
    })
}

fn open_theme_points(origin: ThemePointsOrigin, bp: &mut BigPicture, ctx: &egui::Context, now: f64) -> bool {
    if bp.page() != Page::Settings || bp.settings.section != origin.kind.section()
        || bp.page_focus_epoch != origin.visit || bp.page_since.to_bits() != origin.entered_at
        || now.to_bits() != origin.painted_at
    { return false; }
    // The existing Settings body dispatcher has spent one real A/touch
    // activation. Record the actual opener before open_page remembers it.
    let row = Id::unique(("bp-set-row", origin.kind.section(), origin.kind.key()));
    bp.focus.current = Some(row);
    bp.settings.last_focus = Some(row);
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    let depth = bp.stack.len();
    let previous_visit = bp.page_focus_epoch;
    let destination = Page::Embedded("store".into(), Some("points".into()));
    // Keep the real Family View PIN gate and denial path; no pending
    // category is published until this precise page is actually opened.
    bp.open(destination.clone(), now);
    if bp.stack.len() == depth + 1 && bp.page() == destination
        && bp.page_focus_epoch != previous_visit
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store)
    {
        crate::builtin::store::Store::route_native_theme_points_entry(
            ctx, origin.owner, origin.login, origin.connection_floor, bp.page_focus_epoch,
            origin.kind == ThemePointsKind::StartupMovie);
        ctx.request_repaint();
        true
    } else { false }
}

// The two exclusive host rows use the existing measured right-button card.
// Do not add a shared Row variant or change any other Settings layout.
pub(super) fn theme_points_card_copy(section: usize, key: &str) -> Option<(String, String)> {
    let kind = [ThemePointsKind::Keyboard, ThemePointsKind::StartupMovie]
        .into_iter().find(|kind| kind.section() == section && kind.key() == key)?;
    let note = if kind == ThemePointsKind::Keyboard {
        i18n::steam_loc_or("#Settings_Keyboard_PointsShop_Desc",
            "Use your Steam Points to acquire more Keyboard Themes to customize your Steam experience.").into()
    } else { String::new() };
    let caption = i18n::steam_loc_or("#Settings_Customization_StartupVideo_PointsShop_Visit", "Visit the Points Shop").into();
    Some((note, caption))
}

fn append_theme_points_rows(out: &mut Vec<Row>, kind: ThemePointsKind, bp: &BigPicture,
    f: &Frame<'_>, ctx: &egui::Context)
{
    let origin = ThemePointsOrigin::capture(kind, bp, f);
    observe_theme_points_witness(kind, origin, bp, f, ctx);
    let title = kind.title();
    if let Some(origin) = origin {
        out.push(action_row(kind.key(), icons::STOREFRONT, &title, theme_points_action(origin)));
    } else {
        out.push(Row::Info { label: title, value: t!("This page needs a connection to Steam.").to_owned() });
    }
}

#[cfg(test)]
mod theme_points_tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    fn fixture(kind: ThemePointsKind) -> (BigPicture, client::State) {
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = kind.section();
        let mut state = client::State::default();
        state.apply(&client::Event::ConnectingScoped { attempt: 9 });
        assert_eq!(state.connection_attempt, Some(9));
        state.apply(&client::Event::LoggedIn { steam_id: 17, account: "synthetic".into() });
        assert_eq!(state.connection_attempt, None);
        state.apply(&client::Event::LaunchEpoch { owner: 17, epoch: 3 });
        state.apply(&client::Event::Link(client::Link::Online));
        assert_eq!(state.connection_attempt_floor, 9);
        assert_eq!(state.catalog_license_epoch, 3);
        (bp, state)
    }

    #[test]
    fn w52_theme_points_origin_is_current_account_connection_visit_and_frame() {
        use client::Event;
        for kind in [ThemePointsKind::Keyboard, ThemePointsKind::StartupMovie] {
            let (mut bp,mut state)=fixture(kind);
            let capture=|bp:&BigPicture,state:&client::State|ThemePointsOrigin::capture_state(kind,bp,state,false,false,2.0);
            let original=capture(&bp,&state).unwrap();
            assert_eq!((original.owner,original.login,original.connection_floor),(17,3,9));
            assert_ne!(ThemePointsOrigin::capture_state(kind,&bp,&state,false,false,3.0),Some(original));
            // A late old attempt cannot alter the currently established session.
            state.apply(&Event::ConnectingScoped { attempt: 9 });
            assert_eq!(capture(&bp,&state),Some(original));
            // Same-account LoggedIn clears the catalog epoch before LaunchEpoch;
            // a late old publication or Online alone cannot re-arm the old scope.
            state.apply(&Event::LoggedIn { steam_id:17,account:"synthetic".into() });
            assert_eq!(state.connection_attempt,None);
            assert_eq!(state.catalog_license_epoch,0);
            assert!(capture(&bp,&state).is_none());
            state.apply(&Event::LaunchEpoch { owner:17,epoch:3 });
            state.apply(&Event::Link(client::Link::Online));
            assert!(capture(&bp,&state).is_none());
            state.apply(&Event::LaunchEpoch { owner:17,epoch:4 });
            let fresh=capture(&bp,&state).unwrap();
            assert_ne!(fresh,original);
            assert_eq!((fresh.login,fresh.connection_floor),(4,9));
            state.apply(&Event::Link(client::Link::Offline));
            assert!(capture(&bp,&state).is_none());
            state.apply(&Event::Link(client::Link::Online));
            assert!(capture(&bp,&state).is_none());
            // A new pre-auth attempt is not a logged-in authorization.
            state.apply(&Event::ConnectingScoped { attempt:10 });
            assert_eq!(state.connection_attempt,Some(10));
            assert!(capture(&bp,&state).is_none());
            state.apply(&Event::LoggedIn { steam_id:18,account:"synthetic-other".into() });
            assert!(capture(&bp,&state).is_none());
            state.apply(&Event::LaunchEpoch { owner:17,epoch:6 });
            state.apply(&Event::Link(client::Link::Online));
            assert!(capture(&bp,&state).is_none());
            state.apply(&Event::LaunchEpoch { owner:18,epoch:7 });
            let switched=capture(&bp,&state).unwrap();
            assert_eq!((switched.owner,switched.login,switched.connection_floor),(18,7,10));
            assert_ne!(switched,original);
            assert!(ThemePointsOrigin::capture_state(kind,&bp,&state,true,false,2.0).is_none());
            assert!(ThemePointsOrigin::capture_state(kind,&bp,&state,false,true,2.0).is_none());
            bp.settings.section=if kind==ThemePointsKind::Keyboard{APPEARANCE}else{KEYBOARD};
            assert!(capture(&bp,&state).is_none());
        }
    }

    #[test]
    fn w52_theme_points_held_contact_requires_new_neutral_scope_and_consumes_once() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let (bp,state)=fixture(ThemePointsKind::Keyboard);
        let a=ThemePointsOrigin::capture_state(ThemePointsKind::Keyboard,&bp,&state,false,false,2.0).unwrap();
        let b=ThemePointsOrigin{connection_floor:10,..a};
        let first=next_theme_points_witness(None,a,1,true);
        assert!(!first.armed);
        let pressed=next_theme_points_witness(Some(first),a,2,false);
        assert!(pressed.armed);
        let stale=next_theme_points_witness(Some(pressed),b,3,false);
        assert!(!stale.armed,"old held/released pointer cannot arm a replacement connection");
        let neutral=next_theme_points_witness(Some(stale),b,4,true);
        assert!(!neutral.armed);
        let fresh=next_theme_points_witness(Some(neutral),b,5,false);
        assert!(fresh.armed);
        assert!(!next_theme_points_witness(Some(fresh),b,7,false).armed,"unpainted/covered gap retires");
        assert!(!next_theme_points_witness(Some(fresh),a,6,false).armed,"A-B-A never borrows the old grant");
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            let ctx=ui.ctx();let id=theme_points_witness_id(b.kind,ctx);
            let frame=ctx.cumulative_frame_nr();
            ctx.data_mut(|d|d.insert_temp(id,ThemePointsWitness{frame,..fresh}));
            assert!(!consume_theme_points_witness(a,ctx));
            assert!(consume_theme_points_witness(b,ctx));
            assert!(!consume_theme_points_witness(b,ctx));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_native_theme_open_and_back_preserve_origin_and_family_denial() {
        use crate::builtin::store::Store;
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        for kind in [ThemePointsKind::Keyboard,ThemePointsKind::StartupMovie] {
            let (mut bp,state)=fixture(kind);
            let origin=ThemePointsOrigin::capture_state(kind,&bp,&state,false,false,2.0).unwrap();
            let opener=Id::unique(("bp-set-row",kind.section(),kind.key()));
            let depth=bp.stack.len();
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                let ctx=ui.ctx();
                assert!(open_theme_points(origin,&mut bp,ctx,2.0));
                assert_eq!(bp.page(),Page::Embedded("store".into(),Some("points".into())));
                assert_eq!(bp.stack.len(),depth+1);
                assert_eq!(Store::native_points_visit(ctx),Some(bp.page_focus_epoch));
                assert!(!open_theme_points(origin,&mut bp,ctx,2.0));
                bp.back(3.0);
                assert_eq!(bp.page(),Page::Settings);
                assert_eq!(bp.focus.current,Some(opener));
                assert_eq!(bp.settings.section,kind.section());
                assert!(!open_theme_points(origin,&mut bp,ctx,2.0),"old visit cannot re-open");
            });
            textures.finish(&mut out);
            // Anonymous in-memory lock fixture, never written to disk.
            let code=family_pin::PinCode::from_digits("1357").unwrap();
            let record=family_pin::PinLockRecord::with_salt(&code,"abcdef0123456789",
                family_pin::LockScreenPolicy::default());
            bp.pin_controller=Some(family_pin::PinLockController::from_record(record));
            assert!(bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store));
            let origin=ThemePointsOrigin::capture_state(kind,&bp,&state,false,false,4.0).unwrap();
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                assert!(!open_theme_points(origin,&mut bp,ui.ctx(),4.0));
                assert!(bp.pin_modal_open());
                assert_eq!(bp.page(),Page::Settings);
                assert_eq!(bp.stack.len(),depth);
                assert!(!Store::native_points_present(ui.ctx()),"no destination ticket on PIN denial");
            });
            textures.finish(&mut out);
        }
    }
}

fn trigger_clicks_unavailable_reason(
    bp: &BigPicture,
    f: &Frame<'_>,
    ctx: &egui::Context,
) -> Option<&'static str> {
    if f.app.demo {
        Some(t!("Unavailable in demo mode."))
    } else if f.app.exiting {
        Some(t!("Unavailable while exiting."))
    } else if !bp.is_steam_skin() || bp.in_game() {
        Some(t!("Available only in Big Picture Keyboard settings."))
    } else if !bp.settings.osk_prefs_loaded
        || ctx.viewport_id() != egui::ViewportId::ROOT
        || !quick_chat::surface_live(bp, ctx)
    {
        Some(t!("Unavailable while Keyboard settings are inactive or covered."))
    } else {
        None
    }
}

fn apply_trigger_clicks_with(
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    ctx: &egui::Context,
    visit: osk_position_dropdown::KeyboardPrefsVisit,
    before: &OskPreferences,
    expected: bool,
    save: impl FnOnce(&OskPreferences) -> std::io::Result<()>,
) -> bool {
    if trigger_clicks_unavailable_reason(bp, f, ctx).is_some()
        || ctx.will_discard()
        || ctx.current_pass_index() != 0
        || osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx) != visit
        || bp.settings.osk_prefs.clone().sanitized() != *before
    {
        return false;
    }
    match commit_trigger_clicks(&mut bp.settings.osk_prefs, expected, save) {
        Ok(true) => {
            publish_osk_prefs(ctx, &bp.settings.osk_prefs);
            true
        }
        Ok(false) => false,
        Err(_) => {
            f.actions.push(Action::Toast(t!("Keyboard setting save could not be confirmed.").into()));
            false
        }
    }
}

fn osk_trigger_clicks_row(
    bp: &BigPicture,
    f: &Frame<'_>,
    ctx: &egui::Context,
    prefs: &OskPreferences,
    visit: osk_position_dropdown::KeyboardPrefsVisit,
) -> Row {
    let expected = prefs.trigger_clicks;
    let disabled = trigger_clicks_unavailable_reason(bp, f, ctx);
    let before = prefs.clone();
    let note = disabled.unwrap_or(t!(
        "Use Left and Right Triggers to select highlighted keys under left and right cursors."
    ));
    let action = if disabled.is_none() {
        act(move |bp, f, ctx| {
            apply_trigger_clicks_with(
                bp,
                f,
                ctx,
                visit,
                &before,
                expected,
                save_trigger_clicks_confirmed,
            );
        })
    } else {
        // A disabled painted row has no edit, even if its callback is retained.
        act(|_, _, _| {})
    };
    toggle_enabled(
        "osk-trigger-clicks",
        t!("Enable Trigger Click"),
        note,
        expected,
        disabled.is_none(),
        action,
    )
}

// A refused CAS is not a pending write. Remember only its owner and a bounded
// read request, never the attempted delta. A fresh visit has its usual load.
#[derive(Clone, Copy)]
struct KeyboardConflictRead { owner: Id, rejected_frame: u64, attempted: bool }

fn keyboard_conflict_key() -> Id {
    Id::unique("osk-conflict-read")
}

pub(super) fn keyboard_read_owner(visit: osk_position_dropdown::KeyboardPrefsVisit, f: &Frame) -> Id {
    Id::unique((visit, f.app.state.steam_id, f.app.state.launch_epoch, current_wake_epoch()))
}

pub(super) fn keyboard_review_frame(ctx: &egui::Context) -> Option<u64> {
    let key = keyboard_conflict_key().with("reviewed");
    ctx.data(|d| d.get_temp(key))
}

pub(super) fn request_keyboard_read(settings: &mut SettingsState, ctx: &egui::Context, owner: Id) {
    settings.osk_prefs_loaded = false; // retain both old values, but revoke their write authority
    let key = keyboard_conflict_key();
    let rejected_frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(key, KeyboardConflictRead { owner, rejected_frame, attempted: false }));
    ctx.request_repaint();
}

// Some(false) deliberately does not fall through to the ordinary initial
// loader. A denied/damaged/busy re-read must neither spin nor enable a save.
pub(super) fn recover_keyboard_read(
    settings: &mut SettingsState, ctx: &egui::Context, owner: Id, live: bool,
    load: impl FnOnce() -> std::io::Result<OskPreferences>,
) -> Option<bool> {
    let key = keyboard_conflict_key();
    let mut request = ctx.data(|d| d.get_temp::<KeyboardConflictRead>(key))?;
    // A secondary viewport cannot consume or clear ROOT’s outstanding request.
    if ctx.viewport_id() != egui::ViewportId::ROOT { return Some(false); }
    if request.owner != owner {
        ctx.data_mut(|d| d.remove::<KeyboardConflictRead>(key));
        return None;
    }
    let frame = ctx.cumulative_frame_nr();
    if request.attempted || !live || ctx.current_pass_index() != 0 || ctx.will_discard()
        || frame <= request.rejected_frame
    { return Some(false); }
    request.attempted = true;
    ctx.data_mut(|d| d.insert_temp(key, request));
    let Ok(prefs) = load() else { return Some(false); };
    settings.osk_prefs = prefs;
    settings.osk_prefs_loaded = true;
    ctx.data_mut(|d| {
        d.remove::<KeyboardConflictRead>(key);
        d.insert_temp(key.with("reviewed"), frame);
    });
    publish_osk_prefs(ctx, &settings.osk_prefs);
    ctx.request_repaint(); // this pass shows the read; only a later action can save
    Some(true)
}

#[cfg(test)]
#[test]
fn m44z_keyboard_conflict_is_a_read_request_not_a_write_retry() {
    use dropdowns::keyboard_rails::Kind::Scale;
    use std::io::ErrorKind;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("osk.json");
    let old = OskPreferences::default();
    let mut raw = serde_json::to_value(&old).unwrap();
    raw["future_keyboard"] = serde_json::json!({"version": 4});
    std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    let ctx = egui::Context::default();
    ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
    let mut settings = SettingsState::default();
    settings.osk_prefs = OskPreferences::load_for_settings_at(&path).unwrap();
    settings.osk_prefs_loaded = true;
    publish_osk_prefs(&ctx, &settings.osk_prefs);
    let mut newer = old.clone();
    newer.set_scale_pct(110);
    OskPreferences::save_keyboard_rail_confirmed_at(&path, &old, &newer).unwrap();
    let other_writer = std::fs::read(&path).unwrap();
    let owner = Id::unique("synthetic-visit");
    let mut reads = 0;
    let mut attempts = 0;
    let paint = |op: &mut dyn FnMut(&egui::Context)| {
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| op(ui.ctx()));
        crate::test_textures::finish_frame(&ctx, &mut out);
    };
    paint(&mut |ctx| {
        let err = commit_keyboard_rail(&mut settings.osk_prefs, &old, Scale, ChoiceChange::Step(1), |a,b| {
            attempts += 1;
            OskPreferences::save_keyboard_rail_confirmed_at(&path, a, b)
        }).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
        request_keyboard_read(&mut settings, ctx, owner);
        assert_eq!(recover_keyboard_read(&mut settings, ctx, owner, true, || panic!("same frame")), Some(false));
        assert_eq!(settings.osk_prefs, old);
        assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(old.clone()));
    });
    assert_eq!(std::fs::read(&path).unwrap(), other_writer);
    paint(&mut |ctx| {
        assert_eq!(recover_keyboard_read(&mut settings, ctx, owner, false, || panic!("covered")), Some(false));
        assert_eq!(recover_keyboard_read(&mut settings, ctx, owner, true, || {
            reads += 1;
            OskPreferences::load_for_settings_at(&path)
        }), Some(true));
        assert_eq!(settings.osk_prefs, newer);
        assert_eq!(keyboard_review_frame(ctx), Some(ctx.cumulative_frame_nr()));
        assert_eq!(recover_keyboard_read(&mut settings, ctx, owner, true, || panic!("second read")), None);
    });
    assert_eq!(std::fs::read(&path).unwrap(), other_writer);
    assert_eq!((reads, attempts), (1, 1));
    paint(&mut |ctx| {
        assert_ne!(keyboard_review_frame(ctx), Some(ctx.cumulative_frame_nr()));
        assert!(commit_keyboard_rail(&mut settings.osk_prefs, &newer, Scale, ChoiceChange::Step(1), |a,b| {
            attempts += 1;
            OskPreferences::save_keyboard_rail_confirmed_at(&path, a, b)
        }).unwrap());
    });
    assert_eq!((reads, attempts), (1, 2));
    let final_record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(final_record["scale_pct"], 115);
    assert_eq!(final_record["future_keyboard"], raw["future_keyboard"]);
}

fn ensure_keyboard_prefs(
    settings: &mut SettingsState, ctx: &egui::Context,
    visit: osk_position_dropdown::KeyboardPrefsVisit, now: f64,
    load: impl FnOnce() -> std::io::Result<OskPreferences>,
) -> bool {
    if settings.osk_prefs_loaded { return true; }
    type FailedRead = (osk_position_dropdown::KeyboardPrefsVisit, f64);
    let key = Id::unique("osk-settings-failed-read");
    if ctx.data(|d| d.get_temp::<FailedRead>(key))
        .is_some_and(|(previous, at)| previous == visit && (0.0..1.0).contains(&(now - at)))
    { return false; }
    let Ok(prefs) = load() else {
        // Don't reread a damaged file every paint pass. A new visit retries
        // immediately; the current visit may recover when the file is repaired.
        ctx.data_mut(|d| d.insert_temp(key, (visit, now)));
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
        return false;
    };
    ctx.data_mut(|d| d.remove::<FailedRead>(key));
    settings.osk_prefs = prefs;
    settings.osk_prefs_loaded = true;
    publish_osk_prefs(ctx, &settings.osk_prefs);
    true
}

pub(super) fn keyboard_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let visit = osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx);
    let owner = keyboard_read_owner(visit, f);
    let live = (quick_chat::surface_live(bp, ctx) || dropdowns::keyboard_layout_picker::owns_conflict_read(bp, f, ctx))
        && !f.app.demo && !f.app.exiting;
    let ready = recover_keyboard_read(&mut bp.settings, ctx, owner, live, OskPreferences::load_for_settings)
        .unwrap_or_else(|| ensure_keyboard_prefs(&mut bp.settings, ctx, visit, f.now, OskPreferences::load_for_settings));
    if !ready {
        // Keep unrelated destinations available, but never render actionable
        // preferences from the runtime's unverified default. Retry on refresh.
        let mut rows = vec![Row::Info { label: t!("Keyboard").into(), value: t!("Unavailable").into() }];
        if bp.is_steam_skin() && !bp.in_game() {
            append_theme_points_rows(&mut rows, ThemePointsKind::Keyboard, bp, f, ctx);
        }
        quick_chat::append_rows(bp, ctx, &mut rows);
        return rows;
    }
    let lang = i18n::language();
    let prefs = bp.settings.osk_prefs.clone().sanitized();
    visit.publish(ctx);

    let native = bp.is_steam_skin() && !bp.in_game();
    let mut out = vec![osk_theme_row(&prefs, lang, visit)];
    if native {
        append_theme_points_rows(&mut out, ThemePointsKind::Keyboard, bp, f, ctx);
    }
    out.extend([
        osk_haptic_strength_row(&prefs, visit),
        osk_position_row_for_visit(&prefs, lang, Some(osk_position_dropdown::PositionPrefsVisit::for_root(bp, ctx))),
        osk_overlay_location_row(&prefs, lang, visit),
    ]);
    // Scale/opacity are Aurora extensions. Keep their original callbacks and
    // semantic IDs, but do not interleave them with the native keyboard groups.
    let mut appearance = vec![
        keyboard_rail_row(bp,f,ctx,&prefs,visit,dropdowns::keyboard_rails::Kind::Scale,
            t!("Keyboard scale"),t!("Resize the on-screen keyboard (75%–125%).")),
        keyboard_rail_row(bp,f,ctx,&prefs,visit,dropdowns::keyboard_rails::Kind::Opacity,
            t!("Keyboard opacity"),t!("Adjust on-screen keyboard translucency (60%–100%).")),
    ];
    if !native { out.append(&mut appearance); }
    let recent = bp.osk.recent_settings_layout(&prefs, lang);
    out.extend(osk_layout_rows(&prefs, lang, visit, native, recent));
    // Native order: active keyboards, then trackpad input, then quick chat,
    // followed by Aurora's Odin scale/opacity enhancements.
    out.push(Row::Info { label: t!("Trackpad Input").into(), value: String::new() });
    out.push(osk_trigger_clicks_row(bp, f, ctx, &prefs, visit));
    let sensitivity_label=if native {
        i18n::steam_loc_or("#Settings_Keyboard_TrackpadingTyping_InputScale",t!("Dual-trackpad sensitivity"))
    }else{t!("Dual-trackpad sensitivity").to_owned()};
    out.push(keyboard_rail_row(bp,f,ctx,&prefs,visit,dropdowns::keyboard_rails::Kind::Sensitivity,
        &sensitivity_label,t!("Pointer speed when typing with dual trackpads or thumbsticks (50%–200%).")));
    quick_chat::append_rows(bp, ctx, &mut out);
    if native {
        // Follow the complete official groups (including Quick Chat when
        // hosted), then expose our appearance controls under a distinct heading.
        out.push(Row::Info { label: t!("Appearance").into(), value: String::new() });
        out.append(&mut appearance);
    }
    if let Some(message) = ctx.data(|d| d.get_temp::<String>(Id::unique(OSK_WARNING_KEY))) {
        out.insert(0, Row::Info { label: message, value: String::new() });
    }
    out
}

#[test]
fn m43q_legacy_rail_stale_layout_requires_reload_but_io_failure_still_applies_in_session() {
    use dropdowns::keyboard_rails::Kind::Scale;
    use std::io::ErrorKind;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-keyboard.json");
    std::fs::write(&path, r#"{"scale_pct":100,"current_layout":"EnUsQwerty"}"#).unwrap();
    let mut displayed = OskPreferences::load_for_settings_at(&path).unwrap();
    let before = displayed.clone();
    let external = r#"{"scale_pct":100,"enabled_languages":["RuRu","FrFrAzerty","FutureEntry"],"current_layout":"RuRu","future":1}"#;
    std::fs::write(&path, external).unwrap();
    let mut save = |old: &OskPreferences, new: &OskPreferences|
        OskPreferences::save_keyboard_rail_confirmed_at(&path, old, new);
    let denied = commit_legacy_keyboard_rail(&mut displayed, Scale, 1, &mut save).unwrap_err();
    assert_eq!(denied.kind(), ErrorKind::WouldBlock);
    assert!(legacy_rail_requires_reload(&denied));
    assert_eq!(displayed, before);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), external);

    displayed = OskPreferences::load_for_settings_at(&path).unwrap();
    assert!(commit_legacy_keyboard_rail(&mut displayed, Scale, 1, &mut save).unwrap());
    let mut expected: serde_json::Value = serde_json::from_str(external).unwrap();
    expected["scale_pct"] = serde_json::json!(105);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&saved).unwrap(), expected);
    assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), displayed);
    let denied = commit_legacy_keyboard_rail(&mut displayed, Scale, 1, |_, _| Err(ErrorKind::PermissionDenied.into()))
        .unwrap_err();
    assert!(!legacy_rail_requires_reload(&denied));
    assert_eq!(displayed.scale_pct, 110);
    assert_eq!(displayed.current_layout, Some(OskInputLanguage::RuRu));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
}

#[cfg(test)]
#[test]
fn m43q_native_haptics_stale_layout_is_not_published_and_fresh_choice_preserves_disk_pair() {
    use std::io::ErrorKind;
    let ctx = egui::Context::default();
    let mut settings = SettingsState::default();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native-keyboard.json");
    std::fs::write(&path, r#"{"current_layout":"EnUsQwerty"}"#).unwrap();
    let before = OskPreferences::load_for_settings_at(&path).unwrap();
    settings.osk_prefs_loaded = true;
    settings.osk_prefs = before.clone();
    publish_osk_prefs(&ctx, &before);
    let external = r#"{"enabled_languages":["RuRu","FrFrAzerty","FutureEntry"],"current_layout":"EnUsQwerty","future":1}"#;
    std::fs::write(&path, external).unwrap();
    let choice = NativeKeyboardChoice::HapticStrength(HapticUiStrength::Low);
    let denied = publish_native_keyboard_choice(&mut settings, &ctx, &before, choice,
        |next| OskPreferences::save_haptic_strength_confirmed_at(&path, &before, next)).unwrap_err();
    assert_eq!(denied.kind(), ErrorKind::WouldBlock);
    assert!(!settings.osk_prefs_loaded);
    assert_eq!(settings.osk_prefs, before);
    assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(before));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), external);

    let reread = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(reread.current_layout, Some(OskInputLanguage::RuRu));
    settings.osk_prefs_loaded = true;
    settings.osk_prefs = reread.clone();
    publish_native_keyboard_choice(&mut settings, &ctx, &reread, choice,
        |next| OskPreferences::save_haptic_strength_confirmed_at(&path, &reread, next)).unwrap();
    assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),
        Some(settings.osk_prefs.clone()));
    assert_eq!(OskPreferences::load_from_path(&path), settings.osk_prefs);
    let mut expected: serde_json::Value = serde_json::from_str(external).unwrap();
    expected["key_haptic_strength"] = serde_json::json!("low");
    expected["key_hover_haptics"] = serde_json::json!(true);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(), expected);
}

#[cfg(test)]
#[test]
fn w52_keyboard_rails_commit_only_one_confirmed_field_and_explain_automatic_layout() {
    use dropdowns::keyboard_rails::Kind::*;
    let before=OskPreferences{scale_pct:100,opacity_pct:92,trackpad_sensitivity_pct:75,..Default::default()};
    let mut prefs=before.clone();
    let expected=OskPreferences{opacity_pct:95,..before.clone()};
    assert!(commit_keyboard_rail(&mut prefs,&before,Opacity,ChoiceChange::Step(1),
        |_,_|Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
    assert_eq!(prefs,before);
    assert!(commit_keyboard_rail(&mut prefs,&before,Opacity,ChoiceChange::Step(1),
        |old,next|{assert_eq!(old,&before);assert_eq!(next,&expected);Ok(())}).unwrap());
    assert_eq!(prefs,expected);
    assert!(!commit_keyboard_rail(&mut prefs,&before,Scale,ChoiceChange::Pick(10),
        |_,_|panic!("stale draft may not write")).unwrap());
    let after=prefs.clone();
    assert!(!commit_keyboard_rail(&mut prefs,&after,Sensitivity,ChoiceChange::Pick(1),
        |_,_|panic!("same actual value may not write")).unwrap());
    assert!(!commit_keyboard_rail(&mut prefs,&after,Scale,ChoiceChange::Step(2),
        |_,_|panic!("Select may not wrap a native rail")).unwrap());
    assert!(commit_keyboard_rail(&mut prefs,&after,Sensitivity,ChoiceChange::Pick(0),
        |_,next|{assert_eq!(next.trackpad_sensitivity_pct,50);assert_eq!(next.opacity_pct,95);Ok(())}).unwrap());
    let mut automatic=OskPreferences::default();automatic.current_layout=None;
    assert_eq!(osk_layout_automatic_note(&automatic,true),t!("Automatic (language and input field)"));
    assert!(osk_layout_automatic_note(&automatic,false).is_empty());
    let unchanged=automatic.clone();
    assert!(automatic.current_layout.is_none());
    assert_eq!(automatic,unchanged,"explanation never selects or saves a layout");
    automatic.current_layout=automatic.enabled_languages.first().copied();
    assert!(automatic.current_layout.is_some());
    assert!(osk_layout_automatic_note(&automatic,true).is_empty());
}

#[test]
fn w53_m29d_keyboard_location_rows_single_line_and_haptic_key_preserved() {
    let ctx = egui::Context::default();
    let mut bp = BigPicture::default();
    bp.active = true;
    bp.skin.set_skin(ActiveSkin::SteamGameMode);
    bp.open_settings_at(KEYBOARD, 1.0);
    let visit = osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx);
    let prefs = OskPreferences {
        enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
        current_layout: None,
        ..Default::default()
    };
    let lang = i18n::language();
    let Row::Choice { key: haptic_key, note: haptic_note, .. } = osk_haptic_strength_row(&prefs, visit) else {
        panic!("haptic row must remain a choice");
    };
    assert_eq!(haptic_key, "osk-haptic-strength");
    assert!(haptic_note.is_empty());
    let Row::Choice { key: desktop_key, note: desktop_note, .. } = osk_position_row(&prefs, lang) else {
        panic!("desktop location row must remain a choice");
    };
    assert_eq!(desktop_key, osk_position_dropdown::ROW_KEY);
    assert!(desktop_note.is_empty(), "desktop initial location must stay single-line");
    let Row::Choice { key: overlay_key, note: overlay_note, .. } = osk_overlay_location_row(&prefs, lang, visit) else {
        panic!("overlay location row must remain a choice");
    };
    assert_eq!(overlay_key, "osk-position-overlay");
    assert!(overlay_note.is_empty(), "overlay initial location must stay single-line");
    let layouts = osk_layout_rows(&prefs, lang, visit, true, None);
    assert!(matches!(&layouts[0], Row::Info { value, .. } if value == t!("Automatic (language and input field)")));
    assert!(matches!(&layouts[1], Row::Button { key, .. } if key == dropdowns::keyboard_layout_picker::EDIT_KEY));
    assert_eq!(layouts.len(), 4);
}

#[cfg(test)]
mod notif_persist_tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn keyboard_haptic_choice_publishes_only_the_confirmed_level() {
        let mut prefs = OskPreferences::default();
        let before = prefs.clone();
        let high = NativeKeyboardChoice::HapticStrength(HapticUiStrength::High);
        let off = NativeKeyboardChoice::HapticStrength(HapticUiStrength::Off);
        assert!(commit_native_keyboard_choice(&mut prefs, &before, high, |_| {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }).is_err());
        assert_eq!(prefs, before);
        assert!(commit_native_keyboard_choice(&mut prefs, &before, high, |next| {
            assert_eq!(next.haptic_strength(), HapticUiStrength::High);
            assert_eq!(next.scale_pct, before.scale_pct);
            assert_eq!(next.enabled_languages, before.enabled_languages);
            Ok(())
        }).unwrap());
        assert!(!commit_native_keyboard_choice(&mut prefs, &before, off, |_| {
            panic!("stale keyboard row must not write")
        }).unwrap());
        assert_eq!(prefs.haptic_strength(), HapticUiStrength::High);
    }

    #[test]
    fn trigger_clicks_readback_requires_explicit_field_and_same_other_preferences() {
        let expected = OskPreferences::default();
        let raw = expected.to_json().unwrap();
        assert!(confirms_trigger_readback(&raw, &expected));
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value.as_object_mut().unwrap().remove("trigger_clicks");
        assert!(!confirms_trigger_readback(&value.to_string(), &expected));
        let mut wrong = expected.clone();
        wrong.trigger_clicks = !expected.trigger_clicks;
        assert!(!confirms_trigger_readback(&wrong.to_json().unwrap(), &expected));
        let mut other = expected.clone();
        other.key_hover_haptics = !expected.key_hover_haptics;
        assert!(!confirms_trigger_readback(&other.to_json().unwrap(), &expected));
        assert!(!confirms_trigger_readback("{bad", &expected));
    }

    #[test]
    fn trigger_clicks_commit_only_after_real_save_ack_and_reject_stale_row() {
        let mut prefs = OskPreferences::default();
        let before = prefs.clone();
        let original = prefs.trigger_clicks;
        assert!(commit_trigger_clicks(&mut prefs, original, |_| Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
        assert_eq!(prefs, before);
        let mut calls=0;
        assert!(commit_trigger_clicks(&mut prefs, original, |next| {
            calls+=1;
            let mut want=before.clone();
            want.trigger_clicks=!original;
            want.sanitize();
            assert_eq!(*next,want);
            Ok(())
        }).unwrap());
        assert_eq!(calls,1);
        assert_eq!(prefs.trigger_clicks,!original);
        assert!(!commit_trigger_clicks(&mut prefs,original,|_|panic!("stale row must not save")).unwrap());
    }



    #[test]
    fn w52_room_controls_project_two_stable_columns_and_the_same_narrow_actions() {
        use crate::bigpicture::{focus::Dir, steam_ui::settings_paint::notification_matrix_geometry};
        use EventCategory::{ChatMessage, ChatRoomMessage};
        let mut policy = notif_rules::NotificationPolicy::default();
        assert!(policy.toggle_cell(ChatMessage, Channel::Popup));
        assert!(policy.toggle_cell(ChatRoomMessage, Channel::Sound));
        let original = policy.clone();
        let room_ids = NOTIFICATION_PAIR_KEYS[10];
        let dm_ids = NOTIFICATION_PAIR_KEYS[9];
        let paint_id = |key| egui::Id::unique(("bp-set-row", super::super::NOTIFICATIONS, key));

        for scale in [1.0, 1.25, 1.42, 1.5] {
            let rect = |width| egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 80.0 * scale));
            let wide = notification_matrix_geometry(rect(900.0), scale).unwrap();
            assert!(wide.label.right() <= wide.cells[0].left());
            assert!(wide.cells[0].right() <= wide.cells[1].left());
            let (rows, paired) = notification_matrix_layout(local_notification_event_rows(&policy), true);
            assert!(paired);
            let cells: Vec<_> = rows.iter().filter_map(|row| match row {
                NotificationLayoutRow::Pair { popup, sound, .. } if [dm_ids[0], room_ids[0]].contains(&popup.key.as_str()) =>
                    Some(((popup.key.as_str(), popup.on), (sound.key.as_str(), sound.on))),
                _ => None,
            }).collect();
            assert_eq!(cells, [((dm_ids[0], false), (dm_ids[1], true)),
                ((room_ids[0], true), (room_ids[1], true))]);
            let rendered = [paint_id(dm_ids[0]), paint_id(dm_ids[1]), paint_id(room_ids[0]), paint_id(room_ids[1])];
            use super::super::notification_matrix_neighbour as next;
            assert_eq!(next(rendered[0], Dir::Down, &rendered), Some(rendered[2]));
            assert_eq!(next(rendered[2], Dir::Right, &rendered), Some(rendered[3]));
            assert_eq!(next(rendered[3], Dir::Up, &rendered), Some(rendered[1]));
            assert!(next(rendered[0], Dir::Down, &rendered[..2]).is_none());
            let narrow = notification_matrix_geometry(rect(90.0), scale).is_some();
            assert!(!narrow);
            let (rows, paired) = notification_matrix_layout(local_notification_event_rows(&policy), narrow);
            assert!(!paired);
            for key in room_ids {
                assert!(rows.iter().any(|row| matches!(row,
                    NotificationLayoutRow::Ordinary(Row::Toggle { key: actual, on: true, enabled: true, .. })
                    if actual == key)));
            }
        }
        assert_eq!(policy, original);
        policy.play_popup_sounds = false;
        let (rows, _) = notification_matrix_layout(local_notification_event_rows(&policy), true);
        assert!(rows.iter().any(|row| matches!(row, NotificationLayoutRow::Pair { popup, sound, .. }
            if popup.key == room_ids[0] && popup.on && popup.enabled
                && sound.key == room_ids[1] && sound.on && !sound.enabled)));
    }

    #[test]
    fn w52_room_preview_uses_real_shared_gates_without_borrowing_dm_values() {
        use EventCategory::{ChatMessage, ChatRoomMessage};
        let mut policy = notif_rules::NotificationPolicy::default();
        let flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };
        assert_eq!(notification_preview_channels(&policy, ChatRoomMessage, flags, false), (true, false));
        assert!(policy.toggle_cell(ChatMessage, Channel::Popup));
        assert!(policy.toggle_cell(ChatRoomMessage, Channel::Sound));
        assert_eq!(notification_preview_channels(&policy, ChatMessage, flags, false), (false, true));
        assert_eq!(notification_preview_channels(&policy, ChatRoomMessage, flags, false), (true, true));
        assert_eq!(notification_preview_channels(&policy, ChatRoomMessage,
            AppFlags { toast_notifications: false, ..flags }, false), (true, false));
        assert_eq!(notification_preview_channels(&policy, ChatRoomMessage,
            AppFlags { do_not_disturb: true, ..flags }, false), (false, false));
        assert!(policy.toggle_cell(ChatRoomMessage, Channel::WhilePlaying));
        assert_eq!(notification_preview_channels(&policy, ChatRoomMessage, flags, true), (false, false));
        assert_eq!(notification_preview_channels(&policy, ChatMessage, flags, true), (false, true));
    }

    #[test]
    fn w46_notification_matrix_moves_every_real_cell_once_without_rewriting_policy() {
        fn cells(rows: &[Row]) -> std::collections::BTreeMap<String, (bool, bool, String)> {
            rows.iter().filter_map(|row| match row {
                Row::Toggle {key, on, enabled, note, ..} => Some((key.clone(), (*on,*enabled,note.clone()))),
                _ => None,
            }).collect()
        }
        for muted in [false,true] {
            let mut policy = notif_rules::NotificationPolicy::default();
            policy.play_popup_sounds = !muted;
            assert!(policy.toggle_cell(EventCategory::FriendOnline, Channel::Popup));
            let original = local_notification_event_rows(&policy);
            let expected = cells(&original);
            assert_eq!(expected.len(), NOTIFICATION_PAIR_KEYS.len() * 3);
            let (projected, paired) = notification_matrix_layout(original,true);
            assert!(paired);
            let mut found = std::collections::BTreeMap::new();
            let mut pairs = Vec::new();
            let mut conditions = Vec::new();
            let mut headings = Vec::new();
            for row in projected {
                match row {
                    NotificationLayoutRow::Heading {label,columns} => headings.push((label,columns)),
                    NotificationLayoutRow::Pair { popup, sound, .. } => {
                        pairs.push([popup.key.clone(),sound.key.clone()]);
                        for cell in [popup,sound] {
                            assert!(found.insert(cell.key,(cell.on,cell.enabled,cell.note)).is_none());
                        }
                    }
                    NotificationLayoutRow::Ordinary(Row::Toggle { key,on,enabled,note,.. }) => {
                        conditions.push(key.clone());
                        assert!(found.insert(key,(on,enabled,note)).is_none());
                    }
                    _ => panic!("no synthetic rows"),
                }
            }
            assert_eq!(found,expected);
            assert_eq!(headings.iter().map(|x| x.1).collect::<Vec<_>>(),[true,true,false]);
            for (event,keys) in NOTIFICATION_PAIR_KEYS.iter().enumerate() {
                assert_eq!(pairs[event],[keys[0].to_owned(),keys[1].to_owned()]);
                assert_eq!(conditions[event],keys[2]);
            }
            let (fallback, paired) = notification_matrix_layout(local_notification_event_rows(&policy),false);
            assert!(!paired);
            let old = fallback.into_iter().map(|row| match row {
                NotificationLayoutRow::Ordinary(row) => row,
                _ => panic!("narrow layout keeps original rows"),
            }).collect::<Vec<_>>();
            assert_eq!(cells(&old),expected);
        }

        let mut incomplete = local_notification_event_rows(&notif_rules::NotificationPolicy::default());
        incomplete.remove(2); // missing sound must not mint an independent checkbox
        let expected = cells(&incomplete);
        let (fallback, paired) = notification_matrix_layout(incomplete,true);
        assert!(!paired);
        let original = fallback.into_iter().map(|row| match row {
            NotificationLayoutRow::Ordinary(row) => row,
            _ => panic!("unproven cell"),
        }).collect::<Vec<_>>();
        assert_eq!(cells(&original),expected);
    }

    #[test]
    fn w50_controller_notification_cells_are_independent_and_project_actual_state() {
        let mut policy = notif_rules::NotificationPolicy::default();
        policy.play_popup_sounds = true;
        // Give the three categories different actual saved values. None of
        // the nine row keys may silently alias another controller event.
        assert!(policy.toggle_cell(EventCategory::ControllerConnected, Channel::Popup));
        assert!(policy.toggle_cell(EventCategory::ControllerDisconnected, Channel::Sound));
        assert!(policy.toggle_cell(EventCategory::ControllerLowBattery, Channel::WhilePlaying));
        let rows = local_notification_event_rows(&policy);
        for (category, keys) in [
            (EventCategory::ControllerConnected, NOTIFICATION_PAIR_KEYS[1]),
            (EventCategory::ControllerDisconnected, NOTIFICATION_PAIR_KEYS[2]),
            (EventCategory::ControllerLowBattery, NOTIFICATION_PAIR_KEYS[3]),
        ] {
            for (key, channel) in keys.into_iter().zip([Channel::Popup, Channel::Sound, Channel::WhilePlaying]) {
                let expected = policy.cell_value(category, channel).unwrap();
                let matches: Vec<_> = rows.iter().filter(|r| matches!(r, Row::Toggle {key: actual, ..} if actual == key)).collect();
                assert_eq!(matches.len(),1);
                assert!(matches!(matches[0], Row::Toggle {on,enabled:true,..} if *on == expected));
            }
        }
        let (layout, paired) = notification_matrix_layout(rows,true);
        assert!(paired);
        let pair_keys: Vec<_> = layout.iter().filter_map(|row| match row {
            NotificationLayoutRow::Pair {popup,sound,..} => Some((popup.key.as_str(),sound.key.as_str())),
            _ => None,
        }).collect();
        assert_eq!(pair_keys.len(),NOTIFICATION_PAIR_KEYS.len());
        for (i, keys) in NOTIFICATION_PAIR_KEYS.iter().enumerate() {
            assert_eq!(pair_keys[i],(keys[0],keys[1]));
        }
        let locked = local_notification_event_rows_observed(&policy,None,false,DownloadPlayingPopupReason::PolicyApplies,false);
        for keys in &NOTIFICATION_PAIR_KEYS[1..4] {
            for key in keys {
                assert!(locked.iter().any(|row| matches!(row, Row::Toggle {key: actual,enabled:false,..} if actual == *key)));
            }
        }
    }

    #[test]
    fn w52_controller_connection_matrix_keeps_both_bits_and_stable_focus() {
        let mut policy = notif_rules::NotificationPolicy::default();
        policy.play_popup_sounds = true;
        assert!(policy.toggle_cell(EventCategory::ControllerConnected, Channel::Popup));
        let original = policy.clone();
        let project = |readable| local_notification_event_rows_observed(&policy, None, readable,
            DownloadPlayingPopupReason::PolicyApplies, true);
        let (layout, paired) = notification_matrix_layout(project(true), true);
        assert!(paired);
        assert_eq!(layout.iter().filter(|r| matches!(r, NotificationLayoutRow::Pair { .. })).count(),
            NOTIFICATION_PAIR_KEYS.len() - 1);
        let (popup, sound) = layout.iter().find_map(|row| match row {
            NotificationLayoutRow::Pair { popup, sound, .. } if popup.key == NOTIFICATION_PAIR_KEYS[1][0] =>
                Some((popup, sound)),
            _ => None,
        }).unwrap();
        assert!(popup.mixed && popup.enabled);
        assert!(popup.label.contains(t!("Controller connected")));
        assert!(popup.label.contains(t!("Controller disconnected")));
        assert!(popup.label.contains(t!("On")) && popup.label.contains(t!("Off")));
        assert_eq!(sound.key, NOTIFICATION_PAIR_KEYS[1][1]);
        assert!(!sound.mixed && !sound.on);
        assert_eq!(policy, original);
        // Reuse the production width cutoff rather than assuming the
        // grouped switch can shrink to fit an arbitrarily narrow pane.
        use crate::bigpicture::steam_ui::settings_paint::notification_matrix_geometry;
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let rect = |width| egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 80.0 * scale));
            let wide = notification_matrix_geometry(rect(900.0), scale).unwrap();
            assert!(wide.label.right() <= wide.cells[0].left());
            assert!(wide.cells[0].right() <= wide.cells[1].left());
            let can_pair = notification_matrix_geometry(rect(90.0), scale).is_some();
            assert!(!can_pair);
            let (fallback, paired) = notification_matrix_layout(project(true), can_pair);
            assert!(!paired);
            assert!(fallback.iter().any(|row| matches!(row,
                NotificationLayoutRow::Ordinary(Row::Button { key, icon, checked: false, label, .. })
                if key == NOTIFICATION_PAIR_KEYS[1][0] && *icon == icons::BELL
                    && label.contains(t!("Controller connected")) && label.contains(t!("Controller disconnected")))));
        }
        let (locked, _) = notification_matrix_layout(project(false), true);
        assert!(locked.iter().any(|row| matches!(row, NotificationLayoutRow::Pair { popup, .. }
            if popup.key == NOTIFICATION_PAIR_KEYS[1][0] && popup.mixed && !popup.enabled)));
    }

    #[test]
    fn w45_shared_notification_row_never_reverses_a_newer_live_readback() {
        use SharedNoticeFlag::*;
        let controls = [Quiet, ChatPopup, ChatPrivacy, SteamPopup];
        let values = |f: &AppFlags| [f.do_not_disturb, f.toast_messages,
            f.hide_chat_previews, f.toast_notifications];
        for (index, field) in controls.into_iter().enumerate() {
            let mut flags = AppFlags { overlay_enabled: true, ..Default::default() };
            assert!(field.apply(&mut flags, false, false));
            let mut expected = [false; 4];
            expected[index] = true;
            assert_eq!(values(&flags), expected);
            // The same old row or a competing QAM toggle already applied its
            // intended value. Neither duplicate edge may undo that readback.
            assert!(!field.apply(&mut flags, false, false));
            assert_eq!(values(&flags), expected);
            assert!(flags.overlay_enabled);
            assert!(field.apply(&mut flags, true, false)); // fresh On row
            assert_eq!(values(&flags), [false; 4]);

            // An old On row arriving after an independent surface switched Off
            // is also retired; no opposite write is allowed.
            assert!(!field.apply(&mut flags, true, false));
            assert_eq!(values(&flags), [false; 4]);
        }
        let mut flags = AppFlags { hide_chat_previews: true, ..Default::default() };
        assert!(!ChatPrivacy.apply(&mut flags, true, true)); // policy acquired after painting
        assert!(flags.hide_chat_previews);
        assert!(Quiet.apply(&mut flags, false, true)); // independent guard still editable
        assert!(flags.do_not_disturb && flags.hide_chat_previews);
        assert!(ChatPrivacy.apply(&mut flags, true, false));
        assert!(!flags.hide_chat_previews);
    }

    #[test]
    fn w45_shared_privacy_switch_projects_effective_saved_or_protected_readback() {
        for requested in [false, true] {
            for read in [NotifRead::Saved, NotifRead::Corrupt, NotifRead::Unreadable] {
                let Row::Toggle { key, on, enabled, note, .. } =
                    shared_chat_privacy_row(requested, true, read) else { panic!("real privacy control"); };
                assert_eq!(key, "notif-hide-chat");
                assert!(on && !enabled);
                assert_eq!(note, read.message().unwrap_or(t!("The saved notification policy also hides previews.")));
            }
            let Row::Toggle { key, on, enabled, .. } =
                shared_chat_privacy_row(requested, false, NotifRead::Saved) else { panic!("real privacy control"); };
            assert_eq!(key, "notif-hide-chat");
            assert_eq!(on, requested);
            assert!(enabled);
        }
    }

    #[test]
    fn local_matrix_rows_keep_stable_ids_and_sound_is_independent_of_popup() {
        let mut policy = notif_rules::NotificationPolicy::default();
        let cells = |rows: &[Row]| rows.iter().filter_map(|row| {
            if let Row::Toggle { key, on, enabled, .. } = row {
                Some((key.clone(), *on, *enabled))
            } else { None }
        }).collect::<Vec<_>>();
        let normal = cells(&local_notification_event_rows(&policy));
        assert_eq!(normal.len(), NOTIFICATION_PAIR_KEYS.len() * 3);
        for (key, expected) in [
            ("notif-friend-online", true), ("notif-friend-online-sound", false),
            ("notif-friend-online-ingame", true), ("notif-friend-ingame", true),
            ("notif-friend-ingame-sound", false), ("notif-friend-ingame-while-playing", true),
        ] {
            assert!(normal.iter().any(|(actual, on, enabled)| actual == key && *on == expected && *enabled));
        }
        assert!(normal.iter().all(|(_, _, enabled)| *enabled));
        let keys = normal.iter().map(|(key, _, _)| key.clone()).collect::<Vec<_>>();
        // The source-level matrix redirects among the preceding four groups.
        // Its final Down edge falls back to ordinary navigation into friends.
        let chat_bottom = keys.iter().position(|key| key == "notif-chat-message-ingame").unwrap();
        assert_eq!(keys[chat_bottom + 1], "notif-friend-online");
        let mut unique = keys.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), keys.len());

        policy.play_popup_sounds = false;
        let muted = local_notification_event_rows(&policy);
        let read_sound = |rows: &[Row]| {
            rows.iter().find_map(|row| match row {
                Row::Toggle { key, note, on, enabled, .. } if key == "notif-downloads-sound" =>
                    Some((note.clone(), *on, *enabled)),
                _ => None,
            }).unwrap()
        };
        let (master_reason, stored_sound, enabled) = read_sound(&muted);
        assert!(!enabled && stored_sound);
        policy.play_popup_sounds = true;
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::Popup));
        let (popup_reason, stored_sound, enabled) = read_sound(&local_notification_event_rows(&policy));
        assert!(enabled && stored_sound);
        assert_ne!(master_reason, popup_reason);
        // A DND transition does not remap any saved cell or its navigation ID.
        policy.set_popup_schedule(PopupSchedule::Never);
        assert_eq!(cells(&local_notification_event_rows(&policy)).into_iter()
            .map(|(key, _, _)| key).collect::<Vec<_>>(), keys);
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::Popup));
        assert!(read_sound(&local_notification_event_rows(&policy)).2);
    }

    #[test]
    fn w52_notification_preview_keeps_category_identity_and_shows_confirmed_local_rules_only() {
        let ctx = egui::Context::default();
        let state = Id::new(("notif-preview-category", ctx.viewport_id()));
        let mut policy = notif_rules::NotificationPolicy::default();
        let category = EventCategory::DownloadComplete;
        assert!(policy.toggle_cell(category, Channel::Popup));
        policy.set_popup_schedule(PopupSchedule::OutsideGames);
        let flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };
        assert_eq!(notification_rule_preview(Some(&policy), category, flags, false), t!("Sound only"));
        assert_eq!(notification_rule_preview(Some(&policy), category, flags, true), t!("Off"));
        policy.play_popup_sounds = false;
        assert_eq!(notification_rule_preview(Some(&policy), category, flags, false), t!("Off"));

        let chat = NOTIFICATION_PREVIEW_EVENTS.iter()
            .position(|entry| entry.0 == EventCategory::ChatMessage).unwrap();
        ctx.data_mut(|data| data.insert_temp(state, chat));
        let before = policy.clone();
        let hidden = AppFlags { hide_chat_previews: true, ..flags };
        let mut rows = notification_preview_rows(&ctx, Some(&policy), hidden, preview_playback(true));
        assert!(matches!(&rows[0], Row::Choice { key, step, .. }
            if key == "notif-preview-category" && step.menu.as_ref().is_some_and(|menu|
                menu.selected == Some(chat) && menu.entries[chat].0 == "chat")));
        assert!(matches!(&rows[3], Row::Info { value, .. } if value == t!("Hidden")));
        // Route the real parent selector, then cancel with the same close
        // path used by B/Escape. The reviewed row and selection are retained.
        let Row::Choice { key, label, value, step, .. } = rows.remove(0) else {
            panic!("category preview must be a choice");
        };
        let origin = Id::unique(("bp-set-row", NOTIFICATIONS, key.as_str()));
        let mut picker = ListedDropdown::default();
        picker.route_row(&ctx, ListedChoiceOrigin {
            section: NOTIFICATIONS, row: origin, title: label, value,
            options: step.menu.clone().expect("verified category menu"),
        }, step, true);
        assert!(picker.is_open());
        assert_eq!(picker.close(&ctx), Some((NOTIFICATIONS, origin)));
        assert_eq!(notification_preview_selection(&ctx).1, chat);
        let unavailable = notification_preview_rows(&ctx, None, hidden, preview_playback(true));
        assert!(matches!(&unavailable[0], Row::Choice { key, at_start: true, at_end: true, step, .. }
            if key == "notif-preview-category" && step.menu.is_none()));
        assert!(unavailable[1..].iter().all(|row|
            matches!(row, Row::Info { value, .. } if value == t!("Unavailable"))));
        // Losing a receipt disables the picker, not its origin or viewed
        // category. A new receipt restores that exact selected event.
        let recovered = notification_preview_rows(&ctx, Some(&policy), flags, preview_playback(true));
        assert!(matches!(&recovered[0], Row::Choice { step, .. } if step.menu.as_ref()
            .is_some_and(|menu| menu.selected == Some(chat) && menu.entries[chat].0 == "chat")));
        assert!(matches!(&recovered[3], Row::Info { value, .. } if value == t!("Visible")));
        assert_eq!(policy, before);
    }

    #[test]
    fn w52_notification_policy_rechecks_on_return_but_not_during_a_continuous_paint() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let path = std::path::PathBuf::from("fixture-policy.json");
        let frame = |textures: &mut FrameTextures, visit, owner, login_epoch, online,
                     source: Option<&std::path::Path>| {
            let mut fresh = None;
            let scope = NotifUiScope {
                owner, login_epoch, logged_in: owner != 0, online, visit,
                entered_at: 0, in_game: false,
            };
            let mut output = ctx.run_ui(Default::default(), |ui| {
                ui.label("Notification settings fixture");
                if let Some(source) = source {
                    let result = observe_notif_visit(ui.ctx(), source.to_owned(), scope);
                    if fresh.is_none() {
                        fresh = Some(result);
                    } else {
                        assert!(!result, "an extra paint pass is not another visit");
                    }
                }
            });
            textures.with_frame(&mut output, |_, output| {
                assert!(!output.shapes.is_empty());
            });
            fresh
        };
        assert_eq!(frame(&mut textures, 7, 10, 4, true, Some(&path)), Some(true));
        assert_eq!(frame(&mut textures, 7, 10, 4, true, Some(&path)), Some(false));
        assert_eq!(frame(&mut textures, 7, 10, 4, true, None), None); // another section; same parent page
        assert_eq!(frame(&mut textures, 7, 10, 4, true, Some(&path)), Some(true));
        assert_eq!(frame(&mut textures, 8, 10, 4, true, Some(&path)), Some(true)); // B out and back
        assert_eq!(frame(&mut textures, 8, 10, 4, true, Some(&path)), Some(false));
        assert_eq!(frame(&mut textures, 8, 20, 4, true, Some(&path)), Some(true)); // same file, replacement owner
        assert_eq!(frame(&mut textures, 8, 20, 4, false, Some(&path)), Some(true)); // disconnect
        assert_eq!(frame(&mut textures, 8, 20, 4, true, Some(&path)), Some(true)); // same login reconnect
        assert_eq!(frame(&mut textures, 8, 20, 5, true, Some(&path)), Some(true)); // same owner, new login
        assert_eq!(frame(&mut textures, 8, 20, 5, true, Some(std::path::Path::new("other-fixture.json"))), Some(true));
    }

    #[test]
    fn m35o_notification_preview_resets_only_on_real_entry_multiframe() {
        let flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };
        let policy = notif_rules::NotificationPolicy::default();
        let before = policy.clone();
        let screenshot = NOTIFICATION_PREVIEW_EVENTS.iter()
            .position(|entry| entry.0 == EventCategory::ScreenshotSaved).unwrap();
        let default = NOTIFICATION_PREVIEW_EVENTS[0].0;
        assert_eq!(default, EventCategory::AchievementUnlocked);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || for (width, ppp) in [(500.0, 1.42), (260.0, 1.5)] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = FrameTextures::default();
                let mut picker = ListedDropdown::default();
                let path = std::path::PathBuf::from("synthetic-no-file-access.json");
                let scope = NotifUiScope { owner: 7, login_epoch: 2, logged_in: true, online: true,
                    visit: 9, entered_at: 1, in_game: false };
                let mut frame = |scope: NotifUiScope, on_page: bool, readable: bool,
                    pick: Option<usize>, open: bool, cancel: bool| {
                    let mut observed = None;
                    let mut view = None;
                    let mut input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 480.0))),
                        ..Default::default()
                    };
                    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                    let mut output = ctx.run_ui(input, |ui| {
                        if !on_page {
                            ui.label("Other settings");
                            return;
                        }
                        // Exact entry hook used by notification_rows, before
                        // building the production preview/playing rows.
                        let fresh = observe_notif_visit(ui.ctx(), path.clone(), scope);
                        observed = Some(fresh);
                        let retired = (fresh || !readable) && retire_notif_picker(&mut picker, ui.ctx());
                        if let Some(next) = pick {
                            let (state, selected) = notification_preview_selection(ui.ctx());
                            apply_notification_preview_selection(ui.ctx(), state, selected, ChoiceChange::Pick(next));
                        }
                        let mut rows = notification_preview_rows(ui.ctx(), readable.then_some(&policy), flags, preview_playback(true));
                        if let Row::Choice { key, label, value, step, .. } = rows.remove(0) {
                            let selected = step.menu.as_ref().and_then(|menu| menu.selected);
                            let selected_event = notification_playing_category(ui.ctx());
                            let keys = notification_playing_choices(selected_event.1);
                            // Same production policy-target function rejects
                            // an obsolete screenshot action after re-entry.
                            let old_target = notification_playing_target(EventCategory::ScreenshotSaved,
                                selected_event.0, false, ChoiceChange::Pick(1)).is_some();
                            ui.label(label.as_str());
                            ui.label(value.as_str());
                            if open && let Some(options) = step.menu.clone() {
                                let origin = Id::unique(("bp-set-row", NOTIFICATIONS, key.as_str()));
                                picker.route_row(ui.ctx(), ListedChoiceOrigin {
                                    section: NOTIFICATIONS, row: origin, title: label, value: value.clone(), options,
                                }, step, true);
                            }
                            if cancel { let _ = picker.close(ui.ctx()); }
                            let action_locked = matches!(notification_playing_override_row(ui.ctx(), None),
                                Row::Choice { step, at_start: true, at_end: true, .. } if step.menu.is_none());
                            view = Some((value, selected, keys[1].0.clone(), old_target, retired, picker.is_open(), action_locked));
                        }
                        for row in rows {
                            if let Row::Info { label, value } = row { ui.label(label); ui.label(value); }
                        }
                    });
                    textures.finish(&mut output);
                    if let Some((value, ..)) = &view {
                        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == value.as_str())),
                            "the production preview value must actually be painted");
                    }
                    (observed, view)
                };
                let check = |r: (Option<bool>, Option<(String, Option<usize>, String, bool, bool, bool, bool)>),
                    fresh: bool, index: usize, readable: bool, retired: bool, opened: bool| {
                    assert_eq!(r.0, Some(fresh));
                    let (value, selected, key, old_target, did_retire, is_open, action_locked) = r.1.expect("preview row");
                    let expected = NOTIFICATION_PREVIEW_EVENTS[index];
                    assert_eq!(value, (expected.2)());
                    assert_eq!(selected, readable.then_some(index));
                    assert_eq!(key, format!("{}:on", expected.1));
                    assert_eq!(old_target, index == screenshot);
                    assert_eq!((did_retire, is_open, action_locked), (retired, opened, true));
                };
                // First entry, choose a non-default non-chat preview, same
                // visit scroll/repaint, then real picker cancel and recovery.
                check(frame(scope, true, true, None, false, false), true, 0, true, false, false);
                check(frame(scope, true, true, Some(screenshot), false, false), false, screenshot, true, false, false);
                check(frame(scope, true, true, None, false, false), false, screenshot, true, false, false);
                check(frame(scope, true, true, None, true, true), false, screenshot, true, false, false);
                check(frame(scope, true, false, None, false, false), false, screenshot, false, false, false);
                check(frame(scope, true, true, None, false, false), false, screenshot, true, false, false);
                // Eligibility changed, but the visit did not. Policy receipt
                // still forces refresh; the pure viewed selection survives.
                check(frame(NotifUiScope { online: false, ..scope }, true, false, None, false, false),
                    true, screenshot, false, false, false);
                check(frame(scope, true, true, None, false, false), true, screenshot, true, false, false);
                // Leave a real picker open, paint another settings section,
                // re-enter same viewport. Old input cannot reopen picker.
                check(frame(scope, true, true, None, true, false), false, screenshot, true, false, true);
                assert_eq!(frame(scope, false, true, None, false, false).0, None);
                check(frame(scope, true, true, None, true, false), true, 0, true, true, false);
                check(frame(scope, true, true, Some(screenshot), false, false), false, screenshot, true, false, false);
                // B out of Settings/reopen can have consecutive paint frames,
                // so page/entry epoch must independently reset the category.
                let reopened = NotifUiScope { visit: 10, entered_at: 2, ..scope };
                check(frame(reopened, true, true, None, false, false), true, 0, true, false, false);
                check(frame(reopened, true, true, Some(screenshot), false, false), false, screenshot, true, false, false);
                let replacement = NotifUiScope { owner: 8, login_epoch: 3, ..reopened };
                check(frame(replacement, true, false, None, false, false), true, 0, false, false, false);
                check(frame(replacement, true, true, None, false, false), false, 0, true, false, false);
                assert_eq!(policy, before);
            });
        }
    }

    #[test]
    fn w52_notification_policy_retires_only_its_picker_and_cannot_reopen_same_frame() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut picker = ListedDropdown::default();
        let origin = |section| ListedChoiceOrigin {
            section, row: Id::new(("synthetic-notification-option", section)),
            title: "Fixture".into(), value: "First".into(),
            options: ChoiceOptions {
                denied: None,
                entries: vec![("one".into(), "First".into()), ("two".into(), "Second".into())],
                selected: Some(0),
            },
        };
        let step = || menu_step(["First", "Second"], Some(0), |_, _, _, _| {
            panic!("retiring a picker must never apply its choice");
        });
        let mut output = ctx.run_ui(Default::default(), |ui| {
            ui.label("Notification fixture");
            picker.route_row(ui.ctx(), origin(NOTIFICATIONS), step(), true);
            assert!(picker.is_open() && picker.fresh.is_some());
            assert!(retire_notif_picker(&mut picker, ui.ctx()));
            assert!(picker.fresh.is_none() && picker.closed_this_frame(ui.ctx()));
            picker.route_row(ui.ctx(), origin(NOTIFICATIONS), step(), true);
            assert!(!picker.is_open(), "old A/touch must not reopen this frame");
        });
        textures.with_frame(&mut output, |_, output| {
            assert!(!output.shapes.is_empty());
        });
        let mut output = ctx.run_ui(Default::default(), |ui| {
            ui.label("Unrelated fixture");
            picker.route_row(ui.ctx(), origin(DISPLAY), step(), true);
            assert!(picker.is_open());
            assert!(!retire_notif_picker(&mut picker, ui.ctx()));
            assert!(picker.is_open() && picker.fresh.is_some());
        });
        textures.with_frame(&mut output, |_, output| {
            assert!(!output.shapes.is_empty());
        });
    }


    #[test]
    fn m54l_every_local_while_playing_row_describes_both_independent_routes() {
        use EventCategory::*;
        let normal = AppFlags { toast_notifications:true,toast_messages:true,..Default::default() };
        let mut policy=notif_rules::NotificationPolicy::default();
        for cat in [FriendOnline,FriendInGame,ControllerConnected,ControllerDisconnected,ChatRoomMessage] {
            assert!(policy.toggle_cell(cat,Channel::Sound));
        }
        let categories=[AchievementUnlocked,ControllerConnected,ControllerDisconnected,ControllerLowBattery,
            DownloadComplete,ScreenshotSaved,RecordingSaved,FriendInGame,FriendOnline,ChatMessage,ChatRoomMessage];
        let expected=t!("Allow the selected pop-up and sound during games.");
        for master in [true,false] {
            policy.play_popup_sounds=master;
            let before=policy.clone();
            for combine in [false,true] {
              for paired in [false,true] {
                let rows=local_notification_event_rows_observed(&policy,None,true,DownloadPlayingPopupReason::PolicyApplies,combine);
                let (rows,actual_paired)=notification_matrix_layout(rows,paired);
                assert_eq!(actual_paired,paired);
                for (i,cat) in categories.into_iter().enumerate() {
                    if combine && i==2 { continue; }
                    let (label,on,enabled,note)=rows.iter().find_map(|row|match row {
                        NotificationLayoutRow::Ordinary(Row::Toggle{key,label,on,enabled,note,..})
                            if key==NOTIFICATION_PAIR_KEYS[i][2] => Some((label,*on,*enabled,note)),
                        _=>None,
                    }).unwrap();
                    assert!(on&&enabled,"while-playing edit remains independent of master audio mute");
                    assert!(note.contains(expected),"{}: {} (master={master}, combined={combine})",label,note);
                    if cat==ChatMessage {
                        assert_eq!(label,&format!("{} · {}",t!("New chat messages"),t!("While playing")));
                    }
                    // Actual route: two independently stored values, both
                    // observe the while-playing bit, even with popup Off.
                    let mut off=policy.clone();
                    assert!(off.toggle_cell(cat,Channel::WhilePlaying));
                    assert_eq!(notification_preview_channels(&off,cat,normal,true),(false,false));
                    assert_eq!(off.rule_for(cat).show_toast,before.rule_for(cat).show_toast);
                    assert_eq!(off.rule_for(cat).play_sound,before.rule_for(cat).play_sound);
                    assert!(off.toggle_cell(cat,Channel::WhilePlaying));
                    assert_eq!(off,before);
                }
              }
            }
            assert_eq!(policy,before);
        }
    }

    #[test]
    fn w52_save_while_playing_rows_explain_both_channels_and_preview_the_actual_intersection() {
        use EventCategory::{RecordingSaved, ScreenshotSaved};
        let mut policy = notif_rules::NotificationPolicy::default();
        policy.play_popup_sounds = true;
        let rows = local_notification_event_rows_observed(&policy, None, true,
            DownloadPlayingPopupReason::PolicyApplies, true);
        let (layout, paired) = notification_matrix_layout(rows, true);
        assert!(paired);
        for (index, category) in [(5, ScreenshotSaved), (6, RecordingSaved)] {
            let key = NOTIFICATION_PAIR_KEYS[index][2];
            let expected_label = format!("{} · {}", event_matrix_title(index), t!("While playing"));
            assert!(layout.iter().any(|r| matches!(r,
                NotificationLayoutRow::Ordinary(Row::Toggle {key: actual, label, note, on:true, enabled:true, ..})
                if actual == key && label == &expected_label
                    && note == t!("Allow the selected pop-up and sound during games."))));
            assert_eq!(save_while_playing_note(category),
                t!("Allow the selected pop-up and sound during games."));
            assert!(notification_provider::matrix_position(key).is_none(),
                "local media setting must not be interpreted as an account delivery target");
        }

        // Exercise independent per-event bits on both saved categories. The
        // visual DND exception is distinct from the real shared audio gates;
        // simulator preview computes eligibility, never performs an effect.
        for bits in 0u8..64 {
            let mut policy = notif_rules::NotificationPolicy::default();
            policy.play_popup_sounds = true;
            for (index, category) in [ScreenshotSaved, RecordingSaved].into_iter().enumerate() {
                for (offset, channel) in [Channel::Popup, Channel::Sound, Channel::WhilePlaying].into_iter().enumerate() {
                    let on = bits & (1 << (3 * index + offset)) != 0;
                    if !on { assert!(policy.toggle_cell(category, channel)); }
                    assert_eq!(policy.cell_value(category, channel), Some(on));
                }
            }
            for master_sound in [false, true] {
                policy.play_popup_sounds = master_sound;
                for (local_quiet, auto_quiet) in [(false, false), (true, false), (false, true)] {
                    policy.do_not_disturb = local_quiet;
                    policy.auto_dnd_in_game = auto_quiet;
                    for shared_quiet in [false, true] {
                        for steam in [false, true] {
                            let flags = AppFlags { do_not_disturb: shared_quiet,
                                toast_notifications: steam, ..Default::default() };
                            for in_game in [false, true] {
                                for (index, category) in [ScreenshotSaved, RecordingSaved].into_iter().enumerate() {
                                    let show = bits & (1 << (3 * index)) != 0;
                                    let sound = bits & (1 << (3 * index + 1)) != 0;
                                    let playing = bits & (1 << (3 * index + 2)) != 0;
                                    let allowed = !in_game || playing;
                                    let quiet = shared_quiet || local_quiet || (in_game && auto_quiet);
                                    assert_eq!(policy.allows_category(category, in_game), show && allowed);
                                    assert_eq!(notification_preview_channels(&policy, category, flags, in_game),
                                        (show && allowed, sound && allowed && master_sound && !quiet
                                            && (category == ScreenshotSaved || steam)));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_recording_saved_controls_preview_and_readback_stay_separate_from_screenshots() {
        use EventCategory::{RecordingSaved, ScreenshotSaved};
        let flags = AppFlags { toast_notifications: true, ..Default::default() };
        let ctx = egui::Context::default();
        let index = NOTIFICATION_PREVIEW_EVENTS.iter().position(|&(event, key, _)|
            event == RecordingSaved && key == "recording").unwrap();
        let state = notification_preview_selection(&ctx).0;
        ctx.data_mut(|data| data.insert_temp(state, index));
        for bits in 0..8 {
            let mut policy = notif_rules::NotificationPolicy::default();
            let expected = [bits & 1 != 0, bits & 2 != 0, bits & 4 != 0];
            for (channel, on) in [Channel::Popup, Channel::Sound, Channel::WhilePlaying].into_iter().zip(expected) {
                if !on { assert!(policy.toggle_cell(RecordingSaved, channel)); }
                assert_eq!(policy.cell_value(ScreenshotSaved, channel), Some(true));
            }
            let [popup, sound, playing] = expected;
            for readable in [true, false] {
                let rows = local_notification_event_rows_observed(&policy, None, readable,
                    DownloadPlayingPopupReason::PolicyApplies, true);
                for (id, expected) in NOTIFICATION_PAIR_KEYS[6].into_iter().zip(expected) {
                    assert!(rows.iter().any(|r|matches!(r, Row::Toggle {key, on, enabled, ..}
                        if key == id && *on == expected && *enabled == readable)));
                }
            }
            assert_eq!(notification_preview_channels(&policy, RecordingSaved, flags, false), (popup, sound));
            assert_eq!(notification_preview_channels(&policy, RecordingSaved, flags, true),
                (popup && playing, sound && playing));
            for quiet in [AppFlags { do_not_disturb: true, ..flags }, AppFlags { toast_notifications: false, ..flags }] {
                assert_eq!(notification_preview_channels(&policy, RecordingSaved, quiet, false), (popup, false));
            }
            let rows = notification_preview_rows(&ctx, Some(&policy), flags, preview_playback(true));
            assert!(matches!(&rows[0], Row::Choice { step, .. } if step.menu.as_ref()
                .is_some_and(|m| m.selected == Some(index) && m.entries[index].0 == "recording")));
            assert!(matches!(&rows[2], Row::Info { value, .. }
                if value == notification_rule_preview(Some(&policy), RecordingSaved, flags, true)));
        }
        assert!(notification_playing_target(RecordingSaved, ScreenshotSaved, true, ChoiceChange::Pick(0)).is_none());
        assert!(matches!(notification_playing_target(RecordingSaved, RecordingSaved, true, ChoiceChange::Pick(0)),
            Some(notif_rules::PolicyEdit::Cell(RecordingSaved, Channel::WhilePlaying, false))));
        let mut current = notif_rules::NotificationPolicy::default();
        let prior = NOTIF_FILE_STATE.get();
        let mut confirmed = current.clone();
        assert!(confirmed.toggle_cell(RecordingSaved, Channel::Sound));
        assert!(finish_notif_change(&mut current, Ok(confirmed.clone())).is_none());
        assert!(matches!(finish_notif_change(&mut current, Err(notif_rules::PolicyWriteError::Conflict)),
            Some(Action::Toast(_))));
        assert_eq!(current, confirmed);
        assert_eq!(current.cell_value(RecordingSaved, Channel::Sound), Some(false));
        assert_eq!(current.cell_value(ScreenshotSaved, Channel::Sound), Some(true));
        assert_eq!(NOTIF_FILE_STATE.get().1, Some(notif_rules::PolicyWriteError::Conflict));
        NOTIF_FILE_STATE.set(prior);
    }

    #[test]
    fn w52_per_title_preview_distinguishes_event_scope_from_playing_state() {
        use EventCategory::{ChatMessage, FriendInGame, RecordingSaved};

        let mut policy: notif_rules::NotificationPolicy = serde_json::from_value(serde_json::json!({
            "app_rules": {
                "7:12": {
                    "FriendInGame": {"show_toast": false, "play_sound": true},
                    "RecordingSaved": {"show_in_game": true}
                }
            }
        })).unwrap();
        let title = AppNotificationKey::new(7, 12);
        let other_title = AppNotificationKey::new(7, 13);
        let other_owner = AppNotificationKey::new(8, 12);
        let flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };

        assert_eq!(notification_preview_channels_for(&policy, FriendInGame, flags, true, title),
            (false, true));
        for scope in [None, other_title, other_owner] {
            assert_eq!(notification_preview_channels_for(&policy, FriendInGame, flags, true, scope),
                (true, false));
        }
        assert!(policy.toggle_cell(RecordingSaved, Channel::WhilePlaying));
        assert_eq!(notification_preview_channels_for(&policy, RecordingSaved, flags, true, title),
            (false, false));
        assert_eq!(notification_preview_channels_for(&policy, RecordingSaved, flags, false, title),
            (true, true));

        // An inbox copy is not this preview: its popup is also controlled by
        // Steam notifications, while direct chat can still show silently.
        let steam_muted = AppFlags { toast_notifications: false, ..flags };
        for scope in [title, other_title, None] {
            assert_eq!(notification_preview_channels_for(&policy, ChatMessage, steam_muted, true, scope),
                (true, false));
        }
    }

    #[test]
    fn w53_chat_download_preview_reads_live_navigation_sound_preference_each_frame() {
        use EventCategory::*;

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };
                    let mut frame = |policy: &notif_rules::NotificationPolicy, category, flags, playback,
                                     outside: &str, playing: &str, nav_note: bool| {
                        let mut input = egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 320.0))),
                            ..Default::default()
                        };
                        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                        let mut output = ctx.run_ui(input, |ui| {
                            let (id, _) = notification_preview_selection(ui.ctx());
                            let index = NOTIFICATION_PREVIEW_EVENTS.iter().position(|entry| entry.0 == category).unwrap();
                            ui.ctx().data_mut(|data| data.insert_temp(id, index));
                            let rows = notification_preview_rows(ui.ctx(), Some(policy), flags, playback);
                            for (row, expected_label, expected_value) in [
                                (&rows[1], t!("Outside games"), outside),
                                (&rows[2], t!("While playing"), playing),
                            ] {
                                assert!(matches!(row, Row::Info { label, value }
                                    if label == expected_label && value == expected_value));
                            }
                            assert_eq!(rows.iter().any(|row| matches!(row, Row::Info { label, value }
                                if label == t!("UI navigation sounds") && value == t!("Off"))), nav_note);
                            // Render the actual generated text on successive frames;
                            // no action is invoked and no notification or sound is sent.
                            for row in rows {
                                if let Row::Info { label, value } = row {
                                    ui.label(label);
                                    ui.label(value);
                                }
                            }
                        });
                        textures.with_frame(&mut output, |_, output| assert!(!output.shapes.is_empty()));
                    };
                    for category in [ChatMessage, DownloadComplete, ChatRoomMessage,
                        FriendOnline, FriendInGame, ScreenshotSaved, RecordingSaved, ControllerLowBattery]
                    {
                        let mut policy = notif_rules::NotificationPolicy::default();
                        if policy.cell_value(category, Channel::Sound) == Some(false) {
                            assert!(policy.toggle_cell(category, Channel::Sound));
                        }
                        assert!(policy.toggle_cell(category, Channel::Popup));
                        if policy.cell_value(category, Channel::WhilePlaying) == Some(false) {
                            assert!(policy.toggle_cell(category, Channel::WhilePlaying));
                        }
                        let saved = serde_json::to_vec(&policy).unwrap();
                        let on = preview_playback(true);
                        let off = preview_playback(false);
                        frame(&policy, category, flags, on, t!("Sound only"), t!("Sound only"), false);
                        frame(&policy, category, flags, off, t!("Off"), t!("Off"), true);
                        let quiet = AppFlags { do_not_disturb: true, ..flags };
                        frame(&policy, category, quiet, off, t!("Off"), t!("Off"), false);
                        for blocked in [
                            crate::bigpicture::nav_sound::PlaybackPolicy { system_muted: true, ..on },
                            crate::bigpicture::nav_sound::PlaybackPolicy { volume_percent: Some(0), ..on },
                            crate::bigpicture::nav_sound::PlaybackPolicy { do_not_disturb: true, ..on },
                        ] {
                            frame(&policy, category, flags, blocked, t!("Off"), t!("Off"), false);
                        }
                        frame(&policy, category, flags, on, t!("Sound only"), t!("Sound only"), false);
                        assert_eq!(serde_json::to_vec(&policy).unwrap(), saved);

                        assert!(policy.toggle_cell(category, Channel::Popup));
                        assert!(policy.toggle_cell(category, Channel::WhilePlaying));
                        let channels = serde_json::to_vec(&policy).unwrap();
                        frame(&policy, category, flags, off, t!("Pop-ups only"), t!("Off"), true);
                        frame(&policy, category, flags, on, t!("Pop-ups and sound"), t!("Off"), false);
                        assert_eq!(serde_json::to_vec(&policy).unwrap(), channels);
                    }
                    let policy = notif_rules::NotificationPolicy::default();
                    frame(&policy, AchievementUnlocked, flags, preview_playback(false),
                        t!("Off"), t!("Pop-ups and sound"), false);
                }
            });
        }
    }

    #[test]
    fn m45l_per_game_media_preview_observes_playback_without_editing_overrides() {
        use EventCategory::{RecordingSaved, ScreenshotSaved};
        let flags = AppFlags { toast_notifications: true, ..Default::default() };
        let key = AppNotificationKey::new(7, 12);
        let other = AppNotificationKey::new(7, 13);
        for event in [ScreenshotSaved, RecordingSaved] {
            let mut policy = notif_rules::NotificationPolicy::default();
            assert!(policy.toggle_cell(event, Channel::Popup));
            let event_name = serde_json::to_value(event).unwrap().as_str().unwrap().to_owned();
            let mut raw = serde_json::to_value(&policy).unwrap();
            let mut events = serde_json::Map::new();
            events.insert(event_name, serde_json::json!({"show_toast": true, "play_sound": true}));
            raw["app_rules"] = serde_json::json!({"7:12": events});
            let policy: notif_rules::NotificationPolicy = serde_json::from_value(raw).unwrap();
            let saved = serde_json::to_vec(&policy).unwrap();
            let test_row = |scope, nav, expected| {
                let (row, muted) = notification_preview_status_row(
                    "test", Some(&policy), event, flags, true, scope, preview_playback(nav),
                );
                assert!(matches!(row, Row::Info { value, .. } if value == expected));
                assert_eq!(muted, !nav);
            };
            test_row(other, true, t!("Sound only")); // no override: global popup remains off
            test_row(key, true, t!("Pop-ups and sound"));
            test_row(key, false, t!("Pop-ups only"));
            test_row(other, false, t!("Off"));
            test_row(key, true, t!("Pop-ups and sound")); // same AppID: projection alone changes
            assert_eq!(serde_json::to_vec(&policy).unwrap(), saved);
        }
    }

    #[test]
    fn w52_notification_preview_follows_shared_mute_without_rewriting_channel_values() {
        use EventCategory::*;

        let mut policy = notif_rules::NotificationPolicy::default();
        for event in [FriendOnline, FriendInGame] {
            assert!(policy.toggle_cell(event, Channel::Sound));
        }
        let saved = policy.clone();
        let mut flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };
        let preview = |policy: &notif_rules::NotificationPolicy, event, flags| {
            notification_preview_channels(policy, event, flags, true)
        };
        let routine = [FriendOnline, FriendInGame, AchievementUnlocked, DownloadComplete];
        for event in routine {
            assert_eq!(preview(&policy, event, flags), (true, true));
        }
        assert!(SharedNoticeFlag::Quiet.apply(&mut flags, false, false));
        for event in routine {
            assert_eq!(preview(&policy, event, flags), (false, false));
        }
        assert_eq!(preview(&policy, ScreenshotSaved, flags), (true, false));
        assert_eq!(policy, saved);
        assert!(SharedNoticeFlag::Quiet.apply(&mut flags, true, false));
        assert!(SharedNoticeFlag::SteamPopup.apply(&mut flags, true, false));
        for event in routine {
            assert_eq!(preview(&policy, event, flags), (false, false));
        }
        assert_eq!(preview(&policy, ChatMessage, flags), (true, false));
        assert_eq!(preview(&policy, ScreenshotSaved, flags), (true, true));

        assert!(SharedNoticeFlag::SteamPopup.apply(&mut flags, false, false));
        policy.play_popup_sounds = false;
        for event in routine.into_iter().chain([ScreenshotSaved]) {
            assert_eq!(preview(&policy, event, flags), (true, false));
        }
        assert_eq!(policy.rules, saved.rules);
        policy.play_popup_sounds = true;
        assert!(policy.toggle_cell(ScreenshotSaved, Channel::Popup));
        assert!(policy.toggle_cell(ScreenshotSaved, Channel::Sound));
        assert_eq!(preview(&policy, ScreenshotSaved, flags), (false, false));
        assert_eq!(preview(&policy, DownloadComplete, flags), (true, true));
        assert!(!notification_preview_channels(&policy, AchievementUnlocked, flags, false).0);
    }

    #[test]
    fn w52_notification_unconfirmed_edit_reports_reason_and_keeps_confirmed_values() {
        use notif_rules::PolicyWriteError::*;
        let mut policy = notif_rules::NotificationPolicy::default();
        let before = policy.clone();
        NOTIF_FILE_STATE.set((NotifRead::Saved, None));
        for error in [ScopeChanged, Conflict, Invalid, Failed] {
            assert!(matches!(finish_notif_change(&mut policy, Err(error)), Some(Action::Toast(message))
                if message == notif_write_problem(error)));
            assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Saved, Some(error)));
            assert_eq!(policy, before);
        }
        let mut confirmed = before.clone();
        assert!(confirmed.toggle_cell(EventCategory::FriendOnline, Channel::Popup));
        assert!(finish_notif_change(&mut policy, Ok(confirmed.clone())).is_none());
        assert_eq!(policy, confirmed);
        assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Saved, None));
        assert_eq!(policy.cell_value(EventCategory::FriendInGame, Channel::Popup), Some(true));
        assert_eq!(policy.cell_value(EventCategory::FriendOnline, Channel::Sound), Some(false));
    }

    #[test]
    fn w52_notification_override_binds_while_playing_to_the_reviewed_category() {
        assert_ne!(notification_playing_choices("download"), notification_playing_choices("chat"));
        let download = EventCategory::DownloadComplete;
        let chat = EventCategory::ChatMessage;
        let enable = notification_playing_target(download, download, false, ChoiceChange::Pick(1));
        assert!(matches!(enable, Some(notif_rules::PolicyEdit::Cell(
            EventCategory::DownloadComplete, Channel::WhilePlaying, true))));
        assert!(notification_playing_target(download, chat, false, ChoiceChange::Pick(1)).is_none());
        assert!(notification_playing_target(download, download, false, ChoiceChange::Pick(0)).is_none());
        assert!(notification_playing_target(download, download, false, ChoiceChange::Pick(9)).is_none());
        let missing = notification_playing_override_row(&egui::Context::default(), None);
        assert!(matches!(missing, Row::Choice { key, value, at_start: true, at_end: true, step, .. }
            if key == "notif-preview-playing" && value == t!("Unavailable") && step.menu.is_none()));
    }

    #[test]
    fn w53_m47f_notification_reentry_dnd_does_not_retarget_child_or_mark_badge() {
        use EventCategory::{AchievementUnlocked, ChatMessage, DownloadComplete};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut policy = notif_rules::NotificationPolicy::default();
        policy.set_popup_schedule(PopupSchedule::Always);
        let saved = policy.clone();
        let mut flags = AppFlags {
            toast_messages: true, toast_notifications: true, ..Default::default()
        };
        let mut state = client::State::default();
        state.notifications = Some(model::Notifications { unread: 3, ..Default::default() });
        state.unread.insert(71, 4); // Chat unread is not the Steam bell count.

        let path = std::path::PathBuf::from("m47f-synthetic-policy.json");
        let initial = NotifUiScope { owner: 7, login_epoch: 3, logged_in: true,
            online: true, visit: 11, entered_at: 1, in_game: false };
        let download_index = NOTIFICATION_PREVIEW_EVENTS.iter()
            .position(|entry| entry.0 == DownloadComplete).unwrap();
        let chat_index = NOTIFICATION_PREVIEW_EVENTS.iter()
            .position(|entry| entry.0 == ChatMessage).unwrap();
        let mut frame = |scope: Option<NotifUiScope>, pick: Option<usize>,
                         flags: AppFlags, readable: bool| {
            let mut view = None;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let Some(scope) = scope else { ui.label("Other settings"); return; };
                observe_notif_visit(ui.ctx(), path.clone(), scope);
                let (state, selected) = notification_preview_selection(ui.ctx());
                if let Some(next) = pick {
                    apply_notification_preview_selection(ui.ctx(), state, selected,
                        ChoiceChange::Pick(next));
                }
                let category = notification_playing_category(ui.ctx()).0;
                let rows = notification_preview_rows(ui.ctx(), readable.then_some(&policy),
                    flags, preview_playback(true));
                let Row::Info { value, .. } = &rows[2] else { panic!("in-game preview row") };
                for row in rows.iter().skip(1) {
                    if let Row::Info { label, value } = row {
                        ui.label(label);
                        ui.label(value);
                    }
                }
                view = Some((category, value.clone()));
            });
            textures.with_frame(&mut output, |_, output| assert!(!output.shapes.is_empty()));
            view
        };

        let expected = |category, label: &str| Some((category, label.to_owned()));
        assert_eq!(frame(Some(initial), Some(download_index), flags, true),
            expected(DownloadComplete, t!("Pop-ups and sound")));
        assert_eq!(state.notification_badge(), 3);

        // Simulate QAM changing the readback before an old Settings Off row
        // is released. The old row must not negate the new shared value.
        assert!(SharedNoticeFlag::Quiet.apply(&mut flags, false, false));
        assert!(!SharedNoticeFlag::Quiet.apply(&mut flags, false, false));
        assert_eq!(frame(Some(initial), None, flags, false),
            expected(DownloadComplete, t!("Unavailable")));
        assert_eq!(frame(Some(initial), None, flags, true),
            expected(DownloadComplete, t!("Off")));
        assert_eq!(state.notification_badge(), 3);

        // Leave (with no accepted pick), reopen, then choose another child.
        assert_eq!(frame(None, None, flags, true), None);
        let reopened = NotifUiScope { visit: 12, entered_at: 2, ..initial };
        assert_eq!(frame(Some(reopened), None, flags, true),
            expected(AchievementUnlocked, t!("Off")));
        assert_eq!(frame(Some(reopened), Some(chat_index), flags, true),
            expected(ChatMessage, t!("Off")));
        assert!(notification_playing_target(DownloadComplete, ChatMessage, true,
            ChoiceChange::Pick(0)).is_none(), "old child receipt must not target the new row");

        assert!(SharedNoticeFlag::Quiet.apply(&mut flags, true, false));
        assert_eq!(frame(Some(reopened), None, flags, true),
            expected(ChatMessage, t!("Pop-ups and sound")));
        assert!(matches!(notification_playing_target(ChatMessage, ChatMessage, true,
            ChoiceChange::Pick(0)), Some(notif_rules::PolicyEdit::Cell(
                ChatMessage, Channel::WhilePlaying, false))));
        assert_eq!(state.notification_badge(), 3);
        assert_eq!(policy, saved, "shared DND and navigation must not edit saved rules");
    }

    #[test]
    fn w52_game_picker_never_uses_held_or_retired_catalog_rows() {
        use client::{Event, Link};
        let mut state = client::State::default();
        let login = |owner| Event::LoggedIn { steam_id: owner, account: "fixture".into() };
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 1 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 10, name: "Synthetic game".into(), kind: "game".into(), ..Default::default() },
            model::OwnedApp { app_id: 11, name: "Synthetic tool".into(), kind: "tool".into(), ..Default::default() },
        ]));
        assert!(notification_catalog_game(&state, 10).is_none());
        let receipt = |apps| Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 7, epoch: 1, turn: 1, apps,
        });
        state.apply(&receipt(None));
        state.apply(&receipt(Some(std::sync::Arc::new([10, 11].into_iter().collect()))));
        assert_eq!(notification_catalog_game(&state, 10), Some("Synthetic game"));
        assert!(notification_catalog_game(&state, 11).is_none());
        state.apply(&login(8));
        assert!(notification_catalog_game(&state, 10).is_none());
    }

    #[test]
    fn w52_master_sound_note_describes_turning_the_positive_switch_off() {
        assert_eq!(master_sound_note(true),
            t!("When turned off, notification pop-ups will no longer play sounds. Individual event sound settings are kept."));
        assert_ne!(master_sound_note(true), master_sound_note(false));
        assert_eq!(master_sound_note(false), t!("Notifications unavailable"));
        let mut policy = notif_rules::NotificationPolicy::default();
        for on in [true,false] {
            policy.play_popup_sounds = on;
            let before = policy.clone();
            let [_,sound,_] = persisted_notif_rows(&policy,None);
            assert!(matches!(sound, Row::Toggle {key,note,on: stored,enabled:false,..}
                if key == "notif-master-sound" && note == master_sound_note(false) && stored == on));
            assert_eq!(policy,before);
        }
    }

    #[test]
    fn w41_unobserved_policy_keeps_readback_rows_without_a_menu_or_write_target() {
        let mut policy = notif_rules::NotificationPolicy {
            corner: notif_rules::ToastCorner::TopRight,
            play_popup_sounds: true,
            ..Default::default()
        };
        for saved in PopupSchedule::ALL {
            policy.set_popup_schedule(saved);
            for visible in [policy.clone(), policy.clone().protected_presentation()] {
                let unavailable = t!("Notifications unavailable");
                let [schedule, sound, corner] = persisted_notif_rows(&visible, None);
                assert!(matches!(schedule, Row::Choice { key, value, note,
                    at_start: true, at_end: true, step, .. }
                    if key == "notif-popup-schedule" && value == t!("Unavailable")
                    && note == unavailable && step.menu.is_none()));
                assert!(matches!(sound, Row::Toggle { key, note, on: true, enabled: false, .. }
                    if key == "notif-master-sound" && note == unavailable));
                assert!(matches!(corner, Row::Choice { key, value, note,
                    at_start: true, at_end: true, step, .. }
                    if key == "notif-toast-corner" && value == toast_corner_label(visible.corner)
                    && note == unavailable && step.menu.is_none()));
            }
        }
    }

    #[test]
    fn w36_failed_policy_observation_never_arms_category_changes_or_local_preview() {
        let mut policy = notif_rules::NotificationPolicy::default();
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::Popup));
        assert!(policy.toggle_cell(EventCategory::ChatMessage, Channel::Sound));
        let read = |rows: &[Row]| rows.iter().filter_map(|row| match row {
            Row::Toggle { key, on, enabled, .. } => Some((key.clone(), *on, *enabled)),
            _ => None,
        }).collect::<Vec<_>>();
        let good = read(&local_notification_event_rows_observed(&policy, None, true,
            DownloadPlayingPopupReason::PolicyApplies, false));
        let failed = read(&local_notification_event_rows_observed(&policy, None, false,
            DownloadPlayingPopupReason::PolicyApplies, false));
        assert_eq!(good.len(), failed.len());
        for ((good_key, good_value, _), (failed_key, failed_value, enabled)) in
            good.into_iter().zip(failed)
        {
            assert_eq!((good_key, good_value), (failed_key, failed_value));
            assert!(!enabled);
        }
        assert!(matches!(local_chat_preview_privacy_row(&policy, None, false),
            Row::Toggle { enabled: false, .. }));
        assert!(matches!(local_chat_preview_privacy_row(&policy, None, true),
            Row::Toggle { enabled: false, .. }));
    }

    #[test]
    fn w52_m25n_playing_rows_project_independent_popup_and_sound_gates() {
        use EventCategory::{AchievementUnlocked, DownloadComplete, FriendOnline, FriendInGame};
        let flags = AppFlags { toast_notifications: true, ..Default::default() };
        for event in [AchievementUnlocked, DownloadComplete, FriendOnline, FriendInGame] {
            let mut policy = notif_rules::NotificationPolicy::default();
            policy.play_popup_sounds = true;
            for (channel, value) in [(Channel::Popup, false), (Channel::Sound, true)] {
                if policy.cell_value(event, channel) != Some(value) {
                    assert!(policy.toggle_cell(event, channel));
                }
            }
            assert_eq!(notification_preview_channels(&policy, event, flags, true), (false, true));
            assert!(policy.toggle_cell(event, Channel::WhilePlaying));
            assert_eq!(notification_preview_channels(&policy, event, flags, true), (false, false));
            assert!(policy.toggle_cell(event, Channel::WhilePlaying));
            policy.set_popup_schedule(PopupSchedule::OutsideGames);
            assert_eq!(notification_preview_channels(&policy, event, flags, true), (false, false));
            assert_eq!(notification_preview_channels(&policy, event, flags, false),
                (false, event != AchievementUnlocked));
            policy.set_popup_schedule(PopupSchedule::Always);
            assert_eq!(notification_preview_channels(&policy, event, flags, true), (false, true));
            assert_eq!(notification_preview_channels(&policy, event,
                AppFlags { do_not_disturb: true, ..flags }, true), (false, false));
        }
        assert_ne!(DownloadPlayingPopupReason::WhilePlayingOff.note(),
            DownloadPlayingPopupReason::PolicyApplies.note());
    }

    #[test]
    fn w28_download_playing_note_respects_policy_and_keeps_only_its_toggle_editable() {
        use DownloadPlayingPopupReason::*;
        let mut policy = notif_rules::NotificationPolicy::default();
        let cells = |rows: &[Row]| rows.iter().filter_map(|row| match row {
            Row::Toggle { key, note, on, enabled, .. } =>
                Some((key.clone(), note.clone(), *on, *enabled)),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(download_playing_popup_reason(&policy, false, true, false), PolicyApplies);
        assert_eq!(download_playing_popup_reason(&policy, false, true, true), ScanoutUnreachable);
        let before = cells(&local_notification_event_rows_observed(&policy, None, true, PolicyApplies, false));
        for reason in [ScanoutUnreachable, Quiet, SteamOff, PopupOff] {
            let affected = cells(&local_notification_event_rows_observed(&policy, None, true, reason, false));
            assert_eq!(affected.len(), before.len());
            let mut changed = 0;
            for (old, new) in before.iter().zip(affected.iter()) {
                assert_eq!((&old.0, old.2, old.3), (&new.0, new.2, new.3));
                if old.0 == "notif-downloads-ingame" {
                    assert_ne!(old.1, new.1);
                    assert!(new.2 && new.3);
                    changed += 1;
                } else {
                    assert_eq!(old.1, new.1);
                }
            }
            assert_eq!(changed, 1);
        }
        assert_eq!(download_playing_popup_reason(&policy, true, false, true), Quiet);
        assert_eq!(download_playing_popup_reason(&policy, false, false, true), SteamOff);
        policy.do_not_disturb = true;
        assert_eq!(download_playing_popup_reason(&policy, false, true, true), Quiet);
        policy.do_not_disturb = false;
        policy.auto_dnd_in_game = true;
        assert_eq!(download_playing_popup_reason(&policy, false, true, true), Quiet);
        policy.auto_dnd_in_game = false;
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::Popup));
        assert_eq!(download_playing_popup_reason(&policy, false, true, true), PopupOff);
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::Popup));
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::WhilePlaying));
        assert_eq!(download_playing_popup_reason(&policy, false, true, true), WhilePlayingOff);
        assert!(policy.toggle_cell(EventCategory::DownloadComplete, Channel::WhilePlaying));
        assert_eq!(download_playing_popup_reason(&policy, false, true, false), PolicyApplies);
    }

    #[test]
    fn event_cell_save_rollback_reopen_and_bad_revision_preserve_other_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local-matrix.json");
        let mut policy = notif_rules::NotificationPolicy::default();
        let original = policy.clone();
        let edit = |next: &mut notif_rules::NotificationPolicy| {
            assert!(next.toggle_cell(EventCategory::ChatMessage, Channel::Popup));
        };
        assert!(matches!(apply_notif_change(&mut policy, edit,
            |_| Err(std::io::ErrorKind::PermissionDenied.into())), Some(Action::Toast(_))));
        assert_eq!(policy, original);
        assert!(apply_notif_change(&mut policy, edit, |next|
            save_notif_policy_to_path(&path, next)).is_none());
        let reopened = load_notif_policy_from_path(&path).unwrap();
        assert_eq!(reopened, policy);
        assert!(!reopened.allows_category(EventCategory::ChatMessage, false));
        assert!(reopened.allows_category(EventCategory::DownloadComplete, false));
        assert_eq!(reopened.cell_value(EventCategory::ChatMessage, Channel::WhilePlaying), Some(true));
        std::fs::write(&path, b"{").unwrap();
        let (protected, read) = notif_load_view(load_notif_policy_from_path(&path), || reopened.clone());
        assert_eq!(read, NotifRead::Corrupt);
        assert!(protected.do_not_disturb && protected.hide_chat_previews);
        assert_eq!(protected.rules, reopened.rules);
    }

    #[test]
    fn first_use_corrupt_and_unreadable_policies_have_distinct_session_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let (fresh, warn) = notif_load_view(load_notif_policy_from_path(&path), || panic!("not a load error"));
        assert_eq!(fresh, notif_rules::NotificationPolicy::default());
        assert_eq!(warn, NotifRead::FirstUse);
        assert!(warn.message().is_some());
        assert!(!path.exists());

        let active = notif_rules::NotificationPolicy { do_not_disturb: true, ..Default::default() };
        std::fs::write(&path, b"{bad").unwrap();
        assert_eq!(load_notif_policy_from_path(&path).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        // A directory is a deterministic unreadable-as-file fixture even as root.
        for (bad, expected) in [(path.as_path(), NotifRead::Corrupt), (dir.path(), NotifRead::Unreadable)] {
            let (shown, warn) = notif_load_view(load_notif_policy_from_path(bad), || active.clone());
            assert_eq!(warn, expected);
            assert!(warn.message().is_some());
            assert_eq!(shown, active.clone().protected_presentation());
            assert!(shown.do_not_disturb && shown.hide_chat_previews);
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"{bad");
    }

    #[test]
    fn osk_save_failure_keeps_live_choice_and_success_really_persists() {
        // Type-check the legacy callback without touching real preferences.
        let _: fn(&OskPreferences) = persist_osk_prefs;
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"existing file").unwrap();
        let mut prefs = OskPreferences::default();
        prefs.set_scale_pct(125);
        let path = blocker.join("osk_prefs.json");
        let mut actions = Vec::new();
        report_osk_save(prefs.save_to_path(&path), |a| actions.push(a));
        assert!(matches!(actions.as_slice(), [Action::Toast(message)]
            if message == t!("Settings applied for this session, but failed to save to disk.")));
        assert_eq!(prefs.scale_pct, 125);
        assert_eq!(std::fs::read(&blocker).unwrap(), b"existing file");

        let ctx = egui::Context::default();
        report_osk_save(prefs.save_to_path(&path), defer_osk_dropdown_feedback);
        publish_osk_prefs(&ctx, &prefs);
        let receipt = || ctx.data(|d| d.get_temp::<String>(Id::unique(OSK_WARNING_KEY)));
        assert_eq!(receipt().as_deref(), Some(t!("Settings applied for this session, but failed to save to disk.")));
        assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(prefs.clone()));
        let other_view = egui::Context::default();
        assert!(other_view.data(|d| d.get_temp::<String>(Id::unique(OSK_WARNING_KEY))).is_none());

        let good = dir.path().join("osk_prefs.json");
        report_osk_save(prefs.save_to_path(&good), |_| panic!("successful save must be quiet"));
        publish_osk_prefs(&ctx, &prefs);
        assert!(receipt().is_none());
        assert_eq!(OskPreferences::load_from_path(&good), prefs);
    }

    #[test]
    fn toast_corner_menu_steps_and_picks_persist_all_four_corners() {
        use notif_rules::ToastCorner::{BottomLeft, BottomRight, TopLeft, TopRight};
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("corner.json");
        let mut policy = notif_rules::NotificationPolicy::default();
        assert_eq!(policy.corner, TopRight);
        assert_eq!(TOAST_CORNERS, [BottomRight, TopRight, BottomLeft, TopLeft]);
        assert_eq!(toast_corner_label(TopLeft), t!("Top left"));

        for (change, expected) in [
            (ChoiceChange::Step(-1), BottomRight),
            (ChoiceChange::Step(-1), BottomRight), // Start of the row, no wrap.
            (ChoiceChange::Step(1), TopRight),
            (ChoiceChange::Step(1), BottomLeft),
            (ChoiceChange::Step(1), TopLeft),
            (ChoiceChange::Step(1), TopLeft), // End of the row, no wrap.
            (ChoiceChange::Step(-1), BottomLeft),
            (ChoiceChange::Pick(3), TopLeft),
            (ChoiceChange::Pick(0), BottomRight),
        ] {
            assert!(apply_notif_change(&mut policy, |next| {
                next.corner = change.item(&TOAST_CORNERS, next.corner);
            }, |next| save_notif_policy_to_path(&path, next)).is_none());
            assert_eq!(policy.corner, expected);
            assert_eq!(load_notif_policy_from_path(&path).unwrap(), policy);
        }
    }

    #[test]
    fn w27_category_save_failure_keeps_last_committed_rules_and_corner() {
        let category = notif_rules::NotificationCategory::DownloadComplete;
        let mut current = notif_rules::NotificationPolicy::default();
        let original = current.clone();
        let edit = |next: &mut notif_rules::NotificationPolicy| {
            let mut rule = next.rule_for(category);
            rule.show_toast = !rule.show_toast;
            next.rules.insert(category, rule);
        };
        let fail = apply_notif_change(&mut current, edit, |_| Err(std::io::ErrorKind::PermissionDenied.into()));
        assert!(matches!(fail, Some(Action::Toast(_))));
        assert_eq!(current, original);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        assert!(apply_notif_change(&mut current, edit, |p| save_notif_policy_to_path(&path, p)).is_none());
        assert_eq!(current.corner, original.corner);
        assert_ne!(current.rule_for(category).show_toast, original.rule_for(category).show_toast);
        assert_eq!(load_notif_policy_from_path(&path).unwrap(), current);
        assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Saved, None));
    }

    #[test]
    fn failed_notification_write_emits_toast_and_keeps_previous_corner() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"fixture").unwrap();
        let blocked = blocker.join("policy.json");
        let mut policy = notif_rules::NotificationPolicy::default();
        let old = policy.clone();
        let change = |p: &mut notif_rules::NotificationPolicy| p.corner = notif_rules::ToastCorner::BottomRight;
        NOTIF_FILE_STATE.set((NotifRead::Corrupt, None));
        let feedback = apply_notif_change(&mut policy, change, |p| save_notif_policy_to_path(&blocked, p));
        assert!(matches!(feedback, Some(Action::Toast(text)) if !text.is_empty()));
        assert_eq!(policy, old);
        assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Corrupt, Some(notif_rules::PolicyWriteError::Failed)));

        let good = dir.path().join("policy.json");
        assert!(apply_notif_change(&mut policy, change, |p| save_notif_policy_to_path(&good, p)).is_none());
        assert_eq!(policy.corner, notif_rules::ToastCorner::BottomRight);
        assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Saved, None));
        assert_eq!(load_notif_policy_from_path(&good).unwrap(), policy);
    }
}


#[cfg(test)]
mod w52_osk_position_settings_tests {
    use super::*;

    #[test]
    fn w52_globe_root_commit_requires_same_owner_and_exact_confirmed_delta() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
        let root = egui::Context::default();
        let game = egui::Context::default();
        let mut bp = BigPicture::default();
        let saved = OskPreferences { enabled_languages: vec![Ru, Zh, En],
            current_layout: Some(Ru), opacity_pct:88, ..Default::default() };
        bp.settings.osk_prefs_loaded = true;
        bp.settings.osk_prefs = saved.clone();
        publish_osk_prefs(&root, &saved);
        bp.settings.sync_globe_context(&root, &game);
        let receipt = osk::GlobeLayoutSwitch::fixture(saved.clone(), Ru, Zh);
        let a = (5u64, 19u64, 3u64); let b=(5u64,20u64,3u64);
        for (origin, current) in [(None, Some(&a)), (Some(&a),None), (Some(&a),Some(&b))] {
            assert!(bp.settings.commit_globe_layout_with(&root,&game,origin,current,&receipt,
                |_,_| panic!("unowned or retired receipt must not access preferences")).unwrap().is_none());
        }
        bp.settings.osk_prefs.opacity_pct = 89;
        assert!(bp.settings.commit_globe_layout_with(&root,&game,Some(&a),Some(&a),&receipt,
            |_,_| panic!("newer settings cannot be overwritten")).is_err());
        bp.settings.osk_prefs = saved.clone();
        assert!(bp.settings.commit_globe_layout_with(&root,&game,Some(&a),Some(&a),&receipt,
            |_,_| Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
        assert!(bp.settings.commit_globe_layout_with(&root,&game,Some(&a),Some(&a),&receipt,
            |before,_| Ok(before.clone())).is_err());
        assert_eq!(bp.settings.osk_prefs,saved);
        for ctx in [&root,&game] {
            assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),Some(saved.clone()));
        }
        let verified = bp.settings.commit_globe_layout_with(&root,&game,Some(&a),Some(&a),&receipt,
            |before,to| { let mut next=before.clone(); assert!(next.select_layout(to)); Ok(next) }).unwrap().unwrap();
        assert_eq!(verified.current_layout,Some(Zh));
        assert_eq!(verified.opacity_pct,88);
        assert_eq!(bp.settings.osk_prefs,verified);
        for ctx in [&root,&game] {
            assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),Some(verified.clone()));
        }
        assert!(bp.settings.commit_globe_layout_with(&root,&game,Some(&a),Some(&a),&receipt,
            |_,_| panic!("old duplicate receipt cannot write again")).is_err());
    }

    #[test]
    fn w52_osk_choice_requires_current_before_image_and_verified_write() {
        let mut prefs = OskPreferences::default();
        let before = prefs.clone();
        let rejected = commit_native_keyboard_choice(
            &mut prefs, &before, NativeKeyboardChoice::Current(OskInputLanguage::RuRu),
            |_| panic!("unsupported layout must not write"),
        );
        assert_eq!(rejected.unwrap(), false);
        let failure = commit_native_keyboard_choice(
            &mut prefs, &before, NativeKeyboardChoice::OverlayPosition(OskPositionMode::DockTop),
            |_| Err(std::io::ErrorKind::InvalidData.into()),
        );
        assert!(failure.is_err());
        assert_eq!(prefs, before);
        assert!(commit_native_keyboard_choice(
            &mut prefs, &before, NativeKeyboardChoice::OverlayPosition(OskPositionMode::DockTop),
            |saved| {
                assert_eq!(saved.position_for(OskPositionSurface::Desktop), before.position);
                assert_eq!(saved.position_for(OskPositionSurface::GameOverlay), OskPositionMode::DockTop);
                Ok(())
            },
        ).unwrap());
        assert!(!commit_native_keyboard_choice(
            &mut prefs, &before, NativeKeyboardChoice::Current(OskInputLanguage::EnUsQwerty),
            |_| panic!("stale picker cannot write"),
        ).unwrap());
    }

    #[test]
    fn w53_m33z_current_choice_rejection_keeps_root_and_overlay_and_bad_load_is_not_authority() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, FrFrAzerty as Fr};
        let ctx = egui::Context::default();
        let overlay = egui::Context::default();
        let mut bp = BigPicture::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-keyboard.json");
        let visit = osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx);
        let before = OskPreferences { enabled_languages: vec![En, Ru, Fr], current_layout: Some(En),
            overlay_position: Some(OskPositionMode::DockTop), ..Default::default() };
        publish_osk_prefs(&overlay, &before);
        std::fs::write(&path, "{malformed").unwrap();
        assert!(!ensure_keyboard_prefs(&mut bp.settings, &ctx, visit, 1.0, || OskPreferences::load_for_settings_at(&path)));
        assert!(!ensure_keyboard_prefs(&mut bp.settings, &ctx, visit, 1.1,
            || panic!("a failed read must not be retried on every paint")));
        assert!(!bp.settings.osk_prefs_loaded);
        assert!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))).is_none());
        let choice = NativeKeyboardChoice::Current(Ru);
        publish_native_keyboard_choice(&mut bp.settings, &ctx, &before, choice,
            |_| panic!("an unconfirmed Settings state must not write")).unwrap();

        std::fs::write(&path, before.to_json().unwrap()).unwrap();
        assert!(ensure_keyboard_prefs(&mut bp.settings, &ctx, visit, 2.1, || OskPreferences::load_for_settings_at(&path)));
        let mut latest = before.clone();
        assert!(latest.disable_language(Ru));
        std::fs::write(&path, latest.to_json().unwrap()).unwrap();
        assert!(publish_native_keyboard_choice(&mut bp.settings, &ctx, &before, choice,
            |next| OskPreferences::save_current_layout_confirmed_at(&path, &before, next)).is_err());
        assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), latest);
        assert!(!bp.settings.osk_prefs_loaded);
        assert_eq!(bp.settings.osk_prefs, before);
        for surface in [&ctx, &overlay] {
            assert_eq!(surface.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),
                       Some(before.clone()));
        }
        assert!(ensure_keyboard_prefs(&mut bp.settings, &ctx, visit, 2.2, || OskPreferences::load_for_settings_at(&path)));
        assert_eq!(bp.settings.osk_prefs, latest, "next frame can review the new membership");
        assert!(publish_native_keyboard_choice(&mut bp.settings, &ctx, &latest, NativeKeyboardChoice::Current(Fr),
            |_| Err(std::io::ErrorKind::InvalidData.into())).is_err());
        assert_eq!(bp.settings.osk_prefs, latest);
        assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(latest));
        assert_eq!(overlay.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(before));
    }

    #[test]
    fn w52_osk_desktop_readback_rejection_keeps_current_context_and_overlay() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.settings.osk_prefs_loaded = true;
        let before = bp.settings.osk_prefs.clone();
        publish_osk_prefs(&ctx, &before);
        set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockTop, |requested| {
            assert_eq!(requested.position, OskPositionMode::DockTop);
            assert_eq!(requested.position_for(OskPositionSurface::GameOverlay), before.position);
            DESKTOP_PREF_SAVE.set(DesktopSaveState::Failed);
        });
        assert_eq!(bp.settings.osk_prefs, before);
        assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(before.clone()));
        assert!(!bp.settings.osk_prefs_loaded);
        set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockTop, |_| panic!("unloaded input reached writer"));
        let visit = osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx);
        assert!(ensure_keyboard_prefs(&mut bp.settings, &ctx, visit, 0.0, || Ok(before.clone())));
        set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockTop, |_| {
            DESKTOP_PREF_SAVE.set(DesktopSaveState::Confirmed);
        });
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockTop);
        assert_eq!(bp.settings.osk_prefs.position_for(OskPositionSurface::GameOverlay), before.position);
    }
}

#[cfg(test)]
mod replay_host {
    use super::BigPicture;

    // Keep construction of the two large fixtures out of the layout stack.
    #[inline(never)]
    pub(super) fn app(cc: &eframe::CreationContext<'_>) -> Box<crate::app::SteamApp> {
        Box::new(crate::app::SteamApp::new(cc, None))
    }

    #[inline(never)]
    pub(super) fn page() -> Box<BigPicture> {
        Box::default()
    }

    // As in the power fixtures, pack the *unpolled* frame separately. The
    // real value lives across the ready await in this pinned heap frame.
    // No T-sized return value is passed to the caller that paints the scene.
    #[inline(never)]
    fn staged_frame<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    pub(super) fn boundary(stage: &str, point: &str) {
        eprintln!("[notice-stage] {stage}:{point}");
    }

    pub(super) fn with_stage<T>(name: &str, make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};

        boundary(name, "begin");
        let mut frame = staged_frame(make, |value| {
            boundary(name, "ready");
            visit(value);
        });
        // Only ready awaits: one poll, on the original test thread/stack.
        assert!(frame.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    pub(super) fn with_scene(
        ctx: &egui::Context,
        run: impl FnOnce(&mut crate::app::SteamApp, &mut BigPicture),
    ) {
        with_stage("host", || crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None), |app| {
            app.prefs.bigpicture_instant_menus = true;
            with_stage("page", BigPicture::default, |bp| run(app, bp));
        });
    }

    // The guard still owns the child's output and failures. Forward just
    // the synthetic stage receipts on success so an exact replay can audit
    // its boundaries and DONE cardinality without dumping arbitrary stderr.
    pub(super) fn report_stages(out: &std::process::Output, done: &str) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let mut stages = stderr.lines().filter(|line| line.starts_with("[notice-stage] ")).peekable();
        if stages.peek().is_some() {
            for line in stages {
                eprintln!("{line}");
            }
            let count = String::from_utf8_lossy(&out.stdout).matches(done).count();
            eprintln!("[notice-stage] child_success={} done_count={count}", out.status.success());
        }
    }
}

#[cfg(test)]
mod w53_m29i_keyboard_visit_tests {
    use super::*;

    fn with_isolated_keyboard_context(run: impl FnOnce(&egui::Context, &std::path::Path)) {
        const CHILD: &str = "AURORA_M29I_KEYBOARD_VISIT_FIXTURE";
        const DONE: &str = "m29i-keyboard-visit-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().expect("isolated keyboard prefs tempdir");
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                "--skip", "--no-auto-login"])
                .env(CHILD, dir.path());
            #[cfg(target_os = "windows")]
            cmd.env("APPDATA", dir.path());
            #[cfg(not(target_os = "windows"))]
            cmd.env("XDG_CONFIG_HOME", dir.path());
            let out = cmd.output().expect("launch isolated keyboard fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            super::replay_host::report_stages(&out, DONE);
            return;
        }
        let dir = PathBuf::from(std::env::var_os(CHILD).unwrap());
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        run(&ctx, &dir);
        println!("{DONE}");
    }

    fn with_isolated_keyboard_host(run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp, &std::path::Path)) {
        with_isolated_keyboard_context(|ctx, dir| {
            // This private helper has only the trigger-visit caller. Keep
            // the host alive in its own pinned stage while each visit
            // borrows it; don't return the large value to the scene frame.
            super::replay_host::with_stage("host", || crate::app::SteamApp::new(
                &eframe::CreationContext::_new_kittest(ctx.clone()), None), |app| {
                app.prefs.bigpicture_instant_menus = true;
                run(ctx, app, dir);
            });
            super::replay_host::boundary("host", "finished");
        });
    }

    fn with_keyboard_scene(
        run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp, &mut BigPicture, &std::path::Path),
    ) {
        with_isolated_keyboard_context(|ctx, dir| {
            super::replay_host::with_scene(ctx, |app, bp| run(ctx, app, bp, dir));
        });
    }

    fn with_provider_scene(
        run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp, &mut BigPicture, &mut BigPicture),
    ) {
        with_keyboard_scene(|ctx, app, bp, _| {
            super::replay_host::with_stage("ingame", BigPicture::game_drawer, |ingame| run(ctx, app, bp, ingame));
        });
    }

    fn take_trigger_row(rows: Vec<Row>) -> (bool, bool, String, Act) {
        rows.into_iter()
            .find_map(|row| match row {
                Row::Toggle { key, on, enabled, note, act, .. } if key == "osk-trigger-clicks" => {
                    Some((on, enabled, note, act))
                }
                _ => None,
            })
            .expect("osk-trigger-clicks row missing")
    }

    fn invoke_act(action: Act, bp: &mut BigPicture, f: &mut Frame<'_>, ctx: &egui::Context) {
        let Act::Effect(run) = action else { panic!("osk-trigger-clicks must use Act::Effect"); };
        run(bp, f, ctx);
    }

    fn make_frame<'a>(
        app: &'a mut crate::app::SteamApp,
        actions: &'a mut Vec<Action>,
        view: Rect,
        scale: f32,
        now: f64,
    ) -> Frame<'a> {
        Frame {
            app,
            actions,
            t: ui::Theme::default(),
            s: scale,
            view,
            pad: 24.0,
            now,
            x: false,
            y: false,
            lt: false,
            rt: false,
            lb: false,
            rb: false,
            start: false,
            stick_scroll: 0.0,
        }
    }

    #[test]
    fn w53_position_settings_rows_conflict_reload_and_admit_only_fresh_input() {
        use OskPositionMode::{AutoAvoidFocus as A, DockBottom as B, DockTop as C};
        use OskPositionSurface::{Desktop, GameOverlay};
        with_keyboard_scene(|ctx, app, mut bp, root| {
            let path = root.join("aurora").join(osk_prefs::OSK_PREFS_FILENAME);
            assert_eq!(OskPreferences::default_store_path().as_deref(), Some(path.as_path()));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
            bp.active = true;
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.open_settings_at(KEYBOARD, 1.0);
            app.demo = false;
            app.exiting = false;
            OskPreferences::with_position_fixture(&path, || {
                for surface in [Desktop, GameOverlay] {
                    let key = match surface { Desktop => osk_position_dropdown::ROW_KEY, GameOverlay => osk_position_dropdown::OVERLAY_ROW_KEY };
                    let fresh = |bp: &mut BigPicture, f: &mut Frame<'_>, ctx: &egui::Context| {
                        SettingsPageLayout::rows(bp, f, ctx, true, false).into_iter().find_map(|row| match row {
                            Row::Choice { key: row_key, step, .. } if row_key == key => Some(step),
                            _ => None,
                        }).expect("real position row")
                    };
                    let changed = match surface { Desktop => ChoiceChange::Step(1), GameOverlay => ChoiceChange::Pick(2) };
                    // A is Bottom for Desktop so a single increment genuinely requests Top.
                    let old = OskPreferences { position: B, overlay_position: Some(A), ..Default::default() };
                    let mut disk = old.clone();
                    let external = match surface { Desktop => A, GameOverlay => B };
                    assert!(disk.set_position_for(surface, external));
                    let mut row = serde_json::to_value(&disk).unwrap();
                    row["future"] = serde_json::json!([7,9]);
                    let raw = serde_json::to_vec(&row).unwrap();
                    bp.settings.osk_prefs_loaded = false;
                    std::fs::write(&path, old.to_json().unwrap()).unwrap();
                    let raw_input = || egui::RawInput { focused: true, screen_rect: Some(view), ..Default::default() };
                    let mut step = None;
                    let mut actions = Vec::new();
                    if surface == Desktop { super::replay_host::boundary("first-frame", "begin"); }
                    let mut out = ctx.run_ui(raw_input(), |ui| {
                        step = Some(fresh(&mut bp, &mut make_frame(app, &mut actions, view, 1.0, 2.0), ui.ctx()));
                    });
                    crate::test_textures::finish_frame(ctx, &mut out);
                    if surface == Desktop { super::replay_host::boundary("first-frame", "finished"); }
                    assert_eq!(bp.settings.osk_prefs, old);
                    std::fs::write(&path, &raw).unwrap();
                    let mut out = ctx.run_ui(raw_input(), |ui| {
                        (step.take().unwrap().run)(&mut bp, &mut make_frame(app, &mut actions, view, 1.0, 2.1), ui.ctx(), changed);
                    });
                    crate::test_textures::finish_frame(ctx, &mut out);
                    assert_eq!(std::fs::read(&path).unwrap(), raw);
                    assert!(!bp.settings.osk_prefs_loaded);
                    assert_eq!(bp.settings.osk_prefs, old);
                    assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(old));
                    assert!(actions.iter().any(|a| matches!(a, Action::Toast(s) if s == t!("Keyboard setting save could not be confirmed."))));
                    let mut out = ctx.run_ui(raw_input(), |ui| {
                        step = Some(fresh(&mut bp, &mut make_frame(app, &mut actions, view, 1.0, 2.2), ui.ctx()));
                    });
                    crate::test_textures::finish_frame(ctx, &mut out);
                    assert_eq!(bp.settings.osk_prefs, disk);
                    assert_eq!(std::fs::read(&path).unwrap(), raw, "readback alone must not replay input");
                    // A new action from this new review may now commit.
                    let mut out = ctx.run_ui(raw_input(), |ui| {
                        (step.take().unwrap().run)(&mut bp, &mut make_frame(app, &mut actions, view, 1.0, 2.3), ui.ctx(), changed);
                    });
                    crate::test_textures::finish_frame(ctx, &mut out);
                    let expected = match surface { Desktop => B, GameOverlay => C };
                    assert_eq!(bp.settings.osk_prefs.position_for(surface), expected);
                    assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), bp.settings.osk_prefs);
                    let actual: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    assert_eq!(actual["future"], row["future"]);
                }
            });
        });
    }

    #[test]
    fn w53_m29i_trigger_clicks_real_provider_availability_visit_and_readback() {
        with_provider_scene(|ctx, app, mut bp, mut ingame| {
            let store_path = OskPreferences::default_store_path().expect("isolated store path");
            let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
            bp.active = true;
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.open_settings_at(KEYBOARD, 1.0);
            bp.settings.osk_prefs_loaded = true;
            bp.settings.osk_prefs = OskPreferences { trigger_clicks: false, ..Default::default() };
            let initial = bp.settings.osk_prefs.clone();
            publish_osk_prefs(ctx, &initial);

            let run_focused = |ctx: &egui::Context, focused: bool, body: &mut dyn FnMut(&egui::Context)| {
                let raw = egui::RawInput { screen_rect: Some(view), focused, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| body(ui.ctx()));
                crate::test_textures::finish_frame(ctx, &mut out);
            };

            // Demo mode: real provider exposes truthful disabled toggle and reason; no write.
            app.demo = true;
            app.exiting = false;
            super::replay_host::boundary("first-frame", "begin");
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 1.0);
                let rows = SettingsPageLayout::rows(&mut bp, &mut f, ctx, true, false);
                let (on, enabled, note, act) = take_trigger_row(rows);
                assert!(!on && !enabled);
                assert_eq!(note, t!("Unavailable in demo mode."));
                invoke_act(act, &mut bp, &mut f, ctx);
                assert!(actions.is_empty());
            });
            super::replay_host::boundary("first-frame", "finished");
            assert!(!store_path.exists() && bp.settings.osk_prefs == initial);

            // Exiting, non-native skin, in-game drawer, blocked modal, and hidden/unfocused states.
            app.demo = false;
            app.exiting = true;
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 1.1);
                let (_, enabled, note, _) = take_trigger_row(SettingsPageLayout::rows(&mut bp, &mut f, ctx, true, false));
                assert!(!enabled && note == t!("Unavailable while exiting."));
            });
            app.exiting = false;

            bp.skin.set_skin(ActiveSkin::AuroraDefault);
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 1.2);
                let (_, enabled, note, _) = take_trigger_row(SettingsPageLayout::rows(&mut bp, &mut f, ctx, false, false));
                assert!(!enabled && note == t!("Available only in Big Picture Keyboard settings."));
            });
            bp.skin.set_skin(ActiveSkin::SteamGameMode);

            ingame.skin.set_skin(ActiveSkin::SteamGameMode);
            ingame.open_settings_at(KEYBOARD, 1.3);
            ingame.settings.osk_prefs_loaded = true;
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 1.3);
                let (_, enabled, note, _) = take_trigger_row(SettingsPageLayout::rows(&mut ingame, &mut f, ctx, true, false));
                assert!(!enabled && note == t!("Available only in Big Picture Keyboard settings."));
            });

            bp.guide_chord_sheet = true;
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 1.4);
                let (_, enabled, note, _) = take_trigger_row(SettingsPageLayout::rows(&mut bp, &mut f, ctx, true, false));
                assert!(!enabled && note == t!("Unavailable while Keyboard settings are inactive or covered."));
            });
            bp.guide_chord_sheet = false;

            run_focused(ctx, false, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 1.5);
                let (_, enabled, note, _) = take_trigger_row(SettingsPageLayout::rows(&mut bp, &mut f, ctx, true, false));
                assert!(!enabled && note == t!("Unavailable while Keyboard settings are inactive or covered."));
            });
            assert!(!store_path.exists() && bp.settings.osk_prefs == initial);

            // Live native root: stock row order preserved and prior same-bool visit cannot write.
            let mut prior_act = None;
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 2.0);
                let rows = SettingsPageLayout::rows(&mut bp, &mut f, ctx, true, false);
                let trackpad_idx = rows.iter().position(|r| matches!(r, Row::Info { label, .. } if label == t!("Trackpad Input"))).unwrap();
                let trigger_idx = rows.iter().position(|r| matches!(r, Row::Toggle { key, .. } if key == "osk-trigger-clicks")).unwrap();
                let sens_key = dropdowns::keyboard_rails::Kind::Sensitivity.key();
                let sens_idx = rows.iter().position(|r| matches!(r, Row::Choice { key, .. } if key == sens_key)).unwrap();
                assert_eq!(trigger_idx, trackpad_idx + 1, "M28G stock order: trigger click follows Trackpad Input");
                assert_eq!(sens_idx, trigger_idx + 1, "M28G stock order: sensitivity follows trigger click");
                assert!(rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "osk-haptic-strength")));
                assert!(rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == osk_position_dropdown::ROW_KEY)));
                assert!(rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "osk-position-overlay")));
                let (on, enabled, note, act) = take_trigger_row(rows);
                assert!(!on && enabled);
                assert_eq!(note, t!("Use Left and Right Triggers to select highlighted keys under left and right cursors."));
                prior_act = Some(act);
            });

            // Reopen Settings with the exact same bool: prior visit must not write or consume press.
            bp.back(2.5);
            bp.open_settings_at(KEYBOARD, 3.0);
            assert_eq!(bp.settings.osk_prefs.trigger_clicks, false);
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 3.0);
                invoke_act(prior_act.take().unwrap(), &mut bp, &mut f, ctx);
                assert!(actions.is_empty());
            });
            assert!(!store_path.exists() && bp.settings.osk_prefs == initial);

            // Readback failure must not mutate live prefs or publish to context.
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 3.1);
                let visit = osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, ctx);
                let before = bp.settings.osk_prefs.clone().sanitized();
                assert!(!apply_trigger_clicks_with(&mut bp, &mut f, ctx, visit, &before, false, |_| {
                    Err(std::io::ErrorKind::InvalidData.into())
                }));
                assert!(matches!(actions.as_slice(), [Action::Toast(msg)]
                    if msg == t!("Keyboard setting save could not be confirmed.")));
            });
            assert_eq!(bp.settings.osk_prefs, initial);
            assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(initial.clone()));

            // Current visit genuine activation writes, passes explicit readback, and publishes.
            run_focused(ctx, true, &mut |ctx| {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, view, 1.0, 3.2);
                let (_, enabled, _, act) = take_trigger_row(SettingsPageLayout::rows(&mut bp, &mut f, ctx, true, false));
                assert!(enabled);
                invoke_act(act, &mut bp, &mut f, ctx);
                assert!(actions.is_empty());
            });
            assert!(bp.settings.osk_prefs.trigger_clicks);
            let saved_raw = std::fs::read_to_string(&store_path).expect("confirmed trigger_clicks file");
            assert!(confirms_trigger_readback(&saved_raw, &bp.settings.osk_prefs));
            assert_eq!(
                ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),
                Some(bp.settings.osk_prefs.clone())
            );
        });
    }


    #[test]
    fn m43a_keyboard_quick_chat_to_appearance_rails_and_back() {
        with_isolated_keyboard_context(|_, _| {
            for scale in [1.0_f32, 1.5] {
                // New page and synthetic preference cache: give this visit its own
                // ROOT too. The previous ROOT still holds its consumed read ticket.
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut now = 1.0;
                super::replay_host::with_scene(&ctx, |app, bp| {
                    run_m43a_keyboard_rails(&ctx, app, bp, scale, &mut now, &mut textures);
                });
            }
        });
    }

    #[inline(never)]
    fn run_m43a_keyboard_rails(
        ctx: &egui::Context,
        app: &mut crate::app::SteamApp,
        bp: &mut BigPicture,
        scale: f32,
        now: &mut f64,
        textures: &mut crate::test_textures::FrameTextures,
    ) {
        use crate::bigpicture::osk_prefs::quick_chat as phrases;
        use dropdowns::keyboard_rails::{self as rails, Kind};

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let view = screen.shrink2(vec2(0.0, 44.0));
        let row_id = |key: &str| Id::unique(("bp-set-row", KEYBOARD, key));
        let sensitivity = row_id(Kind::Sensitivity.key());
        let scale_row = row_id(Kind::Scale.key());
        let opacity = row_id(Kind::Opacity.key());
        let phrases_and_swap = [
            "osk-quick-chat-1", "osk-quick-chat-2", "osk-quick-chat-3", "osk-quick-chat-4",
            "osk-quick-chat-5", "osk-quick-chat-6", "osk-quick-chat-7", "osk-quick-chat-8",
            quick_chat::SWAP_KEY,
        ].map(row_id);
        let expected: Vec<_> = std::iter::once(sensitivity).chain(phrases_and_swap)
            .chain([scale_row, opacity]).collect();
        let fixture = phrases::visit_fixture::Fixture::warm(17);
        fixture.external_edit(17, "Local synthetic phrase");
        let denied = phrases::denied_save_attempts();

        app.demo = false;
        app.state = client::State::default();
        for event in [
            client::Event::ConnectingScoped { attempt: 9 },
            client::Event::LoggedIn { steam_id: 17, account: "synthetic-rails-fixture".into() },
            client::Event::LaunchEpoch { owner: 17, epoch: 3 },
            client::Event::Link(client::Link::Online),
        ] {
            app.state.apply(&event);
        }
        bp.active = true;
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.open_settings_at(KEYBOARD, *now);
        bp.settings.osk_prefs_loaded = true;
        let mut before = OskPreferences::default();
        set_rail_value(&mut before, Kind::Scale, 100);
        set_rail_value(&mut before, Kind::Opacity, 80);
        bp.settings.osk_prefs = before.clone();
        publish_osk_prefs(ctx, &before);
        let store_path = OskPreferences::default_store_path().expect("isolated keyboard preferences path");
        assert!(!store_path.exists(), "fixture must not start with persisted keyboard preferences");

        let mut paint = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, dir: Option<Dir>, a: bool, back: bool| {
            *now += 1.0 / 60.0;
            bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
            let mut actions = Vec::new();
            let mut footer = None;
            let mut back_taken = false;
            let mut first = true;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(*now), focused: true, ..Default::default()
            }, |ui| {
                if !std::mem::take(&mut first) { return; }
                let cx = ui.ctx();
                super::super::quick_chat_host::prepare_root(bp, &app.state, app.demo, app.exiting, cx);
                if back {
                    back_taken = super::super::quick_chat_host::consume_exit(bp, cx)
                        || consume_active_settings_back(bp);
                }
                bp.focus.begin(ui, dir, a && !back_taken);
                let mut frame = make_frame(app, &mut actions, view, scale, *now);
                SettingsPageLayout::draw_columns(bp, ui, &mut frame, true, scale);
                bp.focus.end(&[nav_id(KEYBOARD)], crate::bigpicture::top_search_id());
                footer = bp.focus.current.and_then(|id|
                    rails::read(ui.ctx(), id, bp.page_focus_epoch, bp.page_since.to_bits()));
            });
            textures.finish(&mut out);
            assert!(actions.is_empty(), "navigation and Back must not enqueue an action");
            assert_eq!(bp.settings.osk_prefs, before);
            assert_eq!(phrases::denied_save_attempts(), denied);
            let scroll = bp.scroller("rows");
            (footer, back_taken, scroll.pos)
        };

        paint(bp, app, None, false, false);
        fixture.take_load().expect("current synthetic visit must request readback")();
        paint(bp, app, None, false, false);
        assert!(fixture.take_load().is_none(), "same visit must not queue a duplicate readback");
        assert!(bp.settings.root_row_ids.windows(expected.len()).any(|ids| ids == expected.as_slice()));

        // Seed the preceding real row once. All movement from here uses the
        // real D-pad focus registry and lets the page own scroll position.
        bp.focus.current = Some(sensitivity);
        bp.settings.last_focus = Some(sensitivity);
        bp.settings.rows_paused = None;
        let (_, _, initial_scroll) = paint(bp, app, None, false, false);
        for target in phrases_and_swap.into_iter().chain([scale_row, opacity]) {
            paint(bp, app, Some(Dir::Down), false, false);
            assert_eq!(bp.focus.current, Some(target), "D-pad Down skipped a projected row");
            assert!(!quick_chat::is_editing(bp, ctx));
            paint(bp, app, None, false, false);
        }
        let (footer, _, final_scroll) = paint(bp, app, None, false, false);
        assert_eq!(footer, Some((true, true)), "Opacity must be fully painted and actionable after scroll");
        assert!(final_scroll > initial_scroll, "the fixture must exercise actual scrolling");
        assert_eq!(paint(bp, app, None, true, false).0, Some((true, true)));
        assert!(!quick_chat::is_editing(bp, ctx), "A on Opacity must not enter any Quick Chat editor");

        paint(bp, app, Some(Dir::Up), false, false);
        assert_eq!(bp.focus.current, Some(scale_row));
        assert_eq!(paint(bp, app, None, false, false).0, Some((true, true)),
            "Scale must have its own complete current-frame paint receipt");
        assert_eq!(paint(bp, app, None, true, false).0, Some((true, true)));
        assert!(!quick_chat::is_editing(bp, ctx), "A on Scale must not target the adjacent inputs");

        // The native host can stop offering the Quick Chat rows without
        // removing the Scale row. Its identity must survive that collapse.
        app.demo = true;
        paint(bp, app, None, false, false);
        assert_eq!(bp.focus.current, Some(scale_row));
        assert!(bp.settings.root_row_ids.ends_with(&[scale_row, opacity]));
        assert!(phrases_and_swap.iter().all(|id| !bp.settings.root_row_ids.contains(id)));
        app.demo = false;
        paint(bp, app, None, false, false);
        assert!(bp.settings.root_row_ids.windows(expected.len()).any(|ids| ids == expected.as_slice()));
        assert_eq!(bp.focus.current, Some(scale_row));
        assert_eq!(paint(bp, app, None, false, false).0, Some((true, true)));
        // Exercise Back independently from both settings rows across the
        // ordinary and 150% visits, rather than from the preceding Swap.
        if scale == 1.5 {
            paint(bp, app, Some(Dir::Down), false, false);
            assert_eq!(bp.focus.current, Some(opacity));
            assert_eq!(paint(bp, app, None, false, false).0, Some((true, true)));
        }
        assert!(paint(bp, app, None, false, true).1, "B must return to the Keyboard navigation rail");
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.settings.section, KEYBOARD);
        assert_eq!(bp.focus.current, Some(nav_id(KEYBOARD)));
        assert!(!quick_chat::is_editing(bp, ctx) && !bp.osk_open());
        assert!(!store_path.exists(), "unconfirmed interaction must not persist keyboard preferences");
    }

    #[test]
    fn w53_m29i_trigger_clicks_real_paint_activation_and_back_preserves_root() {
        use crate::bigpicture::Press;
        with_isolated_keyboard_host(|_, app, _dir| {
            let store_path = OskPreferences::default_store_path().expect("isolated store path");
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
            let trigger_id = Id::unique(("bp-set-row", KEYBOARD, "osk-trigger-clicks"));

            for (scale, dpr) in [(1.0_f32, 1.0_f32), (1.42, 1.42)] {
                let _ = std::fs::remove_file(&store_path);
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                // A new independently owned page for every scale/visit.
                // The host is already staged outside this construction.
                super::replay_host::with_stage("page", BigPicture::default, |bp| {
                    bp.active = true;
                    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                    bp.sync_skin_with_ctx(&ctx);
                    bp.open_settings_at(KEYBOARD, 1.0);
                    bp.settings.osk_prefs_loaded = true;
                    bp.settings.osk_prefs = OskPreferences { trigger_clicks: false, ..Default::default() };
                    publish_osk_prefs(&ctx, &bp.settings.osk_prefs);
                    bp.focus.current = Some(trigger_id);
                    bp.settings.last_focus = Some(trigger_id);

                    let mut now = 1.0;
                    let mut paint = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, focused: bool, a: bool| {
                        now += 0.1;
                        bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
                        let mut raw = egui::RawInput {
                            focused,
                            screen_rect: Some(screen),
                            time: Some(now),
                            ..Default::default()
                        };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                        let mut presses: Vec<_> = a.then_some((Press::A, false)).into_iter().collect();
                        let mut actions = Vec::new();
                        let mut out = ctx.run_ui(raw, |ui| {
                            let input = capture_settings_dropdown(bp, ui.ctx(), &mut presses, true, focused);
                            if input.blocks_background {
                                bp.focus.pause_frame();
                            } else {
                                bp.focus.begin(ui, None, presses.iter().any(|(p, _)| *p == Press::A));
                            }
                            presses.clear();
                            let mut f = make_frame(app, &mut actions, screen, scale, now);
                            page(bp, ui, &mut f);
                            draw_settings_dropdown(bp, ui, &mut f, screen, &input, |_| {});
                            bp.focus.end(&[nav_id(KEYBOARD)], crate::bigpicture::top_search_id());
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        actions
                    };

                    // Settle the real scroll aperture onto the trigger-clicks row before testing activation.
                    app.demo = true;
                    super::replay_host::boundary("first-frame", "begin");
                    let _ = paint(bp, app, true, false);
                    // paint returned only after consuming this Context's real textures.
                    super::replay_host::boundary("first-frame", "finished");
                    let settled = bp.scroller("rows").target;
                    bp.scroller("rows").pos = settled;
                    bp.focus.current = Some(trigger_id);
                    let _ = paint(bp, app, true, false);

                    // Demo paint + press must not write or consume the first genuine live press.
                    bp.focus.current = Some(trigger_id);
                    let demo_actions = paint(bp, app, true, true);
                    assert!(!bp.settings.osk_prefs.trigger_clicks && !store_path.exists());
                    assert!(demo_actions.iter().any(|a| matches!(a, Action::Toast(_))));

                    // Blocked/unfocused paint + press must not write.
                    app.demo = false;
                    bp.focus.current = Some(trigger_id);
                    let _ = paint(bp, app, false, true);
                    assert!(!bp.settings.osk_prefs.trigger_clicks && !store_path.exists());

                    // First genuine press on the live native root toggles and persists.
                    bp.focus.current = Some(trigger_id);
                    let _ = paint(bp, app, true, false);
                    bp.focus.current = Some(trigger_id);
                    let live_actions = paint(bp, app, true, true);
                    assert!(live_actions.is_empty());
                    assert!(bp.settings.osk_prefs.trigger_clicks);
                    let raw_saved = std::fs::read_to_string(&store_path).expect("confirmed save after live paint press");
                    assert!(confirms_trigger_readback(&raw_saved, &bp.settings.osk_prefs));

                    // B from the focused trigger row returns cleanly to the Keyboard rail and preserves exact root.
                    bp.focus.current = Some(trigger_id);
                    assert!(consume_active_settings_back(bp));
                    assert_eq!(bp.page(), Page::Settings);
                    assert_eq!(bp.settings.section, KEYBOARD);
                    assert_eq!(bp.focus.current, Some(nav_id(KEYBOARD)));
                    assert!(!bp.osk_open());
                });
                super::replay_host::boundary("page", "finished");
            }
        });
    }
}

#[cfg(test)]
mod w53_m29k_notify_policy_tests {
    use super::*;

    fn with_isolated_notif_scene(run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp, &mut BigPicture)) {
        const CHILD: &str = "AURORA_M29K_NOTIFY_POLICY_FIXTURE";
        const DONE: &str = "m29k-notify-policy-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().expect("isolated notification policy tempdir");
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                "--skip", "--no-auto-login",
            ])
            .env(CHILD, dir.path());
            #[cfg(target_os = "windows")]
            cmd.env("APPDATA", dir.path());
            #[cfg(not(target_os = "windows"))]
            cmd.env("XDG_CONFIG_HOME", dir.path());
            let out = cmd.output().expect("launch isolated notification policy fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            super::replay_host::report_stages(&out, DONE);
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap()
            .expect("private preview profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        super::replay_host::with_scene(&ctx, |app, bp| run(&ctx, app, bp));
        println!("{DONE}");
    }

    fn make_frame<'a>(
        app: &'a mut crate::app::SteamApp,
        actions: &'a mut Vec<Action>,
        view: Rect,
        scale: f32,
        now: f64,
    ) -> Frame<'a> {
        Frame {
            app,
            actions,
            t: ui::Theme::default(),
            s: scale,
            view,
            pad: 24.0,
            now,
            x: false,
            y: false,
            lt: false,
            rt: false,
            lb: false,
            rb: false,
            start: false,
            stick_scroll: 0.0,
        }
    }

    struct PaintedPickerText {
        pos: egui::Pos2,
        galley: std::sync::Arc<egui::Galley>,
        clip: Rect,
    }

    impl PaintedPickerText {
        // A galley's input text includes elided content; even laid-out glyphs
        // can be outside the list scissor. Count only whole, presented glyphs.
        fn visible_text(&self) -> String {
            self.galley.rows.iter().flat_map(|row| {
                let offset = self.pos.to_vec2() + row.pos.to_vec2();
                row.glyphs.iter().filter_map(move |g| {
                    self.clip.contains_rect(g.logical_rect().translate(offset)).then_some(g.chr)
                })
            }).collect()
        }
    }

    fn collect_text_shapes(shape: &egui::Shape, clip: Rect, out: &mut Vec<PaintedPickerText>) {
        match shape {
            egui::Shape::Text(text) => out.push(PaintedPickerText {
                pos: text.pos, galley: text.galley.clone(), clip,
            }),
            egui::Shape::Vec(shapes) => {
                for item in shapes { collect_text_shapes(item, clip, out); }
            }
            _ => {}
        }
    }

    #[test]
    fn w53_schedule_row_reads_the_saved_value_after_qam_fault_and_recovery() {
        with_isolated_notif_scene(|ctx, app, mut bp| {
            let root = client::store::preview_root().expect("disposable preview profile");
            assert_eq!(client::store::config_dir_for_read().as_path(), root);
            assert_eq!(client::store::config_dir().as_path(), root);
            let path = root.join(NOTIF_RULES_FILENAME);
            bp.active = true;
            apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(ctx);
            bp.open_settings_at(NOTIFICATIONS, 1.0);
            let bottom = Id::unique(("bp-set-row", NOTIFICATIONS, "notif-open-inbox"));
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut now = 1.0;
            for (lang, width, scale, saved) in [
                (i18n::Lang::English, 960.0, 1.0, PopupSchedule::Always),
                (i18n::Lang::SimplifiedChinese, 854.0, 1.3, PopupSchedule::OutsideGames),
                (i18n::Lang::English, 640.0, 1.5, PopupSchedule::Never),
            ] {
                crate::builtin::with_language(lang, || {
                    let mut pref = notif_rules::NotificationPolicy::default();
                    pref.corner = notif_rules::ToastCorner::TopRight;
                    pref.set_popup_schedule(saved);
                    let bytes = serde_json::to_vec(&pref).unwrap();
                    let mut flags = AppFlags { toast_messages: true, toast_notifications: true, ..Default::default() };
                    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 600.0));
                    let mut old_step: Option<StepAct> = None;
                    for phase in 0..4 {
                        if phase == 0 || phase == 3 {
                            std::fs::write(&path, &bytes).unwrap();
                            // A reopened section forces a new read without waiting for the cache TTL.
                            bp.settings.notif_policy_loaded = false;
                        } else if phase == 2 {
                            match saved {
                                PopupSchedule::Always => std::fs::rename(&path, root.join("missing-policy-backup")).unwrap(),
                                PopupSchedule::OutsideGames => std::fs::write(&path, b"{").unwrap(),
                                PopupSchedule::Never => {
                                    std::fs::rename(&path, root.join("unreadable-policy-backup")).unwrap();
                                    std::fs::create_dir(&path).unwrap();
                                }
                            }
                        }
                        if phase == 1 {
                            assert!(SharedNoticeFlag::Quiet.apply(&mut flags, false, false));
                        }
                        now += 0.25;
                        let raw = egui::RawInput { focused: true, time: Some(now), screen_rect: Some(view), ..Default::default() };
                        let first_frame = phase == 0 && saved == PopupSchedule::Always;
                        if first_frame { super::replay_host::boundary("first-frame", "begin"); }
                        let mut output = ctx.run_ui(raw, |ui| {
                            if phase == 1 {
                                // One frame away from Notifications; the next entry must not reuse the read.
                                ui.label("Quick Access");
                                return;
                            }
                            let mut actions = Vec::new();
                            let mut frame = make_frame(app, &mut actions, view, scale, now);
                            let rows = notification_rows(&mut bp, &mut frame, ui.ctx(), flags, false);
                            assert!(rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == "notif-open-inbox")));
                            let (value, lo, hi, step) = rows.into_iter().find_map(|row| match row {
                                Row::Choice { key, value, at_start, at_end, step, .. } if key == "notif-popup-schedule" =>
                                    Some((value, at_start, at_end, step)),
                                _ => None,
                            }).expect("the same schedule row stays in place");
                            if phase == 2 {
                                assert_eq!(value, t!("Unavailable"));
                                assert!(lo && hi && step.menu.is_none());
                                assert_eq!(bp.settings.notif_policy.popup_schedule(), PopupSchedule::Never);
                                assert_eq!(bp.settings.notif_policy.corner, pref.corner);
                                assert_eq!(bp.focus.current, Some(bottom), "failed read must not move the bottom bookmark");
                                (step.run)(&mut bp, &mut frame, ui.ctx(), ChoiceChange::Pick(1));
                                (old_step.take().unwrap().run)(&mut bp, &mut frame, ui.ctx(), ChoiceChange::Pick(0));
                                assert!(!bp.settings.listed_dropdown.is_open());
                            } else {
                                let index = PopupSchedule::ALL.iter().position(|s| *s == saved).unwrap();
                                assert_eq!(value, popup_schedule_label(saved));
                                assert_eq!(step.menu.as_ref().unwrap().selected, Some(index));
                                assert_eq!(bp.settings.notif_policy, pref);
                                if phase == 0 {
                                    bp.focus.current = Some(bottom);
                                    old_step = Some(step);
                                } else {
                                    // A menu built for one visit is not a write permit for a replacement visit.
                                    bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
                                    (step.run)(&mut bp, &mut frame, ui.ctx(), ChoiceChange::Pick((index + 1) % 3));
                                }
                            }
                            ui.label(value);
                        });
                        textures.finish(&mut output);
                        if first_frame { super::replay_host::boundary("first-frame", "finished"); }
                        if phase == 2 {
                            match saved {
                                PopupSchedule::Always => assert!(!path.exists(), "inherited activation recreated missing file"),
                                PopupSchedule::OutsideGames => assert_eq!(std::fs::read(&path).unwrap(), b"{"),
                                PopupSchedule::Never => {
                                    assert!(path.is_dir());
                                    std::fs::rename(&path, root.join("retired-directory-fixture")).unwrap();
                                }
                            }
                        } else {
                            assert_eq!(std::fs::read(&path).unwrap(), bytes, "view or stale input rewrote confirmed bytes");
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn w53_duplicate_licensed_game_picker_disambiguates_and_edits_exact_app() {
        use crate::bigpicture::Press;
        use client::{Event, Link};
        use egui::{Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        with_isolated_notif_scene(|ctx, app, mut bp| {
            let mut textures = crate::test_textures::FrameTextures::default();
            const OWNER: model::SteamId = 76561198000000077;
            const SHARED_TITLE: &str =
                "Chronicle of the Distant Horizon: Definitive Remastered Edition";
            const UNIQUE_TITLE: &str = "Solo Signal";
            let label_1001 = format!("#1001 \u{00b7} {SHARED_TITLE}");
            let label_2002 = format!("#2002 \u{00b7} {SHARED_TITLE}");

            app.state.apply(&Event::LoggedIn { steam_id: OWNER, account: "fixture".into() });
            app.state.apply(&Event::Link(Link::Online));
            app.state.apply(&Event::LaunchEpoch { owner: OWNER, epoch: 1 });

            let owned = |app_id: model::AppId, name: &str, kind: &str| model::OwnedApp {
                app_id,
                name: name.into(),
                kind: kind.into(),
                ..Default::default()
            };
            let publish_licenses = |state: &mut client::State, turn: u64, ids: &[model::AppId]| {
                state.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
                    owner: OWNER,
                    epoch: 1,
                    turn,
                    apps: None,
                }));
                state.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
                    owner: OWNER,
                    epoch: 1,
                    turn,
                    apps: Some(std::sync::Arc::new(ids.iter().copied().collect())),
                }));
            };

            // Source order A: higher AppId first, plus an unlicensed duplicate and a duplicate tool.
            app.state.apply(&Event::Apps(vec![
                owned(2002, SHARED_TITLE, "game"),
                owned(3003, UNIQUE_TITLE, "game"),
                owned(1001, SHARED_TITLE, "game"),
                owned(4004, SHARED_TITLE, "tool"),
                owned(5005, SHARED_TITLE, "game"),
            ]));
            publish_licenses(&mut app.state, 1, &[2002, 3003, 1001, 4004]);

            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 600.0));
            let flags = AppFlags { toast_notifications: true, toast_messages: true, ..Default::default() };
            bp.active = true;
            apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(ctx);
            bp.open_settings_at(NOTIFICATIONS, 1.0);
            notif_rules::invalidate_live_policy_readback();

            let expected_entries = vec![
                ("none".to_owned(), t!("Choose a game").to_owned()),
                ("app:1001".to_owned(), label_1001.clone()),
                ("app:2002".to_owned(), label_2002.clone()),
                ("app:3003".to_owned(), UNIQUE_TITLE.to_owned()),
            ];

            let mut now = 1.0;
            let inspect_rows = |bp: &BigPicture, app: &mut crate::app::SteamApp, now: f64| -> Vec<Row> {
                let mut actions = Vec::new();
                let f = make_frame(app, &mut actions, screen, 1.0, now);
                let (_, _, observation) = notif_rules::live_policy_observation();
                notification_app_rows(bp, &f, ctx, observation.as_ref(), flags)
            };

            let take_game_row = |rows: Vec<Row>| -> (String, StepAct) {
                rows.into_iter()
                    .find_map(|row| match row {
                        Row::Choice { key, value, step, .. } if key == "notif-game" => Some((value, step)),
                        _ => None,
                    })
                    .expect("notif-game choice row")
            };

            // The disposable child starts with a demo client and profile; keep
            // both isolated, but exercise the live UI gate with synthetic state.
            let preview = client::store::preview_root().expect("isolated preview root");
            assert_eq!(client::store::config_dir_for_read().as_path(), preview);
            assert_eq!(client::store::config_dir().as_path(), preview);
            assert!(app.demo);
            assert_eq!(app.notification_app_owner(), None, "demo never grants a per-game write");
            assert!(inspect_rows(&bp, app, now).iter().all(|row| !matches!(
                row, Row::Choice { key, .. } if key == "notif-game"
            )));
            app.demo = false;
            assert_eq!(app.notification_app_owner(), Some(OWNER));

            // Verify stable sort, duplicate-only disambiguation, and license/kind filtering.
            let (value_a, step_a) = take_game_row(inspect_rows(&bp, app, now));
            assert_eq!(value_a, t!("Choose a game"));
            let menu_a = step_a.menu.expect("notif-game menu");
            assert_eq!(menu_a.selected, Some(0));
            assert_eq!(menu_a.entries, expected_entries);

            // Reverse source order: labels and sort order remain identical.
            app.state.apply(&Event::Apps(vec![
                owned(1001, SHARED_TITLE, "game"),
                owned(3003, UNIQUE_TITLE, "game"),
                owned(2002, SHARED_TITLE, "game"),
                owned(4004, SHARED_TITLE, "tool"),
                owned(5005, SHARED_TITLE, "game"),
            ]));
            let (value_b, step_b) = take_game_row(inspect_rows(&bp, app, now));
            assert_eq!(value_b, t!("Choose a game"));
            assert_eq!(step_b.menu.expect("reversed menu").entries, expected_entries);

            // Drive real ListedDropdown for controller and touch selection.
            let game_row_id = Id::unique(("bp-set-row", NOTIFICATIONS, "notif-game"));
            let drive_picker = |textures: &mut crate::test_textures::FrameTextures, bp: &mut BigPicture,
                                app: &mut crate::app::SteamApp,
                                viewport: Rect,
                                clock: &mut f64,
                                open: bool,
                                mut presses: Vec<(Press, bool)>,
                                events: Vec<egui::Event>|
             -> (Option<usize>, Vec<PaintedPickerText>) {
                *clock += 0.25;
                let frame_time = *clock;
                let mut picked = None;
                let raw = egui::RawInput {
                    focused: true,
                    screen_rect: Some(viewport),
                    time: Some(frame_time),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    let input = capture_settings_dropdown(bp, ui.ctx(), &mut presses, true, true);
                    let mut actions = Vec::new();
                    let mut f = make_frame(app, &mut actions, viewport, 1.0, frame_time);
                    let (_, _, observation) = notif_rules::live_policy_observation();
                    let rows = notification_app_rows(bp, &f, ui.ctx(), observation.as_ref(), flags);
                    let Row::Choice { label, value, step, .. } = rows
                        .into_iter()
                        .find(|row| matches!(row, Row::Choice { key, .. } if key == "notif-game"))
                        .expect("notif-game row")
                    else {
                        unreachable!()
                    };
                    route_listed_setting_row(bp, ui.ctx(), game_row_id, &label, &value, true, open, step);
                    if let Some((section, row, pick)) =
                        bp.settings.listed_dropdown.draw(ui, viewport, 1.0, &input, None)
                    {
                        restore_listed_choice(bp, section, row);
                        assert_eq!((section, row), (NOTIFICATIONS, game_row_id));
                        if let Some((step, index)) = pick {
                            (step.run)(bp, &mut f, ui.ctx(), ChoiceChange::Pick(index));
                            picked = Some(index);
                        }
                    }
                    assert!(actions.is_empty());
                });
                textures.finish(&mut out);
                let mut texts = Vec::new();
                for clipped in &out.shapes {
                    collect_text_shapes(&clipped.shape, clipped.clip_rect, &mut texts);
                }
                (picked, texts)
            };

            // Controller path selects AppId 1001.
            super::replay_host::boundary("first-frame", "begin");
            assert_eq!(drive_picker(&mut textures, &mut bp, app, screen, &mut now, true, vec![], vec![]).0, None);
            super::replay_host::boundary("first-frame", "finished");
            assert!(bp.settings.listed_dropdown.is_open());
            assert_eq!(drive_picker(&mut textures, &mut bp, app, screen, &mut now, false, vec![], vec![]).0, None);
            assert_eq!(
                drive_picker(&mut textures, &mut bp, app, screen, &mut now, false, vec![(Press::Move(Dir::Down), false)], vec![]).0,
                None
            );
            assert_eq!(
                drive_picker(&mut textures, &mut bp, app, screen, &mut now, false, vec![(Press::A, false)], vec![]).0,
                Some(1)
            );
            let (selected_val, selected_step) = take_game_row(inspect_rows(&bp, app, now));
            assert_eq!(selected_val, label_1001);
            let selected_menu = selected_step.menu.unwrap();
            assert_eq!(selected_menu.selected, Some(1));
            assert_eq!(selected_menu.entries[1], ("app:1001".to_owned(), label_1001.clone()));

            // Touch path selects distinct AppId 2002.
            assert_eq!(drive_picker(&mut textures, &mut bp, app, screen, &mut now, true, vec![], vec![]).0, None);
            let (picked_open, texts) = drive_picker(&mut textures, &mut bp, app, screen, &mut now, false, vec![], vec![]);
            assert_eq!(picked_open, None);
            let option_2002 = texts.iter().find(|t| t.galley.text() == label_2002)
                .expect("painted #2002 option in dropdown");
            let tap_2002 = pos2(option_2002.pos.x + 8.0, option_2002.pos.y + option_2002.galley.size().y * 0.5);
            assert!(option_2002.clip.contains(tap_2002), "tap must hit the actually painted row");
            let touch_events = |phase: TouchPhase, pos: egui::Pos2| {
                vec![
                    egui::Event::Touch {
                        device_id: TouchDeviceId(1),
                        id: TouchId(1),
                        phase,
                        pos,
                        force: None,
                    },
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: phase == TouchPhase::Start,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            assert_eq!(
                drive_picker(&mut textures, &mut bp, app, screen, &mut now, false, vec![], touch_events(TouchPhase::Start, tap_2002)).0,
                None
            );
            assert_eq!(
                drive_picker(&mut textures, &mut bp, app, screen, &mut now, false, vec![], touch_events(TouchPhase::End, tap_2002)).0,
                Some(2)
            );
            let (touch_val, touch_step) = take_game_row(inspect_rows(&bp, app, now));
            assert_eq!(touch_val, label_2002);
            let touch_menu = touch_step.menu.unwrap();
            assert_eq!(touch_menu.selected, Some(2));
            assert_eq!(touch_menu.entries[2], ("app:2002".to_owned(), label_2002.clone()));

            // Edit AppCell for chosen AppId 2002 only; AppId 1001 and 3003 stay untouched.
            let rows_2002 = inspect_rows(&bp, app, now);
            let Row::Choice { step: popup_step, .. } = rows_2002
                .into_iter()
                .find(|row| matches!(row, Row::Choice { key, .. } if key == "notif-game-popup"))
                .expect("notif-game-popup row for selected game")
            else {
                unreachable!()
            };
            {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, screen, 1.0, now);
                (popup_step.run)(&mut bp, &mut f, ctx, ChoiceChange::Pick(1));
                assert!(actions.is_empty(), "durable per-game write must succeed without error toast");
            }
            let key_1001 = AppNotificationKey::new(OWNER, 1001).unwrap();
            let key_2002 = AppNotificationKey::new(OWNER, 2002).unwrap();
            let key_3003 = AppNotificationKey::new(OWNER, 3003).unwrap();
            let saved = load_notif_policy_from_disk().expect("persisted per-game policy");
            assert_eq!(saved.app_cell_value(key_2002, EventCategory::AchievementUnlocked, Channel::Popup), Some(false));
            assert_eq!(saved.app_cell_value(key_1001, EventCategory::AchievementUnlocked, Channel::Popup), None);
            assert_eq!(saved.app_cell_value(key_3003, EventCategory::AchievementUnlocked, Channel::Popup), None);

            // Capture an old-visit step before leaving Settings, then re-enter and verify agreement + visit gate.
            let (_, stale_game_step) = take_game_row(inspect_rows(&bp, app, now));
            now += 0.5;
            bp.back(now);
            now += 0.5;
            bp.open_settings_at(NOTIFICATIONS, now);
            {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, screen, 1.0, now);
                (stale_game_step.run)(&mut bp, &mut f, ctx, ChoiceChange::Pick(1));
            }
            let (reentered_val, reentered_step) = take_game_row(inspect_rows(&bp, app, now));
            assert_eq!(reentered_val, t!("Choose a game"), "old visit step must not mutate new visit");
            assert_eq!(reentered_step.menu.as_ref().unwrap().selected, Some(0));
            {
                let mut actions = Vec::new();
                let mut f = make_frame(app, &mut actions, screen, 1.0, now);
                (reentered_step.run)(&mut bp, &mut f, ctx, ChoiceChange::Pick(2));
            }
            let reentered_rows = inspect_rows(&bp, app, now);
            assert!(reentered_rows.iter().any(|row| matches!(
                row,
                Row::Choice { key, value, .. } if key == "notif-game-popup" && value == t!("Off")
            )));
            let (re_val, re_step) = take_game_row(reentered_rows);
            let re_menu = re_step.menu.unwrap();
            assert_eq!(re_val, label_2002);
            assert_eq!(re_menu.selected, Some(2));
            assert_eq!(re_menu.entries[2].1, re_val);

            // A tall, narrow list has room to wrap the titles. Keep this real
            // case as well as the height-constrained one that must elide them.
            let wrap_screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(260.0, 360.0));
            assert_eq!(drive_picker(&mut textures, &mut bp, app, wrap_screen, &mut now, true, vec![], vec![]).0, None);
            assert_eq!(drive_picker(&mut textures, &mut bp, app, wrap_screen, &mut now, false, vec![], vec![]).0, None);
            for (dir, label, prefix) in [(Dir::Up, &label_1001, "#1001"), (Dir::Down, &label_2002, "#2002")] {
                let (picked, texts) = drive_picker(&mut textures, &mut bp, app, wrap_screen,
                    &mut now, false, vec![(Press::Move(dir), false)], vec![]);
                assert_eq!(picked, None);
                let text = texts.iter().find(|t| t.galley.text() == label).expect("wrapped app option");
                assert!(text.galley.rows.len() > 1 && text.visible_text().starts_with(prefix));
            }

            // The searchable Settings picker has no header and uses all available
            // rows. The 150 pt view can fit the entire title in six lines. Keep
            // that refit and then constrain the same list to force real elision.
            let refit = Rect::from_min_size(egui::Pos2::ZERO, vec2(192.0, 150.0));
            let (picked, texts) = drive_picker(&mut textures, &mut bp, app, refit, &mut now, false,
                vec![(Press::A, false)], vec![]);
            assert_eq!(picked, None, "old confirm cannot survive the refit");
            let active = texts.iter().find(|t| t.galley.text() == label_2002)
                .expect("selected app still visible after refit");
            assert!(active.galley.rows.len() > 1 && active.visible_text().starts_with("#2002"));
            let narrow_screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(192.0, 106.0));
            assert_eq!(drive_picker(&mut textures, &mut bp, app, narrow_screen, &mut now, false,
                vec![(Press::A, false)], vec![]).0, None, "old confirm cannot survive the refit");
            let mut witnesses = Vec::new();
            for (dir, label, prefix) in [(Dir::Up, &label_1001, "#1001"), (Dir::Down, &label_2002, "#2002")] {
                let (picked, texts) = drive_picker(&mut textures, &mut bp, app, narrow_screen,
                    &mut now, false, vec![(Press::Move(dir), false)], vec![]);
                assert_eq!(picked, None, "revealing another app does not select it");
                let text = texts.iter().find(|t| t.galley.text() == label).expect("requested app row actually painted");
                let shown = text.visible_text();
                assert!(text.galley.elided && shown.contains('…'), "narrow dropdown must genuinely exercise elision");
                assert!(shown.starts_with(prefix), "AppID must survive the actual row clip: {shown}");
                assert!(narrow_screen.contains_rect(text.clip));
                // Same complete source label and Galley, but a scissor that
                // hides the first glyph must no longer certify the AppID.
                let mut hidden = PaintedPickerText { pos: text.pos, galley: text.galley.clone(), clip: text.clip };
                let first = &text.galley.rows[0];
                hidden.clip.min.x = text.pos.x + first.pos.x + first.glyphs[0].logical_rect().right();
                assert!(!hidden.visible_text().starts_with(prefix));
                witnesses.push(shown);
            }
            assert_ne!(witnesses[0], witnesses[1]);
            let _ = bp.settings.listed_dropdown.close(ctx);

            for (box_width, text_pct) in [(160.0_f32, 100u8), (250.0_f32, 150u8)] {
                now += 0.25;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        focused: true,
                        screen_rect: Some(screen),
                        time: Some(now),
                        ..Default::default()
                    },
                    |ui| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                            ui.ctx(),
                            text_pct,
                        );
                        let p = ui.painter();
                        paint_settings_dropdown_box(
                            p,
                            Rect::from_min_size(pos2(20.0, 20.0), vec2(box_width, 40.0)),
                            &label_1001,
                            false,
                            1.0,
                        );
                        paint_settings_dropdown_box(
                            p,
                            Rect::from_min_size(pos2(20.0, 80.0), vec2(box_width, 40.0)),
                            &label_2002,
                            false,
                            1.0,
                        );
                    },
                );
                textures.finish(&mut out);
                let mut texts = Vec::new();
                for clipped in &out.shapes {
                    collect_text_shapes(&clipped.shape, clipped.clip_rect, &mut texts);
                }
                let shown_1001 = texts
                    .iter()
                    .find(|text| text.galley.text() == label_1001)
                    .map(|text| (text.galley.elided, text.visible_text()))
                    .expect("narrow selector #1001");
                let shown_2002 = texts
                    .iter()
                    .find(|text| text.galley.text() == label_2002)
                    .map(|text| (text.galley.elided, text.visible_text()))
                    .expect("narrow selector #2002");
                assert!(shown_1001.0 && shown_2002.0, "narrow selector box must elide long title");
                assert_ne!(shown_1001.1, shown_2002.1);
                assert!(shown_1001.1.contains("#1001") && shown_2002.1.contains("#2002"));
            }

            // Withdraw one duplicate (1001): remaining 2002 drops the duplicate prefix and keeps its saved AppCell.
            publish_licenses(&mut app.state, 2, &[2002, 3003]);
            let after_withdraw_rows = inspect_rows(&bp, app, now + 0.5);
            assert!(after_withdraw_rows.iter().any(|row| matches!(
                row,
                Row::Choice { key, value, .. } if key == "notif-game-popup" && value == t!("Off")
            )));
            let (single_val, single_step) = take_game_row(after_withdraw_rows);
            let single_menu = single_step.menu.unwrap();
            assert_eq!(single_val, SHARED_TITLE);
            assert_eq!(single_menu.selected, Some(1));
            assert_eq!(
                single_menu.entries,
                vec![
                    ("none".to_owned(), t!("Choose a game").to_owned()),
                    ("app:2002".to_owned(), SHARED_TITLE.to_owned()),
                    ("app:3003".to_owned(), UNIQUE_TITLE.to_owned()),
                ]
            );

            // Withdraw the currently selected game (2002): selection falls back cleanly to no-selection.
            publish_licenses(&mut app.state, 3, &[3003]);
            let retired_rows = inspect_rows(&bp, app, now + 1.0);
            assert!(!retired_rows.iter().any(|row| matches!(
                row,
                Row::Choice { key, .. } if key == "notif-game-popup"
            )));
            let (retired_val, retired_step) = take_game_row(retired_rows);
            assert_eq!(retired_val, t!("Choose a game"));
            assert_eq!(retired_step.menu.unwrap().selected, Some(0));
            app.demo = true;
        });
    }

    #[test]
    fn w53_notification_capacity_exhaustion_reports_actionable_feedback_and_allows_reset() {
        use notif_rules::PolicyWriteError::*;

        let saved_state = NOTIF_FILE_STATE.get();
        for lang in i18n::Lang::ALL {
            let full_msg = notif_write_problem_for_lang(TooLarge, lang);
            assert!(!full_msg.trim().is_empty());
            for other in [ScopeChanged, Conflict, Invalid, Failed] {
                assert_ne!(
                    full_msg,
                    notif_write_problem_for_lang(other, lang),
                    "{lang:?}: TooLarge must be distinct from {other:?}"
                );
            }
        }

        let mut current = notif_rules::NotificationPolicy::default();
        let before = current.clone();
        NOTIF_FILE_STATE.set((NotifRead::Saved, None));
        let toast = finish_notif_change(&mut current, Err(TooLarge));
        assert!(matches!(toast, Some(Action::Toast(msg)) if msg == notif_write_problem(TooLarge)));
        assert_eq!(current, before);
        assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Saved, Some(TooLarge)));

        let mut shrunk = before.clone();
        assert!(shrunk.toggle_cell(EventCategory::FriendOnline, Channel::Popup));
        assert!(finish_notif_change(&mut current, Ok(shrunk.clone())).is_none());
        assert_eq!(current, shrunk);
        assert_eq!(NOTIF_FILE_STATE.get(), (NotifRead::Saved, None));
        NOTIF_FILE_STATE.set(saved_state);
    }
}

#[cfg(test)]
mod m51u_alert_page_regressions {
    use super::*;
    use crate::test_textures::FrameTextures;
    use crate::bigpicture::focus::Hit;
    use egui::{Event, Modifiers, PointerButton, Rect, Sense, pos2, vec2};

    fn scope(in_game: bool, visit: u64) -> NotifUiScope {
        NotifUiScope { owner: 7, login_epoch: 2, logged_in: true, online: true,
            visit, entered_at: visit, in_game }
    }

    fn rows(removed: bool) -> Vec<Row> {
        let mut rows = vec![
            toggle("notif-sound", "Play sounds", "", false, act(|_,_,_| {})),
            toggle("notif-steam", "Steam notifications", "", false, act(|_,_,_| {})),
        ];
        if !removed {
            rows.insert(1, Row::Info { label: "Client notifications".into(), value: String::new() });
        }
        rows
    }

    #[test]
    fn m51u_alert_old_touch_cannot_cross_route_or_group_or_scale_at_same_row_id() {
        use dropdowns::W21BodyActivation;
        for scenario in 0..10 {
            let touch = scenario >= 5;
            let transition = scenario % 5;
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0,0.0), vec2(680.0,500.0));
            let rect = Rect::from_min_size(pos2(100.0,100.0), vec2(320.0,60.0));
            let id = Id::unique(("bp-set-row", NOTIFICATIONS, "notif-sound"));
            let center = rect.center();
            let edge = |pressed| {
                let mut events = Vec::new();
                if touch {
                    events.push(Event::Touch {
                        device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                        phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                        pos: center, force: None,
                    });
                }
                events.push(Event::PointerButton { pos:center, button:PointerButton::Primary,
                    pressed, modifiers:Modifiers::NONE });
                events
            };
            let mut frame = |changed: bool, events:Vec<Event>| {
                let mut result = (false,false);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), focused:true,
                    events, ..Default::default() }, |ui| {
                    let layout = notif_layout_identity(&rows(changed && transition == 1),
                        if changed && transition == 2 { screen.shrink2(vec2(25.0,0.0)) } else { screen },
                        screen, 1.0, 1.0, if changed && transition == 3 { 150 } else { 100 },
                        !(changed && transition == 0), "english");
                    let presentation = NotifPresentation {
                        scope:scope(changed && transition == 0, if changed && transition == 4 { 2 } else { 1 }), layout };
                    let ready = observe_notif_presentation(ui.ctx(),presentation,
                        notif_contact_neutral(ui.ctx(),false),true);
                    let response = ui.interact(rect,id,Sense::click());
                    let hit = Hit { focused:true, activated:response.clicked(), glow:0.0,
                        response:Some(response) };
                    // Exact native ordinary Settings contact gate; same row
                    // ID/rect deliberately stays identical after projection.
                    let body = dropdowns::W21BodyInput { native:true,active:true,scrolling:false,
                        direction:None,clip:screen,reveal:std::cell::Cell::new(None) };
                    let pressed = body.activate(ui,id,&hit,rect,None) == W21BodyActivation::Pointer;
                    result = (pressed, pressed && ready);
                    ui.painter().rect_filled(rect,0.0,egui::Color32::WHITE);
                });
                textures.finish(&mut out);
                result
            };
            assert_eq!(frame(false,vec![]),(false,false));
            assert_eq!(frame(false,vec![Event::PointerMoved(center)]),(false,false));
            assert_eq!(frame(false,edge(true)),(false,false));
            assert_eq!(frame(true,vec![]),(false,false));
            assert_eq!(frame(true,edge(false)),(true,false),
                "ordinary same-geometry release is not a freshly armed notification action");
            assert_eq!(frame(true,vec![]),(false,false));
            assert_eq!(frame(true,edge(true)),(false,false));
            assert_eq!(frame(true,edge(false)),(true,true),"new genuine click is accepted");
        }
    }

    #[test]
    fn m51u_alert_reentry_controller_confirmation_requires_adjacent_neutral() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut frame = |in_view, in_game, visit, confirm, events:Vec<Event>| {
            let mut ready = None;
            let mut out = ctx.run_ui(egui::RawInput{focused:true,events,..Default::default()},|ui| {
                ui.label("Notification fixture");
                if in_view {
                    let presentation = NotifPresentation{ scope:scope(in_game,visit), layout:Id::unique("same controls") };
                    ready=Some(observe_notif_presentation(ui.ctx(),presentation,
                        notif_contact_neutral(ui.ctx(),confirm),true));
                }
            });
            textures.finish(&mut out);
            ready
        };
        assert_eq!(frame(true,false,1,false,vec![]),Some(false));
        assert_eq!(frame(true,false,1,true,vec![]),Some(true)); // independent new pad A edge after quiet
        assert_eq!(frame(true,true,1,true,vec![]),Some(false));
        assert_eq!(frame(true,true,1,true,vec![]),Some(false)); // repeated old edge
        assert_eq!(frame(true,true,1,false,vec![Event::PointerGone]),Some(false));
        assert_eq!(frame(true,true,1,false,vec![]),Some(false)); // quiet arming paint
        assert_eq!(frame(true,true,1,true,vec![]),Some(true));
        assert_eq!(frame(false,true,1,false,vec![]),None);
        assert_eq!(frame(true,true,2,true,vec![]),Some(false));
        assert_eq!(frame(true,true,2,false,vec![]),Some(false));
        assert_eq!(frame(true,true,2,true,vec![]),Some(true));
    }
}
