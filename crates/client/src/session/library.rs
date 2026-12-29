//! SteamOS compatibility enrichment of a proven PICS library. The public
//! StoreBrowse HTTPS path is not a route for private owned-library AppIDs.
use model::{AppId, OwnedApp, SteamId};
use net::Connection;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StoreOsScope {
    pub owner: SteamId,
    pub generation: u64,
    pub epoch: u64,
    pub turn: u64,
}

impl StoreOsScope {
    fn owns(self, conn: &Connection) -> bool {
        self.owner != 0 && self.turn != 0 && conn.is_logged_on()
            && !conn.is_closed() && conn.steam_id() == self.owner
    }
}

pub(super) struct StoreOsReceipt {
    scope: StoreOsScope,
    rows: HashMap<AppId, u8>,
    finished: bool,
}

/// The separate, ephemeral view cannot become a PICS checkpoint or offline
/// account cache. A new catalog turn, reconnect, or logout retires the worker.
#[derive(Default)]
pub(super) struct StoreOsLane {
    pending: Option<StoreOsScope>,
    requested: Option<StoreOsScope>,
    task: Option<JoinHandle<()>>,
    order: Vec<AppId>,
    rows: HashMap<AppId, u8>,
    projected: bool,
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
    ) {
        if !scope.owns(&conn) || self.requested.is_some() {
            return;
        }
        let ids = candidate_ids(apps, priority);
        if ids.is_empty() {
            return;
        }
        self.order = apps.iter().map(|a| a.app_id).collect();
        self.pending = Some(scope);
        self.requested = Some(scope);
        self.task = Some(tokio::spawn(async move {
            resolve(&conn, scope, &ids, tx).await;
        }));
    }

    pub(super) fn accept(
        &mut self, live: StoreOsScope, receipt: StoreOsReceipt,
        apps: &HashMap<AppId, OwnedApp>,
    ) -> Option<Vec<OwnedApp>> {
        if self.pending != Some(live) || receipt.scope != live {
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
            if !matches!(category, 1 | 2)
                || !apps.get(&id).is_some_and(|app| app.kind == "game" && app.steamos_compat == 0)
            {
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = self.rows.entry(id) {
                entry.insert(category);
                changed = true;
            }
        }
        if !changed {
            return None;
        }
        let result = projection(&self.order, apps, &self.rows)?;
        self.projected = true;
        Some(result)
    }

    pub(super) fn retire(&mut self, apps: &HashMap<AppId, OwnedApp>) -> Option<Vec<OwnedApp>> {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.pending = None;
        self.requested = None;
        self.rows.clear();
        let order = std::mem::take(&mut self.order);
        std::mem::take(&mut self.projected).then(|| {
            order.iter().filter_map(|id| apps.get(id).cloned()).collect()
        })
    }
}

/// Reuse already licensed PICS game IDs, and only look up the unclassified
/// subset. No catalog awards, membership, Linux flag or Deck substitution.
fn candidate_ids(apps: &[OwnedApp], priority: Option<AppId>) -> Vec<AppId> {
    let mut ids: Vec<_> = apps.iter()
        .filter(|app| app.app_id != 0 && app.kind == "game" && app.steamos_compat == 0)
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

async fn resolve(
    conn: &Connection, scope: StoreOsScope, ids: &[AppId],
    tx: mpsc::UnboundedSender<StoreOsReceipt>,
) {
    let mut updates = SweepUpdates::default();
    let mut next = Instant::now();
    let deadline = next + SWEEP_BUDGET;
    for chunk in ids.chunks(MAX_BATCH) {
        if next > Instant::now() {
            tokio::time::sleep_until(next).await;
        }
        if tx.is_closed() || !scope.owns(conn) || Instant::now() >= deadline {
            break;
        }
        let request = request(chunk);
        let header = CMsgProtoBufHeader { target_job_name: Some(METHOD.into()), ..Default::default() };
        let call_deadline = (Instant::now() + CALL_TIMEOUT).min(deadline);
        // Existing CM job correlation, explicitly authenticated even if the
        // connection retires between the owner check and sending the job.
        let Ok(Ok(packet)) = tokio::time::timeout_at(
            call_deadline, conn.request_with(net::emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, &request),
        ).await else {
            // Respect errors/throttle/dead transport. Don't start a second path,
            // loop on denied requests or convert absent values into verdicts.
            break;
        };
        if !scope.owns(conn) || packet.emsg != net::emsg::SERVICE_METHOD_RESPONSE
            || packet.body.len() > MAX_REPLY_BYTES
            || packet.header.steamid.is_some_and(|owner| owner != 0 && owner != scope.owner)
        {
            break;
        }
        let Ok(reply) = packet.check().and_then(|p| p.body::<CStoreBrowseGetItemsResponse>()) else {
            break;
        };
        let rows = parse(chunk, reply);
        if let Some(rows) = updates.record(rows, Instant::now()) {
            if !scope.owns(conn) || tx.send(StoreOsReceipt { scope, rows, finished: false }).is_err() {
                return;
            }
        }
        let Some(slot) = next_batch_at(Instant::now(), deadline) else { break };
        next = slot;
    }
    // Even when the transport or budget ends a sweep, retain only prior
    // verified batch results. Never turn unreturned rows into verdicts.
    if scope.owns(conn) {
        let _ = tx.send(StoreOsReceipt { scope, rows: updates.pending, finished: true });
    }
}

fn projection(
    order: &[AppId], apps: &HashMap<AppId, OwnedApp>, rows: &HashMap<AppId, u8>,
) -> Option<Vec<OwnedApp>> {
    let verdict = |app: &OwnedApp| {
        (app.steamos_compat == 0 && app.kind == "game").then(|| rows.get(&app.app_id).copied()).flatten()
            .filter(|category| matches!(*category, 1 | 2))
    };
    if !order.iter().filter_map(|id| apps.get(id)).any(|app| verdict(app).is_some()) {
        return None;
    }
    Some(order.iter().filter_map(|id| apps.get(id)).map(|app| {
        let mut projected = app.clone();
        if let Some(category) = verdict(app) {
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
        assert!(projection(&[2, 5], &apps, &HashMap::from([(2, 2), (5, 1)])).is_none());
        let projected = projection(&[2, 40, 4, 5, 6], &apps,
            &HashMap::from([(2, 2), (4, 2), (5, 1), (40, 2)])).unwrap();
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
        assert!(lane.task.is_none() && lane.rows.is_empty() && !lane.projected);
        let receipt = |scope| StoreOsReceipt { scope, rows: HashMap::from([(9, 2)]), finished: true };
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
        assert!(lane.task.is_none() && lane.rows.is_empty() && !lane.projected);
        let delta = |scope, rows, finished| StoreOsReceipt { scope, rows, finished };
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
