//! Managed, target-bound native game relative input. No global mouse,
//! no device discovery authority, and no virtual-pointer fallback.
//! The root observer owns the pad lease; only this private Wayland worker
//! owns the compositor connection. The sampler's sink never calls pad APIs.
use super::recording_scope::{self, Key as CandidateKey, ManagedPeer};
use client::pads::{
    GyroForegroundLease, GyroInputEndpoint, GyroLastWrite, GyroLayerWitness, GyroOutputReceipt,
    GyroRelativePending, GyroTargetRelativeSink,
};
use std::{
    io::{self, Read, Write}, os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd},
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Release, AcqRel}}, mpsc},
    thread, time::{Duration, Instant},
};
use tokio::runtime::Builder;
use std::{fs::File, sync::Weak};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    protocol::{wl_callback, wl_registry}};

mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../packaging/odin3/experiments/aurora-game-input-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../packaging/odin3/experiments/aurora-game-input-v1.xml");
}
use protocol::aurora_game_input_v1::{AuroraGameInputV1 as Input, Event as Notice, Request as WireRequest};

const OBSERVE_EVERY: Duration=Duration::from_millis(25);
const OBSERVE_DEADLINE: Duration=Duration::from_millis(45);
const FOCUS_MAX_AGE: Duration=Duration::from_millis(80);
const ROOT_MAX_AGE: Duration=Duration::from_millis(90);
const MOVE_BUDGET: Duration=Duration::from_millis(12);
const RETRY: Duration=Duration::from_millis(150);
const START_TIMEOUT: Duration=Duration::from_secs(1);
const MAX_DELTA: u32=2048;
// Covers revoke before waiting on the observer/lease lock. Old workers and
// sink clones cannot reacquire after any root revocation.
static ROOT_REVOCATION:AtomicU64=AtomicU64::new(0);
// Independent of the observer/lease mutex: root invalidation wakes the exact
// worker before waiting for any pad cleanup. Neither a signal nor a timeout
// is a grant, receipt, heartbeat, or new deadline.
static ROOT_WAKE: Mutex<Weak<Shared>> = Mutex::new(Weak::new());

struct Wake(File);
impl Wake {
    fn new() -> io::Result<Self> {
        // SAFETY: a successful eventfd returns a new, owned Linux fd.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        Ok(Self(unsafe { File::from_raw_fd(fd) }))
    }

    fn notify(&self) -> io::Result<()> {
        loop {
            match (&self.0).write(&1u64.to_ne_bytes()) {
                Ok(8) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()), // already readable
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
                Ok(_) => return Err(invalid()),
            }
        }
    }

    fn clear(&self) -> io::Result<()> {
        let mut buf = [0; 8];
        loop {
            match (&self.0).read(&mut buf) {
                Ok(8) => return Ok(()), // coalesced notifications; the queue/gates carry state
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
                Ok(_) => return Err(invalid()),
            }
        }
    }
}


