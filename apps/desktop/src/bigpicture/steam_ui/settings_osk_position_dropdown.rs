//! Steam Keyboard position and theme choosers. Settings retains root focus, the live
//! OskPreferences, and the single existing preference/cache write path.

use egui::{Id, Key, Rect, Ui};
use i18n::t;

use super::super::focus::{Dir, Focus};
use super::super::osk_prefs::{OskPositionMode, OskThemePreset};
use super::super::steam_ui::primitives::{self, SpDropdownOutcome};
use super::KEYBOARD;

pub(super) const ROW_KEY: &str = "osk-position";
pub(super) const THEME_ROW_KEY: &str = "osk-theme";

pub(super) fn theme_root_focus_id() -> Id {
    Id::unique(("bp-set-row", KEYBOARD, THEME_ROW_KEY))
}

pub(super) fn root_focus_id() -> Id {
    Id::unique(("bp-set-row", KEYBOARD, ROW_KEY))
}

fn title() -> &'static str {
    t!("Keyboard position")
}

fn theme_title() -> &'static str {
    t!("Keyboard theme")
}

/// The signed position picker and theme picker share the same single modal
/// transport. These are existing preference enums, not new settings values.
pub(super) trait PickerValue: Copy + Default + Eq + 'static {
    const OPTIONS: &'static [Self];
    const CHECK_LEAF_FOCUS: bool = false;
    fn title() -> &'static str;
    fn label(self, lang: i18n::Lang) -> &'static str;
}

impl PickerValue for OskPositionMode {
    const OPTIONS: &'static [Self] = &Self::ALL;
    fn title() -> &'static str {
        title()
    }
    fn label(self, lang: i18n::Lang) -> &'static str {
        self.display_name(lang)
    }
}

impl PickerValue for OskThemePreset {
    const OPTIONS: &'static [Self] = &Self::ALL;
    const CHECK_LEAF_FOCUS: bool = true;
    fn title() -> &'static str {
        theme_title()
    }
    fn label(self, lang: i18n::Lang) -> &'static str {
        self.display_name(lang)
    }
}

fn index<T: PickerValue>(value: T) -> usize {
    T::OPTIONS
        .iter()
        .position(|option| *option == value)
        .unwrap_or(0)
}

pub(super) type PositionDropdown = KeyboardDropdown<OskPositionMode>;
pub(super) type Outcome = PickerOutcome<OskPositionMode>;
pub(super) type ThemeDropdown = KeyboardDropdown<OskThemePreset>;
pub(super) type ThemeOutcome = PickerOutcome<OskThemePreset>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Selection<T> {
    from: T,
    to: T,
}

