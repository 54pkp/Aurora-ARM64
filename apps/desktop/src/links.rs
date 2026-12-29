//! `steam://` links, single-instance forwarding, and desktop shortcuts.
//!
//! - Aurora can register itself as the handler for `steam://` links
//!   (Settings → Interface). The previous handler is saved so it can be
//!   restored with one click.
//! - Only one copy runs: a second launch (e.g. from a link or shortcut)
//!   forwards its link to the running window over localhost and exits.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::sync::mpsc;

const PORT: u16 = 47_630;

/// Validate an external web URL, allowing only `https://` and `http://` URLs
/// with a non-empty host and no Windows backslash/UNC authority tricks.
pub fn validate_http_url(raw: &str) -> Option<reqwest::Url> {
    let s = raw.trim();
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    let rest = if s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        &s[8..]
    } else if s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")) {
        &s[7..]
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('\\') {
        return None;
    }
    let parsed = reqwest::Url::parse(s).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return None;
    }
    Some(parsed)
}

fn should_block_external_browser(odin_session: Option<&str>) -> bool {
    odin_session == Some("1")
}

pub(crate) fn external_browser_blocked_in_session() -> bool {
    should_block_external_browser(std::env::var("AURORA_ODIN_SESSION").ok().as_deref())
}

/// No external process is launched in the controller-only Odin session.
fn try_external_open(blocked: bool, open: impl FnOnce() -> bool) -> bool {
    !blocked && open()
}

const STORE_PREFERENCES_URL: &str = "https://store.steampowered.com/account/preferences/";

/// This handoff has no caller-provided URL, account identifier or token.
pub(crate) fn store_preferences_url() -> &'static str {
    STORE_PREFERENCES_URL
}

fn store_preferences_browser_allowed(standalone_arm: bool, blocked: bool) -> bool {
    // No native controller-safe browser return/portal has been verified in
    // standalone ARM. Do not bypass the ordinary Odin external-process guard.
    !standalone_arm && !blocked
}

pub(crate) fn store_preferences_browser_available() -> bool {
    store_preferences_browser_allowed(client::STANDALONE_ARM, external_browser_blocked_in_session())
}

/// True is only a queued desktop handoff, not a successful Steam write or
/// even a page-load receipt. The current account UI must independently read.
pub(crate) fn open_store_preferences(ctx: &egui::Context, visit: &std::sync::Weak<()>) -> bool {
    store_preferences_browser_available() && visit.strong_count() != 0
        && handoff(ctx, STORE_PREFERENCES_URL, false, Some(visit.clone()))
}

/// The validated URL suitable for an explicit clipboard handoff.
pub(crate) fn safe_web_target(raw: &str) -> Option<reqwest::Url> {
    page_url(raw, false)
}

/// Open an external web URL unless this session cannot return from a browser.
pub fn open_http(url: &str) -> bool {
    let Some(parsed) = validate_http_url(url) else { return false };
    try_external_open(external_browser_blocked_in_session(), || open::that_detached(parsed.as_str()).is_ok())
}

/// Explicit website buttons only. Keep the user's page open on handoff failure.
pub fn open_page(ctx: &egui::Context, url: &str) {
    handoff(ctx, url, false, None);
}

pub fn open_support(ctx: &egui::Context, url: &str) {
    handoff(ctx, url, true, None);
}

fn page_url(raw: &str, support: bool) -> Option<reqwest::Url> {
    let parsed = validate_http_url(raw)?;
    if !parsed.username().is_empty() || parsed.password().is_some() || raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    if support && (parsed.scheme() != "https" || parsed.host_str() != Some("help.steampowered.com") || parsed.port().is_some()) {
        return None;
    }
    Some(parsed)
}

/// True means the handoff was queued, not that a page loaded.
pub(crate) fn open_notification_page(ctx: &egui::Context, url: &str, ticket: &std::sync::Weak<()>) -> bool {
    ticket.strong_count() != 0 && handoff(ctx, url, false, Some(ticket.clone()))
}

fn handoff(ctx: &egui::Context, raw: &str, support: bool, ticket: Option<std::sync::Weak<()>>) -> bool {
    let Some(url) = page_url(raw, support) else {
        page_error(ctx, i18n::t!("This web link is invalid or not allowed."));
        return false;
    };
    if external_browser_blocked_in_session() {
        page_error(ctx, i18n::t!("Not available in Aurora"));
        return false;
    }
    // A detached launch can succeed even if the desktop opener subsequently exits
    // with an error. Wait off the UI thread, with bounded outstanding launches.
    static BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    use std::sync::atomic::Ordering::Relaxed;
    struct Permit;
    impl Drop for Permit {
        fn drop(&mut self) {
            BUSY.fetch_sub(1, Relaxed);
        }
    }
    if BUSY.try_update(Relaxed, Relaxed, |n| (n < 2).then_some(n + 1)).is_err() {
        page_error(ctx, i18n::t!("The browser is still opening. Try again later."));
        return false;
    }
    let permit = Permit;
    let notify = ctx.clone();
    let worker = std::thread::Builder::new().name("web-handoff".into()).spawn(move || {
        let _permit = permit;
        run_page_opener(&notify, ticket.as_ref(), || open::that(url.as_str()).is_ok());
    });
    if worker.is_err() {
        page_error(ctx, i18n::t!("Couldn't open the browser. Check your default browser and try again."));
        return false;
    }
    true
}

fn run_page_opener(ctx: &egui::Context, ticket: Option<&std::sync::Weak<()>>, open: impl FnOnce() -> bool) {
    // Never keep an obsolete inbox alive while waiting for the worker.
    if ticket.is_some_and(|t| t.strong_count() == 0) {
        return;
    }
    if !open() {
        page_error(ctx, i18n::t!("Couldn't open the browser. Check your default browser and try again."));
    }
}

fn page_error_id() -> egui::Id {
    egui::Id::unique("web-handoff-error")
}

fn page_error(ctx: &egui::Context, message: &'static str) {
    // Keep no URL, browser output, account data or automatic retry in UI state.
    ctx.data_mut(|d| d.insert_temp(page_error_id(), message));
    ctx.request_repaint();
}

pub fn take_page_error(ctx: &egui::Context) -> Option<&'static str> {
    ctx.data_mut(|d| d.remove_temp(page_error_id()))
}

fn strip_steam_scheme(raw: &str) -> Option<&str> {
    let trimmed = raw.trim().trim_matches('"');
    trimmed
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case("steam://"))
        .then(|| &trimmed[8..])
}

