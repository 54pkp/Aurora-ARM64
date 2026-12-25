//! Measured centered option sheets for controller, compatibility and settings. IDs and labels come from
//! the live caller, not from a captured game, user or tool installation.
use super::{gap5_geometry::{self, Menu}, primitives::{self, SpDropdownOutcome}};
use crate::bigpicture::{BigPicture, focus::{Focus, Place}, paint};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Ui, pos2, vec2};
use ui::{icons, widgets as w};

pub(crate) fn unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    if !bp.is_steam_skin() || bp.in_game() { return None; }
    let a = bp.settings.ensure_accessibility_loaded();
    if a.high_contrast || a.ui_text_scale_pct > 100 { return None; }
    let u = super::gap14::reference(view, ui.ctx().pixels_per_point(), scale, true)?
        .min(view.width()/752.0).min(view.height()/178.0);
    (u*91.0 >= paint::MIN_HIT_TARGET_PX).then_some(u)
}

/// The Gap4 sheet and controller board share the narrower SteamOS 16:9 profile.
/// In particular, a live contrast override or enlarged accessibility text uses the old UI.
pub(crate) fn gap4_unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    let u = unit(bp, ui, view, scale)?;
    let screen = ui.ctx().content_rect();
    let live_contrast = ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    (!live_contrast && bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100
        && screen.is_finite() && screen.width() >= 760.0*u && screen.height() >= 420.0*u).then_some(u)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn show(ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32) -> SpDropdownOutcome {
    if options.is_empty() || !primitives::rect_is_finite(screen) { return SpDropdownOutcome::Cancelled; }
    let n = options.len();
    let heights: Vec<_> = (0..n).map(|i| menu.height(i,n) * unit).collect();
    let total: f32 = heights.iter().sum();
    let available = screen.height() - 16.0 * unit;
    let card = Rect::from_center_size(screen.center(),vec2(menu.width() * unit,total.min(available).max(1.0)));
    let shell = primitives::sp_modal_shell(ui,screen,card,1.0,None,scale);
    let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(card));
    p.rect_filled(card,CornerRadius::ZERO,Color32::from_rgb(35,38,46));
    let row_id = |i: usize| id.with(i);
    let active = focus.current.and_then(|cur| (0..n).find(|&i| row_id(i) == cur))
        .unwrap_or_else(|| selected.filter(|&i| i < n).unwrap_or(0));
    focus.current = Some(row_id(active));
    let key = id.with("scroll");
    let last = ui.ctx().data(|d| d.get_temp::<(usize, f32)>(key));
    let above: f32 = heights[..active].iter().sum();
    let wheel = ui.input(|i| if i.pointer.hover_pos().is_some_and(|pt| card.contains(pt)) { i.smooth_scroll_delta.y } else { 0.0 });
    let offset = gap5_geometry::scroll(last,active,above,above + heights[active],card.height(),total,wheel);
    let mut y = card.top() - offset;
    let mut picked = None;
    for (i,(label,h)) in options.iter().zip(heights).enumerate() {
        let rect = Rect::from_min_size(pos2(card.left(),y),vec2(card.width(),h)); y += h;
        let hit = focus.item(ui,row_id(i),rect,card,Place::Page);
        if !rect.intersects(card) { continue; }
        if hit.activated { picked = Some(i); }
        let focused = hit.focused;
        let current = selected == Some(i);
        if focused { focus.hide_ring(); p.rect_filled(rect,0,Color32::WHITE); }
        else if current { p.rect_filled(rect,0,Color32::from_rgb(61,68,80)); }
        let ink = if focused { Color32::from_rgb(14,20,27) } else { Color32::from_rgb(220,222,223) };
        let pad = 28.0 * unit;
        let text_x = if menu == Menu::Gyro && i > 0 && i+1 < n { 99.0 * unit } else { pad };
        paint::line(&p,pos2(rect.left()+text_x,rect.center().y),Align2::LEFT_CENTER,label,
            w::font_medium(30.0*unit),ink,(rect.width()-text_x-pad-38.0*unit).max(1.0));
        if current { p.text(pos2(rect.right()-pad,rect.center().y),Align2::RIGHT_CENTER,icons::CHECK,w::font(24.0*unit),ink); }
    }
    let closed = shell.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape));
    if picked.is_some() || closed { ui.ctx().data_mut(|d| d.remove::<(usize,f32)>(key)); }
    else { ui.ctx().data_mut(|d| d.insert_temp(key,(active,offset))); }
    if closed { SpDropdownOutcome::Cancelled } else if let Some(i) = picked { SpDropdownOutcome::Selected(i) }
    else { SpDropdownOutcome::Open }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w194_picker_opens_on_saved_tool_and_accepts_only_explicit_input() {
        let ctx=egui::Context::default();
        let mut focus=Focus::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920.,1080.));
        let key=Id::unique(("fixture-picker",7u32));
        let rows=["Auto","Tool A","Tool B","Cancel"];
        let mut frame=|active:Option<usize>,press:bool,events:Vec<egui::Event>| {
            let mut result=SpDropdownOutcome::Open;
            let mut frame_output=ctx.run_ui(egui::RawInput { screen_rect:Some(screen),events,..Default::default() }, |ui| {
                if let Some(i)=active { focus.current=Some(key.with(i)); }
                focus.begin(ui,None,press);
                result=show(ui,&mut focus,screen,key,Menu::Proton,&rows,Some(1),1.,1.8);
            });
            frame_output.textures_delta.clear();
            (result,focus.current)
        };
        assert_eq!(frame(None,false,vec![]),(SpDropdownOutcome::Open,Some(key.with(1usize))));
        assert_eq!(frame(Some(2),true,vec![]).0,SpDropdownOutcome::Selected(2));
        let escape=egui::Event::Key {key:egui::Key::Escape,physical_key:None,pressed:true,
            repeat:false,modifiers:egui::Modifiers::NONE};
        assert_eq!(frame(None,false,vec![escape]).0,SpDropdownOutcome::Cancelled);
    }
}
