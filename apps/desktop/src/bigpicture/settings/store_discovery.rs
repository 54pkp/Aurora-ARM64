//! Settings Store management routes and authoritative queue preference reply owner.
use super::*;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const MAX_REQUEST: Duration = Duration::from_secs(30);
static NEXT_VISIT: AtomicU64 = AtomicU64::new(1);
type Values = [Option<bool>; 6];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Pane { Mature, Exclusions, Discovery, NewOnSteam, Platform, DeckFeedback, Broadcasts }
impl Pane {
    const ALL: [Self; 7] = [Self::Mature, Self::Exclusions, Self::Discovery,
        Self::NewOnSteam, Self::Platform, Self::DeckFeedback, Self::Broadcasts];
    fn suffix(self) -> &'static str {
        match self { Self::Mature=>"mature",Self::Exclusions=>"exclusions",Self::Discovery=>"discovery",
            Self::NewOnSteam=>"new",Self::Platform=>"platform",Self::DeckFeedback=>"feedback",Self::Broadcasts=>"broadcasts" }
    }
    pub(super) fn title(self) -> String {
        let (token, fallback) = match self {
            Self::Mature=>("#StoreSettings_MatureContent_Label","Mature Content"),
            Self::Exclusions=>("#StoreSettings_Exclusions_Label","Exclude from My Store"),
            Self::Discovery=>("#StoreSettings_DiscoveryQueue_Label","Discovery Queue Content"),
            Self::NewOnSteam=>("#StoreSettings_NewOnSteamQueue_Label","New On Steam Queue Content"),
            Self::Platform=>("#StoreSettings_Platforms_Label","Platform Preference"),
            Self::DeckFeedback=>("#StoreSettings_SteamDeckFeedback_Label","Steam Deck Feedback"),
            Self::Broadcasts=>("#StoreSettings_LiveBroadcasts_Label","Live Broadcasts"),
        };
        i18n::steam_loc_or(token,fallback)
    }
    pub(super) fn note(self) -> String {
        let (token, fallback) = match self {
            Self::Mature=>("#StoreSettings_MatureContent_Description","Manage the mature content you might view on the Store and Community"),
            Self::Exclusions=>("#StoreSettings_Exclusions_Description","Manage the types of products, tags, and specific titles you don't want to appear in your Store"),
            Self::Discovery=>("#StoreSettings_DiscoveryQueue_Description","Customize your Discovery Queue by excluding some products"),
            Self::NewOnSteam=>("#StoreSettings_NewOnSteamQueue_Description","Customize your New On Steam Queue by excluding some products"),
            Self::Platform=>("#StoreSettings_Platforms_Description","Select your operating system(s) to exclude games you can't play from appearing in your Store"),
            Self::DeckFeedback=>("#StoreSettings_SteamDeckFeedback_Description","Allow Steam to ask about playing games on Steam Deck"),
            Self::Broadcasts=>("#StoreSettings_LiveBroadcasts_Description","Manage the visibility of developer broadcasts on their store pages"),
        };
        i18n::steam_loc_or(token,fallback)
    }
    fn queue(self) -> Option<u8> {
        match self {Self::Discovery=>Some(0),Self::NewOnSteam=>Some(3),_=>None}
    }
    fn account_readback(self) -> bool {
        matches!(self, Self::Platform | Self::Exclusions | Self::Broadcasts)
    }
    fn official_editor(self) -> bool {
        self.account_readback() || matches!(self, Self::Mature | Self::DeckFeedback)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Scope {
    owner: Option<model::SteamId>, epoch: u64, login: u64, connection: Option<u64>,
    generation: u64, visit: u64, since: u64, online: bool, demo: bool,
}
impl Scope {
    fn capture(bp:&BigPicture,f:&Frame<'_>)->Option<Self>{
        let state=&f.app.state;
        let generation=super::security::personal_action_generation();
        (bp.active && bp.is_steam_skin() && !bp.in_game() && bp.page()==Page::Settings
            && bp.settings.section==STORE_SETTINGS && generation!=u64::MAX
            && !f.app.exiting && listed_dropdown_root(bp)
            && !bp.is_lock_screen_active() && !bp.launch_modal_owns_input()
            && !f.app.overlay.is_visible() && f.app.launch_popup.is_none()
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store))
            .then_some(Self {
                owner:crate::offline_ui::session_owner(state),epoch:state.launch_epoch,
                login:f.app.qam_identity_epochs().0,
                connection:state.store_preferences_connection(),generation,visit:bp.page_focus_epoch,
                since:bp.page_since.to_bits(),online:state.online(),demo:f.app.demo,
            })
    }
    fn action_current(self,bp:&BigPicture,f:&Frame<'_>,ctx:&egui::Context)->bool{
        Self::capture(bp,f)==Some(self) && ctx.current_pass_index()==0
            && !ctx.will_discard() && !settings_dropdown_open(bp)
            && crate::bigpicture::handoff::focused(ctx)
    }
    fn authenticated(self) -> bool {
        !self.demo && self.owner.is_some_and(|owner| owner != 0)
            && self.epoch != 0 && self.login != 0 && self.generation != u64::MAX
    }
    fn remote(self)->Option<model::SteamId>{
        (self.authenticated() && self.online && self.connection.is_some())
            .then_some(self.owner).flatten()
    }
    // Strict equality for every action and result stays unchanged.
    fn same_owner_visit(self, next: Self) -> bool {
        self.authenticated() && next.authenticated()
            && Self { connection: next.connection, online: next.online, ..self } == next
    }
    // personal_action_generation advances on Link events as well as login.
    // Only a genuine observed transport change with a separately identical
    // authenticated login can recover the parent anchor, NEVER the old lease.
    fn transport_parent_return(self, next: Self) -> bool {
        self.same_owner_visit(next)
            || (self.authenticated() && next.authenticated()
                && (self.connection != next.connection || self.online != next.online)
                && Self { connection: next.connection, online: next.online,
                    generation: next.generation, ..self } == next)
    }

    fn root_key(self,pane:Pane)->String {
        format!("store-management-{:016x}-{}",Id::new(self).value(),pane.suffix())
    }
}

pub(super) fn management_pane(key:&str)->Option<Pane>{
    let (stamp,suffix)=key.strip_prefix("store-management-")?.split_once('-')?;
    if stamp.len()!=16 || !stamp.bytes().all(|b|b.is_ascii_hexdigit()){return None;}
    Pane::ALL.into_iter().find(|p|p.suffix()==suffix)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice { Idle, Checking, Failed, Unverified, Mismatch, Saved }

impl Notice {
    fn needs_retry(self) -> bool {
        matches!(self, Self::Failed | Self::Unverified | Self::Mismatch)
    }
}
struct Pending {
    _lease: Arc<()>, reply: oneshot::Receiver<Result<client::DiscoveryPreferencesReadback,String>>,
    scope: Scope, pane: Pane, serial: u64,
    change: Option<(u8,bool)>, deadline: Instant,
}
struct AccountPending {
    _lease: Arc<()>,
    reply: oneshot::Receiver<Result<client::StoreAccountPreferences,String>>,
    deadline: Instant,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AccountEditor {
    #[default]
    Idle,
    OpenOnly { deadline: Instant },
    AwaitBlur { deadline: Instant },
    AwaitReturn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorStep { Wait, Retire, Read }
struct Active {
    scope: Scope, pane: Pane, serial: u64, revision: u64, rendered_revision: u64,
    viewport: egui::ViewportId, ctx: egui::Context, frame: u64, pass: u64,
    opener: Id, old_scroll: (f32,f32), snapshot: Option<client::DiscoveryPreferencesReadback>, pending: Option<Pending>, notice: Notice,
    account_values: Option<client::StoreAccountPreferences>,
    account_pending: Option<AccountPending>,
    account_refresh: client::state::StorePreferencesRefresh,
    account_editor: AccountEditor,
    editor_lease: Arc<()>,
    refresh_focus: RefreshFocus,
}
struct BackFence {
    scope: Scope, ctx: egui::Context, viewport: egui::ViewportId,
    frame: u64,
}
thread_local! {
    static NAV: RefCell<Option<Active>> = const { RefCell::new(None) };
    static BACK_FENCE: RefCell<Option<BackFence>> = const { RefCell::new(None) };
}

fn same_back_surface(scope: Scope, bp: &BigPicture) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game()
        && bp.page() == Page::Settings && bp.settings.section == STORE_SETTINGS
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && !bp.is_lock_screen_active() && !bp.launch_modal_owns_input()
        && bp.page_focus_epoch == scope.visit && bp.page_since.to_bits() == scope.since
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store)
}
fn same_back_visit(scope: Scope, bp: &BigPicture) -> bool {
    same_back_surface(scope,bp) && scope.generation != u64::MAX
        && super::security::personal_action_generation() == scope.generation
}

fn back_consumed(bp: &BigPicture) -> bool {
    BACK_FENCE.with(|slot| {
        let mut fence = slot.borrow_mut();
        let current = fence.as_ref().is_some_and(|v| {
            same_back_visit(v.scope, bp)
                && v.viewport == v.ctx.viewport_id()
                && v.frame == v.ctx.cumulative_frame_nr()
        });
        if !current { fence.take(); }
        current
    })
}

fn field_label(index:usize)->String {
    // The wire contract is a six-entry optional array in this exact order.
    match index {
        0=>t!("Include upcoming releases").into(),
        1=>t!("Exclude Early Access games").into(),
        2=>t!("Exclude videos").into(),
        3=>t!("Exclude software").into(),
        4=>t!("Exclude DLC").into(),
        5=>t!("Exclude soundtracks").into(),
        _=>String::new(),
    }
}
fn reconcile(kind: u8, change: Option<(u8, bool)>, read: client::DiscoveryPreferencesReadback)
    -> Option<Notice>
{
    use client::DiscoveryPreferencesVerification as V;
    if !read.matches_request(kind, change) { return None; }
    Some(match read.verification {
        V::Read if read.values.iter().all(Option::is_none) => Notice::Unverified,
        V::Read | V::AlreadyCurrent => Notice::Idle,
        V::Matched => Notice::Saved,
        V::Mismatch => Notice::Mismatch,
        V::Unverified => Notice::Unverified,
    })
}
struct QueueDispatch {
    owner: model::SteamId, launch_epoch: u64, kind: u8, change: Option<client::DiscoveryPreferenceEdit>,
    request: std::sync::Weak<()>,
    reply: oneshot::Sender<Result<client::DiscoveryPreferencesReadback,String>>,
}
impl QueueDispatch {
    fn into_command(self) -> client::Command {
        client::Command::DiscoveryPreferences {
            owner:self.owner,launch_epoch:self.launch_epoch,kind:self.kind,change:self.change,
            request:self.request,reply:client::DiscoveryPreferencesReply::new(self.reply),
        }
    }
}
fn request_queue(view:&mut Active,expected:Option<(u64,u64)>,change:Option<(u8,bool)>,
    send:impl FnOnce(QueueDispatch))->bool {
    let (Some(owner),Some(kind))=(view.scope.remote(),view.pane.queue()) else {return false;};
    if view.pending.is_some() || expected.is_some_and(|stamp| stamp!=(view.serial,view.revision)) {
        return false;
    }
    let edit = if let Some((index, wanted)) = change {
        let Some(shown) = view.snapshot else { return false; };
        // A painted toggle is never an unconditional "set". Keep its queue,
        // region and observed old value together all the way to preflight.
        if shown.values.get(usize::from(index)).copied().flatten() != Some(!wanted) { return false; }
        let Some(bound) = shown.bind_edit(kind, index, wanted) else { return false; };
        Some(bound)
    } else { None };
    let lease=Arc::new(());
    let (tx,reply)=oneshot::channel();
    let deadline=Instant::now()+MAX_REQUEST;
    send(QueueDispatch {
        owner,launch_epoch:view.scope.epoch,kind,change:edit,request:Arc::downgrade(&lease),reply:tx,
    });
    view.pending=Some(Pending{_lease:lease,reply,scope:view.scope,pane:view.pane,serial:view.serial,change,deadline});
    view.notice=Notice::Checking;
    view.revision=view.revision.saturating_add(1);
    view.ctx.request_repaint();
    true
}
fn request(view:&mut Active,client:&client::Client,change:Option<(u8,bool)>)->bool {
    request_queue(view,None,change,|dispatch| {client.send(dispatch.into_command());})
}
fn request_from_row(view:&mut Active,client:&client::Client,serial:u64,revision:u64,
    change:Option<(u8,bool)>)->bool {
    request_queue(view,Some((serial,revision)),change,|dispatch| {client.send(dispatch.into_command());})
}
// Only an owning panel may request read-only global preferences, distinct
// from a Discovery/New queue. No account write path exists here.
fn request_account(view: &mut Active, client: &client::Client) -> bool {
    let Some(owner) = view.scope.remote() else { return false; };
    if !view.pane.account_readback() || view.account_pending.is_some() { return false; }
    let lease = Arc::new(());
    let (tx, reply) = oneshot::channel();
    client.send(client::Command::StoreAccountPreferences {
        owner, launch_epoch: view.scope.epoch, request: Arc::downgrade(&lease),
        reply: client::StoreAccountPreferencesReply::new(tx),
    });
    begin_account_readback(view, lease, reply, Instant::now());
    true
}

fn begin_account_readback(
    view: &mut Active, lease: Arc<()>,
    reply: oneshot::Receiver<Result<client::StoreAccountPreferences, String>>, now: Instant,
) {
    view.account_values = None; // a refresh never certifies the previous observation
    view.account_pending = Some(AccountPending { _lease: lease, reply, deadline: now + MAX_REQUEST });
    view.account_refresh.sent(now);
    view.notice = Notice::Checking;
    view.revision = view.revision.saturating_add(1);
    view.ctx.request_repaint();
}

// Before polling any already-queued receipt, invalidate both displayed values
// and the in-flight lease. A notification never supplies an account value.
fn observe_account_preference_change(view: &mut Active, revision: u64, now: Instant) -> bool {
    if !view.pane.account_readback() || view.scope.remote().is_none()
        || !view.account_refresh.observe(revision, now) { return false; }
    view.account_pending = None;
    view.account_values = None;
    view.notice = Notice::Checking;
    view.revision = view.revision.saturating_add(1);
    view.ctx.request_repaint();
    true
}

fn poll_account(view: &mut Active, mut clock: impl FnMut() -> Instant) {
    // A read-only snapshot is never a projection for a disconnected or
    // unauthenticated panel, even if its reply has already been queued.
    if view.scope.remote().is_none() {
        let pending = view.account_pending.take().is_some();
        let value = view.account_values.take().is_some();
        if pending || value {
            view.notice = Notice::Idle;
            view.revision = view.revision.saturating_add(1);
            view.ctx.request_repaint();
        }
        return;
    }
    let Some(pending) = view.account_pending.as_mut() else { return; };
    let now = clock();
    let result = if now >= pending.deadline {
        Some(Err(String::new()))
    } else {
        let reply = pending.reply.try_recv();
        if clock() >= pending.deadline { Some(Err(String::new())) }
        else { match reply {
            Ok(result) => Some(result),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(_) => Some(Err(String::new())),
        }}
    };
    let Some(result) = result else {
        view.ctx.request_repaint_after(Duration::from_millis(120).min(pending.deadline.saturating_duration_since(now)));
        return;
    };
    view.account_pending = None;
    view.revision = view.revision.saturating_add(1);
    match result {
        Ok(value) if account_known(view.pane, Some(value)) => {
            view.account_values = Some(value);
            view.notice = Notice::Idle;
        }
        Ok(_) => {
            // Unrelated fields do not confirm this pane; absent tags are not
            // a confirmed empty list. The same explicit read can be retried.
            view.account_values = None;
            view.notice = Notice::Unverified;
        }
        Err(_) => { view.account_values = None; view.notice = Notice::Failed; }
    }
    view.ctx.request_repaint();
}

fn poll(view:&mut Active){ poll_with_clock(view,Instant::now); }

#[cfg(test)]
fn poll_at(view:&mut Active,now:Instant){ poll_with_clock(view,||now); }

fn poll_with_clock(view:&mut Active,mut clock:impl FnMut()->Instant){
    let Some(pending)=view.pending.as_mut() else {return;};
    if view.scope.remote().is_none() || pending.scope != view.scope
        || pending.pane != view.pane || pending.serial != view.serial
        || view.pane.queue().is_none()
    {
        view.pending=None;view.snapshot=None;view.notice=Notice::Failed;
        view.revision=view.revision.saturating_add(1);
        view.ctx.request_repaint();
        return;
    }
    let now=clock();
    // A queued value is not an in-time receipt. A delayed render must not
    // accept an already expired reply, including a seemingly successful
    // write/readback. Retire its capability and display Unknown/Retry.
    let outcome=if now>=pending.deadline {
        Some(Err(String::new()))
    } else {
        let reply=pending.reply.try_recv();
        // The process may be descheduled across the deadline even between
        // the nonblocking receive and consumption of its result.
        if clock()>=pending.deadline {Some(Err(String::new()))}
        else {match reply {
            Ok(result)=>Some(result),
            Err(oneshot::error::TryRecvError::Empty)=>None,
            Err(_)=>Some(Err(String::new())),
        }}
    };
    let Some(outcome)=outcome else {
        view.ctx.request_repaint_after(Duration::from_millis(120).min(pending.deadline.saturating_duration_since(now)));
        return;
    };
    let change=pending.change;
    view.pending=None;
    view.revision=view.revision.saturating_add(1);
    let settled=outcome.ok().and_then(|read|
        view.pane.queue().and_then(|kind| reconcile(kind,change,read))
            .map(|notice| (notice,read)));
    match settled {
        Some((notice,read)) => {
            // Match, conflict and unverified target all get their *current*
            // independent snapshot. A missing/ambiguous field remains None.
            view.notice=notice;
            view.snapshot=Some(read);
        }
        None=>{view.notice=Notice::Failed;view.snapshot=None;}
    }
    view.ctx.request_repaint();
}

pub(super) fn retire(){
    NAV.with(|slot|{slot.borrow_mut().take();});
    BACK_FENCE.with(|slot|{slot.borrow_mut().take();});
}

// Like the native notification preference view, do not retain a weak request
// capability on a frame where this owning surface was not painted.
fn register_retirement(ctx:&egui::Context){
    let key=Id::new("w50-store-preference-retirement-hook");
    let registered=ctx.data_mut(|d|{
        let flag=d.get_temp_mut_or_default::<bool>(key);
        std::mem::replace(flag,true)
    });
    if !registered {
        ctx.on_end_pass("w50-store-preference-retirement",Arc::new(|ui|{
            let ctx=ui.ctx();
            if ctx.will_discard(){return;}
            NAV.with(|slot|{
                let mut state=slot.borrow_mut();
                if state.as_ref().is_some_and(|v|&v.ctx==ctx && v.viewport==ctx.viewport_id()
                    &&(v.frame!=ctx.cumulative_frame_nr()||v.pass!=ctx.cumulative_pass_nr())){
                    state.take();
                }
            });
            BACK_FENCE.with(|slot| {
                let mut fence=slot.borrow_mut();
                if fence.as_ref().is_some_and(|v|&v.ctx==ctx && v.viewport==ctx.viewport_id()
                    &&v.frame!=ctx.cumulative_frame_nr()){fence.take();}
            });
        }));
    }
}

fn row_id(key:&str)->Id{Id::unique(("bp-set-row",STORE_SETTINGS,key))}
fn child_key(serial:u64,revision:u64,control:&str)->String{
    format!("store-preference-{serial}-{revision}-{control}")
}
fn open(pane:Pane,scope:Scope,bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context){
    if !scope.action_current(bp,f,ctx) || back_consumed(bp){return;}
    let serial=NEXT_VISIT.fetch_add(1,Ordering::Relaxed);
    let opener=row_id(&scope.root_key(pane));
    let scroll=bp.scroller("rows");
    let old_scroll=(scroll.pos,scroll.target);
    scroll.pos=0.0;scroll.target=0.0;
    let mut view=Active{scope,pane,serial,revision:0,rendered_revision:0,viewport:ctx.viewport_id(),ctx:ctx.clone(),
        frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr(),opener,old_scroll,
        snapshot:None,pending:None,notice:Notice::Idle,
        account_values:None,account_pending:None,account_editor:AccountEditor::Idle,editor_lease:Arc::new(()),
        account_refresh:client::state::StorePreferencesRefresh::with_revision(f.app.state.store_preferences_revision),refresh_focus:RefreshFocus::default()};
    // Explicit Manage opens its exact kind. The two sources do not proxy
    // for each other (global account vs. per-queue).
    if pane.queue().is_some(){request(&mut view,&f.app.client,None);}
    else if pane.account_readback(){request_account(&mut view,&f.app.client);}
    let back=row_id(&child_key(serial,0,"back"));
    NAV.with(|slot|*slot.borrow_mut()=Some(view));
    register_retirement(ctx);
    bp.focus.take_press();
    bp.focus.redirect_direction(back);
    bp.settings.last_focus=Some(back);
    bp.settings.last_row_index=None;
    bp.settings.rows_paused=None;
    ctx.request_repaint();
}

pub(super) fn root_rows(bp:&BigPicture,f:&Frame<'_>)->Vec<Row>{
    let Some(scope)=Scope::capture(bp,f) else {
        let reason = if bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store) {
            t!("Restricted by Family View PIN")
        } else { t!("Unavailable") };
        return vec![info(t!("Store preferences"),reason)];
    };
    Pane::ALL.into_iter().map(|pane| {
        let key=scope.root_key(pane);
        // Preserve all content in the narrow generic fallback. The native
        // Store renderer takes title/note from Pane metadata and uses this
        // same action and stable key, never a second registration.
        let label=format!("{} · {}\n{}",pane.title(),t!("Manage"),pane.note());
        action_row(&key,icons::CARET_RIGHT,&label,
            act(move|bp,f,ctx|open(pane,scope,bp,f,ctx)))
    }).collect()
}

