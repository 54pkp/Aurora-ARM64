//! SteamSkin QAM renderers for the integrated M4 rows and the shared
//! pure-`egui` QAM overlay painter (`panel_paint`, `HL_DRIFT = 0`).
pub(crate) mod activity;
pub(crate) mod help;
pub mod panel_paint;
pub(crate) mod performance;
pub(crate) mod quick_settings;
pub(crate) mod rail;

#[allow(unused_imports, reason = "public shared QAM painter API for production aurora & steam-ui-headless")]
pub use panel_paint::{
    DEFAULT_RAIL_TABS_6, DEFAULT_RAIL_TABS_7, FriendCard, FriendsView, NotificationCard,
    NotificationsView, PerformanceView, PluginCard, PluginsView, QamExtraRow, QamOverlayState,
    QamPaintResult, QamPalette, QamRowIcon, QamShellGeometry, QamTabContent, QamTabIcon,
    QuickSettingsView, compute_rail_slots, compute_steam_qam_layout, paint_qam_dropdown_overlay,
    paint_qam_overlay, qam_calibrated_scale, row_clip_decision,
};

use crate::bigpicture::menu::DrawerRows;
use crate::bigpicture::steam_skin::SpMetrics;
use crate::builtin::settings::SharedFlags;
use quick_settings::{QuickSettingsAction, QuickSettingsModel};

/// Only scalar measurements are transferred from the six gap12 launcher pages.
/// Coordinates are physical-reference pixels translated to *this* egui surface.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gap12(f32);

impl Gap12 {
    pub(crate) fn for_surface(
        full: egui::Rect, drawer: egui::Rect, pixels_per_point: f32, scale: f32,
        steam_mode: bool,
    ) -> Option<Self> {
        if !steam_mode || !super::primitives::rect_is_finite(full)
            || !super::primitives::rect_is_finite(drawer) || !drawer.is_positive()
            || !full.is_positive() || !pixels_per_point.is_finite() || pixels_per_point <= 0.0
            || !scale.is_finite() || scale <= 0.0
        { return None; }
        // Logical units follow UI zoom, not a particular capture size or physical density.
        let u = (scale / 1.495).max(crate::bigpicture::paint::MIN_HIT_TARGET_PX / 76.0);
        Some(Self(u))
    }

    pub(crate) fn px(self, n: f32) -> f32 { n * self.0 }

    pub(crate) fn span(self, pane: egui::Rect) -> egui::Rangef {
        egui::Rangef::new(pane.left() + self.px(32.0).min(pane.width() * 0.12),
            pane.right() - self.px(29.0).min(pane.width() * 0.12))
    }

    /// Direct actions use one button and one existing recipient. Label and hit
    /// geometry scroll together; no overlay with a second, stale hit target.
    pub(crate) fn action(self, rows: &mut DrawerRows<'_>, id: egui::Id, title: &str) -> bool {
        help::draw_action(
            rows,
            id,
            title,
            true,
            help::ActionStyle {
                min_height: self.px(76.0),
                gap: self.px(38.0),
                font: self.px(30.0),
                pad_x: self.px(12.0),
                pad_y: self.px(8.0),
                radius: 0.0,
                emphasize_focus: true,
            },
        )
        .0
    }
}

#[cfg(test)]
mod w194_gap12_tests {
    use super::*;
    use egui::{Rect, pos2, vec2};

