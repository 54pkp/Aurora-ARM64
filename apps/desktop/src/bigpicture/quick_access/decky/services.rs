//! Host-owned SteamUI services, read-only snapshots, and validated Aurora-local
//! action parsers. JavaScript may supply a method and arguments, never a source
//! of inventory or settings, and NO handler ever mutates Steam VDF files.
use super::context::{DEMO, GAME, MAX_BYTES, SHORTCUT, title};
use super::loader::standard::HostSafetyPolicy;
use super::local_bridge::{LoopbackScheme, LoopbackVerifyError, parse_loopback_target};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::sync::OnceLock;
use std::time::Duration;

const MAX_TOOLS: usize = 128;
const TOOLS: &str = "compatTools";
const MAX_LAUNCH_OPTIONS_BYTES: usize = 2048;
const MAX_FETCH_HEADERS: usize = 32;
const MAX_FETCH_HEADER_BYTES: usize = 8 * 1024;
const MAX_FETCH_BODY_BYTES: usize = 1024 * 1024;
const MAX_FETCH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_URL_BYTES: usize = 4096;
const MAX_PATH_BYTES: usize = 1024;
const MAX_PICKER_EXTENSIONS: usize = 64;
const MAX_PICKER_EXTENSION_LEN: usize = 32;
const MAX_BACKEND_ARGS: usize = 16;
const MAX_BACKEND_ARGS_BYTES: usize = 64 * 1024;
const MAX_COLLECTION_NAME_CHARS: usize = 128;
const MAX_COLLECTION_SYNC_APPS: usize = 4096;
const MAX_COLLECTION_SYNC_RAW_APPS: usize = 8192;
const MAX_STREAM_ID: u64 = (1u64 << 53) - 1;

/// Shared `reqwest::Client` reused across Decky host `fetchNoCors` requests so
/// TLS sessions and connection pools are not rebuilt per call.
fn shared_http_client() -> Result<&'static reqwest::Client, ServiceError> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::limited(5))
                .timeout(Duration::from_secs(15))
                .build()
                .ok()
        })
        .as_ref()
        .ok_or(ServiceError::Unavailable)
}

/// Sanitize a launch-options command string so plugins like Vela, LSFG, and
/// Armada Control can inspect real launch wrappers (`lsfg %command%`,
/// `MANGOHUD=1 %command%`) while credential-bearing flags or control characters
/// are never leaked.
fn sanitize_launch_options(raw: &str) -> Option<&str> {
    if raw.len() > MAX_LAUNCH_OPTIONS_BYTES {
        return None;
    }
    if raw.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
    }) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    for sensitive in [
        "--login=",
        "password=",
        "passwd=",
        "secret=",
        "token=",
        "api_key=",
        "apikey=",
        "authorization:",
        "bearer ",
        "/run/vela-npu/power",
    ] {
        if lower.contains(sensitive) {
            return None;
        }
    }
    Some(raw)
}

/// Inspect an already-disclosed value; never reconstruct, execute or persist it.
/// Return raw borrowed word spans so quoting, whitespace and empty arguments
/// in the original Launch Options remain byte-for-byte untouched.
fn literal_launch_words(raw: &str) -> Option<Vec<&str>> {
    const MAX_WRAPPER_WORDS:usize=96;
    if raw.len()>MAX_LAUNCH_OPTIONS_BYTES{return None;}
    let mut words = Vec::new();
    let (mut start, mut quote, mut escaped) = (None, None, false);
    for (at, c) in raw.char_indices() {
        if escaped { escaped = false; continue; }
        if c == '\\' && quote != Some('\'') {
            start.get_or_insert(at); escaped = true; continue;
        }
        if let Some(q) = quote {
            if c == q { quote = None; }
            continue;
        }
        if c.is_whitespace() {
            if let Some(i)=start.take(){if words.len()>=MAX_WRAPPER_WORDS{return None;}words.push(&raw[i..at]);}
        } else {
            start.get_or_insert(at);
            if c == '"' || c == '\'' { quote = Some(c); }
            else if matches!(c, '|' | '&' | ';' | '<' | '>' | '$' | '\x60' | '(' | ')') { return None; }
        }
    }
    if escaped || quote.is_some() { return None; }
    if let Some(i)=start{if words.len()>=MAX_WRAPPER_WORDS{return None;}words.push(&raw[i..]);}
    Some(words)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WrapperReadout { names: Vec<&'static str>, duplicates: Vec<&'static str>, conflicts: Vec<&'static str>, out_of_range:Vec<&'static str> }

fn launch_wrapper_readout(raw: &str) -> Option<WrapperReadout> {
    let words = literal_launch_words(sanitize_launch_options(raw)?)?;
    let marker = words.iter().position(|&word| word == "%command%")?;
    if words[marker+1..].contains(&"%command%") { return None; }
    let mut out = WrapperReadout::default();
    let mut disabled = [false; 4];
    let mut lsfg_from_multiplier = false;
    let labels = ["lsfg-vk", "vela", "armada","sgsr"];
    let mut prefix = true;
    for raw in &words[..marker] {
        // A quoted full path is an argument, not several wrapper names. Only
        // recognize exact conventional names/paths in an unambiguous chain.
        let word = raw.strip_prefix('"').and_then(|w| w.strip_suffix('"'))
            .or_else(|| raw.strip_prefix('\'').and_then(|w| w.strip_suffix('\''))).unwrap_or(raw);
        let executable = word.strip_prefix("/usr/bin/").or_else(|| word.strip_prefix("/bin/")).unwrap_or(word);
        let kind = match executable {
            _ if word == "/usr/libexec/armada/armada-game-launch" => 2,
            "lsfg-vk" => 0, "vela" | "vela-run" | "vela-launch" => 1, "armada-run" => 2,
            "env" => { prefix = true; continue; }
            "gamemoderun" | "mangohud" => { prefix = false; continue; }
            _ if prefix => {
                let (key, value) = word.split_once('=')?;
                if key.is_empty() || !key.as_bytes()[0].is_ascii_alphabetic() && !key.starts_with('_')
                    || !key.bytes().all(|c|c.is_ascii_alphanumeric() || c == b'_') { return None; }
                let (id, on) = match key {
                    "ENABLE_LSFG"|"ENABLE_LSFG_VK" => (0,true), "DISABLE_LSFG_VK" => (0,false),
                    "ENABLE_SGSR"|"ENABLE_LSFG_SGSR" => (3,true), "DISABLE_LSFG_SGSR" => (3,false),
                    "LSFG_MULTIPLIER"=>{
                        if value.parse::<u8>().ok().is_some_and(|n|(2..=4).contains(&n)) {
                            lsfg_from_multiplier = true;
                        } else {
                            if matches!(value, "0" | "1") { disabled[0] = true; }
                            if !out.out_of_range.contains(&"lsfg-multiplier"){out.out_of_range.push("lsfg-multiplier");}
                        }
                        continue;
                    }
                    "ENABLE_VELA"|"VELA_ENABLED"|"VELA_FRAMEGEN"|"VELA_NPUFG" => (1,true), "DISABLE_VELA" => (1,false),
                    "ENABLE_ARMADA_CONTROL" => (2,true), "DISABLE_ARMADA_CONTROL" => (2,false),
                    _ => continue,
                };
                match value.to_ascii_lowercase().as_str() {
                    "1"|"true"|"yes"|"on" if on => id,
                    "0"|"false"|"no"|"off" if on => { disabled[id] = true; continue; }
                    "1"|"true"|"yes"|"on" => { disabled[id] = true; continue; }
                    "0"|"false"|"no"|"off" if matches!(key,"DISABLE_LSFG_SGSR"|"DISABLE_LSFG_VK")=>id,
                    "0"|"false"|"no"|"off" => continue,
                    _ => return None,
                }
            }
            _ => return None,
        };
        if !word.contains('=') { prefix = false; }
        let name = labels[kind];
        if out.names.contains(&name) {
            if !out.duplicates.contains(&name) { out.duplicates.push(name); }
        } else { out.names.push(name); }
    }
    if lsfg_from_multiplier && !disabled[0] && !out.names.contains(&labels[0]) {
        out.names.push(labels[0]);
    }
    if out.names.contains(&labels[0]) && out.names.contains(&labels[1]) { out.conflicts.push("frame-generation"); }
    if out.names.contains(&"sgsr") && out.names.contains(&"vela"){out.conflicts.push("upscaling");}
    for (idx, name) in labels.iter().enumerate() {
        if disabled[idx] && out.names.contains(name) { out.conflicts.push(name); }
    }
    Some(out)
}

fn validate_resolution_str(text: &str) -> bool {
    let dimension = |d: &str| {
        !d.starts_with('0')
            && d.len() <= 5
            && d.bytes().all(|b| b.is_ascii_digit())
            && d.parse::<u16>().is_ok_and(|v| v != 0)
    };
    matches!(text, "Default" | "Native")
        || text.split_once('x').is_some_and(|(x, y)| dimension(x) && dimension(y))
}

fn app_id(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|id| *id != 0)
}

fn requested_app<'a>(snapshot: &'a Value, args: &Value) -> Option<&'a Value> {
    if args.as_object()?.len() != 1 {
        return None;
    }
    let id = app_id(args.get("appid")?)?;
    let row = if let Some(current) = snapshot.get("game").filter(|g| g.get("appid").and_then(app_id) == Some(id)) {
        current
    } else {
        // context::catalog emits a BTreeMap in AppID order.
        let apps = snapshot.get("apps")?.as_array()?;
        let at = apps
            .binary_search_by_key(&Some(id), |a| a.get("appid").and_then(app_id))
            .ok()?;
        &apps[at]
    };
    if row["hidden"] == true || row["private"] == true {
        return None;
    }
    title(row.get("display_name")?.as_str()?)?;
    Some(row)
}

fn resolution(row: &Value) -> Option<Value> {
    // Only an explicit value from a trusted snapshot can answer this API.
    let raw = row.get("resolution")?;
    if raw.is_null() {
        return Some(Value::Null);
    }
    let text = raw.as_str()?;
    validate_resolution_str(text).then(|| json!(text))
}

fn tool(name: &str, display: &str) -> Option<Value> {
    if name.len() > 96
        || display.len() > 200
        || !name.as_bytes().first()?.is_ascii_alphanumeric()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        || name.contains("..")
    {
        return None;
    }
    Some(json!({"strToolName":title(name)?,"strDisplayName":title(display)?}))
}

fn registered(builds: impl IntoIterator<Item = (String, String)>, verified_root: bool) -> Option<Value> {
    let mut list = Vec::new();
    for (name, display) in builds {
        let Some(item) = tool(&name, &display) else { continue };
        if list
            .iter()
            .any(|v: &Value| v["strToolName"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&name)))
        {
            continue;
        }
        if list.len() == MAX_TOOLS {
            return None;
        }
        list.push(item);
    }
    // Only advertise an empty tool list when a real Steam root was verified;
    // otherwise an empty discovery result still fails closed as unavailable.
    (!list.is_empty() || verified_root).then_some(Value::Array(list))
}

fn details(snapshot: &Value, row: &Value) -> Option<Value> {
    let id = app_id(row.get("appid")?)?;
    let name = title(row.get("display_name")?.as_str()?)?;
    let mut value = json!({"appid":id,"display_name":name});
    if let Some(kind @ (GAME | DEMO | SHORTCUT)) = row.get("app_type").and_then(app_id) {
        value["app_type"] = json!(kind);
    }
    if let Some(installed) = row["installed"].as_bool() {
        value["installed"] = json!(installed);
    }
    if let Some(opts) = row["launch_options"].as_str().and_then(sanitize_launch_options) {
        value["launch_options"] = json!(opts);
        if let Some(summary) = launch_wrapper_readout(opts) {
            value["wrapper_summary"] = json!({"wrappers":summary.names,
                "duplicates":summary.duplicates, "conflicts":summary.conflicts,"out_of_range":summary.out_of_range});
        }
    }
    if let Some(res) = resolution(row) {
        value["resolution"] = res;
    }
    if let Some(name) = row["compat_tool"].as_str()
        && let Some(tool) = find_tool(snapshot.get(TOOLS), name)
    {
        value["compat_tool"] = json!(tool);
    }
    if let Some(launcher) = super::context::launcher_class(row) {
        let launcher = if launcher == "steam_proton"
            && value.get("compat_tool").is_none()
            && row.get("global_compat_tools").and_then(Value::as_bool) != Some(true)
        {
            "steam"
        } else {
            launcher
        };
        value["launcher"] = json!(launcher);
    }
    Some(value)
}

/// Application lookup and bounded native review staging. Neither performs
/// filesystem reads, persistent writes or plugin/backend calls.
/// Return None for an unavailable fact or unsupported command. In particular
/// settingsStore is populated by explicit snapshot values, not an RPC here.
pub(super) fn answer(snapshot: &Value, method: &str, args: &Value) -> Option<Value> {
    if matches!(
        method,
        "collection_sync_local" | "collection_remove_apps" | "collection_delete_local"
    ) {
        return None;
    }
    if let Some(review) = tech::stage(snapshot, method, args) { return Some(review); }
    match method {
        "get_game_context" if args.as_object()?.is_empty() && snapshot.get("readOnly")==Some(&Value::Bool(true)) =>
            Some(super::context::game_identity_snapshot(snapshot)),
        "get_app_details" => details(snapshot, requested_app(snapshot, args)?),
        "get_resolution" => resolution(requested_app(snapshot, args)?),
        "get_launch_options" => {
            let row = requested_app(snapshot, args)?;
            let opts = row["launch_options"].as_str().and_then(sanitize_launch_options)?;
            Some(json!(opts))
        }
        "get_collections" => {
            if !args.as_object()?.is_empty() {
                return None;
            }
            snapshot.get("collections").filter(|v| v.is_array()).cloned()
        }
        "get_settings" => {
            let map = args.as_object()?;
            let settings = snapshot.get("settings")?.as_object()?;
            if map.is_empty() {
                Some(Value::Object(settings.clone()))
            } else if map.len() == 1 {
                let key = map.get("key")?.as_str()?;
                settings.get(key).cloned()
            } else {
                None
            }
        }
        "get_downloads" => {
            if !args.as_object()?.is_empty() {
                return None;
            }
            snapshot.get("downloads").filter(|v| v.is_object() || v.is_array()).cloned()
        }
        "get_power_status" => {
            if !args.as_object()?.is_empty() {
                return None;
            }
            snapshot
                .get("batteryState")
                .or_else(|| snapshot.get("power"))
                .filter(|v| v.is_object())
                .cloned()
        }
        "get_compat_tools" => {
            if !args.as_object()?.is_empty() {
                let row = requested_app(snapshot, args)?;
                // A native-only title may not show Proton choices at all.
                if row["global_compat_tools"] != true
                    || row["installed"] != true
                    || !matches!(row.get("app_type").and_then(app_id), Some(GAME | DEMO))
                {
                    return None;
                }
            }
            let list = snapshot.get(TOOLS)?.as_array()?;
            if list.len() > MAX_TOOLS {
                return None;
            }
            let rows = list
                .iter()
                .map(|item| tool(item.get("strToolName")?.as_str()?, item.get("strDisplayName")?.as_str()?))
                .collect::<Option<Vec<_>>>()?;
            Some(Value::Array(rows))
        }
        _ => None,
    }
}


