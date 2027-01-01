//! In-Game local settings, no capture, network, global key or device hook.
use super::host::*;
use crate::app::{ScreenshotUiScope, ScreenshotUiView};

#[path = "in_game/hotkeys.rs"]
mod hotkeys;
#[path = "in_game/network_privacy.rs"]
mod network_privacy;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditAccess {
    Unavailable,
    Busy,
    Ready(ScreenshotUiScope),
}

impl EditAccess {
    fn resolve(owner: Option<ScreenshotUiScope>, demo: bool, exiting: bool,
        playing: bool, launching: bool) -> Self
    {
        match owner.filter(|_| !demo && !exiting) {
            None => Self::Unavailable,
            Some(_) if playing || launching => Self::Busy,
            Some(owner) => Self::Ready(owner),
        }
    }

    fn current(app: &crate::app::SteamApp) -> Self {
        Self::resolve(ScreenshotUiScope::current(&app.state), app.demo, app.exiting,
            app.state.playing.is_some(), app.state.launching.is_some())
    }

    fn owner(self) -> Option<ScreenshotUiScope> {
        match self {
            Self::Ready(owner) => Some(owner),
            _ => None,
        }
    }

    fn card(self, caption: (String, bool)) -> (String, bool) {
        match self {
            // The lookup without a verified owner returns built-in defaults.
            // Never present those as this session's bindings.
            Self::Unavailable => (t!("Unavailable").into(), false),
            Self::Busy => (t!("Busy").into(), false),
            Self::Ready(_) => caption,
        }
    }
}

pub(super) fn hotkey_card_value(app: &crate::app::SteamApp, key: &str) -> Option<(String,bool)> {
    // Keep the original card identity as it becomes available again. The
    // paint/dispatch face must not advertise a visit that cannot open.
    hotkeys::card_value(app, key).map(|caption| EditAccess::current(app).card(caption))
}
// A saved shortcut is readback, not a promise that this visit can edit it.
// Reuse the same scope as begin_row rather than granting a second UI route.
pub(super) fn hotkey_card_in_visit(
    bp: &BigPicture,
    f: &Frame,
    ctx: &egui::Context,
    key: &str,
) -> Option<(String, bool)> {
    let (caption, available) = hotkey_card_value(f.app, key)?;
    let recording = matches!(key, hotkeys::MANUAL | hotkeys::RECENT);
    Some((caption, available && (!recording || Visit::current(bp, f, ctx).is_some())))
}

fn recording_hotkey_view(app: &crate::app::SteamApp, viewer: Option<u64>) -> Option<crate::app::MenuChordView> {
    if app.demo || app.exiting || app.recording_private_surface()
        || !crate::offline_ui::matches_session(&app.state, viewer)
    {
        return None;
    }
    let scope = ScreenshotUiScope::current(&app.state)?;
    Some(app.prefs.menu_chord_view(Some(scope)))
}

// The recording page is read-only: it uses the same committed captions as the
// editor and never calls request_menu_chords or grants a recording ticket.
impl crate::bigpicture::settings::SettingsPageLayout {
    pub(in crate::bigpicture::settings) fn append_recording_bindings(rows: &mut Vec<Row>, app: &crate::app::SteamApp,
        viewer: Option<u64>, show: bool)
    {
        if !show { return; }
        let Some(view) = recording_hotkey_view(app, viewer) else { return; };
        rows.push(hotkeys::recording_binding_row(&view));
    }

    // Properties shares the same authenticated read-only projection via the
    // settings host, not the physical file path of this nested path module.
    pub(in crate::bigpicture::settings) fn recording_property_hotkey_info(
        app: &crate::app::SteamApp,
        viewer: Option<u64>,
        mode: crate::bigpicture::system::recording::RecordingMode,
    ) -> Option<(String, String)> {
        let view = recording_hotkey_view(app, viewer)?;
        hotkeys::recording_property_hotkey_row(&view, mode)
    }

    pub(in crate::bigpicture::settings) fn recording_property_recent_shortcut(
        app: &crate::app::SteamApp,
        viewer: Option<u64>,
    ) -> Option<String> {
        let view = recording_hotkey_view(app, viewer)?;
        hotkeys::recording_recent_shortcut_label(&view)
    }
}

// The recording page links to the *existing* editor, never a second
// editor or recording command. All stages remain scoped to the same owner,
// page and root viewport.
pub(super) const RECORDING_HOTKEY_LINK: &str = "recording-configure-hotkeys";

fn route_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<RecordingHotkeyRoute> {
    if !bp.active || !bp.is_steam_skin() || bp.in_game() || bp.page() != Page::Settings
        || ctx.viewport_id() != egui::ViewportId::ROOT
        || !crate::bigpicture::handoff::focused(ctx)
        || bp.pin_modal_open() || bp.is_lock_screen_active()
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || bp.menu.is_some() || bp.quick_access.is_some()
        || f.app.overlay.is_visible() || f.app.recording_private_surface()
        || f.app.recording_ui.has_review() || f.app.recording_ui.awaiting_return()
        || !listed_dropdown_root(bp)
    { return None; }
    Some(RecordingHotkeyRoute { owner: EditAccess::current(f.app).owner()?,
        visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(), viewport: ctx.viewport_id(),
        stage: RecordingHotkeyStage::Reveal })
}

fn same_route(route: RecordingHotkeyRoute, scope: Option<RecordingHotkeyRoute>) -> bool {
    scope.is_some_and(|scope| RecordingHotkeyRoute { stage: scope.stage, ..route } == scope)
}

fn route_row_id(section: usize, key: &str) -> Id { Id::unique(("bp-set-row", section, key)) }

pub(super) fn recording_hotkey_rows() -> [Id; 2] {
    [route_row_id(OVERLAY, hotkeys::MANUAL), route_row_id(OVERLAY, hotkeys::RECENT)]
}

fn fence_route_input(bp: &mut BigPicture) {
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.settings.pending_step = None;
    bp.settings.rows_paused = None;
}

fn switch_route_section(bp: &mut BigPicture, section: usize) {
    bp.settings.open_at(section);
    bp.settings.root_rendered = false;
    bp.settings.root_row_ids.clear();
    bp.settings.choice_ids.clear();
    bp.settings.choice_can_step_left.clear();
    fence_route_input(bp);
    focus_current_section_rail(bp);
    let sc = bp.scroller("rows");
    sc.pos = 0.0;
    sc.target = 0.0;
}


