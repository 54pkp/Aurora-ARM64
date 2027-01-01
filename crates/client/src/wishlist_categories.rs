//! Explicitly scoped notification settings for the authenticated owner's
//! own wishlist categories. Category names are private display text: no
//! Event, serialization, Debug detail, QA or screen-reader export.
use crate::{State, state::Phase};
use model::{AppId, SteamId};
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

/// Bounds the explicit owner-only read. An incomplete oversized wishlist
/// stays unavailable rather than being projected as (partially) empty.
pub(crate) const MAX_MEMBER_APPS: usize = 96;

#[derive(Clone)]
pub(crate) struct MembershipSource {
    pub(crate) app_ids: Arc<[AppId]>,
    ticket: Weak<()>,
    connection: u64,
}

impl MembershipSource {
    fn ids(state: &State) -> Option<Vec<AppId>> {
        let wishlist = state.wishlist.as_ref()?;
        if wishlist.len() > MAX_MEMBER_APPS { return None; }
        let mut ids: Vec<_> = wishlist.iter().map(|&(id, _)| id).collect();
        ids.sort_unstable();
        (!ids.contains(&0) && ids.windows(2).all(|pair| pair[0] != pair[1])).then_some(ids)
    }

    fn from_state(state: &State) -> Option<Self> {
        Some(Self {
            app_ids: Self::ids(state)?.into(),
            ticket: Arc::downgrade(&state.wishlist_ticket()?),
            connection: state.store_preferences_connection()?,
        })
    }

    pub(crate) fn live(&self) -> bool { self.ticket.strong_count()!=0 }

    fn is_current(&self, state: &State) -> bool {
        state.store_preferences_connection() == Some(self.connection)
            && state.wishlist_ticket().is_some_and(|ticket| self.ticket.ptr_eq(&Arc::downgrade(&ticket)))
            && Self::ids(state).is_some_and(|ids| ids.as_slice() == self.app_ids.as_ref())
    }
}

#[derive(Clone)]
pub(crate) struct Membership {
    pub(crate) source: MembershipSource,
    pub(crate) groups: Arc<std::collections::BTreeMap<u64, Vec<AppId>>>,
}

