//! Only a successful read on this connection authorizes a single change.
//! The session owns these futures. Disconnect drops them; no write is retried
//! or replayed, including an indeterminate result. Reads never own write tickets.
use super::Online;
use crate::{Event, Link, Sink, ProfileReviewRead, reviews::Draft};
use futures_util::{future::{AbortHandle, AbortRegistration, Abortable},stream::{FuturesUnordered, StreamExt}};
use model::{AppId,SteamId};
use std::{collections::{HashMap, HashSet},future::Future,pin::Pin,sync::{Arc,Weak},time::Duration};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) struct Origin{viewer:SteamId,login:u64}
impl Origin{
    pub(super) fn current(online:&Online)->Option<Self>{
        (online.link==Link::Online && online.me!=0 && online.launch_epoch!=0 && online.account!="demo")
            .then_some(Self{viewer:online.me,login:online.launch_epoch})
    }
}

enum Busy {
    Read{order:u64,cancel:AbortHandle},
    Write{order:u64},
}
impl Busy{
    fn order(&self)->u64{match self{Self::Read{order,..}|Self::Write{order}=>*order}}
}
pub(super) enum Completion {
    Own{origin:Origin,app:AppId,order:u64,event:Option<Event>},
    Profile{origin:Origin,request:ProfileReviewRead},
    Store{origin:Origin,key:usize,event:Option<Event>},
}
type Job=Pin<Box<dyn Future<Output=Completion>+Send>>;

#[derive(Default)]
pub(super) struct Scope{
    jobs:FuturesUnordered<Job>,
    busy:HashMap<AppId,Busy>,
    deferred_reads:HashSet<AppId>,
    ready:HashMap<AppId,(Arc<()>,bool)>,
    profile_pending:HashSet<(SteamId,u32)>,
    // Keep the Weak allocation identity until its own completion removes
    // the slot; a cancelled reader's pointer cannot be reused by another.
    store_pending:HashMap<usize,Weak<()>>,
    connection:Arc<()>,
    order:u64,
}

