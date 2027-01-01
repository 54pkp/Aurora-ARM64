//! ISteamInventory: the player's items for this game and its item
//! definitions, from Steam's Inventory service through Aurora. Drops,
//! promo items, consuming, crafting (ExchangeItems), stack moves and
//! property updates go to Steam when the game asks for them.
//!
//! Not supported: buying items (StartPurchase, prices) needs Steam's
//! overlay checkout, and DeserializeResult can't check Valve's signature on
//! another player's result, so it reports k_EResultFail.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, put, text};
use crate::protocol::{InvItem, InventoryOp, PropValue, Reply, Request};
use crate::state::{Bytes, Global, lock, now};
use crate::vt::Fp;
use std::collections::HashMap;
use std::ffi::c_char;
use std::sync::{LazyLock, Mutex, MutexGuard};

const RESULT_READY: i32 = 4700;
const FULL_UPDATE: i32 = 4701;
const DEFINITION_UPDATE: i32 = 4702;
const ELIGIBLE_PROMO: i32 = 4703;
const START_PURCHASE: i32 = 4704;
const REQUEST_PRICES: i32 = 4705;

const OK: i32 = 1;
const FAIL: i32 = 2;
const PENDING: i32 = 22;

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "GetResultStatus" => f!(status),
        "GetResultItems" => f!(result_items),
        "GetResultItemProperty" => f!(result_property),
        "GetResultTimestamp" => f!(timestamp),
        "CheckResultSteamID" => f!(check_owner),
        "DestroyResult" => f!(destroy),
        "GetAllItems" => f!(all_items),
        "GetItemsByID" => f!(items_by_id),
        "SerializeResult" => f!(serialize),
        "DeserializeResult" => f!(deserialize),
        "GenerateItems" => f!(generate),
        "GrantPromoItems" => f!(grant_promo),
        "AddPromoItem" => f!(add_promo),
        "AddPromoItems" => f!(add_promos),
        "ConsumeItem" => f!(consume),
        "ExchangeItems" => f!(exchange),
        "TransferItemQuantity" => f!(transfer),
        "TriggerItemDrop" => f!(drop),
        "LoadItemDefinitions" => f!(load_defs),
        "GetItemDefinitionIDs" => f!(def_ids),
        "GetItemDefinitionProperty" => f!(def_property),
        "RequestEligiblePromoItemDefinitionsIDs" => f!(request_promo),
        "GetEligiblePromoItemDefinitionIDs" => f!(promo_ids),
        "StartPurchase" => f!(start_purchase),
        "RequestPrices" => f!(request_prices),
        "StartUpdateProperties" => f!(start_update),
        "RemoveProperty" => f!(remove_property),
        "SetPropertyString" => f!(set_string),
        "SetPropertyBool" => f!(set_bool),
        "SetPropertyInt64" => f!(set_int),
        "SetPropertyFloat" => f!(set_float),
        "SubmitUpdateProperties" => f!(submit_update),
        _ => None,
    }
}

type Scope = (u32, u64, u64); // app, owner, launch/session epoch

struct Res {
    status: i32,
    items: Vec<InvItem>,
    ticket: Vec<u8>,
    key: Scope,
    time: u32,
}

#[derive(Default)]
struct Inv {
    next: i32,
    results: HashMap<i32, Res>,
    definitions: HashMap<u32, DefinitionPreview>,
    promo: Vec<i32>,
    updates: HashMap<u64, (Scope, Vec<(u64, String, Option<PropValue>)>)>,
}

static I: LazyLock<Mutex<Inv>> = LazyLock::new(|| Mutex::new(Inv { next: 1, ..Default::default() }));

/// Lock order: this first, then the global state.
fn inv() -> MutexGuard<'static, Inv> {
    I.lock().unwrap_or_else(|e| e.into_inner())
}

fn scope_in(g: &Global) -> Option<Scope> {
    g.stats_scope().filter(|(app, owner, _)| *app != 0 && *owner != 0)
}

fn scope() -> Option<Scope> {
    scope_in(&lock())
}

