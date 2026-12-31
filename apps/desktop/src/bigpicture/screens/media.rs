//! Local per-game screenshot gallery. Legacy shared pictures require an explicit
//! source toggle and remain read-only.
use super::*;
mod clip_export;
mod crop_review;
mod player;
pub(in crate::bigpicture) mod saver_shots;
#[cfg(test)]
use crate::bigpicture::steam_skin_switch::ActiveSkin;
use crate::bigpicture::steam_skin_views::{
    self, LOCAL_ONLY_BADGE_TEXT, MediaFilterState, MediaItemView,
};
#[cfg(test)]
use crate::bigpicture::steam_skin_views::MediaGalleryLayout;
use crate::bigpicture::steam_ui::modals::zoo;
use crate::bigpicture::system::recording::{
    self, ClipTrimRangeMs, RecordingManager,
};
use crate::builtin::screenshots::Screenshots;
use local::media_manager::{
    MediaKind, ShareMediaAction, ShareMediaOutcome,
};
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::oneshot;


/// Native Storage only: the exact owner/login and the received mount instance,
/// never a drive label or a library-root-derived userdata directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct StorageMediaScope {
    pub(in crate::bigpicture) owner: u64,
    pub(in crate::bigpicture) login: u64,
    pub(in crate::bigpicture) root: PathBuf,
    pub(in crate::bigpicture) steam_root: PathBuf,
    pub(in crate::bigpicture) dev: u64,
    pub(in crate::bigpicture) inode: u64,
    pub(in crate::bigpicture) mount: String,
    pub(in crate::bigpicture) receipt: Instant,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum StorageMediaKind { Screenshots, Recordings, Background }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum StorageMediaState {
    Scanning, Busy, NoAuthorizedContent, Unavailable, Ready,
}

const STORAGE_MEDIA_RECHECK: Duration = Duration::from_secs(15);
const STORAGE_MEDIA_TTL: Duration = Duration::from_secs(45);

impl StorageMediaScope {
    fn valid(&self) -> bool {
        fn absolute(p: &Path) -> bool {
            p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        }
        self.owner as u32 != 0 && self.login != 0 && self.dev != 0 && self.inode != 0
            && !self.mount.is_empty() && absolute(&self.root) && absolute(&self.steam_root)
            && Instant::now().checked_duration_since(self.receipt).is_some()
    }
    fn current_owner(&self, app: &SteamApp) -> bool {
        self.valid() && !app.demo && crate::offline_ui::session_owner(&app.state) == Some(self.owner)
            && app.state.launch_epoch == self.login && self.steam_root == app.local.steam_root
    }
}

// Same deepest unique kernel mount row as Storage's received VolumeKey. Never
// treat another bind/overmount or a removed /run/media volume as the same device.
fn storage_media_covering_mount<'a>(table: &'a str, path: &Path) -> Option<&'a str> {
    let mut best: Option<(usize, Option<&str>)> = None;
    let mut ids = std::collections::HashSet::new();
    let mut root_seen = false;
    for line in table.lines() {
        let mut fields = line.split_ascii_whitespace();
        let id = fields.next()?.parse::<u64>().ok()?;
        fields.next()?.parse::<u64>().ok()?;
        let (major, minor) = fields.next()?.split_once(':')?;
        major.parse::<u32>().ok()?;
        minor.parse::<u32>().ok()?;
        let root = fields.next()?;
        let point = fields.next()?;
        if id == 0 || !ids.insert(id) || !root.starts_with('/') || !point.starts_with('/') { return None; }
        fields.next()?;
        fields.by_ref().find(|field| *field == "-")?;
        fields.next()?; fields.next()?; fields.next()?;
        if fields.next().is_some() { return None; }
        let point = PathBuf::from(point.replace("\\040", " ").replace("\\011", "\t")
            .replace("\\012", "\n").replace("\\134", "\\"));
        root_seen |= point == Path::new("/");
        if !path.starts_with(&point) { continue; }
        let depth = point.components().count();
        if path.starts_with("/run/media") && (!point.starts_with("/run/media") || depth < 5) { continue; }
        if best.is_none_or(|(old, _)| depth > old) { best = Some((depth, Some(line))); }
        else if best.is_some_and(|(old, _)| depth == old) { best = Some((depth, None)); }
    }
    if !root_seen { return None; }
    best?.1
}

fn storage_media_dir_matches(scope: &StorageMediaScope, table: &str, path: &Path, dir: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(opened) = dir.metadata() else { return false; };
    let Ok(named) = std::fs::symlink_metadata(path) else { return false; };
    opened.is_dir() && named.is_dir() && opened.dev() == scope.dev
        && (named.dev(), named.ino()) == (opened.dev(), opened.ino())
        && storage_media_covering_mount(table, path) == Some(scope.mount.as_str())
}

fn storage_media_mount_table(scope: &StorageMediaScope) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    if !scope.valid() { return None; }
    let table = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let dir = open_dir_no_symlinks(&scope.root).ok()??;
    let meta = dir.metadata().ok()?;
    (meta.ino() == scope.inode && storage_media_dir_matches(scope, &table, &scope.root, &dir)).then_some(table)
}

#[derive(Clone)]
struct StorageMediaEntry {
    key: CardThumbKey,
    dir: Arc<File>,
    name: String,
    size: u64,
    duration_ms: Option<u64>,
}
#[derive(Clone)]
enum StorageMediaRead {
    Ready(Arc<Vec<StorageMediaEntry>>, u64),
    NoAuthorizedContent,
    Unavailable,
}
impl StorageMediaRead {
    fn state(&self) -> StorageMediaState {
        match self {
            Self::Ready(..) => StorageMediaState::Ready,
            Self::NoAuthorizedContent => StorageMediaState::NoAuthorizedContent,
            Self::Unavailable => StorageMediaState::Unavailable,
        }
    }
}

fn storage_media_directory(scope:&StorageMediaScope, table:&str, path:&Path) -> Result<Option<Arc<File>>, ()> {
    // Off-volume paths are not searched. A missing real directory has no
    // authorized content; a failed identity/permission check is unavailable.
    if storage_media_covering_mount(table,path) != Some(scope.mount.as_str()) { return Ok(None); }
    let Some(dir) = open_dir_no_symlinks(path).map_err(|_| ())? else { return Ok(None); };
    if !storage_media_dir_matches(scope,table,path,&dir) { return Err(()); }
    Ok(Some(Arc::new(dir)))
}

fn storage_media_entries(
    scope:&StorageMediaScope, table:&str, kind:StorageMediaKind, cancelled:&AtomicBool,
) -> Result<Option<Vec<StorageMediaEntry>>, ()> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let current = || !cancelled.load(Ordering::Acquire);
    let mut add = |dir:&Arc<File>, parent:&Path, name:std::ffi::OsString,
        receipt:Option<&recording::RecordingAssetReceipt>| -> Result<(),()> {
        if !current() { return Err(()); }
        let path = parent.join(&name);
        if storage_media_covering_mount(table,&path) != Some(scope.mount.as_str()) { return Ok(()); }
        let anchored = fd(dir).join(&name);
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(&anchored) {
            Ok(f) => f,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound || e.raw_os_error()==Some(libc::ELOOP) => return Ok(()),
            Err(_) => return Err(()),
        };
        let meta = file.metadata().map_err(|_| ())?;
        let Some(before) = entry_stamp(&name,&meta) else { return Ok(()); };
        if meta.dev()!=scope.dev || !storage_media_dir_matches(scope,table,parent,dir) { return Ok(()); }
        let valid = if let Some(asset) = receipt {
            let mut file = file;
            asset.scope.account==scope.owner && asset.path==path && local::media_manager::clip_has_media_payload(&mut file)
                && recording::owned_recording_stamp_current(asset)
                && resolve_validated_clip_path(parent,&name,&meta).as_ref()==Some(&path)
        } else {
            // Only a real bounded decoder can admit an account screenshot.
            Screenshots::decode_file(file,Some(CARD_THUMB_MAX_SIZE)).is_ok()
        };
        let after = std::fs::symlink_metadata(&anchored).ok().and_then(|m| entry_stamp(&name,&m));
        if valid && after==Some(before) && current()
            && storage_media_dir_matches(scope,table,parent,dir)
            && seen.insert((before.0,before.1)) {
            let label = sanitize_filename(&name);
            out.push(StorageMediaEntry { key:CardThumbKey{path,stamp:before}, dir:dir.clone(),
                name:label, size:before.2, duration_ms:receipt.map(|asset|asset.duration_ms) });
        }
        Ok(())
    };
    match kind {
        StorageMediaKind::Screenshots => {
            let remote=scope.steam_root.join("userdata").join((scope.owner as u32).to_string()).join("760").join("remote");
            let Some(remote_fd)=storage_media_directory(scope,table,&remote)? else { return Ok(None); };
            for game in std::fs::read_dir(fd(&remote_fd)).map_err(|_| ())? {
                if !current() { return Err(()); }
                let game=game.map_err(|_| ())?;
                let name=game.file_name();
                let Some(id)=name.to_str().and_then(|s|s.parse::<u32>().ok()).filter(|&id|id!=0) else { continue; };
                if name!=std::ffi::OsString::from(id.to_string()) || !game.file_type().map_err(|_| ())?.is_dir() { continue; }
                let parent=remote.join(name).join("screenshots");
                let Some(dir)=storage_media_directory(scope,table,&parent)? else { continue; };
                for entry in std::fs::read_dir(fd(&dir)).map_err(|_| ())? {
                    let name=entry.map_err(|_| ())?.file_name();
                    if supported(Path::new(&name)) { add(&dir,&parent,name,None)?; }
                }
            }
            if !storage_media_dir_matches(scope,table,&remote,&remote_fd) { return Err(()); }
        }
        StorageMediaKind::Recordings => {
            let Some(root)=recording::default_recordings_dir() else { return Ok(None); };
            let Some(dir)=storage_media_directory(scope,table,&root)? else { return Ok(None); };
            let index=root.join(".assets-v1");
            if storage_media_covering_mount(table,&index)!=Some(scope.mount.as_str()) { return Err(()); }
            let assets=recording::storage_owned_recording_assets(&root,scope.owner,current,|path| {
                storage_media_covering_mount(table,path)==Some(scope.mount.as_str())
                    && std::fs::symlink_metadata(path).is_ok_and(|m|m.dev()==scope.dev&&!m.file_type().is_symlink())
            })?;
            for (path,asset) in &assets {
                let Some(name)=path.file_name() else { continue; };
                if path.parent()!=Some(root.as_path()) || !is_clip_file(Path::new(name))
                    || local::media_manager::recording_in_scope(name,None).and_then(|(app,_)|app)!=Some(asset.scope.app_id) {continue;}
                add(&dir,&root,name.to_os_string(),Some(asset))?;
            }
            if !storage_media_dir_matches(scope,table,&root,&dir) { return Err(()); }
        }
        StorageMediaKind::Background => return Ok(None),
    }
    if !current() { return Err(()); }
    out.sort_by(|a,b| b.key.stamp.3.cmp(&a.key.stamp.3)
        .then_with(|| b.key.stamp.4.cmp(&a.key.stamp.4)).then_with(|| a.key.path.cmp(&b.key.path)));
    Ok(Some(out))
}

#[derive(Clone)]
struct StorageMediaReadout {
    screenshots: StorageMediaRead,
    recordings: StorageMediaRead,
    recording_volume: Option<bool>,
}
impl StorageMediaReadout {
    fn get(&self,kind:StorageMediaKind)->Option<&StorageMediaRead> {
        match kind { StorageMediaKind::Screenshots=>Some(&self.screenshots),
            StorageMediaKind::Recordings=>Some(&self.recordings),StorageMediaKind::Background=>None }
    }
}

fn storage_media_read(scope:&StorageMediaScope,cancel:&AtomicBool)->Option<StorageMediaReadout> {
    let table=storage_media_mount_table(scope)?;
    let read=|kind| match storage_media_entries(scope,&table,kind,cancel) {
        Ok(Some(entries)) => match entries.iter().try_fold(0u64,|n,e|n.checked_add(e.size)) {
            Some(bytes)=>StorageMediaRead::Ready(Arc::new(entries),bytes),
            None=>StorageMediaRead::Unavailable,
        },
        Ok(None)=>StorageMediaRead::NoAuthorizedContent,
        Err(())=>StorageMediaRead::Unavailable,
    };
    let recording_volume=match recording::default_recordings_dir() {
        Some(root)=>storage_media_directory(scope,&table,&root).ok().map(|dir|dir.is_some()),
        None=>Some(false),
    };
    let result=StorageMediaReadout { screenshots:read(StorageMediaKind::Screenshots), recordings:read(StorageMediaKind::Recordings), recording_volume };
    (!cancel.load(Ordering::Acquire) && storage_media_mount_table(scope).as_deref()==Some(table.as_str())).then_some(result)
}

enum StorageMediaProbePhase {
    Pending(oneshot::Receiver<Option<StorageMediaReadout>>),
    Ready(Instant,Option<StorageMediaReadout>),
}
struct StorageMediaProbe {
    scope:StorageMediaScope,
    cancel:Arc<AtomicBool>,
    phase:StorageMediaProbePhase,
    started:Instant,
    verified:Option<Instant>,
    mount_check:Option<oneshot::Receiver<bool>>,
}
impl Drop for StorageMediaProbe {
    fn drop(&mut self) { self.cancel.store(true,Ordering::Release); }
}
fn start_storage_media_probe(ctx:&egui::Context,scope:&StorageMediaScope)->StorageMediaProbe {
    let (tx,rx)=oneshot::channel();
    let cancel=Arc::new(AtomicBool::new(false));
    let worker_cancel=cancel.clone();
    let expected=scope.clone();
    let wake=ctx.clone();
    let _=std::thread::Builder::new().name("aurora-storage-media".into()).spawn(move|| {
        if !tx.is_closed() {
            let result=storage_media_read(&expected,&worker_cancel);
            if tx.send(result).is_ok() {wake.request_repaint();}
        }
    });
    StorageMediaProbe{scope:scope.clone(),cancel,phase:StorageMediaProbePhase::Pending(rx),started:Instant::now(),verified:None,mount_check:None}
}
type StorageMediaCache=Arc<std::sync::Mutex<StorageMediaProbe>>;
fn storage_media_cache_key(ctx:&egui::Context)->Id {Id::unique(("storage-media-volume",ctx.viewport_id()))}

fn storage_media_readout(ctx:&egui::Context,scope:&StorageMediaScope)->(StorageMediaState,Option<StorageMediaReadout>) {
    if !scope.valid() {return (StorageMediaState::Unavailable,None);}
    let key=storage_media_cache_key(ctx);
    let cache=ctx.data(|d|d.get_temp::<StorageMediaCache>(key));
    let cache=if let Some(cache)=cache {cache} else {
        let cache=Arc::new(std::sync::Mutex::new(start_storage_media_probe(ctx,scope)));
        ctx.data_mut(|d|d.insert_temp(key,cache.clone()));
        cache
    };
    let Ok(mut probe)=cache.try_lock() else {return (StorageMediaState::Scanning,None);};
    if probe.scope!=*scope {
        *probe=start_storage_media_probe(ctx,scope);
    }
    let now=Instant::now();
    if let StorageMediaProbePhase::Pending(rx)=&mut probe.phase {
        let ready=match rx.try_recv() {
            Ok(result)=>Some(result),
            Err(oneshot::error::TryRecvError::Closed)=>Some(None),
            Err(oneshot::error::TryRecvError::Empty)=>None,
        };
        if let Some(result)=ready {
            probe.verified=result.as_ref().map(|_|now);
            probe.phase=StorageMediaProbePhase::Ready(now,result);
        }
        else if now.saturating_duration_since(probe.started)>=STORAGE_MEDIA_TTL {
            probe.cancel.store(true,Ordering::Release);
            probe.phase=StorageMediaProbePhase::Ready(now,None);
        }
    }
    if matches!(&probe.phase,StorageMediaProbePhase::Ready(at,_) if now.saturating_duration_since(*at)>=STORAGE_MEDIA_RECHECK) {
        *probe=start_storage_media_probe(ctx,scope);
    }
    // Keep a live, inexpensive mount-only witness while the actual file
    // inventory is cached. An old readout is never a fresh volume identity.
    if let Some(check)=&mut probe.mount_check {
        match check.try_recv() {
            Ok(true)=>{probe.verified=Some(now);probe.mount_check=None;}
            Ok(false)|Err(oneshot::error::TryRecvError::Closed)=>{
                probe.verified=None;probe.mount_check=None;
                probe.phase=StorageMediaProbePhase::Ready(now,None);
            }
            Err(oneshot::error::TryRecvError::Empty)=>{}
        }
    }
    if matches!(&probe.phase,StorageMediaProbePhase::Ready(_,Some(_))) && probe.mount_check.is_none()
        && probe.verified.is_none_or(|at|now.saturating_duration_since(at)>=Duration::from_millis(750)) {
        let expected=scope.clone();let wake=ctx.clone();let (tx,rx)=oneshot::channel();
        let _=std::thread::Builder::new().name("aurora-storage-media-mount".into()).spawn(move||{
            let current=storage_media_mount_table(&expected).is_some();
            if tx.send(current).is_ok(){wake.request_repaint();}
        });
        probe.mount_check=Some(rx);
    }
    ctx.request_repaint_after(Duration::from_millis(750));
    if matches!(&probe.phase,StorageMediaProbePhase::Ready(_,Some(_)))
        && probe.verified.is_none_or(|at|now.saturating_duration_since(at)>Duration::from_secs(2)) {
        return (StorageMediaState::Scanning,None);
    }
    match &probe.phase {
        StorageMediaProbePhase::Pending(_)=>(StorageMediaState::Scanning,None),
        StorageMediaProbePhase::Ready(_,None)=>(StorageMediaState::Unavailable,None),
        StorageMediaProbePhase::Ready(_,Some(readout))=>(StorageMediaState::Ready,Some(readout.clone())),
    }
}

pub(in crate::bigpicture) fn storage_media_snapshot(ctx:&egui::Context,scope:&StorageMediaScope)
    ->Option<Vec<(StorageMediaKind,u64,u64)>> {
    let (_,readout)=storage_media_readout(ctx,scope);
    let readout=readout?;
    Some(storage_media_counts(&readout))
}

fn storage_media_counts(readout:&StorageMediaReadout)->Vec<(StorageMediaKind,u64,u64)> {
    [StorageMediaKind::Screenshots,StorageMediaKind::Recordings].into_iter().filter_map(|kind| {
        let StorageMediaRead::Ready(entries,bytes)=readout.get(kind)? else{return None;};
        Some((kind,u64::try_from(entries.len()).ok()?,*bytes))
    }).collect()
}

/// Authorized owner-scoped screenshots and recordings on this exact live volume
/// for the same volume-accounting pass. Reuses `storage_media_read` with the
/// existing owner/login/mount proof and decoders; never sums Background status
/// or reserved recording space and never widens read permissions.
pub(in crate::bigpicture) fn storage_media_accounting_files(
    scope: &StorageMediaScope,
) -> Option<Vec<local::storage_breakdown::AccountedMediaFile>> {
    let cancel = AtomicBool::new(false);
    let readout = storage_media_read(scope, &cancel)?;
    let mut files = Vec::new();
    for kind in [StorageMediaKind::Screenshots, StorageMediaKind::Recordings] {
        match readout.get(kind)? {
            StorageMediaRead::Ready(entries, _) => {
                for entry in entries.iter() {
                    files.push(local::storage_breakdown::AccountedMediaFile {
                        path: entry.key.path.clone(),
                        expected_bytes: entry.size,
                    });
                }
            }
            // Confirmed absence / off-volume directory for this indexed kind is
            // a valid zero on this live volume, not a read error.
            StorageMediaRead::NoAuthorizedContent => {}
            // Any unreadable or failed kind keeps media reclassification
            // unverified rather than substituting a partial sum or zero.
            StorageMediaRead::Unavailable => return None,
        }
    }
    Some(files)
}

pub(in crate::bigpicture) fn storage_media_state(ctx:&egui::Context,scope:&StorageMediaScope,kind:StorageMediaKind)->StorageMediaState {
    let (state,readout)=storage_media_readout(ctx,scope);
    if kind==StorageMediaKind::Background {
        // Only report another original same-owner background capture's actual
        // busy state when its storage root belongs to this exact mount. There
        // is no idle retained sealed review in the current capture lifecycle.
        return match readout.as_ref().map(|r|r.recording_volume) {
            Some(Some(false))=>StorageMediaState::NoAuthorizedContent,
            Some(None)=>StorageMediaState::Unavailable,
            Some(Some(true))=>match recording::storage_background_review_state(scope.owner) {
                recording::StorageBackgroundReviewState::Busy=>StorageMediaState::Busy,
                recording::StorageBackgroundReviewState::NoAuthorizedContent=>StorageMediaState::NoAuthorizedContent,
                recording::StorageBackgroundReviewState::Unavailable=>StorageMediaState::Unavailable,
            },
            None=>state,
        };
    }
    readout.as_ref().and_then(|r|r.get(kind)).map_or(state,StorageMediaRead::state)
}

#[derive(Clone)]
struct StorageMediaVisit {
    scope:StorageMediaScope,
    kind:StorageMediaKind,
    epoch:u64,
    page:usize,
    selected:Option<CardThumbKey>,
}

pub(in crate::bigpicture) fn open_storage_media(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,
    scope:&StorageMediaScope,kind:StorageMediaKind)->bool {
    if !is_steam_skin(ctx) || !scope.current_owner(f.app) || ctx.current_pass_index()!=0 || ctx.will_discard()
        || kind==StorageMediaKind::Background || storage_media_state(ctx,scope,kind)!=StorageMediaState::Ready
        || storage_media_mount_table(scope).is_none() {return false;}
    let depth=bp.stack.len();
    let previous=bp.page_focus_epoch;
    bp.open(Page::Media(0),f.now);
    if bp.page()!=Page::Media(0) || bp.stack.len()!=depth+1 || bp.page_focus_epoch==previous {return false;}
    bp.media.storage_visit=Some(StorageMediaVisit{scope:scope.clone(),kind,epoch:bp.page_focus_epoch,page:0,selected:None});
    ctx.request_repaint();
    true
}

fn storage_media_page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,id:AppId)->f32 {
    use super::super::steam_skin::SpPalette;
    let Some(mut visit)=bp.media.storage_visit.clone() else {return f.view.height();};
    let area=f.view.shrink2(vec2(f.pad,12.0*f.s));
    let scale=f.s.max(0.1);
    let p=ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    p.rect_filled(area,egui::CornerRadius::ZERO,SpPalette::GREYNEUTRAL_2);
    let title=match visit.kind {StorageMediaKind::Screenshots=>t!("Screenshots"),
        StorageMediaKind::Recordings=>t!("Game clips"),StorageMediaKind::Background=>t!("Background recording")};
    let current=id==0 && visit.epoch==bp.page_focus_epoch && visit.scope.current_owner(f.app) && is_steam_skin(ui.ctx());
    let (status,readout)=if current {storage_media_readout(ui.ctx(),&visit.scope)}
        else {(StorageMediaState::Unavailable,None)};
    let result=readout.as_ref().and_then(|r|r.get(visit.kind));
    let state=result.map_or(status,StorageMediaRead::state);
    let label=match state {
        StorageMediaState::Scanning=>t!("Loading…"),
        StorageMediaState::Busy=>t!("Recording is busy"),
        StorageMediaState::NoAuthorizedContent=>t!("No items here"),
        StorageMediaState::Unavailable=>t!("Unavailable"),
        StorageMediaState::Ready=>title,
    };
    paint::line(&p,pos2(area.left(),area.top()+24.0*scale),Align2::LEFT_CENTER,title,
        w::font_bold(30.0*scale),SpPalette::HIGH_EMPHASIS,area.width());
    let back=Rect::from_min_size(pos2(area.left(),area.bottom()-54.0*scale),vec2(200.0*scale,48.0*scale));
    let back_id=Id::unique(("storage-media-back",visit.epoch));
    let hit=bp.focus.item(ui,back_id,back,ui.clip_rect(),Place::Page);
    let shown=paint::pill(ui,&f.t,back,None,t!("Back"),Kind::Secondary,&hit,scale,None);
    if hit.focused {bp.focus.ring_around(shown,shown.height()/2.0);}
    if hit.activated && !bp.focus.moved {bp.back(f.now);return f.view.height();}
    bp.preferred=Some(back_id);
    let Some(StorageMediaRead::Ready(entries,bytes))=result else {
        bp.media.card_thumbs=CardThumbCache::default();
        visit.selected=None;
        bp.media.storage_visit=Some(visit);
        paint::line(&p,area.center(),Align2::CENTER_CENTER,label,w::font(20.0*scale),
            SpPalette::HIGH_EMPHASIS,area.width());
        return f.view.height();
    };
    let selected=visit.selected.as_ref().and_then(|key|entries.iter().find(|entry|&entry.key==key));
    let header=selected.map_or_else(||format!("{} · {}",entries.len(),ui::bytes(*bytes)),
        |entry|format!("{} · {}{}",entry.name,ui::bytes(entry.size),entry.duration_ms.map_or(String::new(),|ms|format!(" · {}",media_recording_duration(ms)))));
    paint::line(&p,pos2(area.left(),area.top()+57.0*scale),Align2::LEFT_CENTER,&header,
        w::font(18.0*scale),SpPalette::HIGH_EMPHASIS,area.width());
    if entries.is_empty() {
        paint::line(&p,area.center(),Align2::CENTER_CENTER,t!("No items here"),w::font(20.0*scale),
            SpPalette::HIGH_EMPHASIS,area.width());
        return f.view.height();
    }
    let columns=4usize;
    let gap=12.0*scale;
    let body=Rect::from_min_max(pos2(area.left(),area.top()+80.0*scale),pos2(area.right(),back.top()-60.0*scale));
    if !body.is_positive(){return f.view.height();}
    let width=((body.width()-gap*(columns-1) as f32)/columns as f32).max(1.0);
    let height=(body.height()*0.5-gap).max(1.0);
    let capacity=columns*2;
    let pages=entries.len().div_ceil(capacity);
    visit.page=visit.page.min(pages-1);
    let first=visit.page*capacity;
    if visit.selected.as_ref().is_some_and(|key|!entries.iter().any(|e|&e.key==key)){visit.selected=None;}
    let visible = body.intersect(ui.clip_rect());
    let visible_image = |slot: usize| {
        let x = body.left() + (slot % columns) as f32 * (width + gap);
        let y = body.top() + (slot / columns) as f32 * (height + gap);
        Rect::from_min_size(pos2(x, y), vec2(width, (height - 32.0 * scale).max(0.0)))
            .intersect(visible).is_positive()
    };
    let window: Vec<_> = entries.iter().skip(first).take(capacity).enumerate()
        .filter_map(|(slot, entry)| visible_image(slot).then_some(entry)).collect();
    let keys: Vec<_> = window.iter().map(|entry| &entry.key).collect();
    bp.media.card_thumbs.begin_window(visit.epoch, &keys);
    bp.media.card_thumbs.poll_checked(ui.ctx(), |key| window.iter().any(|entry|
        &entry.key == key && key.path.parent().is_some_and(|root| current_card_key(root, &entry.dir, key))));
    for (slot,entry) in entries.iter().skip(first).take(capacity).enumerate() {
        let col=slot%columns;let row=slot/columns;
        let rect=Rect::from_min_size(pos2(body.left()+col as f32*(width+gap),body.top()+row as f32*(height+gap)),vec2(width,height));
        let card_id=super::private_ui_id(("storage-media-card",visit.epoch,&entry.key.path,entry.key.stamp));
        let hit=bp.focus.item(ui,card_id,rect,body.intersect(ui.clip_rect()),Place::Page);
        if hit.activated&&!bp.focus.moved {visit.selected=Some(entry.key.clone());}
        if slot==0 {bp.preferred=Some(card_id);}
        let fill=if hit.focused {SpPalette::FOCUS_BG}else{SpPalette::GREYNEUTRAL_6};
        let ink=if hit.focused {SpPalette::FOCUS_INK}else{SpPalette::HIGH_EMPHASIS};
        p.rect_filled(rect,egui::CornerRadius::ZERO,fill);
        if visit.selected.as_ref()==Some(&entry.key) {
            p.rect_stroke(rect,egui::CornerRadius::ZERO,egui::Stroke::new(2.0*scale,SpPalette::HIGH_EMPHASIS),egui::StrokeKind::Inside);
        }
        let image=Rect::from_min_max(rect.min,pos2(rect.right(),(rect.bottom()-32.0*scale).max(rect.top())));
        let key=entry.key.clone();
        let dir=entry.dir.clone();
        let expected=visit.scope.clone();
        let thumb=if visible_image(slot) {bp.media.card_thumbs.get_or_try_request(&entry.key,|tx|{
            spawn_card_decode(&f.app._rt,ui.ctx(),tx,move|| {
                // Scoped screenshot browse reads only the original file, never
                // another mount's sidecar or a public/cloud route.
                    let table=storage_media_mount_table(&expected).ok_or(CardThumbError::Unreadable)?;
                    let parent=key.path.parent().ok_or(CardThumbError::Unreadable)?;
                    if !storage_media_dir_matches(&expected,&table,parent,&dir) {return Err(CardThumbError::Unreadable);}
                    let name=key.path.file_name().ok_or(CardThumbError::Unreadable)?;
                    let mut file=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
                        .open(fd(&dir).join(name)).map_err(|_|CardThumbError::Unreadable)?;
                    let meta=file.metadata().map_err(|_|CardThumbError::Unreadable)?;
                    if entry_stamp(name,&meta)!=Some(key.stamp)||storage_media_covering_mount(&table,&key.path)!=Some(expected.mount.as_str()) {
                        return Err(CardThumbError::Unreadable);
                    }
                    let decoded=if is_clip_file(&key.path) {
                        if !local::media_manager::clip_has_media_payload(&mut file){return Err(CardThumbError::Corrupt);}
                        // No ffmpeg/cache write is needed just to review storage.
                        return Err(CardThumbError::NoPreview);
                    }else{Screenshots::decode_file(file,Some(CARD_THUMB_MAX_SIZE)).map_err(|_|CardThumbError::Corrupt)?};
                    if storage_media_mount_table(&expected).as_deref()!=Some(table.as_str())
                        || std::fs::symlink_metadata(fd(&dir).join(name)).ok().and_then(|m|entry_stamp(name,&m))!=Some(key.stamp) {
                        return Err(CardThumbError::Unreadable);
                    }
                    Ok(decoded)
            })
        })}else{CardThumb::Pending};
        if let Some((texture,size))=thumb.texture(){
            let [w,h]=size;let fitted=fit([w,h],image.width(),image.height());
            p.image(texture,Rect::from_center_size(image.center(),vec2(fitted[0],fitted[1])),
                Rect::from_min_max(pos2(0.0,0.0),pos2(1.0,1.0)),Color32::WHITE);
        }else{paint_card_status(&p,image,Some(thumb),scale);}
        let caption=format!("{} · {}",entry.name,ui::bytes(entry.size));
        paint::line(&p,pos2(rect.left()+6.0*scale,rect.bottom()-16.0*scale),Align2::LEFT_CENTER,&caption,
            w::font(16.0*scale),ink,(rect.width()-12.0*scale).max(1.0));
    }
    let mut go=0i8;
    for (delta,text) in [(-1,t!("Previous")),(1,t!("Next"))] {
        let x=if delta<0{area.center().x-220.0*scale}else{area.center().x+20.0*scale};
        let rect=Rect::from_min_size(pos2(x,back.top()-54.0*scale),vec2(200.0*scale,48.0*scale));
        if (delta<0&&visit.page>0)||(delta>0&&visit.page+1<pages) {
            let item=bp.focus.item(ui,Id::unique(("storage-media-page",visit.epoch,delta)),rect,ui.clip_rect(),Place::Page);
            let shown=paint::pill(ui,&f.t,rect,None,text,Kind::Secondary,&item,scale,None);
            if item.focused{bp.focus.ring_around(shown,shown.height()/2.0);}
            if item.activated&&!bp.focus.moved{go=delta;}
        }
    }
    if go!=0{
        visit.page=visit.page.saturating_add_signed(isize::from(go)).min(pages-1);
        visit.selected=None;
        ui.ctx().request_repaint();
    }
    bp.media.storage_visit=Some(visit);
    f.view.height()
}

const PAGE_SIZE: usize = 8;
const MIN_MEDIA_ACTION_PILL_HEIGHT: f32 = 44.0;

use crate::bigpicture::steam_skin_switch::is_steam_skin_ctx as is_steam_skin;

/// Compute `(row_pitch, pill_height, vertical_gap)` for Media action pills,
/// enforcing a handheld-ergonomic `>= 44 px` pill height (Scene 9 / Stage 2 QoL).
fn media_action_pill_metrics(scale: f32) -> (f32, f32, f32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let gap = (6.0 * s).max(4.0);
    let pill_h = (46.0 * s).max(MIN_MEDIA_ACTION_PILL_HEIGHT);
    (pill_h + gap, pill_h, gap)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum MediaTab {
    #[default]
    All,
    Screenshots,
    Clips,
}

impl MediaTab {
    const ALL: [Self; 3] = [Self::All, Self::Screenshots, Self::Clips];

    fn label(self) -> &'static str {
        match self {
            Self::All => t!("All media"),
            Self::Screenshots => t!("Screenshots"),
            Self::Clips => t!("Game clips"),
        }
    }

    fn kind_filter(self) -> Option<MediaKind> {
        match self {
            Self::All => None,
            Self::Screenshots => Some(MediaKind::Screenshot),
            Self::Clips => Some(MediaKind::Clip),
        }
    }

    fn shoulder(self, left: bool, right: bool) -> Option<Self> {
        let delta = match (left, right) {
            (true, false) => Self::ALL.len() - 1,
            (false, true) => 1,
            _ => return None,
        };
        let at = Self::ALL.iter().position(|tab| *tab == self)?;
        Some(Self::ALL[(at + delta) % Self::ALL.len()])
    }

    fn next(self) -> Self {
        match self {
            Self::All => Self::Screenshots,
            Self::Screenshots => Self::Clips,
            Self::Clips => Self::All,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SortOrder {
    #[default]
    Newest,
    Oldest,
    Name,
}

impl SortOrder {
    fn next(self) -> Self {
        match self {
            Self::Newest => Self::Oldest,
            Self::Oldest => Self::Name,
            Self::Name => Self::Newest,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Newest => t!("Newest"),
            Self::Oldest => t!("Oldest"),
            Self::Name => t!("Name"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntrySource {
    Primary,
    GameShots(usize),
    Recordings,
}

// Sorting keeps the established snapshots/keys; the displayed timestamp
// has a separate provenance. A filename alone is not a recording receipt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MediaTime {
    Recorded(u64),
    Modified(u64),
    CloudCreated(u64),
    #[default]
    Unknown,
}

impl MediaTime {
    fn modified(value: Option<SystemTime>) -> Self {
        value.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs()).filter(|&secs| secs != 0)
            .map(Self::Modified).unwrap_or_default()
    }

    fn recording(parsed: Option<u64>, owned: bool, file_time: Option<SystemTime>) -> Self {
        // Only an already admitted exact managed publication gives its
        // producer-assigned recording-name timestamp meaning. It is not a
        // claim about the first decoded frame or the trim/export finish.
        if let Some(secs) = parsed.filter(|&secs| secs != 0
            && SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs)).is_some())
            && owned
        {
            return Self::Recorded(secs);
        }
        Self::modified(file_time)
    }

    fn seconds(self) -> Option<u64> {
        match self {
            Self::Recorded(secs) | Self::Modified(secs) | Self::CloudCreated(secs) if secs != 0 => Some(secs),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MediaEntry {
    thumb_stamp: Option<FileStamp>,
    modified: SystemTime,
    display_time: MediaTime,
    name: std::ffi::OsString,
    size_bytes: u64,
    duration_ms: Option<u64>,
    source: EntrySource,
}

fn cmp_os_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> std::cmp::Ordering {
    use std::os::unix::ffi::OsStrExt;
    let a_lower = a.to_string_lossy().to_lowercase();
    let b_lower = b.to_string_lossy().to_lowercase();
    a_lower
        .cmp(&b_lower)
        .then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

fn compare_media(order: SortOrder, a: (SystemTime, &std::ffi::OsStr), b: (SystemTime, &std::ffi::OsStr))
    -> std::cmp::Ordering
{
    match order {
        SortOrder::Newest => b.0.cmp(&a.0).then_with(|| cmp_os_name(a.1, b.1)),
        SortOrder::Oldest => a.0.cmp(&b.0).then_with(|| cmp_os_name(a.1, b.1)),
        SortOrder::Name => cmp_os_name(a.1, b.1).then_with(|| b.0.cmp(&a.0)),
    }
}

fn sort_entries(entries: &mut [MediaEntry], order: SortOrder) {
    entries.sort_by(|a, b| compare_media(order, (a.modified, &a.name), (b.modified, &b.name)));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageWindow {
    page: usize,
    total_pages: usize,
    start: usize,
    end: usize,
}

fn page_window(index: usize, len: usize, page_size: usize) -> PageWindow {
    if len == 0 || page_size == 0 {
        return PageWindow { page: 0, total_pages: 0, start: 0, end: 0 };
    }
    let clamped = index.min(len - 1);
    let total_pages = len.div_ceil(page_size);
    let page = clamped / page_size;
    let start = page * page_size;
    let end = (start + page_size).min(len);
    PageWindow { page, total_pages, start, end }
}

fn step_page(index: usize, len: usize, page_size: usize, delta: i8) -> usize {
    if len == 0 || page_size == 0 {
        return 0;
    }
    let win = page_window(index, len, page_size);
    if win.total_pages <= 1 || delta == 0 {
        return index.min(len - 1);
    }
    let next_page = if delta < 0 {
        win.page.checked_sub(1).unwrap_or(win.total_pages - 1)
    } else {
        (win.page + 1) % win.total_pages
    };
    next_page * page_size
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotError {
    Missing,
    Corrupt,
}

#[derive(Clone)]
struct Album {
    dir: Option<Arc<File>>,
    path: PathBuf,
    game_shots: Vec<(Arc<File>, PathBuf)>,
    recordings_dir: Option<Arc<File>>,
    recordings_path: Option<PathBuf>,
    names: Vec<std::ffi::OsString>,
    thumb_stamps: Vec<Option<FileStamp>>,
    modified: Vec<SystemTime>,
    display_times: Vec<MediaTime>,
    sizes: Vec<u64>,
    durations: Vec<Option<u64>>,
    sources: Vec<EntrySource>,
    at: usize,
    label: String,
    inspected: Option<FileStamp>,
    selected_id: Option<FileIdentity>,
}

// Only the Linux gallery is compiled (screens.rs). ctime is inode status-change
// time, not creation time; a Windows length/mtime or creation time alone must
// never be used as a version witness for this gallery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FileStamp(u64, u64, u64, i64, i64, (i64, i64));

impl FileStamp {
    fn read(meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let changed = (meta.ctime(), meta.ctime_nsec());
        if meta.ino() == 0 || changed == (0, 0) || !(0..1_000_000_000).contains(&changed.1) {
            return None; // no usable inode/change witness; do not fall back to mtime
        }
        Some(Self(meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec(), changed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity(u64, u64);

fn stamp(meta: &std::fs::Metadata) -> Option<FileStamp> {
    if !meta.is_file() || meta.len() == 0 || meta.len() > 64 << 20 { return None; }
    FileStamp::read(meta)
}

fn identity(meta: &std::fs::Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    meta.is_file().then(|| FileIdentity(meta.dev(), meta.ino()))
}

fn fd(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn allowed(root: &Path, owner: u64, game: AppId) -> bool {
    root.is_absolute() && owner as u32 != 0 && game != 0
}

fn supported(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(name) = path.file_name() else { return false };
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.starts_with(b".") {
        return false;
    }
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or_default();
    ["jpg", "jpeg", "png"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

fn is_clip_file(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(name) = path.file_name() else { return false };
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.starts_with(b".") {
        return false;
    }
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or_default();
    ["mp4", "webm", "mkv"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

fn media_kind_for_path(path: &Path) -> Option<MediaKind> {
    if supported(path) {
        Some(MediaKind::Screenshot)
    } else if is_clip_file(path) {
        Some(MediaKind::Clip)
    } else {
        None
    }
}

fn matches_media_tab(path: &Path, tab: MediaTab) -> bool {
    let Some(kind) = media_kind_for_path(path) else {
        return false;
    };
    tab.kind_filter().is_none_or(|wanted| wanted == kind)
}

fn sanitize_filename(name: &std::ffi::OsStr) -> String {
    let raw = name.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_control()
            || matches!(
                c,
                '\u{061C}' | '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
        {
            continue;
        }
        if matches!(c, ' ' | '\t' | '\u{00A0}' | '\u{3000}') {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out
}

fn display_name(names: &[std::ffi::OsString], at: usize) -> String {
    let Some(current) = names.get(at) else { return String::new() };
    let clean = sanitize_filename(current);
    let base = if clean.is_empty() || clean.starts_with('.') {
        format!("#{}", at + 1)
    } else {
        clean
    };
    let ambiguous = names
        .iter()
        .enumerate()
        .any(|(i, other)| i != at && sanitize_filename(other) == base);
    if ambiguous {
        format!("{base} (#{})", at + 1)
    } else {
        base
    }
}

// The all-record metadata cache must not call display_name (an album scan)
// once per card. Count the exact same sanitized basename collisions in one pass.
fn media_display_titles(names: &[std::ffi::OsString]) -> Vec<String> {
    let clean: Vec<_> = names.iter().map(|name| sanitize_filename(name)).collect();
    let mut counts = std::collections::HashMap::new();
    for label in &clean { *counts.entry(label.as_str()).or_insert(0usize) += 1; }
    clean.iter().enumerate().map(|(i, label)| {
        let base = if label.is_empty() || label.starts_with('.') { format!("#{}", i + 1) } else { label.clone() };
        let own = (label == &base) as usize;
        if counts.get(base.as_str()).copied().unwrap_or(0) > own {
            format!("{base} (#{})", i + 1)
        } else { base }
    }).collect()
}

fn location(root: &Path, owner: u64, game: AppId) -> Option<PathBuf> {
    if !allowed(root, owner, game) {
        return None;
    }
    Some(client::ingame::screenshots_dir(root, owner as u32, game))
}

fn source(root: &Path, owner: u64, game: AppId, shared: bool, config: impl FnOnce() -> PathBuf) -> Option<(PathBuf, PathBuf)> {
    if owner as u32 == 0 {
        return None;
    }
    if game == 0 {
        if shared || !root.is_absolute() { return None; }
        let remote = root.join("userdata").join((owner as u32).to_string()).join("760").join("remote");
        return Some((root.to_owned(), remote));
    }
    if shared {
        let base = config();
        return base.is_absolute().then(|| (base.clone(), base.join("screenshots").join(game.to_string())));
    }
    Some((root.to_owned(), location(root, owner, game)?))
}

// Anchor below the configured root. Follow no links within userdata, including
// when a directory or the selected file is replaced between listing and decoding.
#[cfg(test)]
fn scan(root: &Path, owner: u64, game: AppId, shared: bool, order: SortOrder) -> std::io::Result<Option<Album>> {
    scan_filtered_with_recordings(root, owner, game, shared, order, MediaTab::All, None)
}

fn open_dir_no_symlinks(target: &Path) -> std::io::Result<Option<File>> {
    if !target.is_absolute() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open("/")?;
    for part in target.components() {
        match part {
            Component::RootDir => continue,
            Component::Normal(name) => {
                match OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                    .open(fd(&dir).join(name))
                {
                    Ok(next) => dir = next,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            _ => return Err(std::io::ErrorKind::InvalidInput.into()),
        }
    }
    Ok(Some(dir))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ViewerScope {
    owner: u64,
    game: AppId,
    root: PathBuf,
    login: u64,
    visit: u64,
    shared: bool,
    sort: SortOrder,
    tab: MediaTab,
    publication: u64,
}

#[derive(Default)]
struct ViewerDirs {
    enabled: bool,
    primary: Option<FileStamp>,
    remote: Option<(Arc<File>, PathBuf, FileStamp)>,
    games: Vec<Option<FileStamp>>,
    recordings: Option<FileStamp>,
}

impl ViewerDirs {
    fn opened(&self, dir: &File) -> Option<FileStamp> {
        self.enabled.then(|| dir.metadata().ok()).flatten().as_ref().and_then(viewer_dir_stamp)
    }

    fn unchanged(&self, dir: &File, before: Option<FileStamp>) -> Option<FileStamp> {
        before.filter(|expected| self.opened(dir) == Some(*expected))
    }
}

fn viewer_dir_stamp(meta: &std::fs::Metadata) -> Option<FileStamp> {
    if !meta.is_dir() { return None; }
    FileStamp::read(meta)
}

fn viewer_named_dir(path: &Path) -> Option<FileStamp> {
    viewer_dir_stamp(&std::fs::symlink_metadata(path).ok()?)
}

fn viewer_held_dir(path: &Path, dir: &File, expected: FileStamp) -> bool {
    viewer_named_dir(path) == Some(expected)
        && dir.metadata().ok().as_ref().and_then(viewer_dir_stamp) == Some(expected)
}

fn viewer_checkpoint(current: &impl Fn() -> bool) -> std::io::Result<()> {
    if current() { Ok(()) } else { Err(std::io::ErrorKind::Interrupted.into()) }
}

struct ViewerIndex {
    scope: ViewerScope,
    dirs: ViewerDirs,
    // The album stores the ordered rows. Only keep existing receipts needed
    // for targeted revalidation; never turn the index into authorization.
    assets: std::collections::BTreeMap<PathBuf, recording::RecordingAssetReceipt>,
    receipt_dir: Option<(PathBuf, FileStamp)>,
}

fn scan_filtered(
    root: &Path,
    owner: u64,
    game: AppId,
    shared: bool,
    order: SortOrder,
    tab: MediaTab,
    viewer: Option<ViewerScope>,
    foreground: bool,
    current: &impl Fn() -> bool,
) -> std::io::Result<Option<(Album, Option<ViewerIndex>)>> {
    viewer_checkpoint(current)?;
    let rec_dir = recording::default_recordings_dir();
    // Only a version witness, not a manifest parser or permission. Exact
    // author/job/path validation stays with the recording owner.
    let receipt_before = viewer.as_ref().and_then(|_| {
        let path = rec_dir.as_ref()?.join(".assets-v1");
        let stamp = viewer_named_dir(&path)?;
        Some((path, stamp))
    });
    // The existing cancellable receipt reader uses the same authorization and
    // ambiguity checks; use it only in the fullscreen worker. No disk work
    // for a shared view or screenshot-only fullscreen step's recording side.
    let mut assets = if foreground {
        if !shared && tab != MediaTab::Screenshots {
            match rec_dir.as_deref() {
                Some(dir) => match recording::storage_owned_recording_assets(dir, owner, current,
                    |path| path.starts_with(dir))
                {
                    Ok(assets) => assets,
                    Err(()) if !current() => return Err(std::io::ErrorKind::Interrupted.into()),
                    // Fail closed for recordings; the independent screenshot
                    // directory is still allowed, as in the original scanner.
                    Err(()) => Default::default(),
                },
                None => Default::default(),
            }
        } else { Default::default() }
    } else {
        rec_dir.as_ref().map_or_else(Default::default, |dir| recording::owned_recording_assets(dir, owner))
    };
    viewer_checkpoint(current)?;
    let mut dirs = ViewerDirs { enabled: viewer.is_some(), ..Default::default() };
    let result = scan_filtered_while(root, owner, game, shared, order, tab,
        rec_dir.as_deref(), Some(&assets), &mut dirs, current)?;
    viewer_checkpoint(current)?;
    let proof = viewer.map(|scope| {
        let receipt_dir = receipt_before.filter(|(path, stamp)| viewer_named_dir(path) == Some(*stamp));
        if receipt_dir.is_none() || shared || tab == MediaTab::Screenshots {
            assets.clear();
        } else if game != 0 {
            assets.retain(|_, asset| asset.scope.app_id == game);
        }
        ViewerIndex { scope, dirs, assets, receipt_dir }
    });
    Ok(result.map(|album| (album, proof)))
}

// Historical isolated parser fixtures may exercise the raw directory scanner
// directly; the production entry point always supplies a non-optional owner index.
#[cfg(test)]
fn scan_filtered_with_recordings(root:&Path,owner:u64,game:AppId,shared:bool,order:SortOrder,tab:MediaTab,recordings_root:Option<&Path>)->std::io::Result<Option<Album>>{
    scan_filtered_impl(root, owner, game, shared, order, tab, recordings_root, None)
}

#[cfg(test)]
fn scan_filtered_impl(
    root: &Path,
    owner: u64,
    game: AppId,
    shared: bool,
    order: SortOrder,
    tab: MediaTab,
    recordings_root: Option<&Path>,
    owner_assets: Option<&std::collections::BTreeMap<PathBuf, recording::RecordingAssetReceipt>>,
) -> std::io::Result<Option<Album>> {
    scan_filtered_while(root, owner, game, shared, order, tab, recordings_root, owner_assets,
        &mut ViewerDirs::default(), &|| true)
}

fn scan_filtered_while(
    root: &Path,
    owner: u64,
    game: AppId,
    shared: bool,
    order: SortOrder,
    tab: MediaTab,
    recordings_root: Option<&Path>,
    owner_assets:Option<&std::collections::BTreeMap<PathBuf,recording::RecordingAssetReceipt>>,
    dirs: &mut ViewerDirs,
    current: &impl Fn() -> bool,
) -> std::io::Result<Option<Album>> {
    viewer_checkpoint(current)?;
    let (base, path) = source(root, owner, game, shared, || {
        directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
            .map(|dirs| dirs.config_dir().to_owned()).unwrap_or_else(client::store::config_dir)
    }).ok_or(std::io::ErrorKind::InvalidInput)?;
    let root = base.as_path();

    let mut primary_dir = match OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(root) {
        Ok(d) => Some(d),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(mut dir) = primary_dir.take() {
        let mut found = true;
        for part in path.strip_prefix(root).map_err(|_| std::io::ErrorKind::InvalidInput)?.components() {
            viewer_checkpoint(current)?;
            let Component::Normal(name) = part else { return Err(std::io::ErrorKind::InvalidInput.into()) };
            match OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(fd(&dir).join(name))
            {
                Ok(next) => dir = next,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    found = false;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if found {
            primary_dir = Some(dir);
        }
    }

    let mut files = Vec::new();
    let mut game_shots = Vec::new();
    if game == 0 {
        // Only enumerate the active account's numeric app directories. Keep the open
        // dir alongside its absolute path: two games may have the same basename.
        if let Some(remote) = primary_dir.take().filter(|_| tab != MediaTab::Clips) {
            let remote_before = dirs.opened(&remote);
            let mut games = Vec::new();
            for entry in std::fs::read_dir(fd(&remote))?.flatten() {
                viewer_checkpoint(current)?;
                let name = entry.file_name();
                let Some(id) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else { continue; };
                if id != 0 && name == std::ffi::OsString::from(id.to_string()) { games.push(name); }
            }
            games.sort();
            for game_name in games {
                viewer_checkpoint(current)?;
                let open_child = |p: PathBuf| OpenOptions::new().read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(p);
                let Ok(app_dir) = open_child(fd(&remote).join(&game_name)) else { continue; };
                let Ok(shots) = open_child(fd(&app_dir).join("screenshots")) else { continue; };
                let Ok(entries) = std::fs::read_dir(fd(&shots)) else { continue; };
                let first = files.len();
                let before = dirs.opened(&shots);
                for entry in entries.flatten() {
                    viewer_checkpoint(current)?;
                    let name = entry.file_name();
                    if !supported(Path::new(&name)) { continue; }
                    let Ok(meta) = entry.metadata() else { continue; };
                    let Some(thumb_stamp) = stamp(&meta) else { continue; };
                    files.push(MediaEntry {
                        thumb_stamp: Some(thumb_stamp),
                        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        display_time: MediaTime::modified(meta.modified().ok()),
                        name, size_bytes: meta.len(), duration_ms: None,
                        source: EntrySource::GameShots(game_shots.len()),
                    });
                }
                if files.len() > first {
                    if dirs.enabled { dirs.games.push(dirs.unchanged(&shots, before)); }
                    game_shots.push((Arc::new(shots), path.join(game_name).join("screenshots")));
                }
            }
            dirs.remote = dirs.unchanged(&remote, remote_before)
                .map(|stamp| (Arc::new(remote), path.clone(), stamp));
        }
    }
    if let Some(ref dir) = primary_dir {
        let before = dirs.opened(dir);
        for entry in std::fs::read_dir(fd(dir))? {
            viewer_checkpoint(current)?;
            let Ok(entry) = entry else { continue };
            if !matches_media_tab(&entry.path(), tab) {
                continue;
            }
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) => continue,
                Err(e) => return Err(e),
            };
            if meta.is_file() {
                let name = entry.file_name();
                let thumb_stamp = entry_stamp(&name, &meta);
                let duration_ms = if is_clip_file(Path::new(&name)) {
                    let Some(expected) = thumb_stamp else { continue; };
                    let Ok(mut file) = OpenOptions::new().read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(fd(dir).join(&name)) else { continue; };
                    if file.metadata().ok().and_then(|m| entry_stamp(&name, &m)) != Some(expected)
                        || !local::media_manager::clip_has_media_payload(&mut file) {
                        continue;
                    }
                    viewer_checkpoint(current)?;
                    let duration = local::media_manager::clip_trim_limit_ms(&mut file);
                    viewer_checkpoint(current)?;
                    if std::fs::symlink_metadata(fd(dir).join(&name)).ok()
                        .and_then(|m| entry_stamp(&name, &m)) != Some(expected) {
                        continue;
                    }
                    duration
                } else { None };
                files.push(MediaEntry {
                    thumb_stamp, name, modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    display_time: MediaTime::modified(meta.modified().ok()),
                    size_bytes: meta.len(), duration_ms, source: EntrySource::Primary,
                });
            }
        }
        dirs.primary = dirs.unchanged(dir, before);
    }

    // Merge Aurora local recordings (`$XDG_DATA_HOME/aurora/recordings/`) under
    // `All` and `Clips` tabs with strict `O_NOFOLLOW` checks (Steam VDFs stay 100% read-only).
    let mut recordings_dir = None;
    let mut recordings_path = None;
    if !shared
        && tab != MediaTab::Screenshots
        && let Some(rec_root) = recordings_root
        && rec_root.is_absolute()
        && let Ok(Some(rec_fd)) = open_dir_no_symlinks(rec_root)
    {
        let before = dirs.opened(&rec_fd);
        if let Ok(iter) = std::fs::read_dir(fd(&rec_fd)) {
            let mut entries = Vec::new();
            for entry in iter.flatten() {
                viewer_checkpoint(current)?;
                entries.push(entry);
            }
            viewer_checkpoint(current)?;
            entries.sort_unstable_by_key(|entry| entry.file_name());
            let mut seen = std::collections::HashSet::new();
            for entry in entries {
                viewer_checkpoint(current)?;
                let name = entry.file_name();
                let name_path = Path::new(&name);
                let publication = match owner_assets {
                    Some(assets) => {
                        let Some(asset) = assets.get(&rec_root.join(&name)) else { continue; };
                        if asset.scope.account != owner || (game != 0 && asset.scope.app_id != game) {
                            continue;
                        }
                        Some(asset)
                    }
                    None => None, // isolated raw parser fixtures only
                };
                if !is_clip_file(name_path) {
                    continue;
                }
                let Some((tag, parsed_ts)) = local::media_manager::recording_in_scope(&name, Some(game)) else {
                    continue;
                };
                if publication.is_some_and(|asset| tag != Some(asset.scope.app_id)) { continue; }
                let Ok(mut file) = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(fd(&rec_fd).join(&name))
                else {
                    continue;
                };
                let Ok(meta) = file.metadata() else {
                    continue;
                };
                if !meta.is_file() || meta.len() == 0 {
                    continue;
                }
                use std::os::unix::fs::MetadataExt;
                // Never read a replacement's body after an earlier index lookup.
                let still_owned = |file: &File| publication.is_none_or(|asset|
                    recording::owned_recording_file_current(asset, file));
                if !still_owned(&file) || !local::media_manager::clip_has_media_payload(&mut file) {
                    continue;
                }
                viewer_checkpoint(current)?;
                let duration_ms = recording_scan_duration_ms(
                    local::media_manager::clip_trim_limit_ms(&mut file),
                    publication,
                );
                viewer_checkpoint(current)?;
                if !still_owned(&file) || !seen.insert((meta.dev(), meta.ino())) { continue; }
                let modified = if let Some(parsed_ts) = parsed_ts {
                    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(parsed_ts))
                        .unwrap_or(SystemTime::UNIX_EPOCH)
                } else {
                    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)
                };
                files.push(MediaEntry {
                    thumb_stamp: entry_stamp(&entry.file_name(), &meta),
                    modified,
                    display_time: MediaTime::recording(parsed_ts, publication.is_some(), meta.modified().ok()),
                    name,
                    size_bytes: meta.len(),
                    duration_ms,
                    source: EntrySource::Recordings,
                });
            }
        }
        dirs.recordings = dirs.unchanged(&rec_fd, before);
        recordings_dir = Some(rec_fd);
        recordings_path = Some(rec_root.to_path_buf());
    }

    if primary_dir.is_none() && files.is_empty() {
        return Ok(None);
    }

    viewer_checkpoint(current)?;
    sort_entries(&mut files, order);
    viewer_checkpoint(current)?;
    let modified = files.iter().map(|entry| entry.modified).collect();
    let display_times = files.iter().map(|entry| entry.display_time).collect();
    let thumb_stamps = files.iter().map(|entry| entry.thumb_stamp).collect();
    let sizes = files.iter().map(|entry| entry.size_bytes).collect();
    let durations = files.iter().map(|entry| entry.duration_ms).collect();
    let sources = files.iter().map(|entry| entry.source).collect();
    let names = files.into_iter().map(|entry| entry.name).collect();
    Ok(Some(Album {
        dir: primary_dir.map(Arc::new),
        path,
        game_shots,
        recordings_dir: recordings_dir.map(Arc::new),
        recordings_path,
        names,
        thumb_stamps,
        modified,
        display_times,
        sizes,
        durations,
        sources,
        at: 0,
        label: String::new(),
        inspected: None,
        selected_id: None,
    }))
}

fn recording_scan_duration_ms(
    measured: Option<u64>,
    publication: Option<&recording::RecordingAssetReceipt>,
) -> Option<u64> {
    match publication.map(|asset| asset.duration_ms).filter(|&d| d > 0) {
        Some(published) => measured
            .filter(|&m| m > 0)
            .map(|m| m.min(published))
            .or(Some(published)),
        None => measured,
    }
}

#[cfg(test)]
fn load_with_missing_fallback<T>(
    names: &mut Vec<std::ffi::OsString>,
    at: &mut usize,
    mut load: impl FnMut(&std::ffi::OsStr) -> Result<T, ShotError>,
) -> Option<Result<T, ShotError>> {
    let mut attempts = 0usize;
    while !names.is_empty() && attempts < 16 {
        *at = (*at).min(names.len() - 1);
        match load(names[*at].as_os_str()) {
            Ok(value) => return Some(Ok(value)),
            Err(ShotError::Corrupt) => return Some(Err(ShotError::Corrupt)),
            Err(ShotError::Missing) => {
                names.remove(*at);
                if !names.is_empty() && *at >= names.len() {
                    *at = 0;
                }
                attempts += 1;
            }
        }
    }
    (!names.is_empty()).then_some(Err(ShotError::Missing))
}

/// Store derived frames beside the private recordings, never in a Steam directory.
fn default_clip_thumb_cache_dir() -> Option<PathBuf> {
    recording::default_recordings_dir().map(|p| p.join(".thumbnails"))
}

/// Older five-component thumbnails cannot prove which edit they represent.
fn clip_thumbnail_cache_key(stamp: FileStamp) -> String {
    let FileStamp(dev, ino, len, mtime, mtime_ns, changed) = stamp;
    local::media_manager::recording_thumbnail_cache_key(dev, ino, len, (mtime, mtime_ns), changed)
}

/// Validate `cache_dir` (no `..`, no symlinks) and return the safe thumbnail file path.
fn clip_thumbnail_cache_path(cache_dir: &Path, stamp: FileStamp) -> Option<PathBuf> {
    if !cache_dir.is_absolute()
        || cache_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    recording::ensure_safe_directory(cache_dir).ok()?;
    let thumb_path = cache_dir.join(clip_thumbnail_cache_key(stamp));
    if let Ok(meta) = std::fs::symlink_metadata(&thumb_path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return None;
    }
    Some(thumb_path)
}

fn run_ffmpeg_thumb_once(
    ffmpeg: &Path,
    clip_path: &Path,
    tmp_path: &Path,
    seek_arg: &str,
    timeout: std::time::Duration,
    current: &impl Fn() -> bool,
) -> bool {
    if !current() {
        return false;
    }
    let Ok(mut child) = recording::media_command(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-protocol_whitelist", "file",
               "-format_whitelist", "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm", "-ss", seek_arg, "-i"])
        .arg(clip_path)
        .args(["-frames:v", "1", "-vf", "scale=640:-2", "-q:v", "4"])
        .arg(tmp_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return current() && status.success()
                    && std::fs::symlink_metadata(tmp_path)
                        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0);
            }
            Ok(None) => {
                if !current() || std::time::Instant::now() >= deadline {
                    // Only this decoder's own child. Keep its slot through reap.
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn extract_or_load_clip_thumbnail(
    clip_path: &Path,
    clip_stamp: FileStamp,
) -> Option<egui::ColorImage> {
    extract_or_load_clip_thumbnail_while(clip_path, clip_stamp, &|| true)
}

fn viewer_thumb_attempts(
    current: &impl Fn() -> bool,
    mut attempt: impl FnMut(&str, Duration) -> bool,
) -> bool {
    for (seek, seconds) in [("0.5", 3), ("0", 2)] {
        if !current() { return false; }
        if attempt(seek, Duration::from_secs(seconds)) { return current(); }
    }
    false
}

fn extract_or_load_clip_thumbnail_while(
    clip_path: &Path,
    clip_stamp: FileStamp,
    current: &impl Fn() -> bool,
) -> Option<egui::ColorImage> {
    let still_current = || current() && std::fs::symlink_metadata(clip_path).ok()
        .and_then(|m| entry_stamp(clip_path.file_name()?, &m)) == Some(clip_stamp);
    if !still_current() { return None; }
    let cache_dir = default_clip_thumb_cache_dir()?;
    let thumb_path = clip_thumbnail_cache_path(&cache_dir, clip_stamp)?;
    if !std::fs::symlink_metadata(&thumb_path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
    {
        let ffmpeg = recording::ffmpeg_binary()?;
        let tmp_dir = tempfile::tempdir_in(&cache_dir).ok()?;
        let tmp_path = tmp_dir.path().join("frame.jpg");
        let ok = viewer_thumb_attempts(current, |seek, timeout|
            run_ffmpeg_thumb_once(&ffmpeg, clip_path, &tmp_path, seek, timeout, current));
        if ok && still_current() {
            if std::fs::rename(&tmp_path, &thumb_path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
                return None;
            }
        } else {
            let _ = std::fs::remove_file(&tmp_path);
            return None;
        }
    }
    if !current() { return None; }
    let thumb_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&thumb_path)
        .ok()?;
    let image = Screenshots::decode_file(thumb_file, Some((640, 360))).ok()?;
    still_current().then_some(image)
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum ClipPlayer {
    Mpv(PathBuf),
    GstPlay(PathBuf),
    Ffplay(PathBuf),
}

#[cfg(test)]
fn find_clip_player_with(mut find: impl FnMut(&str) -> Option<PathBuf>) -> Option<ClipPlayer> {
    find("mpv")
        .map(ClipPlayer::Mpv)
        .or_else(|| find("gst-play-1.0").map(ClipPlayer::GstPlay))
        .or_else(|| find("ffplay").map(ClipPlayer::Ffplay))
}

#[cfg(test)]
fn build_clip_player_command(player: &ClipPlayer, clip_path: &Path) -> std::process::Command {
    match player {
        ClipPlayer::Mpv(bin) => {
            let mut cmd = recording::media_command(bin);
            cmd.args(["--fs", "--no-terminal", "--keep-open=no", "--osc=yes", "--"])
                .arg(clip_path);
            cmd
        }
        ClipPlayer::GstPlay(bin) => {
            let mut cmd = recording::media_command(bin);
            cmd.arg("--interactive").arg(clip_path);
            cmd
        }
        ClipPlayer::Ffplay(bin) => {
            let mut cmd = recording::media_command(bin);
            cmd.args(["-hide_banner", "-nostats", "-fs", "-autoexit", "-loglevel", "error", "--"]).arg(clip_path);
            cmd
        }
    }
}

#[cfg(test)]
fn ffplay_reported_error(mut stderr: impl std::io::Read) -> std::io::Result<bool> {
    let mut buf = [0; 1024];
    let mut error = false;
    loop {
        let n = match stderr.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 { return Ok(error); }
        error |= buf[..n].iter().any(|b| !b.is_ascii_whitespace());
    }
}

type PlaybackResult = Result<(), &'static str>;

/// Owns exactly the launched player and, on Linux, its private helper group.
struct ClipChild {
    child: std::process::Child,
    reaped: bool,
}

impl ClipChild {
    fn spawn(mut cmd: std::process::Command) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        Ok(Self { child: cmd.spawn()?, reaped: false })
    }

    fn exited(&mut self) -> std::io::Result<bool> {
        #[cfg(target_os = "linux")]
        {
            // Observe without reaping: our leader's PID cannot be reused as
            // an unrelated group ID before finish() has closed the helpers.
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            let rc = unsafe { libc::waitid(libc::P_PID, self.child.id(), info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ECHILD) { self.reaped = true; }
                return Err(err);
            }
            Ok(unsafe { info.assume_init().si_pid() } != 0)
        }
        #[cfg(not(target_os = "linux"))]
        { self.child.try_wait().map(|s| s.is_some()) }
    }

    fn finish(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if !self.reaped {
            #[cfg(target_os = "linux")]
            {
                // process_group(0) succeeded at spawn and this child has not
                // been reaped. Never address the launcher's own process group.
                let pid = self.child.id() as libc::pid_t;
                if pid > 0 { unsafe { libc::killpg(pid, libc::SIGKILL); } }
            }
            let _ = self.child.kill();
        }
        loop {
            match self.child.wait() {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                result => {
                    if result.is_ok() || result.as_ref().is_err_and(|e| e.raw_os_error() == Some(libc::ECHILD)) {
                        self.reaped = true;
                    }
                    return result;
                }
            }
        }
    }
}

impl Drop for ClipChild {
    fn drop(&mut self) {
        if !self.reaped { let _ = self.finish(); }
    }
}

#[cfg(test)]
fn wait_clip_player(child: &mut ClipChild, cancel: &AtomicBool) -> std::io::Result<Option<std::process::ExitStatus>> {
    wait_for_owned_player(child, cancel, ClipChild::exited, ClipChild::finish)
}

#[cfg(test)]
fn wait_for_owned_player<C, T>(child: &mut C, cancel: &AtomicBool,
    mut exited: impl FnMut(&mut C) -> std::io::Result<bool>,
    mut finish: impl FnMut(&mut C) -> std::io::Result<T>) -> std::io::Result<Option<T>> {
    loop {
        if cancel.load(Ordering::Acquire) {
            finish(child)?;
            return Ok(None);
        }
        match exited(child) {
            Ok(true) => return finish(child).map(Some),
            Ok(false) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => { let _ = finish(child); return Err(e); }
        }
    }
}

// The worker, not the page, holds the process-wide slot. Dropping/replacing one
// gallery cannot release it under a still-running player or stderr drainer.
struct PlayerLease<'a>(&'a AtomicBool);
impl<'a> PlayerLease<'a> {
    fn take(busy: &'a AtomicBool) -> Option<Self> {
        // Do not construct the guard on failure: its destructor releases the slot.
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some(Self(busy))
    }
}
impl Drop for PlayerLease<'_> {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

#[cfg(test)]
fn run_clip_player(mut cmd: std::process::Command, check_stderr: bool, cancel: &AtomicBool) -> PlaybackResult {
    if cancel.load(Ordering::Acquire) { return Ok(()); }
    let failed = t!("This video can't be played");
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    cmd.stderr(if check_stderr { std::process::Stdio::piped() } else { std::process::Stdio::null() });
    let mut child = ClipChild::spawn(cmd).map_err(|_| failed)?;
    // ffplay sometimes reports a decoder failure but exits zero. Drain continuously; waiting
    // first can fill its stderr pipe, while a blocking read here would prevent cancellation.
    let drain = if let Some(stderr) = child.child.stderr.take() {
        match std::thread::Builder::new().name("clip-stderr".into()).spawn(move || ffplay_reported_error(stderr)) {
            Ok(reader) => Some(reader),
            Err(_) => return Err(failed), // ClipChild drops and reaps the live player.
        }
    } else { None };
    let exit = wait_clip_player(&mut child, cancel);
    let clean = drain.is_none_or(|reader| matches!(reader.join(), Ok(Ok(false))));
    if cancel.load(Ordering::Acquire) && exit.is_ok() { return Ok(()); }
    match exit {
        // Cancellation is not a failed decode, even if stderr had already reported an error.
        Ok(None) => Ok(()),
        Ok(Some(status)) if status.success() && clean => Ok(()),
        _ => Err(failed),
    }
}

/// One read-only tap on the existing launcher reader, scoped to the external player.
#[cfg(test)]
fn playback_back_edge<'a>(armed: &mut std::collections::HashSet<String>, pads: impl Iterator<Item = (&'a str, u16)> + Clone, swap: bool) -> bool {
    let bit = if swap { 0x1000 } else { 0x2000 }; // logical Back uses physical A in swapped mode
    armed.retain(|id| pads.clone().any(|(present, _)| present == id.as_str()));
    let mut pressed = false;
    for (id, buttons) in pads {
        if buttons & bit == 0 {
            if !armed.contains(id) { armed.insert(id.to_owned()); }
        } else {
            pressed |= armed.remove(id); // a held/reconnected pad must first return to neutral
        }
    }
    pressed
}

/// Gallery replacement (navigation, sign-out, leaving Big Picture) drops this guard even
/// when the media page will never be painted again. The worker owns and reaps its child.
struct PendingPlayback {
    origin: Id,
    tile_source: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    result: oneshot::Receiver<PlaybackResult>,
}

impl Drop for PendingPlayback {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}

fn resolve_validated_clip_path(
    dir_path: &Path,
    name: &std::ffi::OsStr,
    opened_meta: &std::fs::Metadata,
) -> Option<PathBuf> {
    let candidate = dir_path.join(name);
    let validated = recording::validate_clip_source_no_symlinks(&candidate).ok()?;
    let path_meta = std::fs::symlink_metadata(&validated).ok()?;
    let expected = entry_stamp(name, opened_meta)?;
    (entry_stamp(name, &path_meta) == Some(expected)).then_some(validated)
}

type DecodedEntry = (Option<egui::ColorImage>, FileStamp, Option<u64>);

#[cfg(test)]
fn decode_entry(
    dir: &File,
    dir_path: &Path,
    name: &std::ffi::OsStr,
    thumbnail: &mut impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
) -> (Option<FileIdentity>, Result<DecodedEntry, ShotError>) {
    decode_entry_checked(dir, dir_path, name, None, thumbnail)
}

fn decode_entry_checked(
    dir: &File,
    dir_path: &Path,
    name: &std::ffi::OsStr,
    expected: Option<FileStamp>,
    thumbnail: &mut impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
) -> (Option<FileIdentity>, Result<DecodedEntry, ShotError>) {
    decode_entry_checked_while(dir, dir_path, name, expected, thumbnail, &|| true)
}

fn decode_entry_checked_while(
    dir: &File,
    dir_path: &Path,
    name: &std::ffi::OsStr,
    expected: Option<FileStamp>,
    thumbnail: &mut impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
    current: &impl Fn() -> bool,
) -> (Option<FileIdentity>, Result<DecodedEntry, ShotError>) {
    if !current() { return (None, Err(ShotError::Missing)); }
    let path = fd(dir).join(name);
    let mut id = std::fs::symlink_metadata(&path).ok().and_then(|meta| identity(&meta));
    let mut file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (None, Err(ShotError::Missing)),
        Err(_) => return (id, Err(ShotError::Corrupt)),
    };
    let Ok(meta) = file.metadata() else {
        return (id, Err(ShotError::Corrupt));
    };
    id = identity(&meta);
    // The Options witness must match the very handle we opened, before any
    // media body is read. Never inspect a same-name replacement on its behalf.
    if !current() || expected.is_some_and(|stamp| entry_stamp(name, &meta) != Some(stamp)) {
        return (None, Err(ShotError::Missing));
    }
    if is_clip_file(Path::new(name)) {
        let Some(clip_stamp) = entry_stamp(name, &meta) else {
            return (id, Err(ShotError::Corrupt));
        };
        if !local::media_manager::clip_has_media_payload(&mut file) {
            return (id, Err(ShotError::Corrupt));
        }
        let Some(validated) = resolve_validated_clip_path(dir_path, name, &meta) else {
            return (id, Err(ShotError::Missing));
        };
        // Keep preview, measured duration and size tied to the one selected inode.
        // The directory scan might have run before a trim was published or replaced.
        if !current() { return (None, Err(ShotError::Missing)); }
        let duration = local::media_manager::clip_trim_limit_ms(&mut file);
        if !current() { return (None, Err(ShotError::Missing)); }
        let thumb = thumbnail(&validated, clip_stamp);
        if !current() || file.metadata().ok().and_then(|m| entry_stamp(name, &m)) != Some(clip_stamp)
            || std::fs::symlink_metadata(&path).ok().and_then(|m| entry_stamp(name, &m)) != Some(clip_stamp)
            || resolve_validated_clip_path(dir_path, name, &meta).is_none()
        {
            return (None, Err(ShotError::Missing));
        }
        return (id, Ok((thumb, clip_stamp, duration)));
    }
    let Some(file_stamp) = stamp(&meta) else {
        return (id, Err(ShotError::Corrupt));
    };
    if !current() { return (None, Err(ShotError::Missing)); }
    let decoded = Screenshots::decode_file(file, Some((1920, 1200)));
    if !current() || std::fs::symlink_metadata(&path).ok().and_then(|m| stamp(&m)) != Some(file_stamp) {
        return (None, Err(ShotError::Missing));
    }
    match decoded {
        Ok(image) => (id, Ok((Some(image), file_stamp, None))),
        Err(_) => (id, Err(ShotError::Corrupt)),
    }
}

fn entry_stamp(name: &std::ffi::OsStr, meta: &std::fs::Metadata) -> Option<FileStamp> {
    if is_clip_file(Path::new(name)) {
        if !meta.is_file() || meta.len() == 0 { return None; }
        FileStamp::read(meta)
    } else {
        stamp(meta)
    }
}

impl Album {
    fn entry_dir_handle(&self, idx: usize) -> Option<(&Arc<File>, &Path)> {
        match self.sources.get(idx).copied()? {
            EntrySource::GameShots(i) => self.game_shots.get(i).map(|(f, p)| (f, p.as_path())),
            EntrySource::Primary => self.dir.as_ref().map(|f| (f, self.path.as_path())),
            EntrySource::Recordings => self.recordings_dir.as_ref().zip(self.recordings_path.as_deref()),
        }
    }

    fn entry_dir(&self, idx: usize) -> Option<(&File, &Path)> {
        self.entry_dir_handle(idx).map(|(f, path)| (f.as_ref(), path))
    }

    fn entry_path(&self, idx: usize) -> Option<PathBuf> {
        let name = self.names.get(idx)?;
        let (_, root_path) = self.entry_dir(idx)?;
        Some(root_path.join(name))
    }

    fn tile_focus_id(&self, index: usize) -> Id {
        self.entry_path(index)
            .zip(self.thumb_stamps.get(index).copied().flatten())
            .map_or_else(|| steam_tile_id(index), |(path, stamp)| local_media_focus_id(&path, stamp))
    }

    // Resolve only from a fresh, already filtered index. A publication receipt
    // proves an output, not the surrounding inventory or its visible position.
    fn load_trim_return_with(
        &mut self, output: Option<&Path>, expected: recording::TrimSourceStamp,
        origin: Option<&MediaD01Origin>,
        mut thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
        current: &impl Fn() -> bool,
    ) -> (Result<Option<egui::ColorImage>, ShotError>, bool) {
        let index = output.and_then(|path| unique_trim_output_index(path,
            (0..self.names.len()).map(|i| (i, self.sources.get(i).copied(), self.entry_path(i)))));
        if let Some(index) = index
            && let Ok(image) = self.load_published_trim_with(index, expected, &mut thumbnail, current)
        {
            return (Ok(image), true);
        }
        // An invisible, ambiguous, or replaced output cannot select any
        // other file; if available, keep only the originally inspected asset.
        let image = origin.ok_or(ShotError::Missing).and_then(|original|
            self.load_d01_target_with_while(original, thumbnail, current));
        if image.is_err() {
            self.clear_trim_selection();
        }
        (image, false)
    }

    // The scan is still a useful inventory, but its numeric browse cursor
    // is not the reviewed asset. The existing out-of-range selection state
    // has no current path, label, stamp, action or local focus.
    fn clear_trim_selection(&mut self) {
        self.at = usize::MAX;
        self.label.clear();
        self.inspected = None;
        self.selected_id = None;
    }

    // If a worker's result is replaced before UI delivery, the prior
    // inspected original is the only possible fallback. Transfer its
    // already-verified identity/metadata only if both album snapshots and
    // the currently anchored recording still agree. Never decode here.
    fn recover_trim_origin_from(&mut self, previous: &Album) -> bool {
        self.clear_trim_selection();
        let Some(origin) = MediaD01Origin::capture(previous, previous.at) else { return false; };
        if !origin.is_prepared(previous) || !previous.publication_clip_current() {
            return false;
        }
        let Some(index) = origin.requested_index(self) else { return false; };
        let Some(stamp) = origin.stamp else { return false; };
        self.at = index;
        self.inspected = Some(stamp);
        self.selected_id = Some(FileIdentity(stamp.0, stamp.1));
        if !origin.is_prepared(self) || !self.publication_clip_current() {
            self.clear_trim_selection();
            return false;
        }
        self.label = display_name(&self.names, index);
        self.sizes[index] = stamp.2;
        self.durations[index] = previous.durations.get(previous.at).copied().flatten();
        true
    }

    // A validated trim result may focus exactly its publication. If it was
    // replaced while decoding, no same-name browse fallback inherits that focus.
    fn load_published_trim_with(
        &mut self, index: usize, expected: recording::TrimSourceStamp,
        thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
        live: &impl Fn() -> bool,
    ) -> Result<Option<egui::ColorImage>, ShotError> {
        self.inspected = None;
        self.selected_id = None;
        let origin = MediaD01Origin::capture(self, index).ok_or(ShotError::Missing)?;
        let path = origin.path.as_deref().ok_or(ShotError::Missing)?;
        let current = || live() && recording::TrimSourceStamp::read(path).ok() == Some(expected);
        if !current() { return Err(ShotError::Missing); }
        let previous = self.at;
        let image = self.load_d01_target_with_while(&origin, thumbnail, &current)?;
        if !current() || !origin.is_prepared(self) {
            self.at = previous;
            self.inspected = None;
            self.selected_id = None;
            return Err(ShotError::Missing);
        }
        Ok(image)
    }

    fn review_stamp(&self) -> Option<FileStamp> {
        self.inspected.or_else(|| self.thumb_stamps.get(self.at).copied().flatten())
    }

    fn selected_clip_key(&self) -> Option<CardThumbKey> {
        (self.current_kind()? == MediaKind::Clip).then_some(())?;
        Some(CardThumbKey { path: self.entry_path(self.at)?, stamp: self.review_stamp()? })
    }

    fn publication_clip_current(&self) -> bool {
        let Some(key) = self.selected_clip_key() else { return false; };
        self.inspected == Some(key.stamp)
            && self.recordings_path.as_deref().zip(self.recordings_dir.as_deref())
                .is_some_and(|(root, dir)| current_clip_key(root, dir, &key))
    }

    fn current_root_path(&self) -> Option<&Path> {
        self.entry_dir(self.at).map(|(_, p)| p)
    }

    fn current_screenshot_preview(&self) -> bool {
        let Some((dir, root)) = self.entry_dir(self.at) else { return false; };
        let (Some(path), Some(stamp)) = (self.entry_path(self.at), self.review_stamp()) else { return false; };
        current_card_key(root, dir, &CardThumbKey { path, stamp })
    }

    // Copy the original path only while it still names the open album.
    fn backup_path(&self) -> Option<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let (dir_fd, dir_path) = self.entry_dir(self.at)?;
        let opened = dir_fd.metadata().ok()?;
        let current = std::fs::symlink_metadata(dir_path).ok()?;
        if !current.is_dir() || (current.dev(), current.ino()) != (opened.dev(), opened.ino()) {
            return None;
        }
        let name = self.names.get(self.at)?;
        let meta = std::fs::symlink_metadata(fd(dir_fd).join(name)).ok()?;
        (self.inspected? == entry_stamp(name.as_os_str(), &meta)?).then(|| dir_path.join(name))
    }

    // Delete only a verified regular file anchored to this account's open album
    // (or Aurora's local recordings directory), along with its companion thumbnail
    // and, for owned recordings, its matching published asset receipt.
    fn delete_verified(
        &self,
        expected_name: &std::ffi::OsStr,
        expected_id: FileIdentity,
        expected_stamp: Option<FileStamp>,
        owner: u64,
    ) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Some((dir_fd, dir_path)) = self.entry_dir(self.at) else {
            return false;
        };
        let Ok(opened) = dir_fd.metadata() else { return false };
        let Ok(current) = std::fs::symlink_metadata(dir_path) else { return false };
        if !current.is_dir() || (current.dev(), current.ino()) != (opened.dev(), opened.ino()) {
            return false;
        }
        if self.names.get(self.at).map(std::ffi::OsString::as_os_str) != Some(expected_name) {
            return false;
        }
        let target = dir_path.join(expected_name);
        // Preserve general path/extension/symlink authorization. Check the
        // version again after that work and remove through the held album,
        // not through a parent pathname that could have been redirected.
        let Ok(validated) = local::media_manager::validate_scoped_media_path(
            &[dir_path.to_path_buf()], &target,
        ) else { return false; };
        let clip = is_clip_file(Path::new(expected_name));
        let is_recording = self.sources.get(self.at) == Some(&EntrySource::Recordings);
        let reviewed = self.review_stamp();
        let proof = if clip { expected_stamp } else { expected_stamp.or(reviewed) };
        if !same_reviewed_media_stamp(proof, reviewed) {
            return false;
        }
        let anchored = fd(dir_fd).join(expected_name);
        let check = |path: &Path| std::fs::symlink_metadata(path).ok().filter(|meta|
            identity(meta) == Some(expected_id)
                && same_reviewed_media_stamp(proof, entry_stamp(expected_name, meta)));
        let (Some(_), Some(anchored_meta)) = (check(&validated), check(&anchored)) else {
            return false;
        };
        let owned_recording_stamp = if is_recording {
            if !clip || owner == 0 {
                return false;
            }
            let Some(stamp) = recording::TrimSourceStamp::from_metadata(&anchored_meta) else {
                return false;
            };
            let Some(asset) = recording::owned_recording_assets(dir_path, owner).remove(&target) else {
                return false;
            };
            if asset.scope.account != owner
                || asset.path != target
                || asset.publication_stamp() != stamp
                || !recording::owned_recording_stamp_current(&asset)
            {
                return false;
            }
            if check(&validated).is_none() || check(&anchored).is_none() {
                return false;
            }
            Some(stamp)
        } else {
            None
        };
        if std::fs::remove_file(anchored).is_ok() {
            if !clip {
                let _ = remove_thumbnail_in(dir_path, expected_name);
            } else if let Some(st) = proof {
                let _ = remove_clip_thumbnail_in(dir_fd, dir_path, st);
                if let Some(stamp) = owned_recording_stamp {
                    let _ = recording::retire_published_asset(dir_path, owner, &target, stamp);
                }
            }
            true
        } else {
            false
        }
    }

    /// Exact local path of the currently selected media item when still anchored
    /// to this open album, for display, playback, trimming, and locate/copy actions.
    fn current_local_path(&self) -> Option<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let (dir_fd, dir_path) = self.entry_dir(self.at)?;
        let opened = dir_fd.metadata().ok()?;
        let current = std::fs::symlink_metadata(dir_path).ok()?;
        if !current.is_dir() || (current.dev(), current.ino()) != (opened.dev(), opened.ino()) {
            return None;
        }
        let name = self.names.get(self.at)?;
        let meta = std::fs::symlink_metadata(fd(dir_fd).join(name)).ok()?;
        let live = entry_stamp(name.as_os_str(), &meta)?;
        if (is_clip_file(Path::new(name)) || self.inspected.is_some())
            && !same_reviewed_media_stamp(self.review_stamp(), Some(live))
        {
            return None;
        }
        Some(dir_path.join(name))
    }

    fn current_kind(&self) -> Option<MediaKind> {
        let name = self.names.get(self.at)?;
        media_kind_for_path(Path::new(name))
    }

    fn current_size_bytes(&self) -> Option<u64> {
        self.inspected
            .map(|s| s.2)
            .or_else(|| self.sizes.get(self.at).copied())
    }

    // An exact visible selection or child-return must not silently inspect a
    // new occupant after the old path/stamp no longer matches.
    fn load_gallery_selection(&mut self, target: Option<&MediaD01Origin>)
        -> (Option<Result<Option<egui::ColorImage>, ShotError>>, bool)
    {
        self.load_gallery_selection_while(target, &|| true)
    }

    fn load_gallery_selection_while(&mut self, target: Option<&MediaD01Origin>, current: &impl Fn() -> bool)
        -> (PreviewImage, bool)
    {
        self.inspected = None;
        self.selected_id = None;
        if self.names.is_empty() { return (None, false); }
        self.label = display_name(&self.names, self.at);
        let image = target.ok_or(ShotError::Missing).and_then(|origin|
            self.load_d01_target_with_while(origin,
                |path, stamp| extract_or_load_clip_thumbnail_while(path, stamp, current), current));
        let prepared = image.is_ok() && target.is_some_and(|origin| origin.is_prepared(self));
        (Some(image), prepared)
    }

    // Unlike normal browsing, a modal's preparation must never walk to another
    // row after a failure. A scan/index can locate the witness, not replace it.
    fn load_d01_target(&mut self, target: &MediaD01Origin)
        -> Result<Option<egui::ColorImage>, ShotError>
    {
        self.load_d01_target_with(target, extract_or_load_clip_thumbnail)
    }

    fn load_d01_target_with(
        &mut self, target: &MediaD01Origin,
        thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
    ) -> Result<Option<egui::ColorImage>, ShotError> {
        self.load_d01_target_with_while(target, thumbnail, &|| true)
    }

    fn load_d01_target_with_while(
        &mut self, target: &MediaD01Origin,
        mut thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
        current: &impl Fn() -> bool,
    ) -> Result<Option<egui::ColorImage>, ShotError> {
        use std::os::unix::fs::MetadataExt;
        self.inspected = None;
        self.selected_id = None;
        if !current() { return Err(ShotError::Missing); }
        let expected = target.stamp.ok_or(ShotError::Missing)?;
        let index = target.requested_index(self).ok_or(ShotError::Missing)?;
        let (dir, root) = self.entry_dir(index).ok_or(ShotError::Missing)?;
        let opened = dir.metadata().map_err(|_| ShotError::Missing)?;
        let live = std::fs::symlink_metadata(root).map_err(|_| ShotError::Missing)?;
        if !live.is_dir() || (live.dev(), live.ino()) != (opened.dev(), opened.ino()) {
            return Err(ShotError::Missing);
        }

        let (file_id, result) = decode_entry_checked_while(
            dir, root, &self.names[index], Some(expected), &mut thumbnail, current,
        );
        let (image, measured, duration) = result?;
        if measured != expected || file_id != Some(FileIdentity(expected.0, expected.1)) {
            return Err(ShotError::Missing);
        }
        let previous = self.at;
        self.at = index;
        self.inspected = Some(expected);
        if self.current_local_path().as_deref() != target.path.as_deref() {
            self.at = previous;
            self.inspected = None;
            return Err(ShotError::Missing);
        }
        self.selected_id = file_id;
        self.label = display_name(&self.names, index);
        self.sizes[index] = expected.2;
        self.durations[index] = duration;
        Ok(image)
    }

    fn load_current(&mut self) -> Option<Result<Option<egui::ColorImage>, ShotError>> {
        self.load_current_with(extract_or_load_clip_thumbnail)
    }

    fn load_current_nearby(&mut self)->Option<Result<Option<egui::ColorImage>,ShotError>>{
        self.load_current_inner(extract_or_load_clip_thumbnail,true)
    }

    fn load_current_with(&mut self,thumbnail:impl FnMut(&Path,FileStamp)->Option<egui::ColorImage>)
        ->Option<Result<Option<egui::ColorImage>,ShotError>>
    {
        self.load_current_inner(thumbnail,false)
    }

    fn load_current_inner(&mut self,thumbnail:impl FnMut(&Path,FileStamp)->Option<egui::ColorImage>,nearby:bool)
        ->Option<Result<Option<egui::ColorImage>,ShotError>>
    {
        self.load_current_inner_while(thumbnail, nearby, &|| true)
    }

    fn load_current_inner_while(&mut self,
        mut thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
        nearby: bool, current: &impl Fn() -> bool,
    ) -> PreviewImage {
        self.inspected=None;
        self.selected_id = None;
        let mut last_id = None;
        let mut attempts = 0usize;
        let outcome = loop {
            if !current() { return Some(Err(ShotError::Missing)); }
            if self.names.is_empty() {
                break (attempts > 0).then_some(Err(ShotError::Missing));
            }
            if attempts >= 16 {
                break Some(Err(ShotError::Missing));
            }
            self.at = self.at.min(self.names.len() - 1);
            let res = match self.entry_dir(self.at) {
                Some((dir_fd, dir_path)) => {
                    let expected = self.thumb_stamps.get(self.at).copied().flatten();
                    let (id, result) = decode_entry_checked_while(dir_fd, dir_path,
                        self.names[self.at].as_os_str(), expected, &mut thumbnail, current);
                    last_id = id;
                    result
                }
                None => Err(ShotError::Missing),
            };
            match res {
                Ok(value) => break Some(Ok(value)),
                Err(ShotError::Corrupt) => break Some(Err(ShotError::Corrupt)),
                Err(ShotError::Missing) => {
                    last_id = None;
                    self.names.remove(self.at);
                    self.thumb_stamps.remove(self.at);
                    self.modified.remove(self.at);
                    if self.at < self.display_times.len() {
                        self.display_times.remove(self.at);
                    }
                    if self.at < self.sizes.len() {
                        self.sizes.remove(self.at);
                    }
                    if self.at < self.durations.len() {
                        self.durations.remove(self.at);
                    }
                    if self.at < self.sources.len() {
                        self.sources.remove(self.at);
                    }
                    if !self.names.is_empty() && self.at >= self.names.len() {
                        self.at=if nearby{self.names.len()-1}else{0};
                    }
                    attempts += 1;
                }
            }
        };
        self.selected_id = last_id;
        self.label = display_name(&self.names, self.at);
        match outcome {
            Some(Ok((image, file_stamp, duration))) => {
                self.thumb_stamps[self.at] = Some(file_stamp);
                self.sizes[self.at] = file_stamp.2;
                self.durations[self.at] = duration;
                self.inspected = Some(file_stamp);
                Some(Ok(image))
            }
            Some(Err(err)) => Some(Err(err)),
            None => None,
        }
    }
}

/// Remove `<album_dir>/thumbnails/<name>` only when `thumbnails` is a real
/// directory and `<name>` is a regular file (never following symlinks).
fn remove_thumbnail_in(album_dir: &Path, name: &std::ffi::OsStr) -> bool {
    let thumbs_dir = album_dir.join("thumbnails");
    let Ok(dir_meta) = std::fs::symlink_metadata(&thumbs_dir) else { return false };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return false;
    }
    let thumb = thumbs_dir.join(name);
    let Ok(file_meta) = std::fs::symlink_metadata(&thumb) else { return false };
    if file_meta.file_type().is_symlink() || !file_meta.is_file() {
        return false;
    }
    std::fs::remove_file(&thumb).is_ok()
}

/// Remove `<album_dir>/.thumbnails/<key>` for a clip only when `<album_dir>`
/// and its `.thumbnails` directory already exist as real, non-symlink
/// directories anchored to `dir_fd`, without ever creating missing directories.
fn remove_clip_thumbnail_in(dir_fd: &File, album_dir: &Path, stamp: FileStamp) -> bool {
    use std::os::unix::fs::MetadataExt;
    if !album_dir.is_absolute()
        || album_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    for ancestor in album_dir.ancestors() {
        let Ok(meta) = std::fs::symlink_metadata(ancestor) else {
            return false;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return false;
        }
    }
    let Ok(opened_album) = dir_fd.metadata() else {
        return false;
    };
    let Ok(named_album) = std::fs::symlink_metadata(album_dir) else {
        return false;
    };
    if !named_album.is_dir()
        || named_album.file_type().is_symlink()
        || (named_album.dev(), named_album.ino()) != (opened_album.dev(), opened_album.ino())
    {
        return false;
    }
    let thumbs_dir = album_dir.join(".thumbnails");
    let Ok(thumbs_named) = std::fs::symlink_metadata(&thumbs_dir) else {
        return false;
    };
    if thumbs_named.file_type().is_symlink() || !thumbs_named.is_dir() {
        return false;
    }
    let Ok(thumbs_fd) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(fd(dir_fd).join(".thumbnails"))
    else {
        return false;
    };
    let Ok(thumbs_opened) = thumbs_fd.metadata() else {
        return false;
    };
    if !thumbs_opened.is_dir()
        || (thumbs_opened.dev(), thumbs_opened.ino()) != (thumbs_named.dev(), thumbs_named.ino())
    {
        return false;
    }
    let key = clip_thumbnail_cache_key(stamp);
    if key.is_empty() || key.contains('/') || key == "." || key == ".." {
        return false;
    }
    let anchored = fd(&thumbs_fd).join(&key);
    let Ok(file_meta) = std::fs::symlink_metadata(&anchored) else {
        return false;
    };
    if file_meta.file_type().is_symlink() || !file_meta.is_file() {
        return false;
    }
    std::fs::remove_file(&anchored).is_ok()
}

/// Sanitize a local path for on-screen display without altering path separators.
fn display_local_path(path: &Path) -> String {
    sanitize_filename(path.as_os_str())
}

/// Validate the active screenshot path through `local::media_manager::prepare_share_media`
/// (blocking path traversal / symlink escape outside the open album root) before
/// copying the local path to the clipboard (G17.06, zero auto-upload).
fn validated_share_copy_path(album: &Album) -> Option<String> {
    let backup = album.backup_path()?;
    let root = album.current_root_path()?.to_path_buf();
    match local::media_manager::prepare_share_media(
        std::slice::from_ref(&root),
        &backup,
        ShareMediaAction::CopyFilePath,
    ) {
        Ok(ShareMediaOutcome::CopiedFilePath(path)) => Some(path),
        _ => None,
    }
}

// Keep the source index paired with the presentation. Filtering an unsupported
// or missing-provenance row must not retarget a later tile to another file.
#[derive(Clone)]
struct SteamMediaRow {
    // Cloud records are never routed through a local album index or file action.
    cloud: Option<CloudShot>,
    thumb: Option<CardThumbKey>,
    /// Some("") means a recording whose duration could not be measured.
    recording_duration: Option<String>,
    index: usize,
    app_id: Option<AppId>,
    modified: SystemTime,
    view: MediaItemView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CloudShot {
    key: String,
    owner: u64,
    file_id: u64,
    app_id: AppId,
    title: String,
    raw_title: String,
    preview: Option<String>,
    full: Option<String>,
    created: u64,
    size: u64,
}

// Keep well below the shared, 64-entry Hub cache. Request the next missing
// page only after a contiguous successful prefix, never fan out on a large total.
const MEDIA_CLOUD_PAGE_LIMIT: u32 = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloudGalleryCoverage {
    NotRequested,
    Offline,
    Pending(u32),
    Failed(u32),
    Exhausted { total: u64 },
    Bounded { total: u64 },
}

struct CloudGalleryQuery {
    owner: u64,
    filter: client::hub::UserFilter,
    language: String,
}

impl CloudGalleryQuery {
    fn key(&self, page: u32) -> String {
        client::hub::localized_user_files_key(
            self.owner, client::hub::FileKind::Screenshots, self.filter, page, &self.language,
        )
    }

    fn available_pages<'a>(&self, hub: &'a client::hub::Cache)
        -> (Vec<&'a client::hub::FilePage>, Option<(u32, String)>)
    {
        let (pages, coverage) = self.coverage(hub);
        let next = match coverage {
            CloudGalleryCoverage::Pending(number) => Some((number, self.key(number))),
            _ => None,
        };
        (pages, next)
    }

    fn coverage<'a>(&self, hub: &'a client::hub::Cache)
        -> (Vec<&'a client::hub::FilePage>, CloudGalleryCoverage)
    {
        let per_page = u64::from(client::hub::USER_PAGE);
        let mut pages = Vec::new();
        let mut total = None;
        for number in 1..=MEDIA_CLOUD_PAGE_LIMIT {
            let key = self.key(number);
            let Some(result) = hub.files.get(&key) else {
                return (pages, CloudGalleryCoverage::Pending(number));
            };
            let Ok(page) = result else {
                return (pages, CloudGalleryCoverage::Failed(number));
            };
            // Total covers server positions, including filtered-out entries.
            // A changed total or impossible page cannot certify a full shelf.
            let last = page.total.div_ceil(per_page).max(1);
            if u64::from(number) > last || page.items.len() > per_page as usize
                || total.is_some_and(|prior| prior != page.total)
                || page.total == 0 && !page.items.is_empty() {
                return (pages, CloudGalleryCoverage::Failed(number));
            }
            total = Some(page.total);
            pages.push(page);
            if u64::from(number) == last {
                return (pages, CloudGalleryCoverage::Exhausted { total: page.total });
            }
        }
        (pages, CloudGalleryCoverage::Bounded { total: total.unwrap_or(0) })
    }

    fn retry_failed(&self, hub: &mut client::hub::Cache, expected: CloudGalleryCoverage) -> bool {
        let CloudGalleryCoverage::Failed(number) = expected else { return false; };
        if self.coverage(hub).1 != expected { return false; }
        // Retire just the malformed/failed current query page. The ordinary
        // one-flight request path fetches this exact page on the next pass.
        hub.files.remove(&self.key(number)).is_some()
    }

    #[cfg(test)]
    fn available<'a>(&self, hub: &'a client::hub::Cache)
        -> (Vec<&'a client::hub::FileEntry>, Option<(u32, String)>)
    {
        let (pages, next) = self.available_pages(hub);
        (pages.into_iter().flat_map(|page| page.items.iter()).collect(), next)
    }

    fn current_shot(&self, hub: &client::hub::Cache, shot: &CloudShot) -> bool {
        let key = self.key(1);
        if key != shot.key { return false; }
        let (pages, _) = self.available_pages(hub);
        // Do not authorize a viewer from a sort cache. A conflict on any
        // loaded page retires even an already-open viewer.
        unique_cloud_shots(&key, self.owner, self.filter.app_id,
            pages.into_iter().flat_map(|page| page.items.iter()).filter(|item| item.id == shot.file_id))
            .iter().any(|current| current == shot)
    }
}

fn cloud_image_url(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
        || url.port_or_known_default() != Some(443)
        || !(host == "images.steamusercontent.com"
            || host == "steamuserimages-a.akamaihd.net"
            || host == "steamusercontent-a.akamaihd.net")
    {
        return None;
    }
    Some(url.to_string())
}

impl CloudShot {
    fn from_entry(key: &str, owner: u64, scope: AppId, item: &client::hub::FileEntry) -> Option<Self> {
        if owner as u32 == 0 || item.creator != owner || item.id == 0 || item.app_id == 0
            || (scope != 0 && scope != item.app_id) {
            return None;
        }
        Some(Self {
            key: key.to_owned(), owner, file_id: item.id, app_id: item.app_id,
            title: sanitize_filename(std::ffi::OsStr::new(&item.title)),
            raw_title: item.title.clone(),
            preview: cloud_image_url(item.preview.as_deref()),
            full: cloud_image_url(item.image.as_deref()),
            created: item.created, size: item.size,
        })
    }

    fn focus_id(&self) -> Id {
        Id::unique(("media-cloud-tile", self.owner, self.key.as_str(), self.app_id, self.file_id))
    }

    fn open_url(&self) -> Option<&str> {
        self.full.as_deref().or(self.preview.as_deref())
    }

    fn thumb_url(&self) -> Option<&str> {
        self.preview.as_deref().or(self.full.as_deref())
    }
}

impl SteamMediaRow {
    fn focus_id(&self) -> Id {
        if let Some(shot) = &self.cloud {
            shot.focus_id()
        } else if let Some(key) = &self.thumb {
            local_media_focus_id(&key.path, key.stamp)
        } else {
            steam_tile_id(self.index)
        }
    }
}

fn unique_cloud_shots<'a>(key: &str, owner: u64, scope: AppId,
    items: impl IntoIterator<Item = &'a client::hub::FileEntry>) -> Vec<CloudShot> {
    let mut records = std::collections::HashMap::<u64, Option<CloudShot>>::new();
    for shot in items.into_iter().filter_map(|item| CloudShot::from_entry(key, owner, scope, item)) {
        records.entry(shot.file_id).and_modify(|prior| {
            if prior.as_ref() != Some(&shot) { *prior = None; }
        }).or_insert(Some(shot));
    }
    // Same published ID with inconsistent app/metadata is not a selectable identity.
    records.into_values().flatten().collect()
}

fn pair_cloud_shots<'a>(key: &str, owner: u64, scope: AppId, album: Option<&Album>,
    items: impl IntoIterator<Item = &'a client::hub::FileEntry>)
    -> (Vec<CloudShot>, std::collections::HashSet<usize>)
{
    let mut matched_local = std::collections::HashSet::new();
    let mut shots = unique_cloud_shots(key, owner, scope, items);
    if let Some(album) = album.filter(|_| !shots.is_empty()) {
        // There is no local PublishedFileId. Only a unique same-app, basename,
        // size and second may pair an original. Index once for all cloud pages;
        // ambiguity is sticky and never collapses two local files into one.
        let mut candidates = std::collections::HashMap::new();
        for (i, name) in album.names.iter().enumerate() {
            if !matches_media_tab(Path::new(name), MediaTab::Screenshots) { continue; }
            let (Some(app), Some(name), Some(size), Some(created)) = (
                album_entry_app_id(album, i, scope), name.to_str(), album.sizes.get(i).copied(),
                album.modified.get(i).and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()),
            ) else { continue; };
            if name.is_empty() || size == 0 || created == 0 { continue; }
            candidates.entry((app, name, size, created))
                .and_modify(|prior| *prior = None).or_insert(Some(i));
        }
        let paired: Vec<_> = shots.iter().map(|shot| {
            candidates.get(&(shot.app_id, shot.raw_title.as_str(), shot.size, shot.created))
                .copied().flatten()
        }).collect();
        // Do not collapse two different published IDs onto one local file.
        let mut claims = std::collections::HashMap::new();
        for i in paired.iter().flatten() { *claims.entry(*i).or_insert(0usize) += 1; }
        let mut at = 0;
        shots.retain(|_| {
            let pair = paired[at]; at += 1;
            if let Some(i) = pair.filter(|i| claims.get(i) == Some(&1)) {
                matched_local.insert(i);
                false
            } else { true }
        });
    }
    (shots, matched_local)
}

// Preserve the old cloud-only order as a comparison oracle for offline
// tests. The shelf's mixed comparator already orders every published ID.
#[cfg(test)]
fn merged_cloud_shots<'a>(key: &str, owner: u64, scope: AppId, album: Option<&Album>,
    items: impl IntoIterator<Item = &'a client::hub::FileEntry>, sort: SortOrder)
    -> (Vec<CloudShot>, std::collections::HashSet<usize>)
{
    let (mut shots, matched_local) = pair_cloud_shots(key, owner, scope, album, items);
    shots.sort_by(|a, b| {
        let tie = || a.file_id.cmp(&b.file_id);
        match sort {
            SortOrder::Newest => b.created.cmp(&a.created).then_with(tie),
            SortOrder::Oldest => a.created.cmp(&b.created).then_with(tie),
            SortOrder::Name => a.title.to_lowercase().cmp(&b.title.to_lowercase()).then_with(tie),
        }
    });
    (shots, matched_local)
}

fn cloud_texture(ctx: &egui::Context, url: Option<&str>) -> CardThumb {
    let Some(url) = url else { return CardThumb::Failed(CardThumbError::NoPreview); };
    match ctx.try_load_texture(url, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => CardThumb::Ready(
            texture.id, [texture.size.x as usize, texture.size.y as usize]),
        Ok(egui::load::TexturePoll::Pending { .. }) => CardThumb::Pending,
        Err(_) => CardThumb::Failed(CardThumbError::NoPreview),
    }
}

fn cloud_viewer_texture(ctx: &egui::Context, shot: &CloudShot) -> CardThumb {
    let full = cloud_texture(ctx, shot.open_url());
    if matches!(full, CardThumb::Failed(_)) && shot.preview.as_deref() != shot.open_url() {
        cloud_texture(ctx, shot.preview.as_deref())
    } else { full }
}

fn album_entry_app_id(album: &Album, index: usize, scope_id: AppId) -> Option<AppId> {
    if scope_id != 0 {
        return Some(scope_id);
    }
    match album.sources.get(index)? {
        EntrySource::GameShots(slot) => album
            .game_shots
            .get(*slot)?
            .1
            .parent()?
            .file_name()?
            .to_str()?
            .parse::<AppId>()
            .ok()
            .filter(|&id| id != 0),
        EntrySource::Recordings => album
            .names
            .get(index)
            .and_then(|name| local::media_manager::recording_in_scope(name, None))
            .and_then(|(app_id, _)| app_id)
            .filter(|&id| id != 0),
        EntrySource::Primary => None,
    }
}

fn civil_ymd_from_unix_days(days_since_epoch: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

// Same native timezone policy as the date/time shown in the desktop:
// ask libc about this exact instant (including historical DST), not the
// current offset. If conversion fails, do not pass UTC off as local time.
fn local_media_epoch(secs: u64) -> Option<i64> {
    let clock = libc::time_t::try_from(secs).ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: libc writes only this caller-owned tm on a non-null return.
    let offset = unsafe {
        if libc::localtime_r(&clock, local.as_mut_ptr()).is_null() { return None; }
        local.assume_init().tm_gmtoff as i64
    };
    i64::try_from(secs).ok()?.checked_add(offset)
}

fn format_media_local_day(local: i64) -> String {
    let (year, month, day) = civil_ymd_from_unix_days(local.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

fn format_media_date_group(time: MediaTime, now_unix: u64, local: impl Fn(u64) -> Option<i64>) -> String {
    let Some(secs) = time.seconds() else { return t!("Unknown").to_owned(); };
    let Some(item) = local(secs) else { return t!("Unknown").to_owned(); };
    // A future same-day value is an absolute date, never "Today".
    if secs > now_unix {
        return format_media_local_day(item);
    }
    let Some(now) = local(now_unix) else { return format_media_local_day(item); };
    match now.div_euclid(86_400).checked_sub(item.div_euclid(86_400)) {
        Some(0) => t!("Today").to_owned(),
        Some(1) => t!("Yesterday").to_owned(),
        Some(diff @ 2..=30) => t!("{n} days ago", n = diff),
        _ => format_media_local_day(item),
    }
}

fn format_media_timestamp(time: MediaTime, local: impl Fn(u64) -> Option<i64>) -> String {
    let label = match time {
        MediaTime::Modified(_) => t!("Modified").to_owned(),
        // Reuse translated labels, without claiming a frame capture time.
        MediaTime::Recorded(_) => format!("{} · {}", t!("Game Recording"), t!("DATE")),
        MediaTime::CloudCreated(_) | MediaTime::Unknown => t!("DATE").to_owned(),
    };
    let Some(epoch) = time.seconds().and_then(local) else {
        return format!("{label}: {}", t!("Unknown"));
    };
    let wall = epoch.rem_euclid(86_400);
    format!("{label}: {} {:02}:{:02}", format_media_local_day(epoch), wall / 3600, wall / 60 % 60)
}

fn media_row_time(row: &SteamMediaRow, album: Option<&Album>) -> MediaTime {
    if let Some(shot) = &row.cloud {
        return if shot.created == 0 { MediaTime::Unknown } else { MediaTime::CloudCreated(shot.created) };
    }
    album.and_then(|album| {
        let key = row.thumb.as_ref()?;
        // A stale cached row cannot acquire the replacement's date by index.
        if album.thumb_stamps.get(row.index).copied().flatten() != Some(key.stamp)
            || album.entry_path(row.index).as_ref() != Some(&key.path)
        {
            return None;
        }
        album.display_times.get(row.index).copied()
    }).unwrap_or_default()
}

// Presentation only: never use the filter caption or game display name as
// identity. Local and cloud rows keep their original selection/ordering keys.
fn media_row_game_name(row: &SteamMediaRow, resolve: impl Fn(AppId) -> String) -> String {
    row.app_id.filter(|&id| id != 0).map(resolve)
        .unwrap_or_else(|| t!("Unknown game").to_owned())
}

// Retain the established card, title, badge and hit geometry. Give the exact
// game, duration/size and date independent bounded ink instead of one long
// metadata string whose game title can eat the real readbacks.
fn paint_media_list_identity_row(
    p: &egui::Painter, layout: &steam_skin_views::MediaListRowLayout,
    view: &MediaItemView, game_name: &str, dated: &str,
    texture: Option<(egui::TextureId, [usize; 2])>, selected: bool, focused: bool, scale: f32,
) {
    let mut shell = view.clone();
    if shell.title.is_empty() { shell.title = game_name.to_owned(); }
    shell.game_name.clear();
    // Keep clip_duration for the right-card blue bar and duration readback;
    // clear left-card metadata here because the bounded bands below paint
    // game name, file size, and date without duplicating clip duration.
    shell.timestamp.clear();
    steam_skin_views::paint_media_list_row(p, layout, &shell, texture, selected, focused, scale);
    let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 3.0) } else { 1.0 };
    let card = layout.left_card;
    let pad = (16.0 * s).min(card.width() * 0.15);
    let title_bottom = card.top() + 14.0 * s + (card.height() * 0.45).max(20.0 * s);
    let top = title_bottom.min(card.bottom());
    let bottom = (card.bottom() - 4.0 * s).max(top);
    let rect = Rect::from_min_max(pos2(card.left() + pad, top), pos2(card.right() - pad, bottom));
    if !rect.is_positive() { return; }
    let metadata = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let lines = [game_name, view.timestamp.as_str(), dated];
    let count = lines.iter().filter(|line| !line.is_empty()).count().max(1);
    let h = rect.height() / count as f32;
    for (i, line) in lines.into_iter().filter(|line| !line.is_empty()).enumerate() {
        let band = Rect::from_min_size(pos2(rect.left(), rect.top() + i as f32 * h), vec2(rect.width(), h));
        steam_skin_views::fit_label(
            &metadata, band, Align2::LEFT_CENTER, line, w::font_medium(13.0 * s),
            steam_skin_views::STEAM_TEXT_MUTED,
        );
    }
}

// A title is only a label. Disambiguate with the verified game and a
// stable, non-path-disclosing identifier; sorting never renumbers an asset.
fn media_shelf_titles(album: &Album, scope_id: AppId) -> Vec<String> {
    use std::hash::{Hash, Hasher};
    let clean: Vec<_> = album.names.iter().map(|name| sanitize_filename(name)).collect();
    let mut counts = std::collections::HashMap::new();
    for label in &clean { *counts.entry(label.to_lowercase()).or_insert(0usize) += 1; }
    clean.iter().enumerate().map(|(index, label)| {
        let missing_label = label.is_empty() || label.starts_with('.');
        if !missing_label && counts.get(&label.to_lowercase()) == Some(&1) {
            return label.clone();
        }
        let app = album_entry_app_id(album, index, scope_id);
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        // Only an accepted album source is used; never display its absolute path.
        album.entry_path(index).hash(&mut digest);
        let short = digest.finish();
        let identity = match app {
            Some(id) => format!("App #{id} · {:08x}", short as u32),
            None => format!("{:08x}", short as u32),
        };
        if missing_label { identity } else { format!("{identity} · {label}") }
    }).collect()
}

fn build_steam_media_items(
    album: &Album,
    game_name: &str,
    scope_id: AppId,
    window: PageWindow,
    tab: MediaTab,
) -> Vec<SteamMediaRow> {
    let mut titles = media_shelf_titles(album, scope_id);
    (window.start..window.end)
        .filter_map(|index| {
            let path = album.entry_path(index)?;
            if !matches_media_tab(&path, tab) {
                return None;
            }
            let modified = album.modified.get(index).copied().unwrap_or(SystemTime::UNIX_EPOCH);
            let app_id = album_entry_app_id(album, index, scope_id);
            let recording_duration = is_clip_file(&path).then(|| {
                album.durations.get(index).copied().flatten()
                    .map(format_clip_ms)
                    .unwrap_or_default()
            });
            let size = album.sizes.get(index).copied().unwrap_or(0);
            let timestamp = if size > 0 {
                recording::format_size_bytes(size)
            } else {
                String::new()
            };
            let clip_duration = recording_duration.as_deref().map(|duration| {
                if duration.is_empty() {
                    t!("Duration unknown").to_owned()
                } else {
                    duration.to_owned()
                }
            });
            Some(SteamMediaRow {
                cloud: None,
                thumb: album.thumb_stamps.get(index).copied().flatten().map(|stamp| CardThumbKey { path, stamp }),
                recording_duration,
                index,
                app_id,
                modified,
                view: MediaItemView {
                    title: std::mem::take(titles.get_mut(index)?),
                    game_name: if scope_id != 0 {
                        game_name.to_owned()
                    } else {
                        app_id.map(|id| format!("App #{id}")).unwrap_or_else(|| t!("Unknown game").to_owned())
                    },
                    timestamp,
                    clip_duration,
                    local_only: true,
                },
            })
        })
        .collect()
}

// The Steam shelf is one ordered collection. PAGE_SIZE belongs to the legacy
// carousel's jump controls, not to the number of records visible to this grid.
fn steam_album_window(len: usize) -> PageWindow {
    PageWindow { page: 0, total_pages: (len != 0) as usize, start: 0, end: len }
}

fn steam_row_sort_name<'a>(row: &'a SteamMediaRow, album: Option<&'a Album>) -> &'a std::ffi::OsStr {
    if let Some(shot) = &row.cloud {
        std::ffi::OsStr::new(&shot.raw_title)
    } else {
        album.and_then(|a| a.names.get(row.index)).map(|n| n.as_os_str())
            .unwrap_or_else(|| std::ffi::OsStr::new(&row.view.title))
    }
}

fn compare_steam_rows(a: &SteamMediaRow, b: &SteamMediaRow, album: Option<&Album>, order: SortOrder)
    -> std::cmp::Ordering
{
    compare_media(order, (a.modified, steam_row_sort_name(a, album)),
        (b.modified, steam_row_sort_name(b, album)))
        .then_with(|| match (&a.cloud, &b.cloud) {
            (None, None) => a.index.cmp(&b.index),
            (Some(a), Some(b)) => a.file_id.cmp(&b.file_id),
            (None, Some(_)) => std::cmp::Ordering::Less,
            (Some(_), None) => std::cmp::Ordering::Greater,
        })
}

#[cfg(test)]
fn ordered_steam_rows<'a>(local: &'a [SteamMediaRow], cloud: &'a [SteamMediaRow],
    album: Option<&Album>, order: SortOrder) -> Vec<&'a SteamMediaRow>
{
    let mut rows: Vec<_> = local.iter().chain(cloud).collect();
    if !cloud.is_empty() {
        rows.sort_by(|a, b| compare_steam_rows(a, b, album, order));
    }
    rows
}

// The official wide layout is unchanged; on compact viewports drop columns
// before the thumbnails become too short to operate. Only one row is stored.
struct SteamGridWindow {
    template: Vec<steam_skin_views::MediaTileLayout>,
    cols: usize,
    stride: f32,
    count: usize,
}

impl SteamGridWindow {
    fn new(area: Rect, count: usize, scale: f32) -> Self {
        let max_cols = steam_skin_views::MEDIA_GRID_COLUMNS;
        if count == 0 {
            return Self { template: Vec::new(), cols: max_cols, stride: 0.0, count };
        }
        let mut template = steam_skin_views::layout_media_grid_direct(area, max_cols + 1, scale);
        let first = template[0].rect;
        let gap = template[1].rect.left() - first.right();
        let row_gap = template[max_cols].rect.top() - first.bottom();
        let content_w = (area.width() - 2.0 * (first.left() - area.left())).max(0.0);
        let min_width = steam_skin_views::MIN_INTERACTIVE_HEIGHT * scale.max(1.0)
            * steam_skin_views::MEDIA_TILE_ASPECT;
        let cols = (1..=max_cols).rev()
            .find(|&n| content_w >= n as f32 * min_width + (n - 1) as f32 * gap)
            .unwrap_or(1);
        let mut stride = template[max_cols].rect.top() - first.top();
        template.truncate(cols);
        if cols < max_cols && first.is_positive() {
            let width = (content_w - (cols - 1) as f32 * gap) / cols as f32;
            let height = width / steam_skin_views::MEDIA_TILE_ASPECT;
            let factor = width / first.width();
            stride = height + row_gap;
            for (col, tile) in template.iter_mut().enumerate() {
                let old_min = tile.rect.min;
                let min = pos2(first.left() + col as f32 * (width + gap), first.top());
                let badge = tile.local_badge_rect;
                tile.rect = Rect::from_min_size(min, vec2(width, height));
                tile.local_badge_rect = Rect::from_min_max(
                    min + (badge.min - old_min) * factor, min + (badge.max - old_min) * factor);
            }
        }
        Self { template, cols, stride, count }
    }

    fn tile(&self, index: usize, offset: f32) -> Option<steam_skin_views::MediaTileLayout> {
        if index >= self.count { return None; }
        let cols = self.cols;
        let mut tile = self.template.get(index % cols)?.clone();
        let shift = vec2(0.0, (index / cols) as f32 * self.stride - offset);
        tile.rect = tile.rect.translate(shift);
        tile.local_badge_rect = tile.local_badge_rect.translate(shift);
        #[cfg(test)]
        { tile.index = index; tile.row = index / cols; tile.col = index % cols; }
        Some(tile)
    }

    // One row of focus neighbors above and below the viewport, so the next
    // directional step exists BEFORE the next frame reveals it.
    fn near_view(&self, clip: Rect, offset: f32) -> std::ops::Range<usize> {
        let Some(first) = self.template.first() else { return 0..0; };
        if !clip.is_positive() || !self.stride.is_finite() || self.stride <= 0.0 { return 0..0; }
        let top = first.rect.top() - offset;
        let lo = (((clip.top() - top) / self.stride).floor().max(0.0) as usize).saturating_sub(1);
        let hi = (((clip.bottom() - top) / self.stride).ceil().max(0.0) as usize).saturating_add(1);
        let cols = self.cols;
        lo.saturating_mul(cols).min(self.count)..hi.saturating_mul(cols).min(self.count)
    }

    fn jump(&self, pos: usize, viewport_height: f32, down: bool) -> Option<usize> {
        if pos >= self.count || self.stride <= 0.0 || !viewport_height.is_finite() || viewport_height <= 0.0 {
            return None;
        }
        let cols = self.cols;
        let rows = (viewport_height / self.stride).floor().max(1.0) as usize;
        let last = (self.count - 1) / cols;
        let row = if down { (pos / cols).saturating_add(rows).min(last) }
            else { (pos / cols).saturating_sub(rows) };
        Some(row.saturating_mul(cols).saturating_add(pos % cols).min(self.count - 1))
    }

    fn indices(&self, clip: Rect, offset: f32, focused: Option<usize>) -> impl Iterator<Item=usize> {
        let near = self.near_view(clip, offset);
        let cols = self.cols;
        // A large wheel jump must not destroy gamepad focus. Register its own
        // neighbors separately, without materializing intervening offscreen rows.
        let keep = focused.filter(|&i| i < self.count).map(|i| {
            let row = i / cols;
            row.saturating_sub(1).saturating_mul(cols)..row.saturating_add(2).saturating_mul(cols).min(self.count)
        }).unwrap_or(0..0);
        near.clone().chain(keep.filter(move |i| !near.contains(i)))
    }
}

fn can_choose_shared_source(game: AppId) -> bool {
    game != 0
}

fn steam_media_empty_message(
    tab: MediaTab, loading: bool, failed: bool, error: Option<ShotError>,
) -> &'static str {
    if loading {
        t!("Loading…")
    } else if failed {
        t!("Unavailable")
    } else if error.is_some() {
        if tab==MediaTab::Clips {t!("This video can't be played")}
        else {t!("This screenshot file is missing or unreadable.")}
    } else {
        match tab {
            MediaTab::All=>t!("No items here"),
            MediaTab::Screenshots=>t!("No screenshots yet"),
            MediaTab::Clips=>t!("No results"),
        }
    }
}

fn cloud_coverage_message(coverage: CloudGalleryCoverage) -> Option<String> {
    match coverage {
        CloudGalleryCoverage::Offline => Some(format!("{} · {}", t!("Cloud screenshots"), t!("Offline"))),
        CloudGalleryCoverage::Pending(_) => Some(format!("{} · {}", t!("Cloud screenshots"), t!("Loading…"))),
        CloudGalleryCoverage::Failed(_) => Some(format!("{} · {}", t!("Cloud screenshots"), t!("Unavailable"))),
        CloudGalleryCoverage::Bounded { total } => Some(t!("Cloud screenshots: partial results (limit {n}, total {total})",
            n = MEDIA_CLOUD_PAGE_LIMIT * client::hub::USER_PAGE, total = total)),
        CloudGalleryCoverage::NotRequested | CloudGalleryCoverage::Exhausted { .. } => None,
    }
}

fn media_retry_enabled(browse:bool,same:bool,pending:bool,failed:bool,error:Option<ShotError>)->bool{
    browse && same && !pending && (failed||error.is_some())
}

fn media_list_viewport_jump(
    count: usize, origin: usize, height: f32, forward: bool,
    rect: impl Fn(usize) -> Option<Rect>,
) -> Option<usize> {
    if origin >= count || !height.is_finite() || height <= 0.0 { return None; }
    let origin_y = rect(origin)?.center().y;
    if !origin_y.is_finite() { return None; }
    let goal = origin_y + if forward { height } else { -height };
    let mut best = None;
    let mut distance = f32::INFINITY;
    let mut consider = |index| {
        let Some(r) = rect(index).filter(|r| r.is_finite() && r.is_positive()) else { return; };
        let delta = (r.center().y - goal).abs();
        if delta < distance { best = Some(index); distance = delta; }
    };
    if forward {
        for i in origin + 1..count { consider(i); }
    } else {
        for i in (0..origin).rev() { consider(i); }
    }
    best
}

fn steam_grid_scroll(offset: f32, viewport: f32, content: f32, manual: f32, reveal: Option<(f32, f32)>) -> f32 {
    if !viewport.is_finite() || !content.is_finite() || viewport <= 0.0 {
        return 0.0;
    }
    let limit = (content - viewport).max(0.0);
    let offset = if offset.is_finite() { offset.clamp(0.0, limit) } else { 0.0 };
    let target = if manual.is_finite() && manual != 0.0 {
        offset + manual
    } else if let Some((top, bottom)) = reveal.filter(|(top, bottom)| top.is_finite() && bottom.is_finite()) {
        if top < offset || bottom - top >= viewport {
            top
        } else {
            offset.max(bottom - viewport)
        }
    } else {
        offset
    };
    target.clamp(0.0, limit)
}

fn steam_shelf_restore_offset(offset: f32, viewport: f32, content: f32,
    reveal: Option<(f32, f32)>, fraction: Option<f32>) -> f32
{
    // Rebuild the scroll position from the resolved row's new location,
    // then use ordinary reveal/clamping if the previous placement cannot fit.
    let restored = reveal.zip(fraction).map_or(offset, |((top, _), y)| top - y * viewport);
    steam_grid_scroll(restored, viewport, content, 0.0, reveal)
}

fn steam_shelf_input_fence(fenced: &mut bool, projection_changed: bool, contact_busy: bool) -> bool {
    let block = *fenced || projection_changed;
    *fenced = block && contact_busy;
    block
}

fn use_steam_media_loading_grid(same_scope: bool, pending: bool, failed: bool, error: Option<ShotError>) -> bool {
    same_scope && pending && !failed && error.is_none()
}

/// Compute the Steam Game Mode 4-column 16:9 media gallery layout inside
/// `stage_area`, ensuring header filter pills meet the `>= 44 px` ergonomic floor.
#[cfg(test)]
fn layout_steam_media_stage(
    stage_area: Rect,
    item_count: usize,
    scale: f32,
) -> MediaGalleryLayout {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let mut layout = steam_skin_views::layout_media_gallery(stage_area, item_count, s);
    let min_pill_h = MIN_MEDIA_ACTION_PILL_HEIGHT.min(stage_area.height().max(0.0));
    if layout.filter_pill_rect.height() < min_pill_h && layout.filter_pill_rect.width() > 0.0 {
        let extra = min_pill_h - layout.filter_pill_rect.height();
        layout.header_rect.max.y = (layout.header_rect.max.y + extra).min(stage_area.bottom());
        layout.filter_pill_rect = Rect::from_min_size(
            pos2(
                layout.header_rect.left(),
                layout.header_rect.center().y - min_pill_h * 0.5,
            ),
            vec2(layout.filter_pill_rect.width(), min_pill_h),
        );
        let shift =
            (layout.header_rect.bottom() + 12.0 * s.max(0.5) - layout.grid_rect.top()).max(0.0);
        if shift > 0.0 {
            layout.grid_rect = layout.grid_rect.translate(vec2(0.0, shift));
            for tile in &mut layout.tiles {
                tile.rect = tile.rect.translate(vec2(0.0, shift));
                tile.local_badge_rect = tile.local_badge_rect.translate(vec2(0.0, shift));
            }
            layout.content_height += shift;
        }
    }
    layout
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmKind {
    Delete,
    Share,
}

/// The album index and basename are not a source identity. In the global
/// gallery they can even describe another game's equal-named screenshot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfirmEntry {
    source: EntrySource,
    media: MediaKind,
    app: AppId,
    root: PathBuf,
}

impl ConfirmEntry {
    fn from_album(album: &Album, scope: AppId) -> Option<Self> {
        let source = *album.sources.get(album.at)?;
        // Recordings and per-game screenshot directories have already been
        // classified by their verified scan source; never infer that source
        // from a filename extension. Primary may contain validated clips.
        let media = match source {
            EntrySource::Recordings => MediaKind::Clip,
            EntrySource::GameShots(_) => MediaKind::Screenshot,
            EntrySource::Primary => album.current_kind()?,
        };
        Some(Self {
            source, media,
            app: album_entry_app_id(album, album.at, scope)?,
            root: album.current_root_path()?.to_path_buf(),
        })
    }

    // The global tile's parsed app tag must agree with the authoritative
    // recording receipt. Recheck on open and on the committing edge rather
    // than scanning the private manifest directory on every visual frame.
    fn owned_for(&self, owner: u64, album: &Album) -> bool {
        if self.source != EntrySource::Recordings { return true; }
        let Some(path) = album.current_local_path() else { return false; };
        if path.parent() != Some(self.root.as_path()) { return false; }
        recording::owned_recording_assets(&self.root, owner).remove(&path)
            .is_some_and(|asset| asset.scope.account == owner && asset.scope.app_id == self.app
                && recording::owned_recording_stamp_current(&asset))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfirmState {
    kind: ConfirmKind,
    owner: u64,
    game: AppId,
    shared: bool,
    entry: ConfirmEntry,
    name: std::ffi::OsString,
    label: String,
    local_path: Option<String>,
    file_id: Option<FileIdentity>,
    stamp: Option<FileStamp>,
    return_focus: Id,
    reviewed: bool,
}

impl ConfirmState {
    #[allow(clippy::too_many_arguments)]
    fn open(
        kind: ConfirmKind,
        owner: u64,
        game: AppId,
        shared: bool,
        entry: ConfirmEntry,
        name: std::ffi::OsString,
        label: String,
        local_path: Option<String>,
        file_id: Option<FileIdentity>,
        stamp: Option<FileStamp>,
        return_focus: Id,
    ) -> Option<Self> {
        if owner as u32 == 0 || entry.app == 0 || (game != 0 && game != entry.app)
            || name.is_empty() || entry.root.as_os_str().is_empty()
        {
            return None;
        }
        match kind {
            // Shared legacy screenshots are never deletable from this gallery.
            ConfirmKind::Delete if shared || file_id.is_none()
                || (entry.media == MediaKind::Clip && stamp.is_none()) => return None,
            ConfirmKind::Share if stamp.is_none() || file_id.is_none() => return None,
            _ => {}
        }
        Some(Self { kind, owner, game, shared, entry, name, label, local_path, file_id, stamp, return_focus, reviewed: false })
    }

    fn open_from_album(kind: ConfirmKind, owner: u64, game: AppId, shared: bool,
        album: &Album, origin: Id) -> Option<Self>
    {
        let entry = ConfirmEntry::from_album(album, game)?;
        if !entry.owned_for(owner, album) { return None; }
        Self::open(kind, owner, game, shared, entry,
            album.names.get(album.at)?.clone(), album.label.clone(),
            album.current_local_path().map(|p| display_local_path(&p)),
            album.selected_id, album.inspected, origin)
    }

    fn matches_album(&self, owner: u64, scope: AppId, shared: bool, album: &Album) -> bool {
        let entry = ConfirmEntry::from_album(album, scope);
        self.matches_target(owner, scope, shared, entry.as_ref(),
            album.names.get(album.at).map(std::ffi::OsString::as_os_str),
            album.selected_id, album.inspected)
    }

    fn matches_target(
        &self,
        owner: u64,
        game: AppId,
        shared: bool,
        entry: Option<&ConfirmEntry>,
        name: Option<&std::ffi::OsStr>,
        file_id: Option<FileIdentity>,
        stamp: Option<FileStamp>,
    ) -> bool {
        if self.owner != owner || self.game != game || self.shared != shared
            || entry != Some(&self.entry) || name != Some(self.name.as_os_str())
            || self.file_id.is_none() || self.file_id != file_id
        {
            return false;
        }
        match self.kind {
            ConfirmKind::Delete if self.entry.media == MediaKind::Clip =>
                !shared && same_reviewed_media_stamp(self.stamp, stamp),
            ConfirmKind::Delete => !shared && self.stamp.is_none_or(|old| Some(old) == stamp),
            ConfirmKind::Share => self.stamp.is_some() && self.stamp == stamp,
        }
    }

    fn copy_for(kind: ConfirmKind, media: MediaKind) -> (&'static str, &'static str, &'static str, Kind) {
        match (kind, media) {
            (ConfirmKind::Delete, MediaKind::Screenshot) => (
                t!("Delete this screenshot?"),
                t!("This permanently deletes the screenshot and its thumbnail from this device."),
                t!("Confirm delete"), Kind::Danger,
            ),
            (ConfirmKind::Delete, MediaKind::Clip) => (
                t!("Delete this recording?"),
                t!("This permanently deletes the recording and its thumbnail from this device."),
                t!("Confirm delete"), Kind::Danger,
            ),
            (ConfirmKind::Share, MediaKind::Screenshot) => (
                t!("Locate screenshot file"),
                t!("Local file only (never auto-uploaded). Copy this exact path to the clipboard?"),
                t!("Copy path"), Kind::Primary,
            ),
            (ConfirmKind::Share, MediaKind::Clip) => (
                t!("Locate recording file"),
                t!("Local file only (never auto-uploaded). Copy this exact path to the clipboard?"),
                t!("Copy path"), Kind::Primary,
            ),
        }
    }

    fn feedback(kind: ConfirmKind, media: MediaKind, success: bool) -> &'static str {
        match (kind, media, success) {
            (ConfirmKind::Share, MediaKind::Screenshot, true) => t!("Screenshot path copied"),
            (ConfirmKind::Share, MediaKind::Clip, true) => t!("Recording path copied"),
            (ConfirmKind::Share, MediaKind::Screenshot, false) => t!("Unable to load local screenshots"),
            (ConfirmKind::Share, MediaKind::Clip, false) => t!("Unable to load local recording"),
            (ConfirmKind::Delete, MediaKind::Screenshot, true) => t!("Screenshot deleted"),
            (ConfirmKind::Delete, MediaKind::Clip, true) => t!("Recording deleted"),
            (ConfirmKind::Delete, MediaKind::Screenshot, false) => t!("Couldn't delete screenshot"),
            (ConfirmKind::Delete, MediaKind::Clip, false) => t!("Couldn't delete recording"),
        }
    }
}

/// An action is admissible only after a complete prior presentation of the
/// same draft, geometry and semantic target, followed by a fresh press.
/// This also keeps a release from an old crop/decoder from activating a row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TrimGesture {
    shown: Option<(u64, Id)>,
    held: Option<Id>,
}

impl TrimGesture {
    fn continues(&self, frame: u64, view: Option<Id>) -> bool {
        self.shown.zip(view).is_some_and(|((old_frame, old), view)|
            old_frame.checked_add(1) == Some(frame) && old == view)
    }

    // Only an actual relative controller step can reseal its own presentation.
    // The buttons and value lines are painted on that same frame, with the
    // updated value. No stale pointer claim or unrelated action gets carried.
    fn reseal_step(&mut self, frame: u64, previous: Id, presented: Id) {
        if self.held.is_none() && self.shown == Some((frame, previous)) {
            self.shown = Some((frame, presented));
        }
    }

    fn observe(&mut self, frame: u64, view: Option<Id>, pressed: bool,
        down_on: bool, released_on: bool) -> bool
    {
        let continuous = self.continues(frame, view);
        let held = self.held.take();
        self.shown = view.map(|view| (frame, view));
        let Some(view) = view else { return false; };
        if !continuous || (!pressed && held != Some(view)) { return false; }
        if down_on { self.held = Some(view); }
        down_on || released_on
    }
}

#[derive(Clone)]
struct TrimStepPresentation {
    control: Id,
    geometry: Id,
    label: String,
    before: Id,
}

fn trim_relative_step(id: Id) -> bool {
    [trim_control_id("point-dec"), trim_control_id("point-inc"), trim_start_dec_id(),
        trim_start_inc_id(), trim_end_dec_id(), trim_end_inc_id()].contains(&id)
}

/// An explicit motion preview may wait for the cancelled endpoint decoder to
/// relinquish its worker lease. It must never retarget a later draft or visit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrimMotionRequest {
    key: TrimReviewKey,
    visit: (u64, u64, u64),
    draft_instance: u64,
    input_instance: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrimModalState {
    source_path: PathBuf,
    source_stamp: Option<recording::TrimSourceStamp>,
    label: String,
    size_bytes: u64,
    // The physical header is rechecked on the pinned decoder input. The editor
    // timeline may be shorter: never extend it past the owned publication.
    header_duration_ms: u64,
    total_duration_ms: u64,
    range: ClipTrimRangeMs,
    return_focus: Id,
    reviewed: bool,
    cursor_ms: u64,
    scrub_serial: Option<u64>,
    selected_recheck: Option<u64>,
    motion_request: Option<TrimMotionRequest>,
    rail_pointer: TimelinePointer<TrimRailView>,
    review_frame: Option<u64>,
    draft_instance: u64,
    input_instance: u64,
    control_gestures: std::collections::HashMap<Id, TrimGesture>,
}

impl TrimModalState {
    const STEP_MS: i64 = 5_000;

    fn open(
        source_path: PathBuf,
        label: String,
        size_bytes: u64,
        total_duration_ms: u64,
        return_focus: Id,
    ) -> Option<Self> {
        if !is_clip_file(&source_path) { return None; }
        // The real measured bound is authoritative even below one second.
        let range=checked_trim_range_ms(0,total_duration_ms,total_duration_ms)?;
        Some(Self {
            source_path,
            source_stamp: None,
            label,
            size_bytes,
            header_duration_ms: total_duration_ms,
            total_duration_ms,
            range,
            return_focus,
            reviewed: false,
            cursor_ms: 0,
            scrub_serial: None,
            selected_recheck: None,
            motion_request: None,
            rail_pointer: TimelinePointer::default(),
            review_frame: None,
            draft_instance: next_media_d01_instance(),
            input_instance: next_media_d01_instance(),
            control_gestures: Default::default(),
        })
    }

    fn open_bound(source_path:PathBuf,label:String,size_bytes:u64,total_duration_ms:u64,
        return_focus:Id,expected_visible:FileStamp)->Option<Self>
    {
        let mut state=Self::open(source_path,label,size_bytes,total_duration_ms,return_focus)?;
        let visible=||std::fs::symlink_metadata(&state.source_path).ok()
            .and_then(|meta|entry_stamp(state.source_path.file_name()?,&meta));
        if visible()!=Some(expected_visible){return None;}
        let bound=recording::TrimSourceStamp::read(&state.source_path).ok()?;
        if visible()!=Some(expected_visible)||recording::TrimSourceStamp::read(&state.source_path).ok()!=Some(bound){
            return None;
        }
        state.source_stamp=Some(bound);
        Some(state)
    }

    // Both controller entry points bind the same authority used by selection
    // playback and owned export. Read the receipt on the opening edge, never
    // on every paint. A shorter receipt narrows the rail, not the file witness.
    fn open_owned(album: &Album, owner: u64, view_game: AppId, return_focus: Id) -> Option<Self> {
        if owner == 0 || album.sources.get(album.at) != Some(&EntrySource::Recordings) { return None; }
        let path = album.current_local_path()?;
        let root = album.recordings_path.as_deref()?;
        if path.parent() != Some(root) { return None; }
        let app = album_entry_app_id(album, album.at, view_game)?;
        let asset = recording::owned_recording_assets(root, owner).remove(&path)?;
        if asset.scope.account != owner || asset.scope.app_id != app || asset.path != path {
            return None;
        }
        let measured = trim_offer(Some(album))?;
        let mut state = Self::open_bound(path, album.label.clone(), album.current_size_bytes()?,
            measured, return_focus, album.inspected?)?;
        if state.source_stamp != Some(asset.publication_stamp()) { return None; }
        let limit = measured.min(asset.duration_ms);
        state.range = checked_trim_range_ms(0, limit, measured)?;
        state.total_duration_ms = limit;
        Some(state)
    }

    fn review_key(&self)->Option<TrimReviewKey> {
        if !self.can_export(){return None;}
        Some(TrimReviewKey{source:self.source_path.clone(),stamp:self.source_stamp?,
            range:self.range,total:self.total_duration_ms,header_ms:self.header_duration_ms})
    }

    fn action_view(&self, visit: (u64,u64,u64), geometry: Id, text: &str, cancel: bool) -> Id {
        if cancel { Id::new((visit, geometry, "trim-cancel")) }
        else { Id::new((visit, geometry, text, self.range.start_ms, self.range.end_ms,
            self.total_duration_ms, self.cursor_ms, self.selected_recheck)) }
    }

    fn reseal_relative_step(&mut self, frame: u64, visit: (u64,u64,u64),
        applied: Id, presentation: Option<&TrimStepPresentation>)
    {
        let Some(p) = presentation.filter(|p| p.control == applied && trim_relative_step(applied)) else { return; };
        let now = self.action_view(visit, p.geometry, &p.label, false);
        if let Some(gesture) = self.control_gestures.get_mut(&applied) {
            gesture.reseal_step(frame, p.before, now);
        }
    }

    fn step_start(&mut self, delta_ms: i64) -> bool {
        let max_start = self.range.end_ms.saturating_sub(1);
        let next = if delta_ms < 0 {
            self.range.start_ms.saturating_sub(delta_ms.unsigned_abs())
        } else {
            self.range.start_ms.saturating_add(delta_ms as u64)
        };
        self.replace_range(next.min(max_start), self.range.end_ms)
    }

    fn step_end(&mut self, delta_ms: i64) -> bool {
        let min_end = self.range.start_ms.saturating_add(1);
        let max_end = self.total_duration_ms;
        if min_end > max_end { return false; }
        let next = if delta_ms < 0 {
            self.range.end_ms.saturating_sub(delta_ms.unsigned_abs())
        } else {
            self.range.end_ms.saturating_add(delta_ms as u64)
        };
        self.replace_range(self.range.start_ms, next.clamp(min_end, max_end))
    }

    fn apply_endpoint_edit(&mut self, set_start: bool, set_end: bool, start_delta: i64, end_delta: i64) -> bool {
        // A single activation owns the transition. Conflicting edges must
        // not move both endpoints or accidentally choose one by call order.
        match (set_start, set_end, start_delta, end_delta) {
            (true, false, 0, 0) => self.set_cursor_endpoint(true),
            (false, true, 0, 0) => self.set_cursor_endpoint(false),
            (false, false, delta, 0) if delta != 0 => self.step_start(delta),
            (false, false, 0, delta) if delta != 0 => self.step_end(delta),
            _ => false,
        }
    }

    fn place_cursor(&mut self, ms: u64) -> bool {
        if ms > self.total_duration_ms { return false; }
        if self.cursor_ms != ms { self.motion_request = None; }
        self.cursor_ms=ms;
        // A fresh release at the same millisecond is still a new request.
        // No held/hover position can create a seek ticket.
        self.scrub_serial=Some(next_media_d01_instance());
        true
    }

    fn scrub_key(&self, visit: (u64,u64,u64)) -> Option<TrimScrubKey> {
        let mut source = self.review_key()?;
        let (range, last) = trim_scrub_window(self.cursor_ms, source.total)?;
        source.range = range;
        Some(TrimScrubKey { source, visit, draft: self.draft_instance,
            serial: self.scrub_serial?, point_ms: self.cursor_ms, last })
    }

    fn set_cursor_endpoint(&mut self, start: bool) -> bool {
        let (a, b) = if start {
            (self.cursor_ms, self.range.end_ms)
        } else {
            (self.range.start_ms, self.cursor_ms)
        };
        self.replace_range(a, b)
    }

    fn replace_range(&mut self, start: u64, end: u64) -> bool {
        let Some(next) = checked_trim_range_ms(start, end, self.total_duration_ms) else {
            return false;
        };
        if next == self.range { return false; }
        self.range = next;
        self.record_presentation(0, false);
        self.motion_request = None;
        true
    }

    fn previously_presented(&self, frame: u64) -> bool {
        self.reviewed && self.review_frame.and_then(|seen| seen.checked_add(1)) == Some(frame)
    }

    fn record_presentation(&mut self, frame: u64, presented: bool) -> bool {
        if !presented {
            self.reviewed = false;
            self.review_frame = None;
            return false;
        }
        // A covered/skipped frame breaks endpoint review just like input ownership.
        let new_review = !self.previously_presented(frame) && self.review_frame != Some(frame);
        self.reviewed = true;
        self.review_frame = Some(frame);
        new_review
    }

    /// Motion preview never credits the export gate. Keep the original
    /// source/range/cursor/job selection while requiring a new endpoint paint.
    fn prepare_motion_preview(&mut self) {
        self.record_presentation(0, false);
        self.reset_input();
    }

    fn request_motion_preview(&mut self, key: TrimReviewKey, visit: (u64,u64,u64)) -> bool {
        if self.motion_request.is_some() || self.review_key().as_ref() != Some(&key) {
            return false;
        }
        self.prepare_motion_preview();
        self.motion_request = Some(TrimMotionRequest {
            key, visit, draft_instance: self.draft_instance, input_instance: self.input_instance,
        });
        true
    }

    fn take_motion_preview(&mut self, visit: (u64,u64,u64), visible: bool, endpoint_busy: bool)
        -> Option<TrimReviewKey>
    {
        let pending = self.motion_request.as_ref()?;
        if !visible || pending.visit != visit || pending.draft_instance != self.draft_instance
            || pending.input_instance != self.input_instance
            || self.review_key().as_ref() != Some(&pending.key)
        {
            self.motion_request = None;
            return None;
        }
        if endpoint_busy { return None; }
        self.motion_request.take().map(|request| request.key)
    }

    fn cancel_motion_preview(&mut self) -> bool {
        if self.motion_request.take().is_none() { return false; }
        self.prepare_motion_preview();
        true
    }

    fn reset_input(&mut self) {
        self.motion_request = None;
        self.input_instance = next_media_d01_instance();
        self.rail_pointer = TimelinePointer::default();
        self.control_gestures.clear();
    }

    fn can_export(&self) -> bool {
        checked_trim_range_ms(self.range.start_ms,self.range.end_ms,self.total_duration_ms).is_some()
    }
}

fn checked_trim_range_ms(start: u64, end: u64, total: u64) -> Option<ClipTrimRangeMs> {
    // Bound both ends before the signed backend constructor. No truncation.
    i64::try_from(total).ok()?;
    ClipTrimRangeMs::checked(i64::try_from(start).ok()?,i64::try_from(end).ok()?,total)
}

fn trim_coarse_step_ms(total: u64) -> i64 {
    if total < 100 { 1 } else if total < 1_000 { 100 }
    else if total < 5_000 { 500 } else { TrimModalState::STEP_MS }
}

fn format_trim_ms(ms: u64) -> String {
    let whole=ms/1000;
    let hours=whole/3600;
    if hours>0 { format!("{hours:02}:{:02}:{:02}.{:03}",whole/60%60,whole%60,ms%1000) }
    else { format!("{:02}:{:02}.{:03}",whole/60,whole%60,ms%1000) }
}

fn format_clip_ms(ms: u64) -> String {
    // Preserve old whole-second gallery text; a fractional or subsecond clip
    // displays the actual duration instead of a misleading 0:00.
    if ms%1000==0 && ms/1000<=u64::from(u32::MAX) {
        recording::format_duration_secs((ms/1000) as u32)
    } else { format_trim_ms(ms) }
}

/// Identity of the visible hit rectangle and the axis actually being painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TimelineGeometry([u32; 10]);

impl TimelineGeometry {
    fn new(hit: Rect, axis: Rect, pixels_per_point: f32, scale: f32) -> Option<Self> {
        if !hit.is_finite() || !hit.is_positive() || !axis.is_finite() || !axis.is_positive()
            || !pixels_per_point.is_finite() || pixels_per_point <= 0.0
            || !scale.is_finite() || scale <= 0.0
        {
            return None;
        }
        Some(Self([
            hit.left(), hit.top(), hit.right(), hit.bottom(),
            axis.left(), axis.top(), axis.right(), axis.bottom(),
            pixels_per_point, scale,
        ].map(f32::to_bits)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrimRailView {
    geometry: TimelineGeometry,
    owner: u64,
    login_epoch: u64,
    visit: u64,
    source_stamp: recording::TrimSourceStamp,
    scope: Id,
    range: ClipTrimRangeMs,
    total: u64,
}

type TimelineTouch = (egui::TouchDeviceId, egui::TouchId);

#[derive(Clone, Copy, Debug, Default)]
struct TimelinePointerSample {
    live: bool,
    pressed: bool,
    down: bool,
    captured_press: bool,
    drag_x: Option<f32>,
    released_x: Option<f32>,
    touch: Option<TimelineTouch>,
    touch_start: bool,
    touch_end: bool,
}

impl TimelinePointerSample {
    fn read(ui: &Ui, hit: Rect, clip: Rect, response: Option<&egui::Response>) -> Self {
        let primary = egui::PointerButton::Primary;
        let clip = clip.intersect(ui.clip_rect());
        // A real click makes Response::clicked_by read the context's input too.
        // Snapshot the response before ui.input takes the non-reentrant context lock.
        let clicked = response.is_some_and(|r| r.clicked_by(primary));
        let down_on = response.is_some_and(|r| r.is_pointer_button_down_on());
        let stopped = response.is_some_and(|r| r.drag_stopped());
        let drag_x = response.and_then(|r| r.interact_pointer_pos())
            .filter(|pos| clip.contains(*pos)).map(|pos| pos.x);
        ui.input(|i| {
            let mut presses = 0;
            let mut releases = 0;
            let mut press = None;
            let mut release = None;
            let mut touch = None;
            let mut touch_start = false;
            let mut touch_end = false;
            let mut live = i.raw.focused && i.viewport().focused != Some(false)
                && i.viewport().minimized != Some(true)
                && !i.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false)));
            for event in &i.raw.events {
                match event {
                    egui::Event::PointerButton { pos, button, pressed, .. } if *button == primary => {
                        if *pressed {
                            presses += 1;
                            if release.is_some() { live = false; }
                            press = Some(*pos);
                        } else {
                            releases += 1;
                            release = Some(*pos);
                        }
                    }
                    // Touch integrations often send PointerGone AFTER a valid
                    // release. A disappearance before release is not a click.
                    egui::Event::PointerGone if release.is_none() => live = false,
                    egui::Event::WindowFocused(false) => live = false,
                    egui::Event::Touch { device_id, id, phase, pos, .. } => {
                        let identity = (*device_id, *id);
                        live &= touch.replace(identity).is_none_or(|old| old == identity);
                        match phase {
                            egui::TouchPhase::Start => {
                                live &= !touch_start && !touch_end && hit.contains(*pos) && clip.contains(*pos);
                                touch_start = true;
                            }
                            egui::TouchPhase::End => {
                                live &= !touch_end && clip.contains(*pos);
                                touch_end = true;
                            }
                            egui::TouchPhase::Cancel => live = false,
                            egui::TouchPhase::Move => {}
                        }
                    }
                    _ => {}
                }
            }
            live &= presses <= 1 && releases <= 1;
            Self {
                live,
                pressed: presses != 0 || i.pointer.primary_pressed(),
                down: i.pointer.primary_down(),
                captured_press: (clicked || down_on || stopped)
                    && press.is_some_and(|pos| hit.contains(pos) && clip.contains(pos)),
                drag_x,
                released_x: release.filter(|pos| (clicked || stopped) && clip.contains(*pos))
                    .map(|pos| pos.x),
                touch,
                touch_start,
                touch_end,
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TimelinePointerUpdate {
    blocking: bool,
    continuous: bool,
    started: bool,
    preview_x: Option<f32>,
    committed_x: Option<f32>,
}

/// egui can deliver a hit from the preceding layout. Admit a new press only
/// for a rail actually shown with the same identity and geometry; never
/// reinterpret its release on a new layout, source, or hidden frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TimelinePointer<K> {
    frame: Option<u64>,
    shown: Option<K>,
    held: Option<K>,
    held_touch: Option<TimelineTouch>,
    draining: bool,
    blocked_this_frame: bool,
}

impl<K> Default for TimelinePointer<K> {
    fn default() -> Self {
        Self { frame: None, shown: None, held: None, held_touch: None, draining: false, blocked_this_frame: false }
    }
}

impl<K: Copy + Eq> TimelinePointer<K> {
    // B cancels the preview, not its stored cursor. Drain the same captured
    // press until neutral so the later touch release cannot commit.
    fn cancel_held(&mut self) -> bool {
        if self.held.take().is_none() && !self.draining { return false; }
        self.held_touch=None;
        self.shown=None;
        self.draining=true;
        self.blocked_this_frame=true;
        true
    }

    fn observe(&mut self, frame: u64, view: Option<K>, sample: TimelinePointerSample) -> TimelinePointerUpdate {
        if self.frame == Some(frame) {
            return TimelinePointerUpdate { blocking: self.blocked_this_frame,
                ..Default::default() };
        }
        let was_held = self.held.take();
        let was_touch = self.held_touch.take();
        let was_draining = self.draining;
        let consecutive = self.frame.and_then(|f| f.checked_add(1)) == Some(frame);
        let same = sample.live && consecutive && view.is_some() && view == self.shown;
        self.frame = Some(frame);
        self.shown = if sample.live { view } else { None };
        let candidate_press = sample.pressed && sample.captured_press;
        let started = !was_draining && same && candidate_press && was_held.is_none()
            && (sample.touch.is_none() || sample.touch_start);
        // A raw touch ID must stay bound to the emulated pointer. A quiet
        // hold may have no touch event this frame; a release of a known touch
        // must have that contact's End, not another finger or a mouse edge.
        let same_contact = match was_touch {
            Some(old) => !sample.touch_start
                && (sample.touch == Some(old) || sample.down && sample.touch.is_none()),
            None => sample.touch.is_none(),
        };
        let owns = started || (same && !sample.pressed && was_held.is_some()
            && was_held == view && same_contact);
        let contact = if started { sample.touch } else { was_touch };
        let released_contact = match contact {
            Some(old) => sample.touch == Some(old) && sample.touch_end,
            None => sample.touch.is_none(),
        };
        let blocking = owns || was_held.is_some() || was_draining || candidate_press;
        self.held = if owns && sample.down { view } else { None };
        self.held_touch = if self.held.is_some() { contact } else { None };
        self.draining = blocking && self.held.is_none() && sample.down;
        self.blocked_this_frame = blocking;
        TimelinePointerUpdate {
            blocking,
            continuous: same,
            started,
            preview_x: if owns && sample.down { sample.drag_x } else { None },
            committed_x: if owns && !sample.down && released_contact { sample.released_x } else { None },
        }
    }
}

fn timeline_fraction(axis: Rect, x: f32) -> Option<f64> {
    if !x.is_finite() || !axis.is_finite() || !axis.is_positive() { return None; }
    let left = f64::from(axis.left());
    let width = f64::from(axis.right()) - left;
    Some(((f64::from(x) - left) / width).clamp(0.0, 1.0))
}

const TRIM_PREVIEW_CAPTION_H: f32 = 36.0;

fn trim_preview_columns(left: f32, top: f32, width: f32, gap: f32, height: f32) -> [Rect;3] {
    let w = ((width - 2.0 * gap) / 3.0).max(0.0);
    std::array::from_fn(|i| Rect::from_min_size(pos2(left + i as f32 * (w + gap),top),vec2(w,height)))
}

/// Pixel positions use the visible full track, not the card, viewport or hit slop.
fn trim_track_ms(track: Rect, x: f32, total: u64) -> Option<u64> {
    (total != 0 && i64::try_from(total).is_ok()).then_some(())?;
    let fraction=timeline_fraction(track,x)?;
    if fraction==0.0 { return Some(0); }
    if fraction==1.0 { return Some(total); }
    Some(((fraction*total as f64).round() as u64).min(total))
}

fn trim_offer(album: Option<&Album>) -> Option<u64> {
    let album = album?;
    if album.sources.get(album.at) != Some(&EntrySource::Recordings) {
        return None;
    }
    // A positive measured fractional duration is a real editable timeline.
    album.durations.get(album.at).copied().flatten()
        .filter(|&ms|checked_trim_range_ms(0,ms,ms).is_some())
}

fn trim_review_presented(
    matching: bool, previews_visible: bool, source_current: bool, mutating: bool,
) -> bool {
    matching && previews_visible && source_current && !mutating
}


// A review is tied to the exact selected source AND complete interval.
// Neither a cached cover image nor a successful decode on an earlier range is
// accepted as the current review. No persistent thumbnail cache is used here.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrimReviewKey {
    source: PathBuf,
    stamp: recording::TrimSourceStamp,
    range: ClipTrimRangeMs,
    total: u64,      // editable end: min(measured header, owned publication)
    header_ms: u64,  // exact source header witness, not the selectable end
}
impl TrimReviewKey {
    fn same_source_timeline(&self, other: &Self) -> bool {
        self.source == other.source && self.stamp == other.stamp
            && self.header_ms == other.header_ms && self.total == other.total
    }

    fn current(&self) -> bool {
        recording::TrimSourceStamp::read(&self.source).ok() == Some(self.stamp)
            && self.total <= self.header_ms
            && checked_trim_range_ms(self.range.start_ms,self.range.end_ms,self.total).is_some()
    }
    #[cfg(test)]
    fn bounds_ms(&self) -> (u64,u64) {
        (self.range.start_ms,self.range.end_ms)
    }
}

// Cursor review is independently scoped from the export endpoints. The
// terminal cursor is exclusive: request the last actually proven picture in
// the preceding millisecond, never seek to a guessed frame at media duration.
fn trim_scrub_window(point: u64, total: u64) -> Option<(ClipTrimRangeMs, bool)> {
    if point > total || total == 0 { return None; }
    let last = point == total;
    let start = if last { total - 1 } else { point };
    Some((checked_trim_range_ms(start, start.checked_add(1)?, total)?, last))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrimScrubKey {
    source: TrimReviewKey,
    visit: (u64,u64,u64),
    draft: u64,
    serial: u64,
    point_ms: u64,
    last: bool,
}

type TrimScrubFrame = (egui::ColorImage, i64);
struct PendingTrimScrub {
    key: TrimScrubKey,
    cancel: Arc<AtomicBool>,
    receiver: oneshot::Receiver<Result<TrimScrubFrame, &'static str>>,
}
impl Drop for PendingTrimScrub {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}
enum TrimScrubReview {
    Pending(PendingTrimScrub),
    Ready { key: TrimScrubKey, image: egui::TextureHandle, pts_us: i64 },
    Failed { key: TrimScrubKey },
}
impl TrimScrubReview {
    fn key(&self) -> &TrimScrubKey {
        match self {
            Self::Pending(p) => &p.key,
            Self::Ready { key,.. } | Self::Failed { key } => key,
        }
    }
}
fn retire_other_scrub(review: &mut Option<TrimScrubReview>, current: Option<&TrimScrubKey>) {
    if review.as_ref().is_some_and(|old| Some(old.key()) != current) {
        *review = None;
    }
}

static TRIM_PREVIEW_BUSY: AtomicBool = AtomicBool::new(false);

fn pinned_trim_source(key:&TrimReviewKey) -> Result<File,&'static str> {
    use std::os::unix::fs::MetadataExt;
    if !key.current() { return Err(t!("Clip source changed before export")); }
    let opened=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
        .open(&key.source).map_err(|_| t!("Clip source changed before export"))?;
    let a=opened.metadata().map_err(|_|t!("Clip source changed before export"))?;
    let b=std::fs::symlink_metadata(&key.source).map_err(|_|t!("Clip source changed before export"))?;
    let stamp=|m:&std::fs::Metadata|(m.dev(),m.ino(),m.len(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec());
    if !a.is_file() || stamp(&a)!=stamp(&b) || !key.current() {
        return Err(t!("Clip source changed before export"));
    }
    Ok(opened)
}

fn trim_seek_command(ffmpeg:&Path, source:File, frame:usize, out:File) -> std::process::Command {
    use std::process::Stdio;
    let mut cmd=recording::media_command(ffmpeg);
    // Decode the exact presentation ordinal selected from v:0 on the same
    // stamped input; no keyframe seek, guessed fps or end-minus-100ms.
    let filter=format!("trim=start_frame={}:end_frame={},scale=480:270:force_original_aspect_ratio=decrease",
        frame,frame.saturating_add(1));
    cmd.args(["-nostdin","-hide_banner","-loglevel","error","-xerror","-protocol_whitelist","file",
        "-format_whitelist","mov,mp4,m4a,3gp,3g2,mj2,matroska,webm","-i","/proc/self/fd/0",
        "-map","0:v:0","-an","-sn","-dn","-frames:v","1","-vf",&filter,"-fps_mode","passthrough",
        "-c:v","mjpeg","-q:v","4","-fs","2097152","-f","image2pipe","pipe:1"])
        .stdin(source).stdout(out).stderr(Stdio::null());
    cmd
}

fn seek_trim_frame(key:&TrimReviewKey, ffmpeg:&Path, frame:usize, cancel:&AtomicBool)
    -> Result<egui::ColorImage,&'static str>
{
    use std::io::{Seek,SeekFrom};
    if cancel.load(Ordering::Acquire) { return Err(t!("This video can't be played")); }
    let mut source=pinned_trim_source(key)?;
    if local::media_manager::clip_trim_limit_ms(&mut source)!=Some(key.header_ms)
        || source.seek(SeekFrom::Start(0)).is_err()
    {return Err(t!("Clip source changed before export"));}
    let mut output=tempfile::tempfile().map_err(|_|t!("This video can't be played"))?;
    let writer=output.try_clone().map_err(|_|t!("This video can't be played"))?;
    let mut child=ClipChild::spawn(trim_seek_command(ffmpeg,source,frame,writer))
        .map_err(|_|t!("This video can't be played"))?;
    let deadline=std::time::Instant::now()+Duration::from_secs(45);
    let status=loop {
        if cancel.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
            let _=child.finish(); return Err(t!("This video can't be played"));
        }
        match child.exited() {
            Ok(true)=>break child.finish().map_err(|_|t!("This video can't be played"))?,
            Ok(false)=>std::thread::sleep(Duration::from_millis(15)),
            Err(_) => return Err(t!("This video can't be played")),
        }
    };
    if cancel.load(Ordering::Acquire) || !key.current() { return Err(t!("Clip source changed before export")); }
    let len=output.metadata().map_err(|_|t!("This video can't be played"))?.len();
    if !status.success() || len==0 || len>2<<20 || output.seek(SeekFrom::Start(0)).is_err() {
        return Err(t!("This video can't be played"));
    }
    let image=Screenshots::decode_file(output,Some((480,270))).map_err(|_|t!("This video can't be played"))?;
    if !key.current() || cancel.load(Ordering::Acquire) { return Err(t!("Clip source changed before export")); }
    Ok(image)
}

type TrimFrames = (egui::ColorImage,egui::ColorImage,[i64;2]);
struct PendingTrimReview {
    key:TrimReviewKey,
    cancel:Arc<AtomicBool>,
    receiver:oneshot::Receiver<Result<TrimFrames,&'static str>>,
}
impl Drop for PendingTrimReview {
    fn drop(&mut self) { self.cancel.store(true,Ordering::Release); }
}
enum TrimReview {
    Pending(PendingTrimReview),
    Ready { key:TrimReviewKey, start:egui::TextureHandle, end:egui::TextureHandle, pts_us:[i64;2] },
    Failed { key:TrimReviewKey, message:&'static str },
}
impl TrimReview {
    fn key(&self)->&TrimReviewKey {
        match self { Self::Pending(p)=>&p.key, Self::Ready{key,..}|Self::Failed{key,..}=>key }
    }
}
fn exact_review_ready(review:Option<&TrimReview>, key:&TrimReviewKey)->bool {
    matches!(review,Some(TrimReview::Ready{key:actual,..}) if actual==key) && key.current()
}

struct TrimCompletion {
    source: PathBuf,
    before: recording::TrimSourceStamp,
    output: PathBuf,
    published: recording::TrimSourceStamp,
}

struct VerifiedTrimCompletion {
    key: TrimReviewKey,
    duration_ms: u64,
    path: PathBuf,
    published: recording::TrimSourceStamp,
    scope: recording::RecordingScope,
    job_id: u64,
    tagged_app: AppId,
}

// The publication index records the measured duration of the output video,
// not the requested rail position or the container's possible audio tail.
fn trim_output_duration_matches(key: &TrimReviewKey, measured_ms: u64) -> bool {
    key.total <= key.header_ms
        && checked_trim_range_ms(key.range.start_ms, key.range.end_ms, key.total) == Some(key.range)
        && key.range.duration_ms() == measured_ms
}

fn trim_publication_matches(key: &TrimReviewKey, captured: recording::TrimSourceStamp,
    reported: recording::TrimSourceStamp, measured_ms: u64) -> bool {
    captured == reported && trim_output_duration_matches(key, measured_ms)
}

impl VerifiedTrimCompletion {
    fn matches_selection(&self, key: &TrimReviewKey) -> bool {
        &self.key == key && trim_output_duration_matches(key, self.duration_ms)
    }
}

impl TrimCompletion {
    fn verified_path(&self) -> Result<PathBuf, &'static str> {
        if self.output.parent() != self.source.parent()
            || recording::TrimSourceStamp::read(&self.output)? != self.published
        {
            return Err(t!("Could not publish clip without overwriting media"));
        }
        let path=self.before.checked_output(&self.source,&self.output)?;
        let mut file=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
            .open(&path).map_err(|_|t!("This video can't be played"))?;
        if !local::media_manager::clip_has_media_payload(&mut file)
            || local::media_manager::clip_trim_limit_ms(&mut file).is_none_or(|ms|ms==0)
            || recording::TrimSourceStamp::read(&path)?!=self.published
        {return Err(t!("This video can't be played"));}
        // The checked exporter has already decoded a true video frame from
        // this exact published file; the stamp keeps that receipt attached.
        self.before.checked_output(&self.source,&path)
    }
}


/// One admitted export belongs to the App root, not the transient Media page.
#[derive(Default)]
pub(crate) struct RecordingTrimJobs {
    pending: Option<PendingRecordingTrim>,
    unconfirmed: Vec<UnconfirmedTrim>,
}

#[derive(Clone)]
struct TrimVisit {
    owner: u64,
    login_epoch: u64,
    uid: libc::uid_t,
    steam_root: PathBuf,
    view_game: AppId,
    page_epoch: u64,
}

impl TrimVisit {
    fn same_login(&self, owner: Option<u64>, login_epoch: u64, root: &Path) -> bool {
        owner == Some(self.owner) && login_epoch == self.login_epoch
            && self.steam_root.as_path() == root && self.uid == recording_trim_uid()
    }

    fn shows_source(&self, page: &Page, epoch: u64, visible_source: Option<&Path>, key: &TrimReviewKey) -> bool {
        matches!(page, Page::Media(game) if *game == self.view_game)
            && epoch == self.page_epoch && visible_source == Some(key.source.as_path()) && key.current()
    }
}

#[derive(Default)]
struct TrimPublicationTrace {
    scope: std::sync::OnceLock<recording::RecordingScope>,
    output: std::sync::OnceLock<PathBuf>,
}

#[derive(Clone)]
struct TrimJob {
    key: TrimReviewKey,
    root: PathBuf,
    job_id: u64,
    trace: Arc<TrimPublicationTrace>,
}

#[derive(Clone)]
struct UnconfirmedTrim {
    origin: TrimVisit,
    job: TrimJob,
}

impl UnconfirmedTrim {
    fn matches_reentry(&self, visit: &TrimVisit, visible: &TrimReviewKey, root: &Path) -> bool {
        let old = &self.origin;
        // This is a fresh visit, not a continuation of the original modal.
        // It must nevertheless have the same owner, login and game authority.
        old.same_login(Some(visit.owner), visit.login_epoch, &visit.steam_root)
            && old.uid == visit.uid && old.view_game == visit.view_game
            && self.job.root == root && self.job.key.same_source_timeline(visible)
            && self.job.trace.scope.get().is_some_and(|scope|
                scope.account == visit.owner && (visit.view_game == 0 || scope.app_id == visit.view_game))
    }
}

enum TrimTerminal {
    Saved(VerifiedTrimCompletion),
    Failed(&'static str), // the source is still authorized; no publication attempted
    Unavailable(&'static str), // do not recover a revoked source
    Unconfirmed,
    WorkerClosed,
}

// Always close the receiver before waking the UI, including on worker panic
// or cancellation before it ever starts. No frame polling loop is required.
struct TrimWorkerReply {
    tx: Option<oneshot::Sender<TrimTerminal>>,
    wake: egui::Context,
}

impl TrimWorkerReply {
    fn is_closed(&self) -> bool {
        self.tx.as_ref().is_none_or(|tx| tx.is_closed())
    }

    fn send(&mut self, result: TrimTerminal) {
        if let Some(tx) = self.tx.take() { let _ = tx.send(result); }
    }
}

impl Drop for TrimWorkerReply {
    fn drop(&mut self) {
        drop(self.tx.take());
        self.wake.request_repaint_of(egui::ViewportId::ROOT);
    }
}

struct PendingRecordingTrim {
    origin: TrimVisit,
    draft: TrimModalState,
    job: TrimJob,
    permit: Option<recording::PublicationPermit>,
    cancelled: Arc<AtomicBool>,
    login_lost: bool,
    reconciling: bool,
    rx: oneshot::Receiver<TrimTerminal>,
    wake: egui::Context,
}

fn recording_trim_uid() -> libc::uid_t {
    // SAFETY: geteuid has no arguments.
    unsafe { libc::geteuid() }
}

impl RecordingTrimJobs {
    pub(crate) fn is_pending(&self) -> bool { self.pending.is_some() }

    pub(crate) fn invalidate(&mut self) {
        if let Some(job) = &self.pending {
            job.cancelled.store(true, Ordering::Release);
            if let Some(permit) = &job.permit { permit.revoke_trim_if_idle(); }
        }
    }

    fn unconfirmed_for(&self, owner: u64, key: &TrimReviewKey) -> Option<&UnconfirmedTrim> {
        self.unconfirmed.iter().find(|entry| entry.origin.owner == owner
            && entry.job.key.source == key.source && entry.job.key.stamp == key.stamp
            && entry.job.key.range == key.range)
    }

    fn recheckable<'a>(&'a self, visit: &'a TrimVisit, visible: &'a TrimReviewKey, root: &'a Path)
        -> impl Iterator<Item = &'a UnconfirmedTrim> + 'a
    {
        self.unconfirmed.iter().filter(move |entry| entry.matches_reentry(visit, visible, root))
    }

    fn retain_unconfirmed(&mut self, pending: &PendingRecordingTrim) {
        // The worker records scope before it can enter the publisher. A missing
        // scope cannot represent a publication; an absent receipt alone can.
        if pending.job.trace.scope.get().is_some()
            && self.unconfirmed_for(pending.origin.owner, &pending.job.key).is_none()
        {
            self.unconfirmed.push(UnconfirmedTrim { origin: pending.origin.clone(), job: pending.job.clone() });
        }
    }

    fn forget_unconfirmed(&mut self, owner: u64, job_id: u64) {
        self.unconfirmed.retain(|entry| entry.origin.owner != owner || entry.job.job_id != job_id);
    }

    fn accept_publication(&mut self, pending: &PendingRecordingTrim, done: &VerifiedTrimCompletion) -> bool {
        let view = &pending.origin;
        if !done.matches_selection(&pending.job.key) || done.job_id != pending.job.job_id
            || done.scope.account != view.owner || pending.job.trace.scope.get() != Some(&done.scope)
            || done.scope.app_id != done.tagged_app || (view.view_game != 0 && done.tagged_app != view.view_game)
        { return false; }
        self.forget_unconfirmed(view.owner, done.job_id);
        true
    }

    fn take_terminal(&mut self, owner: Option<u64>, login_epoch: u64, steam_root: &Path)
        -> Option<(PendingRecordingTrim, TrimTerminal)>
    {
        if !self.pending.as_ref()?.origin.same_login(owner, login_epoch, steam_root) {
            // An observed identity boundary is final, even if the old numeric
            // owner reappears before a buffered terminal is drained.
            self.pending.as_mut()?.login_lost = true;
            self.invalidate();
        }
        let result = match self.pending.as_mut()?.rx.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => TrimTerminal::WorkerClosed,
            Ok(result) => result,
        };
        let pending = self.pending.take()?;
        // Worker cancellation cannot undo a verified publication already in
        // the channel. Only the original live login may consume that receipt.
        if pending.cancelled.load(Ordering::Acquire)
            && (pending.login_lost || !matches!(&result, TrimTerminal::Saved(_)))
        {
            match &result {
                TrimTerminal::WorkerClosed | TrimTerminal::Unconfirmed => self.retain_unconfirmed(&pending),
                TrimTerminal::Saved(done) => {
                    // Retire only the old job's reservation; never deliver it to the new login.
                    self.accept_publication(&pending, done);
                }
                _ => {}
            }
            return None;
        }
        Some((pending, result))
    }
}

fn local_trim_account(state: &client::State, unavailable: bool) -> Option<u64> {
    (!unavailable && state.phase == client::state::Phase::LoggedIn
        && state.steam_id != 0 && state.launch_epoch != 0).then_some(state.steam_id)
}

fn trim_account(app: &SteamApp) -> Option<u64> {
    local_trim_account(&app.state, app.demo || app.exiting || app.login.cancelling || app.login.signing_in.is_some())
}

fn trim_visit(app: &SteamApp, view_game: AppId, page_epoch: u64) -> Option<TrimVisit> {
    Some(TrimVisit { owner: trim_account(app)?, login_epoch: app.state.launch_epoch, uid: recording_trim_uid(),
        steam_root: app.local.steam_root.clone(), view_game, page_epoch })
}

fn verify_trim_output(job: &TrimJob, scope: &recording::RecordingScope, output: PathBuf,
    view_game: AppId, cancelled: &AtomicBool) -> Result<VerifiedTrimCompletion, &'static str>
{
    // Capture the stamp before the owned receipt verifies the actual bytes. A
    // different stamp at any following step invalidates that same receipt.
    let published = recording::TrimSourceStamp::read(&output)?;
    let receipt = recording::checked_trim_publication(&job.root, scope, job.job_id, &output, cancelled)
        .ok_or("Recording publication receipt changed")?;
    if !trim_publication_matches(&job.key, published, receipt.publication_stamp(), receipt.duration_ms) {
        return Err("Recording publication receipt changed");
    }
    let done = TrimCompletion { source: job.key.source.clone(), before: job.key.stamp, output, published };
    let path = done.verified_path()?;
    let tagged_app = path.file_name().and_then(|name|
        local::media_manager::recording_in_scope(name, Some(view_game)))
        .ok_or(t!("Could not publish clip without overwriting media"))?.0.unwrap_or(0);
    if tagged_app != scope.app_id || cancelled.load(Ordering::Acquire) {
        return Err("Recording publication scope changed");
    }
    Ok(VerifiedTrimCompletion { key: job.key.clone(), duration_ms: receipt.duration_ms, path,
        published: done.published, scope: scope.clone(), job_id: job.job_id, tagged_app })
}

fn source_trim_receipt(job: &TrimJob, owner: u64, view_game: AppId, cancelled: &AtomicBool,
    permit: &recording::PublicationPermit) -> Option<recording::RecordingAssetReceipt>
{
    let asset = recording::trim_source_receipt(&job.root, owner, &job.key.source, job.key.stamp, cancelled, permit)?;
    (asset.scope.account == owner && (view_game == 0 || asset.scope.app_id == view_game)
        && job.key.range.end_ms<=asset.duration_ms).then_some(asset)
}

fn trim_output_admission<Q>(
    root: Option<PathBuf>, quota: impl FnOnce(&Path) -> Result<Q, &'static str>,
) -> Result<(PathBuf, Q), &'static str> {
    let root = root.ok_or_else(|| t!("Local recording directory is unavailable"))?;
    let admitted = quota(&root).map_err(|message| match message {
        "Recording is busy" => t!("Recording is busy"),
        "Recording directory changed" => t!("Recording directory changed"),
        other => other,
    })?;
    Ok((root, admitted))
}

fn start_recording_trim(app: &mut SteamApp, ctx: &egui::Context, view_game: AppId, page_epoch: u64,
    draft: TrimModalState, key: TrimReviewKey) -> Result<u64, &'static str>
{
    let source_changed = t!("Clip source changed before export");
    let origin = trim_visit(app, view_game, page_epoch).ok_or(source_changed)?;
    if app.recording_trim.is_pending() { return Err(t!("Recording is busy")); }
    if !draft.reviewed || draft.review_key().as_ref() != Some(&key) || !key.current()
        || key.source.file_name().and_then(|name|
            local::media_manager::recording_in_scope(name, Some(view_game))).is_none()
    {
        return Err(source_changed);
    }
    if app.recording_trim.unconfirmed_for(origin.owner, &key).is_some() {
        return Err(t!("Clip save not confirmed"));
    }
    let (root, admitted_quota) = trim_output_admission(
        recording::default_recordings_dir(), RecordingManager::try_trim_quota,
    )?;
    let owner = origin.owner;
    let uid = origin.uid;
    let (tx, rx) = oneshot::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let permit = recording::new_trim_publication_permit();
    let job_id = recording::new_trim_job();
    let job = TrimJob { key, root, job_id, trace: Arc::default() };
    app.recording_trim.pending = Some(PendingRecordingTrim {
        origin, draft, job: job.clone(), permit: Some(permit.clone()),
        cancelled: Arc::clone(&cancelled), login_lost: false, reconciling: false, rx, wake: ctx.clone(),
    });
    let mut reply = TrimWorkerReply { tx: Some(tx), wake: ctx.clone() };
    app._rt.spawn_blocking(move || {
        const SOURCE: &str = "Recording source authorization changed";
        let current = || !reply.is_closed() && !cancelled.load(Ordering::Acquire) && recording_trim_uid() == uid;
        let result = (|| {
            if !current() { return TrimTerminal::Unavailable(SOURCE); }
            let quota=match RecordingManager::resolve_trim_quota(&job.root,admitted_quota) {
                Ok(quota)=>quota,
                Err(reason)=>return TrimTerminal::Failed(reason),
            };
            let Some(asset) = source_trim_receipt(&job, owner, view_game, &cancelled, &permit) else {
                return TrimTerminal::Unavailable(SOURCE);
            };
            if !current() || job.trace.scope.set(asset.scope.clone()).is_err() {
                return TrimTerminal::Unavailable(SOURCE);
            }
            match RecordingManager::trim_clip_owned(&job.key.source, job.key.stamp, job.key.range,
                &asset, job.job_id, &permit, &cancelled, &quota, &job.trace.output)
            {
                Ok(path) => {
                    let _ = job.trace.output.set(path.clone());
                    match verify_trim_output(&job, &asset.scope, path, view_game, &cancelled) {
                        Ok(done) => TrimTerminal::Saved(done),
                        Err(_) => TrimTerminal::Unconfirmed,
                    }
                }
                Err(message) if current() && (permit.valid()
                    || (message=="Recording storage limit reached" && job.trace.output.get().is_none())) => {
                    // Still valid means the one-shot publication gate was not
                    // consumed. Recheck source authorization before re-opening.
                    if source_trim_receipt(&job, owner, view_game, &cancelled, &permit).as_ref() == Some(&asset) {
                        TrimTerminal::Failed(message)
                    } else {
                        TrimTerminal::Unavailable(SOURCE)
                    }
                }
                Err(_) => TrimTerminal::Unconfirmed,
            }
        })();
        if current() { reply.send(result); }
    });
    ctx.request_repaint_of(egui::ViewportId::ROOT);
    Ok(job_id)
}

fn reconcile_recording_trim(app: &mut SteamApp, mut pending: PendingRecordingTrim, worker_closed: bool)
{
    let (tx, rx) = oneshot::channel();
    pending.rx = rx;
    pending.reconciling = true;
    let uid = pending.origin.uid;
    let owner = pending.origin.owner;
    let view_game = pending.origin.view_game;
    let permit = pending.permit.take();
    let cancelled = Arc::clone(&pending.cancelled);
    let job = pending.job.clone();
    let mut reply = TrimWorkerReply { tx: Some(tx), wake: pending.wake.clone() };
    reply.wake.request_repaint_of(egui::ViewportId::ROOT);
    app.recording_trim.pending = Some(pending);
    app._rt.spawn_blocking(move || {
        let current = || !reply.is_closed() && !cancelled.load(Ordering::Acquire) && recording_trim_uid() == uid;
        let result = (|| {
            if !current() { return TrimTerminal::Unconfirmed; }
            let scope = job.trace.scope.get();
            if worker_closed && (scope.is_none() || permit.as_ref().is_some_and(|p| p.valid())) {
                // Closed before entering, or without consuming, the gate. Only
                // the still-authorized source can recover an editable draft.
                let original = permit.as_ref().and_then(|p| source_trim_receipt(&job, owner, view_game, &cancelled, p));
                if original.as_ref().is_some_and(|a| scope.is_none_or(|s| &a.scope == s)) {
                    return TrimTerminal::Failed(t!("Clip export worker stopped unexpectedly"));
                }
                return TrimTerminal::Unavailable("Recording source authorization changed");
            }
            let Some(scope) = scope.filter(|scope| scope.account == owner) else { return TrimTerminal::Unconfirmed; };
            // A manual recheck entered from a new visit has no old export permit.
            // This short-lived guard is used only to read source authority, never
            // to execute a new export or replace the original publication job.
            let recheck_read = (permit.is_none() && !worker_closed)
                .then(recording::new_trim_publication_permit);
            let source_authorized = || recheck_read.as_ref().is_none_or(|guard|
                source_trim_receipt(&job, owner, view_game, &cancelled, guard)
                    .is_some_and(|asset| &asset.scope == scope));
            if !source_authorized() {
                return TrimTerminal::Unavailable("Recording source authorization changed");
            }
            // No inferred filename, latest file, or new export. If the channel
            // died before returning a path, select this exact job's owned index
            // entry, then verify its scope, path, stamp and bytes again.
            let output = job.trace.output.get().cloned().or_else(|| {
                recording::owned_recording_assets(&job.root, owner).into_values()
                    .find(|asset| asset.job_id == job.job_id && &asset.scope == scope).map(|asset| asset.path)
            });
            if let Some(path) = output.filter(|_| current())
                && let Ok(done) = verify_trim_output(&job, scope, path, view_game, &cancelled)
            {
                if !source_authorized() {
                    return TrimTerminal::Unavailable("Recording source authorization changed");
                }
                if current() { return TrimTerminal::Saved(done); }
            }
            TrimTerminal::Unconfirmed
        })();
        if current() { reply.send(result); }
    });
}

fn take_trim_recheck_draft(mut draft: TrimModalState, job: &TrimJob) -> Option<TrimModalState> {
    let visible = draft.review_key()?;
    if !visible.same_source_timeline(&job.key) || !job.key.current() { return None; }
    draft.range = job.key.range;
    draft.cursor_ms = job.key.range.start_ms;
    draft.record_presentation(0, false);
    draft.reset_input();
    draft.selected_recheck = None;
    Some(draft)
}

fn recheck_recording_trim(app: &mut SteamApp, ctx: &egui::Context, view_game: AppId, page_epoch: u64,
    page: &Page, visible_source: Option<&Path>, draft: TrimModalState, selected_job_id: u64) -> Option<u64>
{
    let origin = trim_visit(app, view_game, page_epoch)?;
    if app.recording_trim.is_pending() { return None; }
    let visible = draft.review_key()?;
    if !origin.shows_source(page, page_epoch, visible_source, &visible) { return None; }
    let root = recording::default_recordings_dir()?;
    let job = app.recording_trim.recheckable(&origin, &visible, &root)
        .find(|entry| entry.job.job_id == selected_job_id)?.job.clone();
    let draft = take_trim_recheck_draft(draft, &job)?;
    let (_, rx) = oneshot::channel();
    let pending = PendingRecordingTrim { origin, draft, job, permit: None,
        cancelled: Arc::new(AtomicBool::new(false)), login_lost: false, reconciling: true, rx, wake: ctx.clone() };
    reconcile_recording_trim(app, pending, false);
    Some(selected_job_id)
}

fn trim_draft_for_retry(mut draft: TrimModalState, key: &TrimReviewKey) -> Option<TrimModalState> {
    if draft.review_key().as_ref() != Some(key) || !key.current() { return None; }
    draft.record_presentation(0, false);
    draft.reset_input();
    draft.selected_recheck = None;
    Some(draft)
}

pub(crate) fn poll_recording_trim(app: &mut SteamApp, now: f64) {
    // The capture actor's connected owner is not the local edit session.
    let owner = trim_account(app);
    let Some((pending, outcome)) = app.recording_trim.take_terminal(owner, app.state.launch_epoch,
        &app.local.steam_root) else { return; };
    if !pending.reconciling && matches!(outcome, TrimTerminal::Unconfirmed | TrimTerminal::WorkerClosed) {
        reconcile_recording_trim(app, pending, matches!(outcome, TrimTerminal::WorkerClosed));
        return;
    }

    let view = &pending.origin;
    let key = &pending.job.key;
    let owns_focus = app.bigpicture.media.take_trim_focus_job(pending.job.job_id);
    let same_page = owns_focus && !pending.cancelled.load(Ordering::Acquire) && {
        let bp = &app.bigpicture;
        let media = &bp.media;
        let selected = media.album.as_ref().and_then(|album| album.entry_path(album.at));
        bp.active && !media.shared && !media.fullscreen
            && media.trim_terminal_focus_ready(media.same_scope(app, view.view_game))
            && view.shows_source(&bp.page(), bp.page_focus_epoch, selected.as_deref(), key)
    };
    match outcome {
        TrimTerminal::Saved(done) if app.recording_trim.accept_publication(&pending, &done) => {
            app.recording_ui.mark_published(view.owner, done.tagged_app);
            // The separate recording actor deliberately has no owner offline.
            // Dirty only this local gallery; do not transfer focus to the result.
            if !app.state.online() {
                app.bigpicture.media.note_offline_trim(view, done.tagged_app);
            }
            if same_page {
                let media = &mut app.bigpicture.media;
                media.queue_trim_output(done.path, done.published, view.view_game);
            }
            app.toast(now, t!("Clip saved locally"), "");
        }
        TrimTerminal::Failed(message) => {
            // Only a definite, authenticated failure retires the old job.
            // Unknown or unauthorized outcomes stay reserved against a new export.
            app.recording_trim.forget_unconfirmed(view.owner, pending.job.job_id);
            if same_page && let Some(draft) = trim_draft_for_retry(pending.draft, key) {
                let bp = &mut app.bigpicture;
                if bp.media.album.as_ref().is_some_and(|album|draft.return_focus==album.tile_focus_id(album.at)){
                    bp.media.remember_asset_return(view.login_epoch,view.page_epoch);
                }
                bp.media.begin_trim(&mut bp.focus, draft);
                bp.media.trim_review = Some(TrimReview::Failed { key: key.clone(), message });
            } else {
                app.toast(now, message, "");
            }
        }
        TrimTerminal::Unavailable(message) => app.toast(now, message, ""),
        TrimTerminal::Saved(_) | TrimTerminal::Unconfirmed | TrimTerminal::WorkerClosed => {
            app.recording_trim.retain_unconfirmed(&pending);
            app.toast(now, t!("Clip save not confirmed"), "");
        }
    }
}

type PreviewImage = Option<Result<Option<egui::ColorImage>, ShotError>>;
type AlbumReply = std::io::Result<Option<(Album, PreviewImage, bool)>>;
enum Reply {
    Scan(AlbumReply, Option<ViewerIndex>),
    Adjacent(ViewerItem, AdjacentPreview),
}

enum AdjacentPreview {
    Decoded(Result<DecodedEntry, ShotError>),
    // No pixels or authority in this receipt. The UI must still possess the
    // exact prior texture and recheck the live item when consuming it.
    Cached,
}

#[derive(Clone)]
struct ViewerDestination {
    index: usize,
    origin: Option<MediaD01Origin>,
}
struct PendingViewer {
    scope: ViewerScope,
    destination: Option<ViewerDestination>,
}

// Only the one selected item crosses to the existing worker. No Album clone,
// speculative decode or extra worker is needed.
struct ViewerItem {
    index: usize,
    source: EntrySource,
    dir: Arc<File>,
    parent: PathBuf,
    parent_version: FileStamp,
    remote: Option<(Arc<File>, PathBuf, FileStamp)>,
    key: CardThumbKey,
    asset: Option<recording::RecordingAssetReceipt>,
    receipts: Option<(PathBuf, FileStamp)>,
}

impl ViewerIndex {
    fn item(&self, album: &Album, index: usize) -> Option<ViewerItem> {
        let source = *album.sources.get(index)?;
        let (dir, parent) = album.entry_dir_handle(index)?;
        let path = album.entry_path(index)?;
        let stamp = album.thumb_stamps.get(index).copied().flatten()?;
        let (parent_version, remote) = match source {
            EntrySource::Primary => (self.dirs.primary?, None),
            EntrySource::GameShots(i) => (*self.dirs.games.get(i)?.as_ref()?, Some(self.dirs.remote.clone()?)),
            EntrySource::Recordings => (self.dirs.recordings?, None),
        };
        let receipts = self.receipt_dir.clone();
        let asset = if source == EntrySource::Recordings {
            let asset = self.assets.get(&path)?;
            if asset.scope.account != self.scope.owner
                || self.scope.game != 0 && asset.scope.app_id != self.scope.game
            {
                return None;
            }
            receipts.as_ref()?;
            Some(asset.clone())
        } else { None };
        Some(ViewerItem {
            index, source, dir: Arc::clone(dir), parent: parent.to_owned(), parent_version,
            remote, key: CardThumbKey { path, stamp }, asset, receipts,
        })
    }
}

// One previous neighboring, owned screenshot; the decoder's existing
// 1920x1200 preview bound also bounds this extra GPU texture to ~9 MiB.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ViewerCacheKey {
    scope: ViewerScope,
    index: usize,
    source: EntrySource,
    key: CardThumbKey,
    parent_version: FileStamp,
}
struct ViewerCachedTexture {
    key: ViewerCacheKey,
    ctx: egui::Context,
    texture: egui::TextureHandle,
}

impl ViewerCachedTexture {
    fn matches(&self, scope: &ViewerScope, item: &ViewerItem, ctx: &egui::Context) -> bool {
        ctx.viewport_id() == egui::ViewportId::ROOT
            && Arc::ptr_eq(&self.ctx.tex_manager(), &ctx.tex_manager())
            && item.cache_key(scope).as_ref() == Some(&self.key)
    }
}

fn viewer_cache_neighbors(a: usize, b: usize, len: usize) -> bool {
    a != b && a < len && b < len
        && (a.abs_diff(b) == 1 || a.abs_diff(b) == len.saturating_sub(1))
}

impl ViewerItem {
    fn cache_key(&self, scope: &ViewerScope) -> Option<ViewerCacheKey> {
        // Recording publication/payload proofs are not interchangeable with
        // screenshot thumbnails. Do not cache clips or shared media here.
        (!scope.shared && self.asset.is_none() && self.source != EntrySource::Recordings
            && media_kind_for_path(&self.key.path) == Some(MediaKind::Screenshot))
            .then(|| ViewerCacheKey {
                scope: scope.clone(), index: self.index, source: self.source,
                key: self.key.clone(), parent_version: self.parent_version,
            })
    }

    fn adjacent_preview_with(
        &self, cached: bool, current: &impl Fn() -> bool,
        decode: impl FnOnce() -> Option<Result<DecodedEntry, ShotError>>,
    ) -> Option<AdjacentPreview> {
        if cached && self.asset.is_none() && self.source != EntrySource::Recordings
            && media_kind_for_path(&self.key.path) == Some(MediaKind::Screenshot) {
            // Same current directory, exact version (incl. ctime), current
            // request. A failed hit is not permission to decode a replacement.
            (current() && self.current() && current()).then_some(AdjacentPreview::Cached)
        } else {
            decode().map(AdjacentPreview::Decoded)
        }
    }

    fn current(&self) -> bool {
        viewer_held_dir(&self.parent, &self.dir, self.parent_version)
            && self.remote.as_ref().is_none_or(|(dir,path,stamp)| viewer_held_dir(path,dir,*stamp))
            && self.receipts.as_ref().is_none_or(|(path,stamp)| viewer_named_dir(path) == Some(*stamp))
            && current_card_key(&self.parent, &self.dir, &self.key)
    }

    fn matches_album(&self, album: &Album) -> bool {
        album.sources.get(self.index) == Some(&self.source)
            && album.thumb_stamps.get(self.index).copied().flatten() == Some(self.key.stamp)
            && album.entry_path(self.index).as_ref() == Some(&self.key.path)
            && album.entry_dir_handle(self.index).is_some_and(|(dir,parent)|
                Arc::ptr_eq(dir,&self.dir) && parent == self.parent.as_path())
    }

    fn decode(&self, current: &impl Fn() -> bool) -> Option<Result<DecodedEntry, ShotError>> {
        self.decode_with(current, |name| {
            let mut thumb = |path: &Path, stamp| extract_or_load_clip_thumbnail_while(path, stamp, current);
            decode_entry_checked_while(&self.dir, &self.parent, name, Some(self.key.stamp),
                &mut thumb, current)
        })
    }

    fn decode_with(
        &self, current: &impl Fn() -> bool,
        decode: impl FnOnce(&std::ffi::OsStr) -> (Option<FileIdentity>, Result<DecodedEntry, ShotError>),
    ) -> Option<Result<DecodedEntry, ShotError>> {
        if !current() || !self.current() { return None; }
        if let Some(asset) = &self.asset {
            let exact = recording::checked_recording_publication(
                &self.parent, &asset.scope, asset.job_id, &self.key.path, current,
            );
            if exact.as_ref() != Some(asset) || !self.current() { return None; }
        }
        let name = self.key.path.file_name()?;
        let (id, result) = decode(name);
        if !current() || !self.current() { return None; }
        match result {
            Ok((image, stamp, duration)) if stamp == self.key.stamp
                && id == Some(FileIdentity(stamp.0, stamp.1)) => Some(Ok((image, stamp, duration))),
            Err(ShotError::Corrupt) => Some(Err(ShotError::Corrupt)),
            _ => None, // missing, changed, or ambiguous: rebuild by the old permitted route
        }
    }
}

// Unlike ordinary browsing, a pending native replay launch cannot display
// another item when the exact selected publication is gone or revoked.
fn explicit_replay_delivery_admitted(explicit: bool, exact_publication: bool, proof_live: bool) -> bool {
    !explicit || exact_publication && proof_live
}

// Match the full path in the filtered, rebuilt album. Basenames can collide
// between the screenshot and recordings directories. A miss is one-shot too.
fn take_clip_focus_index(
    target: &mut Option<PathBuf>,
    mut paths: impl Iterator<Item = Option<PathBuf>>,
) -> Option<usize> {
    let want = target.take()?;
    paths.position(|path| path.as_deref() == Some(want.as_path()))
}

fn unique_trim_output_index(
    output: &Path,
    rows: impl IntoIterator<Item = (usize, Option<EntrySource>, Option<PathBuf>)>,
) -> Option<usize> {
    let mut hits = rows.into_iter().filter(|(_, _, path)| path.as_deref() == Some(output));
    let (index, source, _) = hits.next()?;
    (source == Some(EntrySource::Recordings) && hits.next().is_none()).then_some(index)
}

// Grid and list previews belong to a verified file, not its current position or basename.
// Keep six four-column rows (24 tiles) hot, never decode an album en masse.
const CARD_THUMB_CAPACITY: usize = 6 * steam_skin_views::MEDIA_GRID_COLUMNS;
const CARD_THUMB_WORKERS: usize = 2;
// A replaced Gallery drops its receivers but cannot cancel running decoders.
static CARD_THUMB_SLOTS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(CARD_THUMB_WORKERS);
static ALBUM_PREVIEW_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn spawn_card_decode(
    rt: &tokio::runtime::Runtime,
    ctx: &egui::Context,
    tx: oneshot::Sender<CardThumbResult>,
    decode: impl FnOnce() -> CardThumbResult + Send + 'static,
) -> bool {
    let Ok(slot) = CARD_THUMB_SLOTS.try_acquire() else {
        ctx.request_repaint_after(Duration::from_millis(50));
        return false;
    };
    let ctx = ctx.clone();
    rt.spawn_blocking(move || {
        if !tx.is_closed() {
            let _ = tx.send(decode());
        }
        drop(slot);
        ctx.request_repaint();
    });
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CardThumbKey {
    path: PathBuf,
    stamp: FileStamp,
}

// Capture only the selected clip and the last visible shelf, not the whole
// album. A single worker renews metadata on the authorized directory.
const CLIP_VERSION_PERIOD: Duration = Duration::from_millis(650);
const CLIP_VERSION_TTL: Duration = Duration::from_millis(1300);
const CLIP_VERSION_CAPACITY: usize = 2 * CARD_THUMB_CAPACITY + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipVersion { Pending, Current, Revoked }

type ClipVersionBatch = Vec<(CardThumbKey, Option<Instant>)>;

#[derive(Default)]
struct ClipVersions {
    visible: Vec<CardThumbKey>,
    checked: ClipVersionBatch,
    pending: Option<oneshot::Receiver<ClipVersionBatch>>,
    next: Option<Instant>,
}

impl ClipVersions {
    fn status(&self, key: &CardThumbKey, now: Instant) -> ClipVersion {
        match self.checked.iter().find(|(seen, _)| seen == key) {
            Some((_, None)) => ClipVersion::Revoked,
            Some((_, Some(at))) if now.saturating_duration_since(*at) < CLIP_VERSION_TTL =>
                ClipVersion::Current,
            _ => ClipVersion::Pending,
        }
    }

    fn note_visible(&mut self, key: &CardThumbKey) {
        if self.visible.len() < CLIP_VERSION_CAPACITY - 1 && !self.visible.contains(key) {
            self.visible.push(key.clone());
        }
    }

    fn accept(&mut self, batch: ClipVersionBatch, wanted: &[CardThumbKey]) -> Vec<CardThumbKey> {
        self.checked.retain(|(key, _)| wanted.contains(key));
        let mut revoked = Vec::new();
        for (key, at) in batch {
            if !wanted.contains(&key) { continue; }
            let known = self.checked.iter().position(|(previous, _)| previous == &key);
            if known.is_some_and(|i| self.checked[i].1.is_none()) {
                continue; // this snapshot's revoked ticket is never rearmed by a late result
            }
            if let Some(i) = known { self.checked.swap_remove(i); }
            if at.is_none() { revoked.push(key.clone()); }
            self.checked.push((key, at));
        }
        revoked
    }

    fn advance(
        &mut self, selected: Option<CardThumbKey>, now: Instant, ctx: &egui::Context,
        start: impl FnOnce(Vec<CardThumbKey>, oneshot::Sender<ClipVersionBatch>),
    ) -> Vec<CardThumbKey> {
        let mut wanted = std::mem::take(&mut self.visible);
        if let Some(key) = selected.filter(|key| !wanted.contains(key)) { wanted.push(key); }
        let batch = match self.pending.as_mut().map(|rx| rx.try_recv()) {
            Some(Ok(batch)) => { self.pending = None; batch }
            Some(Err(oneshot::error::TryRecvError::Closed)) => { self.pending = None; Vec::new() }
            _ => Vec::new(),
        };
        let revoked = self.accept(batch, &wanted);
        wanted.retain(|key| self.status(key, now) != ClipVersion::Revoked);
        if !wanted.is_empty() {
            let has_pending = wanted.iter().any(|key| self.status(key, now) == ClipVersion::Pending);
            if self.pending.is_none() && (has_pending || self.next.is_none_or(|next| now >= next)) {
                let (send, recv) = oneshot::channel();
                self.pending = Some(recv);
                self.next = Some(now + CLIP_VERSION_PERIOD);
                start(wanted, send);
            }
            // Hidden/blocked workers cannot keep displaying expired evidence.
            ctx.request_repaint_after(CLIP_VERSION_PERIOD);
        }
        revoked
    }
}

fn current_card_key(root: &Path, dir: &File, key: &CardThumbKey) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(name) = key.path.file_name() else { return false; };
    if key.path.parent() != Some(root) { return false; }
    let Ok(held) = dir.metadata() else { return false; };
    let Ok(live) = std::fs::symlink_metadata(root) else { return false; };
    if !live.is_dir() || (held.dev(), held.ino()) != (live.dev(), live.ino()) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(fd(dir).join(name)) else { return false; };
    entry_stamp(name, &meta) == Some(key.stamp)
        && (!is_clip_file(Path::new(name))
            || resolve_validated_clip_path(root, name, &meta).as_deref() == Some(key.path.as_path()))
}

fn current_clip_key(root: &Path, dir: &File, key: &CardThumbKey) -> bool {
    is_clip_file(&key.path) && current_card_key(root, dir, key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardThumbError { Unreadable, Corrupt, NoPreview }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardThumb {
    Pending,
    Failed(CardThumbError),
    Ready(egui::TextureId, [usize; 2]),
}

impl CardThumb {
    fn texture(self) -> Option<(egui::TextureId, [usize; 2])> {
        match self { Self::Ready(id, size) => Some((id, size)), _ => None }
    }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::Pending => Some(t!("Loading…")),
            Self::Failed(CardThumbError::Unreadable) => Some(t!("Unavailable")),
            Self::Failed(CardThumbError::Corrupt) => Some(t!("damaged")),
            Self::Failed(CardThumbError::NoPreview) => Some(t!("Preview unavailable")),
            Self::Ready(..) => None,
        }
    }
}

type CardThumbResult = Result<egui::ColorImage, CardThumbError>;

const CARD_THUMB_MAX_SIZE: (u32, u32) = (512, 288);

/// A Steam thumbnail is only a hint for the already verified same-directory original.
/// Use anchored, no-follow opens for both components. Any missing, stale or invalid
/// sidecar falls through to a decode of the original already held by the worker.
fn try_steam_shot_thumbnail(
    dir: &File,
    name: &std::ffi::OsStr,
    original: &std::fs::Metadata,
) -> Option<egui::ColorImage> {
    let thumbs = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(fd(dir).join("thumbnails")).ok()?;
    let path = fd(&thumbs).join(name);
    let thumb = OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path).ok()?;
    let meta = thumb.metadata().ok()?;
    let expected = stamp(&meta)?;
    if identity(&meta) == identity(original) || meta.modified().ok()? < original.modified().ok()?
        || expected.5 < FileStamp::read(original)?.5
    {
        return None;
    }
    // The bounded, format-sniffing decoder normalizes JPEG CMYK/RGB/grayscale and
    // alpha-bearing images to the same RGBA input expected by egui.
    let image = Screenshots::decode_file(thumb, Some(CARD_THUMB_MAX_SIZE)).ok()?;
    (std::fs::symlink_metadata(path).ok().and_then(|m| stamp(&m)) == Some(expected)).then_some(image)
}

fn decode_card_thumb(dir: &File, key: &CardThumbKey) -> CardThumbResult {
    use CardThumbError::{Corrupt, NoPreview, Unreadable};
    let name = key.path.file_name().ok_or(Unreadable)?;
    let root = key.path.parent().ok_or(Unreadable)?;
    if !current_card_key(root, dir, key) { return Err(Unreadable); }
    let anchored = fd(dir).join(name);
    let mut file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&anchored).map_err(|_| Unreadable)?;
    let meta = file.metadata().map_err(|_| Unreadable)?;
    if entry_stamp(name, &meta) != Some(key.stamp) { return Err(Unreadable); }
    let image = if is_clip_file(Path::new(name)) {
        let parent = key.path.parent().ok_or(Unreadable)?;
        let src = resolve_validated_clip_path(parent, name, &meta).ok_or(Unreadable)?;
        if !local::media_manager::clip_has_media_payload(&mut file) { return Err(Corrupt); }
        let image = extract_or_load_clip_thumbnail(&src, key.stamp).ok_or(NoPreview)?;
        if resolve_validated_clip_path(parent, name, &meta).is_none() { return Err(Unreadable); }
        image
    } else {
        match try_steam_shot_thumbnail(dir, name, &meta) {
            Some(image) => image,
            None => Screenshots::decode_file(file, Some(CARD_THUMB_MAX_SIZE)).map_err(|_| Corrupt)?,
        }
    };
    // Never return another item's pixels on disappearance or replacement during decode.
    if !current_card_key(root, dir, key) {
        return Err(Unreadable);
    }
    Ok(image)
}

struct PendingCardThumb {
    // A superseded request keeps its worker slot until the sender finishes.
    key: Option<CardThumbKey>,
    receiver: oneshot::Receiver<CardThumbResult>,
}

#[derive(Default)]
struct CardThumbCache {
    visit: Option<u64>,
    window_capacity: usize,
    ready: std::collections::VecDeque<(CardThumbKey, Result<egui::TextureHandle, CardThumbError>)>,
    pending: Vec<PendingCardThumb>,
}

impl CardThumbCache {
    fn revoke(&mut self, key: &CardThumbKey) {
        self.ready.retain(|(cached, _)| cached != key);
        for job in &mut self.pending {
            if job.key.as_ref() == Some(key) { job.key = None; }
        }
    }

    fn after_scan(&mut self) {
        // A new album snapshot can reuse an already admitted same-stamp
        // texture; no in-flight success or failure may cross this edge.
        self.ready.retain(|(_, image)| image.is_ok());
        for pending in &mut self.pending { pending.key = None; }
    }

    fn begin_window(&mut self, visit: u64, wanted: &[&CardThumbKey]) {
        if self.visit.replace(visit) != Some(visit) {
            self.ready.clear();
            for pending in &mut self.pending { pending.key = None; }
        }
        self.window_capacity = wanted.len().clamp(CARD_THUMB_CAPACITY, CARD_THUMB_CAPACITY * 2);
        while self.ready.len() > self.window_capacity { self.ready.pop_front(); }
        for pending in &mut self.pending {
            if pending.key.as_ref().is_some_and(|key| !wanted.contains(&key)) {
                pending.key = None;
            }
        }
    }

    fn poll_checked(&mut self, ctx: &egui::Context, current: impl Fn(&CardThumbKey) -> bool) -> bool {
        let mut source_changed = false;
        for i in (0..self.pending.len()).rev() {
            let result = match self.pending[i].receiver.try_recv() {
                Ok(value) => value,
                Err(oneshot::error::TryRecvError::Empty) => continue,
                Err(oneshot::error::TryRecvError::Closed) => Err(CardThumbError::Unreadable),
            };
            let pending = self.pending.swap_remove(i);
            let Some(key) = pending.key else { continue; };
            // At most CARD_THUMB_WORKERS receipt checks, never an album-wide
            // probe on paint. A stale image (or error) cannot earn a texture.
            let result = if current(&key) { result } else {
                source_changed = true;
                Err(CardThumbError::Unreadable)
            };
            let result = result.and_then(|im| {
                if im.size.contains(&0) {
                    return Err(CardThumbError::Corrupt);
                }
                Ok(ctx.load_texture("local-media-thumb", im, egui::TextureOptions::LINEAR))
            });
            if self.ready.len() >= self.window_capacity.max(CARD_THUMB_CAPACITY) { self.ready.pop_front(); }
            self.ready.push_back((key, result));
        }
        source_changed
    }

    #[cfg(test)]
    fn poll(&mut self, ctx: &egui::Context) {
        self.poll_checked(ctx, |_| true);
    }

    #[cfg(test)]
    fn get_or_request(&mut self, key: &CardThumbKey, start: impl FnOnce(oneshot::Sender<CardThumbResult>)) -> CardThumb {
        self.get_or_try_request(key, |tx| { start(tx); true })
    }

    fn get_or_try_request(&mut self, key: &CardThumbKey, start: impl FnOnce(oneshot::Sender<CardThumbResult>) -> bool) -> CardThumb {
        if let Some(i) = self.ready.iter().position(|(k, _)| k == key) {
            let entry = self.ready.remove(i).expect("known LRU index");
            let out = match &entry.1 {
                Ok(tex) => CardThumb::Ready(tex.id(), tex.size()),
                Err(error) => CardThumb::Failed(*error),
            };
            self.ready.push_back(entry);
            return out;
        }
        self.ready.retain(|(old, _)| old.path != key.path);
        for pending in &mut self.pending {
            if pending.key.as_ref().is_some_and(|old| old.path == key.path && old.stamp != key.stamp) {
                pending.key = None;
            }
        }
        if self.pending.len() < CARD_THUMB_WORKERS && !self.pending.iter().any(|job| job.key.as_ref() == Some(key)) {
            let (tx, receiver) = oneshot::channel();
            if start(tx) { self.pending.push(PendingCardThumb { key: Some(key.clone()), receiver }); }
        }
        CardThumb::Pending
    }
}

fn paint_card_status(p: &egui::Painter, rect: Rect, thumb: Option<CardThumb>, scale: f32) {
    if let Some(label) = thumb.and_then(CardThumb::label) {
        paint::line(p, rect.center(), Align2::CENTER_CENTER, label, w::font(13.0 * scale),
            steam_skin_views::STEAM_TEXT_SECONDARY, (rect.width() - 8.0 * scale).max(1.0));
    }
}

// Held by the gallery, invalidated with the album snapshot. It contains inert presentation
// only: decode handles, write authorization, playback and trim identity are never cached here.
struct MediaPagePaint {
    id: AppId,
    name: String,
    window: PageWindow,
    tab: MediaTab,
    lang: i18n::Lang,
    valid_album: bool,
    shared: bool,
    rows: Vec<SteamMediaRow>,
    filter: MediaFilterState,
}
impl MediaPagePaint {
    fn matches(&self, id: AppId, name: &str, win: PageWindow, tab: MediaTab, lang: i18n::Lang,
        valid: bool, shared: bool, open: bool, count: usize) -> bool {
        self.id == id && self.name == name && self.window == win && self.tab == tab && self.lang == lang
            && self.valid_album == valid && self.shared == shared && self.filter.dropdown_open == open
            && self.filter.total_matching == count
    }
}
#[derive(PartialEq, Eq)]
struct CloudProjectionKey {
    scope: MediaD01Scope,
    query: String,
    tab: MediaTab,
    sort: SortOrder,
}

// Hub's eviction recency is not a revision. Compare the exact record inputs
// against the currently admitted pages, without cloning them on a cache hit.
struct CloudEntryWitness {
    creator: u64,
    app_id: AppId,
    file_id: u64,
    created: u64,
    updated: u64,
    size: u64,
    mature: bool,
    spoiler: bool,
    title: String,
    preview: Option<String>,
    image: Option<String>,
}

impl CloudEntryWitness {
    fn capture(item: &client::hub::FileEntry) -> Self {
        Self {
            creator: item.creator, app_id: item.app_id, file_id: item.id,
            created: item.created, updated: item.updated, size: item.size,
            mature: item.mature, spoiler: item.spoiler, title: item.title.clone(),
            preview: item.preview.clone(), image: item.image.clone(),
        }
    }

    fn matches(&self, item: &client::hub::FileEntry) -> bool {
        self.creator == item.creator && self.app_id == item.app_id && self.file_id == item.id
            && self.created == item.created && self.updated == item.updated && self.size == item.size
            && self.mature == item.mature && self.spoiler == item.spoiler
            && self.title == item.title && self.preview == item.preview && self.image == item.image
    }
}

struct CloudPageWitness {
    total: u64,
    items: Vec<CloudEntryWitness>,
}

impl CloudPageWitness {
    fn capture(page: &client::hub::FilePage) -> Self {
        Self { total: page.total, items: page.items.iter().map(CloudEntryWitness::capture).collect() }
    }

    fn matches(&self, page: &client::hub::FilePage) -> bool {
        self.total == page.total && self.items.len() == page.items.len()
            && self.items.iter().zip(&page.items).all(|(prior, live)| prior.matches(live))
    }
}

#[derive(Clone, Copy)]
enum SteamShelfIndex { Local(usize), Cloud(usize) }

impl SteamShelfIndex {
    fn row<'a>(self, local: &'a [SteamMediaRow], cloud: &'a [SteamMediaRow]) -> &'a SteamMediaRow {
        match self {
            Self::Local(pos) => &local[pos],
            Self::Cloud(pos) => &cloud[pos],
        }
    }
}

struct CloudShelfRows {
    cloud: Vec<SteamMediaRow>,
    order: Vec<SteamShelfIndex>,
}

impl CloudShelfRows {
    fn rows<'a>(&'a self, local: &'a [SteamMediaRow]) -> impl Iterator<Item = &'a SteamMediaRow> {
        self.order.iter().map(move |position| position.row(local, &self.cloud))
    }
}

struct CloudProjectionSnapshot {
    key: CloudProjectionKey,
    // An immutable local paint publication; receiving/clearing an Album
    // retires page_paint. Weak holds the publication identity without keeping
    // private local paths, thumbnails, or directory authority alive.
    local: std::sync::Weak<MediaPagePaint>,
    pages: Vec<CloudPageWitness>,
    game_names: std::collections::HashMap<AppId, Option<String>>,
    shelf: Option<Arc<CloudShelfRows>>,
}

#[derive(Default)]
struct CloudGalleryProjection {
    snapshot: Option<CloudProjectionSnapshot>,
    #[cfg(test)]
    sort_passes: usize,
}

impl CloudGalleryProjection {
    fn clear(&mut self) { self.snapshot = None; }

    fn project<'n>(&mut self, key: CloudProjectionKey, pages: &[&client::hub::FilePage],
        local: &Arc<MediaPagePaint>, album: Option<&Album>, game_name: impl Fn(AppId) -> Option<&'n str>)
        -> Option<Arc<CloudShelfRows>>
    {
        if !key.scope.online || !matches!(key.tab, MediaTab::All | MediaTab::Screenshots)
            || pages.iter().all(|page| page.items.is_empty()) {
            self.clear();
            return None;
        }
        let local_identity = Arc::downgrade(local);
        if let Some(hit) = &self.snapshot
            && hit.key == key && hit.local.ptr_eq(&local_identity)
            && hit.pages.len() == pages.len()
            && hit.pages.iter().zip(pages).all(|(old, live)| old.matches(live))
            && hit.game_names.iter().all(|(&id, name)| game_name(id) == name.as_deref())
        {
            return hit.shelf.clone();
        }

        let (shots, _) = pair_cloud_shots(&key.query, key.scope.owner, key.scope.game, album,
            pages.iter().flat_map(|page| page.items.iter()));
        let mut game_names = std::collections::HashMap::<AppId, Option<String>>::new();
        let cloud: Vec<_> = shots.into_iter().map(|shot| {
            let modified = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(shot.created))
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let name = game_names.entry(shot.app_id).or_insert_with(|| game_name(shot.app_id).map(str::to_owned));
            let view = MediaItemView { title: shot.title.clone(),
                game_name: name.clone().unwrap_or_else(|| format!("App #{}", shot.app_id)),
                timestamp: String::new(), clip_duration: None, local_only: false };
            SteamMediaRow { app_id: Some(shot.app_id), modified, view,
                cloud: Some(shot), thumb: None, recording_duration: None, index: 0 }
        }).collect();
        let shelf = if cloud.is_empty() {
            // The scanner already orders the local-only shelf.
            None
        } else {
            let mut order: Vec<_> = (0..local.rows.len()).map(SteamShelfIndex::Local)
                .chain((0..cloud.len()).map(SteamShelfIndex::Cloud)).collect();
            order.sort_by(|a, b| compare_steam_rows(a.row(&local.rows, &cloud),
                b.row(&local.rows, &cloud), album, key.sort));
            #[cfg(test)]
            { self.sort_passes += 1; }
            Some(Arc::new(CloudShelfRows { cloud, order }))
        };
        self.snapshot = Some(CloudProjectionSnapshot {
            key, local: local_identity,
            pages: pages.iter().map(|page| CloudPageWitness::capture(page)).collect(),
            game_names, shelf: shelf.clone(),
        });
        shelf
    }
}

fn cached_media_caption(ui: &Ui, slot: &'static str, version: Id, make: impl FnOnce() -> String) -> Arc<str> {
    let id = Id::unique(slot);
    if let Some((_, hit)) = ui.ctx().data(|d| d.get_temp::<(Id, Arc<str>)>(id)).filter(|(k, _)| *k == version) {
        return hit;
    }
    let text: Arc<str> = make().into();
    ui.ctx().data_mut(|d| d.insert_temp(id, (version, text.clone())));
    text
}

#[derive(Default)]
pub(in crate::bigpicture) struct Gallery {
    storage_visit: Option<StorageMediaVisit>,
    scope: Option<(u64, AppId, PathBuf)>,
    scope_login_epoch: u64,
    shared: bool,
    tab: MediaTab,
    sort: SortOrder,
    // Order of the currently installed local scan, not an in-flight request.
    album_sort: SortOrder,
    view_mode: steam_skin_views::MediaViewMode,
    pending: Option<oneshot::Receiver<Reply>>,
    pending_viewer: Option<PendingViewer>,
    viewer_index: Option<ViewerIndex>,
    viewer_previous: Option<ViewerCachedTexture>,
    pending_passive_scan: bool,
    pending_recording_focus: bool,
    pending_trim_focus: bool,
    album: Option<Album>,
    page_paint: Option<Arc<MediaPagePaint>>,
    card_thumbs: CardThumbCache,
    preview_visit: Option<u64>,
    clip_versions: ClipVersions,
    shot_thumb_versions: ClipVersions,
    texture: Option<egui::TextureHandle>,
    shot_error: Option<ShotError>,
    failed: bool,
    refresh: bool,
    page_step: i8,
    select_index: Option<usize>,
    steam_grid_offset: f32,
    steam_grid_window: Option<(steam_skin_views::MediaViewMode, SortOrder, MediaTab)>,
    steam_grid_focus: Option<(Id, usize)>,
    steam_grid_geometry: Option<(Rect, Rect, f32)>,
    steam_shelf_signature: Option<u64>,
    steam_shelf_pointer_fence: bool,
    steam_shelf_anchor: Option<(Id, f32)>,
    steam_shelf_focus_anchor: Option<(Id, f32)>,
    steam_shelf_focus_origin: Option<(Id, MediaD01Origin, usize)>,
    asset_return: Option<MediaAssetReturn>,
    asset_return_pending: bool,
    steam_shelf_return: Option<MediaShelfReturn>,
    // Publication/toast ownership is separate from permission to change focus
    // or retry a draft in this gallery after the user has moved on.
    trim_focus_job: Option<u64>,
    trim_child_return_edge: bool,
    fullscreen: bool,
    fullscreen_view: FullscreenView,
    focus_before_fullscreen: Option<Id>,
    steam_cloud_return: Option<MediaShelfReturn>,
    steam_overlay: Option<SteamMediaOverlay>,
    d01_scope: Option<MediaD01Scope>,
    d01_parent: Option<MediaD01Parent>,
    d01_origin_card: Option<MediaD01Origin>,
    d01_prepare: bool,
    // If this modal owns the outstanding scan, drop it on Back; preserve a
    // genuine refresh request, not the dismissed modal's selection request.
    pending_d01_refresh: Option<bool>,
    d01_scroll: f32,
    d01_static: bool,
    d01_reveal_focus: bool,
    d01_cancel_edge: bool,
    game_picker_catalog: Option<MediaGameCatalog>,
    game_picker_page: usize,
    game_picker_has_paged: bool,
    game_picker_query: String,
    game_picker_keyboard: bool,
    // New review identity for every open, including re-opening the same
    // target or changing from Filter to Options in the same frame.
    d01_instance: u64,
    d01_keys: MediaD01KeyFence,
    manual_discard_review: Option<MediaManualDiscardReview>,
    focus_before_overlay: Option<Id>,
    pending_focus: Option<Id>,
    confirm: Option<ConfirmState>,
    clip_export: Option<clip_export::Modal>,
    clip_receipt: Option<clip_export::ClaimedReturn>,
    crop: Option<crop_review::Modal>,
    trim: Option<TrimModalState>,
    trim_review: Option<TrimReview>,
    trim_scrub: Option<TrimScrubReview>,
    trim_body_offset: f32,
    trim_body_geometry: Option<(Rect, f32, f32)>,
    trim_body_nav: Vec<(Id, usize, usize)>,
    recording_seen: std::collections::HashSet<(u64,u32,u64,u64)>,
    recording_receipts_seeded: bool,
    recording_revision: u64,
    recording_history_revision: Option<u64>,
    recording_arrival: Option<RecordingArrival>,
    explicit_replay: Option<crate::app::ReplayNavigationProof>,
    explicit_replay_native: Option<crate::app::NativeReplayView>,
    replay_destination_failed: bool,
    filter_dropdown_open: bool,
    pending_focus_clip: Option<PathBuf>,
    focus_after_delete: bool,
    pending_trim_stamp: Option<recording::TrimSourceStamp>,
    pending_playback: Option<PendingPlayback>,
    local_player: Option<player::Session>,
    cloud_asked: Option<String>,
    cloud_projection: CloudGalleryProjection,
    cloud_fullscreen: Option<CloudShot>,
    pub(in crate::bigpicture) step: i8,
}

fn shot_focus_id() -> Id {
    Id::unique("bp-local-shot")
}

fn control_id(index: usize) -> Id {
    Id::unique(("media-action", index))
}

#[derive(Clone, Copy)]
struct MediaShelfReturn {
    tile: Option<Id>,
    fraction: Option<f32>,
    visit: Option<u64>,
}

fn steam_shelf_neutral_focus(retry_visible: bool) -> Id {
    if retry_visible { shot_focus_id() } else { super::super::steam_ui::chrome::top_search_id() }
}

fn steam_shelf_position(rows: &[&SteamMediaRow], target: Id) -> Option<usize> {
    let mut positions = rows.iter().enumerate().filter_map(|(i, row)| (row.focus_id() == target).then_some(i));
    let first = positions.next()?;
    positions.next().is_none().then_some(first)
}

fn steam_shelf_fraction(shown: Rect, clip: Rect) -> Option<f32> {
    (clip.is_positive() && clip.is_finite() && shown.intersect(clip).is_positive())
        .then(|| (shown.top() - clip.top()) / clip.height())
}

impl MediaShelfReturn {
    fn live_for(self, visit: u64) -> bool {
        self.visit.is_none_or(|captured| captured == visit)
    }

    fn resolve(self, rows: &[&SteamMediaRow], retry_visible: bool)
        -> (Id, Option<usize>, Option<f32>)
    {
        if let Some(tile) = self.tile
            && let Some(pos) = steam_shelf_position(rows, tile)
            && (rows[pos].thumb.is_some() || rows[pos].cloud.is_some())
        {
            (tile, Some(pos), self.fraction)
        } else {
            // Loading and ordinary empty shelves have no focusable placeholder.
            // Only use the actual registered Retry, never a later first tile.
            (steam_shelf_neutral_focus(rows.is_empty() && retry_visible), None, None)
        }
    }
}

/// Resolve only the two visible screenshot actions. The tentative geometry step
/// can otherwise jump diagonally to a header, or leave the vertical default bar.
fn screenshot_action_direction(focus: &mut crate::bigpicture::focus::Focus, share: bool, delete: bool) {
    use crate::bigpicture::Dir;
    let Some((source, Place::Page)) = focus.direction_source() else { return; };
    let target = match focus.last_dir {
        Some(Dir::Right) if delete && source == control_id(3) => control_id(3),
        Some(Dir::Right) if share && delete && source == control_id(2) => control_id(3),
        Some(Dir::Left) if share && delete && source == control_id(3) => control_id(2),
        _ => return,
    };
    focus.redirect_direction(target);
}

#[cfg(test)]
fn media_tab_id(tab: MediaTab) -> Id {
    Id::unique(("media-tab", tab as u8))
}

fn steam_tile_id(index: usize) -> Id {
    Id::unique(("media-steam-tile", index))
}

fn local_media_focus_id(path: &Path, stamp: FileStamp) -> Id {
    super::private_ui_id(("media-steam-local-asset", path, stamp))
}

fn steam_overlay_row_id(overlay: SteamMediaOverlay, index: usize) -> Id {
    Id::unique(("media-steam-d01-row", overlay as u8, index))
}

fn fullscreen_close_id() -> Id {
    Id::unique("media-fullscreen-close")
}

fn fullscreen_zoom_out_id() -> Id {
    Id::unique("media-fullscreen-zoom-out")
}

fn fullscreen_zoom_in_id() -> Id {
    Id::unique("media-fullscreen-zoom-in")
}

fn fullscreen_rotate_id() -> Id {
    Id::unique("media-fullscreen-rotate")
}

fn fullscreen_reset_id() -> Id {
    Id::unique("media-fullscreen-reset")
}

fn is_fullscreen_control_id(id: Id) -> bool {
    id == fullscreen_close_id()
        || id == fullscreen_zoom_out_id()
        || id == fullscreen_zoom_in_id()
        || id == fullscreen_rotate_id()
        || id == fullscreen_reset_id()
}

const FULLSCREEN_ZOOM_MIN: f32 = 1.0;
const FULLSCREEN_ZOOM_MAX: f32 = 4.0;
const FULLSCREEN_ZOOM_STEP: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct FullscreenView {
    zoom: f32,
    pan: Vec2,
    quarter_turns: u8,
}

impl Default for FullscreenView {
    fn default() -> Self {
        Self {
            zoom: FULLSCREEN_ZOOM_MIN,
            pan: Vec2::ZERO,
            quarter_turns: 0,
        }
    }
}

impl FullscreenView {
    fn is_default(&self) -> bool {
        (self.zoom - FULLSCREEN_ZOOM_MIN).abs() <= 1e-4
            && self.quarter_turns % 4 == 0
            && self.pan.x.abs() <= 1e-3
            && self.pan.y.abs() <= 1e-3
    }

    fn is_zoomed(&self) -> bool {
        self.zoom > FULLSCREEN_ZOOM_MIN + 1e-4
    }

    fn can_zoom_in(&self) -> bool {
        self.zoom < FULLSCREEN_ZOOM_MAX - 1e-4
    }

    fn can_zoom_out(&self) -> bool {
        self.zoom > FULLSCREEN_ZOOM_MIN + 1e-4
    }

    fn set_zoom(&mut self, zoom: f32) {
        let clamped = if zoom.is_finite() {
            zoom.clamp(FULLSCREEN_ZOOM_MIN, FULLSCREEN_ZOOM_MAX)
        } else {
            FULLSCREEN_ZOOM_MIN
        };
        if clamped <= FULLSCREEN_ZOOM_MIN + 1e-4 {
            self.zoom = FULLSCREEN_ZOOM_MIN;
            self.pan = Vec2::ZERO;
        } else {
            self.zoom = clamped;
        }
    }

    fn zoom_in(&mut self) {
        self.set_zoom(self.zoom + FULLSCREEN_ZOOM_STEP);
    }

    fn zoom_out(&mut self) {
        self.set_zoom(self.zoom - FULLSCREEN_ZOOM_STEP);
    }

    fn rotate_cw(&mut self) {
        self.quarter_turns = (self.quarter_turns + 1) % 4;
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn rotated_size(&self, [w, h]: [usize; 2]) -> [usize; 2] {
        if self.quarter_turns % 2 == 1 { [h, w] } else { [w, h] }
    }

    fn scaled_size(&self, tex_size: [usize; 2], viewport: Vec2) -> Vec2 {
        let eff = self.rotated_size(tex_size);
        let [fit_w, fit_h] = fit(eff, viewport.x, viewport.y);
        let zoom = if self.zoom.is_finite() {
            self.zoom.clamp(FULLSCREEN_ZOOM_MIN, FULLSCREEN_ZOOM_MAX)
        } else {
            FULLSCREEN_ZOOM_MIN
        };
        vec2(fit_w * zoom, fit_h * zoom)
    }

    fn max_pan(&self, tex_size: [usize; 2], viewport: Vec2) -> Vec2 {
        if !self.is_zoomed() || viewport.x <= 0.0 || viewport.y <= 0.0 {
            return Vec2::ZERO;
        }
        let scaled = self.scaled_size(tex_size, viewport);
        vec2(
            ((scaled.x - viewport.x) * 0.5).max(0.0),
            ((scaled.y - viewport.y) * 0.5).max(0.0),
        )
    }

    fn clamp_pan(&mut self, tex_size: [usize; 2], viewport: Vec2) -> Vec2 {
        let limit = self.max_pan(tex_size, viewport);
        let px = if self.pan.x.is_finite() { self.pan.x.clamp(-limit.x, limit.x) } else { 0.0 };
        let py = if self.pan.y.is_finite() { self.pan.y.clamp(-limit.y, limit.y) } else { 0.0 };
        self.pan = vec2(px, py);
        self.pan
    }

    fn apply_drag(&mut self, delta: Vec2, tex_size: [usize; 2], viewport: Vec2) -> Vec2 {
        if !self.is_zoomed() {
            self.pan = Vec2::ZERO;
            return Vec2::ZERO;
        }
        if delta.x.is_finite() && delta.y.is_finite() {
            self.pan += delta;
        }
        self.clamp_pan(tex_size, viewport)
    }

    fn image_rect(&mut self, tex_size: [usize; 2], viewport: Rect) -> Rect {
        let pan = self.clamp_pan(tex_size, viewport.size());
        let scaled = self.scaled_size(tex_size, viewport.size());
        Rect::from_center_size(viewport.center() + pan, scaled)
    }

    fn status_suffix(&self) -> Option<String> {
        if self.is_default() {
            return None;
        }
        let mut parts = Vec::with_capacity(2);
        if self.is_zoomed() {
            parts.push(format!("{}%", (self.zoom * 100.0).round() as u32));
        }
        let deg = u16::from(self.quarter_turns % 4) * 90;
        if deg != 0 {
            parts.push(format!("{deg}°"));
        }
        if parts.is_empty() { None } else { Some(parts.join(" · ")) }
    }
}

fn fullscreen_toolbar_labels(lang: i18n::Lang) -> [&'static str; 5] {
    let (zoom_out, zoom_in, rotate) = match lang {
        i18n::Lang::English => ("Zoom -", "Zoom +", "Rotate"),
        i18n::Lang::SimplifiedChinese => ("缩小", "放大", "旋转"),
        i18n::Lang::Russian => ("Уменьшить", "Увеличить", "Повернуть"),
        i18n::Lang::French => ("Réduire", "Agrandir", "Pivoter"),
        i18n::Lang::Spanish => ("Alejar", "Acercar", "Girar"),
    };
    [
        zoom_out,
        zoom_in,
        rotate,
        i18n::tr_for_language(lang, "Reset"),
        i18n::tr_for_language(lang, "Exit full screen"),
    ]
}

#[derive(Clone, Copy, Debug)]
struct FullscreenToolbarLayout {
    stage: Rect,
    viewport: Rect,
    zoom_out: Rect,
    zoom_in: Rect,
    rotate: Rect,
    reset: Rect,
    close: Rect,
}

impl FullscreenToolbarLayout {
    #[cfg(test)]
    fn button_rects(self) -> [Rect; 5] {
        [self.zoom_out, self.zoom_in, self.rotate, self.reset, self.close]
    }
}

fn fullscreen_toolbar_layout(
    ui: &Ui,
    area: Rect,
    scale: f32,
    labels: [&str; 5],
) -> FullscreenToolbarLayout {
    let s = scale.min(area.height() / 460.0).min(area.width() / 490.0).max(0.1);
    let btn_h = (52.0 * s).max(MIN_MEDIA_ACTION_PILL_HEIGHT);
    let gap = (8.0 * s).max(6.0);
    let row_gap = (8.0 * s).max(6.0);
    let font = w::font_bold(15.0 * s);
    let icons = [icons::MINUS, icons::PLUS, icons::REFRESH, icons::RESTORE, icons::X];
    let mut desired = [0.0_f32; 5];
    for i in 0..5 {
        let text = format!("{}  {}", icons[i], labels[i]);
        let galley = ui.painter().layout_no_wrap(text, font.clone(), Color32::WHITE);
        desired[i] = (galley.size().x + 28.0 * s).max((84.0 * s).max(MIN_MEDIA_ACTION_PILL_HEIGHT));
    }
    let total_single = desired.iter().sum::<f32>() + gap * 4.0;
    let (rects, bar_top) = if total_single <= area.width() + 1e-3 {
        let extra = (area.width() - total_single).max(0.0);
        let view_bonus = extra * 0.125;
        let close_bonus = extra * 0.5;
        let y = area.bottom() - btn_h;
        let mut x = area.left();
        let mut out = [Rect::NOTHING; 5];
        for i in 0..4 {
            let w = desired[i] + view_bonus;
            out[i] = Rect::from_min_size(pos2(x, y), vec2(w, btn_h));
            x += w + gap;
        }
        let close_w = (area.right() - x).max(desired[4] + close_bonus).min((area.right() - x).max(1.0));
        out[4] = Rect::from_min_size(pos2(x, y), vec2(close_w, btn_h));
        (out, y)
    } else {
        let close_y = area.bottom() - btn_h;
        let row1_y = (close_y - row_gap - btn_h).max(area.top());
        let avail = (area.width() - gap * 3.0).max(4.0);
        let sum4 = desired[..4].iter().sum::<f32>().max(1.0);
        let mut widths = [0.0_f32; 4];
        if sum4 <= avail {
            let bonus = (avail - sum4) * 0.25;
            for i in 0..4 {
                widths[i] = desired[i] + bonus;
            }
        } else {
            for i in 0..4 {
                widths[i] = (avail * (desired[i] / sum4)).max(1.0);
            }
        }
        let mut x = area.left();
        let mut out = [Rect::NOTHING; 5];
        for i in 0..4 {
            let w = if i == 3 { (area.right() - x).max(1.0) } else { widths[i] };
            out[i] = Rect::from_min_size(pos2(x, row1_y), vec2(w, btn_h));
            x += w + gap;
        }
        out[4] = Rect::from_min_size(pos2(area.left(), close_y), vec2(area.width().max(1.0), btn_h));
        (out, row1_y)
    };
    let stage = Rect::from_min_max(
        area.min,
        pos2(area.right(), (bar_top - 10.0 * s).max(area.top() + 40.0 * s)),
    );
    let viewport = Rect::from_min_max(
        pos2(stage.left(), (stage.top() + 32.0 * s).min(stage.bottom())),
        stage.max,
    );
    FullscreenToolbarLayout {
        stage,
        viewport,
        zoom_out: rects[0],
        zoom_in: rects[1],
        rotate: rects[2],
        reset: rects[3],
        close: rects[4],
    }
}

fn paint_fullscreen_texture(
    painter: &egui::Painter,
    tex: egui::TextureId,
    dst: Rect,
    quarter_turns: u8,
) {
    if dst.width() <= 0.0 || dst.height() <= 0.0 {
        return;
    }
    let uvs = match quarter_turns % 4 {
        0 => [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)],
        1 => [pos2(0.0, 1.0), pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0)],
        2 => [pos2(1.0, 1.0), pos2(0.0, 1.0), pos2(0.0, 0.0), pos2(1.0, 0.0)],
        _ => [pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0), pos2(0.0, 0.0)],
    };
    let mut mesh = egui::Mesh::with_texture(tex);
    let corners = [dst.left_top(), dst.right_top(), dst.right_bottom(), dst.left_bottom()];
    for (pos, uv) in corners.into_iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: Color32::WHITE });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn local_fullscreen_heading(stage: Rect, scale: f32) -> (Rect, Rect) {
    let margin = 8.0 * scale;
    let badge_size = vec2(66.0 * scale, 24.0 * scale);
    let badge = Rect::from_min_size(
        pos2(stage.right() - badge_size.x - margin, stage.top() + 4.0 * scale),
        badge_size,
    );
    let center = stage.center().x;
    // Keep short captions centered and give long captions a clip that cannot
    // touch the badge. At extreme widths prioritize the existing badge.
    let half_width = (badge.left() - margin - center)
        .min(center - stage.left())
        .max(0.0);
    let caption = Rect::from_min_max(
        pos2(center - half_width, stage.top()),
        pos2(center + half_width, stage.bottom()),
    );
    (caption, badge)
}

fn next_media_d01_instance() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// Include actual card and clip geometry in the shared presentation identity.
// A prior reviewed rectangle must not authorize an unaligned replacement.
fn media_d01_identity(instance: u64, content: Id, card: Rect, clip: Rect) -> Id {
    let bits = |r: Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
    Id::new(("media-d01-presentation", instance, content, bits(card), bits(clip)))
}

#[derive(Default)]
struct MediaD01KeyFence {
    identity: Option<Id>,
    waiting_neutral: bool,
    release_frame: Option<u64>,
}

impl MediaD01KeyFence {
    fn observe(&mut self, identity: Id, frame: u64, ready: bool, down: bool, released: bool, repeated: bool) -> bool {
        if self.identity != Some(identity) {
            *self = Self { identity: Some(identity), ..Self::default() };
        }
        // Windows input may deliver repeated Enter/Space as an A through
        // Focus; a key held while blocked must release before fresh approval.
        // Native pad A is already a one-shot producer edge.
        if (!ready || repeated) && down { self.waiting_neutral = true; }
        if !down && (self.waiting_neutral || (!ready && released)) {
            self.waiting_neutral = false;
            self.release_frame = Some(frame);
        }
        ready && !repeated && !self.waiting_neutral && self.release_frame != Some(frame)
    }

    fn ready(&mut self, ui: &Ui, identity: Id, presented: bool) -> bool {
        let ctx = ui.ctx();
        let (down, released, repeated) = ctx.input(|i| {
            let confirm = |key| matches!(key, egui::Key::Enter | egui::Key::Space);
            let released = i.raw.events.iter().any(|event| matches!(event,
                egui::Event::Key { key, pressed: false, .. } if confirm(*key)));
            let repeated = i.raw.events.iter().chain(&i.events).any(|event| matches!(event,
                egui::Event::Key { key, pressed: true, repeat: true, .. } if confirm(*key)));
            (i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space), released, repeated)
        });
        self.observe(identity, ctx.cumulative_frame_nr(), presented, down, released, repeated)
    }
}

fn media_d01_visible(ui: &Ui, rect: Rect, clip: Rect) -> bool {
    ui.is_enabled() && ui.is_visible() && rect.is_finite() && rect.is_positive()
        && clip.intersect(ui.clip_rect()).contains_rect(rect)
}

fn media_d01_affirmative(ui: &Ui, ready: bool, rect: Rect, clip: Rect, activated: bool, moved: bool) -> bool {
    ready && activated && !moved && media_d01_visible(ui, rect, clip)
}

#[derive(Clone, Copy, Debug)]
struct ConfirmCardLayout {
    inner: Rect,
    text_clip: Rect,
    cancel_rect: Rect,
    ok_rect: Rect,
    #[cfg(test)]
    side_by_side: bool,
}

fn confirm_card_rect(area: Rect, base_scale: f32, steam_skin: bool) -> (f32, Rect) {
    let base_scale = if base_scale.is_finite() && base_scale > 0.0 { base_scale } else { 1.0 };
    let s = base_scale
        .min(area.height() / 460.0)
        .min(area.width() / 490.0)
        .max(0.1);
    let card_w = area.width().min(if steam_skin { 660.0 * s } else { 720.0 * s }).max(0.0);
    let max_card_h = (area.height() - 16.0 * s)
        .max(area.height() * 0.92)
        .min(area.height())
        .max(0.0);
    let card_h = (420.0 * base_scale).min(max_card_h).max(0.0);
    (s, Rect::from_center_size(area.center(), vec2(card_w, card_h)))
}

fn confirm_card_layout(card: Rect, s: f32) -> ConfirmCardLayout {
    let pad_x = (28.0 * s).min(card.width() * 0.08).max(0.0);
    let pad_y = (24.0 * s).min(card.height() * 0.08).max(0.0);
    let inner = card.shrink2(vec2(pad_x, pad_y));
    let btn_h = (54.0 * s)
        .max(MIN_MEDIA_ACTION_PILL_HEIGHT)
        .min(inner.height().max(0.0));
    let btn_gap = (12.0 * s).max(8.0);
    let footer_gap = (14.0 * s).max(8.0);
    let stacked_footer_h = 2.0 * btn_h + btn_gap;
    let stacked_text_h = inner.height() - stacked_footer_h - footer_gap;
    let can_side_by_side = inner.width() >= 2.0 * paint::MIN_HIT_TARGET_PX + btn_gap;
    let side_by_side = can_side_by_side && stacked_text_h < (235.0 * s).max(205.0);
    let (footer_top, cancel_rect, ok_rect) = if side_by_side {
        let btn_w = ((inner.width() - btn_gap) * 0.5).max(0.0);
        let top = (inner.bottom() - btn_h).max(inner.top());
        (
            top,
            Rect::from_min_size(pos2(inner.left(), top), vec2(btn_w, btn_h)),
            Rect::from_min_size(pos2(inner.left() + btn_w + btn_gap, top), vec2(btn_w, btn_h)),
        )
    } else {
        let top = (inner.bottom() - stacked_footer_h).max(inner.top());
        let ok_top = (top + btn_h + btn_gap).min((inner.bottom() - btn_h).max(inner.top()));
        (
            top,
            Rect::from_min_size(pos2(inner.left(), top), vec2(inner.width(), btn_h)),
            Rect::from_min_size(pos2(inner.left(), ok_top), vec2(inner.width(), btn_h)),
        )
    };
    let text_bottom = (footer_top - footer_gap).max(inner.top());
    let text_clip = Rect::from_min_max(inner.min, pos2(inner.right(), text_bottom));
    ConfirmCardLayout {
        inner,
        text_clip,
        cancel_rect,
        ok_rect,
        #[cfg(test)]
        side_by_side,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_confirm_card_text(
    p: &egui::Painter,
    layout: &ConfirmCardLayout,
    steam_skin: bool,
    title_col: Color32,
    accent_col: Color32,
    dim_col: Color32,
    title_text: &str,
    label: &str,
    local_path: Option<&str>,
    body_text: &str,
    s: f32,
) {
    let inner = layout.inner;
    let text_p = p.with_clip_rect(layout.text_clip.intersect(p.clip_rect()));
    let mut y = inner.top();
    let badge_w = 66.0 * s;
    let title_w = if steam_skin {
        (inner.width() - badge_w - 10.0 * s).max(1.0)
    } else {
        inner.width()
    };
    paint::line(
        &text_p,
        pos2(inner.left(), y),
        Align2::LEFT_TOP,
        title_text,
        w::font_bold(24.0 * s),
        title_col,
        title_w,
    );
    if steam_skin {
        let badge_h = 24.0 * s;
        let badge_rect = Rect::from_min_size(
            pos2(inner.right() - badge_w, y + 2.0 * s),
            vec2(badge_w, badge_h),
        );
        let br = paint::radius(2.0 * s);
        text_p.rect_filled(badge_rect, br, super::super::steam_skin::SpPalette::GREYNEUTRAL_6);
        text_p.rect_stroke(
            badge_rect,
            br,
            egui::Stroke::new(1.0, super::super::steam_skin::SpPalette::GREYNEUTRAL_8),
            egui::StrokeKind::Inside,
        );
        paint::line(
            &text_p,
            badge_rect.center(),
            Align2::CENTER_CENTER,
            LOCAL_ONLY_BADGE_TEXT,
            w::font_bold(11.5 * s),
            super::super::steam_skin::SpPalette::HIGH_EMPHASIS,
            badge_w - 8.0 * s,
        );
    }
    y += 38.0 * s;
    paint::line(
        &text_p,
        pos2(inner.left(), y),
        Align2::LEFT_TOP,
        label,
        w::font_semibold(20.0 * s),
        accent_col,
        inner.width(),
    );
    y += 28.0 * s;
    if let Some(path_text) = local_path {
        y = paint::wrapped(
            &text_p,
            pos2(inner.left(), y),
            path_text,
            w::font(15.0 * s),
            dim_col,
            inner.width(),
            2,
        )
        .bottom()
            + 10.0 * s;
    }
    let _ = paint::wrapped(
        &text_p,
        pos2(inner.left(), y),
        body_text,
        w::font(19.0 * s),
        dim_col,
        inner.width(),
        3,
    );
}

fn confirm_cancel_id() -> Id {
    Id::unique("media-confirm-cancel")
}

fn confirm_ok_id(kind: ConfirmKind) -> Id {
    Id::unique(("media-confirm-ok", kind as u8))
}

fn trim_cancel_id() -> Id {
    Id::unique("media-trim-cancel")
}

fn trim_retry_id()->Id{Id::unique("media-trim-retry")}

fn trim_export_id() -> Id {
    Id::unique("media-trim-export")
}

fn trim_control_id(kind: &'static str) -> Id { Id::unique(("media-trim-control", kind)) }

fn trim_start_dec_id() -> Id {
    Id::unique("media-trim-start-dec")
}

fn trim_start_inc_id() -> Id {
    Id::unique("media-trim-start-inc")
}

fn trim_end_dec_id() -> Id {
    Id::unique("media-trim-end-dec")
}

fn trim_end_inc_id() -> Id {
    Id::unique("media-trim-end-inc")
}

fn clip_trim_action_id() -> Id {
    control_id(5)
}

fn clip_play_action_id() -> Id {
    control_id(8)
}

fn advance(i: usize, len: usize, step: i8) -> usize {
    if len == 0 {
        return 0;
    }
    let i = i.min(len - 1);
    match step {
        -1 => i.checked_sub(1).unwrap_or(len - 1),
        1 => (i + 1) % len,
        _ => i,
    }
}

fn viewer_destination_index(from: usize, len: usize, step: i8, page: i8) -> usize {
    let adjacent = advance(from, len, step);
    if page == 0 { adjacent } else { step_page(adjacent, len, PAGE_SIZE, page) }
}

fn neighbor_index(i: usize, len: usize, step: i8) -> usize {
    if len == 0 {
        return 0;
    }
    let i = i.min(len - 1);
    if step != 0 {
        advance(i, len, step)
    } else if i + 1 < len {
        i + 1
    } else {
        i.saturating_sub(1)
    }
}

#[cfg(test)]
/// Resolve the selected index after a gallery re-scan (new arrival, reorder,
/// or removal): keep identity by filename when still present, otherwise land
/// on the appropriate neighbor without skipping or repeating an entry.
fn selection(
    names: &[std::ffi::OsString],
    previous: Option<&std::ffi::OsStr>,
    previous_at: usize,
    step: i8,
    neighbor: Option<&std::ffi::OsStr>,
) -> usize {
    let locate = |wanted: Option<&std::ffi::OsStr>| wanted.and_then(|w| names.iter().position(|n| n.as_os_str() == w));
    selection_indices(names.len(), locate(previous), previous_at, step, locate(neighbor))
}

fn selection_indices(len: usize, previous: Option<usize>, previous_at: usize, step: i8, neighbor: Option<usize>) -> usize {
    if len == 0 { return 0; }
    if let Some(idx) = previous { return advance(idx, len, step); }
    if let Some(idx) = neighbor { return idx; }
    match step {
        1 => if previous_at < len { previous_at } else { 0 },
        -1 => previous_at.min(len).checked_sub(1).unwrap_or(len - 1),
        _ => previous_at.min(len - 1),
    }
}

fn fit([w, h]: [usize; 2], width: f32, height: f32) -> [f32; 2] {
    if w == 0 || h == 0 || width <= 0.0 || height <= 0.0 {
        return [0.0; 2];
    }
    let k = (width / w as f32).min(height / h as f32);
    [w as f32 * k, h as f32 * k]
}

fn header(width: f32, scale: f32) -> (f32, f32) {
    let s = scale.min(width / 360.0).max(0.0);
    (s, (width - 150.0 * s).max(0.0))
}

fn shared_after_change(shared: bool, fresh: bool, toggle: bool) -> bool {
    !fresh && (shared != toggle)
}

/// Effective `(shared_label, show_copy)` before `Gallery::update` runs on this frame,
/// preventing a 1-frame flash of a previous owner/game's source label or `Copy path`.
fn frame_controls(same_scope: bool, shared: bool, has_shot: bool) -> (bool, bool) {
    (same_scope && shared, same_scope && has_shot)
}

// A tile index is a paint address, not identity. Preserve the qualified
// original asset and its stamp across the private player/trim child.
#[derive(Clone)]
struct MediaAssetReturn {
    scope: (u64, AppId, PathBuf),
    login: u64,
    visit: u64,
    path: PathBuf,
    stamp: FileStamp,
    index: usize,
    offset: f32,
    anchor_fraction: Option<f32>,
}

fn media_asset_return_index(
    path: &Path, stamp: FileStamp, previous: usize,
    rows: impl IntoIterator<Item=(usize, PathBuf, FileStamp)>,
) -> Option<usize> {
    let mut exact=None;
    let mut ambiguous=false;
    let mut nearest:Option<(usize,usize)>=None;
    for (index,candidate,current) in rows {
        if candidate==path {
            if current==stamp && exact.replace(index).is_some() {ambiguous=true;}
            // Never treat a replacement at the same path as the original file.
            continue;
        }
        let key=(index.abs_diff(previous),index);
        if nearest.is_none_or(|old|key<old){nearest=Some(key);}
    }
    if !ambiguous&&exact.is_some(){exact}else{nearest.map(|(_,i)|i)}
}

fn same_reviewed_media_stamp(reviewed: Option<FileStamp>, current: Option<FileStamp>) -> bool {
    reviewed.is_some() && reviewed == current
}

impl MediaAssetReturn {
    fn current(&self,scope:Option<&(u64,AppId,PathBuf)>,login:u64,visit:u64)->bool {
        login!=0&&self.login==login&&self.visit==visit&&scope==Some(&self.scope)
    }
    fn resolve(&self,album:&Album)->Option<usize>{
        self.resolve_after_action(album, false)
    }

    fn resolve_after_action(&self, album: &Album, deleted: bool) -> Option<usize> {
        media_asset_return_index(&self.path,self.stamp,self.index,
            (0..album.names.len()).filter_map(|i| {
                let path = album.entry_path(i)?;
                // A completed deletion cannot select a newly occupied path,
                // even if its apparent metadata is indistinguishable.
                if deleted && path == self.path { return None; }
                Some((i,path,album.thumb_stamps.get(i).copied().flatten()?))
            }))
    }
}

// Use the area that is actually visible, not a root view which may extend
// below a scaled/clipped content pane. Registration still requires each
// entire control to be visible in this area.
fn visible_gallery_area(area: Rect, clip: Rect) -> Option<Rect> {
    if !area.is_finite() || !clip.is_finite() { return None; }
    let visible = area.intersect(clip);
    visible.is_positive().then_some(visible)
}

#[derive(Clone, Copy)]
struct TrimCardLayout {
    area: Rect,
    card: Rect,
    inner: Rect,
    scale: f32,
    gap: f32,
    tile_width: f32,
    tile_height: f32,
    button_height: f32,
    stride: f32,
    footer_y: f32,
    job_label_height: f32,
    body_height: f32,
    scroll_max: f32,
}

impl TrimCardLayout {
    fn new(area: Rect, clip: Rect, scale: f32, has_jobs: bool, retry: bool) -> Option<Self> {
        let area = visible_gallery_area(area, clip)?;
        if !scale.is_finite() || scale <= 0.0 { return None; }
        let nominal_h = (if has_jobs { 842.0 } else { 768.0 }) + if retry { 54.0 } else { 0.0 };
        let normal_scale = scale.min(area.height() / nominal_h).min(area.width() / 700.0).max(0.1);
        let normal_w = area.width().min(700.0 * normal_scale);
        let normal_h = area.height().min(nominal_h * normal_scale + (44.0 - 48.0 * normal_scale).max(0.0) * 8.0);
        if let Some(normal) = Self::sized(area, normal_scale, normal_w, normal_h, has_jobs, retry, false)
            && normal.tile_height >= 20.0 && trim_step_widths(normal.inner.width(), normal.gap).1 >= 44.0
        {
            return Some(normal);
        }
        // Physical hit floors consume more than nominal CSS height on a
        // short clipped pane. Stop shrinking the preview towards zero:
        // keep readable content and scroll a separate body above the footer.
        let scale = scale.min(1.0).min(area.width() / 340.0).max(0.1);
        let width = area.width().min((700.0 * scale).max(320.0));
        Self::sized(area, scale, width, area.height(), has_jobs, retry, true)
    }

    fn sized(area: Rect, scale: f32, card_w: f32, card_h: f32, has_jobs: bool,
        retry: bool, scrollable: bool) -> Option<Self>
    {
        let card = Rect::from_center_size(area.center(), vec2(card_w, card_h)).intersect(area);
        let inner = card.shrink2(vec2(24.0 * scale, 20.0 * scale));
        if !inner.is_positive() { return None; }
        let gap = (8.0 * scale).min(inner.width() * 0.05);
        let tile_width = (inner.width() - gap).max(0.0) * 0.5;
        let button_height = (48.0 * scale).max(MIN_MEDIA_ACTION_PILL_HEIGHT);
        let stride = button_height + 6.0 * scale;
        let footer_y = inner.bottom() - button_height;
        let rows = 5 + usize::from(has_jobs) + usize::from(retry);
        let job_label_height = if has_jobs { 18.0 * scale } else { 0.0 };
        let header_h = 81.0 * scale;
        let body_height = (footer_y - inner.top()).max(0.0);
        let captions_h = (4.0 + TRIM_PREVIEW_CAPTION_H) * scale;
        let fixed_h = header_h + captions_h + job_label_height + rows as f32 * stride;
        let preview_limit = (tile_width * 9.0 / 16.0).min(150.0 * scale);
        let tile_height = if scrollable {
            // Prefer to keep both verified endpoints and their captions
            // inside the initial viewport. On an even smaller viewport
            // footer focus reveals the exact review interval instead.
            preview_limit.min((body_height - header_h - captions_h).max(20.0))
                .min((body_height - captions_h).max(0.0))
        } else {
            preview_limit.min((body_height - fixed_h).max(0.0))
        };
        let overflow = (fixed_h + tile_height - body_height).max(0.0);
        let scroll_max = if overflow > 0.01 { overflow } else { 0.0 };
        // Do not make a partially sized footer look actionable on a pane
        // incapable of presenting even a single physical button.
        if tile_width < 44.0 || body_height < button_height || footer_y <= inner.top() {
            return None;
        }
        Some(Self { area, card, inner, scale, gap, tile_width, tile_height,
            button_height, stride, footer_y, job_label_height, body_height, scroll_max })
    }

    fn row_span(self, row: usize, has_jobs: bool) -> (f32, f32) {
        let top = (85.0 + TRIM_PREVIEW_CAPTION_H) * self.scale + self.tile_height + row as f32 * self.stride
            + if has_jobs && row >= 5 { self.job_label_height } else { 0.0 };
        (top, top + self.button_height)
    }

    fn reveal(self, offset: f32, span: (f32, f32)) -> f32 {
        trim_body_scroll(offset, self.body_height, self.scroll_max, 0.0, Some(span))
    }

    fn review_offset(self) -> f32 {
        self.reveal(0.0, (81.0 * self.scale,
            (85.0 + TRIM_PREVIEW_CAPTION_H) * self.scale + self.tile_height))
    }
}

fn trim_body_scroll(offset: f32, height: f32, max: f32, delta: f32,
    reveal: Option<(f32, f32)>) -> f32
{
    let offset = if offset.is_finite() { offset } else { 0.0 };
    let delta = if delta.is_finite() { delta } else { 0.0 };
    let mut next = (offset + delta).clamp(0.0, max);
    if let Some((top, bottom)) = reveal {
        if top < next { next = top; }
        if bottom > next + height { next = bottom - height; }
    }
    next.clamp(0.0, max)
}

// Logical row/column order is invariant under scrolling and the optional
// recovery rows. The footer is a separate row, always visible.
fn trim_body_nav_slot(id: Id, has_jobs: bool, retry: bool) -> Option<(usize, usize)> {
    for (row, controls) in [
        (0, [trim_control_id("point-dec"), trim_control_id("point-inc")]),
        (1, [trim_control_id("set-start"), trim_control_id("set-end")]),
        (2, [trim_start_dec_id(), trim_start_inc_id()]),
        (3, [trim_end_dec_id(), trim_end_inc_id()]),
    ] {
        if id == controls[0] { return Some((row, 0)); }
        if id == controls[1] { return Some((row, 2)); }
    }
    if id == trim_control_id("preview-selection") { return Some((4, 1)); }
    if has_jobs {
        for (col, kind) in ["job-prev", "job-check", "job-next"].into_iter().enumerate() {
            if id == trim_control_id(kind) { return Some((5, col)); }
        }
    }
    if retry && id == trim_retry_id() { return Some((5 + usize::from(has_jobs), 1)); }
    let footer = 5 + usize::from(has_jobs) + usize::from(retry);
    if id == trim_cancel_id() { return Some((footer, 0)); }
    if id == trim_export_id() { return Some((footer, 2)); }
    None
}

fn trim_body_nav_target(rows: &[(Id, usize, usize)], source: Id, down: bool) -> Option<Id> {
    let &(_, row, col) = rows.iter().find(|(id, _, _)| *id == source)?;
    rows.iter().filter(|(_, other, _)| if down { *other > row } else { *other < row })
        .min_by_key(|(_, other, column)| (other.abs_diff(row), column.abs_diff(col)))
        .map(|(id, _, _)| *id)
}

fn trim_step_widths(width:f32,gap:f32)->(f32,f32,f32,f32){
    let width=width.max(0.0);
    let gap=gap.max(0.0).min(width/6.0);
    let available=(width-3.0*gap).max(0.0);
    let step=(available*0.19).max(44.0).min(available*0.25);
    let value=(available*0.22).max(48.0).min(available*0.30);
    (available-2.0*step-value,step,value,gap)
}

fn restore_focus(focus: &mut super::super::focus::Focus, target: Id) {
    focus.current = Some(target);
    focus.by_pointer = false;
}

fn carousel_owns_arrow(delta: i8, count: usize, modal: bool, fullscreen: bool,
                       steam: bool, image_focused: bool) -> bool {
    delta != 0 && count > 1 && !modal && (fullscreen || (!steam && image_focused))
}

impl Gallery {
    fn poll_clip_versions(&mut self, app: &SteamApp, ctx: &egui::Context) {
        let selected = self.album.as_ref().and_then(Album::selected_clip_key);
        let source = self.album.as_ref().and_then(|album|
            album.recordings_path.clone().zip(album.recordings_dir.clone()));
        let wake = ctx.clone();
        let revoked = self.clip_versions.advance(selected.clone(), Instant::now(), ctx, |keys, tx| {
            app._rt.spawn_blocking(move || {
                let mut result = Vec::with_capacity(keys.len());
                for key in keys {
                    if tx.is_closed() { return; }
                    let checked_at = Instant::now();
                    let current = source.as_ref().is_some_and(|(root, dir)| current_clip_key(root, dir, &key));
                    result.push((key, current.then_some(checked_at)));
                }
                if tx.send(result).is_ok() { wake.request_repaint(); }
            });
        });
        for key in &revoked { self.card_thumbs.revoke(key); }
        if !revoked.is_empty() { self.refresh = true; }
        if selected.as_ref().is_some_and(|key| revoked.contains(key)) {
            if let Some(album) = &mut self.album {
                album.inspected = None;
                album.selected_id = None;
            }
            self.texture = None;
            self.shot_error = Some(ShotError::Missing);
        }
    }

    // Renew only the previous/current clipped window, using the same bounded
    // metadata lease as video cards. Do not reopen arbitrary pathnames,
    // decode the image every tick or walk an account's album on paint.
    fn poll_visible_shot_versions(&mut self, app: &SteamApp, ctx: &egui::Context,
        window: &[(usize, &CardThumbKey)])
    {
        for (_, key) in window {
            if supported(&key.path) { self.shot_thumb_versions.note_visible(key); }
        }
        let album = self.album.as_ref();
        let wake = ctx.clone();
        let revoked = self.shot_thumb_versions.advance(None, Instant::now(), ctx, |keys, tx| {
            let requests: Vec<_> = keys.into_iter().map(|key| {
                let dir = window.iter().find(|(_, visible)| *visible == &key)
                    .and_then(|(i, _)| album?.entry_dir_handle(*i))
                    .filter(|(_, root)| Some(*root) == key.path.parent())
                    .map(|(dir, _)| Arc::clone(dir));
                (key, dir)
            }).collect();
            app._rt.spawn_blocking(move || {
                let mut checked = Vec::with_capacity(requests.len());
                for (key, dir) in requests {
                    if tx.is_closed() { return; }
                    let at = Instant::now();
                    let live = dir.as_deref().zip(key.path.parent())
                        .is_some_and(|(held, root)| current_card_key(root, held, &key));
                    checked.push((key, live.then_some(at)));
                }
                if tx.send(checked).is_ok() { wake.request_repaint(); }
            });
        });
        for key in &revoked { self.card_thumbs.revoke(key); }
        if !revoked.is_empty() { self.refresh = true; }
    }

    fn retire_changed_screenshot(&mut self) -> bool {
        if self.texture.is_some() && self.album.as_ref().is_some_and(|a|
            a.current_kind() == Some(MediaKind::Screenshot) && !a.current_screenshot_preview())
        {
            self.viewer_previous = None;
            self.texture = None;
            self.shot_error = Some(ShotError::Missing);
            self.refresh = true;
            if let Some(a) = &mut self.album {
                a.inspected = None;
                a.selected_id = None;
            }
            return true;
        }
        false
    }

    fn presented_local_texture(&self) -> Option<&egui::TextureHandle> {
        let texture = self.texture.as_ref()?;
        if let Some(album) = &self.album {
            match album.current_kind() {
                Some(MediaKind::Clip) => {
                    let key = album.selected_clip_key()?;
                    if self.clip_versions.status(&key, Instant::now()) != ClipVersion::Current {
                        return None;
                    }
                }
                Some(MediaKind::Screenshot) if !album.current_screenshot_preview() => return None,
                _ => {}
            }
        }
        Some(texture)
    }

    // Called only for rectangles intersecting the clipped Steam viewport.
    // This lookup never opens an image or falls back to a neighbouring row.
    fn visible_card_thumb(&mut self, row: &SteamMediaRow, app: &SteamApp, ctx: &egui::Context) -> CardThumb {
        let Some(key) = &row.thumb else { return CardThumb::Failed(CardThumbError::NoPreview); };
        let version = if is_clip_file(&key.path) {
            self.clip_versions.note_visible(key);
            let now = Instant::now();
            let status = self.clip_versions.status(key, now);
            if status == ClipVersion::Revoked { return CardThumb::Failed(CardThumbError::Unreadable); }
            if self.clip_versions.pending.is_none()
                && (status == ClipVersion::Pending || self.clip_versions.next.is_none_or(|at| now >= at))
            {
                ctx.request_repaint();
            }
            status
        } else {
            let status = self.shot_thumb_versions.status(key, Instant::now());
            if status == ClipVersion::Revoked { return CardThumb::Failed(CardThumbError::Unreadable); }
            status
        };
        let album = self.album.as_ref();
        let thumb = self.card_thumbs.get_or_try_request(key, |tx| {
            let dir = album.and_then(|a| a.entry_dir_handle(row.index)).map(|(dir, _)| Arc::clone(dir));
            let source = key.clone();
            spawn_card_decode(&app._rt, ctx, tx, move ||
                dir.ok_or(CardThumbError::Unreadable).and_then(|dir| decode_card_thumb(&dir, &source)))
        });
        if version == ClipVersion::Current { thumb } else { CardThumb::Pending }
    }

    fn publish_empty_scan(&mut self, failed: bool, missing_trim: bool) {
        self.failed = failed;
        self.shot_error = missing_trim.then_some(ShotError::Missing);
        self.page_paint = None;
        self.cloud_projection.clear();
        self.album = None;
        self.texture = None;
        self.step = 0;
        self.page_step = 0;
    }

    fn cycle_shelf_sort(&mut self) {
        self.pending = None; // an older sort's reply cannot commit to this selection
        self.sort = self.sort.next();
        self.page_paint = None;
        self.cloud_projection.clear();
    }

    fn page_paint(&mut self, same: bool, id: AppId, name: &str, window: PageWindow, count: usize) -> Arc<MediaPagePaint> {
        let album = self.album.as_ref().filter(|a| same && !a.names.is_empty());
        let valid = album.is_some();
        let shared = same && self.shared;
        let open = self.filter_dropdown_open;
        let lang = i18n::language();
        if let Some(hit) = &self.page_paint
            && hit.matches(id, name, window, self.tab, lang, valid, shared, open, count) {
            return Arc::clone(hit);
        }
        let mut rows = album.map(|a| build_steam_media_items(a, name, id, window, self.tab)).unwrap_or_default();
        // Project the requested order from the same authorized snapshot, even
        // before the next scan. Keep original indices and path/stamp identities.
        if self.sort != self.album_sort {
            rows.sort_by(|a, b| compare_steam_rows(a, b, album, self.sort));
        }
        let filter = MediaFilterState {
            selected_game: Some(if shared { t!("Shared local screenshots").to_owned() } else { name.to_owned() }),
            dropdown_open: open, total_matching: count,
        };
        let entry = Arc::new(MediaPagePaint { id, name: name.to_owned(), window, tab: self.tab,
            lang, valid_album: valid, shared, rows, filter });
        self.page_paint = Some(Arc::clone(&entry));
        entry
    }

    fn matches(&self, owner: u64, game: AppId, root: &Path) -> bool {
        owner as u32 != 0
            && self.scope.as_ref().is_some_and(|(o, g, r)| *o == owner && *g == game && r == root)
    }

    fn matches_login(&self, owner: u64, game: AppId, root: &Path, login_epoch: u64) -> bool {
        self.scope_login_epoch == login_epoch && self.matches(owner, game, root)
    }

    fn same_scope(&self, app: &SteamApp, id: AppId) -> bool {
        !app.demo
            && app.state.phase == client::state::Phase::LoggedIn
            && self.matches_login(app.state.steam_id, id, &app.local.steam_root, app.state.launch_epoch)
    }

    fn cloud_gallery_authorized(&self, app: &SteamApp, same: bool) -> bool {
        same && !self.shared && !app.demo && app.state.online() && app.state.steam_id as u32 != 0
            && matches!(self.tab, MediaTab::All | MediaTab::Screenshots)
    }

    fn cloud_query(&self, app: &SteamApp, id: AppId, same: bool) -> Option<CloudGalleryQuery> {
        if !self.cloud_gallery_authorized(app, same) { return None; }
        Some(CloudGalleryQuery {
            owner: app.state.steam_id,
            filter: client::hub::UserFilter { app_id: id, ..Default::default() },
            language: i18n::language().steam_name().to_owned(),
        })
    }

    fn open_cloud_fullscreen(&mut self, focus: &mut super::super::focus::Focus, shot: &CloudShot,
        fraction: Option<f32>, visit: u64) -> bool
    {
        if shot.open_url().is_none() { return false; }
        let tile = shot.focus_id();
        self.open_fullscreen(focus, tile);
        self.cloud_fullscreen = Some(shot.clone());
        self.steam_cloud_return = Some(MediaShelfReturn { tile: Some(tile), fraction, visit: Some(visit) });
        self.step = 0;
        self.page_step = 0;
        self.select_index = None;
        true
    }

    fn cloud_viewer_current(&self, app: &SteamApp, id: AppId, same: bool) -> bool {
        let Some(shot) = &self.cloud_fullscreen else { return false; };
        self.cloud_query(app, id, same)
            .is_some_and(|query| query.current_shot(&app.state.hub, shot))
    }

    fn open_fullscreen(&mut self, focus: &mut super::super::focus::Focus, origin: Id) {
        self.viewer_previous = None;
        self.retire_viewer_preview();
        self.trim_focus_job = None;
        self.asset_return = None;
        self.asset_return_pending = false;
        self.steam_shelf_return = None;
        self.fullscreen = true;
        self.fullscreen_view.reset();
        self.cloud_projection.clear();
        self.cloud_fullscreen = None;
        self.steam_cloud_return = None;
        self.focus_before_fullscreen = Some(origin);
        self.pending_focus = Some(fullscreen_close_id());
        restore_focus(focus, fullscreen_close_id());
    }

    fn open_local_steam_fullscreen(&mut self, focus: &mut super::super::focus::Focus,
        origin: Id, login: u64, visit: u64)
    {
        if self.retire_changed_screenshot() { focus.take_press(); return; }
        self.open_fullscreen(focus, origin);
        self.remember_asset_return(login, visit);
    }

    fn leave_fullscreen(&mut self) -> Id {
        self.viewer_previous = None;
        self.retire_viewer_preview();
        let local = self.cloud_fullscreen.take().is_none();
        self.fullscreen = false;
        self.fullscreen_view.reset();
        self.step = 0;
        self.page_step = 0;
        self.select_index = None;
        let origin = self.focus_before_fullscreen.take().unwrap_or_else(shot_focus_id);
        let target = if local && self.schedule_asset_return() { shot_focus_id() } else { origin };
        if let Some(plan) = self.steam_cloud_return.take() {
            // No local filename to rescan. Settle the original cloud ID
            // against the live shelf, with the same input fence as local.
            self.steam_shelf_return = Some(plan);
        }
        self.pending_focus = Some(target);
        target
    }

    fn close_fullscreen(&mut self, focus: &mut super::super::focus::Focus) {
        let target = self.leave_fullscreen();
        focus.take_press();
        restore_focus(focus, target);
    }

    fn reset_d01_presentation(&mut self, static_card: bool) {
        self.d01_instance = next_media_d01_instance();
        self.d01_keys = MediaD01KeyFence::default();
        self.d01_static = static_card;
    }

    fn cancel_d01_preparation(&mut self) {
        self.d01_prepare = false;
        if let Some(was_refresh) = self.pending_d01_refresh.take() {
            self.pending = None;
            self.refresh |= was_refresh;
        }
    }

    fn forget_steam_overlay(&mut self) {
        self.manual_discard_review=None;
        self.cancel_d01_preparation();
        self.steam_overlay = None;
        self.d01_scope = None;
        self.d01_parent = None;
        self.d01_origin_card = None;
        self.d01_scroll = 0.0;
        self.d01_reveal_focus = false;
        self.game_picker_catalog = None;
        self.game_picker_query.clear();
        self.game_picker_keyboard = false;
        self.focus_before_overlay = None;
    }

    fn clear_game_picker_search(&mut self, focus: &mut super::super::focus::Focus) {
        self.game_picker_query.clear();
        self.game_picker_page = 0;
        let search = media_game_search_id();
        self.pending_focus = Some(search);
        restore_focus(focus, search);
        focus.take_press();
    }

    fn open_steam_overlay(&mut self, focus: &mut super::super::focus::Focus, kind: SteamMediaOverlay) {
        self.trim_focus_job = None;
        self.forget_steam_overlay();
        self.focus_before_overlay = focus.current;
        self.steam_overlay = Some(kind);
        self.game_picker_page = 0;
        self.game_picker_has_paged = false;
        self.reset_d01_presentation(false);
        let first = steam_overlay_row_id(kind, 0);
        self.pending_focus = Some(first);
        restore_focus(focus, first);
    }

    fn open_d01_filter_options(&mut self, focus: &mut super::super::focus::Focus) {
        if self.steam_overlay != Some(SteamMediaOverlay::Filter) {
            return;
        }
        self.d01_parent = Some(MediaD01Parent { action: MediaD01Action::OpenOptions, scroll: self.d01_scroll });
        self.steam_overlay = Some(SteamMediaOverlay::Options);
        self.prepare_d01_card();
        self.d01_scroll = 0.0;
        self.d01_reveal_focus = false;
        self.reset_d01_presentation(false);
        let first = steam_overlay_row_id(SteamMediaOverlay::Options, 0);
        self.pending_focus = Some(first);
        restore_focus(focus, first);
    }

    fn remember_d01_local_card(&mut self, index: Option<usize>) {
        self.d01_origin_card = index
            .and_then(|at| MediaD01Origin::capture(self.album.as_ref()?, at));
        if self.steam_overlay == Some(SteamMediaOverlay::Options) {
            self.prepare_d01_card();
        }
    }

    fn prepare_d01_card(&mut self) {
        self.d01_prepare = self.album.as_ref().zip(self.d01_origin_card.as_ref())
            .is_some_and(|(album, witness)| witness.requested_index(album).is_some()
                && !witness.is_prepared(album));
    }

    fn d01_prepared_card(&self, scope: MediaD01Scope) -> Option<&MediaD01Origin> {
        let witness = self.d01_origin_card.as_ref()?;
        (self.steam_overlay == Some(SteamMediaOverlay::Options)
            && self.d01_scope == Some(scope) && self.pending.is_none() && !self.d01_prepare
            && witness.is_prepared(self.album.as_ref()?)).then_some(witness)
    }

    fn d01_action_current(&self, scope: MediaD01Scope) -> bool {
        self.d01_prepared_card(scope).is_some_and(|witness|
            self.album.as_ref().and_then(Album::current_local_path).as_deref() == witness.path.as_deref())
    }

    fn end_steam_overlay(&mut self) -> Id {
        let target = if let Some(origin) = self.d01_origin_card.as_ref() {
            self.album.as_ref().and_then(|album| Some(album.tile_focus_id(origin.find(album)?)))
                .unwrap_or_else(shot_focus_id)
        } else {
            self.focus_before_overlay.unwrap_or_else(shot_focus_id)
        };
        self.forget_steam_overlay();
        target
    }

    fn restore_manual_discard_parent(&mut self, review:MediaManualDiscardReview)->Id {
        self.d01_scroll=review.parent_scroll;
        self.d01_reveal_focus=true;
        // Same logical Options menu and origin, but never reuse the old
        // parent's presentation/input receipt after a child.
        self.reset_d01_presentation(true);
        review.parent_focus
    }

    fn pop_steam_overlay(&mut self) -> Id {
        if let Some(review)=self.manual_discard_review.take(){
            return self.restore_manual_discard_parent(review);
        }
        if let (Some(SteamMediaOverlay::Options), Some(parent)) =
            (self.steam_overlay, self.d01_parent.take())
        {
            self.cancel_d01_preparation();
            self.steam_overlay = Some(SteamMediaOverlay::Filter);
            self.d01_scroll = parent.scroll;
            self.d01_reveal_focus = true;
            self.reset_d01_presentation(true);
            media_d01_action_id(SteamMediaOverlay::Filter, parent.action)
        } else {
            self.end_steam_overlay()
        }
    }

    fn open_manual_discard_review(&mut self,focus:&mut super::super::focus::Focus,
        key:MediaManualDiscardKey,viewport:egui::ViewportId,frame:u64,now:f64)->bool {
        if self.steam_overlay!=Some(SteamMediaOverlay::Options) || self.d01_scope!=Some(key.menu)
            || self.manual_discard_review.is_some() || self.d01_instance==0
            || !self.d01_scroll.is_finite() || self.d01_scroll<0.0 || !now.is_finite() || !(now+10.0).is_finite(){return false;}
        let parent_focus=media_d01_action_id(SteamMediaOverlay::Options,
            MediaD01Action::Recording(MediaRecordingAction::DiscardManual(key.ticket)));
        if focus.current!=Some(parent_focus){return false;}
        let parent_instance=self.d01_instance;
        let parent_scroll=self.d01_scroll;
        self.d01_scroll=0.0;
        self.d01_reveal_focus=false;
        self.reset_d01_presentation(false);
        let review=MediaManualDiscardReview{key,viewport,parent_instance,parent_focus,parent_scroll,
            instance:self.d01_instance,opened:frame,last_frame:frame,started:now,deadline:now+10.0,
            warning_seen:None,neutral:None,previous:None,pointer:None,confirmed:None};
        let cancel=media_d01_action_id(SteamMediaOverlay::Options,review.cancel_action());
        self.manual_discard_review=Some(review);
        self.pending_focus=Some(cancel);
        focus.take_press();
        restore_focus(focus,cancel);
        true
    }

    fn take_manual_discard_confirmation(&mut self,scope:MediaD01Scope,viewport:egui::ViewportId,
        frame:u64,now:f64,ticket:u64,instance:u64,live:Option<&MediaRecordingProjection>,front:bool)
        ->Option<MediaManualDiscardReview>{
        let valid=self.steam_overlay==Some(SteamMediaOverlay::Options)&&self.d01_scope==Some(scope)
            && self.manual_discard_review.as_ref().is_some_and(|review|
                review.instance==instance && review.key.ticket==ticket && review.confirmed==Some(frame)
                && review.current(scope,self.d01_instance,viewport,frame,now,live,front));
        if valid{self.manual_discard_review.take()}else{None}
    }

    fn close_steam_overlay(&mut self, focus: &mut super::super::focus::Focus) {
        let target = self.end_steam_overlay();
        self.pending_focus = Some(target);
        restore_focus(focus, target);
    }

    fn toggle_steam_shelf_view(&mut self, focus: &mut super::super::focus::Focus, visit: u64) {
        let old_focus = self.focus_before_overlay;
        let tile = if let Some(origin) = &self.d01_origin_card {
            self.album.as_ref().and_then(|album| {
                let previous = self.steam_shelf_focus_origin.as_ref()
                    .filter(|(id, _, _)| Some(*id) == old_focus).map_or(album.at, |(_, _, i)| *i);
                let result = origin.exact_or_distinct(album, previous)?;
                Some(album.tile_focus_id(result.requested_index(album)?))
            })
        } else {
            old_focus
        };
        let fraction = self.steam_shelf_focus_anchor
            .filter(|(id, _)| Some(*id) == old_focus).map(|(_, y)| y);
        self.close_steam_overlay(focus);
        self.view_mode = match self.view_mode {
            steam_skin_views::MediaViewMode::Grid => steam_skin_views::MediaViewMode::List,
            steam_skin_views::MediaViewMode::List => steam_skin_views::MediaViewMode::Grid,
        };
        self.steam_shelf_return = Some(MediaShelfReturn { tile, fraction, visit: Some(visit) });
        focus.take_press();
    }

    fn cancel_steam_overlay(&mut self, focus: &mut super::super::focus::Focus) {
        let target = self.pop_steam_overlay();
        self.pending_focus = Some(target);
        focus.take_press();
        restore_focus(focus, target);
    }

    pub(in crate::bigpicture) fn overlay_open(&self) -> bool {
        self.fullscreen || self.media_modal_open()
    }

    pub(in crate::bigpicture) fn note_crop_pad_direction(
        &mut self, dir: crate::bigpicture::focus::Dir, source: u32, repeated: bool,
    ) {
        if let Some(crop) = &mut self.crop { crop.note_pad_direction(dir, source, repeated); }
    }

    pub(in crate::bigpicture) fn capture_crop_direction(
        &mut self, ctx: &egui::Context, queued: &[crate::bigpicture::input::Press], pointer_hint: bool,
    ) {
        if let Some(crop) = &mut self.crop { crop.capture_direction(ctx, queued, pointer_hint); }
    }

    /// Dismiss any active confirmation modal (Delete / Share), clip trim modal,
    /// D01 context menu overlay, or fullscreen preview without exiting the Media page,
    /// clearing any armed destructive flag and scheduling focus restoration to the triggering control (Q-P0-4).
    pub(crate) fn dismiss_active_dialog_or_fullscreen(&mut self) -> bool {
        self.retire_trim_navigation();
        // The rest of this input batch still belongs to the dismissed child.
        if self.d01_cancel_edge || self.trim_child_return_edge { return true; }
        if self.cancel_playback() { return true; }
        if clip_export::back(self) { return true; }
        if let Some(crop) = self.crop.take() {
            let target = crop.return_focus;
            drop(crop); // revoke any not-yet-published crop before returning
            crop_review::restore_opener(self, Some(target));
            return true;
        }
        if self.game_picker_keyboard && self.steam_overlay == Some(SteamMediaOverlay::SelectGame) {
            self.game_picker_keyboard = false;
            self.pending_focus = Some(media_game_search_id());
            self.d01_cancel_edge = true;
            return true;
        }
        if self.steam_overlay.is_some() {
            let target = self.pop_steam_overlay();
            self.pending_focus = Some(target);
            self.d01_cancel_edge = true;
            return true;
        }
        if self.filter_dropdown_open {
            self.filter_dropdown_open = false;
            self.pending_focus = Some(control_id(0));
            return true;
        }
        if self.trim.as_mut().is_some_and(TrimModalState::cancel_motion_preview) {
            // B cancels only the queued child, not the retained trim draft.
            self.trim_child_return_edge = true;
            self.pending_focus = Some(trim_control_id("preview-selection"));
            return true;
        }
        if self.trim.as_mut().is_some_and(|trim|trim.rail_pointer.cancel_held()) {
            // B revokes only the transient drag. The independent scrub worker
            // still belongs to the previously committed cursor/key. Preserve
            // that result while draining this input batch and old release.
            self.trim_child_return_edge = true;
            return true;
        }
        if let Some(trim) = self.trim.take() {
            self.trim_child_return_edge = true;
            self.trim_review=None;
            self.trim_scrub=None;
            self.step = 0;
            self.page_step = 0;
            self.select_index = None;
            if !self.schedule_asset_return(){self.pending_focus=Some(trim.return_focus);}
            return true;
        }
        if let Some(confirm) = self.confirm.take() {
            self.step = 0;
            self.page_step = 0;
            self.select_index = None;
            self.pending_focus = Some(confirm.return_focus);
            return true;
        }
        if self.fullscreen {
            self.leave_fullscreen();
            return true;
        }
        false
    }

    fn media_modal_open(&self) -> bool {
        self.has_open_confirm()
            || self.filter_dropdown_open
            || self.steam_overlay.is_some()
            || self.pending_playback.is_some()
            || self.local_player.is_some()
    }

    fn selection_ready(&self, same_scope: bool) -> bool {
        same_scope && !self.asset_return_pending && self.pending.is_none() && !self.media_modal_open()
    }

    // An unrelated passive scan does not retire an admitted trim. The terminal
    // must still prove the same visit, current source and one-shot job.
    fn trim_terminal_focus_ready(&self, same_scope: bool) -> bool {
        same_scope
            && !self.asset_return_pending
            && !self.media_modal_open()
            && self.select_index.is_none()
            && self.step == 0
            && self.page_step == 0
    }

    pub(in crate::bigpicture) fn can_switch_tabs(&self) -> bool {
        self.storage_visit.is_none() && !self.asset_return_pending && self.steam_shelf_return.is_none()
            && !self.fullscreen && !self.media_modal_open()
    }

    fn shoulder_tab(&self, left: bool, right: bool) -> Option<MediaTab> {
        if self.can_switch_tabs() { self.tab.shoulder(left, right) } else { None }
    }

    fn browse_tab_edge(&self, focus: &mut super::super::focus::Focus,
        browse: bool, same: bool, left: bool, right: bool) -> Option<MediaTab>
    {
        let target = if browse && same { self.shoulder_tab(left, right) } else { None };
        if target.is_some() { focus.take_press(); }
        target
    }

    /// Only the actual single-image viewer owns horizontal page turns. All other
    /// rows, including Steam tiles and tabs, are left to the normal focus graph.
    pub(in crate::bigpicture) fn step_carousel(&mut self, delta: i8, focused: Option<Id>, steam: bool) -> bool {
        if self.cloud_fullscreen.is_some() { return delta != 0; }
        let count = self.album.as_ref().map_or(0, |album| album.names.len());
        if !carousel_owns_arrow(delta, count, self.media_modal_open(), self.fullscreen,
                                steam, focused == Some(shot_focus_id())) {
            return false;
        }
        if self.fullscreen {
            self.fullscreen_view.reset();
        }
        self.step = delta;
        true
    }

    /// Returns `true` while a Delete/Share confirmation or Clip Trim modal is open.
    pub(crate) fn has_open_confirm(&self) -> bool {
        self.confirm.is_some() || self.trim.is_some() || self.crop.is_some() || self.clip_export.is_some()
    }

    fn take_carousel_steps(&mut self) -> (i8, i8, Option<usize>) {
        if self.media_modal_open() {
            self.step = 0;
            self.page_step = 0;
            self.select_index = None;
            return (0, 0, None);
        }
        (
            std::mem::take(&mut self.step),
            std::mem::take(&mut self.page_step),
            self.select_index.take(),
        )
    }

    fn begin_confirm(&mut self, focus: &mut super::super::focus::Focus, state: ConfirmState) {
        self.trim_focus_job = None;
        self.confirm = Some(state);
        self.d01_instance = next_media_d01_instance();
        self.d01_keys = MediaD01KeyFence::default();
        self.step = 0;
        self.page_step = 0;
        self.select_index = None;
        // Cancel is always the default focused button on confirmation prompts.
        self.pending_focus = Some(confirm_cancel_id());
        restore_focus(focus, confirm_cancel_id());
    }

    fn cancel_confirm(&mut self, focus: &mut super::super::focus::Focus) {
        self.step = 0;
        self.page_step = 0;
        self.select_index = None;
        let target = self.confirm.take().map_or_else(shot_focus_id, |c| c.return_focus);
        self.pending_focus = Some(target);
        restore_focus(focus, target);
    }

    fn remember_asset_return(&mut self,login:u64,visit:u64){
        self.remember_asset_return_with_scan(login, visit, false);
    }

    fn remember_asset_return_with_scan(&mut self, login: u64, visit: u64, deleted: bool) {
        self.asset_return_pending = false;
        self.steam_shelf_return = None;
        self.asset_return=(||{
            let album=self.album.as_ref()?;
            let stamp = album.inspected.or_else(|| deleted.then(||
                album.thumb_stamps.get(album.at).copied().flatten()).flatten())?;
            let tile = album.tile_focus_id(album.at);
            // Options can prepare a different item after its opener was painted.
            // Use the actual opener's pose, never the preceding selection's.
            let anchor_fraction = self.steam_shelf_anchor.into_iter().chain(self.steam_shelf_focus_anchor)
                .find_map(|(id, y)| (id == tile).then_some(y));
            Some(MediaAssetReturn{scope:self.scope.clone()?,login,visit,
                path:album.entry_path(album.at)?,stamp,index:album.at,
                offset:self.steam_grid_offset,anchor_fraction})
        })();
    }

    fn schedule_asset_return(&mut self)->bool{
        if self.asset_return.is_none(){return false;}
        self.asset_return_pending=true;
        self.pending=None;
        self.pending_focus=None;
        self.refresh=true;
        self.step=0;self.page_step=0;self.select_index=None;
        self.d01_cancel_edge=true;
        true
    }

    fn schedule_player_asset_return(&mut self) -> bool {
        if self.asset_return.is_none() { return false; }
        // A player return changes navigation only. An older recording/trim
        // publication or Delete refocus must not override this opened asset.
        // The operation and its separate terminal receipt are not changed.
        self.retire_trim_navigation();
        self.pending_focus_clip = None;
        self.focus_after_delete = false;
        self.recording_arrival = None;
        self.pending_recording_focus = false;
        self.pending_passive_scan = false;
        self.schedule_asset_return()
    }

    fn finish_steam_asset_return(&mut self, anchor: MediaAssetReturn, tile: Option<Id>) {
        self.steam_grid_offset = anchor.offset;
        self.steam_grid_focus = None;
        self.steam_shelf_focus_origin = None;
        self.pending_focus = None;
        self.steam_shelf_return = Some(MediaShelfReturn {
            tile,
            fraction: anchor.anchor_fraction,
            visit: Some(anchor.visit),
        });
    }

    fn retire_trim_navigation(&mut self) {
        self.trim_focus_job = None;
        if self.pending_trim_stamp.take().is_some() {
            self.pending_focus_clip = None;
        }
        // Publication has its own verified terminal receipt. Cancelling the
        // one-shot gallery scan never cancels or rolls back a saved clip.
        if std::mem::take(&mut self.pending_trim_focus) {
            self.pending = None;
            self.refresh = true;
        }
    }

    fn take_trim_focus_job(&mut self, job_id: u64) -> bool {
        if self.trim_focus_job != Some(job_id) { return false; }
        self.trim_focus_job = None;
        true
    }

    fn begin_trim(&mut self, focus: &mut super::super::focus::Focus, mut state: TrimModalState) {
        self.trim_focus_job = None;
        // Confirmed failed export may reopen an older cloned draft. Only its
        // exact range/source is retained, never input or endpoint presentation.
        state.draft_instance = next_media_d01_instance();
        state.scrub_serial = None;
        self.trim_scrub = None;
        state.prepare_motion_preview();
        self.trim = Some(state);
        self.trim_review=None;
        self.trim_body_offset = 0.0;
        self.trim_body_geometry = None;
        self.trim_body_nav.clear();
        self.step = 0;
        self.page_step = 0;
        self.select_index = None;
        // Cancel is always the default focused button on clip trim modals.
        self.pending_focus = Some(trim_cancel_id());
        restore_focus(focus, trim_cancel_id());
    }

    fn retire_trim_modal(&mut self, focus: &mut super::super::focus::Focus) -> Id {
        self.trim_focus_job = None;
        self.trim_child_return_edge = true;
        focus.take_press();
        self.step = 0;
        self.page_step = 0;
        self.select_index = None;
        self.trim_review = None;
        self.trim_scrub = None;
        self.trim_body_offset = 0.0;
        self.trim_body_geometry = None;
        self.trim_body_nav.clear();
        self.trim.take().map_or_else(shot_focus_id, |t| t.return_focus)
    }

    fn finish_trim_submission(&mut self, focus: &mut super::super::focus::Focus, job_id: u64) {
        let target = self.retire_trim_modal(focus);
        // Submission is not Back. Keep the still-selected source instead of
        // asking a return scan to hide it from a fast failure receipt. A
        // verified publication schedules its own output refresh.
        self.asset_return = None;
        self.asset_return_pending = false;
        self.steam_shelf_return = None;
        self.trim_focus_job = Some(job_id);
        self.pending_focus = Some(target);
        restore_focus(focus, target);
    }

    fn cancel_trim(&mut self, focus: &mut super::super::focus::Focus) {
        let target = self.retire_trim_modal(focus);
        if self.schedule_asset_return(){
            restore_focus(focus,shot_focus_id());
        }else{
            self.pending_focus=Some(target);
            restore_focus(focus,target);
        }
    }


    // At most one actual endpoint OR cursor worker owns the pre-existing
    // process lease. There is no FIFO of drag positions: only the latest
    // committed cursor can be admitted once cancellation has drained.
    // Returns true while that cursor is waiting for a real receipt.
    fn poll_trim_scrub(&mut self, app: &SteamApp, ctx: &egui::Context,
        current: Option<TrimScrubKey>, hold: bool) -> bool
    {
        retire_other_scrub(&mut self.trim_scrub, current.as_ref());
        let Some(key) = current else { return false; };
        if hold {
            if matches!(self.trim_scrub, Some(TrimScrubReview::Pending(_))) {
                self.trim_scrub = None;
            }
            return true;
        }
        // The caller has just verified the visible source. Repeat the stamp
        // proof at receipt conversion/worker open, not for every idle poll.
        if let Some(TrimScrubReview::Pending(p)) = self.trim_scrub.as_mut() {
            let result = match p.receiver.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return true,
                Err(oneshot::error::TryRecvError::Closed) => None,
                Ok(result) => result.ok(),
            };
            self.trim_scrub = Some(match result {
                Some((image, pts_us)) if key.source.current() => TrimScrubReview::Ready {
                    key, pts_us, image: ctx.load_texture("trim-cursor-frame", image, egui::TextureOptions::LINEAR),
                },
                _ => TrimScrubReview::Failed { key },
            });
            ctx.request_repaint();
            return false;
        }
        if self.trim_scrub.is_some() { return false; }
        // Retire a slow old endpoint decode before waiting for its lease.
        // A ready endpoint pair remains available and cannot be credited by
        // this different cursor seek.
        if matches!(self.trim_review, Some(TrimReview::Pending(_))) {
            self.trim_review = None;
        }
        let Some(lease) = PlayerLease::take(&TRIM_PREVIEW_BUSY) else {
            ctx.request_repaint_after(Duration::from_millis(35));
            return true;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_key = key.clone();
        let wake = ctx.clone();
        let (tx, receiver) = oneshot::channel();
        self.trim_scrub = Some(TrimScrubReview::Pending(PendingTrimScrub { key, cancel, receiver }));
        app._rt.spawn_blocking(move || {
            let result = (|| {
                let live = || !worker_cancel.load(Ordering::Acquire) && !tx.is_closed();
                if !live() { return Err(t!("This video can't be played")); }
                let ffmpeg = recording::ffmpeg_binary().ok_or(t!("Clip export requires ffmpeg"))?;
                let input = pinned_trim_source(&worker_key.source)?;
                let ends = recording::trim_preview_endpoints(&input, worker_key.source.range, &live)
                    .ok_or(t!("This video can't be played"))?;
                let (ordinal, pts_us) = ends[usize::from(worker_key.last)];
                if !live() { return Err(t!("This video can't be played")); }
                let image = seek_trim_frame(&worker_key.source, &ffmpeg, ordinal, &worker_cancel)?;
                if !live() { return Err(t!("This video can't be played")); }
                Ok((image, pts_us))
            })();
            drop(lease);
            if !worker_cancel.load(Ordering::Acquire) { let _ = tx.send(result); }
            wake.request_repaint();
        });
        true
    }

    fn poll_trim_review(&mut self, app:&SteamApp, ctx:&egui::Context) {
        let Some(key)=self.trim.as_ref().and_then(TrimModalState::review_key) else {
            self.trim_review=None;return;
        };
        if !key.current() {
            self.trim_review=Some(TrimReview::Failed{key,message:t!("Clip source changed before export")});
            if let Some(trim)=self.trim.as_mut(){trim.reviewed=false;}
            return;
        }
        if self.trim_review.as_ref().is_some_and(|r| r.key()!=&key) {
            self.trim_review=None; // cancel owned old seek child/receiver
            if let Some(trim)=self.trim.as_mut(){trim.reviewed=false;}
        }
        if let Some(TrimReview::Pending(pending))=self.trim_review.as_mut() {
            let outcome=match pending.receiver.try_recv() {
                Err(oneshot::error::TryRecvError::Empty)=>return,
                Ok(v)=>v,
                Err(oneshot::error::TryRecvError::Closed)=>Err(t!("This video can't be played")),
            };
            self.trim_review=Some(match outcome {
                Ok((a,b,pts_us)) if key.current()=>TrimReview::Ready{key,pts_us,
                    start:ctx.load_texture("trim-start-frame",a,egui::TextureOptions::LINEAR),
                    end:ctx.load_texture("trim-end-frame",b,egui::TextureOptions::LINEAR)},
                Ok(_)=>TrimReview::Failed{key,message:t!("Clip source changed before export")},
                Err(message)=>TrimReview::Failed{key,message},
            });
            ctx.request_repaint();return;
        }
        if self.trim_review.is_some() { return; }
        let Some(lease)=PlayerLease::take(&TRIM_PREVIEW_BUSY) else {
            ctx.request_repaint_after(Duration::from_millis(75));return;
        };
        let cancel=Arc::new(AtomicBool::new(false));
        let worker_cancel=Arc::clone(&cancel);
        let worker_key=key.clone();
        let wake=ctx.clone();
        let (tx,receiver)=oneshot::channel();
        self.trim_review=Some(TrimReview::Pending(PendingTrimReview{key,cancel,receiver}));
        app._rt.spawn_blocking(move||{
            let result=(||{
                if worker_cancel.load(Ordering::Acquire) || tx.is_closed() {
                    return Err(t!("This video can't be played"));
                }
                let ffmpeg=recording::ffmpeg_binary().ok_or(t!("Clip export requires ffmpeg"))?;
                let input=pinned_trim_source(&worker_key)?;
                let [(first,start),(last,end)] = recording::trim_preview_endpoints(&input,worker_key.range,
                    &|| !worker_cancel.load(Ordering::Acquire) && !tx.is_closed())
                    .ok_or(t!("This video can't be played"))?;
                let a=seek_trim_frame(&worker_key,&ffmpeg,first,&worker_cancel)?;
                if tx.is_closed() {return Err(t!("This video can't be played"));}
                let b=seek_trim_frame(&worker_key,&ffmpeg,last,&worker_cancel)?;
                Ok((a,b,[start,end]))
            })();
            drop(lease);
            if !worker_cancel.load(Ordering::Acquire) {let _=tx.send(result);}
            wake.request_repaint();
        });
    }

    fn can_follow_recording_arrival(&self) -> bool {
        !self.shared && self.tab != MediaTab::Screenshots && !self.fullscreen
            && !self.media_modal_open()
            && !self.asset_return_pending && self.steam_shelf_return.is_none()
            && !self.d01_prepare && !self.trim_child_return_edge && self.trim_focus_job.is_none()
            && self.pending_focus_clip.is_none() && !self.focus_after_delete
            && self.step == 0 && self.page_step == 0 && self.select_index.is_none()
            && (self.pending.is_none() || self.pending_passive_scan)
    }

    fn stage_recording_arrival(
        &mut self, arrival: Option<RecordingArrival>, user_input: bool, child_return: bool,
    ) {
        // Delivery still refreshes the index. An explicit gesture or the
        // first paint back from a child owns the selection over passive focus.
        if !user_input && !child_return && self.can_follow_recording_arrival() {
            self.recording_arrival = arrival;
        }
    }

    fn revoke_explicit_replay(&mut self) {
        if let Some(proof) = self.explicit_replay.take() { proof.revoke(); }
        if self.explicit_replay_native.take().is_some() {
            self.replay_destination_failed = true;
        }
    }

    pub(in crate::bigpicture) fn retire_native_replay(&mut self) {
        if self.explicit_replay_native.is_some() {
            self.cancel_recording_focus();
        }
    }

    fn cancel_recording_focus(&mut self) {
        self.recording_arrival = None;
        self.revoke_explicit_replay();
        if self.pending_recording_focus {
            self.pending = None;
            self.pending_recording_focus = false;
            self.pending_passive_scan = false;
            self.refresh = true;
        }
    }

    fn observe_recording_revision(&mut self, revision: u64) -> bool {
        if self.recording_revision == revision { return false; }
        self.recording_revision = revision;
        self.dirty_recording_snapshot();
        true
    }

    fn note_offline_trim(&mut self, view: &TrimVisit, game: AppId) {
        if self.shared || self.storage_visit.is_some() || self.explicit_replay.is_some()
            || self.tab == MediaTab::Screenshots { return; }
        let Some((_, page, _)) = self.scope.as_ref() else { return; };
        if (*page == 0 || *page == game)
            && self.matches_login(view.owner, *page, &view.steam_root, view.login_epoch)
        {
            self.dirty_recording_snapshot();
        }
    }

    fn dirty_recording_snapshot(&mut self) {
        self.viewer_previous = None;
        if self.retire_viewer_preview().is_some() {
            self.viewer_index = None;
            self.texture = None;
            self.refresh = true;
        }
        self.recording_arrival = None;
        self.revoke_explicit_replay();
        if self.tab != MediaTab::Screenshots {
            self.refresh = true;
            // A passive pre-publication snapshot must not become current. Keep
            // a user-owned selection, trim, return, or Options worker intact.
            if self.pending_passive_scan {
                self.pending = None;
                self.pending_passive_scan = false;
                self.pending_recording_focus = false;
            }
        }
    }

    fn observe_recording_receipts(
        &mut self, owner: u64, game: AppId, receipts: &[recording::RecordingSaveReceipt],
    ) -> Option<RecordingArrival> {
        if self.shared || self.scope.as_ref().is_none_or(|(a, g, _)| *a != owner || *g != game) {
            return None;
        }
        // Root still owns delivery. Seed on first entry; the initial owner scan
        // already covers earlier saves. Never seize another user's gallery.
        let mut current = std::collections::HashSet::new();
        let mut newest: Option<RecordingArrival> = None;
        for receipt in receipts {
            let Some(arrival) = RecordingArrival::from_receipt(owner, game, receipt) else { continue; };
            let key = (arrival.scope.account, arrival.scope.app_id, arrival.scope.session, arrival.job_id);
            if !current.insert(key) || !self.recording_receipts_seeded || self.recording_seen.contains(&key) {
                continue;
            }
            if self.tab != MediaTab::Screenshots
                && newest.as_ref().is_none_or(|previous| arrival.job_id > previous.job_id)
            {
                newest = Some(arrival);
            }
        }
        self.recording_seen = current;
        self.recording_receipts_seeded = true;
        self.refresh |= newest.is_some();
        newest
    }

    fn queue_trim_output(&mut self, path: PathBuf, stamp: recording::TrimSourceStamp, game: AppId) {
        if self.shared || self.scope.as_ref().is_none_or(|(_, app, _)| *app != game)
            || !matches_media_tab(&path, self.tab)
            || path.file_name().and_then(|n| local::media_manager::recording_in_scope(n, Some(game))).is_none()
        {
            return;
        }
        // Discard the pre-publication scan, not the original filter/sort or
        // album. The worker rebuilds that same filtered index from disk.
        self.pending = None;
        self.pending_passive_scan = false;
        self.pending_recording_focus = false;
        self.pending_trim_focus = false;
        self.pending_trim_stamp = Some(stamp);
        self.pending_focus_clip = Some(path);
        self.refresh = true;
        self.asset_return = None;
        self.asset_return_pending = false;
        self.steam_shelf_return = None;
    }

    fn reveal_trim_output(&mut self, tile: Id) {
        self.reveal_trim_return(Some(tile));
    }

    fn trim_selection_absent(&self) -> bool {
        self.shot_error == Some(ShotError::Missing)
            && self.album.as_ref().is_none_or(|a| a.at == usize::MAX
                && a.inspected.is_none() && a.selected_id.is_none())
    }

    fn reveal_trim_return(&mut self, tile: Option<Id>) {
        self.pending_focus = None;
        self.steam_grid_focus = None;
        self.steam_shelf_focus_origin = None;
        self.steam_shelf_focus_anchor = None;
        if tile.is_none() { self.steam_shelf_anchor = None; }
        self.steam_shelf_return = self.preview_visit.filter(|&visit| visit != 0).map(|visit|
            MediaShelfReturn { tile, fraction: None, visit: Some(visit) });
    }

    fn start_playback(&mut self, origin: Id, source: PathBuf, f: &mut Frame, ctx: &egui::Context, view_epoch:u64) {
        if self.local_player.is_some() {return;}
        match player::Session::open(self,f.app,ctx,source,origin,view_epoch) {
            Ok(session) => self.local_player = Some(session),
            Err(reason) => { f.app.toast(f.now,reason,""); ctx.request_repaint(); return; }
        }
        self.trim_focus_job = None;
        if is_steam_skin(ctx) {
            self.remember_asset_return(f.app.state.launch_epoch,view_epoch);
        }
        ctx.request_repaint();
    }

    fn playback_target(&self, play: &PendingPlayback) -> (Id, Option<usize>) {
        let Some(path) = play.tile_source.as_deref() else { return (play.origin, None); };
        let index = self.album.as_ref().and_then(|a| (0..a.names.len())
            .find(|&i| a.entry_path(i).as_deref() == Some(path)));
        // An index alone can now denote another file. Never focus its row
        // on the user's behalf if the original clip has disappeared.
        let control = play.origin == shot_focus_id() || play.origin == clip_play_action_id();
        (index.map(|i| if control { play.origin } else { steam_tile_id(i) })
            .unwrap_or_else(|| control_id(4)), index)
    }

    fn finish_playback(&mut self) -> Option<(Id, Option<&'static str>)> {
        let result = match self.pending_playback.as_mut()?.result.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => Err(t!("Clip playback worker stopped unexpectedly")),
            Ok(result) => result,
        };
        let play = self.pending_playback.take()?;
        let (target, index) = self.playback_target(&play);
        if let Some(index) = index && self.album.as_ref().is_some_and(|a| a.at != index) {
            self.select_index = Some(index);
        }
        self.pending_focus = Some(target);
        let notice = if play.cancel.load(Ordering::Acquire) { None } else { result.err() };
        Some((target, notice))
    }

    fn cancel_playback(&mut self) -> bool {
        if let Some(play)=&mut self.local_player {play.close(); return true;}
        let Some(play) = &self.pending_playback else { return false; };
        // Keep the receiver until the child has really stopped; a second A cannot overlap it.
        play.cancel.store(true, Ordering::Release);
        self.pending_focus = Some(self.playback_target(play).0);
        true
    }

    fn apply_pending_focus(&mut self, focus: &mut super::super::focus::Focus) {
        if self.d01_cancel_edge || self.trim_child_return_edge || self.asset_return_pending || self.steam_shelf_return.is_some() {
            focus.take_press();
        }
        if let Some(target) = self.pending_focus.take() {
            restore_focus(focus, target);
        }
    }

    // Ordinary navigation retires all write authority. Keep only one
    // already-claimed, unread receipt; account reset still drops everything.
    pub(in crate::bigpicture) fn retire_for_page_navigation(&mut self) {
        clip_export::retire_modal(self);
        let clip_receipt = self.clip_receipt.take().filter(|r| r.carry(Instant::now()));
        *self = Self { clip_receipt, ..Default::default() };
    }

    fn reset_for_scope_change(&mut self, focus: &mut super::super::focus::Focus) {
        self.viewer_previous = None;
        self.retire_viewer_preview();
        self.viewer_index = None;
        let was_modal = self.fullscreen
            || self.confirm.is_some()
            || self.crop.is_some()
            || self.clip_export.is_some()
            || self.trim.is_some()
            || self.steam_overlay.is_some();
        self.fullscreen = false;
        self.fullscreen_view.reset();
        self.cloud_projection.clear();
        self.cloud_fullscreen = None;
        self.steam_cloud_return = None;
        self.filter_dropdown_open = false;
        self.forget_steam_overlay();
        self.d01_cancel_edge = false;
        self.focus_before_fullscreen = None;
        self.pending_focus = None;
        self.trim_focus_job = None;
        self.trim_child_return_edge = false;
        self.asset_return=None;self.asset_return_pending=false;self.steam_shelf_return=None;
        self.steam_shelf_anchor = None;
        self.steam_shelf_focus_anchor = None;
        self.steam_shelf_focus_origin = None;
        self.steam_grid_window = None;
        self.steam_grid_geometry = None;
        self.steam_grid_focus = None;
        self.steam_shelf_signature = None;
        self.steam_shelf_pointer_fence = false;
        self.confirm = None;
        self.crop = None;
        clip_export::retire_modal(self);
        self.trim = None;
        self.trim_review=None;
        self.trim_scrub=None;
        self.trim_body_offset = 0.0;
        self.trim_body_geometry = None;
        self.trim_body_nav.clear();
        self.pending_focus_clip = None;
        self.pending_trim_stamp = None;
        self.recording_revision = 0;
        self.recording_history_revision = None;
        self.recording_arrival = None;
        self.revoke_explicit_replay();
        self.pending = None;
        self.pending_passive_scan = false;
        self.pending_recording_focus = false;
        self.pending_trim_focus = false;
        self.album = None;
        self.page_paint = None;
        self.texture = None;
        self.card_thumbs = Default::default();
        self.shot_thumb_versions = Default::default();
        self.recording_seen.clear();
        self.recording_receipts_seeded = false;
        // Dropping the playback guard cancels the old scope without focusing its stale row.
        self.pending_playback = None;
        // Keep a cancelled local session until its real workers have joined,
        // including when the login/game changes. Never restore the old focus.
        if let Some(player) = &mut self.local_player { player.close(); }
        self.select_index = None;
        if was_modal
            || focus.current.is_some_and(|id| {
                is_fullscreen_control_id(id)
                    || id == confirm_cancel_id()
                    || id == confirm_ok_id(ConfirmKind::Delete)
                    || id == confirm_ok_id(ConfirmKind::Share)
                    || id == trim_cancel_id()
                    || id == trim_export_id()
                    || id == trim_retry_id()
                    || ["point-dec", "point-inc", "set-start", "set-end", "preview-selection", "job-prev", "job-next", "job-check"]
                        .into_iter().any(|kind| id == trim_control_id(kind))
                    || id == trim_start_dec_id()
                    || id == trim_start_inc_id()
                    || id == trim_end_dec_id()
                    || id == trim_end_inc_id()
                    || id == control_id(2)
                    || id == control_id(3)
                    || id == clip_trim_action_id()
                    || id == clip_play_action_id()
            })
        {
            restore_focus(focus, shot_focus_id());
        }
    }

    fn viewer_scope(&self, steam: bool) -> Option<ViewerScope> {
        if !steam || self.scope_login_epoch == 0 { return None; }
        let (owner, game, root) = self.scope.as_ref()?;
        if *owner as u32 == 0 { return None; }
        Some(ViewerScope {
            owner: *owner, game: *game, root: root.clone(), login: self.scope_login_epoch,
            visit: self.preview_visit.filter(|&visit| visit != 0)?,
            shared: self.shared, sort: self.sort, tab: self.tab, publication: self.recording_revision,
        })
    }

    fn retire_viewer_preview(&mut self) -> Option<PendingViewer> {
        let intent = self.pending_viewer.take()?;
        // Dropping this receiver revokes both queued and running reads. The
        // blocking worker still owns the sole permit until actually stopped.
        self.pending = None;
        self.pending_passive_scan = false;
        self.pending_recording_focus = false;
        self.pending_trim_focus = false;
        Some(intent)
    }

    fn install_adjacent(&mut self, ctx: &egui::Context, item: ViewerItem,
        preview: AdjacentPreview) -> bool
    {
        let Some(album) = self.album.as_mut() else { return false; };
        let Some(index) = self.viewer_index.as_ref() else { return false; };
        if !item.matches_album(album) || !item.current() { return false; }
        let decoded = match preview {
            AdjacentPreview::Cached => {
                let Some(old) = self.viewer_previous.take()
                    .filter(|old| old.matches(&index.scope, &item, ctx)) else { return false; };
                Ok((Some(old.texture), item.key.stamp, None))
            }
            AdjacentPreview::Decoded(result) => {
                // Retire the old neighbor before allocating the incoming
                // texture: only current plus one neighbor remain held.
                self.viewer_previous = None;
                result.map(|(image, stamp, duration)|
                    (image.map(|im| ctx.load_texture("local-shot", im, egui::TextureOptions::LINEAR)), stamp, duration))
            }
        };
        // The previous displayed image must itself still have its exact
        // live witness. Never retain an error, clip, disjoint jump or old scope.
        self.viewer_previous = if matches!(&decoded, Ok((Some(_), _, _)))
            && item.cache_key(&index.scope).is_some()
            && ctx.viewport_id() == egui::ViewportId::ROOT
            && viewer_cache_neighbors(album.at, item.index, album.names.len())
            && self.shot_error.is_none()
        {
            index.item(album, album.at).and_then(|shown| {
                let key = shown.cache_key(&index.scope)?;
                if album.inspected != Some(shown.key.stamp)
                    || album.selected_id != Some(FileIdentity(shown.key.stamp.0, shown.key.stamp.1))
                    || !shown.current() { return None; }
                let texture = self.texture.as_ref()?;
                let size = texture.size();
                if size.contains(&0) || size[0] > 1920 || size[1] > 1200 {
                    return None;
                }
                Some(ViewerCachedTexture { key, ctx: ctx.clone(), texture: texture.clone() })
            })
        } else { None };
        album.at = item.index;
        album.label = display_name(&album.names, album.at);
        album.inspected = None;
        album.selected_id = None;
        self.page_paint = None;
        self.failed = false;
        match decoded {
            Ok((image, stamp, duration)) => {
                album.inspected = Some(stamp);
                album.selected_id = Some(FileIdentity(stamp.0, stamp.1));
                album.sizes[album.at] = stamp.2;
                album.durations[album.at] = duration;
                self.shot_error = None;
                self.texture = image;
            }
            Err(error) => {
                self.shot_error = Some(error);
                self.texture = None;
            }
        }
        ctx.request_repaint();
        true
    }

    fn update(
        &mut self,
        app: &SteamApp,
        ctx: &egui::Context,
        id: AppId,
        toggle: bool,
        cycle_sort: bool,
        set_tab: Option<MediaTab>,
    ) {
        let owner = app.state.steam_id;
        let root = &app.local.steam_root;
        if app.demo || app.state.phase != client::state::Phase::LoggedIn || owner as u32 == 0 {
            self.revoke_explicit_replay();
            *self = Self { failed: true, replay_destination_failed: self.replay_destination_failed, ..Default::default() };
            return;
        }
        let fresh = !self.same_scope(app, id);
        // The visible index is not an asynchronous selection ticket. Freeze
        // its qualified path and stamp before installing any worker reply.
        let steam = is_steam_skin(ctx);
        let selected_origin = self.select_index.and_then(|index|
            self.album.as_ref().and_then(|album| MediaD01Origin::capture(album, index)));
        if self.explicit_replay.as_ref().is_some_and(|proof| !proof.live()) {
            self.replay_destination_failed = true;
        }
        if fresh || toggle || cycle_sort || set_tab.is_some_and(|tab| tab != self.tab)
            || self.replay_destination_failed || !self.can_follow_recording_arrival()
        {
            self.cancel_recording_focus();
        }
        if self.replay_destination_failed {
            // Do not replace a revoked explicit native receipt with an
            // ordinary album scan or other item's image.
            self.viewer_previous = None;
            self.pending = None;
            return;
        }
        // Retire before a pending scan's early return: picking A, then B,
        // then A again cannot reuse the old job or its output-focus scan.
        if toggle || cycle_sort || set_tab.is_some_and(|tab| tab != self.tab)
            || self.step != 0 || self.page_step != 0 || self.select_index.is_some()
        {
            self.retire_trim_navigation();
        }
        // Keep the modal's original item stable, including against an album reply
        // already in flight when it opened. Account/game changes must still retire it.
        if !fresh && self.has_open_confirm() {
            self.viewer_previous = None;
            self.retire_trim_navigation();
            if self.pending.take().is_some() { self.refresh = true; }
            self.step = 0;
            self.page_step = 0;
            self.select_index = None;
            return;
        }
        let switch = can_choose_shared_source(id) && toggle && !fresh;
        if fresh || switch {
            let keep_view_mode = switch
                || (self.scope_login_epoch == app.state.launch_epoch
                    && self.scope.as_ref().is_some_and(|(o, _, r)| *o == owner && r == root));
            // Drop the previous receiver, directory, texture, preview and confirm state together.
            *self = Self {
                clip_receipt: self.clip_receipt.take().filter(|r| r.session(owner, app.state.launch_epoch, root, Instant::now())),
                scope: Some((owner, id, root.clone())),
                scope_login_epoch: app.state.launch_epoch,
                preview_visit: self.preview_visit,
                recording_revision: app.recording_ui.media_revision(owner, id),
                shared: shared_after_change(self.shared, fresh, toggle),
                tab: if fresh { MediaTab::default() } else { self.tab },
                sort: if fresh { SortOrder::default() } else { self.sort },
                view_mode: if keep_view_mode { self.view_mode } else { Default::default() },
                ..Default::default()
            };
        }
        let mut tab_changed = false;
        if let Some(next_tab) = set_tab
            && !fresh
            && !switch
            && next_tab != self.tab
        {
            self.cancel_playback();
            self.tab = next_tab;
            self.confirm = None;
            self.trim = None;
            self.trim_review=None;
            self.trim_scrub=None;
            self.fullscreen = false;
            self.fullscreen_view.reset();
            self.cloud_fullscreen = None;
            self.steam_cloud_return = None;
            self.texture = None;
            self.shot_error = None;
            tab_changed = true;
        }
        let mut sort_changed = false;
        if cycle_sort && !fresh && !switch {
            self.cycle_shelf_sort();
            self.confirm = None;
            self.trim = None;
            self.trim_review=None;
            self.trim_scrub=None;
            sort_changed = true;
        }
        if tab_changed || sort_changed {
            self.retire_viewer_preview();
            self.viewer_index = None;
            self.cloud_projection.clear();
            // A prior scan must not override a more recent controller choice.
            self.pending = None;
            self.pending_focus_clip = None;
            self.pending_passive_scan = false;
            self.pending_recording_focus = false;
            self.pending_d01_refresh = None;
            self.step = 0;
            self.page_step = 0;
            self.select_index = None;
            self.asset_return=None;self.asset_return_pending=false;self.steam_shelf_return=None;
            self.steam_shelf_anchor = None;
            self.steam_shelf_focus_anchor = None;
            self.steam_shelf_focus_origin = None;
        }
        let shared = self.shared;
        let tab = self.tab;
        let order = self.sort;
        let front = steam && self.fullscreen && self.cloud_fullscreen.is_none() && !self.media_modal_open();
        let current_viewer_scope = if front && (self.pending_viewer.is_some() || self.viewer_previous.is_some()) {
            self.viewer_scope(steam)
        } else { None };
        if self.refresh || self.viewer_previous.as_ref().is_some_and(|old|
            Some(&old.key.scope) != current_viewer_scope.as_ref()
                || !Arc::ptr_eq(&old.ctx.tex_manager(), &ctx.tex_manager())
                || ctx.viewport_id() != egui::ViewportId::ROOT) {
            self.viewer_previous = None;
        }
        let front_scope = if self.pending_viewer.is_some() { current_viewer_scope } else { None };
        let mut previous_intent = None;
        if self.pending.is_none() {
            self.pending_viewer = None;
        }
        if let Some(owned) = &self.pending_viewer {
            let same = front_scope.as_ref() == Some(&owned.scope);
            if !same || self.refresh || self.step != 0 || self.page_step != 0 || self.select_index.is_some() {
                let retired = self.retire_viewer_preview();
                previous_intent = retired.filter(|_| same).and_then(|p| p.destination);
                if self.refresh || !same {
                    self.texture = None;
                    self.viewer_index = None;
                    self.viewer_previous = None;
                }
            }
        }
        let mut force_rescan = false;
        let delivery = self.pending.as_mut().map(oneshot::Receiver::try_recv);
        let scan = match delivery {
            Some(Err(oneshot::error::TryRecvError::Empty)) => return,
            Some(Ok(Reply::Scan(result, proof))) => Some((result, proof)),
            Some(Ok(Reply::Adjacent(item, decoded))) => {
                self.pending = None;
                let intent = self.pending_viewer.take();
                let exact = intent.as_ref().is_some_and(|p| Some(&p.scope) == front_scope.as_ref()
                    && p.destination.as_ref().is_some_and(|d| d.index == item.index))
                    && self.viewer_index.as_ref().is_some_and(|index| Some(&index.scope) == front_scope.as_ref());
                if exact && self.install_adjacent(ctx, item, decoded) { return; }
                // A late metadata/authorization change is a real refresh;
                // don't present the completion or adopt a same-name replacement.
                previous_intent = intent.and_then(|p| p.destination);
                self.viewer_index = None;
                self.viewer_previous = None;
                self.texture = None;
                self.refresh = true;
                force_rescan = true;
                None
            }
            Some(Err(oneshot::error::TryRecvError::Closed)) =>
                Some((Err(std::io::ErrorKind::Interrupted.into()), None)),
            None => None,
        };
        if let Some((result, proof)) = scan {
            // A rescan may reorder rows or replace the directory witnesses.
            // Only the ordinary scan result can earn a fresh shown texture.
            self.viewer_previous = None;
            self.pending_viewer = None;
            self.viewer_index = proof.filter(|index| Some(&index.scope) == self.viewer_scope(steam).as_ref());
            match result {
                Ok(Some((mut album, mut image, mut focus_new_clip))) => {
                    // A real receipt can outlive its pathname. Rejoin at the
                    // single delivery edge too, before scheduling output focus.
                    if self.pending_trim_focus && (focus_new_clip || album.inspected.is_some())
                        && !album.publication_clip_current()
                    {
                        // Output or fallback changed after the worker prepared
                        // it. Do not transfer its image or focus to a namesake.
                        let recovered = self.album.as_ref()
                            .is_some_and(|prior| album.recover_trim_origin_from(prior));
                        if !recovered { album.clear_trim_selection(); }
                        image = Some(if recovered { Ok(None) } else { Err(ShotError::Missing) });
                        focus_new_clip = false;
                        self.refresh = true;
                    } else if focus_new_clip && self.pending_recording_focus
                        && !album.publication_clip_current()
                    {
                        album.inspected = None;
                        album.selected_id = None;
                        image = Some(Err(ShotError::Missing));
                        focus_new_clip = false;
                        self.refresh = true;
                    }
                    if image.is_some() && album.current_kind() == Some(MediaKind::Screenshot)
                        && !album.current_screenshot_preview()
                    {
                        album.inspected = None;
                        album.selected_id = None;
                        image = Some(Err(ShotError::Missing));
                        focus_new_clip = false;
                    }
                    if !explicit_replay_delivery_admitted(self.explicit_replay.is_some(), focus_new_clip,
                        self.explicit_replay.as_ref().is_some_and(|proof| proof.live()))
                    {
                        self.replay_destination_failed = true;
                        self.revoke_explicit_replay();
                        self.pending = None;
                        self.pending_recording_focus = false;
                        self.pending_passive_scan = false;
                        ctx.request_repaint();
                        return;
                    }
                    let returned=if self.asset_return_pending{
                        self.asset_return_pending=false;self.asset_return.take()
                    }else{None};
                    if let Some(anchor)=returned{
                        let tile = (focus_new_clip && album.inspected.is_some() && !album.names.is_empty())
                            .then(|| album.tile_focus_id(album.at));
                        self.finish_steam_asset_return(anchor, tile);
                    }else if (focus_new_clip || self.pending_trim_focus)
                        && !tab_changed && !sort_changed && self.step == 0
                        && self.page_step == 0 && self.select_index.is_none()
                        && !self.fullscreen && !self.filter_dropdown_open
                        && self.steam_overlay.is_none()
                        && self.confirm.is_none() && self.trim.is_none()
                    {
                        if self.pending_trim_focus {
                            // Exactly one reviewed output OR exact original.
                            // Without either, the shelf return is deliberately
                            // neutral, not the first/nearest scanned item.
                            let tile = album.publication_clip_current()
                                .then(|| album.tile_focus_id(album.at));
                            if tile.is_none() {
                                // A final delivery-edge revocation also retires
                                // the cursor/image, not just the focus plan.
                                album.clear_trim_selection();
                                image = Some(Err(ShotError::Missing));
                            }
                            if is_steam_skin(ctx) {
                                if let Some(tile) = tile {
                                    self.reveal_trim_output(tile);
                                } else {
                                    self.reveal_trim_return(None);
                                }
                            } else {
                                self.pending_focus = Some(if tile.is_some() {
                                    shot_focus_id()
                                } else { control_id(0) });
                            }
                        } else {
                            if self.pending_recording_focus && is_steam_skin(ctx) {
                                self.steam_grid_focus = None;
                                self.steam_shelf_return = Some(MediaShelfReturn {
                                    tile: Some(album.tile_focus_id(album.at)),
                                    fraction: None,
                                    visit: self.preview_visit.filter(|&visit| visit != 0),
                                });
                            }
                            self.pending_focus = Some(if album.names.is_empty() {
                                if is_steam_skin(ctx) { shot_focus_id() } else { control_id(0) }
                            } else if is_steam_skin(ctx) {
                                album.tile_focus_id(album.at)
                            } else {
                                shot_focus_id()
                            });
                        }
                    }
                    self.failed = false;
                    self.page_paint = None;
                    // A new scan may restore access to an unchanged file. Keep real, matching textures.
                    self.card_thumbs.after_scan();
                    self.album_sort = order;
                    self.album = Some(album);
                    match image {
                        Some(Ok(Some(im))) => {
                            self.shot_error = None;
                            self.texture = Some(ctx.load_texture("local-shot", im, egui::TextureOptions::LINEAR));
                        }
                        Some(Ok(None)) => {
                            self.shot_error = None;
                            self.texture = None;
                        }
                        Some(Err(err)) => {
                            self.shot_error = Some(err);
                            self.texture = None;
                        }
                        None => {
                            self.shot_error = None;
                            self.texture = None;
                        }
                    }
                }
                Ok(None) => {
                    let missing_trim = self.pending_trim_focus || self.trim_selection_absent();
                    if self.pending_trim_focus && !tab_changed && !sort_changed
                        && self.step == 0 && self.page_step == 0 && self.select_index.is_none()
                    {
                        if is_steam_skin(ctx) { self.reveal_trim_return(None); }
                        else { self.pending_focus = Some(control_id(0)); }
                    }
                    if self.asset_return_pending{
                        self.asset_return_pending = false;
                        if let Some(anchor) = self.asset_return.take() {
                            self.finish_steam_asset_return(anchor, None);
                        }
                        self.d01_cancel_edge = true;
                    }
                    self.publish_empty_scan(false, missing_trim);
                }
                _ => {
                    let missing_trim = self.pending_trim_focus || self.trim_selection_absent();
                    if self.pending_trim_focus && !tab_changed && !sort_changed
                        && self.step == 0 && self.page_step == 0 && self.select_index.is_none()
                    {
                        if is_steam_skin(ctx) { self.reveal_trim_return(None); }
                        else { self.pending_focus = Some(control_id(0)); }
                    }
                    if self.asset_return_pending{
                        self.asset_return_pending = false;
                        if let Some(anchor) = self.asset_return.take() {
                            self.finish_steam_asset_return(anchor, None);
                        }
                        self.d01_cancel_edge = true;
                    }
                    self.publish_empty_scan(true, missing_trim);
                }
            }
            // Worker wake caused this frame; update runs after painting. Repaint the installed
            // snapshot/texture once, rather than polling an unchanged grid or fullscreen preview.
            self.pending = None;
            self.pending_passive_scan = false;
            self.pending_recording_focus = false;
            self.pending_trim_focus = false;
            // A native explicit arrival is one-shot. Only an already
            // installed, exact publication may turn into ordinary Gallery.
            if let Some(proof) = self.explicit_replay.as_ref() {
                if self.shot_error.is_none() && self.album.as_ref().is_some_and(Album::publication_clip_current)
                    && proof.live() {
                    self.explicit_replay_native = None;
                } else {
                    self.replay_destination_failed = true;
                }
            }
            self.revoke_explicit_replay();
            self.pending_d01_refresh = None;
            ctx.request_repaint();
        }
        let (step, page_step, select_index) = self.take_carousel_steps();
        if step != 0 || page_step != 0 || select_index.is_some() {
            self.fullscreen_view.reset();
            let cue = if page_step != 0 {
                crate::bigpicture::nav_sound::Cue::TabSwitch
            } else {
                crate::bigpicture::nav_sound::Cue::FocusMove
            };
            use crate::bigpicture::nav_sound;
            nav_sound::play_input_cue(ctx, cue, true);
        }
        let refresh = std::mem::take(&mut self.refresh);
        let prepare = std::mem::take(&mut self.d01_prepare);
        if !fresh
            && !switch
            && !tab_changed
            && !sort_changed
            && !refresh
            && !prepare
            && step == 0
            && page_step == 0
            && select_index.is_none()
            && !force_rescan
        {
            return;
        }
        // Keep displaying the same-scope frame during a user-requested read.
        // Retain source-qualified paths; the two merged roots may have identical basenames.
        let prev_sel = self.album.as_ref().map(|a| {
            let neighbor = neighbor_index(a.at, a.names.len(), step);
            (a.entry_path(a.at), a.at, a.entry_path(neighbor))
        });
        let refocus = std::mem::take(&mut self.focus_after_delete)
            && !tab_changed && !sort_changed && step == 0 && page_step == 0 && select_index.is_none();
        let returning=self.asset_return.as_ref().filter(|_|self.asset_return_pending).cloned();
        if tab_changed {
            // Never show an obsolete tab's list while its replacement is loading.
            self.page_paint = None; self.album = None;
            self.steam_grid_window = None;
            self.steam_grid_offset = 0.0;
        }
        // Bind an inspected row across passive scans as well as explicit
        // selections. Only a fresh user selection may adopt a same-path replacement.
        let previously_inspected = self.album.as_ref().is_some_and(|a| a.inspected.is_some());
        let passive_origin = self.album.as_ref().and_then(|album| {
            let stamp = album.inspected?;
            MediaD01Origin::capture(album, album.at).filter(|origin| origin.stamp == Some(stamp))
        });
        let rejected_previous = self.shot_error == Some(ShotError::Missing)
            && self.album.as_ref().is_some_and(|a| !a.names.is_empty()
                && a.inspected.is_none() && a.selected_id.is_none());
        let rejected_trim_selection = self.trim_selection_absent();
        let mut selected_path = if steam { None } else {
            select_index.and_then(|index| self.album.as_ref()?.entry_path(index))
        };
        let trim_stamp = self.pending_trim_stamp.take();
        let mut focus_clip = self.pending_focus_clip.take().filter(|_| {
            !tab_changed && !sort_changed && step == 0 && page_step == 0 && select_index.is_none()
        });
        let trim_stamp = trim_stamp.filter(|_| focus_clip.is_some());

        let root = root.clone();
        let option_target = (self.steam_overlay == Some(SteamMediaOverlay::Options))
            .then(|| self.d01_origin_card.clone()).flatten().filter(|target| target.path.is_some() && target.stamp.is_some());
        // Opening a menu is not a request to rescan every album source. Keep
        // the authorized snapshot for preparation unless a real refresh is due.
        let option_snapshot = if prepare && option_target.is_some() && !refresh
            && !fresh && !switch && !tab_changed && !sort_changed
        {
            self.album.clone()
        } else {
            None
        };
        let passive = !prepare && option_target.is_none() && returning.is_none()
            && focus_clip.is_none() && !refocus && step == 0 && page_step == 0 && select_index.is_none();
        let explicit = self.explicit_replay.clone().filter(|_| passive && self.can_follow_recording_arrival());
        if self.explicit_replay_native.is_some() && explicit.is_none() {
            self.revoke_explicit_replay();
            ctx.request_repaint();
            return;
        }
        let arrival = self.recording_arrival.take().filter(|_| passive && self.can_follow_recording_arrival());
        let viewer_scope = self.viewer_scope(steam);
        let destination = if front && !prepare && option_target.is_none() && returning.is_none()
            && focus_clip.is_none() && !refocus && select_index.is_none()
        {
            if step == 0 && page_step == 0 {
                previous_intent
            } else {
                self.album.as_ref().filter(|a| !a.names.is_empty()).map(|a| {
                    let prior = previous_intent.as_ref().map_or(a.at, |d| d.index);
                    let index = viewer_destination_index(prior, a.names.len(), step, page_step);
                    ViewerDestination { index, origin: MediaD01Origin::capture(a, index) }
                })
            }
        } else { None };
        let fast = if !refresh && !force_rescan && !fresh && !switch && !tab_changed && !sort_changed {
            destination.as_ref().and_then(|dest| {
                let album = self.album.as_ref()?;
                let index = self.viewer_index.as_ref()?;
                if Some(&index.scope) != viewer_scope.as_ref() { return None; }
                let shown = index.item(album, album.at)?;
                if album.inspected != Some(shown.key.stamp) { return None; }
                let target = index.item(album, dest.index)?;
                let cached = self.viewer_previous.as_ref().is_some_and(|old|
                    viewer_cache_neighbors(album.at, target.index, album.names.len())
                        && old.matches(&index.scope, &target, ctx));
                Some((shown, target, cached))
            })
        } else { None };
        let (tx, rx) = oneshot::channel::<Reply>();
        self.pending = Some(rx);
        self.pending_viewer = if front {
            viewer_scope.clone().map(|scope| PendingViewer { scope, destination: destination.clone() })
        } else { None };
        self.pending_passive_scan = passive;
        self.pending_recording_focus = explicit.is_some() || arrival.is_some();
        self.pending_trim_focus = trim_stamp.is_some() && focus_clip.is_some();
        self.pending_d01_refresh = option_target.as_ref().map(|_| refresh);
        let ctx = ctx.clone();
        let rt = app._rt.handle().clone();
        app._rt.spawn(async move {
            let mut tx = tx;
            let slot = tokio::select! {
                biased;
                _ = tx.closed() => return,
                slot = ALBUM_PREVIEW_SLOT.acquire() => match slot {
                    Ok(slot) => slot,
                    Err(_) => return,
                },
            };
            rt.spawn_blocking(move || {
            let _slot = slot;
            if tx.is_closed() || explicit.as_ref().is_some_and(|p| !p.live()) {
                return;
            }
            // Preemption is cooperative. An in-progress syscall can finish, but
            // a retired request may not start the next read, process, or fallback.
            let current = || !front || !tx.is_closed();
            if let Some((shown, target, cached)) = fast
                && current() && shown.current()
                && let Some(decoded) = target.adjacent_preview_with(cached, &current, || target.decode(&current))
                && shown.current() && current()
            {
                if tx.send(Reply::Adjacent(target, decoded)).is_ok() { ctx.request_repaint(); }
                return;
            }
            if !current() { return; }
            let mut proof = None;
            let album = match option_snapshot {
                Some(a) => Ok(Some(a)),
                None => scan_filtered(&root, owner, id, shared, order, tab, viewer_scope, front, &current)
                    .map(|album| album.map(|(a, p)| { proof = p; a })),
            };
            if tx.is_closed() {
                return;
            }
            let (mut prev_path, prev_at, mut neighbor) = prev_sel.unwrap_or_default();
            let result = album.map(|a| {
                a.map(|mut a| {
                    let locate = |wish: &mut Option<PathBuf>| take_clip_focus_index(wish, (0..a.names.len()).map(|i| a.entry_path(i)));
                    let base = selection_indices(a.names.len(), locate(&mut prev_path), prev_at, step, locate(&mut neighbor));


                    if let Some(expected) = trim_stamp {
                        a.at = base;
                        let live = || !tx.is_closed();
                        let (image, focused) = a.load_trim_return_with(focus_clip.as_deref(),
                            expected, passive_origin.as_ref(),
                            |path, stamp| extract_or_load_clip_thumbnail_while(path, stamp, &live), &live);
                        return (a, Some(image), focused);
                    }
                    let wanted = take_clip_focus_index(&mut focus_clip, (0..a.names.len()).map(|i| a.entry_path(i)));
                    let return_index=returning.as_ref().and_then(|anchor|
                        if refocus { anchor.resolve_after_action(&a, true) } else { anchor.resolve(&a) });
                    a.at = if let Some(i) = wanted {
                        i
                    } else if let Some(i)=return_index {
                        i
                    } else if let Some(target_idx) = locate(&mut selected_path) {
                        target_idx
                    } else if page_step != 0 {
                        step_page(base, a.names.len(), PAGE_SIZE, page_step)
                    } else {
                        base
                    };
                    if let Some(target) = option_target.as_ref() {
                        // The modal cannot adopt the scan's previous item (or
                        // a fallback) on removal, replacement, or decode failure.
                        let image = a.load_d01_target(target);
                        return (a, Some(image), false);
                    }
                    if let Some(proof) = explicit.as_ref() {
                        let asset = &proof.asset;
                        let arrival = RecordingArrival { scope: asset.scope.clone(), job_id: asset.job_id,
                            path: asset.path.clone(), duration_ms: asset.duration_ms };
                        // Exact original signed publication, not merely a
                        // matching filename or a newly replaced same-job file.
                        if let Some(image) = arrival.load_into_verified(&mut a, Some(asset),
                            || !tx.is_closed() && proof.live(), extract_or_load_clip_thumbnail) {
                            return (a, Some(Ok(image)), true);
                        }
                        a.inspected = None;
                        a.selected_id = None;
                        return (a, Some(Err(ShotError::Missing)), false);
                    }
                    if let Some(arrival) = arrival.as_ref()
                        && let Some(image) = arrival.load_into(&mut a, || !tx.is_closed(), extract_or_load_clip_thumbnail)
                    {
                        return (a, Some(Ok(image)), true);
                    }
                    if returning.is_some() {
                        // No fallback decode after a stale return. A nearest
                        // distinct row must also prove its own current version.
                        let origin = return_index.and_then(|i| MediaD01Origin::capture(&a, i));
                        let (image, prepared) = a.load_gallery_selection(origin.as_ref());
                        return (a, image, prepared);
                    }
                    if steam && select_index.is_some() {
                        let (image, _) = a.load_gallery_selection(selected_origin.as_ref());
                        return (a, image, false);
                    }
                    if let Some(target) = destination.as_ref() {
                        // Rebuilt order is only a navigation hint. Exclude a
                        // same-path replacement; an alternative must prove
                        // its own version on the very opened source.
                        let exact = target.origin.as_ref()
                            .and_then(|origin| origin.exact_or_distinct(&a, target.index));
                        let (image, _) = a.load_gallery_selection_while(exact.as_ref(), &current);
                        return (a, image, false);
                    }
                    // A failed trim return has no selected asset at all.
                    // Fresh passive inventories (including a sort or a later
                    // arrival in an empty inventory) cannot manufacture one.
                    // A real explicit row selection/new scope still works.
                    if passive && wanted.is_none() && !fresh && !switch && !tab_changed
                        && rejected_trim_selection
                    {
                        a.clear_trim_selection();
                        return (a, Some(Err(ShotError::Missing)), false);
                    }
                    // Passive refresh cannot re-arm a previously rejected
                    // replacement; a real new click still reaches the branch above.
                    if steam && passive && wanted.is_none() && !fresh && !switch && !tab_changed
                        && (previously_inspected || rejected_previous)
                    {
                        // Passive refresh is not a Viewer Next/Previous instruction.
                        let target = passive_origin.as_ref().and_then(|origin|
                            origin.for_passive_preview(&a, prev_at, front));
                        let (image, _) = if front {
                            a.load_gallery_selection_while(target.as_ref(), &current)
                        } else { a.load_gallery_selection(target.as_ref()) };
                        return (a, image, false);
                    }
                    let target_path = wanted.and_then(|i| a.entry_path(i));
                    let image=if refocus{a.load_current_nearby()}else if front {
                        a.load_current_inner_while(
                            |path, stamp| extract_or_load_clip_thumbnail_while(path, stamp, &current),
                            false, &current)
                    }else{a.load_current()};
                    let focus_new_clip=(refocus&&(a.inspected.is_some()||a.names.is_empty()))
                        ||(a.inspected.is_some()&&target_path.is_some()&&a.entry_path(a.at)==target_path);
                    (a, image, focus_new_clip)
                })
            });
            if current() && tx.send(Reply::Scan(result, proof)).is_ok() {
                ctx.request_repaint();
            }
            });
        });
    }
}

/// The settings Manage button is a distinct, local-only initial gallery
/// intent. This is not a capture/delete grant and never opens a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct RecordingManageOwner {
    owner: u64,
    login: u64,
    account_epoch: u64,
}
impl RecordingManageOwner {
    fn admit(state:&client::State,account_epoch:u64,demo:bool,exiting:bool)->Option<Self> {
        let owner=crate::offline_ui::session_owner(state)?;
        (owner as u32!=0 && state.launch_epoch!=0 && account_epoch!=0 && !demo && !exiting)
            .then_some(Self{owner,login:state.launch_epoch,account_epoch})
    }
}
pub(in crate::bigpicture) fn recording_manage_owner(app:&SteamApp)->Option<RecordingManageOwner> {
    RecordingManageOwner::admit(&app.state,app.qam_identity_epochs().0,app.demo,app.exiting)
}

#[derive(Clone)]
struct RecordingManageEntry {
    owner: RecordingManageOwner,
    root: PathBuf,
    parent_depth: usize,
    destination: u64,
    viewport: egui::ViewportId,
    opener: Id,
    applied: bool,
    revoked: bool,
}
impl RecordingManageEntry {
    fn after_push(owner:RecordingManageOwner,root:PathBuf,parent_depth:usize,origin:u64,
        destination:u64,stack:&[Page],viewport:egui::ViewportId,opener:Id)->Option<Self> {
        (destination==origin.wrapping_add(1) && stack.len()==parent_depth+1
            && stack.ends_with(&[Page::Settings,Page::Media(0)]))
            .then_some(Self{owner,root,parent_depth,destination,viewport,opener,applied:false,revoked:false})
    }
    fn same_destination(&self,stack:&[Page],visit:u64,viewport:egui::ViewportId)->bool {
        visit==self.destination && viewport==self.viewport && stack.len()==self.parent_depth+1
            && stack.ends_with(&[Page::Settings,Page::Media(0)])
    }
    fn current_owner(&self,owner:Option<RecordingManageOwner>,root:&Path)->bool {
        !self.revoked && owner==Some(self.owner) && self.root.as_path()==root
    }
    fn returned_to_opener(&self,owner:Option<RecordingManageOwner>,root:&Path,stack:&[Page],
        visit:u64,viewport:egui::ViewportId,focus:Option<Id>)->bool {
        self.current_owner(owner,root) && viewport==self.viewport
            && visit==self.destination.wrapping_add(1) && stack.len()==self.parent_depth
            && stack.last()==Some(&Page::Settings) && focus==Some(self.opener)
    }
    fn initial_gallery(&mut self,owner:Option<RecordingManageOwner>,root:&Path,stack:&[Page],
        visit:u64,viewport:egui::ViewportId,recording_revision:u64)->Option<Gallery> {
        if self.applied || !self.current_owner(owner,root) || !self.same_destination(stack,visit,viewport) {return None;}
        self.applied=true;
        Some(Gallery{
            scope:Some((self.owner.owner,0,self.root.clone())), scope_login_epoch:self.owner.login,
            preview_visit:Some(visit), tab:MediaTab::Clips, shared:false, recording_revision,
            refresh:true, ..Default::default()
        })
    }
}
fn recording_manage_entry_key(ctx:&egui::Context)->Id {Id::new(("recording-manage-clips",ctx.viewport_id()))}
fn recording_manage_launcher(bp:&BigPicture,app:&SteamApp,ctx:&egui::Context)->bool {
    bp.active && bp.is_steam_skin() && is_steam_skin(ctx) && !bp.in_game()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.osk_open()
        && !bp.launch_dialog && !bp.launch_modal_owns_input() && !bp.cloud_conflict.is_open()
        && bp.menu.is_none() && bp.quick_access.is_none() && !app.overlay.is_visible()
        && super::super::handoff::focused(ctx)
}

/// Caller has already passed the recording settings' live scoped body gesture
/// gate. Only an actual successful new Page::Media(0) push may mint the entry.
pub(in crate::bigpicture) fn open_recording_manage_clips(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,
    expected:RecordingManageOwner,origin:u64,opener:Id)->bool {
    if recording_manage_owner(f.app)!=Some(expected) || !recording_manage_launcher(bp,f.app,ctx)
        || bp.page()!=Page::Settings || !bp.settings.is_section(super::super::settings::GAME_RECORDING)
        || bp.page_focus_epoch!=origin || ctx.current_pass_index()!=0 || ctx.will_discard(){return false;}
    let depth=bp.stack.len();
    let previous_focus=bp.focus.current;
    let previous_pointer=bp.focus.by_pointer;
    // The existing page stack remembers the real triggering row for Back,
    // including when a touch activated the button without prior pad focus.
    bp.focus.current=Some(opener); bp.focus.take_press();
    bp.open(Page::Media(0),f.now);
    let Some(entry)=RecordingManageEntry::after_push(expected,f.app.local.steam_root.clone(),depth,origin,
        bp.page_focus_epoch,&bp.stack,ctx.viewport_id(),opener) else {
        if bp.page()==Page::Settings && bp.page_focus_epoch==origin && bp.stack.len()==depth {
            bp.focus.current=previous_focus; bp.focus.by_pointer=previous_pointer;
        }
        return false;
    };
    let key=recording_manage_entry_key(ctx);
    ctx.data_mut(|d|d.insert_temp(key,entry));
    bp.focus.take_press(); bp.recording_fresh_a=false;
    ctx.request_repaint(); true
}

/// Rebind only the old exact Settings button on its direct B return; the
/// recording settings visit correctly minted a *new* input lease/row id.
pub(in crate::bigpicture) fn take_recording_manage_return(bp:&BigPicture,app:&SteamApp,ctx:&egui::Context)->bool {
    if bp.page()!=Page::Settings || !bp.settings.is_section(super::super::settings::GAME_RECORDING)
        || ctx.current_pass_index()!=0 || ctx.will_discard(){return false;}
    let key=recording_manage_entry_key(ctx);
    let Some(entry)=ctx.data(|d|d.get_temp::<RecordingManageEntry>(key)) else{return false;};
    ctx.data_mut(|d|d.remove::<RecordingManageEntry>(key));
    entry.returned_to_opener(recording_manage_owner(app),&app.local.steam_root,&bp.stack,
        bp.page_focus_epoch,ctx.viewport_id(),bp.focus.current)
}

/// Consume the initial destination selection once. The receipt stays scoped
/// to this visit only to fail closed across a login/root replacement and to
/// restore the direct parent. Ordinary later media visits never inherit it.
fn admit_recording_manage_page(bp:&mut BigPicture,ui:&Ui,f:&Frame,id:AppId)->bool {
    let ctx=ui.ctx(); let key=recording_manage_entry_key(ctx);
    let Some(mut entry)=ctx.data(|d|d.get_temp::<RecordingManageEntry>(key)) else {return true;};
    if !entry.same_destination(&bp.stack,bp.page_focus_epoch,ctx.viewport_id()) || id!=0 {
        if ctx.current_pass_index()==0 && !ctx.will_discard(){ctx.data_mut(|d|d.remove::<RecordingManageEntry>(key));}
        return true;
    }
    let owner=recording_manage_owner(f.app);
    let root=&f.app.local.steam_root;
    let current=entry.current_owner(owner,root) && bp.is_steam_skin();
    let real=ctx.current_pass_index()==0&&!ctx.will_discard();
    if !current || (entry.applied && !bp.media.same_scope(f.app,0)) {
        if real && !entry.revoked {
            entry.revoked=true;
            bp.media.reset_for_scope_change(&mut bp.focus);
            bp.focus.take_press(); bp.recording_fresh_a=false;
            ctx.data_mut(|d|d.insert_temp(key,entry));
        }
        // Do not start an ordinary/fresh scan of a replacement account on
        // this old explicit path. Back remains the existing safe navigation.
        paint::wrapped(ui.painter(),f.view.min+vec2(f.pad,20.0*f.s),t!("Unavailable"),
            w::font(20.0*f.s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),usize::MAX);
        return false;
    }
    if !entry.applied {
        if !real || !ui.is_enabled() || !ui.is_visible(){return false;}
        let revision=f.app.recording_ui.media_revision(entry.owner.owner,0);
        let Some(gallery)=entry.initial_gallery(owner,root,&bp.stack,bp.page_focus_epoch,ctx.viewport_id(),revision)
            else{return false;};
        // Navigation has already reset the old native Gallery. Reset the
        // whole entry projection (filter, selection, previews, receipts),
        // but keep a cancelled owned player until its existing workers join.
        bp.media.reset_for_scope_change(&mut bp.focus);
        let player=bp.media.local_player.take();
        bp.media=Gallery{local_player:player,clip_receipt:bp.media.clip_receipt.take(),..gallery};
        bp.focus.current=None; bp.focus.by_pointer=false;
        bp.focus.take_press(); bp.recording_fresh_a=false;
        ctx.data_mut(|d|d.insert_temp(key,entry));
        ctx.request_repaint();
        // First paint from the opening input never becomes a gallery action.
        // A new scan is scheduled for the next ordinary current pass.
        paint::wrapped(ui.painter(),f.view.min+vec2(f.pad,20.0*f.s),t!("Loading…"),
            w::font(20.0*f.s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),usize::MAX);
        return false;
    }
    true
}

// Existing QAM's explicit, presented action is the only caller. Navigate
// without opening/playing a file; the original Gallery worker selects it
// only when the immutable receipt and current source both agree.
pub(in crate::bigpicture) fn open_replay_media(bp: &mut BigPicture, f: &mut Frame,
    ctx: &egui::Context, key: crate::app::ReplayFeedbackKey) -> bool {
    if !is_steam_skin(ctx) || !bp.replay_navigation_launcher(f.app, ctx)
        || bp.focus_arbitrator.active_layer() != super::super::focus_arbitrator::ForegroundLayer::RightQam {
        return false;
    }
    let Some(proof) = f.app.replay_navigation().filter(|proof| proof.key == key).cloned() else { return false; };
    let owner = proof.asset.scope.account;
    let id = proof.asset.scope.app_id;
    if owner as u32 == 0 || id == 0 || proof.asset.duration_ms == 0 { return false; }
    let depth = bp.stack.len();
    let previous = bp.page_focus_epoch;
    bp.open(Page::Media(id), f.now);
    if bp.page() != Page::Media(id) || bp.stack.len() != depth + 1 || bp.page_focus_epoch == previous {
        return false;
    }
    bp.media = Gallery {
        scope: Some((owner, id, f.app.local.steam_root.clone())),
        scope_login_epoch: f.app.state.launch_epoch,
        tab: MediaTab::Clips,
        recording_revision: f.app.recording_ui.media_revision(owner, id),
        refresh: true,
        explicit_replay: Some(proof),
        clip_receipt: bp.media.clip_receipt.take(),
        ..Default::default()
    };
    bp.focus.take_press();
    f.app.consume_replay_navigation(key);
    ctx.request_repaint();
    true
}

/// Only the already input-owned Odin QAM can make this explicit jump. It
/// navigates on that very layer, not the hidden ROOT or a new game overlay.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::bigpicture) fn open_native_replay_media(bp: &mut BigPicture, f: &mut Frame,
    ctx: &egui::Context, key: crate::app::ReplayFeedbackKey,
    expected: crate::app::NativeReplayView) -> bool {
    let Some((view, current, notice_now)) = super::super::odin::native_replay_offer(ctx, bp, f.app) else {
        return false;
    };
    if view != expected || current != key || !is_steam_skin(ctx) { return false; }
    let Some(proof) = f.app.native_replay_navigation(notice_now).filter(|p| p.key == key).cloned() else {
        return false;
    };
    let owner = proof.asset.scope.account;
    let id = proof.asset.scope.app_id;
    if owner as u32 == 0 || id == 0 || proof.asset.duration_ms == 0 || id != view.app || owner != view.owner {
        return false;
    }
    let depth = bp.stack.len();
    let previous = bp.page_focus_epoch;
    bp.open(Page::Media(id), f.now);
    if bp.page() != Page::Media(id) || bp.stack.len() != depth + 1 || bp.page_focus_epoch == previous {
        return false;
    }
    if !f.app.consume_native_replay_navigation(key, notice_now) {
        bp.back(f.now);
        return false;
    }
    bp.media = Gallery {
        scope: Some((owner, id, f.app.local.steam_root.clone())),
        scope_login_epoch: f.app.state.launch_epoch,
        tab: MediaTab::Clips,
        recording_revision: f.app.recording_ui.media_revision(owner, id),
        refresh: true,
        explicit_replay: Some(proof),
        explicit_replay_native: Some(view),
        clip_receipt: bp.media.clip_receipt.take(),
        ..Default::default()
    };
    bp.focus.take_press();
    ctx.request_repaint();
    true
}

fn native_replay_page_valid(bp: &BigPicture, f: &Frame, ctx: &egui::Context, id: AppId) -> bool {
    let Some(scope) = bp.media.explicit_replay_native else { return true; };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        bp.media.explicit_replay.as_ref().is_some_and(|proof|
            proof.asset.scope.app_id == id && proof.current(&f.app.state,
                f.app.qam_identity_epochs().0, f.app.recording_private_surface(), true))
            && super::super::odin::native_replay_page_current(ctx, bp, f.app, scope)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (scope, f, ctx, id); false }
}

impl BigPicture {
    // A saved receipt dirties only the gallery already looking at that account
    // and game. It is not a View ticket, a path, or permission to open a page.
    pub(crate) fn note_local_screenshot_saved(&mut self, owner: u64, login: u64,
        root: &Path, game: AppId, path: &Path)
    {
        let Page::Media(page) = self.page() else { return; };
        if self.active && !self.pin_modal_open() && !self.launch_dialog
            && self.quick_access.is_none() && self.menu.is_none()
            && !self.is_surface_pin_restricted(super::super::system::family_pin::RestrictedSurface::Settings)
            && self.media.admits_capture_refresh(owner, login, root, game, path, page, self.page_focus_epoch)
        {
            self.media.refresh = true;
        }
    }
}

impl Gallery {
    fn admits_capture_refresh(&self, owner: u64, login: u64, root: &Path, game: AppId,
        path: &Path, page: AppId, visit: u64) -> bool
    {
        login != 0 && visit != 0 && self.preview_visit == Some(visit)
            && supported(path) && location(root, owner, game).as_deref()
                .is_some_and(|parent| Some(parent) == path.parent())
            && (page == 0 || page == game) && self.matches_login(owner, page, root, login)
            && !self.shared && self.tab != MediaTab::Clips && self.storage_visit.is_none()
            && self.explicit_replay.is_none() && !self.replay_destination_failed
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId) -> f32 {
    clip_export::prune(&mut bp.media, f.app);
    if !admit_recording_manage_page(bp,ui,f,id){return f.view.height();}
    if bp.media.storage_visit.is_some() {
        bp.media.viewer_previous = None;
        bp.media.crop = None;
        clip_export::retire_modal(&mut bp.media);
        bp.media.cloud_projection.clear();
        return storage_media_page(bp,ui,f,id);
    }
    let gallery = &mut bp.media;
    let visit_changed = gallery.preview_visit.replace(bp.page_focus_epoch)
        .is_some_and(|old| old != bp.page_focus_epoch);
    if visit_changed {
        gallery.viewer_previous = None;
        gallery.shot_thumb_versions = Default::default();
        gallery.retire_viewer_preview();
        gallery.viewer_index = None;
        gallery.crop = None;
        clip_export::retire_modal(gallery);
        gallery.cloud_projection.clear();
    }
    if visit_changed && !gallery.pending_trim_focus && gallery.explicit_replay.is_none() {
        gallery.pending = None;
        gallery.pending_passive_scan = false;
        gallery.pending_recording_focus = false;
        gallery.texture = None;
        gallery.refresh = true;
    }
    if !native_replay_page_valid(bp, f, ui.ctx(), id) {
        bp.media.retire_native_replay();
    }
    if bp.media.explicit_replay_native.is_none()
        && bp.media.explicit_replay.as_ref().is_some_and(|proof|
            proof.asset.scope.app_id != id || !proof.current(&f.app.state, f.app.qam_identity_epochs().0,
                f.app.recording_private_surface(), false)
            || !bp.replay_navigation_launcher(f.app, ui.ctx())) {
        bp.media.replay_destination_failed = true;
        bp.media.cancel_recording_focus();
    }
    if bp.media.replay_destination_failed {
        bp.media.retire_for_page_navigation();
        bp.focus.take_press();
        bp.back(f.now);
        ui.ctx().request_repaint();
        return f.view.height();
    }
    let area = f.view.shrink2(vec2(f.pad, 12.0 * f.s));
    let steam_skin = is_steam_skin(ui.ctx());
    let same = bp.media.same_scope(f.app, id);
    if !steam_skin || !bp.media.cloud_gallery_authorized(f.app, same) {
        bp.media.cloud_projection.clear();
    }
    if !same {
        bp.media.reset_for_scope_change(&mut bp.focus);
    } else {
        if bp.media.asset_return.as_ref().is_some_and(|anchor|
            !anchor.current(bp.media.scope.as_ref(),f.app.state.launch_epoch,bp.page_focus_epoch)){
            bp.media.reset_for_scope_change(&mut bp.focus);
            bp.media.pending=None;bp.media.album=None;bp.media.texture=None;
            bp.media.page_paint=None;bp.media.refresh=true;
            bp.focus.take_press();
        }
        if bp.media.steam_shelf_return.is_some_and(|r| !r.live_for(bp.page_focus_epoch))
        {
            bp.media.steam_shelf_return = None;
            bp.media.pending_focus = None;
        }
        if bp.media.fullscreen && bp.media.cloud_fullscreen.is_none() { bp.media.retire_changed_screenshot(); }
        bp.media.poll_clip_versions(f.app, ui.ctx());
        bp.media.apply_pending_focus(&mut bp.focus);
    }
    if !steam_skin {
        if bp.media.crop.take().is_some() {
            bp.media.asset_return = None;
            bp.media.asset_return_pending = false;
            bp.focus.take_press();
        }
        if clip_export::retire_modal(&mut bp.media) { bp.focus.take_press(); }
        bp.media.d01_cancel_edge = false;
        bp.media.steam_shelf_return = None;
    } else if clip_export::page(bp, ui, f, id, area) || crop_review::page(bp, ui, f, id, area) {
        return f.view.height();
    }
    // Input runs before paint. Consume the return fence on the first paint
    // of either destination (including a still-open trim modal).
    let trim_child_return = std::mem::take(&mut bp.media.trim_child_return_edge);
    if trim_child_return {
        bp.focus.take_press();
        if steam_skin && bp.media.trim.is_none() { bp.media.d01_cancel_edge = true; }
    }
    let handling_input = bp.focus.moved || f.stick_scroll != 0.0
        || ui.input(|input| input.pointer.any_down() || input.pointer.any_pressed()
            || input.pointer.any_released() || input.smooth_scroll_delta != egui::Vec2::ZERO
            || input.key_down(egui::Key::Enter) || input.key_down(egui::Key::Space))
        || bp.focus.current.is_some_and(|target| bp.focus.controller_press_on(target));
    if handling_input {
        bp.media.cancel_recording_focus();
    }
    if bp.focus.moved || (!trim_child_return && handling_input) {
        bp.media.retire_trim_navigation();
    }

    // A real later user movement may cancel arrival focus. Any expired or
    // invalid publication was already retired before painting this page.

    // Root alone consumes terminal delivery and marks an actual publication.
    // The owner scan is still authoritative even if app/worker locks are busy.
    if same && !bp.media.shared {
        let owner = f.app.state.steam_id;
        let revision = f.app.recording_ui.media_revision(owner, id);
        let _changed = bp.media.observe_recording_revision(revision);
        if bp.media.recording_history_revision != Some(revision) {
            let history = RecordingManager::try_completed_save_receipts_for_account(owner);
            if let Some(history) = history {
                let previously_seeded = bp.media.recording_history_revision.is_some();
                bp.media.recording_history_revision = Some(revision);
                let arrival = bp.media.observe_recording_receipts(owner, id, &history);
                if revision != 0 && previously_seeded {
                    bp.media.stage_recording_arrival(arrival, handling_input, trim_child_return);
                }
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(75));
            }
        }
    }

    // Restore the initiating control for either skin. An intentional B must not show an
    // error, including when a decode error and the user's cancellation arrived together.
    if let Some((target, notice)) = bp.media.finish_playback() {
        restore_focus(&mut bp.focus, target);
        if let Some(message) = notice { f.app.toast(f.now, message, ""); }
        ui.ctx().request_repaint();
    }

    // Both skins use a single owner-bound player inside the existing root.
    if player::page(bp,ui,f,area) {
        // The revoked player detached; the returning paint is still
        // separated from all input (including another Back) in this batch.
        if bp.media.local_player.is_none() {
            bp.media.trim_child_return_edge = true;
            bp.focus.take_press();
        }
        return f.view.height();
    }
    // Confirmation modal (Delete / Share): Cancel is always first and default-focused.
    if bp.media.confirm.is_some() {
        bp.media.step = 0;
        bp.media.page_step = 0;
        bp.media.select_index = None;
        let owner = f.app.state.steam_id;
        let valid = {
            let confirm = bp.media.confirm.as_ref().unwrap();
            let album = bp.media.album.as_ref().filter(|a| a.at < a.names.len());
            same && album.is_some_and(|a| confirm.matches_album(owner, id, bp.media.shared, a))
        };
        if !valid {
            bp.media.cancel_confirm(&mut bp.focus);
            ui.ctx().request_repaint();
        } else {
            let confirm = bp.media.confirm.as_mut().unwrap();
            let legacy_ready = confirm.reviewed;
            let kind = confirm.kind;
            let media = confirm.entry.media;
            let label = confirm.label.as_str();
            let local_path = confirm.local_path.as_deref();
            let target_name = confirm.name.as_os_str();
            let target_id = confirm.file_id;
            let (s, mut card) = confirm_card_rect(area, f.s, steam_skin);
            let mut dismissed_outside = false;
            let mut entrance = None;
            let mut ready = legacy_ready;
            if steam_skin {
                let identity = media_d01_identity(bp.media.d01_instance,
                    Id::new((owner, id, bp.page_focus_epoch, kind as u8, target_name)),
                    card, area.intersect(ui.clip_rect()));
                let (shown, chrome, guard) = zoo::paint_d01_entrance_gated(
                    ui, area, card, s, ui.is_enabled(), identity, true, 1.0);
                ready = bp.media.d01_keys.ready(ui, identity, guard.confirmation_allowed());
                card = shown;
                entrance = Some(guard);
                dismissed_outside = chrome.dismissed_outside;
            }
            let action_clip = card.intersect(area).intersect(ui.clip_rect());
            let layout = confirm_card_layout(card, s);
            let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
            if !steam_skin {
                p.rect_filled(card, paint::radius(16.0 * s), f.t.surface);
                p.rect_stroke(card, paint::radius(16.0 * s), egui::Stroke::new(1.5 * s, f.t.border), egui::StrokeKind::Inside);
            }
            let (title_text, body_text, ok_label, ok_kind) = ConfirmState::copy_for(kind, media);
            let title_col = if steam_skin { super::super::steam_skin::SpPalette::HIGH_EMPHASIS } else { f.t.text };
            let accent_col = if steam_skin { super::super::steam_skin::SpPalette::BLUE_8 } else { f.t.accent };
            let dim_col = if steam_skin { super::super::steam_skin::SpPalette::GREYNEUTRAL_11 } else { f.t.text_dim };
            paint_confirm_card_text(
                &p, &layout, steam_skin, title_col, accent_col, dim_col,
                title_text, label, local_path, body_text, s,
            );

            let cancel_id = confirm_cancel_id();
            let ok_id = confirm_ok_id(kind);
            bp.preferred = Some(cancel_id);
            let cancel_rect = layout.cancel_rect;
            let ok_rect = layout.ok_rect;
            let ok_icon = if kind == ConfirmKind::Delete { icons::TRASH } else { icons::COPY };
            let (cancel_hit, ok_hit) = if steam_skin {
                use super::super::steam_ui::primitives::{SpButtonKind, sp_button};
                let sp_ok = if kind == ConfirmKind::Delete { SpButtonKind::Danger } else { SpButtonKind::InstallBlue };
                let c = sp_button(ui, &mut bp.focus, cancel_id, cancel_rect, action_clip, Some(icons::X), t!("Cancel"), SpButtonKind::Neutral, None, s);
                let o = sp_button(ui, &mut bp.focus, ok_id, ok_rect, action_clip, Some(ok_icon), ok_label, sp_ok, None, s);
                (c, o)
            } else {
                let cancel_hit = bp.focus.item(ui, cancel_id, cancel_rect, action_clip, Place::Page);
                let cancel_shown = paint::pill(ui, &f.t, cancel_rect, Some(icons::X), t!("Cancel"), Kind::Secondary, &cancel_hit, s, None);
                if cancel_hit.focused {
                    bp.focus.ring_around(cancel_shown, cancel_shown.height() / 2.0);
                }
                let ok_hit = bp.focus.item(ui, ok_id, ok_rect, action_clip, Place::Page);
                let ok_shown = paint::pill(ui, &f.t, ok_rect, Some(ok_icon), ok_label, ok_kind, &ok_hit, s, None);
                if ok_hit.focused {
                    bp.focus.ring_around(ok_shown, ok_shown.height() / 2.0);
                }
                (cancel_hit, ok_hit)
            };

            // sp_button is a direct Focus::item path, so always call it
            // above and consume blocked activation here, before backend work.
            // Require the complete positive hit rectangle inside the actual
            // shown card and screen clip; Cancel/B never wait for review.
            let positive_rect = Rect::from_center_size(ok_rect.center(),
                vec2(ok_rect.width().max(paint::MIN_HIT_TARGET_PX), ok_rect.height().max(paint::MIN_HIT_TARGET_PX)));
            let positive = if steam_skin {
                let reviewed = ready && media_d01_visible(ui, positive_rect, action_clip);
                confirm.reviewed = reviewed;
                if !reviewed { bp.focus.take_press(); }
                media_d01_affirmative(ui, ready, positive_rect, action_clip, ok_hit.activated, bp.focus.moved)
            } else {
                confirm.reviewed = true;
                legacy_ready && ok_hit.activated && !bp.focus.moved
            };
            drop(entrance); // finish fading/credit only after real controls were painted
            if (cancel_hit.activated && !bp.focus.moved) || dismissed_outside {
                bp.media.cancel_confirm(&mut bp.focus);
                ui.ctx().request_repaint();
            } else if positive {
                // Recheck the exact frozen ticket and live recording owner/app
                // receipt before clipboard or deletion; a removed/replaced
                // receipt cannot authorize a stale visible confirmation.
                let current = bp.media.album.as_ref().is_some_and(|a|
                    confirm.matches_album(owner, id, bp.media.shared, a)
                        && confirm.entry.owned_for(owner, a));
                if !current {
                    bp.media.cancel_confirm(&mut bp.focus);
                    bp.media.refresh = true;
                    f.app.toast(f.now, t!("Unable to load local media"), "");
                    ui.ctx().request_repaint();
                    return f.view.height();
                }
                match kind {
                    ConfirmKind::Share => {
                        let copied = bp.media.album.as_ref().and_then(validated_share_copy_path);
                        if let Some(path) = copied {
                            ui.ctx().copy_text(path);
                            f.app.toast(f.now, ConfirmState::feedback(kind, media, true), "");
                        } else {
                            bp.media.refresh = true;
                            f.app.toast(f.now, ConfirmState::feedback(kind, media, false), "");
                        }
                        bp.media.cancel_confirm(&mut bp.focus);
                    }
                    ConfirmKind::Delete => {
                        let deleted = !bp.media.shared
                            && target_id.is_some_and(|fid| {
                                bp.media.album.as_ref().is_some_and(|a|
                                    a.delete_verified(target_name, fid, confirm.stamp, owner))
                            });
                        bp.media.confirm = None;
                        bp.media.refresh = true;
                        // A scan started before deletion must not restore its stale tile.
                        bp.media.pending = None;
                        bp.media.focus_after_delete = deleted;
                        if steam_skin && deleted {
                            bp.media.remember_asset_return_with_scan(
                                f.app.state.launch_epoch, bp.page_focus_epoch, true);
                            bp.media.schedule_asset_return();
                        }
                        let interim = if is_steam_skin(ui.ctx())&&!deleted {
                            bp.media.album.as_ref().map_or_else(shot_focus_id,|a|a.tile_focus_id(a.at))
                        }else{shot_focus_id()};
                        if deleted{bp.focus.take_press();}
                        bp.media.pending_focus = Some(interim);
                        restore_focus(&mut bp.focus, interim);
                        f.app.toast(f.now, ConfirmState::feedback(kind, media, deleted), "");
                    }
                }
                ui.ctx().request_repaint();
            }
            bp.media.update(f.app, ui.ctx(), id, false, false, None);
            return f.view.height();
        }
    }


    // Gamepad/touch trim review: decoded frames at both bound endpoints,
    // independent cancellation, no export until a previous frame reviewed them.
    if bp.media.trim.is_some() {
        bp.media.step=0; bp.media.page_step=0; bp.media.select_index=None;
        if !same {
            bp.media.cancel_trim(&mut bp.focus);ui.ctx().request_repaint();
        } else {
            // A fully hidden/discarded content pane cannot grant endpoint
            // review or keep an old gesture alive. Leave the owner-bound
            // draft untouched, including its exact cursor and range.
            let Some(area) = visible_gallery_area(area, ui.clip_rect()).filter(|_| ui.is_visible()) else {
                if let Some(trim) = bp.media.trim.as_mut() { trim.prepare_motion_preview(); }
                bp.media.trim_review = None;
                bp.media.trim_scrub = None;
                return f.view.height();
            };
            let page = bp.page();
            let visible_source = bp.media.album.as_ref().and_then(|album| album.entry_path(album.at));
            let visit = (!bp.media.shared).then(|| trim_visit(f.app, id, bp.page_focus_epoch)).flatten();
            let draft_key = bp.media.trim.as_ref().and_then(TrimModalState::review_key);
            let source_current = visit.as_ref().zip(draft_key.as_ref()).is_some_and(|(visit, key)|
                visit.shows_source(&page, bp.page_focus_epoch, visible_source.as_deref(), key));
            if !source_current {
                // The visible album, login or stamp no longer names this
                // exact source. Do not paint old duration/preview/controls on
                // a new selection. W36 restores a fresh legitimate asset.
                bp.media.cancel_trim(&mut bp.focus);
                ui.ctx().request_repaint();
                return f.view.height();
            }
            let unconfirmed = draft_key.as_ref().is_some_and(|key|
                f.app.recording_trim.unconfirmed_for(f.app.state.steam_id, key).is_some());
            let jobs: Vec<_> = if source_current
                && let (Some(visit), Some(key), Some(root)) =
                    (visit.as_ref(), draft_key.as_ref(), recording::default_recordings_dir())
            {
                f.app.recording_trim.recheckable(visit, key, &root)
                    .map(|entry| (entry.job.job_id, entry.job.key.range)).collect()
            } else {
                Vec::new()
            };
            if unconfirmed || !source_current {
                bp.media.trim_review = None;
                bp.media.trim_scrub = None;
                if let Some(t) = bp.media.trim.as_mut() { t.reviewed = false; }
            }
            // Poll only after presenting/processing this frame's rail and
            // current controls. A late failure must not add a Retry row and
            // shift the actual captured rail during the release gesture.
            let frame = ui.ctx().cumulative_frame_nr();
            let (label, size, total, range, reviewed, cursor, selected_job) = {
                let t = bp.media.trim.as_ref().unwrap();
                (t.label.clone(), t.size_bytes, t.total_duration_ms, t.range, t.previously_presented(frame),
                    t.cursor_ms, t.selected_recheck)
            };
            let retry = source_current && matches!(bp.media.trim_review.as_ref(), Some(TrimReview::Failed { .. }));
            let has_jobs = !jobs.is_empty();
            let Some(layout) = TrimCardLayout::new(area, ui.clip_rect(), f.s, has_jobs, retry) else {
                if let Some(trim) = bp.media.trim.as_mut() { trim.prepare_motion_preview(); }
                bp.media.trim_review = None;
                bp.media.trim_scrub = None;
                return f.view.height();
            };
            let area = layout.area;
            let card = layout.card;
            let s = layout.scale;
            let mut dismissed = false;
            if steam_skin {
                ui.painter().rect_filled(area, egui::CornerRadius::ZERO, Color32::from_rgba_unmultiplied(0, 0, 0, 115));
                dismissed = super::super::steam_ui::primitives::sp_modal_dialog_shell(ui, area, card, 1.0, s).dismissed_outside
                    && !trim_child_return;
            }
            let clip = card.intersect(area).intersect(ui.clip_rect());
            let p = ui.painter().with_clip_rect(clip);
            if !steam_skin {
                p.rect_filled(card, paint::radius(16.0 * s), f.t.surface);
                p.rect_stroke(card, paint::radius(16.0 * s), egui::Stroke::new(1.5 * s, f.t.border), egui::StrokeKind::Inside);
            }
            let inner = layout.inner;
            let body_clip = clip.intersect(Rect::from_min_max(inner.min, pos2(inner.right(), layout.footer_y)));
            let footer_row = 5 + usize::from(has_jobs) + usize::from(retry);
            // A compact modal owns its own scroll, independent of the gallery
            // offset. Use semantic neighbours when physical rows extend
            // beneath the fixed Cancel/Export footer.
            if layout.scroll_max > 0.0 && !trim_child_return
                && let (Some(source), Some(dir)) = (bp.focus.direction_source_id(), bp.focus.last_dir)
                && matches!(dir, super::super::focus::Dir::Up | super::super::focus::Dir::Down)
                && let Some(target) = trim_body_nav_target(&bp.media.trim_body_nav, source, dir == super::super::focus::Dir::Down)
                && bp.focus.current != Some(target)
            {
                bp.focus.redirect_direction(target);
            }
            let geometry = (body_clip, layout.scale, layout.scroll_max);
            let reflow = bp.media.trim_body_geometry != Some(geometry);
            bp.media.trim_body_geometry = Some(geometry);
            let wheel = if layout.scroll_max > 0.0 && ui.rect_contains_pointer(body_clip) && !trim_child_return {
                ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y))
            } else { 0.0 };
            let manual = if trim_child_return { 0.0 } else { f.stick_scroll - wheel };
            let before = bp.media.trim_body_offset;
            let mut offset = trim_body_scroll(before, layout.body_height, layout.scroll_max, manual, None);
            if layout.scroll_max > 0.0 && manual == 0.0
                && (trim_child_return || reflow || (bp.focus.moved && !bp.focus.by_pointer))
                && let Some((row, _)) = bp.focus.current.and_then(|id| trim_body_nav_slot(id, has_jobs, retry))
            {
                // Returning to the fixed footer also returns to the actual
                // endpoint review, never credits an offscreen preview.
                offset = if row == footer_row { layout.review_offset() } else { layout.reveal(offset, layout.row_span(row, has_jobs)) };
            }
            let scroll_changed = before != offset || reflow;
            bp.media.trim_body_offset = offset;
            if scroll_changed {
                if let Some(trim) = bp.media.trim.as_mut() { trim.prepare_motion_preview(); }
                ui.ctx().request_repaint();
            }
            if layout.scroll_max > 0.0 {
                let track = Rect::from_min_size(pos2(inner.right()+4.0*s, body_clip.top()),
                    vec2((4.0*s).max(2.0), body_clip.height()));
                let thumb_height = (track.height() * layout.body_height / (layout.body_height + layout.scroll_max))
                    .max(16.0).min(track.height());
                let thumb_top = track.top() + (track.height() - thumb_height) * (offset / layout.scroll_max);
                let thumb = Rect::from_min_size(pos2(track.left(), thumb_top), vec2(track.width(), thumb_height));
                let p = ui.painter().with_clip_rect(clip);
                p.rect_filled(track, paint::radius(2.0*s), Color32::from_white_alpha(24));
                p.rect_filled(thumb, paint::radius(2.0*s), Color32::from_white_alpha(150));
            }
            let p = ui.painter().with_clip_rect(body_clip);
            let title_col = if steam_skin { super::super::steam_skin::SpPalette::HIGH_EMPHASIS } else { f.t.text };
            let dim_col = if steam_skin { super::super::steam_skin::SpPalette::GREYNEUTRAL_11 } else { f.t.text_dim };
            let accent = if steam_skin { super::super::steam_skin::SpPalette::BLUE_8 } else { f.t.accent };
            let mut y = inner.top() - offset;
            paint::line(&p, pos2(inner.left(), y), Align2::LEFT_TOP, t!("Trim clip"),
                w::font_bold(24.0 * s), title_col, inner.width());
            y += 32.0 * s;
            // The long original title may elide, but never consume the
            // separate verified time/size line.
            paint::line(&p,pos2(inner.left(),y),Align2::LEFT_TOP,&label,w::font(16.0*s),dim_col,inner.width());
            y+=22.0*s;
            let duration_y = y;
            y += 27.0 * s;
            let gap = layout.gap;
            let tile_w = layout.tile_width;
            let btn_h = layout.button_height;
            let stride = layout.stride;
            // Reserved against the *visible* clipped pane, including both
            // optional recovery rows and an independently visible footer.
            let foot_y = layout.footer_y;
            let job_label_h = layout.job_label_height;
            let tile_h = layout.tile_height;
            // Keep one fixed row: start and end remain independently
            // visible review witnesses, the central cell is cursor-only.
            // Width changes cannot move the rail when an async result arrives.
            let [first, scrub, last] = trim_preview_columns(inner.left(), y, inner.width(), gap, tile_h);
            let previews_visible = tile_h >= 20.0 && media_d01_visible(ui, first, body_clip) && media_d01_visible(ui, last, body_clip);
            y += tile_h + 4.0 * s;
            let caption_y = y;
            let caption_cell=|tile:Rect|Rect::from_min_size(pos2(tile.left(),caption_y),
                vec2(tile.width(),TRIM_PREVIEW_CAPTION_H*s));
            let captions_visible = media_d01_visible(ui, caption_cell(first), body_clip)
                && media_d01_visible(ui, caption_cell(last), body_clip);
            y += TRIM_PREVIEW_CAPTION_H * s;

            let controls_clip = body_clip;
            let (pressed, pointer_down, released, pointer_live) = ui.input(|input| {
                let cancelled = input.raw.events.iter().any(|event| matches!(event,
                    egui::Event::WindowFocused(false) | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }));
                (input.pointer.primary_pressed(), input.pointer.primary_down(), input.pointer.primary_released(),
                    input.raw.focused && input.viewport().focused != Some(false)
                        && input.viewport().minimized != Some(true) && !cancelled)
            });
            let surface_live = pointer_live && !trim_child_return && !ui.ctx().will_discard()
                && ui.is_enabled() && ui.is_visible();
            let pointer_live = surface_live && !scroll_changed;
            let visit_identity = (f.app.state.steam_id, f.app.state.launch_epoch, bp.page_focus_epoch);
            let draft_instance = bp.media.trim.as_ref().unwrap().input_instance;
            let logical_nav = std::cell::RefCell::new(Vec::new());
            // The relative controller action witness is distinct from a
            // pointer hold or absolute endpoint/export command.
            let relative_step = std::cell::RefCell::new(None::<TrimStepPresentation>);
            // Offscreen enabled body controls retain only logical navigation:
            // no pointer rectangle, no gesture credit and no command. Full
            // visibility remains mandatory on the next grounded presentation.
            let button = |bp: &mut BigPicture, id: Id, r: Rect, txt: &str, enabled: bool, primary: bool, limit: Rect| -> bool {
                let nav = trim_body_nav_slot(id, has_jobs, retry);
                let sized = r.width() >= 44.0 - 0.01 && r.height() >= 44.0 - 0.01;
                if enabled && !dismissed && sized
                    && let Some((row, col)) = nav
                {
                    logical_nav.borrow_mut().push((id, row, col));
                }
                if !enabled || dismissed || !media_d01_visible(ui, r, limit) || !sized {
                    if let Some(trim)=bp.media.trim.as_mut() { trim.control_gestures.remove(&id); }
                    if enabled && !dismissed && sized && layout.scroll_max > 0.0
                        && nav.is_some_and(|(row, _)| row < footer_row)
                    {
                        let hidden = bp.focus.item(ui, id, r, Rect::NOTHING, Place::Page);
                        if hidden.focused { bp.focus.hide_ring(); }
                    }
                    let painter = ui.painter().with_clip_rect(limit);
                    painter.rect_filled(r, paint::radius(2.0 * s), super::super::steam_skin::SpPalette::GREYNEUTRAL_6);
                    paint::line(&painter, r.center(), Align2::CENTER_CENTER, txt, w::font(16.0 * s),
                        dim_col.gamma_multiply(0.65), r.width().max(1.0));
                    return false;
                }
                let focus_before=bp.focus.current;
                let focused_press=bp.focus.controller_press_on(id);
                let h = if steam_skin {
                    use super::super::steam_ui::primitives::{SpButtonKind, sp_button};
                    sp_button(ui, &mut bp.focus, id, r, limit, None, txt,
                        if primary { SpButtonKind::InstallBlue } else { SpButtonKind::Neutral }, None, s)
                } else {
                    let h = bp.focus.item(ui, id, r, limit, Place::Page);
                    let shown = paint::pill(ui, &f.t, r, None, txt,
                        if primary { Kind::Primary } else { Kind::Secondary }, &h, s, None);
                    if h.focused { bp.focus.ring_around(shown, shown.height() / 2.0); }
                    h
                };
                if trim_child_return { return false; }
                let cancel = id==trim_cancel_id();
                let Some(trim)=bp.media.trim.as_mut() else { return false; };
                let geometry = media_d01_identity(draft_instance,id,r,limit);
                // Cancel never requires a media proof; it still needs the
                // same visible draft instance and hit geometry for a pointer.
                let semantic = trim.action_view(visit_identity, geometry, txt, cancel);
                let eligible = pointer_live && (cancel || source_current) && !bp.focus.moved && h.response.is_some();
                let view=eligible.then_some(semantic);
                let clicked=h.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
                let down_on=h.response.as_ref().is_some_and(|r|r.is_pointer_button_down_on());
                let (clicked,down_on)=super::super::steam_ui::primitives::visible_selection_pointer(
                    ui,id,r,limit,eligible,clicked,down_on);
                let gesture=trim.control_gestures.entry(id).or_default();
                let continuous=gesture.continues(frame,view);
                let pointer_ok=gesture.observe(frame,view,pressed,down_on,
                    clicked && (pressed || focus_before==Some(id))) && clicked;
                let atomic=(cancel || continuous) && eligible && focused_press && h.activated
                    && !pressed && !pointer_down && !released
                    && !h.response.as_ref().is_some_and(|r|r.clicked());
                if atomic && !pointer_ok && trim_relative_step(id) {
                    *relative_step.borrow_mut() = Some(TrimStepPresentation {
                        control: id, geometry, label: txt.to_owned(), before: semantic,
                    });
                }
                pointer_ok || atomic
            };

            // Controller +/- one-millisecond fine buttons and touch drag change the same
            // cursor on the same axis; only the explicit endpoint buttons apply it.
            let small = (inner.width() * 0.136).clamp(44.0, 82.0)
                .min((inner.width()-2.0*gap).max(0.0)/3.0);
            let edge = |x, row_y, width| Rect::from_min_size(pos2(x, row_y), vec2(width, btn_h));
            let prev = edge(inner.left(), y, small);
            let next = edge(inner.right() - small, y, small);
            let rail = Rect::from_min_max(pos2(prev.right() + gap, y), pos2(next.left() - gap, y + btn_h));
            let rail_usable = rail.is_positive() && rail.width() >= 32.0;
            let rail_visible = rail_usable && media_d01_visible(ui, rail, controls_clip);
            let rail_id = trim_control_id("rail").with(draft_instance);
            let view = (source_current && !dismissed && rail_visible && pointer_live && !ui.ctx().will_discard())
                .then(|| TimelineGeometry::new(rail, rail, ui.ctx().pixels_per_point(), s)).flatten()
                .zip(draft_key.as_ref()).map(|(geometry,key)| TrimRailView {
                    geometry, owner: f.app.state.steam_id, login_epoch: f.app.state.launch_epoch,
                    visit: bp.page_focus_epoch, source_stamp: key.stamp,
                    scope: Id::new((visit_identity, media_d01_identity(draft_instance, rail_id, rail, controls_clip))),
                    range, total,
                });
            let rail_resp = view.map(|_| ui.interact(rail, rail_id, egui::Sense::click_and_drag()));
            let mut sample = TimelinePointerSample::read(ui, rail, controls_clip, rail_resp.as_ref());
            // Only the already owned drag can paint this clamped transient
            // cue; keep the clipped release witness and player controls unchanged.
            sample.drag_x = rail_resp.as_ref().and_then(egui::Response::interact_pointer_pos)
                .filter(|pos| pos.x.is_finite()).map(|pos| pos.x);
            let drag = bp.media.trim.as_mut().unwrap().rail_pointer.observe(frame, view, sample);
            let point_prev = button(bp, trim_control_id("point-dec"), prev, "-1ms",
                source_current && !drag.blocking && rail_usable && cursor > 0, false, controls_clip) && rail_visible;
            let point_next = button(bp, trim_control_id("point-inc"), next, "+1ms",
                source_current && !drag.blocking && rail_usable && cursor < total, false, controls_clip) && rail_visible;
            let committed = if drag.blocking {
                drag.committed_x.and_then(|x| trim_track_ms(rail, x, total))
            } else {
                match (point_prev, point_next) {
                    (true, false) => Some(cursor.saturating_sub(1)),
                    (false, true) => Some(cursor.saturating_add(1).min(total)),
                    _ => None,
                }
            };
            // Drag previews do not overwrite the stored cursor. Reflow,
            // cancellation and source replacement leave both endpoints intact.
            let point = drag.preview_x.and_then(|x| trim_track_ms(rail, x, total))
                .or(committed).unwrap_or(cursor);
            let moving = drag.blocking || point_prev || point_next;
            if let Some(committed) = committed {
                // Even A -> B -> A or a repeated release at A is a new
                // generation. Never retain a texture from an older request.
                let trim = bp.media.trim.as_mut().unwrap();
                if trim.place_cursor(committed) && !drag.blocking {
                    let applied = trim_control_id(if point_prev { "point-dec" } else { "point-inc" });
                    trim.reseal_relative_step(frame, visit_identity, applied, relative_step.borrow().as_ref());
                }
                bp.media.trim_scrub = None;
                ui.ctx().request_repaint();
            }
            y += stride;
            let from = edge(inner.left(), y, tile_w);
            let to = edge(from.right() + gap, y, tile_w);
            let point_text = format_trim_ms(point);
            let set_start = button(bp, trim_control_id("set-start"), from, &format!("{} · {point_text}", t!("Trim start")),
                source_current && !moving && rail_usable && point < range.end_ms && point != range.start_ms,
                false, controls_clip);
            let set_end = button(bp, trim_control_id("set-end"), to, &format!("{} · {point_text}", t!("Trim end")),
                source_current && !moving && rail_usable && point > range.start_ms && point != range.end_ms,
                false, controls_clip);
            y += stride;

            let (label_w,step_w,value_w,step_gap)=trim_step_widths(inner.width(),gap);
            let coarse=trim_coarse_step_ms(total);
            let step_label=if coarse%1000==0 {format!("{}s",coarse/1000)} else {format!("{coarse}ms")};
            let dec_label=format!("-{step_label}");
            let inc_label=format!("+{step_label}");
            let step_row = |bp: &mut BigPicture, row_y: f32, name: &str,
                            dec_id: Id, inc_id: Id, dec: bool, inc: bool| -> (i64, Rect) {
                let left = inner.left();
                paint::line(&p, pos2(left, row_y + btn_h * 0.5), Align2::LEFT_CENTER, name,
                    w::font(16.0 * s), title_col, label_w);
                let r1=edge(left+label_w+step_gap,row_y,step_w);
                let value=edge(r1.right()+step_gap,row_y,value_w);
                let r2=edge(value.right()+step_gap,row_y,step_w);
                let less = button(bp,dec_id,r1,&dec_label,dec,false,controls_clip);
                let more = button(bp,inc_id,r2,&inc_label,inc,false,controls_clip);
                (match (less, more) {
                    (true, false) => -coarse,
                    (false, true) => coarse,
                    _ => 0,
                }, value)
            };
            let step_enabled = source_current && !moving && !set_start && !set_end;
            let (start_delta, start_value) = step_row(bp, y, t!("Trim start"), trim_start_dec_id(), trim_start_inc_id(),
                step_enabled && range.start_ms > 0, step_enabled && range.start_ms.saturating_add(1) < range.end_ms);
            y += stride;
            let (end_delta, end_value) = step_row(bp, y, t!("Trim end"), trim_end_dec_id(), trim_end_inc_id(),
                step_enabled && range.end_ms > range.start_ms.saturating_add(1), step_enabled && range.end_ms < total);
            y += stride;
            let adjusted = set_start || set_end || start_delta != 0 || end_delta != 0;
            let mutating = moving || adjusted;
            if adjusted && let Some(trim) = bp.media.trim.as_mut() {
                if trim.apply_endpoint_edit(set_start, set_end, start_delta, end_delta) {
                    // Explicit Set-start/end remains an exact one-shot action.
                    // Only the relative control whose changed value is being
                    // rendered may accept the next fresh controller edge.
                    let applied = match (set_start, set_end, start_delta, end_delta) {
                        (false, false, d, 0) if d < 0 => Some(trim_start_dec_id()),
                        (false, false, d, 0) if d > 0 => Some(trim_start_inc_id()),
                        (false, false, 0, d) if d < 0 => Some(trim_end_dec_id()),
                        (false, false, 0, d) if d > 0 => Some(trim_end_inc_id()),
                        _ => None,
                    };
                    if let Some(applied) = applied {
                        trim.reseal_relative_step(frame, visit_identity, applied, relative_step.borrow().as_ref());
                    }
                    bp.media.trim_review = None;
                }
                ui.ctx().request_repaint();
            }

            // Input uses the presentation captured on entry. Text, range
            // paint and action keys all use the same post-input readback.
            let current = bp.media.trim.as_ref().unwrap();
            let current_range = current.range;
            let current_key = current.review_key();
            for (value, ms) in [(start_value, current_range.start_ms), (end_value, current_range.end_ms)] {
                paint::line(&p.with_clip_rect(value.intersect(controls_clip)), value.center(),
                    Align2::CENTER_CENTER, &format_trim_ms(ms),
                    w::font_bold(17.0 * s), dim_col, value.width());
            }
            let matching = source_current && current_key.as_ref().is_some_and(|k|
                exact_review_ready(bp.media.trim_review.as_ref(), k));
            let caption = format!("{} / {} · {}", format_trim_ms(current_range.duration_ms()),
                format_trim_ms(total), recording::format_size_bytes(size));
            paint::line(&p, pos2(inner.left(), duration_y), Align2::LEFT_TOP, &caption,
                w::font(16.0 * s), dim_col, inner.width());
            if rail_visible {
                let mark = |ms: u64| {
                    let left = f64::from(rail.left());
                    (left + (f64::from(rail.right()) - left)*(ms as f64)/(total as f64)) as f32
                };
                let axis_y = rail.top() + btn_h * 0.64;
                let axis = |secs| pos2(mark(secs), axis_y);
                p.line_segment([axis(0), axis(total)], egui::Stroke::new(4.0, dim_col.gamma_multiply(0.6)));
                p.line_segment([axis(current_range.start_ms), axis(current_range.end_ms)], egui::Stroke::new(4.0, accent));
                p.circle_filled(axis(point), 5.0 * s.max(0.8), title_col);
                paint::line(&p, pos2(rail.center().x, rail.top() + btn_h * 0.25), Align2::CENTER_CENTER,
                    &format_trim_ms(point), w::font(14.0 * s), title_col, rail.width());
            }

            let scrub_key = bp.media.trim.as_ref().and_then(|draft| draft.scrub_key(visit_identity));
            let scrub_current = surface_live && source_current && !unconfirmed && !dismissed
                && !bp.media.trim.as_ref().is_some_and(|t| t.motion_request.is_some());
            // During the actual hold, do not show or start a previous cursor
            // seek. A release only starts the latest single request below.
            let scrub_hold = drag.blocking && committed.is_none();
            for r in [first, scrub, last] { p.rect_filled(r, egui::CornerRadius::ZERO, Color32::BLACK); }
            let paint_frame = |r: Rect, tex: &egui::TextureHandle| {
                let [w,h] = fit(tex.size(),r.width(),r.height());
                p.image(tex.id(),Rect::from_center_size(r.center(),vec2(w,h)),
                    Rect::from_min_max(pos2(0.0,0.0),pos2(1.0,1.0)),Color32::WHITE);
            };
            let times = match bp.media.trim_review.as_ref() {
                Some(TrimReview::Ready { start,end,pts_us,.. }) if matching => {
                    paint_frame(first,start); paint_frame(last,end); Some(*pts_us)
                }
                other => {
                    let status = match other {
                        Some(TrimReview::Failed { message,.. }) => *message,
                        _ if unconfirmed => t!("Clip save not confirmed"),
                        _ => t!("Loading…"),
                    };
                    for r in [first,last] {
                        paint::line(&p,r.center(),Align2::CENTER_CENTER,status,w::font(14.0*s),dim_col,r.width());
                    }
                    None
                }
            };
            let cursor_pts = match bp.media.trim_scrub.as_ref() {
                Some(TrimScrubReview::Ready { key,image,pts_us })
                    if scrub_current && !scrub_hold && Some(key)==scrub_key.as_ref() && key.source.current() => {
                    paint_frame(scrub,image); Some(*pts_us)
                }
                current => {
                    let status = if !scrub_current { t!("Preview unavailable") }
                        else if scrub_hold || scrub_key.is_none() { t!("Preview") }
                        else if matches!(current, Some(TrimScrubReview::Failed { key })
                            if Some(key)==scrub_key.as_ref()) { t!("Preview unavailable") }
                        else { t!("Loading…") };
                    paint::line(&p,scrub.center(),Align2::CENTER_CENTER,status,w::font(14.0*s),dim_col,scrub.width());
                    None
                }
            };
            for (tile,label,pts) in [(first,t!("Trim start"),times.map(|p|p[0])),
                (scrub,t!("Preview"),cursor_pts),(last,t!("Trim end"),times.map(|p|p[1]))] {
                let caption_p = p.with_clip_rect(caption_cell(tile).intersect(body_clip));
                paint::line(&caption_p,pos2(tile.left(),caption_y),Align2::LEFT_TOP,
                    label,w::font(14.0*s),dim_col,tile.width());
                if let Some(pts) = pts {
                    // Keep microsecond source PTS distinct from the selected
                    // cursor/endpoint millisecond, including a straddling VFR picture.
                    let text = format!("{:.6}s",pts as f64 / 1_000_000.0);
                    paint::line(&caption_p,pos2(tile.left(),caption_y+17.0*s),Align2::LEFT_TOP,
                        &text,w::font(14.0*s),dim_col,tile.width());
                }
            }

            // Motion playback uses the same immutable key, but never grants
            // endpoint review or export. A fresh explicit request can retire
            // the endpoint seek; it must wait for the actual worker lease to
            // release, not for the entire (now irrelevant) decode to finish.
            let preview_id = trim_control_id("preview-selection");
            let preview_rect = edge(inner.left(), y, inner.width());
            let waiting_preview = bp.media.trim.as_ref().is_some_and(|t|t.motion_request.is_some());
            let preview_eligible = source_current && !mutating && !unconfirmed
                && !f.app.recording_trim.is_pending()
                && current_key.as_ref().is_some_and(|key|
                    player::can_offer_selection(bp.media.album.as_ref(), bp.media.shared, key.range));
            let can_preview = preview_eligible && !waiting_preview;
            // Keep the waiting row in the same focus graph while rejecting
            // duplicate activations; a navigation/new edit can retire it.
            let preview_pressed = button(bp, preview_id, preview_rect,
                if waiting_preview { t!("Loading…") } else { t!("Preview selection (muted)") },
                preview_eligible, false, controls_clip);
            let preview = can_preview && preview_pressed;
            y += stride;

            let mut recheck = None;
            if has_jobs {
                // Stable by original job ID, not by a recycled row or the newly
                // opened default range. Each distinct original job is selectable.
                let idx = selected_job.and_then(|id| jobs.iter().position(|(job, _)| *job == id)).unwrap_or(0);
                let (job_id, old_range) = jobs[idx];
                let original = format!("{}–{} · #{job_id} ({}/{})",
                    format_trim_ms(old_range.start_ms), format_trim_ms(old_range.end_ms),
                    idx + 1, jobs.len());
                paint::line(&p, pos2(inner.center().x, y), Align2::CENTER_TOP, &original,
                    w::font(14.0 * s), title_col, inner.width());
                y += job_label_h;
                let left = edge(inner.left(), y, 44.0);
                let right = edge(inner.right() - 44.0, y, 44.0);
                let middle = Rect::from_min_max(pos2(left.right() + gap, y), pos2(right.left() - gap, y + btn_h));
                let prev_job = button(bp, trim_control_id("job-prev"), left, "‹",
                    !mutating && !waiting_preview && idx > 0, false, controls_clip);
                let next_job = button(bp, trim_control_id("job-next"), right, "›",
                    !mutating && !waiting_preview && idx + 1 < jobs.len(), false, controls_clip);
                if prev_job || next_job {
                    let index = if prev_job { idx - 1 } else { idx + 1 };
                    if let Some(trim) = bp.media.trim.as_mut() { trim.selected_recheck = Some(jobs[index].0); }
                    ui.ctx().request_repaint();
                }
                if button(bp, trim_control_id("job-check"), middle, t!("Check saved clip"),
                    !mutating && !waiting_preview && !prev_job && !next_job && !f.app.recording_trim.is_pending(), false, controls_clip)
                {
                    recheck = Some(job_id);
                }
                y += stride;
            }
            if retry {
                let rect = edge(inner.left(), y, inner.width());
                if button(bp, trim_retry_id(), rect, t!("Retry"), !mutating && !waiting_preview && recheck.is_none(), false, controls_clip) {
                    bp.media.trim_review = None;
                    if let Some(t) = bp.media.trim.as_mut() { t.prepare_motion_preview(); }
                    ui.ctx().request_repaint();
                }
            }

            let cancel_rect = edge(inner.left(), foot_y, tile_w);
            let export_rect = edge(cancel_rect.right() + gap, foot_y, tile_w);
            bp.preferred = Some(trim_cancel_id());
            let cancel = button(bp, trim_cancel_id(), cancel_rect, t!("Cancel"), true, false, clip);
            let review_presented = trim_review_presented(matching,
                previews_visible && captions_visible && pointer_live && ui.is_enabled() && ui.is_visible(),
                source_current, mutating);
            let export_available = review_presented && reviewed && !unconfirmed && !preview
                && !waiting_preview && recheck.is_none() && !f.app.recording_trim.is_pending();
            let export = button(bp, trim_export_id(), export_rect, t!("Export trimmed clip"), export_available, true, clip);
            bp.media.trim_body_nav = logical_nav.into_inner();
            // Only a previous complete frame can enable export. Drag/click,
            // any range change, dismissal and recheck cannot leak confirm to it.
            if cancel || dismissed {
                bp.media.cancel_trim(&mut bp.focus);
                ui.ctx().request_repaint();
            } else if (preview && can_preview) || waiting_preview {
                if preview && can_preview && recheck.is_none()
                    && let Some(current) = current_key.clone()
                    && bp.media.trim.as_mut().is_some_and(|draft|
                        draft.request_motion_preview(current, visit_identity))
                {
                    bp.media.trim_review = None; // retire its receiver and signal worker cancellation
                    bp.media.trim_scrub = None;
                }
                let visible = preview_eligible && pointer_live && recheck.is_none()
                    && !bp.focus.moved && media_d01_visible(ui, preview_rect, controls_clip);
                let endpoint_busy = TRIM_PREVIEW_BUSY.load(Ordering::Acquire);
                let current = bp.media.trim.as_mut().and_then(|draft|
                    draft.take_motion_preview(visit_identity, visible, endpoint_busy));
                if let Some(current) = current {
                    match player::Session::open_selection(&bp.media, f.app, ui.ctx(), current,
                        preview_id, bp.page_focus_epoch) {
                        Ok(session) => {
                            if let Some(draft) = bp.media.trim.as_mut() { draft.prepare_motion_preview(); }
                            bp.media.local_player = Some(session);
                        }
                        Err(reason) => { f.app.toast(f.now, reason, ""); }
                    }
                    ui.ctx().request_repaint();
                } else if bp.media.trim.as_ref().is_some_and(|t|t.motion_request.is_some()) {
                    ui.ctx().request_repaint_after(Duration::from_millis(35));
                } else {
                    // A retired request may not spontaneously start when the
                    // old worker exits. The ordinary endpoint review can restart.
                    ui.ctx().request_repaint();
                }
            } else if let Some(job_id) = recheck {
                if let Some(draft) = bp.media.trim.clone()
                    && let Some(admitted) = recheck_recording_trim(f.app, ui.ctx(), id, bp.page_focus_epoch,
                        &page, visible_source.as_deref(), draft, job_id)
                {
                    bp.media.finish_trim_submission(&mut bp.focus, admitted);
                    ui.ctx().request_repaint();
                    return f.view.height();
                }
            } else if export && export_available
                && let Some(current) = current_key
                && draft_key.as_ref() == Some(&current) && exact_review_ready(bp.media.trim_review.as_ref(), &current)
            {
                if let Some(draft) = bp.media.trim.clone() {
                    match start_recording_trim(f.app, ui.ctx(), id, bp.page_focus_epoch, draft, current) {
                        Ok(admitted) => bp.media.finish_trim_submission(&mut bp.focus, admitted),
                        Err(reason) => {
                            // This was a refusal before any job existed, not
                            // an in-flight export or a saved clip. Keep the
                            // exact draft and require another visible review.
                            if let Some(trim) = bp.media.trim.as_mut() {
                                trim.record_presentation(frame, false);
                            }
                            f.app.toast(f.now, reason, "");
                        }
                    }
                    ui.ctx().request_repaint();
                }
            } else if let Some(t) = bp.media.trim.as_mut() {
                if t.record_presentation(frame, review_presented) {
                    ui.ctx().request_repaint();
                }
                // Never poll endpoint failure while a pointer owns the rail.
                // This keeps the Retry row/layout stable through its last release.
                if scrub_hold && matches!(bp.media.trim_review, Some(TrimReview::Pending(_))) {
                    bp.media.trim_review = None;
                }
                let scrub_busy = bp.media.poll_trim_scrub(f.app,ui.ctx(),
                    if scrub_current { scrub_key } else { None }, scrub_hold);
                if !drag.blocking && !scrub_busy && !unconfirmed && pointer_live {
                    bp.media.poll_trim_review(f.app,ui.ctx());
                }
            }
            bp.media.update(f.app,ui.ctx(),id,false,false,None);
            return f.view.height();
        }
    }

    // Full-screen preview mode: Left/Right still step screenshots; closing restores focus cleanly.
    if bp.media.fullscreen {
        let cloud = bp.media.cloud_fullscreen.clone();
        if cloud.is_some() && (!steam_skin || !bp.media.cloud_viewer_current(f.app, id, same)
            || bp.media.steam_cloud_return.is_some_and(|plan| !plan.live_for(bp.page_focus_epoch)))
            || cloud.is_none() && same && bp.media.pending.is_none() && bp.media.texture.is_none()
                && !bp.media.refresh
        {
            if cloud.is_none() && same && steam_skin
                && bp.media.asset_return.as_ref().is_some_and(|a| supported(&a.path))
            {
                // End a vanished or failed local preview with feedback, not an
                // indefinite Loading frame or the title of a surviving neighbor.
                f.app.toast(f.now, t!("Preview unavailable"), "");
            }
            bp.media.close_fullscreen(&mut bp.focus);
            ui.ctx().request_repaint();
        } else {
            let s = f.s.min(area.height() / 460.0).min(area.width() / 490.0).max(0.1);
            let labels = fullscreen_toolbar_labels(i18n::language());
            let layout = fullscreen_toolbar_layout(ui, area, f.s, labels);
            let stage = layout.stage;
            let viewport = layout.viewport;
            let clip = ui.clip_rect();
            let close_id = fullscreen_close_id();
            bp.preferred = Some(close_id);

            let can_zoom_out = bp.media.fullscreen_view.can_zoom_out();
            let can_zoom_in = bp.media.fullscreen_view.can_zoom_in();
            let can_reset = !bp.media.fullscreen_view.is_default();

            let zoom_out_hit = bp.focus.item(ui, fullscreen_zoom_out_id(), layout.zoom_out, clip, Place::Page);
            let zoom_in_hit = bp.focus.item(ui, fullscreen_zoom_in_id(), layout.zoom_in, clip, Place::Page);
            let rotate_hit = bp.focus.item(ui, fullscreen_rotate_id(), layout.rotate, clip, Place::Page);
            let reset_hit = if can_reset {
                bp.focus.item(ui, fullscreen_reset_id(), layout.reset, clip, Place::Page)
            } else {
                shelf_hit(false, || unreachable!())
            };
            let close_hit = bp.focus.item(ui, close_id, layout.close, clip, Place::Page);

            let stage_resp = ui.interact(
                stage.intersect(clip),
                Id::unique("media-fullscreen-stage"),
                egui::Sense::click_and_drag(),
            );
            let stage_close = bp.media.fullscreen_view.is_default()
                && stage_resp.clicked()
                && !stage_resp.dragged()
                && !stage_resp.drag_stopped();
            let close_now = (close_hit.activated && !bp.focus.moved) || stage_close || f.x;
            if close_now {
                bp.media.close_fullscreen(&mut bp.focus);
                ui.ctx().request_repaint();
            } else {
                if zoom_out_hit.activated && !bp.focus.moved && can_zoom_out {
                    bp.media.fullscreen_view.zoom_out();
                    ui.ctx().request_repaint();
                } else if zoom_in_hit.activated && !bp.focus.moved && can_zoom_in {
                    bp.media.fullscreen_view.zoom_in();
                    ui.ctx().request_repaint();
                } else if rotate_hit.activated && !bp.focus.moved {
                    bp.media.fullscreen_view.rotate_cw();
                    ui.ctx().request_repaint();
                } else if can_reset && reset_hit.activated && !bp.focus.moved {
                    bp.media.fullscreen_view.reset();
                    restore_focus(&mut bp.focus, close_id);
                    ui.ctx().request_repaint();
                }

                if cloud.is_none() {
                    if same && f.lt {
                        bp.media.page_step = -1;
                        bp.media.fullscreen_view.reset();
                    }
                    if same && f.rt {
                        bp.media.page_step = 1;
                        bp.media.fullscreen_view.reset();
                    }
                    bp.media.update(f.app, ui.ctx(), id, false, false, None);
                }

                let mut cloud_status = None;
                let presented = if let Some(shot) = &cloud {
                    match cloud_viewer_texture(ui.ctx(), shot) {
                        CardThumb::Ready(tex, size) => Some((tex, size)),
                        CardThumb::Pending => {
                            cloud_status = Some(t!("Loading…"));
                            None
                        }
                        _ => {
                            cloud_status = Some(t!("Preview unavailable"));
                            None
                        }
                    }
                } else {
                    bp.media.presented_local_texture().map(|tex| (tex.id(), tex.size()))
                };

                if bp.media.fullscreen_view.is_zoomed()
                    && (stage_resp.dragged() || stage_resp.drag_delta() != Vec2::ZERO)
                    && let Some((_, tex_size)) = presented
                {
                    bp.media.fullscreen_view.apply_drag(
                        stage_resp.drag_delta(),
                        tex_size,
                        viewport.size(),
                    );
                    ui.ctx().request_repaint();
                }

                let p = ui.painter().with_clip_rect(area.intersect(clip));
                if steam_skin {
                    p.rect_filled(area, egui::CornerRadius::ZERO, steam_skin_views::STEAM_BG_DEEP);
                }
                if let Some((tex, size)) = presented {
                    let dst = bp.media.fullscreen_view.image_rect(size, viewport);
                    let img_painter = ui.painter().with_clip_rect(viewport.intersect(area).intersect(clip));
                    paint_fullscreen_texture(
                        &img_painter,
                        tex,
                        dst,
                        bp.media.fullscreen_view.quarter_turns,
                    );
                } else if let Some(msg) = cloud_status {
                    paint::line(&p, viewport.center(), Align2::CENTER_CENTER, msg, w::font(22.0 * s), steam_skin_views::STEAM_TEXT_SECONDARY, viewport.width());
                } else {
                    let load_col = if steam_skin { steam_skin_views::STEAM_TEXT_SECONDARY } else { f.t.text_dim };
                    paint::line(&p, viewport.center(), Align2::CENTER_CENTER, t!("Loading…"), w::font(22.0 * s), load_col, viewport.width());
                }
                let local_heading = (steam_skin && cloud.is_none())
                    .then(|| local_fullscreen_heading(stage, s));
                let view_suffix = bp.media.fullscreen_view.status_suffix();
                if let Some(shot) = &cloud {
                    let title = if let Some(suffix) = &view_suffix {
                        format!("{} · {}", shot.title, suffix)
                    } else {
                        shot.title.clone()
                    };
                    paint::line(&p, pos2(stage.center().x, stage.top() + 14.0 * s), Align2::CENTER_CENTER,
                        &title, w::font(18.0 * s), steam_skin_views::STEAM_TEXT_SECONDARY, stage.width());
                } else if let Some(a) = bp.media.album.as_ref().filter(|a| a.at < a.names.len()
                    && (!steam_skin || a.current_kind() != Some(MediaKind::Screenshot) || a.inspected.is_some())) {
                    let zoom_pct = (bp.media.fullscreen_view.zoom * 100.0).round() as u32;
                    let turns = bp.media.fullscreen_view.quarter_turns % 4;
                    let caption = cached_media_caption(
                        ui,
                        "sp-media-fullscreen-caption",
                        Id::unique(("fullscreen", a.at, a.names.len(), a.label.as_str(), zoom_pct, turns)),
                        || {
                            if let Some(suffix) = &view_suffix {
                                format!("{} / {} · {} · {}", a.at + 1, a.names.len(), a.label, suffix)
                            } else {
                                format!("{} / {} · {}", a.at + 1, a.names.len(), a.label)
                            }
                        },
                    );
                    let cap_col = if steam_skin { steam_skin_views::STEAM_TEXT_SECONDARY } else { f.t.text_dim };
                    let pos = pos2(stage.center().x, stage.top() + 14.0 * s);
                    if let Some((title_clip, _)) = local_heading {
                        if title_clip.width() >= 1.0 {
                            paint::line(&p.with_clip_rect(title_clip), pos, Align2::CENTER_CENTER,
                                &caption, w::font(18.0 * s), cap_col, title_clip.width());
                        }
                    } else {
                        paint::line(&p, pos, Align2::CENTER_CENTER, &caption, w::font(18.0 * s), cap_col, stage.width());
                    }
                }
                let buttons = [
                    (layout.zoom_out, icons::MINUS, labels[0], &zoom_out_hit, can_zoom_out),
                    (layout.zoom_in, icons::PLUS, labels[1], &zoom_in_hit, can_zoom_in),
                    (layout.rotate, icons::REFRESH, labels[2], &rotate_hit, true),
                    (layout.reset, icons::RESTORE, labels[3], &reset_hit, can_reset),
                    (layout.close, icons::X, labels[4], &close_hit, true),
                ];
                if steam_skin {
                    use super::super::steam_skin::SpPalette;
                    if let Some((_, badge_rect)) = local_heading {
                        let br = paint::radius(2.0 * s);
                        p.rect_filled(badge_rect, br, SpPalette::GREYNEUTRAL_6);
                        p.rect_stroke(badge_rect, br, egui::Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
                        paint::line(&p, badge_rect.center(), Align2::CENTER_CENTER, LOCAL_ONLY_BADGE_TEXT,
                            w::font_bold(11.5 * s), SpPalette::HIGH_EMPHASIS, badge_rect.width() - 8.0 * s);
                    }
                    let r = paint::radius(2.0 * s);
                    for (rect, icon, label, hit, enabled) in buttons {
                        let (fill, ink) = if hit.focused && enabled {
                            bp.focus.hide_ring();
                            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
                        } else if hit.focused {
                            bp.focus.hide_ring();
                            (SpPalette::GREYNEUTRAL_7, SpPalette::FIELD_LABEL)
                        } else if enabled {
                            (SpPalette::GREYNEUTRAL_7, SpPalette::HIGH_EMPHASIS)
                        } else {
                            (SpPalette::GREYNEUTRAL_6, SpPalette::FIELD_LABEL)
                        };
                        p.rect_filled(rect, r, fill);
                        let txt = format!("{icon}  {label}");
                        paint::line(&p, rect.center(), Align2::CENTER_CENTER, &txt, w::font_bold(15.0 * s), ink, (rect.width() - 20.0 * s).max(1.0));
                    }
                } else {
                    for (rect, icon, label, hit, enabled) in buttons {
                        let shown = paint::pill(ui, &f.t, rect, Some(icon), label, Kind::Secondary, hit, s, None);
                        if enabled && hit.focused {
                            bp.focus.ring_around(shown, shown.height() / 2.0);
                        }
                    }
                }
                return f.view.height();
            }
        }
    }

    if steam_skin {
        return page_steam(bp, ui, f, id, f.view, same);
    }

    let mut stage_area = area;
    // Left/right already turn pages. Stack actions vertically for up/down navigation.
    let scale = f.s.min(stage_area.height() / 540.0).min(stage_area.width() / 490.0).max(0.1);
    let (row_pitch, pill_h, pill_gap) = media_action_pill_metrics(scale);
    let selection_ready = bp.media.selection_ready(same);
    let has_inspected = selection_ready
        && bp.media.album.as_ref().is_some_and(|a| a.inspected.is_some() && a.at < a.names.len());
    let has_decoded = bp.media.texture.is_some() && has_inspected;
    let has_entry = selection_ready && bp.media.album.as_ref().is_some_and(|a| a.at < a.names.len());
    let (show_shared, show_share) = frame_controls(same, bp.media.shared, has_inspected);
    let show_play = has_inspected
        && bp.media.album.as_ref().is_some_and(|a| a.current_kind() == Some(MediaKind::Clip));
    let can_play = show_play && player::can_offer(bp.media.album.as_ref(), bp.media.shared);
    let trim_limit = show_play.then(|| trim_offer(bp.media.album.as_ref())).flatten();
    let show_trim = trim_limit.is_some();
    let show_delete = has_entry
        && !show_shared
        && bp.media.album.as_ref().is_some_and(|a| a.selected_id.is_some());
    if !bp.media.media_modal_open() {
        screenshot_action_direction(&mut bp.focus, show_share, show_delete);
    }
    let action_count = 2 + usize::from(can_choose_shared_source(id))
        + usize::from(show_share)
        + usize::from(show_play)
        + usize::from(show_trim)
        + usize::from(show_delete);
    stage_area.max.y = (stage_area.max.y - action_count as f32 * row_pitch).max(stage_area.top() + 120.0 * scale);

    let control = |bp: &mut BigPicture, slot: usize, id_idx: usize, icon: Option<&str>, label: &str, kind: Kind| {
        let pos = pos2(stage_area.left(), stage_area.bottom() + row_pitch * slot as f32 + pill_gap * 0.5);
        let rect = Rect::from_min_size(pos, vec2(stage_area.width(), pill_h));
        let hit = bp.focus.item(ui, control_id(id_idx), rect, ui.clip_rect(), Place::Page);
        let shown = paint::pill(ui, &f.t, rect, icon, label, kind, &hit, scale, None);
        if hit.focused { bp.focus.ring_around(shown, shown.height() / 2.0); }
        hit.activated && !bp.focus.moved
    };

    let (s, title_w) = header(stage_area.width(), f.s.min(stage_area.height() / 200.0));
    let shot_id = shot_focus_id();
    bp.preferred = Some(shot_id);
    let hit = bp.focus.item(ui, shot_id, stage_area, ui.clip_rect(), Place::Page);
    if hit.focused {
        bp.focus.ring_around(stage_area, 12.0 * scale);
    }

    let source_label = if show_shared { t!("Current account") } else { t!("Shared local screenshots") };
    let sort_label = format!("{} · {}", t!("Sort"), bp.media.sort.label());
    let tab_label = bp.media.tab.label();
    let mut slot = 0usize;
    let toggle = can_choose_shared_source(id) && control(bp, slot, 0, Some(icons::USER_SWITCH), source_label, Kind::Secondary);
    slot += usize::from(can_choose_shared_source(id));
    let cycle_tab = control(bp, slot, 4, Some(icons::FUNNEL), tab_label, Kind::Secondary);
    slot += 1;
    let cycle_sort = control(bp, slot, 1, Some(icons::SORT), &sort_label, Kind::Secondary);
    slot += 1;
    let share_req = show_share && {
        let pressed = control(bp, slot, 2, Some(icons::COPY), t!("Share screenshot path"), Kind::Secondary);
        slot += 1;
        pressed
    };
    let mut play_origin = clip_play_action_id();
    let mut play_req = show_play && {
        let pressed = if can_play {
            control(bp, slot, 8, Some(icons::PLAY), t!("Play video"), Kind::Primary)
        } else {
            let pos = pos2(stage_area.left(), stage_area.bottom() + row_pitch * slot as f32 + pill_gap * 0.5);
            let rect = Rect::from_min_size(pos, vec2(stage_area.width(), pill_h));
            let unavailable = shelf_hit(false, || unreachable!());
            let label = format!("{} · {}", t!("Play video"), player::disabled_reason());
            paint::pill(ui, &f.t, rect, Some(icons::PLAY), &label, Kind::Secondary, &unavailable, scale, None);
            false
        };
        slot += 1;
        pressed
    };
    let trim_req = if trim_limit.is_some() {
        let pressed=control(bp,slot,5,Some(icons::SLIDERS),t!("Trim clip"),Kind::Secondary);
        slot+=1;
        pressed
    }else{false};
    let delete_req = show_delete && {
        control(bp, slot, 3, Some(icons::TRASH), t!("Delete screenshot"), Kind::Danger)
    };
    let next_tab = cycle_tab.then(|| bp.media.tab.next()).or_else(|| same.then(|| bp.media.shoulder_tab(f.lb, f.rb)).flatten());

    if same && f.lt {
        bp.media.page_step = -1;
    } else if same && f.rt {
        bp.media.page_step = 1;
    }
    if same && f.y && !bp.focus.moved {
        bp.media.refresh = true;
    }

    if same && hit.activated && !bp.focus.moved {
        let pointer = hit.response.as_ref().filter(|r| r.clicked()).and_then(|r| r.interact_pointer_pos());
        if let Some(pos) = pointer {
            // Edge taps step previous/next; center tap opens full-screen preview.
            if pos.x < stage_area.left() + stage_area.width() * 0.25 {
                bp.media.step = -1;
            } else if pos.x > stage_area.right() - stage_area.width() * 0.25 {
                bp.media.step = 1;
            } else if show_play {
                play_req = can_play;
            } else if has_decoded {
                bp.media.open_fullscreen(&mut bp.focus, shot_id);
                ui.ctx().request_repaint();
                return f.view.height();
            }
        } else if show_play {
            play_origin = shot_id;
            play_req = can_play;
        } else if has_decoded {
            bp.media.open_fullscreen(&mut bp.focus, shot_id);
            ui.ctx().request_repaint();
            return f.view.height();
        } else if bp.media.failed || bp.media.shot_error.is_some() {
            bp.media.refresh = true;
        }
    }

    if play_req && can_play
        && bp.media.selection_ready(same)
        && !toggle
        && !cycle_sort
        && next_tab.is_none()
        && bp.media.step == 0
        && bp.media.page_step == 0
        && let Some(source_path) = bp.media.album.as_ref().and_then(Album::current_local_path)
    {
        bp.media.start_playback(play_origin, source_path, f, ui.ctx(), bp.page_focus_epoch);
    }

    if trim_req && bp.media.selection_ready(same) && !toggle && !cycle_sort
        && next_tab.is_none() && bp.media.step == 0 && bp.media.page_step == 0
        && trim_limit.is_some()
    {
        let pending_trim = bp.media.album.as_ref().and_then(|album|
            TrimModalState::open_owned(album, f.app.state.steam_id, id, clip_trim_action_id()));
        if let Some(trim_state) = pending_trim {
            bp.media.begin_trim(&mut bp.focus, trim_state);
            ui.ctx().request_repaint();
            return f.view.height();
        } else {f.app.toast(f.now,t!("Clip source changed before export"),"");}
    }

    // Open Delete / Share confirmation (default Cancel) against the currently visible shot.
    if bp.media.selection_ready(same) && !toggle && !cycle_sort
        && next_tab.is_none() && bp.media.step == 0 && bp.media.page_step == 0
    {
        let owner = f.app.state.steam_id;
        let shared = bp.media.shared;
        let requested = if share_req {
            Some((ConfirmKind::Share, control_id(2)))
        } else if delete_req {
            Some((ConfirmKind::Delete, control_id(3)))
        } else {
            None
        };
        if let Some((kind, origin)) = requested {
            let pending_confirm = bp.media.album.as_ref().and_then(|album| {
                ConfirmState::open_from_album(kind, owner, id, shared, album, origin)
            });
            if let Some(confirm) = pending_confirm {
                bp.media.begin_confirm(&mut bp.focus, confirm);
                ui.ctx().request_repaint();
                return f.view.height();
            } else {
                bp.media.refresh = true;
                f.app.toast(f.now, t!("Unable to load local media"), "");
            }
        }
    }

    let gallery = &mut bp.media;
    gallery.update(f.app, ui.ctx(), id, toggle, cycle_sort, next_tab);
    let p = ui.painter().with_clip_rect(stage_area.intersect(ui.clip_rect()));
    let title = f
        .app
        .state
        .app_name(id)
        .or_else(|| f.app.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.as_str()))
        .unwrap_or(t!("Screenshots"));
    let title = if gallery.shared { t!("Shared local screenshots") } else { title };
    let y = stage_area.top() + 23.0 * s;
    paint::line(&p, pos2(stage_area.left(), y), Align2::LEFT_CENTER, title, w::font_semibold(28.0 * s), f.t.text, title_w);
    paint::line(
        &p,
        pos2(stage_area.left(), y + 22.0 * s),
        Align2::LEFT_CENTER,
        t!("Local media only (never modifies Steam VDF)"),
        w::font(13.0 * s),
        f.t.text_dim,
        stage_area.width(),
    );
    let center = stage_area.shrink2(vec2(52.0 * s, 52.0 * s));
    let album = gallery.album.as_ref().filter(|a| a.at < a.names.len());
    if let Some(a) = album {
        let win = page_window(a.at, a.names.len(), PAGE_SIZE);
        let count = if win.total_pages > 1 {
            format!("{} · {} / {}", t!("Page {page} of {pages}", page = win.page + 1, pages = win.total_pages), a.at + 1, a.names.len())
        } else {
            format!("{} / {}", a.at + 1, a.names.len())
        };
        paint::line(
            &p,
            pos2(stage_area.right(), y),
            Align2::RIGHT_CENTER,
            &count,
            w::font(18.0 * s),
            f.t.text_dim,
            240.0 * s,
        );
        let label = &a.label;
        paint::line(
            &p,
            pos2(stage_area.center().x, stage_area.bottom() - 22.0 * s),
            Align2::CENTER_CENTER,
            label,
            w::font(19.0 * s),
            f.t.text_dim,
            stage_area.width(),
        );
        if a.names.len() > 1 {
            for (side, icon) in [(-1, icons::CARET_LEFT), (1, icons::CARET_RIGHT)] {
                let x = stage_area.center().x + side as f32 * (stage_area.width() * 0.5 - 24.0 * s);
                p.text(pos2(x, stage_area.center().y), Align2::CENTER_CENTER, icon, w::font(28.0 * s), f.t.text);
            }
            let page_len = win.end - win.start;
            if page_len > 1 {
                let dot_gap = 12.0 * s;
                let start_x = stage_area.center().x - (page_len - 1) as f32 * dot_gap * 0.5;
                let dot_y = stage_area.bottom() - 6.0 * s;
                for (offset, idx) in (win.start..win.end).enumerate() {
                    let active_dot = idx == a.at;
                    let radius = if active_dot { 3.5 * s } else { 2.5 * s };
                    let color = if active_dot { f.t.accent } else { f.t.text_dim.gamma_multiply(0.55) };
                    p.circle_filled(pos2(start_x + offset as f32 * dot_gap, dot_y), radius, color);
                }
            }
        }
    }
    if let Some(tex) = gallery.presented_local_texture() {
        let [w, h] = fit(tex.size(), center.width(), center.height());
        let dst = Rect::from_center_size(center.center(), vec2(w, h));
        p.image(tex.id(), dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else if album.is_some_and(|a| a.current_kind() == Some(MediaKind::Clip) && a.inspected.is_some()) {
        let meta_suffix = album
            .and_then(|a| a.current_size_bytes())
            .filter(|&sz| sz > 0)
            .map(|sz| {
                let duration = album.and_then(|a| a.durations.get(a.at).copied().flatten())
                    .map(format_clip_ms).unwrap_or_else(|| t!("Duration unknown").into());
                format!(
                    " · {} · {}",
                    duration,
                    recording::format_size_bytes(sz)
                )
            })
            .unwrap_or_default();
        let label = format!("{}  {}{meta_suffix}", icons::PLAY, t!("Game clips"));
        paint::line(&p, center.center(), Align2::CENTER_CENTER, &label, w::font_semibold(24.0 * s), f.t.accent, center.width());
    } else {
        let text = if gallery.pending.is_some() {
            t!("Loading…")
        } else if gallery.failed {
            t!("Unable to load local screenshots")
        } else if gallery.shot_error.is_some() || album.is_some() {
            t!("This screenshot file is missing or unreadable.")
        } else {
            t!("No screenshots yet")
        };
        paint::line(&p, center.center(), Align2::CENTER_CENTER, text, w::font(23.0 * s), f.t.text_dim, center.width());
    }
    f.view.height()
}

struct MediaD01Row {
    label: String,
    divider_after: bool,
    enabled: bool,
    action: MediaD01Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MediaD01Action {
    PickGame(AppId),
    GamePickerPage { page: usize, forward: bool, focus: Id },
    GamePickerEmpty,
    ToggleShared(bool),
    SetTab(MediaTab),
    CycleSort,
    ToggleViewMode,
    OpenOptions,
    PlayVideo,
    OpenFullscreen,
    TrimClip,
    CopyFullClip,
    ReturnedClip(u64),
    CropScreenshot,
    SharePath,
    DeleteShot,
    Recording(MediaRecordingAction),
    ConfirmManualDiscard { ticket:u64, review:u64 },
    CancelManualDiscard { review:u64 },
    RecordingStatus,
    Refresh,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MediaD01Scope {
    owner: u64,
    login: u64,
    visit: u64,
    online: bool,
    game: AppId,
}

struct MediaD01Parent {
    action: MediaD01Action,
    scroll: f32,
}

// Remember the exact local origin, independent of the current selection or
// the current row position. The path distinguishes the authorized roots.
#[derive(Clone)]
struct MediaD01Origin {
    name: std::ffi::OsString,
    source: EntrySource,
    path: Option<PathBuf>,
    stamp: Option<FileStamp>,
}

// A terminal's actual path is only a candidate. Rejoin the exact owner/job
// manifest and inspect that very row on the existing album worker.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordingArrival {
    scope: recording::RecordingScope,
    job_id: u64,
    path: PathBuf,
    duration_ms: u64,
}

impl RecordingArrival {
    fn from_receipt(owner: u64, game: AppId, receipt: &recording::RecordingSaveReceipt) -> Option<Self> {
        let scope = receipt.scope.as_ref()?;
        let path = receipt.result.as_ref().ok()?;
        let duration_ms = receipt.duration_ms.filter(|ms| *ms != 0)?;
        let (tag, _) = local::media_manager::recording_in_scope(path.file_name()?, Some(scope.app_id))?;
        (owner != 0 && scope.account == owner && scope.app_id != 0 && scope.session != 0
            && !scope.output.is_empty() && (game == 0 || game == scope.app_id)
            && receipt.requested_app_id == Some(scope.app_id) && receipt.job_id != 0
            && tag == Some(scope.app_id) && path.is_absolute())
            .then(|| Self { scope: scope.clone(), job_id: receipt.job_id, path: path.clone(), duration_ms })
    }

    fn load_into(
        &self, album: &mut Album, current: impl Fn() -> bool,
        thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
    ) -> Option<Option<egui::ColorImage>> {
        self.load_into_verified(album, None, current, thumbnail)
    }

    fn load_into_verified(
        &self, album: &mut Album, expected: Option<&recording::RecordingAssetReceipt>,
        current: impl Fn() -> bool,
        thumbnail: impl FnMut(&Path, FileStamp) -> Option<egui::ColorImage>,
    ) -> Option<Option<egui::ColorImage>> {
        let root = album.recordings_path.clone()?;
        if self.path.parent() != Some(root.as_path()) { return None; }
        let mut hits = album.sources.iter().enumerate().filter(|&(i, source)|
            *source == EntrySource::Recordings && album.entry_path(i).as_deref() == Some(self.path.as_path()));
        let index = hits.next()?.0;
        if hits.next().is_some() { return None; }
        let origin = MediaD01Origin::capture(album, index)?;
        let asset = recording::checked_recording_publication(&root, &self.scope,
            self.job_id, &self.path, &current)?;
        if asset.duration_ms != self.duration_ms || expected.is_some_and(|proof| proof != &asset) {
            return None;
        }
        let before = album.at;
        let image = album.load_d01_target_with(&origin, thumbnail).ok()?;
        let same_publication = expected.is_none_or(|proof|
            recording::checked_recording_publication(&root, &self.scope,
                self.job_id, &self.path, &current).as_ref() == Some(proof));
        if current() && same_publication && origin.is_prepared(album)
            && recording::owned_recording_stamp_current(&asset) {
            Some(image)
        } else {
            album.at = before; // ordinary browse selection, never substitute for the receipt
            album.inspected = None;
            album.selected_id = None;
            None
        }
    }
}

impl MediaD01Origin {
    fn capture(album: &Album, index: usize) -> Option<Self> {
        Some(Self {
            name: album.names.get(index)?.clone(),
            source: *album.sources.get(index)?,
            path: album.entry_path(index),
            stamp: album.thumb_stamps.get(index).copied().flatten(),
        })
    }

    fn find(&self, album: &Album) -> Option<usize> {
        let stamp = self.stamp?;
        let mut matches = album.names.iter().enumerate().filter(|(index, name)| {
            let current = album.sources.get(*index).copied();
            // GameShots' ordinal can change across scans; the root path cannot.
            let source_matches = current == Some(self.source) || self.path.is_some()
                && matches!((self.source, current), (EntrySource::GameShots(_), Some(EntrySource::GameShots(_))));
            *name == &self.name && source_matches
                && album.thumb_stamps.get(*index).copied().flatten() == Some(stamp)
                && album.entry_path(*index).as_deref() == self.path.as_deref()
        });
        let first = matches.next()?.0;
        matches.next().is_none().then_some(first)
    }

    fn requested_index(&self, album: &Album) -> Option<usize> {
        self.path.as_ref()?;
        self.find(album)
    }

    fn for_passive_preview(&self, album: &Album, previous: usize, front: bool) -> Option<Self> {
        if front && self.path.as_deref().is_some_and(supported) {
            self.requested_index(album).map(|_| self.clone())
        } else {
            self.exact_or_distinct(album, previous)
        }
    }

    fn exact_or_distinct(&self, album: &Album, previous: usize) -> Option<Self> {
        if self.requested_index(album).is_some() { return Some(self.clone()); }
        let path = self.path.as_deref()?;
        let index = media_asset_return_index(path, self.stamp?, previous,
            (0..album.names.len()).filter_map(|i| {
                let candidate = album.entry_path(i)?;
                if candidate.as_path() == path { return None; }
                Some((i, candidate, album.thumb_stamps.get(i).copied().flatten()?))
            }))?;
        Self::capture(album, index)
    }

    fn is_prepared(&self, album: &Album) -> bool {
        let Some(stamp) = self.stamp else { return false; };
        self.requested_index(album) == Some(album.at) && album.inspected == Some(stamp)
            && album.selected_id == Some(FileIdentity(stamp.0, stamp.1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MediaGameCatalogKey {
    scope: MediaD01Scope,
    local_revision: u64,
    apps_revision: u64,
    inventory_revision: u64,
    preferences_revision: u64,
    has_library: bool,
    language: i18n::Lang,
}

struct MediaGameCatalog {
    key: MediaGameCatalogKey,
    current_title: String,
    generation: u64,
    games: Vec<(AppId, String)>,
    source_ids: Vec<AppId>,
    query: String,
    matched: Vec<usize>,
    duplicate_names: std::collections::HashSet<String>,
}

impl MediaGameCatalog {
    #[cfg(test)]
    fn for_key<'a>(
        cache: &'a mut Option<Self>,
        key: MediaGameCatalogKey,
        current_title: &str,
        build: impl FnOnce() -> Vec<(AppId, String)>,
    ) -> &'a Self {
        Self::for_sources(cache, key, current_title, Vec::new(), "", build)
    }

    fn for_sources<'a>(
        cache: &'a mut Option<Self>, key: MediaGameCatalogKey, current_title: &str,
        source_ids: Vec<AppId>, query: &str, build: impl FnOnce() -> Vec<(AppId, String)>,
    ) -> &'a Self {
        if cache.as_ref().is_none_or(|hit| hit.key != key || hit.current_title != current_title
            || hit.source_ids != source_ids) {
            let mut games = build();
            games.retain(|(id, _)| *id != 0);
            for (id, name) in &mut games {
                if nonblank_media_name(Some(name.as_str())).is_none() {
                    *name = media_game_display_name(*id, None);
                }
            }
            sort_media_game_candidates(&mut games, key.scope.game);
            let mut seen = std::collections::HashSet::new();
            let duplicate_names = games.iter().filter_map(|(_, label)| {
                let name = label.to_lowercase();
                (!seen.insert(name.clone())).then_some(name)
            }).collect();
            *cache = Some(Self {
                key, current_title: current_title.to_owned(),
                generation: next_media_d01_instance(), games, source_ids,
                query: String::new(), matched: Vec::new(), duplicate_names,
            });
        }
        let catalog = cache.as_mut().expect("the current catalog was supplied");
        let normalized = query.trim().to_lowercase();
        if catalog.query != normalized {
            catalog.query = normalized;
            catalog.matched = catalog.games.iter().enumerate().filter_map(|(index, (id, name))| {
                let plain = name.to_lowercase();
                (plain.contains(&catalog.query) || id.to_string().contains(&catalog.query)
                    || catalog.duplicate_names.contains(&plain)
                        && format!("app #{id} · {plain}").contains(&catalog.query)).then_some(index)
            }).collect();
            catalog.generation = next_media_d01_instance();
        }
        catalog
    }

    fn len(&self, shared_offered: bool) -> usize {
        if self.query.is_empty() { self.games.len() + 1 + usize::from(shared_offered) }
        else { self.matched.len() }
    }

    fn action_at(&self, index: usize, shared_offered: bool, shared: bool) -> Option<MediaD01Action> {
        if !self.query.is_empty() {
            self.matched.get(index).and_then(|&pos| self.games.get(pos))
                .map(|(id, _)| MediaD01Action::PickGame(*id))
        } else if index == 0 {
            Some(MediaD01Action::PickGame(0))
        } else if let Some((id, _)) = self.games.get(index - 1) {
            Some(MediaD01Action::PickGame(*id))
        } else if shared_offered && index == self.games.len() + 1 {
            Some(MediaD01Action::ToggleShared(!shared))
        } else {
            None
        }
    }

    fn visible_row(&self, index: usize, shared_offered: bool, shared: bool) -> Option<MediaD01Row> {
        let action = self.action_at(index, shared_offered, shared)?;
        let (label, selected) = match action {
            MediaD01Action::PickGame(0) => (t!("All Games").to_owned(), self.key.scope.game == 0),
            MediaD01Action::PickGame(id) => {
                let pos = if self.query.is_empty() { index.checked_sub(1)? } else { *self.matched.get(index)? };
                let (_, name) = self.games.get(pos)?;
                let label = if self.duplicate_names.contains(&name.to_lowercase()) {
                    format!("App #{id} · {name}")
                } else { name.clone() };
                (label, id == self.key.scope.game && !shared)
            }
            MediaD01Action::ToggleShared(_) => (t!("Shared local screenshots").to_owned(), shared),
            _ => return None,
        };
        let label = if selected { format!("{}  {label}", icons::CHECK) } else { label };
        Some(MediaD01Row { label, divider_after: false, enabled: true, action })
    }
}

fn accepted_media_game_ids<'a>(scope: MediaD01Scope, same: bool, shared: bool,
    rows: impl IntoIterator<Item = &'a SteamMediaRow>) -> Vec<AppId> {
    if !same || shared || scope.owner as u32 == 0 { return Vec::new(); }
    let mut ids: Vec<_> = rows.into_iter().filter_map(|row| {
        let id = row.app_id.filter(|&id| id != 0 && (scope.game == 0 || scope.game == id))?;
        if row.cloud.as_ref().is_some_and(|shot| scope.online && shot.owner == scope.owner && shot.app_id == id)
            || row.cloud.is_none() && row.thumb.is_some() { Some(id) }
        else { None }
    }).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn media_game_search_id() -> Id { Id::unique("media-game-picker-search") }
fn media_game_clear_id() -> Id { Id::unique("media-game-picker-clear") }

fn media_d01_action_id(overlay: SteamMediaOverlay, action: MediaD01Action) -> Id {
    Id::unique(("media-steam-d01-action", overlay as u8, action))
}

// Use semantic action identity instead of a recycled viewport row number.
fn media_game_picker_row_id(action: MediaD01Action) -> Id {
    if action == MediaD01Action::PickGame(0) {
        steam_overlay_row_id(SteamMediaOverlay::SelectGame, 0)
    } else {
        Id::unique(("media-steam-game-picker", action))
    }
}

fn media_d01_rows_identity(rows: &[MediaD01Row]) -> Id {
    Id::new(rows.iter().map(|row| (
        row.action, row.enabled, row.divider_after, row.label.as_str(),
    )).collect::<Vec<_>>())
}

fn sort_media_game_candidates(candidates: &mut [(AppId, String)], current: AppId) {
    candidates.sort_by_cached_key(|(id, name)| (*id != current, name.to_lowercase(), *id));
}

fn media_d01_menu_body_budget(
    height: f32, scale: f32, header_h: f32, row_h: f32, div_h: f32,
) -> f32 {
    let available = (height - header_h).max(0.0);
    // Prefer the usual outer margin, but keep a full scroll row and footer
    // before spending scarce viewport height on that margin.
    (available - 80.0 * scale).max(2.0 * (row_h + div_h)).min(available)
}

// Keep the actual modal's width and wrapped row measurement together for
// narrow-view assertions; ordinary game picker pagination is unchanged.
fn media_d01_menu_width(layout_width: f32, scale: f32) -> f32 {
    (320.0 * scale).min((layout_width - 32.0 * scale).max(200.0))
        .min(layout_width.max(0.0))
}

fn media_d01_wrapped_label(
    painter: &egui::Painter, label: &str, scale: f32, text_width: f32, max_row: f32,
) -> Option<Arc<egui::Galley>> {
    let galley = painter.layout(label.to_owned(), w::font(16.0 * scale), Color32::PLACEHOLDER, text_width);
    (galley.rows.len() > 1 && galley.size().y + 8.0 * scale <= max_row).then_some(galley)
}

fn media_discard_review_galley(painter:&egui::Painter,label:&str,scale:f32,text_width:f32)->Arc<egui::Galley>{
    painter.layout(label.to_owned(),w::font(16.0*scale),Color32::PLACEHOLDER,text_width.max(1.0))
}

fn media_d01_body_offsets(
    rows: &[MediaD01Row], heights: &[f32], divider: f32,
) -> (Vec<(f32, f32, bool)>, f32) {
    let mut y = 0.0;
    let spans = rows.iter().zip(heights).enumerate().map(|(index, (row, height))| {
        // The final separator belongs to the fixed CTA, not scrolled content.
        let divided = index + 1 < rows.len() && row.divider_after;
        let (top, bottom) = (y, y + height);
        y = bottom + if divided { divider } else { 0.0 };
        (top, bottom, divided)
    }).collect();
    (spans, y)
}

fn media_d01_body_rect(card: Rect, header: f32, row: f32, div: f32, has_body: bool) -> Rect {
    let top = (card.top() + header + div).min(card.bottom());
    let bottom = if has_body { (card.bottom() - row - div).max(top) } else { top };
    Rect::from_min_max(pos2(card.left(), top), pos2(card.right(), bottom))
}

fn media_d01_list_row_rect(view: Rect, span: (f32, f32, bool), offset: f32) -> Rect {
    let near = |a: f32, b: f32| (a - b).abs() <= 1.0e-3;
    let top = view.top() + (span.0 - offset);
    let bottom = view.top() + (span.1 - offset);
    // Snap only arithmetic round-off to the same edge for paint and hit;
    // no partially visible semantic row is registered as a button.
    let top = if near(top, view.top()) { view.top() } else { top };
    let bottom = if near(bottom, view.bottom()) { view.bottom() } else { bottom };
    Rect::from_min_max(pos2(view.left(), top), pos2(view.right(), bottom))
}

fn media_d01_reveal_offset(offset: f32, span: (f32, f32, bool), height: f32) -> f32 {
    let (start, end, _) = span;
    if start < offset || end - start > height {
        start
    } else if end > offset + height {
        end - height
    } else {
        offset
    }
}

fn media_game_picker_body_budget(height: f32, scale: f32, header_h: f32, row_h: f32, div_h: f32) -> f32 {
    // Reclaim the outer padding before losing a complete game/nav/Cancel row.
    let available = (height - header_h).max(0.0);
    (available - 80.0 * scale).max(3.0 * row_h + div_h).min(available)
}

struct MediaGamePickerPage {
    index: usize,
    count: usize,
    per_page: usize,
}

impl MediaGamePickerPage {
    fn new(total: usize, visible_rows: usize, requested: usize) -> Self {
        // One row is permanently reserved for Cancel. A paged menu reserves
        // one more for the pair of navigation buttons. PAGE_SIZE counts
        // games, in addition to the All Games source on the first page.
        let inline = visible_rows.saturating_sub(1).clamp(1, PAGE_SIZE + 1);
        let per_page = if total > inline {
            inline.min(visible_rows.saturating_sub(2).max(1))
        } else {
            inline
        };
        let count = total.div_ceil(per_page).max(1);
        Self { index: requested.min(count - 1), count, per_page }
    }

    fn range(&self, total: usize) -> std::ops::Range<usize> {
        let first = self.index * self.per_page;
        first..(first + self.per_page).min(total)
    }

    fn adjacent(&self, forward: bool) -> Option<usize> {
        if forward {
            (self.index + 1 < self.count).then_some(self.index + 1)
        } else {
            self.index.checked_sub(1)
        }
    }
}

enum MediaListEntry {
    DateHeader {
        rect: Rect,
        label: String,
    },
    GameSubheader {
        rect: Rect,
        app_id: Option<AppId>,
        game_name: String,
    },
    Item {
        row_idx: usize,
        layout: steam_skin_views::MediaListRowLayout,
    },
}

/// SteamOS Game Mode 4-column `316.5×176` (`r=0px`) Local Media Gallery (`y = header_bottom + 16*vs = 56 CSS px`)
/// + Dual-Card List view with date group headers (`16px fw=800 #67707B`) and game subheaders (`24×24` icon +
/// `14px fw=500 #67707B`). Zero redundant top/bottom inline control bars: `Select Game (X)`, `Filters (Y)`,
/// and `Options (Start / F9)` live cleanly in Footer hints + centered `D01` context menu overlays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MediaRecordingAction {
    Review, Confirm, Cancel, Stop, SaveRecent(std::time::Instant, u64),
    SaveManual(u64), DiscardManual(u64),
}

impl MediaRecordingAction {
    fn root(self) -> Option<super::super::RecordingUiAction> {
        use super::super::RecordingUiAction as Ui;
        Some(match self {
            Self::Review => Ui::Review, Self::Confirm => Ui::Confirm, Self::Cancel => Ui::Cancel,
            Self::Stop => Ui::Revoke,
            // A typed duration/ticket can identify a row, but Media cannot
            // spend a replay. The ROOT live route is Hotkey-only and the
            // separate covered-replay route is QAM-only.
            Self::SaveRecent(_, _) => return None,
            Self::SaveManual(ticket) => Ui::SaveManual(ticket),
            // This is the first, harmless AskDiscard row. Only the private
            // separate review can produce a destructive root action.
            Self::DiscardManual(_) => return None,
        })
    }
}

fn manual_recording_choices(ticket: u64) -> [(&'static str, MediaRecordingAction); 2] {
    [(t!("Save"), MediaRecordingAction::SaveManual(ticket)),
        (t!("Discard"), MediaRecordingAction::DiscardManual(ticket))]
}

struct MediaRecordingProjection {
    scope: recording::RecordingScope,
    login_epoch: u64,
    reviewing: bool,
    rows: Vec<MediaD01Row>,
}

#[derive(Clone, PartialEq, Eq)]
struct MediaManualDiscardKey {
    menu:MediaD01Scope,
    recording:recording::RecordingScope,
    ticket:u64,
}

impl MediaRecordingProjection {
    fn manual_discard_key(&self,menu:MediaD01Scope,ticket:u64)->Option<MediaManualDiscardKey>{
        (ticket!=0 && menu.owner!=0 && menu.login!=0 && self.login_epoch==menu.login
            && self.scope.account==menu.owner && self.scope.app_id!=0 && self.scope.session!=0 && !self.scope.output.is_empty()
            && (menu.game==0 || self.scope.app_id==menu.game) && !self.reviewing
            && self.rows.iter().any(|row|row.enabled&&row.action==MediaD01Action::Recording(MediaRecordingAction::DiscardManual(ticket))))
            .then(||MediaManualDiscardKey{menu,recording:self.scope.clone(),ticket})
    }
}

#[derive(Clone,Copy,PartialEq)]
struct MediaDiscardWitness { identity:Id,rect:Rect,frame:u64,focused:bool }

struct MediaManualDiscardReview {
    key:MediaManualDiscardKey,
    viewport:egui::ViewportId,
    parent_instance:u64,
    parent_focus:Id,
    parent_scroll:f32,
    instance:u64,
    opened:u64,
    last_frame:u64,
    started:f64,
    deadline:f64,
    warning_seen:Option<Id>,
    neutral:Option<(Id,u64)>,
    previous:Option<MediaDiscardWitness>,
    pointer:Option<(MediaDiscardWitness,Option<TimelineTouch>)>,
    confirmed:Option<u64>,
}
impl MediaManualDiscardReview {
    fn confirm_action(&self)->MediaD01Action{
        MediaD01Action::ConfirmManualDiscard{ticket:self.key.ticket,review:self.instance}
    }
    fn cancel_action(&self)->MediaD01Action{
        MediaD01Action::CancelManualDiscard{review:self.instance}
    }
    fn current(&self,menu:MediaD01Scope,instance:u64,viewport:egui::ViewportId,frame:u64,
        now:f64,projection:Option<&MediaRecordingProjection>,front:bool)->bool{
        front && instance==self.instance && self.parent_instance!=self.instance
            && viewport==self.viewport && menu==self.key.menu
            && (frame==self.last_frame || self.last_frame.checked_add(1)==Some(frame))
            && now.is_finite() && now>=self.started && now<self.deadline
            && projection.and_then(|rec|rec.manual_discard_key(menu,self.key.ticket)).as_ref()==Some(&self.key)
    }
    fn notice_warning(&mut self,geometry:Id,frame:u64,fully_visible:bool,first_pass:bool){
        if !first_pass{return;}
        if self.warning_seen!=Some(geometry){
            self.warning_seen=None;
        }
        if frame>self.opened && fully_visible{self.warning_seen=Some(geometry);}
    }
    /// Requires a previous fully painted confirm row and an independently
    /// released/neutral frame. Track the actual initiating touch contact,
    /// not egui's unified pointer click alone.
    fn confirm_input(&mut self,identity:Id,geometry:Id,frame:u64,rect:Rect,ready:bool,
        first_pass:bool,focused:bool,moved:bool,activated:bool,clicked:bool,
        controller_busy:bool,key_down:bool,released:bool,pointer:TimelinePointerSample)->bool{
        if !first_pass || self.confirmed.is_some(){return false;}
        if !ready || !pointer.live || self.warning_seen!=Some(geometry) || moved {
            self.neutral=None;self.previous=None;self.pointer=None;self.confirmed=None;
            return false;
        }
        let prior=self.previous.filter(|p|p.identity==identity && p.rect==rect
            && p.frame.checked_add(1)==Some(frame));
        if prior.is_none(){self.neutral=None;self.pointer=None;}
        let busy=pointer.pressed || pointer.down || released || pointer.touch_start || pointer.touch_end;
        let allowed=frame>self.opened && self.neutral.is_some_and(|(seen,at)|seen==identity && frame>at)
            && self.confirmed.is_none();
        let sample=MediaDiscardWitness{identity,rect,frame,focused};
        if pointer.pressed || pointer.touch_start {
            self.pointer=None;
            if allowed && prior.is_some() && pointer.captured_press && pointer.down && !released
                && !pointer.touch_end && (pointer.touch.is_none() || pointer.touch_start)
                && !controller_busy && !key_down{
                self.pointer=Some((sample,pointer.touch));
            }
        } else if let Some((w,touch))=self.pointer {
            if w.identity!=identity || w.rect!=rect || (pointer.touch.is_some() && pointer.touch!=touch)
                || (!pointer.down && !released){self.pointer=None;}
        }
        let pointer_ok=allowed && released && !pointer.pressed && !pointer.touch_start
            && clicked && activated && !controller_busy && !key_down && pointer.released_x.is_some() && prior.is_some()
            && self.pointer.is_some_and(|(w,touch)|w.identity==identity&&w.rect==rect&&w.frame<frame
                && touch==pointer.touch && (touch.is_none()||pointer.touch_end));
        if released || pointer.touch_end {self.pointer=None;}
        let pad_ok=allowed && !busy && controller_busy && activated && focused && prior.is_some_and(|p|p.focused);
        if !busy && !controller_busy && !key_down && !activated && frame>self.opened
            && self.neutral.is_none(){self.neutral=Some((identity,frame));}
        self.previous=Some(sample);
        if pointer_ok || pad_ok {
            self.confirmed=Some(frame);self.pointer=None;true
        }else{false}
    }
    fn rows(&self)->Vec<MediaD01Row>{
        vec![
            MediaD01Row{label:t!("Discard this recording? This cannot be undone.").into(),
                divider_after:true,enabled:false,action:MediaD01Action::RecordingStatus},
            MediaD01Row{label:t!("Discard recording").into(),divider_after:false,
                enabled:true,action:self.confirm_action()},
            MediaD01Row{label:t!("Cancel").into(),divider_after:false,enabled:true,action:self.cancel_action()},
        ]
    }
}

fn media_manual_discard_front(bp:&BigPicture,ui:&Ui,id:AppId,same:bool)->bool{
    same && bp.active && bp.page()==Page::Media(id) && bp.is_steam_skin()
        && ui.is_enabled() && ui.is_visible() && ui.opacity()>=0.99
        && super::super::handoff::focused(ui.ctx()) && !bp.pin_modal_open()
        && !bp.is_lock_screen_active() && !bp.osk_open() && bp.menu.is_none()
        && bp.quick_access.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.launch_dialog && !bp.guide_chord_sheet
        && ui.input(|i|i.raw.focused && i.viewport().focused!=Some(false)
            && i.viewport().minimized!=Some(true)
            && !i.raw.events.iter().any(|e|matches!(e,egui::Event::WindowFocused(false))))
}

fn media_recording_projection(app: &SteamApp, view_game: AppId) -> Option<MediaRecordingProjection> {
    use crate::app::client_lifecycle::RecordingSurface;
    use recording::{RecordingMode, RecordingState};
    let launch = super::super::recording_identity(app)?;
    if view_game != 0 && view_game != launch.1 { return None; }
    let login_epoch = app.state.launch_epoch;
    let now = std::time::Instant::now();
    let ui = &app.recording_ui;
    if !ui.matches_session(launch.0, login_epoch, Some(launch)) { return None; }
    let scope = ui.sealed(Some(launch),now).or_else(||ui.target(Some(launch)))?.clone();
    let target = ui.target(Some(launch));
    // Same existing nonblocking managed projection, with an optional scoped
    // readback of a real closed interval in the same manager guard. Neither
    // call initializes the manager, warms the backend or grants a save.
    let readback = (|| {
        let manager = RecordingManager::try_global()?.try_lock().ok()?;
        let control = super::super::project_recording_controls(app, RecordingSurface::Media, &manager, true)?;
        let active_background = control.mode == RecordingMode::Background && control.can_revoke
            && target == Some(&scope) && control.app_id == Some(scope.app_id)
            && matches!(control.state.as_ref(), Some(RecordingState::Recording { app_id: Some(game), .. }) if *game == scope.app_id)
            && !ui.recent_busy(Some(launch)) && !control.reviewing && !control.awaiting_return && !control.review_elsewhere;
        let capability = active_background.then(|| manager.scope_capability_readback(&scope)).flatten();
        let live_replay = media_live_replay_available(&control, &scope, target, capability,
            ui.recent_busy(Some(launch)), active_background && recording::cached_clip_export_supported());
        Some((control, live_replay))
    })();
    let Some((control, live_replay)) = readback else {
        // Don't borrow permissions or a former frame's enabled control when
        // the manager is busy. Retain a disabled status at the actual route.
        return Some(MediaRecordingProjection { scope, login_epoch,
            reviewing:ui.is_reviewing(RecordingSurface::Media),
            rows:vec![MediaD01Row { label:t!("Recording is busy").into(),
                divider_after:false,enabled:false,action:MediaD01Action::RecordingStatus }] });
    };
    if control.mode == RecordingMode::Off {
        if app.demo || app.exiting || app.recording_private_surface() {
            return None;
        }
        return media_recording_off_projection(ui, view_game, launch, login_epoch, &scope, now);
    }
    let reviewing = control.reviewing;
    let rows = media_recording_rows(&control, &scope, target, live_replay);
    Some(MediaRecordingProjection { scope, login_epoch, reviewing, rows })
}

// Mode changes retire the ordinary notice and all actions, but ROOT keeps the
// exact previously admitted job for passive readback. Never fall back to a
// generic manager Saving phase, a former output, or the All Games bucket.
fn media_recording_off_projection(
    ui: &crate::app::client_lifecycle::RecordingUiLifecycle,
    view_game: AppId,
    launch: crate::app::client_lifecycle::RecordingIdentity,
    login_epoch: u64,
    scope: &recording::RecordingScope,
    now: Instant,
) -> Option<MediaRecordingProjection> {
    if view_game != launch.1 || !scope.valid() || ui.target(Some(launch)) != Some(scope) {
        return None;
    }
    let (admitted, job, recent) = ui.settings_save_reentry(launch, login_epoch, now)?;
    if admitted != scope || job == 0 {
        return None;
    }
    Some(MediaRecordingProjection {
        scope: scope.clone(),
        login_epoch,
        reviewing: false,
        rows: vec![MediaD01Row {
            label: media_recording_receipt_label(recent),
            divider_after: false,
            enabled: false,
            action: MediaD01Action::RecordingStatus,
        }],
    })
}

fn media_current_recording_target(control: &super::super::RecordingControlSnapshot,
    scope: &recording::RecordingScope, target: Option<&recording::RecordingScope>) -> bool {
    scope.valid() && target == Some(scope) && control.app_id == Some(scope.app_id)
}

fn media_live_replay_available(control: &super::super::RecordingControlSnapshot,
    scope: &recording::RecordingScope, target: Option<&recording::RecordingScope>,
    capability: Option<recording::RecordingCapabilityReadback>, busy: bool, tools: bool) -> bool {
    use crate::app::client_lifecycle::RecentRecordingState;
    use recording::{RecordingMode, RecordingReadbackPhase, RecordingState};
    media_current_recording_target(control, scope, target)
        && control.mode == RecordingMode::Background && control.can_revoke
        && !control.reviewing && !control.awaiting_return && !control.review_elsewhere
        && !busy && tools && !matches!(control.recent, Some(RecentRecordingState::Saving))
        && matches!((control.state.as_ref(), capability),
            (Some(RecordingState::Recording { app_id: Some(game), started_unix_secs }),
             Some(read)) if *game == scope.app_id
                && matches!(read.phase, RecordingReadbackPhase::Healthy { started_unix_secs: started } if started == *started_unix_secs)
                && read.sealed_replay_ms.is_some_and(|ms| ms > 0))
}

fn media_recording_rows(control: &super::super::RecordingControlSnapshot,
    scope: &recording::RecordingScope, target: Option<&recording::RecordingScope>, live_replay: bool) -> Vec<MediaD01Row> {
    use crate::app::client_lifecycle::RecentRecordingState;
    use recording::{RecordingMode, RecordingState};
    let mut rows = Vec::new();
    if control.mode == RecordingMode::Off { return rows; }
    let current = media_current_recording_target(control, scope, target);
    let recent = current.then_some(control.recent).flatten();
    let mut add = |label: String, action: Option<MediaRecordingAction>| {
        rows.push(MediaD01Row { label, divider_after: false, enabled: action.is_some(),
            action: action.map_or(MediaD01Action::RecordingStatus, MediaD01Action::Recording) });
    };
    let manual = control.mode == RecordingMode::Manual;
    let start = || if manual { t!("Start recording") } else { t!("Start background recording") };
    if control.reviewing {
        add(t!("Record only this game, without audio").into(), None);
        add(t!("Allow video recording for this game").into(), Some(MediaRecordingAction::Confirm));
        add(t!("Cancel").into(), Some(MediaRecordingAction::Cancel));
    } else if control.awaiting_return {
        add(t!("Return to the game to start recording").into(), None);
    } else if control.review_elsewhere {
        add(t!("Recording is busy").into(), None);
    } else if matches!(recent, Some(RecentRecordingState::Saving)) {
        // The scoped recent job is authoritative; do not also emit the
        // manager's Saving phase or a stale stop/save/record instruction.
        add(media_recording_receipt_label(RecentRecordingState::Saving), None);
    } else {
        if let Some(recent) = recent {
            add(media_recording_receipt_label(recent), None);
        }
        if manual && let Some(ticket) = control.manual_ticket {
            // Already closed. Preserve the existing ticket-bound Save and
            // first AskDiscard rows; neither is a second Stop or a replay.
            for (label, action) in manual_recording_choices(ticket) { add(label.into(), Some(action)); }
        } else if !current {
            add(t!("Recording state changed").into(), None);
        } else {
            match control.state.as_ref() {
                Some(RecordingState::Recording { app_id: Some(game), .. }) if *game == scope.app_id && control.can_revoke => {
                    if !manual && live_replay {
                        // Informational only, after actual live closed footage
                        // and current export capability. No Media replay ticket.
                        let (label, _) = media_background_replay_row(false, None, None);
                        add(label, None);
                    }
                    add((if manual { t!("Stop and save recording") } else { t!("Stop recording") }).into(),
                        Some(MediaRecordingAction::Stop));
                }
                Some(RecordingState::Saving) => {
                    if recent.is_none() { add(t!("Saving").into(), None); }
                }
                Some(RecordingState::Unavailable { reason }) => {
                    add(recording::capture_unavailable_label(reason).into(), None);
                    if control.can_review { add(start().into(), Some(MediaRecordingAction::Review)); }
                }
                Some(RecordingState::Idle) | None if control.can_review =>
                    add(start().into(), Some(MediaRecordingAction::Review)),
                Some(RecordingState::Idle) => {
                    if recent.is_none() { add(t!("No active recording").into(), None); }
                }
                _ => add(t!("Recording state changed").into(), None),
            }
        }
    }
    rows
}

fn media_recording_receipt_label(recent: crate::app::client_lifecycle::RecentRecordingState) -> String {
    use crate::app::client_lifecycle::RecentRecordingState;
    match recent {
        RecentRecordingState::Saving => t!("Saving").into(),
        RecentRecordingState::Saved { duration_ms } =>
            format!("{} ({})", t!("Clip saved"), media_recording_duration(duration_ms)),
        RecentRecordingState::Failed { reason } =>
            format!("{}: {}", t!("Recording save not confirmed"), reason.message()),
    }
}

fn media_recording_duration(ms:u64)->String {
    // Subsecond clips retain their existing explicitly millisecond readout;
    // all longer receipts use the gallery's lossless fractional formatter.
    if ms < 1000 { format!("{ms} ms") } else { format_clip_ms(ms) }
}

fn media_background_replay_row(can_save:bool,ticket:Option<std::time::Instant>,duration:Option<u64>)
    ->(String,Option<MediaRecordingAction>){
    // The production Media caller only selects the instruction after
    // proving a live route; no covered ticket is admitted on this surface.
    // Keep the exact duration/identity formatter for the prior regression
    // fixtures; even a synthetic SaveRecent cannot produce a Media action.
    if let Some((ticket,ms))=can_save.then_some(ticket).flatten().zip(duration).filter(|(_,ms)|*ms>0){
        let full_ms = u64::from(recording::DEFAULT_CLIP_DURATION_SECS) * 1000;
        let actual_ms = ms.min(full_ms);
        // The advertised 30s entry is truthful only for a full sealed buffer.
        // A short buffer uses the existing localized Save action and its exact
        // available duration. Same-ticket changes still retire old releases by
        // action identity, not merely by the painted label.
        let save = if actual_ms == full_ms { t!("Save 30s clip") } else { t!("Save") };
        (format!("{} ({})",save,media_recording_duration(actual_ms)),
            Some(MediaRecordingAction::SaveRecent(ticket,actual_ms)))
    }else{
        (t!("Return to the game and press Guide + Select to save a clip.").into(),None)
    }
}

fn cancel_media_recording_review(app: &mut SteamApp) {
    if app.recording_ui.is_reviewing(crate::app::client_lifecycle::RecordingSurface::Media) {
        app.recording_ui.cancel_unconfirmed();
    }
}

fn steam_row_matches_active(row: &SteamMediaRow, album: Option<&Album>, active_idx: usize) -> bool {
    if row.cloud.is_some() || row.index != active_idx {
        return false;
    }
    let Some(album) = album else { return false; };
    if active_idx >= album.names.len() {
        return false;
    }
    match &row.thumb {
        Some(key) => {
            album.inspected == Some(key.stamp)
                && album.entry_path(active_idx).as_deref() == Some(key.path.as_path())
        }
        None => album.inspected.is_some(),
    }
}

fn nonblank_media_name(name: Option<&str>) -> Option<&str> {
    name.map(str::trim).filter(|name| !name.is_empty())
}

fn media_game_display_name(id: AppId, known: Option<&str>) -> String {
    nonblank_media_name(known).map(str::to_owned).unwrap_or_else(|| format!("App #{id}"))
}

fn known_steam_media_game_name(app: &SteamApp, id: AppId) -> Option<&str> {
    if id == 0 { return Some(t!("All Games")); }
    nonblank_media_name(app.state.app_name(id)).or_else(||
        app.local.games.iter().filter(|g| g.app_id == id)
            .find_map(|g| nonblank_media_name(Some(&g.name))))
}

fn page_steam(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, area: Rect, same: bool) -> f32 {
    use super::super::steam_skin::SpPalette;

    let scale = super::steam_views_scale(bp, ui, f);
    let scope = MediaD01Scope {
        owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
        visit: bp.page_focus_epoch, online: f.app.state.online(), game: id,
    };
    let retired_overlay = bp.media.steam_overlay.is_some()
        && (!same || bp.media.d01_scope.is_some_and(|old| old != scope));
    if retired_overlay {
        if bp.media.game_picker_keyboard { bp.osk.reset_focus(); }
        bp.media.forget_steam_overlay();
        bp.media.pending_focus = None;
        bp.focus.take_press();
        restore_focus(&mut bp.focus, shot_focus_id());
    }
    let overlay = bp.media.steam_overlay;
    let mut old_cancel_edge = std::mem::take(&mut bp.media.d01_cancel_edge);
    let browse = !retired_overlay && !old_cancel_edge && !bp.media.asset_return_pending
        && ui.is_enabled() && overlay.is_none() && !bp.media.filter_dropdown_open;
    let base_ready = same && !bp.media.asset_return_pending && bp.media.steam_shelf_return.is_none()
        && bp.media.pending.is_none()
        && !bp.media.has_open_confirm()
        && bp.media.pending_playback.is_none()
        && bp.media.local_player.is_none();
    let has_inspected = base_ready
        && bp.media.album.as_ref().is_some_and(|a| a.inspected.is_some() && a.at < a.names.len());
    let has_decoded = bp.media.texture.is_some() && has_inspected;
    let has_entry = base_ready && bp.media.album.as_ref().is_some_and(|a| a.at < a.names.len());
    let (show_shared, show_share) = frame_controls(same, bp.media.shared, has_inspected);
    let show_play = has_inspected
        && bp.media.album.as_ref().is_some_and(|a| a.current_kind() == Some(MediaKind::Clip));
    let can_play = show_play && player::can_offer(bp.media.album.as_ref(), bp.media.shared);
    let trim_limit = show_play.then(|| trim_offer(bp.media.album.as_ref())).flatten();
    let can_trim = trim_limit.is_some();
    let show_delete = has_entry
        && !show_shared
        && bp.media.album.as_ref().is_some_and(|a| a.selected_id.is_some());
    if overlay != Some(SteamMediaOverlay::Options) || !same {
        cancel_media_recording_review(f.app);
    }
    let rec = (same && overlay == Some(SteamMediaOverlay::Options))
        .then(||media_recording_projection(f.app,id)).flatten();
    let frame=ui.ctx().cumulative_frame_nr();
    let discard_front=media_manual_discard_front(bp,ui,id,same);
    if bp.media.manual_discard_review.as_ref().is_some_and(|review|
        !review.current(scope,bp.media.d01_instance,ui.ctx().viewport_id(),frame,f.now,rec.as_ref(),discard_front)){
        bp.media.cancel_steam_overlay(&mut bp.focus);
        // Do not let a stale confirmation's input hit the returned Options.
        old_cancel_edge=true;
        ui.ctx().request_repaint();
    }else if let Some(review)=bp.media.manual_discard_review.as_mut(){
        review.last_frame=frame;
    }

    let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    // Align with `tb1d1.media.grid` / `tb1d1.media.list`: deep `#0E141B` SteamOS canvas.
    p.rect_filled(area, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

    let known_name = |app_id| known_steam_media_game_name(f.app, app_id);
    let resolve_game_name = |app_id| media_game_display_name(app_id, known_name(app_id));
    let game_title = resolve_game_name(id);
    let total_shots = bp.media.album.as_ref().filter(|_| same).map_or(0, |a| a.names.len());
    // Do not clamp the explicit no-selection marker or an empty album to row 0.
    let active_idx = bp.media.album.as_ref().filter(|_| same).map_or(usize::MAX, |a| {
        if a.at == usize::MAX || a.names.is_empty() { usize::MAX } else { a.at.min(a.names.len() - 1) }
    });
    let page = bp.media.page_paint(same, id, &game_title, steam_album_window(total_shots), total_shots);
    let cloud_query = bp.media.cloud_query(f.app, id, same);
    let mut cloud_coverage = if same && !show_shared && !scope.online
        && matches!(bp.media.tab, MediaTab::All | MediaTab::Screenshots) {
        CloudGalleryCoverage::Offline
    } else { CloudGalleryCoverage::NotRequested };
    let shelf = if let Some(query) = cloud_query.as_ref() {
        let (pages, coverage) = query.coverage(&f.app.state.hub);
        cloud_coverage = coverage;
        let next = match coverage {
            CloudGalleryCoverage::Pending(number) => Some((number, query.key(number))),
            _ => None,
        };
        if bp.media.cloud_asked.as_ref().is_some_and(|key| f.app.state.hub.files.contains_key(key)) {
            bp.media.cloud_asked = None;
        }
        if let Some((page, key)) = next
            && bp.media.cloud_asked.as_deref() != Some(key.as_str()) {
            bp.media.cloud_asked = Some(key);
            f.app.client.send(Command::Hub(client::hub::Request::UserFiles {
                steam_id: query.owner,
                kind: client::hub::FileKind::Screenshots,
                filter: query.filter,
                page,
                language: query.language.clone(),
            }));
        }
        bp.media.cloud_projection.project(CloudProjectionKey {
            scope, query: query.key(1), tab: bp.media.tab, sort: bp.media.sort,
        }, &pages, &page, bp.media.album.as_ref().filter(|_| same), &known_name)
    } else {
        bp.media.cloud_asked = None;
        bp.media.cloud_projection.clear();
        None
    };
    // The order contains positions only into these live, immutable inputs.
    // All existing focus/reveal and file actions still use their original IDs.
    let page_items: Vec<_> = match shelf.as_deref() {
        Some(shelf) => shelf.rows(&page.rows).collect(),
        None => page.rows.iter().collect(),
    };
    let pad_x = (steam_skin_views::MEDIA_GRID_PAD_X_CSS * scale).min(area.width() * 0.12);
    let view_mode = bp.media.view_mode;
    let partial_cloud = !page_items.is_empty() && matches!(cloud_coverage,
        CloudGalleryCoverage::Offline | CloudGalleryCoverage::Pending(_) | CloudGalleryCoverage::Failed(_) | CloudGalleryCoverage::Bounded { .. });
    let cloud_status_h = if partial_cloud { (44.0 * scale).max(44.0).min(area.height().max(0.0)) } else { 0.0 };
    let grid_area = Rect::from_min_max(pos2(area.left(), area.top() + cloud_status_h), area.max);
    let viewport_top = cloud_status_h + match view_mode {
        steam_skin_views::MediaViewMode::Grid => {
            area.top() + steam_skin_views::MEDIA_GRID_TOP_OFFSET_CSS * scale
        }
        steam_skin_views::MediaViewMode::List => area.top() + 3.0 * scale,
    };
    let viewport = Rect::from_min_max(
        pos2(area.left() + pad_x, viewport_top.min(area.bottom())),
        pos2((area.right() - pad_x).max(area.left() + pad_x), area.bottom()),
    );
    let grid_clip = viewport.intersect(p.clip_rect());
    let grid_p = p.with_clip_rect(grid_clip);
    // Return focus and paint use the same visible Retry button admission.
    let cloud_failed = matches!(cloud_coverage, CloudGalleryCoverage::Failed(_));
    let local_retry = media_retry_enabled(browse, same, bp.media.pending.is_some(), bp.media.failed, bp.media.shot_error);
    let cloud_retry = browse && same && cloud_failed;
    let mut retry_cloud_requested = false;
    let retry_rect = (page_items.is_empty() && (local_retry || cloud_retry))
        .then(|| {
            let size = vec2((260.0 * scale).min(viewport.width()), (48.0 * scale).max(44.0));
            let center = pos2(viewport.center().x,
                (viewport.center().y + 48.0 * scale).min(viewport.bottom() - size.y / 2.0));
            Rect::from_center_size(center, size)
        }).filter(|rect| media_d01_visible(ui, *rect, grid_clip));

    if partial_cloud {
        let status_rect = Rect::from_min_size(pos2(viewport.left(), area.top()),
            vec2(viewport.width(), cloud_status_h)).intersect(p.clip_rect());
        let message = cloud_coverage_message(cloud_coverage).unwrap_or_default();
        let retry_width = (150.0 * scale).min(status_rect.width() * 0.40);
        let retry = Rect::from_min_max(pos2(status_rect.right() - retry_width, status_rect.top()), status_rect.max);
        let message_rect = if cloud_failed { Rect::from_min_max(status_rect.min, pos2(retry.left(), status_rect.bottom())) }
            else { status_rect };
        paint::line(&p, message_rect.left_center(), Align2::LEFT_CENTER, &message,
            w::font(16.0 * scale), steam_skin_views::STEAM_TEXT_SECONDARY, message_rect.width());
        if cloud_retry && media_d01_visible(ui, retry, status_rect) {
            let hit = super::super::steam_ui::primitives::sp_button(ui, &mut bp.focus, shot_focus_id(),
                retry, status_rect, None, t!("Retry"), super::super::steam_ui::primitives::SpButtonKind::Neutral, None, scale);
            if hit.activated && !bp.focus.moved && !f.lb && !f.rb && !f.x && !f.y && !f.start && f.lt == f.rt {
                retry_cloud_requested = true;
            }
        }
    }

    let view_key = (view_mode, bp.media.sort, bp.media.tab);
    let previous_view = bp.media.steam_grid_window.replace(view_key);
    let page_changed = previous_view != Some(view_key);
    let same_projection_scope = previous_view.is_some_and(|(_, sort, tab)| (sort, tab) == (view_key.1, view_key.2));
    let returning = if same && browse && grid_clip.is_finite() && grid_clip.is_positive() {
        bp.media.steam_shelf_return.take().map(|plan| {
            if plan.live_for(bp.page_focus_epoch) {
                plan.resolve(&page_items, retry_rect.is_some())
            } else {
                (steam_shelf_neutral_focus(retry_rect.is_some()), None, None)
            }
        })
    } else {
        None
    };
    if page_changed && !same_projection_scope && returning.is_none() && bp.media.steam_shelf_return.is_none() {
        bp.media.steam_grid_offset = 0.0;
    }
    if let Some((id, _, _)) = returning {
        // An automatic close can queue its opener in this paint pass.
        // Do not let that old ID supersede the resolved destination next pass.
        bp.media.pending_focus = None;
        restore_focus(&mut bp.focus, id);
        bp.preferred = Some(id);
    }
    let old_offset = bp.media.steam_grid_offset;
    let geometry = (viewport, grid_clip, scale);
    let geometry_changed=bp.media.steam_grid_geometry!=Some(geometry);
    bp.media.steam_grid_geometry=Some(geometry);
    let grid = SteamGridWindow::new(grid_area,
        if view_mode == steam_skin_views::MediaViewMode::Grid { page_items.len() } else { 0 }, scale);
    // Bind both the visible layout and input to path+stamp IDs, not array
    // positions. A recording arriving during a contact invalidates the old hit.
    let mut focused_pos = None;
    let shelf_signature = {
        use std::hash::{Hash, Hasher};
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        page_items.len().hash(&mut digest);
        for (pos, row) in page_items.iter().enumerate() {
            let id = row.focus_id();
            id.hash(&mut digest);
            if bp.focus.current == Some(id) && focused_pos.is_none() { focused_pos = Some(pos); }
        }
        digest.finish()
    };
    let inventory_changed = bp.media.steam_shelf_signature.replace(shelf_signature) != Some(shelf_signature);
    let retired_focus = browse && returning.is_none() && focused_pos.is_none()
        && bp.media.steam_grid_focus.is_some_and(|(id, _)| bp.focus.current == Some(id));
    let mut neighbor_fraction = None;
    if retired_focus {
        // Only a witnessed, distinct neighbor from the new snapshot may
        // receive focus. Do not inspect it or replay the previous activation.
        let gone = bp.focus.current;
        focused_pos = bp.media.steam_shelf_focus_origin.as_ref()
            .filter(|(id, _, _)| Some(*id) == gone).and_then(|(_, origin, previous)| {
                let album = bp.media.album.as_ref()?;
                let candidate = origin.exact_or_distinct(album, *previous)?;
                steam_shelf_position(&page_items, album.tile_focus_id(candidate.requested_index(album)?))
            });
        neighbor_fraction = bp.media.steam_shelf_focus_anchor
            .filter(|(id, _)| Some(*id) == gone).map(|(_, y)| y);
        let target = focused_pos.map(|pos| page_items[pos].focus_id())
            .unwrap_or_else(|| steam_shelf_neutral_focus(retry_rect.is_some()));
        restore_focus(&mut bp.focus, target);
        bp.preferred = Some(target);
        ui.ctx().request_repaint();
    }
    let force_reveal = returning.is_some() || retired_focus;
    let interact = browse && !force_reveal && bp.media.steam_shelf_return.is_none()
        && !(page_changed && same_projection_scope);
    // A shoulder tab edge owns this frame, before any old tile can open.
    let requested_tab = bp.media.browse_tab_edge(&mut bp.focus, interact, same, f.lb, f.rb);
    // An arriving snapshot can move a still-focused local identity on screen.
    let focus_location = bp.focus.current.zip(focused_pos);
    let focus_changed = bp.media.steam_grid_focus != focus_location;
    bp.media.steam_grid_focus = focus_location;

    // Build List view timeline interleaved with official date group headers (`16px fw=800 #67707B`)
    // and game subheaders (`24×24` icon + `14px fw=500 #67707B`).
    let mut list_entries: Vec<MediaListEntry> = Vec::new();
    let mut list_item_positions: Vec<usize> = Vec::new();
    if view_mode == steam_skin_views::MediaViewMode::List && !page_items.is_empty() {
        let now_unix = recording::now_unix_secs();
        let row_h = (steam_skin_views::MEDIA_LIST_ROW_HEIGHT_CSS * scale)
            .max(steam_skin_views::MIN_INTERACTIVE_HEIGHT);
        let date_h = steam_skin_views::MEDIA_LIST_DATE_HEADER_H_CSS * scale;
        let game_h = steam_skin_views::MEDIA_LIST_GAME_SUBHEADER_H_CSS * scale;
        let mut ly = viewport.top();
        let mut last_date: Option<String> = None;
        let mut last_game: Option<(Option<AppId>, String)> = None;

        for (row_idx, row) in page_items.iter().enumerate() {
            let date_label = format_media_date_group(media_row_time(row, bp.media.album.as_ref()), now_unix, local_media_epoch);
            let item_game = media_row_game_name(row, &resolve_game_name);
            let date_changed = last_date.as_deref() != Some(date_label.as_str());
            if date_changed {
                if last_date.is_some() {
                    ly += 14.0 * scale;
                }
                let rect = Rect::from_min_size(pos2(viewport.left(), ly), vec2(viewport.width(), date_h));
                list_entries.push(MediaListEntry::DateHeader {
                    rect,
                    label: date_label.clone(),
                });
                ly = rect.bottom() + 6.0 * scale;
                last_date = Some(date_label);
                last_game = None;
            }
            if last_game
                .as_ref()
                .is_none_or(|(prev_id, prev_name)| *prev_id != row.app_id || prev_name != &item_game)
            {
                let rect = Rect::from_min_size(pos2(viewport.left(), ly), vec2(viewport.width(), game_h));
                list_entries.push(MediaListEntry::GameSubheader {
                    rect,
                    app_id: row.app_id,
                    game_name: item_game.clone(),
                });
                ly = rect.bottom() + 6.0 * scale;
                last_game = Some((row.app_id, item_game));
            }
            let container = Rect::from_min_size(pos2(viewport.left(), ly), vec2(viewport.width(), row_h));
            let layout = steam_skin_views::layout_media_list_single_row(container, scale);
            list_item_positions.push(list_entries.len());
            list_entries.push(MediaListEntry::Item { row_idx, layout });
            ly = container.bottom() + 8.0 * scale;
        }
    }

    let content_bottom_rel = match view_mode {
        steam_skin_views::MediaViewMode::Grid => {
            grid.count.checked_sub(1).and_then(|i| grid.tile(i, 0.0)).map(|t| t.rect.bottom() - viewport.top())
        }
        steam_skin_views::MediaViewMode::List => list_entries.last().map(|entry| match entry {
            MediaListEntry::DateHeader { rect, .. }
            | MediaListEntry::GameSubheader { rect, .. } => rect.bottom() - viewport.top(),
            MediaListEntry::Item { layout, .. } => layout.container.bottom() - viewport.top(),
        }),
    };
    let item_rect = |pos: usize| match view_mode {
        steam_skin_views::MediaViewMode::Grid => grid.tile(pos, 0.0).map(|tile| tile.rect),
        steam_skin_views::MediaViewMode::List => list_item_positions
            .get(pos)
            .and_then(|&entry_idx| list_entries.get(entry_idx))
            .and_then(|entry| match entry {
                MediaListEntry::Item { layout, .. } => Some(layout.container),
                _ => None,
            }),
    };
    if let Some(content_h) = content_bottom_rel {
        // Scroll in the visible region, not a partly covered nominal viewport.
        let view_height = grid_clip.height();
        let content_h = (content_h - (grid_clip.top() - viewport.top())).max(0.0);
        let allow_scroll = same && browse;
        let wheel = ui.input(|i| {
            if i.pointer.hover_pos().is_some_and(|pt| grid_clip.contains(pt)) {
                i.smooth_scroll_delta.y
            } else {
                0.0
            }
        });
        let manual = if allow_scroll && interact {
            (if focused_pos.is_some() { f.stick_scroll } else { 0.0 }) - wheel
        } else {
            0.0
        };
        let reflow = same_projection_scope && (page_changed || geometry_changed || inventory_changed);
        let reveal_pos = if let Some((_, pos, _)) = returning {
            pos
        } else if allow_scroll && (retired_focus || reflow || geometry_changed
            || !bp.focus.by_pointer && (bp.focus.moved || focus_changed || page_changed)) {
            focused_pos.or_else(|| {
                if page_changed && !same_projection_scope && !retired_focus {
                    page_items.iter().position(|row| row.cloud.is_none() && row.index == active_idx)
                } else {
                    None
                }
            })
        } else {
            None
        };
        let reveal = reveal_pos.and_then(&item_rect)
            .map(|rect| (rect.top() - grid_clip.top(), rect.bottom() - grid_clip.top()));
        let fraction = if let Some((_, _, fraction)) = returning {
            fraction
        } else if retired_focus {
            neighbor_fraction
        } else if reflow && manual == 0.0 && !bp.focus.moved {
            bp.media.steam_shelf_focus_anchor
                .filter(|(target, _)| bp.focus.current == Some(*target)).map(|(_, y)| y)
        } else {
            None
        };
        bp.media.steam_grid_offset = if force_reveal || fraction.is_some() {
            steam_shelf_restore_offset(old_offset, view_height, content_h, reveal, fraction)
        } else {
            steam_grid_scroll(old_offset, view_height, content_h, manual, reveal)
        };
        if browse && same {
            bp.media.steam_shelf_anchor = page_items.iter().enumerate()
                .find(|(_, row)| row.cloud.is_none() && row.index == active_idx)
                .and_then(|(pos, row)| {
                    let shown = item_rect(pos)?.translate(vec2(0.0, -bp.media.steam_grid_offset));
                    steam_shelf_fraction(shown, grid_clip).map(|y| (row.focus_id(), y))
                });
        }
        let shift = vec2(0.0, -bp.media.steam_grid_offset);
        match view_mode {
            steam_skin_views::MediaViewMode::Grid => {} // tiles are projected at the final offset below
            steam_skin_views::MediaViewMode::List => {
                for entry in &mut list_entries {
                    match entry {
                        MediaListEntry::DateHeader { rect, .. }
                        | MediaListEntry::GameSubheader { rect, .. } => {
                            *rect = rect.translate(shift);
                        }
                        MediaListEntry::Item { layout, .. } => {
                            layout.container = layout.container.translate(shift);
                            layout.left_card = layout.left_card.translate(shift);
                            layout.right_card = layout.right_card.translate(shift);
                            layout.thumb_rect = layout.thumb_rect.translate(shift);
                            layout.local_badge_rect = layout.local_badge_rect.translate(shift);
                        }
                    }
                }
            }
        }
    } else {
        bp.media.steam_grid_offset = 0.0;
        bp.media.steam_shelf_anchor = None;
    }
    let scrolled = bp.media.steam_grid_offset != old_offset;
    if scrolled { ui.ctx().request_repaint(); }
    let projection_changed = page_changed || geometry_changed || inventory_changed || force_reveal || scrolled;
    let pointer_busy = ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released());
    let pointer_fenced = steam_shelf_input_fence(&mut bp.media.steam_shelf_pointer_fence,
        projection_changed || !browse, pointer_busy);
    if browse && projection_changed { bp.focus.take_press(); }
    if browse && pointer_fenced { bp.focus.retire_drawer_pointer_for_repaint(); }

    // Focus neighbors are registered offscreen, but only the final clipped
    // grid/list window is authorized to admit a decoded tile.
    let visible_positions: Vec<_> = if !same { Vec::new() } else { match view_mode {
        steam_skin_views::MediaViewMode::Grid =>
            grid.near_view(grid_clip, bp.media.steam_grid_offset)
                .filter(|&i| grid.tile(i, bp.media.steam_grid_offset)
                    .is_some_and(|t| t.rect.intersect(grid_clip).is_positive())).collect(),
        steam_skin_views::MediaViewMode::List => list_entries.iter().filter_map(|entry| match entry {
            MediaListEntry::Item { row_idx, layout } if layout.thumb_rect.intersect(grid_clip).is_positive() => Some(*row_idx),
            _ => None,
        }).collect(),
    }};
    let window: Vec<_> = visible_positions.into_iter()
        .filter_map(|i| page_items.get(i).and_then(|row| row.thumb.as_ref().map(|key| (row.index, key))))
        .collect();
    bp.media.poll_visible_shot_versions(f.app, ui.ctx(), &window);
    let keys: Vec<_> = window.iter().map(|(_, key)| *key).collect();
    bp.media.card_thumbs.begin_window(bp.page_focus_epoch, &keys);
    let album = bp.media.album.as_ref();
    let source_changed = bp.media.card_thumbs.poll_checked(ui.ctx(), |key| {
        window.iter().find(|(_, visible)| *visible == key)
            .and_then(|(index, _)| album?.entry_dir(*index))
            .is_some_and(|(dir, root)| current_card_key(root, dir, key))
    });
    if source_changed { bp.media.refresh = true; }
    let mut tile_play_origin: Option<Id> = None;
    let mut open_options_for_tile: Option<(usize, Id, Option<f32>)> = None;
    let mut focus_anchor = None;
    if !page_items.is_empty() {
        match view_mode {
            steam_skin_views::MediaViewMode::Grid => {
                for pos in grid.indices(grid_clip, bp.media.steam_grid_offset, focused_pos) {
                    let row = page_items[pos];
                    let Some(tile) = grid.tile(pos, bp.media.steam_grid_offset) else { continue; };
                    let abs_idx = row.index;
                    let tile_id = row.focus_id();
                    if browse && !force_reveal && (row.cloud.is_none() && abs_idx == active_idx
                        || page.rows.is_empty() && page_items.first().is_some_and(|first| first.focus_id() == tile_id)) {
                        bp.preferred = Some(tile_id);
                    }
                    let tile_hit = shelf_hit(browse, || {
                        bp.focus.item(ui, tile_id, tile.rect, grid_clip, Place::Page)
                    });
                    if tile_hit.focused {
                        bp.focus.hide_ring();
                        focus_anchor = steam_shelf_fraction(tile.rect, grid_clip).map(|y| (tile_id, y));
                    }
                    if interact && requested_tab.is_none() && bp.media.selection_ready(same) && row.cloud.is_none()
                        && row.thumb.is_some()
                        && tile_hit.response.as_ref().is_some_and(egui::Response::secondary_clicked)
                    {
                        open_options_for_tile =
                            Some((abs_idx, tile_id, steam_shelf_fraction(tile.rect, grid_clip)));
                    }
                    // Offscreen neighbors exist only in the navigation graph.
                    if !tile.rect.intersect(grid_clip).is_positive() { continue; }
                    let thumb = Some(row.cloud.as_ref().map_or_else(
                                || bp.media.visible_card_thumb(row, f.app, ui.ctx()),
                                |shot| cloud_texture(ui.ctx(), shot.thumb_url())));
                    let preview = match thumb {
                        Some(CardThumb::Ready(tex, size)) => steam_skin_views::MediaGridPreview::Texture(tex, size),
                        Some(CardThumb::Pending) => steam_skin_views::MediaGridPreview::Pending,
                        _ => steam_skin_views::MediaGridPreview::Unavailable,
                    };
                    steam_skin_views::paint_media_grid_tile(
                        &grid_p,
                        &tile,
                        preview,
                        row.recording_duration.as_deref(),
                        tile_hit.focused,
                        scale,
                    );
                    if row.cloud.is_some() { paint_card_status(&grid_p, tile.rect, thumb, scale); }
                    if interact && requested_tab.is_none() && tile_hit.activated && !bp.focus.moved {
                        if let Some(shot) = &row.cloud {
                            if same && !bp.media.media_modal_open() && bp.media.open_cloud_fullscreen(
                                &mut bp.focus, shot, steam_shelf_fraction(tile.rect, grid_clip), bp.page_focus_epoch)
                            {
                                ui.ctx().request_repaint();
                                return f.view.height();
                            }
                            continue;
                        }
                        if !bp.media.selection_ready(same) { continue; }
                        let matches_active = steam_row_matches_active(row, bp.media.album.as_ref(), active_idx);
                        if matches_active && show_play {
                            if can_play { tile_play_origin = Some(tile_id); }
                        } else if matches_active && has_decoded {
                            bp.media.open_local_steam_fullscreen(&mut bp.focus, tile_id,
                                f.app.state.launch_epoch, bp.page_focus_epoch);
                            ui.ctx().request_repaint();
                            return f.view.height();
                        } else {
                            bp.media.select_index = Some(abs_idx);
                        }
                    }
                }
            }
            steam_skin_views::MediaViewMode::List => {
                for entry in &list_entries {
                    match entry {
                        MediaListEntry::DateHeader { rect, label } => {
                            if rect.intersects(grid_clip) {
                                steam_skin_views::paint_media_list_date_header(&grid_p, *rect, label, scale);
                            }
                        }
                        MediaListEntry::GameSubheader {
                            rect,
                            app_id,
                            game_name,
                        } => {
                            if rect.intersects(grid_clip) {
                                steam_skin_views::paint_media_list_game_subheader(
                                    ui,
                                    &grid_p,
                                    *rect,
                                    *app_id,
                                    game_name,
                                    scale,
                                );
                            }
                        }
                        MediaListEntry::Item { row_idx, layout } => {
                            let row = &page_items[*row_idx];
                            let abs_idx = row.index;
                            let tile_id = row.focus_id();
                            if browse && !force_reveal && (row.cloud.is_none() && abs_idx == active_idx
                                || page.rows.is_empty() && page_items.first().is_some_and(|first| first.focus_id() == tile_id)) {
                                bp.preferred = Some(tile_id);
                            }
                            let tile_hit = shelf_hit(browse, || {
                                bp.focus.item(ui, tile_id, layout.container, grid_clip, Place::Page)
                            });
                            if tile_hit.focused {
                                bp.focus.hide_ring();
                                focus_anchor = steam_shelf_fraction(layout.container, grid_clip)
                                    .map(|y| (tile_id, y));
                            }
                            if interact && requested_tab.is_none() && bp.media.selection_ready(same) && row.cloud.is_none()
                                && row.thumb.is_some()
                                && tile_hit.response.as_ref().is_some_and(egui::Response::secondary_clicked)
                            {
                                open_options_for_tile =
                                    Some((abs_idx, tile_id, steam_shelf_fraction(layout.container, grid_clip)));
                            }
                            if !layout.container.intersect(grid_clip).is_positive() { continue; }
                            let thumb = layout.thumb_rect.intersect(grid_clip).is_positive()
                                .then(|| row.cloud.as_ref().map_or_else(
                                || bp.media.visible_card_thumb(row, f.app, ui.ctx()),
                                |shot| cloud_texture(ui.ctx(), shot.thumb_url())));
                            let tex = thumb.and_then(CardThumb::texture);
                            let item_game = media_row_game_name(row, &resolve_game_name);
                            let dated = format_media_timestamp(media_row_time(row, bp.media.album.as_ref()), local_media_epoch);
                            paint_media_list_identity_row(
                                &grid_p, layout, &row.view, &item_game, &dated, tex,
                                row.cloud.is_none() && abs_idx == active_idx, tile_hit.focused, scale,
                            );
                            paint_card_status(&grid_p, layout.thumb_rect, thumb, scale);
                            if interact && requested_tab.is_none() && tile_hit.activated && !bp.focus.moved {
                                if let Some(shot) = &row.cloud {
                                    if same && !bp.media.media_modal_open() && bp.media.open_cloud_fullscreen(
                                        &mut bp.focus, shot, steam_shelf_fraction(layout.container, grid_clip), bp.page_focus_epoch)
                                    {
                                        ui.ctx().request_repaint();
                                        return f.view.height();
                                    }
                                    continue;
                                }
                                if !bp.media.selection_ready(same) { continue; }
                                let matches_active = steam_row_matches_active(row, bp.media.album.as_ref(), active_idx);
                                if matches_active && show_play {
                                    if can_play { tile_play_origin = Some(tile_id); }
                                } else if matches_active && has_decoded {
                                    bp.media.open_local_steam_fullscreen(&mut bp.focus, tile_id,
                                f.app.state.launch_epoch, bp.page_focus_epoch);
                                    ui.ctx().request_repaint();
                                    return f.view.height();
                                } else {
                                    bp.media.select_index = Some(abs_idx);
                                }
                            }
                        }
                    }
                }
            }
        }
    } else {
        let shot_id = shot_focus_id();
        let empty_rect=viewport;
        if retry_rect.is_some() {bp.preferred=Some(shot_id);}
        // Noninteractive loading/empty panels never supply a focus or touch hitbox.
        let empty_hit=shelf_hit(false,||unreachable!());
        let show_loading_grid = use_steam_media_loading_grid(
            same,
            bp.media.pending.is_some(),
            bp.media.failed,
            bp.media.shot_error,
        );
        if show_loading_grid && view_mode == steam_skin_views::MediaViewMode::Grid {
            steam_skin_views::paint_media_loading_grid(&grid_p, area, empty_hit.focused, scale);
        } else {
            p.rect_filled(empty_rect, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
            p.rect_stroke(
                empty_rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(
                    if empty_hit.focused { (2.0 * scale).max(1.5) } else { 1.0 },
                    if empty_hit.focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_8 },
                ),
                egui::StrokeKind::Inside,
            );
        }
        if empty_hit.focused {
            bp.focus.hide_ring();
        }
        if let Some(retry_rect) = retry_rect {
            let h=super::super::steam_ui::primitives::sp_button(ui,&mut bp.focus,shot_id,retry_rect,grid_clip,
                None,t!("Retry"),super::super::steam_ui::primitives::SpButtonKind::Neutral,None,scale);
            if h.activated && !bp.focus.moved {
                if local_retry { bp.media.refresh = true; }
                if cloud_retry && requested_tab.is_none() && !f.x && !f.y && !f.start && f.lt == f.rt {
                    retry_cloud_requested = true;
                }
            }
        }
        let local_text = if show_loading_grid || bp.media.failed || bp.media.shot_error.is_some() {
            Some(steam_media_empty_message(bp.media.tab, show_loading_grid, bp.media.failed, bp.media.shot_error))
        } else { None };
        let text = match (local_text, cloud_coverage_message(cloud_coverage)) {
            (Some(local), Some(cloud)) => format!("{} · {local} / {cloud}", t!("Local media")),
            (Some(local), None) => local.to_owned(),
            (None, Some(cloud)) => cloud,
            (None, None) if id != 0 || bp.media.tab != MediaTab::All => t!("No results").to_owned(),
            (None, None) => steam_media_empty_message(bp.media.tab, false, false, None).to_owned(),
        };
        paint::line(
            &p,
            empty_rect.center(),
            Align2::CENTER_CENTER,
            &text,
            w::font(18.0 * scale),
            steam_skin_views::STEAM_TEXT_SECONDARY,
            (empty_rect.width() - 24.0 * scale).max(1.0),
        );
    }

    let mut toggle = false;
    let mut cycle_sort = false;
    let mut next_tab = requested_tab;
    let mut share_req = false;
    let mut play_req = tile_play_origin.is_some();
    let mut trim_req = false;
    let mut crop_req = false;
    let mut copy_full_req = false;
    let mut delete_req = false;
    let mut recording_req = None;
    let mut confirmed_discard_req = None;
    let mut open_fullscreen_req = false;

    // Footer & gamepad/keyboard overlay triggers:
    // X -> Select Game (D01), Y -> Filter/Sort/Tab/Grid-List (D01), Start/F9/Right-Click -> Options (D01).
    let has_focused_cloud = page_items.iter().any(|row| row.cloud.is_some()
        && bp.focus.current == Some(row.focus_id()));
    let f9_pressed = interact && ui.input(|i| i.key_pressed(egui::Key::F9));
    if let Some((idx, tile_id, fraction)) = open_options_for_tile {
        // The modal owns the context-clicked card and its visible pose.
        bp.media.steam_shelf_focus_anchor = fraction.map(|y| (tile_id, y));
        restore_focus(&mut bp.focus, tile_id);
        bp.media.open_steam_overlay(&mut bp.focus, SteamMediaOverlay::Options);
        bp.media.remember_d01_local_card(Some(idx));
        ui.ctx().request_repaint();
    } else if interact && same && next_tab.is_none() && !bp.focus.moved {
        if let Some(overlay) = SteamMediaOverlay::from_footer_buttons(f.x, f.y, !has_focused_cloud && (f.start || f9_pressed)) {
            let origin = page_items.iter().find(|row| row.cloud.is_none() && bp.focus.current == Some(row.focus_id()))
                .map(|row| row.index)
                .or_else(|| (overlay == SteamMediaOverlay::Options && has_entry).then_some(active_idx));
            bp.media.steam_shelf_focus_anchor =
                focus_anchor.filter(|(tile, _)| bp.focus.current == Some(*tile));
            bp.media.open_steam_overlay(&mut bp.focus, overlay);
            bp.media.remember_d01_local_card(origin);
            ui.ctx().request_repaint();
        }
    }

    if interact && same && next_tab.is_none() && !bp.media.media_modal_open() && (f.lt != f.rt) {
        // Both modes operate on the actual mixed projection. The list
        // includes date/game headings, so a fixed count is not a viewport.
        let origin = focused_pos.or_else(|| page_items.iter().position(|r| r.cloud.is_none() && r.index == active_idx))
            .unwrap_or(0);
        let target = match view_mode {
            steam_skin_views::MediaViewMode::Grid => grid.jump(origin, grid_clip.height(), f.rt),
            steam_skin_views::MediaViewMode::List => media_list_viewport_jump(
                page_items.len(), origin, grid_clip.height(), f.rt, |pos| {
                    match list_item_positions.get(pos).and_then(|&index| list_entries.get(index))? {
                        MediaListEntry::Item { layout, .. } => Some(layout.container),
                        _ => None,
                    }
                }),
        };
        if let Some(target) = target.filter(|&p| p != origin)
            && let Some(row) = page_items.get(target) {
            bp.media.pending_focus = Some(row.focus_id());
            restore_focus(&mut bp.focus, row.focus_id());
            if row.cloud.is_none() && bp.media.selection_ready(same) {
                bp.media.select_index = Some(row.index);
            }
            ui.ctx().request_repaint();
        }
    }

    // Centered `D01` context menu overlays for Select Game (X), Filter (Y), and Options (Start).
    if let Some(active_overlay) = bp.media.steam_overlay {
        bp.media.d01_scope = Some(scope);
        let scoped_asset = same && bp.media.d01_prepared_card(scope).is_some();
        let is_game_picker = active_overlay == SteamMediaOverlay::SelectGame;
        let screen = ui.max_rect();
        let layout = screen.intersect(ui.clip_rect());
        let row_h = (super::super::steam_skin::SpMetrics::FIELD_ROW_HEIGHT * scale)
            .max(paint::MIN_HIT_TARGET_PX);
        let div_h = (2.0 * scale).max(1.0);
        let header_h = if is_game_picker { (40.0 * scale).max(paint::MIN_HIT_TARGET_PX) }
            else { (40.0 * scale).min((layout.height() - row_h - div_h).max(0.0)) };
        let max_body_h = if is_game_picker {
            media_game_picker_body_budget(layout.height(), scale, header_h, row_h, div_h)
        } else {
            media_d01_menu_body_budget(layout.height(), scale, header_h, row_h, div_h)
        };
        let mut picker_projection = None;
        let mut picker_body_rows = 0usize;
        let mut picker_paged = false;
        let mut rows: Vec<MediaD01Row> = Vec::new();
        let caption = match active_overlay {
            SteamMediaOverlay::SelectGame => {
                let key = MediaGameCatalogKey {
                    scope, local_revision: f.app.local_rev, apps_revision: f.app.apps_rev,
                    inventory_revision: f.app.player_games_rev,
                    preferences_revision: client::preferences_revision(),
                    has_library: f.app.state.apps.is_some(), language: i18n::language(),
                };
                // All source mutations flow through the actor/local inventory revisions.
                // The active game's resolved title also covers the unversioned name lookup.
                // The accepted projection is authoritative for extra AppIDs.
                // Never enumerate another account or infer an ID from an arbitrary name.
                let source_ids = accepted_media_game_ids(scope, same, show_shared, page_items.iter().copied());
                let media_ids = source_ids.clone();
                let choices = MediaGameCatalog::for_sources(&mut bp.media.game_picker_catalog, key, &game_title,
                    source_ids, &bp.media.game_picker_query, || {
                    let mut candidates = Vec::new();
                    let mut seen = std::collections::HashSet::new();
                    if id != 0 && seen.insert(id) {
                        candidates.push((id, game_title.clone()));
                    }
                    for g in &f.app.local.games {
                        if g.app_id != 0 && seen.insert(g.app_id) {
                            let known = nonblank_media_name(f.app.state.app_name(g.app_id))
                                .or_else(|| nonblank_media_name(Some(&g.name)));
                            candidates.push((g.app_id, media_game_display_name(g.app_id, known)));
                        }
                    }
                    if let Some(apps) = &f.app.state.apps {
                        for app in apps.values() {
                            if !app.is_dlc() && app.app_id != 0 && seen.insert(app.app_id) {
                                let known = nonblank_media_name(f.app.state.app_name(app.app_id))
                                    .or_else(|| nonblank_media_name(Some(&app.name)));
                                candidates.push((app.app_id, media_game_display_name(app.app_id, known)));
                            }
                        }
                    }
                    for app_id in media_ids {
                        if seen.insert(app_id) {
                            candidates.push((app_id, resolve_game_name(app_id)));
                        }
                    }
                    candidates
                });
                let shared_offered = can_choose_shared_source(id);
                let total = choices.len(shared_offered);
                let visible_rows = ((max_body_h - div_h) / row_h).floor().max(0.0) as usize;
                let page = MediaGamePickerPage::new(total, visible_rows, bp.media.game_picker_page);
                bp.media.game_picker_page = page.index;
                picker_paged = page.count > 1;
                let range = page.range(total);
                // A same-size off-page update also retires a previously held press,
                // without hashing or building a full Vec of render rows every frame.
                picker_projection = Some(Id::new((choices.generation, page.index, page.per_page)));
                let nav = [false, true].map(|forward| {
                    let target = page.adjacent(forward);
                    let focus = target.and_then(|index| choices.action_at(index * page.per_page, shared_offered, show_shared))
                        .map(media_game_picker_row_id)
                        .unwrap_or_else(|| media_game_picker_row_id(MediaD01Action::PickGame(0)));
                    MediaD01Row {
                        label: if forward { t!("Next page").to_owned() } else { t!("Previous page").to_owned() },
                        divider_after: false,
                        enabled: target.is_some(),
                        action: MediaD01Action::GamePickerPage { page: target.unwrap_or(page.index), forward, focus },
                    }
                });
                let shown = range.len();
                rows.extend(range.filter_map(|index| choices.visible_row(index, shared_offered, show_shared)));
                if total == 0 {
                    rows.push(MediaD01Row { label: t!("No results").to_owned(), divider_after: false,
                        enabled: false, action: MediaD01Action::GamePickerEmpty });
                }
                // Keep the footer in the same rectangle on short final pages.
                picker_body_rows = if picker_paged { page.per_page + 2 } else { shown.max(1) + 1 };
                if picker_paged {
                    rows.extend(nav);
                }
                rows.push(MediaD01Row {
                    label: t!("Cancel").to_owned(),
                    divider_after: false,
                    enabled: true,
                    action: MediaD01Action::Cancel,
                });
                if picker_paged {
                    format!("{} · {}/{}", t!("Games"), page.index + 1, page.count)
                } else {
                    t!("Games").to_owned()
                }
            }
            SteamMediaOverlay::Filter => {
                for (i, tab) in MediaTab::ALL.into_iter().enumerate() {
                    let selected = bp.media.tab == tab;
                    rows.push(MediaD01Row {
                        label: if selected {
                            format!("{}  {}", icons::CHECK, tab.label())
                        } else {
                            tab.label().to_owned()
                        },
                        divider_after: i + 1 == MediaTab::ALL.len(),
                        enabled: true,
                        action: MediaD01Action::SetTab(tab),
                    });
                }
                rows.push(MediaD01Row {
                    label: format!("{} · {}", t!("Sort"), bp.media.sort.label()),
                    divider_after: false,
                    enabled: true,
                    action: MediaD01Action::CycleSort,
                });
                let view_label = match bp.media.view_mode {
                    steam_skin_views::MediaViewMode::Grid => {
                        format!("{} · {}", t!("View"), t!("Grid"))
                    }
                    steam_skin_views::MediaViewMode::List => {
                        format!("{} · {}", t!("View"), t!("List"))
                    }
                };
                rows.push(MediaD01Row {
                    label: view_label,
                    divider_after: true,
                    enabled: true,
                    action: MediaD01Action::ToggleViewMode,
                });
                if !has_focused_cloud && bp.media.focus_before_overlay.is_none_or(|origin|
                    !page_items.iter().any(|row| row.cloud.is_some() && row.focus_id() == origin))
                {
                    rows.push(MediaD01Row {
                        label: t!("Options").to_owned(),
                        divider_after: false,
                        enabled: true,
                        action: MediaD01Action::OpenOptions,
                    });
                }
                rows.push(MediaD01Row {
                    label: t!("Cancel").to_owned(),
                    divider_after: false,
                    enabled: true,
                    action: MediaD01Action::Cancel,
                });
                format!("{} · {}", t!("Filters"), LOCAL_ONLY_BADGE_TEXT)
            }
            SteamMediaOverlay::Options => {
                if let Some(review)=bp.media.manual_discard_review.as_ref(){
                    rows=review.rows();
                    t!("Game Recording").to_owned()
                }else{
                if scoped_asset && show_play {
                    rows.push(MediaD01Row {
                        label: if can_play { t!("Play video").to_owned() } else {
                            format!("{} · {}", t!("Play video"), player::disabled_reason())
                        },
                        divider_after: false,
                        enabled: can_play,
                        action: MediaD01Action::PlayVideo,
                    });
                } else if scoped_asset && has_decoded {
                    rows.push(MediaD01Row {
                        label: t!("Full screen").to_owned(),
                        divider_after: false,
                        enabled: true,
                        action: MediaD01Action::OpenFullscreen,
                    });
                }
                if scoped_asset && trim_limit.is_some() {
                    rows.push(MediaD01Row {
                        label: t!("Trim clip").to_owned(),
                        divider_after: false,
                        enabled: can_trim,
                        action: MediaD01Action::TrimClip,
                    });
                }
                if scoped_asset && show_play
                    && let Some((job, status)) = clip_export::return_row(&mut bp.media, f.app, scope, ui) {
                    rows.push(MediaD01Row { label: status.to_owned(), divider_after: false,
                        enabled: false, action: MediaD01Action::ReturnedClip(job) });
                } else if scoped_asset && show_play && let Some(can_copy) = clip_export::offer(&bp.media, f.app, scope) {
                    rows.push(MediaD01Row {
                        label: if can_copy { t!("Save full clip copy").to_owned() }
                            else { format!("{} · {}", t!("Save full clip copy"), clip_export::size_limit_reason()) },
                        divider_after: false,
                        enabled: can_copy,
                        action: MediaD01Action::CopyFullClip,
                    });
                }
                if scoped_asset && crop_review::offer(&bp.media, f.app, id, bp.page_focus_epoch) {
                    rows.push(MediaD01Row {
                        label: t!("Crop screenshot").to_owned(),
                        divider_after: false,
                        enabled: true,
                        action: MediaD01Action::CropScreenshot,
                    });
                }
                if scoped_asset && show_share {
                    rows.push(MediaD01Row {
                        label: t!("Share screenshot path").to_owned(),
                        divider_after: false,
                        enabled: true,
                        action: MediaD01Action::SharePath,
                    });
                }
                if scoped_asset && show_delete {
                    rows.push(MediaD01Row {
                        label: t!("Delete screenshot").to_owned(),
                        divider_after: false,
                        enabled: true,
                        action: MediaD01Action::DeleteShot,
                    });
                }
                if let Some(last) = rows.last_mut() {
                    last.divider_after = true;
                }
                if same {
                    if let Some(rec) = &rec {
                        if rec.reviewing { rows.clear(); }
                        rows.extend(rec.rows.iter().map(|row|MediaD01Row { label:row.label.clone(),
                            divider_after:row.divider_after,enabled:row.enabled,action:row.action }));
                    }
                    rows.push(MediaD01Row {
                        label: t!("Refresh").to_owned(),
                        divider_after: true,
                        enabled: true,
                        action: MediaD01Action::Refresh,
                    });
                }
                rows.push(MediaD01Row {
                    label: t!("Cancel").to_owned(),
                    divider_after: false,
                    enabled: true,
                    action: MediaD01Action::Cancel,
                });
                if rec.as_ref().is_some_and(|control|control.reviewing) {
                    rows.retain(|row|matches!(row.action,MediaD01Action::Recording(_) | MediaD01Action::RecordingStatus));
                    if !rows.iter().any(|row|row.action==MediaD01Action::Recording(MediaRecordingAction::Cancel)) {
                        rows.push(MediaD01Row { label:t!("Cancel").into(),divider_after:false,
                            enabled:true,action:MediaD01Action::Recording(MediaRecordingAction::Cancel) });
                    }
                }
                let origin = bp.media.d01_origin_card.as_ref();
                let item_name = origin.and_then(|target| {
                    let album = bp.media.album.as_ref()?;
                    let index = target.find(album)?;
                    page.rows.iter().find(|row| row.index == index).map(|row| row.view.title.clone())
                }).or_else(|| origin.map(|target| sanitize_filename(&target.name)))
                    .filter(|label| !label.is_empty()).unwrap_or_else(|| game_title.clone());
                if let Some(rec)=rec.as_ref().filter(|control|control.reviewing) {
                    f.app.state.app_name(rec.scope.app_id).map(|name|name.to_string()).unwrap_or_else(|| t!("Game Recording").to_owned())
                } else {
                    let status = if origin.is_some() && !scoped_asset {
                        let reason = if bp.media.d01_prepare || bp.media.pending.is_some() {
                            t!("Loading…")
                        } else {
                            player::disabled_reason()
                        };
                        format!(" · {reason}")
                    } else {
                        String::new()
                    };
                    format!("{item_name} · {LOCAL_ONLY_BADGE_TEXT}{status}")
                }
                }
            }
        };

        let menu_w = media_d01_menu_width(layout.width(), scale);
        let list_count = if is_game_picker { 0 } else { rows.len().saturating_sub(1) };
        let has_list = list_count > 0;
        let max_list_row = (max_body_h - row_h - 2.0 * div_h).max(0.0);
        let text_width = (menu_w - 2.0 * zoo::CONTEXT_MENU_PAD_CSS * scale).max(1.0);
        // Only the small fixed Filter/Options list needs wrapping. The game
        // picker remains its existing visual/pagination route.
        let discard_child=bp.media.manual_discard_review.is_some();
        let wrapped: Vec<Option<Arc<egui::Galley>>> = rows[..list_count].iter().map(|row|
            if discard_child {
                // Never truncate the irreversible warning or long locale
                // caption; the existing body remains scrollable.
                Some(media_discard_review_galley(ui.painter(),&row.label,scale,text_width))
            }else{media_d01_wrapped_label(ui.painter(), &row.label, scale, text_width, max_list_row)}
        ).collect();
        let list_heights: Vec<f32> = wrapped.iter().map(|g| {
            g.as_ref().map_or(row_h, |g| row_h.max(g.size().y + 8.0 * scale))
        }).collect();
        let (list_spans, list_height) = media_d01_body_offsets(&rows[..list_count], &list_heights, div_h);
        let raw_body_h = if is_game_picker {
            div_h + row_h * picker_body_rows as f32
        } else {
            div_h + list_height + if has_list { div_h + row_h } else { row_h }
        };
        let card_h = (header_h + raw_body_h.min(max_body_h)).min(layout.height().max(0.0));
        let card = Rect::from_center_size(layout.center(), vec2(menu_w, card_h));
        let list = media_d01_body_rect(card, header_h, row_h, div_h, has_list);
        let overflow = (list_height - list.height()).max(0.0);
        let overflow = if overflow > 1.0e-3 { overflow } else { 0.0 };
        let mut scrolled_this_frame = false;
        if !is_game_picker {
            let old_scroll = bp.media.d01_scroll;
            let mut offset = old_scroll.clamp(0.0, overflow);
            let mut manual = false;
            if overflow > 0.0 && list.is_positive() && ui.is_enabled() && !old_cancel_edge {
                // Scope the drag to this visit/viewport, while row clicks
                // continue using their own fully-visible response geometry.
                let drag = ui.interact(list, Id::unique(("media-d01-scroll", bp.media.d01_instance)), egui::Sense::drag());
                let wheel = ui.input_mut(|i| {
                    if i.pointer.hover_pos().is_some_and(|pt| list.contains(pt)) {
                        std::mem::take(&mut i.smooth_scroll_delta.y)
                    } else { 0.0 }
                });
                let delta = f.stick_scroll - wheel - drag.drag_delta().y;
                manual = drag.dragged() || delta != 0.0;
                if delta.is_finite() { offset = (offset + delta).clamp(0.0, overflow); }
            }
            let row_id = |row: &MediaD01Row| media_d01_action_id(active_overlay, row.action);
            if !manual && !old_cancel_edge {
                use crate::bigpicture::Dir;
                if let Some((from, Place::Page)) = bp.focus.direction_source()
                    && let Some(index) = rows.iter().position(|row| row_id(row) == from)
                {
                    let target = match bp.focus.last_dir {
                        Some(Dir::Down) => (index + 1..rows.len()).find(|&idx| rows[idx].enabled),
                        Some(Dir::Up) => (0..index).rev().find(|&idx| rows[idx].enabled),
                        _ => None,
                    };
                    if let Some(index) = target {
                        bp.focus.redirect_direction(row_id(&rows[index]));
                        if let Some(span) = list_spans.get(index).copied() {
                            offset = media_d01_reveal_offset(offset, span, list.height()).clamp(0.0, overflow);
                        }
                    }
                }
            }
            if std::mem::take(&mut bp.media.d01_reveal_focus)
                && let Some(index) = rows[..list_count].iter().position(|row| row.enabled && bp.focus.current == Some(row_id(row)))
            {
                offset = media_d01_reveal_offset(offset, list_spans[index], list.height()).clamp(0.0, overflow);
            }
            scrolled_this_frame = old_scroll != offset || manual;
            bp.media.d01_scroll = offset;
            if scrolled_this_frame {
                // Do not replay entry motion as the scroll projection changes.
                bp.media.d01_static = true;
                bp.focus.take_press();
            }
        }
        // Row actions and selected item bind the review (not the elapsed
        // recording timer text). If choices reorder or change, review again.
        let rows_id = media_d01_rows_identity(&rows);
        let selected = if active_overlay == SteamMediaOverlay::Options {
            bp.media.d01_origin_card.as_ref().and_then(|target|
                Some(Id::new((target.path.as_ref()?, target.stamp?))))
        } else {
            bp.media.album.as_ref().and_then(|album| {
                let name = album.names.get(album.at)?;
                Some(Id::new((name.as_os_str(), album.selected_id.map(|fid| (fid.0, fid.1)))))
            })
        };
        let rec_identity=rec.as_ref().map(|r|(&r.scope.account,&r.scope.app_id,&r.scope.session,
            r.scope.output.as_str(),r.login_epoch,r.reviewing));
        let layout_id = Id::new((
            f.app.state.launch_epoch, bp.media.d01_scroll.to_bits(),
            list_heights.iter().map(|h| h.to_bits()).collect::<Vec<_>>(),
        ));
        let content = Id::new((f.app.state.steam_id,id,bp.page_focus_epoch,
            active_overlay as u8,active_idx,show_shared,rec_identity,selected,&caption,rows_id,
            (picker_projection, bp.media.game_picker_keyboard),layout_id));
        let identity = media_d01_identity(bp.media.d01_instance, content, card, layout);
        let allow_motion = !bp.media.d01_static && (!is_game_picker || !bp.media.game_picker_has_paged);
        let (card, chrome, entrance) = zoo::paint_d01_entrance_gated(
            ui, screen, card, scale, ui.is_enabled(), identity, allow_motion, 1.0);
        let keyboard_was_open = is_game_picker && bp.media.game_picker_keyboard;
        let ready = bp.media.d01_keys.ready(ui, identity, entrance.confirmation_allowed())
            && !scrolled_this_frame && !old_cancel_edge && !keyboard_was_open;
        let action_clip = card.intersect(layout);
        let mp = ui.painter().with_clip_rect(action_clip);
        let head_r = Rect::from_min_size(card.min, vec2(card.width(), header_h));
        mp.rect_filled(head_r, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_4);
        let mut picker_header_changed = false;
        if is_game_picker {
            let field = head_r.shrink2(vec2(4.0 * scale, 0.0));
            let can_clear = !bp.media.game_picker_query.is_empty();
            let clear_width = if can_clear { (58.0 * scale).min(field.width() * 0.30) } else { 0.0 };
            let search = Rect::from_min_max(field.min, pos2(field.right() - clear_width, field.bottom()));
            let search_id = media_game_search_id();
            if keyboard_was_open { bp.osk.field_rect = Some(search); }
            let offered = !keyboard_was_open && media_d01_visible(ui, search, action_clip);
            let hit = shelf_hit(offered, || bp.focus.item(ui, search_id, search, action_clip, Place::Page));
            let label = if can_clear { format!("{}: {}", t!("Search"), bp.media.game_picker_query) }
                else { format!("{caption} · {}", t!("Search")) };
            zoo::paint_context_menu_row(&mp, search, &label, hit.focused || keyboard_was_open, true,
                super::is_high_contrast(bp), scale);
            if offered && media_d01_affirmative(ui, ready, search, action_clip, hit.activated, bp.focus.moved) {
                bp.media.game_picker_keyboard = true;
                bp.media.game_picker_has_paged = true;
                bp.osk.reset_focus();
                bp.focus.take_press();
                picker_header_changed = true;
            }
            if can_clear {
                let clear = Rect::from_min_max(pos2(search.right(), field.top()), field.max);
                let offered = !keyboard_was_open && media_d01_visible(ui, clear, action_clip);
                let hit = shelf_hit(offered, || bp.focus.item(ui, media_game_clear_id(), clear, action_clip, Place::Page));
                zoo::paint_context_menu_row(&mp, clear, t!("Clear"), hit.focused, true, super::is_high_contrast(bp), scale);
                if offered && media_d01_affirmative(ui, ready, clear, action_clip, hit.activated, bp.focus.moved) {
                    bp.media.clear_game_picker_search(&mut bp.focus);
                    picker_header_changed = true;
                }
            }
        } else {
            paint::line(
                &mp, pos2(head_r.left() + zoo::CONTEXT_MENU_PAD_CSS * scale, head_r.center().y),
                Align2::LEFT_CENTER, &caption, w::font_semibold(14.5 * scale), SpPalette::FIELD_LABEL,
                (head_r.width() - zoo::CONTEXT_MENU_PAD_CSS * 2.0 * scale).max(1.0),
            );
        }
        mp.rect_filled(
            Rect::from_min_size(pos2(card.left(), head_r.bottom()), vec2(card.width(), div_h)),
            egui::CornerRadius::ZERO,
            Color32::BLACK,
        );

        let mut chosen: Option<MediaD01Action> = None;
        let discard_geometry=media_d01_identity(bp.media.d01_instance,
            Id::new((scale.to_bits(),i18n::language() as u8,text_width.to_bits())),layout,layout);
        let discard_first_pass=ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard();
        let discard_controller_busy=bp.media.manual_discard_review.as_ref().is_some_and(|review|
            [review.confirm_action(),review.cancel_action()].into_iter().any(|action|
                bp.focus.controller_press_on(media_d01_action_id(active_overlay,action))));
        let discard_key_down=ui.input(|i|i.key_down(egui::Key::Enter)||i.key_down(egui::Key::Space));
        let discard_released=ui.input(|i|i.pointer.primary_released());
        let high_contrast=super::is_high_contrast(bp);
        let mut preferred_offered=false;
        let picker_cancel_top = card.bottom() - row_h;
        let picker_footer_top = if picker_paged { picker_cancel_top - row_h } else { picker_cancel_top };
        let picker_choices_top = head_r.bottom() + div_h;
        let picker_slots = picker_body_rows.saturating_sub(if picker_paged { 2 } else { 1 }).max(1);
        let picker_body = action_clip.intersect(Rect::from_min_max(
            pos2(card.left(), picker_choices_top), card.max,
        ));
        let list = media_d01_body_rect(card, header_h, row_h, div_h, has_list);
        let body_clip = list.intersect(action_clip);
        if has_list && list.bottom() < picker_cancel_top {
            mp.rect_filled(
                Rect::from_min_max(pos2(card.left(), list.bottom()), pos2(card.right(), picker_cancel_top)),
                egui::CornerRadius::ZERO, Color32::BLACK,
            );
        }
        for (idx,row) in rows.iter().enumerate(){
            let rid = if is_game_picker {
                media_game_picker_row_id(row.action)
            } else {
                media_d01_action_id(active_overlay, row.action)
            };
            let (r, row_clip) = match row.action {
                MediaD01Action::GamePickerPage { forward, .. } => {
                    let center = card.center().x;
                    let (left, right) = if forward { (center, card.right()) } else { (card.left(), center) };
                    (
                        Rect::from_min_max(pos2(left, picker_footer_top), pos2(right, picker_cancel_top)),
                        picker_body,
                    )
                }
                MediaD01Action::Cancel if is_game_picker => (
                    Rect::from_min_max(pos2(card.left(), picker_cancel_top), card.max),
                    picker_body,
                ),
                _ if is_game_picker => {
                    // Share exact endpoints with the footer clip. Adding
                    // fractional rows repeatedly at 1.42x can otherwise put
                    // the last row just outside contains_rect().
                    let boundary = |index| {
                        if index == picker_slots {
                            picker_footer_top
                        } else {
                            picker_choices_top + (picker_footer_top - picker_choices_top)
                                * index as f32 / picker_slots as f32
                        }
                    };
                    (
                        Rect::from_min_max(pos2(card.left(), boundary(idx)), pos2(card.right(), boundary(idx + 1))),
                        picker_body.intersect(Rect::from_min_max(card.min, pos2(card.right(), picker_footer_top))),
                    )
                }
                _ => if let Some(span) = list_spans.get(idx).copied() {
                    (media_d01_list_row_rect(list, span, bp.media.d01_scroll), body_clip)
                } else {
                    (Rect::from_min_max(pos2(card.left(), picker_cancel_top), card.max), action_clip)
                },
            };
            let offered=row.enabled && !keyboard_was_open && !picker_header_changed && media_d01_visible(ui,r,row_clip);
            if offered&&!preferred_offered&&(!discard_child||matches!(row.action,MediaD01Action::CancelManualDiscard{..})){
                bp.preferred=Some(rid);preferred_offered=true;
            }
            let hit=shelf_hit(offered,||bp.focus.item(ui,rid,r,row_clip,Place::Page));
            if hit.focused {
                bp.focus.hide_ring();
            }
            if r.intersect(row_clip).is_positive() {
                let row_p = mp.with_clip_rect(row_clip);
                if let Some(galley) = wrapped.get(idx).and_then(|g| g.as_ref()) {
                    let focused = hit.focused && row.enabled;
                    let bg = if !focused { zoo::CONTEXT_MENU_BG }
                        else if high_contrast { Color32::WHITE } else { zoo::CONTEXT_MENU_FOCUSED_BG };
                    let ink = if !row.enabled { SpPalette::GREYNEUTRAL_10 }
                        else if !focused { zoo::CONTEXT_MENU_IDLE_INK }
                        else if high_contrast { Color32::BLACK } else { zoo::CONTEXT_MENU_FOCUSED_INK };
                    row_p.rect_filled(r, egui::CornerRadius::ZERO, bg);
                    row_p.with_clip_rect(r.intersect(row_clip)).galley(
                        pos2(r.left() + zoo::CONTEXT_MENU_PAD_CSS * scale, r.center().y - galley.size().y / 2.0),
                        Arc::clone(galley), ink,
                    );
                } else {
                    zoo::paint_context_menu_row(&row_p, r, &row.label, hit.focused, row.enabled, high_contrast, scale);
                }
            }
            if let MediaD01Action::ReturnedClip(job) = row.action
                && ready && discard_first_pass && media_d01_visible(ui, r, row_clip)
                && let Some(receipt) = &mut bp.media.clip_receipt {
                receipt.notice(job, bp.media.d01_instance);
            }
            if discard_child && matches!(row.action,MediaD01Action::RecordingStatus) {
                if let Some(review)=bp.media.manual_discard_review.as_mut(){
                    review.notice_warning(discard_geometry,frame,ready&&discard_front&&media_d01_visible(ui,r,row_clip),discard_first_pass);
                }
            }
            if let MediaD01Action::ConfirmManualDiscard{ticket,review:instance}=row.action{
                let sample=TimelinePointerSample::read(ui,r,r.intersect(row_clip),hit.response.as_ref());
                let clicked=hit.response.as_ref().is_some_and(|response|response.clicked_by(egui::PointerButton::Primary));
                if let Some(review)=bp.media.manual_discard_review.as_mut().filter(|review|
                    review.instance==instance && review.key.ticket==ticket){
                    if review.confirm_input(identity,discard_geometry,frame,r,offered&&ready&&discard_front,
                        discard_first_pass,hit.focused,bp.focus.moved,hit.activated,clicked,
                        discard_controller_busy,discard_key_down,discard_released,sample){
                        chosen=Some(row.action);
                    }
                }
                // Never fall through to the generic affirmative action.
                continue;
            }
            if offered {
                // Register/consume only a real available and visible row. Cancel remains
                // available, but all other choices require reviewed visible
                // geometry (including non-destructive context actions).
                let is_cancel = matches!(row.action, MediaD01Action::Cancel
                    | MediaD01Action::CancelManualDiscard{..}
                    | MediaD01Action::Recording(MediaRecordingAction::Cancel));
                if is_cancel && hit.activated && !bp.focus.moved
                    && (is_game_picker || ready)
                {
                    chosen = Some(row.action);
                } else if !is_cancel
                    && media_d01_affirmative(ui, ready, r, row_clip, hit.activated, bp.focus.moved)
                {
                    chosen = Some(row.action);
                }
            }
            if list_spans.get(idx).is_some_and(|span| span.2) {
                let separator = Rect::from_min_size(pos2(card.left(), r.bottom()), vec2(card.width(), div_h));
                if separator.intersect(body_clip).is_positive() {
                    mp.with_clip_rect(body_clip).rect_filled(separator, egui::CornerRadius::ZERO, Color32::BLACK);
                }
            }
        }
        if overflow > 0.0 && body_clip.is_positive() && list_height > 0.0 {
            // Noninteractive scroll cue, always within the body (never over Cancel).
            let height = (list.height() * list.height() / list_height).max(8.0 * scale).min(list.height());
            let top = list.top() + (list.height() - height) * (bp.media.d01_scroll / overflow);
            let cue = Rect::from_min_size(pos2(list.right() - 3.0 * scale, top), vec2(2.0 * scale, height));
            mp.with_clip_rect(body_clip).rect_filled(cue, egui::CornerRadius::ZERO,
                if high_contrast { Color32::WHITE } else { SpPalette::GREYNEUTRAL_10 });
        }

        if keyboard_was_open && bp.media.game_picker_keyboard {
            use super::super::osk;
            let nav = osk::OskInput { dir: bp.focus.last_dir, confirm: bp.focus.take_press(),
                x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb,
                back: ui.input(|i| i.key_pressed(egui::Key::Escape)), ..Default::default() };
            bp.focus.pause_frame();
            let before = bp.media.game_picker_query.clone();
            bp.osk.sync_target(media_game_search_id().with(bp.media.d01_instance), &bp.media.game_picker_query);
            if ui.is_enabled() && !old_cancel_edge {
                osk::edit_physical_segment(&mut bp.osk, &mut bp.media.game_picker_query, ui.ctx(), true, false, true, false);
                for action in osk::draw_overlay(&mut bp.osk, ui, &f.t, f.s, screen, f.now, t!("Done"), nav) {
                    let result = osk::apply_overlay_action(&mut bp.osk, &mut bp.media.game_picker_query, action, Some(128), false);
                    if result.hide || result.submitted {
                        bp.media.game_picker_keyboard = false;
                        bp.osk.reset_focus();
                        bp.media.pending_focus = Some(media_game_search_id());
                        break;
                    }
                }
                if bp.media.game_picker_query.chars().count() > 128 {
                    bp.media.game_picker_query = bp.media.game_picker_query.chars().take(128).collect();
                }
            }
            if before != bp.media.game_picker_query { bp.media.game_picker_page = 0; }
            if before != bp.media.game_picker_query || !bp.media.game_picker_keyboard {
                ui.ctx().request_repaint();
            }
        }
        if !ready { bp.focus.take_press(); }
        drop(entrance);
        let back = !keyboard_was_open && !picker_header_changed && !old_cancel_edge && ui.is_enabled() && ui.input_mut(|i| {
            let fresh = i.events.iter().any(|event| matches!(event,
                egui::Event::Key { key: egui::Key::B | egui::Key::Escape,
                    pressed: true, repeat: false, modifiers, .. } if *modifiers == egui::Modifiers::NONE
            ));
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::B);
            fresh
        });
        if !keyboard_was_open && !picker_header_changed && !old_cancel_edge && (chrome.dismissed_outside || back) {
            if bp.media.manual_discard_review.is_none(){cancel_media_recording_review(f.app);}
            bp.media.cancel_steam_overlay(&mut bp.focus);
            ui.ctx().request_repaint();
        } else if let Some(action) = chosen {
            match action {
                MediaD01Action::PickGame(target_id) => {
                    bp.media.close_steam_overlay(&mut bp.focus);
                    if target_id != id {
                        bp.replace_top(Page::Media(target_id), f.now);
                        ui.ctx().request_repaint();
                        return f.view.height();
                    } else if show_shared {
                        toggle = true;
                    }
                }
                MediaD01Action::GamePickerPage { page, focus, .. } => {
                    bp.media.game_picker_page = page;
                    // Skip replaying the opening animation, not the new
                    // presentation witness and pointer/key release fences.
                    bp.media.game_picker_has_paged = true;
                    bp.media.pending_focus = Some(focus);
                    restore_focus(&mut bp.focus, focus);
                }
                MediaD01Action::ToggleShared(want_shared) => {
                    bp.media.close_steam_overlay(&mut bp.focus);
                    if want_shared != show_shared {
                        toggle = true;
                    }
                }
                MediaD01Action::SetTab(tab) => {
                    bp.media.close_steam_overlay(&mut bp.focus);
                    if tab != bp.media.tab {
                        next_tab = Some(tab);
                    }
                }
                MediaD01Action::CycleSort => {
                    cycle_sort = true;
                }
                MediaD01Action::ToggleViewMode => {
                    bp.media.toggle_steam_shelf_view(&mut bp.focus, scope.visit);
                }
                MediaD01Action::OpenOptions => {
                    bp.media.open_d01_filter_options(&mut bp.focus);
                }
                action @ (MediaD01Action::PlayVideo | MediaD01Action::OpenFullscreen
                    | MediaD01Action::TrimClip | MediaD01Action::CopyFullClip | MediaD01Action::CropScreenshot
                    | MediaD01Action::SharePath | MediaD01Action::DeleteShot) => {
                    if !same || !bp.media.d01_action_current(scope) {
                        bp.media.cancel_steam_overlay(&mut bp.focus);
                        bp.media.refresh = true;
                        f.app.toast(f.now, t!("Unable to load local media"), "");
                    } else {
                        bp.media.close_steam_overlay(&mut bp.focus);
                        match action {
                            MediaD01Action::PlayVideo => { play_req = can_play; }
                            MediaD01Action::OpenFullscreen => { open_fullscreen_req = has_decoded; }
                            MediaD01Action::TrimClip => { trim_req = can_trim; }
                            MediaD01Action::CopyFullClip => { copy_full_req = show_play; }
                            MediaD01Action::CropScreenshot => { crop_req = true; }
                            MediaD01Action::SharePath => { share_req = show_share; }
                            MediaD01Action::DeleteShot => { delete_req = show_delete; }
                            _ => unreachable!("only item actions enter this arm"),
                        }
                    }
                }
                MediaD01Action::Recording(MediaRecordingAction::Cancel) => {
                    cancel_media_recording_review(f.app);
                    bp.media.cancel_steam_overlay(&mut bp.focus);
                }
                MediaD01Action::Recording(action) => { recording_req = Some(action); }
                MediaD01Action::ConfirmManualDiscard{ticket,review}=>{confirmed_discard_req=Some((ticket,review));}
                MediaD01Action::CancelManualDiscard{review}=>{
                    if bp.media.manual_discard_review.as_ref().is_some_and(|r|r.instance==review){
                        bp.media.cancel_steam_overlay(&mut bp.focus);
                    }
                }
                MediaD01Action::ReturnedClip(_) | MediaD01Action::RecordingStatus | MediaD01Action::GamePickerEmpty => {}
                MediaD01Action::Refresh => {
                    bp.media.close_steam_overlay(&mut bp.focus);
                    bp.media.refresh = true;
                    retry_cloud_requested = cloud_failed;
                }
                MediaD01Action::Cancel => {
                    cancel_media_recording_review(f.app);
                    bp.media.cancel_steam_overlay(&mut bp.focus);
                }
            }
            ui.ctx().request_repaint();
        }
    }

    // Only the still-present, same query failed page may be retired. Keep
    // the request after all read-only projections/labels (and other actions).
    if retry_cloud_requested && next_tab.is_none() && !toggle && !cycle_sort
        && cloud_query.as_ref().is_some_and(|query| {
            bp.media.cloud_query(f.app, id, same).is_some_and(|live| live.key(1) == query.key(1))
        })
        && cloud_query.as_ref().is_some_and(|query| query.retry_failed(&mut f.app.state.hub, cloud_coverage)) {
        bp.media.cloud_asked = None;
        ui.ctx().request_repaint();
    }

    let active_tile = bp.media.album.as_ref()
        .filter(|album| active_idx < album.names.len())
        .map_or_else(shot_focus_id, |album| album.tile_focus_id(active_idx));
    if open_fullscreen_req && has_decoded && next_tab.is_none() {
        bp.media.open_local_steam_fullscreen(&mut bp.focus, active_tile,
            f.app.state.launch_epoch, bp.page_focus_epoch);
        ui.ctx().request_repaint();
        return f.view.height();
    }

    if copy_full_req && bp.media.selection_ready(same)
        && !toggle && !cycle_sort && next_tab.is_none()
        && bp.media.step == 0 && bp.media.page_step == 0
        && clip_export::begin(bp, ui, f, id)
    {
        return f.view.height();
    }

    if crop_req && bp.media.selection_ready(same)
        && !toggle && !cycle_sort && next_tab.is_none()
        && bp.media.step == 0 && bp.media.page_step == 0
    {
        if crop_review::begin(bp, ui, f, id, active_tile) {
            return f.view.height();
        }
        f.app.toast(f.now, t!("Unable to load local media"), "");
    }

    if let Some(action) = recording_req {
        let unchanged = rec.as_ref().zip(media_recording_projection(f.app,id).as_ref())
            .is_some_and(|(seen,live)| seen.scope==live.scope&&seen.login_epoch==live.login_epoch
                && live.rows.iter().any(|r|r.enabled&&r.action==MediaD01Action::Recording(action)));
        if !unchanged {
            f.app.toast(f.now,t!("Recording state changed"),"");
        } else if let MediaRecordingAction::DiscardManual(ticket)=action {
            // The original Options row can only begin a review. It has no
            // destructive root action, even if the same A is repeated.
            if discard_front && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
                && let Some(key)=rec.as_ref().and_then(|r|r.manual_discard_key(scope,ticket)){
                bp.media.open_manual_discard_review(&mut bp.focus,key,ui.ctx().viewport_id(),frame,f.now);
            }
        } else if let Some(root)=action.root() {
            match super::super::request_recording_control(
                f.app,crate::app::client_lifecycle::RecordingSurface::Media,root) {
                Ok(()) if action!=MediaRecordingAction::Review => bp.media.close_steam_overlay(&mut bp.focus),
                Ok(()) => {}
                Err(message) => f.app.toast(f.now,message,""),
            }
        }
        ui.ctx().request_repaint();
    }

    if let Some((ticket,instance))=confirmed_discard_req {
        let live=media_recording_projection(f.app,id);
        let front=ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard()
            && media_manual_discard_front(bp,ui,id,same);
        if let Some(review)=bp.media.take_manual_discard_confirmation(scope,ui.ctx().viewport_id(),
            frame,f.now,ticket,instance,live.as_ref(),front) {
            // Retire this exact one-shot before invoking the original scoped
            // endpoint. Failed/ambiguous results require a fresh review.
            bp.focus.take_press();
            match super::super::request_recording_control(f.app,crate::app::client_lifecycle::RecordingSurface::Media,
                super::super::RecordingUiAction::DiscardManual(ticket)){
                Ok(())=>bp.media.close_steam_overlay(&mut bp.focus),
                Err(message)=>{
                    let target=bp.media.restore_manual_discard_parent(review);
                    bp.media.pending_focus=Some(target);
                    restore_focus(&mut bp.focus,target);
                    f.app.toast(f.now,message,"");
                }
            }
        }else{
            if bp.media.manual_discard_review.is_some(){bp.media.cancel_steam_overlay(&mut bp.focus);}
            f.app.toast(f.now,t!("Recording state changed"),"");
        }
        ui.ctx().request_repaint();
    }

    if play_req && can_play
        && bp.media.selection_ready(same)
        && !toggle
        && !cycle_sort
        && next_tab.is_none()
        && bp.media.step == 0
        && bp.media.page_step == 0
        && let Some(source_path) = bp.media.album.as_ref().and_then(Album::current_local_path)
    {
        let return_focus = tile_play_origin.unwrap_or(active_tile);
        bp.media.start_playback(return_focus, source_path, f, ui.ctx(), bp.page_focus_epoch);
    }

    if trim_req
        && bp.media.selection_ready(same)
        && !toggle
        && !cycle_sort
        && next_tab.is_none()
        && bp.media.step == 0
        && bp.media.page_step == 0
        && trim_limit.is_some()
    {
        let pending_trim = bp.media.album.as_ref().and_then(|album|
            TrimModalState::open_owned(album, f.app.state.steam_id, id, active_tile));
        if let Some(trim_state) = pending_trim {
            bp.media.remember_asset_return(f.app.state.launch_epoch,bp.page_focus_epoch);
            bp.media.begin_trim(&mut bp.focus, trim_state);
            ui.ctx().request_repaint();
            return f.view.height();
        } else {f.app.toast(f.now,t!("Clip source changed before export"),"");}
    }

    if bp.media.selection_ready(same)
        && !toggle
        && !cycle_sort
        && next_tab.is_none()
        && bp.media.step == 0
        && bp.media.page_step == 0
    {
        let owner = f.app.state.steam_id;
        let shared = bp.media.shared;
        let requested = if share_req {
            Some((ConfirmKind::Share, active_tile))
        } else if delete_req {
            Some((ConfirmKind::Delete, active_tile))
        } else {
            None
        };
        if let Some((kind, origin)) = requested {
            let pending_confirm = bp.media.album.as_ref().and_then(|album| {
                ConfirmState::open_from_album(kind, owner, id, shared, album, origin)
            });
            if let Some(confirm) = pending_confirm {
                bp.media.begin_confirm(&mut bp.focus, confirm);
                ui.ctx().request_repaint();
                return f.view.height();
            } else {
                bp.media.refresh = true;
                f.app.toast(f.now, t!("Unable to load local media"), "");
            }
        }
    }

    if browse && bp.media.steam_overlay.is_none() {
        // Pointer hits can move focus after the window calculation above.
        bp.media.steam_grid_focus = bp.focus.current.and_then(|id|
            steam_shelf_position(&page_items, id).map(|position| (id, position)));
        bp.media.steam_shelf_focus_anchor = focus_anchor.filter(|(id, _)| bp.focus.current == Some(*id));
        let local_focus = bp.media.steam_grid_focus.and_then(|(id, pos)| {
            let row = page_items[pos];
            row.thumb.is_some().then_some((id, row.index))
        });
        if bp.media.steam_shelf_focus_origin.as_ref().map(|(id, _, index)| (*id, *index)) != local_focus {
            bp.media.steam_shelf_focus_origin = local_focus.and_then(|(id, index)| {
                let album = bp.media.album.as_ref()?;
                let origin = MediaD01Origin::capture(album, index)?;
                (origin.requested_index(album) == Some(index)).then_some((id, origin, index))
            });
        }
    }
    bp.media.update(f.app, ui.ctx(), id, toggle, cycle_sort, next_tab);
    f.view.height()
}

#[cfg(test)]
mod tests {
    fn manage_recordings_fixture()->(client::State,super::RecordingManageOwner) {
        let mut state=client::State::default();
        state.phase=client::state::Phase::LoggedIn;
        state.steam_id=model::account_to_steam_id(7);
        state.launch_epoch=8;
        state.account="synthetic".into();
        let owner=super::RecordingManageOwner::admit(&state,9,false,false).unwrap();
        (state,owner)
    }

    #[test]
    fn w52_recording_manage_clips_one_shot_clears_old_screenshot_filter_and_selection() {
        use super::{RecordingManageEntry,MediaTab,SortOrder,Gallery,SteamMediaOverlay};
        use crate::bigpicture::Page;
        use egui::{Id,ViewportId};
        let (_,owner)=manage_recordings_fixture();
        let root=PathBuf::from("synthetic-root");
        let stack=[Page::Settings,Page::Media(0)];
        let mut entry=RecordingManageEntry::after_push(owner,root.clone(),1,14,15,&stack,
            ViewportId::ROOT,Id::new("manage-row")).unwrap();
        let mut gallery=Gallery{tab:MediaTab::Screenshots,shared:true,sort:SortOrder::Name,
            select_index:Some(27),fullscreen:true,filter_dropdown_open:true,
            steam_overlay:Some(SteamMediaOverlay::Filter),game_picker_query:"old".into(),..Default::default()};
        assert_eq!(gallery.tab,MediaTab::Screenshots);
        assert!(gallery.shared && gallery.select_index.is_some());
        gallery=entry.initial_gallery(Some(owner),&root,&stack,15,ViewportId::ROOT,23).unwrap();
        assert_eq!(gallery.tab,MediaTab::Clips);
        assert_eq!(gallery.tab.kind_filter(),Some(super::MediaKind::Clip));
        assert!(!gallery.shared && gallery.select_index.is_none() && !gallery.fullscreen);
        assert!(!gallery.filter_dropdown_open && gallery.steam_overlay.is_none() && gallery.game_picker_query.is_empty());
        assert!(gallery.pending.is_none() && gallery.pending_viewer.is_none() && gallery.viewer_index.is_none());
        assert!(gallery.album.is_none() && gallery.texture.is_none() && gallery.confirm.is_none() && gallery.explicit_replay.is_none());
        assert_eq!(gallery.sort,SortOrder::default());
        assert_eq!(gallery.scope,Some((owner.owner,0,root.clone())));
        assert_eq!(gallery.scope_login_epoch,owner.login);
        assert_eq!(gallery.preview_visit,Some(15));
        assert_eq!(gallery.recording_revision,23);
        assert!(gallery.refresh);
        // This is an initial intent only; the normal tab controls still work.
        gallery.tab=MediaTab::Screenshots;
        assert!(entry.initial_gallery(Some(owner),&root,&stack,15,ViewportId::ROOT,23).is_none());
        assert_eq!(gallery.tab,MediaTab::Screenshots);
        assert_eq!(Gallery::default().tab,MediaTab::All,"ordinary fresh media path is unchanged");
    }

    #[test]
    fn w52_recording_manage_clips_rejects_denied_push_and_replaced_owner_or_visit() {
        use super::{RecordingManageEntry,RecordingManageOwner};
        use crate::bigpicture::Page;
        use egui::{Id,ViewportId};
        let (mut state,owner)=manage_recordings_fixture();
        let root=PathBuf::from("synthetic-root");
        let id=Id::new("manage-row"); let vp=ViewportId::ROOT;
        let stack=[Page::Settings,Page::Media(0)];
        assert!(RecordingManageEntry::after_push(owner,root.clone(),1,14,14,&[Page::Settings],vp,id).is_none());
        assert!(RecordingManageEntry::after_push(owner,root.clone(),1,14,15,&[Page::Settings,Page::Media(42)],vp,id).is_none());
        assert!(RecordingManageEntry::after_push(owner,root.clone(),1,14,16,&stack,vp,id).is_none());
        let mut entry=RecordingManageEntry::after_push(owner,root.clone(),1,14,15,&stack,vp,id).unwrap();
        assert!(RecordingManageOwner::admit(&state,0,false,false).is_none());
        assert!(RecordingManageOwner::admit(&state,9,true,false).is_none());
        assert!(RecordingManageOwner::admit(&state,9,false,true).is_none());
        assert!(entry.initial_gallery(None,&root,&stack,15,vp,0).is_none());
        state.steam_id=model::account_to_steam_id(8);
        let replacement=RecordingManageOwner::admit(&state,10,false,false).unwrap();
        assert!(entry.initial_gallery(Some(replacement),&root,&stack,15,vp,0).is_none());
        state.steam_id=owner.owner; state.launch_epoch=owner.login+1;
        let relogin=RecordingManageOwner::admit(&state,10,false,false).unwrap();
        assert!(entry.initial_gallery(Some(relogin),&root,&stack,15,vp,0).is_none());
        assert!(entry.initial_gallery(Some(owner),Path::new("replacement-root"),&stack,15,vp,0).is_none());
        assert!(entry.initial_gallery(Some(owner),&root,&stack,16,vp,0).is_none());
        assert!(!entry.same_destination(&[Page::Settings,Page::Media(42)],15,vp));
        assert!(!entry.applied);
        entry.revoked=true;
        assert!(entry.initial_gallery(Some(owner),&root,&stack,15,vp,0).is_none());
        state.phase=client::state::Phase::default();
        assert!(RecordingManageOwner::admit(&state,10,false,false).is_none());
    }

    #[test]
    fn w52_recording_manage_clips_direct_b_restores_only_exact_settings_opener() {
        use super::{RecordingManageEntry,RecordingManageOwner};
        use crate::bigpicture::{BigPicture,Page};
        use egui::{Id,ViewportId};
        let (_,owner)=manage_recordings_fixture();
        let root=PathBuf::from("synthetic-root");
        let opener=Id::new("actual-manage-row");
        let mut bp=BigPicture::default();
        bp.open(Page::Settings,1.0);
        let parent=bp.stack.len(); let origin=bp.page_focus_epoch;
        bp.focus.current=Some(opener);
        bp.open(Page::Media(0),2.0);
        let entry=RecordingManageEntry::after_push(owner,root.clone(),parent,origin,bp.page_focus_epoch,
            &bp.stack,ViewportId::ROOT,opener).unwrap();
        assert!(!entry.returned_to_opener(Some(owner),&root,&bp.stack,bp.page_focus_epoch,ViewportId::ROOT,Some(opener)));
        bp.back(3.0);
        assert_eq!(bp.page(),Page::Settings);
        assert_eq!(bp.focus.current,Some(opener));
        assert!(entry.returned_to_opener(Some(owner),&root,&bp.stack,bp.page_focus_epoch,ViewportId::ROOT,bp.focus.current));
        assert!(!entry.returned_to_opener(Some(RecordingManageOwner{account_epoch:owner.account_epoch+1,..owner}),
            &root,&bp.stack,bp.page_focus_epoch,ViewportId::ROOT,bp.focus.current));
        assert!(!entry.returned_to_opener(Some(owner),&root,&bp.stack,bp.page_focus_epoch.wrapping_add(1),ViewportId::ROOT,bp.focus.current));
        assert!(!entry.returned_to_opener(Some(owner),&root,&bp.stack,bp.page_focus_epoch,ViewportId::ROOT,Some(Id::new("different row"))));
    }

    #[test]
    fn w52_native_replay_delivery_never_substitutes_another_index_or_expired_proof() {
        use super::explicit_replay_delivery_admitted;
        assert!(explicit_replay_delivery_admitted(true, true, true));
        assert!(!explicit_replay_delivery_admitted(true, false, true), "missing/replaced publication");
        assert!(!explicit_replay_delivery_admitted(true, true, false), "expired/revoked after worker");
        assert!(!explicit_replay_delivery_admitted(true, false, false));
        assert!(explicit_replay_delivery_admitted(false, false, false), "ordinary Gallery unchanged");
    }

    use super::{
        Album, FileIdentity, Gallery, MediaD01Origin, MediaTab, PAGE_SIZE, PendingViewer, Reply,
        SortOrder, ViewerDestination, ViewerDirs, ViewerIndex, ViewerScope, location, scan_filtered,
        scan_filtered_while, viewer_destination_index, viewer_thumb_attempts,
    };
    use std::path::{Path, PathBuf};
    use tokio::sync::oneshot;

    fn w52_viewer_fixture(root: &Path) -> (PathBuf, Album, ViewerIndex) {
        let scope = ViewerScope {
            owner: 7, game: 42, root: root.to_owned(), login: 8, visit: 9, shared: false,
            sort: SortOrder::Name, tab: MediaTab::Screenshots, publication: 11,
        };
        let path = location(root, scope.owner, scope.game).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        for name in ["a.png", "b.png", "c.png"] {
            // Only file metadata participates in these fixtures. Never read a
            // user's library and never call a real decoder or external tool.
            std::fs::write(path.join(name), name.as_bytes()).unwrap();
        }
        let mut dirs = ViewerDirs { enabled: true, ..Default::default() };
        let album = scan_filtered_while(root, scope.owner, scope.game, scope.shared, scope.sort,
            scope.tab, None, None, &mut dirs, &|| true).unwrap().unwrap();
        let index = ViewerIndex { scope, dirs, assets: Default::default(), receipt_dir: None };
        (path, album, index)
    }

    #[test]
    fn w52_capture_receipt_refreshes_matching_open_shelf_without_choosing_a_photo() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let owner = model::account_to_steam_id(7);
        let path = location(root, owner, 42).unwrap().join("quick.png");
        let mut g = Gallery { scope: Some((owner, 0, root.into())), scope_login_epoch: 8,
            preview_visit: Some(9), ..Default::default() };
        assert!(g.admits_capture_refresh(owner, 8, root, 42, &path, 0, 9));
        assert!(!g.admits_capture_refresh(owner, 9, root, 42, &path, 0, 9));
        assert!(!g.admits_capture_refresh(owner, 8, root, 42, &path, 0, 10));
        assert!(!g.admits_capture_refresh(owner + 1, 8, root, 42, &path, 0, 9));
        assert!(!g.admits_capture_refresh(owner, 8, root, 43, &path, 0, 9));
        assert!(!g.admits_capture_refresh(owner, 8, root, 42, &root.join("quick.png"), 0, 9));
        g.scope = Some((owner, 42, root.into()));
        assert!(g.admits_capture_refresh(owner, 8, root, 42, &path, 42, 9));
        assert!(!g.admits_capture_refresh(owner, 8, root, 42, &path, 41, 9));
        g.shared = true;
        assert!(!g.admits_capture_refresh(owner, 8, root, 42, &path, 42, 9));
        g.shared = false;
        g.tab = MediaTab::Clips;
        assert!(!g.admits_capture_refresh(owner, 8, root, 42, &path, 42, 9));
        assert!(g.select_index.is_none() && g.pending_focus.is_none());
    }

    #[test]
    fn w52_screenshot_preview_and_crop_keep_the_original_across_insert_and_replacement() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = location(root, 7, 42).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        let png = |name: &str, color: [u8; 4]| {
            image::RgbaImage::from_pixel(3, 2, image::Rgba(color)).save(path.join(name)).unwrap();
        };
        let scan = || {
            let mut dirs = ViewerDirs::default();
            scan_filtered_while(root, 7, 42, false, SortOrder::Name, MediaTab::Screenshots,
                None, None, &mut dirs, &|| true).unwrap().unwrap()
        };
        png("b.png", [220, 0, 0, 255]);
        png("c.png", [0, 0, 220, 255]);
        let mut album = scan();
        let origin = MediaD01Origin::capture(&album, 0).unwrap();
        let red = album.load_d01_target(&origin).unwrap().unwrap();
        assert_eq!(red.pixels[0], egui::Color32::from_rgb(220, 0, 0));
        let old_key = CardThumbKey { path: path.join("b.png"), stamp: album.inspected.unwrap() };
        let opener = album.tile_focus_id(0);
        let mut g = Gallery { scope: Some((7, 42, root.into())), scope_login_epoch: 8,
            preview_visit: Some(9), album: Some(album), steam_grid_offset: 730.0,
            steam_shelf_anchor: Some((opener, 0.25)), ..Default::default() };
        g.remember_asset_return(8, 9);
        png("a.png", [0, 220, 0, 255]);
        let mut reordered = scan();
        let exact = origin.for_passive_preview(&reordered, 0, true).unwrap();
        assert_eq!(exact.requested_index(&reordered), Some(1));
        assert_eq!(reordered.load_d01_target(&exact).unwrap().unwrap().pixels[0], red.pixels[0]);
        assert_eq!(crop_review::restore_opener(&mut g, Some(opener)), shot_focus_id());
        let pose = g.asset_return.as_ref().unwrap();
        assert!(g.asset_return_pending && g.refresh && g.trim_child_return_edge);
        assert_eq!((pose.resolve(&reordered), pose.offset, pose.anchor_fraction), (Some(1), 730.0, Some(0.25)));

        // The pathname and format are unchanged, but new pixels live in a new file.
        png("replacement.png", [0, 220, 0, 255]);
        std::fs::rename(path.join("replacement.png"), &old_key.path).unwrap();
        let mut changed = scan();
        let (dir, parent) = changed.entry_dir(1).unwrap();
        assert!(!current_card_key(parent, dir, &old_key));
        let fresh = MediaD01Origin::capture(&changed, 1).unwrap();
        assert_ne!(fresh.stamp, Some(old_key.stamp));
        assert!(origin.for_passive_preview(&changed, 1, true).is_none());
        assert_ne!(pose.resolve(&changed), Some(1)); // Back may focus a distinct verified neighbor
        let (missing, prepared) = changed.load_gallery_selection(None);
        assert!(matches!(missing, Some(Err(ShotError::Missing))) && !prepared);
        assert!(changed.inspected.is_none() && changed.selected_id.is_none());
        let new_image = changed.load_d01_target(&fresh).unwrap().unwrap();
        assert_eq!(new_image.pixels[0], egui::Color32::from_rgb(0, 220, 0));
        crop_review::restore_opener(&mut g, None);
        assert!(g.asset_return.is_none() && !g.asset_return_pending);
    }

    #[test]
    fn w52_viewer_adjacent_reuses_the_order_and_only_decodes_the_exact_target() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, album, index) = w52_viewer_fixture(tmp.path());
        let pos = viewer_destination_index(0, album.names.len(), -1, 0);
        let item = index.item(&album, pos).unwrap();
        assert!(item.matches_album(&album));
        let mut decoded = Vec::new();
        let stamp = item.key.stamp;
        let result = item.decode_with(&|| true, |name| {
            decoded.push(name.to_owned());
            (Some(FileIdentity(stamp.0, stamp.1)), Ok((None, stamp, None)))
        });
        assert!(matches!(result, Some(Ok((None, _, None)))));
        assert_eq!(decoded, [std::ffi::OsString::from("c.png")]);
        assert_eq!(viewer_destination_index(0, 0, 1, 1), 0);
        assert_eq!(viewer_destination_index(0, PAGE_SIZE * 2, 0, -1), PAGE_SIZE);
    }

    #[test]
    fn w52_viewer_previous_texture_cache_rechecks_identity_and_skips_second_decode() {
        use super::*;
        let tmp = tempfile::tempdir().unwrap();
        let (path, album, index) = w52_viewer_fixture(tmp.path());
        let scope = index.scope.clone();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut g = Gallery {
            album: Some(album), viewer_index: Some(index), fullscreen: true, ..Default::default()
        };
        let item_at = |g: &Gallery, i| g.viewer_index.as_ref().unwrap()
            .item(g.album.as_ref().unwrap(), i).unwrap();
        let calls = std::cell::Cell::new(0);
        let cold = |item: &ViewerItem, color| {
            let stamp = item.key.stamp;
            item.adjacent_preview_with(false, &|| true, || {
                calls.set(calls.get() + 1);
                Some(Ok((Some(egui::ColorImage::filled([3, 2], color)), stamp, None)))
            }).unwrap()
        };
        let a = item_at(&g, 0);
        let reply = cold(&a, egui::Color32::RED);
        assert!(g.install_adjacent(&ctx, a, reply));
        let a_texture = g.texture.as_ref().unwrap().id();
        let b = item_at(&g, 1);
        let reply = cold(&b, egui::Color32::BLUE);
        assert!(g.install_adjacent(&ctx, b, reply));
        let b_texture = g.texture.as_ref().unwrap().id();
        assert_ne!(a_texture, b_texture);
        let a = item_at(&g, 0);
        let old = g.viewer_previous.as_ref().unwrap();
        assert!(old.matches(&scope, &a, &ctx));
        assert!(!old.matches(&scope, &a, &egui::Context::default()));
        for wrong in [
            ViewerScope { owner: scope.owner+1, ..scope.clone() },
            ViewerScope { login: scope.login+1, ..scope.clone() },
            ViewerScope { game: scope.game+1, ..scope.clone() },
            ViewerScope { visit: scope.visit+1, ..scope.clone() },
            ViewerScope { publication: scope.publication+1, ..scope.clone() },
            ViewerScope { shared: true, ..scope.clone() },
        ] {
            assert!(!old.matches(&wrong, &a, &ctx));
        }
        assert!(a.adjacent_preview_with(true, &|| false, || panic!("cancelled cached decode")).is_none());
        let authoritative = a.adjacent_preview_with(true, &|| true, || panic!("redundant decode")).unwrap();
        assert!(matches!(&authoritative, AdjacentPreview::Cached));
        assert!(g.install_adjacent(&ctx, a, authoritative));
        assert_eq!(g.texture.as_ref().unwrap().id(), a_texture);
        assert_eq!(g.viewer_previous.as_ref().unwrap().texture.id(), b_texture);
        assert_eq!(calls.get(), 2, "A -> B -> A uses exactly two cold decodes/uploads");
        assert!(viewer_cache_neighbors(0, 2, 3)); // wrap at real row boundary
        assert!(!viewer_cache_neighbors(0, 3, 5));
        assert!(!viewer_cache_neighbors(1, 1, 3));
        assert!(!viewer_cache_neighbors(0, 1, 1));
        let b = item_at(&g, 1);
        // Cache selection can match before the worker; replacement after that
        // selection must still deny both the worker and consumption routes.
        assert!(g.viewer_previous.as_ref().unwrap().matches(&scope, &b, &ctx));
        let late = b.adjacent_preview_with(true, &|| true, || panic!("redundant decode")).unwrap();
        std::fs::write(path.join("b.png"), b"synthetic new version with different length").unwrap();
        assert!(b.adjacent_preview_with(true, &|| true, || panic!("stale decode")).is_none());
        assert!(!g.install_adjacent(&ctx, b, late));
        assert_eq!(g.texture.as_ref().unwrap().id(), a_texture);
        let _ = g.leave_fullscreen();
        assert!(g.viewer_previous.is_none());
        // No renderer in this synthetic fixture: consume every actual tex delta.
        drop(g);
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
    }

    #[test]
    fn w52_viewer_adjacent_replaced_name_retreats_without_decoding_the_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, album, index) = w52_viewer_fixture(tmp.path());
        let wanted = MediaD01Origin::capture(&album, 1).unwrap();
        let item = index.item(&album, 1).unwrap();
        std::fs::write(path.join("b.png"), b"replacement with a different stamp").unwrap();
        assert!(item.decode_with(&|| true, |_| panic!("old ticket touched replacement")).is_none());
        let (fresh, _) = scan_filtered(tmp.path(), 7, 42, false, SortOrder::Name,
            MediaTab::Screenshots, None, true, &|| true).unwrap().unwrap();
        let safe = wanted.exact_or_distinct(&fresh, 1).unwrap();
        assert_ne!(safe.path, wanted.path);
        assert!(safe.requested_index(&fresh).is_some());
    }

    #[test]
    fn w52_viewer_adjacent_late_decode_cannot_survive_revoked_receiver_or_changed_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, album, index) = w52_viewer_fixture(tmp.path());
        let item = index.item(&album, 1).unwrap();
        let active = std::cell::Cell::new(true);
        let stamp = item.key.stamp;
        let fake = || (Some(FileIdentity(stamp.0, stamp.1)), Ok((None, stamp, None)));
        assert!(item.decode_with(&|| active.get(), |_| { active.set(false); fake() }).is_none());
        active.set(true);
        assert!(item.decode_with(&|| active.get(), |_| {
            std::fs::write(path.join("new.png"), b"directory revision").unwrap();
            fake()
        }).is_none());
    }

    #[test]
    fn w52_viewer_admission_covers_visit_identity_projection_and_publication() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, _, index) = w52_viewer_fixture(tmp.path());
        let key = index.scope;
        let mut g = Gallery {
            scope: Some((key.owner,key.game,key.root.clone())), scope_login_epoch: key.login,
            preview_visit: Some(key.visit), shared: key.shared, sort: key.sort, tab: key.tab,
            recording_revision: key.publication, fullscreen: true, ..Default::default()
        };
        assert_eq!(g.viewer_scope(true).as_ref(), Some(&key));
        assert_eq!(g.viewer_scope(false), None);
        let (tx, rx) = oneshot::channel::<Reply>();
        g.pending = Some(rx);
        g.pending_viewer = Some(PendingViewer {
            scope: key.clone(), destination: Some(ViewerDestination { index: 1, origin: None }),
        });
        let retired = g.retire_viewer_preview().unwrap().destination.unwrap();
        assert_eq!(viewer_destination_index(retired.index, 3, -1, 0), 0);
        assert!(tx.is_closed(), "B cannot install after A -> B -> A");
        let (tx, rx) = oneshot::channel::<Reply>();
        g.pending = Some(rx);
        g.pending_viewer = Some(PendingViewer { scope: key.clone(), destination: None });
        g.leave_fullscreen();
        assert!(tx.is_closed());
        let (tx, rx) = oneshot::channel::<Reply>();
        g.pending = Some(rx);
        g.pending_viewer = Some(PendingViewer { scope: key.clone(), destination: None });
        assert!(g.observe_recording_revision(key.publication + 1));
        assert!(tx.is_closed() && g.refresh);
        assert_ne!(g.viewer_scope(true).as_ref(), Some(&key));
        g.recording_revision = key.publication;
        g.preview_visit = Some(key.visit + 1);
        assert_ne!(g.viewer_scope(true).as_ref(), Some(&key));
        g.preview_visit = Some(key.visit);
        g.scope_login_epoch += 1;
        assert_ne!(g.viewer_scope(true).as_ref(), Some(&key));
        g.scope_login_epoch = key.login;
        g.shared = !key.shared;
        assert_ne!(g.viewer_scope(true).as_ref(), Some(&key));
        g.shared = key.shared;
        g.sort = SortOrder::Oldest;
        assert_ne!(g.viewer_scope(true).as_ref(), Some(&key));
        g.sort = key.sort;
        g.tab = MediaTab::Clips;
        assert_ne!(g.viewer_scope(true).as_ref(), Some(&key));
    }

    #[test]
    fn w52_viewer_cancelled_cold_attempt_does_not_try_the_second_seek() {
        let active = std::cell::Cell::new(true);
        let mut tried = Vec::new();
        assert!(!viewer_thumb_attempts(&|| active.get(), |seek, timeout| {
            tried.push((seek.to_owned(), timeout.as_secs()));
            active.set(false);
            false
        }));
        assert_eq!(tried, [("0.5".to_owned(), 3)]);
        assert!(!viewer_thumb_attempts(&|| false, |_, _| panic!("revoked before spawn")));
        let mut tried = Vec::new();
        assert!(viewer_thumb_attempts(&|| true, |seek, timeout| {
            tried.push((seek.to_owned(), timeout.as_secs()));
            seek == "0"
        }));
        assert_eq!(tried, [("0.5".to_owned(), 3), ("0".to_owned(), 2)]);
    }

    #[test]
    fn w52_viewer_revocation_interrupts_the_existing_scanner_not_a_second_worker() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, _, _) = w52_viewer_fixture(tmp.path());
        for i in 0..32 { std::fs::write(path.join(format!("synthetic-{i}.png")), b"fake").unwrap(); }
        let calls = std::cell::Cell::new(0);
        let current = || {
            calls.set(calls.get() + 1);
            calls.get() < 15
        };
        let result = scan_filtered_while(tmp.path(), 7, 42, false, SortOrder::Name,
            MediaTab::Screenshots, None, None, &mut ViewerDirs::default(), &current);
        assert!(matches!(result, Err(e) if e.kind() == std::io::ErrorKind::Interrupted));
        assert_eq!(calls.get(), 15);
    }

    #[test]
    fn w52_local_fullscreen_long_title_reserves_badge_space() {
        use super::*;

        for (width, scale) in [(600.0, 0.75), (360.0, 1.0), (280.0, 1.5)] {
            let stage = Rect::from_min_size(pos2(24.0, 36.0), vec2(width, 220.0));
            let (caption, badge) = local_fullscreen_heading(stage, scale);
            // A caption that fills the old full-width layout could reach the
            // badge. Its new draw/ellipsis bound leaves the badge and a gap.
            assert!(stage.intersects(badge));
            assert_eq!(caption.center().x, stage.center().x);
            assert!(caption.width() > 1.0);
            assert!(caption.left() >= stage.left());
            assert!(caption.right() + 8.0 * scale <= badge.left());
            assert!(!caption.intersects(badge));
            assert_eq!(badge.right() + 8.0 * scale, stage.right());
        }

        let narrow = Rect::from_min_size(pos2(24.0, 36.0), vec2(120.0, 100.0));
        let (caption, badge) = local_fullscreen_heading(narrow, 1.0);
        assert_eq!(caption.width(), 0.0);
        assert!(narrow.intersects(badge));
    }

    #[test]
    fn w36_media_return_resolves_exact_asset_then_nearest_distinct_verified_row(){
        use super::*;
        let old=PathBuf::from("/synthetic/original.mp4");
        let stamp=FileStamp(1,2,100,3,4, (0, 0));
        let other=FileStamp(1,3,100,3,4, (0, 0));
        let neighbour=PathBuf::from("/synthetic/neighbor.mp4");
        assert_eq!(media_asset_return_index(&old,stamp,5,[
            (1,old.clone(),stamp),(5,neighbour.clone(),other)]),Some(1));
        assert_eq!(media_asset_return_index(&old,stamp,5,[
            (5,old.clone(),other),(4,neighbour.clone(),other),(8,PathBuf::from("/synthetic/far.mp4"),other)]),Some(4));
        assert_eq!(media_asset_return_index(&old,stamp,5,[(5,old.clone(),other)]),None);
        assert_eq!(media_asset_return_index(&old,stamp,5,[(1,old.clone(),stamp),(2,old.clone(),stamp),(4,neighbour,other)]),Some(4));
    }

    #[test]
    fn w50_trim_layout_reserves_fully_visible_footer_and_range_rows_at_scaled_clip() {
        use super::*;
        for scale in [1.42_f32, 1.50] {
            let area = Rect::from_min_max(pos2(12.0, 55.0),
                pos2(1920.0 / scale - 12.0, 1080.0 / scale - 20.0));
            let clip = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - 60.0));
            for (jobs, retry) in [(false, false), (false, true), (true, false), (true, true)] {
                let layout = TrimCardLayout::new(area, clip, scale, jobs, retry).unwrap();
                assert_eq!(layout.area, clip);
                assert!(clip.contains_rect(layout.card));
                assert!(layout.tile_height >= 20.0);
                assert!(layout.button_height >= MIN_MEDIA_ACTION_PILL_HEIGHT);
                let y = layout.inner.top() + 81.0 * layout.scale;
                let [first,scrub,last] = trim_preview_columns(layout.inner.left(),y,layout.inner.width(),
                    layout.gap,layout.tile_height);
                assert!(clip.contains_rect(first) && clip.contains_rect(scrub) && clip.contains_rect(last));
                assert!(first.right() <= scrub.left() && scrub.right() <= last.left());
                let rows = 5 + usize::from(jobs) + usize::from(retry);
                let control_top = y + layout.tile_height + (4.0 + TRIM_PREVIEW_CAPTION_H) * layout.scale;
                let controls_bottom = control_top + rows as f32 * layout.stride + layout.job_label_height;
                // Rounding of CSS point sums is immaterial; all actual
                // control rectangles end a row gap before the footer.
                assert!(controls_bottom <= layout.footer_y + 0.001);
                let cancel = Rect::from_min_size(pos2(layout.inner.left(), layout.footer_y),
                    vec2(layout.tile_width, layout.button_height));
                let export = cancel.translate(vec2(layout.tile_width + layout.gap, 0.0));
                assert!(clip.contains_rect(cancel) && clip.contains_rect(export));
                assert!(layout.card.contains_rect(cancel) && layout.card.contains_rect(export));
                assert!(controls_bottom - 6.0 * layout.scale <= cancel.top());
                // A real reflow changes the input witness, not the saved
                // cursor/range. An old held pointer cannot be committed there.
                let next = TrimCardLayout::new(area, clip.shrink(5.0), scale, jobs, retry).unwrap();
                let key = TimelineGeometry::new(cancel, cancel, scale, layout.scale).unwrap();
                let next_cancel = Rect::from_min_size(pos2(next.inner.left(), next.footer_y),
                    vec2(next.tile_width, next.button_height));
                let next_key = TimelineGeometry::new(next_cancel,next_cancel,scale,next.scale).unwrap();
                assert_ne!(key, next_key);
                let mut pointer = TimelinePointer::default();
                pointer.observe(1, Some(key), TimelinePointerSample { live: true, ..Default::default() });
                assert!(pointer.observe(2, Some(key), w40_c51_press(cancel.center().x)).started);
                assert_eq!(pointer.observe(3, Some(next_key), w40_c51_release(next_cancel.center().x)).committed_x, None);
            }
            assert!(TrimCardLayout::new(area, Rect::NOTHING, scale, false, false).is_none());
        }
    }

    #[test]
    fn w51_trim_compact_body_keeps_footer_and_all_logical_rows_reachable() {
        use super::*;
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for height in [260.0, 320.0, 400.0, 480.0, 640.0] {
                for (jobs, retry) in [(false, false), (true, false), (false, true), (true, true)] {
                    let view = Rect::from_min_size(pos2(12.0, 22.0), vec2(570.0, height));
                    let layout = TrimCardLayout::new(view, view, scale, jobs, retry).unwrap();
                    assert!(view.contains_rect(layout.card));
                    assert!(layout.tile_height >= 20.0);
                    assert!(layout.tile_width >= 44.0 && layout.button_height >= 44.0);
                    let footer = Rect::from_min_size(pos2(layout.inner.left(), layout.footer_y),
                        vec2(layout.tile_width, layout.button_height));
                    assert!(layout.card.contains_rect(footer));
                    let review = layout.review_offset();
                    assert!(81.0 * layout.scale >= review - 0.001);
                    assert!((85.0 + TRIM_PREVIEW_CAPTION_H) * layout.scale + layout.tile_height
                        <= review + layout.body_height + 0.001);
                    let rows = 5 + usize::from(jobs) + usize::from(retry);
                    for row in 0..rows {
                        let span = layout.row_span(row, jobs);
                        let offset = layout.reveal(0.0, span);
                        assert!(span.0 >= offset - 0.001 && span.1 <= offset + layout.body_height + 0.001);
                        assert!(offset <= layout.scroll_max + 0.001);
                    }
                }
            }
        }
        let a = trim_control_id("point-inc");
        let b = trim_control_id("set-end");
        let c = trim_start_inc_id();
        let d = trim_retry_id();
        let footer = trim_cancel_id();
        let rows = [(a, 0, 2), (b, 1, 2), (c, 2, 2), (d, 5, 1), (footer, 6, 0)];
        assert_eq!(trim_body_nav_target(&rows, a, true), Some(b));
        assert_eq!(trim_body_nav_target(&rows, c, true), Some(d));
        assert_eq!(trim_body_nav_target(&rows, d, true), Some(footer));
        assert_eq!(trim_body_nav_target(&rows, footer, false), Some(d));
    }

    #[test]
    fn w36_media_trim_rows_fit_and_return_scroll_preserves_visible_anchor(){
        use super::*;
        for width in [0.0,40.0,80.0,150.0,260.0,700.0]{
            let (label,step,value,gap)=trim_step_widths(width,20.0);
            assert!(label>=0.0&&step>=0.0&&value>=0.0&&gap>=0.0);
            assert!((label+step*2.0+value+gap*3.0-width).abs()<0.01);
        }
        assert_eq!(steam_grid_scroll(200.0,400.0,1200.0,0.0,Some((250.0,350.0))),200.0);
        assert_eq!(steam_grid_scroll(200.0,250.0,1200.0,0.0,Some((660.0,720.0))),470.0);
    }

    #[test]
    fn w34_storage_media_mount_requires_exact_unique_covering_row() {
        use super::*;
        let root="1 0 8:1 / / rw - ext4 /dev/root rw";
        let selected="2 1 8:2 / /run/media/user/volume rw - ext4 /dev/data rw";
        let other="3 2 8:2 / /run/media/user/volume/private rw - ext4 /dev/data rw";
        let table=format!("{root}\n{selected}\n{other}");
        assert_eq!(storage_media_covering_mount(&table,Path::new("/run/media/user/volume/steamapps")),Some(selected));
        assert_eq!(storage_media_covering_mount(&table,Path::new("/run/media/user/volume/private/shot.jpg")),Some(other));
        assert_eq!(storage_media_covering_mount(root,Path::new("/run/media/user/volume/steamapps")),None);
        let overmount="4 1 8:2 / /run/media/user/volume rw - ext4 /dev/data rw";
        assert_eq!(storage_media_covering_mount(&format!("{table}\n{overmount}"),Path::new("/run/media/user/volume")),None);
        assert_eq!(storage_media_covering_mount(&format!("{table}\n{selected}"),Path::new("/run/media/user/volume")),None);
    }

    #[test]
    fn w34_storage_media_counts_do_not_turn_unknown_into_zero() {
        use super::*;
        let readout=StorageMediaReadout{screenshots:StorageMediaRead::Ready(Arc::new(Vec::new()),0),
            recordings:StorageMediaRead::Unavailable,recording_volume:Some(true)};
        assert_eq!(storage_media_counts(&readout),vec![(StorageMediaKind::Screenshots,0,0)]);
        assert_eq!(readout.recordings.state(),StorageMediaState::Unavailable);
        assert!(readout.get(StorageMediaKind::Background).is_none());
        let absent=StorageMediaReadout{screenshots:StorageMediaRead::NoAuthorizedContent,recordings:StorageMediaRead::Unavailable,recording_volume:Some(false)};
        assert!(storage_media_counts(&absent).is_empty());
        assert_eq!(absent.screenshots.state(),StorageMediaState::NoAuthorizedContent);
    }

    fn recording_status_fixture(mode: super::recording::RecordingMode, state: Option<super::recording::RecordingState>, app_id: u32)
        -> crate::bigpicture::RecordingControlSnapshot {
        use super::recording::RecordingState;
        let active = matches!(state.as_ref(), Some(RecordingState::Recording { app_id: Some(game), .. }) if *game == app_id);
        crate::bigpicture::RecordingControlSnapshot {
            mode, state, reviewing: false, awaiting_return: false, review_elsewhere: false,
            can_review: !active, can_save: false, sealed_ticket: None, manual_ticket: None,
            savable_ms: None, recent: None, can_revoke: active, elapsed: 0, app_id: Some(app_id),
        }
    }

    #[test]
    fn w52_media_recording_status_hotkey_requires_current_live_background_and_real_export() {
        use super::*;
        use recording::{RecordingCapabilityReadback, RecordingMode, RecordingReadbackPhase, RecordingScope, RecordingState};
        let scope = RecordingScope { account: 11, app_id: 77, session: 5, output: "fixture-output".into() };
        let other_game = RecordingScope { app_id: 88, ..scope.clone() };
        let other_output = RecordingScope { output: "different-output".into(), ..scope.clone() };
        let hotkey = t!("Return to the game and press Guide + Select to save a clip.");
        let read = RecordingCapabilityReadback { phase: RecordingReadbackPhase::Healthy { started_unix_secs: 10 }, sealed_replay_ms: Some(1100) };
        let mut control = recording_status_fixture(RecordingMode::Background, Some(RecordingState::Idle), scope.app_id);
        for state in [Some(RecordingState::Idle), Some(RecordingState::Unavailable { reason: "No first approved recording frame" }), None, Some(RecordingState::Saving)] {
            control.state = state;
            control.can_review = !matches!(control.state.as_ref(), Some(RecordingState::Saving));
            // Even an injected old ticket or capability cannot turn an idle,
            // failed, unknown, or saving route into a Media replay.
            control.can_save = true;
            control.sealed_ticket = Some(std::time::Instant::now());
            control.savable_ms = Some(30000);
            let ready = media_live_replay_available(&control, &scope, Some(&scope), Some(read), false, true);
            assert!(!ready);
            let rows = media_recording_rows(&control, &scope, Some(&scope), ready);
            assert!(!rows.iter().any(|r| r.label == hotkey || matches!(r.action, MediaD01Action::Recording(MediaRecordingAction::SaveRecent(_, _)))));
            if let Some(RecordingState::Unavailable { reason }) = control.state.as_ref() {
                assert!(rows.iter().any(|r| !r.enabled && r.label == recording::capture_unavailable_label(reason)));
            }
            if control.can_review {
                assert!(rows.iter().any(|r| r.enabled && r.action == MediaD01Action::Recording(MediaRecordingAction::Review)));
            }
        }
        control.state = Some(RecordingState::Recording { started_unix_secs: 10, app_id: Some(scope.app_id) });
        control.can_revoke = true;
        control.can_review = false;
        let ready = |target, proof, busy, tools| media_live_replay_available(&control, &scope, target, proof, busy, tools);
        assert!(ready(Some(&scope), Some(read), false, true));
        assert!(!ready(Some(&scope), Some(read), true, true));
        assert!(!ready(Some(&scope), Some(read), false, false));
        assert!(!ready(Some(&scope), None, false, true));
        assert!(!ready(Some(&scope), Some(RecordingCapabilityReadback { sealed_replay_ms: Some(0), ..read }), false, true));
        assert!(!ready(Some(&scope), Some(RecordingCapabilityReadback { phase: RecordingReadbackPhase::Starting, ..read }), false, true));
        assert!(!ready(Some(&scope), Some(RecordingCapabilityReadback { phase: RecordingReadbackPhase::Healthy { started_unix_secs: 11 }, ..read }), false, true));
        assert!(!ready(Some(&other_game), Some(read), false, true));
        assert!(!ready(Some(&other_output), Some(read), false, true));
        let rows = media_recording_rows(&control, &scope, Some(&scope), ready(Some(&scope), Some(read), false, true));
        assert_eq!(rows.iter().filter(|r| r.label == hotkey && !r.enabled).count(), 1);
        assert_eq!(rows.iter().filter(|r| r.enabled).count(), 1);
        assert!(rows.iter().any(|r| r.label == t!("Stop recording") && r.action == MediaD01Action::Recording(MediaRecordingAction::Stop)));
        assert!(MediaRecordingAction::SaveRecent(std::time::Instant::now(), 1100).root().is_none());
        control.state = Some(RecordingState::Recording { started_unix_secs: 10, app_id: Some(other_game.app_id) });
        assert!(!media_live_replay_available(&control, &scope, Some(&scope), Some(read), false, true));
        control.state = Some(RecordingState::Recording { started_unix_secs: 10, app_id: Some(scope.app_id) });
        control.mode = RecordingMode::Manual;
        assert!(!media_live_replay_available(&control, &scope, Some(&scope), Some(read), false, true));
        let rows = media_recording_rows(&control, &scope, Some(&scope), false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, t!("Stop and save recording"));
        assert_eq!(rows[0].action, MediaD01Action::Recording(MediaRecordingAction::Stop));
    }

    #[test]
    fn w52_media_recording_recent_receipt_is_scoped_and_single_for_both_modes() {
        use super::*;
        use crate::app::client_lifecycle::{RecordingSaveFailure as Failure, RecordingUiLifecycle, identity};
        use recording::{RecordingMode, RecordingScope, RecordingState};
        let now = std::time::Instant::now();
        let scope = RecordingScope { account: 11, app_id: 77, session: 5, output: "fixture-output".into() };
        let launch = Some(identity(&scope));
        let other = RecordingScope { app_id: 88, ..scope.clone() };
        for mode in [RecordingMode::Manual, RecordingMode::Background] {
            let mut ui = RecordingUiLifecycle::default();
            ui.bind_session(Some(scope.account), 1, launch);
            ui.observe(&scope);
            let mut control = recording_status_fixture(mode, Some(RecordingState::Saving), scope.app_id);
            control.can_review = false;
            ui.record_recent_admission(scope.clone(), 42, false);
            control.recent = ui.recent_state_at(launch, now);
            let rows = media_recording_rows(&control, &scope, ui.target(launch), false);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].label, t!("Saving"));
            assert!(!rows[0].enabled);
            assert!(ui.record_recent_terminal(&scope, 42, Ok(500), now));
            assert!(!ui.record_recent_terminal(&scope, 42, Ok(30000), now));
            control.recent = ui.recent_state_at(launch, now);
            let saved = format!("{} (500 ms)", t!("Clip saved"));
            // A stale manager Saving phase must not duplicate or override
            // the terminal scoped receipt. Repaints display one status row.
            for _ in 0..2 {
                let rows = media_recording_rows(&control, &scope, ui.target(launch), false);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].label, saved);
                assert!(!rows[0].enabled);
            }
            for (job, reason) in [(43, Failure::DestinationFull), (44, Failure::Cancelled)] {
                ui.record_recent_admission(scope.clone(), job, false);
                assert!(ui.record_recent_terminal(&scope, job, Err(reason), now));
                control.recent = ui.recent_state_at(launch, now);
                let rows = media_recording_rows(&control, &scope, ui.target(launch), false);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].label, format!("{}: {}", t!("Recording save not confirmed"), reason.message()));
                assert!(!rows[0].enabled);
            }
            control.state = Some(RecordingState::Idle);
            assert!(media_recording_rows(&control, &scope, Some(&other), false).iter()
                .all(|r| r.label != format!("{}: {}", t!("Recording save not confirmed"), Failure::Cancelled.message())));
            ui.record_recent_admission(scope.clone(), 45, false);
            assert!(ui.record_recent_terminal(&scope, 45, Ok(1100), now));
            control.recent = ui.recent_state_at(launch, now);
            assert_eq!(media_recording_rows(&control, &scope, ui.target(launch), false)[0].label,
                format!("{} (00:01.100)", t!("Clip saved")));
            assert!(ui.recent_state_at(launch, now + std::time::Duration::from_secs(30)).is_none());
            ui.record_recent_admission(scope.clone(), 46, false);
            ui.bind_session(Some(scope.account), 1, Some(identity(&other)));
            ui.observe(&other);
            assert!(!ui.record_recent_terminal(&scope, 46, Ok(500), now));
            assert!(ui.recent_state_at(Some(identity(&other)), now).is_none());
            assert!(!media_recording_rows(&control, &scope, ui.target(Some(identity(&other))), false).iter()
                .any(|r| r.label == saved || r.label == format!("{} (00:01.100)", t!("Clip saved"))));
        }

        // Off is the real lifecycle transition: the ordinary notice is
        // retired while the already admitted job remains available read-only.
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(scope.account), 1, launch);
        ui.observe(&scope);
        let exact = identity(&scope);
        let off = |ui: &RecordingUiLifecycle, game, login, expected: &RecordingScope, at| {
            media_recording_off_projection(ui, game, exact, login, expected, at)
        };
        assert!(off(&ui, scope.app_id, 1, &scope, now).is_none());
        let assert_status = |projected: Option<MediaRecordingProjection>, label: &str| {
            let projected = projected.expect("a same-game admitted receipt");
            assert_eq!(projected.scope, scope);
            assert_eq!(projected.login_epoch, 1);
            assert!(!projected.reviewing);
            assert_eq!(projected.rows.len(), 1);
            assert_eq!(projected.rows[0].label, label);
            assert!(!projected.rows[0].enabled);
            assert_eq!(projected.rows[0].action, MediaD01Action::RecordingStatus);
        };

        let mut control = recording_status_fixture(
            RecordingMode::Background, Some(RecordingState::Saving), scope.app_id,
        );
        ui.record_recent_admission(scope.clone(), 51, false);
        control.recent = ui.recent_state_at(launch, now);
        assert_eq!(media_recording_rows(&control, &scope, ui.target(launch), false).len(), 1);
        ui.retire_pending_notice();
        ui.cancel();
        ui.clear_seal();
        assert!(ui.recent_state_at(launch, now).is_none());
        control.mode = RecordingMode::Off;
        // A stale status and injected legacy controls cannot authorize an Off row.
        control.reviewing = true;
        control.can_review = true;
        control.can_save = true;
        control.manual_ticket = Some(52);
        assert!(media_recording_rows(&control, &scope, ui.target(launch), true).is_empty());

        assert_status(off(&ui, scope.app_id, 1, &scope, now), t!("Saving"));
        assert!(off(&ui, other.app_id, 1, &scope, now).is_none());
        assert!(off(&ui, 0, 1, &scope, now).is_none());
        assert!(off(&ui, scope.app_id, 2, &scope, now).is_none());
        let foreign_owner = RecordingScope { account: 12, ..scope.clone() };
        let foreign_session = RecordingScope { session: 6, ..scope.clone() };
        let other_output = RecordingScope { output: "different-output".into(), ..scope.clone() };
        for wrong in [&foreign_owner, &foreign_session, &other_output] {
            assert!(off(&ui, scope.app_id, 1, wrong, now).is_none());
        }
        assert!(!ui.record_recent_terminal(&scope, 50, Ok(30_000), now));
        assert_status(off(&ui, scope.app_id, 1, &scope, now), t!("Saving"));

        let terminal = now + Duration::from_secs(1);
        // Retiring the ordinary notice makes this false, but the exact
        // readback still records the verified same-job completion.
        assert!(!ui.record_recent_terminal(&scope, 51, Ok(1100), terminal));
        let saved = format!("{} (00:01.100)", t!("Clip saved"));
        assert!(off(&ui, scope.app_id, 1, &scope, now).is_none());
        assert_status(off(&ui, scope.app_id, 1, &scope, terminal), &saved);
        assert_status(off(&ui, scope.app_id, 1, &scope, terminal + Duration::from_millis(29_999)), &saved);
        assert!(off(&ui, scope.app_id, 1, &scope, terminal + Duration::from_secs(30)).is_none());

        ui.record_recent_admission(scope.clone(), 52, false);
        ui.retire_pending_notice();
        assert!(!ui.record_recent_terminal(&scope, 52, Err(Failure::Cancelled), terminal));
        let cancelled = format!("{}: {}", t!("Recording save not confirmed"), Failure::Cancelled.message());
        assert_status(off(&ui, scope.app_id, 1, &scope, terminal), &cancelled);

        ui.record_recent_admission(scope.clone(), 55, false);
        ui.retire_pending_notice();
        assert!(!ui.record_recent_terminal(&scope, 55, Ok(0), terminal));
        let unconfirmed = format!("{}: {}", t!("Recording save not confirmed"), Failure::PublicationUnconfirmed.message());
        assert_status(off(&ui, scope.app_id, 1, &scope, terminal), &unconfirmed);
        ui.observe(&other_output);
        ui.observe(&scope);
        assert!(off(&ui, scope.app_id, 1, &scope, terminal).is_none());

        ui.record_recent_admission(scope.clone(), 53, false);
        ui.bind_session(Some(scope.account), 1, Some(identity(&other)));
        ui.observe(&other);
        assert!(!ui.record_recent_terminal(&scope, 53, Ok(500), terminal));
        assert!(off(&ui, scope.app_id, 1, &scope, terminal).is_none());

        ui.bind_session(Some(scope.account), 1, launch);
        ui.observe(&scope);
        ui.record_recent_admission(scope.clone(), 54, false);
        ui.bind_session(Some(scope.account), 2, launch);
        ui.observe(&scope);
        assert!(off(&ui, scope.app_id, 2, &scope, terminal).is_none());
    }

    #[test]
    fn w31_media_background_no_ticket_is_instruction_not_fake_zero_save() {
        use super::{media_background_replay_row, MediaRecordingAction};
        let ticket=std::time::Instant::now();
        for (allowed,proof,duration) in [(false,Some(ticket),Some(30000)),(true,None,Some(30000)),
            (true,Some(ticket),None),(true,Some(ticket),Some(0))] {
            let (label,action)=media_background_replay_row(allowed,proof,duration);
            assert_eq!(label,t!("Return to the game and press Guide + Select to save a clip."));
            assert!(action.is_none());
            assert!(!label.contains("0:00"));
        }
        let (label,action)=media_background_replay_row(true,Some(ticket),Some(500));
        assert!(label.contains("500 ms"));
        assert_eq!(action,Some(MediaRecordingAction::SaveRecent(ticket,500)));
        let (before,old)=media_background_replay_row(true,Some(ticket),Some(1900));
        let (after,live)=media_background_replay_row(true,Some(ticket),Some(1100));
        assert_ne!(before,after,"the same whole-second bucket must show distinct exact lengths");
        assert_ne!(old,live,"exact short-cache readback must invalidate stale release");
        assert_eq!(live,Some(MediaRecordingAction::SaveRecent(ticket,1100)));
    }

    #[test]
    fn w52_media_short_replay_and_saved_receipt_show_exact_bounded_duration() {
        use super::*;
        let ticket = std::time::Instant::now();
        for (reported, expected_ms, duration, full) in [
            (500, 500, "500 ms", false),
            (1100, 1100, "00:01.100", false),
            (1900, 1900, "00:01.900", false),
            (29999, 29999, "00:29.999", false),
            (30000, 30000, "00:30", true),
            (30001, 30000, "00:30", true),
            (u64::MAX, 30000, "00:30", true),
        ] {
            let (label, action) = media_background_replay_row(true, Some(ticket), Some(reported));
            let verb = if full { t!("Save 30s clip") } else { t!("Save") };
            assert_eq!(label, format!("{verb} ({duration})"));
            assert_eq!(action, Some(MediaRecordingAction::SaveRecent(ticket, expected_ms)));
            if reported <= 30000 {
                // Exact same formatting used by the actual Saved receipt row.
                assert_eq!(media_recording_duration(reported), duration);
            }
        }
        // A real completed duration is not a requested-cap estimate.
        assert_eq!(media_recording_duration(30001), "00:30.001");
        assert_eq!(media_recording_duration(1000), "00:01");
    }

    #[test]
    fn w52_media_short_replay_equal_presentation_still_retires_old_release() {
        use super::*;
        let ticket = std::time::Instant::now();
        let (_, old) = media_background_replay_row(true, Some(ticket), Some(1900));
        let (_, current) = media_background_replay_row(true, Some(ticket), Some(1100));
        let make = |action: Option<MediaRecordingAction>| MediaD01Row {
            // Deliberately identical visible text: clipped/translated captions
            // cannot substitute for the exact scoped SaveRecent length.
            label: t!("Save").into(), divider_after: false, enabled: true,
            action: MediaD01Action::Recording(action.unwrap()),
        };
        let before = make(old);
        let after = make(current);
        assert_eq!(before.label, after.label);
        assert_ne!(before.action, after.action);
        assert_ne!(media_d01_action_id(SteamMediaOverlay::Options, before.action),
            media_d01_action_id(SteamMediaOverlay::Options, after.action));
        let before = media_d01_rows_identity(&[before]);
        let after = media_d01_rows_identity(&[after]);
        assert_ne!(before, after);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut keys = MediaD01KeyFence::default();
        let mut frame = |id, now, events| {
            w112_media_d01_frame(&mut textures, &ctx, &mut focus, &mut keys, id, now, false, false, false, events)
        };
        let point = frame(before, 1.0, vec![]).2.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(before, 1.016, vec![egui::Event::PointerMoved(point)]);
        frame(before, 1.032, vec![]);
        assert!(!frame(before, 1.048, vec![pointer(true)]).0);
        assert!(!frame(after, 1.064, vec![]).0);
        assert!(!frame(after, 1.080, vec![pointer(false)]).0, "old release must not spend a shorter buffer");
        frame(after, 1.096, vec![]);
        frame(after, 1.112, vec![]);
        assert!(!frame(after, 1.128, vec![pointer(true)]).0);
        assert!(frame(after, 1.144, vec![pointer(false)]).0, "fresh same-row reviewed tap still works");
        assert!(!frame(after, 1.160, vec![]).0, "no replay");
    }

    #[test]
    fn w52_media_short_replay_narrow_menu_keeps_duration_and_cancel_visible() {
        use super::*;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let ticket = std::time::Instant::now();
        for (width, scale) in [(180.0, 1.0f32), (200.0, 1.25), (220.0, 1.5)] {
            let layout = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 420.0));
            for duration in [500, 1100, 1900, 29999, 30000, 30001] {
                let (label, action) = media_background_replay_row(true, Some(ticket), Some(duration));
                let row = MediaD01Row {
                    label, divider_after: false, enabled: true,
                    action: MediaD01Action::Recording(action.unwrap()),
                };
                let row_h = (super::super::super::steam_skin::SpMetrics::FIELD_ROW_HEIGHT * scale)
                    .max(paint::MIN_HIT_TARGET_PX);
                let header = 40.0 * scale;
                let div = (2.0 * scale).max(1.0);
                let budget = media_d01_menu_body_budget(layout.height(), scale, header, row_h, div);
                let menu_w = media_d01_menu_width(layout.width(), scale);
                let text_w = (menu_w - 2.0 * zoo::CONTEXT_MENU_PAD_CSS * scale).max(1.0);
                let max_row = (budget - row_h - 2.0 * div).max(0.0);
                let mut measured = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(layout), ..Default::default() }, |ui| {
                    let wrapped = media_d01_wrapped_label(ui.painter(), &row.label, scale, text_w, max_row);
                    let row_height = wrapped.as_ref().map_or(row_h, |g| row_h.max(g.size().y + 8.0 * scale));
                    let g = wrapped.unwrap_or_else(|| ui.painter().layout_no_wrap(
                        row.label.clone(), w::font(16.0 * scale), Color32::PLACEHOLDER));
                    measured = Some((g.text().to_owned(), g.elided, g.size(), row_height));
                });
                textures.finish(&mut out);
                let (visible_text, elided, glyphs, row_height) = measured.unwrap();
                assert_eq!(visible_text, row.label);
                assert!(!elided);
                assert!(glyphs.x <= text_w + 0.5, "duration must fit narrow row: {width}px / {scale}x");
                assert!(glyphs.y <= row_height, "wrapped duration must stay in its row");
                let (spans, list_height) = media_d01_body_offsets(&[row], &[row_height], div);
                let card = Rect::from_center_size(layout.center(),
                    vec2(menu_w, header + (div + list_height + div + row_h).min(budget)));
                let body = media_d01_body_rect(card, header, row_h, div, true);
                let replay = media_d01_list_row_rect(body, spans[0], 0.0);
                let cancel = Rect::from_min_max(pos2(card.left(), card.bottom() - row_h), card.max);
                assert!(layout.contains_rect(card) && body.contains_rect(replay));
                assert!(card.contains_rect(cancel) && replay.bottom() < cancel.top());
            }
        }
    }

    #[test]
    fn w24_media_closed_manual_tail_labels_and_ticket_are_not_stop_or_replay() {
        use super::{manual_recording_choices, MediaRecordingAction};
        use crate::bigpicture::RecordingUiAction;
        let [(save_label, save), (discard_label, discard)] = manual_recording_choices(42);
        assert_eq!(save_label, t!("Save"));
        assert_eq!(discard_label, t!("Discard"));
        assert_ne!(save_label, t!("Stop recording"));
        assert_ne!(save_label, t!("Save 30s clip"));
        assert_eq!(save.root(), Some(RecordingUiAction::SaveManual(42)));
        assert_eq!(discard,MediaRecordingAction::DiscardManual(42));
        assert_eq!(discard.root(), None, "first Discard is only a local review");
        assert_eq!(MediaRecordingAction::Stop.root(), Some(RecordingUiAction::Revoke));
        assert_ne!(manual_recording_choices(43)[0].1, save);
    }

    fn w52_manual_discard_fixture(ticket:u64)->(Gallery,crate::bigpicture::focus::Focus,MediaD01Scope,MediaRecordingProjection) {
        let menu=MediaD01Scope{owner:7,login:8,visit:9,online:true,game:42};
        let projection=MediaRecordingProjection{scope:recording::RecordingScope{account:7,app_id:42,session:3,
            output:"synthetic".into()},login_epoch:8,reviewing:false,
            rows:manual_recording_choices(ticket).into_iter().map(|(label,action)|
                MediaD01Row{label:label.into(),divider_after:false,enabled:true,action:MediaD01Action::Recording(action)}).collect()};
        let mut gallery=Gallery::default();
        let mut focus=crate::bigpicture::focus::Focus::default();
        gallery.open_steam_overlay(&mut focus,SteamMediaOverlay::Options);
        gallery.d01_scope=Some(menu);
        gallery.d01_scroll=37.0;
        focus.current=Some(media_d01_action_id(SteamMediaOverlay::Options,
            MediaD01Action::Recording(MediaRecordingAction::DiscardManual(ticket))));
        (gallery,focus,menu,projection)
    }

    #[test]
    fn w52_manual_discard_review_exact_scope_instance_cancel_back_and_save() {
        let (mut gallery,mut focus,menu,projection)=w52_manual_discard_fixture(77);
        let original=gallery.d01_instance;
        let parent=focus.current.unwrap();
        let viewport=egui::ViewportId::ROOT;
        let key=projection.manual_discard_key(menu,77).unwrap();
        assert!(projection.manual_discard_key(menu,78).is_none());
        assert!(gallery.open_manual_discard_review(&mut focus,key.clone(),viewport,100,1.0));
        let review=gallery.manual_discard_review.as_ref().unwrap();
        assert_ne!(review.instance,original);
        assert_eq!(review.parent_instance,original);
        assert_eq!(focus.current,Some(media_d01_action_id(SteamMediaOverlay::Options,review.cancel_action())));
        assert_eq!(review.rows().last().unwrap().action,review.cancel_action());
        assert!(review.current(menu,review.instance,viewport,101,2.0,Some(&projection),true));
        assert!(!review.current(menu,review.instance,viewport,101,2.0,Some(&projection),false));
        assert!(!review.current(menu,review.instance,viewport,102,2.0,Some(&projection),true));
        assert!(!review.current(menu,review.instance,viewport,101,11.0,Some(&projection),true));
        for different in [MediaD01Scope{owner:8,..menu},MediaD01Scope{login:9,..menu},
            MediaD01Scope{visit:10,..menu},MediaD01Scope{game:43,..menu},MediaD01Scope{online:false,..menu}]{
            assert!(!review.current(different,review.instance,viewport,101,2.0,Some(&projection),true));
        }
        let (_,_,_,later)=w52_manual_discard_fixture(78);
        assert!(!review.current(menu,review.instance,viewport,101,2.0,Some(&later),true));
        let (_,_,_,mut replacement)=w52_manual_discard_fixture(77);
        replacement.scope.session+=1;
        assert!(!review.current(menu,review.instance,viewport,101,2.0,Some(&replacement),true));
        assert!(!review.current(menu,original,viewport,101,2.0,Some(&projection),true));
        let child=review.instance;
        assert!(gallery.dismiss_active_dialog_or_fullscreen()); // B consumes child only
        assert!(gallery.manual_discard_review.is_none());
        assert_eq!(gallery.steam_overlay,Some(SteamMediaOverlay::Options));
        assert_eq!(gallery.pending_focus,Some(parent));
        assert_eq!(gallery.d01_scroll,37.0);
        assert_ne!(gallery.d01_instance,child);
        assert!(gallery.dismiss_active_dialog_or_fullscreen(), "same input batch cannot pop parent");
        assert_eq!(gallery.steam_overlay,Some(SteamMediaOverlay::Options));
        gallery.d01_cancel_edge=false;
        restore_focus(&mut focus,parent);
        assert!(gallery.open_manual_discard_review(&mut focus,key,viewport,102,2.0));
        let replacement_id=gallery.manual_discard_review.as_ref().unwrap().instance;
        gallery.manual_discard_review.as_mut().unwrap().confirmed=Some(103);
        assert!(gallery.take_manual_discard_confirmation(menu,viewport,103,3.0,77,child,Some(&projection),true).is_none());
        assert!(gallery.take_manual_discard_confirmation(menu,viewport,103,3.0,77,replacement_id,Some(&later),true).is_none());
        assert!(gallery.take_manual_discard_confirmation(menu,viewport,103,3.0,77,replacement_id,Some(&projection),true).is_some());
        assert!(gallery.take_manual_discard_confirmation(menu,viewport,103,3.0,77,replacement_id,Some(&projection),true).is_none());
        assert_eq!(MediaRecordingAction::SaveManual(77).root(),Some(crate::bigpicture::RecordingUiAction::SaveManual(77)));
        assert!(MediaRecordingAction::DiscardManual(77).root().is_none());
    }

    #[test]
    fn w52_manual_discard_review_held_double_retarget_touch_and_positive_witness() {
        let (mut gallery,mut focus,menu,projection)=w52_manual_discard_fixture(77);
        assert!(gallery.open_manual_discard_review(&mut focus,projection.manual_discard_key(menu,77).unwrap(),
            egui::ViewportId::ROOT,100,1.0));
        let review=gallery.manual_discard_review.as_mut().unwrap();
        let identity=Id::new("synthetic child paint");
        let geometry=Id::new("synthetic warning layout");
        let rect=Rect::from_min_size(pos2(10.0,10.0),vec2(140.0,64.0));
        let neutral=TimelinePointerSample{live:true,..Default::default()};
        let touch_a=(egui::TouchDeviceId(1),egui::TouchId(11));
        let touch_b=(egui::TouchDeviceId(1),egui::TouchId(12));
        // Same opening frame/held or repeated key cannot arm.
        assert!(!review.confirm_input(identity,geometry,100,rect,true,true,true,false,true,false,true,true,false,neutral));
        review.notice_warning(geometry,101,true,true);
        assert!(!review.confirm_input(identity,geometry,101,rect,false,true,true,false,true,false,true,true,false,neutral));
        assert!(!review.confirm_input(identity,geometry,102,rect,true,true,true,false,true,false,true,true,false,neutral));
        assert!(!review.confirm_input(identity,geometry,103,rect,true,true,true,false,false,false,false,false,false,neutral));
        let pressed=TimelinePointerSample{live:true,pressed:true,down:true,captured_press:true,
            touch:Some(touch_a),touch_start:true,..Default::default()};
        let release_b=TimelinePointerSample{live:true,released_x:Some(30.0),touch:Some(touch_b),touch_end:true,..Default::default()};
        assert!(!review.confirm_input(identity,geometry,104,rect,true,true,false,false,false,false,false,false,false,pressed));
        assert!(!review.confirm_input(identity,geometry,105,rect,true,true,true,false,true,true,false,false,true,release_b));
        let double=TimelinePointerSample{live:false,pressed:true,released_x:Some(30.0),touch:Some(touch_a),
            touch_start:true,touch_end:true,..Default::default()};
        assert!(!review.confirm_input(identity,geometry,106,rect,true,true,true,false,true,true,false,false,true,double));
        assert!(!review.confirm_input(identity,geometry,107,rect,true,true,true,false,false,false,false,false,false,neutral));
        assert!(!review.confirm_input(identity,geometry,108,rect,true,true,true,false,false,false,false,false,false,pressed));
        let release=TimelinePointerSample{live:true,released_x:Some(30.0),touch:Some(touch_a),touch_end:true,..Default::default()};
        assert!(review.confirm_input(identity,geometry,109,rect,true,true,true,false,true,true,false,false,true,release));
        assert!(!review.confirm_input(identity,geometry,109,rect,true,false,true,false,true,true,false,false,true,release));
        assert!(!review.confirm_input(identity,geometry,110,rect,true,true,true,false,true,false,true,false,false,neutral));
        assert_eq!(review.confirmed,Some(109));
        // B takes priority even after a positive input in the same pending batch.
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.manual_discard_review.is_none());
    }

    #[test]
    fn w52_manual_discard_review_actual_focus_and_warning_layout_at_locales() {
        let viewport=egui::ViewportId::ROOT;
        for (scale,lang) in [(1.0_f32,i18n::Lang::English),(1.42,i18n::Lang::SimplifiedChinese),
            (1.5,i18n::Lang::French),(1.5,i18n::Lang::Russian)]{
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let view=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
            let (mut gallery,mut focus,menu,projection)=w52_manual_discard_fixture(77);
            let opened=ctx.cumulative_frame_nr();
            assert!(gallery.open_manual_discard_review(&mut focus,projection.manual_discard_key(menu,77).unwrap(),
                viewport,opened,1.0));
            let review=gallery.manual_discard_review.as_mut().unwrap();
            let confirm_id=media_d01_action_id(SteamMediaOverlay::Options,review.confirm_action());
            let cancel_id=media_d01_action_id(SteamMediaOverlay::Options,review.cancel_action());
            let identity=Id::new(("manual-child",scale.to_bits(),review.instance));
            let geometry=Id::new(("manual-size",scale.to_bits(),review.instance));
            let label=i18n::tr_for_language(lang,"Discard this recording? This cannot be undone.");
            let mut keys=MediaD01KeyFence::default();
            let mut actual=Vec::new();
            for (i,(target,press)) in [(cancel_id,false),(confirm_id,true),(confirm_id,false),(confirm_id,false),(confirm_id,true)].into_iter().enumerate(){
                let mut accepted=false;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,time:Some(1.0+i as f64*0.1),..Default::default()},|ui|{
                    focus.current=Some(target);
                    focus.begin(ui,None,press);
                    let frame=ui.ctx().cumulative_frame_nr();
                    let width=media_d01_menu_width(view.width(),scale);
                    let text_w=(width-2.0*zoo::CONTEXT_MENU_PAD_CSS*scale).max(1.0);
                    let g=media_discard_review_galley(ui.painter(),label,scale,text_w);
                    assert_eq!(g.text(),label);assert!(!g.elided && g.size().x<=text_w+0.5);
                    let row_h=(super::super::super::steam_skin::SpMetrics::FIELD_ROW_HEIGHT*scale).max(paint::MIN_HIT_TARGET_PX);
                    let warning=Rect::from_min_size(pos2(24.0,12.0),vec2(width,g.size().y+8.0*scale));
                    let confirm_rect=Rect::from_min_size(pos2(warning.left(),warning.bottom()+4.0),vec2(width,row_h));
                    let cancel_rect=confirm_rect.translate(vec2(0.0,row_h+4.0));
                    assert!(view.contains_rect(warning)&&view.contains_rect(confirm_rect)&&view.contains_rect(cancel_rect));
                    ui.painter().galley(warning.min,g,Color32::WHITE);
                    let first=ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard();
                    let ready=keys.ready(ui,identity,true);
                    review.notice_warning(geometry,frame,ready&&view.contains_rect(warning),first);
                    let controller_busy=focus.controller_press_on(confirm_id)||focus.controller_press_on(cancel_id);
                    let hit=focus.item(ui,confirm_id,confirm_rect,view,Place::Page);
                    let pointer=TimelinePointerSample::read(ui,confirm_rect,confirm_rect,hit.response.as_ref());
                    let clicked=hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
                    let result=review.confirm_input(identity,geometry,frame,confirm_rect,ready,first,hit.focused,
                        focus.moved,hit.activated,clicked,controller_busy,false,false,pointer);
                    let _=focus.item(ui,cancel_id,cancel_rect,view,Place::Page);
                    if first{accepted=result;}
                });
                textures.finish(&mut out);
                actual.push(accepted);
            }
            assert_eq!(actual,[false,false,false,false,true],"{lang:?} at {scale}");
        }
    }

    #[test]
    fn w52_manual_discard_review_actual_pointer_click_only_after_separate_contact() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,480.0));
        let rect=Rect::from_min_size(pos2(100.0,130.0),vec2(360.0,60.0));
        let cancel_rect=rect.translate(vec2(0.0,64.0));
        let pos=rect.center();
        let (mut gallery,mut focus,menu,projection)=w52_manual_discard_fixture(77);
        assert!(gallery.open_manual_discard_review(&mut focus,projection.manual_discard_key(menu,77).unwrap(),
            egui::ViewportId::ROOT,ctx.cumulative_frame_nr(),1.0));
        let review=gallery.manual_discard_review.as_mut().unwrap();
        let confirm_id=media_d01_action_id(SteamMediaOverlay::Options,review.confirm_action());
        let cancel_id=media_d01_action_id(SteamMediaOverlay::Options,review.cancel_action());
        let identity=Id::new("real pointer child");
        let geometry=Id::new("real pointer warning");
        let event=|pressed|egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        let frames=[vec![],vec![],vec![egui::Event::PointerMoved(pos),event(true),event(false)],
            vec![],vec![egui::Event::PointerMoved(pos),event(true)],vec![event(false)]];
        let mut actual=Vec::new();
        for (i,events) in frames.into_iter().enumerate(){
            let mut accepted=false;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),time:Some(1.0+i as f64*0.2),
                focused:true,events,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                let frame=ui.ctx().cumulative_frame_nr();
                let first=ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard();
                review.notice_warning(geometry,frame,true,first);
                let hit=focus.item(ui,confirm_id,rect,view,Place::Page);
                let sample=TimelinePointerSample::read(ui,rect,rect,hit.response.as_ref());
                let clicked=hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
                let release=ui.input(|i|i.pointer.primary_released());
                let result=review.confirm_input(identity,geometry,frame,rect,true,first,hit.focused,focus.moved,
                    hit.activated,clicked,false,false,release,sample);
                let _=focus.item(ui,cancel_id,cancel_rect,view,Place::Page);
                if first{accepted=result;}
            });
            textures.finish(&mut out);
            actual.push(accepted);
        }
        assert_eq!(actual,[false,false,false,false,false,true]);
    }

    fn w33_media_catalog_key() -> MediaGameCatalogKey {
        MediaGameCatalogKey {
            scope: MediaD01Scope { owner: 1, login: 2, visit: 3, online: true, game: 4 },
            local_revision: 5, apps_revision: 6, inventory_revision: 7, preferences_revision: 8,
            has_library: true, language: i18n::Lang::English,
        }
    }

    #[test]
    fn w33_media_picker_reuses_authorized_catalog_and_retires_each_key_axis() {
        let key = w33_media_catalog_key();
        let mut cache = None;
        let calls = std::cell::Cell::new(0usize);
        let build = || {
            calls.set(calls.get() + 1);
            vec![(9, "same".into()), (8, "Same".into()), (4, "Z".into()), (5, "A".into())]
        };
        let read = MediaGameCatalog::for_key(&mut cache, key, "Z", build);
        let first = read.generation;
        assert_eq!(read.games.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [4, 5, 8, 9]);
        for _ in 0..128 {
            assert_eq!(MediaGameCatalog::for_key(&mut cache, key, "Z", build).generation, first);
        }
        assert_eq!(calls.get(), 1);
        let mut old = first;
        for changed in [
            MediaGameCatalogKey { scope: MediaD01Scope { owner: 99, ..key.scope }, ..key },
            MediaGameCatalogKey { scope: MediaD01Scope { login: 99, ..key.scope }, ..key },
            MediaGameCatalogKey { scope: MediaD01Scope { visit: 99, ..key.scope }, ..key },
            MediaGameCatalogKey { scope: MediaD01Scope { online: false, ..key.scope }, ..key },
            MediaGameCatalogKey { scope: MediaD01Scope { game: 99, ..key.scope }, ..key },
            MediaGameCatalogKey { local_revision: 99, ..key },
            MediaGameCatalogKey { apps_revision: 99, ..key },
            MediaGameCatalogKey { inventory_revision: 99, ..key },
            MediaGameCatalogKey { preferences_revision: 99, ..key },
            MediaGameCatalogKey { has_library: false, ..key },
            MediaGameCatalogKey { language: i18n::Lang::Spanish, ..key },
            key,
        ] {
            let current = MediaGameCatalog::for_key(&mut cache, changed, "Z", build).generation;
            assert_ne!(old, current);
            old = current;
        }
        assert_ne!(old, MediaGameCatalog::for_key(&mut cache, key, "New title", build).generation);
        assert_eq!(calls.get(), 14);
    }

    #[test]
    fn m30a_media_picker_blank_name_keeps_visible_id_and_search_recovery() {
        use super::*;
        let key = MediaGameCatalogKey { language: i18n::Lang::SimplifiedChinese, ..w33_media_catalog_key() };
        let build = || vec![(0, "not an app".into()), (42, " ".into()), (19, "".into()),
            (80, "Same".into()), (81, "Same".into())];
        for scale in [1.0_f32, 1.5] {
            let mut cache = None;
            let mut gallery = Gallery::default();
            let mut focus = crate::bigpicture::focus::Focus::default();
            gallery.open_steam_overlay(&mut focus, SteamMediaOverlay::SelectGame);
            let row_height = 44.0 * scale;
            let visible = (media_game_picker_body_budget(360.0, scale, row_height, row_height, 2.0*scale)
                / row_height).floor() as usize;
            for needle in ["App #42", "42", "app #19", "app #81 · same"] {
                gallery.game_picker_query = needle.into();
                let c = MediaGameCatalog::for_sources(&mut cache, key, "Test", vec![19,42], needle, build);
                let page = MediaGamePickerPage::new(c.len(false), visible, 99);
                assert_eq!(page.range(c.len(false)), 0..1);
                let row = c.visible_row(0, false, false).unwrap();
                let id = if needle.contains("81") { 81 } else if needle.contains("19") { 19 } else { 42 };
                assert_eq!(row.action, MediaD01Action::PickGame(id));
                assert!(row.label.contains(&format!("App #{id}")));
            }
            let no = MediaGameCatalog::for_sources(&mut cache, key, "Test", vec![19,42], "missing", build);
            assert_eq!(no.len(true), 0);
            assert!(no.visible_row(0, true, false).is_none());
            gallery.clear_game_picker_search(&mut focus);
            assert_eq!(focus.current, Some(media_game_search_id()));
            assert_eq!(gallery.game_picker_page, 0);
            let all = MediaGameCatalog::for_sources(&mut cache, key, "Test", vec![19,42],
                &gallery.game_picker_query, build);
            assert_eq!(all.len(false), 5); // one All row, four admitted positive IDs
            let before = all.generation;
            let changed = MediaGameCatalogKey { local_revision: key.local_revision+1, ..key };
            let newer = MediaGameCatalog::for_sources(&mut cache, changed, "Test", vec![19,42], "renamed",
                || vec![(19, "".into()), (42, "Renamed".into())]);
            assert_ne!(newer.generation, before);
            assert_eq!(newer.visible_row(0, false, false).unwrap().action, MediaD01Action::PickGame(42));
        }
    }

    pub(super) fn inert_gallery_handle() -> std::fs::File {
        // Unnamed local pair, never connected to a filesystem or network address.
        let (fd, _) = std::os::unix::net::UnixStream::pair().unwrap();
        std::fs::File::from(std::os::fd::OwnedFd::from(fd))
    }

    #[test]
    fn m30a_media_sort_label_tracks_committed_shelf_after_delayed_scan() {
        use super::*;
        for mode in [steam_skin_views::MediaViewMode::Grid, steam_skin_views::MediaViewMode::List] {
            let newest = FileStamp(1, 10, 30, 1, 1, (1,1));
            let oldest = FileStamp(1, 20, 30, 1, 1, (1,1));
            let album = Album {
                // Only a synthetic root handle is needed for constructing identity paths.
                dir: Some(Arc::new(inert_gallery_handle())), path: "/synthetic".into(),
                game_shots: vec![], recordings_dir: None, recordings_path: None,
                names: vec!["a.png".into(), "z.png".into()], thumb_stamps: vec![Some(newest),Some(oldest)],
                modified: vec![SystemTime::UNIX_EPOCH + Duration::from_secs(5),SystemTime::UNIX_EPOCH],
                display_times: vec![], sizes: vec![], durations: vec![], sources: vec![EntrySource::Primary;2],
                at: 0, label: "a.png".into(), inspected: Some(newest), selected_id: Some(FileIdentity(1,10)),
            };
            let exact = album.tile_focus_id(0);
            let (hold, rx) = oneshot::channel();
            let mut gallery = Gallery { view_mode: mode, album: Some(album), pending: Some(rx),
                tab: MediaTab::Screenshots, ..Default::default() };
            let paint = |g: &mut Gallery| g.page_paint(true, 42, "Game", steam_album_window(2), 2);
            let read = |p: &MediaPagePaint| p.rows.iter().map(|r| (r.index,r.focus_id())).collect::<Vec<_>>();
            let newest_order = read(&paint(&mut gallery));
            assert_eq!(newest_order[0], (0, exact));
            gallery.cycle_shelf_sort();
            assert!(hold.send(Reply::Scan(Ok(None), None)).is_err());
            let (slow_oldest, rx) = oneshot::channel();
            gallery.pending = Some(rx);
            assert_eq!(gallery.sort, SortOrder::Oldest);
            let reordered = paint(&mut gallery);
            assert_eq!(read(&reordered), [newest_order[1],newest_order[0]]);
            assert!(Arc::ptr_eq(&reordered, &paint(&mut gallery)));
            assert!(gallery.pending.is_some());
            gallery.cycle_shelf_sort();
            assert_eq!(gallery.sort, SortOrder::Name);
            assert_eq!(read(&paint(&mut gallery)), newest_order);
            assert!(slow_oldest.send(Reply::Scan(Ok(None), None)).is_err());
            assert!(gallery.page_paint(false, 42, "Game", steam_album_window(2), 2).rows.is_empty());
            gallery.publish_empty_scan(true, false);
            assert!(gallery.failed && paint(&mut gallery).rows.is_empty());
            assert_eq!(gallery.sort, SortOrder::Name);
        }
    }

    #[test]
    fn w52_media_picker_uses_only_current_owned_sources_search_and_stable_same_names() {
        let owner = 76561197960265729;
        let key = MediaGameCatalogKey { scope: MediaD01Scope { owner, game: 0, ..w33_media_catalog_key().scope },
            ..w33_media_catalog_key() };
        let local = cloud_projection_local_fixture(1);
        let mut own = local.rows[0].clone();
        own.app_id = Some(11042);
        own.thumb = Some(CardThumbKey { path: PathBuf::from("synthetic/own.png"),
            stamp: FileStamp(1, 2, 3, 4, 5, (0, 0)) });
        let mut old = own.clone();
        old.app_id = Some(11043);
        old.cloud = CloudShot::from_entry("other", owner + 1, 11043, &cloud_fixture(1, 11043, owner + 1));
        let mut stamped_cloud = own.clone();
        stamped_cloud.app_id = Some(11041);
        stamped_cloud.cloud = CloudShot::from_entry("current", owner, 11041, &cloud_fixture(2, 11041, owner));
        stamped_cloud.thumb = None;
        let ids = || accepted_media_game_ids(key.scope, true, false, [&own, &old, &stamped_cloud, &own]);
        assert_eq!(ids(), [11041, 11042]);
        assert!(accepted_media_game_ids(key.scope, false, false, [&own]).is_empty());
        assert!(accepted_media_game_ids(key.scope, true, true, [&own]).is_empty());
        assert!(accepted_media_game_ids(MediaD01Scope { owner: owner + 2, ..key.scope },
            true, false, [&stamped_cloud]).is_empty());
        let mut cache = None;
        let build = || vec![(11041, "Same Game".into()), (11042, "Same Game".into())];
        let all = MediaGameCatalog::for_sources(&mut cache, key, "All", ids(), "", build);
        let original = all.generation;
        assert_eq!(all.len(false), 3);
        let first = all.visible_row(1, false, false).unwrap();
        let second = all.visible_row(2, false, false).unwrap();
        assert_ne!(first.label, second.label);
        assert_eq!(first.action, MediaD01Action::PickGame(11041));
        assert_eq!(second.action, MediaD01Action::PickGame(11042));
        let searched = MediaGameCatalog::for_sources(&mut cache, key, "All", ids(), "11042", build);
        assert_ne!(searched.generation, original);
        assert_eq!(searched.len(false), 1);
        assert_eq!(searched.visible_row(0, false, false).unwrap().action, MediaD01Action::PickGame(11042));
        assert_eq!(searched.visible_row(0, false, false).unwrap().label, second.label);
        let none = MediaGameCatalog::for_sources(&mut cache, key, "All", ids(), "missing", build);
        assert_eq!(none.len(false), 0);
        let old_generation = none.generation;
        let refreshed = MediaGameCatalog::for_sources(&mut cache, key, "All", vec![11041], "", ||
            vec![(11041, "Same Game".into())]);
        assert_ne!(refreshed.generation, old_generation);
        assert_eq!(refreshed.len(false), 2);
        assert_eq!(refreshed.action_at(2, false, false), None);

        let mut gallery = Gallery::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(steam_tile_id(3));
        gallery.open_steam_overlay(&mut focus, SteamMediaOverlay::SelectGame);
        gallery.game_picker_query = "same".into();
        gallery.game_picker_keyboard = true;
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.dismiss_active_dialog_or_fullscreen(), "same frame edge cannot escape the picker");
        assert_eq!(gallery.steam_overlay, Some(SteamMediaOverlay::SelectGame));
        assert!(!gallery.game_picker_keyboard);
        gallery.apply_pending_focus(&mut focus);
        assert_eq!(focus.current, Some(media_game_search_id()));
        gallery.d01_cancel_edge = false;
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.game_picker_query.is_empty());
        assert!(gallery.steam_overlay.is_none());
    }

    #[test]
    fn w52_media_shelf_coverage_distinguishes_pending_failure_empty_exhaustion_and_bound() {
        let query = CloudGalleryQuery { owner: 76561197960265729, filter: Default::default(), language: "english".into() };
        let unrelated = CloudGalleryQuery { owner: query.owner + 1, filter: Default::default(), language: "english".into() };
        let mut hub = client::hub::Cache::default();
        let empty = |total| Ok(client::hub::FilePage { total, items: Vec::new() });
        assert_eq!(query.coverage(&hub).1, CloudGalleryCoverage::Pending(1));
        publish_cloud_page(&mut hub, &query, 1, Err("fixture".into()));
        publish_cloud_page(&mut hub, &unrelated, 1, empty(0));
        assert_eq!(query.coverage(&hub).1, CloudGalleryCoverage::Failed(1));
        assert!(query.retry_failed(&mut hub, CloudGalleryCoverage::Failed(1)));
        assert!(!query.retry_failed(&mut hub, CloudGalleryCoverage::Failed(1)));
        assert_eq!(unrelated.coverage(&hub).1, CloudGalleryCoverage::Exhausted { total: 0 });
        publish_cloud_page(&mut hub, &query, 1, empty(0));
        assert_eq!(query.coverage(&hub).1, CloudGalleryCoverage::Exhausted { total: 0 });
        let total = u64::from(client::hub::USER_PAGE) * u64::from(MEDIA_CLOUD_PAGE_LIMIT);
        for page in 1..=MEDIA_CLOUD_PAGE_LIMIT {
            publish_cloud_page(&mut hub, &query, page, empty(total + 1));
            let (prefix, state) = query.coverage(&hub);
            assert_eq!(prefix.len(), page as usize);
            if page < MEDIA_CLOUD_PAGE_LIMIT {
                assert_eq!(state, CloudGalleryCoverage::Pending(page + 1));
            } else {
                assert_eq!(state, CloudGalleryCoverage::Bounded { total: total + 1 });
            }
        }
        publish_cloud_page(&mut hub, &query, 2, empty(total));
        assert_eq!(query.coverage(&hub).0.len(), 1);
        assert_eq!(query.coverage(&hub).1, CloudGalleryCoverage::Failed(2));
        assert!(query.retry_failed(&mut hub, CloudGalleryCoverage::Failed(2)));
        assert_eq!(query.coverage(&hub).1, CloudGalleryCoverage::Pending(2));
        for page in 1..=MEDIA_CLOUD_PAGE_LIMIT { publish_cloud_page(&mut hub, &query, page, empty(total)); }
        assert_eq!(query.coverage(&hub).1, CloudGalleryCoverage::Exhausted { total });
        assert!(cloud_coverage_message(CloudGalleryCoverage::Pending(1)).is_some());
        assert!(cloud_coverage_message(CloudGalleryCoverage::Failed(2)).is_some());
        assert!(cloud_coverage_message(CloudGalleryCoverage::Bounded { total: total + 1 }).is_some());
        assert!(cloud_coverage_message(CloudGalleryCoverage::Exhausted { total: 0 }).is_none());
    }

    #[test]
    fn w52_media_list_page_jump_uses_item_geometry_and_stops_at_edges() {
        let tops = [18.0, 62.0, 143.0, 187.0, 231.0, 312.0, 356.0, 400.0];
        for scale in [1.0, 1.1, 1.5] {
            let rect = |i: usize| tops.get(i).map(|&top|
                Rect::from_min_size(pos2(0.0, top * scale), vec2(300.0, 40.0 * scale)));
            assert_eq!(media_list_viewport_jump(tops.len(), 0, 145.0 * scale, true, rect), Some(2));
            assert_eq!(media_list_viewport_jump(tops.len(), 2, 145.0 * scale, true, rect), Some(5));
            assert_eq!(media_list_viewport_jump(tops.len(), 5, 145.0 * scale, false, rect), Some(3));
            assert_eq!(media_list_viewport_jump(tops.len(), 7, 145.0 * scale, true, rect), None);
            assert_eq!(media_list_viewport_jump(tops.len(), 0, 145.0 * scale, false, rect), None);
        }
        assert_eq!(media_list_viewport_jump(0, 0, 100.0, true, |_| None), None);
        assert_eq!(media_list_viewport_jump(1, 0, 100.0, true, |_| Some(Rect::ZERO)), None);
    }

    #[test]
    fn w52_media_duplicate_title_is_stable_after_reorder_without_path_disclosure() {
        let mut album = Album {
            dir: Some(Arc::new(tempfile::tempfile().unwrap())), path: PathBuf::from("synthetic-private-root"),
            game_shots: Vec::new(), recordings_dir: None, recordings_path: None,
            names: vec!["frame.png".into(), "frame\u{200b}.png".into()],
            thumb_stamps: vec![Some(FileStamp(1, 2, 3, 4, 5, (0,0))), Some(FileStamp(1, 3, 3, 4, 5, (0,0)))],
            modified: Vec::new(), display_times: Vec::new(), sizes: Vec::new(), durations: Vec::new(),
            sources: vec![EntrySource::Primary; 2], at: 0, label: String::new(), inspected: None, selected_id: None,
        };
        let first = media_shelf_titles(&album, 11041);
        assert_ne!(first[0], first[1]);
        assert!(first.iter().all(|s| s.starts_with("App #11041") && !s.contains("synthetic-private-root")));
        album.names.swap(0, 1);
        album.thumb_stamps.swap(0, 1);
        let reversed = media_shelf_titles(&album, 11041);
        assert_eq!(reversed[0], first[1]);
        assert_eq!(reversed[1], first[0]);
    }


    #[test]
    fn w33_media_picker_projects_only_the_requested_slice_without_losing_tail() {
        let mut cache = None;
        let catalog = MediaGameCatalog::for_key(&mut cache, w33_media_catalog_key(), "Game 00004", || {
            (1..=11_371).map(|id| (id, format!("Game {id:05}"))).collect()
        });
        let total = catalog.len(true);
        assert_eq!(total, 11_373);
        let first = MediaGamePickerPage::new(total, 10, 0);
        let last = MediaGamePickerPage::new(total, 10, usize::MAX);
        assert_eq!(first.range(total).len(), 8);
        assert_eq!(catalog.action_at(0, true, false), Some(MediaD01Action::PickGame(0)));
        assert_eq!(catalog.action_at(1, true, false), Some(MediaD01Action::PickGame(4)));
        assert_eq!(catalog.action_at(total - 1, true, false), Some(MediaD01Action::ToggleShared(true)));
        assert!(catalog.action_at(total, true, false).is_none());
        let mut visited = 0;
        for n in 0..=last.index {
            let page = MediaGamePickerPage::new(total, 10, n);
            for index in page.range(total) {
                assert!(catalog.visible_row(index, true, false).is_some());
                visited += 1;
            }
        }
        assert_eq!(visited, total);
    }

    #[test]
    fn w33_media_nested_back_consumes_one_level_and_restores_focus_and_scroll() {
        let mut gallery = Gallery::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(steam_tile_id(5));
        gallery.open_steam_overlay(&mut focus, SteamMediaOverlay::Filter);
        gallery.d01_scroll = 73.5;
        let first = gallery.d01_instance;
        gallery.open_d01_filter_options(&mut focus);
        let child = gallery.d01_instance;
        assert_ne!(first, child);
        gallery.d01_scroll = 18.0;

        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.dismiss_active_dialog_or_fullscreen(), "a second edge in the old batch must be consumed");
        assert_eq!(gallery.steam_overlay, Some(SteamMediaOverlay::Filter));
        assert_ne!(gallery.d01_instance, child);
        assert_eq!(gallery.d01_scroll, 73.5);
        assert!(gallery.d01_reveal_focus);
        gallery.apply_pending_focus(&mut focus);
        assert_eq!(focus.current, Some(media_d01_action_id(SteamMediaOverlay::Filter, MediaD01Action::OpenOptions)));
        gallery.d01_cancel_edge = false; // new rendered frame
        gallery.cancel_steam_overlay(&mut focus);
        assert!(gallery.steam_overlay.is_none());
        assert_eq!(focus.current, Some(steam_tile_id(5)));
    }

    #[test]
    fn w33_media_d01_gallery_origin_rechecks_the_original_stamp_after_reorder() {
        let mut album = Album {
            dir: None, path: PathBuf::new(), game_shots: Vec::new(), recordings_dir: None,
            recordings_path: None, names: vec!["old".into(), "card".into()],
            thumb_stamps: vec![None, Some(FileStamp(1, 2, 3, 4, 5, (0, 0)))], modified: Vec::new(), display_times: vec![MediaTime::Unknown; 2],
            sizes: Vec::new(), durations: Vec::new(), sources: vec![EntrySource::Primary; 2],
            at: 1, label: String::new(), inspected: None, selected_id: None,
        };
        let origin = MediaD01Origin::capture(&album, 1).unwrap();
        album.names.swap(0, 1);
        album.thumb_stamps.swap(0, 1);
        assert_eq!(origin.find(&album), Some(0));
        album.thumb_stamps[0] = Some(FileStamp(1, 9, 3, 4, 5, (0, 0)));
        assert_eq!(origin.find(&album), None);
    }

    fn w44_option_album(root: &super::Path, stamps: [super::FileStamp; 2]) -> super::Album {
        use super::*;
        Album {
            dir: Some(Arc::new(File::open(root).unwrap())), path: root.to_path_buf(),
            game_shots: Vec::new(), recordings_dir: None, recordings_path: None,
            names: vec!["a.mp4".into(), "b.mp4".into()],
            thumb_stamps: stamps.into_iter().map(Some).collect(),
            modified: vec![SystemTime::UNIX_EPOCH; 2], display_times: vec![MediaTime::Unknown; 2], sizes: vec![1, 1],
            durations: vec![Some(3000); 2], sources: vec![EntrySource::Primary; 2],
            at: 0, label: "a.mp4".into(), inspected: Some(stamps[0]),
            selected_id: Some(FileIdentity(stamps[0].0, stamps[0].1)),
        }
    }

    #[test]
    fn w50_media_gallery_rejects_stale_selection_and_deleted_path_even_with_same_inode() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let a = FileStamp(1, 2, 1, 4, 5, (0, 0));
        let edited = FileStamp(1, 2, 9, 6, 7, (0, 0));
        let b = FileStamp(1, 3, 1, 4, 5, (0, 0));
        let mut album = w44_option_album(temp.path(), [a, b]);
        let original = MediaD01Origin::capture(&album, 0).unwrap();
        let original_path = album.entry_path(0).unwrap();
        let anchor = MediaAssetReturn {
            scope: (7, 42, temp.path().to_path_buf()), login: 3, visit: 4,
            path: original_path, stamp: a, index: 0, offset: 137.0, anchor_fraction: None,
        };
        assert_eq!(anchor.resolve(&album), Some(0));
        assert_eq!(anchor.resolve_after_action(&album, true), Some(1));
        assert_eq!(anchor.resolve(&album), original.requested_index(&album));
        assert!(same_reviewed_media_stamp(Some(a), Some(a)));
        assert!(!same_reviewed_media_stamp(Some(a), Some(edited)));
        assert!(!same_reviewed_media_stamp(None, None));
        album.names.swap(0, 1);
        album.thumb_stamps.swap(0, 1);
        assert_eq!(original.requested_index(&album), Some(1));
        assert_eq!(anchor.resolve(&album), Some(1));
        // Same path and inode after the reorder, but a different generation.
        let rewritten = FileStamp(1, 2, 1, 4, 5, (0, 1));
        let previous_focus = album.tile_focus_id(1);
        album.thumb_stamps[1] = Some(rewritten);
        assert_ne!(previous_focus, album.tile_focus_id(1));
        assert!(!same_reviewed_media_stamp(Some(a), Some(rewritten)));
        assert_eq!(original.requested_index(&album), None);
        assert_eq!(anchor.resolve(&album), Some(0));
        let (image, prepared) = album.load_gallery_selection(Some(&original));
        assert!(matches!(image, Some(Err(ShotError::Missing))) && !prepared);
        assert!(album.inspected.is_none() && album.selected_id.is_none());
        album.thumb_stamps[1] = Some(edited);
        assert_eq!(original.requested_index(&album), None);
        assert_eq!(anchor.resolve(&album), Some(0));
        assert_eq!(original.exact_or_distinct(&album, 1).unwrap().requested_index(&album), Some(0));
        // The old clicked row cannot fall through into the distinct neighbor.
        let (image, prepared) = album.load_gallery_selection(Some(&original));
        assert!(matches!(image, Some(Err(ShotError::Missing))) && !prepared);
        assert!(album.inspected.is_none() && album.selected_id.is_none());
        // With only the replacement, neither passive nor return resolution
        // grants a target; even indistinguishable metadata after delete is denied.
        album.names.remove(0);
        album.thumb_stamps.remove(0);
        album.at = 0;
        assert!(anchor.resolve(&album).is_none());
        assert!(original.exact_or_distinct(&album, 0).is_none());
        let (image, prepared) = album.load_gallery_selection(None);
        assert!(matches!(image, Some(Err(ShotError::Missing))) && !prepared);
        assert!(album.inspected.is_none() && album.selected_id.is_none());
        album.thumb_stamps[0] = Some(a);
        assert_eq!(anchor.resolve(&album), Some(0));
        assert!(anchor.resolve_after_action(&album, true).is_none());
    }

    #[test]
    fn w50_media_fullscreen_back_rescans_original_focus_offset_and_consumes_old_input() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let a = FileStamp(1, 2, 1, 4, 5, (0, 0));
        let b = FileStamp(1, 3, 1, 4, 5, (0, 0));
        let mut gallery = Gallery {
            album: Some(w44_option_album(temp.path(), [a, b])),
            scope: Some((7, 42, temp.path().to_path_buf())),
            scope_login_epoch: 3, steam_grid_offset: 137.0, ..Default::default()
        };
        let original = gallery.album.as_ref().unwrap().tile_focus_id(0);
        gallery.steam_shelf_anchor = Some((original, 0.25));
        let mut focus = crate::bigpicture::focus::Focus::default();
        gallery.open_local_steam_fullscreen(&mut focus, original, 3, 4);
        assert!(gallery.fullscreen);
        let anchor = gallery.asset_return.as_ref().unwrap();
        assert!(anchor.current(gallery.scope.as_ref(), 3, 4));
        assert!(!anchor.current(gallery.scope.as_ref(), 9, 4));
        assert!(!anchor.current(gallery.scope.as_ref(), 3, 5));
        assert_eq!(anchor.offset, 137.0);
        assert_eq!(anchor.anchor_fraction, Some(0.25));
        let album = gallery.album.as_mut().unwrap();
        album.at = 1;
        album.inspected = Some(b);
        let (tx, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        gallery.close_fullscreen(&mut focus);
        assert!(!gallery.fullscreen && gallery.asset_return_pending && gallery.refresh);
        assert!(tx.is_closed() && !gallery.selection_ready(true));
        assert_eq!(gallery.asset_return.as_ref().unwrap().resolve(gallery.album.as_ref().unwrap()), Some(0));
        assert_eq!(focus.current, Some(shot_focus_id()));
    }

    #[test]
    fn w50_media_shoulders_retire_old_confirm_before_grid_or_list_tiles() {
        use super::*;
        let mut gallery = Gallery::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 240.0));
        let tile = Id::new("synthetic media tile");
        for scale in [1.0_f32, 1.42, 1.50] {
            for mode in [steam_skin_views::MediaViewMode::Grid, steam_skin_views::MediaViewMode::List] {
                gallery.view_mode = mode;
                gallery.tab = MediaTab::All;
                let mut focus = crate::bigpicture::focus::Focus::default();
                focus.current = Some(tile);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, true);
                    let target = gallery.browse_tab_edge(&mut focus, true, true, false, true);
                    assert_eq!(target, Some(MediaTab::Screenshots));
                    let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(110.0 * scale, 48.0 * scale));
                    let hit = focus.item(ui, tile, rect, screen, Place::Page);
                    assert!(!hit.activated, "old tab confirm cannot activate its tile");
                    focus.end(&[tile], tile);
                });
                textures.finish(&mut output);
            }
        }
        let mut focus = crate::bigpicture::focus::Focus::default();
        assert_eq!(gallery.browse_tab_edge(&mut focus, true, false, false, true), None);
        gallery.fullscreen = true;
        assert_eq!(gallery.browse_tab_edge(&mut focus, true, true, false, true), None);
    }

    #[test]
    fn w44_options_owns_clicked_version_not_preceding_selection_and_back_follows_it() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let a = FileStamp(1, 2, 1, 4, 5, (0, 0));
        let b = FileStamp(1, 3, 1, 4, 5, (0, 0));
        let mut gallery = Gallery { album: Some(w44_option_album(temp.path(), [a, b])), ..Default::default() };
        let mut focus = crate::bigpicture::focus::Focus::default();
        let scope = MediaD01Scope { owner: 1, login: 2, visit: 3, online: true, game: 42 };
        let original = gallery.album.as_ref().unwrap().tile_focus_id(1);
        focus.current = Some(original);
        gallery.open_steam_overlay(&mut focus, SteamMediaOverlay::Options);
        gallery.d01_scope = Some(scope);
        gallery.remember_d01_local_card(Some(1));
        assert!(gallery.d01_prepare);
        assert!(gallery.d01_prepared_card(scope).is_none(), "selected A is not B");
        {
            let album = gallery.album.as_mut().unwrap();
            album.names.swap(0, 1);
            album.thumb_stamps.swap(0, 1);
            assert_eq!(album.tile_focus_id(0), original, "reorder cannot change B's focus ID");
            assert_ne!(album.tile_focus_id(1), original);
            album.inspected = Some(b);
            album.selected_id = Some(FileIdentity(1, 3));
        }
        gallery.d01_prepare = false;
        assert!(gallery.d01_prepared_card(scope).is_some());
        assert!(gallery.d01_prepared_card(MediaD01Scope { login: 9, ..scope }).is_none());
        let (tx, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        gallery.pending_d01_refresh = Some(true);
        assert!(gallery.d01_prepared_card(scope).is_none());
        gallery.cancel_steam_overlay(&mut focus);
        assert_eq!(focus.current, Some(original));
        assert!(gallery.d01_prepared_card(scope).is_none());
        assert!(tx.is_closed(), "Back drops the modal's own preparation");
        assert!(gallery.refresh, "Back keeps the real refresh request");
    }

    #[test]
    fn w44_options_replacement_or_removal_never_decodes_the_neighbour() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("b.mp4");
        let next = temp.path().join("new.mp4");
        std::fs::write(&path, b"synthetic no media payload").unwrap();
        std::fs::write(&next, b"synthetic no media payload").unwrap();
        let b = entry_stamp(std::ffi::OsStr::new("b.mp4"), &std::fs::symlink_metadata(&path).unwrap()).unwrap();
        let mut album = w44_option_album(temp.path(), [FileStamp(1, 1, 1, 1, 1, (0, 0)), b]);
        let witness = MediaD01Origin::capture(&album, 1).unwrap();
        // Same name and byte length, a different inode; the snapshot still says B.
        std::fs::rename(&next, &path).unwrap();
        assert!(matches!(album.load_d01_target(&witness), Err(ShotError::Missing)));
        assert_eq!(album.at, 0);
        let replacement = entry_stamp(std::ffi::OsStr::new("b.mp4"), &std::fs::symlink_metadata(&path).unwrap()).unwrap();
        album.thumb_stamps[1] = Some(replacement);
        assert_ne!(album.tile_focus_id(1), witness.path.as_ref().map(|p| local_media_focus_id(p, b)).unwrap());
        assert!(witness.requested_index(&album).is_none());
        album.names.pop();
        assert!(matches!(album.load_d01_target(&witness), Err(ShotError::Missing)));
        assert_eq!(album.at, 0);
    }

    #[test]
    fn w33_media_filter_options_footer_and_every_body_row_can_be_fully_visible() {
        for (height, s) in [(1080.0, 1.0f32), (1080.0, 1.25), (761.0, 1.42),
                             (1080.0, 1.5), (1080.0, 2.07), (320.0, 1.5)] {
            let row_h = (48.0 * s).max(paint::MIN_HIT_TARGET_PX);
            let header = 40.0 * s;
            let div = (2.0 * s).max(1.0);
            let budget = media_d01_menu_body_budget(height, s, header, row_h, div);
            let rows: Vec<_> = (0..11).map(|index| MediaD01Row {
                label: String::new(), divider_after: index == 4 || index == 10,
                enabled: true, action: MediaD01Action::PickGame(index + 1),
            }).collect();
            let mut heights = vec![row_h; rows.len()];
            if row_h + 8.0 * s <= budget - row_h - 2.0 * div {
                heights[2] += 8.0 * s; // wrapped localized row
            }
            let (spans, body_h) = media_d01_body_offsets(&rows, &heights, div);
            assert!(!spans.last().unwrap().2);
            let card = Rect::from_center_size(pos2(500.0, height / 2.0),
                vec2(400.0, header + (div + body_h + div + row_h).min(budget)));
            let view = media_d01_body_rect(card, header, row_h, div, true);
            let cancel = Rect::from_min_max(pos2(card.left(), card.bottom() - row_h), card.max);
            assert!(card.contains_rect(cancel));
            assert!((cancel.top() - view.bottom() - div).abs() < 0.002);
            let max = (body_h - view.height()).max(0.0);
            let mut offset = 0.0;
            for span in spans {
                offset = media_d01_reveal_offset(offset, span, view.height()).clamp(0.0, max);
                let row = media_d01_list_row_rect(view, span, offset);
                assert!(view.contains_rect(row), "row must be fully registered at {s}x, {height}px");
                assert!(row.bottom() < cancel.top());
            }
        }
    }

    #[test]
    fn w32_media_game_picker_covers_empty_eight_nine_and_last_at_handheld_scales() {
        // Choice 0 is All Games; the rest are actual games (no mock filler).
        for (height, scale) in [(1080.0, 1.0f32), (1080.0, 1.25), (1080.0, 1.5), (761.0, 1.42), (320.0, 1.5)] {
            let header = 40.0 * scale;
            let row = (super::super::super::steam_skin::SpMetrics::FIELD_ROW_HEIGHT * scale)
                .max(paint::MIN_HIT_TARGET_PX);
            let divider = (2.0 * scale).max(1.0);
            let budget = media_game_picker_body_budget(height, scale, header, row, divider);
            let visible_rows = ((budget - divider) / row).floor() as usize;
            for games in [0, 8, 9, 33] {
                let total = games + 1;
                let first = MediaGamePickerPage::new(total, visible_rows, 0);
                let last = MediaGamePickerPage::new(total, visible_rows, usize::MAX);
                assert_eq!(last.index + 1, first.count);
                assert_eq!(first.adjacent(false), None);
                assert_eq!(last.adjacent(true), None);
                if games >= 9 {
                    assert!(first.count > 1, "one viewport must not cap the catalog");
                }
                let mut seen = Vec::new();
                for index in 0..first.count {
                    let page = MediaGamePickerPage::new(total, visible_rows, index);
                    let rows = page.range(total);
                    assert!(rows.len() + 1 + usize::from(page.count > 1) <= visible_rows);
                    seen.extend(rows);
                }
                assert_eq!(seen, (0..total).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn w32_media_game_picker_ids_and_full_projection_reject_stale_release() {
        let mut games = vec![(30, "Same".into()), (20, "same".into()), (40, "Z".into()), (10, "A".into())];
        sort_media_game_candidates(&mut games, 40);
        assert_eq!(games.iter().map(|row| row.0).collect::<Vec<_>>(), [40, 10, 20, 30]);
        let row = |id| MediaD01Row {
            label: "Same".into(),
            divider_after: false,
            enabled: true,
            action: MediaD01Action::PickGame(id),
        };
        let a = MediaD01Action::PickGame(20);
        let b = MediaD01Action::PickGame(30);
        assert_ne!(media_game_picker_row_id(a), media_game_picker_row_id(b));
        let before = media_d01_rows_identity(&[row(20), row(30)]);
        let after = media_d01_rows_identity(&[row(30), row(20)]);
        assert_ne!(before, after);
        assert_ne!(before, media_d01_rows_identity(&[row(20), row(31)]));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut keys = MediaD01KeyFence::default();
        let mut frame = |identity, now, events| {
            w112_media_d01_frame(&mut textures, &ctx, &mut focus, &mut keys, identity, now, false, false, false, events)
        };
        let point = frame(before, 1.0, vec![]).2.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(before, 1.016, vec![egui::Event::PointerMoved(point)]);
        frame(before, 1.032, vec![]);
        assert!(!frame(before, 1.048, vec![pointer(true)]).0);
        assert!(!frame(after, 1.064, vec![]).0);
        assert!(!frame(after, 1.080, vec![pointer(false)]).0, "release cannot pick the replacement");
        frame(after, 1.096, vec![]);
        frame(after, 1.112, vec![]);
        assert!(!frame(after, 1.128, vec![pointer(true)]).0);
        assert!(frame(after, 1.144, vec![pointer(false)]).0, "fresh reviewed click still works");
    }

    #[test]
    fn w112_media_d01_identity_and_keyboard_hold_never_carry_approval() {
        let card = Rect::from_min_size(pos2(100.0, 100.0), vec2(300.0, 300.0));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let content = Id::new("synthetic-media-target");
        let a = media_d01_identity(next_media_d01_instance(), content, card, screen);
        let b = media_d01_identity(next_media_d01_instance(), content, card, screen);
        assert_ne!(a, b);
        assert_ne!(media_d01_identity(7, content, card, screen),
            media_d01_identity(7, content, card.translate(vec2(0.0, 1.0)), screen));
        let mut keys = MediaD01KeyFence::default();
        assert!(!keys.observe(a, 1, false, true, false, false));
        assert!(!keys.observe(a, 2, true, true, false, false), "held key cannot become fresh");
        assert!(!keys.observe(a, 3, true, true, false, true));
        assert!(!keys.observe(a, 4, true, false, true, false), "drain release");
        assert!(!keys.observe(a, 4, true, false, false, false), "drain same-frame re-pass");
        assert!(keys.observe(a, 5, true, true, false, false), "fresh key");
        assert!(!keys.observe(b, 5, false, true, false, false), "new presentation");
        assert!(!keys.observe(b, 6, true, true, false, false));
        assert!(!keys.observe(b, 7, true, false, true, false));
        assert!(keys.observe(b, 8, true, true, false, false));
    }

    // Both actual live hit paths -- sp_button on Delete/Share and
    // Focus::item on the context rows -- exercise the same production gate.
    // The returned booleans are *in-memory outcomes*, never filesystem,
    // clipboard, recording or service operations.
    #[allow(clippy::too_many_arguments)]
    fn w112_media_d01_frame(
        textures: &mut crate::test_textures::FrameTextures,
        ctx: &egui::Context, focus: &mut crate::bigpicture::focus::Focus,
        keys: &mut MediaD01KeyFence, identity: Id, now: f64,
        button_path: bool, press: bool, cancel: bool, events: Vec<egui::Event>,
    ) -> (bool, bool, Rect) {
        use crate::bigpicture::steam_ui::primitives::{sp_button, SpButtonKind};
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let card = Rect::from_center_size(screen.center(), vec2(420.0, 280.0));
        let cancel_id = Id::new(("media-fixture-cancel", button_path));
        let ok_id = Id::new(("media-fixture-positive", button_path));
        let mut result = None;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(now), events, focused: true, ..Default::default()
        }, |ui| {
            focus.current = Some(if cancel { cancel_id } else { ok_id });
            focus.begin(ui, None, press);
            let (shown, chrome, guard) = zoo::paint_d01_entrance_gated(
                ui, screen, card, 1.0, true, identity, true, 1.0);
            let ready = keys.ready(ui, identity, guard.confirmation_allowed());
            let clip = shown.intersect(screen).intersect(ui.clip_rect());
            let cancel_rect = Rect::from_min_size(shown.min + vec2(30.0, 80.0), vec2(360.0, 54.0));
            let ok_rect = cancel_rect.translate(vec2(0.0, 66.0));
            let (cancel_hit, ok_hit) = if button_path {
                let c = sp_button(ui, focus, cancel_id, cancel_rect, clip, None, "Cancel", SpButtonKind::Neutral, None, 1.0);
                let o = sp_button(ui, focus, ok_id, ok_rect, clip, None, "Synthetic", SpButtonKind::Danger, None, 1.0);
                (c, o)
            } else {
                (focus.item(ui, cancel_id, cancel_rect, clip, Place::Page),
                 focus.item(ui, ok_id, ok_rect, clip, Place::Page))
            };
            let cancelled = cancel_hit.activated && !focus.moved || chrome.dismissed_outside;
            let positive = !cancelled && media_d01_affirmative(ui, ready, ok_rect, clip, ok_hit.activated, focus.moved);
            if !ready { focus.take_press(); }
            drop(guard);
            focus.end(&[cancel_id], cancel_id);
            assert!(!focus.take_press(), "blocked input not retained");
            result = Some((positive, cancelled, ok_rect));
        });
        textures.finish(&mut output);
        result.expect("media in-memory D01 painted")
    }

    #[test]
    fn w112_media_both_d01_entries_wait_500ms_and_completed_review_but_cancel_immediately() {
        for button in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let id = Id::new(("media-500ms-fixture", button));
            let mut focus = crate::bigpicture::focus::Focus::default();
            let mut keys = MediaD01KeyFence::default();
            let mut frame = |now, press, cancel| w112_media_d01_frame(&mut textures, &ctx, &mut focus, &mut keys,
                id, now, button, press, cancel, vec![]);
            // Default motion on real launcher: 0,250 and first settled frame
            // must not authorize. Software/Eco is the same reviewed static fallback.
            let first = frame(1.0, true, false);
            assert!(!first.0);
            if !zoo::motion_low_power() {
                let middle = frame(1.25, true, false);
                assert!(!middle.0);
                assert_ne!(first.2, middle.2);
                assert!(frame(1.26, true, true).1, "Cancel during entrance");
                assert!(!frame(1.5, true, false).0, "first settled frame not reviewed");
                assert!(!frame(1.516, false, false).0, "no replay");
                assert!(frame(1.533, true, false).0, "fresh A after genuine completed presentation");
            } else {
                assert!(!frame(1.016, false, false).0);
                assert!(frame(1.032, true, false).0);
            }
        }
    }

    #[test]
    fn w112_media_both_d01_entries_same_point_pointer_release_and_held_key_are_not_replayed() {
        for button in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let mut focus = crate::bigpicture::focus::Focus::default();
            let mut keys = MediaD01KeyFence::default();
            let id = Id::new(("media-same-point", button));
            let mut frame = |id, t, press, events| w112_media_d01_frame(&mut textures, &ctx, &mut focus, &mut keys,
                id, t, button, press, false, events);
            let first = frame(id, 1.0, true, vec![]);
            assert!(!first.0, "reduced motion still needs review");
            let point = first.2.center();
            let event = |pressed| egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE
            };
            // First frame of a replacement presentation at an identical
            // location: hold across its completed review, release at the
            // exact same point, then a genuinely fresh complete click.
            let fresh_id = Id::new(("media-same-point-reopened", button));
            assert!(!frame(fresh_id, 1.016, false, vec![egui::Event::PointerMoved(point), event(true)]).0);
            assert!(!frame(fresh_id, 1.032, false, vec![]).0);
            assert!(!frame(fresh_id, 1.048, false, vec![event(false)]).0);
            assert!(!frame(fresh_id, 1.064, false, vec![]).0);
            assert!(!frame(fresh_id, 1.080, false, vec![event(true)]).0);
            assert!(frame(fresh_id, 1.096, false, vec![event(false)]).0);

            let key = |pressed, repeat| egui::Event::Key {
                key: egui::Key::Enter, physical_key: None, pressed, repeat,
                modifiers: egui::Modifiers::NONE,
            };
            let held_id = Id::new(("media-held-enter-reopened", button));
            assert!(!frame(held_id, 2.0, true, vec![key(true, false)]).0);
            assert!(!frame(held_id, 2.016, true, vec![key(true, true)]).0);
            assert!(!frame(held_id, 2.032, false, vec![key(false, false)]).0);
            assert!(frame(held_id, 2.048, true, vec![key(true, false)]).0);
        }
    }

    #[test]
    fn media_real_card_textures_keep_identity_across_focus_reorder_and_replacement() {
        // Two different games can both publish 0001.png. No real user album or device is touched.
        let tmp = tempfile::tempdir().unwrap();
        for (game, color) in [(10, [255u8, 0, 0, 255]), (20, [0, 0, 255, 255])] {
            let dir = location(tmp.path(), 7, game).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            image::RgbaImage::from_pixel(3, 2, image::Rgba(color)).save(dir.join("0001.png")).unwrap();
        }
        let scan_cards = || scan_filtered_with_recordings(tmp.path(), 7, 0, false, SortOrder::Name,
            MediaTab::Screenshots, None).unwrap().unwrap();
        let mut album = scan_cards();
        let win = page_window(0, album.names.len(), PAGE_SIZE);
        let rows = build_steam_media_items(&album, "Local", 0, win, MediaTab::Screenshots);
        assert_eq!(rows.len(), 2);
        let ctx = egui::Context::default();
        let mut cache = CardThumbCache::default();
        let keys: Vec<_> = rows.iter().map(|r| r.thumb.clone().unwrap()).collect();
        assert_ne!(keys[0], keys[1]);
        assert_eq!(keys[0].path.file_name(), keys[1].path.file_name());
        for (r, key) in rows.iter().zip(&keys) {
            let dir = album.entry_dir(r.index).unwrap().0;
            assert_eq!(cache.get_or_request(key, |tx| {
                let image = decode_card_thumb(dir, key).unwrap();
                assert_eq!(image.pixels[0], if r.app_id == Some(10) { Color32::RED } else { Color32::BLUE });
                tx.send(Ok(image)).unwrap();
            }), CardThumb::Pending);
        }
        cache.poll(&ctx);
        let texture = |cache: &mut CardThumbCache, key: &CardThumbKey| {
            cache.get_or_request(key, |_| panic!("reloaded a hot card")).texture().unwrap()
        };
        let first = texture(&mut cache, &keys[0]);
        let second = texture(&mut cache, &keys[1]);
        assert_ne!(first.0, second.0);
        album.at = 1;
        let refocused = build_steam_media_items(&album, "Local", 0,
            page_window(album.at, album.names.len(), PAGE_SIZE), MediaTab::Screenshots);
        for row in refocused.iter().rev() {
            assert_eq!(texture(&mut cache, row.thumb.as_ref().unwrap()), [first, second][row.index]);
        }

        // Same name, changed inode: a corrupt replacement cannot receive the old or neighbouring texture.
        let bad = keys[0].path.with_extension("tmp");
        std::fs::write(&bad, b"not an image").unwrap();
        std::fs::rename(&bad, &keys[0].path).unwrap();
        assert!(matches!(decode_card_thumb(album.entry_dir(rows[0].index).unwrap().0, &keys[0]),
            Err(CardThumbError::Unreadable)));
        let fresh = scan_cards();
        let refreshed = build_steam_media_items(&fresh, "Local", 0, win, MediaTab::Screenshots);
        let row = refreshed.iter().find(|r| r.thumb.as_ref().unwrap().path == keys[0].path).unwrap();
        let new = row.thumb.as_ref().unwrap();
        assert_ne!(new.stamp, keys[0].stamp);
        assert_eq!(cache.get_or_request(new, |tx| {
            tx.send(decode_card_thumb(fresh.entry_dir(row.index).unwrap().0, new)).unwrap();
        }), CardThumb::Pending);
        cache.poll(&ctx);
        assert_eq!(cache.get_or_request(new, |_| panic!("retried a corrupt card")),
            CardThumb::Failed(CardThumbError::Corrupt));
        assert_eq!(texture(&mut cache, &keys[1]), second);
    }

    #[test]
    fn re5_media_eight_distinct_cards_upload_with_bounded_jobs_and_sidecar_fallback() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let dir = location(tmp.path(), 7, 10).unwrap();
        let thumbs = dir.join("thumbnails");
        std::fs::create_dir_all(&thumbs).unwrap();
        let full = |i: usize| dir.join(format!("{i:02}.png"));
        let mini = |i: usize| thumbs.join(format!("{i:02}.png"));
        for i in 0..PAGE_SIZE {
            let path = full(i);
            image::RgbaImage::from_pixel(6, 4, image::Rgba([25, 40 + 18 * i as u8, 50, 255]))
                .save(&path).unwrap();
        }
        // A real sidecar is consumed for the first card. A corrupt sidecar, symlink,
        // stale sidecar, and missing sidecars all use their own full image instead.
        std::fs::write(mini(0), steam_skin_views::RE5_TEST_CMYK_JPEG).unwrap();
        std::fs::write(mini(1), b"corrupt sidecar").unwrap();
        symlink(full(0), mini(2)).unwrap();
        std::fs::copy(full(0), mini(3)).unwrap();
        use std::fs::FileTimes;
        File::options().write(true).open(mini(3)).unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
        let album = scan_filtered_with_recordings(
            tmp.path(), 7, 10, false, SortOrder::Name, MediaTab::Screenshots, None,
        ).unwrap().unwrap();
        let rows = build_steam_media_items(
            &album, "Fixture", 10, page_window(0, PAGE_SIZE, PAGE_SIZE), MediaTab::Screenshots,
        );
        assert_eq!(rows.len(), PAGE_SIZE);
        let ctx = egui::Context::default();
        let mut cache = CardThumbCache::default();
        for _ in 0..PAGE_SIZE.div_ceil(CARD_THUMB_WORKERS) {
            let mut jobs = Vec::new();
            for row in &rows {
                let key = row.thumb.as_ref().unwrap();
                cache.get_or_request(key, |tx| jobs.push((row.index, key, tx)));
            }
            assert_eq!(jobs.len(), CARD_THUMB_WORKERS);
            // Complete each pair out of order to exercise key-based upload.
            for (index, key, tx) in jobs.into_iter().rev() {
                let image = decode_card_thumb(album.entry_dir(index).unwrap().0, key).unwrap();
                let px = image.pixels[0];
                if index == 0 {
                    assert_eq!(image.size, [4, 3]);
                    assert!(px.r() > 240 && px.g() < 16 && px.b() < 16, "{px:?}");
                } else {
                    assert_eq!(image.size, [6, 4]);
                    assert_eq!(px, Color32::from_rgb(25, 40 + 18 * index as u8, 50));
                }
                tx.send(Ok(image)).unwrap();
            }
            cache.poll(&ctx);
        }
        let ids: std::collections::HashSet<_> = rows.iter().map(|row| {
            cache.get_or_request(row.thumb.as_ref().unwrap(), |_| panic!("visible card was dropped"))
                .texture().unwrap().0
        }).collect();
        assert_eq!(ids.len(), PAGE_SIZE);
    }

    #[test]
    fn w52_replaced_clip_never_inherits_cached_pixels_or_a_late_witness() {
        let key = |ino, ns| CardThumbKey {
            path: PathBuf::from("/fixture/clip.mp4"),
            stamp: FileStamp(7, ino, 64, 12, 34, (15, ns)),
        };
        let original = key(11, 111);
        let same_inode_edit = key(11, 112);
        let replacement = key(12, 112);
        let mut versions = ClipVersions::default();
        let now = Instant::now();
        let wanted = [original.clone(), same_inode_edit.clone(), replacement.clone()];
        assert!(versions.accept(vec![(original.clone(), Some(now))], &wanted).is_empty());
        assert_eq!(versions.status(&original, now), ClipVersion::Current);
        assert_eq!(versions.status(&same_inode_edit, now), ClipVersion::Pending);
        assert_eq!(versions.status(&replacement, now), ClipVersion::Pending);
        assert_eq!(versions.status(&original, now + CLIP_VERSION_TTL), ClipVersion::Pending);
        assert_eq!(versions.accept(vec![(original.clone(), None)], &wanted), vec![original.clone()]);
        assert!(versions.accept(vec![(original.clone(), Some(now)), (replacement.clone(), Some(now))],
            &wanted).is_empty());
        assert_eq!(versions.status(&original, now), ClipVersion::Revoked);
        assert_eq!(versions.status(&replacement, now), ClipVersion::Current);
    }

    #[test]
    fn w52_clip_replacement_restoring_length_and_mtime_revokes_selection_and_delete_ticket() {
        let root = tempfile::tempdir().unwrap();
        let name = std::ffi::OsStr::new("aurora_clip_42_100.mp4");
        let path = root.path().join(name);
        let next = root.path().join("other.mp4");
        // Only synthetic bytes. This test exercises metadata, not a decoder or real media.
        std::fs::write(&path, b"old fixture").unwrap();
        let old_file = File::open(&path).unwrap();
        let old_meta = old_file.metadata().unwrap();
        let old_stamp = entry_stamp(name, &old_meta).unwrap();
        let id = identity(&old_meta).unwrap();
        let dir = File::open(root.path()).unwrap();
        let key = CardThumbKey { path: path.clone(), stamp: old_stamp };
        assert!(current_clip_key(root.path(), &dir, &key));
        let entry = ConfirmEntry {
            source: EntrySource::Recordings, media: MediaKind::Clip, app: 42,
            root: root.path().to_path_buf(),
        };
        let confirm = |stamp| ConfirmState::open(ConfirmKind::Delete, 7, 42, false, entry.clone(),
            name.to_owned(), "fixture".into(), None, Some(id), stamp, shot_focus_id());
        assert!(confirm(None).is_none());
        let ticket = confirm(Some(old_stamp)).unwrap();
        assert!(ticket.matches_target(7, 42, false, Some(&entry), Some(name), Some(id), Some(old_stamp)));

        std::fs::write(&next, b"new fixture").unwrap();
        let times = std::fs::FileTimes::new().set_modified(old_meta.modified().unwrap());
        File::open(&next).unwrap().set_times(times).unwrap();
        std::fs::rename(next, &path).unwrap();
        let new_meta = std::fs::symlink_metadata(&path).unwrap();
        let new_stamp = entry_stamp(name, &new_meta).unwrap();
        assert_eq!(new_meta.len(), old_meta.len());
        assert_eq!(new_meta.modified().unwrap(), old_meta.modified().unwrap());
        assert_ne!(identity(&new_meta), Some(id)); // the original inode is still held
        assert!(!current_clip_key(root.path(), &dir, &key));
        assert!(resolve_validated_clip_path(root.path(), name, &old_meta).is_none());
        // Even a fabricated same inode is insufficient when only ctime changes.
        let same_inode_edit = FileStamp(old_stamp.0, old_stamp.1, old_stamp.2, old_stamp.3, old_stamp.4,
            (old_stamp.5.0.saturating_add(1), old_stamp.5.1));
        assert!(!ticket.matches_target(7, 42, false, Some(&entry), Some(name), Some(id), Some(same_inode_edit)));
        assert!(!ticket.matches_target(7, 42, false, Some(&entry), Some(name), identity(&new_meta), Some(new_stamp)));
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), b"new fixture");
    }

    #[test]
    fn w52_gallery_same_inode_rewrite_retires_late_frames_and_retries_failures_on_scan() {
        let ctx = egui::Context::default();
        let mut cache = CardThumbCache::default();
        let key = |ns| CardThumbKey {
            path: PathBuf::from("/fixtures/clip.mp4"),
            stamp: FileStamp(1, 2, 1024, 10, 11, (12, ns)),
        };
        let (old, new, edited) = (key(1), key(2), key(3));
        let frame = |color| Ok(egui::ColorImage::filled([1, 1], color));
        let mut late = None;
        assert_eq!(cache.get_or_request(&old, |tx| late = Some(tx)), CardThumb::Pending);
        assert_eq!(cache.get_or_request(&new, |tx| tx.send(frame(Color32::BLUE)).unwrap()), CardThumb::Pending);
        assert_eq!(cache.pending.len(), CARD_THUMB_WORKERS);
        cache.poll(&ctx);
        let fresh = cache.get_or_request(&new, |_| panic!("unexpected second decode"));
        assert!(fresh.texture().is_some());
        late.unwrap().send(frame(Color32::RED)).unwrap();
        cache.poll(&ctx);
        assert_eq!(cache.ready.len(), 1);
        assert_eq!(cache.get_or_request(&new, |_| panic!()), fresh);

        // A result failing just after a rescan cannot poison that scan.
        let mut failed = None;
        assert_eq!(cache.get_or_request(&edited, |tx| failed = Some(tx)), CardThumb::Pending);
        assert!(cache.ready.is_empty());
        cache.after_scan();
        failed.unwrap().send(Err(CardThumbError::Unreadable)).unwrap();
        cache.poll(&ctx);
        assert!(cache.ready.is_empty());
        assert_eq!(cache.get_or_request(&edited, |tx| tx.send(Err(CardThumbError::Corrupt)).unwrap()),
            CardThumb::Pending);
        cache.poll(&ctx);
        assert_eq!(cache.get_or_request(&edited, |_| panic!("busy retry")), CardThumb::Failed(CardThumbError::Corrupt));
        cache.after_scan();
        assert_eq!(cache.get_or_request(&edited, |tx| tx.send(frame(Color32::BLUE)).unwrap()), CardThumb::Pending);
        cache.poll(&ctx);
        cache.after_scan();
        assert!(cache.get_or_request(&edited, |_| panic!()).texture().is_some());
    }

    #[test]
    fn w52_card_window_retires_late_success_and_failure_without_gpu_upload() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut cache = CardThumbCache::default();
        let key = |ns| CardThumbKey {
            path: PathBuf::from("/fixture/same.png"),
            stamp: FileStamp(1, 2, 8, 10, 11, (12, ns)),
        };
        let old = key(1);
        let new = key(2);
        cache.begin_window(7, &[&old]);
        let mut late = None;
        cache.get_or_request(&old, |tx| late = Some(tx));
        cache.begin_window(7, &[]);
        cache.after_scan();
        cache.begin_window(7, &[&new]);
        cache.get_or_request(&new, |tx|
            tx.send(Ok(egui::ColorImage::filled([2, 2], Color32::BLUE))).unwrap());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!cache.poll_checked(ui.ctx(), |key| key == &new));
        });
        let id = textures.with_frame(&mut out, |frame, output| {
            let id = cache.get_or_request(&new, |_| panic!("decoded again")).texture().unwrap().0;
            assert!(output.textures_delta.set.iter().any(|(updated, _)| *updated == id));
            let image = frame.image(id).expect("authoritative thumbnail was uploaded");
            assert_eq!(image.pixels[0], Color32::BLUE);
            id
        });

        late.unwrap().send(Ok(egui::ColorImage::filled([2, 2], Color32::RED))).unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!cache.poll_checked(ui.ctx(), |_| panic!("offscreen result admitted")));
        });
        textures.with_frame(&mut out, |frame, output| {
            assert_eq!(cache.ready.len(), 1);
            assert_eq!(cache.get_or_request(&new, |_| panic!()).texture().unwrap().0, id);
            assert!(output.textures_delta.set.iter().all(|(updated, _)| *updated == egui::TextureId::default())
                && !output.textures_delta.free.contains(&id));
            let image = frame.image(id).expect("authoritative thumbnail remains resident");
            assert_eq!(image.pixels[0], Color32::BLUE);
        });

        let mut failure = None;
        cache.get_or_request(&old, |tx| failure = Some(tx));
        cache.begin_window(8, &[&old]);
        failure.unwrap().send(Err(CardThumbError::Corrupt)).unwrap();
        assert!(!cache.poll_checked(&ctx, |_| panic!("old visit failure admitted")));
        assert!(cache.ready.is_empty());
    }

    #[test]
    fn media_card_work_and_retained_textures_are_bounded() {
        let ctx = egui::Context::default();
        let mut cache = CardThumbCache::default();
        let key = |i| CardThumbKey { path: PathBuf::from(format!("/fixtures/{i}.png")),
            stamp: FileStamp(1, i, 1, 0, 0, (0, 0)) };
        let mut jobs = Vec::new();
        for i in 0..30 {
            assert_eq!(cache.get_or_request(&key(i), |tx| jobs.push(tx)), CardThumb::Pending);
        }
        assert_eq!(jobs.len(), CARD_THUMB_WORKERS);
        for tx in jobs { tx.send(Err(CardThumbError::Unreadable)).unwrap(); }
        cache.poll(&ctx);
        for i in 2..30 {
            cache.get_or_request(&key(i), |tx| {
                tx.send(Ok(egui::ColorImage::filled([1, 1], Color32::RED))).unwrap();
            });
            cache.poll(&ctx);
        }
        assert_eq!(cache.ready.len(), CARD_THUMB_CAPACITY);
        assert!(!cache.ready.iter().any(|(k, _)| *k == key(1)));
        assert!(cache.get_or_request(&key(29), |_| panic!()).texture().is_some());
    }

    #[test]
    fn w36a_media_grid_cache_survives_preview_but_not_page_tab_or_scope_changes() {
        let mut g = Gallery::default();
        let win = page_window(0, 10, PAGE_SIZE);
        let a = g.page_paint(true, 7, "A", win, 10);
        g.fullscreen = true;
        let b = g.page_paint(true, 7, "A", win, 10);
        assert!(Arc::ptr_eq(&a, &b));
        g.fullscreen = false;
        let next = g.page_paint(true, 7, "A", page_window(9,10,PAGE_SIZE), 10);
        assert!(!Arc::ptr_eq(&next, &b));
        g.tab = MediaTab::Clips;
        let clips = g.page_paint(true, 7, "A", win, 10);
        assert!(!Arc::ptr_eq(&next, &clips));
        g.filter_dropdown_open = true;
        let open = g.page_paint(true, 7, "A", win, 10);
        assert!(open.filter.dropdown_open && !Arc::ptr_eq(&clips, &open));
        let other = g.page_paint(false, 8, "B", page_window(0,0,PAGE_SIZE), 0);
        assert!(other.rows.is_empty());
        assert_eq!(other.filter.selected_game.as_deref(), Some("B"));
    }


    use super::*;
    use std::time::Duration;

    fn cloud_fixture(id: u64, app_id: AppId, owner: u64) -> client::hub::FileEntry {
        client::hub::FileEntry {
            id, app_id, creator: owner, title: "shot.png".into(), created: 12345, size: 321,
            preview: Some("https://images.steamusercontent.com/ugc/1/shot.png".into()),
            image: Some("https://steamuserimages-a.akamaihd.net/ugc/1/full.png".into()),
            ..Default::default()
        }
    }

    #[test]
    fn cloud_media_merge_owner_game_and_ambiguous_identity_are_fail_closed() {
        let mut album = Album {
            dir: None, path: PathBuf::from("/synthetic/screenshots"), game_shots: Vec::new(),
            recordings_dir: None, recordings_path: None, names: vec!["shot.png".into()],
            thumb_stamps: vec![None], modified: vec![SystemTime::UNIX_EPOCH + Duration::from_secs(12345)],
            display_times: vec![MediaTime::Modified(12345)], sizes: vec![321], durations: vec![None], sources: vec![EntrySource::Primary], at: 0,
            label: "Fixture".into(), inspected: None, selected_id: None,
        };
        let owner = 76561197960265729;
        let exact = cloud_fixture(1, 42, owner);
        let mut distinct = cloud_fixture(2, 42, owner);
        distinct.size += 1;
        let wrong_owner = cloud_fixture(3, 42, owner + 1);
        let wrong_game = cloud_fixture(4, 43, owner);
        let (cloud, matched) = merged_cloud_shots("owner/key", owner, 42, Some(&album),
            &[exact.clone(), exact.clone(), distinct.clone(), wrong_owner, wrong_game],
            SortOrder::Newest);
        assert_eq!(cloud.iter().map(|s| s.file_id).collect::<Vec<_>>(), vec![2]);
        assert!(matched.contains(&0));
        // A shared timestamp or name alone cannot erase another upload.
        album.sizes[0] = 322;
        let (cloud, matched) = merged_cloud_shots("owner/key", owner, 42, Some(&album),
            &[exact.clone(), distinct.clone()], SortOrder::Newest);
        assert_eq!(cloud[0].file_id, 1);
        assert!(matched.contains(&0));
        album.sizes[0] = 321;
        let mut duplicate_metadata = exact.clone(); duplicate_metadata.id = 8;
        let (cloud, matched) = merged_cloud_shots("owner/key", owner, 42, Some(&album),
            &[exact, duplicate_metadata], SortOrder::Newest);
        assert_eq!(cloud.len(), 2);
        assert!(matched.is_empty());
        assert!(merged_cloud_shots("owner/key", owner, 42, None, &[distinct.clone()], SortOrder::Newest).0.len() == 1);
        let mut conflicting = distinct.clone(); conflicting.title = "other.png".into();
        assert!(merged_cloud_shots("owner/key", owner, 42, None, &[distinct, conflicting], SortOrder::Newest).0.is_empty());
    }

    fn publish_cloud_page(hub: &mut client::hub::Cache, query: &CloudGalleryQuery, number: u32,
        result: Result<client::hub::FilePage, String>)
    {
        hub.apply(&client::hub::Response::Files { key: query.key(number), result });
    }

    fn cloud_projection_local_fixture(count: usize) -> Arc<MediaPagePaint> {
        let rows = (0..count).map(|index| SteamMediaRow {
            app_id: Some(42), cloud: None, thumb: None, recording_duration: None, index,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(12000 + (index % 9) as u64),
            view: MediaItemView {
                title: if index % 2 == 0 { "card.PNG".into() } else { "écran.png".into() },
                game_name: "Fixture".into(), timestamp: String::new(), clip_duration: None, local_only: true,
            },
        }).collect();
        Arc::new(MediaPagePaint {
            id: 42, name: "Fixture".into(), window: steam_album_window(count),
            tab: MediaTab::All, lang: i18n::language(), valid_album: count != 0, shared: false,
            rows, filter: MediaFilterState {
                selected_game: Some("Fixture".into()), dropdown_open: false, total_matching: count,
            },
        })
    }

    fn cloud_projection_test_key(query: &CloudGalleryQuery, sort: SortOrder) -> CloudProjectionKey {
        CloudProjectionKey {
            scope: MediaD01Scope { owner: query.owner, login: 1, visit: 2, online: true,
                game: query.filter.app_id },
            query: query.key(1), tab: MediaTab::All, sort,
        }
    }

    #[test]
    fn w52_cloud_projection_sorts_thousand_mixed_rows_once_per_snapshot() {
        let owner = 76561197960265729;
        let query = CloudGalleryQuery { owner, filter: client::hub::UserFilter { app_id: 42,
            ..Default::default() }, language: "english".into() };
        let mut hub = client::hub::Cache::default();
        let per_page = u64::from(client::hub::USER_PAGE);
        let total = per_page * u64::from(MEDIA_CLOUD_PAGE_LIMIT);
        let local = cloud_projection_local_fixture(1000 - total as usize);
        for number in 1..=MEDIA_CLOUD_PAGE_LIMIT {
            let from = (u64::from(number) - 1) * per_page;
            let items = (from..from + per_page).map(|i| {
                let mut item = cloud_fixture(i + 1, 42, owner);
                item.title = ["card.PNG", "card.png", "écran.png"][(i % 3) as usize].into();
                item.created = 12000 + i % 9;
                item
            }).collect();
            publish_cloud_page(&mut hub, &query, number,
                Ok(client::hub::FilePage { total, items }));
        }
        let (pages, next) = query.available_pages(&hub);
        assert!(next.is_none());
        assert_eq!(pages.len(), MEDIA_CLOUD_PAGE_LIMIT as usize);
        let mut cached = CloudGalleryProjection::default();
        for (index, sort) in [SortOrder::Newest, SortOrder::Oldest, SortOrder::Name].into_iter().enumerate() {
            let (shots, _) = merged_cloud_shots(&query.key(1), owner, 42, None,
                pages.iter().flat_map(|p| p.items.iter()), sort);
            let baseline: Vec<_> = shots.into_iter().map(|shot| SteamMediaRow {
                modified: SystemTime::UNIX_EPOCH + Duration::from_secs(shot.created),
                view: MediaItemView { title: shot.title.clone(), game_name: "Fixture".into(),
                    timestamp: String::new(), clip_duration: None, local_only: false },
                app_id: Some(42), cloud: Some(shot), thumb: None, recording_duration: None, index: 0,
            }).collect();
            let expected: Vec<_> = ordered_steam_rows(&local.rows, &baseline, None, sort)
                .into_iter().map(SteamMediaRow::focus_id).collect();
            let first = cached.project(cloud_projection_test_key(&query, sort), &pages, &local,
                None, |_| Some("Fixture")).unwrap();
            assert_eq!(expected.len(), 1000);
            assert_eq!(cached.sort_passes, index + 1);
            for _ in 0..32 {
                let hit = cached.project(cloud_projection_test_key(&query, sort), &pages, &local,
                    None, |_| Some("Fixture")).unwrap();
                assert!(Arc::ptr_eq(&first, &hit));
                assert!(hit.rows(&local.rows).map(SteamMediaRow::focus_id).eq(expected.iter().copied()));
                assert_eq!(cached.sort_passes, index + 1);
            }
        }
    }

    #[test]
    fn w52_cloud_projection_requires_exact_live_content_and_clears_after_revocation() {
        let owner = 76561197960265729;
        let query = CloudGalleryQuery { owner, filter: client::hub::UserFilter { app_id: 42,
            ..Default::default() }, language: "english".into() };
        let mut hub = client::hub::Cache::default();
        let first = cloud_fixture(4, 42, owner);
        let frozen = CloudShot::from_entry(&query.key(1), owner, 42, &first).unwrap();
        let original = client::hub::FilePage { total: 2, items: vec![first, cloud_fixture(8, 42, owner)] };
        publish_cloud_page(&mut hub, &query, 1, Ok(original.clone()));
        let local = cloud_projection_local_fixture(2);
        let mut cached = CloudGalleryProjection::default();
        let project = |cached: &mut CloudGalleryProjection, hub: &client::hub::Cache,
            key, page: &Arc<MediaPagePaint>, name: &'static str| {
            let (pages, _) = query.available_pages(hub);
            cached.project(key, &pages, page, None, |_| Some(name))
        };
        let key = || cloud_projection_test_key(&query, SortOrder::Name);
        let before = project(&mut cached, &hub, key(), &local, "Before").unwrap();
        // Same content from a new cache value is a hit; no pointer is used to
        // accept a cloud payload, and a same-length in-place change must miss.
        publish_cloud_page(&mut hub, &query, 1, Ok(original));
        assert!(Arc::ptr_eq(&before, &project(&mut cached, &hub, key(), &local, "Before").unwrap()));
        let edits: [fn(&mut client::hub::FileEntry); 7] = [
            |i| i.image = Some("https://steamuserimages-a.akamaihd.net/ugc/1/next.png".into()),
            |i| i.title = "new!.png".into(),
            |i| i.created += 1,
            |i| i.size += 1,
            |i| i.updated += 1,
            |i| i.spoiler = true,
            |i| i.mature = true,
        ];
        let mut last = before;
        for (index, edit) in edits.into_iter().enumerate() {
            edit(&mut hub.files.get_mut(&query.key(1)).unwrap().as_mut().unwrap().items[0]);
            let next = project(&mut cached, &hub, key(), &local, "Before").unwrap();
            assert!(!Arc::ptr_eq(&last, &next));
            assert_eq!(cached.sort_passes, index + 2);
            assert_eq!(next.cloud.len(), 2);
            assert!(!query.current_shot(&hub, &frozen), "a sorted row is not viewer authority");
            last = next;
        }
        let renamed = project(&mut cached, &hub, key(), &local, "After").unwrap();
        assert!(!Arc::ptr_eq(&last, &renamed));
        assert!(renamed.cloud.iter().all(|row| row.view.game_name == "After"));
        let mut reopened = key();
        reopened.scope.login += 1;
        reopened.scope.visit += 1;
        assert!(!Arc::ptr_eq(&renamed, &project(&mut cached, &hub, reopened, &local, "After").unwrap()));
        // A retained second page cannot resurrect invalidated first-page rows.
        publish_cloud_page(&mut hub, &query, 2, Ok(client::hub::FilePage {
            total: 60, items: vec![cloud_fixture(34, 42, owner)] }));
        publish_cloud_page(&mut hub, &query, 1, Err("revoked".into()));
        assert!(project(&mut cached, &hub, key(), &local, "After").is_none());
        assert!(cached.snapshot.is_none());
        let mut offline = key();
        offline.scope.online = false;
        assert!(project(&mut cached, &hub, offline, &local, "After").is_none());
        assert!(cached.snapshot.is_none());
    }

    #[test]
    fn w52_cloud_projection_rejoins_local_publication_without_retargeting_focus() {
        let owner = 76561197960265729;
        let query = CloudGalleryQuery { owner, filter: client::hub::UserFilter { app_id: 42,
            ..Default::default() }, language: "english".into() };
        let source = client::hub::FilePage { total: 2, items: vec![cloud_fixture(1, 42, owner),
            cloud_fixture(2, 42, owner + 1)] };
        let mut album = Album {
            dir: None, path: PathBuf::from("/synthetic/screenshots"), game_shots: Vec::new(),
            recordings_dir: None, recordings_path: None, names: vec!["shot.png".into()],
            thumb_stamps: vec![None], modified: vec![SystemTime::UNIX_EPOCH + Duration::from_secs(12345)],
            display_times: vec![MediaTime::Modified(12345)], sizes: vec![320], durations: vec![None], sources: vec![EntrySource::Primary], at: 0,
            label: "Fixture".into(), inspected: None, selected_id: None,
        };
        let mut cached = CloudGalleryProjection::default();
        let local = cloud_projection_local_fixture(1);
        let key = || cloud_projection_test_key(&query, SortOrder::Name);
        let shelf = cached.project(key(), &[&source], &local, Some(&album), |_| None).unwrap();
        let vanished = shelf.cloud[0].focus_id();
        assert_eq!(shelf.rows(&local.rows).count(), 2);
        assert_eq!(shelf.cloud[0].cloud.as_ref().unwrap().file_id, 1);
        // Same path, name, and length of local inventory, different published
        // snapshot. The exact same-title local counterpart now wins pairing.
        album.sizes[0] = 321;
        let new_local = cloud_projection_local_fixture(1);
        assert!(cached.project(key(), &[&source], &new_local, Some(&album), |_| None).is_none());
        let rows: Vec<_> = new_local.rows.iter().collect();
        let plan = MediaShelfReturn { tile: Some(vanished), fraction: Some(0.3), visit: Some(2) };
        assert_eq!(plan.resolve(&rows, false), (steam_shelf_neutral_focus(false), None, None));
        assert_eq!(rows[0].focus_id(), local.rows[0].focus_id());
        assert_eq!(cached.sort_passes, 1);
        cached.clear();
        assert!(cached.snapshot.is_none());
    }

    #[test]
    fn w115_media_cross_page_merge_is_contiguous_and_keeps_the_viewer_owner_bound() {
        let owner = 76561197960265729;
        let filter = client::hub::UserFilter { app_id: 42, ..Default::default() };
        let query = CloudGalleryQuery { owner, filter, language: "english".into() };
        let mut hub = client::hub::Cache::default();
        let available = |hub: &client::hub::Cache| query.available(hub).1.map(|(page, _)| page);
        let page = |items| Ok(client::hub::FilePage { total: 90, items });
        let later = cloud_fixture(61, 42, owner);
        publish_cloud_page(&mut hub, &query, 3, page(vec![later.clone()]));
        publish_cloud_page(&mut hub, &query, 4, page(vec![cloud_fixture(92, 42, owner)]));
        assert_eq!(available(&hub), Some(1));
        assert!(query.available(&hub).0.is_empty());

        let first: Vec<_> = (1..=30).map(|id| cloud_fixture(id, 42, owner)).collect();
        let frozen = CloudShot::from_entry(&query.key(1), owner, 42, &first[6]).unwrap();
        let mut conflict = first[6].clone();
        conflict.title = "different.png".to_owned();
        let second = cloud_fixture(34, 42, owner);
        publish_cloud_page(&mut hub, &query, 1, page(first.clone()));
        assert_eq!(available(&hub), Some(2));
        assert_eq!(query.available(&hub).0.len(), 30);
        assert!(query.current_shot(&hub, &frozen));
        publish_cloud_page(&mut hub, &query, 2, page(vec![
            first[29].clone(), second, conflict, first[6].clone(),
            cloud_fixture(35, 43, owner), cloud_fixture(36, 42, owner + 1),
        ]));

        let key = query.key(1);
        let (entries, next) = query.available(&hub);
        assert!(next.is_none());
        let rows = merged_cloud_shots(&key, owner, 42, None, entries, SortOrder::Newest).0;
        let mut ids: Vec<_> = rows.iter().map(|shot| shot.file_id).collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=30).filter(|&id| id != 7).chain([34, 61]).collect::<Vec<_>>());
        assert!(!query.current_shot(&hub, &frozen));
        let page_three = rows.iter().find(|shot| shot.file_id == 61).unwrap();
        assert!(query.current_shot(&hub, page_three));
        assert_eq!(page_three.focus_id(),
            CloudShot::from_entry(&key, owner, 42, &later).unwrap().focus_id());

        for other in [
            CloudGalleryQuery { owner: owner + 1, filter, language: "english".into() },
            CloudGalleryQuery { owner, filter, language: "schinese".into() },
            CloudGalleryQuery { owner, filter: client::hub::UserFilter { app_id: 43, ..filter }, language: "english".into() },
        ] {
            assert!(other.available(&hub).0.is_empty());
            assert!(!other.current_shot(&hub, page_three));
        }
    }

    #[test]
    fn w115_media_cloud_advances_through_filtered_empty_pages_and_stops_at_error_or_budget() {
        let query = CloudGalleryQuery {
            owner: 76561197960265729, filter: Default::default(), language: "english".into(),
        };
        let mut hub = client::hub::Cache::default();
        let empty = || Ok(client::hub::FilePage { total: u64::MAX, items: Vec::new() });
        publish_cloud_page(&mut hub, &query, 1, empty());
        assert_eq!(query.available(&hub).1, Some((2, query.key(2))));
        publish_cloud_page(&mut hub, &query, 3, Ok(client::hub::FilePage {
            total: u64::MAX, items: vec![cloud_fixture(41, 42, query.owner)],
        }));
        publish_cloud_page(&mut hub, &query, 2, Err("unavailable".into()));
        let (rows, next) = query.available(&hub);
        assert!(rows.is_empty() && next.is_none());
        for number in 2..=MEDIA_CLOUD_PAGE_LIMIT { publish_cloud_page(&mut hub, &query, number, empty()); }
        let (rows, next) = query.available(&hub);
        assert!(rows.is_empty() && next.is_none());
    }

    #[test]
    fn cloud_media_open_is_scoped_and_does_not_retarget_local_selection() {
        let owner = 76561197960265729;
        let entry = cloud_fixture(7, 42, owner);
        let shot = CloudShot::from_entry("owner/key", owner, 42, &entry).unwrap();
        assert_eq!(shot.open_url(), entry.image.as_deref());
        assert_eq!(shot.thumb_url(), entry.preview.as_deref());
        assert_ne!(shot.focus_id(), steam_tile_id(0));
        assert_ne!(shot.focus_id(), CloudShot::from_entry("different-locale", owner, 42, &entry).unwrap().focus_id());
        assert!(CloudShot::from_entry("owner/key", owner + 1, 42, &entry).is_none());
        let mut g = Gallery::default();
        let mut bp = BigPicture::default();
        g.select_index = Some(4);
        assert!(g.open_cloud_fullscreen(&mut bp.focus, &shot, Some(0.25), 5));
        assert_eq!(g.cloud_fullscreen.as_ref(), Some(&shot));
        assert_eq!(g.select_index, None);
        assert!(g.step_carousel(1, Some(fullscreen_close_id()), true));
        assert_eq!(g.step, 0);
        assert_eq!(g.focus_before_fullscreen, Some(shot.focus_id()));
        g.close_fullscreen(&mut bp.focus);
        assert!(g.cloud_fullscreen.is_none());
        assert_eq!(bp.focus.current, Some(shot.focus_id()));
        let pose = g.steam_shelf_return.take().unwrap();
        assert!(pose.live_for(5) && !pose.live_for(6));
        let original = SteamMediaRow { cloud: Some(shot.clone()), thumb: None,
            ..synthetic_strip_row("fake/unused.png", 99, 0) };
        let neighbor = synthetic_strip_row("fake/other.png", 100, 1);
        assert_eq!(pose.resolve(&[&neighbor, &original], false),
            (shot.focus_id(), Some(1), Some(0.25)));
        assert_eq!(pose.resolve(&[&neighbor], false),
            (steam_shelf_neutral_focus(false), None, None));
        assert!(g.open_cloud_fullscreen(&mut bp.focus, &shot, Some(0.5), 5));
        assert!(g.dismiss_active_dialog_or_fullscreen());
        assert_eq!(g.steam_shelf_return.unwrap().resolve(&[&original, &neighbor], false),
            (shot.focus_id(), Some(0), Some(0.5)));
        let mut invalid = entry;
        invalid.image = Some("https://images.steamusercontent.com.evil.example/shot.png".into());
        invalid.preview = Some("file:///private.png".into());
        let invalid = CloudShot::from_entry("owner/key", owner, 42, &invalid).unwrap();
        assert!(!g.open_cloud_fullscreen(&mut bp.focus, &invalid, None, 5));
        assert!(!g.fullscreen);
    }

    #[test]
    fn shared_media_requires_manual_choice_and_stays_in_game() {
        assert!(!shared_after_change(false, true, true));
        assert!(!shared_after_change(true, true, false));
        assert!(shared_after_change(false, false, true));
        assert!(!shared_after_change(true, false, true));
        let root = Path::new("/steam");
        assert_eq!(source(root, 7, 42, false, || panic!()).unwrap().1, root.join("userdata/7/760/remote/42/screenshots"));
        assert!(source(Path::new(""), 7, 42, false, || panic!()).is_none());
        assert!(source(root, 0, 42, true, || panic!()).is_none());
        assert!(source(root, 7, 0, true, || panic!()).is_none());
        let legacy = |game| source(root, 7, game, true, || "/config".into()).unwrap().1;
        assert_eq!(legacy(42), Path::new("/config/screenshots/42"));
        assert_ne!(legacy(42), legacy(43));
    }

    #[test]
    fn only_current_game_and_account() {
        let root = Path::new("/synthetic");
        let first = location(root, 1, 10).unwrap();
        assert!(first.ends_with("userdata/1/760/remote/10/screenshots"));
        assert_ne!(first, location(root, 2, 10).unwrap());
        assert_ne!(first, location(root, 1, 11).unwrap());
        assert!(location(root, 0, 10).is_none());
        assert!(location(root, 1, 0).is_none());
        assert!(location(Path::new(""), 1, 10).is_none());
    }

    #[test]
    fn filters_generated_names_by_account_game_and_extension() {
        let root = Path::new("/synthetic");
        let here = location(root, 1, 10).unwrap();
        let entries = [
            here.join("a.JPG"),
            here.join("另一个名字.png"),
            here.join("note.txt"),
            here.join("thumbnails/small.jpg"),
            location(root, 2, 10).unwrap().join("b.jpeg"),
            location(root, 1, 20).unwrap().join("c.png"),
        ];
        let selected: Vec<_> = entries.iter().filter(|p| p.parent() == Some(here.as_path()) && supported(p)).collect();
        assert_eq!(selected, [&entries[0], &entries[1]]);
    }

    #[test]
    fn wraps_inside_one_game() {
        let names = ["sample-3.jpg", "sample-2.png", "sample-1.jpeg"];
        assert_eq!(names[advance(0, names.len(), -1)], "sample-1.jpeg");
        assert_eq!(names[advance(2, names.len(), 1)], "sample-3.jpg");
        for n in 0..=1 {
            for step in [-1, 0, 1] {
                assert_eq!(advance(99, n, step), 0);
            }
        }
    }

    #[test]
    fn portrait_and_wide_rulers_leave_space_for_title_and_count() {
        assert_eq!(fit([1080, 1920], 960.0, 540.0), [303.75, 540.0]);
        assert_eq!(fit([2560, 1080], 960.0, 540.0), [960.0, 405.0]);
        assert_eq!(fit([0, 10], 960.0, 540.0), [0.0, 0.0]);
        for width in [320.0, 960.0, 1920.0] {
            for scale in [0.75, 1.0, 1.5, 2.0] {
                let (s, title) = header(width, scale);
                assert!(title > 0.0 && title + 140.0 * s < width);
            }
        }
    }

    #[test]
    fn selection_tracks_file_across_arrival_reorder_and_removal() {
        let os = |items: &[&str]| items.iter().copied().map(std::ffi::OsString::from).collect::<Vec<_>>();
        let cur = std::ffi::OsStr::new("截图2.png");

        // New screenshot arriving at index 0 keeps identity and steps accurately.
        let arrived = os(&["截图4.png", "截图3.png", "截图2.png", "截图1.png"]);
        assert_eq!(selection(&arrived, Some(cur), 1, 0, None), 2);
        assert_eq!(selection(&arrived, Some(cur), 1, 1, None), 3);
        assert_eq!(selection(&arrived, Some(cur), 1, -1, None), 1);

        // Reordered gallery stays anchored to the same filename on refresh.
        let reordered = os(&["截图1.png", "截图3.png", "截图2.png"]);
        assert_eq!(selection(&reordered, Some(cur), 1, 0, None), 2);
        assert_eq!(selection(&reordered, Some(cur), 1, 1, None), 0);

        // Removed current item (start, middle, end) lands on true neighbor without skipping.
        let removed_mid = os(&["截图3.png", "截图1.png"]);
        assert_eq!(selection(&removed_mid, Some(cur), 1, 0, None), 1);
        assert_eq!(selection(&removed_mid, Some(cur), 1, 1, None), 1);
        assert_eq!(selection(&removed_mid, Some(cur), 1, -1, None), 0);
        assert_eq!(selection(&removed_mid, Some(std::ffi::OsStr::new("截图0.png")), 2, 1, None), 0);
        assert_eq!(selection(&removed_mid, Some(std::ffi::OsStr::new("截图0.png")), 2, -1, None), 1);

        // Empty gallery (e.g. SD card removal / all deleted) returns 0 cleanly.
        assert_eq!(selection(&[], Some(cur), 1, 1, None), 0);
    }

    #[test]
    fn changing_owner_game_or_root_disables_the_old_shared_frame() {
        let root = Path::new("/synthetic");
        let gallery = Gallery { shared: true, scope: Some((1, 7, root.to_owned())), ..Default::default() };
        assert!(gallery.matches(1, 7, root));
        for (owner, game, dir) in [(0, 7, root), (2, 7, root), (1, 8, root), (1, 7, Path::new("/new"))] {
            let same = gallery.matches(owner, game, dir);
            assert_eq!(frame_controls(same, gallery.shared, true), (false, false));
            assert!(!shared_after_change(gallery.shared, !same, false));
        }
    }

    #[test]
    fn simultaneous_arrival_and_removal_follows_the_old_neighbor() {
        use std::ffi::{OsStr, OsString};
        let new = ["4.png", "3.png", "1.png"].map(OsString::from);
        let old = Some(OsStr::new("2.png"));
        assert_eq!(selection(&new, old, 1, 1, Some(OsStr::new("1.png"))), 2);
        assert_eq!(selection(&new, old, 1, -1, Some(OsStr::new("3.png"))), 1);
        for shared in [false, true] {
            assert_eq!(frame_controls(false, shared, true), (false, false));
            assert_eq!(frame_controls(true, shared, false), (shared, false));
        }
    }

    #[test]
    fn filters_hidden_sidecars_and_disambiguates_sanitized_filenames() {
        use std::os::unix::ffi::OsStrExt;
        assert!(!supported(Path::new("/synthetic/._shot1.jpg")));
        assert!(!supported(Path::new("/synthetic/.hidden.png")));
        assert!(!supported(Path::new("/synthetic/clip.webp")));
        assert!(supported(Path::new("/synthetic/截图1.png")));

        let names = vec![
            std::ffi::OsString::from("截图.png"),
            std::ffi::OsString::from("截图\u{200B}.png"),
            std::ffi::OsString::from("图\u{202E}gnp.jpg"),
            std::ffi::OsStr::from_bytes(b"shot_\xff.jpg").to_os_string(),
            std::ffi::OsStr::from_bytes(b"shot_\xfe.jpg").to_os_string(),
            std::ffi::OsString::from("\x07\u{200B}.png"),
        ];
        assert_eq!(display_name(&names, 0), "截图.png (#1)");
        assert_eq!(display_name(&names, 1), "截图.png (#2)");
        assert_eq!(display_name(&names, 2), "图gnp.jpg");
        assert_eq!(display_name(&names, 3), "shot_\u{FFFD}.jpg (#4)");
        assert_eq!(display_name(&names, 4), "shot_\u{FFFD}.jpg (#5)");
        assert_eq!(display_name(&names, 5), "#6");
        assert_eq!(media_display_titles(&names),
            (0..names.len()).map(|i| display_name(&names, i)).collect::<Vec<_>>());
        assert_eq!(frame_controls(false, true, true), (false, false));
        assert_eq!(frame_controls(true, true, true), (true, true));
    }

    #[test]
    fn refresh_after_simultaneous_arrival_and_removal_keeps_adjacent_neighbor() {
        use std::ffi::{OsStr, OsString};
        let old = ["3.png", "2.png", "1.png"].map(OsString::from);
        let mid_neighbor = old.get(neighbor_index(1, old.len(), 0)).map(OsString::as_os_str);
        assert_eq!(mid_neighbor, Some(OsStr::new("1.png")));
        let arrived = ["4.png", "3.png", "1.png"].map(OsString::from);
        assert_eq!(selection(&arrived, Some(OsStr::new("2.png")), 1, 0, mid_neighbor), 2);

        let end_neighbor = old.get(neighbor_index(2, old.len(), 0)).map(OsString::as_os_str);
        assert_eq!(end_neighbor, Some(OsStr::new("2.png")));
        let arrived_end = ["4.png", "3.png", "2.png"].map(OsString::from);
        assert_eq!(selection(&arrived_end, Some(OsStr::new("1.png")), 2, 0, end_neighbor), 2);

        assert_eq!(neighbor_index(0, 0, 0), 0);
        assert_eq!(neighbor_index(5, 1, 0), 0);
    }

    #[test]
    fn w52_media_row_local_clock_and_provenance_are_explicit() {
        let day = 86_400u64;
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(20_500 * day + 15 * 3600);
        let modified = MediaTime::modified(Some(mtime));
        let ts = modified.seconds().unwrap();
        assert_eq!(MediaTime::recording(Some(ts + 3600), false, Some(mtime)), modified);
        assert_eq!(MediaTime::recording(Some(ts + 3600), true, Some(mtime)), MediaTime::Recorded(ts + 3600));
        assert_eq!(MediaTime::recording(Some(0), true, Some(mtime)), modified);
        assert_eq!(MediaTime::modified(None), MediaTime::Unknown);
        assert_eq!(MediaTime::modified(Some(SystemTime::UNIX_EPOCH)), MediaTime::Unknown);
        assert_eq!(MediaTime::modified(SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(1))), MediaTime::Unknown);
        let utc = |secs| i64::try_from(secs).ok();
        let east = |secs| i64::try_from(secs).ok()?.checked_add(8 * 3600);
        let west = |secs| i64::try_from(secs).ok()?.checked_sub(8 * 3600);
        let now = ts + 2 * 3600;
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(format_media_date_group(modified, now, utc), "Today");
            assert_eq!(format_media_date_group(modified, now, east), "Yesterday");
            assert_eq!(format_media_date_group(modified, now, west), "Today");
            // Same-day future, next-day future, and missing timezone all
            // decline today's relative label.
            for clock in [now + 60, now + day] {
                let label = format_media_date_group(MediaTime::Recorded(clock), now, utc);
                assert_ne!(label, "Today");
                assert!(label.contains('-'));
            }
            assert_eq!(format_media_date_group(MediaTime::Unknown, now, utc), "Unknown");
            assert_eq!(format_media_date_group(modified, now, |_| None), "Unknown");
            assert!(format_media_timestamp(modified, east).starts_with("Modified: "));
            assert!(format_media_timestamp(modified, east).ends_with("23:00"));
            assert!(format_media_timestamp(MediaTime::Recorded(ts), east).starts_with("Game Recording"));
            assert!(!format_media_timestamp(MediaTime::CloudCreated(ts), east).starts_with("Modified"));
            assert!(format_media_timestamp(MediaTime::Unknown, utc).ends_with("Unknown"));
            // Distinct offsets on either side of DST are evaluated for the
            // actual timestamp, not borrowed from the current instant.
            let transition = |secs| i64::try_from(secs).ok()?.checked_add(if secs < now { 3600 } else { 7200 });
            assert!(format_media_timestamp(modified, transition).ends_with("16:00"));
            assert!(format_media_timestamp(MediaTime::Recorded(now), transition).ends_with("19:00"));
        });
    }

    #[test]
    fn w52_media_row_exact_game_and_time_never_adopt_filter_or_replacement() {
        let mut row = synthetic_strip_row("same.png", 10, 0);
        row.view.game_name = "All Games".into();
        let resolve = |app| match app {
            101 => "Exact first game".to_owned(),
            202 => "Exact second game".to_owned(),
            _ => format!("App #{app}"),
        };
        crate::builtin::with_language(i18n::Lang::English, || {
            row.app_id = Some(101);
            assert_eq!(media_row_game_name(&row, resolve), "Exact first game");
            row.app_id = Some(202);
            assert_eq!(media_row_game_name(&row, resolve), "Exact second game");
            row.app_id = Some(999);
            assert_eq!(media_row_game_name(&row, resolve), "App #999");
            for id in [None, Some(0)] {
                row.app_id = id;
                assert_eq!(media_row_game_name(&row, resolve), "Unknown game");
            }
        });
        // A copied title/index alone cannot attach cached local time to
        // another row; the exact path and file stamp must still agree.
        let temp = tempfile::tempdir().unwrap();
        let a = FileStamp(1, 2, 1, 4, 5, (6, 7));
        let b = FileStamp(1, 3, 1, 4, 5, (6, 7));
        let mut album = w44_option_album(temp.path(), [a, b]);
        album.display_times = vec![MediaTime::Modified(5), MediaTime::Recorded(9)];
        let rows = build_steam_media_items(&album, "All Games", 0, steam_album_window(2), MediaTab::All);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.view.game_name != "All Games"));
        assert_eq!(media_row_time(&rows[0], Some(&album)), MediaTime::Modified(5));
        assert_eq!(media_row_time(&rows[1], Some(&album)), MediaTime::Recorded(9));
        album.thumb_stamps[0] = Some(b);
        assert_eq!(media_row_time(&rows[0], Some(&album)), MediaTime::Unknown);
        assert_eq!(media_row_time(&rows[1], Some(&album)), MediaTime::Recorded(9));
        assert_eq!(media_row_time(&rows[1], None), MediaTime::Unknown);
        assert_eq!(media_row_time(&row, Some(&album)), MediaTime::Unknown);
    }

    #[test]
    fn w52_media_row_identity_metadata_preserves_clip_type_and_bounded_readbacks_at_scale() {
        fn collect_text(shape: &egui::Shape, text: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => text.push(t.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => for shape in shapes { collect_text(shape, text); },
                _ => {}
            }
        }
        crate::builtin::with_language(i18n::Lang::English, || {
            for scale in [1.0_f32, 1.25, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 600.0));
                let title = "Long synthetic recording title ".repeat(8);
                let view = MediaItemView { title, game_name: "Wrong filter".into(),
                    timestamp: "42 MB".into(), clip_duration: Some("2:59".into()), local_only: true };
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let layout = steam_skin_views::layout_media_list_single_row(
                        Rect::from_min_size(pos2(16.0, 16.0), vec2(1000.0, 123.0 * scale)), scale);
                    paint_media_list_identity_row(
                        ui.painter(), &layout, &view, "Exact game fixture",
                        "Modified: 2026-12-28 23:30", None, true, false, scale,
                    );
                });
                textures.finish(&mut out);
                let mut text = Vec::new();
                for shape in &out.shapes { collect_text(&shape.shape, &mut text); }
                assert!(text.iter().any(|t| t.contains("Exact game fixture")));
                assert!(text.iter().any(|t| t.contains("Modified: 2026-12-28 23:30")));
                assert!(text.iter().any(|t| t.contains("42 MB")));
                assert_eq!(text.iter().filter(|t| t.contains("2:59")).count(), 1);
                assert!(text.iter().all(|t| !t.contains("Wrong filter") && !t.contains("Screenshots")));
            }
        });
    }

    #[test]
    fn deterministic_sort_breaks_timestamp_and_case_ties_consistently() {
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(200);
        let entry = |secs: SystemTime, name: &str| MediaEntry {
            thumb_stamp: None,
            modified: secs,
            display_time: MediaTime::modified(Some(secs)),
            name: name.into(),
            size_bytes: 0,
            duration_ms: None,
            source: EntrySource::Primary,
        };
        let mut forward = vec![
            entry(t1, "b.png"),
            entry(t2, "Shot_b.png"),
            entry(t2, "shot_a.png"),
            entry(t2, "Shot_A.png"),
            entry(t1, "a.png"),
        ];
        let mut reversed = forward.clone();
        reversed.reverse();

        for order in [SortOrder::Newest, SortOrder::Oldest, SortOrder::Name] {
            let mut a = forward.clone();
            let mut b = reversed.clone();
            sort_entries(&mut a, order);
            sort_entries(&mut b, order);
            assert_eq!(a, b);
        }

        sort_entries(&mut forward, SortOrder::Newest);
        let newest: Vec<_> = forward.iter().map(|e| e.name.to_string_lossy().into_owned()).collect();
        assert_eq!(newest, ["Shot_A.png", "shot_a.png", "Shot_b.png", "a.png", "b.png"]);

        sort_entries(&mut forward, SortOrder::Oldest);
        let oldest: Vec<_> = forward.iter().map(|e| e.name.to_string_lossy().into_owned()).collect();
        assert_eq!(oldest, ["a.png", "b.png", "Shot_A.png", "shot_a.png", "Shot_b.png"]);

        sort_entries(&mut forward, SortOrder::Name);
        let by_name: Vec<_> = forward.iter().map(|e| e.name.to_string_lossy().into_owned()).collect();
        assert_eq!(by_name, ["a.png", "b.png", "Shot_A.png", "shot_a.png", "Shot_b.png"]);
        assert_eq!(SortOrder::Newest.next().next().next(), SortOrder::Newest);
    }

    #[test]
    fn pagination_windows_and_page_steps_wrap_and_clamp_deterministically() {
        assert_eq!(page_window(0, 0, PAGE_SIZE), PageWindow { page: 0, total_pages: 0, start: 0, end: 0 });
        assert_eq!(page_window(99, 5, PAGE_SIZE), PageWindow { page: 0, total_pages: 1, start: 0, end: 5 });
        assert_eq!(page_window(0, 18, PAGE_SIZE), PageWindow { page: 0, total_pages: 3, start: 0, end: 8 });
        assert_eq!(page_window(8, 18, PAGE_SIZE), PageWindow { page: 1, total_pages: 3, start: 8, end: 16 });
        assert_eq!(page_window(17, 18, PAGE_SIZE), PageWindow { page: 2, total_pages: 3, start: 16, end: 18 });
        assert_eq!(page_window(50, 18, PAGE_SIZE), PageWindow { page: 2, total_pages: 3, start: 16, end: 18 });

        assert_eq!(step_page(3, 18, PAGE_SIZE, 1), 8);
        assert_eq!(step_page(10, 18, PAGE_SIZE, 1), 16);
        assert_eq!(step_page(17, 18, PAGE_SIZE, 1), 0);
        assert_eq!(step_page(2, 18, PAGE_SIZE, -1), 16);
        assert_eq!(step_page(17, 18, PAGE_SIZE, -1), 8);
        assert_eq!(step_page(3, 5, PAGE_SIZE, 1), 3);
        assert_eq!(step_page(3, 0, PAGE_SIZE, 1), 0);
    }

    #[test]
    fn missing_files_skip_to_survivor_while_corrupt_files_remain_navigable() {
        let mut names: Vec<_> = ["gone1.png", "gone2.png", "ok.png", "bad.png"]
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect();
        let mut at = 0;
        let res = load_with_missing_fallback(&mut names, &mut at, |name| match name.to_str() {
            Some("gone1.png" | "gone2.png") => Err(ShotError::Missing),
            Some("bad.png") => Err(ShotError::Corrupt),
            _ => Ok("decoded"),
        });
        assert_eq!(res, Some(Ok("decoded")));
        assert_eq!(at, 0);
        assert_eq!(names, [std::ffi::OsString::from("ok.png"), std::ffi::OsString::from("bad.png")]);

        // Corrupt entry stays selected so user sees error and can still step or delete it.
        at = 1;
        let corrupt = load_with_missing_fallback(&mut names, &mut at, |name| match name.to_str() {
            Some("bad.png") => Err(ShotError::Corrupt),
            _ => Ok("decoded"),
        });
        assert_eq!(corrupt, Some(Err(ShotError::Corrupt)));
        assert_eq!(at, 1);
        assert_eq!(names.len(), 2);

        // If every file disappears concurrently, fallback ends cleanly with empty names.
        let mut vanished: Vec<_> = ["a.png", "b.png"].into_iter().map(std::ffi::OsString::from).collect();
        let mut vanished_at = 1;
        let empty = load_with_missing_fallback(&mut vanished, &mut vanished_at, |_| Err::<(), _>(ShotError::Missing));
        assert_eq!(empty, None);
        assert!(vanished.is_empty());
    }

    #[test]
    fn w27_confirmation_ticket_keeps_scope_source_kind_and_file_identity() {
        let id = FileIdentity(1, 42);
        let stamp = FileStamp(1, 42, 100, 1, 0, (0, 0));
        let name = std::ffi::OsStr::new("same-name.mp4");
        let recording = ConfirmEntry { source: EntrySource::Recordings, media: MediaKind::Clip,
            app: 730, root: "/fixture/recordings".into() };
        for kind in [ConfirmKind::Delete, ConfirmKind::Share] {
            // Media(0) is the global scope, but the selected entity has its own
            // verified application. The old zero-app blanket denial was wrong.
            let ticket = ConfirmState::open(kind, 7, 0, false, recording.clone(),
                name.to_owned(), "label".into(), None, Some(id), Some(stamp), control_id(3)).unwrap();
            let matches = |scope, owner, entry: &ConfirmEntry, file_id, file_stamp|
                ticket.matches_target(owner, scope, false, Some(entry), Some(name), Some(file_id), Some(file_stamp));
            assert!(matches(0, 7, &recording, id, stamp));
            assert!(!matches(730, 7, &recording, id, stamp));
            assert!(!matches(0, 8, &recording, id, stamp));
            for altered in [
                ConfirmEntry { source: EntrySource::Primary, ..recording.clone() },
                ConfirmEntry { media: MediaKind::Screenshot, ..recording.clone() },
                ConfirmEntry { root: "/fixture/other".into(), ..recording.clone() },
                ConfirmEntry { app: 440, ..recording.clone() },
            ] { assert!(!matches(0, 7, &altered, id, stamp)); }
            assert!(!matches(0, 7, &recording, FileIdentity(1, 43), stamp));
            assert!(!matches(0, 7, &recording, id, FileStamp(1, 42, 101, 2, 0, (0, 0))));
            assert!(!ticket.matches_target(7, 0, true, Some(&recording), Some(name), Some(id), Some(stamp)));
            assert_ne!(ConfirmState::copy_for(kind, MediaKind::Clip).0, ConfirmState::copy_for(kind, MediaKind::Screenshot).0);
            for success in [false, true] {
                assert_ne!(ConfirmState::feedback(kind, MediaKind::Clip, success),
                    ConfirmState::feedback(kind, MediaKind::Screenshot, success));
            }
            let mut bp = BigPicture::default();
            let mut gallery = Gallery::default();
            gallery.begin_confirm(&mut bp.focus, ticket);
            gallery.cancel_confirm(&mut bp.focus);
            assert!(gallery.confirm.is_none());
        }
    }

    #[test]
    fn w52_short_trim_motion_request_waits_for_real_lease_and_b_retires_it() {
        let root=tempfile::tempdir().unwrap();
        let source=root.path().join("aurora_clip_42_100.mp4");
        std::fs::write(&source,synthetic_movie_ms(500)).unwrap();
        let bytes=std::fs::read(&source).unwrap();
        let visible=entry_stamp(source.file_name().unwrap(),
            &std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let mut trim=TrimModalState::open_bound(source.clone(),"synthetic".into(),
            bytes.len() as u64,500,clip_trim_action_id(),visible).unwrap();
        trim.place_cursor(100);
        assert!(trim.set_cursor_endpoint(true));
        trim.place_cursor(480);
        assert!(trim.set_cursor_endpoint(false));
        let mut gallery=Gallery::default();
        let mut focus=Default::default();
        gallery.begin_trim(&mut focus,trim);
        let visit=(7,2,3);
        let draft=gallery.trim.as_mut().unwrap();
        let key=draft.review_key().unwrap();
        assert_eq!(key.bounds_ms(),(100,480));
        draft.record_presentation(10,true);
        assert!(draft.request_motion_preview(key.clone(),visit));
        assert!(!draft.previously_presented(11));
        assert!(!draft.request_motion_preview(key.clone(),visit));
        // The explicit request waits until a cancelled endpoint worker has
        // truly released, rather than consuming a late endpoint result.
        assert!(draft.take_motion_preview(visit,true,true).is_none());
        assert!(draft.motion_request.is_some());
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        let draft=gallery.trim.as_mut().expect("B returns to exact trim draft");
        assert_eq!(draft.review_key(),Some(key.clone()));
        assert_eq!(draft.cursor_ms,480);
        assert!(!draft.previously_presented(12));
        assert!(draft.take_motion_preview(visit,true,false).is_none());
        assert!(draft.request_motion_preview(key.clone(),visit));
        assert!(draft.take_motion_preview((7,3,3),true,false).is_none());
        assert!(draft.request_motion_preview(key.clone(),visit));
        assert!(draft.take_motion_preview(visit,false,false).is_none());
        assert!(draft.request_motion_preview(key.clone(),visit));
        draft.step_end(-1);
        assert!(draft.take_motion_preview(visit,true,false).is_none());
        let current=draft.review_key().unwrap();
        assert_eq!(current.bounds_ms(),(100,479));
        assert!(draft.request_motion_preview(current.clone(),visit));
        assert!(draft.take_motion_preview(visit,true,true).is_none());
        assert_eq!(draft.take_motion_preview(visit,true,false),Some(current));
        assert!(draft.take_motion_preview(visit,true,false).is_none());
        assert_eq!(std::fs::read(source).unwrap(),bytes);
    }

    #[test]
    fn w27_motion_preview_does_not_change_draft_or_credit_trim_export() {
        let mut draft = TrimModalState::open("/fixture/a.mp4".into(), "clip".into(), 100, 12_000, control_id(1)).unwrap();
        draft.range = ClipTrimRangeMs { start_ms: 2_000, end_ms: 10_000 };
        draft.cursor_ms = 5_000;
        draft.selected_recheck = Some(77);
        assert!(draft.record_presentation(10, true));
        assert!(draft.previously_presented(11));
        let original = draft.clone();
        draft.prepare_motion_preview();
        assert_eq!(draft.range, original.range);
        assert_eq!(draft.cursor_ms, original.cursor_ms);
        assert_eq!(draft.source_path, original.source_path);
        assert_eq!(draft.selected_recheck, original.selected_recheck);
        assert_eq!(draft.return_focus, original.return_focus);
        assert!(!draft.previously_presented(12));
        assert!(draft.record_presentation(12, true));
        assert!(!draft.previously_presented(12));
        assert!(draft.previously_presented(13));
    }

    fn confirm_fixture_entry(app: AppId) -> ConfirmEntry {
        ConfirmEntry { source: EntrySource::Primary, media: MediaKind::Screenshot,
            app, root: PathBuf::from("/fixture/screenshots") }
    }

    #[test]
    fn delete_and_share_confirmations_default_to_cancel_and_enforce_scope() {
        let mut bp = BigPicture::default();
        let mut gallery = Gallery::default();
        let fid = FileIdentity(1, 42);
        let fstamp = FileStamp(1, 42, 1024, 10, 0, (0, 0));

        // Delete is refused for shared legacy screenshots or missing file identity.
        assert!(ConfirmState::open(ConfirmKind::Delete, 7, 10, true, confirm_fixture_entry(10), "a.png".into(), "a.png".into(), None, Some(fid), Some(fstamp), control_id(3)).is_none());
        assert!(ConfirmState::open(ConfirmKind::Delete, 7, 10, false, confirm_fixture_entry(10), "a.png".into(), "a.png".into(), None, None, None, control_id(3)).is_none());
        // Share requires a verified decoded stamp.
        assert!(ConfirmState::open(ConfirmKind::Share, 7, 10, false, confirm_fixture_entry(10), "a.png".into(), "a.png".into(), None, Some(fid), None, control_id(2)).is_none());

        let del = ConfirmState::open(ConfirmKind::Delete, 7, 10, false, confirm_fixture_entry(10), "a.png".into(), "a.png".into(), Some("/steam/userdata/7/760/remote/10/screenshots/a.png".into()), Some(fid), None, control_id(3)).unwrap();
        assert!(!del.reviewed);
        assert!(del.matches_target(7, 10, false, Some(&confirm_fixture_entry(10)), Some(std::ffi::OsStr::new("a.png")), Some(fid), None));
        assert!(!del.matches_target(8, 10, false, Some(&confirm_fixture_entry(10)), Some(std::ffi::OsStr::new("a.png")), Some(fid), None));
        assert!(!del.matches_target(7, 10, false, Some(&confirm_fixture_entry(10)), Some(std::ffi::OsStr::new("a.png")), Some(FileIdentity(1, 99)), None));

        bp.focus.by_pointer = true;
        gallery.step = 1;
        gallery.page_step = 1;
        gallery.begin_confirm(&mut bp.focus, del);
        assert_eq!(bp.focus.current, Some(confirm_cancel_id()));
        assert!(!bp.focus.by_pointer);
        assert_eq!(gallery.step, 0);
        assert_eq!(gallery.page_step, 0);

        gallery.cancel_confirm(&mut bp.focus);
        assert!(gallery.confirm.is_none());
        assert_eq!(bp.focus.current, Some(control_id(3)));
        assert!(!bp.focus.by_pointer);
    }

    #[test]
    fn fullscreen_preview_and_account_switch_restore_gamepad_focus_cleanly() {
        let mut bp = BigPicture::default();
        let mut gallery = Gallery::default();
        let origin = shot_focus_id();
        bp.focus.current = Some(origin);
        bp.focus.by_pointer = true;

        gallery.open_fullscreen(&mut bp.focus, origin);
        assert!(gallery.fullscreen);
        assert_eq!(bp.focus.current, Some(fullscreen_close_id()));
        assert!(!bp.focus.by_pointer);
        // Simulate Focus::end clobbering current on the early-return transition frame.
        bp.focus.current = Some(origin);
        gallery.apply_pending_focus(&mut bp.focus);
        assert_eq!(bp.focus.current, Some(fullscreen_close_id()));

        gallery.close_fullscreen(&mut bp.focus);
        assert!(!gallery.fullscreen);
        assert_eq!(bp.focus.current, Some(origin));
        assert!(!bp.focus.by_pointer);
        bp.focus.current = Some(fullscreen_close_id());
        gallery.apply_pending_focus(&mut bp.focus);
        assert_eq!(bp.focus.current, Some(origin));

        // Switching accounts while in fullscreen or confirmation resets modal state and focus.
        gallery.open_fullscreen(&mut bp.focus, control_id(2));
        gallery.reset_for_scope_change(&mut bp.focus);
        assert!(!gallery.fullscreen);
        assert!(gallery.confirm.is_none());
        assert_eq!(bp.focus.current, Some(shot_focus_id()));
        assert!(!bp.focus.by_pointer);
    }

    #[test]
    fn delete_verified_removes_png_and_thumbnail_and_never_auto_uploads() {
        assert!(!client::ingame::AUTO_UPLOAD_SCREENSHOTS);
        assert!(!client::ingame::may_upload_screenshot(client::ingame::ScreenshotUploadPolicy::LocalOnly));

        let root = std::env::temp_dir().join(format!("aurora-bp-media-del-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir_path = location(&root, 42, 730).unwrap();
        let thumbs_dir = dir_path.join("thumbnails");
        std::fs::create_dir_all(&thumbs_dir).unwrap();

        let png_path = dir_path.join("test_shot.png");
        let thumb_path = thumbs_dir.join("test_shot.png");
        std::fs::write(&png_path, b"fake-png-bytes").unwrap();
        std::fs::write(&thumb_path, b"fake-thumb-bytes").unwrap();

        let mut album = scan(&root, 42, 730, false, SortOrder::Newest).unwrap().unwrap();
        assert_eq!(album.names, [std::ffi::OsString::from("test_shot.png")]);
        assert_eq!(album.current_local_path(), Some(png_path.clone()));
        assert_eq!(display_local_path(&png_path), png_path.to_string_lossy());

        let meta = std::fs::symlink_metadata(&png_path).unwrap();
        let fid = identity(&meta).unwrap();
        album.selected_id = Some(fid);

        assert!(album.delete_verified(std::ffi::OsStr::new("test_shot.png"), fid, None, 42));
        assert!(!png_path.exists());
        assert!(!thumb_path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dismiss_active_dialog_or_fullscreen_clears_armed_confirm_and_restores_focus() {
        let mut bp = BigPicture::default();
        let mut gallery = Gallery::default();
        let fid = FileIdentity(1, 77);
        let fstamp = FileStamp(1, 77, 2048, 20, 0, (0, 0));

        // Nothing open -> returns false.
        assert!(!gallery.dismiss_active_dialog_or_fullscreen());
        assert!(!gallery.has_open_confirm());

        // Armed Delete Confirm -> B dismisses ONLY the confirm, clears armed flag, restores focus.
        let del = ConfirmState::open(
            ConfirmKind::Delete,
            7,
            10,
            false,
            confirm_fixture_entry(10),
            "boss.png".into(),
            "boss.png".into(),
            None,
            Some(fid),
            None,
            control_id(3),
        )
        .unwrap();
        gallery.begin_confirm(&mut bp.focus, del);
        gallery.step = 1;
        gallery.page_step = -1;
        gallery.select_index = Some(2);
        assert!(gallery.has_open_confirm());
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(!gallery.has_open_confirm());
        assert!(gallery.confirm.is_none());
        assert_eq!(gallery.step, 0);
        assert_eq!(gallery.page_step, 0);
        assert_eq!(gallery.select_index, None);
        assert_eq!(gallery.pending_focus, Some(control_id(3)));
        gallery.apply_pending_focus(&mut bp.focus);
        assert_eq!(bp.focus.current, Some(control_id(3)));
        assert!(!gallery.dismiss_active_dialog_or_fullscreen());

        // Share Confirm -> B dismisses cleanly.
        let share = ConfirmState::open(
            ConfirmKind::Share,
            7,
            10,
            false,
            confirm_fixture_entry(10),
            "boss.png".into(),
            "boss.png".into(),
            None,
            Some(fid),
            Some(fstamp),
            control_id(2),
        )
        .unwrap();
        gallery.begin_confirm(&mut bp.focus, share);
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.confirm.is_none());
        assert_eq!(gallery.pending_focus, Some(control_id(2)));

        // Fullscreen lightbox -> B closes fullscreen and restores originating focus.
        gallery.open_fullscreen(&mut bp.focus, steam_tile_id(1));
        assert!(gallery.fullscreen);
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(!gallery.fullscreen);
        assert_eq!(gallery.pending_focus, Some(steam_tile_id(1)));
        gallery.apply_pending_focus(&mut bp.focus);
        assert_eq!(bp.focus.current, Some(steam_tile_id(1)));
        assert!(!gallery.dismiss_active_dialog_or_fullscreen());
    }

    #[test]
    fn left_right_carousel_stepping_is_guarded_when_delete_confirm_open() {
        let mut bp = BigPicture::default();
        let mut gallery = Gallery::default();
        let fid = FileIdentity(2, 88);

        let tmp = tempfile::tempdir().unwrap();
        let shots = location(tmp.path(), 7, 10).unwrap();
        std::fs::create_dir_all(&shots).unwrap();
        for name in ["a.jpg", "b.jpg"] { std::fs::write(shots.join(name), b"x").unwrap(); }
        gallery.album = scan(tmp.path(), 7, 10, false, SortOrder::Name).unwrap();

        // Allowed on the focused single-image viewer with more than one item.
        assert!(gallery.step_carousel(1, Some(shot_focus_id()), false));
        assert_eq!(gallery.take_carousel_steps(), (1, 0, None));
        assert!(gallery.step_carousel(-1, Some(shot_focus_id()), false));
        assert_eq!(gallery.take_carousel_steps(), (-1, 0, None));

        // Blocked while Delete Confirm is open (even if step was set externally).
        let del = ConfirmState::open(
            ConfirmKind::Delete,
            7,
            10,
            false,
            confirm_fixture_entry(10),
            "shot.png".into(),
            "shot.png".into(),
            None,
            Some(fid),
            None,
            control_id(3),
        )
        .unwrap();
        gallery.begin_confirm(&mut bp.focus, del);
        assert!(!gallery.step_carousel(1, Some(shot_focus_id()), false));
        assert!(!gallery.step_carousel(-1, Some(shot_focus_id()), false));
        gallery.step = 1;
        gallery.page_step = 1;
        gallery.select_index = Some(4);
        assert_eq!(gallery.take_carousel_steps(), (0, 0, None));
        assert_eq!(gallery.step, 0);
        assert_eq!(gallery.page_step, 0);
        assert_eq!(gallery.select_index, None);
        // A queued arrow arriving on the Cancel frame cannot act on the restored album.
        gallery.step = -1;
        gallery.page_step = 1;
        gallery.select_index = Some(1);
        gallery.cancel_confirm(&mut bp.focus);
        assert_eq!(gallery.take_carousel_steps(), (0, 0, None));
        assert_eq!(bp.focus.current, Some(control_id(3)));
    }

    #[test]
    fn media_action_pills_enforce_at_least_44px_height() {
        for scale in [0.1, 0.5, 0.67, 0.75, 0.92, 1.0, 1.25, 1.5, f32::NAN, 0.0, -1.0] {
            let (row_pitch, pill_h, gap) = media_action_pill_metrics(scale);
            assert!(
                pill_h.is_finite() && pill_h >= 44.0 && pill_h >= MIN_MEDIA_ACTION_PILL_HEIGHT,
                "pill height {pill_h} < 44px at scale {scale}"
            );
            assert!(gap.is_finite() && gap >= 4.0, "gap {gap} < 4px at scale {scale}");
            assert!(row_pitch.is_finite() && (row_pitch - (pill_h + gap)).abs() < 1e-3);
        }
    }

    #[test]
    fn media_filter_tabs_switch_all_screenshots_clips_and_protect_shared_source() {
        assert_eq!(MediaTab::All.next(), MediaTab::Screenshots);
        assert_eq!(MediaTab::Screenshots.next(), MediaTab::Clips);
        assert_eq!(MediaTab::Clips.next(), MediaTab::All);
        assert_eq!(MediaTab::All.kind_filter(), None);
        assert_eq!(MediaTab::Screenshots.kind_filter(), Some(MediaKind::Screenshot));
        assert_eq!(MediaTab::Clips.kind_filter(), Some(MediaKind::Clip));

        let root = std::env::temp_dir().join(format!("aurora-bp-media-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir_path = location(&root, 42, 730).unwrap();
        std::fs::create_dir_all(&dir_path).unwrap();
        let shot_path = dir_path.join("20261217120000_1.png");
        let clip_path = dir_path.join("20261217120100_clip.mp4");
        let hidden_clip = dir_path.join(".hidden.mp4");
        std::fs::write(&shot_path, b"fake-png-data").unwrap();
        std::fs::write(&clip_path, synthetic_movie(3)).unwrap();
        std::fs::write(&hidden_clip, b"hidden-mp4-data").unwrap();

        let all_album = scan_filtered_with_recordings(&root, 42, 730, false, SortOrder::Name, MediaTab::All, None)
            .unwrap()
            .unwrap();
        assert_eq!(all_album.names.len(), 2);
        let all_views = build_steam_media_items(
            &all_album,
            "Counter-Strike 2",
            730,
            page_window(0, all_album.names.len(), PAGE_SIZE),
            MediaTab::All,
        );
        assert_eq!(all_views.len(), 2);
        assert!(all_views.iter().all(|row| row.view.local_only));

        let shots_only = scan_filtered_with_recordings(&root, 42, 730, false, SortOrder::Name, MediaTab::Screenshots, None)
            .unwrap()
            .unwrap();
        assert_eq!(shots_only.names, [std::ffi::OsString::from("20261217120000_1.png")]);
        let shot_views = build_steam_media_items(
            &all_album,
            "Counter-Strike 2",
            730,
            page_window(0, all_album.names.len(), PAGE_SIZE),
            MediaTab::Screenshots,
        );
        assert_eq!(shot_views.len(), 1);
        assert_eq!(shot_views[0].view.title, "20261217120000_1.png");
        assert_eq!(shot_views[0].index, 0);

        let clips_only = scan_filtered_with_recordings(&root, 42, 730, false, SortOrder::Name, MediaTab::Clips, None)
            .unwrap()
            .unwrap();
        assert_eq!(clips_only.names, [std::ffi::OsString::from("20261217120100_clip.mp4")]);
        assert_eq!(clips_only.current_kind(), Some(MediaKind::Clip));
        let clip_views = build_steam_media_items(
            &all_album,
            "Counter-Strike 2",
            730,
            page_window(0, all_album.names.len(), PAGE_SIZE),
            MediaTab::Clips,
        );
        assert_eq!(clip_views.len(), 1);
        assert_eq!(clip_views[0].view.title, "20261217120100_clip.mp4");
        assert_eq!(clip_views[0].index, 1, "a filtered row must select the actual source slot");

        // Shared legacy source remains strictly read-only: delete confirmation is refused.
        let fid = FileIdentity(1, 123);
        let fstamp = FileStamp(1, 123, 13, 0, 0, (0, 0));
        assert!(
            ConfirmState::open(
                ConfirmKind::Delete,
                42,
                730,
                true,
                confirm_fixture_entry(730),
                "20261217120000_1.png".into(),
                "20261217120000_1.png".into(),
                None,
                Some(fid),
                Some(fstamp),
                control_id(3),
            )
            .is_none()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn w114_steam_album_navigates_all_rows_and_bounds_work_to_the_viewport() {
        use crate::bigpicture::focus::{Dir, Focus};
        let tmp = tempfile::tempdir().unwrap();
        let dir = location(tmp.path(), 7, 10).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..23 { std::fs::write(dir.join(format!("{i:02}.jpg")), b"geometry fixture").unwrap(); }
        for other in ["manifest.mpd", "chunk.m4s", "metadata.json", ".private.jpg"] {
            std::fs::write(dir.join(other), b"not a gallery item").unwrap();
        }
        let album = scan_filtered_with_recordings(tmp.path(), 7, 10, false, SortOrder::Name,
            MediaTab::Screenshots, None).unwrap().unwrap();
        let rows = build_steam_media_items(&album, "Fixture", 10, steam_album_window(album.names.len()), MediaTab::All);
        assert_eq!(rows.len(), 23);
        assert!(rows.iter().all(|r| r.cloud.is_none() && r.view.local_only));
        let owner = 76561197960265729;
        let mut entry = cloud_fixture(71, 10, owner);
        entry.title = "00z.jpg".to_owned();
        let shot = CloudShot::from_entry("fixture", owner, 10, &entry).unwrap();
        let cloud_id = shot.focus_id();
        let mut remote = rows[0].clone();
        remote.cloud = Some(shot);
        remote.thumb = None;
        remote.view.local_only = false;
        remote.modified = SystemTime::UNIX_EPOCH + Duration::from_secs(2);
        let mut local = rows[..2].to_vec();
        local[0].modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        local[1].modified = SystemTime::UNIX_EPOCH + Duration::from_secs(3);
        let local_first = album.tile_focus_id(0);
        let local_second = album.tile_focus_id(1);
        // The real scanned sources carry path + stamp identity, not their
        // mutable display ordinal. Sorting must preserve those identities.
        assert_ne!(local_first, steam_tile_id(0));
        assert_ne!(local_second, steam_tile_id(1));
        assert_ne!(local_first, local_second);
        assert_ne!(local_first, cloud_id);
        assert_ne!(local_second, cloud_id);
        assert_eq!((local[0].focus_id(), local[1].focus_id()), (local_first, local_second));
        for (sort, ids) in [(SortOrder::Newest, [local_second, cloud_id, local_first]),
            (SortOrder::Oldest, [local_first, cloud_id, local_second]),
            (SortOrder::Name, [local_first, cloud_id, local_second])] {
            let remote_only = std::slice::from_ref(&remote);
            let merged = ordered_steam_rows(&local, remote_only, Some(&album), sort);
            assert_eq!(merged.iter().map(|r| r.focus_id()).collect::<Vec<_>>(), ids);
            assert!(!merged[1].view.local_only && merged[1].thumb.is_none());
        }
        assert!(build_steam_media_items(&album, "Fixture", 10, steam_album_window(23), MediaTab::Clips).is_empty());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1354.0, 830.0));
        let grid = SteamGridWindow::new(screen, rows.len(), 1.0);
        let official = steam_skin_views::layout_media_grid_direct(screen, rows.len(), 1.0);
        let top = official[0].rect.top();
        let roomy = Rect::from_min_max(pos2(0.0, top), screen.max);
        assert!(grid.indices(roomy, 0.0, None).filter(|&i|
            grid.tile(i, 0.0).unwrap().rect.intersect(roomy).is_positive()).count() >= 16);
        for (i, tile) in official.iter().enumerate() {
            let projected = grid.tile(i, 0.0).unwrap();
            assert_eq!((projected.index, projected.row, projected.col), (i, i / 4, i % 4));
            assert!((projected.rect.min - tile.rect.min).length() < 0.01);
            assert!((projected.rect.max - tile.rect.max).length() < 0.01);
            assert!((projected.local_badge_rect.min - tile.local_badge_rect.min).length() < 0.01);
        }
        assert!(grid.tile(23, 0.0).is_none());
        assert_eq!(grid.jump(20, 300.0, true), Some(20));
        assert_eq!(grid.jump(19, 300.0, true), Some(22)); // partial final row
        assert_eq!(grid.jump(0, 300.0, false), Some(0));
        let small = Rect::from_min_size(pos2(0.0, top), vec2(screen.width(), grid.stride * 1.5));
        let height = official.last().unwrap().rect.bottom() - top;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut offset = 0.0;
        // Drive the same focus graph and clipped rectangle window used by page_steam,
        // not a page counter. The second Down reaches index 8 beyond the old cut.
        for (dir, expected) in [(None, 0), (Some(Dir::Down), 4), (Some(Dir::Down), 8),
            (Some(Dir::Down), 12), (Some(Dir::Down), 16), (Some(Dir::Down), 20), (Some(Dir::Up), 16)] {
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, dir, false);
                // Let the initial registration choose the first row; each
                // subsequent move must select its actual source identity.
                let actual = if dir.is_some() {
                    assert_eq!(focus.current, Some(rows[expected].focus_id()));
                    rows.iter().position(|row| Some(row.focus_id()) == focus.current).unwrap()
                } else { 0 };
                let rect = grid.tile(actual, 0.0).unwrap().rect;
                offset = steam_grid_scroll(offset, small.height(), height, 0.0, Some((rect.top() - top, rect.bottom() - top)));
                assert!(grid.tile(actual, offset).unwrap().rect.intersect(small).is_positive());
                for index in grid.indices(small, offset, Some(actual)) {
                    focus.item(ui, rows[index].focus_id(), grid.tile(index, offset).unwrap().rect, small, Place::Page);
                }
                focus.end(&[rows[0].focus_id()], rows[0].focus_id());
                assert_eq!(focus.current, Some(rows[expected].focus_id()));
            });
            textures.finish(&mut rendered);
        }
        assert!(offset > grid.stride * 2.0);
        let big = SteamGridWindow::new(screen, 10_000, 1.0);
        assert!(big.indices(small, big.stride * 1000.0, Some(0)).count() < 40);
        assert!(SteamGridWindow::new(screen, 0, 1.0).indices(small, 0.0, Some(0)).next().is_none());
    }

    #[test]
    fn steam_media_grid_scroll_reveals_and_clamps_without_fake_rows() {
        assert_eq!(steam_grid_scroll(0.0, 100.0, 240.0, 0.0, Some((160.0, 208.0))), 108.0);
        assert_eq!(steam_grid_scroll(0.0, 100.0, 240.0, 500.0, None), 140.0);
        assert_eq!(steam_grid_scroll(140.0, 100.0, 68.0, 0.0, None), 0.0);
        assert_eq!(steam_grid_scroll(f32::NAN, 0.0, 240.0, 0.0, None), 0.0);
        assert!(!can_choose_shared_source(0));
        assert!(can_choose_shared_source(730));
    }

    #[test]
    fn w52_media_grid_restores_original_after_reflow_and_replay_insert() {
        let area = Rect::from_min_size(pos2(20.0, 35.0), vec2(410.0, 270.0));
        let old = SteamGridWindow::new(area, 50, 1.0);
        let next = SteamGridWindow::new(area, 54, 1.5);
        assert_eq!((old.cols, next.cols), (4, 2));
        let original = PathBuf::from("one/same.mp4");
        let other = PathBuf::from("two/same.mp4");
        let stamp = FileStamp(1, 2, 3, 4, 5, (0, 0));
        let replacement = FileStamp(1, 12, 3, 4, 5, (0, 0));
        let index = media_asset_return_index(&original, stamp, 21, [
            (21, other.clone(), stamp), (32, original.clone(), stamp),
        ]).unwrap();
        assert_eq!(index, 32);
        let bounds = |grid: &SteamGridWindow, index| {
            let rect = grid.tile(index, 0.0).unwrap().rect;
            let top = grid.tile(0, 0.0).unwrap().rect.top();
            (rect.top() - top, rect.bottom() - top)
        };
        let view_before = 270.0;
        let view_after = 210.0;
        let saved_offset = bounds(&old, 21).0 - 0.25 * view_before;
        let fraction = (bounds(&old, 21).0 - saved_offset) / view_before;
        let reveal = bounds(&next, index);
        let content = bounds(&next, 53).1;
        let restored = steam_shelf_restore_offset(saved_offset, view_after, content, Some(reveal), Some(fraction));
        assert!((reveal.0 - restored - view_after * 0.25).abs() < 0.01);
        assert!(next.tile(index, restored).unwrap().rect.height() >= steam_skin_views::MIN_INTERACTIVE_HEIGHT);
        assert!(next.jump(index, view_after, true).unwrap() > index);
        assert_ne!(local_media_focus_id(&original, stamp), local_media_focus_id(&other, stamp));
        assert_eq!(media_asset_return_index(&original, stamp, 21, [
            (21, other, stamp), (32, original.clone(), replacement),
        ]), Some(21), "a replacement at the same path is never restored");
        assert_eq!(media_asset_return_index(&original, stamp, 21, [
            (32, original.clone(), replacement),
        ]), None);
    }

    fn synthetic_strip_row(name: &str, inode: u64, index: usize) -> SteamMediaRow {
        SteamMediaRow {
            cloud: None,
            thumb: Some(CardThumbKey {
                path: PathBuf::from(name),
                stamp: FileStamp(1, inode, 3, 4, 5, (0, 0)),
            }),
            recording_duration: Some("0:02".to_owned()),
            index,
            app_id: Some(42),
            modified: SystemTime::UNIX_EPOCH,
            view: MediaItemView {
                title: String::new(), game_name: String::new(), timestamp: String::new(),
                clip_duration: Some("0:02".to_owned()), local_only: true,
            },
        }
    }

    #[test]
    fn w52_media_strip_view_toggle_reflows_focused_recording_not_selected_first() {
        use super::steam_skin_views::MediaViewMode;
        use crate::bigpicture::focus::Focus;
        let first = synthetic_strip_row("fake/other.mp4", 12, 0);
        let clip = synthetic_strip_row("fake/clip.mp4", 13, 24);
        let focused = clip.focus_id();
        let mut focus = Focus::default();
        for (before, after) in [(MediaViewMode::Grid, MediaViewMode::List),
                                (MediaViewMode::List, MediaViewMode::Grid)] {
            let mut gallery = Gallery {
                view_mode: before, steam_grid_offset: 937.0,
                steam_overlay: Some(SteamMediaOverlay::Filter),
                focus_before_overlay: Some(focused),
                steam_shelf_focus_anchor: Some((focused, 0.25)), ..Default::default()
            };
            gallery.toggle_steam_shelf_view(&mut focus, 43);
            assert!(gallery.view_mode == after);
            assert_eq!(gallery.steam_grid_offset, 937.0);
            let return_pose = gallery.steam_shelf_return.take().unwrap();
            assert!(return_pose.live_for(43));
            assert!(!return_pose.live_for(44));
            let (target, pos, fraction) = return_pose.resolve(&[&first, &clip], false);
            assert_eq!((target, pos, fraction), (focused, Some(1), Some(0.25)));
            let screen = Rect::from_min_size(pos2(24.0, 50.0), vec2(480.0, 380.0));
            let item = Rect::from_min_size(pos2(24.0, 1580.0), vec2(230.0, 110.0));
            let visible = screen.shrink2(vec2(0.0, 50.0));
            let bounds = (item.top() - visible.top(), item.bottom() - visible.top());
            let offset = steam_shelf_restore_offset(gallery.steam_grid_offset, visible.height(),
                2600.0, Some(bounds), fraction);
            assert_eq!(steam_shelf_fraction(item.translate(vec2(0.0, -offset)), visible), Some(0.25));
        }
    }

    #[test]
    fn w52_media_strip_settle_never_gifts_a_to_replacement_or_first_tile() {
        use crate::bigpicture::focus::Focus;
        let original = synthetic_strip_row("fake/clip.mp4", 13, 2);
        let replacement = synthetic_strip_row("fake/clip.mp4", 99, 0);
        let neighbor = synthetic_strip_row("fake/neighbor.mp4", 14, 1);
        let request = MediaShelfReturn { tile: Some(original.focus_id()), fraction: Some(0.25), visit: Some(5) };
        assert_eq!(request.resolve(&[&neighbor, &original], false),
            (original.focus_id(), Some(1), Some(0.25)));
        assert_eq!(request.resolve(&[&original, &original], false).1, None, "duplicate identity is not a destination");
        let anchor = MediaAssetReturn {
            scope: (7, 42, PathBuf::from("fake")), login: 6, visit: 5,
            path: PathBuf::from("fake/clip.mp4"), stamp: original.thumb.as_ref().unwrap().stamp,
            index: 2, offset: 720.0, anchor_fraction: Some(0.25),
        };
        let safe = media_asset_return_index(&anchor.path, anchor.stamp, anchor.index,
            [&replacement, &neighbor].into_iter().enumerate().map(|(i, row)|
                (i, row.thumb.as_ref().unwrap().path.clone(), row.thumb.as_ref().unwrap().stamp)));
        assert_eq!(safe, Some(1));
        let mut gallery = Gallery::default();
        gallery.finish_steam_asset_return(anchor.clone(), Some(neighbor.focus_id()));
        assert_eq!(gallery.steam_shelf_return.unwrap().resolve(&[&replacement, &neighbor], false).0, neighbor.focus_id());
        gallery.finish_steam_asset_return(anchor, None);
        let pose = gallery.steam_shelf_return.unwrap();
        let neutral = super::super::super::steam_ui::chrome::top_search_id();
        assert_eq!(pose.resolve(&[], false), (neutral, None, None), "plain empty is not Retry");
        assert_eq!(pose.resolve(&[], true), (shot_focus_id(), None, None), "a visible Retry uses its own ID");
        assert_eq!(pose.resolve(&[&replacement], false), (neutral, None, None));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 440.0));
        let mut focus = Focus::default();
        focus.current = Some(replacement.focus_id());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true); // old A from the playback/seek batch
            gallery.apply_pending_focus(&mut focus);
            restore_focus(&mut focus, pose.resolve(&[&replacement], false).0);
            let r = Rect::from_min_size(pos2(24.0, 80.0), vec2(160.0, 100.0));
            let row = focus.item(ui, replacement.focus_id(), r, screen, Place::Page);
            let header = focus.item(ui, neutral, r.translate(vec2(200.0, -60.0)), screen, Place::Bar);
            assert!(!row.activated && !header.activated);
            focus.end(&[replacement.focus_id()], replacement.focus_id());
            assert_eq!(focus.current, Some(neutral));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_media_asset_return_keeps_prepared_options_opener_through_scaled_reflow() {
        let dir = tempfile::tempdir().unwrap();
        let a = FileStamp(1, 2, 1, 4, 5, (0, 0));
        let b = FileStamp(1, 3, 1, 4, 5, (0, 0));
        let mut album = w44_option_album(dir.path(), [a, b]);
        let inspected_before = album.tile_focus_id(0);
        let opener = album.tile_focus_id(1);
        album.at = 1;
        album.inspected = Some(b); // Options prepared the context-clicked row.
        let mut gallery = Gallery {
            album: Some(album), scope: Some((7, 42, dir.path().to_path_buf())),
            steam_grid_offset: 49.0, steam_shelf_anchor: Some((inspected_before, 0.1)),
            steam_shelf_focus_anchor: Some((opener, 0.25)), ..Default::default()
        };
        gallery.remember_asset_return(6, 5);
        let anchor = gallery.asset_return.take().unwrap();
        assert_eq!(anchor.stamp, b);
        assert_eq!(anchor.anchor_fraction, Some(0.25));
        gallery.finish_steam_asset_return(anchor, Some(opener));
        let mut target = synthetic_strip_row("fake/unused.mp4", 12, 1);
        target.thumb = Some(CardThumbKey {
            path: gallery.album.as_ref().unwrap().entry_path(1).unwrap(), stamp: b,
        });
        let mut rows = (0..12).map(|i|
            synthetic_strip_row(&format!("fake/new-{i}.mp4"), 37 + i as u64, i + 2)
        ).collect::<Vec<_>>();
        rows.push(target);
        let rows: Vec<_> = rows.iter().collect();
        let pose = gallery.steam_shelf_return.take().unwrap();
        let (tile, position, fraction) = pose.resolve(&rows, false);
        assert_eq!((tile, position), (opener, Some(12)));
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 420.0));
        let clip = Rect::from_min_size(pos2(0.0, 25.0), vec2(900.0, 395.0));
        let grid = SteamGridWindow::new(area, 32, 1.5);
        assert!(grid.cols > 1 && position.unwrap() / grid.cols > 0);
        let tile_rect = grid.tile(position.unwrap(), 0.0).unwrap().rect;
        for rect in [tile_rect, Rect::from_min_size(pos2(0.0, 1225.0), vec2(900.0, 175.0))] {
            let bounds = (rect.top() - clip.top(), rect.bottom() - clip.top());
            let offset = steam_shelf_restore_offset(49.0, clip.height(), bounds.1 + 500.0,
                Some(bounds), fraction);
            assert!(clip.contains_rect(rect.translate(vec2(0.0, -offset))));
            assert!((steam_shelf_fraction(rect.translate(vec2(0.0, -offset)), clip).unwrap() - 0.25).abs() < 0.01);
        }
    }

    #[test]
    fn w52_media_strip_player_return_supersedes_old_navigation_without_new_mutation() {
        let path = PathBuf::from("fake/original.mp4");
        let anchor = MediaAssetReturn {
            scope: (7, 42, PathBuf::from("fake")), login: 6, visit: 5,
            path: path.clone(), stamp: FileStamp(1, 13, 3, 4, 5, (0, 0)),
            index: 22, offset: 720.0, anchor_fraction: Some(0.25),
        };
        let (tx, rx) = oneshot::channel::<Reply>();
        let mut gallery = Gallery {
            asset_return: Some(anchor),
            pending: Some(rx), pending_passive_scan: true, pending_recording_focus: true,
            pending_focus_clip: Some(PathBuf::from("fake/legacy-save.mp4")), trim_focus_job: Some(11),
            focus_after_delete: true, select_index: Some(0), ..Default::default()
        };
        assert!(gallery.schedule_player_asset_return());
        assert!(tx.is_closed() && gallery.asset_return_pending && gallery.refresh);
        assert_eq!(gallery.asset_return.as_ref().map(|w| w.path.as_path()), Some(path.as_path()));
        assert!(gallery.pending_focus_clip.is_none() && gallery.trim_focus_job.is_none());
        assert!(!gallery.focus_after_delete && !gallery.pending_passive_scan && !gallery.pending_recording_focus);
        assert!(gallery.select_index.is_none() && gallery.confirm.is_none() && gallery.trim.is_none());
        assert!(!gallery.selection_ready(true) && !gallery.can_follow_recording_arrival());
    }

    #[test]
    fn w52_media_grid_drains_held_contact_across_projection_change() {
        let mut fenced = false;
        assert!(!steam_shelf_input_fence(&mut fenced, false, true)); // legitimate down
        assert!(steam_shelf_input_fence(&mut fenced, true, true));  // reorder while held
        assert!(steam_shelf_input_fence(&mut fenced, false, true)); // stable release frame
        assert!(steam_shelf_input_fence(&mut fenced, false, false)); // neutral pass
        assert!(!steam_shelf_input_fence(&mut fenced, false, true)); // independent tap
    }

    #[test]
    fn media_provider_missing_last_file_stays_unavailable_not_empty() {
        let root = tempfile::tempdir().unwrap();
        let path = location(root.path(), 42, 730).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        let file = path.join("synthetic.png");
        std::fs::write(&file, b"synthetic test file").unwrap();
        let mut album = scan_filtered_with_recordings(
            root.path(), 42, 730, false, SortOrder::Name, MediaTab::All, None,
        ).unwrap().unwrap();
        assert_eq!(album.names.len(), 1);
        let mut unbound = album.clone();
        unbound.sources.clear();
        assert!(build_steam_media_items(&unbound, "Fixture", 730, page_window(0, 1, PAGE_SIZE), MediaTab::All).is_empty());
        std::fs::remove_file(file).unwrap();
        assert!(matches!(album.load_current_with(|_, _| panic!("no thumbnail")), Some(Err(ShotError::Missing))));
        assert!(album.names.is_empty());
        assert!(album.selected_id.is_none() && album.inspected.is_none());
        assert_eq!(steam_media_empty_message(MediaTab::All, false, false, Some(ShotError::Missing)),
            t!("This screenshot file is missing or unreadable."));
        assert_eq!(steam_media_empty_message(MediaTab::Clips, false, false, None), t!("No results"));
    }

    #[test]
    fn media_actions_wait_for_the_current_query_and_never_use_an_old_scope() {
        let mut gallery = Gallery::default();
        assert!(!gallery.selection_ready(false));
        assert!(gallery.selection_ready(true));
        let (_tx, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        assert!(!gallery.selection_ready(true));
        gallery.pending = None;
        gallery.filter_dropdown_open = true;
        assert!(!gallery.selection_ready(true));
    }

    #[test]
    fn w43_media_black_loading_field_is_scoped_and_does_not_replace_empty_or_errors() {
        assert!(use_steam_media_loading_grid(true, true, false, None));
        assert!(!use_steam_media_loading_grid(false, true, false, None));
        assert!(!use_steam_media_loading_grid(true, false, false, None));
        assert!(!use_steam_media_loading_grid(true, true, true, None));
        for error in [ShotError::Missing, ShotError::Corrupt] {
            assert!(!use_steam_media_loading_grid(true, true, false, Some(error)));
        }
    }

    #[test]
    fn steam_3col_16_9_gallery_geometry_and_local_only_badge_invariants() {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        assert!(is_steam_skin(&ctx));
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault);
        });
        assert!(!is_steam_skin(&ctx));

        let stage = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 620.0));
        let layout = layout_steam_media_stage(stage, 7, 0.92);
        assert_eq!(layout.tiles.len(), 7);
        assert!(
            layout.filter_pill_rect.height() >= MIN_MEDIA_ACTION_PILL_HEIGHT,
            "filter pill height {} < 42px",
            layout.filter_pill_rect.height()
        );
        assert!(layout.header_rect.bottom() <= layout.grid_rect.top() + 1e-2);
        for (idx, tile) in layout.tiles.iter().enumerate() {
            assert_eq!(steam_skin_views::MEDIA_GRID_COLUMNS, 4);
            assert_eq!(tile.row, idx / steam_skin_views::MEDIA_GRID_COLUMNS);
            assert_eq!(tile.col, idx % steam_skin_views::MEDIA_GRID_COLUMNS);
            let aspect = tile.rect.width() / tile.rect.height();
            assert!(
                (aspect - steam_skin_views::MEDIA_TILE_ASPECT).abs() < 1e-3,
                "tile {idx} expected 316.5:176 aspect, got {aspect}"
            );
            assert!(tile.local_badge_rect.min.x >= tile.rect.min.x - 1e-2);
            assert!(tile.local_badge_rect.max.x <= tile.rect.max.x + 1e-2);
            assert!(tile.local_badge_rect.min.y >= tile.rect.min.y - 1e-2);
            assert!(tile.local_badge_rect.max.y <= tile.rect.max.y + 1e-2);
        }
        assert_eq!(LOCAL_ONLY_BADGE_TEXT, "仅本地");

        // Verify local::media_manager integration enforces local_only == true and blocks unconfirmed upload.
        let root = std::env::temp_dir().join(format!("aurora-bp-media-steam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir_path = location(&root, 42, 730).unwrap();
        std::fs::create_dir_all(&dir_path).unwrap();
        let shot_path = dir_path.join("20261217120000_1.png");
        std::fs::write(&shot_path, b"fake-png-data").unwrap();

        let mut album = scan(&root, 42, 730, false, SortOrder::Newest).unwrap().unwrap();
        let meta = std::fs::symlink_metadata(&shot_path).unwrap();
        album.inspected = stamp(&meta);
        let items = build_steam_media_items(&album, "Counter-Strike 2", 730, page_window(0, 1, PAGE_SIZE), MediaTab::All);
        assert_eq!(items.len(), 1);
        assert!(items[0].view.local_only);
        assert_eq!(items[0].view.game_name, "Counter-Strike 2");
        assert!(validated_share_copy_path(&album).is_some());
        assert!(matches!(
            local::media_manager::prepare_share_media(
                std::slice::from_ref(&album.path),
                &shot_path,
                ShareMediaAction::ExplicitUploadRequiresConsent { confirmed: false },
            ),
            Err(local::media_manager::MediaError::UploadConsentRequired)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }


    #[test]
    fn w09_trim_key_binds_source_range_and_half_open_review() {
        let dir=tempfile::tempdir().unwrap();
        let source=dir.path().join("aurora_clip_42_100.mp4");
        std::fs::write(&source,synthetic_movie(20)).unwrap();
        let visible=entry_stamp(source.file_name().unwrap(),&std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let mut trim=TrimModalState::open_bound(source.clone(),"Synthetic".into(),1024,20_000,clip_trim_action_id(),visible).unwrap();
        let first=trim.review_key().unwrap();
        assert!(first.current());assert_eq!(first.bounds_ms(),(0,20000));
        trim.reviewed=true;trim.step_start(5_000);
        assert!(!trim.reviewed);assert_ne!(first,trim.review_key().unwrap());
        let current=trim.review_key().unwrap();
        assert_eq!(current.bounds_ms(),(5000,20000));
        assert!(!exact_review_ready(None,&current));
        assert!(pinned_trim_source(&current).is_ok());
        std::fs::write(&source,synthetic_movie(10)).unwrap();
        assert!(!current.current());
        assert!(pinned_trim_source(&current).is_err());
        assert!(TrimModalState::open_bound(source,"Synthetic".into(),1024,20_000,clip_trim_action_id(),visible).is_none());
    }

    #[test]
    fn w09_trim_actual_seek_command_is_single_frame_no_audio_or_path() {
        let input=tempfile::tempfile().unwrap();
        let output=tempfile::tempfile().unwrap();
        let cmd=trim_seek_command(Path::new("/not-run/ffmpeg"),input,149,output);
        let argv=cmd.get_args().map(|a|a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert!(argv.windows(2).any(|a|a[0]=="-vf" && a[1].starts_with("trim=start_frame=149:end_frame=150,")));
        assert!(argv.windows(2).any(|a|a==["-i","/proc/self/fd/0"]));
        assert!(argv.windows(2).any(|a|a==["-map","0:v:0"]));
        assert!(argv.windows(2).any(|a|a==["-frames:v","1"]));
        assert!(argv.iter().any(|a|a=="-an"));
        assert!(!argv.iter().any(|a|a=="-ss"));
        assert!(argv.windows(2).any(|a|a==["-protocol_whitelist","file"]));
    }

    #[cfg(target_os="linux")]
    #[test]
    #[ignore = "Requires local FFmpeg in the isolated synthetic-only media harness; no device, input media or network"]
    fn w09_trim_real_seek_red_then_blue_fixture() {
        let ffmpeg=recording::ffmpeg_binary().expect("FFmpeg is required for this synthetic test");
        let dir=tempfile::tempdir().unwrap();let source=dir.path().join("aurora_clip_42_100.mp4");
        let ok=recording::media_command(&ffmpeg).args(["-nostdin","-hide_banner","-loglevel","error",
            "-f","lavfi","-i","color=c=red:size=160x90:rate=10:d=2",
            "-f","lavfi","-i","color=c=blue:size=160x90:rate=10:d=2",
            "-filter_complex","[0:v][1:v]concat=n=2:v=1:a=0[out]","-map","[out]","-an","-c:v","mpeg4","-y"])
            .arg(&source).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()).status().unwrap();
        assert!(ok.success());
        let key=TrimReviewKey{source:source.clone(),stamp:recording::TrimSourceStamp::read(&source).unwrap(),
            range:ClipTrimRangeMs{start_ms:0,end_ms:4_000},total:4_000,header_ms:4_000};
        let cancel=AtomicBool::new(false);
        let [(a,start),(b,end)]=recording::trim_preview_endpoints(&pinned_trim_source(&key).unwrap(),
            key.range,&||true).expect("decoded presentation bounds");
        assert_eq!((start,end),(0,3_900_000));
        let red=seek_trim_frame(&key,&ffmpeg,a,&cancel).unwrap();
        let blue=seek_trim_frame(&key,&ffmpeg,b,&cancel).unwrap();
        let center=|im:&egui::ColorImage|im.pixels[(im.size[1]/2)*im.size[0]+im.size[0]/2];
        let r=center(&red);let b=center(&blue);
        assert!(r.r()>150&&r.b()<80);assert!(b.b()>150&&b.r()<80);
        // Same pinned 4 s source but an owned publication ending at 1.957 s:
        // its final millisecond must still decode red, not the physical blue tail.
        let limited=TrimReviewKey { range:ClipTrimRangeMs{start_ms:1_956,end_ms:1_957},
            total:1_957,..key.clone() };
        let ends=recording::trim_preview_endpoints(&pinned_trim_source(&limited).unwrap(),
            limited.range,&||true).unwrap();
        assert_eq!(ends,[(19,1_900_000);2]);
        let last=center(&seek_trim_frame(&limited,&ffmpeg,ends[1].0,&cancel).unwrap());
        assert!(last.r()>150&&last.b()<80);
        cancel.store(true,Ordering::Release);
        assert!(seek_trim_frame(&key,&ffmpeg,a,&cancel).is_err());
    }

    #[test]
    fn w09_media_receipts_do_not_consume_or_cross_owner_or_job() {
        fn receipt(owner:u64,game:u32,session:u64,job:u64,ok:bool)->recording::RecordingSaveReceipt{
            let path=PathBuf::from(format!("/fixture/aurora_clip_{game}_100.mp4"));
            recording::RecordingSaveReceipt {
                job_id:job,scope:Some(recording::RecordingScope{account:owner,app_id:game,session,output:"fixture-output".into()}),
                requested_app_id:Some(game),expected_path:Some(path.clone()),
                result:if ok{Ok(path)}else{Err("synthetic failure")},
                duration_ms:if ok{Some(1000)}else{None},recovery_path:None,
            }
        }
        let mut g=Gallery{scope:Some((7,42,PathBuf::from("/fixture"))),..Default::default()};
        let first=receipt(7,42,100,10,true);
        g.observe_recording_receipts(7,42,&[first.clone()]);
        assert!(!g.refresh); // initial scan already covers existing files
        let foreign=receipt(8,42,100,11,true);
        let other_game=receipt(7,77,100,12,true);
        let fail=receipt(7,42,100,13,false);
        g.observe_recording_receipts(7,42,&[first.clone(),foreign,other_game,fail.clone()]);
        assert!(!g.refresh);assert!(g.pending_focus_clip.is_none());
        let later=receipt(7,42,101,14,true); // a different completed capture generation
        let history=[later.clone(),fail,first,later];
        g.observe_recording_receipts(7,42,&history);assert!(g.refresh);
        assert!(g.pending_focus_clip.is_none());
        g.refresh=false;g.observe_recording_receipts(7,42,&history);assert!(!g.refresh);
        assert_eq!(history.len(),4); // non-consuming, reverse completion order preserved
    }

    #[test]
    fn m24i_recording_arrival_refresh_cannot_retarget_a_media_return_or_confirm() {
        let scope = recording::RecordingScope {
            account: 7, app_id: 42, session: 3, output: "fixture-output".into(),
        };
        let path: PathBuf = if cfg!(windows) { r"C:\fixture\aurora_clip_42_100.mp4" } else { "/fixture/aurora_clip_42_100.mp4" }.into();
        let receipt = recording::RecordingSaveReceipt {
            job_id: 4, scope: Some(scope), requested_app_id: Some(42),
            expected_path: Some(path.clone()), result: Ok(path), duration_ms: Some(1_000),
            recovery_path: None,
        };
        for (explicit_gesture, child_return, may_follow) in
            [(true, false, false), (false, true, false), (false, false, true)]
        {
            let mut gallery = Gallery {
                scope: Some((7, 42, "/fixture".into())),
                ..Default::default()
            };
            assert!(gallery.observe_recording_receipts(7, 42, &[]).is_none());
            let arrival = gallery.observe_recording_receipts(7, 42, std::slice::from_ref(&receipt));
            assert!(arrival.is_some() && gallery.refresh);
            gallery.stage_recording_arrival(arrival, explicit_gesture, child_return);
            assert_eq!(gallery.recording_arrival.is_some(), may_follow);
            assert!(gallery.refresh, "publication remains available in the real index");
            assert!(gallery.observe_recording_receipts(7, 42, std::slice::from_ref(&receipt)).is_none(),
                "a suppressed autofocus request never replays when input ownership changes");
        }
    }

    #[test]
    fn w49_recording_revision_retires_passive_scan_but_not_an_input_owned_scan() {
        let root = PathBuf::from("/fixture");
        let mut gallery = Gallery { scope: Some((7, 42, root.clone())), scope_login_epoch: 5,
            recording_revision: 1, ..Default::default() };
        assert!(gallery.matches_login(7, 42, &root, 5));
        assert!(!gallery.matches_login(7, 42, &root, 6));
        assert!(!gallery.matches_login(8, 42, &root, 5));
        let (stale, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        gallery.pending_passive_scan = true;
        assert!(gallery.observe_recording_revision(2));
        assert!(gallery.refresh && gallery.pending.is_none() && stale.is_closed());
        assert!(!gallery.observe_recording_revision(2));

        let (user_owned, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        assert!(gallery.observe_recording_revision(3));
        assert!(!user_owned.is_closed());
        assert!(!gallery.can_follow_recording_arrival());
        gallery.reset_for_scope_change(&mut Default::default());
        assert!(gallery.album.is_none() && gallery.texture.is_none() && user_owned.is_closed());

        let (autofocus, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        gallery.pending_passive_scan = true;
        gallery.pending_recording_focus = true;
        gallery.cancel_recording_focus();
        assert!(gallery.refresh && autofocus.is_closed());
    }

    #[test]
    fn w49_real_replay_result_may_differ_from_provisional_mp4_name() {
        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 3, output: "fixture".into() };
        let path = PathBuf::from("/fixture/aurora_replay_42_100.mkv");
        let receipt = recording::RecordingSaveReceipt {
            scope: Some(scope), job_id: 7, requested_app_id: Some(42),
            expected_path: Some(path.with_extension("mp4")), result: Ok(path.clone()),
            duration_ms: Some(30_000), recovery_path: None,
        };
        let mut gallery = Gallery { scope: Some((7, 42, PathBuf::from("/fixture"))), ..Default::default() };
        assert!(gallery.observe_recording_receipts(7, 42, &[]).is_none());
        let arrival = gallery.observe_recording_receipts(7, 42, std::slice::from_ref(&receipt)).unwrap();
        assert_eq!(arrival.path, path);
        assert!(gallery.refresh);
        assert!(gallery.observe_recording_receipts(7, 42, std::slice::from_ref(&receipt)).is_none());
        assert!(RecordingArrival::from_receipt(8, 42, &receipt).is_none());
        assert!(RecordingArrival::from_receipt(7, 43, &receipt).is_none());
        let failed = recording::RecordingSaveReceipt {
            result: Err("fixture publish failed"), recovery_path: Some(path), ..receipt
        };
        assert!(RecordingArrival::from_receipt(7, 42, &failed).is_none());
    }

    #[test]
    fn w49_arrival_selects_only_exact_indexed_row_and_never_same_basename() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let steam = root.join("steam");
        let primary = location(&steam, 7, 42).unwrap();
        let rec = root.join("recordings");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&rec).unwrap();
        let name = "aurora_clip_42_100.mp4";
        let same_name = primary.join(name);
        let saved = rec.join(name);
        let failed = rec.join("aurora_replay_42_200.mkv");
        std::fs::write(&same_name, synthetic_movie(2)).unwrap();
        std::fs::write(&saved, synthetic_movie(3)).unwrap();
        std::fs::write(&failed, synthetic_movie(4)).unwrap();
        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 3, output: "fixture".into() };
        recording::persist_fixture_recording_asset(&rec, &scope, 10, &saved, 3000).unwrap();
        let assets = recording::owned_recording_assets(&rec, 7);
        let mut album = scan_filtered_impl(&steam, 7, 42, false, SortOrder::Name,
            MediaTab::Clips, Some(&rec), Some(&assets)).unwrap().unwrap();
        assert_eq!(album.names.len(), 2); // two equal names, no unindexed failure row
        let primary_at = album.sources.iter().position(|s| *s == EntrySource::Primary).unwrap();
        album.at = primary_at;
        let arrival = RecordingArrival { scope, job_id: 10, path: saved.clone(), duration_ms: 3000 };
        let wrong_job = RecordingArrival { job_id: 11, ..arrival.clone() };
        assert!(wrong_job.load_into(&mut album, || true, |_, _| None).is_none());
        assert_eq!(album.entry_path(album.at), Some(same_name.clone()));
        assert!(arrival.load_into(&mut album, || true, |_, _| None).is_some_and(|image| image.is_none()));
        assert_eq!(album.current_local_path(), Some(saved.clone()));
        assert!(album.inspected.is_some());
        let proof = assets.get(&saved).unwrap();
        let mut wrong_proof = proof.clone();
        wrong_proof.sha256 = "different fixture digest".into();
        album.at = primary_at;
        assert!(arrival.load_into_verified(&mut album, Some(&wrong_proof), || true,
            |_, _| panic!("wrong original publication opened")).is_none());
        assert_eq!(album.entry_path(album.at), Some(same_name.clone()));
        assert!(arrival.load_into_verified(&mut album, Some(proof), || true, |_, _| None).is_some());
        assert_eq!(album.current_local_path(), Some(saved.clone()));
        album.at = primary_at;
        std::fs::write(&saved, synthetic_movie(9)).unwrap();
        assert!(arrival.load_into(&mut album, || true, |_, _| panic!("replaced source opened")).is_none());
        assert_eq!(album.entry_path(album.at), Some(same_name));
    }

    #[test]
    fn ui_w13_recordings_without_owner_receipt_are_invisible(){
        let dir=tempfile::tempdir().unwrap();let rec=dir.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        std::fs::write(rec.join("aurora_clip_42_100.mp4"),synthetic_movie(7)).unwrap();
        for owner in [7,8] {
            let assets=recording::owned_recording_assets(&rec,owner);
            assert!(scan_filtered_impl(&dir.path().join("steam"),owner,42,false,SortOrder::Name,
                MediaTab::Clips,Some(&rec),Some(&assets)).unwrap().is_none());
        }
    }
    fn w18_trim_fixture(dir: &Path) -> (RecordingTrimJobs, oneshot::Sender<TrimTerminal>) {
        let source = dir.join("aurora_clip_42_100.mp4");
        std::fs::write(&source, synthetic_movie(9)).unwrap();
        let stamp = recording::TrimSourceStamp::read(&source).unwrap();
        let mut draft = TrimModalState::open(source, "Synthetic recording".into(), 100, 20_000, steam_tile_id(5)).unwrap();
        draft.source_stamp = Some(stamp);
        draft.step_start(5_000);
        draft.step_end(-5_000);
        draft.reviewed = true;
        let job = TrimJob { key: draft.review_key().unwrap(), root: dir.to_owned(), job_id: 1, trace: Arc::default() };
        let (tx, rx) = oneshot::channel();
        let origin = TrimVisit { owner: 7, login_epoch: 99, uid: recording_trim_uid(),
            steam_root: dir.to_owned(), view_game: 42, page_epoch: 3 };
        let pending = PendingRecordingTrim { origin, draft, job,
            permit: Some(recording::PublicationPermit::new()), cancelled: Arc::new(AtomicBool::new(false)),
            login_lost: false, reconciling: false, rx, wake: egui::Context::default() };
        (RecordingTrimJobs { pending: Some(pending), unconfirmed: Vec::new() }, tx)
    }

    #[test]
    fn w12_trim_terminal_survives_navigation_but_not_owner_switch() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 99;
        for link in [client::Link::Online, client::Link::Offline, client::Link::Reconnecting { attempt: 1, retry_in: 5 }] {
            state.link = link;
            assert_eq!(local_trim_account(&state, false), Some(7));
            assert_eq!(local_trim_account(&state, true), None);
        }
        state.phase = client::state::Phase::LoggedOut;
        assert_eq!(local_trim_account(&state, false), None);
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 0;
        assert_eq!(local_trim_account(&state, false), None);
        state.launch_epoch = 99;
        state.steam_id = 0;
        assert_eq!(local_trim_account(&state, false), None);
        let dir = tempfile::tempdir().unwrap();
        let (mut root, tx) = w18_trim_fixture(dir.path());
        Gallery::default().reset_for_scope_change(&mut Default::default());
        assert!(root.is_pending());
        assert!(tx.send(TrimTerminal::Failed("synthetic terminal")).is_ok());
        let (job, result) = root.take_terminal(Some(7), 99, dir.path()).unwrap();
        assert_eq!(job.origin.view_game, 42);
        assert!(matches!(result, TrimTerminal::Failed("synthetic terminal")));
        assert!(root.take_terminal(Some(7), 99, dir.path()).is_none());
        let (mut relogin, late) = w18_trim_fixture(dir.path());
        assert!(relogin.take_terminal(Some(7), 100, dir.path()).is_none());
        assert!(late.send(TrimTerminal::Failed("old login generation")).is_ok());
        assert!(relogin.take_terminal(Some(7), 99, dir.path()).is_none());
        let (mut root, tx) = w18_trim_fixture(dir.path());
        assert!(root.take_terminal(Some(8), 99, dir.path()).is_none());
        assert!(tx.send(TrimTerminal::Failed("old owner")).is_ok());
        assert!(root.take_terminal(Some(7), 99, dir.path()).is_none());
        assert!(!root.is_pending());
    }

    #[test]
    fn w18_trim_definite_failure_restores_range_without_reusing_review_or_focus() {
        let dir = tempfile::tempdir().unwrap();
        let (mut root, tx) = w18_trim_fixture(dir.path());
        assert!(tx.send(TrimTerminal::Failed("synthetic disk failure")).is_ok());
        let (pending, outcome) = root.take_terminal(Some(7), 99, dir.path()).unwrap();
        let key = &pending.job.key;
        let view = &pending.origin;
        assert!(view.shows_source(&Page::Media(42), 3, Some(&key.source), key));
        assert!(!view.shows_source(&Page::Shots(42, 0), 3, Some(&key.source), key));
        assert!(!view.shows_source(&Page::Media(42), 4, Some(&key.source), key));
        assert!(!view.shows_source(&Page::Media(41), 3, Some(&key.source), key));
        assert!(!view.shows_source(&Page::Media(42), 3, Some(&dir.path().join("different.mp4")), key));
        assert!(!view.same_login(Some(7), 99, &dir.path().join("other-steam-root")));

        let TrimTerminal::Failed(message) = outcome else { panic!("expected a recoverable failure"); };
        let draft = trim_draft_for_retry(pending.draft, key).unwrap();
        assert_eq!(draft.total_duration_ms, 20_000);
        assert_eq!((draft.range.start_ms, draft.range.end_ms), (5_000, 15_000));
        assert!(!draft.reviewed);
        let mut gallery = Gallery::default();
        let mut focus = Default::default();
        gallery.begin_trim(&mut focus, draft);
        gallery.trim_review = Some(TrimReview::Failed { key: key.clone(), message });
        assert_eq!(focus.current, Some(trim_cancel_id()));
        assert!(!exact_review_ready(gallery.trim_review.as_ref(), key));
        gallery.cancel_trim(&mut focus);
        assert_eq!(focus.current, Some(steam_tile_id(5)));
        assert!(gallery.trim_review.is_none());

        // Change the complete source stamp, not just the presentation index.
        std::fs::write(&key.source, b"a different source and length").unwrap();
        assert!(!view.shows_source(&Page::Media(42), 3, Some(&key.source), key));
    }

    #[test]
    fn w18_trim_late_verified_terminal_does_not_target_another_visit() {
        let dir = tempfile::tempdir().unwrap();
        let (mut root, tx) = w18_trim_fixture(dir.path());
        let pending = root.pending.as_ref().unwrap();
        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 6, output: "synthetic".into() };
        pending.job.trace.scope.set(scope.clone()).unwrap();
        let path = dir.path().join("aurora_clip_42_100_trim_5_15.mp4");
        std::fs::write(&path, synthetic_movie(10)).unwrap();
        let done = VerifiedTrimCompletion {
            key: pending.job.key.clone(), duration_ms: pending.job.key.range.duration_ms(),
            published: recording::TrimSourceStamp::read(&path).unwrap(), path: path.clone(),
            scope, job_id: pending.job.job_id, tagged_app: 42,
        };
        assert!(done.matches_selection(&pending.job.key));
        // Inject only at the verified-worker boundary. This is not a fixture
        // receipt or a claim that the synthetic file was actually published.
        assert!(tx.send(TrimTerminal::Saved(done)).is_ok());
        let (pending, result) = root.take_terminal(Some(7), 99, dir.path()).unwrap();
        assert!(matches!(result, TrimTerminal::Saved(done) if done.path == path));
        let key = &pending.job.key;
        assert!(!pending.origin.shows_source(&Page::Media(42), 4, Some(&key.source), key));
        assert!(!pending.origin.shows_source(&Page::Shots(42, 0), 3, Some(&key.source), key));
        assert!(root.take_terminal(Some(7), 99, dir.path()).is_none());
    }

    #[test]
    fn w53_cancelled_trim_saved_receipt_retires_only_its_original_job_and_login() {
        let dir = tempfile::tempdir().unwrap();
        // Inject a known worker result at the same boundary as w18; no real recording or export.
        for (owner, epoch, root_changed) in [(7, 99, false), (8, 99, false), (7, 100, false), (7, 99, true)] {
            let (mut jobs, tx) = w18_trim_fixture(dir.path());
            let pending = jobs.pending.take().unwrap();
            let scope = recording::RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture".into() };
            pending.job.trace.scope.set(scope.clone()).unwrap();
            jobs.retain_unconfirmed(&pending);
            let saved = VerifiedTrimCompletion {
                key: pending.job.key.clone(), duration_ms: pending.job.key.range.duration_ms(),
                published: pending.job.key.stamp, path: dir.path().join("synthetic-result.mp4"),
                scope, job_id: pending.job.job_id, tagged_app: 42,
            };
            jobs.pending = Some(pending);
            jobs.invalidate();
            let other = dir.path().join("another-root");
            let observed = if root_changed { other.as_path() } else { dir.path() };
            assert!(jobs.take_terminal(Some(owner), epoch, observed).is_none()); // empty receiver
            assert!(tx.send(TrimTerminal::Saved(saved)).is_ok());
            let drained = jobs.take_terminal(Some(7), 99, dir.path());
            if (owner, epoch, root_changed) == (7, 99, false) {
                let (pending, TrimTerminal::Saved(mut done)) = drained.unwrap() else { panic!("missing saved receipt") };
                done.job_id += 1;
                assert!(!jobs.accept_publication(&pending, &done));
                assert_eq!(jobs.unconfirmed.len(), 1);
                done.job_id -= 1;
                assert!(jobs.accept_publication(&pending, &done));
                assert!(jobs.unconfirmed.is_empty());
                let mut gallery = Gallery { scope: Some((7, 42, dir.path().to_owned())),
                    scope_login_epoch: 99, tab: MediaTab::Clips, ..Default::default() };
                gallery.note_offline_trim(&pending.origin, 43);
                assert!(!gallery.refresh);
                gallery.note_offline_trim(&pending.origin, 42);
                assert!(gallery.refresh && gallery.pending_focus_clip.is_none());
            } else {
                assert!(drained.is_none()); // no late notification/reveal even after returning to old tuple
                assert!(jobs.unconfirmed.is_empty()); // the old, verified job does not block a future export
            }
            assert!(!jobs.is_pending());
        }
    }

    #[test]
    fn w18_trim_closed_channel_is_not_a_failed_or_saved_publication() {
        let dir = tempfile::tempdir().unwrap();
        let (mut root, tx) = w18_trim_fixture(dir.path());
        drop(tx);
        let (pending, outcome) = root.take_terminal(Some(7), 99, dir.path()).unwrap();
        assert!(matches!(outcome, TrimTerminal::WorkerClosed));
        let key = &pending.job.key;
        root.retain_unconfirmed(&pending);
        assert!(root.unconfirmed_for(7, key).is_none());

        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 6, output: "synthetic".into() };
        pending.job.trace.scope.set(scope.clone()).unwrap();
        root.retain_unconfirmed(&pending);
        root.retain_unconfirmed(&pending);
        assert_eq!(root.unconfirmed.len(), 1);
        assert_eq!(root.unconfirmed_for(7, key).unwrap().job.job_id, pending.job.job_id);
        assert!(root.unconfirmed_for(8, key).is_none());
        let mut other = key.clone();
        other.range.end_ms += 1;
        assert!(root.unconfirmed_for(7, &other).is_none());

        // The exact terminal recheck never treats a guessed output filename as
        // proof, even when that file contains a structurally valid movie.
        let output = dir.path().join("aurora_clip_42_100_trim_5_15.mp4");
        std::fs::write(&output, synthetic_movie(10)).unwrap();
        assert!(verify_trim_output(&pending.job, &scope, output, 42, &pending.cancelled).is_err());

        let (mut cancelled, closed) = w18_trim_fixture(dir.path());
        cancelled.pending.as_ref().unwrap().job.trace.scope.set(scope).unwrap();
        cancelled.invalidate();
        drop(closed);
        assert!(cancelled.take_terminal(Some(7), 99, dir.path()).is_none());
        assert_eq!(cancelled.unconfirmed.len(), 1); // a closed channel never clears the reservation
    }

    #[test]
    fn m27e_trim_terminal_owns_measured_subsecond_duration_and_exact_source_interval() {
        let dir = tempfile::tempdir().unwrap();
        let (root, _tx) = w18_trim_fixture(dir.path());
        let pending = root.pending.as_ref().unwrap();
        let mut key = pending.job.key.clone();
        // The original timeline may have a nonzero trim start and the final
        // segment may be less than one second. Keep integral milliseconds.
        key.total = 29_973;
        key.header_ms = 30_000;
        key.range = ClipTrimRangeMs { start_ms: 29_850, end_ms: 29_973 };
        assert!(trim_output_duration_matches(&key, 123));
        let other = dir.path().join("synthetic-stamp-only");
        std::fs::write(&other, b"fake replacement identity").unwrap();
        let other_stamp = recording::TrimSourceStamp::read(&other).unwrap();
        assert_ne!(key.stamp, other_stamp);
        assert!(trim_publication_matches(&key, key.stamp, key.stamp, 123));
        assert!(!trim_publication_matches(&key, key.stamp, other_stamp, 123));
        for wrong in [0, 1, 122, 124, 150, 1_000, 30_000] {
            assert!(!trim_publication_matches(&key, key.stamp, key.stamp, wrong));
        }
        let mut invalid = key.clone();
        invalid.range.end_ms = 30_000;
        assert!(!trim_output_duration_matches(&invalid, 150));
        invalid = key.clone();
        invalid.header_ms = key.total - 1;
        assert!(!trim_output_duration_matches(&invalid, 123));

        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 6, output: "synthetic".into() };
        let mut done = VerifiedTrimCompletion {
            key: key.clone(), duration_ms: 123, path: dir.path().join("synthetic-output.mp4"),
            published: key.stamp, scope, job_id: pending.job.job_id, tagged_app: 42,
        };
        // A fake worker at the existing verified-worker boundary cannot
        // make a result from another range, source or measured duration
        // update this visit. No encoder or real recording is invoked.
        assert!(done.matches_selection(&key));
        let mut stale = key.clone();
        stale.range = ClipTrimRangeMs { start_ms: 29_849, end_ms: 29_972 };
        assert_eq!(stale.range.duration_ms(), key.range.duration_ms());
        assert!(!done.matches_selection(&stale));
        stale = key.clone();
        stale.source = dir.path().join("replacement-replay.mp4");
        assert!(!done.matches_selection(&stale));
        stale = key.clone();
        stale.stamp = other_stamp;
        assert!(!done.matches_selection(&stale));
        stale = key.clone();
        stale.total += 1;
        assert!(!done.matches_selection(&stale));
        done.duration_ms = 122;
        assert!(!done.matches_selection(&key));
        done.duration_ms = 123;
        assert!(done.matches_selection(&key));
    }

    #[test]
    fn w22_trim_job_reentry_binds_old_range_job_and_fresh_visit() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("aurora_clip_42_100.mp4");
        std::fs::write(&source, synthetic_movie(20)).unwrap();
        let total = local::media_manager::clip_trim_limit_ms(&mut File::open(&source).unwrap()).unwrap();
        assert_eq!(total, 20_000);
        let stamp = recording::TrimSourceStamp::read(&source).unwrap();
        let visible = entry_stamp(source.file_name().unwrap(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let reopened = TrimModalState::open_bound(source.clone(), "Synthetic".into(), 120, total,
            clip_trim_action_id(), visible).unwrap();
        let key = reopened.review_key().unwrap();
        assert_eq!(key.range, ClipTrimRangeMs::checked(0, 20_000, 20_000).unwrap());
        let prior = TrimVisit { owner: 7, login_epoch: 35, uid: recording_trim_uid(),
            steam_root: dir.path().to_owned(), view_game: 42, page_epoch: 1 };
        let fresh = TrimVisit { page_epoch: 2, ..prior.clone() };
        assert!(fresh.shows_source(&Page::Media(42), 2, Some(&source), &key));
        assert!(!fresh.shows_source(&Page::Media(42), 1, Some(&source), &key));
        assert!(!fresh.shows_source(&Page::Media(42), 2, None, &key));
        assert!(!fresh.shows_source(&Page::Shots(42, 0), 2, Some(&source), &key));
        let mut jobs = RecordingTrimJobs::default();
        for (job_id, a, b) in [(51, 5_000, 15_000), (52, 2_000, 10_000)] {
            let mut job = TrimJob { key: key.clone(), root: dir.path().to_owned(),
                job_id, trace: Arc::default() };
            job.key.range = ClipTrimRangeMs::checked(a, b, total).unwrap();
            job.trace.scope.set(recording::RecordingScope { account: 7, app_id: 42, session: 1,
                output: "synthetic".into() }).unwrap();
            let (tx, rx) = oneshot::channel();
            let pending = PendingRecordingTrim { origin: prior.clone(), draft: reopened.clone(),
                job, permit: None, cancelled: Arc::new(AtomicBool::new(false)),
                login_lost: false, reconciling: true, rx, wake: egui::Context::default() };
            // Unknown/repeated worker receipts reserve one original export.
            drop(tx);
            jobs.retain_unconfirmed(&pending);
            jobs.retain_unconfirmed(&pending);
        }
        assert!(jobs.unconfirmed_for(7, &key).is_none());
        assert_eq!(jobs.recheckable(&fresh, &key, dir.path()).map(|e| e.job.job_id).collect::<Vec<_>>(), [51, 52]);
        let original = jobs.recheckable(&fresh, &key, dir.path()).find(|e| e.job.job_id == 51).unwrap();
        let recovered = take_trim_recheck_draft(reopened.clone(), &original.job).unwrap();
        assert_eq!(original.job.job_id, 51);
        assert_eq!(recovered.range, ClipTrimRangeMs::checked(5_000, 15_000, total).unwrap());
        assert!(!recovered.reviewed && recovered.cursor_ms == 5_000);
        for revoked in [
            TrimVisit { owner: 8, ..fresh.clone() }, TrimVisit { login_epoch: 36, ..fresh.clone() },
            TrimVisit { uid: fresh.uid.wrapping_add(1), ..fresh.clone() },
            TrimVisit { steam_root: dir.path().join("different-steam-root"), ..fresh.clone() },
            TrimVisit { view_game: 43, ..fresh.clone() },
        ] {
            assert!(jobs.recheckable(&revoked, &key, dir.path()).next().is_none());
        }
        assert!(jobs.recheckable(&fresh, &key, &dir.path().join("different-recording-root")).next().is_none());
        let swapped = TrimReviewKey { source: dir.path().join("another.mp4"), ..key.clone() };
        assert!(jobs.recheckable(&fresh, &swapped, dir.path()).next().is_none());
        std::fs::write(&source, synthetic_movie(10)).unwrap();
        assert_ne!(recording::TrimSourceStamp::read(&source).unwrap(), stamp);
        assert!(!fresh.shows_source(&Page::Media(42), 2, Some(&source), &key));
        assert!(take_trim_recheck_draft(reopened, &original.job).is_none());
        // An accepted terminal retires precisely one job, even if repeated.
        jobs.forget_unconfirmed(8, 51);
        assert_eq!(jobs.unconfirmed.len(), 2);
        jobs.forget_unconfirmed(7, 51);
        jobs.forget_unconfirmed(7, 51);
        assert_eq!(jobs.unconfirmed.iter().map(|e| e.job.job_id).collect::<Vec<_>>(), [52]);
    }

    fn w51_touch_sample(sample: TimelinePointerSample, touch: TimelineTouch, start: bool, end: bool)
        -> TimelinePointerSample {
        TimelinePointerSample { touch: Some(touch), touch_start: start, touch_end: end, ..sample }
    }

    #[test]
    fn w51_timeline_touch_receipt_cannot_be_released_by_another_contact() {
        let a = (egui::TouchDeviceId(1),egui::TouchId(11));
        let b = (egui::TouchDeviceId(1),egui::TouchId(12));
        let c = (egui::TouchDeviceId(2),egui::TouchId(11));
        let idle=TimelinePointerSample {live:true,..Default::default()};
        let down=w51_touch_sample(w40_c51_press(20.0),a,true,false);
        let end=|id|w51_touch_sample(w40_c51_release(80.0),id,false,true);
        for wrong in [end(b),end(c),w40_c51_release(80.0),
            w51_touch_sample(w40_c51_release(80.0),a,false,false)] {
            let mut p=TimelinePointer::default();
            p.observe(1,Some(7),idle);
            assert!(p.observe(2,Some(7),down).started);
            assert!(p.observe(3,Some(7),TimelinePointerSample {down:true,..idle}).blocking);
            assert_eq!(p.observe(4,Some(7),wrong).committed_x,None);
            assert_eq!(p.observe(5,Some(7),end(a)).committed_x,None);
            p.observe(6,Some(7),idle);
            assert!(p.observe(7,Some(7),down).started);
            assert_eq!(p.observe(8,Some(7),end(a)).committed_x,Some(80.0));
        }
        let mut mouse=TimelinePointer::default();
        mouse.observe(1,Some(7),idle);
        mouse.observe(2,Some(7),w40_c51_press(20.0));
        assert_eq!(mouse.observe(3,Some(7),end(a)).committed_x,None);
        let mut same_batch=TimelinePointer::default();
        same_batch.observe(1,Some(7),idle);
        let tap=w51_touch_sample(TimelinePointerSample {down:false,released_x:Some(40.0),
            ..w40_c51_press(40.0)},a,true,true);
        assert_eq!(same_batch.observe(2,Some(7),tap).committed_x,Some(40.0));
    }

    #[test]
    fn w51_timeline_raw_multi_touch_retires_the_visual_receipt() {
        use egui::{Event, TouchPhase};
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(640.0,480.0));
        let hit=Rect::from_min_size(pos2(20.0,30.0),vec2(250.0,44.0));
        let a=egui::TouchId(11);
        let b=egui::TouchId(12);
        let device=egui::TouchDeviceId(1);
        let touch=|id,phase| Event::Touch {device_id:device,id,phase,pos:hit.center(),force:None};
        for (events,want) in [
            (vec![touch(a,TouchPhase::Start)],true),
            (vec![touch(a,TouchPhase::Start),touch(b,TouchPhase::Start)],false),
            (vec![touch(a,TouchPhase::Cancel)],false),
        ] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut observed=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),events,focused:true,..Default::default()},
                |ui| if observed.is_none() { observed=Some(TimelinePointerSample::read(ui,hit,screen,None)); });
            textures.finish(&mut out);
            let sample=observed.unwrap();
            assert_eq!(sample.live,want);
            if want { assert_eq!(sample.touch,Some((device,a))); assert!(sample.touch_start); }
        }
    }

    fn w40_c51_press(x: f32) -> TimelinePointerSample {
        TimelinePointerSample { live: true, pressed: true, down: true, captured_press: true,
            drag_x: Some(x), ..Default::default() }
    }

    fn w40_c51_release(x: f32) -> TimelinePointerSample {
        TimelinePointerSample { live: true, released_x: Some(x), ..Default::default() }
    }

    #[test]
    fn w40_c51_stable_drag_has_one_release_and_no_stale_controller_edge() {
        let mut held = TimelinePointer::default();
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        assert_eq!(held.observe(10, Some(1), idle).committed_x, None);
        let start = held.observe(11, Some(1), w40_c51_press(28.0));
        assert!(start.started && start.blocking);
        assert_eq!(start.preview_x, Some(28.0));
        assert_eq!(start.committed_x, None);
        let move_frame = held.observe(12, Some(1), TimelinePointerSample {
            live: true, down: true, drag_x: Some(88.0), ..Default::default()
        });
        assert_eq!(move_frame.preview_x, Some(88.0));
        assert_eq!(move_frame.committed_x, None);
        let end = held.observe(13, Some(1), w40_c51_release(95.0));
        assert!(end.blocking);
        assert_eq!(end.committed_x, Some(95.0));
        let again = held.observe(13, Some(1), w40_c51_release(95.0));
        assert!(again.blocking);
        assert_eq!(again.committed_x, None);
        assert_eq!(held.observe(14, Some(1), w40_c51_release(95.0)).committed_x, None);
        let click = TimelinePointerSample { down: false, released_x: Some(46.0), ..w40_c51_press(46.0) };
        assert_eq!(held.observe(15, Some(1), click).committed_x, Some(46.0));
    }

    #[test]
    fn w40_c51_reflow_dpi_clipping_source_and_blur_drain_old_release() {
        let rect = Rect::from_min_max(pos2(10.0, 5.0), pos2(274.0, 30.0));
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        for scale in [0.75, 0.95, 1.0, 1.10, 1.25, 1.50] {
            let g = |dpi, scale| TimelineGeometry::new(rect, rect, dpi, scale).unwrap();
            let held = Some((g(1.0, scale), 8));
            for (change, live, skipped) in [
                (Some((g(1.25,scale), 8)), true, false),
                (Some((g(1.0,scale * 1.125), 8)), true, false),
                (Some((g(1.0,scale), 9)), true, false),
                (None, true, false),
                (held, false, false),
                (held, true, true),
            ] {
                let mut pointer = TimelinePointer::default();
                pointer.observe(31, held, idle);
                assert!(pointer.observe(32, held, w40_c51_press(28.0)).started);
                let frame = if skipped { 34 } else { 33 };
                let invalid = pointer.observe(frame, change, TimelinePointerSample {
                    live, down: true, drag_x: Some(90.0), ..Default::default()
                });
                assert!(invalid.blocking);
                assert_eq!(invalid.preview_x, None);
                assert_eq!(pointer.observe(frame + 1, held, w40_c51_release(95.0)).committed_x, None);
                assert!(pointer.observe(frame + 2, held, w40_c51_press(30.0)).started);
                assert_eq!(pointer.observe(frame + 3, held, w40_c51_release(31.0)).committed_x, Some(31.0));
            }
        }
    }

    #[test]
    fn w41_merged_trim_scope_and_controller_witness_retire_old_activation() {
        let rect = Rect::from_min_max(pos2(10.0, 5.0), pos2(274.0, 30.0));
        let geometry = TimelineGeometry::new(rect, rect, 1.0, 1.0).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("aurora_clip_42_10000.mp4");
        std::fs::write(&source, synthetic_movie_ms(10_000)).unwrap();
        let source_stamp = recording::TrimSourceStamp::read(&source).unwrap();
        let range = ClipTrimRangeMs::checked(0, 10_000, 10_000).unwrap();
        let view = |scope| Some(TrimRailView { geometry, owner: 42, login_epoch: 7, visit: 8,
            source_stamp, scope: Id::new(scope), range, total: 10_000 });
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        let mut pointer = TimelinePointer::default();
        assert!(!pointer.observe(1, view(11), idle).continuous);
        assert!(pointer.observe(2, view(11), w40_c51_press(28.0)).started);
        let retired = pointer.observe(3, view(12), w40_c51_release(90.0));
        assert!(retired.blocking && !retired.continuous);
        assert_eq!(retired.committed_x, None);
        assert!(pointer.observe(4, view(12), idle).continuous);
        // A second paint pass must not consume another controller or pointer edge.
        assert!(!pointer.observe(4, view(12), idle).continuous);
        assert!(pointer.observe(5, view(12), w40_c51_press(30.0)).started);
        assert_eq!(pointer.observe(6, view(12), w40_c51_release(31.0)).committed_x, Some(31.0));
        assert!(!pointer.observe(7, view(12), TimelinePointerSample::default()).continuous);
        assert!(!pointer.observe(8, view(12), idle).continuous);
    }

    #[test]
    fn w52_trim_back_during_tail_drag_keeps_committed_subsecond_preview() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("aurora_clip_42_431.mp4");
        std::fs::write(&source, synthetic_movie_ms(431)).unwrap();
        let visible = entry_stamp(source.file_name().unwrap(),
            &std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let opener = clip_trim_action_id();
        let draft = TrimModalState::open_bound(source, "synthetic".into(), 100, 431,
            opener, visible).unwrap();
        let mut gallery = Gallery::default();
        let mut focus = Default::default();
        gallery.begin_trim(&mut focus, draft);

        let rect = Rect::from_min_max(pos2(20.0, 30.0), pos2(420.0, 74.0));
        let geometry = TimelineGeometry::new(rect, rect, 1.5, 1.5).unwrap();
        let visit = (7, 8, 9);
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        let draft = gallery.trim.as_mut().unwrap();
        assert_eq!(trim_track_ms(rect, rect.left(), 431), Some(0));
        assert!(draft.place_cursor(37));
        let committed = draft.scrub_key(visit).unwrap();
        let range = draft.range;
        let view = Some(TrimRailView { geometry, owner: visit.0, login_epoch: visit.1,
            visit: visit.2, source_stamp: committed.source.stamp, scope: Id::new("clip-431"),
            range, total: 431 });
        draft.rail_pointer.observe(1, view, idle);
        assert!(draft.rail_pointer.observe(2, view, w40_c51_press(50.0)).started);
        let drag = draft.rail_pointer.observe(3, view, TimelinePointerSample {
            down: true, drag_x: Some(rect.right() + 40.0), ..idle
        });
        assert_eq!(trim_track_ms(rect, drag.preview_x.unwrap(), 431), Some(431));
        assert_eq!(trim_scrub_window(431, 431).unwrap().0.start_ms, 430);
        assert!(drag.committed_x.is_none());

        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = oneshot::channel();
        gallery.trim_scrub = Some(TrimScrubReview::Pending(PendingTrimScrub {
            key: committed.clone(), cancel: Arc::clone(&cancel), receiver,
        }));
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.trim_child_return_edge);
        assert!(gallery.dismiss_active_dialog_or_fullscreen(), "same input batch cannot go up another level");
        assert!(!cancel.load(Ordering::Acquire) && !sender.is_closed());
        assert_eq!(gallery.trim_scrub.as_ref().map(TrimScrubReview::key), Some(&committed));
        assert!(std::mem::take(&mut gallery.trim_child_return_edge));

        let draft = gallery.trim.as_mut().unwrap();
        let old_release = draft.rail_pointer.observe(4, None, w40_c51_release(rect.right()));
        assert!(old_release.blocking && old_release.committed_x.is_none());
        assert_eq!(draft.cursor_ms, 37);
        assert_eq!(draft.range, range);
        assert_eq!(draft.scrub_key(visit).as_ref(), Some(&committed));
        assert!(gallery.dismiss_active_dialog_or_fullscreen(), "fresh Back exits trim");
        assert!(gallery.trim.is_none());
        assert_eq!(gallery.pending_focus, Some(opener));
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn w52_trim_scrub_latest_release_retires_async_receipt_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("aurora_clip_42_10000.mp4");
        std::fs::write(&source, synthetic_movie_ms(10_000)).unwrap();
        let visible = entry_stamp(source.file_name().unwrap(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let mut draft=TrimModalState::open_bound(source.clone(),"synthetic".into(),100,10_000,
            clip_trim_action_id(),visible).unwrap();
        let visit=(7,8,9);
        let unchanged=draft.range;
        assert!(draft.scrub_key(visit).is_none());
        let track=Rect::from_min_max(pos2(20.0,30.0),pos2(420.0,74.0));
        let geometry=TimelineGeometry::new(track,track,1.50,1.50).unwrap();
        let idle=TimelinePointerSample{live:true,..Default::default()};
        let mut pointer=TimelinePointer::default();
        pointer.observe(1,Some(geometry),idle);
        assert!(pointer.observe(2,Some(geometry),w40_c51_press(40.0)).started);
        for (frame,x) in [(3,410.0),(4,25.0),(5,400.0)] {
            let drag=pointer.observe(frame,Some(geometry),TimelinePointerSample{down:true,drag_x:Some(x),..idle});
            assert_eq!(drag.preview_x,Some(x));
            assert!(drag.committed_x.is_none());
            assert!(draft.scrub_key(visit).is_none());
        }
        let release=pointer.observe(6,Some(geometry),w40_c51_release(420.0));
        assert!(draft.place_cursor(trim_track_ms(track,release.committed_x.unwrap(),10_000).unwrap()));
        let first=draft.scrub_key(visit).unwrap();
        assert_eq!(first.point_ms,10_000);
        assert_eq!(first.source.bounds_ms(),(9999,10_000));
        assert!(first.last);
        let busy=AtomicBool::new(false);
        let lease=PlayerLease::take(&busy).unwrap();
        let cancel=Arc::new(AtomicBool::new(false));
        let (old_tx,rx)=oneshot::channel();
        let mut review=Some(TrimScrubReview::Pending(PendingTrimScrub{
            key:first.clone(),cancel:Arc::clone(&cancel),receiver:rx}));
        // Cross the entire timeline twice and return to exactly the same
        // endpoint. No intermediate request can sit in a queue.
        assert!(draft.place_cursor(1));
        let middle=draft.scrub_key(visit).unwrap();
        assert_eq!(middle.source.bounds_ms(),(1,2));assert!(!middle.last);
        retire_other_scrub(&mut review,Some(&middle));
        assert!(cancel.load(Ordering::Acquire));
        assert!(review.is_none());
        assert!(PlayerLease::take(&busy).is_none());
        assert!(old_tx.send(Err("synthetic old result")).is_err());
        assert!(draft.place_cursor(10_000));
        let latest=draft.scrub_key(visit).unwrap();
        assert_ne!(first,latest);
        assert_eq!(first.source,latest.source);
        assert_eq!(draft.range,unchanged);
        drop(lease);
        let _new_lease=PlayerLease::take(&busy).unwrap();
        let ctx=egui::Context::default();
        let image=ctx.load_texture("synthetic-scrub",egui::ColorImage::filled([2,2],Color32::BLUE),
            egui::TextureOptions::LINEAR);
        review=Some(TrimScrubReview::Ready{key:latest.clone(),image,pts_us:9_987_000});
        retire_other_scrub(&mut review,Some(&latest));
        assert!(matches!(&review,Some(TrimScrubReview::Ready{pts_us:9_987_000,..})));
        retire_other_scrub(&mut review,draft.scrub_key((7,8,10)).as_ref());
        assert!(review.is_none(),"different visit cannot paint prior decoded frame");
        let mut gallery=Gallery::default();
        let mut focus=super::super::super::focus::Focus::default();
        gallery.begin_trim(&mut focus,draft);
        assert!(gallery.trim.as_ref().unwrap().scrub_key(visit).is_none());
        assert!(gallery.trim.as_mut().unwrap().place_cursor(10_000));
        let reopened=gallery.trim.as_ref().unwrap().scrub_key(visit).unwrap();
        assert_ne!(latest,reopened);
        let cancel=Arc::new(AtomicBool::new(false));
        let (old_tx,rx)=oneshot::channel();
        gallery.trim_scrub=Some(TrimScrubReview::Pending(PendingTrimScrub{
            key:reopened.clone(),cancel:Arc::clone(&cancel),receiver:rx}));
        assert!(gallery.dismiss_active_dialog_or_fullscreen(),"real B consumes trim");
        assert!(gallery.trim.is_none() && gallery.trim_scrub.is_none());
        assert_eq!(gallery.pending_focus,Some(clip_trim_action_id()));
        assert!(cancel.load(Ordering::Acquire));
        assert!(old_tx.send(Err("late after B")).is_err());
        let other=dir.path().join("aurora_clip_43_20000.mp4");
        std::fs::write(&other,synthetic_movie_ms(20_000)).unwrap();
        let visible=entry_stamp(other.file_name().unwrap(),&std::fs::symlink_metadata(&other).unwrap()).unwrap();
        let second=TrimModalState::open_bound(other,"other".into(),100,20_000,steam_tile_id(2),visible).unwrap();
        gallery.begin_trim(&mut focus,second);
        assert_eq!(gallery.pending_focus,Some(trim_cancel_id()));
        assert!(gallery.trim.as_ref().unwrap().scrub_key(visit).is_none());
        assert!(gallery.trim.as_mut().unwrap().place_cursor(10_000));
        let next=gallery.trim.as_ref().unwrap().scrub_key(visit).unwrap();
        assert_ne!(reopened.source,next.source);
        assert_ne!(reopened.draft,next.draft);
        assert_eq!(gallery.trim.as_ref().unwrap().range.duration_ms(),20_000);
    }

    #[test]
    fn w52_trim_scrub_columns_and_half_open_cursor_at_long_150_percent() {
        for total in [1,431,83_000_911] {
            assert_eq!(trim_scrub_window(0,total).unwrap().0.start_ms,0);
            let (tail,last)=trim_scrub_window(total,total).unwrap();
            assert!(last); assert_eq!((tail.start_ms,tail.end_ms),(total-1,total));
            assert!(trim_scrub_window(total+1,total).is_none());
        }
        assert!(trim_scrub_window(0,0).is_none());
        for scale in [1.0,1.25,1.42,1.50] {
            for height in [260.0,480.0,640.0] {
                let view=Rect::from_min_size(pos2(12.0,22.0),vec2(570.0,height));
                let layout=TrimCardLayout::new(view,view,scale,false,false).unwrap();
                let offset=layout.review_offset();
                let body=Rect::from_min_max(layout.inner.min,pos2(layout.inner.right(),layout.footer_y));
                let y=layout.inner.top()+81.0*layout.scale-offset;
                let columns=trim_preview_columns(layout.inner.left(),y,layout.inner.width(),layout.gap,layout.tile_height);
                for r in columns {
                    let caption=Rect::from_min_size(pos2(r.left(),r.bottom()+4.0*layout.scale),
                        vec2(r.width(),TRIM_PREVIEW_CAPTION_H*layout.scale));
                    assert!(r.is_positive() && body.expand(0.01).contains_rect(r));
                    assert!(body.expand(0.01).contains_rect(caption));
                }
                assert!(columns[0].right() <= columns[1].left() && columns[1].right() <= columns[2].left());
                assert!((columns[2].right()-layout.inner.right()).abs()<0.01);
                // The cursor tile and its pending/ready state have no effect
                // on the actual rail row geometry or original range buttons.
                assert_eq!(layout.row_span(0,false).0,
                    (85.0+TRIM_PREVIEW_CAPTION_H)*layout.scale+layout.tile_height);
            }
        }
    }

    #[test]
    fn w40_c51_trim_long_duration_keeps_exact_endpoints_and_real_media_identity() {
        let axis = Rect::from_min_max(pos2(8.0, 4.0), pos2(1032.0, 44.0));
        let total=u64::from(u32::MAX)*1000;
        assert_eq!(trim_track_ms(axis, axis.left(), total), Some(0));
        assert_eq!(trim_track_ms(axis, axis.center().x, total), Some(2_147_483_647_500));
        assert_eq!(trim_track_ms(axis, axis.right(), total), Some(total));
        assert_eq!(trim_track_ms(axis, axis.right(), 0), None);
        assert!(ClipTrimRangeMs::checked(0, 1, 0).is_none());
        assert!(ClipTrimRangeMs::checked(8_000, 9_000, 9_000).is_some());
        assert!(ClipTrimRangeMs::checked(9_000, 10_000, 9_000).is_none());
        let a = PathBuf::from("synthetic/a/replay.mp4");
        let b = PathBuf::from("synthetic/b/replay.mp4");
        let original = FileStamp(1, 2, 8, 4, 5, (0, 0));
        let replaced = FileStamp(1, 3, 8, 4, 5, (0, 0));
        assert_eq!(media_asset_return_index(&a, original, 0, [
            (0, b.clone(), original), (1, a.clone(), original)
        ]), Some(1));
        assert_eq!(media_asset_return_index(&a, original, 1, [
            (0, b, original), (1, a.clone(), replaced)
        ]), Some(0));
        assert_eq!(media_asset_return_index(&a, original, 1, [
            (1, a.clone(), replaced)
        ]), None);
    }

    #[test]
    fn w52_trim_endpoint_action_replaces_one_range_and_retires_older_review() {
        let dir = tempfile::tempdir().unwrap();
        let synthetic = dir.path().join("synthetic.mp4");
        std::fs::write(&synthetic, synthetic_movie_ms(431)).unwrap();
        let metadata = std::fs::symlink_metadata(&synthetic).unwrap();
        let stamp = entry_stamp(synthetic.file_name().unwrap(), &metadata).unwrap();
        let mut draft = TrimModalState::open_bound(synthetic, "fixture".into(), metadata.len(),
            431, clip_trim_action_id(), stamp).unwrap();
        let visit = (7, 3, 1);
        let initial = draft.review_key().unwrap();
        assert!(draft.request_motion_preview(initial.clone(), visit));
        assert!(draft.record_presentation(1, true));
        assert!(draft.place_cursor(38));
        assert!(draft.apply_endpoint_edit(true, false, 0, 0));
        assert!(!draft.previously_presented(2));
        assert_eq!(draft.review_frame, None);
        assert!(!draft.request_motion_preview(initial, visit));
        assert!(draft.place_cursor(111));
        assert!(draft.apply_endpoint_edit(false, true, 0, 0));
        let key = draft.review_key().unwrap();
        assert_eq!(key.bounds_ms(), (38, 111));
        assert_eq!(format_trim_ms(key.range.start_ms), "00:00.038");
        assert_eq!(format_trim_ms(key.range.end_ms), "00:00.111");
        assert_eq!(format_trim_ms(key.range.duration_ms()), "00:00.073");
        assert!(!draft.apply_endpoint_edit(true, false, 0, 0), "cannot set start to end");
        assert!(!draft.apply_endpoint_edit(true, true, 0, 0), "conflicting cursor edges");
        assert!(!draft.apply_endpoint_edit(false, false, 1, -1), "conflicting step edges");
        assert_eq!(draft.review_key(), Some(key.clone()));
        assert!(draft.request_motion_preview(key.clone(), visit));
        assert_eq!(draft.take_motion_preview(visit, true, false), Some(key.clone()));
        // Returning from the bounded player discards prior presentation
        // credit, not the draft. A fresh endpoint move changes the next key.
        draft.prepare_motion_preview();
        assert_eq!(draft.review_key(), Some(key.clone()));
        assert!(draft.apply_endpoint_edit(false, false, i64::MAX, 0));
        let terminal = draft.review_key().unwrap();
        assert_eq!(terminal.bounds_ms(), (110, 111));
        assert!(draft.request_motion_preview(terminal.clone(), visit));
        assert!(draft.apply_endpoint_edit(false, false, 0, 1));
        assert!(draft.take_motion_preview(visit, true, false).is_none());
        assert!(!draft.request_motion_preview(terminal, visit));
        assert!(draft.place_cursor(431));
        assert!(draft.apply_endpoint_edit(false, true, 0, 0));
        let tail = draft.scrub_key(visit).unwrap();
        assert!(tail.last);
        assert_eq!(tail.source.bounds_ms(), (430, 431));
        assert_eq!(draft.review_key().unwrap().bounds_ms(), (110, 431));
    }

    #[test]
    fn w52_owned_crop_controller_preview_export_share_the_shorter_timeline() {
        for (header, published) in [(493u32,431u64), (431,493), (475,1)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let rec = root.join("recordings");
            std::fs::create_dir(&rec).unwrap();
            let source = rec.join("aurora_clip_42_100.mp4");
            let bytes = synthetic_movie_ms(header);
            std::fs::write(&source, &bytes).unwrap();
            let scope = recording::RecordingScope { account:7, app_id:42, session:3, output:"fixture".into() };
            recording::persist_fixture_recording_asset(&rec,&scope,1,&source,published).unwrap();
            let assets = recording::owned_recording_assets(&rec,7);
            let mut album = scan_filtered_impl(&root.join("steam"),7,42,false,SortOrder::Name,
                MediaTab::Clips,Some(&rec),Some(&assets)).unwrap().unwrap();
            let arrival = RecordingArrival { scope,job_id:1,path:source.clone(),duration_ms:published };
            assert!(arrival.load_into(&mut album,||true,|_,_|None).is_some());
            let open = |owner,game| TrimModalState::open_owned(&album,owner,game,clip_trim_action_id());
            assert!(open(8,42).is_none() && open(7,43).is_none());

            let mut draft = open(7,0).unwrap();
            let limit = published.min(u64::from(header));
            let full = draft.review_key().unwrap();
            assert_eq!((full.header_ms,full.total,full.bounds_ms()),(u64::from(header),limit,(0,limit)));
            assert_eq!(open(7,42).unwrap().review_key().unwrap(),full);
            draft.step_start(i64::MAX);  // controller "+" clamps at the last legal 1ms
            draft.step_end(i64::MAX);
            assert!(draft.place_cursor(limit));
            let visit = (7,3,1);
            let cursor = draft.scrub_key(visit).unwrap();
            let key = draft.review_key().unwrap();
            assert_eq!(key.bounds_ms(),(limit-1,limit));
            assert!(cursor.last);
            assert_eq!(cursor.source.range,key.range);
            assert!(!draft.place_cursor(limit+1));
            assert!(draft.request_motion_preview(key.clone(),visit));
            let preview = draft.take_motion_preview(visit,true,false).unwrap();
            assert_eq!(preview,key);
            let job = TrimJob { root:rec.clone(),key:key.clone(),job_id:2,trace:Arc::default() };
            let reopened = take_trim_recheck_draft(open(7,42).unwrap(),&job).unwrap();
            assert_eq!(reopened.review_key(),Some(preview));
            assert_eq!(reopened.cursor_ms,limit-1);
            assert!(!reopened.reviewed);
            assert_eq!(std::fs::read(&source).unwrap(),bytes);
        }
    }

    #[test]
    fn w41_millisecond_trim_exact_short_fractional_tail_and_b_drain() {
        let tmp=tempfile::tempdir().unwrap();
        for (total,start,end,invalid) in [(500u64,100u64,400u64,501u64),(9400,9000,9400,9401)] {
            let rec=tmp.path().join(format!("recordings-{total}"));
            std::fs::create_dir(&rec).unwrap();
            let source=rec.join(format!("aurora_clip_42_{total}.mp4"));
            std::fs::write(&source,synthetic_movie_ms(total as u32)).unwrap();
            let stamp=entry_stamp(source.file_name().unwrap(),&std::fs::symlink_metadata(&source).unwrap()).unwrap();
            let measured=local::media_manager::clip_trim_limit_ms(&mut File::open(&source).unwrap()).unwrap();
            assert_eq!(measured,total);
            // This isolated scanner helper consumes only synthetic metadata.
            let album=scan_filtered_with_recordings(&tmp.path().join("steam"),7,42,false,
                SortOrder::Name,MediaTab::Clips,Some(&rec)).unwrap().unwrap();
            assert_eq!(album.durations,vec![Some(total)]);
            assert_eq!(trim_offer(Some(&album)),Some(total),"short real duration remains editable");
            let mut draft=TrimModalState::open_bound(source,"fixture".into(),100,measured,clip_trim_action_id(),stamp).unwrap();
            assert_eq!(draft.range,checked_trim_range_ms(0,total,total).unwrap());
            assert!(draft.place_cursor(start));
            assert!(draft.set_cursor_endpoint(true));
            assert!(draft.place_cursor(end));
            if end!=total { assert!(draft.set_cursor_endpoint(false)); }
            assert_eq!(draft.review_key().unwrap().bounds_ms(),(start,end));
            assert_eq!(draft.range.duration_ms(),end-start);
            assert!(!draft.place_cursor(invalid));
            assert_eq!(draft.cursor_ms,end);
            assert!(checked_trim_range_ms(start,invalid,total).is_none());
            assert!(checked_trim_range_ms(end,end,total).is_none());
            let axis=Rect::from_min_max(pos2(0.,0.),pos2(total as f32,20.));
            assert_eq!(trim_track_ms(axis,start as f32,total),Some(start));
            assert_eq!(trim_track_ms(axis,end as f32,total),Some(end));
            // Opening/reopening the real modal retires the old input instance.
            // Construct its rail from the live modal, not from the pre-open draft.
            let old_input = draft.input_instance;
            let mut gallery=Gallery::default();
            let mut focus=Default::default();
            gallery.begin_trim(&mut focus,draft);
            let draft=gallery.trim.as_mut().expect("opened trim");
            assert_ne!(draft.input_instance,old_input);
            assert_eq!(draft.cursor_ms,end);
            assert_eq!(draft.range,checked_trim_range_ms(start,end,total).unwrap());
            let view=TrimRailView {geometry:TimelineGeometry::new(axis,axis,1.,1.).unwrap(),
                owner:7,login_epoch:2,visit:3,source_stamp:draft.source_stamp.unwrap(),
                scope:Id::new(("trim-precise-fixture",draft.input_instance)),range:draft.range,total};
            let idle=TimelinePointerSample{live:true,..Default::default()};
            draft.rail_pointer.observe(1,Some(view),idle);
            let drag=draft.rail_pointer.observe(2,Some(view),w40_c51_press(start as f32));
            assert!(drag.started&&drag.blocking);
            assert_eq!(drag.preview_x,Some(start as f32));
            // B cancels the current drag, not the original committed endpoint.
            assert!(gallery.dismiss_active_dialog_or_fullscreen());
            assert!(gallery.dismiss_active_dialog_or_fullscreen(),"held drag still drains Back");
            let draft=gallery.trim.as_mut().expect("B during drag returns stored cursor");
            assert_eq!(draft.cursor_ms,end);
            assert_eq!(draft.range,checked_trim_range_ms(start,end,total).unwrap());
            let drained=draft.rail_pointer.observe(3,Some(view),w40_c51_release(start as f32));
            assert!(drained.blocking);
            assert_eq!(drained.committed_x,None);
            draft.rail_pointer.observe(4,Some(view),idle);
            assert!(draft.rail_pointer.observe(5,Some(view),w40_c51_press(start as f32)).started);
            let release=draft.rail_pointer.observe(6,Some(view),w40_c51_release(start as f32));
            assert_eq!(release.committed_x,Some(start as f32));
            assert!(draft.place_cursor(trim_track_ms(axis,release.committed_x.unwrap(),total).unwrap()));
            assert_eq!(draft.cursor_ms,start);
            assert_eq!(draft.range,checked_trim_range_ms(start,end,total).unwrap());
            gallery.cancel_trim(&mut focus);
            assert_eq!(focus.current,Some(clip_trim_action_id()));
        }
        assert_eq!(format_trim_ms(500),"00:00.500");
        assert_eq!(format_trim_ms(9400),"00:09.400");
        assert_eq!(trim_coarse_step_ms(500),100);
    }

    #[test]
    fn w47_trim_submission_keeps_fast_failure_eligible_without_a_return_rescan() {
        let source = PathBuf::from("synthetic.mp4");
        let tile = Id::new("synthetic-trim-tile");
        let draft = TrimModalState::open(source.clone(), "fixture".into(), 0, 537, tile).unwrap();
        let mut focus = Default::default();
        let mut gallery = Gallery::default();
        gallery.begin_trim(&mut focus, draft.clone());
        gallery.asset_return = Some(MediaAssetReturn {
            scope: (7, 42, PathBuf::from("synthetic-root")),
            login: 3,
            visit: 4,
            path: source,
            stamp: FileStamp(1, 2, 3, 4, 5, (0, 0)),
            index: 0,
            offset: 17.0,
            anchor_fraction: None,
        });

        // Manual Back still rescans with the original asset/tile identity.
        let mut back = Gallery { asset_return: gallery.asset_return.clone(), ..Default::default() };
        let mut back_focus = Default::default();
        back.begin_trim(&mut back_focus, draft);
        back.cancel_trim(&mut back_focus);
        assert!(back.asset_return_pending && back.refresh && back.trim_child_return_edge);
        assert!(!back.trim_terminal_focus_ready(true));

        gallery.finish_trim_submission(&mut focus, 17);
        assert!(gallery.trim.is_none() && gallery.trim_child_return_edge);
        assert!(!gallery.asset_return_pending && !gallery.refresh);
        assert_eq!(gallery.pending_focus, Some(tile));
        assert_eq!(focus.current, Some(tile));
        assert!(gallery.trim_terminal_focus_ready(true));
        let (_tx, rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(rx);
        assert!(!gallery.selection_ready(true));
        assert!(gallery.trim_terminal_focus_ready(true), "a passive scan cannot discard the draft");
        assert!(!gallery.trim_terminal_focus_ready(false));
        gallery.select_index = Some(1);
        assert!(!gallery.trim_terminal_focus_ready(true));
        assert!(!gallery.take_trim_focus_job(16));
        assert!(gallery.take_trim_focus_job(17));
        assert!(!gallery.take_trim_focus_job(17));
    }

    #[test]
    fn w52_trim_admission_rejection_stays_distinct_from_a_cold_manager() {
        let never = |_: &Path| -> Result<Option<()>, &'static str> { panic!("no root, no quota call") };
        assert_eq!(trim_output_admission(None, never),
            Err(t!("Local recording directory is unavailable")));
        let root = PathBuf::from("synthetic-recordings");
        assert_eq!(trim_output_admission(Some(root.clone()), |actual| {
            assert_eq!(actual, root.as_path());
            Err::<Option<()>, _>("Recording is busy")
        }), Err(t!("Recording is busy")));
        assert_eq!(trim_output_admission(Some(root.clone()), |_| Err::<Option<()>, _>("Recording directory changed")),
            Err(t!("Recording directory changed")));
        assert_eq!(trim_output_admission(Some(root.clone()), |_| Ok::<Option<()>, _>(None)),
            Ok((root, None)), "a cold manager still resolves quota on the worker");
    }

    #[test]
    fn w52_trim_output_focus_retires_queued_and_in_flight_results_only() {
        let dir = tempfile::tempdir().unwrap();
        let (mut job, terminal) = w18_trim_fixture(dir.path());
        let pending = job.pending.as_ref().unwrap();
        let (passive_tx, passive_rx) = oneshot::channel::<Reply>();
        let mut gallery = Gallery {
            trim_focus_job: Some(pending.job.job_id),
            pending_focus_clip: Some(pending.job.key.source.clone()),
            pending_trim_stamp: Some(pending.job.key.stamp),
            pending: Some(passive_rx),
            ..Default::default()
        };
        gallery.retire_trim_navigation();
        assert!(gallery.trim_focus_job.is_none());
        assert!(gallery.pending_trim_stamp.is_none() && gallery.pending_focus_clip.is_none());
        assert!(!passive_tx.is_closed(), "not a trim-output scan");
        assert!(job.is_pending(), "gallery navigation never cancels the export itself");

        let (old_tx, old_rx) = oneshot::channel::<Reply>();
        gallery.pending = Some(old_rx);
        gallery.pending_trim_focus = true;
        assert!(!gallery.dismiss_active_dialog_or_fullscreen());
        assert!(old_tx.is_closed(), "the old scan cannot install over the next selection");
        assert!(!gallery.pending_trim_focus && gallery.pending.is_none() && gallery.refresh);
        assert!(job.is_pending());
        assert!(terminal.send(TrimTerminal::Failed("synthetic terminal")).is_ok());
        let (_, result) = job.take_terminal(Some(7), 99, dir.path()).unwrap();
        assert!(matches!(result, TrimTerminal::Failed("synthetic terminal")));
    }

    #[test]
    fn w46_trim_terminal_focus_is_one_shot_and_back_retires_it() {
        let mut gallery = Gallery {trim_focus_job: Some(17), ..Default::default()};
        assert!(!gallery.take_trim_focus_job(16), "older completion must not claim the newer job");
        assert!(gallery.take_trim_focus_job(17));
        assert!(!gallery.take_trim_focus_job(17), "a repeated terminal cannot steal focus");
        gallery.trim_focus_job = Some(18);
        assert!(!gallery.dismiss_active_dialog_or_fullscreen(), "Back may leave this gallery");
        assert!(!gallery.take_trim_focus_job(18), "returning to the same file cannot re-arm an old job");
        let draft = TrimModalState::open("synthetic.mp4".into(), "synthetic".into(),
            0, 500, clip_trim_action_id()).unwrap();
        let mut focus = Default::default();
        gallery.begin_trim(&mut focus, draft);
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.dismiss_active_dialog_or_fullscreen(), "same input batch stays in trim");
        assert_eq!(gallery.pending_focus, Some(clip_trim_action_id()));
        assert!(std::mem::take(&mut gallery.trim_child_return_edge));
        assert!(!gallery.dismiss_active_dialog_or_fullscreen(), "a fresh Back can leave after repaint");
    }

    #[test]
    fn w46_trim_review_requires_previous_visible_frame_and_drag_cue_is_bounded() {
        let track = Rect::from_min_max(pos2(10.0, 0.0), pos2(210.0, 24.0));
        for total in [431, 83_000_911] {
            let mut draft = TrimModalState::open("synthetic.mp4".into(), "synthetic".into(),
                0, total, clip_trim_action_id()).unwrap();
            let old = draft.range;
            let mut pointer = TimelinePointer::default();
            let idle = TimelinePointerSample {live:true, ..Default::default()};
            pointer.observe(1, Some(5), idle);
            assert!(pointer.observe(2, Some(5), w40_c51_press(33.0)).started);
            let right = pointer.observe(3, Some(5), TimelinePointerSample {
                live: true, down: true, drag_x: Some(450.0), ..Default::default()
            });
            assert_eq!(trim_track_ms(track, right.preview_x.unwrap(), total), Some(total));
            // No visible release witness: only the transient indicator reached the edge.
            assert!(pointer.observe(4, Some(5), idle).committed_x.is_none());
            assert_eq!(draft.range, old);
            assert_eq!(draft.cursor_ms, 0);
            assert!(pointer.observe(5, Some(5), w40_c51_press(44.0)).started);
            let end = pointer.observe(6, Some(5), w40_c51_release(94.0));
            assert!(draft.place_cursor(trim_track_ms(track, end.committed_x.unwrap(), total).unwrap()));
            assert!(draft.set_cursor_endpoint(false));
            assert!(0 < draft.range.end_ms && draft.range.end_ms < total);

            assert!(draft.record_presentation(10, true));
            assert!(!draft.previously_presented(10));
            assert!(draft.previously_presented(11));
            assert!(!draft.record_presentation(11, true));
            assert!(draft.previously_presented(12));
            assert!(!draft.previously_presented(13), "a skipped presentation invalidates credit");
            assert!(draft.record_presentation(13, true));
            assert!(!draft.previously_presented(13));
            assert!(draft.previously_presented(14));
        }
    }

    #[test]
    fn m28g_consecutive_relative_trim_steps_reseal_only_the_applied_control() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("aurora_clip_42_100.mp4");
        let bytes = synthetic_movie_ms(431);
        std::fs::write(&source, &bytes).unwrap();
        let meta = std::fs::symlink_metadata(&source).unwrap();
        let visible = entry_stamp(source.file_name().unwrap(), &meta).unwrap();
        let mut draft = TrimModalState::open_bound(source, "fixture".into(), bytes.len() as u64,
            431, clip_trim_action_id(), visible).unwrap();
        let visit = (7, 11, 3);
        let plus = trim_control_id("point-inc");
        let start = trim_start_inc_id();
        let rail = Rect::from_min_size(pos2(12.0, 12.0), vec2(48.0, 48.0));
        let geometry = media_d01_identity(draft.input_instance, plus, rail, rail);
        let initial = draft.action_view(visit, geometry, "+1ms", false);
        assert!(!draft.control_gestures.entry(plus).or_default().observe(1, Some(initial), false, false, false));
        for frame in 2..=6 {
            let before = draft.action_view(visit, geometry, "+1ms", false);
            let proof = TrimStepPresentation { control: plus, geometry, label: "+1ms".into(), before };
            let gesture = draft.control_gestures.get_mut(&plus).unwrap();
            assert!(gesture.continues(frame, Some(before)));
            gesture.observe(frame, Some(before), false, false, false);
            assert!(draft.place_cursor(draft.cursor_ms + 1));
            draft.reseal_relative_step(frame, visit, plus, Some(&proof));
            let after = draft.action_view(visit, geometry, "+1ms", false);
            assert!(draft.control_gestures[&plus].continues(frame+1, Some(after)));
        }
        assert_eq!(draft.cursor_ms, 5);
        assert_eq!(draft.range, checked_trim_range_ms(0,431,431).unwrap());
        let geo = media_d01_identity(draft.input_instance, start, rail, rail);
        let before = draft.action_view(visit, geo, "+100ms", false);
        let proof = TrimStepPresentation { control: start, geometry: geo, label: "+100ms".into(), before };
        draft.control_gestures.entry(start).or_default().observe(7, Some(before), false, false, false);
        for frame in 8..=12 {
            let before = draft.action_view(visit, geo, "+100ms", false);
            let proof = TrimStepPresentation { before, ..proof.clone() };
            let gesture = draft.control_gestures.get_mut(&start).unwrap();
            assert!(gesture.continues(frame, Some(before)));
            gesture.observe(frame, Some(before), false, false, false);
            if draft.apply_endpoint_edit(false,false,trim_coarse_step_ms(431),0) {
                draft.reseal_relative_step(frame, visit, start, Some(&proof));
            }
        }
        assert_eq!(draft.range, checked_trim_range_ms(430,431,431).unwrap());
        assert_eq!(draft.range.duration_ms(), 1);
        let geometry_changed=media_d01_identity(draft.input_instance,start,rail.translate(vec2(1.0,0.0)),rail);
        let view = draft.action_view(visit, geometry_changed, "+100ms", false);
        assert!(!draft.control_gestures[&start].continues(13, Some(view)));
        assert!(!draft.control_gestures[&start].continues(13,Some(draft.action_view((7,12,3),geo,"+100ms",false))));
        // B/reopen only cancels input; the original exact range and cursor survive.
        draft.prepare_motion_preview();
        assert!(draft.control_gestures.is_empty());
        assert_eq!(draft.cursor_ms,5);
        assert_eq!(draft.range.duration_ms(),1);
        assert!(!draft.previously_presented(13));
        // Virtual completion consumes the production selection key, never a
        // stale whole-clip duration or the shorter playable preview window.
        let key = draft.review_key().unwrap();
        assert!(trim_publication_matches(&key,key.stamp,key.stamp,1));
        assert!(!trim_publication_matches(&key,key.stamp,key.stamp,431));
        assert!(!trim_publication_matches(&key,key.stamp,key.stamp,0));
        assert!(draft.request_motion_preview(key.clone(),visit));
        assert_eq!(draft.take_motion_preview(visit,true,false),Some(key.clone()));
        assert_eq!(draft.review_key(),Some(key));
    }

    #[test]
    fn m28g_relative_trim_witness_never_reseals_pointer_or_absolute_export() {
        let mut draft = TrimModalState::open("synthetic/replay.mp4".into(), "fixture".into(),
            0, 9, clip_trim_action_id()).unwrap();
        let visit=(7,11,3);
        let plus=trim_control_id("point-inc");
        let geometry=Id::new("visible geometry");
        let before=draft.action_view(visit,geometry,"+1ms",false);
        let proof=TrimStepPresentation{control:plus,geometry,label:"+1ms".into(),before};
        let gesture=draft.control_gestures.entry(plus).or_default();
        gesture.observe(1,Some(before),false,false,false);
        assert!(gesture.observe(2,Some(before),true,true,false));
        assert!(draft.place_cursor(1));
        draft.reseal_relative_step(2,visit,plus,Some(&proof));
        let after=draft.action_view(visit,geometry,"+1ms",false);
        assert!(!draft.control_gestures[&plus].continues(3,Some(after)));
        assert!(!draft.control_gestures.get_mut(&plus).unwrap().observe(3,Some(after),false,false,true));
        let export=trim_export_id();
        let old=draft.action_view(visit,geometry,"Export",false);
        draft.control_gestures.entry(export).or_default().observe(3,Some(old),false,false,false);
        assert!(draft.apply_endpoint_edit(false,true,0,0));
        let forged=TrimStepPresentation{control:export,geometry,label:"Export".into(),before:old};
        draft.reseal_relative_step(3,visit,export,Some(&forged));
        assert!(!draft.control_gestures[&export].continues(4,Some(draft.action_view(visit,geometry,"Export",false))));
        assert_eq!(draft.range,checked_trim_range_ms(0,1,9).unwrap());
    }

    #[test]
    fn w38_trim_gesture_cannot_commit_old_draft_or_geometry_after_reopen() {
        let mut gesture=TrimGesture::default();
        let a=Id::new("source-a-rect");
        let b=Id::new("source-b-rect");
        assert!(!gesture.observe(1,None,false,false,false));
        assert!(!gesture.observe(2,Some(a),true,true,false));
        assert!(!gesture.observe(3,Some(a),false,false,true));
        assert!(gesture.observe(4,Some(a),true,true,false));
        assert!(!gesture.observe(5,Some(b),false,false,true));
        assert!(!gesture.observe(6,Some(a),false,false,true));
        assert!(gesture.observe(7,Some(a),true,true,false));
        assert!(!gesture.observe(8,None,false,false,false));
        assert!(!gesture.observe(9,Some(a),false,false,true));
        assert!(gesture.observe(10,Some(a),true,true,false));
        assert!(gesture.observe(11,Some(a),false,true,false));
        assert!(gesture.observe(12,Some(a),false,false,true));
        assert!(!gesture.observe(13,Some(a),false,false,true));
    }

    #[test]
    fn w22_trim_exact_second_projection_and_previous_frame_gate() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("aurora_clip_42_100.mp4");
        std::fs::write(&source, synthetic_movie(20)).unwrap();
        let len = local::media_manager::clip_trim_limit_ms(&mut File::open(&source).unwrap()).unwrap();
        let visible = entry_stamp(source.file_name().unwrap(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let mut draft = TrimModalState::open_bound(source, "Synthetic".into(), 120, len, clip_trim_action_id(), visible).unwrap();
        assert_eq!(len, 20_000);
        let rail = Rect::from_min_max(pos2(120.0, 200.0), pos2(320.0, 244.0));
        assert_eq!(trim_track_ms(rail, 95.0, len), Some(0));
        assert_eq!(trim_track_ms(rail, 460.0, len), Some(20_000));
        assert_eq!(trim_track_ms(rail, f32::NAN, len), None);
        assert_eq!(trim_track_ms(Rect::from_min_size(rail.min, vec2(0.0, 44.0)), 150.0, len), None);
        assert!(draft.record_presentation(12, true));
        assert!(!draft.previously_presented(12), "same egui frame cannot export");
        assert!(draft.previously_presented(13));
        draft.place_cursor(trim_track_ms(rail, 190.0, len).unwrap());
        assert!(draft.set_cursor_endpoint(true));
        assert!(!draft.previously_presented(13));
        draft.place_cursor(trim_track_ms(rail, 260.0, len).unwrap());
        assert!(draft.set_cursor_endpoint(false));
        assert_eq!(draft.range, ClipTrimRangeMs::checked(7_000, 14_000, 20_000).unwrap());
        assert_eq!(draft.range.duration_ms(), 7_000);
        assert_eq!(draft.review_key().unwrap().bounds_ms(), (7000, 14000));
        assert!(!trim_review_presented(true, true, true, true), "drag+A has no export frame");
        assert!(!trim_review_presented(true, false, true, false), "clipped preview has no export frame");
        assert!(!trim_review_presented(true, true, false, false), "revoked source has no export frame");
        assert!(draft.record_presentation(13, trim_review_presented(true, true, true, false)));
        assert!(!draft.previously_presented(13));
        assert!(draft.previously_presented(14));
        draft.record_presentation(14, false);
        assert!(!draft.previously_presented(15), "short-screen reflow must review full frames anew");
        draft.place_cursor(14_000);
        assert!(!draft.set_cursor_endpoint(true), "start cannot land on exclusive end");
        draft.place_cursor(7_000);
        assert!(!draft.set_cursor_endpoint(false), "end cannot land on start");
        draft.step_end(5_000);
        assert_eq!(draft.range.end_ms, 19_000, "old five-second controls preserved");
        let mut gallery = Gallery::default();
        let mut focus = Default::default();
        gallery.begin_trim(&mut focus, draft);
        gallery.cancel_trim(&mut focus);
        assert_eq!(focus.current, Some(clip_trim_action_id()));
        assert!(gallery.trim.is_none());
    }

    #[test]
    fn w09_empty_retry_only_error_same_scope_not_pending() {
        for browse in [false,true]{for same in [false,true]{for pending in [false,true]{
            for failed in [false,true]{
                assert_eq!(media_retry_enabled(browse,same,pending,failed,None),browse&&same&&!pending&&failed);
                assert_eq!(media_retry_enabled(browse,same,pending,failed,Some(ShotError::Missing)),browse&&same&&!pending);
            }
        }}}
        assert_eq!(steam_media_empty_message(MediaTab::All,false,false,None),t!("No items here"));
        assert_eq!(steam_media_empty_message(MediaTab::Screenshots,false,false,None),t!("No screenshots yet"));
        assert_eq!(steam_media_empty_message(MediaTab::Clips,false,false,None),t!("No results"));
    }

    #[test]
    fn trim_modal_enforces_start_less_than_end_and_cancel_default_focus() {
        // Reject non-clip files cleanly.
        assert!(TrimModalState::open(
            PathBuf::from("/tmp/shot.png"),
            "shot.png".into(),
            1024,
            30_000,
            clip_trim_action_id(),
        )
        .is_none());

        let mut trim = TrimModalState::open(
            PathBuf::from("/tmp/clip_01.mp4"),
            "clip_01.mp4".into(),
            8 * 1024 * 1024,
            20_000,
            clip_trim_action_id(),
        )
        .unwrap();
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 0, end_ms: 20_000 });
        assert!(trim.can_export());

        // Stepping start cannot cross or equal end (start < end invariant).
        trim.step_start(15_000);
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 15_000, end_ms: 20_000 });
        trim.step_start(100_000);
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 19_999, end_ms: 20_000 });
        assert!(trim.range.start_ms < trim.range.end_ms);
        assert!(trim.can_export());

        // Stepping end cannot cross or equal start, nor exceed total duration.
        trim.step_end(-50_000);
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 19_999, end_ms: 20_000 });
        trim.step_start(-10_000);
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 9_999, end_ms: 20_000 });
        trim.step_end(-5_000);
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 9_999, end_ms: 15_000 });
        trim.step_end(100_000);
        assert_eq!(trim.range, ClipTrimRangeMs { start_ms: 9_999, end_ms: 20_000 });
        assert!(trim.range.start_ms < trim.range.end_ms);

        // Begin trim modal defaults focus to Cancel, guards carousel, and restores focus on dismiss.
        let mut bp = BigPicture::default();
        let mut gallery = Gallery::default();
        bp.focus.by_pointer = true;
        gallery.step = 1;
        gallery.begin_trim(&mut bp.focus, trim);
        assert_eq!(bp.focus.current, Some(trim_cancel_id()));
        assert!(!bp.focus.by_pointer);
        assert!(gallery.has_open_confirm());
        assert!(!gallery.step_carousel(1, Some(shot_focus_id()), false));
        assert_eq!(gallery.take_carousel_steps(), (0, 0, None));

        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(!gallery.has_open_confirm());
        assert_eq!(gallery.pending_focus, Some(clip_trim_action_id()));
        gallery.apply_pending_focus(&mut bp.focus);
        assert_eq!(bp.focus.current, Some(clip_trim_action_id()));
    }

    #[test]
    fn screenshot_actions_stay_on_the_bar_on_both_skin_layouts() {
        use crate::bigpicture::Dir;
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(720., 400.));
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(control_id(2));
            for (dir, expected) in [(None, 2), (Some(Dir::Right), 3),
                (Some(Dir::Right), 3), (Some(Dir::Left), 2)] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, dir, false);
                    screenshot_action_direction(&mut bp.focus, true, true);
                    let rect = |x, y| Rect::from_min_size(pos2(x, y), vec2(100., 42.));
                    let del = if is_steam_skin(ui.ctx()) { rect(155., 155.) } else { rect(20., 210.) };
                    for (id, bounds) in [(control_id(0), rect(295., 85.)), (control_id(2), rect(20., 155.)),
                                         (control_id(3), del)] {
                        assert!(!bp.focus.item(ui, id, bounds, screen, Place::Page).activated);
                    }
                    bp.focus.end(&[control_id(0)], control_id(0));
                });
                textures.finish(&mut out);
                assert_eq!(bp.focus.current, Some(control_id(expected)));
            }
        }
    }

    #[test]
    fn w26b_media_navigation_does_not_capture_steam_tabs_or_grid() {
        let mut gallery = Gallery::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 120.0));
        let mut bp = BigPicture::default();
        bp.focus.current = Some(media_tab_id(MediaTab::All));
        for (move_right, expected) in [(false, MediaTab::All), (true, MediaTab::Screenshots), (true, MediaTab::Clips)] {
            let dir = (move_right && !gallery.step_carousel(1, bp.focus.current, true))
                .then_some(crate::bigpicture::Dir::Right);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, dir, false);
                for (i, tab) in MediaTab::ALL.iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(10.0 + i as f32 * 115.0, 10.0), vec2(100.0, 44.0));
                    bp.focus.item(ui, media_tab_id(*tab), rect, screen, Place::Page);
                }
            });
            textures.finish(&mut output);
            assert_eq!(bp.focus.current, Some(media_tab_id(expected)));
        }
        assert!(!carousel_owns_arrow(1, 3, false, false, true, true));
        assert!(!carousel_owns_arrow(-1, 3, false, false, false, false));
        assert!(carousel_owns_arrow(-1, 3, false, true, true, false));
        assert!(!carousel_owns_arrow(-1, 1, false, true, false, true));
        assert_eq!(gallery.shoulder_tab(false, true), Some(MediaTab::Screenshots));
        gallery.tab = MediaTab::Screenshots;
        assert_eq!(gallery.shoulder_tab(false, true), Some(MediaTab::Clips));
        gallery.tab = MediaTab::Clips;
        assert_eq!(gallery.shoulder_tab(true, false), Some(MediaTab::Screenshots));
        gallery.fullscreen = true;
        assert_eq!(gallery.shoulder_tab(false, true), None);
    }

    // An indexed sample structure for list/identity tests, not an encoded video.
    fn synthetic_movie(seconds: u32) -> Vec<u8> {
        synthetic_movie_ms(seconds.checked_mul(1000).unwrap())
    }

    fn synthetic_movie_ms(ms: u32) -> Vec<u8> {
        fn boxed(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::from(((body.len() + 8) as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            out
        }
        fn words(tag: &[u8; 4], values: &[u32]) -> Vec<u8> {
            let body: Vec<u8> = values.iter().flat_map(|x| x.to_be_bytes()).collect();
            boxed(tag, &body)
        }
        let mut mvhd = vec![0; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&ms.to_be_bytes());
        let mut tkhd = vec![0; 84];
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        let mut mdhd = vec![0; 24];
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&ms.to_be_bytes());
        let mut hdlr = vec![0; 24];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut entry = vec![0; 78];
        entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        let stsd = boxed(b"stsd", &[vec![0,0,0,0,0,0,0,1],boxed(b"avc1", &entry)].concat());
        let dref = boxed(b"dref", &[vec![0,0,0,0,0,0,0,1],words(b"url ", &[1])].concat());
        let stbl = boxed(b"stbl", &[
            stsd, words(b"stts", &[0,1,1,ms]), words(b"stsc", &[0,1,1,1,1]),
            words(b"stsz", &[0,4,1]), words(b"stco", &[0,1,0]),
        ].concat());
        let minf = boxed(b"minf", &[words(b"vmhd", &[1,0,0]),boxed(b"dinf", &dref),stbl].concat());
        let mdia = boxed(b"mdia", &[boxed(b"mdhd", &mdhd),boxed(b"hdlr", &hdlr),minf].concat());
        let trak = boxed(b"trak", &[boxed(b"tkhd", &tkhd),mdia].concat());
        let mut data = boxed(b"ftyp", b"isom\0\0\0\0");
        data.extend(boxed(b"moov", &[boxed(b"mvhd", &mvhd),trak].concat()));
        let start = (data.len() + 8) as u32;
        let at = data.windows(4).position(|window| window == b"stco").unwrap();
        data[at+12..at+16].copy_from_slice(&start.to_be_bytes());
        data.extend(boxed(b"mdat", &[1,2,3,4]));
        data
    }

    #[test]
    fn w115_media_primary_album_requires_payload_before_listing_or_decoding_a_clip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = location(tmp.path(), 7, 42).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let movie = synthetic_movie(3);
        let mut undersized = movie[..movie.len()-12].to_vec();
        undersized.extend_from_slice(b"\x00\x00\x00\x09mdatX");
        let segment = b"\x00\x00\x00\x10stypmsdh\x00\x00\x00\x00\x00\x00\x00\x08moof\x00\x00\x00\x09mdatX";
        for (name, bytes) in [
            ("whole.mp4", movie.as_slice()),
            ("chunk.m4s", segment.as_slice()),
            ("renamed-fragment.mp4", segment.as_slice()),
            ("metadata-only.mp4", &movie[..movie.len() - 12]),
            ("truncated.mp4", &movie[..movie.len() - 1]),
            ("undersized.mp4", undersized.as_slice()),
        ] {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        std::os::unix::fs::symlink(dir.join("whole.mp4"), dir.join("alias.mp4")).unwrap();
        let album = scan_filtered_with_recordings(
            tmp.path(), 7, 42, false, SortOrder::Name, MediaTab::Clips, None,
        ).unwrap().unwrap();
        assert_eq!(album.names, vec![std::ffi::OsString::from("whole.mp4")]);
        assert_eq!(album.durations, vec![Some(3_000)]);
        let listed_duration_ms = album.durations[0];
        let dir_fd = album.dir.unwrap();
        let (_, result) = decode_entry(&dir_fd, &dir, std::ffi::OsStr::new("renamed-fragment.mp4"),
            &mut |_, _| panic!("unverified payload must not reach thumbnail"));
        assert!(matches!(result, Err(ShotError::Corrupt)));
        let (_, result) = decode_entry(&dir_fd, &dir, std::ffi::OsStr::new("undersized.mp4"),
            &mut |_, _| panic!("declared sample exceeds mdat; no thumbnail"));
        assert!(matches!(result, Err(ShotError::Corrupt)));
        let mut thumbnail_calls = 0;
        let (_, result) = decode_entry(&dir_fd, &dir, std::ffi::OsStr::new("whole.mp4"), &mut |_, _| {
            thumbnail_calls += 1;
            None
        });
        let decoded_duration_ms = result.ok().map(|(_, _, limit)| limit);
        assert_eq!(thumbnail_calls, 1);
        assert_eq!(decoded_duration_ms, Some(Some(3_000)));
        assert_eq!(decoded_duration_ms, Some(listed_duration_ms));
    }

    #[test]
    fn w26b_global_album_indexes_imports_and_only_current_account_screenshots() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("steam");
        let rec = temp.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        std::fs::write(rec.join("local-import.mp4"), synthetic_movie(3)).unwrap();
        std::os::unix::fs::symlink(rec.join("local-import.mp4"), rec.join("linked.mkv")).unwrap();
        for (owner, app) in [(7, 10), (7, 20), (8, 20)] {
            let dir = location(&root, owner, app).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("same.png"), b"shot").unwrap();
        }
        let album = scan_filtered_with_recordings(&root, 7, 0, false, SortOrder::Name,
            MediaTab::All, Some(&rec)).unwrap().unwrap();
        let paths: Vec<_> = (0..album.names.len()).filter_map(|i| album.entry_path(i)).collect();
        assert_eq!(paths.len(), 3);
        assert!(paths.contains(&rec.join("local-import.mp4")));
        for game in [10, 20] { assert!(paths.contains(&location(&root, 7, game).unwrap().join("same.png"))); }
        let clips = scan_filtered_with_recordings(&root, 7, 0, false, SortOrder::Name,
            MediaTab::Clips, Some(&rec)).unwrap().unwrap();
        assert_eq!(clips.current_local_path(), Some(rec.join("local-import.mp4")));
    }

    #[test]
    fn scan_filtered_merges_aurora_recordings_dir_and_rejects_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let steam_root = tmp.path().join("steam");
        let rec_dir = tmp.path().join("recordings");
        let outside_dir = tmp.path().join("outside");
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let clip_a = rec_dir.join("aurora_clip_70300_1700000100.mp4");
        let replay_a = rec_dir.join("aurora_replay_70300_1700000200.mkv");
        let other_game = rec_dir.join("aurora_clip_553420_1700000300.mp4");
        let outside_clip = outside_dir.join("escape.mp4");
        std::fs::write(&clip_a, synthetic_movie(3)).unwrap();
        std::fs::write(&replay_a, synthetic_movie(3)).unwrap();
        std::fs::write(&other_game, synthetic_movie(3)).unwrap();
        std::fs::write(&outside_clip, b"outside-secret").unwrap();
        std::os::unix::fs::symlink(&outside_clip, rec_dir.join("aurora_clip_70300_1700000400.mp4"))
            .unwrap();

        // Works even before the Steam screenshots directory exists!
        let clips_only = scan_filtered_with_recordings(
            &steam_root,
            42,
            70300,
            false,
            SortOrder::Newest,
            MediaTab::Clips,
            Some(&rec_dir),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            clips_only.names,
            [
                std::ffi::OsString::from("aurora_replay_70300_1700000200.mkv"),
                std::ffi::OsString::from("aurora_clip_70300_1700000100.mp4"),
            ]
        );
        assert_eq!(clips_only.current_local_path(), Some(replay_a.clone()));
        assert_eq!(clips_only.current_root_path(), Some(rec_dir.as_path()));
        assert_eq!(clips_only.current_kind(), Some(MediaKind::Clip));

        // Now add a real screenshot and verify `All` merges both while `Screenshots` excludes recordings.
        let shots_dir = location(&steam_root, 42, 70300).unwrap();
        std::fs::create_dir_all(&shots_dir).unwrap();
        std::fs::write(shots_dir.join("20261217120000_1.png"), b"fake-png").unwrap();

        let all_album = scan_filtered_with_recordings(
            &steam_root,
            42,
            70300,
            false,
            SortOrder::Name,
            MediaTab::All,
            Some(&rec_dir),
        )
        .unwrap()
        .unwrap();
        assert_eq!(all_album.names.len(), 3);

        let shots_only = scan_filtered_with_recordings(
            &steam_root,
            42,
            70300,
            false,
            SortOrder::Name,
            MediaTab::Screenshots,
            Some(&rec_dir),
        )
        .unwrap()
        .unwrap();
        assert_eq!(shots_only.names, [std::ffi::OsString::from("20261217120000_1.png")]);

        // Symlinked recordings root is safely ignored (never escapes).
        let link_rec = tmp.path().join("link_recordings");
        std::os::unix::fs::symlink(&rec_dir, &link_rec).unwrap();
        let via_link = scan_filtered_with_recordings(
            &steam_root,
            42,
            70300,
            false,
            SortOrder::Name,
            MediaTab::Clips,
            Some(&link_rec),
        )
        .unwrap()
        .unwrap();
        assert!(via_link.names.is_empty());
    }

    #[test]
    fn clip_thumbnail_cache_key_and_path_safety() {
        let s1 = FileStamp(10, 200, 4096, 1_700_000_000, 123, (0, 0));
        let s2 = FileStamp(10, 200, 4096, 1_700_000_001, 123, (0, 0));
        let seconds = FileStamp(10, 200, 4096, 1_700_000_000, 123, (1, 0));
        let nanos = FileStamp(10, 200, 4096, 1_700_000_000, 123, (0, 1));
        assert_ne!(clip_thumbnail_cache_key(s1), clip_thumbnail_cache_key(seconds));
        assert_ne!(clip_thumbnail_cache_key(s1), clip_thumbnail_cache_key(nanos));
        assert_ne!(clip_thumbnail_cache_key(s1), clip_thumbnail_cache_key(s2));
        assert_eq!(
            clip_thumbnail_cache_key(s1),
            "thumb_10_200_4096_1700000000_123_0_0.jpg"
        );

        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("synthetic.mp4");
        std::fs::write(&file, b"synthetic").unwrap();
        let meta = std::fs::symlink_metadata(&file).unwrap();
        use std::os::unix::fs::MetadataExt;
        let current = entry_stamp(file.file_name().unwrap(), &meta).unwrap();
        assert_eq!(current.5, (meta.ctime(), meta.ctime_nsec()));
        assert_eq!(stamp(&meta), Some(current));
        let cache_dir = tmp.path().join("clip-thumbs");
        let p = clip_thumbnail_cache_path(&cache_dir, s1).unwrap();
        assert_eq!(p, cache_dir.join("thumb_10_200_4096_1700000000_123_0_0.jpg"));

        // Relative and traversal paths rejected.
        assert!(clip_thumbnail_cache_path(Path::new("relative/cache"), s1).is_none());
        assert!(clip_thumbnail_cache_path(&tmp.path().join("a/../b"), s1).is_none());

        // Symlinked cache directory rejected.
        let link_cache = tmp.path().join("link-cache");
        std::os::unix::fs::symlink(&cache_dir, &link_cache).unwrap();
        assert!(clip_thumbnail_cache_path(&link_cache, s1).is_none());

        // Symlinked thumbnail file inside valid cache dir rejected.
        let outside = tmp.path().join("outside.jpg");
        std::fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, &p).unwrap();
        assert!(clip_thumbnail_cache_path(&cache_dir, s1).is_none());
    }

    #[test]
    fn clip_player_priority_includes_ffplay_last() {
        let available = |names: &[&str]| find_clip_player_with(|name| {
            names.contains(&name).then(|| PathBuf::from(name))
        });
        assert_eq!(available(&["ffplay", "gst-play-1.0", "mpv"]), Some(ClipPlayer::Mpv("mpv".into())));
        assert_eq!(available(&["ffplay", "gst-play-1.0"]), Some(ClipPlayer::GstPlay("gst-play-1.0".into())));
        assert_eq!(available(&["ffplay"]), Some(ClipPlayer::Ffplay("ffplay".into())));
        assert_eq!(available(&[]), None);
    }

    #[test]
    fn ffplay_argv_keeps_one_literal_clip_after_option_terminator() {
        let clip = Path::new("-clip with spaces.mp4");
        let cmd = build_clip_player_command(&ClipPlayer::Ffplay("ffplay".into()), clip);
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["-hide_banner", "-nostats", "-fs", "-autoexit", "-loglevel", "error", "--", "-clip with spaces.mp4"]);
    }

    #[test]
    fn scoped_playback_back_needs_a_neutral_edge_and_honors_swap() {
        let mut armed = std::collections::HashSet::new();
        let mut frame = |buttons: &[(&str, u16)], swap| playback_back_edge(&mut armed, buttons.iter().copied(), swap);
        assert!(!frame(&[("one", 0x2000)], false)); // was already held when the player opened
        assert!(!frame(&[("one", 0)], false));
        assert!(frame(&[("one", 0x2000)], false));
        assert!(!frame(&[("one", 0x2000)], false));
        assert!(!frame(&[], true)); // disconnect forgets any armed device
        assert!(!frame(&[("two", 0x1000)], true));
        assert!(!frame(&[("two", 0x2000)], true));
        assert!(frame(&[("two", 0x1000)], true));
    }

    #[test]
    fn g17_08_media_player_reaps_child_on_back_and_restores_clip_focus() {
        // Model a worker, gallery replacement, and an already-reordered clip with
        // only an injected child, synthetic files and channels: no player or pad.
        let tmp = tempfile::tempdir().unwrap();
        let rec = tmp.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        let source = rec.join("aurora_clip_42_100.mp4");
        std::fs::write(&source, synthetic_movie(3)).unwrap();
        std::fs::write(rec.join("aurora_clip_42_200.mp4"), synthetic_movie(2)).unwrap();
        let album = scan_filtered_with_recordings(&tmp.path().join("not-opened"), 7, 42, false,
            SortOrder::Newest, MediaTab::Clips, Some(&rec)).unwrap().unwrap();
        let busy = AtomicBool::new(false);
        let lease = PlayerLease::take(&busy).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, result) = oneshot::channel();
        let mut gallery = Gallery { album: Some(album), pending_playback: Some(PendingPlayback {
            origin: steam_tile_id(0), tile_source: Some(source), result, cancel: Arc::clone(&cancel)
        }), ..Gallery::default() };
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.finish_playback().is_none());
        assert!(PlayerLease::take(&busy).is_none());
        let mut reaped = 0;
        let result = wait_for_owned_player(&mut reaped, &cancel, |_| panic!("cancel before poll"),
            |n| { *n += 1; Ok(()) }).unwrap();
        assert_eq!((result, reaped), (None, 1));
        drop(lease);
        tx.send(Ok(())).unwrap();
        assert_eq!(gallery.finish_playback(), Some((steam_tile_id(1), None)));
        assert_eq!(gallery.select_index, Some(1));
        assert!(PlayerLease::take(&busy).is_some());
    }

    #[test]
    fn playback_back_keeps_origin_and_losing_gallery_cancels_worker() {
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx, result) = oneshot::channel();
        let origin = clip_play_action_id();
        let mut gallery = Gallery::default();
        gallery.pending_playback = Some(PendingPlayback { origin, tile_source: None, cancel: Arc::clone(&cancel), result });
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert_eq!(gallery.pending_focus, Some(origin));
        assert!(cancel.load(Ordering::Acquire));
        assert!(gallery.pending_playback.is_some()); // no overlapping launch before the reap
        cancel.store(false, Ordering::Release);
        drop(gallery);
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn cancelled_player_is_reaped_and_decode_errors_are_distinct_from_normal_exit() {
        let cancel = AtomicBool::new(false);
        let mut sleeper = std::process::Command::new("sleep");
        sleeper.arg("10");
        let mut child = ClipChild::spawn(sleeper).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                cancel.store(true, Ordering::Release);
            });
            assert!(wait_clip_player(&mut child, &cancel).unwrap().is_none());
        });
        assert!(child.reaped);
        assert!(child.child.try_wait().unwrap().is_some());
        let cmd = |script: &str| {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", script]);
            c
        };
        cancel.store(false, Ordering::Release);
        assert!(run_clip_player(cmd("exit 0"), true, &cancel).is_ok());
        assert!(run_clip_player(cmd("exit 1"), false, &cancel).is_err());
        assert!(run_clip_player(cmd("echo decoder-error >&2; exit 0"), true, &cancel).is_err());
        cancel.store(true, Ordering::Release);
        assert!(run_clip_player(cmd("exit 1"), true, &cancel).is_ok());
    }

    #[test]
    fn w52_published_trim_replacement_cannot_claim_the_new_occupant() {
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        let output = rec.join("aurora_clip_42_100_trim_1_3.mp4");
        let next = rec.join(".replacement.mp4");
        std::fs::write(&output, synthetic_movie(2)).unwrap();
        std::fs::write(&next, synthetic_movie(2)).unwrap();
        let expected = recording::TrimSourceStamp::read(&output).unwrap();
        let mut album = scan_filtered_with_recordings(&dir.path().join("steam"), 7, 42, false,
            SortOrder::Name, MediaTab::Clips, Some(&rec)).unwrap().unwrap();
        assert_eq!(album.names.len(), 1);
        let before = std::fs::metadata(&output).unwrap();
        File::open(&next).unwrap().set_times(
            std::fs::FileTimes::new().set_modified(before.modified().unwrap()),
        ).unwrap();
        let result = album.load_published_trim_with(0, expected, |path, _| {
            assert_eq!(path, output);
            std::fs::rename(&next, path).unwrap();
            Some(egui::ColorImage::filled([1, 1], Color32::RED))
        }, &|| true);
        assert!(matches!(result, Err(ShotError::Missing)));
        assert!(album.inspected.is_none() && album.selected_id.is_none());
        let after = std::fs::metadata(&output).unwrap();
        assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()));
        assert!(matches!(album.load_trim_return_with(Some(&output), expected, None,
            |_, _| panic!("replaced output cannot decode"), &|| true), (Err(ShotError::Missing), false)));
        assert!(album.current_local_path().is_none());
    }

    #[test]
    fn published_trim_refreshes_selected_index_thumbnail_duration_and_source_digest_together() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        let source = rec.join("aurora_clip_42_100.mp4");
        let output = rec.join("aurora_clip_42_100_trim_1_3.mp4");
        std::fs::write(&source, synthetic_movie(4)).unwrap();
        let hash = Sha256::digest(std::fs::read(&source).unwrap());
        let before = recording::TrimSourceStamp::read(&source).unwrap();
        let scan = || scan_filtered_with_recordings(&dir.path().join("steam"), 7, 42, false,
            SortOrder::Name, MediaTab::Clips, Some(&rec)).unwrap().unwrap();
        let original = scan();
        assert_eq!(original.names.len(), 1);
        let origin = MediaD01Origin::capture(&original, 0).unwrap();
        std::fs::write(&output, synthetic_movie(2)).unwrap();
        // Two unrelated arrivals reorder the index after the draft was opened.
        let other = rec.join("aurora_clip_42_90.mp4");
        let another = rec.join("aurora_clip_42_300.mp4");
        for path in [&other, &another] { std::fs::write(path, synthetic_movie(3)).unwrap(); }
        let done = TrimCompletion { source: source.clone(), before, output: output.clone(),
            published: recording::TrimSourceStamp::read(&output).unwrap() };
        let want = done.verified_path().unwrap();
        let mut album = scan();
        assert_eq!(album.names.len(), 4);
        for path in [&other, &another] {
            assert!((0..album.names.len()).any(|i| album.entry_path(i).as_ref() == Some(path)));
        }
        let output_at = (0..album.names.len()).find(|&i| album.entry_path(i).as_ref() == Some(&output)).unwrap();
        album.durations[output_at] = Some(99_000); // stale metadata cannot win at preview delivery
        let mut keyed = None;
        let (image, focused) = album.load_trim_return_with(Some(&want), done.published, Some(&origin), |path, stamp| {
            assert_eq!(path, output);
            keyed = Some(clip_thumbnail_cache_key(stamp));
            Some(egui::ColorImage::filled([2, 1], Color32::RED))
        }, &|| true);
        assert!(focused);
        assert_eq!(album.at, output_at);
        let image = image.unwrap().unwrap();
        assert_eq!(image.pixels, vec![Color32::RED; 2]);
        assert_eq!(album.durations[album.at], Some(2_000));
        assert_eq!(album.durations[origin.requested_index(&album).unwrap()], Some(4_000));
        assert_eq!(album.current_local_path(), Some(output));
        assert_eq!(keyed, album.inspected.map(clip_thumbnail_cache_key));
        assert!(album.publication_clip_current());
        assert_ne!(keyed, entry_stamp(source.file_name().unwrap(), &source.metadata().unwrap()).map(clip_thumbnail_cache_key));
        assert_eq!(Sha256::digest(std::fs::read(source).unwrap()), hash);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gallery_back_stops_the_owned_player_and_its_stderr_holding_helper() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_path = tmp.path().join("synthetic-helper");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 15 & echo $! > \"$1\"; wait", "synthetic-player"]).arg(&pid_path);
        let (tx, rx) = oneshot::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut gallery = Gallery { pending_playback: Some(PendingPlayback { origin: clip_play_action_id(),
            tile_source: None, result: rx, cancel: Arc::clone(&cancel) }), ..Gallery::default() };
        let stop = Arc::clone(&cancel);
        let worker = std::thread::spawn(move || { let _ = tx.send(run_clip_player(cmd, true, &stop)); });
        let start = std::time::Instant::now();
        let helper: u32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_path).ok().and_then(|p| p.trim().parse().ok()) { break pid; }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(gallery.pending_playback.is_some()); // cannot overlap another player until it is reaped
        worker.join().unwrap();
        assert_eq!(gallery.finish_playback(), Some((clip_play_action_id(), None)));
        // Only a reaped or already-dead child may remain; init may not have collected its zombie yet.
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{helper}/stat")) {
            assert!(stat.rsplit_once(") ").is_some_and(|(_, tail)| tail.starts_with("Z ") || tail.starts_with("X ")));
        }
    }

    #[test]
    fn original_tile_is_resolved_after_reordering_on_end_cancel_or_decode_error() {
        let tmp = tempfile::tempdir().unwrap();
        let rec = tmp.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        let paths = [rec.join("aurora_clip_42_100.mp4"), rec.join("aurora_clip_42_200.mp4")];
        for path in &paths { std::fs::write(path, synthetic_movie(3)).unwrap(); }
        let initial = scan_filtered_with_recordings(&tmp.path().join("steam"), 7, 42, false,
            SortOrder::Newest, MediaTab::Clips, Some(&rec)).unwrap().unwrap();
        let mut g = Gallery { album: Some(initial), ..Gallery::default() };
        let album = g.album.as_ref().unwrap();
        let wanted = album.entry_path(1).unwrap();
        let origin = steam_tile_id(0); // its index before reordering
        let decode = t!("This video can't be played");
        for (cancelled, result, notice) in [(false, Ok(()), None), (true, Err(decode), None),
            (false, Err(decode), Some(decode))] {
            let (tx, rx) = oneshot::channel();
            g.pending_playback = Some(PendingPlayback { origin, tile_source: Some(wanted.clone()),
                cancel: Arc::new(AtomicBool::new(cancelled)), result: rx });
            assert!(g.finish_playback().is_none());
            tx.send(result).unwrap();
            assert_eq!(g.finish_playback(), Some((steam_tile_id(1), notice)));
            assert_eq!(g.pending_focus, Some(steam_tile_id(1)));
            assert_eq!(g.select_index, Some(1));
            assert!(g.pending_playback.is_none());
        }
        let (tx, rx) = oneshot::channel();
        g.pending_playback = Some(PendingPlayback { origin, tile_source: Some(rec.join("gone.mp4")),
            cancel: Arc::new(AtomicBool::new(false)), result: rx });
        drop(tx);
        assert_eq!(g.finish_playback(), Some((control_id(4), Some(t!("Clip playback worker stopped unexpectedly")))));
    }

    #[test]
    fn trim_completion_refuses_source_alias_truncation_and_out_of_album_result() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("aurora_clip_42_100.mp4");
        let out = root.path().join("aurora_clip_42_100_trim_0_1.mp4");
        std::fs::write(&source, synthetic_movie(4)).unwrap();
        let before = recording::TrimSourceStamp::read(&source).unwrap();
        std::fs::write(&out, synthetic_movie(2)).unwrap();
        let published = recording::TrimSourceStamp::read(&out).unwrap();
        let result = |output: &Path| TrimCompletion { source: source.clone(), before, output: output.to_owned(), published };
        assert_eq!(result(&out).verified_path(), Ok(out.clone()));
        assert!(result(&source).verified_path().is_err());
        assert!(result(&root.path().join("other/foreign.mp4")).verified_path().is_err());
        std::fs::write(&out, b"replacement output at the same name").unwrap();
        assert_eq!(recording::TrimSourceStamp::read(&source).unwrap(), before);
        assert!(result(&out).verified_path().is_err());
        let alias = root.path().join("alias.mp4");
        std::fs::hard_link(&source, &alias).unwrap();
        let fresh = recording::TrimSourceStamp::read(&source).unwrap();
        assert!(fresh.checked_output(&source, &alias).is_err());
        std::fs::write(&source, b"x").unwrap();
        assert!(result(&out).verified_path().is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn natural_player_exit_releases_inherited_stderr_and_reaps_owned_leader() {
        // A private helper inherited stderr; joining the reader before closing
        // the player's group would wait for its full timeout after the leader exited.
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 8 & exit 0"]);
        let start = std::time::Instant::now();
        assert!(run_clip_player(cmd, true, &AtomicBool::new(false)).is_ok());
        assert!(start.elapsed() < Duration::from_secs(5));
        // A dropped guard must also reap its own direct child, without the normal poll path.
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("8");
        let child = ClipChild::spawn(cmd).unwrap();
        let pid = child.child.id() as libc::pid_t;
        drop(child);
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
    }

    #[test]
    fn ffplay_error_stream_catches_zero_exit_decode_failure() {
        assert!(!ffplay_reported_error(&b"\r\n"[..]).unwrap());
        let mut stderr = vec![b' '; 3000];
        stderr.extend_from_slice(b"Invalid data found when processing input\n");
        assert!(ffplay_reported_error(&stderr[..]).unwrap());
    }

    #[test]
    fn no_provider_reports_unavailable_not_corrupt_file_error() {
        assert!(!player::can_offer(None, false));
        assert_eq!(player::disabled_reason(), t!("Unavailable"));
        assert_ne!(player::disabled_reason(), t!("This video can't be played"));
    }

    #[test]
    fn w52_trim_publication_preserves_filter_and_requires_scoped_unique_index_row() {
        let tmp = tempfile::tempdir().unwrap();
        let output = tmp.path().join("aurora_clip_42_100_trim_1_2.mp4");
        std::fs::write(&output, synthetic_movie(1)).unwrap();
        let stamp = recording::TrimSourceStamp::read(&output).unwrap();
        let mut gallery = Gallery {
            scope: Some((1, 42, PathBuf::from("/synthetic"))),
            tab: MediaTab::Screenshots,
            sort: SortOrder::Oldest,
            ..Gallery::default()
        };
        gallery.queue_trim_output(output.clone(), stamp, 42);
        assert_eq!(gallery.tab, MediaTab::Screenshots);
        assert!(gallery.pending_focus_clip.is_none());
        for tab in [MediaTab::All, MediaTab::Clips] {
            gallery.tab = tab;
            gallery.queue_trim_output(output.clone(), stamp, 42);
            assert_eq!(gallery.tab, tab);
            assert_eq!(gallery.sort, SortOrder::Oldest);
            assert_eq!(gallery.pending_focus_clip.take(), Some(output.clone()));
            assert_eq!(gallery.pending_trim_stamp.take(), Some(stamp));
        }
        gallery.queue_trim_output(output.clone(), stamp, 77);
        assert!(gallery.pending_focus_clip.is_none());
        gallery.shared = true;
        gallery.queue_trim_output(output.clone(), stamp, 42);
        assert!(gallery.pending_focus_clip.is_none());

        let namesake = tmp.path().join("other").join(output.file_name().unwrap());
        let primary = (0, Some(EntrySource::Primary), Some(namesake));
        let exact = (8, Some(EntrySource::Recordings), Some(output.clone()));
        assert_eq!(unique_trim_output_index(&output, [primary.clone(), exact.clone()]), Some(8));
        assert_eq!(unique_trim_output_index(&output, [primary]), None);
        assert_eq!(unique_trim_output_index(&output, [exact.clone(), exact]), None);
    }

    #[test]
    fn w52_trim_output_reveal_uses_exact_visible_shelf_row_at_each_scale() {
        let out = synthetic_strip_row("recordings/out.mp4", 31, 23);
        let before = synthetic_strip_row("recordings/new.mp4", 32, 0);
        let namesake = synthetic_strip_row("other/out.mp4", 31, 1);
        let replacement = synthetic_strip_row("recordings/out.mp4", 33, 2);
        let mut g = Gallery { preview_visit: Some(6), pending_focus: Some(namesake.focus_id()),
            ..Gallery::default() };
        g.reveal_trim_output(out.focus_id());
        assert!(g.pending_focus.is_none());
        let plan = g.steam_shelf_return.unwrap();
        assert!(plan.live_for(6) && !plan.live_for(7));
        assert_eq!(plan.resolve(&[&before, &namesake, &replacement], false).1, None);
        let (tile, position, placement) = plan.resolve(&[&before, &namesake, &replacement, &out], false);
        assert_eq!((tile, position), (out.focus_id(), Some(3)));
        for scale in [0.85, 1.0, 1.5] {
            let view = 265.0;
            let bounds = (480.0 * scale, 565.0 * scale);
            let offset = steam_shelf_restore_offset(0.0, view, 900.0 * scale, Some(bounds), placement);
            assert!(bounds.0 >= offset && bounds.1 <= offset + view);
        }
    }

    #[test]
    fn w52_trim_output_missing_or_replaced_returns_only_to_original_asset() {
        let tmp = tempfile::tempdir().unwrap();
        let rec = tmp.path().join("recordings");
        std::fs::create_dir(&rec).unwrap();
        let source = rec.join("aurora_clip_42_100.mp4");
        let output = rec.join("aurora_clip_42_100_trim_1_3.mp4");
        std::fs::write(&source, synthetic_movie(4)).unwrap();
        let scan = || scan_filtered_with_recordings(&tmp.path().join("steam"), 7, 42, false,
            SortOrder::Oldest, MediaTab::All, Some(&rec)).unwrap().unwrap();
        let before = scan();
        let origin = MediaD01Origin::capture(&before, 0).unwrap();
        std::fs::write(&output, synthetic_movie(2)).unwrap();
        let stamp = recording::TrimSourceStamp::read(&output).unwrap();
        let mut absent = before;
        let (image, focused) = absent.load_trim_return_with(Some(&output), stamp, Some(&origin),
            |path, _| { assert_eq!(path, source); None }, &|| true);
        assert!(image.is_ok() && !focused);
        assert_eq!(absent.current_local_path().as_ref(), Some(&source));

        let other = rec.join("aurora_clip_42_110.mp4");
        std::fs::write(&other, synthetic_movie(3)).unwrap();
        let replacement = rec.join(".replacement.mp4");
        std::fs::write(&replacement, synthetic_movie(1)).unwrap();
        std::fs::rename(&replacement, &output).unwrap();
        let mut replaced = scan();
        let (image, focused) = replaced.load_trim_return_with(Some(&output), stamp, Some(&origin),
            |path, _| { assert_eq!(path, source); None }, &|| true);
        assert!(image.is_ok() && !focused);
        assert_eq!(replaced.current_local_path().as_ref(), Some(&source));
        // The same source witness is also the only allowed late-delivery
        // restoration. Keep the verified inventory entries and exact focus.
        let mut late = scan();
        assert!(late.recover_trim_origin_from(&absent));
        assert_eq!(late.current_local_path().as_ref(), Some(&source));
        let mut gallery = Gallery { preview_visit: Some(12), ..Gallery::default() };
        gallery.reveal_trim_output(late.tile_focus_id(late.at));
        let original_tile = gallery.steam_shelf_return.take().unwrap().tile;
        assert_eq!(original_tile, Some(absent.tile_focus_id(absent.at)));

        std::fs::write(&replacement, synthetic_movie(5)).unwrap();
        std::fs::rename(&replacement, &source).unwrap();
        let mut no_origin = scan();
        let (image, focused) = no_origin.load_trim_return_with(Some(&output), stamp, Some(&origin),
            |_, _| panic!("neither replacement may inherit the old review"), &|| true);
        assert!(matches!(image, Err(ShotError::Missing)) && !focused);
        assert!(no_origin.current_local_path().is_none());
        assert!(no_origin.current_kind().is_none() && no_origin.review_stamp().is_none());
        assert!(no_origin.label.is_empty() && no_origin.selected_id.is_none());
        assert_eq!(no_origin.at, usize::MAX);
        assert!(no_origin.names.len() >= 3, "deselect, do not erase unrelated inventory");
        assert!(!no_origin.recover_trim_origin_from(&absent));
        assert!(no_origin.current_local_path().is_none());
        gallery.shot_error = Some(ShotError::Missing);
        gallery.album = Some(no_origin);
        assert!(gallery.trim_selection_absent());
        gallery.album = None;
        assert!(gallery.trim_selection_absent(), "a lost root is not a new selection");
        gallery.reveal_trim_return(None);
        let unrelated = synthetic_strip_row("recordings/unrelated.mp4", 900, 0);
        let pose = gallery.steam_shelf_return.take().unwrap();
        assert!(pose.live_for(12));
        assert_eq!(pose.resolve(&[&unrelated],false),
            (steam_shelf_neutral_focus(false),None,None));
    }

    #[test]
    fn deleted_tile_chooses_surviving_neighbor_not_another_roots_namesake() {
        let paths = ["/primary/a.mp4", "/recordings/b.mp4", "/recordings/neighbor.mp4"];
        let lookup = |name: &str| take_clip_focus_index(&mut Some(PathBuf::from(name)),
            paths.iter().map(|p| Some(PathBuf::from(p))));
        assert_eq!(selection_indices(paths.len(), lookup("/recordings/a.mp4"), 0, 0,
            lookup("/recordings/neighbor.mp4")), 2);
    }

    #[test]
    fn new_clip_focus_matches_full_path_only_once_after_reordering() {
        let mut pending = Some(PathBuf::from("/recordings/new.mp4"));
        let paths = || ["/other/new.mp4", "/recordings/old.mp4", "/recordings/new.mp4"]
            .into_iter().map(|p| Some(PathBuf::from(p)));
        assert_eq!(take_clip_focus_index(&mut pending, paths()), Some(2));
        assert_eq!(take_clip_focus_index(&mut pending, paths()), None);
        pending = Some(PathBuf::from("/foreign/new.mp4"));
        assert_eq!(take_clip_focus_index(&mut pending, paths()), None);
        assert!(pending.is_none());
    }

    #[test]
    fn clip_player_command_builds_expected_mpv_and_gst_play_args() {
        let clip = Path::new("/tmp/aurora_clip_70300_1700000100.mp4");
        let mpv_cmd = build_clip_player_command(&ClipPlayer::Mpv(PathBuf::from("/usr/bin/mpv")), clip);
        let mpv_args: Vec<_> = mpv_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            mpv_args,
            vec!["--fs", "--no-terminal", "--keep-open=no", "--osc=yes", "--", "/tmp/aurora_clip_70300_1700000100.mp4"]
        );

        let gst_cmd =
            build_clip_player_command(&ClipPlayer::GstPlay(PathBuf::from("/usr/bin/gst-play-1.0")), clip);
        let gst_args: Vec<_> = gst_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            gst_args,
            vec!["--interactive", "/tmp/aurora_clip_70300_1700000100.mp4"]
        );
    }

    #[test]
    fn clip_thumbnail_source_uses_validated_real_path_not_proc_fd() {
        let tmp = tempfile::tempdir().unwrap();
        let rec_dir = std::fs::canonicalize(tmp.path()).unwrap().join("recordings");
        std::fs::create_dir_all(&rec_dir).unwrap();
        let clip_name = std::ffi::OsStr::new("aurora_clip_70300_1700000100.mp4");
        let clip_path = rec_dir.join(clip_name);
        std::fs::write(&clip_path, b"fake-mp4-bytes").unwrap();

        let dir_fd = open_dir_no_symlinks(&rec_dir).unwrap().unwrap();
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(fd(&dir_fd).join(clip_name))
            .unwrap();
        let meta = opened.metadata().unwrap();

        let resolved = resolve_validated_clip_path(&rec_dir, clip_name, &meta)
            .expect("valid real clip file must resolve");
        assert_eq!(resolved, clip_path);
        assert!(
            !resolved.starts_with("/proc/self/fd"),
            "clip path passed to ffmpeg must never be a /proc/self/fd path: {}",
            resolved.display()
        );

        // Replacing the file on disk with a different inode fails identity validation.
        let other = rec_dir.join("other.mp4");
        std::fs::write(&other, b"different-inode").unwrap();
        std::fs::rename(&other, &clip_path).unwrap();
        assert!(
            resolve_validated_clip_path(&rec_dir, clip_name, &meta).is_none(),
            "inode mismatch must be rejected"
        );
    }

    #[test]
    fn media_filter_dropdown_layout_and_dismiss_restore_filter_focus() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let layout = layout_steam_media_stage(bounds, 6, 1.5);
        let rows = steam_skin_views::layout_media_filter_dropdown(
            layout.filter_pill_rect,
            5,
            bounds,
            1.5,
        );
        assert_eq!(rows.len(), 5);
        for (i, row) in rows.iter().enumerate() {
            assert!(row.height() >= MIN_MEDIA_ACTION_PILL_HEIGHT);
            assert!(row.left() >= bounds.left() - 1e-2);
            assert!(row.right() <= bounds.right() + 1e-2);
            assert!(row.top() >= layout.filter_pill_rect.bottom());
            if i + 1 < rows.len() {
                assert!(row.bottom() <= rows[i + 1].top() + 1e-3, "dropdown rows must not overlap");
            }
        }

        let mut gallery = Gallery {
            filter_dropdown_open: true,
            ..Default::default()
        };
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(!gallery.filter_dropdown_open);
        assert_eq!(gallery.pending_focus, Some(control_id(0)));
    }

    #[test]
    fn re3_media_d01_overlay_dismiss_and_relative_date_headers() {
        let mut bp = BigPicture::default();
        let mut gallery = Gallery::default();
        bp.focus.current = Some(steam_tile_id(2));
        gallery.open_steam_overlay(&mut bp.focus, SteamMediaOverlay::Options);
        assert!(gallery.overlay_open());
        assert_eq!(bp.focus.current, Some(steam_overlay_row_id(SteamMediaOverlay::Options, 0)));
        assert!(gallery.dismiss_active_dialog_or_fullscreen());
        assert!(!gallery.overlay_open());
        assert_eq!(gallery.pending_focus, Some(steam_tile_id(2)));

        let day = 86_400u64;
        let now = 20_500 * day + 3600;
        let today = SystemTime::UNIX_EPOCH + Duration::from_secs(now - 60);
        let yesterday = SystemTime::UNIX_EPOCH + Duration::from_secs(now - day);
        let three_days = SystemTime::UNIX_EPOCH + Duration::from_secs(now - 3 * day);
        let older = SystemTime::UNIX_EPOCH + Duration::from_secs(now - 60 * day);
        crate::builtin::with_language(i18n::Lang::English, || {
            let utc = |secs| i64::try_from(secs).ok();
            assert_eq!(format_media_date_group(MediaTime::modified(Some(today)), now, utc), "Today");
            assert_eq!(format_media_date_group(MediaTime::modified(Some(yesterday)), now, utc), "Yesterday");
            assert_eq!(format_media_date_group(MediaTime::modified(Some(three_days)), now, utc), "3 days ago");
            assert!(format_media_date_group(MediaTime::modified(Some(older)), now, utc).contains('-'));
        });
    }

    #[test]
    fn m27y_media_grid_list_mixed_rescan_pending_thumb_and_empty_selection_stay_consistent() {
        let shot_stamp = FileStamp(1, 101, 4096, 1_700_000_100, 0, (1_700_000_100, 0));
        let clip_stamp = FileStamp(1, 202, 8192, 1_700_000_200, 0, (1_700_000_200, 0));
        let t_shot = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_100);
        let t_clip = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_200);
        // Shelf projection and rescan identity require witnessed roots, not path strings alone.
        // No media files are needed: the entry names, stamps and duration stay synthetic.
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let shots_path = root.join("shots");
        let recordings_path = root.join("recordings");
        std::fs::create_dir(&shots_path).unwrap();
        std::fs::create_dir(&recordings_path).unwrap();
        let shots_dir = Arc::new(open_dir_no_symlinks(&shots_path).unwrap().unwrap());
        let recordings_dir = Arc::new(open_dir_no_symlinks(&recordings_path).unwrap().unwrap());
        let mixed = Album {
            dir: Some(shots_dir),
            path: shots_path,
            game_shots: Vec::new(),
            recordings_dir: Some(recordings_dir),
            recordings_path: Some(recordings_path),
            names: vec![
                std::ffi::OsString::from("clip_70_1700000200.mp4"),
                std::ffi::OsString::from("shot_a.png"),
            ],
            // First thumbnail not yet arrived (None) while second has a stamp.
            thumb_stamps: vec![None, Some(shot_stamp)],
            modified: vec![t_clip, t_shot],
            display_times: vec![MediaTime::Recorded(1_700_000_200), MediaTime::modified(Some(t_shot))],
            sizes: vec![8192, 4096],
            durations: vec![Some(179_000), None],
            sources: vec![EntrySource::Recordings, EntrySource::Primary],
            at: 0,
            label: "clip_70_1700000200.mp4".into(),
            inspected: None,
            selected_id: None,
        };
        let mut gallery = Gallery { album: Some(mixed.clone()), ..Default::default() };
        // Pending first thumbnail keeps both mixed rows visible without fabricating a thumb key.
        let painted = gallery.page_paint(true, 70, "VVVVVV", steam_album_window(2), 2);
        assert!(painted.valid_album);
        assert_eq!(painted.rows.len(), 2);
        assert!(painted.rows[0].thumb.is_none());
        assert_eq!(painted.rows[0].recording_duration.as_deref(), Some("02:59"));
        assert!(painted.rows[1].thumb.is_some());
        assert!(painted.rows[1].recording_duration.is_none());

        // Neutral no-selection marker (usize::MAX) must still project non-empty shelf rows.
        gallery.page_paint = None;
        gallery.album.as_mut().unwrap().clear_trim_selection();
        assert_eq!(gallery.album.as_ref().unwrap().at, usize::MAX);
        let neutral = gallery.page_paint(true, 70, "VVVVVV", steam_album_window(2), 2);
        assert!(neutral.valid_album);
        assert_eq!(neutral.rows.len(), 2);
        assert_eq!(neutral.filter.total_matching, 2);

        // Rescan reorder (Oldest): selected screenshot identity tracks from index 1 -> 0,
        // and stale row timestamp lookups refuse a mismatched index.
        let origin = MediaD01Origin::capture(&mixed, 1).unwrap();
        let mut reordered = mixed.clone();
        reordered.names.reverse();
        reordered.thumb_stamps = vec![Some(shot_stamp), Some(clip_stamp)];
        reordered.modified.reverse();
        reordered.display_times.reverse();
        reordered.sizes.reverse();
        reordered.durations.reverse();
        reordered.sources.reverse();
        assert_eq!(origin.for_passive_preview(&reordered, 1, false).as_ref().and_then(|o| o.find(&reordered)), Some(0));
        assert_eq!(selection_indices(2, Some(0), 1, 0, Some(1)), 0);
        assert_eq!(media_row_time(&painted.rows[1], Some(&reordered)), MediaTime::Unknown);
        assert_eq!(media_row_time(&painted.rows[1], Some(&mixed)), MediaTime::modified(Some(t_shot)));

        // Empty album yields empty rows and zero-count grid across scales without panicking.
        let mut empty = mixed;
        empty.names.clear();
        empty.thumb_stamps.clear();
        empty.modified.clear();
        empty.display_times.clear();
        empty.sizes.clear();
        empty.durations.clear();
        empty.sources.clear();
        gallery.page_paint = None;
        gallery.album = Some(empty);
        let empty_paint = gallery.page_paint(true, 70, "VVVVVV", steam_album_window(0), 0);
        assert!(!empty_paint.valid_album);
        assert!(empty_paint.rows.is_empty());
        assert!(!player::can_offer(gallery.album.as_ref(), false));
        for scale in [1.0f32, 1.42, 1.5] {
            let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0 * scale, 761.0 * scale));
            let grid = SteamGridWindow::new(area, 0, scale);
            assert_eq!(grid.count, 0);
            assert!(grid.tile(0, 0.0).is_none());
        }
    }

    #[test]
    fn m28o_replay_recent_grid_list_toggle_and_current_game_filter_preserve_view_mode_and_owner_scope() {
        use super::steam_skin_views::MediaViewMode;
        use crate::bigpicture::focus::Focus;

        let owner = model::account_to_steam_id(7);
        let other_owner = model::account_to_steam_id(8);
        let root = PathBuf::from("/synthetic/steam");
        let clip_a = synthetic_strip_row("/synthetic/recordings/aurora_replay_70_1700000200.mp4", 201, 0);
        let clip_b = synthetic_strip_row("/synthetic/recordings/aurora_clip_70_1700000100.mp4", 202, 1);
        let focused = clip_a.focus_id();
        let mut focus = Focus::default();

        // Toggle Grid -> List while focused on the newest replay, then verify multi-scale return pose.
        let mut gallery = Gallery {
            scope: Some((owner, 0, root.clone())),
            scope_login_epoch: 11,
            preview_visit: Some(5),
            view_mode: MediaViewMode::Grid,
            steam_overlay: Some(SteamMediaOverlay::Filter),
            focus_before_overlay: Some(focused),
            steam_shelf_focus_anchor: Some((focused, 0.2)),
            ..Default::default()
        };
        gallery.toggle_steam_shelf_view(&mut focus, 5);
        assert_eq!(gallery.view_mode, MediaViewMode::List);
        let plan = gallery.steam_shelf_return.take().unwrap();
        assert!(plan.live_for(5) && !plan.live_for(6));
        assert_eq!(plan.resolve(&[&clip_a, &clip_b], false), (focused, Some(0), Some(0.2)));

        // Switching game filter (All Games -> Current Game 70) for the same owner/login preserves List view.
        let keep_same_owner = gallery.scope_login_epoch == 11
            && gallery.scope.as_ref().is_some_and(|(o, _, r)| *o == owner && *r == root);
        assert!(keep_same_owner);
        let keep_other_owner = gallery.scope_login_epoch == 11
            && gallery.scope.as_ref().is_some_and(|(o, _, r)| *o == other_owner && *r == root);
        assert!(!keep_other_owner);
        let keep_new_login = gallery.scope_login_epoch == 12
            && gallery.scope.as_ref().is_some_and(|(o, _, r)| *o == owner && *r == root);
        assert!(!keep_new_login);

        // Multi-scale Grid and List geometry remain finite and non-empty across 1.0x / 1.42x / 1.5x.
        for scale in [1.0f32, 1.42, 1.5] {
            let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0 * scale, 761.0 * scale));
            let grid = SteamGridWindow::new(area, 2, scale);
            let t0 = grid.tile(0, 0.0).unwrap();
            let t1 = grid.tile(1, 0.0).unwrap();
            assert!(t0.rect.is_positive() && t1.rect.is_positive());
            assert!(t1.rect.left() >= t0.rect.right());
            let row = steam_skin_views::layout_media_list_single_row(
                Rect::from_min_size(pos2(28.0 * scale, 127.0 * scale), vec2(1297.0 * scale, 123.0 * scale)),
                scale,
            );
            assert!(row.left_card.is_positive() && row.right_card.is_positive() && row.thumb_rect.is_positive());
            assert!(row.right_card.contains_rect(row.thumb_rect));
        }
    }

    #[test]
    fn m28o_replay_recent_arrival_selection_coherence_and_active_identity_guard() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        std::fs::create_dir_all(&rec_dir).unwrap();
        let replay_path = rec_dir.join("aurora_replay_70_1700000300.mp4");
        let old_path = rec_dir.join("aurora_clip_70_1700000100.mp4");
        std::fs::write(&replay_path, synthetic_movie(3)).unwrap();
        std::fs::write(&old_path, synthetic_movie(2)).unwrap();

        let rec_fd = Arc::new(File::open(&rec_dir).unwrap());
        let replay_stamp = entry_stamp(replay_path.file_name().unwrap(), &std::fs::metadata(&replay_path).unwrap()).unwrap();
        let old_stamp = entry_stamp(old_path.file_name().unwrap(), &std::fs::metadata(&old_path).unwrap()).unwrap();

        let mut album = Album {
            dir: None,
            path: dir.path().join("shots"),
            game_shots: Vec::new(),
            recordings_dir: Some(rec_fd),
            recordings_path: Some(rec_dir.clone()),
            names: vec![
                replay_path.file_name().unwrap().to_os_string(),
                old_path.file_name().unwrap().to_os_string(),
            ],
            thumb_stamps: vec![Some(replay_stamp), Some(old_stamp)],
            modified: vec![
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_300),
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_100),
            ],
            display_times: vec![
                MediaTime::Recorded(1_700_000_300),
                MediaTime::Recorded(1_700_000_100),
            ],
            sizes: vec![replay_stamp.2, old_stamp.2],
            durations: vec![Some(30_000), Some(15_000)],
            sources: vec![EntrySource::Recordings, EntrySource::Recordings],
            at: 0,
            label: "aurora_replay_70_1700000300.mp4".into(),
            // Simulate stale inspected stamp from old entry before new replay is inspected.
            inspected: Some(old_stamp),
            selected_id: Some(FileIdentity(old_stamp.0, old_stamp.1)),
        };

        let rows = build_steam_media_items(&album, "VVVVVV", 70, steam_album_window(2), MediaTab::All);
        assert_eq!(rows.len(), 2);
        // Must NOT treat index 0 as active when inspected stamp still belongs to the old clip.
        assert!(!steam_row_matches_active(&rows[0], Some(&album), 0));
        assert!(!steam_row_matches_active(&rows[1], Some(&album), 0));

        // Once the new 30s replay is actually inspected, active identity is coherent and selectable.
        album.inspected = Some(replay_stamp);
        album.selected_id = Some(FileIdentity(replay_stamp.0, replay_stamp.1));
        assert!(steam_row_matches_active(&rows[0], Some(&album), 0));
        assert!(!steam_row_matches_active(&rows[1], Some(&album), 0));

        // Receipt filtering keeps current game (70) and All Games (0), rejects other game (99) and other owner.
        let scope = recording::RecordingScope { account: 7, app_id: 70, session: 4, output: "fixture".into() };
        let receipt = recording::RecordingSaveReceipt {
            scope: Some(scope),
            job_id: 12,
            requested_app_id: Some(70),
            expected_path: Some(replay_path.clone()),
            result: Ok(replay_path),
            duration_ms: Some(30_000),
            recovery_path: None,
        };
        assert!(RecordingArrival::from_receipt(7, 70, &receipt).is_some());
        assert!(RecordingArrival::from_receipt(7, 0, &receipt).is_some());
        assert!(RecordingArrival::from_receipt(7, 99, &receipt).is_none());
        assert!(RecordingArrival::from_receipt(8, 70, &receipt).is_none());

        // Visit-bound shelf return prevents cross-visit focus hijacking.
        let return_plan = MediaShelfReturn {
            tile: Some(album.tile_focus_id(0)),
            fraction: None,
            visit: Some(9),
        };
        assert!(return_plan.live_for(9) && !return_plan.live_for(10));
    }

    #[test]
    fn m28o_offline_local_thumbnails_advance_immediately_for_newly_visible_items_across_grid_list() {
        let key = |ino: u64| CardThumbKey {
            path: PathBuf::from(format!("/synthetic/offline/shot_{ino}.png")),
            stamp: FileStamp(1, ino, 1024, 1_700_000_000 + ino as i64, 0, (1_700_000_000, 0)),
        };
        let first = key(10);
        let newly_visible = key(11);
        let revoked = key(12);
        let ctx = egui::Context::default();
        let mut versions = ClipVersions::default();
        let t0 = Instant::now();

        // First visible tile is verified and enters the 650ms periodic cooldown.
        versions.note_visible(&first);
        let mut starts = 0usize;
        versions.advance(None, t0, &ctx, |keys, tx| {
            starts += 1;
            assert_eq!(keys, vec![first.clone()]);
            let _ = tx.send(vec![(first.clone(), Some(t0))]);
        });
        assert_eq!(starts, 1);

        // Drain result while still inside cooldown: no new worker needed for already-Current item.
        let t1 = t0 + Duration::from_millis(100);
        versions.note_visible(&first);
        versions.advance(None, t1, &ctx, |_, _| {
            starts += 1;
        });
        assert_eq!(starts, 1);
        assert_eq!(versions.status(&first, t1), ClipVersion::Current);

        // Switching Grid <-> List or scrolling brings a new offline local tile into view within cooldown:
        // advance must start immediately instead of stalling for CLIP_VERSION_PERIOD.
        let t2 = t0 + Duration::from_millis(150);
        versions.note_visible(&first);
        versions.note_visible(&newly_visible);
        versions.advance(None, t2, &ctx, |keys, tx| {
            starts += 1;
            assert!(keys.contains(&newly_visible));
            let _ = tx.send(vec![(first.clone(), Some(t2)), (newly_visible.clone(), Some(t2))]);
        });
        assert_eq!(starts, 2);

        // Drain and verify newly_visible is now Current.
        let t3 = t0 + Duration::from_millis(180);
        versions.note_visible(&first);
        versions.note_visible(&newly_visible);
        versions.advance(None, t3, &ctx, |_, _| {
            starts += 1;
        });
        assert_eq!(starts, 2);
        assert_eq!(versions.status(&newly_visible, t3), ClipVersion::Current);

        // A revoked tile must not spin or be re-admitted during cooldown.
        let _ = versions.accept(vec![(revoked.clone(), None)], &[first.clone(), newly_visible.clone(), revoked.clone()]);
        assert_eq!(versions.status(&revoked, t3), ClipVersion::Revoked);
        versions.note_visible(&revoked);
        versions.advance(None, t3, &ctx, |_, _| {
            starts += 1;
        });
        assert_eq!(starts, 2);
    }

    fn synthetic_mkv(duration_ms: Option<u32>) -> Vec<u8> {
        fn elem(id: &[u8], body: &[u8]) -> Vec<u8> {
            let len = body.len();
            assert!(len < 127);
            let mut out = Vec::with_capacity(id.len() + 1 + len);
            out.extend_from_slice(id);
            out.push(0x80 | (len as u8));
            out.extend_from_slice(body);
            out
        }
        let ebml_header = elem(&[0x1a, 0x45, 0xdf, 0xa3], &elem(&[0x42, 0x82], b"matroska"));
        let mut info_body = elem(&[0x2a, 0xd7, 0xb1], &[0x0f, 0x42, 0x40]);
        if let Some(ms) = duration_ms {
            info_body.extend_from_slice(&elem(&[0x44, 0x89], &(f64::from(ms)).to_be_bytes()));
        }
        let info = elem(&[0x15, 0x49, 0xa9, 0x66], &info_body);
        let simple_block = elem(&[0xa3], &[0x81, 0x00, 0x00, 0x80, 0xaa]);
        let cluster = elem(&[0x1f, 0x43, 0xb6, 0x75], &simple_block);
        let mut segment_body = info;
        segment_body.extend_from_slice(&cluster);
        let segment = elem(&[0x18, 0x53, 0x80, 0x67], &segment_body);
        let mut out = ebml_header;
        out.extend_from_slice(&segment);
        out
    }

    #[test]
    fn m29e_recordings_scan_bounds_and_falls_back_to_verified_receipt_duration() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let steam = root.join("steam");
        let rec = root.join("recordings");
        std::fs::create_dir_all(&rec).unwrap();

        // (a) Container EBML Info.Duration (6500ms) > verified receipt duration (3200ms).
        let inflated = rec.join("aurora_clip_42_100.mkv");
        std::fs::write(&inflated, synthetic_mkv(Some(6_500))).unwrap();
        assert_eq!(
            local::media_manager::clip_trim_limit_ms(&mut File::open(&inflated).unwrap()),
            Some(6_500)
        );
        // (b) Missing EBML Duration element (clip_trim_limit_ms -> None) with valid receipt (4000ms).
        let missing_dur = rec.join("aurora_clip_42_200.mkv");
        std::fs::write(&missing_dur, synthetic_mkv(None)).unwrap();
        assert!(local::media_manager::clip_has_media_payload(&mut File::open(&missing_dur).unwrap()));
        assert_eq!(
            local::media_manager::clip_trim_limit_ms(&mut File::open(&missing_dur).unwrap()),
            None
        );
        // (c) Container duration (2500ms) < verified receipt duration (4000ms) stays tightly bounded.
        let shorter = rec.join("aurora_clip_42_300.mkv");
        std::fs::write(&shorter, synthetic_mkv(Some(2_500))).unwrap();

        let scope = recording::RecordingScope {
            account: 7, app_id: 42, session: 5, output: "fixture".into(),
        };
        recording::persist_fixture_recording_asset(&rec, &scope, 1, &inflated, 3_200).unwrap();
        recording::persist_fixture_recording_asset(&rec, &scope, 2, &missing_dur, 4_000).unwrap();
        recording::persist_fixture_recording_asset(&rec, &scope, 3, &shorter, 4_000).unwrap();
        let assets = recording::owned_recording_assets(&rec, 7);

        let album = scan_filtered_impl(
            &steam, 7, 42, false, SortOrder::Name, MediaTab::Clips, Some(&rec), Some(&assets),
        )
        .unwrap()
        .unwrap();
        assert_eq!(album.names.len(), 3);
        assert_eq!(album.durations, vec![Some(3_200), Some(4_000), Some(2_500)]);

        let rows = build_steam_media_items(&album, "Fixture", 42, steam_album_window(3), MediaTab::Clips);
        assert_eq!(rows[0].recording_duration.as_deref(), Some("00:03.200"));
        assert_eq!(rows[0].view.clip_duration.as_deref(), Some("00:03.200"));
        assert_eq!(rows[1].recording_duration.as_deref(), Some("00:04"));
        assert_eq!(rows[1].view.clip_duration.as_deref(), Some("00:04"));
        assert_eq!(rows[2].recording_duration.as_deref(), Some("00:02.500"));
        assert_eq!(rows[2].view.clip_duration.as_deref(), Some("00:02.500"));

        // Isolated unowned fixture scan keeps raw measured container durations.
        let unowned = scan_filtered_with_recordings(
            &steam, 7, 42, false, SortOrder::Name, MediaTab::Clips, Some(&rec),
        )
        .unwrap()
        .unwrap();
        assert_eq!(unowned.durations, vec![Some(6_500), None, Some(2_500)]);
    }

    #[test]
    fn m29e_confirm_modal_footer_fits_action_clip_and_executes_delete_at_compact_heights() {
        use crate::bigpicture::focus::Focus;
        use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button};

        let long_path = "/home/aurora/.local/share/Steam/userdata/42/760/remote/730/screenshots/20261231_compact_viewport_confirm_delete_clip_target_file.png";
        for lang in [
            i18n::Lang::English,
            i18n::Lang::Russian,
            i18n::Lang::French,
            i18n::Lang::Spanish,
        ] {
            crate::builtin::with_language(lang, || {
                for height in [320.0_f32, 360.0, 420.0] {
                    let root = tempfile::tempdir().unwrap();
                    let root_path = root.path().canonicalize().unwrap();
                    let owner = 42;
                    let dir_path = location(&root_path, owner, 730).unwrap();
                    std::fs::create_dir_all(&dir_path).unwrap();
                    let shot_name = "compact_target.png";
                    let shot_path = dir_path.join(shot_name);
                    std::fs::write(&shot_path, b"synthetic-delete-confirm").unwrap();

                    let mut album = scan(&root_path, owner, 730, false, SortOrder::Newest)
                        .unwrap()
                        .unwrap();
                    let meta = std::fs::symlink_metadata(&shot_path).unwrap();
                    let fid = identity(&meta).unwrap();
                    let fstamp = stamp(&meta).unwrap();
                    album.selected_id = Some(fid);
                    album.inspected = Some(fstamp);

                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    // Narrow compact viewport forces 2-line wrapped path + 3-line localized body
                    // at 320px / 360px / 420px heights.
                    let area = Rect::from_min_size(egui::Pos2::ZERO, vec2(460.0, height));
                    let mut focus = Focus::default();
                    let mut keys = MediaD01KeyFence::default();
                    let instance = next_media_d01_instance();
                    let cancel_id = confirm_cancel_id();
                    let ok_id = confirm_ok_id(ConfirmKind::Delete);
                    let (title_text, body_text, ok_label, _) =
                        ConfirmState::copy_for(ConfirmKind::Delete, MediaKind::Screenshot);

                    let mut run_frame = |now: f64, focus_ok: bool, press: bool| -> (bool, bool, ConfirmCardLayout, Rect) {
                        let mut outcome = None;
                        let mut out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(area),
                                time: Some(now),
                                focused: true,
                                ..Default::default()
                            },
                            |ui| {
                                focus.current = Some(if focus_ok { ok_id } else { cancel_id });
                                focus.begin(ui, None, press);
                                let (s, card) = confirm_card_rect(area, 1.0, true);
                                let identity = media_d01_identity(
                                    instance,
                                    Id::new((lang.code(), height.to_bits())),
                                    card,
                                    area.intersect(ui.clip_rect()),
                                );
                                let (shown, _chrome, guard) = zoo::paint_d01_entrance_gated(
                                    ui, area, card, s, ui.is_enabled(), identity, true, 1.0,
                                );
                                let ready = keys.ready(ui, identity, guard.confirmation_allowed());
                                let action_clip = shown.intersect(area).intersect(ui.clip_rect());
                                let layout = confirm_card_layout(shown, s);
                                let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
                                paint_confirm_card_text(
                                    &p,
                                    &layout,
                                    true,
                                    crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS,
                                    crate::bigpicture::steam_skin::SpPalette::BLUE_8,
                                    crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_11,
                                    title_text,
                                    shot_name,
                                    Some(long_path),
                                    body_text,
                                    s,
                                );
                                let _c = sp_button(
                                    ui, &mut focus, cancel_id, layout.cancel_rect, action_clip,
                                    Some(icons::X), t!("Cancel"), SpButtonKind::Neutral, None, s,
                                );
                                let o = sp_button(
                                    ui, &mut focus, ok_id, layout.ok_rect, action_clip,
                                    Some(icons::TRASH), ok_label, SpButtonKind::Danger, None, s,
                                );
                                let positive_rect = Rect::from_center_size(
                                    layout.ok_rect.center(),
                                    vec2(
                                        layout.ok_rect.width().max(paint::MIN_HIT_TARGET_PX),
                                        layout.ok_rect.height().max(paint::MIN_HIT_TARGET_PX),
                                    ),
                                );
                                let visible = media_d01_visible(ui, positive_rect, action_clip);
                                let reviewed = ready && visible;
                                if !reviewed {
                                    focus.take_press();
                                }
                                let positive = media_d01_affirmative(
                                    ui, ready, positive_rect, action_clip, o.activated, focus.moved,
                                );
                                drop(guard);
                                focus.end(&[cancel_id], cancel_id);
                                outcome = Some((visible, positive, layout, action_clip));
                            },
                        );
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        outcome.unwrap()
                    };

                    // First frame must be visible in action_clip yet blocked before review completes.
                    let (vis0, pos0, layout0, clip0) = run_frame(1.0, true, true);
                    assert!(vis0, "Confirm button must fit inside action_clip at height={height}, lang={lang:?}");
                    assert!(!pos0, "Confirm must wait for review before executing");
                    assert!(clip0.contains_rect(layout0.cancel_rect));
                    assert!(clip0.contains_rect(layout0.ok_rect));
                    assert!(layout0.cancel_rect.height() >= MIN_MEDIA_ACTION_PILL_HEIGHT - 1e-3);
                    assert!(layout0.ok_rect.height() >= MIN_MEDIA_ACTION_PILL_HEIGHT - 1e-3);
                    assert!(!layout0.cancel_rect.intersect(layout0.ok_rect).is_positive());
                    assert!(!layout0.text_clip.intersect(layout0.cancel_rect).is_positive());
                    assert!(!layout0.text_clip.intersect(layout0.ok_rect).is_positive());
                    if height <= 360.0 {
                        assert!(layout0.side_by_side, "compact viewport height={height} should use side-by-side footer");
                    }

                    // Neutral frame completes review; subsequent fresh press executes Confirm delete.
                    let (vis1, pos1, _, _) = run_frame(1.05, true, false);
                    assert!(vis1 && !pos1);
                    let (vis2, pos2, _, _) = run_frame(1.10, true, true);
                    assert!(vis2 && pos2, "Confirm delete must execute after review at height={height}, lang={lang:?}");
                    assert!(album.delete_verified(std::ffi::OsStr::new(shot_name), fid, Some(fstamp), owner));
                    assert!(!shot_path.exists());
                }
            });
        }
    }

    #[test]
    fn m29e_media_list_identity_row_separates_clip_duration_and_omits_blue_bar_for_screenshots() {
        fn collect(
            shape: &egui::Shape,
            rects: &mut Vec<(Rect, Color32, f32)>,
            texts: &mut Vec<(egui::Pos2, String)>,
        ) {
            match shape {
                egui::Shape::Rect(r) => rects.push((r.rect, r.fill, r.stroke.width)),
                egui::Shape::Text(t) => texts.push((t.pos, t.galley.text().to_owned())),
                egui::Shape::Vec(shapes) => {
                    for s in shapes {
                        collect(s, rects, texts);
                    }
                }
                _ => {}
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        let shot_dir = dir.path().join("shots");
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::create_dir_all(&shot_dir).unwrap();
        let album = Album {
            dir: Some(Arc::new(File::open(&shot_dir).unwrap())),
            path: shot_dir,
            game_shots: Vec::new(),
            recordings_dir: Some(Arc::new(File::open(&rec_dir).unwrap())),
            recordings_path: Some(rec_dir),
            names: vec![
                std::ffi::OsString::from("aurora_clip_70_1700000200.mp4"),
                std::ffi::OsString::from("boss_shot.png"),
            ],
            thumb_stamps: vec![None, None],
            modified: vec![
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_200),
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_100),
            ],
            display_times: vec![
                MediaTime::Recorded(1_700_000_200),
                MediaTime::Modified(1_700_000_100),
            ],
            sizes: vec![42 * 1024 * 1024, 2 * 1024 * 1024],
            durations: vec![Some(179_000), None],
            sources: vec![EntrySource::Recordings, EntrySource::Primary],
            at: 0,
            label: "aurora_clip_70_1700000200.mp4".into(),
            inspected: None,
            selected_id: None,
        };
        crate::builtin::with_language(i18n::Lang::English, || {
            let rows = build_steam_media_items(&album, "VVVVVV", 70, steam_album_window(2), MediaTab::All);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].view.clip_duration.as_deref(), Some("02:59"));
            assert!(!rows[0].view.timestamp.contains("02:59"));
            assert!(rows[0].view.timestamp.contains("42.0 MB"));
            assert!(rows[1].view.clip_duration.is_none());

            for scale in [1.0_f32, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1353.5 * scale, 400.0 * scale));
                let layout = steam_skin_views::layout_media_list_single_row(
                    Rect::from_min_size(pos2(28.0 * scale, 20.0 * scale), vec2(1297.5 * scale, 123.0 * scale)),
                    scale,
                );

                // Clip row: one blue bar below thumb_rect, duration once on right card, size/game/date on left card.
                let mut clip_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    paint_media_list_identity_row(
                        ui.painter(), &layout, &rows[0].view, "VVVVVV",
                        "Game Recording · DATE: 2023-11-14 22:16", None, false, false, scale,
                    );
                });
                crate::test_textures::finish_frame(&ctx, &mut clip_out);
                let mut clip_rects = Vec::new();
                let mut clip_texts = Vec::new();
                for s in &clip_out.shapes { collect(&s.shape, &mut clip_rects, &mut clip_texts); }
                let clip_bars: Vec<Rect> = clip_rects
                    .iter()
                    .filter(|(_, fill, w)| *fill == steam_skin_views::STEAM_DOWNLOAD_NET_BLUE && *w == 0.0)
                    .map(|(r, _, _)| *r)
                    .collect();
                assert_eq!(clip_bars.len(), 1);
                assert!(clip_bars[0].min.y >= layout.thumb_rect.max.y - 1e-3);
                assert!(!clip_bars[0].intersect(layout.thumb_rect).is_positive());
                let dur_texts: Vec<_> = clip_texts.iter().filter(|(_, t)| t.contains("02:59")).collect();
                assert_eq!(dur_texts.len(), 1, "clip duration must not be duplicated across left & right cards");
                assert!(layout.right_card.contains(dur_texts[0].0));
                assert!(clip_texts.iter().any(|(p, t)| t.contains("42.0 MB") && layout.left_card.contains(*p)));
                assert!(clip_texts.iter().any(|(p, t)| t.contains("VVVVVV") && layout.left_card.contains(*p)));

                // Screenshot row: zero blue bar, right card shows Screenshots.
                let mut shot_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    paint_media_list_identity_row(
                        ui.painter(), &layout, &rows[1].view, "VVVVVV",
                        "Modified: 2023-11-14 22:15", None, false, false, scale,
                    );
                });
                crate::test_textures::finish_frame(&ctx, &mut shot_out);
                let mut shot_rects = Vec::new();
                let mut shot_texts = Vec::new();
                for s in &shot_out.shapes { collect(&s.shape, &mut shot_rects, &mut shot_texts); }
                assert!(!shot_rects.iter().any(|(_, fill, w)|
                    *fill == steam_skin_views::STEAM_DOWNLOAD_NET_BLUE && *w == 0.0));
                assert!(shot_texts.iter().any(|(p, t)| t == "Screenshots" && layout.right_card.contains(*p)));
            }
        });
    }

    #[test]
    fn m29s_delete_verified_removes_clip_sibling_thumb_and_owner_receipt_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let steam = root.join("steam");
        let rec = root.join("custom-recordings");
        std::fs::create_dir_all(&rec).unwrap();

        let clip_del = rec.join("aurora_clip_42_100.mp4");
        let clip_active = rec.join("aurora_clip_42_200.mp4");
        let clip_other = rec.join("aurora_clip_42_300.mp4");
        std::fs::write(&clip_del, synthetic_movie(2)).unwrap();
        std::fs::write(&clip_active, synthetic_movie(3)).unwrap();
        std::fs::write(&clip_other, synthetic_movie(4)).unwrap();

        let scope_7 = recording::RecordingScope { account: 7, app_id: 42, session: 3, output: "fixture".into() };
        let scope_8 = recording::RecordingScope { account: 8, app_id: 42, session: 4, output: "fixture".into() };
        recording::persist_fixture_recording_asset(&rec, &scope_7, 101, &clip_del, 2000).unwrap();
        recording::persist_fixture_recording_asset(&rec, &scope_7, 102, &clip_active, 3000).unwrap();
        recording::persist_fixture_recording_asset(&rec, &scope_8, 103, &clip_other, 4000).unwrap();

        let del_meta = std::fs::symlink_metadata(&clip_del).unwrap();
        let del_fid = identity(&del_meta).unwrap();
        let del_stamp = entry_stamp(clip_del.file_name().unwrap(), &del_meta).unwrap();
        let active_meta = std::fs::symlink_metadata(&clip_active).unwrap();
        let active_stamp = entry_stamp(clip_active.file_name().unwrap(), &active_meta).unwrap();

        let thumbs_dir = rec.join(".thumbnails");
        std::fs::create_dir_all(&thumbs_dir).unwrap();
        let thumb_del = thumbs_dir.join(clip_thumbnail_cache_key(del_stamp));
        let thumb_active = thumbs_dir.join(clip_thumbnail_cache_key(active_stamp));
        std::fs::write(&thumb_del, b"synthetic-deleted-thumb").unwrap();
        std::fs::write(&thumb_active, b"synthetic-active-thumb").unwrap();

        let assets = recording::owned_recording_assets(&rec, 7);
        let mut album = scan_filtered_impl(
            &steam, 7, 42, false, SortOrder::Name, MediaTab::Clips, Some(&rec), Some(&assets),
        )
        .unwrap()
        .unwrap();
        let del_at = album
            .names
            .iter()
            .position(|n| n.as_os_str() == std::ffi::OsStr::new("aurora_clip_42_100.mp4"))
            .unwrap();
        album.at = del_at;
        album.inspected = Some(del_stamp);
        album.selected_id = Some(del_fid);

        let receipt_del = rec.join(".assets-v1").join("7-101.json");
        let receipt_active = rec.join(".assets-v1").join("7-102.json");
        let receipt_other = rec.join(".assets-v1").join("8-103.json");

        // Wrong owner or zero owner cannot delete or retire owner 7's clip.
        assert!(!album.delete_verified(std::ffi::OsStr::new("aurora_clip_42_100.mp4"), del_fid, Some(del_stamp), 8));
        assert!(!album.delete_verified(std::ffi::OsStr::new("aurora_clip_42_100.mp4"), del_fid, Some(del_stamp), 0));
        assert!(clip_del.exists() && thumb_del.exists() && receipt_del.exists());

        // Authorized owner deletes clip, its sibling .thumbnails entry, and its receipt only.
        assert!(album.delete_verified(std::ffi::OsStr::new("aurora_clip_42_100.mp4"), del_fid, Some(del_stamp), 7));
        assert!(!clip_del.exists());
        assert!(!thumb_del.exists());
        assert!(!receipt_del.exists());

        // Active recording for owner 7 and recording for owner 8 remain untouched.
        assert!(clip_active.exists() && thumb_active.exists() && receipt_active.exists());
        assert!(clip_other.exists() && receipt_other.exists());
        let after_7 = recording::owned_recording_assets(&rec, 7);
        assert_eq!(after_7.len(), 1);
        assert!(after_7.contains_key(&clip_active));
        let after_8 = recording::owned_recording_assets(&rec, 8);
        assert_eq!(after_8.len(), 1);
        assert!(after_8.contains_key(&clip_other));

        // Repeat delete attempt returns false and leaves active items untouched.
        assert!(!album.delete_verified(std::ffi::OsStr::new("aurora_clip_42_100.mp4"), del_fid, Some(del_stamp), 7));
        assert!(clip_active.exists() && thumb_active.exists() && receipt_active.exists());
        assert!(clip_other.exists() && receipt_other.exists());
    }

    #[test]
    fn m29s_delete_verified_never_creates_missing_thumbnails_dir_and_blocks_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let steam = root.join("steam");
        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 5, output: "fixture".into() };

        // Case 1: absent `.thumbnails` directory must not be created on delete.
        let rec_no_thumb = root.join("no-thumb-recordings");
        std::fs::create_dir_all(&rec_no_thumb).unwrap();
        let clip1 = rec_no_thumb.join("aurora_clip_42_400.mp4");
        std::fs::write(&clip1, synthetic_movie(2)).unwrap();
        recording::persist_fixture_recording_asset(&rec_no_thumb, &scope, 201, &clip1, 2000).unwrap();
        let meta1 = std::fs::symlink_metadata(&clip1).unwrap();
        let fid1 = identity(&meta1).unwrap();
        let stamp1 = entry_stamp(clip1.file_name().unwrap(), &meta1).unwrap();
        let assets1 = recording::owned_recording_assets(&rec_no_thumb, 7);
        let mut album1 = scan_filtered_impl(
            &steam, 7, 42, false, SortOrder::Name, MediaTab::Clips, Some(&rec_no_thumb), Some(&assets1),
        )
        .unwrap()
        .unwrap();
        album1.inspected = Some(stamp1);
        album1.selected_id = Some(fid1);

        assert!(album1.delete_verified(std::ffi::OsStr::new("aurora_clip_42_400.mp4"), fid1, Some(stamp1), 7));
        assert!(!clip1.exists());
        assert!(!rec_no_thumb.join(".thumbnails").exists());
        assert!(!rec_no_thumb.join(".assets-v1").join("7-201.json").exists());

        // Case 2: symlinked `.thumbnails` dir must never be followed to remove outside files.
        let rec_sym_dir = root.join("sym-dir-recordings");
        let outside_dir = root.join("outside-thumbs");
        std::fs::create_dir_all(&rec_sym_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        let clip2 = rec_sym_dir.join("aurora_clip_42_500.mp4");
        std::fs::write(&clip2, synthetic_movie(2)).unwrap();
        recording::persist_fixture_recording_asset(&rec_sym_dir, &scope, 202, &clip2, 2000).unwrap();
        let meta2 = std::fs::symlink_metadata(&clip2).unwrap();
        let fid2 = identity(&meta2).unwrap();
        let stamp2 = entry_stamp(clip2.file_name().unwrap(), &meta2).unwrap();
        let outside_thumb = outside_dir.join(clip_thumbnail_cache_key(stamp2));
        std::fs::write(&outside_thumb, b"must-not-delete").unwrap();
        std::os::unix::fs::symlink(&outside_dir, rec_sym_dir.join(".thumbnails")).unwrap();
        let assets2 = recording::owned_recording_assets(&rec_sym_dir, 7);
        let mut album2 = scan_filtered_impl(
            &steam, 7, 42, false, SortOrder::Name, MediaTab::Clips, Some(&rec_sym_dir), Some(&assets2),
        )
        .unwrap()
        .unwrap();
        album2.inspected = Some(stamp2);
        album2.selected_id = Some(fid2);

        assert!(album2.delete_verified(std::ffi::OsStr::new("aurora_clip_42_500.mp4"), fid2, Some(stamp2), 7));
        assert!(!clip2.exists());
        assert!(!rec_sym_dir.join(".assets-v1").join("7-202.json").exists());
        assert!(outside_thumb.exists());

        // Case 3: symlinked thumbnail entry inside real `.thumbnails` must never be followed or unlinked.
        let rec_sym_file = root.join("sym-file-recordings");
        std::fs::create_dir_all(rec_sym_file.join(".thumbnails")).unwrap();
        let clip3 = rec_sym_file.join("aurora_clip_42_600.mp4");
        std::fs::write(&clip3, synthetic_movie(2)).unwrap();
        recording::persist_fixture_recording_asset(&rec_sym_file, &scope, 203, &clip3, 2000).unwrap();
        let meta3 = std::fs::symlink_metadata(&clip3).unwrap();
        let fid3 = identity(&meta3).unwrap();
        let stamp3 = entry_stamp(clip3.file_name().unwrap(), &meta3).unwrap();
        let outside_target = root.join("outside-target.jpg");
        std::fs::write(&outside_target, b"must-not-delete-target").unwrap();
        let sym_entry = rec_sym_file.join(".thumbnails").join(clip_thumbnail_cache_key(stamp3));
        std::os::unix::fs::symlink(&outside_target, &sym_entry).unwrap();
        let assets3 = recording::owned_recording_assets(&rec_sym_file, 7);
        let mut album3 = scan_filtered_impl(
            &steam, 7, 42, false, SortOrder::Name, MediaTab::Clips, Some(&rec_sym_file), Some(&assets3),
        )
        .unwrap()
        .unwrap();
        album3.inspected = Some(stamp3);
        album3.selected_id = Some(fid3);

        assert!(album3.delete_verified(std::ffi::OsStr::new("aurora_clip_42_600.mp4"), fid3, Some(stamp3), 7));
        assert!(!clip3.exists());
        assert!(!rec_sym_file.join(".assets-v1").join("7-203.json").exists());
        assert!(std::fs::symlink_metadata(&sym_entry).is_ok());
        assert!(outside_target.exists());
    }

    #[test]
    fn m29yu_fullscreen_view_zoom_pan_bounds_and_odd_quarter_turn_dimension_swap() {
        let mut view = FullscreenView::default();
        assert!(view.is_default());
        assert!(!view.is_zoomed());
        assert!(!view.can_zoom_out());
        assert!(view.can_zoom_in());

        // Zoom clamping on extremes and non-finite values.
        view.set_zoom(f32::NAN);
        assert_eq!(view.zoom, FULLSCREEN_ZOOM_MIN);
        view.set_zoom(-5.0);
        assert_eq!(view.zoom, FULLSCREEN_ZOOM_MIN);
        view.set_zoom(99.0);
        assert_eq!(view.zoom, FULLSCREEN_ZOOM_MAX);
        assert!(!view.can_zoom_in());
        assert!(view.can_zoom_out());

        // Step zoom back to 1.0 resets pan to zero.
        view.reset();
        let viewport = Rect::from_min_size(pos2(0.0, 32.0), vec2(1280.0, 640.0));
        let tex = [1600_usize, 900];
        assert_eq!(view.apply_drag(vec2(500.0, -500.0), tex, viewport.size()), Vec2::ZERO);

        // Zoom in to 2.0x and verify clamped pan bounds.
        view.zoom_in();
        view.zoom_in();
        assert!((view.zoom - 2.0).abs() < 1e-4);
        assert!(!view.is_default());
        let expected_max = view.max_pan(tex, viewport.size());
        assert!(expected_max.x > 0.0 && expected_max.y > 0.0);
        let p_pos = view.apply_drag(vec2(9999.0, 9999.0), tex, viewport.size());
        assert!((p_pos.x - expected_max.x).abs() < 1e-3);
        assert!((p_pos.y - expected_max.y).abs() < 1e-3);
        let p_neg = view.apply_drag(vec2(-99999.0, -99999.0), tex, viewport.size());
        assert!((p_neg.x + expected_max.x).abs() < 1e-3);
        assert!((p_neg.y + expected_max.y).abs() < 1e-3);

        // Odd quarter turns (1 and 3) swap effective width/height and recompute fit + pan.
        assert_eq!(view.rotated_size(tex), [1600, 900]);
        let unrot_rect = view.image_rect(tex, viewport);
        assert!(unrot_rect.width() > unrot_rect.height());

        view.rotate_cw();
        assert_eq!(view.quarter_turns, 1);
        assert_eq!(view.rotated_size(tex), [900, 1600]);
        let rot90_rect = view.image_rect(tex, viewport);
        assert!(rot90_rect.height() > rot90_rect.width());
        let max90 = view.max_pan(tex, viewport.size());
        assert!(view.pan.x.abs() <= max90.x + 1e-3 && view.pan.y.abs() <= max90.y + 1e-3);

        view.rotate_cw();
        assert_eq!(view.quarter_turns, 2);
        assert_eq!(view.rotated_size(tex), [1600, 900]);
        view.rotate_cw();
        assert_eq!(view.quarter_turns, 3);
        assert_eq!(view.rotated_size(tex), [900, 1600]);
        view.rotate_cw();
        assert_eq!(view.quarter_turns, 0);

        view.reset();
        assert!(view.is_default());
        assert_eq!(view.pan, Vec2::ZERO);
        assert_eq!(view.quarter_turns, 0);
    }

    #[test]
    fn m29yu_fullscreen_page_turn_close_and_scope_change_reset_view_and_restore_focus() {
        let root = tempfile::tempdir().unwrap();
        let dir_path = location(root.path(), 42, 730).unwrap();
        std::fs::create_dir_all(&dir_path).unwrap();
        let shot_a = dir_path.join("shot_a.png");
        let shot_b = dir_path.join("shot_b.png");
        std::fs::write(&shot_a, b"shot-a").unwrap();
        std::fs::write(&shot_b, b"shot-b").unwrap();

        let album = scan(root.path(), 42, 730, false, SortOrder::Name).unwrap().unwrap();
        let opener = steam_tile_id(1);
        let mut bp = BigPicture::default();
        let mut gallery = Gallery {
            scope: Some((42, 730, root.path().to_path_buf())),
            scope_login_epoch: 9,
            album: Some(album),
            ..Default::default()
        };

        // Open local Steam fullscreen and mutate zoom/pan/rotation.
        gallery.open_local_steam_fullscreen(&mut bp.focus, opener, 9, 4);
        assert!(gallery.fullscreen);
        assert!(gallery.asset_return.is_some());
        assert_eq!(bp.focus.current, Some(fullscreen_close_id()));

        gallery.fullscreen_view.zoom_in();
        gallery.fullscreen_view.rotate_cw();
        gallery.fullscreen_view.pan = vec2(40.0, -25.0);
        assert!(!gallery.fullscreen_view.is_default());

        // Stepping carousel resets view while keeping fullscreen open.
        assert!(gallery.step_carousel(1, Some(fullscreen_close_id()), true));
        assert!(gallery.fullscreen);
        assert!(gallery.fullscreen_view.is_default());

        // Close fullscreen resets view, schedules asset_return, and restores focus.
        gallery.fullscreen_view.zoom_in();
        gallery.fullscreen_view.rotate_cw();
        bp.focus.current = Some(fullscreen_rotate_id());
        gallery.close_fullscreen(&mut bp.focus);
        assert!(!gallery.fullscreen);
        assert!(gallery.fullscreen_view.is_default());
        assert!(gallery.asset_return_pending);
        assert!(gallery.asset_return.is_some());
        assert_eq!(bp.focus.current, Some(shot_focus_id()));

        // Non-asset-return fullscreen preserves opener focus cleanly on leave_fullscreen.
        gallery.open_fullscreen(&mut bp.focus, opener);
        gallery.fullscreen_view.zoom_in();
        gallery.fullscreen_view.rotate_cw();
        let target = gallery.leave_fullscreen();
        assert_eq!(target, opener);
        assert!(!gallery.fullscreen);
        assert!(gallery.fullscreen_view.is_default());

        // Scope change while focused on a fullscreen zoom/rotate control resets view and focus.
        gallery.open_fullscreen(&mut bp.focus, opener);
        gallery.fullscreen_view.zoom_in();
        gallery.fullscreen_view.rotate_cw();
        bp.focus.current = Some(fullscreen_zoom_in_id());
        gallery.reset_for_scope_change(&mut bp.focus);
        assert!(!gallery.fullscreen);
        assert!(gallery.fullscreen_view.is_default());
        assert!(gallery.asset_return.is_none());
        assert_eq!(bp.focus.current, Some(shot_focus_id()));
    }

    #[test]
    fn m29yu_fullscreen_toolbar_hit_targets_and_non_overlap_across_scales_and_five_languages() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);

        let scales = [1.0_f32, 1.25, 1.42, 1.5];
        let langs = [
            i18n::Lang::English,
            i18n::Lang::SimplifiedChinese,
            i18n::Lang::Russian,
            i18n::Lang::French,
            i18n::Lang::Spanish,
        ];
        let mut frame = 0.0_f64;
        for &scale in &scales {
            // Match realistic Odin 3 (1920x1080 / scale) and compact desktop viewports.
            let viewport_size = vec2((1920.0 / scale).round(), (1080.0 / scale).round());
            let area = Rect::from_min_size(pos2(0.0, 0.0), viewport_size);
            for lang in langs {
                frame += 0.05;
                let mut measured = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(area),
                        time: Some(frame),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        let labels = fullscreen_toolbar_labels(lang);
                        measured = Some(fullscreen_toolbar_layout(ui, area, scale, labels));
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);

                let layout = measured.unwrap();
                let rects = layout.button_rects();
                let min_btn_top = rects.iter().map(|r| r.top()).fold(f32::INFINITY, f32::min);
                assert!(
                    layout.stage.bottom() <= min_btn_top + 1e-3,
                    "stage overlapped toolbar at scale={scale} lang={}",
                    lang.code()
                );
                for (i, rect) in rects.iter().enumerate() {
                    assert!(
                        rect.height() >= MIN_MEDIA_ACTION_PILL_HEIGHT - 1e-3,
                        "button {i} height {:.2} < 44pt at scale={scale} lang={}",
                        rect.height(),
                        lang.code()
                    );
                    assert!(
                        rect.width() > 0.0
                            && rect.left() >= area.left() - 1e-3
                            && rect.right() <= area.right() + 1e-3
                            && rect.top() >= area.top() - 1e-3
                            && rect.bottom() <= area.bottom() + 1e-3,
                        "button {i} out of bounds {:?} in {:?} at scale={scale} lang={}",
                        rect,
                        area,
                        lang.code()
                    );
                    for (j, other) in rects.iter().enumerate().skip(i + 1) {
                        assert!(
                            !rect.intersects(*other),
                            "buttons {i} ({:?}) and {j} ({:?}) overlap at scale={scale} lang={}",
                            rect,
                            other,
                            lang.code()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn m29yu_fullscreen_drag_pan_when_zoomed_does_not_exit_and_reset_only_active_when_non_default() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);

        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let tex_size = [1920_usize, 1080];
        let mut view = FullscreenView::default();
        let mut fullscreen = true;
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(fullscreen_close_id());

        let run_step = |now: f64,
                        events: Vec<egui::Event>,
                        press: bool,
                        view: &mut FullscreenView,
                        fullscreen: &mut bool,
                        focus: &mut crate::bigpicture::focus::Focus|
         -> FullscreenToolbarLayout {
            let mut out_layout = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(area),
                    time: Some(now),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, press);
                    let labels = fullscreen_toolbar_labels(i18n::Lang::English);
                    let layout = fullscreen_toolbar_layout(ui, area, 1.0, labels);
                    let clip = ui.clip_rect();
                    let can_reset = !view.is_default();
                    let zoom_in_hit = focus.item(ui, fullscreen_zoom_in_id(), layout.zoom_in, clip, Place::Page);
                    let reset_hit = if can_reset {
                        focus.item(ui, fullscreen_reset_id(), layout.reset, clip, Place::Page)
                    } else {
                        shelf_hit(false, || unreachable!())
                    };
                    let close_hit = focus.item(ui, fullscreen_close_id(), layout.close, clip, Place::Page);
                    let stage_resp = ui.interact(
                        layout.stage.intersect(clip),
                        Id::unique("media-fullscreen-stage"),
                        egui::Sense::click_and_drag(),
                    );
                    let stage_close = view.is_default()
                        && stage_resp.clicked()
                        && !stage_resp.dragged()
                        && !stage_resp.drag_stopped();
                    if (close_hit.activated && !focus.moved) || stage_close {
                        *fullscreen = false;
                        view.reset();
                    } else if zoom_in_hit.activated && !focus.moved && view.can_zoom_in() {
                        view.zoom_in();
                    } else if can_reset && reset_hit.activated && !focus.moved {
                        view.reset();
                        restore_focus(focus, fullscreen_close_id());
                    } else if view.is_zoomed()
                        && (stage_resp.dragged() || stage_resp.drag_delta() != Vec2::ZERO)
                    {
                        view.apply_drag(stage_resp.drag_delta(), tex_size, layout.viewport.size());
                    }
                    focus.end(&[fullscreen_close_id()], fullscreen_close_id());
                    out_layout = Some(layout);
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            out_layout.unwrap()
        };

        // Frame 1: measure layout; clicking Reset while in default state must do nothing.
        let layout = run_step(0.05, Vec::new(), false, &mut view, &mut fullscreen, &mut focus);
        let reset_center = layout.reset.center();
        run_step(
            0.10,
            vec![
                egui::Event::PointerMoved(reset_center),
                egui::Event::PointerButton {
                    pos: reset_center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        run_step(
            0.15,
            vec![egui::Event::PointerButton {
                pos: reset_center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        assert!(fullscreen && view.is_default());

        // Zoom in via Zoom+ button -> zoom > 1.0 and Reset becomes active.
        let zoom_in_center = layout.zoom_in.center();
        run_step(
            0.20,
            vec![
                egui::Event::PointerMoved(zoom_in_center),
                egui::Event::PointerButton {
                    pos: zoom_in_center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        run_step(
            0.25,
            vec![egui::Event::PointerButton {
                pos: zoom_in_center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        assert!(fullscreen && view.is_zoomed() && !view.is_default());

        // Drag on stage while zoomed -> updates pan and MUST NOT exit fullscreen.
        let drag_start = layout.stage.center();
        let drag_end = drag_start + vec2(90.0, -45.0);
        run_step(
            0.30,
            vec![
                egui::Event::PointerMoved(drag_start),
                egui::Event::PointerButton {
                    pos: drag_start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        run_step(
            0.35,
            vec![egui::Event::PointerMoved(drag_end)],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        run_step(
            0.40,
            vec![egui::Event::PointerButton {
                pos: drag_end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        assert!(fullscreen, "dragging zoomed stage must not exit fullscreen");
        assert!(view.pan.x > 0.0 && view.pan.y < 0.0, "expected pan update, got {:?}", view.pan);

        // Plain click on stage while zoomed MUST NOT exit fullscreen either.
        run_step(
            0.45,
            vec![
                egui::Event::PointerMoved(drag_start),
                egui::Event::PointerButton {
                    pos: drag_start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        run_step(
            0.50,
            vec![egui::Event::PointerButton {
                pos: drag_start,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        assert!(fullscreen, "clicking zoomed stage must not exit fullscreen");

        // Clicking Reset now restores default view and focuses Exit full screen.
        run_step(
            0.55,
            vec![
                egui::Event::PointerMoved(reset_center),
                egui::Event::PointerButton {
                    pos: reset_center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        run_step(
            0.60,
            vec![egui::Event::PointerButton {
                pos: reset_center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            false,
            &mut view,
            &mut fullscreen,
            &mut focus,
        );
        assert!(fullscreen && view.is_default());
        assert_eq!(focus.current, Some(fullscreen_close_id()));
    }
}