/// The page in Aurora a Steam web link stands for, if Aurora has one:
/// profiles (`/profiles/<id>` and custom `/id/<name>` URLs), store pages,
/// and the community pages the hub shows (workshop, guides, discussions…).
pub fn in_app(url: &str) -> Option<(String, Option<String>)> {
    let url = url.trim();
    if let Some(rest) = strip_steam_scheme(url) {
        let (command, target) = rest.split_once('/')?;
        if command.eq_ignore_ascii_case("url") {
            let (destination, id) = target.trim_end_matches('/').split_once('/')?;
            if destination.eq_ignore_ascii_case("SteamIDPage") {
                let id = id.parse::<u64>().ok().filter(|&id| id != 0)?;
                return Some(("profile".into(), Some(id.to_string())));
            }
        }
        if command.eq_ignore_ascii_case("openurl") && validate_http_url(target).is_some() {
            return in_app(target);
        }
        if command.eq_ignore_ascii_case("open") || command.eq_ignore_ascii_case("nav") {
            let mut parts = target.trim_end_matches('/').split('/');
            if let (Some(section), Some(sub), Some(raw_id), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
                && section.eq_ignore_ascii_case("games")
                && sub.eq_ignore_ascii_case("details")
            {
                let id = raw_id.parse::<u32>().ok().filter(|&id| id != 0)?;
                return Some(("library".into(), Some(id.to_string())));
            }
        }
        return None;
    }
    let scheme_len = if url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        8
    } else if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")) {
        7
    } else {
        return None;
    };
    let rest = &url[scheme_len..];
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let parts: Vec<&str> = path.split(['?', '#']).next().unwrap_or_default().split('/').filter(|p| !p.is_empty()).collect();
    match (host, parts.as_slice()) {
        ("steamcommunity.com", [market]) if market.eq_ignore_ascii_case("market") => {
            return Some(("market".into(), None));
        }
        ("steamcommunity.com", [profiles, who, inventory])
            if profiles.eq_ignore_ascii_case("profiles") && inventory.eq_ignore_ascii_case("inventory") =>
        {
            let id = who.parse::<u64>().ok().filter(|&id| id != 0)?;
            return Some(("inventory".into(), Some(id.to_string())));
        }
        ("steamcommunity.com", [kind, who, more @ ..]) if kind.eq_ignore_ascii_case("profiles") || kind.eq_ignore_ascii_case("id") => {
            // Profile lists Aurora shows itself; anything else opens the profile.
            let section = match more.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("games") => "/games",
                Some("badges") => "/badges",
                Some("recommended" | "reviews") => "/reviews",
                Some("groups") => "/groups",
                Some("groupscommon") => "/groupscommon",
                _ => "",
            };
            let who = if kind.eq_ignore_ascii_case("id") { format!("id:{who}") } else { who.parse::<u64>().ok()?.to_string() };
            return Some(("profile".into(), Some(format!("{who}{section}"))));
        }
        ("store.steampowered.com", [page]) if page.eq_ignore_ascii_case("cart") => {
            return Some(("store".into(), Some("cart".into())));
        }
        ("store.steampowered.com", [app, id, ..]) if app.eq_ignore_ascii_case("app") => {
            return Some(("store".into(), Some(format!("app:{}", id.parse::<u64>().ok()?))));
        }
        _ => {}
    }
    let view = crate::builtin::hub::route(url)?;
    Some(view.to_page())
}

/// Safe destination for an external `steam://` or `https://` link (`G02a.07`).
/// Never silently spawns the official Steam client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalRoute {
    /// Handled natively inside Aurora as a page navigation.
    InAppPage { page: String, arg: Option<String> },
    /// Handled natively inside Aurora as a parsed `steam://` action.
    AuroraCommand(Link),
    /// Validated `http://` / `https://` URL for the user's browser (never `steam://`).
    Browser(String),
    /// Rejected or unsupported link; Aurora refuses to hand it to official Steam.
    Blocked,
}

/// Classify an external `steam://` or `https://` link into a safe Aurora route
/// or browser URL without ever silently spawning the official Steam client.
pub fn route_external_link(raw: &str) -> ExternalRoute {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return ExternalRoute::Blocked;
    }
    if let Some((page, arg)) = in_app(trimmed) {
        return ExternalRoute::InAppPage { page, arg };
    }
    if let Some(rest) = strip_steam_scheme(trimmed) {
        if let Some((command, target)) = rest.split_once('/')
            && command.eq_ignore_ascii_case("openurl")
        {
            return match page_url(target, false) {
                Some(parsed) => ExternalRoute::Browser(parsed.into()),
                None => ExternalRoute::Blocked,
            };
        }
        return match parse(trimmed) {
            Some(link) if link != Link::Show => ExternalRoute::AuroraCommand(link),
            _ => ExternalRoute::Blocked,
        };
    }
    match page_url(trimmed, false) {
        Some(parsed) => ExternalRoute::Browser(parsed.into()),
        None => ExternalRoute::Blocked,
    }
}

/// Where a link clicked in Steam text goes: a page in Aurora when it has one
/// (see [`in_app`]), otherwise the browser for safe `http(s)://` URLs.
/// Never hands `steam://` links to the OS opener / official Steam client.
pub fn web_action(url: &str) -> Option<extensions::Action> {
    match route_external_link(url) {
        ExternalRoute::InAppPage { page, arg } => Some(extensions::Action::Navigate { page, arg }),
        ExternalRoute::Browser(safe_url) => {
            open_http(&safe_url);
            None
        }
        ExternalRoute::AuroraCommand(_) | ExternalRoute::Blocked => None,
    }
}

/// Right-clicking empty space on a page offers "Copy page URL" (its address
/// on Steam), like a browser. Call it before drawing the page: its widgets
/// are added after, so they keep their own clicks and menus.
pub fn page_url_menu(ui: &mut egui::Ui, url: &str) {
    let resp = ui.interact(ui.max_rect(), ui.scope_id().with("aurora-page-url-menu"), egui::Sense::click());
    resp.context_menu(|ui| {
        if ui.button(format!("{}  {}", ui::icons::COPY, i18n::t!("Copy page URL"))).clicked() {
            ui.ctx().copy_text(url.to_string());
            ui.close();
        }
    });
}

/// `base` with these query parameters, encoded.
pub fn with_query(base: &str, params: &[(&str, &str)]) -> String {
    reqwest::Url::parse_with_params(base, params).map(String::from).unwrap_or_else(|_| base.to_string())
}

/// Whether Aurora can open this Steam destination.
pub(crate) fn is_aurora_link(url: &str) -> bool {
    in_app(url).is_some() || parse(url).is_some_and(|link| link != Link::Show) || big_picture_mode(url).is_some()
}

/// Keep the destination of a Steam link without re-running its command.
pub(crate) fn retained_page_arg<'a>(page: &str, arg: Option<&'a str>) -> Option<&'a str> {
    let arg = arg?;
    match (page, arg.split_once(':')) {
        ("library", Some(("install" | "uninstall" | "verify", id))) => Some(id),
        ("servers", Some(("connect", _))) => None,
        ("library", _) if matches!(arg, "restore" | "add") => None,
        _ => Some(arg),
    }
}

/// Validate a YouTube video ID (`[A-Za-z0-9_-]+`).
pub fn valid_youtube_id(id: &str) -> Option<&str> {
    let id = id.trim();
    (!id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(id)
}

/// Open a validated YouTube video ID on `youtube.com`.
pub fn open_youtube(id: &str) -> bool {
    let Some(id) = valid_youtube_id(id) else { return false };
    open_http(&format!("https://www.youtube.com/watch?v={id}"))
}

/// What a `steam://` link asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Run(u32),
    Install(u32),
    Uninstall(u32),
    Validate(u32),
    Store(u32),
    Connect { addr: String, password: Option<String> },
    Page(&'static str),
    Show,
}

fn valid_connect_addr(raw: &str) -> Option<String> {
    let addr = raw.trim();
    if addr.is_empty()
        || addr.len() > 253
        || addr.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | '"' | '\'' | '\\' | '/'))
    {
        return None;
    }
    let (host, port) = addr.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    let port_num: u16 = port.parse().ok()?;
    if port_num == 0 {
        return None;
    }
    if host.starts_with('[') && host.ends_with(']') {
        let inner = &host[1..host.len() - 1];
        inner.parse::<std::net::Ipv6Addr>().ok()?;
    } else if host.parse::<std::net::Ipv4Addr>().is_err() {
        if !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
            || host.starts_with('.')
            || host.ends_with('.')
        {
            return None;
        }
    }
    Some(addr.to_string())
}

fn valid_connect_password(raw: Option<&str>) -> Option<String> {
    let p = raw?.trim();
    if p.is_empty() || p.len() > 128 || p.chars().any(|c| c.is_control() || matches!(c, ';' | '"' | '\n' | '\r')) {
        return None;
    }
    Some(p.to_string())
}

