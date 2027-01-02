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

/// Host lifetime, independent of the current public page/temporary cover.
/// Keep the actual owner and both existing login generations, including a
/// departure to an unsigned launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LauncherSession {
    owner: Option<u64>,
    login: u64,
    login_generation: u64,
    playing: Option<model::AppId>,
    playing_revision: u64,
}

pub(super) fn launcher_session(app: &SteamApp) -> Option<LauncherSession> {
    (!app.demo && !app.exiting).then(|| LauncherSession {
        owner: crate::offline_ui::session_owner(&app.state),
        login: app.state.launch_epoch,
        login_generation: app.qam_identity_epochs().0,
        playing: app.state.playing,
        playing_revision: app.state.playing_revision,
    })
}

/// Host-side covers have no presented launcher lens, even while armed.
fn host_permits_page(bp: &BigPicture, ctx: &Context) -> bool {
    bp.active && !bp.in_game()
        && bp.quick_access.is_none() && bp.embedded.is_none() && !bp.video_on
        && bp.detail_status.is_none() && bp.launcher_achievement_edit.is_none()
        && !bp.search_osk_open && !bp.reader_sensitive_cover(ctx)
        && !settings::quick_chat_host::private_surface(bp, ctx)
        && !input::menu_chords::modal_fenced(ctx)
}

