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

fn note(view: ScreenshotUiView, available: bool) -> String {
    if !available { t!("Unavailable").into() }
    else if view.pending == Some(true) { format!("{} · {}", t!("Pending"), t!("Cancel")) }
    else if view.pending == Some(false) { t!("Pending").into() }
    else if view.failed { format!("{} · {}", t!("Failed"), t!("Try again")) }
    else { String::new() }
}

fn screenshot_toggle(current: ScreenshotUiView, presented: Option<Presented>, key: Id) -> Row {
    toggle_enabled(KEY, t!("Include Steam UI elements in screenshots"),
        &note(current, presented.is_some()), current.enabled,
        presented.is_some_and(|shown| !shown.blocked), act(move |bp, f, ctx| {
            let Some(shown) = presented else { return; };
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
    let current_owner = (!f.app.demo && !f.app.exiting)
        .then(|| ScreenshotUiScope::current(&f.app.state)).flatten();
    let current = f.app.prefs.screenshot_ui_view(current_owner);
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
    place_launcher_groups(rows, keys, screenshot_toggle(current, presented, key),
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
                screenshot_toggle(current, presented, Id::new("m29l-shot-test")),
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
        assert_eq!(note(ScreenshotUiView::default(), true), "");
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
}