impl Inv {
    fn scoped(&self, h: i32) -> Option<&Res> {
        let key = scope()?;
        self.results.get(&h).filter(|r| r.key == key)
    }

    fn reserve(&mut self, key: Scope, status: i32, time: u32) -> Option<i32> {
        let h = self.next;
        self.next = h.checked_add(1)?;
        self.results.insert(h, Res { status, items: Vec::new(), ticket: Vec::new(), key, time });
        Some(h)
    }

    fn finish(&mut self, h: i32, expected: Scope, reply: Option<Reply>) -> Option<i32> {
        let r = self.results.get_mut(&h)?;
        if r.status != PENDING || r.key != expected { return None; }
        match reply {
            Some(Reply::Inventory { eresult: OK, items, ticket }) => {
                r.status = OK;
                r.items = items;
                r.ticket = ticket;
            }
            Some(Reply::Inventory { eresult, .. }) if eresult != PENDING => r.status = eresult,
            _ => r.status = FAIL,
        }
        r.time = now();
        Some(r.status)
    }
}

fn start(out: *mut i32, op: InventoryOp) -> bool {
    if out.is_null() { return false; }
    let (h, key) = {
        let mut i = inv();
        let g = lock();
        let Some(key) = scope_in(&g) else { return false };
        let Some(h) = i.reserve(key, PENDING, 0) else { return false };
        (h, key)
    };
    dispatch(out, h, op, key);
    true
}

fn dispatch(out: *mut i32, h: i32, op: InventoryOp, key: Scope) {
    let full = matches!(op, InventoryOp::All);
    put(out, h);
    std::thread::spawn(move || {
        if scope() != Some(key) { inv().results.remove(&h); return; }
        let reply = crate::ipc::request(Request::Inventory(op));
        // Hold locks in the documented order. A destroyed result never posts a late
        // callback, and a retired account/game cannot deliver into its replacement.
        let mut i = inv();
        let mut g = lock();
        if scope_in(&g) != Some(key) {
            i.results.remove(&h);
            return;
        }
        let Some(status) = i.finish(h, key, reply) else { return };
        let mut b = Bytes::new(8);
        b.i32(0, h).i32(4, status);
        g.post(RESULT_READY, b.0);
        if full && status == OK {
            let mut b = Bytes::new(4);
            b.i32(0, h);
            g.post(FULL_UPDATE, b.0);
        }
    });
}

/// A result made right away (nothing to ask Steam).
fn ready(out: *mut i32, status: i32) -> bool {
    if out.is_null() { return false; }
    let mut i = inv();
    let mut g = lock();
    let Some(key) = scope_in(&g) else { return false };
    let Some(h) = i.reserve(key, status, now()) else { return false };
    put(out, h);
    let mut b = Bytes::new(8);
    b.i32(0, h).i32(4, status);
    g.post(RESULT_READY, b.0);
    true
}

extern "C" fn status(_t: This, h: i32) -> i32 {
    inv().scoped(h).map(|r| r.status).unwrap_or(FAIL)
}

/// SteamItemDetails_t: id, definition, quantity, flags (16 bytes).
extern "C" fn result_items(_t: This, h: i32, out: *mut u8, size: *mut u32) -> bool {
    let i = inv();
    let Some(r) = i.scoped(h).filter(|r| r.status == OK) else { return false };
    if size.is_null() {
        return false;
    }
    let cap = unsafe { size.read_unaligned() } as usize;
    if out.is_null() {
        put(size, r.items.len() as u32);
        return true;
    }
    if cap < r.items.len() {
        put(size, r.items.len() as u32);
        return false;
    }
    for (k, it) in r.items.iter().enumerate() {
        let mut b = Bytes::new(16);
        b.u64(0, it.id).i32(8, it.def).u32(12, it.quantity as u32 | (it.flags as u32) << 16);
        unsafe { std::ptr::copy_nonoverlapping(b.0.as_ptr(), out.add(k * 16), 16) };
    }
    put(size, r.items.len() as u32);
    true
}