/// A page change, opening/closing an editor or a new account cancels the
/// entire offer. Never carry a frame, texture or input event into the next pass.
pub(super) fn public_page(bp: &BigPicture, app: &SteamApp, ctx: &Context) -> Option<PublicPage> {
    if ctx.viewport_id() != ViewportId::ROOT || !handoff::focused(ctx)
        || ctx.text_edit_focused() || app.exiting || app.demo || app.overlay.is_visible()
        || app.recording_private_surface() || app.launch_popup.is_some()
        || !host_permits_page(bp, ctx)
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
    focus: Option<egui::Id>,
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
        activity: PointerActivity, controller_owned: bool) -> Option<Pos2>
    {
        if activity == PointerActivity::Retired || self.last_surface.is_some_and(|old|
            old.page != surface.page || old.screen != surface.screen
            || old.placement != surface.placement || old.ppp != surface.ppp || old.zoom != surface.zoom
            || (old.frame != surface.frame && old.frame.checked_add(1) != Some(surface.frame))
            // A live list can replace the painted focus in the same public
            // visit (e.g. a removed News card returns to its tab). In that
            // case a stationary cursor/contact no longer owns the anchor.
            || (old.focus != surface.focus && activity == PointerActivity::Steady))
        {
            self.using_pointer = false;
            self.retired_pointer_frame = Some(surface.frame);
        }
        self.last_surface = Some(surface);
        let retired = self.retired_pointer_frame == Some(surface.frame);
        if controller_owned {
            self.using_pointer = false;
            self.retired_pointer_frame = Some(surface.frame);
        } else if pointer.is_none() || retired {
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

/// Revoke the compositor offer and modality before a different host can paint.
pub(super) fn retire(ctx: &Context) {
    let frame = ctx.cumulative_frame_nr();
    *ctx.plugin_or_default::<LauncherLens>().lock() = LauncherLens {
        retired_pointer_frame: Some(frame), ..Default::default()
    };
}

/// A view-local cover does not close Guide+LB intent, but no offer or old
/// pointer is allowed to survive it, even during this same pass.
pub(super) fn suspend(ctx: &Context) {
    let frame = ctx.cumulative_frame_nr();
    let plugin = ctx.plugin_or_default::<LauncherLens>();
    let mut lens = plugin.lock();
    lens.pending = None;
    lens.using_pointer = false;
    lens.retired_pointer_frame = Some(frame);
}

/// Other color owners retain their own admission. The lens can only veto a
/// conflicting actual offer, never grant a color session by itself.
pub(super) fn allows_other_color_owner(normally_admitted: bool, lens_offered: bool) -> bool {
    normally_admitted && !lens_offered
}

/// Actual same-pass offer, never the user's armed toggle alone. The output
/// hook still runs its final privacy, callback and clipping checks.
pub(super) fn has_offer(ctx: &Context, page: PublicPage) -> bool {
    if ctx.viewport_id() != ViewportId::ROOT { return false; }
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    let ppp = ctx.pixels_per_point();
    let plugin = ctx.plugin_or_default::<LauncherLens>();
    let lens = plugin.lock();
    lens.last_surface.is_some_and(|surface| surface.frame == frame && surface.page == page)
        && lens.pending.is_some_and(|offer| offer.frame == frame && offer.pass == pass && offer.ppp == ppp)
}

pub(super) fn present(ctx: &Context, screen: Rect, placement: Rect, focus: &Focus, zoom: f32, page: PublicPage) {
    let focused = focus.magnifier_focus_rect(ctx)
        .map(|rect| rect.intersect(screen))
        .filter(|rect| rect.is_positive() && rect.is_finite())
        .map(|rect| rect.center())
        .filter(|&pos| pos.is_finite() && screen.contains(pos));
    let surface = Surface {
        page, focus: focused.and(focus.current), screen, placement,
        ppp: ctx.pixels_per_point(), zoom, frame: ctx.cumulative_frame_nr(),
    };
    present_surface(ctx, surface, focused, focus.lens_controller_owned(ctx));
}

fn present_surface(ctx: &Context, surface: Surface, focused: Option<Pos2>, controller_owned: bool) {
    // Existing edges only. A held button or old Focus::by_pointer cannot
    // grant the lens a pointer anchor after a different public surface.
    let (pointer, activity) = ctx.input(|i| (i.pointer.hover_pos(),
        pointer_activity(&i.events, i.pointer.primary_pressed() || i.pointer.delta() != egui::Vec2::ZERO)));
    let pointer = pointer.filter(|&pos| pos.is_finite() && surface.screen.contains(pos));
    let pass = ctx.cumulative_pass_nr();
    let plugin = ctx.plugin_or_default::<LauncherLens>();
    let mut plugin = plugin.lock();
    let anchor = plugin.anchor(surface, focused, pointer, activity, controller_owned);
    plugin.pending = anchor.and_then(|pos| Lens::new_in(surface.screen, surface.placement, pos, surface.zoom))
        .map(|lens| Offer {lens, frame: surface.frame, pass, ppp: surface.ppp});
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
        let surface = Surface { page:fixture_page(),focus:None,screen,placement:screen,ppp:1.0,zoom:2.0,frame:0 };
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
        let first=Surface{page,focus:None,screen,placement:screen,ppp:1.25,zoom:2.0,frame:0};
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
        let first = Surface { page: fixture_page(), focus:None, screen, placement:screen, ppp: 1.25, zoom: 2.0, frame: 0 };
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
    fn m43f_same_visit_focus_replacement_retires_stationary_pointer_at_live_edges() {
        use egui::{Event, PointerButton, Modifiers, TouchDeviceId, TouchId, TouchPhase};

        let screen = Rect::from_min_size(pos2(23.37, 31.63), vec2(641.5, 359.75));
        let placement = Rect::from_min_max(screen.min + vec2(0.0, 46.0), screen.max - vec2(0.0, 44.0));
        let first_id = egui::Id::unique("news-old");
        let new_id = egui::Id::unique("news-tab");
        let first = screen.min + vec2(100.0, 96.0);
        let fresh = screen.max - vec2(24.0, 50.0);

        for ppp in [1.0, 1.42, 1.5] {
            let ctx = Context::default();
            ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let edge = screen.min + vec2(0.21, 0.33) / ppp;
            let near = edge + vec2(3.25, 0.0);
            let zoom = 2.0;
            let touch = |phase| Event::Touch{device_id: TouchDeviceId(3), id: TouchId(9), phase,
                pos: near, force: None};
            let button = |pressed| Event::PointerButton{pos: near, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE};
            let steps = [
                (first_id, first, vec![Event::PointerMoved(near)], false, Some(near), false),
                (first_id, first, vec![Event::PointerMoved(edge)], false, Some(edge), false),
                (first_id, first, vec![], false, Some(edge), false),
                (new_id, fresh, vec![], false, Some(fresh), false),
                (new_id, fresh, vec![Event::PointerMoved(near)], true, None, false),
                (new_id, fresh, vec![], false, Some(fresh), false),
                (new_id, fresh, vec![touch(TouchPhase::Start), Event::PointerMoved(near), button(true)],
                    false, Some(near), false),
                (new_id, fresh, vec![touch(TouchPhase::End), button(false), Event::PointerGone],
                    false, Some(fresh), false),
                // A real pointer edge can claim the replacement; current
                // controller ownership still wins the corresponding race.
                (first_id, first, vec![Event::PointerMoved(edge)], false, Some(edge), false),
                (new_id, fresh, vec![Event::PointerMoved(near)], false, Some(fresh), true),
                (new_id, fresh, vec![Event::PointerMoved(edge)], false, Some(edge), false),
                // A viewport scale change retires even a projected motion
                // in the old geometry; a separate new edge can re-arm.
                (new_id, fresh, vec![Event::PointerMoved(near)], false, Some(fresh), false),
                (new_id, fresh, vec![Event::PointerMoved(edge)], false, Some(edge), false),
            ];
            for (idx, (focus, focused, events, covered, expected, controller_owned)) in steps.into_iter().enumerate() {
                let ppp = if idx < 11 { ppp } else if ppp == 1.5 { 1.0 } else { 1.5 };
                let fill = if idx < 3 { Color32::RED } else { Color32::GREEN };
                let mut raw = egui::RawInput{screen_rect: Some(screen), time: Some(1.0 + idx as f64),
                    events, ..Default::default()};
                raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx();
                    ui.painter().rect_filled(screen, 0.0, fill);
                    let surface = Surface {page: fixture_page(), focus: Some(focus), screen,
                        placement, ppp: ctx.pixels_per_point(), zoom, frame: ctx.cumulative_frame_nr()};
                    present_surface(ctx, surface, Some(focused), controller_owned);
                    if covered {
                        suspend(ctx);
                        ui.painter().rect_filled(screen, 0.0, Color32::BLUE);
                    }
                });
                textures.finish(&mut out);
                assert_eq!(out.pixels_per_point, ppp);
                let copies: Vec<_> = out.shapes.iter()
                    .filter(|shape| shape.transform_after_tessellation.scaling == zoom)
                    .collect();
                if let Some(expected) = expected {
                    let lens = Lens::new_in(screen, placement, expected, zoom).unwrap();
                    assert!(!lens.target.contains(expected));
                    assert!(placement.contains_rect(lens.target));
                    assert!(screen.expand(0.02).contains_rect(lens.transform.inverse() * lens.target));
                    assert!(lens.target.expand(0.02).contains(lens.transform * expected));
                    assert_eq!(copies.len(), 1, "ppp={ppp} step={idx}");
                    let shape = copies[0];
                    assert_eq!(shape.transform_after_tessellation, lens.transform, "ppp={ppp} step={idx}");
                    assert!(lens.target.contains_rect(shape.clip_rect));
                    assert!(matches!(&shape.shape, Shape::Rect(r) if r.fill == fill));
                    let meshes = ctx.tessellate(out.shapes, ppp);
                    assert!(meshes.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                            if !m.indices.is_empty() && m.vertices.iter().any(|v| v.color == fill))
                        && lens.target.contains_rect(p.clip_rect) && p.clip_rect.is_positive()));
                } else {
                    assert!(copies.is_empty(), "cover replayed at ppp={ppp}");
                }
            }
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
                focus.begin(ui, (!use_pointer).then_some(Dir::Down), false);
                focus.current = Some(id);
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
    fn w53_lens_confirm_switches_anchor_without_direction() {
        use super::super::focus::Place;
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let screen = viewport();
        // UI label/size and lens factor are varied independently.
        for (label, text_scale, zoom) in [
            ("Confirm", 1.0, 1.5), ("Confirm", 1.5, 2.0), ("Confirm", 1.0, 3.0),
            ("确认", 1.5, 1.5), ("确认", 1.0, 2.0), ("确认", 1.5, 3.0),
        ] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let original_zoom = ctx.zoom_factor();
            let id = egui::Id::new("confirm-source");
            let row = Rect::from_center_size(pos2(552.0, 330.0), vec2(144.0, 56.0));
            let old = pos2(170.0, 130.0);
            let fresh = pos2(210.0, 140.0);
            let click = row.center() + vec2(20.0, 6.0);
            let touch = pos2(225.0, 155.0);
            let pointer = |pos, pressed| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let key = |pressed| Event::Key {
                key: Key::Enter, physical_key: Some(Key::Enter),
                pressed, repeat: false, modifiers: Modifiers::NONE,
            };
            let touch_event = |phase| Event::Touch{
                device_id: TouchDeviceId(1), id: TouchId(2), phase, pos: touch, force: None,
            };
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut hits = 0usize;
            let mut take_hits = 0usize;
            let steps = [
                ("warm", vec![Event::PointerMoved(old)], false, false, Some(old), false),
                ("pad-A", vec![], true, false, Some(row.center()), true),
                ("fresh-hover", vec![Event::PointerMoved(fresh)], false, false, Some(fresh), false),
                ("Enter+hover", vec![Event::PointerMoved(old), key(true)], false, false, Some(row.center()), true),
                ("key-release", vec![key(false)], false, false, Some(row.center()), false),
                ("pointer-rearms", vec![Event::PointerMoved(fresh)], false, false, Some(fresh), false),
                ("hit-down+A", vec![Event::PointerMoved(click), pointer(click, true)], true, false, Some(click), false),
                ("hit-up+A", vec![pointer(click, false)], true, false, Some(click), false),
                ("take-A", vec![], true, true, Some(row.center()), true),
                ("cover", vec![Event::PointerMoved(old)], false, false, None, false),
                ("unowned-return-A", vec![], true, false, Some(row.center()), false),
                ("fresh-touch", vec![touch_event(TouchPhase::Start), Event::PointerMoved(touch), pointer(touch, true)],
                    false, false, Some(touch), false),
                ("retire-touch", vec![touch_event(TouchPhase::End), pointer(touch, false), Event::PointerGone],
                    false, false, Some(row.center()), false),
            ];
            for (index, (step, events, pad, take, expected, owned)) in steps.into_iter().enumerate() {
                let raw = egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + index as f64 * 0.10),
                    events, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| {
                    let pressed = pad || ui.input(|i| i.key_pressed(Key::Enter));
                    focus.begin(ui, None, pressed);
                    if take && focus.take_press() { take_hits += 1; }
                    if focus.item(ui,id,row,screen,Place::Page).activated { hits += 1; }
                    if focus.take_press() {
                        // Only the explicit transfer step may consume a press.
                        take_hits += 100;
                    }
                    if step == "cover" {
                        focus.pause_frame();
                        suspend(ui.ctx());
                    } else {
                        assert_eq!(focus.lens_controller_owned(ui.ctx()), owned, "{label} {step}");
                        assert!(focus.last_dir.is_none());
                        ui.painter().rect_filled(row, 0.0, Color32::BLACK);
                        ui.painter().text(row.center(), egui::Align2::CENTER_CENTER, label,
                            egui::FontId::proportional(16.0 * text_scale), Color32::WHITE);
                        present(ui.ctx(), screen, screen, &focus, zoom, fixture_page());
                    }
                });
                textures.finish(&mut out);
                let has_anchor = |pos| {
                    let lens = Lens::new(screen, pos, zoom).unwrap();
                    out.shapes.iter().any(|shape| shape.transform_after_tessellation == lens.transform)
                };
                if let Some(pos) = expected {
                    assert!(has_anchor(pos), "{label} / {zoom} / {step}");
                    for other in [row.center(), old, fresh, click, touch] {
                        if other != pos { assert!(!has_anchor(other), "{step} inherited {other:?}"); }
                    }
                } else {
                    assert!(out.shapes.iter().all(|s| s.transform_after_tessellation.scaling != zoom), "{step}");
                }
                assert_eq!(focus.current, Some(id), "{step}");
                assert_eq!(ctx.zoom_factor(), original_zoom);
            }
            // Two controller confirmations and one confirmed click reached the
            // actual registered item, one transfer only; no lens action replay.
            assert_eq!(hits, 3, "{label} / {zoom}");
            assert_eq!(take_hits, 1);
        }
    }

    #[test]
    fn w53_lens_confirm_witness_survives_discard_without_replaying_the_action() {
        use super::super::focus::Place;
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = viewport();
        let id = egui::Id::new("lens-repeat-confirm");
        let row = Rect::from_center_size(pos2(540.0, 340.0), vec2(128.0, 40.0));
        let hover = pos2(180.0, 130.0);
        let mut focus = Focus::default();
        focus.current = Some(id);
        let mut hits = 0;
        for confirm in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(if confirm { 1.1 } else { 1.0 }),
                events: if confirm { vec![] } else { vec![egui::Event::PointerMoved(hover)] },
                ..Default::default()
            }, |ui| {
                focus.begin(ui, None, confirm);
                if focus.item(ui, id, row, screen, Place::Page).activated { hits += 1; }
                assert_eq!(focus.lens_controller_owned(ui.ctx()), confirm);
                assert!(!focus.take_press());
                ui.painter().rect_filled(row, 0.0, Color32::BLACK);
                present(ui.ctx(), screen, screen, &focus, 2.0, fixture_page());
                if confirm && ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("check consumed lens-confirm witness on retained pass");
                }
            });
            textures.finish(&mut out);
            let expected = Lens::new(screen, if confirm { row.center() } else { hover }, 2.0).unwrap();
            assert!(out.shapes.iter().any(|shape| shape.transform_after_tessellation == expected.transform));
            assert_eq!(focus.current, Some(id));
        }
        assert_eq!(hits, 1);
    }

    #[test]
    fn w53_launcher_magnifier_hard_exit_retires_mode_and_pending_offer() {
        use super::super::{focus::Place, Playback, PictureSurface, quick_access};
        use egui::Event;
        let screen = viewport();
        let session = LauncherSession { owner: Some(11), login: 2, login_generation: 3,
            playing: None, playing_revision: 0 };
        let changed_owner = LauncherSession { owner: Some(12), ..session };
        let changed_login = LauncherSession { login_generation: 4, ..changed_owner };
        let row = Rect::from_center_size(pos2(565.0, 350.0), vec2(128.0, 50.0));
        let pointer = pos2(170.0, 130.0);
        let id = egui::Id::new("lens-host-current-focus");
        for (label, text_scale, zoom) in [
            ("Focus", 1.0, 1.5), ("Focus", 1.5, 3.0),
            ("焦点", 1.0, 3.0), ("焦点", 1.5, 1.5),
        ] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture { windowed: true, ..Default::default() };
            let mut live = session;
            let page = fixture_page();
            let steps = [
                ("open", None, true, false),
                ("active", Some(pointer), false, true),
                ("cover", None, false, false),
                ("cover-return", None, false, true),
                ("scope-retire-midpass", None, false, false),
                ("same-host-after-scope", None, false, true),
                ("hard-leave-midpass", None, false, false),
                ("reenter", None, false, false),
                ("fresh-chord", None, true, false),
                ("fresh-chord-paint", None, false, true),
                ("account-owner", None, false, false),
                ("owner-fresh-chord", None, true, false),
                ("owner-chord-paint", None, false, true),
                ("same-owner-login", None, false, false),
                ("login-fresh-chord", None, true, false),
                ("login-chord-paint", None, false, true),
                ("game-launch", None, false, false),
                ("root-return", None, false, false),
                ("game-return-fresh-chord", None, true, false),
                ("game-chord-paint", None, false, true),
                ("account-departure", None, false, false),
            ];
            for (idx, (step, moved, chord, should_lens)) in steps.into_iter().enumerate() {
                let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + idx as f64),
                    ..Default::default() };
                if let Some(pos) = moved { raw.events.push(Event::PointerMoved(pos)); }
                let mut out = ctx.run_ui(raw, |ui| {
                    match step {
                        "open" | "reenter" => bp.enter(ui.ctx()),
                        "cover" => bp.quick_access = Some(quick_access::QuickAccess::new(3.0, quick_access::Section::System)),
                        "cover-return" => bp.quick_access = None,
                        "root-return" => {
                            assert!(!bp.update_playback(Playback::Idle, ui.ctx()));
                            bp.surface = PictureSurface::Launcher;
                        }
                        _ => {}
                    }
                    bp.sync_magnifier_lifetime(ui.ctx(), Some(live));
                    // Opening the host deliberately resets ordinary focus. Its
                    // real row registration restores focus, not the lens.
                    if matches!(step, "open" | "reenter") { bp.focus.current = Some(id); }
                    let before = bp.focus.current;
                    let visible_page = |bp: &BigPicture, ctx: &Context, live: LauncherSession| {
                        host_permits_page(bp, ctx).then_some(PublicPage {
                            owner: live.owner.unwrap_or(0), login: live.login, ..page
                        })
                    };
                    let start_page = bp.scoped_magnifier_page(Some(live), visible_page(&bp, ui.ctx(), live));
                    if chord {
                        let public = visible_page(&bp, ui.ctx(), live).map(|_| live);
                        assert!(bp.toggle_launcher_magnifier(ui.ctx(), public));
                    }
                    bp.focus.begin(ui, None, false);
                    bp.focus.item(ui, id, row, screen, Place::Page);
                    ui.painter().rect_filled(row, 0.0, Color32::BLACK);
                    ui.painter().text(row.center(), egui::Align2::CENTER_CENTER, label,
                        egui::FontId::proportional(16.0 * text_scale), Color32::WHITE);
                    if step == "cover" { bp.focus.pause_frame(); }
                    // Same public page must be valid before and after input;
                    // a fresh chord opens intent first and paints next pass.
                    if let Some(scope) = start_page
                        && bp.scoped_magnifier_page(Some(live), visible_page(&bp, ui.ctx(), live)) == Some(scope)
                    {
                        present(ui.ctx(), screen, screen, &bp.focus, zoom, scope);
                    }
                    let mut final_page = visible_page(&bp, ui.ctx(), live);
                    match step {
                        "scope-retire-midpass" => {
                            final_page = Some(PublicPage { visit: page.visit+1, ..page });
                        }
                        "hard-leave-midpass" => bp.leave(ui.ctx()),
                        "account-owner" => {
                            live = changed_owner;
                            bp.sync_magnifier_lifetime(ui.ctx(), Some(live));
                        }
                        "same-owner-login" => {
                            live = changed_login;
                            bp.sync_magnifier_lifetime(ui.ctx(), Some(live));
                        }
                        "game-launch" => {
                            assert!(bp.update_playback(Playback::Steam(17), ui.ctx()));
                            bp.surface = PictureSurface::Drawer;
                        }
                        "account-departure" => bp.leave_for_account_change(ui.ctx()),
                        _ => {}
                    }
                    let final_page = bp.scoped_magnifier_page(Some(live), final_page);
                    let offered = bp.retained_magnifier_offer(ui.ctx(), final_page);
                    assert_eq!(offered, should_lens, "{step}");
                    // Shared late gate used by ambient and night: a covered
                    // armed lens cannot veto them, or grant an unproved owner.
                    assert_eq!(allows_other_color_owner(true, offered), !should_lens, "{step}");
                    assert!(!allows_other_color_owner(false, offered));
                    assert_eq!(bp.magnifier_active, bp.magnifier_session.is_some());
                    if matches!(step,"cover"|"scope-retire-midpass") {
                        assert!(bp.magnifier_session.is_some());
                    }
                    if matches!(step,"reenter"|"hard-leave-midpass"|"account-owner"|"same-owner-login"|"game-launch"|"root-return"|"account-departure") {
                        assert!(bp.magnifier_session.is_none());
                    }
                    if !matches!(step, "hard-leave-midpass"|"account-departure") {
                        assert_eq!(bp.focus.current, before, "lens changed focus: {step}");
                    }
                });
                textures.finish(&mut out);
                let transformed = out.shapes.iter().any(|s| s.transform_after_tessellation.scaling == zoom);
                assert_eq!(transformed, should_lens, "{label} / {zoom} / {step}");
                if matches!(step,"cover-return"|"same-host-after-scope"|"fresh-chord-paint"|"owner-chord-paint"|"login-chord-paint"|"game-chord-paint") {
                    let expected = Lens::new(screen,row.center(),zoom).unwrap();
                    assert!(out.shapes.iter().any(|s| s.transform_after_tessellation == expected.transform), "{step}");
                }
                if !should_lens && step != "open" {
                    let plugin=ctx.plugin_or_default::<LauncherLens>();
                    let lens=plugin.lock();
                    assert!(lens.pending.is_none() && !lens.using_pointer, "{step}");
                }
            }
        }
    }


    #[test]
    fn m46c_modal_osk_touch_retirement_reanchors_the_live_reading_row() {
        use super::super::focus_arbitrator::{FocusArbitratorState, FocusEvent, ForegroundLayer, InputRoutingTarget};
        use super::super::{input::Press, osk::OskInput};
        use egui::{Event, PointerButton, Modifiers, TouchDeviceId, TouchId, TouchPhase};

        for (zoom, shifted) in [(1.5, false), (2.0, true), (3.0, true)] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(34.0, 28.0), vec2(600.0, 390.0));
            let placement = screen.shrink2(vec2(0.0, 44.0));
            let point = screen.min + vec2(75.0, 68.0);
            let before = screen.max - vec2(80.0, 48.0);
            let after = if shifted { pos2(screen.left() + 28.0, screen.bottom() - 45.0) } else { before };
            let page = fixture_page();
            let owner = egui::Id::new("m46c-live-reading-row");
            let mut stack = FocusArbitratorState::new();
            let touch = |phase, pos| Event::Touch {
                device_id: TouchDeviceId(3), id: TouchId(1), phase, pos, force: None,
            };
            let pointer = |pressed, pos| Event::PointerButton {
                pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
            };
            let fresh = point + vec2(22.0, 8.0);
            let steps = [
                (0, vec![touch(TouchPhase::Start, point), Event::PointerMoved(point), pointer(true, point)], Some(point)),
                (1, vec![], None),
                (2, vec![], None),
                (3, vec![touch(TouchPhase::Cancel, point), pointer(false, point), Event::PointerGone], None),
                (4, vec![], Some(after)),
                (5, vec![touch(TouchPhase::Start, fresh), Event::PointerMoved(fresh), pointer(true, fresh)], Some(fresh)),
            ];
            for (step, events, expected) in steps {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    time: Some(1.0 + step as f64 * 0.1), events, ..Default::default() }, |ui| {
                    match step {
                        1 => {
                            stack.apply_event(FocusEvent::OpenModal);
                            stack.apply_event(FocusEvent::OpenOsk);
                            stack.apply_event(FocusEvent::OpenOsk);
                            stack.reconcile_modal_owner(true, true);
                            assert_eq!(stack.routing_target(), InputRoutingTarget::OskCapture);
                        }
                        2 => {
                            let mut input = OskInput::default();
                            input.handle_press(Press::B, false);
                            input.handle_press(Press::B, true);
                            assert!(input.back && !input.confirm);
                            if input.back {
                                assert_eq!(stack.apply_event(FocusEvent::CloseTopOverlay).active_layer, ForegroundLayer::ModalDialog);
                            }
                            assert_eq!(stack.routing_target(), InputRoutingTarget::AuroraUi);
                        }
                        3 => {
                            assert_eq!(stack.apply_event(FocusEvent::CloseTopOverlay).active_layer, ForegroundLayer::LauncherBase);
                            // The closing draw still owns its input and is not replayed.
                        }
                        _ => {}
                    }
                    ui.painter().rect_filled(placement, 0.0, Color32::DARK_GRAY);
                    ui.painter().text(after, egui::Align2::LEFT_TOP, "Reading anchor",
                        egui::FontId::proportional(16.0), Color32::WHITE);
                    if matches!(step, 1..=3) {
                        suspend(ui.ctx());
                        assert!(!has_offer(ui.ctx(), page));
                    } else {
                        present_surface(ui.ctx(), Surface { page, focus: Some(owner), screen,
                            placement, ppp: ui.ctx().pixels_per_point(), zoom,
                            frame: ui.ctx().cumulative_frame_nr() },
                            Some(if step < 4 { before } else { after }), false);
                        assert!(has_offer(ui.ctx(), page));
                    }
                });
                textures.finish(&mut out);
                if let Some(pos) = expected {
                    let lens = Lens::new_in(screen, placement, pos, zoom).unwrap();
                    assert!(out.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform), "step {step} zoom {zoom}");
                    assert!(screen.expand(0.02).contains_rect(lens.transform.inverse() * lens.target));
                    if step == 4 {
                        let stale = Lens::new_in(screen, placement, point, zoom).unwrap();
                        assert!(out.shapes.iter().all(|shape| shape.transform_after_tessellation != stale.transform));
                    }
                } else {
                    assert!(out.shapes.iter().all(|shape| shape.transform_after_tessellation.scaling != zoom));
                }
            }
        }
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
    #[test]
    fn m56k_corner_drag_cancel_and_focus_loss_reenter_with_live_geometry() {
        use super::super::focus::Place;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        for (corner_index, zoom) in [(0, 1.5), (1, 3.0), (2, 1.5), (3, 3.0)] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let old_screen = Rect::from_min_size(pos2(19.25, 27.5), vec2(840.0, 480.0));
            let new_screen = Rect::from_min_size(pos2(43.5, 53.25), vec2(480.0, 650.0));
            let corners = [old_screen.min + vec2(1.0, 1.0),
                pos2(old_screen.right() - 1.0, old_screen.top() + 1.0),
                old_screen.max - vec2(1.0, 1.0),
                pos2(old_screen.left() + 1.0, old_screen.bottom() - 1.0)];
            let corner = corners[corner_index];
            let old_row = Rect::from_center_size(old_screen.center() + vec2(30.0, 35.0), vec2(120.0, 42.0));
            let new_row = Rect::from_center_size(new_screen.min + vec2(150.0, 440.0), vec2(128.0, 56.0));
            let old_id = egui::Id::unique("m56k-old-row");
            let new_id = egui::Id::unique("m56k-new-row");
            let before = fixture_page();
            let after = PublicPage { visit: before.visit + 1, route: PublicRoute::Downloads, ..before };
            let touch = |phase, pos| Event::Touch { device_id: TouchDeviceId(31),
                id: TouchId(9), phase, pos, force: None };
            let button = |pressed, pos| Event::PointerButton {
                pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE
            };
            let mut focus = Focus::default();
            focus.current = Some(old_id);
            let mut activations = Vec::new();
            let mut frame = 0u32;
            let old_zoom = ctx.zoom_factor();
            let mut run = |screen: Rect, row: Rect, id: egui::Id, page: PublicPage,
                           events: Vec<Event>, window_focused: bool, reset: bool,
                           confirm: bool, expected: Option<Pos2>| {
                let placement = screen.shrink2(vec2(0.0, 58.0));
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(1.0 + f64::from(frame) * 0.2),
                    focused: window_focused, events, ..Default::default()
                }, |ui| {
                    if reset {
                        focus.clear_page_geometry();
                        focus.current = Some(id);
                    }
                    focus.begin(ui, None, confirm);
                    let hit = focus.item(ui, id, row, screen, Place::Page);
                    if hit.activated { activations.push((frame, id)); }
                    ui.painter().rect_filled(screen, 0.0, Color32::BLACK);
                    ui.painter().rect_filled(row, 0.0, Color32::WHITE);
                    let input_before = ui.input(|i| (i.events.clone(), i.raw.events.clone()));
                    // The full launcher host additionally denies this losing-focus pass.
                    present(ui.ctx(), screen, placement, &focus, zoom, page);
                    assert_eq!(ui.input(|i| (i.events.clone(), i.raw.events.clone())), input_before);
                });
                textures.finish(&mut output);
                if let Some(anchor) = expected {
                    let lens = Lens::new_in(screen, placement, anchor, zoom).unwrap();
                    assert!(screen.expand(0.02).contains_rect(lens.transform.inverse() * lens.target));
                    assert!(placement.contains_rect(lens.target));
                    assert!(!lens.target.contains(anchor));
                    assert!(output.shapes.iter().any(|s| s.transform_after_tessellation == lens.transform),
                        "corner {corner_index}, frame {frame}, expected {anchor:?}");
                    assert!(output.shapes.iter().filter(|s| s.transform_after_tessellation.scaling == zoom)
                        .all(|s| s.transform_after_tessellation == lens.transform && lens.target.contains_rect(s.clip_rect)));
                } else {
                    assert!(output.shapes.iter().all(|s| s.transform_after_tessellation.scaling != zoom),
                        "corner {corner_index}, frame {frame}: unexpected lens");
                }
                assert_eq!(focus.current, Some(id));
                assert_eq!(ctx.zoom_factor(), old_zoom);
                frame += 1;
            };
            let start = old_row.center();
            run(old_screen, old_row, old_id, before, vec![], true, false, false, Some(start));
            run(old_screen, old_row, old_id, before,
                vec![touch(TouchPhase::Start, start), Event::PointerMoved(start), button(true, start)],
                true, false, false, Some(start));
            run(old_screen, old_row, old_id, before,
                vec![touch(TouchPhase::Move, corner), Event::PointerMoved(corner)],
                true, false, false, Some(corner));
            // Native cancellation wins even with projected motion and up.
            run(old_screen, old_row, old_id, before,
                vec![touch(TouchPhase::Cancel, corner), Event::PointerMoved(corner), button(false, corner)],
                true, false, false, Some(start));
            run(old_screen, old_row, old_id, before,
                vec![touch(TouchPhase::Start, corner), Event::PointerMoved(corner), button(true, corner)],
                true, false, false, Some(corner));
            run(old_screen, old_row, old_id, before, vec![Event::WindowFocused(false), Event::PointerMoved(corner)],
                false, false, false, None);
            // A new page, extent and focus cannot acquire the retired old
            // contact even when its projected up lands on a live row.
            let returned = new_row.center();
            let late_up = returned + vec2(18.0, 11.0);
            run(new_screen, new_row, new_id, after,
                vec![Event::WindowFocused(true), touch(TouchPhase::Cancel, late_up),
                    Event::PointerMoved(late_up), button(false, late_up)], true, true, false, Some(returned));
            run(new_screen, new_row, new_id, after, vec![], true, false, false, Some(returned));
            run(new_screen, new_row, new_id, after, vec![], true, false, true, Some(returned));
            assert_eq!(activations, [(8, new_id)], "corner {corner_index}");
        }
    }
}
