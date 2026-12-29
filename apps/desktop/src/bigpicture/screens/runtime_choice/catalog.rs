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

#[derive(Clone)]
pub(super) struct Request {
    pub(super) id: AppId,
    pub(super) current: Option<String>,
    pub(super) global: Option<String>,
    pub(super) seed: Result<SourceSeed, Issue>,
    // Only a read-only unavailable review Refresh supplies this old draft.
    pub(super) review: Option<Check>,
}
impl Request {
    pub(super) fn matches(&self, current: &Option<String>, global: &Option<String>,
        seed: &Result<SourceSeed, Issue>) -> bool {
        &self.current == current && &self.global == global && match (&self.seed, seed) {
            (Ok(old), Ok(fresh)) => old.same(fresh),
            (Err(old), Err(fresh)) => old == fresh,
            _ => false,
        }
    }

    fn read(&self) -> Result<Snapshot, Issue> {
        if client::app_proton(self.id) != self.current
            || client::proton_override() != self.global {
            return Err(Issue::Storage);
        }
        let checked = match &self.seed {
            Ok(seed) if seed.mount_current() => seed.read(),
            Ok(_) => return Err(Issue::Storage),
            Err(issue) => Err(*issue),
        };
        let native = checked.as_ref().ok().and_then(|s| s.native);
        let saved = Check::read_with_global(self.id, checked.clone(), self.current.clone(),
            || self.global.clone());
        let default_check = native.is_some_and(|(_,win)|win).then(||
            Check::read_with_global(self.id,checked.clone(),Some(client::DEFAULT_PROTON.into()),
                || self.global.clone()))
            .filter(|check|check.issue.is_none()&&check.tool.is_some());
        let default = default_check.as_ref().and_then(|check|check.tool.as_ref().map(|tool|
            catalog_label(tool,check.witness.as_ref().is_some_and(|w|w.arm64))));
        let catalog = if let Ok(current_source)=&checked
            && !matches!(native,Some((_,false))) && let Some(root)=local::find_steam_root() {
            let registry = client::runtime_config::discovered_tools();
            catalog_rows(&root,current_source,compat::compat_tools(&root),&registry)
        } else { Vec::new() };
        let builds = catalog.iter().filter_map(|r|
            r.check.choice.clone().map(|name|(name,r.label.clone()))).collect();
        let review = self.review.as_ref().map(|old|
            Check::read_with_global(self.id, checked.clone(), old.choice.clone(),
                || self.global.clone()));
        if self.seed.as_ref().is_ok_and(|seed| !seed.mount_current())
            || client::app_proton(self.id) != self.current
            || client::proton_override() != self.global {
            return Err(Issue::Storage);
        }
        Ok(Snapshot { saved, catalog, default_check, native, default, builds, review })
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) saved: Check,
    pub(super) catalog: Vec<CatalogChoice>,
    pub(super) default_check: Option<Check>,
    pub(super) native: Option<(bool,bool)>,
    pub(super) default: Option<String>,
    pub(super) builds: Vec<(String,String)>,
    pub(super) review: Option<Check>,
}

pub(super) fn unchanged_review(old: Option<&Check>, fresh: Option<Check>) -> Option<Check> {
    // An available draft/changed registration is never introduced by Refresh.
    fresh.filter(|new| old.is_some_and(|old| !old.can_apply() && old == new))
}
type Receipt = Arc<OnceLock<Result<Snapshot, Issue>>>;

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

    fn deadline(&self, now: Instant) -> Option<Issue> {
        if now.saturating_duration_since(self.started) < READ_TIMEOUT { return None; }
        match &self.phase {
            Phase::Waiting => Some(Issue::Busy),
            Phase::Running(_) => Some(Issue::Access),
            Phase::Failed(..) => None,
        }
    }

    fn receipt(&self) -> Option<Result<Snapshot,Issue>> {
        match &self.phase {
            Phase::Running(result) => result.get().cloned(),
            _ => None,
        }
    }

    pub(super) fn poll(&mut self, rt: &tokio::runtime::Runtime, ctx: &egui::Context,
        frame: u64, may_start: bool) -> Option<Snapshot> {
        if let Some(issue) = self.deadline(Instant::now()) {
            self.fail(issue,frame);
            return None;
        }
        if matches!(&self.phase,Phase::Waiting) && may_start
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
                if let Some(result) = weak.upgrade() {
                    let _ = result.set(read);
                    ctx.request_repaint();
                }
            }));
        }
        match self.receipt() {
            Some(Ok(snapshot)) => Some(snapshot),
            Some(Err(issue)) => {
                self.fail(issue,frame);
                None
            }
            None => None,
        }
    }
}

// A Properties Back or navigation may leave this view without another
// runtime-choice paint. Drop its receipt on the first unpainted frame of its
// viewport; no stale result can reopen the picker or keep a queued read alive.
pub(super) fn observe_page(ctx: &egui::Context, key: Id) {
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
        if absent { ctx.data_mut(|d| d.remove::<Job>(key)); }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request { id: 42, current: Some("synthetic".into()), global: None,
            seed: Err(Issue::Library), review: None }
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
        assert_eq!(job.deadline(job.started+READ_TIMEOUT),Some(Issue::Busy));

        let old = Arc::new(OnceLock::new());
        job.phase = Phase::Running(old.clone());
        assert_eq!(job.deadline(job.started+READ_TIMEOUT),Some(Issue::Access));
        let replacement = Job::new(visit,20,None,false,request());
        assert!(old.set(Ok(Snapshot { saved:synthetic_check(), catalog:Vec::new(),
            default_check:None,native:None,default:None,builds:Vec::new(),review:None })).is_ok());
        assert!(matches!(job.receipt(),Some(Ok(_))));
        assert!(replacement.receipt().is_none()); // late successful prior receipt is not new ownership
        job.fail(Issue::Storage,21);
        assert_eq!(job.failure(),Some((Issue::Storage,21)));
        assert!(job.receipt().is_none());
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
}
