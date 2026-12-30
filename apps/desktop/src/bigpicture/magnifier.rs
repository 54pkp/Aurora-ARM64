//! Launcher-only lens. The in-game Odin layer is a different compositor:
//! it cannot see the launcher's final overlays or safely sample a game.
use super::{BigPicture, Page, SteamApp, Tab, focus::Focus, handoff, input, settings};
use egui::{Color32, Context, Pos2, Rect, Shape, ViewportId, emath::TSTransform, epaint::ClippedShape, pos2, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublicRoute {
    Home(super::steam_ui::home::HomeTab),
    Library(super::steam_ui::library::LibraryTab),
    Downloads,
    Game(model::AppId),
    Settings(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PublicPage {
    owner: u64,
    login: u64,
    visit: u64,
    route: PublicRoute,
    menu: bool,
}

/// A page change, opening/closing an editor or a new account cancels the
/// entire offer. Never carry a frame, texture or input event into the next pass.
pub(super) fn public_page(bp: &BigPicture, app: &SteamApp, ctx: &Context) -> Option<PublicPage> {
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
    let route = match bp.page() {
        Page::Tab(Tab::Home) if bp.steam_home_tab != super::steam_ui::home::HomeTab::Friends =>
            PublicRoute::Home(bp.steam_home_tab),
        Page::Tab(Tab::Library) if !bp.library_search_open =>
            PublicRoute::Library(bp.steam_library_tab),
        Page::Tab(Tab::Downloads) => PublicRoute::Downloads,
        Page::Game(id) => PublicRoute::Game(id),
        Page::Settings => PublicRoute::Settings([
            settings::ACCESSIBILITY, settings::DISPLAY, settings::POWER,
            settings::AUDIO, settings::INTERFACE, settings::GAME_RECORDING,
        ].into_iter().find(|&section| bp.settings.is_section(section))?),
        _ => return None,
    };
    Some(PublicPage {owner:app.state.steam_id,login:app.state.launch_epoch,
        visit:bp.page_focus_epoch,route,menu:bp.menu.is_some()})
}

#[derive(Clone, Copy)]
struct Lens {
    screen: Rect,
    placement: Rect,
    target: Rect,
    transform: TSTransform,
}

impl Lens {
    #[cfg(test)]
    fn new(screen: Rect, anchor: Pos2, zoom: f32) -> Option<Self> {
        Self::new_in(screen, screen, anchor, zoom)
    }

    fn new_in(screen: Rect, placement: Rect, anchor: Pos2, zoom: f32) -> Option<Self> {
        if !placement.is_finite() || !placement.is_positive() || !screen.contains_rect(placement)
            || !screen.is_finite() || !screen.is_positive() || !screen.size().is_finite()
            || !screen.contains(anchor) || !anchor.is_finite() || !(1.5..=3.0).contains(&zoom)
        {
            return None;
        }
        // Place the preview in the opposite half, leaving the actual focus
        // and pointer unobstructed. Near edges pan the source into the screen.
        // The full viewport is still the source, including each physical
        // panel edge. The destination must fit between the already reserved
        // same-pass header/footer, including a stacked larger-text footer.
        let margin = screen.height() * 0.04;
        let mut available = placement.shrink2(vec2(margin.min(screen.width() * 0.04), margin));
        let bottom = anchor.y < screen.center().y;
        if bottom {
            available.min.y = available.min.y.max(screen.center().y + margin);
        } else {
            available.max.y = available.max.y.min(screen.center().y - margin);
        }
        if !available.is_finite() || !available.is_positive() { return None; }
        let size = vec2((screen.width() * 0.46).min(available.width()),
            (screen.height() * 0.32).min(available.height()));
        let y = if bottom { available.bottom() - size.y * 0.5 }
            else { available.top() + size.y * 0.5 };
        let center = pos2(available.center().x, y);
        let target = Rect::from_center_size(center, size);
        // Clamp the complete source rectangle, not just the focus point,
        // into the live logical viewport (including its nonzero origin).
        let source_centers = screen.shrink2(size / (2.0 * zoom));
        if !target.is_finite() || !target.is_positive() || !placement.contains_rect(target)
            || !source_centers.is_finite() || !source_centers.is_positive() { return None; }
        let source = source_centers.clamp(anchor);
        let transform = TSTransform::new(center.to_vec2() - source.to_vec2() * zoom, zoom);
        if !transform.is_valid() || !transform.translation.is_finite() { return None; }
        Some(Self { screen, placement, target, transform })
    }

    // Both the callback guard and replay use this very same scissor.
    // None is unknown geometry (fail closed); Some(None) is a proved empty
    // intersection, including original physical-pixel rounding.
    fn replay_clip(self, clip_rect: Rect, ppp: f32) -> Option<Option<Rect>> {
        if clip_rect.any_nan() { return None; }
        let clip = clip_rect.intersect(self.screen);
        if !clip.is_positive() { return Some(None); }
        if !clip.is_finite() { return None; }
        let snap = |v: Pos2| pos2((v.x * ppp).round() / ppp, (v.y * ppp).round() / ppp);
        let snapped = Rect::from_min_max(snap(clip.min), snap(clip.max));
        if !snapped.is_finite() { return None; }
        // Physical snapping may round half a pixel outside the live
        // root viewport after rotation or fractional UI scale.
        let snapped = snapped.intersect(self.screen);
        if !snapped.is_positive() { return Some(None); }
        let mapped = self.transform * snapped;
        if !mapped.is_finite() { return None; }
        let inside = mapped.intersect(self.target);
        Some(inside.is_positive().then_some(inside))
    }

    fn append(self, shapes: &mut Vec<ClippedShape>, ppp: f32) -> bool {
        fn replayable(shape: &Shape, transform: TSTransform, visible: bool) -> bool {
            match shape {
                // Never copy or invoke a backend callback. Its viewport is
                // not a trustworthy bound for arbitrary drawing code; only
                // the shared, known original scissor can exclude the entire
                // clipped shape (including all nested children).
                Shape::Callback(callback) => !visible && callback.rect.is_finite()
                    && callback.rect.size().is_finite() && (transform * callback.rect).is_finite(),
                Shape::Vec(children) => children.iter().all(|child| replayable(child, transform, visible)),
                _ => true,
            }
        }
        if !ppp.is_finite() || ppp <= 0.0 || shapes.is_empty()
            || !(self.screen.min.to_vec2()*ppp).is_finite() || !(self.screen.max.to_vec2()*ppp).is_finite()
        {
            return false;
        }
        // Preflight the whole frame before adding even the lens backdrop.
        // Unknown geometry or any potentially visible callback still denies
        // the entire offer, not just a foreground/occluding child.
        let Some(clips) = shapes.iter().map(|s| {
            let transform = s.transform_after_tessellation;
            if !transform.is_valid() || !transform.translation.is_finite() { return None; }
            let clip = self.replay_clip(s.clip_rect, ppp)?;
            replayable(&s.shape, transform, clip.is_some()).then_some(clip)
        }).collect::<Option<Vec<_>>>() else { return false; };
        // Scissor at the original physical pixel boundaries, then apply
        // the same transform to the scissor and the already snapped geometry.
        // Never select a foreground item in isolation: keep all occluders.
        let inset = (self.target.left()-self.placement.left()).min(self.placement.right()-self.target.right())
            .min(self.target.top()-self.placement.top()).min(self.placement.bottom()-self.target.bottom());
        let edge = (self.screen.height() * 0.003).max(1.0 / ppp).min(inset*0.5);
        if !edge.is_finite() || edge <= 0.0 {return false;}
        for (pad, color) in [(2.0 * edge, Color32::BLACK), (edge, Color32::WHITE), (0.0, Color32::BLACK)] {
            shapes.push(ClippedShape::new(self.screen, Shape::rect_filled(self.target.expand(pad), 0.0, color)));
        }
        for (i, clip_rect) in clips.into_iter().enumerate() {
            let Some(clip_rect) = clip_rect else { continue; };
            let item = &shapes[i];
            shapes.push(ClippedShape {
                clip_rect,
                shape: item.shape.clone(),
                transform_after_tessellation: self.transform * item.transform_after_tessellation,
            });
        }
        true
    }
}

#[derive(Clone, Copy)]
struct Surface {
    page: PublicPage,
    screen: Rect,
    placement: Rect,
    ppp: f32,
    zoom: f32,
    frame: u64,
}

#[derive(Clone, Copy)]
struct Offer {
    lens: Lens,
    frame: u64,
    pass: u64,
    ppp: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PointerActivity {
    Steady,
    Edge,
    Retired,
}

fn pointer_activity(events: &[egui::Event], moved_or_pressed: bool) -> PointerActivity {
    use egui::{Event, TouchPhase};
    // Native touch retirement takes priority over a projected pointer move
    // in the same batch. The position can still be present on touch release.
    if events.iter().any(|event| matches!(event,
        Event::PointerGone | Event::WindowFocused(false)
        | Event::Touch { phase: TouchPhase::End | TouchPhase::Cancel, .. }))
    {
        PointerActivity::Retired
    } else if moved_or_pressed || events.iter().any(|event| matches!(event, Event::PointerMoved(_))) {
        PointerActivity::Edge
    } else {
        PointerActivity::Steady
    }
}

#[derive(Default)]
struct LauncherLens {
    pending: Option<Offer>,
    last_surface: Option<Surface>,
    retired_pointer_frame: Option<u64>,
    using_pointer: bool,
}

impl LauncherLens {
    fn anchor(&mut self, surface: Surface, focused: Option<Pos2>, pointer: Option<Pos2>,
        activity: PointerActivity, directional: bool) -> Option<Pos2>
    {
        if activity == PointerActivity::Retired || self.last_surface.is_some_and(|old|
            old.page != surface.page || old.screen != surface.screen
            || old.placement != surface.placement || old.ppp != surface.ppp || old.zoom != surface.zoom
            || (old.frame != surface.frame && old.frame.checked_add(1) != Some(surface.frame)))
        {
            self.using_pointer = false;
            self.retired_pointer_frame = Some(surface.frame);
        }
        self.last_surface = Some(surface);
        let retired = self.retired_pointer_frame == Some(surface.frame);
        if directional || pointer.is_none() || retired {
            self.using_pointer = false;
        } else if activity == PointerActivity::Edge {
            self.using_pointer = true;
        }
        // Never fall back to an unarmed, cached hover position. The same
        // continuous surface may retain its modality; a fresh direction,
        // contact retirement, geometry or public visit change requires
        // a current focus or a distinct new pointer edge.
        if self.using_pointer { pointer.or(focused) } else { focused }
    }
}

impl egui::plugin::Plugin for LauncherLens {
    fn debug_name(&self) -> &'static str { "launcher-magnifier" }

    fn input_hook(&mut self, _: &Context, input: &mut egui::RawInput) {
        self.pending = None;
        if input.viewport_id != ViewportId::ROOT || !input.focused {
            self.using_pointer = false;
        }
        // Do not change, consume, remap or synthesize any input.
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        let Some(offer) = self.pending.take() else {
            self.using_pointer = false;
            return;
        };
        // egui 0.37 increments completed pass in end_pass before output_hook;
        // the frame counter is incremented after all passes are finished.
        if ctx.viewport_id() != ViewportId::ROOT || offer.frame != ctx.cumulative_frame_nr()
            || offer.pass.checked_add(1) != Some(ctx.cumulative_pass_nr())
            || offer.ppp != output.pixels_per_point || output.platform_output.requested_discard()
            || output.platform_output.ime.is_some() || output.platform_output.mutable_text_under_cursor
            || ctx.text_edit_focused() || !handoff::focused(ctx)
        {
            self.using_pointer = false;
            return;
        }
        if !offer.lens.append(&mut output.shapes, output.pixels_per_point) {
            // An unprovable callback/clip is an obscured frame. Do not
            // resurrect its cached hover when the normal page returns.
            self.using_pointer = false;
            self.retired_pointer_frame = Some(offer.frame);
        }
    }
}

pub(super) fn present(ctx: &Context, screen: Rect, placement: Rect, focus: &Focus, zoom: f32, page: PublicPage) {
    let focused = focus.magnifier_focus_rect(ctx)
        .map(|rect| rect.intersect(screen))
        .filter(|rect| rect.is_positive() && rect.is_finite())
        .map(|rect| rect.center())
        .filter(|&pos| pos.is_finite() && screen.contains(pos));
    // Existing edges only. A held button or old Focus::by_pointer cannot
    // grant the lens a pointer anchor after a different public surface.
    let (pointer, activity) = ctx.input(|i| (i.pointer.hover_pos(),
        pointer_activity(&i.events, i.pointer.primary_pressed() || i.pointer.delta() != egui::Vec2::ZERO)));
    let pointer = pointer.filter(|&pos| pos.is_finite() && screen.contains(pos));
    let surface = Surface {page,screen,placement,ppp:ctx.pixels_per_point(),zoom,frame:ctx.cumulative_frame_nr()};
    let pass=ctx.cumulative_pass_nr();
    let plugin = ctx.plugin_or_default::<LauncherLens>();
    let mut plugin = plugin.lock();
    let anchor=plugin.anchor(surface,focused,pointer,activity,focus.last_dir.is_some());
    plugin.pending = anchor.and_then(|pos| Lens::new_in(screen, placement, pos, zoom))
        .map(|lens|Offer{lens,frame:surface.frame,pass,ppp:surface.ppp});
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0))
    }

    fn fixture_page() -> PublicPage {
        PublicPage{owner:11,login:2,visit:3,route:PublicRoute::Settings(settings::ACCESSIBILITY),menu:false}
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
    fn m28w_lens_target_and_border_stay_inside_same_pass_chrome_at_all_text_scales() {
        for pct in [100, 125, 150] {
            let text = f32::from(super::super::system::accessibility::clamp_ui_text_scale_pct(pct)) / 100.0;
            for (size, ppp) in [(vec2(1353.5,761.5),1.42), (vec2(761.5,1353.5),1.25),
                                (vec2(640.0,360.0),1.5)] {
                let screen = Rect::from_min_size(pos2(23.37,31.63),size);
                let placement = Rect::from_min_max(screen.min+vec2(0.0,40.0*text),
                    screen.max-vec2(0.0,55.0*text));
                for zoom in [1.5, 2.0, 3.0] {
                    for anchor in [screen.min, screen.max, pos2(screen.right(),screen.top()),
                        pos2(screen.left(),screen.bottom()), screen.center()] {
                        let lens = Lens::new_in(screen, placement, anchor, zoom).unwrap();
                        assert!(placement.contains_rect(lens.target));
                        assert!(!lens.target.contains(anchor));
                        assert!(lens.target.expand(0.03).contains(lens.transform*anchor));
                        assert!(screen.expand(0.03).contains_rect(lens.transform.inverse()*lens.target));
                        let base = ClippedShape::new(screen,Shape::rect_filled(screen,0.0,Color32::RED));
                        let mut output = vec![base.clone()];
                        assert!(lens.append(&mut output,ppp));
                        assert_eq!(output[0],base);
                        for border in &output[1..4] {
                            assert!(matches!(&border.shape,Shape::Rect(rect) if placement.contains_rect(rect.rect)));
                        }
                    }
                }
                let covered = Rect::from_min_max(placement.min,placement.min);
                assert!(Lens::new_in(screen,covered,screen.center(),2.0).is_none());
            }
        }
    }

    #[test]
    fn m28w_lens_footer_reflow_and_obscured_output_retire_pointer_until_fresh_edge() {
        let screen = viewport();
        let mut plugin = LauncherLens::default();
        let surface = Surface { page:fixture_page(),screen,placement:screen,ppp:1.0,zoom:2.0,frame:0 };
        let focus = Some(screen.max-vec2(45.0,20.0));
        let pointer = Some(screen.min+vec2(12.0,13.0));
        assert_eq!(plugin.anchor(surface,focus,pointer,PointerActivity::Edge,false),pointer);
        let reflow = Surface { placement:screen.shrink2(vec2(0.0,70.0)),frame:1,..surface };
        assert_eq!(plugin.anchor(reflow,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(plugin.anchor(reflow,focus,pointer,PointerActivity::Edge,false),focus);
        let next = Surface {frame:2,..reflow};
        assert_eq!(plugin.anchor(next,focus,pointer,PointerActivity::Steady,false),focus);
        assert_eq!(plugin.anchor(Surface{frame:3,..next},focus,pointer,PointerActivity::Edge,false),pointer);
        assert_eq!(plugin.anchor(Surface{frame:4,..next},focus,pointer,PointerActivity::Retired,false),focus);

        use egui::plugin::Plugin;
        let ctx = Context::default();
        let mut output = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
            ui.painter().rect_filled(screen,0.0,Color32::BLACK);
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        output.shapes.push(ClippedShape::new(screen, Shape::Callback(egui::PaintCallback {
            rect:screen, callback:std::sync::Arc::new(()),
        })));
        let count=output.shapes.len();
        let frame=ctx.cumulative_frame_nr();
        let restored=Surface{frame,ppp:output.pixels_per_point,..reflow};
        plugin.last_surface=Some(restored);
        plugin.using_pointer=true;
        plugin.retired_pointer_frame=None;
        plugin.pending=Lens::new_in(screen,restored.placement,pointer.unwrap(),2.0)
            .map(|lens|Offer{lens,frame,pass:ctx.cumulative_pass_nr()-1,ppp:output.pixels_per_point});
        plugin.output_hook(&ctx,&mut output);
        assert_eq!(output.shapes.len(),count);
        assert!(!plugin.using_pointer && plugin.pending.is_none());
        assert_eq!(plugin.retired_pointer_frame,Some(frame));
        assert_eq!(plugin.anchor(restored,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(plugin.anchor(Surface{frame:frame+1,..restored},focus,pointer,PointerActivity::Steady,false),focus);
        assert_eq!(plugin.anchor(Surface{frame:frame+2,..restored},focus,pointer,PointerActivity::Edge,false),pointer);
    }

    #[test]
    fn w52_lens_fractional_scale_rotated_view_clamps_source_border_and_lower_right_focus() {
        for ppp in [1.25,1.42,1.5] {
            for size in [vec2(1353.5,761.5),vec2(761.5,1353.5)] {
                let screen=Rect::from_min_size(pos2(23.37,31.63),size);
                for anchor in [screen.min+vec2(0.01,0.01),screen.max-vec2(0.01,0.01),
                    pos2(screen.right()-0.01,screen.top()+1.0),
                    pos2(screen.left()+1.0,screen.bottom()-0.01)] {
                    let lens=Lens::new(screen,anchor,2.0).unwrap();
                    assert!(screen.contains_rect(lens.target));
                    assert!(!lens.target.contains(anchor));
                    assert!(lens.target.expand(0.02).contains(lens.transform*anchor));
                    assert!(screen.expand(0.02).contains_rect(lens.transform.inverse()*lens.target));
                    let base=ClippedShape::new(screen,Shape::rect_filled(screen,0.0,Color32::RED));
                    let mut shapes=vec![base.clone()];
                    lens.append(&mut shapes,ppp);
                    assert_eq!(shapes.len(),5);
                    assert_eq!(shapes[0].clip_rect,base.clip_rect);
                    assert_eq!(shapes[0].transform_after_tessellation,base.transform_after_tessellation);
                    for border in &shapes[1..4] {
                        let Shape::Rect(rect)=&border.shape else {panic!("border shape");};
                        assert!(screen.expand(0.02).contains_rect(rect.rect));
                    }
                    let replay=&shapes[4];
                    assert!(lens.target.contains_rect(replay.clip_rect));
                    assert!(screen.expand(0.02).contains_rect(lens.transform.inverse()*replay.clip_rect));
                }
            }
        }
        assert!(Lens::new(Rect::from_min_max(pos2(-f32::MAX,0.0),pos2(f32::MAX,1.0)),
            pos2(0.0,0.5),2.0).is_none());
    }

    #[test]
    fn w52_lens_modality_requires_fresh_edge_after_scope_geometry_or_offer_gap() {
        let screen=viewport();
        let page=fixture_page();
        let focus=Some(screen.max-vec2(4.0,4.0));
        let pointer=Some(screen.min+vec2(10.0,10.0));
        let first=Surface{page,screen,placement:screen,ppp:1.25,zoom:2.0,frame:0};
        let mut lens=LauncherLens::default();
        assert_eq!(lens.anchor(first,focus,pointer,PointerActivity::Edge,false),pointer);
        assert_eq!(lens.anchor(Surface{frame:1,..first},focus,pointer,PointerActivity::Steady,false),pointer);
        // Same-geometry new public page can never inherit the old pointer.
        let other=Surface{page:PublicPage{route:PublicRoute::Downloads,visit:4,..page},frame:2,..first};
        assert_eq!(lens.anchor(other,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(lens.anchor(other,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(lens.anchor(Surface{frame:3,..other},focus,pointer,PointerActivity::Steady,false),focus);
        assert_eq!(lens.anchor(Surface{frame:4,..other},focus,pointer,PointerActivity::Edge,false),pointer);
        let next_owner=Surface{page:PublicPage{owner:12,..other.page},frame:5,..other};
        assert_eq!(lens.anchor(next_owner,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(lens.anchor(Surface{frame:6,..next_owner},focus,pointer,PointerActivity::Edge,false),pointer);
        let rotated=Surface{screen:Rect::from_min_size(pos2(13.0,19.0),vec2(500.0,800.0)),
            ppp:1.42,frame:7,..next_owner};
        let focus=Some(rotated.screen.max-vec2(4.0,4.0));
        let pointer=Some(rotated.screen.min+vec2(10.0,10.0));
        assert_eq!(lens.anchor(rotated,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(lens.anchor(Surface{frame:8,..rotated},focus,pointer,PointerActivity::Edge,false),pointer);
        let new_scale=Surface{ppp:1.5,frame:9,..rotated};
        assert_eq!(lens.anchor(new_scale,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(lens.anchor(Surface{frame:10,..new_scale},focus,pointer,PointerActivity::Edge,false),pointer);
        let zoomed=Surface{zoom:3.0,frame:11,..new_scale};
        assert_eq!(lens.anchor(zoomed,focus,pointer,PointerActivity::Edge,false),focus);
        assert_eq!(lens.anchor(Surface{frame:12,..zoomed},focus,pointer,PointerActivity::Edge,false),pointer);
        // OSK/private/no-offer frames retire modality. A stationary old
        // hover alone after that gap cannot render even without a focus.
        assert_eq!(lens.anchor(Surface{frame:15,..zoomed},None,pointer,PointerActivity::Steady,false),None);
        assert_eq!(lens.anchor(Surface{frame:16,..zoomed},focus,pointer,PointerActivity::Steady,false),focus);
        assert_eq!(lens.anchor(Surface{frame:17,..zoomed},focus,pointer,PointerActivity::Edge,false),pointer);
        assert_eq!(lens.anchor(Surface{frame:18,..zoomed},focus,pointer,PointerActivity::Edge,true),focus);
    }

    #[test]
    fn m26b_lens_retires_touch_before_projected_pointer_and_restores_focus() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let screen = viewport();
        let first = Surface { page: fixture_page(), screen, placement:screen, ppp: 1.25, zoom: 2.0, frame: 0 };
        let focus = Some(pos2(620.0, 340.0));
        let pointer = Some(pos2(23.0, 42.0));
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(2), phase,
            pos: pointer.unwrap(), force: None,
        };
        let motion = Event::PointerMoved(pointer.unwrap());
        let frame = |surface_frame| Surface { frame: surface_frame, ..first };
        for retirement in [
            touch(TouchPhase::End), touch(TouchPhase::Cancel),
            Event::PointerGone, Event::WindowFocused(false),
        ] {
            let mut lens = LauncherLens::default();
            let start = pointer_activity(&[touch(TouchPhase::Start), motion.clone()], true);
            assert_eq!(lens.anchor(first, focus, pointer, start, false), pointer);
            let invalid = pointer_activity(&[retirement.clone(), motion.clone()], true);
            assert_eq!(lens.anchor(frame(1), focus, pointer, invalid, false), focus);
            // Layout's second pass in the invalidating frame cannot re-arm.
            let edge = pointer_activity(std::slice::from_ref(&motion), false);
            assert_eq!(lens.anchor(frame(1), focus, pointer, edge, false), focus);
            let still = pointer_activity(&[], false);
            assert_eq!(lens.anchor(frame(2), None, pointer, still, false), None);
            assert_eq!(lens.anchor(frame(3), focus, pointer, still, false), focus);
            assert_eq!(lens.anchor(frame(4), focus, pointer, start, false), pointer);
            // Outside an invalidation the normal direction wins as before.
            assert_eq!(lens.anchor(frame(5), focus, pointer, edge, true), focus);
        }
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
    fn w52_lens_nested_callback_only_outside_known_rounded_scissor_is_ignored() {
        let screen = Rect::from_min_size(pos2(23.37, 31.63), vec2(800.0, 500.0));
        let zoom = 2.0;
        let base = ClippedShape::new(screen, Shape::rect_filled(screen, 0.0, Color32::RED));
        let cover = ClippedShape::new(screen, Shape::rect_filled(screen, 0.0, Color32::BLUE));
        for ppp in [1.25, 1.42, 1.5] {
            // Construct a source left-edge at ~0.8 physical pixel into a
            // cell, so a logically disjoint clip can round into the lens.
            let half = screen.width() * 0.46 / (2.0 * zoom);
            let cell = ((screen.center().x - half) * ppp).floor();
            let anchor = pos2((cell + 0.8) / ppp + half, screen.center().y);
            let lens = Lens::new(screen, anchor, zoom).unwrap();
            let source = lens.transform.inverse() * lens.target;
            assert!((cell + 0.6..cell + 0.95).contains(&(source.left() * ppp)));
            let outer = Rect::from_min_max(
                pos2(source.left() - 12.0, source.top() + 8.0),
                pos2((cell + 0.45) / ppp, source.bottom() - 8.0),
            );
            let rounding_in = Rect::from_min_max(outer.min, pos2((cell + 0.7) / ppp, outer.bottom()));
            assert!(outer.right() < source.left() && rounding_in.right() < source.left());
            assert_eq!(lens.replay_clip(outer, ppp), Some(None));
            assert!(lens.replay_clip(rounding_in, ppp).is_some_and(|clip| clip.is_some()));
            let nested = |clip, rect| ClippedShape::new(clip, Shape::Vec(vec![
                Shape::rect_filled(screen, 0.0, Color32::GREEN),
                Shape::Vec(vec![Shape::Callback(egui::PaintCallback {
                    rect, callback: std::sync::Arc::new(()),
                })]),
            ]));
            // Outside the proven scissor: original callback stays in place;
            // only original visible non-callback shapes may be copied.
            let originals = vec![base.clone(), nested(outer, screen), cover.clone()];
            let mut shapes = originals.clone();
            lens.append(&mut shapes, ppp);
            assert_eq!(&shapes[..originals.len()], originals.as_slice());
            assert_eq!(shapes.len(), 7 + 1); // 3 originals + 3 borders + 2 replays
            assert!(matches!(&shapes[6].shape, Shape::Rect(r) if r.fill == Color32::RED));
            assert!(matches!(&shapes[7].shape, Shape::Rect(r) if r.fill == Color32::BLUE));

            // A callback viewport alone cannot establish that arbitrary
            // drawing code stays outside the lens. Any overlapping rounded
            // clip (even subpixel overlap), or unknown viewport, denies all.
            for callback in [
                nested(rounding_in, screen),
                nested(source, outer),
                nested(outer, Rect::from_min_max(pos2(f32::NAN, 0.0), screen.max)),
                nested(Rect::from_min_max(pos2(f32::NAN, 0.0), screen.max), screen),
            ] {
                let mut shapes = vec![base.clone(), callback, cover.clone()];
                lens.append(&mut shapes, ppp);
                assert_eq!(shapes.len(), 3);
            }
        }
    }

    #[test]
    fn w52_lens_private_output_retires_the_offer_and_cannot_replay_it_next_pass() {
        use egui::plugin::Plugin;
        let screen = viewport();
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut plugin = LauncherLens {
            pending: Lens::new(screen, screen.center(), 1.5)
                .map(|lens|Offer{lens,frame:0,pass:0,ppp:1.0}),
            using_pointer:true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()}, |ui| {
            ui.painter().rect_filled(screen,0.0,Color32::BLACK);
        });
        textures.finish(&mut out);
        // A completely clipped callback, now permitted on public pages,
        // must not bypass the prior private-output gate.
        out.shapes.push(ClippedShape::new(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(5.0, 5.0)),
            Shape::Vec(vec![Shape::Callback(egui::PaintCallback {
                rect: screen, callback: std::sync::Arc::new(()),
            })]),
        ));
        let count=out.shapes.len();
        // Preserve the valid frame/pass stamp, isolating the privacy gate.
        plugin.pending=Lens::new(screen,screen.center(),1.5).map(|lens|Offer{
            lens,frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr()-1,ppp:out.pixels_per_point});
        out.platform_output.mutable_text_under_cursor = true;
        plugin.output_hook(&ctx, &mut out);
        assert!(plugin.pending.is_none() && !plugin.using_pointer);
        out.platform_output.mutable_text_under_cursor = false;
        plugin.output_hook(&ctx, &mut out);
        assert_eq!(out.shapes.len(), count);
    }

    #[test]
    fn w52_lens_pointer_motion_yields_to_directional_focus_without_rewriting_input() {
        use super::super::focus::{Dir, Place};
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
                present(&ctx, screen, screen, &focus, 1.5, fixture_page());
            });
            textures.finish(&mut out);
            let wanted = if use_pointer { pointer } else { row.center() };
            let lens = Lens::new(screen, wanted, 1.5).unwrap();
            assert!(out.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform));
            assert_eq!(focus.current, Some(id));
        }
    }

    #[test]
    fn m29ye_lens_anchors_clipped_public_focus_without_reader_regression() {
        use super::super::focus::{Dir, Place};
        let ctx = Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(34.0, 28.0), vec2(800.0, 500.0));
        let text_scale = 1.5;
        let placement = Rect::from_min_max(
            screen.min + vec2(0.0, 40.0 * text_scale),
            screen.max - vec2(0.0, 55.0 * text_scale),
        );
        let row = Rect::from_min_size(pos2(260.0, placement.bottom() - 60.0), vec2(200.0, 80.0));
        let visible = row.intersect(placement);
        let above = row.translate(vec2(0.0, -100.0));
        let first = egui::Id::new("m29ye-first");
        let clipped = egui::Id::new("m29ye-clipped");
        let pointer = screen.min + vec2(110.0, 120.0);
        let mut focus = Focus::default();
        focus.current = Some(first);

        for frame in ["warm", "direction", "steady", "stale", "duplicate", "disabled", "covered", "reopen"] {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events: if frame == "direction" { vec![egui::Event::PointerMoved(pointer)] } else { vec![] },
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                if frame != "stale" {
                    focus.begin(ui, (frame == "direction").then_some(Dir::Down), false);
                    assert!(!focus.item(ui, first, above, placement, Place::Page).activated);
                    if frame == "disabled" {
                        ui.add_enabled_ui(false, |ui| {
                            assert!(!focus.item(ui, clipped, row, placement, Place::Page).activated);
                        });
                    } else {
                        assert!(!focus.item(ui, clipped, row, placement, Place::Page).activated);
                    }
                    if frame == "duplicate" {
                        // Even a second invisible registration makes this ID ambiguous.
                        focus.item(ui, clipped, row.translate(vec2(0.0, 90.0)), placement, Place::Page);
                    }
                    if frame == "covered" {
                        focus.pause_frame();
                    }
                }
                if frame == "warm" {
                    assert_eq!(focus.reader_visible_focus(ui.ctx()), Some(first));
                } else {
                    assert_eq!(focus.current, Some(clipped));
                    assert_eq!(focus.reader_visible_focus(ui.ctx()), None);
                }
                if frame == "direction" {
                    assert_eq!(focus.last_dir, Some(Dir::Down));
                    assert!(ui.input(|i| i.events.iter().any(|event| matches!(event, egui::Event::PointerMoved(pos) if *pos == pointer))));
                }
                let painter = ui.painter().with_clip_rect(placement);
                painter.rect_filled(row, 0.0, Color32::DARK_GRAY);
                painter.text(row.min + vec2(12.0, 8.0), egui::Align2::LEFT_TOP,
                    "减少动态效果", egui::FontId::proportional(16.0 * text_scale), Color32::WHITE);
                present(ui.ctx(), screen, placement, &focus, 3.0, fixture_page());
            });
            textures.finish(&mut out);
            let has_anchor = |at| {
                let lens = Lens::new_in(screen, placement, at, 3.0).unwrap();
                out.shapes.iter().any(|shape| shape.transform_after_tessellation == lens.transform)
            };
            match frame {
                "warm" => assert!(has_anchor(above.center())),
                "direction" | "steady" | "reopen" => assert!(has_anchor(visible.center()), "{frame}"),
                _ => assert!(out.shapes.iter().all(|shape| shape.transform_after_tessellation.scaling != 3.0), "{frame}"),
            }
            assert!(!has_anchor(row.center()) && !has_anchor(pointer), "{frame}");
        }
    }

    #[test]
    fn w52_lens_actual_public_reentry_uses_fresh_focus_not_old_hover() {
        use super::super::focus::Place;
        let ctx=Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts|opts.max_passes=1.try_into().unwrap());
        let screen=viewport();
        let id=egui::Id::new("magnifier-current-focus");
        let row=Rect::from_center_size(screen.max-vec2(65.0,22.0),vec2(80.0,20.0));
        let pointer=screen.min+vec2(120.0,100.0);
        let mut focus=Focus::default();
        let run = |textures: &mut crate::test_textures::FrameTextures, focus: &mut Focus,
                   page: Option<PublicPage>, events: Vec<egui::Event>| {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                focus.current=Some(id);
                assert!(!focus.item(ui,id,row,screen,Place::Page).activated);
                ui.painter().rect_filled(screen,0.0,Color32::BLACK);
                if let Some(page)=page {present(&ctx,screen,screen,focus,1.5,page);}
            });
            textures.finish(&mut out);
            assert_eq!(focus.current,Some(id));
            out.shapes
        };
        let has=|shapes:&[ClippedShape],at| {
            let lens=Lens::new(screen,at,1.5).unwrap();
            shapes.iter().any(|shape|shape.transform_after_tessellation==lens.transform)
        };
        let page=fixture_page();
        let first=run(&mut textures, &mut focus,Some(page),vec![egui::Event::PointerMoved(pointer)]);
        assert!(has(&first,pointer));
        let continuous=run(&mut textures, &mut focus,Some(page),vec![]);
        assert!(has(&continuous,pointer));
        let hidden=run(&mut textures, &mut focus,None,vec![]);
        assert!(!has(&hidden,pointer) && !has(&hidden,row.center()));
        let returned=run(&mut textures, &mut focus,Some(page),vec![]);
        assert!(has(&returned,row.center()) && !has(&returned,pointer));
        let fresh=run(&mut textures, &mut focus,Some(page),vec![egui::Event::PointerMoved(pointer)]);
        assert!(has(&fresh,pointer));
        let next_page=PublicPage{route:PublicRoute::Game(17),visit:4,..page};
        let changed=run(&mut textures, &mut focus,Some(next_page),vec![egui::Event::PointerMoved(pointer)]);
        assert!(has(&changed,row.center()) && !has(&changed,pointer));
        assert_eq!(focus.current,Some(id));
    }

    #[test]
    fn w52_launcher_lens_reaches_the_final_pass_once_and_does_not_change_zoom_or_focus() {
        use super::super::focus::Place;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = viewport();
        let id = egui::Id::new("fixture-lens");
        let row = Rect::from_center_size(screen.center(), vec2(80.0, 20.0));
        let mut focus = Focus::default();
        let run = |textures: &mut crate::test_textures::FrameTextures, focus: &mut Focus, enabled: bool| {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                focus.current = Some(id);
                let hit = focus.item(ui, id, row, screen, Place::Page);
                assert!(hit.focused && !hit.activated);
                ui.painter().rect_filled(row, 0.0, Color32::RED);
                if enabled { present(&ctx, screen, screen, focus, 2.0, fixture_page()); }
                ui.painter().rect_filled(row, 0.0, Color32::BLUE);
            });
            textures.finish(&mut output);
            output
        };
        let zoom = ctx.zoom_factor();
        let output = run(&mut textures, &mut focus, true);
        let lens = Lens::new(screen, screen.center(), 2.0).unwrap();
        assert!(output.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform
            && matches!(&s.shape, Shape::Rect(rect) if rect.fill == Color32::BLUE)));
        let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
        assert!(meshes.iter().any(|p| p.clip_rect == lens.target));
        let plain = run(&mut textures, &mut focus, false);
        assert!(!plain.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform));
        assert_eq!(ctx.zoom_factor(), zoom);
        assert_eq!(focus.current, Some(id));
    }
}