/// Steam's string-out convention: null buffer asks for the size (with the
/// NUL); otherwise copy what fits and report the bytes used.
fn string_out(s: &str, buf: *mut c_char, size: *mut u32) -> bool {
    if size.is_null() {
        return false;
    }
    let need = s.len() as u32 + 1;
    if buf.is_null() {
        put(size, need);
        return true;
    }
    let cap = unsafe { size.read_unaligned() };
    let n = crate::ifaces::copy_out(s, buf, cap as usize) as u32;
    put(size, n.max(1));
    cap >= need
}

fn property(props: &[(String, String)], name: *const c_char) -> Option<String> {
    if name.is_null() {
        return Some(props.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(","));
    }
    let name = unsafe { text(name) };
    props.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
}

extern "C" fn result_property(_t: This, h: i32, index: u32, name: *const c_char, buf: *mut c_char, size: *mut u32) -> bool {
    let Some(value) = ({
        let i = inv();
        let Some(it) = i.scoped(h).filter(|r| r.status == OK).and_then(|r| r.items.get(index as usize)) else { return false };
        property(&it.props, name)
    }) else {
        return false;
    };
    string_out(&value, buf, size)
}

extern "C" fn timestamp(_t: This, h: i32) -> u32 {
    inv().scoped(h).map(|r| r.time).unwrap_or(0)
}

extern "C" fn check_owner(_t: This, h: i32, steam_id: u64) -> bool {
    inv().scoped(h).is_some_and(|r| r.status == OK && r.key.1 == steam_id)
}

extern "C" fn destroy(_t: This, h: i32) {
    inv().results.remove(&h);
}

extern "C" fn all_items(_t: This, out: *mut i32) -> bool {
    load_defs_once(false);
    start(out, InventoryOp::All)
}

extern "C" fn items_by_id(_t: This, out: *mut i32, ids: *const u64, n: u32) -> bool {
    let ids = (0..n as usize).filter(|_| !ids.is_null()).map(|k| unsafe { ids.add(k).read_unaligned() }).collect();
    start(out, InventoryOp::ByIds(ids))
}

/// Steam's signed blob for this result (what the service returned).
extern "C" fn serialize(_t: This, h: i32, buf: *mut u8, size: *mut u32) -> bool {
    let i = inv();
    let Some(r) = i.scoped(h).filter(|r| r.status == OK) else { return false };
    if size.is_null() {
        return false;
    }
    if buf.is_null() {
        put(size, r.ticket.len() as u32);
        return true;
    }
    let cap = unsafe { size.read_unaligned() } as usize;
    if cap < r.ticket.len() {
        put(size, r.ticket.len() as u32);
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(r.ticket.as_ptr(), buf, r.ticket.len()) };
    put(size, r.ticket.len() as u32);
    true
}

extern "C" fn deserialize(_t: This, out: *mut i32, _buf: *const u8, _size: u32, _reserved: bool) -> bool {
    crate::log!("inventory: can't verify another player's items");
    ready(out, FAIL)
}

fn pairs<A: Copy, B: Copy>(a: *const A, b: *const B, n: u32, default: B) -> Vec<(A, B)> {
    if a.is_null() {
        return Vec::new();
    }
    (0..n as usize).map(|k| unsafe { (a.add(k).read_unaligned(), if b.is_null() { default } else { b.add(k).read_unaligned() }) }).collect()
}

extern "C" fn generate(_t: This, out: *mut i32, defs: *const i32, qty: *const u32, n: u32) -> bool {
    start(out, InventoryOp::Generate(pairs(defs, qty, n, 1)))
}

extern "C" fn grant_promo(_t: This, out: *mut i32) -> bool {
    start(out, InventoryOp::Promo(Vec::new()))
}

extern "C" fn add_promo(_t: This, out: *mut i32, def: i32) -> bool {
    start(out, InventoryOp::Promo(vec![def]))
}

extern "C" fn add_promos(_t: This, out: *mut i32, defs: *const i32, n: u32) -> bool {
    let defs = pairs(defs, std::ptr::null::<u8>(), n, 0).into_iter().map(|(d, _)| d).collect();
    start(out, InventoryOp::Promo(defs))
}