impl<T: PickerValue> Selection<T> {
    /// Map to a typed preference once, not a delta: root StepAct always takes
    /// exactly one step, so it cannot jump directly between every pair.
    pub(super) fn target_for(self, live: T) -> Option<T> {
        (live == self.from && live != self.to).then_some(self.to)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickerOutcome<T> {
    Closed,
    Open,
    Cancelled,
    Selected(Selection<T>),
}

#[derive(Clone, Copy)]
struct OpenState<T> {
    value: T,
    frame: u64,
}

#[derive(Default)]
pub(super) struct KeyboardDropdown<T> {
    opened: Option<OpenState<T>>,
    opening_context: Option<egui::Context>,
    closed_in_frame: Option<u64>,
    focus: Focus,
    geometry: super::dropdowns::SettingsPickerGeometry,
}

impl<T: PickerValue> KeyboardDropdown<T> {
    pub(super) fn is_open(&self) -> bool {
        self.opened.is_some()
    }

    /// eligible is true only for the real Steam Keyboard settings root,
    /// without a higher-priority overlay. The opening gesture never selects.
    pub(super) fn open(&mut self, ctx: &egui::Context, eligible: bool, live: T) -> bool {
        let frame = ctx.cumulative_frame_nr();
        if !eligible || self.is_open() || self.closed_in_frame == Some(frame) {
            return false;
        }
        self.focus = Focus::default();
        self.geometry = Default::default();
        self.opening_context = Some(ctx.clone());
        self.opened = Some(OpenState { value: live, frame });
        ctx.request_repaint();
        true
    }

    /// Back is consumed before ordinary Settings navigation or a selected row.
    pub(super) fn cancel(&mut self, ctx: &egui::Context) -> bool {
        if self.opened.take().is_none() {
            return false;
        }
        self.closed_in_frame = Some(ctx.cumulative_frame_nr());
        self.opening_context = None;
        self.focus = Focus::default();
        self.geometry = Default::default();
        ctx.request_repaint();
        true
    }

    pub(super) fn cancel_from_host(&mut self) -> bool {
        let Some(ctx) = self.opening_context.take() else {
            return false;
        };
        self.cancel(&ctx)
    }

    pub(super) fn closed_this_frame(&self, ctx: &egui::Context) -> bool {
        self.closed_in_frame == Some(ctx.cumulative_frame_nr())
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Mirrors the verified Interface Skin dropdown's isolated Focus, frame
    /// suppression, and input ownership. The root is painted non-interactive.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        ui: &Ui,
        screen: Rect,
        scale: f32,
        live: T,
        lang: i18n::Lang,
        dir: Option<Dir>,
        confirm: bool,
    ) -> PickerOutcome<T> {
        self.draw_with_batch(ui, screen, scale, live, lang, dir, confirm, dir.is_some())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_with_batch(
        &mut self,
        ui: &Ui,
        screen: Rect,
        scale: f32,
        live: T,
        lang: i18n::Lang,
        dir: Option<Dir>,
        confirm: bool,
        raw_move: bool,
    ) -> PickerOutcome<T> {
        let Some(opened) = self.opened else {
            return PickerOutcome::Closed;
        };
        let ctx = ui.ctx();
        if (T::CHECK_LEAF_FOCUS && !super::super::handoff::focused(ctx))
            || ui.input(|input| input.key_pressed(Key::Escape))
            || live != opened.value
        {
            self.cancel(ctx);
            return PickerOutcome::Cancelled;
        }
        let clip = ui.clip_rect().intersect(ui.painter().clip_rect());
        let Some((screen, scale)) = super::dropdowns::settings_compat_picker_surface(screen, clip, scale)
            .filter(|_| ui.is_enabled())
        else {
            self.cancel(ctx);
            return PickerOutcome::Cancelled;
        };
        if opened.frame == ctx.cumulative_frame_nr() {
            ctx.request_repaint();
            return PickerOutcome::Open;
        }

        // Defend the leaf independently, also for callers passing a direction
        // without the original host batch. Neither a filtered Left/Right nor
        // pointer ownership may resurrect a suppressed confirmation.
        let moved_in_batch = raw_move || dir.is_some();
        let pointer = super::dropdowns::picker_pointer_active(ui);
        let (reflow, retired_pointer) = self.geometry.observe_surface(ctx, screen, scale, None, pointer);
        let dir = dir.filter(|dir| !pointer && !reflow && matches!(dir, Dir::Up | Dir::Down));
        self.focus.begin_drawer(ui, dir, confirm && !pointer && !moved_in_batch
            && !reflow && !retired_pointer, |_| false, false);
        if reflow {
            self.focus.moved = self.focus.current.is_some();
            self.focus.by_pointer = false;
            ctx.request_repaint();
        }
        let prior_focus = self.focus.current;
        let options: Vec<_> = T::OPTIONS.iter().map(|mode| mode.label(lang)).collect();
        match primitives::sp_dropdown_overlay(
            ui,
            &mut self.focus,
            screen,
            T::title(),
            &options,
            index(opened.value),
            scale,
        ) {
            SpDropdownOutcome::Open => PickerOutcome::Open,
            SpDropdownOutcome::Cancelled if pointer && (reflow || retired_pointer) => {
                // An outside release from the old display is not a fresh Back.
                // Escape, lost focus and unavailable surfaces were handled above.
                self.focus.current = prior_focus;
                self.focus.by_pointer = false;
                ctx.request_repaint();
                PickerOutcome::Open
            }
            SpDropdownOutcome::Cancelled => {
                self.cancel(ctx);
                PickerOutcome::Cancelled
            }
            SpDropdownOutcome::Selected(i) => {
                // The primitive can still deliver a real owned pointer release
                // when the batch also contains Move. That is not consent.
                // Its compatibility overlay retains stable option IDs, so keep
                // the previous logical focus and await a distinct fresh input.
                if moved_in_batch || reflow || retired_pointer {
                    self.focus.current = prior_focus;
                    self.focus.by_pointer = false;
                    ctx.request_repaint();
                    return PickerOutcome::Open;
                }
                self.cancel(ctx);
                let Some(to) = T::OPTIONS.get(i).copied().filter(|to| *to != live) else {
                    return PickerOutcome::Cancelled;
                };
                PickerOutcome::Selected(Selection { from: live, to })
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, vec2};
    use ui::Theme;

    use super::super::super::osk::{OskInput, OskState, dock_at_top, draw_overlay};
    use super::super::super::osk_prefs::OskPreferences;
    use super::super::super::steam_skin_switch::ActiveSkin;
    use super::super::super::{BigPicture, Page};
    use super::super::{OSK_PREFS_CTX_KEY, apply_live_skin_with_path};
    use super::*;

    fn screen() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))
    }

    fn run_picker(
        ctx: &egui::Context,
        events: Vec<Event>,
        mut render: impl FnMut(&Ui) -> Outcome,
    ) -> Outcome {
        let mut seen = None;
        ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(screen()),
                ..Default::default()
            },
            |ui| {
                seen.get_or_insert_with(|| render(ui));
            },
        )
        .textures_delta
        .clear();
        seen.expect("real egui modal frame")
    }

