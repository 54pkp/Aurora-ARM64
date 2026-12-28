//! Wrapper around the existing streaming Player. No clips are persisted,
//! no external decoder/network is touched by the pure fixture tests.
use egui::{Align2,Color32,Context,Rect,Sense,Ui};
use std::sync::mpsc::{Receiver,TryRecvError};
use tokio::runtime::Handle;

pub(super) enum Progress {Waiting,Playing,Ended,Failed}
pub(super) struct Movie {
    probe:Option<Receiver<bool>>,
    player:Option<video::Player>,
    shown:bool,
}

/// Called after the original owned item, login epoch and AppID checks, both
/// while selecting a candidate and immediately before opening its decoder.
pub(super) fn source(url:&str)->Option<video::Source> {
    if url.split(['?','#']).next()?.to_ascii_lowercase().ends_with(".mp4") {
        Some(video::Source::Mp4(url.to_owned()))
    } else {
        video::Source::steam_webm(url).ok()
    }
}

impl Movie {
    pub(super) fn probe(rt:&Handle,ctx:&Context)->Self {
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        let repaint=ctx.clone();
        rt.spawn_blocking(move || {
            let _=tx.send(video::supported());
            repaint.request_repaint();
        });
        Self {probe:Some(rx),player:None,shown:false}
    }
    pub(super) fn has_frame(&self)->bool {self.shown}
    pub(super) fn advance(&mut self,rt:&Handle,ctx:&Context,url:&str,muted:bool)->Progress {
        if self.player.is_none() {
            let Some(rx)=&self.probe else {return Progress::Failed;};
            match rx.try_recv() {
                Ok(true)=>{
                    self.probe=None;
                    let Some(source)=source(url) else {return Progress::Failed;};
                    self.player=Some(video::Player::new(rt,ctx,source,
                        video::Options {autoplay:true,muted,looping:false,..Default::default()}));
                }
                Ok(false)|Err(TryRecvError::Disconnected)=>return Progress::Failed,
                Err(TryRecvError::Empty)=>return Progress::Waiting,
            }
        }
        let p=self.player.as_mut().unwrap();
        p.set_muted(muted);
        p.poll(ctx);
        if p.texture().is_some(){self.shown=true;}
        match p.status() {
            video::Status::Failed=>Progress::Failed,
            video::Status::Ended=>if self.shown {Progress::Ended}else{Progress::Failed},
            video::Status::Playing if self.shown=>Progress::Playing,
            _=>Progress::Waiting,
        }
    }
    fn texture(&self)->Option<(egui::TextureId,egui::Vec2)> {
        self.player.as_ref()?.texture()
    }
}

fn fitted(view:Rect,size:egui::Vec2)->Option<Rect> {
    if !view.is_positive() || !size.x.is_finite() || !size.y.is_finite() || size.x<=0.0 || size.y<=0.0 {return None;}
    let factor=(view.width()/size.x).min(view.height()/size.y);
    (factor.is_finite() && factor>0.0).then(||Rect::from_center_size(view.center(),size*factor))
}

pub(super) fn paint(ui:&mut Ui,screen:Rect,movie:Option<&Movie>,interactive:bool)->bool {
    let p=ui.painter().with_clip_rect(screen);
    p.rect_filled(screen,0.0,Color32::BLACK);
    if let Some((texture,size))=movie.and_then(Movie::texture) {
        if let Some(rect)=fitted(screen,size) {
            p.image(texture,rect,Rect::from_min_max(egui::Pos2::ZERO,egui::pos2(1.0,1.0)),Color32::WHITE);
        }
    } else {
        p.text(screen.center(),Align2::CENTER_CENTER,i18n::t!("Loading…"),
            egui::FontId::proportional(22.0),Color32::WHITE);
    }
    let back=Rect::from_min_size(screen.right_bottom()-egui::vec2(156.0,56.0),egui::vec2(140.0,40.0));
    p.rect_filled(back,4.0,Color32::from_black_alpha(180));
    p.text(back.center(),Align2::CENTER_CENTER,format!("B / Esc  {}",i18n::t!("Back")),
        egui::FontId::proportional(17.0),Color32::WHITE);
    interactive && ui.interact(back,ui.id().with("startup-movie-back"),Sense::click()).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w49_movies_use_real_aspect_containment_not_stretched_geometry() {
        let screen=Rect::from_min_size(egui::pos2(0.,0.),egui::vec2(1920.,1080.));
        let r=fitted(screen,egui::vec2(1080.,1080.)).unwrap();
        assert_eq!(r.size(),egui::vec2(1080.,1080.));assert_eq!(r.center(),screen.center());
        assert!(fitted(screen,egui::vec2(f32::NAN,1.)).is_none());
    }
}
