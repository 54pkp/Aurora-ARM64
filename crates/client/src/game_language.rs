//! Game content, installation and launch use the same metadata. Never use
//! Aurora's menu locale to rewrite a title's chosen or mounted language.
use model::OwnedApp;

#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    pub current: String,
    pub available: Vec<String>,
}

fn token(value: &str) -> Option<String> {
    let s = value.trim();
    // A name is one Steam language key, never a display label, CSV or C string.
    if s.len() > 63
        || !s.starts_with(|c: char| c.is_ascii_alphabetic())
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(s.to_ascii_lowercase())
}

// A locale alias can be accepted as input, but Steam commands use platform keys.
pub fn canonical_token(raw: &str) -> Option<String> {
    let key = token(raw)?;
    if platform_key(&key) {
        return Some(key);
    }
    Some(fallbacks(&key).first().map(|s| (*s).to_owned()).unwrap_or(key))
}

fn insert(out: &mut Vec<String>, language: &str) {
    if let Some(name) = token(language)
        && !out.contains(&name)
    {
        out.push(name);
    }
}

// Use the same known metadata identities as Library facets, but only after
// validating the stored key. An alias can disqualify an existing offer; it
// cannot add a Steamworks choice or imply support for a neighboring variant.
fn denied_language(denied: &[String], id: &str) -> bool {
    denied.iter().any(|raw| {
        token(raw).is_some_and(|name| i18n::library_languages_match(&name, id))
    })
}

/// Return positive declarations and explicit modern refusals independently.
/// Unknown or absent flags are neither; only a modern supported=false is a
/// refusal. Refusals also win over contradictory known aliases and case variants.
pub(crate) fn declared(common: &vdf::Obj) -> (Vec<String>, Vec<String>) {
    let mut result = Vec::new();
    let mut denied = Vec::new();
    for (key, modern) in [("supported_languages", true), ("languages", false)] {
        let Some(items) = common.obj(key) else { continue };
        for (raw_name, value) in items.iter() {
            let Some(name) = token(raw_name) else { continue };
            let supported = value
                .as_obj()
                .and_then(|v| v.str("supported"))
                .or_else(|| value.as_str());
            if supported.is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true")) {
                if !denied_language(&denied, &name) && !result.contains(&name) {
                    result.push(name);
                }
            } else if modern && supported.is_some_and(|s| s == "0" || s.eq_ignore_ascii_case("false")) {
                insert(&mut denied, &name);
            }
        }
        result.retain(|name| !denied_language(&denied, name));
        // Keep the original positive modern-list precedence over legacy.
        if !result.is_empty() {
            break;
        }
    }
    (result, denied)
}

fn explicitly_denied(app: &OwnedApp, id: &str) -> bool {
    denied_language(&app.denied_languages, id)
}

/// Language IDs accepted by the client API, distinct from store-only
/// support flags. https://partner.steamgames.com/doc/store/localization/languages
pub const PLATFORM: &[&str] = &[
    "arabic",
    "bulgarian",
    "schinese",
    "tchinese",
    "czech",
    "danish",
    "dutch",
    "english",
    "finnish",
    "french",
    "german",
    "greek",
    "hungarian",
    "indonesian",
    "italian",
    "japanese",
    "koreana",
    "malay",
    "norwegian",
    "polish",
    "portuguese",
    "brazilian",
    "romanian",
    "russian",
    "spanish",
    "latam",
    "swedish",
    "thai",
    "turkish",
    "ukrainian",
    "vietnamese",
];

pub fn platform_key(language: &str) -> bool {
    PLATFORM.contains(&language)
}

/// Languages declared for the game but not selectable through Steamworks.
pub fn in_game_only(app: &OwnedApp) -> Vec<String> {
    let mut result = Vec::new();
    for raw in &app.supported_languages {
        if let Some(id) = token(raw)
            && !platform_key(&id)
            && !explicitly_denied(app, &id)
        {
            insert(&mut result, &id);
        }
    }
    result
}

/// Options for the game, including titles that share a single content depot.
pub fn choices(app: &OwnedApp) -> Vec<String> {
    let mut list = Vec::new();
    for lang in &app.supported_languages {
        insert(&mut list, lang);
    }
    list.retain(|id| platform_key(id) && !explicitly_denied(app, id));
    if list.is_empty() {
        for d in &app.depots {
            // An inferred option needs an actual main-game depot and a
            // published manifest. Declared choices above need no mounted
            // content yet, but placeholder depot records prove no choice.
            if base_depot(d) && d.manifests.iter().any(|(_, gid, _)| *gid != 0) {
                insert(&mut list, &d.language);
            }
        }
        list.retain(|id| platform_key(id) && !explicitly_denied(app, id));
    }
    list
}

// Content evidence is independent of the requested/preferred language. A
// main-game language-specific depot on another platform/branch cannot be
// substituted with a neutral executable or a localized DLC.
fn base_depot(d: &model::DepotInfo) -> bool {
    d.id != 0 && d.dlc_app.is_none() && !d.shared_install
        && !d.low_violence && d.is_global_realm()
}

fn for_os(d: &model::DepotInfo, platform: &str) -> bool {
    d.os.is_empty() || d.os.split(',').any(|os| os.trim() == platform)
}

/// Exact language content expected by the ordinary downloader. Public
/// manifest fallback has the same semantics as DepotInfo::manifest; an
/// unrelated beta never qualifies. A zero manifest never qualifies.
pub fn content_target(app: &OwnedApp, platform: &str, branch: &str, language: &str) -> Option<Vec<(u32,u64)>> {
    let lang = canonical_token(language)?;
    if !choices(app).contains(&lang) { return None; }
    content_depot_target(app, platform, branch, &lang)
}

/// A previously recorded mount is a separate readback fact, not a new
/// download option. Explicit denial must not erase a still-proven old
/// mount. Callers must independently verify its owner/copy/branch receipt.
/// This returns only a boolean, never a download target or authorization.
pub fn mounted_content_proven(app: &OwnedApp, platform: &str, branch: &str,
    language: &str, installed: &[(u32,u64)]) -> bool {
    let Some(lang) = canonical_token(language) else { return false };
    if !platform_key(&lang) || (!explicitly_denied(app, &lang) && !choices(app).contains(&lang)) {
        return false;
    }
    content_depot_target(app, platform, branch, &lang)
        .is_some_and(|target| content_proven(&target, installed))
}

fn content_depot_target(app: &OwnedApp, platform: &str, branch: &str, lang: &str) -> Option<Vec<(u32,u64)>> {
    if app.app_id == 0 || !["linux", "windows", "macos"].contains(&platform) || branch.is_empty() {
        return None;
    }
    let main: Vec<_> = app.depots.iter().filter(|d| base_depot(d)).collect();
    let localized = main.iter().any(|d| !d.language.is_empty());
    // A neutral data pack is not evidence of an executable for another OS.
    // Explicit per-OS neutral base content needs a matching published depot.
    let platform_specific = main.iter().any(|d| d.language.is_empty() && !d.os.is_empty());
    let mut eligible: Vec<_> = main.into_iter().filter(|d| for_os(d, platform)
        && (d.language.is_empty() || d.language == lang)
        && d.manifest(branch).is_some_and(|(gid,_)| gid != 0)).collect();
    // Check platform evidence before ordinary downloader architecture
    // precedence (a global 64-bit depot can replace a 32-bit depot).
    let platform_available = eligible.iter().any(|d| d.language.is_empty() && !d.os.is_empty());
    let has64 = eligible.iter().any(|d| d.arch == "64");
    eligible.retain(|d| d.arch != "32" || !has64);
    if eligible.is_empty()
        || (localized && !eligible.iter().any(|d| d.language == lang))
        || (platform_specific && !platform_available)
    {
        return None;
    }
    let mut out: Vec<_> = eligible.into_iter().filter_map(|d|
        d.manifest(branch).map(|(gid,_)| (d.id,gid))).collect();
    out.sort_unstable();
    if out.windows(2).any(|w| w[0].0 == w[1].0) { return None; }
    Some(out)
}

