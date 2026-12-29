//! Wrapper around the existing streaming Player. No clips are persisted,
//! no external decoder/network is touched by the pure fixture tests.
use egui::{Align2,Color32,Context,Rect,Sense,Ui};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use tokio::runtime::Handle;
use std::time::Instant;

// A retained texture is not evidence that the playback clock is advancing.
// Autoplay has no user-controlled pause. A stuck player must release ROOT.
#[derive(Default)]
struct PlaybackClock {
    last:Option<(Instant,f64)>,
}
impl PlaybackClock {
    fn stalled(&mut self,now:Instant,position:Option<f64>)->bool {
        let (at,high)=self.last.get_or_insert((now,-1.0));
        if let Some(value)=position.filter(|v|v.is_finite() && *v>*high) {
            *at=now;
            *high=value;
        }
        now.saturating_duration_since(*at)>=super::LOAD_LIMIT
    }
}

pub(super) enum Progress {Waiting,Playing,Ended,Failed}
pub(super) struct Movie {
    probe:Option<Receiver<bool>>,
    player:Option<video::Player>,
    shown:bool,
    clock:PlaybackClock,
}

fn publish_probe_result(tx: SyncSender<bool>, supported: bool, wake: impl FnOnce()) {
    // An abandoned attempt must not schedule another ROOT frame.
    if tx.send(supported).is_ok() {
        wake();
    }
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
    #[cfg(test)]
    pub(super) fn synthetic(shown:bool)->Self {
        Self {probe:None,player:None,shown,clock:PlaybackClock::default()}
    }

    pub(super) fn probe(rt:&Handle,ctx:&Context)->Self {
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        let repaint=ctx.clone();
        rt.spawn_blocking(move || {
            publish_probe_result(tx, video::supported(), || {
                repaint.request_repaint_of(egui::ViewportId::ROOT);
            });
        });
        Self {probe:Some(rx),player:None,shown:false,clock:PlaybackClock::default()}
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
        let visible=p.texture().is_some();
        self.shown|=visible;
        let position=(visible && matches!(p.status(),video::Status::Playing)).then(||p.position());
        let stalled=self.shown && self.clock.stalled(Instant::now(),position);
        match p.status() {
            video::Status::Failed=>Progress::Failed,
            video::Status::Ended=>if self.shown {Progress::Ended}else{Progress::Failed},
            _ if stalled=>Progress::Failed,
            video::Status::Playing if visible=>Progress::Playing,
            _=>Progress::Waiting,
        }
    }
    fn texture(&self)->Option<(egui::TextureId,egui::Vec2)> {
        self.player.as_ref()?.texture()
    }
}

fn fitted(view:Rect,size:egui::Vec2)->Option<Rect> {
    if !view.is_finite() || !view.is_positive() || !size.x.is_finite() || !size.y.is_finite() || size.x<=0.0 || size.y<=0.0 {return None;}
    let factor=(view.width()/size.x).min(view.height()/size.y);
    (factor.is_finite() && factor>0.0).then(||Rect::from_center_size(view.center(),size*factor))
}

fn back_layout(p:&egui::Painter,view:Rect,scale:f32,text:String)->(Rect,std::sync::Arc<egui::Galley>) {
    let inset=(16.0*scale).min(view.width()*0.05).min(view.height()*0.05);
    let inner=view.shrink(inset);
    let padding=(12.0*scale).min(inner.width()*0.1);
    let label=p.layout(text,egui::FontId::proportional(17.0*scale),Color32::WHITE,
        (inner.width()-padding*2.0).max(1.0));
    (back_rect(inner,scale,label.size(),padding),label)
}

fn back_rect(inner:Rect,scale:f32,label:egui::Vec2,padding:f32)->Rect {
    let min_hit=super::super::paint::MIN_HIT_TARGET_PX;
    let size=egui::vec2(
        (label.x+padding*2.0).max(140.0*scale).max(min_hit).min(inner.width()),
        (label.y+12.0*scale).max(min_hit*scale).max(min_hit).min(inner.height()),
    );
    Rect::from_min_size(inner.right_bottom()-size,size)
}

pub(super) struct Cover {
    painter: egui::Painter,
    view: Rect,
    back: Rect,
    label: std::sync::Arc<egui::Galley>,
}

impl Cover {
    pub(super) fn layout(ui: &Ui, screen: Rect, scale: f32) -> Option<Self> {
        let view = screen.intersect(ui.clip_rect());
        if !view.is_finite() || !view.is_positive() {
            return None;
        }
        let painter = ui.painter().with_clip_rect(view);
        let (back, label) =
            back_layout(&painter, view, scale, format!("B / Esc  {}", i18n::t!("Back")));
        Some(Self { painter, view, back, label })
    }

    pub(super) fn skip(&self, ui: &mut Ui, attempt: Instant) -> bool {
        let back = self.back;
        let id = ui.id().with((
            "startup-movie-back",
            attempt,
            [back.min, back.max].map(|p| (p.x.to_bits(), p.y.to_bits())),
        ));
        ui.interact(back, id, Sense::click()).clicked()
    }

