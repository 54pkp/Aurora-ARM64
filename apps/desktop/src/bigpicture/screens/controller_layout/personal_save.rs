//! Retained private action-set confirmation. The Input watch lock protects
//! only a bounded enqueue. Disk preparation/publication/readback runs on the
//! existing application blocking executor, never with a UI or Input lock.
use super::*;
use std::cell::{Cell,RefCell};
use std::sync::{Arc, Weak, atomic::{AtomicBool, AtomicU8, Ordering}};
use std::time::{Duration, Instant};

const HOLD:u8=0;
const OPEN:u8=1;
const RETIRED:u8=2;
const LIMIT:Duration=Duration::from_secs(8);
static BUSY:AtomicBool=AtomicBool::new(false);
struct Worker;
impl Worker {
    fn acquire()->Option<Self>{
        BUSY.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).ok().map(|_|Self)
    }
}
impl Drop for Worker { fn drop(&mut self){BUSY.store(false,Ordering::Release);} }
pub(super) fn busy()->bool{BUSY.load(Ordering::Acquire)}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CopySave<T> {
    Saved(T),
    Retry,
    Retire,
}

/// A failed storage call may have published before verification failed.
/// Never infer that we may repeat unless we can reread the exact old record.
pub(super) fn save_copy<T>(
    write: impl FnOnce() -> Result<T, templates::PersonalFailure>,
    old_record_still_exact: impl FnOnce() -> bool,
) -> CopySave<T> {
    match write() {
        Ok(saved) => CopySave::Saved(saved),
        Err(templates::PersonalFailure::Unavailable) if old_record_still_exact() => CopySave::Retry,
        Err(_) => CopySave::Retire,
    }
}

struct Lease {
    state:AtomicU8, until:Instant, input:Option<(Input,InputStamp)>,
    // Only the already-qualified native endpoint (if this private document
    // had one). No device polling/initialization from the worker.
    native:Option<serde_json::Value>,
}
impl Lease {
    fn new(input:Option<(Input,InputStamp)>,native:Option<serde_json::Value>)->Self{
        Self{state:AtomicU8::new(HOLD),until:Instant::now()+LIMIT,input,native}
    }
    fn hold(&self){let _=self.state.compare_exchange(OPEN,HOLD,Ordering::AcqRel,Ordering::Acquire);}
    fn allow(&self){let _=self.state.compare_exchange(HOLD,OPEN,Ordering::AcqRel,Ordering::Acquire);}
    fn retire(&self){self.state.store(RETIRED,Ordering::Release);}
    fn current(&self)->bool{
        self.state.load(Ordering::Acquire)==OPEN && Instant::now()<self.until
            && self.input.as_ref().is_none_or(|(input,stamp)|input.accepts(*stamp))
            && self.native.as_ref().is_none_or(client::ActionSetSummary::private_action_native_current)
            && self.state.load(Ordering::Acquire)==OPEN
    }
}

struct Witness {
    lease:Weak<Lease>, authorize:mpsc::SyncSender<()>, viewport:egui::ViewportId,
    origin_frame:u64, origin_proven:bool, frame:u64, pass:u64,
}
thread_local!{static ACTIVE:RefCell<Option<Witness>>=const{RefCell::new(None)};}
fn install(ctx:&egui::Context){
    if ctx.data_mut(|d|std::mem::replace(d.get_temp_mut_or_default::<bool>(
        Id::new("w52-private-action-save-hooks")),true)){return;}
    ctx.on_begin_pass("w52-private-action-save-hold",Arc::new(|ui|ACTIVE.with(|slot|{
        if let Some(w)=slot.borrow().as_ref().filter(|w|w.viewport==ui.ctx().viewport_id())
            && let Some(lease)=w.lease.upgrade(){lease.hold();}
    })));
    ctx.on_end_pass("w52-private-action-save-authorize",Arc::new(|ui|ACTIVE.with(|slot|{
        let ctx=ui.ctx();let mut slot=slot.borrow_mut();
        let Some(w)=slot.as_ref().filter(|w|w.viewport==ctx.viewport_id())else{return;};
        let Some(lease)=w.lease.upgrade()else{slot.take();return;};
        if ctx.will_discard(){
            // The originating confirmation must itself have been retained.
            if w.origin_frame==ctx.cumulative_frame_nr(){lease.retire();slot.take();}
            return;
        }
        if w.frame!=ctx.cumulative_frame_nr() || w.pass!=ctx.cumulative_pass_nr(){
            lease.retire();slot.take();return;
        }
        // Do not release on the origin end hook alone; a later hook may
        // discard it. UI observes the actual completed frame/pass counters
        // at the next visit before any worker may touch storage.
        if w.origin_proven{
            lease.allow();
            if lease.current(){let _=w.authorize.try_send(());}
        }
    })));
}

#[derive(Clone)]
struct Request {
    proof:DisplayKey, source:ActionSetContext, op:PrivateSetOperation, draft:String,
    startup:Option<String>,
}
impl Request {
    fn author_readback_matches(planned:&LayoutDocument,planned_key:&str,
        readback:&ActionSetContext,revision:u64,digest:&str,key:&str)->bool {
        readback.document==*planned && readback.revision==revision && readback.digest==digest && planned_key==key
    }
    fn author_plan(&self,author:&action_set_editor::Operation,source:&ActionSetContext)
        ->Result<(LayoutDocument,String),&'static str>{
        let mut doc=source.document.clone();
        let key=author.edit(&mut doc,&self.draft)?;
        Ok((doc,key))
    }
    fn author_success(&self,readback:&ActionSetContext,key:String)->PrivateSetResult {
        if let PrivateSetOperation::Author(action_set_editor::Operation::AddLayer{parent})=&self.op {
            PrivateSetResult::LayerAdded(AddedLayerReceipt{parent:parent.clone(),key,revision:readback.revision,
                digest:readback.digest.clone(),identity:readback.scope.clone()})
        } else { PrivateSetResult::AuthorSaved }
    }
    fn capture(edit:&PrivateSetEdit)->Self{
        Self{proof:edit.proof.clone(),source:edit.source.clone(),op:edit.op.clone(),
            draft:edit.draft.clone(),startup:edit.startup_choice.clone()}
    }
    fn read(&self, revision:u64)->Option<ActionSetContext>{
        let p=&self.proof;
        if !client::ActionSetSummary::private_action_selection_current(
            p.visit.owner,p.actor_login,p.visit.game,revision,&p.choice){return None;}
        let install=p.copy.as_ref().map(|copy|copy.path.as_path()).unwrap_or(Path::new(""));
        let (document,sets,digest)=client::ActionSetSummary::selected_display_scoped(
            &p.choice,&p.root,p.visit.owner,p.actor_login,p.visit.game,install).ok()??;
        if !client::ActionSetSummary::private_action_selection_current(
            p.visit.owner,p.actor_login,p.visit.game,revision,&p.choice){return None;}
        let mut out=self.source.clone();
        out.document=document;out.sets=sets;out.scope["layout_sha256"]=serde_json::json!(&digest);
        out.digest=digest;out.revision=revision;out.preferences=client::preferences_revision();
        Some(out)
    }
    fn selection_current(&self,revision:u64,lease:&Lease)->bool{
        lease.current() && client::ActionSetSummary::private_action_selection_current(
            self.proof.visit.owner,self.proof.actor_login,self.proof.visit.game,revision,&self.proof.choice)
    }
    fn commit(&self,lease:&Lease)->Result<(u64,String,String),String>{
        use client::ActionSetSummary as A;
        let p=&self.proof;
        let scope=(p.visit.owner,p.actor_login,p.visit.game,self.source.revision,self.source.preferences);
        let choice=&self.source.choice;let digest=&self.source.digest;let live=||lease.current();
        match &self.op{
            PrivateSetOperation::Add=>A::guarded_private_set_title(scope,choice,digest,None,&self.draft,live),
            PrivateSetOperation::Rename(key)=>A::guarded_private_set_title(scope,choice,digest,Some(key),&self.draft,live),
            PrivateSetOperation::LegacyStartup=>A::guarded_private_startup(scope,choice,digest,self.startup.as_deref(),live),
            PrivateSetOperation::Author(author)=>match author{
                action_set_editor::Operation::CopyBase{parent}=>
                    A::guarded_private_set_copy(scope,choice,digest,parent,&self.draft,||live()
                        && controller_config_store().try_lock().ok().is_some_and(|store|
                            action_set_editor::copy_allowed(&self.source,&store.get(p.visit.game),parent))),
                action_set_editor::Operation::AddLayer{..} => Err("add requires scoped binding plan".into()),
                action_set_editor::Operation::RenameLayer{parent,key}=>
                    A::guarded_private_layer(scope,choice,digest,parent,Some(key),Some(&self.draft),live),
                action_set_editor::Operation::DeleteLayer{..} => Err("delete requires scoped binding plan".into()),
                action_set_editor::Operation::Ordinary{parent,layer,control}=>{
                    // The original pure author validator below binds the exact
                    // existing accepted output vocabulary before this parse.
                    let output=if self.draft.is_empty(){None}else{Some(client::Output::parse(&self.draft)
                        .ok_or("unsupported ordinary choice")?)};
                    A::guarded_private_ordinary(scope,choice,digest,parent,layer.as_deref(),*control,output.as_ref(),live)
                }
            }
        }
    }
}

pub(super) struct Receipt { pub result:PrivateSetResult, pub revision:Option<u64> }
impl Receipt {
    fn rejected()->Self{Self{result:PrivateSetResult::Rejected,revision:None}}
    fn unconfirmed(revision:u64)->Self{Self{result:PrivateSetResult::Unconfirmed,revision:Some(revision)}}
}
fn snapshot_config()->Option<GameControllerConfigStore>{
    controller_config_store().try_lock().ok().map(|store|store.clone())
}
fn save_native_groups(app:AppId, expected:&GameControllerConfig, groups:Vec<NativeBindingGroup>,
    current:impl Fn()->bool)->bool{
    let Ok(mut store)=controller_config_store().try_lock()else{return false;};
    if !current() || store.get(app)!=*expected{return false;}
    let mut cfg=expected.clone();cfg.native_bindings=groups;
    if !store.games.contains_key(&app){
        if cfg.native_bindings.is_empty(){return true;}
        cfg.action_set_only=true;
    }
    let mut next=store.clone();
    if !next.set(app,cfg){return false;}
    let path=controller_config_path();
    if commit_controller_config_guarded_at(&path,&store,&next,&current).is_err(){return false;}
    if !NativeBindingGroup::readback(&path,app,&next.games[&app].native_bindings){
        // Restore only our exact write, never overwrite another writer.
        let _=commit_controller_config_at(&path,&next,&store);return false;
    }
    *store=next;true
}
// Rename is not a selection action. Rebind the proven old key to the new
// document, preserving any independent active selection (e.g. another pad).
// Compare all three selection fields under the store lock before projecting.
fn rename_selection_rebind(
    source: &ActionSetContext, observed: &ActionSetContext,
    before: &GameControllerConfig, now: &GameControllerConfig,
) -> Option<(GameControllerConfig, usize, bool)> {
    if now.active_action_set != before.active_action_set
        || now.action_set_scope != before.action_set_scope
        || now.action_set_history != before.action_set_history {
        return None;
    }
    let old_index = source.selected(before)?;
    let old = source.identity(old_index)?;
    let key = &source.sets.get(old_index)?.name;
    let index = observed.sets.iter().position(|set| &set.name == key)?;
    let identity = observed.identity(index)?; // requires a unique, selectable base key
    let mut next = now.clone();
    let refresh_active = now.action_set_scope.as_ref() == Some(&old);
    if refresh_active {
        if now.active_action_set != old_index { return None; }
        next.active_action_set = index;
        next.action_set_scope = Some(identity.clone());
    }
    let in_history = now.action_set_history.contains(&old);
    next.action_set_history.retain(|saved| {
        if saved == &old { return false; }
        let mut base = saved.clone();
        if let Some(fields) = base.as_object_mut() { fields.remove("set"); fields.remove("index"); }
        base != observed.scope
    });
    if in_history { next.action_set_history.push(identity); }
    (observed.selected(&next) == Some(index)).then_some((next, index, refresh_active))
}

fn rebind_rename_selection(request:&Request, source:&ActionSetContext, observed:&ActionSetContext,
    before:&GameControllerConfig, lease:&Lease)->bool {
    let app=request.proof.visit.game;
    let current=||request.selection_current(observed.revision,lease)
        && client::preferences_revision()==observed.preferences;
    let Some(readback)=request.read(observed.revision)else{return false;};
    if !private_set_same_source(observed,&readback) || !current(){return false;}
    let path=controller_config_path();
    let Ok(mut store)=controller_config_store().try_lock()else{return false;};
    let Some((cfg,index,refresh_active))=rename_selection_rebind(source,&readback,before,&store.get(app))
        else{return false;};
    let Some(identity)=readback.identity(index)else{return false;};
    let mut next=store.clone();
    if !next.set(app,cfg) || commit_controller_config_guarded_at(&path,&store,&next,&current).is_err(){return false;}
    if load_controller_config_from_path(&path)!=next
        || (refresh_active && !client::ActionSetSummary::runtime_selection_readback(&path,app,&identity,index)){
        return false;
    }
    *store=next;true
}

// Authoring a layer title is not activation. Preserve an independently
// selected endpoint and only refresh this document's proven selection.
// The other author operations retain their established selection behavior.
fn finish_author_selection(op:&PrivateSetOperation,
    rebind:impl FnOnce()->bool, select:impl FnOnce()->bool)->bool {
    match op {
        PrivateSetOperation::Author(action_set_editor::Operation::RenameLayer{..}) => rebind(),
        _ => select(),
    }
}

fn save_selection(request:&Request, observed:&ActionSetContext, index:usize,lease:&Lease)->bool{
    let app=request.proof.visit.game;
    let current=||request.selection_current(observed.revision,lease)
        && client::preferences_revision()==observed.preferences;
    let Some(identity)=observed.identity(index)else{return false;};
    let Some(readback)=request.read(observed.revision)else{return false;};
    if !private_set_same_source(observed,&readback) || readback.identity(index).as_ref()!=Some(&identity)
        || !current(){return false;}
    let path=controller_config_path();
    let Ok(mut store)=controller_config_store().try_lock()else{return false;};
    let mut next=store.clone();let mut cfg=next.get(app);
    if !next.games.contains_key(&app){cfg.action_set_only=true;}
    cfg.active_action_set=index;
    cfg.action_set_history.retain(|old|{
        let mut base=old.clone();
        if let Some(fields)=base.as_object_mut(){fields.remove("set");fields.remove("index");}
        base!=observed.scope
    });
    if cfg.action_set_history.len()>=128{return false;}
    cfg.action_set_history.push(identity.clone());cfg.action_set_scope=Some(identity.clone());
    if !next.set(app,cfg) || commit_controller_config_guarded_at(&path,&store,&next,&current).is_err(){return false;}
    if load_controller_config_from_path(&path)!=next
        || !client::ActionSetSummary::runtime_selection_readback(&path,app,&identity,index){return false;}
    *store=next;true
}

// The display parser resolves group definitions in document order. Verify
// the new named row really exposes the copied bindings, before any write and
// again on the independent reread (including the display's global limits).
fn copy_projection_matches(sets:&[client::ActionSetSummary],parent:&str,key:&str,title:&str)->bool{
    let only=|name:&str|{
        let mut all=sets.iter().filter(|row|row.name==name);
        let row=all.next()?;
        (!row.is_layer && all.next().is_none()).then_some(row)
    };
    parent!=key && only(parent).zip(only(key)).is_some_and(|(source,copy)|
        copy.title==title && source.bindings==copy.bindings)
}