fn invalid()->io::Error{io::Error::other("managed game input unavailable or revoked")}
fn recent(at:Instant,now:Instant,max:Duration)->bool{
    now.checked_duration_since(at).is_some_and(|age|age<max)
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Key { owner:u64, login:u64, app:u32, launch:u64 }
impl Key {
    fn new(owner:u64,login:u64,app:u32,launch:u64)->Option<Self>{
        (owner!=0 && login!=0 && app!=0 && launch!=0).then_some(Self{owner,login,app,launch})
    }
    fn candidate(self)->CandidateKey{CandidateKey{owner:self.owner,app:self.app,launch:self.launch}}
    /// The account itself stays in this process. Compositor receives an
    /// opaque launch stamp and independently pins the exact PID birth/cgroup.
    fn instance(self,pid:u32,born:u64)->Option<String>{
        (pid>1 && born!=0).then(||format!("{:016x}-{:016x}-{:08x}-{:016x}",self.login,self.launch,pid,born))
    }
}

#[derive(Clone,Debug,PartialEq,Eq)]
struct Target { epoch:u32, surface:u32, seat:u32, instance:String }
#[derive(Clone,Debug)]
struct FocusReceipt { target:Target, serial:u32, sent_at:Instant }
impl FocusReceipt {
    fn fresh(&self,now:Instant)->bool{recent(self.sent_at,now,FOCUS_MAX_AGE)}
}

/// At most one observe in flight, tied to the request's actual send time.
/// A duplicate/unsolicited/late serial is not a new foreground observation.
struct Observations {
    instance:String, pending:Option<Instant>, current:Option<FocusReceipt>, last_serial:u32,
}
impl Observations {
    fn new(instance:String)->Self{Self{instance,pending:None,current:None,last_serial:0}}
    fn begin(&mut self,now:Instant)->bool{
        if self.pending.is_some(){return false;}
        self.pending=Some(now);true
    }
    fn accept(&mut self,epoch:u32,surface:u32,seat:u32,serial:u32,instance:String,now:Instant)->bool{
        let Some(sent_at)=self.pending.take() else{return false;};
        if epoch==0 || surface==0 || seat==0 || serial==0 || serial<=self.last_serial
            || instance!=self.instance || !recent(sent_at,now,OBSERVE_DEADLINE){return false;}
        let target=Target{epoch,surface,seat,instance};
        // Compositor must revoke before replacing a target. Never auto-follow
        // a different surface, seat or epoch on an existing object.
        if self.current.as_ref().is_some_and(|old|old.target!=target){return false;}
        self.last_serial=serial;
        self.current=Some(FocusReceipt{target,serial,sent_at});true
    }
}

struct Shared {
    live:AtomicBool,
    wake:Wake,
    root_generation:u64,
    started:Instant,
    heartbeat_ns:AtomicU64,
    focus:Mutex<Option<FocusReceipt>>,
    cursor_peer: OnceLock<ManagedPeer>,
    cursor_process: OnceLock<(u32,u64)>,
    cursor_lifetime: Arc<()>,
    cursor_query: AtomicU64,
}
impl Shared {
    fn new()->io::Result<Self>{Ok(Self{live:AtomicBool::new(true),wake:Wake::new()?,root_generation:ROOT_REVOCATION.load(Acquire),
        started:Instant::now(),heartbeat_ns:AtomicU64::new(0),focus:Mutex::new(None),
        cursor_peer: OnceLock::new(),cursor_process:OnceLock::new(),cursor_lifetime:Arc::new(()), cursor_query: AtomicU64::new(0)})}
    fn heartbeat_deadline(&self) -> Instant {
        self.started + Duration::from_nanos(self.heartbeat_ns.load(Acquire)) + ROOT_MAX_AGE
    }
    fn ns(&self,now:Instant)->Option<u64>{u64::try_from(now.checked_duration_since(self.started)?.as_nanos()).ok()}
    fn live(&self,now:Instant)->bool{
        let last=self.heartbeat_ns.load(Acquire);
        // A concurrent heartbeat may be after the caller's captured instant.
        // Use a fresh monotonic timestamp, never extend the stored heartbeat.
        self.live.load(Acquire) && self.root_generation!=u64::MAX
            && self.root_generation==ROOT_REVOCATION.load(Acquire)
            && self.ns(now.max(Instant::now())).and_then(|n|n.checked_sub(last))
                .is_some_and(|age|u128::from(age)<ROOT_MAX_AGE.as_nanos())
            && self.live.load(Acquire) && self.root_generation==ROOT_REVOCATION.load(Acquire)
    }
    fn touch(&self){
        if self.live.load(Acquire) && let Some(ns)=self.ns(Instant::now()){self.heartbeat_ns.store(ns,Release);}
    }
    fn close_gate(&self, gate: &AtomicBool) {
        gate.store(false, Release);
        if self.wake.notify().is_err() { self.retire(); }
    }
    fn retire(&self){
        // Irreversible atomic cancellation even if a metadata lock is held.
        // The sampler may be under its own lock; never wait on this one.
        self.live.store(false,Release);
        let _ = self.wake.notify();
        if let Ok(mut focus)=self.focus.try_lock(){*focus=None;}
    }
    fn current(&self,now:Instant)->Option<FocusReceipt>{
        if !self.live(now){return None;}
        let focus=self.focus.try_lock().ok()?.as_ref().filter(|r|r.fresh(now.max(Instant::now()))).cloned()?;
        self.live(now).then_some(focus)
    }
    fn same(&self,target:&Target,now:Instant)->bool{
        self.current(now).is_some_and(|r| &r.target==target)
    }
    /// Display-only proof, taken without waiting on the compositor worker.
    /// At the poll boundary require the exact original observation. A later
    /// paint may use that still-fresh ticket after a monotonic refresh on
    /// the very same object/target, never after a revoke or a new target.
    fn retains_focus_ticket(&self, ticket: &FocusReceipt, exact: bool, now: Instant) -> bool {
        let Ok(focus) = self.focus.try_lock() else { return false; };
        let now = now.max(Instant::now());
        let matched = ticket.fresh(now) && focus.as_ref().is_some_and(|current| {
            let same = current.serial == ticket.serial && current.sent_at == ticket.sent_at;
            let refresh = !exact && current.serial > ticket.serial && current.sent_at >= ticket.sent_at;
            current.target == ticket.target && current.fresh(now) && (same || refresh)
        });
        matched && self.live(now)
    }
    fn publish(&self,observation:Option<FocusReceipt>){
        if !self.live(Instant::now()){return;}
        if let Ok(mut focus)=self.focus.lock(){
            if self.live(Instant::now()){*focus=observation;}
        }else{self.retire();}
    }
}

struct Motion {
    target:Target,
    dx:i32,dy:i32,
    deadline:Instant,
    gate:Arc<AtomicBool>,
    layer_current:Option<GyroLayerWitness>,
    reply:mpsc::SyncSender<Option<Instant>>,
}
impl Motion {
    fn allowed(&self,shared:&Shared,now:Instant)->bool{
        if now >= self.deadline || !self.gate.load(Acquire) || (self.dx == 0 && self.dy == 0)
            || self.dx.unsigned_abs() > MAX_DELTA || self.dy.unsigned_abs() > MAX_DELTA {
            return false;
        }
        // A live pad layer is not game focus. ROOT can retire this worker while
        // the witness runs, before the active lease drops and closes its gate.
        if let Some(current) = &self.layer_current
            && (!shared.same(&self.target, now) || !current()) {
            return false;
        }
        shared.same(&self.target, now) && self.gate.load(Acquire) && Instant::now() < self.deadline
    }
}

/// Runs under the sampler's output mutex: no receive wait, lease calls,
/// blocking send, reentrancy, or retry. The existing 12ms deadline now
/// bounds the worker and receipt rather than blocking an 8.33ms sample.
fn relative_sink(shared:Arc<Shared>,sender:mpsc::SyncSender<Motion>,target:Target,gate:Arc<AtomicBool>)->GyroTargetRelativeSink{
    Arc::new(move |dx,dy,layer_current|{
        let now = Instant::now();
        let deadline = now.checked_add(MOVE_BUDGET)?;
        let (reply, proof) = mpsc::sync_channel(1);
        let motion = Motion { target: target.clone(), dx, dy, deadline, gate: gate.clone(), layer_current: layer_current.clone(), reply };
        if !motion.allowed(&shared, now) || sender.try_send(motion).is_err() || shared.wake.notify().is_err() {
            gate.store(false, Release); shared.retire(); return None;
        }
        Some(GyroRelativePending::new(deadline, proof, gate.clone()).with_layer_witness(layer_current))
    })
}

struct PendingMove { motion:Motion, seq:u32, ack:Option<bool> }
impl PendingMove {
    fn accept_ack(&mut self,epoch:u32,seq:u32,delivered:u32)->bool{
        if self.ack.is_some() || epoch!=self.motion.target.epoch || seq!=self.seq || delivered>1{return false;}
        self.ack=Some(delivered==1);true
    }
}

struct Wire {
    shared:Arc<Shared>,
    global:Option<u32>,
    proxy:Option<Input>,
    registry_done:bool,
    observations:Observations,
    pending:Option<PendingMove>,
    next_seq:u32,
    published_serial:u32,
}
impl Wire {
    fn fail(&mut self){
        self.shared.retire();
        if let Some(pending) = self.pending.take() {
            pending.motion.gate.store(false, Release);
            let _ = pending.motion.reply.try_send(None);
        }
    }
    /// Publish only after the full dispatch batch; Focus then Revoke, or Ack
    /// then Revoke in one batch must not hand a positive receipt to the host.
    fn settle(&mut self)->io::Result<()>{
        let now=Instant::now();
        if !self.shared.live(now){self.fail();return Err(invalid());}
        if self.observations.pending.is_some_and(|when|!recent(when,now,OBSERVE_DEADLINE)){
            self.fail();return Err(invalid());
        }
        let observation=self.observations.current.as_ref().filter(|r|r.fresh(now));
        let serial=observation.map_or(0,|r|r.serial);
        if serial!=self.published_serial{
            self.shared.publish(observation.cloned());
            self.published_serial=serial;
        }
        if self.pending.as_ref().is_some_and(|p|!p.motion.allowed(&self.shared,now)){
            self.fail();return Err(invalid());
        }
        if self.pending.as_ref().is_some_and(|p|p.ack.is_some()){
            let p=self.pending.take().expect("ack for current pending");
            let at = Instant::now();
            // Exact compositor relative enqueue only, not game consumption.
            let proof = (p.ack == Some(true) && p.motion.allowed(&self.shared, at)).then_some(at);
            let sent = p.motion.reply.try_send(proof).is_ok();
            if proof.is_none() || !sent {
                p.motion.gate.store(false, Release);
                self.fail(); return Err(invalid());
            }
        }
        Ok(())
    }
    fn submit(&mut self,motion:Motion)->io::Result<()>{
        let proxy=self.proxy.clone();
        self.submit_with(motion,|request|{
            proxy.as_ref().ok_or_else(invalid)?.send_request(request).map_err(|_|invalid())
        })
    }
    fn submit_with(&mut self,motion:Motion,send:impl FnOnce(WireRequest)->io::Result<()>)->io::Result<()>{
        if self.pending.is_some() || !motion.allowed(&self.shared,Instant::now()){
            motion.gate.store(false, Release); let _=motion.reply.try_send(None);self.fail();return Err(invalid());
        }
        let Some(seq)=self.next_seq.checked_add(1).filter(|n|*n!=0) else{
            motion.gate.store(false, Release); let _=motion.reply.try_send(None);self.fail();return Err(invalid());
        };
        self.next_seq=seq;
        let epoch=motion.target.epoch;
        let request=WireRequest::Move{epoch,seq,dx:motion.dx,dy:motion.dy};
        self.pending=Some(PendingMove{motion,seq,ack:None});
        if self.pending.as_ref().is_none_or(|p|!p.motion.allowed(&self.shared,Instant::now())){
            self.fail();return Err(invalid());
        }
        if let Err(err)=send(request){
            self.fail();return Err(err);
        }
        Ok(())
    }
    fn flush_with(&mut self,flush:impl FnOnce()->io::Result<()>)->io::Result<()>{
        let now=Instant::now();
        if !self.shared.live(now) || self.pending.as_ref().is_some_and(|p|!p.motion.allowed(&self.shared,now)){
            self.fail();return Err(invalid());
        }
        if let Err(err)=flush(){
            self.fail();return Err(err);
        }
        Ok(())
    }
}
impl Dispatch<wl_registry::WlRegistry,()> for Wire{
    fn event(s:&mut Self,registry:&wl_registry::WlRegistry,event:wl_registry::Event,
        _: &(),_:&Connection,q:&QueueHandle<Self>){
        match event{
            wl_registry::Event::Global{name,interface,version} if interface=="aurora_game_input_v1"=>{
                if version<1 || s.global.is_some(){s.fail();return;}
                s.global=Some(name);s.proxy=Some(registry.bind(name,1,q,()));
            }
            wl_registry::Event::GlobalRemove{name} if s.global==Some(name)=>s.fail(),
            _=>{}
        }
    }
}
impl Dispatch<wl_callback::WlCallback,()> for Wire{
    fn event(s:&mut Self,_:&wl_callback::WlCallback,_:wl_callback::Event,
        _: &(),_:&Connection,_:&QueueHandle<Self>){s.registry_done=true;}
}
impl Dispatch<Input,()> for Wire{
    fn event(s:&mut Self,proxy:&Input,event:Notice,_:&(),_:&Connection,_:&QueueHandle<Self>){
        if !s.shared.live(Instant::now()){s.fail();return;}
        if s.proxy.as_ref()!=Some(proxy){s.fail();return;}
        let ok=match event{
            Notice::Focus{epoch,surface,seat,serial,launch_instance}=>{
                s.observations.accept(epoch,surface,seat,serial,launch_instance,Instant::now())
            }
            Notice::Ack{epoch,seq,delivered}=>{
                s.pending.as_mut().is_some_and(|p|p.accept_ack(epoch,seq,delivered))
            }
            // Even stale/unknown revoke is terminal. No newer scene may
            // inherit this object, grant, input queue or motion history.
            Notice::Revoked{..}=>false,
            _=>false, // includes unavailable and unknown notices
        };
        if !ok{s.fail();}
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Ready { display: bool, wake: bool }
impl Ready {
    fn before_local(self, read_display: impl FnOnce() -> io::Result<()>) -> io::Result<bool> {
        if self.display { read_display()?; }
        Ok(self.wake)
    }
}

fn wait_ready(display: BorrowedFd<'_>, wake: &Wake, until: Instant) -> io::Result<Ready> {
    let mut fds = [
        libc::pollfd { fd: display.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake.0.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        let timeout = libc::timespec { tv_sec: remaining.as_secs() as _, tv_nsec: remaining.subsec_nanos() as _ };
        // SAFETY: both borrowed fds stay open, fds/timeout live for this call.
        let ready = unsafe { libc::ppoll(fds.as_mut_ptr(), 2, &timeout, std::ptr::null()) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted { continue; } // same absolute deadline
            return Err(error);
        }
        if fds.iter().any(|fd| fd.revents & !libc::POLLIN != 0) { return Err(invalid()); }
        return Ok(Ready { display: fds[0].revents != 0, wake: fds[1].revents != 0 });
    }
}

impl Wire {
    fn wait_deadline(&self, next: Instant) -> Instant {
        let mut at = self.observations.pending
            .map_or(next, |sent| sent + OBSERVE_DEADLINE)
            .min(self.shared.heartbeat_deadline());
        if self.published_serial != 0 && let Some(focus) = &self.observations.current {
            at = at.min(focus.sent_at + FOCUS_MAX_AGE);
        }
        if let Some(p) = &self.pending { at = at.min(p.motion.deadline); }
        at
    }
}

// Dispatch wire events (including revocations) before acting on any local
// command, even if both fds become readable together. Only settle after the
// entire batch; clearing the counter does not consume or authorize a motion.
fn receive_until(conn:&Connection, queue:&mut EventQueue<Wire>, state:&mut Wire, until:Instant)->io::Result<bool>{
    let mut activity = false;
    loop {
        activity |= queue.dispatch_pending(state).map_err(|_|invalid())? != 0;
        if !state.shared.live(Instant::now()) { return Err(invalid()); }
        let Some(guard) = queue.prepare_read() else { continue };
        let ready = wait_ready(conn.as_fd(), &state.shared.wake, if activity { Instant::now() } else { until })?;
        if ready.before_local(|| {
            guard.read().map_err(|_|invalid())?;
            queue.dispatch_pending(state).map_err(|_|invalid())?;
            Ok(())
        })? { state.shared.wake.clear()?; }
        state.settle()?;
        return Ok(activity || ready.wake || ready.display);
    }
}

fn pump(conn:&Connection,queue:&mut EventQueue<Wire>,state:&mut Wire,next:Instant)->io::Result<()>{
    // Read already-available revokes before flushing even buffered moves.
    let active = receive_until(conn, queue, state, Instant::now())?;
    state.flush_with(|| { queue.flush().map_err(|_| invalid())?; Ok(()) })?;
    if !active {
        let until = state.wait_deadline(next);
        receive_until(conn, queue, state, until)?;
    }
    Ok(())
}

/// The detached worker owns this guard from its entry until the end of
/// its body, including early Err and unwinding. ROOT heartbeat touches
/// cannot revive its Shared; a later worker will own a different Arc.
struct WorkerRetirement<'a>(&'a Shared);
impl Drop for WorkerRetirement<'_> {
    fn drop(&mut self) { self.0.retire(); }
}

fn retire_on_worker_exit(shared: &Shared, body: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let _retirement = WorkerRetirement(shared);
    body()
}

struct Worker {
    shared:Arc<Shared>,
    commands:mpsc::SyncSender<Motion>,
}
impl Worker {
    fn spawn(key:Key)->io::Result<Self>{
        let shared=Arc::new(Shared::new()?);
        *ROOT_WAKE.lock().unwrap_or_else(|e|e.into_inner()) = Arc::downgrade(&shared);
        let (commands,incoming)=mpsc::sync_channel(1);
        let work=shared.clone();
        thread::Builder::new().name("odin-game-input".into()).spawn(move||{
            let _=retire_on_worker_exit(&work, || run(key,&work,incoming));
        })?;
        Ok(Self{shared,commands})
    }
}
impl Drop for Worker{fn drop(&mut self){self.shared.retire();}}

fn run(key:Key,shared:&Arc<Shared>,incoming:mpsc::Receiver<Motion>)->io::Result<()>{
    // Existing authenticated launcher/compositor peer checks (sibling PID
    // birth, socket peer credentials) and read-only tree/output/seat
    // candidate. This does NOT open/capture any frame, require a recording
    // grant or grant IMU authority. Only private Focus notices can do so.
    let rt=Builder::new_current_thread().enable_io().enable_time().build()?;
    let peer=ManagedPeer::current().ok_or_else(invalid)?;
    let candidate=rt.block_on(recording_scope::inspect(key.candidate(),&peer)).ok_or_else(invalid)?;
    let pid=candidate.scene.view.pid;
    let instance=key.instance(pid,candidate.scene.started).ok_or_else(invalid)?;
    let socket=rt.block_on(peer.connect_display()).ok_or_else(invalid)?;
    if !shared.live(Instant::now()){return Err(invalid());}
    // Compare the exact original compositor lifetime again on the optional
    // read-only IPC path. The Wayland object remains the sole motion owner.
    let _ = shared.cursor_peer.set(peer);
    let _ = shared.cursor_process.set((pid,candidate.scene.started));
    let conn=Connection::from_socket(socket).map_err(|_|invalid())?;
    let mut queue=conn.new_event_queue::<Wire>();
    let handle=queue.handle();
    let _registry=conn.display().get_registry(&handle,());
    conn.display().sync(&handle,());
    let mut wire=Wire{shared:shared.clone(),global:None,proxy:None,registry_done:false,
        observations:Observations::new(instance),pending:None,next_seq:0,published_serial:0};
    let limit=Instant::now()+START_TIMEOUT;
    while !wire.registry_done{
        if Instant::now()>=limit{return Err(invalid());}
        pump(&conn,&mut queue,&mut wire,limit)?;
    }
    let proxy=wire.proxy.clone().ok_or_else(invalid)?;
    let mut next=Instant::now();
    let outcome=(||{
        while shared.live(Instant::now()){
            pump(&conn,&mut queue,&mut wire,next)?;
            // A command signal interrupts the full idle wait. Drain wire
            // revocations first, then submit without waiting for an observe.
            if wire.pending.is_none(){
                match incoming.try_recv(){
                    Ok(motion)=>wire.submit(motion)?,
                    Err(mpsc::TryRecvError::Empty)=>{},
                    Err(mpsc::TryRecvError::Disconnected)=>break,
                }
            }
            let now=Instant::now();
            if now>=next && wire.observations.pending.is_none(){
                if !wire.observations.begin(now){return Err(invalid());}
                proxy.observe(key.app,pid,wire.observations.instance.clone());
                next=now+OBSERVE_EVERY;
            }
        }
        Ok(())
    })();
    // Always fail closed by dropping the authenticated Wayland connection
    // and its server object. Never flush a destructor/release on shutdown:
    // the same transport may contain a buffered, now-revoked Move request.
    // The compositor's resource/client destruction revokes the exact epoch.
    wire.fail();
    outcome
}

/// Real observer integration is supplied by the current launcher root.
/// No default/synthetic owner, epoch or launch ID may reach this API.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum Availability{
    NoOwnedSession,Checking,MissingTarget,WaitingDevice,Ready(GyroOutputReceipt),
}
struct Active {
    target:Target,device:GyroInputEndpoint,serial:u32,gate:Arc<AtomicBool>,
    lease:GyroForegroundLease,
    shared:Arc<Shared>,
}
impl Drop for Active{
    fn drop(&mut self){self.shared.close_gate(&self.gate);}
}
struct Observer{
    key:Option<Key>,worker:Option<Worker>,active:Option<Active>,used_serial:u32,next:Instant,
}
impl Observer{
    fn new()->Self{Self{key:None,worker:None,active:None,used_serial:0,next:Instant::now()}}
    fn reset(&mut self){
        // Invalidate the shared sink before synchronously dropping its lease.
        if let Some(worker)=&self.worker{worker.shared.retire();}
        self.active=None;self.worker=None;self.key=None;self.used_serial=0;self.next=Instant::now();
    }
    fn retire_worker(&mut self){
        if let Some(worker)=&self.worker{worker.shared.retire();}
        self.active=None;self.worker=None;self.used_serial=0;self.next=Instant::now()+RETRY;
    }
    fn retry_due(&self, now: Instant) -> bool { now >= self.next }
    fn retire_dead_worker(&mut self, now: Instant) -> bool {
        if self.worker.as_ref().is_some_and(|w| !w.shared.live(now)) {
            self.retire_worker();
            true
        } else {
            false
        }
    }
}
fn observer()->&'static Mutex<Observer>{
    static OBSERVER:OnceLock<Mutex<Observer>>=OnceLock::new();
    OBSERVER.get_or_init(||Mutex::new(Observer::new()))
}

