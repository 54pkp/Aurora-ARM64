//! Read-only Points Shop reward detail. No purchase/redeem commands.
use super::{fmt_points, kind_name, shop_url};
use egui::{Align, Align2, CornerRadius, Rect, Ui, vec2};
use i18n::t;
use model::PointRewardReadback;
use store::points::{RewardItem,RewardKey,SaleWindow,class};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RewardArt {
    Unavailable,
    Loading,
    Ready,
    Failed,
}

pub(super) fn is_customization_reward(item: &RewardItem) -> bool {
    matches!(item.class, class::KEYBOARD | class::STARTUP_MOVIE | class::AVATAR)
}

fn full_art_reward(item: &RewardItem) -> bool {
    matches!(item.class, class::BACKGROUND | class::MINI_BACKGROUND | class::AVATAR_FRAME)
}

// Ask the loader for this listing's current source only. Never retain a
// texture, an animation result, or the prior listing's fallback in the view.
fn current_art(
    item: &RewardItem,
    allow_animation: bool,
    paint: impl FnOnce(&str, bool) -> w::ImageState,
) -> RewardArt {
    if item.image.is_empty() {
        return RewardArt::Unavailable;
    }
    match paint(&item.image, allow_animation && item.animated) {
        w::ImageState::Loading => RewardArt::Loading,
        w::ImageState::Ready => RewardArt::Ready,
        // A supplied source permanently failed; this is not a listing
        // without artwork, nor evidence about the item's ownership.
        w::ImageState::Missing => RewardArt::Failed,
    }
}

fn paint_art_status(ui: &Ui, t: &Theme, rect: Rect, radius: CornerRadius, label: &str) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, radius, t.surface_hover);
    if rect.width() > 16.0 && rect.height() > 16.0 {
        let galley = painter.layout(label.to_owned(), w::font_semibold(12.5), t.text_dim, rect.width() - 8.0);
        painter.galley(rect.center() - galley.size() / 2.0, galley, t.text_dim);
    }
}

pub(super) fn paint_art(
    ui: &Ui, t: &Theme, rect: Rect, item: &RewardItem, allow_animation: bool, detail: bool,
) {
    let radius = CornerRadius::same(4);
    if !ui.is_rect_visible(rect) {
        return;
    }
    let state = current_art(item, allow_animation, |url, animated| {
        // The existing bounded decoder handles supported image formats.
        // Video metadata is not passed to it; the listed poster is enough.
        if detail && full_art_reward(item) {
            if animated && w::paint_contain_animated(ui, rect, url, Align2::CENTER_CENTER, 15.0) {
                w::ImageState::Ready
            } else {
                w::paint_contain_state(ui, rect, url, Align2::CENTER_CENTER)
            }
        } else if animated && w::paint_cover_animated(ui, rect, url, radius, 15.0) {
            w::ImageState::Ready
        } else {
            w::paint_cover_state(ui, rect, url, radius)
        }
    });
    match state {
        RewardArt::Ready => {}
        RewardArt::Loading => w::skeleton(ui, t, rect, radius),
        RewardArt::Unavailable | RewardArt::Failed if !is_customization_reward(item) && !(detail && full_art_reward(item)) => {
            w::placeholder(ui, t, rect, if detail { t!("Preview unavailable") } else { &item.name }, radius);
        }
        RewardArt::Unavailable => paint_art_status(ui, t, rect, radius, t!("Preview unavailable")),
        RewardArt::Failed => paint_art_status(
            ui, t, rect, radius, &format!("{}: {}", t!("Preview"), t!("Failed")),
        ),
    }
}

pub(super) fn price(item:&RewardItem)->String {
    item.cost.map(fmt_points).unwrap_or_else(||if item.quote_invalid {t!("Invalid price")}else{t!("Unknown")}.to_owned())
}

pub(super) fn sale_window_label(item:&RewardItem, now:Option<u64>)->Option<&'static str>{
    match item.sale_window_at(now) {
        SaleWindow::Ended=>Some(t!("Sale ended")),
        SaleWindow::NotStarted=>Some(t!("Not yet available")),
        SaleWindow::Unknown=>None,
    }
}