extern "C" fn consume(_t: This, out: *mut i32, item: u64, quantity: u32) -> bool {
    start(out, InventoryOp::Consume { item, quantity })
}

#[allow(clippy::too_many_arguments)]
extern "C" fn exchange(_t: This, out: *mut i32, gen_defs: *const i32, _gen_qty: *const u32, gen_n: u32, destroy: *const u64, destroy_qty: *const u32, destroy_n: u32) -> bool {
    // Steam makes exactly one item per exchange.
    if gen_defs.is_null() || gen_n != 1 || _gen_qty.is_null() || unsafe { _gen_qty.read_unaligned() } != 1
        || destroy.is_null() || destroy_qty.is_null() || destroy_n == 0 {
        return false;
    }
    let generate = unsafe { gen_defs.read_unaligned() };
    start(out, InventoryOp::Exchange { generate, destroy: pairs(destroy, destroy_qty, destroy_n, 1) })
}

extern "C" fn transfer(_t: This, out: *mut i32, source: u64, quantity: u32, dest: u64) -> bool {
    start(out, InventoryOp::Transfer { source, quantity, dest })
}

extern "C" fn drop(_t: This, out: *mut i32, def: i32) -> bool {
    start(out, InventoryOp::Drop { def })
}

// ------------------------------------------------------------ definitions

type DefinitionRows = Vec<(i32, Vec<(String, String)>)>;

#[derive(Default)]
struct DefinitionPreview {
    rows: Option<DefinitionRows>,
    attempted: bool,
    loading: bool,
    retry: bool,
}

impl DefinitionPreview {
    fn begin(&mut self, explicit: bool) -> bool {
        if self.loading || (self.attempted && !(explicit && self.retry)) { return false; }
        self.attempted = true;
        self.loading = true;
        true
    }
}

impl Inv {
    fn finish_definitions(&mut self, g: &mut Global, app: u32, reply: Option<Reply>) {
        let Some(preview) = self.definitions.get_mut(&app) else { return };
        if !preview.loading { return; }
        preview.loading = false;
        if g.app_id() != app {
            // Do not announce a retired request in another game. A passive read
            // when this app returns may load again, with the old rows still visible.
            preview.attempted = false;
            return;
        }
        match reply {
            Some(Reply::ItemDefs { defs, app_id, stale }) if app_id.is_none_or(|id| id == app) => {
                preview.retry = stale || defs.is_empty();
                if !stale || preview.rows.is_none() {
                    preview.rows = Some(defs);
                }
            }
            _ => preview.retry = true,
        }
        // Exactly one completion notification for the active attempt, after
        // publication. A transport failure is not a successful empty snapshot.
        g.post(DEFINITION_UPDATE, vec![0]);
    }

    fn active_definitions(&self) -> Option<&DefinitionRows> {
        self.definitions.get(&lock().app_id())?.rows.as_ref()
    }
}

fn load_defs_once(explicit: bool) {
    let app = {
        let mut i = inv();
        let app = lock().app_id();
        if app == 0 || !i.definitions.entry(app).or_default().begin(explicit) { return; }
        app
    };
    std::thread::spawn(move || {
        let reply = if lock().app_id() == app { crate::ipc::request(Request::ItemDefs) } else { None };
        let mut i = inv();
        let mut g = lock();
        i.finish_definitions(&mut g, app, reply);
    });
}

extern "C" fn load_defs(_t: This) -> bool {
    load_defs_once(true);
    true
}

extern "C" fn def_ids(_t: This, out: *mut i32, size: *mut u32) -> bool {
    load_defs_once(false);
    let i = inv();
    let Some(defs) = i.active_definitions() else { return false };
    if size.is_null() {
        return false;
    }
    if out.is_null() {
        put(size, defs.len() as u32);
        return true;
    }
    let cap = unsafe { size.read_unaligned() } as usize;
    for (k, (id, _)) in defs.iter().take(cap).enumerate() {
        unsafe { out.add(k).write_unaligned(*id) };
    }
    put(size, defs.len().min(cap) as u32);
    cap >= defs.len()
}