impl Scope{
    fn next_order(&mut self)->Option<u64>{
        self.order=self.order.checked_add(1)?;
        Some(self.order)
    }
    fn take(&mut self,app:AppId,ticket:&Arc<()>,delete:bool)->bool{
        if !self.ready.get(&app).is_some_and(|(current,exists)|Arc::ptr_eq(current,ticket)&&(!delete||*exists)){
            return false;
        }
        self.ready.remove(&app);
        true
    }
    fn begin_own_read(&mut self,app:AppId)->Option<(u64,AbortRegistration)>{
        match self.busy.get(&app){
            Some(Busy::Write{..})=>{self.deferred_reads.insert(app);return None;}
            Some(Busy::Read{..})=>return None,
            None=>{}
        }
        let order=self.next_order()?;
        let (cancel,registration)=AbortHandle::new_pair();
        self.busy.insert(app,Busy::Read{order,cancel});
        // A read is not a write admission. A failed independent read cannot
        // consume a previous confirmed single-use ticket; only a successful
        // current replacement or actual explicit write admission can do so.
        Some((order,registration))
    }
    fn begin_own_write(&mut self,app:AppId,ticket:&Arc<()>,delete:bool)->Option<u64>{
        if matches!(self.busy.get(&app),Some(Busy::Write{..})){return None;}
        let order=self.next_order()?;
        if !self.take(app,ticket,delete){return None;}
        // If the same App's independent read has not yet published a
        // successful newer ticket, a valid already-confirmed single-use
        // write may take precedence. Retire only that read, never a write.
        if let Some(Busy::Read{cancel,..})=self.busy.remove(&app){
            cancel.abort();
            // Its already-requested read was superseded before it could
            // settle. Complete that read once after the confirmed write.
            self.deferred_reads.insert(app);
        }
        self.busy.insert(app,Busy::Write{order});
        Some(order)
    }
    pub(super) fn start_profile(&mut self,origin:Origin,subject:SteamId,page:u32,
        sink:&Sink,read:impl Future<Output=Result<model::UserReviews,String>>+Send+'static){
        if subject==0||page==0||!self.profile_pending.insert((subject,page)){return;}
        let Some(order)=self.next_order() else{self.profile_pending.remove(&(subject,page));return;};
        let mut request=ProfileReviewRead{viewer:origin.viewer,login:origin.login,subject,page,
            order,connection:Arc::downgrade(&self.connection),accepted:Default::default(),result:None};
        sink(Event::ProfileReviewsCurrent(request.clone()));
        self.jobs.push(Box::pin(async move{
            request.result=Some(read.await);
            Completion::Profile{origin,request}
        }));
    }
    pub(super) fn start_store(&mut self,origin:Origin,request:Weak<()>,
        read:impl Future<Output=Result<model::AppReviews,String>>+Send+'static){
        let key=request.as_ptr() as usize;
        if request.strong_count()==0||self.store_pending.contains_key(&key){return;}
        self.store_pending.insert(key,request.clone());
        self.jobs.push(Box::pin(async move{
            let result=read_while_owned(&request,read).await;
            let event=result.map(|result|Event::AppReviewsScoped{request,result});
            Completion::Store{origin,key,event}
        }));
    }
    pub(super) async fn next(&mut self)->Completion{
        if self.jobs.is_empty(){return std::future::pending().await;}
        self.jobs.next().await.expect("nonempty review queue")
    }
    /// A write completion can release one previously admitted/coalesced read,
    /// not a second write or an automatic retry. Actor dispatches it only
    /// after the original terminal event was delivered.
    pub(super) fn finish(&mut self,result:Completion,current:Option<Origin>,sink:&Sink)->Option<AppId>{
        match result{
            Completion::Profile{origin,request}=>{
                self.profile_pending.remove(&(request.subject,request.page));
                if current==Some(origin) && request.current(origin.viewer,origin.login,true)
                    && request.result.is_some(){
                    sink(Event::ProfileReviewsCurrent(request));
                }
                None
            }
            Completion::Store{origin,key,event}=>{
                self.store_pending.remove(&key);
                if current==Some(origin) && let Some(event @ Event::AppReviewsScoped{..})=event {
                    if matches!(&event,Event::AppReviewsScoped{request,..} if request.strong_count()>0){
                        sink(event);
                    }
                }
                None
            }
            Completion::Own{origin,app,order,event}=>{
                if current!=Some(origin)||self.busy.get(&app).is_none_or(|busy|busy.order()!=order){return None;}
                let Some(event)=event else{self.busy.remove(&app);return None;};
                let reading=matches!(self.busy.get(&app),Some(Busy::Read{..}));
                let writing=matches!(self.busy.get(&app),Some(Busy::Write{..}));
                match &event{
                    Event::MyReview{app_id,ticket,result} if *app_id==app && reading=>{
                        self.busy.remove(&app);
                        if let Ok(review)=result{self.ready.insert(app,(ticket.clone(),review.is_some()));}
                        sink(event);
                        None
                    }
                    Event::ReviewSaved{app_id,..} if *app_id==app && writing=>{
                        self.busy.remove(&app);
                        let deferred=self.deferred_reads.remove(&app);
                        sink(event); // Original write terminal comes first.
                        deferred.then_some(app)
                    }
                    _=>None,
                }
            }
        }
    }
}

/// An uncaptured Weak is the existing Store reader's cancellation token.
/// The bounded cancellation wake races only this read; losing the last owner
/// drops its future instead of waiting for a hidden network/cache result.
/// No strong reference, new retry, write cancellation or extra request.
async fn read_while_owned<T>(request:&Weak<()>,read:impl Future<Output=T>)->Option<T>{
    if request.strong_count()==0{return None;}
    let released=async{
        while request.strong_count()>0{tokio::time::sleep(Duration::from_millis(50)).await;}
    };
    tokio::select!{
        biased;
        _=released=>None,
        result=read=>(request.strong_count()>0).then_some(result),
    }
}