// P08: the renderer may suggest rows, never authorize persistence. A dropped
// native view invalidates its inbox; a scope string alone grants nothing.
pub(super) mod tech {
    use super::{MAX_COLLECTION_SYNC_APPS, Value, json};
    use super::super::collection_preview::{
        CandidateInput, ExistingCollection, ImportTarget, ManualPreview, Preview,
        PreviewState, ChangeKind, ReviewChange, NATIVE_VIEW, normalize_collection_name,
    };
    use super::super::context::title;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex, OnceLock, Weak, atomic::{AtomicBool, AtomicU64, Ordering}};

    pub(in super::super) fn is_plugin(name: &str) -> bool {
        name.trim().eq_ignore_ascii_case("Tech Collections")
    }

    type Registry = Mutex<BTreeMap<u64, Weak<Source>>>;
    static SOURCES: OnceLock<Registry> = OnceLock::new();
    const TOKEN: &str = "auroraNativeReview";
    const MAX_ROWS: usize = 64;

    use std::time::{Duration, Instant};
    use tokio::sync::oneshot;

    type Proof = Mutex<BTreeMap<u64, ExistingCollection>>;

    const NATIVE_DEADLINE: Duration = Duration::from_secs(24); // JS service ceiling: 30s.

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in super::super) enum NativeOperation { Sync, Remove, Delete }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(in super::super) struct NativeDraft {
        request: u64,
        generation: u64,
        view: u64,
        owner: u64,
        until: Instant,
        name: String,
        key: String,
        operation: NativeOperation,
        before: Option<(u64, ExistingCollection)>,
        after: Option<BTreeSet<u32>>,
    }

    struct NativePending {
        draft: NativeDraft,
        // Taking this is the sole approval consumption point. Keep the entry
        // until the owning runtime drains its receipt, preventing overtaking.
        response: Option<oneshot::Sender<Value>>,
    }

    #[derive(Default)]
    struct NativeGate { bound: bool, pending: Option<NativePending> }

    impl NativeGate {
        fn clear(&mut self, id: Option<u64>) {
            if self.pending.as_ref().is_some_and(|p| id.is_none_or(|id| id == p.draft.request)) {
                self.pending = None;
            }
        }

        fn expire(&mut self, now: Instant) {
            if self.pending.as_ref().is_some_and(|p| p.response.is_some() && now >= p.draft.until) {
                self.pending = None;
            }
        }

        fn owns(&self, draft: &NativeDraft, now: Instant) -> bool {
            self.bound && now < draft.until && self.pending.as_ref().is_some_and(|p|
                &p.draft == draft && p.response.as_ref().is_some_and(|tx| !tx.is_closed()))
        }

        fn stage(&mut self, draft: NativeDraft) -> Option<oneshot::Receiver<Value>> {
            // A new request for the same target invalidates the displayed
            // approval. Other targets cannot overtake this one review/receipt.
            if !self.bound || self.pending.as_ref().is_some_and(|p|
                p.response.is_none() || p.draft.key != draft.key || p.draft.request >= draft.request)
            { return None; }
            let (tx, rx) = oneshot::channel();
            self.pending = Some(NativePending { draft, response: Some(tx) });
            Some(rx)
        }

        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        fn consume(&mut self, draft: &NativeDraft, now: Instant) -> Option<oneshot::Sender<Value>> {
            if !self.owns(draft, now) { return None; }
            self.pending.as_mut()?.response.take()
        }
    }
    #[derive(Clone)]
    enum Pending { Import(CandidateInput), Review(ReviewChange) }

    pub(in super::super) fn review_source(owner: u64, plugin: &str, token: u64) -> Option<Arc<Source>> {
        if owner == 0 || !is_plugin(plugin) { return None; }
        let weak = SOURCES.get()?.lock().ok()?.get(&token).cloned()?;
        weak.upgrade().filter(|s| s.owner == owner && s.live.load(Ordering::Acquire))
    }

    /// The UI can still hold its panel after the renderer exits. Tie the
    /// review registry to the actual runtime future, not that panel's Arc.
    pub(in super::super) struct ViewLease(Option<Weak<Source>>);

    impl ViewLease {
        pub(in super::super) fn bind(info: &Value, owner: Option<u64>, plugin: &str) -> Self {
            let source = info.get(TOKEN).and_then(Value::as_str).and_then(|v| v.parse().ok())
                .and_then(|token| owner.and_then(|id| review_source(id, plugin, token)));
            Self(source.as_ref().and_then(|source| {
                let mut gate = source.native.lock().ok()?;
                if gate.bound || !source.live.load(Ordering::Acquire) { return None; }
                gate.bound = true;
                Some(Arc::downgrade(source))
            }))
        }

        pub(in super::super) fn revoke(&mut self) {
            if let Some(source) = self.0.take().and_then(|w| w.upgrade()) { source.revoke(); }
        }

        pub(in super::super) fn cancel_native(&self, id: Option<u64>) {
            if let Some(source) = self.0.as_ref().and_then(Weak::upgrade) {
                source.cancel_native(id);
            }
        }

        pub(in super::super) fn native_context_transition<T>(&self, advance: impl FnOnce() -> Option<T>) -> Option<T> {
            if let Some(source) = self.0.as_ref().and_then(Weak::upgrade)
                && let Ok(mut gate) = source.native.lock()
            {
                let result = advance();
                if result.is_some() { gate.clear(None); }
                result
            } else {
                advance()
            }
        }

        pub(in super::super) fn expire_native(&self) {
            if let Some(source) = self.0.as_ref().and_then(Weak::upgrade)
                && let Ok(mut gate) = source.native.lock()
            {
                gate.expire(Instant::now());
            }
        }

        pub(in super::super) fn stage_native(
            &self, info: &Value, method: &str, args: &Value, request: u64,
            generation: u64, owner: Option<u64>, version: Option<&str>,
        ) -> Option<oneshot::Receiver<Value>> {
            if !cfg!(any(test, all(target_os = "linux", target_arch = "aarch64"))) { return None; }
            let source = self.0.as_ref()?.upgrade()?;
            if owner != Some(source.owner) || version != Some(source.version.as_str())
                || info.get(TOKEN)?.as_str()?.parse::<u64>().ok()? != source.token
                || info["accountScope"].as_str()? != source.scope.as_str()
                || info["syntheticOnly"] == true || info["readOnly"] == true
                || !source.live.load(Ordering::Acquire)
            { return None; }
            let mut gate = source.native.lock().ok()?;
            let now = Instant::now();
            gate.expire(now);
            if !gate.bound { return None; }
            let draft = source.native_draft(info, method, args, request, generation, now)?;
            gate.stage(draft)
        }
    }
    impl Drop for ViewLease {
        fn drop(&mut self) { self.revoke(); }
    }

    pub(in super::super) struct Source {
        live: AtomicBool,
        token: u64,
        pub(in super::super) owner: u64,
        pub(in super::super) version: String,
        scope: String,
        installed: Option<(BTreeSet<u32>, BTreeSet<u32>)>,
        proposals: Mutex<BTreeMap<String, Pending>>,
        proof: Mutex<Weak<Proof>>,
        native: Mutex<NativeGate>,
    }
    impl Drop for Source {
        fn drop(&mut self) {
            if let Some(map) = SOURCES.get() && let Ok(mut entries) = map.lock() {
                entries.remove(&self.token);
            }
        }
    }
    fn disclosed_installation(info: &Value) -> Option<(BTreeSet<u32>, BTreeSet<u32>)> {
        let rows = info.get("apps")?.as_array()?;
        if rows.len() > super::MAX_COLLECTION_SYNC_RAW_APPS { return None; }
        let mut known = BTreeSet::new();
        let mut installed = BTreeSet::new();
        for row in rows {
            if row["hidden"] == true || row["private"] == true { continue; }
            let id = super::app_id(row.get("appid")?)?;
            if id == 0 || !known.insert(id) { return None; }
            if row.get("installed")?.as_bool()? { installed.insert(id); }
        }
        Some((known, installed))
    }

    impl Source {
        pub(in super::super) fn installed_for(&self, visible: &BTreeSet<u32>) -> Option<BTreeSet<u32>> {
            let (known, installed) = self.installed.as_ref()?;
            // A bounded, stale or partial projection is not an inventory of the
            // current collection. Don't silently label unknown games uninstalled.
            visible.is_subset(known).then(|| visible.intersection(installed).copied().collect())
        }

        pub(in super::super) fn disclosed(
            owner: u64, approved: u64, name: &str, version: &str, info: &mut Value,
        ) -> Option<Arc<Self>> {
            if !is_plugin(name) || version.is_empty() || !info.is_object() || info["syntheticOnly"] == true {
                return None;
            }
            let scope = Preview::for_view(owner, Some(approved), name)?.scope_for(owner)?.to_owned();
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let token = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
            // Read only the already disclosed account snapshot. Missing data
            // remains unknown, and the preview re-intersects live visibility.
            let installed = disclosed_installation(info);
            let source = Arc::new(Self {
                live: AtomicBool::new(true), token, owner, version: version.to_owned(), scope, installed, proposals: Mutex::default(), proof: Mutex::default(), native: Mutex::default(),
            });
            SOURCES.get_or_init(Mutex::default).lock().ok()?.insert(token, Arc::downgrade(&source));
            info.as_object_mut()?.insert(TOKEN.into(), json!(token.to_string()));
            Some(source)
        }
        pub(in super::super) fn revoke(&self) {
            // Revoke and commit contend on the same gate, not a detached task
            // or an atomic flag checked earlier than the disk transaction.
            if let Ok(mut gate) = self.native.lock() {
                gate.bound = false;
                gate.clear(None);
                self.live.store(false, Ordering::Release);
            }
            if let Some(map) = SOURCES.get() && let Ok(mut rows) = map.lock() {
                rows.remove(&self.token);
            }
            if let Ok(mut rows) = self.proposals.lock() { rows.clear(); }
            if let Ok(mut proof) = self.proof.lock() { *proof = Weak::new(); }
        }

        pub(in super::super) fn cancel_native(&self, id: Option<u64>) {
            if let Ok(mut gate) = self.native.lock() { gate.clear(id); }
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(in super::super) fn native_draft_for_review(&self) -> Option<NativeDraft> {
            let mut gate = self.native.lock().ok()?;
            let now = Instant::now();
            gate.expire(now);
            let draft = &gate.pending.as_ref()?.draft;
            gate.owns(draft, now).then(|| draft.clone())
        }

        pub(in super::super) fn count(&self) -> usize {
            let native = self.native.lock().ok().is_some_and(|g| g.pending.as_ref().is_some_and(|p| g.owns(&p.draft, Instant::now())));
            usize::from(native) + self.proposals.lock().map(|rows| rows.len()).unwrap_or_default()
        }

        fn native_draft(
            &self, info: &Value, method: &str, args: &Value, request: u64,
            generation: u64, now: Instant,
        ) -> Option<NativeDraft> {
            let operation = match method {
                "collection_sync_local" => NativeOperation::Sync,
                "collection_remove_apps" => NativeOperation::Remove,
                "collection_delete_local" => NativeOperation::Delete,
                _ => return None,
            };
            let args = args.as_object()?;
            if args.keys().any(|k| !matches!(k.as_str(), "name" | "appids")) { return None; }
            let name = args.get("name")?.as_str().and_then(title).filter(|s| s.chars().count() <= 128)?;
            if name.split(|c: char| !c.is_ascii_digit()).any(|part| part == self.owner.to_string()) { return None; }
            let key = normalize_collection_name(name);
            let projected = projected(info, &key).ok()?;
            if operation != NativeOperation::Delete && projected.is_none() && info["collections"].as_array()?.len() >= 256 {
                return None;
            }
            let issued = self.grant(&key).ok()?;
            if issued.is_some() && projected.is_some() && issued != projected { return None; }
            if operation == NativeOperation::Sync && projected.as_ref().or(issued.as_ref())
                .is_some_and(|(_, row)| row.name.to_lowercase() != name.to_lowercase())
            {
                // The on-wire adapter uses a case-folded display-name key
                // without collapsing interior whitespace. Resolve the shelf
                // conservatively, but never commit a reply it cannot accept.
                return None;
            }
            let before = if operation == NativeOperation::Delete {
                // A name or a matching renderer row cannot mint a delete grant.
                if args.contains_key("appids") { return None; }
                Some(issued?)
            } else {
                projected.or(issued)
            };
            let empty = BTreeSet::new();
            let prior = before.as_ref().map_or(&empty, |(_, row)| &row.appids);
            let requested = match operation {
                NativeOperation::Delete => BTreeSet::new(),
                _ => members(args.get("appids")?, operation == NativeOperation::Sync && before.is_some())?,
            };
            if !visible_edit(info, prior, &requested) { return None; }
            let after = match operation {
                NativeOperation::Sync => Some(requested),
                NativeOperation::Remove => Some(before.as_ref()?.1.appids.difference(&requested).copied().collect()),
                NativeOperation::Delete => None,
            };
            // Bound the reply and full post-commit snapshot before accepting
            // approval, without pretending a partial projection is complete.
            let projection = json!({"accountScope":info.get("accountScope")?, "apps":info.get("apps")?, "collections":info.get("collections")?});
            let overhead = after.as_ref().map_or(0, |ids| 128 + 6 * name.len() + 11 * ids.len());
            if serde_json::to_vec(&projection).ok()?.len().checked_add(overhead)? > super::super::context::MAX_BYTES {
                return None;
            }
            Some(NativeDraft { request, generation, view: self.token, owner: self.owner,
                until: now.checked_add(NATIVE_DEADLINE)?, name: name.to_owned(), key, operation, before, after })
        }
        pub(in super::super) fn proposals(&self) -> Vec<CandidateInput> {
            // Native-only carrier, never serialized or rendered; the old caller
            // can keep extending its Vec<CandidateInput> without turning a delete
            // into a creatable shelf. Actual operations stay typed in this Source.
            vec![CandidateInput { name: NATIVE_VIEW.into(), category: Some(self.token.to_string()), appids: vec![] }]
        }
        fn grant(&self, key: &str) -> Result<Option<(u64, ExistingCollection)>, ()> {
            let current = { self.proof.lock().map_err(|_| ())?.upgrade() };
            let Some(proof) = current else { return Ok(None); };
            let issued = proof.lock().map_err(|_| ())?;
            let mut found = issued.iter().filter(|(_, row)| normalize_collection_name(&row.name) == key);
            let first = found.next().map(|(&id, row)| (id, row.clone()));
            if found.next().is_some() { return Err(()); }
            Ok(first)
        }
        pub(in super::super) fn review_snapshot(&self) -> Option<(Vec<CandidateInput>, Vec<ReviewChange>)> {
            let mut imports = Vec::new();
            let mut changes = Vec::new();
            for (key, operation) in self.proposals.lock().ok()?.iter() {
                match operation {
                    Pending::Import(input) => imports.push(input.clone()),
                    Pending::Review(edit) => {
                        if edit.kind == ChangeKind::Delete &&
                            self.grant(key).ok().flatten().as_ref() != Some(&(edit.id, edit.before.clone())) { continue; }
                        changes.push(edit.clone());
                    }
                }
            }
            Some((imports, changes))
        }
    }

    fn members(values: &Value, allow_empty: bool) -> Option<BTreeSet<u32>> {
        let ids = values.as_array()?;
        if (!allow_empty && ids.is_empty()) || ids.len() > MAX_COLLECTION_SYNC_APPS { return None; }
        ids.iter().map(|v| u32::try_from(v.as_u64()?).ok().filter(|id| *id != 0)).collect()
    }

    /// Projection is native and read-only; never accept a target, its original
    /// members or its owner from RPC fields. Duplicate names fail closed.
    fn projected(snapshot: &Value, key: &str) -> Result<Option<(u64, ExistingCollection)>, ()> {
        let rows = snapshot["collections"].as_array().ok_or(())?;
        if rows.len() > 256 { return Err(()); }
        let mut found = None;
        for row in rows {
            let Some(name) = row["name"].as_str().and_then(title) else { continue; };
            if name.chars().count() > 128 || normalize_collection_name(name) != key { continue; }
            if found.is_some() { return Err(()); }
            found = Some((row["id"].as_str().ok_or(())?.parse::<u64>().map_err(|_| ())?,
                ExistingCollection { name: name.into(), appids: members(&row["appids"], true).ok_or(())? }));
        }
        Ok(found)
    }

    fn visible_edit(snapshot: &Value, before: &BTreeSet<u32>, requested: &BTreeSet<u32>) -> bool {
        let Some(apps) = snapshot["apps"].as_array().filter(|rows| rows.len() <= 32_768) else { return false; };
        let mut needed: BTreeSet<_> = before.union(requested).copied().collect();
        for row in apps {
            if row.get("private").is_some_and(|v| v != false) || row.get("hidden").is_some_and(|v| v != false)
                || row["display_name"].as_str().and_then(title).is_none() { continue; }
            if let Some(id) = row["appid"].as_u64().and_then(|n| u32::try_from(n).ok()) { needed.remove(&id); }
        }
        needed.is_empty()
    }

    /// A read of native intent state, not the implementation of a durable
    /// write. Explicitly report NOT saved to the old synchronous adapter.
    pub(super) fn stage(snapshot: &Value, method: &str, args: &Value) -> Option<Value> {
        if !matches!(method, "collection_sync_local" | "collection_remove_apps" | "collection_delete_local") {
            return None;
        }
        // No Tech disclosure: leave unrelated plugins on their existing route.
        let tagged = snapshot.get(TOKEN)?;
        let denied = json!({"ok":false,"saved":false,"requiresNativeReview":true});
        let _staged = (|| -> Option<()> {
            let token = tagged.as_str()?.parse::<u64>().ok()?;
            let weak = SOURCES.get()?.lock().ok()?.get(&token).cloned()?;
            let source = weak.upgrade()?;
            if snapshot["syntheticOnly"] == true || snapshot["accountScope"].as_str() != Some(source.scope.as_str())
                || !args.is_object() || ["owner","ownerId","accountId","steamId","steamid","accountScope","id"]
                    .iter().any(|k| args.get(*k).is_some()) { return None; }
            let name = args["name"].as_str().and_then(title).filter(|s| s.chars().count() <= 128)?;
            if name.split(|c: char| !c.is_ascii_digit()).any(|part| part == source.owner.to_string()) { return None; }
            let key = normalize_collection_name(name);
            let issued = source.grant(&key).ok()?;
            let disclosed = projected(snapshot, &key).ok()?;
            if issued.is_some() && disclosed.is_some() && issued != disclosed { return None; }
            let issued_delete = issued.is_some();
            let existing = issued.or(disclosed);
            let proposed = match (method, existing) {
                ("collection_delete_local", Some((id, before))) if issued_delete && args.get("appids").is_none() => {
                    if !visible_edit(snapshot, &before.appids, &BTreeSet::new()) { return None; }
                    Pending::Review(ReviewChange { owner: source.owner, id, before, kind: ChangeKind::Delete, after: BTreeSet::new() })
                }
                ("collection_sync_local" | "collection_remove_apps", Some((id, before))) => {
                    let ids = members(&args["appids"], method == "collection_sync_local" && before.appids.is_empty())?;
                    if !visible_edit(snapshot, &before.appids, &ids) { return None; }
                    let (kind, after) = if method == "collection_remove_apps" {
                        (ChangeKind::Remove, before.appids.difference(&ids).copied().collect())
                    } else { (ChangeKind::Replace, ids) };
                    Pending::Review(ReviewChange { owner: source.owner, id, before, kind, after })
                }
                ("collection_sync_local", None) => {
                    let ids = members(&args["appids"], false)?;
                    if !visible_edit(snapshot, &BTreeSet::new(), &ids) { return None; }
                    Pending::Import(CandidateInput {
                        name: name.to_owned(),
                        category: Some("Plugin".into()),
                        appids: ids.into_iter().collect(),
                    })
                }
                _ => return None,
            };
            let mut map = source.proposals.lock().ok()?;
            if !source.live.load(Ordering::Acquire) { return None; }
            if map.len() >= MAX_ROWS && !map.contains_key(&key) { return None; }
            map.insert(key, proposed);
            Some(())
        })();
        Some(denied)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(in super::super) struct NativeReview {
        draft: NativeDraft,
        shelf: crate::bigpicture::collections::TechShelfReview,
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl NativeReview {
        pub(in super::super) fn capture(draft: NativeDraft, visible: &BTreeSet<u32>) -> Result<Self, ()> {
            let shelf = crate::bigpicture::collections::TechShelfReview::capture(draft.owner, &draft.name).map_err(|_| ())?;
            let persisted = shelf.before().map(|(id, row)| (id, ExistingCollection { name: row.name.clone(), appids: row.games.clone() }));
            // Existing RPC projection is evidence for routing only. Render and
            // compare the actual whole shelf, including hidden/ambiguous rows.
            if persisted != draft.before || !draft.is_visible(visible) { return Err(()); }
            Ok(Self { draft, shelf })
        }

        pub(in super::super) fn is_for(&self, draft: &NativeDraft) -> bool { &self.draft == draft }
        pub(in super::super) fn request(&self) -> u64 { self.draft.request }
        pub(in super::super) fn title(&self) -> &str {
            self.draft.before.as_ref().map_or(self.draft.name.as_str(), |(_, row)| row.name.as_str())
        }
        pub(in super::super) fn id(&self) -> Option<u64> { self.draft.before.as_ref().map(|(id, _)| *id) }
        pub(in super::super) fn operation(&self) -> NativeOperation { self.draft.operation }
        pub(in super::super) fn before(&self) -> Option<&BTreeSet<u32>> { self.draft.before.as_ref().map(|(_, row)| &row.appids) }
        pub(in super::super) fn after(&self) -> Option<&BTreeSet<u32>> { self.draft.after.as_ref() }

        pub(in super::super) fn confirm(
            self, source: &Source, receipts: &mut Receipts, owner: u64, version: &str,
            visible: &BTreeSet<u32>,
        ) -> Result<(), ()> {
            let Self { draft, shelf } = self;
            let mut gate = source.native.lock().map_err(|_| ())?;
            if source.owner != owner || draft.owner != owner || source.version != version
                || draft.view != source.token || !source.live.load(Ordering::Acquire)
                || !gate.owns(&draft, Instant::now()) || !draft.is_visible(visible)
            { return Err(()); }
            let mut source_proof = source.proof.lock().map_err(|_| ())?;
            let linked = source_proof.upgrade();
            let mut proof = receipts.proof.lock().map_err(|_| ())?;
            let issued = draft.before.as_ref().filter(|(id, _)| receipts.issued.contains_key(id));
            if let Some((id, before)) = issued {
                if receipts.owner != Some(owner) || receipts.view != Some(source.token)
                    || linked.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &receipts.proof))
                    || receipts.issued.get(id) != Some(before)
                    || proof.get(id).is_some_and(|row| row != before)
                { return Err(()); }
            } else if draft.before.is_none() && (receipts.owner.is_some_and(|id| id != owner)
                || receipts.view.is_some_and(|id| id != source.token)
                || linked.as_ref().is_some_and(|p| !Arc::ptr_eq(p, &receipts.proof)))
            { return Err(()); }
            if draft.operation == NativeOperation::Delete && issued.is_none_or(|(id, before)| proof.get(id) != Some(before)) {
                return Err(());
            }
            // The same critical section checks the exact one-shot intent,
            // consumes it, and commits the Shelf CAS. Never spawn the writer.
            let response = gate.consume(&draft, Instant::now()).ok_or(())?;
            let (id, row) = shelf.commit(draft.after).map_err(|_| ())?;
            if issued.is_some() {
                if let Some(entry) = row.as_ref() {
                    let row = ExistingCollection { name: entry.name.clone(), appids: entry.games.clone() };
                    if let Some(old) = proof.get_mut(&id) { *old = row.clone(); }
                    receipts.issued.insert(id, row);
                } else {
                    proof.remove(&id);
                    receipts.issued.remove(&id);
                    receipts.origins.retain(|_, (issued_id, _)| *issued_id != id);
                }
            }
            // Only a native create can mint a test-shelf receipt. Existing
            // shelves, including no-op replays, are never adopted.
            if let Some(entry) = row.as_ref().filter(|_| draft.before.is_none()) {
                let origin = ExistingCollection { name: entry.name.clone(), appids: entry.games.clone() };
                *source_proof = Arc::downgrade(&receipts.proof);
                receipts.owner = Some(owner);
                receipts.view = Some(source.token);
                if proof.len() < MAX_ROWS { proof.insert(id, origin.clone()); }
                receipts.issued.insert(id, origin);
            }
            let id = id.to_string();
            let (reply, projection) = if let Some(entry) = row {
                (json!({"ok":true, "id":id, "name":draft.name, "count":entry.games.len(), "appids":entry.games}),
                    json!({"id":id,"name":entry.name,"appids":entry.games}))
            } else {
                (json!({"ok":true, "id":id, "name":draft.name, "count":0, "appids":[], "deleted":true}), Value::Null)
            };
            // If transport dies after the durable write, do not roll back or
            // re-run it. Only this originating request may take this receipt.
            let _ = response.send(json!({"receipt":reply,"projection":projection}));
            Ok(())
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    impl NativeDraft {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(in super::super) fn request(&self) -> u64 { self.request }

        fn is_visible(&self, visible: &BTreeSet<u32>) -> bool {
            self.before.as_ref().is_none_or(|(_, row)| row.appids.is_subset(visible))
                && self.after.as_ref().is_none_or(|ids| ids.is_subset(visible))
        }
    }

    pub(in super::super) enum Change<'a> {
        Rename(&'a str),
        Member(u32, bool),
        Delete,
    }
    pub(in super::super) trait Local {
        fn rows(&self) -> Vec<(u64, ExistingCollection)>;
        fn create(&mut self, row: &ExistingCollection) -> Result<u64, ()>;
        fn change(&mut self, id: u64, edit: Change<'_>) -> Result<(), ()>;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(in super::super) fn local<R>(owner: u64, f: impl FnOnce(&mut dyn Local) -> Result<R, ()>) -> Result<R, ()> {
        use client::collections::local::{Edit, Shelf};
        struct Bound(u64, Shelf);
        impl Local for Bound {
            fn rows(&self) -> Vec<(u64, ExistingCollection)> {
                self.1.groups().iter().enumerate().map(|(i,g)| (self.1.id(i), ExistingCollection {
                    name: g.name.clone(), appids: g.games.clone(),
                })).collect()
            }
            fn create(&mut self, row: &ExistingCollection) -> Result<u64, ()> {
                self.1.apply(self.0, Edit::CreateMany(&row.name, row.appids.iter().copied().collect())).map_err(|_| ())?;
                let i = self.1.groups().iter().position(|g| g.name == row.name && g.games == row.appids).ok_or(())?;
                Ok(self.1.id(i))
            }
            fn change(&mut self, key: u64, change: Change<'_>) -> Result<(), ()> {
                let edit = match change {
                    Change::Rename(name) => Edit::Rename(key, name),
                    Change::Member(id, add) => Edit::Set(key, id, add),
                    Change::Delete => Edit::Delete(key),
                };
                self.1.apply(self.0, edit).map_err(|_| ())
            }
        }
        if owner == 0 { return Err(()); }
        f(&mut Bound(owner, Shelf::load(owner).map_err(|_| ())?))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    pub(in super::super) fn local<R>(_owner: u64, _f: impl FnOnce(&mut dyn Local) -> Result<R, ()>) -> Result<R, ()> {
        Err(())
    }

    /// Operation capabilities are minted only by a successful CreateMany
    /// here, never inferred from a name or a row returned by a plugin. The
    /// shelf survives closing this view; its destructive capability does not.
    #[derive(Default)]
    pub(in super::super) struct Receipts {
        owner: Option<u64>,
        view: Option<u64>,
        // Source only holds a Weak reference. Dropping the receipt book revokes
        // every staged delete, even if the renderer still holds its old token.
        proof: Arc<Proof>,
        pub(in super::super) issued: BTreeMap<u64, ExistingCollection>,
        // Keep exact replay a no-op even after an explicit rename/member edit.
        origins: BTreeMap<String, (u64, BTreeSet<u32>)>,
    }
    impl Receipts {
        fn check(&self, owner: u64) -> Result<(), ()> {
            if owner == 0 || self.owner.is_some_and(|old| old != owner)
                || self.view.is_some_and(|id| review_source(owner, "Tech Collections", id).is_none()) {
                Err(())
            } else { Ok(()) }
        }
        pub(in super::super) fn import(
            &mut self, owner: u64, visible: &BTreeSet<u32>, preview: &mut ManualPreview, store: &mut dyn Local,
        ) -> Result<usize, ()> {
            self.check(owner)?;
            if preview.owner() != owner || !is_plugin(preview.plugin()) || preview.is_cancelled() { return Err(()); }
            if preview.state() == PreviewState::Committed { return Ok(0); }
            // An unchanged-only batch is a successful native no-op, not an
            // implicit selection. Revalidate membership and uniqueness; never
            // grant a receipt for an existing collection.
            if preview.selected_count() == 0 && !preview.candidates().is_empty()
                && preview.candidates().iter().all(|c| c.duplicate == super::super::collection_preview::DuplicateStatus::Unchanged)
            {
                let rows = store.rows();
                for candidate in preview.candidates() {
                    let mut matching = rows.iter().filter(|(_,row)| normalize_collection_name(&row.name) == candidate.normalized_name);
                    if !candidate.appids.is_subset(visible) || matching.next().is_none_or(|(_,row)| row.appids != candidate.appids)
                        || matching.next().is_some() { return Err(()); }
                }
                return Ok(0);
            }
            if self.view != preview.native_view && (self.view.is_some() || !self.issued.is_empty()) { return Err(()); }
            if let Some(token) = preview.native_view {
                let source = review_source(owner, preview.plugin(), token).ok_or(())?;
                let mut proof = source.proof.lock().map_err(|_| ())?;
                if proof.upgrade().is_some_and(|p| !Arc::ptr_eq(&p, &self.proof)) { return Err(()); }
                *proof = Arc::downgrade(&self.proof);
                self.view = Some(token);
            }
            let mut staged = preview.clone();
            let plan = staged.commit_plan(owner, &[]).map_err(|_| ())?;
            if plan.owner != owner || plan.touches_steam_files || plan.target != ImportTarget::AuroraLocalOnly {
                return Err(());
            }
            let rows: BTreeMap<_, _> = store.rows().into_iter().collect();
            let mut existing = BTreeMap::new();
            for row in rows.values() {
                existing.entry(normalize_collection_name(&row.name)).and_modify(|v| *v = None).or_insert(Some(row));
            }
            let mut pending = Vec::new();
            let mut ids = BTreeSet::new();
            for item in plan.collections {
                if !ids.insert(item.id.clone()) || item.appids.is_empty() || !item.appids.is_subset(visible) {
                    return Err(());
                }
                if let Some((id, original)) = self.origins.get(&item.id) {
                    if &item.appids != original || rows.get(id).is_none() || rows.get(id) != self.issued.get(id) { return Err(()); }
                    continue;
                }
                let key = normalize_collection_name(&item.name);
                if let Some(old) = existing.get(&key) {
                    // Exact replay is a no-op; never adopt the existing stable ID.
                    if old.as_ref().is_none_or(|row| row.appids != item.appids) { return Err(()); }
                    continue;
                }
                pending.push((item.id, ExistingCollection { name: item.name, appids: item.appids }));
            }
            let mut created = 0;
            for (origin, row) in pending {
                let id = store.create(&row)?;
                self.owner = Some(owner);
                // Keep the stage-time mirror bounded. Unmirrored entries may
                // still be managed manually by the native receipt editor.
                if let Ok(mut proof) = self.proof.lock() && proof.len() < MAX_ROWS {
                    proof.insert(id, row.clone());
                }
                self.origins.insert(origin, (id, row.appids.clone()));
                self.issued.insert(id, row);
                created += 1;
            }
            *preview = staged;
            Ok(created)
        }
        pub(in super::super) fn change(
            &mut self, owner: u64, visible: &BTreeSet<u32>, key: u64, edit: Change<'_>, store: &mut dyn Local,
        ) -> Result<(), ()> {
            self.check(owner)?;
            let receipt = self.issued.get(&key).ok_or(())?;
            let rows = store.rows();
            let mut matching_id = rows.iter().filter(|(id, _)| *id == key);
            if self.owner != Some(owner) || !receipt.appids.is_subset(visible)
                || matching_id.next().map(|(_, row)| row) != Some(receipt) || matching_id.next().is_some()
            { return Err(()); }
            let mut next = receipt.clone();
            let delete = matches!(&edit, Change::Delete);
            match &edit {
                Change::Rename(name) => {
                    if title(name) != Some(*name) || name.chars().count() > 128
                        || name.split(|c: char| !c.is_ascii_digit()).any(|part| part == owner.to_string())
                        || rows.iter().any(|(id,row)| *id != key && normalize_collection_name(&row.name) == normalize_collection_name(name))
                    { return Err(()); }
                    next.name = (*name).to_owned();
                }
                Change::Member(id, add) => {
                    if !visible.contains(id) || *id == 0 { return Err(()); }
                    if *add { next.appids.insert(*id); } else { next.appids.remove(id); }
                }
                Change::Delete => {}
            }
            if !delete && next == *receipt { return Ok(()); }
            let mut proof = self.proof.lock().map_err(|_| ())?;
            store.change(key, edit)?;
            if delete {
                proof.remove(&key);
                self.issued.remove(&key);
                self.origins.retain(|_, (id, _)| *id != key);
            } else {
                if let Some(row) = proof.get_mut(&key) { *row = next.clone(); }
                self.issued.insert(key, next);
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use super::super::super::collection_preview::PreviewFilter;

        #[derive(Default)]
        struct Fixture {
            rows: BTreeMap<u64, ExistingCollection>,
            next: u64,
            writes: usize,
        }
        impl Local for Fixture {
            fn rows(&self) -> Vec<(u64, ExistingCollection)> {
                self.rows.iter().map(|(k,v)|(*k,v.clone())).collect()
            }
            fn create(&mut self,row:&ExistingCollection)->Result<u64,()> {
                self.next += 1;
                self.rows.insert(self.next,row.clone());
                self.writes += 1;
                Ok(self.next)
            }
            fn change(&mut self,key:u64,edit:Change<'_>)->Result<(),()> {
                let row=self.rows.get_mut(&key).ok_or(())?;
                match edit {
                    Change::Rename(n)=>row.name=n.into(),
                    Change::Member(id,true)=>{row.appids.insert(id);},
                    Change::Member(id,false)=>{row.appids.remove(&id);},
                    Change::Delete=>{self.rows.remove(&key);},
                }
                self.writes+=1;
                Ok(())
            }
        }
        fn input(name:&str, cat:&str, ids:&[u32])->CandidateInput {
            CandidateInput { name:name.into(),category:Some(cat.into()),appids:ids.to_vec() }
        }
        #[test]
        fn p08_disclosure_scopes_proposals_and_revokes_late_requests() {
            let args=json!({"name":"DX12","appids":[10,20]});
            let apps = json!([{"appid":10,"display_name":"Ten"},{"appid":20,"display_name":"Twenty"}]);
            let mut data=json!({"apps":apps.clone(),"collections":[]});
            assert!(Source::disclosed(718,719,"Tech Collections","1",&mut data).is_none());
            assert!(Source::disclosed(718,718,"Odin3 NPU Power","1",&mut data).is_none());
            let source=Source::disclosed(718,718,"Tech Collections","1",&mut data).unwrap();
            data["accountScope"]=json!("unrelated-scope");
            assert_eq!(stage(&data,"collection_sync_local",&args).unwrap()["ok"],false);
            assert_eq!(source.count(),0);
            data["accountScope"]=json!(source.scope);
            assert_eq!(stage(&data,"collection_sync_local",&args).unwrap()["saved"],false);
            assert_eq!(source.review_snapshot().unwrap().0,[input("DX12","Plugin",&[10,20])]);
            let mut other=json!({"apps":apps,"collections":[]});
            let other_source=Source::disclosed(719,719,"Tech Collections","1",&mut other).unwrap();
            other["accountScope"]=json!(source.scope);
            stage(&other,"collection_sync_local",&args);
            assert_eq!(other_source.count(),0);
            drop(source);
            assert_eq!(stage(&data,"collection_sync_local",&args).unwrap()["ok"],false);
        }

        #[test]
        fn dropping_one_renderer_lease_revokes_only_its_disclosure_even_if_ui_lives() {
            let (old, data) = disclosed_test(718);
            let (sibling, next) = disclosed_test(718);
            let mut old_lease = ViewLease::bind(&data, Some(718), "Tech Collections");
            let _next_lease = ViewLease::bind(&next, Some(718), "Tech Collections");
            let args = json!({"name":"One","appids":[10]});
            stage(&data, "collection_sync_local", &args);
            stage(&next, "collection_sync_local", &args);
            assert_eq!((old.count(), sibling.count()), (1, 1));
            old_lease.revoke();
            drop(old_lease);
            stage(&data, "collection_sync_local", &args);
            assert!(review_source(718, "Tech Collections", old.token).is_none());
            assert!(review_source(718, "Tech Collections", sibling.token).is_some());
            assert_eq!((old.count(), sibling.count()), (0, 1));
        }

        fn disclosed_test(owner: u64) -> (Arc<Source>, Value) {
            let mut data = json!({"apps":[{"appid":10,"display_name":"Ten"},{"appid":20,"display_name":"Twenty"},
                {"appid":30,"display_name":"Thirty"},{"appid":40,"display_name":"Forty"}], "collections":[]});
            let source = Source::disclosed(owner,owner,"Tech Collections","test",&mut data).unwrap();
            data["accountScope"] = json!(source.scope);
            (source,data)
        }
        fn review_test(source: &Source, store: &Fixture) -> ManualPreview {
            let rows = store.rows().into_iter().map(|(_,r)|r).collect::<Vec<_>>();
            ManualPreview::new(source.owner,Some(source.owner),"Tech Collections",&BTreeSet::from([10,20,30,40]),
                &rows,&source.proposals()).unwrap()
        }

        #[test]
        fn native_inbox_serializes_replacement_cancel_expiry_and_consumption() {
            let (source, data) = disclosed_test(718);
            let now = Instant::now();
            let request = |id| source.native_draft(&data, "collection_sync_local",
                &json!({"name":"One","appids":[10]}), id, 1, now).unwrap();
            let old = request(1);
            let newest = request(2);
            let mut gate = NativeGate::default();
            assert!(gate.stage(old.clone()).is_none(), "not bound to a live renderer");
            gate.bound = true;
            let mut old_rx = gate.stage(old.clone()).unwrap();
            let _rx = gate.stage(newest.clone()).unwrap();
            assert!(old_rx.try_recv().is_err());
            assert!(gate.consume(&old, now).is_none());
            let mut forged = newest.clone(); forged.owner = 719;
            assert!(gate.consume(&forged, now).is_none());
            forged = newest.clone(); forged.generation += 1;
            assert!(gate.consume(&forged, now).is_none());
            forged = newest.clone(); forged.view += 1;
            assert!(gate.consume(&forged, now).is_none());
            gate.clear(Some(1)); // delayed cancel for replaced request
            assert!(gate.owns(&newest, now));
            assert!(gate.consume(&newest, newest.until).is_none(), "deadline exclusive");
            assert!(gate.consume(&newest, now).is_some());
            assert!(gate.consume(&newest, now).is_none(), "click is single use");
            assert!(gate.stage(request(3)).is_none(), "receipt must drain first");
            gate.clear(Some(2));
            let expired = request(3);
            let _rx = gate.stage(expired.clone()).unwrap();
            gate.expire(expired.until);
            assert!(gate.consume(&expired, expired.until).is_none());
            let _rx = gate.stage(request(4)).unwrap();
            gate.clear(None); // native panel closes / context changed
            assert!(gate.consume(&request(4), now).is_none());
            let rx = gate.stage(request(5)).unwrap();
            drop(rx);
            assert!(gate.consume(&request(5), now).is_none());
        }

        #[test]
        fn native_drafts_reject_ambiguous_hidden_and_unissued_rows_and_allow_exact_clear() {
            let (source, mut data) = disclosed_test(718);
            data["collections"] = json!([{"id":"0","name":"Alpha Shelf","appids":[10,20]}]);
            let now = Instant::now();
            let draft = |info: &Value, method: &str, args: Value| source.native_draft(info, method, &args, 1, 1, now);
            let replace = draft(&data, "collection_sync_local", json!({"name":" ALPHA shelf ","appids":[20,30]})).unwrap();
            assert!(draft(&data, "collection_sync_local", json!({"name":"ALPHA   shelf","appids":[20,30]})).is_none(),
                "interior-space alias must not mutate a row the wire client cannot correlate");
            assert_eq!(replace.before.unwrap().0, 0); // migrated legacy stable ID
            assert_eq!(replace.after, Some(BTreeSet::from([20, 30])));
            let remove = draft(&data, "collection_remove_apps", json!({"name":"Alpha Shelf","appids":[20]})).unwrap();
            assert_eq!(remove.after, Some(BTreeSet::from([10])));
            assert!(!remove.is_visible(&BTreeSet::from([10])), "hidden original member must reject");
            assert_eq!(draft(&data, "collection_sync_local", json!({"name":"Alpha Shelf","appids":[]})).unwrap().after,
                Some(BTreeSet::new()));
            assert!(draft(&data, "collection_sync_local", json!({"name":"Other","appids":[]})).is_none());
            assert!(draft(&data, "collection_delete_local", json!({"name":"Alpha Shelf"})).is_none());
            assert!(draft(&data, "collection_sync_local", json!({"name":"Alpha Shelf","appids":[10,999]})).is_none());
            assert!(draft(&data, "collection_sync_local", json!({"name":"Alpha Shelf","appids":[10],"id":"0"})).is_none());
            data["collections"].as_array_mut().unwrap().push(json!({"id":"1","name":"Alpha   Shelf","appids":[10]}));
            assert!(draft(&data, "collection_sync_local", json!({"name":"Alpha Shelf","appids":[10]})).is_none());
        }

        #[test]
        fn native_binding_revokes_on_context_and_cannot_share_a_receipt_with_another_view() {
            let (source, data) = disclosed_test(718);
            let mut lease = ViewLease::bind(&data, Some(718), "Tech Collections");
            let args = json!({"name":"One","appids":[10]});
            assert!(lease.stage_native(&data, "collection_sync_local", &args, 1, 1, Some(719), Some("test")).is_none());
            assert!(lease.stage_native(&data, "collection_sync_local", &args, 1, 1, Some(718), Some("other")).is_none());
            let mut rx = lease.stage_native(&data, "collection_sync_local", &args, 1, 1, Some(718), Some("test")).unwrap();
            assert_eq!(lease.native_context_transition(|| Some(2)), Some(2));
            assert!(rx.try_recv().is_err());
            let mut store = Fixture::default();
            let mut book = Receipts::default();
            stage(&data, "collection_sync_local", &args);
            let mut preview = review_test(&source, &store);
            let key = preview.candidates()[0].id.clone();
            assert!(preview.toggle(&key));
            book.import(718, &BTreeSet::from([10,20,30,40]), &mut preview, &mut store).unwrap();
            let (_sibling_source, sibling) = disclosed_test(718);
            assert!(source.native_draft(&data, "collection_delete_local", &json!({"name":"One"}), 2, 2, Instant::now()).is_some());
            let sibling_lease = ViewLease::bind(&sibling, Some(718), "Tech Collections");
            assert!(sibling_lease.stage_native(&sibling, "collection_delete_local", &json!({"name":"One"}),
                2, 2, Some(718), Some("test")).is_none());
            lease.revoke();
            assert!(lease.stage_native(&data, "collection_sync_local", &args, 3, 2, Some(718), Some("test")).is_none());
        }

        #[test]
        fn p08_stage_then_review_create_replay_modify_remove_delete_never_auto_applies() {
            use super::super::super::collection_preview::DuplicateStatus::*;
            let (source, data) = disclosed_test(718);
            let name = "agy-test-Lab";
            let visible = BTreeSet::from([10,20,30,40]);
            let mut store = Fixture::default();
            let mut receipts = Receipts::default();
            let deny = json!({"ok":false,"saved":false,"requiresNativeReview":true});
            assert_eq!(stage(&data,"collection_sync_local",&json!({"name":name,"appids":[20,10,10]})),Some(deny.clone()));
            let mut first = review_test(&source,&store);
            assert_eq!(first.candidates()[0].duplicate,Unique);
            assert_eq!(store.writes,0);
            let id = first.candidates()[0].id.clone();
            assert!(first.toggle(&id));
            // Only this simulated native confirmation creates a row in the in-memory fixture.
            assert_eq!(receipts.import(718,&visible,&mut first,&mut store),Ok(1));
            assert_eq!(receipts.import(718,&visible,&mut first,&mut store),Ok(0));
            let original = store.rows.clone();
            // Even the same account's other native view cannot borrow a receipt.
            let (sibling, mut sibling_data) = disclosed_test(718);
            sibling_data["collections"] = json!([{"id":"1","name":name,"appids":[10,20]}]);
            assert_eq!(stage(&sibling_data,"collection_delete_local",&json!({"name":name})),Some(deny.clone()));
            assert_eq!(sibling.count(),0);
            for (method, args, status, expected, difference) in [
                ("collection_sync_local",json!({"name":"  AGY-TEST-lab ","appids":[10,20,10]}),Unchanged,vec![10,20],""),
                ("collection_sync_local",json!({"name":name,"appids":[20,30]}),ModifyMembers,vec![20,30],"[30]"),
                ("collection_remove_apps",json!({"name":name,"appids":[20,40]}),RemoveMembers,vec![10],"[20]"),
                ("collection_delete_local",json!({"name":name}),DeleteIssued,vec![],"[10, 20]"),
            ] {
                assert_eq!(stage(&data,method,&args),Some(deny.clone()));
                let mut review = review_test(&source,&store);
                let row = &review.candidates()[0];
                assert_eq!(row.duplicate,status);
                assert_eq!(row.appids,expected.into_iter().collect());
                assert!(row.name.contains(difference));
                let id = row.id.clone();
                assert!(!review.toggle(&id));
                let result = receipts.import(718,&visible,&mut review,&mut store);
                if status == Unchanged { assert_eq!(result,Ok(0)); } else { assert!(result.is_err()); }
                assert_eq!(store.rows,original);
                assert_eq!(store.writes,1);
            }
            // A stale actual shelf snapshot is not described as a valid delete.
            let mut stale = Fixture::default();
            stale.rows = original.clone();
            stale.rows.values_mut().next().unwrap().appids.insert(40);
            assert!(review_test(&source,&stale).candidates().is_empty());
            drop(receipts);
            assert!(review_test(&source,&store).candidates().is_empty());
        }

        #[test]
        fn p08_stage_refuses_unissued_delete_foreign_view_spoofed_owner_and_private_members() {
            use super::super::super::collection_preview::DuplicateStatus;
            let (source, mut data) = disclosed_test(718);
            let (other, other_data) = disclosed_test(719);
            let name = "agy-test-not-a-receipt";
            data["collections"] = json!([{"id":"90","name":name,"appids":[10,20]}]);
            let args = json!({"name":name});
            let denied = json!({"ok":false,"saved":false,"requiresNativeReview":true});
            assert_eq!(stage(&data,"collection_delete_local",&args),Some(denied.clone()));
            assert_eq!(source.count(),0);
            let mut wrong_scope = data.clone();
            wrong_scope["accountScope"] = other_data["accountScope"].clone();
            assert_eq!(stage(&wrong_scope,"collection_remove_apps",&json!({"name":name,"appids":[10]})),Some(denied.clone()));
            assert_eq!(stage(&data,"collection_remove_apps",&json!({"name":name,"appids":[10],"owner":719})),Some(denied.clone()));
            assert_eq!(stage(&data,"collection_remove_apps",&json!({"name":name,"appids":[999]})),Some(denied.clone()));
            assert_eq!(source.count(),0);
            assert!(ManualPreview::new(719,Some(719),"Tech Collections",&BTreeSet::new(),&[],&source.proposals()).is_none());
            assert_eq!(other.count(),0);
            let mut store = Fixture::default();
            store.rows.insert(90,ExistingCollection{name:name.into(),appids:BTreeSet::from([10,20])});
            assert_eq!(stage(&data,"collection_remove_apps",&json!({"name":name,"appids":[10]})),Some(denied));
            let review = review_test(&source,&store);
            assert_eq!(review.candidates()[0].duplicate,DuplicateStatus::RemoveMembers);
            assert_eq!(store.writes,0);
        }

        #[test]
        fn p08_new_plugin_suggestion_requires_complete_visible_membership() {
            let (source, mut data) = disclosed_test(718);
            data["apps"] = json!([
                {"appid":10,"display_name":"Ten"},
                {"appid":20,"display_name":"Twenty"},
                {"appid":30,"display_name":"Thirty","hidden":true},
                {"appid":40,"display_name":"Forty","private":true},
                {"appid":50,"display_name":""}
            ]);
            let proposal = |ids: &[u32]| json!({"name":"Fixture shelf","appids":ids});
            let denied = json!({"ok":false,"saved":false,"requiresNativeReview":true});
            for missing in [30, 40, 50, 60] {
                assert_eq!(stage(&data, "collection_sync_local", &proposal(&[10, missing])), Some(denied.clone()));
                assert_eq!(source.count(), 0);
            }
            assert_eq!(stage(&data, "collection_sync_local", &proposal(&[20, 10, 10])), Some(denied));
            let carrier = source.proposals();
            let preview = ManualPreview::new(718, Some(718), "Tech Collections", &BTreeSet::from([10, 20]),
                &[], &carrier).unwrap();
            assert_eq!(preview.candidates().len(), 1);
            assert_eq!(preview.candidates()[0].appids, BTreeSet::from([10, 20]));
            assert_eq!(preview.selected_count(), 0);
            let refreshed = ManualPreview::new(718, Some(718), "Tech Collections", &BTreeSet::from([10]),
                &[], &carrier).unwrap();
            assert!(refreshed.candidates().is_empty());
        }

        #[test]
        fn p08_filtered_manual_import_is_idempotent_and_cannot_adopt_an_existing_shelf() {
            let visible=BTreeSet::from([10,20,30]);
            let inputs=[input("DX12","API",&[10,20,999]),input("Other","Runtime",&[30])];
            let preview=|| ManualPreview::new(718,Some(718),"Tech Collections",&visible,&[],&inputs).unwrap();
            let mut view=preview();
            view.set_filter(PreviewFilter {query:"dx".into(),category:Some("api".into()),min_games:2,hide_duplicates:true});
            assert_eq!(view.summary().visible_candidates,1);
            assert_eq!(view.selected_count(),0);
            let key=view.filtered_candidates()[0].id.clone();
            let mut receipts=Receipts::default();
            let mut shelf=Fixture::default();
            assert!(receipts.import(718,&visible,&mut view,&mut shelf).is_err());
            assert!(view.toggle(&key));
            assert!(receipts.import(719,&visible,&mut view,&mut shelf).is_err());
            assert!(receipts.import(718,&BTreeSet::from([10]),&mut view,&mut shelf).is_err());
            assert_eq!(shelf.writes,0);
            assert_eq!(receipts.import(718,&visible,&mut view,&mut shelf),Ok(1));
            let id=*receipts.issued.keys().next().unwrap();
            assert_eq!(shelf.rows[&id].appids,BTreeSet::from([10,20]));
            assert_eq!(receipts.import(718,&visible,&mut view,&mut shelf),Ok(0));
            let mut replay=preview();
            assert!(replay.toggle(&key));
            let mut another_view=Receipts::default();
            assert_eq!(another_view.import(718,&visible,&mut replay,&mut shelf),Ok(0));
            assert!(another_view.issued.is_empty());
            assert!(another_view.change(718,&visible,id,Change::Delete,&mut shelf).is_err());
            assert_eq!(shelf.writes,1);
        }

        #[test]
        fn installation_facets_are_owned_bounded_and_unknown_stays_unknown() {
            let mut info = json!({"apps":[{"appid":10,"installed":true},{"appid":20,"installed":false},
                {"appid":30,"private":true,"installed":true}]});
            let source = Source::disclosed(718,718,"Tech Collections","fixture",&mut info).unwrap();
            assert_eq!(source.installed_for(&BTreeSet::from([10,20])), Some(BTreeSet::from([10])));
            assert_eq!(source.installed_for(&BTreeSet::from([10,30])), None);
            assert!(disclosed_installation(&json!({"apps":[{"appid":10}]})).is_none());
            assert!(disclosed_installation(&json!({"apps":[{"appid":10,"installed":true},{"appid":10,"installed":false}]})).is_none());
        }

        #[test]
        fn deleting_test_collection_cannot_adopt_a_manual_normalized_name_twin() {
            let visible = BTreeSet::from([10,20]);
            let mut shelf = Fixture::default();
            let mut view = ManualPreview::new(718,Some(718),"Tech Collections",&visible,&[],
                &[input("Test Shelf","API",&[10])]).unwrap();
            let candidate = view.candidates()[0].id.clone();
            view.toggle(&candidate);
            let mut receipts = Receipts::default();
            assert_eq!(receipts.import(718,&visible,&mut view,&mut shelf),Ok(1));
            let key = *receipts.issued.keys().next().unwrap();
            let manual = shelf.create(&ExistingCollection{name:"TEST   shelf".into(),appids:BTreeSet::from([20])}).unwrap();
            let before = shelf.rows[&manual].clone();
            assert!(receipts.change(718,&visible,manual,Change::Delete,&mut shelf).is_err());
            receipts.change(718,&visible,key,Change::Delete,&mut shelf).unwrap();
            assert_eq!(shelf.rows.get(&manual), Some(&before));
            assert!(!shelf.rows.contains_key(&key));
        }

        #[test]
        fn p08_edit_members_rename_and_delete_only_exact_local_test_receipts() {
            let visible=BTreeSet::from([10,20,30]);
            let mut shelf=Fixture::default();
            let ordinary=shelf.create(&ExistingCollection { name:"User shelf".into(),appids:BTreeSet::from([30]) }).unwrap();
            let mut view=ManualPreview::new(718,Some(718),"Tech Collections",&visible,&[],
                &[input("Test","API",&[10])]).unwrap();
            let candidate=view.candidates()[0].id.clone();
            assert!(view.toggle(&candidate));
            let mut receipts=Receipts::default();
            assert_eq!(receipts.import(718,&visible,&mut view,&mut shelf),Ok(1));
            let id=*receipts.issued.keys().next().unwrap();
            assert!(receipts.change(718,&visible,ordinary,Change::Delete,&mut shelf).is_err());
            assert!(receipts.change(719,&visible,id,Change::Delete,&mut shelf).is_err());
            assert!(receipts.change(718,&visible,id,Change::Member(999,true),&mut shelf).is_err());
            assert!(receipts.change(718,&visible,id,Change::Rename("User shelf"),&mut shelf).is_err());
            receipts.change(718,&visible,id,Change::Member(20,true),&mut shelf).unwrap();
            receipts.change(718,&visible,id,Change::Member(10,false),&mut shelf).unwrap();
            receipts.change(718,&visible,id,Change::Rename("Updated test"),&mut shelf).unwrap();
            assert_eq!(shelf.rows[&id],ExistingCollection {name:"Updated test".into(),appids:BTreeSet::from([20])});
            let mut same_input=ManualPreview::new(718,Some(718),"Tech Collections",&visible,&[],
                &[input("Test","API",&[10])]).unwrap();
            same_input.toggle(&candidate);
            assert_eq!(receipts.import(718,&visible,&mut same_input,&mut shelf),Ok(0));
            assert_eq!(shelf.rows[&id].name,"Updated test");
            shelf.rows.get_mut(&id).unwrap().name="External change".into();
            assert!(receipts.change(718,&visible,id,Change::Delete,&mut shelf).is_err());
            shelf.rows.get_mut(&id).unwrap().name="Updated test".into();
            receipts.change(718,&visible,id,Change::Delete,&mut shelf).unwrap();
            assert!(!shelf.rows.contains_key(&id));
            assert_eq!(shelf.rows[&ordinary].name,"User shelf");
        }
    }

}

/// Find only the exact registered name. Aurora's @native and @proton
/// placeholders, default selections, paths and removed tools are not pins.
fn find_tool<'a>(tools: Option<&'a Value>, name: &str) -> Option<&'a str> {
    let rows = tools?.as_array()?;
    if rows.len() > MAX_TOOLS {
        return None;
    }
    rows.iter().find_map(|row| {
        let key = row["strToolName"].as_str()?;
        if key.eq_ignore_ascii_case(name) && tool(key, row["strDisplayName"].as_str()?).is_some() {
            Some(key)
        } else {
            None
        }
    })
}

fn pin<'a>(row: &Value, pins: &BTreeMap<u32, String>, tools: &'a Value) -> Option<&'a str> {
    if row.get("compat_tool").is_some() || !matches!(row.get("app_type").and_then(app_id), Some(GAME | DEMO)) {
        return None;
    }
    let id = app_id(row.get("appid")?)?;
    find_tool(Some(tools), pins.get(&id)?)
}

#[derive(Default)]
struct Bytes(usize);
impl Write for Bytes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn add_tools(snapshot: &mut Value, tools: Value, pins: &BTreeMap<u32, String>, limit: usize) {
    // Bound compact JSON including additions without copying the library.
    let mut bytes = Bytes::default();
    if !snapshot.is_object()
        || snapshot.get(TOOLS).is_some()
        || serde_json::to_writer(&mut bytes, &*snapshot).is_err()
        || serde_json::to_writer(&mut bytes, &tools).is_err()
    {
        return;
    }
    let total = bytes.0.saturating_add(br#","compatTools":"#.len());
    if total > limit {
        return;
    }
    let cost = |row: &Value| pin(row, pins, &tools).map_or(0, |s| br#","compat_tool":"""#.len() + s.len());
    let extra = snapshot["apps"].as_array().into_iter().flatten().map(cost).sum::<usize>() + cost(&snapshot["game"]);
    if extra <= limit - total {
        let apply = |row: &mut Value| {
            if let Some(name) = pin(row, pins, &tools) {
                row["compat_tool"] = json!(name);
            }
        };
        if let Some(game) = snapshot.get_mut("game") {
            apply(game);
        }
        if let Some(apps) = snapshot.get_mut("apps").and_then(Value::as_array_mut) {
            for row in apps {
                apply(row);
            }
        }
    }
    snapshot[TOOLS] = tools;
}

fn has_steam_root() -> bool {
    local::find_steam_root().is_some_and(|root| root.join("steamapps").is_dir())
}

fn eligible(snapshot: &Value) -> bool {
    snapshot.is_object()
        && snapshot["syntheticOnly"] != true
        && snapshot.get(TOOLS).is_none()
        && (snapshot["readOnly"] == true
            || snapshot["apps"].is_array()
            || snapshot["game"].is_object())
}

fn extend_with(
    snapshot: &mut Value,
    verified_root: bool,
    builds: impl IntoIterator<Item = (String, String)>,
    pins: &BTreeMap<u32, String>,
    limit: usize,
) {
    if !eligible(snapshot) {
        return;
    }
    if let Some(tools) = registered(builds, verified_root) {
        add_tools(snapshot, tools, pins, limit);
    }
}

/// Validation/execution error for host-owned Decky service actions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServiceError {
    InvalidArgs,
    ForbiddenTarget,
    Unavailable,
    Timeout,
    Network,
    ResponseTooLarge,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FetchNoCorsRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FetchNoCorsResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub body_base64: bool,
}

/// Self-contained RFC 4648 standard Base64 encoder (zero extra crate dependencies).
pub(super) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Self-contained RFC 4648 standard Base64 decoder (zero extra crate dependencies)
/// with strict alphabet/padding validation and bounded decoded byte cap.
pub(super) fn decode_base64(input: &str, max_decoded_bytes: usize) -> Result<Vec<u8>, ServiceError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(ServiceError::InvalidArgs);
    }
    let padding = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let expected_len = (bytes.len() / 4) * 3 - padding;
    if expected_len > max_decoded_bytes {
        return Err(ServiceError::InvalidArgs);
    }
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(expected_len);
    let total_chunks = bytes.len() / 4;
    for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == total_chunks;
        let a = val(chunk[0]).ok_or(ServiceError::InvalidArgs)?;
        let b = val(chunk[1]).ok_or(ServiceError::InvalidArgs)?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' || (b & 0x0f) != 0 {
                return Err(ServiceError::InvalidArgs);
            }
            out.push((a << 2) | (b >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(ServiceError::InvalidArgs);
            }
            let c = val(chunk[2]).ok_or(ServiceError::InvalidArgs)?;
            if (c & 0x03) != 0 {
                return Err(ServiceError::InvalidArgs);
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = val(chunk[2]).ok_or(ServiceError::InvalidArgs)?;
            let d = val(chunk[3]).ok_or(ServiceError::InvalidArgs)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

/// Maximum decoded custom artwork payload size (8 MiB).
pub(super) const MAX_CUSTOM_ARTWORK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CustomArtworkRequest {
    pub appid: u32,
    pub asset_type: u8,
    pub slot: &'static str,
    pub ext: &'static str,
    pub bytes: Vec<u8>,
}

pub(super) fn artwork_slot_name(asset_type: u8) -> Option<&'static str> {
    match asset_type {
        0 => Some("capsule"),
        1 => Some("hero"),
        2 => Some("logo"),
        3 => Some("icon"),
        4 => Some("wide"),
        _ => None,
    }
}

pub(super) fn detect_artwork_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        return Some("jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

pub(super) fn parse_set_custom_artwork_args(args: &Value) -> Result<CustomArtworkRequest, ServiceError> {
    let obj = args.as_object().ok_or(ServiceError::InvalidArgs)?;
    let appid = obj
        .get("appid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&id| id > 0)
        .ok_or(ServiceError::InvalidArgs)?;
    let asset_type = obj
        .get("asset_type")
        .or_else(|| obj.get("assetType"))
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(0);
    let slot = artwork_slot_name(asset_type).ok_or(ServiceError::InvalidArgs)?;
    let raw_data = obj
        .get("data")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ServiceError::InvalidArgs)?;
    let b64_payload = if let Some(rest) = raw_data.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',').ok_or(ServiceError::InvalidArgs)?;
        if !meta.to_ascii_lowercase().ends_with(";base64") {
            return Err(ServiceError::InvalidArgs);
        }
        payload
    } else {
        raw_data
    };
    let bytes = decode_base64(b64_payload, MAX_CUSTOM_ARTWORK_BYTES)?;
    let ext = detect_artwork_ext(&bytes).ok_or(ServiceError::InvalidArgs)?;
    Ok(CustomArtworkRequest {
        appid,
        asset_type,
        slot,
        ext,
        bytes,
    })
}

pub(super) fn parse_clear_custom_artwork_args(args: &Value) -> Result<(u32, u8, &'static str), ServiceError> {
    let obj = args.as_object().ok_or(ServiceError::InvalidArgs)?;
    let appid = obj
        .get("appid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&id| id > 0)
        .ok_or(ServiceError::InvalidArgs)?;
    let asset_type = obj
        .get("asset_type")
        .or_else(|| obj.get("assetType"))
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(0);
    let slot = artwork_slot_name(asset_type).ok_or(ServiceError::InvalidArgs)?;
    Ok((appid, asset_type, slot))
}

/// Strictly Aurora-local custom artwork root (`$XDG_DATA_HOME/aurora/custom-art`).
/// NEVER writes to Steam `userdata/*/config/grid/` or any Steam VDF.
pub(super) fn custom_artwork_root() -> Option<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(xdg).join("aurora").join("custom-art"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(
            std::path::PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("aurora")
                .join("custom-art"),
        );
    }
    if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(local_app).join("aurora").join("custom-art"));
    }
    None
}

