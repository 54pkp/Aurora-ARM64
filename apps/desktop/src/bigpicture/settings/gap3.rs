//! Controller Settings and Steam Input guide for the Steam Game Mode launcher.
//! Geometry is expressed as bands and shared control types. No sampled artwork or device identities.
use super::*;
use controller_wizard::{GuidePage, Illustration};
use egui::{Stroke, StrokeKind};

pub(super) const HUB_GUIDE: &str = "ctrl-hub-guide";
const XBOX: &str = "ctrl-hub-profile-xbox";
const STEAMOS: &str = "ctrl-hub-profile";
const BODY: Color32 = Color32::from_rgb(14, 20, 27);
const WELL: Color32 = Color32::from_rgb(10, 15, 20);
const CARD: Color32 = Color32::from_rgb(47, 51, 55);
const STRIP: Color32 = Color32::from_rgb(61, 68, 80);
const INK: Color32 = Color32::from_rgb(220, 223, 225);
const BLUE: Color32 = Color32::from_rgb(26, 159, 255);

struct Sheet {
    view: Rect,
    u: f32,
}

impl Sheet {
    fn region(&self, left: f32, top: f32, width: f32, height: f32) -> Rect {
        Rect::from_min_size(
            self.view.min + vec2(left, top) * self.u,
            vec2(width, height) * self.u,
        )
    }

    // Body panels share a centered two-thirds column. Width comes from the
    // verified 1920px ruler, not from the current UI's font scale.
    fn column(&self, top: f32, height: f32) -> Rect {
        let width = 1266.0 * self.u;
        Rect::from_min_size(
            pos2(
                self.view.center().x - width / 2.0,
                self.view.top() + top * self.u,
            ),
            vec2(width, height * self.u),
        )
    }

    fn nav(&self, trailing: bool) -> Rect {
        let gap = 18.0 * self.u;
        let h = 64.0 * self.u;
        let w = 180.0 * self.u;
        let right = self.view.right() - 46.0 * self.u - if trailing { 0.0 } else { gap + w };
        Rect::from_min_size(
            pos2(right - w, self.view.bottom() - 18.0 * self.u - h),
            vec2(w, h),
        )
    }

    fn control(
        &self,
        bp: &mut BigPicture,
        ui: &Ui,
        p: &Painter,
        key: &str,
        r: Rect,
        label: &str,
        fill: Color32,
        selected: bool,
        pill: bool,
    ) -> bool {
        let clip = self.view.intersect(ui.clip_rect());
        let id = controller_calibration_row_id(key);
        let hit = bp.focus.item(ui, id, r, clip, Place::Bar);
        let dark_ink = hit.focused || selected;
        let radius = if pill { 32.0 } else { 4.0 } * self.u;
        p.rect_filled(
            r,
            paint::radius(radius),
            if dark_ink { Color32::WHITE } else { fill },
        );
        if hit.focused {
            // Selection alone has a white fill too; a separate focus outline matters on tabs.
            bp.focus.ring_around_clipped(r, radius, clip);
        }
        let c = if dark_ink { BODY } else { INK };
        let (at, align) = if key == HUB_LAYOUT || key == "ctrl-hub-gyro" {
            (
                r.left_center() + vec2(42.0 * self.u, 0.0),
                Align2::LEFT_CENTER,
            )
        } else {
            (r.center(), Align2::CENTER_CENTER)
        };
        paint::line(
            p,
            at,
            align,
            label,
            w::font_semibold(if pill { 25.0 } else { 30.0 } * self.u),
            c,
            r.width()
                - if align == Align2::LEFT_CENTER {
                    84.0
                } else {
                    16.0
                } * self.u,
        );
        hit.activated && ui.is_enabled() && clip.intersect(r).is_positive()
    }
}

pub(super) fn show(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    reference: gap1a::Reference,
) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.input_test.is_some() {
        return false;
    }
    let sheet = Sheet {
        view: f.view,
        u: reference.unit,
    };
    if let Some(ControllerPanel::Guide(page)) = current_controller_panel(bp) {
        guide(&sheet, bp, ui, page);
    } else if let Some(hub) = &bp.settings.controller_hub
        && hub.pane == HubPane::Overview
    {
        let (profile, template) = (hub.profile, hub.template);
        overview(&sheet, bp, ui, f, profile, template);
    } else {
        return false;
    }
    // The general settings renderer does not run under a full-page child.
    bp.settings.pending_step = None;
    bp.settings.choice_ids.clear();
    bp.settings.choice_can_step_left.clear();
    bp.settings.last_focus = bp.focus.current;
    true
}

pub(super) fn restore_legacy_focus(bp: &mut BigPicture) {
    if !controller_calibration_scope(bp)
        || !bp
            .settings
            .controller_hub
            .as_ref()
            .is_some_and(|h| h.pane == HubPane::Overview)
    {
        return;
    }
    // The compact overview has one choice instead of two pills, and its gyro row
    // lives inside Quick. Keep a reachable equivalent when contrast/zoom changes.
    let current = bp.focus.current;
    let key = if current == Some(controller_calibration_row_id(XBOX)) {
        STEAMOS
    } else if current == Some(controller_calibration_row_id("ctrl-hub-gyro")) {
        HUB_QUICK
    } else {
        return;
    };
    let id = controller_calibration_row_id(key);
    bp.focus.current = Some(id);
    bp.settings.last_focus = Some(id);
    bp.settings.rows_paused = Some(id);
    bp.settings.last_row_index = None;
}

