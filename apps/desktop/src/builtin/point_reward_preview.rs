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
    matches!(item.class, class::BACKGROUND | class::MINI_BACKGROUND | class::AVATAR_FRAME | class::AVATAR)
}

// Only this definition can supply candidates. Never retain a prior listing's
// texture or promote the small image while its preferred candidate is pending.
fn current_art(
    item: &RewardItem,
    allow_animation: bool,
    mut paint: impl FnMut(&str, bool) -> w::ImageState,
) -> RewardArt {
    let mut result = RewardArt::Unavailable;
    let fallback = item.image_fallback.as_deref().filter(|&url| url != item.image);
    for url in std::iter::once(item.image.as_str()).chain(fallback).filter(|url| !url.is_empty()) {
        // The shared bounded decoder recognizes animations from bytes. An
        // omitted wire hint need not prevent a visible detail from playing.
        match paint(url, allow_animation) {
            w::ImageState::Ready => return RewardArt::Ready,
            w::ImageState::Loading => return RewardArt::Loading,
            w::ImageState::Missing => result = RewardArt::Failed,
        }
    }
    result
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
            if animated {
                w::paint_contain_animated_state(ui, rect, url, Align2::CENTER_CENTER, 15.0)
            } else {
                w::paint_contain_state(ui, rect, url, Align2::CENTER_CENTER)
            }
        } else if animated {
            w::paint_cover_animated_state(ui, rect, url, radius, 15.0)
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
                if armed && preview.external_focused && horizontal.is_some(){open.request_focus();}
                if armed && !preview.external_focused && horizontal.is_some(){back.request_focus();}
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
    let a = RewardItem { defid: 41, image: "fixture://reward-a".into(),
        image_fallback: Some("fixture://small-a".into()), animated: true, ..Default::default() };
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
    let mut small = b.clone();
    small.image_fallback = Some("fixture://small-b".into());
    let mut urls = Vec::new();
    let result = current_art(&small, false, |url, play| {
        assert!(!play);
        urls.push(url.to_owned());
        if url == "fixture://small-b" { Ready } else { Missing }
    });
    assert_eq!(result, RewardArt::Ready);
    assert_eq!(urls, ["fixture://reward-b", "fixture://small-b"]);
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
    let new_small = RewardItem { image_fallback: Some("fixture://new-definition-small".into()), ..item.clone() };
    assert!(!p.current(4, &[&new_small]), "same key plus changed image candidates is a new definition");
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

#[cfg(test)]
fn assert_points_art_mesh(
    ctx: &egui::Context,
    ppp: f32,
    shape: &egui::epaint::RectShape,
    mesh: &egui::epaint::Mesh,
) {
    let brush = shape.brush.as_ref().expect("artwork has a real texture brush");
    assert_eq!(mesh.texture_id, brush.fill_texture_id);
    assert!(shape.stroke.is_empty());
    assert_eq!(shape.angle, 0.0);
    assert!(mesh.is_valid() && !mesh.indices.is_empty());
    let snap = shape
        .round_to_pixels
        .unwrap_or_else(|| ctx.tessellation_options(|o| o.round_rects_to_pixels));
    let rect = if snap { egui::emath::GuiRounding::round_to_pixels(shape.rect, ppp) } else { shape.rect };
    let uv = brush.uv;
    let mut bounds = Rect::NOTHING;
    let mut has_ink = false;
    for &index in &mesh.indices {
        let v = &mesh.vertices[index as usize];
        // egui's AA feather creates inset/outset vertices. UV must match
        // the affine mapping even on those vertices, not be clamped or
        // require a vertex to land exactly on the logical brush corners.
        let u = uv.left() + uv.width() * ((v.pos.x - rect.left()) / rect.width());
        let w = uv.top() + uv.height() * ((v.pos.y - rect.top()) / rect.height());
        assert!((v.uv.x - u).abs() + (v.uv.y - w).abs() < 0.0001);
        bounds.extend_with(v.pos);
        has_ink |= v.color == shape.fill;
    }
    assert!(has_ink, "a fringe-only mesh does not draw the artwork");
    let pixel = 1.0 / ppp;
    assert!(rect.expand(pixel).contains_rect(bounds));
    assert!(bounds.contains_rect(rect.shrink(pixel)), "the artwork spans its aperture");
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
        (class::AVATAR,"fixture://w53-background",true,false,Some(wide_tex.id())),
        (class::AVATAR,"fixture://w53-background",false,false,Some(wide_tex.id())),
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
                assert_eq!(images.len(), 1);
                let mut brushes = output.shapes.iter().filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| {
                        b.fill_texture_id == wide_tex.id() || b.fill_texture_id == frame_tex.id()
                    }) => Some(r),
                    _ => None,
                });
                let shape = brushes.next().expect("actual artwork brush");
                assert!(brushes.next().is_none());
                assert_eq!(shape.brush.as_ref().unwrap().fill_texture_id, id);
                assert_points_art_mesh(&ctx, output.pixels_per_point, shape, images[0]);
                let uv = shape.brush.as_ref().unwrap().uv;
                let image = resident.image(id).expect("actual managed texture");
                if detail {
                    assert_eq!(uv, Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)));
                    let bounds = shape.rect;
                    let ratio = if id == wide_tex.id() { 16.0 / 9.0 } else { 1.0 };
                    assert!((bounds.width() / bounds.height() - ratio).abs() < 0.025);
                    assert!(box_rect.expand(0.5 / output.pixels_per_point).contains_rect(bounds));
                    assert!(bounds.center().distance(box_rect.center()) <= 1.0 / output.pixels_per_point);
                    assert_eq!(image.pixels, if id == wide_tex.id() { wide.pixels.clone() } else { border.pixels.clone() });
                } else {
                    assert!(uv.left() > 0.1 && uv.right() < 0.9);
                    assert_eq!(uv.top(), 0.0);
                    assert_eq!(uv.bottom(), 1.0);
                    assert_eq!(shape.rect, egui::emath::GuiRounding::round_to_pixels(box_rect, output.pixels_per_point));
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
fn points_decode_fallback_exact_definition() {
    use egui::{Color32, ColorImage, Shape, TextureOptions, load::{LoadError, SizedTexture, TextureLoader, TexturePoll}};
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU8, Ordering::Relaxed}};

    const LARGE: &str = "bytes://points-41-large.png";
    const SMALL: &str = "bytes://points-41-small.png";
    const B: &str = "bytes://points-42-large.png";
    // Only delivery is synthetic. The small encoded PNG goes through the image
    // crate loader, managed texture, Points painter and tessellator as usual.
    struct Delivery {
        large: AtomicU8, small_missing: AtomicBool, late: SizedTexture,
        requests: Mutex<Vec<String>>,
    }
    impl TextureLoader for Delivery {
        fn id(&self) -> &str { "points-exact-definition-delivery" }
        fn load(&self, _: &egui::Context, url: &str, _: TextureOptions, _: egui::load::SizeHint) -> egui::load::TextureLoadResult {
            if [LARGE, SMALL, B].contains(&url) { self.requests.lock().unwrap().push(url.to_owned()); }
            match url {
                LARGE => match self.large.load(Relaxed) {
                    0 => Ok(TexturePoll::Pending { size: None }),
                    1 => Err(LoadError::Loading("HTTP 404".into())),
                    _ => Ok(TexturePoll::Ready { texture: self.late }),
                },
                SMALL if self.small_missing.load(Relaxed) => Err(LoadError::Loading("Artwork not in local cache".into())),
                B => Err(LoadError::Loading("Remote images unavailable in offline preview".into())),
                _ => Err(LoadError::NotSupported),
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }
    fn has(shape: &Shape, test: &impl Fn(&Shape) -> bool) -> bool {
        test(shape) || matches!(shape, Shape::Vec(parts) if parts.iter().any(|s| has(s, test)))
    }
    let mut encoded = std::io::Cursor::new(Vec::new());
    let png = image::RgbaImage::from_fn(16, 8, |x, _| image::Rgba(match x {
        0..=3 => [255, 0, 0, 255], 12..=15 => [0, 0, 255, 255], _ => [0, 255, 0, 255],
    }));
    image::DynamicImage::ImageRgba8(png).write_to(&mut encoded, image::ImageFormat::Png).unwrap();
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            egui_extras::install_image_loaders(&ctx); // production decoders, no HTTP/file loader
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.include_bytes(SMALL, encoded.get_ref().clone());
            let late = ctx.load_texture("late original A", ColorImage::filled([5, 5], Color32::YELLOW), TextureOptions::NEAREST);
            let delivery = Arc::new(Delivery { large: AtomicU8::new(0), small_missing: AtomicBool::new(false),
                late: SizedTexture::from_handle(&late), requests: Default::default() });
            ctx.add_texture_loader(delivery.clone());
            let a = RewardItem { defid: 41, app_id: 440, class: class::BACKGROUND,
                image: LARGE.into(), image_fallback: Some(SMALL.into()), ..Default::default() };
            let b = RewardItem { defid: 42, image: B.into(), image_fallback: None, ..a.clone() };
            let theme = Theme::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 420.0));
            let rect = Rect::from_min_size(egui::pos2(20.0, 20.0), vec2(256.0, 256.0));
            let label = format!("{}: {}", t!("Preview"), t!("Failed"));
            let offscreen = rect.translate(vec2(2000.0, 0.0));
            let mut clipped_result = None;
            let mut clipped = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                clipped_result = Some((w::paint_cover_animated_state(ui, offscreen, LARGE, CornerRadius::ZERO, 15.0),
                    w::paint_contain_animated_state(ui, offscreen, LARGE, Align2::CENTER_CENTER, 15.0),
                    w::paint_cover_animated(ui, offscreen, LARGE, CornerRadius::ZERO, 15.0),
                    w::paint_contain_animated(ui, offscreen, LARGE, Align2::CENTER_CENTER, 15.0)));
            });
            textures.finish(&mut clipped);
            assert_eq!(clipped_result, Some((w::ImageState::Loading, w::ImageState::Loading, true, true)));
            assert!(delivery.requests.lock().unwrap().is_empty(), "clipped artwork must not fetch a texture");
            let mut draw = |selected: Option<&RewardItem>, detail: bool, dpr: f32| {
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut out = ctx.run_ui(input, |ui| {
                    if let Some(item) = selected { paint_art(ui, &theme, rect, item, detail, detail); }
                });
                textures.with_frame(&mut out, |resident, out| {
                    let failed = out.shapes.iter().any(|s| has(&s.shape,
                        &|s| matches!(s, Shape::Text(t) if t.galley.text() == label)));
                    let mut small = false;
                    for p in ctx.tessellate(out.shapes.clone(), out.pixels_per_point) {
                        let egui::epaint::Primitive::Mesh(m) = p.primitive else { continue; };
                        assert_ne!(m.texture_id, late.id(), "late A must not be presented");
                        let Some(img) = resident.image(m.texture_id) else { continue; };
                        if img.size != [16, 8] { continue; }
                        assert!(out.shapes.iter().any(|s| has(&s.shape, &|s| match s {
                            Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == m.texture_id),
                            Shape::Mesh(mesh) => mesh.texture_id == m.texture_id, _ => false,
                        })), "actual image shape agrees with the tessellated texture");
                        let uv = m.vertices.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.uv, v.uv)));
                        let bounds = m.vertices.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.pos, v.pos)));
                        assert_eq!((img.pixels[0], img.pixels[7], img.pixels[127]), (Color32::RED, Color32::GREEN, Color32::BLUE));
                        let (left, right, ratio) = if detail { (0.0, 1.0, 2.0) } else { (0.25, 0.75, 1.0) };
                        assert!((uv.left() - left).abs() < 0.01 && (uv.right() - right).abs() < 0.01);
                        assert!(uv.top().abs() < 0.01 && (uv.bottom() - 1.0).abs() < 0.01);
                        assert!((bounds.width() / bounds.height() - ratio).abs() < 0.025);
                        small = true;
                    }
                    (small, failed)
                })
            };
            for dpr in [1.0, 1.42] {
                delivery.large.store(0, Relaxed);
                delivery.small_missing.store(false, Relaxed);
                delivery.requests.lock().unwrap().clear();
                assert_eq!(draw(Some(&a), false, dpr), (false, false));
                assert_eq!(draw(Some(&a), true, dpr), (false, false));
                let pending = delivery.requests.lock().unwrap().clone();
                assert!(pending.iter().any(|u| u == LARGE) && !pending.iter().any(|u| u == SMALL));
                delivery.large.store(1, Relaxed);
                for detail in [false, true] {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                    loop {
                        let (small, failed) = draw(Some(&a), detail, dpr);
                        assert!(!failed, "valid small PNG must decode");
                        if small { break; }
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                delivery.small_missing.store(true, Relaxed);
                assert_eq!(draw(Some(&a), true, dpr), (false, true), "both current images definitively failed");

                // A recognized GIF with invalid payload must not skip a live
                // decode ticket, but must eventually release the valid small.
                let mut broken = a.clone();
                broken.image = "bytes://points-41-broken.gif".into();
                ctx.include_bytes(broken.image.clone(), b"GIF89a".to_vec());
                delivery.small_missing.store(false, Relaxed);
                delivery.requests.lock().unwrap().clear();
                assert_eq!(draw(Some(&broken), true, dpr), (false, false), "worker admission is pending, not missing");
                assert!(!delivery.requests.lock().unwrap().iter().any(|u| u == SMALL));
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                loop {
                    let (small, failed) = draw(Some(&broken), true, dpr);
                    assert!(!failed);
                    if small { break; }
                    assert!(std::time::Instant::now() < deadline, "finished decode failure must advance to small");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }

                let mut points = super::Points::default();
                points.preview = Preview::new(&a, points.generation);
                assert!(!points.preview.as_ref().unwrap().current(points.generation, &[&b]));
                points.preview = Preview::new(&b, points.generation);
                delivery.large.store(2, Relaxed); // original A arrives after selecting B
                delivery.requests.lock().unwrap().clear();
                assert_eq!(draw(points.preview.as_ref().map(|p| &p.item), true, dpr), (false, true));
                assert!(delivery.requests.lock().unwrap().iter().all(|u| u == B));
                points.return_from_preview(b.key().unwrap(), &[&a, &b]);
                assert_eq!(draw(points.preview.as_ref().map(|p| &p.item), true, dpr), (false, false));
                points.preview = Preview::new(&b, points.generation);
                points.retire_context(true); // actual offline/connection retirement
                assert_eq!(draw(points.preview.as_ref().map(|p| &p.item), true, dpr), (false, false));
            }
        });
    }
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
    // Parser represents an absent/null animated hint as false; the actual
    // two decoded GIF frames, not wire metadata, determine what is painted.
    let item=RewardItem{class:class::BACKGROUND,image:url.into(),animated:false,..Default::default()};
    let screen=Rect::from_min_size(Pos2::ZERO,vec2(400.0,400.0));
    let rect=Rect::from_min_size(egui::pos2(20.0,20.0),vec2(260.0,260.0));
    let mut time=0.0;
    for stage in 0..2{
        let mut colors=Vec::new();
        let mut ids=Vec::new();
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
                        let mut brushes = output.shapes.iter().filter_map(|clipped| match &clipped.shape {
                            egui::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| b.fill_texture_id == m.texture_id) => Some(r),
                            _ => None,
                        });
                        let shape = brushes.next().expect("the current decoded frame has a real artwork brush");
                        assert!(brushes.next().is_none());
                        assert_eq!(shape.brush.as_ref().unwrap().uv, Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)));
                        assert!((shape.rect.width() / shape.rect.height() - 16.0 / 9.0).abs() < 0.025);
                        assert_points_art_mesh(&ctx, output.pixels_per_point, shape, &m);
                        if colors.last()!=Some(&c) { colors.push(c); }
                        if !ids.contains(&m.texture_id) { ids.push(m.texture_id); }
                    }
                }
            });
            if colors.len()>=2 {break;}
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(colors, [Color32::RED, Color32::BLUE],
            "both actual frames, beginning at frame zero on every entry, stage {stage}");
        // Leave the page and consume its empty frames too.
        for _ in 0..3{
            time+=0.2;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),..Default::default()},|_|{});
            textures.finish(&mut out);
        }
        assert!(ids.iter().all(|&id| textures.image(id).is_none() && ctx.tex_manager().read().meta(id).is_none()),
            "retiring the view releases the generation's actual uploads");
    }
}

