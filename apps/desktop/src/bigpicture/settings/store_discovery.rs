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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Scope {
    owner: Option<model::SteamId>, epoch: u64, connection: Option<u64>,
    generation: u64, visit: u64, since: u64, online: bool, demo: bool,
}
impl Scope {
    fn capture(bp:&BigPicture,f:&Frame<'_>)->Option<Self>{
        let state=&f.app.state;
        let generation=super::security::personal_action_generation();
        (bp.active && bp.is_steam_skin() && !bp.in_game() && bp.page()==Page::Settings
            && bp.settings.section==STORE_SETTINGS && generation!=u64::MAX
            && !f.app.exiting && listed_dropdown_root(bp)
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store))
            .then_some(Self {
                owner:crate::offline_ui::session_owner(state),epoch:state.launch_epoch,
                connection:state.connection_attempt,generation,visit:bp.page_focus_epoch,
                since:bp.page_since.to_bits(),online:state.online(),demo:f.app.demo,
            })
    }
    fn action_current(self,bp:&BigPicture,f:&Frame<'_>,ctx:&egui::Context)->bool{
        Self::capture(bp,f)==Some(self) && ctx.current_pass_index()==0
            && !ctx.will_discard() && !settings_dropdown_open(bp)
            && crate::bigpicture::handoff::focused(ctx)
    }
    fn remote(self)->Option<model::SteamId>{
        (!self.demo && self.online && self.epoch!=0 && self.connection.is_some_and(|n|n!=0))
            .then_some(self.owner).flatten()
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
enum Notice { Idle, Checking, Failed, Mismatch, Saved }
struct Pending {
    _lease: Arc<()>, reply: oneshot::Receiver<Result<Values,String>>,
    change: Option<(u8,bool)>, deadline: Instant,
}
struct Active {
    scope: Scope, pane: Pane, serial: u64, revision: u64, rendered_revision: u64,
    viewport: egui::ViewportId, ctx: egui::Context, frame: u64, pass: u64,
    opener: Id, old_scroll: (f32,f32), values: Option<Values>, pending: Option<Pending>, notice: Notice,
}
struct BackFence {
    scope: Scope, ctx: egui::Context, viewport: egui::ViewportId,
    frame: u64,
}
thread_local! {
    static NAV: RefCell<Option<Active>> = const { RefCell::new(None) };
    static BACK_FENCE: RefCell<Option<BackFence>> = const { RefCell::new(None) };
}

fn same_back_visit(scope: Scope, bp: &BigPicture) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game()
        && bp.page() == Page::Settings && bp.settings.section == STORE_SETTINGS
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && bp.page_focus_epoch == scope.visit && bp.page_since.to_bits() == scope.since
        && scope.generation != u64::MAX
        && super::security::personal_action_generation() == scope.generation
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store)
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
fn reconcile(change:Option<(u8,bool)>, values:Values)->Notice {
    match change {
        None=>Notice::Idle,
        Some((index,wanted)) if values.get(index as usize)==Some(&Some(wanted))=>Notice::Saved,
        Some(_)=>Notice::Mismatch,
    }
}
fn request(view:&mut Active,client:&client::Client,change:Option<(u8,bool)>)->bool {
    let (Some(owner),Some(kind))=(view.scope.remote(),view.pane.queue()) else {return false;};
    if view.pending.is_some(){return false;}
    if let Some((index,wanted))=change {
        // Only a current known wire flag, explicitly toggled by the human.
        if view.values.as_ref().and_then(|v|v.get(index as usize)).copied().flatten()!=Some(!wanted) {
            return false;
        }
    }
    let lease=Arc::new(());
    let (tx,reply)=oneshot::channel();
    let deadline=Instant::now()+MAX_REQUEST;
    client.send(client::Command::DiscoveryPreferences {
        owner,launch_epoch:view.scope.epoch,kind,change,request:Arc::downgrade(&lease),
        reply:client::DiscoveryPreferencesReply::new(tx),
    });
    view.pending=Some(Pending{_lease:lease,reply,change,deadline});
    view.notice=Notice::Checking;
    view.revision=view.revision.saturating_add(1);
    view.ctx.request_repaint();
    true
}
fn poll(view:&mut Active){ poll_with_clock(view,Instant::now); }

#[cfg(test)]
fn poll_at(view:&mut Active,now:Instant){ poll_with_clock(view,||now); }

