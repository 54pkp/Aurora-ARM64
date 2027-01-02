//! Revocable, read-only input for the next native saver UI lane.
//! No automatic opt-in, directory fallback, shared media or network service.
//! Call current/poll only after the existing saver ROOT safety gate, and
//! revoke immediately on leave/lock/QA/wake/session/policy changes. The worker
//! owns every relative filename and handle; the UI receives bounded pixels.
use super::{FileStamp, fd, open_dir_no_symlinks, stamp, supported, viewer_dir_stamp};
use crate::builtin::store::Store;
use model::AppId;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_APPS:usize=1024;
const MAX_ENTRIES:usize=4096;
const MAX_SHOTS:usize=20;
const MAX_BYTES:u64=16<<20;
const MAX_SOURCE_PIXELS:u64=8_388_608;
const MAX_DIM:u32=8192;
const MAX_W:u32=960;
const MAX_H:u32=540;
const MAX_OUTPUT_PIXELS:usize=MAX_SHOTS*MAX_W as usize*MAX_H as usize;
const WORK_LIMIT:Duration=Duration::from_secs(8);
const LEASE_LIMIT:Duration=Duration::from_millis(700);
const CHECK_PERIOD:Duration=Duration::from_millis(500);
const DISPLAY_AGE:Duration=Duration::from_millis(1100);
const RETRY:Duration=Duration::from_secs(5);
const FULL_SCAN:Duration=Duration::from_secs(15);