fn edit_layer_membership(request: &Request, source: &ActionSetContext, parent: &str, remove: Option<&str>,
    before: Option<&GameControllerConfig>, lease: &Lease) -> Receipt {
    use sha2::{Digest, Sha256};
    let blocked = || Receipt { result: PrivateSetResult::BindingsUnverified, revision: None };
    let Some(before) = before else { return blocked(); };
    let app = request.proof.visit.game;
    let path = controller_config_path();
    // Keep the selected set and all other native writers stable across the
    // VDF publication and the independent config CAS. Never select a fallback.
    let Ok(mut store) = controller_config_store().try_lock() else { return blocked(); };
    if store.get(app) != *before || read_controller_config_strict(&path).ok().as_ref() != Some(&*store) {
        return blocked();
    }
    if !before.native_bindings.is_empty() && !NativeBindingGroup::readback(&path,app,&before.native_bindings) { return blocked(); }
    let mut planned = source.clone();
    let added_title = remove.is_none().then_some(request.draft.as_str());
    let key = match remove {
        Some(key) => {
            if planned.document.remove_authored_layer(parent,key).is_err() { return Receipt::rejected(); }
            key.to_owned()
        }
        None => match planned.document.add_authored_layer(parent,&request.draft) {
            Ok(key) => key, Err(_) => return Receipt::rejected(),
        },
    };
    let text = planned.document.write();
    planned.digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    planned.scope["layout_sha256"] = planned.digest.clone().into();
    planned.sets = client::parse_vdf_summary(&text).1;
    let Ok(groups) = client::ActionSetSummary::layer_membership_native_groups(app, parent, &key, added_title,
        &source.document, &planned.document, &source.scope, &planned.scope, &before.native_bindings)
        else { return blocked(); };
    let selected = source.selected(before);
    let mut cfg = if selected.is_some() {
        let Some((rebased, _, _)) = rename_selection_rebind(source, &planned, before, before)
            else { return blocked(); };
        rebased
    } else {
        // An unresolved saved selection for this document is not an empty
        // selection. Nor may an unqualified selected set receive a new bank.
        if groups != before.native_bindings || before.action_set_scope.iter()
            .chain(before.action_set_history.iter()).any(|s| ["account","game","choice","layout_sha256"]
                .iter().all(|k| s.get(*k) == source.scope.get(*k))) { return blocked(); }
        before.clone()
    };
    cfg.native_bindings = groups;
    let mut next = store.clone();
    if cfg != *before && !next.set(app, cfg.clone()) { return blocked(); }
    if !request.selection_current(source.revision, lease) { return Receipt::rejected(); }
    let p = &request.proof;
    let live = || lease.current() && read_controller_config_strict(&path).ok().as_ref() == Some(&*store);
    let Ok((revision,digest,changed_key)) = client::ActionSetSummary::guarded_private_layer(
        (p.visit.owner,p.actor_login,app,source.revision,source.preferences), &source.choice, &source.digest,
        parent, remove, added_title, live) else { return blocked(); };
    let unconfirmed = || Receipt::unconfirmed(revision);
    let Some(readback) = request.read(revision) else { return unconfirmed(); };
    if changed_key != key || digest != planned.digest || readback.digest != digest || readback.document != planned.document
        || readback.scope != planned.scope || readback.sets != planned.sets { return unconfirmed(); }
    let post = || request.selection_current(revision,lease) && client::preferences_revision() == readback.preferences;
    if !post() || (next != *store && commit_controller_config_guarded_at(&path,&store,&next,&post).is_err())
        || read_controller_config_strict(&path).ok().as_ref() != Some(&next)
        || (!cfg.native_bindings.is_empty() && !NativeBindingGroup::readback(&path,app,&cfg.native_bindings)) { return unconfirmed(); }
    if let Some(index) = selected {
        let Some(new_index) = readback.selected(&cfg) else { return unconfirmed(); };
        let Some(identity) = readback.identity(new_index) else { return unconfirmed(); };
        if source.sets[index].name != readback.sets[new_index].name
            || (before.action_set_scope == source.identity(index) &&
                !client::ActionSetSummary::runtime_selection_readback(&path,app,&identity,new_index)) { return unconfirmed(); }
    }
    *store = next;
    if !post() { return unconfirmed(); }
    Receipt { result: request.author_success(&readback,key), revision: Some(revision) }
}

fn work(request:&Request,lease:&Lease,layer_config:Option<&GameControllerConfig>)->Receipt{
    let scope=request.proof.visit;
    if !lease.current(){return Receipt::rejected();}
    let Some(current)=request.read(request.source.revision)else{return Receipt::rejected();};
    if !private_set_same_source(&current,&request.source){return Receipt::rejected();}
    if request.op==PrivateSetOperation::LegacyStartup{
        if !private_startup_valid(&current,request.startup.as_deref()){return Receipt::rejected();}
        let Ok((revision,digest,_))=request.commit(lease)else{return Receipt::rejected();};
        let Some(readback)=request.read(revision)else{return Receipt::unconfirmed(revision);};
        return if request.selection_current(revision,lease)
            && private_startup_receipt(&readback,revision,&digest,request.startup.as_deref()){
            Receipt{result:PrivateSetResult::StartupSaved,revision:Some(revision)}
        }else{Receipt::unconfirmed(revision)};
    }
    if !private_set_draft_valid(&current,&request.op,&request.draft){return Receipt::rejected();}
    if let PrivateSetOperation::Author(action_set_editor::Operation::DeleteLayer{parent,key}) = &request.op {
        return edit_layer_membership(request, &current, parent, Some(key), layer_config, lease);
    }
    if let PrivateSetOperation::Author(action_set_editor::Operation::AddLayer{parent}) = &request.op {
        return edit_layer_membership(request, &current, parent, None, layer_config, lease);
    }
    if let PrivateSetOperation::Author(action_set_editor::Operation::CopyBase{parent})=&request.op {
        let Some(store)=snapshot_config() else{return Receipt::rejected();};
        if read_controller_config_strict(&controller_config_path()).ok().as_ref()!=Some(&store)
            || !action_set_editor::copy_allowed(&current,&store.get(scope.game),parent){return Receipt::rejected();}
    }
    let author_before=if matches!(&request.op,PrivateSetOperation::Author(_)){
        let Some(store)=snapshot_config()else{return Receipt::rejected();};Some(store.get(scope.game))
    }else{None};
    let author_selected=author_before.as_ref().and_then(|cfg|current.selected(cfg))
        .and_then(|i|current.sets.get(i)).map(|set|set.name.clone());
    if let PrivateSetOperation::Author(action_set_editor::Operation::CopyBase{parent})=&request.op
        && author_selected.as_deref()!=Some(parent.as_str()){return Receipt::rejected();}
    let author_plan=if let PrivateSetOperation::Author(author)=&request.op{
        let Ok((draft,key))=request.author_plan(author,&current)else{return Receipt::rejected();};
        if let action_set_editor::Operation::CopyBase{parent}=author {
            let (_,sets)=client::parse_vdf_summary(&draft.write());
            if !copy_projection_matches(&sets,parent,&key,&request.draft){return Receipt::rejected();}
        }
        Some((draft,key))
    }else{None};
    let rename_key=match &request.op{
        PrivateSetOperation::Rename(key)=>Some(key.as_str()),
        PrivateSetOperation::Author(author)=>author.rename_key(),_=>None,
    };
    let title_handoff=if let Some(key)=rename_key{
        use sha2::{Digest,Sha256};
        let draft=if let Some((draft,_))=&author_plan{draft.clone()}else{
            let mut draft=current.document.clone();
            if draft.rename_action_set(key,&request.draft).is_err(){return Receipt::rejected();}
            draft
        };
        let mut prospective=current.scope.clone();
        prospective["layout_sha256"]=format!("{:x}",Sha256::digest(draft.write().as_bytes())).into();
        let Some(store)=snapshot_config()else{return Receipt::rejected();};
        let path=controller_config_path();
        if read_controller_config_strict(&path).ok().as_ref()!=Some(&store){return Receipt::rejected();}
        let cfg=store.get(scope.game);
        if !cfg.native_bindings.is_empty() && !NativeBindingGroup::readback(&path,scope.game,&cfg.native_bindings){
            return Receipt::rejected();
        }
        let Ok(groups)=client::ActionSetSummary::title_rename_native_groups(scope.game,key,&request.draft,
            &current.document,&draft,&current.scope,&prospective,&cfg.native_bindings)else{return Receipt::rejected();};
        Some((cfg,draft,prospective,groups))
    }else{None};
    if !request.selection_current(current.revision,lease){return Receipt::rejected();}
    let Ok((revision,digest,key))=request.commit(lease)else{return Receipt::rejected();};
    let unconfirmed=||Receipt::unconfirmed(revision);
    if rename_key.is_some_and(|expected|expected!=key.as_str())
        || !request.selection_current(revision,lease){return unconfirmed();}
    let Some(readback)=request.read(revision)else{return unconfirmed();};
    let post=||request.selection_current(revision,lease)
        && client::preferences_revision()==readback.preferences;
    let base_index=if let Some((draft,planned_key))=author_plan{
        if !Request::author_readback_matches(&draft,&planned_key,&readback,revision,&digest,&key){
            return unconfirmed();
        }
        if let PrivateSetOperation::Author(action_set_editor::Operation::CopyBase{parent})=&request.op
            && (private_set_receipt_index(&readback,revision,&digest,&key,&request.draft).is_none()
                || !copy_projection_matches(&readback.sets,parent,&key,&request.draft)){return unconfirmed();}
        None
    }else{
        let Some(index)=private_set_receipt_index(&readback,revision,&digest,&key,&request.draft)else{return unconfirmed();};
        Some(index)
    };
    if !post(){return unconfirmed();}
    let mut rename_selected = false;
    if let Some((before,draft,prospective,groups))=title_handoff{
        let Some(renamed)=rename_key else{return unconfirmed();};
        if readback.document!=draft || readback.scope!=prospective
            || client::ActionSetSummary::title_rename_native_groups(scope.game,renamed,&request.draft,
                &current.document,&readback.document,&current.scope,&readback.scope,&before.native_bindings).ok().as_ref()!=Some(&groups)
            || !post(){return unconfirmed();}
        if groups!=before.native_bindings && !save_native_groups(scope.game,&before,groups,&post){return unconfirmed();}
        if matches!(&request.op,PrivateSetOperation::Rename(_)) {
            rename_selected = rebind_rename_selection(request,&current,&readback,&before,lease);
        }
    }
    let result=if let Some(index)=base_index{
        let selected = match &request.op {
            PrivateSetOperation::Rename(_) => rename_selected,
            _ => post() && save_selection(request,&readback,index,lease),
        };
        PrivateSetResult::Saved{key,selected}
    }else{
        if let Some(name)=author_selected{
            let Some(before)=author_before else{return unconfirmed();};
            let Some(store)=snapshot_config()else{return unconfirmed();};
            let now=store.get(scope.game);
            if now.action_set_scope!=before.action_set_scope || now.action_set_history!=before.action_set_history
                || now.active_action_set!=before.active_action_set{return unconfirmed();}
            let mut indices=readback.sets.iter().enumerate().filter(|(i,s)|s.name==name&&readback.selectable(*i));
            let Some((index,_))=indices.next()else{return unconfirmed();};
            if indices.next().is_some() || !post() || !finish_author_selection(&request.op,
                || rebind_rename_selection(request,&current,&readback,&before,lease),
                || save_selection(request,&readback,index,lease)) {return unconfirmed();}
        }
        // All confirmations (including the stable plan key and independent
        // document reread) passed. No title/index reconstruction on return.
        request.author_success(&readback,key)
    };
    if !post(){return unconfirmed();}
    Receipt{result,revision:Some(revision)}
}

pub(super) struct ReceiptOwner {
    visit: Arc<()>,
    draft: String,
    op: PrivateSetOperation,
    startup: Option<String>,
    field: Id,
}
impl ReceiptOwner {
    pub(super) fn capture(edit: &PrivateSetEdit) -> Self {
        Self {
            visit: edit.save_owner.clone(), draft: edit.draft.clone(), op: edit.op.clone(),
            startup: edit.startup_choice.clone(), field: edit.field,
        }
    }
    pub(super) fn matches(&self, edit: &PrivateSetEdit) -> bool {
        Arc::ptr_eq(&self.visit, &edit.save_owner) && self.draft == edit.draft
            && self.op == edit.op && self.startup == edit.startup_choice && self.field == edit.field
    }
}

struct Gate {
    lease: Arc<Lease>, authorize: mpsc::SyncSender<()>, viewport: egui::ViewportId,
    origin_frame: u64, origin_pass: u64, origin_proven: Cell<bool>,
}

impl Drop for Gate {
    fn drop(&mut self){
        self.lease.retire();
        let _=ACTIVE.try_with(|slot|{
            if let Ok(mut slot)=slot.try_borrow_mut()
                && slot.as_ref().and_then(|w|w.lease.upgrade()).is_some_and(|lease|Arc::ptr_eq(&lease,&self.lease)){
                slot.take();
            }
        });
    }
}
impl Gate {
    fn new(ctx: &egui::Context, lease: Arc<Lease>, authorize: mpsc::SyncSender<()>) -> Self {
        let gate = Self {
            lease, authorize, viewport: ctx.viewport_id(), origin_frame: ctx.cumulative_frame_nr(),
            origin_pass: ctx.cumulative_pass_nr(), origin_proven: Cell::new(false),
        };
        gate.observe(ctx);
        gate
    }

    fn retired(&self) -> bool {
        Instant::now() >= self.lease.until || self.lease.state.load(Ordering::Acquire) == RETIRED
    }
}