/// Require the actual, non-DLC InstalledDepots records for the same selected
/// target, not a language string or a successful but incomplete request.
pub fn content_proven(target: &[(u32,u64)], installed: &[(u32,u64)]) -> bool {
    !target.is_empty() && target.iter().all(|&(id,gid)| id != 0 && gid != 0
        && installed.iter().filter(|(d,_)| *d == id).count() == 1
        && installed.contains(&(id,gid)))
}

/// A persisted platform from our successful downloader is usable only with
/// matching base-depot evidence. Otherwise require one unambiguous explicit
/// OS from the observed installed depot IDs; never guess default Windows.
pub fn content_platform(app: &OwnedApp, installed: &[(u32,u64)], recorded: Option<&str>) -> Option<&'static str> {
    let main: Vec<_> = app.depots.iter().filter(|d| base_depot(d)
        && installed.iter().any(|&(id,gid)| id == d.id && gid != 0)).collect();
    if main.is_empty() { return None; }
    let platforms = ["linux", "windows", "macos"];
    if let Some(os) = platforms.into_iter().find(|&os| Some(os) == recorded) {
        return main.iter().any(|d| for_os(d,os)).then_some(os);
    }
    let mut observed = platforms.into_iter().filter(|os| main.iter().any(|d|
        !d.os.is_empty() && for_os(d,os)));
    let one = observed.next()?;
    observed.next().is_none().then_some(one)
}

// Only an admitted locale shape may identify content. Unrecognized
// regions, scripts, extra variants/extensions and private suffixes remain
// opaque tokens; they must not become a neighboring Steam language.
fn locale_parts<'a>(
    mut parts: impl Iterator<Item = &'a str>,
    scripts: &[&str],
    regions: &[&str],
) -> Option<(Option<&'a str>, Option<&'a str>)> {
    let first = parts.next();
    let (script, region) = if first.is_some_and(|s| scripts.contains(&s)) {
        (first, parts.next())
    } else {
        (None, first)
    };
    if parts.next().is_some() || region.is_some_and(|r| !regions.contains(&r)) {
        return None;
    }
    Some((script, region))
}

fn fallbacks(lang: &str) -> &'static [&'static str] {
    match lang {
        "brazilian" => &["portuguese"],
        "portuguese" => &["brazilian"],
        "spanish" => &["latam"],
        "latam" => &["spanish"],
        "schinese" => &["tchinese"],
        "tchinese" => &["schinese"],
        "sc_schinese" | "sc-schinese" => &["schinese", "tchinese"],
        "korean" => &["koreana"],
        _ => {
            // A missing subtag makes this a malformed locale, not a
            // platform-language alias. Preserve opaque saved keys and do
            // not infer a supported variant from a broken UI locale.
            if lang.split(['-', '_']).any(str::is_empty) {
                return &[];
            }
            let mut parts = lang.split(['-', '_']);
            match parts.next().unwrap_or("") {
                "zh" => match locale_parts(parts, &["hans", "hant"], &["cn", "sg", "tw", "hk", "mo"]) {
                    Some((Some("hant"), _)) | Some((None, Some("tw" | "hk" | "mo"))) => &["tchinese", "schinese"],
                    Some(_) => &["schinese", "tchinese"],
                    None => &[],
                },
                "pt" => match locale_parts(parts, &["latn"], &["br", "pt"]) {
                    Some((_, Some("br"))) => &["brazilian", "portuguese"],
                    Some(_) => &["portuguese", "brazilian"],
                    None => &[],
                },
                "es" => match locale_parts(parts, &["latn"], &["es", "419", "mx", "ar", "cl", "co", "pe", "latam",
                    "bo", "cr", "cu", "do", "ec", "gt", "hn", "ni", "pa", "pr", "py", "sv", "uy", "ve"]) {
                    Some((_, Some("es") | None)) => &["spanish", "latam"],
                    Some(_) => &["latam", "spanish"],
                    None => &[],
                },
                "ko" => match locale_parts(parts, &["kore", "hang"], &["kr", "kp"]) {
                    Some(_) => &["koreana"],
                    None => &[],
                },
                _ => &[],
            }
        }
    }
}

// The additional standard locale aliases are a UI preference only. They
// must never canonicalize stored custom tokens, mounted content, or commands.
fn ui_fallbacks(lang: &str) -> &'static [&'static str] {
    let existing = fallbacks(lang);
    if !existing.is_empty() {
        return existing;
    }
    let mut parts = lang.split(['-', '_']);
    let primary = parts.next().unwrap_or("");
    let is_script = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_alphabetic());
    let is_region = |s: &str| (s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
        || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()));
    // UI language, optional script and region. A malformed or custom
    // suffix is not evidence of a known locale; keep its old fallback.
    match parts.next() {
        None => {}
        Some(s) if is_script(s) => {
            if parts.next().is_some_and(|r| !is_region(r)) || parts.next().is_some() {
                return &[];
            }
        }
        Some(s) if is_region(s) && parts.next().is_none() => {}
        _ => return &[],
    }
    match primary {
        "ar" => &["arabic"],
        "bg" => &["bulgarian"],
        "cs" => &["czech"],
        "da" => &["danish"],
        "nl" => &["dutch"],
        "en" => &["english"],
        "fi" => &["finnish"],
        "fr" => &["french"],
        "de" => &["german"],
        "el" => &["greek"],
        "hu" => &["hungarian"],
        "id" => &["indonesian"],
        "it" => &["italian"],
        "ja" | "jp" => &["japanese"],
        "ms" => &["malay"],
        "no" | "nb" | "nn" => &["norwegian"],
        "pl" => &["polish"],
        "ro" => &["romanian"],
        "ru" => &["russian"],
        "sv" => &["swedish"],
        "th" => &["thai"],
        "tr" => &["turkish"],
        "uk" => &["ukrainian"],
        "vi" => &["vietnamese"],
        _ => &[],
    }
}

/// Preserve an actual game selection even when newer online metadata has
/// changed since that build was installed. Keep it visible in the response.
/// Unknown caches can have no language list at all.
pub fn resolve(app: Option<&OwnedApp>, explicit: &str, installed: Option<&str>, steam_ui: Option<&str>) -> Selection {
    let available = app.map(choices).unwrap_or_default();
    let chosen = canonical_token(explicit).or_else(|| installed.and_then(canonical_token));
    resolve_choices(app, available, chosen, steam_ui.and_then(token))
}

fn resolve_choices(app: Option<&OwnedApp>, mut available: Vec<String>, chosen: Option<String>, steam_ui: Option<String>) -> Selection {
    let current = chosen.unwrap_or_else(|| {
        let ui = steam_ui.unwrap_or_else(|| "english".to_owned());
        if available.is_empty() || available.contains(&ui) {
            let inferred = canonical_token(&ui).unwrap_or(ui);
            // Unknown metadata permits the old UI fallback; explicit
            // refusal does not. With no admissible option, leave the
            // inferred selection unknown rather than inventing a target.
            if app.is_some_and(|app| explicitly_denied(app, &inferred)) {
                return String::new();
            }
            return inferred;
        }
        ui_fallbacks(&ui)
            .iter()
            .copied()
            .find(|&name| available.iter().any(|v| v.as_str() == name))
            .or_else(|| available.iter().any(|v| v == "english").then_some("english"))
            .unwrap_or(&available[0])
            .to_owned()
    });
    insert(&mut available, &current);
    Selection { current, available }
}

