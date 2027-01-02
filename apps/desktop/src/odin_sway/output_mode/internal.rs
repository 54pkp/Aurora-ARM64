//! Independent, supervisor-owned internal panel resolution review. It uses the
//! same authenticated session and atomic Wayland configuration witness, but
//! never invokes the external observation/EDID predicate or dock preference.
use super::*;

const PANEL: &str = "DSI-1";
const VIEW_LEASE: Duration = Duration::from_secs(2);
const FRESH: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Resolution { pub(crate) width: u32, pub(crate) height: u32 }
impl From<Mode> for Resolution {
    fn from(m: Mode) -> Self { Self { width: m.width, height: m.height } }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Choice { Auto, Override(Resolution) }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Readback {
    pub(crate) generation: u64,
    pub(crate) connector: String,
    pub(crate) current: Option<Mode>,
    pub(crate) rotation: String,
    // Purpose-bound local digest of the OS device and this physical connector.
    // Never expose raw machine-id, connector path or serial in a receipt.
    pub(crate) identity: Option<[u8;32]>,
    // Raw Wayland mode geometry, not rotated UI pixels. Every candidate
    // has a unique advertised mode at current.mhz.
    pub(crate) resolutions: Vec<Resolution>,
    pub(crate) preferred: Option<Resolution>,
    // No native has_mode_override bit exists; only this guardian's own
    // explicitly confirmed intent is evidence. Unknown is not "Off".
    pub(crate) choice: Option<Choice>,
    pub(crate) ticket: Option<u64>,
    pub(crate) phase: Phase,
    pub(crate) remaining_ms: u32,
    pub(crate) detail: String,
}
impl Readback {
    pub(crate) fn unavailable(detail: &str) -> Self {
        Self { generation: 0, connector: String::new(), current: None, rotation: String::new(),
            identity: None, resolutions: Vec::new(), preferred: None, choice: None,
            ticket: None, phase: Phase::Unavailable, remaining_ms: 0, detail: detail.into() }
    }
    pub(crate) fn armed(&self) -> bool {
        matches!(self.phase, Phase::Applying | Phase::Preview)
    }
    pub(crate) fn ready(&self) -> bool {
        self.generation != 0 && self.connector == PANEL && !self.armed()
            && self.identity.is_some()
            && crate::bigpicture::system::panel_refresh::known_panel_rotation(&self.rotation).is_some()
            && self.phase != Phase::Unavailable
            && self.current.is_some_and(|m| m.valid() && self.resolutions.contains(&m.into()))
    }
    pub(crate) fn target_for(&self, choice: Choice) -> Option<Mode> {
        if !self.ready() { return None; }
        let resolution = match choice {
            Choice::Auto => self.preferred?,
            Choice::Override(resolution) => resolution,
        };
        let target = Mode { width: resolution.width, height: resolution.height, mhz: self.current?.mhz };
        (target.valid() && self.resolutions.contains(&resolution)).then_some(target)
    }
    pub(crate) fn admits(&self, choice: Choice) -> bool {
        self.target_for(choice).is_some()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Request {
    Poll,
    Begin { generation: u64, ticket: u64, choice: Choice },
    Keep { generation: u64, ticket: u64 },
    Confirm { generation: u64, ticket: u64 },
    Cancel { generation: u64, ticket: u64 },
}
#[derive(Serialize, Deserialize)]
pub(super) struct Reply { pub(super) internal: Readback }

/// UI-side transport/readback state. It is not a serialized guardian
/// receipt, a display mode, or a permission to start a review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuardAccess {
    NoChannel,
    Disconnected,
    Busy,
    Waiting,
    ReadbackUnavailable,
    Observed,
}

impl GuardAccess {
    pub(crate) fn repaint_after(self) -> Option<Duration> {
        matches!(self, Self::Busy | Self::Waiting).then_some(Duration::from_millis(200))
    }
}

pub(crate) struct GuardView {
    pub(crate) access: GuardAccess,
    pub(crate) readback: Readback,
}
impl GuardView {
    fn unavailable(access: GuardAccess, detail: &str) -> Self {
        Self { access, readback: Readback::unavailable(detail) }
    }
}

pub(super) struct ClientState {
    pub(super) state: Readback,
    awaiting: Option<u64>,
    seen: Option<Instant>,
    waiting_since: Option<Instant>,
    // This inherited authenticated channel is never re-created in the same
    // client. Parent identity change or socket failure permanently retires it.
    disconnected: bool,
    poll_at: Instant,
    lease: Option<crate::bigpicture::system::panel_refresh::InternalResolutionLease>,
}
impl ClientState {
    pub(super) fn new() -> Self {
        Self { state: Readback::unavailable("Checking internal mode"), awaiting: None,
            seen: None, waiting_since: None, disconnected: false, poll_at: Instant::now(), lease: None }
    }
    pub(super) fn disconnect(&mut self) {
        self.state = Readback::unavailable("Internal mode guardian disconnected");
        self.awaiting = None;
        self.seen = None;
        self.waiting_since = None;
        self.disconnected = true;
        self.lease = None;
    }
    pub(super) fn accept(&mut self, state: Readback) {
        // An old uncorrelated idle Poll may not clear a pending Begin, and
        // a disconnected inherited channel cannot renew its authority.
        if self.disconnected || (self.awaiting.is_some() && state.ticket != self.awaiting) { return; }
        self.awaiting = None;
        self.seen = Some(Instant::now());
        self.waiting_since = None;
        self.state = state;
        if !self.state.armed() { self.lease = None; }
    }
    pub(super) fn busy(&self) -> bool {
        self.awaiting.is_some() || self.state.armed() || self.lease.is_some()
    }
    fn fresh_at(&self, now: Instant) -> bool { self.seen.is_some_and(|t| now.saturating_duration_since(t) < FRESH) }
    fn fresh(&self) -> bool { self.fresh_at(Instant::now()) }