extern "C" fn def_property(_t: This, def: i32, name: *const c_char, buf: *mut c_char, size: *mut u32) -> bool {
    load_defs_once(false);
    let Some(value) = ({
        let i = inv();
        let Some(props) = i.active_definitions().and_then(|d| d.iter().find(|(id, _)| *id == def)).map(|(_, p)| p) else { return false };
        property(props, name)
    }) else {
        return false;
    };
    string_out(&value, buf, size)
}

/// SteamInventoryEligiblePromoItemDefIDs_t: EResult, user, count, cached.
extern "C" fn request_promo(_t: This, steam_id: u64) -> u64 {
    let call = lock().new_call();
    std::thread::spawn(move || {
        let (eresult, defs) = match crate::ipc::request(Request::PromoItems) {
            Some(Reply::PromoItems { eresult, defs }) => (eresult, defs),
            _ => (FAIL, Vec::new()),
        };
        let n = defs.len() as i32;
        inv().promo = defs;
        let mut b = Bytes::new(24);
        b.i32(0, eresult).u64(8, steam_id).i32(16, n);
        lock().complete(call, ELIGIBLE_PROMO, b.0, false);
    });
    call
}

extern "C" fn promo_ids(_t: This, _steam_id: u64, out: *mut i32, size: *mut u32) -> bool {
    let i = inv();
    if size.is_null() {
        return false;
    }
    let cap = unsafe { size.read_unaligned() } as usize;
    for (k, id) in i.promo.iter().take(cap).enumerate() {
        if !out.is_null() {
            unsafe { out.add(k).write_unaligned(*id) };
        }
    }
    put(size, i.promo.len().min(cap) as u32);
    true
}

// ------------------------------------------------------ purchases (no)

fn failed_call(callback: i32, size: usize) -> u64 {
    let mut b = Bytes::new(size);
    b.i32(0, FAIL);
    let mut g = lock();
    let call = g.new_call();
    g.complete(call, callback, b.0, false);
    call
}

extern "C" fn start_purchase(_t: This) -> u64 {
    crate::log!("inventory: buying items needs Steam's overlay checkout (not supported)");
    failed_call(START_PURCHASE, 24)
}

extern "C" fn request_prices(_t: This) -> u64 {
    failed_call(REQUEST_PRICES, 8)
}

// ------------------------------------------------------ property updates

extern "C" fn start_update(_t: This) -> u64 {
    let mut i = inv();
    let Some(key) = scope() else { return 0 };
    let h = i.next as u64 | 1 << 32;
    let Some(next) = i.next.checked_add(1) else { return 0 };
    i.next = next;
    i.updates.insert(h, (key, Vec::new()));
    h
}

fn change(h: u64, item: u64, name: *const c_char, value: Option<PropValue>) -> bool {
    let name = unsafe { text(name) };
    match inv().updates.get_mut(&h) {
        Some((key, list)) if scope() == Some(*key) && item != 0 && !name.is_empty() => {
            list.push((item, name, value));
            true
        }
        _ => false,
    }
}

extern "C" fn remove_property(_t: This, h: u64, item: u64, name: *const c_char) -> bool {
    change(h, item, name, None)
}

extern "C" fn set_string(_t: This, h: u64, item: u64, name: *const c_char, value: *const c_char) -> bool {
    let v = unsafe { text(value) };
    change(h, item, name, Some(PropValue::Str(v)))
}

extern "C" fn set_bool(_t: This, h: u64, item: u64, name: *const c_char, value: bool) -> bool {
    change(h, item, name, Some(PropValue::Bool(value)))
}

extern "C" fn set_int(_t: This, h: u64, item: u64, name: *const c_char, value: i64) -> bool {
    change(h, item, name, Some(PropValue::Int(value)))
}

extern "C" fn set_float(_t: This, h: u64, item: u64, name: *const c_char, value: f32) -> bool {
    change(h, item, name, Some(PropValue::Float(value)))
}