#[test]
fn w53_points_detail_reentry_does_not_reuse_old_art_or_confirmation() {
    use egui::load::{LoadError, SizedTexture, TextureLoader, TexturePoll};
    use egui::{Color32, ColorImage, Pos2, Shape, TextureOptions};
    use std::sync::{Arc, Mutex};
    const A: &str = "bytes://points-reentry-a.png";
    const B: &str = "bytes://points-reentry-b.png";
    struct Art {
        calls: Mutex<Vec<String>>,
        a: SizedTexture,
    }
    impl TextureLoader for Art {
        fn id(&self) -> &str { "points-detail-reentry-art" }
        fn load(
            &self, _: &egui::Context, uri: &str, _: TextureOptions, _: egui::load::SizeHint,
        ) -> egui::load::TextureLoadResult {
            match uri {
                A | B => self.calls.lock().unwrap().push(uri.to_owned()),
                _ => return Err(LoadError::NotSupported),
            }
            match uri {
                A => Ok(TexturePoll::Ready { texture: self.a }),
                B => Err(LoadError::Loading("synthetic unavailable artwork".into())),
                _ => unreachable!(),
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }
    fn contains_art(s: &Shape, art: egui::TextureId) -> bool {
        match s {
            Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == art),
            Shape::Vec(parts) => parts.iter().any(|part| contains_art(part, art)),
            _ => false,
        }
    }
    let gui = egui::Context::default();
    ui::install_fonts(&gui);
    let image = gui.load_texture("synthetic A", ColorImage::filled([16, 8], Color32::RED), TextureOptions::NEAREST);
    let art = Arc::new(Art { calls: Default::default(), a: SizedTexture::from_handle(&image) });
    gui.add_texture_loader(art.clone());
    let mut textures = crate::test_textures::FrameTextures::default();
    let theme = Theme::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 700.0));
    let a = RewardItem { defid: 41, app_id: 440, class: class::BACKGROUND,
        name: "Synthetic A".into(), image: A.into(), ..Default::default() };
    let b = RewardItem { defid: 42, name: "Synthetic B".into(), image: B.into(), ..a.clone() };
    let mut paint = |preview: &mut Preview, back, confirm, horizontal, neutral| {
        let mut choice = Choice::Stay;
        art.calls.lock().unwrap().clear();
        let mut output = gui.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                choice = show(ui, &theme, preview, back, confirm, horizontal, true,
                    neutral, PointRewardReadback::Unknown, None);
            },
        );
        let painted_a = textures.with_frame(&mut output, |frame, output| {
            let painted = output.shapes.iter().any(|s| contains_art(&s.shape, image.id()));
            if painted {
                assert_eq!(frame.image(image.id()).unwrap().pixels[0], Color32::RED);
            }
            painted
        });
        let requested = art.calls.lock().unwrap().clone();
        (choice, painted_a, requested)
    };
    let mut first = Preview::new(&a, 7).unwrap();
    // Focus the external link in A before leaving. This makes the mixed
    // return/confirm event exercise the dangerous branch, not default Back.
    assert!(matches!(paint(&mut first, false, false, None, true), (Choice::Stay, true, _)));
    assert!(matches!(paint(&mut first, false, false, Some(1), false).0, Choice::Stay));
    assert!(first.external_focused);
    assert!(matches!(paint(&mut first, false, true, None, false).0, Choice::OpenShop(_)));
    let (choice, painted_a, requested) = paint(&mut first, true, true, None, false);
    assert!(matches!(choice, Choice::Back));
    assert!(!painted_a && requested.is_empty(), "Back must retire paint before taking action");

    assert!(!first.current(7, &[&b]));
    let mut missing = Preview::new(&b, 7).unwrap();
    let (choice, painted_a, requested) = paint(&mut missing, false, true, None, false);
    assert!(matches!(choice, Choice::Stay), "a fresh detail cannot inherit an armed confirmation");
    assert!(!painted_a && !requested.is_empty() && requested.iter().all(|uri| uri == B));
    assert!(!missing.external_focused);
    assert!(matches!(paint(&mut missing, false, false, None, true).0, Choice::Stay));
    assert!(matches!(paint(&mut missing, true, true, None, false), (Choice::Back, false, _)));

    let mut reopened = Preview::new(&a, 7).unwrap();
    let (choice, painted_a, requested) = paint(&mut reopened, false, true, None, false);
    assert!(matches!(choice, Choice::Stay));
    assert!(painted_a && !requested.is_empty() && requested.iter().all(|uri| uri == A));
    assert!(!reopened.external_focused);
}