fn ensure_non_symlink_dir(path: &std::path::Path) -> Result<(), ServiceError> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ServiceError::ForbiddenTarget);
        }
        return Ok(());
    }
    std::fs::create_dir_all(path).map_err(|_| ServiceError::Unavailable)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| ServiceError::Unavailable)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ServiceError::ForbiddenTarget);
    }
    Ok(())
}

pub(super) fn save_custom_artwork_at(
    base_dir: &std::path::Path,
    req: &CustomArtworkRequest,
) -> Result<std::path::PathBuf, ServiceError> {
    if req.appid == 0 || req.bytes.is_empty() || req.bytes.len() > MAX_CUSTOM_ARTWORK_BYTES {
        return Err(ServiceError::InvalidArgs);
    }
    let detected = detect_artwork_ext(&req.bytes).ok_or(ServiceError::InvalidArgs)?;
    let slot = artwork_slot_name(req.asset_type).ok_or(ServiceError::InvalidArgs)?;
    ensure_non_symlink_dir(base_dir)?;
    let app_dir = base_dir.join(req.appid.to_string());
    ensure_non_symlink_dir(&app_dir)?;
    let target = app_dir.join(format!("{slot}.{detected}"));
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(ServiceError::ForbiddenTarget);
    }
    let tmp = app_dir.join(format!(".{slot}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    #[cfg(target_os = "linux")]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600)
            .open(&tmp)
            .map_err(|_| ServiceError::Unavailable)?
    };
    #[cfg(not(target_os = "linux"))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|_| ServiceError::Unavailable)?;
    use std::io::Write;
    if file.write_all(&req.bytes).is_err() || file.sync_all().is_err() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(ServiceError::Unavailable);
    }
    drop(file);
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(ServiceError::Unavailable);
    }
    for old_ext in ["png", "jpg", "webp"] {
        if old_ext != detected {
            let stale = app_dir.join(format!("{slot}.{old_ext}"));
            if let Ok(meta) = std::fs::symlink_metadata(&stale)
                && !meta.file_type().is_symlink()
                && meta.is_file()
            {
                let _ = std::fs::remove_file(&stale);
            }
        }
    }
    Ok(target)
}

