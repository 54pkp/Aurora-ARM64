//! Observe the official Linux client's reaper without treating prerequisites
//! (or the registry's provisional Running flag) as a successfully started game.
use super::{steam_terminal, steam_window};
use std::io::{self, Read};
use std::path::Path;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    Other,
    Busy, // A same-user reaper we cannot attribute to this request.
    Installer,
    Game,
}

fn classify(cmdline: &[u8], app: &[u8]) -> Launch {
    let mut args = cmdline.split(|&c| c == 0);
    let name = args.next().unwrap_or_default().rsplit(|&c| c == b'/').next();
    if name != Some(b"reaper".as_slice()) || args.next() != Some(b"SteamLaunch".as_slice()) {
        return Launch::Other;
    }
    let (mut found, mut setup) = (false, false);
    while let Some(arg) = args.next() {
        if arg == b"--" {
            if args.next().is_none_or(|program| program.is_empty()) {
                return Launch::Other;
            }
            return match (found, setup) {
                (true, true) => Launch::Installer,
                (true, false) => Launch::Game,
                _ => Launch::Other,
            };
        }
        if arg.starts_with(b"AppId=") {
            if found || arg != app {
                return Launch::Other;
            }
            found = true;
        }
        setup |= arg == b"Install" || arg.starts_with(b"Install=") && arg != b"Install=0";
    }
    // A partial read, or a malformed wrapper without a command separator.
    Launch::Other
}

#[derive(Default)]
struct Watch {
    seen: bool,
    absent: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Wait,
    Started,
    Finished,
}

impl Watch {
    fn sample(&mut self, now: Instant, launch: Option<Launch>) -> Action {
        match launch {
            Some(Launch::Game) => {
                self.absent = None;
                if !std::mem::replace(&mut self.seen, true) {
                    return Action::Started;
                }
            }
            Some(Launch::Other | Launch::Busy) if self.seen => {
                // A launcher can temporarily disappear during a process handoff.
                let since = *self.absent.get_or_insert(now);
                if now.saturating_duration_since(since) >= Duration::from_secs(2) {
                    return Action::Finished;
                }
            }
            // A failed /proc snapshot cannot be used to close a user's client.
            _ => self.absent = None,
        }
        Action::Wait
    }

    fn confirm_finished(&mut self, now: Instant, scoped: Option<ReviewScan>, confirmed: Option<Launch>) -> bool {
        let confirmed = if matches!(scoped, Some(ReviewScan::Game(_))) {
            Some(Launch::Game)
        } else {
            confirmed
        };
        self.sample(now, confirmed) == Action::Finished
    }
}

fn process_start(stat: &str) -> Option<u64> {
    let mut fields = stat.rsplit_once(") ")?.1.split_ascii_whitespace();
    match fields.next()? {
        "Z" | "X" | "x" => None,
        _ => fields.nth(18)?.parse().ok(),
    }
}

// Do not confuse a denied/malformed proc record with proof of process exit.
fn instance_ended(birth: u64, stat: std::io::Result<String>) -> bool {
    match stat {
        Ok(s) => match process_start(&s) {
            Some(now) => now != birth,
            None => matches!(s.rsplit_once(") ").and_then(|(_, rest)| rest.split_ascii_whitespace().next()), Some("Z" | "X" | "x")),
        },
        Err(e) => e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH),
    }
}

// Unlike the general Steam availability check, this verdict is tied to the
// exact client that was alive before delegation. A replacement is not proof
// the old request is still being serviced, and only complete idle snapshots
// can advance the grace period.
fn original_client_lost(
    since: &mut Option<Instant>,
    now: Instant,
    observed: Option<Launch>,
    exact_exit: impl FnOnce() -> bool,
) -> bool {
    if observed != Some(Launch::Other) || !exact_exit() {
        *since = None;
        return false;
    }
    now.saturating_duration_since(*since.get_or_insert(now)) >= Duration::from_secs(5)
}