#[derive(Clone,Copy,Default,Eq,PartialEq)]
pub(in crate::bigpicture) enum ShotMode { #[default] None, All, General }

// Only an actual confirmed account preference from the next UI lane may
// construct this input. A pending edit, absent value or default is None.
#[derive(Clone,Copy,Eq,PartialEq)]
pub(in crate::bigpicture) struct ConfirmedShotChoice {
    pub(in crate::bigpicture) owner:model::SteamId,
    pub(in crate::bigpicture) revision:u64,
    pub(in crate::bigpicture) mode:ShotMode,
}
#[derive(Clone,Copy)]
pub(in crate::bigpicture) struct ShotContext {
    // The existing full saver ROOT gate, not merely a visible widget.
    pub(in crate::bigpicture) normal:bool,
    pub(in crate::bigpicture) qa:bool,
    pub(in crate::bigpicture) locked:bool,
    pub(in crate::bigpicture) wake:u64,
    pub(in crate::bigpicture) visit:u64,
}
#[derive(Clone,Eq,PartialEq)]
pub(in crate::bigpicture) struct ShotAuthorization {
    owner:model::SteamId, login:u64, connection:u64, wake:u64, visit:u64,
    preference:ConfirmedShotChoice, catalog_turn:u64, playing_revision:u64,
    root:PathBuf,
    // Exact eligible current apps and General cache generations; no paths.
    apps:BTreeMap<AppId,u64>,
    general_unknown:bool,
}

impl ShotAuthorization {
    /// Reconstruct from actual current session, confirmed preference and
    /// currently permitted/visible game IDs on every caller frame. The UI
    /// must provide its actual hidden/parental gate, not all cached games.
    pub(in crate::bigpicture) fn current(
        state:&client::State, steam_root:&Path, choice:Option<ConfirmedShotChoice>,
        context:ShotContext, visible:&BTreeSet<AppId>, store:Option<&Store>,
    )->Option<Self>{
        let choice=choice?;
        let owner=crate::offline_ui::session_owner(state)?;
        if choice.owner!=owner || choice.revision==0 || choice.mode==ShotMode::None
            || !context.normal || context.qa || context.locked || !state.online()
            || state.phase!=client::state::Phase::LoggedIn
            || state.connection_attempt.is_some() || state.launch_epoch==0
            || state.catalog_license_epoch!=state.launch_epoch
            || state.playing.is_some() || state.launching.is_some()
            || !personal_owner(owner) || !valid_root(steam_root)
            || visible.len()>MAX_APPS {return None;}
        let family_status=state.family.as_ref()?.as_ref().ok()?;
        if !client::family::status_matches_viewer(owner,family_status)
            ||(family_status.family.is_some()&&family_status.role!=model::FamilyRole::Adult){return None;}
        let catalog=state.current_catalog_license.as_ref()?;
        if catalog.owner!=owner || catalog.epoch!=state.launch_epoch || catalog.turn==0
            || catalog.turn==state.catalog_license_retired_turn || catalog.apps.is_none(){return None;}
        let owned=state.apps.as_ref()?;
        let mut apps=BTreeMap::new();
        let mut general_unknown=false;
        for &app in visible {
            if !state.has_current_catalog_license(app)
                || !owned.get(&app).is_some_and(|row|row.app_id==app && row.kind.eq_ignore_ascii_case("game")){
                continue;
            }
            let family=client::family::inspect(state,app);
            if !family.is_owned_by_viewer() && !matches!(family.ownership,client::family::Ownership::NoFamily){continue;}
            if choice.mode==ShotMode::General{
                match store.and_then(|store|store.saver_shot_general_receipt(state,app)){
                    Some((generation,true))=>{apps.insert(app,generation);}
                    Some((_,false))=>{},
                    None=>general_unknown=true,
                }
            }else{apps.insert(app,0);}
        }
        Some(Self{owner,login:state.launch_epoch,connection:state.connection_attempt_floor,
            wake:context.wake,visit:context.visit,preference:choice,catalog_turn:catalog.turn,
            playing_revision:state.playing_revision,root:steam_root.to_owned(),apps,general_unknown})
    }
}
fn personal_owner(owner:model::SteamId)->bool{
    let account=model::account_id(owner);
    account!=0 && model::account_to_steam_id(account)==owner
}
fn valid_root(root:&Path)->bool{
    root.is_absolute() && root.parent().is_some() && root.as_os_str().as_bytes().len()<=4096
        && root.components().count()<=64
        && root.components().all(|c|matches!(c,Component::RootDir|Component::Normal(_)))
}
#[derive(Clone,Copy,Eq,PartialEq,Hash)]
pub(in crate::bigpicture) struct ShotId([u8;32]);
#[cfg(test)]
impl ShotId {
    pub(in crate::bigpicture) fn synthetic(byte:u8)->Self{Self([byte;32])}
}
pub(in crate::bigpicture) struct SaverShot {
    pub(in crate::bigpicture) id:ShotId,
    pub(in crate::bigpicture) app:AppId,
    pub(in crate::bigpicture) pixels:egui::ColorImage,
}
pub(in crate::bigpicture) enum ShotReadout<'a>{
    Pending,Ready(&'a [SaverShot]),Empty,Unavailable,
}

struct Lease { revoked:AtomicBool, seen:Mutex<Instant> }
impl Lease {
    fn new(now:Instant)->Self{Self{revoked:AtomicBool::new(false),seen:Mutex::new(now)}}
    fn renew(&self,now:Instant){
        if !self.revoked.load(Ordering::Acquire){
            if let Ok(mut seen)=self.seen.lock(){*seen=now;}
        }
    }
    fn revoke(&self){self.revoked.store(true,Ordering::Release);}
    fn current_at(&self,now:Instant)->bool{
        !self.revoked.load(Ordering::Acquire) && self.seen.lock().ok()
            .is_some_and(|seen|now.saturating_duration_since(*seen)<LEASE_LIMIT)
    }
    fn current(&self)->bool{self.current_at(Instant::now())}
}
struct Work<'a>{lease:&'a Lease,started:Instant}
impl<'a> Work<'a>{
    fn new(lease:&'a Lease)->Self{Self{lease,started:Instant::now()}}
    fn check(&self)->io::Result<()>{
        if self.lease.current() && self.started.elapsed()<WORK_LIMIT{Ok(())}
        else{Err(io::ErrorKind::Interrupted.into())}
    }
}
fn invalid()->io::Error{io::ErrorKind::InvalidData.into()}
fn optional<T>(result:io::Result<T>)->io::Result<Option<T>>{
    match result{Ok(value)=>Ok(Some(value)),Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(None),Err(e)=>Err(e)}
}

// A bind mount can bypass dev/inode checks without a symlink. Use the
// kernel's own held-FD mount identity, not a path string or device label.
fn mount_id(file:&File,work:&Work<'_>)->io::Result<u64>{
    use std::os::fd::AsRawFd;
    work.check()?;
    let mut bytes=Vec::new();
    File::open(format!("/proc/self/fdinfo/{}",file.as_raw_fd()))?
        .take(4097).read_to_end(&mut bytes)?;
    if bytes.len()>4096{return Err(invalid());}
    let text=std::str::from_utf8(&bytes).map_err(|_|invalid())?;
    let mut ids=text.lines().filter_map(|line|line.strip_prefix("mnt_id:"));
    let id=ids.next().and_then(|v|v.trim().parse::<u64>().ok()).filter(|id|*id!=0).ok_or_else(invalid)?;
    if ids.next().is_some(){return Err(invalid());}
    work.check()?; Ok(id)
}
fn name_ok(name:&OsStr)->bool{
    let mut parts=Path::new(name).components();
    matches!(parts.next(),Some(Component::Normal(n)) if n==name) && parts.next().is_none()
}
fn dir_stamp(file:&File)->io::Result<FileStamp>{viewer_dir_stamp(&file.metadata()?).ok_or_else(invalid)}
fn user_owned(meta:&fs::Metadata)->bool{meta.uid()==unsafe{libc::geteuid()}}
fn same_mount(file:&File,mount:u64,dev:u64,work:&Work<'_>)->io::Result<()>{
    if file.metadata()?.dev()!=dev || mount_id(file,work)?!=mount{Err(invalid())}else{Ok(())}
}
fn child_dir(parent:&File,name:&OsStr,mount:u64,dev:u64,personal:bool,work:&Work<'_>)->io::Result<Option<File>>{
    work.check()?;
    if !name_ok(name){return Err(invalid());}
    let opened=optional(OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY|libc::O_NOFOLLOW)
        .open(fd(parent).join(name)))?;
    if let Some(dir)=&opened{
        let meta=dir.metadata()?;
        if !meta.is_dir() || (personal && !user_owned(&meta)){return Err(invalid());}
        same_mount(dir,mount,dev,work)?;
        dir_stamp(dir)?;
    }
    work.check()?;Ok(opened)
}
struct Remote { handle:File,chain:Vec<FileStamp>,mount:u64,dev:u64 }
impl Remote {
    fn open(scope:&ShotAuthorization,work:&Work<'_>)->io::Result<Option<Self>>{
        work.check()?;
        if !valid_root(&scope.root) || !personal_owner(scope.owner){return Err(invalid());}
        // Reject symlinks even above Steam root; never canonicalize/follow them.
        let mut dir=open_dir_no_symlinks(&scope.root)?.ok_or_else(invalid)?;
        let mount=mount_id(&dir,work)?;
        let dev=dir.metadata()?.dev();
        let mut chain=vec![dir_stamp(&dir)?];
        let account=model::account_id(scope.owner).to_string();
        for (name,personal) in [("userdata",false),(account.as_str(),true),("760",true),("remote",true)]{
            let Some(next)=child_dir(&dir,OsStr::new(name),mount,dev,personal,work)?else{return Ok(None);};
            chain.push(dir_stamp(&next)?);
            dir=next;
        }
        Ok(Some(Self{handle:dir,chain,mount,dev}))
    }
    fn current(&self,scope:&ShotAuthorization,work:&Work<'_>)->io::Result<Self>{
        work.check()?;
        let live=Self::open(scope,work)?.ok_or_else(invalid)?;
        if live.chain!=self.chain || live.mount!=self.mount || live.dev!=self.dev
            || dir_stamp(&self.handle)?!=*self.chain.last().ok_or_else(invalid)?{
            return Err(invalid());
        }
        same_mount(&self.handle,self.mount,self.dev,work)?;
        Ok(live)
    }
}
struct GameDir { app:AppId,app_dir:File,shots:File,app_stamp:FileStamp,shots_stamp:FileStamp }
impl GameDir {
    fn open(remote:&Remote,app:AppId,work:&Work<'_>)->io::Result<Option<Self>>{
        if app==0{return Err(invalid());}
        let app_name=app.to_string();
        let Some(app_dir)=child_dir(&remote.handle,OsStr::new(&app_name),remote.mount,remote.dev,true,work)?
            else{return Ok(None);};
        let Some(shots)=child_dir(&app_dir,OsStr::new("screenshots"),remote.mount,remote.dev,true,work)?
            else{return Ok(None);};
        let app_stamp=dir_stamp(&app_dir)?;
        let shots_stamp=dir_stamp(&shots)?;
        Ok(Some(Self{app,app_dir,shots,app_stamp,shots_stamp}))
    }
    fn current(&self,remote:&Remote,work:&Work<'_>)->io::Result<()>{
        work.check()?;
        let live=Self::open(remote,self.app,work)?.ok_or_else(invalid)?;
        if live.app_stamp!=self.app_stamp || live.shots_stamp!=self.shots_stamp
            || dir_stamp(&self.app_dir)?!=self.app_stamp || dir_stamp(&self.shots)?!=self.shots_stamp{
            return Err(invalid());
        }
        same_mount(&self.app_dir,remote.mount,remote.dev,work)?;
        same_mount(&self.shots,remote.mount,remote.dev,work)
    }
}
fn file_stamp(meta:&fs::Metadata,dev:u64)->Option<FileStamp>{
    if !user_owned(meta)||meta.nlink()!=1||meta.dev()!=dev||meta.len()>MAX_BYTES
        ||!(0..1_000_000_000).contains(&meta.mtime_nsec()){return None;}
    stamp(meta)
}
// Ranking holds bounded metadata, never an open directory per losing entry.
struct RankedCandidate { directory:usize,name:OsString,stamp:FileStamp }
struct Candidate { dir:Arc<GameDir>,name:OsString,stamp:FileStamp }
impl Candidate{
    fn named_stamp(&self,remote:&Remote,work:&Work<'_>)->io::Result<FileStamp>{
        work.check()?;
        if !name_ok(&self.name)||!supported(Path::new(&self.name)){return Err(invalid());}
        file_stamp(&fs::symlink_metadata(fd(&self.dir.shots).join(&self.name))?,remote.dev).ok_or_else(invalid)
    }
    fn open(&self,remote:&Remote,work:&Work<'_>)->io::Result<Option<File>>{
        self.dir.current(remote,work)?;
        if self.named_stamp(remote,work)?!=self.stamp{return Err(invalid());}
        work.check()?;
        let file=match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
            .open(fd(&self.dir.shots).join(&self.name)){
            Ok(file)=>file,
            Err(e) if e.kind()==io::ErrorKind::PermissionDenied=>{
                // Withhold only this file, not a failed directory or identity check.
                self.dir.current(remote,work)?;
                if self.named_stamp(remote,work)?!=self.stamp{return Err(invalid());}
                work.check()?;
                return Ok(None);
            }
            Err(e)=>return Err(e),
        };
        self.verify(remote,&file,work)?;
        Ok(Some(file))
    }
    fn verify(&self,remote:&Remote,file:&File,work:&Work<'_>)->io::Result<()>{
        self.dir.current(remote,work)?;
        same_mount(file,remote.mount,remote.dev,work)?;
        if file_stamp(&file.metadata()?,remote.dev)!=Some(self.stamp)
            || self.named_stamp(remote,work)?!=self.stamp{return Err(invalid());}
        work.check()
    }
    fn id(&self,owner:model::SteamId)->ShotId{
        use sha2::{Digest,Sha256};
        let mut h=Sha256::new();h.update(b"aurora.saver.shot.v1");
        h.update(owner.to_le_bytes());h.update(self.dir.app.to_le_bytes());
        let FileStamp(dev,inode,len,sec,nano,(csec,cnano))=self.stamp;
        h.update(dev.to_le_bytes());h.update(inode.to_le_bytes());h.update(len.to_le_bytes());
        h.update(sec.to_le_bytes());h.update(nano.to_le_bytes());h.update(csec.to_le_bytes());h.update(cnano.to_le_bytes());
        ShotId(h.finalize().into())
    }
}