pub(super) fn save_custom_artwork(req: &CustomArtworkRequest) -> Result<String, ServiceError> {
    let root = custom_artwork_root().ok_or(ServiceError::Unavailable)?;
    let path = save_custom_artwork_at(&root, req)?;
    Ok(path.to_string_lossy().into_owned())
}

pub(super) fn clear_custom_artwork_at(
    base_dir: &std::path::Path,
    appid: u32,
    asset_type: u8,
) -> Result<bool, ServiceError> {
    if appid == 0 {
        return Err(ServiceError::InvalidArgs);
    }
    let slot = artwork_slot_name(asset_type).ok_or(ServiceError::InvalidArgs)?;
    let app_dir = base_dir.join(appid.to_string());
    let Ok(dir_meta) = std::fs::symlink_metadata(&app_dir) else {
        return Ok(false);
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(ServiceError::ForbiddenTarget);
    }
    let mut removed = false;
    for ext in ["png", "jpg", "webp"] {
        let path = app_dir.join(format!("{slot}.{ext}"));
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err(ServiceError::ForbiddenTarget);
            }
            if meta.is_file() && std::fs::remove_file(&path).is_ok() {
                removed = true;
            }
        }
    }
    Ok(removed)
}

pub(super) fn clear_custom_artwork(appid: u32, asset_type: u8) -> Result<bool, ServiceError> {
    let root = custom_artwork_root().ok_or(ServiceError::Unavailable)?;
    clear_custom_artwork_at(&root, appid, asset_type)
}

