//! Desktop Screenshots Manager (`View -> Screenshots`).
//!
//! Show the selected account or, on explicit request, unassigned local
//! screenshots. Neither source implies permission to delete shared files.

use egui::{Align, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, TextureHandle, TextureOptions, Ui, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::AppId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use ui::{icons, widgets as w};

const MAX_SHOT_DIM: u32 = 8192;
const MAX_SHOT_ALLOC: u64 = 64 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ShotSort {
    #[default]
    Newest,
    Oldest,
    Name,
}

#[derive(Clone)]
struct ShotEntry {
    app_id: AppId,
    name: String,
    path: PathBuf,
    modified: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    owner: Option<model::SteamId>,
    root: PathBuf,
    shared: bool,
}

impl Scope {
    fn new(owner: Option<model::SteamId>, steam: &Path, shared: bool) -> Self {
        let owner = owner.filter(|id| model::account_id(*id) != 0);
        let shared = owner.is_some() && shared;
        let root = if shared || owner.is_none() { PathBuf::new() } else { steam.to_owned() };
        Self { owner, root, shared }
    }

    fn album(&self, config: impl FnOnce() -> PathBuf) -> Option<(PathBuf, PathBuf)> {
        if self.shared {
            let root = config();
            return root.is_absolute().then(|| (root.clone(), root.join("screenshots")));
        }
        let id = model::account_id(self.owner?);
        self.root.is_absolute().then(|| {
            let remote = self.root.join("userdata").join(id.to_string()).join("760/remote");
            (self.root.clone(), remote)
        })
    }
}

fn game_filter(arg: Option<&str>) -> Option<AppId> {
    arg.and_then(|a| a.trim().parse().ok())
}

fn visible(shots: &[ShotEntry], game: Option<AppId>, path: &Path) -> bool {
    shots.iter().any(|s| game.is_none_or(|id| id == s.app_id) && s.path == path)
}

enum DecodeResult {
    Thumb { key: PathBuf, image: Result<egui::ColorImage, String> },
    Full { key: PathBuf, serial: u64, image: Result<egui::ColorImage, String> },
}

pub struct Screenshots {
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    tx: mpsc::UnboundedSender<DecodeResult>,
    rx: mpsc::UnboundedReceiver<DecodeResult>,
    shots: Vec<ShotEntry>,
    scope: Option<Scope>,
    root: PathBuf,
    unavailable: bool,
    serial: u64,
    filter_app: Option<AppId>,
    sort: ShotSort,
    thumbs: HashMap<PathBuf, Option<TextureHandle>>,
    in_flight: HashSet<PathBuf>,
    viewer: Option<PathBuf>,
    viewer_tex: Option<(PathBuf, TextureHandle)>,
    viewer_err: Option<String>,
}

impl Screenshots {
    pub fn new(rt: tokio::runtime::Handle, ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            ctx,
            tx,
            rx,
            shots: Vec::new(),
            scope: None,
            root: PathBuf::new(),
            unavailable: false,
            serial: 0,
            filter_app: None,
            sort: ShotSort::Newest,
            thumbs: HashMap::new(),
            in_flight: HashSet::new(),
            viewer: None,
            viewer_tex: None,
            viewer_err: None,
        }
    }

    fn reset(&mut self) {
        // Dropping the old receiver also rejects late A → B → A completions.
        (self.tx, self.rx) = mpsc::unbounded_channel();
        self.scope = None;
        self.root.clear();
        self.shots.clear();
        self.thumbs.clear();
        self.in_flight.clear();
        self.close_viewer();
    }

    fn backup_path(&self, path: &Path) -> bool {
        visible(&self.shots, self.filter_app, path) && Folder::image(&self.root, path).is_ok()
    }

    fn close_viewer(&mut self) {
        self.viewer = None;
        self.viewer_tex = None;
        self.viewer_err = None;
        self.serial = self.serial.wrapping_add(1);
    }

    fn reload(&mut self, scope: Scope) {
        self.reset();
        self.unavailable = false;
        if let Some((root, album)) = scope.album(|| directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
            .map(|dirs| dirs.config_dir().to_owned()).unwrap_or_else(client::store::config_dir)) {
            match scan(&root, &album, scope.shared) {
                Ok(shots) => self.shots = shots,
                Err(e) => self.unavailable = e.kind() != std::io::ErrorKind::NotFound || !root.is_dir(),
            }
            self.root = root;
        } else {
            self.unavailable = true;
        }
        self.scope = Some(scope);
    }

    fn decode_image_capped(root: &Path, path: &Path, size: (u32, u32)) -> Result<egui::ColorImage, String> {
        let file = Folder::image(root, path).map_err(|e| e.to_string())?;
        Self::decode_file(file, Some(size))
    }

    pub(crate) fn decode_file(file: std::fs::File, max_thumb: Option<(u32, u32)>) -> Result<egui::ColorImage, String> {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SHOT_DIM);
        limits.max_image_height = Some(MAX_SHOT_DIM);
        limits.max_alloc = Some(MAX_SHOT_ALLOC);
        let reader = image::ImageReader::new(std::io::BufReader::new(file))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut reader = reader;
        reader.limits(limits);
        let mut img = reader.decode().map_err(|e| e.to_string())?;
        if let Some((w, h)) = max_thumb {
            if img.width() > w || img.height() > h {
                img = img.thumbnail(w, h);
            }
        }
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        Ok(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
    }

    fn request_thumb(&mut self, key: &Path) {
        if self.thumbs.contains_key(key) || !self.in_flight.insert(key.to_path_buf()) {
            return;
        }
        let key_owned = key.to_path_buf();
        let root = self.root.clone();
        let tx = self.tx.clone();
        let egui_ctx = self.ctx.clone();
        self.rt.spawn_blocking(move || {
            if tx.is_closed() { return; }
            let thumb = key_owned.parent().zip(key_owned.file_name())
                .map(|(dir, name)| dir.join("thumbnails").join(name));
            let image = thumb.and_then(|path| Self::decode_image_capped(&root, &path, (420, 260)).ok())
                .map(Ok).unwrap_or_else(|| Self::decode_image_capped(&root, &key_owned, (420, 260)));
            let _ = tx.send(DecodeResult::Thumb { key: key_owned, image });
            egui_ctx.request_repaint();
        });
    }

    fn request_full(&mut self, path: &Path) {
        let root = self.root.clone();
        let serial = self.serial;
        let key_owned = path.to_path_buf();
        self.viewer_tex = None;
        self.viewer_err = None;
        let tx = self.tx.clone();
        let egui_ctx = self.ctx.clone();
        self.rt.spawn_blocking(move || {
            if tx.is_closed() { return; }
            let image = Self::decode_image_capped(&root, &key_owned, (1920, 1200));
            let _ = tx.send(DecodeResult::Full { key: key_owned, serial, image });
            egui_ctx.request_repaint();
        });
    }

    fn drain_decoded(&mut self, egui_ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                DecodeResult::Thumb { key, image } => {
                    self.in_flight.remove(&key);
                    match image {
                        Ok(ci) => {
                            let h = egui_ctx.load_texture(format!("shot-thumb:{}", key.display()), ci, TextureOptions::LINEAR);
                            self.thumbs.insert(key, Some(h));
                        }
                        Err(_) => {
                            self.thumbs.insert(key, None);
                        }
                    }
                }
                DecodeResult::Full { key, serial, image } => {
                    if self.serial == serial && self.viewer.as_ref() == Some(&key) {
                        match image {
                            Ok(ci) => {
                                let h = egui_ctx.load_texture(format!("shot-full:{}", key.display()), ci, TextureOptions::LINEAR);
                                self.viewer_tex = Some((key, h));
                                self.viewer_err = None;
                            }
                            Err(_) => {
                                self.viewer_err = Some(t!("Preview unavailable").to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
}

// Keep an open handle while listing each directory. As in Big Picture, anchor
// every component below the configured root, including thumbnails, on Linux.
struct Folder {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    handle: std::fs::File,
}

impl Folder {
    fn open(root: &Path, path: &Path) -> std::io::Result<Self> {
        use std::io::ErrorKind::InvalidInput;
        let relative = path.strip_prefix(root).map_err(|_| InvalidInput)?;
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        let mut handle = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(root)?;
        #[cfg(not(target_os = "linux"))]
        let mut cursor = root.to_owned();
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else { return Err(InvalidInput.into()) };
            #[cfg(target_os = "linux")]
            {
                handle = std::fs::OpenOptions::new().read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(Self::fd(&handle).join(name))?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                cursor.push(name);
                if !std::fs::symlink_metadata(&cursor)?.is_dir() { return Err(InvalidInput.into()); }
            }
        }
        Ok(Self {
            path: path.to_owned(),
            #[cfg(target_os = "linux")]
            handle,
        })
    }

    #[cfg(target_os = "linux")]
    fn fd(file: &std::fs::File) -> PathBuf {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    fn anchor(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        { Self::fd(&self.handle) }
        #[cfg(not(target_os = "linux"))]
        { self.path.clone() }
    }

    fn image(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
        use std::io::ErrorKind::InvalidInput;
        let parent = Self::open(root, path.parent().ok_or(InvalidInput)?)?;
        let entry = parent.anchor().join(path.file_name().ok_or(InvalidInput)?);
        if !std::fs::symlink_metadata(&entry)?.is_file() { return Err(InvalidInput.into()); }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(entry)?;
        if !file.metadata()?.is_file() { return Err(InvalidInput.into()); }
        Ok(file)
    }
}

fn scan(root: &Path, album: &Path, shared: bool) -> std::io::Result<Vec<ShotEntry>> {
    let base = Folder::open(root, album)?;
    let mut out = Vec::new();
    for game in std::fs::read_dir(base.anchor())? {
        let game = game?;
        if !game.file_type()?.is_dir() { continue; }
        let Some(app_id) = game.file_name().to_str().and_then(|s| s.parse::<AppId>().ok()) else { continue };
        let mut path = album.join(game.file_name());
        if !shared { path.push("screenshots"); }
        let dir = match Folder::open(root, &path) {
            Ok(dir) => dir,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput) => continue,
            #[cfg(target_os = "linux")]
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => continue,
            Err(e) => return Err(e),
        };
        for file in std::fs::read_dir(dir.anchor())? {
            let file = file?;
            if !file.file_type()?.is_file() { continue; }
            let path = dir.path.join(file.file_name());
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") { continue; }
            let name = file.file_name().to_string_lossy().into_owned();
            let modified = file.metadata()?.modified().ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            out.push(ShotEntry { app_id, path, name, modified });
        }
    }
    Ok(out)
}

impl Extension for Screenshots {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "screenshots",
            name: "Screenshots",
            author: "Aurora",
            description: "View, manage, and organize game screenshots",
            core: true,
            ..Manifest::DEFAULT
        }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("screenshots", "Screenshots", icons::CAMERA).hidden().order(68)]
    }

    fn on_event(&mut self, event: &client::Event, _ctx: &mut Ctx) {
        if matches!(event, client::Event::LoggedOut { .. } | client::Event::LoggedIn { .. }) {
            self.reset();
        }
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.reset();
        self.filter_app = game_filter(arg);
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        let owner = (client::store::preview_root().is_none()
            && ctx.state.phase == client::state::Phase::LoggedIn && ctx.state.account != "demo")
            .then_some(ctx.state.steam_id).filter(|id| model::account_id(*id) != 0);
        let shared = self.scope.as_ref().is_some_and(|s| s.owner == owner && s.shared);
        let scope = Scope::new(owner, &ctx.local.steam_root, shared);
        if self.scope.as_ref() != Some(&scope) {
            self.reload(scope);
        }
        self.drain_decoded(ui.ctx());

        let mut open_shot: Option<PathBuf> = None;
        let mut reload_now = false;

        egui::Frame::new().inner_margin(Margin::same(22)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(format!("{}  {}", icons::CAMERA, t!("Screenshots")), 20.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::button(ui, &t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Primary, w::Size::Sm).clicked() {
                        reload_now = true;
                    }
                });
            });
            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                if w::chip(ui, &t, t!("Current account"), !shared).clicked() && shared {
                    self.reload(Scope::new(owner, &ctx.local.steam_root, false));
                }
                if owner.is_some() && w::chip(ui, &t, t!("Shared local screenshots"), shared).clicked() && !shared {
                    self.reload(Scope::new(owner, &ctx.local.steam_root, true));
                }
            });
            if self.scope.as_ref().is_some_and(|s| s.shared) {
                ui.label(w::text(t!("These older screenshots have no account information. Open the folder to back them up manually."), 13.0, t.text_dim));
            }
            if self.unavailable {
                ui.label(w::text(t!("Screenshot folder unavailable. Check the account or storage and refresh."), 13.0, t.text_dim));
            }
            let previous = self.filter_app;
            let mut app_counts: BTreeMap<AppId, usize> = BTreeMap::new();
            for s in &self.shots {
                *app_counts.entry(s.app_id).or_insert(0) += 1;
            }
            ui.horizontal(|ui| {
                let selected_label = self
                    .filter_app
                    .map(|id| {
                        ctx.state
                            .app_name(id)
                            .map(String::from)
                            .unwrap_or_else(|| format!("App {id}"))
                    })
                    .unwrap_or_else(|| t!("All games").to_string());
                egui::ComboBox::from_id_salt("shot-app-filter")
                    .selected_text(w::text(selected_label, 13.0, t.text))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(self.filter_app.is_none(), t!("All games")).clicked() {
                            self.filter_app = None;
                        }
                        for (app_id, count) in app_counts {
                            let name = ctx
                                .state
                                .app_name(app_id)
                                .map(String::from)
                                .unwrap_or_else(|| format!("App {app_id}"));
                            if ui.selectable_label(self.filter_app == Some(app_id), format!("{name} ({count})")).clicked() {
                                self.filter_app = Some(app_id);
                            }
                        }
                    });
                ui.add_space(8.0);
                if w::chip(ui, &t, t!("Newest"), self.sort == ShotSort::Newest).clicked() {
                    self.sort = ShotSort::Newest;
                }
                if w::chip(ui, &t, t!("Oldest"), self.sort == ShotSort::Oldest).clicked() {
                    self.sort = ShotSort::Oldest;
                }
                if w::chip(ui, &t, t!("Name"), self.sort == ShotSort::Name).clicked() {
                    self.sort = ShotSort::Name;
                }
            });
            ui.add_space(12.0);

            if previous != self.filter_app {
                self.close_viewer();
            }
            let mut visible: Vec<ShotEntry> = self
                .shots
                .iter()
                .filter(|s| self.filter_app.is_none_or(|id| id == s.app_id))
                .cloned()
                .collect();
            match self.sort {
                ShotSort::Newest => visible.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name))),
                ShotSort::Oldest => visible.sort_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.name.cmp(&b.name))),
                ShotSort::Name => visible.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            }

            if self.unavailable { return; }
            if visible.is_empty() {
                w::empty(ui, &t, icons::CAMERA, t!("No screenshots yet"), t!("Take screenshots in-game with F12 or from the Shift+Tab overlay."));
                return;
            }

            let cols = ((ui.available_width() + 12.0) / 252.0).floor().max(1.0) as usize;
            let card_w = ((ui.available_width() - 12.0 * (cols as f32 - 1.0)) / cols as f32).clamp(180.0, 280.0);
            let img_h = (card_w * 9.0 / 16.0).round();

            egui::ScrollArea::vertical().id_salt("shots-grid").auto_shrink([false, false]).show(ui, |ui| {
                for row in visible.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        for shot in row {
                            self.request_thumb(&shot.path);
                            let game_name = ctx
                                .state
                                .app_name(shot.app_id)
                                .map(String::from)
                                .unwrap_or_else(|| format!("App {}", shot.app_id));
                            let frame_resp = egui::Frame::new()
                                .fill(t.surface)
                                .stroke(Stroke::new(1.0, t.border))
                                .corner_radius(t.corner_small())
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(card_w - 16.0);
                                    let (img_rect, img_resp) = ui.allocate_exact_size(vec2(card_w - 16.0, img_h), Sense::click());
                                    match self.thumbs.get(&shot.path).and_then(|o| o.as_ref()) {
                                        Some(tex) => {
                                            ui.painter().rect_filled(img_rect, CornerRadius::same(4), t.raised);
                                            let ts = tex.size_vec2();
                                            let scale = (img_rect.width() / ts.x.max(1.0)).min(img_rect.height() / ts.y.max(1.0)).min(1.0);
                                            let dst = Rect::from_center_size(img_rect.center(), ts * scale);
                                            ui.painter().image(
                                                tex.id(),
                                                dst,
                                                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                                Color32::WHITE,
                                            );
                                        }
                                        None if self.thumbs.contains_key(&shot.path) => {
                                            ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, t!("Preview unavailable"), w::font(13.0), t.text_dim);
                                        }
                                        None => {
                                            w::skeleton(ui, &t, img_rect, CornerRadius::same(4));
                                        }
                                    }
                                    if img_resp.on_hover_cursor(egui::CursorIcon::ZoomIn).clicked() {
                                        open_shot = Some(shot.path.clone());
                                    }
                                    ui.add_space(6.0);
                                    ui.add(egui::Label::new(w::text_semibold(&game_name, 13.0, t.text)).truncate());
                                    ui.horizontal(|ui| {
                                        let when = if shot.modified > 0 { ui::date(shot.modified) } else { shot.name.clone() };
                                        ui.add(egui::Label::new(w::text(when, 11.5, t.text_dim)).truncate());
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if w::icon_button(ui, &t, icons::FOLDER, t!("Open folder"), false, 0).clicked() {
                                                if self.backup_path(&shot.path) && let Some(dir) = shot.path.parent() {
                                                    let _ = open::that_detached(dir);
                                                }
                                            }
                                        });
                                    });
                                })
                                .response;
                            if frame_resp.hovered() {
                                ui.painter().rect_stroke(frame_resp.rect, t.corner_small(), Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
                            }
                        }
                    });
                    ui.add_space(12.0);
                }
            });
        });

        if reload_now {
            if let Some(scope) = self.scope.clone() { self.reload(scope); }
            ui.ctx().request_repaint();
        } else if let Some(path) = open_shot.filter(|p| visible(&self.shots, self.filter_app, p)) {
            self.close_viewer();
            self.viewer = Some(path.clone());
            self.request_full(&path);
        }

        // Lightbox preview modal
        if let Some(view_path) = self.viewer.clone() {
            let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape));
            ui::widgets::modal(ui.ctx(), egui::Id::unique("screenshot-viewer-modal")).show(ui.ctx(), |ui| {
                ui.set_width(820.0);
                ui.horizontal(|ui| {
                    let name = view_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    ui.label(w::text_semibold(name, 14.5, t.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, &t, Some(icons::X), t!("Close"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            close = true;
                        }
                        if w::button(ui, &t, Some(icons::COPY), t!("Copy path"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            if self.backup_path(&view_path) { ui.ctx().copy_text(view_path.display().to_string()); }
                        }
                        if w::button(ui, &t, Some(icons::FOLDER), t!("Open folder"), w::Kind::Primary, w::Size::Sm).clicked() {
                            if self.backup_path(&view_path) && let Some(dir) = view_path.parent() {
                                let _ = open::that_detached(dir);
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(view_path.display().to_string(), 11.5, t.text_dim)).truncate());
                ui.add_space(6.0);
                let (rect, _) = ui.allocate_exact_size(vec2(820.0, 480.0), Sense::hover());
                match &self.viewer_tex {
                    Some((p, tex)) if *p == view_path => {
                        let ts = tex.size_vec2();
                        let scale = (rect.width() / ts.x.max(1.0)).min(rect.height() / ts.y.max(1.0)).min(1.0);
                        let sz = ts * scale;
                        let dst = Rect::from_center_size(rect.center(), sz);
                        ui.painter().image(
                            tex.id(),
                            dst,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    _ => {
                        if let Some(err) = &self.viewer_err {
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, err, w::font(13.0), t.danger);
                        } else {
                            ui.put(Rect::from_center_size(rect.center(), vec2(32.0, 32.0)), egui::Spinner::new().size(28.0).color(t.accent));
                        }
                    }
                }
            });
            if close {
                self.close_viewer();
            }
        }
    }
}

#[cfg(test)]
mod screenshot_scope_tests {
    use super::*;

    fn base() -> PathBuf {
        if cfg!(windows) { "D:/fixture".into() } else { "/fixture".into() }
    }

    #[test]
    fn only_the_selected_account_is_addressable() {
        for invalid in [None, Some(0), Some(1u64 << 32)] {
            assert!(Scope::new(invalid, &base(), false).album(|| panic!()).is_none());
            assert!(Scope::new(invalid, &base(), true).album(|| panic!()).is_none());
        }
        assert!(Scope::new(Some(7), Path::new("relative"), false).album(|| panic!()).is_none());
        for id in [7, 19] {
            let scope = Scope::new(Some((1u64 << 32) + id), &base(), false);
            let (_, path) = scope.album(|| panic!()).unwrap();
            assert_eq!(path, base().join(format!("userdata/{id}/760/remote")));
        }
    }

    #[test]
    fn shared_legacy_is_explicit_and_keeps_the_game_filter() {
        let normal = Scope::new(Some(7), &base(), false);
        let local = Scope::new(Some(7), &base(), true);
        assert_ne!(normal, local);
        let (_, folder) = local.album(|| base().join("config")).unwrap();
        let path = folder.join("42/photo.png");
        assert_eq!(path, base().join("config/screenshots/42/photo.png"));
        let shots = [ShotEntry { app_id: 42, name: "photo.png".into(), path: path.clone(), modified: 0 }];
        assert!(visible(&shots, game_filter(Some(" 42 ")), &path));
        assert!(!visible(&shots, game_filter(Some("43")), &path));
        assert!(!visible(&shots, None, &base().join("elsewhere/photo.png")));
        assert!(visible(&shots, None, &path));
    }

    #[test]
    fn old_decodes_cannot_return_after_switch_refresh_or_navigation() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut gallery = Screenshots::new(rt.handle().clone(), egui::Context::default());
        let path = base().join("old.png");
        gallery.viewer = Some(path.clone());
        gallery.in_flight.insert(path.clone());
        gallery.thumbs.insert(path.clone(), None);
        let old = gallery.tx.clone();
        gallery.reset();
        gallery.reset();
        assert!(old.send(DecodeResult::Thumb { key: path.clone(), image: Err(String::new()) }).is_err());
        assert!(gallery.viewer.is_none() && gallery.thumbs.is_empty() && gallery.in_flight.is_empty());
        let serial = gallery.serial;
        gallery.close_viewer();
        gallery.viewer = Some(path.clone());
        assert!(gallery.tx.send(DecodeResult::Full { key: path, serial, image: Err(String::new()) }).is_ok());
        gallery.drain_decoded(&egui::Context::default());
        assert!(gallery.viewer_err.is_none());
    }

    #[test]
    fn screenshots_manager_is_local_only_and_never_auto_uploads() {
        assert!(!client::ingame::AUTO_UPLOAD_SCREENSHOTS);
        assert!(!client::ingame::may_upload_screenshot(client::ingame::ScreenshotUploadPolicy::LocalOnly));
    }
}