#[test]
fn m49x_covered_points_detail_leaves_focus_with_cover_and_rearms_current_item() {
    fn has_text(shape: &egui::Shape, text: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.text() == text,
            egui::Shape::Vec(parts) => parts.iter().any(|s| has_text(s, text)),
            _ => false,
        }
    }
    for lang in [i18n::Lang::English, i18n::Lang::French, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || {
            let gui = egui::Context::default();
            ui::install_fonts(&gui);
            let theme = Theme::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let a = RewardItem { defid: 41, app_id: 440, class: class::BACKGROUND,
                name: "Original item".into(), ..Default::default() };
            let b = RewardItem { defid: 42, app_id: 730, class: class::BACKGROUND,
                name: "Remplacement / 新奖励".into(),
                description: "Un aperçu de remplacement avec un texte très long, sans image. 新奖励没有图片。".repeat(9),
                ..Default::default() };
            let mut draw = |p: &mut Preview, active, neutral, direction, confirm, back, wide| {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO,
                        vec2(if wide { 680.0 } else { 480.0 }, 720.0))),
                    ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                    Some(if wide { 1.0 } else { 1.5 });
                let mut result = Choice::Stay;
                let mut cover = None;
                let mut out = gui.run_ui(input, |ui| {
                    if !active {
                        let host = ui.button("Synthetic covering control");
                        host.request_focus();
                        cover = Some(host.id);
                    }
                    result = show(ui, &theme, p, back, confirm, direction, active, neutral,
                        PointRewardReadback::Unknown, None);
                });
                textures.finish(&mut out);
                let missing = out.shapes.iter().any(|s| has_text(&s.shape, t!("Preview unavailable")));
                (result, gui.memory(|m| m.focused()), cover, missing)
            };
            let mut first = Preview::new(&a, 7).unwrap();
            assert!(matches!(draw(&mut first, true, true, None, false, false, true).0, Choice::Stay));
            assert!(matches!(draw(&mut first, true, false, Some(1), false, false, true).0, Choice::Stay));
            assert!(first.external_focused);
            let (choice, focus, cover, _) = draw(&mut first, false, false, Some(-1), true, false, true);
            assert!(matches!(choice, Choice::Stay));
            assert_eq!(focus, cover, "covered preview must not claim focus on a direction edge");
            assert!(!first.current(8, &[&b]));

            let mut current = Preview::new(&b, 8).unwrap();
            let (choice, _, _, missing) = draw(&mut current, true, false, Some(1), true, false, false);
            assert!(matches!(choice, Choice::Stay));
            assert!(!current.external_focused && missing, "only B's unavailable artwork, no inherited focus");
            assert!(matches!(draw(&mut current, true, true, None, false, false, false).0, Choice::Stay));
            assert!(matches!(draw(&mut current, true, false, Some(1), false, false, false).0, Choice::Stay));
            assert!(current.external_focused);
            assert!(matches!(draw(&mut current, true, false, None, true, false, false).0,
                Choice::OpenShop(url) if url.ends_with("/app/730")));
            let (choice, _, _, missing) = draw(&mut current, true, false, None, true, true, false);
            assert!(matches!(choice, Choice::Back) && !missing, "B wins before painting or opening a link");
        });
    }
}
