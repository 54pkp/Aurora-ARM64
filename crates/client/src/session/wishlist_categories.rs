//! The authenticated owner's wishlist category delivery preferences.
//! Separate from ordinary notification preferences and wishlist item changes.
//! No actual user ID appears in either service request.
use crate::wishlist_categories::*;
use futures_util::{StreamExt, TryStreamExt, stream};
use model::AppId;
use net::{Connection, Packet, emsg, eresult};
use prost::{Message, encoding::{self, WireType}};
use proto::webui::{
    CWishlistCategory, CWishlistGetItemCategoriesRequest, CWishlistGetItemCategoriesResponse,
    CWishlistGetWishlistCategoriesRequest, CWishlistGetWishlistCategoriesResponse,
    CWishlistSetWishlistCategoryNotificationsRequest,
    CWishlistSetWishlistCategoryNotificationsRequestCategorySettings,
    CWishlistSetWishlistCategoryNotificationsResponse,
};
use std::{collections::HashSet, future::Future, pin::Pin, sync::{Arc, Mutex, Weak}, time::Duration};
use tokio::sync::{oneshot,watch};

use WishlistCategoryError as E;
type Rows=Vec<WishlistCategory>;
const GET:&str="Wishlist.GetWishlistCategories#1";
const GET_ITEM:&str="Wishlist.GetItemCategories#1";
const SET:&str="Wishlist.SetWishlistCategoryNotifications#1";
const MAX_WIRE:usize=64*1024;
const MAX_ROWS:usize=256;
const MAX_NAME_BYTES:usize=512;
const CALL_TIMEOUT:Duration=Duration::from_secs(8);

fn take_message<'a>(rest:&mut &'a [u8],ty:WireType)->Result<&'a [u8],E> {
    if ty!=WireType::LengthDelimited{return Err(E::InvalidReply);}
    let n=usize::try_from(encoding::decode_varint(rest).map_err(|_|E::InvalidReply)?)
        .map_err(|_|E::TooLarge)?;
    if n>rest.len(){return Err(E::InvalidReply);}
    let input=*rest;
    let (head,tail)=input.split_at(n);*rest=tail;Ok(head)
}

fn strict_row(mut bytes:&[u8],full:bool)->Result<(),E> {
    let mut seen=[false;4];
    while !bytes.is_empty(){
        let (tag,ty)=encoding::decode_key(&mut bytes).map_err(|_|E::InvalidReply)?;
        let Some(flag)=tag.checked_sub(1).and_then(|i|seen.get_mut(i as usize))
            else{return Err(E::InvalidReply);};
        if *flag{return Err(E::InvalidReply);}
        *flag=true;
        if tag==2 {
            let text=take_message(&mut bytes,ty)?;
            if text.len()>MAX_NAME_BYTES{return Err(E::TooLarge);}
        }else{
            if ty!=WireType::Varint{return Err(E::InvalidReply);}
            let n=encoding::decode_varint(&mut bytes).map_err(|_|E::InvalidReply)?;
            if (tag==1 && (n==0 || n==u64::MAX)) || (tag==3 && n>i32::MAX as u64)
                || (tag==4 && n>1){return Err(E::InvalidReply);}
        }
    }
    if seen[0] && (!full || seen.into_iter().all(|v|v)){Ok(())}else{Err(E::InvalidReply)}
}

fn wire_row_count(body:&[u8],full:bool)->Result<usize,E> {
    if body.len()>MAX_WIRE{return Err(E::TooLarge);}
    // Validate exact wire cardinality and primitive domains BEFORE prost can
    // apply last-value-wins or accept noncanonical bools. The documented
    // response has only repeated tag1; unknown-only is not a known empty list.
    let mut rest=body;
    let mut count=0;
    while !rest.is_empty(){
        let (tag,ty)=encoding::decode_key(&mut rest).map_err(|_|E::InvalidReply)?;
        if tag!=1{return Err(E::InvalidReply);}
        count+=1;
        if count>MAX_ROWS{return Err(E::TooLarge);}
        strict_row(take_message(&mut rest,ty)?,full)?;
    }
    Ok(count)
}

fn decode_rows(body:&[u8])->Result<Rows,E> {
    let count=wire_row_count(body,true)?;
    let reply=CWishlistGetWishlistCategoriesResponse::decode(body).map_err(|_|E::InvalidReply)?;
    decode_categories(count,reply.categories)
}

fn decode_categories(count:usize,categories:Vec<CWishlistCategory>)->Result<Rows,E> {
    if categories.len()!=count{return Err(E::InvalidReply);}
    let mut ids=HashSet::with_capacity(count);
    let mut rows=Vec::with_capacity(count);
    for row in categories {
        let id=row.categoryid.ok_or(E::InvalidReply)?;
        let name=row.name.ok_or(E::InvalidReply)?;
        let item_count=u32::try_from(row.item_count.ok_or(E::InvalidReply)?).map_err(|_|E::InvalidReply)?;
        let notification_opt_in=row.notification_opt_in.ok_or(E::InvalidReply)?;
        if id==0 || id==u64::MAX || !ids.insert(id) || name.trim().is_empty()
            || name.chars().any(char::is_control){return Err(E::InvalidReply);}
        rows.push(WishlistCategory{id,name,item_count,notification_opt_in});
    }
    // Preserve actual server presentation order and all fields. A genuinely
    // successful empty repeated list is Ready([]); no missing fields guessed.
    Ok(rows)
}

