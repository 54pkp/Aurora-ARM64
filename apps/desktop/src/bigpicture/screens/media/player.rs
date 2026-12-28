//! A private recording stays in the authenticated root gallery. No pathname
//! reaches the codec. A selected tile, thumbnail or initialized decoder is
//! never treated as a rendered movie frame.
use super::*;
use std::os::unix::fs::MetadataExt;
use std::time::Instant;

fn admitted(provider: bool, consumer: bool, owned: bool) -> bool {provider && consumer && owned}

pub(super) fn can_offer(album: Option<&Album>, shared: bool) -> bool {
    let owned=!shared && album.is_some_and(|a|a.current_kind()==Some(MediaKind::Clip)
        && a.sources.get(a.at)==Some(&EntrySource::Recordings)
        && a.selected_id.is_some() && a.inspected.is_some()
        && a.names.get(a.at).is_some_and(|p|Path::new(p).extension()
            .and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("mp4")))
        && a.current_size_bytes().is_some_and(|n| n>0 && n<=video::LOCAL_MAX_BYTES));
    admitted(video::local_decode_available(),true,owned)
}

pub(super) fn disabled_reason()->&'static str {t!("Unavailable")}

// The immutable owner/job publication is checked by the existing recording
// authority. Cheap inode+ctime checks revoke it when the index is changed
// or replaced; we never re-hash a whole movie on a UI frame.
#[derive(Clone,Copy,PartialEq,Eq)]
struct Node(u64,u64,u64,i64,i64,u32);
fn node(p:&Path,dir:bool)->Option<Node>{
    let m=std::fs::symlink_metadata(p).ok()?;
    if (dir && !m.is_dir())||(!dir && !m.is_file())||m.file_type().is_symlink()
        || m.uid()!=recording_trim_uid() || m.mode()&0o077!=0 {return None;}
    Some(Node(m.dev(),m.ino(),m.len(),m.ctime(),m.ctime_nsec(),m.mode()))
}
#[derive(Clone,PartialEq,Eq)]
struct Publication {
    index:PathBuf, manifest:PathBuf, index_node:Node, manifest_node:Node,
}
impl Publication{
    fn pin(root:&Path,owner:u64,job:u64)->Option<Self>{
        if owner==0||job==0{return None;}
        let index=root.join(".assets-v1");
        let manifest=index.join(format!("{owner}-{job}.json"));
        Some(Self{index_node:node(&index,true)?,manifest_node:node(&manifest,false)?,index,manifest})
    }
    fn current(&self)->bool{
        node(&self.index,true)==Some(self.index_node)&&node(&self.manifest,false)==Some(self.manifest_node)
    }
}

pub(super) struct Session{
    player:video::Player,lease:video::LocalPlayback,
    pub(super) origin:Id,scope:(u64,AppId,PathBuf),view_epoch:u64,uid:libc::uid_t,
    source:PathBuf,stamp:FileStamp,identity:FileIdentity,publication:Publication,asset:recording::RecordingAssetReceipt,
    started:bool,closing:Option<Instant>,failed:bool,preferred:bool,
}
impl Drop for Session{
    fn drop(&mut self){self.lease.cancel();}
}

impl Session{
    pub(super) fn open(g:&Gallery,app:&SteamApp,ctx:&egui::Context,source:PathBuf,origin:Id,
        view_epoch:u64)->Option<Self>{
        let scope=g.scope.clone()?;
        if ctx.viewport_id()!=egui::ViewportId::ROOT || app.exiting || app.login.cancelling
            || app.login.signing_in.is_some() || !g.same_scope(app,scope.1)
            || !g.selection_ready(true) || !can_offer(g.album.as_ref(),g.shared) {return None;}
        let a=g.album.as_ref()?;
        let stamp=a.inspected?;let identity_expected=a.selected_id?;
        let (root_fd,root)=a.entry_dir(a.at)?;
        if a.current_local_path().as_deref()!=Some(source.as_path()) || source.parent()!=Some(root)
            || recording::default_recordings_dir().as_deref()!=Some(root) {return None;}
        let asset=recording::owned_recording_assets(root,scope.0).remove(&source)?;
        if asset.container!=recording::RecordingAssetContainer::Mp4||asset.scope.account!=scope.0
            || (scope.1!=0&&asset.scope.app_id!=scope.1) {return None;}
        let publication=Publication::pin(root,scope.0,asset.job_id)?;
        // Pin the current manifest, then recheck that the authority returned
        // exactly that receipt. A concurrent change cannot seal old bytes.
        if recording::owned_recording_assets(root,scope.0).get(&source)!=Some(&asset)
            || !publication.current(){return None;}
        let name=a.names.get(a.at)?;
        let file=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
            .open(fd(root_fd).join(name)).ok()?;
        let m=file.metadata().ok()?;
        if entry_stamp(name,&m)!=Some(stamp)||identity(&m)!=Some(identity_expected)
            || !recording::owned_recording_stamp_current(&asset){return None;}
        let ticket=next_media_d01_instance();
        let observed=publication.clone();
        let verified_asset=asset.clone();
        let token=video::LocalFile::new(file,m.len(),ticket,move|bytes|{
            use sha2::{Digest,Sha256};
            observed.current() && format!("{:x}",Sha256::digest(bytes))==verified_asset.sha256
                && observed.current() && recording::owned_recording_stamp_current(&verified_asset)
        }).ok()?;
        let(player,lease)=video::Player::new_local(ctx,token,video::Options::default()).ok()?;
        Some(Self{player,lease,origin,scope,view_epoch,uid:recording_trim_uid(),source,
            stamp,identity:identity_expected,publication,asset,started:false,closing:None,failed:false,preferred:true})
    }