/// Prune stale members from an Aurora-local collection so `Save()` after
/// `RemoveApps()` persists exact membership in `collections.json` (NEVER `sharedconfig.vdf`).
pub(super) fn prune_local_collection_members(
    owner: u64,
    name: &str,
    keep_appids: &[u32],
) -> Result<usize, ServiceError> {
    use client::collections::local::{Edit, Shelf};
    if owner == 0 || name.trim().is_empty() {
        return Err(ServiceError::InvalidArgs);
    }
    let mut shelf = Shelf::load(owner).map_err(|_| ServiceError::Unavailable)?;
    let wanted = name.trim().to_lowercase();
    let Some(idx) = shelf
        .groups()
        .iter()
        .position(|g| g.name.to_lowercase() == wanted)
    else {
        return Ok(0);
    };
    let key = shelf.id(idx);
    let to_remove: Vec<u32> = shelf.groups()[idx]
        .games
        .iter()
        .copied()
        .filter(|id| !keep_appids.contains(id))
        .collect();
    for appid in to_remove {
        shelf
            .apply(owner, Edit::Set(key, appid, false))
            .map_err(|_| ServiceError::Unavailable)?;
    }
    let remaining = shelf
        .groups()
        .iter()
        .enumerate()
        .find(|(i, _)| shelf.id(*i) == key)
        .map_or(0, |(_, g)| g.games.len());
    Ok(remaining)
}

/// Remove explicit `appids` from an Aurora-local collection (`collections.json` only,
/// NEVER `sharedconfig.vdf`).
pub(super) fn remove_apps_from_local_collection(
    owner: u64,
    name: &str,
    remove_appids: &[u32],
) -> Result<(String, usize), ServiceError> {
    use client::collections::local::{Edit, Shelf};
    if owner == 0 || name.trim().is_empty() {
        return Err(ServiceError::InvalidArgs);
    }
    let mut shelf = Shelf::load(owner).map_err(|_| ServiceError::Unavailable)?;
    let wanted = name.trim().to_lowercase();
    let Some(idx) = shelf
        .groups()
        .iter()
        .position(|g| g.name.to_lowercase() == wanted)
    else {
        return Err(ServiceError::InvalidArgs);
    };
    let key = shelf.id(idx);
    for &appid in remove_appids {
        if appid > 0 {
            shelf
                .apply(owner, Edit::Set(key, appid, false))
                .map_err(|_| ServiceError::Unavailable)?;
        }
    }
    let remaining = shelf
        .groups()
        .iter()
        .enumerate()
        .find(|(i, _)| shelf.id(*i) == key)
        .map_or(0, |(_, g)| g.games.len());
    Ok((key.to_string(), remaining))
}

/// Delete an Aurora-local collection (`collections.json` only, NEVER `sharedconfig.vdf`).
pub(super) fn delete_local_collection(owner: u64, name: &str) -> Result<bool, ServiceError> {
    use client::collections::local::{Edit, Shelf};
    if owner == 0 || name.trim().is_empty() {
        return Err(ServiceError::InvalidArgs);
    }
    let mut shelf = Shelf::load(owner).map_err(|_| ServiceError::Unavailable)?;
    let wanted = name.trim().to_lowercase();
    let Some(idx) = shelf
        .groups()
        .iter()
        .position(|g| g.name.to_lowercase() == wanted)
    else {
        return Ok(false);
    };
    let key = shelf.id(idx);
    shelf
        .apply(owner, Edit::Delete(key))
        .map_err(|_| ServiceError::Unavailable)?;
    Ok(true)
}

fn is_binary_content_type(headers: &BTreeMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| {
            let mime = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            mime.starts_with("image/")
                || mime.starts_with("audio/")
                || mime.starts_with("video/")
                || mime.starts_with("font/")
                || matches!(
                    mime.as_str(),
                    "application/octet-stream"
                        | "application/zip"
                        | "application/gzip"
                        | "application/pdf"
                        | "application/wasm"
                )
        })
        .unwrap_or(false)
}

