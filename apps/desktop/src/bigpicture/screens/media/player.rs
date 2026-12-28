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

// Index content changes when any capture is published. Keep that version
// separate from directory identity/permissions and A's immutable publication.
const INITIAL_CHECK_LIMIT: Duration = Duration::from_secs(8);
const RECHECK_LIMIT: Duration = Duration::from_secs(2);
const SETTLE: Duration = Duration::from_millis(30);
static RECHECK_BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    uid: u32,
    gid: u32,
    mode: u32,
}
impl Identity {
    fn of(m: &std::fs::Metadata) -> Self {
        Self { dev: m.dev(), ino: m.ino(), uid: m.uid(), gid: m.gid(), mode: m.mode() }
    }

    fn owned(self, forbidden: u32) -> bool {
        self.uid == recording_trim_uid() && self.mode & forbidden == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version(u64, i64, i64, i64, i64);
impl Version {
    fn of(m: &std::fs::Metadata) -> Self {
        Self(m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileSeal(Identity, Version);
impl FileSeal {
    fn of(m: &std::fs::Metadata) -> Option<Self> {
        m.is_file().then(|| Self(Identity::of(m), Version::of(m)))
    }

    fn read(path: &Path) -> Option<Self> {
        Self::of(&std::fs::symlink_metadata(path).ok()?)
    }
}

fn directory(path: &Path) -> Option<(Identity, Version)> {
    let m = std::fs::symlink_metadata(path).ok()?;
    m.is_dir().then(|| (Identity::of(&m), Version::of(&m)))
}

struct Publication {
    root: PathBuf,
    ancestors: Vec<(PathBuf, Identity)>,
    index: PathBuf,
    index_id: Identity,
    manifest: PathBuf,
    manifest_seal: FileSeal,
    file: File,
    source_seal: FileSeal,
    asset: recording::RecordingAssetReceipt,
}

impl Publication {
    fn pin(root: &Path, root_fd: &File, source_file: File, asset: recording::RecordingAssetReceipt) -> Option<Self> {
        if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir)
            || asset.scope.account == 0 || asset.job_id == 0 || asset.path.parent() != Some(root)
        {
            return None;
        }
        let root_meta = root_fd.metadata().ok()?;
        if !root_meta.is_dir() || directory(root)?.0 != Identity::of(&root_meta) {
            return None;
        }
        let ancestors = root.ancestors()
            .map(|p| Some((p.to_owned(), directory(p)?.0)))
            .collect::<Option<Vec<_>>>()?;
        // The first ancestor is the gallery's open root, not just its pathname.
        if ancestors.first()?.1 != Identity::of(&root_meta) {
            return None;
        }
        let index = root.join(".assets-v1");
        let (index_id, _) = directory(&index)?;
        let manifest = index.join(format!("{}-{}.json", asset.scope.account, asset.job_id));
        let manifest_seal = FileSeal::read(&manifest)?;
        let source_seal = FileSeal::of(&source_file.metadata().ok()?)?;
        if !index_id.owned(0o077) || !manifest_seal.0.owned(0o077)
            || !source_seal.0.owned(0o022) || source_seal.1.0 == 0
            || source_seal.1.0 > video::LOCAL_MAX_BYTES
        {
            return None;
        }
        let p = Self {
            root: root.to_owned(), ancestors, index, index_id, manifest, manifest_seal,
            file: source_file, source_seal, asset,
        };
        p.current_version()?;
        Some(p)
    }

    // Only cheap metadata at frame time. Permission/identity loss is not a
    // recoverable index-version change. The same pinned FD remains in use.
    fn current_version(&self) -> Option<Version> {
        if self.ancestors.iter().any(|(p, id)| directory(p).map(|v| v.0) != Some(*id))
            || FileSeal::read(&self.manifest) != Some(self.manifest_seal)
            || FileSeal::read(&self.asset.path) != Some(self.source_seal)
            || FileSeal::of(&self.file.metadata().ok()?) != Some(self.source_seal)
        {
            return None;
        }
        let (id, version) = directory(&self.index)?;
        (id == self.index_id).then_some(version)
    }

    fn verify(&self, deadline: Instant, cancelled: &AtomicBool) -> Option<Version> {
        self.verify_with(deadline, cancelled, || {
            recording::owned_recording_asset(&self.root, self.asset.scope.account, &self.asset.path)
        })
    }

    // The same proof is required for first playback and for every new version.
    // A staged publication can move the version during a scan, but cannot
    // refresh the deadline or change the required original receipt.
    fn verify_with(
        &self, deadline: Instant, cancelled: &AtomicBool,
        mut owned: impl FnMut() -> Option<recording::RecordingAssetReceipt>,
    ) -> Option<Version> {
        let live = || !cancelled.load(Ordering::Acquire) && Instant::now() < deadline;
        while live() {
            let before = self.current_version()?;
            let receipt = owned();
            let after = self.current_version()?;
            if !live() {
                return None;
            }
            if before == after {
                return (receipt.as_ref() == Some(&self.asset)).then_some(before);
            }
            std::thread::sleep(SETTLE.min(deadline.saturating_duration_since(Instant::now())));
        }
        None
    }
}

struct RecheckPermit;
impl RecheckPermit {
    fn acquire() -> Option<Self> {
        RECHECK_BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| Self)
    }
}
impl Drop for RecheckPermit {
    fn drop(&mut self) {
        RECHECK_BUSY.store(false, Ordering::Release);
    }
}

struct Recheck {
    deadline: Instant,
    job: std::thread::JoinHandle<Option<Version>>,
}
impl Recheck {
    fn start(publication: Arc<Publication>, cancelled: Arc<AtomicBool>, deadline: Instant, ctx: &egui::Context) -> Option<Self> {
        let permit = RecheckPermit::acquire()?;
        let ctx = ctx.clone();
        let job = std::thread::Builder::new().name("local-media-recheck".into()).spawn(move || {
            let _permit = permit;
            let verified = publication.verify(deadline, &cancelled);
            ctx.request_repaint();
            verified
        }).ok()?;
        Some(Self { deadline, job })
    }
}

struct InitialCheck {
    deadline: Instant,
    receipt: std::sync::mpsc::Receiver<Version>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Authorization { Pending, Ready, Revoked }

pub(super) struct Session {
    player: video::Player,
    lease: video::LocalPlayback,
    pub(super) origin: Id,
    scope: (u64, AppId, PathBuf),
    view_epoch: u64,
    uid: libc::uid_t,
    login: Login,
    stamp: FileStamp,
    identity: FileIdentity,
    publication: Arc<Publication>,
    cancelled: Arc<AtomicBool>,
    initial: Option<InitialCheck>,
    verified: Option<Version>,
    recheck: Option<Recheck>,
    play_on_frame: bool,
    closing: Option<Instant>,
    failed: bool,
    preferred: bool,
}

struct Login {
    account: String,
    // This State-owned fence is replaced when the client retires its login
    // state, including logout + re-login delivered between two paints.
    state: std::sync::Weak<AtomicBool>,
}
impl Login {
    fn capture(state: &client::State) -> Self {
        Self { account: state.account.clone(), state: Arc::downgrade(&state.profile_write) }
    }

    fn matches(&self, state: &client::State) -> bool {
        self.account == state.account && self.state.upgrade()
            .is_some_and(|bound| Arc::ptr_eq(&bound, &state.profile_write))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.lease.cancel();
    }
}

impl Session {
    pub(super) fn open(
        g: &Gallery, app: &SteamApp, ctx: &egui::Context, source: PathBuf, origin: Id, view_epoch: u64,
    ) -> Option<Self> {
        let scope = g.scope.clone()?;
        if ctx.viewport_id() != egui::ViewportId::ROOT || app.exiting || app.login.cancelling
            || app.login.signing_in.is_some() || !g.same_scope(app, scope.1)
            || !g.selection_ready(true) || !can_offer(g.album.as_ref(), g.shared)
        {
            return None;
        }
        let a = g.album.as_ref()?;
        let stamp = a.inspected?;
        let identity_expected = a.selected_id?;
        let (root_fd, root) = a.entry_dir(a.at)?;
        if a.current_local_path().as_deref() != Some(source.as_path()) || source.parent() != Some(root)
            || recording::default_recordings_dir().as_deref() != Some(root)
        {
            return None;
        }
        let asset = recording::owned_recording_assets(root, scope.0).remove(&source)?;
        if asset.container != recording::RecordingAssetContainer::Mp4 || asset.scope.account != scope.0
            || (scope.1 != 0 && asset.scope.app_id != scope.1)
        {
            return None;
        }
        let name = a.names.get(a.at)?;
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(fd(root_fd).join(name)).ok()?;
        let m = file.metadata().ok()?;
        if entry_stamp(name, &m) != Some(stamp) || identity(&m) != Some(identity_expected) {
            return None;
        }

        let source_reader = file.try_clone().ok()?;
        let publication = Arc::new(Publication::pin(root, root_fd, file, asset)?);
        let cancelled = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&publication);
        let abort = Arc::clone(&cancelled);
        let (tx, receipt) = std::sync::mpsc::sync_channel(1);
        let deadline = Instant::now() + INITIAL_CHECK_LIMIT;
        let ticket = next_media_d01_instance();
        let token = video::LocalFile::new(source_reader, m.len(), ticket, move |bytes| {
            use sha2::{Digest, Sha256};
            if abort.load(Ordering::Acquire) || Instant::now() >= deadline
                || format!("{:x}", Sha256::digest(bytes)) != observed.asset.sha256
            {
                return false;
            }
            // The codec verifies its own bytes; the shared proof additionally
            // checks the authoritative unique manifest and exact open source.
            observed.verify(deadline, &abort).is_some_and(|version| tx.send(version).is_ok())
        }).ok()?;
        let (player, lease) = video::Player::new_local(ctx, token, video::Options::default()).ok()?;
        Some(Self {
            player, lease, origin, scope, view_epoch, uid: recording_trim_uid(),
            login: Login::capture(&app.state), stamp, identity: identity_expected,
            publication, cancelled, initial: Some(InitialCheck { deadline, receipt }), verified: None,
            recheck: None, play_on_frame: true, closing: None, failed: false, preferred: true,
        })
    }

    fn selected(&self, g: &Gallery, app: &SteamApp, page_epoch: u64, ctx: &egui::Context) -> bool {
        if ctx.viewport_id() != egui::ViewportId::ROOT || app.exiting || app.login.cancelling
            || app.login.signing_in.is_some() || g.shared || page_epoch != self.view_epoch
            || self.uid != recording_trim_uid() || !self.login.matches(&app.state)
            || g.scope.as_ref() != Some(&self.scope) || !g.same_scope(app, self.scope.1)
        {
            return false;
        }
        let Some(a) = &g.album else { return false };
        a.inspected == Some(self.stamp) && a.selected_id == Some(self.identity)
            && a.current_kind() == Some(MediaKind::Clip)
            && a.sources.get(a.at) == Some(&EntrySource::Recordings)
            && a.current_local_path().as_ref() == Some(&self.publication.asset.path)
            && a.entry_dir(a.at).is_some_and(|(dir, root)| {
                root == self.publication.root.as_path() && dir.metadata().is_ok_and(|m| {
                    m.is_dir() && self.publication.ancestors.first().is_some_and(|(_, id)| *id == Identity::of(&m))
                })
            })
    }

    fn check_publication(&mut self, ctx: &egui::Context, now: Instant) -> Authorization {
        use std::sync::mpsc::TryRecvError;
        let Some(current) = self.publication.current_version() else { return Authorization::Revoked };
        if let Some(initial) = &self.initial {
            if now >= initial.deadline {
                return Authorization::Revoked;
            }
            match initial.receipt.try_recv() {
                Ok(version) => { self.initial = None; self.verified = Some(version); }
                Err(TryRecvError::Empty) => return Authorization::Pending,
                Err(TryRecvError::Disconnected) => return Authorization::Revoked,
            }
        }
        let deadline = if let Some(active) = &self.recheck {
            if now >= active.deadline {
                return Authorization::Revoked;
            }
            if !active.job.is_finished() {
                return Authorization::Pending;
            }
            let active = self.recheck.take().expect("finished recheck");
            let Some(version) = active.job.join().ok().flatten() else { return Authorization::Revoked };
            if self.publication.current_version() == Some(version) {
                self.verified = Some(version);
                return Authorization::Ready;
            }
            // The evidence raced another index version before the UI consumed
            // it. Keep audio/frame gated; reuse the deadline, never the proof.
            active.deadline
        } else {
            if self.verified == Some(current) {
                return Authorization::Ready;
            }
            // Old PCM is invalidated by a seek epoch; a pause alone can keep
            // buffered audio. Paused/ended playback keeps its existing frame
            // and position, but that frame is not submitted while pending.
            if !self.player.is_paused() && self.player.status() != video::Status::Ended {
                let pos = self.player.position();
                self.player.pause();
                self.player.seek(pos);
                self.play_on_frame = true;
            }
            now + RECHECK_LIMIT
        };
        self.recheck = Recheck::start(Arc::clone(&self.publication), Arc::clone(&self.cancelled), deadline, ctx);
        if self.recheck.is_some() { Authorization::Pending } else { Authorization::Revoked }
    }

    pub(super) fn close(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.lease.cancel();
        self.closing.get_or_insert_with(Instant::now);
    }

    fn is_quiescent(&mut self) -> bool {
        if self.recheck.as_ref().is_some_and(|job| job.job.is_finished()) {
            if let Some(done) = self.recheck.take() {
                let _ = done.job.join();
            }
        }
        self.lease.is_quiescent() && self.recheck.is_none()
    }

    fn control(&self, slot: usize) -> Id {
        Id::new(("managed-clip", self.lease.ticket(), slot))
    }
}

pub(super) fn page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,area:Rect)->bool{
    let Some(mut s)=bp.media.local_player.take() else{return false;};
    let visible=ui.is_enabled() && ui.is_visible() && area.intersect(ui.clip_rect()).is_positive()
        && ui.ctx().input(|i|i.viewport().focused!=Some(false) && i.viewport().minimized!=Some(true));
    let valid = visible && s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx());
    if !valid || (s.closing.is_none() && !s.lease.renew_visible()) {
        s.close();
    }
    let mut authorized = false;
    if s.closing.is_none() {
        let verdict = s.check_publication(ui.ctx(), Instant::now());
        // Poll status even on a rejected initial receipt so existing decode
        // failure feedback is retained. Pending frames are never submitted.
        s.player.poll(ui.ctx());
        if s.player.status() == video::Status::Failed {
            s.failed = true;
            s.close();
        } else if verdict == Authorization::Revoked {
            s.close();
        } else if verdict == Authorization::Ready {
            // The decoder poll is not part of the authorization snapshot.
            // Recheck right before submitting a frame or routing controls.
            match s.check_publication(ui.ctx(), Instant::now()) {
                Authorization::Ready => authorized = true,
                Authorization::Pending => {}
                Authorization::Revoked => s.close(),
            }
        }
    }
    if s.closing.is_some(){
        if s.is_quiescent(){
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
    if let Some(frame)=authorized.then(|| s.player.local_decoded_frame()).flatten().filter(|f|f.ticket==s.lease.ticket()){
        let ratio=(stage.width()/frame.size.x).min(stage.height()/frame.size.y);
        let dest=Rect::from_center_size(stage.center(),frame.size*ratio);
        if dest.intersect(clip).is_positive(){
            painter.image(frame.texture,dest,Rect::from_min_max(pos2(0.0,0.0),pos2(1.0,1.0)),Color32::WHITE);
            frame_ready=s.lease.mark_view_frame(&frame);
            if frame_ready && s.play_on_frame {
                s.play_on_frame=false;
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
    bp.media.local_player=Some(s);
    ui.ctx().request_repaint_after(if authorized { Duration::from_millis(120) } else { SETTLE });
    true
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
    // These fixtures are synthetic byte strings, not playable media. The
    // signed authority still reads real private manifests and hashes the FD.
    fn private_bytes(path: &Path, bytes: &[u8]) {
        use std::io::Write;
        OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(path).unwrap().write_all(bytes).unwrap();
    }

    fn asset_json(path: &Path, job: u64, app: u32, bytes: &[u8]) -> Vec<u8> {
        use sha2::{Digest, Sha256};
        serde_json::to_vec(&serde_json::json!({
            "scope": { "account": 7, "app_id": app, "session": 1, "output": "fixture" },
            "job_id": job,
            "path": path,
            "duration_ms": 1000,
            "container": recording::RecordingAssetContainer::Mp4,
            "sha256": format!("{:x}", Sha256::digest(bytes)),
            "stamp": recording::TrimSourceStamp::read(path).unwrap(),
        })).unwrap()
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        a: PathBuf,
        publication: Publication,
    }
    impl Fixture {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            std::fs::DirBuilder::new().mode(0o700).create(root.join(".assets-v1")).unwrap();
            let a = root.join("A.mp4");
            private_bytes(&a, b"synthetic A");
            private_bytes(&root.join(".assets-v1/7-1.json"), &asset_json(&a, 1, 11, b"synthetic A"));
            let asset = recording::owned_recording_asset(&root, 7, &a).unwrap();
            let publication = Publication::pin(&root, &File::open(&root).unwrap(), File::open(&a).unwrap(), asset).unwrap();
            Self { _tmp: tmp, root, a, publication }
        }

        fn verify(&self) -> Option<Version> {
            self.publication.verify(Instant::now() + RECHECK_LIMIT, &AtomicBool::new(false))
        }
    }

    #[test]
    fn w20_coder12_other_app_stages_do_not_revoke_a() {
        let f = Fixture::new();
        let p = &f.publication;
        let before = f.verify().unwrap();
        let b = f.root.join("B.mp4");
        private_bytes(&b, b"synthetic B");
        assert_eq!(p.current_version(), Some(before)); // gallery root version is irrelevant

        let staged = f.root.join(".assets-v1/.stage-B");
        private_bytes(&staged, &asset_json(&b, 2, 22, b"synthetic B"));
        let during = f.verify().unwrap();
        assert_ne!(during, before);
        assert_eq!(p.current_version(), Some(during));
        std::fs::rename(staged, f.root.join(".assets-v1/7-2.json")).unwrap();
        let after = f.verify().unwrap();
        assert_ne!(after, during);
        assert_eq!(p.current_version(), Some(after));
        assert_eq!(p.asset.scope.app_id, 11);
    }

    #[test]
    fn w20_coder12_racing_scan_never_seals_previous_directory_version() {
        let f = Fixture::new();
        let before = f.verify().unwrap();
        let p = &f.publication;
        let cancel = AtomicBool::new(false);
        let mut scans = 0;
        let observed = p.verify_with(Instant::now() + RECHECK_LIMIT, &cancel, || {
            scans += 1;
            let answer = recording::owned_recording_asset(&f.root, 7, &f.a);
            if scans == 1 {
                private_bytes(&f.root.join(".assets-v1/.staged"), b"unpublished");
            }
            answer
        }).unwrap();
        assert_eq!(scans, 2);
        assert_ne!(observed, before);
        assert_eq!(p.current_version(), Some(observed));

        assert_eq!(p.verify_with(Instant::now() + RECHECK_LIMIT, &cancel, || {
            cancel.store(true, Ordering::Release);
            Some(p.asset.clone())
        }), None);
        assert_eq!(p.verify_with(Instant::now(), &AtomicBool::new(false), || {
            panic!("expired proof must not read files")
        }), None);
    }

    #[test]
    fn w20_coder12_ambiguous_path_or_immutable_replacement_revokes() {
        let f = Fixture::new();
        private_bytes(&f.root.join(".assets-v1/7-2.json"), &asset_json(&f.a, 2, 22, b"synthetic A"));
        assert!(f.publication.current_version().is_some());
        assert_eq!(f.verify(), None);

        let f = Fixture::new();
        let manifest = f.root.join(".assets-v1/7-1.json");
        std::fs::rename(&manifest, f.root.join("saved-manifest")).unwrap();
        private_bytes(&manifest, &asset_json(&f.a, 1, 11, b"synthetic A"));
        assert_eq!(f.publication.current_version(), None);

        let f = Fixture::new();
        std::fs::rename(&f.a, f.root.join("old-A")).unwrap();
        private_bytes(&f.a, b"synthetic A");
        assert_eq!(f.publication.current_version(), None);
    }

    #[test]
    fn w20_coder12_index_and_ancestor_identity_are_not_retryable_versions() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        std::fs::set_permissions(f.root.join(".assets-v1"), std::fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(f.publication.current_version(), None);

        let f = Fixture::new();
        let old = std::fs::metadata(&f.root).unwrap().mode();
        std::fs::set_permissions(&f.root, std::fs::Permissions::from_mode((old & 0o777) ^ 0o040)).unwrap();
        assert_eq!(f.publication.current_version(), None);

        let f = Fixture::new();
        let index = f.root.join(".assets-v1");
        let retired = f.root.join("retired-index");
        std::fs::rename(&index, &retired).unwrap();
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&index).unwrap();
        std::fs::rename(retired.join("7-1.json"), index.join("7-1.json")).unwrap();
        assert_eq!(f.publication.current_version(), None);
    }

    #[test]
    fn w20_coder12_login_reset_retires_same_owner_in_new_session() {
        use client::Event;
        let mut state = client::State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        state.apply(&login);
        let bound = Login::capture(&state);
        assert!(bound.matches(&state));
        state.apply(&Event::LoggedOut { reason: "fixture".into() });
        state.apply(&login);
        assert_eq!(state.steam_id, 7);
        assert!(!bound.matches(&state));
    }

}