    fn view_access(&mut self, now: Instant, competing_review: bool) -> GuardAccess {
        if self.disconnected { return GuardAccess::Disconnected; }
        if self.busy() || competing_review { return GuardAccess::Busy; }
        if self.fresh_at(now) {
            self.waiting_since = None;
            return if self.state.ready() { GuardAccess::Observed } else { GuardAccess::ReadbackUnavailable };
        }
        // Bounded awaiting readback; an open but silent channel must not
        // cause endless scheduled redraws. A later ordinary paint can poll
        // again and accept a genuine reply, never synthesizing one.
        let since = *self.waiting_since.get_or_insert(now);
        if now.saturating_duration_since(since) < FRESH { GuardAccess::Waiting }
        else { GuardAccess::ReadbackUnavailable }
    }
}

pub(crate) fn guard_view() -> GuardView {
    use std::sync::TryLockError;
    let mut lock = match super::client().try_lock() {
        Ok(lock) => lock,
        Err(TryLockError::WouldBlock) => return GuardView::unavailable(GuardAccess::Busy, "Output guardian busy"),
        Err(TryLockError::Poisoned(_)) => return GuardView::unavailable(GuardAccess::NoChannel, "Output guardian unavailable in this process"),
    };
    // super::client() initializes OnceLock<Option<Client>> once. No FD in
    // single-attempt/probe, invalid inherited FD or failed setup is terminal
    // for this process, not a pending readback.
    let Some(c) = lock.as_mut() else {
        return GuardView::unavailable(GuardAccess::NoChannel, "No managed internal mode guardian");
    };
    if c.internal.disconnected {
        return GuardView::unavailable(GuardAccess::Disconnected, "Internal mode guardian disconnected");
    }
    c.update();
    if c.internal.disconnected {
        return GuardView::unavailable(GuardAccess::Disconnected, "Internal mode guardian disconnected");
    }
    let now = Instant::now();
    if now >= c.internal.poll_at {
        let _ = c.submit(super::Request::Internal(Request::Poll));
        c.internal.poll_at = now + Duration::from_millis(200);
    }
    // Preserve the raw current guardian receipt used by begin/Confirm/Cancel
    // and the review owner. Only the idle projection consumes the access tag.
    let access = c.internal.view_access(now, c.state.armed() || c.awaiting.is_some());
    let readback = if c.internal.fresh_at(now) || c.internal.busy() { c.internal.state.clone() }
        else { Readback::unavailable("Waiting for fresh internal mode readback") };
    GuardView { access, readback }
}

pub(crate) fn snapshot() -> Readback { guard_view().readback }

pub(crate) fn begin(source: &Readback, choice: Choice) -> Result<u64, String> {
    let mut lock = super::client().try_lock().map_err(|_| "Output guardian busy")?;
    let c = lock.as_mut().ok_or("No managed internal mode guardian")?;
    c.update();
    if !c.internal.fresh() || c.internal.state != *source || !source.admits(choice)
        || c.internal.busy() || c.state.armed() || c.awaiting.is_some() {
        return Err("Internal mode review changed or unavailable".into());
    }
    let lease = crate::bigpicture::system::panel_refresh::try_internal_resolution_lease()
        .ok_or("Panel refresh writer busy")?;
    let ticket = c.sequence.checked_add(1).ok_or("Output ticket exhausted")?;
    c.submit(super::Request::Internal(Request::Begin { generation: source.generation, ticket, choice }))?;
    c.sequence = ticket;
    c.internal.lease = Some(lease);
    c.internal.awaiting = Some(ticket);
    c.internal.state.ticket = Some(ticket);
    c.internal.state.phase = Phase::Applying;
    c.internal.state.remaining_ms = WINDOW.as_millis() as u32;
    Ok(ticket)
}
fn send_owned(generation: u64, ticket: u64, request: Request, preview: bool) -> Result<(), String> {
    let mut lock = super::client().try_lock().map_err(|_| "Output guardian busy")?;
    let c = lock.as_mut().ok_or("No managed internal mode guardian")?;
    c.update();
    let s = &c.internal.state;
    if generation == 0 || ticket == 0 || s.generation != generation || s.ticket != Some(ticket)
        || !s.armed() || (preview && (s.phase != Phase::Preview || s.remaining_ms == 0)) {
        return Err("Internal review no longer current".into());
    }
    c.submit(super::Request::Internal(request))
}
pub(crate) fn keep(generation: u64, ticket: u64) -> Result<(), String> {
    send_owned(generation, ticket, Request::Keep { generation, ticket }, true)
}
pub(crate) fn confirm(generation: u64, ticket: u64) -> Result<(), String> {
    send_owned(generation, ticket, Request::Confirm { generation, ticket }, true)
}
pub(crate) fn cancel(generation: u64, ticket: u64) -> Result<(), String> {
    send_owned(generation, ticket, Request::Cancel { generation, ticket }, false)
}
// The existing one-worker refresh lane uses this only while a local lease
// exists; it can collect the terminal guardian reply even after Settings left.
pub(crate) fn refresh_conflict() -> bool {
    let Ok(mut lock) = super::client().try_lock() else { return true; };
    let Some(c) = lock.as_mut() else { return false; };
    c.update();
    if c.internal.busy() && Instant::now() >= c.internal.poll_at {
        let _ = c.submit(super::Request::Internal(Request::Poll));
        c.internal.poll_at = Instant::now() + Duration::from_millis(200);
    }
    c.internal.busy()
}

// This path does not use or weaken physical()/external(). A built-in panel
// may not export EDID; bind its unique connected DRM connector ID, canonical
// kernel device path, and the original Wayland head identity. Never log/store
// the connector identity. Require no other active head for an internal review.
fn panel_physical(name: &str) -> Option<Physical> {
    if name != PANEL { return None; }
    let mut found = None;
    for entry in fs::read_dir("/sys/class/drm").ok()?.flatten() {
        let file = entry.file_name();
        let Some((card, connector)) = file.to_str().and_then(|s| s.split_once('-')) else { continue; };
        if connector != PANEL || !card.strip_prefix("card").is_some_and(|n|
            !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())) { continue; }
        let path = entry.path();
        if fs::read_to_string(path.join("status")).ok()?.trim() != "connected" { continue; }
        let connector_id = fs::read_to_string(path.join("connector_id")).ok()?.trim().parse::<u32>().ok()?;
        let sysfs = path.canonicalize().ok()?;
        if connector_id == 0 || !sysfs.starts_with("/sys/devices") || found.is_some() { return None; }
        // The embedded connector ID and path, not synthetic EDID, are the
        // additional kernel witness for this separate built-in-only route.
        found = Some(Physical { sysfs, connector_id, edid: Vec::new() });
    }
    found
}

fn internal_head_scope<'a>(heads:impl IntoIterator<Item=(&'a str,Option<bool>)>)->bool {
    let mut dsi=0;
    let mut active=0;
    for (name,enabled) in heads {
        let Some(enabled)=enabled else{return false;};
        if name==PANEL {dsi+=1;}
        if enabled {
            if name!=PANEL{return false;}
            active+=1;
        }
    }
    dsi==1 && active==1
}
// The Wayland Done and IPC current_mode can agree while one side still
// carries a previous mode catalogue (including a same-size other frequency).
// Match exact timing tuples, independent of list order but not multiplicity.
// A rollback must also have a unique original timing in that catalogue.
fn same_panel_mode_roster(current: Mode, wire: impl IntoIterator<Item = Option<Mode>>, ipc: &Value) -> bool {
    let Some(mut wire) = wire.into_iter().collect::<Option<Vec<_>>>() else { return false; };
    let Some(ipc) = ipc.as_array() else { return false; };
    if wire.is_empty() || wire.len() > MAX_MODES || ipc.len() != wire.len() { return false; }
    let Some(mut ipc) = ipc.iter().map(Mode::json).collect::<Option<Vec<_>>>() else { return false; };
    let key = |m: &Mode| (m.width, m.height, m.mhz);
    wire.sort_unstable_by_key(key);
    ipc.sort_unstable_by_key(key);
    wire == ipc && wire.iter().filter(|&&m| m == current).count() == 1
}