pub(super) fn encode_fetch_body(headers: &BTreeMap<String, String>, bytes: &[u8]) -> (String, bool) {
    if is_binary_content_type(headers) {
        return (encode_base64(bytes), true);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), false),
        Err(_) => (encode_base64(bytes), true),
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FilePickerRequest {
    pub selection_type: u8, // 0 = File, 1 = Folder
    pub start_path: String,
    pub include_files: bool,
    pub include_folders: bool,
    pub valid_file_extensions: Vec<String>,
    pub file_regex: Option<String>,
    pub default_hidden: bool,
    pub allow_all_files: bool,
    pub max_depth: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoopbackFetchRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeckyBackendRequest {
    pub route: String,
    pub args: Vec<serde_json::Value>,
    pub requires_confirmation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CollectionSyncRequest {
    pub name: String,
    pub appids: Vec<u32>,
}

/// Validated, Aurora-local host service actions for `SteamClient.Apps.*`,
/// `Router.Navigate`, `fetchNoCors`, `openFilePicker`, loopback HTTP/streams,
/// allowlisted `DeckyBackend.call`, and Aurora-local collection sync.
///
/// Safety invariant: `SetCompatTool`, `SetResolutionOverride`,
/// `SetLaunchOptions`, and `CollectionSyncLocal` target ONLY Aurora-local
/// storage and NEVER mutate Steam VDF files (`localconfig.vdf`, `config.vdf`,
/// `shortcuts.vdf`, `sharedconfig.vdf`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HostServiceAction {
    SetCompatTool { appid: u32, tool_name: String },
    SetResolutionOverride { appid: u32, resolution: Option<String> },
    SetLaunchOptions { appid: u32, options: String },
    RunGame { appid: u32 },
    NavigateApp { appid: u32 },
    NavigateExternalUrl { url: String },
    OpenFilePicker(FilePickerRequest),
    FetchNoCors(FetchNoCorsRequest),
    LoopbackFetch(LoopbackFetchRequest),
    LoopbackStreamOpen { stream_id: u64, request: LoopbackFetchRequest },
    LoopbackStreamClose { stream_id: u64 },
    DeckyBackendCall(DeckyBackendRequest),
    CollectionSyncLocal(CollectionSyncRequest),
}

#[allow(dead_code)]
fn validate_http_url(raw: &str, block_loader_port: bool) -> Result<String, ServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.chars().any(char::is_control) {
        return Err(ServiceError::InvalidArgs);
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or(ServiceError::ForbiddenTarget)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(ServiceError::ForbiddenTarget);
    }
    if block_loader_port {
        let lower = authority.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "127.0.0.1:1337" | "localhost:1337" | "[::1]:1337" | "0.0.0.0:1337"
        ) {
            return Err(ServiceError::ForbiddenTarget);
        }
    }
    Ok(trimmed.to_owned())
}

fn path_within_prefix(path: &str, prefix: &str) -> bool {
    let base = prefix.trim_end_matches('/');
    !base.is_empty()
        && (path == base
            || (path.starts_with(base) && path.as_bytes().get(base.len()) == Some(&b'/')))
}

fn contains_forbidden_steam_config_segment(normalized_lower: &str) -> bool {
    for segment in ["/.local/share/steam/config", "/.steam/steam/config"] {
        if let Some(idx) = normalized_lower.find(segment) {
            let after = idx + segment.len();
            if after == normalized_lower.len() || normalized_lower.as_bytes().get(after) == Some(&b'/') {
                return true;
            }
        }
    }
    normalized_lower.ends_with(".vdf")
}

fn default_picker_home() -> String {
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if trimmed.starts_with('/')
            && trimmed.len() <= MAX_PATH_BYTES
            && !trimmed.chars().any(char::is_control)
            && !trimmed.contains("..")
        {
            return trimmed.to_owned();
        }
    }
    "/home".to_owned()
}

#[allow(dead_code)]
fn validate_picker_path(raw: &str) -> Result<String, ServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PATH_BYTES
        || trimmed.chars().any(char::is_control)
        || trimmed.contains("..")
    {
        return Err(ServiceError::InvalidArgs);
    }
    if HostSafetyPolicy::is_forbidden_write_path(trimmed) {
        return Err(ServiceError::ForbiddenTarget);
    }
    let normalized_lower = trimmed.replace('\\', "/").to_ascii_lowercase();
    for blocked in ["/run/vela-npu/power", "/proc", "/sys", "/dev", "/etc"] {
        if path_within_prefix(&normalized_lower, blocked) {
            return Err(ServiceError::ForbiddenTarget);
        }
    }
    if contains_forbidden_steam_config_segment(&normalized_lower) {
        return Err(ServiceError::ForbiddenTarget);
    }
    let within_home_root = path_within_prefix(&normalized_lower, "/home");
    let within_env_home = std::env::var("HOME").ok().is_some_and(|home| {
        let h = home.trim().replace('\\', "/").to_ascii_lowercase();
        h.starts_with('/') && path_within_prefix(&normalized_lower, &h)
    });
    let within_removable_media = path_within_prefix(&normalized_lower, "/run/media")
        || path_within_prefix(&normalized_lower, "/mnt");
    if !within_home_root && !within_env_home && !within_removable_media {
        return Err(ServiceError::ForbiddenTarget);
    }
    Ok(trimmed.to_owned())
}

fn parse_optional_bool(
    obj: &serde_json::Map<String, Value>,
    snake: &str,
    camel: &str,
    default: bool,
) -> Result<bool, ServiceError> {
    match obj.get(snake).or_else(|| obj.get(camel)) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(ServiceError::InvalidArgs),
    }
}

fn parse_http_method_headers_body(
    obj: &serde_json::Map<String, Value>,
) -> Result<(String, Vec<(String, String)>, Option<String>), ServiceError> {
    let method = match obj.get("method") {
        None | Some(Value::Null) => "GET".to_owned(),
        Some(Value::String(s)) => s.trim().to_ascii_uppercase(),
        _ => return Err(ServiceError::InvalidArgs),
    };
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(ServiceError::InvalidArgs);
    }
    let mut headers = Vec::new();
    let mut header_bytes = 0usize;
    let mut push_header = |k: &str, v: &str| -> Result<(), ServiceError> {
        if headers.len() >= MAX_FETCH_HEADERS
            || k.is_empty()
            || k.chars().any(|c| c.is_control() || c == ':')
            || v.chars().any(char::is_control)
        {
            return Err(ServiceError::InvalidArgs);
        }
        header_bytes = header_bytes.saturating_add(k.len()).saturating_add(v.len());
        if header_bytes > MAX_FETCH_HEADER_BYTES {
            return Err(ServiceError::InvalidArgs);
        }
        headers.push((k.to_owned(), v.to_owned()));
        Ok(())
    };
    match obj.get("headers") {
        None | Some(Value::Null) => {}
        Some(Value::Object(hdrs)) => {
            if hdrs.len() > MAX_FETCH_HEADERS {
                return Err(ServiceError::InvalidArgs);
            }
            for (k, v) in hdrs {
                let val = v.as_str().ok_or(ServiceError::InvalidArgs)?;
                push_header(k, val)?;
            }
        }
        Some(Value::Array(pairs)) => {
            if pairs.len() > MAX_FETCH_HEADERS {
                return Err(ServiceError::InvalidArgs);
            }
            for pair in pairs {
                let arr = pair.as_array().ok_or(ServiceError::InvalidArgs)?;
                if arr.len() != 2 {
                    return Err(ServiceError::InvalidArgs);
                }
                let k = arr[0].as_str().ok_or(ServiceError::InvalidArgs)?;
                let v = arr[1].as_str().ok_or(ServiceError::InvalidArgs)?;
                push_header(k, v)?;
            }
        }
        _ => return Err(ServiceError::InvalidArgs),
    }
    let body = match obj.get("body") {
        Some(Value::String(s)) if s.len() <= MAX_FETCH_BODY_BYTES => Some(s.clone()),
        Some(Value::Null) | None => None,
        _ => return Err(ServiceError::InvalidArgs),
    };
    Ok((method, headers, body))
}

fn parse_stream_id(obj: &serde_json::Map<String, Value>) -> Result<u64, ServiceError> {
    let id = obj
        .get("stream_id")
        .or_else(|| obj.get("streamId"))
        .and_then(Value::as_u64)
        .ok_or(ServiceError::InvalidArgs)?;
    if id == 0 || id > MAX_STREAM_ID {
        return Err(ServiceError::InvalidArgs);
    }
    Ok(id)
}

fn parse_loopback_request(obj: &serde_json::Map<String, Value>) -> Result<LoopbackFetchRequest, ServiceError> {
    let raw_url = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
    let target = parse_loopback_target(raw_url).map_err(|err| match err {
        LoopbackVerifyError::ForbiddenPort | LoopbackVerifyError::NonLoopbackHost => ServiceError::ForbiddenTarget,
        _ => ServiceError::InvalidArgs,
    })?;
    if target.scheme != LoopbackScheme::Http {
        return Err(ServiceError::ForbiddenTarget);
    }
    let (method, headers, body) = parse_http_method_headers_body(obj)?;
    Ok(LoopbackFetchRequest {
        url: raw_url.trim().to_owned(),
        method,
        headers,
        body,
    })
}

fn parse_decky_backend_call(obj: &serde_json::Map<String, Value>) -> Result<DeckyBackendRequest, ServiceError> {
    let route = obj
        .get("route")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or(ServiceError::InvalidArgs)?;
    let requires_confirmation = match route {
        "loader/get_plugins" | "utilities/get_user_info" => false,
        "loader/reload_plugin" => true,
        _ => return Err(ServiceError::ForbiddenTarget),
    };
    let args = match obj.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_BACKEND_ARGS {
                return Err(ServiceError::InvalidArgs);
            }
            if HostSafetyPolicy::has_forbidden_npu_path_arg(arr) {
                return Err(ServiceError::ForbiddenTarget);
            }
            let mut bytes = Bytes::default();
            if serde_json::to_writer(&mut bytes, arr).is_err() || bytes.0 > MAX_BACKEND_ARGS_BYTES {
                return Err(ServiceError::InvalidArgs);
            }
            arr.clone()
        }
        _ => return Err(ServiceError::InvalidArgs),
    };
    Ok(DeckyBackendRequest {
        route: route.to_owned(),
        args,
        requires_confirmation,
    })
}

fn has_disallowed_control_or_bidi(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
    })
}

fn parse_collection_sync_local(
    obj: &serde_json::Map<String, Value>,
) -> Result<CollectionSyncRequest, ServiceError> {
    let raw_name = obj.get("name").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
    let trimmed = raw_name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_COLLECTION_NAME_CHARS
        || has_disallowed_control_or_bidi(trimmed)
    {
        return Err(ServiceError::InvalidArgs);
    }
    if HostSafetyPolicy::is_forbidden_write_path(trimmed) {
        return Err(ServiceError::ForbiddenTarget);
    }
    let raw_appids = obj
        .get("appids")
        .and_then(Value::as_array)
        .ok_or(ServiceError::InvalidArgs)?;
    if raw_appids.len() > MAX_COLLECTION_SYNC_RAW_APPS {
        return Err(ServiceError::InvalidArgs);
    }
    let mut seen = BTreeSet::new();
    let mut appids = Vec::with_capacity(raw_appids.len().min(MAX_COLLECTION_SYNC_APPS));
    for item in raw_appids {
        let id = app_id(item).ok_or(ServiceError::InvalidArgs)?;
        if seen.insert(id) {
            if appids.len() >= MAX_COLLECTION_SYNC_APPS {
                return Err(ServiceError::InvalidArgs);
            }
            appids.push(id);
        }
    }
    Ok(CollectionSyncRequest {
        name: trimmed.to_owned(),
        appids,
    })
}

/// Parse and validate a host service action (`SteamClient.Apps.*`,
/// `Router.Navigate`, `fetchNoCors`, `openFilePicker`).
#[allow(dead_code)]
pub(super) fn parse_host_action(method: &str, args: &Value) -> Result<HostServiceAction, ServiceError> {
    let obj = args.as_object().ok_or(ServiceError::InvalidArgs)?;
    match method {
        "set_compat_tool" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let name = obj
                .get("tool")
                .or_else(|| obj.get("tool_name"))
                .or_else(|| obj.get("strToolName"))
                .and_then(Value::as_str)
                .ok_or(ServiceError::InvalidArgs)?;
            if !name.is_empty() && tool(name, name).is_none() {
                return Err(ServiceError::InvalidArgs);
            }
            Ok(HostServiceAction::SetCompatTool {
                appid,
                tool_name: name.to_owned(),
            })
        }
        "set_resolution" => {
            // Only an explicit null resets the scoped override; a missing or mistyped field is not a reset.
            if obj.len() != 2 {
                return Err(ServiceError::InvalidArgs);
            }
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let res = match obj.get("resolution") {
                Some(Value::Null) => None,
                Some(Value::String(s)) if validate_resolution_str(s) => Some(s.clone()),
                _ => return Err(ServiceError::InvalidArgs),
            };
            Ok(HostServiceAction::SetResolutionOverride {
                appid,
                resolution: res,
            })
        }
        "set_launch_options" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let raw = obj
                .get("options")
                .or_else(|| obj.get("launch_options"))
                .and_then(Value::as_str)
                .ok_or(ServiceError::InvalidArgs)?;
            let safe = sanitize_launch_options(raw).ok_or(ServiceError::InvalidArgs)?;
            Ok(HostServiceAction::SetLaunchOptions {
                appid,
                options: safe.to_owned(),
            })
        }
        "run_game" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            Ok(HostServiceAction::RunGame { appid })
        }
        "navigate_app" | "router_navigate" => {
            if let Some(appid) = obj.get("appid").and_then(app_id) {
                return Ok(HostServiceAction::NavigateApp { appid });
            }
            let route = obj.get("route").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let id_str = route
                .strip_prefix("/library/app/")
                .and_then(|rest| rest.split('/').next())
                .ok_or(ServiceError::InvalidArgs)?;
            let appid = id_str
                .parse::<u32>()
                .ok()
                .filter(|&id| id != 0)
                .ok_or(ServiceError::InvalidArgs)?;
            Ok(HostServiceAction::NavigateApp { appid })
        }
        "open_external_url" => {
            let raw = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let url = validate_http_url(raw, true)?;
            Ok(HostServiceAction::NavigateExternalUrl { url })
        }
        "open_file_picker" => {
            let selection_type = match obj.get("selection_type").or_else(|| obj.get("selectionType")) {
                None | Some(Value::Null) => 0u8,
                Some(v) => match v.as_u64() {
                    Some(0) => 0u8,
                    Some(1) => 1u8,
                    _ => return Err(ServiceError::InvalidArgs),
                },
            };
            let raw_start = match obj.get("start_path").or_else(|| obj.get("startPath")) {
                None | Some(Value::Null) => default_picker_home(),
                Some(Value::String(s)) if s.trim().is_empty() => default_picker_home(),
                Some(Value::String(s)) => s.clone(),
                _ => return Err(ServiceError::InvalidArgs),
            };
            let start_path = validate_picker_path(&raw_start)?;
            let include_files = parse_optional_bool(obj, "include_files", "includeFiles", true)?;
            let include_folders = parse_optional_bool(obj, "include_folders", "includeFolders", true)?;
            let valid_file_extensions = match obj
                .get("valid_file_extensions")
                .or_else(|| obj.get("validFileExtensions"))
            {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(arr)) => {
                    if arr.len() > MAX_PICKER_EXTENSIONS {
                        return Err(ServiceError::InvalidArgs);
                    }
                    let mut exts = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item.as_str().ok_or(ServiceError::InvalidArgs)?.trim();
                        if s.is_empty()
                            || s.len() > MAX_PICKER_EXTENSION_LEN
                            || s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
                            || s.contains("..")
                        {
                            return Err(ServiceError::InvalidArgs);
                        }
                        exts.push(s.to_owned());
                    }
                    exts
                }
                _ => return Err(ServiceError::InvalidArgs),
            };
            let file_regex = match obj.get("file_regex").or_else(|| obj.get("fileRegex")) {
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::String(s)) if s.len() <= 256 && !s.chars().any(char::is_control) => {
                    Some(s.clone())
                }
                Some(Value::Null) | None => None,
                _ => return Err(ServiceError::InvalidArgs),
            };
            let default_hidden = parse_optional_bool(obj, "default_hidden", "defaultHidden", false)?;
            let allow_all_files = parse_optional_bool(obj, "allow_all_files", "allowAllFiles", true)?;
            let max_depth = match obj
                .get("max_depth")
                .or_else(|| obj.get("maxDepth"))
                .or_else(|| obj.get("max"))
            {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let n = v.as_u64().ok_or(ServiceError::InvalidArgs)?;
                    Some(u8::try_from(n).map_err(|_| ServiceError::InvalidArgs)?)
                }
            };
            Ok(HostServiceAction::OpenFilePicker(FilePickerRequest {
                selection_type,
                start_path,
                include_files,
                include_folders,
                valid_file_extensions,
                file_regex,
                default_hidden,
                allow_all_files,
                max_depth,
            }))
        }
        "fetch_no_cors" => {
            let raw_url = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let url = validate_http_url(raw_url, true)?;
            let (method, headers, body) = parse_http_method_headers_body(obj)?;
            Ok(HostServiceAction::FetchNoCors(FetchNoCorsRequest {
                url,
                method,
                headers,
                body,
            }))
        }
        "loopback_fetch" => Ok(HostServiceAction::LoopbackFetch(parse_loopback_request(obj)?)),
        "loopback_stream_open" => {
            let stream_id = parse_stream_id(obj)?;
            let request = parse_loopback_request(obj)?;
            Ok(HostServiceAction::LoopbackStreamOpen { stream_id, request })
        }
        "loopback_stream_close" => {
            let stream_id = parse_stream_id(obj)?;
            Ok(HostServiceAction::LoopbackStreamClose { stream_id })
        }
        "decky_backend_call" => Ok(HostServiceAction::DeckyBackendCall(parse_decky_backend_call(obj)?)),
        "collection_sync_local" => Ok(HostServiceAction::CollectionSyncLocal(
            parse_collection_sync_local(obj)?,
        )),
        _ => Err(ServiceError::Unavailable),
    }
}