pub fn parse(url: &str) -> Option<Link> {
    let rest = strip_steam_scheme(url)?.trim_end_matches('/');
    let mut parts = rest.split('/');
    let verb = parts.next()?.to_lowercase();
    let id = || parts.clone().next().and_then(|p| p.parse::<u32>().ok());
    Some(match verb.as_str() {
        "rungameid" | "run" | "launch" => Link::Run(id()?),
        "install" => Link::Install(id()?),
        "uninstall" => Link::Uninstall(id()?),
        "validate" => Link::Validate(id()?),
        "store" | "advertise" => Link::Store(id()?),
        "connect" => Link::Connect {
            addr: valid_connect_addr(parts.next()?)?,
            password: valid_connect_password(parts.next()),
        },
        "nav" | "open" => match parts.next().unwrap_or_default() {
            "downloads" => Link::Page("downloads"),
            "friends" => Link::Page("community"),
            "settings" => Link::Page("settings"),
            "games" | "library" => Link::Page("library"),
            "servers" => Link::Page("servers"),
            "screenshots" => Link::Page("screenshots"),
            _ => Link::Show,
        },
        "friends" => Link::Page("community"),
        _ => Link::Show,
    })
}

/// An external Run URI supplies an ID, never a program or launch arguments.
/// Consider the account's projected non-Steam library only when it cannot
/// collide with a Steam app/copy or interrupt an existing operation.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn may_resolve_projected_run(state: &client::State, id: u32, storage_clear: bool) -> bool {
    id & (1 << 31) != 0 && storage_clear
        && state.phase == client::state::Phase::LoggedIn && state.steam_id != 0 && state.account != "demo"
        && !matches!(state.link, client::Link::Reconnecting { .. })
        && state.apps.as_ref().is_some_and(|apps| !apps.contains_key(&id))
        && state.playing.is_none() && state.launching.is_none()
        && !state.download_held(id) && !state.download_queue.contains(&id)
        && !state.downloads.contains_key(&id) && !state.moving.contains_key(&id)
        && !state.backing_up.contains_key(&id) && !state.install_script.contains_key(&id)
        && !state.cloud_syncing.contains(&id) && !state.shader_compiling.contains_key(&id)
        && !state.restoring.as_ref().is_some_and(|r| r.app_id == id)
}

// A protocol request may only use a unique, visible ID in the *current*
// account's normal shortcut projection. Never take commands/paths from a URI
// or dispatch the multifunction main button (which can stop/pause/install).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn projected_run_key(lib: &mut crate::builtin::library::Library, cx: &extensions::Ctx, id: u32) -> Option<egui::Id> {
    let owner = cx.state.steam_id;
    if lib.bp_shortcut_count_for(owner).is_none() || lib.launch_dialog_pending()
        || !lib.running_shortcuts().is_empty()
    {
        return None;
    }
    // Refresh the same live rows used by Big Picture. These enforce VDF/user
    // precedence and drop plugin records from a different account.
    let rows = lib.shortcut_rows(cx);
    if lib.imported_shortcut_names(owner).filter(|(app_id, _)| *app_id == id).take(2).count() != 1 {
        return None;
    }
    let candidate = lib.resolve_shortcut_launch_by_app_id(id)?;
    if candidate.steam_app_id != Some(id) { return None; }
    let mut matching = rows.iter().filter(|row| row.key == candidate.key);
    let row = matching.next()?;
    (!row.running && matching.next().is_none()).then_some(row.key)
}

const LISTEN_TIMEOUT: Duration = Duration::from_millis(500);
const FORWARD_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LINE_BYTES: u64 = 2048;

fn token_path() -> PathBuf {
    client::store::config_dir().join("links.token")
}

fn generate_token() -> String {
    client::ipc::os_random_hex(32)
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(dir)?;
        let meta = std::fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "config dir is a symlink"));
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn write_token_file(path: &Path, token: &str) -> std::io::Result<()> {
    let Some(dir) = path.parent() else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing token parent dir"));
    };
    ensure_private_dir(dir)?;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "token path is a symlink"));
        }
    }
    let tmp = dir.join(format!(".links-token-{}-{}.tmp", std::process::id(), &generate_token()[..16]));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(token.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn read_token_file(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let tok = std::fs::read_to_string(path).ok()?;
    let tok = tok.trim();
    (tok.len() >= 32 && tok.bytes().all(|b| b.is_ascii_hexdigit())).then(|| tok.to_string())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) const BIG_PICTURE: &str = "bigpicture";
pub(crate) const BIG_PICTURE_WINDOW: &str = "bigpicture-window";
pub(crate) const DECK_PREVIEW: &str = "deck-preview";
pub(crate) const DECK_PREVIEW_WINDOW: &str = "deck-preview-window";

pub(crate) fn big_picture_request(args: impl IntoIterator<Item = impl AsRef<str>>) -> Option<&'static str> {
    let (mut deck, mut window, mut fullscreen) = (false, false, false);
    for arg in args {
        match arg.as_ref() {
            "--steam-deck" => deck = true,
            "--steam-deck=window" => {
                deck = true;
                window = true;
            }
            "--bigpicture=window" => window = true,
            "--bigpicture" => fullscreen = true,
            _ => {}
        }
    }
    match (deck, window, fullscreen) {
        (true, true, _) => Some(DECK_PREVIEW_WINDOW),
        (true, false, _) => Some(DECK_PREVIEW),
        (false, true, _) => Some(BIG_PICTURE_WINDOW),
        (false, false, true) => Some(BIG_PICTURE),
        _ => None,
    }
}

pub(crate) fn big_picture_mode(request: &str) -> Option<(bool, bool)> {
    match request {
        BIG_PICTURE => Some((false, false)),
        BIG_PICTURE_WINDOW => Some((false, true)),
        DECK_PREVIEW => Some((true, false)),
        DECK_PREVIEW_WINDOW => Some((true, true)),
        _ => None,
    }
}

/// True when `--desktop` was passed on the command line to opt out of automatic
/// Steam Deck Big Picture startup.
pub(crate) fn desktop_requested(args: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    args.into_iter().any(|a| a.as_ref() == "--desktop")
}


pub(crate) fn is_allowed_payload(payload: &str) -> bool {
    let p = payload.trim();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if p == client::odin_uri::NOTICE {
        return true;
    }
    p == "show" || big_picture_mode(p).is_some() || parse(p).is_some()
}

pub struct LinkRequest {
    pub arg: String,
    pub activation_token: Option<String>,
}

fn valid_activation_token(token: &str) -> bool {
    !token.is_empty() && !token.chars().any(char::is_control)
}

fn parse_request(payload: &str) -> Option<LinkRequest> {
    let (arg, activation_token) = if let Some(encoded) = payload.strip_prefix("activate ") {
        let (arg, token): (String, String) = serde_json::from_str(encoded).ok()?;
        if !valid_activation_token(&token) {
            return None;
        }
        (arg, Some(token))
    } else {
        (payload.to_owned(), None)
    };
    let arg = arg.trim();
    (!arg.contains(['\r', '\n']) && is_allowed_payload(arg)).then(|| LinkRequest { arg: arg.to_owned(), activation_token })
}

fn accept_one(mut stream: TcpStream, expected_token: &str) -> Option<LinkRequest> {
    if !stream.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
        return None;
    }
    stream.set_read_timeout(Some(LISTEN_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(LISTEN_TIMEOUT)).ok()?;
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_LINE_BYTES)).read_line(&mut line).ok()?;
    if !line.ends_with('\n') {
        return None;
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let (got_token, payload) = trimmed.split_once(' ')?;
    if expected_token.is_empty() || !ct_eq(got_token.as_bytes(), expected_token.as_bytes()) {
        return None;
    }
    let request = parse_request(payload.trim())?;
    let _ = stream.write_all(b"ok\n").and_then(|_| stream.flush());
    Some(request)
}