fn changes(rows:&[WishlistCategory],edit:WishlistCategoryEdit)->Option<(Rows,Vec<CWishlistSetWishlistCategoryNotificationsRequestCategorySettings>)> {
    let mut after=rows.to_vec();
    let mut updates=Vec::new();
    let mut ids=HashSet::with_capacity(rows.len().min(MAX_ROWS));
    if rows.len()>MAX_ROWS || rows.iter().any(|row|row.id==0||row.id==u64::MAX||!ids.insert(row.id))
        || !edit.has_change(rows){return None;}
    for row in &mut after {
        let selected=match edit {
            WishlistCategoryEdit::Flip(id)=>row.id==id,
            WishlistCategoryEdit::DisableAllOptedIn=>row.notification_opt_in,
        };
        if selected {
            row.notification_opt_in=!row.notification_opt_in;
            updates.push(CWishlistSetWishlistCategoryNotificationsRequestCategorySettings{
                categoryid:Some(row.id),notification_opt_in:Some(row.notification_opt_in),
            });
        }
    }
    (!updates.is_empty()).then_some((after,updates))
}

impl Scope {
    fn uses(self,conn:&Connection)->bool {
        conn.steam_id()==self.owner && conn.is_logged_on() && !conn.is_closed()
    }
    fn authenticated(self,conn:&Connection,packet:&Packet)->bool {
        self.uses(conn) && packet.emsg==emsg::SERVICE_METHOD_RESPONSE
            && packet.header.eresult==Some(eresult::OK)
            && packet.header.steamid.is_none_or(|sender|sender==0||sender==self.owner)
    }
}

async fn read(conn:&Connection,scope:Scope)->Result<Rows,E> {
    if !scope.uses(conn){return Err(E::NotCurrent);}
    // Same existing authenticated Unified request path as
    // discovery_preferences::AuthenticatedStore. Explicit opcode never
    // falls back to NON_AUTHED if the connection closes in this interval.
    let header=proto::CMsgProtoBufHeader{target_job_name:Some(GET.into()),steamid:Some(scope.owner),..Default::default()};
    let packet=tokio::time::timeout(CALL_TIMEOUT,
        conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,&CWishlistGetWishlistCategoriesRequest{}))
        .await.map_err(|_|E::TimedOut)?.map_err(|_|E::ReadUnavailable)?;
    if !scope.authenticated(conn,&packet){return Err(E::ReadUnavailable);}
    decode_rows(&packet.body)
}

async fn read_item(conn:&Connection,scope:Scope,appid:AppId)->Result<Vec<u64>,E> {
    if appid==0 || !scope.uses(conn){return Err(E::NotCurrent);}
    // This owner-only privilege-1 method takes just an AppID. No fallback
    // to anonymous transport, web keys or another account.
    let header=proto::CMsgProtoBufHeader{target_job_name:Some(GET_ITEM.into()),steamid:Some(scope.owner),..Default::default()};
    let packet=tokio::time::timeout(CALL_TIMEOUT,conn.request_with(
        emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,&CWishlistGetItemCategoriesRequest{appid:Some(appid)}
    )).await.map_err(|_|E::TimedOut)?.map_err(|_|E::ReadUnavailable)?;
    if !scope.authenticated(conn,&packet){return Err(E::ReadUnavailable);}
    decode_item_ids(&packet.body)
}

fn decode_item_ids(body:&[u8])->Result<Vec<u64>,E> {
    // The category directory owns presentation metadata. The per-item RPC
    // may omit those protobuf optional fields; only exact IDs are needed.
    let count=wire_row_count(body,false)?;
    let reply=CWishlistGetItemCategoriesResponse::decode(body).map_err(|_|E::InvalidReply)?;
    if reply.categories.len()!=count {return Err(E::InvalidReply);}
    let mut seen=HashSet::with_capacity(count);
    reply.categories.into_iter().map(|row|
        row.categoryid.filter(|id|seen.insert(*id)).ok_or(E::InvalidReply)).collect()
}

fn prove_membership(
    rows:&[WishlistCategory], source:&[AppId], observed:Vec<(AppId,Vec<u64>)>,
)->Result<std::collections::BTreeMap<u64,Vec<AppId>>,E> {
    let mut groups:std::collections::BTreeMap<u64,Vec<AppId>>=rows.iter().map(|row|(row.id,Vec::new())).collect();
    let mut seen=HashSet::with_capacity(source.len());
    for (app,item_rows) in observed {
        if source.binary_search(&app).is_err() || !seen.insert(app){return Err(E::InvalidReply);}
        for id in item_rows {
            // Never infer a match by category name or display position.
            groups.get_mut(&id).ok_or(E::StaleSnapshot)?.push(app);
        }
    }
    if seen.len()!=source.len(){return Err(E::ReadUnavailable);}
    for row in rows {
        let members=groups.get_mut(&row.id).ok_or(E::InvalidReply)?;
        members.sort_unstable();
        if members.len()!=row.item_count as usize || members.windows(2).any(|pair|pair[0]==pair[1]){
            return Err(E::ReadbackMismatch);
        }
    }
    Ok(groups)
}