fn info(label:impl Into<String>,value:impl Into<String>)->Row{
    Row::Info{label:label.into(),value:value.into()}
}

/// Context-free physical Back is handled before the ordinary Settings body/rail.
/// Close precisely this visit and restore its original parent anchor.
pub(super) fn consume_back(bp:&mut BigPicture)->bool{
    let view=NAV.with(|slot|slot.borrow_mut().take());
    let Some(mut view)=view else {
        // The explicit row Back, the queued controller B and the existing
        // parent rail observation share this one visit. A duplicate edge
        // in this same frame must not close the newly restored root as well.
        if back_consumed(bp) { bp.focus.take_press(); return true; }
        return false;
    };
    if !same_back_surface(view.scope, bp) || view.viewport!=view.ctx.viewport_id() {
        // The old child no longer owns B (e.g. a higher PIN surface).
        return false;
    }
    if !same_back_visit(view.scope, bp) {
        // The link/login event can precede paint in this exact frame. B owns
        // only the old child; immediately drop every capability/value, but
        // defer anchor recovery until panel_rows sees the real current login.
        // Never restore another account's focus or forward this B to the root.
        view.pending=None;view.account_pending=None;view.snapshot=None;view.account_values=None;
        view.account_editor=AccountEditor::Idle;view.editor_lease=Arc::new(());
        view.notice=Notice::Idle;view.revision=view.revision.saturating_add(1);
        bp.focus.take_press();bp.focus.retire_drawer_pointer_for_repaint();
        bp.settings.pending_step=None;
        view.ctx.request_repaint();
        NAV.with(|slot|*slot.borrow_mut()=Some(view));
        return true;
    }
    let opener=view.opener;
    let scope=view.scope;
    restore_parent(view, scope, opener, bp);
    true
}

fn restore_parent(view: Active, scope: Scope, opener: Id, bp: &mut BigPicture) {
    let scroll=bp.scroller("rows");scroll.pos=view.old_scroll.0;scroll.target=view.old_scroll.1;
    bp.focus.take_press();bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(opener);bp.preferred=Some(opener);
    bp.settings.last_focus=Some(opener);bp.settings.last_row_index=None;
    bp.settings.rows_paused=None;bp.settings.pending_step=None;
    let frame=view.ctx.cumulative_frame_nr();
    BACK_FENCE.with(|slot|*slot.borrow_mut()=Some(BackFence{
        scope,ctx:view.ctx.clone(),viewport:view.viewport,frame,
    }));
    view.ctx.request_repaint();
}
pub(super) fn panel_current(serial:u64,bp:&BigPicture,f:&Frame<'_>,ctx:&egui::Context)->bool{
    NAV.with(|slot|slot.borrow().as_ref().is_some_and(|v|{
        v.serial==serial && &v.ctx==ctx && v.viewport==ctx.viewport_id() && v.scope.action_current(bp,f,ctx)
            && v.frame==ctx.cumulative_frame_nr() && v.pass==ctx.cumulative_pass_nr()
    }))
}

/// The distinct local Aurora filters stay behind their own currently
/// authenticated Store disclosure; anonymous/replaced panels cannot edit.
pub(super) fn panel_local_current(serial:u64,bp:&BigPicture,f:&Frame<'_>,ctx:&egui::Context)->bool {
    panel_current(serial,bp,f,ctx)
        && NAV.with(|slot|slot.borrow().as_ref().is_some_and(|v|v.scope.authenticated()))
}

fn queue_rows(view:&Active)->Vec<Row>{
    let serial=view.serial;let revision=view.revision;
    let status=if view.scope.remote().is_none(){t!("This page needs a connection to Steam.")}
        else {match view.notice{
            Notice::Idle=>if view.snapshot.is_some_and(|r|r.values.iter().any(Option::is_some)){t!("Ready")}else{t!("Unknown")},
            Notice::Checking=>t!("Checking"),
            Notice::Failed | Notice::Unverified => t!("Steam has not confirmed this queue preference."),
            Notice::Mismatch=>t!("Steam returned a different queue preference."),
            Notice::Saved=>t!("Queue preference saved and verified."),
        }};
    let mut rows=vec![info(view.pane.title(),status)];
    for index in 0..6u8 {
        let title=field_label(index as usize);
        let known=view.scope.remote().and_then(|_|view.snapshot.and_then(|r|r.values[index as usize]));
        if let Some(on)=known {
            let enabled=view.pending.is_none() && view.scope.remote().is_some();
            // Keep the switch on the last confirmed value. Only the row
            // being edited shows the requested value, never as a saved state.
            let note = match view.pending.as_ref().and_then(|request| request.change) {
                Some((field, wanted)) if field == index => format!(
                    "{}: {}", t!("Pending"), if wanted { t!("On") } else { t!("Off") },
                ).into(),
                _ if !enabled => std::borrow::Cow::Borrowed(t!("Checking")),
                _ => std::borrow::Cow::Borrowed(""),
            };
            rows.push(toggle_enabled(child_key(serial,revision,&format!("flag-{index}")),&title,
                &note,on,enabled,
                act(move|bp,f,ctx|{
                    if !panel_current(serial,bp,f,ctx){return;}
                    NAV.with(|slot|{
                        let mut state=slot.borrow_mut();
                        if let Some(active)=state.as_mut(){
                            request_from_row(active,&f.app.client,serial,revision,Some((index,!on)));
                        }
                    });
                })));
        }else{
            // Unknown is not a false value. Never offer a write based on it.
            rows.push(info(title,t!("Unknown")));
        }
    }
    if view.pending.is_none() && view.scope.remote().is_some() {
        let label=if view.notice.needs_retry() {t!("Retry")}else{t!("Refresh")};
        rows.push(action_row(&child_key(serial,revision,"retry"),icons::REFRESH,label,
            act(move|bp,f,ctx|{
                if !panel_current(serial,bp,f,ctx){return;}
                NAV.with(|slot|{
                    let mut state=slot.borrow_mut();
                    if let Some(active)=state.as_mut(){
                        request_from_row(active,&f.app.client,serial,revision,None);
                    }
                });
            })));
    }
    rows
}

fn account_copy_available(scope: Scope, pane: Pane) -> bool {
    // The destination is public, but only the current eligible account panel
    // may issue this action. Offline is allowed without asserting a connection.
    pane.official_editor() && scope.authenticated()
}

fn account_editor_available(view: &Active, browser_available: bool) -> bool {
    view.pane.official_editor() && view.scope.remote().is_some()
        && view.account_pending.is_none() && browser_available
}

#[derive(Clone, Copy)]
enum AccountEditorAction { Open, Copy }

fn account_editor_action(
    view: &mut Active, current_panel: bool, revision: u64, action: AccountEditorAction,
    browser_available: bool, now: Instant, queue: impl FnOnce(&std::sync::Weak<()>) -> bool,
) -> bool {
    if !current_panel || view.revision != revision { return false; }
    match action {
        AccountEditorAction::Open if account_editor_available(view, browser_available) =>
            try_account_editor_handoff(view, now, queue),
        AccountEditorAction::Copy if account_copy_available(view.scope, view.pane) => {
            account_editor_clicked(view, false, now);
            view.ctx.copy_text(crate::links::store_preferences_url().into());
            true
        }
        _ => false,
    }
}

fn try_account_editor_handoff(
    view: &mut Active, now: Instant, queue: impl FnOnce(&std::sync::Weak<()>) -> bool,
) -> bool {
    // A refused or busy second handoff cannot revoke the prior opener
    // that already owns the lease, or invalidate its observation.
    let candidate = Arc::new(());
    if !queue(&Arc::downgrade(&candidate)) { return false; }
    view.editor_lease = candidate;
    account_editor_clicked(view, true, now);
    true
}

fn account_editor_clicked(view: &mut Active, browser_queued: bool, now: Instant) {
    // Neither opening nor copying a URL acknowledges a Steam write or
    // certifies the old snapshot. Expire pending reads even if copying offline.
    view.account_pending = None;
    view.account_values = None;
    view.notice = Notice::Idle;
    if !browser_queued { view.editor_lease = Arc::new(()); }
    view.account_editor = if !browser_queued {
        AccountEditor::Idle // copy requires an explicit subsequent refresh
    } else if view.pane.account_readback() {
        AccountEditor::AwaitBlur { deadline: now + MAX_REQUEST }
    } else {
        // Mature and Deck Feedback are browser handoffs only. Bound an unstarted worker just
        // as for a readback pane, but never infer a read from focus changes.
        AccountEditor::OpenOnly { deadline: now + MAX_REQUEST }
    };
    view.revision = view.revision.saturating_add(1);
    view.ctx.request_repaint();
}