fn forward_line(addr: SocketAddr, line: &str) -> std::io::Result<bool> {
    let mut stream = TcpStream::connect_timeout(&addr, FORWARD_TIMEOUT)?;
    stream.set_read_timeout(Some(FORWARD_TIMEOUT))?;
    stream.set_write_timeout(Some(FORWARD_TIMEOUT))?;
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    let mut ack = String::new();
    match BufReader::new(stream.take(16)).read_line(&mut ack)? {
        0 => Ok(false),
        _ if ack.trim() == "ok" => Ok(true),
        _ => Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid link acknowledgement")),
    }
}

fn forward_with(addr: SocketAddr, token_file: &Path, arg: &str, activation_token: Option<&str>) -> bool {
    let arg = arg.trim();
    if arg.contains(['\r', '\n']) || !is_allowed_payload(arg) {
        return false;
    }
    let Some(token) = read_token_file(token_file) else { return false };
    if let Some(activation_token) = activation_token.filter(|token| valid_activation_token(token))
        && let Ok(encoded) = serde_json::to_string(&(arg, activation_token))
    {
        let line = format!("{token} activate {encoded}\n");
        if line.len() as u64 <= MAX_LINE_BYTES {
            match forward_line(addr, &line) {
                // Older listeners close an unrecognized request without an acknowledgement.
                Ok(false) => {}
                result => return result.unwrap_or(false),
            }
        }
    }
    forward_line(addr, &format!("{token} {arg}\n")).unwrap_or(false)
}

/// Try to hand `arg` to an already-running copy. Returns true if it did.
pub fn forward_to_running(arg: &str, activation_token: Option<&str>) -> bool {
    forward_with(SocketAddr::from(([127, 0, 0, 1], PORT)), &token_path(), arg, activation_token)
}

/// Listen for authenticated links from later launches. Each line received
/// carries `<token> <link|show>` or `<token> activate ["<link|show>","<activation token>"]`.
pub fn listen(ctx: egui::Context) -> mpsc::Receiver<LinkRequest> {
    let (tx, rx) = mpsc::channel();
    if let Ok(listener) = TcpListener::bind(("127.0.0.1", PORT)) {
        let token = generate_token();
        if let Err(e) = write_token_file(&token_path(), &token) {
            tracing::warn!("links listener disabled: couldn't write instance token: {e}");
            return rx;
        }
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(payload) = accept_one(stream, &token) {
                    let _ = tx.send(payload);
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            }
        });
    }
    rx
}

#[cfg(windows)]
fn exe() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
}

#[cfg(windows)]
fn config_backup() -> PathBuf {
    client::store::config_dir().join("steam-protocol-backup.txt")
}

#[cfg(windows)]
fn reg(args: &[&str]) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg").args(args).creation_flags(0x0800_0000).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(windows)]
const KEY: &str = r"HKCU\Software\Classes\steam\shell\open\command";

/// The command currently registered for `steam://` links, if any.
#[cfg(windows)]
pub fn current_handler() -> Option<String> {
    let out = reg(&["query", KEY, "/ve"])?;
    let line = out.lines().find(|l| l.contains("REG_SZ"))?;
    Some(line.split("REG_SZ").nth(1)?.trim().to_string())
}

#[cfg(windows)]
pub fn is_default_handler() -> bool {
    current_handler().is_some_and(|h| h.to_lowercase().contains(&exe().to_lowercase()))
}

/// Make Aurora open `steam://` links (saves the old handler first).
#[cfg(windows)]
pub fn register() -> Result<(), String> {
    if let Some(old) = current_handler().filter(|h| !h.to_lowercase().contains(&exe().to_lowercase())) {
        let _ = std::fs::create_dir_all(client::store::config_dir());
        let _ = std::fs::write(config_backup(), old);
    }
    let cmd = format!("\"{}\" \"%1\"", exe());
    let ok = reg(&["add", r"HKCU\Software\Classes\steam", "/ve", "/d", "URL:steam protocol", "/f"]).is_some()
        && reg(&["add", r"HKCU\Software\Classes\steam", "/v", "URL Protocol", "/d", "", "/f"]).is_some()
        && reg(&["add", KEY, "/ve", "/d", &cmd, "/f"]).is_some();
    if ok { Ok(()) } else { Err("Windows refused the change".into()) }
}