    #[test]
    fn w194_gap12_action_keeps_one_real_target_and_blocks_inactive_input() {
        use crate::bigpicture::focus::{Focus, Place};
        use ui::Theme;
        let full = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let gap = Gap12::for_surface(full, full, 1.0, 1.495, true).unwrap();
        let id = egui::Id::unique(("bp-qa", "browse-soundtracks"));
        for active in [true, false] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let theme = Theme::daylight();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, true);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: full,
                    span: egui::Rangef::new(1382.0, 1891.0), y: 213.0, s: 1.495,
                    active, place: Place::Page, open_style: true };
                assert_eq!(gap.action(&mut rows, id, "Synthetic route"), active);
                assert_eq!(rows.y, 327.0);
                assert!(rows.focus.exists(id));
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }

    #[test]
    fn tb2_qam_stock_direct_action_unfocused_caption_is_regular_and_keeps_hit_geometry() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin::SpPalette};
        use ui::{Theme, widgets as w};
        let full = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let gap = Gap12::for_surface(full, full, 1.0, 1.495, true).unwrap();
        let id = egui::Id::unique(("bp-qa", "browse-soundtracks"));
        let other = egui::Id::unique("other-focus");
        let row = Rect::from_min_max(pos2(1382.0, 213.0), pos2(1891.0, 289.0));
        for (focused, contrast) in [(false, false), (false, true), (true, false)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), contrast));
            let mut focus = Focus::default();
            let theme = Theme::daylight();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(full), ..Default::default()
            }, |ui| {
                focus.current = Some(if focused { id } else { other });
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: full,
                    span: egui::Rangef::new(row.left(), row.right()), y: row.top(), s: 1.495,
                    active: true, place: Place::Page, open_style: true };
                assert!(!gap.action(&mut rows, id, "Browse"));
                assert_eq!(rows.y, 327.0);
                assert!(rows.focus.exists(id));
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let (text, clip) = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "Browse" => Some((t, shape.clip_rect)),
                _ => None,
            }).expect("painted stock action");
            let format = &text.galley.job.sections[0].format;
            assert_eq!(format.font_id, if focused || contrast { w::font_medium(30.0) } else { w::font(30.0) });
            assert_eq!(format.color, if focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL });
            assert_eq!(clip, row);
            assert!(row.contains_rect(Rect::from_min_size(text.pos, text.galley.size())));
        }
    }

    #[test]
    fn w37_qam_help_action_wraps_full_label_and_only_activates_when_revealed() {
        use crate::bigpicture::focus::{Focus, Place};
        use ui::Theme;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        let id = egui::Id::unique(("bp-qa", "help-detail-back"));
        let title = "Return to the previous page after reviewing every part of the feedback draft";
        for (zoom, dpr) in [(1.0, 1.42), (1.25, 1.0), (1.5, 1.0)] {
            let scale = 1.495 * zoom;
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let theme = Theme::daylight();
            let gap = Gap12::for_surface(screen, screen, dpr, scale, true).unwrap();
            let span = egui::Rangef::new(240.0, 480.0);
            let top = 35.0;
            let mut frame = |clip: Rect, current, press, events| {
                focus.current = Some(current);
                let mut result = None;
                let mut input = egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT)
                    .or_default().native_pixels_per_point = Some(dpr);
                let mut output = ctx.run_ui(input, |ui| {
                    focus.begin(ui, None, press);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip, span, y: top,
                        s: scale, active: true, place: Place::Page, open_style: true,
                    };
                    let activated = gap.action(&mut rows, id, title);
                    result = Some((
                        activated,
                        rows.focus.exists(id),
                        rows.focus.moved,
                        Rect::from_min_max(
                            pos2(span.min, top),
                            pos2(span.max, rows.y - gap.px(38.0)),
                        ),
                    ));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (result.unwrap(), output.shapes)
            };
            let ((idle, registered, _, row), shapes) = frame(screen, id, false, vec![]);
            assert!(!idle && registered);
            assert!(row.height() > gap.px(76.0));
            let (text, text_clip) = shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == title => Some((t, s.clip_rect)),
                _ => None,
            }).expect("the actual button paints its complete localized caption");
            assert!(text.galley.rows.len() > 1 && !text.galley.elided);
            assert!(row.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
            assert!(row.expand(0.01).contains_rect(text_clip)
                && text_clip.expand(0.01).contains_rect(row));

            let other = egui::Id::unique("w37-help-other-focus");
            assert_eq!(frame(screen, other, false, vec![]).0.3, row);
            let vertical = Rect::from_min_max(screen.min, pos2(screen.right(), row.bottom() - 4.0));
            let horizontal = Rect::from_min_max(pos2(row.left() + 4.0, screen.top()), screen.max);
            for clipped in [vertical, horizontal] {
                let ((activated, registered, moved, after), _) = frame(clipped, id, true, vec![]);
                assert!(!activated && registered && moved, "clipped A reveals but does not navigate");
                assert_eq!(after, row);
            }
            let ((activated, _, _, after), _) = frame(screen, id, true, vec![]);
            assert!(activated, "a new A on the fully measured button activates");
            assert_eq!(after, row);

            let p = row.center();
            let pointer = |pressed| egui::Event::PointerButton {
                pos: p, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(screen, id, false, vec![egui::Event::PointerMoved(p)]);
            assert!(!frame(screen, id, false, vec![pointer(true)]).0.0);
            assert!(!frame(vertical, id, false, vec![pointer(false)]).0.0);
            assert!(!frame(screen, id, false, vec![]).0.0);
            assert!(!frame(screen, id, false, vec![pointer(true)]).0.0);
            assert!(frame(screen, id, false, vec![pointer(false)]).0.0);
        }
    }

    #[test]
    fn qam_metrics_follow_mode_and_scale_not_screenshot_resolution() {
        for (width, height) in [(800.0, 600.0), (1280.0, 720.0), (1920.0, 1080.0), (3440.0, 1440.0)] {
            let full = Rect::from_min_size(pos2(7.0, 13.0), vec2(width, height));
            let drawer = full.shrink(5.0);
            for (density, scale) in [(1.0, 1.495), (1.25, 1.2), (2.0, 0.8)] {
                let style = Gap12::for_surface(full, drawer, density, scale, true).unwrap();
                assert!(style.px(76.0) >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
                assert!(Gap12::for_surface(full, drawer, density, scale, false).is_none());
            }
            assert!(Gap12::for_surface(full, drawer, f32::NAN, 1.0, true).is_none());
        }
    }


    #[test]
    fn m55q_dnd_intent_gate_uses_current_whole_row_in_game_and_idle_at_scale() {
        let ppp=1.42;
        let screen = Rect::from_min_size(egui::Pos2::ZERO,vec2(1920./ppp,1080./ppp));
        for game in [false,true] {
            for zoom in [1.0,1.5] {
                for text_pct in [100,150] {
                    let scale=panel_paint::qam_calibrated_scale(screen,1.495*zoom,ppp,text_pct,false);
                    let layout=panel_paint::compute_steam_qam_layout_for_output(
                        screen,40.,39.,scale,1.,game,ppp);
                    if game { assert!((layout.panel_rect.width()*ppp-660.).abs()<0.01); }
                    assert!(layout.panel_rect.contains_rect(layout.content_pane));
                    let span=layout.content_span_x;
                    let row=Rect::from_min_size(pos2(span.min,layout.viewport.top()+20.*scale),
                        vec2(span.span(),48.*scale));
                    assert!(layout.viewport.contains_rect(row));
                    // These synthetic typed confirms represent what the live
                    // Focus path may emit on a reveal, not injected hardware.
                    let ctx=egui::Context::default();
                    ctx.set_pixels_per_point(ppp);
                    let mut observed=Vec::new();
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                        for old in [false,true] {
                            for (clip,active,expected) in [
                                (layout.viewport,true,Some(!old)),
                                (Rect::NOTHING,true,None),
                                (layout.viewport,false,None),
                                (Rect::from_min_max(pos2(row.left()+5.,row.top()),row.max),true,None),
                                (Rect::from_min_max(row.min,pos2(row.right(),row.bottom()-5.)),true,None),
                            ] {
                                let a=Some(QuickSettingsAction::ToggleDoNotDisturb);
                                observed.push((dnd_commit_value(ui,row,clip,active,a,old),expected));
                            }
                        }
                    });
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    assert_eq!(observed.len(),10);
                    for (actual,wanted) in observed { assert_eq!(actual,wanted,"game={game} zoom={zoom} text={text_pct}"); }
                }
            }
        }
    }


    #[test]
    fn m55q_discarded_paint_cannot_commit_even_a_whole_row_intent() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(800.,600.));
        let row=Rect::from_min_size(pos2(480.,100.),vec2(250.,72.));
        let mut seen=Vec::new();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let first=ui.ctx().current_pass_index()==0;
            if first { ui.ctx().request_discard("synthetic same-frame QAM reflow"); }
            let action=first.then_some(QuickSettingsAction::ToggleDoNotDisturb);
            seen.push((first,dnd_commit_value(ui,row,screen,true,action,false)));
        });
        crate::test_textures::finish_frame(&ctx,&mut out);
        assert_eq!(seen.first(),Some(&(true,None)));
        assert!(seen.iter().skip(1).all(|(_,value)|value.is_none()));
        let mut admitted=None;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            admitted=dnd_commit_value(ui,row,screen,true,Some(QuickSettingsAction::ToggleDoNotDisturb),false);
        });
        crate::test_textures::finish_frame(&ctx,&mut out);
        assert_eq!(admitted,Some(true));
    }

    #[test]
    fn m55q_dnd_real_drawer_reveal_does_not_toggle_until_fresh_visible_confirm() {
        use crate::bigpicture::focus::{Focus,Place};
        use crate::builtin::settings::{AppFlags,SharedFlags};
        use ui::Theme;
        let ppp=1.42;
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920./ppp,1080./ppp));
        for game in [false,true] {
            for text_pct in [100,150] {
                let s=panel_paint::qam_calibrated_scale(screen,1.495,ppp,text_pct,false);
                let layout=panel_paint::compute_steam_qam_layout_for_output(screen,40.,39.,s,1.,game,ppp);
                let span=layout.content_span_x;
                let row_top=layout.viewport.top()+20.*s;
                let row=Rect::from_min_size(pos2(span.min,row_top),vec2(span.span(),SpMetrics::FIELD_ROW_HEIGHT*s));
                let shared: SharedFlags=std::sync::Arc::new(std::sync::Mutex::new(AppFlags {
                    do_not_disturb:false, close_to_tray:true, toast_notifications:true, ..Default::default()
                }));
                let ctx=egui::Context::default();
                ctx.set_pixels_per_point(ppp);
                let theme=Theme::daylight();
                let id=egui::Id::unique(("bp-qa","quick-dnd"));
                let mut focus=Focus::default();
                let mut frame=|clip,active,press| {
                    focus.current=Some(id);
                    let mut observed=None;
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                        focus.begin(ui,None,press);
                        let mut rows=DrawerRows{
                            ui,theme:&theme,focus:&mut focus,clip,span,y:row_top,s,active,
                            place:Place::Page,open_style:true,
                        };
                        let changed=render_do_not_disturb(&mut rows,&shared);
                        observed=Some((changed,rows.focus.exists(id),rows.focus.moved));
                    });
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    observed.unwrap()
                };
                let partial=Rect::from_min_max(row.min,pos2(row.right(),row.bottom()-5.));
                for clip in [Rect::NOTHING,partial] {
                    let (changed,registered,moved)=frame(clip,true,true);
                    assert!(!changed && registered && moved);
                    assert!(!shared.lock().unwrap().do_not_disturb);
                    assert!(!frame(layout.viewport,true,false).0);
                }
                assert!(!frame(layout.viewport,false,true).0);
                assert!(!frame(layout.viewport,true,false).0);
                assert!(frame(layout.viewport,true,true).0);
                let state=shared.lock().unwrap();
                assert!(state.do_not_disturb && state.close_to_tray && state.toast_notifications);
            }
        }
    }

    #[test]
    fn qam_panel_paint_tokens_match_sp_palette_and_sp_metrics() {
        use crate::bigpicture::steam_skin::{SpMetrics, SpPalette};
        assert_eq!(panel_paint::PANEL_WIDTH_CSS, SpMetrics::QAM_TOTAL_WIDTH);
        assert_eq!(panel_paint::RAIL_WIDTH_CSS, SpMetrics::QAM_RAIL_WIDTH);
        assert_eq!(panel_paint::RAIL_TAB_HEIGHT_CSS, SpMetrics::QAM_RAIL_TAB_HEIGHT);
        assert_eq!(panel_paint::TOGGLE_WIDTH_CSS, SpMetrics::TOGGLE_WIDTH);
        assert_eq!(panel_paint::TOGGLE_HEIGHT_CSS, SpMetrics::TOGGLE_HEIGHT);
        assert_eq!(panel_paint::SLIDER_TRACK_HEIGHT_CSS, SpMetrics::SLIDER_TRACK_HEIGHT);
        assert_eq!(panel_paint::SLIDER_HANDLE_DIAMETER_CSS, SpMetrics::SLIDER_HANDLE_DIAMETER);
        assert_eq!(panel_paint::QamPalette::PANEL_BG, SpPalette::GREYNEUTRAL_2);
        assert_eq!(panel_paint::QamPalette::RAIL_TAB_UNFOCUSED_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(panel_paint::QamPalette::RAIL_ICON_IDLE, SpPalette::GREYNEUTRAL_11);
        assert_eq!(panel_paint::QamPalette::FIELD_LABEL_INK, SpPalette::FIELD_LABEL);
        assert_eq!(panel_paint::QamPalette::FIELD_SUBTEXT_INK, SpPalette::GREYNEUTRAL_12);
        assert_eq!(panel_paint::QamPalette::HAIRLINE, SpPalette::FIELD_SEPARATOR);
        assert_eq!(panel_paint::QamPalette::SURFACE_15, SpPalette::SURFACE_TRANSLUCENT_15);
        assert_eq!(panel_paint::QamPalette::ACCENT_BLUE, SpPalette::BLUE_8);
        assert_eq!(panel_paint::QamPalette::BATTERY_GREEN, SpPalette::PLAY_GREEN);
        assert_eq!(panel_paint::QamPalette::DANGER_RED, SpPalette::DESTRUCTIVE_RED);
    }

    #[test]
    fn qam_shared_painter_offscreen_pixel_parity_and_optional_verify_dump() {
        use crate::bigpicture::steam_ui::modal_backdrop_paint::{self, BackdropBlur};
        use egui::{
            Pos2, Rect, TextureId,
            epaint::{ClippedPrimitive, Primitive, Vertex, WHITE_UV},
            pos2, vec2,
        };

        const W: usize = 1920;
        const H: usize = 1080;
        const DPR: f32 = 1.42;

        fn edge(a: Pos2, b: Pos2, x: f64, y: f64) -> f64 {
            (f64::from(b.x) - f64::from(a.x)) * (y - f64::from(a.y))
                - (f64::from(b.y) - f64::from(a.y)) * (x - f64::from(a.x))
        }
        fn inside(w: f64, a: Pos2, b: Pos2) -> bool {
            w > 0.0 || (w == 0.0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
        }

        struct Atlas<'a>(&'a egui::ColorImage);
        impl Atlas<'_> {
            fn sample(&self, uv: Pos2) -> [f64; 4] {
                let [w, h] = self.0.size;
                let fx = (uv.x.clamp(0.0, 1.0) * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
                let fy = (uv.y.clamp(0.0, 1.0) * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
                let x0 = fx.floor() as usize;
                let y0 = fy.floor() as usize;
                let x1 = (x0 + 1).min(w - 1);
                let y1 = (y0 + 1).min(h - 1);
                let tx = f64::from(fx - x0 as f32);
                let ty = f64::from(fy - y0 as f32);
                let px = |x: usize, y: usize| {
                    self.0.pixels[y * w + x].to_array().map(f64::from)
                };
                let (c00, c10, c01, c11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
                let mut out = [0.0; 4];
                for ch in 0..4 {
                    let top = c00[ch] * (1.0 - tx) + c10[ch] * tx;
                    let bot = c01[ch] * (1.0 - tx) + c11[ch] * tx;
                    out[ch] = top * (1.0 - ty) + bot * ty;
                }
                out
            }
        }

        fn rasterize(
            rgba: &mut [u8],
            primitives: &[ClippedPrimitive],
            atlas: &Atlas<'_>,
            dpr: f32,
        ) {
            let screen = Rect::from_min_max(Pos2::ZERO, pos2(W as f32, H as f32));
            for ClippedPrimitive { clip_rect, primitive } in primitives {
                match primitive {
                    Primitive::Callback(mark) => {
                        if let Some(blur) = mark.callback.downcast_ref::<BackdropBlur>() {
                            let r = mark.rect.intersect(*clip_rect);
                            let px = Rect::from_min_max(r.min * dpr, r.max * dpr).intersect(screen);
                            if let Some(k) = blur.kernel(dpr) {
                                modal_backdrop_paint::blur_rgba8(rgba, W, H, px, &k);
                            }
                        }
                    }
                    Primitive::Mesh(mesh) => {
                        let to_px = |p: Pos2| pos2(p.x * dpr, p.y * dpr);
                        let clip = Rect::from_min_max(to_px(clip_rect.min), to_px(clip_rect.max)).intersect(screen);
                        if !clip.is_positive() {
                            continue;
                        }
                        for tri in mesh.triangles() {
                            let mut v: [Vertex; 3] = tri.map(|i| {
                                let mut vx = mesh.vertices[i as usize];
                                vx.pos = to_px(vx.pos);
                                vx
                            });
                            let mut area = edge(v[0].pos, v[1].pos, f64::from(v[2].pos.x), f64::from(v[2].pos.y));
                            if area == 0.0 {
                                continue;
                            }
                            if area < 0.0 {
                                v.swap(1, 2);
                                area = -area;
                            }
                            let [a, b, c] = v.map(|vx| vx.pos);
                            let min_x = clip.min.x.max(a.x.min(b.x).min(c.x));
                            let max_x = clip.max.x.min(a.x.max(b.x).max(c.x));
                            let min_y = clip.min.y.max(a.y.min(b.y).min(c.y));
                            let max_y = clip.max.y.min(a.y.max(b.y).max(c.y));
                            let lo = |coord: f32| ((f64::from(coord) - 0.5).ceil().max(0.0)) as usize;
                            let colors = v.map(|vx| vx.color.to_array().map(f64::from));
                            let uv = v.map(|vx| vx.uv);
                            let untextured = uv.iter().all(|p| *p == WHITE_UV);
                            for py in lo(min_y)..lo(max_y).min(H) {
                                let y = py as f64 + 0.5;
                                for px in lo(min_x)..lo(max_x).min(W) {
                                    let x = px as f64 + 0.5;
                                    let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
                                    if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) {
                                        continue;
                                    }
                                    let wts = w.map(|v| v / area);
                                    let tex = if untextured {
                                        [255.0; 4]
                                    } else {
                                        let ux = wts[0] * f64::from(uv[0].x) + wts[1] * f64::from(uv[1].x) + wts[2] * f64::from(uv[2].x);
                                        let uy = wts[0] * f64::from(uv[0].y) + wts[1] * f64::from(uv[1].y) + wts[2] * f64::from(uv[2].y);
                                        atlas.sample(pos2(ux as f32, uy as f32))
                                    };
                                    let src = |ch: usize| {
                                        (wts[0] * colors[0][ch] + wts[1] * colors[1][ch] + wts[2] * colors[2][ch])
                                            * tex[ch] / 255.0
                                    };
                                    let dst_w = 1.0 - src(3) / 255.0;
                                    let off = (py * W + px) * 4;
                                    for ch in 0..3 {
                                        rgba[off + ch] = (src(ch) + dst_w * f64::from(rgba[off + ch])).round().clamp(0.0, 255.0) as u8;
                                    }
                                    rgba[off + 3] = 255;
                                }
                            }
                        }
                    }
                }
            }
        }

        let make_state = |rail_focused: bool, auto_focused: bool| -> panel_paint::QamOverlayState<'static> {
            panel_paint::QamOverlayState {
                active_tab: panel_paint::QamTabIcon::QuickSettings,
                rail_tabs: &panel_paint::DEFAULT_RAIL_TABS_7,
                rail_focused,
                decky_update_dot: true,
                unread_notifications: 0,
                unread_friends: 0,
                extent: 1.0,
                is_ingame: false,
                header_h: 40.0,
                footer_h: 39.0,
                scroll_offset_css: 0.0,
                paint_backdrop_veil: false, // painted by modal_backdrop_paint::paint_launcher_qam_backdrop
                content: panel_paint::QamTabContent::QuickSettings(panel_paint::QuickSettingsView {
                    title: "快速设置",
                    brightness_heading: "亮度",
                    brightness: 0.477,
                    brightness_focused: false,
                    audio_heading: "音频",
                    volume: 0.10,
                    volume_muted: false,
                    volume_focused: false,
                    microphone: Some(0.768),
                    microphone_focused: false,
                    other_heading: "其他",
                    airplane_label: "飞行模式",
                    airplane_on: false,
                    airplane_focused: false,
                    wifi_label: "Wi-Fi",
                    wifi_on: true,
                    wifi_focused: false,
                    bluetooth_label: "蓝牙",
                    bluetooth_on: false,
                    bluetooth_focused: false,
                    night_mode_label: "夜间模式",
                    night_mode_on: false,
                    night_mode_focused: false,
                    display_scaling_heading: "内置屏幕 显示缩放",
                    auto_scale_label: "自动缩放 UI",
                    auto_scale_on: true,
                    auto_scale_focused: auto_focused,
                    hardware_heading: None,
                    extra_rows: &[],
                }),
            }
        };

        // 1. Always-on fast in-memory pixel check (zero disk I/O).
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(W as f32 / DPR, H as f32 / DPR));
        let state = make_state(true, false);
        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
        // Synthetic high-contrast checkerboard underlay to prove blur + dim + opaque panel.
        let mut rgba = vec![0u8; W * H * 4];
        for y in 0..H {
            for x in 0..W {
                let v = if ((x / 40) + (y / 40)) % 2 == 0 { 200u8 } else { 40u8 };
                let off = (y * W + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let mut res = None;
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(input, |ui| {
            let geom = panel_paint::compute_steam_qam_layout(screen, state.header_h, state.footer_h, 1.0, state.extent, state.is_ingame);
            modal_backdrop_paint::paint_launcher_qam_backdrop(
                ui.painter(),
                geom.bounds,
                geom.panel_rect.left(),
                1.0,
                state.extent,
                |blur| Some(std::sync::Arc::new(blur)),
            );
            res = Some(panel_paint::paint_qam_overlay(ui.painter(), screen, 1.0, &state));
        });
        textures.with_frame(&mut out, |frame, output| {
            let atlas = Atlas(frame.image(TextureId::Managed(0)).expect("QAM font atlas"));
            let prims = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
            rasterize(&mut rgba, &prims, &atlas, DPR);
        });
        let px = |x: usize, y: usize| [rgba[(y * W + x) * 4], rgba[(y * W + x) * 4 + 1], rgba[(y * W + x) * 4 + 2]];
        // Panel bg at bottom clean zone (x=1700, y=980) must be exact #0e141b.
        assert_eq!(px(1700, 980), [14, 20, 27]);
        // Rail bg at empty lower rail (x=1450, y=980) must be exact #0e141b.
        assert_eq!(px(1450, 980), [14, 20, 27]);
        // Active rail highlight on Quick Settings tab (x=1440, y=450) must be ~rgb(39,44,50).
        let active_rail = px(1440, 450);
        assert!((active_rail[0] as i32 - 39).abs() <= 2 && (active_rail[2] as i32 - 50).abs() <= 2, "{active_rail:?}");
        // Brightness blue active slider track at (1600, 221) must be exact #1a9fff.
        assert_eq!(px(1600, 221), [26, 159, 255]);
        // Exposed left backdrop was both blurred and 0.70 dimmed (max channel <= 65).
        assert!(px(500, 500)[0] <= 70 && px(500, 500)[0] >= 10, "left blurred+dimmed={:?}", px(500, 500));
        let res = res.unwrap();
        assert_eq!(res.visible_rows, 8);
        assert_eq!(res.withheld_clipped_rows, 0);
    }
}



/// The Focus row intentionally reports a controller confirm for a clipped
/// focused item so the drawer can reveal it. This is not a preference write.
fn dnd_row_current(ui: &egui::Ui, rect: egui::Rect, clip: egui::Rect, active: bool) -> bool {
    quick_settings::quick_row_current(ui, rect, clip, active)
}

fn dnd_commit_value(
    ui: &egui::Ui, rect: egui::Rect, clip: egui::Rect, active: bool,
    action: Option<QuickSettingsAction>, old: bool,
) -> Option<bool> {
    (matches!(action, Some(QuickSettingsAction::ToggleDoNotDisturb))
        && dnd_row_current(ui, rect, clip, active)).then_some(!old)
}

/// The renderer emits a typed intent. Apply it to the existing shared app
/// preference so notifications and the Settings page have one source of truth.
pub(in crate::bigpicture) fn render_do_not_disturb(rows: &mut DrawerRows<'_>, shared: &SharedFlags) -> bool {
    let model = QuickSettingsModel {
        do_not_disturb: shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb,
    };
    let rect = rows.next_rect(SpMetrics::FIELD_ROW_HEIGHT);
    // Still register the logical row for D-pad reveal. A partially clipped,
    // covered or sizing-only pass cannot own a pointer hit or commit a change.
    let hit_clip = if dnd_row_current(rows.ui, rect, rows.clip, rows.active) {
        rows.clip
    } else {
        egui::Rect::NOTHING
    };
    let action = quick_settings::draw(rows.ui, rows.focus, rect, hit_clip, rows.s, rows.active, &model);
    let Some(value) = dnd_commit_value(rows.ui, rect, rows.clip, rows.active, action, model.do_not_disturb) else {
        return false;
    };
    shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = value;
    true
}