#[derive(Clone, Copy)]
struct RecordingHotkeyReturn {
    route: RecordingHotkeyRoute,
    scroll: (f32, f32),
    // Only a Back that observes the scoped save pending may arm this.
    waiting_frame: Option<u64>,
}

fn hotkey_return(ctx: &egui::Context) -> Option<RecordingHotkeyReturn> {
    let id = Id::unique("bp-recording-hotkey-return");
    ctx.data(|d| d.get_temp(id))
}

fn store_hotkey_return(ctx: &egui::Context, value: Option<RecordingHotkeyReturn>) {
    let id = Id::unique("bp-recording-hotkey-return");
    ctx.data_mut(|d| match value {
        Some(value) => { d.insert_temp(id, value); }
        None => { d.remove::<RecordingHotkeyReturn>(id); }
    });
}

fn return_input_changed(events: &[egui::Event]) -> bool {
    events.iter().any(|event| matches!(event,
        egui::Event::Key { pressed: true, .. } | egui::Event::PointerMoved(_)
        | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. }
        | egui::Event::Touch { .. } | egui::Event::WindowFocused(false)))
}

fn waiting_hotkey_return_is_current(returned: RecordingHotkeyReturn, bp: &BigPicture,
    f: &Frame, ctx: &egui::Context) -> bool
{
    let rail = nav_id(GAME_RECORDING);
    bp.settings.section == GAME_RECORDING
        && same_route(returned.route, route_scope(bp, f, ctx))
        && returned.waiting_frame.and_then(|frame| ctx.cumulative_frame_nr().checked_sub(frame))
            .is_some_and(|age| age <= 1)
        && bp.focus.current == Some(rail) && bp.settings.last_focus == Some(rail)
        && bp.focus.last_dir.is_none() && !bp.focus.controller_press_on(rail)
        && f.stick_scroll == 0.0 && !f.lt && !f.rt && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx)
        && !crate::bigpicture::input::menu_chords::modal_fenced(ctx)
        && !ctx.input(|i| return_input_changed(&i.events))
}

pub(super) fn append_recording_hotkey_link(rows: &mut Vec<Row>, bp: &BigPicture, f: &Frame,
    ctx: &egui::Context)
{
    if bp.in_game() { return; }
    let label = format!("{} · {}", t!("Game Recording"), t!("Hotkeys"));
    let scope = route_scope(bp, f, ctx).filter(|scope| bp.settings.section == GAME_RECORDING
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && !f.app.prefs.menu_chord_view(Some(scope.owner)).pending);
    let Some(scope) = scope else {
        rows.push(Row::Info { label, value: match EditAccess::current(f.app) {
            EditAccess::Busy => t!("Busy").into(),
            EditAccess::Ready(owner) if f.app.prefs.menu_chord_view(Some(owner)).pending => t!("Pending").into(),
            _ => t!("Unavailable").into(),
        }});
        return;
    };
    let frame = ctx.cumulative_frame_nr();
    rows.push(action_row(RECORDING_HOTKEY_LINK, "", &label, act(move |bp, f, ctx| {
        if bp.settings.section != GAME_RECORDING || ctx.cumulative_frame_nr() != frame
            || ctx.current_pass_index() != 0 || ctx.will_discard()
            || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
            || crate::bigpicture::input::menu_chords::modal_fenced(ctx)
            || !bp.w21_settings_body_confirm_scope()
            || bp.focus.current != Some(route_row_id(GAME_RECORDING, RECORDING_HOTKEY_LINK))
            || !bp.settings.root_row_ids.contains(&route_row_id(GAME_RECORDING, RECORDING_HOTKEY_LINK))
            || !same_route(scope, route_scope(bp, f, ctx))
            || f.app.prefs.menu_chord_view(Some(scope.owner)).pending
        { return; }
        let sc = bp.scroller("rows");
        let origin = RecordingHotkeyReturn {
            route: scope, scroll: (sc.pos, sc.target), waiting_frame: None,
        };
        store_hotkey_return(ctx, Some(origin));
        switch_route_section(bp, OVERLAY);
        bp.settings.recording_hotkey_route = Some(scope);
        ctx.request_repaint();
    })));
}

// Context-free B can only request a return for the exact live page visit.
// The next actual paint rechecks the owner and source row before restoring.
pub(super) fn queue_recording_hotkey_back(bp: &mut BigPicture) -> bool {
    let Some(mut route) = bp.settings.recording_hotkey_route else { return false; };
    if bp.page() != Page::Settings || bp.in_game() || bp.settings.section != OVERLAY
        || route.visit != bp.page_focus_epoch || route.opened != bp.page_since.to_bits()
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
    { bp.settings.recording_hotkey_route = None; return false; }
    if matches!(route.stage, RecordingHotkeyStage::Reveal | RecordingHotkeyStage::Active
        | RecordingHotkeyStage::ReturnRequested)
    {
        route.stage = RecordingHotkeyStage::ReturnRequested;
        bp.settings.recording_hotkey_route = Some(route);
        fence_route_input(bp);
        return true;
    }
    false
}

pub(super) fn prepare_recording_hotkey_route(bp: &mut BigPicture, f: &Frame,
    ctx: &egui::Context)
{
    let origin = hotkey_return(ctx);
    let Some(mut route) = bp.settings.recording_hotkey_route else {
        if let Some(mut returned) = origin {
            if waiting_hotkey_return_is_current(returned, bp, f, ctx) {
                returned.waiting_frame = Some(ctx.cumulative_frame_nr());
                store_hotkey_return(ctx, Some(returned));
            } else {
                store_hotkey_return(ctx, None);
            }
        }
        return;
    };
    let expected = if route.stage == RecordingHotkeyStage::ReturnReveal { GAME_RECORDING } else { OVERLAY };
    if bp.settings.section != expected {
        bp.settings.recording_hotkey_route = None;
        store_hotkey_return(ctx, None);
        return; // user selected another category; do not steal its focus.
    }
    if !same_route(route, route_scope(bp, f, ctx)) {
        bp.settings.recording_hotkey_route = None;
        store_hotkey_return(ctx, None);
        if bp.page() == Page::Settings {
            fence_route_input(bp);
            focus_current_section_rail(bp);
        }
        return;
    }
    if route.stage == RecordingHotkeyStage::ReturnRequested {
        switch_route_section(bp, GAME_RECORDING);
        if f.app.prefs.menu_chord_view(Some(route.owner)).pending
            && let Some(returned) = origin.filter(|origin| same_route(origin.route, Some(route)))
        {
            // Preserve the read-only viewport, not the now-absent action or
            // its activation edge. Awaiting a receipt must not own the rail.
            let sc = bp.scroller("rows");
            (sc.pos, sc.target) = returned.scroll;
        }
        route.stage = RecordingHotkeyStage::ReturnReveal;
        bp.settings.recording_hotkey_route = Some(route);
    }
    if route.stage != RecordingHotkeyStage::Active {
        // Retire the open/return edge before either rail or body sees it.
        fence_route_input(bp);
        focus_current_section_rail(bp);
    }
}

