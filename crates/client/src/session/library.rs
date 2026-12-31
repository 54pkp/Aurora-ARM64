//! SteamOS compatibility enrichment of a proven PICS library. The public
//! StoreBrowse HTTPS path is not a route for private owned-library AppIDs.
use model::{AppId, OwnedApp, SteamId};
use net::Connection;
use crate::{StoreOsCoverage, StoreOsCoveragePublication, StoreOsResumeOffer};
use proto::{CMsgProtoBufHeader, CStoreBrowseGetItemsRequest, CStoreBrowseGetItemsResponse, StoreBrowseItemDataRequest, StoreItemId};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

const METHOD: &str = "StoreBrowse.GetItems#1";
const MAX_BATCH: usize = 64;
const MAX_REPLY_BYTES: usize = 512 * 1024;
const MAX_SWEEP: usize = 16_384;
const MIN_GAP: Duration = Duration::from_millis(250);
const VIEW_GAP: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(4);
const SWEEP_BUDGET: Duration = Duration::from_secs(90);
// At most two same-sweep retries in total, never a new catalog or public route.
const RETRY_DELAYS: [Duration;2] = [Duration::from_secs(2),Duration::from_secs(5)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StoreOsScope {
    pub owner: SteamId,
    pub generation: u64,
    pub epoch: u64,
    pub turn: u64,
}

impl StoreOsScope {
    pub(super) fn publication(self,status:StoreOsCoverage)->StoreOsCoveragePublication {
        StoreOsCoveragePublication{owner:self.owner,epoch:self.epoch,generation:self.generation,turn:self.turn,status,resume:None}
    }
    fn owns(self, conn: &Connection) -> bool {
        self.owner != 0 && self.turn != 0 && conn.is_logged_on()
            && !conn.is_closed() && conn.steam_id() == self.owner
    }
}

pub(super) struct StoreOsUpdate {
    pub view: Option<Vec<OwnedApp>>,
    pub coverage: StoreOsCoverage,
    pub resume:Option<StoreOsResumeOffer>,
}

pub(super) struct StoreOsReceipt {
    scope: StoreOsScope,
    leg:u8,
    rows: HashMap<AppId, u8>,
    finished: bool,
    // Only an exhausted automatic transient attempt may return this exact
    // still-lawful suffix. It never carries a new catalog.
    remainder:Option<SweepWork>,
}

/// The separate, ephemeral view cannot become a PICS checkpoint or offline
/// account cache. A new catalog turn, reconnect, or logout retires the worker.
#[derive(Default)]
pub(super) struct StoreOsLane {
    pending: Option<StoreOsScope>,
    requested: Option<StoreOsScope>,
    retired_scope:Option<StoreOsScope>,
    task: Option<JoinHandle<()>>,
    order: Vec<AppId>,
    // Immutable exact initial sweep targets (including MAX_SWEEP truncation).
    // A later receipt or resume may only narrow this set, never add an AppID.
    admitted: HashSet<AppId>,
    rows: HashMap<AppId, u8>,
    projected: bool,
    leg:u8,
    offer:Option<(StoreOsResumeOffer,SweepWork)>,
    serial:u64,
}

impl Drop for StoreOsLane {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl StoreOsLane {
    pub(super) fn start(
        &mut self, scope: StoreOsScope, conn: Connection, apps: &[OwnedApp],
        priority: Option<AppId>, tx: mpsc::UnboundedSender<StoreOsReceipt>,
    ) -> Option<StoreOsCoverage> {
        if !scope.owns(&conn) || self.requested.is_some() || self.retired_scope==Some(scope) {
            return None;
        }
        self.retired_scope=None;
        let ids = candidate_ids(apps, priority);
        self.order = apps.iter().map(|a| a.app_id).collect();
        self.admitted = ids.iter().copied().collect();
        self.requested = Some(scope);
        self.leg=0;
        self.offer=None;
        // No remaining lawful StoreBrowse targets is not necessarily full
        // coverage: an eligible demo may lack a PICS verdict, and is outside
        // the existing game-only request policy. Never certify it as empty.
        if ids.is_empty() {
            return Some(coverage(apps.iter(), &self.rows, true));
        }
        self.pending = Some(scope);
        let work=SweepWork::initial(ids,Instant::now());
        self.task = Some(tokio::spawn(async move {
            resolve(&conn, scope, 0, work, tx).await;
        }));
        Some(StoreOsCoverage::Loading)
    }

    #[cfg(test)]
    fn accept(&mut self,live:StoreOsScope,receipt:StoreOsReceipt,apps:&HashMap<AppId,OwnedApp>)->Option<Vec<OwnedApp>> {
        self.accept_update(live,receipt,apps)?.view
    }

    pub(super) fn accept_update(
        &mut self, live: StoreOsScope, receipt: StoreOsReceipt,
        apps: &HashMap<AppId, OwnedApp>,
    ) -> Option<StoreOsUpdate> {
        if self.pending != Some(live) || receipt.scope != live || receipt.leg!=self.leg {
            return None;
        }
        if receipt.finished {
            self.pending = None;
            drop(self.task.take());
        }

        // The worker supplies disjoint deltas, not complete library snapshots.
        // Only current unknown PICS game rows may be enriched, and a later
        // receipt cannot retract the first proof for an app.
        let mut changed = false;
        for (id, category) in receipt.rows {
            if !matches!(category, 1 | 2) || !self.admitted.contains(&id)
                || !apps.get(&id).is_some_and(|app| app.app_id == id && sweep_unknown_game(app))
            {
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = self.rows.entry(id) {
                entry.insert(category);
                changed = true;
            }
        }
        if !changed && !receipt.finished {
            return None;
        }
        let view=if changed {projection(&self.order,apps,&self.admitted,&self.rows)}else{None};
        self.projected |= view.is_some();
        let coverage=coverage(apps.values(),&self.rows,receipt.finished);
        // Terminal-only one-use offer. A manual leg never offers another.
        let resume=if receipt.finished&&self.leg==0&&coverage==StoreOsCoverage::Incomplete {
            receipt.remainder.and_then(|work|self.offer_remainder(live,apps,work,Instant::now()))
        }else{None};
        Some(StoreOsUpdate {view,coverage,resume})
    }

    fn offer_remainder(&mut self,scope:StoreOsScope,apps:&HashMap<AppId,OwnedApp>,mut work:SweepWork,now:Instant)->Option<StoreOsResumeOffer>{
        if self.requested!=Some(scope)||self.pending.is_some()||self.leg!=0||self.offer.is_some(){return None;}
        // Same exact accepted catalogue only; remove independently verified
        // entries rather than re-requesting them. Any missing/non-game ID
        // is a changed catalog, not permission to look up a new target.
        if work.ids.iter().any(|id| !self.admitted.contains(id) ||
            !apps.get(id).is_some_and(|a|a.app_id==*id && a.app_id!=0 && a.kind=="game")){return None;}
        work.ids.retain(|id| apps.get(id).is_some_and(sweep_unknown_game)&&!self.rows.contains_key(id));
        work.trim_remaining(now)?;
        let serial=self.serial.checked_add(1)?;
        let offer=StoreOsResumeOffer{owner:scope.owner,epoch:scope.epoch,generation:scope.generation,turn:scope.turn,
            serial,expires:(work.deadline-MIN_GAP).into_std()};
        self.serial=serial;
        self.offer=Some((offer,work));
        Some(offer)
    }

    fn take_resume(&mut self,scope:StoreOsScope,offer:StoreOsResumeOffer,apps:&HashMap<AppId,OwnedApp>,now:Instant)->Option<SweepWork>{
        if self.requested!=Some(scope)||self.pending.is_some()||self.leg!=0
            ||!offer.matches_scope(scope.owner,scope.epoch,scope.generation,scope.turn)
            ||self.offer.as_ref().is_none_or(|(expected,_)|*expected!=offer){return None;}
        let (_,mut work)=self.offer.take()?;
        // Consume even if a matching late attempt has lost its time or proof.
        if !offer.valid_at(now.into_std())
            ||work.ids.iter().any(|id| !self.admitted.contains(id) ||
                !apps.get(id).is_some_and(|a|a.app_id==*id && a.app_id!=0 && a.kind=="game")){return None;}
        work.ids.retain(|id|apps.get(id).is_some_and(sweep_unknown_game)&&!self.rows.contains_key(id));
        work.trim_remaining(now)?;
        work.next=now+MIN_GAP;
        self.leg=1;
        self.pending=Some(scope);
        Some(work)
    }

    pub(super) fn resume(&mut self,scope:StoreOsScope,offer:StoreOsResumeOffer,conn:Connection,
        apps:&HashMap<AppId,OwnedApp>,tx:mpsc::UnboundedSender<StoreOsReceipt>)->Option<StoreOsCoverage>{
        if !scope.owns(&conn){return None;}
        let work=self.take_resume(scope,offer,apps,Instant::now())?;
        self.task=Some(tokio::spawn(async move {resolve(&conn,scope,1,work,tx).await;}));
        Some(StoreOsCoverage::Loading)
    }

    pub(super) fn retire_exact(&mut self,scope:StoreOsScope,apps:&HashMap<AppId,OwnedApp>)->Option<Vec<OwnedApp>>{
        let base=self.retire(apps);
        // A malformed licence read is not a new catalog turn. Prevent an
        // in-flight older PICS completion from restarting just this lane.
        self.retired_scope=Some(scope);
        base
    }

    pub(super) fn retire(&mut self, apps: &HashMap<AppId, OwnedApp>) -> Option<Vec<OwnedApp>> {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.pending = None;
        self.requested = None;
        self.offer=None;
        self.leg=0;
        self.rows.clear();
        self.admitted.clear();
        let order = std::mem::take(&mut self.order);
        std::mem::take(&mut self.projected).then(|| {
            order.iter().filter_map(|id| apps.get(id).cloned()).collect()
        })
    }
}

/// The compatible library page includes explicit catalog games and demos.
fn steamos_catalog_kind(app: &OwnedApp) -> bool {
    matches!(app.kind.as_str(), "game" | "demo")
}

// Existing, narrower request policy. An eligible demo's missing PICS verdict
// does not grant StoreBrowse lookup authority; do not expand these targets.
fn sweep_unknown_game(app: &OwnedApp) -> bool {
    app.app_id != 0 && app.kind == "game" && app.steamos_compat == 0
}

/// Complete only when every page-eligible catalog game/demo has an explicit
/// SteamOS verdict. A demo may be proven by existing PICS, never by an
/// unsolicited StoreBrowse row, and cannot disappear from the denominator.
fn coverage<'a>(apps:impl IntoIterator<Item=&'a OwnedApp>,rows:&HashMap<AppId,u8>,finished:bool)->StoreOsCoverage {
    if apps.into_iter().filter(|a|steamos_catalog_kind(a)).all(|a|
        a.app_id!=0 && (matches!(a.steamos_compat,1|2) || (sweep_unknown_game(a) &&
            rows.get(&a.app_id).is_some_and(|v|matches!(*v,1|2))))) {
        StoreOsCoverage::Complete
    }else if finished{StoreOsCoverage::Incomplete}else{StoreOsCoverage::Loading}
}

/// Reuse already licensed PICS game IDs, and only look up the unclassified
/// subset. No catalog awards, membership, Linux flag or Deck substitution.
fn candidate_ids(apps: &[OwnedApp], priority: Option<AppId>) -> Vec<AppId> {
    let mut ids: Vec<_> = apps.iter()
        .filter(|app| sweep_unknown_game(app))
        .map(|app| app.app_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    // A verified local run can affect request order, never membership or proof.
    if let Some(index) = priority.and_then(|id| ids.binary_search(&id).ok()) {
        ids[..=index].rotate_right(1);
    }
    ids.truncate(MAX_SWEEP);
    ids
}

fn request(ids: &[AppId]) -> CStoreBrowseGetItemsRequest {
    CStoreBrowseGetItemsRequest {
        ids: ids.iter().map(|&id| StoreItemId { appid: Some(id), ..Default::default() }).collect(),
        data_request: Some(StoreBrowseItemDataRequest {
            include_platforms: Some(true), include_best_purchase_option: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn parse(
    ids: &[AppId], reply: CStoreBrowseGetItemsResponse,
) -> HashMap<AppId, u8> {
    let mut rows = HashMap::new();
    if ids.len() > MAX_BATCH || reply.store_items.len() > MAX_BATCH {
        return rows;
    }
    let requested: HashSet<_> = ids.iter().copied().collect();
    let mut seen = HashSet::new();
    for item in reply.store_items {
        // EStoreItemType.App is 0, but its omitted wire default is Invalid.
        // Require both AppID fields for an exact direct app, not a package.
        let Some(id) = item.id.filter(|id| *id != 0 && Some(*id) == item.appid) else { continue };
        if item.item_type != Some(0) || !requested.contains(&id) {
            continue;
        }
        if !seen.insert(id) {
            // Do not choose a winner even when duplicate verdicts agree.
            rows.remove(&id);
            continue;
        }
        if item.success != Some(1) || item.unvailable_for_country_restriction == Some(true) {
            continue;
        }
        // StoreItem.Platforms field 12; Linux=3 and Deck=11 are distinct.
        match item.platforms.and_then(|p| p.steam_os_compat_category) {
            Some(category @ (1 | 2)) => { rows.insert(id, category as u8); }
            _ => {} // absent, explicit unknown and future enum values supply no verdict
        }
    }
    rows
}

/// Catalog projections clone the accepted library. Yield the first valid
/// category (and first compatible one) promptly, but batch later updates.
#[derive(Default)]
struct SweepUpdates {
    pending: HashMap<AppId, u8>,
    last_sent: Option<Instant>,
    compatible_sent: bool,
}

impl SweepUpdates {
    fn record(&mut self, rows: HashMap<AppId, u8>, now: Instant) -> Option<HashMap<AppId, u8>> {
        self.pending.extend(rows);
        if self.pending.is_empty() {
            return None;
        }
        let compatible = self.pending.values().any(|&category| category == 2);
        let due = self.last_sent.is_none_or(|last| now >= last + VIEW_GAP);
        if !due && (self.compatible_sent || !compatible) {
            return None;
        }
        self.last_sent = Some(now);
        self.compatible_sent |= compatible;
        Some(std::mem::take(&mut self.pending))
    }
}

fn next_batch_at(now: Instant, deadline: Instant) -> Option<Instant> {
    let next = now + MIN_GAP;
    (next < deadline).then_some(next)
}

/// The same authenticated connection, original 90-second budget and original
/// 64/16k bounds. A transient error or a successful empty reply may re-enter
/// the identical batch after a bounded backoff; never retry an auth/protocol
/// denial, and never issue a different lookup.
#[derive(Clone,Copy)]
struct RetryBudget { used: usize, attempted:usize, requests:usize, max_requests:usize }
impl Default for RetryBudget {
    fn default()->Self{
        // This is the original global maximum number of full-batch requests
        // plus its two bounded retries, not a fresh per-manual budget.
        Self{used:0,attempted:0,requests:0,max_requests:MAX_SWEEP.div_ceil(MAX_BATCH)+RETRY_DELAYS.len()}
    }
}
impl RetryBudget {
    fn remaining(&self)->usize{
        MAX_SWEEP.saturating_sub(self.attempted)
            .min(self.max_requests.saturating_sub(self.requests).saturating_mul(MAX_BATCH))
    }
    fn take_batch(&mut self,len:usize)->bool{
        if len==0 || len>MAX_BATCH || len>self.remaining(){return false;}
        self.attempted+=len;self.requests+=1;true
    }
    fn next(&mut self, now:Instant, deadline:Instant)->Option<Instant>{
        let delay=*RETRY_DELAYS.get(self.used)?;
        let next=now+delay;
        if next>=deadline{return None;}
        self.used+=1;
        Some(next)
    }
}
fn temporary(err:&net::Error)->bool{
    matches!(err.classify(),net::ErrorClass::Timeout|net::ErrorClass::ServiceTransient)
}

struct SweepWork {ids:Vec<AppId>,retry:RetryBudget,next:Instant,deadline:Instant}
impl SweepWork {
    fn initial(ids:Vec<AppId>,now:Instant)->Self{
        let retry=RetryBudget::default();
        Self{ids,retry,next:now,deadline:now+SWEEP_BUDGET}
    }
    fn trim_remaining(&mut self,now:Instant)->Option<()>{
        if now+MIN_GAP>=self.deadline{return None;}
        self.ids.truncate(self.retry.remaining());
        (!self.ids.is_empty()).then_some(())
    }
}
// A successful but omitted/duplicate/denied/mismatched item is not a new
// entitlement. The old auto sweep still parses exact valid rows; such an
// observation permanently disables a later explicit continuation. On the
// explicit leg any such worsening is terminal, retaining older proofs.
fn reply_allows_resume(ids:&[AppId],reply:&CStoreBrowseGetItemsResponse)->bool {
    if ids.len()>MAX_BATCH||reply.store_items.len()!=ids.len(){return false;}
    let expected:HashSet<_>=ids.iter().copied().collect();
    let mut seen=HashSet::new();
    reply.store_items.iter().all(|item|
        item.id.is_some_and(|id|id!=0&&item.appid==Some(id)&&expected.contains(&id)&&seen.insert(id))
        &&item.item_type==Some(0)&&item.success==Some(1)
        &&item.unvailable_for_country_restriction!=Some(true))
}

async fn resolve(
    conn: &Connection, scope: StoreOsScope, leg:u8, work:SweepWork,
    tx: mpsc::UnboundedSender<StoreOsReceipt>,
) {
    let SweepWork{ids,mut retry,mut next,deadline}=work;
    let mut updates= SweepUpdates::default();
    let mut clean=true;
    let mut transient_from=None;
    'sweep: for (index,chunk) in ids.chunks(MAX_BATCH).enumerate() {
        loop {
            if next>Instant::now(){tokio::time::sleep_until(next).await;}
            if tx.is_closed() || !scope.owns(conn) || Instant::now()>=deadline{break 'sweep;}
            if !retry.take_batch(chunk.len()){break 'sweep;}
            let ask=request(chunk);
            let header=CMsgProtoBufHeader{target_job_name:Some(METHOD.into()),..Default::default()};
            let call_deadline=(Instant::now()+CALL_TIMEOUT).min(deadline);
            let response=tokio::time::timeout_at(call_deadline,conn.request_with(
                net::emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,&ask)).await;
            let packet=match response {
                Ok(Ok(packet))=>packet,
                Err(_) => {
                    if let Some(at)=retry.next(Instant::now(),deadline){next=at;continue;}
                    transient_from=Some(index*MAX_BATCH);break 'sweep;
                }
                Ok(Err(err)) if temporary(&err) => {
                    if let Some(at)=retry.next(Instant::now(),deadline){next=at;continue;}
                    transient_from=Some(index*MAX_BATCH);break 'sweep;
                }
                Ok(Err(_))=>break 'sweep,
            };
            if !scope.owns(conn) || packet.emsg!=net::emsg::SERVICE_METHOD_RESPONSE
                || packet.body.len()>MAX_REPLY_BYTES
                || packet.header.steamid.is_some_and(|owner|owner!=0 && owner!=scope.owner){break 'sweep;}
            let reply=match packet.check().and_then(|p|p.body::<CStoreBrowseGetItemsResponse>()){
                Ok(reply)=>reply,
                Err(err) if temporary(&err)=>{
                    if let Some(at)=retry.next(Instant::now(),deadline){next=at;continue;}
                    transient_from=Some(index*MAX_BATCH);break 'sweep;
                }
                Err(_)=>break 'sweep,
            };
            // Only a structurally successful empty response can retry;
            // explicit denied/unknown/duplicate items never become verdicts.
            if reply.store_items.is_empty(){
                if let Some(at)=retry.next(Instant::now(),deadline){next=at;continue;}
            }
            if !reply_allows_resume(chunk,&reply){
                clean=false;
                if leg!=0{break 'sweep;}
            }
            let rows=parse(chunk,reply);
            if let Some(rows)=updates.record(rows,Instant::now()){
                if !scope.owns(conn) || tx.send(StoreOsReceipt{scope,leg,rows,finished:false,remainder:None}).is_err(){return;}
            }
            let Some(slot)=next_batch_at(Instant::now(),deadline)else{break 'sweep;};
            next=slot;break;
        }
    }
    if scope.owns(conn){
        let remainder=if clean&&leg==0{
            transient_from.and_then(|index|{
                let now=Instant::now();
                let mut remaining=SweepWork{ids:ids[index..].to_vec(),retry,next:now+MIN_GAP,deadline};
                remaining.trim_remaining(now)?;
                Some(remaining)
            })
        }else{None};
        let _=tx.send(StoreOsReceipt{scope,leg,rows:updates.pending,finished:true,remainder});
    }
}

fn projection(
    order: &[AppId], apps: &HashMap<AppId, OwnedApp>, admitted: &HashSet<AppId>, rows: &HashMap<AppId, u8>,
) -> Option<Vec<OwnedApp>> {
    let verdict = |id: AppId, app: &OwnedApp| {
        (app.app_id==id && sweep_unknown_game(app) && admitted.contains(&id))
            .then(|| rows.get(&id).copied()).flatten()
            .filter(|category| matches!(*category, 1 | 2))
    };
    let ordered = || order.iter().filter_map(move |id| apps.get(id).map(|app| (*id, app)));
    if !ordered().any(|(id,app)| verdict(id,app).is_some()) {
        return None;
    }
    Some(ordered().map(|(id,app)| {
        let mut projected = app.clone();
        if let Some(category) = verdict(id,app) {
            projected.steamos_compat = category;
        }
        projected
    }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::StoreItem;

    fn row(id: AppId, category: Option<i32>) -> StoreItem {
        let mut item = StoreItem { item_type: Some(0), id: Some(id), appid: Some(id), success: Some(1), ..Default::default() };
        let platform = item.platforms.get_or_insert_with(Default::default);
        platform.steamos_linux = Some(true);
        platform.steam_deck_compat_category = Some(3);
        platform.steam_os_compat_category = category;
        item
    }

    fn game(id: AppId, known: u8) -> OwnedApp {
        OwnedApp { app_id: id, kind: "game".into(), steamos_compat: known, ..Default::default() }
    }

    fn scope() -> StoreOsScope {
        StoreOsScope { owner: 7, generation: 2, epoch: 8, turn: 20 }
    }

    #[test]
    fn only_exact_platforms_and_direct_app_ids() {
        let request = request(&[9, 7]);
        assert_eq!(request.ids.iter().map(|id| id.appid).collect::<Vec<_>>(), [Some(9), Some(7)]);
        assert!(request.ids.iter().all(|id| id.packageid.is_none() && id.bundleid.is_none()));
        let asks = request.data_request.unwrap();
        assert_eq!(asks.include_platforms, Some(true));
        assert_eq!(asks.include_best_purchase_option, Some(false));
        let mut mismatched = row(5, Some(2));
        mismatched.appid = Some(2);
        let mut package = row(6, Some(2));
        package.item_type = Some(1);
        let mut failed = row(7, Some(2));
        failed.success = None;
        let mut unavailable = row(8, Some(2));
        unavailable.unvailable_for_country_restriction = Some(true);
        let mut absent_type = row(12, Some(2));
        absent_type.item_type = None;
        let reply = CStoreBrowseGetItemsResponse { store_items: vec![
            row(1, Some(1)), row(2, Some(2)), row(3, None), row(4, Some(0)),
            mismatched, package, failed, unavailable, row(9, Some(258)),
            row(10, Some(-1)), row(11, Some(2)), row(11, None), absent_type, row(90, Some(2)),
        ] };
        assert_eq!(parse(&(1..=12).collect::<Vec<_>>(), reply), HashMap::from([(1, 1), (2, 2)]));
    }

    #[test]
    fn candidate_scope_and_projection_preserve_known_pics_order_and_membership() {
        let mut tool = game(15, 0);
        tool.kind = "tool".into();
        let candidates = [game(9, 0), game(2, 1), game(4, 0), game(9, 0), game(0, 0), tool];
        assert_eq!(candidate_ids(&candidates, None), [4, 9]);
        assert_eq!(candidate_ids(&candidates, Some(9)), [9, 4]);
        for invalid in [0, 2, 15, 99] {
            assert_eq!(candidate_ids(&candidates, Some(invalid)), [4, 9]);
        }
        let apps = HashMap::from([(4, game(4, 0)), (2, game(2, 1)), (5, game(5, 2)), (6, game(6, 0))]);
        let admitted = HashSet::from([4]);
        assert!(projection(&[2, 5], &apps, &admitted, &HashMap::from([(2, 2), (5, 1)])).is_none());
        let projected = projection(&[2, 40, 4, 5, 6], &apps, &admitted,
            &HashMap::from([(2, 2), (4, 2), (5, 1), (40, 2), (6, 2)])).unwrap();
        assert_eq!(projected.iter().map(|a| (a.app_id, a.steamos_compat)).collect::<Vec<_>>(),
            [(2, 1), (4, 2), (5, 2), (6, 0)]);
        assert_eq!(apps[&4].steamos_compat, 0); // persist/authority stays PICS
    }

    #[test]
    fn generation_login_and_turn_fence_terminal_and_offline_revert() {
        let current = scope();
        let apps = HashMap::from([(9, game(9, 0))]);
        let mut lane = StoreOsLane::default();
        lane.pending = Some(current);
        lane.requested = Some(current);
        lane.order = vec![9];
        lane.admitted = HashSet::from([9]);
        assert!(lane.task.is_none() && lane.rows.is_empty() && !lane.projected);
        let receipt = |scope| StoreOsReceipt { scope, rows: HashMap::from([(9, 2)]), finished: true,leg:0,remainder:None};
        for stale in [
            StoreOsScope { owner: 1, ..current }, StoreOsScope { generation: 1, ..current },
            StoreOsScope { epoch: 9, ..current }, StoreOsScope { turn: 19, ..current },
        ] {
            assert!(lane.accept(current, receipt(stale), &apps).is_none());
            assert!(lane.accept(stale, receipt(current), &apps).is_none());
        }
        assert_eq!(lane.accept(current, receipt(current), &apps).unwrap()[0].steamos_compat, 2);
        assert!(lane.accept(current, receipt(current), &apps).is_none());
        assert_eq!(lane.retire(&apps).unwrap()[0].steamos_compat, 0);
        assert!(lane.accept(current, receipt(current), &apps).is_none());
        assert!(lane.retire(&apps).is_none());
        lane.pending=Some(current);
        lane.retire_exact(current,&apps);
        assert_eq!(lane.retired_scope,Some(current));
        assert!(lane.accept(current,receipt(current),&apps).is_none());
        assert!(lane.retire(&apps).is_none());
        assert_eq!(lane.retired_scope,Some(current)); // same turn cannot re-enter
    }

    #[test]
    fn partial_receipts_advance_only_the_live_sweep_and_never_hide_pics_proof() {
        let live = scope();
        let stale = StoreOsScope { generation: live.generation - 1, ..live };
        let order = vec![8, 2, 4, 9, 10];
        let apps = HashMap::from([
            (8, game(8, 0)), (2, game(2, 2)), (4, game(4, 0)), (9, game(9, 0)), (10, game(10, 0)),
        ]);
        let mut lane = StoreOsLane::default();
        lane.pending = Some(live);
        lane.requested = Some(live);
        lane.order = order;
        lane.admitted = HashSet::from([8, 4, 9, 10]);
        assert!(lane.task.is_none() && lane.rows.is_empty() && !lane.projected);
        let delta = |scope, rows, finished| StoreOsReceipt { scope, rows, finished,leg:0,remainder:None };
        let values = |view: Vec<OwnedApp>| view.into_iter().map(|a| a.steamos_compat).collect::<Vec<_>>();
        let first = lane.accept(live, delta(live, HashMap::from([(8, 2), (2, 1)]), false), &apps).unwrap();
        assert_eq!(values(first), [2, 2, 0, 0, 0]); // not just this batch's apps
        assert_eq!(lane.pending, Some(live));
        assert!(lane.accept(live, delta(stale, HashMap::from([(9, 2)]), true), &apps).is_none());
        assert!(lane.accept(live, delta(live, HashMap::from([(8, 1), (2, 1), (99, 2)]), false), &apps).is_none());
        let tail = lane.accept(live, delta(live, HashMap::from([(4, 1), (10, 255)]), true), &apps).unwrap();
        assert_eq!(values(tail), [2, 2, 1, 0, 0]); // no verdict for the failed or unknown rows
        assert!(lane.accept(live, delta(live, HashMap::from([(9, 2)]), false), &apps).is_none());
        assert_eq!(values(lane.retire(&apps).unwrap()), [0, 2, 0, 0, 0]);
        assert!(lane.rows.is_empty());
        assert!(lane.requested.is_none());
    }

    #[test]
    fn w52_store_os_manual_resume_preserves_deadline_budget_projection_and_one_use() {
        let live=scope();let now=Instant::now();
        let apps:HashMap<_,_>=(1..=66).map(|id|(id,game(id,0))).collect();
        let mut lane=StoreOsLane::default();
        lane.pending=Some(live);lane.requested=Some(live);lane.order=(1..=66).collect();
        lane.admitted=(1..=66).collect();
        // Exact first batch is already accepted; only the second batch fails.
        let first=lane.accept_update(live,StoreOsReceipt{scope:live,leg:0,
            rows:(1..=64).map(|id|(id,if id==1{2}else{1})).collect(),finished:false,remainder:None},&apps).unwrap();
        assert_eq!(first.coverage,StoreOsCoverage::Loading);
        let mut work=SweepWork::initial((1..=66).collect(),now);
        assert!(work.retry.take_batch(64));
        for _ in 0..3{assert!(work.retry.take_batch(2));}
        assert!(work.retry.next(now,work.deadline).is_some());
        assert!(work.retry.next(now,work.deadline).is_some());
        assert!(work.retry.next(now,work.deadline).is_none());
        work.ids=vec![65,66];
        let original_end=work.deadline;
        let terminal=lane.accept_update(live,StoreOsReceipt{scope:live,leg:0,rows:HashMap::new(),finished:true,remainder:Some(work)},&apps).unwrap();
        assert_eq!(terminal.coverage,StoreOsCoverage::Incomplete);
        let offer=terminal.resume.expect("legal remaining work");
        assert!(lane.pending.is_none());
        for stale in [StoreOsScope{owner:8,..live},StoreOsScope{generation:3,..live},StoreOsScope{epoch:9,..live},StoreOsScope{turn:21,..live}]{
            assert!(lane.take_resume(stale,offer,&apps,now).is_none());
        }
        let mut forged=offer;forged.serial+=1;
        assert!(lane.take_resume(live,forged,&apps,now).is_none());
        let resume=lane.take_resume(live,offer,&apps,now).unwrap();
        assert_eq!(resume.ids,[65,66]);
        assert_eq!(resume.deadline,original_end);
        assert_eq!((resume.retry.attempted,resume.retry.used,resume.retry.requests),(70,2,4));
        assert!(resume.next>=now+MIN_GAP);
        assert!(lane.take_resume(live,offer,&apps,now).is_none());
        assert!(lane.accept_update(live,StoreOsReceipt{scope:live,leg:0,rows:HashMap::new(),finished:true,remainder:None},&apps).is_none());
        // Manual terminal completes only its verified remaining verdicts.
        let result=lane.accept_update(live,StoreOsReceipt{scope:live,leg:1,rows:HashMap::from([(65,1),(66,2)]),finished:true,remainder:None},&apps).unwrap();
        assert_eq!(result.coverage,StoreOsCoverage::Complete);
        assert_eq!(result.resume,None);
        let view=result.view.unwrap();
        assert_eq!(view.len(),66);
        assert_eq!((view[0].steamos_compat,view[64].steamos_compat,view[65].steamos_compat),(2,1,2));
        assert!(lane.take_resume(live,offer,&apps,now).is_none());
    }

    #[test]
    fn w52_store_os_manual_resume_denials_expiry_and_exhausted_budget_are_terminal() {
        let live=scope();let now=Instant::now();
        let apps=HashMap::from([(1,game(1,0)),(2,game(2,0))]);
        let setup=||{
            let mut lane=StoreOsLane::default();lane.requested=Some(live);lane.order=vec![1,2];
            lane.admitted=HashSet::from([1,2]);lane
        };
        let mut lane=setup();
        let mut exhausted=SweepWork::initial(vec![1,2],now);
        exhausted.retry.attempted=MAX_SWEEP;
        assert!(lane.offer_remainder(live,&apps,exhausted,now).is_none());
        assert!(lane.offer_remainder(live,&apps,SweepWork::initial(vec![999],now),now).is_none());
        let mut lane=setup();
        let offer=lane.offer_remainder(live,&apps,SweepWork::initial(vec![1,2],now),now).unwrap();
        assert!(lane.take_resume(live,offer,&apps,now+SWEEP_BUDGET).is_none());
        assert!(lane.take_resume(live,offer,&apps,now).is_none()); // expired offer consumed
        let mut lane=setup();
        let offer=lane.offer_remainder(live,&apps,SweepWork::initial(vec![1,2],now),now).unwrap();
        lane.retire_exact(live,&apps);
        assert!(lane.take_resume(live,offer,&apps,now).is_none());
        let ids=[1,2];
        let mut refused=row(2,Some(2));refused.success=Some(15);
        assert!(!reply_allows_resume(&ids,&CStoreBrowseGetItemsResponse{store_items:vec![row(1,Some(1)),refused]}));
        assert!(!reply_allows_resume(&ids,&CStoreBrowseGetItemsResponse{store_items:vec![row(1,Some(1)),row(1,Some(2))]}));
        assert!(!reply_allows_resume(&ids,&CStoreBrowseGetItemsResponse{store_items:vec![row(1,Some(1))]}));
        assert!(reply_allows_resume(&ids,&CStoreBrowseGetItemsResponse{store_items:vec![row(1,Some(1)),row(2,None)]}));
    }

    #[test]
    fn w52_steamos_coverage_no_rows_bounded_retry_and_real_empty() {
        let now=Instant::now();let end=now+SWEEP_BUDGET;
        let mut retry=RetryBudget::default();
        assert_eq!(retry.next(now,end),Some(now+Duration::from_secs(2)));
        assert_eq!(retry.next(now,end),Some(now+Duration::from_secs(5)));
        assert!(retry.next(now,end).is_none());
        assert!(RetryBudget::default().next(end,end).is_none());
        let mut limit=RetryBudget::default();
        assert!(!limit.take_batch(0) && !limit.take_batch(MAX_BATCH+1));
        for _ in 0..MAX_SWEEP/MAX_BATCH{assert!(limit.take_batch(MAX_BATCH));}
        assert!(!limit.take_batch(1)); // retries count toward the same total wire budget
        assert!(temporary(&net::Error::Timeout));
        assert!(!temporary(&net::Error::Disconnected));
        let live=scope();let mut lane=StoreOsLane::default();
        let apps=HashMap::from([(1,game(1,0)),(2,game(2,0))]);
        lane.order=vec![1,2];lane.pending=Some(live);lane.requested=Some(live);
        lane.admitted=HashSet::from([1,2]);
        let pending=StoreOsReceipt {scope:live,rows:HashMap::new(),finished:false,leg:0,remainder:None};
        assert!(lane.accept_update(live,pending,&apps).is_none());
        let first=lane.accept_update(live,StoreOsReceipt {scope:live,rows:HashMap::from([(1,2)]),finished:false,leg:0,remainder:None},&apps).unwrap();
        assert_eq!(first.coverage,StoreOsCoverage::Loading);
        assert_eq!(first.view.unwrap().len(),2);
        let tail=lane.accept_update(live,StoreOsReceipt {scope:live,rows:HashMap::from([(2,2)]),finished:true,leg:0,remainder:None},&apps).unwrap();
        assert_eq!(tail.coverage,StoreOsCoverage::Complete);
        assert_eq!(tail.view.unwrap().iter().filter(|a|a.steamos_compat==2).count(),2);
        let mut lane=StoreOsLane::default();lane.pending=Some(live);lane.order=vec![1,2];
        lane.admitted=HashSet::from([1,2]);
        let terminal=lane.accept_update(live,StoreOsReceipt {scope:live,rows:HashMap::new(),finished:true,leg:0,remainder:None},&apps).unwrap();
        assert!(terminal.view.is_none());assert_eq!(terminal.coverage,StoreOsCoverage::Incomplete);
        assert_eq!(coverage([&game(1,1),&game(2,1)],&HashMap::new(),true),StoreOsCoverage::Complete);
        assert_eq!(coverage(std::iter::empty(),&HashMap::new(),true),StoreOsCoverage::Complete);
    }

    #[test]
    fn w53_demo_coverage_requires_proof_without_widening_store_os_sweep() {
        let demo=|id,known|OwnedApp{kind:"demo".into(),..game(id,known)};
        let mut tool=game(5,0);tool.kind="tool".into();
        let mut dlc=game(6,0);dlc.kind="dlc".into();
        let mut music=game(7,0);music.kind="music".into();
        let mut untyped=game(8,0);untyped.kind.clear();
        let mut unknown_demo=demo(3,0);unknown_demo.deck=3;
        let rows=vec![game(1,0),game(2,1),unknown_demo.clone(),demo(4,2),
            tool,dlc,music,untyped];
        let ids=candidate_ids(&rows,Some(3));
        assert_eq!(ids,[1]); // no extra demo or non-game lookup, even with priority
        assert_eq!(coverage([&unknown_demo],&HashMap::from([(3,2)]),true),
            StoreOsCoverage::Incomplete); // unsolicited row cannot prove demo
        assert_eq!(coverage([&game(2,1),&demo(3,1)],&HashMap::new(),true),StoreOsCoverage::Complete);
        assert_eq!(coverage([&demo(4,2)],&HashMap::new(),true),StoreOsCoverage::Complete);
        assert_eq!(coverage(rows.iter().skip(4),&HashMap::new(),true),StoreOsCoverage::Complete);
        let live=scope();
        let mut lane=StoreOsLane::default();
        lane.pending=Some(live);lane.requested=Some(live);
        lane.order=rows.iter().map(|a|a.app_id).collect();
        lane.admitted=ids.into_iter().collect();
        // A current but non-admitted game simulates a same-turn changed
        // or budget-truncated catalog. Neither it nor a demo can be added.
        let mut apps:HashMap<_,_>=rows.into_iter().map(|a|(a.app_id,a)).collect();
        apps.insert(9,game(9,0));lane.order.push(9);
        let late=StoreOsReceipt{scope:StoreOsScope{turn:live.turn-1,..live},leg:0,
            rows:HashMap::from([(1,2)]),finished:false,remainder:None};
        assert!(lane.accept_update(live,late,&apps).is_none());
        let terminal=lane.accept_update(live,StoreOsReceipt{scope:live,leg:0,
            rows:HashMap::from([(1,2),(2,2),(3,2),(4,1),(5,2),(6,2),(7,2),(8,2),(9,2)]),
            finished:true,remainder:Some(SweepWork::initial(vec![3,9],Instant::now()))},&apps).unwrap();
        assert_eq!(lane.rows,HashMap::from([(1,2)]));
        assert_eq!(terminal.coverage,StoreOsCoverage::Incomplete);
        assert!(terminal.resume.is_none());
        let view:HashMap<_,_>=terminal.view.unwrap().into_iter().map(|a|(a.app_id,a.steamos_compat)).collect();
        assert_eq!(view[&1],2);
        assert_eq!(view[&2],1);
        assert_eq!(view[&3],0);
        assert_eq!(view[&4],2);
        assert_eq!(view[&9],0);
        let base=lane.retire_exact(live,&apps).unwrap();
        assert_eq!(base.iter().find(|a|a.app_id==1).unwrap().steamos_compat,0);
        assert!(lane.admitted.is_empty());
        assert_eq!(lane.retired_scope,Some(live));
        assert!(lane.accept_update(live,StoreOsReceipt{scope:live,leg:0,rows:HashMap::from([(1,2)]),
            finished:true,remainder:None},&apps).is_none());
    }

    #[test]
    fn prompt_first_category_and_first_compatible_then_coalesced_deltas() {
        let mut updates = SweepUpdates::default();
        let now = Instant::now();
        assert!(updates.record(HashMap::new(), now).is_none());
        assert_eq!(updates.record(HashMap::from([(1, 1)]), now).unwrap(), HashMap::from([(1, 1)]));
        let soon = now + MIN_GAP;
        assert!(updates.record(HashMap::from([(2, 1)]), soon).is_none());
        let compatible_at = soon + MIN_GAP;
        assert_eq!(updates.record(HashMap::from([(4, 2)]), compatible_at).unwrap(),
            HashMap::from([(2, 1), (4, 2)]));
        assert!(updates.record(HashMap::from([(7, 2)]), compatible_at + MIN_GAP).is_none());
        assert_eq!(updates.record(HashMap::new(), compatible_at + VIEW_GAP).unwrap(),
            HashMap::from([(7, 2)]));
        assert!(updates.pending.is_empty());
    }

    #[test]
    fn large_sweep_keeps_all_bounded_tail_batches_and_rate_budget() {
        let apps = (1..=MAX_SWEEP as AppId + 2).map(|id| game(id, 0)).collect::<Vec<_>>();
        let ids = candidate_ids(&apps, None);
        assert_eq!(ids.len(), MAX_SWEEP);
        assert_eq!(ids.last(), Some(&(MAX_SWEEP as AppId)));
        let priority = MAX_SWEEP as AppId + 2;
        let prioritized = candidate_ids(&apps, Some(priority));
        assert_eq!(prioritized[0], priority);
        assert_eq!(&prioritized[1..], &ids[..MAX_SWEEP - 1]);
        assert_eq!(prioritized.iter().copied().collect::<HashSet<_>>().len(), MAX_SWEEP);
        let chunks = ids.chunks(MAX_BATCH);
        assert_eq!(chunks.len(), 256);
        let start = Instant::now();
        let deadline = start + SWEEP_BUDGET;
        let mut slot = start;
        for chunk in chunks.skip(1) {
            assert_eq!(chunk.len(), MAX_BATCH);
            let next = next_batch_at(slot, deadline).unwrap();
            assert_eq!(next.duration_since(slot), MIN_GAP);
            slot = next;
        }
        assert_eq!(slot.duration_since(start), Duration::from_millis(63_750));
        assert!(next_batch_at(deadline - MIN_GAP, deadline).is_none());
        assert!(next_batch_at(deadline, deadline).is_none());
    }
}
