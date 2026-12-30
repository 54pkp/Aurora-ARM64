//! Game Servers Browser (`View -> Game Servers`, `steam://connect/...`).
//!
//! Supports Internet master-server browsing, Steam-compatible Favorites and
//! History persistence (`serverbrowser_hist.vdf`), LAN A2S discovery, Friends'
//! active servers, and live A2S Info / Players / Rules inspection.

use client::{Command, Event, a2s, game_servers::{BrowserServerPart, ServerRowKey}};
use egui::{Align, CornerRadius, Layout, Margin, Sense, Stroke, Ui, vec2};
use extensions::{Action, Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use local::servers::{SavedServer, ServerBrowserLists};
use model::{AppId, GameServerEntry};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use ui::{icons, widgets as w};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ServerTab {
    #[default]
    Internet,
    Favorites,
    History,
    Lan,
    Friends,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SortCol {
    Name,
    Game,
    Map,
    #[default]
    Players,
    Ping,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum DetailTab {
    #[default]
    Players,
    Rules,
}

type BrowserRow = (ServerRowKey, GameServerEntry);

#[derive(Default)]
struct DetailReadback {
    request: Option<u64>,
    info: Option<a2s::ServerInfo>,
    players: Option<Result<Vec<a2s::ServerPlayer>, String>>,
    rules: Option<Result<Vec<(String, String)>, String>>,
}

fn server_column_widths(width: f32) -> [f32; 5] {
    let width = width.max(0.0);
    let scale = (width / 640.0).min(1.0);
    [width - 386.0 * scale, 130.0 * scale, 120.0 * scale, 76.0 * scale, 60.0 * scale]
}

fn show_empty_rows(loading: bool, failed: bool) -> bool {
    !loading && !failed
}

// Use the same visual position, or the last row when the list shrank.
// None leaves the row area; the caller offers the existing Refresh control.
fn fallback_row_visit(order: &[u64], old_index: usize) -> Option<u64> {
    let last_index = order.len().checked_sub(1)?;
    order.get(old_index.min(last_index)).copied()
}

fn paint_server_cell(ui: &Ui, cell: egui::Rect, text: &str, font: egui::FontId, color: egui::Color32) {
    let width = cell.width() - 16.0;
    let clip = cell.intersect(ui.clip_rect());
    if width <= 0.0 || !clip.is_positive() {
        return;
    }
    let mut label = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    label.wrap.max_width = width;
    label.wrap.max_rows = 1;
    label.wrap.break_anywhere = true;
    label.wrap.overflow_character = Some('…');
    let galley = ui.painter().layout_job(label);
    let position = egui::pos2(cell.left() + 8.0, cell.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(clip).galley(position, galley, color);
}

pub struct Servers {
    tab: ServerTab,
    request_seq: u64,
    internet_req: Option<u64>,
    lan_req: Option<u64>,
    internet: Vec<GameServerEntry>,
    lan: Vec<GameServerEntry>,
    internet_loading: bool,
    internet_err: Option<String>,
    lan_loading: bool,
    filter_app: Option<AppId>,
    search: String,
    map_filter: String,
    has_players: bool,
    not_full: bool,
    no_password: bool,
    vac_secure: bool,
    sort: SortCol,
    sort_asc: bool,
    selected: Option<(ServerRowKey, u64)>,
    selection_returns: Vec<(ServerTab, Option<AppId>, ServerRowKey)>,
    restore_selection: bool,
    visible_row_order: Vec<u64>,
    focus_after_unfavorite: Option<u64>,
    row_visits: HashMap<ServerRowKey, u64>,
    next_row_visit: u64,
    reset_rows: bool,
    last_primary_row: Option<u64>,
    inspect_banner: bool,
    scope: Option<(PathBuf, model::SteamId, u32)>,
    generation: u64,
    saw_login: bool,
    details: Option<String>,
    detail_visit: Option<u64>,
    detail_readback: DetailReadback,
    detail_tab: DetailTab,
    connect_banner: Option<(String, Option<String>)>,
    pending_connect_query: Option<String>,
    add_dialog: Option<(String, String)>,
    add_error: Option<String>,
    local_lists: Option<(PathBuf, u32, ServerBrowserLists)>,
    live_info: HashMap<ServerRowKey, a2s::ServerInfo>,
    queried_saved: HashSet<ServerRowKey>,
    pending_saved: HashMap<u64, (String, ServerRowKey)>,
    initialized: bool,
}

impl Default for Servers {
    fn default() -> Self {
        Self {
            tab: ServerTab::Internet,
            request_seq: 0,
            internet_req: None,
            lan_req: None,
            internet: Vec::new(),
            lan: Vec::new(),
            internet_loading: false,
            internet_err: None,
            lan_loading: false,
            filter_app: None,
            search: String::new(),
            map_filter: String::new(),
            has_players: false,
            not_full: false,
            no_password: false,
            vac_secure: false,
            sort: SortCol::Players,
            sort_asc: false,
            selected: None,
            selection_returns: Vec::new(),
            restore_selection: false,
            visible_row_order: Vec::new(),
            focus_after_unfavorite: None,
            row_visits: HashMap::new(),
            next_row_visit: 0,
            reset_rows: false,
            last_primary_row: None,
            inspect_banner: false,
            scope: None,
            generation: 0,
            saw_login: false,
            details: None,
            detail_visit: None,
            detail_readback: DetailReadback::default(),
            detail_tab: DetailTab::Players,
            connect_banner: None,
            pending_connect_query: None,
            add_dialog: None,
            add_error: None,
            local_lists: None,
            live_info: HashMap::new(),
            queried_saved: HashSet::new(),
            pending_saved: HashMap::new(),
            initialized: false,
        }
    }
}

impl Servers {
    fn steam_root(ctx: &Ctx) -> PathBuf {
        if !ctx.local.steam_root.as_os_str().is_empty() {
            ctx.local.steam_root.clone()
        } else {
            client::store::config_dir().join("steam")
        }
    }

    fn account_id(ctx: &Ctx) -> u32 {
        if ctx.state.steam_id != 0 {
            model::account_id(ctx.state.steam_id)
        } else {
            ctx.local
                .accounts
                .iter()
                .find(|a| a.most_recent)
                .or(ctx.local.accounts.first())
                .map(|a| model::account_id(a.steam_id))
                .unwrap_or(0)
        }
    }

    // The fallback local account is for an initial local session. It is
    // never a substitute for the previous user after an explicit sign-out.
    fn bind_scope(&mut self, root: &std::path::Path, owner: model::SteamId, account: u32) -> bool {
        self.saw_login |= owner != 0;
        let active = account != 0 && (owner != 0 || !self.saw_login);
        let account = if active { account } else { 0 };
        if let Some((old_root, old_owner, old_account)) = &self.scope {
            if root == old_root.as_path() && owner == *old_owner && account == *old_account {
                return active;
            }
            // Keep the sequence monotonic. A late master/LAN reply must
            // never be mistaken for a request from the next login.
            *self = Self {
                generation: self.generation.wrapping_add(1),
                saw_login: self.saw_login,
                request_seq: self.request_seq,
                initialized: self.initialized,
                tab: self.tab,
                sort: self.sort,
                sort_asc: self.sort_asc,
                ..Self::default()
            };
        }
        self.scope = Some((root.to_path_buf(), owner, account));
        active
    }

    fn sync_scope(&mut self, ctx: &Ctx) -> bool {
        let id = ctx.state.steam_id;
        let valid = ctx.state.account != "demo"
            && (id == 0 || ctx.state.phase == client::state::Phase::LoggedIn);
        let account = if valid { Self::account_id(ctx) } else { 0 };
        self.bind_scope(&ctx.local.steam_root, id, account)
    }

    fn begin_details(&mut self, addr: &str, visit: Option<u64>) -> u64 {
        self.clear_details();
        self.details = Some(addr.to_string());
        self.detail_visit = visit;
        self.request_seq += 1;
        let request_id = self.request_seq;
        self.detail_readback.request = Some(request_id);
        if let Some(key) = self.saved_detail_key().cloned() {
            // A fresh explicit read supersedes an automatic probe of this row.
            self.pending_saved.retain(|_, (_, pending_key)| *pending_key != key);
            self.queried_saved.insert(key);
        }
        request_id
    }

    fn saved_detail_key(&self) -> Option<&ServerRowKey> {
        if matches!(self.tab, ServerTab::Internet | ServerTab::Lan) {
            return None;
        }
        let visit = self.detail_visit?;
        self.row_visits.iter().find_map(|(key, id)| (*id == visit).then_some(key))
    }

    fn clear_details(&mut self) {
        self.details = None;
        self.detail_visit = None;
        self.detail_readback = DetailReadback::default();
    }

    fn restart_saved_probes(&mut self) {
        self.pending_saved.clear();
        self.queried_saved.clear();
    }

    fn probe_saved_row(&mut self, row: &GameServerEntry) -> Option<u64> {
        let key = ServerRowKey::from(row);
        if self.queried_saved.len() >= 48 || !self.queried_saved.insert(key.clone()) {
            return None;
        }
        Some(self.register_saved_probe(row, key))
    }

    fn register_saved_probe(&mut self, row: &GameServerEntry, key: ServerRowKey) -> u64 {
        self.request_seq += 1;
        self.pending_saved.insert(self.request_seq, (row.addr.clone(), key));
        self.request_seq
    }

    fn apply_browser_part(&mut self, request_id: u64, addr: &str, part: &BrowserServerPart) {
        if self.detail_readback.request == Some(request_id)
            && self.details.as_deref() == Some(addr)
            && self.row_visit_is_live(self.detail_visit)
        {
            match part {
                BrowserServerPart::Info(Ok(info)) => {
                    self.detail_readback.info = Some(info.clone());
                    if let Some(key) = self.saved_detail_key().cloned() {
                        self.live_info.insert(key, info.clone());
                    }
                }
                BrowserServerPart::Info(Err(_)) => {}
                BrowserServerPart::Players(result) => self.detail_readback.players = Some(result.clone()),
                BrowserServerPart::Rules(result) => self.detail_readback.rules = Some(result.clone()),
            }
            return;
        }
        let BrowserServerPart::Info(result) = part else { return };
        if self.pending_saved.get(&request_id).is_none_or(|(expected, _)| expected != addr) {
            return;
        }
        if let Some((_, key)) = self.pending_saved.remove(&request_id) {
            if let Ok(info) = result {
                self.live_info.insert(key, info.clone());
            }
        }
    }

    fn set_tab(&mut self, tab: ServerTab) {
        if self.tab != tab {
            self.park_selection();
            self.tab = tab;
            self.retire_tab_rows();
            self.restore_selection = true;
        }
    }

    fn set_game_filter(&mut self, app: Option<AppId>) -> bool {
        if self.filter_app == app {
            return false;
        }
        self.park_selection();
        self.filter_app = app;
        self.retire_tab_rows();
        self.restore_selection = true;
        // The Internet cache and pending reply belong to the old game query.
        // Keep same-game refresh behavior, but never show that cache on a game switch.
        self.internet_req = None;
        self.internet.clear();
        self.internet_err = None;
        self.internet_loading = false;
        true
    }

    fn park_selection(&mut self) {
        let Some((key, _)) = &self.selected else { return };
        self.selection_returns.retain(|(tab, app, _)| (*tab, *app) != (self.tab, self.filter_app));
        if self.selection_returns.len() >= 32 {
            self.selection_returns.remove(0);
        }
        self.selection_returns.push((self.tab, self.filter_app, key.clone()));
    }

    // A return restores only an exact row key, using the new visit ID. It
    // never restores the old focus, click, details, or permission to act.
    fn restore_parked_selection(&mut self, wait_for_snapshot: bool) -> Option<u64> {
        if !self.restore_selection {
            return None;
        }
        let parked = self.selection_returns.iter().position(|(tab, app, _)| (*tab, *app) == (self.tab, self.filter_app));
        let Some(index) = parked else {
            self.restore_selection = false;
            return None;
        };
        let visit = self.row_visits.get(&self.selection_returns[index].2).copied();
        if visit.is_none() && wait_for_snapshot {
            return None;
        }
        self.restore_selection = false;
        let (_, _, key) = self.selection_returns.remove(index);
        if let Some(visit) = visit {
            self.selected = Some((key, visit));
        }
        visit
    }

    fn retire_tab_rows(&mut self) {
        self.restart_saved_probes();
        self.reset_rows = true;
        self.restore_selection = false;
        self.focus_after_unfavorite = None;
        self.selected = None;
        self.last_primary_row = None;
        self.inspect_banner = false;
        self.clear_details();
    }

    // IDs are scoped to a continuous visible row visit, not the list index or
    // a reused address. Sorting and same-key updates keep the ID; leaving the
    // tab, filtering out a row, or replacing it permanently retires that ID.
    fn reconcile_rows(&mut self, rows: &[BrowserRow]) -> Vec<u64> {
        let mut retired = Vec::new();
        if std::mem::take(&mut self.reset_rows) {
            retired.extend(self.row_visits.drain().map(|(_, visit)| visit));
        }
        let visible: HashSet<_> = rows.iter().map(|(key, _)| key).collect();
        self.row_visits.retain(|key, visit| {
            if visible.contains(key) {
                true
            } else {
                retired.push(*visit);
                false
            }
        });
        for (key, _) in rows {
            if !self.row_visits.contains_key(key) {
                self.next_row_visit += 1;
                self.row_visits.insert(key.clone(), self.next_row_visit);
            }
        }
        if self.selected.as_ref().is_some_and(|(key, visit)| self.row_visits.get(key) != Some(visit)) {
            self.selected = None;
        }
        if self.detail_visit.is_some_and(|visit| retired.contains(&visit)) {
            self.clear_details();
        }
        if self.last_primary_row.is_some_and(|visit| retired.contains(&visit)) {
            self.last_primary_row = None;
        }
        retired
    }

    fn row_visit_is_live(&self, visit: Option<u64>) -> bool {
        visit.is_none_or(|visit| !self.reset_rows && self.row_visits.values().any(|id| *id == visit))
    }

    fn take_list_reply(pending: &mut Option<u64>, request_id: u64) -> bool {
        if *pending != Some(request_id) {
            return false;
        }
        *pending = None;
        true
    }

    fn apply_internet_reply(&mut self, request_id: u64, result: &Result<Vec<GameServerEntry>, String>) {
        if !Self::take_list_reply(&mut self.internet_req, request_id) {
            return;
        }
        self.internet_loading = false;
        match result {
            Ok(list) => {
                self.internet.clone_from(list);
                self.internet_err = None;
            }
            Err(error) => self.internet_err = Some(error.clone()),
        }
    }

    fn ensure_lists(&mut self, ctx: &Ctx) -> &ServerBrowserLists {
        let root = Self::steam_root(ctx);
        let acct = Self::account_id(ctx);
        let needs_reload = self
            .local_lists
            .as_ref()
            .is_none_or(|(r, a, _)| *r != root || *a != acct);
        if needs_reload {
            let lists = local::servers::load_lists(&root, acct);
            self.local_lists = Some((root, acct, lists));
        }
        &self.local_lists.as_ref().unwrap().2
    }

    fn reload_lists(&mut self, ctx: &Ctx) {
        let root = Self::steam_root(ctx);
        let acct = Self::account_id(ctx);
        let lists = local::servers::load_lists(&root, acct);
        self.local_lists = Some((root, acct, lists));
    }

    fn build_master_filter(&self) -> String {
        let mut f = String::new();
        if let Some(app_id) = self.filter_app {
            f.push_str(&format!("\\appid\\{app_id}"));
        }
        let map = self.map_filter.trim();
        if !map.is_empty() && !map.contains('\\') {
            f.push_str(&format!("\\map\\{map}"));
        }
        if self.has_players {
            f.push_str("\\empty\\1");
        }
        if self.not_full {
            f.push_str("\\full\\1");
        }
        if self.vac_secure {
            f.push_str("\\secure\\1");
        }
        f
    }

    fn refresh_tab(&mut self, ctx: &Ctx) {
        self.initialized = true;
        match self.tab {
            ServerTab::Internet => {
                self.request_seq += 1;
                let req = self.request_seq;
                self.internet_req = Some(req);
                self.internet_loading = true;
                self.internet_err = None;
                let filter = self.build_master_filter();
                ctx.send(Command::BrowseGameServers {
                    request_id: req,
                    filter,
                    max: 500,
                });
            }
            ServerTab::Lan => {
                self.request_seq += 1;
                let req = self.request_seq;
                self.lan_req = Some(req);
                self.lan_loading = true;
                ctx.send(Command::DiscoverLanServers { request_id: req });
            }
            ServerTab::Favorites | ServerTab::History | ServerTab::Friends => {
                self.restart_saved_probes();
                if self.detail_visit.is_some() {
                    self.clear_details();
                }
                self.reload_lists(ctx);
            }
        }
    }

    fn merge_saved(&self, s: &SavedServer) -> GameServerEntry {
        let (ip, port) = local::servers::parse_ipv4_port(&s.addr).unwrap_or((0, 0));
        let mut entry = GameServerEntry {
            addr: s.addr.clone(),
            ip,
            game_port: port,
            query_port: port,
            steam_id: 0,
            app_id: s.app_id,
            name: if s.name.is_empty() { s.addr.clone() } else { s.name.clone() },
            map: String::new(),
            game_dir: s.game_dir.clone(),
            description: String::new(),
            players: 0,
            max_players: 0,
            bots: 0,
            password: false,
            secure: false,
            ping_ms: 0,
            tags: String::new(),
        };
        if let Some(live) = self.live_info.get(&ServerRowKey::from(&entry)) {
            Self::apply_live_info(&mut entry, live);
        }
        entry
    }

    fn apply_live_info(entry: &mut GameServerEntry, live: &a2s::ServerInfo) {
        if !live.name.is_empty() {
            entry.name = live.name.clone();
        }
        entry.map = live.map.clone();
        entry.description = live.game.clone();
        entry.players = u32::from(live.players);
        entry.max_players = u32::from(live.max_players);
        entry.bots = u32::from(live.bots);
        entry.password = live.password;
        entry.secure = live.vac;
        entry.ping_ms = live.ping_ms;
    }

    fn matches_game(&self, entry: &GameServerEntry) -> bool {
        self.filter_app.is_none_or(|app| entry.app_id == 0 || entry.app_id == app)
    }

    fn matches_status(&self, entry: &GameServerEntry, known_info: bool) -> bool {
        (!self.has_players || entry.players != 0)
            && (!self.not_full || (entry.max_players != 0 && entry.players < entry.max_players))
            && (!self.no_password || (known_info && !entry.password))
            && (!self.vac_secure || entry.secure)
    }

    fn current_rows(&mut self, ctx: &Ctx) -> Vec<BrowserRow> {
        self.ensure_lists(ctx);
        let mut rows: Vec<GameServerEntry> = match self.tab {
            ServerTab::Internet => self.internet.clone(),
            ServerTab::Lan => self.lan.clone(),
            ServerTab::Favorites => self
                .local_lists
                .as_ref()
                .map(|(_, _, l)| l.favorites.iter().map(|s| self.merge_saved(s)).collect())
                .unwrap_or_default(),
            ServerTab::History => self
                .local_lists
                .as_ref()
                .map(|(_, _, l)| l.history.iter().map(|s| self.merge_saved(s)).collect())
                .unwrap_or_default(),
            ServerTab::Friends => {
                let mut list = Vec::new();
                for p in ctx.state.friend_list() {
                    let Some(addr) = p.server.as_deref() else { continue };
                    let app_id = p.game_app_id.unwrap_or(0);
                    let mut entry = self.merge_saved(&SavedServer {
                        addr: addr.to_string(),
                        name: p.game_name.clone().unwrap_or_else(|| p.name.clone()),
                        app_id,
                        game_dir: String::new(),
                        last_played: 0,
                    });
                    if entry.description.is_empty() {
                        entry.description = p.name.clone();
                    }
                    list.push(entry);
                }
                list
            }
        };

        rows.retain(|row| self.matches_game(row));
        let saved_rows = !matches!(self.tab, ServerTab::Internet | ServerTab::Lan);
        if saved_rows {
            for row in &rows {
                if let Some(request_id) = self.probe_saved_row(row) {
                    ctx.send(Command::QueryBrowserServer { request_id, addr: row.addr.clone(), details: false });
                }
            }
        }

        let q = self.search.trim().to_ascii_lowercase();
        let m_q = self.map_filter.trim().to_ascii_lowercase();
        rows.retain(|s| {
            if !q.is_empty()
                && !s.name.to_ascii_lowercase().contains(&q)
                && !s.addr.to_ascii_lowercase().contains(&q)
                && !s.description.to_ascii_lowercase().contains(&q)
                && !s.map.to_ascii_lowercase().contains(&q)
            {
                return false;
            }
            if !m_q.is_empty() && !s.map.to_ascii_lowercase().contains(&m_q) {
                return false;
            }
            let known_info = !saved_rows || self.live_info.contains_key(&ServerRowKey::from(s));
            self.matches_status(s, known_info)
        });

        self.sort_rows(rows)
    }

    fn sort_rows(&self, rows: Vec<GameServerEntry>) -> Vec<BrowserRow> {
        let mut rows: Vec<_> = rows.into_iter().map(|row| (ServerRowKey::from(&row), row)).collect();
        rows.sort_by(|(a_key, a), (b_key, b)| {
            let ord = match self.sort {
                SortCol::Name => a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()),
                SortCol::Game => a.description.to_ascii_lowercase().cmp(&b.description.to_ascii_lowercase()),
                SortCol::Map => a.map.to_ascii_lowercase().cmp(&b.map.to_ascii_lowercase()),
                SortCol::Players => a.players.cmp(&b.players),
                SortCol::Ping => a.ping_ms.cmp(&b.ping_ms),
            };
            (if self.sort_asc { ord } else { ord.reverse() })
                .then_with(|| a_key.cmp(b_key))
        });
        // Repeated packets for the same row are not separate focus/selection targets.
        let mut seen = HashSet::new();
        rows.retain(|(key, _)| seen.insert(key.clone()));
        rows
    }

    fn is_favorite(&self, addr: &str) -> bool {
        self.local_lists
            .as_ref()
            .is_some_and(|(_, _, l)| l.favorites.iter().any(|s| s.addr == addr))
    }

    // Return true only if the existing local favorite was removed.
    fn toggle_favorite(&mut self, ctx: &Ctx, entry: &GameServerEntry) -> bool {
        let root = Self::steam_root(ctx);
        let acct = Self::account_id(ctx);
        if self.is_favorite(&entry.addr) {
            if let Ok(lists) = local::servers::remove_favorite(&root, acct, &entry.addr) {
                self.local_lists = Some((root, acct, lists));
                // Removal is a hard gap even if the same endpoint is added again.
                if self.tab == ServerTab::Favorites {
                    let key = ServerRowKey::from(entry);
                    self.live_info.remove(&key);
                    self.queried_saved.remove(&key);
                    self.pending_saved.retain(|_, (_, pending_key)| *pending_key != key);
                    self.clear_details();
                }
                return true;
            }
        } else {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let saved = SavedServer {
                addr: entry.addr.clone(),
                name: entry.name.clone(),
                app_id: entry.app_id,
                game_dir: entry.game_dir.clone(),
                last_played: now,
            };
            if let Ok(lists) = local::servers::add_favorite(&root, acct, saved) {
                self.local_lists = Some((root, acct, lists));
            }
        }
        false
    }

    fn resolve_app_id(&self, ctx: &Ctx, entry: &GameServerEntry) -> Option<AppId> {
        if entry.app_id != 0 {
            return Some(entry.app_id);
        }
        if let Some(app) = self.filter_app {
            return Some(app);
        }
        if !entry.game_dir.is_empty() {
            if let Some(g) = ctx.local.games.iter().find(|g| g.install_dir.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(&entry.game_dir))) {
                return Some(g.app_id);
            }
        }
        None
    }

    fn connect_server(&mut self, ctx: &mut Ctx, entry: &GameServerEntry, password: Option<&str>) {
        let Some(app_id) = self.resolve_app_id(ctx, entry) else {
            ctx.toast(t!("Select the game in the filter above to launch and connect."));
            return;
        };
        let connect = match password.map(str::trim).filter(|p| !p.is_empty()) {
            Some(pw) => format!("+connect {} +password {pw}", entry.addr),
            None => format!("+connect {}", entry.addr),
        };
        let root = Self::steam_root(ctx);
        let acct = Self::account_id(ctx);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(lists) = local::servers::record_history(
            &root,
            acct,
            SavedServer {
                addr: entry.addr.clone(),
                name: entry.name.clone(),
                app_id,
                game_dir: entry.game_dir.clone(),
                last_played: now,
            },
        ) {
            self.local_lists = Some((root, acct, lists));
        }
        ctx.act(Action::JoinGame { app_id, connect });
    }
}

impl Extension for Servers {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "servers",
            name: "Game Servers",
            author: "Aurora",
            description: "Browse Internet, Favorites, History, LAN, and Friends servers",
            core: true,
            ..Manifest::DEFAULT
        }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("servers", "Game Servers", icons::GLOBE).hidden().order(65)]
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        if let Some(arg) = arg {
            if let Some(target) = arg.strip_prefix("connect:") {
                let (addr, password) = match target.split_once('|') {
                    Some((a, p)) => (a.to_string(), Some(p.to_string())),
                    None => (target.to_string(), None),
                };
                self.retire_tab_rows();
                self.tab = ServerTab::Favorites;
                self.inspect_banner = true;
                self.connect_banner = Some((addr.clone(), password));
                self.pending_connect_query = Some(addr);
                return;
            }
            if let Ok(id) = arg.parse::<AppId>() {
                self.set_game_filter(Some(id));
                self.initialized = false;
            }
        }
    }

    fn on_event(&mut self, event: &Event, ctx: &mut Ctx) {
        match event {
            Event::LoggedOut { .. } | Event::LoginCancelled => self.saw_login = true,
            Event::LoggedIn { .. } | Event::LoginFailed(_) | Event::ConnectionError { .. }
            | Event::GameServerList { .. } | Event::LanServerList { .. }
            | Event::BrowserServerPart { .. } => {}
            _ => return,
        }
        if !self.sync_scope(ctx) {
            return;
        }
        match event {
            Event::GameServerList { request_id, result } => self.apply_internet_reply(*request_id, result),
            Event::LanServerList { request_id, servers } => {
                if !Self::take_list_reply(&mut self.lan_req, *request_id) {
                    return;
                }
                self.lan_loading = false;
                self.lan = servers.clone();
            }
            Event::BrowserServerPart { request_id, addr, part } => self.apply_browser_part(*request_id, addr, part),
            _ => {}
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        if !self.sync_scope(ctx) {
            w::empty(ui, ctx.theme, icons::GLOBE, t!("Game Servers"), t!("Sign in"));
            return;
        }
        ui.push_id(("servers", self.generation), |ui| self.browser(ui, ctx));
    }
}

