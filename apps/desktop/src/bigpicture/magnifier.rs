//! Launcher-only lens. The in-game Odin layer is a different compositor:
//! it cannot see the launcher's final overlays or safely sample a game.
use super::{BigPicture, Page, SteamApp, Tab, focus::Focus, handoff, input, settings};
use egui::{Color32, Context, Pos2, Rect, Shape, ViewportId, emath::TSTransform, epaint::ClippedShape, pos2, vec2};

/// A page change, opening/closing an editor or a new account cancels the
/// entire offer. Never carry a frame, texture or input event into the next pass.
pub(super) fn public_page(bp: &BigPicture, app: &SteamApp, ctx: &Context) -> Option<(u64, usize, bool)> {
    if !bp.active || bp.in_game() || app.exiting || app.demo || app.overlay.is_visible()
        || app.recording_private_surface() || app.launch_popup.is_some()
        || ctx.viewport_id() != ViewportId::ROOT || !handoff::focused(ctx)
        || ctx.text_edit_focused() || bp.reader_sensitive_cover(ctx)
        || bp.quick_access.is_some() || bp.embedded.is_some() || bp.video_on
        || bp.detail_status.is_some() || bp.launcher_achievement_edit.is_some()
        || bp.search_osk_open || settings::quick_chat_host::private_surface(bp, ctx)
        || input::menu_chords::modal_fenced(ctx)
    {
        return None;
    }
    let section = match bp.page() {
        Page::Tab(Tab::Home) if bp.steam_home_tab != super::steam_ui::home::HomeTab::Friends => usize::MAX,
        Page::Tab(Tab::Library) if !bp.library_search_open => usize::MAX,
        Page::Tab(Tab::Downloads) | Page::Game(_) => usize::MAX,
        Page::Settings => [
            settings::ACCESSIBILITY, settings::DISPLAY, settings::POWER,
            settings::AUDIO, settings::INTERFACE, settings::GAME_RECORDING,
        ].into_iter().find(|&section| bp.settings.is_section(section))?,
        _ => return None,
    };
    Some((app.state.launch_epoch, section, bp.menu.is_some()))
}

#[derive(Clone, Copy)]
struct Lens {
    screen: Rect,
    target: Rect,
    transform: TSTransform,
}

impl Lens {
    fn new(screen: Rect, anchor: Pos2, zoom: f32) -> Option<Self> {
        if !screen.is_finite() || !screen.is_positive() || !screen.contains(anchor)
            || !anchor.is_finite() || !(1.5..=3.0).contains(&zoom)
        {
            return None;
        }
        // Place the preview in the opposite half, leaving the actual focus
        // and pointer unobstructed. Near edges pan the source into the screen.
        let size = vec2(screen.width() * 0.46, screen.height() * 0.32);
        let margin = screen.height() * 0.04;
        let y = if anchor.y < screen.center().y {
            screen.bottom() - margin - size.y * 0.5
        } else {
            screen.top() + margin + size.y * 0.5
        };
        let center = pos2(screen.center().x, y);
        let target = Rect::from_center_size(center, size);
        let source = screen.shrink2(size / (2.0 * zoom)).clamp(anchor);
        let transform = TSTransform::new(center.to_vec2() - source.to_vec2() * zoom, zoom);
        Some(Self { screen, target, transform })
    }

    fn append(self, shapes: &mut Vec<ClippedShape>, ppp: f32) {
        fn replayable(shape: &Shape) -> bool {
            match shape {
                Shape::Callback(_) => false,
                Shape::Vec(children) => children.iter().all(replayable),
                _ => true,
            }
        }
        if !ppp.is_finite() || ppp <= 0.0 || shapes.is_empty()
            || shapes.iter().any(|s| {
                let transform = s.transform_after_tessellation;
                s.clip_rect.any_nan() || !transform.is_valid() || !transform.translation.is_finite()
                    || !replayable(&s.shape)
            })
        {
            return;
        }
        // Scissor at the original physical pixel boundaries, then apply
        // the same transform to the scissor and the already snapped geometry.
        // Never select a foreground item in isolation: keep all occluders.
        let original = shapes.len();
        let edge = (self.screen.height() * 0.003).max(1.0 / ppp);
        for (pad, color) in [(2.0 * edge, Color32::BLACK), (edge, Color32::WHITE), (0.0, Color32::BLACK)] {
            shapes.push(ClippedShape::new(self.screen, Shape::rect_filled(self.target.expand(pad), 0.0, color)));
        }
        for i in 0..original {
            let item = &shapes[i];
            let clip = item.clip_rect.intersect(self.screen);
            if !clip.is_positive() { continue; }
            let snap = |v: Pos2| pos2((v.x * ppp).round() / ppp, (v.y * ppp).round() / ppp);
            let snapped = Rect::from_min_max(snap(clip.min), snap(clip.max));
            let clip_rect = (self.transform * snapped).intersect(self.target);
            if !clip_rect.is_positive() { continue; }
            shapes.push(ClippedShape {
                clip_rect,
                shape: item.shape.clone(),
                transform_after_tessellation: self.transform * item.transform_after_tessellation,
            });
        }
    }
}