/// Execute a validated `fetchNoCors` request using the shared `OnceLock<reqwest::Client>`
/// with a strict 4 MiB response body cap.
#[allow(dead_code)]
pub(super) async fn execute_fetch_no_cors(req: &FetchNoCorsRequest) -> Result<FetchNoCorsResponse, ServiceError> {
    let client = shared_http_client()?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|_| ServiceError::InvalidArgs)?;
    let mut builder = client.request(method, &req.url);
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(body) = &req.body {
        builder = builder.body(body.clone());
    }
    let mut resp = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            ServiceError::Timeout
        } else {
            ServiceError::Network
        }
    })?;
    let status = resp.status().as_u16();
    let mut headers = BTreeMap::new();
    for (name, val) in resp.headers() {
        if let Ok(s) = val.to_str() {
            headers.insert(name.as_str().to_owned(), s.to_owned());
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            ServiceError::Timeout
        } else {
            ServiceError::Network
        }
    })? {
        if bytes.len().saturating_add(chunk.len()) > MAX_FETCH_RESPONSE_BYTES {
            return Err(ServiceError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let (body, body_base64) = encode_fetch_body(&headers, &bytes);
    Ok(FetchNoCorsResponse {
        status,
        headers,
        body,
        body_base64,
    })
}

/// Call once on the host's blocking worker before exposing a real plugin.
/// proton_builds checks installed manifests and caches its read-only scan.
/// Never call on a paint or service-request path, or in a fixture session.
pub(super) fn extend(snapshot: &mut Value) {
    if !eligible(snapshot) {
        return;
    }
    extend_with(
        snapshot,
        has_steam_root(),
        client::proton_builds(),
        &client::app_protons(),
        MAX_BYTES,
    );
    let apply_resolution = |row: &mut Value| {
        if row.get("resolution").is_some()
            || row["private"] == true
            || row["hidden"] == true
        {
            return;
        }
        let Some(appid) = row.get("appid").and_then(app_id) else {
            return;
        };
        if let Some(res) = client::runtime_config::get(appid).resolution_override
            && validate_resolution_str(&res)
        {
            row["resolution"] = json!(res);
        }
    };
    if let Some(game) = snapshot.get_mut("game") {
        apply_resolution(game);
    }
    if let Some(apps) = snapshot.get_mut("apps").and_then(Value::as_array_mut) {
        for row in apps {
            apply_resolution(row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Value {
        let game = json!({"appid":10,"app_type":GAME,"installed":true,"display_name":"游戏","launch_options":"",
            "global_compat_tools":true});
        json!({"readOnly":true,"game":game,"apps":[game,
            {"appid":20,"app_type":GAME,"display_name":"Mixed","installed":true},
            {"appid":30,"app_type":DEMO,"display_name":"Demo","installed":false,"global_compat_tools":true},
            {"appid":40,"app_type":SHORTCUT,"display_name":"Shortcut","global_compat_tools":true,"installed":true},
            {"appid":50,"app_type":GAME,"display_name":"Protected","private":true},
            {"appid":60,"app_type":GAME,"display_name":"Hidden","hidden":true},
        ]})
    }

    fn tools() -> Value {
        registered(
            [
                ("proton_11-arm64".into(), "Proton 11.0 (ARM64)".into()),
                ("GE-Proton10-34".into(), "GE Proton 10".into()),
            ],
            false,
        )
        .unwrap()
    }

    #[test]
    fn only_known_read_methods_accept_exact_typed_arguments() {
        let mut ctx = base();
        add_tools(&mut ctx, tools(), &BTreeMap::new(), MAX_BYTES);
        for method in [
            "set_setting",
            "get_setting",
            "set_launch_options",
            "add_shortcut",
            "run_game",
            "call",
            "get_app_details ",
        ] {
            assert!(answer(&ctx, method, &json!({"appid":10})).is_none());
        }
        for arguments in [
            Value::Null,
            json!([]),
            json!({"appid":"10"}),
            json!({"appid":10.0}),
            json!({"appid":0}),
            json!({"appid":true}),
            json!({"appid":-1}),
            json!({"appid":4294967296u64}),
            json!({"appid":10,"args":[]}),
            json!({"appid":50}),
            json!({"appid":60}),
            json!({"appid":666}),
        ] {
            for method in ["get_app_details", "get_resolution", "get_compat_tools"] {
                assert!(answer(&ctx, method, &arguments).is_none(), "{method} {arguments}");
            }
        }
        assert!(answer(&ctx, "get_app_details", &json!({})).is_none());
        assert!(answer(&ctx, "get_resolution", &json!({})).is_none());
    }

    #[test]
    fn details_return_only_registered_metadata_and_a_verified_empty_launch_field() {
        let mut ctx = base();
        let pins = BTreeMap::from([
            (10, "PROTON_11-arm64".into()),
            (20, "/private/other".into()),
            (40, "GE-Proton10-34".into()),
        ]);
        add_tools(&mut ctx, tools(), &pins, MAX_BYTES);
        assert_eq!(ctx["game"]["compat_tool"], ctx["apps"][0]["compat_tool"]);
        assert!(ctx["apps"][1].get("compat_tool").is_none());
        assert!(ctx["apps"][3].get("compat_tool").is_none());
        assert_eq!(
            answer(&ctx, "get_app_details", &json!({"appid":10})),
            Some(json!({
                "appid":10,"app_type":GAME,"display_name":"游戏","installed":true,"launch_options":"",
                "compat_tool":"proton_11-arm64","launcher":"steam_proton"
            }))
        );
        ctx["apps"][1]["launch_options"] = json!("--login=private");
        ctx["apps"][1]["compat_tool"] = json!("not-registered");
        ctx["apps"][1]["install_path"] = json!("/private/path");
        ctx["apps"][1]["steam_id"] = json!(123);
        ctx["apps"][1]["icon_url"] = json!("https://site.invalid/private");
        assert_eq!(
            answer(&ctx, "get_app_details", &json!({"appid":20})),
            Some(json!({
                "appid":20,"app_type":GAME,"display_name":"Mixed","installed":true,"launcher":"steam"
            }))
        );
        ctx["apps"][1]["display_name"] = json!("hidden/path");
        assert!(answer(&ctx, "get_app_details", &json!({"appid":20})).is_none());
    }

    #[test]
    fn resolution_reset_must_explicitly_name_one_app() {
        for args in [
            json!({"appid": 11}),
            json!({"appid": 11, "resoluton": null}),
            json!({"appid": 11, "resolution": null, "global": true}),
            json!({"appid": 0, "resolution": null}),
        ] {
            assert_eq!(parse_host_action("set_resolution", &args), Err(ServiceError::InvalidArgs));
        }
        assert_eq!(
            parse_host_action("set_resolution", &json!({"appid": 11, "resolution": null})),
            Ok(HostServiceAction::SetResolutionOverride { appid: 11, resolution: None })
        );
    }

    #[test]
    fn neither_a_monitor_nor_global_settings_are_a_game_resolution_override() {
        let mut ctx = base();
        ctx["screen"] = json!({"width":1920,"height":1080});
        ctx["settings"] = json!({"gamescope_game_resolution_global":"Default"});
        let args = json!({"appid":20});
        assert!(answer(&ctx, "get_resolution", &args).is_none());
        for valid in [json!("Default"), json!("Native"), json!("1280x720"), Value::Null] {
            ctx["apps"][1]["resolution"] = valid.clone();
            assert_eq!(answer(&ctx, "get_resolution", &args), Some(valid));
        }
        for invalid in [
            json!(""),
            json!("native/path"),
            json!("1280x720 --key"),
            json!("0x720"),
            json!("800x70000"),
            json!(false),
        ] {
            ctx["apps"][1]["resolution"] = invalid;
            assert!(answer(&ctx, "get_resolution", &args).is_none());
        }
    }

    #[test]
    fn unverified_compatibility_is_not_inferred_from_the_global_tool_list() {
        let mut ctx = base();
        assert!(answer(&ctx, "get_compat_tools", &json!({})).is_none());
        assert!(registered(Vec::new(), false).is_none());
        assert_eq!(registered(Vec::new(), true), Some(json!([])));
        add_tools(&mut ctx, tools(), &BTreeMap::new(), MAX_BYTES);
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({})), Some(tools()));
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({"appid":10})), Some(tools()));
        for id in [20, 30, 40] {
            assert!(answer(&ctx, "get_compat_tools", &json!({"appid":id})).is_none());
        }
    }

    #[test]
    fn tool_inventory_drops_paths_secrets_and_unbounded_or_duplicate_rows() {
        let rows = registered(
            [
                ("tool".into(), "Tool".into()),
                ("TOOL".into(), "Duplicate".into()),
                ("../bin/p".into(), "Path".into()),
                ("bad".into(), "user@example.invalid".into()),
                ("bad2".into(), "https://site.invalid".into()),
                ("bad3".into(), "SteamID:123456".into()),
                ("@native".into(), "Native".into()),
            ],
            false,
        );
        assert_eq!(rows, Some(json!([{"strToolName":"tool","strDisplayName":"Tool"}])));
        assert!(registered((0..=MAX_TOOLS).map(|i| (format!("p{i}"), "Proton".into())), false).is_none());
        assert!(registered((0..=MAX_TOOLS).map(|i| (format!("p{i}"), "Proton".into())), true).is_none());
        let mut ctx = base();
        ctx[TOOLS] = json!([{"strToolName":"tool","strDisplayName":"Tool","path":"/private"}]);
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({})), rows);
        ctx[TOOLS] = json!([]);
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({})), Some(json!([])));
        ctx[TOOLS] = Value::Null;
        assert!(answer(&ctx, "get_compat_tools", &json!({})).is_none());
        ctx[TOOLS] = json!([{"strToolName":"bad name","strDisplayName":"Tool"}]);
        assert!(answer(&ctx, "get_compat_tools", &json!({})).is_none());
    }

    #[test]
    fn verified_empty_steam_root_and_omitted_apps_still_add_compat_tools() {
        // Real snapshot shape when `apps` was omitted due to MAX_BYTES and no game is running.
        let omitted_apps = json!({
            "readOnly": true,
            "language": "english",
            "game": null,
            "viewedAppId": null,
            "runtime": {"running": false}
        });

        let mut verified_empty = omitted_apps.clone();
        extend_with(&mut verified_empty, true, Vec::new(), &BTreeMap::new(), MAX_BYTES);
        assert_eq!(verified_empty.get(TOOLS), Some(&json!([])));
        assert_eq!(answer(&verified_empty, "get_compat_tools", &json!({})), Some(json!([])));

        let mut unverified_empty = omitted_apps.clone();
        extend_with(&mut unverified_empty, false, Vec::new(), &BTreeMap::new(), MAX_BYTES);
        assert!(unverified_empty.get(TOOLS).is_none());
        assert!(answer(&unverified_empty, "get_compat_tools", &json!({})).is_none());

        let mut populated = omitted_apps.clone();
        extend_with(
            &mut populated,
            true,
            [("GE-Proton10-34".into(), "GE Proton 10".into())],
            &BTreeMap::new(),
            MAX_BYTES,
        );
        assert_eq!(
            answer(&populated, "get_compat_tools", &json!({})),
            Some(json!([{"strToolName":"GE-Proton10-34","strDisplayName":"GE Proton 10"}]))
        );

        // Oversized or over-budget tool lists still fail closed (no compatTools added).
        let mut oversized = omitted_apps.clone();
        extend_with(
            &mut oversized,
            true,
            (0..=MAX_TOOLS).map(|i| (format!("p{i}"), "Proton".into())),
            &BTreeMap::new(),
            MAX_BYTES,
        );
        assert!(oversized.get(TOOLS).is_none());
        assert!(answer(&oversized, "get_compat_tools", &json!({})).is_none());

        let mut over_budget = omitted_apps;
        extend_with(&mut over_budget, true, Vec::new(), &BTreeMap::new(), 16);
        assert!(over_budget.get(TOOLS).is_none());
        assert!(answer(&over_budget, "get_compat_tools", &json!({})).is_none());
    }

    #[test]
    fn fixtures_and_missing_library_data_never_trigger_host_discovery() {
        let mut fixture = base();
        fixture["syntheticOnly"] = json!(true);
        let mut existing = base();
        existing[TOOLS] = tools();
        for original in [fixture, existing, json!({"game":null}), Value::Null] {
            let mut ctx = original.clone();
            extend(&mut ctx);
            assert_eq!(ctx, original);
        }
    }

    #[test]
    fn metadata_and_pins_together_obey_the_snapshot_budget_and_never_replace_existing_data() {
        let pins = BTreeMap::from([(10, "proton_11-arm64".into())]);
        let sized = |limit| {
            let mut ctx = base();
            add_tools(&mut ctx, tools(), &pins, limit);
            ctx
        };
        let full = sized(MAX_BYTES);
        let bytes = serde_json::to_vec(&full).unwrap().len();
        assert_eq!(sized(bytes), full);
        let small = sized(bytes - 1);
        assert!(small.get(TOOLS).is_some());
        assert!(small["game"].get("compat_tool").is_none() && small["apps"][0].get("compat_tool").is_none());
        assert!(serde_json::to_vec(&small).unwrap().len() < bytes);
        let lower = serde_json::to_vec(&small).unwrap().len();
        assert_eq!(sized(lower), small);
        assert_eq!(sized(lower - 1), base());
        let mut existing = full.clone();
        add_tools(&mut existing, json!([]), &BTreeMap::new(), MAX_BYTES);
        assert_eq!(existing, full);
    }

    #[test]
    fn armada_libexec_readout_requires_the_complete_prefix_token() {
        const SYSTEM: &str = "/usr/libexec/armada/armada-game-launch";
        let single = launch_wrapper_readout(&format!("{SYSTEM} %command%")).unwrap();
        assert_eq!(single.names, ["armada"]);
        for (engine, label) in [("lsfg-vk", "lsfg-vk"), ("vela", "vela")] {
            let raw = format!(r#"MANGOHUD=1 "{SYSTEM}" armada-run {engine} %command% "slot two""#);
            let out = launch_wrapper_readout(&raw).unwrap();
            assert_eq!(out.names, ["armada", label]);
            assert_eq!(out.duplicates, ["armada"]);
            assert!(out.conflicts.is_empty());
        }
        for bad in ["armada-game-launch", "/tmp/armada-game-launch",
                    "/usr/bin//usr/libexec/armada/armada-game-launch",
                    "/usr/libexec/armada/../armada/armada-game-launch"] {
            assert!(launch_wrapper_readout(&format!("{bad} %command%")).is_none());
        }
        assert!(launch_wrapper_readout(&format!("%command% {SYSTEM}")).unwrap().names.is_empty());
    }

    #[test]
    fn read_only_wrapper_summary_deduplicates_only_known_prefixes_and_preserves_arguments() {
        let raw = r#"env ENABLE_ARMADA_CONTROL=1 armada-run '/usr/bin/lsfg-vk' lsfg-vk vela-run %command% "two words" "" 'armada-run'"#;
        let summary = launch_wrapper_readout(raw).unwrap();
        assert_eq!(summary.names, ["armada","lsfg-vk","vela"]);
        assert_eq!(summary.duplicates, ["armada","lsfg-vk"]);
        assert_eq!(summary.conflicts, ["frame-generation"]);
        assert_eq!(literal_launch_words(raw).unwrap().last(),Some(&"'armada-run'"));
        let snapshot = json!({"apps":[{"appid":7,"display_name":"Fixture","launch_options":raw}]});
        let args = json!({"appid":7});
        assert_eq!(answer(&snapshot,"get_launch_options",&args),Some(json!(raw)));
        let detail = answer(&snapshot,"get_app_details",&args).unwrap();
        assert_eq!(detail["launch_options"],json!(raw));
        assert_eq!(detail["wrapper_summary"]["conflicts"],json!(["frame-generation"]));
        assert!(launch_wrapper_readout(r#"helper "--tag=vela" %command%"#).is_none());
        assert!(launch_wrapper_readout("lsfg-vk 'unfinished %command%").is_none());
        assert!(launch_wrapper_readout("DISABLE_VELA=1 vela %command%").unwrap().conflicts.contains(&"vela"));
        assert!(launch_wrapper_readout(r#"%command% "lsfg-vk" vela-run"#).unwrap().names.is_empty());
    }

    #[test]
    fn benign_launch_options_are_preserved_while_secrets_are_stripped() {
        let mut ctx = base();
        ctx["apps"][0]["launch_options"] = json!("lsfg %command%");
        ctx["game"]["launch_options"] = json!("lsfg %command%");
        assert_eq!(
            answer(&ctx, "get_launch_options", &json!({"appid": 10})),
            Some(json!("lsfg %command%"))
        );
        let det = answer(&ctx, "get_app_details", &json!({"appid": 10})).unwrap();
        assert_eq!(det["launch_options"], json!("lsfg %command%"));

        // Credential-bearing or NPU-power-path launch options are rejected/stripped.
        ctx["apps"][1]["launch_options"] = json!("--login=secret %command%");
        assert!(answer(&ctx, "get_launch_options", &json!({"appid": 20})).is_none());
        ctx["apps"][1]["launch_options"] = json!("echo 1 > /run/vela-npu/power/mode");
        assert!(answer(&ctx, "get_launch_options", &json!({"appid": 20})).is_none());
    }

    #[test]
    fn snapshot_collections_settings_downloads_and_power_answers_are_read_only() {
        let mut ctx = base();
        ctx["collections"] = json!([{"id": "local-1", "name": "Favorites", "appids": [10]}]);
        ctx["settings"] = json!({"language": "schinese"});
        ctx["downloads"] = json!({"active": []});
        ctx["batteryState"] = json!({"percent": 82, "charging": false});

        assert_eq!(
            answer(&ctx, "get_collections", &json!({})),
            Some(json!([{"id": "local-1", "name": "Favorites", "appids": [10]}]))
        );
        assert!(answer(&ctx, "get_collections", &json!({"extra": 1})).is_none());
        assert_eq!(answer(&ctx, "get_settings", &json!({"key": "language"})), Some(json!("schinese")));
        assert_eq!(answer(&ctx, "get_downloads", &json!({})), Some(json!({"active": []})));
        assert_eq!(
            answer(&ctx, "get_power_status", &json!({})),
            Some(json!({"percent": 82, "charging": false}))
        );
    }

    #[test]
    fn host_service_actions_validate_apps_router_fetch_and_file_picker() {
        assert_eq!(
            parse_host_action("set_compat_tool", &json!({"appid": 10, "tool_name": "GE-Proton10-34"})),
            Ok(HostServiceAction::SetCompatTool {
                appid: 10,
                tool_name: "GE-Proton10-34".into(),
            })
        );
        assert_eq!(
            parse_host_action("set_compat_tool", &json!({"appid": 10, "tool": "GE-Proton10-34"})),
            Ok(HostServiceAction::SetCompatTool {
                appid: 10,
                tool_name: "GE-Proton10-34".into(),
            })
        );
        assert_eq!(
            parse_host_action("set_resolution", &json!({"appid": 10, "resolution": "1920x1080"})),
            Ok(HostServiceAction::SetResolutionOverride {
                appid: 10,
                resolution: Some("1920x1080".into()),
            })
        );
        assert_eq!(
            parse_host_action("set_launch_options", &json!({"appid": 10, "options": "MANGOHUD=1 %command%"})),
            Ok(HostServiceAction::SetLaunchOptions {
                appid: 10,
                options: "MANGOHUD=1 %command%".into(),
            })
        );
        assert_eq!(
            parse_host_action("run_game", &json!({"appid": 10})),
            Ok(HostServiceAction::RunGame { appid: 10 })
        );
        assert_eq!(
            parse_host_action("router_navigate", &json!({"route": "/library/app/400"})),
            Ok(HostServiceAction::NavigateApp { appid: 400 })
        );
        assert_eq!(
            parse_host_action("open_external_url", &json!({"url": "https://example.org/docs"})),
            Ok(HostServiceAction::NavigateExternalUrl {
                url: "https://example.org/docs".into(),
            })
        );
        // Never allow fetchNoCors or open_external_url to target Decky Loader's port 1337 or file://.
        assert_eq!(
            parse_host_action("fetch_no_cors", &json!({"url": "http://127.0.0.1:1337/auth/token"})),
            Err(ServiceError::ForbiddenTarget)
        );
        assert_eq!(
            parse_host_action("open_external_url", &json!({"url": "file:///etc/passwd"})),
            Err(ServiceError::ForbiddenTarget)
        );
        assert!(parse_host_action(
            "fetch_no_cors",
            &json!({"url": "http://127.0.0.1:9090/version", "method": "GET"})
        )
        .is_ok());
        // File picker blocks traversal, NPU power path, and Steam VDFs.
        assert_eq!(
            parse_host_action("open_file_picker", &json!({"start_path": "/run/vela-npu/power/mode"})),
            Err(ServiceError::ForbiddenTarget)
        );
        assert_eq!(
            parse_host_action("open_file_picker", &json!({"start_path": "/home/deck/../etc"})),
            Err(ServiceError::InvalidArgs)
        );
        assert!(parse_host_action("open_file_picker", &json!({"start_path": "/home/deck/Downloads"})).is_ok());
    }

    #[test]
    fn open_file_picker_parses_nine_arg_contract_and_blocks_sensitive_paths() {
        let parsed = parse_host_action(
            "open_file_picker",
            &json!({
                "selectionType": 1,
                "startPath": "/home/deck/Downloads",
                "includeFiles": false,
                "includeFolders": true,
                "fileRegex": "^.*\\.yaml$",
                "validFileExtensions": ["yaml", "yml", "json"],
                "defaultHidden": true,
                "allowAllFiles": false,
                "max": 4
            }),
        )
        .unwrap();
        assert_eq!(
            parsed,
            HostServiceAction::OpenFilePicker(FilePickerRequest {
                selection_type: 1,
                start_path: "/home/deck/Downloads".into(),
                include_files: false,
                include_folders: true,
                valid_file_extensions: vec!["yaml".into(), "yml".into(), "json".into()],
                file_regex: Some("^.*\\.yaml$".into()),
                default_hidden: true,
                allow_all_files: false,
                max_depth: Some(4),
            })
        );

        // Strictly deny /run/vela-npu/power/, Steam config dirs, VDFs, and non-$HOME roots.
        for forbidden in [
            "/run/vela-npu/power",
            "/run/vela-npu/power/profile",
            "/home/deck/.local/share/Steam/config",
            "/home/deck/.local/share/Steam/config/loginusers.vdf",
            "/home/deck/.steam/steam/config/localconfig.vdf",
            "/etc/passwd",
        ] {
            assert_eq!(
                parse_host_action("open_file_picker", &json!({"startPath": forbidden})),
                Err(ServiceError::ForbiddenTarget),
                "path must be rejected: {forbidden}"
            );
        }

        // Invalid selectionType or extension traversal fails closed.
        assert_eq!(
            parse_host_action("open_file_picker", &json!({"selectionType": 2, "startPath": "/home/deck"})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action(
                "open_file_picker",
                &json!({"startPath": "/home/deck", "validFileExtensions": ["../sh"]})
            ),
            Err(ServiceError::InvalidArgs)
        );
    }

    #[test]
    fn loopback_fetch_and_stream_actions_enforce_loopback_and_port_1337_redline() {
        let fetched = parse_host_action(
            "loopback_fetch",
            &json!({
                "url": "http://127.0.0.1:9090/proxies",
                "method": "PATCH",
                "headers": {"Content-Type": "application/json"},
                "body": "{\"name\":\"DIRECT\"}"
            }),
        )
        .unwrap();
        assert_eq!(
            fetched,
            HostServiceAction::LoopbackFetch(LoopbackFetchRequest {
                url: "http://127.0.0.1:9090/proxies".into(),
                method: "PATCH".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: Some("{\"name\":\"DIRECT\"}".into()),
            })
        );

        let opened = parse_host_action(
            "loopback_stream_open",
            &json!({
                "streamId": 42,
                "url": "http://localhost:9090/traffic",
                "method": "GET"
            }),
        )
        .unwrap();
        assert_eq!(
            opened,
            HostServiceAction::LoopbackStreamOpen {
                stream_id: 42,
                request: LoopbackFetchRequest {
                    url: "http://localhost:9090/traffic".into(),
                    method: "GET".into(),
                    headers: vec![],
                    body: None,
                },
            }
        );

        assert_eq!(
            parse_host_action("loopback_stream_close", &json!({"streamId": 42})),
            Ok(HostServiceAction::LoopbackStreamClose { stream_id: 42 })
        );

        // Hard blocks: port 1337, privileged ports, external hosts, ws:// scheme, zero streamId.
        for blocked in [
            "http://127.0.0.1:1337/auth/token",
            "http://localhost:1337/plugins",
            "http://[::1]:1337/ws",
            "http://127.0.0.1:80/status",
            "http://example.com:9090/status",
            "ws://127.0.0.1:9090/traffic",
        ] {
            assert_eq!(
                parse_host_action("loopback_fetch", &json!({"url": blocked})),
                Err(ServiceError::ForbiddenTarget),
                "loopback URL must be blocked: {blocked}"
            );
        }
        assert_eq!(
            parse_host_action("loopback_stream_close", &json!({"streamId": 0})),
            Err(ServiceError::InvalidArgs)
        );
    }

    #[test]
    fn decky_backend_call_enforces_strict_route_allowlist_and_npu_arg_redline() {
        assert_eq!(
            parse_host_action("decky_backend_call", &json!({"route": "loader/get_plugins", "args": []})),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "loader/get_plugins".into(),
                args: vec![],
                requires_confirmation: false,
            }))
        );
        assert_eq!(
            parse_host_action("decky_backend_call", &json!({"route": "utilities/get_user_info"})),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "utilities/get_user_info".into(),
                args: vec![],
                requires_confirmation: false,
            }))
        );
        assert_eq!(
            parse_host_action(
                "decky_backend_call",
                &json!({"route": "loader/reload_plugin", "args": ["Demo"]})
            ),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "loader/reload_plugin".into(),
                args: vec![json!("Demo")],
                requires_confirmation: true,
            }))
        );

        for forbidden_route in [
            "loader/uninstall_plugin",
            "utilities/install_plugin",
            "utilities/install_plugins",
            "utilities/confirm_plugin_install",
            "utilities/cancel_plugin_install",
            "utilities/exec",
            "settings/set",
            "npu/set_npu_profile",
            "../loader/get_plugins",
        ] {
            assert_eq!(
                parse_host_action("decky_backend_call", &json!({"route": forbidden_route})),
                Err(ServiceError::ForbiddenTarget),
                "arbitrary route must be rejected: {forbidden_route}"
            );
        }

        // NPU power path in args is forbidden even on allowlisted routes.
        assert_eq!(
            parse_host_action(
                "decky_backend_call",
                &json!({"route": "loader/reload_plugin", "args": ["/run/vela-npu/power/mode"]})
            ),
            Err(ServiceError::ForbiddenTarget)
        );
    }

    #[test]
    fn collection_sync_local_validates_name_caps_and_deduplicates_appids() {
        let name_128 = "A".repeat(128);
        let parsed = parse_host_action(
            "collection_sync_local",
            &json!({"name": format!("  {name_128}  "), "appids": [400, 10, 400, 20]}),
        )
        .unwrap();
        assert_eq!(
            parsed,
            HostServiceAction::CollectionSyncLocal(CollectionSyncRequest {
                name: name_128,
                appids: vec![400, 10, 20],
            })
        );

        // Reject > 128 chars, empty, control chars, zero appid, and > 4096 unique appids.
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "A".repeat(129), "appids": [10]})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "   ", "appids": [10]})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "Bad\nName", "appids": [10]})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "Zero", "appids": [10, 0]})),
            Err(ServiceError::InvalidArgs)
        );
        let too_many: Vec<u32> = (1..=4097).collect();
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "Big", "appids": too_many})),
            Err(ServiceError::InvalidArgs)
        );
    }

    #[test]
    fn inline_rfc4648_base64_and_binary_fetch_no_cors_encoding() {
        // RFC 4648 §10 test vectors.
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");

        // Plain UTF-8 JSON/text stays unencoded with body_base64 = false.
        let text_headers = BTreeMap::from([("content-type".into(), "application/json; charset=utf-8".into())]);
        let (body, is_b64) = encode_fetch_body(&text_headers, br#"{"ok":true}"#);
        assert!(!is_b64);
        assert_eq!(body, r#"{"ok":true}"#);

        // Image content-type or arbitrary binary bytes emit RFC 4648 base64 with body_base64 = true.
        let png_headers = BTreeMap::from([("Content-Type".into(), "image/png".into())]);
        let png_magic = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let (b64_body, is_b64_png) = encode_fetch_body(&png_headers, &png_magic);
        assert!(is_b64_png);
        assert_eq!(b64_body, "iVBORw0KGgo=");

        // Invalid UTF-8 even with text/plain falls back to base64 safely.
        let plain_headers = BTreeMap::from([("content-type".into(), "text/plain".into())]);
        let (invalid_utf8, is_b64_raw) = encode_fetch_body(&plain_headers, &[0xff, 0xfe, 0x00]);
        assert!(is_b64_raw);
        assert_eq!(invalid_utf8, "//4A");

        // Inline RFC 4648 decoder round-trip & §10 vectors.
        for (plain, encoded) in [
            (b"".as_slice(), ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(decode_base64(encoded, 64).unwrap(), plain);
        }
        assert_eq!(decode_base64("iVBORw0KGgo=", 64).unwrap(), png_magic);
        assert!(decode_base64("not!base64==", 64).is_err());
        assert!(decode_base64("Zm9v", 2).is_err());
    }

    #[test]
    fn steamgriddb_custom_artwork_validates_magic_bytes_size_and_writes_aurora_local_only() {
        let tmp = tempfile::tempdir().unwrap();
        let png = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
        let req = parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 0,
            "data": format!("data:image/png;base64,{}", encode_base64(&png)),
        }))
        .unwrap();
        assert_eq!(req.appid, 70300);
        assert_eq!(req.slot, "capsule");
        assert_eq!(req.ext, "png");
        let saved = save_custom_artwork_at(tmp.path(), &req).unwrap();
        assert_eq!(saved, tmp.path().join("70300").join("capsule.png"));
        assert_eq!(std::fs::read(&saved).unwrap(), png);

        // Replacing with WEBP removes stale PNG in the same slot.
        let webp = *b"RIFF\x10\x00\x00\x00WEBP";
        let req_webp = parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 0,
            "data": encode_base64(&webp),
        }))
        .unwrap();
        let saved_webp = save_custom_artwork_at(tmp.path(), &req_webp).unwrap();
        assert_eq!(saved_webp, tmp.path().join("70300").join("capsule.webp"));
        assert!(!saved.exists());

        // Clear removes the slot cleanly.
        assert!(clear_custom_artwork_at(tmp.path(), 70300, 0).unwrap());
        assert!(!saved_webp.exists());

        // Invalid appid, non-image magic bytes, and unknown asset_type are rejected.
        assert!(parse_set_custom_artwork_args(&json!({
            "appid": 0,
            "asset_type": 0,
            "data": encode_base64(&png),
        }))
        .is_err());
        assert!(parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 0,
            "data": encode_base64(b"<html>not an image</html>"),
        }))
        .is_err());
        assert!(parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 9,
            "data": encode_base64(&png),
        }))
        .is_err());
    }

    #[test]
    fn answer_does_not_intercept_collection_mutations_so_native_modal_handles_them() {
        let snap = json!({
            "accountScope": "acct-1",
            "auroraNativeReview": "1",
            "collections": [],
            "apps": [],
        });
        assert!(answer(&snap, "collection_sync_local", &json!({"name": "DLSS", "appids": [10]})).is_none());
        assert!(answer(&snap, "collection_remove_apps", &json!({"name": "DLSS", "appids": [10]})).is_none());
        assert!(answer(&snap, "collection_delete_local", &json!({"name": "DLSS"})).is_none());
    }
}

