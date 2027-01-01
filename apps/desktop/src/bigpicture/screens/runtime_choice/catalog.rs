//! One bounded, read-only catalog task on the app's existing Tokio runtime.
//! Its receipt is owned by the current picker visit; no script execution or
//! preference changes occur here. Row selection and Apply revalidate live.
use super::*;
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_secs(8);
static SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);

struct Permit<'a>(&'a AtomicBool);
impl<'a> Permit<'a> {
    fn try_take(gate: &'a AtomicBool) -> Option<Self> {
        gate.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| Self(gate))
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) trait CatalogEnv: Send + Sync {
    fn live_pin(&self, id: AppId) -> Option<String>;
    fn live_global(&self) -> Option<String>;
    fn read_source(&self, seed: &Result<SourceSeed, Issue>) -> Result<Result<Source, Issue>, Issue>;
    fn seed_mount_current(&self, seed: &Result<SourceSeed, Issue>) -> bool;
    fn steam_root(&self) -> Option<PathBuf>;
    fn discover_candidates(&self, root: &Path) -> Vec<CompatTool>;
    fn watched_tool_dirs(&self, root: &Path) -> Vec<PathBuf>;
    #[cfg(test)]
    fn after_discover(&self, _root: &Path) {}
    #[cfg(test)]
    fn after_inspect(&self, _root: &Path) {}
    #[cfg(test)]
    fn after_registry(&self, _root: &Path) {}
}

pub(super) struct LiveCatalogEnv;
pub(super) static LIVE_CATALOG_ENV: LiveCatalogEnv = LiveCatalogEnv;

fn live_compat_tool_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.join("compatibilitytools.d")];
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        dirs.push(xdg.join("wine-cellar"));
        dirs.push(xdg.join("Steam").join("compatibilitytools.d"));
    }
    if let Some(home) = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        let local_share = home.join(".local").join("share");
        dirs.push(local_share.join("wine-cellar"));
        dirs.push(local_share.join("Steam").join("compatibilitytools.d"));
    }
    dirs.push(PathBuf::from("/usr/share/steam/compatibilitytools.d"));
    dirs.push(PathBuf::from("/usr/local/share/steam/compatibilitytools.d"));
    dirs.push(PathBuf::from("/usr/share/wine-cellar"));
    dedup_paths(dirs)
}

impl CatalogEnv for LiveCatalogEnv {
    fn live_pin(&self, id: AppId) -> Option<String> {
        client::app_proton(id)
    }

    fn live_global(&self) -> Option<String> {
        client::proton_override()
    }

    fn read_source(&self, seed: &Result<SourceSeed, Issue>) -> Result<Result<Source, Issue>, Issue> {
        match seed {
            Ok(seed) if seed.mount_current() => Ok(seed.read()),
            Ok(_) => Err(Issue::Storage),
            Err(issue) => Ok(Err(*issue)),
        }
    }

    fn seed_mount_current(&self, seed: &Result<SourceSeed, Issue>) -> bool {
        seed.as_ref().is_ok_and(|seed| seed.mount_current()) || seed.is_err()
    }

    fn steam_root(&self) -> Option<PathBuf> {
        local::find_steam_root()
    }

    fn discover_candidates(&self, root: &Path) -> Vec<CompatTool> {
        compat::compat_registration_candidates(root)
    }

    fn watched_tool_dirs(&self, root: &Path) -> Vec<PathBuf> {
        live_compat_tool_dirs(root)
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub(super) id: AppId,
    pub(super) current: Option<String>,
    pub(super) global: Option<String>,
    pub(super) seed: Result<SourceSeed, Issue>,
    // Only a read-only unavailable review Refresh supplies this old draft.
    pub(super) review: Option<Check>,
    #[cfg(test)]
    env: Option<Arc<dyn CatalogEnv>>,
}
impl Request {
    pub(super) fn new(
        id: AppId,
        current: Option<String>,
        global: Option<String>,
        seed: Result<SourceSeed, Issue>,
        review: Option<Check>,
    ) -> Self {
        Self {
            id,
            current,
            global,
            seed,
            review,
            #[cfg(test)]
            env: None,
        }
    }

    #[cfg(test)]
    fn with_env(mut self, env: Arc<dyn CatalogEnv>) -> Self {
        self.env = Some(env);
        self
    }

    fn env(&self) -> &dyn CatalogEnv {
        #[cfg(test)]
        if let Some(env) = &self.env {
            return env.as_ref();
        }
        &LIVE_CATALOG_ENV
    }

    pub(super) fn matches(&self, current: &Option<String>, global: &Option<String>,
        seed: &Result<SourceSeed, Issue>) -> bool {
        &self.current == current && &self.global == global && match (&self.seed, seed) {
            (Ok(old), Ok(fresh)) => old.same(fresh),
            (Err(old), Err(fresh)) => old == fresh,
            _ => false,
        }
    }

    fn read(&self) -> Result<Snapshot, Issue> {
        let env = self.env();
        if env.live_pin(self.id) != self.current
            || env.live_global() != self.global {
            return Err(Issue::Storage);
        }
        let checked = env.read_source(&self.seed)?;
        let native = checked.as_ref().ok().and_then(|s| s.native);
        let needs_catalog = checked.is_ok() && !matches!(native, Some((_, false)));
        let needs_tool = |choice: Option<&str>| {
            checked.is_ok() && matches!(route(choice, native), Route::Default | Route::Named(_))
        };
        let needs_observation = needs_catalog
            || needs_tool(self.current.as_deref())
            || self.review.as_ref().is_some_and(|old| needs_tool(old.choice.as_deref()));

        let (saved, catalog, automatic_check, default_check, default, builds, review, revision) =
            if needs_observation {
                let source = checked.as_ref().expect("observation requires verified source");
                let obs = CatalogObservation::capture(env, self.id)?;
                let saved = obs.check(source.clone(), self.current.clone(), self.global.as_deref());
                let automatic_check = if self.current.is_none() {
                    saved.clone()
                } else {
                    obs.check(source.clone(), None, self.global.as_deref())
                };
                let default_check = native
                    .is_some_and(|(_, win)| win)
                    .then(|| {
                        obs.check(
                            source.clone(),
                            Some(client::DEFAULT_PROTON.into()),
                            self.global.as_deref(),
                        )
                    })
                    .filter(|check| check.issue.is_none() && check.tool.is_some());
                let default = default_check.as_ref().and_then(|check| {
                    check.tool.as_ref().map(|tool| {
                        catalog_label(tool, check.witness.as_ref().is_some_and(|w| w.arm64))
                    })
                });
                let catalog = if needs_catalog {
                    obs.catalog_rows(source)
                } else {
                    Vec::new()
                };
                let builds = catalog
                    .iter()
                    .filter_map(|r| r.check.choice.clone().map(|name| (name, r.label.clone())))
                    .collect();
                let review = self.review.as_ref().map(|old| {
                    obs.check(source.clone(), old.choice.clone(), self.global.as_deref())
                });
                (saved, catalog, automatic_check, default_check, default, builds, review, Some(obs.revision))
            } else {
                let saved = check_without_catalog(checked.clone(), self.current.clone());
                let review = self
                    .review
                    .as_ref()
                    .map(|old| check_without_catalog(checked.clone(), old.choice.clone()));
                let automatic_check = check_without_catalog(checked, None);
                (saved, Vec::new(), automatic_check, None, None, Vec::new(), review, None)
            };

        if !env.seed_mount_current(&self.seed)
            || env.live_pin(self.id) != self.current
            || env.live_global() != self.global {
            return Err(Issue::Storage);
        }
        Ok(Snapshot { saved, catalog, automatic_check, default_check, native, default, builds, review, revision })
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) saved: Check,
    pub(super) catalog: Vec<CatalogChoice>,
    pub(super) automatic_check: Check,
    pub(super) default_check: Option<Check>,
    pub(super) native: Option<(bool,bool)>,
    pub(super) default: Option<String>,
    pub(super) builds: Vec<(String,String)>,
    pub(super) review: Option<Check>,
    pub(super) revision: Option<CatalogRevision>,
}

impl Snapshot {
    pub(super) fn revision_admissible(&self, env: &dyn CatalogEnv) -> bool {
        self.revision
            .as_ref()
            .is_none_or(|rev| rev.publish_still_current(env))
    }
}

pub(super) fn unchanged_review(old: Option<&Check>, fresh: Option<Check>) -> Option<Check> {
    // An available draft/changed registration is never introduced by Refresh.
    fresh.filter(|new| old.is_some_and(|old| !old.can_apply() && old == new))
}
struct Completion {
    finished_at: Instant,
    result: Result<Snapshot, Issue>,
}

type Receipt = Arc<OnceLock<Completion>>;

#[derive(Clone)]
enum Phase {
    Waiting,
    Running(Receipt),
    Failed(Issue, u64),
}

#[derive(Clone)]
pub(super) struct Job {
    visit: Id,
    pub(super) seen_frame: u64,
    started: Instant,
    pub(super) opener: Option<Id>,
    pub(super) changed: bool,
    pub(super) request: Arc<Request>,
    phase: Phase,
}

impl Job {
    pub(super) fn new(visit: Id, frame: u64, opener: Option<Id>, changed: bool,
        request: Request) -> Self {
        Self { visit, seen_frame: frame, started: Instant::now(), opener, changed,
            request: Arc::new(request), phase: Phase::Waiting }
    }