// Read only from the already verified held file. Encoded bytes, decoded
// pixels and final aggregate are independently bounded, and only true JPEG
// or PNG is accepted. No sidecar or path-based decoding, no file writes.
fn decode_pixels(file:&File,expected:FileStamp,dev:u64,work:&Work<'_>)->io::Result<Option<egui::ColorImage>>{
    work.check()?;
    if file_stamp(&file.metadata()?,dev)!=Some(expected){return Err(invalid());}
    let mut bytes=Vec::new();
    file.take(MAX_BYTES+1).read_to_end(&mut bytes)?;
    work.check()?;
    if bytes.len() as u64!=expected.2 || bytes.len() as u64>MAX_BYTES
        || file_stamp(&file.metadata()?,dev)!=Some(expected){return Err(invalid());}
    decode_screen_bytes(&bytes,work)
}
// Cache only a definitive rejection by the bounded image reader. Read
// errors, permission failures and expired work are not bad-image proofs.
fn decode_screen_bytes(bytes:&[u8],work:&Work<'_>)->io::Result<Option<egui::ColorImage>>{
    match decode_bytes(bytes,work){
        Ok(image)=>Ok(Some(image)),
        Err(e) if e.kind()==io::ErrorKind::InvalidData=>{work.check()?;Ok(None)},
        Err(e)=>Err(e),
    }
}
fn decode_bytes(bytes:&[u8],work:&Work<'_>)->io::Result<egui::ColorImage>{
    work.check()?;
    if bytes.is_empty()||bytes.len() as u64>MAX_BYTES{return Err(invalid());}
    let format=image::guess_format(bytes).map_err(|_|invalid())?;
    if !matches!(format,image::ImageFormat::Png|image::ImageFormat::Jpeg){return Err(invalid());}
    let reader=||{
        let mut r=image::ImageReader::with_format(Cursor::new(bytes),format);
        let mut limits=image::Limits::default();
        limits.max_image_width=Some(MAX_DIM);limits.max_image_height=Some(MAX_DIM);
        limits.max_alloc=Some(64<<20);r.limits(limits);r
    };
    let (w,h)=reader().into_dimensions().map_err(|_|invalid())?;
    if w==0||h==0||w>MAX_DIM||h>MAX_DIM||u64::from(w)*u64::from(h)>MAX_SOURCE_PIXELS{return Err(invalid());}
    work.check()?;
    let mut img=reader().decode().map_err(|_|invalid())?;
    if img.width()!=w||img.height()!=h{return Err(invalid());}
    if w>MAX_W||h>MAX_H{img=img.thumbnail(MAX_W,MAX_H);}
    let rgba=img.to_rgba8();
    let size=[rgba.width() as usize,rgba.height() as usize];
    if size[0]==0||size[1]==0||size[0]>MAX_W as usize||size[1]>MAX_H as usize{return Err(invalid());}
    work.check()?;
    Ok(egui::ColorImage::from_rgba_unmultiplied(size,rgba.as_raw()))
}
// This metadata-only cache lives inside one authorized worker/lease. Full
// file identity (including ctime), app, name and held mount distinguish
// replacements and equal names across games. Each generation contains only
// candidates actually encountered in a bounded scan. No paths or pixels
// survive revocation, and failed names still undergo held-file verification.
#[derive(Clone, Eq, PartialEq, Hash)]
struct RejectedDecode { app:AppId, name:OsString, stamp:FileStamp, mount:u64 }
#[derive(Default)]
struct DecodeFailures {
    previous:HashSet<RejectedDecode>,
    current:HashSet<RejectedDecode>,
}
impl DecodeFailures {
    fn begin_scan(&mut self){self.previous=std::mem::take(&mut self.current);}
    fn read_once(
        &mut self,key:RejectedDecode,
        decode:impl FnOnce()->io::Result<Option<egui::ColorImage>>,
        verify:impl FnOnce()->io::Result<()>,
    )->io::Result<Option<egui::ColorImage>>{
        let decoded=if self.previous.contains(&key){Ok(None)}else{decode()};
        // Even a known corrupt image must pass the same live directory,
        // mount, and file checks. An invalid witness is still fatal.
        verify()?;
        match decoded{
            Ok(None)=>{self.current.insert(key);Ok(None)},
            Ok(Some(pixels))=>Ok(Some(pixels)),
            // A transient read failure with a valid witness withholds only
            // this candidate, but can retry on the next bounded scan.
            Err(_)=>Ok(None),
        }
    }
}
struct Verified { candidate:Candidate, file:File }
type DirectoryWitness = (AppId, Option<(FileStamp,FileStamp)>);
struct Snapshot {
    remote:Remote, proofs:Vec<Verified>, images:Arc<[SaverShot]>, scanned:Instant, checked:Instant,
    // A valid top-N also depends on authorized directories that had no
    // selected pixels. Retain only their bounded stamp witnesses, no files.
    directories:Vec<DirectoryWitness>,
}
impl Snapshot {
    fn verify(&self,scope:&ShotAuthorization,work:&Work<'_>)->io::Result<Option<Instant>>{
        // Start time, not mailbox or final-check time, bounds the freshness
        // of the earliest file witness in a multi-image validation.
        let checked=Instant::now();
        let live=self.remote.current(scope,work)?;
        // A new save in any authorized app changes the claimed top-N.
        // Distinguish a content-only change in the same verified directory
        // from replacement of a selected file or of its directory identity.
        // Neither may publish old pixels. Ordinary additions or removals
        // rescan on the next bounded command instead of entering backoff.
        let mut changed_apps=BTreeSet::new();
        for &(app,before) in &self.directories {
            work.check()?;
            if !scope.apps.contains_key(&app){return Err(invalid());}
            let after=GameDir::open(&live,app,work)?.map(|dir|(dir.app_stamp,dir.shots_stamp));
            if before==after{continue;}
            changed_apps.insert(app);
            // An absent album has no pixels to retain. Distinct live identities
            // are still rejected wherever we held selected images.
            let Some((new_app,new_shots))=after else{continue;};
            for proof in self.proofs.iter().filter(|p|p.candidate.dir.app==app){
                let Some((old_app,old_shots))=before else{return Err(invalid());};
                let same_identity=|a:FileStamp,b:FileStamp|a.0==b.0&&a.1==b.1;
                if !same_identity(old_app,new_app)||!same_identity(old_shots,new_shots){
                    return Err(invalid());
                }
                same_mount(&proof.file,live.mount,live.dev,work)?;
                // Read the name first: an unlinked held file may have nlink=0.
                // A name that still exists must match the original held proof.
                let Some(named)=optional(proof.candidate.named_stamp(&live,work))?
                    else{continue;};
                if named!=proof.candidate.stamp
                    || file_stamp(&proof.file.metadata()?,live.dev)!=Some(proof.candidate.stamp){
                    return Err(invalid());
                }
            }
        }
        for proof in &self.proofs{
            let app=proof.candidate.dir.app;
            if !scope.apps.contains_key(&app){return Err(invalid());}
            if !changed_apps.contains(&app){proof.candidate.verify(&live,&proof.file,work)?;}
        }
        // Recheck the observed chain again after the held-file checks.
        self.remote.current(scope,work)?;
        work.check()?;
        if !changed_apps.is_empty(){return Ok(None);}
        if checked.elapsed()>=DISPLAY_AGE{return Err(invalid());}
        Ok(Some(checked))
    }
}