#[derive(Default)]
struct LauncherLens {
    pending: Option<Lens>,
    using_pointer: bool,
}

impl egui::plugin::Plugin for LauncherLens {
    fn debug_name(&self) -> &'static str { "launcher-magnifier" }

    fn input_hook(&mut self, _: &Context, _: &mut egui::RawInput) {
        self.pending = None;
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        let Some(lens) = self.pending.take() else { return };
        if ctx.viewport_id() != ViewportId::ROOT || output.platform_output.ime.is_some()
            || output.platform_output.mutable_text_under_cursor || ctx.text_edit_focused()
            || !handoff::focused(ctx)
        {
            return;
        }
        lens.append(&mut output.shapes, output.pixels_per_point);
    }
}

pub(super) fn present(ctx: &Context, screen: Rect, focus: &Focus, zoom: f32) {
    let focused = focus.reader_visible_focus(ctx).and_then(|_| focus.focused())
        .map(|(rect, _)| rect.center()).filter(|&pos| screen.contains(pos));
    let (pointer, motion) = ctx.input(|i| (i.pointer.hover_pos(),
        i.pointer.primary_down() || i.pointer.delta() != egui::Vec2::ZERO));
    let pointer = pointer.filter(|&pos| screen.contains(pos));
    let plugin = ctx.plugin_or_default::<LauncherLens>();
    let mut plugin = plugin.lock();
    // A stationary pointer must not take the lens back after a pad move.
    // Remember only the modality, never coordinates from another pass.
    if focus.last_dir.is_some() || pointer.is_none() {
        plugin.using_pointer = false;
    } else if motion || focus.by_pointer {
        plugin.using_pointer = true;
    }
    let anchor = if plugin.using_pointer { pointer.or(focused) } else { focused.or(pointer) };
    plugin.pending = anchor.and_then(|pos| Lens::new(screen, pos, zoom));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0))
    }

    #[test]
    fn w52_lens_pans_at_edges_without_covering_the_original_target() {
        let screen = viewport();
        for zoom in [1.5, 2.0, 3.0] {
            for point in [screen.min, screen.max, screen.center(), pos2(1.0, 499.0)] {
                let lens = Lens::new(screen, point, zoom).unwrap();
                assert!(!lens.target.contains(point));
                assert!(screen.contains_rect(lens.target));
                assert!(lens.target.expand(0.01).contains(lens.transform * point));
                assert!(screen.expand(0.01).contains_rect(lens.transform.inverse() * lens.target));
            }
        }
        assert!(Lens::new(screen, screen.center(), f32::NAN).is_none());
        assert!(Lens::new(screen, pos2(-1.0, 10.0), 2.0).is_none());
    }

    #[test]
    fn w52_lens_composes_existing_transforms_clips_and_late_overlays_without_mutating_source() {
        let screen = viewport();
        let lens = Lens::new(screen, screen.center(), 2.0).unwrap();
        let clip = Rect::from_min_max(pos2(390.1, 241.1), pos2(410.1, 259.1));
        let existing = TSTransform::new(vec2(17.0, 9.0), 1.25);
        let mut base = ClippedShape::new(clip, Shape::rect_filled(screen, 0.0, Color32::RED));
        base.transform_after_tessellation = existing;
        let cover = ClippedShape::new(screen, Shape::rect_filled(screen, 0.0, Color32::BLACK));
        let mut shapes = vec![base.clone(), cover.clone()];
        lens.append(&mut shapes, 2.0);
        assert_eq!(shapes.len(), 7);
        assert_eq!(shapes[0].clip_rect, clip);
        assert_eq!(shapes[0].transform_after_tessellation, existing);
        assert_eq!(shapes[5].transform_after_tessellation, lens.transform * existing);
        let snapped = Rect::from_min_max(pos2(390.0, 241.0), pos2(410.0, 259.0));
        assert_eq!(shapes[5].clip_rect, lens.transform * snapped);
        assert_eq!(shapes[6].clip_rect, lens.target);
        assert!(matches!(&shapes[6].shape, Shape::Rect(r) if r.fill == Color32::BLACK));
        let callback = Shape::Callback(egui::PaintCallback {
            rect: screen, callback: std::sync::Arc::new(()),
        });
        let mut opaque = vec![base, ClippedShape::new(screen, Shape::Vec(vec![callback])), cover];
        lens.append(&mut opaque, 1.0);
        assert_eq!(opaque.len(), 3);
    }

    #[test]
    fn w52_lens_private_output_retires_the_offer_and_cannot_replay_it_next_pass() {
        use egui::plugin::Plugin;
        let screen = viewport();
        let ctx = Context::default();
        let mut plugin = LauncherLens {
            pending: Lens::new(screen, screen.center(), 1.5),
            ..Default::default()
        };
        let mut out = egui::FullOutput::default();
        out.pixels_per_point = 1.0;
        out.shapes.push(ClippedShape::new(screen, Shape::rect_filled(screen, 0.0, Color32::BLACK)));
        out.platform_output.mutable_text_under_cursor = true;
        plugin.output_hook(&ctx, &mut out);
        assert!(plugin.pending.is_none());
        out.platform_output.mutable_text_under_cursor = false;
        plugin.output_hook(&ctx, &mut out);
        assert_eq!(out.shapes.len(), 1);
    }

    #[test]
    fn w52_lens_pointer_motion_yields_to_directional_focus_without_rewriting_input() {
        use super::super::focus::{Dir, Place};
        let ctx = Context::default();
        let screen = viewport();
        let pointer = pos2(100.0, 110.0);
        let row = Rect::from_center_size(pos2(300.0, 360.0), vec2(80.0, 20.0));
        let mut focus = Focus::default();
        let id = egui::Id::new("fixture-pad");
        for use_pointer in [true, false] {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::PointerMoved(pointer)],
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                focus.begin(ui, None, false);
                focus.current = Some(id);
                focus.by_pointer = use_pointer;
                focus.last_dir = (!use_pointer).then_some(Dir::Down);
                assert!(!focus.item(ui, id, row, screen, Place::Page).activated);
                ui.painter().rect_filled(screen, 0.0, Color32::BLACK);
                present(&ctx, screen, &focus, 1.5);
            });
            // The headless fixture checks shapes without a texture backend.
            out.textures_delta.clear();
            let wanted = if use_pointer { pointer } else { row.center() };
            let lens = Lens::new(screen, wanted, 1.5).unwrap();
            assert!(out.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform));
            assert_eq!(focus.current, Some(id));
        }
    }

    #[test]
    fn w52_launcher_lens_reaches_the_final_pass_once_and_does_not_change_zoom_or_focus() {
        use super::super::focus::Place;
        let ctx = Context::default();
        let screen = viewport();
        let id = egui::Id::new("fixture-lens");
        let row = Rect::from_center_size(screen.center(), vec2(80.0, 20.0));
        let mut focus = Focus::default();
        let run = |focus: &mut Focus, enabled: bool| {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                focus.current = Some(id);
                let hit = focus.item(ui, id, row, screen, Place::Page);
                assert!(hit.focused && !hit.activated);
                ui.painter().rect_filled(row, 0.0, Color32::RED);
                if enabled { present(&ctx, screen, focus, 2.0); }
                ui.painter().rect_filled(row, 0.0, Color32::BLUE);
            });
            // Discard texture updates, but keep the final shapes for tessellation.
            output.textures_delta.clear();
            output
        };
        let zoom = ctx.zoom_factor();
        let output = run(&mut focus, true);
        let lens = Lens::new(screen, screen.center(), 2.0).unwrap();
        assert!(output.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform
            && matches!(&s.shape, Shape::Rect(rect) if rect.fill == Color32::BLUE)));
        let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
        assert!(meshes.iter().any(|p| p.clip_rect == lens.target));
        let plain = run(&mut focus, false);
        assert!(!plain.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform));
        assert_eq!(ctx.zoom_factor(), zoom);
        assert_eq!(focus.current, Some(id));
    }
}