async fn read_membership(conn:&Connection,scope:Scope,view:&View,source:MembershipSource)
    ->Result<(Rows,Membership),E>
{
    tokio::time::timeout(Duration::from_secs(24),async {
        if !view.live()||!source.live(){return Err(E::NotCurrent);}
        let rows=read(conn,scope).await?;
        if !view.live()||!source.live(){return Err(E::NotCurrent);}
        // No lookup fan-out if the service positively reported no groups.
        let groups=if rows.is_empty(){
            Default::default()
        }else{
            let source_live=&source;
            let observed:Vec<_>=stream::iter(source.app_ids.iter().copied())
                .map(|appid|async move{
                    if !view.live()||!source_live.live(){return Err(E::NotCurrent);}
                    Ok((appid,read_item(conn,scope,appid).await?))
                })
                .buffer_unordered(4).try_collect().await?;
            prove_membership(&rows,&source.app_ids,observed)?
        };
        if !view.live()||!source.live(){return Err(E::NotCurrent);}
        let after=read(conn,scope).await?;
        if !view.live() || !source.live() || !scope.uses(conn){return Err(E::NotCurrent);}
        if !same_snapshot(&rows,&after){return Err(E::StaleSnapshot);}
        Ok((after,Membership{source,groups:Arc::new(groups)}))
    }).await.map_err(|_|E::TimedOut)?
}

async fn write(conn:&Connection,scope:Scope,
    updates:Vec<CWishlistSetWishlistCategoryNotificationsRequestCategorySettings>)->Result<(),E> {
    if !scope.uses(conn){return Err(E::NotCurrent);}
    let mut ids=HashSet::with_capacity(updates.len().min(MAX_ROWS));
    if updates.is_empty() || updates.len()>MAX_ROWS || updates.iter().any(|row|
        !row.categoryid.is_some_and(|id|id!=0&&id!=u64::MAX&&ids.insert(id))
            || row.notification_opt_in.is_none()){return Err(E::InvalidReply);}
    let req=CWishlistSetWishlistCategoryNotificationsRequest{categories:updates};
    let header=proto::CMsgProtoBufHeader{target_job_name:Some(SET.into()),steamid:Some(scope.owner),..Default::default()};
    let packet=tokio::time::timeout(CALL_TIMEOUT,
        conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,&req))
        .await.map_err(|_|E::WriteUnconfirmed)?.map_err(|_|E::WriteUnconfirmed)?;
    if !scope.authenticated(conn,&packet) || !packet.body.is_empty(){return Err(E::WriteUnconfirmed);}
    let _:CWishlistSetWishlistCategoryNotificationsResponse=packet.body().map_err(|_|E::WriteUnconfirmed)?;
    Ok(())
}

#[derive(Clone)]
struct View {
    id:u64,
    lease:Weak<()>,
    tx:watch::Sender<WishlistCategoryReadout>,
}
impl View {
    fn live(&self)->bool {self.lease.strong_count()!=0&&!self.tx.is_closed()}
}

#[derive(Clone)]
struct Reply(Arc<Mutex<Option<oneshot::Sender<WishlistCategoryResult>>>>);
impl Reply {
    fn new(sender:oneshot::Sender<WishlistCategoryResult>)->Self {Self(Arc::new(Mutex::new(Some(sender))))}
    fn live(&self)->bool {self.0.lock().ok().is_some_and(|s|s.as_ref().is_some_and(|s|!s.is_closed()))}
    fn finish(&self,result:WishlistCategoryResult) {
        if let Some(sender)=self.0.lock().ok().and_then(|mut s|s.take()){let _=sender.send(result);}
    }
}

pub(super) struct WriteOutcome {
    rows:Option<Rows>,
    result:Result<(),E>,
}
impl WriteOutcome {
    fn error(error:E)->Self{Self{rows:None,result:Err(error)}}
}

// Wire order is presentation only. Exact full values are compared by the
// already-validated unique real IDs; a server reorder cannot target a
// neighboring category or misrepresent a confirmed write.
fn same_snapshot(a:&[WishlistCategory],b:&[WishlistCategory])->bool {
    a.len()==b.len() && a.iter().all(|row|b.iter().find(|r|r.id==row.id)==Some(row))
}

async fn run_write<R,RF,W,WF,C>(mut read:R,write:W,current:C,before:&[WishlistCategory],edit:WishlistCategoryEdit)->WriteOutcome
where R:FnMut()->RF, RF:Future<Output=Result<Rows,E>>,
      W:FnOnce(Vec<CWishlistSetWishlistCategoryNotificationsRequestCategorySettings>)->WF,
      WF:Future<Output=Result<(),E>>, C:Fn()->bool {
    if !current(){return WriteOutcome::error(E::NotCurrent);}
    let fresh=match read().await{Ok(rows)=>rows,Err(e)=>return WriteOutcome::error(e)};
    if !current(){return WriteOutcome::error(E::NotCurrent);}
    if !same_snapshot(&fresh,before) {
        return WriteOutcome{rows:Some(fresh),result:Err(E::StaleSnapshot)};
    }
    let Some((expected,updates))=changes(&fresh,edit)else{
        return WriteOutcome{rows:Some(fresh),result:Err(E::StaleSnapshot)};
    };
    if !current(){return WriteOutcome::error(E::NotCurrent);}
    // Exact changed IDs only. Remote service has no CAS; a race after
    // preflight cannot be atomic. Only full subsequent readback and OK
    // acknowledge a save. Never retry a timed-out or ambiguous write.
    let sent=write(updates).await;
    if !current(){return WriteOutcome::error(E::WriteUnconfirmed);}
    let after=match read().await{Ok(rows)=>rows,Err(_)=>return WriteOutcome::error(E::WriteUnconfirmed)};
    if !current(){return WriteOutcome::error(E::WriteUnconfirmed);}
    let result=if sent.is_err(){Err(E::WriteUnconfirmed)}
        else if !same_snapshot(&after,&expected) {Err(E::ReadbackMismatch)} else {Ok(())};
    // A failed or mismatched write readback is not an authoritative
    // directory: it may omit untouched rows or carry their older metadata.
    // Withhold the Ready witness and recover by an explicit fresh read.
    WriteOutcome{rows:result.is_ok().then_some(after),result}
}