#[cfg(test)]
fn scan(scope:&ShotAuthorization,work:&Work<'_>)->io::Result<Option<Snapshot>>{
    scan_with_failures(scope,work,&mut DecodeFailures::default())
}
fn scan_with_failures(scope:&ShotAuthorization,work:&Work<'_>,failures:&mut DecodeFailures)->io::Result<Option<Snapshot>>{
    work.check()?;
    failures.begin_scan();
    if scope.preference.mode==ShotMode::None||scope.preference.owner!=scope.owner
        || scope.preference.revision==0||!personal_owner(scope.owner)||scope.apps.len()>MAX_APPS{return Err(invalid());}
    if scope.apps.is_empty(){return Ok(None);}
    let Some(remote)=Remote::open(scope,work)?else{return Ok(None);};
    let mut candidates:Vec<RankedCandidate>=Vec::new();
    let mut examined=0;
    let mut withheld=false;
    let mut directories=Vec::new();
    // Only explicitly permitted app IDs are opened, never shared media or
    // other users, cloud roots, thumbnails, recordings, or an arbitrary path.
    for &app in scope.apps.keys(){
        work.check()?;
        let live=remote.current(scope,work)?;
        let Some(dir)=GameDir::open(&live,app,work)?else{
            directories.push((app,None));continue;
        };
        let directory=directories.len();
        directories.push((app,Some((dir.app_stamp,dir.shots_stamp))));
        for entry in fs::read_dir(fd(&dir.shots))?{
            work.check()?;
            examined+=1;if examined>MAX_ENTRIES{return Err(invalid());}
            let entry=entry?;
            let name=entry.file_name();
            if !name_ok(&name)||!supported(Path::new(&name)){continue;}
            let meta=fs::symlink_metadata(fd(&dir.shots).join(&name))?;
            let Some(stamp)=file_stamp(&meta,remote.dev)else{withheld=true;continue;};
            candidates.push(RankedCandidate{directory,name,stamp});
        }
        dir.current(&remote,work)?;
    }
    // MAX_ENTRIES already bounds the metadata. Rank first, but apply the
    // top-twenty cap to verified images, not to names before decode/open.
    // Corrupt or unreadable names must not displace older verified images.
    candidates.sort_unstable_by(|a,b|(b.stamp.3,b.stamp.4).cmp(&(a.stamp.3,a.stamp.4))
        .then_with(||directories[a.directory].0.cmp(&directories[b.directory].0))
        .then_with(||a.name.cmp(&b.name)));
    let mut images=Vec::new();let mut proofs=Vec::new();let mut total=0usize;
    for ranked in candidates{
        work.check()?;
        // Re-open the configured owner chain and the exact observed album
        // before each read. A replacement is never a skippable bad image.
        let (app,before)=directories[ranked.directory];
        let live=remote.current(scope,work)?;
        let dir=GameDir::open(&live,app,work)?.ok_or_else(invalid)?;
        if Some((dir.app_stamp,dir.shots_stamp))!=before{return Err(invalid());}
        let candidate=Candidate{dir:Arc::new(dir),name:ranked.name,stamp:ranked.stamp};
        let Some(file)=candidate.open(&live,work)?else{withheld=true;continue;};
        let key=RejectedDecode{app,name:candidate.name.clone(),stamp:candidate.stamp,mount:remote.mount};
        let Some(pixels)=failures.read_once(key,
            ||decode_pixels(&file,candidate.stamp,remote.dev,work),
            ||{work.check()?;let post=remote.current(scope,work)?;candidate.verify(&post,&file,work)}
        )?else{withheld=true;continue;};
        total=total.checked_add(pixels.pixels.len()).ok_or_else(invalid)?;
        if total>MAX_OUTPUT_PIXELS{return Err(invalid());}
        images.push(SaverShot{id:candidate.id(scope.owner),app:candidate.dir.app,pixels});
        proofs.push(Verified{candidate,file});
        if images.len()==MAX_SHOTS{break;}
    }
    // The top twenty is a claim about one complete bounded scan. Reject
    // directory swaps/new arrivals anywhere in its permitted app set before
    // publishing rather than silently choosing from the old partial order.
    let live=remote.current(scope,work)?;
    for &(app,before) in &directories{
        work.check()?;
        let after=GameDir::open(&live,app,work)?.map(|dir|(dir.app_stamp,dir.shots_stamp));
        if before!=after{return Err(invalid());}
    }
    remote.current(scope,work)?;
    if images.is_empty(){return if withheld{Err(invalid())}else{Ok(None)};}
    let now=Instant::now();
    let mut snapshot=Snapshot{remote,proofs,images:Arc::from(images),scanned:now,checked:now,directories};
    snapshot.checked=snapshot.verify(scope,work)?.ok_or_else(invalid)?;
    Ok(Some(snapshot))
}

enum ReplyKind {Ready(Arc<[SaverShot]>),Pending,Empty,Unavailable}
struct Reply {kind:ReplyKind,checked:Instant}
fn can_show(current:&ShotAuthorization,observed:&ShotAuthorization,active:bool,
    checked:Instant,now:Instant)->bool{
    current==observed && active && now.checked_duration_since(checked).is_some_and(|age|age<DISPLAY_AGE)
}
struct Worker {
    scope:ShotAuthorization, lease:Arc<Lease>, send:mpsc::SyncSender<()>,
    receive:mpsc::Receiver<Reply>, thread:JoinHandle<()>, inflight:bool,
}
static ACTIVE:AtomicBool=AtomicBool::new(false);
struct WorkerSeat;
impl WorkerSeat{
    fn claim()->Option<Self>{ACTIVE.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).ok().map(|_|Self)}
}
impl Drop for WorkerSeat{fn drop(&mut self){ACTIVE.store(false,Ordering::Release);}}
impl Worker {
    fn start(scope:ShotAuthorization,ctx:&egui::Context,now:Instant)->Option<Self>{
        let seat=WorkerSeat::claim()?;
        let lease=Arc::new(Lease::new(now));
        let (send,receive_work)=mpsc::sync_channel::<()>(1);
        let (send_reply,receive)=mpsc::sync_channel::<Reply>(1);
        let live=lease.clone();let request=scope.clone();let wake=ctx.clone();
        let thread=thread::Builder::new().name("saver-owned-shots".into()).spawn(move||{
            let _seat=seat;
            let mut cache:Option<Snapshot>=None;
            let mut failures=DecodeFailures::default();
            while live.current(){
                match receive_work.recv_timeout(Duration::from_millis(200)){
                    Ok(())=>{},
                    Err(mpsc::RecvTimeoutError::Timeout)=>continue,
                    Err(mpsc::RecvTimeoutError::Disconnected)=>break,
                }
                let work=Work::new(&live);
                let (kind,checked)=if let Some(s)=cache.as_ref(){
                    if s.scanned.elapsed()>=FULL_SCAN{
                        // Two-phase full refresh: discard old worker pixels,
                        // signal Pending so UI drops its last shared Arc,
                        // then wait for the next authorized command to scan.
                        cache=None;(ReplyKind::Pending,Instant::now())
                    }else{
                        match s.verify(&request,&work){
                            Ok(Some(at))=>(ReplyKind::Ready(s.images.clone()),at),
                            Ok(None)=>{cache=None;(ReplyKind::Pending,Instant::now())},
                            Err(_)=>{cache=None;(ReplyKind::Unavailable,Instant::now())},
                        }
                    }
                }else{
                    match scan_with_failures(&request,&work,&mut failures){
                        Ok(Some(s))=>{let images=s.images.clone();let at=s.checked;cache=Some(s);(ReplyKind::Ready(images),at)},
                        Ok(None) if !request.general_unknown=>(ReplyKind::Empty,Instant::now()),
                        _=>(ReplyKind::Unavailable,Instant::now()),
                    }
                };
                if !live.current(){break;}
                if send_reply.try_send(Reply{kind,checked}).is_err(){break;}
                wake.request_repaint();
            }
        }).ok()?;
        Some(Self{scope,lease,send,receive,thread,inflight:false})
    }
    fn revoke(&self){self.lease.revoke();}
}
#[derive(Default)]
pub(in crate::bigpicture) struct SaverShotSource{
    scope:Option<ShotAuthorization>,worker:Option<Worker>,cached:Option<Reply>,next:Option<Instant>,
}
impl Drop for SaverShotSource{fn drop(&mut self){self.revoke();}}
impl SaverShotSource{
    /// Call immediately on saver lifetime loss (even if no further draw).
    /// No blocking join. A retiring worker retains the globally bounded seat
    /// until no filesystem operation can continue.
    pub(in crate::bigpicture) fn revoke(&mut self){
        if let Some(worker)=self.worker.take() {
            // Flag the exact lease before disconnecting both mailboxes. A
            // ready reply left in an old mailbox must drop its pixel Arc now,
            // not wait for a later enabled visit to poll the retired worker.
            // Dropping the JoinHandle does not wait or release WorkerSeat.
            worker.revoke();
        }
        self.scope=None;self.cached=None;self.next=None;
    }