impl Online{
    pub(super) fn ordinary_profile_reviews(&mut self,subject:SteamId,page:u32,sink:&Sink){
        let Some(origin)=Origin::current(self) else{return;};
        let (conn,me,refresh,cache)=(self.conn.clone(),self.me,self.refresh_token.clone(),self.web.clone());
        // Same existing authorized web/public read behavior, now owned by
        // this actor Scope rather than a detached publisher.
        self.review_scope.start_profile(origin,subject,page,sink,async move{
            let web=crate::market::web(&conn,me,&refresh,&cache).await;
            crate::social::reviews(web.as_deref().ok(),subject,page).await
        });
    }
    pub(super) fn scoped_store_reviews(&mut self,app:AppId,language:String,cursor:Option<String>,
        filter:model::ReviewFilter,request:Weak<()>){
        let Some(origin)=Origin::current(self) else{return;};
        self.review_scope.start_store(origin,request,async move{
            crate::reviews::load_filtered(app,&language,cursor.as_deref().unwrap_or("*"),filter).await
        });
    }
    pub(super) fn review(&mut self,app_id:AppId,edit:Option<(Arc<()>,Arc<()>,Option<Draft>)>,sink:&Sink){
        let Some(origin)=Origin::current(self) else{return;};
        let (conn,me,refresh,cache)=(self.conn.clone(),self.me,self.refresh_token.clone(),self.web.clone());
        if let Some((ticket,request,draft))=edit{
            let Some(order)=self.review_scope.begin_own_write(app_id,&ticket,draft.is_none()) else{
                sink(Event::ReviewSaved{app_id,request,deleted:draft.is_none(),
                    result:Err("Review changed. Reload before trying again.".into())});
                return;
            };
            self.review_scope.jobs.push(Box::pin(async move{
                let web=crate::market::web(&conn,me,&refresh,&cache).await.and_then(|w|{
                    if w.me==me{Ok(w)}else{Err("Review changed. Reload before trying again.".into())}
                });
                let result=match (web,&draft){
                    (Ok(w),Some(d))=>crate::reviews::post(&w,app_id,d).await,
                    (Ok(w),None)=>crate::reviews::delete(&w,app_id).await,
                    (Err(e),_)=>Err(e),
                };
                Completion::Own{origin,app:app_id,order,event:Some(
                    Event::ReviewSaved{app_id,request,deleted:draft.is_none(),result})}
            }));
        }else{
            let Some((order,registration))=self.review_scope.begin_own_read(app_id) else{return;};
            self.review_scope.jobs.push(Box::pin(async move{
                let event=Abortable::new(async{
                    let web=crate::market::web(&conn,me,&refresh,&cache).await.and_then(|w|{
                        if w.me==me{Ok(w)}else{Err("Review changed. Reload before trying again.".into())}
                    });
                    let result=match web{
                        Ok(w)=>crate::reviews::mine(&w,app_id).await,
                        Err(e)=>Err(e),
                    };
                    Event::MyReview{app_id,ticket:Arc::new(()),result}
                },registration).await.ok();
                Completion::Own{origin,app:app_id,order,event}
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    fn fixture_sink()->(Sink,std::sync::mpsc::Receiver<Event>){
        let (tx,rx)=std::sync::mpsc::channel();
        let sink:Sink=Arc::new(move|event|tx.send(event).unwrap());
        (sink,rx)
    }
    fn origin()->Origin{Origin{viewer:7,login:8}}

    #[tokio::test]
    async fn m36p_scope_store_cancel_drops_only_its_read_and_disconnect_drops_pending(){
        struct DropRead(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for DropRead{fn drop(&mut self){self.0.fetch_add(1,std::sync::atomic::Ordering::SeqCst);}}
        let count=Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sink,rx)=fixture_sink();
        let mut s=Scope::default();
        let a=Arc::new(());let b=Arc::new(());
        let guard_a=DropRead(count.clone());let guard_b=DropRead(count.clone());
        s.start_store(origin(),Arc::downgrade(&a),async move{
            let _guard=guard_a;
            std::future::pending::<Result<model::AppReviews,String>>().await
        });
        s.start_store(origin(),Arc::downgrade(&b),async move{
            let _guard=guard_b;
            Ok(model::AppReviews{label:"synthetic B".into(),..Default::default()})
        });
        let completed=tokio::time::timeout(Duration::from_secs(1),s.next()).await.unwrap();
        assert!(s.finish(completed,Some(origin()),&sink).is_none());
        assert!(matches!(rx.try_recv().unwrap(),Event::AppReviewsScoped{request,result:Ok(ref page)}
            if request.ptr_eq(&Arc::downgrade(&b))&&page.label=="synthetic B"));
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst),1);
        let a_key=Arc::as_ptr(&a) as usize;
        drop(a);
        assert_eq!(s.store_pending.get(&a_key).unwrap().strong_count(),0);
        let cancelled=tokio::time::timeout(Duration::from_secs(1),s.next()).await.unwrap();
        assert!(s.finish(cancelled,Some(origin()),&sink).is_none());
        assert!(rx.try_recv().is_err());
        assert!(s.store_pending.is_empty());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst),2);
        let c=Arc::new(());let guard_c=DropRead(count.clone());
        s.start_store(origin(),Arc::downgrade(&c),async move{
            let _guard=guard_c;
            std::future::pending::<Result<model::AppReviews,String>>().await
        });
        let old_connection=Arc::downgrade(&s.connection);
        drop(s);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst),3);
        assert_eq!(old_connection.strong_count(),0);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn m36p_scope_current_write_one_shot_releases_requested_read_and_never_replays(){
        let (sink,rx)=fixture_sink();
        let mut s=Scope::default();
        let old=Arc::new(());
        s.ready.insert(42,(old.clone(),true));
        let (read_order,registration)=s.begin_own_read(42).unwrap();
        // A wrong action cannot consume the valid ticket or cancel its read.
        assert!(s.begin_own_write(42,&Arc::new(()),true).is_none());
        let write_order=s.begin_own_write(42,&old,true).unwrap();
        assert!(Abortable::new(std::future::pending::<()>(),registration).await.is_err());
        assert!(!s.ready.contains_key(&42));
        assert!(s.begin_own_write(42,&old,true).is_none());
        let obsolete=Completion::Own{origin:origin(),app:42,order:read_order,event:Some(
            Event::MyReview{app_id:42,ticket:Arc::new(()),result:Ok(None)})};
        assert!(s.finish(obsolete,Some(origin()),&sink).is_none());
        assert!(rx.try_recv().is_err());
        assert!(s.begin_own_read(42).is_none());
        assert!(s.begin_own_read(42).is_none()); // coalesced, not lost/replayed
        assert!(s.deferred_reads.contains(&42));
        let request=Arc::new(());
        let uncertain=Event::ReviewSaved{app_id:42,request:request.clone(),deleted:true,
            result:Err("synthetic indeterminate write".into())};
        let terminal=Completion::Own{origin:origin(),app:42,order:write_order,event:Some(uncertain.clone())};
        assert_eq!(s.finish(terminal,Some(origin()),&sink),Some(42));
        assert!(matches!(rx.try_recv().unwrap(),Event::ReviewSaved{request:ref exact,result:Err(_),..}
            if Arc::ptr_eq(exact,&request)));
        let duplicate=Completion::Own{origin:origin(),app:42,order:write_order,event:Some(uncertain)};
        assert!(s.finish(duplicate,Some(origin()),&sink).is_none());
        assert!(rx.try_recv().is_err());
        assert!(s.begin_own_write(42,&old,false).is_none());
        let (fresh_order,_)=s.begin_own_read(42).unwrap();
        let fresh=Arc::new(());
        let read=Completion::Own{origin:origin(),app:42,order:fresh_order,event:Some(
            Event::MyReview{app_id:42,ticket:fresh.clone(),result:Ok(None)})};
        assert!(s.finish(read,Some(origin()),&sink).is_none());
        assert!(matches!(rx.try_recv().unwrap(),Event::MyReview{app_id:42,result:Ok(None),..}));
        assert!(!s.deferred_reads.contains(&42));
        assert!(s.take(42,&fresh,false));
        assert!(!s.take(42,&fresh,false));
    }

