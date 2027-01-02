//! Actual keyboard-settings host for the signed private quick-chat editor.
//! This bridge receives only public layout labels and opaque editor input;
//! the signed editor owns private values, validated CAS save and local OSK.
use super::*;
use crate::bigpicture::{input::Press, osk, steam_skin::SpPalette};
use egui::FontId;

#[derive(Clone, Copy, Debug, Default)]
struct RootFence {
    owned: bool,
    confirm_down: bool,
    neutral_required: bool,
    draining: bool,
    preedit_back_wait: bool,
    local_drain_frame: Option<u64>,
    blocked_frame: Option<u64>,
    nav: Option<(u64, u64, osk::OskInput)>,
}
impl RootFence {
    fn observe(&mut self, frame: u64, owned: bool) {
        if owned && !self.owned {
            self.neutral_required = true;
            self.local_drain_frame = Some(frame);
            self.draining = false;
            self.preedit_back_wait = false;
            self.nav = None;
        } else if !owned && self.owned {
            self.neutral_required = false;
            self.preedit_back_wait = false;
            self.draining = true;
            self.local_drain_frame = Some(frame);
            self.nav = None;
        }
        self.owned = owned;
        if owned || self.draining { self.blocked_frame = Some(frame); }
    }
    fn blocked(self, frame: u64) -> bool {
        self.owned || self.draining || self.blocked_frame == Some(frame)
    }
    fn observe_preedit_back(&mut self, frame: u64) {
        self.neutral_required = true;
        self.preedit_back_wait = true;
        self.local_drain_frame = Some(frame);
        self.blocked_frame = Some(frame);
        self.nav = None;
    }
    fn accept_local(&mut self, frame: u64, neutral: bool) -> bool {
        if self.draining || self.neutral_required {
            self.blocked_frame = Some(frame);
            self.local_drain_frame = Some(frame);
            if neutral {
                self.draining = false;
                self.neutral_required = false;
                self.preedit_back_wait = false;
            }
            self.nav = None;
            return false;
        }
        self.owned && self.local_drain_frame != Some(frame)
    }
    fn local_draining(self, frame: u64) -> bool {
        self.draining || self.neutral_required || self.local_drain_frame == Some(frame)
    }
}
fn fence_key(ctx: &egui::Context) -> Id {
    Id::unique(("w50-quick-chat-root-fence", ctx.viewport_id()))
}
fn fence(ctx: &egui::Context) -> RootFence {
    let id=fence_key(ctx);
    ctx.data(|d|d.get_temp::<RootFence>(id)).unwrap_or_default()
}
fn put_fence(ctx: &egui::Context, state: RootFence) {
    let id=fence_key(ctx);
    ctx.data_mut(|d|d.insert_temp(id,state));
}
pub(in crate::bigpicture) fn fenced(ctx: &egui::Context) -> bool {
    let frame=ctx.cumulative_frame_nr();
    fence(ctx).blocked(frame)
}
/// The visible saved private fields are themselves a protected capture
/// surface, even before editing. No other Settings category is affected.
pub(in crate::bigpicture) fn private_surface(bp:&BigPicture,ctx:&egui::Context)->bool {
    fenced(ctx) || (bp.active && bp.is_steam_skin() && !bp.in_game()
        && matches!(bp.page(),Page::Settings) && bp.settings.section==KEYBOARD)
}
/// Exact native A-down/release observation supplied by the existing ROOT
/// dispatcher. A queue-empty render alone is not a physical A release.
pub(in crate::bigpicture) fn observe_confirm_down(ctx:&egui::Context,down:bool) {
    let mut guard=fence(ctx);
    guard.confirm_down=down;
    put_fence(ctx,guard);
}
fn wipe_event(event: &mut egui::Event) -> bool {
    match event {
        egui::Event::Text(s) | egui::Event::Paste(s) => {
            std::mem::take(s).into_bytes().fill(0);
            false
        }
        egui::Event::Ime(_) | egui::Event::Copy | egui::Event::Cut => false,
        _ => true,
    }
}
fn discard_private_events(ctx:&egui::Context) {
    // Only after revocation. Never remove live editor text or IME.
    ctx.input_mut(|input| {
        input.events.retain_mut(wipe_event);
        input.raw.events.retain_mut(wipe_event);
    });
}
// Only a retired/opening/neutral frame: never let the old wheel move the
// disabled Settings underlay. Live owned OSK wheel/candidate behavior remains.
fn discard_retired_scroll(ctx: &egui::Context) {
    ctx.input_mut(|input| {
        input.smooth_scroll_delta = egui::Vec2::ZERO;
        input.events.retain(|e| !matches!(e,egui::Event::MouseWheel {..}));
        input.raw.events.retain(|e| !matches!(e,egui::Event::MouseWheel {..}));
    });
}

