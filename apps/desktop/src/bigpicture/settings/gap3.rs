//! Controller Settings and Steam Input guide for the verified reference viewport.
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
    let locale = if is_zh_cn() { "zh-CN" } else { "en" };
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
        bi("Back", "返回"),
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
        bi("XBOX VIEW", "XBOX 控制器视图"),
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
        bi("STEAMOS HANDHELD VIEW", "STEAMOS 掌机控制器视图"),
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
        bi("Current button layout", "当前按键布局"),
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
        bi("Template preview", "模板预览"),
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
        bi(
            "Preview only. Apply a layout in the game's controller settings.",
            "此处只预览；请在游戏的控制器设置中应用布局。",
        ),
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
            bi(
                "Quick settings change global defaults, not per-game bindings.",
                "快速设置更改全局默认值，不更改单个游戏的映射。",
            ),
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
                    bi("On", "开启")
                } else {
                    bi("Off", "关闭")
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
        bi("Back", "返回"),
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
            bi("Next", "下一页")
        } else {
            bi("Finish", "完成")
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
                ("B", bi("Gamepad button", "手柄按键")),
                ("↵", bi("Keyboard key", "键盘按键")),
            ],
            Illustration::BindingList => {
                &[("B", bi("Start", "开始键")), ("X", bi("Space", "空格键"))]
            }
            _ => &[("A", bi("Left click", "鼠标左键"))],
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
        let gate = |scale, verified, accessible| {
            gap1a::Reference::detect(screen, view, scale, 1.0, verified, || accessible).is_some()
        };
        assert!(gate(1.8, true, true));
        assert!(!gate(1.8, false, true));
        assert!(!gate(1.8, true, false));
        assert!(!gate(2.2, true, true));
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