impl Servers {
    fn browser(&mut self, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        let row_scope = ui.id().with("server-row-visit");
        if let Some(addr) = self.pending_connect_query.take() {
            let request_id = self.begin_details(&addr, None);
            ctx.send(Command::QueryBrowserServer { request_id, addr, details: true });
        }
        if !self.initialized {
            self.refresh_tab(ctx);
        }

        let mut connect_to_entry: Option<(GameServerEntry, Option<String>, Option<u64>)> = None;
        let mut fav_toggle_entry: Option<(GameServerEntry, Option<u64>)> = None;
        let mut query_details: Option<(String, Option<u64>)> = None;
        let mut clicked_row = None;
        let mut refresh_now = false;

        egui::Frame::new()
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                let refresh_id = ui.horizontal_wrapped(|ui| {
                    ui.label(w::text_bold(format!("{}  {}", icons::GLOBE, t!("Game Servers")), 20.0, t.text));
                    ui.horizontal_wrapped(|ui| {
                        if w::button(ui, &t, Some(icons::PLUS), t!("Add Server…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            let default_app = self.filter_app.map(|a| a.to_string()).unwrap_or_default();
                            self.add_dialog = Some((String::new(), default_app));
                            self.add_error = None;
                        }
                        let refresh = w::button(ui, &t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Primary, w::Size::Sm);
                        if refresh.clicked() {
                            refresh_now = true;
                        }
                        refresh.id
                    }).inner
                }).inner;
                ui.add_space(10.0);

                if let Some((addr, pw)) = self.connect_banner.clone() {
                    let mut banner_entry = self.merge_saved(&SavedServer {
                        addr: addr.clone(),
                        name: addr.clone(),
                        app_id: self.filter_app.unwrap_or(0),
                        game_dir: String::new(),
                        last_played: 0,
                    });
                    if self.detail_visit.is_none() && self.details.as_ref() == Some(&addr) {
                        if let Some(info) = &self.detail_readback.info {
                            Self::apply_live_info(&mut banner_entry, info);
                        }
                    }
                    egui::Frame::new()
                        .fill(t.accent.gamma_multiply(0.14))
                        .stroke(Stroke::new(1.0, t.accent))
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(w::text_semibold(format!("steam://connect/{addr}"), 13.5, t.text));
                                if !banner_entry.map.is_empty() {
                                    ui.label(w::text(format!("{} · {}/{}", banner_entry.name, banner_entry.players, banner_entry.max_players), 13.0, t.text_dim));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if w::button(ui, &t, Some(icons::X), t!("Dismiss"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                        self.connect_banner = None;
                                        self.inspect_banner = false;
                                        if self.detail_visit.is_none() {
                                            self.clear_details();
                                        }
                                    }
                                    if w::button(ui, &t, Some(icons::PLAY), t!("Connect"), w::Kind::Primary, w::Size::Sm).clicked() {
                                        connect_to_entry = Some((banner_entry.clone(), pw.clone(), None));
                                    }
                                });
                            });
                        });
                    ui.add_space(8.0);
                }

                // Tabs have stable identities even when translated labels wrap.
                ui.horizontal_wrapped(|ui| {
                    let tabs = [
                        (ServerTab::Internet, t!("Internet")),
                        (ServerTab::Favorites, t!("Favorites")),
                        (ServerTab::History, t!("History")),
                        (ServerTab::Lan, t!("LAN")),
                        (ServerTab::Friends, t!("Friends")),
                    ];
                    for (tab, label) in tabs {
                        let clicked = ui
                            .push_id(("server-tab", tab as u8), |ui| w::chip(ui, &t, label, self.tab == tab).clicked())
                            .inner;
                        if clicked {
                            self.set_tab(tab);
                            self.refresh_tab(ctx);
                        }
                    }
                });
                ui.add_space(10.0);

                // Filters row
                ui.horizontal_wrapped(|ui| {
                    let selected_label = self
                        .filter_app
                        .and_then(|id| ctx.state.app_name(id).map(String::from).or_else(|| Some(format!("App {id}"))))
                        .unwrap_or_else(|| t!("All games").to_string());
                    egui::ComboBox::from_id_salt("srv-app-filter")
                        .selected_text(w::text(selected_label, 13.0, t.text))
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(self.filter_app.is_none(), t!("All games")).clicked()
                                && self.set_game_filter(None) && self.tab == ServerTab::Internet
                            {
                                refresh_now = true;
                            }
                            let mut installed = ctx.local.games.clone();
                            installed.sort_by(|a, b| model::cmp_ignore_case(&a.name, &b.name));
                            for g in installed {
                                if ui.selectable_label(self.filter_app == Some(g.app_id), &g.name).clicked()
                                    && self.set_game_filter(Some(g.app_id)) && self.tab == ServerTab::Internet
                                {
                                    refresh_now = true;
                                }
                            }
                        });
                    // Keep the inner text edits from moving the toolbar cursor inside the fields.
                    ui.scope(|ui| w::search(ui, &t, &mut self.search, t!("Filter server name or IP"), 210.0));
                    ui.scope(|ui| w::search(ui, &t, &mut self.map_filter, t!("Map"), 130.0));
                    ui.checkbox(&mut self.has_players, t!("Has players"));
                    ui.checkbox(&mut self.not_full, t!("Not full"));
                    ui.checkbox(&mut self.no_password, t!("No password"));
                    ui.checkbox(&mut self.vac_secure, t!("VAC secure"));
                });
                ui.add_space(8.0);

                if refresh_now {
                    self.refresh_tab(ctx);
                }
                let loading = (self.tab == ServerTab::Internet && self.internet_loading)
                    || (self.tab == ServerTab::Lan && self.lan_loading);
                if loading {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0).color(t.accent));
                        ui.label(w::text(t!("Querying servers…"), 13.0, t.text_dim));
                    });
                    ui.add_space(4.0);
                }
                if self.tab == ServerTab::Internet {
                    if let Some(err) = &self.internet_err {
                        ui.label(w::text(format!("{}  {err}", icons::WARNING), 13.0, t.danger));
                        ui.add_space(4.0);
                    }
                }

                let rows = self.current_rows(ctx);
                let focused = ui.memory(|memory| memory.focused());
                let unfavorited = self.focus_after_unfavorite.take();
                let retired = self.reconcile_rows(&rows);
                let prior_focus_index = self.visible_row_order.iter().position(|visit| {
                    retired.contains(visit) && (focused == Some(row_scope.with(visit)) || unfavorited == Some(*visit))
                });
                for visit in retired {
                    ui.memory_mut(|memory| memory.surrender_focus(row_scope.with(visit)));
                }
                self.visible_row_order = rows.iter().map(|(key, _)| self.row_visits[key]).collect();
                let failed = self.tab == ServerTab::Internet && self.internet_err.is_some();
                let restored_visit = self.restore_parked_selection(loading || failed);
                let navigation_visit = prior_focus_index.and_then(|index| {
                    restored_visit.or_else(|| fallback_row_visit(&self.visible_row_order, index))
                });
                let avail_h = ui.available_height();
                let inspector_h = if self.selected.is_some() || self.inspect_banner { 200.0 } else { 0.0 };
                let table_h = (avail_h - inspector_h - 12.0).max(160.0);

                // Header
                egui::Frame::new()
                    .fill(t.chrome)
                    .corner_radius(CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 })
                    .inner_margin(Margin::symmetric(0, 6))
                    .show(ui, |ui| {
                        let widths = server_column_widths(ui.available_width());
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let mut hdr = |ui: &mut Ui, col: SortCol, label: &str, w_px: f32| {
                                let arrow = if self.sort == col {
                                    if self.sort_asc { " ▲" } else { " ▼" }
                                } else {
                                    ""
                                };
                                let (r, resp) = ui.allocate_exact_size(vec2(w_px, 18.0), Sense::click());
                                paint_server_cell(ui, r, &format!("{label}{arrow}"), w::font_semibold(12.0), t.text_dim);
                                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(label).clicked() {
                                    if self.sort == col {
                                        self.sort_asc = !self.sort_asc;
                                    } else {
                                        self.sort = col;
                                        self.sort_asc = matches!(col, SortCol::Name | SortCol::Game | SortCol::Map | SortCol::Ping);
                                    }
                                }
                            };
                            hdr(ui, SortCol::Name, t!("Server"), widths[0]);
                            hdr(ui, SortCol::Game, t!("Game"), widths[1]);
                            hdr(ui, SortCol::Map, t!("Map"), widths[2]);
                            hdr(ui, SortCol::Players, t!("Players"), widths[3]);
                            hdr(ui, SortCol::Ping, t!("Ping"), widths[4]);
                        });
                    });

                egui::ScrollArea::vertical()
                    .id_salt(("srv-rows", self.tab as u8))
                    .max_height(table_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if rows.is_empty() {
                            if show_empty_rows(loading, failed) {
                                w::empty(ui, &t, icons::GLOBE, t!("No servers found"), t!("Try refreshing or clearing filters."));
                            }
                            return;
                        }
                        for (key, entry) in &rows {
                            let visit = self.row_visits[key];
                            let sel = self.selected.as_ref().is_some_and(|(selected, id)| selected == key && *id == visit);
                            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                            let resp = ui.interact(rect, row_scope.with(visit), Sense::click());
                            if restored_visit == Some(visit) || navigation_visit == Some(visit) {
                                resp.scroll_to_me(None);
                            }
                            if !ui.is_rect_visible(rect) && !resp.context_menu_opened() {
                                continue;
                            }
                            let hover = resp.hovered();
                            if sel {
                                ui.painter().rect_filled(rect, t.corner_small(), t.accent.gamma_multiply(0.18));
                            } else if hover {
                                ui.painter().rect_filled(rect, t.corner_small(), t.surface);
                            }
                            if resp.has_focus() {
                                ui.painter().rect_stroke(rect, t.corner_small(), Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
                            }
                            let mut x = rect.left();
                            let flags_prefix = if entry.password { "🔒 " } else { "" };
                            let name = if entry.name.is_empty() { &entry.addr } else { &entry.name };
                            let label = format!("{flags_prefix}{name}");
                            let players = format!("{}/{}", entry.players, entry.max_players);
                            let ping_txt = if entry.ping_ms == 0 { "—".into() } else { format!("{} ms", entry.ping_ms) };
                            let cells = [
                                (label.as_str(), w::font(13.0), t.text),
                                (entry.description.as_str(), w::font(12.5), t.text_dim),
                                (entry.map.as_str(), w::font(12.5), t.text_dim),
                                (players.as_str(), w::font(12.5), t.text),
                                (ping_txt.as_str(), w::font(12.5), t.text_dim),
                            ];
                            for (width, (text, font, color)) in server_column_widths(rect.width()).into_iter().zip(cells) {
                                let cell = egui::Rect::from_min_size(egui::pos2(x, rect.top()), vec2(width, rect.height()));
                                paint_server_cell(ui, cell, text, font, color);
                                x += width;
                            }
                            let resp = resp.on_hover_text(format!("{name}\n{}\n{}\n{}", entry.description, entry.map, entry.addr));

                            if resp.clicked() {
                                self.selected = Some((key.clone(), visit));
                                self.restore_selection = false;
                                self.selection_returns.retain(|(tab, app, _)| (*tab, *app) != (self.tab, self.filter_app));
                                self.inspect_banner = false;
                                query_details = Some((entry.addr.clone(), Some(visit)));
                            }
                            if resp.clicked_by(egui::PointerButton::Primary) {
                                clicked_row = Some(visit);
                                // Egui's pointer click count can span a list update.
                                // Both clicks must target this same continuous row visit.
                                if resp.double_clicked() && self.last_primary_row == Some(visit) {
                                    connect_to_entry = Some((entry.clone(), None, Some(visit)));
                                }
                            }
                            let is_fav = self.is_favorite(&entry.addr);
                            resp.context_menu(|ui| {
                                if ui.button(format!("{}  {}", icons::PLAY, t!("Connect"))).clicked() {
                                    connect_to_entry = Some((entry.clone(), None, Some(visit)));
                                    ui.close();
                                }
                                let fav_lbl = if is_fav { t!("Remove from Favorites") } else { t!("Add to Favorites") };
                                if ui.button(format!("{}  {fav_lbl}", icons::STAR)).clicked() {
                                    fav_toggle_entry = Some((entry.clone(), Some(visit)));
                                    ui.close();
                                }
                                if ui.button(format!("{}  {}", icons::COPY, t!("Copy IP:Port"))).clicked() {
                                    ui.ctx().copy_text(entry.addr.clone());
                                    ui.close();
                                }
                                if ui.button(format!("{}  {}", icons::REFRESH, t!("Query server details"))).clicked() {
                                    query_details = Some((entry.addr.clone(), Some(visit)));
                                    ui.close();
                                }
                            });
                        }
                    });

                // Move navigation only, after the row widgets handled this frame.
                // The nearby row is not selected and does not inherit any action.
                if prior_focus_index.is_some() {
                    let target = navigation_visit.map_or(refresh_id, |visit| row_scope.with(visit));
                    ui.memory_mut(|memory| memory.request_focus(target));
                }

                // A deep-link banner is independent of ordinary list rows.
                // A retired row must not fall through to an address-only inspector.
                let inspect = self.selected.as_ref().and_then(|(key, visit)| {
                    rows.iter().find(|(row, _)| row == key).map(|(_, entry)| (entry.clone(), Some(*visit)))
                }).or_else(|| {
                    let (addr, _) = self.connect_banner.as_ref().filter(|_| self.inspect_banner)?;
                    Some((self.merge_saved(&SavedServer { addr: addr.clone(), ..Default::default() }), None))
                });
                if let Some((mut entry, visit)) = inspect {
                    ui.add_space(8.0);
                    let show_details = self.details.as_ref() == Some(&entry.addr) && self.detail_visit == visit;
                    if show_details {
                        if let Some(info) = &self.detail_readback.info {
                            Self::apply_live_info(&mut entry, info);
                        }
                    }
                    let addr = &entry.addr;
                    let is_fav = self.is_favorite(addr);
                    let inspector_id = ("server-inspector", visit, addr);
                    egui::Frame::new()
                        .fill(t.chrome)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.push_id(inspector_id, |ui| {
                                let name = if entry.name.is_empty() { addr } else { &entry.name };
                                let summary = format!("{addr} · {} · {} · {}/{}", entry.description, entry.map, entry.players, entry.max_players);
                                ui.add(egui::Label::new(w::text_semibold(name, 14.5, t.text)).truncate()).on_hover_text(name);
                                ui.add(egui::Label::new(w::text(&summary, 12.5, t.text_dim)).truncate()).on_hover_text(&summary);
                                ui.horizontal_wrapped(|ui| {
                                    if w::button(ui, &t, Some(icons::PLAY), t!("Connect"), w::Kind::Primary, w::Size::Sm).clicked() {
                                        connect_to_entry = Some((entry.clone(), None, visit));
                                    }
                                    let fav_lbl = if is_fav { t!("Unfavorite") } else { t!("Favorite") };
                                    if w::button(ui, &t, Some(icons::STAR), fav_lbl, w::Kind::Secondary, w::Size::Sm).clicked() {
                                        fav_toggle_entry = Some((entry.clone(), visit));
                                    }
                                    if w::button(ui, &t, Some(icons::COPY), t!("Copy IP"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                        ui.ctx().copy_text(addr.to_string());
                                    }
                                    if w::button(ui, &t, Some(icons::REFRESH), t!("Query"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                        query_details = Some((addr.to_string(), visit));
                                    }
                                });
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    if w::chip(ui, &t, t!("Players"), self.detail_tab == DetailTab::Players).clicked() {
                                        self.detail_tab = DetailTab::Players;
                                    }
                                    if w::chip(ui, &t, t!("Rules"), self.detail_tab == DetailTab::Rules).clicked() {
                                        self.detail_tab = DetailTab::Rules;
                                    }
                                });
                            });
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().id_salt((inspector_id, self.detail_tab as u8)).max_height(105.0).show(ui, |ui| match self.detail_tab {
                                DetailTab::Players => match self.detail_readback.players.as_ref().filter(|_| show_details) {
                                    Some(Ok(players)) if players.is_empty() => {
                                        ui.label(w::text(t!("No player details reported."), 12.5, t.text_faint));
                                    }
                                    Some(Ok(players)) => {
                                        for p in players {
                                            ui.horizontal(|ui| {
                                                ui.label(w::text(&p.name, 12.5, t.text));
                                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                    ui.label(w::text(format!("Score: {} · {:.0}m", p.score, p.duration_secs / 60.0), 12.0, t.text_dim));
                                                });
                                            });
                                        }
                                    }
                                    Some(Err(e)) => {
                                        ui.label(w::text(e, 12.5, t.text_faint));
                                    }
                                    None => {
                                        ui.label(w::text(t!("Select Query to fetch player details."), 12.5, t.text_faint));
                                    }
                                },
                                DetailTab::Rules => match self.detail_readback.rules.as_ref().filter(|_| show_details) {
                                    Some(Ok(rules)) if rules.is_empty() => {
                                        ui.label(w::text(t!("No rules reported."), 12.5, t.text_faint));
                                    }
                                    Some(Ok(rules)) => {
                                        for (k, v) in rules {
                                            ui.horizontal(|ui| {
                                                ui.label(w::text_semibold(k, 12.0, t.text_dim));
                                                ui.label(w::text(v, 12.0, t.text));
                                            });
                                        }
                                    }
                                    Some(Err(e)) => {
                                        ui.label(w::text(e, 12.5, t.text_faint));
                                    }
                                    None => {
                                        ui.label(w::text(t!("Select Query to fetch server rules."), 12.5, t.text_faint));
                                    }
                                },
                            });
                        });
                }
            });

        // Add Server modal
        if let Some((mut addr_in, mut app_in)) = self.add_dialog.take() {
            let mut keep_open = true;
            ui::widgets::modal(ui.ctx(), egui::Id::unique(("add-server-modal", self.generation))).show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                ui.label(w::text_bold(t!("Add Server to Favorites"), 17.0, t.text));
                ui.add_space(8.0);
                ui.label(w::text(t!("IP:Port (e.g. 198.51.100.10:27015)"), 12.5, t.text_dim));
                ui.add(egui::TextEdit::singleline(&mut addr_in).desired_width(f32::INFINITY));
                ui.add_space(6.0);
                ui.label(w::text(t!("App ID (optional)"), 12.5, t.text_dim));
                ui.add(egui::TextEdit::singleline(&mut app_in).desired_width(f32::INFINITY));
                if let Some(err) = &self.add_error {
                    ui.add_space(4.0);
                    ui.label(w::text(err, 12.5, t.danger));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if w::button(ui, &t, Some(icons::PLUS), t!("Add"), w::Kind::Primary, w::Size::Sm).clicked() {
                        if local::servers::parse_ipv4_port(&addr_in).is_some() {
                            let app_id = app_in.trim().parse::<AppId>().unwrap_or(0);
                            let root = Self::steam_root(ctx);
                            let acct = Self::account_id(ctx);
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            let saved = SavedServer {
                                addr: addr_in.trim().to_string(),
                                name: addr_in.trim().to_string(),
                                app_id,
                                game_dir: String::new(),
                                last_played: now,
                            };
                            if let Ok(lists) = local::servers::add_favorite(&root, acct, saved.clone()) {
                                self.local_lists = Some((root, acct, lists));
                                self.set_tab(ServerTab::Favorites);
                                let row = self.merge_saved(&saved);
                                if self.matches_game(&row) {
                                    let key = ServerRowKey::from(&row);
                                    if self.queried_saved.insert(key.clone()) {
                                        let request_id = self.register_saved_probe(&row, key);
                                        ctx.send(Command::QueryBrowserServer { request_id, addr: row.addr, details: false });
                                    }
                                }
                            }
                            keep_open = false;
                        } else {
                            self.add_error = Some(t!("Enter a valid IPv4 address and port (a.b.c.d:port).").to_string());
                        }
                    }
                    if w::button(ui, &t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        keep_open = false;
                    }
                });
            });
            if keep_open {
                self.add_dialog = Some((addr_in, app_in));
            }
        }

        if ui.input(|input| input.pointer.button_clicked(egui::PointerButton::Primary)) {
            self.last_primary_row = clicked_row.filter(|visit| self.row_visit_is_live(Some(*visit)));
        }
        if let Some((addr, visit)) = query_details.filter(|(_, visit)| self.row_visit_is_live(*visit)) {
            let request_id = self.begin_details(&addr, visit);
            ctx.send(Command::QueryBrowserServer { request_id, addr, details: true });
        }
        if let Some((entry, visit)) = fav_toggle_entry.filter(|(_, visit)| self.row_visit_is_live(*visit)) {
            if self.toggle_favorite(ctx, &entry) && self.tab == ServerTab::Favorites {
                self.focus_after_unfavorite = visit;
            }
        }
        if let Some((entry, pw, _)) = connect_to_entry.filter(|(_, _, visit)| self.row_visit_is_live(*visit)) {
            self.connect_server(ctx, &entry, pw.as_deref());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_rebind_forgets_lists_and_pending_navigation_even_for_equal_account_bits() {
        let mut page = Servers::default();
        let root = std::path::Path::new("first");
        assert!(page.bind_scope(root, 0, 7));
        assert!(page.bind_scope(root, 7, 7));
        page.local_lists = Some((root.to_path_buf(), 7, ServerBrowserLists::default()));
        page.request_seq = 21;
        page.internet_req = Some(21);
        page.add_dialog = Some(("fixture".into(), "42".into()));
        page.on_navigate("servers", Some("connect:fixture|example"));
        page.begin_details("fixture", None);
        let saved_fixture = GameServerEntry { addr: "fixture".into(), ..Default::default() };
        assert_eq!(page.probe_saved_row(&saved_fixture), Some(23));
        assert!(page.bind_scope(root, 7, 7) && page.connect_banner.is_some());
        assert!(page.bind_scope(root, (1u64 << 32) + 7, 7));
        assert!(page.local_lists.is_none() && page.details.is_none() && page.queried_saved.is_empty());
        assert!(page.selected.is_none() && page.connect_banner.is_none() && page.pending_connect_query.is_none());
        assert!(page.add_dialog.is_none() && page.internet_req.is_none() && page.request_seq == 23);
        assert!(!page.bind_scope(root, 0, 7));
        assert!(page.bind_scope(root, 8, 8));
        page.search = "old".into();
        assert!(page.bind_scope(std::path::Path::new("second"), 8, 8));
        assert!(page.search.is_empty());
    }

    fn row(app_id: AppId, game_port: u16, players: u32) -> GameServerEntry {
        GameServerEntry {
            app_id,
            addr: "192.0.2.11:27015".into(),
            game_port,
            query_port: 27015,
            players,
            ..Default::default()
        }
    }

    #[test]
    fn server_selection_requires_the_same_game_ports_and_visible_row() {
        let mut page = Servers::default();
        let wanted = row(42, 27016, 7);
        let other_game = row(43, 27016, 7);
        let other_port = row(42, 27017, 7);
        let key = ServerRowKey::from(&wanted);
        let first = page.sort_rows(vec![other_port.clone(), wanted.clone(), other_game.clone(), wanted.clone()]);
        assert_eq!(first.len(), 3);
        assert!(page.reconcile_rows(&first).is_empty());
        let visit = page.row_visits[&key];
        page.selected = Some((key.clone(), visit));
        page.begin_details(&wanted.addr, Some(visit));
        page.last_primary_row = Some(visit);

        let ranks_reversed: Vec<_> = first.iter().rev().map(|(_, row)| row.clone()).collect();
        assert_eq!(first, page.sort_rows(ranks_reversed), "equal ranks use the complete stable key");
        let refreshed = GameServerEntry { players: 15, name: "new display".into(), ..wanted.clone() };
        let reordered = page.sort_rows(vec![other_game.clone(), refreshed, other_port.clone()]);
        assert!(page.reconcile_rows(&reordered).is_empty());
        assert_eq!(page.selected, Some((key.clone(), visit)));
        assert_eq!(page.row_visits[&key], visit);

        let replacement = page.sort_rows(vec![other_game, other_port]);
        assert_eq!(page.reconcile_rows(&replacement), vec![visit]);
        assert!(page.selected.is_none() && page.details.is_none() && page.last_primary_row.is_none());
        assert!(!page.row_visit_is_live(Some(visit)));
        let reappeared = page.sort_rows(vec![wanted]);
        page.reconcile_rows(&reappeared);
        assert_ne!(page.row_visits[&key], visit, "returning after a gap cannot reuse an old focus or action");
        assert!(page.selected.is_none());
    }

    #[test]
    fn server_favorites_visit_and_deep_link_are_not_internet_selection() {
        let mut page = Servers::default();
        let entry = row(42, 27015, 0);
        let key = ServerRowKey::from(&entry);
        let same_rows = page.sort_rows(vec![entry.clone()]);
        page.reconcile_rows(&same_rows);
        let internet_visit = page.row_visits[&key];
        page.selected = Some((key.clone(), internet_visit));

        page.set_tab(ServerTab::Favorites);
        assert!(!page.row_visit_is_live(Some(internet_visit)));
        assert_eq!(page.reconcile_rows(&same_rows), vec![internet_visit]);
        let favorite_visit = page.row_visits[&key];
        assert_ne!(internet_visit, favorite_visit);
        assert!(page.selected.is_none());

        page.on_navigate("servers", Some("connect:192.0.2.11:27015"));
        page.reconcile_rows(&same_rows);
        assert!(page.selected.is_none() && page.inspect_banner && page.connect_banner.is_some());
        assert_ne!(page.row_visits[&key], favorite_visit);
        page.reconcile_rows(&[]);
        assert!(page.selected.is_none() && page.inspect_banner && page.connect_banner.is_some());
    }

    #[test]
    fn server_returns_to_exact_favorite_by_game_without_reusing_old_action() {
        let mut page = Servers::default();
        page.set_tab(ServerTab::Favorites);
        assert!(page.set_game_filter(Some(42)));
        let favorite = GameServerEntry { name: "Same name".into(), ..row(42, 27016, 2) };
        let lookalike = GameServerEntry { name: favorite.name.clone(), ..row(42, 27017, 3) };
        let key = ServerRowKey::from(&favorite);
        let first = page.sort_rows(vec![favorite.clone(), lookalike.clone()]);
        page.reconcile_rows(&first);
        assert_eq!(page.restore_parked_selection(false), None);
        let old_visit = page.row_visits[&key];
        page.selected = Some((key.clone(), old_visit));
        page.last_primary_row = Some(old_visit);
        page.begin_details(&favorite.addr, Some(old_visit));

        page.set_tab(ServerTab::History);
        page.reconcile_rows(&first);
        assert_eq!(page.restore_parked_selection(false), None, "the same key in History is not an inherited selection");
        assert!(!page.row_visit_is_live(Some(old_visit)));
        page.set_tab(ServerTab::Favorites);
        assert!(page.set_game_filter(Some(43)));
        let other_game = GameServerEntry { app_id: 43, ..favorite.clone() };
        let other = page.sort_rows(vec![other_game]);
        page.reconcile_rows(&other);
        assert_eq!(page.restore_parked_selection(false), None, "the same name and endpoint under another game do not match");

        assert!(page.set_game_filter(Some(42)));
        let refreshed = GameServerEntry { players: 7, ..favorite };
        let return_rows = page.sort_rows(vec![lookalike, refreshed]);
        assert_eq!(return_rows[0].0, key, "the refreshed rank changed");
        page.reconcile_rows(&return_rows);
        let restored = page.restore_parked_selection(false).expect("exact favorite restores");
        assert_eq!(page.selected, Some((key, restored)));
        assert_ne!(restored, old_visit);
        assert!(page.last_primary_row.is_none() && page.details.is_none());
        assert!(!page.set_game_filter(Some(42)), "re-selecting the current filter does not retire the row");
        assert!(page.row_visit_is_live(Some(restored)));
    }

    #[test]
    fn server_timeout_retry_cannot_revive_old_game_and_only_restores_exact_result() {
        let mut page = Servers::default();
        assert!(page.set_game_filter(Some(42)));
        let old = row(42, 27016, 4);
        let old_key = ServerRowKey::from(&old);
        page.internet = vec![old.clone()];
        page.internet_req = Some(1);
        page.internet_loading = true;
        let first = page.sort_rows(page.internet.clone());
        page.reconcile_rows(&first);
        page.restore_parked_selection(false);
        let old_visit = page.row_visits[&old_key];
        page.selected = Some((old_key.clone(), old_visit));

        page.set_game_filter(Some(43));
        page.apply_internet_reply(1, &Ok(vec![old.clone()]));
        assert!(page.internet.is_empty() && page.internet_req.is_none());
        page.reconcile_rows(&[]);
        page.restore_parked_selection(false);
        page.set_game_filter(Some(42));
        page.internet_req = Some(2);
        page.internet_loading = true;
        page.apply_internet_reply(2, &Err("synthetic timeout".into()));
        assert!(!page.internet_loading && page.internet_err.is_some());
        page.reconcile_rows(&[]);
        assert_eq!(page.restore_parked_selection(true), None, "timeouts must not discard a parked selection");

        page.internet_req = Some(3);
        page.internet_loading = true;
        page.apply_internet_reply(2, &Ok(vec![row(42, 27017, 99)]));
        assert!(page.internet.is_empty() && page.internet_loading, "a stale result cannot fill the next request");
        page.apply_internet_reply(3, &Ok(vec![old, row(42, 27017, 99)]));
        assert!(!page.internet_loading && page.internet_err.is_none());
        let retry = page.sort_rows(page.internet.clone());
        page.reconcile_rows(&retry);
        let new_visit = page.restore_parked_selection(false).expect("exact row is available after retry");
        assert_eq!(page.selected, Some((old_key, new_visit)));
        assert_ne!(new_visit, old_visit);
    }

    #[test]
    fn server_missing_favorite_uses_navigation_position_without_selecting_lookalike() {
        let mut page = Servers::default();
        page.set_tab(ServerTab::Favorites);
        let original = row(42, 27016, 1);
        let first = page.sort_rows(vec![original.clone()]);
        page.reconcile_rows(&first);
        let key = ServerRowKey::from(&original);
        let old_visit = page.row_visits[&key];
        page.selected = Some((key, old_visit));
        page.set_tab(ServerTab::History);
        page.reconcile_rows(&[]);
        page.set_tab(ServerTab::Favorites);
        let replacement = page.sort_rows(vec![row(42, 27017, 1)]);
        page.reconcile_rows(&replacement);
        let new_visit = page.row_visits[&replacement[0].0];
        assert_eq!(page.restore_parked_selection(false), None);
        assert_eq!(fallback_row_visit(&[new_visit], 4), Some(new_visit));
        assert_eq!(fallback_row_visit(&[5, 6, 7], 1), Some(6));
        assert_eq!(fallback_row_visit(&[], 0), None);
        assert!(page.selected.is_none() && !page.row_visit_is_live(Some(old_visit)));
        let reappeared = page.sort_rows(vec![original]);
        page.reconcile_rows(&reappeared);
        assert_eq!(page.restore_parked_selection(false), None, "a genuinely missing row was forgotten");
    }

    #[test]
    fn server_list_receipt_consumes_only_the_current_request_once() {
        let mut page = Servers {
            internet_req: Some(18),
            lan_req: Some(17),
            ..Default::default()
        };
        assert!(!Servers::take_list_reply(&mut page.internet_req, 16));
        assert!(!Servers::take_list_reply(&mut page.internet_req, 17));
        assert_eq!(page.internet_req, Some(18));
        assert!(Servers::take_list_reply(&mut page.lan_req, 17));
        assert!(Servers::take_list_reply(&mut page.internet_req, 18));
        assert!(!Servers::take_list_reply(&mut page.internet_req, 18));
        assert!(!Servers::take_list_reply(&mut page.lan_req, 17));
        assert!(!Servers::take_list_reply(&mut page.internet_req, 16));
    }

    #[test]
    fn favorite_info_is_bound_to_current_refresh_game_and_account_even_at_same_address() {
        let root = std::path::Path::new("synthetic");
        let mut page = Servers::default();
        assert!(page.bind_scope(root, 7, 7));
        page.set_tab(ServerTab::Favorites);
        page.set_game_filter(Some(42));
        let favorite = row(42, 27015, 0);
        let other_game = row(43, 27015, 0);
        let fixture = |players| BrowserServerPart::Info(Ok(a2s::ServerInfo {
            players,
            max_players: 32,
            ..Default::default()
        }));
        let old = page.probe_saved_row(&favorite).unwrap();
        page.restart_saved_probes();
        let current = page.probe_saved_row(&favorite).unwrap();
        page.apply_browser_part(current, "192.0.2.12:27015", &fixture(20));
        page.apply_browser_part(old, &favorite.addr, &fixture(20));
        assert!(page.live_info.is_empty());
        page.apply_browser_part(current, &favorite.addr, &fixture(4));
        page.apply_browser_part(current, &favorite.addr, &fixture(20));
        assert_eq!(page.live_info[&ServerRowKey::from(&favorite)].players, 4);

        page.restart_saved_probes();
        let obsolete = page.probe_saved_row(&favorite).unwrap();
        page.set_game_filter(Some(43));
        assert!(!page.matches_game(&favorite));
        let new_game = page.probe_saved_row(&other_game).unwrap();
        page.apply_browser_part(obsolete, &favorite.addr, &fixture(20));
        assert_eq!(page.live_info[&ServerRowKey::from(&favorite)].players, 4);
        assert!(!page.live_info.contains_key(&ServerRowKey::from(&other_game)));
        page.apply_browser_part(new_game, &other_game.addr, &fixture(11));
        assert_eq!(page.live_info[&ServerRowKey::from(&other_game)].players, 11);

        let saved = SavedServer { addr: other_game.addr.clone(), app_id: 43, ..Default::default() };
        page.restart_saved_probes();
        let timeout = page.probe_saved_row(&other_game).unwrap();
        page.apply_browser_part(timeout, &other_game.addr, &BrowserServerPart::Info(Err("offline".into())));
        assert_eq!(page.merge_saved(&saved).players, 11, "a failed refresh preserves the last exact cache");

        page.restart_saved_probes();
        let old_login = page.probe_saved_row(&other_game).unwrap();
        assert!(page.bind_scope(root, (1u64 << 32) + 7, 7));
        let new_login = page.probe_saved_row(&other_game).unwrap();
        assert_ne!(old_login, new_login);
        page.apply_browser_part(old_login, &other_game.addr, &fixture(20));
        assert!(page.live_info.is_empty(), "old account cannot fill a replacement scope");
    }

    #[test]
    fn favorite_detail_parts_do_not_restore_retired_selection_or_replace_current_cache() {
        let mut page = Servers::default();
        page.set_tab(ServerTab::Favorites);
        let favorite = row(42, 27015, 0);
        let key = ServerRowKey::from(&favorite);
        let rows = page.sort_rows(vec![favorite.clone()]);
        page.reconcile_rows(&rows);
        let visit = page.row_visits[&key];
        let auto = page.probe_saved_row(&favorite).unwrap();
        let old = page.begin_details(&favorite.addr, Some(visit));
        let current = page.begin_details(&favorite.addr, Some(visit));
        let info = BrowserServerPart::Info(Ok(a2s::ServerInfo { name: "fresh".into(), ..Default::default() }));
        let stale = BrowserServerPart::Info(Ok(a2s::ServerInfo { name: "retired".into(), ..Default::default() }));
        page.apply_browser_part(current, &favorite.addr, &info);
        page.apply_browser_part(auto, &favorite.addr, &stale);
        page.apply_browser_part(old, &favorite.addr, &stale);
        page.apply_browser_part(old, &favorite.addr, &BrowserServerPart::Players(Err("stale".into())));
        assert_eq!(page.live_info[&key].name, "fresh");
        assert!(page.detail_readback.players.is_none());
        page.apply_browser_part(current, &favorite.addr, &BrowserServerPart::Players(Ok(Vec::new())));
        assert!(matches!(page.detail_readback.players.as_ref(), Some(Ok(_))));

        page.set_game_filter(Some(43));
        page.reconcile_rows(&[]);
        page.apply_browser_part(current, &favorite.addr, &BrowserServerPart::Rules(Ok(vec![("stale".into(), "value".into())])));
        assert!(page.detail_readback.rules.is_none());
        assert!(!page.row_visit_is_live(Some(visit)));
    }

    #[test]
    fn favorite_offline_info_does_not_satisfy_unverified_status_filters() {
        let mut page = Servers::default();
        let saved = SavedServer { addr: "192.0.2.11:27015".into(), app_id: 42, ..Default::default() };
        let offline = page.merge_saved(&saved);
        assert!(page.matches_status(&offline, false), "unfiltered saved cache remains visible");
        page.no_password = true;
        assert!(!page.matches_status(&offline, false));
        page.not_full = true;
        page.has_players = true;
        page.vac_secure = true;
        let known = GameServerEntry { players: 7, max_players: 8, secure: true, ..offline };
        assert!(page.matches_status(&known, true));
        assert!(!page.matches_status(&GameServerEntry { players: 8, ..known }, true));
    }

    #[test]
    fn server_columns_fit_narrow_localized_views_and_empty_is_not_loading() {
        for width in [0.0, 92.0, 240.0, 480.0, 640.0, 900.0, 1920.0] {
            let columns = server_column_widths(width);
            assert!(columns.iter().all(|cell| *cell >= 0.0 && *cell <= width));
            assert!((columns.iter().sum::<f32>() - width).abs() <= 0.001);
        }
        assert!(show_empty_rows(false, false));
        assert!(!show_empty_rows(true, false));
        assert!(!show_empty_rows(false, true));
        assert!(!show_empty_rows(true, true));
    }
}