    fn authorized(&self,g:&Gallery,app:&SteamApp,page_epoch:u64,ctx:&egui::Context)->bool{
        if ctx.viewport_id()!=egui::ViewportId::ROOT || app.exiting||app.login.cancelling
            || app.login.signing_in.is_some()||g.shared||page_epoch!=self.view_epoch
            || self.uid!=recording_trim_uid()||g.scope.as_ref()!=Some(&self.scope)
            || !g.same_scope(app,self.scope.1)||!self.publication.current()
            ||!recording::owned_recording_stamp_current(&self.asset){return false;}
        let Some(a)=&g.album else{return false;};
        a.inspected==Some(self.stamp)&&a.selected_id==Some(self.identity)
            &&a.sources.get(a.at)==Some(&EntrySource::Recordings)
            &&a.current_local_path().as_ref()==Some(&self.source)
    }

    pub(super) fn close(&mut self){
        self.lease.cancel();self.closing.get_or_insert_with(Instant::now);
    }
    fn control(&self,slot:usize)->Id{Id::new(("managed-clip",self.lease.ticket(),slot))}
}

pub(super) fn page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,area:Rect)->bool{
    let Some(mut s)=bp.media.local_player.take() else{return false;};
    let visible=ui.is_enabled() && ui.is_visible() && area.intersect(ui.clip_rect()).is_positive()
        && ui.ctx().input(|i|i.viewport().focused!=Some(false) && i.viewport().minimized!=Some(true));
    let valid=visible&&s.authorized(&bp.media,f.app,bp.page_focus_epoch,ui.ctx());
    if !valid || (s.closing.is_none() && !s.lease.renew_visible()){s.close();}
    if s.closing.is_none(){
        s.player.poll(ui.ctx());
        if s.player.status()==video::Status::Failed{
            s.failed=true;s.close();
        }
    }
    if s.closing.is_some(){
        if s.lease.is_quiescent(){
            if valid {
                let target=s.origin;bp.media.pending_focus=Some(target);restore_focus(&mut bp.focus,target);
                if s.failed{f.app.toast(f.now,t!("This video can't be played"),"");}
            }
            ui.ctx().request_repaint();
        }else{
            // Closing/timeout is not a successful release. Keep the lease
            // and keep other launches excluded until the native workers join.
            if visible {paint::line(ui.painter(),area.center(),Align2::CENTER_CENTER,
                t!("Stopping playback…"),w::font(18.0*f.s),f.t.text_dim,area.width());}
            bp.media.local_player=Some(s);ui.ctx().request_repaint_after(Duration::from_millis(35));
        }
        return true;
    }
    let scale=f.s.max(0.1);
    let bar=(54.0*scale).min(area.height()*0.35);
    let stage=Rect::from_min_max(area.min,pos2(area.right(),area.bottom()-bar));
    let clip=ui.clip_rect().intersect(area);
    let painter=ui.painter().with_clip_rect(clip);
    painter.rect_filled(area,0.0,Color32::BLACK);
    let mut frame_ready=false;
    if let Some(frame)=s.player.local_decoded_frame().filter(|f|f.ticket==s.lease.ticket()){
        let ratio=(stage.width()/frame.size.x).min(stage.height()/frame.size.y);
        let dest=Rect::from_center_size(stage.center(),frame.size*ratio);
        if dest.intersect(clip).is_positive(){
            painter.image(frame.texture,dest,Rect::from_min_max(pos2(0.0,0.0),pos2(1.0,1.0)),Color32::WHITE);
            frame_ready=s.lease.mark_view_frame(&frame);
            if frame_ready && !s.started{
                s.started=true;
                if s.player.status()!=video::Status::Ended{s.player.play();}
            }
        }
    }
    if !frame_ready {paint::line(&painter,stage.center(),Align2::CENTER_CENTER,
        t!("Loading…"),w::font(20.0*scale),f.t.text_dim,stage.width());}
    let play=if s.player.is_paused()||s.player.status()==video::Status::Ended{t!("Play")}else{t!("Pause")};
    let labels=[play,"−5 s","+5 s",t!("Back")];
    bp.preferred=Some(s.control(0));
    if s.preferred{restore_focus(&mut bp.focus,s.control(0));s.preferred=false;}
    let mut action=None;
    for (i,label) in labels.iter().enumerate(){
        let x=area.left()+i as f32*area.width()/4.0;
        let rect=Rect::from_min_max(pos2(x,stage.bottom()),pos2(x+area.width()/4.0,area.bottom())).shrink(2.0*scale);
        let active=i==3||frame_ready;
        let hit=if active{bp.focus.item(ui,s.control(i),rect,clip,Place::Page)}
            else{shelf_hit(false,||unreachable!())};
        if active && hit.activated && !bp.focus.moved{action=Some(i);}
        paint::pill(ui,&f.t,rect,None,label,Kind::Secondary,&hit,scale,None);
    }
    match action {
        Some(0) if s.player.is_paused()||s.player.status()==video::Status::Ended=>s.player.play(),
        Some(0)=>{let pos=s.player.position();s.player.pause();s.player.seek(pos);}
        Some(1)|Some(2)=>{let delta=if action==Some(1){-5.0}else{5.0};
            s.player.seek((s.player.position()+delta).clamp(0.0,s.player.duration()));}
        Some(3)=>s.close(),
        _=>{}
    }
    // Renew even while paused, with no unbounded queue or hidden audio.
    bp.media.local_player=Some(s);ui.ctx().request_repaint_after(Duration::from_millis(120));true
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn admission_needs_provider_consumer_and_private_scope(){
        for p in [false,true]{for c in [false,true]{for o in [false,true]{
            assert_eq!(admitted(p,c,o),p&&c&&o);
        }}}
        assert!(!can_offer(None,false));assert!(!can_offer(None,true));
    }
}
