//! Explicitly scoped notification settings for the authenticated owner's
//! own wishlist categories. Category names are private display text: no
//! Event, serialization, Debug detail, QA or screen-reader export.
use crate::{State, state::Phase};
use model::SteamId;
use std::{
    fmt,
    sync::{Arc, Mutex, Weak, atomic::{AtomicU64, Ordering}},
};
use tokio::sync::{oneshot, watch};

pub(crate) fn current_owner(state: &State) -> Option<(SteamId,u64)> {
    (state.online() && state.phase == Phase::LoggedIn && state.steam_id != 0
        && state.launch_epoch != 0 && !state.account.is_empty() && state.account != "demo")
        .then_some((state.steam_id,state.launch_epoch))
}

pub(crate) fn next_request() -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Ordering::Relaxed,Ordering::Relaxed,|id|id.checked_add(1)).ok()
}

#[derive(Clone, PartialEq, Eq)]
pub struct WishlistCategory {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) item_count: u32,
    pub(crate) notification_opt_in: bool,
}

impl fmt::Debug for WishlistCategory {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {
        f.write_str("WishlistCategory(<private>)")
    }
}

impl WishlistCategory {
    pub fn id(&self)->u64 { self.id }
    /// Private text for visible, current owner's category label only. Do not
    /// pass to logs, Debug, accessibility/reader, QA, telemetry or artifacts.
    pub fn name_for_current_visual_ui(&self)->&str { &self.name }
    pub fn item_count(&self)->u32 { self.item_count }
    pub fn notification_opt_in(&self)->bool { self.notification_opt_in }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Scope {
    pub(crate) owner:SteamId,
    pub(crate) epoch:u64,
    pub(crate) transport:u64,
}
impl Scope {
    pub(crate) fn new(owner:SteamId,epoch:u64,transport:u64,live:bool)->Option<Self> {
        (live && owner!=0 && epoch!=0).then_some(Self{owner,epoch,transport})
    }
    pub(crate) fn belongs(self,owner:SteamId,epoch:u64)->bool {
        self.owner==owner && self.epoch==epoch
    }
}

#[derive(Clone)]
pub struct WishlistCategorySnapshot {
    pub(crate) scope:Scope,
    pub(crate) view_id:u64,
    pub(crate) request_id:u64,
    pub(crate) rows:Arc<[WishlistCategory]>,
    pub(crate) view_lease:Weak<()>,
    pub(crate) witness:Weak<()>,
}
impl fmt::Debug for WishlistCategorySnapshot {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {
        f.debug_struct("WishlistCategorySnapshot").field("count",&self.rows.len()).finish_non_exhaustive()
    }
}
impl WishlistCategorySnapshot {
    pub fn owner(&self)->SteamId { self.scope.owner }
    pub fn login_epoch(&self)->u64 { self.scope.epoch }
    /// Opaque request correlator, not a category ID or account identity.
    pub fn request_id(&self)->u64 { self.request_id }
    pub fn is_current(&self,state:&State)->bool {
        current_owner(state).is_some_and(|(owner,epoch)|self.scope.belongs(owner,epoch))
            && self.view_lease.strong_count()!=0 && self.witness.strong_count()!=0
    }
    /// Expose private names only through a current owner/visit proof.
    pub fn categories(&self,state:&State)->Option<&[WishlistCategory]> {
        self.is_current(state).then_some(self.rows.as_ref())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WishlistCategoryEdit {
    /// Flip exactly one real service-provided ID. No synthetic "All" ID.
    Flip(u64),
    /// The official All gesture disables only currently opted-in categories.
    DisableAllOptedIn,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WishlistCategoryError {
    NotCurrent,
    Busy,
    StaleSnapshot,
    /// Unsupported, refused, missing result or unreachable service: never an empty set.
    ReadUnavailable,
    InvalidReply,
    TooLarge,
    TimedOut,
    /// The write may have reached the service. Never retry it automatically.
    WriteUnconfirmed,
    ReadbackMismatch,
}
pub type WishlistCategoryResult=Result<WishlistCategorySnapshot,WishlistCategoryError>;

#[derive(Clone, Debug)]
pub enum WishlistCategoryReadout {
    Loading,
    Saving,
    Ready(WishlistCategorySnapshot),
    Unavailable(WishlistCategoryError),
}

/// Keep exactly one watch while this UI visit is current. Dropping it
/// revokes every copied snapshot immediately; this handle is not Clone.
pub struct WishlistCategoryWatch {
    pub(crate) id:u64,
    pub(crate) owner:SteamId,
    pub(crate) epoch:u64,
    pub(crate) lease:Arc<()>,
    rx:watch::Receiver<WishlistCategoryReadout>,
}
impl WishlistCategoryWatch {
    pub fn readout(&self,state:&State)->WishlistCategoryReadout {
        if current_owner(state)!=Some((self.owner,self.epoch)) {
            return WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent);
        }
        let value=self.rx.borrow().clone();
        if self.rx.has_changed().is_err()&&!matches!(&value,WishlistCategoryReadout::Unavailable(_)) {
            return WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent);
        }
        if matches!(&value,WishlistCategoryReadout::Ready(snapshot) if !snapshot.is_current(state)) {
            WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent)
        }else{value}
    }
    pub fn owner(&self)->SteamId { self.owner }
    pub fn login_epoch(&self)->u64 { self.epoch }
    pub fn view_id(&self)->u64 { self.id }
}

pub(crate) enum Intent {
    Watch {
        id:u64,owner:SteamId,epoch:u64,lease:Weak<()>,
        tx:watch::Sender<WishlistCategoryReadout>,
    },
    Set {
        id:u64,snapshot:WishlistCategorySnapshot,edit:WishlistCategoryEdit,
        reply:oneshot::Sender<WishlistCategoryResult>,
    },
}

/// Hidden single-claim command envelope. Cloning a queued command cannot
/// repeat its read or write. No private strings enter the command's Debug.
#[doc(hidden)]
#[derive(Clone)]
pub struct WishlistCategoryRequest(Arc<Mutex<Option<Intent>>>);

impl WishlistCategoryRequest {
    pub(crate) fn watch(state:&State)->Option<(Self,WishlistCategoryWatch)> {
        let (owner,epoch)=current_owner(state)?;
        let id=next_request()?;
        let lease=Arc::new(());
        let (tx,rx)=watch::channel(WishlistCategoryReadout::Loading);
        let request=Self::new(Intent::Watch{id,owner,epoch,lease:Arc::downgrade(&lease),tx});
        Some((request,WishlistCategoryWatch{id,owner,epoch,lease,rx}))
    }
    pub(crate) fn set(state:&State,view:&WishlistCategoryWatch,snapshot:&WishlistCategorySnapshot,
        edit:WishlistCategoryEdit)->Option<(Self,oneshot::Receiver<WishlistCategoryResult>)> {
        if view.rx.has_changed().is_err() || !snapshot.is_current(state) || current_owner(state)!=Some((view.owner,view.epoch))
            || snapshot.view_id!=view.id || !Weak::ptr_eq(&snapshot.view_lease,&Arc::downgrade(&view.lease))
            || !edit.has_change(&snapshot.rows) {return None;}
        let id=next_request()?;
        let (reply,rx)=oneshot::channel();
        Some((Self::new(Intent::Set{id,snapshot:snapshot.clone(),edit,reply}),rx))
    }
    fn new(intent:Intent)->Self {Self(Arc::new(Mutex::new(Some(intent))))}
    pub(crate) fn take(&self)->Option<Intent>{self.0.lock().ok()?.take()}
    pub(crate) fn reject(self){if let Some(intent)=self.take(){reject(intent,WishlistCategoryError::NotCurrent);}}
}
pub(crate) fn reject(intent:Intent,error:WishlistCategoryError) {
    match intent {
        Intent::Watch{tx,..}=>{tx.send_replace(WishlistCategoryReadout::Unavailable(error));}
        Intent::Set{reply,..}=>{let _=reply.send(Err(error));}
    }
}

impl WishlistCategoryEdit {
    pub(crate) fn has_change(self,rows:&[WishlistCategory])->bool {
        match self {
            Self::Flip(id)=>id!=0 && id!=u64::MAX && rows.iter().any(|r|r.id==id),
            Self::DisableAllOptedIn=>rows.iter().any(|r|r.notification_opt_in),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Link;
    fn state()->State {
        let mut state=State::default();
        state.link=Link::Online;state.phase=Phase::LoggedIn;state.steam_id=42;
        state.launch_epoch=7;state.account="synthetic".into();state
    }
    #[test]
    fn w52_wishlist_category_view_and_command_leases_redact_and_revoke() {
        let mut state=state();
        let (request,view)=WishlistCategoryRequest::watch(&state).unwrap();
        let duplicate=request.clone();
        let Intent::Watch{id,owner,epoch,lease,tx}=request.take().unwrap()else{panic!("watch")};
        assert!(duplicate.take().is_none());
        let witness=Arc::new(());
        let snapshot=WishlistCategorySnapshot{scope:Scope::new(owner,epoch,0,true).unwrap(),
            view_id:id,request_id:id,view_lease:lease,witness:Arc::downgrade(&witness),
            rows:vec![WishlistCategory{id:9,name:"PRIVATE-SYNTHETIC-NAME".into(),item_count:1,notification_opt_in:true}].into()};
        assert!(snapshot.is_current(&state));
        assert!(!format!("{:?}",snapshot).contains("PRIVATE-SYNTHETIC-NAME"));
        assert!(!format!("{:?}",snapshot.categories(&state).unwrap()[0]).contains("PRIVATE-SYNTHETIC-NAME"));
        assert!(WishlistCategoryRequest::set(&state,&view,&snapshot,WishlistCategoryEdit::Flip(0)).is_none());
        assert!(WishlistCategoryRequest::set(&state,&view,&snapshot,WishlistCategoryEdit::Flip(u64::MAX)).is_none());
        let (cmd,_rx)=WishlistCategoryRequest::set(&state,&view,&snapshot,WishlistCategoryEdit::Flip(9)).unwrap();
        assert!(cmd.take().is_some() && cmd.clone().take().is_none());
        state.launch_epoch+=1;assert!(!snapshot.is_current(&state));state.launch_epoch-=1;
        let (_other,other)=WishlistCategoryRequest::watch(&state).unwrap();
        assert!(WishlistCategoryRequest::set(&state,&other,&snapshot,WishlistCategoryEdit::Flip(9)).is_none());
        drop(view);
        assert!(!snapshot.is_current(&state));assert!(snapshot.categories(&state).is_none());
        assert!(WishlistCategoryRequest::set(&state,&other,&snapshot,WishlistCategoryEdit::DisableAllOptedIn).is_none());
        drop(tx);
        let (never_dispatched,orphan)=WishlistCategoryRequest::watch(&state).unwrap();
        drop(never_dispatched);
        assert!(matches!(orphan.readout(&state),WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent)));
    }
}