pub(super) enum Outcome { Read(Result<Rows,E>), Members(Result<(Rows,Membership),E>), Write(WriteOutcome) }
pub(super) enum Completion {
    Closed(u64),
    Finished{scope:Scope,view:u64,request:u64,outcome:Outcome},
}
type Job=Pin<Box<dyn Future<Output=Completion>+Send>>;

pub(super) struct Gate {
    scope:Option<Scope>,
    view:Option<View>,
    current:Option<(Arc<()>,WishlistCategorySnapshot)>,
    job:Option<Job>,
    request:Option<u64>,
    write:Option<Reply>,
    /// Global request monotonic floor at actual connection/login retirement.
    /// Reconnect can preserve login_epoch; never rebind old queued commands.
    transport_floor:u64,
    latest_view:u64,
}
impl Default for Gate {
    fn default()->Self{
        Self{scope:None,view:None,current:None,job:None,request:None,write:None,
            transport_floor:next_request().unwrap_or(u64::MAX),latest_view:0}
    }
}
impl Gate {
    pub(super) fn retire_transport(&mut self) {
        self.retire();
        self.transport_floor=next_request().unwrap_or(u64::MAX);
    }
    fn admits_request(&self,id:u64)->bool {id!=0&&id>self.transport_floor}

    pub(super) fn retire(&mut self) {
        self.job=None;self.current=None;self.request=None;self.scope=None;
        if let Some(reply)=self.write.take(){reply.finish(Err(E::WriteUnconfirmed));}
        if let Some(view)=self.view.take(){view.tx.send_replace(WishlistCategoryReadout::Unavailable(E::NotCurrent));}
    }

    fn publish(&mut self,scope:Scope,request:u64,result:Result<Rows,E>)->Option<WishlistCategorySnapshot> {
        self.publish_with_membership(scope,request,result.map(|rows|(rows,None)))
    }

    fn publish_with_membership(
        &mut self,scope:Scope,request:u64,result:Result<(Rows,Option<Membership>),E>,
    )->Option<WishlistCategorySnapshot> {
        self.current=None;
        let view=self.view.as_ref().filter(|view|view.live())?;
        let (rows,membership)=match result {
            Ok(rows)=>rows,Err(e)=>{view.tx.send_replace(WishlistCategoryReadout::Unavailable(e));return None;}
        };
        let witness=Arc::new(());
        let snapshot=WishlistCategorySnapshot{scope,view_id:view.id,request_id:request,rows:rows.into(),
            view_lease:view.lease.clone(),witness:Arc::downgrade(&witness),membership};
        self.current=Some((witness,snapshot.clone()));
        view.tx.send_replace(WishlistCategoryReadout::Ready(snapshot.clone()));
        Some(snapshot)
    }
    fn current_snapshot(&self,scope:Scope,offered:&WishlistCategorySnapshot)->Option<&WishlistCategorySnapshot> {
        let (token,actual)=self.current.as_ref()?;
        let view=self.view.as_ref().filter(|v|v.live())?;
        (self.scope==Some(scope)&&offered.scope==scope&&actual.scope==scope
            && offered.view_id==view.id&&actual.view_id==view.id&&offered.request_id==actual.request_id
            && Weak::ptr_eq(&offered.view_lease,&view.lease)&&Weak::ptr_eq(&offered.witness,&Arc::downgrade(token))
            && offered.rows==actual.rows).then_some(actual)
    }

    pub(super) fn submit(&mut self,request:WishlistCategoryRequest,live:Option<Scope>,conn:&Connection) {
        let Some(intent)=request.take()else{return;};
        let Some(scope)=live.filter(|scope|scope.uses(conn))else{self.retire();reject(intent,E::NotCurrent);return;};
        if self.scope.is_some()&&self.scope!=Some(scope){self.retire_transport();}
        let id=match &intent {Intent::Watch{id,..}|Intent::Set{id,..}=>*id};
        if !self.admits_request(id){reject(intent,E::NotCurrent);return;}
        match intent {
            Intent::Watch{id,owner,epoch,lease,tx,membership}=>{
                let view=View{id,lease,tx};
                if !scope.belongs(owner,epoch)||!view.live()||id<=self.latest_view {
                    view.tx.send_replace(WishlistCategoryReadout::Unavailable(E::NotCurrent));return;
                }
                self.retire();
                self.latest_view=id;self.scope=Some(scope);self.view=Some(view.clone());self.request=Some(id);
                let conn=conn.clone();
                self.job=Some(Box::pin(async move{
                    let outcome = match membership {
                        Some(source) if view.live() => Outcome::Members(read_membership(&conn,scope,&view,source).await),
                        Some(_) => Outcome::Members(Err(E::NotCurrent)),
                        None if view.live() => Outcome::Read(read(&conn,scope).await),
                        None => Outcome::Read(Err(E::NotCurrent)),
                    };
                    Completion::Finished{scope,view:id,request:id,outcome}
                }));
            }
            Intent::Set{id,snapshot,edit,reply}=>{
                if reply.is_closed(){return;}
                if self.job.is_some()||self.write.is_some(){let _=reply.send(Err(E::Busy));return;}
                let Some(actual)=self.current_snapshot(scope,&snapshot)else{
                    let _=reply.send(Err(E::StaleSnapshot));return;
                };
                if id<=actual.request_id || actual.membership.is_some() || !edit.has_change(&actual.rows){let _=reply.send(Err(E::StaleSnapshot));return;}
                let before=actual.rows.clone();
                let Some(view)=self.view.as_ref().cloned()else{let _=reply.send(Err(E::NotCurrent));return;};
                let response=Reply::new(reply);
                self.current=None;self.request=Some(id);self.write=Some(response.clone());
                view.tx.send_replace(WishlistCategoryReadout::Saving);
                let conn=conn.clone();
                self.job=Some(Box::pin(async move{
                    let conn_ref=&conn;
                    let result=run_write(||read(conn_ref,scope),|delta|write(conn_ref,scope,delta),
                        ||view.live()&&response.live()&&scope.uses(&conn),&before,edit).await;
                    Completion::Finished{scope,view:view.id,request:id,outcome:Outcome::Write(result)}
                }));
            }
        }
    }