pub(super) struct Pending {
    gate: Gate,
    reply: mpsc::Receiver<Receipt>,
    proof: DisplayKey,
    owner: ReceiptOwner,
    epoch: u64,
    roster: Option<EditorDeviceRoster>,
}
impl Pending {
    pub(super) fn begin(edit:&PrivateSetEdit,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,
        endpoint:Option<&NativeEndpoint>,epoch:u64,roster:Option<&EditorDeviceRoster>,
        input:Option<&Input>,wake:Option<InputStamp>)->Option<Self>{
        if !private_set_surface(bp,ui,f,scope) || ui.ctx().current_pass_index()!=0 || ui.ctx().will_discard()
            || display_key(bp,f,scope,saved,endpoint).as_ref()!=Some(&edit.proof)
            || !(if edit.op==PrivateSetOperation::LegacyStartup{private_startup_valid(&edit.source,edit.startup_choice.as_deref())}
                else{private_set_draft_valid(&edit.source,&edit.op,&edit.draft)}){return None;}
        let worker=Worker::acquire()?;
        let input_pair=match(input,wake){(Some(input),Some(stamp))=>Some((input.clone(),stamp)),(None,None)=>None,_=>return None};
        let request=Request::capture(edit);
        let layer_config = if matches!(&edit.op, PrivateSetOperation::Author(action_set_editor::Operation::DeleteLayer{..} | action_set_editor::Operation::AddLayer{..})) {
            controller_config_store().try_lock().ok().map(|store| store.get(scope.game))
        } else { None };
        // Same-count device generation changes are as significant as a
        // different visible endpoint; keep the existing editor roster proof.
        let roster=roster.cloned();
        if editor_input_roster(&client::poll_controllers())!=roster{return None;}
        // The real existing scoped_native_editor_scope produced this
        // complete JSON. With no installation/qualified native scope there
        // is no native write authorization to borrow for a private title.
        let native=edit.source.scope.get("device").filter(|device|
            edit.proof.endpoint.is_some() && device.get("generation").is_some()).cloned();
        let lease=Arc::new(Lease::new(input_pair,native));
        let (tx,rx)=mpsc::sync_channel(1);
        // All cloning/allocation/worker admission happened before the watch
        // read lock. The only protected operation is this bounded try_send.
        let accepted=match(input,wake){
            (Some(source),Some(stamp))=>source.if_current(stamp,||tx.try_send(request).is_ok()).unwrap_or(false),
            (None,None)=>tx.try_send(request).is_ok(),_=>false,
        };
        if !accepted{return None;}
        let (send,reply)=mpsc::sync_channel(1);let (authorize,gate)=mpsc::sync_channel(1);
        let check=lease.clone();
        // App already uses shutdown_timeout(2s). One process-wide job; no
        // join, new unbounded queue, or egui Context on the worker.
        let _worker=f.app._rt.spawn_blocking(move||{
            let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
                let Ok(request)=rx.try_recv()else{return Receipt::rejected();};
                if gate.recv_timeout(check.until.saturating_duration_since(Instant::now())).is_err()
                    || !check.current(){return Receipt::rejected();}
                work(&request,&check,layer_config.as_ref())
            })).unwrap_or(Receipt{result:PrivateSetResult::Unconfirmed,revision:None});
            let _=send.try_send(result);drop(worker);
        });
        let gate = Gate::new(ui.ctx(), lease, authorize);
        Some(Self { gate, reply, proof: edit.proof.clone(), owner: ReceiptOwner::capture(edit), epoch, roster })
    }
}
impl Gate {
    fn observe(&self,ctx:&egui::Context){
        install(ctx);
        if !self.origin_proven.get() && ctx.cumulative_frame_nr()!=self.origin_frame{
            if self.origin_frame.checked_add(1)==Some(ctx.cumulative_frame_nr())
                && self.origin_pass.checked_add(1)==Some(ctx.cumulative_pass_nr())
                && ctx.current_pass_index()==0{
                self.origin_proven.set(true);
            }else{self.lease.retire();}
        }
        ACTIVE.with(|slot|{
            let mut slot=slot.borrow_mut();
            if let Some(previous)=slot.as_ref().and_then(|v|v.lease.upgrade())
                && !Arc::ptr_eq(&previous,&self.lease){previous.retire();}
            *slot=Some(Witness{lease:Arc::downgrade(&self.lease),authorize:self.authorize.clone(),
                viewport:self.viewport,origin_frame:self.origin_frame,origin_proven:self.origin_proven.get(),
                frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr()});
        });
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}
impl Pending {
    pub(super) fn owns_editor(&self, picker: &Picker) -> bool {
        picker.view == View::PrivateActionSetEdit && picker.private_set_edit.as_ref()
            .is_some_and(|edit| self.owner.matches(edit) && self.proof == edit.proof
                && edit.confirm_after == self.gate.origin_frame)
    }
    pub(super) fn current(&self,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,picker:&Picker)->bool{
        let p=&self.proof;
        if picker.epoch!=self.epoch || ui.ctx().viewport_id()!=self.gate.viewport || scope!=p.visit
            || !private_set_surface(bp,ui,f,scope) || f.app.state.launch_epoch!=p.actor_login
            || f.app.qam_identity_epochs().0!=p.ui_login || f.app.local.steam_root!=p.root
            || super::super::controller_view::selected_installation(bp,f,scope.game)!=p.copy
            || picker.native_endpoint!=p.selected{return false;}
        let snap=client::poll_controllers();
        snap.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>().as_ref()==Some(&p.roster)
            && editor_input_roster(&snap)==self.roster
            && selected_endpoint(&snap,picker.native_endpoint.as_ref())==p.endpoint
            && self.gate.lease.input.as_ref().is_none_or(|(input,stamp)|input.accepts(*stamp))
    }
    pub(super) fn poll(&self,ctx:&egui::Context)->Option<Receipt>{
        if self.gate.retired() {
            self.gate.lease.retire();return Some(Receipt{result:PrivateSetResult::Unconfirmed,revision:None});
        }
        self.gate.observe(ctx);
        match self.reply.try_recv(){
            Ok(receipt)=>Some(receipt),Err(mpsc::TryRecvError::Empty)=>None,
            Err(mpsc::TryRecvError::Disconnected)=>Some(Receipt{result:PrivateSetResult::Unconfirmed,revision:None}),
        }
    }
    pub(super) fn receipt_current(&self,receipt:&Receipt)->bool{
        receipt.revision.is_some_and(|revision|client::ActionSetSummary::private_action_selection_current(
            self.proof.visit.owner,self.proof.actor_login,self.proof.visit.game,revision,&self.proof.choice))
    }
}

/// The chosen set (or layer) comes only from the parsed personal/community
/// document. Native actions may be shown but cannot be edited from this view.
pub(super) fn selected_review_lines(preview: &Preview, selected: usize) -> Vec<String> {
    let Some(set) = selected.checked_sub(1).and_then(|i|preview.action_sets.get(i)) else {return Vec::new()};
    let title = summary_caption(if set.title.is_empty() {&set.name} else {&set.title});
    let mut rows = vec![format!("{} · {}", if set.is_layer {t!("Layer")} else {t!("Action Set")},title)];
    for (group,input,actions) in &set.bindings {
        rows.push(format!("{} · {} → {}",summary_caption(group),summary_caption(input),
            summary_commands(actions.iter().map(|action|summary_caption(action)).collect())));
    }
    rows
}

pub(super) fn paint_selected_review(preview: &Preview, selected: usize, bp: &mut BigPicture,
    ui: &Ui, f: &Frame, y: &mut f32, key: Id) {
    let left=f.view.left()+f.pad;
    let width=(f.view.width()-2.0*f.pad).max(1.0);
    for (i,line) in selected_review_lines(preview,selected).into_iter().enumerate() {
        let top=*y;
        let p=ui.painter().with_clip_rect(f.view.intersect(ui.clip_rect()));
        let ink=paint::wrapped(&p,pos2(left+8.0*f.s,top+4.0*f.s),&line,w::font(18.0*f.s),
            f.t.text_dim,(width-16.0*f.s).max(1.0),usize::MAX);
        let row=Rect::from_min_size(pos2(left,top),vec2(width,ink.bottom()-top+6.0*f.s));
        let hit=bp.focus.item(ui,key.with((selected,i)),row,f.view.intersect(ui.clip_rect()),Place::Page);
        if hit.focused {bp.focus.ring_around_clipped(row,4.0*f.s,f.view.intersect(ui.clip_rect()));}
        *y=row.bottom()+6.0*f.s;
    }
}

#[derive(Clone, PartialEq)]
pub(super) enum TemplateCopySource {
    Official(ControllerTemplateId),
    Community(Item, LayoutDocument),
}

impl TemplateCopySource {
    fn capture(picker: &Picker, f: &Frame, visit: Visit) -> Option<Self> {
        match picker.view {
            View::TemplatePreview(template) if snapshot_template_supported(template) =>
                Some(Self::Official(template)),
            View::CachedCommunity if picker.community_action_current(visit, f) => {
                let (item, preview) = picker.cached_community_preview(visit, catalog_login(f))?;
                let proof = picker.personal_proof.as_ref()?;
                let device_kind = proof.document.mappings().str("controller_type")?;
                if preview.document.mappings().str("controller_type") != Some(device_kind) {
                    return None;
                }
                Some(Self::Community(item.clone(), preview.document.clone()))
            }
            _ => None,
        }
    }

    fn matches_preview(&self, picker: &Picker, f: &Frame, visit: Visit) -> bool {
        match self {
            Self::Official(template) => picker.view == View::TemplatePreview(*template),
            Self::Community(expected, reviewed) => picker.community_action_current(visit, f)
                && picker.cached_community_preview(visit, catalog_login(f)).is_some_and(|(item, preview)|
                    item == expected && community_browse::personal_copy_review_matches(
                        &expected.choice, reviewed, &item.choice, Some(&preview.document))),
        }
    }

    fn managed_current(&self, proof: &PersonalProof) -> bool {
        match self {
            Self::Official(template) => snapshot_template_supported(*template),
            Self::Community(item, reviewed) => {
                let actual = client::binding_document(&item.choice, &proof.root,
                    model::account_id(proof.visit.owner), proof.visit.game);
                community_browse::personal_copy_review_matches(
                    &item.choice, reviewed, &item.choice, actual.as_ref())
                    && actual.as_ref().is_some_and(|doc|
                        item.matches_header(doc.title(), doc.mappings().str("controller_type")))
            }
        }
    }

    fn provenance(&self) -> String {
        match self {
            Self::Official(template) => format!("{} · {}", t!("Templates"), i18n::tr(template.name_en())),
            Self::Community(item, doc) => {
                let title = doc.title().map(summary_caption).unwrap_or_default();
                let key = match &item.choice { BindingChoice::Community(id) => id.to_string(), _ => String::new() };
                format!("{} · {} · #{}", t!("Cached community layout (read-only)"), title, key)
            }
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Official(template) => template.name_en().to_owned(),
            Self::Community(_, doc) => doc.title().unwrap_or_default().to_owned(),
        }
    }

    fn payload(self, proof: &PersonalProof) -> (PersonalOrigin, PersonalContent) {
        match self {
            Self::Official(template) => (proof.origin(),
                PersonalContent::Preview(GameControllerLayout::for_personal_template(&proof.scope, template))),
            Self::Community(item, doc) => {
                let raw = doc.write();
                (PersonalOrigin { choice: item.choice, revision: proof.revision, document: raw.clone() },
                    PersonalContent::Document(raw))
            }
        }
    }

    fn can_overwrite(&self, target: &PersonalTemplate) -> bool {
        matches!((self, &target.content),
            (Self::Official(_), PersonalContent::Preview(_)) |
            (Self::Community(..), PersonalContent::Document(_)))
    }