#[derive(Clone)]
pub struct WishlistCategorySnapshot {
    pub(crate) scope:Scope,
    pub(crate) view_id:u64,
    pub(crate) request_id:u64,
    pub(crate) rows:Arc<[WishlistCategory]>,
    pub(crate) view_lease:Weak<()>,
    pub(crate) witness:Weak<()>,
    pub(crate) membership:Option<Membership>,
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
            && self.membership.as_ref().is_none_or(|proof| proof.source.is_current(state))
    }
    /// None is absent/stale evidence. Some(&[]) is a proved empty category.
    pub fn member_app_ids(&self, state: &State, category_id: u64) -> Option<&[AppId]> {
        if !self.is_current(state) { return None; }
        self.membership.as_ref()?.groups.get(&category_id).map(Vec::as_slice)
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
    membership_source:Option<MembershipSource>,
}
impl WishlistCategoryWatch {
    pub fn readout(&self,state:&State)->WishlistCategoryReadout {
        if current_owner(state)!=Some((self.owner,self.epoch))
            || self.membership_source.as_ref().is_some_and(|source|!source.is_current(state))
        {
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
        membership:Option<MembershipSource>,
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
        Self::watch_inner(state, None)
    }
    pub(crate) fn watch_membership(state:&State)->Option<(Self,WishlistCategoryWatch)> {
        Self::watch_inner(state, Some(MembershipSource::from_state(state)?))
    }
    fn watch_inner(state:&State, membership:Option<MembershipSource>)->Option<(Self,WishlistCategoryWatch)> {
        let (owner,epoch)=current_owner(state)?;
        let id=next_request()?;
        let lease=Arc::new(());
        let (tx,rx)=watch::channel(WishlistCategoryReadout::Loading);
        let membership_source=membership.clone();
        let request=Self::new(Intent::Watch{id,owner,epoch,lease:Arc::downgrade(&lease),tx,membership});
        Some((request,WishlistCategoryWatch{id,owner,epoch,lease,rx,membership_source}))
    }
    pub(crate) fn set(state:&State,view:&WishlistCategoryWatch,snapshot:&WishlistCategorySnapshot,
        edit:WishlistCategoryEdit)->Option<(Self,oneshot::Receiver<WishlistCategoryResult>)> {
        if view.rx.has_changed().is_err() || !snapshot.is_current(state) || current_owner(state)!=Some((view.owner,view.epoch))
            || snapshot.view_id!=view.id || !Weak::ptr_eq(&snapshot.view_lease,&Arc::downgrade(&view.lease))
            || snapshot.membership.is_some() || !edit.has_change(&snapshot.rows) {return None;}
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
    fn m28v_wishlist_membership_rejects_offline_foreign_and_late_results() {
        let mut state=state();
        state.catalog_license_epoch=state.launch_epoch;
        state.connection_attempt_floor=11;
        state.wishlist=Some(vec![(9,3),(7,4)]);
        let ticket=Arc::new(());
        state.wishlist_status=crate::WishlistStatus::Ready(ticket.clone());
        let (req,view)=WishlistCategoryRequest::watch_membership(&state).unwrap();
        let Intent::Watch{id,owner,epoch,lease,tx,membership:Some(source)}=req.take().unwrap()
            else{panic!("expected a member read")};
        assert_eq!(&*source.app_ids,&[7,9]);
        let witness=Arc::new(());
        let snapshot=WishlistCategorySnapshot{scope:Scope::new(owner,epoch,0,true).unwrap(),
            view_id:id,request_id:id,view_lease:lease,witness:Arc::downgrade(&witness),
            rows:vec![WishlistCategory{id:3,name:"Synthetic".into(),item_count:1,notification_opt_in:false},
                      WishlistCategory{id:5,name:"Synthetic".into(),item_count:0,notification_opt_in:false}].into(),
            membership:Some(Membership{source,groups:Arc::new([(3,vec![7]),(5,vec![])].into())})};
        tx.send_replace(WishlistCategoryReadout::Ready(snapshot.clone()));
        assert_eq!(snapshot.member_app_ids(&state,3),Some(&[7][..]));
        assert_eq!(snapshot.member_app_ids(&state,5),Some(&[][..]));
        assert_eq!(snapshot.member_app_ids(&state,999),None);
        assert!(WishlistCategoryRequest::set(&state,&view,&snapshot,WishlistCategoryEdit::Flip(3)).is_none());

        state.link=Link::Offline;
        assert!(snapshot.member_app_ids(&state,3).is_none());
        assert!(WishlistCategoryRequest::watch_membership(&state).is_none());
        state.link=Link::Online;
        state.steam_id=80;
        assert!(snapshot.member_app_ids(&state,3).is_none());
        state.steam_id=42;
        state.connection_attempt_floor=12;
        assert!(snapshot.member_app_ids(&state,3).is_none());
        state.connection_attempt_floor=11;
        state.wishlist=Some(vec![(9,3),(10,4)]);
        assert!(snapshot.member_app_ids(&state,3).is_none());
        state.wishlist=Some(vec![(9,3),(7,4)]);
        // Same IDs going A-B-A do not revive a result after a new proof.
        state.wishlist_status=crate::WishlistStatus::Ready(Arc::new(()));
        assert!(matches!(view.readout(&state),WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent)));
        state.wishlist=Some((1..=MAX_MEMBER_APPS as u32+1).map(|id|(id,0)).collect());
        assert!(WishlistCategoryRequest::watch_membership(&state).is_none());
    }

    #[test]
    fn w52_wishlist_category_view_and_command_leases_redact_and_revoke() {
        let mut state=state();
        let (request,view)=WishlistCategoryRequest::watch(&state).unwrap();
        let duplicate=request.clone();
        let Intent::Watch{id,owner,epoch,lease,tx,membership:_}=request.take().unwrap()else{panic!("watch")};
        assert!(duplicate.take().is_none());
        let witness=Arc::new(());
        let snapshot=WishlistCategorySnapshot{scope:Scope::new(owner,epoch,0,true).unwrap(),
            view_id:id,request_id:id,view_lease:lease,witness:Arc::downgrade(&witness),membership:None,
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

    #[test]
    fn membership_visit_keeps_failed_remove_unconfirmed_until_a_new_ready_proof() {
        use crate::{Event, WishlistStatus};

        fn watch(state: &State) -> (
            WishlistCategoryWatch,
            watch::Sender<WishlistCategoryReadout>,
            WishlistCategorySnapshot,
            Arc<()>,
        ) {
            let (request, view) = WishlistCategoryRequest::watch_membership(state).unwrap();
            let Intent::Watch {
                id, owner, epoch, lease, tx, membership: Some(source),
            } = request.take().unwrap() else { panic!("expected a membership watch") };
            let witness = Arc::new(());
            let snapshot = WishlistCategorySnapshot {
                scope: Scope::new(owner, epoch, 11, true).unwrap(),
                view_id: id,
                request_id: id,
                view_lease: lease,
                witness: Arc::downgrade(&witness),
                rows: vec![
                    WishlistCategory { id: 3, name: "Synthetic".into(), item_count: 1, notification_opt_in: false },
                    WishlistCategory { id: 5, name: "Synthetic".into(), item_count: 0, notification_opt_in: false },
                ].into(),
                membership: Some(Membership {
                    source,
                    groups: Arc::new([(3, vec![7]), (5, vec![])].into()),
                }),
            };
            (view, tx, snapshot, witness)
        }

        let mut state = state();
        state.catalog_license_epoch = state.launch_epoch;
        state.connection_attempt_floor = 11;
        let confirmed = vec![(7, 17), (9, 19)];
        state.apply(&Event::Wishlist(confirmed.clone()));
        let old_ticket = Arc::new(());
        state.apply(&Event::WishlistStatus(WishlistStatus::Ready(old_ticket.clone())));
        let (old_view, old_tx, old_snapshot, _old_witness) = watch(&state);
        old_tx.send_replace(WishlistCategoryReadout::Ready(old_snapshot.clone()));
        assert!(matches!(old_view.readout(&state), WishlistCategoryReadout::Ready(ref snap)
            if snap.member_app_ids(&state, 3) == Some(&[7][..])));
        assert_eq!(old_snapshot.member_app_ids(&state, 5), Some(&[][..]));
        assert_eq!(old_snapshot.member_app_ids(&state, 404), None);

        // Failed remove keeps the last confirmed rows for display, not authority.
        for status in [WishlistStatus::Saving, WishlistStatus::Unconfirmed(Arc::new(()))] {
            state.apply(&Event::WishlistStatus(status));
            assert_eq!(state.wishlist.as_ref(), Some(&confirmed));
            assert!(WishlistCategoryRequest::watch_membership(&state).is_none());
            assert!(matches!(old_view.readout(&state),
                WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent)));
            assert_eq!(old_snapshot.member_app_ids(&state, 3), None);
        }

        // Readback may restore identical IDs. Keep the old ticket and view
        // alive: the new read proof, not drop order, must reject the old result.
        state.apply(&Event::Wishlist(confirmed.clone()));
        state.apply(&Event::WishlistStatus(WishlistStatus::Ready(Arc::new(()))));
        assert!(old_snapshot.membership.as_ref().unwrap().source.live());
        let (new_view, new_tx, new_snapshot, _new_witness) = watch(&state);
        assert_ne!(old_view.view_id(), new_view.view_id());
        old_tx.send_replace(WishlistCategoryReadout::Ready(old_snapshot.clone()));
        assert!(matches!(new_view.readout(&state), WishlistCategoryReadout::Loading));
        assert!(matches!(old_view.readout(&state),
            WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent)));
        assert_eq!(old_snapshot.member_app_ids(&state, 3), None);
        new_tx.send_replace(WishlistCategoryReadout::Ready(new_snapshot.clone()));
        assert!(matches!(new_view.readout(&state), WishlistCategoryReadout::Ready(ref snap)
            if snap.member_app_ids(&state, 3) == Some(&[7][..])));

        // An incomplete membership source must not be reinterpreted as a
        // valid empty group even if the same live-ticket identity is retained.
        for invalid in [Some(vec![(7, 17), (7, 19)]), Some(vec![(0, 17), (9, 19)]), None] {
            state.wishlist = invalid;
            assert!(WishlistCategoryRequest::watch_membership(&state).is_none());
            assert!(matches!(new_view.readout(&state),
                WishlistCategoryReadout::Unavailable(WishlistCategoryError::NotCurrent)));
            assert_eq!(new_snapshot.member_app_ids(&state, 5), None);
        }
    }
}