pub(super) fn show(ui:&mut Ui,t:&Theme,preview:&mut Preview,back:bool,confirm:bool,
    horizontal:Option<i8>,active:bool,neutral:bool,readback:PointRewardReadback,now:Option<u64>)->Choice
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
        if let Some(status)=sale_window_label(item,now){ui.label(w::text(status,13.0,t.text_dim));}
        ui.add_space(8.0);
        let width=ui.available_width().max(1.0).min(520.0);
        let ratio=if item.class==class::STARTUP_MOVIE {9.0/16.0} else if full_art_reward(item) {1.0} else {0.78};
        let (rect,_)=ui.allocate_exact_size(vec2(width,(width*ratio).max(1.0)),egui::Sense::hover());
        paint_art(ui, t, rect, item, active, true);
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
        // Only current authenticated evidence may lift Unknown. Even a
        // verified owned/equipped item does not prove purchase eligibility.
        let status = match readback {
            PointRewardReadback::Unknown => t!("Ownership and eligibility are not verified here"),
            PointRewardReadback::Owned => t!("Owned. Eligibility is not verified here"),
            PointRewardReadback::Equipped => t!("Owned and equipped in the last verified profile read"),
        };
        ui.label(w::text(status,12.0,t.text_dim));
        ui.label(w::text(format!("{}: {}",t!("Item"),key.defid),12.0,t.text_dim));
    });
    choice
}

#[cfg(test)]
#[test]
fn w52_reward_art_switch_queries_only_current_source_even_when_old_is_ready() {
    use std::cell::RefCell;
    use w::ImageState::{Loading, Missing, Ready};
    let a = RewardItem { defid: 41, image: "fixture://reward-a".into(), animated: true, ..Default::default() };
    let b = RewardItem { defid: 42, image: "fixture://reward-b".into(), movie_webm: "fixture://video-b".into(),
        animated: true, ..Default::default() };
    let missing = RewardItem { defid: 43, image: String::new(), ..b.clone() };
    let reads = RefCell::new(Vec::new());
    let ready_b = std::cell::Cell::new(Loading);
    let paint = |url: &str, play| {
        reads.borrow_mut().push((url.to_owned(), play));
        if url == "fixture://reward-a" { Ready } else { ready_b.get() }
    };
    assert_eq!(current_art(&a, true, paint), RewardArt::Ready);
    assert_eq!(current_art(&b, true, paint), RewardArt::Loading, "A's ready image cannot become B's poster");
    ready_b.set(Missing);
    assert_eq!(current_art(&b, true, paint), RewardArt::Failed, "failed B must settle without falling back to A");
    assert_eq!(current_art(&missing, true, paint), RewardArt::Unavailable, "a video URL is not an image fallback");
    ready_b.set(Ready);
    assert_eq!(current_art(&b, false, paint), RewardArt::Ready);
    assert_eq!(reads.into_inner(), [
        ("fixture://reward-a".to_owned(), true),
        ("fixture://reward-b".to_owned(), true),
        ("fixture://reward-b".to_owned(), true),
        ("fixture://reward-b".to_owned(), false),
    ]);
}

#[cfg(test)]
#[test]
fn w53_customization_art_no_source_loading_failure_and_reentry_are_distinct() {
    for class in [class::KEYBOARD, class::STARTUP_MOVIE, class::AVATAR, class::BACKGROUND, class::MINI_BACKGROUND, class::AVATAR_FRAME] {
        let mut item = RewardItem { defid: 4, class, animated: true, ..Default::default() };
        assert!(is_customization_reward(&item) || full_art_reward(&item));
        assert_eq!(
            current_art(&item, true, |_, _| panic!("no source must not hit the loader")),
            RewardArt::Unavailable,
        );
        item.image = "fixture://this-item".into();
        for (input, expected) in [
            (w::ImageState::Loading, RewardArt::Loading),
            (w::ImageState::Missing, RewardArt::Failed),
            (w::ImageState::Ready, RewardArt::Ready),
        ] {
            assert_eq!(current_art(&item, true, |url, animated| {
                assert_eq!(url, "fixture://this-item");
                assert!(animated);
                input
            }), expected);
        }
        // The newly opened listing has its own state, not the ready result above.
        item.image = "fixture://other-item".into();
        assert_eq!(current_art(&item, false, |url, animated| {
            assert_eq!(url, "fixture://other-item");
            assert!(!animated);
            w::ImageState::Loading
        }), RewardArt::Loading);
    }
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
    item.quote_invalid=true;
    assert_eq!(price(&item),t!("Invalid price"));
    item.available_start=Some(100);item.available_end=Some(200);
    let current=Preview::new(&item,4).unwrap();
    assert_eq!(sale_window_label(&item,Some(99)),Some(t!("Not yet available")));
    assert_eq!(sale_window_label(&item,Some(100)),None);
    assert_eq!(sale_window_label(&item,Some(200)),Some(t!("Sale ended")));
    assert_eq!(sale_window_label(&item,None),None);
    item.available_end=Some(300);
    assert!(!current.current(4,&[&item]),"old window is not the current definition");
    assert!(Preview::new(&RewardItem::default(),1).is_none());
}