    fn overwrite_payload(self, proof: &PersonalProof, title: &str) -> Option<(PersonalOrigin, PersonalContent)> {
        if !templates::personal_template_name_valid(title) {
            return None;
        }
        match self {
            Self::Official(template) => (title == template.name_en()).then(|| (
                proof.origin(),
                PersonalContent::Preview(GameControllerLayout::for_personal_template(&proof.scope, template)),
            )),
            Self::Community(item, mut doc) => {
                if !matches!(&item.choice, BindingChoice::Community(id) if *id != 0) {
                    return None;
                }
                let raw = doc.write();
                doc.set_title(title);
                if doc.title() != Some(title) {
                    return None;
                }
                Some((
                    PersonalOrigin { choice: item.choice, revision: proof.revision, document: raw },
                    PersonalContent::Document(doc.write()),
                ))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DuplicateMatch {
    None,
    Unique(PersonalTemplate),
    Ambiguous,
}

pub(super) fn find_duplicate_target(
    rows: &[PersonalTemplate],
    scope: &PersonalScope,
    title: &str,
) -> DuplicateMatch {
    if !templates::personal_template_name_valid(title) {
        return DuplicateMatch::None;
    }
    let folded = title.to_lowercase();
    let mut matches = rows
        .iter()
        .filter(|record| &record.scope == scope && record.matches_folded_title(&folded));
    let Some(first) = matches.next() else {
        return DuplicateMatch::None;
    };
    if matches.next().is_some() {
        DuplicateMatch::Ambiguous
    } else {
        DuplicateMatch::Unique(first.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OverwriteConfirm {
    existing: PersonalTemplate,
    title: String,
    confirm_after: u64,
}

impl OverwriteConfirm {
    fn matches(&self, scope: &PersonalScope, title: &str) -> bool {
        self.existing.scope == *scope && self.title == title
    }
    fn deliberate(&self, frame: u64) -> bool {
        frame > self.confirm_after
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CopyReply {
    Saved(PersonalTemplate),
    Duplicate(Option<PersonalTemplate>),
    Failure(templates::PersonalCopyFailure),
}

fn copy_receipt_opener(receipt: &CopyReply, scope: &PersonalScope, source_current: bool) -> Option<PersonalRecordOpener> {
    let CopyReply::Saved(record) = receipt else { return None; };
    (source_current && &record.scope == scope && record.id != 0 && record.revision != 0)
        .then(||PersonalRecordOpener { scope:scope.clone(),id:record.id,revision:record.revision,scroll:0.0 })
}

fn overwrite_copy_with(
    scope: &PersonalScope,
    existing: &PersonalTemplate,
    title: &str,
    current: impl Fn() -> bool,
    read_rows: impl Fn() -> Result<Vec<PersonalTemplate>, templates::PersonalFailure>,
    write: impl FnOnce() -> Result<PersonalTemplate, templates::PersonalFailure>,
) -> CopyReply {
    use templates::PersonalCopyFailure::{Invalid, Retry, Stale, Unconfirmed};
    if !current() {
        return CopyReply::Failure(Stale);
    }
    match read_rows() {
        Ok(rows) if find_duplicate_target(&rows, scope, title) == DuplicateMatch::Unique(existing.clone()) => {}
        Ok(_) => return CopyReply::Failure(Stale),
        Err(_) => return CopyReply::Failure(if current() { Retry } else { Stale }),
    }
    if !current() {
        return CopyReply::Failure(Stale);
    }
    match write() {
        Ok(saved) if current() => CopyReply::Saved(saved),
        Ok(_) => CopyReply::Failure(Unconfirmed),
        Err(templates::PersonalFailure::Invalid) => CopyReply::Failure(Invalid),
        Err(templates::PersonalFailure::Conflict) => CopyReply::Failure(Stale),
        Err(templates::PersonalFailure::Unavailable) => {
            if !current() {
                CopyReply::Failure(Stale)
            } else {
                // A reread can race both a new same-name record and the loss
                // of the confirmation lease. Presence alone is not authority.
                let exact = read_rows().is_ok_and(|rows|
                    find_duplicate_target(&rows, scope, title) == DuplicateMatch::Unique(existing.clone()));
                CopyReply::Failure(if exact && current() { Retry } else { Unconfirmed })
            }
        }
    }
}

pub(super) struct TemplateCopyReturn {
    source: TemplateCopySource,
    proof: Arc<PersonalProof>,
    epoch: u64,
    scroll: f32,
}

impl TemplateCopyReturn {
    fn current(&self, picker: &Picker, f: &Frame, visit: Visit) -> bool {
        self.epoch == picker.epoch && self.proof.visit == visit
            && picker.personal_proof.as_ref() == Some(&self.proof)
            && self.source.matches_preview(picker, f, visit)
    }
}

pub(super) struct TemplateCopy {
    opener: TemplateCopyReturn,
    title: String,
    keyboard: Option<crate::bigpicture::osk::OskState>,
    after: u64,
    failure: Option<templates::PersonalCopyFailure>,
    overwrite: Option<OverwriteConfirm>,
    pending: Option<TemplateCopyPending>,
}

impl TemplateCopy {
    pub(super) fn pending(&self) -> bool { self.pending.is_some() }
    // Back before publication revokes the write. Once the writer wins the
    // publication boundary, Back is consumed until its actual receipt is shown.
    pub(super) fn cancel_before_publication(&self) -> bool {
        self.pending.as_ref().is_none_or(|job| job.publication.cancel())
    }
    pub(super) fn cancel(self) -> TemplateCopyReturn { self.opener }
}

pub(super) fn open_template_copy(picker: &mut Picker, bp: &mut BigPicture, ui: &Ui, f: &Frame, visit: Visit) {
    if !personal_template_surface(bp, ui, f, visit) { return; }
    let Some(proof) = picker.personal_proof.as_ref().cloned() else { return; };
    let Some(source) = TemplateCopySource::capture(picker, f, visit) else { return; };
    let title = source.title();
    picker.template_copy = Some(TemplateCopy {
        opener: TemplateCopyReturn { source, proof, epoch: picker.epoch,
            scroll: bp.scroller("page").pos.max(0.0) },
        title, keyboard: None, after: ui.ctx().cumulative_frame_nr(),
        failure: None, overwrite: None, pending: None,
    });
    picker.template_copy_return = None;
    picker.review_contact_retired |= ui.input(|i| i.pointer.primary_down());
    *bp.scroller("page") = Default::default();
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.moved = true;
    ui.ctx().request_repaint();
}

pub(super) fn restore_copy_preview(picker: &mut Picker, bp: &mut BigPicture, ui: &Ui, f: &Frame,
    visit: Visit, row: Id, action_visible: bool) {
    let Some(return_to) = picker.template_copy_return.as_ref() else { return; };
    if !return_to.current(picker, f, visit) || !personal_template_surface(bp, ui, f, visit) {
        picker.template_copy_return = None;
        return;
    }
    // The exact preview can repaint while its personal display readback is
    // still checking. Only a frame with the action can consume the return.
    if !action_visible { return; }
    let Some(return_to) = picker.template_copy_return.take() else { return; };
    if return_to.opener_source_current(bp, f, picker) {
        let scroll = bp.scroller("page");
        scroll.pos = return_to.scroll;
        scroll.target = return_to.scroll;
        restore_template_focus(bp, row);
        ui.ctx().request_repaint();
    }
}

impl TemplateCopyReturn {
    fn opener_source_current(&self, bp: &BigPicture, f: &Frame, picker: &Picker) -> bool {
        self.proof.current(bp, f, picker.native_endpoint.as_ref()) && self.source.managed_current(&self.proof)
    }
}

#[derive(Default)]
struct CopyPublication(AtomicU8);
impl CopyPublication {
    const WRITING: u8 = 1;
    const CANCELLED: u8 = 2;
    fn begin(&self) -> bool {
        self.0.compare_exchange(0, Self::WRITING, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    fn started(&self) -> bool { self.0.load(Ordering::Acquire) == Self::WRITING }
    fn cancel(&self) -> bool {
        !matches!(self.0.compare_exchange(0, Self::CANCELLED, Ordering::AcqRel, Ordering::Acquire),
            Err(Self::WRITING))
    }
}

struct TemplateCopyPending {
    gate: Gate,
    publication: Arc<CopyPublication>,
    reply: mpsc::Receiver<CopyReply>,
}

impl TemplateCopyPending {
    fn begin(ui: &Ui, f: &Frame, edit: &TemplateCopy, overwrite: Option<PersonalTemplate>,
        input: Option<&Input>, stamp: Option<InputStamp>,
    ) -> Option<Self> {
        let pair = match (input, stamp) {
            (Some(input), Some(stamp)) if input.accepts(stamp) => Some((input.clone(), stamp)),
            (None, None) => None,
            _ => return None,
        };
        let worker = Worker::acquire()?;
        let proof = edit.opener.proof.clone();
        let source = edit.opener.source.clone();
        let title = edit.title.clone();
        let native = proof.live_scope.get("device").filter(|device|
            proof.endpoint.is_some() && device.get("generation").is_some()).cloned();
        let lease = Arc::new(Lease::new(pair, native));
        let check = lease.clone();
        let (send, reply) = mpsc::sync_channel(1);
        let (authorize, gate) = mpsc::sync_channel(1);
        let publication = Arc::new(CopyPublication::default());
        let commit = publication.clone();
        let _worker = f.app._rt.spawn_blocking(move || {
            use templates::PersonalCopyFailure::{Duplicate, Invalid, Stale, Unconfirmed};
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if gate.recv_timeout(check.until.saturating_duration_since(Instant::now())).is_err() {
                    return CopyReply::Failure(Stale);
                }
                // HOLD prevents a new publication while the next UI pass is examined.
                // It is not revocation of an already-published copy. The actual
                // input/device generation, lifetime and document proof still apply.
                let allowed = || check.current() || (commit.started() && Instant::now() < check.until
                    && check.state.load(Ordering::Acquire) != RETIRED
                    && check.input.as_ref().is_none_or(|(input,stamp)| input.accepts(*stamp))
                    && check.native.as_ref().is_none_or(client::ActionSetSummary::private_action_native_current));
                let current = || allowed() && client::preferences_revision() == proof.preferences
                    && client::ActionSetSummary::personal_copy_selection_current(
                        proof.visit.owner, proof.actor_login, proof.visit.game, proof.revision, &proof.choice)
                    && source.managed_current(&proof) && allowed();
                if !current() { return CopyReply::Failure(Stale); }
                if let Some(existing) = overwrite {
                    if existing.scope != proof.scope || !source.can_overwrite(&existing) {
                        return CopyReply::Failure(Stale);
                    }
                    let Some((origin, content)) = source.clone().overwrite_payload(&proof, &title) else {
                        return CopyReply::Failure(Invalid);
                    };
                    overwrite_copy_with(
                        &proof.scope,
                        &existing,
                        &title,
                        &current,
                        || templates::personal_templates(&proof.scope),
                        || templates::overwrite_personal_template_copy_with_commit(
                            &proof.scope, &existing, &title, origin, content, &current, || commit.begin(),
                        ),
                    )
                } else {
                    let (origin, content) = source.clone().payload(&proof);
                    match templates::create_personal_template_copy_with_commit(&proof.scope, origin, content, &title, &current, || commit.begin()) {
                        Ok(saved) => CopyReply::Saved(saved),
                        Err(Duplicate) => {
                            if !current() {
                                CopyReply::Failure(Stale)
                            } else {
                                match templates::personal_templates(&proof.scope) {
                                    Ok(rows) if current() => match find_duplicate_target(&rows, &proof.scope, &title) {
                                        DuplicateMatch::Unique(existing) => CopyReply::Duplicate(source.can_overwrite(&existing).then_some(existing)),
                                        DuplicateMatch::None | DuplicateMatch::Ambiguous => CopyReply::Duplicate(None),
                                    },
                                    Ok(_) => CopyReply::Failure(Stale),
                                    Err(_) => CopyReply::Duplicate(None),
                                }
                            }
                        }
                        Err(other) => CopyReply::Failure(other),
                    }
                }
            })).unwrap_or(CopyReply::Failure(Unconfirmed));
            let _ = send.try_send(result);
            drop(worker);
        });
        Some(Self { gate: Gate::new(ui.ctx(), lease, authorize), publication, reply })
    }

    fn poll(&self, ctx: &egui::Context) -> Option<CopyReply> {
        if self.gate.retired() || self.gate.viewport != ctx.viewport_id() {
            self.gate.lease.retire();
            return Some(CopyReply::Failure(templates::PersonalCopyFailure::Unconfirmed));
        }
        self.gate.observe(ctx);
        if ctx.current_pass_index() != 0 || ctx.will_discard() { return None; }
        match self.reply.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(CopyReply::Failure(templates::PersonalCopyFailure::Unconfirmed)),
        }
    }
}

pub(super) fn draw_template_copy(picker: &mut Picker, bp: &mut BigPicture, ui: &Ui, f: &Frame,
    visit: Visit, y: &mut f32, step: f32, rect: &impl Fn(f32) -> Rect, key: &impl Fn(usize) -> Id,
    ready: bool, input: Option<&Input>, stamp: Option<InputStamp>,
) {
    use crate::bigpicture::osk;
    use templates::PersonalCopyFailure::{Duplicate, Invalid, Retry, Stale, Unconfirmed};

    let Some(mut edit) = picker.template_copy.take() else { return; };
    if !edit.opener.current(picker, f, visit) || !personal_template_surface(bp, ui, f, visit) {
        if edit.opener.proof.visit == visit {
            picker.notice = Some(Notice::ControllerSaveFailed);
        }
        bp.focus.take_press();
        bp.focus.moved = true;
        ui.ctx().request_repaint();
        return;
    }
    if edit.overwrite.as_ref().is_some_and(|confirm| !confirm.matches(&edit.opener.proof.scope, &edit.title)) {
        edit.overwrite = None;
    }

    let frame = ui.ctx().cumulative_frame_nr();
    let can_press = ready && frame > edit.after && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard() && ui.is_enabled();
    heading(ui, f, y, t!("Save a local copy"));
    note(ui, f, y, &edit.opener.source.provenance());
    note(ui, f, y, t!("Current layout stays active"));
    if let Some(failure) = edit.failure {
        note(ui, f, y, match failure {
            Duplicate => t!("Already exists"),
            Invalid => t!("Not saved"),
            Retry => t!("Could not save layout snapshots. You can retry."),
            Stale | Unconfirmed => t!("Could not verify the saved copy. Reopen the layout."),
        });
    }
    if edit.failure == Some(Duplicate) && edit.overwrite.is_none() {
        note(ui, f, y, if i18n::language() == i18n::Lang::SimplifiedChinese {
            "已保留同名副本。请为可编辑布局换一个名称。"
        } else { "The existing copy was kept. Choose a different name for the editable layout." });
    }
    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let mut close = escape && edit.cancel_before_publication();
    let field = key(97_001);
    let save_id = key(97_002);
    let overwrite_id = key(97_003);
    if edit.keyboard.is_none() { bp.preferred = Some(key(97_000)); }
    let editable = matches!(&edit.opener.source, TemplateCopySource::Community(..));
    if !close && let Some(mut keyboard) = edit.keyboard.take() {
        let target = rect(*y);
        *y += step;
        cfg_paint::paint_inline_action_row(ui.painter(), target, f.s, false, t!("Name"), &edit.title,
            cfg_paint::ControlVisualState::Normal);
        keyboard.field_rect = Some(target);
        if can_press {
            let before = edit.title.clone();
            osk::edit_template_search_physical(&mut keyboard, &mut edit.title, ui.ctx(),
                i18n::language() == i18n::Lang::SimplifiedChinese);
            if edit.title.chars().count() > 128 && edit.title.chars().count() > before.chars().count() {
                edit.title = before;
                keyboard.sync_target(field, &edit.title);
            }
        }
        let confirm = bp.focus.take_press();
        let actions = osk::draw_overlay(&mut keyboard, ui, &f.t, f.s, ui.ctx().content_rect(), f.now,
            t!("Name"), osk::OskInput { dir: bp.focus.last_dir, confirm: can_press && confirm,
                x: can_press && f.x, y: can_press && f.y, lt: can_press && f.lt, rt: can_press && f.rt,
                lb: can_press && f.lb, rb: can_press && f.rb, ..Default::default() });
        let mut submitted = false;
        if can_press {
            for action in actions {
                let out = osk::apply_overlay_action(&mut keyboard, &mut edit.title, action, Some(128), false);
                if out.hide { close = true; break; }
                if out.submitted { submitted = true; break; }
            }
        }
        if submitted {
            edit.after = frame;
            restore_template_focus(bp, save_id);
            ui.ctx().request_repaint();
        } else if !close {
            edit.keyboard = Some(keyboard);
        }
    } else if !close {
        let target = rect(*y);
        let cancel = layout_action_row(bp, ui, f, key(97_000), target, icons::CARET_LEFT, t!("Cancel"), "");
        *y += step;
        close = personal_action_ready(ui, f, can_press, &cancel, target) && edit.cancel_before_publication();
        if !close && edit.pending.is_some() {
            note(ui, f, y, t!("Saving…"));
            if let Some(receipt) = edit.pending.as_ref().and_then(|pending| pending.poll(ui.ctx())) {
                edit.pending = None;
                edit.after = frame;
                let opener = copy_receipt_opener(&receipt,&edit.opener.proof.scope,
                    matches!(&receipt,CopyReply::Saved(_)) && edit.opener.opener_source_current(bp,f,picker));
                match receipt {
                    CopyReply::Saved(record) if opener.is_some() => {
                        match &edit.opener.source {
                            TemplateCopySource::Community(..) => if let Some(opener) = picker.catalog_opener.take() {
                                picker.personal_catalog_opener = Some(PersonalCatalogOpener {
                                    target: PersonalReturnTarget::Catalog(opener.item), visit: opener.visit,
                                    login: opener.login, tab: opener.tab, search_revision: picker.catalog_search.revision,
                                    scroll: opener.scroll,
                                });
                            },
                            TemplateCopySource::Official(_) => if let Some(opener) = picker.template_opener.take() {
                                picker.personal_catalog_opener = Some(PersonalCatalogOpener {
                                    target: PersonalReturnTarget::Template(opener.template), visit: opener.visit,
                                    login: opener.login, tab: 0, search_revision: picker.catalog_search.revision,
                                    scroll: opener.scroll,
                                });
                            },
                        }
                        picker.switch(View::PersonalTemplates);
                        picker.personal_record_opener = opener;
                        picker.personal_record = Some(record);
                        picker.notice = Some(Notice::TemplateApplied);
                        bp.focus.take_press();
                        bp.focus.moved = true;
                        ui.ctx().request_repaint();
                        return;
                    }
                    CopyReply::Saved(_) => {
                        edit.overwrite = None;
                        edit.failure = Some(Unconfirmed);
                    }
                    CopyReply::Duplicate(Some(existing))
                        if edit.opener.opener_source_current(bp, f, picker)
                            && existing.scope == edit.opener.proof.scope && edit.opener.source.can_overwrite(&existing) =>
                    {
                        edit.overwrite = Some(OverwriteConfirm {
                            existing,
                            title: edit.title.clone(),
                            confirm_after: frame,
                        });
                        edit.failure = Some(Duplicate);
                    }
                    CopyReply::Duplicate(_) => {
                        edit.overwrite = None;
                        edit.failure = Some(Duplicate);
                    }
                    CopyReply::Failure(failure) => {
                        if matches!(failure, Stale | Unconfirmed | Invalid) {
                            edit.overwrite = None;
                        }
                        edit.failure = Some(failure);
                    }
                }
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
        } else if !close && !matches!(edit.failure, Some(Stale | Unconfirmed)) {
            let name_target = rect(*y);
            let edit_name = editable && {
                let hit = layout_action_row(bp, ui, f, field, name_target, icons::CONTROLLER, t!("Name"), &edit.title);
                *y += step;
                personal_action_ready(ui, f, can_press, &hit, name_target)
            };
            if edit_name {
                let mut keyboard = osk::OskState::game_draft();
                keyboard.sync_target(field, &edit.title);
                keyboard.reset_focus();
                edit.keyboard = Some(keyboard);
                edit.after = frame;
                edit.failure = None;
                edit.overwrite = None;
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            } else if let Some(confirm) = edit.overwrite.clone()
                .filter(|confirm| confirm.matches(&edit.opener.proof.scope, &edit.title))
            {
                let existing_label = personal_title(&confirm.existing);
                note(ui, f, y, &format!("{} · {} {}", existing_label, t!("Version"), confirm.existing.revision));
                let target = rect(*y);
                let overwrite = layout_action_row(bp, ui, f, overwrite_id, target, icons::CHECK,
                    t!("Confirm"), &existing_label);
                *y += step;
                if confirm.deliberate(frame) && personal_action_ready(ui, f, can_press, &overwrite, target) {
                    edit.after = frame;
                    if !templates::personal_template_name_valid(&edit.title) {
                        edit.overwrite = None;
                        edit.failure = Some(Invalid);
                    } else if !edit.opener.opener_source_current(bp, f, picker) {
                        edit.overwrite = None;
                        edit.failure = Some(Stale);
                    } else if let Some(job) = TemplateCopyPending::begin(ui, f, &edit,
                        Some(confirm.existing), input, stamp)
                    {
                        edit.pending = Some(job);
                        edit.failure = None;
                    } else {
                        edit.failure = Some(Retry);
                    }
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                }
            } else if edit.failure != Some(Duplicate) {
                let target = rect(*y);
                let save = layout_action_row(bp, ui, f, save_id, target, icons::CHECK, t!("Save"), "");
                *y += step;
                if personal_action_ready(ui, f, can_press, &save, target) {
                    edit.after = frame;
                    if !templates::personal_template_name_valid(&edit.title) {
                        edit.failure = Some(Invalid);
                    } else if !edit.opener.opener_source_current(bp, f, picker) {
                        edit.failure = Some(Stale);
                    } else if let Some(job) = TemplateCopyPending::begin(ui, f, &edit, None, input, stamp) {
                        edit.pending = Some(job);
                        edit.failure = None;
                    } else {
                        edit.failure = Some(Retry);
                    }
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    if close {
        picker.template_copy_return = Some(edit.cancel());
        picker.review_contact_retired |= ui.input(|i| i.pointer.primary_down());
        picker.displayed = None;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.moved = true;
        ui.ctx().request_repaint();
    } else {
        picker.template_copy = Some(edit);
    }
}

pub(super) struct PersonalRename {
    proof: std::sync::Arc<PersonalProof>,
    record: PersonalTemplate,
    title: String,
    field: Id,
    keyboard: Option<crate::bigpicture::osk::OskState>,
    confirm_after: u64,
    failure: Option<&'static str>,
    retired: bool,
    pending: Option<RenamePending>,
}
impl PersonalRename {
    pub(super) fn pending(&self) -> bool { self.pending.is_some() }
    pub(super) fn new(proof: std::sync::Arc<PersonalProof>, record: PersonalTemplate,
        field: Id, frame: u64,
    ) -> Option<Self> {
        let doc = record.document()?;
        let title = doc.title().unwrap_or_default().to_owned();
        let mut keyboard = crate::bigpicture::osk::OskState::game_draft();
        keyboard.sync_target(field, &title);
        keyboard.reset_focus();
        Some(Self { proof, record, title, field, keyboard: Some(keyboard),
            confirm_after: frame, failure: None, retired: false, pending: None })
    }
}

// Renaming only changes the exact record's title and revision. Preserve the
// reviewed action set; unlike opening a different record, there is no new
// mapping or set order to project.
fn apply_rename_receipt(picker: &mut Picker, previous: &PersonalTemplate, record: PersonalTemplate) {
    if let Some(opener) = picker
        .personal_record_opener
        .as_mut()
        .filter(|opener| opener.matches(previous))
    {
        opener.revision = record.revision;
    }
    picker.personal_rows_checked = false;
    picker.personal_rows = None;
    picker.notice = Some(Notice::PersonalRenamed(record.id, record.revision));
    picker.personal_record = Some(record);
}

pub(super) fn draw_rename(picker: &mut Picker, proof: &std::sync::Arc<PersonalProof>,
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, y: &mut f32, step: f32,
    rect: &impl Fn(f32) -> Rect, key: &impl Fn(usize) -> Id, ready: bool,
    input: Option<&Input>, stamp: Option<InputStamp>,
) {
    use crate::bigpicture::osk;

    let Some(mut edit) = picker.personal_rename.take() else { return; };
    if edit.proof != *proof || picker.personal_record.as_ref() != Some(&edit.record) {
        if edit.proof.visit == proof.visit {
            picker.notice = Some(Notice::ControllerSaveFailed);
        }
        bp.focus.take_press();
        bp.focus.moved = true;
        ui.ctx().request_repaint();
        return;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let can_press = ready && frame > edit.confirm_after;
    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let mut close = escape;
    if edit.keyboard.is_none() { bp.preferred = Some(key(92)); }
    heading(ui, f, y, t!("Rename"));
    note(ui, f, y, &edit.title);
    if let Some(failure) = edit.failure { note(ui, f, y, failure); }

    if !escape {
        if edit.pending.is_some() {
            note(ui, f, y, t!("Saving…"));
            let target = rect(*y);
            let cancel = layout_action_row(bp, ui, f, key(92), target, icons::CARET_LEFT, t!("Cancel"), "");
            *y += step;
            if personal_action_ready(ui, f, can_press, &cancel, target) {
                close = true;
            } else if let Some(reply) = edit.pending.as_ref().and_then(|job| job.poll(ui.ctx())) {
                edit.pending = None;
                edit.confirm_after = frame;
                match reply {
                    RenameReply::Saved(record) if proof.current(bp, f, picker.native_endpoint.as_ref()) => {
                        // The worker verified publication of this exact record.
                        // No prior receipt can update an editor that replaced it.
                        apply_rename_receipt(picker, &edit.record, record);
                        close = true;
                    }
                    RenameReply::InvalidName => edit.failure = Some(t!("Already exists")),
                    RenameReply::Retry => edit.failure = Some(t!("Could not save layout snapshots. You can retry.")),
                    RenameReply::Retired | RenameReply::Saved(_) => {
                        edit.failure = Some(t!("Could not verify the saved copy. Reopen the layout."));
                        edit.retired = true;
                    }
                }
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
        } else if let Some(mut keyboard) = edit.keyboard.take() {
            let target = rect(*y);
            *y += step;
            cfg_paint::paint_inline_action_row(ui.painter(), target, f.s, false, t!("Name"), &edit.title,
                cfg_paint::ControlVisualState::Normal);
            keyboard.field_rect = Some(target);
            let accept = can_press && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
            if accept {
                let old_len = edit.title.chars().count();
                let before = edit.title.clone();
                osk::edit_template_search_physical(&mut keyboard, &mut edit.title, ui.ctx(),
                    i18n::language() == i18n::Lang::SimplifiedChinese);
                let new_len = edit.title.chars().count();
                if new_len > 128 && new_len > old_len {
                    edit.title = before;
                    keyboard.sync_target(edit.field, &edit.title);
                }
            }
            let confirm = bp.focus.take_press();
            let osk_input = osk::OskInput { dir: bp.focus.last_dir, confirm: accept && confirm,
                x: accept && f.x, y: accept && f.y, lt: accept && f.lt, rt: accept && f.rt,
                lb: accept && f.lb, rb: accept && f.rb, ..Default::default() };
            let actions = osk::draw_overlay(&mut keyboard, ui, &f.t, f.s, ui.ctx().content_rect(), f.now,
                t!("Rename"), osk_input);
            let mut submitted = false;
            if accept {
                for action in actions {
                    let out = osk::apply_overlay_action(&mut keyboard, &mut edit.title, action, Some(128), false);
                    if out.hide { close = true; break; }
                    if out.submitted { submitted = true; break; }
                }
            }
            if submitted {
                edit.confirm_after = frame;
                bp.focus.moved = true;
                restore_template_focus(bp, key(93));
                ui.ctx().request_repaint();
            } else if !close {
                edit.keyboard = Some(keyboard);
            }
        } else {
            let target = rect(*y);
            let cancel = layout_action_row(bp, ui, f, key(92), target, icons::CARET_LEFT, t!("Cancel"), "");
            *y += step;
            if personal_action_ready(ui, f, can_press, &cancel, target) { close = true; }
            if !close && !edit.retired {
                let target = rect(*y);
                let name = layout_action_row(bp, ui, f, key(91), target, icons::CONTROLLER, t!("Name"), &edit.title);
                *y += step;
                let save_target = rect(*y);
                let save = layout_action_row(bp, ui, f, key(93), save_target, icons::CHECK, t!("Save"), "");
                *y += step;
                if personal_action_ready(ui, f, can_press, &name, target) {
                    let mut keyboard = osk::OskState::game_draft();
                    keyboard.sync_target(edit.field, &edit.title);
                    keyboard.reset_focus();
                    edit.keyboard = Some(keyboard);
                    edit.failure = None;
                    edit.confirm_after = frame;
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                } else if personal_action_ready(ui, f, can_press, &save, save_target) {
                    edit.failure = None;
                    edit.confirm_after = frame;
                    if !templates::personal_template_name_valid(&edit.title) {
                        edit.failure = Some(t!("Not saved"));
                    } else if !personal_template_surface(bp, ui, f, proof.visit)
                        || !proof.current(bp, f, picker.native_endpoint.as_ref())
                    {
                        edit.failure = Some(t!("Could not verify the saved copy. Reopen the layout."));
                        edit.retired = true;
                    } else {
                        edit.pending = personal_save::RenamePending::begin(ui, f, proof,
                            &edit.record, &edit.title, input, stamp);
                        if edit.pending.is_none() {
                            edit.failure = Some(t!("Could not save layout snapshots. You can retry."));
                        }
                    }
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                }
            }
        }
    }
    if close {
        // Dropping the pending lease revokes an uncommitted write and drains
        // its private receiver. It cannot paint or close a replacement draft.
        picker.personal_rename_return = true;
        picker.review_contact_retired |= ui.input(|i| i.pointer.primary_down());
        picker.displayed = None;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.moved = true;
        ui.ctx().request_repaint();
    } else {
        picker.personal_rename = Some(edit);
    }
}

enum RenameReply {
    Saved(PersonalTemplate),
    InvalidName,
    Retry,
    Retired,
}

pub(super) struct RenamePending {
    gate: Gate,
    reply: mpsc::Receiver<RenameReply>,
}
impl RenamePending {
    pub(super) fn begin(ui: &Ui, f: &Frame, proof: &PersonalProof, record: &PersonalTemplate,
        title: &str, input: Option<&Input>, stamp: Option<InputStamp>,
    ) -> Option<Self> {
        if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() || proof.scope != record.scope {
            return None;
        }
        let pair = match (input, stamp) {
            (Some(input), Some(stamp)) if input.accepts(stamp) => Some((input.clone(), stamp)),
            (None, None) => None,
            _ => return None,
        };
        let worker = Worker::acquire()?;
        let proof = proof.clone();
        let record = record.clone();
        let title = title.to_owned();
        let native = proof.live_scope.get("device").filter(|device|
            proof.endpoint.is_some() && device.get("generation").is_some()).cloned();
        let lease = Arc::new(Lease::new(pair, native));
        let check = lease.clone();
        let (send, reply) = mpsc::sync_channel(1);
        let (authorize, gate) = mpsc::sync_channel(1);
        let _worker = f.app._rt.spawn_blocking(move || {
            let current = || check.current() && client::preferences_revision() == proof.preferences
                && client::ActionSetSummary::personal_copy_selection_current(
                    proof.visit.owner, proof.actor_login, proof.visit.game, proof.revision, &proof.choice);
            let result = if gate.recv_timeout(check.until.saturating_duration_since(Instant::now())).is_err() || !current() {
                RenameReply::Retired
            } else {
                match templates::rename_personal_template(&proof.scope, &record, &title, current) {
                    Ok(saved) => RenameReply::Saved(saved),
                    Err(templates::PersonalFailure::Invalid) => RenameReply::InvalidName,
                    Err(templates::PersonalFailure::Unavailable) if current()
                        && templates::personal_templates(&proof.scope)
                            .is_ok_and(|rows| rows.contains(&record)) => RenameReply::Retry,
                    Err(_) => RenameReply::Retired,
                }
            };
            let _ = send.try_send(result);
            drop(worker);
        });
        Some(Self { gate: Gate::new(ui.ctx(), lease, authorize), reply })
    }

    pub(super) fn poll(&self, ctx: &egui::Context) -> Option<RenameReply> {
        if self.gate.retired() || self.gate.viewport != ctx.viewport_id() {
            self.gate.lease.retire();
            return Some(RenameReply::Retired);
        }
        self.gate.observe(ctx);
        if ctx.current_pass_index() != 0 || ctx.will_discard() {
            return None;
        }
        match self.reply.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(RenameReply::Retired),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_personal_rename_keeps_reviewed_action_set_and_exact_return_anchor() {
        let scope = PersonalScope {
            owner: 7,
            app: 42,
            device: PersonalDevice {
                id: "fixture".into(),
                backend: "SDL3".into(),
                vendor: 1,
                product: 2,
            },
        };
        let mut document = LayoutDocument::automatic();
        document.set_title("Original");
        let added = document.add_action_set("Walk").unwrap();
        let other = document.add_action_set("Drive").unwrap();
        let original = PersonalTemplate {
            id: 7,
            revision: 4,
            scope: scope.clone(),
            origin: PersonalOrigin {
                choice: BindingChoice::Auto,
                revision: 1,
                document: document.write(),
            },
            content: PersonalContent::Document(document.write()),
        };
        let mut picker = Picker {
            view: View::PersonalTemplates,
            summary_set: 2,
            personal_record: Some(original.clone()),
            personal_rows_checked: true,
            personal_rows: Some(vec![original.clone()]),
            personal_record_opener: Some(PersonalRecordOpener {
                scope,
                id: original.id,
                revision: original.revision,
                scroll: 135.0,
            }),
            ..Picker::default()
        };
        let before = Preview::new(document.clone());
        let selected = before.action_sets[picker.summary_set - 1].name.clone();
        assert!(selected == added || selected == other);
        document.set_title("新名称");
        let renamed = PersonalTemplate {
            revision: 5,
            content: PersonalContent::Document(document.write()),
            ..original.clone()
        };

        apply_rename_receipt(&mut picker, &original, renamed.clone());

        let actual = picker.personal_record.as_ref().unwrap();
        let after = Preview::new(actual.document().unwrap());
        assert_eq!(actual, &renamed);
        assert_eq!(picker.summary_set, 2);
        assert_eq!(after.action_sets[picker.summary_set - 1].name, selected);
        assert_eq!(actual.origin, original.origin);
        let opener = picker.personal_record_opener.as_ref().unwrap();
        assert!(opener.matches(actual));
        assert!(!opener.matches(&original));
        assert_eq!(opener.scroll, 135.0);
        assert!(matches!(picker.notice, Some(Notice::PersonalRenamed(7, 5))));
        assert!(!picker.personal_rows_checked && picker.personal_rows.is_none());

        // A no-op repeat must not promote a different record's return anchor.
        let unrelated = picker.personal_record_opener.as_mut().unwrap();
        unrelated.id = 81;
        unrelated.revision = 1;
        apply_rename_receipt(&mut picker, &renamed, renamed.clone());
        let unrelated = picker.personal_record_opener.as_ref().unwrap();
        assert_eq!((unrelated.id, unrelated.revision), (81, 1));
        assert_eq!(picker.summary_set, 2);
    }

    fn base_rename_fixture(doc: LayoutDocument, revision: u64) -> ActionSetContext {
        use sha2::{Digest, Sha256};
        let encoded = doc.write();
        let digest = format!("{:x}", Sha256::digest(encoded.as_bytes()));
        let (_, sets) = client::parse_vdf_summary(&encoded);
        let scope = serde_json::json!({
            "account": 1, "game": 42, "device": {"fixture": true}, "layout_sha256": &digest,
        });
        ActionSetContext {
            document: doc, digest, sets, device: None, endpoint: None,
            choice: BindingChoice::Custom(client::LayoutId::try_from(
                "0123456789abcdef0123456789abcdef".to_owned()).unwrap()),
            revision, scope, install: None, root: PathBuf::from("synthetic-only"),
            preferences: 3, actor_login: 4, ui_login: 5,
        }
    }


    #[test]
    fn m56c_author_layer_rename_preserves_independent_active_scope_and_exact_reopen() {
        use action_set_editor::Operation;
        // The imported document can display duplicate base titles; every
        // action uses a stable key, not title or ordinal.
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {
            "actions" {"Walk" {"title" "Twin"} "Drive" {"title" "Twin"}}
            "preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}
        }"#).unwrap();
        let layer=Operation::AddLayer{parent:"Walk".into()}.edit(&mut doc,"Aux").unwrap();
        let peer=Operation::AddLayer{parent:"Drive".into()}.edit(&mut doc,"Peer").unwrap();
        let bind=Operation::Ordinary{parent:"Drive".into(),layer:Some(peer.clone()),control:client::Control::A};
        let binding=client::Output::Pad(client::Control::Y).encode();
        bind.edit(&mut doc,&binding).unwrap();
        let old=base_rename_fixture(doc.clone(),7);
        let walk=old.sets.iter().position(|s|s.name=="Walk").unwrap();
        let drive=old.sets.iter().position(|s|s.name=="Drive").unwrap();
        assert_eq!(old.sets[walk].title,old.sets[drive].title);
        let walk_proof=old.identity(walk).unwrap();
        let mut independent=old.identity(drive).unwrap();
        independent["device"]=serde_json::json!({"fixture":"other"});
        let mut before=GameControllerConfig::default();
        before.active_action_set=drive;
        before.action_set_scope=Some(independent.clone());
        before.action_set_history=vec![independent.clone(),walk_proof];
        assert_eq!(old.selected(&before),Some(walk));

        let rename=Operation::RenameLayer{parent:"Walk".into(),key:layer.clone()};
        assert!(rename.edit(&mut doc.clone(),"Peer").is_err(),"duplicate title rejected");
        assert!(Operation::RenameLayer{parent:"Drive".into(),key:layer.clone()}.edit(&mut doc.clone(),"Wrong").is_err());
        assert_eq!(rename.edit(&mut doc,"Renamed").unwrap(),layer);
        let observed=base_rename_fixture(LayoutDocument::parse(&doc.write()).unwrap(),8);
        assert_eq!(observed.document.editable_action_layers().unwrap().iter()
            .find(|(k,_,_)|k==&layer).unwrap().1,"Renamed");
        assert_eq!(bind.draft(&observed.document),Some(binding.clone()));
        assert!(Request::author_readback_matches(&doc,&layer,&observed,8,&observed.digest,&layer));
        assert!(!Request::author_readback_matches(&doc,&layer,&observed,8,&observed.digest,&peer));

        let saved=std::cell::RefCell::new(None);
        assert!(finish_author_selection(&PrivateSetOperation::Author(rename.clone()),
            || { let (cfg,index,refresh_active)=rename_selection_rebind(&old,&observed,&before,&before).unwrap();
                assert_eq!(index,walk);assert!(!refresh_active);
                *saved.borrow_mut()=Some(cfg);true },
            || panic!("rename must never actively select the historical editor endpoint")));
        let saved=saved.into_inner().unwrap();
        let reopened:GameControllerConfig=serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(reopened.active_action_set,drive);
        assert_eq!(reopened.action_set_scope,Some(independent.clone()));
        assert_eq!(observed.selected(&reopened),Some(walk));
        assert_eq!(reopened.action_set_history,vec![independent.clone(),observed.identity(walk).unwrap()]);

        let mut concurrent=before.clone();concurrent.active_action_set=0;
        if concurrent.active_action_set==before.active_action_set {concurrent.active_action_set=usize::MAX;}
        assert!(!finish_author_selection(&PrivateSetOperation::Author(rename.clone()),
            || rename_selection_rebind(&old,&observed,&before,&concurrent).is_some(),
            || panic!("stale selection cannot trigger fallback")));
        let rows=action_set_editor::rows(&observed);
        assert_eq!(rename.return_target(&rows),Some(rename.clone()));

        let deletion=Operation::DeleteLayer{parent:"Walk".into(),key:layer.clone()};
        let after=deletion.after_saved(&observed.document);
        let mut deleted=observed.document.clone();
        assert_eq!(deletion.edit(&mut deleted,"").unwrap(),layer);
        let final_doc=base_rename_fixture(LayoutDocument::parse(&deleted.write()).unwrap(),9);
        let (saved2,at,active)=rename_selection_rebind(&observed,&final_doc,&reopened,&reopened).unwrap();
        assert!(!active);assert_eq!(at,walk);
        assert_eq!(saved2.action_set_scope,Some(independent));
        assert_eq!(final_doc.selected(&saved2),Some(walk));
        assert_eq!(bind.draft(&final_doc.document),Some(binding));
        assert_eq!(after.return_target(&action_set_editor::rows(&final_doc)),Some(Operation::AddLayer{parent:"Walk".into()}));
    }

    #[test]
    fn m56c_author_selection_route_preserves_only_rename_and_refreshes_own_active_key() {
        use action_set_editor::Operation;
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}
        }"#).unwrap();
        let key=Operation::AddLayer{parent:"Walk".into()}.edit(&mut doc,"Aux").unwrap();
        let old=base_rename_fixture(doc.clone(),11);
        let at=old.sets.iter().position(|s|s.name=="Walk").unwrap();
        let identity=old.identity(at).unwrap();
        let mut before=GameControllerConfig::default();
        before.active_action_set=at;
        before.action_set_scope=Some(identity.clone());
        before.action_set_history=vec![identity];
        let rename=Operation::RenameLayer{parent:"Walk".into(),key:key.clone()};
        rename.edit(&mut doc,"Later").unwrap();
        let observed=base_rename_fixture(LayoutDocument::parse(&doc.write()).unwrap(),12);

        assert!(!Request::author_readback_matches(&doc,&key,&observed,11,&observed.digest,&key));
        assert!(!Request::author_readback_matches(&doc,&key,&observed,12,&old.digest,&key));
        assert!(finish_author_selection(&PrivateSetOperation::Author(rename), || {
            let (next,index,refresh_active)=rename_selection_rebind(&old,&observed,&before,&before).unwrap();
            assert!(refresh_active);assert_eq!(index,at);
            assert_eq!(next.action_set_scope,observed.identity(at));
            assert_eq!(next.action_set_history,vec![observed.identity(at).unwrap()]);
            assert_eq!(observed.selected(&next),Some(at));true
        }, || panic!("title edit cannot be treated as explicit activation")));

        for op in [Operation::CopyBase{parent:"Walk".into()},
            Operation::Ordinary{parent:"Walk".into(),layer:Some(key),control:client::Control::A}] {
            assert!(finish_author_selection(&PrivateSetOperation::Author(op),
                || panic!("other author operations must not change routing"),||true));
        }
    }

    // Complements w43_private_action_set_editor_uses_stable_readback_and_retires_cancelled_proof:
    // exercise the real parsed receipt and the production config projection.

    #[test]
    fn m45s_layer_receipt_returns_selected_walk_to_ordinary_editor_and_view() {
        use client::pads::{NativeActivator, NativeCommand};

        let mut doc=LayoutDocument::automatic();
        let walk=doc.add_action_set("Walk").unwrap();
        let mut with_aux=doc.clone();
        let aux=with_aux.add_authored_layer(&walk,"Aux").unwrap();
        let mut final_doc=with_aux.clone();
        final_doc.remove_authored_layer(&walk,&aux).unwrap();
        let make=|doc:LayoutDocument,rev| {
            let mut ctx=base_rename_fixture(LayoutDocument::parse(&doc.write()).unwrap(),rev);
            ctx.scope=serde_json::json!({"scope_version":2,"owner":76561197960265735_u64,"account":7,"login_epoch":3,
                "game":42,"choice":&ctx.choice,"layout_sha256":&ctx.digest,"copy_sha256":"a".repeat(64),
                "device":{"id":"fake-pad","backend":"SDL3","generation":1,"epoch":"fixture","vendor":1,"product":2}});
            ctx
        };
        let mut ctx=make(doc,10);
        let index=ctx.sets.iter().position(|s|s.name==walk).unwrap();
        let identity=ctx.identity(index).unwrap();
        let program=NativeCommandProgram { commands:vec![NativeCommand{id:1,target:NativeTarget::Y,
            activator:NativeActivator::LongPress {hold_ms:300},subcommands:vec![NativeTarget::X]}]};
        let mut cfg=GameControllerConfig::default();
        cfg.active_action_set=index;
        cfg.action_set_scope=Some(identity.clone());
        cfg.action_set_history.push(identity.clone());
        cfg.native_bindings.push(NativeBindingGroup {scope:identity,entries:std::collections::BTreeMap::from([(NativeSource::LtSoft,NativeTarget::B)]),
            commands:std::collections::BTreeMap::from([(NativeSource::RtSoft,program.clone())]),menus:Default::default()});
        for (new,added) in [(make(with_aux,11),Some("Aux")),(make(final_doc,12),None)] {
            let groups=client::ActionSetSummary::layer_membership_native_groups(42,&walk,&aux,added,
                &ctx.document,&new.document,&ctx.scope,&new.scope,&cfg.native_bindings).unwrap();
            let mut changed=cfg.clone();changed.active_action_set=usize::MAX;
            assert!(rename_selection_rebind(&ctx,&new,&cfg,&changed).is_none());
            let (mut next,_,_)=rename_selection_rebind(&ctx,&new,&cfg,&cfg).unwrap();
            next.native_bindings=groups;
            let wire=serde_json::to_vec(&next).unwrap();
            cfg=serde_json::from_slice(&wire).unwrap();
            ctx=new;
            let at=ctx.selected(&cfg).expect("no fallback to the old fingerprint");
            assert_eq!(ctx.sets[at].name,walk);
            let selected=ctx.identity(at);
            assert_eq!(native_saved_program(&cfg,selected.as_ref(),NativeSource::RtSoft),Some(&program));
            assert_eq!(native_saved_target(&cfg,selected.as_ref(),NativeSource::LtSoft),Some(NativeTarget::B));
        }
    }

    #[test]
    fn w53_private_base_rename_rebinds_only_the_prior_verified_key() {
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "preset" { "id" "0" "name" "Walk" }
        }"#).unwrap();
        let mut doc = doc;
        let drive = doc.add_action_set("Drive").unwrap();
        doc.set_legacy_startup_set(Some(&drive)).unwrap();
        let old = base_rename_fixture(doc.clone(), 7);
        let walk = old.sets.iter().position(|row| row.name == "Walk").unwrap();
        let walk_proof = old.identity(walk).unwrap();
        let mut before = GameControllerConfig::default();
        before.active_action_set = walk;
        before.action_set_scope = Some(walk_proof.clone());
        before.action_set_history.push(walk_proof.clone());
        assert_eq!(old.selected(&before), Some(walk));

        for (target, title) in [(drive.as_str(), "Road"), ("Walk", "Hike")] {
            let mut changed = doc.clone();
            assert!(private_set_draft_valid(&old, &PrivateSetOperation::Rename(target.into()), title));
            changed.rename_action_set(target, title).unwrap();
            let readback = base_rename_fixture(changed, 8);
            let edited = private_set_receipt_index(&readback, 8, &readback.digest, target, title).unwrap();
            assert_eq!(readback.sets[edited].title, title);
            assert_eq!(readback.selected(&before), None, "old digest is no longer selection proof");
            let (saved, index, active) = rename_selection_rebind(&old, &readback, &before, &before).unwrap();
            assert_eq!(readback.sets[index].name, "Walk");
            assert_eq!(readback.selected(&saved), Some(index));
            assert!(active);
            assert_eq!(saved.active_action_set, index);
            assert_eq!(saved.action_set_scope, readback.identity(index));
            assert_eq!(saved.action_set_history, vec![readback.identity(index).unwrap()]);
            assert_eq!(saved.action_set_only, before.action_set_only);
            // Exercise the real controller config CAS and runtime receipt,
            // but never the process-global store or a real account path.
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("synthetic-config.json");
            let original = GameControllerConfigStore::default();
            let mut old_store = original.clone();
            assert!(old_store.set(42, before.clone()));
            commit_controller_config_at(&path, &original, &old_store).unwrap();
            let mut next = old_store.clone();
            assert!(next.set(42, saved));
            let bytes = std::fs::read(&path).unwrap();
            assert!(commit_controller_config_guarded_at(&path, &old_store, &next, || false).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            commit_controller_config_guarded_at(&path, &old_store, &next, || true).unwrap();
            assert_eq!(read_controller_config_strict(&path).unwrap(), next);
            assert!(client::ActionSetSummary::runtime_selection_readback(
                &path, 42, &readback.identity(index).unwrap(), index));
            assert!(!client::ActionSetSummary::runtime_selection_readback(&path, 42, &walk_proof, walk));
            assert_eq!(readback.document.custom_legacy_startup_set(), old.document.custom_legacy_startup_set());
            if target == drive.as_str() { assert_ne!(index, edited); }

            let missing = GameControllerConfig::default();
            assert!(rename_selection_rebind(&old, &readback, &missing, &missing).is_none());
            let mut lost = readback.clone();
            lost.scope.as_object_mut().unwrap().remove("device");
            assert!(rename_selection_rebind(&old, &lost, &before, &before).is_none());
            let mut ambiguous = readback.clone();
            ambiguous.sets.push(ambiguous.sets[index].clone());
            assert!(rename_selection_rebind(&old, &ambiguous, &before, &before).is_none());

            let mut concurrent = before.clone();
            concurrent.action_set_history.push(old.identity(old.sets.iter().position(|row| row.name == drive).unwrap()).unwrap());
            assert!(rename_selection_rebind(&old, &readback, &before, &concurrent).is_none());
            concurrent = before.clone();
            concurrent.active_action_set = walk + 1;
            assert!(rename_selection_rebind(&old, &readback, &before, &concurrent).is_none());
            concurrent = before.clone();
            concurrent.action_set_scope = None;
            assert!(rename_selection_rebind(&old, &readback, &before, &concurrent).is_none());

            let mut other_device = walk_proof.clone();
            other_device["device"] = serde_json::json!({"fixture": "other"});
            other_device["index"] = serde_json::json!(4);
            let mut historic = before.clone();
            historic.action_set_scope = Some(other_device.clone());
            historic.active_action_set = 4;
            historic.action_set_history.push(other_device);
            let (kept, index, active) = rename_selection_rebind(&old, &readback, &historic, &historic).unwrap();
            assert!(!active);
            assert_eq!(kept.active_action_set, historic.active_action_set);
            assert_eq!(kept.action_set_scope, historic.action_set_scope);
            assert_eq!(readback.selected(&kept), Some(index));
        }

        assert!(!private_set_draft_valid(&old, &PrivateSetOperation::Rename(drive), "walk"));
    }

    #[test]
    fn w53_private_new_layer_returns_to_exact_saved_key_not_add_again(){
        use action_set_editor::{Operation, AuthorRow};
        use crate::bigpicture::focus::{Focus,Scroller};
        let visit=Visit{owner:76561197960265729,game:42,opened:5};
        let choice=BindingChoice::Custom(client::LayoutId::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap());
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}
        }"#).unwrap();
        let op=Operation::AddLayer{parent:"Walk".into()};
        for name in ["First","Second","Third"] { op.edit(&mut doc,name).unwrap(); }
        let (_,sets)=client::parse_vdf_summary(&doc.write());
        let src=ActionSetContext{document:doc,digest:"before".into(),device:None,endpoint:None,sets,
            choice:choice.clone(),revision:6,scope:serde_json::json!({"game":42,"layout_sha256":"before"}),
            root:PathBuf::from("offline"),install:None,preferences:2,actor_login:4,ui_login:9};
        let proof=DisplayKey{visit,actor_login:4,ui_login:9,preferences:2,revision:6,root:src.root.clone(),
            copy:None,choice,selected:None,endpoint:None,roster:vec![],auto_source:None,personal_turn:None};
        let request=Request{proof:proof.clone(),source:src.clone(),op:PrivateSetOperation::Author(op.clone()),
            draft:"Nouvelle couche".into(),startup:None};
        let (plan,key)=request.author_plan(&op,&src).unwrap();
        let mut observed=src.clone();
        observed.document=LayoutDocument::parse(&plan.write()).unwrap();
        observed.sets=client::parse_vdf_summary(&observed.document.write()).1;
        observed.digest="after".into();observed.revision=7;observed.scope["layout_sha256"]="after".into();
        assert!(Request::author_readback_matches(&plan,&key,&observed,7,"after",&key));
        assert!(!Request::author_readback_matches(&plan,&key,&observed,6,"after",&key));
        assert!(!Request::author_readback_matches(&plan,&key,&observed,7,"after","another"));
        assert!(!Request::author_readback_matches(&plan,&key,&src,7,"after",&key));
        let PrivateSetResult::LayerAdded(layer)=request.author_success(&observed,key.clone())else{panic!("no layer receipt")};
        let mut rows=action_set_editor::rows(&observed);
        let target=Operation::RenameLayer{parent:"Walk".into(),key:key.clone()};
        // Captions may collide and checked rows can reorder; keys never do.
        for (_,label,_) in &mut rows { *label="same title".into(); }
        rows.reverse();
        assert_eq!(layer.resolve(&proof,visit,&observed,&rows),Some(target.clone()));
        assert!(layer.resolve(&proof,Visit{opened:6,..visit},&observed,&rows).is_none());
        let mut other=observed.clone();other.ui_login+=1;
        assert!(layer.resolve(&proof,visit,&other,&rows).is_none());
        other=observed.clone();other.scope["layout_sha256"]="different".into();
        assert!(layer.resolve(&proof,visit,&other,&rows).is_none());
        let mut missing=rows.clone();missing.retain(|(r,_,_)|r!=&target);
        assert!(layer.resolve(&proof,visit,&observed,&missing).is_none());
        let mut ambiguous=rows;ambiguous.push((target.clone(),"same title".into(),true));
        assert!(layer.resolve(&proof,visit,&observed,&ambiguous).is_none());

        for scale in [1.0_f32,1.5] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();let mut scroll=Scroller::default();
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(460.,210.));
            let id=Id::unique(("bp-private-author",visit.owner,visit.game,visit.opened,3u64,target.stable_id()));
            let mut accepted=0;
            for n in 0..5 {
                let mut activated=false;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    focus.begin(ui,None,n==0||n==4);
                    let y=340.*scale-scroll.pos;
                    let base=Rect::from_min_size(pos2(4.,y),vec2(440.,46.*scale));
                    let row=AuthorRow::measure(ui.painter(),base,scale,"Nouvelle couche / \u{65b0}\u{5c42}");
                    let control=cfg_paint::BindingRowControlLayout::compute(row.card,scale).inline_action_btn;
                    if n==0 {
                        focus.take_press();focus.suppress_drawer_pointer();
                        scroll.reveal(control.top(),control.bottom(),screen.height(),4.*scale);
                    }
                    let hit=focus.item(ui,id,control,screen,Place::Page);
                    row.paint(ui.painter(),scale,hit.focused,"Rename",cfg_paint::ControlVisualState::Normal,egui::Color32::WHITE);
                    activated=hit.activated && hit.response.as_ref().is_some_and(|r|editor_control_fully_visible(control,screen,r.rect));
                    focus.end(&[id],id);
                });
                textures.finish(&mut out);
                assert_eq!(activated,n==4);
                if activated {accepted+=1;}
                scroll.pos=scroll.target;
            }
            assert!(scroll.target>0.0);
            assert_eq!(accepted,1);
        }
    }



    #[test]
    fn m45s_committed_copy_receipt_is_consumed_once_and_anchors_exact_record() {
        let scope=PersonalScope{owner:7,app:42,device:PersonalDevice{id:"pad".into(),backend:"SDL3".into(),vendor:1,product:2}};
        let record=PersonalTemplate{id:11,revision:3,scope:scope.clone(),
            origin:PersonalOrigin{choice:BindingChoice::Auto,revision:1,document:LayoutDocument::automatic().write()},
            content:PersonalContent::Preview(GameControllerLayout::for_app(42,ControllerTemplateId::ALL[0]))};
        let phase=CopyPublication::default();
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        assert!(phase.begin());
        tx.send(CopyReply::Saved(record.clone())).unwrap(); // published and independently read, UI has not polled
        assert!(!phase.cancel()); // B
        assert!(!phase.cancel()); // Escape
        assert!(!phase.cancel()); // on-screen Cancel
        let receipt=rx.try_recv().unwrap();
        let opener=copy_receipt_opener(&receipt,&scope,true).unwrap();
        assert!(opener.matches(&record));
        let mut stale=record.clone();stale.revision-=1;assert!(!opener.matches(&stale));
        stale=record.clone();stale.id+=1;assert!(!opener.matches(&stale));
        assert!(rx.try_recv().is_err());
        for mut other in [scope.clone(),scope.clone(),scope.clone()].into_iter().enumerate() {
            match other.0 {0=>other.1.owner+=1,1=>other.1.app+=1,_=>other.1.device.id.push('2')}
            assert!(copy_receipt_opener(&receipt,&other.1,true).is_none());
        }
        assert!(copy_receipt_opener(&receipt,&scope,false).is_none()); // source generation retired
        assert!(copy_receipt_opener(&CopyReply::Failure(templates::PersonalCopyFailure::Unconfirmed),&scope,true).is_none());
    }

    #[test]
    fn m45s_copy_cancellation_has_one_publication_owner() {
        use std::sync::{mpsc, Arc};
        // The two channels independently release the final write and the UI poll.
        // B/Esc/Cancel share the same cancel_before_publication decision.
        for cancel_first in [true, false] {
            let phase = Arc::new(CopyPublication::default());
            let writer = phase.clone();
            let (go, start) = mpsc::channel();
            let (ready, published) = mpsc::channel();
            let (reply, poll) = mpsc::channel();
            let (deliver, delivery) = mpsc::channel();
            let job = std::thread::spawn(move || {
                start.recv().unwrap();
                let committed = writer.begin();
                ready.send(committed).unwrap();
                delivery.recv().unwrap();
                if committed { reply.send((42_u64, 11_u64, 3_u64)).unwrap(); }
                assert!(!writer.begin(), "a second write is never admissible");
            });
            if cancel_first { assert!(phase.cancel()); }
            go.send(()).unwrap();
            assert_eq!(published.recv().unwrap(), !cancel_first);
            assert_eq!(phase.cancel(), cancel_first, "cancel must not retire an already committed receipt");
            deliver.send(()).unwrap();
            job.join().unwrap();
            assert_eq!(poll.try_recv().ok(), if cancel_first { None } else { Some((42,11,3)) });
            assert!(poll.try_recv().is_err());
        }
    }

    #[test]
    fn m28u_duplicate_target_isolates_game_owner_device_and_rejects_ambiguous() {
        let scope_a = PersonalScope {
            owner: 7, app: 42,
            device: PersonalDevice { id: "pad-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 },
        };
        let mut other_game = scope_a.clone();
        other_game.app = 43;
        let mut other_owner = scope_a.clone();
        other_owner.owner = 8;
        let mut other_device = scope_a.clone();
        other_device.device.id = "pad-b".into();

        let make_doc = |id: u64, scope: &PersonalScope, title: &str| {
            let mut doc = LayoutDocument::automatic();
            doc.set_title(title);
            let raw = doc.write();
            PersonalTemplate {
                id, revision: 2, scope: scope.clone(),
                origin: PersonalOrigin { choice: BindingChoice::Community(99), revision: 1, document: raw.clone() },
                content: PersonalContent::Document(raw),
            }
        };

        let target = make_doc(1, &scope_a, "Straße");
        let foreign_game = make_doc(2, &other_game, "Straße");
        let foreign_owner = make_doc(3, &other_owner, "Straße");
        let foreign_device = make_doc(4, &other_device, "Straße");
        let builtin = ControllerTemplateId::ALL.into_iter().find(|id| snapshot_template_supported(*id)).unwrap();
        let preview = PersonalTemplate {
            id: 5, revision: 1, scope: scope_a.clone(),
            origin: PersonalOrigin { choice: BindingChoice::Auto, revision: 1, document: LayoutDocument::automatic().write() },
            content: PersonalContent::Preview(GameControllerLayout::for_app(scope_a.app, builtin)),
        };


        // A unique title across types is a collision, not an overwrite target.
        let official = TemplateCopySource::Official(builtin);
        assert!(official.can_overwrite(&preview));
        let same_named_doc = make_doc(7,&scope_a,builtin.name_en());
        assert!(!official.can_overwrite(&same_named_doc));
        assert!(matches!(find_duplicate_target(&[same_named_doc.clone()],&scope_a,builtin.name_en()),DuplicateMatch::Unique(_)));
        assert_eq!(find_duplicate_target(&[same_named_doc,preview.clone()],&scope_a,builtin.name_en()),DuplicateMatch::Ambiguous);
        let rows = vec![target.clone(), foreign_game, foreign_owner, foreign_device, preview.clone()];
        assert_eq!(find_duplicate_target(&rows, &scope_a, "STRAßE"), DuplicateMatch::Unique(target.clone()));
        assert_eq!(find_duplicate_target(&rows, &scope_a, builtin.name_en()), DuplicateMatch::Unique(preview));
        assert_eq!(find_duplicate_target(&rows, &scope_a, "Unrelated"), DuplicateMatch::None);
        assert_eq!(find_duplicate_target(&rows, &scope_a, " invalid"), DuplicateMatch::None);
        assert_eq!(find_duplicate_target(&rows, &other_game, "STRAßE"), DuplicateMatch::Unique(rows[1].clone()));

        let mut ambiguous = rows;
        ambiguous.push(make_doc(6, &scope_a, "STRAßE"));
        assert_eq!(find_duplicate_target(&ambiguous, &scope_a, "straße"), DuplicateMatch::Ambiguous);
    }

    fn w53_template_save_record(id: u64, title: &str) -> PersonalTemplate {
        let mut document = LayoutDocument::automatic();
        document.set_title(title);
        document.add_action_set("Walk").unwrap();
        let raw = document.write();
        PersonalTemplate {
            id, revision: 3,
            scope: PersonalScope {
                owner: 7, app: 42,
                device: PersonalDevice { id: "fixture-pad".into(), backend: "SDL3".into(), vendor: 1, product: 2 },
            },
            origin: PersonalOrigin { choice: BindingChoice::Community(99), revision: 4, document: raw.clone() },
            content: PersonalContent::Document(raw),
        }
    }

    #[test]
    fn w53_template_save_failure_cannot_rearm_an_ambiguous_name() {
        use templates::{PersonalCopyFailure::Unconfirmed, PersonalFailure::Unavailable};
        let old = w53_template_save_record(7, "Arena");
        let competing = w53_template_save_record(8, "ARENA");
        let reads = Cell::new(0);
        let writes = Cell::new(0);
        let result = overwrite_copy_with(&old.scope, &old, "Arena", || true, || {
            reads.set(reads.get() + 1);
            if reads.get() == 1 { Ok(vec![old.clone()]) }
            else { Ok(vec![old.clone(), competing.clone()]) }
        }, || {
            writes.set(writes.get() + 1);
            Err(Unavailable)
        });
        assert_eq!((reads.get(), writes.get()), (2, 1));
        assert_eq!(result, CopyReply::Failure(Unconfirmed));
        assert_eq!(find_duplicate_target(&[old.clone(), competing.clone()], &old.scope, "arena"),
            DuplicateMatch::Ambiguous);
        assert!(old.document().is_some() && competing.document().is_some());
    }

    #[test]
    fn w53_template_save_failure_cannot_rearm_after_source_changes_during_readback() {
        use templates::{PersonalCopyFailure::Unconfirmed, PersonalFailure::Unavailable};
        let old = w53_template_save_record(7, "Arena");
        let current = Cell::new(true);
        let reads = Cell::new(0);
        let result = overwrite_copy_with(&old.scope, &old, "Arena", || current.get(), || {
            reads.set(reads.get() + 1);
            if reads.get() == 2 { current.set(false); }
            Ok(vec![old.clone()])
        }, || Err(Unavailable));
        assert_eq!(reads.get(), 2);
        assert!(!current.get());
        assert_eq!(result, CopyReply::Failure(Unconfirmed));
    }

    #[test]
    fn w53_template_save_exact_retry_preserves_old_row_and_later_draft() {
        use templates::{PersonalCopyFailure::Retry, PersonalFailure::Unavailable};
        let old = w53_template_save_record(7, "Arena");
        let mut other_scope = w53_template_save_record(8, "ARENA");
        other_scope.scope.app += 1;
        let mut draft = old.document().unwrap();
        let added = draft.add_action_set("Drive").unwrap();
        let writes = Cell::new(0);
        let read = || Ok(vec![old.clone(), other_scope.clone()]);
        let first = overwrite_copy_with(&old.scope, &old, "Arena", || true, read, || {
            writes.set(writes.get() + 1);
            Err(Unavailable)
        });
        assert_eq!(first, CopyReply::Failure(Retry));
        assert_eq!(writes.get(), 1);
        assert_eq!(find_duplicate_target(&read().unwrap(), &old.scope, "arena"),
            DuplicateMatch::Unique(old.clone()));
        let confirm = OverwriteConfirm { existing: old.clone(), title: "Arena".into(), confirm_after: 10 };
        assert!(!confirm.deliberate(10));
        assert!(confirm.deliberate(11) && confirm.matches(&old.scope, "Arena"));
        let submitted = PersonalTemplate {
            revision: old.revision + 1, content: PersonalContent::Document(draft.write()), ..old.clone()
        };
        let retry = overwrite_copy_with(&old.scope, &old, "Arena", || true, read, || {
            writes.set(writes.get() + 1);
            Ok(submitted.clone())
        });
        assert_eq!(retry, CopyReply::Saved(submitted.clone()));
        assert_eq!(writes.get(), 2);
        assert_eq!(submitted.document().as_ref(), Some(&draft));
        assert!(client::parse_vdf_summary(&draft.write()).1.iter().any(|row| row.name == added && !row.is_layer));
        assert_ne!(old.document().as_ref(), Some(&draft));
    }

    #[test]
    fn m28u_overwrite_copy_checks_unique_target_read_failure_and_stale_lease() {
        use templates::PersonalCopyFailure::{Invalid, Retry, Stale, Unconfirmed};
        use templates::PersonalFailure;

        let scope = PersonalScope {
            owner: 7, app: 42,
            device: PersonalDevice { id: "pad-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 },
        };
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Arena");
        let raw = doc.write();
        let existing = PersonalTemplate {
            id: 11, revision: 2, scope: scope.clone(),
            origin: PersonalOrigin { choice: BindingChoice::Community(99), revision: 1, document: raw.clone() },
            content: PersonalContent::Document(raw),
        };
        let mut updated = existing.clone();
        updated.revision = 3;

        // Happy path CAS overwrite
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Ok(vec![existing.clone()]), || Ok(updated.clone())),
            CopyReply::Saved(updated.clone()),
        );

        // Pre-check read failure must never invoke write
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Err(PersonalFailure::Unavailable),
                || panic!("read failure must not attempt overwrite")),
            CopyReply::Failure(Retry),
        );

        // Target vanished or became ambiguous before write -> Stale, never writes
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Ok(Vec::new()),
                || panic!("missing target must not attempt overwrite")),
            CopyReply::Failure(Stale),
        );
        let mut second = existing.clone();
        second.id = 12;
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Ok(vec![existing.clone(), second.clone()]),
                || panic!("ambiguous duplicate must not attempt overwrite")),
            CopyReply::Failure(Stale),
        );

        // Write failure with exact old record still readable -> Retry
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Ok(vec![existing.clone()]),
                || Err(PersonalFailure::Unavailable)),
            CopyReply::Failure(Retry),
        );

