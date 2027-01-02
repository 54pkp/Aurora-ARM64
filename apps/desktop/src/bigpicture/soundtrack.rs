//! Account-scoped local soundtrack transport. UI methods use only actor/manifest memory.
//! An accepted request is not playback evidence; only the worker's current readback is visible.
use crate::app::SteamApp;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod transport;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Transport {
    Pause,
    Resume,
    Next,
    Previous,
    Stop,
    Seek(u64),
    // Both QAM seek inputs retain the exact playback token and presented duration.
    QamScrub { target_ms: u64, duration_ms: u64, token: u64 },
    Player(SettingChange),
}

impl Transport {
    fn seek_ms(self) -> Option<u64> {
        match self {
            Self::Seek(target_ms) | Self::QamScrub { target_ms, .. } => Some(target_ms),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) enum RepeatMode { #[default] Off, All, One }
impl RepeatMode {
    pub(crate) fn next(self, album: bool) -> Self {
        match self { Self::Off if album => Self::All, Self::Off | Self::All => Self::One, Self::One => Self::Off }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct PlayerMix {
    pub volume: Option<u8>,
    pub muted: Option<bool>,
}
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct PlayerSettings {
    pub mix: PlayerMix,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub album: bool,
    pub can_shuffle: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettingChange {
    Volume { from: u8, to: u8 }, Mute { from: bool }, Repeat { from: RepeatMode }, Shuffle { from: bool },
}
impl SettingChange {
    pub(super) fn admits(self, state: PlayerSettings) -> bool {
        match self {
            Self::Volume { from, to } => state.mix.volume == Some(from) && to <= 100 && from != to,
            Self::Mute { from } => state.mix.muted == Some(from),
            Self::Repeat { from } => state.repeat == from && (state.album || from != RepeatMode::All),
            Self::Shuffle { from } => state.can_shuffle && state.album && state.shuffle == from,
        }
    }
    fn reached(self, state: PlayerSettings) -> bool {
        match self {
            Self::Volume { to, .. } => state.mix.volume == Some(to),
            Self::Mute { from } => state.mix.muted == Some(!from),
            Self::Repeat { from } => state.repeat == from.next(state.album),
            Self::Shuffle { from } => state.can_shuffle && state.shuffle != from,
        }
    }
}

// Immutable playlist indices; only an explicit album intent may auto-advance to a different entry.
#[cfg(any(target_os = "linux", test))]
struct PlaybackPlan { order: Vec<usize>, repeat: RepeatMode, shuffle: bool }
#[cfg(any(target_os = "linux", test))]
impl PlaybackPlan {
    fn new(count: usize) -> Self { Self { order: (0..count).collect(), repeat: RepeatMode::Off, shuffle: false } }
    fn rank(&self, index: usize) -> Option<usize> { self.order.iter().position(|&entry| entry == index) }
    fn set_shuffle(&mut self, current: usize, enabled: bool, key: impl Fn(usize)->u64) {
        if enabled == self.shuffle || self.rank(current).is_none() { return; }
        if enabled { self.order.sort_by_cached_key(|&idx| (idx != current, key(idx), idx)); }
        else { self.order.sort_unstable(); }
        self.shuffle = enabled;
    }
    fn skip_target(&self, intent: PlaybackIntent, index: usize, action: Transport) -> Option<usize> {
        self.skip_target_at_rank(intent, self.rank(index)?, action)
    }

    fn skip_availability(&self, intent: PlaybackIntent, index: usize) -> Option<(bool, bool)> {
        let rank = self.rank(index)?;
        Some((
            self.skip_target_at_rank(intent, rank, Transport::Next).is_some(),
            self.skip_target_at_rank(intent, rank, Transport::Previous).is_some(),
        ))
    }

    // Manual transport does not use Repeat One's automatic EOF behavior.
    fn skip_target_at_rank(&self, intent: PlaybackIntent, rank: usize, action: Transport) -> Option<usize> {
        let count = self.order.len();
        let wrap = intent == PlaybackIntent::Album && self.repeat == RepeatMode::All && count > 1;
        let target = match action {
            Transport::Next => rank.checked_add(1).filter(|&next| next < count)
                .or_else(|| wrap.then_some(0)),
            Transport::Previous => rank.checked_sub(1)
                .or_else(|| wrap.then(|| count - 1)),
            _ => None,
        }?;
        self.order.get(target).copied()
    }

    fn after(&self, intent: PlaybackIntent, index: usize) -> Option<usize> {
        let rank = self.rank(index)?;
        if self.repeat == RepeatMode::One { return Some(index); }
        let next = intent.after_eof(rank, self.order.len()).or_else(||
            (intent == PlaybackIntent::Album && self.repeat == RepeatMode::All).then_some(0))?;
        self.order.get(next).copied()
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NaturalEofAction {
    Stop,
    DeferSkip,
    Advance { start_paused: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlaybackIntent {
    Single,
    Album,
}
impl PlaybackIntent {
    #[cfg(any(target_os = "linux", test))]
    fn after_eof(self, index: usize, len: usize) -> Option<usize> {
        let next = index.checked_add(1)?;
        (self == Self::Album && next < len).then_some(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub app_id: u32,
    pub title: String,
    pub paused: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub generation: u64,
}

// The QAM Snapshot remains a stable transport/identity witness. Position
// readback is a separate, short-lived observation; it cannot change QAM equality.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct ClockStamp {mono:Instant,boot:Option<Duration>}
impl From<Instant> for ClockStamp {
    fn from(mono:Instant)->Self{Self{mono,boot:None}}
}
impl ClockStamp {
    fn now()->Self{
        #[cfg(target_os="linux")]
        let boot={
            let mut raw=libc::timespec{tv_sec:0,tv_nsec:0};
            (unsafe{libc::clock_gettime(libc::CLOCK_BOOTTIME,&mut raw)}==0
                && raw.tv_sec>=0 && (0..1_000_000_000).contains(&raw.tv_nsec))
                .then(||Duration::new(raw.tv_sec as u64,raw.tv_nsec as u32))
        };
        #[cfg(not(target_os="linux"))]
        let boot=None;
        Self{mono:Instant::now(),boot}
    }
    fn fresh_since(self,old:Self)->bool{
        self.within(old, FRESH)
    }
    fn within(self, old: Self, budget: Duration) -> bool {
        self.mono.checked_duration_since(old.mono).is_some_and(|age| age <= budget)
            && match (self.boot,old.boot){
                (Some(now),Some(old))=>now.checked_sub(old).is_some_and(|age| age <= budget),
                (None,None)=>true,_=>false,
            }
    }
    #[cfg(any(target_os = "linux", test))]
    fn not_before(self, old: Self) -> bool {
        self.mono >= old.mono
            && match (self.boot, old.boot) {
                (Some(now), Some(old)) => now >= old,
                (None, None) => true,
                _ => false,
            }
    }
    #[cfg(any(target_os = "linux", test))]
    fn after(self, old: Self) -> bool {
        self.mono > old.mono
            && match (self.boot, old.boot) {
                (Some(now), Some(old)) => now >= old,
                (None, None) => true,
                _ => false,
            }
    }
    #[cfg(test)]
    fn plus(self, delta: Duration) -> Self {
        Self {
            mono: self.mono + delta,
            boot: self.boot.map(|boot| boot + delta),
        }
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct ClockValues {position_ms:Option<u64>,duration_ms:Option<u64>,seekable:bool}
impl ClockValues {
    fn new(position_ms:Option<u64>,duration_ms:Option<u64>,seekable:bool)->Self{
        let duration_ms=duration_ms.filter(|&ms|ms>0);
        let position_ms=position_ms.filter(|&ms|duration_ms.is_none_or(|duration|ms<=duration));
        Self{position_ms,duration_ms,seekable:seekable&&position_ms.is_some()&&duration_ms.is_some()}
    }
    fn admits(self,target:u64)->bool{
        self.seekable&&self.duration_ms.is_some_and(|duration|target<duration)
    }
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub(crate) struct TrackClockView {
    pub generation:u64,
    pub position_ms:Option<u64>,
    pub duration_ms:Option<u64>,
    pub seekable:bool,
    root:PathBuf,
    relative:PathBuf,
    seen:ClockStamp,
}
impl TrackClockView {
    #[cfg(test)]
    pub(super) fn synthetic_for_test(generation: u64) -> Self {
        Self {
            generation,
            position_ms: Some(15_000),
            duration_ms: Some(180_000),
            seekable: true,
            root: PathBuf::from("synthetic"),
            relative: PathBuf::from("01.flac"),
            seen: ClockStamp::now(),
        }
    }

    pub(crate) fn matches_track(&self,root:&Path,path:&Path)->bool{
        self.root.as_path()==root&&path.strip_prefix(root).ok()==Some(self.relative.as_path())
    }
    fn values(&self)->ClockValues {
        ClockValues::new(self.position_ms,self.duration_ms,self.seekable)
    }
    pub(super) fn qam_scrub(&self, token: u64, fraction: f64) -> Option<Transport> {
        let duration_ms = self.duration_ms.filter(|&ms| ms > 1)?;
        if !self.seekable || !(0.0..=1.0).contains(&fraction) {
            return None;
        }
        let end = duration_ms - 1;
        let target_ms = ((fraction * end as f64).round() as u64).min(end);
        Some(Transport::QamScrub { target_ms, duration_ms, token })
    }

    pub(super) fn qam_seek_step(&self, token: u64, delta: i32) -> Option<Transport> {
        if delta == 0 {
            return None;
        }
        Some(Transport::QamScrub {
            target_ms: self.seek_target(delta > 0)?,
            duration_ms: self.duration_ms?,
            token,
        })
    }

    pub(crate) fn seek_target(&self,forward:bool)->Option<u64>{
        let position=self.position_ms?;
        let end=self.duration_ms?.checked_sub(1)?;
        let target=if forward{position.saturating_add(10_000).min(end)}else{position.saturating_sub(10_000)};
        ((if forward{target>position}else{target<position})&&self.values().admits(target)).then_some(target)
    }
}

// The standalone detail page observes state and timing from one actor lock.
// Waiting is focus-only: it exposes neither actionable state nor old timing.
pub(super) enum DetailReadback {
    Ready(Snapshot, TrackClockView, Option<PlayerSettings>),
    Awaiting(Transport),
    // Current grant/generation reported absent output; never a timing or action witness.
    OutputAbsent(u64),
}

impl Snapshot {
    pub(super) fn allows_detail_control(&self, action: Transport) -> bool {
        matches!(action, Transport::Previous | Transport::Pause | Transport::Resume | Transport::Next)
            && admitted(self, self.generation, action)
    }
}

impl DetailReadback {
    // A ready control belongs to the exact painted actor receipt, not just
    // a row or track number. Waiting never carries actionable state.
    pub(super) fn confirms_detail_control(&self, shown: &Snapshot, action: Transport) -> bool {
        matches!(self, Self::Ready(current, _, _) if current == shown && current.allows_detail_control(action))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Grant {
    owner: u64,
    epoch: u64,
    catalog_turn: u64,
    app_id: u32,
    root: PathBuf,
    installed: (u64, Option<u64>, Option<u64>),
}

fn permitted_row(row: &model::InstalledGame, app_id: u32, root: &Path) -> bool {
    if row.app_id != app_id
        || row.state != model::InstallState::Installed
        || !row.library.is_absolute()
        || !root.is_absolute()
        || !local::soundtrack::is_valid_music_dir_path(root)
    {
        return false;
    }
    let Some(leaf) = root.file_name() else {
        return false;
    };
    let apps = row.library.join("steamapps");
    root == apps.join("music").join(leaf)
        && (row.install_dir == root || row.install_dir == apps.join("common").join(leaf))
}

fn grant(app: &SteamApp, id: u32, root: &Path) -> Option<Grant> {
    let state = &app.state;
    let owner = super::signed_recording_owner(app)?;
    if !state.has_current_catalog_license(id)
        || !state
            .apps
            .as_ref()?
            .get(&id)
            .is_some_and(|a| a.app_id == id && local::is_music_kind(&a.kind))
    {
        return None;
    }
    let mut rows = app.local.games.iter();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut rows = rows.chain(app.local.installations.iter());
    let row = rows.find(|row| {
        permitted_row(row, id, root) && app.local.libraries.contains(&row.library)
    })?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if app.local.incomplete_scans.contains(&row.library) {
        return None;
    }
    Some(Grant {
        owner,
        epoch: state.launch_epoch,
        catalog_turn: state.current_catalog_license.as_ref()?.turn,
        app_id: id,
        root: root.to_owned(),
        installed: (row.size_on_disk, row.last_updated, row.last_update_bytes),
    })
}

struct Active {
    grant: Grant,
    grant_seen_at: ClockStamp,
    token: u64,
    view: Option<(Snapshot, ClockStamp)>,
    clock: Option<TrackClockView>,
    settings: Option<(u64, PlayerSettings, ClockStamp)>,
    output_unknown: Option<(u64, ClockStamp)>,
    latest_generation:Option<u64>,
    latest_seen:Option<ClockStamp>,
    // Ending or positively replacing a player closes its readback generation
    // before a successor has anything to report.
    #[cfg(any(target_os = "linux", test))]
    closed_generation: Option<u64>,
    // Sticky only for the exact retired generation: a duplicate EOF decision
    // cannot turn a carried Pause (or a stale-Pause stop) into audible start.
    #[cfg(any(target_os = "linux", test))]
    eof_pause: Option<(u64, NaturalEofAction)>,
    pending: Option<PendingTransport>,
    rejected_toggle: Option<PendingTransport>,
    // A rejected IPC request or an unchanged short-track position must
    // not release the wait early. This evidence belongs to one exact ticket.
    seek_basis: Option<(PendingTransport, u64)>,
    // A manual skip rejected before any player replacement. Only a new
    // positive readback from that same generation can release its wait.
    #[cfg(any(target_os = "linux", test))]
    rejected_skip: Option<(PendingTransport, ClockStamp)>,
    #[cfg(target_os = "linux")]
    child: Option<transport::Revoker>,
}
impl Active {
    fn new(grant: Grant, token: u64) -> Self {
        Self {
            grant,
            grant_seen_at: ClockStamp::now(),
            token,
            view: None,
            settings:None,output_unknown:None,
            clock:None,latest_generation:None,latest_seen:None,
            #[cfg(any(target_os = "linux", test))]
            closed_generation: None,
            #[cfg(any(target_os = "linux", test))]
            eof_pause: None,
            pending: None,
            rejected_toggle: None,
            seek_basis: None,
            #[cfg(any(target_os = "linux", test))]
            rejected_skip: None,
            #[cfg(target_os = "linux")]
            child: None,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn album_end_is_current(&self, token: u64, grant: &Grant, now: ClockStamp) -> bool {
        self.token == token
            && &self.grant == grant
            && self.pending.is_none()
            && now.fresh_since(self.grant_seen_at)
    }

    // Never let an EOF race an admitted manual transport action or an old login,
    // catalogue/install grant, or worker. Clear the previous readback before
    // any filesystem check or replacement player can publish a new generation.
    #[cfg(any(target_os = "linux", test))]
    fn claim_album_end(&mut self, token: u64, grant: &Grant, now: ClockStamp) -> bool {
        if !self.album_end_is_current(token, grant, now) {
            return false;
        }
        if let Some(generation) = self.latest_generation {
            self.close_readback(generation);
        } else {
            self.settings = None;
            self.output_unknown = None;
            self.view = None;
            self.clock = None;
        }
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn retire_ticket(&mut self, token: u64, grant: &Grant, ticket: PendingTransport) -> bool {
        if self.token != token || &self.grant != grant || self.pending != Some(ticket) {
            return false;
        }
        self.retire_pending();
        // A terminal seek RPC has authenticated EOF, not a new position.
        // Retire its witnessed generation under this same lock; otherwise
        // between cmd() and update() UI may admit another old-track press.
        if ticket.started_at.is_some() && ticket.action.seek_ms().is_some() {
            self.close_readback(ticket.generation);
        }
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn retire_started_for_eof(&mut self, token: u64, grant: &Grant, generation: u64) -> bool {
        if self.token == token
            && &self.grant == grant
            && self.pending.is_some_and(|p| {
                p.generation == generation
                    && p.started_at.is_some()
                    && (p.action.seek_ms().is_some() || matches!(p.action, Transport::Player(_)))
            })
        {
            self.retire_pending();
            true
        } else {
            false
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn take_unstarted_plan_change_for_eof(
        &mut self,
        token: u64,
        grant: &Grant,
        generation: u64,
        now: ClockStamp,
    ) -> Option<SettingChange> {
        if self.token != token
            || &self.grant != grant
            || self.latest_generation != Some(generation)
            || self.closed_generation == Some(generation)
            || !now.fresh_since(self.grant_seen_at)
        {
            return None;
        }
        let pending = self.pending?;
        let Transport::Player(change) = pending.action else {
            return None;
        };
        if !matches!(change, SettingChange::Repeat { .. } | SettingChange::Shuffle { .. })
            || pending.generation != generation
            || pending.started_at.is_some()
        {
            return None;
        }
        if !now.fresh_since(pending.queued_at)
            || !self.admits_seek(generation, pending.action, now)
            || !self.view.as_ref().is_some_and(|(v, seen)| {
                now.fresh_since(*seen) && admitted(v, generation, pending.action)
            })
        {
            return None;
        }
        self.retire_pending();
        Some(change)
    }

    #[cfg(any(target_os = "linux", test))]
    fn note_output_unknown(
        &mut self,
        token: u64,
        grant: &Grant,
        generation: u64,
        seen: ClockStamp,
    ) -> bool {
        if self.token != token
            || &self.grant != grant
            || self.latest_generation != Some(generation)
            || self.closed_generation == Some(generation)
        {
            return false;
        }
        self.output_unknown = Some((generation, seen));
        true
    }

    fn output_unconfirmed_at(&self, now: ClockStamp) -> bool {
        self.view.is_none()
            && self.output_unknown.is_some_and(|(g, at)| {
                self.latest_generation == Some(g) && now.fresh_since(at)
            })
    }

    fn admits_stop_while_output_unknown(&self, generation: u64, now: ClockStamp) -> bool {
        generation != 0
            && self.latest_generation == Some(generation)
            && self.output_unconfirmed_at(now)
    }

    fn admits_transport(&mut self, generation: u64, action: Transport, stamp: ClockStamp) -> bool {
        self.published_view_at(stamp).is_some_and(|read| admitted(read, generation, action))
            || (action == Transport::Stop && self.admits_stop_while_output_unknown(generation, stamp))
    }

    #[cfg(any(target_os = "linux", test))]
    fn claim_paused_seek_reload(
        &mut self,
        token: u64,
        grant: &Grant,
        generation: u64,
        ticket: Option<PendingTransport>,
        now: ClockStamp,
    ) -> bool {
        if self.token != token
            || &self.grant != grant
            || self.latest_generation != Some(generation)
            || !now.fresh_since(self.grant_seen_at)
        {
            return false;
        }
        let allowed = match (ticket, self.pending) {
            (Some(expected), Some(current)) => {
                current == expected
                    && current.generation == generation
                    && current.started_at.is_some()
            }
            (None, Some(current)) => {
                current.generation == generation
                    && current.started_at.is_some()
                    && current.action.seek_ms().is_some()
            }
            (None, None) => true,
            (Some(_), None) => false,
        };
        if !allowed {
            return false;
        }
        self.retire_pending();
        self.close_readback(generation);
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn close_readback(&mut self, generation: u64) -> bool {
        if self.latest_generation != Some(generation) {
            return false;
        }
        self.closed_generation = Some(generation);
        self.settings = None;
        self.output_unknown = None;
        self.view = None;
        self.clock = None;
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn defer_album_end_for_skip(
        &mut self,
        token: u64,
        grant: &Grant,
        generation: u64,
        stamp: ClockStamp,
    ) -> bool {
        // A retiring player must never clear a replacement session.
        if self.token != token || self.latest_generation.is_some_and(|g|g!=generation) {
            return false;
        }
        if &self.grant == grant {
            self.retire_expired_queue(stamp, Some(generation));
        }
        let defer = &self.grant == grant
            && stamp.fresh_since(self.grant_seen_at)
            && self.pending.is_some_and(|p| {
                p.generation == generation
                    && p.started_at.is_none()
                    && matches!(p.action, Transport::Next | Transport::Previous)
                    && stamp.fresh_since(p.queued_at)
                    && self.view.as_ref().is_some_and(|(v, seen)| {
                        stamp.fresh_since(*seen) && admitted(v, generation, p.action)
                    })
            });
        if !defer {
            // A queued seek is scoped to the ended generation, and never
            // becomes a seek on its successor. Natural EOF won before the
            // worker consumed this command: retire it, rather than letting
            // an unexecutable ticket prevent the existing album intent.
            // A queued manual skip (above) retains its original ticket.
            // Natural EOF Pause is arbitrated before this method; no queued
            // control is ever retargeted as a write to the next generation.
            if &self.grant == grant
                && self.latest_generation == Some(generation)
                && self.closed_generation != Some(generation)
                && stamp.fresh_since(self.grant_seen_at)
                && self.pending.is_some_and(|p| p.generation == generation
                    && p.started_at.is_none() && p.action.seek_ms().is_some())
            {
                self.retire_pending();
            }
            // Close admission for the ended track under the same lock, before
            // advance rechecks the grant. No new command can enter the gap.
            if !self.close_readback(generation) {
                self.view = None;
                self.clock = None;
            }
        }
        defer
    }

    #[cfg(any(target_os = "linux", test))]
    fn arbitrate_natural_eof(
        &mut self, token: u64, grant: &Grant, generation: u64, now: ClockStamp,
    ) -> (NaturalEofAction, Option<SettingChange>) {
        if self.token != token || &self.grant != grant
            || self.latest_generation != Some(generation)
            || !now.fresh_since(self.grant_seen_at)
        {
            return (NaturalEofAction::Stop, None);
        }
        if self.closed_generation == Some(generation) {
            // A previously authenticated terminal seek already closed this
            // exact generation. Do not re-open it or consume any new press.
            let action = self.eof_pause.filter(|(ended, _)| *ended == generation)
                .map(|(_, action)| action).unwrap_or(NaturalEofAction::Advance { start_paused: false });
            return (action, None);
        }
        if let Some((ticket, rejected_at)) = self.rejected_skip
            && ticket.generation == generation
            && now.fresh_since(rejected_at)
            && now.fresh_since(self.grant_seen_at)
        {
            // retire_ticket checks the exact pending press.
            self.retire_ticket(token, grant, ticket);
        }
        self.retire_started_for_eof(token, grant, generation);
        let plan_change = self.take_unstarted_plan_change_for_eof(token, grant, generation, now);
        let mut start_paused = false;
        if let Some(ticket) = self.pending.filter(|p| p.action == Transport::Pause) {
            // An authenticated EOF makes a write to this peer obsolete, even
            // when Pause already reached the worker but has no confirming
            // readback. Preserve fresh, exact intent as the successor's
            // startup mode, never as a successful old-peer write.
            let current = ticket.generation == generation
                && now.fresh_since(ticket.queued_at)
                && ticket.started_at.is_none_or(|started| now.fresh_since(started))
                && self.view.as_ref().is_some_and(|(view, seen)| {
                    now.fresh_since(*seen) && admitted(view, generation, ticket.action)
                });
            if !current {
                // A still-pending but stale/ambiguous Pause is not authority
                // to carry a control across generations OR to start audibly.
                self.eof_pause = Some((generation, NaturalEofAction::Stop));
                self.close_readback(generation);
                return (NaturalEofAction::Stop, None);
            }
            self.retire_pending();
            start_paused = true;
            self.eof_pause = Some((generation, NaturalEofAction::Advance { start_paused: true }));
        }
        let defer = self.defer_album_end_for_skip(token, grant, generation, now);
        if defer {
            (NaturalEofAction::DeferSkip, plan_change)
        } else {
            (NaturalEofAction::Advance { start_paused }, plan_change)
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn claim_natural_eof(
        &mut self, token: u64, grant: &Grant, generation: u64, start_paused: bool, now: ClockStamp,
    ) -> bool {
        let action = self.eof_pause.filter(|(ended, _)| *ended == generation)
            .map(|(_, action)| action).unwrap_or(NaturalEofAction::Advance { start_paused: false });
        self.latest_generation == Some(generation)
            && self.closed_generation == Some(generation)
            && action == (NaturalEofAction::Advance { start_paused })
            && self.claim_album_end(token, grant, now)
    }

    fn settle_pending(&mut self, stamp: ClockStamp) -> bool {
        let Some(pending) = self.pending else {
            return true;
        };
        #[cfg(any(target_os = "linux", test))]
        if self.rejected_skip.is_some() {
            return false;
        }
        let Some((view, seen)) = self.view.as_ref() else {
            return false;
        };
        if self.clock.as_ref().is_some_and(|clock| !stamp.fresh_since(clock.seen))
            || !stamp.fresh_since(*seen)
        {
            return false;
        }
        let settled = (self.rejected_toggle != Some(pending) && pending.is_confirmed(view, seen.mono))
            || pending.has_post_deadline_toggle_readback(view, seen.mono)
            || self.clock.as_ref().is_some_and(|clock| {
                let origin = self.seek_basis
                    .filter(|(ticket, _)| *ticket == pending)
                    .map(|(_, origin)| origin);
                pending.has_seek_readback(clock, origin)
            })
            || self.settings.is_some_and(|(g, settings, receipt)| {
                pending.has_player_readback(g, settings, receipt, stamp)
            });
        if settled {
            self.retire_pending();
        }
        settled
    }

    // The internal view is the worker's admission proof. Do not publish it
    // while a different track/player or pause state is awaiting readback.
    #[cfg(test)]
    fn published_view(&mut self, now: impl Into<ClockStamp>) -> Option<&Snapshot> {
        self.published_view_at(now.into())
    }
    fn published_view_at(&mut self, stamp:ClockStamp) -> Option<&Snapshot> {
        self.retire_expired_queue(stamp, None);
        if !self.settle_pending(stamp) {
            return None;
        }
        let (view, seen) = self.view.as_ref()?;
        // The legacy monotonic Instant excludes suspend on Linux. Do not
        // expose a pre-wake transport witness before the worker reads anew.
        if self.clock.as_ref().is_some_and(|clock|!stamp.fresh_since(clock.seen))
            || !stamp.fresh_since(*seen) {
            return None;
        }
        Some(view)
    }

    fn clock_view(&mut self,now:ClockStamp)->Option<&TrackClockView>{
        let generation=self.published_view_at(now)?.generation;
        self.clock.as_ref().filter(|clock|clock.generation==generation&&now.fresh_since(clock.seen))
    }
    fn detail_view(
        &mut self,
        app_id: u32,
        root: &Path,
        contains: impl Fn(&TrackClockView) -> bool,
        now: ClockStamp,
    ) -> Option<DetailReadback> {
        if self.grant.app_id != app_id {
            return None;
        }
        let snapshot = self.published_view_at(now).cloned();
        if let Some(clock) = self.clock.as_ref() {
            if !now.fresh_since(clock.seen) || !contains(clock) {
                return None;
            }
            if let Some(snapshot) = snapshot {
                let settings = self.settings.and_then(|(g, settings, seen)| {
                    (g == clock.generation && seen == clock.seen && now.fresh_since(seen))
                        .then_some(settings)
                });
                return (snapshot.generation == clock.generation)
                    .then(|| DetailReadback::Ready(snapshot, clock.clone(), settings));
            }
            let pending = self.pending?;
            // The detail page sees an inert seek placeholder, not the QAM touch witness.
            let action = pending.action.seek_ms().map_or(pending.action, Transport::Seek);
            return (pending.generation == clock.generation
                && matches!(action, Transport::Previous | Transport::Pause | Transport::Resume
                    | Transport::Next | Transport::Seek(_) | Transport::Player(_)))
                .then_some(DetailReadback::Awaiting(action));
        }
        if snapshot.is_some()
            || self.grant.root.as_path() != root
            || !now.fresh_since(self.grant_seen_at)
        {
            return None;
        }
        #[cfg(any(target_os = "linux", test))]
        if self.output_unconfirmed_at(now) {
            return self.latest_generation.filter(|g| *g != 0 && self.closed_generation != Some(*g))
                .map(DetailReadback::OutputAbsent);
        }
        #[cfg(any(target_os = "linux", test))]
        if self.rejected_skip.is_some() {
            return None;
        }
        let pending = self.pending?;
        let started = pending.started_at?;
        (pending.generation != 0
            && self.latest_generation.is_some_and(|g| g >= pending.generation)
            && matches!(pending.action, Transport::Next | Transport::Previous)
            && now.within(started, Duration::from_secs(4)))
            .then_some(DetailReadback::Awaiting(pending.action))
    }

    fn admits_seek(&self,generation:u64,action:Transport,now:ClockStamp)->bool{
        match action{
            Transport::Player(change) => self.settings.is_some_and(|(g,settings,seen)| g == generation && now.fresh_since(seen) && change.admits(settings)),
            Transport::Seek(target) | Transport::QamScrub { target_ms: target, .. } =>
                self.clock.as_ref().is_some_and(|clock| {
                    clock.generation == generation && now.fresh_since(clock.seen)
                        && clock.values().admits(target)
                        && match action {
                            // Position may advance. Duration and the presenting actor must not change.
                            Transport::QamScrub { duration_ms, token, .. } =>
                                self.token == token && clock.duration_ms == Some(duration_ms),
                            _ => true,
                        }
                }),
            _=>true,
        }
    }

    fn retire_pending(&mut self) {
        self.pending = None;
        self.rejected_toggle = None;
        self.seek_basis = None;
        #[cfg(any(target_os = "linux", test))]
        { self.rejected_skip = None; }
    }

    fn retire_expired_queue(&mut self, stamp: ClockStamp, generation: Option<u64>) {
        if self.pending.is_some_and(|p| p.started_at.is_none()
            && generation.is_none_or(|g| g == p.generation) && !stamp.fresh_since(p.queued_at))
        {
            self.retire_pending();
        }
    }

    #[cfg(test)]
    fn begin_pending(&mut self, generation: u64, action: Transport, now: impl Into<ClockStamp>) -> bool {
        self.begin_pending_at(generation, action, now.into())
    }

    #[cfg(test)]
    fn begin_pending_at(&mut self, generation: u64, action: Transport, stamp: ClockStamp) -> bool {
        self.pending.filter(|p| p.generation == generation && p.action == action)
            .and_then(|ticket| self.consume_pending(ticket, stamp)).is_some()
    }

    #[cfg(any(target_os = "linux", test))]
    fn consume_pending(&mut self, ticket: PendingTransport, stamp: ClockStamp) -> Option<PendingTransport> {
        // Match the exact enqueued press, not just a repeat of the same action
        // on the same track after the original was retired.
        if self.pending != Some(ticket) || ticket.started_at.is_some() {
            return None;
        }
        if !stamp.fresh_since(ticket.queued_at)
            || !self.admits_seek(ticket.generation, ticket.action, stamp)
            || !self.view.as_ref().is_some_and(|(v, seen)| {
                stamp.fresh_since(*seen) && admitted(v, ticket.generation, ticket.action)
            })
        {
            self.retire_pending();
            return None;
        }
        let started = PendingTransport { started_at: Some(stamp), ..ticket };
        self.pending = Some(started);
        self.rejected_toggle = None;
        self.seek_basis = None;
        Some(started)
    }

    #[cfg(any(target_os = "linux", test))]
    fn transport_write_current(&mut self, token: u64, grant: &Grant, ticket: PendingTransport, now: ClockStamp) -> bool {
        if self.token != token || &self.grant != grant || self.pending != Some(ticket) {
            return false;
        }
        if !now.fresh_since(ticket.queued_at) {
            if now.mono >= ticket.queued_at.mono { self.retire_pending(); }
            return false;
        }
        ticket.started_at.is_some_and(|start| now.fresh_since(start))
            && self.latest_generation == Some(ticket.generation)
            && self.closed_generation != Some(ticket.generation)
            && now.fresh_since(self.grant_seen_at)
    }

    #[cfg(any(target_os = "linux", test))]
    fn reject_toggle(&mut self, token: u64, grant: &Grant, ticket: PendingTransport, now: ClockStamp) -> bool {
        if self.token != token || &self.grant != grant || self.pending != Some(ticket)
            || !matches!(ticket.action, Transport::Pause | Transport::Resume)
            || self.latest_generation != Some(ticket.generation)
            || self.closed_generation == Some(ticket.generation)
            || !ticket.started_at.is_some_and(|started| now.not_before(started))
            || !now.fresh_since(self.grant_seen_at)
        {
            return false;
        }
        self.rejected_toggle = Some(ticket);
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn seek_ticket_current(&self, token: u64, grant: &Grant, ticket: PendingTransport) -> bool {
        self.token == token
            && &self.grant == grant
            && self.pending == Some(ticket)
            && ticket.started_at.is_some()
            && self.latest_generation == Some(ticket.generation)
            && self.closed_generation != Some(ticket.generation)
            && ticket.action.seek_ms().is_some()
    }

    #[cfg(any(target_os = "linux", test))]
    fn seek_preflight_current(
        &mut self, token: u64, grant: &Grant, ticket: PendingTransport,
        values: ClockValues, now: ClockStamp,
    ) -> bool {
        let Some(target) = ticket.action.seek_ms() else { return false; };
        // The private peer's property round trips can outlive this exact
        // press or change its timeline. Never renew the original deadline.
        self.transport_write_current(token, grant, ticket, now)
            && self.seek_ticket_current(token, grant, ticket)
            && self.admits_seek(ticket.generation, ticket.action, now)
            && self.clock.as_ref().is_some_and(|clock| clock.duration_ms == values.duration_ms)
            && values.admits(target)
    }

    #[cfg(any(target_os = "linux", test))]
    fn note_seek_accepted(&mut self, token: u64, grant: &Grant, ticket: PendingTransport, origin: u64) {
        if self.seek_ticket_current(token, grant, ticket) {
            self.seek_basis = Some((ticket, origin));
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn skip_ticket_current(&self, token: u64, grant: &Grant, ticket: PendingTransport, now: ClockStamp) -> bool {
        self.token == token && &self.grant == grant
            && self.pending == Some(ticket) && self.rejected_skip.is_none()
            && matches!(ticket.action, Transport::Next | Transport::Previous)
            && ticket.started_at.is_some_and(|started| now.not_before(started))
            && now.fresh_since(self.grant_seen_at)
    }

    #[cfg(any(target_os = "linux", test))]
    fn skip_preflight_current(&self, token: u64, grant: &Grant, ticket: PendingTransport, now: ClockStamp) -> bool {
        self.skip_ticket_current(token, grant, ticket, now)
            && now.fresh_since(ticket.queued_at)
    }

    #[cfg(target_os = "linux")]
    fn skip_startup_current(&self, token: u64, grant: &Grant, ticket: PendingTransport, now: ClockStamp) -> bool {
        self.skip_ticket_current(token, grant, ticket, now)
            && ticket.started_at.is_some_and(|start| {
                // A slow cold start is allowed, but suspension does not extend it.
                let elapsed = now.mono.checked_duration_since(start.mono);
                elapsed.is_some_and(|elapsed| {
                    now.within(start, (elapsed + FRESH).min(Duration::from_secs(4)))
                })
            })
    }

    #[cfg(any(target_os = "linux", test))]
    fn reject_skip_preflight(&mut self, token: u64, grant: &Grant, ticket: PendingTransport, now: ClockStamp) -> bool {
        // This is a refusal, not a confirmation or a new command. It may
        // happen after the queued deadline, but never under an expired grant.
        if !self.skip_ticket_current(token, grant, ticket, now) {
            return false;
        }
        self.view = None;
        self.clock=None;
        self.rejected_skip = Some((ticket, now));
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn worker_readback(&mut self, token: u64, grant: &Grant, view: Option<Snapshot>, stamp: ClockStamp) -> bool {
        if self.token != token || &self.grant != grant
            || self.latest_seen.is_some_and(|old| !stamp.not_before(old))
            || view.as_ref().is_some_and(|v|v.app_id!=grant.app_id||v.generation==0
                ||self.latest_generation.is_some_and(|old|v.generation<old)
                ||self.closed_generation.is_some_and(|old|v.generation<=old)) {
            return false;
        }
        self.retire_expired_queue(stamp, None);
        self.settings = None;
        self.output_unknown = None;
        if let Some((ticket, rejected_at)) = self.rejected_skip {
            if self.pending != Some(ticket)
                || !stamp.fresh_since(self.grant_seen_at)
            {
                return false;
            }
            // No timeout, old cached snapshot or absent readback releases
            // the failed skip. The old player must prove its own current state.
            if !view.as_ref().is_some_and(|v| v.app_id == grant.app_id
                && v.generation == ticket.generation && stamp.after(rejected_at))
            {
                self.view = None;
                self.clock=None;
                return true;
            }
            self.retire_pending();
        }
        if let Some(view)=view.as_ref(){self.latest_generation=Some(view.generation);}
        self.latest_seen=Some(stamp);
        self.clock=None;
        self.view = view.map(|view| (view, stamp));
        self.settle_pending(stamp);
        true
    }
    #[cfg(any(target_os="linux",test))]
    fn worker_clock_readback(&mut self,token:u64,grant:&Grant,generation:u64,view:Option<Snapshot>,
        relative:&Path,values:Option<ClockValues>,seen:ClockStamp)->bool{
        if self.latest_generation.is_some_and(|old|generation<old)
            || self.closed_generation.is_some_and(|old| generation <= old)
            || view.as_ref().is_some_and(|v| v.generation != generation)
        {
            return false;
        }
        if !self.worker_readback(token,grant,view,seen){return false;}
        if self.rejected_skip.is_none(){self.latest_generation=Some(generation);}
        if self.view.as_ref().is_some_and(|(v,at)|v.generation==generation&&*at==seen)
            && let Some(values)=values{
            self.clock=Some(TrackClockView{generation,root:grant.root.clone(),relative:relative.into(),
                position_ms:values.position_ms,duration_ms:values.duration_ms,seekable:values.seekable,seen});
            self.settle_pending(seen);
        }
        true
    }
    #[cfg(any(target_os = "linux", test))]
    fn worker_settings_readback(
        &mut self,
        token: u64,
        grant: &Grant,
        generation: u64,
        settings: PlayerSettings,
        seen: ClockStamp,
    ) -> bool {
        if self.token != token
            || &self.grant != grant
            || !self.clock.as_ref().is_some_and(|c| c.generation == generation && c.seen == seen)
        {
            return false;
        }
        self.settings = Some((generation, settings, seen));
        self.settle_pending(seen);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingTransport {
    generation: u64,
    action: Transport,
    queued_at: ClockStamp,
    started_at: Option<ClockStamp>,
}

impl PendingTransport {
    fn is_confirmed(self, view: &Snapshot, seen: Instant) -> bool {
        // The serial worker cannot publish a replacement track until that
        // player's readback succeeds. Do not treat later polls of the old
        // state, or a stale timestamp, as completion.
        self.started_at.is_some_and(|started| seen > started.mono)
            && match self.action {
                Transport::Pause => view.generation == self.generation && view.paused,
                Transport::Resume => view.generation == self.generation && !view.paused,
                Transport::Next | Transport::Previous => view.generation > self.generation,
                Transport::Stop | Transport::Seek(_) | Transport::QamScrub { .. } | Transport::Player(_) => false,
            }
    }

    fn has_player_readback(self, generation: u64, settings: PlayerSettings, receipt: ClockStamp, now: ClockStamp) -> bool {
        let Transport::Player(change) = self.action else {return false;};
        self.generation == generation && now.fresh_since(receipt) && self.started_at.is_some_and(|at|
            receipt.mono.checked_duration_since(at.mono).is_some_and(|age| !age.is_zero() && (change.reached(settings) || age >= FRESH)))
    }
    fn has_seek_readback(self, clock: &TrackClockView, origin: Option<u64>) -> bool {
        let Some(target) = self.action.seek_ms() else { return false; };
        self.generation == clock.generation && self.started_at.is_some_and(|started| {
            clock.seen.mono.checked_duration_since(started.mono).is_some_and(|age| {
                // After the deadline reveal actual readback, not assumed success.
                age >= FRESH || (!age.is_zero() && origin.is_some_and(|from| {
                    // Preserve normal decoder tolerance for long jumps. For a
                    // short jump even the unchanged origin can be inside 1 s.
                    let tolerance = (from.abs_diff(target) / 2).min(1_000);
                    clock.values().admits(target) && clock.position_ms.is_some_and(|position| {
                        position.abs_diff(target) <= tolerance
                    })
                }))
            })
        })
    }
    fn has_post_deadline_toggle_readback(self, view: &Snapshot, seen: Instant) -> bool {
        // The serial worker has returned from Pause/Resume before polling this
        // same track. After the deadline, release the wait using its actual
        // state, never a guessed success. A skip still needs a new generation.
        matches!(self.action, Transport::Pause | Transport::Resume)
            && self.generation == view.generation
            && self.started_at
                .and_then(|started| seen.checked_duration_since(started.mono))
                .is_some_and(|elapsed| elapsed >= FRESH)
    }
}
type Shared = Arc<Mutex<Option<Active>>>;
enum Request {
    Play(u64, Grant, PathBuf, Arc<local::soundtrack::SoundtrackAlbum>, PlaybackIntent),
    Command(u64, PendingTransport),
}
struct Service {
    tx: SyncSender<Request>,
    state: Shared,
}
static SERVICE: OnceLock<Option<Service>> = OnceLock::new();
static SEQUENCE: AtomicU64 = AtomicU64::new(1);
fn next_id() -> Option<u64> {
    SEQUENCE
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .ok()
}
fn current(s: &Shared, token: u64) -> bool {
    s.lock()
        .is_ok_and(|v| v.as_ref().is_some_and(|a| a.token == token))
}
fn retire(s: &Shared, token: u64) {
    if let Ok(mut v) = s.lock()
        && v.as_ref().is_some_and(|a| a.token == token)
    {
        *v = None;
    }
}
const FRESH: Duration = Duration::from_secs(1);

fn service() -> Option<&'static Service> {
    SERVICE
        .get_or_init(|| {
            #[cfg(target_os = "linux")]
            {
                let (tx, rx) = std::sync::mpsc::sync_channel(8);
                let state: Shared = Arc::new(Mutex::new(None));
                let shared = state.clone();
                std::thread::Builder::new()
                    .name("local-soundtrack".into())
                    .spawn(move || transport::run(shared, rx))
                    .ok()?;
                Some(Service { tx, state })
            }
            #[cfg(not(target_os = "linux"))]
            {
                None
            }
        })
        .as_ref()
}

// Called even when the QAM is closed. A retired/replaced catalogue or install
// row immediately invalidates both outstanding reads and queued commands.
pub(super) fn observe(app: &SteamApp) -> bool {
    let Some(s) = SERVICE.get().and_then(Option::as_ref) else {
        return false;
    };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    retain_grant(&mut v, |old| grant(app, old.app_id, &old.root));
    v.is_some()
}

fn retain_grant(active: &mut Option<Active>, read: impl FnOnce(&Grant) -> Option<Grant>) {
    if let Some(a) = active {
        if read(&a.grant).as_ref() == Some(&a.grant) {
            a.grant_seen_at = ClockStamp::now();
        } else {
            *active = None;
        }
    }
}
pub(super) fn revoke() {
    if let Some(s) = SERVICE.get().and_then(Option::as_ref)
        && let Ok(mut v) = s.state.lock()
    {
        *v = None;
    }
}

pub(crate) fn snapshot(app: &SteamApp) -> Option<Snapshot> {
    let s = SERVICE.get()?.as_ref()?;
    let mut v = s.state.lock().ok()?;
    retain_grant(&mut v, |old| grant(app, old.app_id, &old.root));
    v.as_mut()?.published_view_at(ClockStamp::now()).cloned()
}

/// This projection carries no metadata or action authority. A pending ticket
/// can preserve a drawer's focus, but only Ready is transport readback.
pub(crate) enum QamReadback {
    Ready { token: u64, snapshot: Snapshot },
    Waiting(QamWait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QamPending {
    pub token: u64,
    pub app_id: u32,
    pub generation: u64,
    pub may_switch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QamWait {
    Pending(QamPending),
    // A fresh, positive worker observation, not proof of Stop or authority to retry.
    OutputUnknown(Option<QamPending>),
}

impl Active {
    fn qam_readback(&mut self, now: ClockStamp) -> Option<QamReadback> {
        let token = self.token;
        if let Some(snapshot) = self.published_view_at(now).cloned() {
            return Some(QamReadback::Ready { token, snapshot });
        }
        // One grant, one lock and one clock sample decide both the caption and
        // whether the original command may retain its inert focus placeholder.
        let pending = self.qam_pending_at(now);
        let wait = if self.output_unconfirmed_at(now) {
            QamWait::OutputUnknown(pending)
        } else {
            QamWait::Pending(pending?)
        };
        Some(QamReadback::Waiting(wait))
    }

    fn qam_pending_at(&self, now: ClockStamp) -> Option<QamPending> {
        let pending = self.pending?;
        let may_switch = matches!(pending.action, Transport::Next | Transport::Previous);
        let generation = pending.generation;
        // One original admission, not a renewed request. Allow the already
        // started manual skip its bounded cold-start/readback period.
        let (from, budget) = match pending.started_at {
            None => (pending.queued_at, FRESH),
            Some(start) if may_switch => (start, Duration::from_secs(4)),
            Some(start) => (start, FRESH * 2),
        };
        if generation == 0 || self.latest_generation != Some(generation)
            || !now.within(from, budget)
            || self.clock.as_ref().is_some_and(|clock| !now.fresh_since(clock.seen))
        {
            return None;
        }
        #[cfg(any(target_os = "linux", test))]
        if self.closed_generation == Some(generation)
            && !(may_switch && pending.started_at.is_some())
        {
            return None;
        }
        Some(QamPending { token: self.token, app_id: self.grant.app_id, generation, may_switch })
    }
}

pub(crate) fn qam_readback(app: &SteamApp) -> Option<QamReadback> {
    let s = SERVICE.get()?.as_ref()?;
    let mut active = s.state.lock().ok()?;
    retain_grant(&mut active, |old| grant(app, old.app_id, &old.root));
    active.as_mut()?.qam_readback(ClockStamp::now())
}

// No player/session is created by observing the drawer. Absence is not output failure.
pub(crate) fn qam_controls(app: &SteamApp, generation: u64) -> Option<(TrackClockView, PlayerSettings)> {
    let s = SERVICE.get()?.as_ref()?;
    let mut slot = s.state.lock().ok()?;
    retain_grant(&mut slot, |g| grant(app, g.app_id, &g.root));
    let a = slot.as_mut()?;
    let now = ClockStamp::now();
    let clock = a.clock_view(now)?.clone();
    let (g, settings, seen) = a.settings?;
    (clock.generation == generation && g == generation && seen == clock.seen && now.fresh_since(seen))
        .then_some((clock, settings))
}
pub(super) fn detail_readback(
    app: &SteamApp,
    app_id: u32,
    album: &local::soundtrack::SoundtrackAlbum,
) -> Option<DetailReadback> {
    let s = SERVICE.get()?.as_ref()?;
    let mut active = s.state.lock().ok()?;
    retain_grant(&mut active, |old| grant(app, old.app_id, &old.root));
    active.as_mut()?.detail_view(
        app_id,
        &album.root_dir,
        |clock| detail_album_contains(album, clock),
        ClockStamp::now(),
    )
}
fn detail_album_contains(album: &local::soundtrack::SoundtrackAlbum, clock: &TrackClockView) -> bool {
    album.tracks.iter().any(|track| clock.matches_track(&album.root_dir, &track.path))
}

// An actual surface press captures only an existing current session. The
// worker-side ticket cannot start playback or retarget a replacement track.
#[derive(Clone, Copy)]
pub(crate) struct MediaKeyTicket {
    token: u64,
    generation: u64,
    action: Transport,
    received: ClockStamp,
}

fn media_action(view: &Snapshot, key: eframe::NativeMediaKey) -> Option<Transport> {
    use eframe::NativeMediaKey as Key;
    let action = match key {
        Key::Toggle if view.paused => Transport::Resume,
        Key::Toggle => Transport::Pause,
        Key::Play => Transport::Resume,
        Key::Pause => Transport::Pause,
        Key::Next => Transport::Next,
        Key::Previous => Transport::Previous,
    };
    admitted(view, view.generation, action).then_some(action)
}

fn media_ticket(active: &mut Active, key: eframe::NativeMediaKey, stamp: ClockStamp) -> Option<MediaKeyTicket> {
    // Require the selected local track clock as well as transport readback;
    // no action from an expired, sleeping or pending replacement view.
    let generation = active.clock_view(stamp)?.generation;
    let view = active.published_view_at(stamp)?;
    let action = media_action(view, key)?;
    Some(MediaKeyTicket { token: active.token, generation, action, received: stamp })
}

pub(crate) fn capture_media_key(key: eframe::NativeMediaKey) -> Option<MediaKeyTicket> {
    // Do not initialize the service or wait on a busy worker for a key edge.
    let s = SERVICE.get()?.as_ref()?;
    let mut active = s.state.try_lock().ok()?;
    media_ticket(active.as_mut()?, key, ClockStamp::now())
}

fn media_ticket_current(active: &mut Active, ticket: MediaKeyTicket, stamp: ClockStamp) -> bool {
    active.token == ticket.token && stamp.fresh_since(ticket.received)
        && active.clock_view(stamp).is_some_and(|clock| clock.generation == ticket.generation)
        && active.published_view_at(stamp).is_some_and(|view| admitted(view, ticket.generation, ticket.action))
}

pub(crate) fn dispatch_media_key(app: &SteamApp, ticket: MediaKeyTicket) -> bool {
    if !app.soundtrack_media_unlocked() { return false; }
    let Some(s) = SERVICE.get().and_then(Option::as_ref) else { return false };
    let Ok(mut active) = s.state.lock() else { return false };
    retain_grant(&mut active, |old| grant(app, old.app_id, &old.root));
    let Some(a) = active.as_mut() else { return false };
    let stamp = ClockStamp::now();
    #[cfg(target_os = "linux")]
    if stamp.boot.is_none() { return false; }
    enqueue_media_ticket(a, ticket, stamp, |token, pending| {
        s.tx.try_send(Request::Command(token, pending)).is_ok()
    })
}

fn enqueue_media_ticket(a: &mut Active, ticket: MediaKeyTicket, stamp: ClockStamp,
    enqueue: impl FnOnce(u64, PendingTransport) -> bool) -> bool {
    media_ticket_current(a, ticket, stamp)
        && enqueue_transport(a, ticket.generation, ticket.action, stamp, enqueue)
}

fn enqueue_transport(a: &mut Active, generation: u64, action: Transport, stamp: ClockStamp,
    enqueue: impl FnOnce(u64, PendingTransport) -> bool) -> bool {
    let pending = PendingTransport { generation, action, queued_at: stamp, started_at: None };
    if a.pending.is_some() || !a.admits_seek(generation, action, stamp) || !enqueue(a.token, pending) {
        return false;
    }
    a.pending = Some(pending);
    true
}

pub(crate) fn transport(app: &SteamApp, generation: u64, action: Transport) -> bool {
    transport_checked(app, generation, action, |active, stamp| {
        active.admits_transport(generation, action, stamp)
    })
}

pub(super) fn transport_detail_control(
    app: &SteamApp, app_id: u32, album: &local::soundtrack::SoundtrackAlbum,
    shown: &Snapshot, action: Transport,
) -> bool {
    // Match the exact visible album and full receipt under the same lock as
    // queue admission, so a changed live capability cannot race the click.
    transport_checked(app, shown.generation, action, |active, stamp| {
        active.detail_view(app_id, &album.root_dir, |clock| detail_album_contains(album, clock), stamp)
            .is_some_and(|read| read.confirms_detail_control(shown, action))
    })
}

fn transport_checked(
    app: &SteamApp, generation: u64, action: Transport,
    receipt_allows: impl FnOnce(&mut Active, ClockStamp) -> bool,
) -> bool {
    let Some(s) = SERVICE.get().and_then(Option::as_ref) else {
        return false;
    };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    retain_grant(&mut v, |old| grant(app, old.app_id, &old.root));
    let Some(a) = v.as_mut() else { return false };
    let stamp=ClockStamp::now();
    if !receipt_allows(a, stamp) {
        return false;
    }
    if action == Transport::Stop {
        *v = None;
        return true;
    }
    #[cfg(target_os = "linux")]
    if stamp.boot.is_none() { return false; }
    enqueue_transport(a, generation, action, stamp, |token, pending| {
        s.tx.try_send(Request::Command(token, pending)).is_ok()
    })
}
fn admitted(v: &Snapshot, g: u64, a: Transport) -> bool {
    g != 0
        && g == v.generation
        && match a {
            Transport::Player(_) => true, // The independent worker-settings receipt is checked under this same lock.
            Transport::Pause => !v.paused,
            Transport::Resume => v.paused,
            Transport::Previous => v.can_previous,
            Transport::Next => v.can_next,
            Transport::Stop | Transport::Seek(_) | Transport::QamScrub { .. } => true,
        }
}
pub(crate) fn play(
    app: &SteamApp,
    app_id: u32,
    album: &Arc<local::soundtrack::SoundtrackAlbum>,
    track: &Path,
) -> bool {
    request_play(app, app_id, album, track, PlaybackIntent::Single)
}

// Only an explicit Play Album action may call this. In particular, selecting
// a track (even the first row of a multi-track album) remains single play.
#[allow(dead_code)] // The separate detail-screen action is an integration follow-up.
pub(crate) fn play_album(
    app: &SteamApp,
    app_id: u32,
    album: &Arc<local::soundtrack::SoundtrackAlbum>,
) -> bool {
    album.tracks.first().is_some_and(|first| {
        request_play(app, app_id, album, &first.path, PlaybackIntent::Album)
    })
}

fn request_play(
    app: &SteamApp,
    app_id: u32,
    album: &Arc<local::soundtrack::SoundtrackAlbum>,
    track: &Path,
    intent: PlaybackIntent,
) -> bool {
    observe(app);
    let root = &album.root_dir;
    let Some(g) = grant(app, app_id, root) else {
        return false;
    };
    let Ok(rel) = track.strip_prefix(root) else {
        return false;
    };
    if rel.as_os_str().is_empty()
        || !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        || !local::soundtrack::is_supported_audio_file(rel)
    {
        return false;
    }
    let Some(s) = service() else { return false };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    let Some(token) = next_id() else { return false };
    if s.tx
        .try_send(Request::Play(token, g.clone(), rel.into(), Arc::clone(album), intent))
        .is_err()
    {
        return false;
    }
    *v = Some(Active::new(g, token));
    true
}

#[cfg(test)]
pub(super) fn assert_detail_view_player_settings_awaiting() {
    let grant = Grant {
        owner: 1,
        epoch: 2,
        catalog_turn: 3,
        app_id: 4,
        root: "synthetic".into(),
        installed: (1, None, None),
    };
    let mut active = Active::new(grant.clone(), 5);
    let start = active.grant_seen_at;
    let stamp = |ms| start.plus(Duration::from_millis(ms));
    let path = Path::new("disc-a/track.flac");
    let in_album = |clock: &TrackClockView| clock.matches_track(&grant.root, &grant.root.join(path));
    let snap = Snapshot {
        app_id: 4,
        title: "Fixture Track".into(),
        paused: false,
        can_next: true,
        can_previous: true,
        generation: 6,
    };
    let clock_vals = ClockValues::new(Some(12_000), Some(120_000), true);
    let base_settings = PlayerSettings {
        mix: PlayerMix { volume: Some(40), muted: Some(false) },
        repeat: RepeatMode::Off,
        shuffle: false,
        album: true,
        can_shuffle: true,
    };

    assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(clock_vals), stamp(1)));
    // Without matching settings, Ready carries None.
    assert!(matches!(
        active.detail_view(4, &grant.root, in_album, stamp(2)),
        Some(DetailReadback::Ready(_, _, None))
    ));
    // Mismatched timestamp or generation must not be exposed.
    active.settings = Some((6, base_settings, stamp(0)));
    assert!(matches!(
        active.detail_view(4, &grant.root, in_album, stamp(2)),
        Some(DetailReadback::Ready(_, _, None))
    ));
    active.settings = Some((7, base_settings, stamp(1)));
    assert!(matches!(
        active.detail_view(4, &grant.root, in_album, stamp(2)),
        Some(DetailReadback::Ready(_, _, None))
    ));
    // Same-generation, same-stamp fresh settings are exposed on Ready.
    active.settings = Some((6, base_settings, stamp(1)));
    assert!(matches!(
        active.detail_view(4, &grant.root, in_album, stamp(2)),
        Some(DetailReadback::Ready(ref s, _, Some(got))) if s.generation == 6 && got == base_settings
    ));

    let cases = [
        (
            SettingChange::Repeat { from: RepeatMode::Off },
            PlayerSettings { repeat: RepeatMode::All, ..base_settings },
        ),
        (
            SettingChange::Shuffle { from: false },
            PlayerSettings { shuffle: true, ..base_settings },
        ),
        (
            SettingChange::Volume { from: 40, to: 42 },
            PlayerSettings { mix: PlayerMix { volume: Some(42), ..base_settings.mix }, ..base_settings },
        ),
        (
            SettingChange::Mute { from: false },
            PlayerSettings { mix: PlayerMix { muted: Some(true), ..base_settings.mix }, ..base_settings },
        ),
    ];
    let mut t = 10_u64;
    for (change, reached) in cases {
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(clock_vals), stamp(t)));
        active.settings = Some((6, base_settings, stamp(t)));
        t += 1;
        let action = Transport::Player(change);
        active.pending = Some(PendingTransport {
            generation: 6,
            action,
            queued_at: stamp(t),
            started_at: None,
        });
        assert!(active.begin_pending_at(6, action, stamp(t)));
        // While awaiting player setting readback, detail_view returns Awaiting instead of None.
        assert!(active.published_view_at(stamp(t)).is_none());
        assert!(matches!(
            active.detail_view(4, &grant.root, in_album, stamp(t)),
            Some(DetailReadback::Awaiting(Transport::Player(c))) if c == change
        ));
        // Once fresh readback confirms the new setting, detail_view returns Ready with updated settings.
        t += 5;
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(clock_vals), stamp(t)));
        active.settings = Some((6, reached, stamp(t)));
        assert!(matches!(
            active.detail_view(4, &grant.root, in_album, stamp(t + 1)),
            Some(DetailReadback::Ready(_, _, Some(got))) if got == reached && change.reached(got)
        ));
        t += 5;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qam_worker_playlist_modes_never_expand_single_or_lose_frozen_entries() {
        for count in 1..=16 {
            for current in 0..count {
                let mut plan = PlaybackPlan::new(count);
                assert_eq!(plan.after(PlaybackIntent::Single,current),None);
                assert_eq!(plan.after(PlaybackIntent::Album,current), (current+1<count).then_some(current+1));
                for seed in 0..4usize {
                    plan.set_shuffle(current,true,|i|((i ^ seed).wrapping_mul(37)%19) as u64);
                    assert_eq!(plan.order[0],current);
                    let mut sorted=plan.order.clone(); sorted.sort_unstable();
                    assert_eq!(sorted,(0..count).collect::<Vec<_>>());
                    for (rank,&idx) in plan.order.iter().enumerate() {
                        assert_eq!(plan.rank(idx),Some(rank));
                        plan.repeat=RepeatMode::Off;
                        assert_eq!(plan.after(PlaybackIntent::Album,idx),plan.order.get(rank+1).copied());
                        plan.repeat=RepeatMode::All;
                        assert_eq!(plan.after(PlaybackIntent::Album,idx),Some(plan.order[(rank+1)%count]));
                        assert_eq!(plan.after(PlaybackIntent::Single,idx),None);
                        plan.repeat=RepeatMode::One;
                        assert_eq!(plan.after(PlaybackIntent::Single,idx),Some(idx));
                        assert_eq!(plan.after(PlaybackIntent::Album,idx),Some(idx));
                    }
                    plan.set_shuffle(current,false,|_|0);
                    assert_eq!(plan.order,(0..count).collect::<Vec<_>>());
                }
            }
        }
        assert_eq!(PlaybackPlan::new(0).after(PlaybackIntent::Album,0),None);
    }

    #[test]
    fn m29v_repeat_all_album_wraps_manual_next_and_previous_only_in_album_mode() {
        for count in 1..=8 {
            for shuffled in [false, true] {
                let mut plan = PlaybackPlan::new(count);
                if shuffled {
                    plan.set_shuffle(count - 1, true, |idx| (count - idx) as u64);
                }
                for intent in [PlaybackIntent::Single, PlaybackIntent::Album] {
                    for repeat in [RepeatMode::Off, RepeatMode::All, RepeatMode::One] {
                        plan.repeat = repeat;
                        let wraps = matches!((intent, repeat), (PlaybackIntent::Album, RepeatMode::All))
                            && count > 1;
                        for (rank, &index) in plan.order.iter().enumerate() {
                            let next = plan.order.get(rank + 1).copied()
                                .or_else(|| wraps.then_some(plan.order[0]));
                            let previous = if rank > 0 {
                                Some(plan.order[rank - 1])
                            } else if wraps {
                                Some(plan.order[count - 1])
                            } else {
                                None
                            };
                            assert_eq!(plan.skip_target(intent, index, Transport::Next), next);
                            assert_eq!(plan.skip_target(intent, index, Transport::Previous), previous);
                            assert_eq!(plan.skip_availability(intent, index),
                                Some((next.is_some(), previous.is_some())));
                            assert_eq!(plan.skip_target(intent, index, Transport::Pause), None);
                        }
                        assert_eq!(plan.skip_target(intent, count, Transport::Next), None);
                        assert_eq!(plan.skip_availability(intent, count), None);
                    }
                }
            }
        }
        let empty = PlaybackPlan::new(0);
        assert_eq!(empty.skip_target(PlaybackIntent::Album, 0, Transport::Previous), None);
        assert_eq!(empty.skip_availability(PlaybackIntent::Album, 0), None);
    }

    #[test]
    fn qam_player_settings_need_observed_value_and_fresh_same_generation() {
        let observed=PlayerSettings{ mix:PlayerMix{volume:Some(0), muted:Some(false)},
            repeat:RepeatMode::Off,shuffle:false,album:false,can_shuffle:false };
        let mute=SettingChange::Mute{from:false};
        assert!(mute.admits(observed)); assert!(!mute.reached(observed));
        assert!(mute.reached(PlayerSettings {mix:PlayerMix{muted:Some(true),..observed.mix},..observed}));
        assert!(!SettingChange::Volume{from:1,to:2}.admits(observed));
        assert!(!SettingChange::Volume{from:0,to:101}.admits(observed));
        assert!(!SettingChange::Shuffle{from:false}.admits(observed));
        assert_eq!(RepeatMode::Off.next(observed.album), RepeatMode::One);
        assert_eq!(RepeatMode::Off.next(true), RepeatMode::All);
        assert_eq!(RepeatMode::All.next(true), RepeatMode::One);
        assert_eq!(RepeatMode::One.next(true), RepeatMode::Off);
        let now=Instant::now(); let at=|ms:u64,boot:u64|ClockStamp{mono:now+Duration::from_millis(ms),boot:Some(Duration::from_millis(boot))};
        let pending=PendingTransport{generation:7,queued_at:at(0,0),started_at:Some(at(0,0)),action:Transport::Player(mute)};
        let muted=PlayerSettings{mix:PlayerMix{volume:Some(0),muted:Some(true)},..observed};
        assert!(!pending.has_player_readback(7,muted,at(0,0),at(1,1)));
        assert!(!pending.has_player_readback(8,muted,at(1,1),at(2,2)));
        assert!(!pending.has_player_readback(7,observed,at(1,1),at(2,2)));
        assert!(!pending.has_player_readback(7,muted,at(1,1),at(2,5_000)));
        assert!(pending.has_player_readback(7,muted,at(1,1),at(2,2)));
        assert!(pending.has_player_readback(7,observed,at(1_010,1_010),at(1_011,1_011)));
    }

    #[test]
    fn w52_native_media_key_tickets_never_retarget_or_start_a_session() {
        use eframe::NativeMediaKey as Key;
        let grant = Grant { owner:1, epoch:2, catalog_turn:3, app_id:4,
            root:"synthetic".into(), installed:(1,None,None) };
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at.mono;
        let stamp = |ms,boot| ClockStamp { mono:start+Duration::from_millis(ms), boot:Some(Duration::from_millis(boot)) };
        active.grant_seen_at = stamp(0, 1000);
        let view = |generation,paused| Snapshot { app_id:4,title:"Fixture".into(),
            paused,can_next:true,can_previous:false,generation };
        let read = ClockValues::new(Some(3),Some(60),true);
        assert!(media_ticket(&mut active,Key::Toggle,stamp(0,1000)).is_none());
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,false)),Path::new("synthetic-a"),Some(read),stamp(1,1001)));
        let ticket=media_ticket(&mut active,Key::Toggle,stamp(2,1002)).unwrap();
        assert_eq!(ticket.action,Transport::Pause);
        assert!(media_ticket(&mut active,Key::Play,stamp(2,1002)).is_none());
        assert!(media_ticket(&mut active,Key::Previous,stamp(2,1002)).is_none());
        assert!(media_ticket_current(&mut active,ticket,stamp(3,1003)));
        assert!(!media_ticket_current(&mut active,ticket,stamp(3,5000)));
        // Fake backend: failed enqueue has no pending effect; accepted
        // enqueue is exactly once, and never fires the duplicate callback.
        assert!(!enqueue_media_ticket(&mut active,ticket,stamp(3,1003),|_,_|false));
        assert!(active.pending.is_none());
        let mut commands=Vec::new();
        assert!(enqueue_media_ticket(&mut active,ticket,stamp(3,1003),|t,p|{commands.push((t,p.generation,p.action));true}));
        assert!(!enqueue_media_ticket(&mut active,ticket,stamp(4,1004),|t,p|{commands.push((t,p.generation,p.action));true}));
        assert_eq!(commands,[(5,6,Transport::Pause)]);
        assert!(media_ticket(&mut active,Key::Next,stamp(4,1004)).is_none());
        assert!(active.begin_pending_at(6,Transport::Pause,stamp(4,1004)));
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,true)),Path::new("synthetic-a"),Some(read),stamp(5,1005)));
        assert!(!media_ticket_current(&mut active,ticket,stamp(6,1006)));
        let next=media_ticket(&mut active,Key::Next,stamp(6,1006)).unwrap();
        assert_eq!(media_ticket(&mut active,Key::Toggle,stamp(6,1006)).unwrap().action,Transport::Resume);
        assert!(active.worker_clock_readback(5,&grant,7,Some(view(7,false)),Path::new("synthetic-b"),Some(read),stamp(7,1007)));
        assert!(!media_ticket_current(&mut active,next,stamp(8,1008)));
        let next=media_ticket(&mut active,Key::Next,stamp(8,1008)).unwrap();
        active.token=9;
        assert!(!media_ticket_current(&mut active,next,stamp(9,1009)));
    }


    #[test]
    fn m43l_qam_scrub_refuses_same_generation_duration_change_at_enqueue() {
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        let mut active = Active::new(grant.clone(), 5);
        let seen = active.grant_seen_at;
        let stamp = |ms| seen.plus(Duration::from_millis(ms));
        let path = Path::new("synthetic-track");
        let publish = |active: &mut Active, position, duration, at| {
            let view = Snapshot { app_id: 4, title: "Fixture".into(), paused: false,
                can_next: false, can_previous: false, generation: 6 };
            assert!(active.worker_clock_readback(5, &grant, 6, Some(view), path,
                Some(ClockValues::new(Some(position), Some(duration), true)), at));
        };
        publish(&mut active, 20_000, 120_000, stamp(1));
        let shown_clock = active.clock_view(stamp(1)).unwrap().clone();
        let shown = active.published_view_at(stamp(1)).unwrap().clone();
        let old = shown_clock.qam_scrub(5, 0.75).unwrap();
        // The existing rail maps fractions onto [0, duration - 1].
        assert_eq!(old.seek_ms(), Some(89_999));

        // Change the current worker data after the final presentation check,
        // but before the queue gets its own lock. All identity/authority stays the same.
        publish(&mut active, 21_000, 240_000, stamp(2));
        assert_eq!(active.published_view_at(stamp(3)), Some(&shown));
        assert!(active.admits_transport(6, old, stamp(3)));
        assert!(active.admits_seek(6, Transport::Seek(89_999), stamp(3)),
            "a stale target must be rejected specifically by the touch duration, not by bounds");
        assert!(!enqueue_transport(&mut active, 6, old, stamp(3), |_, _| {
            panic!("old duration reached the queue")
        }));
        assert!(active.pending.is_none());

        // A new touch on the updated timescale uses the updated duration.
        let fresh = active.clock_view(stamp(3)).unwrap().qam_scrub(5, 0.75).unwrap();
        assert_eq!(fresh.seek_ms(), Some(179_999));
        publish(&mut active, 22_000, 240_000, stamp(4));
        let mut queued = Vec::new();
        assert!(enqueue_transport(&mut active, 6, fresh, stamp(5), |token, ticket| {
            queued.push((token, ticket.action.seek_ms()));
            true
        }));
        assert!(!enqueue_transport(&mut active, 6, fresh, stamp(5), |_, _| {
            panic!("touch was enqueued twice")
        }));
        assert_eq!(queued, [(5, Some(179_999))]);
    }

    #[test]
    fn w53_queued_soundtrack_transport_cannot_cross_suspended_wall_time() {
        use std::sync::mpsc::sync_channel;
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        let path = Path::new("synthetic-track");
        let observed = ClockValues::new(Some(20), Some(60), true);
        for action in [Transport::Pause, Transport::Next,
            Transport::Player(SettingChange::Mute { from: false })] {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at.mono;
            let at = |mono, boot| ClockStamp {
                mono: start + Duration::from_millis(mono), boot: Some(Duration::from_millis(boot)),
            };
            active.grant_seen_at = at(0, 1_000);
            let publish = |a: &mut Active, generation, stamp| {
                let view = Snapshot { app_id: 4, title: "Fixture".into(), paused: false,
                    can_next: true, can_previous: true, generation };
                assert!(a.worker_clock_readback(5, &grant, generation, Some(view), path, Some(observed), stamp));
                let mut settings = PlayerSettings::default();
                settings.mix.muted = Some(false);
                a.settings = Some((generation, settings, stamp));
            };
            let (tx, rx) = sync_channel(4);
            let enqueue = |a: &mut Active, generation, stamp| {
                enqueue_transport(a, generation, action, stamp, |t, p| tx.try_send(Request::Command(t, p)).is_ok())
            };
            let receive = || {
                let Request::Command(5, ticket) = rx.try_recv().unwrap() else { panic!("wrong ticket"); };
                ticket
            };
            let mut writes = 0;
            publish(&mut active, 6, at(1, 1_001));
            assert!(enqueue(&mut active, 6, at(2, 1_002)));
            let before_sleep = receive();
            assert_eq!(before_sleep.queued_at, at(2, 1_002));
            let wake = at(12, 11_002);
            if let Some(current) = active.consume_pending(before_sleep, wake)
                && active.transport_write_current(5, &grant, current, wake)
            {
                writes += 1;
            }
            assert!(active.pending.is_none());
            assert!(active.published_view_at(wake).is_none(), "cached pre-suspend readback cannot renew a ticket");
            assert_eq!(writes, 0);

            if action == Transport::Next {
                publish(&mut active, 6, at(13, 11_003));
                active.grant_seen_at = at(14, 11_004);
                assert!(enqueue(&mut active, 6, at(14, 11_004)));
                let old_eof_skip = receive();
                let next_wake = at(24, 21_004);
                assert!(!active.defer_album_end_for_skip(5, &grant, 6, next_wake));
                assert!(active.pending.is_none());
                publish(&mut active, 7, at(25, 21_005));
                assert!(active.consume_pending(old_eof_skip, at(26, 21_006)).is_none());
                assert_eq!(active.latest_generation, Some(7));
            }

            // A fresh same-instance readback and gesture can act, even if an
            // old same-generation/action queue item is delivered first.
            let generation = active.latest_generation.unwrap();
            publish(&mut active, generation, at(27, 21_007));
            active.grant_seen_at = at(28, 21_008);
            assert!(enqueue(&mut active, generation, at(28, 21_008)));
            let queued = receive();
            assert!(active.consume_pending(before_sleep, at(29, 21_009)).is_none());
            let current = active.consume_pending(queued, at(29, 21_009)).unwrap();
            if active.transport_write_current(5, &grant, current, at(30, 21_010)) { writes += 1; }
            assert!(active.consume_pending(queued, at(31, 21_011)).is_none());
            assert_eq!(writes, 1);

            let late_wake = at(40, 31_010);
            if active.transport_write_current(5, &grant, current, late_wake) { writes += 1; }
            assert_eq!(writes, 1, "even a dequeued ticket cannot write after suspend");
            assert!(active.pending.is_none());
        }
    }

    #[test]
    fn w52_soundtrack_clock_pause_sleep_seek_skip_and_duration_refresh_are_exact(){
        let grant=Grant{owner:1,epoch:2,catalog_turn:3,app_id:4,root:"synthetic".into(),installed:(1,None,None)};
        let mut active=Active::new(grant.clone(),5);
        let start=active.grant_seen_at.mono;
        let clock=|ms,boot|ClockStamp{mono:start+Duration::from_millis(ms),boot:Some(Duration::from_millis(boot))};
        active.grant_seen_at = clock(0, 1000);
        let view=|generation,paused|Snapshot{app_id:4,title:"Same".into(),paused,can_next:true,can_previous:true,generation};
        let path_a=Path::new("Disc1/Same.flac");
        let path_b=Path::new("Disc2/Same.flac");
        let observed=ClockValues::new(Some(20_000),Some(60_000),true);
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,false)),path_a,Some(observed),clock(0,1000)));
        let playing=active.clock_view(clock(100,1100)).unwrap();
        assert_eq!(playing.position_ms,Some(20_000),"no wall clock guesses");
        assert!(playing.matches_track(&grant.root,&grant.root.join(path_a)));
        assert!(!playing.matches_track(&grant.root,&grant.root.join(path_b)));
        assert!(active.clock_view(clock(100,120_000)).is_none(),"sleep elapsed in boottime");
        assert!(active.published_view_at(clock(100,120_000)).is_none(),"old QAM transport proof also stale");
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,true)),path_a,Some(observed),clock(110,120_010)));
        let paused=active.clock_view(clock(200,120_100)).unwrap();
        assert_eq!(paused.position_ms,Some(20_000));
        assert_eq!(paused.seek_target(false),Some(10_000));
        active.pending=Some(PendingTransport{generation:6,action:Transport::Resume,
            queued_at:clock(200,120_100),started_at:None});
        assert!(active.begin_pending_at(6,Transport::Resume,clock(200,120_100)));
        assert!(active.clock_view(clock(201,120_101)).is_none());
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,false)),path_a,
            Some(observed),clock(202,120_102)));
        assert_eq!(active.clock_view(clock(202,120_102)).unwrap().position_ms,Some(20_000));
        assert!(active.pending.is_none());
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,true)),path_a,
            Some(observed),clock(203,120_103)));
        assert!(active.admits_seek(6,Transport::Seek(10_000),clock(204,120_104)));
        active.grant_seen_at = clock(204, 120_104);
        active.pending=Some(PendingTransport{generation:6,action:Transport::Seek(10_000),
            queued_at:clock(204,120_104),started_at:None});
        assert!(active.begin_pending_at(6,Transport::Seek(10_000),clock(204,120_104)));
        let ticket = active.pending.unwrap();
        assert!(active.seek_preflight_current(5, &grant, ticket, observed, clock(205, 120_105)));
        active.note_seek_accepted(5, &grant, ticket, 20_000);
        assert!(active.clock_view(clock(205,120_105)).is_none());
        assert!(active.worker_clock_readback(5,&grant,6,Some(view(6,true)),path_a,
            Some(ClockValues::new(Some(10_000),Some(62_000),true)),clock(220,120_120)));
        assert_eq!(active.clock_view(clock(220,120_120)).unwrap().duration_ms,Some(62_000));
        assert!(active.pending.is_none());
        assert!(active.worker_clock_readback(5,&grant,7,Some(view(7,false)),path_b,
            Some(ClockValues::new(Some(0),None,false)),clock(230,120_130)));
        assert!(!active.worker_clock_readback(5,&grant,6,Some(view(6,false)),path_a,Some(observed),clock(240,120_140)));
        let next=active.clock_view(clock(240,120_140)).unwrap();
        assert!(next.matches_track(&grant.root,&grant.root.join(path_b)));
        assert_eq!(next.position_ms,Some(0));
        assert!(next.seek_target(true).is_none());
        assert!(!active.admits_seek(6,Transport::Seek(1000),clock(240,120_140)));
        assert!(!active.defer_album_end_for_skip(5,&grant,6,clock(240,120_140)));
        assert_eq!(active.clock_view(clock(240,120_140)).unwrap().generation,7);
        assert!(active.worker_clock_readback(5,&grant,8,Some(view(8,false)),path_a,
            Some(ClockValues::new(Some(4000),Some(3000),true)),clock(250,120_150)));
        let invalid=active.clock_view(clock(250,120_150)).unwrap();
        assert_eq!(invalid.position_ms,None);
        assert!(!invalid.seekable);
    }

    #[test]
    fn m26w_short_seek_hides_unchanged_or_unaccepted_position_until_real_readback() {
        for paused in [false, true] {
            for (from, target) in [(0, 499), (499, 0), (498, 499), (1, 0)] {
                let grant = Grant {owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
                    root: "synthetic".into(), installed: (1, None, None)};
                let mut active = Active::new(grant.clone(), 5);
                let start = active.grant_seen_at;
                let at = |ms| start.plus(Duration::from_millis(ms));
                let sample = |active: &mut Active, ms, pos| {
                    active.worker_clock_readback(5, &grant, 6,
                        Some(Snapshot {app_id: 4, title: "Fixture".into(), paused,
                            can_next: false, can_previous: false, generation: 6}),
                        Path::new("short.synthetic"), Some(ClockValues::new(Some(pos), Some(500), true)), at(ms))
                };
                assert!(sample(&mut active, 1, from));
                let action = Transport::Seek(target);
                active.pending = Some(PendingTransport {generation: 6, action,
                    queued_at: at(2), started_at: None});
                assert!(active.begin_pending_at(6, action, at(2)));
                let ticket = active.pending.unwrap();
                let values = ClockValues::new(Some(from), Some(500), true);
                assert!(active.seek_preflight_current(5, &grant, ticket, values, at(3)));
                assert!(sample(&mut active, 4, target)); // Not an accepted seek yet.
                assert!(active.published_view_at(at(4)).is_none());
                active.note_seek_accepted(5, &grant, ticket, from);
                assert!(sample(&mut active, 5, from)); // Same position is not progress.
                let inside = |_: &TrackClockView| true;
                assert!(matches!(active.detail_view(4, &grant.root, inside, at(5)),
                    Some(DetailReadback::Awaiting(Transport::Seek(q))) if q == target));
                assert!(sample(&mut active, 6, target));
                assert!(matches!(active.detail_view(4, &grant.root, inside, at(6)),
                    Some(DetailReadback::Ready(view, clock, _))
                        if view.paused == paused && clock.position_ms == Some(target)));
            }
        }
    }

    #[test]
    fn m26w_seek_preflight_checks_expiry_identity_and_current_timeline() {
        let grant = Grant {owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None)};
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at;
        let at = |ms| start.plus(Duration::from_millis(ms));
        let known = ClockValues::new(Some(10), Some(100), true);
        let view = Snapshot {app_id: 4, title: "Fixture".into(), paused: true,
            can_next: true, can_previous: false, generation: 6};
        let path = Path::new("short.synthetic");
        assert!(active.worker_clock_readback(5, &grant, 6, Some(view.clone()), path, Some(known), at(0)));
        assert_eq!(active.clock_view(at(0)).unwrap().seek_target(true), Some(99));
        let action = Transport::Seek(99);
        active.pending = Some(PendingTransport {generation: 6, action, queued_at: at(1), started_at: None});
        assert!(active.begin_pending_at(6, action, at(1)));
        let ticket = active.pending.unwrap();
        assert!(active.seek_preflight_current(5, &grant, ticket, known, at(2)));
        let different_album = Grant {root: "other".into(), ..grant.clone()};
        assert!(!active.seek_preflight_current(5, &different_album, ticket, known, at(2)));
        assert!(!active.seek_preflight_current(9, &grant, ticket, known, at(2)));
        assert!(!active.seek_preflight_current(5, &grant, ticket, known, at(0)));
        for values in [
            ClockValues::new(Some(10), None, true),
            ClockValues::new(Some(10), Some(0), true),
            ClockValues::new(Some(10), Some(101), true),
            ClockValues::new(Some(10), Some(100), false),
        ] {
            assert!(!active.seek_preflight_current(5, &grant, ticket, values, at(2)));
        }
        let deadline = ticket.started_at.unwrap().plus(FRESH);
        assert!(!active.seek_preflight_current(5, &grant, ticket, known, deadline));
        assert!(active.worker_clock_readback(5, &grant, 6, Some(view), path, Some(known), deadline));
        // Rejected/revoked seek does not hide actual same-track state forever.
        assert_eq!(active.clock_view(deadline).unwrap().position_ms, Some(10));
        assert!(active.pending.is_none());
        assert!(active.close_readback(6));
        assert!(!active.seek_preflight_current(5, &grant, ticket, known, deadline));
        active.note_seek_accepted(5, &grant, ticket, 10);
        assert!(active.seek_basis.is_none()); // Late reply to a retired ticket.
    }

    #[test]
    fn m24l_late_synthetic_clock_stays_hidden_across_pause_eof_and_manual_handoff() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at;
        let stamp = |ms| start.plus(Duration::from_millis(ms));
        let a = Path::new("disc-a/same.silent");
        let b = Path::new("disc-b/same.silent");
        let snapshot = |generation, paused| Snapshot {
            app_id: 4, title: "Same title".into(), paused,
            can_next: true, can_previous: true, generation,
        };
        let sample = |state: &mut Active, generation, path: &Path, paused, ms, at| {
            state.worker_clock_readback(5, &grant, generation, Some(snapshot(generation, paused)),
                path, Some(ClockValues::new(Some(ms), Some(60_000), true)), stamp(at))
        };
        let admit = |state: &mut Active, generation, action, at| {
            state.pending = Some(PendingTransport {
                generation, action, queued_at: stamp(at), started_at: None,
            });
            state.begin_pending_at(generation, action, stamp(at))
        };

        assert!(sample(&mut active, 6, a, false, 22_000, 1));
        assert!(admit(&mut active, 6, Transport::Pause, 2));
        let in_album = |clock: &TrackClockView| [a, b].iter().any(|path|
            clock.matches_track(&grant.root, &grant.root.join(path)));
        assert!(active.clock_view(stamp(2)).is_none()); // Queue is not pause proof.
        assert!(matches!(active.detail_view(4, &grant.root, in_album, stamp(2)),
            Some(DetailReadback::Awaiting(Transport::Pause))));
        assert!(active.detail_view(4, &grant.root, |_| false, stamp(2)).is_none()); // Empty/other album.
        assert!(sample(&mut active, 6, a, true, 22_000, 3));
        assert!(active.published_view_at(stamp(90)).unwrap().paused);
        assert_eq!(active.clock_view(stamp(90)).unwrap().position_ms, Some(22_000));
        assert!(matches!(active.detail_view(4, &grant.root, in_album, stamp(90)),
            Some(DetailReadback::Ready(snapshot, clock, _))
                if snapshot.paused && clock.position_ms == Some(22_000)));
        assert!(active.detail_view(99, &grant.root, in_album, stamp(90)).is_none());
        assert!(active.detail_view(4, &grant.root, |_| false, stamp(90)).is_none());
        // Returning to the same album can only read the current confirmed pair.
        assert!(matches!(active.detail_view(4, &grant.root, in_album, stamp(91)),
            Some(DetailReadback::Ready(snapshot, clock, _))
                if snapshot.paused && snapshot.generation == clock.generation));
        assert!(admit(&mut active, 6, Transport::Resume, 91));
        assert!(sample(&mut active, 6, a, false, 59_990, 92));

        assert_eq!(PlaybackIntent::Album.after_eof(0, 2), Some(1));
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, stamp(93)));
        assert!(active.claim_album_end(5, &grant, stamp(94)));
        assert!(!sample(&mut active, 6, a, false, 59_999, 95));
        assert!(active.published_view_at(stamp(95)).is_none());
        assert!(active.clock_view(stamp(95)).is_none()); // Successor not observed yet.
        assert!(sample(&mut active, 7, b, false, 18, 96));
        assert!(!sample(&mut active, 6, a, false, 60_000, 97));
        let current = active.clock_view(stamp(97)).unwrap();
        assert!(current.matches_track(&grant.root, &grant.root.join(b)));
        assert_eq!(current.position_ms, Some(18));

        assert!(admit(&mut active, 7, Transport::Previous, 98));
        assert!(active.close_readback(7)); // Simulate positive fake-player retirement.
        assert!(!active.worker_clock_readback(5, &grant, 7, None, b, None, stamp(99)));
        assert!(!sample(&mut active, 7, b, false, 19, 100));
        assert!(sample(&mut active, 8, a, false, 0, 101));
        let current = active.clock_view(stamp(102)).unwrap();
        assert!(current.matches_track(&grant.root, &grant.root.join(a)));
        assert_eq!(current.position_ms, Some(0)); // Same path as before, new generation.
        assert_eq!(PlaybackIntent::Album.after_eof(1, 2), None); // No implicit wrap.
    }

    #[test]
    fn w52_eof_progresses_only_explicit_albums_without_wrap() {
        assert_eq!(PlaybackIntent::Single.after_eof(0, 3), None);
        assert_eq!(PlaybackIntent::Album.after_eof(0, 3), Some(1));
        assert_eq!(PlaybackIntent::Album.after_eof(1, 3), Some(2));
        assert_eq!(PlaybackIntent::Album.after_eof(2, 3), None);
        assert_eq!(PlaybackIntent::Album.after_eof(0, 1), None);
        assert_eq!(PlaybackIntent::Album.after_eof(0, 0), None);
        assert_eq!(PlaybackIntent::Album.after_eof(usize::MAX, usize::MAX), None);
    }

    #[test]
    fn w52_album_end_needs_current_login_catalog_and_no_manual_action() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "fixture".into(), installed: (10, None, None),
        };
        let mut a = Active::new(grant.clone(), 5);
        let now = a.grant_seen_at;
        a.view = Some((Snapshot {
            app_id: 4, title: "Fixture".into(), paused: false,
            can_next: true, can_previous: false, generation: 6,
        }, now));
        assert!(!a.claim_album_end(3, &grant, now));
        let reconnected = Grant { epoch: 7, ..grant.clone() };
        let refreshed = Grant { catalog_turn: 8, ..grant.clone() };
        let reinstall = Grant { installed: (10, Some(9), None), ..grant.clone() };
        let different_album = Grant { root: "other-fixture".into(), ..grant.clone() };
        for changed in [reconnected, refreshed, reinstall, different_album] {
            assert!(!a.claim_album_end(5, &changed, now));
        }
        assert!(!a.claim_album_end(5, &grant, now.plus(FRESH + Duration::from_millis(1))));
        for action in [Transport::Pause, Transport::Resume, Transport::Next, Transport::Previous, Transport::Stop] {
            a.pending = Some(PendingTransport {
                generation: 6, action, queued_at: now, started_at: None,
            });
            assert!(!a.claim_album_end(5, &grant, now));
            assert!(a.view.is_some());
        }
        a.pending = None;
        assert!(a.claim_album_end(5, &grant, now.plus(FRESH)));
        assert!(a.view.is_none());
        // A cold replacement must recheck the same grant before unpausing.
        assert!(!a.album_end_is_current(5, &grant, now.plus(FRESH + Duration::from_millis(1))));
        assert!(!admitted(&Snapshot {
            app_id: 4, title: "Next fixture".into(), paused: false,
            can_next: true, can_previous: true, generation: 7,
        }, 6, Transport::Next));
    }