// Called after the real current-pass row builders (not the previous layout).
// Missing targets fail closed; no capturing gesture is carried into either page.
pub(super) fn select_recording_hotkey_route(bp: &mut BigPicture, f: &Frame,
    ctx: &egui::Context, rows: &[Row]) -> Option<(Id, bool)>
{
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return None; }
    let origin = hotkey_return(ctx);
    let (route, waiting) = match bp.settings.recording_hotkey_route {
        Some(route) => (route, false),
        None => {
            let returned = origin?;
            if !waiting_hotkey_return_is_current(returned, bp, f, ctx) {
                store_hotkey_return(ctx, None);
                return None;
            }
            (RecordingHotkeyRoute { stage: RecordingHotkeyStage::ReturnReveal, ..returned.route }, true)
        }
    };
    let (expected, keys, next): (usize, &[&str], Option<RecordingHotkeyStage>) = match route.stage {
        RecordingHotkeyStage::Reveal => (OVERLAY, &[hotkeys::MANUAL, hotkeys::RECENT][..],
            Some(RecordingHotkeyStage::Active)),
        RecordingHotkeyStage::ReturnReveal => (GAME_RECORDING, &[RECORDING_HOTKEY_LINK][..], None),
        _ => return None,
    };
    let valid = bp.settings.section == expected && same_route(route, route_scope(bp, f, ctx))
        && !settings_dropdown_open(bp);
    let pending = f.app.prefs.menu_chord_view(Some(route.owner)).pending;
    if valid && expected == GAME_RECORDING && pending {
        if !waiting {
            if let Some(mut returned) = origin.filter(|origin| same_route(origin.route, Some(route))) {
                returned.waiting_frame = Some(ctx.cumulative_frame_nr());
                store_hotkey_return(ctx, Some(returned));
            }
            bp.settings.recording_hotkey_route = None;
        }
        // Do not re-fence input or drag focus to the rail on later frames.
        return None;
    }
    if expected == GAME_RECORDING || !valid || pending {
        store_hotkey_return(ctx, None);
    }
    if !valid || pending
        || !keys.iter().all(|key| rows.iter().any(|row| matches!(row, Row::Button { key: found, .. } if found.as_str() == *key)))
    {
        bp.settings.recording_hotkey_route = None;
        if waiting { return None; }
        store_hotkey_return(ctx, None);
        fence_route_input(bp);
        focus_current_section_rail(bp);
        return Some((nav_id(bp.settings.section), false));
    }
    let id = route_row_id(expected, keys[0]);
    fence_route_input(bp);
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.recording_hotkey_route = next.map(|stage| RecordingHotkeyRoute { stage, ..route });
    ctx.request_repaint();
    Some((id, expected == OVERLAY))
}

pub(super) fn hotkey_card_geometry(card: Rect,scale:f32)->Option<(Rect,Rect)> {
    hotkeys::card_geometry(card,scale)
}

const KEY: &str = "ov-screenshot-include-ui";