        // Write failure when post-failure readback fails or sees changed record -> Unconfirmed
        let read_calls = Cell::new(0);
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || {
                    read_calls.set(read_calls.get() + 1);
                    if read_calls.get() == 1 { Ok(vec![existing.clone()]) } else { Err(PersonalFailure::Unavailable) }
                },
                || Err(PersonalFailure::Unavailable)),
            CopyReply::Failure(Unconfirmed),
        );

        // Conflict / Invalid map cleanly
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Ok(vec![existing.clone()]), || Err(PersonalFailure::Conflict)),
            CopyReply::Failure(Stale),
        );
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || true,
                || Ok(vec![existing.clone()]), || Err(PersonalFailure::Invalid)),
            CopyReply::Failure(Invalid),
        );

        // Revoked lease before start never reads or writes
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || false,
                || panic!("revoked lease must not read"),
                || panic!("revoked lease must not write")),
            CopyReply::Failure(Stale),
        );

        // Lease revoked right after write returns Unconfirmed, never Saved
        let alive = Cell::new(true);
        assert_eq!(
            overwrite_copy_with(&scope, &existing, "ARENA", || alive.get(),
                || Ok(vec![existing.clone()]),
                || { alive.set(false); Ok(updated.clone()) }),
            CopyReply::Failure(Unconfirmed),
        );
    }

    #[test]
    fn m28u_overwrite_confirm_frame_guard_scope_isolation_and_cancel_return() {
        let visit = Visit { owner: 7, game: 42, opened: 91 };
        let template = ControllerTemplateId::ALL.into_iter().find(|id| snapshot_template_supported(*id)).unwrap();
        let scope = PersonalScope {
            owner: visit.owner, app: visit.game,
            device: PersonalDevice { id: "fixture".into(), backend: "SDL3".into(), vendor: 1, product: 2 },
        };
        let mut other_game = scope.clone();
        other_game.app = 43;
        let existing = PersonalTemplate {
            id: 5, revision: 1, scope: scope.clone(),
            origin: PersonalOrigin { choice: BindingChoice::Auto, revision: 4, document: LayoutDocument::automatic().write() },
            content: PersonalContent::Preview(GameControllerLayout::for_app(scope.app, template)),
        };
        let confirm = OverwriteConfirm {
            existing,
            title: template.name_en().to_owned(),
            confirm_after: 10,
        };
        assert!(!confirm.deliberate(10));
        assert!(confirm.deliberate(11));
        assert!(confirm.matches(&scope, template.name_en()));
        assert!(!confirm.matches(&other_game, template.name_en()));
        assert!(!confirm.matches(&scope, "Edited Title"));

        let proof = Arc::new(PersonalProof {
            visit, scope, choice: BindingChoice::Auto, revision: 4,
            document: LayoutDocument::automatic(), endpoint: None, live_scope: serde_json::json!({}),
            actor_login: 11, ui_login: 12, preferences: 3, root: PathBuf::new(),
        });
        let mut picker = Picker {
            view: View::TemplatePreview(template), epoch: 9, displayed: Some(9),
            template_copy: Some(TemplateCopy {
                opener: TemplateCopyReturn { source: TemplateCopySource::Official(template), proof, epoch: 9, scroll: 220.0 },
                title: template.name_en().to_owned(), keyboard: None, after: 4,
                failure: Some(templates::PersonalCopyFailure::Duplicate),
                overwrite: Some(confirm), pending: None,
            }),
            ..Picker::default()
        };
        assert!(picker.back());
        assert!(picker.template_copy.is_none());
        assert!(picker.view == View::TemplatePreview(template));
        assert_eq!(picker.template_copy_return.as_ref().unwrap().scroll, 220.0);
        assert!(picker.back()); // duplicate Back before preview repaints
        assert!(picker.view == View::TemplatePreview(template));
        picker.switch(View::Templates);
        assert!(picker.template_copy_return.is_none());
    }

    #[test]
    fn m29g_back_paddles_official_copy_and_scoped_badge_use_selected_target() {
        let visit = Visit { owner: 7, game: 42, opened: 91 };
        let (vendor, product) = client::pads::emulation::EmulatedDevice::DeckUhid.usb_vid_pid();
        let mut proof = PersonalProof { visit, scope: PersonalScope { owner: visit.owner, app: visit.game,
            device: PersonalDevice { id: "fixture-handheld".into(), backend: "SDL3".into(), vendor, product }},
            choice: BindingChoice::Auto, revision: 4, document: LayoutDocument::automatic(),
            endpoint: None, live_scope: serde_json::json!({}), actor_login: 11, ui_login: 12,
            preferences: 3, root: PathBuf::new() };
        let template = ControllerTemplateId::GamepadWithCameraControls;
        let (origin, content) = TemplateCopySource::Official(template).payload(&proof);
        assert_eq!(TemplateCopySource::Official(template).overwrite_payload(&proof, template.name_en()),
            Some((origin.clone(), content.clone())), "copy and overwrite use the same selected rear target");
        assert!(TemplateCopySource::Official(template).overwrite_payload(&proof, "Other").is_none());
        let PersonalContent::Preview(mut snapshot) = content else { panic!("expected descriptive preview"); };
        assert_eq!(template_back_paddles_summary(snapshot.back_paddles.unwrap()),
            "L4: L3   R4: R3   L5: X   R5: A");
        assert_eq!(origin.document, proof.document.write());
        let mut row = PersonalTemplate { id: 1, revision: 1, scope: proof.scope.clone(), origin: origin.clone(),
            content: PersonalContent::Preview(snapshot.clone()) };
        let has_badge = |row| scoped_template_badges(&proof.scope, &origin, &[row]).contains(&template);
        assert!(has_badge(row.clone()));
        snapshot.back_paddles.as_mut().unwrap().r4 = client::pads::reorder::PaddleAction::B;
        row.content = PersonalContent::Preview(snapshot.clone());
        assert!(!has_badge(row.clone()), "a customized rear map is not the catalog preset");
        snapshot.back_paddles = None;
        row.content = PersonalContent::Preview(snapshot);
        assert!(has_badge(row), "legacy snapshots stay visible");

        proof.scope.device.product = 0;
        let (_, other) = TemplateCopySource::Official(template).payload(&proof);
        assert_eq!(other, PersonalContent::Preview(GameControllerLayout::for_app(visit.game, template)));
    }

    #[test]
    fn w52_template_copy_b_consumes_draft_before_leaving_the_original_preview() {
        let visit = Visit { owner: 7, game: 42, opened: 91 };
        let template = ControllerTemplateId::ALL.into_iter().find(|id| snapshot_template_supported(*id)).unwrap();
        let proof = Arc::new(PersonalProof { visit,
            scope: PersonalScope { owner: visit.owner, app: visit.game,
                device: PersonalDevice { id: "fixture".into(), backend: "SDL3".into(), vendor: 1, product: 2 }},
            choice: BindingChoice::Auto, revision: 4, document: LayoutDocument::automatic(),
            endpoint: None, live_scope: serde_json::json!({}), actor_login: 11, ui_login: 12,
            preferences: 3, root: PathBuf::new() });
        let mut picker = Picker { view: View::TemplatePreview(template), epoch: 9, displayed: Some(9),
            template_copy: Some(TemplateCopy {
                opener: TemplateCopyReturn { source: TemplateCopySource::Official(template), proof, epoch: 9, scroll: 135.0 },
                title: "fixture".into(), keyboard: None, after: 4,
                failure: Some(templates::PersonalCopyFailure::Retry), overwrite: None, pending: None,
            }), ..Picker::default() };
        assert!(picker.back());
        assert!(picker.template_copy.is_none());
        assert!(picker.view == View::TemplatePreview(template));
        assert_eq!(picker.template_copy_return.as_ref().unwrap().scroll, 135.0);
        assert!(picker.back()); // duplicate B before this preview repaints
        assert!(picker.view == View::TemplatePreview(template));
        picker.switch(View::Templates);
        assert!(picker.template_copy_return.is_none());
    }

    #[test]
    fn m27z_personal_record_opener_preserves_saved_record_on_back() {
        let scope = PersonalScope {
            owner: 7, app: 42,
            device: PersonalDevice { id: "fixture".into(), backend: "SDL3".into(), vendor: 1, product: 2 },
        };
        let record = PersonalTemplate {
            id: 99, revision: 3, scope: scope.clone(),
            origin: PersonalOrigin { choice: BindingChoice::Auto, revision: 1, document: LayoutDocument::automatic().write() },
            content: PersonalContent::Document(LayoutDocument::automatic().write()),
        };
        let mut picker = Picker {
            view: View::PersonalTemplates,
            personal_record: Some(record.clone()),
            personal_record_opener: Some(PersonalRecordOpener {
                scope, id: record.id, revision: record.revision, scroll: 0.0,
            }),
            ..Picker::default()
        };
        assert!(picker.back());
        assert!(picker.view == View::PersonalTemplates && picker.personal_record.is_none());
        let anchor = picker.return_personal_record.as_ref().expect("saved record return anchor");
        assert!(anchor.matches(&record));
        assert!(picker.back(), "duplicate Back before list repaint must be consumed");
        assert!(picker.view == View::PersonalTemplates);
    }

    #[test]
    fn w52_personal_copy_retry_needs_exact_old_record_and_second_press() {
        use templates::PersonalFailure::{Conflict, Invalid, Unavailable};
        let mut draft = LayoutDocument::automatic();
        draft.set_binding(client::Control::LB, &client::Output::Pad(client::Control::X));
        let before = draft.clone();

        let attempts = Cell::new(0);
        let save = || {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 { Err(Unavailable) } else { Ok(draft.write()) }
        };
        assert_eq!(save_copy(save, || true), CopySave::Retry);
        assert_eq!(attempts.get(), 1); // no implicit repeat
        assert_eq!(draft, before);
        assert_eq!(save_copy(save, || panic!("verified write needs no second read")), CopySave::Saved(before.write()));
        assert_eq!(attempts.get(), 2);
        assert_eq!(save_copy(|| Err::<(), _>(Unavailable), || false), CopySave::Retire);
        assert_eq!(save_copy(|| Err::<(), _>(Conflict), || panic!("stale record")), CopySave::Retire);
        assert_eq!(save_copy(|| Err::<(), _>(Invalid), || panic!("invalid payload")), CopySave::Retire);
    }

    #[test]
    fn m24z_copy_projection_requires_visible_bindings_name_and_one_unique_key(){
        let mut d=LayoutDocument::parse(r#""controller_mappings"{
            "group"{"id" "8" "mode" "four_buttons" "inputs"{"button_a"{
                "activators"{"Full_Press"{"bindings"{"binding" "xinput_button Y"}}}}}}
            "preset"{"id" "0" "name" "Walk" "group_source_bindings"{"8" "button_diamond active"}}
        }"#).unwrap();
        let key=d.copy_action_set("Walk","Independent").unwrap();
        let reopened=LayoutDocument::parse(&d.write()).unwrap();
        let (_,mut rows)=client::parse_vdf_summary(&reopened.write());
        assert!(!rows.iter().find(|r| r.name=="Walk").unwrap().bindings.is_empty());
        assert!(copy_projection_matches(&rows,"Walk",&key,"Independent"));
        assert!(!copy_projection_matches(&rows,"Walk",&key,"Wrong"));
        let i=rows.iter().position(|r|r.name==key).unwrap();
        let original=rows[i].clone();
        rows[i].bindings.clear();assert!(!copy_projection_matches(&rows,"Walk",&key,"Independent"));
        rows[i]=original.clone();rows.push(original);
        assert!(!copy_projection_matches(&rows,"Walk",&key,"Independent"));
    }

    #[test]
    fn w52_private_action_input_invalidation_does_not_wait_for_fake_storage(){
        use std::sync::Barrier;
        let (input,invalidate)=Input::test_pair();let stamp=input.stamp();
        let lease=Arc::new(Lease::new(Some((input.clone(),stamp)),None));
        let (send,recv)=mpsc::sync_channel::<Arc<Lease>>(1);
        let entered=Arc::new(Barrier::new(2));let release=Arc::new(Barrier::new(2));
        let writes=Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (e,r,w)=(entered.clone(),release.clone(),writes.clone());
        let worker=std::thread::spawn(move||{
            let job=recv.recv().unwrap();e.wait();r.wait(); // deliberately slow stage
            if job.current(){w.fetch_add(1,Ordering::Relaxed);}
        });
        assert!(input.if_current(stamp,||send.try_send(lease.clone()).is_ok()).unwrap());
        // UI returns before fake storage, then grants retained pass.
        lease.allow();entered.wait();
        invalidate(crate::odin_resume::Action::PrepareForSleep);
        assert!(!lease.current());release.wait();worker.join().unwrap();
        assert_eq!(writes.load(Ordering::Relaxed),0);
        assert!(input.if_current::<()>(stamp,||panic!("stale confirmation must not enqueue")).is_none());
    }
    #[test]
    fn w52_private_action_discarded_origin_never_releases_fake_worker(){
        let ctx=egui::Context::default();install(&ctx);
        ctx.options_mut(|o|o.max_passes=std::num::NonZeroUsize::new(2).unwrap());
        let retired=Arc::new(Lease::new(None,None));
        let (tx,rx)=mpsc::sync_channel(1);
        let mut out=ctx.run_ui(Default::default(),|ui|{
            let ctx=ui.ctx();
            if ctx.current_pass_index()==0{
                ACTIVE.with(|slot|*slot.borrow_mut()=Some(Witness{
                    lease:Arc::downgrade(&retired),authorize:tx.clone(),viewport:ctx.viewport_id(),
                    origin_frame:ctx.cumulative_frame_nr(),origin_proven:false,
                    frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr(),
                }));
                ctx.request_discard("synthetic stale confirmation");
            }
        });
        crate::test_textures::finish_frame(&ctx,&mut out);assert_eq!(out.platform_output.num_completed_passes,2);
        assert!(!retired.current());assert!(rx.try_recv().is_err());
        let accepted=Arc::new(Lease::new(None,None));
        let (tx,rx)=mpsc::sync_channel(1);
        let (mut origin_frame,mut origin_pass)=(0,0);
        let mut out=ctx.run_ui(Default::default(),|ui|{
            let ctx=ui.ctx();origin_frame=ctx.cumulative_frame_nr();origin_pass=ctx.cumulative_pass_nr();
            ACTIVE.with(|slot|*slot.borrow_mut()=Some(Witness{
                lease:Arc::downgrade(&accepted),authorize:tx.clone(),viewport:ctx.viewport_id(),
                origin_frame,origin_proven:false,frame:origin_frame,pass:origin_pass,
            }));
        });
        crate::test_textures::finish_frame(&ctx,&mut out);assert!(!accepted.current());assert!(rx.try_recv().is_err());
        let mut out=ctx.run_ui(Default::default(),|ui|{
            let ctx=ui.ctx();
            assert_eq!(origin_frame.checked_add(1),Some(ctx.cumulative_frame_nr()));
            assert_eq!(origin_pass.checked_add(1),Some(ctx.cumulative_pass_nr()));
            ACTIVE.with(|slot|*slot.borrow_mut()=Some(Witness{
                lease:Arc::downgrade(&accepted),authorize:tx.clone(),viewport:ctx.viewport_id(),
                origin_frame,origin_proven:true,frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr(),
            }));
        });
        crate::test_textures::finish_frame(&ctx,&mut out);assert!(accepted.current());assert!(rx.try_recv().is_ok());
        // An actual next frame without the private owner immediately retires
        // the pending authorization, not merely after the safety deadline.
        let mut out=ctx.run_ui(Default::default(),|_|{});crate::test_textures::finish_frame(&ctx,&mut out);
        assert!(!accepted.current());assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w52_private_action_single_flight_and_retained_pass_lease(){
        let (input,invalidate)=Input::test_pair();
        let old=Arc::new(Lease::new(Some((input.clone(),input.stamp())),None));
        assert!(!old.current());old.allow();assert!(old.current());old.hold();assert!(!old.current());
        old.retire();old.allow();assert!(!old.current());
        invalidate(crate::odin_resume::Action::Resume);
        let fresh=Arc::new(Lease::new(Some((input.clone(),input.stamp())),None));
        let token=Worker::acquire().unwrap();assert!(Worker::acquire().is_none());
        fresh.allow();assert!(fresh.current());
        let mut writes=0;let (tx,rx)=mpsc::sync_channel(1);
        assert!(input.if_current(input.stamp(),||tx.try_send(fresh.clone()).is_ok()).unwrap());
        assert!(tx.try_send(fresh).is_err());
        if rx.try_recv().unwrap().current(){writes+=1;}
        assert!(rx.try_recv().is_err());assert_eq!(writes,1);
        drop(token);assert!(Worker::acquire().is_some());
    }
}

#[cfg(test)]
#[test]
fn w52_personal_and_community_set_review_never_mixes_neighbor_bindings() {
    let mut first=Preview::new(LayoutDocument::automatic());
    first.action_sets=vec![
        client::ActionSetSummary {name:"first".into(),title:"Twin".into(),is_layer:false,
            bindings:vec![("button_a".into(),"press".into(),vec!["first-only".into()])]},
        client::ActionSetSummary {name:"layer".into(),title:"Twin".into(),is_layer:true,
            bindings:vec![("button_b".into(),"press".into(),vec!["second-only".into()])]},
    ];
    assert!(selected_review_lines(&first,0).is_empty());
    let a=selected_review_lines(&first,1).join(" ");
    let b=selected_review_lines(&first,2).join(" ");
    assert!(a.contains("first-only") && !a.contains("second-only"));
    assert!(b.contains("second-only") && !b.contains("first-only"));
    assert!(a.contains(t!("Action Set")) && b.contains(t!("Layer")));
    assert!(selected_review_lines(&first,3).is_empty());
    let mut replacement=Preview::new(LayoutDocument::automatic());
    replacement.action_sets.clear();
    assert!(selected_review_lines(&replacement,1).is_empty());
}