/// Existing installs may predate the current table or use custom content
/// tags. Leave those download preferences intact without exposing a
/// store-only tag as a Steamworks language. No metadata is written here.
pub fn for_runtime(app: Option<&OwnedApp>, installed: Option<&str>, steam_ui: Option<&str>) -> Selection {
    let available = app.map(choices).unwrap_or_default();
    let game = installed.and_then(canonical_token).filter(|s| platform_key(s));
    let ui = steam_ui.and_then(token).filter(|s| platform_key(s) || !fallbacks(s).is_empty()
        || (!available.is_empty() && !ui_fallbacks(s).is_empty()));
    resolve_choices(app, available, game, ui)
}


/// Project a native launch's mounted language, not its stored/next-update
/// preference. A receipt for another owner or launched copy supplies no
/// language; the caller keeps the existing unknown-language fallback.
pub(crate) fn runtime_mounted_language<'a>(
    owner: model::SteamId,
    login: u64,
    app: model::AppId,
    install_dir: &std::path::Path,
    mounted: &'a crate::ipc::LanguageContent,
) -> Option<&'a str> {
    if owner == 0 || login == 0 || app == 0 || install_dir.as_os_str().is_empty()
        || mounted.owner != Some(owner)
        || mounted.app_id != app || mounted.install_dir.as_path() != install_dir
        || mounted.build == 0 || mounted.depots.is_empty()
        || mounted.depots.iter().any(|&(id, gid)| id == 0 || gid == 0)
    {
        return None;
    }
    mounted.mounted.as_deref().filter(|language| platform_key(language))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentPhase { Submitted, Accepted, Rejected, Failed, Cancelled, Unverified, Mounted }

/// Only the real actor owns the sender. A replica, ordinary Install or
/// unrelated completion for the same AppID cannot publish to this channel.
#[derive(Clone, Debug)]
pub struct ContentRequest {
    binding: std::sync::Arc<ContentBinding>,
    claimed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    out: tokio::sync::watch::Sender<ContentPhase>,
}
impl std::ops::Deref for ContentRequest {
    type Target=ContentBinding;
    fn deref(&self)->&Self::Target {&self.binding}
}

#[derive(Debug)]
pub struct ContentBinding {
    pub(crate) plan: crate::download::FrozenDlcPlan,
    pub(crate) from: crate::ipc::LanguageContent,
    pub(crate) copy: Option<crate::download::LanguageCopy>,
    pub(crate) target_build: u64,
    pub(crate) required: Vec<(u32,u64)>,
    valid: std::sync::atomic::AtomicBool,
}

#[derive(Clone)]
pub struct PendingContent {
    view: tokio::sync::watch::Receiver<ContentPhase>,
    binding: std::sync::Arc<ContentBinding>,
}
impl PendingContent {
    pub fn phase(&self) -> ContentPhase {
        let phase = *self.view.borrow();
        if matches!(phase, ContentPhase::Submitted | ContentPhase::Accepted) && self.view.has_changed().is_err() {
            ContentPhase::Unverified
        } else { phase }
    }
    pub fn retire(&self) { self.binding.valid.store(false, std::sync::atomic::Ordering::Release); }
    pub fn current_mount(&self, completed:bool) -> bool { crate::download::language_mount_current(&self.binding,completed) }
}

impl ContentRequest {
    pub(crate) fn new(req: crate::download::InstallRequest, login: u64, from: crate::ipc::LanguageContent,
        all_source: Vec<(u32,u64)>, target_build: u64, required: Vec<(u32,u64)>, copy: Option<crate::download::LanguageCopy>) -> Option<(Self,PendingContent)> {
        use std::sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let owner = from.owner?;
        let folder = from.install_dir.file_name()?.to_str()?;
        if !local::is_valid_folder_name(folder) || from.install_dir != req.library.join("steamapps/common").join(folder)
            || from.app_id != req.app_id || from.branch != req.branch || target_build == 0
            || !platform_key(&req.language) || !req.add_dlc.is_empty() || !req.skip_dlc.is_empty()
            || required.is_empty() || !content_proven(&from.depots,&all_source) {
            return None;
        }
        // Already installed non-target depots may stay only at the exact reviewed
        // manifest. Language confirmation cannot authorize a new/changed DLC.
        let mut targets = required.clone();
        targets.extend(all_source.iter().copied().filter(|(id,_)| !required.iter().any(|(d,_)| d==id)));
        targets.sort_unstable();
        let plan = crate::download::FrozenDlcPlan { owner, login_epoch:login,
            ticket:NEXT.fetch_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)).ok()?,
            app_id:req.app_id, request:req, installed_build:from.build, depot_manifests:all_source,
            target_manifests:targets };
        if !plan.is_well_formed() { return None; }
        let (out,view) = tokio::sync::watch::channel(ContentPhase::Submitted);
        let binding=Arc::new(ContentBinding {plan,from,target_build,required,copy,valid:AtomicBool::new(true)});
        Some((Self {binding:binding.clone(),claimed:Arc::new(AtomicBool::new(false)),out},
            PendingContent {view,binding}))
    }
    pub(crate) fn claim(&self) -> bool {
        !self.claimed.swap(true,std::sync::atomic::Ordering::AcqRel)
    }
    /// Only the actor that claimed this request and observed its accepted
    /// user cancellation can retire a Submitted review without pretending it
    /// was Accepted. A late acceptance, rejection or completion cannot replace
    /// this terminal value; it belongs to this exact watch binding only.
    pub(crate) fn report_user_cancelled(&self) -> bool {
        use ContentPhase::*;
        if !self.claimed.load(std::sync::atomic::Ordering::Acquire) { return false; }
        self.out.send_if_modified(|p| {
            if matches!(*p, Submitted | Accepted) {
                *p = Cancelled;
                true
            } else { false }
        })
    }

    pub(crate) fn report(&self, next: ContentPhase) {
        use ContentPhase::*;
        self.out.send_if_modified(|p| {
            if matches!((*p,next),(Submitted,Accepted|Rejected)|(Accepted,Unverified|Failed|Cancelled|Mounted)) {
                *p=next; true
            } else { false }
        });
    }
}

impl ContentBinding {
    pub(crate) fn live(&self) -> bool { self.valid.load(std::sync::atomic::Ordering::Acquire) }
    pub(crate) fn catalog_matches(&self, app:&OwnedApp) -> bool {
        let r=&self.plan.request;
        app.app_id==self.plan.app_id && !app.is_dlc() && local::is_valid_folder_name(&app.install_dir)
            && self.from.install_dir==r.library.join("steamapps/common").join(&app.install_dir)
            && app.branches.iter().any(|b|b.name==r.branch && !b.password && b.build_id==self.target_build)
            && content_target(app,&r.platform,&r.branch,&r.language).as_ref()==Some(&self.required)
    }
    pub(crate) fn matches_mount(&self, read:&crate::ipc::LanguageContent, completed:bool) -> bool {
        let p=&self.plan; let r=&p.request;
        self.live() && read.owner==Some(p.owner) && read.app_id==p.app_id
            && read.install_dir==self.from.install_dir && read.branch==r.branch
            && if completed {
                read.build==self.target_build && read.platform.as_deref()==Some(r.platform.as_str())
                    && read.mounted.as_deref()==Some(r.language.as_str()) && content_proven(&self.required,&read.depots)
            } else {read==&self.from}
    }
}