/// Give `steam://` links back to whatever handled them before.
#[cfg(windows)]
pub fn unregister() -> Result<(), String> {
    match std::fs::read_to_string(config_backup()) {
        Ok(old) if !old.trim().is_empty() => {
            reg(&["add", KEY, "/ve", "/d", old.trim(), "/f"]).ok_or("Windows refused the change")?;
        }
        _ => {
            // Nothing saved: point back at the official client if it's installed.
            if let Some(root) = local::find_steam_root() {
                let cmd = format!("\"{}\" -- \"%1\"", root.join("steam.exe").display());
                reg(&["add", KEY, "/ve", "/d", &cmd, "/f"]).ok_or("Windows refused the change")?;
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn is_default_handler() -> bool {
    false
}
#[cfg(not(windows))]
pub fn register() -> Result<(), String> {
    Err("Only supported on Windows for now".into())
}
#[cfg(not(windows))]
pub fn unregister() -> Result<(), String> {
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn begin_game_uri_session() -> std::io::Result<std::sync::Arc<client::odin_uri::Session>> {
    let executable = arm_desktop::exec_path(&std::env::current_exe()?)?;
    client::odin_uri::Session::begin(executable)
}

// In a standalone session a URI given to the system handler could start the
// official Steam client. Pass it directly to Aurora's existing parser instead.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn desktop_shortcut(app_id: u32, name: &str, icon: Option<PathBuf>) -> Result<PathBuf, String> {
    let desktop = directories::UserDirs::new().and_then(|dirs| dirs.desktop_dir().map(Path::to_owned)).ok_or("No desktop folder found")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    arm_desktop::create(&desktop, &client::store::config_dir(), app_id, name, &exe, icon.as_deref()).map_err(|e| e.to_string())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn remove_desktop_shortcuts(app_id: u32) -> usize {
    let Some(desktop) = directories::UserDirs::new().and_then(|dirs| dirs.desktop_dir().map(Path::to_owned)) else { return 0 };
    usize::from(arm_desktop::remove(&desktop, &client::store::config_dir(), app_id))
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", test)))]
mod arm_desktop {
    use super::{read_token_file, write_token_file};
    use sha2::{Digest, Sha256};
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    const MAX_ENTRY: u64 = 64 * 1024;

    fn paths(desktop: &Path, config: &Path, id: u32) -> (PathBuf, PathBuf) {
        (desktop.join(format!("aurora-game-{id}.desktop")), config.join("desktop-shortcuts").join(format!("{id}.sha256")))
    }

    // Desktop Entry string escapes are decoded before Exec quoting. Escape
    // literal field codes too, even inside a quoted path. Do not use a shell.
    pub(super) fn exec_path(path: &Path) -> io::Result<String> {
        let raw = path.to_str().filter(|s| path.is_absolute() && !s.contains('=') && !s.chars().any(char::is_control))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid executable path for a desktop entry"))?;
        let mut out = String::from("\"");
        for c in raw.chars() {
            match c {
                '\\' => out.push_str(r"\\\\"),
                '"' | '$' | '\x60' => {
                    out.push_str(r"\\");
                    out.push(c);
                }
                '%' => out.push_str("%%"),
                _ => out.push(c),
            }
        }
        out.push('"');
        Ok(out)
    }

    fn entry(id: u32, name: &str, exe: &Path, icon: Option<&Path>) -> io::Result<String> {
        let exe_arg = exec_path(exe)?;
        let title = name.replace(char::is_control, " ").replace('\\', r"\\");
        let title = if title.trim().is_empty() { "Aurora" } else { title.trim() };
        // The Windows helper normally returns the game's .exe, not an image.
        let bundled = exe.with_file_name("icon.png");
        let icon = icon.into_iter().chain([bundled.as_path()]).find_map(|p| {
            let raw = p.to_str()?;
            (p.is_absolute() && !raw.chars().any(char::is_control)
                && matches!(p.extension()?.to_str()?, "png" | "svg" | "xpm") && p.is_file()).then_some(raw)
        }).unwrap_or("applications-games").replace('\\', r"\\");
        let text = format!(
            "[Desktop Entry]\nType=Application\nName={title}\nExec={exe_arg} steam://rungameid/{id}\nIcon={icon}\nTerminal=false\nCategories=Game;\nX-Aurora-GameId={id}\n"
        );
        if id == 0 || text.len() as u64 > MAX_ENTRY {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid desktop entry"));
        }
        Ok(text)
    }

    // A matching text marker alone cannot prove ownership. Keep a private
    // receipt for the exact file we created, without storing names or paths.
    fn fingerprint(meta: &Metadata, text: &[u8]) -> String {
        let mut hash = Sha256::new();
        for part in [meta.dev(), meta.ino(), meta.mode() as u64, meta.ctime() as u64, meta.ctime_nsec() as u64] {
            hash.update(part.to_le_bytes());
        }
        hash.update(text);
        format!("{:x}", hash.finalize())
    }

    fn same_file(path: &Path, file: &File) -> bool {
        let (Ok(info), Ok(current)) = (file.metadata(), fs::symlink_metadata(path)) else { return false };
        current.is_file() && current.nlink() == 1 && info.dev() == current.dev() && info.ino() == current.ino()
    }

    fn owned(path: &Path, receipt: &Path) -> Option<(File, Vec<u8>)> {
        if fs::symlink_metadata(receipt).ok()?.len() != 64 {
            return None;
        }
        let expected = read_token_file(receipt)?;
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_ENTRY {
            return None;
        }
        let mut data = Vec::new();
        (&file).take(MAX_ENTRY + 1).read_to_end(&mut data).ok()?;
        if expected != fingerprint(&meta, &data) || expected != fingerprint(&file.metadata().ok()?, &data) || !same_file(path, &file) {
            return None;
        }
        Some((file, data))
    }

    pub(super) fn create(desktop: &Path, config: &Path, id: u32, name: &str, exe: &Path, icon: Option<&Path>) -> io::Result<PathBuf> {
        let text = entry(id, name, exe, icon)?;
        let (path, receipt) = paths(desktop, config, id);
        let mut file = match OpenOptions::new().create_new(true).write(true).mode(0o600).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && owned(&path, &receipt).is_some_and(|(_, data)| data == text.as_bytes()) => return Ok(path),
            Err(e) => return Err(e),
        };
        let save = (|| {
            file.write_all(text.as_bytes())?;
            file.set_permissions(fs::Permissions::from_mode(0o700))?;
            file.sync_all()?;
            if receipt.try_exists()? && read_token_file(&receipt).is_none() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Unrecognized desktop shortcut record"));
            }
            write_token_file(&receipt, &fingerprint(&file.metadata()?, text.as_bytes()))
        })();
        if let Err(err) = save {
            if same_file(&path, &file) {
                let _ = fs::remove_file(&path);
            }
            return Err(err);
        }
        Ok(path)
    }

    pub(super) fn remove(desktop: &Path, config: &Path, id: u32) -> bool {
        let (path, receipt) = paths(desktop, config, id);
        let Some((file, _)) = owned(&path, &receipt) else { return false };
        if !same_file(&path, &file) || fs::remove_file(&path).is_err() {
            return false;
        }
        let _ = fs::remove_file(receipt);
        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::{DirBuilderExt, symlink};

        struct Fixture(PathBuf);

        impl Fixture {
            fn new() -> Self {
                let dir = std::env::temp_dir().join(format!("aurora-shortcut-{}", super::super::generate_token()));
                fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
                Self(dir)
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn exec_uses_aurora_directly_and_escapes_desktop_syntax() {
            let exe = Path::new("/app/游戏 \"A\" $v \\ %F \x60hi\x60 ';/aurora");
            let text = entry(42, "标题\nExec=other\r\\n", exe, Some(Path::new("/bad\nIcon=oops.png"))).unwrap();
            assert_eq!(text.lines().filter(|l| l.starts_with("Exec=")).count(), 1);
            assert!(text.contains("Name=标题 Exec=other \\\\n\n"));
            assert!(text.lines().any(|line| line == r#"Exec="/app/游戏 \\"A\\" \\$v \\\\ %%F \\`hi\\` ';/aurora" steam://rungameid/42"#));
            assert!(!text.contains("oops"));
            for bad in ["relative/aurora", "/app/bad=path", "/app/return\nExec=other"] {
                assert!(exec_path(Path::new(bad)).is_err());
            }
        }

        #[test]
        fn only_original_unmodified_entries_are_removed() {
            let dir = Fixture::new();
            let root = &dir.0;
            let config = root.join("config");
            let add = |id| create(root, &config, id, "Title", Path::new("/app/aurora"), None);
            let legacy = root.join("Title.url");
            fs::write(&legacy, "URL=steam://rungameid/42").unwrap();
            let original = add(42).unwrap();
            assert_eq!(add(42).unwrap(), original);
            assert_eq!(fs::metadata(&original).unwrap().mode() & 0o777, 0o700);
            assert!(remove(root, &config, 42));
            assert!(!original.exists() && legacy.exists());
            assert!(!remove(root, &config, 42));

            let (collision, _) = paths(root, &config, 43);
            fs::write(&collision, "existing").unwrap();
            assert!(add(43).is_err());
            assert!(!remove(root, &config, 43));
            assert_eq!(fs::read_to_string(&collision).unwrap(), "existing");

            let edited = add(44).unwrap();
            fs::write(&edited, "changed").unwrap();
            assert!(!remove(root, &config, 44));
            assert_eq!(fs::read_to_string(edited).unwrap(), "changed");

            let replaced = add(45).unwrap();
            let old = root.join("old");
            fs::rename(&replaced, &old).unwrap();
            fs::copy(&old, &replaced).unwrap();
            assert!(!remove(root, &config, 45));
            fs::remove_file(&replaced).unwrap();
            symlink(&old, &replaced).unwrap();
            assert!(add(45).is_err());
            assert!(!remove(root, &config, 45));
            assert!(replaced.is_symlink() && old.exists());

            let no_record = add(46).unwrap();
            let (_, receipt) = paths(root, &config, 46);
            assert_eq!(fs::metadata(&receipt).unwrap().mode() & 0o777, 0o600);
            fs::remove_file(receipt).unwrap();
            assert!(!remove(root, &config, 46));
            assert!(no_record.exists());
        }
    }
}

/// Put a shortcut to a game on the desktop (an internet shortcut to
/// `steam://rungameid/<id>`, with the game's own icon).
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub fn desktop_shortcut(app_id: u32, name: &str, icon: Option<PathBuf>) -> Result<PathBuf, String> {
    let desktop = directories::UserDirs::new().and_then(|d| d.desktop_dir().map(|p| p.to_path_buf())).ok_or("No desktop folder found")?;
    let safe: String = name
        .chars()
        .map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { ' ' } else { c })
        .collect();
    let trimmed = safe.trim().trim_matches('.');
    let file_stem = if trimmed.is_empty() { format!("app-{app_id}") } else { trimmed.to_string() };
    let path = desktop.join(format!("{file_stem}.url"));
    let mut text = format!("[InternetShortcut]\r\nURL=steam://rungameid/{app_id}\r\n");
    if let Some(icon) = icon {
        let icon_str = icon.display().to_string();
        if !icon_str.chars().any(char::is_control) {
            text.push_str(&format!("IconFile={icon_str}\r\nIconIndex=0\r\n"));
        }
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Delete desktop shortcuts that start this game (ours and Steam's both use
/// `steam://rungameid/<id>`). Returns how many were removed.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub fn remove_desktop_shortcuts(app_id: u32) -> usize {
    let mut dirs = Vec::new();
    if let Some(d) = directories::UserDirs::new().and_then(|d| d.desktop_dir().map(|p| p.to_path_buf())) {
        dirs.push(d);
    }
    if let Some(public) = std::env::var_os("PUBLIC") {
        dirs.push(PathBuf::from(public).join("Desktop"));
    }
    let mut removed = 0;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()).is_none_or(|x| !x.eq_ignore_ascii_case("url")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            if shortcut_runs(&text, app_id) && std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Whether a .url file's target is exactly this game.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn shortcut_runs(text: &str, app_id: u32) -> bool {
    text.lines().any(|l| {
        let l = l.trim();
        l.strip_prefix("URL=").is_some_and(|u| {
            let u = u.trim().trim_end_matches('/');
            u == format!("steam://rungameid/{app_id}") || u == format!("steam://run/{app_id}")
        })
    })
}

#[cfg(test)]
mod ipc_auth_tests {
    use super::*;

    #[test]
    fn activation_payload_preserves_legacy_messages_and_rejects_line_breaks() {
        let message = parse_request("steam://run/570").unwrap();
        assert_eq!(message.arg, "steam://run/570");
        assert!(message.activation_token.is_none());
        let message = parse_request(r#"activate ["show","desktop-123"]"#).unwrap();
        assert_eq!(message.arg, "show");
        assert_eq!(message.activation_token.as_deref(), Some("desktop-123"));
        assert!(parse_request(r#"activate ["show","bad\ntoken"]"#).is_none());
    }

    #[test]
    fn activation_forwarding_falls_back_to_a_legacy_listener() {
        let dir = std::env::temp_dir().join(format!("sir-links-legacy-test-{}", std::process::id()));
        let path = dir.join("links.token");
        let token = generate_token();
        write_token_file(&path, &token).unwrap();

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let receiver = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(LISTEN_TIMEOUT)).unwrap();
            let mut attempt = String::new();
            BufReader::new(stream).read_line(&mut attempt).unwrap();
            assert!(attempt.starts_with(&format!("{token} activate ")));

            let (stream, _) = listener.accept().unwrap();
            let request = accept_one(stream, &token).unwrap();
            assert_eq!(request.arg, "show");
            assert!(request.activation_token.is_none());
        });

        assert!(forward_with(addr, &path, "show", Some("desktop-123")));
        receiver.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn authenticates_and_bounds_localhost_forwarding() {
        let dir = std::env::temp_dir().join(format!("sir-links-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tok_path = dir.join("cfg").join("links.token");
        let token = generate_token();
        write_token_file(&tok_path, &token).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let f_mode = std::fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777;
            let d_mode = std::fs::metadata(tok_path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
            assert_eq!(f_mode, 0o600, "token file must be 0600");
            assert_eq!(d_mode, 0o700, "token dir must be 0700");
        }

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let tok_srv = token.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(p) = accept_one(stream, &tok_srv) {
                    let _ = tx.send(p);
                }
            }
        });

        {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(b"steam://rungameid/570\n").unwrap();
        }
        {
            let mut s = TcpStream::connect(addr).unwrap();
            let bad = "0".repeat(64);
            s.write_all(format!("{bad} steam://rungameid/570\n").as_bytes()).unwrap();
        }
        {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(format!("{token} GET / HTTP/1.1\n").as_bytes()).unwrap();
        }
        {
            let mut s = TcpStream::connect(addr).unwrap();
            let big = format!("{token} steam://rungameid/{}\n", "9".repeat(2500));
            let _ = s.write_all(big.as_bytes());
        }
        let idle = TcpStream::connect(addr).unwrap();
        let t0 = std::time::Instant::now();

        assert!(forward_with(addr, &tok_path, "show", None));
        assert!(t0.elapsed() < Duration::from_secs(3), "idle client hung listener!");
        drop(idle);
        assert!(forward_with(addr, &tok_path, "steam://rungameid/570", Some("desktop-123")));
        assert!(!forward_with(addr, &tok_path, "https://evil.example", Some("desktop-123")));

        let legacy = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(legacy.arg, "show");
        assert!(legacy.activation_token.is_none());
        let activated = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(activated.arg, "steam://rungameid/570");
        assert_eq!(activated.activation_token.as_deref(), Some("desktop-123"));
        assert!(rx.try_recv().is_err(), "no invalid/unauthenticated messages may pass");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Best icon for a game: its main executable.
pub fn game_icon(app: Option<&model::OwnedApp>, install_dir: &std::path::Path) -> Option<PathBuf> {
    let exe = app?.launch.iter().find(|l| l.runs_on_this_os() && l.executable.to_lowercase().ends_with(".exe"))?;
    if exe.executable.is_empty()
        || exe.executable.contains('\0')
        || exe.executable.contains(':')
        || exe.executable.starts_with('/')
        || exe.executable.starts_with('\\')
    {
        return None;
    }
    let mut p = install_dir.to_path_buf();
    for seg in exe.executable.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        p.push(seg);
    }
    p.is_file().then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_web_links_open_in_aurora() {
        let page = |u: &str| in_app(u).map(|(p, a)| (p, a.unwrap_or_default()));
        assert_eq!(page("https://store.steampowered.com/cart/"), Some(("store".into(), "cart".into())));
        assert_eq!(page("steam://openurl/https://store.steampowered.com/cart"), Some(("store".into(), "cart".into())));
        let p = |page: &str, arg: &str| Some((page.to_string(), arg.to_string()));
        assert_eq!(page("https://steamcommunity.com/profiles/76561198000000001"), p("profile", "76561198000000001"));
        // Custom profile URLs keep their name's case for Steam to resolve.
        assert_eq!(page("https://steamcommunity.com/id/MissColourz/"), p("profile", "id:MissColourz"));
        assert_eq!(page("https://steamcommunity.com/id/yayazzli/groupscommon/"), p("profile", "id:yayazzli/groupscommon"));
        assert_eq!(page("https://www.steamcommunity.com/id/x/games/?tab=all"), p("profile", "id:x/games"));
        assert_eq!(page("https://store.steampowered.com/app/570/Dota_2/"), p("store", "app:570"));
        assert_eq!(page("https://steamcommunity.com/sharedfiles/filedetails/?id=123"), p("workshop_item", "123"));
        assert_eq!(page("https://example.com/id/x"), None);
        assert_eq!(page("https://steamcommunity.com/profiles/notanumber"), None);
    }

    #[test]
    fn odin_does_not_call_external_opener() {
        for (value, expected) in [(None, false), (Some(""), false), (Some("0"), false), (Some("true"), false), (Some("1"), true)] {
            assert_eq!(should_block_external_browser(value), expected);
            let mut called = false;
            assert_eq!(try_external_open(expected, || { called = true; true }), !expected);
            assert_eq!(called, !expected);
        }
        assert!(!try_external_open(false, || false));
    }

    #[test]
    fn w52_store_portal_only_fixed_public_target_and_no_unverified_browser() {
        let url = page_url(store_preferences_url(), false).unwrap();
        assert_eq!(url.as_str(), "https://store.steampowered.com/account/preferences/");
        assert_eq!(url.host_str(), Some("store.steampowered.com"));
        assert_eq!(url.path(), "/account/preferences/");
        assert!(url.username().is_empty() && url.password().is_none());
        assert!(url.port().is_none() && url.query().is_none() && url.fragment().is_none());
        for (arm, blocked, allowed) in [
            (false, false, true), (true, false, false),
            (false, true, false), (true, true, false),
        ] {
            assert_eq!(store_preferences_browser_allowed(arm, blocked), allowed);
        }
    }

    #[test]
    fn native_market_and_inventory_routes_are_precise() {
        assert_eq!(in_app("https://steamcommunity.com/market/?l=english"), Some(("market".into(), None)));
        assert_eq!(in_app("https://steamcommunity.com/profiles/76561198000000001/inventory/#753"), Some(("inventory".into(), Some("76561198000000001".into()))));
        assert!(in_app("https://steamcommunity.com/profiles/invalid/inventory").is_none());
        assert!(in_app("https://steamcommunity.com/profiles/0/inventory").is_none());
        assert_ne!(in_app("https://steamcommunity.com/market/listings/753/item"), Some(("market".into(), None)));
        assert!(in_app("https://other.example/market").is_none());
    }

    #[test]
    fn g11_run_uri_only_resolves_shortcuts_outside_the_known_steam_catalog() {
        // Test the production parser and arbitration before any executable is resolved.
        let id = 0x8100_0042;
        let Some(Link::Run(requested)) = parse(&format!("steam://rungameid/{id}")) else { panic!("not a launch") };
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 17;
        state.account = "fixture".into();
        assert!(!may_resolve_projected_run(&state, requested, true)); // catalog unknown
        state.apps = Some(Default::default());
        assert!(may_resolve_projected_run(&state, requested, true));
        assert!(!may_resolve_projected_run(&state, requested, false)); // copy/picker/partial scan
        assert!(!may_resolve_projected_run(&state, 0, true));
        assert!(!may_resolve_projected_run(&state, 42, true));
        state.apps.as_mut().unwrap().insert(id, model::OwnedApp { app_id: id, ..Default::default() });
        assert!(!may_resolve_projected_run(&state, requested, true)); // even a high-bit Steam row wins
        state.apps.as_mut().unwrap().clear();
        state.playing = Some(42);
        assert!(!may_resolve_projected_run(&state, requested, true));
        state.playing = None;
        state.download_queue.push(id);
        assert!(!may_resolve_projected_run(&state, requested, true));
        state.download_queue.clear();
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 1 };
        assert!(!may_resolve_projected_run(&state, requested, true));
        state.link = client::Link::Offline;
        assert!(may_resolve_projected_run(&state, requested, true)); // an established local account still works
        state.steam_id = 0;
        assert!(!may_resolve_projected_run(&state, requested, true));
    }

    #[test]
    fn g11_run_uri_selects_current_projection_and_never_launches_an_unknown_or_foreign_shortcut() {
        use crate::builtin::library::Library;
        use extensions::{Ctx, Extension};
        let id = 0x8110_0042;
        let owner = model::account_to_steam_id(91);
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "fixture".into() };
        state.apply(&login);
        state.apps = Some(Default::default());
        let tmp = tempfile::tempdir().unwrap();
        let local = local::LocalState { steam_root: tmp.path().to_owned(), ..Default::default() };
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut library = Library::default();
        let mut cx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        library.on_event(&login, &mut cx);
        // In a unit test the library does not read the production JSON root.
        // Only the opaque row key is resolved; no program is executed.
        let projected = local::shortcuts::Shortcut {
            app_id: id, name: "Synthetic fixture".into(), exe: "/fixture/not-executed".into(),
            start_dir: String::new(), launch_options: String::new(), icon: String::new(), hidden: false,
        };
        let origin = local::shortcuts::ShortcutOrigin::Plugin {
            source_plugin: "Fixture plugin".into(), desktop_entry: String::new(),
        };
        library.apply_plugin_shortcuts_snapshot(owner, vec![(projected.clone(), origin.clone())]);
        let Some(Link::Run(requested)) = parse(&format!("steam://rungameid/{id}")) else { panic!("not a launch") };
        let expected_key = library.resolve_shortcut_launch_by_app_id(id).expect("fixture projected").key;
        assert_eq!(projected_run_key(&mut library, &cx, requested), Some(expected_key));
        assert_eq!(projected_run_key(&mut library, &cx, id + 1), None);
        library.apply_plugin_shortcuts_snapshot(owner + 1, vec![(projected, origin)]);
        assert_eq!(projected_run_key(&mut library, &cx, requested), None);
        library.apply_plugin_shortcuts_snapshot(owner, Vec::new());
        assert_eq!(projected_run_key(&mut library, &cx, requested), None);
    }

    #[test]
    fn parses_links() {
        assert_eq!(parse("steam://rungameid/570"), Some(Link::Run(570)));
        assert_eq!(parse("\"steam://launch/730/\""), Some(Link::Run(730)));
        assert_eq!(parse("steam://install/440"), Some(Link::Install(440)));
        assert_eq!(parse("steam://store/620"), Some(Link::Store(620)));
        assert_eq!(parse("steam://open/downloads"), Some(Link::Page("downloads")));
        assert_eq!(
            parse("steam://connect/198.51.100.1:27015"),
            Some(Link::Connect { addr: "198.51.100.1:27015".into(), password: None })
        );
        assert_eq!(
            parse("steam://connect/play.example.com:27015/secret"),
            Some(Link::Connect { addr: "play.example.com:27015".into(), password: Some("secret".into()) })
        );
        assert_eq!(parse("steam://connect/1.2.3.4:27015;quit"), None);
        assert_eq!(parse("steam://connect/notaport"), None);
        assert_eq!(parse("https://example.com"), None);
        assert!(shortcut_runs("[InternetShortcut]\r\nURL=steam://rungameid/570\r\n", 570));
        assert!(!shortcut_runs("[InternetShortcut]\r\nURL=steam://rungameid/5700\r\n", 570));
    }

    #[test]
    fn reopening_a_steam_link_tab_does_not_replay_the_command() {
        assert_eq!(retained_page_arg("library", Some("install:440")), Some("440"));
        assert_eq!(retained_page_arg("library", Some("uninstall:440")), Some("440"));
        assert_eq!(retained_page_arg("library", Some("verify:440")), Some("440"));
        assert_eq!(retained_page_arg("servers", Some("connect:play.example.com:27015")), None);
        assert_eq!(retained_page_arg("store", Some("app:440")), Some("app:440"));
    }

    #[test]
    fn recognizes_supported_game_links_for_the_overlay() {
        assert!(is_aurora_link("steam://store/620"));
        assert!(is_aurora_link("steam://open/downloads"));
        assert!(is_aurora_link("steam://open/games/details/3405340"));
        assert!(is_aurora_link("https://store.steampowered.com/app/620/"));
        assert!(!is_aurora_link("steam://unknown"));
        assert!(!is_aurora_link("https://example.org/"));
    }

    #[test]
    fn w96_open_games_details_deep_links_resolve_to_game_detail_for_steam_and_non_steam_appids() {
        assert_eq!(
            in_app("steam://open/games/details/3405340"),
            Some(("library".into(), Some("3405340".into())))
        );
        assert_eq!(
            in_app("steam://open/games/details/3405340/"),
            Some(("library".into(), Some("3405340".into())))
        );
        assert_eq!(
            in_app("\"STEAM://NAV/GAMES/DETAILS/2147483649\""),
            Some(("library".into(), Some("2147483649".into())))
        );
        assert_eq!(
            route_external_link("steam://open/games/details/3405340"),
            ExternalRoute::InAppPage {
                page: "library".into(),
                arg: Some("3405340".into()),
            }
        );
        assert!(is_allowed_payload("steam://open/games/details/3405340"));
        // Plain Library root link stays Tab::Library, and malformed/zero details never produce a bogus AppId.
        assert_eq!(in_app("steam://open/games"), None);
        assert_eq!(parse("steam://open/games"), Some(Link::Page("library")));
        assert_eq!(in_app("steam://open/games/details/0"), None);
        assert_eq!(in_app("steam://open/games/details/not-a-number"), None);
        assert_eq!(in_app("steam://open/games/details/3405340/extra"), None);
    }

    #[test]
    fn steam_profile_protocol_links_open_the_native_profile() {
        let expected = Some(("profile".to_string(), Some("76561197999984396".to_string())));
        assert_eq!(in_app("steam://url/SteamIDPage/76561197999984396"), expected);
        assert_eq!(in_app("steam://openurl/https://steamcommunity.com/profiles/76561197999984396"), expected);
        assert!(!is_aurora_link("steam://url/SteamIDPage/not-an-id"));
        assert!(!is_aurora_link("steam://openurl/https://example.org/"));
    }

    #[test]
    fn notification_browser_reports_failure_once_and_skips_expired_work() {
        let ctx = egui::Context::default();
        let owner = std::sync::Arc::new(());
        let ticket = std::sync::Arc::downgrade(&owner);
        run_page_opener(&ctx, Some(&ticket), || false);
        assert_eq!(take_page_error(&ctx), Some(i18n::t!("Couldn't open the browser. Check your default browser and try again.")));
        assert_eq!(take_page_error(&ctx), None);
        run_page_opener(&ctx, Some(&ticket), || true);
        drop(owner);
        run_page_opener(&ctx, Some(&ticket), || panic!("stale notification"));
        assert_eq!(take_page_error(&ctx), None);
    }

    #[test]
    fn browser_handoff_rejects_invalid_or_misdirected_support_links() {
        assert!(page_url("https://help.steampowered.com/en/wizard/HelpRequests", true).is_some());
        assert!(page_url("https://example.invalid/docs", false).is_some());
        for raw in ["https://help.steampowered.com.invalid/", "http://help.steampowered.com/", "https://help.steampowered.com:8443/"] {
            assert!(page_url(raw, true).is_none());
        }
        for raw in ["file:///tmp/a", "steam://openurl/https://example.invalid/", "https://name@example.invalid/", "https://example.invalid/a\\b"] {
            assert!(page_url(raw, false).is_none());
        }
    }

    #[test]
    fn validates_http_urls_and_youtube_ids() {
        assert!(validate_http_url("https://store.steampowered.com/app/440").is_some());
        assert!(validate_http_url("http://example.com/path?q=1").is_some());
        for bad in [
            "",
            "file:///etc/passwd",
            "file://attacker/share/a.exe",
            r"\\attacker\share\a.exe",
            r"http:\\attacker\share",
            "http:/attacker/share",
            "https://",
            "http://",
            "javascript:alert(1)",
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:query=calc",
            "steam://run/440",
            "https://example.com/\nfoo",
        ] {
            assert!(validate_http_url(bad).is_none(), "should reject {bad:?}");
        }
        assert_eq!(valid_youtube_id("dQw4w9WgXcQ"), Some("dQw4w9WgXcQ"));
        assert_eq!(valid_youtube_id("ZF09w_v7-hw"), Some("ZF09w_v7-hw"));
        for bad_yt in ["", "abc&list=evil", "../x", "a/b", "a?b=1", "a b"] {
            assert!(valid_youtube_id(bad_yt).is_none(), "should reject yt id {bad_yt:?}");
        }
    }

    #[test]
    fn file_image_loader_is_disabled() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        for uri in ["file:///etc/passwd", "file://attacker/share/pwn.png", "https://example.com/a.svg"] {
            let res = ctx.try_load_bytes(uri);
            assert!(matches!(res, Err(egui::load::LoadError::NoMatchingBytesLoader)), "expected NoMatchingBytesLoader for {uri}, got {:?}", res.err());
        }
    }

    #[test]
    fn aurora_logo_svg_loads() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        ctx.include_bytes(ui::brand::LOGO_URI, ui::brand::LOGO_SVG);
        let poll = ctx.try_load_image(ui::brand::LOGO_URI, egui::SizeHint::Size { width: 32, height: 32, maintain_aspect_ratio: true });
        assert!(matches!(poll, Ok(egui::load::ImagePoll::Ready { .. })), "expected Aurora SVG logo to decode, got {:?}", poll.err());
    }

    #[test]
    fn g02a_07_external_steam_and_https_links_route_safely_without_spawning_official_steam() {
        // Supported Steam web & steam:// links stay natively inside Aurora.
        assert_eq!(
            route_external_link("https://store.steampowered.com/app/570/Dota_2/"),
            ExternalRoute::InAppPage { page: "store".into(), arg: Some("app:570".into()) }
        );
        assert_eq!(
            route_external_link("STEAM://openurl/https://store.steampowered.com/cart"),
            ExternalRoute::InAppPage { page: "store".into(), arg: Some("cart".into()) }
        );
        assert_eq!(
            route_external_link("steam://store/620"),
            ExternalRoute::AuroraCommand(Link::Store(620))
        );
        assert_eq!(
            route_external_link("STEAM://rungameid/570"),
            ExternalRoute::AuroraCommand(Link::Run(570))
        );

        // External https:// links (including steam://openurl/https://...) unwrap to the browser, never steam://.
        assert_eq!(
            route_external_link("https://example.org/manual"),
            ExternalRoute::Browser("https://example.org/manual".into())
        );
        assert_eq!(
            route_external_link("steam://openurl/https://example.org/guide"),
            ExternalRoute::Browser("https://example.org/guide".into())
        );

        // Unknown steam:// verbs, nested steam://, file://, javascript:, or credentialed URLs are blocked.
        for blocked in [
            "steam://unknown/action",
            "steam://openurl/steam://run/570",
            "steam://openurl/file:///etc/passwd",
            "steam://openurl/javascript:alert(1)",
            "file:///tmp/launch.sh",
            "javascript:void(0)",
            "https://user:pass@example.org/",
            "https://example.org/a\nb",
        ] {
            assert_eq!(route_external_link(blocked), ExternalRoute::Blocked, "must block {blocked:?}");
        }
    }
}

#[cfg(test)]
mod deck_launch_tests {
    use super::*;

    #[test]
    fn deck_flags_request_distinct_preview_modes() {
        assert_eq!(big_picture_request(["--steam-deck"]), Some(DECK_PREVIEW));
        assert_eq!(big_picture_request(["--steam-deck=window"]), Some(DECK_PREVIEW_WINDOW));
        assert_eq!(big_picture_request(["--bigpicture=window", "--steam-deck"]), Some(DECK_PREVIEW_WINDOW));
        assert_eq!(big_picture_request(["--bigpicture"]), Some(BIG_PICTURE));
        assert_eq!(big_picture_request(["--steam-deckish"]), None);
        assert!(is_allowed_payload(DECK_PREVIEW));
        assert!(is_allowed_payload(DECK_PREVIEW_WINDOW));
    }
}