/// Must be called before any cover/menu/Guide/QAM/OSK/text input/modal,
/// account or launch replacement, logout, suspend, or owning root exit.
pub(crate) fn revoke(){
    let _=ROOT_REVOCATION.fetch_update(AcqRel,Acquire,|n|n.checked_add(1));
    if let Some(shared) = ROOT_WAKE.lock().unwrap_or_else(|e|e.into_inner()).upgrade() {
        shared.retire();
    }
    if let Ok(mut observer)=observer().lock(){observer.reset();}
}

/// An authenticated, current compositor foreground observation for display.
#[derive(Clone)]
pub(crate) struct ForegroundProof {
    key: Key,
    shared: Arc<Shared>,
    ticket: FocusReceipt,
}

impl ForegroundProof {
    fn verified(key: Key, current: Option<Key>, shared: Arc<Shared>, ticket: FocusReceipt, now: Instant) -> Option<Self> {
        if current != Some(key) || !shared.retains_focus_ticket(&ticket, true, now) {
            return None;
        }
        Some(Self { key, shared, ticket })
    }

    /// This cannot authorize motion or imply that any output was presented.
    pub(crate) fn matches(&self, (owner, login, app, launch): (u64, u64, u32, u64)) -> bool {
        Key::new(owner, login, app, launch) == Some(self.key)
            && self.shared.retains_focus_ticket(&self.ticket, false, Instant::now())
    }
}

/// A client request, not a claim that any particular pixels were presented.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GameCursorSource {
    SetSurface,
    SetShape,
    SetNull,
}

impl GameCursorSource {
    pub(crate) fn requested_visible(self) -> bool {
        !matches!(self, Self::SetNull)
    }
}

/// Optional, short-lived display-only result. The next sample (even a failed
/// one), a root/focus revoke, or deadline makes earlier samples unusable.
pub(crate) struct GameCursorSample {
    foreground: ForegroundProof,
    query: u64,
    sent_at: Instant,
    source: GameCursorSource,
}

impl GameCursorSample {
    pub(crate) fn source(&self, scope: (u64, u64, u32, u64)) -> Option<GameCursorSource> {
        let now = Instant::now();
        (self.foreground.shared.cursor_query.load(Acquire) == self.query
            && recent(self.sent_at, now, OBSERVE_DEADLINE)
            && self.foreground.matches(scope)
            && self.foreground.shared.cursor_query.load(Acquire) == self.query)
            .then_some(self.source)
    }
}

fn parse_game_cursor(
    seats: &serde_json::Value,
    key: Key,
    ticket: &FocusReceipt,
) -> Option<GameCursorSource> {
    let [seat] = seats.as_array()?.as_slice() else { return None };
    let note = seat.get("aurora_game_cursor")?;
    let number = |field: &str| u32::try_from(note.get(field)?.as_u64()?).ok();
    if number("version")? != 1
        || number("epoch")? != ticket.target.epoch || ticket.target.epoch == 0
        || number("surface")? != ticket.target.surface || ticket.target.surface == 0
        || number("seat")? != ticket.target.seat || ticket.target.seat == 0
        || number("app")? != key.app
        || number("serial")? < ticket.serial || ticket.serial == 0
        || note.get("instance")?.as_str()? != ticket.target.instance
    {
        return None;
    }
    match number("source")? {
        1 => Some(GameCursorSource::SetSurface),
        2 => Some(GameCursorSource::SetShape),
        3 => Some(GameCursorSource::SetNull),
        _ => None,
    }
}

impl ForegroundProof {
    /// PAD-SETS: call off the paint/input hot path; consume source(scope) on
    /// the owning frame. None (old server, missing relative-input lease, early
    /// game request, cover, IME, inactivity, loss or unknown) is not Hidden.
    /// No observation creates/renews a lease or writes a preference.
    pub(crate) async fn read_game_cursor(&self, scope: (u64, u64, u32, u64)) -> Option<GameCursorSample> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let query = self.shared.cursor_query.fetch_update(AcqRel, Acquire, |n| n.checked_add(1)).ok()? + 1;
        if !self.matches(scope) { return None; }
        let peer = self.shared.cursor_peer.get()?;
        let sent_at = Instant::now();
        let seat = tokio::time::timeout(OBSERVE_DEADLINE, async {
            // Same managed Sway process as the original Wayland receipt, not
            // an arbitrary SWAYSOCK. The compositor also authenticates the
            // original launcher via SO_PEERCRED and both live pidfds.
            let socket = std::env::var("SWAYSOCK").ok()?;
            let pid = std::env::var("AURORA_SWAY_PID").ok()?.parse().ok()?;
            if ManagedPeer::current().as_ref() != Some(peer) { return None; }
            let mut stream = super::ipc::recording_candidate_connection(&socket, pid).await.ok()?;
            if ManagedPeer::current().as_ref() != Some(peer) || !self.matches(scope) { return None; }
            const GET_SEATS: u32 = 101;
            let mut header = [0u8; 14];
            header[..6].copy_from_slice(b"i3-ipc");
            header[10..].copy_from_slice(&GET_SEATS.to_ne_bytes());
            stream.write_all(&header).await.ok()?;
            stream.read_exact(&mut header).await.ok()?;
            if &header[..6] != b"i3-ipc" || header[10..] != GET_SEATS.to_ne_bytes() {
                return None;
            }
            let len = u32::from_ne_bytes(header[6..10].try_into().ok()?);
            if !(1..=128 * 1024).contains(&len) { return None; }
            let mut body = vec![0u8; len as usize];
            stream.read_exact(&mut body).await.ok()?;
            serde_json::from_slice::<serde_json::Value>(&body).ok()
        }).await.ok()??;
        let source = parse_game_cursor(&seat, self.key, &self.ticket)?;
        let sample = GameCursorSample { foreground: self.clone(), query, sent_at, source };
        (ManagedPeer::current().as_ref() == Some(peer) && sample.source(scope).is_some())
            .then_some(sample)
    }
}