    #[test]
    fn w52_album_eof_preserves_only_the_original_queued_skip() {
        let grant = Grant {
            owner: 1,
            epoch: 2,
            catalog_turn: 3,
            app_id: 4,
            root: "synthetic".into(),
            installed: (1, None, None),
        };
        for (action, has_next, has_previous) in [
            (Transport::Next, true, false),
            (Transport::Previous, false, true), // Last track: no automatic successor.
        ] {
            let mut active = Active::new(grant.clone(), 5);
            let now = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4,
                title: "Synthetic outgoing track".into(),
                paused: false,
                can_next: has_next,
                can_previous: has_previous,
                generation: 6,
            };
            active.view = Some((view, now));
            let pending = PendingTransport {
                generation: 6, action, queued_at: now, started_at: None,
            };
            active.pending = Some(pending);
            assert!(active.defer_album_end_for_skip(5, &grant, 6, now));
            assert_eq!(active.pending, Some(pending));
            assert!(active.view.is_some()); // Proof only for the already queued worker command.
            assert!(active.published_view(now).is_none());
            assert!(active.begin_pending(6, action, now));
            assert!(!active.begin_pending(6, action, now));
        }

        let mut active = Active::new(grant.clone(), 8);
        let start = active.grant_seen_at;
        let view = Snapshot {
            app_id: 4,
            title: "Synthetic transition".into(),
            paused: false,
            can_next: true,
            can_previous: true,
            generation: 9,
        };
        let pending = PendingTransport {
            generation: 9, action: Transport::Previous, queued_at: start, started_at: None,
        };
        active.view = Some((view.clone(), start));
        active.pending = Some(pending);
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, start));
        assert!(active.view.is_some()); // Old retirement cannot hide a replacement.
        let later = start.plus(FRESH + Duration::from_millis(1));
        active.grant_seen_at = later;
        active.view = Some((view.clone(), later));
        assert!(!active.defer_album_end_for_skip(8, &grant, 9, later)); // New polls cannot extend a press.
        assert!(active.view.is_none());

        for rejected in [
            None,
            Some(PendingTransport { action: Transport::Pause, ..pending }),
            Some(PendingTransport { generation: 10, ..pending }),
            Some(PendingTransport { started_at: Some(start), ..pending }),
        ] {
            active.grant_seen_at = start;
            active.view = Some((view.clone(), start));
            active.pending = rejected;
            assert!(!active.defer_album_end_for_skip(8, &grant, 9, start));
            assert!(active.view.is_none()); // No new admission after EOF classification.
        }

        active.view = Some((view, start));
        active.pending = Some(pending);
        let replaced_grant = Grant { catalog_turn: 7, ..grant };
        assert!(!active.defer_album_end_for_skip(8, &replaced_grant, 9, start));
        assert!(active.view.is_none());
    }

    #[test]
    fn w52_soundtrack_readback_retires_controls_while_transport_is_pending() {
        let grant = Grant {
            owner: 1, epoch: 1, catalog_turn: 1, app_id: 2,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let mut active = Active::new(grant.clone(), 5);
        let start = Instant::now();
        let later = start + Duration::from_millis(10);
        let playing = Snapshot {
            app_id: 2, title: "Track A".into(), paused: false,
            can_next: true, can_previous: false, generation: 6,
        };
        active.view = Some((playing.clone(), start.into()));
        assert_eq!(active.published_view(start), Some(&playing));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Pause, queued_at: start.into(), started_at: None,
        });
        // Neither a matching earlier poll nor later unchanged truth settles
        // the pause. Only what the worker verifies after dispatch can do so.
        assert!(active.published_view(start).is_none());
        let paused = Snapshot { paused: true, ..playing.clone() };
        active.view = Some((paused.clone(), later.into()));
        assert!(active.published_view(later).is_none());
        active.view = Some((playing.clone(), start.into()));
        assert!(!active.begin_pending(7, Transport::Pause, start));
        assert!(!active.begin_pending(6, Transport::Resume, start));
        assert!(active.begin_pending(6, Transport::Pause, start));
        assert!(!active.begin_pending(6, Transport::Pause, later));
        active.view = Some((playing.clone(), later.into()));
        assert!(active.published_view(later).is_none());
        active.view = Some((paused.clone(), start.into()));
        assert!(active.published_view(later).is_none());
        active.view = Some((paused.clone(), later.into()));
        assert_eq!(active.published_view(later), Some(&paused));
        assert!(active.pending.is_none());

        let after = later + Duration::from_millis(10);
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Resume, queued_at: later.into(), started_at: None,
        });
        assert!(active.begin_pending(6, Transport::Resume, later));
        active.view = Some((paused.clone(), after.into()));
        assert!(active.published_view(after).is_none());
        active.view = Some((playing.clone(), after.into()));
        assert_eq!(active.published_view(after), Some(&playing));

        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Next, queued_at: later.into(), started_at: None,
        });
        assert!(active.begin_pending(6, Transport::Next, after));
        let after = after + Duration::from_millis(10);
        active.view = Some((paused, after.into()));
        assert!(active.published_view(after).is_none());
        // The replacement must itself read back from the verified player.
        active.view = None;
        assert!(active.published_view(after).is_none());
        let next = Snapshot { title: "Track B".into(), generation: 7, ..playing };
        active.view = Some((next.clone(), after.into()));
        assert_eq!(active.published_view(after), Some(&next));
        assert!(active.published_view(after + FRESH + Duration::from_millis(1)).is_none());
        let expired = after + FRESH + Duration::from_millis(1);
        active.pending = Some(PendingTransport {
            generation: 7, action: Transport::Pause, queued_at: after.into(), started_at: None,
        });
        active.view = Some((next.clone(), expired.into()));
        assert!(!active.begin_pending(7, Transport::Pause, expired));
        assert!(active.pending.is_none());
        assert_eq!(active.published_view(expired), Some(&next));
        let mut retired = Some(active);
        retain_grant(&mut retired, |_| None);
        assert!(retired.is_none());
        assert!(Active::new(grant, 9).published_view(after).is_none());
    }
    #[test]
    fn w52_wrong_toggle_readback_releases_only_after_same_track_deadline() {
        let grant = Grant {
            owner: 1,
            epoch: 2,
            catalog_turn: 3,
            app_id: 4,
            root: "synthetic".into(),
            installed: (1, None, None),
        };
        for (action, paused) in [(Transport::Pause, false), (Transport::Resume, true)] {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4,
                title: "Current synthetic track".into(),
                paused,
                can_next: true,
                can_previous: true,
                generation: 6,
            };
            active.view = Some((view.clone(), start));
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: start, started_at: None,
            });
            assert!(active.begin_pending(6, action, start));
            let deadline = start.plus(FRESH);
            active.view = Some((view.clone(), start.plus(FRESH - Duration::from_millis(1))));
            assert!(active.published_view(deadline).is_none()); // Old poll: clock alone proves nothing.
            active.view = None;
            assert!(active.published_view(deadline).is_none()); // No player truth.
            active.view = Some((Snapshot { generation: 7, ..view.clone() }, deadline));
            assert!(active.published_view(deadline).is_none()); // Different track.
            active.view = Some((view.clone(), deadline));
            assert_eq!(active.published_view(deadline), Some(&view)); // Still unpaused/paused, respectively.
            assert!(active.pending.is_none());
        }
    }

    #[test]
    fn m29j_refused_toggle_waits_for_a_fresh_same_track_receipt() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        for (action, paused) in [(Transport::Pause, false), (Transport::Resume, true)] {
            let mut active = Active::new(grant.clone(), 17);
            let start = active.grant_seen_at;
            let original = Snapshot { app_id: 4, title: "fixture".into(), paused,
                can_previous: true, can_next: true, generation: 6 };
            assert!(active.worker_readback(17, &grant, Some(original.clone()), start));
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: start, started_at: None,
            });
            assert!(matches!(active.qam_readback(start), Some(QamReadback::Waiting(QamWait::Pending(QamPending {
                token: 17, app_id: 4, generation: 6, may_switch: false,
            })))));
            assert!(active.begin_pending(6, action, start));
            let ticket = active.pending.unwrap();
            assert!(!active.reject_toggle(99, &grant, ticket, start));
            assert!(active.reject_toggle(17, &grant, ticket, start));
            assert!(!active.album_end_is_current(17, &grant, start));
            let early = start.plus(Duration::from_millis(20));
            let opposite = Snapshot { paused: !paused, ..original.clone() };
            assert!(active.worker_readback(17, &grant, Some(opposite), early));
            assert!(active.published_view(early).is_none(), "refusal is not command success");
            let deadline = start.plus(FRESH);
            assert!(active.published_view(deadline).is_none(), "must independently read at/after deadline");
            assert!(active.worker_readback(17, &grant, None, deadline));
            assert!(active.published_view(deadline).is_none());
            assert!(active.worker_readback(17, &grant, Some(original.clone()), deadline));
            assert_eq!(active.published_view(deadline), Some(&original));
            assert!(active.pending.is_none() && active.rejected_toggle.is_none());
        }
    }

    #[test]
    fn w52_refused_skip_releases_only_original_new_readback_and_never_confirms_switch() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        for action in [Transport::Previous, Transport::Next] {
            for paused in [false, true] {
                let mut active = Active::new(grant.clone(), 5);
                let start = active.grant_seen_at;
                let view = Snapshot {
                    app_id: 4, title: "Fixture".into(), paused,
                    can_previous: true, can_next: true, generation: 6,
                };
                active.view = Some((view.clone(), start));
                active.pending = Some(PendingTransport {
                    generation: 6, action, queued_at: start, started_at: None,
                });
                assert!(active.begin_pending(6, action, start));
                let ticket = active.pending.unwrap();
                let expiry = start.plus(FRESH + Duration::from_millis(1));
                active.grant_seen_at = expiry; // UI grant can refresh; the press cannot.
                assert!(!active.skip_preflight_current(5, &grant, ticket, expiry));
                assert!(active.reject_skip_preflight(5, &grant, ticket, expiry));
                assert!(!active.reject_skip_preflight(5, &grant, ticket, expiry));
                assert!(active.published_view(expiry).is_none());
                assert!(active.worker_readback(5, &grant, Some(view.clone()), expiry));
                assert!(active.published_view(expiry).is_none()); // Not a new poll.
                let later = expiry.plus(Duration::from_millis(1));
                assert!(active.worker_readback(5, &grant, None, later));
                assert!(active.published_view(later).is_none());
                assert!(active.worker_readback(5, &grant, Some(Snapshot {
                    generation: 7, ..view.clone()
                }), later));
                assert!(active.published_view(later).is_none());
                assert!(!active.worker_readback(7, &grant, Some(view.clone()), later));
                assert!(!active.worker_readback(5, &Grant { epoch: 9, ..grant.clone() }, Some(view.clone()), later));
                assert_eq!(active.pending, Some(ticket));
                assert!(active.worker_readback(5, &grant, Some(view.clone()), later));
                assert_eq!(active.published_view(later), Some(&view));
                assert!(active.pending.is_none());
                assert!(active.rejected_skip.is_none());
                assert!(!ticket.is_confirmed(&view, later.mono));
                assert!(!active.skip_ticket_current(5, &grant, ticket, later));
                // Same-generation actions may enter only after that actual readback.
                assert!(admitted(active.published_view(later).unwrap(), 6, action));
            }
        }
    }

    #[test]
    fn w52_skip_handoff_checks_original_ticket_and_grant_not_new_poll_deadline() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at;
        active.view = Some((Snapshot {
            app_id: 4, title: "Fixture".into(), paused: false, can_previous: true,
            can_next: true, generation: 6,
        }, start));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Next, queued_at: start, started_at: None,
        });
        assert!(active.begin_pending(6, Transport::Next, start));
        let ticket = active.pending.unwrap();
        assert!(active.skip_preflight_current(5, &grant, ticket, start.plus(FRESH)));
        assert!(!active.skip_preflight_current(9, &grant, ticket, start));
        for wrong in [
            Grant { owner: 9, ..grant.clone() },
            Grant { catalog_turn: 9, ..grant.clone() },
            Grant { root: "other".into(), ..grant.clone() },
        ] {
            assert!(!active.skip_preflight_current(5, &wrong, ticket, start));
            assert!(!active.reject_skip_preflight(5, &wrong, ticket, start));
        }
        for wrong in [
            PendingTransport { generation: 7, ..ticket },
            PendingTransport { action: Transport::Previous, ..ticket },
            PendingTransport { queued_at: start.plus(Duration::from_nanos(1)), ..ticket },
        ] {
            assert!(!active.skip_preflight_current(5, &grant, wrong, start.plus(FRESH)));
            assert!(!active.reject_skip_preflight(5, &grant, wrong, start));
        }
        let later = start.plus(FRESH + Duration::from_millis(1));
        assert!(!active.reject_skip_preflight(5, &grant, ticket, later)); // Grant stale.
        active.grant_seen_at = later;
        assert!(!active.skip_preflight_current(5, &grant, ticket, later));
        assert!(active.skip_ticket_current(5, &grant, ticket, later)); // Already admitted cold readback.
        // Failure after real handoff must not use the preflight-only refusal entry.
        let next = Snapshot {
            app_id: 4, title: "Fixture next".into(), paused: false,
            can_previous: true, can_next: false, generation: 7,
        };
        assert!(active.worker_readback(5, &grant, Some(next.clone()), later));
        assert_eq!(active.published_view(later), Some(&next));
        assert!(active.pending.is_none());
        assert!(!active.reject_skip_preflight(5, &grant, ticket, later));
    }

    #[test]
    fn w52_skip_cannot_release_on_old_track_after_toggle_deadline() {
        let grant = Grant {
            owner: 1,
            epoch: 2,
            catalog_turn: 3,
            app_id: 4,
            root: "synthetic".into(),
            installed: (1, None, None),
        };
        for action in [Transport::Next, Transport::Previous] {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4,
                title: "Outgoing synthetic track".into(),
                paused: false,
                can_next: true,
                can_previous: true,
                generation: 6,
            };
            active.view = Some((view.clone(), start));
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: start, started_at: None,
            });
            assert!(active.begin_pending(6, action, start));
            let later = start.plus(FRESH + Duration::from_millis(1));
            active.view = Some((view.clone(), later));
            assert!(active.published_view(later).is_none());
            assert!(active.pending.is_some());
            let next = Snapshot { generation: 7, ..view };
            active.view = Some((next.clone(), later));
            assert_eq!(active.published_view(later), Some(&next));
            assert!(active.pending.is_none());
        }
    }

    #[test]
    fn m28o_library_skip_requires_exact_ready_actor_receipt() {
        let root = PathBuf::from("synthetic");
        let relative = PathBuf::from("disc-1/silent-a.flac");
        let grant = Grant {
            owner: 1, epoch: 1, catalog_turn: 1, app_id: 2,
            root: root.clone(), installed: (1, None, None),
        };
        let mut active = Active::new(grant.clone(), 5);
        let stamp = active.grant_seen_at;
        let first = Snapshot {
            app_id: 2, title: "Synthetic A".into(), paused: false,
            can_next: true, can_previous: false, generation: 6,
        };
        let values = ClockValues::new(Some(1), Some(99), true);
        assert!(active.worker_clock_readback(5, &grant, first.generation,
            Some(first.clone()), &relative, Some(values), stamp));
        let contains = |view: &TrackClockView| view.matches_track(&root, &root.join(&relative));
        let before = active.detail_view(2, &root, contains, stamp).unwrap();
        assert!(before.confirms_detail_control(&first, Transport::Next));
        assert!(before.confirms_detail_control(&first, Transport::Pause));
        assert!(!before.confirms_detail_control(&first, Transport::Previous));
        assert!(!before.confirms_detail_control(&first, Transport::Seek(33)));
        assert!(active.detail_view(9, &root, contains, stamp).is_none());
        assert!(active.detail_view(2, &root, |_| false, stamp).is_none());

        active.pending = Some(PendingTransport {
            generation: first.generation, action: Transport::Next, queued_at: stamp, started_at: None,
        });
        let waiting = active.detail_view(2, &root, contains, stamp).unwrap();
        assert!(matches!(waiting, DetailReadback::Awaiting(Transport::Next)));
        assert!(!waiting.confirms_detail_control(&first, Transport::Next));
        assert!(active.begin_pending_at(first.generation, Transport::Next, stamp));
        assert!(!active.begin_pending_at(first.generation, Transport::Next, stamp));
        assert!(active.close_readback(first.generation));
        // During started Next cold start, same app_id + grant.root keeps Awaiting (focus-only),
        // while different album root/app_id stays isolated.
        let cold = active.detail_view(2, &root, contains, stamp).unwrap();
        assert!(matches!(cold, DetailReadback::Awaiting(Transport::Next)));
        assert!(!cold.confirms_detail_control(&first, Transport::Next));
        assert!(active.detail_view(2, Path::new("other"), contains, stamp).is_none());
        assert!(active.detail_view(9, &root, contains, stamp).is_none());

        let new_stamp = stamp.plus(Duration::from_millis(20));
        let last = Snapshot {
            generation: 7, title: "Synthetic B".into(), can_next: false, can_previous: true, ..first.clone()
        };
        let last_path = PathBuf::from("disc-1/silent-b.flac");
        assert!(!active.worker_clock_readback(5, &grant, first.generation,
            Some(first.clone()), &relative, Some(values), new_stamp));
        assert!(active.worker_clock_readback(5, &grant, last.generation,
            Some(last.clone()), &last_path, Some(values), new_stamp));
        assert!(active.pending.is_none());
        let after = active.detail_view(2, &root, |view| view.matches_track(&root, &root.join(&last_path)), new_stamp).unwrap();
        assert!(!after.confirms_detail_control(&first, Transport::Next));
        assert!(!after.confirms_detail_control(&last, Transport::Next));
        assert!(after.confirms_detail_control(&last, Transport::Previous));
        assert!(!after.confirms_detail_control(&Snapshot { can_previous: false, ..last.clone() }, Transport::Previous));
    }

    #[test]
    fn w44_transport_is_bound_to_observed_track_and_buttons() {
        let view = Snapshot {
            app_id: 1,
            title: "fixture".into(),
            paused: false,
            can_next: true,
            can_previous: false,
            generation: 3,
        };
        assert!(admitted(&view, 3, Transport::Pause));
        for a in [Transport::Stop, Transport::Pause, Transport::Next] {
            assert!(!admitted(&view, 2, a));
        }
        assert!(!admitted(&view, 3, Transport::Previous));
        assert!(!admitted(&view, 3, Transport::Resume));
    }
    #[test]
    fn w52_same_path_install_refresh_retires_the_old_soundtrack_grant() {
        let grant = Grant {
            owner: 4, epoch: 5, catalog_turn: 1, app_id: 9,
            root: "fixture".into(), installed: (100, Some(1), None),
        };
        let mut active = Some(Active::new(grant.clone(), 8));
        retain_grant(&mut active, |g| Some(g.clone()));
        assert_eq!(active.as_ref().map(|a| a.token), Some(8));
        retain_grant(&mut active, |g| Some(Grant { installed: (100, Some(2), None), ..g.clone() }));
        assert!(active.is_none());
        retain_grant(&mut active, |_| Some(grant));
        assert!(active.is_none());
    }

    #[test]
    fn w44_old_worker_cannot_retire_new_account_grant() {
        let g = Grant {
            owner: 4,
            epoch: 5,
            catalog_turn: 1,
            app_id: 9,
            root: "fixture".into(),
            installed: (100, Some(1), None),
        };
        let s = Arc::new(Mutex::new(Some(Active::new(g, 8))));
        retire(&s, 7);
        assert!(current(&s, 8));
        retire(&s, 8);
        assert!(!current(&s, 8));
    }

    #[test]
    fn m30zb_worker_settles_seek_and_player_pending_before_natural_eof() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-1/track-01.flac");
        let base_settings = PlayerSettings {
            mix: PlayerMix { volume: Some(50), muted: Some(false) },
            repeat: RepeatMode::Off,
            shuffle: false,
            album: true,
            can_shuffle: true,
        };
        let snap = |generation, paused| Snapshot {
            app_id: 4, title: "Synthetic Track".into(), paused,
            can_next: true, can_previous: true, generation,
        };
        let vals = |pos| ClockValues::new(Some(pos), Some(60_000), true);

        // Repeat All, Repeat One, and Album continuation after Repeat/Shuffle/Volume/Mute
        // and Seek must settle on worker readback alone, without any UI published_view_at call.
        for (intent, repeat_from, expected_repeat, expected_after) in [
            (PlaybackIntent::Album, RepeatMode::Off, RepeatMode::All, Some(0)),
            (PlaybackIntent::Album, RepeatMode::All, RepeatMode::One, Some(1)),
            (PlaybackIntent::Single, RepeatMode::Off, RepeatMode::One, Some(0)),
        ] {
            let mut plan = PlaybackPlan::new(if intent == PlaybackIntent::Album { 2 } else { 1 });
            plan.repeat = repeat_from;
            let idx = if intent == PlaybackIntent::Album { 1 } else { 0 };
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at.mono;
            let at = |ms| ClockStamp {
                mono: start + Duration::from_millis(ms),
                boot: Some(Duration::from_millis(1_000 + ms)),
            };
            active.grant_seen_at = at(0);
            let initial = PlayerSettings {
                repeat: repeat_from,
                album: intent == PlaybackIntent::Album,
                can_shuffle: intent == PlaybackIntent::Album,
                ..base_settings
            };
            assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(10_000)), at(1)));
            assert!(active.worker_settings_readback(5, &grant, 6, initial, at(1)));

            let action = Transport::Player(SettingChange::Repeat { from: repeat_from });
            active.pending = Some(PendingTransport { generation: 6, action, queued_at: at(2), started_at: None });
            assert!(active.begin_pending_at(6, action, at(2)));
            // Unconfirmed worker poll does not settle before deadline.
            assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(10_100)), at(10)));
            assert!(active.worker_settings_readback(5, &grant, 6, initial, at(10)));
            assert!(active.pending.is_some());
            assert!(!active.album_end_is_current(5, &grant, at(11)));
            // Wrong token/grant cannot publish settings or settle pending.
            let reached = PlayerSettings { repeat: expected_repeat, ..initial };
            assert!(!active.worker_settings_readback(9, &grant, 6, reached, at(10)));
            assert!(!active.worker_settings_readback(5, &Grant { epoch: 9, ..grant.clone() }, 6, reached, at(10)));
            assert!(active.pending.is_some());
            // Matching worker readback + settings settles pending with zero UI calls.
            plan.repeat = expected_repeat;
            assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(10_200)), at(20)));
            assert!(active.worker_settings_readback(5, &grant, 6, reached, at(20)));
            assert!(active.pending.is_none());
            active.grant_seen_at = at(25);
            assert!(active.claim_album_end(5, &grant, at(30)));
            assert_eq!(plan.after(intent, idx), expected_after);
        }

        // Unreached player setting (e.g. refused volume/mute) and Seek (both confirmed and
        // post-deadline) plus refused Pause/Resume also settle via worker readback alone.
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at.mono;
        let at = |ms| ClockStamp {
            mono: start + Duration::from_millis(ms),
            boot: Some(Duration::from_millis(1_000 + ms)),
        };
        active.grant_seen_at = at(0);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(10_000)), at(1)));
        assert!(active.worker_settings_readback(5, &grant, 6, base_settings, at(1)));

        // Confirmed seek settles in worker_clock_readback alone.
        let seek = Transport::Seek(40_000);
        active.pending = Some(PendingTransport { generation: 6, action: seek, queued_at: at(2), started_at: None });
        assert!(active.begin_pending_at(6, seek, at(2)));
        let ticket = active.pending.unwrap();
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(40_000)), at(5)));
        assert!(active.pending.is_some(), "unaccepted seek must not settle early");
        active.note_seek_accepted(5, &grant, ticket, 10_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(40_000)), at(10)));
        assert!(active.worker_settings_readback(5, &grant, 6, base_settings, at(10)));
        assert!(active.pending.is_none() && active.seek_basis.is_none());

        // Post-deadline unreached volume setting settles in worker_settings_readback alone.
        let vol = Transport::Player(SettingChange::Volume { from: 50, to: 60 });
        active.pending = Some(PendingTransport { generation: 6, action: vol, queued_at: at(20), started_at: None });
        assert!(active.begin_pending_at(6, vol, at(20)));
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(40_100)), at(50)));
        assert!(active.worker_settings_readback(5, &grant, 6, base_settings, at(50)));
        assert!(active.pending.is_some());
        let vol_deadline = at(20 + FRESH.as_millis() as u64);
        active.grant_seen_at = vol_deadline;
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(41_000)), vol_deadline));
        assert!(active.worker_settings_readback(5, &grant, 6, base_settings, vol_deadline));
        assert!(active.pending.is_none());

        // Refused Pause settles at deadline in worker_readback alone.
        let pause_t = vol_deadline.plus(Duration::from_millis(10));
        active.grant_seen_at = pause_t;
        active.pending = Some(PendingTransport { generation: 6, action: Transport::Pause, queued_at: pause_t, started_at: None });
        assert!(active.begin_pending_at(6, Transport::Pause, pause_t));
        let toggle_ticket = active.pending.unwrap();
        assert!(active.reject_toggle(5, &grant, toggle_ticket, pause_t));
        let early = pause_t.plus(Duration::from_millis(20));
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, true)), path, Some(vals(41_020)), early));
        assert!(active.pending.is_some());
        let pause_deadline = pause_t.plus(FRESH);
        active.grant_seen_at = pause_deadline;
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap(6, false)), path, Some(vals(42_000)), pause_deadline));
        assert!(active.pending.is_none() && active.rejected_toggle.is_none());

        // Started Seek/Player EOF retirement helpers match exact identity and never drop Pause or unstarted tickets.
        let unstarted = PendingTransport { generation: 6, action: Transport::Seek(59_999), queued_at: pause_deadline, started_at: None };
        active.pending = Some(unstarted);
        assert!(!active.retire_started_for_eof(5, &grant, 6));
        assert!(!active.retire_ticket(9, &grant, unstarted));
        assert!(active.retire_ticket(5, &grant, unstarted));
        assert!(active.pending.is_none());
        let started_pause = PendingTransport { generation: 6, action: Transport::Pause, queued_at: pause_deadline, started_at: Some(pause_deadline) };
        active.pending = Some(started_pause);
        assert!(!active.retire_started_for_eof(5, &grant, 6));
        assert!(active.retire_ticket(5, &grant, started_pause));
        let started_seek = PendingTransport { generation: 6, action: Transport::Seek(59_999), queued_at: pause_deadline, started_at: Some(pause_deadline) };
        active.pending = Some(started_seek);
        assert!(active.retire_started_for_eof(5, &grant, 6));
        assert!(active.pending.is_none());

        // Album EOF can now be claimed with zero UI published_view_at calls.
        let plan = PlaybackPlan::new(2);
        assert_eq!(plan.after(PlaybackIntent::Album, 0), Some(1));
        assert!(active.claim_album_end(5, &grant, pause_deadline.plus(Duration::from_millis(10))));
    }

    #[test]
    fn m30zb_album_end_grant_expires_across_boottime_suspend() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-1/track.flac");
        let snap = Snapshot {
            app_id: 4, title: "Fixture".into(), paused: false,
            can_next: true, can_previous: true, generation: 6,
        };
        let vals = ClockValues::new(Some(10_000), Some(60_000), true);

        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at.mono;
        let at = |mono_ms, boot_ms| ClockStamp {
            mono: start + Duration::from_millis(mono_ms),
            boot: Some(Duration::from_millis(boot_ms)),
        };
        active.grant_seen_at = at(0, 1_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(vals), at(5, 1_005)));

        // Within FRESH in both monotonic and boottime: grant is current.
        assert!(active.album_end_is_current(5, &grant, at(20, 1_500)));
        // Monotonic advanced only 20 ms, but CLOCK_BOOTTIME jumped 10 s across suspend.
        let after_suspend = at(20, 11_000);
        assert!(!active.album_end_is_current(5, &grant, after_suspend));
        assert!(!active.claim_album_end(5, &grant, after_suspend));
        assert!(active.view.is_some(), "expired claim must not mutate active view");

        // Even if claim_album_end succeeded right before suspend (EOF cold startup),
        // rechecking album_end_is_current after wake fails closed before unpause.
        assert!(active.claim_album_end(5, &grant, at(15, 1_500)));
        assert!(!active.album_end_is_current(5, &grant, after_suspend));
        // Refreshing the grant after wake restores validity.
        active.grant_seen_at = after_suspend;
        assert!(active.album_end_is_current(5, &grant, after_suspend.plus(Duration::from_millis(10))));

        // All other grant-expiry checks also reject a CLOCK_BOOTTIME suspend jump.
        let mut active = Active::new(grant.clone(), 5);
        active.grant_seen_at = at(0, 1_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(vals), at(1, 1_001)));
        // defer_album_end_for_skip expires across boottime jump even with fresh queued_at/view.
        active.view = Some((snap.clone(), after_suspend));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Next, queued_at: after_suspend, started_at: None,
        });
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, after_suspend));

        // reject_toggle expires across boottime jump.
        let mut active = Active::new(grant.clone(), 5);
        active.grant_seen_at = at(0, 1_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(vals), at(1, 1_001)));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Pause, queued_at: at(2, 1_002), started_at: None,
        });
        assert!(active.begin_pending_at(6, Transport::Pause, at(2, 1_002)));
        let toggle = active.pending.unwrap();
        assert!(!active.reject_toggle(5, &grant, toggle, after_suspend));
        assert!(active.reject_toggle(5, &grant, toggle, at(10, 1_010)));

        // skip_ticket_current / reject_skip_preflight / worker_readback(rejected_skip) expire across boottime jump.
        let mut active = Active::new(grant.clone(), 5);
        active.grant_seen_at = at(0, 1_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(vals), at(1, 1_001)));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Next, queued_at: at(2, 1_002), started_at: None,
        });
        assert!(active.begin_pending_at(6, Transport::Next, at(2, 1_002)));
        let skip = active.pending.unwrap();
        assert!(!active.skip_ticket_current(5, &grant, skip, after_suspend));
        assert!(!active.reject_skip_preflight(5, &grant, skip, after_suspend));
        assert!(active.reject_skip_preflight(5, &grant, skip, at(5, 1_005)));
        assert!(!active.worker_readback(5, &grant, Some(snap.clone()), after_suspend));

        // claim_paused_seek_reload also expires across boottime jump.
        let mut active = Active::new(grant.clone(), 5);
        active.grant_seen_at = at(0, 1_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(Snapshot { paused: true, ..snap }), path, Some(vals), at(1, 1_001)));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Seek(59_999), queued_at: at(2, 1_002), started_at: None,
        });
        assert!(active.begin_pending_at(6, Transport::Seek(59_999), at(2, 1_002)));
        let seek_ticket = active.pending.unwrap();
        assert!(!active.claim_paused_seek_reload(5, &grant, 6, Some(seek_ticket), after_suspend));
        assert!(active.claim_paused_seek_reload(5, &grant, 6, Some(seek_ticket), at(10, 1_010)));
    }

    #[test]
    fn m34p_qam_projects_one_current_worker_without_playback_or_metadata() {
        let grant = Grant { owner: 1, epoch: 3, catalog_turn: 7, app_id: 8,
            root: "fixture".into(), installed: (1, None, None) };
        let mut active = Active::new(grant.clone(), 11);
        let at = active.grant_seen_at;
        let next = at.plus(Duration::from_millis(20));
        let later = next.plus(Duration::from_millis(20));
        let same_title = Snapshot { app_id: 8, title: "Fixture".into(), paused: false,
            can_next: true, can_previous: false, generation: 6 };
        let ticket = QamPending { token: 11, app_id: 8, generation: 6, may_switch: false };
        assert!(active.qam_readback(at).is_none(), "idle is not unknown");
        assert!(active.worker_readback(11, &grant, Some(same_title.clone()), at));
        active.pending = Some(PendingTransport { generation: 6, action: Transport::Pause,
            queued_at: at, started_at: None });
        assert!(active.begin_pending(6, Transport::Pause, at));
        assert!(active.worker_readback(11, &grant, None, next));
        assert!(matches!(active.qam_readback(next), Some(QamReadback::Waiting(QamWait::Pending(t))) if t == ticket));
        assert!(active.note_output_unknown(11, &grant, 6, next));
        assert!(matches!(active.qam_readback(next),
            Some(QamReadback::Waiting(QamWait::OutputUnknown(Some(t)))) if t == ticket));
        assert!(active.pending.is_some(), "observation neither retries nor settles Pause");
        let ready = Snapshot { paused: true, ..same_title.clone() };
        assert!(active.worker_readback(11, &grant, Some(ready.clone()), later));
        assert!(matches!(active.qam_readback(later),
            Some(QamReadback::Ready { token: 11, snapshot }) if snapshot == ready));
        assert!(active.pending.is_none());
        assert!(active.worker_readback(11, &grant, None, later));
        assert!(active.qam_readback(later).is_none(), "read failure alone is not output unknown");
        assert!(active.note_output_unknown(11, &grant, 6, later));
        assert!(matches!(active.qam_readback(later),
            Some(QamReadback::Waiting(QamWait::OutputUnknown(None)))));
        assert!(active.qam_readback(later.plus(FRESH + Duration::from_millis(1))).is_none());
        assert!(active.close_readback(6));
        assert!(!active.note_output_unknown(11, &grant, 6, later));
        assert!(active.qam_readback(later).is_none(), "retired generation cannot revive");

        let other = Grant { app_id: 9, ..grant.clone() };
        let mut slot = Some(active);
        retain_grant(&mut slot, |_| Some(other.clone()));
        assert!(slot.is_none(), "a superseded grant carries no status or focus ticket");
        let mut replacement = Active::new(other.clone(), 21);
        let stamp = replacement.grant_seen_at;
        assert!(!replacement.note_output_unknown(11, &grant, 6, stamp));
        assert!(replacement.qam_readback(stamp).is_none());
        let same_name = Snapshot { app_id: 9, generation: 7, ..same_title };
        assert!(replacement.worker_readback(21, &other, Some(same_name.clone()), stamp));
        assert!(matches!(replacement.qam_readback(stamp),
            Some(QamReadback::Ready { token: 21, snapshot }) if snapshot == same_name));
    }

    #[test]
    fn m31x_output_unknown_reports_with_pending_and_allows_exact_generation_stop() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-1/track.flac");
        let snap = Snapshot {
            app_id: 4, title: "Fixture".into(), paused: false,
            can_next: true, can_previous: true, generation: 6,
        };
        let vals = ClockValues::new(Some(10_000), Some(60_000), true);
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at.mono;
        let at = |mono_ms, boot_ms| ClockStamp {
            mono: start + Duration::from_millis(mono_ms),
            boot: Some(Duration::from_millis(boot_ms)),
        };
        active.grant_seen_at = at(0, 1_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap), path, Some(vals), at(1, 1_001)));
        assert!(!active.output_unconfirmed_at(at(2, 1_002)));

        // Output drops while a Pause/Resume command is pending: output_unknown is still recorded
        // and reported, and Stop for the exact latest generation is admitted while other actions are rejected.
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Pause, queued_at: at(2, 1_002), started_at: Some(at(2, 1_002)),
        });
        assert!(active.worker_clock_readback(5, &grant, 6, None, path, None, at(3, 1_003)));
        assert!(!active.note_output_unknown(9, &grant, 6, at(3, 1_003)));
        assert!(!active.note_output_unknown(5, &Grant { epoch: 9, ..grant.clone() }, 6, at(3, 1_003)));
        assert!(!active.note_output_unknown(5, &grant, 7, at(3, 1_003)));
        assert!(active.note_output_unknown(5, &grant, 6, at(3, 1_003)));

        assert!(active.output_unconfirmed_at(at(10, 1_010)));
        assert!(active.admits_transport(6, Transport::Stop, at(10, 1_010)));
        assert!(!active.admits_transport(0, Transport::Stop, at(10, 1_010)));
        assert!(!active.admits_transport(5, Transport::Stop, at(10, 1_010)));
        assert!(!active.admits_transport(7, Transport::Stop, at(10, 1_010)));
        for denied_action in [
            Transport::Pause,
            Transport::Resume,
            Transport::Next,
            Transport::Previous,
            Transport::Seek(20_000),
            Transport::Player(SettingChange::Mute { from: false }),
        ] {
            assert!(!active.admits_transport(6, denied_action, at(10, 1_010)));
        }

        // Across CLOCK_BOOTTIME suspend jump, stale output_unknown expires and no longer admits Stop.
        assert!(!active.output_unconfirmed_at(at(15, 5_000)));
        assert!(!active.admits_transport(6, Transport::Stop, at(15, 5_000)));

        // Without pending, output_unknown also reports and admits Stop for exact generation.
        active.retire_pending();
        active.grant_seen_at = at(20, 5_005);
        assert!(active.worker_clock_readback(5, &grant, 6, None, path, None, at(20, 5_005)));
        assert!(active.note_output_unknown(5, &grant, 6, at(20, 5_005)));
        assert!(active.output_unconfirmed_at(at(25, 5_010)));
        assert!(active.admits_transport(6, Transport::Stop, at(25, 5_010)));
        assert!(matches!(active.detail_view(4, &grant.root, |_| false, at(25, 5_010)),
            Some(DetailReadback::OutputAbsent(6))));
        assert!(active.detail_view(5, &grant.root, |_| false, at(25, 5_010)).is_none());
        assert!(active.detail_view(4, Path::new("other-root"), |_| false, at(25, 5_010)).is_none());
        assert!(active.detail_view(4, &grant.root, |_| false, at(26, 9_000)).is_none());
        let restored = Snapshot { app_id: 4, title: "Fixture".into(), paused: true,
            can_next: true, can_previous: true, generation: 6 };
        active.grant_seen_at = at(26, 9_000);
        assert!(active.worker_clock_readback(5, &grant, 6, Some(restored), path, Some(vals), at(27, 9_001)));
        assert!(matches!(active.detail_view(4, &grant.root, |clock| clock.matches_track(&grant.root, &grant.root.join(path)), at(28, 9_002)),
            Some(DetailReadback::Ready(s, _, _)) if s.paused && s.generation == 6));
    }

    #[test]
    fn m31x_eof_settles_unstarted_repeat_and_shuffle_plan_changes() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-2/last.flac");
        let snap = Snapshot {
            app_id: 4, title: "Last Track".into(), paused: false,
            can_next: false, can_previous: true, generation: 6,
        };
        let vals = ClockValues::new(Some(59_900), Some(60_000), true);
        let base_settings = PlayerSettings {
            mix: PlayerMix { volume: Some(50), muted: Some(false) },
            repeat: RepeatMode::Off,
            shuffle: false,
            album: true,
            can_shuffle: true,
        };

        let setup = |repeat: RepeatMode, shuffle: bool, album: bool| {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at.mono;
            let at = move |mono_ms, boot_ms| ClockStamp {
                mono: start + Duration::from_millis(mono_ms),
                boot: Some(Duration::from_millis(boot_ms)),
            };
            active.grant_seen_at = at(0, 1_000);
            assert!(active.worker_clock_readback(5, &grant, 6, Some(snap.clone()), path, Some(vals), at(1, 1_001)));
            let settings = PlayerSettings {
                repeat,
                shuffle,
                album,
                can_shuffle: album,
                ..base_settings
            };
            assert!(active.worker_settings_readback(5, &grant, 6, settings, at(1, 1_001)));
            (active, at)
        };

        // 1. Unstarted Repeat Off -> All on album last track settles and lets claim_album_end wrap.
        let (mut active, at) = setup(RepeatMode::Off, false, true);
        let change = SettingChange::Repeat { from: RepeatMode::Off };
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Player(change), queued_at: at(2, 1_002), started_at: None,
        });
        assert_eq!(active.take_unstarted_plan_change_for_eof(5, &grant, 6, at(3, 1_003)), Some(change));
        assert!(active.pending.is_none());
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, at(3, 1_003)));
        assert!(active.claim_album_end(5, &grant, at(4, 1_004)));

        // 2. Unstarted Shuffle false -> true settles and lets claim_album_end advance.
        let (mut active, at) = setup(RepeatMode::Off, false, true);
        let shuffle = SettingChange::Shuffle { from: false };
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Player(shuffle), queued_at: at(2, 1_002), started_at: None,
        });
        assert_eq!(active.take_unstarted_plan_change_for_eof(5, &grant, 6, at(3, 1_003)), Some(shuffle));
        assert!(active.pending.is_none());
        assert!(active.claim_album_end(5, &grant, at(4, 1_004)));

        // 3. Rejects non-plan actions, started tickets, wrong token/grant/gen, and CLOCK_BOOTTIME suspend.
        for (action, started) in [
            (Transport::Player(SettingChange::Volume { from: 50, to: 60 }), false),
            (Transport::Player(SettingChange::Mute { from: false }), false),
            (Transport::Next, false),
            (Transport::Pause, false),
            (Transport::Player(SettingChange::Repeat { from: RepeatMode::Off }), true),
        ] {
            let (mut active, at) = setup(RepeatMode::Off, false, true);
            active.pending = Some(PendingTransport {
                generation: 6,
                action,
                queued_at: at(2, 1_002),
                started_at: started.then(|| at(2, 1_002)),
            });
            assert_eq!(active.take_unstarted_plan_change_for_eof(5, &grant, 6, at(3, 1_003)), None);
            assert!(active.pending.is_some());
        }

        let (mut active, at) = setup(RepeatMode::Off, false, true);
        active.pending = Some(PendingTransport {
            generation: 6,
            action: Transport::Player(SettingChange::Repeat { from: RepeatMode::Off }),
            queued_at: at(2, 1_002),
            started_at: None,
        });
        assert_eq!(active.take_unstarted_plan_change_for_eof(9, &grant, 6, at(3, 1_003)), None);
        assert_eq!(active.take_unstarted_plan_change_for_eof(5, &Grant { epoch: 9, ..grant.clone() }, 6, at(3, 1_003)), None);
        assert_eq!(active.take_unstarted_plan_change_for_eof(5, &grant, 7, at(3, 1_003)), None);
        assert_eq!(active.take_unstarted_plan_change_for_eof(5, &grant, 6, at(5, 5_000)), None);
        assert!(active.close_readback(6));
        assert_eq!(active.take_unstarted_plan_change_for_eof(5, &grant, 6, at(4, 1_004)), None);
    }

    #[test]
    fn m31x_detail_view_keeps_awaiting_across_skip_cold_start_and_isolates_albums() {
        let root = PathBuf::from("synthetic/album-a");
        let other_root = PathBuf::from("synthetic/album-b");
        let disc1 = Path::new("Disc 1/01.flac");
        let disc2 = Path::new("Disc 2/01.flac");
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: root.clone(), installed: (1, None, None),
        };
        let vals = ClockValues::new(Some(5_000), Some(180_000), true);
        let contains_album = |clock: &TrackClockView| {
            [disc1, disc2].iter().any(|p| clock.matches_track(&root, &root.join(p)))
        };

        for action in [Transport::Next, Transport::Previous] {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at.mono;
            let at = |mono_ms, boot_ms| ClockStamp {
                mono: start + Duration::from_millis(mono_ms),
                boot: Some(Duration::from_millis(boot_ms)),
            };
            active.grant_seen_at = at(0, 1_000);
            let snap1 = Snapshot {
                app_id: 4, title: "Disc 1 Track".into(), paused: false,
                can_next: true, can_previous: true, generation: 6,
            };
            assert!(active.worker_clock_readback(5, &grant, 6, Some(snap1.clone()), disc1, Some(vals), at(1, 1_001)));

            // Enqueue and start skip (simulating Playing::cmd clearing view & clock immediately).
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: at(2, 1_002), started_at: None,
            });
            assert!(active.begin_pending_at(6, action, at(2, 1_002)));
            active.view = None;
            active.clock = None;

            // Even with clock=None right after cmd and after close_readback, same album keeps Awaiting.
            assert!(matches!(
                active.detail_view(4, &root, contains_album, at(50, 1_050)),
                Some(DetailReadback::Awaiting(a)) if a == action
            ));
            assert!(active.close_readback(6));
            assert!(matches!(
                active.detail_view(4, &root, contains_album, at(100, 1_100)),
                Some(DetailReadback::Awaiting(a)) if a == action
            ));

            // New child starts (generation 7) and polls unconfirmed output before PipeWire is ready:
            // latest_generation advances to 7 while pending is still generation 6; detail_view stays Awaiting.
            active.grant_seen_at = at(2_000, 3_000);
            assert!(active.worker_clock_readback(5, &grant, 7, None, disc2, None, at(2_000, 3_000)));
            assert!(matches!(
                active.detail_view(4, &root, contains_album, at(2_500, 3_500)),
                Some(DetailReadback::Awaiting(a)) if a == action
            ));

            // Different app_id or different album root is strictly isolated.
            assert!(active.detail_view(99, &root, contains_album, at(2_500, 3_500)).is_none());
            assert!(active.detail_view(4, &other_root, contains_album, at(2_500, 3_500)).is_none());

            // Within 4s budget (inclusive) stays Awaiting; past 4s (or CLOCK_BOOTTIME jump) returns None.
            active.grant_seen_at = at(4_002, 5_002);
            assert!(matches!(
                active.detail_view(4, &root, contains_album, at(4_002, 5_002)),
                Some(DetailReadback::Awaiting(a)) if a == action
            ));
            assert!(active.detail_view(4, &root, contains_album, at(4_003, 5_003)).is_none());
            assert!(active.detail_view(4, &root, contains_album, at(2_500, 6_000)).is_none());

            // Expired grant_seen_at rejects Awaiting even within 4s skip budget.
            active.grant_seen_at = at(0, 1_000);
            assert!(active.detail_view(4, &root, contains_album, at(2_500, 3_500)).is_none());

            // Once generation 7 publishes confirmed cross-disc readback, detail_view returns Ready.
            active.grant_seen_at = at(3_000, 4_000);
            let snap2 = Snapshot {
                app_id: 4, title: "Disc 2 Track".into(), paused: false,
                can_next: true, can_previous: true, generation: 7,
            };
            assert!(active.worker_clock_readback(5, &grant, 7, Some(snap2), disc2, Some(vals), at(3_000, 4_000)));
            assert!(matches!(
                active.detail_view(4, &root, contains_album, at(3_010, 4_010)),
                Some(DetailReadback::Ready(s, c, _)) if s.generation == 7 && c.matches_track(&root, &root.join(disc2))
            ));
        }

        // Unstarted skip or non-skip pending with clock=None must not return Awaiting.
        for (action, started) in [
            (Transport::Next, false),
            (Transport::Pause, true),
            (Transport::Seek(10_000), true),
        ] {
            let mut active = Active::new(grant.clone(), 5);
            let now = active.grant_seen_at;
            active.latest_generation = Some(6);
            active.pending = Some(PendingTransport {
                generation: 6,
                action,
                queued_at: now,
                started_at: started.then_some(now),
            });
            assert!(active.detail_view(4, &root, contains_album, now).is_none());
        }
    }

    // The old M52V tests keep their exact outcomes, now backed by the
    // shared production arbitration. None of them admits a Pause carry.
    fn m52v_arbitrate_natural_eof(
        active: &mut Active, token: u64, grant: &Grant, generation: u64, now: ClockStamp,
    ) -> (bool, Option<SettingChange>) {
        let (action, change) = active.arbitrate_natural_eof(token, grant, generation, now);
        assert_ne!(action, NaturalEofAction::Advance { start_paused: true });
        (action == NaturalEofAction::DeferSkip, change)
    }

    fn m52v_fixture(paused: bool) -> (Grant, Active, ClockStamp) {
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        let mut active = Active::new(grant.clone(),5);
        let start=active.grant_seen_at;
        assert!(active.worker_clock_readback(5,&grant,6,Some(Snapshot{app_id:4,
            title:"Synthetic".into(),paused,can_next:true,can_previous:true,generation:6}),
            Path::new("fixture-a"),Some(ClockValues::new(Some(59_400),Some(60_000),true)),
            start.plus(Duration::from_millis(1))));
        (grant,active,start)
    }
    fn m52v_enqueue(a: &mut Active, action: Transport, at: ClockStamp) -> PendingTransport {
        assert!(a.admits_transport(6,action,at));
        let mut queued=None;
        assert!(enqueue_transport(a,6,action,at,|token,ticket|{
            assert_eq!(token,5); queued=Some(ticket); true
        }));
        queued.unwrap()
    }
    #[test]
    fn m52v_queued_near_end_seek_does_not_destroy_album_intent_when_eof_wins() {
        for (intent, repeat, index, expected) in [
            (PlaybackIntent::Album,RepeatMode::Off,0,Some(1)),
            (PlaybackIntent::Album,RepeatMode::All,2,Some(0)),
            (PlaybackIntent::Single,RepeatMode::One,1,Some(1)),
            (PlaybackIntent::Single,RepeatMode::Off,1,None),
        ] {
            for action in [Transport::Seek(59_999),Transport::QamScrub{target_ms:59_999,duration_ms:60_000,token:5}] {
                let (grant,mut a,start)=m52v_fixture(false);
                let at=|ms| start.plus(Duration::from_millis(ms));
                let queued=m52v_enqueue(&mut a,action,at(2));
                assert!(a.qam_readback(at(3)).is_some());
                assert!(!a.retire_started_for_eof(5,&grant,6),"not started, do not pretend seek executed");
                assert_eq!(m52v_arbitrate_natural_eof(&mut a,5,&grant,6,at(4)),(false,None));
                assert!(a.pending.is_none(),"EOF won before queued seek: do not strand album intent");
                assert!(a.seek_basis.is_none());
                assert!(a.consume_pending(queued,at(5)).is_none());
                let mut plan=PlaybackPlan::new(3);plan.repeat=repeat;
                assert_eq!(plan.after(intent,index),expected);
                if expected.is_some(){
                    assert!(a.claim_album_end(5,&grant,at(6)));
                    assert!(a.worker_clock_readback(5,&grant,7,Some(Snapshot{
                        app_id:4,title:"Synthetic".into(),paused:false,can_next:true,can_previous:true,generation:7
                    }),Path::new("fixture-b"),Some(ClockValues::new(Some(0),Some(60_000),true)),at(7)));
                    assert!(!a.worker_clock_readback(5,&grant,6,None,Path::new("fixture-a"),None,at(8)));
                    assert_eq!(a.clock_view(at(9)).unwrap().position_ms,Some(0));
                }
            }
        }
    }
    #[test]
    fn m52v_terminal_seek_rpc_retires_readback_before_next_pause_or_route_reentry() {
        for action in [Transport::Seek(59_999),Transport::QamScrub{target_ms:59_999,duration_ms:60_000,token:5}] {
            let (grant,mut a,start)=m52v_fixture(false);
            let at=|ms| start.plus(Duration::from_millis(ms));
            let queued=m52v_enqueue(&mut a,action,at(2));
            let ticket=a.consume_pending(queued,at(3)).unwrap();
            assert!(a.retire_ticket(5,&grant,ticket),"real worker SeekOutcome::Eof path");
            a.note_seek_accepted(5,&grant,ticket,59_400); // Late acknowledgement cannot reopen it.
            assert!(a.pending.is_none() && a.seek_basis.is_none());
            assert!(a.clock_view(at(4)).is_none(),"terminal seek must not republish ended clock between cmd/update");
            for action in [Transport::Next,Transport::Pause,Transport::Seek(1)] {
                assert!(!a.admits_transport(6,action,at(4)));
            }
            assert!(a.detail_view(4,&grant.root,|_|true,at(4)).is_none());
            assert!(!a.worker_clock_readback(5,&grant,6,Some(Snapshot{
                app_id:4,title:"Synthetic".into(),paused:false,can_next:true,can_previous:true,generation:6
            }),Path::new("fixture-a"),Some(ClockValues::new(Some(59_999),Some(60_000),true)),at(5)));
            assert!(a.claim_album_end(5,&grant,at(6)));
            assert_eq!(PlaybackPlan::new(3).after(PlaybackIntent::Album,0),Some(1));
        }
    }
    #[test]
    fn m52v_manual_next_after_confirmed_seek_defers_exactly_once_and_stale_receipts_cannot_retarget() {
        let (grant,mut a,start)=m52v_fixture(false);
        let at=|ms|start.plus(Duration::from_millis(ms));
        let queued=m52v_enqueue(&mut a,Transport::Seek(59_999),at(2));
        let seek=a.consume_pending(queued,at(3)).unwrap();
        a.note_seek_accepted(5,&grant,seek,59_400);
        let read=|a:&mut Active,generation,pos,t| a.worker_clock_readback(5,&grant,generation,Some(Snapshot{
            app_id:4,title:"Synthetic".into(),paused:false,can_next:true,can_previous:true,generation
        }),Path::new(if generation==6{"fixture-a"}else{"fixture-b"}),Some(ClockValues::new(Some(pos),Some(60_000),true)),at(t));
        assert!(read(&mut a,6,59_999,4));
        assert!(a.pending.is_none());
        let queued_next=m52v_enqueue(&mut a,Transport::Next,at(5));
        a.note_seek_accepted(5,&grant,seek,59_400);
        assert!(a.seek_basis.is_none());
        assert_eq!(m52v_arbitrate_natural_eof(&mut a,5,&grant,6,at(6)),(true,None));
        assert_eq!(a.pending,Some(queued_next));
        let next=a.consume_pending(queued_next,at(7)).unwrap();
        let plan=PlaybackPlan::new(3);
        assert_eq!(plan.skip_target(PlaybackIntent::Album,0,next.action),Some(1));
        assert!(a.close_readback(6));
        assert!(read(&mut a,7,0,8));
        assert!(!read(&mut a,6,59_999,9));
        assert_eq!(m52v_arbitrate_natural_eof(&mut a,5,&grant,6,at(10)),(false,None));
        assert_eq!(a.clock_view(at(11)).unwrap().generation,7);
        assert!(a.consume_pending(queued_next,at(12)).is_none());
    }
    #[test]
    fn m52v_paused_end_seek_reloads_same_entry_and_old_generation_stays_closed() {
        let (grant,mut a,start)=m52v_fixture(true);
        let at=|ms|start.plus(Duration::from_millis(ms));
        let queued=m52v_enqueue(&mut a,Transport::Seek(59_999),at(2));
        let ticket=a.consume_pending(queued,at(3)).unwrap();
        a.note_seek_accepted(5,&grant,ticket,59_400);
        assert!(a.claim_paused_seek_reload(5,&grant,6,Some(ticket),at(4)));
        assert!(!a.worker_clock_readback(5,&grant,6,None,Path::new("fixture-a"),None,at(5)));
        assert!(a.worker_clock_readback(5,&grant,7,Some(Snapshot{app_id:4,title:"Synthetic".into(),paused:true,
            can_next:true,can_previous:true,generation:7}),Path::new("fixture-a"),
            Some(ClockValues::new(Some(0),Some(60_000),true)),at(6)));
        assert!(a.published_view_at(at(7)).unwrap().paused);
        assert!(!a.claim_paused_seek_reload(5,&grant,6,Some(ticket),at(8)));
        assert_eq!(a.clock_view(at(9)).unwrap().generation,7);
    }
    #[test]
    fn m52v_replaced_album_rejects_old_seek_and_eof() {
        let (grant,mut a,start)=m52v_fixture(false);
        let at=|ms|start.plus(Duration::from_millis(ms));
        let queued=m52v_enqueue(&mut a,Transport::Seek(59_999),at(2));
        let seek=a.consume_pending(queued,at(3)).unwrap();
        let mut replacement=grant.clone();replacement.app_id=9;
        let mut slot=Some(a);retain_grant(&mut slot,|_|Some(replacement.clone()));
        assert!(slot.is_none());
        let mut next=Active::new(replacement.clone(),10);
        next.grant_seen_at=at(4);
        assert!(next.worker_clock_readback(10,&replacement,7,Some(Snapshot{app_id:9,title:"Synthetic".into(),
            paused:false,can_next:true,can_previous:true,generation:7}),Path::new("fixture-b"),
            Some(ClockValues::new(Some(0),Some(60_000),true)),at(5)));
        next.note_seek_accepted(5,&grant,seek,59_400);
        assert!(!next.retire_ticket(5,&grant,seek));
        assert_eq!(m52v_arbitrate_natural_eof(&mut next,5,&grant,6,at(6)),(false,None));
        assert_eq!(next.clock_view(at(7)).unwrap().generation,7);
    }


    // The timestamps are a purely synthetic timeline; no worker process or
    // media is initialized. Use the exact seek -> matching readback -> Pause.
    fn m53c_pause_fixture(
        action: Transport, phase: u8,
    ) -> (Grant, Active, ClockStamp, PendingTransport, PendingTransport) {
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        let mut a = Active::new(grant.clone(), 5);
        // A deterministically advancing virtual boottime, even on Windows.
        let start = ClockStamp { mono: Instant::now(), boot: Some(Duration::from_secs(50)) };
        let at = |ms| start.plus(Duration::from_millis(ms));
        a.grant_seen_at = start;
        assert!(a.worker_clock_readback(5, &grant, 6, Some(Snapshot {
            app_id: 4, title: "Synthetic".into(), paused: false, can_next: true,
            can_previous: true, generation: 6,
        }), Path::new("fixture-a"), Some(ClockValues::new(Some(59_400), Some(60_000), true)), at(1)));
        let queued = m52v_enqueue(&mut a, action, at(2));
        let seek = a.consume_pending(queued, at(3)).unwrap();
        a.note_seek_accepted(5, &grant, seek, 59_400);
        assert!(a.worker_clock_readback(5, &grant, 6, Some(Snapshot {
            app_id: 4, title: "Synthetic".into(), paused: false,
            can_next: true, can_previous: true, generation: 6,
        }), Path::new("fixture-a"), Some(ClockValues::new(Some(59_999), Some(60_000), true)), at(4)));
        assert!(a.pending.is_none() && a.seek_basis.is_none());
        let mut pause = m52v_enqueue(&mut a, Transport::Pause, at(5));
        if phase != 0 {
            pause = a.consume_pending(pause, at(6)).unwrap();
            assert!(a.transport_write_current(5, &grant, pause, at(7)));
            // phase 1: no confirming independent readback yet.
            // phase 2: matched old-peer refusal, not a new-player start receipt.
            if phase == 2 {
                assert!(a.reject_toggle(5, &grant, pause, at(8)));
            }
        }
        (grant, a, start, seek, pause)
    }

    #[test]
    fn m53c_residual_pause_after_confirmed_seek_carries_only_startup_mode() {
        for seek in [Transport::Seek(59_999), Transport::QamScrub {
            target_ms: 59_999, duration_ms: 60_000, token: 5,
        }] {
            for phase in 0..=2 {
                let (grant, mut a, start, old_seek, pause) = m53c_pause_fixture(seek, phase);
                let at = |ms| start.plus(Duration::from_millis(ms));
                assert!(a.published_view_at(at(9)).is_none());
                assert!(matches!(a.detail_view(4, &grant.root, |_| true, at(9)),
                    Some(DetailReadback::Awaiting(Transport::Pause))));
                assert!(matches!(a.qam_readback(at(9)), Some(QamReadback::Waiting(_))));
                assert_eq!(a.pending, Some(pause));
                assert_eq!(a.arbitrate_natural_eof(5, &grant, 6, at(10)),
                    (NaturalEofAction::Advance { start_paused: true }, None));
                assert!(a.pending.is_none() && a.seek_basis.is_none() && a.rejected_toggle.is_none());
                assert_eq!(a.closed_generation, Some(6));
                assert!(a.clock_view(at(11)).is_none());
                assert!(a.detail_view(4, &grant.root, |_| true, at(11)).is_none());
                assert!(a.qam_readback(at(11)).is_none());
                assert_eq!(a.arbitrate_natural_eof(5, &grant, 6, at(12)),
                    (NaturalEofAction::Advance { start_paused: true }, None));
                assert!(!a.claim_natural_eof(5, &grant, 6, false, at(12)));
                assert!(a.claim_natural_eof(5, &grant, 6, true, at(12)));
                // The old seek acknowledgment and queued/started Pause can
                // never act on the retired peer or be retargeted.
                a.note_seek_accepted(5, &grant, old_seek, 59_400);
                assert!(a.consume_pending(pause, at(13)).is_none());
                assert!(!a.retire_ticket(5, &grant, pause));
                assert!(!a.transport_write_current(5, &grant, pause, at(13)));
                assert!(!a.reject_toggle(5, &grant, pause, at(13)));
                let snapshot = |generation, paused| Snapshot {
                    app_id: 4, title: "Synthetic".into(), paused,
                    can_next: true, can_previous: true, generation,
                };
                assert!(!a.worker_clock_readback(5, &grant, 6, Some(snapshot(6, true)),
                    Path::new("fixture-a"), Some(ClockValues::new(Some(59_999), Some(60_000), true)), at(14)));
                assert!(a.clock_view(at(14)).is_none());
                // A real successor must publish its own paused readback.
                assert!(a.worker_clock_readback(5, &grant, 7, Some(snapshot(7, true)),
                    Path::new("fixture-b"), Some(ClockValues::new(Some(0), Some(60_000), true)), at(15)));
                assert!(a.published_view_at(at(16)).unwrap().paused);
                assert!(matches!(a.detail_view(4, &grant.root, |_| true, at(16)),
                    Some(DetailReadback::Ready(ref view, ref clock, _)) if view.paused && clock.generation == 7));
                assert!(matches!(a.qam_readback(at(16)), Some(QamReadback::Ready { token: 5, snapshot })
                    if snapshot.paused && snapshot.generation == 7));
                assert!(a.admits_transport(7, Transport::Resume, at(16)));
                assert!(!a.admits_transport(7, Transport::Pause, at(16)));
                assert!(!a.admits_transport(6, Transport::Resume, at(16)));
                assert_eq!(a.arbitrate_natural_eof(5, &grant, 6, at(17)),
                    (NaturalEofAction::Stop, None));
                assert!(!a.worker_clock_readback(5, &grant, 6, None, Path::new("fixture-a"), None, at(18)));
                assert_eq!(a.clock_view(at(19)).unwrap().generation, 7);
            }
        }
    }

    #[test]
    fn m53c_stale_or_replaced_pause_never_carries_or_admits_audible_successor() {
        for boot_jump in [false, true] {
            let (grant, mut a, _, _, pause) = m53c_pause_fixture(Transport::Seek(59_999), 0);
            let original = pause.queued_at;
            // Renew only the grant. A stale or incompatible clock cannot
            // use its old Pause to start a new generation, even paused.
            let now = if boot_jump {
                ClockStamp { mono: original.mono + Duration::from_millis(1),
                    boot: Some(original.boot.unwrap() + FRESH + Duration::from_millis(1)) }
            } else { original.plus(FRESH + Duration::from_millis(1)) };
            a.grant_seen_at = now;
            assert_eq!(a.arbitrate_natural_eof(5, &grant, 6, now),
                (NaturalEofAction::Stop, None));
            assert_eq!(a.closed_generation, Some(6));
            assert!(!a.claim_natural_eof(5, &grant, 6, false, now));
            assert!(!a.transport_write_current(5, &grant, pause, now));
            let _ = a.published_view_at(now); // an expired queued press may be reaped by UI.
            assert_eq!(a.arbitrate_natural_eof(5, &grant, 6, now), (NaturalEofAction::Stop, None));
            assert!(!a.claim_natural_eof(5, &grant, 6, false, now));
            assert!(!a.claim_natural_eof(5, &grant, 6, true, now));
        }

        let (grant, mut a, start, _, pause) = m53c_pause_fixture(Transport::Seek(59_999), 0);
        let now = start.plus(Duration::from_millis(8));
        let mut replacement = grant.clone();
        replacement.epoch += 1;
        for (token, g, generation) in [(9, &grant, 6), (5, &replacement, 6), (5, &grant, 7)] {
            assert_eq!(a.arbitrate_natural_eof(token, g, generation, now), (NaturalEofAction::Stop, None));
            assert_eq!(a.pending, Some(pause));
            assert!(a.closed_generation.is_none());
        }
        let mut slot = Some(a);
        retain_grant(&mut slot, |_| Some(replacement));
        assert!(slot.is_none(), "exit/replacement revokes the original handoff");
    }

    #[test]
    fn m53c_background_pause_witness_is_not_fabricated_by_stale_view_or_absent_output() {
        let (grant, mut a, start, _, pause) = m53c_pause_fixture(Transport::Seek(59_999), 1);
        let now = start.plus(Duration::from_millis(9));
        assert!(a.worker_clock_readback(5, &grant, 6, None, Path::new("fixture-a"), None, now));
        assert!(a.note_output_unknown(5, &grant, 6, now));
        assert!(a.clock_view(now).is_none());
        assert_eq!(a.pending, Some(pause));
        assert_eq!(a.arbitrate_natural_eof(5, &grant, 6, now),
            (NaturalEofAction::Stop, None));
        assert!(a.view.is_none());
        assert!(!a.claim_album_end(5, &grant, now));
    }

}