pub(super) fn screenshot_heading(label: &str, value: &str) -> bool {
    value.is_empty() && [t!("Hotkeys"), t!("Screenshots"), t!("More"), t!("Game Recording")].contains(&label)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Visit {
    owner: ScreenshotUiScope,
    visit: u64,
    opened: u64,
    viewport: egui::ViewportId,
}
impl Visit {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Self> {
        if !bp.active || !bp.is_steam_skin() || bp.in_game() || bp.page() != Page::Settings
            || ctx.viewport_id() != egui::ViewportId::ROOT
            || bp.settings.section != OVERLAY || !listed_dropdown_root(bp)
            || settings_dropdown_open(bp)
            || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            || !crate::bigpicture::handoff::focused(ctx)
        { return None; }
        Some(Self { owner: EditAccess::current(f.app).owner()?,
            visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(), viewport: ctx.viewport_id() })
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Presented {
    visit: Visit,
    frame: u64,
    view: ScreenshotUiView,
    blocked: bool,
}
#[derive(Clone, Copy, Debug, Default)]
struct Fence {
    shown: Option<Presented>,
    retire_pointer: bool,
    last_action: Option<(Visit, u64)>,
}
impl Fence {
    fn present(&mut self, visit: Option<Visit>, frame: u64, view: ScreenshotUiView,
        down: bool, edge: bool) -> Option<Presented>
    {
        let Some(visit) = visit else {
            self.shown = None;
            self.retire_pointer |= down || edge;
            return None;
        };
        let previous = self.shown;
        let changed = !previous.is_some_and(|old| old.visit == visit && old.view == view
            && frame >= old.frame && frame <= old.frame.saturating_add(1));
        self.retire_pointer |= changed && (down || edge);
        let blocked = changed || view.pending == Some(false)
            || previous.is_some_and(|old| old.frame == frame && old.blocked)
            || (self.retire_pointer && (down || edge));
        if !down && !edge { self.retire_pointer = false; }
        let shown = Presented { visit, frame, view, blocked };
        self.shown = Some(shown);
        Some(shown)
    }

    fn accept(&mut self, presented: Presented, current: ScreenshotUiView, admitted: bool) -> bool {
        if !admitted || presented.blocked || presented.view != current
            || self.shown != Some(presented) || self.last_action == Some((presented.visit, presented.frame))
        { return false; }
        self.last_action = Some((presented.visit, presented.frame));
        true
    }
}

// The backend bool also carries a conservative runtime fallback. It is not,
// by itself, a verified preference. Keep the read face separate from Visit /
// Fence (editing access), and never expose a prior owner's value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScreenshotReadout {
    Known(bool),
    Unknown,
    PendingOpen,
    PendingCancel,
    Failed,
}

impl ScreenshotReadout {
    pub(super) fn project(owner_known: bool, view: ScreenshotUiView) -> Self {
        if !owner_known { return Self::Unknown; }
        match view.pending {
            Some(true) => Self::PendingOpen,
            Some(false) => Self::PendingCancel,
            None if view.failed => Self::Failed,
            None => Self::Known(view.enabled),
        }
    }

    pub(super) fn caption(self, available: bool, lang: i18n::Lang) -> String {
        let tr = |key| i18n::tr_for_language(lang, key);
        match self {
            Self::Unknown => format!("{} · {}", tr("Unknown"), tr("Unavailable")),
            Self::Known(_) if !available => tr("Unavailable").into(),
            Self::Known(_) => String::new(),
            Self::PendingOpen => format!("{} · {}", tr("Pending"),
                if available { tr("Cancel") } else { tr("Unavailable") }),
            Self::PendingCancel => format!("{} · {}", tr("Pending"), tr("Saving")),
            Self::Failed => format!("{} · {}: {} · {}", tr("Failed"), tr("Save"),
                tr("Not confirmed"), if available { tr("Try again") } else { tr("Unavailable") }),
        }
    }
}

fn screenshot_snapshot(app: &crate::app::SteamApp) -> (Option<ScreenshotUiScope>, ScreenshotUiView) {
    let owner = (!app.demo && !app.exiting)
        .then(|| ScreenshotUiScope::current(&app.state)).flatten();
    (owner, app.prefs.screenshot_ui_view(owner))
}

pub(super) fn screenshot_readout(app: &crate::app::SteamApp) -> ScreenshotReadout {
    let (owner, view) = screenshot_snapshot(app);
    ScreenshotReadout::project(owner.is_some(), view)
}

pub(super) fn screenshot_key(key: &str) -> bool { key == KEY }

fn screenshot_toggle(current: ScreenshotUiView, owner_known: bool, presented: Option<Presented>, key: Id) -> Row {
    let readout = ScreenshotReadout::project(owner_known, current);
    toggle_enabled(KEY, t!("Include Steam UI elements in screenshots"),
        &readout.caption(presented.is_some(), i18n::language()), matches!(readout, ScreenshotReadout::Known(true)),
        owner_known && presented.is_some_and(|shown| !shown.blocked), act(move |bp, f, ctx| {
            let Some(shown) = presented.filter(|_| owner_known) else { return; };
            let current_visit = Visit::current(bp, f, ctx);
            let admitted = current_visit == Some(shown.visit)
                && shown.frame == ctx.cumulative_frame_nr()
                && !settings_dropdown_closed_this_frame(bp, ctx)
                && !crate::bigpicture::input::menu_chords::modal_fenced(ctx)
                && !ctx.will_discard() && ctx.current_pass_index() == 0
                && bp.w21_settings_body_confirm_scope()
                && bp.focus.current == Some(Id::unique(("bp-set-row", OVERLAY, KEY)));
            let actual = f.app.prefs.screenshot_ui_view(current_visit.map(|v| v.owner));
            let accepted = ctx.data_mut(|d| {
                let mut live = d.get_temp::<Fence>(key).unwrap_or_default();
                let accepted = live.accept(shown, actual, admitted);
                d.insert_temp(key, live);
                accepted
            });
            if accepted && f.app.prefs.request_screenshot_ui(shown.visit.owner, shown.view) {
                // Editing invalidates every prior screenshot ticket. OFF
                // then ON (even within one frame) cannot revive old work.
                crate::overlay::revoke_pending_screenshot();
            }
            ctx.request_repaint();
        }))
}

fn place_launcher_groups(
    rows: &mut Vec<Row>,
    (menu, recording): ([Row; 3], [Row; 3]),
    screenshot: Row,
    append_network: impl FnOnce(&mut Vec<Row>),
) {
    // The caller supplies the existing overlay and FPS controls. In Steam Game
    // Mode they follow the complete native lead-in, including any extra rows
    // the network chooser needs for review and retry.
    let overlay_count = rows.len();
    rows.extend(menu);
    rows.push(Row::Info { label: t!("Screenshots").into(), value: String::new() });
    rows.push(screenshot);
    append_network(rows);
    rows.rotate_left(overlay_count);
    rows.extend(recording);
}

pub(super) fn append_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    rows: &mut Vec<Row>)
{
    let keys = hotkeys::row_groups(bp, f, ctx);
    let (current_owner, current) = screenshot_snapshot(f.app);
    let visit = Visit::current(bp, f, ctx);
    let frame = ctx.cumulative_frame_nr();
    let key = Id::unique(("w50-screenshot-pref-fence", ctx.viewport_id()));
    let (down, edge) = ctx.input(|i| (i.pointer.primary_down(),
        i.pointer.primary_pressed() || i.pointer.primary_released()));
    let mut fence = ctx.data(|d| d.get_temp::<Fence>(key)).unwrap_or_default();
    let presented = fence.present(visit, frame, current, down, edge);
    ctx.data_mut(|d| d.insert_temp(key, fence));
    if visit.is_some() && current.pending.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    } else if presented.is_some_and(|p| p.blocked) && !down {
        ctx.request_repaint();
    }
    place_launcher_groups(rows, keys, screenshot_toggle(current, current_owner.is_some(), presented, key),
        |rows| network_privacy::append_rows(bp, f, ctx, rows));
}

#[cfg(test)]
mod tests {
    use super::*;
    fn visit() -> Visit {
        Visit { owner: ScreenshotUiScope::synthetic(1001, 3, Some(4)),
            visit: 1, opened: 2, viewport: egui::ViewportId::ROOT }
    }