fn sync_fence(bp:&mut BigPicture,ctx:&egui::Context) -> bool {
    let frame=ctx.cumulative_frame_nr();
    let owned=quick_chat::is_editing(bp,ctx);
    let mut guard=fence(ctx);
    let retired=guard.owned && !owned;
    guard.observe(frame,owned);
    let preedit_back = owned && quick_chat::preedit_back_this_frame(bp,ctx);
    if preedit_back { guard.observe_preedit_back(frame); }
    put_fence(ctx,guard);
    bp.settings.quick_chat_owned=owned;
    // Ownership may open/retire during drawing, after ROOT's last scope
    // observation. Synchronously revoke an in-flight screenshot ticket and
    // keep the native worker's final write gate false.
    if guard.blocked(frame) { crate::overlay::revoke_pending_screenshot(); }
    if retired || preedit_back {
        discard_private_events(ctx);
        discard_retired_scroll(ctx);
    }
    owned
}

/// Called by the real launcher before processing any raw input, on every
/// pass (including other pages), after authoritative owner/cover sync.
pub(in crate::bigpicture) fn prepare_root(bp:&mut BigPicture,state:&client::State,
    demo:bool,exiting:bool,ctx:&egui::Context) -> bool
{
    quick_chat::prepare_state(bp,state,demo,exiting,ctx);
    if std::mem::take(&mut bp.settings.quick_chat_back_pending)
        && quick_chat::is_editing(bp,ctx) && !fence(ctx).preedit_back_wait {
        quick_chat::consume_back(bp,ctx);
    }
    sync_fence(bp,ctx)
}

pub(in crate::bigpicture) fn consume_exit(bp:&mut BigPicture,ctx:&egui::Context) -> bool {
    if fence(ctx).preedit_back_wait {
        bp.focus.pause_frame();
        return true;
    }
    if quick_chat::consume_back(bp,ctx) {
        sync_fence(bp,ctx);
        bp.focus.pause_frame();
        return true;
    }
    fenced(ctx)
}

pub(in crate::bigpicture) fn retire_for_cover(bp:&mut BigPicture,ctx:&egui::Context) {
    if quick_chat::is_editing(bp,ctx) || fence(ctx).owned {
        quick_chat::retire(ctx);
        sync_fence(bp,ctx);
        bp.focus.pause_frame();
    }
}

fn neutral(ctx:&egui::Context,presses:&[(Press,bool)])->bool {
    // Focus loss can clear egui's keys and pointer before the physical
    // release arrives. Do not let an unfocused empty batch retire the
    // private editor's fence; wait for a focused neutral frame instead.
    presses.is_empty() && crate::bigpicture::handoff::focused(ctx) && ctx.input(|i| {
        !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released()
            && i.keys_down.is_empty() && !i.events.iter().any(|event|matches!(event,egui::Event::Key{..}))
    })
}

