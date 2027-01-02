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
pub(super) const THEME_PREVIEW_ROW_KEY: &str = "osk-theme-preview";

/// Narrow, non-account-specific visit for these device preferences. Neither
/// reopening Settings nor replacing its viewport can reuse a reviewed choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct KeyboardPrefsVisit {
    page: u64,
    entered_at: u64,
    viewport: egui::ViewportId,
}

impl KeyboardPrefsVisit {
    pub(super) fn for_root(bp: &crate::bigpicture::BigPicture, ctx: &egui::Context) -> Self {
        Self { page: bp.page_focus_epoch, entered_at: bp.page_since.to_bits(), viewport: ctx.viewport_id() }
    }

    fn id(ctx: &egui::Context) -> Id {
        Id::unique(("osk-picker-visit", ctx.viewport_id()))
    }

    pub(super) fn publish(self, ctx: &egui::Context) {
        let id = Self::id(ctx);
        ctx.data_mut(|data| data.insert_temp(id, self));
    }

    fn read(ctx: &egui::Context) -> Option<Self> {
        let id = Self::id(ctx);
        ctx.data(|data| data.get_temp(id))
    }

    pub(super) fn option_key(self, action: &str) -> String {
        format!("osk-choice:{:?}:{}:{}:{action}", self.viewport, self.page, self.entered_at)
    }
}

pub(super) const OVERLAY_ROW_KEY: &str = "osk-position-overlay";

/// Native Desktop and Overlay position choices share this narrow wake fence.
/// Other keyboard preferences keep their existing visit and write semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PositionPrefsVisit {
    root: KeyboardPrefsVisit,
    wake: u64,
}

impl PositionPrefsVisit {
    pub(super) fn for_root(bp: &crate::bigpicture::BigPicture, ctx: &egui::Context) -> Self {
        Self { root: KeyboardPrefsVisit::for_root(bp, ctx), wake: position_wake_epoch() }
    }

    pub(super) fn same_root(self, other: Self) -> bool {
        self.root == other.root
    }

    pub(super) fn pointer_id(self, id: Id, ctx: &egui::Context, selector: Rect, clip: Rect, value: &str) -> Id {
        let bits = |r: Rect| [r.min.x, r.min.y, r.max.x, r.max.y].map(f32::to_bits);
        id.with((self, ctx.pixels_per_point().to_bits(), bits(selector), bits(clip), value))
    }
}

fn position_wake_epoch() -> u64 {
    #[cfg(test)]
    if let Some(epoch) = TEST_POSITION_WAKE.with(|slot| slot.get()) {
        return epoch;
    }
    super::current_wake_epoch()
}

#[cfg(test)]
thread_local! {
    static TEST_POSITION_WAKE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_position_wake_epoch<R>(epoch: u64, run: impl FnOnce() -> R) -> R {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) { TEST_POSITION_WAKE.with(|slot| slot.set(self.0)); }
    }
    let _restore = Restore(TEST_POSITION_WAKE.with(|slot| slot.replace(Some(epoch))));
    run()
}

pub(super) fn theme_preview_focus_id() -> Id {
    Id::unique(("bp-set-row", KEYBOARD, THEME_PREVIEW_ROW_KEY))
}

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
    const CHECK_KEYBOARD_VISIT: bool = false;
    const RETIRE_POINTER_ON_MOVE: bool = false;
    const STRICT_POSITION_INPUT: bool = false;
    fn title() -> &'static str;
    fn label(self, lang: i18n::Lang) -> &'static str;
}

impl PickerValue for OskPositionMode {
    const OPTIONS: &'static [Self] = &Self::ALL;
    const CHECK_LEAF_FOCUS: bool = true;
    const CHECK_KEYBOARD_VISIT: bool = true;
    const RETIRE_POINTER_ON_MOVE: bool = true;
    const STRICT_POSITION_INPUT: bool = true;
    fn title() -> &'static str {
        title()
    }
    fn label(self, lang: i18n::Lang) -> &'static str {
        self.display_name(lang)
    }
}

impl PickerValue for OskThemePreset {
    const CHECK_KEYBOARD_VISIT: bool = true;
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
    visit: Option<KeyboardPrefsVisit>,
    position_wake: u64,
}

#[derive(Default)]
pub(super) struct KeyboardDropdown<T> {
    opened: Option<OpenState<T>>,
    opening_context: Option<egui::Context>,
    closed_in_frame: Option<u64>,
    focus: Focus,
    geometry: super::dropdowns::SettingsPickerGeometry,
    mixed_pointer_frame: Option<u64>,
    composing: bool,
    composition_frame: Option<u64>,
}

impl<T: PickerValue> KeyboardDropdown<T> {
    pub(super) fn is_open(&self) -> bool {
        self.opened.is_some()
    }

    /// eligible is true only for the real Steam Keyboard settings root,
    /// without a higher-priority overlay. The opening gesture never selects.
    pub(super) fn open(&mut self, ctx: &egui::Context, eligible: bool, live: T) -> bool {
        let visit = if T::CHECK_KEYBOARD_VISIT { KeyboardPrefsVisit::read(ctx) } else { None };
        self.open_scoped(ctx, eligible, live, visit, position_wake_epoch())
    }

    fn open_scoped(&mut self, ctx: &egui::Context, eligible: bool, live: T,
        visit: Option<KeyboardPrefsVisit>, position_wake: u64,
    ) -> bool {
        let frame = ctx.cumulative_frame_nr();
        if !eligible || self.is_open() || self.closed_in_frame == Some(frame) {
            return false;
        }
        self.focus = Focus::default();
        self.geometry = Default::default();
        self.opening_context = Some(ctx.clone());
        self.opened = Some(OpenState { value: live, frame, visit, position_wake });
        ctx.request_repaint();
        true
    }

    /// Back is consumed before ordinary Settings navigation or a selected row.
    pub(super) fn cancel(&mut self, ctx: &egui::Context) -> bool {
        crate::shell::set_keyboard_notice_region(ctx, crate::shell::KeyboardNoticeRegion::Dropdown, None);
        if self.opened.take().is_none() {
            return false;
        }
        self.closed_in_frame = Some(ctx.cumulative_frame_nr());
        self.opening_context = None;
        self.focus = Focus::default();
        self.geometry = Default::default();
        self.mixed_pointer_frame = None;
        self.composing = false;
        self.composition_frame = None;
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
        use crate::shell::{KeyboardNoticeRegion, set_keyboard_notice_region};
        set_keyboard_notice_region(ui.ctx(), KeyboardNoticeRegion::Dropdown, None);
        let Some(opened) = self.opened else {
            return PickerOutcome::Closed;
        };
        let ctx = ui.ctx();
        if (T::CHECK_LEAF_FOCUS && !super::super::handoff::focused(ctx))
            || (T::CHECK_KEYBOARD_VISIT && opened.visit != KeyboardPrefsVisit::read(ctx))
            || (T::STRICT_POSITION_INPUT && opened.position_wake != position_wake_epoch())
            || ui.input(|input| input.key_pressed(Key::Escape))
            || live != opened.value
        {
            self.cancel(ctx);
            return PickerOutcome::Cancelled;
        }
        let clip = ctx.content_rect().intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
        let requested_scale = primitives::sanitize_scale(scale);
        let Some((screen, scale)) = super::dropdowns::settings_compat_picker_surface(screen, clip, requested_scale)
            .filter(|_| ui.is_enabled())
        else {
            self.cancel(ctx);
            return PickerOutcome::Cancelled;
        };
        let frame = ctx.cumulative_frame_nr();
        // Inspect the original batch even when a text owner filtered the
        // usable events earlier. This picker never consumes or retains text.
        if T::STRICT_POSITION_INPUT {
            use egui::{Event, ImeEvent};
            ui.input(|input| {
                for event in &input.raw.events {
                    match event {
                        Event::Ime(ImeEvent::Preedit { text, .. }) => {
                            self.composing = !text.is_empty();
                            self.composition_frame = Some(frame);
                        }
                        Event::Ime(ImeEvent::Commit(_) | ImeEvent::Disabled) => {
                            self.composing = false;
                            self.composition_frame = Some(frame);
                        }
                        Event::Ime(ImeEvent::DeleteSurrounding { .. }) => {
                            self.composition_frame = Some(frame);
                        }
                        _ => {}
                    }
                }
            });
        }
        let composition_busy = self.composing || self.composition_frame == Some(frame);
        if opened.frame == frame {
            ctx.request_repaint();
            return PickerOutcome::Open;
        }

        // Defend the leaf independently, also for callers passing a direction
        // without the original host batch. Neither a filtered Left/Right nor
        // pointer ownership may resurrect a suppressed confirmation.
        let moved_in_batch = raw_move || dir.is_some();
        let pointer = super::dropdowns::picker_pointer_active(ui);
        // A clipped short viewport can cap different requested zooms to the
        // same card size; a prior gesture still belongs to the old surface.
        let (reflow, retired_pointer) =
            self.geometry.observe_surface(ctx, screen, requested_scale, Some(scale), pointer);
        if pointer && ((T::RETIRE_POINTER_ON_MOVE && moved_in_batch)
            || composition_busy || self.mixed_pointer_frame.is_some())
        {
            self.mixed_pointer_frame = Some(frame);
        } else if !pointer && self.mixed_pointer_frame != Some(frame) {
            self.mixed_pointer_frame = None;
        }
        // Move or composition during an owned touch makes the entire
        // gesture ambiguous, including a later release over a row or scrim.
        // Don't re-arm on a discarded pass with no copy of the contact event.
        let mixed_pointer = self.mixed_pointer_frame.is_some();
        if mixed_pointer && ui.input(|input| !input.pointer.primary_down()) {
            // Give the released contact a distinct neutral observation even
            // when the host is otherwise idle and the modal did not close.
            ctx.request_repaint();
        }
        let retired_pointer = retired_pointer || mixed_pointer;
        let dir = dir.filter(|dir| !pointer && !reflow && !mixed_pointer && matches!(dir, Dir::Up | Dir::Down));
        self.focus.begin_drawer(ui, dir, confirm && !pointer && !moved_in_batch
            && !reflow && !retired_pointer && !composition_busy, |_| false, false);
        if reflow {
            self.focus.moved = self.focus.current.is_some();
            self.focus.by_pointer = false;
            ctx.request_repaint();
        }
        let prior_focus = self.focus.current;
        let options: Vec<_> = T::OPTIONS.iter().map(|mode| mode.label(lang)).collect();
        let mut painted = None;
        let outcome = match primitives::sp_dropdown_overlay_with_painted_rect(
            ui,
            &mut self.focus,
            screen,
            T::title(),
            &options,
            index(opened.value),
            scale,
            &mut painted,
        ) {
            SpDropdownOutcome::Open => PickerOutcome::Open,
            SpDropdownOutcome::Cancelled if pointer && (reflow || retired_pointer) => {
                // A retired outside release is not a fresh Back. Explicit
                // Escape and unavailable surfaces are handled above.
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
                if moved_in_batch || reflow || retired_pointer || composition_busy
                    || (T::STRICT_POSITION_INPUT && (ctx.will_discard() || ctx.current_pass_index() != 0))
                {
                    self.focus.current = prior_focus;
                    self.focus.by_pointer = false;
                    ctx.request_repaint();
                    set_keyboard_notice_region(ctx, KeyboardNoticeRegion::Dropdown, painted);
                    return PickerOutcome::Open;
                }
                self.cancel(ctx);
                let Some(to) = T::OPTIONS.get(i).copied().filter(|to| *to != live) else {
                    return PickerOutcome::Cancelled;
                };
                PickerOutcome::Selected(Selection { from: live, to })
            }
        };
        if matches!(outcome, PickerOutcome::Open) {
            set_keyboard_notice_region(ctx, KeyboardNoticeRegion::Dropdown, painted);
        }
        outcome
    }
}