    #[test]
    fn w52_hotkey_card_uses_the_same_runtime_access_as_the_edit() {
        let original = visit().owner;
        let replacement = ScreenshotUiScope::synthetic(1002, 5, Some(6));
        let default_guide = ("Shift+Tab".to_owned(), true);
        for (owner, demo, exiting, playing, launching, expected, hint) in [
            (None, false, false, false, false, None, t!("Unavailable")),
            (None, false, false, true, false, None, t!("Unavailable")),
            (Some(original), true, false, false, false, None, t!("Unavailable")),
            (Some(original), false, true, false, false, None, t!("Unavailable")),
            (Some(original), false, false, true, false, None, t!("Busy")),
            (Some(original), false, false, false, true, None, t!("Busy")),
            (Some(original), false, false, true, true, None, t!("Busy")),
            (Some(original), false, false, false, false, Some(original), "Shift+Tab"),
            (Some(replacement), false, false, false, false, Some(replacement), "Shift+Tab"),
        ] {
            let access = EditAccess::resolve(owner, demo, exiting, playing, launching);
            assert_eq!(access.owner(), expected);
            let (label, available) = access.card(default_guide.clone());
            assert_eq!(label, hint);
            assert_eq!(available, expected.is_some());
        }
    }

    #[test]
    fn w52_hotkey_idle_preserves_exact_readback_and_failure_or_pending() {
        let original = visit().owner;
        let resumed = EditAccess::resolve(Some(original), false, false, false, false);
        for readback in [
            ("Ctrl+K".to_owned(), true),
            (t!("Not bound").to_owned(), true),
            (format!("Shift+Ctrl+Tab · {}", t!("Pending")), false),
            (format!("Ctrl+K · {}", t!("Failed")), true),
        ] {
            assert_eq!(resumed.card(readback.clone()), readback);
        }
    }

    #[test]
    fn m27a_recording_hotkeys_preserve_default_unbound_and_availability() {
        use crate::bigpicture::input::menu_chords::{MenuChords, Which};
        let owner = visit().owner;
        let default_view = crate::app::MenuChordView {
            pair: MenuChords::default(),
            pending: false,
            failed: false,
        };
        assert!(default_view.pair.get(Which::Manual).is_none());
        assert!(default_view.pair.get(Which::Recent).is_none());
        let Row::Info { label, value } = hotkeys::recording_binding_row(&default_view) else {
            panic!("expected read-only recording bindings info row");
        };
        assert_eq!(label, t!("Hotkeys"));
        assert_eq!(value.matches(t!("Not bound")).count(), 2);

        let unbound = (t!("Not bound").to_owned(), true);
        assert_eq!(EditAccess::resolve(Some(owner), false, false, false, false).card(unbound.clone()), unbound);
        assert_eq!(EditAccess::resolve(Some(owner), false, false, true, false).card(unbound.clone()),
            (t!("Busy").into(), false));
        assert_eq!(EditAccess::resolve(Some(owner), false, false, false, true).card(unbound.clone()),
            (t!("Busy").into(), false));
        assert_eq!(EditAccess::resolve(Some(owner), true, false, false, false).card(unbound.clone()),
            (t!("Unavailable").into(), false));
        assert_eq!(EditAccess::resolve(None, false, false, false, false).card(unbound),
            (t!("Unavailable").into(), false));
    }

    #[test]
    fn w50_shot_pref_root_same_owner_only_and_old_touch_retires() {
        let mut gate = Fence::default();
        let off = ScreenshotUiView::default();
        let shown = gate.present(Some(visit()), 1, off, false, false).unwrap();
        assert!(!gate.accept(shown, off, true));
        let shown = gate.present(Some(visit()), 2, off, false, false).unwrap();
        assert!(gate.accept(shown, off, true));
        assert!(!gate.accept(shown, off, true));
        let pressed = gate.present(Some(visit()), 3, off, true, true).unwrap();
        assert!(!pressed.blocked);
        let pending = ScreenshotUiView { pending: Some(true), ..off };
        let changed = gate.present(Some(visit()), 4, pending, true, false).unwrap();
        assert!(changed.blocked);
        let released = gate.present(Some(visit()), 5, pending, false, true).unwrap();
        assert!(!gate.accept(released, pending, true));
        let ready = gate.present(Some(visit()), 6, pending, false, false).unwrap();
        assert!(gate.accept(ready, pending, true)); // explicit Cancel
        let new_owner = Visit { owner: ScreenshotUiScope::synthetic(1002, 5, Some(6)), ..visit() };
        let replaced = gate.present(Some(new_owner), 7, off, false, false).unwrap();
        assert!(!gate.accept(ready, off, true));
        assert!(!gate.accept(replaced, off, true));
        let fresh = gate.present(Some(new_owner), 8, off, false, false).unwrap();
        assert!(!gate.accept(fresh, off, false)); // not foreground
        assert!(gate.accept(fresh, off, true));
        gate.present(None, 9, off, false, false); // Back/leave visit
        assert!(!gate.accept(fresh, off, true));
    }