/// The only raw controller consumer. A direct local input receipt avoids
/// routing through the paused root Focus (which deliberately retires A and
/// directions). Normal keyboard Text/IME remain untouched while editing.
pub(in crate::bigpicture) fn route_root(bp:&mut BigPicture,ctx:&egui::Context,
    presses:&mut Vec<(Press,bool)>)
{
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    let mut guard=fence(ctx);
    if !guard.blocked(frame) { return; }
    let escape=ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let back = escape || presses.iter().any(|(key,_)|matches!(key,Press::B));
    let forced = presses.iter().any(|(key,_)|matches!(key,Press::Start | Press::Guide | Press::QuickAccess));
    if guard.owned && (back || forced)
    {
        if forced { quick_chat::cancel_editor(bp,ctx); }
        else if !guard.preedit_back_wait { quick_chat::consume_back(bp,ctx); }
        // The same raw Escape must not close the retained draft from its
        // paint path or leak into the rail. No text from this canceled turn.
        if escape {
            ctx.input_mut(|i| {
                i.events.retain(|e| !matches!(e,egui::Event::Key {key:egui::Key::Escape,..}));
                i.raw.events.retain(|e| !matches!(e,egui::Event::Key {key:egui::Key::Escape,..}));
            });
        }
        discard_private_events(ctx);
        discard_retired_scroll(ctx);
        sync_fence(bp,ctx);
    } else if ctx.current_pass_index()==0 && !ctx.will_discard()
        && guard.accept_local(frame,!guard.confirm_down && neutral(ctx,presses))
    {
        let mut nav=osk::OskInput::default();
        for &(press,from_keys) in presses.iter() {
            nav.handle_press(press,from_keys);
        }
        // A simultaneous movement must never implicitly select the newly
        // highlighted key. Other genuinely independent cursors remain.
        if nav.dir.is_some() { nav.confirm=false; }
        guard.nav=Some((frame,pass,nav));
        put_fence(ctx,guard);
    } else {
        put_fence(ctx,guard);
        if !guard.owned || guard.local_draining(frame) {
            discard_private_events(ctx);
            discard_retired_scroll(ctx);
        }
    }
    presses.clear();
    bp.focus.pause_frame();
    bp.pointer_hint=None;
}

/// Local host paint start. Always run signed same-pass validation first,
/// then take at most one current ROOT-local controller input receipt.
pub(super) fn take_keyboard(bp:&mut BigPicture,f:&Frame,ctx:&egui::Context)->Option<osk::OskInput> {
    quick_chat::prepare(bp,f,ctx);
    sync_fence(bp,ctx);
    let fallback=quick_chat::keyboard_input(bp,f,ctx)?;
    let mut guard=fence(ctx);
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    let nav=guard.nav.take().filter(|(at,p,_)|*at==frame&&*p==pass).map(|(_,_,v)|v);
    put_fence(ctx,guard);
    // No ROOT receipt on the opening frame; never replay its old UI action.
    let _=fallback; // signed validation/press drain only
    Some(nav.unwrap_or_default())
}
pub(super) fn finish_editor(bp:&mut BigPicture,ui:&Ui,f:&mut Frame,nav:osk::OskInput) {
    let guard=fence(ui.ctx());
    let draining=guard.local_draining(ui.ctx().cumulative_frame_nr());
    if draining {
        discard_private_events(ui.ctx());
        discard_retired_scroll(ui.ctx());
    }
    quick_chat::draw_editor(bp,ui,f,nav,draining,guard.preedit_back_wait);
    sync_fence(bp,ui.ctx());
    bp.focus.pause_frame();
    bp.pointer_hint=None;
}
pub(super) fn heading(label:&str,value:&str)->bool {
    value.is_empty() && (label==t!("Trackpad Input") || label==t!("Quick Chat Options"))
}

