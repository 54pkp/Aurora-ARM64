//! Read-only public Points Shop reward detail. No purchase/redeem commands.
use super::{fmt_points, kind_name, shop_url};
use egui::{Align, CornerRadius, Rect, Ui, vec2};
use i18n::t;
use store::points::{RewardItem,RewardKey,class};
use ui::{Theme,icons,widgets as w};

pub(super) struct Preview {
    pub(super) item: RewardItem,
    pub(super) generation: u64,
    pub(super) armed: bool,
    pub(super) external_focused: bool,
    needs_reveal: bool,
    last_paint: Option<(u64,Option<Rect>,Option<Rect>)>,
}
impl Preview {
    pub(super) fn new(item: &RewardItem,generation:u64)->Option<Self>{
        item.key()?;
        Some(Self{item:item.clone(),generation,armed:false,external_focused:false,needs_reveal:true,last_paint:None})
    }
    pub(super) fn key(&self)->RewardKey {self.item.key().expect("validated definition")}
    pub(super) fn current(&self,generation:u64,items:&[&RewardItem])->bool{
        self.generation==generation && items.iter().any(|item|**item==self.item)
    }
}

pub(super) enum Choice { Stay, Back, OpenShop(String) }

pub(super) fn price(item:&RewardItem)->String {
    item.cost.map(fmt_points).unwrap_or_else(||t!("Unknown").to_owned())
}

pub(super) fn show(ui:&mut Ui,t:&Theme,preview:&mut Preview,back:bool,confirm:bool,
    horizontal:Option<i8>,active:bool,neutral:bool)->Choice
{
    if back&&active {return Choice::Back;}
    // Opening a reward may be the end of a press or touch. A neutral actual
    // paint arms a *later* action; duplicate/discarded passes do not erase
    // the last real witness or certify a hidden/relocated control.
    let frame=ui.ctx().cumulative_frame_nr();
    let prior=preview.last_paint.filter(|(old,..)|old.checked_add(1)==Some(frame));
    let armed=preview.armed && active && prior.is_some();
    if active{preview.armed=armed||neutral;}
    if armed && horizontal.is_some(){preview.external_focused=horizontal==Some(1);}
    let item=&preview.item;
    let key=preview.key();
    let mut choice=Choice::Stay;
    ui.push_id(("points-read-only-detail",preview.generation,key),|ui|{
        ui.horizontal_wrapped(|ui|{
            ui.add_enabled_ui(armed,|ui|{
                let back=w::button(ui,t,Some(icons::BACK),t!("Back"),w::Kind::Secondary,w::Size::Md);
                if preview.needs_reveal&&active{
                    back.scroll_to_me(Some(Align::Min));
                    preview.needs_reveal=false;
                }
                let open=w::button(ui,t,Some(icons::EXTERNAL),t!("Open the Points Shop"),w::Kind::Secondary,w::Size::Md);
                if horizontal.is_none(){
                    if back.has_focus(){preview.external_focused=false;}
                    if open.has_focus(){preview.external_focused=true;}
                }
                let stable_back=armed&&ui.clip_rect().contains_rect(back.rect)
                    &&prior.is_some_and(|(_,old,_)|old==Some(back.rect));
                let stable_open=armed&&ui.clip_rect().contains_rect(open.rect)
                    &&prior.is_some_and(|(_,_,old)|old==Some(open.rect));
                if stable_back&&(back.clicked()||(confirm&&!preview.external_focused&&horizontal.is_none())){
                    choice=Choice::Back;
                }else if stable_open&&(open.clicked()||(confirm&&preview.external_focused&&horizontal.is_none())){
                    // Known catalog/category/game page, never an invented
                    // single-definition URL or a purchase operation.
                    choice=Choice::OpenShop(shop_url(item));
                }
                if active{
                    preview.last_paint=Some((frame,ui.clip_rect().contains_rect(back.rect).then_some(back.rect),ui.clip_rect().contains_rect(open.rect).then_some(open.rect)));
                }
                if preview.external_focused && horizontal.is_some(){open.request_focus();}
                if !preview.external_focused && horizontal.is_some(){back.request_focus();}
            });
        });
        ui.add_space(12.0);
        ui.heading(w::text_bold(&item.name,24.0,t.text));
        ui.label(w::text(kind_name(item.class),15.0,t.text_dim));
        ui.label(w::text_semibold(format!("{}  {} {}",icons::SPARKLE,price(item),t!("points")),17.0,t.accent));
        ui.add_space(8.0);
        let width=ui.available_width().max(1.0).min(520.0);
        let ratio=if item.class==class::STARTUP_MOVIE {9.0/16.0} else {0.78};
        let (rect,_)=ui.allocate_exact_size(vec2(width,(width*ratio).max(1.0)),egui::Sense::hover());
        if item.image.is_empty() || !w::paint_cover(ui,rect,&item.image,CornerRadius::same(4)){
            if item.image.is_empty(){w::placeholder(ui,t,rect,&item.name,CornerRadius::same(4));}
            else{w::skeleton(ui,t,rect,CornerRadius::same(4));}
        }
        if item.animated || !item.movie_webm.is_empty() || !item.movie_mp4.is_empty(){
            ui.label(w::text(t!("Animated"),13.0,t.text_dim));
        }
        if !item.movie_webm.is_empty() || !item.movie_mp4.is_empty(){
            // Metadata only; no autoplay, decoder, saved media or purchase.
            let formats=match (!item.movie_webm.is_empty(),!item.movie_mp4.is_empty()){
                (true,true)=>"WebM / MP4",(true,false)=>"WebM",(false,true)=>"MP4",_=>"",
            };
            ui.label(w::text(format!("{}: {formats}",t!("Video")),13.0,t.text_dim));
        }
        if !item.description.is_empty(){
            ui.add_space(10.0);
            ui.add(egui::Label::new(w::text(&item.description,15.0,t.text)).wrap().selectable(false));
        }
        ui.label(w::text(format!("{}: {}",t!("Item"),key.defid),12.0,t.text_dim));
    });
    choice
}

#[cfg(test)]
#[test]
fn w49_reward_preview_retires_on_missing_definition_or_changed_quote() {
    let mut item=RewardItem{defid:11,app_id:440,class:class::STARTUP_MOVIE,cost:Some(500),..Default::default()};
    let p=Preview::new(&item,4).unwrap();
    let other=RewardItem{defid:12,..item.clone()};
    assert!(p.current(4,&[&item,&other]));
    assert!(!p.current(4,&[&other]));
    assert!(!p.current(5,&[&item]));
    item.cost=Some(0);
    assert!(!p.current(4,&[&item]));
    assert_eq!(price(&item),"0");
    item.cost=None;
    assert_eq!(price(&item),t!("Unknown"));
    assert!(Preview::new(&RewardItem::default(),1).is_none());
}