// Source-only fixture shared by the actual actor and worker unit tests.
// Paths describe an invented copy; none of these tests open it.
#[cfg(test)]
pub(crate) fn synthetic_language_job_for(language: &str) -> (ContentRequest, PendingContent) {
    let lib=std::path::PathBuf::from(if cfg!(windows) {r"C:\synthetic-card"} else {"/synthetic-card"});
    let from=crate::ipc::LanguageContent {app_id:42,owner:Some(11),install_dir:lib.join("steamapps/common/title"),
        branch:"public".into(),build:2,mounted:Some("english".into()),platform:Some("linux".into()),depots:vec![(3,30)]};
    let req=crate::download::InstallRequest {app_id:42,library:lib.clone(),steam_root:lib,
        #[cfg(all(target_os="linux",target_arch="aarch64"))] target:None,
        branch:"public".into(),language:language.into(),platform:"linux".into(),skip_dlc:vec![],add_dlc:vec![]};
    ContentRequest::new(req,21,from,vec![(3,30),(7,70)],3,vec![(4,40)],None).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::DepotInfo;

    fn synthetic_language_job() -> (ContentRequest,PendingContent) {
        synthetic_language_job_for("french")
    }

    #[test]
    fn m30b_claimed_language_cancellation_is_terminal_without_fake_acceptance() {
        use ContentPhase::*;
        let (job, view) = synthetic_language_job();
        assert!(!job.report_user_cancelled(), "only the claimed actor may cancel");
        assert_eq!(view.phase(), Submitted);
        assert!(job.claim());
        job.report(Cancelled);
        assert_eq!(view.phase(), Submitted, "ordinary report cannot invent an unadmitted cancel");
        assert!(job.report_user_cancelled());
        assert_eq!(view.phase(), Cancelled);
        for late in [Accepted, Rejected, Mounted, Failed, Unverified, Cancelled] {
            job.report(late);
        }
        assert!(!job.report_user_cancelled());
        assert_eq!(view.phase(), Cancelled);
        let (next, next_view) = synthetic_language_job_for("schinese");
        assert_ne!(job.plan.ticket, next.plan.ticket);
        assert!(next.claim());
        assert_eq!(next_view.phase(), Submitted);
        next.report(Accepted);
        assert!(next.report_user_cancelled());
        next.report(Mounted);
        assert_eq!(next_view.phase(), Cancelled);
        assert_eq!(view.phase(), Cancelled);
    }

    #[test]
    fn w41_language_source_target_and_unchanged_extras_are_distinct() {
        let (job,_)=synthetic_language_job();
        assert!(job.matches_mount(&job.from,false));
        assert!(!job.matches_mount(&job.from,true));
        assert!(!job.plan.matches_scope(11,22));
        assert!(!job.plan.matches_scope(12,21));
        assert!(job.plan.matches_target(&[(3,30),(4,40),(7,70)]));
        assert!(!job.plan.matches_target(&[(3,30),(4,40),(7,71)]));
        let mounted=crate::ipc::LanguageContent {build:3,mounted:Some("french".into()),depots:vec![(3,30),(4,40)],..job.from.clone()};
        assert!(job.matches_mount(&mounted,true));
        for bad in [
            crate::ipc::LanguageContent{owner:Some(12),..mounted.clone()},
            crate::ipc::LanguageContent{app_id:77,..mounted.clone()},
            crate::ipc::LanguageContent{branch:"beta".into(),..mounted.clone()},
            crate::ipc::LanguageContent{install_dir:mounted.install_dir.join("another"),..mounted.clone()},
            crate::ipc::LanguageContent{platform:Some("windows".into()),..mounted.clone()},
            crate::ipc::LanguageContent{mounted:None,..mounted.clone()},
            crate::ipc::LanguageContent{depots:vec![(7,40)],..mounted.clone()},
            crate::ipc::LanguageContent{depots:vec![(4,40),(4,40)],..mounted.clone()},
        ] {assert!(!job.matches_mount(&bad,true));}
    }

    #[test]
    fn w41_language_receipts_do_not_cross_requests_or_invent_admission() {
        use ContentPhase::*;
        let (old,old_view)=synthetic_language_job(); let (new,new_view)=synthetic_language_job();
        assert_ne!(old.plan.ticket,new.plan.ticket);
        assert!(old.claim()); assert!(!old.clone().claim());
        old.report(Mounted); assert_eq!(old_view.phase(),Submitted);
        old.report(Accepted); assert_eq!(old_view.phase(),Accepted);
        assert_eq!(new_view.phase(),Submitted);
        old_view.retire(); assert!(!old.matches_mount(&old.from,false));
        old.report(Unverified); old.report(Mounted);
        assert_eq!(old_view.phase(),Unverified);
        new.report(Rejected);new.report(Accepted);
        assert_eq!(new_view.phase(),Rejected);
        let (lost,pending)=synthetic_language_job();drop(lost);assert_eq!(pending.phase(),Unverified);
    }

    fn title(languages: &[&str]) -> OwnedApp {
        OwnedApp {
            supported_languages: languages.iter().copied().map(String::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn m44d_regional_script_readback() {
        let app = title(&["english", "brazilian", "portuguese", "latam", "spanish", "welsh"]);
        for (locale, expected) in [
            ("pt-Latn-BR", "brazilian"), ("pt-Latn-PT", "portuguese"),
            ("es-Latn-MX", "latam"), ("es-Latn-419", "latam"),
            ("es-Latn-ES", "spanish"),
        ] {
            assert_eq!(canonical_token(locale).as_deref(), Some(expected), "{locale}");
            assert_eq!(resolve(Some(&app), "", None, Some(locale)).current, expected);
            assert_eq!(for_runtime(Some(&app), Some(locale), Some("english")).current, expected);
        }
    }

    #[test]
    fn m44d_shared_data_is_not_an_unsupported_platform_build() {
        let mut app = title(&["english", "brazilian", "portuguese", "latam", "spanish", "welsh"]);
        app.app_id = 42;
        let depot = |id, os:&str, lang:&str, branch:&str, gid| DepotInfo {
            id, os:os.into(), language:lang.into(), manifests:vec![(branch.into(),gid,1)],
            ..Default::default()
        };
        app.depots = vec![depot(1,"","","public",11), depot(2,"windows","","public",22)];
        let target=content_target(&app,"windows","public","brazilian").unwrap();
        assert_eq!(target, vec![(1,11),(2,22)]);
        assert!(content_proven(&target,&[(1,11),(2,22)]));
        assert_eq!(content_target(&app,"windows","public","es-MX"),Some(target.clone()));
        assert!(mounted_content_proven(&app,"windows","public","pt-BR",&[(1,11),(2,22)]));
        assert!(!content_proven(&target,&[(1,11),(2,99)]));
        assert_eq!(in_game_only(&app), ["welsh"]);
        assert!(content_target(&app,"windows","public","welsh").is_none());
        app.denied_languages.push("brazilian".into());
        assert!(content_target(&app,"windows","public","pt-BR").is_none());
        assert!(mounted_content_proven(&app,"windows","public","pt-BR",&[(1,11),(2,22)]));
        assert!(content_target(&app,"linux","public","latam").is_none(), "shared neutral data is not a Linux build");
        assert!(content_target(&app,"macos","public","latam").is_none());
        assert!(!mounted_content_proven(&app,"linux","public","latam",&[(1,11)]));
        app.depots.push(depot(3,"linux","","other",33));
        assert!(content_target(&app,"linux","public","latam").is_none(), "only another branch has the Linux build");
        app.depots.push(depot(4,"linux","","public",44));
        assert_eq!(content_target(&app,"linux","public","latam"),Some(vec![(1,11),(4,44)]));
        assert!(!mounted_content_proven(&app,"linux","public","latam",&[(1,11),(3,33)]));
        assert!(mounted_content_proven(&app,"linux","public","latam",&[(1,11),(4,44)]));
        app.depots = vec![depot(1,"","","public",11),
            DepotInfo {dlc_app:Some(99),..depot(2,"windows","","public",22)}];
        assert_eq!(content_target(&app,"linux","public","latam"),Some(vec![(1,11)]));
        assert!(mounted_content_proven(&app,"linux","public","latam",&[(1,11)]));
        // Keep ordinary 64-bit precedence, not a platform denial merely
        // because a compatible legacy 32-bit depot was superseded.
        app.depots = vec![
            DepotInfo {arch:"64".into(),..depot(1,"","","public",11)},
            DepotInfo {arch:"32".into(),..depot(4,"linux","","public",44)},
        ];
        assert_eq!(content_target(&app,"linux","public","latam"),Some(vec![(1,11)]));
        assert!(content_target(&app,"windows","public","latam").is_none());
    }

    #[test]
    fn w32_language_content_requires_same_os_branch_and_main_game_manifest() {
        let depot = |id,os:&str,lang:&str,branch:&str,gid| DepotInfo {
            id, os:os.into(), language:lang.into(), manifests:vec![(branch.into(),gid,1)],
            ..Default::default()
        };
        let mut app = title(&["english","french"]);
        app.app_id = 42;
        app.depots = vec![depot(1,"linux","","public",11), depot(2,"linux","english","public",22),
            depot(3,"windows","french","public",33), depot(4,"linux","french","other",44),
            DepotInfo { dlc_app:Some(99), ..depot(5,"linux","french","public",55) },
            depot(6,"linux","french","public",0)];
        assert_eq!(content_platform(&app,&[(1,11),(2,22)],None),Some("linux"));
        assert!(content_target(&app,"linux","public","french").is_none());
        let english=content_target(&app,"linux","public","english").unwrap();
        assert!(content_proven(&english,&[(1,11),(2,22)]));
        assert!(!content_proven(&english,&[(1,11),(2,99),(3,33)]));
        assert!(!content_proven(&english,&[(1,11),(2,22),(2,99)]));
        app.depots.push(depot(7,"linux","french","public",77));
        let french=content_target(&app,"linux","public","french").unwrap();
        assert!(!content_proven(&french,&[(1,11),(3,33),(5,55)]));
        assert!(content_proven(&french,&[(1,11),(7,77)]));
        // A declared all-language title may legitimately use a neutral pack.
        app.depots=vec![depot(8,"linux","","public",88)];
        let shared=content_target(&app,"linux","public","french").unwrap();
        assert!(content_proven(&shared,&[(8,88)]));
        assert!(!content_proven(&shared,&[(8,89)]));
    }

    #[test]
    fn game_language_order_does_not_depend_on_aurora_locale() {
        let app = title(&["japanese", "english", "latam", "tchinese"]);
        for (explicit, installed, ui, expected) in [
            ("english", Some("japanese"), "spanish", "english"),
            ("", Some("japanese"), "spanish", "japanese"),
            ("", None, "spanish", "latam"),
            ("", None, "SCHINESE", "tchinese"),
            ("", None, "japanese", "japanese"),
            ("", None, "polish", "english"),
            ("", Some(" german "), "english", "german"),
            ("", Some("bad\0value"), "english", "english"),
        ] {
            let answer = resolve(Some(&app), explicit, installed, Some(ui));
            assert_eq!(answer.current, expected);
            assert!(answer.available.contains(&answer.current));
        }
        let strict = title(&["koreana", "japanese"]);
        assert_eq!(resolve(Some(&strict), "", None, None).current, "koreana");
        assert_eq!(resolve(None, "", None, None).available, ["english"]);
        assert_eq!(resolve(None, "", None, Some("french")).current, "french");
    }

    #[test]
    fn game_language_prefers_modern_flags_and_deduplicates() {
        let info = vdf::parse(
            r#"
          "common" {
            "languages" { "stale" "1" "french" "1" }
            "supported_languages" {
               "japanese" { "supported" "true" }
               "french" { "supported" "0" "full_audio" "true" }
               "schinese" { "supported" "1" }
               "JAPANESE" { "supported" "true" }
               "comma,code" { "supported" "true" }
               "german" { "subtitles" "true" }
            }
          }"#,
        )
        .unwrap();
        let (supported, denied) = declared(info.obj("common").unwrap());
        assert_eq!(supported, ["japanese", "schinese"]);
        assert_eq!(denied, ["french"]);
        let legacy = vdf::parse(r#""common" { "languages" { "danish" "1" "dutch" "0" } }"#).unwrap();
        let (supported, denied) = declared(legacy.obj("common").unwrap());
        assert_eq!(supported, ["danish"]);
        assert!(denied.is_empty());

        for denial in [r#"{ "supported" "0" }"#, r#""FaLsE""#] {
            let contradicted = vdf::parse(&format!(
                r#""common" {{
                    "supported_languages" {{
                        "FrEnCh" {denial}
                        "japanese" {{ "subtitles" "1" }}
                    }}
                    "languages" {{ "french" "1" "japanese" "1" }}
                }}"#
            ))
            .unwrap();
            let (supported, denied) = declared(contradicted.obj("common").unwrap());
            assert_eq!(supported, ["japanese"]);
            assert_eq!(denied, ["french"]);
        }

        let denied_only = vdf::parse(
            r#""common" {
                "supported_languages" { "french" { "supported" "false" } }
                "languages" { "french" "1" }
            }"#,
        )
        .unwrap();
        let (supported, denied) = declared(denied_only.obj("common").unwrap());
        assert!(supported.is_empty());
        assert_eq!(denied, ["french"]);
        let absent = vdf::parse(r#""common" { "name" "Fixture" }"#).unwrap();
        let (supported, denied) = declared(absent.obj("common").unwrap());
        assert!(supported.is_empty());
        assert!(denied.is_empty());
    }

    #[test]
    fn m48v_modern_regional_refusals_hide_only_their_exact_language() {
        let info = vdf::parse(r#"
            "common" {
                "supported_languages" {
                    "Brazilian" { "supported" "true" }
                    "PT_BR" { "supported" "false" }
                    "Portuguese" { "supported" "1" }
                    "ES-419" "false"
                    "LATAM" "1"
                    "Spanish" "1"
                    "ZH_TW" "0"
                    "tchinese" "1"
                    "schinese" "1"
                    "koreana" "true"
                    " KO " "false"
                    "DE" "true"
                    "custom_pack" "true"
                }
            }
        "#).unwrap();
        let (supported_languages, denied_languages) = declared(info.obj("common").unwrap());
        let app = OwnedApp { supported_languages, denied_languages, ..Default::default() };
        assert_eq!(app.supported_languages,
            ["portuguese", "spanish", "schinese", "de", "custom_pack"]);
        assert_eq!(choices(&app), ["portuguese", "spanish", "schinese"]);
        assert_eq!(in_game_only(&app), ["de", "custom_pack"]);
        for (ui, expected) in [("pt-BR", "portuguese"), ("es-419", "spanish"), ("zh-TW", "schinese")] {
            let runtime = for_runtime(Some(&app), None, Some(ui));
            assert_eq!(runtime.current, expected, "{ui}");
            assert_eq!(runtime.available, choices(&app));
        }
    }

    #[test]
    fn m48v_regional_refusal_survives_legacy_and_depot_fallback() {
        let info = vdf::parse(r#"
            "common" {
                "supported_languages" { "brazilian" "1" "pt-br" "0" }
                "languages" { "brazilian" "1" "english" "1" }
            }
        "#).unwrap();
        let (supported, denied) = declared(info.obj("common").unwrap());
        assert_eq!(supported, ["english"]);
        assert_eq!(denied, ["pt-br"]);

        // Raw cached records still go through the same refusal on projection.
        let mut app = title(&["BRAZILIAN", "pt_BR", "Portuguese"]);
        app.app_id = 42;
        app.denied_languages = vec![" PT-br ".into(), "pt-custom".into()];
        assert_eq!(choices(&app), ["portuguese"]);
        assert!(in_game_only(&app).is_empty());
        let depot = |id, language: &str| DepotInfo {
            id, language: language.into(), os: "linux".into(),
            manifests: vec![("public".into(), u64::from(id), 1)],
            ..Default::default()
        };
        app.depots = vec![depot(2, "brazilian"), depot(3, "portuguese")];
        assert_eq!(content_target(&app, "linux", "public", "pt-BR"), None);
        assert_eq!(content_target(&app, "linux", "public", "PT_pt"), Some(vec![(3, 3)]));
        assert!(mounted_content_proven(&app, "linux", "public", "pt-BR", &[(2, 2)]));
        app.supported_languages.clear();
        assert_eq!(choices(&app), ["portuguese"]);
        // Unknown/custom tokens are not mapped through UI fallback.
        app.denied_languages = vec!["pt-custom".into(), "Portuguese (Brazil)".into()];
        assert_eq!(choices(&app), ["brazilian", "portuguese"]);
    }

    #[test]
    fn game_language_store_only_is_visible_but_never_sent_to_the_api() {
        let app = title(&["welsh", "arabic", "irish", "schinese", "welsh", "bad,tag", "english"]);
        assert_eq!(in_game_only(&app), ["welsh", "irish"]);
        assert_eq!(choices(&app), ["arabic", "schinese", "english"]);
        let runtime = for_runtime(Some(&app), Some("welsh"), Some("irish"));
        assert_eq!(runtime.current, "english");
        assert!(!runtime.available.iter().any(|id| id == "welsh"));
        assert_eq!(resolve(Some(&app), "", Some("welsh"), None).current, "welsh");
        assert_eq!(for_runtime(Some(&app), Some("ARABIC"), None).current, "arabic");
        assert_eq!(for_runtime(None, Some("fr"), Some("zh-TW")).current, "tchinese");
        assert_eq!(PLATFORM.len(), 31);
        assert_eq!(
            PLATFORM.iter().collect::<std::collections::HashSet<_>>().len(),
            PLATFORM.len()
        );
    }

    #[test]
    fn game_language_depot_fallback_excludes_other_products() {
        let d = |language: &str| DepotInfo {
            id: 7,
            language: language.into(),
            manifests: vec![("public".into(), 1, 1)],
            ..Default::default()
        };
        let mut app = title(&[]);
        app.depots = vec![
            d("german"),
            d("german"),
            d(""),
            DepotInfo { id: 0, ..d("ukrainian") },
            DepotInfo { manifests: vec![("public".into(), 0, 1)], ..d("thai") },
            DepotInfo { low_violence: true, ..d("tchinese") },
            DepotInfo {
                dlc_app: Some(100),
                ..d("italian")
            },
            DepotInfo {
                shared_install: true,
                ..d("french")
            },
            DepotInfo {
                realm: "steamchina".into(),
                ..d("schinese")
            },
        ];
        assert_eq!(choices(&app), ["german"]);
        // An explicit current catalog is a preference choice, not a
        // promise about the matching content having been mounted.
        app.supported_languages = vec!["thai".into(), "japanese".into(), "english".into()];
        assert_eq!(choices(&app), ["thai", "japanese", "english"]);
    }

    #[test]
    fn game_language_maps_chinese_and_regional_tags_without_overriding_choice() {
        let both_zh = title(&["english", "schinese", "tchinese", "brazilian", "portuguese", "latam", "spanish", "koreana"]);
        for (ui, expected) in [
            ("sc_schinese", "schinese"),
            ("zh-CN", "schinese"),
            ("zh_SG", "schinese"),
            ("zh-Hans-TW", "schinese"),
            ("zh-TW", "tchinese"),
            ("zh-HK", "tchinese"),
            ("zh_MO", "tchinese"),
            ("zh-Hant-CN", "tchinese"),
            ("pt-BR", "brazilian"),
            ("es-419", "latam"),
            ("ko-KR", "koreana"),
        ] {
            let answer = resolve(Some(&both_zh), "", None, Some(ui));
            assert_eq!(answer.current, expected, "{ui}");
            assert!(!answer.available.iter().any(|v| v == &ui.to_ascii_lowercase()));
        }
        let only_tc = title(&["english", "tchinese"]);
        assert_eq!(resolve(Some(&only_tc), "", None, Some("sc_schinese")).current, "tchinese");
        assert_eq!(resolve(Some(&only_tc), "", None, Some("zh-CN")).current, "tchinese");
        let only_sc = title(&["english", "schinese"]);
        assert_eq!(resolve(Some(&only_sc), "", None, Some("zh-HK")).current, "schinese");
        assert_eq!(resolve(Some(&only_sc), "tchinese", None, Some("zh-CN")).current, "tchinese");
        assert_eq!(resolve(Some(&only_tc), "", Some("schinese"), Some("zh-TW")).current, "schinese");
        let no_zh = title(&["english", "japanese"]);
        assert_eq!(resolve(Some(&no_zh), "", None, Some("zh-TW")).current, "english");
        assert_eq!(resolve(Some(&no_zh), "", None, Some("bad,zh-TW")).current, "english");
        let no_en = title(&["koreana", "japanese"]);
        assert_eq!(resolve(Some(&no_en), "", None, Some("zh-TW")).current, "koreana");
    }

    #[test]
    fn w52_ui_locales_choose_only_a_declared_steam_language() {
        for (ui, expected) in [
            ("ar-SA", "arabic"), ("bg-BG", "bulgarian"), ("cs-CZ", "czech"),
            ("da-DK", "danish"), ("nl-NL", "dutch"), ("en-GB", "english"),
            ("fi-FI", "finnish"), ("fr_FR", "french"), ("de-DE", "german"),
            ("el-GR", "greek"), ("hu-HU", "hungarian"), ("id-ID", "indonesian"),
            ("it-IT", "italian"), ("ja-JP", "japanese"), ("ms-MY", "malay"),
            ("nb-NO", "norwegian"), ("pl-PL", "polish"), ("ro-RO", "romanian"),
            ("ru-RU", "russian"), ("sv-SE", "swedish"), ("th-TH", "thai"),
            ("tr-TR", "turkish"), ("uk-UA", "ukrainian"), ("vi-VN", "vietnamese"),
            ("FR", "french"), ("de", "german"), (" ja_JP ", "japanese"),
            ("ja-Latn-JP", "japanese"),
        ] {
            let app = title(&["english", expected]);
            let choice = resolve(Some(&app), "", None, Some(ui));
            assert_eq!(choice.current, expected, "{ui}");
            assert_eq!(choice, for_runtime(Some(&app), None, Some(ui)), "{ui}");
            assert_eq!(choice.available, choices(&app), "{ui}");
        }

        let other = title(&["german", "japanese"]);
        assert_eq!(resolve(Some(&other), "", None, Some("fr-FR")).current, "german");
        assert_eq!(for_runtime(Some(&other), None, Some("fr-FR")).current, "german");
        let english = title(&["japanese", "english", "welsh"]);
        for unknown in ["cy-GB", "custom_pack", "ja--JP", "ja-private", "bad,value"] {
            assert_eq!(resolve(Some(&english), "", None, Some(unknown)).current, "english");
            assert_eq!(for_runtime(Some(&english), None, Some(unknown)).current, "english");
        }
        assert_eq!(resolve(Some(&english), "", None, Some("fr-FR")).current, "english");
    }

    #[test]
    fn w52_ui_locale_aliases_do_not_reinterpret_saved_or_unknown_content() {
        let app = title(&["english", "japanese", "french", "german", "schinese", "tchinese"]);
        for ui in ["ja-JP", "fr_FR", "de-DE", "zh-HK", "zh-Hans-TW"] {
            assert_eq!(resolve(Some(&app), "english", Some("german"), Some(ui)).current, "english");
            assert_eq!(resolve(Some(&app), "", Some("german"), Some(ui)).current, "german");
            assert_eq!(for_runtime(Some(&app), Some("german"), Some(ui)).current, "german");
            for custom in ["custom_pack", "fr", "ja-JP", "de-DE"] {
                let preserved = custom.to_ascii_lowercase();
                assert_eq!(canonical_token(custom).as_deref(), Some(preserved.as_str()));
                assert_eq!(resolve(Some(&app), custom, Some("german"), Some(ui)).current, preserved);
                assert_eq!(resolve(Some(&app), "", Some(custom), Some(ui)).current, preserved);
            }
        }
        // No available metadata: keep old raw resolve / runtime English
        // behavior rather than claiming a new alias is supported.
        let empty = title(&[]);
        for app in [None, Some(&empty)] {
            for (ui, old) in [("ja-JP", "ja-jp"), ("cy-GB", "cy-gb"), ("custom_pack", "custom_pack")] {
                assert_eq!(resolve(app, "", None, Some(ui)).available, [old]);
                assert_eq!(for_runtime(app, None, Some(ui)).available, ["english"]);
            }
            assert_eq!(resolve(app, "", None, Some("zh-HK")).current, "tchinese");
            assert_eq!(for_runtime(app, None, Some("zh-Hans-TW")).current, "schinese");
        }
        assert_eq!(for_runtime(Some(&app), Some("fr"), Some("ja-JP")).current, "japanese");
        assert_eq!(resolve(Some(&app), "", None, Some("zh-HK")).current, "tchinese");
        assert_eq!(resolve(Some(&app), "", None, Some("zh-Hans-TW")).current, "schinese");
    }

    #[test]
    fn m53w_regional_content_aliases_never_reinterpret_opaque_suffixes() {
        let mut app = title(&["english", "schinese", "tchinese", "spanish", "latam", "portuguese", "brazilian", "koreana"]);
        app.app_id = 42;
        let keys = choices(&app);
        app.depots = std::iter::once(model::DepotInfo {
            id: 1, os: "windows".into(), manifests: vec![("public".into(), 11, 1)], ..Default::default()
        }).chain(keys.iter().enumerate().map(|(i, code)| model::DepotInfo {
            id: 2 + i as u32, os: "windows".into(), language: code.clone(),
            manifests: vec![("public".into(), 22 + i as u64, 1)], ..Default::default()
        })).collect();
        let mounted = content_target(&app, "windows", "public", "tchinese").unwrap();
        for raw in ["zh-Hant-TW-x-synthetic", "zh-Hans-Hant", "zh-XX", "zh-TW-Hant",
            "pt-Latn-BR-x-synthetic", "pt-Latn-XX", "pt-Cyrl-BR",
            "es-ES-x-synthetic", "es-XX", "es-Latn-MX-extra", "ko-KR-extra", "ko-XX"] {
            let opaque = raw.to_ascii_lowercase();
            assert!(content_target(&app, "windows", "public", raw).is_none(), "opaque tag authorized a real content target: {raw}");
            assert_eq!(canonical_token(raw).as_deref(), Some(opaque.as_str()), "{raw}");
            assert_eq!(resolve(Some(&app), raw, Some("tchinese"), Some("english")).current, opaque);
            assert_eq!(resolve(Some(&app), "", None, Some(raw)).current, "english");
            assert!(!mounted_content_proven(&app, "windows", "public", raw, &mounted));
        }
        for (raw, key) in [("zh-Hant-TW", "tchinese"), ("zh-Hans-TW", "schinese"),
            ("pt-Latn-BR", "brazilian"), ("pt-Latn-PT", "portuguese"),
            ("es-ES", "spanish"), ("es-Latn-MX", "latam"), ("es-UY", "latam"),
            ("es-Latn-419", "latam"), ("ko-KR", "koreana")] {
            assert_eq!(canonical_token(raw).as_deref(), Some(key), "{raw}");
            let target = content_target(&app, "windows", "public", raw).unwrap();
            assert_eq!(Some(&target), content_target(&app, "windows", "public", key).as_ref());
            assert_eq!(content_proven(&target, &mounted), key == "tchinese");
            assert_eq!(resolve(Some(&app), raw, Some("tchinese"), Some("english")).current, key);
            // A catalog reorder must not reinterpret the same chosen token.
            let mut refreshed = app.clone();
            refreshed.supported_languages.reverse();
            assert_eq!(content_target(&refreshed, "windows", "public", raw), Some(target));
        }
        assert!(mounted_content_proven(&app, "windows", "public", "zh-Hant-TW", &mounted));
    }

    #[test]
    fn m49r_missing_locale_subtag_never_becomes_a_game_language_choice() {
        let app = title(&[
            "english", "schinese", "tchinese", "portuguese", "brazilian",
            "spanish", "latam", "koreana",
        ]);
        for (bad, good, expected) in [
            ("zh--TW", "zh-Hant-TW", "tchinese"),
            ("pt_BR_", "pt-Latn-BR", "brazilian"),
            ("es--419", "es-Latn-419", "latam"),
            ("ko--KR", "ko-KR", "koreana"),
        ] {
            let opaque = bad.to_ascii_lowercase();
            assert_eq!(canonical_token(bad).as_deref(), Some(opaque.as_str()));
            assert_eq!(canonical_token(good).as_deref(), Some(expected));

            // Only real supported game keys are candidates. A malformed
            // UI preference cannot favor either neighboring locale variant.
            for selected in [
                resolve(Some(&app), "", None, Some(bad)),
                for_runtime(Some(&app), None, Some(bad)),
            ] {
                assert_eq!(selected.current, "english");
                assert_eq!(selected.available, choices(&app));
            }
            let saved = resolve(Some(&app), bad, None, Some(good));
            assert_eq!(saved.current, opaque);
            assert!(!choices(&app).contains(&saved.current));
            assert_eq!(for_runtime(Some(&app), Some(bad), Some("english")).current, "english");
        }
    }

    #[test]
    fn switching_to_simplified_chinese_then_following_the_mount_is_reversible() {
        let app = title(&["japanese", "schinese", "tchinese"]);
        for ui in ["japanese", "zh-Hant", "zh-CN", "english"] {
            assert_eq!(resolve(Some(&app), "zh-Hans-CN", Some("japanese"), Some(ui)).current, "schinese");
            assert_eq!(resolve(Some(&app), "", Some("japanese"), Some(ui)).current, "japanese");
            assert_eq!(for_runtime(Some(&app), Some("japanese"), Some(ui)).current, "japanese");
        }
    }

    #[test]
    fn ui_changes_never_replace_explicit_or_manifest_only_game_language() {
        let app = title(&["english", "schinese", "japanese"]);
        for ui in ["english", "zh-CN", "japanese"] {
            assert_eq!(resolve(Some(&app), "japanese", Some("english"), Some(ui)).current, "japanese");
            assert_eq!(resolve(None, "", Some("german"), Some(ui)).current, "german");
            assert_eq!(for_runtime(None, Some("zh-CN"), Some(ui)).current, "schinese");
        }
        assert_eq!(resolve(Some(&app), "", None, Some("zh-CN")),
                   for_runtime(Some(&app), None, Some("zh-CN")));
    }

    #[test]
    fn w52_native_restart_uses_the_exact_mount_not_a_deferred_choice() {
        let app = title(&["english", "french", "schinese"]);
        let dir = std::path::Path::new("synthetic/steamapps/common/title");
        let manifest = |effective: &str, build: u64, depot_manifest: u64| format!(r#"
            "AppState" {{ "appid" "42" "installdir" "title" "StateFlags" "4"
                "buildid" "{build}" "LastOwner" "11"
                "UserConfig" {{ "language" "french" }}
                "MountedConfig" {{ "language" "{effective}" "AuroraPlatform" "linux" }}
                "InstalledDepots" {{ "3" {{ "manifest" "{depot_manifest}" }} }} }}
        "#);

        // Saving or cancelling an update can leave the requested and
        // published languages different. A relaunch keeps the old publish.
        let current = crate::ipc::parse_language_content(42, dir, &manifest("english", 2, 30)).unwrap();
        let mounted = runtime_mounted_language(11, 21, 42, dir, &current);
        assert_eq!(resolve(Some(&app), "french", mounted, Some("schinese")).current, "french");
        for login in [21, 25] {
            let mounted = runtime_mounted_language(11, login, 42, dir, &current);
            assert_eq!(for_runtime(Some(&app), mounted, Some("schinese")).current, "english");
        }
        for (owner, login, app_id) in [(12, 21, 42), (11, 0, 42), (11, 21, 43)] {
            assert_eq!(runtime_mounted_language(owner, login, app_id, dir, &current), None);
        }
        let different_copy = std::path::Path::new("other/steamapps/common/title");
        assert_eq!(runtime_mounted_language(11, 21, 42, different_copy, &current), None);
        let unsupported = crate::ipc::parse_language_content(42, dir, &manifest("custom_pack", 2, 30)).unwrap();
        assert_eq!(runtime_mounted_language(11, 21, 42, dir, &unsupported), None);

        // Only the successful change of MountedConfig changes the launch
        // projection. No read/write or launch actually occurs in the fixture.
        let updated = crate::ipc::parse_language_content(42, dir, &manifest("french", 3, 31)).unwrap();
        let mounted = runtime_mounted_language(11, 25, 42, dir, &updated);
        assert_eq!(for_runtime(Some(&app), mounted, Some("schinese")).current, "french");
    }

    #[test]
    fn game_language_preserves_a_removed_mount_without_converting_custom_tags_to_platform_keys() {
        let app = title(&["english", "japanese"]);
        for explicit in ["", "  ", "bad,value"] {
            let saved = resolve(Some(&app), explicit, Some(" FRENCH "), Some("schinese"));
            assert_eq!(saved.current, "french");
            assert_eq!(saved.available, ["english", "japanese", "french"]);
            assert_eq!(saved, for_runtime(Some(&app), Some(" FRENCH "), Some("schinese")));
        }
        assert_eq!(resolve(Some(&app), "", Some("custom_pack"), Some("schinese")).current, "custom_pack");
        assert_eq!(for_runtime(Some(&app), Some("custom_pack"), Some("schinese")).current, "english");
        assert_eq!(for_runtime(None, Some("german"), Some("schinese")).available, ["german"]);
    }

    #[test]
    fn m28u_launch_readback_survives_missing_content_locale_switch_and_relogin() {
        let app = title(&["english", "schinese", "japanese"]);
        let copy_a = std::path::Path::new("card-a/steamapps/common/title");
        let copy_b = std::path::Path::new("card-b/steamapps/common/title");
        let mounted_a = crate::ipc::LanguageContent {
            app_id: 42,
            owner: Some(11),
            install_dir: copy_a.to_path_buf(),
            branch: "public".into(),
            build: 10,
            mounted: Some("japanese".into()),
            platform: Some("linux".into()),
            depots: vec![(3, 30)],
        };

        // Re-login for the same owner preserves exact-copy mount readback;
        // another owner, another copy, empty path, or zero depot/manifest
        // never supplies a mounted language.
        for login in [21_u64, 22, 99] {
            let lang = runtime_mounted_language(11, login, 42, copy_a, &mounted_a);
            assert_eq!(lang, Some("japanese"));
            for ui in ["en-US", "english", "zh-CN", "schinese", "zh-TW"] {
                assert_eq!(for_runtime(Some(&app), lang, Some(ui)).current, "japanese");
                assert_eq!(for_runtime(None, lang, Some(ui)).current, "japanese");
                assert_eq!(resolve(None, "schinese", lang, Some(ui)).current, "schinese");
            }
        }
        assert_eq!(runtime_mounted_language(12, 22, 42, copy_a, &mounted_a), None);
        assert_eq!(runtime_mounted_language(11, 22, 42, copy_b, &mounted_a), None);
        assert_eq!(runtime_mounted_language(11, 0, 42, copy_a, &mounted_a), None);
        let empty_path = crate::ipc::LanguageContent { install_dir: std::path::PathBuf::new(), ..mounted_a.clone() };
        assert_eq!(runtime_mounted_language(11, 22, 42, std::path::Path::new(""), &empty_path), None);
        for bad_depots in [vec![(0, 30)], vec![(3, 0)], vec![]] {
            let corrupt = crate::ipc::LanguageContent { depots: bad_depots, ..mounted_a.clone() };
            assert_eq!(runtime_mounted_language(11, 22, 42, copy_a, &corrupt), None);
        }

        // When mounted content is missing, explicit override still wins and
        // otherwise falls back cleanly through UI locale -> main language.
        let no_zh = title(&["english", "french"]);
        for (ui, expected_app, expected_no_zh) in [
            ("zh-CN", "schinese", "english"),
            ("zh-TW", "schinese", "english"),
            ("en-US", "english", "english"),
            ("english", "english", "english"),
        ] {
            assert_eq!(for_runtime(Some(&app), None, Some(ui)).current, expected_app);
            assert_eq!(for_runtime(Some(&no_zh), None, Some(ui)).current, expected_no_zh);
            assert_eq!(resolve(Some(&no_zh), "japanese", None, Some(ui)).current, "japanese");
        }
        let no_en = title(&["koreana", "french"]);
        assert_eq!(for_runtime(Some(&no_en), None, Some("zh-CN")).current, "koreana");
        assert_eq!(for_runtime(Some(&no_en), None, Some("en-US")).current, "koreana");
    }
}