fn overview(
    s: &Sheet,
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    profile: HubProfile,
    template: client::pads::templates::ControllerTemplateId,
) {
    let p = ui
        .painter()
        .with_clip_rect(s.view.intersect(ui.clip_rect()));
    let u = s.u;
    let locale = i18n::language().code();
    p.rect_filled(s.view, 0.0, BODY);
    p.rect_filled(s.region(0.0, 0.0, 1920.0, 108.0), 0.0, Color32::BLACK);
    let deck = profile == HubProfile::SteamOs;
    p.rect_filled(
        s.region(0.0, 108.0, 1920.0, if deck { 440.0 } else { 395.0 }),
        0.0,
        WELL,
    );
    let back = s.control(
        bp,
        ui,
        &p,
        HUB_BACK,
        s.region(46.0, 26.0, 150.0, 62.0),
        t!("Back"),
        CARD,
        false,
        false,
    );
    // These are browseable layout families, not claims about connected hardware.
    let xbox = s.control(
        bp,
        ui,
        &p,
        XBOX,
        s.region(480.0, 22.0, 410.0, 64.0),
        t!("XBOX VIEW"),
        Color32::BLACK,
        !deck,
        true,
    );
    let steam = s.control(
        bp,
        ui,
        &p,
        STEAMOS,
        s.region(895.0, 22.0, 548.0, 64.0),
        t!("STEAMOS HANDHELD VIEW"),
        Color32::BLACK,
        deck,
        true,
    );
    // Moving horizontally between the two semantic tabs selects the view.
    // Hovering, a vertical move into the row, or focusing a body action must not.
    let navigated = if bp.focus.moved
        && !bp.focus.by_pointer
        && matches!(bp.focus.last_dir, Some(Dir::Left | Dir::Right))
    {
        profile_step(bp.settings.last_focus, bp.focus.current)
    } else {
        None
    };
    // F6/F7 are the two keyboard tab selectors on the verified controller
    // overview. Consume them only here, never on the inventory rail or a modal.
    let keyboard = if ui.is_enabled() && super::super::handoff::focused(ui.ctx()) {
        let left = super::super::input::take_footer_key(ui.ctx(), egui::Key::F6);
        let right = super::super::input::take_footer_key(ui.ctx(), egui::Key::F7);
        if left || right {
            bp.gap6_keyboard_edge();
        }
        family_shortcut(left, right)
    } else {
        None
    };
    if bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints) {
        for (x, label) in [(420.0, "F6"), (1510.0, "F7")] {
            paint::line(
                &p,
                s.region(x, 22.0, 65.0, 64.0).center(),
                Align2::CENTER_CENTER,
                label,
                w::font_semibold(24.0 * u),
                INK,
                65.0 * u,
            );
        }
    }
    let head = s.column(128.0, 57.0);
    paint::line(
        &p,
        head.left_center(),
        Align2::LEFT_CENTER,
        t!("Current button layout"),
        w::font(36.0 * u),
        INK,
        head.width() - 110.0 * u,
    );
    let help = s.control(
        bp,
        ui,
        &p,
        HUB_GUIDE,
        Rect::from_min_size(head.right_top() - vec2(76.0 * u, 0.0), vec2(76.0, 57.0) * u),
        "?",
        CARD,
        false,
        false,
    );
    let name = format!(
        "{}   {} · {}",
        icons::CONTROLLER,
        t!("Template preview"),
        template.name(locale)
    );
    let layout = s.control(
        bp,
        ui,
        &p,
        HUB_LAYOUT,
        s.column(204.0, 99.0),
        &name,
        CARD,
        false,
        false,
    );
    let note = s.column(307.0, 46.0);
    p.rect_filled(note, 0.0, STRIP);
    paint::line(
        &p,
        note.left_center() + vec2(22.0 * u, 0.0),
        Align2::LEFT_CENTER,
        t!("Preview only. Apply a layout in the game's controller settings."),
        w::font(25.0 * u),
        INK,
        note.width() - 44.0 * u,
    );
    let actions = s.column(370.0, 76.0);
    let (l, r) = (actions.left(), actions.right());
    let cell = |a, b| Rect::from_min_max(pos2(a, actions.top()), pos2(b, actions.bottom()));
    let quick = s.control(
        bp,
        ui,
        &p,
        HUB_QUICK,
        cell(l, actions.center().x - 10.0 * u),
        hub_title(HubPane::Quick),
        CARD,
        false,
        false,
    );
    let explain = s.control(
        bp,
        ui,
        &p,
        GAP2_HUB_HELP,
        cell(actions.center().x + 10.0 * u, r),
        hub_title(HubPane::Help),
        CARD,
        false,
        false,
    );
    let mut picked = None;
    if deck {
        let desc = s.column(462.0, 58.0);
        paint::line(
            &p,
            desc.left_center(),
            Align2::LEFT_CENTER,
            t!("Quick settings change global defaults, not per-game bindings."),
            w::font(30.0 * u),
            INK,
            desc.width(),
        );
        let title = s.column(565.0, 68.0);
        paint::line(
            &p,
            title.left_center() + vec2(19.0 * u, 0.0),
            Align2::LEFT_CENTER,
            hub_title(HubPane::Quick),
            w::font(35.0 * u),
            INK,
            title.width(),
        );
        // Consume the same row/effect as the original Quick pane, never a simulated switch.
        if let Row::Toggle {
            key,
            label,
            on,
            enabled,
            act: Act::Effect(effect),
            ..
        } = hub_family_toggle(profile, &client::controller_settings())
        {
            let text = format!(
                "{}     {}",
                label,
                if on {
                    t!("On")
                } else {
                    t!("Off")
                }
            );
            if s.control(
                bp,
                ui,
                &p,
                &key,
                s.column(659.0, 87.0).shrink2(vec2(19.0 * u, 0.0)),
                &text,
                CARD,
                false,
                false,
            ) && enabled
            {
                picked = Some(effect);
            }
        }
    }
    bp.preferred = Some(controller_calibration_row_id(HUB_BACK));
    if let Some((family, tab)) = keyboard {
        if let Some(hub) = &mut bp.settings.controller_hub {
            hub.profile = family;
        }
        let id = controller_calibration_row_id(tab);
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.rows_paused = Some(id);
    } else if back {
        back_hub(bp);
    } else if help {
        open_hub_guide(bp);
    } else if layout {
        enter_hub_pane(bp, HubPane::Layout);
    } else if quick {
        enter_hub_pane(bp, HubPane::Quick);
    } else if explain {
        enter_hub_pane(bp, HubPane::Help);
    } else if let Some(profile) = (if xbox {
        Some(HubProfile::Xbox)
    } else if steam {
        Some(HubProfile::SteamOs)
    } else {
        navigated
    }) {
        if let Some(hub) = &mut bp.settings.controller_hub {
            hub.profile = profile;
        }
    } else if let Some(effect) = picked {
        effect(bp, f, ui.ctx());
    }
}

fn family_shortcut(left: bool, right: bool) -> Option<(HubProfile, &'static str)> {
    match (left, right) {
        (true, false) => Some((HubProfile::Xbox, XBOX)),
        (false, true) => Some((HubProfile::SteamOs, STEAMOS)),
        _ => None,
    }
}

fn profile_step(from: Option<Id>, to: Option<Id>) -> Option<HubProfile> {
    let x = Some(controller_calibration_row_id(XBOX));
    let deck = Some(controller_calibration_row_id(STEAMOS));
    if from == x && to == deck {
        Some(HubProfile::SteamOs)
    } else if from == deck && to == x {
        Some(HubProfile::Xbox)
    } else {
        None
    }
}

fn guide(s: &Sheet, bp: &mut BigPicture, ui: &Ui, page: GuidePage) {
    let p = ui
        .painter()
        .with_clip_rect(s.view.intersect(ui.clip_rect()));
    let u = s.u;
    let card = page.card();
    p.rect_filled(s.view, 0.0, Color32::from_rgb(4, 5, 6));
    let a = s.region(46.0, 4.0, 1828.0, 64.0);
    paint::line(
        &p,
        a.left_top(),
        Align2::LEFT_TOP,
        panel_title(ControllerPanel::GUIDE),
        w::font_bold(42.0 * u),
        Color32::WHITE,
        a.width(),
    );
    let header = paint::wrapped(
        &p,
        a.left_bottom(),
        panel_text(card.body),
        w::font(31.0 * u),
        INK,
        a.width(),
        3,
    );
    let illustration = Rect::from_min_max(
        pos2(s.view.center().x - 354.0 * u, header.bottom() + 35.0 * u),
        pos2(s.view.center().x + 354.0 * u, s.view.bottom() - 210.0 * u),
    );
    paint_example(&p, illustration, u, page);
    let caption = s.nav(false).top() - 104.0 * u;
    paint::line(
        &p,
        pos2(a.left(), caption),
        Align2::LEFT_TOP,
        panel_text(card.title),
        w::font_semibold(28.0 * u),
        Color32::WHITE,
        a.width(),
    );
    paint::wrapped(
        &p,
        pos2(a.left(), caption + 39.0 * u),
        panel_text(card.example),
        w::font(28.0 * u),
        INK,
        a.width(),
        2,
    );
    let back = s.control(
        bp,
        ui,
        &p,
        "ctrl-wizard-prev",
        s.nav(false),
        t!("Back"),
        CARD,
        false,
        false,
    );
    let forward = s.control(
        bp,
        ui,
        &p,
        "ctrl-wizard-next",
        s.nav(true),
        if ControllerPanel::Guide(page).next().is_some() {
            t!("Next")
        } else {
            t!("Finish")
        },
        CARD,
        false,
        false,
    );
    paint::line(
        &p,
        pos2(a.left(), s.nav(true).center().y),
        Align2::LEFT_CENTER,
        &format!("{}/5", page.number()),
        w::font_semibold(25.0 * u),
        INK,
        110.0 * u,
    );
    bp.preferred = Some(controller_calibration_row_id("ctrl-wizard-next"));
    if forward || back {
        navigate_controller_panel(bp, forward);
    }
}