#[derive(Clone,Copy)]
pub(super) struct FieldGeometry { pub(super) label:Rect,pub(super) field:Rect }
pub(super) fn row_height(scale:f32,label_h:f32)->f32 {
    (64.0*scale).max(label_h+24.0*scale).max(paint::MIN_HIT_TARGET_PX)
}
pub(super) fn field_geometry(row:Rect,scale:f32)->Option<FieldGeometry> {
    if !row.is_positive() || !primitives::rect_is_finite(row) {return None;}
    let s=primitives::sanitize_scale(scale);
    let inset=(12.0*s).min(row.width()*0.08);
    let w=(250.0*s).min((row.width()-2.0*inset).max(0.0)*0.58);
    let h=(40.0*s).min(row.height());
    let right=row.right()-inset;
    let field=Rect::from_min_size(pos2(right-w,row.center().y-h*0.5),vec2(w,h));
    let label=Rect::from_min_max(pos2(row.left()+inset,row.top()),
        pos2(field.left()-12.0*s,row.bottom()));
    (label.is_positive()&&field.is_positive()&&row.contains_rect(field)).then_some(FieldGeometry{label,field})
}

/// Only the private field's actual visible painter receives the phrase.
/// No widget metadata, QA, logs, Reader or row title receives its content.
pub(super) fn paint_field(p:&Painter,geometry:FieldGeometry,clip:Rect,label:&str,
    value:Option<&str>,focused:bool,scale:f32,font:FontId)
{
    let label_p=p.with_clip_rect(geometry.label.intersect(clip));
    let ink=if value.is_some(){SpPalette::HIGH_EMPHASIS}else{steam_skin_settings::COLOR_SETTING_SECONDARY};
    paint::line(&label_p,pos2(geometry.label.left(),geometry.label.center().y),Align2::LEFT_CENTER,
        label,font.clone(),ink,geometry.label.width());
    let target=geometry.field;
    let visible=target.intersect(clip);
    if !visible.is_positive(){return;}
    let field_p=p.with_clip_rect(visible);
    field_p.rect_filled(target,paint::radius(2.0*scale),
        if focused {Color32::from_rgb(64,68,76)} else {Color32::from_rgb(14,20,27)});
    let inner=target.shrink2(vec2(12.0*scale,4.0*scale));
    if !inner.is_positive(){return;}
    let field_p=field_p.with_clip_rect(inner.intersect(visible));
    let text=value.unwrap_or_else(||t!("Unavailable"));
    let mut job=egui::text::LayoutJob::simple_singleline(text.to_owned(),font,ink);
    job.wrap.max_width=inner.width();
    job.wrap.max_rows=1;
    job.wrap.break_anywhere=true;
    let galley=field_p.layout_job(job);
    field_p.galley(pos2(inner.left(),inner.center().y-galley.size().y*0.5),galley,ink);
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    #[test]
    fn w50_quick_chat_fields_use_real_reference_width_and_fit_all_scales() {
        for factor in [1.0,1.25,1.5] {
            let s=1.42*factor;
            let row=Rect::from_min_size(pos2(20.0,30.0),vec2(1429.0,row_height(s,28.0*s)));
            let g=field_geometry(row,s).unwrap();
            assert!((g.field.width()-250.0*s).abs()<0.01);
            assert!((g.field.height()-40.0*s).abs()<0.01);
            assert!(g.label.right()<g.field.left());
            assert!(row.contains_rect(g.field)&&row.contains_rect(g.label));
        }
        let narrow=Rect::from_min_size(pos2(0.,0.),vec2(540.,96.));
        let g=field_geometry(narrow,2.13).unwrap();
        assert!(g.label.is_positive()&&g.field.is_positive()&&narrow.contains_rect(g.field));
    }
    #[test]
    fn w51_quick_chat_long_closed_fields_elide_without_mutating_option_identity() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(960.0,540.0));
        for factor in [1.0,1.25,1.5] {
            let s=1.42*factor;
            let row=Rect::from_min_size(pos2(20.0,30.0),vec2(540.0,row_height(s,24.0*s)));
            let g=field_geometry(row,s).unwrap();
            for text in [
                "合成中文测试".repeat(30),
                "组合\u{1f469}\u{200d}\u{1f4bb}e\u{301}中文".repeat(18),
                "Synthetic English phrase ".repeat(8),
            ] {
                let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    paint_field(ui.painter(),g,screen,"Option 8",Some(&text),true,s,FontId::proportional(16.0*s));
                });
                textures.with_frame(&mut output, |_, output| {
                    let real=output.shapes.iter().find_map(|item|match &item.shape {
                        egui::Shape::Text(t) if t.galley.job.text==text => Some((item.clip_rect,t)),
                        _=>None,
                    }).expect("the original synthetic phrase belongs only to the clipped field paint");
                    assert!(g.field.contains_rect(real.0));
                    assert!(real.1.galley.elided && real.1.galley.rows.len()==1);
                });
            }
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                paint_field(ui.painter(),g,screen,"Option 1",Some(""),true,s,FontId::proportional(16.0*s));
            });
            textures.with_frame(&mut output, |_, output| {
                assert!(!output.shapes.iter().any(|item|matches!(&item.shape,
                    egui::Shape::Text(t) if t.galley.job.text==t!("Unavailable"))));
            });
        }
    }

    #[test]
    fn w51_quick_chat_preedit_back_fences_old_confirm_until_neutral() {
        let mut fence=RootFence::default();
        fence.observe(2,true);
        assert!(!fence.accept_local(2,true));
        assert!(fence.accept_local(3,false));
        fence.nav=Some((3,4,osk::OskInput{confirm:true,..Default::default()}));
        fence.observe_preedit_back(3);
        assert!(fence.owned && fence.preedit_back_wait && fence.nav.is_none());
        assert!(!fence.accept_local(4,false));
        assert!(fence.preedit_back_wait);
        assert!(!fence.accept_local(5,true));
        assert!(!fence.preedit_back_wait && fence.blocked(5));
        assert!(fence.accept_local(6,false));
        fence.observe(6,false);
        assert!(fence.draining && !fence.accept_local(6,false));
    }

    #[test]
    fn w52_quick_chat_raw_editor_drains_opening_and_neutral_release_passes() {
        let mut guard=RootFence::default();
        guard.observe(10,true);
        assert!(guard.local_draining(10));
        assert!(!guard.accept_local(10,false));
        assert!(!guard.accept_local(11,true));
        assert!(guard.local_draining(11));
        assert!(!guard.accept_local(11,false), "neutral release cannot arm a second pass in the same frame");
        assert!(!guard.local_draining(12));
        assert!(guard.accept_local(12,false));
        guard.observe_preedit_back(12);
        assert!(guard.local_draining(12));
        assert!(!guard.accept_local(13,true));
        assert!(guard.local_draining(13));
        assert!(guard.accept_local(14,false));
        guard.observe(14,false);
        assert!(guard.local_draining(14));
        assert!(!guard.accept_local(15,true));
        assert!(guard.local_draining(15));
        assert!(!guard.local_draining(16));
    }

    #[test]
    fn w52_quick_chat_unfocused_empty_input_cannot_release_retired_editor() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut guard = RootFence::default();
        guard.observe(1, true);
        assert!(!guard.accept_local(1, true));
        assert!(guard.accept_local(2, false));

        // The production editor retires when its enclosing surface loses
        // focus. Empty input during that loss is not a fresh release.
        for frame in 3..=4 {
            guard.observe(frame, false);
            let mut output = ctx.run_ui(egui::RawInput { focused: false, ..Default::default() }, |ui| {
                assert!(!neutral(ui.ctx(), &[]));
                assert!(!guard.accept_local(frame, neutral(ui.ctx(), &[])));
            });
            textures.finish(&mut output);
            assert!(guard.draining && guard.blocked(frame));
        }

        // The first foreground batch still belongs to the retired editor.
        guard.observe(5, false);
        let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            assert!(!guard.accept_local(5, neutral(ui.ctx(), &[(Press::A, false)])));
        });
        textures.finish(&mut output);
        assert!(guard.draining && guard.blocked(5));

        guard.observe(6, false);
        let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            assert!(neutral(ui.ctx(), &[]));
            assert!(!guard.accept_local(6, neutral(ui.ctx(), &[])));
        });
        textures.finish(&mut output);
        assert!(!guard.draining && guard.blocked(6));
        guard.observe(7, false);
        assert!(!guard.blocked(7));
    }

    #[test]
    fn w50_quick_chat_root_open_and_close_require_neutral_before_new_edges() {
        let mut fence=RootFence::default();
        assert!(!fence.blocked(1));
        fence.observe(1,true);
        assert!(fence.blocked(1)&&!fence.accept_local(1,false));
        fence.observe(2,true);
        fence.confirm_down=true;
        let neutral=!fence.confirm_down;
        assert!(!fence.accept_local(2,neutral));
        assert!(fence.neutral_required);
        fence.confirm_down=false;
        assert!(!fence.accept_local(2,true));
        assert!(fence.accept_local(3,false));
        fence.observe(3,false);
        assert!(fence.blocked(3)&&!fence.accept_local(3,false));
        assert!(!fence.accept_local(4,false));
        assert!(!fence.accept_local(5,true)&&fence.blocked(5));
        fence.observe(6,false);
        assert!(!fence.blocked(6));
    }

    #[test]
    fn m49b_quick_chat_adjacent_fields_adapt_and_keep_painted_values_separate() {
        // Official keyboard bottom tree: 64 CSS-px rows, 40px input height,
        // 250px input width, 12px inset and six-pixel row separation.
        for factor in [1.0, 1.5] {
            let scale = 1.42 * factor;
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
            let normal = row_height(scale, 20.0 * scale);
            let wrapped = row_height(scale, 70.0 * scale);
            assert!((normal - 64.0 * scale).abs() < 0.01);
            assert!((wrapped - 94.0 * scale).abs() < 0.01);
            let first = Rect::from_min_size(pos2(438.0, 207.0), vec2(1429.0, wrapped));
            let second = Rect::from_min_size(
                pos2(first.left(), first.bottom() + 6.0 * scale),
                vec2(first.width(), normal),
            );
            let one = field_geometry(first, scale).unwrap();
            let two = field_geometry(second, scale).unwrap();
            assert!(first.contains_rect(one.field) && second.contains_rect(two.field));
            assert!(one.field.bottom() < two.field.top());
            assert!(!one.field.contains(two.field.center()));
            assert!(!two.field.contains(one.field.center()));
            assert!((one.field.width() - 250.0 * scale).abs() < 0.01);
            assert!((one.field.height() - 40.0 * scale).abs() < 0.01);
            assert!((first.right() - one.field.right() - 12.0 * scale).abs() < 0.01);

            // The top field is partially hidden by the current scroll clip.
            // Different synthetic values must stay in their own clipped
            // painters even with long strings and the adjacent focused row.
            let clip = Rect::from_min_max(pos2(first.left(), one.field.center().y), screen.max);
            let values = ["Synthetic A ".repeat(40), "Synthetic B ".repeat(40)];
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    paint_field(ui.painter(), one, clip, "Option 1", Some(&values[0]),
                        false, scale, FontId::proportional(16.0 * scale));
                    paint_field(ui.painter(), two, clip, "Option 2", Some(&values[1]),
                        true, scale, FontId::proportional(16.0 * scale));
                },
            );
            textures.with_frame(&mut output, |_, output| {
                for (geometry, value) in [(one, &values[0]), (two, &values[1])] {
                    let matches: Vec<_> = output.shapes.iter().filter_map(|item| match &item.shape {
                        egui::Shape::Text(text) if &text.galley.job.text == value => Some((item.clip_rect, text)),
                        _ => None,
                    }).collect();
                    assert_eq!(matches.len(), 1);
                    let (actual_clip, text) = matches[0];
                    assert!(actual_clip.is_positive());
                    assert!(geometry.field.contains_rect(actual_clip));
                    assert!(clip.contains_rect(actual_clip));
                    assert!(text.galley.elided && text.galley.rows.len() == 1);
                }
            });
        }
    }

    #[test]
    fn m49b_quick_chat_retired_ime_and_scroll_do_not_replay_into_neighbor() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut guard = RootFence::default();
        guard.observe(1, true);
        assert!(!guard.accept_local(1, true));
        assert!(guard.accept_local(2, false));
        guard.nav = Some((2, 2, osk::OskInput { confirm: true, ..Default::default() }));
        guard.observe_preedit_back(2);
        assert!(guard.nav.is_none() && guard.preedit_back_wait);
        guard.observe(2, false);
        assert!(guard.draining && guard.blocked(2));

        let stale = vec![
            egui::Event::Text("old text".into()),
            egui::Event::Paste("old paste".into()),
            egui::Event::Ime(egui::ImeEvent::Commit("old composition".into())),
            egui::Event::Copy,
            egui::Event::Cut,
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -48.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerMoved(pos2(30.0, 40.0)),
        ];
        let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            ctx.input_mut(|i| {
                i.events = stale.clone();
                i.raw.events = stale.clone();
                i.smooth_scroll_delta = vec2(0.0, -48.0);
            });
            // A held confirm or old release frame cannot open the adjacent field.
            assert!(!guard.accept_local(3, false));
            discard_private_events(ctx);
            discard_retired_scroll(ctx);
            ctx.input(|i| {
                for events in [&i.events, &i.raw.events] {
                    assert_eq!(events.len(), 1);
                    assert!(matches!(events[0], egui::Event::PointerMoved(_)));
                }
                assert_eq!(i.smooth_scroll_delta, egui::Vec2::ZERO);
            });
            assert!(guard.blocked(3) && guard.nav.is_none());
        });
        textures.finish(&mut output);
        guard.observe(4, false);
        assert!(!guard.accept_local(4, true) && guard.blocked(4));
        guard.observe(5, false);
        assert!(!guard.blocked(5));
        // Fresh ownership still needs its own opening neutral frame.
        guard.observe(5, true);
        assert!(!guard.accept_local(5, false));
        assert!(!guard.accept_local(6, true));
        assert!(guard.accept_local(7, false));
    }

    #[test]
    fn m56k_cancel_then_reopen_neighbor_requires_new_confirm_and_discards_old_text() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut guard = RootFence::default();
        guard.observe(20, true);
        assert!(!guard.accept_local(20, true));
        assert!(guard.accept_local(21, false));
        guard.nav = Some((21, 0, osk::OskInput { confirm: true, ..Default::default() }));
        guard.confirm_down = true;
        guard.observe(21, false);
        assert!(guard.draining && guard.nav.is_none());
        // A neighbor is offered before the old physical release arrives.
        guard.observe(21, true);
        assert!(guard.neutral_required && guard.nav.is_none());
        let stale = vec![
            egui::Event::Text("合成旧草稿".into()),
            egui::Event::Ime(egui::ImeEvent::Commit("old composition".into())),
            egui::Event::Paste("old synthetic paste".into()),
        ];
        let mut out = ctx.run_ui(egui::RawInput { focused:true, ..Default::default() }, |ui| {
            ui.ctx().input_mut(|i| { i.events=stale.clone(); i.raw.events=stale.clone(); });
            assert!(!guard.accept_local(22, !guard.confirm_down && neutral(ui.ctx(), &[])));
            discard_private_events(ui.ctx());
            ui.ctx().input(|i| assert!(i.events.is_empty() && i.raw.events.is_empty()));
        });
        textures.finish(&mut out);
        assert!(guard.neutral_required && guard.nav.is_none());
        guard.confirm_down=false;
        assert!(!guard.accept_local(23, true));
        assert!(!guard.accept_local(23, false), "release frame cannot open or submit on a second pass");
        assert!(guard.accept_local(24, false));
        let fresh=vec![egui::Event::Text("新しい e\u{301}".into())];
        let mut out=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui|{
            ui.ctx().input_mut(|i| {i.events=fresh.clone();i.raw.events=fresh.clone();});
            assert!(guard.accept_local(24,false));
            ui.ctx().input(|i| assert_eq!(i.events,fresh));
        });
        textures.finish(&mut out);
    }
}