// One timely observed blur and return can prompt a fresh read, not a
// write receipt. A much later unrelated blur cannot redeem the opener.
fn account_editor_foreground(state: &mut AccountEditor, focused: bool, now: Instant) -> EditorStep {
    match (*state, focused) {
        (AccountEditor::AwaitBlur { deadline } | AccountEditor::OpenOnly { deadline }, _)
            if now >= deadline =>
        {
            *state = AccountEditor::Idle;
            EditorStep::Retire
        }
        (AccountEditor::AwaitBlur { .. }, false) => {
            *state = AccountEditor::AwaitReturn;
            EditorStep::Wait
        }
        (AccountEditor::AwaitReturn, true) => {
            *state = AccountEditor::Idle;
            EditorStep::Read
        }
        _ => EditorStep::Wait,
    }
}

fn account_editor_readback_due(view: &mut Active, focused: bool, now: Instant) -> bool {
    match account_editor_foreground(&mut view.account_editor, focused, now) {
        EditorStep::Wait => {
            if let AccountEditor::AwaitBlur { deadline } | AccountEditor::OpenOnly { deadline } =
                view.account_editor
            {
                view.ctx.request_repaint_after(deadline.saturating_duration_since(now));
            }
            false
        }
        EditorStep::Retire => {
            view.editor_lease = Arc::new(());
            false
        }
        EditorStep::Read => true,
    }
}

fn account_known(pane: Pane, values: Option<client::StoreAccountPreferences>) -> bool {
    values.is_some_and(|v| match pane {
        Pane::Platform => v.platform_windows.is_some() || v.platform_mac.is_some() || v.platform_linux.is_some(),
        Pane::Broadcasts => v.hide_store_broadcast.is_some() || v.disable_microtrailers.is_some(),
        Pane::Exclusions => v.excluded_tag_count.is_some(),
        _ => false,
    })
}

fn account_flag(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => t!("Enabled"),
        Some(false) => t!("Disabled"),
        None => t!("Unknown"),
    }
}

fn account_rows(view: &Active) -> Vec<Row> {
    let serial = view.serial;
    let revision = view.revision;
    let current_values = if view.scope.remote().is_some() && view.account_pending.is_none() {
        view.account_values
    } else { None };
    let status = if view.scope.remote().is_none() { t!("This page needs a connection to Steam.") }
        else if view.account_pending.is_some() || view.account_refresh.deadline().is_some() { t!("Checking") }
        else if view.notice == Notice::Failed { t!("Unavailable") }
        else if account_known(view.pane, current_values) { t!("Ready") }
        else { t!("Unknown") };
    let mut rows = vec![info(t!("Steam account"),status)];
    let value = current_values.unwrap_or_default();
    match view.pane {
        Pane::Platform => {
            rows.push(info("Windows",account_flag(value.platform_windows)));
            rows.push(info("macOS",account_flag(value.platform_mac)));
            rows.push(info("Linux",account_flag(value.platform_linux)));
        }
        Pane::Broadcasts => {
            rows.push(info(t!("Broadcasts"),account_flag(value.hide_store_broadcast.map(|hide| !hide))));
            rows.push(info(t!("Microtrailers"),account_flag(value.disable_microtrailers.map(|disabled| !disabled))));
        }
        Pane::Exclusions => {
            // Confirmed count of the actual excluded tags, not a discovery
            // queue list or an install-local filter. No private tag names in UI
            // test/capture/readback state; the official editor owns changes.
            rows.push(info(t!("Tags"),value.excluded_tag_count.map(|n| n.to_string())
                .unwrap_or_else(|| t!("Unknown").to_string())));
        }
        _=>(),
    }
    if view.account_pending.is_none() && view.scope.remote().is_some() {
        let label = if view.notice.needs_retry() { t!("Retry") } else { t!("Refresh") };
        rows.push(action_row(&child_key(serial,revision,"account-refresh"),icons::REFRESH,label,
            act(move|bp,f,ctx| {
                if !panel_current(serial,bp,f,ctx) { return; }
                NAV.with(|slot| {
                    if let Some(active) = slot.borrow_mut().as_mut().filter(|v|v.serial==serial && v.revision==revision) {
                        active.account_editor = AccountEditor::Idle;
                        active.editor_lease = Arc::new(());
                        request_account(active,&f.app.client);
                    }
                });
            })));
    }
    rows
}

fn account_editor_rows(view: &Active) -> Vec<Row> {
    let serial = view.serial;
    let revision = view.revision;
    let mut rows = Vec::new();
    if !account_copy_available(view.scope, view.pane) { return rows; }
    rows.push(info(t!("Steam account"),t!("Check which account is signed in to Steam in your browser before making changes.")));
    if view.pane == Pane::DeckFeedback {
        rows.push(info(view.pane.title(), t!("On Steam’s Store Preferences page, find Feedback Preferences. Aurora does not read or save this setting.")));
    }
    let browser_available = crate::links::store_preferences_browser_available();
    if !browser_available {
        rows.push(info(t!("Open in browser"),t!("Not available in Aurora")));
    }
    if account_editor_available(view, browser_available) {
        rows.push(action_row(&child_key(serial,revision,"account-editor"),icons::CARET_RIGHT,t!("Open in browser"),
            act(move|bp,f,ctx| {
                let current_panel = panel_current(serial,bp,f,ctx);
                NAV.with(|slot| {
                    if let Some(active) = slot.borrow_mut().as_mut() {
                        account_editor_action(active, current_panel, revision, AccountEditorAction::Open,
                            crate::links::store_preferences_browser_available(), Instant::now(),
                            |lease| crate::links::open_store_preferences(ctx, lease));
                    }
                });
            })));
    }
    // Explicit, fixed public link only. Copy is never an automatic fallback
    // for a failed open, and is not a browser or preference-save receipt.
    rows.push(action_row(&child_key(serial,revision,"account-copy"),icons::COPY,t!("Copy link"),
        act(move|bp,f,ctx| {
            let current_panel = panel_current(serial,bp,f,ctx);
            NAV.with(|slot| {
                if let Some(active) = slot.borrow_mut().as_mut() {
                    account_editor_action(active, current_panel, revision, AccountEditorAction::Copy,
                        false, Instant::now(), |_| unreachable!("copy never queues a browser"));
                }
            });
        })));
    if view.pane.account_readback() {
        rows.push(info(t!("Steam account"),t!("Details reflect the last refresh. Refresh to check for changes.")));
    }
    rows
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshAnchor {
    QueueRetry,
    AccountRefresh,
    AccountEditor,
}

impl RefreshAnchor {
    fn key(self) -> &'static str {
        match self {
            Self::QueueRetry => "retry",
            Self::AccountRefresh => "account-refresh",
            Self::AccountEditor => "account-editor",
        }
    }
}

struct RefreshTarget {
    anchor: RefreshAnchor,
    previous: Id,
    successor: Option<Id>,
    checking: bool,
}

fn refresh_target(view: &Active, anchor: RefreshAnchor, checking: bool, available: bool) -> RefreshTarget {
    let row = |revision| row_id(&child_key(view.serial, revision, anchor.key()));
    RefreshTarget {
        anchor,
        previous: row(view.rendered_revision),
        successor: available.then(|| row(view.revision)),
        checking,
    }
}

#[derive(Default)]
struct RefreshFocus {
    // Back is borrowed from the current visit only. Remember the exact row
    // that disappeared, not just the fact that focus moved to Back.
    parked_at: Option<(u64, RefreshAnchor)>,
}

impl RefreshFocus {
    fn rebind(
        &mut self, frame: u64, current: Option<Id>, moved: bool, editor_input: bool, back: Id,
        targets: &[RefreshTarget], changed: bool,
    ) -> Option<Id> {
        if let Some((parked, anchor)) = self.parked_at {
            if current != Some(back) || (parked != frame && moved)
                || (anchor == RefreshAnchor::AccountEditor && editor_input)
            {
                self.parked_at = None;
            } else if changed {
                if let Some(target) = targets.iter().find(|target| target.anchor == anchor) {
                    if !target.checking {
                        // Also consume the handoff when the row is still absent.
                        self.parked_at = None;
                        return target.successor;
                    }
                } else {
                    self.parked_at = None;
                }
            }
        }
        if !changed { return None; }
        if let Some(target) = targets.iter().find(|target| {
            target.checking && target.successor.is_none() && current == Some(target.previous)
                && (target.anchor != RefreshAnchor::AccountEditor || !editor_input)
        }) {
            self.parked_at = Some((frame, target.anchor));
            return Some(back);
        }
        None
    }
}

fn parked_refresh_target(
    view: &mut Active, bp: &BigPicture, targets: &[RefreshTarget], editor_input: bool,
) -> Option<Id> {
    let back = row_id(&child_key(view.serial, 0, "back"));
    let focus_taken = bp.focus.moved || bp.focus.by_pointer
        || bp.focus.direction_source_id().is_some() || bp.focus.controller_press_on(back);
    view.refresh_focus.rebind(
        view.frame, bp.focus.current, focus_taken, editor_input, back, targets,
        view.rendered_revision != view.revision,
    )
}

fn account_revision_focus(
    serial:u64,from:u64,to:u64,current:Option<Id>,refresh:bool,editor:bool,copy:bool,
) -> Option<Id> {
    if from == to { return None; }
    for (control,enabled) in [("account-refresh",refresh),("account-editor",editor),("account-copy",copy)] {
        if current == Some(row_id(&child_key(serial,from,control))) {
            return Some(if enabled { row_id(&child_key(serial,to,control)) }
                else { row_id(&child_key(serial,0,"back")) });
        }
    }
    None
}

// Keep the revision-scoped action IDs (stale presses must not activate refreshed
// values), but rebind only the exact currently focused control to its successor.
// An unknown field or a temporarily removed refresh button returns to Back.
fn queue_revision_focus(
    serial:u64,from:u64,to:u64,current:Option<Id>,values:Option<Values>,retry_available:bool,
)->Option<Id>{
    if from==to{return None;}
    let back=row_id(&child_key(serial,0,"back"));
    for index in 0..6usize {
        let control=format!("flag-{index}");
        if current==Some(row_id(&child_key(serial,from,&control))){
            return Some(if values.and_then(|v|v[index]).is_some(){
                row_id(&child_key(serial,to,&control))
            }else{back});
        }
    }
    if current==Some(row_id(&child_key(serial,from,"retry"))){
        return Some(if retry_available{row_id(&child_key(serial,to,"retry"))}else{back});
    }
    None
}