// Original procedural teaching diagrams. Labels are examples, not live or saved bindings.
fn paint_example(p: &Painter, zone: Rect, u: f32, page: GuidePage) {
    if !zone.is_positive() {
        return;
    }
    let p = p.with_clip_rect(zone.intersect(p.clip_rect()));
    let c = zone.center();
    if page.illustration() == Illustration::Controller {
        let size = (zone.height() / 1.1).min(320.0 * u);
        let body = Rect::from_center_size(c, vec2(size * 1.68, size * 0.71));
        p.rect(
            body,
            paint::radius(size * 0.26),
            WELL,
            Stroke::new(3.0 * u, INK),
            StrokeKind::Inside,
        );
        let mark = size * 0.07;
        let cross = c - vec2(size * 0.43, 0.0);
        for v in [vec2(mark * 2.6, mark * 0.72), vec2(mark * 0.72, mark * 2.6)] {
            p.rect_filled(
                Rect::from_center_size(cross, v),
                paint::radius(2.0 * u),
                INK,
            );
        }
        let buttons = c + vec2(size * 0.42, 0.0);
        for d in [
            vec2(-1.0, 0.0),
            vec2(0.0, 1.0),
            vec2(1.0, 0.0),
            vec2(0.0, -1.0),
        ] {
            p.circle_filled(buttons + d * mark * 1.15, mark * 0.55, BLUE);
        }
    } else {
        let rows: &[(&str, &str)] = match page.illustration() {
            Illustration::CommandTypes => &[
                ("B", t!("Gamepad button")),
                ("↵", t!("Keyboard key")),
            ],
            Illustration::BindingList => {
                &[("B", t!("Start")), ("X", t!("Space"))]
            }
            _ => &[("A", t!("Left click"))],
        };
        for (i, (source, target)) in rows.iter().enumerate() {
            let dy = (i as f32 - (rows.len() - 1) as f32 / 2.0) * 92.0 * u;
            let at = c + vec2(-244.0 * u, dy);
            p.circle_filled(at, 28.0 * u, BLUE);
            p.text(
                at,
                Align2::CENTER_CENTER,
                *source,
                w::font_bold(27.0 * u),
                BODY,
            );
            p.text(
                c + vec2(-48.0 * u, dy),
                Align2::CENTER_CENTER,
                icons::ARROW_RIGHT,
                w::font(44.0 * u),
                INK,
            );
            let value = Rect::from_center_size(c + vec2(166.0 * u, dy), vec2(286.0, 56.0) * u);
            p.rect_filled(value, paint::radius(4.0 * u), STRIP);
            paint::line(
                &p,
                value.center(),
                Align2::CENTER_CENTER,
                target,
                w::font(24.0 * u),
                INK,
                value.width() - 12.0 * u,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_burst_has_three_absolute_deadlines_and_stops() {
        let ctx = egui::Context::default();
        let start = Instant::now();
        let mut state = SettingsState::default();
        let mut reads = 0;
        for (ms, expected_reads, settled) in [
            (0,1,false), (159,1,false), (160,2,false), (599,2,false),
            (600,3,false), (1299,3,false), (1300,4,true), (2200,4,true),
        ] {
            let result = state.observe_controllers_with(2, &ctx, start + Duration::from_millis(ms), || {
                reads += 1;
                Default::default()
            });
            assert_eq!((reads, result.1), (expected_reads, settled));
        }
        // A changed count starts a new burst. A late frame samples once.
        assert!(!state.observe_controllers_with(1, &ctx, start + Duration::from_millis(2300), Default::default).1);
        assert!(state.observe_controllers_with(1, &ctx, start + Duration::from_millis(4000), Default::default).1);
    }

    #[test]
    fn w49_inventory_same_count_transport_refreshes_on_steady_deadline() {
        use client::ConnectionKind::{Wired, Wireless};
        let ctx = egui::Context::default();
        let start = Instant::now();
        let mut state = SettingsState::default();
        let snapshot = |connection| client::DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![client::DetectedController {
                id: "synthetic-same-count".into(), name: "Twin".into(),
                family: client::ControllerFamily::Generic, vendor_id: 1, product_id: 2,
                connection, slot: None, battery_percent: None, backend: "SDL3",
                has_rumble: false, has_gyro: false, live: Default::default(),
            }],
            note: None,
        };
        for ms in [0, 160, 600, 1300] {
            let (observed, _) = state.observe_controllers_with(1, &ctx,
                start + Duration::from_millis(ms), || snapshot(Wired));
            assert_eq!(observed.controllers[0].connection, Wired);
        }
        let (observed, _) = state.observe_controllers_with(1, &ctx,
            start + Duration::from_millis(4300), || panic!("steady interval not yet elapsed"));
        assert_eq!(observed.controllers[0].connection, Wired);
        let (observed, settled) = state.observe_controllers_with(1, &ctx,
            start + Duration::from_millis(4301), || snapshot(Wireless));
        assert!(settled);
        assert_eq!(observed.controllers[0].connection, Wireless);
    }

    fn fixture() -> BigPicture {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp
    }

    #[test]
    fn w198_controller_hub_function_keys_match_explicit_tab_owners() {
        assert_eq!(family_shortcut(true, false), Some((HubProfile::Xbox, XBOX)));
        assert_eq!(family_shortcut(false, true), Some((HubProfile::SteamOs, STEAMOS)));
        assert_eq!(family_shortcut(false, false), None);
        assert_eq!(family_shortcut(true, true), None);
    }

    #[test]
    fn w198_controller_rail_requires_explicit_hub_activation_before_scoring() {
        let mut bp = fixture();
        assert!(bp.settings.controller_hub.is_none());
        open_hub(&mut bp);
        let hub = bp.settings.controller_hub.as_ref().unwrap();
        assert_eq!((hub.pane, hub.profile), (HubPane::Overview, HubProfile::SteamOs));
        assert!(back_hub(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_ENTRY)));
    }

    #[test]
    fn w195_gap3_only_a_horizontal_handoff_between_tabs_selects_a_family() {
        let x = Some(controller_calibration_row_id(XBOX));
        let deck = Some(controller_calibration_row_id(STEAMOS));
        let source = Some(controller_calibration_row_id(HUB_LAYOUT));
        assert_eq!(profile_step(x, deck), Some(HubProfile::SteamOs));
        assert_eq!(profile_step(deck, x), Some(HubProfile::Xbox));
        for (from, to) in [
            (x, x),
            (deck, deck),
            (source, x),
            (deck, source),
            (None, deck),
        ] {
            assert_eq!(profile_step(from, to), None);
        }
    }

    #[test]
    fn w195_gap3_compact_fallback_replaces_only_full_page_focus_ids() {
        let mut bp = fixture();
        open_hub(&mut bp);
        for (from, to) in [
            (XBOX, STEAMOS),
            ("ctrl-hub-gyro", HUB_QUICK),
            (HUB_GUIDE, HUB_GUIDE),
        ] {
            bp.focus.current = Some(controller_calibration_row_id(from));
            restore_legacy_focus(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(to)));
        }
    }

    #[test]
    fn w195_gap3_scaled_column_tabs_and_terminal_controls_fit_content() {
        for u in [0.75, 1.0, 1.25] {
            let origin = pos2(17.0, 75.0);
            let view = Rect::from_min_size(origin, vec2(1920.0, 800.0) * u);
            let sheet = Sheet { view, u };
            let layout = sheet.column(204.0, 99.0);
            assert_eq!(layout.center().x, view.center().x);
            assert!((layout.left() - view.left() - 327.0 * u).abs() < 0.01);
            assert!(
                sheet.region(480.0, 22.0, 410.0, 64.0).right()
                    < sheet.region(895.0, 22.0, 548.0, 64.0).left()
            );
            assert!(sheet.column(659.0, 87.0).bottom() <= view.bottom());
            assert!(sheet.nav(false).right() < sheet.nav(true).left());
            assert!(view.contains_rect(sheet.nav(false)) && view.contains_rect(sheet.nav(true)));
        }
    }

    #[test]
    fn w195_gap3_reuses_host_reference_gate_and_respects_accessibility() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 78.0), pos2(1920.0, 1004.0));
        let gate = |scale, steam_launcher, accessible| {
            gap1a::Reference::detect(screen, view, scale, 1.0, steam_launcher, || accessible).is_some()
        };
        assert!(gate(1.8, true, true));
        assert!(!gate(1.8, false, true));
        assert!(!gate(1.8, true, false));
        assert!(gate(2.2, true, true));
    }

    #[test]
    fn w195_gap3_hub_guide_walks_all_five_pages_and_restores_its_exact_owner() {
        let mut bp = fixture();
        bp.settings.last_row_index = Some(5);
        bp.scroller("rows").pos = 79.0;
        open_hub(&mut bp);
        bp.settings.controller_hub.as_mut().unwrap().profile = HubProfile::Xbox;
        bp.settings.last_row_index = Some(4);
        bp.scroller("rows").pos = 33.0;
        assert!(open_hub_guide(&mut bp));
        assert!(bp.settings.controller_hub.is_none());
        assert!(!open_hub_guide(&mut bp));
        for n in 1..=5 {
            let Some(ControllerPanel::Guide(p)) = current_controller_panel(&bp) else {
                panic!("missing guide");
            };
            assert_eq!(p.number(), n);
            assert!(navigate_controller_panel(&mut bp, true));
        }
        apply_controller_calibration_transition(&mut bp);
        let hub = bp.settings.controller_hub.as_ref().unwrap();
        assert_eq!(
            (hub.pane, hub.profile),
            (HubPane::Overview, HubProfile::Xbox)
        );
        assert_eq!(
            bp.focus.current,
            Some(controller_calibration_row_id(HUB_GUIDE))
        );
        assert_eq!(bp.settings.last_row_index, Some(4));
        assert_eq!(bp.scroller("rows").pos, 33.0);
        assert!(back_hub(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(
            bp.focus.current,
            Some(controller_calibration_row_id(HUB_ENTRY))
        );
        assert_eq!(bp.scroller("rows").pos, 79.0);
    }

    #[test]
    fn w195_gap3_help_does_not_steal_child_or_root_navigation() {
        let mut bp = fixture();
        assert!(!open_hub_guide(&mut bp));
        open_hub(&mut bp);
        enter_hub_pane(&mut bp, HubPane::Layout);
        assert!(!open_hub_guide(&mut bp));
        assert!(back_hub(&mut bp));
        assert!(back_hub(&mut bp));
        assert!(open_controller_panel(&mut bp, ControllerPanel::GUIDE));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert_eq!(
            bp.focus.current,
            Some(controller_calibration_row_id(panel_entry(
                ControllerPanel::GUIDE
            )))
        );
    }
}

// The official inventory and its advanced settings are different pages (gap18).
// Project real rows: never synthesize a controller, change its transport, or
// relabel an input test as device details. Other skins keep the flat list.
pub(super) mod inventory {
    use super::*;
    pub(in crate::bigpicture::settings) const ADVANCED: &str = "ctrl-gap18-advanced";
    const BACK: &str = "ctrl-gap18-back";
    pub(in crate::bigpicture::settings) const ADD: &str = "ctrl-gap18-add";

    pub(in crate::bigpicture::settings) fn title() -> &'static str { t!("Advanced settings") }

    fn inventory_root(bp: &BigPicture) -> bool {
        controller_calibration_scope(bp) && bp.settings.controller_hub.is_none()
            && !controller_calibration_active(bp) && bp.settings.input_test.is_none()
    }

    pub(in crate::bigpicture::settings) fn enter(bp: &mut BigPicture) {
        if !inventory_root(bp) || bp.settings.gap18_advanced_parent.is_some() { return; }
        super::super::pad_details::retire_order_view();
        let parent = hub_bookmark(bp);
        bp.settings.gap18_advanced_parent = Some(parent);
        hub_focus(bp, BACK, None);
    }

    pub(in crate::bigpicture::settings) fn back(bp: &mut BigPicture) -> bool {
        if !inventory_root(bp) { return false; }
        let Some(parent) = bp.settings.gap18_advanced_parent.take() else { return false };
        super::super::pad_details::retire_order_view();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::bigpicture::odin::controller_target::diagnostics::finish(bp);
        hub_focus(bp, ADVANCED, Some(parent));
        true
    }

    // A density/accessibility change must not strand focus on a reference-only ID.
    pub(in crate::bigpicture::settings) fn restore_flat(bp: &mut BigPicture) {
        if inventory_root(bp) && let Some(parent) = bp.settings.gap18_advanced_parent.take() {
            super::super::pad_details::retire_order_view();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            crate::bigpicture::odin::controller_target::diagnostics::finish(bp);
            hub_focus(bp, "ctrl-refresh", Some(parent));
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct AddControllerScope {
        page_epoch: u64,
        arrived: u64,
        viewport: egui::ViewportId,
        account: Option<model::SteamId>,
        login_epoch: u64,
    }

    impl AddControllerScope {
        fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Self {
            Self { page_epoch: bp.page_focus_epoch, arrived: bp.page_since.to_bits(),
                viewport: ctx.viewport_id(), account: crate::bigpicture::identity::viewer(&f.app.state),
                login_epoch: f.app.state.launch_epoch }
        }
        fn same_page(self, bp: &BigPicture) -> bool {
            self.page_epoch == bp.page_focus_epoch && self.arrived == bp.page_since.to_bits()
                && self.viewport == egui::ViewportId::ROOT
                && bp.is_steam_skin() && !bp.in_game() && bp.page() == Page::Settings
        }
    }

    pub(in crate::bigpicture::settings) struct AddControllerVisit {
        scope: AddControllerScope,
        parent: HubBookmark,
        focus_pending: bool,
    }

    fn bluetooth_row(key: &str) -> Id {
        Id::unique(("bp-set-row", BLUETOOTH, key))
    }

    // No implicit scan, pairing or radio change. Take the user into the
    // actual managed Bluetooth action body, preserving the original inventory
    // bookmark. The real Bluetooth page still owns all hardware actions.
    fn open_add(bp: &mut BigPicture, scope: AddControllerScope) {
        if !inventory_root(bp) || bp.settings.gap18_advanced_parent.is_some()
            || !scope.same_page(bp)
            || bp.focus.current != Some(controller_calibration_row_id(ADD))
            || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        { return; }
        let parent = hub_bookmark(bp);
        bp.focus.take_press();
        bp.focus.clear_page_geometry();
        bp.settings.open_at(BLUETOOTH);
        bp.settings.add_controller_visit = Some(AddControllerVisit { scope, parent, focus_pending: true });
        // Read-only recovery is always the initial safe target until the
        // actual live row projection says Scan or an explicit Off toggle is available.
        let row = bluetooth_row("bt-refresh");
        bp.focus.current = Some(row);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(row);
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
        bp.settings.pending_step = None;
        bp.settings.bluetooth_transition_focus = Some((row, None));
        let scroll = bp.scroller("rows");
        scroll.pos = 0.;
        scroll.target = 0.;
    }

    fn add_focus_target(rows: &[Row]) -> Option<Id> {
        // Raw Bluetooth rows are already projected from a fresh adapter
        // snapshot. Unknown/off/blocked recovery removes the scan action.
        // Never derive hardware state from cached device names or row order.
        let has_button = |wanted: &str| rows.iter().any(|row| matches!(row,
            Row::Button { key, .. } if key == wanted));
        if has_button("bt-scan") {
            return Some(bluetooth_row("bt-scan"));
        }
        if rows.iter().any(|row| matches!(row,
            Row::Toggle { key, enabled: true, on: false, .. } if key == "bt-power"))
        {
            // Focus is not consent. A separate explicit A/touch must spend
            // the original power row's own current snapshot guard.
            return Some(bluetooth_row("bt-power"));
        }
        has_button("bt-refresh").then(|| bluetooth_row("bt-refresh"))
    }

    fn prepare_add_focus(bp: &mut BigPicture, scope: AddControllerScope, enabled: bool, rows: &[Row]) {
        if bp.settings.add_controller_visit.as_ref().is_some_and(|visit|
            visit.scope != scope || !scope.same_page(bp) || bp.settings.section != BLUETOOTH)
        {
            bp.settings.add_controller_visit = None;
            return;
        }
        if !enabled || !bp.settings.add_controller_visit.as_ref().is_some_and(|visit| visit.focus_pending) {
            return;
        }
        let row = add_focus_target(rows).unwrap_or_else(|| nav_id(BLUETOOTH));
        if let Some(visit) = bp.settings.add_controller_visit.as_mut() { visit.focus_pending = false; }
        // The incoming command belonged to Add, not this newly registered row.
        // Focus only once; later adapter refreshes must not steal the user's focus.
        bp.focus.take_press();
        bp.focus.redirect_direction(row);
        bp.settings.last_focus = Some(row);
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
        bp.settings.pending_step = None;
    }

    pub(in crate::bigpicture::settings) fn observe_add_rows(
        bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, steam_skin: bool, rows: &[Row],
    ) {
        let scope = AddControllerScope::current(bp, f, ctx);
        let enabled = steam_skin && !f.app.exiting && !f.app.demo
            && super::super::super::handoff::focused(ctx) && !ctx.will_discard()
            && bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog
            && !bp.osk_open() && bp.settings.bluetooth_overview_parent.is_none()
            && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !f.app.overlay.is_visible() && f.app.launch_popup.is_none()
            && bp.settings.eject_confirm.is_none() && bp.settings.signout_guard.is_none()
            && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings);
        prepare_add_focus(bp, scope, enabled, rows);
    }

    pub(in crate::bigpicture::settings) fn back_add(bp: &mut BigPicture) -> bool {
        let Some(visit) = bp.settings.add_controller_visit.as_ref() else { return false };
        if !visit.scope.same_page(bp) || bp.settings.section != BLUETOOTH {
            bp.settings.add_controller_visit = None;
            return false;
        }
        if bp.menu.is_some() || bp.quick_access.is_some() || bp.launch_dialog
            || bp.osk_open() || bp.settings.bluetooth_overview_parent.is_some()
            || bp.pin_modal_open() || bp.is_lock_screen_active()
            || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
            || bp.settings.eject_confirm.is_some() || bp.settings.signout_guard.is_some()
            || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        {
            return false;
        }
        let Some(visit) = bp.settings.add_controller_visit.take() else { return false };
        // Same normal section departure as the rail, including retiring any
        // explicitly started scan. No new command, device or synthetic row.
        bp.focus.take_press();
        bp.focus.clear_page_geometry();
        bp.settings.open_at(CONTROLLER);
        hub_focus(bp, ADD, Some(visit.parent));
        apply_controller_calibration_transition(bp);
        true
    }

    // Valve's public controller page uses different localization tokens for
    // the field title and the actual short action. Keep the existing local
    // title fallback and resolve the exact short action token independently.
    pub(in crate::bigpicture::settings) fn add_title() -> String {
        i18n::steam_loc_or("#Settings_Controller_AddANewController", t!("Add a controller"))
    }

    pub(in crate::bigpicture::settings) fn add_button_label() -> String {
        i18n::steam_loc_or("#Settings_Controller_AddANewController_Button", t!("Add Controller"))
    }

    pub(in crate::bigpicture::settings) fn root_actions() -> [Row; 2] {
        [
            action_row(ADD, "", &add_title(), act(|bp, f, ctx| {
                if !f.app.exiting && !f.app.demo && super::super::super::handoff::focused(ctx) && !ctx.will_discard() {
                    open_add(bp, AddControllerScope::current(bp, f, ctx));
                    ctx.request_repaint();
                }
            })),
            action_row(ADVANCED, "", title(), act(|bp, _, _| enter(bp))),
        ]
    }

    pub(in crate::bigpicture::settings) fn project(rows: Vec<Row>, advanced: bool) -> Vec<Row> {
        let Some(end_inventory) = rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == "ctrl-refresh"))
        else { return rows };
        if !matches!(rows.first(), Some(Row::Info { .. })) { return rows; }
        let mut visible = Vec::new();
        if advanced {
            visible.push(action_row(BACK, icons::CARET_LEFT, t!("Back to Controller"),
                act(|bp, _, _| { back(bp); })));
        }
        for (index, row) in rows.into_iter().enumerate() {
            let device = index < end_inventory && (matches!(&row, Row::Info { .. })
                || matches!(&row, Row::Button { key, .. } if key.starts_with("ctrl-w13-device-")));
            let entry = matches!(&row, Row::Button { key, .. } if key == ADD || key == ADVANCED);
            if !entry && device != advanced {
                visible.push(row);
            }
        }
        if !advanced {
            visible.extend(root_actions());
        }
        visible
    }

    pub(in crate::bigpicture::settings) fn action<'a>(key: &str, label: &'a str) -> Option<(&'a str, &'static str)> {
        match key {
            // The root row carries the localized field title. The button is
            // a separate short caption on the same semantic row, not another
            // navigation target. The painter resolves its official token.
            ADD => Some((label, t!("Add Controller"))),
            key if key.starts_with("ctrl-w13-device-") => Some((label, t!("Details"))),
            ADVANCED => Some((label, t!("Show advanced settings"))),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn root() -> BigPicture {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp
        }
        fn synthetic_scope(bp: &BigPicture) -> AddControllerScope {
            AddControllerScope { page_epoch: bp.page_focus_epoch, arrived: bp.page_since.to_bits(),
                viewport: egui::ViewportId::ROOT, account: Some(42), login_epoch: 7 }
        }
        fn keys(rows: &[Row]) -> Vec<&str> {
            rows.iter().map(|r| match r {
                Row::Info { .. } => "#info",
                Row::Button { key, .. } => key.as_str(),
                _ => "#other",
            }).collect()
        }
        #[test]
        fn w201_gap18_inventory_groups_keep_real_routes_and_empty_device_count() {
            let rows = || vec![
                Row::Info { label: "Connected".into(), value: "0".into() }, controller_refresh_row(),
                action_row(HUB_ENTRY, "", "Layout", act(|_,_,_| {})),
                action_row(CONTROLLER_CALIBRATION_ENTRY, "", "Calibration", act(|_,_,_| {})),
            ];
            let inventory = project(rows(), false);
            assert_eq!(keys(&inventory), ["#info", ADD, ADVANCED]);
            assert!(matches!(&inventory[0], Row::Info { value, .. } if value == "0"));
            assert_eq!(keys(&project(rows(), true)), [BACK, "ctrl-refresh", HUB_ENTRY, CONTROLLER_CALIBRATION_ENTRY]);
            let mut limited = rows();
            limited.insert(1, Row::Info { label: "Detected pad".into(), value: "Input unavailable".into() });
            assert_eq!(keys(&project(limited, false)), ["#info", "#info", ADD, ADVANCED]);
        }
        #[test]
        fn ui_w13_inventory_projection_removes_root_diagnostics_duplicate_tests_and_tuning() {
            let fixture = || vec![
                Row::Info { label: "Controllers".into(), value: "2".into() },
                action_row("ctrl-w13-device-a", "", "Twin", act(|_, _, _| {})),
                action_row("ctrl-w13-device-b", "", "Twin", act(|_, _, _| {})),
                controller_refresh_row(),
                Row::Info { label: "diagnostics".into(), value: "fixture".into() },
                action_row("ctrl-order-fixture", "", "Order", act(|_, _, _| {})),
                action_row(CONTROLLER_CALIBRATION_ENTRY, "", "Calibration", act(|_, _, _| {})),
            ];
            assert_eq!(keys(&project(fixture(), false)),
                ["#info", "ctrl-w13-device-a", "ctrl-w13-device-b", ADD, ADVANCED]);
            assert_eq!(keys(&project(fixture(), true)),
                [BACK, "ctrl-refresh", "#info", "ctrl-order-fixture", CONTROLLER_CALIBRATION_ENTRY]);
        }

        #[test]
        fn w201_gap18_back_restores_inventory_focus_and_scroll_before_page_pop() {
            let mut bp = root();
            bp.settings.last_row_index = Some(2);
            bp.scroller("rows").pos = 32.;
            bp.scroller("rows").target = 44.;
            enter(&mut bp);
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(BACK)));
            assert!(consume_active_settings_back(&mut bp));
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(ADVANCED)));
            assert_eq!(bp.settings.last_row_index, Some(2));
            assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (32.,44.));
            assert!(!back(&mut bp));
        }
        #[test]
        fn w201_gap18_add_only_navigates_and_flat_fallback_drops_transient_layer() {
            let mut bp = root();
            enter(&mut bp);
            restore_flat(&mut bp);
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-refresh")));
            bp.focus.current = Some(controller_calibration_row_id(ADD));
            let scope = synthetic_scope(&bp);
            open_add(&mut bp, scope);
            assert_eq!(bp.settings.section, BLUETOOTH);
            assert_eq!(bp.focus.current, Some(bluetooth_row("bt-refresh")));
            assert!(bp.settings.bt_scan.is_none());
            assert!(bp.settings.bt_rx.is_none());
            assert!(consume_active_settings_back(&mut bp));
            assert_eq!(bp.settings.section, CONTROLLER);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(ADD)));
            assert!(bp.settings.add_controller_visit.is_none());
        }

        fn route_rows(power: Option<(bool, bool)>, can_scan: bool) -> Vec<Row> {
            let never = || act(|_, _, _| panic!("navigation must never dispatch a Bluetooth action"));
            let mut rows = vec![];
            if let Some((on, enabled)) = power {
                rows.push(toggle_enabled("bt-power", "Bluetooth", "", on, enabled, never()));
            }
            if can_scan { rows.push(action_row("bt-scan", "", "Scan", never())); }
            rows.push(action_row("bt-refresh", "", "Refresh", never()));
            rows
        }

        #[test]
        fn w52_add_controller_routes_real_actions_once_and_restores_bookmark() {
            for (power, can_scan, expected) in [
                (Some((true, true)), true, "bt-scan"),
                (Some((false, true)), false, "bt-power"),
                (Some((false, false)), false, "bt-refresh"),
                (None, false, "bt-refresh"),
            ] {
                let mut bp = root();
                let scope = synthetic_scope(&bp);
                let add = controller_calibration_row_id(ADD);
                bp.focus.current = Some(add);
                bp.settings.last_row_index = Some(6);
                bp.scroller("rows").pos = 37.0;
                bp.scroller("rows").target = 42.0;
                open_add(&mut bp, scope);
                assert_eq!(bp.focus.current, Some(bluetooth_row("bt-refresh")));
                assert_eq!(bp.settings.section, BLUETOOTH);
                assert!(bp.settings.bt_scan.is_none() && bp.settings.bt_rx.is_none());
                assert!(bp.settings.bt_pair_session.is_none());
                let rows = route_rows(power, can_scan);
                prepare_add_focus(&mut bp, scope, false, &rows);
                assert_eq!(bp.focus.current, Some(bluetooth_row("bt-refresh")), "covered pass cannot move focus");
                prepare_add_focus(&mut bp, scope, true, &rows);
                assert_eq!(bp.focus.current, Some(bluetooth_row(expected)));
                assert_eq!(bp.settings.last_focus, bp.focus.current);
                let user_choice = bluetooth_row("bt-refresh");
                bp.focus.current = Some(user_choice);
                prepare_add_focus(&mut bp, scope, true, &route_rows(Some((true, true)), true));
                assert_eq!(bp.focus.current, Some(user_choice), "later probe cannot steal selected focus");
                assert!(bp.settings.bt_scan.is_none() && bp.settings.bt_rx.is_none());
                assert!(consume_active_settings_back(&mut bp));
                assert_eq!(bp.settings.section, CONTROLLER);
                assert_eq!(bp.focus.current, Some(add));
                assert_eq!(bp.settings.last_row_index, Some(6));
                assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (37.0, 42.0));
                assert!(!back_add(&mut bp), "the original entry can return only once");
            }
        }

        #[test]
        fn w52_add_controller_retires_stale_login_and_does_not_own_plain_bluetooth() {
            let mut bp = root();
            let scope = synthetic_scope(&bp);
            open_add(&mut bp, scope);
            assert_eq!(bp.settings.section, CONTROLLER, "another row cannot invoke Add");
            let add = controller_calibration_row_id(ADD);
            bp.focus.current = Some(add);
            open_add(&mut bp, scope);
            let other = AddControllerScope { login_epoch: scope.login_epoch + 1, ..scope };
            prepare_add_focus(&mut bp, other, true, &route_rows(Some((true, true)), true));
            assert!(bp.settings.add_controller_visit.is_none());
            assert_eq!(bp.focus.current, Some(bluetooth_row("bt-refresh")));
            assert!(!back_add(&mut bp));
            bp.settings.open_at(CONTROLLER);
            bp.focus.current = Some(add);
            open_add(&mut bp, scope);
            bp.settings.open_at(CONTROLLER);
            prepare_add_focus(&mut bp, scope, true, &[]);
            assert!(bp.settings.add_controller_visit.is_none());
            bp.settings.open_at(BLUETOOTH);
            assert!(!back_add(&mut bp), "ordinary Bluetooth rail navigation has no Add bookmark");
        }

        #[test]
        fn w53_add_controller_wrapped_cta_rejects_same_frame_boundary_detour() {
            use crate::bigpicture::settings::dropdowns::{W21BodyActivation, W21BodyInput};
            use egui::{Event, FontId, Modifiers, PointerButton, RawInput};

            let id = controller_calibration_row_id(ADD);
            for scale in [1.0_f32, 1.5, 1.42 * 1.5] {
                let ctx = egui::Context::default();
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
                let mut bp = root();
                bp.focus.current = Some(id);
                let probe = Rect::from_min_size(
                    pos2(300.0, 120.0),
                    vec2(364.0 * scale, settings_action_card_height(0.0, scale)),
                );
                let provisional = gap18_add_inventory_field(probe, scale, None, 0.0).unwrap();
                let mut row = probe;
                let mut field = provisional;
                let mut out = ctx.run_ui(
                    RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        let title = layout_wrapped(
                            ui.painter(),
                            "Ajouter une nouvelle manette sans fil a la liste des manettes disponibles",
                            FontId::proportional(19.0 * scale),
                            Color32::WHITE,
                            provisional.title.width(),
                            4,
                        );
                        let caption = layout_wrapped(
                            ui.painter(),
                            "Ajouter une manette",
                            FontId::proportional(16.0 * scale),
                            Color32::WHITE,
                            provisional.button.width() - 16.0 * scale,
                            2,
                        );
                        assert!(title.rows.len() >= 2);
                        assert_eq!(caption.rows.len(), 2);
                        let required = caption.size().y + 6.0 * scale;
                        let min_title = title.size().y.max(
                            if required > provisional.button.height() { required } else { 0.0 },
                        );
                        let height = settings_action_card_height(min_title, scale);
                        row = Rect::from_min_size(probe.min, vec2(probe.width(), height));
                        field = gap18_add_inventory_field(row, scale, None, required).unwrap();
                        assert!(field.button.height() >= caption.size().y);
                        assert!(field.title.height() >= title.size().y);
                        assert_eq!(field.button.x_range(), provisional.button.x_range());
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);

                let mut frame = |events, confirm| {
                    let mut activation = W21BodyActivation::None;
                    let mut out = ctx.run_ui(
                        RawInput { screen_rect: Some(screen), focused: true, events, ..Default::default() },
                        |ui| {
                            bp.focus.begin(ui, None, confirm);
                            let body = W21BodyInput {
                                native: true, active: true, scrolling: false, direction: None,
                                clip: screen, reveal: std::cell::Cell::new(None),
                            };
                            let hit = body.focus_item(&mut bp.focus, ui, id, row, screen);
                            activation = gap18_add_inventory_activation(
                                &body, ui, id, &hit, row, Some(field.button),
                            );
                            bp.focus.end(&[], id);
                        },
                    );
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    activation
                };
                let on = pos2(field.button.left() + 0.75, field.button.center().y);
                let off = on - vec2(1.5, 0.0);
                assert!(field.button.contains(on) && !field.button.contains(off));
                let button = |pos, pressed| Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                assert_eq!(frame(vec![], false), W21BodyActivation::None);
                assert_eq!(
                    frame(vec![Event::PointerMoved(on), button(on, true)], false),
                    W21BodyActivation::None,
                );
                assert_eq!(
                    frame(
                        vec![Event::PointerMoved(off), Event::PointerMoved(on), button(on, false)],
                        false,
                    ),
                    W21BodyActivation::None,
                    "drag escaped the painted CTA at scale {scale}",
                );
                assert_eq!(frame(vec![], false), W21BodyActivation::None);
                assert_eq!(
                    frame(
                        vec![Event::PointerMoved(off), Event::PointerMoved(on), button(on, true)],
                        false,
                    ),
                    W21BodyActivation::None,
                );
                assert_eq!(
                    frame(vec![button(on, false), Event::PointerGone], false),
                    W21BodyActivation::Pointer,
                );
                assert_eq!(frame(vec![], true), W21BodyActivation::Confirm);
            }
        }


        #[test]
        fn m50q_add_cta_scale_reflow_retires_old_contact_before_fresh_action() {
            use crate::bigpicture::settings::dropdowns::{W21BodyActivation as Act, W21BodyInput};
            use egui::{Event, Modifiers, PointerButton, RawInput, Sense};
            let id = controller_calibration_row_id(ADD);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(880., 360.));
            let old = Rect::from_min_size(pos2(240., 45.), vec2(600., 90.));
            let new = Rect::from_min_size(old.min, vec2(600., 158.));
            let before = gap18_add_inventory_field(old, 1.0, None, 46.).unwrap().button;
            let after = gap18_add_inventory_field(new, 1.5, None, 88.).unwrap().button;
            // The pressed pixel stays in both faces: neither exit nor a new row ID
            // explains rejection. Only the changed measured geometry retires it.
            let at = before.intersect(after).center();
            assert!(before.contains(at) && after.contains(at) && before != after);
            let press = |pressed| Event::PointerButton {
                pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let mut tick = 1.;
            let mut frame = |row, target, active, confirm, events| {
                tick += 1. / 60.;
                let mut observed = None;
                let mut out = ctx.run_ui(RawInput {
                    screen_rect: Some(screen), focused: true, time: Some(tick),
                    events, ..Default::default()
                }, |ui| {
                    let response = ui.interact(row, id, Sense::click());
                    let hit = Hit { focused: true, activated: confirm, glow: 1.,
                        response: Some(response) };
                    let body = W21BodyInput { native: true, active, scrolling: false,
                        direction: None, clip: screen, reveal: std::cell::Cell::new(None) };
                    observed = Some(gap18_add_inventory_activation(&body, ui, id, &hit, row, Some(target)));
                });
                textures.finish(&mut out);
                observed.unwrap()
            };
            assert_eq!(frame(old, before, true, false, vec![Event::PointerMoved(at)]), Act::None);
            assert_eq!(frame(old, before, true, false, vec![press(true)]), Act::None);
            assert_eq!(frame(new, after, true, false, vec![]), Act::None);
            assert_eq!(frame(new, after, true, false, vec![press(false)]), Act::None);
            assert_eq!(frame(new, after, true, false, vec![]), Act::None);
            assert_eq!(frame(new, after, true, false, vec![press(true)]), Act::None);
            assert_eq!(frame(new, after, true, false, vec![press(false)]), Act::Pointer);
            assert_eq!(frame(new, after, true, true, vec![]), Act::Confirm);
        }


        #[test]
        fn m50q_advanced_listed_back_closes_only_the_current_sheet_then_parent() {
            // The controller repeat menu has a real semantic role; the step
            // fixture deliberately panics if any preference write is attempted.
            for (width, scale) in [(560.0, 1.0), (440.0, 1.5)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = root();
                bp.settings.last_row_index = Some(2);
                bp.scroller("rows").pos = 31.;
                bp.scroller("rows").target = 43.;
                enter(&mut bp);
                apply_controller_calibration_transition(&mut bp);
                let row = controller_calibration_row_id("ctrl-repeat");
                bp.focus.current = Some(row);
                let screen = Rect::from_min_size(pos2(0., 0.), vec2(width, 360.));
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(1.),
                    ..Default::default()
                }, |ui| {
                    let step = menu_step(["Slow", "Medium", "Fast"], Some(1),
                        |_,_,_,_| panic!("Back must not persist repeat speed"));
                    route_listed_setting_row(&mut bp, &ctx, row, "Held button repeat",
                        "Medium", true, true, step);
                    let _ = bp.settings.listed_dropdown.draw(ui, screen, scale,
                        &SettingsDropdownFrame::default(), None);
                });
                textures.finish(&mut out);
                assert!(bp.settings.listed_dropdown.is_open());
                assert!(bp.settings.gap18_advanced_parent.is_some());
                assert!(consume_active_settings_back(&mut bp));
                assert!(!bp.settings.listed_dropdown.is_open());
                assert!(bp.settings.gap18_advanced_parent.is_some());
                assert_eq!(bp.focus.current, Some(row));
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(2.),
                    ..Default::default()
                }, |_| {});
                textures.finish(&mut out);
                assert!(consume_active_settings_back(&mut bp));
                apply_controller_calibration_transition(&mut bp);
                assert!(bp.settings.gap18_advanced_parent.is_none());
                assert_eq!(bp.focus.current, Some(controller_calibration_row_id(ADVANCED)));
                assert_eq!(bp.settings.last_row_index, Some(2));
                assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (31.,43.));
            }
        }

        #[test]
        fn w52_add_controller_native_body_accepts_a_or_fresh_touch_at_each_scale() {
            use crate::bigpicture::settings::dropdowns::{W21BodyActivation, W21BodyInput};
            let id = controller_calibration_row_id(ADD);
            for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 500.0));
                let row = Rect::from_min_size(pos2(310.0, 120.0), vec2(550.0, 64.0 * scale));
                let field = gap18_add_inventory_field(row, scale, None, 0.0).expect("Add action field");
                assert!(field.button.is_positive() && row.contains_rect(field.button));
                assert!(field.title.is_positive() && row.contains_rect(field.title));
                assert!(field.title.right() <= field.button.left());
                let actions=root_actions();
                let Row::Button {key,label,..}=&actions[0] else {panic!("real Add row")};
                assert_eq!(key,ADD);
                assert!(!label.is_empty());
                assert_eq!(label,&add_title());
                assert_eq!(action(ADD,label),Some((label.as_str(),t!("Add Controller"))));
                assert!(!add_button_label().is_empty());
                for touch in [false, true] {
                    let ctx = egui::Context::default();
                    let mut bp = root();
                    bp.focus.current = Some(id);
                    let scope = synthetic_scope(&bp);
                    let mut frame = |confirm, events, active| {
                        let mut accepted = false;
                        let mut out = ctx.run_ui(
                            egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, confirm);
                                let input = W21BodyInput { native: true, active, scrolling: false,
                                    direction: None, clip: screen, reveal: std::cell::Cell::new(None) };
                                let hit = input.focus_item(&mut bp.focus, ui, id, row, screen);
                                let activation = gap18_add_inventory_activation(
                                    &input, ui, id, &hit, row, Some(field.button));
                                accepted |= activation != W21BodyActivation::None;
                                bp.focus.end(&[], id);
                            });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        if accepted { open_add(&mut bp, scope); }
                        accepted
                    };
                    let pointer = |pressed| vec![
                        egui::Event::PointerMoved(field.button.center()),
                        egui::Event::PointerButton { pos: field.button.center(), button: egui::PointerButton::Primary,
                            pressed, modifiers: egui::Modifiers::NONE },
                    ];
                    assert!(!frame(false, vec![], true));
                    // A click on the restored title is not a second button.
                    let title_pointer=|pressed|vec![
                        egui::Event::PointerMoved(field.title.center()),
                        egui::Event::PointerButton {pos:field.title.center(),button:egui::PointerButton::Primary,
                            pressed,modifiers:egui::Modifiers::NONE},
                    ];
                    assert!(!frame(false,title_pointer(true),true));
                    assert!(!frame(false,title_pointer(false),true));
                    assert!(!frame(false,vec![],true));
                    // A contact begun on the title cannot become an action by
                    // releasing on the CTA (nor may a CTA release on the title).
                    assert!(!frame(false,title_pointer(true),true));
                    assert!(!frame(false,pointer(false),true));
                    assert!(!frame(false,vec![],true));
                    assert!(!frame(false,pointer(true),true));
                    assert!(!frame(false,title_pointer(false),true));
                    assert!(!frame(false,vec![],true));
                    // A covered middle frame retires a held CTA. A new
                    // independent A or pointer action must still work.
                    assert!(!frame(false,pointer(true),true));
                    assert!(!frame(false,vec![],false));
                    assert!(!frame(false,pointer(false),true));
                    assert!(!frame(false,vec![],true));
                    if touch { assert!(!frame(false, pointer(true),true)); }
                    assert!(frame(!touch, if touch { pointer(false) } else { vec![] },true));
                    assert_eq!(bp.settings.section, BLUETOOTH);
                    assert!(bp.settings.bt_scan.is_none() && bp.settings.bt_rx.is_none());
                    assert!(bp.settings.bt_pair_session.is_none());
                    assert!(back_add(&mut bp));
                    assert_eq!(bp.focus.current, Some(id));
                }
            }
        }
    }
}