/// Exactly one bounded, demand-driven read off the paint thread. Losing the
/// owning root makes the captured publication fail even if an old task wakes.
#[derive(Default)]
pub(crate) struct CursorSampler {
    active:Option<(u64,u64,u32,u64)>, epoch:Arc<AtomicU64>,
    job:Option<tokio::task::JoinHandle<()>>, next:Option<Instant>,
}
impl CursorSampler {
    pub(crate) fn sync(&mut self, rt:&tokio::runtime::Runtime,
        live:Option<((u64,u64,u32,u64),&ForegroundProof)>) {
        let live=live.filter(|(k,proof)|proof.matches(*k) &&
            client::ActionSetSummary::local_cursor_wanted(k.0,k.1,k.2));
        let key=live.map(|(k,_)|k);
        if key!=self.active{
            if self.epoch.fetch_update(AcqRel,Acquire,|x|x.checked_add(1)).is_err(){return;}
            self.active=key;self.next=None;client::ActionSetSummary::clear_local_cursor_sample();
        }
        let Some((scope,proof))=live else{return;};
        let now=Instant::now();
        if self.job.as_ref().is_some_and(|j|!j.is_finished()) || self.next.is_some_and(|n|now<n){return;}
        self.next=now.checked_add(Duration::from_millis(30));
        let active=self.epoch.clone();let epoch=active.load(Acquire);let origin=proof.clone();
        self.job=Some(rt.spawn(async move{
            let Some(sample)=origin.read_game_cursor(scope).await else{return;};
            let Some(&peer)=origin.shared.cursor_process.get() else{return;};
            if active.load(Acquire)!=epoch || !client::Client::verify_managed_launch_process(
                scope.0,scope.1,scope.2,scope.3,peer.0,peer.1) || sample.source(scope).is_none(){return;}
            let t=&origin.ticket.target;let target=(t.epoch,t.surface,t.seat);
            let life=origin.shared.cursor_lifetime.clone();
            let read=Arc::new(move||{
                if active.load(Acquire)!=epoch{return None;}
                let seen=sample.source(scope)?;
                let left=sample.sent_at.checked_add(OBSERVE_DEADLINE)?.checked_duration_since(Instant::now())?;
                Some((seen.requested_visible(),left))
            });
            client::ActionSetSummary::publish_local_cursor_sample(scope,peer,target,life,read);
        }));
    }
}
impl Drop for CursorSampler {
    fn drop(&mut self){
        let _=self.epoch.fetch_update(AcqRel,Acquire,|x|x.checked_add(1));
        if self.active.is_some(){client::ActionSetSummary::clear_local_cursor_sample();}
    }
}

/// Separate current foreground, same-frame input status, and the exact
/// live input lease's last write. None of the three substitutes for another.
#[derive(Clone)]
pub(crate) struct PollReadback {
    pub availability: Availability,
    pub last_write: Option<GyroLastWrite>,
    pub foreground: Option<ForegroundProof>,
}

impl From<Availability> for PollReadback {
    fn from(availability: Availability) -> Self { Self { availability, last_write: None, foreground: None } }
}

/// Compatibility entry for the signed owning launcher. Use poll_readback
/// instead (not both) to inspect the separate timestamped write proof.
pub(crate) fn poll(owner:u64,login_epoch:u64,app_id:u32,playing_revision:u64,uncovered:bool)->Availability{
    poll_readback(owner, login_epoch, app_id, playing_revision, uncovered).availability
}

/// Call in owning launcher logic at least every ~25ms; uncovered grants
/// nothing and is only a revocation condition. IDs must still be fresh.
pub(crate) fn poll_readback(owner:u64,login_epoch:u64,app_id:u32,playing_revision:u64,uncovered:bool)->PollReadback{
    let Some(key)=Key::new(owner,login_epoch,app_id,playing_revision).filter(|_|uncovered) else{
        revoke();return Availability::NoOwnedSession.into();
    };
    let Ok(mut guard)=observer().lock() else{return Availability::MissingTarget.into();};
    let state = &mut *guard;
    if state.key!=Some(key){state.reset();state.key=Some(key);}
    if state.retire_dead_worker(Instant::now()){
        return Availability::MissingTarget.into();
    }
    if state.worker.is_none(){
        if !state.retry_due(Instant::now()){return Availability::MissingTarget.into();}
        state.next=Instant::now()+RETRY;
        match Worker::spawn(key){
            Ok(worker)=>{state.worker=Some(worker);return Availability::Checking.into();}
            Err(_)=>return Availability::MissingTarget.into(),
        }
    }
    let Some(worker)=state.worker.as_ref() else{return Availability::MissingTarget.into();};
    worker.shared.touch();
    let shared=worker.shared.clone();
    let commands=worker.commands.clone();
    let Some(receipt)=shared.current(Instant::now()) else{
        state.active=None;return Availability::Checking.into();
    };
    let mut readback = poll_gyro(state, &shared, commands, &receipt, key);
    // Pad work may have outlasted or invalidated the original observation.
    // Recheck the owning key, worker and exact ticket before issuing proof;
    // Shared also rechecks the root revocation generation and heartbeat.
    let current = state.worker.as_ref().filter(|worker| Arc::ptr_eq(&worker.shared, &shared))
        .and(state.key);
    readback.foreground = ForegroundProof::verified(key, current, shared, receipt, Instant::now());
    readback
}

fn poll_gyro(
    state: &mut Observer, shared: &Arc<Shared>, commands: mpsc::SyncSender<Motion>,
    receipt: &FocusReceipt, key: Key,
) -> PollReadback {
    let app_id = key.app;
    let launch=(key.owner,key.login,key.app,key.launch);
    let managed=client::pads::odin_gyro_game_endpoint(launch);
    let selected=managed.is_some();
    let Some(device)=managed.or_else(client::pads::gyro_live_endpoint).filter(|d|d.app==app_id && d.device_generation!=0 && !d.id.is_empty()) else{
        state.active=None;return Availability::WaitingDevice.into();
    };
    if state.active.as_ref().is_some_and(|a|a.target!=receipt.target || a.device!=device || !a.gate.load(Acquire)){
        state.active=None;
        state.used_serial=state.used_serial.max(receipt.serial);
        return Availability::Checking.into(); // next fresh observation, new lease and cold motion anchor
    }
    if let Some(active)=state.active.as_mut(){
        if receipt.serial>active.serial{
            if !shared.same(&receipt.target,Instant::now()) || !active.lease.renew()
                || !shared.same(&receipt.target,Instant::now()){
                state.active=None;state.used_serial=state.used_serial.max(receipt.serial);
                return Availability::Checking.into();
            }
            active.serial=receipt.serial;
            state.used_serial=receipt.serial;
        }
        let readback = active.lease.readback();
        if !shared.same(&receipt.target, Instant::now()) || !active.gate.load(Acquire) {
            state.active = None; return Availability::Checking.into();
        }
        if readback.current == GyroOutputReceipt::Unavailable {
            return Availability::Checking.into();
        }
        return PollReadback { availability: Availability::Ready(readback.current), last_write: readback.last_write, foreground: None };
    }
    if receipt.serial<=state.used_serial{return Availability::Checking.into();}
    state.used_serial=receipt.serial;
    if !shared.same(&receipt.target,Instant::now()){return Availability::Checking.into();}
    let gate=Arc::new(AtomicBool::new(true));
    let sink=relative_sink(Arc::clone(shared),commands,receipt.target.clone(),gate.clone());
    // Session revision comes from actual root launch scope; pad engine also
    // allocates a fresh grant epoch and discards retained motion on changes.
    let lease=if selected {
        // The same exact target gate guards both sampling and queue delivery.
        let owner=shared.clone();
        let target=receipt.target.clone();
        let current=gate.clone();
        client::pads::authorize_odin_gyro_game(launch,&device,(&receipt.target.instance,receipt.target.surface,receipt.target.seat),sink,
            Arc::new(move || current.load(Acquire) && owner.same(&target,Instant::now())))
    } else {
        client::pads::authorize_gyro_foreground(app_id,key.launch,device.device_generation,&device.id,Some(sink))
    };
    let Some(lease)=lease else{
        shared.close_gate(&gate);return Availability::WaitingDevice.into();
    };
    if !shared.same(&receipt.target,Instant::now()){
        shared.close_gate(&gate);drop(lease);return Availability::Checking.into();
    }
    if !selected && let Some(&(pid,born))=shared.cursor_process.get() {
        let keep=shared.clone();let observed=receipt.target.clone();let open=gate.clone();
        lease.bind_native_right_reader(key.owner,key.login,pid,born,
            Arc::new(move||open.load(Acquire) && keep.same(&observed,Instant::now())));
    }
    state.active=Some(Active{target:receipt.target.clone(),device,serial:receipt.serial,gate,lease,shared:shared.clone()});
    Availability::Checking.into()
}

#[cfg(test)]
mod tests{
    use super::*;
    fn target()->Target{Target{epoch:4,surface:7,seat:3,instance:"fixture".into()}}

    fn idle_wire(shared: Arc<Shared>) -> Wire {
        Wire { shared, global: None, proxy: None, registry_done: true,
            observations: Observations::new("fixture".into()), pending: None,
            next_seq: 0, published_serial: 0 }
    }

    #[test]
    fn w52_waiting_device_uses_original_observe_receipt_and_root_deadlines() {
        // No pad, socket, compositor, or host input. The observer still serves
        // display-only foreground proofs; do not skip it just for WaitingDevice.
        let shared = Arc::new(Shared::new().unwrap());
        let base = shared.started;
        let mut wire = idle_wire(shared.clone());
        let next = base + OBSERVE_EVERY;
        assert_eq!(wire.wait_deadline(next), base + Duration::from_millis(25));
        assert!(wire.observations.begin(base));
        // Once sent, an overdue next-observe tick must not cause a hot loop.
        assert_eq!(wire.wait_deadline(next), base + OBSERVE_DEADLINE);
        assert!(wire.observations.accept(4,7,3,1,"fixture".into(),base + Duration::from_millis(5)));
        wire.published_serial = 1;
        assert_eq!(wire.wait_deadline(next), next);
        assert_eq!(wire.wait_deadline(base + START_TIMEOUT), base + FOCUS_MAX_AGE);
        // No stale-zero spin after settle unpublishes an expired display ticket.
        wire.published_serial = 0;
        assert_eq!(wire.wait_deadline(base + START_TIMEOUT), base + ROOT_MAX_AGE);
        let (reply, _rx) = mpsc::sync_channel(1);
        let deadline = base + MOVE_BUDGET;
        wire.pending = Some(PendingMove { motion: Motion { target: target(), dx: 1, dy: 0,
            gate: Arc::new(AtomicBool::new(true)), layer_current: None, deadline, reply }, seq: 1, ack: None });
        assert_eq!(wire.wait_deadline(next), deadline);
        assert_eq!(wire.wait_deadline(base + START_TIMEOUT), deadline);
        assert!(!wire.pending.as_ref().unwrap().motion.allowed(&shared, deadline));
        assert!(!shared.live(base + ROOT_MAX_AGE));
    }