fn internal_observation(seq: u32, heads: Vec<HeadState>, ipc: &Value,
    physical: impl FnOnce(&str) -> Option<Physical>) -> io::Result<Observation> {
    if !internal_head_scope(heads.iter().map(|h|(h.name.as_str(),h.enabled))) {
        return Err(err("No unique powered internal-only panel"));
    }
    let rows = ipc.as_array().ok_or_else(|| err("Missing internal output rows"))?;
    let relevant: Vec<_> = rows.iter().filter(|r| r["non_desktop"].as_bool() == Some(false)).collect();
    if relevant.len() != heads.len() { return Err(err("Output IPC/head count mismatch")); }
    let mut target = None;
    let mut guards = Vec::new();
    for h in &heads {
        let mut same = relevant.iter().filter(|r| r["name"].as_str() == Some(h.name.as_str()));
        let r = *same.next().ok_or_else(|| err("Unknown output head"))?;
        if same.next().is_some() { return Err(err("Duplicate output head")); }
        let active = h.enabled.ok_or_else(|| err("Output state unknown"))?;
        if !unchanged_power(r, active) { return Err(err("Output power/enablement mismatch")); }
        if active {
            if h.name != PANEL || target.replace(h.incarnation).is_some() {
                return Err(err("Internal panel is not the only active output"));
            }
            let scale = f64::from(h.scale256.ok_or_else(|| err("Unrepresentable output scale"))?) / 256.0;
            if !h.current().is_some_and(|current| Mode::json(&r["current_mode"]) == Some(current)
                    && same_panel_mode_roster(current, h.modes.iter().map(Advertised::value), &r["modes"]))
                || r["scale"].as_f64() != Some(scale)
                || h.transform.and_then(transform_name) != r["transform"].as_str()
                || h.position.map(|(x,y)| (i64::from(x), i64::from(y))) !=
                    r["rect"]["x"].as_i64().zip(r["rect"]["y"].as_i64())
                || h.vrr.map(|v| if v == Vrr::Enabled { "enabled" } else { "disabled" }) != r["adaptive_sync_status"].as_str()
                || r["hdr"].as_bool() != Some(false) || r["scale_filter"].as_str().is_none() {
                return Err(err("Cannot preserve exact internal output/colour state"));
            }
            for (wayland, field) in [(&h.make,"make"), (&h.model,"model"), (&h.serial,"serial")] {
                if let Some(w) = wayland {
                    if r[field].as_str() != Some(w.as_str()) { return Err(err("Internal panel identity mismatch")); }
                }
            }
        }
        guards.push(GuardFields { name: h.name.clone(), active,
            filter: r["scale_filter"].as_str().map(str::to_owned), hdr: r["hdr"].as_bool() });
    }
    let target = target.ok_or_else(|| err("No active internal panel"))?;
    // A second disabled DSI name is also ambiguous.
    if heads.iter().filter(|h| h.name == PANEL).count() != 1 { return Err(err("Ambiguous internal panel")); }
    let physical = physical(PANEL).ok_or_else(|| err("Internal connector identity unavailable"))?;
    Ok(Observation { seq, heads, target, physical, guards })
}

// One resolution may have many refresh modes. Only the exact existing
// refresh rate is eligible, and duplicate exact native mode objects are
// rejected rather than chosen by order. No refresh is synthesized.
fn candidates(current: Mode, modes: &[(Mode, bool)]) -> (Vec<Resolution>, Option<Resolution>) {
    let mut resolutions: Vec<_> = modes.iter().filter(|(m,_)| m.valid() && m.mhz == current.mhz
        && modes.iter().filter(|(x,_)| x == m).count() == 1)
        .map(|(m,_)| Resolution::from(*m)).collect();
    resolutions.sort();
    resolutions.dedup();
    let mut preferred: Vec<_> = modes.iter().filter(|(m,p)| *p && m.valid())
        .map(|(m,_)| Resolution::from(*m)).collect();
    preferred.sort();
    preferred.dedup();
    let preferred = (preferred.len() == 1 && resolutions.contains(&preferred[0])).then(|| preferred[0]);
    (resolutions, preferred)
}
fn local_identity(obs: &Observation) -> Option<[u8;32]> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    // Device-local, purpose-specific identity for the receipt only. Bounded
    // read and no raw OS/device identity persisted, logged, or transmitted.
    let mut machine=Vec::new();
    use std::os::unix::fs::OpenOptionsExt;
    let file=fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
        .open("/etc/machine-id").ok()?;
    if !file.metadata().ok()?.is_file() {return None;}
    file.take(65).read_to_end(&mut machine).ok()?;
    if machine.len()>64 { return None; }
    let token=std::str::from_utf8(&machine).ok()?.trim();
    if token.len()!=32 || !token.bytes().all(|b| b.is_ascii_hexdigit())
        || token.bytes().all(|b| b==b'0') { return None; }
    let mut hash=Sha256::new();
    hash.update(b"aurora-internal-mode-owner-v1\0");
    for part in [token.as_bytes(),obs.physical.sysfs.as_os_str().as_bytes(),
        obs.head().name.as_bytes(),obs.head().make.as_deref().unwrap_or("").as_bytes(),
        obs.head().model.as_deref().unwrap_or("").as_bytes(),
        obs.head().serial.as_deref().unwrap_or("").as_bytes()] {
        hash.update((part.len() as u64).to_le_bytes()); hash.update(part);
    }
    hash.update(obs.physical.connector_id.to_le_bytes());
    Some(hash.finalize().into())
}