    pub(super) async fn next(&mut self)->Completion {
        let Some(view)=self.view.as_ref()else{return std::future::pending().await;};
        let id=view.id;
        match self.job.as_mut(){
            Some(job)=>tokio::select!{biased;
                _=view.tx.closed()=>Completion::Closed(id),
                result=job=>result,
            },
            None=>{view.tx.closed().await;Completion::Closed(id)}
        }
    }

    pub(super) fn complete(&mut self,done:Completion,live:Option<Scope>,conn:&Connection) {
        let (scope,view,request,outcome)=match done{
            Completion::Closed(id)=>{if self.view.as_ref().is_some_and(|v|v.id==id){self.retire();}return;}
            Completion::Finished{scope,view,request,outcome}=>(scope,view,request,outcome),
        };
        if self.request!=Some(request)||self.view.as_ref().is_none_or(|v|v.id!=view){return;}
        self.job=None;self.request=None;
        if live!=Some(scope)||self.scope!=Some(scope)||!scope.uses(conn)
            ||self.view.as_ref().is_none_or(|v|!v.live()){self.retire();return;}
        match outcome{
            Outcome::Read(result)=>{self.publish(scope,request,result);}
            Outcome::Members(result)=>{
                self.publish_with_membership(scope,request,result.map(|(rows,proof)|(rows,Some(proof))));
            }
            Outcome::Write(outcome)=>{
                let readback=match outcome.rows{
                    Some(rows)=>self.publish(scope,request,Ok(rows)),
                    None=>self.publish(scope,request,Err(outcome.result.err().unwrap_or(E::WriteUnconfirmed))),
                };
                if let Some(reply)=self.write.take(){
                    reply.finish(outcome.result.and_then(|_|readback.ok_or(E::WriteUnconfirmed)));
                }
            }
        }
    }
}
impl Drop for Gate {fn drop(&mut self){self.retire();}}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell,RefCell};
    use proto::webui::CWishlistCategory;
    fn row(id:u64,name:&str,enabled:bool)->WishlistCategory{
        WishlistCategory{id,name:name.into(),item_count:2,notification_opt_in:enabled}
    }
    fn wire(id:u64,name:&str,enabled:bool)->CWishlistCategory{
        CWishlistCategory{categoryid:Some(id),name:Some(name.into()),item_count:Some(2),notification_opt_in:Some(enabled)}
    }
    fn encode(rows:Vec<CWishlistCategory>)->Vec<u8>{CWishlistGetWishlistCategoriesResponse{categories:rows}.encode_to_vec()}
    #[test]
    fn m28v_wishlist_group_requires_complete_exact_membership_even_for_empty() {
        let mut a=row(7,"same",false);a.item_count=1;
        let mut b=row(9,"same",false);b.item_count=0;
        let rows=[a.clone(),b];
        let map=prove_membership(&rows,&[3,29],vec![(29,vec![]),(3,vec![7])]).unwrap();
        assert_eq!(map[&7],[3]);assert!(map[&9].is_empty());
        assert!(prove_membership(&rows,&[3,29],vec![(3,vec![7])]).is_err());
        assert!(prove_membership(&rows,&[3,29],vec![(3,vec![7]),(3,vec![])]).is_err());
        assert!(prove_membership(&rows,&[3,29],vec![(3,vec![]),(29,vec![])]).is_err());
        assert!(prove_membership(&rows,&[3,29],vec![(3,vec![9]),(29,vec![])]).is_err());
        assert!(prove_membership(&rows,&[3,29],vec![(3,vec![71]),(29,vec![])]).is_err());
    }

    #[test]
    fn m28v_wishlist_item_reply_validates_presence_of_exact_unique_ids() {
        let row=CWishlistCategory{categoryid:Some(7),..Default::default()};
        let reply=|categories|CWishlistGetItemCategoriesResponse{categories}.encode_to_vec();
        assert_eq!(decode_item_ids(&reply(vec![row.clone()])),Ok(vec![7]));
        assert_eq!(decode_item_ids(&[]),Ok(vec![]));
        assert!(decode_item_ids(&reply(vec![row.clone(),row])).is_err());
        assert!(decode_item_ids(&reply(vec![CWishlistCategory::default()])).is_err());
        assert!(decode_item_ids(&[0x10,0x01]).is_err());
    }

    #[test]
    fn w52_wishlist_categories_strict_empty_rows_and_unknown_wire() {
        assert!(decode_rows(&[]).unwrap().is_empty());
        let good=encode(vec![wire(9,"synthetic alpha",true),wire(7,"synthetic beta",false)]);
        let rows=decode_rows(&good).unwrap();
        assert_eq!(rows,vec![row(9,"synthetic alpha",true),row(7,"synthetic beta",false)]);
        let mut missing=wire(9,"synthetic",true);missing.notification_opt_in=None;
        assert_eq!(decode_rows(&encode(vec![missing])),Err(E::InvalidReply));
        let mut missing=wire(9,"synthetic",true);missing.name=None;
        assert_eq!(decode_rows(&encode(vec![missing])),Err(E::InvalidReply));
        let mut missing=wire(9,"synthetic",true);missing.item_count=None;
        assert_eq!(decode_rows(&encode(vec![missing])),Err(E::InvalidReply));
        let mut missing=wire(9,"synthetic",true);missing.categoryid=None;
        assert_eq!(decode_rows(&encode(vec![missing])),Err(E::InvalidReply));
        for bad in [wire(0,"synthetic",true),wire(u64::MAX,"synthetic",true),wire(9,"",true),
            wire(9,"synthetic\n",false)] {
            assert_eq!(decode_rows(&encode(vec![bad])),Err(E::InvalidReply));
        }
        assert_eq!(decode_rows(&encode(vec![wire(9,"a",true),wire(9,"b",false)])),Err(E::InvalidReply));
        let mut negative=wire(9,"synthetic",true);negative.item_count=Some(-1);
        assert_eq!(decode_rows(&encode(vec![negative])),Err(E::InvalidReply));
        let mut repeated=wire(9,"synthetic",true).encode_to_vec();repeated.extend([0x20,0]);
        assert_eq!(strict_row(&repeated,true),Err(E::InvalidReply));
        let mut unknown=wire(9,"synthetic",true).encode_to_vec();unknown.extend([0x28,1]);
        assert_eq!(strict_row(&unknown,true),Err(E::InvalidReply));
        let mut bad_bool=wire(9,"synthetic",true).encode_to_vec();*bad_bool.last_mut().unwrap()=2;
        assert_eq!(strict_row(&bad_bool,true),Err(E::InvalidReply));
        assert_eq!(decode_rows(&[0x10,1]),Err(E::InvalidReply));
        assert_eq!(decode_rows(&[0x0a,8,1]),Err(E::InvalidReply));
        assert_eq!(decode_rows(&vec![0;MAX_WIRE+1]),Err(E::TooLarge));
        assert_eq!(decode_rows(&encode(vec![wire(9,&"a".repeat(MAX_NAME_BYTES+1),true)])),Err(E::TooLarge));
        assert_eq!(decode_rows(&encode((1..=MAX_ROWS as u64+1).map(|id|wire(id,"a",false)).collect())),Err(E::TooLarge));
    }

    #[test]
    fn w52_wishlist_categories_delta_only_real_single_or_all_current_true() {
        let rows=vec![row(7,"a",true),row(9,"b",false),row(11,"c",true)];
        let (after,delta)=changes(&rows,WishlistCategoryEdit::Flip(9)).unwrap();
        assert_eq!(delta.iter().map(|d|(d.categoryid,d.notification_opt_in)).collect::<Vec<_>>(),[(Some(9),Some(true))]);
        assert_eq!(&after[0],&rows[0]);assert_eq!(&after[2],&rows[2]);
        let (after,delta)=changes(&rows,WishlistCategoryEdit::DisableAllOptedIn).unwrap();
        assert_eq!(delta.iter().map(|d|(d.categoryid,d.notification_opt_in)).collect::<Vec<_>>(),[(Some(7),Some(false)),(Some(11),Some(false))]);
        assert_eq!(after[1],rows[1]);assert!(after.iter().all(|r|!r.notification_opt_in));
        assert!(changes(&after,WishlistCategoryEdit::DisableAllOptedIn).is_none());
        for invalid in [0,13,u64::MAX]{assert!(changes(&rows,WishlistCategoryEdit::Flip(invalid)).is_none());}
        assert!(changes(&[row(0,"synthetic",true)],WishlistCategoryEdit::DisableAllOptedIn).is_none());
        assert!(changes(&[row(u64::MAX,"synthetic",true)],WishlistCategoryEdit::DisableAllOptedIn).is_none());
        assert!(changes(&[row(7,"a",true),row(7,"b",true)],WishlistCategoryEdit::DisableAllOptedIn).is_none());
    }

    #[test]
    fn w52_wishlist_category_gate_retires_exact_scope_and_queued_generation_floor() {
        let mut gate=Gate::default();
        let view_id=next_request().unwrap();
        assert!(gate.admits_request(view_id));
        let lease=Arc::new(());
        let (tx,_rx)=watch::channel(WishlistCategoryReadout::Loading);
        let scope=Scope::new(42,7,0,true).unwrap();
        gate.scope=Some(scope);gate.view=Some(View{id:view_id,lease:Arc::downgrade(&lease),tx});
        gate.latest_view=view_id;
        let first=gate.publish(scope,view_id,Ok(vec![row(9,"synthetic",true)])).unwrap();
        assert!(gate.current_snapshot(scope,&first).is_some());
        assert!(gate.current_snapshot(Scope::new(42,7,1,true).unwrap(),&first).is_none());
        assert!(gate.current_snapshot(Scope::new(42,8,0,true).unwrap(),&first).is_none());
        assert!(gate.current_snapshot(Scope::new(43,7,0,true).unwrap(),&first).is_none());
        let second=gate.publish(scope,next_request().unwrap(),Ok(vec![row(9,"synthetic",true)])).unwrap();
        assert!(gate.current_snapshot(scope,&first).is_none());
        assert!(gate.current_snapshot(scope,&second).is_some());
        let stale_queued=next_request().unwrap();
        gate.retire_transport();
        assert!(!gate.admits_request(stale_queued));
        assert!(gate.admits_request(next_request().unwrap()));
        assert!(gate.current_snapshot(scope,&second).is_none());
        assert_eq!(second.witness.strong_count(),0);
        // A copied snapshot cannot survive the exact UI view either.
        let other=next_request().unwrap();
        let (tx,_rx)=watch::channel(WishlistCategoryReadout::Loading);
        gate.scope=Some(scope);gate.view=Some(View{id:other,lease:Arc::downgrade(&lease),tx});
        let current=gate.publish(scope,other,Ok(vec![])).unwrap();
        assert!(gate.current_snapshot(scope,&current).is_some());
        drop(lease);
        assert!(gate.current_snapshot(scope,&current).is_none());
    }

    #[tokio::test]
    async fn w52_wishlist_categories_preflight_readback_cancel_and_no_automatic_repeat() {
        let original=vec![row(7,"a",true),row(9,"b",false)];
        let after=changes(&original,WishlistCategoryEdit::Flip(9)).unwrap().0;
        let live=Cell::new(true);
        let mut reordered=original.clone();reordered.reverse();
        let reads=RefCell::new(vec![Ok(reordered),Ok(after.clone())].into_iter());
        let calls=Cell::new(0);
        let valid=run_write(||std::future::ready(reads.borrow_mut().next().unwrap()),
            |delta|{calls.set(calls.get()+1);assert_eq!(delta.len(),1);assert_eq!(delta[0].categoryid,Some(9));std::future::ready(Ok(()))},
            ||live.get(),&original,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(valid.result,Ok(()));assert_eq!(valid.rows,Some(after.clone()));assert_eq!(calls.get(),1);
        let mut changed=original.clone();changed[0].item_count+=1;
        let stale=run_write(||std::future::ready(Ok(changed.clone())),
            |_|{calls.set(calls.get()+1);std::future::ready(Ok(()))},
            ||live.get(),&original,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(stale.result,Err(E::StaleSnapshot));assert_eq!(stale.rows,Some(changed));assert_eq!(calls.get(),1);
        let expired=run_write(||{live.set(false);std::future::ready(Ok(original.clone()))},
            |_|{calls.set(calls.get()+1);std::future::ready(Ok(()))},
            ||live.get(),&original,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(expired.result,Err(E::NotCurrent));assert_eq!(calls.get(),1);
        live.set(true);
        let reads=RefCell::new(vec![Ok(original.clone()),Ok(original.clone())].into_iter());
        let mismatch=run_write(||std::future::ready(reads.borrow_mut().next().unwrap()),
            |_|{calls.set(calls.get()+1);std::future::ready(Ok(()))},
            ||live.get(),&original,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(mismatch.result,Err(E::ReadbackMismatch));assert_eq!(calls.get(),2);
        let reads=RefCell::new(vec![Ok(original.clone()),Ok(after)].into_iter());
        let ambiguous=run_write(||std::future::ready(reads.borrow_mut().next().unwrap()),
            |_|{calls.set(calls.get()+1);std::future::ready(Err(E::WriteUnconfirmed))},
            ||live.get(),&original,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(ambiguous.result,Err(E::WriteUnconfirmed));assert_eq!(calls.get(),3);
        let lost=run_write(||std::future::ready(Ok(original.clone())),
            |_|{calls.set(calls.get()+1);live.set(false);std::future::ready(Ok(()))},
            ||live.get(),&original,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(lost.result,Err(E::WriteUnconfirmed));assert!(lost.rows.is_none());assert_eq!(calls.get(),4);
    }

    #[tokio::test]
    async fn m46t_category_rename_reorder_delete_cannot_retarget_old_page() {
        let old=vec![row(7,"same",false),row(9,"same",false),row(11,"third",true)];
        let mut fresh=vec![old[2].clone(),old[0].clone(),old[1].clone()];
        fresh[2].name="renamed".into();
        let calls=Cell::new(0);
        // Rename and reorder have the same IDs but the old page is stale.
        let result=run_write(||std::future::ready(Ok(fresh.clone())),
            |_|{calls.set(calls.get()+1);std::future::ready(Ok(()))},
            ||true,&old,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(result.result,Err(E::StaleSnapshot));
        assert_eq!(result.rows,Some(fresh.clone()));
        assert_eq!(calls.get(),0);

        // Deleting the selected category must not flip its successor.
        let remaining=vec![fresh[0].clone(),fresh[1].clone()];
        let result=run_write(||std::future::ready(Ok(remaining.clone())),
            |_|{calls.set(calls.get()+1);std::future::ready(Ok(()))},
            ||true,&fresh,WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(result.result,Err(E::StaleSnapshot));
        assert_eq!(result.rows,Some(remaining.clone()));
        assert_eq!(calls.get(),0);
        assert!(changes(&remaining,WishlistCategoryEdit::Flip(9)).is_none());

        // With the new snapshot, even a concurrent pure reorder only
        // writes the exact intended ID, never the row occupying an old index.
        let mut reordered=remaining.clone();reordered.reverse();
        let expected=vec![row(7,"same",true),remaining[0].clone()];
        let reads=RefCell::new(vec![Ok(reordered),Ok(expected.clone())].into_iter());
        let result=run_write(||std::future::ready(reads.borrow_mut().next().unwrap()),
            |delta|{
                calls.set(calls.get()+1);
                assert_eq!(delta.len(),1);
                assert_eq!(delta[0].categoryid,Some(7));
                assert_eq!(delta[0].notification_opt_in,Some(true));
                std::future::ready(Ok(()))
            },||true,&remaining,WishlistCategoryEdit::Flip(7)).await;
        assert_eq!(result.result,Ok(()));
        assert_eq!(result.rows,Some(expected));
        assert_eq!(calls.get(),1);

        // Old per-app responses referencing a deleted group fail closed.
        let mut survivors=remaining;survivors[0].item_count=1;survivors[1].item_count=1;
        assert!(prove_membership(&survivors,&[3,29],vec![(3,vec![9]),(29,vec![11])]).is_err());
        let groups=prove_membership(&survivors,&[3,29],vec![(29,vec![11]),(3,vec![7])]).unwrap();
        assert_eq!(groups[&7],[3]);assert_eq!(groups[&11],[29]);
    }

    #[tokio::test]
    async fn m54w_late_renamed_directory_and_short_reply_cannot_replace_readback() {
        let original = vec![row(7, "old label", true), row(9, "shared", false), row(11, "unrelated", true)];
        let mut edited = original.clone();
        edited[0].name = "intermediate label".into();
        let mut before = edited.clone();
        before[0].name = "shared".into();
        before.reverse();
        let edit = WishlistCategoryEdit::Flip(9);
        let mut full_readback = before.clone();
        full_readback[1].notification_opt_in = true;
        full_readback.rotate_left(1);

        let mut stale = full_readback.clone();
        stale.iter_mut().find(|r| r.id == 7).unwrap().name = edited[0].name.clone();
        let mut short = full_readback.clone();
        short.retain(|r| r.id != 11);
        let mut overlapping = short.clone();
        overlapping.push(short[0].clone());
        let mut observed = Vec::new();
        for (after, result) in [
            (Ok(stale), Err(E::ReadbackMismatch)),
            (Ok(short), Err(E::ReadbackMismatch)),
            (decode_categories(overlapping.len(), overlapping.into_iter()
                .map(|r| wire(r.id, &r.name, r.notification_opt_in)).collect()), Err(E::WriteUnconfirmed)),
            (Ok(full_readback.clone()), Ok(())),
        ] {
            let mut preflight = before.clone();
            preflight.rotate_right(1);
            let reads = RefCell::new([Ok(preflight), after].into_iter());
            let outcome = run_write(|| std::future::ready(reads.borrow_mut().next().unwrap()),
                |settings| {
                    observed.push(settings.iter().map(|s| (s.categoryid, s.notification_opt_in)).collect::<Vec<_>>());
                    std::future::ready(Ok(()))
                }, || true, &before, edit).await;
            assert_eq!(outcome.result, result);
            assert_eq!(outcome.rows, result.is_ok().then(|| full_readback.clone()));
        }
        assert_eq!(observed, vec![vec![(Some(9), Some(true))]; 4]);
        assert_eq!(full_readback.iter().find(|r| r.id == 7), before.iter().find(|r| r.id == 7));
        assert_eq!(full_readback.iter().find(|r| r.id == 11), before.iter().find(|r| r.id == 11));
    }

    #[tokio::test]
    async fn m54w_partial_disable_or_lost_ack_cannot_publish_a_new_edit_snapshot() {
        let before = vec![row(7, "same", true), row(9, "same", true), row(11, "unrelated", false)];
        let mut partial = before.clone();
        partial[0].notification_opt_in = false;
        let mut full = partial.clone();
        full[1].notification_opt_in = false;
        for (after, transport, expected) in [
            (partial.clone(), Ok(()), Err(E::ReadbackMismatch)),
            (partial, Err(E::TimedOut), Err(E::WriteUnconfirmed)),
            (full.clone(), Err(E::TimedOut), Err(E::WriteUnconfirmed)),
            (full.clone(), Ok(()), Ok(())),
        ] {
            let reads = RefCell::new([before.clone(), after].into_iter());
            let writes = Cell::new(0);
            let outcome = run_write(|| std::future::ready(Ok(reads.borrow_mut().next().unwrap())),
                |settings| {
                    writes.set(writes.get()+1);
                    assert_eq!(settings.iter().map(|s| (s.categoryid, s.notification_opt_in)).collect::<Vec<_>>(),
                        [(Some(7), Some(false)), (Some(9), Some(false))]);
                    std::future::ready(transport)
                }, || true, &before, WishlistCategoryEdit::DisableAllOptedIn).await;
            assert_eq!(writes.get(), 1);
            assert_eq!(outcome.result, expected);
            assert_eq!(outcome.rows, expected.is_ok().then(|| full.clone()));
        }
        assert_eq!(full[2], before[2]);
    }

    #[tokio::test]
    async fn m54w_cancelled_after_readback_cannot_publish_even_an_exact_snapshot() {
        let before = vec![row(7, "same", true), row(9, "same", false)];
        let mut after = before.clone();
        after[1].notification_opt_in = true;
        let reads = Cell::new(0);
        let live = Cell::new(true);
        let writes = Cell::new(0);
        let outcome = run_write(|| {
            let n = reads.get();
            reads.set(n+1);
            if n == 0 { return std::future::ready(Ok(before.clone())); }
            live.set(false);
            std::future::ready(Ok(after.clone()))
        }, |settings| {
            writes.set(writes.get()+1);
            assert_eq!(settings.len(), 1);
            assert_eq!(settings[0].categoryid, Some(9));
            std::future::ready(Ok(()))
        }, || live.get(), &before, WishlistCategoryEdit::Flip(9)).await;
        assert_eq!(reads.get(), 2);
        assert_eq!(writes.get(), 1);
        assert_eq!(outcome.result, Err(E::WriteUnconfirmed));
        assert!(outcome.rows.is_none());
    }
}