    #[test]
    fn m34u_shot_readback_follows_owner_and_real_row_fence_not_runtime_off() {
        use ScreenshotReadout::*;
        let key = Id::new("m34u-shot-readback");
        let off = ScreenshotUiView::default();
        let on = ScreenshotUiView { enabled: true, ..off };
        let pending = ScreenshotUiView { pending: Some(true), ..off };
        let cancelling = ScreenshotUiView { pending: Some(false), ..off };
        let failed = ScreenshotUiView { failed: true, ..off };
        let old = visit();
        let replacement = Visit { owner: ScreenshotUiScope::synthetic(1002, 5, Some(6)),
            visit: old.visit + 1, opened: old.opened + 1, ..old };
        let mut fence = Fence::default();
        // Build the actual production Row, and run the unchanged acceptance
        // reducer with synthetic visit/contact frames. No prefs or real capture.
        let mut row = |frame, scope, view, owner_known, down, edge, expected, editable| {
            let shown = fence.present(scope, frame, view, down, edge);
            assert_eq!(ScreenshotReadout::project(owner_known, view), expected);
            let Row::Toggle { key: actual, enabled, on: drawn, note, .. } =
                screenshot_toggle(view, owner_known, shown, key) else { panic!("row lost") };
            assert_eq!(actual, KEY);
            assert_eq!(enabled, editable);
            assert_eq!(drawn, expected == Known(true));
            assert_eq!(note, expected.caption(shown.is_some(), i18n::language()));
            shown
        };
        row(1, Some(old), off, true, false, false, Known(false), false);
        row(2, Some(old), off, true, false, false, Known(false), true);
        row(3, Some(old), on, true, false, false, Known(true), false);
        let old_press = row(4, Some(old), on, true, true, true, Known(true), true).unwrap();
        row(5, None, on, false, true, false, Unknown, false); // stale On must not survive.
        row(6, Some(replacement), off, true, false, true, Known(false), false);
        row(7, Some(replacement), off, true, false, false, Known(false), true);
        row(8, None, on, true, false, false, Known(true), false); // same owner, edit blocked.
        row(9, Some(replacement), pending, true, true, true, PendingOpen, false);
        row(10, Some(replacement), pending, true, false, true, PendingOpen, false);
        let cancel = row(11, Some(replacement), pending, true, false, false, PendingOpen, true).unwrap();
        drop(row);
        assert!(!fence.accept(old_press, pending, true));
        assert!(fence.accept(cancel, pending, true)); // fresh explicit Cancel only.
        assert!(!fence.accept(cancel, pending, true));
        let cancel_pending = fence.present(Some(replacement), 12, cancelling, false, false).unwrap();
        assert!(cancel_pending.blocked);
        assert!(!fence.accept(cancel_pending, cancelling, true));
        let failed_frame = fence.present(Some(replacement), 13, failed, false, false).unwrap();
        assert!(failed_frame.blocked);
        let retry = fence.present(Some(replacement), 14, failed, false, false).unwrap();
        let Row::Toggle { enabled, note, .. } = screenshot_toggle(failed, true, Some(retry), key)
            else { panic!("failed row lost") };
        assert!(enabled && note.contains(t!("Not confirmed")) && note.contains(t!("Try again")));
        assert!(fence.accept(retry, failed, true));
        let recovered = fence.present(Some(replacement), 15, off, false, false).unwrap();
        assert!(!fence.accept(retry, off, true));
        assert!(recovered.blocked);
        assert_eq!(ScreenshotReadout::project(true, off), Known(false));
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            let tr = |key| i18n::tr_for_language(lang, key);
            assert!(Unknown.caption(false, lang).contains(tr("Unknown")));
            assert!(Failed.caption(true, lang).contains(tr("Not confirmed")));
            assert!(Failed.caption(true, lang).contains(tr("Try again")));
            assert!(!Failed.caption(false, lang).contains(tr("Try again")));
            assert!(PendingOpen.caption(true, lang).contains(tr("Cancel")));
            assert!(!PendingOpen.caption(false, lang).contains(tr("Cancel")));
            assert!(!PendingCancel.caption(true, lang).contains(tr("Cancel")));
        }
    }

    #[test]
    fn w53_m29l_in_game_first_screen_keeps_native_controls_and_aurora_extras() {
        use crate::app::MenuChordView;
        use crate::bigpicture::input::menu_chords::MenuChords;
        use super::super::host::{gap1a::Group, notifications};

        let view = ScreenshotUiView::default();
        let mut fence = Fence::default();
        // Same visit across consecutive frames, then an in-flight preference.
        // Use the production row builders with non-user, in-memory state.
        for (frame, fps, pending, closed) in [
            (1, FpsCorner::Off, None, false),
            (2, FpsCorner::TopLeft, None, false),
            (3, FpsCorner::TopLeft, Some(true), true),
        ] {
            let mut rows = notifications::overlay_rows(AppFlags {
                fps_counter: fps, overlay_enabled: true, ..AppFlags::default()
            });
            let keys = hotkeys::project_row_groups(Some(visit()), frame, MenuChordView {
                pair: MenuChords::default(), pending: false, failed: false,
            });
            let current = ScreenshotUiView { pending, ..view };
            let presented = fence.present(Some(visit()), frame, current, false, false);
            place_launcher_groups(&mut rows, keys,
                screenshot_toggle(current, true, presented, Id::new("m29l-shot-test")),
                |rows| {
                    // This fixture isolates placement; the actual network
                    // choice/readback and B fences have separate tests.
                    rows.push(Row::Info { label: t!("More").into(), value: String::new() });
                    rows.push(Row::Info {
                        label: t!("Steam Networking").into(), value: "policy readback".into(),
                    });
                    if pending.is_some() {
                        rows.push(Row::Info { label: t!("Cancel").into(), value: "network review".into() });
                    }
                });
            let rows = Group::InGame.project(rows, closed);
            assert!(matches!(&rows[0], Row::Info { label, value } if label == t!("Hotkeys") && value.is_empty()));
            assert!(matches!(&rows[1], Row::Button { key, .. } if key == "w50-menu-chord-guide"));
            assert!(matches!(&rows[2], Row::Button { key, .. } if key == "w50-menu-chord-quick"));
            assert!(matches!(&rows[3], Row::Info { label, value } if label == t!("Screenshots") && value.is_empty()));
            assert!(matches!(&rows[4], Row::Toggle { key, .. } if key == KEY));
            assert!(matches!(&rows[5], Row::Info { label, value } if label == t!("More") && value.is_empty()));
            assert!(matches!(&rows[6], Row::Info { label, value } if label == t!("Steam Networking") && value == "policy readback"));
            if pending.is_some() {
                assert!(matches!(&rows[7], Row::Info { label, value } if label == t!("Cancel") && value == "network review"));
            }
            assert!(matches!(&rows[7 + usize::from(pending.is_some())], Row::Toggle { key, .. } if key == "ov-enabled"));
            let keys: Vec<_> = rows.iter().filter_map(|row| match row {
                Row::Button { key, .. } | Row::Toggle { key, .. } | Row::Choice { key, .. } => Some(key.as_str()),
                _ => None,
            }).collect();
            let mut expected = vec!["w50-menu-chord-guide", "w50-menu-chord-quick", KEY,
                "ov-enabled", "ov-performance-options"];
            if !closed {
                expected.push("ov-fps");
                if fps != FpsCorner::Off { expected.push("ov-fps-hc"); }
            }
            expected.extend(["ov-preview", "w52-recording-manual-shortcut", "w52-recording-save30-shortcut"]);
            assert_eq!(keys, expected);
            assert!(matches!(&rows[rows.len() - 3], Row::Info { label, value } if label == t!("Game Recording") && screenshot_heading(label, value)));
        }
    }

    #[test]
    fn w50_shot_pref_heading_and_standard_control_have_positive_room_at_all_scales() {
        assert!(screenshot_heading(t!("Screenshots"), ""));
        assert!(!screenshot_heading(t!("Screenshots"), "other"));
        assert_eq!(ScreenshotReadout::project(true, ScreenshotUiView::default()).caption(true, i18n::language()), "");
        for factor in [1.0, 1.25, 1.5] {
            let scale = 1.42 * factor;
            let width = 1429.0 / factor;
            let h = crate::bigpicture::steam_ui::settings_paint::section_subheader_rect(
                pos2(0.0, 0.0), width, scale, false);
            let card = Rect::from_min_size(pos2(0.0, h.bottom()), vec2(width, 46.0 * scale));
            let geometry = steam_skin_settings::settings_toggle_geometry(card, scale, false);
            assert!(h.is_positive() && geometry.track.is_positive() && geometry.label.is_positive());
            assert!(card.contains_rect(geometry.track) && card.contains_rect(geometry.label));
            assert!(geometry.label.right() <= geometry.track.left());
        }
    }

    // Match the frozen M42E host-replay fixture: the empty future is packed
    // before construction, and the large initialized state lives in its pinned
    // heap frame while the real replay is called. No executor or extra stack.
    #[inline(never)]
    fn recording_fixture_frame<T, R>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T) -> R,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = R>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value)
        })
    }

    fn with_recording_fixture<T, R>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T) -> R) -> R {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};
        let mut frame = recording_fixture_frame(make, visit);
        match frame.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result,
            Poll::Pending => unreachable!("recording fixture has no pending work"),
        }
    }

    #[test]
    fn w53_m42n_recording_readback_follows_cancel_pending_and_unbind() {
        const CHILD: &str = "AURORA_M42N_RECORDING_HOTKEY_FIXTURE";
        const DONE: &str = "m42n-recording-hotkey-fixture-done";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("private demo profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        with_recording_fixture(
            || crate::app::SteamApp::new(
                &eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| run_recording_readback_cases(app, &ctx),
        );
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_recording_readback_cases(app: &mut crate::app::SteamApp, ctx: &egui::Context) {
        use crate::bigpicture::input::menu_chords::{MenuChords, Which};
        use crate::bigpicture::settings::SettingsPageLayout;

        assert!(app.demo);
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.account = "m42n-fixture".into();
        app.state.steam_id = 76561198000000001;
        app.state.launch_epoch = 7;
        app.state.connection_attempt = Some(4);
        let owner = app.state.steam_id;
        let scope = ScreenshotUiScope::current(&app.state).unwrap();

        let mut committed = MenuChords::default();
        let chord = |key| serde_json::from_value(serde_json::json!({
            "key": key, "shift": true, "ctrl": true, "alt": false
        })).unwrap();
        committed.set(Which::Manual, Some(chord("R")));
        committed.set(Which::Recent, Some(chord("K")));
        assert!(committed.valid());
        let manual_caption = committed.get(Which::Manual).unwrap().label();
        let recent_caption = committed.get(Which::Recent).unwrap().label();
        let prefs_with = |app: &crate::app::SteamApp, pair: &MenuChords| {
            let mut prefs = serde_json::to_value(&app.prefs).unwrap();
            prefs["bp_menu_chords"] = serde_json::json!({"76561198000000001": pair});
            serde_json::from_value(prefs).unwrap()
        };
        app.prefs = prefs_with(app, &committed);

        // Read both real screen projections with the same scoped Prefs. The
        // Recording page never owns an edit; an unbound card in an idle visit
        // is still editable, rather than falsely arming a recording action.
        let assert_readback = |app: &crate::app::SteamApp, manual: &str, recent: &str, enabled| {
            let mut rows = Vec::new();
            SettingsPageLayout::append_recording_bindings(&mut rows, app, Some(owner), true);
            let [Row::Info { value, .. }] = rows.as_slice() else {
                panic!("expected the owned read-only recording bindings row");
            };
            let (left, right) = value.split_once('\n').unwrap();
            assert!(left.ends_with(manual) && right.ends_with(recent), "{value}");
            assert_eq!(hotkey_card_value(app, hotkeys::MANUAL), Some((manual.into(), enabled)));
            assert_eq!(hotkey_card_value(app, hotkeys::RECENT), Some((recent.into(), enabled)));
        };
        assert_readback(app, &manual_caption, &recent_caption, true);

        // Real modal reducer: start with an unbind draft, then fresh Escape.
        // It must restore the source and retain the original committed pair.
        with_recording_fixture(
            || BigPicture { active: true, ..Default::default() },
            |bp| run_recording_cancel_frames(app, ctx, bp, &committed, &manual_caption, &recent_caption),
        );
        assert_readback(app, &manual_caption, &recent_caption, true);

        with_recording_fixture(
            || BigPicture { active: true, ..Default::default() },
            |bp| run_recording_pending_back_frames(app, ctx, bp, &committed),
        );

        let mut cleared = committed.clone();
        cleared.set(Which::Manual, None);
        let shown = app.prefs.menu_chord_view(Some(scope));
        assert!(app.prefs.request_menu_chords(scope, shown, cleared.clone()));
        assert_readback(app, &format!("{} · {}", manual_caption, t!("Pending")),
            &format!("{} · {}", recent_caption, t!("Pending")), false);

        // Inject the persisted receipt through the actual Prefs wire shape;
        // never drive the runtime writer, recording manager or any real state.
        app.prefs = prefs_with(app, &cleared);
        assert_readback(app, t!("Not bound"), &recent_caption, true);
        app.exiting = true;
        assert_eq!(hotkey_card_value(app, hotkeys::MANUAL), Some((t!("Unavailable").into(), false)));
        let mut rows = Vec::new();
        SettingsPageLayout::append_recording_bindings(&mut rows, app, Some(owner), true);
        assert!(rows.is_empty());
    }

    // Replay the production routing entry points with an in-memory save.
    #[inline(never)]
    fn run_recording_pending_back_frames(
        app: &mut crate::app::SteamApp,
        ctx: &egui::Context,
        bp: &mut BigPicture,
        committed: &crate::bigpicture::input::menu_chords::MenuChords,
    ) {
        use crate::bigpicture::input::menu_chords::{self, Which};
        let owner = ScreenshotUiScope::current(&app.state).unwrap();
        let mut desired = committed.clone();
        desired.set(Which::Manual, None);
        let prefs = |app: &crate::app::SteamApp, pair| {
            let mut wire = serde_json::to_value(&app.prefs).unwrap();
            wire["bp_menu_chords"] = serde_json::json!({"76561198000000001": pair});
            serde_json::from_value(wire).unwrap()
        };
        let opener = route_row_id(GAME_RECORDING, RECORDING_HOTKEY_LINK);
        let rail = nav_id(GAME_RECORDING);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        let frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp,
                     open: bool, focused: bool, scroll: bool, next_row: bool| {
            let mut result = (None, false, false);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused, ..Default::default()
            }, |ui| {
                let ctx = ui.ctx();
                bp.focus.begin(ui, None, false);
                if next_row { bp.focus.redirect_direction(Id::unique("m45a-other-row")); }
                let mut actions = Vec::new();
                let mut frame = Frame {
                    app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.42,
                    view, pad: 24.0, now: 2.0, x: false, y: false, lt: scroll,
                    rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0,
                };
                prepare_recording_hotkey_route(bp, &frame, ctx);
                let mut rows = Vec::new();
                if bp.settings.section == GAME_RECORDING {
                    append_recording_hotkey_link(&mut rows, bp, &frame, ctx);
                } else {
                    append_rows(bp, &mut frame, ctx, &mut rows);
                }
                result.0 = select_recording_hotkey_route(bp, &frame, ctx, &rows);
                result.1 = matches!(rows.as_slice(), [Row::Info { value, .. }] if value == t!("Pending"));
                if open {
                    bp.settings.root_rendered = true;
                    bp.settings.root_row_ids = [opener].into_iter().collect();
                    bp.focus.current = Some(opener);
                    if let Some(Row::Button { act: Act::Effect(action), .. }) = rows.pop() {
                        action(bp, &mut frame, ctx);
                    }
                }
                result.2 = frame.actions.is_empty() && menu_chords::draft(ctx).is_none();
            });
            crate::test_textures::finish_frame(ctx, &mut out);
            result
        };
        for scenario in 0..5 {
            app.prefs = prefs(app, committed);
            bp.open_settings_at(GAME_RECORDING, 10.0 + f64::from(scenario));
            let sc = bp.scroller("rows");
            (sc.pos, sc.target) = (71.0, 76.0);
            assert!(frame(bp, app, true, true, false, false).2);
            assert_eq!(bp.settings.section, OVERLAY);
            let (picked, _, harmless) = frame(bp, app, false, true, false, false);
            assert_eq!(picked, Some((recording_hotkey_rows()[0], true)));
            assert!(harmless);
            let visible = app.prefs.menu_chord_view(Some(owner));
            assert!(app.prefs.request_menu_chords(owner, visible, desired.clone()));
            assert!(queue_recording_hotkey_back(bp));
            assert!(queue_recording_hotkey_back(bp)); // duplicate before paint
            assert_eq!(frame(bp, app, false, true, false, false), (None, true, true));
            assert_eq!(bp.focus.current, Some(rail));
            let sc = bp.scroller("rows");
            assert_eq!((sc.pos, sc.target), (71.0, 76.0));
            assert!(app.prefs.menu_chord_view(Some(owner)).pending);
            assert_eq!(frame(bp, app, false, scenario != 1, scenario == 2, scenario == 3).0, None);
            if scenario == 4 { app.state.launch_epoch += 1; }
            app.prefs = prefs(app, &desired); // synthetic success readback
            let selected = frame(bp, app, false, true, false, false);
            assert_eq!(selected, ((scenario == 0).then_some((opener, false)), false, true));
            assert_eq!(frame(bp, app, false, true, false, false).0, None);
            assert_eq!(app.prefs.menu_chord_view(Some(owner)).pair, desired);
            if scenario == 4 { app.state.launch_epoch -= 1; }
        }
        app.prefs = prefs(app, committed);
    }

    #[inline(never)]
    fn run_recording_cancel_frames(
        app: &mut crate::app::SteamApp, ctx: &egui::Context, bp: &mut BigPicture,
        committed: &crate::bigpicture::input::menu_chords::MenuChords,
        manual_caption: &str, recent_caption: &str,
    ) {
        use crate::bigpicture::input::menu_chords::{self, Draft, EditScope, Which};
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.open_settings_at(OVERLAY, 1.0);
        let [manual_id, _] = recording_hotkey_rows();
        bp.focus.current = Some(manual_id);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut observed = (false, false, false);
        let mut live_faces = [false; 2];
        for (phase, focused) in [(0, true), (1, true), (2, false), (3, true)] {
            let cancel = phase == 1;
            let events = if cancel {
                vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]
            } else { Vec::new() };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused, events, ..Default::default()
            }, |ui| {
                let mut actions = Vec::new();
                let mut frame = Frame {
                    app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.42,
                    view, pad: 24.0, now: if cancel { 1.02 } else { 1.0 },
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false,
                    start: false, stick_scroll: 0.0,
                };
                if phase == 0 {
                    let Some(visit) = Visit::current(bp, &frame, ui.ctx()) else { return };
                    let mut draft = Draft::new(EditScope { owner: visit.owner, visit: visit.visit,
                        opened: visit.opened, viewport: visit.viewport },
                        Which::Manual, committed.clone(), ui.ctx().cumulative_frame_nr());
                    draft.update(None);
                    menu_chords::store_draft(ui.ctx(), Some(draft));
                    observed.0 = menu_chords::draft(ui.ctx()).is_some();
                } else if cancel {
                    hotkeys::row_groups(bp, &mut frame, ui.ctx());
                    observed.1 = menu_chords::draft(ui.ctx()).is_none();
                    observed.2 = frame.actions.is_empty();
                } else {
                    live_faces[phase - 2] =
                        hotkey_card_in_visit(bp, &frame, ui.ctx(), hotkeys::MANUAL)
                            .is_some_and(|v| v.0 == manual_caption && v.1 == focused)
                        && hotkey_card_in_visit(bp, &frame, ui.ctx(), hotkeys::RECENT)
                            .is_some_and(|v| v.0 == recent_caption && v.1 == focused)
                        && hotkey_card_in_visit(bp, &frame, ui.ctx(), "w50-menu-chord-guide")
                            .is_some_and(|v| v.1); // unrelated card keeps its existing rule
                }
            });
            crate::test_textures::finish_frame(ctx, &mut out);
        }
        assert_eq!(observed, (true, true, true));
        assert_eq!(live_faces, [true, true], "only current edit visits enable the saved recording captions");
        assert_eq!(bp.focus.current, Some(manual_id));
    }
}