fn observed_readback(obs: &Observation, generation: u64, choice: Option<Choice>) -> Readback {
    let h = obs.head();
    let Some(current) = h.current() else { return Readback::unavailable("Internal mode unavailable"); };
    let actual: Vec<_> = h.modes.iter().filter_map(|m| Some((m.value()?, m.preferred))).collect();
    let (resolutions, preferred) = candidates(current, &actual);
    let choice = choice.filter(|c| match c {
        Choice::Auto => preferred == Some(current.into()),
        Choice::Override(r) => *r == current.into(),
    });
    Readback { generation, connector: h.name.clone(), current: Some(current),
        rotation: h.transform.and_then(transform_name).unwrap_or_default().into(),
        identity: local_identity(obs), resolutions, preferred,
        choice, ticket: None, phase: Phase::Idle, remaining_ms: 0, detail: String::new() }
}

impl Native {
    fn observe_internal(&mut self) -> io::Result<Observation> {
        self.pump(0)?;
        let seq = self.wire.seq.ok_or_else(|| err("No atomic output snapshot"))?;
        if self.wire.dirty || self.wire.heads.is_empty() || self.wire.heads.iter().any(|h| !h.complete()) {
            return Err(err("Incomplete internal output snapshot"));
        }
        let heads = self.wire.heads.clone();
        let ipc = self.ipc_outputs()?;
        self.pump(0)?;
        if self.wire.dirty || self.wire.seq != Some(seq) || self.wire.heads != heads {
            return Err(err("Internal output changed during readback"));
        }
        internal_observation(seq, heads, &ipc, panel_physical)
    }
    fn stable_internal(&mut self) -> io::Result<Observation> {
        let end = Instant::now() + WIRE_WAIT;
        loop {
            if let Ok(obs) = self.observe_internal() { return Ok(obs); }
            if self.wire.invalid || Instant::now() >= end { return Err(err("Internal output not settled")); }
            self.pump(10)?;
        }
    }
    fn change_internal(&mut self, original: &Observation, requested: &WireMode,
        scale: i32, scope: RequestScope, until: Instant) -> io::Result<Observation> {
        self.applied_witness = None;
        self.wire.apply_order = None;
        let revision = original.head().revision.checked_add(1).ok_or_else(|| err("Head revision exhausted"))?;
        self.submit(original, requested, scale, false, until)?;
        let fresh = self.observe_internal()?;
        if fresh != *original { return Err(err("Internal panel changed after test")); }
        self.submit(&fresh, requested, scale, true, until)?;
        let deadline = (Instant::now() + WIRE_WAIT).min(until);
        while Instant::now() < deadline {
            self.pump(10)?;
            if self.wire.seq == Some(original.seq) || self.wire.dirty { continue; }
            if let Ok(actual) = self.observe_internal() {
                if self.wire.apply_order.as_ref().is_some_and(|order| order.exact(actual.seq))
                    && actual.head().revision == revision && original.matches_config(&actual, requested, scale) {
                    self.applied_witness = Some(OwnedApply { scope, head: actual.target, revision, serial: actual.seq });
                    return Ok(actual);
                }
                return Err(err("Internal apply lacked exact owned transition"));
            }
        }
        Err(err("Internal output readback not received"))
    }
}

struct Review {
    scope: RequestScope,
    original: Observation,
    requested: WireMode,
    scale: i32,
    choice: Choice,
    identity: [u8;32],
    previous: Option<Choice>,
    until: Instant,
    view_until: Instant,
    changed: bool,
    may_have_applied: bool,
    owned: Option<OwnedApply>,
}
fn review_ticket(scope:RequestScope,generation:u64,ticket:u64)->bool {
    generation!=0 && ticket!=0 && scope.generation==generation && scope.ticket==ticket
}
fn review_expired(until:Instant,view_until:Instant,now:Instant)->bool {
    now>=until || now>=view_until
}
impl Review {
    fn matches(&self, generation: u64, ticket: u64) -> bool {review_ticket(self.scope,generation,ticket)}
    fn expired(&self, now: Instant) -> bool {review_expired(self.until,self.view_until,now)}
    fn current(&self, native: &mut Native, epoch: Epoch) -> bool {
        native.stable_internal().is_ok_and(|current| epoch.owns(self.scope)
            && local_identity(&current)==Some(self.identity)
            && if self.changed {
                native.owns_readback(self.owned, self.scope, &current)
                    && self.original.matches_config(&current, &self.requested, self.scale)
            } else { current == self.original })
    }
}