pub(super) fn live_start(pid: u32) -> Option<u64> {
    process_start(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

pub(super) fn client() -> Option<(u32, u64)> {
    let pid = super::win::steam_pid_file()?;
    if !super::win::is_steam_process(pid) {
        return None;
    }
    Some((pid, live_start(pid)?))
}

// The ordinary watcher must distinguish a potentially incomplete target
// wrapper from an unrelated reaper. Only launch-side arguments before "--"
// may identify the requested app; application arguments cannot do so.
fn target_launch_prefix(cmdline: &[u8], app: &[u8]) -> bool {
    let mut args = cmdline.split(|&c| c == 0);
    let name = args.next().unwrap_or_default().rsplit(|&c| c == b'/').next();
    if name != Some(b"reaper".as_slice()) || args.next() != Some(b"SteamLaunch".as_slice()) {
        return false;
    }
    args.take_while(|arg| *arg != b"--").any(|arg| arg == app)
}

fn read_ordinary_launch(mut input: impl Read, app: &[u8]) -> io::Result<Launch> {
    let mut head = [0u8; 2048];
    let mut len = 0;
    // A successful Read can return any nonzero prefix. Keep the existing
    // byte budget, collecting the complete bounded record or observing EOF.
    while len < head.len() {
        match input.read(&mut head[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let argv = &head[..len];
    let launch = classify(argv, app);
    // At the cap there is no evidence of EOF; likewise a target without a
    // complete NUL-terminated command is unresolved, not another game's Busy.
    // InvalidData flows through merge as unknown and resets Watch::absent.
    if target_launch_prefix(argv, app)
        && (len == head.len() || argv.last() != Some(&0) || launch == Launch::Other)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Incomplete Steam launch observation"));
    }
    Ok(match launch {
        Launch::Other => Launch::Busy,
        known => known,
    })
}

fn probe(pid: u32, app: &[u8], uid: u32) -> std::io::Result<Launch> {
    let path = std::path::PathBuf::from(format!("/proc/{pid}"));
    // Read only same-user reaper launch records. No arguments are logged.
    if path.metadata()?.uid() != uid || std::fs::read(path.join("comm"))? != b"reaper\n" {
        return Ok(Launch::Other);
    }
    read_ordinary_launch(std::fs::File::open(path.join("cmdline"))?, app)
}

// A disappearing proc entry is normal. Permission and I/O errors, however,
// must never count toward the interval proving the game has exited.
fn merge(old: Option<Launch>, item: std::io::Result<Launch>) -> Option<Launch> {
    match item {
        Ok(Launch::Game) => Some(Launch::Game),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => old,
        Err(_) => None,
        Ok(Launch::Installer) if old.is_some() => Some(Launch::Installer),
        Ok(Launch::Busy) if old == Some(Launch::Other) => Some(Launch::Busy),
        _ => old,
    }
}

// Same-instance idle is necessary for an exit review, but does not prove
// what happened to the game. The explicit shutdown path still rechecks it.
type Instance = (u32, u64); // kernel PID and process birth tick

fn valid_instance((pid, birth): Instance) -> bool {
    pid != 0 && birth != 0
}

fn may_close(last: Option<Launch>, owner: Option<Instance>, live: Option<Instance>) -> bool {
    last == Some(Launch::Other) && owner.is_some_and(valid_instance) && live == owner
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdleClient(Instance);

/// A candidate issued before delegation; ownership is not attested by the
/// request sequence itself. The terminal provider must authenticate the
/// original client and exactly one new, same-App reaper for this request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReviewRequest {
    pub(super) app_id: model::AppId,
    pub(super) launch: u64,
    pub(super) client: Instance,
}

pub(super) fn new_review_request(app_id: model::AppId, client: Instance) -> Option<ReviewRequest> {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if app_id == 0 || !valid_instance(client) {
        return None;
    }
    let launch = NEXT
        .fetch_update(Relaxed, Relaxed, |n| n.checked_add(1))
        .ok()?;
    Some(ReviewRequest {
        app_id,
        launch,
        client,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OfficialRun {
    pub(super) app_id: model::AppId,
    pub(super) launch: u64,
    pub(super) client: Instance,
    pub(super) reaper: Instance,
}

impl ReviewRequest {
    fn candidate(self, reaper: Instance) -> Option<OfficialRun> {
        (self.app_id != 0
            && self.launch != 0
            && valid_instance(self.client)
            && valid_instance(reaper)
            && reaper.0 != self.client.0)
            .then_some(OfficialRun {
                app_id: self.app_id,
                launch: self.launch,
                client: self.client,
                reaper,
            })
    }
}

/// The provider must have verified the original native game surface and the
/// exact host PID and birth tick. Metadata hints or launcher windows do not
/// qualify. W21-05 supplies this proof with Matched(process, original_pin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VerifiedWindow {
    pub(super) run: OfficialRun,
    pub(super) process: Instance,
}

/// Only the real game's wait status or a verified same-run pinned/managed
/// lifetime may certify success. The Steam request/reaper status never may.
#[derive(Debug)]
#[allow(dead_code, reason = "W21-06 wires the real terminal providers")]
pub(super) enum NormalEnd {
    GameWait {
        process: Instance,
        status: std::process::ExitStatus,
    },
    PinnedNormal {
        run: OfficialRun,
        process: Instance,
    },
    ManagedNormal {
        run: OfficialRun,
        process: Instance,
    },
}

#[derive(Debug)]
#[allow(dead_code, reason = "W21-06 wires the real terminal providers")]
pub(super) enum GameTerminal {
    Unknown,
    NoVerifiedWindow,
    Abnormal,
    Cancelled,
    Trusted {
        window: VerifiedWindow,
        end: NormalEnd,
    },
}

impl GameTerminal {
    fn verifies_normal(&self, expected: OfficialRun) -> bool {
        let Self::Trusted { window, end } = self else {
            return false;
        };
        if window.run != expected
            || !valid_instance(window.process)
            || window.process.0 == expected.reaper.0
            || window.process.0 == expected.client.0
        {
            return false;
        }
        match end {
            NormalEnd::GameWait { process, status } => {
                *process == window.process && status.success()
            }
            NormalEnd::PinnedNormal { run, process }
            | NormalEnd::ManagedNormal { run, process } => {
                *run == expected && *process == window.process
            }
        }
    }
}

/// Observation, authenticated terminal, and later explicit authorization
/// are separate. Consume this observation once; it is never a close grant.
#[derive(Debug)]
pub(super) struct FollowOutcome {
    idle_client: Option<IdleClient>,
    run: Option<OfficialRun>,
    terminal: GameTerminal,
}

impl FollowOutcome {
    pub(super) fn review_owner(
        self,
        request: Option<ReviewRequest>,
        recheck_idle: impl FnOnce(Instance) -> bool,
    ) -> Option<Instance> {
        let request = request?;
        let run = self.run?;
        let owner = request.client;
        if request.candidate(run.reaper) != Some(run)
            || self.idle_client != Some(IdleClient(owner))
            || !self.terminal.verifies_normal(run)
            || !recheck_idle(owner)
        {
            return None;
        }
        Some(owner)
    }
}

/// Only candidate attribution. Gaps, new activity, or uncertain identity
/// permanently retire this review without changing ordinary launch tracking.
#[derive(Default)]
struct ReviewTrace {
    reaper: Option<Instance>,
    reaper_absent: bool,
    retired: bool,
}

impl ReviewTrace {
    fn observe(&mut self, observed: Option<Launch>, game: Option<Instance>, same_client: bool) {
        if !same_client
            || matches!(observed, None | Some(Launch::Busy))
            || (self.reaper.is_some() && observed == Some(Launch::Installer))
        {
            self.retired = true;
        }
        if observed == Some(Launch::Other) && self.reaper.is_some() {
            self.reaper_absent = true;
        }
        if observed == Some(Launch::Game) {
            match game.filter(|&game| valid_instance(game)) {
                Some(game) if self.reaper.is_none() => self.reaper = Some(game),
                Some(game) if !self.reaper_absent && self.reaper == Some(game) => {}
                _ => self.retired = true,
            }
        }
    }

    fn scope(&self, request: Option<ReviewRequest>) -> Option<OfficialRun> {
        if self.retired {
            return None;
        }
        request?.candidate(self.reaper?)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ReviewAttempt {
    request: ReviewRequest,
    // Initially the empty, same-owner baseline; then the actual request-child
    // birth tick. Equal-tick births cannot prove order and are ineligible.
    after_tick: u64,
}

impl ReviewAttempt {
    pub(super) fn request(self) -> ReviewRequest {
        self.request
    }

    pub(super) fn delegated(self, birth: u64) -> Option<Self> {
        (birth >= self.after_tick).then_some(Self { after_tick: birth, ..self })
    }
}

impl From<OfficialRun> for steam_terminal::Run {
    fn from(run: OfficialRun) -> Self {
        Self { app: run.app_id, launch: run.launch, client: run.client, reaper: run.reaper }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcStamp {
    instance: Instance,
    parent: u32,
    live: bool,
}

fn parse_stamp(pid: u32, stat: &str) -> Option<ProcStamp> {
    let (head, rest) = stat.rsplit_once(") ")?;
    if head.split_once(" (")?.0.parse::<u32>().ok()? != pid { return None; }
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?;
    if state.len() != 1 { return None; }
    let parent = fields.next()?.parse().ok()?;
    let birth = fields.nth(17)?.parse().ok()?;
    let instance = (pid, birth);
    valid_instance(instance).then_some(ProcStamp {
        instance, parent, live: !matches!(state, "Z" | "X" | "x"),
    })
}

fn read_stamp(pid: u32, uid: u32) -> io::Result<ProcStamp> {
    let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    let before = dir.metadata()?;
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "unverified Steam process identity");
    if before.uid() != uid || !before.is_dir() { return Err(bad()); }
    let mut stat = String::new();
    std::fs::File::open(dir.join("stat"))?.take(4097).read_to_string(&mut stat)?;
    let after = dir.metadata()?;
    if stat.len() > 4096 || !stat.ends_with('\n') || after.uid() != uid
        || (before.dev(), before.ino()) != (after.dev(), after.ino())
    {
        return Err(bad());
    }
    parse_stamp(pid, &stat).ok_or_else(bad)
}

pub(super) fn spawned_identity(pid: u32) -> Option<Instance> {
    // Called only with the direct child's ID, before its waiter can reap it.
    // SAFETY: no preconditions.
    let uid = unsafe { libc::geteuid() };
    let stamp = read_stamp(pid, uid).ok()?;
    stamp.live.then_some(stamp.instance)
}

pub(super) fn delegation_birth(pid: u32) -> Option<u64> {
    // The short-lived -applaunch child may already be a zombie, but the
    // waiter has not yet reaped it. Its birth orders delegation; its exit
    // code never says anything about the actual game.
    // SAFETY: no preconditions.
    let uid = unsafe { libc::geteuid() };
    Some(read_stamp(pid, uid).ok()?.instance.1)
}

fn owned_client(owner: Instance, uid: u32) -> bool {
    client() == Some(owner) && read_stamp(owner.0, uid).is_ok_and(|s| s.live && s.instance == owner)
}

fn reaches_owner(
    mut stamp: ProcStamp,
    owner: Instance,
    mut read: impl FnMut(u32) -> io::Result<ProcStamp>,
) -> io::Result<bool> {
    let mut seen = Vec::with_capacity(8);
    for _ in 0..32 {
        if !stamp.live || seen.contains(&stamp.instance.0) { return Ok(false); }
        if stamp.instance.0 == owner.0 { return Ok(stamp.instance == owner); }
        if stamp.parent <= 1 { return Ok(false); }
        seen.push(stamp.instance.0);
        let parent = read(stamp.parent)?;
        if parent.instance.0 != stamp.parent || parent.instance.1 > stamp.instance.1 { return Ok(false); }
        stamp = parent;
    }
    Ok(false)
}

pub(super) fn bind_startup_client(spawn: Instance) -> Option<Instance> {
    // SAFETY: no preconditions.
    let uid = unsafe { libc::geteuid() };
    let owner = client()?;
    let first = read_stamp(owner.0, uid).ok()?;
    if !first.live || first.instance != owner || !owned_client(owner, uid) { return None; }
    if !reaches_owner(first, spawn, |pid| read_stamp(pid, uid)).ok()? { return None; }
    let last = read_stamp(owner.0, uid).ok()?;
    (last == first && reaches_owner(last, spawn, |pid| read_stamp(pid, uid)).ok()?
        && owned_client(owner, uid)).then_some(owner)
}

fn boot_ticks() -> Option<u64> {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: valid pointer and clock ID; sysconf has no pointer arguments.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 { return None; }
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    let sec = u64::try_from(now.tv_sec).ok()?;
    let ns = u64::try_from(now.tv_nsec).ok()?;
    if hz == 0 || ns >= 1_000_000_000 { return None; }
    sec.checked_mul(hz)?.checked_add(ns.checked_mul(hz)? / 1_000_000_000)
}

fn disappeared(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewScan {
    Empty,
    Installer,
    Game(Instance),
    Contested,
}

impl ReviewScan {
    fn add(self, item: Self) -> Self {
        match (self, item) {
            (Self::Empty, next) | (next, Self::Empty) => next,
            // Even duplicate same-App wrappers are not a unique new game.
            _ => Self::Contested,
        }
    }

    fn activity(self) -> (Launch, Option<Instance>) {
        match self {
            Self::Empty => (Launch::Other, None),
            Self::Installer => (Launch::Installer, None),
            Self::Game(reaper) => (Launch::Game, Some(reaper)),
            Self::Contested => (Launch::Busy, None),
        }
    }
}

fn fresh_birth(birth: u64, cutoff: Option<u64>) -> bool {
    cutoff.is_some_and(|cut| birth > cut)
}

fn review_reaper(
    path: &Path, pid: u32, uid: u32, app: &[u8], owner: Instance, after: Option<u64>,
) -> io::Result<ReviewScan> {
    let m = match path.metadata() {
        Ok(m) => m,
        Err(e) if disappeared(&e) => return Ok(ReviewScan::Empty),
        Err(e) => return Err(e),
    };
    if m.uid() != uid { return Ok(ReviewScan::Empty); }
    let mut comm = Vec::new();
    match std::fs::File::open(path.join("comm")).and_then(|f| f.take(18).read_to_end(&mut comm)) {
        Ok(_) if comm != b"reaper\n" => return Ok(ReviewScan::Empty),
        Ok(_) => {}
        Err(e) if disappeared(&e) => return Ok(ReviewScan::Empty),
        Err(e) => return Err(e),
    }
    let stamp = read_stamp(pid, uid)?;
    if !stamp.live { return Ok(ReviewScan::Empty); }
    if !fresh_birth(stamp.instance.1, after)
        || !reaches_owner(stamp, owner, |probe| read_stamp(probe, uid))?
    {
        // Never read a foreign or pre-delegation reaper's arguments.
        return Ok(ReviewScan::Contested);
    }
    let mut head = Vec::new();
    std::fs::File::open(path.join("cmdline"))?.take(2049).read_to_end(&mut head)?;
    let last = path.metadata()?;
    if last.uid() != uid || (m.dev(), m.ino()) != (last.dev(), last.ino())
        || read_stamp(pid, uid)? != stamp || head.len() > 2048 || head.last() != Some(&0)
    {
        return Ok(ReviewScan::Contested);
    }
    Ok(match classify(&head, app) {
        Launch::Game => ReviewScan::Game(stamp.instance),
        Launch::Installer => ReviewScan::Installer,
        _ => ReviewScan::Contested,
    })
}

fn scan_review(app: &[u8], uid: u32, owner: Instance, after: Option<u64>) -> Option<ReviewScan> {
    if !owned_client(owner, uid) { return None; }
    let mut result = ReviewScan::Empty;
    // Do not use observe()'s first live match or cached PID for ownership.
    for (n, entry) in std::fs::read_dir("/proc").ok()?.enumerate() {
        if n == 32_768 { return None; }
        let entry = entry.ok()?;
        let Some(pid) = entry.file_name().to_str().and_then(|p| p.parse().ok()) else { continue };
        result = result.add(review_reaper(&entry.path(), pid, uid, app, owner, after).ok()?);
        if result == ReviewScan::Contested { break; }
    }
    owned_client(owner, uid).then_some(result)
}

pub(super) fn prepare_review(app_id: model::AppId, owner: Instance) -> Option<ReviewAttempt> {
    // SAFETY: no preconditions.
    let uid = unsafe { libc::geteuid() };
    let app = format!("AppId={app_id}");
    if scan_review(app.as_bytes(), uid, owner, None)? != ReviewScan::Empty { return None; }
    let after_tick = boot_ticks()?;
    if after_tick < owner.1 || !owned_client(owner, uid) { return None; }
    Some(ReviewAttempt { request: new_review_request(app_id, owner)?, after_tick })
}

enum WindowSample<P> {
    Matched(Instance, P),
    Absent,
    Unknown,
}

struct ReviewWindow<P> {
    proof: Option<(VerifiedWindow, P)>,
    revoked: bool,
}

impl<P> ReviewWindow<P> {
    fn new() -> Self { Self { proof: None, revoked: false } }

    fn revoke(&mut self) {
        self.revoked = true;
        self.proof = None;
    }

    fn sample(&mut self, run: OfficialRun, sample: WindowSample<P>) {
        if self.revoked { return; }
        match sample {
            WindowSample::Matched(process, pin) => {
                if !valid_instance(process) || process.0 == run.client.0 || process.0 == run.reaper.0 {
                    self.revoke();
                    return;
                }
                let window = VerifiedWindow { run, process };
                match self.proof.as_ref() {
                    None => self.proof = Some((window, pin)),
                    // Retain the first attested fd, rather than replacing it.
                    Some((original, _)) if *original == window => {}
                    Some(_) => self.revoke(),
                }
            }
            // An authenticated loss of foreground focus is not an exit or
            // loss of the already pinned process. Unknown evidence is.
            WindowSample::Absent => {}
            WindowSample::Unknown => self.revoke(),
        }
    }

    fn terminal(&mut self, run: OfficialRun, finish: impl FnOnce(&P, OfficialRun) -> Option<bool>) -> GameTerminal {
        if self.revoked { return GameTerminal::Unknown; }
        let Some((window, pin)) = self.proof.take() else { return GameTerminal::NoVerifiedWindow };
        if window.run != run { return GameTerminal::Unknown; }
        match finish(&pin, run) {
            Some(true) => GameTerminal::Trusted {
                window,
                end: NormalEnd::PinnedNormal { run, process: window.process },
            },
            Some(false) => GameTerminal::Abnormal,
            None => GameTerminal::Unknown,
        }
    }
}

fn observe(app: &[u8], uid: u32, current: &mut Option<u32>) -> Option<Launch> {
    // Once the game starts, a single proc entry is enough on the normal path.
    if current.is_some_and(|pid| matches!(probe(pid, app, uid), Ok(Launch::Game))) {
        return Some(Launch::Game);
    }
    *current = None;
    let mut observed = Some(Launch::Other);
    for row in std::fs::read_dir("/proc").ok()? {
        let row = row.ok()?;
        let Some(pid) = row.file_name().to_str().and_then(|id| id.parse().ok()) else { continue };
        observed = merge(observed, probe(pid, app, uid));
        if observed == Some(Launch::Game) {
            *current = Some(pid);
            break;
        }
    }
    observed
}

/// One fresh scan on explicit confirmation. An unreadable snapshot, another
/// reaper, or a replaced client must veto this global request.
pub(super) fn still_idle(app_id: model::AppId, owner: (u32, u64)) -> bool {
    if client() != Some(owner) { return false; }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let observed = observe(format!("AppId={app_id}").as_bytes(), uid, &mut None);
    may_close(observed, Some(owner), client())
}

/// The ordinary launch watcher retains its existing timing and errors.
/// A separate, fail-closed evidence path may invite an explicit exit review.
pub(super) fn follow(
    app_id: model::AppId,
    original: Option<Instance>,
    attempt: Option<ReviewAttempt>,
    started: impl FnOnce(),
) -> Result<FollowOutcome, String> {
    let app = format!("AppId={app_id}");
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut watch = Watch::default();
    let request = attempt.map(ReviewAttempt::request);
    let mut review = ReviewTrace::default();
    let mut window = ReviewWindow::<steam_terminal::Pin>::new();
    let mut current = None;
    let mut started = Some(started);
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut client_gone = None;
    let mut original_gone = None;
    // Identity for observation only; never grants permission to close Steam.
    let watched_client = original.or_else(client);
    let mut last_game = None;
    let mut unreadable_since = None;
    let mut setup_reported = false;
    loop {
        let observed = observe(app.as_bytes(), uid, &mut current);
        let now = Instant::now();
        if observed == Some(Launch::Game)
            && let Some(pid) = current
        {
            // Refresh the birth even for the same numerical PID. A reused
            // PID is not proof that the previous launcher is still alive.
            // Neither this cache nor observe() grants review authority.
            if let Some(birth) = live_start(pid) {
                last_game = Some((pid, birth));
            }
        }
        if watch.seen && observed.is_none() {
            let since = *unreadable_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= Duration::from_secs(15)
                && let (Some(client), Some(game)) = (watched_client, last_game)
                // Do not treat an unmounted/inaccessible procfs as mass exits.
                && live_start(std::process::id()).is_some()
                && [client, game].iter().all(|(pid, birth)| instance_ended(*birth, std::fs::read_to_string(format!("/proc/{pid}/stat"))))
            {
                return Err("Lost contact with the original Steam client and game launcher. Check whether the game is still running; Aurora did not close Steam.".into());
            }
        } else {
            unreadable_since = None;
        }
        if observed == Some(Launch::Installer) && !setup_reported {
            tracing::info!("Steam is installing prerequisites; waiting for the game");
            setup_reported = true;
        }
        let action = watch.sample(now, observed);
        if action == Action::Started {
            tracing::info!("Steam game launch observed");
            if let Some(notify) = started.take() { notify(); }
        }
        let review_started = Instant::now();
        let mut scoped = None;
        if let Some(ticket) = attempt.filter(|_| !review.retired && !window.revoked) {
            let owner = ticket.request.client;
            if !matches!(observed, None | Some(Launch::Busy)) {
                scoped = scan_review(app.as_bytes(), uid, owner, Some(ticket.after_tick));
            }
            let (activity, reaper) = scoped.map(ReviewScan::activity).unzip();
            review.observe(activity, reaper.flatten(), scoped.is_some());
            if review.retired {
                window.revoke();
            } else if watch.seen && matches!(scoped, Some(ReviewScan::Game(_)))
                && action != Action::Finished
                && let Some(run) = review.scope(request)
            {
                let sample = match steam_window::sample(run.into()) {
                    steam_window::Sample::Matched(process, pin) => WindowSample::Matched(process, pin),
                    steam_window::Sample::Absent => WindowSample::Absent,
                    steam_window::Sample::Unknown => WindowSample::Unknown,
                };
                window.sample(run, sample);
            }
        }
        if action == Action::Finished {
            // The review scan and window witness may take time. A same-app
            // relaunch observed during that interval invalidates the old
            // quiet window even when its launcher is already gone again.
            let confirmed = observe(app.as_bytes(), uid, &mut current);
            if !watch.confirm_finished(Instant::now(), scoped, confirmed) {
                continue;
            }
            let run = review.scope(request);
            let idle_client = run.and_then(|run| {
                let owner = run.client;
                let (pid, birth) = run.reaper;
                (scoped == Some(ReviewScan::Empty)
                    && may_close(confirmed, Some(owner), client())
                    && instance_ended(birth, std::fs::read_to_string(format!("/proc/{pid}/stat")))
                    && owned_client(owner, uid)).then_some(IdleClient(owner))
            });
            let terminal = match (idle_client, run) {
                (Some(_), Some(run)) => window.terminal(run, |pin, run| pin.finish(run.into())),
                _ => GameTerminal::Unknown,
            };
            return Ok(FollowOutcome { idle_client, run, terminal });
        }
        if !watch.seen {
            if original_client_lost(&mut original_gone, now, observed, || {
                original.is_some_and(|(pid, birth)| {
                    // A missing procfs mount is not evidence of process exit.
                    live_start(std::process::id()).is_some()
                        && instance_ended(birth, std::fs::read_to_string(format!("/proc/{pid}/stat")))
                })
            }) {
                return Err("The Steam client that received this request exited before the game started. Check Steam, then press Play again.".into());
            }
            // Prefer the lightweight PID file over parsing registry.vdf every tick.
            if client().is_some() || super::steam_running() {
                client_gone = None;
            } else if now.duration_since(*client_gone.get_or_insert(now)) >= Duration::from_secs(5) {
                return Err("Steam didn't start the game. Check the Steam window for a message.".into());
            }
            if now >= deadline {
                return Err("Steam didn't start the game. Check the Steam window for a message.".into());
            }
        }
        let poll = Duration::from_millis(500);
        std::thread::sleep(if attempt.is_some() { poll.saturating_sub(review_started.elapsed()) } else { poll });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_and_user_arguments_are_not_game_sessions() {
        let id = b"AppId=42";
        for argv in [
            &b"/steam/reaper\0SteamLaunch\0AppId=42\0Install=1\0--\0run\0"[..],
            b"reaper\0SteamLaunch\0Install=1\0AppId=42\0--\0run\0",
        ] {
            assert_eq!(classify(argv, id), Launch::Installer);
        }
        for argv in [
            &b"reaper\0SteamLaunch\0AppId=420\0--\0run\0"[..],
            b"reaper\0SteamLaunch\0AppId=42\0AppId=5\0--\0run\0",
            b"reaper\0SteamLaunch\0AppId=42\0",
            b"reaper\0SteamLaunch\0AppId=42\0--",
            b"reaper\0SteamLaunch\0AppId=42\0--\0",
            b"other\0SteamLaunch\0AppId=42\0--\0run\0",
            b"reaper\0SteamLaunch\0--\0AppId=42\0",
        ] {
            assert_eq!(classify(argv, id), Launch::Other);
        }
        assert_eq!(classify(b"/steam/reaper\0SteamLaunch\0AppId=42\0--\0run\0Install=1\0", id), Launch::Game);
        assert_eq!(classify(b"reaper\0SteamLaunch\0AppId=42\0Install=0\0--\0run\0", id), Launch::Game);
    }

    const OWNER: Instance = (12, 345);
    const REAPER: Instance = (21, 346);
    const GAME: Instance = (23, 456);

    fn request_fixture() -> ReviewRequest {
        ReviewRequest {
            app_id: 42,
            launch: 1,
            client: OWNER,
        }
    }

    fn normal_fixture(run: OfficialRun, raw_status: i32) -> GameTerminal {
        use std::os::unix::process::ExitStatusExt;
        GameTerminal::Trusted {
            window: VerifiedWindow { run, process: GAME },
            end: NormalEnd::GameWait {
                process: GAME,
                status: std::process::ExitStatus::from_raw(raw_status),
            },
        }
    }

    fn finish_fixture(run: Option<OfficialRun>, terminal: GameTerminal) -> FollowOutcome {
        FollowOutcome {
            idle_client: Some(IdleClient(OWNER)),
            run,
            terminal,
        }
    }

    #[test]
    fn w21_steam_exit_same_idle_sequence_needs_authentic_terminal() {
        let request = request_fixture();
        let now = Instant::now();
        let mut watch = Watch::default();
        let mut trace = ReviewTrace::default();
        for (seconds, launch, process, expected) in [
            (0, Launch::Game, Some(REAPER), Action::Started),
            (1, Launch::Other, None, Action::Wait),
            (3, Launch::Other, None, Action::Finished),
        ] {
            trace.observe(Some(launch), process, true);
            assert_eq!(
                watch.sample(now + Duration::from_secs(seconds), Some(launch)),
                expected
            );
        }
        let scope = trace.scope(Some(request));
        let run = scope.unwrap();
        let decide =
            |terminal| finish_fixture(scope, terminal).review_owner(Some(request), |_| true);
        for terminal in [
            GameTerminal::Unknown,
            GameTerminal::NoVerifiedWindow,
            GameTerminal::Abnormal,
            GameTerminal::Cancelled,
            normal_fixture(run, 37 << 8),
            normal_fixture(run, 9),
        ] {
            assert_eq!(decide(terminal), None);
        }
        assert_eq!(decide(normal_fixture(run, 0)), Some(OWNER));
        let window = VerifiedWindow { run, process: GAME };
        assert_eq!(
            decide(GameTerminal::Trusted {
                window,
                end: NormalEnd::PinnedNormal { run, process: GAME }
            }),
            Some(OWNER)
        );
        assert_eq!(
            decide(GameTerminal::Trusted {
                window,
                end: NormalEnd::ManagedNormal { run, process: GAME }
            }),
            Some(OWNER)
        );
        assert_eq!(
            decide(GameTerminal::Trusted {
                window,
                end: NormalEnd::ManagedNormal {
                    run,
                    process: (GAME.0, GAME.1 + 1)
                }
            }),
            None
        );
        assert_eq!(
            decide(GameTerminal::Trusted {
                window: VerifiedWindow {
                    process: (REAPER.0, REAPER.1 + 1),
                    ..window
                },
                end: NormalEnd::PinnedNormal {
                    run,
                    process: (REAPER.0, REAPER.1 + 1)
                }
            }),
            None
        );
    }

    #[test]
    fn w21_steam_exit_stale_or_foreign_evidence_cannot_match_new_request() {
        let request = request_fixture();
        let run = request.candidate(REAPER).unwrap();
        let next = ReviewRequest {
            launch: request.launch + 1,
            ..request
        };
        let new_scope = next.candidate(REAPER);
        assert_eq!(
            finish_fixture(Some(run), normal_fixture(run, 0)).review_owner(Some(next), |_| true),
            None
        );
        assert_eq!(
            finish_fixture(new_scope, normal_fixture(run, 0)).review_owner(Some(next), |_| true),
            None
        );
        for other in [
            OfficialRun { app_id: 99, ..run },
            OfficialRun {
                client: (OWNER.0, OWNER.1 + 1),
                ..run
            },
            OfficialRun {
                reaper: (REAPER.0, REAPER.1 + 1),
                ..run
            },
        ] {
            assert_eq!(
                finish_fixture(Some(run), normal_fixture(other, 0))
                    .review_owner(Some(request), |_| true),
                None
            );
            let window = VerifiedWindow { run, process: GAME };
            let terminal = GameTerminal::Trusted {
                window,
                end: NormalEnd::PinnedNormal {
                    run: other,
                    process: GAME,
                },
            };
            assert_eq!(
                finish_fixture(Some(run), terminal).review_owner(Some(request), |_| true),
                None
            );
        }
        assert!(request.candidate((OWNER.0, OWNER.1 + 1)).is_none());
        assert!(new_review_request(0, OWNER).is_none());
        assert!(new_review_request(42, (OWNER.0, 0)).is_none());
        assert_ne!(new_review_request(42, OWNER), new_review_request(42, OWNER));
    }

    #[test]
    fn w21_steam_exit_preexisting_busy_or_late_client_never_gets_review() {
        let req = request_fixture();
        let run = req.candidate(REAPER).unwrap();
        assert_eq!(
            finish_fixture(Some(run), normal_fixture(run, 0))
                .review_owner(None, |_| panic!("pre-existing client must not be checked")),
            None
        );

        let replaced_client = FollowOutcome {
            idle_client: Some(IdleClient((OWNER.0, OWNER.1 + 1))),
            ..finish_fixture(Some(run), normal_fixture(run, 0))
        };
        assert_eq!(
            replaced_client.review_owner(Some(req), |_| panic!("replacement must not be checked")),
            None
        );

        let busy = FollowOutcome {
            idle_client: None,
            ..finish_fixture(Some(run), normal_fixture(run, 0))
        };
        assert_eq!(
            busy.review_owner(Some(req), |_| panic!("non-idle must not be checked")),
            None
        );

        // Activity arriving after the first idle sample is vetoed by the
        // boundary's final check. A positive match checks only once and the
        // observation is moved, not reusable for a repeated invitation.
        let mut checked = 0;
        assert_eq!(
            finish_fixture(Some(run), normal_fixture(run, 0)).review_owner(Some(req), |_| {
                checked += 1;
                false
            }),
            None
        );
        assert_eq!(checked, 1);
        assert_eq!(
            finish_fixture(Some(run), normal_fixture(run, 0)).review_owner(Some(req), |owner| {
                assert_eq!(owner, OWNER);
                checked += 1;
                true
            }),
            Some(OWNER)
        );
        assert_eq!(checked, 2);
    }

    #[test]
    fn w21_steam_exit_observation_loss_or_replacement_permanently_retires_scope() {
        let req = Some(request_fixture());
        let mut ordinary = ReviewTrace::default();
        ordinary.observe(Some(Launch::Installer), None, true);
        ordinary.observe(Some(Launch::Game), Some(REAPER), true);
        ordinary.observe(Some(Launch::Other), None, true);
        assert!(ordinary.scope(req).is_some());
        for (activity, reaper, same_client) in [
            (Some(Launch::Game), Some((REAPER.0, REAPER.1 + 1)), true),
            (Some(Launch::Game), Some((REAPER.0 + 1, REAPER.1)), true),
            (Some(Launch::Game), None, true),
            (None, None, true),
            (Some(Launch::Busy), None, true),
            (Some(Launch::Installer), None, true),
            (Some(Launch::Other), None, false),
        ] {
            let mut trace = ReviewTrace::default();
            trace.observe(Some(Launch::Game), Some(REAPER), true);
            trace.observe(activity, reaper, same_client);
            trace.observe(Some(Launch::Other), None, true);
            assert!(trace.scope(req).is_none());
        }
        let mut busy_before_launch = ReviewTrace::default();
        busy_before_launch.observe(Some(Launch::Busy), None, true);
        busy_before_launch.observe(Some(Launch::Game), Some(REAPER), true);
        busy_before_launch.observe(Some(Launch::Other), None, true);
        assert!(busy_before_launch.scope(req).is_none());
    }

    #[test]
    fn w21_steam_live_handoff_requires_unique_fresh_owned_reaper() {
        let req = request_fixture();
        let boot = ReviewAttempt { request: req, after_tick: 347 };
        assert!(boot.delegated(346).is_none());
        let sent = boot.delegated(350).unwrap();
        assert!(!fresh_birth(400, None)); // empty baseline may not adopt a reaper
        for birth in [345, 349, 350] {
            assert!(!fresh_birth(birth, Some(sent.after_tick)));
        }
        assert!(fresh_birth(351, Some(sent.after_tick)));
        let reaper = ProcStamp { instance: (REAPER.0, 351), parent: 15, live: true };
        let wrapper = ProcStamp { instance: (15, 349), parent: OWNER.0, live: true };
        let owner = ProcStamp { instance: OWNER, parent: 1, live: true };
        let lineage = |pid| match pid {
            15 => Ok(wrapper),
            12 => Ok(owner),
            _ => Err(io::ErrorKind::NotFound.into()),
        };
        assert_eq!(reaches_owner(reaper, OWNER, lineage).unwrap(), true);
        assert_eq!(reaches_owner(reaper, (OWNER.0, OWNER.1 + 1), lineage).unwrap(), false);
        assert!(!reaches_owner(ProcStamp { parent: 1, ..reaper }, OWNER, lineage).unwrap());
        assert!(reaches_owner(ProcStamp { parent: 99, ..reaper }, OWNER, lineage).is_err());
        assert!(!reaches_owner(ProcStamp { live: false, ..reaper }, OWNER, lineage).unwrap());
        let scan = ReviewScan::Empty.add(ReviewScan::Game(reaper.instance));
        assert_eq!(scan, ReviewScan::Game(reaper.instance));
        for duplicate in [ReviewScan::Game(reaper.instance), ReviewScan::Game((24, 352)), ReviewScan::Installer] {
            assert_eq!(scan.add(duplicate), ReviewScan::Contested);
        }
    }

    #[test]
    fn w21_steam_live_handoff_keeps_first_pin_and_invites_once_for_raw_zero() {
        use std::os::unix::process::ExitStatusExt;
        let req = request_fixture();
        let run = req.candidate(REAPER).unwrap();
        for raw in [Some(0), Some(37 << 8), Some(9), None] {
            let mut trace = ReviewTrace::default();
            let mut window = ReviewWindow::new();
            let mut watch = Watch::default();
            let mut notifications = 0;
            let now = Instant::now();
            for (s, scan, sample) in [
                (0, ReviewScan::Game(REAPER), Some(WindowSample::Matched(GAME, 1))),
                (1, ReviewScan::Game(REAPER), Some(WindowSample::Absent)),
                (2, ReviewScan::Game(REAPER), Some(WindowSample::Matched(GAME, 2))),
                (3, ReviewScan::Empty, None),
                (5, ReviewScan::Empty, None),
            ] {
                let (activity, observed) = scan.activity();
                trace.observe(Some(activity), observed, true);
                if let Some(sample) = sample { window.sample(trace.scope(Some(req)).unwrap(), sample); }
                let action = watch.sample(now + Duration::from_secs(s), Some(activity));
                if action == Action::Finished {
                    let scope = trace.scope(Some(req)).unwrap();
                    let end = window.terminal(scope, |pin, scoped| {
                        assert_eq!((*pin, scoped), (1, run));
                        raw.map(|status| std::process::ExitStatus::from_raw(status).success())
                    });
                    if finish_fixture(Some(scope), end).review_owner(Some(req), |who| who == OWNER).is_some() {
                        notifications += 1;
                    }
                    let repeated = window.terminal(scope, |_, _| panic!("do not re-read a consumed pin"));
                    assert!(finish_fixture(Some(scope), repeated).review_owner(Some(req), |_| true).is_none());
                }
            }
            assert_eq!(notifications, if raw == Some(0) { 1 } else { 0 });
        }
    }

    #[test]
    fn w21_steam_live_handoff_revokes_on_unknown_or_different_source() {
        let req = request_fixture();
        let run = req.candidate(REAPER).unwrap();
        let next = OfficialRun { launch: run.launch + 1, ..run };
        for fault in [WindowSample::Unknown, WindowSample::Matched((GAME.0, GAME.1 + 1), 2)] {
            let mut evidence = ReviewWindow::new();
            evidence.sample(run, WindowSample::Matched(GAME, 1));
            evidence.sample(run, fault);
            evidence.sample(run, WindowSample::Matched(GAME, 3));
            let end = evidence.terminal(run, |_, _| panic!("revoked source"));
            assert!(finish_fixture(Some(run), end).review_owner(Some(req), |_| true).is_none());
        }
        let mut old = ReviewWindow::new();
        old.sample(run, WindowSample::Matched(GAME, 1));
        assert!(matches!(old.terminal(next, |_, _| panic!("new launch cannot use old pin")), GameTerminal::Unknown));
        let mut never = ReviewWindow::<u8>::new();
        never.sample(run, WindowSample::Absent);
        assert!(matches!(never.terminal(run, |_, _| panic!("no recorded window")), GameTerminal::NoVerifiedWindow));
    }

    #[test]
    fn w21_steam_live_handoff_reaper_gap_or_replacement_cannot_restore_review() {
        let req = Some(request_fixture());
        let mut trace = ReviewTrace::default();
        trace.observe(Some(Launch::Game), Some(REAPER), true);
        trace.observe(Some(Launch::Other), None, true);
        assert!(trace.scope(req).is_some());
        trace.observe(Some(Launch::Game), Some(REAPER), true);
        assert!(trace.scope(req).is_none());
        for (scan, same_client) in [
            (ReviewScan::Game((REAPER.0, REAPER.1 + 1)), true),
            (ReviewScan::Contested, true),
            (ReviewScan::Empty, false),
        ] {
            let mut trace = ReviewTrace::default();
            trace.observe(Some(Launch::Game), Some(REAPER), true);
            let (activity, game) = scan.activity();
            trace.observe(Some(activity), game, same_client);
            trace.observe(Some(Launch::Other), None, true);
            assert!(trace.scope(req).is_none());
        }
    }

    #[test]
    fn prerequisite_exit_cloud_sync_and_confirmation_still_wait_for_the_game() {
        let mut w = Watch::default();
        let start = Instant::now();
        let mut tick = |s, task| w.sample(start + Duration::from_secs(s), task);
        assert_eq!(tick(0, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(6, Some(Launch::Installer)), Action::Wait);
        assert_eq!(tick(18, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(19, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(60, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(61, Some(Launch::Game)), Action::Started);
        assert_eq!(tick(62, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(63, Some(Launch::Game)), Action::Wait);
        assert_eq!(tick(64, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(65, None), Action::Wait);
        assert_eq!(tick(66, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(68, Some(Launch::Other)), Action::Finished);
    }

    #[test]
    fn wave5_crash_monitor_requires_positive_process_lifetime_evidence() {
        let mk = |state, birth| format!("27 (game) {state} {}{birth} 0", "0 ".repeat(18));
        assert!(!instance_ended(12, Ok(mk("S", 12))));
        assert!(instance_ended(12, Ok(mk("S", 13))));
        assert!(instance_ended(12, Ok(mk("Z", 12))));
        assert!(instance_ended(12, Err(std::io::ErrorKind::NotFound.into())));
        assert!(!instance_ended(12, Err(std::io::ErrorKind::PermissionDenied.into())));
        assert!(!instance_ended(12, Ok("partial stat".into())));
    }

    #[test]
    fn unreadable_snapshot_cannot_become_an_empty_game_sample() {
        let clear = Some(Launch::Other);
        assert_eq!(merge(clear, Err(std::io::ErrorKind::NotFound.into())), clear);
        let unknown = merge(clear, Err(std::io::ErrorKind::PermissionDenied.into()));
        assert_eq!(unknown, None);
        assert_eq!(merge(unknown, Ok(Launch::Other)), None);
        assert_eq!(merge(unknown, Ok(Launch::Installer)), None);
        assert_eq!(merge(unknown, Ok(Launch::Game)), Some(Launch::Game));
        assert_eq!(merge(Some(Launch::Busy), Ok(Launch::Installer)), Some(Launch::Installer));
    }

    #[test]
    fn w52_ordinary_steam_watch_collects_short_reads_within_the_original_budget() {
        struct Chunked<'a> { bytes: &'a [u8], pos: usize, max_read: usize }
        impl Read for Chunked<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = out.len().min(self.max_read).min(self.bytes.len() - self.pos);
                out[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        let app = b"AppId=42";
        let prefix = b"/steam/reaper\0SteamLaunch\0AppId=42\0";
        let whole = [prefix.as_slice(), b"--\0run\0"].concat();
        // The old single read would return only AppId and wrongly produce Busy.
        for max_read in [1, 7, prefix.len(), 2048] {
            let mut input = Chunked { bytes: &whole, pos: 0, max_read };
            assert_eq!(read_ordinary_launch(&mut input, app).unwrap(), Launch::Game);
            assert_eq!(input.pos, whole.len());
        }
        let installed = [prefix.as_slice(), b"Install=1\0--\0run\0"].concat();
        let input = Chunked { bytes: &installed, pos: 0, max_read: 3 };
        assert_eq!(read_ordinary_launch(input, app).unwrap(), Launch::Installer);

        let mut capped = prefix.to_vec();
        capped.resize(2048, b'x');
        capped.extend(b"\0--\0run\0");
        let mut input = Chunked { bytes: &capped, pos: 0, max_read: 37 };
        let result = read_ordinary_launch(&mut input, app);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(input.pos, 2048, "never read past the budget, including to check EOF");
        // Even a seemingly complete command at the cap might have a truncated tail.
        let mut at_cap = whole.clone();
        at_cap.resize(2048, 0);
        assert_eq!(read_ordinary_launch(at_cap.as_slice(), app).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut other_cap = b"reaper\0SteamLaunch\0AppId=420\0--\0run\0".to_vec();
        other_cap.resize(2048, b'x');
        assert_eq!(read_ordinary_launch(other_cap.as_slice(), app).unwrap(), Launch::Busy);
    }

    #[test]
    fn w52_truncated_target_never_advances_ordinary_watch_exit_window() {
        let app = b"AppId=42";
        let target = b"reaper\0SteamLaunch\0AppId=42\0--\0run\0";
        let other = b"reaper\0SteamLaunch\0AppId=420\0--\0run\0";
        let clear = Some(Launch::Other);
        let busy = merge(clear, read_ordinary_launch(other.as_slice(), app));
        assert_eq!(busy, Some(Launch::Busy));
        // AppId appearing behind the separator does not identify the launch.
        assert_eq!(read_ordinary_launch(&b"reaper\0SteamLaunch\0AppId=420\0--\0run\0AppId=42\0"[..], app).unwrap(), Launch::Busy);
        let mut w = Watch::default();
        let now = Instant::now();
        assert_eq!(w.sample(now, merge(clear, read_ordinary_launch(target.as_slice(), app))), Action::Started);
        assert_eq!(w.sample(now + Duration::from_secs(1), busy), Action::Wait);
        for (index, cut) in [
            &b"reaper\0SteamLaunch\0AppId=42"[..],
            b"reaper\0SteamLaunch\0AppId=42\0",
            b"reaper\0SteamLaunch\0AppId=42\0--",
            b"reaper\0SteamLaunch\0AppId=42\0--\0",
            b"reaper\0SteamLaunch\0AppId=42\0--\0ru",
        ].into_iter().enumerate() {
            let unknown = merge(clear, read_ordinary_launch(cut, app));
            assert_eq!(unknown, None);
            assert_eq!(w.sample(now + Duration::from_secs(3 + index as u64), unknown), Action::Wait);
            assert!(w.absent.is_none());
            assert!(!may_close(unknown, Some(OWNER), Some(OWNER)));
        }
        assert_eq!(w.sample(now + Duration::from_secs(8), busy), Action::Wait);
        assert_eq!(w.sample(now + Duration::from_secs(9), busy), Action::Wait);
        assert_eq!(w.sample(now + Duration::from_secs(10), busy), Action::Finished);
        assert!(!may_close(busy, Some(OWNER), Some(OWNER)));
        assert!(may_close(clear, Some(OWNER), Some(OWNER)));
    }

    #[test]
    fn another_reaper_or_replaced_client_vetoes_global_shutdown() {
        let now = Instant::now();
        let mut w = Watch::default();
        let busy = merge(Some(Launch::Other), Ok(Launch::Busy));
        assert_eq!(w.sample(now, Some(Launch::Game)), Action::Started);
        assert_eq!(w.sample(now, busy), Action::Wait);
        assert_eq!(w.sample(now + Duration::from_secs(2), busy), Action::Finished);
        let owner = Some((12, 345));
        let clear = Some(Launch::Other);
        assert!(!may_close(busy, owner, owner));
        assert!(!may_close(None, owner, owner));
        assert!(!may_close(clear, owner, Some((12, 567))));
        assert!(!may_close(clear, None, owner));
        assert!(!may_close(clear, None, None));
        assert!(may_close(clear, owner, owner));
    }

    #[test]
    fn an_unreaped_client_is_not_alive() {
        let raw = "111 (a ) b) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 345 0";
        assert_eq!(process_start(raw), Some(345));
        assert_eq!(process_start(&raw.replace(") S ", ") Z ")), None);
        assert_eq!(process_start("111 (steam) S 1"), None);
    }

    #[test]
    fn w52_m26s_relaunch_during_exit_confirmation_restarts_quiet_window() {
        let start = Instant::now();
        let t = |secs| start + Duration::from_secs(secs);
        let mut w = Watch::default();
        assert_eq!(w.sample(t(0), Some(Launch::Game)), Action::Started);
        assert_eq!(w.sample(t(1), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(t(3), Some(Launch::Other)), Action::Finished);
        assert!(!w.confirm_finished(t(3), None, Some(Launch::Game)));
        assert_eq!(w.sample(t(4), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(t(5), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(t(6), Some(Launch::Other)), Action::Finished);
        assert!(!w.confirm_finished(t(6), None, None));
        assert_eq!(w.sample(t(7), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(t(9), Some(Launch::Other)), Action::Finished);
        assert!(!w.confirm_finished(t(9), Some(ReviewScan::Game((23, 900))), Some(Launch::Other)));
        assert_eq!(w.sample(t(10), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(t(12), Some(Launch::Other)), Action::Finished);
        assert!(w.confirm_finished(t(12), None, Some(Launch::Other)));
    }

    #[test]
    fn w52_m28o_original_client_loss_requires_quiet_and_exact_exit() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let exited = || instance_ended(42, Err(io::ErrorKind::NotFound.into()));
        let mut since = None;
        assert!(!original_client_lost(&mut since, at(0), Some(Launch::Other), exited));
        assert!(!original_client_lost(&mut since, at(4), Some(Launch::Other),
            || instance_ended(42, Err(io::ErrorKind::PermissionDenied.into()))));
        assert_eq!(since, None);
        for noise in [None, Some(Launch::Installer), Some(Launch::Busy), Some(Launch::Game)] {
            assert!(!original_client_lost(&mut since, at(5), Some(Launch::Other), exited));
            assert!(!original_client_lost(&mut since, at(11), noise, || panic!("not quiet")));
            assert_eq!(since, None);
        }
        assert!(!original_client_lost(&mut since, at(12), Some(Launch::Other), exited));
        assert!(!original_client_lost(&mut since, at(16), Some(Launch::Other), exited));
        assert!(original_client_lost(&mut since, at(17), Some(Launch::Other), exited));
        assert!(!original_client_lost(&mut since, at(18), Some(Launch::Other), || false));
    }

    #[test]
    fn exit_quiet_window_resets_on_installer_or_unreadable_and_vetoes_non_idle_clients() {
        let start = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.sample(start, Some(Launch::Game)), Action::Started);
        assert_eq!(w.sample(start + Duration::from_secs(1), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(2), Some(Launch::Installer)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(3), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(4), None), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(5), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(6), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(7), Some(Launch::Other)), Action::Finished);

        let owner = Some((12, 345));
        assert!(!may_close(Some(Launch::Installer), owner, owner));
        assert!(!may_close(Some(Launch::Game), owner, owner));
        assert!(!may_close(Some(Launch::Busy), owner, owner));
        assert!(!may_close(None, owner, owner));
        assert!(!may_close(Some(Launch::Other), owner, None));
        assert!(!may_close(Some(Launch::Other), None, owner));
        assert!(may_close(Some(Launch::Other), owner, owner));
    }

    #[test]
    fn m49x_reaper_handoff_requires_the_last_same_app_process_to_leave() {
        let app = b"AppId=42";
        let first = b"/steam/reaper\0SteamLaunch\0AppId=42\0--\0launcher\0";
        let sibling = b"/steam/reaper\0SteamLaunch\0AppId=42\0--\0game\0";
        let foreign = b"/steam/reaper\0SteamLaunch\0AppId=420\0--\0game\0";
        let gone = std::io::ErrorKind::NotFound;
        let unreadable = std::io::ErrorKind::PermissionDenied;
        let at = |millis| Duration::from_millis(millis);
        let start = Instant::now();
        // As in observe(), stop scanning only once a same-App reaper is found.
        let sample = |entries: [std::io::Result<Launch>; 3]| {
            let mut result = Some(Launch::Other);
            for entry in entries {
                result = merge(result, entry);
                if result == Some(Launch::Game) { break; }
            }
            result
        };
        for reversed in [false, true] {
            let play = |first_entry, sibling_entry| {
                let mut entries = [first_entry, sibling_entry, Ok(classify(foreign, app))];
                if reversed { entries.reverse(); }
                sample(entries)
            };
            let mut watch = Watch::default();
            let both = play(Ok(classify(first, app)), Ok(classify(sibling, app)));
            assert_eq!(watch.sample(start, both), Action::Started);
            // Lost cached launcher and an unrelated reaper do not retire the
            // accepted game. Another same-App wrapper keeps it alive.
            for time in [100, 2100, 8000] {
                let remaining = play(Err(gone.into()), Ok(classify(sibling, app)));
                assert_eq!(watch.sample(start + at(time), remaining), Action::Wait);
            }

            let idle = || play(Err(gone.into()), Err(gone.into()));
            assert_eq!(watch.sample(start + at(8100), idle()), Action::Wait);
            assert_eq!(watch.sample(start + at(10099), idle()), Action::Wait);
            assert_eq!(watch.sample(start + at(10100), idle()), Action::Finished);
            let unknown = play(Err(unreadable.into()), Err(gone.into()));
            assert!(!watch.confirm_finished(start + at(10101), None, unknown));

            assert_eq!(watch.sample(start + at(10200), idle()), Action::Wait);
            assert_eq!(watch.sample(start + at(12200), idle()), Action::Finished);
            let replacement = (303, 101);
            assert!(!watch.confirm_finished(start + at(12201), Some(ReviewScan::Game(replacement)), idle()));
            assert_eq!(watch.sample(start + at(12300), idle()), Action::Wait);
            assert_eq!(watch.sample(start + at(14299), idle()), Action::Wait);
            assert_eq!(watch.sample(start + at(14300), idle()), Action::Finished);
            assert!(watch.confirm_finished(start + at(14301), Some(ReviewScan::Empty), idle()));
        }
    }


    #[test]
    fn m49g_repeated_exit_candidates_without_fresh_confirmation_do_not_finish() {
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let idle = Some(Launch::Other);
        let mut watch = Watch::default();

        assert_eq!(watch.sample(t(0), Some(Launch::Game)), Action::Started);
        assert_eq!(watch.sample(t(500), idle), Action::Wait);
        // Repeated provisional exit signals need independent confirmation.
        assert_eq!(watch.sample(t(2500), idle), Action::Finished);
        assert!(!watch.confirm_finished(t(2501), None, None));
        assert_eq!(watch.sample(t(2600), idle), Action::Wait);
        assert_eq!(watch.sample(t(4599), idle), Action::Wait);
        assert_eq!(watch.sample(t(4600), idle), Action::Finished);
        assert!(!watch.confirm_finished(t(4601), None, Some(Launch::Game)));
        assert_eq!(watch.sample(t(4650), Some(Launch::Game)), Action::Wait);

        // Neither the missing observation nor the returning game leaves
        // a stale exit latched; a fresh quiet interval can still finish.
        assert_eq!(watch.sample(t(4700), idle), Action::Wait);
        assert_eq!(watch.sample(t(6699), idle), Action::Wait);
        assert_eq!(watch.sample(t(6700), idle), Action::Finished);
        assert!(watch.confirm_finished(t(6701), Some(ReviewScan::Empty), idle));
    }

    #[test]
    fn m49g_client_restart_retires_old_review_but_a_new_run_can_finish_once() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let old = request_fixture();
        let idle = Some(Launch::Other);
        let game = Some(Launch::Game);
        let replacement = (OWNER.0, OWNER.1 + 1);
        let fresh_reaper = (REAPER.0, REAPER.1 + 2);
        let fresh_game = (GAME.0, GAME.1 + 1);

        let mut old_watch = Watch::default();
        let mut old_trace = ReviewTrace::default();
        assert_eq!(old_watch.sample(at(0), game), Action::Started);
        old_trace.observe(game, Some(REAPER), true);
        assert_eq!(old_trace.scope(Some(old)), old.candidate(REAPER));

        // The same PID with a new birth is neither the old owner nor a
        // shutdown grant. The ordinary watch can still observe the game.
        old_trace.observe(game, Some(REAPER), false);
        assert!(old_trace.scope(Some(old)).is_none());
        assert_eq!(old_watch.sample(at(1), game), Action::Wait);
        assert_eq!(old_watch.sample(at(2), None), Action::Wait);
        assert_eq!(old_watch.sample(at(3), idle), Action::Wait);
        assert_eq!(old_watch.sample(at(5), idle), Action::Finished);
        assert!(old_watch.confirm_finished(at(5), None, idle));
        assert!(!may_close(idle, Some(old.client), Some(replacement)));
        old_trace.observe(game, Some(REAPER), true);
        assert!(old_trace.scope(Some(old)).is_none());

        let new = ReviewRequest { launch: old.launch + 1, client: replacement, ..old };
        let mut watch = Watch::default();
        let mut trace = ReviewTrace::default();
        let mut window = ReviewWindow::new();
        assert_eq!(watch.sample(at(6), game), Action::Started);
        trace.observe(game, Some(fresh_reaper), true);
        let run = trace.scope(Some(new)).unwrap();
        window.sample(run, WindowSample::Matched(fresh_game, 7u8));
        assert_eq!(watch.sample(at(7), idle), Action::Wait);
        trace.observe(idle, None, true);
        assert_eq!(watch.sample(at(9), idle), Action::Finished);
        assert!(watch.confirm_finished(at(9), Some(ReviewScan::Empty), idle));
        assert_eq!(trace.scope(Some(new)), Some(run));

        let outcome = |terminal| FollowOutcome {
            idle_client: Some(IdleClient(replacement)),
            run: Some(run),
            terminal,
        };
        let terminal = window.terminal(run, |pin, expected| {
            assert_eq!((*pin, expected), (7, run));
            Some(true)
        });
        assert_eq!(outcome(terminal).review_owner(Some(new), |owner| owner == replacement), Some(replacement));
        let replay = window.terminal(run, |_, _| panic!("old terminal proof was already consumed"));
        assert_eq!(outcome(replay).review_owner(Some(new), |_| panic!("duplicate review")), None);
    }
}