#[cfg(test)]
mod wave25_wrapper_bounds {
    use super::*;
    #[test]
    fn sgsr_conflicts_are_scoped_to_literal_prefix_only(){
        let x=launch_wrapper_readout("DISABLE_LSFG_SGSR=0 ENABLE_VELA=1 %command%").unwrap();
        assert!(x.names.contains(&"sgsr"));assert!(x.conflicts.contains(&"upscaling"));
        let no=launch_wrapper_readout("%command% DISABLE_LSFG_SGSR=0 ENABLE_VELA=1").unwrap();
        assert!(no.names.is_empty());assert!(no.conflicts.is_empty());
        let both=launch_wrapper_readout("DISABLE_LSFG_SGSR=0 DISABLE_LSFG_SGSR=1 %command%").unwrap();
        assert!(both.conflicts.contains(&"sgsr"));
    }
    #[test]
    fn wrapper_length_word_and_numeric_bounds_do_not_rewrite_launch_options(){
        for (n,bad) in [("1",true),("2",false),("4",false),("5",true),("unknown",true)]{
            let raw=format!("LSFG_MULTIPLIER={n} ENABLE_LSFG=1 %command%");
            assert_eq!(launch_wrapper_readout(&raw).unwrap().out_of_range.contains(&"lsfg-multiplier"),bad);
        }
        assert!(launch_wrapper_readout(&format!("{} %command%","env ".repeat(96))).is_none());
        assert!(launch_wrapper_readout(&format!("{} %command%","x".repeat(2049))).is_none());
    }

    #[test]
    fn w53_m28w_wrapper_readout_detects_vela_aliases_booleans_and_multiplier_without_false_dups() {
        for raw in [
            "ENABLE_LSFG_VK=1 VELA_ENABLED=1 %command%",
            "ENABLE_LSFG_VK=true VELA_ENABLED=true %command%",
            "ENABLE_LSFG_VK=on VELA_FRAMEGEN=yes %command%",
            "VELA_NPUFG=1 lsfg-vk %command%",
            "LSFG_MULTIPLIER=3 VELA_ENABLED=1 %command%",
        ] {
            let out = launch_wrapper_readout(raw).expect(raw);
            assert!(out.names.contains(&"lsfg-vk"), "{raw}: {out:?}");
            assert!(out.names.contains(&"vela"), "{raw}: {out:?}");
            assert!(out.conflicts.contains(&"frame-generation"), "{raw}: {out:?}");
        }

        // Valid LSFG_MULTIPLIER paired with ENABLE_LSFG_VK must not report a duplicate.
        let paired = launch_wrapper_readout("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=3 %command%").unwrap();
        assert_eq!(paired.names, ["lsfg-vk"]);
        assert!(paired.duplicates.is_empty());
        assert!(paired.conflicts.is_empty());
        assert!(paired.out_of_range.is_empty());

        // Disabled LSFG with leftover 2x multiplier must not report lsfg-vk active.
        let disabled = launch_wrapper_readout("ENABLE_LSFG_VK=0 LSFG_MULTIPLIER=2 %command%").unwrap();
        assert!(disabled.names.is_empty());
        assert!(disabled.conflicts.is_empty());

        // Vela NPU SR coexists with LSFG-VK without frame-generation conflict.
        let coexist = launch_wrapper_readout("ENABLE_LSFG_VK=1 VELA_NPUSR=1 %command%").unwrap();
        assert_eq!(coexist.names, ["lsfg-vk"]);
        assert!(coexist.conflicts.is_empty());

        // Explicit 1x multiplier with ENABLE_LSFG=1 flags out_of_range and conflict.
        let one_x = launch_wrapper_readout("ENABLE_LSFG=1 LSFG_MULTIPLIER=1 %command%").unwrap();
        assert!(one_x.out_of_range.contains(&"lsfg-multiplier"));
        assert!(one_x.conflicts.contains(&"lsfg-vk"));

        // Explicit empty string resets per-app launch options cleanly.
        assert_eq!(
            parse_host_action("set_launch_options", &json!({"appid": 42, "options": ""})),
            Ok(HostServiceAction::SetLaunchOptions { appid: 42, options: String::new() })
        );
    }
}