pub(super) struct InternalGuard {
    state: Readback,
    observation: Option<Observation>,
    epoch: Epoch,
    review: Option<Review>,
    last_ticket: u64,
}
impl InternalGuard {
    pub(super) fn new() -> Self {
        Self { state: Readback::unavailable("Checking internal output"), observation: None,
            epoch: Epoch::default(), review: None, last_ticket: 0 }
    }
    pub(super) fn active(&self) -> bool { self.review.is_some() }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.review.as_ref().map(|r| r.until.min(r.view_until))
    }
    fn publish(&self, fd: RawFd) { let _ = send(fd, &Reply { internal: self.state.clone() }); }
    fn withdraw(&mut self, detail: &str) {
        self.observation = None;
        self.epoch = Epoch::default();
        let ticket = self.state.ticket;
        self.state = Readback::unavailable(detail);
        self.state.ticket = ticket;
    }
    fn refresh(&mut self, native: &mut Native) {
        if self.active() { return; }
        let Ok(obs) = native.observe_internal() else {
            self.withdraw("Internal panel identity or exact state unavailable");
            return;
        };
        let actual_identity=local_identity(&obs);
        let same_head = self.observation.as_ref().is_some_and(|old| old.same_target(&obs))
            && self.state.identity==actual_identity;
        let same_review = self.observation.as_ref() == Some(&obs) && self.state.identity==actual_identity;
        // An independent refresh-only transition is not a different resolution.
        // Keep an explicitly owned choice only if the entire other config and
        // the same panel remain exact and the pixel dimensions are unchanged.
        let keep_choice = same_head && self.observation.as_ref().is_some_and(|old|
            old.head().current().zip(obs.head().current()).is_some_and(|(a,b)| Resolution::from(a) == b.into())
            && old.head().scale256 == obs.head().scale256
            && local_identity(&obs)==self.state.identity
            && obs.head().cur.as_ref().zip(obs.head().scale256).is_some_and(|(mode,s)| old.matches_config(&obs,mode,s)));
        let Some(changed) = self.epoch.refresh(same_head, same_review, generation) else {
            self.withdraw("Internal generation exhausted");
            return;
        };
        if changed {
            let ticket = self.state.ticket;
            self.state = observed_readback(&obs, self.epoch.generation, if keep_choice { self.state.choice } else { None });
            self.state.ticket = ticket;
        }
        self.observation = Some(obs);
    }
    fn reject(&mut self, fd: RawFd, ticket: u64, reason: &str) {
        self.state.ticket = Some(ticket);
        self.state.phase = Phase::Failed;
        self.state.remaining_ms = 0;
        self.state.detail = reason.into();
        self.publish(fd);
    }
    fn begin(&mut self, native: &mut Native, fd: RawFd, g: u64, ticket: u64, choice: Choice, external_busy: bool) {
        if self.active() || ticket == 0 || ticket <= self.last_ticket { return; }
        self.last_ticket = ticket;
        if external_busy { self.reject(fd, ticket, "External output review busy"); return; }
        self.refresh(native);
        let Some(target) = self.state.target_for(choice).filter(|_| g != 0 && g == self.state.generation) else {
            self.reject(fd, ticket, "Internal mode generation changed"); return;
        };
        let Some(original) = self.observation.clone() else { self.reject(fd, ticket, "Internal panel unavailable"); return; };
        let Some(scale) = original.head().scale256 else { self.reject(fd, ticket, "Current scale unavailable"); return; };
        let Some(identity)=self.state.identity.filter(|id|local_identity(&original)==Some(*id)) else {
            self.reject(fd,ticket,"Internal device identity changed");return;
        };
        let Some(requested) = original.head().select(Some(target)) else {
            self.reject(fd, ticket, "Exact native mode unavailable"); return;
        };
        let changed = original.head().cur.as_ref() != Some(&requested);
        let until = Instant::now() + WINDOW;
        let scope = RequestScope { lifetime: self.epoch.lifetime, generation: g, ticket, restore: false };
        self.review = Some(Review { scope, original: original.clone(), requested: requested.clone(),
            scale, choice, identity, previous: self.state.choice, until, view_until: until,
            changed, may_have_applied: false, owned: None });
        self.state.ticket = Some(ticket);
        self.state.phase = Phase::Applying;
        self.state.remaining_ms = remaining_ms(until, Instant::now());
        self.state.detail.clear();
        self.publish(fd);
        let actual = if changed {
            let Some(original_mode) = original.head().cur.as_ref() else { self.review = None; self.reject(fd, ticket, "Original mode unavailable"); return; };
            if native.submit(&original, original_mode, scale, false, until).is_err()
                || native.observe_internal().ok().as_ref() != Some(&original) {
                self.review = None; self.reject(fd, ticket, "Internal rollback preflight failed"); return;
            }
            self.review.as_mut().unwrap().may_have_applied = true;
            native.change_internal(&original, &requested, scale, scope, until)
        } else {
            // Choosing Auto/manual for the same sole advertised geometry is a
            // policy review only. No hardware transaction, still exact readback.
            native.observe_internal().and_then(|o| if o == original { Ok(o) } else { Err(err("Internal panel changed")) })
        };
        match actual {
            Ok(actual) if Instant::now() < until && local_identity(&actual)==Some(identity) => {
                let r = self.review.as_mut().unwrap();
                r.owned = changed.then_some(native.applied_witness).flatten();
                r.view_until = (Instant::now() + VIEW_LEASE).min(until);
                let previous = self.state.choice;
                self.state = observed_readback(&actual, g, previous);
                self.state.ticket = Some(ticket); self.state.phase = Phase::Preview;
                self.state.remaining_ms = remaining_ms(until, Instant::now());
                self.observation = Some(actual);
                self.publish(fd);
            }
            Ok(_) => {
                self.review.as_mut().unwrap().owned = changed.then_some(native.applied_witness).flatten();
                self.rollback(native, fd, "Internal preview timed out");
            }
            Err(_) => self.rollback(native, fd, "Internal apply failed or expired"),
        }
    }
    pub(super) fn rollback(&mut self, native: &mut Native, fd: RawFd, reason: &str) {
        let Some(r) = self.review.take() else { return; };
        let observed = if r.may_have_applied { native.barrier().and_then(|_| native.stable_internal()) }
            else { native.stable_internal() };
        let restored = observed.ok().and_then(|current| {
            if local_identity(&current)!=Some(r.identity) {return None;}
            if self.epoch.owns(r.scope) && current == r.original { return Some(current); }
            let orig = r.original.head().cur.as_ref()?.clone();
            if !r.changed || !r.owned.is_some_and(|w| w.permits_restore(self.epoch, native.applied_witness,
                native.wire.apply_order.as_ref(), r.scope, current.target, current.head().revision, current.seq))
                || !r.original.matches_config(&current, &r.requested, r.scale) || current.head().mode(&orig).is_none() {
                return None;
            }
            let restore = RequestScope { restore: true, ..r.scope };
            native.change_internal(&current, &orig, r.scale, restore, Instant::now() + Duration::from_secs(3))
                .ok().filter(|after| local_identity(after)==Some(r.identity) && r.original.matches_config(after, &orig, r.scale))
        });
        if let Some(actual) = restored {
            self.state = observed_readback(&actual, self.epoch.generation, r.previous);
            self.state.phase = Phase::Reverted;
            self.state.detail = reason.into();
            self.observation = Some(actual);
        } else {
            self.withdraw("Original internal panel could not be proven/restored; no substitute output written");
        }
        self.state.ticket = Some(r.scope.ticket);
        self.state.remaining_ms = 0;
        self.publish(fd);
    }
    pub(super) fn tick(&mut self, native: &mut Native, fd: RawFd, check: bool) {
        if self.review.as_ref().is_some_and(|r| r.expired(Instant::now())) {
            self.rollback(native, fd, "Internal review expired"); return;
        }
        if check && self.review.as_ref().is_some_and(|r| !r.current(native, self.epoch)) {
            self.rollback(native, fd, "Internal panel scope changed"); return;
        }
        if let Some(r) = &self.review { self.state.remaining_ms = remaining_ms(r.until, Instant::now()); }
    }
    pub(super) fn handle(&mut self, native: &mut Native, fd: RawFd, request: Request, external_busy: bool) {
        self.tick(native, fd, false);
        match request {
            Request::Poll => {
                if !external_busy && !self.active() { self.refresh(native); }
                self.publish(fd);
            }
            Request::Begin { generation, ticket, choice } => self.begin(native, fd, generation, ticket, choice, external_busy),
            Request::Keep { generation, ticket } if self.review.as_ref().is_some_and(|r| r.matches(generation,ticket)) => {
                let r = self.review.as_mut().unwrap();
                r.view_until = (Instant::now() + VIEW_LEASE).min(r.until);
            }
            Request::Cancel { generation, ticket } if self.review.as_ref().is_some_and(|r| r.matches(generation,ticket)) =>
                self.rollback(native, fd, "Internal mode cancelled"),
            Request::Confirm { generation: g, ticket } if self.state.phase == Phase::Preview
                && self.review.as_ref().is_some_and(|r| r.matches(g,ticket)) => {
                if !self.review.as_ref().unwrap().current(native, self.epoch)
                    || self.review.as_ref().unwrap().expired(Instant::now()) {
                    self.rollback(native, fd, "Internal mode changed before confirmation"); return;
                }
                let Some(next) = generation() else { self.rollback(native, fd, "Internal generation exhausted"); return; };
                let r = self.review.take().unwrap();
                self.epoch.generation = next;
                self.state.generation = next;
                self.state.choice = Some(r.choice);
                self.state.phase = Phase::Confirmed;
                self.state.remaining_ms = 0;
                self.state.detail.clear();
                self.publish(fd);
            }
            _ => self.publish(fd),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mode(w:u32,h:u32,mhz:u32)->Mode { Mode{width:w,height:h,mhz} }
    #[test]
    fn w52_internal_guard_access_distinguishes_terminal_transport_and_bounded_wait() {
        let start = Instant::now();
        let mut state = ClientState::new();
        assert_eq!(state.view_access(start, false), GuardAccess::Waiting);
        assert_eq!(GuardAccess::Waiting.repaint_after(), Some(Duration::from_millis(200)));
        assert_eq!(state.view_access(start + Duration::from_millis(199), false), GuardAccess::Waiting);
        assert_eq!(state.view_access(start + FRESH, false), GuardAccess::ReadbackUnavailable);
        assert_eq!(state.view_access(start + FRESH * 3, false), GuardAccess::ReadbackUnavailable);
        assert_eq!(GuardAccess::ReadbackUnavailable.repaint_after(), None);
        assert_eq!(GuardAccess::NoChannel.repaint_after(), None);
        assert_eq!(GuardAccess::Disconnected.repaint_after(), None);
        assert_eq!(GuardAccess::Busy.repaint_after(), Some(Duration::from_millis(200)));
        let m = mode(1080,1920,120000);
        let actual = Readback { generation:7, connector:PANEL.into(), current:Some(m), rotation:"90".into(),
            identity:Some([3;32]), resolutions:vec![m.into()], preferred:Some(m.into()), choice:None,
            ticket:None, phase:Phase::Idle, remaining_ms:0, detail:String::new() };
        state.accept(actual.clone()); // pure receipt fixture, no channel access
        let seen = state.seen.unwrap();
        assert_eq!(state.view_access(seen, false), GuardAccess::Observed);
        assert_eq!(state.state.choice, None);
        assert_eq!(state.view_access(seen, true), GuardAccess::Busy);
        let mut preview = actual.clone(); preview.ticket=Some(9); preview.phase=Phase::Preview;
        state.accept(preview);
        assert_eq!(state.view_access(state.seen.unwrap(), false), GuardAccess::Busy);
        assert!(state.state.armed());
        state.disconnect();
        assert_eq!(state.view_access(start + FRESH * 4, false), GuardAccess::Disconnected);
        assert!(!state.busy());
        state.accept(actual); // stale receipt cannot renew disconnected authority
        assert_eq!(state.view_access(start + FRESH * 5, false), GuardAccess::Disconnected);
        assert!(!state.state.ready());
    }

    #[test]
    fn w52_internal_mode_geometry_not_refresh_and_no_invented_auto() {
        let m60=mode(1080,1920,60000); let m120=mode(1080,1920,120000);
        let native=Resolution::from(m120);
        let list=[(m60,true),(m120,false)];
        assert_eq!(candidates(m120,&list),(vec![native],Some(native)));
        assert_eq!(candidates(m60,&list),(vec![native],Some(native)));
        assert_eq!(candidates(m120,&[(m120,false)]),(vec![native],None));
        assert_eq!(candidates(m120,&[(m120,true),(m120,false)]),(vec![],None));
        let other=mode(720,1280,60000);
        assert_eq!(candidates(m120,&[(m120,false),(other,true)]),(vec![native],None));
        assert!(!external(PANEL)); // old external guard still rejects it
    }
    #[test]
    fn w52_internal_mode_native_scope_generation_and_view_lease() {
        assert!(internal_head_scope([(PANEL,Some(true)),("HDMI-A-1",Some(false))]));
        assert!(!internal_head_scope([(PANEL,Some(true)),("HDMI-A-1",Some(true))]));
        assert!(!internal_head_scope([(PANEL,Some(true)),(PANEL,Some(false))]));
        assert!(!internal_head_scope([(PANEL,Some(false))]));
        assert!(!internal_head_scope([(PANEL,None)]));
        assert!(!internal_head_scope([("eDP-1",Some(true))]));
        let scope=RequestScope{lifetime:5,generation:7,ticket:11,restore:false};
        assert!(review_ticket(scope,7,11));
        assert!(!review_ticket(scope,0,11));
        assert!(!review_ticket(scope,7,12));
        assert!(!review_ticket(scope,8,11));
        assert!(Epoch{lifetime:5,generation:7}.owns(scope));
        assert!(!Epoch{lifetime:6,generation:7}.owns(scope)); // reconnected/ABA
        let now=Instant::now();let until=now+WINDOW;let view=now+VIEW_LEASE;
        assert!(!review_expired(until,view,now));
        assert!(review_expired(until,view,view)); // only the active view can renew
        assert!(review_expired(until,until+VIEW_LEASE,until)); // absolute bound
    }
    #[test]
    fn w52_internal_mode_explicit_choice_only_and_wrong_scope_denied() {
        let m=mode(1080,1920,120000); let r=Resolution::from(m);
        let mut s=Readback{ generation:7,connector:PANEL.into(),current:Some(m),rotation:"90".into(),identity:Some([3;32]),resolutions:vec![r],
            preferred:Some(r),choice:None,ticket:None,phase:Phase::Idle,remaining_ms:0,detail:String::new() };
        assert!(s.admits(Choice::Auto) && s.admits(Choice::Override(r)));
        assert_eq!(s.choice,None);
        assert!(!s.admits(Choice::Override(Resolution{width:1920,height:1080})));
        s.connector="HDMI-A-1".into(); assert!(!s.admits(Choice::Auto));
        s.connector=PANEL.into(); s.generation=0; assert!(!s.admits(Choice::Auto));
        s.generation=7; s.phase=Phase::Preview; assert!(!s.admits(Choice::Auto));
        s.phase=Phase::Idle; s.preferred=None; assert!(!s.admits(Choice::Auto)); assert!(s.admits(Choice::Override(r)));
        s.preferred=Some(Resolution {width:1920,height:1080});
        assert_eq!(s.target_for(Choice::Auto), None);
        assert_eq!(s.target_for(Choice::Override(r)), Some(m));
    }

    #[test]
    fn w53_m28w_internal_preserves_native_dsi_and_rejects_960_half_or_unadvertised_modes() {
        let native60 = mode(1080, 1920, 60_000);
        let native120 = mode(1080, 1920, 120_000);
        let alt60 = mode(720, 1280, 60_000);
        let alt120 = mode(720, 1280, 120_000);
        let native = Resolution::from(native120);
        let alt = Resolution::from(alt120);

        // Only exact current-refresh native modes are eligible; non-current refresh modes
        // and duplicate or dual-preferred entries are never synthesized or guessed.
        assert_eq!(candidates(native120, &[(native60, true), (native120, false), (alt60, false)]), (vec![native], Some(native)));
        assert_eq!(candidates(native120, &[(native120, true), (alt120, true)]), (vec![alt, native], None));
        assert_eq!(candidates(native120, &[(native120, true), (native120, false), (alt120, false)]), (vec![alt], None));

        let readback = Readback {
            generation: 19,
            connector: PANEL.into(),
            current: Some(native120),
            rotation: "90".into(),
            identity: Some([7; 32]),
            resolutions: vec![native],
            preferred: Some(native),
            choice: None,
            ticket: None,
            phase: Phase::Idle,
            remaining_ms: 0,
            detail: String::new(),
        };
        assert!(readback.ready());
        assert_eq!(readback.target_for(Choice::Auto), Some(native120));
        assert_eq!(readback.target_for(Choice::Override(native)), Some(native120));

        // Reject 960 half-screen, landscape-swapped, 4:3, 16:10 and non-divisible synthetic overrides.
        for synthetic in [
            Resolution { width: 960, height: 1080 },
            Resolution { width: 960, height: 540 },
            Resolution { width: 540, height: 960 },
            Resolution { width: 1920, height: 1080 },
            Resolution { width: 800, height: 600 },
            Resolution { width: 600, height: 800 },
            Resolution { width: 1280, height: 800 },
            Resolution { width: 800, height: 1280 },
            Resolution { width: 1366, height: 768 },
        ] {
            assert!(!readback.admits(Choice::Override(synthetic)));
            assert_eq!(readback.target_for(Choice::Override(synthetic)), None);
        }

        // Unknown rotation, missing identity, armed/unavailable phases, wrong connector or
        // unadvertised current mode must all fence readiness.
        for mut bad in [
            Readback { rotation: String::new(), ..readback.clone() },
            Readback { rotation: "45".into(), ..readback.clone() },
            Readback { identity: None, ..readback.clone() },
            Readback { phase: Phase::Unavailable, ..readback.clone() },
            Readback { phase: Phase::Applying, ..readback.clone() },
            Readback { phase: Phase::Preview, ..readback.clone() },
            Readback { connector: "eDP-1".into(), ..readback.clone() },
            Readback { current: Some(alt120), ..readback.clone() },
        ] {
            assert!(!bad.ready());
            assert_eq!(bad.target_for(Choice::Auto), None);
            bad.choice = Some(Choice::Auto);
            assert!(!bad.admits(Choice::Auto));
        }
    }

    #[test]
    fn m48k_external_hotplug_does_not_transfer_internal_resolution_or_restore() {
        let fast = mode(1080, 1920, 120_000);
        let slow = mode(1080, 1920, 60_000);
        let fallback = mode(720, 1280, 60_000);
        let other_refresh_only = mode(900, 1600, 120_000);
        let advertised = [(fast, true), (slow, false), (fallback, false), (other_refresh_only, false)];
        let mut count = 30;
        let mut next = || { count += 1; Some(count) };
        let mut epoch = Epoch::default();
        let mut client = ClientState::new();
        let view = |current: Mode, generation, choice| {
            let (resolutions, preferred) = candidates(current, &advertised);
            Readback {
                generation, connector: PANEL.into(), current: Some(current), rotation: "90".into(),
                identity: Some([7; 32]), resolutions, preferred, choice, ticket: None,
                phase: Phase::Idle, remaining_ms: 0, detail: String::new(),
            }
        };

        assert!(internal_head_scope([(PANEL, Some(true))]));
        assert_eq!(epoch.refresh(false, false, &mut next), Some(true));
        let automatic = Choice::Auto;
        let opening = view(fast, epoch.generation, Some(automatic));
        client.accept(opening.clone());
        assert_eq!(client.view_access(client.seen.unwrap(), false), GuardAccess::Observed);
        assert_eq!(opening.target_for(automatic), Some(fast));
        assert_eq!(opening.target_for(Choice::Override(fallback.into())), None);

        let review = RequestScope { lifetime: epoch.lifetime, generation: epoch.generation, ticket: 9, restore: false };
        let owned = OwnedApply { scope: review, head: 41, revision: 6, serial: 18 };
        let mut order = ApplyOrder::new(17);
        order.done(18);
        assert!(owned.permits_restore(epoch, Some(owned), Some(&order), review, 41, 6, 18));

        // With the same resolution, an active external head is still not an internal
        // panel. Missing or unknown observations also withdraw rather than fall back.
        for heads in [
            vec![(PANEL, Some(true)), ("HDMI-A-1", Some(true))],
            vec![(PANEL, Some(false)), ("HDMI-A-1", Some(true))],
            vec![(PANEL, Some(true)), ("HDMI-A-1", None)],
            vec![],
        ] {
            assert!(!internal_head_scope(heads));
        }
        epoch = Epoch::default(); // InternalGuard::withdraw retires both generations.
        client.accept(Readback::unavailable("Internal panel identity or exact state unavailable"));
        assert_eq!(client.view_access(client.seen.unwrap(), false), GuardAccess::ReadbackUnavailable);
        assert_eq!(client.state.target_for(automatic), None);
        assert!(!owned.permits_restore(epoch, Some(owned), Some(&order), review, 41, 6, 18));

        // On return, select from the actual current refresh, never the old 120 Hz
        // observation or the other device. No old policy is synthesized on recovery.
        assert!(internal_head_scope([(PANEL, Some(true)), ("HDMI-A-1", Some(false))]));
        assert_eq!(epoch.refresh(false, false, &mut next), Some(true));
        let recovered = view(slow, epoch.generation, None);
        client.accept(recovered.clone());
        assert_ne!(recovered.generation, opening.generation);
        assert_eq!(client.view_access(client.seen.unwrap(), false), GuardAccess::Observed);
        assert_eq!(recovered.choice, None);
        assert_eq!(recovered.target_for(automatic), Some(slow));
        assert_eq!(recovered.target_for(Choice::Override(fallback.into())), Some(fallback));
        assert_eq!(recovered.target_for(Choice::Override(other_refresh_only.into())), None);
        assert!(!owned.permits_restore(epoch, Some(owned), Some(&order), review, 41, 6, 18));

        // Even on the same head, an independent scale/config change retires reviews.
        let current = RequestScope { lifetime: epoch.lifetime, generation: epoch.generation, ticket: 10, restore: false };
        assert!(epoch.owns(current));
        assert_eq!(epoch.refresh(true, false, &mut next), Some(true));
        assert_eq!(epoch.lifetime, current.lifetime);
        assert!(!epoch.owns(current));
    }

    #[test]
    fn m51l_internal_roster_rejects_late_catalogue_after_refresh_and_missing_rollback() {
        use serde_json::json;
        let fast = mode(1080, 1920, 119_880);
        let slow = mode(1080, 1920, 59_940);
        let alt = mode(720, 1280, 59_940);
        let row = |m: Mode| json!({"width":m.width,"height":m.height,"refresh":m.mhz});
        let roster = [fast, slow, alt];
        let check = |current: Mode, ipc: Value| same_panel_mode_roster(current, roster.map(Some), &ipc);
        // Refresh changes only frequency; reorder is legitimate, exact tuple list is not guessed.
        assert!(check(slow, json!([row(alt),row(fast),row(slow)])));
        assert!(!check(slow, json!([row(fast),row(slow),row(mode(720,1280,60_000))])));
        assert!(!check(slow, json!([row(fast),row(slow)])));
        assert!(!check(slow, json!([row(fast),row(slow),row(slow)])));
        assert!(!check(slow, Value::Null));
        assert!(!check(slow, json!([row(fast),row(slow),row(mode(720,1280,0))])));
        assert!(!same_panel_mode_roster(slow, [Some(slow),Some(slow)], &json!([row(slow),row(slow)])));
        assert!(!same_panel_mode_roster(slow, [Some(fast),None], &json!([row(fast),row(slow)])));
        assert!(!same_panel_mode_roster(slow, [Some(fast)], &json!([row(fast)])));
        // Same geometry is insufficient: exact refresh, including fractional rate, survives.
        assert_eq!(candidates(slow, &[(fast,true),(slow,false),(alt,false)]),
            (vec![alt.into(),slow.into()],Some(slow.into())));
    }

    #[test]
    fn w53_m28w_internal_client_state_cancel_revert_and_uncorrelated_poll_fence() {
        let m = mode(1080, 1920, 120_000);
        let native = Resolution::from(m);
        let base = Readback {
            generation: 11,
            connector: PANEL.into(),
            current: Some(m),
            rotation: "90".into(),
            identity: Some([5; 32]),
            resolutions: vec![native],
            preferred: Some(native),
            choice: Some(Choice::Auto),
            ticket: Some(10),
            phase: Phase::Confirmed,
            remaining_ms: 0,
            detail: String::new(),
        };

        let mut state = ClientState::new();
        state.accept(base.clone());
        let seen = state.seen.unwrap();
        assert_eq!(state.view_access(seen, false), GuardAccess::Observed);
        assert!(!state.busy());

        // Simulate an in-flight Begin (ticket 11) and verify older Poll replies are dropped.
        state.awaiting = Some(11);
        state.state.ticket = Some(11);
        state.state.phase = Phase::Applying;
        state.state.remaining_ms = WINDOW.as_millis() as u32;
        assert!(state.busy());

        state.accept(Readback { ticket: None, phase: Phase::Idle, ..base.clone() });
        assert_eq!(state.awaiting, Some(11));
        assert_eq!(state.state.phase, Phase::Applying);
        state.accept(base.clone());
        assert_eq!(state.awaiting, Some(11));
        assert_eq!(state.state.phase, Phase::Applying);

        // Matching Applying -> Preview keeps Busy until explicit terminal Reverted/Failed/Unavailable.
        let applying = Readback { ticket: Some(11), phase: Phase::Applying, remaining_ms: 14_000, ..base.clone() };
        state.accept(applying);
        assert_eq!(state.awaiting, None);
        assert!(state.busy());
        assert_eq!(state.view_access(state.seen.unwrap(), false), GuardAccess::Busy);

        let preview = Readback { ticket: Some(11), phase: Phase::Preview, remaining_ms: 12_000, choice: None, ..base.clone() };
        state.accept(preview);
        assert!(state.busy());
        assert_eq!(state.view_access(state.seen.unwrap(), false), GuardAccess::Busy);

        // Cancel rollback restores prior confirmed choice and clears busy state.
        let reverted = Readback {
            ticket: Some(11),
            phase: Phase::Reverted,
            remaining_ms: 0,
            choice: Some(Choice::Auto),
            detail: "Internal mode cancelled".into(),
            ..base.clone()
        };
        state.accept(reverted);
        assert!(!state.busy());
        assert_eq!(state.state.choice, Some(Choice::Auto));
        assert!(state.state.ready());
        assert_eq!(state.view_access(state.seen.unwrap(), false), GuardAccess::Observed);

        // Unprovable rollback withdraws readback without fabricating a policy or polling endlessly.
        let mut unavailable = Readback::unavailable("Original internal panel could not be proven/restored");
        unavailable.ticket = Some(12);
        state.awaiting = Some(12);
        state.accept(unavailable);
        assert!(!state.busy());
        assert!(!state.state.ready());
        assert_eq!(state.state.choice, None);
        let access = state.view_access(state.seen.unwrap(), false);
        assert_eq!(access, GuardAccess::ReadbackUnavailable);
        assert_eq!(access.repaint_after(), None);
    }
}