    /// Only pass fresh current authorization; None never starts or renews
    /// a read. Borrowed pixels expire if not verified just before publication;
    /// callers must retire UI textures when this returns non-Ready.
    pub(in crate::bigpicture) fn poll<'a>(&'a mut self,current:Option<ShotAuthorization>,ctx:&egui::Context)->ShotReadout<'a>{
        let now=Instant::now();
        // Independent ROOT/QA check at the admission boundary, even if a
        // caller has retained a previously authorized scope.
        let current=if ctx.viewport_id()!=egui::ViewportId::ROOT || crate::bigpicture::qa_state::ui_enabled(ctx)
            || !crate::bigpicture::handoff::focused(ctx){None}else{current};
        if self.scope!=current{
            self.revoke();self.scope=current;
        }
        if let Some(worker)=self.worker.as_mut(){
            let current=self.scope.as_ref()==Some(&worker.scope) && !worker.lease.revoked.load(Ordering::Acquire);
            if current && worker.lease.current(){worker.lease.renew(now);}else{worker.revoke();self.cached=None;}
            if let Ok(reply)=worker.receive.try_recv(){
                worker.inflight=false;
                if current && worker.lease.current(){
                    self.next=Some(now+if matches!(&reply.kind,ReplyKind::Ready(_)|ReplyKind::Pending){CHECK_PERIOD}else{RETRY});
                    self.cached=Some(reply);
                }
            }
        }
        if self.worker.as_ref().is_some_and(|worker|worker.thread.is_finished()){
            let old=self.worker.take().expect("finished saver worker");
            let current=self.scope.as_ref()==Some(&old.scope) && !old.lease.revoked.load(Ordering::Acquire);
            let _=old.thread.join();
            self.cached=None;
            if current{self.next=Some(now+RETRY);}
        }
        let Some(scope)=self.scope.as_ref()else{return ShotReadout::Unavailable;};
        if scope.apps.is_empty(){
            return if scope.general_unknown{ShotReadout::Unavailable}else{ShotReadout::Empty};
        }
        let due=self.next.is_none_or(|next|now>=next);
        if self.worker.is_none() && due{
            self.worker=Worker::start(scope.clone(),ctx,now);
            if self.worker.is_none(){self.next=Some(now+CHECK_PERIOD);}
        }
        if let Some(worker)=self.worker.as_mut(){
            if worker.scope==*scope && worker.lease.current() && !worker.inflight && due{
                match worker.send.try_send(()){
                    Ok(())=>{
                        worker.inflight=true;
                        if self.cached.as_ref().is_some_and(|c|!matches!(&c.kind,ReplyKind::Ready(_))){self.cached=None;}
                    },
                    Err(_)=>{worker.revoke();self.cached=None;self.next=Some(now+RETRY);}
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        // Sample after draining the worker mailbox. A future check witness
        // must not be admitted by saturating subtraction.
        let paint_at=Instant::now();
        match self.cached.as_ref(){
            Some(reply) if self.worker.as_ref().is_some_and(|w|w.scope==*scope&&w.lease.current())=>{
                match &reply.kind{
                    ReplyKind::Ready(images) if self.worker.as_ref().is_some_and(|w|
                        can_show(scope,&w.scope,w.lease.current(),reply.checked,paint_at))=>ShotReadout::Ready(images),
                    ReplyKind::Empty=>ShotReadout::Empty,
                    ReplyKind::Unavailable=>ShotReadout::Unavailable,
                    _=>ShotReadout::Pending,
                }
            }
            _=>ShotReadout::Pending,
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::time::UNIX_EPOCH;

    const A:u64=76561197960265735;
    const B:u64=76561197960265736;
    fn choice(owner:u64,mode:ShotMode)->ConfirmedShotChoice{ConfirmedShotChoice{owner,revision:1,mode}}
    fn context()->ShotContext{ShotContext{normal:true,qa:false,locked:false,wake:7,visit:9}}
    fn state(owner:u64)->client::State{
        use client::{Event,Link};
        let mut state=client::State::default();
        state.apply(&Event::LoggedIn{steam_id:owner,account:"fixture".into()});
        state.apply(&Event::LaunchEpoch{owner,epoch:11});
        state.apply(&Event::Link(Link::Online));
        state.apps=Some(BTreeMap::from([
            (42,model::OwnedApp{app_id:42,kind:"game".into(),..Default::default()}),
            (43,model::OwnedApp{app_id:43,kind:"game".into(),..Default::default()}),
            (44,model::OwnedApp{app_id:44,kind:"dlc".into(),..Default::default()}),
        ]));
        for apps in [None,Some(Arc::new(BTreeSet::from([42,44])))]{
            state.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense{owner,epoch:11,turn:2,apps}));
        }
        state.apply(&Event::Family{steam_id:owner,result:Ok(model::FamilyStatus::default())});
        state
    }
    #[test]
    fn w52_saver_shots_current_explicit_owner_scope_denies_default_unknown_and_relogin(){
        let mut state=state(A);
        let path=Path::new("/synthetic-fixture");
        let visible=BTreeSet::from([42,43,44]);
        let valid=choice(A,ShotMode::All);
        assert!(!personal_owner(A+(1u64<<32))); // no alias through low account bits
        for denied in [None,Some(choice(A,ShotMode::None)),Some(choice(B,ShotMode::All))]{
            assert!(ShotAuthorization::current(&state,path,denied,context(),&visible,None).is_none());
        }
        for denied in [ShotContext{qa:true,..context()},ShotContext{locked:true,..context()},
            ShotContext{normal:false,..context()}]{
            assert!(ShotAuthorization::current(&state,path,Some(valid),denied,&visible,None).is_none());
        }
        let allowed=ShotAuthorization::current(&state,path,Some(valid),context(),&visible,None).unwrap();
        assert_eq!(allowed.apps.keys().copied().collect::<Vec<_>>(),[42]); // no license/DLC outside scope
        let general=ShotAuthorization::current(&state,path,Some(choice(A,ShotMode::General)),context(),&visible,None).unwrap();
        assert!(general.apps.is_empty() && general.general_unknown);
        let mut source=SaverShotSource::default();
        assert!(matches!(source.poll(None,&egui::Context::default()),ShotReadout::Unavailable));
        assert!(source.worker.is_none());
        // Readout proof cannot survive a future scope even if app/path equal.
        let now=Instant::now();
        assert!(can_show(&allowed,&allowed,true,now,now));
        for changed in [
            ShotAuthorization{owner:B,..allowed.clone()},ShotAuthorization{login:12,..allowed.clone()},
            ShotAuthorization{connection:1,..allowed.clone()},ShotAuthorization{wake:8,..allowed.clone()},
            ShotAuthorization{visit:10,..allowed.clone()},
            ShotAuthorization{preference:ConfirmedShotChoice{revision:2,..valid},..allowed.clone()},
            ShotAuthorization{apps:BTreeMap::new(),..allowed.clone()},
        ]{assert!(!can_show(&changed,&allowed,true,now,now));}
        assert!(!can_show(&allowed,&allowed,false,now,now));
        assert!(!can_show(&allowed,&allowed,true,now,now+DISPLAY_AGE));
        assert!(!can_show(&allowed,&allowed,true,now+Duration::from_millis(1),now));
        assert!(can_show(&allowed,&allowed,true,now,now+DISPLAY_AGE-Duration::from_millis(1)));
        let lease=Lease::new(now);
        assert!(lease.current_at(now));
        assert!(!lease.current_at(now+LEASE_LIMIT));
        lease.revoke();assert!(!lease.current_at(now));
        state.apply(&client::Event::LoggedIn{steam_id:A,account:"fixture".into()});
        assert!(ShotAuthorization::current(&state,path,Some(valid),context(),&visible,None).is_none());
        state.apply(&client::Event::Link(client::Link::Online));
        assert!(ShotAuthorization::current(&state,path,Some(valid),context(),&visible,None).is_none());
    }
    // Filesystem-only fixture: synthetic temp root, never user's Steam root.
    fn fixture_scope(root:&Path,owner:u64,apps:&[AppId])->ShotAuthorization{
        ShotAuthorization{owner,login:1,connection:0,wake:1,visit:1,preference:choice(owner,ShotMode::All),
            catalog_turn:1,playing_revision:0,root:root.to_owned(),
            apps:apps.iter().copied().map(|id|(id,0)).collect(),general_unknown:false}
    }
    #[test]
    fn w52_saver_revocation_drops_a_ready_reply_without_a_later_poll() {
        let now = Instant::now();
        let scope = fixture_scope(Path::new("/synthetic"), model::account_to_steam_id(1), &[42]);
        let lease = Arc::new(Lease::new(now));
        let (send, receive_work) = mpsc::sync_channel(1);
        let (send_reply, receive) = mpsc::sync_channel(1);
        let pixels: Arc<[SaverShot]> = Arc::from(vec![SaverShot {
            id: ShotId::synthetic(1), app: 42,
            pixels: egui::ColorImage::filled([2, 2], egui::Color32::RED),
        }]);
        let retained = Arc::downgrade(&pixels);
        let reply = |images| Reply { kind: ReplyKind::Ready(images), checked: now };
        assert!(send_reply.try_send(reply(pixels.clone())).is_ok());
        let worker = Worker { scope: scope.clone(), lease: lease.clone(), send, receive,
            thread: thread::spawn(|| {}), inflight: true };
        let mut source = SaverShotSource { scope: Some(scope), worker: Some(worker),
            cached: Some(reply(pixels)), next: Some(now) };
        assert!(retained.upgrade().is_some());
        source.revoke();
        assert!(!lease.current_at(now));
        assert!(retained.upgrade().is_none(), "both cached and undrained pixels must be dropped");
        assert!(matches!(receive_work.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        assert!(source.worker.is_none() && source.cached.is_none() && source.scope.is_none());
    }

    #[test]
    fn w53_m42b_saver_return_cannot_use_pending_pixels_from_an_old_visit() {
        let now=Instant::now();
        let ctx=egui::Context::default();
        let old=fixture_scope(Path::new("/synthetic-fixture"), A, &[42]);
        // Same root/account but a new login and page visit; no eligible
        // albums in the new fixture, so poll cannot start filesystem work.
        let new=ShotAuthorization {
            login:old.login+1, connection:old.connection+1, visit:old.visit+1,
            apps:BTreeMap::new(), ..old.clone()
        };
        let lease=Arc::new(Lease::new(now));
        let (send,receive_work)=mpsc::sync_channel(1);
        let (send_reply,receive)=mpsc::sync_channel(1);
        let images:Arc<[SaverShot]>=Arc::from(vec![SaverShot {
            id:ShotId::synthetic(1), app:42,
            pixels:egui::ColorImage::filled([2,2],egui::Color32::RED),
        }]);
        let held=Arc::downgrade(&images);
        let reply=|images| Reply{kind:ReplyKind::Ready(images),checked:now};
        let worker=Worker{scope:old.clone(),lease:lease.clone(),send,receive,
            thread:thread::spawn(||{}),inflight:true};
        let mut source=SaverShotSource{scope:Some(old),worker:Some(worker),
            cached:Some(reply(images.clone())),next:Some(now)};
        // A repaint can be skipped between closing and re-entering, so both
        // the queued old result and the previously visible Arc must retire
        // on the first poll of the new authorization.
        assert!(send_reply.try_send(reply(images)).is_ok());
        let mut visible=false;
        let mut empty=false;
        let mut output=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui|{
            visible=crate::bigpicture::handoff::focused(ui.ctx())
                && !crate::bigpicture::qa_state::ui_enabled(ui.ctx());
            empty=matches!(source.poll(Some(new.clone()),ui.ctx()),ShotReadout::Empty);
        });
        crate::test_textures::finish_frame(&ctx,&mut output);
        assert!(visible && empty);
        assert_eq!(source.scope.as_ref().map(|scope|scope.login),Some(new.login));
        assert!(!lease.current_at(now));
        assert!(held.upgrade().is_none());
        assert!(matches!(receive_work.try_recv(),Err(mpsc::TryRecvError::Disconnected)));
        assert!(source.worker.is_none() && source.cached.is_none());
    }

    fn shot_dir(root:&Path,owner:u64,app:AppId)->PathBuf{
        root.join("userdata").join(model::account_id(owner).to_string()).join("760").join("remote")
            .join(app.to_string()).join("screenshots")
    }
    fn encoded(color:[u8;3])->Vec<u8>{
        let mut bytes=Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(12,8,image::Rgb(color)))
            .write_to(&mut bytes,image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }
    fn shot(root:&Path,owner:u64,app:AppId,name:&str,color:[u8;3])->PathBuf{
        let dir=shot_dir(root,owner,app);fs::create_dir_all(&dir).unwrap();
        let path=dir.join(name);fs::write(&path,encoded(color)).unwrap();path
    }
    // Stands in for a synthetic UI continuously renewing this test lease;
    // the production expiry/revocation path uses the real now and is tested above.
    fn fixture_lease()->Lease{Lease::new(Instant::now()+WORK_LIMIT)}
    #[test]
    fn w52_saver_shots_owned_numeric_source_links_and_stamp_replacement(){
        use std::os::unix::fs::symlink;
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let mine=shot(&root,A,42,"same.png",[255,0,0]);
        let theirs=shot(&root,B,42,"same.png",[0,255,0]);
        shot(&root,A,43,"not-authorized.png",[0,0,255]);
        let source_a=fixture_scope(&root,A,&[42]);
        let source_b=fixture_scope(&root,B,&[42]);
        let lease=fixture_lease();let work=Work::new(&lease);
        let a=scan(&source_a,&work).unwrap().unwrap();
        let b=scan(&source_b,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(a.images.len(),1);assert_eq!(b.images.len(),1);
        assert!(a.images[0].id!=b.images[0].id);
        assert_eq!(a.images[0].pixels.pixels[0],egui::Color32::RED);
        assert_eq!(b.images[0].pixels.pixels[0],egui::Color32::GREEN);
        // Other paths under own root are never a source.
        let album=mine.parent().unwrap();
        let recording=album.parent().unwrap().join("recordings");
        let cloud=album.parent().unwrap().join("cloud");
        fs::create_dir_all(&recording).unwrap();fs::create_dir_all(&cloud).unwrap();
        fs::write(recording.join("clip.png"),encoded([0,0,255])).unwrap();
        fs::write(cloud.join("cloud.png"),encoded([0,0,255])).unwrap();
        symlink(&theirs,album.join("symlink.png")).unwrap();
        fs::hard_link(&theirs,album.join("hardlink.png")).unwrap();
        let current=scan(&source_a,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(current.images.len(),1);
        assert_eq!(current.images[0].pixels.pixels[0],egui::Color32::RED);
        assert!(current.images[0].id==a.images[0].id);
        assert!(same_mount(&current.remote.handle,current.remote.mount+1,current.remote.dev,&Work::new(&lease)).is_err());

        // Replacing the actual original at the same path (even with same
        // length/time) cannot reuse the old held proof or opaque ID.
        let replacement=album.join("replacement.png");
        fs::copy(&mine,&replacement).unwrap();
        let mtime=fs::metadata(&mine).unwrap().modified().unwrap();
        OpenOptions::new().write(true).open(&replacement).unwrap()
            .set_times(fs::FileTimes::new().set_modified(mtime)).unwrap();
        fs::rename(&replacement,&mine).unwrap();
        assert!(current.verify(&source_a,&Work::new(&lease)).is_err());
        let replaced=scan(&source_a,&Work::new(&lease)).unwrap().unwrap();
        assert!(replaced.images[0].id!=current.images[0].id);
        // A symlinked numeric app directory cannot expose another account.
        let fake=shot_dir(&root,A,55).parent().unwrap().to_owned();
        symlink(shot_dir(&root,B,42).parent().unwrap(),&fake).unwrap();
        assert!(scan(&fixture_scope(&root,A,&[55]),&Work::new(&lease)).is_err());
        let alias=root.join("alias-root");symlink(&root,&alias).unwrap();
        assert!(scan(&fixture_scope(&alias,A,&[42]),&Work::new(&lease)).is_err());
        assert!(scan(&fixture_scope(&root,A,&[]),&Work::new(&lease)).unwrap().is_none());
        lease.revoke();
        assert!(scan(&source_a,&Work::new(&lease)).is_err());
    }
    #[test]
    fn m26c_saver_new_save_in_previously_empty_permitted_album_retires_top_set(){
        // Synthetic only: no real screenshot/device and no personal root.
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let lease=fixture_lease();
        shot(&root,A,42,"older.png",[255,0,0]);
        // Already-existing album has no selected candidate yet. Its own
        // directory stamp, not the shared remote root, will change.
        fs::create_dir_all(shot_dir(&root,A,43)).unwrap();
        let scope=fixture_scope(&root,A,&[42,43]);
        let snapshot=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(snapshot.images.len(),1);
        assert_eq!(snapshot.images[0].app,42);
        assert!(snapshot.verify(&scope,&Work::new(&lease)).unwrap().is_some());
        shot(&root,A,43,"adjacent.png",[0,0,255]);
        assert!(snapshot.verify(&scope,&Work::new(&lease)).unwrap().is_none());
        let refreshed=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(refreshed.images.len(),2);
        assert!(refreshed.images.iter().any(|shot|shot.app==43));
        assert!(refreshed.images[0].id!=refreshed.images[1].id);
        // A further save in an already selected album also retires the
        // aggregate without treating an unchanged held file as replacement.
        shot(&root,A,42,"next.png",[0,255,0]);
        assert!(refreshed.verify(&scope,&Work::new(&lease)).unwrap().is_none());
        let next=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(next.images.len(),3);
    }

    #[test]
    fn m31v_saver_moved_or_unlinked_shot_retires_snapshot_and_rescans(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let moved=shot(&root,A,42,"moved.png",[255,0,0]);
        let remaining=shot(&root,A,42,"remaining.png",[0,255,0]);
        let scope=fixture_scope(&root,A,&[42]);
        let lease=fixture_lease();
        let snapshot=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(snapshot.images.len(),2);
        fs::rename(&moved,moved.with_extension("bak")).unwrap();
        assert!(snapshot.verify(&scope,&Work::new(&lease)).unwrap().is_none());
        let refreshed=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(refreshed.images.len(),1);
        assert_eq!(refreshed.images[0].pixels.pixels[0],egui::Color32::GREEN);
        fs::remove_file(remaining).unwrap();
        assert!(refreshed.verify(&scope,&Work::new(&lease)).unwrap().is_none());
        assert!(scan(&scope,&Work::new(&lease)).unwrap().is_none());
    }

    #[test]
    fn m31v_saver_missing_album_rescans_but_replaced_album_fails_closed(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        shot(&root,A,42,"old.png",[255,0,0]);
        let album=shot_dir(&root,A,42);
        let scope=fixture_scope(&root,A,&[42]);
        let lease=fixture_lease();
        let snapshot=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        fs::rename(&album,album.with_file_name("retired-screenshots")).unwrap();
        assert!(snapshot.verify(&scope,&Work::new(&lease)).unwrap().is_none());
        assert!(scan(&scope,&Work::new(&lease)).unwrap().is_none());
        shot(&root,A,42,"new.png",[0,255,0]);
        assert!(snapshot.verify(&scope,&Work::new(&lease)).is_err());
    }

    #[test]
    fn m31v_saver_unreadable_shot_withheld_without_losing_readable_shots(){
        use std::os::unix::fs::PermissionsExt as _;
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let unreadable=shot(&root,A,42,"unreadable.png",[255,0,0]);
        let readable=shot(&root,A,42,"readable.png",[0,255,0]);
        fs::set_permissions(&unreadable,fs::Permissions::from_mode(0o000)).unwrap();
        // Effective privileges (e.g. root) can legitimately bypass mode 000.
        // Assert the behavior the real open admits; non-privileged runs cover EACCES.
        let denied=match File::open(&unreadable){
            Ok(_)=>false,
            Err(e)=>{assert_eq!(e.kind(),io::ErrorKind::PermissionDenied);true}
        };
        let scope=fixture_scope(&root,A,&[42]);
        let lease=fixture_lease();
        let partial=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(partial.images.len(),if denied{1}else{2});
        assert!(partial.images.iter().any(|shot|shot.pixels.pixels[0]==egui::Color32::GREEN));
        fs::set_permissions(&readable,fs::Permissions::from_mode(0o000)).unwrap();
        if denied{
            assert!(matches!(scan(&scope,&Work::new(&lease)),Err(e) if e.kind()==io::ErrorKind::InvalidData));
        }else{
            assert_eq!(scan(&scope,&Work::new(&lease)).unwrap().unwrap().images.len(),2);
        }
    }

    #[test]
    fn w52_saver_shots_complete_top_twenty_corrupt_and_size_caps(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let lease=fixture_lease();
        for i in 0..21u64{
            let path=shot(&root,A,42,&format!("shot{i}.png"),[i as u8,0,0]);
            OpenOptions::new().write(true).open(path).unwrap()
                .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH+Duration::from_secs(1000+i))).unwrap();
        }
        let scope=fixture_scope(&root,A,&[42]);
        let only=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(only.images.len(),20);
        assert_eq!(only.proofs[0].candidate.name,OsString::from("shot20.png"));
        assert_eq!(only.proofs[19].candidate.name,OsString::from("shot1.png"));
        assert!(only.images.iter().map(|x|x.pixels.pixels.len()).sum::<usize>()<=MAX_OUTPUT_PIXELS);
        let dir=shot_dir(&root,A,43);fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("corrupt.png"),b"not image").unwrap();
        let oversized=File::create(dir.join("too-big.png")).unwrap();oversized.set_len(MAX_BYTES+1).unwrap();
        assert!(scan(&fixture_scope(&root,A,&[43]),&Work::new(&lease)).is_err());
        assert!(decode_bytes(b"not image",&Work::new(&lease)).is_err());
        // Valid PNG signature/IHDR with a huge dimension claim (CRC repaired)
        // must fail before allocating a full decoded image.
        let mut huge=encoded([1,2,3]);
        huge[16..20].copy_from_slice(&8192u32.to_be_bytes());
        huge[20..24].copy_from_slice(&8192u32.to_be_bytes());
        let mut crc=0xffff_ffffu32;
        for b in &huge[12..29]{crc^=u32::from(*b);for _ in 0..8{crc=(crc>>1)^(0xedb88320 & 0u32.wrapping_sub(crc&1));}}
        huge[29..33].copy_from_slice(&(!crc).to_be_bytes());
        assert!(decode_bytes(&huge,&Work::new(&lease)).is_err());

    }

    #[test]
    fn m46f_saver_shots_fill_from_verified_older_images_after_bad_head(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let lease=fixture_lease();
        let red=shot(&root,A,42,"older-a.png",[255,0,0]);
        let green=shot(&root,A,43,"older-b.png",[0,255,0]);
        let set_mtime=|p:&Path,secs|
            OpenOptions::new().write(true).open(p).unwrap()
                .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH+Duration::from_secs(secs))).unwrap();
        set_mtime(&red,1000);
        set_mtime(&green,1000);
        let album=shot_dir(&root,A,43);
        for i in 0..MAX_SHOTS{
            let path=album.join(format!("corrupt-{i:02}.png"));
            fs::write(&path,b"not a PNG").unwrap();
            set_mtime(&path,1001+i as u64);
        }
        let scope=fixture_scope(&root,A,&[42,43]);
        let snapshot=scan(&scope,&Work::new(&lease)).unwrap().unwrap();
        assert_eq!(snapshot.images.iter().map(|image|image.app).collect::<Vec<_>>(),[42,43]);
        assert_eq!(snapshot.images[0].pixels.pixels[0],egui::Color32::RED);
        assert_eq!(snapshot.images[1].pixels.pixels[0],egui::Color32::GREEN);
        assert!(snapshot.verify(&scope,&Work::new(&lease)).unwrap().is_some());
    }

    #[test]
    fn m54m_saver_repeated_rejected_decode_does_not_displace_same_name_valid_shots(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let lease=fixture_lease();
        let red=shot(&root,A,42,"same.png",[255,0,0]);
        let green=shot(&root,A,43,"same.png",[0,255,0]);
        let album=shot_dir(&root,A,43);
        let thumbnails=album.join("thumbnails");
        fs::create_dir_all(&thumbnails).unwrap();
        fs::write(thumbnails.join("same.png"),encoded([0,0,255])).unwrap();
        let corrupt=album.join("bad.png");
        fs::write(&corrupt,b"corrupt").unwrap();
        fs::write(album.join("empty.png"),b"").unwrap();
        let now=UNIX_EPOCH+Duration::from_secs(1000);
        for p in [&red,&green,&corrupt, &album.join("empty.png")]{
            OpenOptions::new().write(true).open(p).unwrap()
                .set_times(fs::FileTimes::new().set_modified(now)).unwrap();
        }
        let scope=fixture_scope(&root,A,&[42,43]);
        let mut failures=DecodeFailures::default();
        let first=scan_with_failures(&scope,&Work::new(&lease),&mut failures).unwrap().unwrap();
        assert_eq!(first.images.iter().map(|s|s.app).collect::<Vec<_>>(),[42,43]);
        assert_ne!(first.images[0].id.0,first.images[1].id.0);
        assert_eq!(first.images[0].pixels.pixels[0],egui::Color32::RED);
        assert_eq!(first.images[1].pixels.pixels[0],egui::Color32::GREEN);
        assert_eq!(failures.current.len(),1);
        let rejected=failures.current.iter().next().unwrap().clone();
        assert_eq!(rejected.name,OsString::from("bad.png"));
        let refreshed=scan_with_failures(&scope,&Work::new(&lease),&mut failures).unwrap().unwrap();
        assert_eq!(refreshed.images.len(),2);
        assert!(failures.current.contains(&rejected));
        // Rename a newly encoded real image over the bad entry, preserving
        // its mtime. The full stamp must not treat that replacement as bad.
        let replacement=album.join(".replacement.png");
        fs::write(&replacement,encoded([0,0,255])).unwrap();
        OpenOptions::new().write(true).open(&replacement).unwrap()
            .set_times(fs::FileTimes::new().set_modified(now)).unwrap();
        fs::rename(&replacement,&corrupt).unwrap();
        assert!(refreshed.verify(&scope,&Work::new(&lease)).unwrap().is_none());
        let recovered=scan_with_failures(&scope,&Work::new(&lease),&mut failures).unwrap().unwrap();
        assert_eq!(recovered.images.len(),3);
        assert!(recovered.images.iter().any(|s|s.app==43&&s.pixels.pixels[0]==egui::Color32::BLUE));
        assert!(failures.current.is_empty());
    }
    #[test]
    fn m54m_decode_cache_is_identity_scoped_and_preserves_verify_and_retry(){
        use std::cell::Cell;
        let lease=fixture_lease();let work=Work::new(&lease);
        let key=RejectedDecode{app:42,name:"same.png".into(),stamp:FileStamp(1,2,7,1000,0,(1000,1)),mount:9};
        let attempts=Cell::new(0);let verified=Cell::new(0);
        let bad=||{attempts.set(attempts.get()+1);decode_screen_bytes(b"corrupt",&work)};
        let verify=||{verified.set(verified.get()+1);Ok(())};
        let mut cache=DecodeFailures::default();
        cache.begin_scan();
        assert!(cache.read_once(key.clone(),bad,verify).unwrap().is_none());
        cache.begin_scan();
        assert!(cache.read_once(key.clone(),bad,verify).unwrap().is_none());
        assert_eq!(attempts.get(),1,"unchanged invalid bytes must not be decoded again");
        assert_eq!(verified.get(),2,"held identity verification is not cached");
        assert!(cache.read_once(key.clone(),||panic!("known bad"),||Err(invalid())).is_err());
        let other=RejectedDecode{app:43,..key.clone()};
        let png=encoded([0,255,0]);
        let pixels=cache.read_once(other,||decode_screen_bytes(&png,&work),verify).unwrap().unwrap();
        assert_eq!(pixels.pixels[0],egui::Color32::GREEN);
        let replacement=RejectedDecode{stamp:FileStamp(1,2,7,1000,0,(1000,2)),..key.clone()};
        let pixels=cache.read_once(replacement.clone(),||decode_screen_bytes(&png,&work),verify).unwrap().unwrap();
        assert_eq!(pixels.pixels[0],egui::Color32::GREEN);
        // A failed read without a deterministic decoder verdict is retryable.
        let transient=RejectedDecode{mount:10,..replacement};
        assert!(cache.read_once(transient.clone(),||Err(io::ErrorKind::PermissionDenied.into()),verify).unwrap().is_none());
        cache.begin_scan();
        assert!(cache.read_once(transient,||decode_screen_bytes(&png,&work),verify).unwrap().is_some());
        assert!(!cache.current.contains(&key));
        lease.revoke();
        assert_eq!(decode_screen_bytes(b"corrupt",&work).unwrap_err().kind(),io::ErrorKind::Interrupted);
    }

    #[test]
    fn m27y_saver_shots_denies_child_family_unknown_family_and_non_loggedin_phase(){
        let path=Path::new("/synthetic-fixture");
        let visible=BTreeSet::from([42]);
        let valid=choice(A,ShotMode::All);

        // Unknown / missing family status fails closed.
        let mut unknown=state(A);
        unknown.family=None;
        assert!(ShotAuthorization::current(&unknown,path,Some(valid),context(),&visible,None).is_none());

        // Errored family status fails closed.
        let mut errored=state(A);
        errored.apply(&client::Event::Family{steam_id:A,result:Err("offline".into())});
        assert!(ShotAuthorization::current(&errored,path,Some(valid),context(),&visible,None).is_none());

        // Child account in a Steam Family fails closed even for personally owned games.
        let child_group=model::Family{
            id:99,
            name:"Fixture".into(),
            members:vec![model::FamilyMember{steam_id:A,role:model::FamilyRole::Child,joined:1,cooldown:0}],
            shared:vec![model::SharedApp{app_id:42,name:"Game".into(),owners:vec![A],excluded:false}],
            shared_available:true,
            ..Default::default()
        };
        let mut child=state(A);
        child.apply(&client::Event::Family{
            steam_id:A,
            result:Ok(model::FamilyStatus{family:Some(child_group.clone()),role:model::FamilyRole::Child,..Default::default()}),
        });
        assert!(ShotAuthorization::current(&child,path,Some(valid),context(),&visible,None).is_none());

        // Adult member in the same verified family is permitted for owned visible games.
        let adult_group=model::Family{
            members:vec![model::FamilyMember{steam_id:A,role:model::FamilyRole::Adult,joined:1,cooldown:0}],
            ..child_group
        };
        let mut adult=state(A);
        adult.apply(&client::Event::Family{
            steam_id:A,
            result:Ok(model::FamilyStatus{family:Some(adult_group),role:model::FamilyRole::Adult,..Default::default()}),
        });
        let allowed=ShotAuthorization::current(&adult,path,Some(valid),context(),&visible,None).unwrap();
        assert_eq!(allowed.apps.keys().copied().collect::<Vec<_>>(),[42]);

        // Non-LoggedIn phase fails closed.
        adult.phase=client::state::Phase::Connecting;
        assert!(ShotAuthorization::current(&adult,path,Some(valid),context(),&visible,None).is_none());
    }
}