    pub(super) fn continues(&self, visit: Id, frame: u64) -> bool {
        picker_continues(self.visit, visit, self.seen_frame, frame)
    }

    pub(super) fn fail(&mut self, issue: Issue, frame: u64) {
        self.phase = Phase::Failed(issue, frame);
    }
    pub(super) fn failure(&self) -> Option<(Issue,u64)> {
        match &self.phase {
            Phase::Failed(issue,frame) => Some((*issue,*frame)),
            _ => None,
        }
    }

    fn expired_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= READ_TIMEOUT
    }

    fn resolve_at(&mut self, now: Instant, frame: u64) -> Option<Snapshot> {
        let result = match &self.phase {
            Phase::Waiting if self.expired_at(now) => Err(Issue::Busy),
            Phase::Running(receipt) => match receipt.get() {
                // A completed read is judged by the worker's clock, not by
                // the frame that finally observes it. Read the receipt once:
                // a late publication must not replace a retired job.
                Some(done) if !self.expired_at(done.finished_at) => done.result.clone(),
                Some(_) => Err(Issue::Access),
                None if self.expired_at(now) => Err(Issue::Access),
                None => return None,
            },
            _ => return None,
        };
        match result {
            Ok(snapshot) => Some(snapshot),
            Err(issue) => {
                self.fail(issue,frame);
                None
            }
        }
    }

    pub(super) fn admit_snapshot(
        &mut self,
        snapshot: Snapshot,
        frame: u64,
        current: &Option<String>,
        global: &Option<String>,
        live_pin: &Option<String>,
        live_global: &Option<String>,
        fresh: &Result<SourceSeed, Issue>,
    ) -> Option<Snapshot> {
        if live_pin == current
            && live_global == global
            && self.request.matches(live_pin, live_global, fresh)
            && snapshot.revision_admissible(self.request.env())
        {
            Some(snapshot)
        } else {
            self.fail(Issue::Storage, frame);
            None
        }
    }

    pub(super) fn poll(&mut self, rt: &tokio::runtime::Runtime, ctx: &egui::Context,
        frame: u64, may_start: bool) -> Option<Snapshot> {
        let now = Instant::now();
        if matches!(&self.phase,Phase::Waiting) && may_start && !self.expired_at(now)
            && let Some(permit) = Permit::try_take(&SCAN_ACTIVE)
        {
            let result = Arc::new(OnceLock::new());
            let weak = Arc::downgrade(&result);
            let request = self.request.clone();
            let ctx = ctx.clone();
            self.phase = Phase::Running(result);
            // Reserve before submitting: at most one queued/running catalog
            // scan globally. Retired views do not enqueue one per paint.
            drop(rt.spawn_blocking(move || {
                let _permit = permit;
                if weak.strong_count() == 0 { return; }
                let read = request.read();
                let finished_at = Instant::now();
                if let Some(result) = weak.upgrade() {
                    let _ = result.set(Completion { finished_at, result:read });
                    ctx.request_repaint();
                }
            }));
        }
        self.resolve_at(now, frame)
    }
}