    #[test]
    fn m36p_failed_independent_read_does_not_consume_existing_confirmed_ticket(){
        let (sink,rx)=fixture_sink();
        let mut s=Scope::default();
        let approved=Arc::new(());
        s.ready.insert(42,(approved.clone(),true));
        let (order,_)=s.begin_own_read(42).unwrap();
        let failure=Completion::Own{origin:origin(),app:42,order,event:Some(
            Event::MyReview{app_id:42,ticket:Arc::new(()),result:Err("synthetic read failure".into())})};
        assert!(s.finish(failure,Some(origin()),&sink).is_none());
        assert!(matches!(rx.try_recv().unwrap(),Event::MyReview{result:Err(_),..}));
        assert!(s.begin_own_write(42,&approved,true).is_some());
        assert!(s.begin_own_write(42,&approved,true).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn m36p_scope_ordinary_profile_actor_receipt_keeps_current_subject_page(){
        let (sink,rx)=fixture_sink();
        let mut scope=Scope::default();
        scope.start_profile(origin(),9,2,&sink,async{Ok(model::UserReviews{total:3,items:vec![]})});
        let Event::ProfileReviewsCurrent(start)=rx.try_recv().unwrap() else{panic!("exact admission")};
        assert!(start.current(7,8,true)&&start.result.is_none());
        assert_eq!((start.subject,start.page),(9,2));
        scope.start_profile(origin(),9,2,&sink,async{panic!("coalesced ordinary read")});
        assert!(rx.try_recv().is_err());
        let completion=scope.next().await;
        scope.finish(completion,Some(origin()),&sink);
        let Event::ProfileReviewsCurrent(done)=rx.try_recv().unwrap() else{panic!("exact terminal")};
        assert!(start.same_read(&done));
        assert!(matches!(done.result,Some(Ok(model::UserReviews{total:3,..}))));
        scope.start_profile(origin(),9,2,&sink,async{Err("synthetic failure".into())});
        let Event::ProfileReviewsCurrent(fresh)=rx.try_recv().unwrap() else{panic!("next admission")};
        assert!(fresh.order>start.order);
        let completion=scope.next().await;
        scope.finish(completion,Some(origin()),&sink);
        let Event::ProfileReviewsCurrent(failed)=rx.try_recv().unwrap() else{panic!("current failure")};
        assert!(fresh.same_read(&failed)&&matches!(failed.result,Some(Err(_))));
        scope.start_profile(origin(),9,2,&sink,async{Ok(model::UserReviews{total:4,items:vec![]})});
        let Event::ProfileReviewsCurrent(old)=rx.try_recv().unwrap() else{panic!("old admission")};
        let completion=scope.next().await;
        scope.finish(completion,Some(Origin{viewer:7,login:9}),&sink);
        assert!(rx.try_recv().is_err());
        drop(scope);
        assert!(!old.current(7,8,true));
    }

    #[test]
    fn review_ticket_is_single_use_and_dies_with_connection() {
        let mut s = Scope::default();
        let key = Arc::new(());
        s.ready.insert(1, (key.clone(), false));
        assert!(!s.take(2, &key, false));
        assert!(!s.take(1, &key, true));
        assert!(!s.take(1, &Arc::new(()), false));
        assert!(s.take(1, &key, false));
        assert!(!s.take(1, &key, false));
        s.ready.insert(1, (key.clone(), true));
        s = Scope::default();
        assert!(!s.take(1, &key, true));
        let fresh = Arc::new(());
        s.ready.insert(1, (fresh.clone(), true));
        assert!(!s.take(1, &key, true));
        assert!(s.take(1, &fresh, true));
    }

    #[test]
    fn w53_m46t_review_cross_app_failed_write_and_retry_keep_both_scopes() {
        let (sink,rx)=fixture_sink();
        let mut s=Scope::default();
        let a=42;
        let b=43;
        let (ao,_)=s.begin_own_read(a).unwrap();
        let (bo,_)=s.begin_own_read(b).unwrap();
        let at=Arc::new(());
        let bt=Arc::new(());
        for (app,order,ticket) in [(a,ao,&at),(b,bo,&bt)] {
            let result=Completion::Own{origin:origin(),app,order,event:Some(
                Event::MyReview{app_id:app,ticket:ticket.clone(),result:Ok(None)})};
            assert_eq!(s.finish(result,Some(origin()),&sink),None);
            assert!(matches!(rx.try_recv().unwrap(),Event::MyReview{app_id,ticket:ref got,result:Ok(None)}
                if app_id==app && Arc::ptr_eq(ticket,got)));
        }
        // Switching to B cannot use A's read ticket, nor clear B's ticket.
        assert!(s.begin_own_write(b,&at,false).is_none());
        assert!(s.begin_own_write(a,&bt,false).is_none());
        let aw=s.begin_own_write(a,&at,false).unwrap();
        assert!(s.begin_own_read(a).is_none());
        assert!(s.begin_own_read(a).is_none());
        let (br,_)=s.begin_own_read(b).unwrap();
        assert_eq!(s.finish(Completion::Own{origin:origin(),app:b,order:br,event:Some(
            Event::MyReview{app_id:b,ticket:Arc::new(()),result:Err("synthetic B refresh failed".into())}
        )},Some(origin()),&sink),None);
        assert!(matches!(rx.try_recv().unwrap(),Event::MyReview{app_id:43,result:Err(_),..}));
        let bw=s.begin_own_write(b,&bt,false).unwrap();
        let ar=Arc::new(());
        let failure=Event::ReviewSaved{app_id:a,request:ar.clone(),deleted:false,
            result:Err("synthetic uncertain A write".into())};
        assert_eq!(s.finish(Completion::Own{origin:origin(),app:a,order:aw,event:Some(failure.clone())},
            Some(Origin{viewer:7,login:9}),&sink),None);
        assert!(rx.try_recv().is_err());
        assert_eq!(s.finish(Completion::Own{origin:origin(),app:a,order:aw,event:Some(failure.clone())},
            Some(origin()),&sink),Some(a));
        assert!(matches!(rx.try_recv().unwrap(),Event::ReviewSaved{app_id:42,request:ref got,result:Err(_),..}
            if Arc::ptr_eq(got,&ar)));
        assert!(s.begin_own_write(a,&at,false).is_none());
        assert!(s.begin_own_write(b,&bt,false).is_none());
        assert!(!s.deferred_reads.contains(&b));
        let (fresh_order,_)=s.begin_own_read(a).unwrap();
        assert_eq!(s.finish(Completion::Own{origin:origin(),app:a,order:aw,event:Some(failure)},
            Some(origin()),&sink),None);
        assert!(rx.try_recv().is_err());
        let br=Arc::new(());
        assert_eq!(s.finish(Completion::Own{origin:origin(),app:b,order:bw,event:Some(
            Event::ReviewSaved{app_id:b,request:br.clone(),deleted:false,result:Ok(())}
        )},Some(origin()),&sink),None);
        assert!(matches!(rx.try_recv().unwrap(),Event::ReviewSaved{app_id:43,request:ref got,result:Ok(()),..}
            if Arc::ptr_eq(got,&br)));
        let fresh=Arc::new(());
        assert_eq!(s.finish(Completion::Own{origin:origin(),app:a,order:fresh_order,event:Some(
            Event::MyReview{app_id:a,ticket:fresh.clone(),result:Ok(None)}
        )},Some(origin()),&sink),None);
        assert!(matches!(rx.try_recv().unwrap(),Event::MyReview{app_id:42,result:Ok(None),..}));
        assert!(s.begin_own_write(b,&fresh,false).is_none());
        assert!(s.begin_own_write(a,&at,false).is_none());
        assert!(s.begin_own_write(a,&fresh,false).is_some());
        assert!(s.begin_own_write(a,&fresh,false).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w53_m49d_same_game_reopen_rejects_retired_account_and_epoch_results() {
        let app = 42;
        let retired = origin();
        // Exercise each identity component separately. Both actors start their
        // local order at zero, so even the same game and same order can collide.
        for reopened in [
            Origin { viewer: 9, login: retired.login },
            Origin { viewer: retired.viewer, login: 9 },
        ] {
            let (sink, rx) = fixture_sink();
            let mut old = Scope::default();
            let (failed_order, _) = old.begin_own_read(app).unwrap();
            let old_failed = Completion::Own {
                origin: retired, app, order: failed_order,
                event: Some(Event::MyReview {
                    app_id: app, ticket: Arc::new(()),
                    result: Err("synthetic initial read failure".into()),
                }),
            };
            assert_eq!(old.finish(old_failed, Some(retired), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::MyReview { result: Err(_), .. }));
            let (old_read, _) = old.begin_own_read(app).unwrap();
            let old_ticket = Arc::new(());
            let settled_old_read = Completion::Own {
                origin: retired, app, order: old_read,
                event: Some(Event::MyReview {
                    app_id: app, ticket: old_ticket.clone(), result: Ok(None),
                }),
            };
            assert_eq!(old.finish(settled_old_read, Some(retired), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::MyReview { ticket, result: Ok(None), .. }
                if Arc::ptr_eq(&ticket, &old_ticket)));
            let old_write = old.begin_own_write(app, &old_ticket, false).unwrap();
            assert!(old.begin_own_read(app).is_none());
            let old_request = Arc::new(());
            // The actor drops this scope on disconnect; inject already-issued
            // receipts below to exercise the independent finish guard directly.
            drop(old);

            let mut current = Scope::default();
            let (fresh_failed, _) = current.begin_own_read(app).unwrap();
            let error_ticket = Arc::new(());
            let failure = Completion::Own {
                origin: reopened, app, order: fresh_failed,
                event: Some(Event::MyReview {
                    app_id: app, ticket: error_ticket.clone(),
                    result: Err("synthetic reopened read failure".into()),
                }),
            };
            assert_eq!(current.finish(failure, Some(reopened), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::MyReview { ticket, result: Err(_), .. }
                if Arc::ptr_eq(&ticket, &error_ticket)));
            assert!(!current.ready.contains_key(&app));
            let (fresh_read, _) = current.begin_own_read(app).unwrap();
            assert_eq!(fresh_read, old_read);
            let late_read = Completion::Own {
                origin: retired, app, order: old_read,
                event: Some(Event::MyReview {
                    app_id: app, ticket: old_ticket, result: Ok(None),
                }),
            };
            assert_eq!(current.finish(late_read, Some(reopened), &sink), None);
            assert!(rx.try_recv().is_err());
            assert!(!current.ready.contains_key(&app));
            let fresh_ticket = Arc::new(());
            let fresh_result = Completion::Own {
                origin: reopened, app, order: fresh_read,
                event: Some(Event::MyReview {
                    app_id: app, ticket: fresh_ticket.clone(), result: Ok(None),
                }),
            };
            assert_eq!(current.finish(fresh_result, Some(reopened), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::MyReview { ticket, result: Ok(None), .. }
                if Arc::ptr_eq(&ticket, &fresh_ticket)));
            let fresh_write = current.begin_own_write(app, &fresh_ticket, false).unwrap();
            assert_eq!(fresh_write, old_write);
            assert!(current.begin_own_read(app).is_none());
            assert!(current.begin_own_read(app).is_none());
            let late_write = Completion::Own {
                origin: retired, app, order: old_write,
                event: Some(Event::ReviewSaved {
                    app_id: app, request: old_request, deleted: false, result: Ok(()),
                }),
            };
            assert_eq!(current.finish(late_write, Some(reopened), &sink), None);
            assert!(rx.try_recv().is_err());

            let fresh_request = Arc::new(());
            let current_failure = Completion::Own {
                origin: reopened, app, order: fresh_write,
                event: Some(Event::ReviewSaved {
                    app_id: app, request: fresh_request.clone(), deleted: false,
                    result: Err("synthetic indeterminate current write".into()),
                }),
            };
            assert_eq!(current.finish(current_failure, Some(reopened), &sink), Some(app));
            assert!(matches!(rx.try_recv().unwrap(), Event::ReviewSaved { request, result: Err(_), .. }
                if Arc::ptr_eq(&request, &fresh_request)));
            // The recovered read is explicit and single; the uncertain write is
            // not replayed and its ticket was consumed.
            let (recovery_read, _) = current.begin_own_read(app).unwrap();
            assert!(!current.deferred_reads.contains(&app));
            assert!(current.begin_own_write(app, &fresh_ticket, false).is_none());
            let recovery_ticket = Arc::new(());
            let fresh_readback = Completion::Own {
                origin: reopened, app, order: recovery_read,
                event: Some(Event::MyReview {
                    app_id: app, ticket: recovery_ticket.clone(), result: Ok(None),
                }),
            };
            assert_eq!(current.finish(fresh_readback, Some(reopened), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::MyReview { ticket, result: Ok(None), .. }
                if Arc::ptr_eq(&ticket, &recovery_ticket)));
            assert!(rx.try_recv().is_err());
        }
    }

    fn scoped_review_page(label: &str, helpful: u32) -> model::AppReviews {
        model::AppReviews {
            label: label.into(),
            cursor: Some("same-opaque-cursor".into()),
            items: vec![model::AppReview {
                id: "same-row-id".into(),
                helpful,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn w53_m54w_completed_page_discarded_if_view_retires_before_publish() {
        let (sink, rx) = fixture_sink();
        let mut scope = Scope::default();
        let old_view = Arc::new(());
        let old_request = Arc::downgrade(&old_view);
        scope.start_store(origin(), old_request.clone(), async {
            Ok(scoped_review_page("App A English", 47))
        });
        let settled = scope.next().await; // Actively completed, not a cancelled future.
        assert!(matches!(&settled, Completion::Store { event: Some(_), .. }));
        // Change title/language before actor publication. The new view sees
        // identically-shaped IDs/cursor, but its own request and vote count.
        let new_view = Arc::new(());
        let new_request = Arc::downgrade(&new_view);
        scope.start_store(origin(), new_request.clone(), async {
            Ok(scoped_review_page("App B French", 0))
        });
        scope.start_store(origin(), new_request.clone(), async {
            panic!("duplicate transport for the same scoped read")
        });
        drop(old_view);
        assert_eq!(scope.finish(settled, Some(origin()), &sink), None);
        assert!(rx.try_recv().is_err(), "retired view published after its future settled");
        let fresh = scope.next().await;
        assert_eq!(scope.finish(fresh, Some(origin()), &sink), None);
        assert!(matches!(rx.try_recv().unwrap(), Event::AppReviewsScoped { request, result: Ok(page) }
            if request.ptr_eq(&new_request) && !request.ptr_eq(&old_request)
                && page == scoped_review_page("App B French", 0)));
        assert!(rx.try_recv().is_err());
        assert!(scope.store_pending.is_empty());
        assert!(scope.jobs.is_empty());
    }

    #[tokio::test]
    async fn w53_m54w_live_view_alone_does_not_authorize_old_account_or_login_page() {
        let prior = origin();
        for current in [
            Origin { viewer: prior.viewer + 1, ..prior },
            Origin { login: prior.login + 1, ..prior },
        ] {
            let (sink, rx) = fixture_sink();
            let mut scope = Scope::default();
            let old_view = Arc::new(());
            scope.start_store(prior, Arc::downgrade(&old_view), async {
                Ok(scoped_review_page("retired account/connection", 19))
            });
            let settled = scope.next().await;
            assert!(matches!(&settled, Completion::Store { event: Some(_), .. }));
            // Keep the old view alive deliberately to exercise the independent
            // actor gate, not the weak-request guard. Same app, same cursor.
            assert_eq!(scope.finish(settled, Some(current), &sink), None);
            assert!(rx.try_recv().is_err(), "live UI ticket leaked a retired origin result");
            let current_view = Arc::new(());
            let current_ticket = Arc::downgrade(&current_view);
            scope.start_store(current, current_ticket.clone(), async {
                Ok(scoped_review_page("current account/connection", 2))
            });
            let fresh = scope.next().await;
            assert_eq!(scope.finish(fresh, Some(current), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::AppReviewsScoped { request, result: Ok(page) }
                if request.ptr_eq(&current_ticket) && page == scoped_review_page("current account/connection", 2)));
            assert!(scope.store_pending.is_empty());
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn w53_m54w_store_page_and_other_title_ticket_do_not_authorize_delete() {
        let (sink, rx) = fixture_sink();
        let mut scope = Scope::default();
        let (first, second) = (42, 43);
        let existing = Arc::new(());
        let empty = Arc::new(());
        for (app, ticket, review) in [
            (first, &existing, Some(model::UserReview { app_id: first, ..Default::default() })),
            (second, &empty, None),
        ] {
            let (order, _) = scope.begin_own_read(app).unwrap();
            assert_eq!(scope.finish(Completion::Own {
                origin: origin(), app, order,
                event: Some(Event::MyReview { app_id: app, ticket: ticket.clone(), result: Ok(review.clone()) }),
            }, Some(origin()), &sink), None);
            assert!(matches!(rx.try_recv().unwrap(), Event::MyReview { app_id, ticket: admitted, result: Ok(row) }
                if app_id == app && Arc::ptr_eq(&admitted, ticket) && row == review));
        }

        let store_view = Arc::new(());
        let store_request = Arc::downgrade(&store_view);
        scope.start_store(origin(), store_request.clone(), async {
            Ok(scoped_review_page("second title with public rows", 11))
        });
        let page = scope.next().await;
        assert_eq!(scope.finish(page, Some(origin()), &sink), None);
        assert!(matches!(rx.try_recv().unwrap(), Event::AppReviewsScoped { request, result: Ok(page) }
            if request.ptr_eq(&store_request) && page == scoped_review_page("second title with public rows", 11)));

        assert!(scope.begin_own_write(second, &store_view, true).is_none());
        assert!(scope.begin_own_write(second, &existing, true).is_none());
        assert!(scope.begin_own_write(second, &empty, true).is_none());
        assert!(scope.begin_own_write(first, &empty, true).is_none());
        let order = scope.begin_own_write(first, &existing, true).unwrap();
        assert!(scope.begin_own_read(first).is_none());
        let request = Arc::new(());
        assert_eq!(scope.finish(Completion::Own {
            origin: origin(), app: first, order,
            event: Some(Event::ReviewSaved {
                app_id: first, request: request.clone(), deleted: true,
                result: Err("synthetic deletion not confirmed".into()),
            }),
        }, Some(origin()), &sink), Some(first));
        assert!(matches!(rx.try_recv().unwrap(), Event::ReviewSaved {
            app_id, request: got, deleted: true, result: Err(_),
        } if app_id == first && Arc::ptr_eq(&got, &request)));
        assert!(scope.begin_own_write(first, &existing, true).is_none());
        assert!(scope.begin_own_write(second, &empty, false).is_some(), "B retains its post-only authorization");
        assert!(rx.try_recv().is_err());
    }
}
