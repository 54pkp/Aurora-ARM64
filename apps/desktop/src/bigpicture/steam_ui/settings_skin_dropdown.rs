//! Steam Settings Interface Skin chooser. It models one modal only; the
//! Settings root still owns page, row focus, and the existing skin setter.

use egui::{Id, Key, Rect, Ui};
use i18n::t;

use super::super::focus::{Dir, Focus};
use super::super::steam_skin_switch::ActiveSkin;
use super::super::steam_ui::primitives::{self, SpDropdownOutcome};
use super::{APPEARANCE, bi};

pub(super) const ROW_KEY: &str = "appearance-interface-skin";

pub(super) fn root_focus_id() -> Id {
    Id::unique(("bp-set-row", APPEARANCE, ROW_KEY))
}

fn title() -> &'static str {
    bi("Interface Skin", "界面皮肤")
}

fn option_label(skin: ActiveSkin) -> &'static str {
    match skin {
        ActiveSkin::AuroraDefault => t!("Aurora Default"),
        ActiveSkin::SteamGameMode => t!("Steam Game Mode"),
    }
}

fn index(skin: ActiveSkin) -> Option<usize> {
    ActiveSkin::ALL
        .iter()
        .position(|candidate| *candidate == skin)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SkinSelection {
    from: ActiveSkin,
    to: ActiveSkin,
}

impl SkinSelection {
    /// Reuse the root's existing Row::Choice StepAct; the leaf never calls the
    /// preference store. A stale or unchanged choice does not invoke StepAct.
    pub(super) fn delta_for(self, live: ActiveSkin) -> Option<i32> {
        if live != self.from || self.to == live {
            return None;
        }
        Some(index(self.to)? as i32 - index(live)? as i32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Closed,
    Open,
    Cancelled,
    Selected(SkinSelection),
}

#[derive(Clone, Copy)]
struct OpenState {
    selection: ActiveSkin,
    frame: u64,
}

#[derive(Default)]
pub(super) struct SkinDropdown {
    opened: Option<OpenState>,
    opening_context: Option<egui::Context>,
    // Controls behind the overlay must not reopen it on its release frame.
    closed_in_frame: Option<u64>,
    focus: Focus,
}

impl SkinDropdown {
    pub(super) fn is_open(&self) -> bool {
        self.opened.is_some()
    }

    /// The host calls only for the real Interface Skin row on Customization's
    /// Steam root, never for Themes or AuroraDefault. Do not feed the opening
    /// A/click to the picker on that same egui frame.
    pub(super) fn open(&mut self, ctx: &egui::Context, live: ActiveSkin) -> bool {
        let frame = ctx.cumulative_frame_nr();
        if self.is_open()
            || live != ActiveSkin::SteamGameMode
            || self.closed_in_frame == Some(frame)
        {
            return false;
        }
        self.focus = Focus::default();
        self.opening_context = Some(ctx.clone());
        self.opened = Some(OpenState {
            selection: live,
            frame,
        });
        ctx.request_repaint();
        true
    }

    /// Must be offered Back before the ordinary Settings parent route.
    /// A successful cancel consumes it and makes no typed setting selection.
    pub(super) fn cancel(&mut self, ctx: &egui::Context) -> bool {
        if self.opened.take().is_none() {
            return false;
        }
        self.closed_in_frame = Some(ctx.cumulative_frame_nr());
        self.opening_context = None;
        self.focus = Focus::default();
        ctx.request_repaint();
        true
    }

    pub(super) fn cancel_from_host(&mut self) -> bool {
        let Some(ctx) = self.opening_context.take() else { return false };
        self.cancel(&ctx)
    }

    pub(super) fn closed_this_frame(&self, ctx: &egui::Context) -> bool {
        self.closed_in_frame == Some(ctx.cumulative_frame_nr())
    }

    /// Host uses this when a different section/skin takes over out of band.
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Use an isolated focus object; don't register the background rows for
    /// interaction here. A pointer gesture owns its frame, otherwise A owns
    /// it. Back/Escape wins before the shared dropdown can choose any row.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw(
        &mut self,
        ui: &Ui,
        screen: Rect,
        scale: f32,
        live: ActiveSkin,
        dir: Option<Dir>,
        confirm: bool,
    ) -> Outcome {
        let Some(opened) = self.opened else {
            return Outcome::Closed;
        };
        let ctx = ui.ctx();
        if ui.input(|input| input.key_pressed(Key::Escape)) || live != opened.selection {
            self.cancel(ctx);
            return Outcome::Cancelled;
        }
        let screen = screen.intersect(ui.clip_rect());
        let s = primitives::sanitize_scale(scale);
        if !ui.is_enabled() || !primitives::rect_is_finite(screen)
            || screen.width() < 120.0 * s || screen.height() < 135.0 * s
        {
            self.cancel(ctx);
            return Outcome::Cancelled;
        }
        if opened.frame == ctx.cumulative_frame_nr() {
            ctx.request_repaint();
            return Outcome::Open;
        }
        let pointer = ui.input(|i| {
            i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released()
        });
        let dir = dir.filter(|dir| !pointer && matches!(dir, Dir::Up | Dir::Down));
        self.focus
            .begin_drawer(ui, dir, confirm && !pointer, |_| false, false);
        let options = ActiveSkin::ALL.map(option_label);
        let selected = index(opened.selection).unwrap_or(0);
        match primitives::sp_dropdown_overlay(
            ui,
            &mut self.focus,
            screen,
            title(),
            &options,
            selected,
            scale,
        ) {
            SpDropdownOutcome::Open => Outcome::Open,
            SpDropdownOutcome::Cancelled => {
                self.cancel(ctx);
                Outcome::Cancelled
            }
            SpDropdownOutcome::Selected(i) => {
                self.cancel(ctx);
                let Some(to) = ActiveSkin::ALL.get(i).copied().filter(|to| *to != live) else {
                    return Outcome::Cancelled;
                };
                Outcome::Selected(SkinSelection { from: live, to })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, vec2};

    use super::super::super::{BigPicture, Page};
    use super::super::{
        Row, appearance_identity_and_theme_rows, apply_live_skin_with_path, current_active_skin,
        settings_rows_for_skin,
    };
    use super::*;

    fn real_steam_root(ctx: &egui::Context) -> BigPicture {
        let mut bp = BigPicture::default();
        bp.open_settings_at(APPEARANCE, 0.0);
        // This is the existing in-memory sink, not the disk-backed StepAct.
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        assert_eq!(bp.page(), Page::Settings);
        let rows = appearance_identity_and_theme_rows(
            ActiveSkin::SteamGameMode,
            &[(None, t!("Default").to_owned())],
            None,
        );
        let projected = settings_rows_for_skin(&bp, rows, true);
        assert!(matches!(&projected[0], Row::Choice { key, .. } if key == ROW_KEY));
        bp
    }

    fn opening_from_root(ctx: &egui::Context, bp: &mut BigPicture, picker: &mut SkinDropdown) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let row = Rect::from_min_size(Pos2::new(310.0, 100.0), vec2(460.0, 64.0));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.current = Some(root_focus_id());
                bp.focus.begin(ui, None, true);
                if bp
                    .focus
                    .item(
                        ui,
                        root_focus_id(),
                        row,
                        screen,
                        super::super::super::focus::Place::Page,
                    )
                    .activated
                {
                    assert!(picker.open(ctx, current_active_skin(ctx, &mut bp.settings)));
                }
                assert_eq!(
                    picker.draw(ui, screen, 1.0, ActiveSkin::SteamGameMode, None, true),
                    Outcome::Open
                );
            },
        )
        .textures_delta
        .clear();
        assert!(picker.is_open());
    }

    fn frame(
        ctx: &egui::Context,
        picker: &mut SkinDropdown,
        events: Vec<Event>,
        confirm: bool,
    ) -> Outcome {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let mut seen = None;
        ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                seen.get_or_insert_with(|| {
                    picker.draw(ui, screen, 1.0, ActiveSkin::SteamGameMode, None, confirm)
                });
            },
        )
        .textures_delta
        .clear();
        seen.expect("egui drew the real modal")
    }

    #[test]
    fn m5_interface_skin_back_or_escape_cancels_only_the_open_root_layer_in_memory() {
        let ctx = egui::Context::default();
        let mut bp = real_steam_root(&ctx);
        let mut picker = SkinDropdown::default();
        opening_from_root(&ctx, &mut bp, &mut picker);

        bp.scroller("rows").pos = 72.0;
        bp.scroller("rows").target = 72.0;
        // Proposed host interception rule on a real Settings parent. The
        // actual root B dispatch still needs its own integration fixture.
        ctx.run_ui(egui::RawInput::default(), |_| {
            if !picker.cancel(&ctx) {
                bp.back(1.0);
            }
            assert!(!picker.is_open());
            assert!(!picker.open(&ctx, ActiveSkin::SteamGameMode));
        })
        .textures_delta
        .clear();
        assert_eq!(bp.scroller("rows").pos, 72.0);
        assert_eq!(bp.scroller("rows").target, 72.0);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(root_focus_id()));
        assert_eq!(
            current_active_skin(&ctx, &mut bp.settings),
            ActiveSkin::SteamGameMode
        );

        opening_from_root(&ctx, &mut bp, &mut picker);
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(
            frame(&ctx, &mut picker, vec![escape], true),
            Outcome::Cancelled
        );
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(
            current_active_skin(&ctx, &mut bp.settings),
            ActiveSkin::SteamGameMode
        );
        assert!(!picker.is_open());
    }

    #[test]
    fn m5_interface_skin_real_modal_pointer_and_pad_share_one_commit_edge() {
        let ctx = egui::Context::default();
        let mut bp = real_steam_root(&ctx);
        let mut picker = SkinDropdown::default();
        opening_from_root(&ctx, &mut bp, &mut picker);

        assert_eq!(frame(&ctx, &mut picker, vec![], false), Outcome::Open);
        let index = index(ActiveSkin::AuroraDefault).expect("Aurora choice");
        let option = Id::unique(("sp-dropdown-opt", title(), index));
        let pos = ctx
            .read_response(option)
            .expect("real picker option")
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
        assert_eq!(frame(&ctx, &mut picker, pointer(true), true), Outcome::Open);
        let Outcome::Selected(pick) = frame(&ctx, &mut picker, pointer(false), true) else {
            panic!("expected the pointer choice, once");
        };
        assert_eq!(pick.delta_for(ActiveSkin::SteamGameMode), Some(-1));
        assert_eq!(pick.delta_for(ActiveSkin::AuroraDefault), None);
        assert_eq!(frame(&ctx, &mut picker, vec![], true), Outcome::Closed);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(
            current_active_skin(&ctx, &mut bp.settings),
            ActiveSkin::SteamGameMode
        );

        // Prove leaf selection can be applied in-memory without touching files.
        // Production maps this delta to the existing Row::Choice StepAct.
        apply_live_skin_with_path(&ctx, &mut bp.settings, pick.to, None);
        assert_eq!(
            current_active_skin(&ctx, &mut bp.settings),
            ActiveSkin::AuroraDefault
        );
        picker.clear();
        assert!(!picker.open(&ctx, ActiveSkin::AuroraDefault));
    }
}