// A Properties Back or navigation may leave this view without another
// runtime-choice paint. Drop its receipt on the first unpainted frame of its
// viewport; no stale result can reopen the picker or keep a queued read alive.
pub(super) fn observe_page(ctx: &egui::Context, key: Id, picker_key: Id, origin_key: Id) {
    let marker = key.with("lifecycle");
    if ctx.data(|d| d.get_temp::<bool>(marker)).unwrap_or(false) { return; }
    ctx.data_mut(|d| d.insert_temp(marker,true));
    let viewport = ctx.viewport_id();
    ctx.on_end_pass("runtime-picker-catalog-lifecycle", Arc::new(move |ui| {
        let ctx = ui.ctx();
        if ctx.viewport_id() != viewport || ctx.will_discard() { return; }
        let frame = ctx.cumulative_frame_nr();
        let absent = ctx.data(|d| d.get_temp::<Job>(key)
            .is_some_and(|job| job.seen_frame != frame));
        let picker_absent = ctx.data(|d| d.get_temp::<Picker>(picker_key)
            .is_some_and(|picker| picker.seen_frame != frame));
        let painted_job = ctx.data(|d| d.get_temp::<Job>(key)
            .is_some_and(|job| job.seen_frame == frame));
        ctx.data_mut(|d| {
            if absent { d.remove::<Job>(key); }
            if picker_absent { d.remove::<Picker>(picker_key); }
            // An origin can belong to a current read/return instead of the
            // old picker. Keep it only while a current view or job owns it.
            if !painted_job && d.get_temp::<Picker>(picker_key).is_none() {
                d.remove::<ReviewOrigin>(origin_key);
            }
        });
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request::new(42, Some("synthetic".into()), None, Err(Issue::Library), None)
    }

    fn seed(mount: u64, executable: &str) -> SourceSeed {
        // Serde-only identity; never probe this fictional pathname.
        let volume: LibraryId = serde_json::from_value(serde_json::json!({
            "root":"/synthetic-library","canonical":"/synthetic-library","boot":"fixture",
            "mount":mount,"unique_mount":mount,"mount_point":"/synthetic-library",
            "device":1,"root_inode":2,"apps_inode":3,"apps_device":1
        })).unwrap();
        SourceSeed { volume, dir: "/synthetic-library/steamapps/common/game".into(),
            app: model::OwnedApp { app_id:42,kind:"game".into(),
                launch:vec![model::LaunchOption { executable:executable.into(),
                    os_list:"windows".into(), ..Default::default() }], ..Default::default() } }
    }

    fn synthetic_check() -> Check {
        Check { choice:Some("synthetic".into()), tool:None, runtime:None, witness:None,
            linux:false, issue:Some(Issue::Missing),
            source:Some(Source { volume:seed(1,"fixture.exe").volume, native:None }) }
    }

    fn synthetic_snapshot() -> Snapshot {
        Snapshot { saved:synthetic_check(), catalog:Vec::new(),
            automatic_check:Check { choice: None, issue: Some(Issue::Empty), ..synthetic_check() },
            default_check:None,native:None,default:None,builds:Vec::new(),review:None,revision:None }
    }

    fn in_flight(job: &mut Job) -> Receipt {
        let receipt = Arc::new(OnceLock::new());
        job.phase = Phase::Running(receipt.clone());
        receipt
    }

    #[test]
    fn w52_runtime_catalog_worker_admits_one_and_retires_old_visit() {
        let gate = AtomicBool::new(false);
        let permit = Permit::try_take(&gate).unwrap();
        assert!(Permit::try_take(&gate).is_none());
        drop(permit);
        assert!(Permit::try_take(&gate).is_some());

        let visit = Id::new((41_u64,2_u64,42_u32,3_u64));
        let other = Id::new((41_u64,3_u64,42_u32,3_u64));
        let mut job = Job::new(visit,10,None,false,request());
        assert!(job.continues(visit,11));
        assert!(!job.continues(other,11));
        assert!(!job.continues(visit,12)); // Back/unpainted visit, same app
        let deadline = job.started + READ_TIMEOUT;
        assert!(job.resolve_at(deadline,11).is_none());
        assert_eq!(job.failure(),Some((Issue::Busy,11)));

        let mut job = Job::new(visit,12,None,false,request());
        let old = in_flight(&mut job);
        let deadline = job.started + READ_TIMEOUT;
        assert!(job.resolve_at(deadline - Duration::from_millis(1),12).is_none());
        assert_eq!(job.failure(),None);
        assert!(job.resolve_at(deadline,13).is_none());
        assert_eq!(job.failure(),Some((Issue::Access,13)));
        let mut replacement = Job::new(visit,20,None,false,request());
        assert!(old.set(Completion { finished_at:deadline, result:Ok(synthetic_snapshot()) }).is_ok());
        assert!(job.resolve_at(deadline,14).is_none()); // timed-out job remains retired
        assert_eq!(job.failure(),Some((Issue::Access,13)));
        let replacement_started = replacement.started;
        assert!(replacement.resolve_at(replacement_started,20).is_none());
        assert_eq!(replacement.failure(),None); // old receipt cannot populate a fresh job
    }

    #[test]
    fn w53_runtime_catalog_ready_before_deadline_survives_late_paint() {
        let visit = Id::new(("catalog",42));
        let early = Duration::from_millis(7_900);
        let late = Duration::from_millis(8_100);

        let mut job = Job::new(visit,10,None,false,request());
        let started = job.started;
        assert!(in_flight(&mut job).set(Completion {
            finished_at:started + early, result:Ok(synthetic_snapshot()),
        }).is_ok());
        let snapshot = job.resolve_at(started + late,11).unwrap();
        assert_eq!(snapshot.saved,synthetic_check());
        assert_eq!(job.failure(),None);

        for (elapsed,result,expected) in [
            (early,Err(Issue::Storage),Issue::Storage),
            (READ_TIMEOUT,Ok(synthetic_snapshot()),Issue::Access),
            (late,Ok(synthetic_snapshot()),Issue::Access),
            (late,Err(Issue::Storage),Issue::Access),
        ] {
            let mut job = Job::new(visit,10,None,false,request());
            let started = job.started;
            assert!(in_flight(&mut job).set(Completion { finished_at:started + elapsed, result }).is_ok());
            assert!(job.resolve_at(started + late,11).is_none());
            assert_eq!(job.failure(),Some((expected,11)));
        }
    }

    #[test]
    fn w52_runtime_back_unpainted_frame_retires_old_picker_origin_and_catalog_receipt() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key=Id::new("synthetic-back-picker");
        let catalog_key=key.with("catalog");
        let origin_key=key.with("origin");
        let visit=key.with(("app",42,1));
        let opener=visit.with("choice");
        let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
            let frame=ui.ctx().cumulative_frame_nr();
            observe_page(ui.ctx(),catalog_key,key,origin_key);
            let picker=Picker {
                visit, first_frame:frame, seen_frame:frame, review_opened:frame,
                opener:Some(opener), review_scroll:0.0, saved:synthetic_check(),
                catalog:Vec::new(),
                automatic_check:Check { choice: None, issue: Some(Issue::Empty), ..synthetic_check() },
                default_check:None, draft:Some(synthetic_check()),
                changed:false, save_failed:false, device_error:false,aux_return:None,
                dependency_visit:visit.with("deps"), draft_dependency:Some(visit.with("draft-deps")),
            };
            let rect=Rect::from_min_size(pos2(20.0,20.0),vec2(100.0,40.0));
            let origin=ReviewOrigin::capture(visit,opener,rect,rect).unwrap();
            ui.ctx().data_mut(|d|{
                d.insert_temp(key,picker);
                d.insert_temp(catalog_key,Job::new(visit,frame,Some(opener),false,request()));
                d.insert_temp(origin_key,origin);
            });
        });
        textures.finish(&mut output);
        assert!(ctx.data(|d|d.get_temp::<Picker>(key)).is_some());
        assert!(ctx.data(|d|d.get_temp::<Job>(catalog_key)).is_some());
        assert!(ctx.data(|d|d.get_temp::<ReviewOrigin>(origin_key)).is_some());
        // Back to actual parent page: no picker paint this settled frame.
        let mut output=ctx.run_ui(egui::RawInput::default(),|_|{});
        textures.finish(&mut output);
        assert!(ctx.data(|d|d.get_temp::<Picker>(key)).is_none());
        assert!(ctx.data(|d|d.get_temp::<Job>(catalog_key)).is_none());
        assert!(ctx.data(|d|d.get_temp::<ReviewOrigin>(origin_key)).is_none());
        // New visit (even consecutive frame) can't reuse old app/version/row.
        let next=key.with(("app",43,2));
        assert!(!picker_continues(visit,next,1,2));
        assert_ne!(opener,next.with("choice"));
        assert!(!picker_input_ready(0,2,2,false));
    }

    #[test]
    fn w52_runtime_catalog_publish_rejects_changed_pin_global_and_mount_result() {
        let request = request();
        assert!(request.matches(&Some("synthetic".into()),&None,&Err(Issue::Library)));
        assert!(!request.matches(&None,&None,&Err(Issue::Library)));
        assert!(!request.matches(&request.current,&Some("other".into()),&Err(Issue::Library)));
        assert!(!request.matches(&request.current,&None,&Err(Issue::Storage)));
        assert!(!request.matches(&request.current,&None,&Err(Issue::Busy)));

        let request = Request { seed:Ok(seed(1,"fixture.exe")), ..request };
        assert!(request.matches(&request.current,&None,&Ok(seed(1,"fixture.exe"))));
        assert!(!request.matches(&request.current,&None,&Ok(seed(2,"fixture.exe")))); // same path, replaced mount
        assert!(!request.matches(&request.current,&None,&Ok(seed(1,"replacement.exe")))); // changed build
        assert!(!request.matches(&request.current,&None,&Err(Issue::Access)));

        let visit = Id::new(("catalog",42));
        let next_app = Id::new(("catalog",43));
        let mut job = Job::new(visit,10,None,false,request);
        let started = job.started;
        assert!(in_flight(&mut job).set(Completion {
            finished_at:started + Duration::from_millis(7_900), result:Ok(synthetic_snapshot()),
        }).is_ok());
        assert!(job.resolve_at(started + Duration::from_millis(8_100),11).is_some());
        // The time arbitration does not confer authority to a different
        // visit/install; the consumer still checks both before publication.
        assert!(job.continues(visit,11));
        assert!(!job.continues(next_app,11));
        assert!(job.request.matches(&job.request.current,&None,&Ok(seed(1,"fixture.exe"))));
        assert!(!job.request.matches(&job.request.current,&None,&Ok(seed(2,"fixture.exe"))));
    }

    #[test]
    fn w52_runtime_read_only_review_rechecks_without_rebinding_repaired_tool() {
        let old = synthetic_check();
        assert!(!old.can_apply());
        assert_eq!(unchanged_review(Some(&old),Some(old.clone())),Some(old.clone()));
        let mut repaired = old.clone();
        repaired.issue = None;
        assert!(repaired.can_apply());
        assert!(unchanged_review(Some(&old),Some(repaired.clone())).is_none());
        assert!(unchanged_review(Some(&repaired),Some(repaired.clone())).is_none());
        let mut replaced = old.clone();
        replaced.source.as_mut().unwrap().volume = seed(2,"fixture.exe").volume;
        assert!(unchanged_review(Some(&old),Some(replaced)).is_none());
        assert!(unchanged_review(Some(&old),None).is_none());
    }

    static TEST_SCAN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn elf64_payload(machine: u16) -> [u8; 120] {
        let mut buf = [0u8; 120];
        buf[0..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        buf[16..18].copy_from_slice(&2u16.to_le_bytes());
        buf[18..20].copy_from_slice(&machine.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes());
        buf[52..54].copy_from_slice(&64u16.to_le_bytes());
        buf[54..56].copy_from_slice(&56u16.to_le_bytes());
        buf[56..58].copy_from_slice(&1u16.to_le_bytes());
        buf
    }

    fn write_custom_tool(
        base: &Path,
        folder: &str,
        key: &str,
        display: &str,
        version: &str,
        machine: u16,
    ) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = base.join(folder);
        let wine_dir = dir.join("files").join("bin-arm64");
        std::fs::create_dir_all(&wine_dir).unwrap();
        let vdf = format!(
            "\"compatibilitytools\"\n{{\n  \"compat_tools\"\n  {{\n    \"{key}\"\n    {{\n      \"install_path\" \".\"\n      \"display_name\" \"{display}\"\n      \"from_oslist\" \"windows\"\n      \"to_oslist\" \"linux\"\n    }}\n  }}\n}}\n"
        );
        std::fs::write(dir.join("compatibilitytool.vdf"), vdf).unwrap();
        let script = dir.join("proton");
        std::fs::write(&script, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("version"), version.as_bytes()).unwrap();
        std::fs::write(wine_dir.join("wine"), elf64_payload(machine)).unwrap();
        dir
    }

    fn write_valve_x86_proton(root: &Path, app_id: AppId, folder: &str, display: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let steamapps = root.join("steamapps");
        let dir = steamapps.join("common").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = format!(
            "\"AppState\"\n{{\n  \"appid\" \"{app_id}\"\n  \"name\" \"{display}\"\n  \"installdir\" \"{folder}\"\n}}\n"
        );
        std::fs::write(steamapps.join(format!("appmanifest_{app_id}.acf")), manifest).unwrap();
        let script = dir.join("proton");
        std::fs::write(&script, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    fn init_synthetic_steam_root(root: &Path) {
        std::fs::create_dir_all(root.join("steamapps")).unwrap();
        std::fs::create_dir_all(root.join("compatibilitytools.d")).unwrap();
        std::fs::create_dir_all(root.join("wine-cellar")).unwrap();
    }

    struct SyntheticCatalogEnv {
        pin: std::sync::Mutex<Option<String>>,
        global: std::sync::Mutex<Option<String>>,
        root: std::sync::Mutex<Option<PathBuf>>,
        mount_ok: AtomicBool,
        discover_calls: std::sync::atomic::AtomicUsize,
        on_after_discover: std::sync::Mutex<Option<Box<dyn FnOnce(&Path) + Send>>>,
        on_after_inspect: std::sync::Mutex<Option<Box<dyn FnOnce(&Path) + Send>>>,
        on_after_registry: std::sync::Mutex<Option<Box<dyn FnOnce(&Path) + Send>>>,
    }

    impl SyntheticCatalogEnv {
        fn new(root: Option<PathBuf>, pin: Option<&str>, global: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                pin: std::sync::Mutex::new(pin.map(String::from)),
                global: std::sync::Mutex::new(global.map(String::from)),
                root: std::sync::Mutex::new(root),
                mount_ok: AtomicBool::new(true),
                discover_calls: std::sync::atomic::AtomicUsize::new(0),
                on_after_discover: std::sync::Mutex::new(None),
                on_after_inspect: std::sync::Mutex::new(None),
                on_after_registry: std::sync::Mutex::new(None),
            })
        }

        fn reset_discover_calls(&self) {
            self.discover_calls.store(0, Ordering::SeqCst);
        }

        fn discover_count(&self) -> usize {
            self.discover_calls.load(Ordering::SeqCst)
        }
    }

    impl CatalogEnv for SyntheticCatalogEnv {
        fn live_pin(&self, _id: AppId) -> Option<String> {
            self.pin.lock().unwrap().clone()
        }

        fn live_global(&self) -> Option<String> {
            self.global.lock().unwrap().clone()
        }

        fn read_source(&self, seed: &Result<SourceSeed, Issue>) -> Result<Result<Source, Issue>, Issue> {
            match seed {
                Ok(seed) if self.mount_ok.load(Ordering::SeqCst) => Ok(Ok(Source {
                    volume: seed.volume.clone(),
                    native: Some((false, true)),
                })),
                Ok(_) => Err(Issue::Storage),
                Err(issue) => Ok(Err(*issue)),
            }
        }

        fn seed_mount_current(&self, seed: &Result<SourceSeed, Issue>) -> bool {
            seed.is_err() || self.mount_ok.load(Ordering::SeqCst)
        }

        fn steam_root(&self) -> Option<PathBuf> {
            self.root.lock().unwrap().clone()
        }

        fn discover_candidates(&self, root: &Path) -> Vec<CompatTool> {
            self.discover_calls.fetch_add(1, Ordering::SeqCst);
            compat::compat_registration_candidates_in(root, self.watched_tool_dirs(root))
        }

        fn watched_tool_dirs(&self, root: &Path) -> Vec<PathBuf> {
            vec![root.join("compatibilitytools.d"), root.join("wine-cellar")]
        }

        fn after_discover(&self, root: &Path) {
            if let Some(hook) = self.on_after_discover.lock().unwrap().take() {
                hook(root);
            }
        }

        fn after_inspect(&self, root: &Path) {
            if let Some(hook) = self.on_after_inspect.lock().unwrap().take() {
                hook(root);
            }
        }

        fn after_registry(&self, root: &Path) {
            if let Some(hook) = self.on_after_registry.lock().unwrap().take() {
                hook(root);
            }
        }
    }

    fn run_job_to_settlement(
        rt: &tokio::runtime::Runtime,
        ctx: &egui::Context,
        job: &mut Job,
        frame: u64,
    ) -> Option<Snapshot> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(snapshot) = job.poll(rt, ctx, frame, true) {
                return Some(snapshot);
            }
            if job.failure().is_some() {
                return None;
            }
            assert!(Instant::now() < deadline, "catalog worker did not settle in time");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn register_and_restore_focus(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        visit: Id,
        opener: Id,
        rows: &[Id],
        refresh_id: Id,
    ) -> Option<Id> {
        let origin_key = visit.with("origin-test");
        let bounds = Rect::from_min_size(pos2(24.0, 40.0), vec2(420.0, 360.0));
        let initial = Rect::from_min_size(pos2(24.0, 88.0), vec2(420.0, 44.0));
        let origin = ReviewOrigin::capture(visit, opener, initial, bounds).unwrap();
        let mut bp = BigPicture::default();
        let mut restored = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(bounds), ..Default::default() },
            |ui| {
                ui.ctx().data_mut(|d| d.insert_temp(origin_key, origin));
                bp.focus.current = Some(visit.with("review-refresh"));
                bp.focus.begin(ui, None, true);
                bp.focus.take_press();
                bp.focus.retire_drawer_pointer_for_repaint();
                let mut y = bounds.top() + 8.0;
                for &id in rows {
                    let r = Rect::from_min_size(pos2(bounds.left(), y), vec2(bounds.width(), 44.0));
                    let _ = bp.focus.item(ui, id, r, bounds, Place::Page);
                    y += 48.0;
                }
                let refresh_rect = Rect::from_min_size(pos2(bounds.left(), y), vec2(bounds.width(), 44.0));
                let _ = bp.focus.item(ui, refresh_id, refresh_rect, bounds, Place::Page);
                restore_review_origin(&mut bp, ui, visit, opener, refresh_id, origin_key, bounds);
                restored = bp.focus.current;
            },
        );
        textures.finish(&mut out);
        restored
    }

    #[test]
    fn w53_runtime_catalog_single_observation_stable_and_dual_version_coexistence() {
        let _guard = TEST_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        init_synthetic_steam_root(root);

        let arm_dir = write_custom_tool(
            &root.join("compatibilitytools.d"),
            "ge-arm64",
            "GE-Proton11-7-arm64",
            "Proton 11",
            "11.0-1",
            183,
        );
        let _alt_dir = write_custom_tool(
            &root.join("wine-cellar"),
            "wc-arm64",
            "WC-Proton11-7-arm64",
            "Proton 11",
            "11.0-2",
            183,
        );
        let _x86_dir = write_valve_x86_proton(root, 4_628_710, "Proton 11.0", "Proton 11.0");

        let pin = Some("GE-Proton11-7-arm64".to_owned());
        let env = SyntheticCatalogEnv::new(Some(root.to_path_buf()), pin.as_deref(), None);
        let install_seed = Ok(seed(1, "game.exe"));
        let visit = Id::new(("stable-dual", 42_u32));
        let req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
        let mut job = Job::new(visit, 1, None, false, req);
        let raw_snapshot = run_job_to_settlement(&rt, &ctx, &mut job, 2).expect("stable catalog snapshot");
        assert_eq!(env.discover_count(), 1);
        let snapshot = job
            .admit_snapshot(raw_snapshot, 2, &pin, &None, &pin, &None, &install_seed)
            .expect("stable revision admitted");
        assert_eq!(job.failure(), None);
        assert_eq!(snapshot.saved.issue, None);
        assert_eq!(snapshot.saved.choice, pin);
        assert_eq!(snapshot.catalog.len(), 3);

        let matching_row = snapshot
            .catalog
            .iter()
            .find(|r| r.check.choice.as_deref() == Some("GE-Proton11-7-arm64"))
            .expect("pinned tool present in catalog");
        assert_eq!(snapshot.saved.witness, matching_row.check.witness);
        assert_eq!(snapshot.saved.tool, matching_row.check.tool);
        let def = snapshot
            .default_check
            .as_ref()
            .expect("default tool resolved from same observation");
        let def_row = snapshot
            .catalog
            .iter()
            .find(|r| r.check.choice.as_deref() == def.tool.as_ref().map(|t| t.name.as_str()))
            .expect("default tool matches catalog row");
        assert_eq!(def.witness, def_row.check.witness);

        let native = snapshot.native;
        let default_label = snapshot.default.clone();
        let builds = snapshot.builds.clone();
        let state = client::State::default();
        let picker = Picker::from_snapshot(visit, 2, &job, snapshot, &state, &[], &[]);
        let view = PickerListView::build(&picker, native, default_label.as_deref(), &builds, visit, &state, &[], &[]);
        assert!(view.warning.is_none());
        assert!(view.reset_id.is_none());
        assert!(view.summary.contains(t!("Selected")));
        assert!(view.summary.contains("GE-Proton11-7-arm64"));

        let selected_rows: Vec<_> = view.rows.iter().filter(|r| r.selected).collect();
        assert_eq!(selected_rows.len(), 1);
        assert_eq!(selected_rows[0].choice.as_deref(), Some("GE-Proton11-7-arm64"));
        let opener = selected_rows[0].item;
        assert_eq!(
            opener,
            catalog_focus_id(visit, Some("GE-Proton11-7-arm64"), picker.saved.witness.as_ref())
        );

        let alt_row = view
            .rows
            .iter()
            .find(|r| r.choice.as_deref() == Some("WC-Proton11-7-arm64"))
            .expect("coexisting ARM64 version present");
        assert_ne!(selected_rows[0].label, alt_row.label);
        assert!(!alt_row.unavailable);
        let x86_row = view
            .rows
            .iter()
            .find(|r| r.choice.as_deref() == Some("proton_11"))
            .expect("coexisting x86 version listed as incompatible");
        assert!(x86_row.unavailable);
        assert!(x86_row.label.contains("x86-64") && !x86_row.label.contains("ARM64"));
        assert!(x86_row.status.contains(issue_text(Issue::Architecture)));

        let row_ids: Vec<_> = view.rows.iter().map(|r| r.item).collect();
        assert_eq!(
            register_and_restore_focus(&ctx, &mut textures, visit, opener, &row_ids, view.refresh_id),
            Some(opener)
        );

        // Read-only unavailable review Refresh reopens the exact unchanged x86 review.
        let x86_check = picker
            .catalog
            .iter()
            .find(|r| r.check.choice.as_deref() == Some("proton_11"))
            .unwrap()
            .check
            .clone();
        assert!(!x86_check.can_apply());
        env.reset_discover_calls();
        let review_req = Request::new(42, pin.clone(), None, install_seed.clone(), Some(x86_check.clone()))
            .with_env(env.clone());
        let mut review_job = Job::new(visit, 3, Some(x86_row.item), false, review_req);
        let review_snap = run_job_to_settlement(&rt, &ctx, &mut review_job, 4).unwrap();
        assert_eq!(env.discover_count(), 1);
        let review_snap = review_job
            .admit_snapshot(review_snap, 4, &pin, &None, &pin, &None, &install_seed)
            .unwrap();
        let review_picker = Picker::from_snapshot(visit, 4, &review_job, review_snap, &state, &[], &[]);
        assert_eq!(review_picker.draft, Some(x86_check));
        assert!(!review_picker.changed);

        // Apply live freshness check is NOT weakened: live Check::read_with_env
        // passes while unchanged and rejects after version changes on disk.
        let live_source = Ok(Source { volume: seed(1, "game.exe").volume, native: Some((false, true)) });
        let fresh_same = Check::read_with_env(42, live_source.clone(), pin.clone(), env.as_ref(), || None);
        assert_eq!(apply_review(&picker.saved, &fresh_same, &pin, &pin, || true), ApplyReview::Saved);
        std::fs::write(arm_dir.join("version"), b"11.0-99").unwrap();
        let fresh_changed = Check::read_with_env(42, live_source, pin.clone(), env.as_ref(), || None);
        assert_eq!(
            apply_review(&picker.saved, &fresh_changed, &pin, &pin, || {
                panic!("changed tool version must not apply")
            }),
            ApplyReview::Changed
        );
        assert_eq!(env.live_pin(42), pin);
    }

    #[test]
    fn w53_runtime_automatic_row_retires_on_empty_install_and_architecture_change() {
        let _guard = TEST_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        init_synthetic_steam_root(root);
        let state = client::State::default();
        let pin = Some("removed-tool".to_owned());
        let env = SyntheticCatalogEnv::new(Some(root.to_path_buf()), pin.as_deref(), None);
        let install_seed = Ok(seed(1, "game.exe"));
        let visit = Id::new(("automatic-revision", 42_u32));
        let load = |frame, opener| {
            let request =
                Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut job = Job::new(visit, frame - 1, opener, false, request);
            let raw = run_job_to_settlement(&rt, &ctx, &mut job, frame).expect("catalog read");
            let snapshot = job
                .admit_snapshot(raw, frame, &pin, &None, &pin, &None, &install_seed)
                .expect("catalog revision admitted");
            let native = snapshot.native;
            let default = snapshot.default.clone();
            let builds = snapshot.builds.clone();
            let picker = Picker::from_snapshot(visit, frame, &job, snapshot, &state, &[], &[]);
            let view =
                PickerListView::build(&picker, native, default.as_deref(), &builds, visit, &state, &[], &[]);
            (picker, view)
        };
        let live_automatic = || {
            Check::read_with_env(
                42,
                Ok(Source { volume: seed(1, "game.exe").volume, native: Some((false, true)) }),
                None,
                env.as_ref(),
                || None,
            )
        };

        let (empty, empty_view) = load(2, None);
        assert!(empty.catalog.is_empty());
        let empty_row = empty_view.rows.iter().find(|r| r.choice.is_none()).unwrap();
        let empty_shown = empty_row.shown.and_then(|kind| empty.shown_check(kind));
        assert_eq!(empty_shown.and_then(|check| check.issue), Some(Issue::Empty));
        assert!(!empty_row.selected);
        assert!(selection_still_shown(empty_shown, &live_automatic(), true));

        let dir = write_custom_tool(
            &root.join("wine-cellar"), "ge-added", "GE-Proton11-7-arm64", "Proton 11", "11.0-1", 183,
        );
        let fresh = live_automatic();
        assert!(fresh.witness.as_ref().is_some_and(|w| w.arm64));
        assert!(!selection_still_shown(empty_shown, &fresh, true));
        assert_eq!(env.live_pin(42), pin);

        let (populated, view) = load(4, Some(empty_row.item));
        let new_row = view.rows.iter().find(|r| r.choice.is_none()).unwrap();
        let populated_shown = new_row.shown.and_then(|kind| populated.shown_check(kind));
        assert!(selection_still_shown(populated_shown, &fresh, true));
        assert!(populated.draft.is_none()); // Publishing the list never opens a review.
        assert_ne!(new_row.item, empty_row.item);
        let row_ids: Vec<_> = view.rows.iter().map(|r| r.item).collect();
        assert_eq!(
            register_and_restore_focus(&ctx, &mut textures, visit, empty_row.item, &row_ids, view.refresh_id),
            Some(view.refresh_id)
        );
        assert_eq!(
            register_and_restore_focus(&ctx, &mut textures, visit, new_row.item, &row_ids, view.refresh_id),
            Some(new_row.item)
        );

        // The same registration becomes x86. Neither a stale selection nor an
        // already open review can write the preserved preference on this revision.
        std::fs::write(dir.join("files/bin-arm64/wine"), elf64_payload(62)).unwrap();
        let reclassified = live_automatic();
        assert_eq!(reclassified.issue, Some(Issue::Empty));
        assert!(!selection_still_shown(populated_shown, &reclassified, true));
        assert_eq!(
            apply_review(&fresh, &reclassified, &pin, &pin, || panic!("stale Automatic wrote the pin")),
            ApplyReview::Changed
        );
        let (after, after_view) = load(6, Some(new_row.item));
        let after_row = after_view.rows.iter().find(|r| r.choice.is_none()).unwrap();
        assert_ne!(after_row.item, new_row.item);
        assert!(selection_still_shown(
            after_row.shown.and_then(|kind| after.shown_check(kind)), &reclassified, true,
        ));
        assert_eq!(env.live_pin(42), pin);
    }

    #[test]
    fn w53_runtime_catalog_mid_read_uninstall_rename_and_same_key_replacement_fail_closed_and_retry() {
        let _guard = TEST_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let state = client::State::default();
        let install_seed = Ok(seed(1, "game.exe"));

        // Case A: Mid-read external uninstall of the pinned tool (install & pin untouched).
        {
            let fixture = tempfile::tempdir().unwrap();
            let root = fixture.path();
            init_synthetic_steam_root(root);
            let removed_dir = write_custom_tool(
                &root.join("compatibilitytools.d"),
                "ge-10-34",
                "GE-Proton10-34",
                "GE-Proton 10-34",
                "10-34",
                183,
            );
            let _keeper = write_custom_tool(
                &root.join("compatibilitytools.d"),
                "ge-11-7",
                "GE-Proton11-7",
                "GE-Proton 11-7",
                "11-7",
                183,
            );
            let pin = Some("GE-Proton10-34".to_owned());
            let env = SyntheticCatalogEnv::new(Some(root.to_path_buf()), pin.as_deref(), None);
            let visit = Id::new(("mid-uninstall", 42_u32));

            // Capture baseline opener and an old unavailable review draft.
            let base_req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut base_job = Job::new(visit, 1, None, false, base_req);
            let base_snap = run_job_to_settlement(&rt, &ctx, &mut base_job, 2).unwrap();
            let old_opener = catalog_focus_id(visit, pin.as_deref(), base_snap.saved.witness.as_ref());
            let mut old_review = base_snap.saved.clone();
            old_review.issue = Some(Issue::Runtime);

            // Inject uninstall between candidate discovery and inspection/seal.
            env.reset_discover_calls();
            let rm_target = removed_dir.clone();
            *env.on_after_discover.lock().unwrap() = Some(Box::new(move |_| {
                std::fs::remove_dir_all(&rm_target).unwrap();
            }));
            let req = Request::new(42, pin.clone(), None, install_seed.clone(), Some(old_review.clone()))
                .with_env(env.clone());
            let mut job = Job::new(visit, 3, Some(old_opener), false, req);
            assert!(run_job_to_settlement(&rt, &ctx, &mut job, 4).is_none());
            assert_eq!(env.discover_count(), 1);
            assert_eq!(job.failure(), Some((Issue::Storage, 4)));
            assert_eq!(env.live_pin(42), pin); // Pin preserved; zero writes.
            // Failed read renders only Refresh; return focus falls back to Refresh.
            let refresh_id = visit.with("refresh");
            assert_eq!(
                register_and_restore_focus(&ctx, &mut textures, visit, old_opener, &[], refresh_id),
                Some(refresh_id)
            );

            // Bounded Retry on the now-stable post-uninstall disk produces one
            // consistent snapshot: saved is Missing with Reset banner, list omits
            // GE-Proton10-34, old review is retired, and focus returns to Refresh.
            env.reset_discover_calls();
            let retry_req = Request::new(42, pin.clone(), None, install_seed.clone(), Some(old_review))
                .with_env(env.clone());
            let mut retry_job = Job::new(visit, 5, Some(old_opener), false, retry_req);
            let retry_snap = run_job_to_settlement(&rt, &ctx, &mut retry_job, 6).unwrap();
            assert_eq!(env.discover_count(), 1);
            let retry_snap = retry_job
                .admit_snapshot(retry_snap, 6, &pin, &None, &pin, &None, &install_seed)
                .unwrap();
            assert_eq!(retry_snap.saved.issue, Some(Issue::Missing));
            assert!(retry_snap.saved.tool.is_none());
            assert!(retry_snap.catalog.iter().all(|r| r.check.choice.as_deref() != Some("GE-Proton10-34")));
            let native = retry_snap.native;
            let def = retry_snap.default.clone();
            let builds = retry_snap.builds.clone();
            let picker = Picker::from_snapshot(visit, 6, &retry_job, retry_snap, &state, &[], &[]);
            assert!(picker.draft.is_none());
            assert!(picker.changed);
            let view = PickerListView::build(&picker, native, def.as_deref(), &builds, visit, &state, &[], &[]);
            assert!(view.warning.as_ref().is_some_and(|w| w.contains("GE-Proton10-34")));
            assert!(view.reset_id.is_some());
            assert!(view.summary.contains(issue_text(Issue::Missing)));
            assert!(view.rows.iter().all(|r| !r.selected));
            assert!(view.rows.iter().all(|r| r.choice.as_deref() != Some("GE-Proton10-34")));
            let row_ids: Vec<_> = view.rows.iter().map(|r| r.item).collect();
            assert_eq!(
                register_and_restore_focus(&ctx, &mut textures, visit, old_opener, &row_ids, view.refresh_id),
                Some(view.refresh_id)
            );
            assert_eq!(env.live_pin(42), pin);
        }

        // Case B: Mid-read external rename (in-place compatibilitytool.vdf rename
        // AND folder rename) fails closed, then Retry exposes only the renamed real row.
        {
            let fixture = tempfile::tempdir().unwrap();
            let root = fixture.path();
            init_synthetic_steam_root(root);
            let tool_dir = write_custom_tool(
                &root.join("compatibilitytools.d"),
                "tool-slot",
                "Tool-Old",
                "Tool Old",
                "1.0",
                183,
            );
            let pin = Some("Tool-Old".to_owned());
            let env = SyntheticCatalogEnv::new(Some(root.to_path_buf()), pin.as_deref(), None);
            let visit = Id::new(("mid-rename", 42_u32));

            let base_req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut base_job = Job::new(visit, 1, None, false, base_req);
            let base_snap = run_job_to_settlement(&rt, &ctx, &mut base_job, 2).unwrap();
            let old_opener = catalog_focus_id(visit, pin.as_deref(), base_snap.saved.witness.as_ref());

            // In-place same-length VDF rename between discovery and inspection/seal.
            env.reset_discover_calls();
            let vdf_path = tool_dir.join("compatibilitytool.vdf");
            *env.on_after_discover.lock().unwrap() = Some(Box::new(move |_| {
                let raw = std::fs::read_to_string(&vdf_path).unwrap();
                let renamed = raw.replace("Tool-Old", "Tool-New").replace("Tool Old", "Tool New");
                std::fs::write(&vdf_path, renamed).unwrap();
            }));
            let req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut job = Job::new(visit, 3, Some(old_opener), false, req);
            assert!(run_job_to_settlement(&rt, &ctx, &mut job, 4).is_none());
            assert_eq!(env.discover_count(), 1);
            assert_eq!(job.failure(), Some((Issue::Storage, 4)));
            assert_eq!(env.live_pin(42), pin);

            // Folder rename mid-read also fails closed.
            env.reset_discover_calls();
            let from_dir = tool_dir.clone();
            let to_dir = root.join("compatibilitytools.d").join("tool-renamed");
            *env.on_after_discover.lock().unwrap() = Some(Box::new(move |_| {
                std::fs::rename(&from_dir, &to_dir).unwrap();
            }));
            let req2 = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut job2 = Job::new(visit, 5, Some(old_opener), false, req2);
            assert!(run_job_to_settlement(&rt, &ctx, &mut job2, 6).is_none());
            assert_eq!(env.discover_count(), 1);
            assert_eq!(job2.failure(), Some((Issue::Storage, 6)));

            // Retry reflects single consistent post-rename revision.
            env.reset_discover_calls();
            let retry_req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut retry_job = Job::new(visit, 7, Some(old_opener), false, retry_req);
            let retry_snap = run_job_to_settlement(&rt, &ctx, &mut retry_job, 8).unwrap();
            assert_eq!(env.discover_count(), 1);
            let retry_snap = retry_job
                .admit_snapshot(retry_snap, 8, &pin, &None, &pin, &None, &install_seed)
                .unwrap();
            let native = retry_snap.native;
            let def = retry_snap.default.clone();
            let builds = retry_snap.builds.clone();
            let picker = Picker::from_snapshot(visit, 8, &retry_job, retry_snap, &state, &[], &[]);
            let view = PickerListView::build(&picker, native, def.as_deref(), &builds, visit, &state, &[], &[]);
            assert_eq!(picker.saved.issue, Some(Issue::Missing));
            assert!(view.warning.as_ref().is_some_and(|w| w.contains("Tool-Old")));
            assert!(view.summary.contains(issue_text(Issue::Missing)));
            assert!(view.rows.iter().all(|r| !r.selected));
            assert!(view.rows.iter().any(|r| r.choice.as_deref() == Some("Tool-New")));
            assert!(view.rows.iter().all(|r| r.choice.as_deref() != Some("Tool-Old")));
            let row_ids: Vec<_> = view.rows.iter().map(|r| r.item).collect();
            assert_eq!(
                register_and_restore_focus(&ctx, &mut textures, visit, old_opener, &row_ids, view.refresh_id),
                Some(view.refresh_id)
            );
            assert_eq!(env.live_pin(42), pin);
        }

        // Case C: Same-key replacement mid-read AND post-read-pre-publish, then Retry.
        {
            let fixture = tempfile::tempdir().unwrap();
            let root = fixture.path();
            init_synthetic_steam_root(root);
            let same_dir = write_custom_tool(
                &root.join("compatibilitytools.d"),
                "proton-same",
                "proton_same",
                "Proton Same",
                "11.0-1",
                183,
            );
            let pin = Some("proton_same".to_owned());
            let env = SyntheticCatalogEnv::new(Some(root.to_path_buf()), pin.as_deref(), None);
            let visit = Id::new(("mid-same-key", 42_u32));

            let base_req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(env.clone());
            let mut base_job = Job::new(visit, 1, None, false, base_req);
            let base_snap = run_job_to_settlement(&rt, &ctx, &mut base_job, 2).unwrap();
            let old_witness = base_snap.saved.witness.clone().unwrap();
            let old_opener = catalog_focus_id(visit, pin.as_deref(), Some(&old_witness));
            let mut old_review = base_snap.saved.clone();
            old_review.issue = Some(Issue::Runtime);

            // Replace Wine payload with x86-64 ELF + bump version mid-read (after inspect).
            env.reset_discover_calls();
            let replace_dir = same_dir.clone();
            *env.on_after_inspect.lock().unwrap() = Some(Box::new(move |_| {
                std::fs::write(replace_dir.join("version"), b"11.0-200").unwrap();
                std::fs::write(replace_dir.join("files").join("bin-arm64").join("wine"), elf64_payload(62)).unwrap();
            }));
            let req = Request::new(42, pin.clone(), None, install_seed.clone(), Some(old_review.clone()))
                .with_env(env.clone());
            let mut job = Job::new(visit, 3, Some(old_opener), false, req);
            assert!(run_job_to_settlement(&rt, &ctx, &mut job, 4).is_none());
            assert_eq!(env.discover_count(), 1);
            assert_eq!(job.failure(), Some((Issue::Storage, 4)));
            assert_eq!(env.live_pin(42), pin);

            // Clean read followed by replacement BEFORE publish must be rejected by admit_snapshot.
            env.reset_discover_calls();
            let req2 = Request::new(42, pin.clone(), None, install_seed.clone(), Some(old_review.clone()))
                .with_env(env.clone());
            let mut job2 = Job::new(visit, 5, Some(old_opener), false, req2);
            let pre_pub_snap = run_job_to_settlement(&rt, &ctx, &mut job2, 6).unwrap();
            assert_eq!(env.discover_count(), 1);
            std::fs::write(same_dir.join("version"), b"11.0-3").unwrap();
            assert!(
                job2.admit_snapshot(pre_pub_snap, 6, &pin, &None, &pin, &None, &install_seed)
                    .is_none()
            );
            assert_eq!(job2.failure(), Some((Issue::Storage, 6)));

            // Retry publishes one consistent post-replacement snapshot: saved and
            // catalog row share the new witness & Issue::Architecture, old review
            // is retired, and focus returns to Refresh (never the replacement row).
            env.reset_discover_calls();
            let retry_req = Request::new(42, pin.clone(), None, install_seed.clone(), Some(old_review))
                .with_env(env.clone());
            let mut retry_job = Job::new(visit, 7, Some(old_opener), false, retry_req);
            let retry_snap = run_job_to_settlement(&rt, &ctx, &mut retry_job, 8).unwrap();
            assert_eq!(env.discover_count(), 1);
            let retry_snap = retry_job
                .admit_snapshot(retry_snap, 8, &pin, &None, &pin, &None, &install_seed)
                .unwrap();
            assert_eq!(retry_snap.saved.issue, Some(Issue::Architecture));
            assert_ne!(retry_snap.saved.witness.as_ref(), Some(&old_witness));
            let cat_row = retry_snap
                .catalog
                .iter()
                .find(|r| r.check.choice.as_deref() == Some("proton_same"))
                .unwrap();
            assert_eq!(cat_row.check.witness, retry_snap.saved.witness);
            assert_eq!(cat_row.check.issue, Some(Issue::Architecture));
            let native = retry_snap.native;
            let def = retry_snap.default.clone();
            let builds = retry_snap.builds.clone();
            let picker = Picker::from_snapshot(visit, 8, &retry_job, retry_snap, &state, &[], &[]);
            assert!(picker.draft.is_none());
            assert!(picker.changed);
            let view = PickerListView::build(&picker, native, def.as_deref(), &builds, visit, &state, &[], &[]);
            assert!(view.warning.as_ref().is_some_and(|w| w.contains("proton_same")));
            assert!(view.summary.contains(issue_text(Issue::Architecture)));
            let new_row = view
                .rows
                .iter()
                .find(|r| r.choice.as_deref() == Some("proton_same"))
                .unwrap();
            assert!(new_row.selected && new_row.unavailable);
            assert!(new_row.status.contains(issue_text(Issue::Architecture)));
            assert_ne!(new_row.item, old_opener);
            let row_ids: Vec<_> = view.rows.iter().map(|r| r.item).collect();
            assert_eq!(
                register_and_restore_focus(&ctx, &mut textures, visit, old_opener, &row_ids, view.refresh_id),
                Some(view.refresh_id)
            );
            assert_eq!(env.live_pin(42), pin);
        }

        // Case D: Missing Steam root or mid-read root swap preserves pin and fails closed.
        {
            let root1 = tempfile::tempdir().unwrap();
            let root2 = tempfile::tempdir().unwrap();
            init_synthetic_steam_root(root1.path());
            init_synthetic_steam_root(root2.path());
            write_custom_tool(
                &root1.path().join("compatibilitytools.d"),
                "ge-a",
                "GE-Proton10-34",
                "GE-Proton 10-34",
                "10-34",
                183,
            );
            let pin = Some("GE-Proton10-34".to_owned());
            let visit = Id::new(("root-invalid", 42_u32));

            let missing_env = SyntheticCatalogEnv::new(None, pin.as_deref(), None);
            let req = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(missing_env.clone());
            let mut job = Job::new(visit, 1, None, false, req);
            assert!(run_job_to_settlement(&rt, &ctx, &mut job, 2).is_none());
            assert_eq!(job.failure(), Some((Issue::Storage, 2)));
            assert_eq!(missing_env.live_pin(42), pin);

            let swap_env = SyntheticCatalogEnv::new(Some(root1.path().to_path_buf()), pin.as_deref(), None);
            let swap_clone = swap_env.clone();
            let next_root = root2.path().to_path_buf();
            *swap_env.on_after_discover.lock().unwrap() = Some(Box::new(move |_| {
                *swap_clone.root.lock().unwrap() = Some(next_root);
            }));
            let req2 = Request::new(42, pin.clone(), None, install_seed.clone(), None).with_env(swap_env.clone());
            let mut job2 = Job::new(visit, 3, None, false, req2);
            assert!(run_job_to_settlement(&rt, &ctx, &mut job2, 4).is_none());
            assert_eq!(job2.failure(), Some((Issue::Storage, 4)));
            assert_eq!(swap_env.live_pin(42), pin);
        }
    }

    #[test]
    fn m43m_runtime_rescan_preserves_manual_pin_across_offline_architecture_change() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        init_synthetic_steam_root(root);
        let tool_root = root.join("compatibilitytools.d");
        let manual_dir =
            write_custom_tool(&tool_root, "manual", "Manual-Proton", "Proton 11", "11.0", 183);
        write_custom_tool(&tool_root, "inherited", "Global-Proton", "Proton 11", "11.0", 183);

        let pin = Some("Manual-Proton".to_owned());
        let global = Some("Global-Proton".to_owned());
        let install = Ok(seed(1, "game.exe"));
        let env = SyntheticCatalogEnv::new(
            Some(root.to_path_buf()), pin.as_deref(), global.as_deref()
        );
        let request = |review| {
            Request::new(42, pin.clone(), global.clone(), install.clone(), review)
                .with_env(env.clone())
        };
        let row = |snapshot: &Snapshot, choice: &str| {
            snapshot.catalog.iter()
                .find(|row| row.check.choice.as_deref() == Some(choice))
                .unwrap().clone()
        };
        let mut initial = Job::new(Id::new("m43m-catalog-original"), 1, None, false, request(None));
        let old_snapshot = initial.request.read().expect("original catalog");
        let old = old_snapshot.saved.clone();
        assert_eq!(old.choice, pin);
        assert!(old.can_apply());
        assert_eq!(old, row(&old_snapshot, "Manual-Proton").check);
        assert_ne!(
            row(&old_snapshot, "Manual-Proton").label,
            row(&old_snapshot, "Global-Proton").label
        );
        assert_eq!(
            old_snapshot.automatic_check.tool.as_ref().unwrap().name,
            "Global-Proton"
        );

        // No scan from an unavailable root can inherit a cached capability,
        // select the twin by label, or change either saved preference.
        *env.root.lock().unwrap() = None;
        assert!(matches!(request(Some(old.clone())).read(), Err(Issue::Storage)));
        assert!(
            initial.admit_snapshot(old_snapshot, 2, &pin, &global, &pin, &global, &install)
                .is_none()
        );
        assert_eq!(initial.failure(), Some((Issue::Storage, 2)));
        assert_eq!(env.live_pin(42), pin);
        assert_eq!(env.live_global(), global);

        // Same registration and display, but the manual payload switched ISA.
        // A new read establishes only the current evidence; the valid global
        // candidate must not silently replace the explicit manual pin.
        let payload = manual_dir.join("files").join("bin-arm64").join("wine");
        std::fs::write(&payload, elf64_payload(62)).unwrap();
        *env.root.lock().unwrap() = Some(root.to_path_buf());
        let mut retry = Job::new(
            Id::new("m43m-catalog-reconnect"), 3, None, false, request(Some(old.clone())),
        );
        let fresh = retry.request.read().expect("fresh catalog after reconnect");
        let fresh = retry.admit_snapshot(fresh, 4, &pin, &global, &pin, &global, &install)
            .expect("admit only the fresh catalog");
        assert_eq!(fresh.saved.choice, pin);
        assert_eq!(fresh.saved.issue, Some(Issue::Architecture));
        assert_eq!(fresh.saved, row(&fresh, "Manual-Proton").check);
        assert!(!fresh.saved.can_apply());
        assert!(row(&fresh, "Global-Proton").check.can_apply());
        assert_eq!(fresh.automatic_check.tool.as_ref().unwrap().name, "Global-Proton");
        assert!(unchanged_review(Some(&old), fresh.review.clone()).is_none());
        assert_eq!(
            apply_review(&old, &fresh.saved, &pin, &pin, || panic!("stale review wrote")),
            ApplyReview::Changed
        );

        // Restoring ARM64 permits a fresh explicit review, never re-opening
        // the just-invalidated confirmation or replacing the pin on read.
        std::fs::write(&payload, elf64_payload(183)).unwrap();
        let repaired = request(Some(fresh.saved.clone())).read().expect("restored catalog");
        assert_eq!(repaired.saved, row(&repaired, "Manual-Proton").check);
        assert!(repaired.saved.can_apply());
        assert!(unchanged_review(Some(&fresh.saved), repaired.review.clone()).is_none());
        assert_eq!(env.live_pin(42), pin);
        assert_eq!(env.live_global(), global);
    }

    #[test]
    fn w53_runtime_catalog_isolated_late_disposal_retires_worker_and_releases_permit() {
        let _guard = TEST_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        init_synthetic_steam_root(root);
        write_custom_tool(
            &root.join("compatibilitytools.d"),
            "ge-v1",
            "GE-Proton-V1",
            "GE-Proton V1",
            "1.0",
            183,
        );

        let key = Id::new("isolated-late-disposal");
        let catalog_key = key.with("catalog");
        let origin_key = key.with("origin");
        let visit1 = key.with(("app", 42_u32, 1_u64));
        let visit2 = key.with(("app", 43_u32, 2_u64));
        let opener1 = visit1.with("opener");
        let pin1 = Some("GE-Proton-V1".to_owned());
        let install_seed = Ok(seed(1, "game.exe"));

        let env1 = SyntheticCatalogEnv::new(Some(root.to_path_buf()), pin1.as_deref(), None);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        *env1.on_after_discover.lock().unwrap() = Some(Box::new(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        }));
        *env1.on_after_registry.lock().unwrap() = Some(Box::new(move |_| {
            let _ = done_tx.send(());
        }));

        let req1 = Request::new(42, pin1.clone(), None, install_seed.clone(), None).with_env(env1.clone());
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 44.0));
        let origin = ReviewOrigin::capture(visit1, opener1, rect, rect).unwrap();
        let mut poll_pending = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            observe_page(ui.ctx(), catalog_key, key, origin_key);
            let mut job1 = Job::new(visit1, frame, Some(opener1), false, req1.clone());
            poll_pending = job1.poll(&rt, ui.ctx(), frame, true).is_none();
            ui.ctx().data_mut(|d| {
                d.insert_temp(catalog_key, job1);
                d.insert_temp(origin_key, origin);
            });
        });
        textures.finish(&mut out);
        assert!(poll_pending);

        // Worker 1 is now running in flight; leave the picker unpainted (Back).
        started_rx.recv_timeout(Duration::from_secs(5)).expect("worker 1 started");
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut out);
        assert!(ctx.data(|d| d.get_temp::<Job>(catalog_key)).is_none());
        assert!(ctx.data(|d| d.get_temp::<ReviewOrigin>(origin_key)).is_none());

        // Let the retired worker finish; its Weak receipt is dead and its Permit drops.
        let _ = release_tx.send(());
        done_rx.recv_timeout(Duration::from_secs(5)).expect("worker 1 finished");
        let permit_deadline = Instant::now() + Duration::from_secs(5);
        while SCAN_ACTIVE.load(Ordering::Acquire) {
            assert!(Instant::now() < permit_deadline, "retired worker did not release scan permit");
            std::thread::sleep(Duration::from_millis(2));
        }

        // Visit 2 starts cleanly on a fresh Job and sees only Visit 2's snapshot.
        let env2 = SyntheticCatalogEnv::new(Some(root.to_path_buf()), None, None);
        let req2 = Request::new(43, None, None, install_seed.clone(), None).with_env(env2.clone());
        let mut job2 = Job::new(visit2, 3, None, false, req2);
        let snap2 = run_job_to_settlement(&rt, &ctx, &mut job2, 4).expect("visit 2 completed");
        assert_eq!(env2.discover_count(), 1);
        let snap2 = job2
            .admit_snapshot(snap2, 4, &None, &None, &None, &None, &install_seed)
            .expect("visit 2 admitted");
        assert_eq!(snap2.saved.choice, None);
        assert_eq!(snap2.saved.issue, None);
        assert!(ctx.data(|d| d.get_temp::<Picker>(key)).is_none());
    }
}