fn rebind_queue_controls(active:&mut Active,bp:&mut BigPicture) {
    let serial=active.serial;
    let pending = active.pending.is_some();
    let refresh = !pending && active.scope.remote().is_some();
    // First observe real Back input: it cancels a parked refresh handoff.
    // Then retire previous-revision A/touch before registering new rows.
    let retry = refresh_target(active, RefreshAnchor::QueueRetry, pending, refresh);
    let target=parked_refresh_target(active, bp, &[retry], false)
        .or_else(|| queue_revision_focus(
            serial,active.rendered_revision,active.revision,bp.focus.current,active.snapshot.map(|r|r.values),refresh,
        ));
    if active.rendered_revision != active.revision {
        // Old controls are retired, even when the new value has the
        // same geometry. The stable Back row is not an old revision ID:
        // preserve its fresh A while retiring the previous pointer contact.
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    if let Some(target)=target {
        bp.focus.take_press();
        bp.focus.redirect_direction(target);
        bp.settings.last_focus=Some(target);
        bp.settings.last_row_index=None;
        bp.settings.pending_step=None;
    }
    active.rendered_revision=active.revision;
}

fn rebind_account_controls(active: &mut Active, bp: &mut BigPicture, editor_available: bool) {
    let pending = active.account_pending.is_some();
    let refresh_available = active.pane.account_readback() && !pending && active.scope.remote().is_some();
    let refresh = refresh_target(active, RefreshAnchor::AccountRefresh, pending, refresh_available);
    let park_editor = active.pane == Pane::Exclusions;
    let editor = refresh_target(
        active, RefreshAnchor::AccountEditor,
        pending || active.account_refresh.deadline().is_some(), editor_available,
    );
    let editor_input = park_editor && (bp.focus.direction_source_id().is_some()
        || bp.focus.controller_press_on(editor.previous)
        || active.ctx.input(|input| {
            input.pointer.any_down() || input.pointer.any_pressed() || input.pointer.any_released()
                || input.events.iter().any(|event| matches!(event, egui::Event::Touch { .. }))
                || [egui::Key::Enter, egui::Key::Space].into_iter()
                    .any(|key| input.key_down(key) || input.key_released(key))
        }));
    let targets = [refresh, editor];
    let target = parked_refresh_target(
        active, bp, &targets[..if park_editor { 2 } else { 1 }], editor_input,
    ).or_else(|| account_revision_focus(
        active.serial, active.rendered_revision, active.revision, bp.focus.current,
        refresh_available, editor_available, account_copy_available(active.scope, active.pane),
    ));
    if park_editor && active.rendered_revision != active.revision {
        // Do not let a contact from the previous row layout activate a
        // newly visible editor. The stable Back keeps its controller press.
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    if let Some(target) = target {
        bp.focus.take_press();
        bp.focus.redirect_direction(target);
        bp.settings.last_focus = Some(target);
        bp.settings.last_row_index = None;
        bp.settings.pending_step = None;
    }
    active.rendered_revision = active.revision;
}

pub(super) struct PanelRows {pub pane:Pane,pub serial:u64,pub authenticated:bool,pub rows:Vec<Row>}
fn parent_rail_return(current:Option<Id>,same_scope:bool)->bool {
    same_scope && current==Some(nav_id(STORE_SETTINGS))
}
fn take_retired_panel(state: &mut Option<Active>, current: Option<Scope>) -> Option<Active> {
    if state.as_ref().is_some_and(|view| current != Some(view.scope)) {
        state.take()
    } else {
        None
    }
}

pub(super) fn panel_rows(bp:&mut BigPicture,f:&Frame<'_>)->Option<PanelRows>{
    // The existing physical B/Left handler in Settings already redirects
    // body focus to the current rail. Observe that real transition here,
    // retire the child and restore its opener without intercepting raw input.
    // A deliberate rail exit behaves the same as Back for this disclosure.
    let current_scope = Scope::capture(bp, f);
    let same_scope=NAV.with(|slot|slot.borrow().as_ref()
        .is_some_and(|v|current_scope==Some(v.scope)));
    if parent_rail_return(bp.focus.current,same_scope) {
        consume_back(bp);
        return None;
    }
    NAV.with(|slot|{
        let mut state=slot.borrow_mut();
        if let Some(view) = take_retired_panel(&mut state, current_scope) {
            if let Some(scope) = current_scope.filter(|s| view.scope.transport_parent_return(*s))
                && view.viewport == view.ctx.viewport_id() {
                // Do not poll a reply from the old connection. Return to the
                // exact same parent category, keyed to the current scope.
                let opener = row_id(&scope.root_key(view.pane));
                restore_parent(view, scope, opener, bp);
            } else if current_scope.is_some() {
                // Do not restore a private child's anchor or row input into
                // a different login. The real Store rail is the safe target.
                let rail=nav_id(STORE_SETTINGS);
                let scroll=bp.scroller("rows");scroll.pos=0.0;scroll.target=0.0;
                bp.focus.take_press();bp.focus.retire_drawer_pointer_for_repaint();
                bp.focus.redirect_direction(rail);bp.preferred=Some(rail);
                bp.settings.last_focus=Some(rail);bp.settings.last_row_index=None;
                bp.settings.rows_paused=None;bp.settings.pending_step=None;
                bp.settings.root_row_ids.clear();
            }
            return None;
        }
        let active=state.as_mut()?;
        active.frame=active.ctx.cumulative_frame_nr();active.pass=active.ctx.cumulative_pass_nr();
        poll(active);
        if active.pane.official_editor() {
            let now = Instant::now();
            let has_readback = active.pane.account_readback();
            if has_readback {
                observe_account_preference_change(active, f.app.state.store_preferences_revision, now);
                poll_account(active,Instant::now);
            }
            let focused = crate::bigpicture::handoff::focused(&active.ctx);
            let editor_returned = account_editor_readback_due(active, focused, now);
            if has_readback {
                if editor_returned {
                    request_account(active,&f.app.client);
                } else if focused && active.account_editor == AccountEditor::Idle {
                    if let Some(due) = active.account_refresh.deadline() {
                        if now >= due { request_account(active,&f.app.client); }
                        else { active.ctx.request_repaint_after(due.saturating_duration_since(now)); }
                    }
                }
            }
        }
        let serial=active.serial;
        // Stable Back ID survives all async replies; control rows don't.
        let mut rows=vec![action_row(&child_key(serial,0,"back"),icons::CARET_LEFT,t!("Back"),
            act(move|bp,f,ctx|{if panel_current(serial,bp,f,ctx){consume_back(bp);}}))];
        if active.pane.queue().is_some(){
            rebind_queue_controls(active,bp);
            rows.extend(queue_rows(active));
        }
        else if active.pane.official_editor() {
            let editor_available = account_editor_available(active, crate::links::store_preferences_browser_available());
            rebind_account_controls(active, bp, editor_available);
            if active.pane.account_readback() { rows.extend(account_rows(active)); }
            rows.extend(account_editor_rows(active));
        } else if active.pane != Pane::Mature {
            rows.push(info(active.pane.title(),t!("This preference is unavailable.")));
        }
        Some(PanelRows{pane:active.pane,serial,authenticated:active.scope.authenticated(),rows})
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_account_scope_readback_is_not_queue_or_browser_success() {
        assert!(Pane::Platform.account_readback() && Pane::Broadcasts.account_readback() && Pane::Exclusions.account_readback());
        assert!(!Pane::Discovery.account_readback() && !Pane::NewOnSteam.account_readback() && !Pane::Mature.account_readback());
        assert_eq!(Pane::Platform.queue(),None);
        let old=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),generation:3,visit:4,since:0,online:true,demo:false};
        assert_eq!(old.remote(),Some(7));
        assert_eq!(Scope{online:false,..old}.remote(),None);
        assert_eq!(Scope{connection:None,..old}.remote(),None);
        assert_ne!(old.root_key(Pane::Platform),Scope{owner:Some(8),..old}.root_key(Pane::Platform));
        assert_ne!(old.root_key(Pane::Platform),Scope{connection:Some(3),..old}.root_key(Pane::Platform));
        let values=client::StoreAccountPreferences{platform_linux:Some(false),excluded_tag_count:Some(0),..Default::default()};
        assert!(account_known(Pane::Platform,Some(values)));
        assert!(account_known(Pane::Exclusions,Some(values)));
        assert!(!account_known(Pane::Broadcasts,Some(values)));
        assert_eq!(account_flag(None),t!("Unknown"));
        assert_eq!(account_flag(Some(false)),t!("Disabled"));
        let now = Instant::now();
        let mut state = AccountEditor::AwaitBlur { deadline: now + MAX_REQUEST };
        assert_eq!(account_editor_foreground(&mut state, true, now), EditorStep::Wait);
        assert_eq!(account_editor_foreground(&mut state, false, now), EditorStep::Wait);
        assert_eq!(account_editor_foreground(&mut state, true, now), EditorStep::Read);
        assert_eq!(account_editor_foreground(&mut state, true, now), EditorStep::Wait);
        let id=|rev,key|row_id(&child_key(7,rev,key));
        assert_eq!(account_revision_focus(7,4,5,Some(id(4,"account-editor")),false,false,true),Some(id(0,"back")));
        assert_eq!(account_revision_focus(7,4,5,Some(id(4,"account-copy")),true,false,true),Some(id(5,"account-copy")));
        assert_eq!(account_revision_focus(7,4,5,Some(id(4,"account-copy")),false,false,false),Some(id(0,"back")));
        assert_ne!(id(4,"account-editor"),id(5,"account-editor"));
    }

    #[test]
    fn w52_account_late_reply_and_browser_launch_do_not_confirm() {
        let now=Instant::now();
        let ctx=egui::Context::default();
        let scope=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),generation:3,visit:4,since:0,online:true,demo:false};
        for (late,cross_deadline,blur) in [(false,false,false),(true,false,false),(false,true,false),(false,false,true)] {
            let (tx,rx)=oneshot::channel();
            let lease=Arc::new(());
            let weak=Arc::downgrade(&lease);
            let value=client::StoreAccountPreferences{platform_linux:Some(true),..Default::default()};
            let mut v=Active{scope,pane:Pane::Platform,serial:7,revision:4,rendered_revision:4,viewport:ctx.viewport_id(),ctx:ctx.clone(),
                frame:0,pass:0,opener:row_id(&scope.root_key(Pane::Platform)),old_scroll:(0.0,0.0),
                snapshot:None,pending:None,notice:Notice::Checking,account_values:None,
                account_pending:Some(AccountPending{_lease:lease,reply:rx,deadline:now+MAX_REQUEST}),
                account_editor:AccountEditor::Idle,editor_lease:Arc::new(()),account_refresh: Default::default(), refresh_focus:RefreshFocus::default()};
            assert!(tx.send(Ok(value)).is_ok());
            if cross_deadline {
                let mut times=[now,now+MAX_REQUEST].into_iter();
                poll_account(&mut v,||times.next().unwrap());
            } else {
                poll_account(&mut v,|| if late {now+MAX_REQUEST}else{now});
            }
            assert!(v.account_pending.is_none() && weak.upgrade().is_none());
            assert_eq!(v.account_values.map(|r|r.platform_linux),(!late && !cross_deadline).then_some(Some(true)));
            assert_eq!(v.revision,5);
            if blur {
                account_editor_clicked(&mut v,true,now);
                assert!(v.account_values.is_none());
                assert_eq!(v.notice,Notice::Idle);
                assert_eq!(v.account_editor, AccountEditor::AwaitBlur { deadline: now + MAX_REQUEST });
                assert_eq!(v.revision,6);
            }
        }
        let mut state = AccountEditor::AwaitBlur { deadline: now + MAX_REQUEST };
        assert_eq!(account_editor_foreground(&mut state, false, now), EditorStep::Wait);
        assert_eq!(account_editor_foreground(&mut state, true, now), EditorStep::Read);
        assert_eq!(account_editor_foreground(&mut state, true, now), EditorStep::Wait);
    }

    #[test]
    fn w52_store_portal_copy_offline_and_stale_read_retirement() {
        let offline=Scope{owner:Some(7),epoch:1,login:9,connection:None,generation:3,visit:4,since:0,online:false,demo:false};
        assert!(account_copy_available(offline,Pane::Platform));
        assert!(account_copy_available(offline,Pane::Mature));
        assert!(!account_copy_available(offline,Pane::Discovery));
        assert!(!account_copy_available(Scope{owner:None,..offline},Pane::Platform));
        assert!(!account_copy_available(Scope{demo:true,..offline},Pane::Platform));
        assert!(!account_copy_available(Scope{epoch:0,..offline},Pane::Platform));
        assert_eq!(offline.remote(),None);
        let live=Scope{online:true,connection:Some(2),..offline};
        let ctx=egui::Context::default();
        let (tx,reply)=oneshot::channel();
        let lease=Arc::new(());
        let weak=Arc::downgrade(&lease);
        let now = Instant::now();
        let mut view=Active{scope:live,pane:Pane::Platform,serial:7,revision:4,rendered_revision:4,
            viewport:ctx.viewport_id(),ctx:ctx.clone(),frame:0,pass:0,
            opener:row_id(&live.root_key(Pane::Platform)),old_scroll:(0.0,0.0),
            snapshot:None,pending:None,notice:Notice::Checking,
            account_values:Some(client::StoreAccountPreferences{platform_linux:Some(true),..Default::default()}),
            account_pending:Some(AccountPending{_lease:lease,reply,deadline:now+MAX_REQUEST}),
            account_editor:AccountEditor::AwaitBlur { deadline: now + MAX_REQUEST },editor_lease:Arc::new(()),account_refresh: Default::default(), refresh_focus:RefreshFocus::default()};
        // Model the explicit copy action only; no actual clipboard or browser.
        let previous_editor=Arc::downgrade(&view.editor_lease);
        account_editor_clicked(&mut view,false,now);
        assert!(weak.upgrade().is_none() && tx.is_closed());
        assert!(previous_editor.upgrade().is_none());
        assert!(view.account_pending.is_none() && view.account_values.is_none());
        assert_eq!(view.notice,Notice::Idle);
        assert!(view.account_editor==AccountEditor::Idle);
        assert_eq!(view.revision,5);
        assert_eq!(account_editor_foreground(&mut view.account_editor, false, now), EditorStep::Wait);
        assert_eq!(account_editor_foreground(&mut view.account_editor, true, now), EditorStep::Wait);
        assert_ne!(live.root_key(Pane::Platform),Scope{owner:Some(8),..live}.root_key(Pane::Platform));
    }

    #[test]
    fn w50_store_physical_back_restores_once_and_retires_request() {
        retire();
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.active=true;
        bp.open_settings_at(STORE_SETTINGS,1.0);
        apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
        bp.sync_skin_with_ctx(&ctx);
        let owner=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),
            generation:super::super::security::personal_action_generation(),
            visit:bp.page_focus_epoch,since:bp.page_since.to_bits(),online:true,demo:false};
        let opener=row_id(&owner.root_key(Pane::Discovery));
        let child=row_id(&child_key(7,0,"back"));
        let (reply,rx)=oneshot::channel();
        let lease=Arc::new(());
        let weak=Arc::downgrade(&lease);
        let mut pending=Some(Pending{_lease:lease,reply:rx,scope:owner,pane:Pane::Discovery,serial:7,change:None,
            deadline:Instant::now()+MAX_REQUEST});
        let mut result=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui|{
            if pending.is_none(){return;}
            let c=ui.ctx();
            NAV.with(|slot|*slot.borrow_mut()=Some(Active{
                scope:owner,pane:Pane::Discovery,serial:7,revision:0,rendered_revision:0,viewport:c.viewport_id(),ctx:c.clone(),
                frame:c.cumulative_frame_nr(),pass:c.cumulative_pass_nr(),opener,
                old_scroll:(32.0,49.0),snapshot:None,pending:pending.take(),notice:Notice::Checking,
                account_values:None,account_pending:None,account_editor:AccountEditor::Idle,editor_lease:Arc::new(()),account_refresh: Default::default(), refresh_focus:RefreshFocus::default(),
            }));
            let scroll=bp.scroller("rows");scroll.pos=0.0;scroll.target=0.0;
            bp.focus.current=Some(child);
            assert!(consume_active_settings_back(&mut bp));
            assert_eq!(bp.focus.current,Some(opener));
            assert_eq!(bp.settings.last_focus,Some(opener));
            let scroll=bp.scroller("rows");assert_eq!((scroll.pos,scroll.target),(32.0,49.0));
            assert!(weak.upgrade().is_none());
            assert!(reply.is_closed());
            assert!(consume_active_settings_back(&mut bp),"same-frame physical/explicit duplicate cannot close root");
            assert_eq!(bp.focus.current,Some(opener));
            assert!(NAV.with(|slot|slot.borrow().is_none()));
        });
        textures.finish(&mut result);
        let mut result=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|_| {
            assert!(!consume_back(&mut bp),"a later fresh B is no longer owned by the closed child");
        });
        textures.finish(&mut result);
        retire();
    }

    #[test]
    fn w51_expired_queue_reply_cannot_become_a_confirmed_preference() {
        let ctx=egui::Context::default();
        let now=Instant::now();
        let scope=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),generation:3,
            visit:4,since:0,online:true,demo:false};
        for (read_at,send_reply,cross_deadline,want) in [
            (now,true,false,Notice::Saved),
            (now+MAX_REQUEST,true,false,Notice::Failed),
            (now+MAX_REQUEST,false,false,Notice::Failed),
            (now,true,true,Notice::Failed),
        ] {
            let (reply,receiver)=oneshot::channel();
            let lease=Arc::new(());
            let weak=Arc::downgrade(&lease);
            let mut values=[None;6];values[4]=Some(true);
            let mut view=Active{scope,pane:Pane::Discovery,serial:7,revision:4,rendered_revision:4,
                viewport:ctx.viewport_id(),ctx:ctx.clone(),frame:0,pass:0,
                opener:row_id(&scope.root_key(Pane::Discovery)),old_scroll:(0.0,0.0),
                snapshot:Some(passive_snapshot(0,client::DiscoveryQueueRegion::LEGACY_DEFAULT,[Some(false);6])),notice:Notice::Checking,
                pending:Some(Pending{_lease:lease,reply:receiver,scope,pane:Pane::Discovery,serial:7,
                    change:Some((4,true)),deadline:now+MAX_REQUEST}),
                account_values:None,account_pending:None,account_editor:AccountEditor::Idle,editor_lease:Arc::new(()),account_refresh: Default::default(), refresh_focus:RefreshFocus::default()};
            if send_reply { assert!(reply.send(Ok(client::DiscoveryPreferencesReadback {
                kind:0,region:client::DiscoveryQueueRegion::LEGACY_DEFAULT,change:Some((4,true)),values,
                verification:client::DiscoveryPreferencesVerification::Matched,
            })).is_ok()); }
            else {
                // The receiver and weak lease stay alive while still in time.
                poll_at(&mut view,now);
                assert!(view.pending.is_some() && weak.upgrade().is_some());
            }
            if cross_deadline {
                let mut times=[now,now+MAX_REQUEST].into_iter();
                poll_with_clock(&mut view,||times.next().unwrap());
            }else{poll_at(&mut view,read_at);}
            assert_eq!(view.notice,want);
            assert_eq!(view.snapshot.map(|r|r.values),(want==Notice::Saved).then_some(values));
            assert!(view.pending.is_none() && weak.upgrade().is_none());
            assert_eq!(view.revision,5);
            poll_at(&mut view,now+MAX_REQUEST+MAX_REQUEST);
            assert_eq!(view.revision,5,"retired reply is terminal");
        }
    }

    #[test]
    fn w51_store_queue_revision_rebinds_only_the_current_focus_and_known_field() {
        let id=|rev,control|row_id(&child_key(7,rev,control));
        let mut values=[None;6];
        values[3]=Some(false);
        assert_eq!(queue_revision_focus(7,8,9,Some(id(8,"flag-3")),Some(values),false),Some(id(9,"flag-3")));
        assert_ne!(id(8,"flag-3"),id(9,"flag-3"),"retired action identity stays retired");
        assert_eq!(queue_revision_focus(7,8,9,Some(id(8,"flag-2")),Some(values),true),Some(id(0,"back")));
        assert_eq!(queue_revision_focus(7,8,9,Some(id(8,"retry")),Some(values),false),Some(id(0,"back")));
        assert_eq!(queue_revision_focus(7,8,9,Some(id(8,"retry")),Some(values),true),Some(id(9,"retry")));
        assert_eq!(queue_revision_focus(7,8,9,Some(id(0,"back")),Some(values),true),None);
        assert_eq!(queue_revision_focus(7,8,9,Some(row_id(&child_key(6,8,"flag-3"))),Some(values),true),None);
        assert_eq!(queue_revision_focus(7,8,8,Some(id(8,"flag-3")),Some(values),true),None);
    }

    #[test]
    fn w52_store_refresh_recovers_focus_only_after_untouched_back_handoff() {
        let id = |rev, key| row_id(&child_key(7, rev, key));
        let back = id(0, "back");
        for anchor in [RefreshAnchor::QueueRetry, RefreshAnchor::AccountRefresh] {
            let before = id(4, anchor.key());
            let after = id(6, anchor.key());
            let waiting = [RefreshTarget { anchor, previous: before, successor: None, checking: true }];
            let ready = [RefreshTarget {
                anchor, previous: id(5, anchor.key()), successor: Some(after), checking: false,
            }];
            for (focused, moved, expected) in [
                (Some(back), false, Some(after)),
                (Some(back), true, None),
                (Some(id(5, "account-copy")), false, None),
            ] {
                let mut focus = RefreshFocus::default();
                assert_eq!(focus.rebind(10, Some(before), false, false, back, &waiting, true), Some(back));
                assert_eq!(focus.rebind(10, Some(back), true, false, back, &waiting, false), None);
                assert_eq!(focus.rebind(11, focused, moved, false, back, &ready, true), expected);
                assert_eq!(focus.rebind(12, Some(back), false, false, back, &ready, true), None);
            }
            let mut focus = RefreshFocus::default();
            assert_eq!(focus.rebind(10, Some(back), false, false, back, &waiting, true), None);
            assert_eq!(focus.rebind(11, Some(back), false, false, back, &ready, true), None);
        }
    }

    #[test]
    fn w52_store_connection_replacement_recovers_only_same_owner_visit() {
        let scope=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),generation:3,
            visit:4,since:0,online:true,demo:false};
        let offline=Scope{connection:None,online:false,..scope};
        assert!(scope.same_owner_visit(offline));
        assert!(offline.same_owner_visit(Scope{connection:Some(3),..scope}));
        assert_ne!(scope.root_key(Pane::Discovery),offline.root_key(Pane::Discovery));
        for stale in [
            Scope{owner:None,..offline}, Scope{owner:Some(8),..offline},
            Scope{epoch:2,..offline}, Scope{generation:4,..offline},
            Scope{visit:5,..offline}, Scope{since:1,..offline}, Scope{demo:true,..offline},
        ] {
            assert!(!scope.same_owner_visit(stale));
        }
    }

    #[test]
    fn w52_store_typed_transport_anchor_uses_independent_login_and_no_old_authority() {
        let live=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),generation:3,
            visit:4,since:0,online:true,demo:false};
        let disconnected=Scope{connection:None,online:false,generation:4,..live};
        let reconnected=Scope{connection:Some(5),online:true,generation:5,..live};
        assert!(live.transport_parent_return(disconnected));
        assert!(disconnected.transport_parent_return(reconnected));
        assert_ne!(live,disconnected);
        assert_eq!(disconnected.remote(),None);
        assert!(account_copy_available(disconnected,Pane::Mature));
        for stale in [
            Scope{login:10,..disconnected}, Scope{owner:Some(8),..disconnected},
            Scope{owner:None,..disconnected}, Scope{owner:Some(0),..disconnected},
            Scope{epoch:2,..disconnected}, Scope{visit:5,..disconnected},
            Scope{generation:u64::MAX,..disconnected}, Scope{demo:true,..disconnected},
            Scope{generation:4,..live},
        ] {
            assert!(!live.transport_parent_return(stale));
        }
        assert!(!account_copy_available(Scope{login:0,..live},Pane::Platform));
        assert!(!account_copy_available(Scope{owner:Some(0),..live},Pane::Platform));
    }

    #[test]
    fn w52_store_typed_back_before_link_repaint_retires_without_old_focus_or_second_back() {
        retire();
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.active=true;
        bp.open_settings_at(STORE_SETTINGS,1.0);
        apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
        bp.sync_skin_with_ctx(&ctx);
        let scope=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),
            generation:super::super::security::personal_action_generation().wrapping_add(1),
            visit:bp.page_focus_epoch,since:bp.page_since.to_bits(),online:true,demo:false};
        let opener=row_id(&scope.root_key(Pane::Platform));
        let child=row_id(&child_key(24,0,"back"));
        let (tx,rx)=oneshot::channel();
        let lease=Arc::new(());let weak=Arc::downgrade(&lease);
        let mut pending=Some(AccountPending{_lease:lease,reply:rx,deadline:Instant::now()+MAX_REQUEST});
        let mut out = ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui| {
            if pending.is_none(){return;}
            let c=ui.ctx();
            NAV.with(|slot|*slot.borrow_mut()=Some(Active{
                scope,pane:Pane::Platform,serial:24,revision:0,rendered_revision:0,
                viewport:c.viewport_id(),ctx:c.clone(),frame:c.cumulative_frame_nr(),pass:c.cumulative_pass_nr(),
                opener,old_scroll:(42.0,47.0),snapshot:None,pending:None,notice:Notice::Checking,
                account_values:Some(client::StoreAccountPreferences{platform_linux:Some(true),..Default::default()}),
                account_pending:pending.take(),account_editor:AccountEditor::Idle,
                editor_lease:Arc::new(()),account_refresh: Default::default(), refresh_focus:RefreshFocus::default(),
            }));
            bp.focus.current=Some(child);
            assert!(consume_back(&mut bp));
            assert!(consume_back(&mut bp),"duplicate B stays on the retired child until real scope paint");
            assert_eq!(bp.focus.current,Some(child));
            assert!(tx.is_closed() && weak.upgrade().is_none());
            NAV.with(|slot| {
                let state=slot.borrow();let view=state.as_ref().unwrap();
                assert!(view.account_pending.is_none() && view.account_values.is_none());
                assert_eq!(view.old_scroll,(42.0,47.0));
            });
        });
        textures.finish(&mut out);
        retire();
    }

    #[test]
    fn w52_store_typed_offline_read_never_projects_queued_old_values() {
        let ctx=egui::Context::default();
        let scope=Scope{owner:Some(7),epoch:1,login:9,connection:None,generation:4,
            visit:4,since:0,online:false,demo:false};
        let now=Instant::now();
        let (tx,reply)=oneshot::channel();
        let lease=Arc::new(());
        let weak=Arc::downgrade(&lease);
        let known=client::StoreAccountPreferences{platform_windows:Some(true),platform_linux:Some(false),..Default::default()};
        let mut view=Active{scope,pane:Pane::Platform,serial:12,revision:3,rendered_revision:3,
            viewport:ctx.viewport_id(),ctx:ctx.clone(),frame:0,pass:0,
            opener:row_id(&scope.root_key(Pane::Platform)),old_scroll:(32.0,49.0),snapshot:None,
            pending:None,notice:Notice::Checking,account_values:Some(known),
            account_pending:Some(AccountPending{_lease:lease,reply,deadline:now+MAX_REQUEST}),
            account_editor:AccountEditor::Idle,editor_lease:Arc::new(()),account_refresh: Default::default(), refresh_focus:RefreshFocus::default()};
        assert!(tx.send(Ok(known)).is_ok());
        let rows=account_rows(&view);
        assert!(rows.iter().any(|r|matches!(r,Row::Info{label,value}
            if label=="Windows" && value==t!("Unknown"))));
        poll_account(&mut view,||now);
        assert!(view.account_pending.is_none() && view.account_values.is_none() && weak.upgrade().is_none());
        assert_eq!(view.revision,4);
        assert_eq!(view.old_scroll,(32.0,49.0));
        assert!(account_copy_available(view.scope,view.pane));
    }


    fn exclusion_fixture(scope: Scope, serial: u64) -> Active {
        let ctx = egui::Context::default();
        Active {
            scope, pane: Pane::Exclusions, serial, revision: 0, rendered_revision: 0,
            viewport: ctx.viewport_id(), ctx, frame: 0, pass: 0,
            opener: row_id(&scope.root_key(Pane::Exclusions)), old_scroll: (0.0, 0.0),
            snapshot:None, pending: None, notice: Notice::Idle, account_values: None,
            account_pending: None, account_editor: AccountEditor::Idle,
            editor_lease: Arc::new(()), account_refresh: Default::default(), refresh_focus: RefreshFocus::default(),
        }
    }

    #[test]
    fn m24_open_store_account_panel_invalidates_before_consuming_old_reply() {
        let now = Instant::now();
        let mut view = exclusion_fixture(exclusion_scope(), 7);
        view.account_values = Some(client::StoreAccountPreferences {
            excluded_tag_count: Some(2), ..Default::default()
        });
        let lease = Arc::new(());
        let old = Arc::downgrade(&lease);
        let (tx, reply) = oneshot::channel();
        view.account_pending = Some(AccountPending {
            _lease: lease, reply, deadline: now + MAX_REQUEST,
        });
        assert!(tx.send(Ok(client::StoreAccountPreferences {
            excluded_tag_count: Some(3), ..Default::default()
        })).is_ok()); // stale response was already waiting
        assert!(observe_account_preference_change(&mut view, 1, now));
        poll_account(&mut view, || now);
        assert!(old.upgrade().is_none());
        assert!(view.account_values.is_none() && view.account_pending.is_none());
        let due = view.account_refresh.deadline().unwrap();
        assert!(observe_account_preference_change(&mut view, 2, now + Duration::from_millis(1)));
        assert_eq!(view.account_refresh.deadline(), Some(due));
        assert!(!observe_account_preference_change(&mut view, 2, now));
        let mut offline = exclusion_fixture(Scope { online:false, connection:None, ..exclusion_scope() }, 8);
        assert!(!observe_account_preference_change(&mut offline, 3, now));
    }

    fn exclusion_scope() -> Scope {
        Scope { owner: Some(7), epoch: 1, login: 9, connection: Some(2), generation: 3,
            visit: 4, since: 0, online: true, demo: false }
    }

    fn exclusion_probe(
        view: &mut Active, now: Instant,
    ) -> (oneshot::Sender<Result<client::StoreAccountPreferences, String>>, std::sync::Weak<()>) {
        let (tx, reply) = oneshot::channel();
        let lease = Arc::new(());
        let weak = Arc::downgrade(&lease);
        view.account_pending = Some(AccountPending { _lease: lease, reply, deadline: now + MAX_REQUEST });
        view.account_values = None;
        view.notice = Notice::Checking;
        (tx, weak)
    }

    struct ExclusionFocusFixture {
        view: Active,
        bp: BigPicture,
        textures: crate::test_textures::FrameTextures,
        time: f64,
    }

    impl ExclusionFocusFixture {
        fn new() -> Self {
            retire();
            let mut view = exclusion_fixture(exclusion_scope(), 7);
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open_settings_at(STORE_SETTINGS, 1.0);
            apply_live_skin_with_path(&view.ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&view.ctx);
            view.scope.generation = super::super::security::personal_action_generation();
            view.scope.visit = bp.page_focus_epoch;
            view.scope.since = bp.page_since.to_bits();
            view.opener = row_id(&view.scope.root_key(Pane::Exclusions));
            bp.focus.current = Some(row_id(&child_key(view.serial, 0, "account-editor")));
            Self { view, bp, textures: Default::default(), time: 1.0 }
        }

        fn id(&self, revision: u64, key: &str) -> Id {
            row_id(&child_key(self.view.serial, revision, key))
        }

        fn frame(
            &mut self, dir: Option<crate::bigpicture::focus::Dir>, confirm: bool,
            editor_permitted: bool, events: Vec<egui::Event>,
        ) -> (Option<Id>, bool, bool) {
            use crate::bigpicture::focus::Place;
            let screen = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
            let rect = |y| egui::Rect::from_min_size(egui::pos2(20.0, y), egui::vec2(220.0, 30.0));
            let ctx = self.view.ctx.clone();
            self.time += 0.05;
            let mut observed = (None, false, false);
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, time: Some(self.time), screen_rect: Some(screen), events,
                ..Default::default()
            }, |ui| {
                self.view.frame = ui.ctx().cumulative_frame_nr();
                self.bp.focus.begin(ui, dir, confirm);
                let editor_available = editor_permitted && self.view.account_pending.is_none();
                rebind_account_controls(&mut self.view, &mut self.bp, editor_available);
                let back = self.id(0, "back");
                let back_hit = self.bp.focus.item(ui, back, rect(20.0), screen, Place::Page);
                let editor_activated = if editor_available {
                    let editor = self.id(self.view.revision, "account-editor");
                    self.bp.focus.item(ui, editor, rect(70.0), screen, Place::Page).activated
                } else {
                    false
                };
                self.bp.focus.end(&[back], back);
                observed = (self.bp.focus.current, back_hit.activated, editor_activated);
            });
            self.textures.finish(&mut out);
            observed
        }

        fn request(
            &mut self, now: Instant,
        ) -> oneshot::Sender<Result<client::StoreAccountPreferences, String>> {
            let (tx, rx) = oneshot::channel();
            begin_account_readback(&mut self.view, Arc::new(()), rx, now);
            tx
        }

        fn finish_read(&mut self, tx: oneshot::Sender<Result<client::StoreAccountPreferences, String>>, now: Instant) {
            assert!(tx.send(Ok(client::StoreAccountPreferences {
                excluded_tag_count: Some(0), ..Default::default()
            })).is_ok());
            poll_account(&mut self.view, || now);
            assert_eq!(self.view.account_values.and_then(|value| value.excluded_tag_count), Some(0));
            assert_eq!(self.view.notice, Notice::Idle);
        }
    }

    #[test]
    fn m34e_exclusions_delayed_version_and_browser_return_restore_exact_editor() {
        for from_blur in [false, true] {
            let mut fixture = ExclusionFocusFixture::new();
            let now = Instant::now();
            let before = fixture.id(0, "account-editor");
            let back = fixture.id(0, "back");
            assert_eq!(fixture.frame(None, false, true, vec![]), (Some(before), false, false));
            let sent_at = if from_blur {
                // Existing pointer modality alone is not a new gesture.
                fixture.bp.focus.by_pointer = true;
                account_editor_clicked(&mut fixture.view, true, now);
                assert!(!account_editor_readback_due(&mut fixture.view, true, now));
                assert!(!account_editor_readback_due(&mut fixture.view, false, now));
                assert!(account_editor_readback_due(&mut fixture.view, true, now));
                now
            } else {
                assert!(observe_account_preference_change(&mut fixture.view, 1, now));
                let due = fixture.view.account_refresh.deadline().unwrap();
                let current = fixture.id(fixture.view.revision, "account-editor");
                assert_eq!(fixture.frame(None, false, true, vec![]), (Some(current), false, false));
                due
            };
            let tx = fixture.request(sent_at);
            poll_account(&mut fixture.view, || sent_at);
            assert!(fixture.view.account_pending.is_some());
            assert_eq!(fixture.frame(None, false, true, vec![]), (Some(back), false, false));
            assert_eq!(fixture.frame(None, false, true, vec![]), (Some(back), false, false));
            fixture.finish_read(tx, sent_at + Duration::from_millis(1));
            let editor = fixture.id(fixture.view.revision, "account-editor");
            assert_ne!(before, editor);
            assert_eq!(fixture.frame(None, false, true, vec![]), (Some(editor), false, false));
            assert_eq!(fixture.bp.settings.last_focus, Some(editor));
            // Only a fresh explicit confirm on the restored ID has a hit.
            assert_eq!(fixture.frame(None, true, true, vec![]), (Some(editor), false, true));
        }
    }

    #[test]
    fn m34e_exclusions_back_navigation_unavailable_and_stale_contacts_do_not_reopen() {
        use crate::bigpicture::focus::Dir;
        for interruption in 0..6 {
            let mut fixture = ExclusionFocusFixture::new();
            let now = Instant::now();
            let back = fixture.id(0, "back");
            let _ = fixture.frame(None, false, true, vec![]);
            let down = |pressed| egui::Event::PointerButton {
                pos: egui::pos2(80.0, 80.0), button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE,
            };
            if interruption == 3 {
                // Hold a contact from the old editor across both readbacks.
                assert!(!fixture.frame(None, false, true, vec![down(true)]).2);
            }
            let tx = fixture.request(now);
            let stale_confirm = interruption == 4;
            assert_eq!(fixture.frame(None, stale_confirm, true, vec![]), (Some(back), false, false));
            if interruption == 0 {
                // Exercise an actual direction from the stable Back, even if
                // no other registered control is available in this fixture.
                assert_eq!(fixture.frame(Some(Dir::Down), false, true, vec![]), (Some(back), false, false));
            }
            fixture.finish_read(tx, now);
            let completion_events = match interruption {
                3 => vec![down(false)],
                5 => vec![egui::Event::Key {
                    key: egui::Key::Enter, physical_key: None, pressed: true, repeat: true,
                    modifiers: egui::Modifiers::NONE,
                }],
                _ => vec![],
            };
            // The release/confirm is not allowed to become an editor action.
            // A fresh Back confirm still works on the completion frame.
            assert_eq!(
                fixture.frame(None, interruption == 1, interruption != 2, completion_events),
                (Some(back), interruption == 1, false),
            );
            assert_eq!(fixture.frame(None, false, true, vec![]), (Some(back), false, false));
        }
    }

    #[test]
    fn m34e_exclusions_parked_editor_is_retired_on_b_and_scope_change() {
        for replacement in [None, Some(8), Some(7)] {
            let mut fixture = ExclusionFocusFixture::new();
            let _ = fixture.frame(None, false, true, vec![]);
            let tx = fixture.request(Instant::now());
            assert_eq!(fixture.frame(None, false, true, vec![]).0, Some(fixture.id(0, "back")));
            let original = fixture.view.scope;
            let opener = fixture.view.opener;
            if let Some(owner) = replacement {
                let mut active = Some(fixture.view);
                let replacement = if Some(owner) == original.owner {
                    Scope { visit: original.visit + 1, ..original }
                } else {
                    Scope { owner: Some(owner), ..original }
                };
                drop(take_retired_panel(&mut active, Some(replacement)));
                assert!(active.is_none());
            } else {
                NAV.with(|slot| *slot.borrow_mut() = Some(fixture.view));
                assert!(consume_active_settings_back(&mut fixture.bp));
                assert_eq!(fixture.bp.focus.current, Some(opener));
                assert!(NAV.with(|slot| slot.borrow().is_none()));
            }
            assert!(tx.is_closed());
            retire();
        }
    }

    #[test]
    fn w52_exclusion_readback_requires_current_evidence_and_retries() {
        let mut view = exclusion_fixture(exclusion_scope(), 7);
        let now = Instant::now();
        type Preferences = client::StoreAccountPreferences;
        for (reply, notice, count, action) in [
            (Ok(Preferences { excluded_tag_count: Some(2), ..Default::default() }),
                Notice::Idle, "2", t!("Refresh")),
            (Ok(Preferences { platform_linux: Some(true), ..Default::default() }),
                Notice::Unverified, t!("Unknown"), t!("Retry")),
            (Err("synthetic read failure".into()), Notice::Failed, t!("Unknown"), t!("Retry")),
            (Ok(Preferences { excluded_tag_count: Some(0), ..Default::default() }),
                Notice::Idle, "0", t!("Refresh")),
        ] {
            let (tx, weak) = exclusion_probe(&mut view, now);
            assert!(account_rows(&view).iter().all(|r| !matches!(r, Row::Button{..})));
            assert!(tx.send(reply).is_ok());
            poll_account(&mut view, || now);
            assert!(weak.upgrade().is_none());
            assert_eq!(view.notice, notice);
            let rows = account_rows(&view);
            assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value }
                if label == t!("Tags") && value == count)));
            assert!(rows.iter().any(|r| matches!(r, Row::Button { key, label, .. }
                if key.ends_with("account-refresh") && label == action)));
            assert!(rows.iter().all(|r| !matches!(r, Row::Toggle{..})));
        }
    }

    #[test]
    fn w53_deck_feedback_manage_reuses_official_handoff_without_write() {
        const OFFICIAL: &str = "https://store.steampowered.com/account/preferences/";
        let scope = exclusion_scope();
        let pane = management_pane(&scope.root_key(Pane::DeckFeedback)).unwrap();
        assert_eq!(pane, Pane::DeckFeedback);
        assert!(pane.official_editor());
        assert!(pane.queue().is_none() && !pane.account_readback());
        let now = Instant::now();
        let mut view = queue_fixture(scope, pane, 42);
        let mut queued = None;
        let mut count = 0;
        let mut fake_open = |lease: &std::sync::Weak<()>| {
            count += 1;
            // Observe the same fixed target and lease used by the real bridge;
            // this fixture never calls a system opener or Steam.
            queued = Some((crate::links::store_preferences_url(), lease.clone()));
            true
        };

        assert!(account_editor_action(&mut view, true, 0, AccountEditorAction::Open,
            true, now, &mut fake_open));
        assert!(!account_editor_action(&mut view, true, 0, AccountEditorAction::Open,
            true, now, &mut fake_open), "the same rendered action cannot queue twice");
        assert_eq!(count, 1);
        let (url, lease) = queued.unwrap();
        assert_eq!(url, OFFICIAL);
        assert!(lease.upgrade().is_some());
        assert_eq!(view.account_editor, AccountEditor::OpenOnly { deadline: now + MAX_REQUEST });
        assert!(!account_editor_readback_due(&mut view, false, now));
        assert!(!account_editor_readback_due(&mut view, true, now));
        assert_eq!(view.notice, Notice::Idle);
        assert!(view.pending.is_none() && view.snapshot.is_none()
            && view.account_pending.is_none() && view.account_values.is_none()
            && view.account_refresh.deadline().is_none());
        assert!(!account_editor_readback_due(&mut view, true, now + MAX_REQUEST));
        assert!(lease.upgrade().is_none());
        assert_eq!(view.account_editor, AccountEditor::Idle);

        let offline = Scope { online: false, connection: None, ..scope };
        let signed_out = Scope { owner: None, ..scope };
        let demo = Scope { demo: true, ..scope };
        // The current-panel check receives false when the Settings/Store PIN
        // guard denies capture or when an input belongs to a previous visit.
        for (scope, current, revision, browser, copy) in [
            (scope, true, 0, false, true),  // standalone ARM / blocked browser
            (offline, true, 0, true, true),
            (signed_out, true, 0, true, false),
            (demo, true, 0, true, false),
            (scope, false, 0, true, false), // PIN guard/no current scope
            (scope, true, 1, true, false),  // stale rendered action revision
        ] {
            let mut view = queue_fixture(scope, pane, 43);
            let ctx = view.ctx.clone();
            let mut exercised = false;
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |_| {
                if std::mem::replace(&mut exercised, true) { return; }
                assert!(!account_editor_action(&mut view, current, revision, AccountEditorAction::Open,
                    browser, now, |_| panic!("forbidden opener")));
                assert_eq!(account_editor_action(&mut view, current, revision, AccountEditorAction::Copy,
                    browser, now, |_| panic!("copy attempted opener")), copy);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let copied: Vec<_> = out.platform_output.commands.iter().filter_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                egui::OutputCommand::OpenUrl(_) => panic!("fixture attempted to open a URL"),
                _ => None,
            }).collect();
            assert_eq!(copied, if copy { vec![OFFICIAL] } else { vec![] });
            assert_eq!(view.notice, Notice::Idle);
            assert_eq!(view.account_editor, AccountEditor::Idle);
            assert!(view.pending.is_none() && view.account_pending.is_none());
        }

        let mut panel = Some(queue_fixture(scope, pane, 44));
        let mut back_lease = std::sync::Weak::new();
        assert!(account_editor_action(panel.as_mut().unwrap(), true, 0, AccountEditorAction::Open,
            true, now, |lease| { back_lease = lease.clone(); true }));
        // Retiring a replaced visit (or losing the PIN-protected surface)
        // drops the same unsent opener lease, never yielding a save receipt.
        let retired = take_retired_panel(&mut panel, Some(Scope { visit: scope.visit + 1, ..scope })).unwrap();
        assert_eq!(retired.notice, Notice::Idle);
        assert!(panel.is_none());
        drop(retired);
        assert!(back_lease.upgrade().is_none());

        // Drive the same Back handler the feedback panel and controller use.
        retire();
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.open_settings_at(STORE_SETTINGS, 1.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let scope = Scope {
            visit: bp.page_focus_epoch, since: bp.page_since.to_bits(),
            generation: super::super::security::personal_action_generation(), ..scope
        };
        let mut exercised = false;
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            if std::mem::replace(&mut exercised, true) { return; }
            let mut view = queue_fixture(scope, pane, 45);
            view.ctx = ui.ctx().clone();
            view.viewport = ui.ctx().viewport_id();
            let opener = view.opener;
            let mut lease = std::sync::Weak::new();
            assert!(account_editor_action(&mut view, true, 0, AccountEditorAction::Open,
                true, now, |ticket| { lease = ticket.clone(); true }));
            bp.focus.current = Some(row_id(&child_key(45, 0, "back")));
            NAV.with(|slot| *slot.borrow_mut() = Some(view));
            assert!(consume_back(&mut bp));
            assert!(consume_back(&mut bp), "duplicate Back cannot leave the Store settings root");
            assert!(lease.upgrade().is_none());
            assert_eq!(bp.preferred, Some(opener));
            assert!(NAV.with(|slot| slot.borrow().is_none()));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!out.platform_output.commands.iter().any(|command| matches!(
            command, egui::OutputCommand::CopyText(_) | egui::OutputCommand::OpenUrl(_)
        )));
        retire();
    }

    #[test]
    fn m42l_mature_browser_handoff_expires_and_never_supplies_readback() {
        let now = Instant::now();
        let scope = exclusion_scope();
        let mut view = queue_fixture(scope, Pane::Mature, 7);
        let mut queued = std::sync::Weak::new();
        assert!(try_account_editor_handoff(&mut view, now, |lease| {
            queued = lease.clone();
            true
        }));
        assert!(queued.upgrade().is_some());
        let deadline = now + MAX_REQUEST;
        assert_eq!(view.account_editor, AccountEditor::OpenOnly { deadline });
        let revision = view.revision;
        assert!(!try_account_editor_handoff(&mut view, now, |_| false));
        assert_eq!(view.revision, revision);
        assert!(queued.upgrade().is_some());
        // The focus cycle is not proof of a completed read for Mature.
        assert!(!account_editor_readback_due(&mut view, false, now));
        assert!(!account_editor_readback_due(&mut view, true, now));
        assert!(view.account_pending.is_none() && view.account_values.is_none());
        assert!(queued.upgrade().is_some());
        assert!(!account_editor_readback_due(&mut view, true, deadline));
        assert!(queued.upgrade().is_none(), "a delayed unopened browser loses its lease");
        assert_eq!(view.account_editor, AccountEditor::Idle);
        assert_eq!(view.notice, Notice::Idle);

        // New input is independent; replacing the visit or login revokes
        // the new pending opener, including same-account relogin.
        for next in [
            None,
            Some(Scope { visit: scope.visit + 1, ..scope }),
            Some(Scope { login: scope.login + 1, ..scope }),
            Some(Scope { owner: Some(99), ..scope }),
        ] {
            let mut panel = Some(queue_fixture(scope, Pane::Mature, 8));
            let mut newer = std::sync::Weak::new();
            assert!(try_account_editor_handoff(panel.as_mut().unwrap(), deadline, |lease| {
                newer = lease.clone();
                true
            }));
            assert!(newer.upgrade().is_some());
            drop(take_retired_panel(&mut panel, next));
            assert!(panel.is_none() && newer.upgrade().is_none());
        }
    }

    #[test]
    fn w52_exclusion_replaced_owner_or_visit_cannot_commit_old_readback() {
        let live = exclusion_scope();
        let now = Instant::now();
        let counted = client::StoreAccountPreferences { excluded_tag_count: Some(2), ..Default::default() };
        for other in [
            Scope { owner: Some(8), login: 10, ..live },
            Scope { login: 10, ..live },
            Scope { visit: 5, ..live },
            Scope { connection: Some(3), ..live },
            Scope { online: false, connection: None, ..live },
        ].into_iter().map(Some).chain(std::iter::once(None)) {
            let mut old = exclusion_fixture(live, 7);
            let (tx, weak) = exclusion_probe(&mut old, now);
            assert!(tx.send(Ok(counted)).is_ok());
            let mut panel = Some(old);
            assert!(take_retired_panel(&mut panel, Some(live)).is_none());
            assert!(take_retired_panel(&mut panel, other).is_some());
            assert!(panel.is_none() && weak.upgrade().is_none());
            let mut reopened = exclusion_fixture(live, 8);
            let (tx, _) = exclusion_probe(&mut reopened, now);
            poll_account(&mut reopened, || now);
            assert!(reopened.account_values.is_none() && reopened.account_pending.is_some());
            let empty = client::StoreAccountPreferences { excluded_tag_count: Some(0), ..Default::default() };
            assert!(tx.send(Ok(empty)).is_ok());
            poll_account(&mut reopened, || now);
            assert_eq!(reopened.account_values.and_then(|v| v.excluded_tag_count), Some(0));
        }
    }

    #[test]
    fn w52_exclusion_browser_failure_keeps_lease_and_unblurred_attempt_expires() {
        let now = Instant::now();
        let mut view = exclusion_fixture(exclusion_scope(), 7);
        view.account_values = Some(client::StoreAccountPreferences { excluded_tag_count: Some(2), ..Default::default() });
        let before = Arc::downgrade(&view.editor_lease);
        assert!(!try_account_editor_handoff(&mut view, now, |_| false));
        assert!(before.upgrade().is_some() && view.account_values.is_some());
        let mut queued = std::sync::Weak::new();
        assert!(try_account_editor_handoff(&mut view, now, |candidate| {
            queued = candidate.clone();
            candidate.strong_count() == 1
        }));
        assert!(before.upgrade().is_none() && view.account_values.is_none());
        let revision = view.revision;
        assert!(!try_account_editor_handoff(&mut view, now, |_| false));
        assert_eq!(view.revision, revision);
        assert!(queued.upgrade().is_some());
        assert!(!account_editor_readback_due(&mut view, true, now));
        assert!(!account_editor_readback_due(&mut view, false, now + MAX_REQUEST));
        assert!(queued.upgrade().is_none());
        assert!(!account_editor_readback_due(&mut view, true, now + MAX_REQUEST));
        assert!(try_account_editor_handoff(&mut view, now, |_| true));
        assert!(!account_editor_readback_due(&mut view, false, now + MAX_REQUEST - Duration::from_millis(1)));
        assert!(account_editor_readback_due(&mut view, true, now + MAX_REQUEST * 2));
        assert!(!account_editor_readback_due(&mut view, true, now + MAX_REQUEST * 2));
        assert!(view.account_values.is_none() && view.notice == Notice::Idle);
    }

    #[test]
    fn w50_store_queue_kind_and_six_optional_flags_are_exact() {
        assert_eq!(Pane::Discovery.queue(),Some(0));assert_eq!(Pane::NewOnSteam.queue(),Some(3));
        assert_eq!(Pane::Mature.queue(),None);
        use client::DiscoveryPreferencesVerification as V;
        let mut result=[None;6];result[4]=Some(true);
        for kind in [0,3] {
            for (change,values,verification,expected) in [
                (None,result,V::Read,Some(Notice::Idle)),
                (Some((4,true)),result,V::Matched,Some(Notice::Saved)),
                (Some((4,true)),result,V::AlreadyCurrent,Some(Notice::Idle)),
                (Some((4,false)),result,V::Mismatch,Some(Notice::Mismatch)),
                (None,[None;6],V::Read,Some(Notice::Unverified)),
                (Some((1,false)),result,V::Unverified,Some(Notice::Unverified)),
                (Some((6,true)),result,V::Unverified,None),
                (Some((4,false)),result,V::Matched,None),
                (Some((4,true)),result,V::Unverified,None),
                (None,result,V::Matched,None),
            ] {
                let read=client::DiscoveryPreferencesReadback{kind,region:client::DiscoveryQueueRegion::LEGACY_DEFAULT,change,values,verification};
                assert_eq!(reconcile(kind,change,read),expected);
                assert_eq!(reconcile(3-kind,change,read),None);
                if change.is_some(){assert_eq!(reconcile(kind,None,read),None);}
            }
        }
    }
    fn passive_snapshot(kind:u8,region:client::DiscoveryQueueRegion,values:Values) -> client::DiscoveryPreferencesReadback {
        client::DiscoveryPreferencesReadback{kind,region,change:None,values,verification:client::DiscoveryPreferencesVerification::Read}
    }

    fn queue_fixture(scope:Scope, pane:Pane, serial:u64) -> Active {
        let mut view=exclusion_fixture(scope,serial);
        view.pane=pane;
        view.opener=row_id(&scope.root_key(pane));
        view
    }

    fn capture_queue(view:&mut Active, expected:Option<(u64,u64)>,
        change:Option<(u8,bool)>) -> QueueDispatch {
        let mut captured=None;
        assert!(request_queue(view,expected,change,|dispatch|captured=Some(dispatch)));
        captured.unwrap()
    }


    #[test]
    fn m46n_pending_queue_intent_is_distinct_from_readback_across_reopen() {
        let owner = exclusion_scope();
        let region = client::DiscoveryQueueRegion::explicit("JP").unwrap();
        for (pane, other) in [(Pane::Discovery, Pane::NewOnSteam), (Pane::NewOnSteam, Pane::Discovery)] {
            for (index, original) in [(0u8, false), (5, true)] {
                let kind = pane.queue().unwrap();
                let mut view = queue_fixture(owner, pane, 73);
                view.snapshot = Some(passive_snapshot(kind, region, [Some(original); 6]));

                // An ordinary refresh never claims there is a change.
                let read = capture_queue(&mut view, None, None);
                assert!(queue_rows(&view).iter().skip(1).all(|row|
                    matches!(row, Row::Toggle { on, enabled:false, note, .. }
                        if *on == original && note == t!("Checking"))));
                assert!(read.reply.send(Ok(passive_snapshot(kind, region, [Some(original); 6]))).is_ok());
                poll(&mut view);

                let stamp = (view.serial, view.revision);
                let target = !original;
                let write = capture_queue(&mut view, Some(stamp), Some((index,target)));
                let expected = format!("{}: {}", t!("Pending"), if target { t!("On") } else { t!("Off") });
                let rows = queue_rows(&view);
                assert_eq!(rows.len(), 7);
                for (field, row) in rows.iter().skip(1).enumerate() {
                    assert!(matches!(row, Row::Toggle { on, enabled:false, note, .. }
                        if *on == original
                        && note == if field == usize::from(index) { expected.as_str() } else { t!("Checking") }),
                        "only field {index} advertises the intended value, without changing its confirmed switch");
                }

                // Leave with a confirmed-looking reply already queued. The
                // other panel and the reopened visit must read independently.
                let lease = write.request;
                let mut new_values = [Some(original); 6];
                new_values[usize::from(index)] = Some(target);
                assert!(write.reply.send(Ok(client::DiscoveryPreferencesReadback {
                    kind, region, change:Some((index,target)), values:new_values,
                    verification:client::DiscoveryPreferencesVerification::Matched,
                })).is_ok());
                let mut nav = Some(view);
                drop(take_retired_panel(&mut nav, None));
                assert!(nav.is_none() && lease.upgrade().is_none());

                let mut switched = queue_fixture(owner, other, 74);
                let other_kind = other.queue().unwrap();
                let other_read = capture_queue(&mut switched, None, None);
                assert_eq!((other_read.kind,other_read.change),(other_kind,None));
                assert!(queue_rows(&switched).iter().all(|row| !matches!(row,Row::Toggle{..})));
                assert!(other_read.reply.send(Ok(passive_snapshot(other_kind, region, [Some(original); 6]))).is_ok());
                poll(&mut switched);
                assert!(queue_rows(&switched).iter().skip(1).take(6).all(|row|
                    matches!(row,Row::Toggle{on,enabled:true,note,..} if *on==original && note.is_empty())));

                let mut offline = owner;
                offline.online = false;
                offline.connection = None;
                let mut closed = queue_fixture(offline, pane, 75);
                assert!(!request_queue(&mut closed,None,None,|_| panic!("offline request")));
                assert!(queue_rows(&closed).iter().all(|row| matches!(row,Row::Info{..})));

                let mut reconnected = owner;
                reconnected.connection = Some(owner.connection.unwrap() + 1);
                let mut reopened = queue_fixture(reconnected, pane, 76);
                assert!(reopened.snapshot.is_none());
                assert!(!request_queue(&mut reopened,Some(stamp),Some((index,target)),|_| panic!("retired write")));
                let read = capture_queue(&mut reopened,None,None);
                assert_eq!((read.kind, read.change),(kind,None));
                assert!(read.reply.send(Ok(passive_snapshot(kind,region,[Some(original);6]))).is_ok());
                poll(&mut reopened);
                assert!(matches!(&queue_rows(&reopened)[usize::from(index)+1],
                    Row::Toggle { on, enabled:true, note, .. } if *on==original && note.is_empty()));
            }
        }
    }

    #[test]
    fn m46n_pending_queue_intent_retires_on_link_loss_before_reply() {
        let owner = exclusion_scope();
        let mut offline = owner;
        offline.connection = None;
        offline.online = false;
        offline.generation += 1;
        assert!(owner.transport_parent_return(offline));
        let pane = Pane::Discovery;
        let region = client::DiscoveryQueueRegion::explicit("JP").unwrap();
        let kind = pane.queue().unwrap();
        let mut view = queue_fixture(owner, pane, 80);
        view.snapshot = Some(passive_snapshot(kind,region,[Some(false);6]));
        let write = capture_queue(&mut view,None,Some((4,true)));
        assert!(write.request.upgrade().is_some());
        let mut nav = Some(view);
        drop(take_retired_panel(&mut nav,Some(offline)));
        assert!(nav.is_none());
        assert!(write.request.upgrade().is_none() && write.reply.is_closed());
        assert!(write.reply.send(Ok(client::DiscoveryPreferencesReadback {
            kind,region,change:Some((4,true)),values:[Some(true);6],
            verification:client::DiscoveryPreferencesVerification::Matched,
        })).is_err());
        let mut offline_view = queue_fixture(offline,pane,81);
        assert!(!request_queue(&mut offline_view,None,Some((4,true)),|_|panic!("offline change")));
        assert!(queue_rows(&offline_view).iter().skip(1).all(|row|
            matches!(row,Row::Info{value,..} if value==t!("Unknown"))));
    }

    #[test]
    fn m46n_pending_queue_intent_is_replaced_only_by_terminal_evidence() {
        use client::DiscoveryPreferencesVerification as V;
        let pane = Pane::NewOnSteam;
        let kind = pane.queue().unwrap();
        let region = client::DiscoveryQueueRegion::explicit("JP").unwrap();
        for (verification, actual, notice) in [
            (Some(V::Matched),Some(true),Notice::Saved),
            (Some(V::Mismatch),Some(false),Notice::Mismatch),
            (None,None,Notice::Failed),
        ] {
            let mut view = queue_fixture(exclusion_scope(),pane,82);
            view.snapshot = Some(passive_snapshot(kind,region,[Some(false);6]));
            let write = capture_queue(&mut view,None,Some((2,true)));
            let mut values = [Some(false); 6];
            values[2] = actual;
            assert!(write.reply.send(verification.map_or_else(
                || Err("synthetic transport failure".into()),
                |verification| Ok(client::DiscoveryPreferencesReadback {
                    kind,region,change:Some((2,true)),values,verification,
                }),
            )).is_ok());
            poll(&mut view);
            assert!(view.pending.is_none() && write.request.upgrade().is_none());
            assert_eq!(view.notice,notice);
            match actual {
                Some(actual) => assert!(matches!(&queue_rows(&view)[3],
                    Row::Toggle { on, enabled:true, note, .. } if *on==actual && note.is_empty())),
                None => assert!(matches!(&queue_rows(&view)[3],
                    Row::Info {value,..} if value==t!("Unknown"))),
            }
        }
    }

    #[test]
    fn w53_queue_preference_postwrite_conflict_keeps_current_proven_value() {
        use crate::bigpicture::steam_ui::primitives;
        use client::{DiscoveryPreferencesReadback as Readback,DiscoveryPreferencesVerification as V};
        for pane in [Pane::Discovery,Pane::NewOnSteam] {
            let scope=exclusion_scope();
            let kind=pane.queue().unwrap();
            for (actual,verification,notice) in [
                (Some(false),V::Mismatch,Notice::Mismatch),
                (Some(true),V::Matched,Notice::Saved),
                (None,V::Unverified,Notice::Unverified),
            ] {
                let mut view=queue_fixture(scope,pane,7);
                view.snapshot=Some(passive_snapshot(kind,client::DiscoveryQueueRegion::explicit("JP").unwrap(),[Some(false);6]));
                let stamp=(view.serial,view.revision);
                let original=row_id(&child_key(stamp.0,stamp.1,"flag-4"));
                let dispatch=capture_queue(&mut view,Some(stamp),Some((4,true)));
                assert_eq!((dispatch.owner,dispatch.launch_epoch,dispatch.kind,dispatch.change.map(|e|e.intent())),
                    (7,scope.epoch,kind,Some((4,true))));
                assert!(dispatch.request.upgrade().is_some());
                assert!(queue_rows(&view).iter().all(|row|!matches!(row,Row::Button{..}|Row::Toggle{enabled:true,..})));
                assert!(!request_queue(&mut view,None,Some((4,true)),|_|panic!("duplicate write")));
                let values=[None,None,None,Some(true),actual,None];
                let weak=dispatch.request;
                dispatch.reply.send(Ok(Readback{kind,region:client::DiscoveryQueueRegion::explicit("JP").unwrap(),change:Some((4,true)),values,verification})).unwrap();
                poll(&mut view);
                assert!(weak.upgrade().is_none() && view.pending.is_none());
                assert_eq!((view.notice,view.snapshot.map(|r|r.values)),(notice,Some(values)));
                let retry=row_id(&child_key(view.serial,view.revision,"retry"));
                // The same production row builder reads all independent
                // values; the known other field changes even on conflict.
                for lang in [i18n::Lang::SimplifiedChinese,i18n::Lang::French] {
                    crate::builtin::with_language(lang,|| {
                        for scale in [1.0,1.5] {
                            let ctx=egui::Context::default();
                            let mut textures=crate::test_textures::FrameTextures::default();
                            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1280.0,720.0));
                            let mut bp=BigPicture::default();
                            view.ctx=ctx.clone();
                            view.viewport=ctx.viewport_id();
                            bp.focus.current=Some(original);
                            view.rendered_revision=stamp.1;
                            let mut activated=false;
                            // Register the previous revision's DLC row, then
                            // acquire a primary contact on its actual geometry.
                            // The reply repaint must retire that held contact.
                            let old_rect=Rect::from_min_size(pos2(30.0,20.0+6.0*50.0*scale),vec2(800.0,48.0*scale));
                            let pos=old_rect.center();
                            for pressed in [false,true] {
                                let events=if pressed{vec![egui::Event::PointerMoved(pos),
                                    egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,
                                        pressed:true,modifiers:egui::Modifiers::NONE}]}else{Vec::new()};
                                let mut old=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),events,..Default::default()},|ui| {
                                    bp.focus.begin(ui,None,false);
                                    let hit=primitives::sp_row_toggle(ui,&mut bp.focus,
                                        original,old_rect,screen,&field_label(4),None,false,scale);
                                    activated|=hit.activated;
                                });
                                textures.finish(&mut old);
                                assert!(!activated,"old pointer down is not an action");
                            }
                            let mut pointer_exposed=false;
                            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                                events:vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,
                                    pressed:false,modifiers:egui::Modifiers::NONE}],..Default::default()},|ui| {
                                bp.focus.begin(ui,None,true); // stale A and projected touch release
                                rebind_queue_controls(&mut view,&mut bp);
                                // Register the same stable Back ID as the
                                // owning panel (the fallback is a real row).
                                let back=row_id(&child_key(view.serial,0,"back"));
                                let rect=Rect::from_min_size(pos2(30.0,20.0),vec2(800.0,48.0*scale));
                                let hit=primitives::sp_row_action(ui,&mut bp.focus,
                                    back,rect,screen,t!("Back"),None,None,false,scale);
                                activated|=hit.activated;
                                pointer_exposed|=hit.response.is_some();
                                let rows=queue_rows(&view);
                                for (i,row) in rows.iter().enumerate() {
                                    let rect=Rect::from_min_size(pos2(30.0,20.0+(i+1) as f32*50.0*scale),vec2(800.0,48.0*scale));
                                    match row {
                                        Row::Toggle{key,label,note,on,enabled,..}=>{
                                            let hit=primitives::sp_row_toggle(ui,&mut bp.focus,
                                                row_id(key),rect,screen,label,Some(note),*on,scale);
                                            activated|=hit.activated&&*enabled;
                                            pointer_exposed|=hit.response.is_some();
                                        }
                                        Row::Info{label,value}=>primitives::sp_row_info(ui.painter(),rect,label,value,scale),
                                        Row::Button{key,label,..}=>{
                                            let hit=primitives::sp_row_action(ui,&mut bp.focus,
                                                row_id(key),rect,screen,label,None,None,false,scale);
                                            activated|=hit.activated;
                                            pointer_exposed|=hit.response.is_some();
                                        }
                                        _=>unreachable!(),
                                    }
                                }
                            });
                            textures.finish(&mut out);
                            assert!(!activated,"a previous-revision A or touch must not activate new geometry");
                            assert!(!pointer_exposed,"receipt repaint registers geometry without an old pointer response");
                            assert!(!out.shapes.is_empty());
                            assert_eq!(bp.focus.current,Some(if actual.is_some(){
                                row_id(&child_key(view.serial,view.revision,"flag-4"))
                            }else{row_id(&child_key(view.serial,0,"back"))}));
                        }
                        let rows=queue_rows(&view);
                        let status=match notice {
                            Notice::Mismatch=>t!("Steam returned a different queue preference."),
                            Notice::Unverified=>t!("Steam has not confirmed this queue preference."),
                            _=>t!("Queue preference saved and verified."),
                        };
                        assert!(matches!(&rows[0],Row::Info{value,..} if value==status));
                        assert!(matches!(&rows[4],Row::Toggle{on:true,enabled:true,..}));
                        match actual {
                            Some(value)=>assert!(matches!(&rows[5],Row::Toggle{on,enabled:true,..} if *on==value)),
                            None=>assert!(matches!(&rows[5],Row::Info{value,..} if value==t!("Unknown"))),
                        }
                        assert!(matches!(rows.last().unwrap(),Row::Button{key,label,..}
                            if row_id(key)==retry && label==if notice==Notice::Saved{t!("Refresh")}else{t!("Retry")}));
                    });
                }
                assert!(!request_queue(&mut view,Some(stamp),Some((4,true)),|_|panic!("stale toggle")));
                assert!(!request_queue(&mut view,Some(stamp),None,|_|panic!("stale retry")));
                let fresh=(view.serial,view.revision);
                let read=capture_queue(&mut view,Some(fresh),None);
                assert_eq!(read.change,None);
                assert!(read.reply.send(Ok(Readback{kind,region:client::DiscoveryQueueRegion::explicit("JP").unwrap(),change:None,values,verification:V::Read})).is_ok());
                poll(&mut view);
                assert_eq!(view.notice,Notice::Idle);
                assert_eq!(view.snapshot.map(|r|r.values),Some(values));
                let fresh=(view.serial,view.revision);
                if actual.is_none() {
                    assert!(!request_queue(&mut view,Some(fresh),Some((4,true)),|_|panic!("unknown write")));
                } else {
                    // Only a newly scoped input can start another change.
                    let fresh_write=capture_queue(&mut view,Some(fresh),Some((4,!actual.unwrap())));
                    let lease=fresh_write.request;
                    let mut panel=Some(view);
                    assert!(take_retired_panel(&mut panel,None).is_some());
                    assert!(lease.upgrade().is_none() && fresh_write.reply.is_closed());
                    let mut reopened=queue_fixture(scope,pane,8);
                    assert!(reopened.snapshot.is_none());
                    let read=capture_queue(&mut reopened,None,None);
                    assert_eq!(read.change,None);
                    assert!(!request_queue(&mut reopened,Some(fresh),Some((4,true)),|_|panic!("old visit write")));
                }
            }

            // A raw transport/ACK/region error, contradictory typed payload
            // or stale scope/serial/category cannot refresh even another flag.
            for stale in 0..8 {
                let mut view=queue_fixture(scope,pane,7);
                view.snapshot=Some(passive_snapshot(kind,client::DiscoveryQueueRegion::explicit("JP").unwrap(),[Some(false);6]));
                let dispatch=capture_queue(&mut view,None,Some((4,true)));
                let mut read=Readback{kind,region:client::DiscoveryQueueRegion::explicit("JP").unwrap(),change:Some((4,true)),values:[Some(true);6],verification:V::Matched};
                let outcome=match stale {
                    0=>Err("synthetic ACK or region error".into()),
                    1=>{read.kind=3-kind;Ok(read)},
                    2=>{read.change=Some((4,false));Ok(read)},
                    3=>{read.verification=V::Mismatch;Ok(read)},
                    4=>{view.scope.epoch+=1;Ok(read)},
                    5=>{view.scope.connection=Some(9);Ok(read)},
                    6=>{view.pane=if pane==Pane::Discovery{Pane::NewOnSteam}else{Pane::Discovery};Ok(read)},
                    _=>{view.serial+=1;Ok(read)},
                };
                dispatch.reply.send(outcome).unwrap();
                poll(&mut view);
                assert!(dispatch.request.upgrade().is_none());
                assert_eq!((view.notice,view.snapshot),(Notice::Failed,None));
                assert!(queue_rows(&view).iter().all(|row|!matches!(row,Row::Toggle{..})));
            }
        }
    }

    #[test]
    fn w53_discovery_preflight_drift_requires_new_input_in_current_visit() {
        let us = client::DiscoveryQueueRegion::explicit("us").unwrap();
        let jp = client::DiscoveryQueueRegion::explicit("JP").unwrap();
        for pane in [Pane::Discovery, Pane::NewOnSteam] {
            let kind = pane.queue().unwrap();
            let scope = exclusion_scope();
            let mut view = queue_fixture(scope, pane, 7);
            let shown = passive_snapshot(kind, us, [Some(false); 6]);
            let first = capture_queue(&mut view,None,None);
            first.reply.send(Ok(shown)).unwrap();
            poll(&mut view);
            let old = (view.serial,view.revision);
            let action = capture_queue(&mut view,Some(old),Some((4,true)));
            assert_eq!(action.change,shown.bind_edit(kind,4,true));
            action.reply.send(Err("synthetic preflight drift".into())).unwrap();
            poll(&mut view);
            assert_eq!((view.notice,view.snapshot),(Notice::Failed,None));
            assert!(view.pending.is_none());
            let after = (view.serial,view.revision);
            assert!(!request_queue(&mut view,Some(old),Some((4,true)),|_|panic!("old input retried")));
            assert!(!request_queue(&mut view,Some(after),Some((4,true)),|_|panic!("no current snapshot")));
            // A new explicit refresh alone still cannot apply the old edit.
            let retry = capture_queue(&mut view,Some(after),None);
            assert!(retry.change.is_none());
            let refreshed = passive_snapshot(kind,jp,[Some(false);6]);
            retry.reply.send(Ok(refreshed)).unwrap();
            poll(&mut view);
            assert_eq!((view.notice,view.snapshot),(Notice::Idle,Some(refreshed)));
            assert!(!request_queue(&mut view,Some(old),Some((4,true)),|_|panic!("retired row")));
            let now = (view.serial,view.revision);
            let new_action = capture_queue(&mut view,Some(now),Some((4,true)));
            assert_eq!(new_action.change,refreshed.bind_edit(kind,4,true));
            assert_ne!(new_action.change,action.change);
            // Closing, switching category, or revisiting the original creates
            // a distinct lease. No old terminal can populate the new panel.
            drop(view);
            assert!(new_action.request.upgrade().is_none() && new_action.reply.is_closed());
            let other = if pane == Pane::Discovery { Pane::NewOnSteam } else { Pane::Discovery };
            for dest in [other,pane] {
                let mut next = queue_fixture(scope,dest,8);
                assert!(next.snapshot.is_none());
                assert!(!request_queue(&mut next,Some(now),Some((4,true)),|_|panic!("old visit reused")));
                let read = capture_queue(&mut next,None,None);
                assert!(read.change.is_none());
                assert_eq!(read.kind,dest.queue().unwrap());
            }
        }
    }

    #[test]
    fn w53_drift_panel_paints_unknown_until_explicit_refresh() {
        use crate::bigpicture::steam_ui::primitives::sp_row_info;
        for pane in [Pane::Discovery, Pane::NewOnSteam] {
            let kind=pane.queue().unwrap();
            let mut view=queue_fixture(exclusion_scope(),pane,12);
            view.snapshot=Some(passive_snapshot(kind,client::DiscoveryQueueRegion::explicit("US").unwrap(),[Some(false);6]));
            let stale=capture_queue(&mut view,None,Some((4,true)));
            stale.reply.send(Err("preflight changed to JP".into())).unwrap();
            poll(&mut view);
            for lang in [i18n::Lang::SimplifiedChinese,i18n::Lang::French] {
                crate::builtin::with_language(lang,|| {
                    let rows=queue_rows(&view);
                    assert_eq!(rows.len(),8);
                    assert!(matches!(&rows[0],Row::Info{value,..} if value==t!("Steam has not confirmed this queue preference.")));
                    assert!(rows[1..7].iter().all(|r|matches!(r,Row::Info{value,..} if value==t!("Unknown"))));
                    assert!(matches!(&rows[7],Row::Button{label,..} if label==t!("Retry")));
                    for scale in [1.0,1.5] {
                        let ctx=egui::Context::default();
                        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(900.0,620.0));
                        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui| {
                            for (i,row) in rows.iter().enumerate() {
                                if let Row::Info{label,value}=row {
                                    let rect=Rect::from_min_size(pos2(16.0,12.0+i as f32*50.0*scale),vec2(850.0,46.0*scale));
                                    sp_row_info(ui.painter(),rect,label,value,scale);
                                }
                            }
                        });
                        crate::test_textures::finish_frame(&ctx,&mut out);
                        let unknown=t!("Unknown");
                        let count=out.shapes.iter().filter(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==unknown)).count();
                        assert_eq!(count,6,"six unknown labels must reach the painter, not old checkboxes");
                    }
                });
            }
        }
    }

    #[test]
    fn w50_store_scope_queue_rejects_unknown_and_changed_session(){
        let old=Scope{owner:Some(7),epoch:1,login:9,connection:Some(2),generation:3,visit:4,since:0,online:true,demo:false};
        assert_eq!(old.remote(),Some(7));
        assert_eq!(Scope{online:false,..old}.remote(),None);
        assert_eq!(Scope{connection:None,..old}.remote(),None);
        assert_eq!(Scope{owner:None,..old}.remote(),None);
        assert_eq!(Scope{demo:true,..old}.remote(),None);
        let changed=Scope{connection:Some(8),..old};
        assert_ne!(old.root_key(Pane::Discovery),changed.root_key(Pane::Discovery));
        assert_ne!(old.root_key(Pane::Discovery),old.root_key(Pane::NewOnSteam));
        assert_eq!(management_pane(&old.root_key(Pane::Discovery)),Some(Pane::Discovery));
        assert_eq!(management_pane("store-management-invalid-discovery"),None);
        assert!(parent_rail_return(Some(nav_id(STORE_SETTINGS)),true));
        assert!(!parent_rail_return(Some(nav_id(STORE_SETTINGS)),false));
        assert!(!parent_rail_return(Some(Id::new("some child")),true));
        let lease=Arc::new(());
        let weak=Arc::downgrade(&lease);
        assert!(weak.upgrade().is_some());drop(lease);assert!(weak.upgrade().is_none());
    }

    #[test]
    fn m54d_discovery_owner_switch_then_timeout_requires_fresh_evidence() {
        use client::{DiscoveryPreferencesReadback as Readback, DiscoveryPreferencesVerification as V};

        for pane in [Pane::Discovery, Pane::NewOnSteam] {
            let owner_a = exclusion_scope();
            // Hold all other keys fixed so owner equality is independently required.
            let owner_b = Scope { owner: Some(8), ..owner_a };
            let kind = pane.queue().unwrap();
            let region = client::DiscoveryQueueRegion::explicit("JP").unwrap();
            let prior = passive_snapshot(kind, region, [Some(false); 6]);
            let mut a = queue_fixture(owner_a, pane, 90);
            a.snapshot = Some(prior);
            let a_stamp = (a.serial, a.revision);
            let abandoned = capture_queue(&mut a, Some(a_stamp), Some((4, true)));
            let abandon_lease = abandoned.request;
            let mut values = prior.values;
            values[4] = Some(true);
            let matched = Readback { kind, region, values, change: Some((4, true)), verification: V::Matched };
            abandoned.reply.send(Ok(matched)).unwrap();
            let mut nav = Some(a);
            drop(take_retired_panel(&mut nav, Some(owner_b)));
            assert!(nav.is_none() && abandon_lease.upgrade().is_none(), "old owner's queued success must be retired before any poll");

            let mut b = queue_fixture(owner_b, pane, 91);
            let first_read = capture_queue(&mut b, None, None);
            assert_eq!((first_read.owner, first_read.kind, first_read.change), (8, kind, None));
            first_read.reply.send(Ok(prior)).unwrap();
            poll(&mut b);
            let edit_stamp = (b.serial, b.revision);
            let timed = capture_queue(&mut b, Some(edit_stamp), Some((4, true)));
            let deadline = b.pending.as_ref().unwrap().deadline;
            timed.reply.send(Ok(matched)).unwrap();
            poll_at(&mut b, deadline);
            assert!(timed.request.upgrade().is_none());
            assert_eq!((b.notice, b.snapshot),(Notice::Failed, None), "deadline must not become a save from a queued result");
            let rows = queue_rows(&b);
            assert!(rows[1..7].iter().all(|row| matches!(row, Row::Info{value,..} if value == t!("Unknown"))));
            assert!(matches!(&rows[7], Row::Button{label,..} if label == t!("Retry")));
            assert!(!request_queue(&mut b, Some(edit_stamp), Some((4,true)), |_| panic!("old edge")));
            let latest = (b.serial, b.revision);
            assert!(!request_queue(&mut b, Some(latest), Some((4,true)), |_| panic!("unknown value")));
            let retry = capture_queue(&mut b, Some(latest), None);
            assert!(retry.change.is_none(), "Retry must read, not replay the edit");
            retry.reply.send(Ok(matched)).unwrap();
            poll(&mut b);
            assert_eq!((b.notice, b.snapshot), (Notice::Failed, None), "a write-shaped response cannot satisfy Retry");

            let latest = (b.serial, b.revision);
            let retry = capture_queue(&mut b, Some(latest), None);
            retry.reply.send(Ok(prior)).unwrap();
            poll(&mut b);
            assert_eq!((b.notice, b.snapshot), (Notice::Idle, Some(prior)));
            let latest = (b.serial, b.revision);
            let no_op = capture_queue(&mut b, Some(latest), Some((4,true)));
            no_op.reply.send(Ok(Readback { verification: V::AlreadyCurrent, ..matched })).unwrap();
            poll(&mut b);
            assert_eq!(b.notice, Notice::Idle, "already current is not a saved write");
            let latest = (b.serial, b.revision);
            let reverse = capture_queue(&mut b, Some(latest), Some((4,false)));
            assert_eq!((reverse.owner, reverse.change), (8, b.snapshot.unwrap().bind_edit(kind,4,false)));
            reverse.reply.send(Ok(Readback { values: prior.values, change: Some((4,false)), ..matched })).unwrap();
            poll(&mut b);
            assert_eq!(b.notice, Notice::Saved);
            assert!(matches!(&queue_rows(&b)[5], Row::Toggle{on:false,enabled:true,..}));
        }
    }
}
