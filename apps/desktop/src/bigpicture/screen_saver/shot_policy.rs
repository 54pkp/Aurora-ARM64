//! Account-bound explicit screenshot opt-in. No media reads or global
//! preference fallback; a stale/failed choice cannot grant the source.
use egui::{Context,ViewportId};
use std::time::{Duration,Instant};
const POLL:Duration=Duration::from_secs(5);
const MAX_AGE:Duration=Duration::from_secs(15);

#[derive(Clone,Copy,Debug,Default,Eq,PartialEq,serde::Serialize,serde::Deserialize)]
pub(crate) enum ShotMode { All,General,#[default] None }
impl ShotMode {
    pub(crate) const ALL:[Self;3]=[Self::All,Self::General,Self::None];
}
/// Only this account's local source preference; no media, screenshot,
/// startup-movie, power or account history is stored here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShotOwner { owner: model::SteamId, login: u64, connection: u64 }
impl ShotOwner {
    #[cfg(test)]
    pub(crate) fn synthetic(owner:model::SteamId,login:u64)->Self { Self{owner,login,connection:1} }
    pub(crate) fn current(state: &client::State) -> Option<Self> {
        let owner=crate::offline_ui::session_owner(state)?;
        (owner!=0 && state.launch_epoch!=0 && state.online()
            && state.phase==client::state::Phase::LoggedIn && state.connection_attempt.is_none()
            && model::account_id(owner)!=0 && model::account_to_steam_id(model::account_id(owner))==owner).then_some(Self {
                owner, login:state.launch_epoch, connection:state.connection_attempt_floor,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Policy { version: u8, owner: model::SteamId, mode: ShotMode }
impl Policy {
    // No implicit permission: the absence of an own record confirms None.
    // A corrupt/wrong-owner record never supplies an opt-in.
    fn initial(owner:model::SteamId)->Self { Self {version:1,owner,mode:ShotMode::None} }
    fn valid(self,owner:model::SteamId)->bool { owner!=0 && self.owner==owner && self.version==1 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShotView {
    pub(crate) mode: Option<ShotMode>,
    pub(crate) busy: bool,
    pub(crate) saving: bool,
    pub(crate) failed: bool,
    pub(crate) revision:u64,
    // Exact presentation/operation turn, independent of the media revision.
    turn:u64,
    pub(crate) confirmed:Option<ShotMode>,
}

impl ShotView {
    #[cfg(test)]
    pub(crate) fn synthetic(mode:ShotMode)->Self {
        Self {mode:Some(mode),confirmed:Some(mode),revision:1,turn:1,..Self::default()}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket { scope:ShotOwner, revision:u64, turn:u64, saving:bool, wanted:Option<ShotMode> }
#[derive(Clone, Copy)]
enum Work { Read, Save {before:Policy, after:Policy} }

#[derive(Default)]
struct Cache {
    scope:Option<ShotOwner>, observed:Option<Policy>, sampled:Option<Instant>,
    last_attempt:Option<Instant>, pending:Option<Ticket>, revision:u64, turn:u64, failed:bool,
}
impl Cache {
    fn bump(&mut self) { self.revision=self.revision.saturating_add(1); }
    fn next_turn(&mut self)->Option<u64> {
        // Exhaustion fails closed rather than recycling a presented turn.
        let next=self.turn.checked_add(1).filter(|next|*next<u64::MAX)?;
        self.turn=next;Some(next)
    }
    fn bind(&mut self,scope:Option<ShotOwner>)->bool {
        if self.scope==scope { return false; }
        self.scope=scope; self.observed=None; self.sampled=None;
        self.last_attempt=None; self.failed=false; self.bump(); true
        // Old pending worker remains occupied until its receipt is drained.
    }
    fn view(&self,scope:Option<ShotOwner>,now:Instant)->ShotView {
        if scope.is_none() || self.scope!=scope || self.revision==u64::MAX { return ShotView::default(); }
        let fresh=self.sampled.is_some_and(|at|now.checked_duration_since(at).is_some_and(|age|age<MAX_AGE));
        let saving=self.pending.is_some_and(|t|Some(t.scope)==scope && t.revision==self.revision && t.saving);
        let mode=self.observed.filter(|_|fresh || self.failed || saving).map(|p|p.mode);
        ShotView { mode, busy:self.pending.is_some(), saving, failed:self.failed, revision:self.revision, turn:self.turn,
            confirmed:if fresh && !saving { self.observed.map(|p|p.mode) } else {None} }
    }
    fn begin_read(&mut self,now:Instant)->Option<(Ticket,Work)> {
        let scope=self.scope?;
        if self.revision==u64::MAX || self.pending.is_some()
            || self.last_attempt.is_some_and(|at|now.checked_duration_since(at).is_some_and(|age|age<POLL)) {return None;}
        // A same-mode refresh leaves existing media authorization stable,
        // but must not make a pre-refresh confirmation actionable again.
        let turn=self.next_turn()?;
        let ticket=Ticket{scope,revision:self.revision,turn,saving:false,wanted:None};
        self.pending=Some(ticket);self.last_attempt=Some(now);Some((ticket,Work::Read))
    }
    fn begin_edit(&mut self,scope:ShotOwner,shown:ShotView,wanted:ShotMode,now:Instant)->Option<(Ticket,Work)> {
        let before=self.observed?;
        if !before.valid(scope.owner) || self.scope!=Some(scope) || self.revision>=u64::MAX-1
            || self.pending.is_some() || self.view(Some(scope),now)!=shown || shown.mode!=Some(before.mode) || wanted==before.mode {return None;}
        let turn=self.next_turn()?;
        let after=Policy{mode:wanted,..before};
        // Revoke any active/pending old cover immediately. Do not publish the
        // new mode until the explicit write and actual readback agree.
        self.bump();
        let ticket=Ticket{scope,revision:self.revision,turn,saving:true,wanted:Some(after.mode)};
        self.pending=Some(ticket);self.last_attempt=Some(now);self.failed=false;
        Some((ticket,Work::Save{before,after}))
    }
    fn finish(&mut self,ticket:Ticket,result:Option<Policy>,now:Instant)->bool {
        if self.pending!=Some(ticket) {return false;}
        self.pending=None;
        if self.scope!=Some(ticket.scope) || self.revision!=ticket.revision {return true;}
        let old=self.view(self.scope,now).confirmed;
        match result.filter(|p|p.valid(ticket.scope.owner) && ticket.wanted.is_none_or(|wanted|p.mode==wanted)) {
            Some(actual)=>{
                if old!=Some(actual.mode) || self.failed {self.bump();}
                self.observed=Some(actual);self.sampled=Some(now);self.failed=false;
            }
            None=>{
                // Preserve the previous visible selection with a failure
                // indication, but an unconfirmed policy cannot source screenshots.
                self.sampled=None;self.failed=true;self.bump();
            }
        }
        self.last_attempt=Some(now);true
    }
}

struct Worker {
    ticket:Ticket,
    cancelled:std::sync::Arc<std::sync::atomic::AtomicBool>,
    result:std::sync::mpsc::Receiver<Option<Policy>>,
}
thread_local! {
    static PREF:std::cell::RefCell<Cache> = std::cell::RefCell::new(Cache::default());
    static WORKER:std::cell::RefCell<Option<Worker>> = const {std::cell::RefCell::new(None)};
}

pub(crate) fn view(scope:Option<ShotOwner>)->ShotView {
    PREF.with(|cache|cache.borrow().view(scope,Instant::now()))
}

fn policy_path(owner:model::SteamId)->std::path::PathBuf {
    client::store::config_dir_for_read().join(format!("game_saver_screenshots_v1_{owner}.json"))
}
fn read_at(path:&std::path::Path,owner:model::SteamId)->std::io::Result<Policy> {
    use std::io::{Error,ErrorKind,Read};
    const LIMIT:u64=64*1024;
    if owner==0 {return Err(ErrorKind::InvalidInput.into());}
    let meta=match std::fs::symlink_metadata(path) {
        Err(e) if e.kind()==ErrorKind::NotFound=>return Ok(Policy::initial(owner)),
        other=>other?,
    };
    if !meta.is_file() || meta.len()>LIMIT {return Err(ErrorKind::InvalidData.into());}
    let mut options=std::fs::OpenOptions::new();options.read(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; options.custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK); }
    let file=options.open(path)?;
    if !file.metadata()?.is_file() {return Err(ErrorKind::InvalidData.into());}
    let mut bytes=Vec::new();file.take(LIMIT+1).read_to_end(&mut bytes)?;
    if bytes.len() as u64>LIMIT {return Err(ErrorKind::InvalidData.into());}
    let actual:Policy=serde_json::from_slice(&bytes).map_err(|e|Error::new(ErrorKind::InvalidData,e))?;
    if !actual.valid(owner) {return Err(ErrorKind::InvalidData.into());}
    Ok(actual)
}

fn commit_with(before:Policy,after:Policy,
    mut read:impl FnMut()->Option<Policy>, write:impl FnOnce()->Option<Policy>)->Option<Policy> {
    if before==after || !before.valid(before.owner) || !after.valid(before.owner)
        || read()!=Some(before) {return None;}
    if write()!=Some(after) {return None;}
    (read()==Some(after)).then_some(after)
}

fn run_work(ticket:Ticket,work:Work,cancelled:&std::sync::atomic::AtomicBool)->Option<Policy> {
    use std::sync::atomic::Ordering::Acquire;
    if cancelled.load(Acquire) {return None;}
    let path=policy_path(ticket.scope.owner);
    let read=|| if cancelled.load(Acquire) {None} else {read_at(&path,ticket.scope.owner).ok()};
    match work {
        Work::Read=>read(),
        Work::Save{before,after}=>commit_with(before,after,read,||{
            if cancelled.load(Acquire) {return None;}
            // Existing private atomic field transaction: byte revision check,
            // original unknown sibling preservation and exact post-readback.
            // An already-issued atomic write is to the original owner only.
            super::super::system::display_ergonomics::persist_preference_fields(
                &path,&before,&after,Policy::initial(ticket.scope.owner)).ok()
        }),
    }
}

fn launch_work(ctx:&Context,ticket:Ticket,work:Work) {
    debug_assert!(WORKER.with(|slot|slot.borrow().is_none()));
    let (send,result)=std::sync::mpsc::sync_channel(1);
    let cancelled=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let token=cancelled.clone();let repaint=ctx.clone();
    let spawned=std::thread::Builder::new().name("saver-shot-pref".into()).spawn(move||{
        let receipt=run_work(ticket,work,&token);
        let _=send.send(receipt);repaint.request_repaint();
    });
    if spawned.is_ok() {
        WORKER.with(|slot|*slot.borrow_mut()=Some(Worker{ticket,cancelled,result}));
    } else {
        PREF.with(|cache|{cache.borrow_mut().finish(ticket,None,Instant::now());});
        ctx.request_repaint();
    }
}

pub(super) fn drive(ctx:&Context,scope:Option<ShotOwner>,allow_read:bool) {
    let now=Instant::now();
    let changed=PREF.with(|cache|cache.borrow_mut().bind(scope));
    if changed {
        WORKER.with(|slot|if let Some(worker)=slot.borrow().as_ref() {
            worker.cancelled.store(true,std::sync::atomic::Ordering::Release);
        });
    }
    let completed=WORKER.with(|slot|{
        let mut slot=slot.borrow_mut();
        let worker=slot.as_ref()?;
        let receipt=match worker.result.try_recv() {
            Ok(receipt)=>receipt,
            Err(std::sync::mpsc::TryRecvError::Disconnected)=>None,
            Err(std::sync::mpsc::TryRecvError::Empty)=>return None,
        };
        let ticket=worker.ticket;*slot=None;Some((ticket,receipt))
    });
    if let Some((ticket,result))=completed {
        PREF.with(|cache|{cache.borrow_mut().finish(ticket,result,now);});
    }
    if allow_read {
        let work=PREF.with(|cache|cache.borrow_mut().begin_read(now));
        if let Some((ticket,work))=work {launch_work(ctx,ticket,work);}
    }
    if allow_read && scope.is_some() {
        // Worker completion explicitly requests a repaint. A slow disk must
        // not create a 100ms idle spinner loop or a second simultaneous job.
        ctx.request_repaint_after(POLL);
    }
}

pub(crate) fn request(ctx:&Context,scope:ShotOwner,shown:ShotView,wanted:ShotMode)->bool {
    if !super::native_source_available() || ctx.viewport_id()!=ViewportId::ROOT || ctx.will_discard()
        || ctx.current_pass_index()!=0 {return false;}
    let work=PREF.with(|cache|cache.borrow_mut().begin_edit(scope,shown,wanted,Instant::now()));
    let Some((ticket,work))=work else{return false;};
    super::retire_shot_media();
    launch_work(ctx,ticket,work);ctx.request_repaint();true
}

#[cfg(test)]
mod tests{
    use super::*;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m53z_gallery_loss_and_fast_scope_return_retire_real_visit_textures() {
        use super::super::slideshow::{ShotDraw, ShotSlides};
        use super::super::super::screens::media::saver_shots::{SaverShot, ShotId};
        use egui::{Color32, Rect, Vec2};
        let now = Instant::now();
        let a = ShotOwner::synthetic(11, 1);
        let b = ShotOwner::synthetic(12, 2);
        let mut policy = Cache::default();
        let all_a = Policy { mode: ShotMode::All, ..Policy::initial(a.owner) };
        let general_a = Policy { mode: ShotMode::General, ..all_a };
        policy.bind(Some(a));
        let (read_a, _) = policy.begin_read(now).unwrap();
        assert!(policy.finish(read_a, Some(all_a), now));

        let ctx = Context::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(160.0, 90.0));
        let shot = |key, color| SaverShot {
            id: ShotId::synthetic(key),
            app: 42,
            pixels: egui::ColorImage::filled([2, 2], color),
        };
        let first = [shot(1, Color32::RED), shot(2, Color32::BLUE)];
        let remaining = [shot(2, Color32::BLUE)];
        // Reuse an ID deliberately: a fresh mode/visit cannot inherit even a
        // texture whose ID coincides with an earlier ready readout.
        let same_id = [shot(2, Color32::GREEN)];
        let next_owner = [shot(2, Color32::YELLOW)];
        let mut slides = ShotSlides::default();
        let mut frame = |at, confirmed, images: &[SaverShot], expected, retired| {
            let mut outcome = ShotDraw::Unavailable;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(rect), ..Default::default() },
                |ui| {
                    if matches!(confirmed, Some(ShotMode::All | ShotMode::General)) {
                        outcome = slides.update_and_paint(ui, rect, at, images, true);
                    } else {
                        // Model the caller's authorization boundary, not the
                        // native worker. Never give denied pixels to the view.
                        slides.reset();
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            let ids: Vec<_> = ctx.tessellate(out.shapes, out.pixels_per_point)
                .into_iter().filter_map(|p| match p.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty() => Some(mesh.texture_id),
                    _ => None,
                }).collect();
            if let Some(id) = retired {
                assert!(crate::test_textures::context_resident_image(&ctx, id).is_none(),
                    "the previous visit's resident image must be retired before fallback or new paint");
            }
            match expected {
                Some(color) => {
                    assert_eq!(outcome, ShotDraw::Drawn);
                    assert_eq!(ids.len(), 1, "exactly one current image reaches the painter");
                    let id = ids[0];
                    assert_eq!(crate::test_textures::context_resident_image(&ctx, id)
                        .expect("resident synthetic image").pixels, vec![color; 4]);
                    Some(id)
                }
                None => {
                    assert_eq!(outcome, ShotDraw::Unavailable);
                    assert!(ids.is_empty(), "an empty or denied gallery yields to the normal painter");
                    None
                }
            }
        };

        let shown = policy.view(Some(a), now);
        let red = frame(now, shown.confirmed, &first, Some(Color32::RED), None);
        let tick = now + Duration::from_millis(1);
        let blue = frame(tick, shown.confirmed, &remaining, Some(Color32::BLUE), red);
        frame(tick, shown.confirmed, &[], None, blue);
        let blue = frame(tick, shown.confirmed, &remaining, Some(Color32::BLUE), blue);

        let (save, _) = policy.begin_edit(a, shown, ShotMode::General, tick).unwrap();
        frame(tick, policy.view(Some(a), tick).confirmed, &remaining, None, blue);
        assert!(policy.finish(save, Some(general_a), tick));
        let green = frame(tick, policy.view(Some(a), tick).confirmed, &same_id,
            Some(Color32::GREEN), blue);

        let poll = tick + POLL;
        let (old_refresh, _) = policy.begin_read(poll).unwrap();
        assert!(policy.bind(None)); // wake / leaving the old visit
        frame(poll, policy.view(None, poll).confirmed, &same_id, None, green);
        assert!(policy.bind(Some(b))); // immediate return under another account
        assert!(policy.begin_read(poll).is_none(), "the old request still holds the read seat");
        frame(poll, policy.view(Some(b), poll).confirmed, &same_id, None, green);
        assert!(policy.finish(old_refresh, Some(general_a), poll));
        frame(poll, policy.view(Some(b), poll).confirmed, &same_id, None, green);
        let (read_b, _) = policy.begin_read(poll).unwrap();
        assert!(policy.finish(read_b, Some(Policy { owner: b.owner, ..all_a }), poll));
        frame(poll, policy.view(Some(b), poll).confirmed, &next_owner,
            Some(Color32::YELLOW), green);
    }
    #[test]
    fn w52_saver_shots_policy_default_explicit_save_and_owner_revalidation(){
        let now=Instant::now();
        let a=ShotOwner::synthetic(11,1);let b=ShotOwner::synthetic(12,1);
        let mut cache=Cache::default();
        cache.bind(Some(a));
        let (read,_)=cache.begin_read(now).unwrap();
        assert!(cache.begin_read(now).is_none());
        let initial=Policy::initial(a.owner);
        assert_eq!(initial.mode,ShotMode::None);
        cache.finish(read,Some(initial),now);
        let shown=cache.view(Some(a),now);
        assert_eq!(shown.confirmed,Some(ShotMode::None));
        assert!(cache.begin_edit(a,shown,ShotMode::None,now).is_none());
        let (save,_)=cache.begin_edit(a,shown,ShotMode::All,now).unwrap();
        assert_eq!(cache.view(Some(a),now).confirmed,None);
        assert!(cache.begin_edit(a,shown,ShotMode::General,now).is_none());
        cache.finish(save,Some(initial),now);
        let failed=cache.view(Some(a),now);
        assert!(failed.failed&&failed.confirmed.is_none());
        assert_eq!(failed.mode,Some(ShotMode::None));
        let (save,_)=cache.begin_edit(a,failed,ShotMode::General,now).unwrap();
        let general=Policy{mode:ShotMode::General,..initial};
        cache.finish(save,Some(general),now);
        let shown=cache.view(Some(a),now);
        assert_eq!(shown.confirmed,Some(ShotMode::General));
        let (save,_)=cache.begin_edit(a,shown,ShotMode::All,now).unwrap();
        cache.bind(Some(b));cache.bind(Some(a));
        cache.finish(save,Some(Policy{mode:ShotMode::All,..initial}),now);
        assert!(cache.view(Some(a),now).confirmed.is_none());
        let (read,_)=cache.begin_read(now).unwrap();
        cache.finish(read,Some(general),now);
        assert_eq!(cache.view(Some(a),now).confirmed,Some(ShotMode::General));
        assert!(cache.view(Some(a),now+MAX_AGE).confirmed.is_none());
    }
    #[test]
    fn w52_saver_shots_policy_cas_exact_own_readback_only(){
        let before=Policy::initial(11);
        let after=Policy{mode:ShotMode::General,..before};
        let disk=std::cell::Cell::new(Some(before));
        assert!(commit_with(before,after,||Some(Policy::initial(12)),||panic!("wrong owner")).is_none());
        assert!(commit_with(before,after,||disk.get(),||None).is_none());
        assert_eq!(disk.get(),Some(before));
        assert!(commit_with(before,after,||disk.get(),||Some(after)).is_none());
        assert_eq!(commit_with(before,after,||disk.get(),||{disk.set(Some(after));Some(after)}),Some(after));
    }
    #[test]
    fn w53_m42b_saver_same_mode_refresh_retires_only_the_old_confirmation() {
        let now=Instant::now();
        let owner=ShotOwner::synthetic(11,1);
        let initial=Policy::initial(owner.owner);
        let all=Policy{mode:ShotMode::All,..initial};
        let general=Policy{mode:ShotMode::General,..initial};
        let mut cache=Cache::default();
        cache.bind(Some(owner));
        let (first,_)=cache.begin_read(now).unwrap();
        assert!(cache.finish(first,Some(all),now));
        let old=cache.view(Some(owner),now);
        let after_poll=now+POLL;
        let (refresh,_)=cache.begin_read(after_poll).unwrap();
        assert_eq!(cache.view(Some(owner),after_poll).confirmed,Some(ShotMode::All));
        assert!(cache.begin_edit(owner,old,ShotMode::General,after_poll).is_none());
        // A previous worker's receipt cannot complete the current read.
        assert!(!cache.finish(first,Some(initial),after_poll));
        assert!(cache.finish(refresh,Some(all),after_poll));
        let presented=cache.view(Some(owner),after_poll);
        assert_eq!(presented.revision,old.revision,"do not restart unchanged screenshot media");
        assert_eq!(presented.confirmed,old.confirmed);
        assert!(cache.begin_edit(owner,old,ShotMode::General,after_poll).is_none());
        let next_poll=after_poll+POLL;
        let (next,_)=cache.begin_read(next_poll).unwrap();
        // Two subsequent reads can carry the same media revision, but
        // their delivery turns must remain distinct.
        assert_eq!(next.revision,refresh.revision);
        assert!(!cache.finish(refresh,Some(initial),next_poll));
        assert!(cache.finish(next,Some(all),next_poll));
        let fresh=cache.view(Some(owner),next_poll);
        assert_eq!(fresh.confirmed,Some(ShotMode::All));
        assert_eq!(fresh.revision,old.revision);
        assert!(cache.begin_edit(owner,presented,ShotMode::None,next_poll).is_none());
        let (save,work)=cache.begin_edit(owner,fresh,ShotMode::General,next_poll).unwrap();
        assert!(matches!(work,Work::Save{before,after} if before==all && after==general));
        assert!(cache.begin_edit(owner,fresh,ShotMode::None,next_poll).is_none());
        assert!(!cache.finish(next,Some(all),next_poll));
        assert!(cache.finish(save,Some(general),next_poll));
        assert_eq!(cache.view(Some(owner),next_poll).confirmed,Some(ShotMode::General));
        assert!(cache.begin_edit(owner,fresh,ShotMode::None,next_poll).is_none());
    }

    #[test]
    fn w53_m42b_saver_relogin_reloads_before_a_new_save() {
        let now=Instant::now();
        let before=ShotOwner::synthetic(11,7);
        let after=ShotOwner{login:8,connection:2,..before};
        let first_record=Policy::initial(before.owner);
        let stale_record=Policy{mode:ShotMode::All,..first_record};
        let mut cache=Cache::default();
        cache.bind(Some(before));
        let (first,_)=cache.begin_read(now).unwrap();
        assert!(cache.finish(first,Some(first_record),now));
        let old=cache.view(Some(before),now);
        let (old_save,_)=cache.begin_edit(before,old,ShotMode::All,now).unwrap();
        cache.bind(None);
        cache.bind(Some(after));
        assert!(cache.view(Some(after),now).confirmed.is_none());
        assert!(cache.begin_read(now).is_none(),"old worker still owns the seat");
        assert!(cache.finish(old_save,Some(stale_record),now));
        assert!(cache.view(Some(after),now).confirmed.is_none());
        assert!(cache.begin_edit(after,old,ShotMode::General,now).is_none());
        let (read,_)=cache.begin_read(now).unwrap();
        assert!(cache.finish(read,Some(first_record),now));
        let new=cache.view(Some(after),now);
        assert_eq!(new.confirmed,Some(ShotMode::None));
        assert!(cache.begin_edit(after,old,ShotMode::General,now).is_none());
        let (save,work)=cache.begin_edit(after,new,ShotMode::General,now).unwrap();
        assert_eq!(save.scope,after);
        assert!(matches!(work,Work::Save{before,after}
            if before==first_record && after.mode==ShotMode::General));
        assert!(!cache.finish(old_save,Some(stale_record),now));
        assert_eq!(cache.view(Some(after),now).confirmed,None);
    }

    #[test]
    fn m27y_saver_shot_policy_rejects_future_witness_and_stale_confirmation(){
        let now=Instant::now();
        let future=now+Duration::from_secs(1);
        let a=ShotOwner::synthetic(11,1);
        let mut cache=Cache::default();
        cache.bind(Some(a));
        let (read,_)=cache.begin_read(future).unwrap();
        let general=Policy{mode:ShotMode::General,..Policy::initial(a.owner)};
        cache.finish(read,Some(general),future);
        // Future witness relative to `now` must never be treated as fresh/confirmed.
        let view=cache.view(Some(a),now);
        assert_eq!(view.confirmed,None);
        assert_eq!(view.mode,None);
        // At `future`, the confirmation is valid until MAX_AGE elapses.
        assert_eq!(cache.view(Some(a),future).confirmed,Some(ShotMode::General));
        assert_eq!(cache.view(Some(a),future+MAX_AGE).confirmed,None);
    }
}