impl SettingsState {
    /// Single UI inspection cache for the original Controller settings and
    /// the Steam per-game overview. The launcher count only invalidates the
    /// sample; it is never proof of observed hardware on the overview.
    pub(in crate::bigpicture) fn observe_controllers(
        &mut self, count: usize, ctx: &egui::Context,
    ) -> (&client::DetectionSnapshot, bool) {
        let now = Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let due = self.next_controller_sample().is_some_and(|at| now >= at);
            super::controller::sync_controller_targets(self, count, ctx, due);
        }
        self.observe_controllers_with(count, ctx, now, client::poll_controllers)
    }

    // controller_follow_up holds the burst origin. Use absolute offsets so
    // missing a frame does not delay the remaining stages or replay a backlog.
    fn next_controller_sample(&self) -> Option<Instant> {
        let start = self.controller_follow_up?;
        let last = self.controller_cache.as_ref()?.0;
        [160, 600, 1300].into_iter()
            .map(|ms| start + Duration::from_millis(ms))
            .find(|at| *at > last)
    }

    pub(super) fn observe_controllers_with(
        &mut self, count: usize, ctx: &egui::Context, now: Instant,
        read: impl FnOnce() -> client::DetectionSnapshot,
    ) -> (&client::DetectionSnapshot, bool) {
        let due = self.next_controller_sample().is_some_and(|when| now >= when);
        let cold = self.controller_cache.is_none() || self.controller_count != Some(count);
        self.controller_count = Some(count);
        let stale = self.controller_cache.as_ref().is_some_and(|(at, _)|
            now.saturating_duration_since(*at) > Duration::from_secs(3));
        if cold || due || stale {
            let snapshot = read();
            // Once both the count and first follow-up confirm no hardware,
            // there are no stale cards to reconcile on this visit.
            let empty_confirmed = due && count == 0 && snapshot.controllers.is_empty();
            self.controller_cache = Some((now, snapshot));
            if cold {
                self.controller_follow_up = Some(now);
            } else if empty_confirmed || self.next_controller_sample().is_none() {
                self.controller_follow_up = None;
            }
        }
        if let Some(at) = self.next_controller_sample() {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        } else if let Some((at, _)) = self.controller_cache.as_ref() {
            // Retain the existing bounded steady-state sample interval even
            // if the UI otherwise sleeps and two devices swap transports
            // without changing the launcher count.
            let refresh = *at + Duration::from_millis(3001);
            ctx.request_repaint_after(refresh.saturating_duration_since(now));
        }
        (&self.controller_cache.as_ref().expect("inspection cache populated").1,
            self.controller_follow_up.is_none())
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum HubProfile { #[default] SteamOs, Xbox }
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum HubPane { #[default] Overview, Layout, Quick, Help, Details }

// A hub focus bookmark has no wizard page; only the wizard parent owns a panel.
pub(super) struct HubBookmark {
    pub(super) row_index: Option<usize>,
    pub(super) scroll: f32,
    pub(super) scroll_target: f32,
}

pub(super) struct ControllerHub {
    pub(super) profile: HubProfile,
    pub(super) pane: HubPane,
    pub(super) template: client::pads::templates::ControllerTemplateId,
    pub(super) root: HubBookmark,
    pub(super) overview: Option<HubBookmark>,
    pub(super) device: Option<pad_details::ControllerInstance>,
}

pub(super) const HUB_ENTRY: &str = "ctrl-layout-hub";
pub(super) const HUB_BACK: &str = "ctrl-layout-hub-back";
pub(super) const HUB_LAYOUT: &str = "ctrl-hub-layout";
pub(super) const HUB_QUICK: &str = "ctrl-hub-quick";
pub(super) const GAP2_HUB_HELP: &str = "ctrl-hub-layout-help";

// W196 gap18. Design coordinates only; no reference bitmaps or device samples.
pub(super) fn gap18_stick_geometry(width: f32, unit: f32, right: bool, configured: f32)
    -> Option<(f32, f32, f32)> {
    if !width.is_finite() || !unit.is_finite() || unit <= 0.0 || width < 760.0 * unit
        || !configured.is_finite() { return None; }
    let radius = 174.0 * unit;
    let nominal = if right { 542.0 } else { 427.0 };
    Some(((nominal * unit).clamp(radius, width - radius), radius,
        configured.clamp(0.0, 0.50) * radius))
}

pub(super) fn gap18_action_bounds(width: f32, height: f32, unit: Option<f32>) -> Option<[f32; 4]> {
    let u = unit?;
    if !u.is_finite() || u<=0. || !width.is_finite() || !height.is_finite()
        || width<760.*u || height<76.*u { return None; }
    Some([width-327.*u, (height-76.*u)*0.5, 304.*u, 76.*u])
}

pub(super) fn gap18_inventory_field(row: Rect, s: f32, unit: Option<f32>) -> Option<SettingsActionField> {
    let mut field = settings_action_field(row, s)?;
    if let Some([dx,dy,w,h]) = gap18_action_bounds(row.width(), row.height(), unit) {
        // Layout relative to the scrolling row; do not move the original hit target.
        field.button = Rect::from_min_size(row.min + vec2(dx,dy), vec2(w,h));
        field.title.max.x = field.button.left() - w*(12.0/304.0);
    }
    Some(field)
}

/// The Add Controller card has a real text field but no device glyph or
/// transport. Preserve the existing button's width and horizontal target;
/// only grow it vertically when the measured localized caption needs room.
pub(super) fn gap18_add_inventory_field(
    row: Rect, scale: f32, unit: Option<f32>, button_min_height:f32,
) -> Option<SettingsActionField> {
    let mut field=gap18_inventory_field(row,scale,unit)?;
    field.title.min.x=row.left()+steam_skin_settings::settings_field_inset(row.width(),scale);
    if !field.title.is_positive() { return None; }
    if button_min_height.is_finite() && button_min_height>field.button.height() {
        let height=button_min_height.min(row.height());
        // Only the height is changing. Reconstructing X from center and width
        // can round the existing hit edges differently at fractional scales.
        let center_y = field.button.center().y;
        field.button.min.y = (center_y - height * 0.5).max(row.top());
        field.button.max.y = (center_y + height * 0.5).min(row.bottom());
    }
    Some(field)
}

/// The descriptive title is not a pointer action. Keep the one row focus and
/// its A/reveal behavior, but let the existing native pointer lease admit only
/// the actual painted CTA on press, hold and release.
pub(super) fn gap18_add_inventory_activation(
    body: &dropdowns::W21BodyInput, ui: &Ui, id: Id, hit: &Hit,
    row: Rect, button: Option<Rect>,
) -> dropdowns::W21BodyActivation {
    if !body.native {
        return body.activate(ui, id, hit, row, button);
    }
    let target = button.filter(|rect| rect.is_positive() && row.contains_rect(*rect))
        .unwrap_or(Rect::NOTHING);
    let pointer = ui.input(|i| {
        let active = i.pointer.primary_pressed() || i.pointer.primary_down()
            || i.pointer.primary_released();
        active.then(|| {
            // The native lease checks the final position of the frame. A
            // short outing and return in one batch can still be an egui
            // click; check the actual ordered path while this contact is held.
            let mut held = i.raw.events.iter().find_map(|event| match event {
                egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed, .. }
                    => Some(!pressed),
                _ => None,
            }).unwrap_or_else(|| i.pointer.primary_down());
            i.raw.events.iter().all(|event| match event {
                egui::Event::PointerMoved(pos) if held => target.contains(*pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    held = *pressed;
                    target.contains(*pos)
                }
                egui::Event::PointerGone if held => false,
                _ => true,
            })
        })
    });
    if let Some(inside) = pointer {
        // W21 normally prioritizes the entire row over the optional control
        // whenever the row fits. Supply the painted CTA as the pointer target;
        // an invalid path submits no target so the old contact is retired.
        body.activate(ui, id, hit, if inside { target } else { Rect::NOTHING }, None)
    } else if !target.is_positive() {
        body.activate(ui, id, hit, Rect::NOTHING, None)
    } else {
        body.activate(ui, id, hit, row, Some(target))
    }
}

/// Reserve the observed transport to the left of the existing Details button.
/// Its own measured width is capped in compact layouts; title and transport
/// wrap independently and neither can overlap the focus/activation target.
pub(super) fn inventory_transport_field(
    mut field: SettingsActionField, measured_width: f32, scale: f32,
) -> (SettingsActionField, Rect) {
    let s = primitives::sanitize_scale(scale);
    let available = field.title.width().max(0.0);
    let inset = (7.5 * s).min(available * 0.08);
    let gap = (8.0 * s).min(available * 0.10);
    let width = measured_width.max(0.0).min((available - inset - gap).max(0.0) * 0.42);
    let connection = Rect::from_min_max(
        pos2(field.title.right() - inset - width, field.title.top()),
        pos2(field.title.right() - inset, field.title.bottom()),
    );
    field.title.max.x = (connection.left() - gap).max(field.title.left());
    (field, connection)
}

#[cfg(test)]
#[test]
fn w49_inventory_transport_field_reserves_title_and_button_at_manual_scale() {
    for scale in [1.0, 1.25, 1.5] {
        for width in [400.0, 640.0, 1007.0, 1428.0] {
            let row = Rect::from_min_size(pos2(17.0, 23.0), vec2(width, 96.0 * scale));
            let Some(field) = gap18_inventory_field(row, scale, None) else { continue; };
            let button = field.button;
            let (field, transport) = inventory_transport_field(field, 180.0 * scale, scale);
            assert_eq!(field.button, button);
            assert!(field.title.is_positive());
            assert!(transport.is_positive());
            assert!(field.title.right() <= transport.left());
            assert!(transport.right() < button.left());
            assert!(row.contains_rect(field.title) && row.contains_rect(transport) && row.contains_rect(button));
        }
    }
}

// The launcher inventory has one heading above the detected devices, and a
// second above the real calibration/configuration actions. These are paint
// only: the list, count, and action/scroll identity come from the existing rows.
pub(super) fn steam_controller_heading_rect(origin: egui::Pos2, width: f32, scale: f32, advanced: bool) -> Rect {
    let s = primitives::sanitize_scale(scale);
    let (before, height) = if advanced { (25.0, 29.0) } else { (0.0, 30.0) };
    Rect::from_min_size(origin + vec2(0.0, before * s), vec2(width, height * s))
}

pub(super) fn steam_controller_advanced_heading_rect(
    origin: egui::Pos2, width: f32, scale: f32, visible_device_cards: usize,
) -> Rect {
    if visible_device_cards < 2 {
        // No placeholder for unavailable devices: the preceding card gap
        // already separates a short inventory from the heading.
        Rect::from_min_size(origin, vec2(width, 23.0 * primitives::sanitize_scale(scale)))
    } else {
        steam_controller_heading_rect(origin, width, scale, true)
    }
}

pub(super) fn steam_controller_advanced_heading(controller_inventory: bool, key: &str) -> bool {
    controller_inventory && key == CONTROLLER_CALIBRATION_ENTRY
}

pub(super) fn paint_steam_controller_heading(
    p: &Painter, rect: Rect, title: &str, count: Option<(&str, egui::FontId)>, scale: f32,
) {
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    let title_width = rect.width() * if count.is_some() { 0.8 } else { 1.0 };
    // The connected-list heading ink was 4px too high in the 1080p capture.
    // Keep the matching card and scroll bounds fixed.
    let ink_y = rect.center().y + if count.is_some() { 2.0 * scale } else { 0.0 };
    paint::line(&p, pos2(rect.left(), ink_y), Align2::LEFT_CENTER, title,
        w::font(16.0 * scale), steam_skin_settings::COLOR_SETTING_LABEL, title_width);
    if let Some((value, font)) = count {
        paint::line(&p, pos2(rect.right(), ink_y), Align2::RIGHT_CENTER, value,
            font, steam_skin_settings::COLOR_SETTING_SECONDARY, rect.width() * 0.15);
    }
}

pub(super) fn controller_action_field<'a>(key: &str, label: &'a str, action: &'a Act) -> Option<(&'a str, &'static str)> {
    if let Act::TestController(request) = action {
        return Some((request.display_name(), t!("Test input")));
    }
    match key {
        "ctrl-refresh" => Some((label, t!("Refresh"))),
        CONTROLLER_CALIBRATION_ENTRY => Some((label, t!("Open"))),
        _ => None,
    }
}