    fn frame(
        ctx: &egui::Context,
        picker: &mut PositionDropdown,
        live: OskPositionMode,
        events: Vec<Event>,
        confirm: bool,
    ) -> Outcome {
        run_picker(ctx, events, |ui| {
            picker.draw(ui, screen(), 1.0, live, i18n::language(), None, confirm)
        })
    }

    fn open_virtual_picker(
        ctx: &egui::Context,
        picker: &mut PositionDropdown,
        live: OskPositionMode,
    ) {
        let opening = run_picker(ctx, vec![], |ui| {
            assert!(picker.open(ctx, true, live));
            picker.draw(ui, screen(), 1.0, live, i18n::language(), None, false)
        });
        assert_eq!(opening, Outcome::Open);
    }

    #[derive(Default)]
    struct FixtureSink {
        prefs: OskPreferences,
        writes: usize,
    }

    impl FixtureSink {
        fn publish(&self, ctx: &egui::Context) {
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), self.prefs.clone()));
        }

        fn accept(&mut self, ctx: &egui::Context, outcome: Outcome) {
            if let Outcome::Selected(pick) = outcome
                && let Some(target) = pick.target_for(self.prefs.position)
            {
                self.prefs.position = target;
                self.prefs.sanitize();
                self.writes += 1;
                self.publish(ctx);
            }
        }
    }

    #[test]
    fn w52_osk_same_bounds_density_change_retires_option_and_scrim_releases() {
        for (scale, outside) in [(1.0, false), (1.42, true), (1.5, false)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut picker = PositionDropdown::default();
            let live = OskPositionMode::DockTop;
            let target = OskPositionMode::DockBottom;
            open_virtual_picker(&ctx, &mut picker, live);
            let mut time = 1.0;
            let mut drive = |picker: &mut PositionDropdown, density, events| {
                time += 0.3;
                let mut raw = egui::RawInput {
                    focused: true, events, screen_rect: Some(screen()), time: Some(time), ..Default::default()
                };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(density);
                let mut result = Outcome::Closed;
                let mut out = ctx.run_ui(raw, |ui| {
                    result = picker.draw(ui, screen(), scale, live, i18n::language(), None, false);
                });
                out.textures_delta.clear();
                result
            };
            let id = |mode| Id::unique(("sp-dropdown-opt", title(), index(mode)));
            assert_eq!(drive(&mut picker, 1.0, vec![]), Outcome::Open);
            assert_eq!(drive(&mut picker, 1.0, vec![]), Outcome::Open);
            let pos = if outside { Pos2::new(8.0, 8.0) }
                else { ctx.read_response(id(target)).unwrap().interact_rect.center() };
            let edge = |pressed| vec![Event::PointerMoved(pos), Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            }];
            assert_eq!(drive(&mut picker, 1.0, edge(true)), Outcome::Open);
            assert_eq!(drive(&mut picker, 1.5, edge(false)), Outcome::Open);
            assert_eq!(drive(&mut picker, 1.5, vec![]), Outcome::Open);
            assert_eq!(picker.focus.current, Some(id(live)));
            let shown = ctx.read_response(id(live)).unwrap().interact_rect;
            assert!(shown.is_positive() && screen().contains_rect(shown));
            assert!(picker.cancel_from_host());
        }
    }

    #[test]
    fn w52_osk_theme_text_reflow_keeps_pad_focus_until_fresh_confirm() {
        let ctx = egui::Context::default();
        let mut picker = ThemeDropdown::default();
        let live = OskThemePreset::SteamDeckDefault;
        open_theme(&ctx, &mut picker, live);
        assert_eq!(theme_frame(&ctx, &mut picker, live, vec![], false), ThemeOutcome::Open);
        assert_eq!(run_theme(&ctx, vec![], |ui| {
            picker.draw(ui, screen(), 1.0, live, i18n::language(), Some(Dir::Down), false)
        }), ThemeOutcome::Open);
        let target = OskThemePreset::NightShift;
        let id = Id::unique(("sp-dropdown-opt", theme_title(), index(target)));
        assert_eq!(picker.focus.current, Some(id));
        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
        assert_eq!(theme_frame(&ctx, &mut picker, live, vec![], true), ThemeOutcome::Open);
        assert_eq!(picker.focus.current, Some(id));
        assert_eq!(theme_frame(&ctx, &mut picker, live, vec![], true),
            ThemeOutcome::Selected(Selection { from: live, to: target }));
    }

    #[test]
    fn w37_osk_bottom_choice_reflow_reveals_same_option_and_retires_held_pointer() {
        let ctx = egui::Context::default();
        let mut picker = PositionDropdown::default();
        let live = OskPositionMode::DockTop;
        let long = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let short = Rect::from_min_size(Pos2::new(30.0, 420.0), vec2(300.0, 125.0));
        let mut drive = |picker: &mut PositionDropdown, viewport: Rect, scale, events, dir, confirm, raw_move| {
            run_picker(&ctx, events, |ui|
                picker.draw_with_batch(ui, viewport, scale, live, i18n::language(), dir, confirm, raw_move))
        };
        assert_eq!(run_picker(&ctx, vec![], |ui| {
            assert!(picker.open(&ctx, true, live));
            picker.draw(ui, long, 1.0, live, i18n::language(), None, false)
        }), Outcome::Open);
        assert_eq!(drive(&mut picker, long, 1.0, vec![], None, false, false), Outcome::Open);
        let focused = Id::unique(("sp-dropdown-opt", title(), index(live)));
        assert_eq!(picker.focus.current, Some(focused));
        let other = Id::unique(("sp-dropdown-opt", title(), index(OskPositionMode::DockBottom)));
        let point = ctx.read_response(other).expect("visible existing option").interact_rect.center();
        let button = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        assert_eq!(drive(&mut picker, long, 1.0, vec![Event::PointerMoved(point), button(true)],
            None, false, false), Outcome::Open);
        let before = picker.focus.current;
        assert_eq!(drive(&mut picker, short, 1.5, vec![button(false)],
            None, true, false), Outcome::Open);
        // Same clipped viewport and quiet input reveal the logical focus;
        // the old press/release cannot select a new option after reflow.
        assert_eq!(drive(&mut picker, short, 1.5, vec![], None, false, false), Outcome::Open);
        assert_eq!(picker.focus.current, before);
        let id = picker.focus.current.expect("retained logical option");
        let visible = ctx.read_response(id).expect("new visible target").interact_rect;
        assert!(short.contains_rect(visible) && visible.height() >= super::super::super::paint::MIN_HIT_TARGET_PX - 0.01);
        // Genuine subsequent Back owns the picker, preserving stored value.
        assert!(picker.cancel_from_host());
        assert!(!picker.is_open());
        assert_eq!(live, OskPositionMode::DockTop);
    }

    #[test]
    fn m5_osk_position_back_and_escape_are_write_free_in_memory() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(KEYBOARD, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.focus.current = Some(root_focus_id());
        bp.scroller("rows").pos = 42.0;
        bp.scroller("rows").target = 52.0;
        let mut picker = PositionDropdown::default();
        let mut sink = FixtureSink::default();
        sink.publish(&ctx);

        assert!(!picker.open(&ctx, false, sink.prefs.position));
        let opened = run_picker(&ctx, vec![], |ui| {
            assert!(picker.open(&ctx, true, sink.prefs.position));
            picker.draw(
                ui,
                screen(),
                1.0,
                sink.prefs.position,
                i18n::language(),
                None,
                true,
            )
        });
        assert_eq!(opened, Outcome::Open);
        let cancelled = run_picker(&ctx, vec![], |ui| {
            // The virtual host models priority, not the production B path.
            if !picker.cancel_from_host() {
                bp.back(1.0);
            }
            assert!(picker.closed_this_frame(&ctx));
            assert!(!picker.open(&ctx, true, sink.prefs.position));
            picker.draw(
                ui,
                screen(),
                1.0,
                sink.prefs.position,
                i18n::language(),
                None,
                true,
            )
        });
        assert_eq!(cancelled, Outcome::Closed);
        sink.accept(&ctx, cancelled);

        assert!(picker.open(&ctx, true, sink.prefs.position));
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let cancelled = frame(&ctx, &mut picker, sink.prefs.position, vec![escape], true);
        assert_eq!(cancelled, Outcome::Cancelled);
        sink.accept(&ctx, cancelled);
        assert_eq!(sink.prefs.position, OskPositionMode::AutoAvoidFocus);
        assert_eq!(sink.writes, 0);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(root_focus_id()));
        assert_eq!(bp.scroller("rows").pos, 42.0);
        assert_eq!(bp.scroller("rows").target, 52.0);
    }

    #[test]
    fn m5_osk_position_one_pointer_or_pad_commit_reaches_actual_overlay() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        let mut picker = PositionDropdown::default();
        let mut sink = FixtureSink::default();
        let mut osk = OskState::default();
        let theme = Theme::default();
        sink.publish(&ctx);

        for (attempt, (target, y, top)) in [
            (OskPositionMode::DockTop, 110.0, true),
            (OskPositionMode::DockBottom, 430.0, false),
            (OskPositionMode::AutoAvoidFocus, 430.0, true),
        ]
        .into_iter()
        .enumerate()
        {
            open_virtual_picker(&ctx, &mut picker, sink.prefs.position);
            assert_eq!(
                frame(&ctx, &mut picker, sink.prefs.position, vec![], false),
                Outcome::Open
            );
            let pos = ctx
                .read_response(Id::unique(("sp-dropdown-opt", title(), index(target))))
                .expect("rendered option")
                .rect
                .center();
            let pointer = |pressed| {
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            assert_eq!(
                frame(&ctx, &mut picker, sink.prefs.position, pointer(true), true),
                Outcome::Open
            );
            let choice = frame(&ctx, &mut picker, sink.prefs.position, pointer(false), true);
            let Outcome::Selected(selection) = choice else {
                panic!("must select only once")
            };
            assert_eq!(selection.target_for(sink.prefs.position), Some(target));
            sink.accept(&ctx, choice);
            sink.accept(&ctx, choice);
            assert_eq!(sink.writes, attempt + 1);
            assert_eq!(sink.prefs.position, target);
            assert_eq!(
                frame(&ctx, &mut picker, target, vec![], true),
                Outcome::Closed
            );

            osk.field_rect = Some(Rect::from_min_size(Pos2::new(40.0, y), vec2(200.0, 32.0)));
            ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    screen_rect: Some(screen()),
                    ..Default::default()
                },
                |ui| {
                    let actions = draw_overlay(
                        &mut osk,
                        ui,
                        &theme,
                        0.85,
                        screen(),
                        2.0 + attempt as f64,
                        "Search",
                        OskInput::default(),
                    );
                    assert!(actions.is_empty());
                },
            )
            .textures_delta
            .clear();
            assert_eq!(dock_at_top(&osk, screen()), top);
        }

        osk.field_rect = Some(Rect::from_min_size(
            Pos2::new(40.0, 110.0),
            vec2(200.0, 32.0),
        ));
        assert!(
            !dock_at_top(&osk, screen()),
            "Auto must avoid a top-half field"
        );
        assert!(picker.open(&ctx, true, sink.prefs.position));
        assert_eq!(
            frame(&ctx, &mut picker, OskPositionMode::DockTop, vec![], true),
            Outcome::Cancelled
        );
        assert_eq!(sink.writes, 3);

        open_virtual_picker(&ctx, &mut picker, sink.prefs.position);
        assert_eq!(
            frame(&ctx, &mut picker, sink.prefs.position, vec![], false),
            Outcome::Open,
        );
        let outcome = run_picker(&ctx, vec![], |ui| {
            picker.draw(
                ui,
                screen(),
                1.0,
                sink.prefs.position,
                i18n::language(),
                Some(Dir::Down),
                false,
            )
        });
        assert_eq!(outcome, Outcome::Open);
        let choice = frame(&ctx, &mut picker, sink.prefs.position, vec![], true);
        sink.accept(&ctx, choice);
        assert_eq!(sink.prefs.position, OskPositionMode::DockBottom);
        assert_eq!(sink.writes, 4, "one pad confirmation");
        assert_eq!(
            frame(&ctx, &mut picker, sink.prefs.position, vec![], true),
            Outcome::Closed
        );
    }

    fn open_theme(ctx: &egui::Context, picker: &mut ThemeDropdown, live: OskThemePreset) {
        assert_eq!(
            run_theme(ctx, vec![], |ui| {
                assert!(picker.open(ctx, true, live));
                picker.draw(ui, screen(), 1.0, live, i18n::language(), None, true)
            }),
            ThemeOutcome::Open
        );
    }

    fn run_theme(
        ctx: &egui::Context,
        events: Vec<Event>,
        mut draw: impl FnMut(&Ui) -> ThemeOutcome,
    ) -> ThemeOutcome {
        let mut outcome = None;
        ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(screen()),
                focused: true,
                ..Default::default()
            },
            |ui| {
                outcome.get_or_insert_with(|| draw(ui));
            },
        )
        .textures_delta
        .clear();
        outcome.expect("real Keyboard theme picker frame")
    }

    fn theme_frame(
        ctx: &egui::Context,
        picker: &mut ThemeDropdown,
        live: OskThemePreset,
        events: Vec<Event>,
        confirm: bool,
    ) -> ThemeOutcome {
        run_theme(ctx, events, |ui| {
            picker.draw(ui, screen(), 1.0, live, i18n::language(), None, confirm)
        })
    }

    #[derive(Default)]
    struct ThemeFixtureSink {
        prefs: OskPreferences,
        writes: usize,
    }

    impl ThemeFixtureSink {
        fn publish(&self, ctx: &egui::Context) {
            ctx.data_mut(|data| {
                data.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), self.prefs.clone())
            });
        }

        fn accept(&mut self, ctx: &egui::Context, outcome: ThemeOutcome) {
            if let ThemeOutcome::Selected(choice) = outcome
                && let Some(theme) = choice.target_for(self.prefs.theme)
            {
                self.prefs.theme = theme;
                self.prefs.sanitize();
                self.writes += 1;
                self.publish(ctx);
            }
        }
    }

    fn keyboard_area_id() -> Id {
        Id::unique("bp-osk-overlay")
    }

    fn q_key_id() -> Id {
        Id::unique(("bp-osk-k", 1usize, 1usize))
    }

    fn keyboard_screen() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))
    }

    fn real_keyboard_frame(ctx: &egui::Context, osk: &mut OskState) -> egui::FullOutput {
        let full = keyboard_screen();
        // This is the existing no-grow path: Response rect and painter rect
        // have the same geometry, without simulating key motion or input.
        osk.instant_menus = true;
        osk.nav_sounds = false;
        osk.hover_haptics = false;
        ctx.run_ui(
            egui::RawInput {
                focused: true,
                screen_rect: Some(full),
                events: vec![Event::PointerGone],
                ..Default::default()
            },
            |ui| {
                assert!(
                    draw_overlay(osk, ui, &Theme::default(), 0.85, full, 2.0, "Search", OskInput::default())
                        .is_empty()
                );
            },
        )
    }

    fn q_response(ctx: &egui::Context) -> (egui::Response, Rect) {
        let response = ctx.read_response(q_key_id()).expect("real Q Response from the OSK");
        assert_eq!(
            response.layer_id,
            egui::LayerId::new(egui::Order::Foreground, keyboard_area_id()),
            "Q must belong to the real OSK layer"
        );
        let key = ctx
            .layer_transform_to_global(response.layer_id)
            .map_or(response.rect, |transform| transform * response.rect);
        assert!(key.is_positive() && keyboard_screen().contains_rect(key));
        (response, key)
    }

    fn painted_q_fills(out: &egui::FullOutput, key: Rect) -> Vec<egui::Color32> {
        fn exact_key_fill(shape: &egui::Shape, key: Rect, fills: &mut Vec<egui::Color32>) {
            match shape {
                egui::Shape::Rect(r) if r.rect == key && r.fill != egui::Color32::TRANSPARENT => {
                    fills.push(r.fill);
                }
                egui::Shape::Vec(items) => {
                    for shape in items {
                        exact_key_fill(shape, key, fills);
                    }
                }
                _ => {}
            }
        }
        let mut fills = Vec::new();
        for shape in &out.shapes {
            if shape.clip_rect.contains_rect(key) {
                exact_key_fill(&shape.shape, key, &mut fills);
            }
        }
        fills
    }

    pub(in crate::bigpicture::settings) fn warm_keyboard_area_once(ctx: &egui::Context, preset: OskThemePreset) {
        assert!(
            egui::AreaState::load(ctx, keyboard_area_id()).is_none(),
            "only a new Context needs the invisible sizing frame"
        );
        let mut osk = OskState::default();
        let mut first = real_keyboard_frame(ctx, &mut osk);
        // This headless harness does not upload textures. Consume the delta
        // before checking responses so a failed assertion keeps its traceback.
        first.textures_delta.clear();
        assert_eq!(osk.theme_preset, preset, "preferences already sync in sizing");
        let (response, q) = q_response(ctx);
        let area = egui::AreaState::load(ctx, keyboard_area_id()).expect("egui saved the measured Area");
        let fills = painted_q_fills(&first, q);
        let shape_count = first.shapes.len();
        assert!(area.size.is_some_and(|size| size.x > 0.0 && size.y > 0.0));
        assert!(!area.interactable, "the cold sizing Area must be non-interactive: {area:?}");
        assert!(
            fills.is_empty(),
            "sizing must not paint the Q cap: viewport={:?} layer={:?} response={:?} global={q:?} shapes={shape_count}",
            ctx.viewport_id(), response.layer_id, response.rect,
        );
    }

    pub(in crate::bigpicture::settings) fn next_painted_q(ctx: &egui::Context, preset: OskThemePreset) -> egui::Color32 {
        let mut osk = OskState::default();
        assert!(
            egui::AreaState::load(ctx, keyboard_area_id()).and_then(|area| area.size).is_some(),
            "a visible sample (including after commit) must not run another sizing frame"
        );
        let mut out = real_keyboard_frame(ctx, &mut osk);
        out.textures_delta.clear();
        let area = egui::AreaState::load(ctx, keyboard_area_id()).expect("visible keyboard Area");
        let bounds = osk.rendered_key_bounds().expect("real overlay registered keys");
        assert_eq!(osk.theme_preset, preset);
        let (response, q) = q_response(ctx);
        assert!(bounds.contains_rect(response.rect));
        let fills = painted_q_fills(&out, q);
        let shape_count = out.shapes.len();
        let q_clips = out.shapes.iter().filter(|s| s.clip_rect.contains_rect(q)).count();
        assert!(area.interactable, "sample must be the first visible, not a sizing pass: {area:?}");
        assert_eq!(
            fills.len(), 1,
            "one painted Q fill: viewport={:?} layer={:?} response={:?} interact={:?} global={q:?} \
             bounds={bounds:?} area={:?} shapes={shape_count} q_clip_shapes={q_clips} fills={fills:?}",
            ctx.viewport_id(), response.layer_id, response.rect, response.interact_rect, area.rect(),
        );
        fills[0]
    }

    #[test]
    fn m5_osk_theme_nonadjacent_target_is_written_once_and_paints_exact_next_keycap() {
        use super::super::super::steam_skin_osk::OskSkinColors;
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        let mut sink = ThemeFixtureSink::default();
        sink.publish(&ctx);
        let from = sink.prefs.theme;
        let target = OskThemePreset::HighContrast;
        assert!(index(target).abs_diff(index(from)) > 1);
        warm_keyboard_area_once(&ctx, from);
        let previous_fill = next_painted_q(&ctx, from);
        assert_eq!(previous_fill, OskSkinColors::for_preset(from).key_idle);

        let mut picker = ThemeDropdown::default();
        open_theme(&ctx, &mut picker, from);
        assert_eq!(
            theme_frame(&ctx, &mut picker, from, vec![], false),
            ThemeOutcome::Open
        );
        let id = Id::unique(("sp-dropdown-opt", theme_title(), index(target)));
        let pos = ctx
            .read_response(id)
            .expect("real localized option response")
            .rect
            .center();
        let pointer = |pressed| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        let opening_press = theme_frame(&ctx, &mut picker, from, pointer(true), true);
        assert_eq!(opening_press, ThemeOutcome::Open);
        sink.accept(&ctx, opening_press);
        assert_eq!(sink.writes, 0);
        let release = theme_frame(&ctx, &mut picker, from, pointer(false), true);
        assert!(matches!(release, ThemeOutcome::Selected(_)));
        sink.accept(&ctx, release);
        sink.accept(&ctx, release); // Duplicate receipt rejected by typed live-value guard.
        assert_eq!(sink.writes, 1);
        assert_eq!(sink.prefs.theme, target);
        assert_eq!(
            theme_frame(&ctx, &mut picker, target, vec![], true),
            ThemeOutcome::Closed
        );

        let fill = next_painted_q(&ctx, target);
        assert_ne!(fill, previous_fill);
        assert_eq!(fill, OskSkinColors::for_preset(target).key_idle);
        assert_ne!(
            fill,
            OskSkinColors::for_preset(OskThemePreset::NightShift).key_idle
        );
    }

    #[test]
    fn m5_osk_theme_back_escape_and_lost_focus_beat_confirm_without_writing() {
        let ctx = egui::Context::default();
        let mut sink = ThemeFixtureSink::default();
        sink.publish(&ctx);
        let live = sink.prefs.theme;
        let mut picker = ThemeDropdown::default();
        assert!(!picker.open(&ctx, false, live));
        assert_ne!(theme_root_focus_id(), root_focus_id());

        open_theme(&ctx, &mut picker, live);
        assert_eq!(
            run_theme(&ctx, vec![], |ui| {
                // Virtual host gives B priority over the entire A/B batch.
                assert!(picker.cancel_from_host());
                assert!(picker.closed_this_frame(&ctx));
                assert!(!picker.open(&ctx, true, live));
                picker.draw(ui, screen(), 1.0, live, i18n::language(), None, true)
            }),
            ThemeOutcome::Closed
        );

        open_theme(&ctx, &mut picker, live);
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let result = theme_frame(&ctx, &mut picker, live, vec![escape], true);
        assert_eq!(result, ThemeOutcome::Cancelled);
        sink.accept(&ctx, result);

        let ctx = egui::Context::default();
        sink.publish(&ctx);
        open_theme(&ctx, &mut picker, live);
        let result = theme_frame(
            &ctx,
            &mut picker,
            live,
            vec![Event::WindowFocused(false)],
            true,
        );
        assert_eq!(result, ThemeOutcome::Cancelled);
        sink.accept(&ctx, result);
        assert!(!picker.is_open());
        assert_eq!(sink.prefs.theme, live);
        assert_eq!(sink.writes, 0);
        assert_eq!(
            ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY)))
                .unwrap()
                .theme,
            live
        );
    }
}
