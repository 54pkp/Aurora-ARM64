//! Local, selection-scoped cursor preferences. No runtime activation or
//! network producer is involved. All I/O targets the selected managed Custom.
use super::*;
use crate::pads::NativeEndpoint;
use vdf::controller::{CursorActionSets, CursorVisibility};

pub(super) fn custom_file(root: &Path, account: u32, app: AppId, choice: &BindingChoice)
    -> Result<(storage::Directory, String), String> {
    let BindingChoice::Custom(id) = choice else {
        return Err("only an existing private custom layout is writable".into());
    };
    if account == 0 || app == 0 { return Err("invalid layout owner or game".into()); }
    let dir = storage::Directory::open(root, &["controller-bindings", &account.to_string(),
        &app.to_string(), "custom"], false).map_err(|e| e.to_string())?;
    Ok((dir, format!("{}.vdf", id.0)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin<E> { owner: u64, login: u64, app: AppId, endpoint: E }

impl<E: PartialEq> Origin<E> {
    fn matches(&self, owner: u64, login: u64, app: AppId, endpoint: &E) -> bool {
        self.owner != 0 && model::account_id(self.owner) != 0 && self.login != 0 && self.app != 0
            && (self.owner, self.login, self.app) == (owner, login, app) && &self.endpoint == endpoint
    }
}

#[derive(Clone, Debug)]
struct Version { choice: BindingChoice, revision: u64, digest: String }

/// Exact local readback. Keep the original ticket until the click; supply
/// the independently current actor, app and selected endpoint on every edit.
#[derive(Clone, Debug)]
pub struct CustomCursorOptions {
    origin: Origin<NativeEndpoint>,
    ticket: InspectionTicket,
    version: Version,
    options: CursorActionSets,
}

// This same fence serves opening, writing and post-write disk readback. The
// inspection-book guard prevents an actor/login/app switch during the edit;
// the current native roster is checked again inside the original byte CAS.
fn admitted_ticket<'a, E>(book: &'a InspectionBook, origin: &Origin<E>, version: &Version,
    expected: Option<&InspectionTicket>) -> Option<&'a InspectionTicket> {
    book.latest.as_ref().filter(|t| book.current(t) &&
        (t.owner, t.login, t.app) == (origin.owner, origin.login, origin.app)
        && t.choice == version.choice && expected.is_none_or(|seen| seen == *t))
}

fn with_scope<T>(origin: &Origin<NativeEndpoint>, version: &Version, expected: Option<&InspectionTicket>,
    use_file: impl FnOnce(&storage::Directory, &str, &dyn Fn() -> bool) -> Result<T, String>
) -> Result<(InspectionTicket, T), String> {
    if !origin.matches(origin.owner, origin.login, origin.app, &origin.endpoint)
        || !matches!(version.choice, BindingChoice::Custom(_)) {
        return Err("cursor options require a current private Custom layout".into());
    }
    let book = inspection_book().lock().map_err(|_| "controller session unavailable")?;
    let ticket = admitted_ticket(&book, origin, version, expected)
        .ok_or("controller editor session changed; reopen the editor")?;
    let live = || crate::pads::scoped_native_editor_scope(origin.owner, origin.login, origin.app,
        &version.choice, &version.digest, &ticket.install_dir, &origin.endpoint).is_some();
    if !live() { return Err("controller endpoint changed or unavailable".into()); }
    let (dir, name) = custom_file(&crate::store::config_dir(), model::account_id(origin.owner),
        origin.app, &version.choice)?;
    Ok((ticket.clone(), use_file(&dir, &name, &live)?))
}

fn read_selected(
    selection: &Mutex<Selections>, account: u32, app: AppId, version: &Version,
    current: &dyn Fn() -> bool, read: impl Fn() -> Result<String, String>,
) -> Result<CursorActionSets, String> {
    // Do not canonicalize, create or rewrite anything on a read. Check the
    // selection before and after I/O and the canonical digest of the same doc.
    let selected = || selection.lock().is_ok_and(|s|
        s.choices.get(&app) == Some(&version.choice) &&
        s.revisions.get(&app).copied().unwrap_or(0) == version.revision);
    if account == 0 || app == 0 || !matches!(version.choice, BindingChoice::Custom(_))
        || !current() || !selected() { return Err("cursor option scope changed".into()); }
    let raw = read()?;
    let doc = LayoutDocument::parse(&raw).map_err(|e| e.to_string())?;
    if layout_sha256(&doc) != version.digest { return Err("cursor layout changed".into()); }
    let options = doc.cursor_action_sets().map_err(str::to_owned)?;
    if read()? != raw || !selected() || !current() { return Err("cursor layout or scope changed".into()); }
    Ok(options)
}

fn edit_selected(
    selections: &Mutex<Selections>, account: u32, app: AppId, version: &Version,
    current: &dyn Fn() -> bool, read: impl Fn() -> Result<String, String>,
    replace: impl FnOnce(&str, &[u8]) -> Result<(), String>, side: CursorVisibility, key: Option<&str>,
) -> Result<(u64, String, CursorActionSets), String> {
    ActionSetSummary::edit_custom_set_cas(selections, account, app, version.revision, &version.choice,
        &version.digest, current, read, replace, |doc| {
            doc.set_cursor_action_set(side, key)?;
            doc.cursor_action_sets()
        })
}

impl ActionSetSummary {
    /// Open from the current editor's measured owner/login, endpoint and
    /// displayed selection revision/digest; never opens a Steam source VDF.
    pub fn custom_cursor_options(owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        choice: &BindingChoice, revision: u64, digest: &str) -> Result<CustomCursorOptions, String> {
        let origin = Origin {owner, login, app, endpoint: endpoint.clone()};
        let version = Version {choice: choice.clone(), revision, digest: digest.to_owned()};
        CustomCursorOptions::open(origin, version, None)
    }
}

impl CustomCursorOptions {
    fn open(origin: Origin<NativeEndpoint>, version: Version, expected: Option<&InspectionTicket>) -> Result<Self, String> {
        let (ticket, options) = with_scope(&origin, &version, expected, |dir, name, current|
            read_selected(bindings_lock(), model::account_id(origin.owner), origin.app, &version, current,
                || dir.read(name).map_err(|e| e.to_string())))?;
        Ok(Self {origin, ticket, version, options})
    }

    pub fn visible(&self) -> Option<&str> { self.options.visible.as_deref() }
    pub fn hidden(&self) -> Option<&str> { self.options.hidden.as_deref() }
    pub fn revision(&self) -> u64 { self.version.revision }
    pub fn digest(&self) -> &str { &self.version.digest }

    pub fn save_visible(&self, owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        target: Option<&str>) -> Result<Self, String> {
        self.save(owner, login, app, endpoint, CursorVisibility::Visible, target)
    }
    pub fn save_hidden(&self, owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        target: Option<&str>) -> Result<Self, String> {
        self.save(owner, login, app, endpoint, CursorVisibility::Hidden, target)
    }
    fn save(&self, owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        side: CursorVisibility, key: Option<&str>) -> Result<Self, String> {
        if !self.origin.matches(owner, login, app, endpoint) {
            return Err("cursor editor owner, game or selected endpoint changed".into());
        }
        let account = model::account_id(owner);
        let (_, (revision, digest, expected)) = with_scope(&self.origin, &self.version, Some(&self.ticket), |dir, name, current|
            edit_selected(bindings_lock(), account, app, &self.version, current,
                || dir.read(name).map_err(|e| e.to_string()),
                |old, bytes| dir.replace_checked(name, old, bytes).map_err(|e| e.to_string()),
                side, key))?;
        if revision != self.version.revision { crate::preferences_changed(); }
        // Reopen the specific file after publication. Never roll back over a
        // later writer or turn a stale readback into a success receipt.
        let result = Self::open(self.origin.clone(), Version { choice:self.version.choice.clone(), revision, digest },
            Some(&self.ticket))
            .map_err(|e| format!("local cursor edit checked; current readback unavailable: {e}"))?;
        if result.options != expected { return Err("local cursor option readback differs".into()); }
        Ok(result)
    }
}

type CursorScope=(u64,u64,AppId,u64);
type CursorReader=std::sync::Arc<dyn Fn()->Option<(bool,Duration)>+Send+Sync>;
#[derive(Clone,PartialEq,Eq)]
struct RouteKey {
    owner:u64, login:u64, app:AppId, activation:u64, instance:u64, pid:u32, rev:u64, digest:String,
    endpoint:NativeEndpoint, slot:u8, connection:u32,
}
struct CursorDemand { route:RouteKey, launch:Weak<StagedActionLaunch>, seen:Instant, options:CursorActionSets }
struct Sample { scope:CursorScope, peer:(u32,u64), target:(u32,u32,u32), lifetime:Arc<()>, read:CursorReader }
struct Offer { route:RouteKey, scope:CursorScope, peer:(u32,u64), target:(u32,u32,u32), lifetime:Arc<()>,
    side:bool, key:String, id:u64, end:Instant, delivered:bool }
#[derive(Default)]
struct LocalCursor { next:u64, demand:Option<CursorDemand>, sample:Option<Sample>, offer:Option<Offer> }
fn cursor_runtime()->&'static Mutex<LocalCursor>{
    static BOOK:OnceLock<Mutex<LocalCursor>>=OnceLock::new(); BOOK.get_or_init(Default::default)
}
// A still-running background game can keep submitting valid IPC requests.
// Its launch is not permission to displace the current foreground cursor route.
fn cursor_activation(app:AppId)->Option<u64>{
    let epoch=ACTIVE_ACTIVATION.load(Acquire);
    (app!=0 && active_game_app_id()==app && ACTIVE_ACTIVATION.load(Acquire)==epoch).then_some(epoch)
}
impl LocalCursor{
    fn publish(&mut self, sample:Sample, active:Option<u64>){
        let Some(d)=self.demand.as_ref() else{return};
        if active==Some(d.route.activation) &&
            (d.route.owner,d.route.login,d.route.app,d.route.pid)==
            (sample.scope.0,sample.scope.1,sample.scope.2,sample.peer.0) &&
            let Some((side, _)) = (sample.read)() {
            // Publications occur independently of the guest's next exchange.
            // A valid changed observation retires the delivered offer even if
            // the old side/identity returns before that exchange (ABA).
            if self.offer.as_ref().is_some_and(|o|
                o.route == d.route && (o.scope != sample.scope || o.peer != sample.peer ||
                    o.target != sample.target || !Arc::ptr_eq(&o.lifetime, &sample.lifetime) ||
                    o.side != side)) {
                self.offer = None;
            }
            self.sample=Some(sample);
        }
        // A late/expired producer has no right to clear its successor. Every use
        // of the retained sample independently rechecks its owner and deadline.
    }
    fn clear_sample(&mut self){self.sample=None;self.offer=None;}
    fn answer(&mut self,route:&RouteKey,delivered:Option<u64>,now:Instant)->Option<crate::ipc::protocol::CursorSetPolicy>{
        let result=self.current_policy(route,delivered,now);
        if result.is_none(){self.offer=None;}
        result
    }
    fn current_policy(&mut self,route:&RouteKey,delivered:Option<u64>,now:Instant)->Option<crate::ipc::protocol::CursorSetPolicy>{
        let demand=self.demand.as_ref()?;
        let sample=self.sample.as_ref()?;
        if demand.route!=*route || sample.scope.0!=route.owner || sample.scope.1!=route.login ||
            sample.scope.2!=route.app || sample.scope.3==0 || sample.peer.0!=route.pid ||
            sample.peer.1==0 || sample.target.0==0 || sample.target.1==0 || sample.target.2==0{return None;}
        let (side,remaining)=(sample.read)()?;
        let ms=u8::try_from(remaining.as_millis().min(45)).ok().filter(|n|*n>0)?;
        let key=demand.options.target(if side{CursorVisibility::Visible}else{CursorVisibility::Hidden})?;
        if key.is_empty() || key.len()>128 || key.chars().any(char::is_control){return None;}
        let end=now.checked_add(Duration::from_millis(u64::from(ms)))?;
        let same=self.offer.as_ref().is_some_and(|o|o.route==*route && o.scope==sample.scope && o.peer==sample.peer
            && o.target==sample.target && Arc::ptr_eq(&o.lifetime,&sample.lifetime) && o.side==side && o.key==key && now<o.end);
        if !same{
            self.next=self.next.checked_add(1)?;
            self.offer=Some(Offer{route:route.clone(),scope:sample.scope,peer:sample.peer,target:sample.target,
                lifetime:sample.lifetime.clone(),side,key:key.to_owned(),id:self.next,end,delivered:false});
        }
        let o=self.offer.as_mut()?;
        if same && delivered==Some(o.id){o.delivered=true;}
        o.end=end;
        Some(crate::ipc::protocol::CursorSetPolicy{serial:o.id,visible:side,key:o.key.clone(),remaining_ms:ms})
    }
}
impl ActionSetSummary {
    /// Cheap demand test for the existing bare-game compositor owner. No I/O.
    pub fn local_cursor_wanted(owner:u64,login:u64,app:AppId)->bool{
        cursor_runtime().try_lock().ok().is_some_and(|b|b.demand.as_ref().is_some_and(|d|
            (d.route.owner,d.route.login,d.route.app)==(owner,login,app) && cursor_activation(app)==Some(d.route.activation) &&
            fresh(d.seen,Instant::now(),Duration::from_millis(300)) &&
            d.launch.upgrade().is_some_and(|l|l.live.load(Acquire))))
    }
    pub fn clear_local_cursor_sample(){if let Ok(mut b)=cursor_runtime().lock(){b.clear_sample();}}
    /// The callback rechecks the original compositor query, focus, and deadline
    /// on every use. Publishing a sample grants neither motion nor a readback.
    pub fn publish_local_cursor_sample(scope:(u64,u64,AppId,u64),peer:(u32,u64),target:(u32,u32,u32),
        lifetime:Arc<()>,read:Arc<dyn Fn()->Option<(bool,Duration)>+Send+Sync>){
        let Ok(mut b)=cursor_runtime().lock() else{return;};
        b.publish(Sample{scope,peer,target,lifetime,read},cursor_activation(scope.2));
    }
    /// UI truth: None means no current attributable, actually delivered local
    /// map. This is never Native Steam Input state or a saved layout selection.
    pub fn local_cursor_mapping_readback(owner:u64,login:u64,app:AppId,playing:u64,endpoint:&NativeEndpoint,
        revision:u64,digest:&str)->Option<String>{
        let b=cursor_runtime().try_lock().ok()?;let o=b.offer.as_ref()?;let d=b.demand.as_ref()?;
        let s=b.sample.as_ref()?;
        if !o.delivered || cursor_activation(app)!=Some(o.route.activation) || o.scope!=(owner,login,app,playing) || &o.route.endpoint!=endpoint || o.route.rev!=revision ||
            o.route.digest!=digest || d.route!=o.route || o.end<=Instant::now() || s.scope!=o.scope || s.target!=o.target ||
            s.peer!=o.peer || !Arc::ptr_eq(&s.lifetime,&o.lifetime) || (s.read)()?.0!=o.side{return None;}
        let l=d.launch.upgrade()?;let p=l.proof.upgrade()?;
        if !l.live.load(Acquire) || l.key.instance!=d.route.instance || selection(app)!=(p.revision,p.choice.clone())
            || crate::pads::cursor_route_endpoint(endpoint.generation(),o.route.slot,o.route.connection).as_ref()!=Some(endpoint){return None;}
        Some(o.key.clone())
    }
}
impl LaunchLayout {
    /// Called only inside the actor's ORIGINAL action_ipc_layout(app,token,pid)
    /// gate. The two launch namespaces are not equated: the compositor's PID &
    /// birth/playing revision and this already tracked launch PID must agree.
    pub(crate) fn cursor_set_exchange(&self,owner:u64,login:u64,app:AppId,token:&str,instance:u64,pid:u32,
        q:&crate::ipc::protocol::CursorSetExchange)->Option<crate::ipc::protocol::CursorSetPolicy>{
        if pid<=1 || !q.valid() || instance!=q.instance{return None;}
        let (original,digest)=self.action_observation_context(owner,login,app,token,instance,q.revision)?;
        let proof=self.candidate()?;let launch=self.action_launch.as_ref()?;
        if original!=instance || digest!=q.digest || !matches!(&proof.choice,BindingChoice::Custom(_)){return None;}
        let endpoint=crate::pads::cursor_route_endpoint(q.device,q.slot,q.connection)?;
        let now=Instant::now();let mut b=cursor_runtime().lock().ok()?;
        // Check inside the book lock, before clearing another demand or fulfilling
        // this one. Returning to the same app is a new activation, not an ACK.
        let activation=cursor_activation(app)?;
        let route=RouteKey{owner,login,app,activation,instance,pid,rev:q.revision,digest,endpoint,slot:q.slot,connection:q.connection};
        if !b.demand.as_ref().is_some_and(|d|d.route==route && d.launch.ptr_eq(&Arc::downgrade(launch)) &&
            fresh(d.seen,now,Duration::from_millis(300))){
            b.clear_sample();b.demand=None;
            let options=proof.document.cursor_action_sets().ok()?;
            if options.visible.is_none() && options.hidden.is_none(){return None;}
            b.demand=Some(CursorDemand{route:route.clone(),launch:Arc::downgrade(launch),seen:now,options});
        }
        b.demand.as_mut()?.seen=now;
        b.answer(&route,q.delivered,now)
    }
}

