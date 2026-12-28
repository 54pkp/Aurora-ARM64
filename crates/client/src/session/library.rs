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
}

/// The separate, ephemeral view cannot become a PICS checkpoint or offline
/// account cache. A new catalog turn, reconnect, or logout retires the worker.
#[derive(Default)]
pub(super) struct StoreOsLane {
    pending: Option<StoreOsScope>,
    requested: Option<StoreOsScope>,
    task: Option<JoinHandle<()>>,
    order: Vec<AppId>,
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
        tx: mpsc::UnboundedSender<StoreOsReceipt>,
    ) {
        if !scope.owns(&conn) || self.requested.is_some() {
            return;
        }
        let ids = candidate_ids(apps);
        if ids.is_empty() {
            return;
        }
        self.order = apps.iter().map(|a| a.app_id).collect();
        self.pending = Some(scope);
        self.requested = Some(scope);
        self.task = Some(tokio::spawn(async move {
            let rows = resolve(&conn, scope, &ids).await;
            if scope.owns(&conn) {
                let _ = tx.send(StoreOsReceipt { scope, rows });
            }
        }));
    }

    pub(super) fn accept(
        &mut self, live: StoreOsScope, receipt: StoreOsReceipt,
        apps: &HashMap<AppId, OwnedApp>,
    ) -> Option<Vec<OwnedApp>> {
        if self.pending != Some(live) || receipt.scope != live {
            return None;
        }
        self.pending = None;
        drop(self.task.take());
        let result = projection(&self.order, apps, &receipt.rows)?;
        self.projected = true;
        Some(result)
    }

    pub(super) fn retire(&mut self, apps: &HashMap<AppId, OwnedApp>) -> Option<Vec<OwnedApp>> {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.pending = None;
        self.requested = None;
        let order = std::mem::take(&mut self.order);
        std::mem::take(&mut self.projected).then(|| {
            order.iter().filter_map(|id| apps.get(id).cloned()).collect()
        })
    }
}

/// Reuse already licensed PICS game IDs, and only look up the unclassified
/// subset. No catalog awards, membership, Linux flag or Deck substitution.
fn candidate_ids(apps: &[OwnedApp]) -> Vec<AppId> {
    let mut ids: Vec<_> = apps.iter()
        .filter(|app| app.app_id != 0 && app.kind == "game" && app.steamos_compat == 0)
        .map(|app| app.app_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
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

async fn resolve(conn: &Connection, scope: StoreOsScope, ids: &[AppId]) -> HashMap<AppId, u8> {
    let mut out = HashMap::new();
    let deadline = Instant::now() + SWEEP_BUDGET;
    for (index, chunk) in ids.chunks(MAX_BATCH).enumerate() {
        if index != 0 {
            tokio::time::sleep_until((Instant::now() + MIN_GAP).min(deadline)).await;
        }
        if !scope.owns(conn) || Instant::now() >= deadline {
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
        out.extend(parse(chunk, reply));
    }
    out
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
        assert_eq!(candidate_ids(&[game(9, 0), game(2, 1), game(4, 0), game(9, 0), game(0, 0), tool]), [4, 9]);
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
        let mut lane = StoreOsLane {
            pending: Some(current), requested: Some(current), order: vec![9], task: None, projected: false
        };
        let receipt = |scope| StoreOsReceipt { scope, rows: HashMap::from([(9, 2)]) };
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
}