    #[test]
    fn w52_first_motion_interrupts_idle_and_simultaneous_revoke_wins() {
        // The display stand-in and wake below are unnamed in-process counters.
        // Readiness is tested with a zero-time poll; no wall-time sleeps.
        let display = Wake::new().unwrap();
        let shared = Arc::new(Shared::new().unwrap());
        let now = Instant::now();
        shared.publish(Some(FocusReceipt { target: target(), serial: 1, sent_at: now }));
        let (tx, rx) = mpsc::sync_channel(1);
        let gate = Arc::new(AtomicBool::new(true));
        let sink = relative_sink(shared.clone(), tx, target(), gate);
        let poll = || wait_ready(display.0.as_fd(), &shared.wake, Instant::now()).unwrap();
        assert_eq!(poll(), Ready { display: false, wake: false });
        let _receipt = sink(2, -1, None).expect("first motion queued without waiting");
        assert_eq!(poll(), Ready { display: false, wake: true });
        display.notify().unwrap();
        let ready = poll();
        assert_eq!(ready, Ready { display: true, wake: true });
        assert!(ready.before_local(|| { display.clear()?; shared.retire(); Ok(()) }).unwrap());
        shared.wake.clear().unwrap();
        let old = rx.try_recv().unwrap();
        assert_eq!((old.dx, old.dy), (2, -1));
        assert!(!old.allowed(&shared, now));
        assert_eq!(poll(), Ready { display: false, wake: false });
    }

    #[test]
    fn w52_local_gate_drop_and_root_retirement_wake_without_display_traffic() {
        let display = Wake::new().unwrap();
        let shared = Shared::new().unwrap();
        let gate = AtomicBool::new(true);
        shared.close_gate(&gate);
        assert!(!gate.load(Acquire));
        let poll = || wait_ready(display.0.as_fd(), &shared.wake, Instant::now()).unwrap();
        assert_eq!(poll(), Ready { display: false, wake: true });
        shared.wake.clear().unwrap();
        assert_eq!(poll(), Ready { display: false, wake: false });
        shared.retire();
        assert_eq!(poll(), Ready { display: false, wake: true });
        assert!(!shared.live(Instant::now()));
    }