#[cfg(test)]
mod w52_cursor_scope_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use CursorVisibility::{Hidden, Visible};

    // No client, filesystem, socket, device, or global receipt is needed.
    fn route_fixture(now:Instant)->(RouteKey,LocalCursor) {
        let route=RouteKey { owner:1,login:2,app:3,activation:12,instance:40,pid:100,rev:5,digest:"a".repeat(64),
            endpoint:crate::pads::cursor_fixture_endpoint(9),slot:0,connection:10 };
        let sample=Sample { scope:(1,2,3,4), peer:(100,200), target:(7,8,9),lifetime:Arc::new(()),
            read:Arc::new(||Some((true,Duration::from_millis(25)))) };
        let demand=CursorDemand {route:route.clone(),launch:Weak::new(),seen:now,
            options:CursorActionSets{visible:Some("visible".into()),hidden:Some("hidden".into())}};
        (route,LocalCursor{demand:Some(demand),sample:Some(sample),..Default::default()})
    }

    #[test]
    fn w52_cursor_policy_requires_matching_delivery_and_distinguishes_hidden_from_unknown() {
        let now=Instant::now();
        let (r,mut b)=route_fixture(now);
        let visible=b.answer(&r,None,now).unwrap();
        assert_eq!((visible.visible,visible.key.as_str(),visible.remaining_ms),(true,"visible",25));
        assert!(!b.offer.as_ref().unwrap().delivered);
        assert_eq!(b.answer(&r,Some(visible.serial),now).unwrap().serial,visible.serial);
        assert!(b.offer.as_ref().unwrap().delivered);
        b.sample.as_mut().unwrap().read=Arc::new(||Some((false,Duration::from_millis(100))));
        let hidden=b.answer(&r,Some(visible.serial),now).unwrap();
        assert_eq!((hidden.visible,hidden.key.as_str(),hidden.remaining_ms),(false,"hidden",45));
        assert_ne!(hidden.serial,visible.serial);
        assert!(!b.offer.as_ref().unwrap().delivered);
        b.sample.as_mut().unwrap().read=Arc::new(||None);
        assert!(b.answer(&r,Some(hidden.serial),now).is_none());
        assert!(b.offer.is_none());  // Unknown is never a Hidden observation.
        b.sample.as_mut().unwrap().read=Arc::new(||Some((false,Duration::from_nanos(999_999))));
        assert!(b.answer(&r,None,now).is_none());
        b.demand.as_mut().unwrap().options.hidden=None;
        b.sample.as_mut().unwrap().read=Arc::new(||Some((false,Duration::from_millis(5))));
        assert!(b.answer(&r,None,now).is_none()); // Unset is not the visible/default map.
    }

    #[test]
    fn w52_cursor_ack_cannot_cross_a_launch_seat_endpoint_or_layout_generation() {
        let now=Instant::now();
        let (r,mut b)=route_fixture(now);
        let id=b.answer(&r,None,now).unwrap().serial;
        b.sample.as_mut().unwrap().scope.3+=1;
        let new=b.answer(&r,Some(id),now).unwrap().serial;
        assert_ne!(id,new);assert!(!b.offer.as_ref().unwrap().delivered);
        b.sample.as_mut().unwrap().target.2+=1;
        let next=b.answer(&r,Some(new),now).unwrap().serial;
        assert_ne!(new,next);assert!(!b.offer.as_ref().unwrap().delivered);
        b.sample.as_mut().unwrap().lifetime=Arc::new(());
        let last=b.answer(&r,Some(next),now).unwrap().serial;
        assert_ne!(next,last);assert!(!b.offer.as_ref().unwrap().delivered);
        let after=now.checked_add(Duration::from_millis(25)).unwrap();
        assert_ne!(b.answer(&r,Some(last),after).unwrap().serial,last);
        assert!(!b.offer.as_ref().unwrap().delivered);
        for other in [RouteKey{owner:10,..r.clone()},RouteKey{login:20,..r.clone()},RouteKey{app:30,..r.clone()},
            RouteKey{activation:13,..r.clone()},RouteKey{instance:41,..r.clone()},RouteKey{rev:6,..r.clone()},RouteKey{digest:"b".repeat(64),..r.clone()},
            RouteKey{endpoint:crate::pads::cursor_fixture_endpoint(11),..r.clone()},RouteKey{connection:11,..r.clone()}] {
            assert!(b.answer(&other,Some(last),after).is_none());
            assert!(b.offer.is_none());
        }
        b.sample.as_mut().unwrap().peer.0+=1;
        assert!(b.answer(&r,None,after).is_none());
        b.clear_sample();
        assert!(b.answer(&r,None,after).is_none());
    }

    #[test]
    fn stale_game_or_expired_hold_cannot_clear_or_replace_new_game_cursor_sample() {
        let now=Instant::now();
        let (r,mut b)=route_fixture(now);
        let issued=b.answer(&r,None,now).unwrap().serial;
        let sample=|app,read:CursorReader| Sample{scope:(1,2,app,4),peer:(100,200),
            target:(7,8,9),lifetime:Arc::new(()),read};
        // An old game sharing a PID, a sample for a newer activation before its
        // new demand arrives, and an expired callback cannot erase this offer.
        for (app,epoch,valid) in [(99,None,true),(3,Some(13),true),(3,Some(12),false)] {
            b.publish(sample(app,Arc::new(move||valid.then_some((false,Duration::from_millis(20))))),epoch);
            let live=b.answer(&r,Some(issued),now).unwrap();
            assert_eq!((live.serial,live.visible),(issued,true));
            assert!(b.offer.as_ref().unwrap().delivered);
        }
        b.publish(sample(3,Arc::new(||Some((false,Duration::from_millis(20))))),Some(12));
        let next=b.answer(&r,Some(issued),now).unwrap();
        assert!(!next.visible);assert_ne!(next.serial,issued);
        assert!(!b.offer.as_ref().unwrap().delivered); // old ACK cannot claim new mapping
    }

    #[test]
    fn w52_cursor_exchange_rejects_bad_identity_and_charges_guest_transit_to_deadline() {
        use crate::ipc::protocol::{CursorSetExchange as Query,CursorSetPolicy as Policy};
        let q=Query{instance:3,revision:0,digest:"a".repeat(64),device:7,slot:0,connection:8,delivered:None};
        assert!(q.valid());
        for bad in [Query{instance:0,..q.clone()},Query{slot:4,..q.clone()},Query{connection:0,..q.clone()},
            Query{device:0,..q.clone()},Query{digest:"g".repeat(64),..q.clone()},Query{delivered:Some(0),..q.clone()}]{
            assert!(!bad.valid());
        }
        let sent=Instant::now();
        let end=sent.checked_add(Duration::from_millis(45)).unwrap();
        let good=Policy{serial:2,visible:true,key:"base".into(),remaining_ms:45};
        assert_eq!(good.until(sent,sent),Some(end));
        assert!(good.until(sent,end).is_none());assert!(good.until(end,sent).is_none());
        for bad in [Policy{serial:0,..good.clone()},Policy{key:String::new(),..good.clone()},
            Policy{key:"a\nb".into(),..good.clone()},Policy{remaining_ms:46,..good.clone()}]{
            assert!(bad.until(sent,sent).is_none());
        }
    }


    #[test]
    fn m46f_unknown_menu_gap_and_new_app_on_same_surface_require_fresh_cursor_delivery() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let now = Instant::now();
        let (old, mut book) = route_fixture(now);
        let old_live = Arc::new(AtomicBool::new(true));
        let live = old_live.clone();
        book.sample.as_mut().unwrap().read = Arc::new(move || {
            live.load(Relaxed).then_some((true, Duration::from_millis(25)))
        });
        let first = book.answer(&old, None, now).unwrap();
        assert_eq!(first.key, "visible");
        book.answer(&old, Some(first.serial), now).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);

        // A brief missing sample (e.g. menu covers the game) is not Hidden.
        old_live.store(false, Relaxed);
        let gap = now + Duration::from_millis(1);
        assert!(book.answer(&old, Some(first.serial), gap).is_none());
        assert!(book.offer.is_none());

        // The same app may resume, but the former ACK cannot confirm the
        // first new sample. Surface, peer and controller need not change.
        let sample = |app, side| Sample {
            scope: (old.owner, old.login, app, 4),
            peer: (old.pid, 200),
            target: (7, 8, 9),
            lifetime: Arc::new(()),
            read: Arc::new(move || Some((side, Duration::from_millis(25)))),
        };
        book.publish(sample(old.app, true), Some(old.activation));
        let resumed = book.answer(&old, Some(first.serial), gap).unwrap();
        assert_ne!(resumed.serial, first.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);

        // A new authenticated launch installs a distinct demand even when it
        // reuses the surface and numeric PID. The old app cannot fill it.
        let next = RouteKey {
            app: 6,
            activation: old.activation + 1,
            instance: old.instance + 1,
            ..old.clone()
        };
        let options = book.demand.take().unwrap().options;
        book.clear_sample();
        book.demand = Some(CursorDemand {
            route: next.clone(),
            launch: Weak::new(),
            seen: gap,
            options,
        });
        book.publish(sample(old.app, true), Some(next.activation));
        assert!(book.answer(&next, Some(resumed.serial), gap).is_none());
        book.publish(sample(next.app, false), Some(next.activation));
        let fresh = book.answer(&next, Some(resumed.serial), gap).unwrap();
        assert_eq!((fresh.visible, fresh.key.as_str()), (false, "hidden"));
        assert_ne!(fresh.serial, resumed.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);
        book.answer(&next, Some(fresh.serial), gap).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);
    }


    #[test]
    fn m48x_cursor_same_user_key_requires_fresh_delivery_after_fast_side_aba_and_unknown() {
        use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
        let now = Instant::now();
        let (route, mut book) = route_fixture(now);

        // Both cursor sides can point at the same saved user preset. Text
        // equality does not make a delivery on another side transferable.
        let options = CursorActionSets {
            visible: Some("user-preset".into()),
            hidden: Some("user-preset".into()),
        };
        book.demand.as_mut().unwrap().options = options.clone();
        let observed = Arc::new(AtomicU8::new(1));
        let source = observed.clone();
        book.sample.as_mut().unwrap().read = Arc::new(move || {
            let side = match source.load(Relaxed) {
                1 => true,
                2 => false,
                _ => return None,
            };
            Some((side, Duration::from_millis(25)))
        });
        let first = book.answer(&route, None, now).unwrap();
        book.answer(&route, Some(first.serial), now).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);

        observed.store(2, Relaxed);
        let hidden = book.answer(&route, Some(first.serial), now + Duration::from_millis(1)).unwrap();
        assert_eq!((hidden.visible, hidden.key.as_str()), (false, "user-preset"));
        assert!(hidden.serial > first.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);

        observed.store(1, Relaxed);
        let visible_again = book.answer(&route, Some(first.serial), now + Duration::from_millis(2)).unwrap();
        assert_eq!((visible_again.visible, visible_again.key.as_str()), (true, "user-preset"));
        assert!(visible_again.serial > hidden.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);
        assert_eq!(book.answer(&route, Some(hidden.serial), now + Duration::from_millis(3)).unwrap().serial,
            visible_again.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);
        book.answer(&route, Some(visible_again.serial), now + Duration::from_millis(3)).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);

        observed.store(0, Relaxed);
        assert!(book.answer(&route, Some(visible_again.serial), now + Duration::from_millis(4)).is_none());
        assert!(book.offer.is_none());
        assert_eq!(book.demand.as_ref().unwrap().options, options);

        // Even the identical visible sample on the same route, peer, seat
        // and lifetime needs a new delivery after the observed Unknown gap.
        observed.store(1, Relaxed);
        let resumed = book.answer(&route, Some(visible_again.serial), now + Duration::from_millis(5)).unwrap();
        assert!(resumed.serial > visible_again.serial);
        assert_eq!((resumed.visible, resumed.key.as_str()), (true, "user-preset"));
        assert!(!book.offer.as_ref().unwrap().delivered);
        book.answer(&route, Some(resumed.serial), now + Duration::from_millis(5)).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);
        assert_eq!(book.demand.as_ref().unwrap().options, options);
    }


    #[test]
    fn m49v_accepted_sample_aba_between_exchanges_never_reuses_old_delivery() {
        let now = Instant::now();
        let (route, mut book) = route_fixture(now);
        book.demand.as_mut().unwrap().options = CursorActionSets {
            visible: Some("same-preset".into()), hidden: Some("same-preset".into()),
        };
        let scope = book.sample.as_ref().unwrap().scope;
        let peer = book.sample.as_ref().unwrap().peer;
        let target = book.sample.as_ref().unwrap().target;
        let lifetime = book.sample.as_ref().unwrap().lifetime.clone();
        let sample = |side, target, lifetime| Sample {
            scope, peer, target, lifetime,
            read: Arc::new(move || Some((side, Duration::from_millis(45)))),
        };
        book.publish(sample(true, target, lifetime.clone()), Some(route.activation));
        let first = book.answer(&route, None, now).unwrap();
        book.answer(&route, Some(first.serial), now).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);
        // Ordinary same-side, same-identity sampling is not a new map.
        book.publish(sample(true, target, lifetime.clone()), Some(route.activation));
        assert_eq!(book.answer(&route, None, now).unwrap().serial, first.serial);
        assert!(book.offer.as_ref().unwrap().delivered);

        // A different admitted observation can arrive, then return to the
        // same side and same key before the guest's next exchange.
        book.publish(sample(false, target, lifetime.clone()), Some(route.activation));
        book.publish(sample(true, target, lifetime.clone()), Some(route.activation));
        let resumed = book.answer(&route, Some(first.serial), now + Duration::from_millis(31)).unwrap();
        assert!(resumed.serial > first.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);
        assert_eq!((resumed.visible, resumed.key.as_str()), (true, "same-preset"));
        book.answer(&route, Some(resumed.serial), now + Duration::from_millis(32)).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);

        // Even a same-key target replacement and return may not inherit
        // the previous delivery. A fresh receipt works on the exact route.
        book.publish(sample(true, (target.0, target.1, target.2 + 1), lifetime.clone()), Some(route.activation));
        book.publish(sample(true, target, lifetime.clone()), Some(route.activation));
        let next = book.answer(&route, Some(resumed.serial), now + Duration::from_millis(33)).unwrap();
        assert!(next.serial > resumed.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);
        book.answer(&route, Some(next.serial), now + Duration::from_millis(34)).unwrap();
        assert!(book.offer.as_ref().unwrap().delivered);

        // Cover/menu retirement expires the policy, not the saved choices.
        book.clear_sample();
        assert!(book.answer(&route, Some(next.serial), now + Duration::from_millis(35)).is_none());
        assert_eq!(book.demand.as_ref().unwrap().options.visible.as_deref(), Some("same-preset"));
        book.publish(sample(true, target, lifetime), Some(route.activation));
        let fresh = book.answer(&route, Some(next.serial), now + Duration::from_millis(36)).unwrap();
        assert!(fresh.serial > next.serial);
        assert!(!book.offer.as_ref().unwrap().delivered);
    }

    struct Memory {
        raw: RefCell<String>,
        writes: Cell<usize>,
        selections: Mutex<Selections>,
        choice: BindingChoice,
    }
    impl Memory {
        fn new() -> Self {
            let choice = BindingChoice::Custom(LayoutId::try_from("1".repeat(32)).unwrap());
            let mut selections = Selections::default();
            selections.choices.insert(91, choice.clone());
            Self {
                raw: RefCell::new(r#""controller_mappings" {
                    "preset" { "id" "0" "name" "First" }
                    "preset" { "id" "1" "name" "Second" }
                    "vendor" "left" "vendor" "right" }"#.into()),
                writes: Cell::new(0), selections: Mutex::new(selections), choice,
            }
        }
        fn version(&self, revision: u64) -> Version {
            let doc = LayoutDocument::parse(&self.raw.borrow()).unwrap();
            Version {choice: self.choice.clone(), revision, digest: layout_sha256(&doc)}
        }
        fn read(&self) -> Result<String,String> { Ok(self.raw.borrow().clone()) }
        fn replace(&self, old: &str, new: &[u8]) -> Result<(),String> {
            let mut raw = self.raw.borrow_mut();
            if raw.as_str() != old {return Err("conflict".into());}
            *raw = std::str::from_utf8(new).unwrap().to_owned();
            self.writes.set(self.writes.get()+1);
            Ok(())
        }
        fn edit(&self, version: &Version, side: CursorVisibility, key: Option<&str>)
            -> Result<(u64,String,CursorActionSets),String> {
            edit_selected(&self.selections,7,91,version,&|| true,|| self.read(),
                |old, new| self.replace(old,new), side,key)
        }
    }

    #[test]
    fn w52_cursor_private_memory_read_cas_reload_noop_and_selection_aba() {
        let f = Memory::new();
        let v0 = f.version(0);
        let read = |version: &Version| read_selected(&f.selections,7,91,version,&|| true,|| f.read());
        assert_eq!(read(&v0).unwrap(),CursorActionSets::default());
        assert_eq!(f.edit(&v0,Hidden,None).unwrap().0,0);
        assert_eq!(f.writes.get(),0); // original formatting untouched
        let (rev,digest,saved)=f.edit(&v0,Visible,Some("Second")).unwrap();
        let v1=Version{revision:rev,digest,choice:f.choice.clone()};
        assert_eq!((rev,saved.target(Visible),saved.target(Hidden)),(1,Some("Second"),None));
        assert_eq!(read(&v1).unwrap(),saved);
        assert!(read(&v0).is_err());
        assert!(f.edit(&v0,Hidden,Some("First")).is_err());
        let (rev,digest,saved)=f.edit(&v1,Hidden,Some("First")).unwrap();
        let v2=Version{revision:rev,digest,choice:f.choice.clone()};
        assert_eq!(read(&v2).unwrap(),saved);
        assert_eq!((saved.target(Visible),saved.target(Hidden)),(Some("Second"),Some("First")));
        assert_eq!(f.edit(&v2,Visible,Some("Second")).unwrap().0,2);
        assert_eq!(f.writes.get(),2);
        let raw=f.read().unwrap();
        let template=BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Gamepad));
        update_selection(&mut f.selections.lock().unwrap(),91,template.clone());
        assert!(read(&v2).is_err());
        assert!(f.edit(&v2,Hidden,None).is_err());
        let template_version=Version{choice:template,revision:3,digest:v2.digest.clone()};
        assert!(read(&template_version).is_err());
        assert!(f.edit(&template_version,Visible,None).is_err());
        update_selection(&mut f.selections.lock().unwrap(),91,f.choice.clone());
        assert!(f.edit(&v2,Visible,None).is_err());
        assert_eq!(f.read().unwrap(),raw);
        assert_eq!(f.writes.get(),2);
    }

    #[test]
    fn w52_cursor_replaced_inspection_and_session_retirement_are_not_a_current_origin() {
        let f=Memory::new();
        let version=f.version(0);
        let origin=Origin{owner:model::account_to_steam_id(7),login:15,app:91,endpoint:("pad",8)};
        let original=InspectionTicket{owner:origin.owner,login:15,app:91,request:1,
            steam_root:"synthetic-root".into(),install_dir:"copy-one".into(),
            choice:f.choice.clone(),revision:0,preferences:0};
        let mut book=InspectionBook::default();
        assert!(admitted_ticket(&book,&origin,&version,None).is_none());
        assert!(book.register(original.clone()));
        assert_eq!(admitted_ticket(&book,&origin,&version,None),Some(&original));
        let newer=InspectionTicket{request:2,install_dir:"copy-two".into(),..original.clone()};
        assert!(book.register(newer.clone()));
        assert!(admitted_ticket(&book,&origin,&version,Some(&original)).is_none());
        assert_eq!(admitted_ticket(&book,&origin,&version,Some(&newer)),Some(&newer));
        book.retire(origin.owner,origin.login);
        assert!(admitted_ticket(&book,&origin,&version,Some(&newer)).is_none());
    }

    #[test]
    fn w52_cursor_owner_app_endpoint_scope_and_late_failure_never_publish() {
        let owner=model::account_to_steam_id(7);
        let endpoint=("synthetic-roster",5);
        let origin=Origin{owner,login:12,app:91,endpoint};
        assert!(origin.matches(owner,12,91,&endpoint));
        assert!(!origin.matches(model::account_to_steam_id(9),12,91,&endpoint));
        assert!(!origin.matches(owner,13,91,&endpoint));
        assert!(!origin.matches(owner,12,92,&endpoint));
        assert!(!origin.matches(owner,12,91,&("synthetic-roster",6)));
        assert!(!origin.matches(owner,12,91,&("other-roster",5)));
        let f=Memory::new();
        let v=f.version(0);
        let before=f.read().unwrap();
        let checks=Cell::new(0);
        let drops_before_publish=|| { let n=checks.get(); checks.set(n+1); n==0 };
        assert!(edit_selected(&f.selections,7,91,&v,&drops_before_publish,||f.read(),
            |old,new|f.replace(old,new),Hidden,Some("First")).is_err());
        assert!(f.edit(&v,Hidden,Some("Missing")).is_err());
        assert!(edit_selected(&f.selections,7,91,&v,&||true,||f.read(),
            |_,_| Err("disk refused replacement".into()),Visible,Some("First")).is_err());
        let wrong_digest=Version{digest:"a".repeat(64),..v.clone()};
        assert!(f.edit(&wrong_digest,Hidden,Some("First")).is_err());
        assert_eq!(f.read().unwrap(),before);
        assert_eq!(f.writes.get(),0);
        assert_eq!(f.selections.lock().unwrap().revisions.get(&91),None);

        // Another writer changes *only the raw encoding* between draft and
        // publication. A matching parsed digest is not permission to overwrite it.
        let changed=format!("{before}\n ");
        let result=edit_selected(&f.selections,7,91,&v,&||true,||f.read(),|old,new|{
            *f.raw.borrow_mut()=changed.clone();
            f.replace(old,new)
        },Hidden,Some("First"));
        assert!(result.is_err());
        assert_eq!(f.read().unwrap(),changed);
        assert_eq!(f.writes.get(),0);
        assert_eq!(f.selections.lock().unwrap().revisions.get(&91),None);

        // Reject an observation if the file changes between the two reads.
        let n=Cell::new(false);
        assert!(read_selected(&f.selections,7,91,&v,&||true,|| {
            Ok(if n.replace(true) {before.clone()} else {changed.clone()})
        }).is_err());
    }
}