fn poll_with_clock(view:&mut Active,mut clock:impl FnMut()->Instant){
    let Some(pending)=view.pending.as_mut() else {return;};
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
    match outcome {
        Ok(values)=>{view.notice=reconcile(change,values);view.values=Some(values);}
        Err(_)=>{view.notice=Notice::Failed;view.values=None;}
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
                if state.as_ref().is_some_and(|v|v.viewport==ctx.viewport_id()
                    &&(v.frame!=ctx.cumulative_frame_nr()||v.pass!=ctx.cumulative_pass_nr())){
                    state.take();
                }
            });
            BACK_FENCE.with(|slot| {
                let mut fence=slot.borrow_mut();
                if fence.as_ref().is_some_and(|v|v.viewport==ctx.viewport_id()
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
        values:None,pending:None,notice:Notice::Idle};
    // This is the only automatic read: the explicit Manage action opens its exact kind.
    if pane.queue().is_some(){request(&mut view,&f.app.client,None);}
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
    let Some(scope)=Scope::capture(bp,f) else {return vec![info(t!("Store preferences"),t!("Unavailable"))];};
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
    let Some(view)=view else {
        // The explicit row Back, the queued controller B and the existing
        // parent rail observation share this one visit. A duplicate edge
        // in this same frame must not close the newly restored root as well.
        if back_consumed(bp) { bp.focus.take_press(); return true; }
        return false;
    };
    if !same_back_visit(view.scope, bp) || view.viewport!=view.ctx.viewport_id() {
        // Retire the stale receiver, never restore another login's opener.
        return false;
    }
    let scroll=bp.scroller("rows");scroll.pos=view.old_scroll.0;scroll.target=view.old_scroll.1;
    bp.focus.take_press();bp.focus.redirect_direction(view.opener);
    bp.settings.last_focus=Some(view.opener);bp.settings.last_row_index=None;
    bp.settings.rows_paused=None;bp.settings.pending_step=None;
    let frame=view.ctx.cumulative_frame_nr();
    BACK_FENCE.with(|slot|*slot.borrow_mut()=Some(BackFence{
        scope:view.scope,ctx:view.ctx.clone(),viewport:view.viewport,frame,
    }));
    view.ctx.request_repaint();true
}
pub(super) fn panel_current(serial:u64,bp:&BigPicture,f:&Frame<'_>,ctx:&egui::Context)->bool{
    NAV.with(|slot|slot.borrow().as_ref().is_some_and(|v|{
        v.serial==serial && v.viewport==ctx.viewport_id() && v.scope.action_current(bp,f,ctx)
            && v.frame==ctx.cumulative_frame_nr() && v.pass==ctx.cumulative_pass_nr()
    }))
}

fn queue_rows(view:&Active)->Vec<Row>{
    let serial=view.serial;let revision=view.revision;
    let status=if view.scope.remote().is_none(){t!("This page needs a connection to Steam.")}
        else {match view.notice{
            Notice::Idle=>if view.values.is_some_and(|v|v.iter().any(Option::is_some)){t!("Ready")}else{t!("Unknown")},
            Notice::Checking=>t!("Checking"),
            Notice::Failed=>t!("Steam has not confirmed this queue preference."),
            Notice::Mismatch=>t!("Steam returned a different queue preference."),
            Notice::Saved=>t!("Queue preference saved and verified."),
        }};
    let mut rows=vec![info(view.pane.title(),status)];
    for index in 0..6u8 {
        let title=field_label(index as usize);
        let known=view.values.and_then(|v|v[index as usize]);
        if let Some(on)=known {
            let enabled=view.pending.is_none() && view.scope.remote().is_some();
            rows.push(toggle_enabled(child_key(serial,revision,&format!("flag-{index}")),&title,
                if enabled {""} else {t!("Checking")},on,enabled,
                act(move|bp,f,ctx|{
                    if !panel_current(serial,bp,f,ctx){return;}
                    NAV.with(|slot|{
                        let mut state=slot.borrow_mut();
                        if let Some(active)=state.as_mut().filter(|v|v.serial==serial&&v.revision==revision){
                            request(active,&f.app.client,Some((index,!on)));
                        }
                    });
                })));
        }else{
            // Unknown is not a false value. Never offer a write based on it.
            rows.push(info(title,t!("Unknown")));
        }
    }
    if view.pending.is_none() && view.scope.remote().is_some() {
        let label=if view.notice==Notice::Failed||view.notice==Notice::Mismatch {t!("Retry")}else{t!("Refresh")};
        rows.push(action_row(&child_key(serial,revision,"retry"),icons::REFRESH,label,
            act(move|bp,f,ctx|{
                if !panel_current(serial,bp,f,ctx){return;}
                NAV.with(|slot|{
                    let mut state=slot.borrow_mut();
                    if let Some(active)=state.as_mut().filter(|v|v.serial==serial&&v.revision==revision){
                        request(active,&f.app.client,None);
                    }
                });
            })));
    }
    rows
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

pub(super) struct PanelRows {pub pane:Pane,pub serial:u64,pub rows:Vec<Row>}
fn parent_rail_return(current:Option<Id>,same_scope:bool)->bool {
    same_scope && current==Some(nav_id(STORE_SETTINGS))
}
pub(super) fn panel_rows(bp:&mut BigPicture,f:&Frame<'_>)->Option<PanelRows>{
    // The existing physical B/Left handler in Settings already redirects
    // body focus to the current rail. Observe that real transition here,
    // retire the child and restore its opener without intercepting raw input.
    // A deliberate rail exit behaves the same as Back for this disclosure.
    let same_scope=NAV.with(|slot|slot.borrow().as_ref()
        .is_some_and(|v|Scope::capture(bp,f)==Some(v.scope)));
    if parent_rail_return(bp.focus.current,same_scope) {
        consume_back(bp);
        return None;
    }
    NAV.with(|slot|{
        let mut state=slot.borrow_mut();
        if state.as_ref().is_some_and(|v|Scope::capture(bp,f)!=Some(v.scope)){
            state.take();return None;
        }
        let active=state.as_mut()?;
        active.frame=active.ctx.cumulative_frame_nr();active.pass=active.ctx.cumulative_pass_nr();
        poll(active);
        let serial=active.serial;
        // Stable Back ID survives all async replies; control rows don't.
        let mut rows=vec![action_row(&child_key(serial,0,"back"),icons::CARET_LEFT,t!("Back"),
            act(move|bp,f,ctx|{if panel_current(serial,bp,f,ctx){consume_back(bp);}}))];
        if active.pane.queue().is_some(){
            if let Some(target)=queue_revision_focus(
                serial,active.rendered_revision,active.revision,bp.focus.current,active.values,
                active.pending.is_none()&&active.scope.remote().is_some(),
            ){
                bp.focus.take_press();
                bp.focus.redirect_direction(target);
                bp.settings.last_focus=Some(target);
                bp.settings.last_row_index=None;
                bp.settings.pending_step=None;
            }
            active.rendered_revision=active.revision;
            rows.extend(queue_rows(active));
        }
        else if !matches!(active.pane, Pane::Mature|Pane::Platform) {
            rows.push(info(active.pane.title(),t!("This preference is unavailable.")));
        }
        Some(PanelRows{pane:active.pane,serial,rows})
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w50_store_physical_back_restores_once_and_retires_request() {
        retire();
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        bp.active=true;
        bp.open_settings_at(STORE_SETTINGS,1.0);
        apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
        bp.sync_skin_with_ctx(&ctx);
        let owner=Scope{owner:Some(7),epoch:1,connection:Some(2),
            generation:super::super::security::personal_action_generation(),
            visit:bp.page_focus_epoch,since:bp.page_since.to_bits(),online:true,demo:false};
        let opener=row_id(&owner.root_key(Pane::Discovery));
        let child=row_id(&child_key(7,0,"back"));
        let (reply,rx)=oneshot::channel();
        let lease=Arc::new(());
        let weak=Arc::downgrade(&lease);
        let mut pending=Some(Pending{_lease:lease,reply:rx,change:None,
            deadline:Instant::now()+MAX_REQUEST});
        let mut result=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui|{
            if pending.is_none(){return;}
            let c=ui.ctx();
            NAV.with(|slot|*slot.borrow_mut()=Some(Active{
                scope:owner,pane:Pane::Discovery,serial:7,revision:0,rendered_revision:0,viewport:c.viewport_id(),ctx:c.clone(),
                frame:c.cumulative_frame_nr(),pass:c.cumulative_pass_nr(),opener,
                old_scroll:(32.0,49.0),values:None,pending:pending.take(),notice:Notice::Checking,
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
        result.textures_delta.clear();
        let mut result=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|_| {
            assert!(!consume_back(&mut bp),"a later fresh B is no longer owned by the closed child");
        });
        result.textures_delta.clear();
        retire();
    }

    #[test]
    fn w51_expired_queue_reply_cannot_become_a_confirmed_preference() {
        let ctx=egui::Context::default();
        let now=Instant::now();
        let scope=Scope{owner:Some(7),epoch:1,connection:Some(2),generation:3,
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
                values:Some([Some(false);6]),notice:Notice::Checking,
                pending:Some(Pending{_lease:lease,reply:receiver,change:Some((4,true)),deadline:now+MAX_REQUEST})};
            if send_reply { assert!(reply.send(Ok(values)).is_ok()); }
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
            assert_eq!(view.values,(want==Notice::Saved).then_some(values));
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
    fn w50_store_queue_kind_and_six_optional_flags_are_exact() {
        assert_eq!(Pane::Discovery.queue(),Some(0));assert_eq!(Pane::NewOnSteam.queue(),Some(3));
        assert_eq!(Pane::Mature.queue(),None);
        let mut result=[None;6];result[4]=Some(true);
        assert_eq!(reconcile(None,result),Notice::Idle);
        assert_eq!(reconcile(Some((4,true)),result),Notice::Saved);
        assert_eq!(reconcile(Some((4,false)),result),Notice::Mismatch);
        assert_eq!(reconcile(Some((1,false)),result),Notice::Mismatch);
        assert_eq!(reconcile(Some((6,true)),result),Notice::Mismatch);
    }
    #[test]
    fn w50_store_scope_queue_rejects_unknown_and_changed_session(){
        let old=Scope{owner:Some(7),epoch:1,connection:Some(2),generation:3,visit:4,since:0,online:true,demo:false};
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
}