    #[test]
    fn w52_observer_worker_exit_retires_even_on_error_or_unwind() {
        // Exercise the entry guard used by Worker::spawn without opening a
        // Wayland connection or enumerating a device.
        for outcome in [Ok(()), Err(invalid())] {
            let shared = Shared::new().unwrap();
            let now = Instant::now();
            shared.publish(Some(FocusReceipt { target: target(), serial: 1, sent_at: now }));
            assert!(shared.current(now).is_some());
            let expected_ok = outcome.is_ok();
            assert_eq!(retire_on_worker_exit(&shared, || outcome).is_ok(), expected_ok);
            shared.touch();
            assert!(!shared.live(Instant::now()));
            assert!(shared.current(Instant::now()).is_none());
        }

        let shared = Shared::new().unwrap();
        shared.publish(Some(FocusReceipt { target: target(), serial: 1, sent_at: Instant::now() }));
        // Retirement must invalidate atomically even when the metadata can't
        // be removed immediately. Keep the guard outside the caught unwind.
        let focus = shared.focus.lock().unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            retire_on_worker_exit(&shared, || panic!("synthetic observer unwind"))
        }));
        assert!(result.is_err());
        assert!(focus.is_some()); // try_lock did not wait or mutate the held metadata
        shared.touch();
        assert!(!shared.live(Instant::now()));
        drop(focus);
        assert!(shared.current(Instant::now()).is_none());
    }

    #[test]
    fn w52_observer_unwind_fences_late_receipts_and_allows_fresh_worker_after_retry() {
        let key = Key::new(41, 7, 42, 12).unwrap();
        let scope = (41, 7, 42, 12);
        let old = Arc::new(Shared::new().unwrap());
        let (tx, old_rx) = mpsc::sync_channel(1);
        let mut state = Observer::new();
        state.key = Some(key);
        state.worker = Some(Worker { shared: old.clone(), commands: tx });
        state.used_serial = 7;
        let ticket = FocusReceipt { target: target(), serial: 7, sent_at: Instant::now() };
        old.publish(Some(ticket.clone()));
        let proof = ForegroundProof::verified(key, Some(key), old.clone(), ticket.clone(), Instant::now()).unwrap();
        assert!(proof.matches(scope));
        assert!(!state.retire_dead_worker(Instant::now()));

        let (reply, _receipt) = mpsc::sync_channel(1);
        // Long synthetic deadline isolates the retirement check from ordinary
        // expiry; no real motion sender/transport is ever created.
        let motion = Motion { target: target(), dx: 1, dy: -2,
            deadline: Instant::now() + Duration::from_secs(1),
            gate: Arc::new(AtomicBool::new(true)), layer_current: None, reply };
        assert!(motion.allowed(&old, Instant::now()));
        state.worker.as_ref().unwrap().commands.try_send(motion).ok().unwrap();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            retire_on_worker_exit(&old, || panic!("synthetic observer unwind"))
        }));
        assert!(result.is_err());
        old.touch(); // ROOT still holding the old Worker until next poll
        let mut pending = PendingMove { motion: old_rx.try_recv().unwrap(), seq: 9, ack: None };
        assert!(pending.accept_ack(4, 9, 1));
        assert!(!pending.motion.allowed(&old, Instant::now()));
        old.publish(Some(FocusReceipt { serial: 8, sent_at: Instant::now(), ..ticket.clone() }));
        assert!(!proof.matches(scope));
        assert!(old.current(Instant::now()).is_none());

        let before = Instant::now();
        assert!(state.retire_dead_worker(before)); // same admission branch used by poll_readback
        assert!(state.worker.is_none());
        assert!(state.active.is_none());
        assert_eq!(state.key, Some(key));
        assert_eq!(state.used_serial, 0);
        assert!(state.next >= before + RETRY);
        assert!(state.next <= Instant::now() + RETRY);
        assert!(!state.retry_due(state.next - Duration::from_nanos(1)));
        assert!(state.retry_due(state.next));
        assert!(!state.retire_dead_worker(Instant::now())); // no repeated retirement

        // Simulate the original retry reaching its new worker, without a
        // thread/device. A fresh Arc and queue have no old ticket or motion;
        // a new observation can begin again at serial 1 for the same game.
        let fresh = Arc::new(Shared::new().unwrap());
        let (tx, fresh_rx) = mpsc::sync_channel(1);
        state.worker = Some(Worker { shared: fresh.clone(), commands: tx });
        assert!(fresh.current(Instant::now()).is_none());
        assert!(matches!(fresh_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let fresh_ticket = FocusReceipt { target: target(), serial: 1, sent_at: Instant::now() };
        fresh.publish(Some(fresh_ticket.clone()));
        assert!(fresh_ticket.serial > state.used_serial);
        let current = ForegroundProof::verified(key, state.key, fresh, fresh_ticket, Instant::now()).unwrap();
        assert!(current.matches(scope));
        assert!(!proof.matches(scope));
    }

    #[test]
    fn w52_cursor_only_explicit_current_lease_source_is_known() {
        use serde_json::{json, Value};
        let key = Key::new(41, 7, 42, 12).unwrap();
        let ticket = FocusReceipt { target: target(), serial: 7, sent_at: Instant::now() };
        let note = json!({"version":1,"epoch":4,"surface":7,"seat":3,"serial":7,
            "app":42,"instance":"fixture","source":1});
        let parse = |v: Value| parse_game_cursor(&v, key, &ticket);
        assert_eq!(parse(json!([{}])), None); // original server remains usable for input
        for (field, value) in [("version",json!(2)), ("epoch",json!(3)), ("surface",json!(8)),
            ("seat",json!(4)), ("serial",json!(6)), ("app",json!(41)),
            ("instance",json!("other")), ("source",json!(0)), ("source",json!(4)),
            ("source",json!("3")), ("source",json!(4294967299u64))]
        {
            let mut n = note.clone(); n[field] = value;
            assert_eq!(parse(json!([{"aurora_game_cursor":n}])), None, "{field}");
        }
        assert_eq!(parse(json!([{"aurora_game_cursor":note}, {}])), None);
        for (code, expected, visible) in [(1, GameCursorSource::SetSurface, true),
            (2, GameCursorSource::SetShape, true), (3, GameCursorSource::SetNull, false)] {
            let mut n = note.clone(); n["source"] = json!(code); n["serial"] = json!(8);
            let got = parse(json!([{"aurora_game_cursor":n}])).unwrap();
            assert_eq!(got, expected); assert_eq!(got.requested_visible(), visible);
        }
    }

    #[test]
    fn w52_cursor_sample_is_revoked_by_new_read_focus_loss_and_expiry() {
        let key = Key::new(41, 7, 42, 12).unwrap();
        let scope = (41, 7, 42, 12);
        let now = Instant::now();
        let shared = Arc::new(Shared::new().unwrap());
        let ticket = FocusReceipt { target: target(), serial: 1, sent_at: now };
        shared.publish(Some(ticket.clone()));
        shared.cursor_query.store(1, Release);
        let proof = ForegroundProof::verified(key, Some(key), shared.clone(), ticket, now).unwrap();
        let mut sample = GameCursorSample { foreground: proof, query: 1, sent_at: now,
            source: GameCursorSource::SetNull };
        assert_eq!(sample.source(scope), Some(GameCursorSource::SetNull));
        assert_eq!(sample.source((41, 8, 42, 12)), None);
        shared.cursor_query.store(2, Release);
        assert_eq!(sample.source(scope), None);
        sample.query = 2;
        sample.sent_at = now.checked_sub(OBSERVE_DEADLINE).unwrap();
        assert_eq!(sample.source(scope), None);
        sample.sent_at = now;
        shared.retire();
        assert_eq!(sample.source(scope), None);
    }

    #[test]
    fn w22_foreground_readback_needs_no_pad_and_does_not_upgrade_idle() {
        // No worker thread, device enumeration, vpad, or Wayland socket.
        let key = Key::new(41, 7, 42, 12).unwrap();
        let shared = Arc::new(Shared::new().unwrap());
        let now = Instant::now();
        let ticket = FocusReceipt { target: target(), serial: 1, sent_at: now };
        shared.publish(Some(ticket.clone()));
        let no_device: PollReadback = Availability::WaitingDevice.into();
        assert!(no_device.foreground.is_none());
        let mut no_device = no_device;
        no_device.foreground = ForegroundProof::verified(key, Some(key), shared.clone(), ticket.clone(), now);
        assert!(no_device.foreground.as_ref().is_some_and(|proof| proof.matches((41, 7, 42, 12))));
        assert_eq!(no_device.availability, Availability::WaitingDevice);
        assert_eq!(no_device.last_write, None);

        let mut idle: PollReadback = Availability::Ready(GyroOutputReceipt::Idle).into();
        let historical = GyroLastWrite {
            sequence: 1, kind: client::pads::GyroWriteKind::VirtualPadWritten, written_at: now,
        };
        idle.last_write = Some(historical);
        idle.foreground = ForegroundProof::verified(key, Some(key), shared.clone(), ticket, now);
        assert!(idle.foreground.is_some());
        assert_eq!(idle.availability, Availability::Ready(GyroOutputReceipt::Idle));
        assert_eq!(idle.last_write, Some(historical));
        shared.retire();
        assert!(!idle.foreground.as_ref().unwrap().matches((41, 7, 42, 12)));
    }

    #[test]
    fn w22_foreground_requires_same_live_ticket_key_target_and_revoke_generation() {
        let key = Key::new(41, 7, 42, 12).unwrap();
        let now = Instant::now();
        let shared = Arc::new(Shared::new().unwrap());
        let ticket = FocusReceipt { target: target(), serial: 1, sent_at: now };
        assert!(ForegroundProof::verified(key, Some(key), shared.clone(), ticket.clone(), now).is_none());
        shared.publish(Some(ticket.clone()));
        assert!(ForegroundProof::verified(key, Some(key), shared.clone(), ticket.clone(), now + FOCUS_MAX_AGE).is_none());
        let proof = ForegroundProof::verified(key, Some(key), shared.clone(), ticket.clone(), now).unwrap();
        for scope in [(0, 7, 42, 12), (40, 7, 42, 12), (41, 8, 42, 12), (41, 7, 43, 12), (41, 7, 42, 13)] {
            assert!(!proof.matches(scope));
        }
        assert!(ForegroundProof::verified(key, Key::new(41, 8, 42, 12), shared.clone(), ticket.clone(), now).is_none());

        let newer = FocusReceipt { serial: 2, ..ticket.clone() };
        shared.publish(Some(newer.clone()));
        // A newer serial is not the original observation at the poll boundary.
        assert!(ForegroundProof::verified(key, Some(key), shared.clone(), ticket.clone(), now).is_none());
        assert!(proof.matches((41, 7, 42, 12)));
        assert!(ForegroundProof::verified(key, Some(key), shared.clone(), newer.clone(), now).is_some());

        let other = FocusReceipt { target: Target { surface: 9, ..target() }, ..newer };
        shared.publish(Some(other));
        assert!(!proof.matches((41, 7, 42, 12)));
        shared.publish(None);
        assert!(!proof.matches((41, 7, 42, 12)));

        // Exercise stale root generation without touching the process-global
        // revocation counter or influencing another test's live projection.
        let fenced = Arc::new(Shared { root_generation: shared.root_generation ^ 1, ..Shared::new().unwrap() });
        *fenced.focus.lock().unwrap() = Some(ticket.clone());
        assert!(ForegroundProof::verified(key, Some(key), fenced, ticket, now).is_none());
    }
    #[test]
    fn w15_observe_needs_new_response_same_epoch_and_fresh_serial(){
        let now=Instant::now();
        let mut observe=Observations::new("fixture".into());
        assert!(!observe.accept(4,7,3,1,"fixture".into(),now));
        assert!(observe.begin(now));
        assert!(!observe.begin(now));
        assert!(observe.accept(4,7,3,1,"fixture".into(),now+Duration::from_millis(3)));
        assert!(observe.current.as_ref().unwrap().fresh(now+Duration::from_millis(79)));
        assert!(!observe.current.as_ref().unwrap().fresh(now+FOCUS_MAX_AGE));
        assert!(observe.begin(now+Duration::from_millis(25)));
        assert!(!observe.accept(4,7,3,1,"fixture".into(),now+Duration::from_millis(26)));
        assert!(observe.begin(now+Duration::from_millis(30)));
        assert!(!observe.accept(4,8,3,2,"fixture".into(),now+Duration::from_millis(31)));
        assert!(observe.begin(now+Duration::from_millis(35)));
        assert!(!observe.accept(4,7,3,3,"different".into(),now+Duration::from_millis(36)));
        assert!(observe.begin(now));
        assert!(!observe.accept(4,7,3,4,"fixture".into(),now+OBSERVE_DEADLINE));
    }
    #[test]
    fn w15_scope_restart_device_gate_and_late_ack_fail_closed(){
        let key=Key::new(41,7,42,12).unwrap();
        assert_ne!(key.instance(200,50),key.instance(200,51));
        assert_ne!(key.instance(200,50),Key::new(41,8,42,12).unwrap().instance(200,50));
        assert_ne!(key.instance(200,50),Key::new(41,7,42,13).unwrap().instance(200,50));
        assert!(Key::new(0,7,42,12).is_none());
        assert!(Key::new(41,0,42,12).is_none());
        let shared=Shared::new().unwrap();let now=Instant::now();
        shared.publish(Some(FocusReceipt{target:target(),serial:1,sent_at:now}));
        let gate=Arc::new(AtomicBool::new(true));let (reply,_rx)=mpsc::sync_channel(1);
        let motion=Motion{target:target(),dx:1,dy:-2,deadline:now+MOVE_BUDGET,gate:gate.clone(),layer_current:None,reply};
        assert!(motion.allowed(&shared,now+Duration::from_millis(1)));
        assert!(!motion.allowed(&shared,now+MOVE_BUDGET));
        let mut pending=PendingMove{motion,seq:9,ack:None};
        assert!(!pending.accept_ack(4,8,1));
        assert!(!pending.accept_ack(5,9,1));
        assert!(!pending.accept_ack(4,9,2));
        assert!(pending.accept_ack(4,9,1));
        assert!(!pending.accept_ack(4,9,1));
        gate.store(false,Release);
        assert!(!pending.motion.allowed(&shared,now+Duration::from_millis(1)));
        shared.retire();
        assert!(shared.current(now).is_none());
    }
    #[test]
    fn w17_sampler_enqueue_never_waits_for_ack_and_revocation_fences_late_wire() {
        // Pure synthetic channel; receiver cannot ACK before enqueue returns.
        let shared=Arc::new(Shared::new().unwrap());let now=Instant::now();
        shared.publish(Some(FocusReceipt{target:target(),serial:1,sent_at:now}));
        let (tx,rx)=mpsc::sync_channel(1);
        let gate=Arc::new(AtomicBool::new(true));
        let sink=relative_sink(shared.clone(),tx,target(),gate.clone());
        let _pending = sink(1,1,None).expect("returned a pending proof without waiting");
        let old=rx.try_recv().expect("synthetic queued motion");
        assert!(!old.allowed(&shared,old.deadline)); // 12ms receipt expires
        gate.store(false, Release);
        assert!(!old.allowed(&shared,Instant::now()));
        assert!(sink(2,2,None).is_none()); assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w53_relative_wire_revalidates_exact_layer_at_send_flush_and_ack() {
        use std::sync::atomic::AtomicUsize;
        let stack = |names: &[&str]| names.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let observed = Arc::new(Mutex::new(Some((1u64, stack(&["Aim"])))));
        let witness = |epoch: u64, expected: &[&str]| -> GyroLayerWitness {
            let expected = stack(expected);
            let observed = Arc::clone(&observed);
            Arc::new(move || {
                observed.try_lock().ok().is_some_and(|runtime| {
                    runtime.as_ref().is_some_and(|(live_epoch, live_stack)| {
                        *live_epoch == epoch && live_stack == &expected
                    })
                })
            })
        };
        let setup_wire = || {
            let shared = Arc::new(Shared::new().unwrap());
            let mut wire = idle_wire(shared.clone());
            let now = Instant::now();
            assert!(wire.observations.begin(now));
            assert!(wire.observations.accept(4, 7, 3, 1, "fixture".into(), now));
            wire.settle().unwrap();
            let (tx, rx) = mpsc::sync_channel(1);
            let gate = Arc::new(AtomicBool::new(true));
            let sink = relative_sink(shared.clone(), tx, target(), gate.clone());
            (shared, wire, rx, gate, sink)
        };
        let record_move = |buffered: &mut Vec<(u32, u32, i32, i32)>, req: WireRequest| -> io::Result<()> {
            match req {
                WireRequest::Move { epoch, seq, dx, dy } => {
                    buffered.push((epoch, seq, dx, dy));
                    Ok(())
                }
                _ => Err(invalid()),
            }
        };

        // 1) Suspended in queue before submit: A -> Off, A -> Stick, A -> B -> A all reject without sending.
        for transition in [
            vec![(2u64, &["Off"][..])],
            vec![(2u64, &["Stick"][..])],
            vec![(2u64, &["Menu"][..]), (3u64, &["Aim"][..])],
        ] {
            *observed.lock().unwrap() = Some((1, stack(&["Aim"])));
            let (shared, mut wire, rx, gate, sink) = setup_wire();
            let _pending = sink(6, -3, Some(witness(1, &["Aim"]))).expect("enqueued on live layer A");
            let mut motion = rx.try_recv().expect("queued motion");
            let (reply, proof) = mpsc::sync_channel(1);
            let _orig = std::mem::replace(&mut motion.reply, reply);
            for (next_epoch, next_stack) in transition {
                *observed.lock().unwrap() = Some((next_epoch, stack(next_stack)));
            }
            let mut buffered = Vec::new();
            assert!(wire.submit_with(motion, |req| record_move(&mut buffered, req)).is_err());
            assert!(buffered.is_empty());
            assert_eq!(proof.try_recv().unwrap(), None);
            assert!(!gate.load(Acquire) && !shared.live(Instant::now()));
        }

        // 2) Contended layer witness fails closed at submit without blocking or delivering.
        *observed.lock().unwrap() = Some((1, stack(&["Aim"])));
        let (shared, mut wire, rx, gate, sink) = setup_wire();
        let _pending = sink(6, -3, Some(witness(1, &["Aim"]))).expect("enqueued on live layer A");
        let mut motion = rx.try_recv().expect("queued motion");
        let (reply, proof) = mpsc::sync_channel(1);
        let _orig = std::mem::replace(&mut motion.reply, reply);
        {
            let _busy = observed.lock().unwrap();
            let mut buffered = Vec::new();
            assert!(wire.submit_with(motion, |req| record_move(&mut buffered, req)).is_err());
            assert!(buffered.is_empty());
            assert_eq!(proof.try_recv().unwrap(), None);
            assert!(!gate.load(Acquire) && !shared.live(Instant::now()));
        }

        // 3) Buffered in Wayland queue before flush: A -> Off, A -> Stick, A -> B -> A never flush to transport.
        for transition in [
            vec![(2u64, &["Off"][..])],
            vec![(2u64, &["Stick"][..])],
            vec![(2u64, &["Menu"][..]), (3u64, &["Aim"][..])],
        ] {
            *observed.lock().unwrap() = Some((1, stack(&["Aim"])));
            let (shared, mut wire, rx, gate, sink) = setup_wire();
            let _pending = sink(6, -3, Some(witness(1, &["Aim"]))).expect("enqueued on live layer A");
            let mut motion = rx.try_recv().expect("queued motion");
            let (reply, proof) = mpsc::sync_channel(1);
            let _orig = std::mem::replace(&mut motion.reply, reply);
            let mut buffered = Vec::new();
            let mut delivered = Vec::new();
            wire.submit_with(motion, |req| record_move(&mut buffered, req)).unwrap();
            assert_eq!(buffered, vec![(4, 1, 6, -3)]);
            for (next_epoch, next_stack) in transition {
                *observed.lock().unwrap() = Some((next_epoch, stack(next_stack)));
            }
            assert!(wire.flush_with(|| { delivered.extend(buffered.drain(..)); Ok(()) }).is_err());
            assert!(delivered.is_empty());
            assert_eq!(proof.try_recv().unwrap(), None);
            assert!(wire.pending.is_none() && !gate.load(Acquire) && !shared.live(Instant::now()));
        }

        // 4) Flushed then stale before positive ACK: A -> Off, A -> Stick, A -> B -> A produce no positive ACK.
        for transition in [
            vec![(2u64, &["Off"][..])],
            vec![(2u64, &["Stick"][..])],
            vec![(2u64, &["Menu"][..]), (3u64, &["Aim"][..])],
        ] {
            *observed.lock().unwrap() = Some((1, stack(&["Aim"])));
            let (shared, mut wire, rx, gate, sink) = setup_wire();
            let _pending = sink(6, -3, Some(witness(1, &["Aim"]))).expect("enqueued on live layer A");
            let mut motion = rx.try_recv().expect("queued motion");
            let (reply, proof) = mpsc::sync_channel(1);
            let _orig = std::mem::replace(&mut motion.reply, reply);
            let mut buffered = Vec::new();
            let mut delivered = Vec::new();
            wire.submit_with(motion, |req| record_move(&mut buffered, req)).unwrap();
            wire.flush_with(|| { delivered.extend(buffered.drain(..)); Ok(()) }).unwrap();
            assert_eq!(delivered, vec![(4, 1, 6, -3)]);
            assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
            for (next_epoch, next_stack) in transition {
                *observed.lock().unwrap() = Some((next_epoch, stack(next_stack)));
            }
            assert!(wire.settle().is_err());
            assert_eq!(proof.try_recv().unwrap(), None);
            assert!(wire.pending.is_none() && !gate.load(Acquire) && !shared.live(Instant::now()));
        }

        // 5) Revocation right between settle's pre-check and positive-ACK proof emission also refuses ACK.
        {
            let (shared, mut wire, rx, gate, sink) = setup_wire();
            // Allowed at sink (1), submit pre (2), submit post (3), flush (4), settle pre (5), then stale at ACK (6).
            let calls = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&calls);
            let countdown: GyroLayerWitness = Arc::new(move || counter.fetch_add(1, AcqRel) < 5);
            let _pending = sink(6, -3, Some(countdown)).expect("enqueued");
            let mut motion = rx.try_recv().expect("queued motion");
            motion.deadline = Instant::now() + Duration::from_millis(60);
            let (reply, proof) = mpsc::sync_channel(1);
            let _orig = std::mem::replace(&mut motion.reply, reply);
            let mut buffered = Vec::new();
            wire.submit_with(motion, |req| record_move(&mut buffered, req)).unwrap();
            assert_eq!(buffered, vec![(4, 1, 6, -3)]);
            wire.flush_with(|| Ok(())).unwrap();
            assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
            assert!(wire.settle().is_err());
            assert_eq!(calls.load(Acquire), 6);
            assert_eq!(proof.try_recv().unwrap(), None);
            assert!(!gate.load(Acquire) && !shared.live(Instant::now()));
        }

        // 6) Fresh same-layer A heartbeat delivers and emits positive ACK within original deadline.
        *observed.lock().unwrap() = Some((1, stack(&["Aim"])));
        let (shared, mut wire, rx, gate, sink) = setup_wire();
        let before_sink = Instant::now();
        let _pending = sink(6, -3, Some(witness(1, &["Aim"]))).expect("enqueued on live layer A");
        let after_sink = Instant::now();
        let mut motion = rx.try_recv().expect("queued motion");
        let original_deadline = motion.deadline;
        assert!(original_deadline >= before_sink + MOVE_BUDGET && original_deadline <= after_sink + MOVE_BUDGET);
        assert!(!motion.allowed(&shared, original_deadline)); // original 12ms deadline still enforced
        // Isolate slow-host scheduling jitter from the layer-heartbeat assertion while keeping < FOCUS_MAX_AGE.
        let test_deadline = Instant::now() + Duration::from_millis(60);
        motion.deadline = test_deadline;
        let (reply, proof) = mpsc::sync_channel(1);
        let _orig = std::mem::replace(&mut motion.reply, reply);
        *observed.lock().unwrap() = Some((1, stack(&["Aim"])));
        let mut buffered = Vec::new();
        let mut delivered = Vec::new();
        wire.submit_with(motion, |req| record_move(&mut buffered, req)).unwrap();
        wire.flush_with(|| { delivered.extend(buffered.drain(..)); Ok(()) }).unwrap();
        assert_eq!(delivered, vec![(4, 1, 6, -3)]);
        assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
        wire.settle().unwrap();
        let ack_at = proof.try_recv().unwrap().expect("positive ACK on fresh heartbeat");
        assert!(ack_at < test_deadline && gate.load(Acquire) && shared.live(Instant::now()));

        // 7) Genuine re-entry new request after A -> B -> A (epoch 3) recovers and delivers cleanly.
        *observed.lock().unwrap() = Some((3, stack(&["Aim"])));
        let (shared, mut wire, rx, gate, sink) = setup_wire();
        let _pending = sink(5, -2, Some(witness(3, &["Aim"]))).expect("re-entered on epoch 3");
        let mut motion = rx.try_recv().expect("queued re-entry motion");
        motion.deadline = Instant::now() + Duration::from_millis(60);
        let mut buffered = Vec::new();
        let mut delivered = Vec::new();
        wire.submit_with(motion, |req| record_move(&mut buffered, req)).unwrap();
        wire.flush_with(|| { delivered.extend(buffered.drain(..)); Ok(()) }).unwrap();
        assert_eq!(delivered, vec![(4, 1, 5, -2)]);
        assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
        wire.settle().unwrap();
        assert!(gate.load(Acquire) && shared.live(Instant::now()));

        // 8) Non-layered / managed / legacy sole-device path (layer_current = None) remains intact.
        *observed.lock().unwrap() = None;
        let (shared, mut wire, rx, gate, sink) = setup_wire();
        let _pending = sink(4, 2, None).expect("non-layered relative move");
        let mut motion = rx.try_recv().expect("queued non-layered motion");
        motion.deadline = Instant::now() + Duration::from_millis(60);
        let (reply, proof) = mpsc::sync_channel(1);
        let _orig = std::mem::replace(&mut motion.reply, reply);
        let mut buffered = Vec::new();
        let mut delivered = Vec::new();
        wire.submit_with(motion, |req| record_move(&mut buffered, req)).unwrap();
        wire.flush_with(|| { delivered.extend(buffered.drain(..)); Ok(()) }).unwrap();
        assert_eq!(delivered, vec![(4, 1, 4, 2)]);
        assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
        wire.settle().unwrap();
        assert!(proof.try_recv().unwrap().is_some());
        assert!(gate.load(Acquire) && shared.live(Instant::now()));

        // 9) Enqueue-time stale witness fails closed in relative_sink without queueing anything.
        *observed.lock().unwrap() = Some((2, stack(&["Off"])));
        let (shared, _wire, rx, gate, sink) = setup_wire();
        assert!(sink(6, -3, Some(witness(1, &["Aim"]))).is_none());
        assert!(rx.try_recv().is_err());
        assert!(!gate.load(Acquire) && !shared.live(Instant::now()));
    }

    fn m44r_observed_wire() -> Wire {
        let mut wire = idle_wire(Arc::new(Shared::new().unwrap()));
        let now = Instant::now();
        assert!(wire.observations.begin(now));
        assert!(wire.observations.accept(4, 7, 3, 1, "fixture".into(), now));
        wire.settle().unwrap();
        wire
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum M44rBoundary { Enqueue, Submit, Flush, Ack }

    fn m44r_retire_during_layer_check(at: M44rBoundary) {
        use std::sync::atomic::AtomicUsize;
        let mut wire = m44r_observed_wire();
        let old = Arc::clone(&wire.shared);
        let arm = Arc::new(AtomicUsize::new(0));
        let witness: GyroLayerWitness = {
            let old = Arc::clone(&old);
            let arm = Arc::clone(&arm);
            Arc::new(move || {
                if arm.load(Acquire) != 0 && arm.fetch_sub(1, AcqRel) == 1 {
                    old.retire(); // ROOT cover retires Shared before the local lease drops
                }
                true // still the same pad layer, not evidence of game focus
            })
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let gate = Arc::new(AtomicBool::new(true));
        let sink = relative_sink(old.clone(), tx, target(), gate.clone());
        if at == M44rBoundary::Enqueue { arm.store(1, Release); }
        let ticket = sink(2, -1, Some(witness));
        if at == M44rBoundary::Enqueue {
            assert!(ticket.is_none(), "no ticket after focus closed during enqueue");
            assert!(rx.try_recv().is_err());
        } else {
            let _ticket = ticket.expect("fresh relative request");
            let mut motion = rx.try_recv().unwrap();
            let (reply, proof) = mpsc::sync_channel(1);
            motion.reply = reply;
            if at == M44rBoundary::Submit { arm.store(2, Release); } // last check before send
            let mut sends = 0;
            let submit = wire.submit_with(motion, |_| { sends += 1; Ok(()) });
            if at == M44rBoundary::Submit {
                assert!(submit.is_err(), "do not buffer a move after focus closed");
                assert_eq!(sends, 0);
            } else {
                submit.unwrap();
                assert_eq!(sends, 1);
                if at == M44rBoundary::Flush { arm.store(1, Release); }
                let mut flushes = 0;
                let flush = wire.flush_with(|| { flushes += 1; Ok(()) });
                if at == M44rBoundary::Flush {
                    assert!(flush.is_err(), "buffered motion must not cross the closed focus");
                    assert_eq!(flushes, 0);
                } else {
                    flush.unwrap();
                    assert_eq!(flushes, 1);
                    assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
                    arm.store(2, Release); // after the initial pending check, during ACK proof
                    assert!(wire.settle().is_err(), "a late ACK must not confirm the old focus");
                }
            }
            assert_eq!(proof.try_recv().unwrap(), None);
            assert!(proof.try_recv().is_err());
            assert!(wire.pending.is_none());
        }
        assert!(!gate.load(Acquire) && !old.live(Instant::now()));
        assert!(sink(2, -1, None).is_none() && rx.try_recv().is_err());
    }

    #[test]
    fn m44r_focus_loss_at_relative_enqueue() { m44r_retire_during_layer_check(M44rBoundary::Enqueue); }
    #[test]
    fn m44r_focus_loss_at_relative_submit() { m44r_retire_during_layer_check(M44rBoundary::Submit); }
    #[test]
    fn m44r_focus_loss_at_relative_flush() { m44r_retire_during_layer_check(M44rBoundary::Flush); }
    #[test]
    fn m44r_focus_loss_at_relative_ack() { m44r_retire_during_layer_check(M44rBoundary::Ack); }

    #[test]
    fn m44r_focus_timeout_then_same_target_reentry_never_replays_old_motion() {
        let mut old = m44r_observed_wire();
        let (tx, rx) = mpsc::sync_channel(1);
        let gate = Arc::new(AtomicBool::new(true));
        let old_sink = relative_sink(old.shared.clone(), tx, target(), gate.clone());
        let _ticket = old_sink(-2, 1, None).unwrap();
        let mut motion = rx.try_recv().unwrap();
        let (reply, proof) = mpsc::sync_channel(1);
        motion.reply = reply;
        old.submit_with(motion, |_| Ok(())).unwrap();
        old.flush_with(|| Ok(())).unwrap();
        assert!(old.pending.as_mut().unwrap().accept_ack(4, 1, 1));
        // A pending observation expired before this batch settled. Do not
        // let its queued positive ACK win or deliver a second synthetic move.
        assert!(old.observations.begin(Instant::now() - OBSERVE_DEADLINE));
        assert!(old.settle().is_err());
        assert_eq!(proof.try_recv().unwrap(), None);
        assert!(old.pending.is_none() && !gate.load(Acquire));

        // A different worker for the same game/seat/surface starts empty.
        let mut fresh = m44r_observed_wire();
        assert!(!Arc::ptr_eq(&old.shared, &fresh.shared));
        assert!(old_sink(-2, 1, None).is_none() && rx.try_recv().is_err());
        assert!(fresh.pending.is_none() && fresh.next_seq == 0);
        let (tx, rx) = mpsc::sync_channel(1);
        let fresh_sink = relative_sink(fresh.shared.clone(), tx, target(), Arc::new(AtomicBool::new(true)));
        let _ticket = fresh_sink(3, -1, None).unwrap();
        let mut motion = rx.try_recv().unwrap();
        let (reply, proof) = mpsc::sync_channel(1);
        motion.reply = reply;
        let mut sent = Vec::new();
        fresh.submit_with(motion, |req| match req {
            WireRequest::Move { epoch, seq, dx, dy } => { sent.push((epoch, seq, dx, dy)); Ok(()) }
            _ => Err(invalid()),
        }).unwrap();
        fresh.flush_with(|| Ok(())).unwrap();
        assert!(fresh.pending.as_mut().unwrap().accept_ack(4, 1, 1));
        fresh.settle().unwrap();
        assert_eq!(sent, [(4, 1, 3, -1)]);
        assert!(proof.try_recv().unwrap().is_some());
        fresh.settle().unwrap();
        assert!(fresh.pending.is_none() && proof.try_recv().is_err());
    }


    #[test]
    fn m48y_covers_discard_old_move_and_reentry_delivers_only_fresh_motion() {
        // Drive the same reset used at the owning ROOT cover/launch boundary,
        // without touching the process-wide observer, a pad, or a compositor.
        let mut state = Observer::new();
        let original = Key::new(41, 7, 42, 12).unwrap();
        let original_scope = (41, 7, 42, 12);

        for (surface, already_flushed) in [("STEAM/QAM", false), ("OSK/HOME", true)] {
            let mut wire = m44r_observed_wire();
            let (tx, rx) = mpsc::sync_channel(1);
            let shared = wire.shared.clone();
            state.key = Some(original);
            state.worker = Some(Worker { shared: shared.clone(), commands: tx.clone() });
            state.used_serial = 1;
            let now = Instant::now();
            let ticket = shared.current(now).unwrap();
            let foreground = ForegroundProof::verified(original, state.key, shared.clone(), ticket, now).unwrap();
            let gate = Arc::new(AtomicBool::new(true));
            let sink = relative_sink(shared.clone(), tx, target(), gate.clone());
            let _original_receipt = sink(-2, 1, None).expect("current motion before cover");
            let mut motion = rx.try_recv().unwrap();
            // Isolate a cover reset from ordinary timeout in this synthetic batch.
            motion.deadline = Instant::now() + FOCUS_MAX_AGE;
            let (reply, proof) = mpsc::sync_channel(1);
            motion.reply = reply;
            let mut buffered = Vec::new();
            let mut flushed = Vec::new();
            wire.submit_with(motion, |req| match req {
                WireRequest::Move { epoch, seq, dx, dy } => {
                    buffered.push((epoch, seq, dx, dy));
                    Ok(())
                }
                _ => Err(invalid()),
            }).unwrap();
            assert_eq!(buffered, [(4, 1, -2, 1)], "{surface}");
            assert!(foreground.matches(original_scope));
            if already_flushed {
                wire.flush_with(|| { flushed.append(&mut buffered); Ok(()) }).unwrap();
                assert!(wire.pending.as_mut().unwrap().accept_ack(4, 1, 1));
                assert!(matches!(proof.try_recv(), Err(mpsc::TryRecvError::Empty)));
            }

            state.reset(); // menu, OSK or return HOME revokes the old worker
            assert_eq!(state.key, None);
            assert!(state.worker.is_none() && state.active.is_none());
            assert_eq!(state.used_serial, 0);
            assert!(!foreground.matches(original_scope), "{surface}");
            assert!(!shared.live(Instant::now()), "{surface}");
            if already_flushed {
                assert!(wire.settle().is_err(), "late ACK must not win: {surface}");
                assert_eq!(flushed, [(4, 1, -2, 1)], "never flush a second copy");
            } else {
                assert!(wire.flush_with(|| { flushed.append(&mut buffered); Ok(()) }).is_err());
                assert!(flushed.is_empty(), "buffered motion must not reach the old target");
            }
            assert_eq!(proof.try_recv().unwrap(), None, "{surface}");
            assert!(matches!(proof.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
            assert!(wire.pending.is_none() && !gate.load(Acquire));
            assert!(sink(-2, 1, None).is_none());
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }

        // The same AppID can be launched again; it gets a fresh worker/epoch.
        let fresh_key = Key::new(41, 7, 42, 13).unwrap();
        let fresh_scope = (41, 7, 42, 13);
        let new_target = Target { epoch: 5, ..target() };
        let shared = Arc::new(Shared::new().unwrap());
        let mut fresh = idle_wire(shared.clone());
        let (tx, rx) = mpsc::sync_channel(1);
        state.key = Some(fresh_key);
        state.worker = Some(Worker { shared: shared.clone(), commands: tx.clone() });
        assert!(fresh.pending.is_none() && fresh.next_seq == 0);
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

        let now = Instant::now();
        assert!(fresh.observations.begin(now));
        assert!(fresh.observations.accept(5, 7, 3, 1, "fixture".into(), now));
        fresh.settle().unwrap();
        let ticket = shared.current(now).unwrap();
        let foreground = ForegroundProof::verified(fresh_key, state.key, shared.clone(), ticket, now).unwrap();
        assert!(!foreground.matches(original_scope));
        assert!(foreground.matches(fresh_scope));

        let gate = Arc::new(AtomicBool::new(true));
        let sink = relative_sink(shared, tx, new_target, gate.clone());
        let _fresh_receipt = sink(3, -1, None).expect("first new motion must not be lost");
        let mut motion = rx.try_recv().unwrap();
        motion.deadline = Instant::now() + FOCUS_MAX_AGE;
        let (reply, proof) = mpsc::sync_channel(1);
        motion.reply = reply;
        let mut delivered = Vec::new();
        fresh.submit_with(motion, |req| match req {
            WireRequest::Move { epoch, seq, dx, dy } => {
                delivered.push((epoch, seq, dx, dy));
                Ok(())
            }
            _ => Err(invalid()),
        }).unwrap();
        fresh.flush_with(|| Ok(())).unwrap();
        let pending = fresh.pending.as_mut().unwrap();
        assert!(!pending.accept_ack(4, 1, 1), "old epoch cannot confirm the new move");
        assert!(pending.accept_ack(5, 1, 1));
        assert!(!pending.accept_ack(5, 1, 1), "duplicate ACK must not be counted");
        fresh.settle().unwrap();
        fresh.settle().unwrap();
        assert_eq!(delivered, [(5, 1, 3, -1)]);
        assert!(proof.try_recv().unwrap().is_some());
        assert!(matches!(proof.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        assert!(gate.load(Acquire) && fresh.pending.is_none());
    }
}