#[test]
fn w53_points_full_art_contains_marked_pixels_and_grid_still_crops() {
    use egui::{Color32,ColorImage,Pos2,TextureOptions,load::{SizedTexture,TexturePoll,LoadError}};
    struct Fixture { background:SizedTexture, frame:SizedTexture }
    impl egui::load::TextureLoader for Fixture {
        fn id(&self)->&str{"w53-points-full-art"}
        fn load(&self,_:&egui::Context,uri:&str,_:TextureOptions,_:egui::load::SizeHint)->egui::load::TextureLoadResult{
            if uri.starts_with("fixture://w53-background") {Ok(TexturePoll::Ready{texture:self.background})}
            else if uri.starts_with("fixture://w53-frame") {Ok(TexturePoll::Ready{texture:self.frame})}
            else if uri.starts_with("fixture://w53-pending") {Ok(TexturePoll::Pending{size:None})}
            else {Err(LoadError::NotSupported)}
        }
        fn forget(&self,_:&str){}
        fn forget_all(&self){}
        fn byte_size(&self)->usize{0}
    }
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let mut wide=ColorImage::filled([16,9],Color32::GRAY);
    for (index,color) in [(0,Color32::RED),(15,Color32::GREEN),(128,Color32::BLUE),(143,Color32::YELLOW)] {
        wide.pixels[index]=color;
    }
    let mut border=ColorImage::filled([8,8],Color32::TRANSPARENT);
    for (index,color) in [(0,Color32::RED),(7,Color32::GREEN),(56,Color32::BLUE),(63,Color32::YELLOW)] {
        border.pixels[index]=color;
    }
    let wide_tex=ctx.load_texture("synthetic wide corners",wide.clone(),TextureOptions::NEAREST);
    let frame_tex=ctx.load_texture("synthetic frame corners",border.clone(),TextureOptions::NEAREST);
    ctx.add_texture_loader(std::sync::Arc::new(Fixture{
        background:SizedTexture::from_handle(&wide_tex),frame:SizedTexture::from_handle(&frame_tex),
    }));
    let mut textures=crate::test_textures::FrameTextures::default();
    let theme=Theme::default();
    let box_rect=Rect::from_min_size(egui::pos2(20.0,20.0),vec2(260.0,260.0));
    let screen=Rect::from_min_size(Pos2::ZERO,vec2(400.0,400.0));
    for (class,source,detail,animated,expected) in [
        (class::BACKGROUND,"fixture://w53-background",true,false,Some(wide_tex.id())),
        (class::BACKGROUND,"fixture://w53-background",false,false,Some(wide_tex.id())),
        (class::MINI_BACKGROUND,"fixture://w53-background",true,true,Some(wide_tex.id())),
        (class::AVATAR_FRAME,"fixture://w53-frame",true,false,Some(frame_tex.id())),
        (class::BACKGROUND,"fixture://w53-pending",true,false,None),
        (class::BACKGROUND,"fixture://w53-failed",true,false,None),
        (class::BACKGROUND,"",true,false,None),
        (class::BACKGROUND,"fixture://w53-background",true,false,Some(wide_tex.id())),
    ]{
        let item=RewardItem{defid:42,class,image:source.into(),animated,..Default::default()};
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|
            paint_art(ui,&theme,box_rect,&item,true,detail));
        textures.with_frame(&mut out,|resident,output|{
            let meshes=ctx.tessellate(output.shapes.clone(),output.pixels_per_point);
            let images=meshes.iter().filter_map(|p|match &p.primitive{
                egui::epaint::Primitive::Mesh(m) if m.texture_id==wide_tex.id()||m.texture_id==frame_tex.id()=>Some(m),
                _=>None,
            }).collect::<Vec<_>>();
            assert_eq!(!images.is_empty(),expected.is_some(),"pending/missing must not reuse old texture");
            if let Some(id)=expected {
                assert!(images.iter().all(|m|m.texture_id==id));
                let vertices=images.iter().flat_map(|m|m.vertices.iter()).collect::<Vec<_>>();
                let min_x=vertices.iter().map(|v|v.uv.x).fold(f32::INFINITY,f32::min);
                let max_x=vertices.iter().map(|v|v.uv.x).fold(f32::NEG_INFINITY,f32::max);
                let min_y=vertices.iter().map(|v|v.uv.y).fold(f32::INFINITY,f32::min);
                let max_y=vertices.iter().map(|v|v.uv.y).fold(f32::NEG_INFINITY,f32::max);
                let image=resident.image(id).expect("actual managed texture");
                if detail {
                    assert!((min_x.abs()+min_y.abs()+(max_x-1.0).abs()+(max_y-1.0).abs())<0.001);
                    let bounds=vertices.iter().fold(Rect::NOTHING,|r,v|r.union(Rect::from_min_max(v.pos,v.pos)));
                    let ratio=if id==wide_tex.id(){16.0/9.0}else{1.0};
                    assert!((bounds.width()/bounds.height()-ratio).abs()<0.025);
                    assert_eq!(image.pixels,if id==wide_tex.id(){wide.pixels.clone()}else{border.pixels.clone()});
                }else {
                    assert!(min_x>0.1&&max_x<0.9&&min_y.abs()<0.01&&(max_y-1.0).abs()<0.01);
                }
            }
        });
    }
    // Fully clipped artwork never requests the fixture.
    let item=RewardItem{class:class::BACKGROUND,image:"fixture://w53-background".into(),..Default::default()};
    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|
        paint_art(ui,&theme,box_rect.translate(vec2(1000.0,0.0)),&item,true,true));
    textures.with_frame(&mut out,|_,output|assert!(!ctx.tessellate(output.shapes.clone(),output.pixels_per_point).iter().any(|p|
        matches!(&p.primitive,egui::epaint::Primitive::Mesh(m) if m.texture_id==wide_tex.id()))));
    // No source, loading, invalid source have separate actual UI statuses;
    // pure source state assertions above are also retained.
}