impl KeyboardDropdown<OskPositionMode> {
    pub(super) fn open_position(&mut self, ctx: &egui::Context, live: OskPositionMode,
        visit: PositionPrefsVisit,
    ) -> bool {
        self.open_scoped(ctx, true, live, Some(visit.root), visit.wake)
    }

    pub(super) fn position_visit(&self) -> Option<PositionPrefsVisit> {
        let opened = self.opened?;
        Some(PositionPrefsVisit { root: opened.visit?, wake: opened.position_wake })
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
    use crate::test_textures::FrameTextures;

    /// Construct BigPicture in an isolated non-inlined frame and keep only the
    /// heap pointer on test stacks so unoptimized ARM64 debug frames never
    /// accumulate multiple ~hundred-KiB BigPicture locals simultaneously.
    #[inline(never)]
    fn boxed_bigpicture() -> Box<BigPicture> {
        Box::new(BigPicture::default())
    }

    fn screen() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))
    }

    fn run_picker(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        events: Vec<Event>,
        mut render: impl FnMut(&Ui) -> Outcome,
    ) -> Outcome {
        let mut seen = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(screen()),
                ..Default::default()
            },
            |ui| {
                seen.get_or_insert_with(|| render(ui));
            },
        );
        textures.finish(&mut out);
        seen.expect("real egui modal frame")
    }

    fn frame(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        picker: &mut PositionDropdown,
        live: OskPositionMode,
        events: Vec<Event>,
        confirm: bool,
    ) -> Outcome {
        run_picker(ctx, textures, events, |ui| {
            picker.draw(ui, screen(), 1.0, live, i18n::language(), None, confirm)
        })
    }

    fn open_virtual_picker(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        picker: &mut PositionDropdown,
        live: OskPositionMode,
    ) {
        let opening = run_picker(ctx, textures, vec![], |ui| {
            assert!(picker.open(ctx, true, live));
            picker.draw(ui, screen(), 1.0, live, i18n::language(), None, false)
        });
        assert_eq!(opening, Outcome::Open);
    }

    #[test]
    fn w52_keyboard_dropdown_notice_reflows_actual_painted_card_and_retires_on_cancel() {
        use crate::shell::painted_keyboard_notice_regions;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut picker = PositionDropdown::default();
        let live = OskPositionMode::DockBottom;
        let frames = [(1.0,1.0,800.0), (1.2,1.0,800.0), (1.5,1.0,800.0),
            (2.0,1.5,640.0)];
        let mut prior = None;
        for (i, (time,dpr,width)) in frames.into_iter().enumerate() {
            let viewport = Rect::from_min_size(Pos2::ZERO,vec2(width,600.0));
            let mut raw=egui::RawInput { screen_rect: Some(viewport), time:Some(time), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out=ctx.run_ui(raw,|ui|{
                assert_eq!(painted_keyboard_notice_regions(ui.ctx()),[None;4]);
                if i==0 { assert!(picker.open(ui.ctx(),true,live)); }
                assert_eq!(picker.draw(ui, viewport, dpr, live, i18n::language(),None,false),Outcome::Open);
                let actual=painted_keyboard_notice_regions(ui.ctx())[3];
                if i==0 { assert!(actual.is_none()); }
                if i>=2 {
                    let rect=actual.expect("actually painted dropdown");
                    assert!(ui.ctx().content_rect().contains_rect(rect));
                    if i==3 {
                        assert_ne!(prior,Some(rect));
                        assert!(picker.cancel(ui.ctx()));
                        assert_eq!(painted_keyboard_notice_regions(ui.ctx()),[None;4]);
                    }
                    prior=Some(rect);
                }
                assert!(crate::shell::painted_keyboard_rect(ui.ctx()).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_osk_position_picker_retires_the_previous_visit_on_release() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let prior = KeyboardPrefsVisit { page: 11, entered_at: 2, viewport: egui::ViewportId::ROOT };
        let next = KeyboardPrefsVisit { page: 12, ..prior };
        assert_ne!(prior.option_key("overlay:top"), next.option_key("overlay:top"));
        prior.publish(&ctx);
        let mut picker = PositionDropdown::default();
        let live = OskPositionMode::DockBottom;
        open_virtual_picker(&ctx, &mut textures, &mut picker, live);
        assert_eq!(frame(&ctx, &mut textures, &mut picker, live, vec![], false), Outcome::Open);
        let pos = ctx.read_response(Id::unique(("sp-dropdown-opt", title(), index(OskPositionMode::DockTop))))
            .expect("visible option").rect.center();
        let pointer = |pressed| vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ];
        assert_eq!(frame(&ctx, &mut textures, &mut picker, live, pointer(true), false), Outcome::Open);
        next.publish(&ctx);
        assert_eq!(frame(&ctx, &mut textures, &mut picker, live, pointer(false), true), Outcome::Cancelled);
        assert!(!picker.is_open());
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
    fn w52_position_retires_mixed_touch_until_a_fresh_gesture_at_all_ui_scales() {
        use super::super::dropdowns::{
            capture_settings_dropdown, resolve_osk_position_dropdown, try_open_osk_position_row,
        };
        use super::super::super::Press;
        use super::super::super::osk_prefs::{OskInputLanguage, OskPositionSurface};

        for scale in [0.85, 1.0, 1.42, 1.5] {
            // Run the original mixed-contact matrix both before the legacy
            // shared position is split, and with an independent overlay dock.
            let separate = Some(OskPositionMode::DockBottom);
            for (scrim, move_phase, overlay_position) in [
                (false, 0, None), (false, 1, None), (true, 1, None), (true, 2, None),
                (false, 0, separate), (false, 1, separate), (true, 1, separate), (true, 2, separate),
            ] {
                let ctx = egui::Context::default();
                ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
                let mut textures = FrameTextures::default();
                let mut bp = boxed_bigpicture();
                bp.open_settings_at(KEYBOARD, 0.0);
                apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                bp.sync_skin_with_ctx(&ctx);
                bp.settings.osk_prefs_loaded = true;
                let original = OskPreferences {
                    theme: OskThemePreset::NightShift,
                    overlay_position,
                    scale_pct: 115,
                    opacity_pct: 83,
                    trackpad_sensitivity_pct: 127,
                    key_hover_haptics: false,
                    trigger_clicks: false,
                    enabled_languages: vec![
                        OskInputLanguage::RuRu,
                        OskInputLanguage::ZhCnPinyin,
                        OskInputLanguage::EnUsQwerty,
                    ],
                    ..Default::default()
                };
                assert_eq!(original.position, OskPositionMode::AutoAvoidFocus);
                let old_overlay = overlay_position.unwrap_or(OskPositionMode::AutoAvoidFocus);
                assert_eq!(original.position_for(OskPositionSurface::GameOverlay), old_overlay);
                bp.settings.osk_prefs = original.clone();
                bp.scroller("rows").pos = 27.0;
                bp.scroller("rows").target = 53.0;
                super::super::super::paint::set_reduced_motion_ctx(&ctx, true);

                let mut writes = Vec::<OskPreferences>::new();
                let drive = |textures: &mut FrameTextures, bp: &mut BigPicture,
                                 writes: &mut Vec<OskPreferences>, opening, events, mut presses| {
                    let mut out = ctx.run_ui(egui::RawInput {
                        focused: true, screen_rect: Some(screen()), events, ..Default::default()
                    }, |ui| {
                        if opening {
                            assert!(try_open_osk_position_row(bp, &ctx, ROW_KEY, true, true));
                        }
                        let input = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                        assert!(input.blocks_background && presses.is_empty());
                        bp.focus.pause_frame();
                        resolve_osk_position_dropdown(bp, ui, screen(), scale, &input, |prefs| {
                            writes.push(prefs.clone());
                        });
                    });
                    textures.finish(&mut out);
                };
                drive(&mut textures, &mut bp, &mut writes, true, vec![], vec![]);
                drive(&mut textures, &mut bp, &mut writes, false, vec![], vec![]);
                let target = OskPositionMode::DockTop;
                let id = |mode| Id::unique(("sp-dropdown-opt", title(), index(mode)));
                let target_rect = ctx.read_response(id(target)).expect("visible position row").interact_rect;
                assert!(target_rect.is_positive() && screen().contains_rect(target_rect));
                let target_pos = target_rect.center();
                let pos = if scrim { Pos2::new(8.0, 8.0) } else { target_pos };
                let touch = |pos, contact, pressed| vec![
                    Event::Touch {
                        device_id: egui::TouchDeviceId(1),
                        id: egui::TouchId(contact),
                        phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                        pos, force: None,
                    },
                    Event::PointerMoved(pos),
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                ];
                let pad = |phase| if phase == move_phase {
                    // A horizontal Move is filtered from navigation, but still
                    // conveys the switch of input source during this contact.
                    vec![(Press::Move(Dir::Left), false)]
                } else { vec![] };
                drive(&mut textures, &mut bp, &mut writes, false, touch(pos, 1, true), pad(0));
                drive(&mut textures, &mut bp, &mut writes, false, vec![], pad(1));
                drive(&mut textures, &mut bp, &mut writes, false, touch(pos, 1, false), pad(2));
                assert!(writes.is_empty(), "retired release must not save: {scale}, {scrim}, {move_phase}");
                assert!(bp.settings.osk_position_dropdown.is_open(), "retired scrim is not Back");
                assert_eq!(bp.settings.osk_prefs, original);
                assert_eq!(bp.settings.osk_position_dropdown.focus.current, Some(id(original.position)));

                drive(&mut textures, &mut bp, &mut writes, false, vec![], vec![]);
                drive(&mut textures, &mut bp, &mut writes, false, touch(target_pos, 2, true), vec![]);
                assert!(writes.is_empty(), "fresh press is not a release");
                drive(&mut textures, &mut bp, &mut writes, false, touch(target_pos, 2, false), vec![]);
                // A genuine desktop change must materialize the previous
                // shared overlay position exactly once, not move it with
                // the desktop or overwrite an already separate overlay.
                let expected = OskPreferences {
                    position: target, overlay_position: Some(old_overlay), ..original
                };
                assert_eq!(writes, [expected.clone()]);
                assert_eq!(bp.settings.osk_prefs, expected);
                assert_eq!(bp.settings.osk_prefs.position_for(OskPositionSurface::Desktop), target);
                assert_eq!(bp.settings.osk_prefs.position_for(OskPositionSurface::GameOverlay), old_overlay);
                assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(expected));
                assert!(!bp.settings.osk_position_dropdown.is_open());
                assert_eq!(bp.page(), Page::Settings);
                assert_eq!(bp.focus.current, Some(root_focus_id()));
                assert_eq!(bp.scroller("rows").pos, 27.0);
                assert_eq!(bp.scroller("rows").target, 53.0);
            }
        }
    }

    fn painted_option_label_centers(
        shapes: &[egui::epaint::ClippedShape],
        option: OskPositionMode,
    ) -> Vec<(Rect, Pos2)> {
        fn visit(
            shape: &egui::Shape,
            option: OskPositionMode,
            clip: Rect,
            out: &mut Vec<(Rect, Pos2)>,
        ) {
            match shape {
                egui::Shape::Text(text)
                    if [
                        i18n::Lang::English,
                        i18n::Lang::Russian,
                        i18n::Lang::French,
                        i18n::Lang::Spanish,
                        i18n::Lang::SimplifiedChinese,
                    ]
                    .into_iter()
                    .any(|lang| text.galley.text() == option.display_name(lang)) =>
                {
                    out.push((clip, text.pos + text.galley.size() * 0.5));
                }
                egui::Shape::Vec(children) => {
                    for child in children {
                        visit(child, option, clip, out);
                    }
                }
                _ => {}
            }
        }
        let mut centers = Vec::new();
        for clipped in shapes {
            visit(&clipped.shape, option, clipped.clip_rect, &mut centers);
        }
        centers
    }

    #[test]
    fn w52_position_cjk_batch_retires_selection_without_losing_parent_at_narrow_scales() {
        use egui::ImeEvent;
        use super::super::dropdowns::{
            capture_settings_dropdown, resolve_osk_position_dropdown, try_open_osk_position_row,
        };
        use super::super::super::Press;

        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = FrameTextures::default();
            let mut bp = boxed_bigpicture();
            bp.open_settings_at(KEYBOARD, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
            bp.settings.osk_prefs_loaded = true;
            bp.scroller("rows").pos = 27.0;
            bp.scroller("rows").target = 53.0;
            let initial = bp.settings.osk_prefs.position;
            let target = OskPositionMode::DockTop;
            assert_eq!(initial, OskPositionMode::AutoAvoidFocus);
            let id = Id::unique(("sp-dropdown-opt", title(), index(target)));
            let mut writes = Vec::<OskPreferences>::new();
            let viewport = Rect::from_min_size(Pos2::ZERO, vec2(436.0, 320.0));
            let (_, fitted_scale) = super::super::dropdowns::settings_compat_picker_surface(
                viewport, viewport, scale,
            ).expect("narrow position picker fits");
            let expected_row = crate::bigpicture::paint::row_height(
                crate::bigpicture::steam_skin::SpMetrics::FIELD_ROW_HEIGHT, fitted_scale,
            );
            let drive = |textures: &mut FrameTextures, bp: &mut BigPicture,
                         writes: &mut Vec<OskPreferences>, opening, events, mut presses|
             -> (Option<Rect>, Vec<(Rect, Pos2)>) {
                let mut raw = egui::RawInput {
                    focused: true, screen_rect: Some(viewport), events, ..Default::default()
                };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                let mut current_pass_hit = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    if opening {
                        assert!(try_open_osk_position_row(bp, &ctx, ROW_KEY, true, true));
                    }
                    let input = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                    assert!(input.blocks_background && presses.is_empty());
                    bp.focus.pause_frame();
                    resolve_osk_position_dropdown(bp, ui, viewport, scale, &input, |prefs| {
                        writes.push(prefs.clone());
                    });
                    // egui swaps this_pass and prev_pass at end_pass without clearing the
                    // recycled map until the next begin_pass; an out-of-pass read_response
                    // can therefore return the prior frame's clipped row at 1.42 and 1.5.
                    current_pass_hit = ui
                        .ctx()
                        .viewport(|v| v.this_pass.widgets.get(id).map(|r| r.interact_rect));
                });
                textures.finish(&mut out);
                (current_pass_hit, painted_option_label_centers(&out.shapes, target))
            };
            // Focus and reveal Dock Top through the same pad path as Settings.
            // At the narrow scales it starts clipped, so assigning its ID
            // directly would leave the next A responsible only for scrolling.
            let focus_dock_top = |textures: &mut FrameTextures, bp: &mut BigPicture,
                                  writes: &mut Vec<OskPreferences>| {
                let mut revealed = None;
                let mut painted = Vec::new();
                for _ in 0..2 {
                    let (hit, labels) = drive(
                        textures,
                        bp,
                        writes,
                        false,
                        vec![],
                        vec![(Press::Move(Dir::Down), false)],
                    );
                    revealed = hit;
                    painted = labels;
                }
                assert_eq!(bp.settings.osk_position_dropdown.focus.current, Some(id));
                let hit = revealed.expect("revealed narrow option");
                assert!(hit.is_positive() && viewport.contains_rect(hit));
                assert!(hit.height() + 0.5 >= expected_row, "Dock Top is fully visible at {scale}");
                assert!(
                    ctx.interactive_rects_last_pass().contains(&hit),
                    "last-pass hit registry matches revealed Dock Top at {scale}"
                );
                let (focused_rect, _) = bp
                    .settings
                    .osk_position_dropdown
                    .focus
                    .focused()
                    .expect("focused Dock Top row");
                assert!(
                    (focused_rect.min - hit.min).length() < 0.01
                        && (focused_rect.max - hit.max).length() < 0.01,
                    "focused Dock Top row matches unclipped hit at {scale}"
                );
                assert!(
                    painted
                        .iter()
                        .any(|(clip, center)| clip.contains(*center) && hit.contains(*center)),
                    "Dock Top label painted inside revealed hit at {scale}"
                );
                hit.center()
            };
            let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None });
            let commit = || Event::Ime(ImeEvent::Commit("\u{4f60}".into()));
            let confirm = || vec![(Press::A, false)];
            drive(&mut textures, &mut bp, &mut writes, true, vec![], vec![]);
            let (initial_hit, _) = drive(&mut textures, &mut bp, &mut writes, false, vec![], vec![]);
            if scale > 1.0 {
                let clipped = initial_hit.expect("initially clipped Dock Top at narrow scale");
                assert!(
                    clipped.height() + 0.5 < expected_row,
                    "Dock Top starts clipped before scrolling at {scale}"
                );
            }
            let pos = focus_dock_top(&mut textures, &mut bp, &mut writes);
            drive(&mut textures, &mut bp, &mut writes, false, vec![preedit()], confirm());
            drive(&mut textures, &mut bp, &mut writes, false, vec![], confirm());
            drive(&mut textures, &mut bp, &mut writes, false, vec![commit()], confirm());
            assert!(writes.is_empty());
            assert!(bp.settings.osk_position_dropdown.is_open());
            assert_eq!(bp.settings.osk_position_dropdown.focus.current, Some(id));

            let pointer = |pressed| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            drive(&mut textures, &mut bp, &mut writes, false, vec![preedit(), Event::PointerMoved(pos), pointer(true)], vec![]);
            drive(&mut textures, &mut bp, &mut writes, false, vec![commit()], vec![]);
            drive(&mut textures, &mut bp, &mut writes, false, vec![pointer(false)], vec![]);
            assert!(writes.is_empty(), "old contact must not re-arm after commit at {scale}");
            assert!(bp.settings.osk_position_dropdown.is_open());

            // Cancel still beats the composition and A in the same batch.
            drive(&mut textures, &mut bp, &mut writes, false, vec![preedit()], vec![(Press::A, false), (Press::B, false)]);
            assert!(writes.is_empty());
            assert!(!bp.settings.osk_position_dropdown.is_open());
            assert_eq!(bp.focus.current, Some(root_focus_id()));
            assert_eq!(bp.page(), Page::Settings);

            drive(&mut textures, &mut bp, &mut writes, true, vec![], vec![]);
            drive(&mut textures, &mut bp, &mut writes, false, vec![], vec![]);
            let old_visit = bp.settings.osk_position_dropdown.opened.unwrap().visit;
            assert_eq!(old_visit, Some(KeyboardPrefsVisit::for_root(&bp, &ctx)));
            focus_dock_top(&mut textures, &mut bp, &mut writes);
            bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
            drive(&mut textures, &mut bp, &mut writes, false, vec![], confirm());
            assert!(writes.is_empty(), "A belonged to the retired visit at {scale}");
            assert!(!bp.settings.osk_position_dropdown.is_open());
            assert_eq!(bp.focus.current, Some(root_focus_id()));

            drive(&mut textures, &mut bp, &mut writes, true, vec![], vec![]);
            drive(&mut textures, &mut bp, &mut writes, false, vec![], vec![]);
            focus_dock_top(&mut textures, &mut bp, &mut writes);
            drive(&mut textures, &mut bp, &mut writes, false, vec![], confirm());
            assert_eq!(writes.len(), 1, "fresh A should save exactly once at {scale}");
            assert_eq!(bp.settings.osk_prefs.position, target);
            assert_eq!(bp.focus.current, Some(root_focus_id()));
            assert_eq!(bp.scroller("rows").pos, 27.0);
            assert_eq!(bp.scroller("rows").target, 53.0);
        }
    }

    #[inline(never)]
    fn setup_narrow_osk_position_host(
        viewport: Rect,
        scale: f32,
    ) -> (egui::Context, FrameTextures, Box<BigPicture>, Option<f32>) {
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let textures = FrameTextures::default();
        let mut bp = boxed_bigpicture();
        bp.open_settings_at(KEYBOARD, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
        bp.settings.osk_prefs_loaded = true;
        let expected_row = super::super::dropdowns::settings_compat_picker_surface(
            viewport, viewport, scale,
        )
        .map(|(_, fitted_scale)| {
            crate::bigpicture::paint::row_height(
                crate::bigpicture::steam_skin::SpMetrics::FIELD_ROW_HEIGHT,
                fitted_scale,
            )
        });
        (ctx, textures, bp, expected_row)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn step_narrow_osk_position_host(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        bp: &mut BigPicture,
        writes: &mut Vec<OskPreferences>,
        viewport: Rect,
        scale: f32,
        target: OskPositionMode,
        id: Id,
        opening: bool,
        events: Vec<Event>,
        mut presses: Vec<(super::super::super::Press, bool)>,
    ) -> (Option<Rect>, Vec<(Rect, Pos2)>) {
        use super::super::dropdowns::{
            capture_settings_dropdown, resolve_osk_position_dropdown, try_open_osk_position_row,
        };
        let mut raw = egui::RawInput {
            focused: true,
            screen_rect: Some(viewport),
            events,
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let mut current_pass_hit = None;
        let mut out = ctx.run_ui(raw, |ui| {
            if opening {
                assert!(try_open_osk_position_row(bp, ctx, ROW_KEY, true, true));
            }
            let input = capture_settings_dropdown(bp, ctx, &mut presses, true, true);
            assert!(input.blocks_background && presses.is_empty());
            bp.focus.pause_frame();
            resolve_osk_position_dropdown(bp, ui, viewport, scale, &input, |prefs| {
                writes.push(prefs.clone());
            });
            current_pass_hit = ui
                .ctx()
                .viewport(|v| v.this_pass.widgets.get(id).map(|r| r.interact_rect));
        });
        textures.finish(&mut out);
        (current_pass_hit, painted_option_label_centers(&out.shapes, target))
    }

    #[inline(never)]
    fn assert_narrow_clipped_dock_top_sliver_and_direct_a(
        viewport: Rect,
        scale: f32,
        starts_offscreen: bool,
        target: OskPositionMode,
        id: Id,
    ) {
        use super::super::super::Press;

        // 1) A clipped sliver tap cannot select Dock Top, and direct A on a
        // focused-but-unscrolled Dock Top only reveals it before a fresh A saves.
        let (ctx, mut textures, mut bp, expected_row) =
            setup_narrow_osk_position_host(viewport, scale);
        let expected_row = expected_row.expect("narrow viewport still fits one full row");
        let mut writes = Vec::new();
        step_narrow_osk_position_host(
            &ctx, &mut textures, &mut bp, &mut writes, viewport, scale, target, id, true,
            vec![], vec![],
        );
        let (initial_hit, _) = step_narrow_osk_position_host(
            &ctx, &mut textures, &mut bp, &mut writes, viewport, scale, target, id, false,
            vec![], vec![],
        );
        if starts_offscreen {
            assert!(
                initial_hit.is_none(),
                "Dock Top starts completely offscreen on {viewport:?} at {scale}"
            );
        } else {
            let clipped = initial_hit.expect("clipped narrow Dock Top sliver");
            assert!(clipped.is_positive() && viewport.contains_rect(clipped));
            assert!(
                clipped.height() + 0.5 < expected_row,
                "Dock Top starts clipped on {viewport:?} at {scale}"
            );
            let sliver = clipped.center();
            let pointer = |pressed| {
                vec![
                    Event::PointerMoved(sliver),
                    Event::PointerButton {
                        pos: sliver,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            step_narrow_osk_position_host(
                &ctx, &mut textures, &mut bp, &mut writes, viewport, scale, target, id, false,
                pointer(true), vec![],
            );
            step_narrow_osk_position_host(
                &ctx, &mut textures, &mut bp, &mut writes, viewport, scale, target, id, false,
                pointer(false), vec![],
            );
            assert!(
                writes.is_empty(),
                "tapping clipped Dock Top sliver must not save at {scale}"
            );
            assert!(bp.settings.osk_position_dropdown.is_open());
            assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::AutoAvoidFocus);
        }

        bp.settings.osk_position_dropdown.focus.redirect_direction(id);
        let (revealed_hit, painted) = step_narrow_osk_position_host(
            &ctx,
            &mut textures,
            &mut bp,
            &mut writes,
            viewport,
            scale,
            target,
            id,
            false,
            vec![],
            vec![(Press::A, false)],
        );
        assert!(
            writes.is_empty(),
            "first A on unscrolled Dock Top must only reveal at {scale}"
        );
        assert!(bp.settings.osk_position_dropdown.is_open());
        assert_eq!(bp.settings.osk_position_dropdown.focus.current, Some(id));
        let hit = revealed_hit.expect("A revealed Dock Top in this pass");
        assert!(hit.is_positive() && viewport.contains_rect(hit));
        assert!(
            hit.height() + 0.5 >= expected_row,
            "revealed Dock Top is full height at {scale}"
        );
        assert!(ctx.interactive_rects_last_pass().contains(&hit));
        assert!(
            painted
                .iter()
                .any(|(clip, center)| clip.contains(*center) && hit.contains(*center)),
            "revealed Dock Top label is painted inside hit at {scale}"
        );

        step_narrow_osk_position_host(
            &ctx,
            &mut textures,
            &mut bp,
            &mut writes,
            viewport,
            scale,
            target,
            id,
            false,
            vec![],
            vec![(Press::A, false)],
        );
        assert_eq!(writes.len(), 1, "fresh A after reveal saves once at {scale}");
        assert_eq!(bp.settings.osk_prefs.position, target);
        assert!(!bp.settings.osk_position_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(root_focus_id()));
    }

    #[inline(never)]
    fn assert_narrow_clipped_dock_top_move_down_retires_confirm(
        viewport: Rect,
        scale: f32,
        target: OskPositionMode,
        id: Id,
    ) {
        use super::super::super::Press;

        // 2) Move(Down) + A in the same batch reveals Dock Top via pad scroll
        // while retiring the ambiguous confirm until the next fresh A.
        let (ctx, mut textures, mut bp, expected_row) =
            setup_narrow_osk_position_host(viewport, scale);
        let expected_row = expected_row.expect("narrow viewport still fits one full row");
        let mut writes = Vec::new();
        step_narrow_osk_position_host(
            &ctx, &mut textures, &mut bp, &mut writes, viewport, scale, target, id, true,
            vec![], vec![],
        );
        step_narrow_osk_position_host(
            &ctx, &mut textures, &mut bp, &mut writes, viewport, scale, target, id, false,
            vec![], vec![],
        );
        step_narrow_osk_position_host(
            &ctx,
            &mut textures,
            &mut bp,
            &mut writes,
            viewport,
            scale,
            target,
            id,
            false,
            vec![],
            vec![(Press::Move(Dir::Down), false)],
        );
        let (revealed_hit, painted) = step_narrow_osk_position_host(
            &ctx,
            &mut textures,
            &mut bp,
            &mut writes,
            viewport,
            scale,
            target,
            id,
            false,
            vec![],
            vec![(Press::Move(Dir::Down), false), (Press::A, false)],
        );
        assert!(writes.is_empty(), "Move+A must not save on reveal frame at {scale}");
        assert!(bp.settings.osk_position_dropdown.is_open());
        assert_eq!(bp.settings.osk_position_dropdown.focus.current, Some(id));
        let hit = revealed_hit.expect("Move(Down) revealed Dock Top in this pass");
        assert!(hit.is_positive() && viewport.contains_rect(hit));
        assert!(
            hit.height() + 0.5 >= expected_row,
            "pad-revealed Dock Top is full height at {scale}"
        );
        assert!(ctx.interactive_rects_last_pass().contains(&hit));
        assert!(
            painted
                .iter()
                .any(|(clip, center)| clip.contains(*center) && hit.contains(*center)),
            "pad-revealed Dock Top label is painted inside hit at {scale}"
        );

        step_narrow_osk_position_host(
            &ctx,
            &mut textures,
            &mut bp,
            &mut writes,
            viewport,
            scale,
            target,
            id,
            false,
            vec![],
            vec![(Press::A, false)],
        );
        assert_eq!(writes.len(), 1, "fresh A after Move+A retirement saves once at {scale}");
        assert_eq!(bp.settings.osk_prefs.position, target);
        assert!(!bp.settings.osk_position_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(root_focus_id()));
    }

    #[inline(never)]
    fn assert_narrow_impossible_height_fails_closed(
        tiny: Rect,
        scale: f32,
        target: OskPositionMode,
        id: Id,
    ) {
        // 3) Impossible narrow height (< 0.5 adapted scale) fails closed without saving.
        let (ctx, mut textures, mut bp, expected_row) =
            setup_narrow_osk_position_host(tiny, scale);
        assert!(expected_row.is_none());
        let mut writes = Vec::new();
        step_narrow_osk_position_host(
            &ctx, &mut textures, &mut bp, &mut writes, tiny, scale, target, id, true,
            vec![], vec![],
        );
        assert!(!bp.settings.osk_position_dropdown.is_open());
        assert!(writes.is_empty());
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::AutoAvoidFocus);
        assert_eq!(bp.focus.current, Some(root_focus_id()));
        assert_eq!(bp.page(), Page::Settings);
    }

    #[test]
    fn w53_m28li_narrow_clipped_dock_top_retires_direct_confirm_and_tap_until_scrolled() {
        let target = OskPositionMode::DockTop;
        let id = Id::unique(("sp-dropdown-opt", title(), index(target)));

        for (viewport, scale, starts_offscreen) in [
            (Rect::from_min_size(Pos2::ZERO, vec2(436.0, 320.0)), 1.42, false),
            (Rect::from_min_size(Pos2::ZERO, vec2(436.0, 320.0)), 1.5, false),
            (Rect::from_min_size(Pos2::ZERO, vec2(360.0, 178.0)), 1.42, true),
            (Rect::from_min_size(Pos2::ZERO, vec2(360.0, 178.0)), 1.5, true),
        ] {
            assert_narrow_clipped_dock_top_sliver_and_direct_a(
                viewport, scale, starts_offscreen, target, id,
            );
            assert_narrow_clipped_dock_top_move_down_retires_confirm(
                viewport, scale, target, id,
            );
        }

        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 72.0));
        assert_narrow_impossible_height_fails_closed(tiny, 1.42, target, id);
    }

    #[test]
    fn w52_position_compact_scroll_clamps_to_both_edges_at_all_ui_scales() {
        struct FrameSample {
            outcome: Outcome,
            response: Option<Rect>,
            current_hit: bool,
            painted: Vec<(Rect, Pos2)>,
            trace: String,
        }

        fn collect_label_centers(
            shape: &egui::Shape,
            label: &str,
            clip: Rect,
            centers: &mut Vec<(Rect, Pos2)>,
        ) {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    centers.push((clip, text.pos + text.galley.size() * 0.5));
                }
                egui::Shape::Vec(children) => {
                    for child in children {
                        collect_label_centers(child, label, clip, centers);
                    }
                }
                _ => {}
            }
        }

        let viewport = Rect::from_min_size(Pos2::new(65.0, 180.0), vec2(360.0, 178.0));
        let live = OskPositionMode::AutoAvoidFocus;
        let bottom = OskPositionMode::DockTop;
        let id = |mode| Id::unique(("sp-dropdown-opt", title(), index(mode)));
        let wheel_y = |events: &[Event]| {
            events
                .iter()
                .filter_map(|event| match event {
                    Event::MouseWheel { delta, .. } => Some(delta.y),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for scale in [0.85, 1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = FrameTextures::default();
            super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
            let mut picker = PositionDropdown::default();
            open_virtual_picker(&ctx, &mut textures, &mut picker, live);
            let drive = |textures: &mut FrameTextures, picker: &mut PositionDropdown,
                         events, confirm, target: OskPositionMode| {
                let mut seen = None;
                let lang = i18n::language();
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events,
                        screen_rect: Some(screen()),
                        ..Default::default()
                    },
                    |ui| {
                        let frame = ctx.cumulative_frame_nr();
                        let clip = ui.clip_rect().intersect(ui.painter().clip_rect());
                        let (pointer, raw, before) = ui.input(|input| {
                            (
                                input.pointer.interact_pos(),
                                wheel_y(&input.raw.events),
                                wheel_y(&input.events),
                            )
                        });
                        let outcome = picker.draw(ui, viewport, scale, live, lang, None, confirm);
                        let after = ui.input(|input| wheel_y(&input.events));
                        // Read this exact option after its real draw, while
                        // this pass's widget registration is still current.
                        // After run_ui, read_response can return the prior
                        // pass's clipped row even with max_passes == 1.
                        let response = ui.ctx().read_response(id(target)).map(|r| r.interact_rect);
                        seen = Some((
                            outcome,
                            response,
                            format!(
                                "frame={frame} target={target:?} clip={clip:?} pointer={pointer:?} \
                                 wheel raw={raw:?} before={before:?} after={after:?} A={confirm}"
                            ),
                        ));
                    },
                );
                textures.finish(&mut output);

                let (outcome, response, inputs) = seen.expect("real egui modal frame");
                // Keep the after-frame cache only for diagnosis, never as
                // proof of the new row. The independent last-pass registry
                // and painted label must agree with the in-frame response.
                let cached_after = ctx.read_response(id(target)).map(|r| r.interact_rect);
                let hits = ctx.interactive_rects_last_pass();
                let current_hit = response.is_some_and(|r| hits.contains(&r));
                let mut painted = Vec::new();
                let label = target.display_name(lang);
                for shape in &output.shapes {
                    collect_label_centers(&shape.shape, label, shape.clip_rect, &mut painted);
                }
                let trace = format!(
                    "{inputs} outcome={outcome:?} response={response:?} cached_after={cached_after:?} \
                     current_hit={current_hit} hits={hits:?} label={label:?} painted={painted:?}"
                );
                FrameSample { outcome, response, current_hit, painted, trace }
            };
            let initial = drive(&mut textures, &mut picker, vec![], false, live);
            assert_eq!(initial.outcome, Outcome::Open, "scale={scale} {}", initial.trace);
            let first = initial.response.unwrap_or_else(|| {
                panic!("first row is visible: scale={scale} viewport={viewport:?} {}", initial.trace)
            });
            let (surface, effective) = super::super::dropdowns::settings_compat_picker_surface(
                viewport, screen(), scale,
            ).unwrap_or_else(|| {
                panic!(
                    "compact surface fits one complete tap target: scale={scale} viewport={viewport:?} {}",
                    initial.trace
                )
            });
            let card_half = surface.height() * 0.85 * 0.5;
            let list_top = surface.center().y - card_half + 56.0 * effective;
            let list_bottom = surface.center().y + card_half - 8.0 * effective;
            let geometry = format!(
                "scale={scale} effective={effective} viewport={viewport:?} surface={surface:?} \
                 first={first:?} list_top={list_top} list_bottom={list_bottom}"
            );
            assert!((first.top() - list_top).abs() < 0.02, "{geometry} {}", initial.trace);
            let wheel = |dy| vec![
                Event::PointerMoved(first.center()),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, dy),
                    phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                },
            ];
            let down = drive(&mut textures, &mut picker, wheel(-1_000.0), true, bottom);
            assert_eq!(down.outcome, Outcome::Open, "{geometry} down={}", down.trace);
            let last = down.response.unwrap_or_else(|| {
                panic!("last row revealed: {geometry} initial={} down={}", initial.trace, down.trace)
            });
            assert!(
                viewport.contains_rect(last) && last.height() >= super::super::super::paint::MIN_HIT_TARGET_PX - 0.01,
                "{geometry} last={last:?} contains={} hit_height={} initial={} down={}",
                viewport.contains_rect(last), last.height(), initial.trace, down.trace
            );
            assert!((last.bottom() - list_bottom).abs() < 0.02, "{geometry} last={last:?} down={}", down.trace);
            let up = drive(&mut textures, &mut picker, wheel(1_000.0), true, live);
            assert_eq!(up.outcome, Outcome::Open, "{geometry} up={}", up.trace);
            let first_again = up.response.unwrap_or_else(|| {
                panic!("first row revealed: {geometry} down={} up={}", down.trace, up.trace)
            });
            assert_eq!(first_again, first, "{geometry} down={} up={}", down.trace, up.trace);
            assert!(picker.cancel_from_host(), "{geometry} up={}", up.trace);

            for (phase, sample, hit) in [
                ("initial", &initial, first),
                ("lower edge", &down, last),
                ("upper edge", &up, first_again),
            ] {
                assert!(
                    sample.current_hit
                        && sample.painted.iter().any(|(clip, center)| {
                            clip.contains(*center) && hit.contains(*center)
                        }),
                    "{phase}: expected this frame's painted option inside its registered touch row; \
                     {geometry} hit={hit:?} {}",
                    sample.trace
                );
            }
        }
    }

    #[test]
    fn w52_position_pref_selects_the_actual_dock_and_auto_avoids_the_field_at_all_ui_scales() {
        use super::super::super::osk::painted_keyboard_rect;

        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut bp = boxed_bigpicture();
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        let screen = Rect::from_min_size(Pos2::new(20.0, 16.0), vec2(1240.0, 730.0));
        for scale in [0.85, 1.0, 1.42, 1.5] {
            for (position, field_top, dock_top) in [
                (OskPositionMode::AutoAvoidFocus, true, false),
                (OskPositionMode::AutoAvoidFocus, false, true),
                (OskPositionMode::DockTop, true, true),
                (OskPositionMode::DockBottom, false, false),
            ] {
                let mut sink = FixtureSink::default();
                sink.prefs.position = position;
                sink.prefs.scale_pct = 115;
                sink.publish(&ctx);
                let mut osk = OskState::default();
                osk.instant_menus = true;
                osk.hover_haptics = false;
                osk.nav_sounds = false;
                let y = if field_top { screen.top() + 20.0 } else { screen.bottom() - 62.0 };
                let field = Rect::from_min_size(Pos2::new(screen.center().x - 110.0, y), vec2(220.0, 42.0));
                osk.field_rect = Some(field);
                let mut drive = |now| {
                    let mut painted = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        focused: true, screen_rect: Some(screen), time: Some(now), ..Default::default()
                    }, |ui| {
                        let actions = draw_overlay(
                            &mut osk, ui, &Theme::default(), scale, screen, now, "Search", OskInput::default(),
                        );
                        assert!(actions.is_empty(), "no input delivered to the synthetic field");
                        painted = painted_keyboard_rect(&ctx);
                    });
                    textures.finish(&mut out);
                    painted
                };
                // egui may spend an Area's first pass sizing it offscreen.
                let _sizing = drive(2.0);
                let panel = drive(2.3).expect("actual rendered keyboard reserves its panel");
                assert!(panel.is_positive() && screen.contains_rect(panel));
                let edge_distance = if dock_top { panel.top() - screen.top() }
                    else { screen.bottom() - panel.bottom() };
                assert!(edge_distance.abs() < 1.0, "{position:?} at {scale}: panel should touch the selected edge");
                assert_eq!(panel.intersects(field), position != OskPositionMode::AutoAvoidFocus);
                assert!(osk.rendered_key_bounds().is_some_and(|caps| panel.contains_rect(caps)));
            }
        }
    }

    #[test]
    fn w52_osk_same_bounds_density_change_retires_option_and_scrim_releases() {
        for (scale, outside) in [(1.0, false), (1.42, true), (1.5, false)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = FrameTextures::default();
            let mut picker = PositionDropdown::default();
            let live = OskPositionMode::DockTop;
            let target = OskPositionMode::DockBottom;
            open_virtual_picker(&ctx, &mut textures, &mut picker, live);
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
                textures.finish(&mut out);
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
    fn w52_m26a_short_dropdown_zoom_retires_confirm_on_same_fitted_geometry() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut picker = PositionDropdown::default();
        let live = OskPositionMode::DockTop;
        let target = OskPositionMode::DockBottom;
        let short = Rect::from_min_size(Pos2::new(30.0, 420.0), vec2(300.0, 125.0));
        let fitted = |scale| super::super::dropdowns::settings_compat_picker_surface(short, short, scale).unwrap().1;
        assert_eq!(fitted(1.0), fitted(1.5));
        open_virtual_picker(&ctx, &mut textures, &mut picker, live);
        let mut drive = |picker: &mut PositionDropdown, scale, dir, confirm| {
            run_picker(&ctx, &mut textures, vec![], |ui| {
                picker.draw(ui, short, scale, live, i18n::language(), dir, confirm)
            })
        };
        assert_eq!(drive(&mut picker, 1.0, None, false), Outcome::Open);
        // Dock Top is the last row; this non-wrapping list reaches Dock Bottom with Up.
        assert_eq!(drive(&mut picker, 1.0, Some(Dir::Up), false), Outcome::Open);
        let id = Id::unique(("sp-dropdown-opt", title(), index(target)));
        assert_eq!(picker.focus.current, Some(id));
        assert_eq!(drive(&mut picker, 1.5, None, true), Outcome::Open);
        assert_eq!(picker.focus.current, Some(id));
        assert_eq!(drive(&mut picker, 1.5, None, true), Outcome::Selected(Selection { from: live, to: target }));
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
    fn w52_keyboard_position_last_option_survives_independent_text_zoom() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let live = OskPositionMode::AutoAvoidFocus;
        let target = *OskPositionMode::ALL.last().expect("position options");
        assert_ne!(live, target);
        for scale in [1.0, 1.42, 1.5] {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 100);
            let mut picker = PositionDropdown::default();
            open_virtual_picker(&ctx, &mut textures, &mut picker, live);
            let viewport = Rect::from_min_size(Pos2::new(30.0, 40.0), vec2(360.0, 300.0));
            let mut drive = |picker: &mut PositionDropdown, dir, confirm| {
                run_picker(&ctx, &mut textures, vec![], |ui| {
                    picker.draw(ui, viewport, scale, live, i18n::language(), dir, confirm)
                })
            };
            assert_eq!(drive(&mut picker, None, false), Outcome::Open);
            for _ in index(live) + 1..OskPositionMode::ALL.len() {
                assert_eq!(drive(&mut picker, Some(Dir::Down), false), Outcome::Open);
                assert_eq!(drive(&mut picker, None, false), Outcome::Open);
            }
            let selected = Id::unique(("sp-dropdown-opt", title(), index(target)));
            assert_eq!(picker.focus.current, Some(selected));
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
            assert_eq!(drive(&mut picker, None, true), Outcome::Open);
            assert_eq!(picker.focus.current, Some(selected));
            let hit = ctx.read_response(selected).expect("real final option").interact_rect;
            assert!(hit.is_positive() && viewport.contains_rect(hit));
            assert_eq!(drive(&mut picker, None, true),
                Outcome::Selected(Selection { from: live, to: target }));
        }
    }

    #[test]
    fn w37_osk_bottom_choice_reflow_reveals_same_option_and_retires_held_pointer() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut picker = PositionDropdown::default();
        let live = OskPositionMode::DockTop;
        let long = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let short = Rect::from_min_size(Pos2::new(30.0, 420.0), vec2(300.0, 125.0));
        assert_eq!(run_picker(&ctx, &mut textures, vec![], |ui| {
            assert!(picker.open(&ctx, true, live));
            picker.draw(ui, long, 1.0, live, i18n::language(), None, false)
        }), Outcome::Open);
        let mut drive = |picker: &mut PositionDropdown, viewport: Rect, scale, events, dir, confirm, raw_move| {
            run_picker(&ctx, &mut textures, events, |ui|
                picker.draw_with_batch(ui, viewport, scale, live, i18n::language(), dir, confirm, raw_move))
        };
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
        let mut textures = FrameTextures::default();
        let mut bp = boxed_bigpicture();
        bp.open_settings_at(KEYBOARD, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.focus.current = Some(root_focus_id());
        bp.scroller("rows").pos = 42.0;
        bp.scroller("rows").target = 52.0;
        let mut picker = PositionDropdown::default();
        let mut sink = FixtureSink::default();
        sink.publish(&ctx);

        assert!(!picker.open(&ctx, false, sink.prefs.position));
        let opened = run_picker(&ctx, &mut textures, vec![], |ui| {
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
        let cancelled = run_picker(&ctx, &mut textures, vec![], |ui| {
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
        let cancelled = frame(&ctx, &mut textures, &mut picker, sink.prefs.position, vec![escape], true);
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
        let mut textures = FrameTextures::default();
        let mut bp = boxed_bigpicture();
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
            open_virtual_picker(&ctx, &mut textures, &mut picker, sink.prefs.position);
            assert_eq!(
                frame(&ctx, &mut textures, &mut picker, sink.prefs.position, vec![], false),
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
                frame(&ctx, &mut textures, &mut picker, sink.prefs.position, pointer(true), true),
                Outcome::Open
            );
            let choice = frame(&ctx, &mut textures, &mut picker, sink.prefs.position, pointer(false), true);
            let Outcome::Selected(selection) = choice else {
                panic!("must select only once")
            };
            assert_eq!(selection.target_for(sink.prefs.position), Some(target));
            sink.accept(&ctx, choice);
            sink.accept(&ctx, choice);
            assert_eq!(sink.writes, attempt + 1);
            assert_eq!(sink.prefs.position, target);
            assert_eq!(
                frame(&ctx, &mut textures, &mut picker, target, vec![], true),
                Outcome::Closed
            );

            osk.field_rect = Some(Rect::from_min_size(Pos2::new(40.0, y), vec2(200.0, 32.0)));
            let mut out = ctx.run_ui(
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
            );
            textures.finish(&mut out);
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
            frame(&ctx, &mut textures, &mut picker, OskPositionMode::DockTop, vec![], true),
            Outcome::Cancelled
        );
        assert_eq!(sink.writes, 3);

        open_virtual_picker(&ctx, &mut textures, &mut picker, sink.prefs.position);
        assert_eq!(
            frame(&ctx, &mut textures, &mut picker, sink.prefs.position, vec![], false),
            Outcome::Open,
        );
        let outcome = run_picker(&ctx, &mut textures, vec![], |ui| {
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
        let choice = frame(&ctx, &mut textures, &mut picker, sink.prefs.position, vec![], true);
        sink.accept(&ctx, choice);
        assert_eq!(sink.prefs.position, OskPositionMode::DockBottom);
        assert_eq!(sink.writes, 4, "one pad confirmation");
        assert_eq!(
            frame(&ctx, &mut textures, &mut picker, sink.prefs.position, vec![], true),
            Outcome::Closed
        );
    }

    fn open_theme(
        ctx: &egui::Context,
        picker: &mut ThemeDropdown,
        live: OskThemePreset,
    ) {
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
        let mut out = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(screen()),
                focused: true,
                ..Default::default()
            },
            |ui| {
                outcome.get_or_insert_with(|| draw(ui));
            },
        );
        crate::test_textures::finish_frame(ctx, &mut out);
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

    fn real_keyboard_frame(
        ctx: &egui::Context,
        osk: &mut OskState,
    ) -> egui::FullOutput {
        let full = keyboard_screen();
        // This is the existing no-grow path: Response rect and painter rect
        // have the same geometry, without simulating key motion or input.
        osk.instant_menus = true;
        osk.nav_sounds = false;
        osk.hover_haptics = false;
        let mut out = ctx.run_ui(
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
        );
        crate::test_textures::finish_frame(ctx, &mut out);
        out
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

    pub(in crate::bigpicture::settings) fn warm_keyboard_area_once(
        ctx: &egui::Context,
        preset: OskThemePreset,
    ) {
        assert!(
            egui::AreaState::load(ctx, keyboard_area_id()).is_none(),
            "only a new Context needs the invisible sizing frame"
        );
        let mut osk = OskState::default();
        let first = real_keyboard_frame(ctx, &mut osk);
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

    pub(in crate::bigpicture::settings) fn next_painted_q(
        ctx: &egui::Context,
        preset: OskThemePreset,
    ) -> egui::Color32 {
        let mut osk = OskState::default();
        assert!(
            egui::AreaState::load(ctx, keyboard_area_id()).and_then(|area| area.size).is_some(),
            "a visible sample (including after commit) must not run another sizing frame"
        );
        let out = real_keyboard_frame(ctx, &mut osk);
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
        let mut bp = boxed_bigpicture();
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

    #[test]
    fn w53_m42n_osk_pickers_retire_combined_reflow_contacts_and_restore_the_opening_row() {
        use super::super::dropdowns::{
            capture_settings_dropdown, draw_settings_dropdown_host, settings_dropdown_open,
            settings_picker_body, try_open_osk_position_row, try_open_osk_theme_row,
        };
        use super::super::super::Press;
        use egui::{TouchDeviceId, TouchId, TouchPhase, pos2};

        let full = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 740.0));
        let smaller = Rect::from_min_size(Pos2::ZERO, vec2(522.0, 370.0));
        let old_body = full.with_max_y(full.bottom() - 36.0);
        let new_body = smaller.with_max_y(smaller.bottom() - 90.0);
        for (theme, scrim, escape) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let mut bp = boxed_bigpicture();
            bp.open_settings_at(KEYBOARD, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
            bp.settings.osk_prefs_loaded = true;
            bp.settings.osk_prefs.position = OskPositionMode::ALL[0];
            bp.settings.osk_prefs.theme = OskThemePreset::ALL[0];
            bp.scroller("rows").pos = 27.0;
            bp.scroller("rows").target = 53.0;

            let before = bp.settings.osk_prefs.clone();
            let (root, title, last) = if theme {
                (theme_root_focus_id(), theme_title(), OskThemePreset::ALL.len() - 1)
            } else {
                (root_focus_id(), title(), OskPositionMode::ALL.len() - 1)
            };
            let target = Id::unique(("sp-dropdown-opt", title, last));
            let target_label = if theme {
                OskThemePreset::ALL[last].display_name(i18n::language())
            } else {
                OskPositionMode::ALL[last].display_name(i18n::language())
            };
            let writes = std::cell::RefCell::new(Vec::<OskPreferences>::new());
            let mut time = 0.0;
            let mut drive = |bp: &mut BigPicture,
                             (viewport, body, scale): (Rect, Rect, f32),
                             opening: bool,
                             events: Vec<Event>,
                             mut presses: Vec<(Press, bool)>| {
                time += 0.21;
                let mut hit = None;
                let mut admitted = false;
                let mut consumed = false;
                let mut footer = false;
                let mut result = Ok(false);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        focused: true,
                        time: Some(time),
                        screen_rect: Some(viewport),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        if opening {
                            admitted = if theme {
                                try_open_osk_theme_row(bp, &ctx, THEME_ROW_KEY, true, true)
                            } else {
                                try_open_osk_position_row(bp, &ctx, ROW_KEY, true, true)
                            };
                        }
                        let frame = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                        consumed = frame.blocks_background && presses.is_empty();
                        bp.focus.pause_frame();
                        result = draw_settings_dropdown_host(
                            bp, ui, settings_picker_body(viewport, body), scale, &frame,
                            |_| footer = true,
                            |next| writes.borrow_mut().push(next.clone()),
                            |_, next| {
                                writes.borrow_mut().push(next.clone());
                                Ok(())
                            },
                        );
                        hit = ctx.viewport(|v| v.this_pass.widgets.get(target).map(|r| r.interact_rect));
                    },
                );
                textures.finish(&mut out);
                assert_eq!(result.expect("in-memory writer"), footer);
                assert!(consumed, "an open picker, including its closing frame, owns the input");
                if opening {
                    assert!(admitted);
                }
                let label_inside_hit = hit.is_some_and(|hit| {
                    out.shapes.iter().any(|clipped| {
                        fn contains_label(shape: &egui::Shape, label: &str, visible: Rect) -> bool {
                            match shape {
                                egui::Shape::Text(text) if text.galley.text() == label => {
                                    visible.contains(text.pos + text.galley.size() * 0.5)
                                }
                                egui::Shape::Vec(shapes) => shapes
                                    .iter()
                                    .any(|shape| contains_label(shape, label, visible)),
                                _ => false,
                            }
                        }
                        contains_label(&clipped.shape, target_label, clipped.clip_rect.intersect(hit))
                    })
                });
                (hit, label_inside_hit)
            };
            let wide = (full, old_body, 1.0);
            let narrow = (smaller, new_body, 1.42);
            let logical = |bp: &BigPicture| {
                if theme { bp.settings.osk_theme_dropdown.focus.current }
                else { bp.settings.osk_position_dropdown.focus.current }
            };
            let a = (Press::A, false);
            drive(&mut bp, wide, true, vec![], vec![]);
            drive(&mut bp, wide, false, vec![], vec![]);
            for _ in 0..last {
                drive(&mut bp, wide, false, vec![], vec![(Press::Move(Dir::Down), false)]);
            }
            let (old_hit, _) = drive(&mut bp, wide, false, vec![], vec![]);
            assert_eq!(logical(&bp), Some(target));
            let old_hit = old_hit.expect("painted last option");
            assert!(old_body.contains_rect(old_hit));
            let pos = if scrim { pos2(8.0, 8.0) } else { old_hit.center() };
            let touch = |pressed| vec![
                Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary,
                    pressed, modifiers: Modifiers::NONE },
            ];
            drive(&mut bp, wide, false, touch(true), vec![]);
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
            // Change all three together and end the old contact in the same
            // batch as A. Neither an option nor a retired scrim may close it.
            drive(&mut bp, narrow, false, touch(false), vec![a]);
            assert!(settings_dropdown_open(&bp));
            assert!(writes.borrow().is_empty());
            assert_eq!(bp.settings.osk_prefs, before);
            let (new_hit, label) = drive(&mut bp, narrow, false, vec![], vec![]);
            let new_hit = new_hit.expect("logical option revealed in the new body");
            assert_eq!(logical(&bp), Some(target));
            assert_ne!(new_hit, old_hit);
            assert!(new_body.contains_rect(new_hit) && new_hit.is_positive());
            assert!(label, "revealed option's actual label is within its live hit rectangle");
            assert!(ctx.interactive_rects_last_pass().contains(&new_hit));

            // The same real host consumes B/Escape before a simultaneous A.
            let key = Event::Key {
                key: Key::Escape, physical_key: None, pressed: true,
                repeat: false, modifiers: Modifiers::NONE,
            };
            if escape {
                drive(&mut bp, narrow, false, vec![key], vec![a]);
            } else {
                drive(&mut bp, narrow, false, vec![], vec![a, (Press::B, false)]);
            }
            assert!(writes.borrow().is_empty());
            assert!(!settings_dropdown_open(&bp));
            assert_eq!(bp.page(), Page::Settings);
            assert_eq!(bp.focus.current, Some(root));

            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 100);
            drive(&mut bp, wide, true, vec![], vec![]);
            drive(&mut bp, wide, false, vec![], vec![]);
            for _ in 0..last {
                drive(&mut bp, wide, false, vec![], vec![(Press::Move(Dir::Down), false)]);
            }
            assert_eq!(logical(&bp), Some(target));
            drive(&mut bp, wide, false, vec![], vec![a]);
            let after = bp.settings.osk_prefs.clone();
            assert_eq!(*writes.borrow(), [after.clone()], "fresh confirmation saves once");
            if theme {
                assert_eq!(after.theme, OskThemePreset::ALL[last]);
                assert_eq!(after.position, before.position);
            } else {
                assert_eq!(after.position, OskPositionMode::ALL[last]);
                assert_eq!(after.theme, before.theme);
            }
            assert!(!settings_dropdown_open(&bp));
            assert_eq!(bp.focus.current, Some(root));
            assert_eq!(bp.scroller("rows").pos, 27.0);
            assert_eq!(bp.scroller("rows").target, 53.0);
        }
    }


    #[test]
    fn m54d_localized_bottom_touch_scroll_resize_back_and_fresh_choice() {
        use super::super::dropdowns::{
            consume_osk_position_back, resolve_osk_position_dropdown, settings_picker_body,
            try_open_osk_position_row, SettingsDropdownFrame,
        };
        use egui::{TouchDeviceId, TouchId, TouchPhase, pos2};
        use OskPositionMode::{AutoAvoidFocus, DockTop};

        crate::builtin::with_language(i18n::Lang::French, || {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
            let mut textures = FrameTextures::default();
            let mut bp = boxed_bigpicture();
            bp.open_settings_at(KEYBOARD, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.settings.osk_prefs_loaded = true;
            bp.settings.osk_prefs.position = AutoAvoidFocus;
            bp.scroller("rows").pos = 27.0;
            bp.scroller("rows").target = 53.0;
            let before = bp.settings.osk_prefs.clone();

            let wide = Rect::from_min_size(Pos2::ZERO, vec2(920.0, 640.0));
            let narrow = Rect::from_min_size(Pos2::ZERO, vec2(284.0, 380.0));
            let width_change = Rect::from_min_size(Pos2::ZERO, vec2(354.0, 352.0));
            let body = |r: Rect| r.shrink2(vec2(14.0, 34.0));
            let opt = |mode| Id::unique(("sp-dropdown-opt", title(), index(mode)));
            let fr_auto = AutoAvoidFocus.display_name(i18n::Lang::French);
            assert_ne!(fr_auto, AutoAvoidFocus.display_name_en());

            fn text_witness(
                shapes: &[egui::epaint::ClippedShape], label: &str,
            ) -> Option<(usize, Rect, Pos2)> {
                fn find(shape: &egui::Shape, label: &str, clip: Rect) -> Option<(usize, Rect, Pos2)> {
                    match shape {
                        egui::Shape::Text(t) if t.galley.text() == label => {
                            Some((t.galley.rows.len(), clip, t.pos + t.galley.size() * 0.5))
                        }
                        egui::Shape::Vec(items) => items.iter().find_map(|s| find(s, label, clip)),
                        _ => None,
                    }
                }
                shapes.iter().find_map(|s| find(&s.shape, label, s.clip_rect))
            }
            let mut time = 1.0;
            let drive = |textures: &mut FrameTextures, bp: &mut BigPicture,
                         time: &mut f64, writes: &mut Vec<OskPreferences>, bounds: Rect,
                         opening: bool, back: bool, events: Vec<Event>| {
                *time += 0.21;
                let surface = settings_picker_body(bounds, body(bounds));
                let mut card = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(bounds), time: Some(*time), focused: true, events,
                    ..Default::default()
                }, |ui| {
                    if opening {
                        assert!(try_open_osk_position_row(bp, &ctx, ROW_KEY, true, true));
                    }
                    if back {
                        // This is the actual host B branch, before leaf drawing.
                        assert!(consume_osk_position_back(bp));
                        assert!(bp.settings.osk_position_dropdown.closed_this_frame(&ctx));
                        assert!(!try_open_osk_position_row(bp, &ctx, ROW_KEY, true, true));
                    }
                    resolve_osk_position_dropdown(bp, ui, surface, 1.42,
                        &SettingsDropdownFrame::default(), |next| writes.push(next.clone()));
                    // The paint receipt belongs to this exact frame/pass, not the
                    // next frame after run_ui returns. Observe the actual dropdown,
                    // not a preview or an inference from its expected geometry.
                    card = crate::shell::painted_keyboard_notice_regions(&ctx)[3];
                });
                textures.finish(&mut out);
                assert_eq!(crate::shell::painted_keyboard_notice_regions(&ctx), [None; 4],
                    "a completed frame cannot lend its paint receipt to the next one");
                if let Some(card) = card {
                    assert!(surface.contains_rect(card), "painted card crosses safe body");
                }
                let label = DockTop.display_name(i18n::Lang::French);
                (card, text_witness(&out.shapes, fr_auto), text_witness(&out.shapes, label),
                 text_witness(&out.shapes, ui::icons::CHECK))
            };

            let touch = |pos, id, phase| {
                let mut events = vec![Event::Touch {
                    device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
                }, Event::PointerMoved(pos)];
                if phase != TouchPhase::Move {
                    events.push(Event::PointerButton {
                        pos, button: PointerButton::Primary, pressed: phase == TouchPhase::Start,
                        modifiers: Modifiers::NONE,
                    });
                }
                events
            };
            let mut writes = vec![];
            let mut step = |bp: &mut BigPicture, writes: &mut Vec<OskPreferences>, bounds, open, back, events| {
                drive(&mut textures, bp, &mut time, writes, bounds, open, back, events)
            };
            let root = root_focus_id();

            let (opening_card, _, _, _) = step(&mut bp, &mut writes, wide, true, false, vec![]);
            assert!(opening_card.is_none(), "opening gesture is not a painted dropdown");
            let (card, _, top, _) = step(&mut bp, &mut writes, wide, false, false, vec![]);
            assert!(card.is_some());
            let (_, clip, old_top) = top.expect("bottom option at original resolution");
            assert!(clip.contains(old_top));
            step(&mut bp, &mut writes, wide, false, false, touch(old_top, 1, TouchPhase::Start));
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
            let (card, _, _, _) = step(
                &mut bp, &mut writes, narrow, false, true, touch(old_top, 1, TouchPhase::End),
            );
            assert!(card.is_none(), "B closes before prior-resolution release");
            assert!(writes.is_empty());
            assert_eq!(bp.settings.osk_prefs, before);
            assert_eq!(bp.focus.current, Some(root));

            step(&mut bp, &mut writes, narrow, true, false, vec![]);
            let (_, long, _, _) = step(&mut bp, &mut writes, narrow, false, false, vec![]);
            let (rows, auto_clip, auto_mid) = long.expect("French auto label");
            assert!(rows >= 2, "long translation must occupy multiple rows at 150%");
            assert!(auto_clip.contains(auto_mid));
            let bottom_before = ctx.read_response(opt(DockTop))
                .filter(|r| r.interact_rect.is_positive()).map(|r| r.interact_rect);
            let drag_start = auto_clip.center();
            let drag_end = pos2(drag_start.x, auto_clip.top() - 130.0);
            step(&mut bp, &mut writes, narrow, false, false, touch(drag_start, 2, TouchPhase::Start));
            step(&mut bp, &mut writes, narrow, false, false, touch(drag_end, 2, TouchPhase::Move));
            step(&mut bp, &mut writes, narrow, false, false, touch(drag_end, 2, TouchPhase::End));
            assert!(writes.is_empty() && bp.settings.osk_position_dropdown.is_open());
            let (_, _, top, _) = step(&mut bp, &mut writes, narrow, false, false, vec![]);
            let (_, top_clip, top_mid) = top.expect("drag reached bottom option");
            let hit = ctx.read_response(opt(DockTop)).expect("live bottom row").interact_rect;
            assert_ne!(Some(hit), bottom_before, "touch drag must actually move the bottom hit");
            assert!(body(narrow).contains_rect(hit) && hit.contains(top_mid) && top_clip.contains(top_mid));


            // The first drag deliberately stops a few pixels short. A painted
            // label center is not sufficient authority to select a clipped row.
            step(&mut bp, &mut writes, narrow, false, false, touch(top_mid, 3, TouchPhase::Start));
            step(&mut bp, &mut writes, narrow, false, false, touch(top_mid, 3, TouchPhase::End));
            assert!(writes.is_empty() && bp.settings.osk_position_dropdown.is_open());
            let end = pos2(top_mid.x, 8.0);
            step(&mut bp, &mut writes, narrow, false, false, touch(top_mid, 4, TouchPhase::Start));
            step(&mut bp, &mut writes, narrow, false, false, touch(end, 4, TouchPhase::Move));
            step(&mut bp, &mut writes, narrow, false, false, touch(end, 4, TouchPhase::End));
            let (_, _, top, _) = step(&mut bp, &mut writes, narrow, false, false, vec![]);
            let (_, full_clip, top_mid) = top.expect("complete bottom label after scrolling to the end");
            assert!(full_clip.height() > top_clip.height() && full_clip.contains(top_mid));
            step(&mut bp, &mut writes, narrow, false, false, touch(top_mid, 5, TouchPhase::Start));
            assert!(writes.is_empty());
            step(&mut bp, &mut writes, narrow, false, false, touch(top_mid, 5, TouchPhase::End));
            assert_eq!(writes.len(), 1);
            assert_eq!(bp.settings.osk_prefs.position, DockTop);
            assert_eq!(bp.settings.osk_prefs.overlay_position, Some(AutoAvoidFocus));
            assert_eq!(bp.focus.current, Some(root));

            step(&mut bp, &mut writes, width_change, true, false, vec![]);
            let (_, _, top, check) = step(&mut bp, &mut writes, width_change, false, false, vec![]);
            let (_, top_clip, _) = top.expect("reopened bottom choice follows real committed preference");
            let (_, check_clip, check_at) = check.expect("selected checkmark");
            assert_eq!(check_clip, top_clip, "checkmark belongs to the committed row");
            assert!(check_clip.contains(check_at));
            step(&mut bp, &mut writes, width_change, false, false, touch(check_at, 6, TouchPhase::Start));
            step(&mut bp, &mut writes, width_change, false, false, touch(check_at, 6, TouchPhase::End));
            assert!(!bp.settings.osk_position_dropdown.is_open());
            assert_eq!(writes.len(), 1, "tapping the already selected row does not write again");
            assert_eq!(bp.settings.osk_prefs.position, DockTop);
            assert_eq!(bp.focus.current, Some(root));
            assert_eq!(bp.page(), Page::Settings);
            assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (27.0, 53.0));

            step(&mut bp, &mut writes, narrow, true, false, vec![]);
            let (_, _, top, _) = step(&mut bp, &mut writes, narrow, false, false, vec![]);
            let (_, _, mid) = top.expect("reopens with the committed bottom choice visible");
            step(&mut bp, &mut writes, narrow, false, false, vec![
                Event::PointerMoved(mid),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 500.0),
                    phase: TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE,
                },
            ]);
            let (_, long, _, _) = step(&mut bp, &mut writes, narrow, false, false, vec![]);
            let (rows, clip, mid) = long.expect("long French option revealed by an actual wheel event");
            assert!(rows >= 2 && clip.contains(mid));
            step(&mut bp, &mut writes, narrow, false, false, touch(mid, 7, TouchPhase::Start));
            assert_eq!(writes.len(), 1);
            step(&mut bp, &mut writes, narrow, false, false, touch(mid, 7, TouchPhase::End));
            assert_eq!(writes.len(), 2, "only the fresh tap commits the long French option");
            assert_eq!(bp.settings.osk_prefs.position, AutoAvoidFocus);
            assert_eq!(bp.settings.osk_prefs.overlay_position, Some(AutoAvoidFocus));
            assert_eq!(bp.focus.current, Some(root));
            assert!(!bp.settings.osk_position_dropdown.is_open());
        });
    }


    #[test]
    fn m56n_position_selector_scope_retires_held_release_but_keeps_fresh_touch_and_pad() {
        use super::super::dropdowns::{W21BodyActivation, W21BodyInput};
        use super::super::super::focus::Hit;

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(340.0, 180.0));
        let row = Rect::from_min_size(Pos2::new(16.0, 96.0), vec2(300.0, 56.0));
        let face = Rect::from_min_size(Pos2::new(168.0, 104.0), vec2(132.0, 40.0));
        let pos = face.center();
        let clip = screen.shrink(2.0);
        let root = KeyboardPrefsVisit { page: 7, entered_at: 23, viewport: egui::ViewportId::ROOT };
        let visit = PositionPrefsVisit { root, wake: 11 };
        let id = root_focus_id();
        let original = "Automatique (éviter le champ actif)";
        let other = "Ancrer le clavier en haut de l'écran";
        let button = |pressed, finger| vec![Event::Touch { device_id: egui::TouchDeviceId(12), id: egui::TouchId(finger), phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End }, pos, force: None }, Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        }];

        // Hold the real outer control in one presentation and release against
        // its replacement. Its logical ID never changes, even when the
        // presentation changes. Then exercise a fresh contact and pad A.
        for case in 0..9 {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut observed = Vec::new();
            for (phase, events) in [
                vec![Event::PointerMoved(pos)], button(true, 21), button(false, 21),
                vec![], button(true, 22), button(false, 22), vec![], vec![],
            ].into_iter().enumerate() {
                let changed = phase >= 2;
                let mut scoped = visit;
                let mut selector = face;
                let mut aperture = clip;
                let mut label = original;
                let mut density = 1.0;
                if changed {
                    match case {
                        1 => scoped.wake += 1,
                        2 => scoped.root.page += 1,
                        3 => scoped.root.entered_at += 1,
                        4 => scoped.root.viewport = egui::ViewportId::from_hash_of("replacement"),
                        5 => selector = face.translate(vec2(0.0, 1.0)),
                        6 => aperture = clip.shrink(1.0),
                        7 => label = other,
                        8 => density = 1.42,
                        _ => {}
                    }
                }
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(density);
                let mut result = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let scope = scoped.pointer_id(id, ui.ctx(), selector, aperture, label);
                    let response = ui.interact(row, id, egui::Sense::click());
                    let activated = response.clicked_by(PointerButton::Primary) || phase == 7;
                    let hit = Hit { focused: true, activated, glow: 0.0, response: Some(response) };
                    let body = W21BodyInput {
                        native: true, active: true, scrolling: false, direction: None,
                        clip: aperture, reveal: std::cell::Cell::new(None),
                    };
                    result = Some(body.activate_scoped(ui, id, &hit, row, Some(selector),
                        aperture, Some(scope)));
                });
                textures.finish(&mut out);
                observed.push(result.unwrap());
            }
            use W21BodyActivation::{Confirm, None as NoAction, Pointer};
            assert_eq!(observed, [NoAction, NoAction,
                if case == 0 { Pointer } else { NoAction },
                NoAction, NoAction, Pointer, NoAction, Confirm], "scope case {case}");
        }
    }

    #[test]
    fn m56s_localized_card_receipt_is_current_at_open_resize_and_back() {
        use super::super::dropdowns::{
            consume_osk_position_back, resolve_osk_position_dropdown, settings_picker_body,
            try_open_osk_position_row, SettingsDropdownFrame,
        };
        use egui::{TouchDeviceId, TouchId, TouchPhase};
        use OskPositionMode::{AutoAvoidFocus, DockTop};

        for lang in i18n::Lang::ALL {
            with_position_wake_epoch(7, || crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
                let mut textures = FrameTextures::default();
                let mut bp = boxed_bigpicture();
                bp.open_settings_at(KEYBOARD, 0.0);
                apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                bp.sync_skin_with_ctx(&ctx);
                bp.settings.osk_prefs_loaded = true;
                bp.settings.osk_prefs.position = AutoAvoidFocus;
                let before = bp.settings.osk_prefs.clone();
                let wide = Rect::from_min_size(Pos2::ZERO, vec2(920.0, 640.0));
                let resized = Rect::from_min_size(Pos2::ZERO, vec2(780.0, 560.0));
                let mut time = 0.5;
                let mut writes = Vec::new();
                let root = root_focus_id();
                let target = Id::unique(("sp-dropdown-opt", title(), index(DockTop)));
                let touch = |pos: Pos2, id, phase| vec![
                    Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None },
                    Event::PointerMoved(pos),
                    Event::PointerButton { pos, button: PointerButton::Primary,
                        pressed: phase == TouchPhase::Start, modifiers: Modifiers::NONE },
                ];
                fn painted_label(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Pos2> {
                    fn find(shape: &egui::Shape, clip: Rect, label: &str) -> Option<Pos2> {
                        match shape {
                            egui::Shape::Text(t) if t.galley.text() == label => {
                                let pos = t.pos + t.galley.size() * 0.5;
                                clip.contains(pos).then_some(pos)
                            }
                            egui::Shape::Vec(items) => items.iter().find_map(|s| find(s, clip, label)),
                            _ => None,
                        }
                    }
                    shapes.iter().find_map(|s| find(&s.shape, s.clip_rect, label))
                }
                let mut frame = |bp: &mut BigPicture, writes: &mut Vec<OskPreferences>,
                    bounds: Rect, open, back, events| {
                    time += 1.0 / 60.0;
                    let surface = settings_picker_body(bounds, bounds.shrink2(vec2(14.0, 34.0)));
                    let mut card = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(bounds), time: Some(time), focused: true, events,
                        ..Default::default()
                    }, |ui| {
                        assert_eq!(crate::shell::painted_keyboard_notice_regions(&ctx), [None; 4]);
                        if open { assert!(try_open_osk_position_row(bp, &ctx, ROW_KEY, true, true)); }
                        if back { assert!(consume_osk_position_back(bp)); }
                        resolve_osk_position_dropdown(bp, ui, surface, 1.42,
                            &SettingsDropdownFrame::default(), |next| writes.push(next.clone()));
                        card = crate::shell::painted_keyboard_notice_regions(&ctx)[3];
                        if let Some(r) = card { assert!(surface.contains_rect(r), "{lang:?}"); }
                    });
                    textures.finish(&mut out);
                    assert_eq!(crate::shell::painted_keyboard_notice_regions(&ctx), [None; 4]);
                    let hit = ctx.read_response(target).map(|r| r.interact_rect);
                    let pos = painted_label(&out.shapes, DockTop.display_name(lang));
                    (card, hit, pos)
                };
                assert!(frame(&mut bp, &mut writes, wide, true, false, vec![]).0.is_none());
                let (card, hit, pos) = frame(&mut bp, &mut writes, wide, false, false, vec![]);
                let (card, hit, pos) = (card.expect("first real paint"), hit.expect("first hit"),
                    pos.expect("actual translated Dock Top ink"));
                assert!(card.contains_rect(hit) && hit.contains(pos), "{lang:?}");
                assert_eq!(frame(&mut bp, &mut writes, wide, false, false, vec![]),
                    (Some(card), Some(hit), Some(pos)), "{lang:?}: stable paint and hit");
                frame(&mut bp, &mut writes, wide, false, false, touch(pos, 1, TouchPhase::Start));
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
                assert!(frame(&mut bp, &mut writes, resized, false, true,
                    touch(pos, 1, TouchPhase::End)).0.is_none());
                assert!(writes.is_empty());
                assert_eq!(bp.settings.osk_prefs, before);
                assert_eq!(bp.focus.current, Some(root));
                assert!(frame(&mut bp, &mut writes, resized, true, false, vec![]).0.is_none());
                let (new_card, hit, pos) = frame(&mut bp, &mut writes, resized, false, false, vec![]);
                let new_card = new_card.expect("real resized paint");
                let (hit, pos) = (hit.expect("fresh resized hit"), pos.expect("fresh translated ink"));
                assert_ne!(card, new_card, "{lang:?}");
                assert!(new_card.contains_rect(hit) && hit.contains(pos), "{lang:?}");
                frame(&mut bp, &mut writes, resized, false, false, touch(pos, 2, TouchPhase::Start));
                assert!(writes.is_empty());
                assert!(frame(&mut bp, &mut writes, resized, false, false,
                    touch(pos, 2, TouchPhase::End)).0.is_none());
                assert_eq!(writes.len(), 1);
                assert_eq!(bp.settings.osk_prefs.position, DockTop);
                assert_eq!(bp.settings.osk_prefs.overlay_position, Some(AutoAvoidFocus));
                assert_eq!(bp.focus.current, Some(root));
                assert!(!bp.settings.osk_position_dropdown.is_open());
            }));
        }
    }

}