    pub(super) fn paint(self, scale: f32, movie: Option<&Movie>) {
        let Self { painter: p, view, back, label } = self;
        p.rect_filled(view, 0.0, Color32::BLACK);
        if let Some((texture, size)) = movie.and_then(Movie::texture)
            && let Some(rect) = fitted(view, size)
        {
            p.image(texture, rect, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
        } else {
            p.text(view.center(), Align2::CENTER_CENTER, i18n::t!("Loading…"),
                egui::FontId::proportional(22.0 * scale), Color32::WHITE);
        }
        p.rect_filled(back, 4.0 * scale, Color32::from_black_alpha(180));
        let start = back.center() - label.size() * 0.5;
        p.with_clip_rect(back).galley(start, label, Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_probe_completion_only_wakes_a_live_attempt() {
        let wakes = std::cell::Cell::new(0);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        publish_probe_result(tx, true, || wakes.set(wakes.get() + 1));
        assert_eq!(rx.try_recv(), Ok(true));
        assert_eq!(wakes.get(), 1);

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        drop(rx);
        publish_probe_result(tx, false, || wakes.set(wakes.get() + 1));
        assert_eq!(wakes.get(), 1);
    }

    #[test]
    fn w51_stalled_movie_releases_cover_even_with_cached_texture() {
        let t=Instant::now();
        let limit=super::super::LOAD_LIMIT;
        let mut clock=PlaybackClock::default();
        assert!(!clock.stalled(t,Some(0.0)));
        assert!(!clock.stalled(t+limit/2,Some(1.0)));
        assert!(!clock.stalled(t+limit,None));
        assert!(clock.stalled(t+limit+limit/2,Some(1.0)));
        assert!(clock.stalled(t+limit*2,Some(f64::NAN)));
    }

    #[test]
    fn w51_skip_stays_inside_the_visible_viewport() {
        Context::default().run_ui(egui::RawInput::default(), |ui| {
            for (w,h) in [(1920.0,1080.0),(128.0,64.0),(96.0,36.0),(480.0,360.0)] {
                let view=Rect::from_min_size(egui::pos2(35.,56.),egui::vec2(w,h));
                let back=back_rect(view.shrink(16.0_f32.min(w*0.05).min(h*0.05)),
                    1.0,egui::vec2(260.0,17.0),12.0);
                assert!(view.contains_rect(back) && back.is_positive());
                for scale in [0.9,1.0,1.15,1.30,1.42,1.50] {
                    let (back,label)=back_layout(ui.painter(),view,scale,
                        "B / Esc  Return to startup movie settings and close the current preview".into());
                    assert!(view.contains_rect(back) && back.is_positive());
                    if w>=480.0 {
                        assert!(back.height()>=44.0 && back.height()>=44.0*scale-0.01);
                        assert!(label.size().x<=back.width() && label.size().y<=back.height());
                        if w==480.0 && scale==1.5 { assert!(label.rows.len()>1 && !label.elided); }
                    }
                }
            }
        }).textures_delta.clear();
    }

    #[test]
    fn w52_preview_touch_back_releases_only_this_attempt() {
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1280.,800.));
        for scale in [0.9,1.0,1.15,1.3,1.42,1.5] {
            let ctx=Context::default();
            let attempt=Instant::now();
            let mut pos=screen.center();
            for step in 0..5 {
                let mut input=egui::RawInput {screen_rect:Some(screen),focused:true,time:Some(1.0+step as f64*0.016),..Default::default()};
                if step>0 {
                    input.events.push(egui::Event::PointerMoved(pos));
                    input.events.push(egui::Event::PointerButton {pos,
                        button:egui::PointerButton::Primary,pressed:step%2==1,modifiers:Default::default()});
                }
                ctx.run_ui(input, |ui| {
                    let cover = Cover::layout(ui, screen, scale).unwrap();
                    pos = cover.back.center();
                    // A release over the same rectangle from another attempt must not skip.
                    let current=if step==4 { attempt+std::time::Duration::from_secs(1) } else { attempt };
                    let skipped = cover.skip(ui, current);
                    assert_eq!(skipped, step == 2);
                    // Only the covered branch paints: skip reveals the next surface.
                    if !skipped {
                        cover.paint(scale, None);
                    }
                }).textures_delta.clear();
            }
        }
    }

    #[test]
    fn w49_movies_use_real_aspect_containment_not_stretched_geometry() {
        let screen=Rect::from_min_size(egui::pos2(0.,0.),egui::vec2(1920.,1080.));
        let r=fitted(screen,egui::vec2(1080.,1080.)).unwrap();
        assert_eq!(r.size(),egui::vec2(1080.,1080.));assert_eq!(r.center(),screen.center());
        assert!(fitted(screen,egui::vec2(f32::NAN,1.)).is_none());
    }
}