#[test]
fn w53_points_contained_animation_reentry_uses_current_decoded_frames(){
    use egui::{Color32,Pos2};
    let ctx=egui::Context::default();ui::install_fonts(&ctx);
    let mut textures=crate::test_textures::FrameTextures::default();
    let theme=Theme::default();
    let mut gif=Vec::new();
    {
        let mut encoder=image::codecs::gif::GifEncoder::new(&mut gif);
        encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        for color in [[255,0,0,255],[0,0,255,255]]{
            let mut image=image::RgbaImage::from_pixel(16,9,image::Rgba(color));
            image.put_pixel(15,8,image::Rgba([0,255,0,255]));
            encoder.encode_frame(image::Frame::from_parts(image,0,0,image::Delay::from_numer_denom_ms(150,1))).unwrap();
        }
    }
    let url="bytes://w53-contained-fixture.gif";ctx.include_bytes(url,gif);
    let item=RewardItem{class:class::BACKGROUND,image:url.into(),animated:true,..Default::default()};
    let screen=Rect::from_min_size(Pos2::ZERO,vec2(400.0,400.0));
    let rect=Rect::from_min_size(egui::pos2(20.0,20.0),vec2(260.0,260.0));
    let mut time=0.0;
    for stage in 0..2{
        let mut seen=false;
        for _ in 0..150{
            time+=0.08;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),..Default::default()},|ui|
                paint_art(ui,&theme,rect,&item,true,true));
            textures.with_frame(&mut out,|resident,output|{
                for p in ctx.tessellate(output.shapes.clone(),output.pixels_per_point){
                    if let egui::epaint::Primitive::Mesh(m)=p.primitive
                        && let Some(img)=resident.image(m.texture_id)
                        && img.size==[16,9] {
                        let c=img.pixels[0];
                        assert!(c==Color32::RED||c==Color32::BLUE);
                        assert_eq!(img.pixels[143],Color32::GREEN);
                        assert!(m.vertices.iter().any(|v|v.uv==Pos2::ZERO)&&m.vertices.iter().any(|v|v.uv==egui::pos2(1.0,1.0)));
                        seen=true;
                    }
                }
            });
            if seen {break;}
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(seen,"actual synthetic GIF decoder and contain paint, stage {stage}");
        // Leave the page and consume its empty frames too.
        for _ in 0..3{
            time+=0.2;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),..Default::default()},|_|{});
            textures.finish(&mut out);
        }
    }
}