extern "C" fn submit_update(_t: This, h: u64, out: *mut i32) -> bool {
    if out.is_null() { return false; }
    let (result, key, list) = {
        let mut i = inv();
        let g = lock();
        let Some(key) = scope_in(&g) else { return false };
        if i.updates.get(&h).is_none_or(|(owner, _)| *owner != key) { return false; }
        // A rejected scope or unavailable result slot cannot consume the edit.
        let Some(result) = i.reserve(key, PENDING, 0) else { return false };
        let (_, list) = i.updates.remove(&h).unwrap();
        (result, key, list)
    };
    dispatch(out, result, InventoryOp::Modify(list), key);
    true
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn itemdef_archive_failures_keep_prior_known_properties() {
        use std::ptr::{null_mut, null};
        let _guard = crate::state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (app, other) = (149_480, 149_481);
        let session = |app_id| crate::protocol::Session { app_id, ..Default::default() };
        let old_session = lock().session.replace(session(app));
        let old_a = inv().definitions.remove(&app);
        let old_b = inv().definitions.remove(&other);
        // Keep test callbacks off the shared queue. Use the same publish method
        // as the worker and the actual registered Steam API readers below.
        let mut g = Global::default();
        g.session = Some(session(app));
        let begin = |app, explicit| inv().definitions.entry(app).or_default().begin(explicit);
        let finish = |g: &mut Global, app, reply: Reply| {
            let wire = serde_json::to_vec(&reply).unwrap();
            inv().finish_definitions(g, app, Some(serde_json::from_slice(&wire).unwrap()));
        };
        let rows = || vec![(20, vec![("itemdefid".into(), "20".into()), ("name".into(), "披风".into()), ("tags".into(), "rare".into())])];
        let good = |id, stale, defs| Reply::ItemDefs { app_id: Some(id), stale, defs };
        let get_ids: extern "C" fn(This, *mut i32, *mut u32) -> bool =
            unsafe { std::mem::transmute(imp("GetItemDefinitionIDs").unwrap()) };
        let get_property: extern "C" fn(This, i32, *const c_char, *mut c_char, *mut u32) -> bool =
            unsafe { std::mem::transmute(imp("GetItemDefinitionProperty").unwrap()) };
        let assert_preview = || {
            let mut n = 0;
            assert!(get_ids(null_mut(), null_mut(), &mut n));
            assert_eq!(n, 1);
            let mut id = -1;
            assert!(get_ids(null_mut(), &mut id, &mut n));
            assert_eq!(id, 20);
            let mut size = 0;
            assert!(get_property(null_mut(), id, c"name".as_ptr(), null_mut(), &mut size));
            assert_eq!(size as usize, "披风".len() + 1);
            let mut buf = vec![0 as c_char; size as usize];
            assert!(get_property(null_mut(), id, c"name".as_ptr(), buf.as_mut_ptr(), &mut size));
            assert_eq!(unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(), "披风");
            let mut keys = [0 as c_char; 24];
            let mut cap = keys.len() as u32;
            assert!(get_property(null_mut(), id, null(), keys.as_mut_ptr(), &mut cap));
            assert_eq!(unsafe { std::ffi::CStr::from_ptr(keys.as_ptr()) }.to_bytes(), b"itemdefid,name,tags");
        };

        // A changed digest with a corrupt 200 supplies the prior disk preview.
        assert!(begin(app, false));
        finish(&mut g, app, good(app, true, rows()));
        assert_preview();
        assert!(!begin(app, false));
        for reply in [
            Reply::Err { message: "bad archive".into() },
            good(other, false, vec![]),
            good(app, true, vec![]),
        ] {
            assert!(begin(app, true));
            assert!(!begin(app, true));
            finish(&mut g, app, reply);
            assert_preview();
        }
        assert_eq!(g.queue.len(), 4);
        assert!(g.queue.iter().all(|(id, payload)| *id == DEFINITION_UPDATE && payload == &[0]));
        // A late A reply cannot be read or announced as B.
        assert!(begin(app, true));
        g.session = Some(session(other));
        lock().session = Some(session(other));
        finish(&mut g, app, good(app, false, vec![]));
        assert_eq!(g.queue.len(), 4);
        assert!(begin(other, false));
        finish(&mut g, other, Reply::Err { message: "no definitions for B".into() });
        let mut n = 99;
        assert!(!get_ids(null_mut(), null_mut(), &mut n));
        assert!(!get_property(null_mut(), 20, c"tags".as_ptr(), null_mut(), &mut n));
        // A fresh, legitimate empty archive under the same new digest *does*
        // clear A. Passive reads don't refetch; explicit empty retries still work.
        g.session = Some(session(app));
        lock().session = Some(session(app));
        assert!(begin(app, true));
        assert_preview();
        finish(&mut g, app, good(app, false, vec![]));
        assert!(get_ids(null_mut(), null_mut(), &mut n));
        assert_eq!(n, 0);
        assert!(!get_property(null_mut(), 20, c"name".as_ptr(), null_mut(), &mut n));
        assert!(!begin(app, false));
        assert!(begin(app, true));
        // Legacy ItemDefs replies decode as fresh for the captured app.
        let legacy: Reply = serde_json::from_str(r#"{"t":"ItemDefs","defs":[[20,[["itemdefid","20"],["name","披风"],["tags","rare"]]]]}"#).unwrap();
        finish(&mut g, app, legacy);
        assert!(!begin(app, true));
        assert_preview();
        let mut i = inv();
        i.definitions.remove(&app);
        i.definitions.remove(&other);
        if let Some(old) = old_a { i.definitions.insert(app, old); }
        if let Some(old) = old_b { i.definitions.insert(other, old); }
        lock().session = old_session;
    }

    #[test]
    fn pending_result_completes_once_within_its_original_scope() {
        let key = (480, 9, 1);
        let mut i = Inv::default();
        let pending = || Res { status: PENDING, items: vec![], ticket: vec![], key, time: 0 };
        let response = || Some(Reply::Inventory { eresult: OK, items: vec![InvItem { id: 12, ..Default::default() }], ticket: vec![] });
        i.results.insert(1, pending());
        assert_eq!(i.finish(1, (481, 9, 1), response()), None);
        assert_eq!(i.finish(1, (480, 10, 1), response()), None);
        assert_eq!(i.finish(1, (480, 9, 2), response()), None);
        assert_eq!(i.finish(1, key, response()), Some(OK));
        assert_eq!(i.results[&1].items[0].id, 12);
        assert_eq!(i.finish(1, key, response()), None);
        i.results.remove(&1);
        assert_eq!(i.finish(1, key, response()), None);
        i.results.insert(2, pending());
        let rejected = Some(Reply::Inventory { eresult: 8, items: vec![InvItem::default()], ticket: vec![1] });
        assert_eq!(i.finish(2, key, rejected), Some(8));
        assert!(i.results[&2].items.is_empty() && i.results[&2].ticket.is_empty());
    }

    #[test]
    fn same_owner_new_epoch_hides_old_result_but_does_not_disable_destroy() {
        use std::ptr::null_mut;
        let _guard = crate::state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (old, epoch) = {
            let mut g = lock();
            let old = g.session.replace(crate::protocol::Session { app_id: 480, steam_id: 9, ..Default::default() });
            let epoch = std::mem::replace(&mut g.stats.session_epoch, 101);
            (old, epoch)
        };
        let mut h = -1;
        assert!(ready(&mut h, OK));
        inv().results.get_mut(&h).unwrap().items.push(InvItem {
            id: 12,
            props: vec![("origin".into(), "fixture".into())],
            ..Default::default()
        });
        let mut n = 0;
        assert!(result_property(null_mut(), h, 0, c"origin".as_ptr(), null_mut(), &mut n));
        assert_eq!(status(null_mut(), h), OK);
        assert!(check_owner(null_mut(), h, 9));
        lock().stats.session_epoch = 102;
        let current = (status(null_mut(), h), check_owner(null_mut(), h, 9),
                       result_property(null_mut(), h, 0, c"origin".as_ptr(), null_mut(), &mut n));
        destroy(null_mut(), h);
        let released = !inv().results.contains_key(&h);
        let mut new_h = -1;
        assert!(ready(&mut new_h, 8));
        let error = status(null_mut(), new_h);
        destroy(null_mut(), new_h);
        {
            let mut g = lock();
            g.session = old;
            g.stats.session_epoch = epoch;
            // Remove only this test's callbacks; unrelated callback producers
            // do not acquire TEST_SESSION_LOCK.
            g.queue.retain(|(id, payload)| {
                *id != RESULT_READY || payload.get(..4).is_none_or(|prefix| {
                    prefix != h.to_le_bytes() && prefix != new_h.to_le_bytes()
                })
            });
        }
        assert_eq!(current, (FAIL, false, false));
        assert!(released && new_h > h);
        assert_eq!(error, 8);
    }

    #[test]
    fn foreign_submit_does_not_take_the_edit_and_new_epoch_cannot_mutate_it() {
        use std::ptr::null_mut;
        let _guard = crate::state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (old, epoch) = {
            let mut g = lock();
            let old = g.session.replace(crate::protocol::Session { app_id: 480, steam_id: 9, ..Default::default() });
            (old, std::mem::replace(&mut g.stats.session_epoch, 101))
        };
        let edit = start_update(null_mut());
        assert_ne!(edit, 0);
        assert!(set_int(null_mut(), edit, 12, c"count".as_ptr(), 7));
        lock().session.as_mut().unwrap().steam_id = 10;
        let mut out = -59;
        let foreign = submit_update(null_mut(), edit, &mut out);
        lock().session.as_mut().unwrap().steam_id = 9;
        let retained = set_int(null_mut(), edit, 12, c"count".as_ptr(), 8);
        lock().stats.session_epoch = 102;
        let stale_change = set_int(null_mut(), edit, 12, c"count".as_ptr(), 9);
        let stale_submit = submit_update(null_mut(), edit, &mut out);
        inv().updates.remove(&edit);
        {
            let mut g = lock();
            g.stats.session_epoch = epoch;
            g.session = old;
        }
        assert!(!foreign && retained && !stale_change && !stale_submit);
        assert_eq!(out, -59);
    }


    #[test]
    fn results_and_properties() {
        let _guard = crate::state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old = lock().session.replace(crate::protocol::Session { app_id: 440, steam_id: 5, ..Default::default() });
        let key = scope().unwrap();
        let h = 4242;
        inv().results.insert(
            h,
            Res {
                status: OK,
                items: vec![InvItem { id: 9, def: 100, quantity: 2, flags: 1, props: vec![("origin".into(), "playtime".into()), ("itemdefid".into(), "100".into())] }],
                ticket: vec![1, 2, 3],
                key,
                time: 1,
            },
        );
        let mut n = 0u32;
        assert!(result_items(std::ptr::null_mut(), h, std::ptr::null_mut(), &mut n));
        assert_eq!(n, 1);
        let mut out = [0u8; 16];
        assert!(result_items(std::ptr::null_mut(), h, out.as_mut_ptr(), &mut n));
        assert_eq!(u64::from_le_bytes(out[0..8].try_into().unwrap()), 9);
        assert_eq!(i32::from_le_bytes(out[8..12].try_into().unwrap()), 100);
        assert_eq!((u16::from_le_bytes(out[12..14].try_into().unwrap()), u16::from_le_bytes(out[14..16].try_into().unwrap())), (2, 1));
        let mut size = 0u32;
        assert!(result_property(std::ptr::null_mut(), h, 0, std::ptr::null(), std::ptr::null_mut(), &mut size));
        let mut buf = vec![0 as c_char; size as usize];
        assert!(result_property(std::ptr::null_mut(), h, 0, std::ptr::null(), buf.as_mut_ptr(), &mut size));
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(), "origin,itemdefid");
        assert!(check_owner(std::ptr::null_mut(), h, 5));
        let mut s = 0u32;
        assert!(serialize(std::ptr::null_mut(), h, std::ptr::null_mut(), &mut s));
        assert_eq!(s, 3);
        destroy(std::ptr::null_mut(), h);
        assert_eq!(status(std::ptr::null_mut(), h), FAIL);
        lock().session = old;
    }
}
